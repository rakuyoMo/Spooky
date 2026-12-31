import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - Diff

extension RepositoryStashState {
    /// 展开时才读取文件补丁；放行大 Diff 只影响当前储藏的当前文件。
    func loadDiff(_ path: String, showLarge: Bool = false) {
        guard runner != nil else {
            return
        }

        if !showLarge, diffs[path] != nil {
            return
        }

        // 同路径的大 Diff 放行读取已在途时直接去重，避免连续双击撤销有效读取。
        if showLarge, let active = activeDiffTasks[path], active.showLarge {
            return
        }

        if showLarge {
            diffTasks[path]?.cancel()
            diffTasks.removeValue(forKey: path)
            activeDiffTasks.removeValue(forKey: path)
            diffScheduler.cancelInFlight(path)
        }

        diffScheduler.enqueue([(path: path, request: showLarge)], immediate: true)
    }

    /// 响应变更集滚动容器上报的视口与预载区展开文件，优先派发可见区补丁。
    ///
    /// - Parameters:
    ///   - visible: 当前视口内的展开文件路径。
    ///   - overscan: 近邻预加载区内的展开文件路径。
    func updateDiffPriority(visible: [String], overscan: [String]) {
        diffScheduler.updatePriority(
            visible: visible,
            overscan: overscan,
            fileOrder: changes.map(\.file.path)
        )
    }

    /// 上下文行数或忽略空白改变后丢弃已读的补丁，重新读取展开的文件。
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

    /// 所选储藏里一个文件的纯值补丁描述符，不含平台视图类型；没有选中储藏或文件不在变更里时为空。
    func diffDescriptor(path: String) -> CommitFileDiffDescriptor? {
        core.diffDescriptor(path: path)
    }

    /// 全部展开或收起；补丁仍逐文件按需读取。
    func expandAll(_ expanded: Bool) {
        let outcome = core.expandAll(expanded)

        withEngineSync {
            expandedPaths = outcome.expandedPaths
        }

        if expanded {
            enqueueDiffBatch(outcome.pathsToLoad)
        }
    }

    /// 批量将展开路径交由调度器统一按视口优先级排空。
    func enqueueDiffBatch(_ paths: [String]) {
        guard runner != nil, !paths.isEmpty else {
            return
        }

        let candidates = paths.filter { diffs[$0] == nil }

        guard !candidates.isEmpty else {
            return
        }

        diffScheduler.enqueue(candidates.map { (path: $0, request: false) }, immediate: false)
    }

    /// 由调度器派发单文件储藏补丁异步读取；跳过或无可执行票据时返回 `false` 立即归还并发槽位。
    func startScheduledDiff(path: String, showLarge: Bool, token: UInt64) -> Bool {
        guard let runner, let ticket = core.beginLoadDiff(path: path, showLarge: showLarge) else {
            return false
        }

        diffTasks[path]?.cancel()
        loadingPaths.insert(path)
        diffFailures[path] = nil
        activeDiffTasks[path] = ActiveDiffTask(token: token, showLarge: showLarge)

        diffTasks[path] = Task { [weak self] in
            await self?.performLoadDiff(path: path, token: token, runner: runner, ticket: ticket)
        }

        return true
    }

    /// 在 `prepareDiffRead` 返回后同步提交单文件储藏补丁或走取消收尾，确保双侧 `loadingPaths` 同步收敛。
    func applyPreparedDiffRead(
        path: String,
        runner: GitRunner,
        ticket: HeadlessStashDiffTicket,
        prepared: HeadlessPreparedStashDiff
    ) throws {
        guard !Task.isCancelled else {
            handleDiffFailure(
                path: path,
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

        if let diff = outcome.diff {
            diffs[path] = diff
        }
    }
}

// MARK: - Private

extension RepositoryStashState {
    /// 异步执行单文件储藏补丁读取并同步展示字段；退出前同步归还调度槽位以保持 `activeTasks` 接力。
    private func performLoadDiff(
        path: String,
        token: UInt64,
        runner: GitRunner,
        ticket: HeadlessStashDiffTicket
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
                runner: runner,
                ticket: ticket,
                prepared: prepared
            )
        } catch {
            handleDiffFailure(
                path: path,
                runner: runner,
                ticket: ticket,
                error: error
            )
        }
    }

    /// 统一处理单文件储藏补丁取消或失败收尾，分别按无头引擎反馈同步移除 `loadingPaths` 与按需记录错误。
    private func handleDiffFailure(
        path: String,
        runner: GitRunner,
        ticket: HeadlessStashDiffTicket,
        error: any Error
    ) {
        let cancelled = Task.isCancelled
            || error is CancellationError
            || ((error as? GitError)?.isCancelled ?? false)

        let fail = core.failDiffRead(ticket: ticket, cancelled: cancelled)

        if fail.loadingRemoved {
            loadingPaths.remove(path)
        }

        guard fail.shouldReport else {
            return
        }

        diffFailures[path] = CoreFailure(error: error, opening: false, location: runner.location)
    }
}
