import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - BookmarkWorktrees

/// 仓库管理列表里各仓库的工作树：读取去重、非交互读取、取消、过滤与展开状态持久化委托给无头 ``BookmarkWorktreesEngine``。
@MainActor
final class BookmarkWorktrees {
    /// 读取一个仓库的全部工作树。
    typealias Reader = @MainActor (RepositoryLocation, Bool) async throws -> [Worktree]

    /// 承载可替换的读取器与收尾回调，避免初始化顺序与引用环问题。
    @MainActor
    private final class CallbacksBox {
        /// 当前使用的工作树读取闭包。
        var reader: Reader

        /// 当前使用的工作树读取完成回调。
        var onLoad: ((RepositoryLocation) -> Void)? = nil

        /// 当前使用的读取收尾回调。
        var onFinish: ((RepositoryLocation) -> Void)? = nil

        /// 创建回调容器。
        init(reader: @escaping Reader) {
            self.reader = reader
        }
    }

    /// 偏好键：展开了工作树的仓库书签，值是书签身份的字符串。
    static let expandedKey = BookmarkWorktreesEngine.expandedKey

    /// 各仓库读到的工作树：这个仓库之外的，按名称排列；还没读完与读取失败的仓库不在其中。
    var lists: [RepositoryLocation: [Worktree]] {
        core.lists
    }

    /// 当前正在进行中的工作树读取数量。
    var inFlightCount: Int {
        core.inFlightCount
    }

    /// 读取一个仓库的全部工作树；测试换成假实现。
    var reader: Reader {
        get { callbacks.reader }
        set { callbacks.reader = newValue }
    }

    /// 一个仓库读完后调用，读取失败同样调用；参数是那个仓库。
    var onLoad: ((RepositoryLocation) -> Void)? {
        get { callbacks.onLoad }
        set { callbacks.onLoad = newValue }
    }

    /// 每次读取结束后调用，被取消的读取同样调用；服务器仓库据此交还为读取建立的连接。
    var onFinish: ((RepositoryLocation) -> Void)? {
        get { callbacks.onFinish }
        set { callbacks.onFinish = newValue }
    }

    /// 底层无头工作树协调引擎，承载读取去重、非交互读取、取消、过滤与展开状态持久化。
    private let core: BookmarkWorktreesEngine

    /// 动态读取器与收尾回调容器。
    private let callbacks: CallbacksBox

    /// 创建列表的工作树状态，不立即读取。
    ///
    /// - Parameters:
    ///   - persistence: 记展开状态的持久化端口，测试可注入内存实现或临时域。
    ///   - hosts: 主机操作引擎。
    init(persistence: any PersistencePort, hosts: HostEngine) {
        let box = CallbacksBox { location, allowsInteraction in
            try await Self.read(location, allowsInteraction: allowsInteraction, hosts: hosts)
        }
        callbacks = box

        core = BookmarkWorktreesEngine(
            persistence: persistence,
            reader: { location, allowsInteraction in
                try await Self.invokeReader(box, location: location, allowsInteraction: allowsInteraction)
            },
            onFinish: { location in
                Task { @MainActor in
                    box.onFinish?(location)
                }
            }
        )

        core.onLoad = { [weak box] location in
            box?.onLoad?(location)
        }
    }

    /// 离开仓库管理时停止进行中的读取。
    isolated deinit {
        core.reset()
    }

    /// 读取一个仓库的全部工作树：本机仓库直接读；服务器仓库按打开检查经它的主连接读。
    ///
    /// - Parameters:
    ///   - location: 仓库的位置。
    ///   - allowsInteraction: 是否允许交互式凭据提示。
    ///   - hosts: 主机操作引擎。
    static func read(_ location: RepositoryLocation, allowsInteraction: Bool, hosts: HostEngine) async throws -> [Worktree] {
        try await hosts.listWorktrees(at: location, allowsInteraction: allowsInteraction)
    }

    /// 在主线程动态取出当前 `reader` 并执行工作树读取。
    private static func invokeReader(
        _ box: CallbacksBox,
        location: RepositoryLocation,
        allowsInteraction: Bool
    ) async throws -> [Worktree] {
        try await box.reader(location, allowsInteraction)
    }

    /// 读取还没有结果的仓库：正在读的不重复读，读取失败的下次再读。
    ///
    /// - Parameter locations: 列表里看得到的仓库。
    func load(_ locations: [RepositoryLocation]) {
        core.load(locations)
    }

    /// 不再列出工作树：停止进行中的读取，丢掉读到的结果。
    func reset() {
        core.reset()
    }

    /// 从持久化存储重新加载工作树展开状态集合。
    func reload() {
        core.reload()
    }

    /// 书签上次是否展开着工作树。
    func isExpanded(_ id: Bookmark.ID) -> Bool {
        core.isExpanded(id)
    }

    /// 记下书签展开或收起了工作树；没有变化时不写存储。
    ///
    /// - Parameters:
    ///   - id: 仓库书签。
    ///   - expanded: 是否展开着。
    func setExpanded(_ id: Bookmark.ID, _ expanded: Bool) {
        core.setExpanded(id, expanded)
    }
}
