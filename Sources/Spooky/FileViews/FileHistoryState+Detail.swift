import Foundation
import SpookyCoreBindings
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - File History Detail

extension FileHistoryState {
    /// 可见时间线行只准备对象能力，不预读每个提交的补丁。
    func prepareTarget(_ commit: HistoryCommit) {
        guard let runner, targetTasks[commit.id] == nil, let ticket = core.prepareTarget(commitID: commit.id) else {
            return
        }

        targetTasks[commit.id] = Task { [weak self] in
            await self?.performPrepareTarget(for: commit.id, ticket: ticket, runner: runner)
        }
    }

    /// 已知目录范围只重读可见补丁；单文件重读当前模式。
    func reloadDiffs() {
        if directory.commit != nil {
            directory.reloadDiffs()
        } else {
            loadDetail()
        }
    }

    /// 读取所选提交的对象能力，再决定单文件内容或完整目录变更。
    ///
    /// - Parameters:
    ///   - showLarge: 是否放行超过阈值的大 Diff。
    ///   - records: 是否记进 Activity。
    ///   - refreshing: HEAD 移动后重读已显示的详情：不先清空、不显示读取中，读到的与已显示的相同时不替换，失败时保留已显示的内容。
    func loadDetail(showLarge: Bool = false, records: Bool = true, refreshing: Bool = false) {
        detailTask?.cancel()
        detailTask = nil

        let prepared = core.prepareLoadDetail(
            showLarge: showLarge,
            records: records,
            refreshing: refreshing
        )

        if prepared.cleared {
            directory.resetMirrorFromEngine()
            diff = nil
            content = nil
            detailFailure = nil
            isLoadingDetail = false
        }

        guard let runner, let ticket = prepared.ticket else {
            return
        }

        if !refreshing {
            isLoadingDetail = true
        }

        detailTask = Task { [weak self] in
            await self?.performLoadDetail(
                ticket: ticket,
                runner: runner,
                refreshing: refreshing
            )
        }
    }
}

// MARK: - Private

extension FileHistoryState {
    /// 异步执行可见时间线行的对象能力读取。
    private func performPrepareTarget(
        for commitID: String,
        ticket: FfiFileHistoryTargetTicket,
        runner: GitRunner
    ) async {
        let core = core

        do {
            let prepared = try await runner.withHistoryFFI { ffiRunner, token in
                try await core.prepareTargetRead(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            guard !Task.isCancelled else {
                _ = core.failTargetRead(ticket: ticket)
                return
            }

            if
                let target = core.commitTargetRead(
                    ticket: ticket,
                    prepared: prepared,
                    cancelled: false
                )
            {
                targets[commitID] = target
            }
        } catch {
            let stillCurrent = core.failTargetRead(ticket: ticket)

            guard stillCurrent, !Task.isCancelled else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
        }

        guard !Task.isCancelled else {
            return
        }

        targetTasks[commitID] = nil
    }

    /// 异步执行所选提交的详情读取并按结果写回界面镜像字段。
    private func performLoadDetail(
        ticket: HeadlessFileHistoryDetailTicket,
        runner: GitRunner,
        refreshing: Bool
    ) async {
        let operation: OperationDescriptor = ticket.mode == .diff ? .read(.commitDiffs) : .read(.blob)
        let core = core

        do {
            let prepared = try await activities.recordRead(
                [operation],
                in: runner.location,
                records: ticket.records
            ) {
                try await runner.withHistoryFFI { ffiRunner, token in
                    try await core.prepareDetailRead(
                        runner: ffiRunner,
                        ticket: ticket,
                        cancelToken: token
                    )
                }
            }

            guard !Task.isCancelled else {
                _ = core.failDetailRead(ticket: ticket, cancelled: true)
                return
            }

            let outcome = try core.commitDetailRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else {
                return
            }

            if let target = outcome.target {
                targets[outcome.commitID] = target
            }

            if outcome.switchedToDiff {
                detailMode = .diff
                return
            }

            applyDetailOutcome(outcome, runner: runner, activities: activities)
            isLoadingDetail = false
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let stillValid = core.failDetailRead(ticket: ticket, cancelled: cancelled)

            guard stillValid, !cancelled else {
                return
            }

            // 刷新时的重读失败不盖住已显示的详情
            if !refreshing || (diff == nil && content == nil && directory.commit == nil) {
                detailFailure = CoreFailure(error: error, opening: false, location: runner.location)
            }

            isLoadingDetail = false
        }
    }

    /// 仅在字段实质变化时写回 `@Observable` 属性，避免刷新时触发多余视图重算。
    private func applyDetailOutcome(
        _ outcome: HeadlessFileHistoryDetailOutcome,
        runner: GitRunner,
        activities: RepositoryActivities
    ) {
        if outcome.diffModified {
            diff = outcome.diff
        }

        if outcome.contentModified {
            content = outcome.content
        }

        if outcome.failureCleared {
            detailFailure = nil
        }

        if outcome.directoryOpened {
            directory.syncFromEngineOpen(runner: runner, activities: activities)
        }
    }
}
