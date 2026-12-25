import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - UserDefaults Adapters

extension RepositoryBookmarks {
    /// 经 `UserDefaults` 初始化书签存储。
    convenience init(defaults: UserDefaults = .standard) {
        self.init(persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension BookmarkWorktrees {
    /// 经 `UserDefaults` 初始化工作树展开状态存储。
    convenience init(defaults: UserDefaults, hosts: HostEngine) {
        self.init(persistence: UserDefaultsPersistence(defaults: defaults), hosts: hosts)
    }
}

extension HostingAccounts {
    /// 经 `UserDefaults` 初始化托管账号存储。
    convenience init(
        defaults: UserDefaults = .standard,
        credentials: any HostingCredentialStore = KeychainHostingCredentials(),
        session: URLSession = URLSession(configuration: .ephemeral),
        renewToken: (@Sendable (HostingInstance, String) async throws -> OAuthToken)? = nil
    ) {
        self.init(
            persistence: UserDefaultsPersistence(defaults: defaults),
            credentials: credentials,
            session: session,
            renewToken: renewToken
        )
    }
}

extension AccountGitCredentials {
    /// 经 `UserDefaults` 初始化 Git 凭据回答器。
    convenience init(accounts: HostingAccounts, defaults: UserDefaults = .standard) {
        self.init(accounts: accounts, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension ThemeStore {
    /// 经 `UserDefaults` 初始化主题存储。
    convenience init(directory: URL, defaults: UserDefaults) {
        self.init(directory: directory, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension CustomToolbarButtonStore {
    /// App 使用的自定义工具栏按钮存储。
    static let shared = CustomToolbarButtonStore(persistence: UserDefaultsPersistence())

    /// 经 `UserDefaults` 初始化自定义工具栏按钮存储。
    convenience init(defaults: UserDefaults) {
        self.init(persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension LocalExecutionPreferences {
    /// 经 `UserDefaults` 初始化本机执行环境偏好。
    convenience init(
        defaults: UserDefaults,
        readLoginShell: @escaping @Sendable () async throws -> [String: String] = { try await LoginShellEnvironment.read() },
        apply: @escaping @MainActor (LocalExecutionSettings) -> Void = { _ in }
    ) {
        self.init(
            persistence: UserDefaultsPersistence(defaults: defaults),
            readLoginShell: readLoginShell,
            apply: apply
        )
    }
}

extension PullRequestAssociations {
    /// 经 `UserDefaults` 读取远端与账号的手动关联。
    static func load(from defaults: UserDefaults = .standard) -> [String: PullRequestAssociation] {
        load(from: UserDefaultsPersistence(defaults: defaults))
    }

    /// 经 `UserDefaults` 保存或删除远端与账号的手动关联。
    static func set(
        _ association: PullRequestAssociation?,
        for remoteURL: String,
        in defaults: UserDefaults = .standard
    ) {
        set(association, for: remoteURL, in: UserDefaultsPersistence(defaults: defaults))
    }
}

extension PullRequestServices {
    /// 经 `UserDefaults` 读取仓库上次认出的托管服务。
    static func stored(for repository: RepositoryLocation, defaults: UserDefaults = .standard) -> HostingService? {
        stored(for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }

    /// 经 `UserDefaults` 记录仓库认出的托管服务。
    static func store(_ service: HostingService?, for repository: RepositoryLocation, defaults: UserDefaults = .standard) {
        store(service, for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension BranchArchiving {
    /// 经 `UserDefaults` 检查是否到达自动归档检查间隔。
    static func isDue(
        for repository: RepositoryLocation,
        defaults: UserDefaults = .standard,
        now: Date = Date()
    ) -> Bool {
        isDue(for: repository, persistence: UserDefaultsPersistence(defaults: defaults), now: now)
    }

    /// 经 `UserDefaults` 记录自动归档检查时刻。
    static func recordCheck(
        for repository: RepositoryLocation,
        defaults: UserDefaults = .standard,
        now: Date = Date()
    ) {
        recordCheck(for: repository, persistence: UserDefaultsPersistence(defaults: defaults), now: now)
    }
}

extension ServerLocalLocation {
    /// 经 `UserDefaults` 读取服务器仓库的本机位置记录。
    static func stored(for repository: RepositoryLocation, defaults: UserDefaults = .standard) -> Self {
        stored(for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }

    /// 经 `UserDefaults` 保存或清除服务器仓库的本机位置记录。
    static func store(_ location: Self, for repository: RepositoryLocation, defaults: UserDefaults = .standard) {
        store(location, for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}
