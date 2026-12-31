import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - Diff

extension RepositoryHistoryState {
    /// 排队等待派发的单文件补丁读取参数。
    struct PendingDiffRequest: Equatable {
        /// 是否放行超过大 Diff 阈值的文件。
        let showLarge: Bool

        /// 是否为后台刷新重读（保留旧补丁且不显示加载占位）。
        let refreshing: Bool
    }

    /// 在途单文件补丁任务的调度令牌与读取意图，用于同路径去重与收尾身份校验。
    struct ActiveDiffTask: Equatable {
        /// 调度器分配的单调派发令牌。
        let token: UInt64

        /// 本次在途任务是否已放行大 Diff。
        let showLarge: Bool

        /// 本次在途任务是否为后台刷新重读。
        let refreshing: Bool
    }

    /// 仅当前变更集的每个文件都展开时成立，忽略残留的其它身份。
    var allItemsExpanded: Bool {
        _ = changes
        _ = expandedPaths
        _ = fileSearchKind
        _ = fileSearchText
        return core.allItemsExpanded
    }

    /// 右侧详情列出变更文件的顺序：按路径不分大小写排序，只差大小写的路径按字节序；整页详情按 `changes` 的 Git 输出顺序。
    var pathOrderedChanges: [CommitFileChange] {
        _ = changes
        _ = fileSearchKind
        _ = fileSearchText
        return core.pathOrderedChanges
    }

    /// 当前提交里一个文件的纯值补丁描述符，不含平台视图类型；没有选中提交或文件不在变更里时为空。
    func diffDescriptor(path: String) -> CommitFileDiffDescriptor? {
        core.diffDescriptor(path: path)
    }

    /// 整页详情打开或变更集读完时，选中首个可见文件；已有选择被搜索隐藏时会清除。
    func selectFirstPageFile() {
        let next = core.selectFirstPageFile()

        if selectedPath != next {
            withEngineSync {
                selectedPath = next
            }

            if let next {
                loadDiff(next)
            }
        }
    }

    /// 搜索隐藏当前整页详情选中的文件时清除选择，不为筛选结果读取新补丁。
    func reconcileSelectedPathWithFileSearch() {
        let outcome = core.reconcileSelectedPathWithFileSearch()

        if outcome.changed {
            withEngineSync {
                selectedPath = outcome.selectedPath
            }
        }
    }

    /// 单选变化后丢弃上一提交的补丁，元信息直接复用列表记录。
    func loadChanges() {
        cancelDetailTasks()
        resetDetailMirrorFields()

        guard let runner, let ticket = core.prepareLoadChanges() else {
            return
        }

        isLoadingChanges = true
        runChangesTask(runner: runner, ticket: ticket)
    }

    /// 刷新后重读同一提交的变更集：不清空已显示的内容，读到的与现有的不同才替换；展开与选中的文件随后在后台重读补丁。
    ///
    /// 这个提交的变更集还没有读出时从头读取。
    func reloadChanges() {
        guard let runner, let commit = selectedCommit, loadedChangesID == commit.id else {
            loadChanges()
            return
        }

        changeTask?.cancel()
        changeTask = nil

        guard let ticket = core.prepareReloadChanges() else {
            return
        }

        runChangesTask(runner: runner, ticket: ticket)
    }

    /// 展开时才取文件补丁，放行大 Diff 只影响当前提交的当前文件。
    ///
    /// - Parameters:
    ///   - path: 文件路径。
    ///   - showLarge: 是否放行超过阈值的大 Diff。
    ///   - refreshing: 刷新后重读已显示的补丁：不显示读取中，读到的与现有的相同时不替换，失败时保留现有的补丁。
    func loadDiff(_ path: String, showLarge: Bool = false, refreshing: Bool = false) {
        guard runner != nil else {
            return
        }

        if !showLarge, !refreshing, diffs[path] != nil {
            return
        }

        // 同路径的大 Diff 放行前景读取已在途时直接去重，避免连续双击撤销有效传输。
        if showLarge, !refreshing, let active = activeDiffTasks[path], active.showLarge, !active.refreshing {
            return
        }

        if showLarge || refreshing {
            diffTasks[path]?.cancel()
            diffTasks.removeValue(forKey: path)
            activeDiffTasks.removeValue(forKey: path)
            diffScheduler.cancelInFlight(path)
        }

        diffScheduler.enqueue(
            [(path: path, request: PendingDiffRequest(showLarge: showLarge, refreshing: refreshing))],
            immediate: true
        )
    }

    /// 响应变更集滚动容器上报的视口与预载区展开文件，驱动调度器优先派发可见区补丁。
    ///
    /// - Parameters:
    ///   - visible: 当前视口内的展开文件路径。
    ///   - overscan: 近邻预加载区内的展开文件路径。
    func updateDiffPriority(visible: [String], overscan: [String]) {
        diffScheduler.updatePriority(
            visible: visible,
            overscan: overscan,
            fileOrder: pathOrderedChanges.map(\.path)
        )
    }

    /// 上下文行数或忽略空白改变后丢弃已读的补丁，重新读取正在显示的文件。
    func reloadDiffs() {
        diffScheduler.reset(preservingPriority: true)

        for task in diffTasks.values {
            task.cancel()
        }

        diffTasks = [:]
        activeDiffTasks = [:]
        loadingPaths = []
        diffs = [:]
        diffFailures = [:]

        enqueueDiffBatch(core.reloadDiffs())
    }

    /// 全部展开 / 收起与快捷键共用状态，补丁仍逐文件按需读取。
    func expandAll(_ expanded: Bool) {
        let outcome = core.expandAll(expanded)

        withEngineSync {
            expandedPaths = outcome.expandedPaths
        }

        if expanded {
            enqueueDiffBatch(outcome.pathsToLoad)
        }
    }

    /// 取消当前提交变更集与各文件补丁的在途读取任务。
    func cancelDetailTasks() {
        diffScheduler.reset()

        changeTask?.cancel()
        changeTask = nil

        for task in diffTasks.values {
            task.cancel()
        }

        diffTasks = [:]
        activeDiffTasks = [:]
    }

    /// 由调度器派发单文件补丁异步读取；跳过或无可执行票据时返回 `false` 立即归还并发槽位。
    func startScheduledDiff(
        path: String,
        request: PendingDiffRequest,
        token: UInt64
    ) -> Bool {
        guard
            let runner,
            let ticket = core.prepareLoadDiff(
                path: path,
                showLarge: request.showLarge,
                refreshing: request.refreshing
            )
        else {
            return false
        }

        diffTasks[path]?.cancel()

        if !request.refreshing {
            loadingPaths.insert(path)

            if diffFailures[path] != nil {
                diffFailures[path] = nil
            }
        }

        activeDiffTasks[path] = ActiveDiffTask(
            token: token,
            showLarge: request.showLarge,
            refreshing: request.refreshing
        )
        diffTasks[path] = Task { [weak self] in
            await self?.performLoadDiff(
                path: path,
                token: token,
                refreshing: request.refreshing,
                runner: runner,
                ticket: ticket
            )
        }

        return true
    }

    /// 清空变更集、补丁、展开与文件行选区的表现层镜像字段。
    func resetDetailMirrorFields() {
        withEngineSync {
            changes = []
            expandedPaths = []
            selectedPath = nil
        }

        loadedChangesID = nil
        changesFailure = nil
        diffs = [:]
        diffFailures = [:]
        loadingPaths = []
        fileSelection = ChangesetFileSelection()
        isLoadingChanges = false
    }
}

// MARK: - Private

extension RepositoryHistoryState {
    /// 启动变更集读取任务并在主线程同步首次加载或后台刷新结果。
    private func runChangesTask(
        runner: GitRunner,
        ticket: HeadlessHistoryChangesTicket
    ) {
        changeTask = Task { [weak self] in
            await self?.performLoadChanges(runner: runner, ticket: ticket)
        }
    }

    /// 异步执行提交变更集读取并同步首次加载或后台刷新结果。
    private func performLoadChanges(
        runner: GitRunner,
        ticket: HeadlessHistoryChangesTicket
    ) async {
        let core = core

        do {
            let prepared = try await runner.withHistoryFFI { ffiRunner, token in
                try await core.prepareChangesRead(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            guard !Task.isCancelled else {
                _ = core.failChangesRead(ticket: ticket, cancelled: true)
                return
            }

            let outcome = core.commitChangesRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else {
                return
            }

            applyChangesOutcome(outcome, commitID: ticket.commitID)
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let shouldReport = core.failChangesRead(ticket: ticket, cancelled: cancelled)

            if shouldReport {
                changesFailure = CoreFailure(
                    error: error,
                    opening: false,
                    location: runner.location
                )
            }

            let snap = core.snapshot

            if
                snap.generation == Int(ticket.generation),
                snap.selectedCommit?.id == ticket.commitID
            {
                isLoadingChanges = snap.isLoadingChanges
                changeTask = nil
            }
        }
    }

    /// 将无头状态机结算后的变更集结果同步到表现层镜像字段并按需加载补丁。
    private func applyChangesOutcome(
        _ outcome: HeadlessHistoryChangesOutcome,
        commitID: String
    ) {
        if outcome.changesModified {
            withEngineSync {
                changes = outcome.changes
            }

            fileSelection = fileSelection.retaining(outcome.changes.map(\.path))
        }

        if !outcome.refreshing {
            loadedChangesID = commitID
            changesFailure = nil
            isLoadingChanges = false
        }

        if outcome.expandedPathsModified {
            withEngineSync {
                expandedPaths = outcome.expandedPaths
            }
        }

        if outcome.selectedPathChanged {
            withEngineSync {
                selectedPath = outcome.selectedPath
            }
        }

        if outcome.changesModified || outcome.diffsPruned || outcome.diffFailuresPruned {
            let validPaths = Set(outcome.changes.map(\.path))

            if outcome.diffsPruned {
                diffs = diffs.filter { validPaths.contains($0.key) }
            }

            if outcome.diffFailuresPruned {
                diffFailures = diffFailures.filter { validPaths.contains($0.key) }
            }

            if outcome.changesModified, !loadingPaths.isEmpty {
                loadingPaths = loadingPaths.intersection(validPaths)
            }
        }

        changeTask = nil

        if !outcome.refreshing, let selectedPath {
            loadDiff(selectedPath)
        }

        if !outcome.autoExpandPaths.isEmpty {
            enqueueDiffBatch(outcome.autoExpandPaths)
        }

        if !outcome.refreshDiffTargets.isEmpty {
            enqueueRefreshDiffBatch(outcome.refreshDiffTargets)
        }
    }

    /// 批量将展开路径交由调度器统一按视口优先级排空，避免按字母序抢占并发槽位。
    private func enqueueDiffBatch(_ paths: [String]) {
        guard runner != nil, !paths.isEmpty else {
            return
        }

        let candidates = paths.filter { diffs[$0] == nil }

        guard !candidates.isEmpty else {
            return
        }

        let items = candidates.map {
            (path: $0, request: PendingDiffRequest(showLarge: false, refreshing: false))
        }
        diffScheduler.enqueue(items, immediate: false)
    }

    /// 后台刷新重读一批已显示文件补丁时，先取消同路径旧任务再交由调度器按视口优先级派发。
    private func enqueueRefreshDiffBatch(_ targets: [HeadlessHistoryRefreshDiffTarget]) {
        guard runner != nil, !targets.isEmpty else {
            return
        }

        var items: [(path: String, request: PendingDiffRequest)] = []
        items.reserveCapacity(targets.count)

        for target in targets {
            diffTasks[target.path]?.cancel()
            diffTasks.removeValue(forKey: target.path)
            activeDiffTasks.removeValue(forKey: target.path)
            diffScheduler.cancelInFlight(target.path)

            items.append(
                (
                    path: target.path,
                    request: PendingDiffRequest(showLarge: target.showLarge, refreshing: true)
                )
            )
        }

        diffScheduler.enqueue(items, immediate: false)
    }

    /// 异步执行单文件补丁读取并同步缓存与失败状态；退出前同步归还调度槽位以保持 `activeTasks` 连续接力。
    private func performLoadDiff(
        path: String,
        token: UInt64,
        refreshing: Bool,
        runner: GitRunner,
        ticket: HeadlessHistoryDiffTicket
    ) async {
        defer {
            if activeDiffTasks[path]?.token == token {
                activeDiffTasks.removeValue(forKey: path)
                diffTasks.removeValue(forKey: path)
            }

            diffScheduler.finish(path, token: token)
        }

        let core = core

        do {
            let prepared = try await runner.withHistoryFFI { ffiRunner, token in
                try await core.prepareDiffRead(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            try applyPreparedDiffRead(
                path: path,
                refreshing: refreshing,
                runner: runner,
                ticket: ticket,
                prepared: prepared
            )
        } catch {
            handleDiffFailure(
                path: path,
                refreshing: refreshing,
                runner: runner,
                ticket: ticket,
                error: error
            )
        }
    }

    /// 在 `prepareDiffRead` 返回后同步提交单文件补丁或走取消收尾，确保双侧 `loadingPaths` 同步收敛。
    func applyPreparedDiffRead(
        path: String,
        refreshing: Bool,
        runner: GitRunner,
        ticket: HeadlessHistoryDiffTicket,
        prepared: HeadlessPreparedHistoryDiff
    ) throws {
        guard !Task.isCancelled else {
            handleDiffFailure(
                path: path,
                refreshing: refreshing,
                runner: runner,
                ticket: ticket,
                error: CancellationError()
            )
            return
        }

        let outcome = try core.commitDiffRead(
            ticket: ticket,
            prepared: prepared,
            cancelled: false
        )

        if outcome.loadingRemoved {
            loadingPaths.remove(path)
        }

        guard outcome.applied else {
            return
        }

        if outcome.diffModified, let diff = outcome.diff, diffs[path] != diff {
            diffs[path] = diff
        }

        if outcome.failureCleared, diffFailures[path] != nil {
            diffFailures[path] = nil
        }
    }

    /// 统一处理单文件补丁读取取消或失败收尾，按无头引擎返回的 `loadingRemoved` 同步移除 `loadingPaths`。
    private func handleDiffFailure(
        path: String,
        refreshing: Bool,
        runner: GitRunner,
        ticket: HeadlessHistoryDiffTicket,
        error: any Error
    ) {
        let cancelled = Task.isCancelled
            || error is CancellationError
            || ((error as? GitError)?.isCancelled ?? false)

        let fail = core.failDiffRead(ticket: ticket, cancelled: cancelled)

        if fail.loadingRemoved {
            loadingPaths.remove(path)
        }

        if fail.applied, fail.shouldReport, !refreshing || diffs[path] == nil {
            diffFailures[path] = CoreFailure(
                error: error,
                opening: false,
                location: runner.location
            )
        }
    }
}
