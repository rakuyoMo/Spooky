import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - BookmarkWorktreesEngine

/// 仓库管理列表工作树协调的无头引擎：薄转发至 Rust ``FfiBookmarkWorktreesEngine``。
@MainActor
public final class BookmarkWorktreesEngine {
    /// 转发独立构造实例事件总线的弱引用中继，避免闭包捕获环。
    @MainActor
    private final class EventRelay {
        /// 当前关联的工作树协调引擎。
        weak var owner: BookmarkWorktreesEngine? = nil
    }

    /// 展开了工作树的书签持久化键。
    public static let expandedKey = "repositoryListExpandedWorktrees"

    /// 底层 Rust 工作树协调引擎句柄。
    package let ffi: FfiBookmarkWorktreesEngine

    /// 各仓库读到的其它非裸工作树列表。
    public var lists: [RepositoryLocation: [Worktree]] {
        var result: [RepositoryLocation: [Worktree]] = [:]

        for entry in ffi.lists() {
            result[EngineFFI.fromFFI(entry.location)] = entry.worktrees.map(EngineFFI.fromFFI)
        }

        return result
    }

    /// 当前正在进行中的工作树读取数量。
    public var inFlightCount: Int {
        Int(ffi.inFlightCount())
    }

    /// 单个仓库工作树读取结束时的通知回调。
    public var onLoad: (@MainActor (RepositoryLocation) -> Void)? = nil

    /// 书签展开状态切换时的通知回调。
    public var onExpansionChange: (@MainActor () -> Void)? = nil

    /// 独立构造工作树协调引擎。
    ///
    /// - Parameters:
    ///   - persistence: 持久化端口。
    ///   - reader: 异步读取仓库工作树的闭包。
    ///   - onFinish: 单次工作树读取收尾回调。
    public init(
        persistence: any PersistencePort,
        reader: @escaping @Sendable (RepositoryLocation, Bool) async throws -> [Worktree],
        onFinish: (@Sendable (RepositoryLocation) -> Void)? = nil
    ) {
        let relay = EventRelay()

        ffi = FfiBookmarkWorktreesEngine(
            persistence: PersistencePortBridge(persistence: persistence),
            reader: WorktreeReaderBridge(reader: reader),
            onFinish: onFinish.map(WorktreeFinishListenerBridge.init),
            eventSink: EngineEventSinkBridge { event in
                switch event {
                case .worktreesUpdated(let location):
                    relay.owner?.handleWorktreesUpdated(location)

                case .worktreeExpansionChanged:
                    relay.owner?.handleExpansionChanged()

                default:
                    break
                }
            }
        )

        relay.owner = self
    }

    /// 包装核心引擎持有的 ``FfiBookmarkWorktreesEngine`` 句柄。
    ///
    /// - Parameter ffi: 底层 Rust 工作树协调引擎句柄。
    package init(ffi: FfiBookmarkWorktreesEngine) {
        self.ffi = ffi
    }

    /// 过滤当前仓库之外的非裸工作树，并按目录名自然排序升序排列。
    public func others(of items: [Worktree]) -> [Worktree] {
        ffi.othersOf(items: items.map(EngineFFI.toFFI)).map(EngineFFI.fromFFI)
    }

    /// 返回指定仓库已读取到的其它工作树列表。
    public func list(for location: RepositoryLocation) -> [Worktree]? {
        ffi.listFor(location: EngineFFI.toFFI(location))?.map(EngineFFI.fromFFI)
    }

    /// 书签上次是否展开着工作树。
    public func isExpanded(_ id: Bookmark.ID) -> Bool {
        ffi.isExpanded(id: id.uuidString)
    }

    /// 记下书签展开或收起了工作树。
    public func setExpanded(_ id: Bookmark.ID, _ expanded: Bool) {
        ffi.setExpanded(id: id.uuidString, expanded: expanded)
    }

    /// 从持久化端口重新加载工作树展开状态集合。
    public func reload() {
        ffi.reload()
    }

    /// 触发指定仓库列表的异步非交互工作树读取。
    public func load(_ locations: [RepositoryLocation]) {
        ffi.load(locations: locations.map(EngineFFI.toFFI))
    }

    /// 停止全部进行中读取并清空已读结果。
    public func reset() {
        ffi.reset()
    }

    /// 接收事件总线推送的工作树读取结束事件。
    package func handleWorktreesUpdated(_ location: RepositoryLocation) {
        onLoad?(location)
    }

    /// 接收事件总线推送的展开状态变更事件。
    package func handleExpansionChanged() {
        onExpansionChange?()
    }
}
