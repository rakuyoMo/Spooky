import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - BookmarkEngineEvent

/// 无头书签存储的增量变化事件。
public enum BookmarkEngineEvent: Sendable, Equatable {
    /// 书签树、最近清空时间或失效标记已更新。
    case updated(count: Int, missingCount: Int)
}

// MARK: - BookmarkEngine

/// 跨窗口共享的无头仓库书签引擎：薄转发至 Rust ``FfiBookmarkEngine``，不依赖 `Observation` 或平台 UI 框架。
@MainActor
public final class BookmarkEngine {
    /// 书签树在持久化存储里的键。
    public static let key = "repositoryBookmarks"

    /// 最近一次清空最近打开列表的时间在持久化存储里的键。
    public static let recentsClearedKey = "recentlyOpenedClearedDate"

    /// 底层 Rust 书签引擎句柄。
    package let ffi: FfiBookmarkEngine

    /// 存储只有名称、位置、顺序与打开时间，不含仓库内容或凭据。
    public let persistence: any PersistencePort

    /// 最外层的书签，按手动顺序排列。
    public var items: [Bookmark] {
        ensureSnapshot()
        return cachedItems
    }

    /// 按树的先序排列的全部仓库书签。
    public var repositories: [Bookmark] {
        ensureIndices()
        return cachedRepositories
    }

    /// 上次清空最近打开列表之后打开过的仓库书签，最近打开的在前。
    public var recentlyOpened: [Bookmark] {
        ensureIndices()
        return cachedRecentlyOpened
    }

    /// 最近一次清空最近打开列表的时间。
    public var recentsCleared: Date? {
        ensureSnapshot()
        return cachedRecentsCleared
    }

    /// 最近一次检查或打开失败的仓库位置。
    public var missing: Set<RepositoryLocation> {
        ensureSnapshot()
        return cachedMissing
    }

    /// 最近一次选中或打开时认出目录已不存在的服务器仓库，是 `missing` 的子集。
    public var directoryGone: Set<RepositoryLocation> {
        ensureSnapshot()
        return cachedDirectoryGone
    }

    /// 状态变更回调，供 `@Observable` UI 桥接层同步。
    public var onChange: (@MainActor (BookmarkEngineEvent) -> Void)? = nil

    /// 是否已连接到 `CoreEngine` 事件总线（已连接时由事件总线驱动通知，避免重复回调）。
    private let hasEventBus: Bool

    /// 标记当前 FFI 调用过程中是否已收到总线推送的 `BookmarksUpdated`。
    private var receivedBusEvent = false

    /// 标记本地缓存的 4 个基础快照字段是否需要从 Rust FFI 重新拉取。
    private var snapshotDirty = true

    /// 本地已同步的 Rust 状态修订号，用于在修订号未变时跳过冗余 FFI 快照拷贝，同时捕获结算观察者已提前更新的修订。
    private var syncedRevision: UInt64 = 0

    /// 标记内存 O(1) 读索引与派生列表是否需要按最新快照重建。
    private var indicesDirty = true

    /// 缓存的最外层书签树。
    private var cachedItems: [Bookmark] = []

    /// 缓存的按树先序排列的全部仓库书签。
    private var cachedRepositories: [Bookmark] = []

    /// 缓存的最近打开仓库书签列表。
    private var cachedRecentlyOpened: [Bookmark] = []

    /// 缓存的最近一次清空最近打开列表的时间。
    private var cachedRecentsCleared: Date? = nil

    /// 缓存的最近一次检查或打开失败的仓库位置集合。
    private var cachedMissing: Set<RepositoryLocation> = []

    /// 缓存的服务器目录已不存在的仓库位置集合。
    private var cachedDirectoryGone: Set<RepositoryLocation> = []

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<BookmarkEngineEvent>.Continuation] = [:]

    /// 按书签标识索引的 O(1) 查找表。
    private var bookmarksByID: [Bookmark.ID: Bookmark] = [:]

    /// 按书签标识索引的父文件夹查找表（键存在且值为 `nil` 表示位于根层级）。
    private var parentByID: [Bookmark.ID: Bookmark.ID?] = [:]

    /// 按仓库位置索引的 O(1) 查找表。
    private var bookmarksByLocation: [RepositoryLocation: Bookmark] = [:]

    /// 当前是否存在外部观察者（回调或异步事件流）。
    private var hasObservers: Bool {
        onChange != nil || !streamContinuations.isEmpty
    }

    /// 独立构造仓库书签引擎，自动执行旧版最近记录迁移。
    ///
    /// - Parameter persistence: 持久化端口。
    public init(persistence: any PersistencePort) {
        self.persistence = persistence
        hasEventBus = false
        ffi = FfiBookmarkEngine(persistence: PersistencePortBridge(persistence: persistence))
    }

    /// 包装核心引擎持有的 ``FfiBookmarkEngine`` 句柄。
    ///
    /// - Parameters:
    ///   - ffi: 底层 Rust 书签引擎句柄。
    ///   - persistence: 持久化端口。
    package init(ffi: FfiBookmarkEngine, persistence: any PersistencePort) {
        self.ffi = ffi
        self.persistence = persistence
        hasEventBus = true
    }

    /// 订阅书签变更事件流。
    public func events() -> AsyncStream<BookmarkEngineEvent> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<BookmarkEngineEvent>.makeStream()
        streamContinuations[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.streamContinuations.removeValue(forKey: id)
            }
        }
        return stream
    }

    /// 找到指定的书签。
    public func bookmark(_ id: Bookmark.ID) -> Bookmark? {
        ensureIndices()
        return bookmarksByID[id]
    }

    /// 指向某个仓库位置的书签。
    public func bookmark(for location: RepositoryLocation) -> Bookmark? {
        ensureIndices()
        return bookmarksByLocation[location]
    }

    /// 书签所在的文件夹；在最外层或找不到时为 nil。
    public func parent(of id: Bookmark.ID) -> Bookmark.ID? {
        ensureIndices()
        return parentByID[id] ?? nil
    }

    /// 仓库是否已失效。
    public func isMissing(_ location: RepositoryLocation) -> Bool {
        ensureSnapshot()
        return cachedMissing.contains(location)
    }

    /// 服务器上是否已没有这个仓库的目录。
    public func isDirectoryGone(_ location: RepositoryLocation) -> Bool {
        ensureSnapshot()
        return cachedDirectoryGone.contains(location)
    }

    /// 判定打开仓库时是否应自动加入书签。
    public func shouldAddOnOpen(
        opening: RepositoryLocation,
        verified: RepositoryLocation,
        showsWorktrees: Bool,
        worktrees: [Worktree]?
    ) -> Bool {
        ffi.shouldAddOnOpen(
            opening: EngineFFI.toFFI(opening),
            verified: EngineFFI.toFFI(verified),
            showsWorktrees: showsWorktrees,
            worktrees: worktrees?.map(EngineFFI.toFFI)
        )
    }

    /// 清空最近打开列表：记下清空时间并写入存储，书签与打开时间保留，返回本次持久化处置结果。
    @discardableResult
    public func clearRecentlyOpened(at date: Date = Date()) -> PersistenceDisposition {
        performMutation(alwaysNotifyWhenStandalone: true) {
            EngineFFI.fromFFI(ffi.clearRecentlyOpened(atUnixSecs: date.timeIntervalSince1970))
        }
    }

    /// 标记打开或检查失败的仓库，书签仍保留供重试。
    public func markMissing(_ location: RepositoryLocation, directoryGone isGone: Bool = false) {
        performMutation(alwaysNotifyWhenStandalone: false) {
            ffi.markMissing(location: EngineFFI.toFFI(location), directoryGone: isGone)
        }
    }

    /// 仓库重新可用时去掉失效标记。
    public func markAvailable(_ location: RepositoryLocation) {
        performMutation(alwaysNotifyWhenStandalone: true) {
            ffi.markAvailable(location: EngineFFI.toFFI(location))
        }
    }
}

// MARK: - Editing

extension BookmarkEngine {
    /// 加入一个仓库书签；同一位置已有书签时不重复加入，返回目标标识与持久化处置结果。
    @discardableResult
    public func add(
        _ location: RepositoryLocation,
        into folder: Bookmark.ID? = nil,
        at index: Int? = nil
    ) throws -> BookmarkWriteOutcome {
        try performMutation(alwaysNotifyWhenStandalone: false) {
            try mapBookmarkError {
                EngineFFI.fromFFI(
                    try ffi.add(
                        location: EngineFFI.toFFI(location),
                        intoFolder: folder?.uuidString,
                        atIndex: index.map(UInt64.init)
                    )
                )
            }
        }
    }

    /// 新建文件夹并返回标识与持久化处置结果。
    @discardableResult
    public func addFolder(
        named name: String,
        into folder: Bookmark.ID? = nil,
        at index: Int? = nil
    ) throws -> BookmarkWriteOutcome {
        try performMutation(alwaysNotifyWhenStandalone: false) {
            try mapBookmarkError {
                EngineFFI.fromFFI(
                    try ffi.addFolder(
                        name: name,
                        intoFolder: folder?.uuidString,
                        atIndex: index.map(UInt64.init)
                    )
                )
            }
        }
    }

    /// 记下仓库在窗口中打开的时间并去掉失效标记；尚无书签的仓库追加到最外层末尾。
    @discardableResult
    public func recordOpened(_ location: RepositoryLocation, at date: Date = Date()) throws -> PersistenceDisposition {
        try performMutation(alwaysNotifyWhenStandalone: true) {
            try mapBookmarkError {
                EngineFFI.fromFFI(
                    try ffi.recordOpened(location: EngineFFI.toFFI(location), atUnixSecs: date.timeIntervalSince1970)
                )
            }
        }
    }

    /// 书签位置经确认重定向到新位置时更新书签；目标已有书签时不改动。
    @discardableResult
    public func relocate(_ location: RepositoryLocation, to canonical: RepositoryLocation) throws -> PersistenceDisposition {
        try performMutation(alwaysNotifyWhenStandalone: false) {
            try mapBookmarkError {
                EngineFFI.fromFFI(
                    try ffi.relocate(location: EngineFFI.toFFI(location), toCanonical: EngineFFI.toFFI(canonical))
                )
            }
        }
    }

    /// 改名；去掉首尾空白后为空的名字不接受。
    @discardableResult
    public func rename(_ id: Bookmark.ID, to name: String) throws -> PersistenceDisposition {
        try performMutation(alwaysNotifyWhenStandalone: false) {
            try mapBookmarkError {
                EngineFFI.fromFFI(try ffi.rename(id: id.uuidString, toName: name))
            }
        }
    }

    /// 基于显式冻结的原名称基准改名；磁盘已被并发改名或删除时抛出 ``BookmarkMutationError/conflict``。
    @discardableResult
    public func rename(
        _ id: Bookmark.ID,
        from expectedName: String,
        to name: String
    ) throws -> PersistenceDisposition {
        try performMutation(alwaysNotifyWhenStandalone: false) {
            try mapBookmarkError {
                EngineFFI.fromFFI(
                    try ffi.renameFrom(
                        id: id.uuidString,
                        expectedName: expectedName,
                        toName: name
                    )
                )
            }
        }
    }

    /// 能否把这些书签移进目标文件夹：目标须为现有文件夹，且文件夹不能移进自身或子文件夹。
    public func canMove(_ ids: [Bookmark.ID], into folder: Bookmark.ID?) -> Bool {
        ffi.canMove(ids: ids.map(\.uuidString), intoFolder: folder?.uuidString)
    }

    /// 移动书签并保持原有先后顺序。
    @discardableResult
    public func move(_ ids: [Bookmark.ID], into folder: Bookmark.ID?, at index: Int?) throws -> PersistenceDisposition {
        try performMutation(alwaysNotifyWhenStandalone: false) {
            try mapBookmarkError {
                EngineFFI.fromFFI(
                    try ffi.moveBookmarks(
                        ids: ids.map(\.uuidString),
                        intoFolder: folder?.uuidString,
                        atIndex: index.map(UInt64.init)
                    )
                )
            }
        }
    }

    /// 删除书签；文件夹连同子项一并删除。
    @discardableResult
    public func delete(_ ids: [Bookmark.ID]) throws -> PersistenceDisposition {
        try performMutation(alwaysNotifyWhenStandalone: false) {
            try mapBookmarkError {
                EngineFFI.fromFFI(try ffi.delete(ids: ids.map(\.uuidString)))
            }
        }
    }

    /// 按确认删除时捕获的书签子树与父文件夹快照原子删除目标书签。
    ///
    /// - Parameters:
    ///   - targets: 确认删除时刻捕获的书签子树与父文件夹快照列表。
    ///   - requirePersisted: 为 `true` 时若目录锁或落盘失败，不改内存也不入队，直接抛出 ``BookmarkMutationError/writeFailed``。
    /// - Returns: 本次删除的持久化处置结果。
    @discardableResult
    public func deleteTargets(
        _ targets: [BookmarkDeleteTarget],
        requirePersisted: Bool = false
    ) throws -> PersistenceDisposition {
        try performMutation(alwaysNotifyWhenStandalone: false) {
            try mapBookmarkError {
                EngineFFI.fromFFI(
                    try ffi.deleteTargets(
                        targets: targets.map(EngineFFI.toFFI),
                        requirePersisted: requirePersisted
                    )
                )
            }
        }
    }

    /// 文件夹的子项按显示名排序，不进入下一层；nil 表示最外层。
    @discardableResult
    public func sortChildren(of folder: Bookmark.ID?) throws -> PersistenceDisposition {
        try performMutation(alwaysNotifyWhenStandalone: false) {
            try mapBookmarkError {
                EngineFFI.fromFFI(try ffi.sortChildren(ofFolder: folder?.uuidString))
            }
        }
    }

    /// 从持久化端口重新加载书签树与最近清空时间；底层修订号未变化且本地快照有效时跳过跨 FFI 快照拷贝。
    public func reload() {
        receivedBusEvent = false
        let changed = ffi.reload()
        let latestRevision = ffi.revision()

        if hasEventBus, receivedBusEvent {
            return
        }

        if !changed, !snapshotDirty, latestRevision == syncedRevision {
            return
        }

        if !hasObservers {
            markDirty()
            return
        }

        syncSnapshotFromFFI()
        notify()
    }

    /// 显式关闭并结束所有事件流。
    public func close() {
        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 接收核心引擎事件总线推送的书签更新并同步状态。
    package func handleBusUpdate() {
        receivedBusEvent = true

        guard hasObservers else {
            markDirty()
            return
        }

        syncSnapshotFromFFI()
        notify()
    }

    /// 无事件总线时从底层 FFI 重新同步快照，并在状态变化时广播通知。
    package func refreshIfNoEventBus() {
        guard !hasEventBus else {
            return
        }

        guard hasObservers else {
            markDirty()
            return
        }

        refreshAndNotify(alwaysNotify: false)
    }
}

// MARK: - Private

extension BookmarkEngine {
    /// 将底层 ``FfiBookmarkMutationError`` 转换为领域层 ``BookmarkMutationError``。
    private func mapBookmarkError<T>(_ work: () throws -> T) throws -> T {
        do {
            return try work()
        } catch let error as FfiBookmarkMutationError {
            throw EngineFFI.fromFFI(error)
        }
    }

    /// 执行会改写底层状态的 FFI 调用；失败时若底层同步了最新磁盘态（如并发冲突），仅在快照确有变化时刷新通知，成功时按观察者状态同步快照。
    private func performMutation<T>(alwaysNotifyWhenStandalone: Bool, _ work: () throws -> T) rethrows -> T {
        guard hasObservers else {
            receivedBusEvent = false

            do {
                let result = try work()

                if hasEventBus, receivedBusEvent {
                    return result
                }

                markDirty()
                return result
            } catch {
                if !hasEventBus || !receivedBusEvent {
                    markDirty()
                }

                throw error
            }
        }

        // 仅在需要比对变化时提前物化基线快照，避免无谓的 FFI 跨边界拷贝
        if !alwaysNotifyWhenStandalone {
            ensureSnapshot()
        }

        let previousItems = cachedItems
        let previousRecentsCleared = cachedRecentsCleared
        let previousMissing = cachedMissing
        let previousGone = cachedDirectoryGone

        receivedBusEvent = false

        let result: T

        do {
            result = try work()
        } catch {
            if !hasEventBus || !receivedBusEvent {
                refreshAndNotify(
                    alwaysNotify: false,
                    wasSnapshotDirty: false,
                    previousItems: previousItems,
                    previousRecentsCleared: previousRecentsCleared,
                    previousMissing: previousMissing,
                    previousGone: previousGone
                )
            }

            throw error
        }

        if hasEventBus, receivedBusEvent {
            return result
        }

        refreshAndNotify(
            alwaysNotify: alwaysNotifyWhenStandalone,
            wasSnapshotDirty: false,
            previousItems: previousItems,
            previousRecentsCleared: previousRecentsCleared,
            previousMissing: previousMissing,
            previousGone: previousGone
        )
        return result
    }

    /// 同步最新快照，并在状态发生变更或要求强制通知时广播事件。
    private func refreshAndNotify(alwaysNotify: Bool) {
        refreshAndNotify(
            alwaysNotify: alwaysNotify,
            wasSnapshotDirty: snapshotDirty,
            previousItems: cachedItems,
            previousRecentsCleared: cachedRecentsCleared,
            previousMissing: cachedMissing,
            previousGone: cachedDirectoryGone
        )
    }

    /// 对比调用前后状态并按需广播事件；仅更新基础快照字段，O(1) 读索引延后到实际查询时重建。
    private func refreshAndNotify(
        alwaysNotify: Bool,
        wasSnapshotDirty: Bool,
        previousItems: [Bookmark],
        previousRecentsCleared: Date?,
        previousMissing: Set<RepositoryLocation>,
        previousGone: Set<RepositoryLocation>
    ) {
        syncSnapshotFromFFI()

        let changed = cachedItems != previousItems
            || cachedRecentsCleared != previousRecentsCleared
            || cachedMissing != previousMissing
            || cachedDirectoryGone != previousGone

        if alwaysNotify || wasSnapshotDirty || changed {
            notify()
        }
    }

    /// 标记快照与读索引均已失效，延后到下一次读取再物化。
    private func markDirty() {
        snapshotDirty = true
        indicesDirty = true
    }

    /// 按需从 Rust 引擎拉取一次基础快照。
    private func ensureSnapshot() {
        guard snapshotDirty else {
            return
        }

        syncSnapshotFromFFI()
    }

    /// 按需先确保快照有效，再一次性重建 O(1) 读索引与派生列表。
    private func ensureIndices() {
        ensureSnapshot()

        guard indicesDirty else {
            return
        }

        rebuildIndices()
    }

    /// 从 Rust 引擎单次拉取快照并标记派生索引待按需重建。
    private func syncSnapshotFromFFI() {
        syncedRevision = ffi.revision()
        let snapshot = ffi.snapshot()
        cachedItems = snapshot.items.map(EngineFFI.fromFFI)
        cachedRecentsCleared = snapshot.recentsCleared.map(Date.init(timeIntervalSince1970:))
        cachedMissing = Set(snapshot.missing.map(EngineFFI.fromFFI))
        cachedDirectoryGone = Set(snapshot.directoryGone.map(EngineFFI.fromFFI))
        snapshotDirty = false
        indicesDirty = true
    }

    /// 按树先序重建仓库列表、按 ID 索引、父节点索引、按位置索引与最近打开列表。
    private func rebuildIndices() {
        var collectedRepositories: [Bookmark] = []
        var byID: [Bookmark.ID: Bookmark] = [:]
        var parentMap: [Bookmark.ID: Bookmark.ID?] = [:]
        var byLocation: [RepositoryLocation: Bookmark] = [:]

        func visit(_ nodes: [Bookmark], parentID: Bookmark.ID?) {
            for node in nodes {
                if byID[node.id] == nil {
                    byID[node.id] = node
                    parentMap[node.id] = parentID
                }

                if node.isFolder {
                    visit(node.children, parentID: node.id)
                } else {
                    collectedRepositories.append(node)

                    if let location = node.location, byLocation[location] == nil {
                        byLocation[location] = node
                    }
                }
            }
        }

        visit(cachedItems, parentID: nil)

        cachedRepositories = collectedRepositories
        bookmarksByID = byID
        parentByID = parentMap
        bookmarksByLocation = byLocation
        cachedRecentlyOpened = buildRecentlyOpened(
            repositories: collectedRepositories,
            recentsCleared: cachedRecentsCleared
        )
        indicesDirty = false
    }

    /// 按最近清空时间过滤并按最后打开时间降序排列仓库书签。
    private func buildRecentlyOpened(
        repositories: [Bookmark],
        recentsCleared: Date?
    ) -> [Bookmark] {
        repositories
            .filter { bookmark in
                guard let opened = bookmark.lastOpened else {
                    return false
                }

                guard let cleared = recentsCleared else {
                    return true
                }

                return opened > cleared
            }
            .sorted { ($0.lastOpened ?? .distantPast) > ($1.lastOpened ?? .distantPast) }
    }

    /// 广播书签变化事件。
    private func notify() {
        let event = BookmarkEngineEvent.updated(count: cachedItems.count, missingCount: cachedMissing.count)
        onChange?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}
