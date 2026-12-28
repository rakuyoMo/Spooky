import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - SpookyEngine

/// 同一应用实例的仓库服务：在无头 `CoreEngine` 之上挂载 macOS 传输与桌面适配层，窗口共享写入顺序与撤销记录。
@MainActor
final class SpookyEngine {
    /// 跨窗口共享的持久化待保存状态。
    let pendingPersistence = PendingPersistenceState()

    /// 持久化待写队列冲刷后通知应用控制器同步各窗口侧边栏与独立书签视图的回调。
    var onDidSyncAfterPersistenceFlush: (@MainActor () -> Void)? = nil

    /// 底层无头核心引擎根容器，统一管理平台端口、核心运行配置与仓库句柄生命周期。
    let core: CoreEngine

    /// 跨平台键值存储与数据目录端口。
    var persistence: any PersistencePort { core.persistence }

    /// 凭据密钥库端口。
    var secrets: any SecretStorePort { core.secrets }

    /// 核心运行配置快照与变更订阅存储。
    var settings: EngineSettingsStore { core.settings }

    /// 跨平台配置的 `@Observable` 桥接存储，供 SwiftUI 视图与 AppKit 控制器订阅。
    let appSettings: AppSettingsStore

    /// 本机工作区递归文件监听端口。
    var fileWatcher: any FileWatcherPort { core.fileWatcher }

    /// 系统网络路径可用性探测端口。
    var networkMonitor: any NetworkMonitorPort { core.networkMonitor }

    /// 系统网络卷挂载观察端口。
    var volumeObserver: any VolumeObserverPort { core.volumeObserver }

    /// 宿主桌面交互端口。
    var hostInteraction: any HostInteractionPort { core.hostInteraction }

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

    /// 跨窗口共用的提交人身份档案存储。
    let userProfiles: UserProfilesStore

    /// 窗口、设置与快速操作共用主题存储，首次使用时登记本机 Xcode 预设。
    let themes: ThemeStore

    /// 工具栏自定义按钮存储。
    let toolbarButtons: CustomToolbarButtonStore

    /// 托管账号及其 API 客户端共用的运行环境。
    let accounts: HostingAccounts

    /// 托管账号认证与校验服务。
    let accountEngine: HostingAccountEngine

    /// Git 回调使用同一份账号回答凭据。
    let credentials: AccountGitCredentials

    /// 各仓库的写入队列。
    let writeQueue: RepositoryWriteQueue

    /// 按仓库位置保留的撤销栈，关窗后重新打开仍可撤销。
    private var histories: [RepositoryLocation: RepositoryUndoHistory] = [:]

    /// 创建应用服务，测试可注入用来核对读写的持久化端口、密钥库、平台端口与活动列表。
    init(
        persistence: (any PersistencePort)? = nil,
        secrets: any SecretStorePort = SecurityKeychain.shared,
        activities: RepositoryActivities? = nil,
        bookmarks: RepositoryBookmarks? = nil,
        accounts: HostingAccounts? = nil,
        transport: TransportRuntime = TransportRuntime(localTrash: MacLocalTrashPort()),
        fileWatcher: any FileWatcherPort = RustFileWatcher(),
        networkMonitor: any NetworkMonitorPort = SystemNetworkPath.shared,
        volumeObserver: any VolumeObserverPort = WorkspaceVolumeObserver(),
        hostInteraction: any HostInteractionPort = MacHostInteraction()
    ) {
        let resolvedPersistence = persistence ?? bookmarks?.persistence ?? Self.makeIsolatedPersistence()
        let hostingRuntime = accounts?.runtime ?? HostingRuntime()
        let extraPresets = XcodeTextThemes.installed
        let themesDir = resolvedPersistence.applicationSupportDirectory.appending(
            path: "Themes",
            directoryHint: .isDirectory
        )

        let coreEngine = CoreEngine(
            persistence: resolvedPersistence,
            secrets: secrets,
            fileWatcher: fileWatcher,
            networkMonitor: networkMonitor,
            volumeObserver: volumeObserver,
            hostInteraction: hostInteraction,
            additionalThemePresets: extraPresets,
            themesDirectory: themesDir,
            copyNameFormatter: { AppLocalization.text("themes.copyName", $0) },
            hostingRuntime: hostingRuntime.ffi,
            githubClientID: try? HostingAccounts.githubClientID()
        )

        core = coreEngine
        appSettings = AppSettingsStore(settings: coreEngine.settings)
        self.transport = transport
        writeQueue = RepositoryWriteQueue(core: coreEngine.writeQueue)

        let resolvedBookmarks = bookmarks ?? RepositoryBookmarks(core: coreEngine.bookmarks)
        let resolvedActivities = activities ?? RepositoryActivities(core: coreEngine.activities)
        let resolvedAccounts = accounts ?? HostingAccounts(
            core: coreEngine.hostingAccounts,
            runtime: hostingRuntime
        )
        let resolvedCredentials: AccountGitCredentials

        if accounts != nil {
            resolvedCredentials = AccountGitCredentials(
                accounts: resolvedAccounts,
                persistence: resolvedPersistence
            )
            let previousAccountsChanged = resolvedAccounts.onChanged
            resolvedAccounts.onChanged = { [weak resolvedCredentials] in
                previousAccountsChanged?()
                resolvedCredentials?.reloadScopes()
            }
        } else {
            resolvedCredentials = AccountGitCredentials(core: coreEngine.credentials)
        }

        let presenter = RemoteCallbackPresenter(credentials: resolvedCredentials)

        self.bookmarks = resolvedBookmarks
        userProfiles = UserProfilesStore(core: coreEngine.userProfiles)
        themes = ThemeStore(core: coreEngine.themes, additionalPresets: extraPresets)
        toolbarButtons = CustomToolbarButtonStore(core: coreEngine.toolbarButtons)
        self.activities = resolvedActivities
        self.accounts = resolvedAccounts
        credentials = resolvedCredentials
        accountEngine = HostingAccountEngine(accounts: resolvedAccounts, activities: resolvedActivities)
        callbacks = presenter
        hosts = HostEngine(transport: transport) { await presenter.respond(to: $0) }

        executionPreferences = LocalExecutionPreferences(
            persistence: resolvedPersistence,
            apply: { transport.localSettings = $0 }
        )

        bindPendingPersistenceObservers(for: resolvedPersistence)
    }

    /// 构造带独立临时目录路径的内存持久化端口，避免单测直接调用 `SpookyEngine()` 时触碰宿主机数据或偏好域。
    private static func makeIsolatedPersistence() -> InMemoryPersistence {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-memory-\(UUID().uuidString)", directoryHint: .isDirectory)

        return InMemoryPersistence(
            applicationSupportDirectory: root.appending(path: "support", directoryHint: .isDirectory),
            cachesDirectory: root.appending(path: "caches", directoryHint: .isDirectory)
        )
    }

    /// 在偏好重置或清空后，统一从底层存储重新加载跨平台引擎与状态存储。
    ///
    /// 当 `keepingData` 为 `true` 时，仅重载未被未上报冲突阻塞的用户数据分桶，
    /// 避免 Reset User Defaults 或取消重置静默清除无关用户数据的挂起冲突。
    func reloadAfterPreferencesReset(keepingData: Bool = true) {
        appSettings.reload()
        themes.reload()
        executionPreferences.reload()

        let fileStore = persistence as? FilePersistenceStore
        let shouldReloadUserKey: (String) -> Bool = { key in
            !keepingData || !(fileStore?.hasPendingConflict(forKey: key) ?? false)
        }

        if shouldReloadUserKey(RepositoryBookmarks.key) {
            bookmarks.reload()
        }

        core.worktrees.reload()

        if bookmarks.items.isEmpty {
            core.worktrees.reset()
        }

        // 文件持久化层的清理已在存储锁内按时间线基准安全处理归档目录，仅需对齐磁盘现状，绝不绕过锁误清并发新增归档。
        if keepingData || persistence is FilePersistenceStore {
            core.activities.reloadPersisted()
        } else {
            core.activities.clearPersisted()
        }

        if shouldReloadUserKey(UserProfiles.key) {
            userProfiles.reload()
        }

        if shouldReloadUserKey(CustomToolbarButtonStore.key) {
            toolbarButtons.reload()
        }

        accounts.reload()

        if keepingData {
            credentials.reloadScopes()
        } else if shouldReloadUserKey(PullRequestAssociations.key) {
            credentials.reload()
        }

        refreshPendingPersistenceState()
    }

    /// 取得仓库的撤销栈，第一次使用时创建。
    func undoHistory(for location: RepositoryLocation) -> RepositoryUndoHistory {
        if let history = histories[location] {
            return history
        }

        let history = RepositoryUndoHistory(core: core.undoHistory(for: location))
        histories[location] = history
        return history
    }

    /// 绑定全部业务存储、核心事件总线与跨平台文件存储的写入观察者，实时同步待保存状态。
    private func bindPendingPersistenceObservers(for resolvedPersistence: any PersistencePort) {
        let notifyPending: @MainActor (PersistenceDisposition) -> Void = { [weak self] _ in
            self?.refreshPendingPersistenceState()
        }

        bookmarks.onPersistenceDisposition = notifyPending
        userProfiles.onPersistenceDisposition = notifyPending
        toolbarButtons.onPersistenceDisposition = notifyPending

        core.onDidDispatchEvent = { [weak self] event in
            // 活动记录与工作树异步读取结果不写入 `FilePersistence`，跳过冗余待保存状态轮询。
            switch event {
            case .activitiesChanged, .worktreesUpdated:
                return

            default:
                self?.refreshPendingPersistenceState()
            }
        }

        if let fileStore = resolvedPersistence as? FilePersistenceStore {
            fileStore.onDidWrite = { [weak self] in
                if Thread.isMainThread {
                    MainActor.assumeIsolated {
                        self?.refreshPendingPersistenceState()
                    }
                } else {
                    Task { @MainActor [weak self] in
                        self?.refreshPendingPersistenceState()
                    }
                }
            }
        }

        refreshPendingPersistenceState()
    }
}
