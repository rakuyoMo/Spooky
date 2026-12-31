import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - Diff

extension RevisionComparisonState {
    /// 展开文件时才读取它的补丁；放行大 Diff 只影响这个文件。
    ///
    /// - Parameters:
    ///   - path: 文件路径。
    ///   - showLarge: 是否放行超过阈值的大 Diff。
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
            fileOrder: filteredChanges.map(\.path)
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
        diffs = [:]
        diffFailures = [:]

        enqueueDiffBatch(core.reloadDiffs())
    }

    /// 全部展开时逐个读取可见文件补丁，全部收起不丢弃已读的补丁；文件搜索生效时仅操作当前可见文件。
    func expandAll(_ expanded: Bool) {
        let pathsToLoad = core.expandAll(expanded)

        withEngineSync {
            expandedPaths = core.expandedPaths
        }

        if expanded {
            enqueueDiffBatch(pathsToLoad)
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

    /// 由调度器派发单文件比较补丁异步读取；跳过或无可执行票据时返回 `false` 立即归还并发槽位。
    func startScheduledDiff(path: String, showLarge: Bool, token: UInt64) -> Bool {
        guard let runner, let ticket = core.prepareLoadDiff(path: path, showLarge: showLarge) else {
            return false
        }

        diffTasks[path]?.cancel()
        diffFailures[path] = nil
        activeDiffTasks[path] = ActiveDiffTask(token: token, showLarge: showLarge)

        diffTasks[path] = Task { [weak self] in
            await self?.performLoadDiff(path: path, token: token, runner: runner, ticket: ticket)
        }

        return true
    }

    /// 异步执行单文件补丁读取并同步状态；退出前同步归还调度槽位。
    private func performLoadDiff(
        path: String,
        token: UInt64,
        runner: GitRunner,
        ticket: HeadlessComparisonDiffTicket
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

            guard !Task.isCancelled else {
                _ = core.failDiffRead(ticket: ticket)
                return
            }

            let diff = try core.commitDiffRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            if let diff {
                diffs[path] = diff
            }
        } catch {
            let shouldReport = core.failDiffRead(ticket: ticket)

            if shouldReport {
                let cancelled = Task.isCancelled
                    || error is CancellationError
                    || ((error as? GitError)?.isCancelled ?? false)

                if !cancelled {
                    diffFailures[path] = CoreFailure(
                        error: error,
                        opening: false,
                        location: runner.location
                    )
                }
            }
        }
    }
}
