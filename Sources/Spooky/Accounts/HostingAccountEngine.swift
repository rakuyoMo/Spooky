import Foundation
import SpookyKit

// MARK: - DeviceAuthorization

/// GitHub 浏览器设备授权返回的验证码与验证页地址。
struct DeviceAuthorization: Hashable, Sendable {
    /// 需要用户输入的一次性验证码。
    let userCode: String

    /// 浏览器打开的授权验证页。
    let verificationURL: URL
}

// MARK: - HostingAccountEngine

/// 托管账号认证与校验服务：编排 GitHub 浏览器授权、个人访问令牌校验与 GitLab 密码换令牌，并统一写入 Activity。
@MainActor
final class HostingAccountEngine {
    /// 添加账号时，同一托管实例下已存在同名账号。
    struct ExistingAccountError: Error { }

    /// 保存账号与令牌的存储。
    let accounts: HostingAccounts

    /// 记录托管服务校验活动的列表。
    let activities: RepositoryActivities

    /// 创建托管账号服务。
    ///
    /// - Parameters:
    ///   - accounts: 托管账号存储。
    ///   - activities: 活动记录列表。
    init(accounts: HostingAccounts, activities: RepositoryActivities) {
        self.accounts = accounts
        self.activities = activities
    }

    /// 添加时判断同一实例上是否已有同名账号；重新认证更换的是已有账号的令牌，不算重复。
    ///
    /// - Parameters:
    ///   - username: 令牌对应的用户名。
    ///   - instance: 账号所在的托管实例。
    ///   - reauthenticating: 重新认证的目标账号；添加新账号时为 nil。
    ///   - accounts: 已登录的账号列表。
    static func isExisting(
        _ username: String,
        on instance: HostingInstance,
        reauthenticating: HostingAccount?,
        among accounts: [HostingAccount]
    ) -> Bool {
        guard reauthenticating == nil else {
            return false
        }

        return accounts.contains { $0.instance == instance && $0.username == username }
    }

    /// 通过 GitHub Device Flow 完成浏览器授权、校验用户并保存包含刷新令牌的 OAuth 令牌。
    ///
    /// - Parameters:
    ///   - clientID: 可选的 GitHub OAuth App Client ID；不传时从应用配置读取。
    ///   - reauthenticating: 重新认证的目标账号；添加新账号时为 nil。
    ///   - onAuthorization: 取到验证码与验证页地址后的回调。
    ///   - onValidating: 拿到访问令牌、进入用户校验阶段前的回调。
    /// - Returns: 保存后的账号。
    @discardableResult
    func authorizeGitHub(
        clientID: String? = nil,
        reauthenticating: HostingAccount?,
        onAuthorization: @MainActor (DeviceAuthorization) -> Void,
        onValidating: @MainActor () -> Void
    ) async throws -> HostingAccount {
        let resolvedClientID = try clientID ?? HostingAccounts.githubClientID()
        let flow = GitHubDeviceFlow(clientID: resolvedClientID, session: accounts.runtime.session)

        // 先获取一次性设备授权码并交由界面复制与打开浏览器
        let authorization = try await flow.start()

        onAuthorization(
            DeviceAuthorization(
                userCode: authorization.userCode,
                verificationURL: authorization.verificationURL
            )
        )

        // 轮询等待用户在浏览器中确认授权
        let token = try await flow.token(for: authorization)

        onValidating()

        let user = try await verify(token.accessToken, on: .github, reauthenticating: reauthenticating)

        return try accounts.save(user, on: .github, authentication: .oauth, token: token)
    }

    /// 校验个人访问令牌对应的用户，通过校验后保存；校验记入 Activity 的 Service 页。
    ///
    /// - Parameters:
    ///   - token: 待校验的个人访问令牌。
    ///   - instance: 目标托管实例。
    ///   - reauthenticating: 重新认证的目标账号；添加新账号时为 nil。
    /// - Returns: 保存后的账号。
    @discardableResult
    func savePersonalAccessToken(
        _ token: String,
        on instance: HostingInstance,
        reauthenticating: HostingAccount?
    ) async throws -> HostingAccount {
        let user = try await verify(token, on: instance, reauthenticating: reauthenticating)

        return try accounts.save(user, on: instance, authentication: .personalAccessToken, token: token)
    }

    /// 用私有部署 GitLab 的用户名与密码换取访问令牌，校验对应用户后保存；两步记在同一条 Activity 中，密码不落盘。
    ///
    /// - Parameters:
    ///   - username: 登录用户名。
    ///   - password: 登录密码。
    ///   - instance: 私有部署的 GitLab 实例。
    ///   - reauthenticating: 重新认证的目标账号；添加新账号时为 nil。
    /// - Returns: 保存后的账号。
    @discardableResult
    func signInGitLab(
        username: String,
        password: String,
        on instance: HostingInstance,
        reauthenticating: HostingAccount?
    ) async throws -> HostingAccount {
        let runtime = accounts.runtime

        let (user, token) = try await activities.recordHosting(
            title: AppLocalization.text("accounts.verify.title"),
            repository: nil
        ) {
            let token = try await GitLabPasswordGrant(instance: instance, session: runtime.session).token(
                username: username,
                password: password
            )

            let client = HostingClient(instance: instance, authentication: .password, runtime: runtime) {
                token.accessToken
            }

            return (try await client.currentUser(), token)
        }

        try requireSavable(user, on: instance, reauthenticating: reauthenticating)

        return try accounts.save(user, on: instance, authentication: .password, token: token)
    }

    /// 经 API 校验访问令牌对应的用户，并核对当前场景下可以保存。
    private func verify(
        _ accessToken: String,
        on instance: HostingInstance,
        reauthenticating: HostingAccount?
    ) async throws -> HostingUser {
        let runtime = accounts.runtime

        let user = try await activities.recordHosting(
            title: AppLocalization.text("accounts.verify.title"),
            repository: nil
        ) {
            try await HostingClient(instance: instance, token: accessToken, runtime: runtime).currentUser()
        }

        try requireSavable(user, on: instance, reauthenticating: reauthenticating)
        return user
    }

    /// 校验读到的用户是否可保存：已取消时不保存，重新认证时必须是原用户，添加时同一实例不能重复。
    private func requireSavable(
        _ user: HostingUser,
        on instance: HostingInstance,
        reauthenticating: HostingAccount?
    ) throws {
        try Task.checkCancellation()

        if let reauthenticating, reauthenticating.username != user.username {
            throw HostingError.differentUser(user.username)
        }

        if Self.isExisting(user.username, on: instance, reauthenticating: reauthenticating, among: accounts.items) {
            throw ExistingAccountError()
        }
    }
}
