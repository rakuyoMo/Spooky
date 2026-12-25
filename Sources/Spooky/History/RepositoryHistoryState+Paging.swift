import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - Paging & Commit Details Entry

extension RepositoryHistoryState {
    /// 全部历史的起点：指向提交的引用与 HEAD 所指的提交，去重后排序。
    var allHistoryRoots: [String] {
        core.allHistoryRoots
    }

    /// 用户取消分页后保留已有结果，可以继续滚动重试。
    func cancelPage() {
        pageTask?.cancel()
        pageTask = nil
        core.cancelPage()
        isLoading = false
        isRefreshingCommits = false
        hideLoadingRow()
    }

    /// 固定当前引用哈希与视图设置、搜索条件，清空图状态后读取第一页与总数。
    func reloadCommits(records: Bool = true, refreshing: Bool = false) {
        pageTask?.cancel()
        pageTask = nil
        countTask?.cancel()
        countTask = nil
        hideLoadingRow()
        failure = nil

        withEngineSync {
            lookupNotFoundShortID = nil
        }

        let settings = HistoryViewSettings(persistence: persistence)
        let nextQuery = settings.query(conditions: searchConditions)
        query = nextQuery
        grouping = settings.grouping

        let outcome = core.prepareReloadCommits(
            query: nextQuery,
            refreshing: refreshing,
            records: records
        )

        if outcome.clearedCommits {
            commitCount = outcome.commitCount
            commits = []
            rows = []
            graphRows = [:]
            unpushed = []
            unpulled = []
            parentCommits = []
        }

        syncComparisonHeadersFromEngine()

        if outcome.emptyRoots {
            hasMore = false
            isLoading = false
            isRefreshingCommits = false
            commitCount = outcome.commitCount

            if outcome.selectionChanged {
                withEngineSync {
                    selectedIDs = outcome.selectedIDs
                }

                loadChanges()
            }

            handleContinueLookup(outcome.continueLookupAction)
            return
        }

        hasMore = true

        if let ticket = outcome.pageTicket {
            runPageTask(ticket: ticket)
        }

        if let countTicket = outcome.countTicket {
            runCountTask(ticket: countTicket)
        }

        if let cmpTicket = outcome.comparisonTicket {
            runComparisonTask(ticket: cmpTicket)
        }
    }

    /// 表格请求最后一行时续载，每页条数取设置，最多 1000 条。
    func loadNextPage(
        replacing: Bool = false,
        pageSize: Int? = nil,
        keeping loaded: Int = 0,
        records: Bool = true
    ) {
        guard
            runner != nil,
            let ticket = core.prepareNextPage(
                pageSize: pageSize,
                replacing: replacing,
                keeping: loaded,
                records: records
            )
        else { return }

        runPageTask(ticket: ticket)
    }

    /// 回到历史时查找要选中的提交：已加载就滚动到它；还有下一页就按 1000 条续载；没有下一页时说明找不到。
    func continueLookup() {
        handleContinueLookup(core.continueLookup())
    }

    /// 只显示一个给定的提交，不读引用也不分页；Reflog 的右栏用它复用提交详情。
    func show(_ commit: HistoryCommit?, runner: GitRunner) {
        self.runner = runner
        revealedCommit = commit
        let changed = core.showCommit(commit)

        withEngineSync {
            selectedIDs = commit.map { [$0.id] } ?? []
        }

        if changed {
            loadChanges()
        }
    }

    /// 从文件视图回到某个提交：打开它的整页详情，提交不在已加载的分页里也能显示。
    func reveal(_ commit: HistoryCommit) {
        let hadSearch = !searchConditions.isEmpty
        revealedCommit = commit

        withEngineSync {
            showsCommitPage = true
            searchConditions = []
            lookup = commit.id
            lookupNotFoundShortID = nil
        }

        searchTask?.cancel()
        searchTask = nil

        let outcome = core.revealCommit(commit, hasSearchConditions: hadSearch)
        applyLocateOutcome(outcome)
    }

    /// 在历史中定位一个提交：列表回到全部历史并选中它；不在已加载的分页里时扩大加载去找，找到后滚动到它。
    func locate(_ id: String) {
        let hadSearch = !searchConditions.isEmpty
        searchConditions = []
        searchTask?.cancel()
        searchTask = nil

        withEngineSync {
            lookup = id
            lookupNotFoundShortID = nil
        }

        let outcome = core.locate(id, hasSearchConditions: hadSearch)
        applyLocateOutcome(outcome)
    }
}

// MARK: - Private Paging Execution

extension RepositoryHistoryState {
    /// 启动单轮分页加载任务并将增量或整页替换同步至镜像数组。
    func runPageTask(ticket: HeadlessHistoryPageTicket) {
        guard let runner else {
            return
        }

        isLoading = true
        isRefreshingCommits = ticket.keeping > 0

        if rows.isEmpty, ticket.keeping == 0 {
            beginLoadingRow()
        }

        pageTask = Task { [weak self] in
            await self?.performPageLoad(ticket: ticket, runner: runner)
        }
    }

    /// 异步读取当前查询下的提交总数并同步到窗口副标题。
    private func runCountTask(ticket: HeadlessHistoryCountTicket) {
        guard let runner else {
            return
        }

        let core = core
        let activities = activities

        countTask = Task { [weak self] in
            let prepared = try? await activities.recordRead(
                [.read(.commitCount)],
                in: runner.location,
                records: ticket.records
            ) {
                try await runner.withHistoryFFI { ffiRunner, token in
                    await core.prepareLoadCount(
                        runner: ffiRunner,
                        ticket: ticket,
                        cancelToken: token
                    )
                }
            }

            guard let self else {
                return
            }

            guard !Task.isCancelled, let prepared else {
                core.failLoadCount(ticket: ticket)
                return
            }

            let result = core.commitLoadCount(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard result.applied else {
                return
            }

            commitCount = result.count
            countTask = nil
        }
    }

    /// 将 Rust 分页切片及位标记高效同步至 Swift `@Observable` 列表属性。
    private func applyPageOutcome(_ outcome: HeadlessHistoryPageOutcome) {
        if outcome.replacing {
            let page = core.commitsSlice(offset: 0, limit: outcome.totalCount)
            let decodedGraph = core.graphRowsSlice(
                offset: 0,
                limit: outcome.totalCount,
                count: page.commits.count
            )
            let flags = core.commitFlags()

            commits = page.commits
            var nextGraph: [String: CommitGraphRow] = [:]

            if !decodedGraph.isEmpty {
                nextGraph.reserveCapacity(page.commits.count)

                for (commit, row) in zip(page.commits, decodedGraph) {
                    nextGraph[commit.id] = row
                }
            }

            graphRows = nextGraph
            applyFlags(flags, for: page.commits, replacing: true)
        } else if outcome.sliceCount > 0 {
            let page = core.commitsSlice(offset: outcome.sliceOffset, limit: outcome.sliceCount)
            let decodedGraph = core.graphRowsSlice(
                offset: outcome.sliceOffset,
                limit: outcome.sliceCount,
                count: page.commits.count
            )
            let flags = core.commitFlagsSlice(
                offset: outcome.sliceOffset,
                limit: outcome.sliceCount
            )

            commits += page.commits

            if !decodedGraph.isEmpty {
                for (commit, row) in zip(page.commits, decodedGraph) {
                    graphRows[commit.id] = row
                }
            }

            applyFlags(flags, for: page.commits, replacing: false)
        }

        hasMore = outcome.hasMore
        updateComparisonRows()

        guard outcome.replacing else {
            return
        }

        if outcome.selectionChanged || selectedIDs != outcome.selectedIDs {
            withEngineSync {
                selectedIDs = outcome.selectedIDs
            }

            loadChanges()
        } else if outcome.shouldReloadChanges {
            reloadChanges()
        }
    }

    /// 将位标记字节数组展开为 `unpushed` / `unpulled` / `parentCommits` 集合。
    private func applyFlags(_ flags: Data, for slice: [HistoryCommit], replacing: Bool) {
        var nextUnpushed = replacing ? Set<String>() : unpushed
        var nextUnpulled = replacing ? Set<String>() : unpulled
        var nextParents = replacing ? Set<String>() : parentCommits

        flags.withUnsafeBytes { buffer in
            for (index, commit) in slice.enumerated() where index < buffer.count {
                let byte = buffer[index]

                if (byte & 1) != 0 {
                    nextUnpushed.insert(commit.id)
                }

                if (byte & 2) != 0 {
                    nextUnpulled.insert(commit.id)
                }

                if (byte & 4) != 0 {
                    nextParents.insert(commit.id)
                }
            }
        }

        unpushed = nextUnpushed
        unpulled = nextUnpulled
        parentCommits = nextParents
    }

    /// 应用 `locate` / `revealCommit` 的引用切换、重载与选区变化。
    private func applyLocateOutcome(_ outcome: HeadlessHistoryLocateOutcome) {
        if let refsOutcome = outcome.referencesOutcome {
            applySelectReferencesOutcome(refsOutcome, reloads: false)
        }

        if outcome.shouldReloadCommits {
            reloadCommits()
        }

        let snap = core.snapshot

        if outcome.selectedIDsChanged || selectedIDs != snap.selectedIDs {
            withEngineSync {
                selectedIDs = snap.selectedIDs
            }

            loadChanges()
        } else if outcome.shouldLoadChanges {
            loadChanges()
        }

        handleContinueLookup(outcome.continueLookupAction)
    }

    /// 分发 Rust `continueLookup` 返回的查找后续动作。
    func handleContinueLookup(_ action: HeadlessHistoryContinueLookupAction) {
        switch action {
        case .idle:
            return

        case .found(let id, let foundCommit, let shouldLoadChanges):
            lookup = nil

            withEngineSync {
                scrollTarget = id
            }

            if showsCommitPage, selectedIDs == [id], let foundCommit {
                revealedCommit = foundCommit
            }

            if shouldLoadChanges {
                loadChanges()
            }

        case .notFound(let shortID):
            lookup = nil

            withEngineSync {
                lookupNotFoundShortID = shortID
            }

        case .loadNextPage(let ticket):
            runPageTask(ticket: ticket)

        case .checkPosition(let ticket):
            runPageLookupPositionTask(ticket: ticket)
        }
    }
}

// MARK: - Private Paging Helpers

extension RepositoryHistoryState {
    /// 异步执行单页提交加载并同步镜像状态。
    private func performPageLoad(ticket: HeadlessHistoryPageTicket, runner: GitRunner) async {
        let core = core
        let activities = activities

        do {
            let prepared = try await activities.recordRead(
                [.read(.commits)],
                in: runner.location,
                records: ticket.records,
                results: { [.readCommits($0.sliceCount)] }
            ) {
                try await runner.withHistoryFFI { ffiRunner, token in
                    try await core.prepareLoadPage(
                        runner: ffiRunner,
                        ticket: ticket,
                        cancelToken: token
                    )
                }
            }

            guard !Task.isCancelled else {
                _ = core.failLoadPage(ticket: ticket, cancelled: true)
                return
            }

            let outcome = core.commitLoadPage(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else {
                return
            }

            applyPageOutcome(outcome)
            failure = nil
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let wasCurrent = core.failLoadPage(ticket: ticket, cancelled: cancelled)

            guard wasCurrent, !cancelled else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
            lookup = nil
        }

        guard
            core.snapshot.generation == Int(ticket.generation),
            core.snapshot.pageGeneration == Int(ticket.pageGeneration),
            !Task.isCancelled
        else { return }

        let snap = core.snapshot
        isLoading = snap.isLoading
        isRefreshingCommits = snap.isRefreshingCommits
        pageTask = nil
        endLoadingRow()

        continueLookup()
    }
}
