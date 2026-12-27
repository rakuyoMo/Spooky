import Foundation

// MARK: - HostingAuthentication

/// 账号的认证方式；令牌本身只存在系统钥匙串里。
public enum HostingAuthentication: String, Codable, Sendable {
    /// 经浏览器授权得到的 OAuth 令牌，只用于 github.com；钥匙串里存访问令牌、刷新令牌与到期时间，兼容旧版纯文本令牌。
    case oauth

    /// 用户在托管服务上创建的个人访问令牌。
    case personalAccessToken

    /// 用用户名与密码换来的 OAuth 令牌，只用于私有部署的 GitLab；钥匙串里存访问令牌、刷新令牌与到期时间。
    case password
}

// MARK: - OAuthToken

/// 托管服务的 OAuth 令牌：接口请求用的访问令牌、续期用的刷新令牌与到期时间。
public struct OAuthToken: Codable, Sendable, Equatable {
    /// 接口请求用的访问令牌。
    public let accessToken: String

    /// 续期用的刷新令牌；服务端没有给出时为 nil。
    public let refreshToken: String?

    /// 访问令牌到期的时间；服务端没有给出有效期时为 nil，当作不过期。
    public let expiresAt: Date?

    /// 创建令牌；解析与测试使用。
    ///
    /// - Parameters:
    ///   - accessToken: 访问令牌。
    ///   - refreshToken: 刷新令牌。
    ///   - expiresAt: 到期时间。
    public init(accessToken: String, refreshToken: String?, expiresAt: Date?) {
        self.accessToken = accessToken
        self.refreshToken = refreshToken
        self.expiresAt = expiresAt
    }

    /// 在 `date` 时距到期已不到 60 秒，要先续期；不过期或没有刷新令牌时不续期。
    public func needsRefresh(at date: Date = Date()) -> Bool {
        guard let expiresAt, refreshToken != nil else {
            return false
        }

        return expiresAt.timeIntervalSince(date) < 60
    }
}

// MARK: - HostingAccount

/// 已登录的托管账号：实例、用户名与认证方式；同一实例可以有多个账号。
public struct HostingAccount: Codable, Sendable, Hashable, Identifiable {
    /// 账号的稳定标识，也是钥匙串条目的账户名。
    public let id: UUID

    /// 账号所在的实例。
    public let instance: HostingInstance

    /// 托管服务上的用户名。
    public var username: String

    /// 托管服务上的显示名；没有设置时为 nil。
    public var name: String?

    /// 认证方式。
    public var authentication: HostingAuthentication

    /// 令牌已被拒绝（无效、过期或撤销），需要重新认证。
    public var needsReauthentication: Bool

    /// 创建账号。
    ///
    /// - Parameters:
    ///   - id: 稳定标识；新账号用新值。
    ///   - instance: 账号所在的实例。
    ///   - username: 用户名。
    ///   - name: 显示名。
    ///   - authentication: 认证方式。
    ///   - needsReauthentication: 令牌是否已被拒绝。
    public init(
        id: UUID = UUID(),
        instance: HostingInstance,
        username: String,
        name: String? = nil,
        authentication: HostingAuthentication,
        needsReauthentication: Bool = false
    ) {
        self.id = id
        self.instance = instance
        self.username = username
        self.name = name
        self.authentication = authentication
        self.needsReauthentication = needsReauthentication
    }
}

// MARK: - PendingCredentialRemoval

/// 账号元数据已从应用移除、但钥匙串中的旧令牌待重试清理的轻量记录（绝不包含凭据内容）。
public struct PendingCredentialRemoval: Sendable, Hashable, Identifiable {
    /// 待清理钥匙串凭据的旧账号标识。
    public let id: UUID

    /// 原账号所属的托管服务实例。
    public let instance: HostingInstance

    /// 原账号用户名。
    public let username: String

    /// 构造待清理旧凭据记录。
    ///
    /// - Parameters:
    ///   - id: 原账号稳定标识。
    ///   - instance: 托管服务实例。
    ///   - username: 用户名。
    public init(id: UUID, instance: HostingInstance, username: String) {
        self.id = id
        self.instance = instance
        self.username = username
    }
}

// MARK: - HostingUser

/// 托管服务上的用户：令牌对应的用户，以及请求、评论的作者与指派人。
public struct HostingUser: Sendable, Hashable {
    /// 用户名。
    public let username: String

    /// 显示名；没有设置或托管服务没有给出时为 nil。
    public let name: String?

    /// 托管服务给出的头像地址；没有给出时为 nil。
    public let avatarURL: URL?

    /// 创建用户；解析与测试使用。
    ///
    /// - Parameters:
    ///   - username: 用户名。
    ///   - name: 显示名。
    ///   - avatarURL: 头像地址。
    public init(username: String, name: String?, avatarURL: URL? = nil) {
        self.username = username
        self.name = name
        self.avatarURL = avatarURL
    }
}
