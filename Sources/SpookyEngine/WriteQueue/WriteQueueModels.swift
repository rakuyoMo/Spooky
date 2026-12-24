import Foundation
import SpookyDomain
import Synchronization

// MARK: - WriteQueueReason

/// 等待中的写操作未执行即结束的原因。
public enum WriteQueueReason: Equatable, Sendable {
    /// 用户主动取消。
    case user

    /// 执行中的用户写操作失败，携带失败操作描述符。
    case failure(OperationDescriptor)

    /// 提交它的会话已关闭或切换仓库，或应用退出。
    case closed

    /// 服务器仓库断开连接。
    case disconnected

    /// 轮到时前提核对不通过。
    case changed

    /// 记录的结构化状态：核对不通过记为已跳过，其余记为取消。
    public var status: ActivityStatus {
        switch self {
        case .changed: .skipped
        case .user, .failure, .closed, .disconnected: .cancelled
        }
    }

    /// 附加到活动记录输出的结构化说明；用户取消、关窗与退出不写。
    public var note: ActivityLogNote? {
        switch self {
        case .failure(let operation): .queueCancelledAfterFailure(operation)
        case .changed: .queueSkipped
        case .disconnected: .queueCancelledDisconnected
        case .user, .closed: nil
        }
    }

    /// 诊断日志使用的原因类别名。
    public var category: String {
        switch self {
        case .user: "user"
        case .failure: "failure"
        case .closed: "closed"
        case .disconnected: "disconnected"
        case .changed: "changed"
        }
    }
}

// MARK: - WriteQueueEvent

/// 无头写队列发出的增量事件。
public enum WriteQueueEvent: Sendable, Equatable {
    /// 指定仓库的队列状态发生变化。
    case laneChanged(
        location: RepositoryLocation,
        isIdle: Bool,
        hasUserWrite: Bool,
        executingOperation: OperationDescriptor?
    )

    /// 等待中的写操作未执行即结束。
    case itemEnded(id: UUID, location: RepositoryLocation, operation: OperationDescriptor, reason: WriteQueueReason)
}

// MARK: - WriteQueueItemDelegate

/// 写队列条目无闭包委托接口：由宿主包装类型直接实现，避免每次创建写操作都分配 5 个转发闭包。
@MainActor
package protocol WriteQueueItemDelegate: AnyObject {
    /// 是否有需要等待的刷新动作。
    var hasRefreshWaiter: Bool { get }

    /// 轮到前等待提交方与前一项刷新完成。
    func waitForRefresh() async

    /// 轮到时判断提交会话是否仍然持有当前仓库。
    func isOwnerAlive() -> Bool

    /// 轮到时的前提可用性核对。
    func isAvailable() -> Bool

    /// 轮到时开始执行；返回 `false` 表示正在询问用户并占着轮次等待答复。
    func startWrite() -> Bool

    /// 未执行即结束时的收尾回调。
    func endWrite(_ reason: WriteQueueReason)
}

// MARK: - WriteQueueItem

/// 交给无头仓库写队列的单次写操作登记，不依赖任何窗口或视图类型。
@MainActor
public final class WriteQueueItem {
    /// 进程内单调递增的紧凑槽位编码生成器，用于零分配跨 FFI 整数索引。
    private static let nextSlotID = Atomic<UInt32>(1)

    /// 显式传入或惰性合成的唯一标识；未访问 `id` 属性时不触发 `UUID` 生成。
    private var explicitID: UUID? = nil

    /// 进程内唯一整数槽位标识（跳过 `0`）。
    package let slotID: UInt32

    /// 构造时是否显式传入了自定义 `UUID`，用于仅在必要时还原 `events()` 流中的条目标识。
    package let hasExplicitID: Bool

    /// 无闭包委托对象；设置后生命周期回调直接经虚表分派，不触发闭包堆分配。
    package weak var delegate: (any WriteQueueItemDelegate)? = nil

    /// 队列活跃期保持宿主包装对象存活的强引用，移出队列或关闭引擎时立即置 `nil` 破环释放。
    package var retainedOwner: AnyObject? = nil

    /// 唯一标识（未显式传入时按 `slotID` 确定性惰性合成合法 v4 `UUID`）。
    public var id: UUID {
        if let explicitID {
            return explicitID
        }

        let synthesized = Self.synthesizedUUID(for: slotID)
        explicitID = synthesized
        return synthesized
    }

    /// 是否有需要等待的刷新动作。
    package var hasRefreshWaiter: Bool {
        if let delegate {
            return delegate.hasRefreshWaiter
        }

        return waitForRefresh != nil
    }

    /// 写操作所属仓库。
    public let location: RepositoryLocation

    /// 提交它的会话标识；无会话的后台 / 管理写入为 `nil`。
    public let ownerID: UUID?

    /// 提交时会话的代次；无会话时为 `nil`。
    public let ownerGeneration: UInt64?

    /// 结构化操作描述符。
    public let operation: OperationDescriptor

    /// 是否不由用户直接发起（如自动获取）：不排队，用户写操作进来时让路，失败不级联取消。
    public let isBackground: Bool

    /// 是否改动工作区或索引。
    public let touchesWorkingCopy: Bool

    /// 后台写操作执行期间给用户写操作让路的回调，队列只触发一次。
    public var giveWay: (@MainActor (OperationDescriptor) -> Void)? = nil

    /// 轮到前等待提交方与前一项刷新完成。
    public let waitForRefresh: (@MainActor () async -> Void)?

    /// 轮到时判断提交会话是否仍然持有当前仓库。
    public let isOwnerAlive: (@MainActor () -> Bool)?

    /// 轮到时的前提可用性核对。
    public let isAvailable: (@MainActor () -> Bool)?

    /// 轮到时开始执行；返回 `false` 表示正在询问用户并占着轮次等待答复。
    public let start: (@MainActor (WriteQueueItem) -> Bool)?

    /// 未执行即结束时的收尾回调（更新等待中的活动记录并撤回乐观 UI 状态）。
    public let onEnd: (@MainActor (WriteQueueReason) -> Void)?

    /// 创建无头写队列条目。
    public init(
        id: UUID? = nil,
        location: RepositoryLocation,
        ownerID: UUID? = nil,
        ownerGeneration: UInt64? = nil,
        operation: OperationDescriptor,
        isBackground: Bool = false,
        touchesWorkingCopy: Bool = true,
        waitForRefresh: (@MainActor () async -> Void)? = nil,
        isOwnerAlive: (@MainActor () -> Bool)? = nil,
        isAvailable: (@MainActor () -> Bool)? = nil,
        start: (@MainActor (WriteQueueItem) -> Bool)? = nil,
        onEnd: (@MainActor (WriteQueueReason) -> Void)? = nil
    ) {
        explicitID = id
        hasExplicitID = id != nil
        slotID = Self.allocateSlotID()
        self.location = location
        self.ownerID = ownerID
        self.ownerGeneration = ownerGeneration
        self.operation = operation
        self.isBackground = isBackground
        self.touchesWorkingCopy = touchesWorkingCopy
        self.waitForRefresh = waitForRefresh
        self.isOwnerAlive = isOwnerAlive
        self.isAvailable = isAvailable
        self.start = start
        self.onEnd = onEnd
    }

    /// 等待提交方刷新完成。
    package func performWaitForRefresh() async {
        if let delegate {
            if delegate.hasRefreshWaiter {
                await delegate.waitForRefresh()
            }

            return
        }

        await waitForRefresh?()
    }

    /// 判断提交会话是否仍然持有当前仓库。
    package func checkOwnerAlive() -> Bool {
        delegate?.isOwnerAlive() ?? isOwnerAlive?() ?? true
    }

    /// 判断轮到时的前提是否满足。
    package func checkAvailable() -> Bool {
        delegate?.isAvailable() ?? isAvailable?() ?? true
    }

    /// 触发开始执行；返回 `false` 表示已弹出询问并占住轮次。
    package func performStart() -> Bool {
        if let delegate {
            return delegate.startWrite()
        }

        return start?(self) ?? true
    }

    /// 执行结束清理并立刻清空强引用包装对象，防止形成引用环。
    package func performEnd(_ reason: WriteQueueReason) {
        if let delegate {
            delegate.endWrite(reason)
        } else {
            onEnd?(reason)
        }

        retainedOwner = nil
    }
}

// MARK: WriteQueueItem + SlotAllocation

extension WriteQueueItem {
    /// 分配下一个非零紧凑槽位标识。
    private static func allocateSlotID() -> UInt32 {
        while true {
            let value = nextSlotID.wrappingAdd(1, ordering: .relaxed).oldValue

            if value != 0 {
                return value
            }
        }
    }

    /// 将整数槽位确定性编码为合法 RFC 4122 v4 `UUID`。
    package nonisolated static func synthesizedUUID(for slotID: UInt32) -> UUID {
        let bytes: uuid_t = (
            0x57, 0x51, 0x49, 0x44,
            0x00, 0x00,
            0x40, 0x00,
            0x80, 0x00,
            0x00, 0x00,
            UInt8((slotID >> 24) & 0xFF),
            UInt8((slotID >> 16) & 0xFF),
            UInt8((slotID >> 8) & 0xFF),
            UInt8(slotID & 0xFF)
        )

        return UUID(uuid: bytes)
    }
}
