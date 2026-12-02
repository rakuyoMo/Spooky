import Foundation
import SpookyDomain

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

/// 单个仓库的无头撤销与重做栈状态机，不依赖 `Observation`、AppKit 或进程执行器。
@MainActor
public final class UndoHistoryEngine<Payload: Sendable> {
    /// 可撤销的操作，最近的在最后。
    public private(set) var undoEntries: [UndoStackRecord<Payload>] = []

    /// 已撤销、可重做的操作，最近撤销的在最后。
    public private(set) var redoEntries: [UndoStackRecord<Payload>] = []

    /// 上一个写操作不可撤销时的结构化操作描述符；记下新的可撤销操作后清除。
    public private(set) var irreversibleOperation: OperationDescriptor? = nil

    /// 栈变更回调，供薄 `@Observable` 桥接层同步视图。
    public var onChange: (@MainActor (UndoHistoryEvent) -> Void)? = nil

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<UndoHistoryEvent>.Continuation] = [:]

    /// 创建空的无头撤销历史栈。
    public init() { }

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

    /// 记下一次可撤销操作：压入撤销栈，清空重做栈与不可撤销记录。
    public func record(_ entry: UndoStackRecord<Payload>) {
        undoEntries.append(entry)
        redoEntries = []
        irreversibleOperation = nil
        notify()
    }

    /// 记下一次不可撤销操作：清空撤销与重做栈，并保留该操作描述符供菜单提示。
    public func recordIrreversible(_ operation: OperationDescriptor) {
        undoEntries = []
        redoEntries = []
        irreversibleOperation = operation
        notify()
    }

    /// 撤销完成：把指定记录移入重做栈。
    public func finishUndo(id: UUID) {
        guard let index = undoEntries.lastIndex(where: { $0.id == id }) else {
            return
        }

        redoEntries.append(undoEntries.remove(at: index))
        notify()
    }

    /// 重做完成：将重做记录弹出，若给出新的撤销载荷则压回撤销栈。
    ///
    /// - Parameters:
    ///   - id: 刚完成重做的记录标识。
    ///   - payload: 重做后生成的新撤销载荷；为 nil 时不再压回撤销栈。
    public func finishRedo(id: UUID, payload: Payload?) {
        guard let index = redoEntries.lastIndex(where: { $0.id == id }) else {
            return
        }

        let redone = redoEntries.remove(at: index)

        if let payload {
            undoEntries.append(
                UndoStackRecord(
                    operation: redone.operation,
                    payload: payload,
                    asksToStash: redone.asksToStash
                )
            )
        }

        notify()
    }

    /// 计算当前 Undo 或 Redo 菜单的结构化状态。
    ///
    /// - Parameters:
    ///   - redo: true 表示查询重做状态，false 表示查询撤销状态。
    ///   - blockedReason: 给定栈顶条目时的阻塞判断函数；返回 nil 表示可执行。
    public func menuState(
        redo: Bool,
        blockedReason: (UndoStackRecord<Payload>) -> UndoBlockedReason?
    ) -> UndoMenuState {
        let entries = redo ? redoEntries : undoEntries

        guard let top = entries.last else {
            if !redo, let irreversibleOperation {
                return .irreversible(irreversibleOperation)
            }

            return .empty
        }

        if let reason = blockedReason(top) {
            return .blocked(top.operation, reason: reason)
        }

        return .available(top.operation)
    }

    /// 显式关闭并结束所有事件流。
    public func close() {
        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 广播最新栈计数与不可撤销状态。
    private func notify() {
        let event = UndoHistoryEvent.updated(
            undoCount: undoEntries.count,
            redoCount: redoEntries.count,
            irreversibleOperation: irreversibleOperation
        )

        onChange?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}
