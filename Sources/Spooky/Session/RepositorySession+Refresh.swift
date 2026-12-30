import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - Refresh & Context Loading

extension RepositorySession {
    /// 读取状态；本机仓库与完整刷新重读全部视图数据，服务器轮询只在状态或所选文件内容变化时连带读取。
    ///
    /// - Parameter full: 是否重读身份、引用、历史与 Diff；写入完成、重连、重新激活和手动刷新使用完整刷新，只有它的读取记进 Activity。
    func refresh(full: Bool = false) {
        guard let repository else {
            return
        }

        let beginOutcome = engineHandle.beginRefresh(full: full, loadsDetails: loadsRepositoryDetails)

        switch beginOutcome {
        case .blocked:
            return

        case .coalesced:
            return

        case .started(let ticket):
            isRefreshing = true
            failure = nil
            bumpEngineRevision()

            if loadsRepositoryDetails {
                startProductionRefresh(ticket: ticket, in: repository)
            } else {
                startCustomRefresh(ticket: ticket, in: repository)
            }
        }
    }

    /// 生产快路径刷新：后台 Tokio 读取状态与探测哈希，回到 `@MainActor` 再按实时选区同步提交快照。
    private func startProductionRefresh(
        ticket: HeadlessRefreshTicket,
        in repository: RepositoryLocation
    ) {
        let probeRowID = ticket.probeEntry.map { StatusRowID(path: $0.path, kind: $0.kind) }
        let runner = makeRunner(repository)

        refreshTask = Task { [weak self] in
            await self?.runProductionRefreshTask(
                ticket: ticket,
                probeRowID: probeRowID,
                runner: runner,
                in: repository
            )
        }
    }

    /// 执行生产快路径刷新任务并在完成后收尾。
    private func runProductionRefreshTask(
        ticket: HeadlessRefreshTicket,
        probeRowID: StatusRowID?,
        runner: GitRunner,
        in repository: RepositoryLocation
    ) async {
        let handle = engineHandle
        let request = ticket.generation
        let refreshID = ticket.refreshID
        let effectiveFull = ticket.effectiveFull
        let records = ticket.recordsActivity

        do {
            let prepared = try await activities.recordRead(
                [.read(.status)],
                in: repository,
                records: records,
                results: { [.readEntries(Int($0.entryCount()))] }
            ) {
                try await WorkingCopyOperations(runner: runner).withWorkingCopyFFI { token in
                    try await handle.prepareRefreshRead(
                        requestGeneration: request,
                        refreshID: refreshID,
                        runner: runner.ffi,
                        probeRowID: probeRowID,
                        cancelToken: token
                    )
                }
            }

            guard generation == request, !Task.isCancelled else {
                return
            }

            let supplementaryRowIDs = supplementarySelectionRowIDs()

            let outcome = handle.commitPreparedRefresh(
                requestGeneration: request,
                refreshID: refreshID,
                prepared: prepared,
                supplementaryRowIDs: supplementaryRowIDs,
                includePorcelainIfUnchanged: status == nil
            )

            try applyExecutionOutcome(
                outcome,
                in: repository,
                full: effectiveFull,
                records: records
            )
        } catch {
            guard generation == request, !Task.isCancelled else {
                return
            }

            _ = engineHandle.failRefresh(requestGeneration: request, refreshID: refreshID)
            reportRefreshFailure(error, in: repository)
        }

        guard generation == request else {
            return
        }

        finishRefresh(requestGeneration: request, refreshID: refreshID)
    }

    /// 自定义状态源刷新路径（供测试注入 `loadStatus` 闭包使用）。
    private func startCustomRefresh(
        ticket: HeadlessRefreshTicket,
        in repository: RepositoryLocation
    ) {
        let request = ticket.generation
        let refreshID = ticket.refreshID
        let records = ticket.recordsActivity

        refreshTask = Task { [weak self] in
            await self?.runCustomRefreshTask(
                request: request,
                refreshID: refreshID,
                records: records,
                in: repository
            )
        }
    }

    /// 执行自定义状态源刷新任务并在完成后收尾。
    private func runCustomRefreshTask(
        request: Int,
        refreshID: UInt64,
        records: Bool,
        in repository: RepositoryLocation
    ) async {
        do {
            let loaded = try await activities.recordRead(
                [.read(.status)],
                in: repository,
                records: records,
                results: { [.readEntries($0.entries.count)] }
            ) { [loadStatus] in
                try await loadStatus(repository)
            }

            guard generation == request, !Task.isCancelled else {
                return
            }

            applyCustomStatusOutcome(
                loaded,
                request: request,
                refreshID: refreshID,
                records: records
            )
        } catch {
            guard generation == request, !Task.isCancelled else {
                return
            }

            _ = engineHandle.failRefresh(requestGeneration: request, refreshID: refreshID)
            reportRefreshFailure(error, in: repository)
        }

        guard generation == request else {
            return
        }

        finishRefresh(requestGeneration: request, refreshID: refreshID)
    }

    /// 刷新成功后按需重读其余视图数据：状态变化或完整刷新时重读身份、提交配置、引用、储藏与补充清单，所选文件内容变化时另外重读 Diff。
    ///
    /// - Parameter records: 重读的引用、历史、储藏、子模块、工作树、嵌套仓库与 Diff 是否记进 Activity，与引起它的刷新相同。
    func loadDetails(
        of status: WorkingCopyStatus,
        in repository: RepositoryLocation,
        full: Bool,
        records: Bool,
        statusChanged: Bool,
        contentChanged: Bool
    ) {
        if full || statusChanged {
            loadContext()
            loadCommitConfiguration()
            loadSVNRemotes(in: repository)
            history.refresh(
                status: status,
                runner: makeRunner(repository),
                reload: full,
                records: records
            )

            stashes.refresh(runner: makeRunner(repository), records: records)
            submodules.refresh(runner: makeRunner(repository), records: records)
            worktrees.refresh(runner: makeRunner(repository), records: records)
            nestedRepositories.refresh(
                runner: makeRunner(repository).allowingInteraction(false),
                records: records
            )
            loadWorkingTreeFiles()
        }

        if full || statusChanged || contentChanged {
            loadDiff(records: records)
        }
    }

    /// 刷新失败时撤回临时勾选并报告错误：取消不报告，断线交给重连，其余错误交给窗口呈现。
    func reportRefreshFailure(_ error: Error, in repository: RepositoryLocation) {
        // 保留旧快照，错误反馈与数据展示互不覆盖。
        dropStagingOverrides()

        guard (error as? GitError)?.isCancelled != true, !(error is CancellationError) else {
            return
        }

        let failure = CoreFailure(error: error, opening: false, location: repository)
        logRefreshFailure(failure)
        reportReadFailure(error, failure)
    }

    /// 记下读取失败：断线由连接横幅和重连接管，不额外弹出 sheet；其余错误交给窗口按它当前的显示处理。
    func reportReadFailure(_ error: any Error, _ failure: CoreFailure) {
        self.failure = failure

        if error is RemoteConnectionError {
            reconnect()
        } else {
            onReadFailure?(error, failure)
        }
    }

    /// 身份与状态加载失败仍展示诊断，不能误把未知状态当成普通改动。
    func loadContext() {
        guard let repository else { return }

        // 正在读取时合并请求，结束后按那时的 HEAD 再读一次：正在进行的读取可能早于刚结束的 Git 命令
        guard contextTask == nil else {
            pendingContext = true
            return
        }

        pendingContext = false
        let ticket = engineHandle.beginContextRead()
        let request = ticket.generation
        let head = status?.branch.oid
        let service = WorkingCopyOperations(runner: makeRunner(repository))

        // 这次读取开始前已经解决的冲突都会出现在读到的 resolve-undo 记录里
        let covered = ticket.pendingResolvedPaths

        contextTask = Task { [weak self] in
            do {
                let (context, ffiContext) = try await service.rawContext(head: head)

                guard let self, generation == request, !Task.isCancelled else { return }

                self.context = context
                _ = engineHandle.applyContext(
                    requestGeneration: request,
                    coveredResolved: covered,
                    context: ffiContext
                )
                syncCommitContextFromEngine()
            } catch {
                guard let self, generation == request, !Task.isCancelled else { return }

                let failure = CoreFailure(error: error, opening: false, location: repository)
                reportReadFailure(error, failure)
            }

            guard let self, generation == request else { return }
            contextTask = nil

            // 被写入取消的读取不补做，写入结束后的完整刷新会重读
            if pendingContext, !Task.isCancelled { loadContext() }
        }
    }
}
