import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - HostingCredentialStore

/// 托管账号令牌的存放处：App 用系统钥匙串，测试换成内存，免得写进用户的钥匙串。
protocol HostingCredentialStore: Sendable {
    /// 账号的令牌；没有保存时为 nil。
    func token(for account: HostingAccount) -> String?

    /// 保存或替换账号的令牌。
    func setToken(_ token: String, for account: HostingAccount) throws

    /// 删除账号的令牌；没有保存时什么都不做。
    func removeToken(for account: HostingAccount)
}

// MARK: - KeychainHostingCredentials

/// 系统钥匙串里的令牌：服务名带实例地址，账户名是账号标识，按实例与账号隔离。
struct KeychainHostingCredentials: HostingCredentialStore {
    /// 底层凭据密钥库端口。
    package let secrets: any SecretStorePort

    /// 使用指定密钥库构造托管账号凭据存储。
    init(secrets: any SecretStorePort = SecurityKeychain.shared) {
        self.secrets = secrets
    }

    /// 一个账号的条目在钥匙串里的服务名。
    private static func service(for account: HostingAccount) -> String {
        "com.rakuyo.spooky.hosting." + account.instance.webURL.absoluteString
    }

    /// 读出令牌。
    func token(for account: HostingAccount) -> String? {
        secrets.password(service: Self.service(for: account), account: account.id.uuidString)
    }

    /// 已有条目时替换令牌，否则新建条目。
    func setToken(_ token: String, for account: HostingAccount) throws {
        try secrets.setPassword(
            token,
            service: Self.service(for: account),
            account: account.id.uuidString
        )
    }

    /// 删除条目。
    func removeToken(for account: HostingAccount) {
        secrets.removePassword(service: Self.service(for: account), account: account.id.uuidString)
    }
}

// MARK: - HostingCredentialSecretStoreAdapter

/// 将测试或自定义 ``HostingCredentialStore`` 适配为无头引擎所需的 ``SecretStorePort``。
private final class HostingCredentialSecretStoreAdapter: SecretStorePort, Sendable {
    /// 宿主凭据服务名前缀。
    private static let servicePrefix = "com.rakuyo.spooky.hosting."

    /// 被适配的凭据存储。
    private let credentials: any HostingCredentialStore

    /// 构造适配器。
    ///
    /// - Parameter credentials: 托管凭据存储实现。
    init(credentials: any HostingCredentialStore) {
        self.credentials = credentials
    }

    /// 从服务名与账户名反解 ``HostingAccount`` 并读取令牌。
    func password(service: String, account: String) -> String? {
        guard let mapped = makeAccount(service: service, account: account) else {
            return nil
        }

        return credentials.token(for: mapped)
    }

    /// 从服务名与账户名反解 ``HostingAccount`` 并写入令牌。
    func setPassword(_ password: String, service: String, account: String) throws {
        guard let mapped = makeAccount(service: service, account: account) else {
            throw KeychainError.unsupportedItem
        }

        try credentials.setToken(password, for: mapped)
    }

    /// 从服务名与账户名反解 ``HostingAccount`` 并删除令牌。
    func removePassword(service: String, account: String) {
        guard let mapped = makeAccount(service: service, account: account) else {
            return
        }

        credentials.removeToken(for: mapped)
    }

    /// 托管凭据不按主机别名整段迁移。
    func moveItems(fromService _: String, toService _: String) { }

    /// 根据服务名与 UUID 账户名构造占位 ``HostingAccount`` 供 ``HostingCredentialStore`` 寻址。
    private func makeAccount(service: String, account: String) -> HostingAccount? {
        guard
            service.hasPrefix(Self.servicePrefix),
            let uuid = UUID(uuidString: account),
            let url = URL(string: String(service.dropFirst(Self.servicePrefix.count)))
        else {
            return nil
        }

        let serviceKind: HostingService = url.host()?.lowercased() == "github.com" ? .github : .gitlab

        return HostingAccount(
            id: uuid,
            instance: HostingInstance(service: serviceKind, webURL: url),
            username: "",
            authentication: .personalAccessToken
        )
    }
}

// MARK: - HostingAccounts

/// 全部窗口共用的托管账号：薄 `@Observable` 桥接层，账号列表、OAuth 串行续期与钥匙串隔离委托给无头 ``HeadlessHostingAccountsEngine``。
@MainActor
@Observable
final class HostingAccounts {
    /// 偏好键，值为账号数组的 JSON。
    static let key = HeadlessHostingAccountsEngine.key

    /// 底层无头托管账号引擎。
    @ObservationIgnored
    let core: HeadlessHostingAccountsEngine

    /// 已登录的账号，按添加的先后排列。
    private(set) var items: [HostingAccount] = []

    /// 元数据已移除但钥匙串旧令牌待重试清理的记录列表。
    private(set) var pendingCredentialRemovals: [PendingCredentialRemoval] = []

    /// Git 拒绝过令牌的账号：只记在内存里，重新认证或移除后清掉。
    var gitRejectedAccounts: Set<UUID> {
        core.gitRejectedAccounts
    }

    /// 账号列表发生增删或重新认证状态变化后的显式通知回调。
    @ObservationIgnored
    var onChanged: (() -> Void)? = nil

    /// 账号的 API 客户端发请求用的会话；测试换成只送回固定响应的会话。
    @ObservationIgnored
    let runtime: HostingRuntime

    /// 绑定核心引擎持有的 ``HeadlessHostingAccountsEngine``。
    ///
    /// - Parameters:
    ///   - core: 无头托管账号引擎。
    ///   - runtime: 共用的托管 HTTP 运行环境。
    init(core: HeadlessHostingAccountsEngine, runtime: HostingRuntime) {
        self.core = core
        self.runtime = runtime
        items = core.items
        pendingCredentialRemovals = core.pendingCredentialRemovals

        core.onChange = { [weak self] in
            self?.syncAndNotify()
        }
    }

    /// 读出持久化端口里的账号；内容损坏时视为没有账号。
    ///
    /// - Parameters:
    ///   - persistence: 存放账号列表的持久化端口。
    ///   - credentials: 存放令牌的地方。
    ///   - session: 账号的 API 客户端发请求用的会话。
    ///   - renewToken: 用刷新令牌换新的令牌。
    convenience init(
        persistence: any PersistencePort,
        credentials: any HostingCredentialStore = KeychainHostingCredentials(),
        session: URLSession = URLSession(configuration: .ephemeral),
        renewToken: (@Sendable (HostingInstance, String) async throws -> OAuthToken)? = nil
    ) {
        let hostingRuntime = HostingRuntime(session: session)
        let secretPort: any SecretStorePort =
            (credentials as? KeychainHostingCredentials)?.secrets
                ?? HostingCredentialSecretStoreAdapter(credentials: credentials)

        let engine = HeadlessHostingAccountsEngine(
            persistence: persistence,
            secrets: secretPort,
            runtime: hostingRuntime.ffi,
            githubClientID: try? Self.githubClientID(),
            oauthRenewer: renewToken
        )

        self.init(core: engine, runtime: hostingRuntime)
    }

    /// 读取应用配置里的 GitHub OAuth Client ID；缺失或为空时报 ``HostingError/incompatible(_:)``。
    nonisolated static func githubClientID() throws -> String {
        guard
            let clientID = Bundle.main.object(forInfoDictionaryKey: "SpookyGitHubClientID") as? String,
            !clientID.isEmpty
        else {
            throw HostingError.incompatible("SpookyGitHubClientID")
        }

        return clientID
    }

    /// 实例上的账号。
    func accounts(on instance: HostingInstance) -> [HostingAccount] {
        core.accounts(on: instance)
    }

    /// 账号的 API 客户端；令牌不在钥匙串里时为 nil。
    func client(for account: HostingAccount) -> HostingClient? {
        guard let ffiClient = core.clientHandle(for: account.id) else {
            return nil
        }

        return HostingClient(instance: account.instance, runtime: runtime, ffi: ffiClient)
    }

    /// 保存校验过的令牌：同一实例上已有同名账号时换上新令牌并清除重新认证的标记，否则加入新账号。
    @discardableResult
    func save(
        _ user: HostingUser,
        on instance: HostingInstance,
        authentication: HostingAuthentication,
        token: String
    ) throws -> HostingAccount {
        defer { syncFromCore() }

        return try core.saveToken(user, on: instance, authentication: authentication, token: token)
    }

    /// 保存 OAuth 授权换来、校验过的令牌：钥匙串里存访问令牌、刷新令牌与到期时间的 JSON。
    @discardableResult
    func save(
        _ user: HostingUser,
        on instance: HostingInstance,
        authentication: HostingAuthentication,
        token: OAuthToken
    ) throws -> HostingAccount {
        defer { syncFromCore() }

        return try core.saveOAuthToken(user, on: instance, authentication: authentication, token: token)
    }

    /// 移除账号、删除它的令牌，并废弃该账号正在进行的续期；持久化、并发冲突或凭据删除失败时抛出 ``HostingAccountStoreError``。
    func remove(_ account: HostingAccount) throws {
        defer { syncFromCore() }

        try core.remove(account)
    }

    /// 批量重试清理全部待清理钥匙串旧凭据，返回成功清理的条数；仍有残留失败时抛出 ``HostingAccountStoreError``。
    @discardableResult
    func retryPendingCredentialRemovals() throws -> Int {
        defer { syncFromCore() }

        return try core.retryPendingCredentialRemovals()
    }

    /// 按原账号标识重试清理单条待清理钥匙串旧凭据。
    @discardableResult
    func retryPendingCredentialRemoval(_ accountID: UUID) throws -> Bool {
        defer { syncFromCore() }

        return try core.retryPendingCredentialRemoval(accountID)
    }

    /// 托管服务拒绝了令牌时标记账号需要重新认证。
    func markNeedsReauthentication(_ account: HostingAccount) {
        core.markNeedsReauthentication(account.id)
        syncFromCore()
    }

    /// Git 拒绝了账号的令牌时记下，之后这个账号的远端回到询问用户名与密码。
    func markGitTokenRejected(_ account: HostingAccount) {
        core.markGitTokenRejected(account.id)
    }

    /// 从持久化端口重新加载账号列表。
    @discardableResult
    func reload() -> [HostingAccount] {
        _ = core.reload()
        syncFromCore()
        return items
    }

    /// 账号当前可用的令牌；支持刷新的 OAuth 账号距到期不到 60 秒时先续期，同一账号的续期串行进行。
    func token(for account: HostingAccount) async throws -> String? {
        let value = try await core.token(for: account.id)
        syncFromCore()
        return value
    }

    /// 仅从核心引擎同步最新账号列表与待清理墓碑列表到 `@Observable` 属性。
    func syncFromCore() {
        if items != core.items {
            items = core.items
        }

        if pendingCredentialRemovals != core.pendingCredentialRemovals {
            pendingCredentialRemovals = core.pendingCredentialRemovals
        }
    }

    /// 同步账号列表并转发变更通知给监听方。
    private func syncAndNotify() {
        syncFromCore()
        onChanged?()
    }
}
