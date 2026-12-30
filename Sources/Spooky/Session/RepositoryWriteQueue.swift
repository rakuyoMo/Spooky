import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositoryWrite

/// 交给仓库写队列的一个写操作：仓库空闲时立即执行，否则排在这个仓库的队列里，轮到时按当时的状态核对后再执行。
@MainActor
final class RepositoryWrite {
    /// 写操作所在的仓库。
    let location: RepositoryLocation

    /// 结构化操作描述符，写进日志与后面排着的写操作被取消的原因。
    let operation: OperationDescriptor

    /// 不由用户直接发起的写操作（自动获取）：不排队，用户发起的写操作排进来时停下让路，失败时不取消后面排着的写操作。
    let isBackground: Bool

    /// 改动工作区或索引；执行期间文件列表变灰。
    let touchesWorkingCopy: Bool

    /// 底层无头写队列条目。
    let item: WriteQueueItem

    /// 等待中的 Activity 记录与它所在的列表；立即执行的写操作没有。
    var waiting: (record: RepositoryActivity, activities: RepositoryActivities)? = nil

    /// 后台写操作执行期间给用户发起的写操作让路：在记录里写明让给了谁，再停下；参数是那个操作的结构化描述符。
    /// 由执行段设置，队列只调用一次。
    var giveWay: (@MainActor (OperationDescriptor) -> Void)? {
        get { item.giveWay }
        set { item.giveWay = newValue }
    }

    /// 提交它的会话；仓库管理详情区的写入没有会话。
    private(set) weak var session: RepositorySession? = nil

    /// 提交时是否关联了宿主会话；用于区分无会话写入与会话已释放的写入。
    private let hasSession: Bool

    /// 提交时会话的代次；会话关闭或换了仓库后，这一项不再属于它。
    private let generation: Int

    /// 轮到时的核对，与入口所用的 `can…` 规则相同，参数是提交它的会话；为 nil 时只核对仓库能否写入。
    private let available: (@MainActor (RepositorySession) -> Bool)?

    /// 在队列里取消或轮到时没有执行时，按撤回原因撤回先显示的目标状态。
    private let withdraw: (@MainActor (WriteQueueReason) -> Void)?

    /// 轮到时开始执行；返回是否已开始执行，为假时这一项正在询问用户，占着轮次等答复。
    private let start: (@MainActor (RepositoryWrite) -> Bool)?

    /// 提交它的会话仍显示着这个仓库时为这个会话；会话已关闭或换了仓库时为 nil。
    var owner: RepositorySession? {
        guard let session, session.generation == generation, session.repository == location else {
            return nil
        }

        return session
    }

    /// 建立一个写操作。
    ///
    /// - Parameters:
    ///   - location: 写操作所在的仓库。
    ///   - session: 提交它的会话；仓库管理详情区的写入传 nil。
    ///   - operation: 结构化操作描述符。
    ///   - isBackground: 是否不由用户直接发起。
    ///   - touchesWorkingCopy: 是否改动工作区或索引。
    ///   - available: 轮到时的核对；nil 时只核对仓库能否写入。
    ///   - withdraw: 没有执行就结束时撤回先显示的目标状态。
    ///   - start: 轮到时开始执行，返回是否已开始执行；只在仓库空闲时执行、从不排队的写入不传。
    init(
        location: RepositoryLocation,
        session: RepositorySession?,
        operation: OperationDescriptor,
        isBackground: Bool = false,
        touchesWorkingCopy: Bool = true,
        available: (@MainActor (RepositorySession) -> Bool)? = nil,
        withdraw: (@MainActor (WriteQueueReason) -> Void)? = nil,
        start: (@MainActor (RepositoryWrite) -> Bool)? = nil
    ) {
        self.location = location
        self.session = session
        hasSession = session != nil
        generation = session?.generation ?? 0
        self.operation = operation
        self.isBackground = isBackground
        self.touchesWorkingCopy = touchesWorkingCopy
        self.available = available
        self.withdraw = withdraw
        self.start = start

        item = WriteQueueItem(
            location: location,
            ownerID: session?.engineHandle.id,
            ownerGeneration: session.map { UInt64(max(0, $0.generation)) },
            operation: operation,
            isBackground: isBackground,
            touchesWorkingCopy: touchesWorkingCopy
        )
        item.delegate = self
    }

    /// 没有执行就结束：等待中的记录写上结构化状态与原因后结束，撤回先显示的目标状态。
    private func end(_ reason: WriteQueueReason) {
        if let waiting {
            if let note = reason.note {
                waiting.record.appendNote(note, isError: true, trailingNewline: true)
            }

            waiting.record.status = reason.status
            waiting.activities.finishWaiting(waiting.record)
            self.waiting = nil
        }

        withdraw?(reason)
    }
}

// MARK: WriteQueueItemDelegate

extension RepositoryWrite: WriteQueueItemDelegate {
    /// 提交会话仍存在时需要等待其刷新完成。
    var hasRefreshWaiter: Bool {
        session != nil
    }

    /// 轮到前等待提交会话完成当前刷新。
    func waitForRefresh() async {
        await session?.waitForRefresh()
    }

    /// 轮到时判断提交会话是否仍然持有当前仓库。
    func isOwnerAlive() -> Bool {
        !hasSession || owner != nil
    }

    /// 轮到时的前提可用性核对。
    func isAvailable() -> Bool {
        guard hasSession else {
            return true
        }

        guard let owner else {
            return false
        }

        return owner.canWrite && (available?(owner) ?? true)
    }

    /// 轮到时开始执行。
    func startWrite() -> Bool {
        start?(self) ?? true
    }

    /// 未执行即结束时的收尾处理。
    func endWrite(_ reason: WriteQueueReason) {
        end(reason)
    }
}

// MARK: - RepositoryWriteQueue

/// App 内每个仓库一条写队列的 `@Observable` UI 桥接层，全部窗口共用：状态机与诊断日志委托给无头 `WriteQueueEngine`。
@MainActor
@Observable
final class RepositoryWriteQueue {
    /// 等待中的写操作没有执行就结束的原因，复用无头引擎层的纯值定义。
    typealias Reason = WriteQueueReason

    /// 底层无头写队列引擎。
    @ObservationIgnored
    let core: WriteQueueEngine

    /// 单仓库热查询本地缓存是否有效，在 `core.onRevisionChanged` 时立即失效。
    @ObservationIgnored
    private var hasFastCache = false

    /// 本地缓存命中的仓库位置。
    @ObservationIgnored
    private var fastLocation = RepositoryLocation.local(path: "")

    /// 本地缓存的仓库空闲标记。
    @ObservationIgnored
    private var fastIsIdle = true

    /// 本地缓存的用户写入标记。
    @ObservationIgnored
    private var fastHasUserWrite = false

    /// 本地缓存的当前执行写操作（随队列修订失效清零）。
    @ObservationIgnored
    private var fastExecuting: RepositoryWrite? = nil

    /// 驱动 `@Observable` 跨窗口刷新的单调版本号。
    private var revision = 0

    /// 创建写队列桥接实例，默认使用独立的无头写队列引擎。
    ///
    /// - Parameter core: 无头写队列引擎实例。
    init(core: WriteQueueEngine = WriteQueueEngine()) {
        self.core = core

        core.onRevisionChanged = { [weak self] in
            self?.hasFastCache = false
            self?.fastExecuting = nil
            self?.revision &+= 1
        }
    }

    /// 仓库空闲：没有执行中、也没有排队的写操作。
    func isIdle(_ location: RepositoryLocation) -> Bool {
        _ = revision

        if hasFastCache, fastLocation == location {
            return fastIsIdle
        }

        return refreshFastCache(for: location).isIdle
    }

    /// 指定写操作是否仍处于队列活跃表中（含执行中、等待中与询问中）。
    func contains(_ write: RepositoryWrite) -> Bool {
        _ = revision
        return core.contains(write.item)
    }

    /// 仓库有用户发起的写操作在执行或排队；只有后台写操作在执行时为假。
    func hasUserWrite(in location: RepositoryLocation) -> Bool {
        _ = revision

        if hasFastCache, fastLocation == location {
            return fastHasUserWrite
        }

        return refreshFastCache(for: location).hasUserWrite
    }

    /// 仓库里正在执行的写操作；轮到时还在核对或在询问用户的不算。
    func executing(in location: RepositoryLocation) -> RepositoryWrite? {
        _ = revision

        if hasFastCache, fastLocation == location {
            return fastExecuting
        }

        return refreshFastCache(for: location).executing
    }

    /// 仓库空闲时把写操作登记为执行中并返回真，调用方随即开始执行；不空闲时不登记，返回假。
    func begin(_ write: RepositoryWrite) -> Bool {
        write.item.retainedOwner = write

        guard core.begin(write.item) else {
            write.item.retainedOwner = nil
            return false
        }

        hasFastCache = true
        fastLocation = write.location
        fastIsIdle = false
        fastHasUserWrite = !write.isBackground
        fastExecuting = write
        return true
    }

    /// 把写操作排在仓库队列的最后；正在执行的是后台写操作时让它停下，这一项接着轮到。
    func enqueue(_ write: RepositoryWrite) {
        write.item.retainedOwner = write
        core.enqueue(write.item)
    }

    /// 轮到时在询问用户的写操作得到答复后开始执行：它仍占着轮次时登记为执行中并返回真；已被取消时返回假。
    func resume(_ write: RepositoryWrite) -> Bool {
        core.resume(write.item)
    }

    /// 执行中的写操作结束：轮到队列里的下一项。
    func finish(_ write: RepositoryWrite) {
        core.finish(write.item)
    }

    /// 执行中的用户写操作失败：后面排着的全部取消，原因写明失败的是哪个操作。
    func failed(_ write: RepositoryWrite) {
        core.failed(write.item)
    }

    /// 用户在活动区或 Activity 窗口取消一项等待中的写操作。
    func cancel(_ write: RepositoryWrite) {
        core.cancel(write.item)
    }

    /// 服务器仓库断开：排着的全部取消，不在重连后执行；执行中的由执行段按中断与核对处理。
    func disconnected(_ location: RepositoryLocation) {
        core.disconnected(location)
    }

    /// 窗口关闭或换了仓库：取消这个会话排着的写操作，别的会话提交的照常。
    ///
    /// - Parameters:
    ///   - session: 关闭的会话。
    ///   - location: 会话关闭前显示的仓库。
    func closed(_ session: RepositorySession, in location: RepositoryLocation) {
        core.closed(ownerID: session.engineHandle.id, in: location)
    }

    /// App 退出：全部仓库排着的写操作取消；执行中的由各窗口照退出流程取消并等待。
    func cancelAllPending() {
        core.cancelAllPending()
    }

    /// 读取并刷新指定仓库的本地只读通道缓存。
    private func refreshFastCache(
        for location: RepositoryLocation
    ) -> (isIdle: Bool, hasUserWrite: Bool, executing: RepositoryWrite?) {
        let snapshot = core.laneSnapshot(for: location)
        let executing = snapshot.executingItem?.retainedOwner as? RepositoryWrite
        hasFastCache = true
        fastLocation = location
        fastIsIdle = snapshot.isIdle
        fastHasUserWrite = snapshot.hasUserWrite
        fastExecuting = executing
        return (snapshot.isIdle, snapshot.hasUserWrite, executing)
    }
}
