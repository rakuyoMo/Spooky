import Foundation
import SpookyDomain

// MARK: - HeadlessPushedReferenceExpectation

/// 反向操作核对推送新建远端引用的预期描述。
public struct HeadlessPushedReferenceExpectation: Sendable, Equatable, Hashable {
    /// 目标远端名称。
    public let remote: String

    /// 目标完整引用名称。
    public let reference: String

    /// 创建推送引用预期描述。
    public init(remote: String, reference: String) {
        self.remote = remote
        self.reference = reference
    }
}

// MARK: - HeadlessAbortedOperation

/// 撤销可放弃的进行中仓库操作种类。
public enum HeadlessAbortedOperation: String, Sendable, Equatable, Hashable {
    /// 普通合并等待提交。
    case merge

    /// 压缩合并等待提交。
    case squash

    /// 变基等待处理。
    case rebase

    /// 摘取等待处理。
    case cherryPick

    /// 反转等待处理。
    case revert
}

// MARK: - HeadlessUndoEntryKind

/// 无头撤销栈条目携带的执行载荷种类。
public enum HeadlessUndoEntryKind: Sendable, Equatable {
    /// 操作前后仓库状态快照及移进废纸篓的条目。
    case snapshot(before: RepositoryState, after: RepositoryState, trashed: [TrashedItem])

    /// 操作自带的反向操作句柄与元数据（宿主闭包由 `callbackID` 索引）。
    case inverse(
        callbackID: UInt64,
        target: ActivityTarget?,
        abortedOperation: HeadlessAbortedOperation?,
        afterUndo: PostUndoEffect?,
        afterRedo: PostUndoEffect?,
        trashed: [TrashedItem]
    )
}

// MARK: - HeadlessUndoEntry

/// 单个仓库撤销或重做栈中的一条无头记录。
public struct HeadlessUndoEntry: Identifiable, Sendable, Equatable {
    /// 稳定标识，用于在撤销栈与重做栈之间转移同一项。
    public let id: String

    /// 结构化操作描述符。
    public let operation: OperationDescriptor

    /// 撤销与重做的执行方式。
    public let kind: HeadlessUndoEntryKind

    /// 撤销时工作区有已跟踪改动是否先询问储藏。
    public var asksToStash: Bool

    /// 创建无头撤销条目。
    public init(
        id: String = UUID().uuidString,
        operation: OperationDescriptor,
        kind: HeadlessUndoEntryKind,
        asksToStash: Bool = false
    ) {
        self.id = id
        self.operation = operation
        self.kind = kind
        self.asksToStash = asksToStash
    }
}

// MARK: - HeadlessUndoAvailabilityContext

/// 判定撤销或重做菜单状态所需的仓库实时上下文。
public struct HeadlessUndoAvailabilityContext: Sendable {
    /// 是否为远端 SSH 仓库。
    public var isRemote: Bool

    /// 远端仓库当前是否已连接。
    public var isConnected: Bool

    /// 是否有上次断线中断且尚未核对的写入。
    public var hasInterruptedWrite: Bool

    /// 写队列中是否有用户发起的写操作正在执行或排队。
    public var hasUserWrite: Bool

    /// 会话是否正在刷新工作区状态。
    public var isRefreshing: Bool

    /// 当前仓库进行中的合并 / 变基 / 摘取 / 反转操作。
    public var inProgressOperation: HeadlessAbortedOperation?

    /// 最近一次读取的工作区状态。
    public var status: WorkingCopyStatus?

    /// 剥离附注标签后的引用快照（为空时不比较引用）。
    public var peeledReferences: [String: String]?

    /// 储藏提交哈希列表（从新到旧；为空时不比较储藏）。
    public var stashIDs: [String]?

    /// 创建撤销可用性上下文。
    public init(
        isRemote: Bool = false,
        isConnected: Bool = true,
        hasInterruptedWrite: Bool = false,
        hasUserWrite: Bool = false,
        isRefreshing: Bool = false,
        inProgressOperation: HeadlessAbortedOperation? = nil,
        status: WorkingCopyStatus? = nil,
        peeledReferences: [String: String]? = nil,
        stashIDs: [String]? = nil
    ) {
        self.isRemote = isRemote
        self.isConnected = isConnected
        self.hasInterruptedWrite = hasInterruptedWrite
        self.hasUserWrite = hasUserWrite
        self.isRefreshing = isRefreshing
        self.inProgressOperation = inProgressOperation
        self.status = status
        self.peeledReferences = peeledReferences
        self.stashIDs = stashIDs
    }
}

// MARK: - HeadlessSnapshotFinalizeOutcome

/// 快照写操作成功结束后的结算结果。
public enum HeadlessSnapshotFinalizeOutcome: Sendable, Equatable {
    /// 已按步骤核对并批量压入撤销栈；为空时表示未改动仓库。
    case recordedSnapshots([HeadlessUndoEntry], droppedCallbackIDs: [UInt64])

    /// 操作停在待解决冲突的合并或反转上，已将放弃该操作的反向记录压入撤销栈。
    case stoppedOnConflict(
        resolvedOperation: OperationDescriptor,
        abortedOperation: HeadlessAbortedOperation,
        droppedCallbackIDs: [UInt64]
    )

    /// 无法安全还原，已清空撤销栈并记为不可撤销操作。
    case irreversible(OperationDescriptor, droppedCallbackIDs: [UInt64])
}

// MARK: - HeadlessSnapshotFailureOutcome

/// 快照写操作失败停在冲突上时的结算结果。
public struct HeadlessSnapshotFailureOutcome: Sendable, Equatable {
    /// 停下的进行中操作种类。
    public let abortedOperation: HeadlessAbortedOperation

    /// 被清空重做栈回收的回调标识。
    public let droppedCallbackIDs: [UInt64]
}

// MARK: - HeadlessInverseEntryMetadata

/// 构造反向操作撤销记录所需的纯值元数据。
public struct HeadlessInverseEntryMetadata: Sendable, Equatable {
    /// 宿主侧关联闭包表的回调标识。
    public let callbackID: UInt64

    /// 撤销要连接远端时记在 Activity 的 Remote 页的对象。
    public let target: ActivityTarget?

    /// 撤销放弃的进行中操作。
    public let abortedOperation: HeadlessAbortedOperation?

    /// 撤销成功后需执行的窗口状态调整。
    public let afterUndo: PostUndoEffect?

    /// 重做成功后需执行的窗口状态调整。
    public let afterRedo: PostUndoEffect?

    /// 撤销时工作区有已跟踪改动是否先询问储藏。
    public let asksToStash: Bool

    /// 创建反向操作元数据。
    public init(
        callbackID: UInt64,
        target: ActivityTarget? = nil,
        abortedOperation: HeadlessAbortedOperation? = nil,
        afterUndo: PostUndoEffect? = nil,
        afterRedo: PostUndoEffect? = nil,
        asksToStash: Bool = false
    ) {
        self.callbackID = callbackID
        self.target = target
        self.abortedOperation = abortedOperation
        self.afterUndo = afterUndo
        self.afterRedo = afterRedo
        self.asksToStash = asksToStash
    }
}

// MARK: - HeadlessInversePrepareState

/// 反向操作在原操作之前执行准备步骤的结果。
public enum HeadlessInversePrepareState: Sendable, Equatable {
    /// 读出了反向操作元数据。
    case prepared(HeadlessInverseEntryMetadata)

    /// 这次操作不改动要撤销的内容。
    case unchanged

    /// 准备失败，这次操作无法撤销。
    case unavailable
}

// MARK: - HeadlessInverseRecordOutcome

/// 反向操作登记决策。
public enum HeadlessInverseRecordOutcome: Sendable, Equatable {
    /// 确认有效，按条目登记到撤销栈。
    case record(HeadlessUndoEntry, droppedCallbackIDs: [UInt64])

    /// 未发生需要撤销的改动。
    case unchanged(droppedCallbackIDs: [UInt64])

    /// 无法撤销，已清空撤销栈并标记不可撤销。
    case irreversible(droppedCallbackIDs: [UInt64])
}

// MARK: - HeadlessInverseRedoOutcome

/// 重做期间反向操作核对决策。
public enum HeadlessInverseRedoOutcome: Sendable, Equatable {
    /// 确认有效，按新载荷压回撤销栈。
    case record(HeadlessUndoEntryKind, droppedCallbackIDs: [UInt64])

    /// 未发生需要撤销的改动，条目退出重做栈。
    case unchanged(droppedCallbackIDs: [UInt64])

    /// 无法撤销，已清空撤销栈并标记不可撤销。
    case irreversible(droppedCallbackIDs: [UInt64])
}

// MARK: - HeadlessSnapshotFinalizeInput

/// 结算成功快照写操作所需的输入参数集合。
package struct HeadlessSnapshotFinalizeInput {
    /// 默认操作描述符。
    package let defaultOperation: OperationDescriptor

    /// 远端活动目标。
    package let target: ActivityTarget?

    /// 撤销时是否询问储藏。
    package let asksToStash: Bool

    /// 操作前捕获的仓库状态。
    package let before: RepositoryState?

    /// 分步快照记录器。
    package let steps: HeadlessUndoSteps

    /// 操作移进废纸篓的条目。
    package let trashed: [TrashedItem]

    /// 若停在冲突上供占位的预分配回调标识。
    package let conflictCallbackID: UInt64

    /// 创建快照结算输入。
    package init(
        defaultOperation: OperationDescriptor,
        target: ActivityTarget?,
        asksToStash: Bool,
        before: RepositoryState?,
        steps: HeadlessUndoSteps,
        trashed: [TrashedItem],
        conflictCallbackID: UInt64
    ) {
        self.defaultOperation = defaultOperation
        self.target = target
        self.asksToStash = asksToStash
        self.before = before
        self.steps = steps
        self.trashed = trashed
        self.conflictCallbackID = conflictCallbackID
    }
}
