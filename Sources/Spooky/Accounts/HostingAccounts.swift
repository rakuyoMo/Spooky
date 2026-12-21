import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters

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
    private let secrets: any SecretStorePort

    /// 使用指定密钥库构造托管账号凭据存储。
    init(secrets: any SecretStorePort = SecurityKeychain.shared) {
        self.secrets = secrets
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

// MARK: - Keychain Service

extension KeychainHostingCredentials {
    /// 一个账号的条目在钥匙串里的服务名。
    private static func service(for account: HostingAccount) -> String {
        "com.rakuyo.spooky.hosting." + account.instance.webURL.absoluteString
    }
}

// MARK: - HostingAccounts

/// 全部窗口共用的托管账号：账号列表存在偏好里，令牌只存在钥匙串里，不进仓库记录与日志。
@MainActor
@Observable
final class HostingAccounts {
    /// 单次续期的身份与结果；重新认证后，旧任务凭身份判断是否还能写回。
    private struct Renewal {
        /// 本次续期的唯一标识。
        let id: UUID

        /// 续期的访问令牌；账号已移除时为 nil。
        let task: Task<String?, any Error>
    }

    /// 偏好键，值为账号数组的 JSON。
    static let key = "hostingAccounts"

    /// 已登录的账号，按添加的先后排列。
    private(set) var items: [HostingAccount]

    /// Git 拒绝过令牌的账号：只记在内存里，重新认证或移除后清掉。
    ///
    /// 与 ``HostingAccount/needsReauthentication`` 分开记：接口令牌可能仍然有效，如 GitLab 令牌只缺 `write_repository`。
    @ObservationIgnored
    private(set) var gitRejectedAccounts: Set<UUID> = []

    /// 存放账号列表的持久化端口。
    @ObservationIgnored
    private let persistence: any PersistencePort

    /// 账号列表发生增删或重新认证状态变化后的显式通知回调。
    @ObservationIgnored
    var onChanged: (() -> Void)? = nil

    /// 存放令牌的地方。
    @ObservationIgnored
    private let credentials: any HostingCredentialStore

    /// 账号的 API 客户端发请求用的会话；测试换成只送回固定响应的会话。
    @ObservationIgnored
    let runtime: HostingRuntime

    /// 用刷新令牌换新的令牌；测试换成不联网的实现。
    @ObservationIgnored
    private let renewToken: @Sendable (HostingInstance, String) async throws -> OAuthToken

    /// 进行中的续期，按账号标识存放；同一账号同时只有一个续期，其它取令牌的调用等它的结果。
    @ObservationIgnored
    private var renewals: [UUID: Renewal] = [:]

    /// 读出持久化端口里的账号；内容损坏时视为没有账号。
    ///
    /// - Parameters:
    ///   - persistence: 存放账号列表的持久化端口。
    ///   - credentials: 存放令牌的地方。
    ///   - session: 账号的 API 客户端发请求用的会话。
    ///   - renewToken: 用刷新令牌换新的令牌。
    init(
        persistence: any PersistencePort,
        credentials: any HostingCredentialStore = KeychainHostingCredentials(),
        session: URLSession = URLSession(configuration: .ephemeral),
        renewToken: (@Sendable (HostingInstance, String) async throws -> OAuthToken)? = nil
    ) {
        self.persistence = persistence
        self.credentials = credentials
        let hostingRuntime = HostingRuntime(session: session)
        runtime = hostingRuntime
        self.renewToken = renewToken ?? { instance, refreshToken in
            switch instance.service {
            case .github:
                try await GitHubDeviceFlow(clientID: try Self.githubClientID(), runtime: hostingRuntime)
                    .refresh(refreshToken)

            case .gitlab:
                try await GitLabPasswordGrant(instance: instance, runtime: hostingRuntime)
                    .refresh(refreshToken)
            }
        }
        items = persistence.data(forKey: Self.key)
            .flatMap { try? JSONDecoder().decode([HostingAccount].self, from: $0) } ?? []
    }

    /// 实例上的账号。
    func accounts(on instance: HostingInstance) -> [HostingAccount] {
        items.filter { $0.instance == instance }
    }

    /// 账号的 API 客户端；令牌不在钥匙串里时为 nil。
    ///
    /// 浏览器授权与用户名和密码登录的 OAuth 账号每次请求前经 ``token(for:)`` 取令牌，到期前先续期。
    func client(for account: HostingAccount) -> HostingClient? {
        guard let stored = credentials.token(for: account) else {
            return nil
        }

        switch account.authentication {
        case .personalAccessToken:
            return HostingClient(instance: account.instance, token: stored, runtime: runtime)

        case .oauth, .password:
            return HostingClient(
                instance: account.instance,
                authentication: account.authentication,
                runtime: runtime
            ) { [self] in
                // 请求之间账号被移除时，钥匙串里已经没有令牌
                guard let accessToken = try await token(for: account) else {
                    throw HostingError.unauthorized("")
                }

                return accessToken
            }
        }
    }

    /// 保存校验过的令牌：同一实例上已有同名账号时换上新令牌并清除重新认证的标记，否则加入新账号。
    ///
    /// - Parameters:
    ///   - user: 令牌对应的用户。
    ///   - instance: 账号所在的实例。
    ///   - authentication: 认证方式。
    ///   - token: 校验过的令牌。
    /// - Returns: 保存后的账号。
    @discardableResult
    func save(
        _ user: HostingUser,
        on instance: HostingInstance,
        authentication: HostingAuthentication,
        token: String
    ) throws -> HostingAccount {
        let existing = items.first { $0.instance == instance && $0.username == user.username }

        let account = HostingAccount(
            id: existing?.id ?? UUID(),
            instance: instance,
            username: user.username,
            name: user.name,
            authentication: authentication
        )

        // 先写钥匙串，写不进去时账号列表保持原样
        try credentials.setToken(token, for: account)

        // 新凭据已生效，发出时用的是旧凭据的续期失去写回资格
        renewals[account.id] = nil

        if let index = items.firstIndex(where: { $0.id == account.id }) {
            items[index] = account
        } else {
            items.append(account)
        }

        // 换上新令牌后，Git 再次用账号令牌认证
        gitRejectedAccounts.remove(account.id)

        persist()
        return account
    }

    /// 保存 OAuth 授权换来、校验过的令牌：钥匙串里存访问令牌、刷新令牌与到期时间的 JSON。
    ///
    /// - Parameters:
    ///   - user: 令牌对应的用户。
    ///   - instance: 账号所在的实例。
    ///   - authentication: 认证方式（浏览器授权或用户名与密码）。
    ///   - token: 换来的令牌。
    /// - Returns: 保存后的账号。
    @discardableResult
    func save(
        _ user: HostingUser,
        on instance: HostingInstance,
        authentication: HostingAuthentication,
        token: OAuthToken
    ) throws -> HostingAccount {
        try save(user, on: instance, authentication: authentication, token: Self.encode(token))
    }

    /// 移除账号、删除它的令牌，并废弃该账号正在进行的续期。
    func remove(_ account: HostingAccount) {
        // 续期晚于移除返回时，不能重建已删除的钥匙串条目
        renewals[account.id] = nil
        credentials.removeToken(for: account)
        gitRejectedAccounts.remove(account.id)
        items.removeAll { $0.id == account.id }
        persist()
    }

    /// 托管服务拒绝了令牌时标记账号需要重新认证。
    func markNeedsReauthentication(_ account: HostingAccount) {
        guard let index = items.firstIndex(where: { $0.id == account.id }), !items[index].needsReauthentication else {
            return
        }

        items[index].needsReauthentication = true
        persist()
    }

    /// Git 拒绝了账号的令牌时记下，之后这个账号的远端回到询问用户名与密码。
    func markGitTokenRejected(_ account: HostingAccount) {
        gitRejectedAccounts.insert(account.id)
    }

    /// 把账号列表写回持久化端口，并通知监听方刷新依赖状态。
    private func persist() {
        if let data = try? JSONEncoder().encode(items) {
            persistence.set(data, forKey: Self.key)
        }

        onChanged?()
    }
}

// MARK: - Token

extension HostingAccounts {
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

    /// 账号当前可用的令牌；支持刷新的 OAuth 账号距到期不到 60 秒时先续期，同一账号的续期串行进行。
    ///
    /// 刷新令牌被拒时把账号标为需要重新认证，再报 ``HostingError/unauthorized(_:)``；网络等其它失败只报错，不标记。
    ///
    /// - Returns: 令牌不在钥匙串里，或存的内容读不出时为 nil。
    func token(for account: HostingAccount) async throws -> String? {
        // 同一账号已有续期在跑：等它的结果，不再发第二次
        if let renewal = renewals[account.id] {
            return try await renewal.task.value
        }

        guard let stored = credentials.token(for: account) else {
            return nil
        }

        guard let token = Self.storedOAuthToken(from: stored, for: account.authentication) else {
            // 个人访问令牌存原文；浏览器授权兼容旧版纯文本令牌，密码登录读不出 JSON 时视为损坏返回 nil
            return account.authentication == .password ? nil : stored
        }

        guard token.needsRefresh(), let refreshToken = token.refreshToken else {
            return token.accessToken
        }

        // 将写回资格绑定到这次请求，让迟到的旧任务与它的等待者都能识别凭据已被替换
        let id = UUID()
        let task = Task { try await renew(account, refreshToken: refreshToken, id: id) }
        renewals[account.id] = Renewal(id: id, task: task)

        return try await task.value
    }

    /// 续期仍有效时写回结果或标记重新认证；凭据已换过时改取当前账号的令牌。
    private func renew(_ account: HostingAccount, refreshToken: String, id: UUID) async throws -> String? {
        let result: Result<OAuthToken, any Error>

        do {
            result = .success(try await renewToken(account.instance, refreshToken))
        } catch {
            result = .failure(error)
        }

        // 同一次请求的成功和失败都只作用于发出请求时的凭据
        guard renewals[account.id]?.id == id else {
            guard let current = items.first(where: { $0.id == account.id }) else {
                return nil
            }

            return try await token(for: current)
        }

        renewals[account.id] = nil

        do {
            let renewed = try result.get()
            try credentials.setToken(Self.encode(renewed), for: account)
            return renewed.accessToken
        } catch HostingError.unauthorized(let message) {
            markNeedsReauthentication(account)
            throw HostingError.unauthorized(message)
        }
    }
}

// MARK: - Helpers

extension HostingAccounts {
    /// 钥匙串里存的令牌 JSON。
    private static func encode(_ token: OAuthToken) throws -> String {
        String(decoding: try JSONEncoder().encode(token), as: UTF8.self)
    }

    /// 从钥匙串内容解出 OAuth 令牌；个人访问令牌直接按原文处理，浏览器授权解不出 JSON 时由调用方回退到纯文本。
    private static func storedOAuthToken(from stored: String, for authentication: HostingAuthentication) -> OAuthToken? {
        switch authentication {
        case .personalAccessToken:
            nil

        case .oauth, .password:
            try? JSONDecoder().decode(OAuthToken.self, from: Data(stored.utf8))
        }
    }
}
