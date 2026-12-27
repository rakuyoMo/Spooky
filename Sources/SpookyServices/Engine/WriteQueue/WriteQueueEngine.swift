import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - WriteQueueEngine

/// 跨窗口共享的无头仓库写队列引擎：薄桥接至 Rust ``FfiWriteQueueEngine``，
/// 使用紧凑整数槽位走纯寄存器 FFI 路径，并仅在存在外部订阅者时惰性开启 Rust 事件回调。
@MainActor
public final class WriteQueueEngine {
    /// 单个仓库通道只读投影。
    private struct LaneProjection {
        /// 通道是否完全空闲（常规容量内保留槽位以避免高频哈希节点增删）。
        var isIdle: Bool

        /// 是否有用户发起的写操作在执行或排队。
        var hasUserWrite: Bool

        /// 当前正在执行的写操作条目；进入非执行态或清理队列时置 `nil`，避免每轮分配弱引用边表。
        var executingItem: WriteQueueItem? = nil
    }

    /// 底层 Rust 写队列引擎句柄。
    package let ffi: FfiWriteQueueEngine

    /// 队列变化事件订阅回调；仅在设为非 `nil` 时按需注册 Rust 反向回调。
    public var onChange: (@MainActor (WriteQueueEvent) -> Void)? = nil {
        didSet {
            if onChange != nil {
                ensureFFISubscription()
            }
        }
    }

    /// 供 `@Observable` 桥接层使用的轻量修订通知，不经由 `WriteQueueEvent` 序列化往返。
    package var onRevisionChanged: (@MainActor () -> Void)? = nil

    /// 内部观察回调表。
    private var observers: [UUID: @MainActor (WriteQueueEvent) -> Void] = [:]

    /// 活跃写队列条目表（键为整数 `item.slotID`）。
    private var items: [UInt32: WriteQueueItem] = [:]

    /// 显式指定自定义 `UUID` 的条目映射，仅在 `hasExplicitID` 为真时写入以在常规期保持零分配。
    private var explicitItemIDs: [UInt32: UUID] = [:]

    /// 活跃仓库通道只读投影表（以驻留仓库整数代码为键，避免热点查询重复哈希路径）。
    private var activeLanes: [UInt32: LaneProjection] = [:]

    /// 当前非空闲通道数量；为 `0` 时全部通道状态查询直接常数时间返回。
    private var activeLaneCount = 0

    /// 仓库位置驻留代码缓存。
    private var locationCodes: [RepositoryLocation: UInt32] = [:]

    /// 宿主窗口标识驻留代码缓存。
    private var ownerCodes: [UUID: UInt32] = [:]

    /// 操作描述符驻留代码缓存（超过 `1024` 条时清空重建）。
    private var operationCodes: [OperationDescriptor: UInt32] = [:]

    /// 最近一次命中的仓库位置驻留缓存，消除单仓库连续操作时的重复哈希计算。
    private var lastLocationCode: (location: RepositoryLocation, code: UInt32)? = nil

    /// 最近一次命中的宿主标识驻留缓存。
    private var lastOwnerCode: (id: UUID, code: UInt32)? = nil

    /// 最近一次命中的操作描述符驻留缓存。
    private var lastOperationCode: (operation: OperationDescriptor, code: UInt32)? = nil

    /// Rust 事件订阅句柄（按需惰性注册，常规运行期保持为 `0`）。
    private let ffiSubscriptionID = Mutex<UInt64>(0)

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<WriteQueueEvent>.Continuation] = [:]

    /// 正在同步执行 `performStart` 回调的条目槽位集合，允许同步栈内调用 `resume` / `cancel` 而不误入 `AskingUser`。
    private var startingSlotIDs: Set<UInt32> = []

    /// 在 `performStart` 同步栈内已调用过 `resume` 的条目槽位集合。
    private var syncResumedSlotIDs: Set<UInt32> = []

    /// 在 `performStart` 同步栈内已调用过 `cancel` 的条目槽位集合。
    private var syncCancelledSlotIDs: Set<UInt32> = []

    /// 按仓库泳道追踪尚未完成刷新的前一项等待任务，即使队首被取消顺延下一项也须等待前一项刷新完成。
    private var pendingRefreshByLane: [UInt32: (item: WriteQueueItem, task: Task<Void, Never>)] = [:]

    /// 引擎是否已关闭。
    private var isClosed = false

    /// 创建无头写队列引擎。
    ///
    /// - Parameter diagnostics: 兼容既有构造签名的诊断日志端口（诊断日志已由 Rust 核心直接上报）。
    package convenience init(diagnostics _: any DiagnosticsPort = NoopDiagnostics()) {
        self.init(ffi: FfiWriteQueueEngine())
    }

    /// 包装已有 ``FfiWriteQueueEngine`` 句柄；默认不注册反向事件订阅。
    package init(ffi: FfiWriteQueueEngine) {
        self.ffi = ffi
    }

    deinit {
        let subID = ffiSubscriptionID.withLock { $0 }

        if subID != 0 {
            ffi.unsubscribe(id: subID)
        }
    }

    /// 注册内部写队列事件观察回调并返回注销句柄。
    @discardableResult
    package func addObserver(_ observer: @escaping @MainActor (WriteQueueEvent) -> Void) -> UUID {
        ensureFFISubscription()
        let id = UUID()
        observers[id] = observer
        return id
    }

    /// 注销指定句柄对应的内部观察回调。
    package func removeObserver(_ id: UUID) {
        observers.removeValue(forKey: id)
    }

    /// 指定条目是否仍在队列引擎的活跃条目表中。
    package func contains(_ item: WriteQueueItem) -> Bool {
        if items[item.slotID] != nil {
            return true
        }

        guard let locCode = cachedLocationCode(for: item.location) else {
            return false
        }

        return activeLanes[locCode]?.executingItem === item
    }

    /// 订阅队列状态与条目结束事件流（按需惰性注册 Rust 反向回调）。
    public func events() -> AsyncStream<WriteQueueEvent> {
        ensureFFISubscription()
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
        if activeLaneCount == 0 {
            return true
        }

        guard let code = cachedLocationCode(for: location) else {
            return true
        }

        return activeLanes[code]?.isIdle ?? true
    }

    /// 仓库是否有用户发起的写操作在执行或排队；仅有后台写操作执行时为假。
    public func hasUserWrite(in location: RepositoryLocation) -> Bool {
        if activeLaneCount == 0 {
            return false
        }

        guard let code = cachedLocationCode(for: location) else {
            return false
        }

        return activeLanes[code]?.hasUserWrite ?? false
    }

    /// 仓库当前正在执行的写操作；轮到时还在刷新核对或询问用户的不算。
    public func executing(in location: RepositoryLocation) -> WriteQueueItem? {
        if activeLaneCount == 0 {
            return nil
        }

        guard let code = cachedLocationCode(for: location) else {
            return nil
        }

        return activeLanes[code]?.executingItem
    }

    /// 一次查询指定仓库的空闲、用户写入状态与正在执行的条目，避免桥接层重复查表。
    package func laneSnapshot(
        for location: RepositoryLocation
    ) -> (isIdle: Bool, hasUserWrite: Bool, executingItem: WriteQueueItem?) {
        if activeLaneCount == 0 {
            return (true, false, nil)
        }

        guard let code = cachedLocationCode(for: location), let lane = activeLanes[code] else {
            return (true, false, nil)
        }

        return (lane.isIdle, lane.hasUserWrite, lane.executingItem)
    }
}

// MARK: - WriteQueueEngine + Operations

extension WriteQueueEngine {
    // swiftformat:disable acronyms

    /// 仓库空闲时将条目登记为执行中并返回 `true`；不空闲时返回 `false`。
    public func begin(_ item: WriteQueueItem) -> Bool {
        let slotID = item.slotID
        let locCode = locationCode(for: item.location)

        let accepted = ffi.beginSlot(
            locationId: locCode,
            slotId: slotID,
            ownerCode: ownerCode(for: item.ownerID),
            ownerGeneration: item.ownerGeneration ?? 0,
            hasGeneration: item.ownerGeneration != nil,
            opCode: operationCode(for: item.operation),
            isBackground: item.isBackground,
            touchesWorkingCopy: item.touchesWorkingCopy
        )

        guard accepted else {
            item.retainedOwner = nil
            return false
        }

        if item.hasExplicitID {
            explicitItemIDs[slotID] = item.id
        }

        setLaneState(
            locCode: locCode,
            isIdle: false,
            hasUserWrite: !item.isBackground,
            executingItem: item
        )
        onRevisionChanged?()
        return true
    }

    /// 将写操作排入仓库队列末尾；若当前正在执行的是后台写操作且可让路，则同步通知其立即停下让路。
    public func enqueue(_ item: WriteQueueItem) {
        let slotID = item.slotID
        let locCode = locationCode(for: item.location)
        items[slotID] = item

        if item.hasExplicitID {
            explicitItemIDs[slotID] = item.id
        }

        let packed = ffi.enqueueSlot(
            locationId: locCode,
            slotId: slotID,
            ownerCode: ownerCode(for: item.ownerID),
            ownerGeneration: item.ownerGeneration ?? 0,
            hasGeneration: item.ownerGeneration != nil,
            opCode: operationCode(for: item.operation),
            isBackground: item.isBackground,
            touchesWorkingCopy: item.touchesWorkingCopy
        )

        let hasUserWrite = (packed & (1 << 62)) != 0
        let existingExecuting = activeLanes[locCode]?.executingItem

        setLaneState(
            locCode: locCode,
            isIdle: false,
            hasUserWrite: hasUserWrite,
            executingItem: existingExecuting
        )

        onRevisionChanged?()

        let giveWaySlotID = UInt32(truncatingIfNeeded: packed)

        guard giveWaySlotID != 0 else {
            return
        }

        let currentItem = items[giveWaySlotID] ?? (
            existingExecuting?.slotID == giveWaySlotID ? existingExecuting : nil
        )

        guard let currentItem, let giveWay = currentItem.giveWay else {
            return
        }

        currentItem.giveWay = nil
        giveWay(item.operation)
    }

    /// 轮到时在询问用户的写操作获得确认后转为执行中；已被取消时返回 `false`。
    public func resume(_ item: WriteQueueItem) -> Bool {
        if startingSlotIDs.contains(item.slotID) {
            syncResumedSlotIDs.insert(item.slotID)
            return true
        }

        let locCode = locationCode(for: item.location)
        let resumed = ffi.resumeSlot(
            locationId: locCode,
            slotId: item.slotID
        )

        if resumed {
            let hasUserWrite = activeLanes[locCode]?.hasUserWrite ?? !item.isBackground
            setLaneState(
                locCode: locCode,
                isIdle: false,
                hasUserWrite: hasUserWrite,
                executingItem: item
            )
            onRevisionChanged?()
        }

        return resumed
    }

    /// 执行中条目需要询问用户时挂起轮次，释放执行标记但继续占住队列槽位。
    public func holdTurnForPrompt(_ item: WriteQueueItem) -> Bool {
        let locCode = locationCode(for: item.location)
        let held = ffi.holdTurnSlot(
            locationId: locCode,
            slotId: item.slotID
        )

        if held, let existing = activeLanes[locCode], !existing.isIdle {
            if items[item.slotID] == nil {
                items[item.slotID] = item
            }

            if item.hasExplicitID {
                explicitItemIDs[item.slotID] = item.id
            }

            setLaneState(
                locCode: locCode,
                isIdle: false,
                hasUserWrite: existing.hasUserWrite,
                executingItem: nil
            )
            onRevisionChanged?()
        }

        return held
    }

    /// 执行中的写操作结束：释放当前槽位并推进队列中的下一项。
    public func finish(_ item: WriteQueueItem) {
        let locCode = locationCode(for: item.location)
        let packed = ffi.finishSlot(locationId: locCode, slotId: item.slotID)

        guard (packed & (1 << 60)) != 0 else {
            return
        }

        let isIdle = (packed & (1 << 61)) != 0
        let hasUserWrite = (packed & (1 << 62)) != 0
        let nextSlotID = UInt32(truncatingIfNeeded: packed)
        let advanceToken = UInt32((packed >> 32) & 0x0FFF_FFFF)

        let existingExecuting = activeLanes[locCode]?.executingItem
        let removedFromItems = items.isEmpty ? nil : items.removeValue(forKey: item.slotID)

        if !explicitItemIDs.isEmpty {
            explicitItemIDs.removeValue(forKey: item.slotID)
        }
        let previousItem = removedFromItems ?? (
            existingExecuting?.slotID == item.slotID ? existingExecuting : nil
        )

        setLaneState(
            locCode: locCode,
            isIdle: isIdle,
            hasUserWrite: hasUserWrite,
            executingItem: nil
        )
        onRevisionChanged?()

        if nextSlotID != 0 {
            if let previousItem {
                let refreshTask = Task { @MainActor in
                    await previousItem.performWaitForRefresh()
                    previousItem.retainedOwner = nil
                }

                pendingRefreshByLane[locCode] = (item: previousItem, task: refreshTask)
            }

            Task { @MainActor in
                await self.driveAdvance(
                    locationCode: locCode,
                    nextSlotID: nextSlotID,
                    advanceToken: advanceToken
                )
            }
        } else {
            clearPendingRefresh(for: locCode)
            previousItem?.retainedOwner = nil
        }
    }

    /// 用户写操作执行失败：取消后面排队的全部条目并携带失败操作描述符；后台写操作失败不级联取消。
    public func failed(_ item: WriteQueueItem) {
        let outcome = ffi.failedSlot(
            locationId: locationCode(for: item.location),
            slotId: item.slotID
        )
        handleOutcome(outcome)
    }

    /// 取消指定的等待条目。
    public func cancel(_ item: WriteQueueItem) {
        if startingSlotIDs.contains(item.slotID) {
            syncCancelledSlotIDs.insert(item.slotID)
            _ = holdTurnForPrompt(item)
        }

        let locCode = locationCode(for: item.location)
        let packed = ffi.cancelSlot(locationId: locCode, slotId: item.slotID)

        guard (packed & (1 << 60)) != 0 else {
            return
        }

        let isIdle = (packed & (1 << 61)) != 0
        let hasUserWrite = (packed & (1 << 62)) != 0
        let nextSlotID = UInt32(truncatingIfNeeded: packed)
        let advanceToken = UInt32((packed >> 32) & 0x0FFF_FFFF)

        if !items.isEmpty, let endedItem = items.removeValue(forKey: item.slotID) {
            endedItem.performEnd(.user)
        }

        if !explicitItemIDs.isEmpty {
            explicitItemIDs.removeValue(forKey: item.slotID)
        }

        let existingExecuting = activeLanes[locCode]?.executingItem
        let nextExecuting = existingExecuting?.slotID == item.slotID ? nil : existingExecuting

        setLaneState(
            locCode: locCode,
            isIdle: isIdle,
            hasUserWrite: hasUserWrite,
            executingItem: nextExecuting
        )
        onRevisionChanged?()

        if nextSlotID != 0 {
            Task { @MainActor in
                await self.driveAdvance(
                    locationCode: locCode,
                    nextSlotID: nextSlotID,
                    advanceToken: advanceToken
                )
            }
        } else if isIdle {
            clearPendingRefresh(for: locCode)
        }
    }

    // swiftformat:enable acronyms

    /// 服务器仓库断开连接：取消全部尚未执行的条目，不在重连后继续执行。
    public func disconnected(_ location: RepositoryLocation) {
        let outcome = ffi.disconnected(location: EngineFFI.toFFI(location))
        handleOutcome(outcome)
    }

    /// 指定会话关闭或切换仓库：取消该会话在仓库中排队的条目，其它会话的条目不受影响。
    public func closed(ownerID: UUID, in location: RepositoryLocation) {
        // swiftformat:disable acronyms
        let outcome = ffi.closedOwner(
            ownerId: ownerID.uuidString,
            location: EngineFFI.toFFI(location)
        )
        // swiftformat:enable acronyms
        handleOutcome(outcome)
    }

    /// 取消全部仓库中等待中的条目，供应用退出或引擎关闭调用。
    public func cancelAllPending() {
        for outcome in ffi.cancelAllPending() {
            handleOutcome(outcome)
        }
    }

    /// 显式关闭写队列引擎：取消所有等待条目、释放宿主强引用并结束事件流。
    public func close() {
        isClosed = true

        let subID = ffiSubscriptionID.withLock { id in
            let current = id
            id = 0
            return current
        }

        if subID != 0 {
            ffi.unsubscribe(id: subID)
        }

        for outcome in ffi.close() {
            handleOutcome(outcome)
        }

        for item in items.values {
            item.retainedOwner = nil
        }

        for lane in activeLanes.values {
            lane.executingItem?.retainedOwner = nil
        }

        for pending in pendingRefreshByLane.values {
            pending.item.retainedOwner = nil
        }

        pendingRefreshByLane.removeAll()
        startingSlotIDs.removeAll()
        syncResumedSlotIDs.removeAll()
        syncCancelledSlotIDs.removeAll()
        items.removeAll()
        explicitItemIDs.removeAll()
        activeLanes.removeAll()
        activeLaneCount = 0
        observers.removeAll()
        onRevisionChanged?()
        onRevisionChanged = nil
        locationCodes.removeAll()
        ownerCodes.removeAll()
        operationCodes.removeAll()
        lastLocationCode = nil
        lastOwnerCode = nil
        lastOperationCode = nil

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }
}

// MARK: - Turn Advancement & Projections

extension WriteQueueEngine {
    // swiftformat:disable acronyms

    /// 仅在存在外部事件消费者时向 Rust 注册反向回调，常规运行期保持零 FFI 回调。
    private func ensureFFISubscription() {
        guard !isClosed else {
            return
        }

        let alreadySubscribed = ffiSubscriptionID.withLock { $0 != 0 }

        guard !alreadySubscribed else {
            return
        }

        let sink = WriteQueueEventSinkBridge { [weak self] event, executingID, endedSlotID in
            self?.handleFFIEvent(event, executingID: executingID, endedSlotID: endedSlotID)
        }

        let subID = ffi.subscribe(sink: sink)

        ffiSubscriptionID.withLock { current in
            if current == 0 {
                current = subID
            } else if subID != 0 {
                ffi.unsubscribe(id: subID)
            }
        }
    }

    /// 仅从本地缓存查找已有仓库位置代码（不触发 FFI 驻留）。
    private func cachedLocationCode(for location: RepositoryLocation) -> UInt32? {
        if let lastLocationCode, lastLocationCode.location == location {
            return lastLocationCode.code
        }

        if let cached = locationCodes[location] {
            lastLocationCode = (location, cached)
            return cached
        }

        return nil
    }

    /// 统一更新仓库通道只读投影并维护 `activeLaneCount` 计数。
    private func setLaneState(
        locCode: UInt32,
        isIdle: Bool,
        hasUserWrite: Bool,
        executingItem: WriteQueueItem?
    ) {
        if let index = activeLanes.index(forKey: locCode) {
            let wasIdle = activeLanes[index].value.isIdle

            if wasIdle, !isIdle {
                activeLaneCount += 1
            } else if !wasIdle, isIdle {
                activeLaneCount -= 1
            }

            if isIdle, activeLanes.count > 64 {
                activeLanes.remove(at: index)
            } else {
                activeLanes.values[index] = LaneProjection(
                    isIdle: isIdle,
                    hasUserWrite: isIdle ? false : hasUserWrite,
                    executingItem: isIdle ? nil : executingItem
                )
            }
        } else if !isIdle {
            activeLaneCount += 1
            activeLanes[locCode] = LaneProjection(
                isIdle: false,
                hasUserWrite: hasUserWrite,
                executingItem: executingItem
            )
        }
    }

    /// 解析或驻留仓库位置整数代码。
    private func locationCode(for location: RepositoryLocation) -> UInt32 {
        if let cached = cachedLocationCode(for: location) {
            return cached
        }

        let code = ffi.internLocation(location: EngineFFI.toFFI(location))
        locationCodes[location] = code
        lastLocationCode = (location, code)
        return code
    }

    /// 解析或驻留宿主标识整数代码（无宿主为 `0`）。
    private func ownerCode(for ownerID: UUID?) -> UInt32 {
        guard let ownerID else {
            return 0
        }

        if let lastOwnerCode, lastOwnerCode.id == ownerID {
            return lastOwnerCode.code
        }

        if let cached = ownerCodes[ownerID] {
            lastOwnerCode = (ownerID, cached)
            return cached
        }

        let code = ffi.internOwner(ownerId: ownerID.uuidString)
        ownerCodes[ownerID] = code
        lastOwnerCode = (ownerID, code)
        return code
    }

    /// 解析或驻留操作描述符整数代码（超过 `1024` 条时清空本地字典重建）。
    private func operationCode(for operation: OperationDescriptor) -> UInt32 {
        if let lastOperationCode, lastOperationCode.operation == operation {
            return lastOperationCode.code
        }

        if let cached = operationCodes[operation] {
            lastOperationCode = (operation, cached)
            return cached
        }

        if operationCodes.count >= 1024 {
            operationCodes.removeAll(keepingCapacity: true)
            lastOperationCode = nil
        }

        let code = ffi.internOperation(operation: EngineFFI.toFFI(operation))
        operationCodes[operation] = code
        lastOperationCode = (operation, code)
        return code
    }

    /// 同步处理 Rust 冷路径转换返回的移除项、通道快照与下一项推进票据。
    package func handleOutcome(_ outcome: FfiWriteQueueOutcome) {
        finishEndedItems(outcome.ended)

        var changed = !outcome.ended.isEmpty

        if let laneState = outcome.laneState {
            applyLaneSnapshot(laneState)
            changed = true
        }

        if changed {
            onRevisionChanged?()
        }

        if let ticket = outcome.advance {
            let location = EngineFFI.fromFFI(ticket.location)
            let locCode = locationCode(for: location)

            if ticket.nextSlotId != 0 {
                let nextSlotID = ticket.nextSlotId
                let advanceToken = UInt32(ticket.advanceToken & 0x0FFF_FFFF)

                Task { @MainActor in
                    await self.driveAdvance(
                        locationCode: locCode,
                        nextSlotID: nextSlotID,
                        advanceToken: advanceToken
                    )
                }
            }
        }
    }

    /// 依次等待前后刷新完成后通过寄存器快路径循环核对轮次并启动下一项。
    private func driveAdvance(
        locationCode locCode: UInt32,
        nextSlotID initialNextSlotID: UInt32,
        advanceToken initialAdvanceToken: UInt32
    ) async {
        var nextSlotID = initialNextSlotID
        var advanceToken = initialAdvanceToken

        while true {
            if let pending = pendingRefreshByLane[locCode] {
                await pending.task.value

                if pendingRefreshByLane[locCode]?.item === pending.item {
                    pendingRefreshByLane.removeValue(forKey: locCode)
                }
            }

            if let nextItem = items[nextSlotID] {
                await nextItem.performWaitForRefresh()
            }

            guard let latestItem = items[nextSlotID] else {
                return
            }

            let ownerAlive = latestItem.checkOwnerAlive()
            let available = ownerAlive && latestItem.checkAvailable()

            let packed = ffi.resolveTurnSlot(
                locationId: locCode,
                slotId: nextSlotID,
                advanceToken: advanceToken,
                ownerAlive: ownerAlive,
                available: available
            )

            guard (packed & (1 << 60)) != 0 else {
                return
            }

            let isIdle = (packed & (1 << 61)) != 0
            let hasUserWrite = (packed & (1 << 62)) != 0
            let startedExecuting = (packed & (1 << 63)) != 0

            if startedExecuting {
                setLaneState(
                    locCode: locCode,
                    isIdle: false,
                    hasUserWrite: hasUserWrite,
                    executingItem: latestItem
                )
                onRevisionChanged?()

                startingSlotIDs.insert(latestItem.slotID)
                syncResumedSlotIDs.remove(latestItem.slotID)
                syncCancelledSlotIDs.remove(latestItem.slotID)
                let started = latestItem.performStart()
                startingSlotIDs.remove(latestItem.slotID)

                let wasSyncResumed = syncResumedSlotIDs.remove(latestItem.slotID) != nil
                let wasSyncCancelled = syncCancelledSlotIDs.remove(latestItem.slotID) != nil

                if !started, !wasSyncResumed, !wasSyncCancelled {
                    _ = holdTurnForPrompt(latestItem)
                }

                return
            }

            let reason: WriteQueueReason = ownerAlive ? .changed : .closed

            if let endedItem = items.removeValue(forKey: nextSlotID) {
                endedItem.performEnd(reason)
            }

            if !explicitItemIDs.isEmpty {
                explicitItemIDs.removeValue(forKey: nextSlotID)
            }

            setLaneState(
                locCode: locCode,
                isIdle: isIdle,
                hasUserWrite: hasUserWrite,
                executingItem: nil
            )

            onRevisionChanged?()

            let upcomingSlotID = UInt32(truncatingIfNeeded: packed)

            guard upcomingSlotID != 0 else {
                if isIdle {
                    clearPendingRefresh(for: locCode)
                }

                return
            }

            nextSlotID = upcomingSlotID
            advanceToken = UInt32((packed >> 32) & 0x0FFF_FFFF)
        }
    }

    /// 清理指定仓库泳道上尚未消费的前一项刷新等待记录。
    private func clearPendingRefresh(for locCode: UInt32) {
        if let pending = pendingRefreshByLane.removeValue(forKey: locCode) {
            pending.item.retainedOwner = nil
        }
    }

    /// 同步清理未执行即移出队列的条目并触发收尾回调。
    private func finishEndedItems(_ ended: [FfiEndedWriteItem]) {
        for entry in ended {
            let removedItem: WriteQueueItem? =
                if entry.slotId != 0 {
                    items.removeValue(forKey: entry.slotId)
                } else if let uuid = UUID(uuidString: entry.id) {
                    items.values
                        .first { $0.id == uuid }
                        .flatMap { items.removeValue(forKey: $0.slotID) }
                } else {
                    nil
                }

            if entry.slotId != 0, !explicitItemIDs.isEmpty {
                explicitItemIDs.removeValue(forKey: entry.slotId)
            }

            removedItem?.performEnd(EngineFFI.fromFFI(entry.reason))
        }
    }

    /// 将冷路径返回的通道快照同步到本地只读投影。
    private func applyLaneSnapshot(_ snapshot: FfiLaneStateSnapshot) {
        let location = EngineFFI.fromFFI(snapshot.location)
        let locCode = locationCode(for: location)

        if snapshot.isIdle {
            setLaneState(locCode: locCode, isIdle: true, hasUserWrite: false, executingItem: nil)
            return
        }

        let executingItem: WriteQueueItem? =
            if snapshot.executingSlotId != 0 {
                items[snapshot.executingSlotId] ?? (
                    activeLanes[locCode]?.executingItem?.slotID == snapshot.executingSlotId
                        ? activeLanes[locCode]?.executingItem
                        : nil
                )
            } else {
                nil
            }

        setLaneState(
            locCode: locCode,
            isIdle: false,
            hasUserWrite: snapshot.hasUserWrite,
            executingItem: executingItem
        )
    }

    // swiftformat:enable acronyms

    /// 仅在开启事件订阅时同步 Rust 写队列增量事件并广播给消费者。
    private func handleFFIEvent(_ event: WriteQueueEvent, executingID: String?, endedSlotID: UInt32?) {
        if case .laneChanged(let location, let isIdle, let hasUserWrite, _) = event {
            let locCode = locationCode(for: location)

            if isIdle {
                setLaneState(locCode: locCode, isIdle: true, hasUserWrite: false, executingItem: nil)
            } else {
                let executingItem: WriteQueueItem? =
                    if let executingID {
                        if let slotID = UInt32(executingID) {
                            items[slotID] ?? (
                                activeLanes[locCode]?.executingItem?.slotID == slotID
                                    ? activeLanes[locCode]?.executingItem
                                    : nil
                            )
                        } else if let uuid = UUID(uuidString: executingID) {
                            items.values.first { $0.id == uuid }
                        } else {
                            activeLanes[locCode]?.executingItem
                        }
                    } else {
                        nil
                    }

                setLaneState(
                    locCode: locCode,
                    isIdle: false,
                    hasUserWrite: hasUserWrite,
                    executingItem: executingItem
                )
            }

            onRevisionChanged?()
        }

        var resolvedEvent = event

        if
            case .itemEnded(_, let location, let operation, let reason) = event,
            let endedSlotID,
            let explicitUUID = explicitItemIDs.removeValue(forKey: endedSlotID)
        {
            resolvedEvent = .itemEnded(
                id: explicitUUID,
                location: location,
                operation: operation,
                reason: reason
            )
        }

        emit(resolvedEvent)
    }

    /// 向回调、内部观察者与全部流消费者广播事件。
    private func emit(_ event: WriteQueueEvent) {
        onChange?(event)

        for observer in observers.values {
            observer(event)
        }

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}

// MARK: - WriteQueue Conversions

extension EngineFFI {
    /// 将 ``FfiWriteQueueReason`` 转为 ``WriteQueueReason``。
    static func fromFFI(_ reason: FfiWriteQueueReason) -> WriteQueueReason {
        switch reason {
        case .user: .user
        case .failure(let operation): .failure(fromFFI(operation))
        case .closed: .closed
        case .disconnected: .disconnected
        case .changed: .changed
        }
    }
}

// MARK: - WriteQueueEventSinkBridge

/// 将 Rust ``FfiWriteQueueEventSink`` 回调安全转发至 `@MainActor`。
private final class WriteQueueEventSinkBridge: FfiWriteQueueEventSink, Sendable {
    /// 主线程事件处理器。
    private let handler: @MainActor @Sendable (WriteQueueEvent, String?, UInt32?) -> Void

    /// 创建桥接监听器。
    init(handler: @escaping @MainActor @Sendable (WriteQueueEvent, String?, UInt32?) -> Void) {
        self.handler = handler
    }

    /// 接收 Rust 写队列事件并安全派发至主线程。
    func onEvent(event: FfiWriteQueueEvent) {
        let mapped: WriteQueueEvent
        let executingID: String?
        let endedSlotID: UInt32?

        switch event {
        // swiftformat:disable:next acronyms
        case .laneChanged(let location, let isIdle, let hasUserWrite, let executingOperation, let executingId):
            mapped = .laneChanged(
                location: EngineFFI.fromFFI(location),
                isIdle: isIdle,
                hasUserWrite: hasUserWrite,
                executingOperation: executingOperation.map(EngineFFI.fromFFI)
            )
            // swiftformat:disable:next acronyms
            executingID = executingId
            endedSlotID = nil

        case .itemEnded(let id, let location, let operation, let reason):
            let slotID = UInt32(id)
            let resolvedUUID: UUID =
                if let parsed = UUID(uuidString: id) {
                    parsed
                } else if let slotID {
                    WriteQueueItem.synthesizedUUID(for: slotID)
                } else {
                    UUID()
                }

            mapped = .itemEnded(
                id: resolvedUUID,
                location: EngineFFI.fromFFI(location),
                operation: EngineFFI.fromFFI(operation),
                reason: EngineFFI.fromFFI(reason)
            )
            executingID = nil
            endedSlotID = slotID
        }

        if Thread.isMainThread {
            MainActor.assumeIsolated {
                handler(mapped, executingID, endedSlotID)
            }
        } else {
            Task { @MainActor [handler] in
                handler(mapped, executingID, endedSlotID)
            }
        }
    }
}
