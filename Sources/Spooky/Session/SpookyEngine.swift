import Foundation
import SpookyKit

/// 同一应用实例的仓库服务。窗口共享写入顺序与撤销记录，独立引擎各自管理这些状态。
@MainActor
final class SpookyEngine {
    /// 本机命令、远端连接和缓存均由同一运行环境管理。
    let transport: TransportRuntime

    /// 在仓库打开之前执行主机操作。
    let hosts: HostEngine

    /// 本机执行参数跟随设置页的改动。
    let executionPreferences: LocalExecutionPreferences

    /// 需要用户回答的凭据或编辑器请求由应用协调。
    let callbacks: RemoteCallbackPresenter

    /// 此引擎内的仓库读取、写入与托管服务请求记在同一份活动列表。
    let activities: RepositoryActivities

    /// 全部窗口共用的仓库书签。
    let bookmarks: RepositoryBookmarks

    /// 托管账号及其 API 客户端共用的运行环境。
    let accounts: HostingAccounts

    /// 托管账号认证与校验服务。
    let accountEngine: HostingAccountEngine

    /// Git 回调使用同一份账号回答凭据。
    let credentials: AccountGitCredentials

    /// 窗口、设置与快速操作共用所选主题，首次使用时从主题目录加载。
    private(set) lazy var themes = ThemeStore(
        directory: URL.applicationSupportDirectory.appending(path: "Spooky/Themes", directoryHint: .isDirectory),
        defaults: bookmarks.defaults
    )

    /// 各仓库的写入队列。
    let writeQueue = RepositoryWriteQueue()

    /// 按仓库位置保留的撤销栈，关窗后重新打开仍可撤销。
    private var histories: [RepositoryLocation: RepositoryUndoHistory] = [:]

    /// 创建应用服务，测试可注入用来核对读写的活动列表。
    init(
        activities: RepositoryActivities = RepositoryActivities(),
        bookmarks: RepositoryBookmarks = RepositoryBookmarks(),
        accounts: HostingAccounts? = nil,
        transport: TransportRuntime = TransportRuntime()
    ) {
        let accounts = accounts ?? HostingAccounts(defaults: bookmarks.defaults)
        let credentials = AccountGitCredentials(accounts: accounts, defaults: bookmarks.defaults)
        let presenter = RemoteCallbackPresenter(credentials: credentials)

        self.transport = transport
        self.credentials = credentials
        self.bookmarks = bookmarks
        self.accounts = accounts
        self.activities = activities
        accountEngine = HostingAccountEngine(accounts: accounts, activities: activities)
        callbacks = presenter
        hosts = HostEngine(transport: transport) { await presenter.respond(to: $0) }

        executionPreferences = LocalExecutionPreferences(
            defaults: bookmarks.defaults,
            apply: { transport.localSettings = $0 }
        )
    }

    /// 取得仓库的撤销栈，第一次使用时创建。
    func undoHistory(for location: RepositoryLocation) -> RepositoryUndoHistory {
        if let history = histories[location] {
            return history
        }

        let history = RepositoryUndoHistory()
        histories[location] = history
        return history
    }
}
