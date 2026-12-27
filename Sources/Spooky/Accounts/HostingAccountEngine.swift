import Foundation
import SpookyMacAdapters
import SpookyServices

// MARK: - DeviceAuthorization

/// GitHub 浏览器设备授权返回的验证码与验证页地址。
struct DeviceAuthorization: Hashable, Sendable {
    /// 需要用户输入的一次性验证码。
    let userCode: String

    /// 浏览器打开的授权验证页。
    let verificationURL: URL
}

// MARK: - HostingAccountEngine

/// 托管账号认证与校验服务：薄转发至无头 ``HeadlessHostingAccountAuthService``，并统一写入 Activity。
@MainActor
final class HostingAccountEngine {
    /// 添加账号时，同一托管实例下已存在同名账号。
    struct ExistingAccountError: Error { }

    /// 保存账号与令牌的存储。
    let accounts: HostingAccounts

    /// 记录托管服务校验活动的列表。
    let activities: RepositoryActivities

    /// 底层无头认证编排服务。
    private let service: HeadlessHostingAccountAuthService

    /// 创建托管账号服务。
    ///
    /// - Parameters:
    ///   - accounts: 托管账号存储。
    ///   - activities: 活动记录列表。
    init(accounts: HostingAccounts, activities: RepositoryActivities) {
        self.accounts = accounts
        self.activities = activities
        service = HeadlessHostingAccountAuthService(accounts: accounts.core)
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
        HeadlessHostingAccountAuthService.isExisting(
            username,
            on: instance,
            reauthenticating: reauthenticating,
            among: accounts
        )
    }

    /// 将无头保存错误转换为界面识别的错误类型，确保存储损坏、写入失败与凭据回滚失败不被误归类为钥匙串错误。
    private static func translateSaveError(_ error: any Error) -> any Error {
        guard let saveError = error as? HeadlessHostingAccountSaveError else {
            return error
        }

        switch saveError {
        case .existingAccount:
            return ExistingAccountError()

        case .accountRemoved:
            return StorageCollectionError.conflict

        case .hosting(let hostingError):
            return hostingError

        case .secretStore(let keychainError):
            return keychainError

        case .secretRollbackFailed(let keychainError):
            return HostingAccountStoreError.secretRollbackFailed(keychainError)

        case .corruptedStorage:
            return HostingAccountStoreError.corruptedStorage

        case .storageWriteFailed:
            return HostingAccountStoreError.storageWriteFailed
        }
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
        let authorization = try await service.startGitHubDeviceFlow(clientID: resolvedClientID)

        onAuthorization(
            DeviceAuthorization(
                userCode: authorization.userCode,
                verificationURL: authorization.verificationURL
            )
        )

        let saved: HostingAccount = try await activities.recordHosting(
            operation: .hosting(.verifyAccount),
            repository: nil
        ) {
            do {
                let account = try await service.completeGitHubDeviceFlow(
                    clientID: resolvedClientID,
                    authorization: authorization,
                    reauthenticatingID: reauthenticating?.id
                )
                onValidating()
                return account
            } catch {
                throw Self.translateSaveError(error)
            }
        }

        accounts.syncFromCore()
        return saved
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
        let saved: HostingAccount = try await activities.recordHosting(
            operation: .hosting(.verifyAccount),
            repository: nil
        ) {
            do {
                return try await service.verifyAndSavePersonalAccessToken(
                    token,
                    on: instance,
                    reauthenticatingID: reauthenticating?.id
                )
            } catch {
                throw Self.translateSaveError(error)
            }
        }

        accounts.syncFromCore()
        return saved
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
        let saved: HostingAccount = try await activities.recordHosting(
            operation: .hosting(.verifyAccount),
            repository: nil
        ) {
            do {
                return try await service.signInAndSaveGitLab(
                    username: username,
                    password: password,
                    on: instance,
                    reauthenticatingID: reauthenticating?.id
                )
            } catch {
                throw Self.translateSaveError(error)
            }
        }

        accounts.syncFromCore()
        return saved
    }
}
