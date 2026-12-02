import Foundation
import SpookyDomain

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

// MARK: - WriteQueueItem

/// 交给无头仓库写队列的单次写操作登记，不依赖任何窗口或视图类型。
@MainActor
public final class WriteQueueItem {
    /// 唯一标识。
    public let id: UUID

    /// 写操作所属仓库。
    public let location: RepositoryLocation

    /// 提交它的会话标识；无会话的后台 / 管理写入为 nil。
    public let ownerID: UUID?

    /// 结构化操作描述符。
    public let operation: OperationDescriptor

    /// 是否不由用户直接发起（如自动获取）：不排队，用户写操作进来时让路，失败不级联取消。
    public let isBackground: Bool

    /// 是否改动工作区或索引。
    public let touchesWorkingCopy: Bool

    /// 后台写操作执行期间给用户写操作让路的回调，队列只触发一次。
    public var giveWay: (@MainActor (OperationDescriptor) -> Void)? = nil

    /// 轮到前等待提交方与前一项刷新完成。
    let waitForRefresh: (@MainActor () async -> Void)?

    /// 轮到时判断提交会话是否仍然持有当前仓库。
    let isOwnerAlive: @MainActor () -> Bool

    /// 轮到时的前提可用性核对。
    let isAvailable: @MainActor () -> Bool

    /// 轮到时开始执行；返回 false 表示正在询问用户并占着轮次等待答复。
    let start: @MainActor (WriteQueueItem) -> Bool

    /// 未执行即结束时的收尾回调（更新等待中的活动记录并撤回乐观 UI 状态）。
    let onEnd: @MainActor (WriteQueueReason) -> Void

    /// 创建无头写队列条目。
    public init(
        id: UUID = UUID(),
        location: RepositoryLocation,
        ownerID: UUID? = nil,
        operation: OperationDescriptor,
        isBackground: Bool = false,
        touchesWorkingCopy: Bool = true,
        waitForRefresh: (@MainActor () async -> Void)? = nil,
        isOwnerAlive: @escaping @MainActor () -> Bool = { true },
        isAvailable: @escaping @MainActor () -> Bool = { true },
        start: @escaping @MainActor (WriteQueueItem) -> Bool = { _ in true },
        onEnd: @escaping @MainActor (WriteQueueReason) -> Void = { _ in }
    ) {
        self.id = id
        self.location = location
        self.ownerID = ownerID
        self.operation = operation
        self.isBackground = isBackground
        self.touchesWorkingCopy = touchesWorkingCopy
        self.waitForRefresh = waitForRefresh
        self.isOwnerAlive = isOwnerAlive
        self.isAvailable = isAvailable
        self.start = start
        self.onEnd = onEnd
    }
}

// MARK: - WriteQueueEngine

/// 跨窗口共享的无头仓库写队列引擎：每个仓库同一时刻仅允许一个写操作执行，
/// 其余按提交顺序排队，支持失败级联取消、断线取消、后台让路与显式增量事件流。
@MainActor
public final class WriteQueueEngine {
    /// 单个仓库的队列通道。
    private struct Lane {
        /// 正在执行，或轮到时正在等刷新、核对与询问用户的条目。
        var current: WriteQueueItem? = nil

        /// `current` 是否已进入执行态。
        var isExecuting = false

        /// 排队等待中的条目，按先进先出排列。
        var pending: [WriteQueueItem] = []

        /// 通道是否完全空闲。
        var isEmpty: Bool { current == nil && pending.isEmpty }
    }

    /// 诊断日志端口。
    private let diagnostics: any DiagnosticsPort

    /// 各仓库的写队列通道，空闲仓库不保留键。
    private var lanes: [RepositoryLocation: Lane] = [:]

    /// 队列变化事件订阅回调。
    public var onChange: (@MainActor (WriteQueueEvent) -> Void)? = nil

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<WriteQueueEvent>.Continuation] = [:]

    /// 创建无头写队列引擎。
    ///
    /// - Parameter diagnostics: 结构化诊断日志端口。
    package init(diagnostics: any DiagnosticsPort = NoopDiagnostics()) {
        self.diagnostics = diagnostics
    }

    /// 订阅队列状态与条目结束事件流。
    public func events() -> AsyncStream<WriteQueueEvent> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<WriteQueueEvent>.makeStream()
        streamContinuations[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.streamContinuations.removeValue(forKey: id)
            }
        }
        return stream
    }

    /// 仓库是否完全空闲（无执行中、也无排队的写操作）。
    public func isIdle(_ location: RepositoryLocation) -> Bool {
        lanes[location] == nil
    }

    /// 仓库是否有用户发起的写操作在执行或排队；仅有后台写操作执行时为假。
    public func hasUserWrite(in location: RepositoryLocation) -> Bool {
        guard let lane = lanes[location] else {
            return false
        }

        return !lane.pending.isEmpty || lane.current.map { !$0.isBackground } ?? false
    }

    /// 仓库当前正在执行的写操作；轮到时还在刷新核对或询问用户的不算。
    public func executing(in location: RepositoryLocation) -> WriteQueueItem? {
        guard let lane = lanes[location], lane.isExecuting else {
            return nil
        }

        return lane.current
    }

    /// 仓库空闲时将条目登记为执行中并返回 true；不空闲时返回 false。
    public func begin(_ item: WriteQueueItem) -> Bool {
        guard isIdle(item.location) else {
            return false
        }

        lanes[item.location] = Lane(current: item, isExecuting: true)
        emitLaneChanged(for: item.location)
        return true
    }

    /// 将写操作排入仓库队列末尾；若当前正在执行的是后台写操作且可让路，则通知其立即停下让路。
    public func enqueue(_ item: WriteQueueItem) {
        var lane = lanes[item.location] ?? Lane()
        lane.pending.append(item)
        lanes[item.location] = lane
        emitLaneChanged(for: item.location)

        // 自动获取等后台写操作不阻挡用户发起的写操作，停下不算失败
        guard
            !item.isBackground,
            lane.isExecuting,
            let current = lane.current,
            let giveWay = current.giveWay
        else {
            return
        }

        current.giveWay = nil
        giveWay(item.operation)
    }

    /// 轮到时在询问用户的写操作获得确认后转为执行中；已被取消时返回 false。
    public func resume(_ item: WriteQueueItem) -> Bool {
        guard let lane = lanes[item.location], lane.current === item, !lane.isExecuting else {
            return false
        }

        lanes[item.location]?.isExecuting = true
        emitLaneChanged(for: item.location)
        return true
    }

    /// 执行中的写操作结束：释放当前槽位并推进队列中的下一项。
    public func finish(_ item: WriteQueueItem) {
        guard var lane = lanes[item.location], lane.current === item else {
            return
        }

        lane.current = nil
        lane.isExecuting = false
        store(lane, for: item.location)

        advance(item.location, after: item.waitForRefresh)
    }

    /// 用户写操作执行失败：取消后面排队的全部条目并携带失败操作描述符；后台写操作失败不级联取消。
    public func failed(_ item: WriteQueueItem) {
        guard !item.isBackground else {
            return
        }

        remove(in: item.location, reason: .failure(item.operation)) { _ in true }
    }

    /// 取消指定的等待条目。
    public func cancel(_ item: WriteQueueItem) {
        remove(in: item.location, reason: .user) { $0 === item }
    }

    /// 服务器仓库断开连接：取消全部尚未执行的条目，不在重连后继续执行。
    public func disconnected(_ location: RepositoryLocation) {
        remove(in: location, reason: .disconnected) { _ in true }
    }

    /// 指定会话关闭或切换仓库：取消该会话在仓库中排队的条目，其它会话的条目不受影响。
    public func closed(ownerID: UUID, in location: RepositoryLocation) {
        remove(in: location, reason: .closed) { $0.ownerID == ownerID }
    }

    /// 取消全部仓库中等待中的条目，供应用退出或引擎关闭调用。
    public func cancelAllPending() {
        for location in Array(lanes.keys) {
            remove(in: location, reason: .closed) { _ in true }
        }
    }

    /// 显式关闭写队列引擎：取消所有等待条目并结束事件流。
    public func close() {
        cancelAllPending()

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 写回通道状态并广播增量事件；空通道直接移除。
    private func store(_ lane: Lane, for location: RepositoryLocation) {
        lanes[location] = lane.isEmpty ? nil : lane
        emitLaneChanged(for: location)
    }

    /// 没有正在执行或核对的条目时取出下一项：等待前后刷新完成后再核对并启动。
    private func advance(
        _ location: RepositoryLocation,
        after previousRefresh: (@MainActor () async -> Void)?
    ) {
        guard var lane = lanes[location], lane.current == nil, !lane.pending.isEmpty else {
            return
        }

        let next = lane.pending.removeFirst()
        lane.current = next
        lanes[location] = lane
        emitLaneChanged(for: location)

        Task {
            // 核对与执行看到的是前一次写入刷新完成后的真实状态
            await previousRefresh?()
            await next.waitForRefresh?()

            // 等待刷新期间若已被取消则不再推进
            guard lanes[location]?.current === next else {
                return
            }

            turn(next)
        }
    }

    /// 轮到某个条目：依次核对会话存活与操作前提，通过后开始执行。
    private func turn(_ item: WriteQueueItem) {
        guard item.isOwnerAlive() else {
            remove(in: item.location, reason: .closed) { $0 === item }
            return
        }

        guard item.isAvailable() else {
            remove(in: item.location, reason: .changed) { $0 === item }
            return
        }

        lanes[item.location]?.isExecuting = true
        emitLaneChanged(for: item.location)

        // 若条目需要先询问用户则释放执行标记，但保留轮次直至答复或取消
        if !item.start(item) {
            lanes[item.location]?.isExecuting = false
            emitLaneChanged(for: item.location)
        }
    }

    /// 移除尚未开始执行的匹配条目并通知原因，再尝试推进下一项。
    private func remove(
        in location: RepositoryLocation,
        reason: WriteQueueReason,
        where matches: (WriteQueueItem) -> Bool
    ) {
        guard var lane = lanes[location] else {
            return
        }

        var removed = lane.pending.filter(matches)
        lane.pending.removeAll(where: matches)

        if let current = lane.current, !lane.isExecuting, matches(current) {
            removed.insert(current, at: 0)
            lane.current = nil
        }

        guard !removed.isEmpty else {
            return
        }

        store(lane, for: location)

        for item in removed {
            item.onEnd(reason)
            emit(.itemEnded(id: item.id, location: location, operation: item.operation, reason: reason))

            diagnostics.log(
                category: "RepositoryWriteQueue",
                level: .info,
                message: "排队的写操作没有执行",
                fields: [
                    DiagnosticEntry("operation", .public(item.operation.logName)),
                    DiagnosticEntry("reason", .public(reason.category)),
                ]
            )
        }

        advance(location, after: nil)
    }

    /// 发送指定仓库的通道状态变更事件。
    private func emitLaneChanged(for location: RepositoryLocation) {
        emit(.laneChanged(
            location: location,
            isIdle: isIdle(location),
            hasUserWrite: hasUserWrite(in: location),
            executingOperation: executing(in: location)?.operation
        ))
    }

    /// 向回调与全部流消费者广播事件。
    private func emit(_ event: WriteQueueEvent) {
        onChange?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}
