import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Session Refresh, Polling, Recovery & Diff View State

extension RepositoryEngineHandle {
    /// 远端服务器是否具备可用的废纸篓程序。
    public var serverHasTrash: Bool {
        ffi.serverHasTrash()
    }

    /// 当前待核对的中断写操作记录（若有）。
    public var interruptedWrite: InterruptedWrite? {
        ffi.interruptedWrite().map(EngineFFI.fromFFI)
    }

    /// 最近一次重连核对记录（若有）。
    public var recovery: RemoteRecoverySnapshot? {
        ffi.recovery().map(EngineFFI.fromFFI)
    }

    /// 当前是否正等待重连核对完成解锁写入。
    public var isAwaitingRecovery: Bool {
        ffi.isAwaitingRecovery()
    }

    /// O(1) 预计算的工作区状态摘要。
    public var workingCopySummary: HeadlessWorkingCopySummary {
        EngineFFI.fromFFI(ffi.workingCopySummary())
    }

    /// 当前是否正在刷新工作区。
    public var isRefreshing: Bool {
        ffi.isRefreshing()
    }

    /// 当前是否正在执行写操作。
    public var isWriting: Bool {
        ffi.isWriting()
    }

    /// 当前仓库写队列是否完全空闲。
    public var isWriteQueueIdle: Bool {
        ffi.isWriteQueueIdle()
    }

    /// 当前工作区整页进度状态（若有）。
    public var workspaceProgress: HeadlessWorkspaceProgressState? {
        ffi.workspaceProgress().map(EngineFFI.fromFFI)
    }

    /// 单文件 Diff 与选中状态快照。
    public var diffViewState: HeadlessDiffViewState {
        EngineFFI.fromFFI(ffi.diffViewState())
    }

    /// 当前远端自适应轮询状态的只读拷贝。
    public var pollingState: HeadlessRemotePollingState {
        EngineFFI.fromFFI(ffi.pollingState())
    }

    /// 返回当前托管的完整工作区状态快照（若有）。
    public func workingCopyStatus() -> WorkingCopyStatus? {
        ffi.workingCopyStatus().map(WorkingCopyStatus.init(ffi:))
    }

    /// 返回最近一次刷新保留的原始 porcelain v2 输出字节（若有）。
    public func workingCopyPorcelain() -> Data? {
        ffi.workingCopyPorcelain()
    }

    /// 返回当前工作区快照对应的规范暂存索引基准指纹（若有）。
    public func stagedIndexBaseline() -> String? {
        ffi.stagedIndexBaseline()
    }

    /// 按索引按需读取单条工作区状态条目。
    public func workingCopyEntry(at index: Int) -> StatusEntry? {
        guard index >= 0 else { return nil }

        return ffi.workingCopyEntry(index: UInt64(index)).map(StatusEntry.init(ffi:))
    }

    /// 按偏移与上限分页切片读取工作区状态条目。
    public func workingCopyEntriesSlice(offset: Int, limit: Int) -> [StatusEntry] {
        guard offset >= 0, limit > 0 else { return [] }

        return ffi.workingCopyEntriesSlice(offset: UInt64(offset), limit: UInt64(limit))
            .map(StatusEntry.init(ffi:))
    }

    /// 登记写入中途因远端断线失败的记录，并启用重连核对解锁门槛。
    public func recordInterruptedWrite(_ record: InterruptedWrite) {
        ffi.recordInterruptedWrite(record: EngineFFI.toFFI(record))
    }

    /// 在重连成功后结算核对快照、更新服务器能力并解除 `awaiting_recovery` 锁定。
    public func completeReconnectionRecovery(
        requestGeneration: Int,
        recovery: RemoteRecoverySnapshot?,
        serverHasTrash: Bool
    ) -> HeadlessReconnectionRecoveryOutcome? {
        guard requestGeneration >= 0 else { return nil }

        return ffi.completeReconnectionRecovery(
            requestGeneration: UInt64(requestGeneration),
            recovery: recovery.map(EngineFFI.toFFI),
            serverHasTrash: serverHasTrash
        )
        .map(EngineFFI.fromFFI)
    }

    /// 尝试发起一次工作区刷新。
    public func beginRefresh(full: Bool, loadsDetails: Bool) -> HeadlessRefreshBeginOutcome {
        EngineFFI.fromFFI(ffi.beginRefresh(full: full, loadsDetails: loadsDetails))
    }

    /// 生产快路径第一阶段：在后台并发读取工作区状态与可选探测哈希并完成解析，不在工作线程修改句柄状态。
    package func prepareRefreshRead(
        requestGeneration: Int,
        refreshID: UInt64,
        runner: FfiGitRunner,
        probeRowID: StatusRowID?,
        cancelToken: FfiCancelToken
    ) async throws -> FfiPreparedRefreshRead {
        // swiftformat:disable acronyms
        try await ffi.prepareRefreshRead(
            requestGeneration: UInt64(max(0, requestGeneration)),
            refreshId: refreshID,
            runner: runner,
            probeRowId: probeRowID.map(EngineFFI.toFFI),
            cancelToken: cancelToken
        )
        // swiftformat:enable acronyms
    }

    /// 生产快路径第二阶段：在 `@MainActor` 同步提交准备好的刷新快照，按实时选区延续状态。
    package func commitPreparedRefresh(
        requestGeneration: Int,
        refreshID: UInt64,
        prepared: FfiPreparedRefreshRead,
        supplementaryRowIDs: [StatusRowID],
        includePorcelainIfUnchanged: Bool
    ) -> HeadlessRefreshExecutionOutcome {
        // swiftformat:disable acronyms
        let outcome = ffi.commitPreparedRefresh(
            requestGeneration: UInt64(max(0, requestGeneration)),
            refreshId: refreshID,
            prepared: prepared,
            supplementaryRowIds: supplementaryRowIDs.map(EngineFFI.toFFI),
            includePorcelainIfUnchanged: includePorcelainIfUnchanged
        )
        // swiftformat:enable acronyms

        let mapped = EngineFFI.fromFFI(outcome)

        if let applied = mapped.applied {
            diffSelections.retireModels(applied.retiredDiffModels)
            diffSelections.syncFromFFIIfNeeded()
        }

        return mapped
    }

    /// 生产快路径：在单次异步调用内从句柄读取缓存的 `probe_entry`、并发执行 `git status` 与工作区哈希探测，
    /// 直接在 Rust 内存内应用快照，仅当状态发生变化或首次加载时回传原始 porcelain 字节。
    package func executeAndApplyRefresh(
        requestGeneration: Int,
        refreshID: UInt64,
        runner: FfiGitRunner,
        probeRowID: StatusRowID?,
        supplementaryRowIDs: [StatusRowID],
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessRefreshExecutionOutcome {
        // swiftformat:disable acronyms
        let outcome = try await ffi.executeAndApplyRefresh(
            requestGeneration: UInt64(max(0, requestGeneration)),
            refreshId: refreshID,
            runner: runner,
            probeRowId: probeRowID.map(EngineFFI.toFFI),
            supplementaryRowIds: supplementaryRowIDs.map(EngineFFI.toFFI),
            cancelToken: cancelToken
        )
        // swiftformat:enable acronyms

        let mapped = EngineFFI.fromFFI(outcome)

        if let applied = mapped.applied {
            diffSelections.retireModels(applied.retiredDiffModels)
            diffSelections.syncFromFFIIfNeeded()
        }

        return mapped
    }

    /// 校验代次与刷新标识后原子替换工作区快照并延续文件选区（存在 `rawPorcelainV2` 时直走 Rust 原文字节解析快路径）。
    public func applyRefreshSnapshot(
        requestGeneration: Int,
        refreshID: UInt64,
        status: WorkingCopyStatus,
        rawPorcelain: Data? = nil,
        supplementaryRows: [StatusEntry] = [],
        probedEntry: StatusEntry? = nil,
        probedHash: String? = nil
    ) -> HeadlessApplyRefreshOutcome? {
        guard requestGeneration >= 0 else { return nil }

        let outcome: FfiApplyRefreshOutcome? =

            // swiftformat:disable acronyms
            if let porcelain = rawPorcelain ?? status.rawPorcelainV2 {
                ffi.applyRefreshPorcelain(
                    requestGeneration: UInt64(requestGeneration),
                    refreshId: refreshID,
                    rawPorcelain: porcelain,
                    supplementaryRowIds: supplementaryRows.map {
                        EngineFFI.toFFI(StatusRowID(path: $0.path, kind: $0.kind))
                    },
                    probedRowId: probedEntry.map {
                        EngineFFI.toFFI(StatusRowID(path: $0.path, kind: $0.kind))
                    },
                    probedHash: probedHash
                )
            } else {
                ffi.applyRefreshSnapshot(
                    requestGeneration: UInt64(requestGeneration),
                    refreshId: refreshID,
                    status: EngineFFI.toFFI(status),
                    rawPorcelain: rawPorcelain,
                    supplementaryRows: supplementaryRows.map(\.ffiValue),
                    probedEntry: probedEntry?.ffiValue,
                    probedHash: probedHash
                )
            }
        // swiftformat:enable acronyms

        let mapped = outcome.map(EngineFFI.fromFFI)

        if let mapped {
            diffSelections.retireModels(mapped.retiredDiffModels)
        }

        return mapped
    }

    /// 刷新失败时保留旧快照并按代次撤回非等待中的暂存覆盖。
    @discardableResult
    public func failRefresh(requestGeneration: Int, refreshID: UInt64) -> Bool {
        guard requestGeneration >= 0 else { return false }

        // swiftformat:disable:next acronyms
        return ffi.failRefresh(requestGeneration: UInt64(requestGeneration), refreshId: refreshID)
    }

    /// 结束当前刷新并原子消费合并进来的 `full: true` 补刷请求。
    public func finishRefresh(requestGeneration: Int, refreshID: UInt64) -> HeadlessFinishRefreshOutcome {
        guard requestGeneration >= 0 else { return .ignored }

        return EngineFFI.fromFFI(
            // swiftformat:disable:next acronyms
            ffi.finishRefresh(requestGeneration: UInt64(requestGeneration), refreshId: refreshID)
        )
    }

    /// 写入开始前使在途刷新与上下文读取失效。
    public func suspendReadsForWriting() {
        ffi.suspendReadsForWriting()
    }

    /// 进入写操作执行态并按需挂载整页进度。
    @discardableResult
    public func beginWriting(requestGeneration: Int, progress: WorkspaceProgressDescriptor?) -> Bool {
        guard requestGeneration >= 0 else { return false }

        return ffi.beginWriting(
            requestGeneration: UInt64(requestGeneration),
            progress: progress.map(EngineFFI.toFFI)
        )
    }

    /// 在写操作执行期间切换或撤下整页进度。
    @discardableResult
    public func showWorkspaceProgress(_ kind: WorkspaceProgressDescriptor?, requestGeneration: Int) -> Bool {
        guard requestGeneration >= 0 else { return false }

        return ffi.showWorkspaceProgress(
            kind: kind.map(EngineFFI.toFFI),
            requestGeneration: UInt64(requestGeneration)
        )
    }

    /// 更新当前整页进度的末端输出行。
    @discardableResult
    public func updateWorkspaceProgressDetail(_ detail: String?, requestGeneration: Int) -> Bool {
        guard requestGeneration >= 0 else { return false }

        return ffi.updateWorkspaceProgressDetail(
            detail: detail,
            requestGeneration: UInt64(requestGeneration)
        )
    }

    /// 结束写操作执行态并清除工作区整页进度。
    @discardableResult
    public func endWriting(requestGeneration: Int) -> Bool {
        guard requestGeneration >= 0 else { return false }

        return ffi.endWriting(requestGeneration: UInt64(requestGeneration))
    }

    /// 手动切换选中的文件行。
    public func selectEntry(
        selectedID: StatusRowID?,
        selectedIDs: [StatusRowID],
        selectedEntry: StatusEntry?
    ) {
        // swiftformat:disable acronyms
        let retired = ffi.selectEntry(
            selectedId: selectedID.map(EngineFFI.toFFI),
            selectedIds: selectedIDs.map(EngineFFI.toFFI),
            selectedEntry: selectedEntry?.ffiValue
        )
        // swiftformat:enable acronyms

        diffSelections.retireModels(retired)
    }

    /// 切换单文件 Diff 显示侧并同步隔离旧行选区。
    public func setDiffSide(_ side: DiffSide) {
        let retired = ffi.setDiffSide(side: EngineFFI.toFFI(side))
        diffSelections.retireModels(retired)
    }

    /// 记录最近一次加载的 Diff 侧。
    public func setLoadedDiffSide(_ side: DiffSide?) {
        ffi.setLoadedDiffSide(side: side.map(EngineFFI.toFFI))
    }

    /// 设置当前文件的大 Diff 放行开关。
    public func setShowsLargeDiff(_ show: Bool) {
        ffi.setShowsLargeDiff(show: show)
    }

    /// 设置单文件 Diff 底栏 “显示整个文件” 开关。
    public func setDiffShowsEntireFile(_ entire: Bool) {
        ffi.setDiffShowsEntireFile(entire: entire)
    }

    /// 设置 Diff 加载中状态。
    public func setIsLoadingDiff(_ loading: Bool) {
        ffi.setIsLoadingDiff(loading: loading)
    }

    /// 更新当前已加载 Diff 对应的条目与工作区内容哈希基线。
    public func setContentHash(rowID: StatusRowID?, contentHash: String?) {
        // swiftformat:disable:next acronyms
        ffi.setContentHash(rowId: rowID.map(EngineFFI.toFFI), contentHash: contentHash)
    }

    /// 警告阈值改变时清空行选区，同时保留大 Diff 放行开关。
    public func notifyDiffWarningThresholdChanged() {
        let retired = ffi.notifyDiffWarningThresholdChanged()
        diffSelections.retireModels(retired)
    }

    /// 更新当前生效的主题与语法着色开关；主题变化且开启着色时重置行选区。
    @discardableResult
    public func updateDiffAppearance(themeID: String, colorsSyntax: Bool) -> Bool {
        // swiftformat:disable:next acronyms
        let outcome = ffi.updateDiffAppearance(themeId: themeID, colorsSyntax: colorsSyntax)
        diffSelections.retireModels(outcome.retiredDiffModels)
        return outcome.shouldReset
    }

    /// 切换窗口前后台活跃度。
    public func setActive(_ active: Bool) -> HeadlessSetActiveOutcome {
        EngineFFI.fromFFI(ffi.setActive(active: active))
    }

    /// 使用默认系统单调时钟启动或重启远端后台轮询循环。
    public func startRemotePolling() {
        ffi.startRemotePolling()
    }

    /// 停止当前远端后台轮询循环。
    public func stopRemotePolling() {
        ffi.stopRemotePolling()
    }

    /// 回告轮询刷新周期结果，记录耗时样本并释放下一拍等待。
    public func completePollRefresh(epoch: UInt64, didStartRefresh: Bool) {
        ffi.completePollRefresh(epoch: epoch, didStartRefresh: didStartRefresh)
    }
}

// MARK: - Session Static Helpers

extension RepositoryEngineHandle {
    /// 计算自适应远端轮询下一次等待间隔。
    public nonisolated static func pollInterval(base: Duration, recentReads: [Duration]) -> Duration {
        let baseNanos = durationNanos(base)
        let readNanos = recentReads.map(durationNanos)
        let resultNanos = ffiPollIntervalNanos(baseNanos: baseNanos, recentReadNanos: readNanos)
        let secs = Int64(resultNanos / 1_000_000_000)
        let remNanos = Int64(resultNanos % 1_000_000_000)

        return Duration(secondsComponent: secs, attosecondsComponent: remNanos * 1_000_000_000)
    }

    /// 从同步步骤推导工作区整页进度描述符。
    public nonisolated static func workspaceProgress(for step: SyncStep) -> WorkspaceProgressDescriptor? {
        ffiWorkspaceProgressForSyncStep(step: EngineFFI.toFFI(step)).map(EngineFFI.fromFFI)
    }

    /// 判断状态条目是否拥有单文件工作区 Diff 视图。
    public nonisolated static func hasWorkingCopyDiff(_ entry: StatusEntry) -> Bool {
        ffiHasWorkingCopyDiff(entry: entry.ffiValue)
    }

    /// 将 Swift `Duration` 无损换算为非负整数纳秒（溢出时饱和到 `UInt64.max`）。
    private nonisolated static func durationNanos(_ duration: Duration) -> UInt64 {
        let (seconds, attoseconds) = duration.components

        guard seconds >= 0, attoseconds >= 0 else { return 0 }

        let secsResult = UInt64(seconds).multipliedReportingOverflow(by: 1_000_000_000)

        if secsResult.overflow {
            return UInt64.max
        }

        let fracNanos = UInt64(attoseconds / 1_000_000_000)
        let sum = secsResult.partialValue.addingReportingOverflow(fracNanos)

        return sum.overflow ? UInt64.max : sum.partialValue
    }
}
