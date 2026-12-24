import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - UndoMenuState

/// Edit 菜单里 Undo 或 Redo 一项的纯值状态：没有记录、上一个操作不能撤销、可以执行，或暂不能执行及结构化原因。
public enum UndoMenuState: Equatable, Sendable {
    /// 栈里没有操作。
    case empty

    /// 上一个写操作不能撤销，菜单项禁用并显示它的结构化操作描述符。
    case irreversible(OperationDescriptor)

    /// 可以撤销或重做，菜单项启用并显示它的结构化操作描述符。
    case available(OperationDescriptor)

    /// 栈顶有记录但此刻不能执行，菜单项禁用并附结构化阻塞原因。
    case blocked(OperationDescriptor, reason: UndoBlockedReason)
}

// MARK: - UndoHistoryEvent

/// 撤销历史栈的增量变化事件。
public enum UndoHistoryEvent: Equatable, Sendable {
    /// 撤销栈或重做栈计数发生变化。
    case updated(undoCount: Int, redoCount: Int, irreversibleOperation: OperationDescriptor?)
}

// MARK: - UndoStackRecord

/// 无头撤销栈单条记录，泛型承载平台执行所需的变更描述而不耦合具体执行器类型。
public struct UndoStackRecord<Payload: Sendable>: Identifiable, Sendable {
    /// 稳定标识，用于在撤销栈与重做栈之间转移同一项。
    public let id: UUID

    /// 结构化操作描述符。
    public let operation: OperationDescriptor

    /// 撤销与重做的执行载荷。
    public let payload: Payload

    /// 撤销时工作区有已跟踪改动是否先询问储藏。
    public var asksToStash: Bool

    /// 创建撤销栈记录。
    public init(
        id: UUID = UUID(),
        operation: OperationDescriptor,
        payload: Payload,
        asksToStash: Bool = false
    ) {
        self.id = id
        self.operation = operation
        self.payload = payload
        self.asksToStash = asksToStash
    }
}

// MARK: - UndoHistoryEngine

/// 单个仓库的无头撤销与重做栈状态机：委托给 Rust ``FfiRepositoryUndoEngine``，
/// 在 Swift 侧按 `callbackID` 索引泛型 `Payload`。
@MainActor
public final class UndoHistoryEngine<Payload: Sendable> {
    /// 底层 Rust 撤销栈引擎句柄。
    package let ffi: FfiRepositoryUndoEngine

    /// 可撤销的操作，最近的在最后。
    public var undoEntries: [UndoStackRecord<Payload>] {
        convertEntries(ffi.undoEntries())
    }

    /// 已撤销、可重做的操作，最近撤销的在最后。
    public var redoEntries: [UndoStackRecord<Payload>] {
        convertEntries(ffi.redoEntries())
    }

    /// 上一个写操作不可撤销时的结构化操作描述符；记下新的可撤销操作后清除。
    public var irreversibleOperation: OperationDescriptor? {
        ffi.irreversibleOperation().map(EngineFFI.fromFFI)
    }

    /// 栈变更回调，供薄 `@Observable` 桥接层同步视图。
    public var onChange: (@MainActor (UndoHistoryEvent) -> Void)? = nil

    /// Rust 事件订阅句柄。
    private let ffiSubscriptionID = Mutex<UInt64>(0)

    /// 下一个分配的 `callbackID`。
    private var nextCallbackID: UInt64 = 1

    /// 按 `callbackID` 索引的 Swift `Payload` 存储表。
    private var payloads: [UInt64: Payload] = [:]

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<UndoHistoryEvent>.Continuation] = [:]

    /// 创建空的无头撤销历史栈。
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

    /// 返回撤销栈变更异步流。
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

    // swiftformat:disable acronyms

    /// 记下一次可撤销操作：压入撤销栈，清空重做栈与不可撤销记录。
    public func record(_ entry: UndoStackRecord<Payload>) {
        let callbackID = allocateCallbackID(for: entry.payload)
        let ffiEntry = FfiUndoEntry(
            id: entry.id.uuidString,
            operation: EngineFFI.toFFI(entry.operation),
            kind: .inverse(
                callbackId: callbackID,
                target: nil,
                abortedOperation: nil,
                afterUndo: nil,
                afterRedo: nil,
                trashed: []
            ),
            asksToStash: entry.asksToStash
        )

        let dropped = ffi.record(entry: ffiEntry)
        removeDroppedPayloads(dropped)
    }

    /// 记下一次不可撤销操作：清空撤销与重做栈，并保留该操作描述符供菜单提示。
    public func recordIrreversible(_ operation: OperationDescriptor) {
        let dropped = ffi.recordIrreversible(operation: EngineFFI.toFFI(operation))
        removeDroppedPayloads(dropped)
    }

    /// 撤销完成：把指定记录移入重做栈。
    public func finishUndo(id: UUID) {
        _ = ffi.finishUndo(id: id.uuidString)
    }

    /// 重做完成：将重做记录弹出，若给出新的撤销载荷则压回撤销栈。
    ///
    /// - Parameters:
    ///   - id: 刚完成重做的记录标识。
    ///   - payload: 重做后生成的新撤销载荷；为 `nil` 时不再压回撤销栈。
    public func finishRedo(id: UUID, payload: Payload?) {
        let newKind: FfiUndoEntryKind? = payload.map {
            let callbackID = allocateCallbackID(for: $0)
            return .inverse(
                callbackId: callbackID,
                target: nil,
                abortedOperation: nil,
                afterUndo: nil,
                afterRedo: nil,
                trashed: []
            )
        }

        let dropped = ffi.finishRedo(id: id.uuidString, newKind: newKind)
        removeDroppedPayloads(dropped)
    }

    // swiftformat:enable acronyms

    /// 计算当前 Undo 或 Redo 菜单的结构化状态。
    ///
    /// - Parameters:
    ///   - redo: `true` 表示查询重做状态，`false` 表示查询撤销状态。
    ///   - blockedReason: 给定栈顶条目时的阻塞判断函数；返回 `nil` 表示可执行。
    public func menuState(
        redo: Bool,
        blockedReason: (UndoStackRecord<Payload>) -> UndoBlockedReason?
    ) -> UndoMenuState {
        let entries = redo ? redoEntries : undoEntries
        let reason = entries.last.flatMap(blockedReason)

        if reason == .changed, let top = entries.last {
            return .blocked(top.operation, reason: .changed)
        }

        let context = FfiUndoAvailabilityContext(
            isRemote: reason == .disconnected,
            isConnected: reason != .disconnected,
            hasInterruptedWrite: false,
            hasUserWrite: reason == .busy,
            isRefreshing: false,
            inProgressOperation: nil,
            status: nil,
            peeledReferences: nil,
            // swiftformat:disable:next acronyms
            stashIds: nil
        )

        return EngineFFI.fromFFI(ffi.menuState(redo: redo, ctx: context))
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

        payloads.removeAll()

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 为新载荷分配单调 `callbackID`。
    private func allocateCallbackID(for payload: Payload) -> UInt64 {
        let id = nextCallbackID
        nextCallbackID = nextCallbackID.addingReportingOverflow(1).partialValue
        payloads[id] = payload
        return id
    }

    /// 回收已被 Rust 栈淘汰的条目载荷。
    private func removeDroppedPayloads(_ dropped: [UInt64]) {
        for id in dropped {
            payloads.removeValue(forKey: id)
        }
    }

    /// 将 Rust 条目切片映射回 Swift 泛型记录。
    private func convertEntries(_ entries: [FfiUndoEntry]) -> [UndoStackRecord<Payload>] {
        entries.compactMap { entry in
            guard
                case .inverse(let callbackID, _, _, _, _, _) = entry.kind,
                let payload = payloads[callbackID]
            else {
                return nil
            }

            return UndoStackRecord(
                id: UUID(uuidString: entry.id) ?? UUID(),
                operation: EngineFFI.fromFFI(entry.operation),
                payload: payload,
                asksToStash: entry.asksToStash
            )
        }
    }

    /// 广播最新栈计数与不可撤销状态。
    private func emit(_ event: UndoHistoryEvent) {
        onChange?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}

// MARK: - UndoHistoryEventSinkBridge

/// 将 Rust ``FfiUndoHistoryEventSink`` 回调安全转发至 `@MainActor`。
package final class UndoHistoryEventSinkBridge: FfiUndoHistoryEventSink, Sendable {
    /// 主线程事件处理器。
    private let handler: @MainActor @Sendable (UndoHistoryEvent) -> Void

    /// 创建桥接监听器。
    package init(handler: @escaping @MainActor @Sendable (UndoHistoryEvent) -> Void) {
        self.handler = handler
    }

    /// 接收 Rust 撤销历史事件并安全派发至主线程。
    package func onEvent(event: FfiUndoHistoryEvent) {
        let mapped: UndoHistoryEvent =
            switch event {
            case .updated(let undoCount, let redoCount, let irreversibleOperation):
                .updated(
                    undoCount: Int(undoCount),
                    redoCount: Int(redoCount),
                    irreversibleOperation: irreversibleOperation.map(EngineFFI.fromFFI)
                )
            }

        if Thread.isMainThread {
            MainActor.assumeIsolated {
                handler(mapped)
            }
        } else {
            Task { @MainActor [handler] in
                handler(mapped)
            }
        }
    }
}
