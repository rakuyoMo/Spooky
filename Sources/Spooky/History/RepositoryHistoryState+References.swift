import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - References

extension RepositoryHistoryState {
    /// 刷新引用后只在根变化时重载列表，轮询不打断翻页或选择。
    ///
    /// - Parameters:
    ///   - reload: 完整刷新时即使引用未变也重读第一页，固定根的分页由核心库缓存复用。
    ///   - records: 引用的读取与随之重读的第一页、提交数是否记进 Activity；自动刷新引起的不记。
    func refresh(
        status: WorkingCopyStatus,
        runner: GitRunner,
        reload: Bool = false,
        records: Bool = true
    ) {
        guard
            let ticket = core.beginReferenceRefresh(
                branchStatus: status.branch,
                reload: reload,
                records: records
            )
        else {
            self.runner = runner
            return
        }

        self.runner = runner
        startReferenceTask(ticket: ticket, runner: runner)
    }

    /// 写入前取消读取，避免旧引用或补丁在写入后覆盖新快照。
    func suspend() {
        referenceTask?.cancel()
        referenceTask = nil
        cancelPage()
        countTask?.cancel()
        countTask = nil
        searchTask?.cancel()
        searchTask = nil
        comparisonTask?.cancel()
        comparisonTask = nil
        diffScheduler.reset(preservingPriority: true)
        changeTask?.cancel()
        changeTask = nil

        for task in diffTasks.values {
            task.cancel()
        }

        diffTasks = [:]
        activeDiffTasks = [:]
        loadingPaths = []
        isLoadingChanges = false
        core.suspend()
    }

    /// 关闭仓库时清除全部快照和选区。
    func close() {
        suspend()
        diffScheduler.reset()
        cancelLookupCheck()
        core.close()
        runner = nil
        snapshot = nil
        onSnapshotChanged?(nil)
        branch = nil
        divergence = [:]
        parentDivergence = [:]
        conditions = [:]
        withEngineSync {
            selectedReferences = []
            selectedIDs = []
            showsCommitPage = false
            expandedPaths = []
            selectedPath = nil
            fileSearchKind = nil
            fileSearchText = ""
            pendingScroll = nil
            scrollTarget = nil
            lookupNotFoundShortID = nil
        }
        commits = []
        rows = []
        commitCount = nil
        searchConditions = []
        lookup = nil
        graphRows = [:]
        unpushed = []
        unpulled = []
        baseComparison = nil
        parentComparison = nil
        comparisonBase = nil
        parentCommits = []
        changes = []
        changesFailure = nil
        diffs = [:]
        diffFailures = [:]
        fileSelection = ChangesetFileSelection()
        revealedCommit = nil
        failure = nil
        hasMore = false
        suggestions.close()
    }

    /// 一组引用里在当前引用快照中仍在的；还没有读到快照时无从核对，原样返回。
    func existingReferences(_ references: Set<String>) -> Set<String> {
        core.existingReferences(references)
    }

    /// 从侧边栏之外的入口选中引用，如 ⌘0、后退与前进、链接与快捷操作，并请侧边栏把选中的行显示出来。
    func reveal(_ references: Set<String>) {
        let result = core.revealReferences(references)
        revealRequests = result.revealRequests
        applySelectReferencesOutcome(result.outcome, reloads: true)
    }

    /// 切回仓库时恢复分支与提交选择；引用快照到达后再校验引用是否仍存在。列表滚到恢复的选中行，不滚回范围记下的位置。
    func restore(references: Set<String>, commits: Set<String>) {
        let outcome = core.restore(references: references, commits: commits)
        applySelectReferencesOutcome(outcome, reloads: true)
    }

    /// 同步 Rust 侧引用切换返回的选择与滚动偏移，并按需重载提交与变更集。
    func applySelectReferencesOutcome(
        _ outcome: HeadlessHistorySelectReferencesOutcome,
        reloads: Bool
    ) {
        if outcome.changed {
            comparisonBase = nil
            withEngineSync {
                selectedReferences = outcome.selectedReferences
                pendingScroll = outcome.pendingScroll
            }
        }

        if outcome.selectedIDsChanged || selectedIDs != outcome.selectedIDs {
            withEngineSync {
                selectedIDs = outcome.selectedIDs
            }

            loadChanges()
        }

        if reloads, outcome.changed {
            reloadCommits()
        }
    }
}

// MARK: - Private Reference Tasks

extension RepositoryHistoryState {
    /// 将引用读取委托给 Rust 核心，并用 `activities.recordRead` 保持分支与远端增量记录完全一致。
    private static func loadReferences(
        runner: GitRunner,
        ticket: HeadlessHistoryReferenceRefreshTicket,
        core: HeadlessHistoryStateEngine,
        activities: RepositoryActivities
    ) async throws -> HeadlessPreparedHistoryReferenceRefresh {
        let location = runner.location

        return try await activities.recordRead(
            [
                .read(.branches),
                .read(.remotes),
                .read(.tags),
            ],
            in: location,
            records: ticket.records,
            results: { prepared in
                guard let snapshot = prepared.snapshot else {
                    return [nil, nil, nil]
                }

                let branchChanges = await activities.changes(
                    of: .branches,
                    items: ActivityInventory.branches(in: snapshot, divergence: prepared.divergence),
                    in: location
                )

                let remoteChanges = await activities.changes(
                    of: .remotes,
                    items: ActivityInventory.remotes(in: snapshot),
                    in: location
                )

                return [
                    .readChanges(branchChanges),
                    .readChanges(remoteChanges),
                    nil,
                ]
            }
        ) {
            try await runner.remote?.requireBundledWrapper()
            let ffiRunner = runner.ffi

            return try await withRustCancellation { token in
                try await core.prepareReferenceRefresh(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }
        }
    }

    /// 启动一次异步引用读取任务并在完成后补跑期间合并进来的刷新。
    private func startReferenceTask(
        ticket: HeadlessHistoryReferenceRefreshTicket,
        runner: GitRunner
    ) {
        referenceTask = Task { [weak self] in
            await self?.performReferenceTask(ticket: ticket, runner: runner)
        }
    }

    /// 异步执行引用读取、加载父分支分叉度并处理队列里的补刷票据。
    private func performReferenceTask(
        ticket: HeadlessHistoryReferenceRefreshTicket,
        runner: GitRunner
    ) async {
        let activities = activities
        let core = core

        do {
            let prepared = try await Self.loadReferences(
                runner: runner,
                ticket: ticket,
                core: core,
                activities: activities
            )

            guard core.snapshot.generation == Int(ticket.generation), !Task.isCancelled else {
                core.failReferenceRefresh(ticket: ticket)
                return
            }

            let result = try core.commitReferenceRefresh(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            if result.outcome.applied {
                applyReferenceResult(result)
            }

            let ffiRunner = runner.ffi
            let preparedParents = try? await withRustCancellation { token in
                await core.prepareParentDivergences(
                    runner: ffiRunner,
                    generation: ticket.generation,
                    cancelToken: token
                )
            }

            guard core.snapshot.generation == Int(ticket.generation), !Task.isCancelled else {
                return
            }

            let parents = preparedParents.flatMap {
                core.commitParentDivergences(
                    generation: ticket.generation,
                    prepared: $0,
                    cancelled: false
                )
            }

            parentDivergence = parents ?? [:]
        } catch {
            core.failReferenceRefresh(ticket: ticket)

            guard core.snapshot.generation == Int(ticket.generation), !Task.isCancelled else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
            onFailure?(error)
        }

        guard core.snapshot.generation == Int(ticket.generation) else {
            return
        }

        referenceTask = nil

        if let nextTicket = core.finishReferenceRefresh(generation: ticket.generation), let activeRunner = self.runner {
            startReferenceTask(ticket: nextTicket, runner: activeRunner)
        }
    }

    /// 把 Rust 引用状态应用结果同步到 Swift `@Observable` 镜像属性并按需触发列表重载。
    private func applyReferenceResult(_ result: HeadlessHistoryReferenceReadResult) {
        snapshot = result.snapshot
        onSnapshotChanged?(result.snapshot)
        branch = core.branchStatus
        divergence = result.divergence
        conditions = result.outcome.conditions

        if result.outcome.selectedReferencesChanged {
            let snap = core.snapshot
            comparisonBase = nil
            withEngineSync {
                selectedReferences = snap.selectedReferences
                selectedIDs = snap.selectedIDs
                pendingScroll = snap.pendingScroll
            }
        }

        if result.outcome.restoreFailed {
            onRestoreFailure?()
        }

        if result.outcome.shouldReloadCommits {
            reloadCommits(records: result.outcome.reloadRecords, refreshing: true)
        }

        if let pending = pendingLookupCheck, result.outcome.pendingLookupID == pending.id {
            pendingLookupCheck = nil
            confirmLookup(pending.id, then: pending.proceed)
        }
    }
}
