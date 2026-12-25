import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - Diff

extension RepositoryHistoryState {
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
        guard
            let runner,
            let ticket = core.prepareLoadDiff(
                path: path,
                showLarge: showLarge,
                refreshing: refreshing
            )
        else { return }

        diffTasks[path]?.cancel()

        if !refreshing {
            loadingPaths.insert(path)

            if diffFailures[path] != nil {
                diffFailures[path] = nil
            }
        }

        diffTasks[path] = Task { [weak self] in
            await self?.performLoadDiff(
                path: path,
                refreshing: refreshing,
                runner: runner,
                ticket: ticket
            )
        }
    }

    /// 上下文行数或忽略空白改变后丢弃已读的补丁，重新读取正在显示的文件。
    func reloadDiffs() {
        for task in diffTasks.values {
            task.cancel()
        }

        diffTasks = [:]
        loadingPaths = []
        diffs = [:]
        diffFailures = [:]

        for path in core.reloadDiffs() {
            loadDiff(path)
        }
    }

    /// 全部展开 / 收起与快捷键共用状态，补丁仍逐文件按需读取。
    func expandAll(_ expanded: Bool) {
        let outcome = core.expandAll(expanded)

        withEngineSync {
            expandedPaths = outcome.expandedPaths
        }

        for path in outcome.pathsToLoad {
            loadDiff(path)
        }
    }

    /// 取消当前提交变更集与各文件补丁的在途读取任务。
    func cancelDetailTasks() {
        changeTask?.cancel()
        changeTask = nil

        for task in diffTasks.values {
            task.cancel()
        }

        diffTasks = [:]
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

        if outcome.diffsPruned || outcome.diffFailuresPruned {
            let validPaths = Set(outcome.changes.map(\.path))

            if outcome.diffsPruned {
                diffs = diffs.filter { validPaths.contains($0.key) }
            }

            if outcome.diffFailuresPruned {
                diffFailures = diffFailures.filter { validPaths.contains($0.key) }
            }
        }

        changeTask = nil

        if !outcome.refreshing, let selectedPath {
            loadDiff(selectedPath)
        }

        for path in outcome.autoExpandPaths {
            loadDiff(path)
        }

        for target in outcome.refreshDiffTargets {
            loadDiff(target.path, showLarge: target.showLarge, refreshing: true)
        }
    }

    /// 异步执行单文件补丁读取并同步缓存与失败状态。
    private func performLoadDiff(
        path: String,
        refreshing: Bool,
        runner: GitRunner,
        ticket: HeadlessHistoryDiffTicket
    ) async {
        let core = core

        do {
            let prepared = try await runner.withHistoryFFI { ffiRunner, token in
                try await core.prepareDiffRead(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            guard !Task.isCancelled else {
                _ = core.failDiffRead(ticket: ticket, cancelled: true)
                return
            }

            let outcome = try core.commitDiffRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else {
                return
            }

            if outcome.diffModified, let diff = outcome.diff, diffs[path] != diff {
                diffs[path] = diff
            }

            if outcome.failureCleared, diffFailures[path] != nil {
                diffFailures[path] = nil
            }

            if outcome.loadingRemoved {
                loadingPaths.remove(path)
            }

            diffTasks[path] = nil
        } catch {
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

            if fail.applied || !cancelled {
                diffTasks[path] = nil
            }
        }
    }
}
