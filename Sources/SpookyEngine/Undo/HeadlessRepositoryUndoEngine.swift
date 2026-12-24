import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - HeadlessUndoSteps

/// 按快照记录撤销的写操作分步记录器：薄桥接至 Rust ``FfiUndoSteps``。
public final class HeadlessUndoSteps: Sendable {
    /// 单步捕获的中间快照记录。
    public struct Mark: Sendable, Equatable {
        /// 这一步的结构化操作描述符。
        public let operation: OperationDescriptor

        /// 做完这一步后的仓库状态；读不到时为 `nil`。
        public let state: RepositoryState?

        /// 做完这一步时已移进废纸篓的项数。
        public let trashedCount: Int
    }

    /// 底层 Rust 分步记录器句柄。
    package let ffi: FfiUndoSteps

    /// 创建空的分步记录器。
    public init() {
        ffi = FfiUndoSteps()
    }

    /// 包装已有 ``FfiUndoSteps`` 句柄。
    package init(ffi: FfiUndoSteps) {
        self.ffi = ffi
    }

    /// 返回当前已记录的中间步骤列表快照。
    public func marks() -> [Mark] {
        ffi.marks().map {
            Mark(
                operation: EngineFFI.fromFFI($0.operation),
                state: $0.state.map(EngineFFI.fromFFI),
                trashedCount: Int($0.trashedCount)
            )
        }
    }

    /// 返回改写后的最后一步操作描述符（若有）。
    public func renamedOperation() -> OperationDescriptor? {
        ffi.renamedOperation().map(EngineFFI.fromFFI)
    }

    /// 返回最终生效的最后一步操作描述符。
    public func resolvedOperation(default defaultOperation: OperationDescriptor) -> OperationDescriptor {
        EngineFFI.fromFFI(ffi.resolvedOperation(defaultOperation: EngineFFI.toFFI(defaultOperation)))
    }

    /// 同步追加一条中间步骤记录。
    public func recordMark(_ operation: OperationDescriptor, state: RepositoryState?, trashedCount: Int) {
        ffi.recordMark(
            operation: EngineFFI.toFFI(operation),
            state: state.map(EngineFFI.toFFI),
            trashedCount: UInt64(max(0, trashedCount))
        )
    }

    /// 按实际结果改写最后一步的操作描述符。
    public func rename(_ operation: OperationDescriptor) {
        ffi.rename(operation: EngineFFI.toFFI(operation))
    }

    /// 把到此为止的改动捕获为指定操作描述符的一步。
    package func mark(
        _ operation: OperationDescriptor,
        runner: FfiGitRunner,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async {
        await ffi.mark(
            operation: EngineFFI.toFFI(operation),
            runner: runner,
            cancel: cancelToken
        )
    }
}

// MARK: - HeadlessRepositoryUndoEngine

/// 单个仓库的无头撤销与重做栈引擎：薄桥接至 Rust ``FfiRepositoryUndoEngine``，
/// 暴露完整分步快照结算、反向操作确认、可用性菜单计算与被丢弃回调标识回收通知。
@MainActor
public final class HeadlessRepositoryUndoEngine {
    /// 底层 Rust 仓库撤销栈引擎句柄。
    package let ffi: FfiRepositoryUndoEngine

    /// 当前可撤销条目快照。
    public var undoEntries: [HeadlessUndoEntry] {
        ffi.undoEntries().map(EngineFFI.fromFFI)
    }

    /// 当前可重做条目快照。
    public var redoEntries: [HeadlessUndoEntry] {
        ffi.redoEntries().map(EngineFFI.fromFFI)
    }

    /// 当前不可撤销操作描述符（若有）。
    public var irreversibleOperation: OperationDescriptor? {
        ffi.irreversibleOperation().map(EngineFFI.fromFFI)
    }

    /// 是否存在可撤销条目。
    public var canUndo: Bool {
        ffi.canUndo()
    }

    /// 是否存在可重做条目。
    public var canRedo: Bool {
        ffi.canRedo()
    }

    /// 栈变更回调，供薄 `@Observable` 桥接层同步视图。
    public var onChange: (@MainActor (UndoHistoryEvent) -> Void)? = nil

    /// 当栈淘汰或拒绝条目时触发，供宿主释放关联的 `Inverse` 闭包回调。
    public var onDroppedCallbackIDs: (@MainActor ([UInt64]) -> Void)? = nil

    /// Rust 事件订阅句柄。
    private let ffiSubscriptionID = Mutex<UInt64>(0)

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<UndoHistoryEvent>.Continuation] = [:]

    /// 创建空的无头仓库撤销栈引擎。
    public convenience init() {
        self.init(ffi: FfiRepositoryUndoEngine())
    }

    /// 包装已有 ``FfiRepositoryUndoEngine`` 句柄。
    package init(ffi: FfiRepositoryUndoEngine) {
        self.ffi = ffi

        let sink = UndoHistoryEventSinkBridge { [weak self] event in
            self?.emit(event)
        }

        let subID = ffi.subscribe(sink: sink)
        ffiSubscriptionID.withLock { $0 = subID }
    }

    deinit {
        let subID = ffiSubscriptionID.withLock { $0 }

        if subID != 0 {
            ffi.unsubscribe(id: subID)
        }
    }

    /// 订阅撤销栈变更异步流。
    public func events() -> AsyncStream<UndoHistoryEvent> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<UndoHistoryEvent>.makeStream()
        streamContinuations[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.streamContinuations.removeValue(forKey: id)
            }
        }
        return stream
    }

    /// 记下一次可撤销操作：压入撤销栈，清空重做栈并返回被永久丢弃的回调标识。
    @discardableResult
    public func record(_ entry: HeadlessUndoEntry) -> [UInt64] {
        let dropped = ffi.record(entry: EngineFFI.toFFI(entry))
        notifyDropped(dropped)
        return dropped
    }

    /// 批量记下多步可撤销操作；`entries` 为空时不改动撤销栈与重做栈也不发通知。
    @discardableResult
    public func recordBatches(_ entries: [HeadlessUndoEntry]) -> [UInt64] {
        let dropped = ffi.recordBatches(entries: entries.map(EngineFFI.toFFI))
        notifyDropped(dropped)
        return dropped
    }

    /// 记下一次不可撤销操作：清空双栈，返回被永久丢弃的回调标识。
    @discardableResult
    public func recordIrreversible(_ operation: OperationDescriptor) -> [UInt64] {
        let dropped = ffi.recordIrreversible(operation: EngineFFI.toFFI(operation))
        notifyDropped(dropped)
        return dropped
    }

    /// 撤销完成：将指定记录从撤销栈移到重做栈。
    @discardableResult
    public func finishUndo(id: String) -> Bool {
        ffi.finishUndo(id: id)
    }

    /// 重做完成：从重做栈弹出指定记录，按需以新载荷压回撤销栈，返回被永久丢弃的旧回调标识。
    @discardableResult
    public func finishRedo(id: String, newKind: HeadlessUndoEntryKind?) -> [UInt64] {
        let dropped = ffi.finishRedo(id: id, newKind: newKind.map(EngineFFI.toFFI))
        notifyDropped(dropped)
        return dropped
    }

    /// 按仓库当前实时上下文计算 Undo 或 Redo 菜单项的结构化状态。
    public func menuState(redo: Bool, context: HeadlessUndoAvailabilityContext) -> UndoMenuState {
        EngineFFI.fromFFI(ffi.menuState(redo: redo, ctx: EngineFFI.toFFI(context)))
    }

    /// 显式关闭并结束所有事件流。
    public func close() {
        let subID = ffiSubscriptionID.withLock { id in
            let current = id
            id = 0
            return current
        }

        if subID != 0 {
            ffi.unsubscribe(id: subID)
        }

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 通知宿主回收被淘汰的回调标识。
    private func notifyDropped(_ dropped: [UInt64]) {
        guard !dropped.isEmpty else {
            return
        }

        onDroppedCallbackIDs?(dropped)
    }

    /// 广播最新栈计数与不可撤销状态。
    private func emit(_ event: UndoHistoryEvent) {
        onChange?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}

// MARK: - Inverse & Snapshot Finalization

extension HeadlessRepositoryUndoEngine {
    /// 一步核对反向操作准备结果与日志并登记到撤销栈，同时回收被丢弃或被拒绝的回调标识。
    @discardableResult
    package func confirmAndRecordInverse(
        operation: OperationDescriptor,
        prepared: HeadlessInversePrepareState,
        trashLog: FfiTrashLog?,
        pushLog: FfiPushLog,
        pushedReference: HeadlessPushedReferenceExpectation?
    ) -> HeadlessInverseRecordOutcome {
        let outcome = ffi.confirmAndRecordInverse(
            operation: EngineFFI.toFFI(operation),
            prepared: EngineFFI.toFFI(prepared),
            trashLog: trashLog,
            pushLog: pushLog,
            pushedReference: pushedReference.map(EngineFFI.toFFI)
        )

        switch outcome {
        case .record(let entry, let dropped):
            notifyDropped(dropped)
            return .record(EngineFFI.fromFFI(entry), droppedCallbackIDs: dropped)

        case .unchanged(let dropped):
            notifyDropped(dropped)
            return .unchanged(droppedCallbackIDs: dropped)

        case .irreversible(let dropped):
            notifyDropped(dropped)
            return .irreversible(droppedCallbackIDs: dropped)
        }
    }

    /// 一步核对重做期间的新反向操作准备结果与日志并完成 `finishRedo`。
    @discardableResult
    package func confirmAndFinishRedoInverse(
        id: String,
        operation: OperationDescriptor,
        prepared: HeadlessInversePrepareState,
        trashLog: FfiTrashLog?,
        pushLog: FfiPushLog,
        pushedReference: HeadlessPushedReferenceExpectation?
    ) -> HeadlessInverseRedoOutcome {
        let outcome = ffi.confirmAndFinishRedoInverse(
            id: id,
            operation: EngineFFI.toFFI(operation),
            prepared: EngineFFI.toFFI(prepared),
            trashLog: trashLog,
            pushLog: pushLog,
            pushedReference: pushedReference.map(EngineFFI.toFFI)
        )

        switch outcome {
        case .record(let kind, let dropped):
            notifyDropped(dropped)
            return .record(EngineFFI.fromFFI(kind), droppedCallbackIDs: dropped)

        case .unchanged(let dropped):
            notifyDropped(dropped)
            return .unchanged(droppedCallbackIDs: dropped)

        case .irreversible(let dropped):
            notifyDropped(dropped)
            return .irreversible(droppedCallbackIDs: dropped)
        }
    }

    /// 结算一次按快照记录撤销的成功写操作。
    package func finalizeSnapshotSuccess(
        runner: FfiGitRunner,
        input: HeadlessSnapshotFinalizeInput
    ) async -> HeadlessSnapshotFinalizeOutcome {
        let outcome = await ffi.finalizeSnapshotSuccess(
            runner: runner,
            defaultOperation: EngineFFI.toFFI(input.defaultOperation),
            target: input.target.map(EngineFFI.toFFI),
            asksToStash: input.asksToStash,
            before: input.before.map(EngineFFI.toFFI),
            steps: input.steps.ffi,
            trashed: input.trashed.map(EngineFFI.toFFI),
            // swiftformat:disable:next acronyms
            conflictCallbackId: input.conflictCallbackID
        )

        switch outcome {
        case .recordedSnapshots(let entries, let dropped):
            notifyDropped(dropped)
            return .recordedSnapshots(entries.map(EngineFFI.fromFFI), droppedCallbackIDs: dropped)

        case .stoppedOnConflict(let resolved, let aborted, let dropped):
            notifyDropped(dropped)
            return .stoppedOnConflict(
                resolvedOperation: EngineFFI.fromFFI(resolved),
                abortedOperation: EngineFFI.fromFFI(aborted),
                droppedCallbackIDs: dropped
            )

        case .irreversible(let operation, let dropped):
            notifyDropped(dropped)
            return .irreversible(EngineFFI.fromFFI(operation), droppedCallbackIDs: dropped)
        }
    }

    /// 结算一次失败的快照写操作：若停在合并或反转冲突上，则压入放弃冲突的反向记录。
    package func finalizeSnapshotFailure(
        runner: FfiGitRunner,
        defaultOperation: OperationDescriptor,
        target: ActivityTarget?,
        beforeCaptured: Bool,
        steps: HeadlessUndoSteps,
        conflictCallbackID: UInt64
    ) async -> HeadlessSnapshotFailureOutcome? {
        let outcome = await ffi.finalizeSnapshotFailure(
            runner: runner,
            defaultOperation: EngineFFI.toFFI(defaultOperation),
            target: target.map(EngineFFI.toFFI),
            beforeCaptured: beforeCaptured,
            steps: steps.ffi,
            // swiftformat:disable:next acronyms
            conflictCallbackId: conflictCallbackID
        )

        guard let outcome else {
            return nil
        }

        // swiftformat:disable acronyms
        notifyDropped(outcome.droppedCallbackIds)
        return HeadlessSnapshotFailureOutcome(
            abortedOperation: EngineFFI.fromFFI(outcome.abortedOperation),
            droppedCallbackIDs: outcome.droppedCallbackIds
        )
        // swiftformat:enable acronyms
    }
}

// MARK: - Undo FFI Conversions

extension EngineFFI {
    /// 将 ``FfiUndoMenuState`` 转为 ``UndoMenuState``。
    static func fromFFI(_ state: FfiUndoMenuState) -> UndoMenuState {
        switch state {
        case .empty: .empty
        case .irreversible(let operation): .irreversible(fromFFI(operation))
        case .available(let operation): .available(fromFFI(operation))
        case .blocked(let operation, let reason): .blocked(fromFFI(operation), reason: fromFFI(reason))
        }
    }

    /// 将 ``HeadlessAbortedOperation`` 转为 ``FfiRepositoryOperationState``。
    static func toFFI(_ op: HeadlessAbortedOperation) -> FfiRepositoryOperationState {
        switch op {
        case .merge: .merge
        case .squash: .squash
        case .rebase: .rebase
        case .cherryPick: .cherryPick
        case .revert: .revert
        }
    }

    /// 将 ``FfiRepositoryOperationState`` 转为 ``HeadlessAbortedOperation``。
    static func fromFFI(_ op: FfiRepositoryOperationState) -> HeadlessAbortedOperation {
        switch op {
        case .merge: .merge
        case .squash: .squash
        case .rebase: .rebase
        case .cherryPick: .cherryPick
        case .revert: .revert
        }
    }

    /// 将 ``HeadlessPushedReferenceExpectation`` 转为 ``FfiPushedReferenceExpectation``。
    static func toFFI(_ expectation: HeadlessPushedReferenceExpectation) -> FfiPushedReferenceExpectation {
        FfiPushedReferenceExpectation(remote: expectation.remote, reference: expectation.reference)
    }

    // swiftformat:disable acronyms

    /// 将 ``HeadlessUndoEntryKind`` 转为 ``FfiUndoEntryKind``。
    static func toFFI(_ kind: HeadlessUndoEntryKind) -> FfiUndoEntryKind {
        switch kind {
        case .snapshot(let before, let after, let trashed):
            .snapshot(
                before: toFFI(before),
                after: toFFI(after),
                trashed: trashed.map(toFFI)
            )

        case .inverse(let callbackID, let target, let abortedOp, let afterUndo, let afterRedo, let trashed):
            .inverse(
                callbackId: callbackID,
                target: target.map(toFFI),
                abortedOperation: abortedOp.map(toFFI),
                afterUndo: afterUndo.map(toFFI),
                afterRedo: afterRedo.map(toFFI),
                trashed: trashed.map(toFFI)
            )
        }
    }

    /// 将 ``FfiUndoEntryKind`` 转为 ``HeadlessUndoEntryKind``。
    static func fromFFI(_ kind: FfiUndoEntryKind) -> HeadlessUndoEntryKind {
        switch kind {
        case .snapshot(let before, let after, let trashed):
            .snapshot(
                before: fromFFI(before),
                after: fromFFI(after),
                trashed: trashed.map(fromFFI)
            )

        case .inverse(let callbackID, let target, let abortedOp, let afterUndo, let afterRedo, let trashed):
            .inverse(
                callbackID: callbackID,
                target: target.map(fromFFI),
                abortedOperation: abortedOp.map(fromFFI),
                afterUndo: afterUndo.map(fromFFI),
                afterRedo: afterRedo.map(fromFFI),
                trashed: trashed.map(fromFFI)
            )
        }
    }

    // swiftformat:enable acronyms

    /// 将 ``HeadlessUndoEntry`` 转为 ``FfiUndoEntry``。
    static func toFFI(_ entry: HeadlessUndoEntry) -> FfiUndoEntry {
        FfiUndoEntry(
            id: entry.id,
            operation: toFFI(entry.operation),
            kind: toFFI(entry.kind),
            asksToStash: entry.asksToStash
        )
    }

    /// 将 ``FfiUndoEntry`` 转为 ``HeadlessUndoEntry``。
    static func fromFFI(_ entry: FfiUndoEntry) -> HeadlessUndoEntry {
        HeadlessUndoEntry(
            id: entry.id,
            operation: fromFFI(entry.operation),
            kind: fromFFI(entry.kind),
            asksToStash: entry.asksToStash
        )
    }

    /// 将 ``HeadlessUndoAvailabilityContext`` 转为 ``FfiUndoAvailabilityContext``。
    static func toFFI(_ context: HeadlessUndoAvailabilityContext) -> FfiUndoAvailabilityContext {
        let ffiStatus = context.status.map { status in
            FfiWorkingCopyStatus(
                branch: FfiBranchStatus(
                    head: status.branch.head,
                    oid: status.branch.oid,
                    upstream: status.branch.upstream,
                    ahead: UInt64(max(0, status.branch.ahead)),
                    behind: UInt64(max(0, status.branch.behind))
                ),
                entries: status.entries.map(toFFI)
            )
        }

        return FfiUndoAvailabilityContext(
            isRemote: context.isRemote,
            isConnected: context.isConnected,
            hasInterruptedWrite: context.hasInterruptedWrite,
            hasUserWrite: context.hasUserWrite,
            isRefreshing: context.isRefreshing,
            inProgressOperation: context.inProgressOperation.map(toFFI),
            status: ffiStatus,
            peeledReferences: context.peeledReferences,
            // swiftformat:disable:next acronyms
            stashIds: context.stashIDs
        )
    }

    /// 将 ``HeadlessInversePrepareState`` 转为 ``FfiInversePrepareState``。
    static func toFFI(_ state: HeadlessInversePrepareState) -> FfiInversePrepareState {
        switch state {
        case .prepared(let meta):
            .prepared(
                metadata: FfiInverseEntryMetadata(
                    // swiftformat:disable:next acronyms
                    callbackId: meta.callbackID,
                    target: meta.target.map(toFFI),
                    abortedOperation: meta.abortedOperation.map(toFFI),
                    afterUndo: meta.afterUndo.map(toFFI),
                    afterRedo: meta.afterRedo.map(toFFI),
                    asksToStash: meta.asksToStash
                )
            )

        case .unchanged:
            .unchanged

        case .unavailable:
            .unavailable
        }
    }
}
