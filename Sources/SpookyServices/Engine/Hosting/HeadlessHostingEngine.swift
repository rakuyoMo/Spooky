import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessHostingAccountSaveError

/// 托管账号认证或保存失败的引擎层错误分类。
public enum HeadlessHostingAccountSaveError: Error, Sendable, Equatable {
    /// 同一托管实例下已存在同名账号。
    case existingAccount

    /// 显式重新认证的目标账号在认证期间已被移除。
    case accountRemoved

    /// 托管服务 API 或认证协议失败。
    case hosting(HostingError)

    /// 读取或写入安全凭据存储失败。
    case secretStore(KeychainError)

    /// 元数据落盘失败后，回滚已写入的安全凭据同样失败。
    case secretRollbackFailed(KeychainError)

    /// 账号分桶或 JSON 载荷损坏，已保护磁盘原文件。
    case corruptedStorage

    /// 目录锁或账号持久化文件写入失败（已写入的凭据已完成回滚）。
    case storageWriteFailed
}

// MARK: - HeadlessDeviceAuthorization

/// GitHub 设备授权返回的一次性验证码与验证页地址。
public struct HeadlessDeviceAuthorization: Sendable, Hashable {
    /// 轮询换取令牌用的设备码。
    public let deviceCode: String

    /// 需要用户输入的验证码。
    public let userCode: String

    /// 浏览器打开的验证页面。
    public let verificationURL: URL

    /// 两次轮询最小间隔（秒）。
    public let interval: Int

    /// 验证码过期时刻。
    public let expiresAt: Date

    // swiftformat:disable acronyms

    /// 转换为 Rust FFI 设备授权记录。
    package var ffiValue: FfiDeviceAuthorization {
        FfiDeviceAuthorization(
            deviceCode: deviceCode,
            userCode: userCode,
            verificationUrl: verificationURL.absoluteString,
            interval: Int64(interval),
            expiresAtEpochSecs: expiresAt.timeIntervalSince1970
        )
    }

    /// 构造设备授权结果。
    public init(
        deviceCode: String,
        userCode: String,
        verificationURL: URL,
        interval: Int,
        expiresAt: Date
    ) {
        self.deviceCode = deviceCode
        self.userCode = userCode
        self.verificationURL = verificationURL
        self.interval = interval
        self.expiresAt = expiresAt
    }

    /// 从 Rust FFI 设备授权记录构造。
    package init(ffi: FfiDeviceAuthorization) {
        deviceCode = ffi.deviceCode
        userCode = ffi.userCode
        verificationURL = URL(string: ffi.verificationUrl) ?? URL(fileURLWithPath: "/")
        interval = Int(ffi.interval)
        expiresAt = Date(timeIntervalSince1970: ffi.expiresAtEpochSecs)
    }

    // swiftformat:enable acronyms
}

// MARK: - HeadlessHostingAccountsEngine

// swiftformat:disable acronyms

/// 托管账号存储与 OAuth 串行续期无头引擎：薄转发至 Rust ``FfiHostingAccountsEngine``。
@MainActor
public final class HeadlessHostingAccountsEngine {
    /// 持久化键，值为账号数组的 JSON。
    public static let key = "hostingAccounts"

    /// 底层 Rust 托管账号引擎句柄。
    package let ffi: FfiHostingAccountsEngine

    /// 已登录的托管账号列表。
    public private(set) var items: [HostingAccount]

    /// 账号元数据已移除但钥匙串旧令牌待重试清理的墓碑列表。
    public private(set) var pendingCredentialRemovals: [PendingCredentialRemoval]

    /// 本会话中被 Git 拒绝过令牌的账号 ID 集合。
    public var gitRejectedAccounts: Set<UUID> {
        Set(ffi.gitRejectedAccounts().compactMap(UUID.init(uuidString:)))
    }

    /// 账号列表变更回调。
    public var onChange: (@MainActor () -> Void)? = nil

    /// 是否已连接到 `CoreEngine` 事件总线。
    private let hasEventBus: Bool

    /// 标记当前 FFI 调用过程中是否已收到总线推送的事件。
    private var receivedBusEvent = false

    /// 独立构造托管账号引擎。
    ///
    /// - Parameters:
    ///   - persistence: 持久化端口。
    ///   - secrets: 凭据存储端口。
    ///   - runtime: Rust 托管 HTTP 运行时句柄。
    ///   - githubClientID: 可选 GitHub OAuth Client ID。
    ///   - oauthRenewer: 可选自定义 OAuth 令牌续期闭包。
    ///   - clock: 可选可控时钟闭包。
    package init(
        persistence: any PersistencePort,
        secrets: any SecretStorePort,
        runtime: FfiHostingRuntime,
        githubClientID: String? = nil,
        oauthRenewer: (@Sendable (HostingInstance, String) async throws -> OAuthToken)? = nil,
        clock: (@Sendable () -> Date)? = nil
    ) {
        hasEventBus = false
        ffi = FfiHostingAccountsEngine(
            persistence: PersistencePortBridge(persistence: persistence),
            secrets: SecretStorePortBridge(secrets: secrets),
            runtime: runtime,
            githubClientId: githubClientID,
            oauthRenewer: oauthRenewer.map(OAuthRenewerBridge.init),
            clock: clock.map(EngineClockBridge.init)
        )
        items = ffi.items().map(EngineFFI.fromFFI)
        pendingCredentialRemovals = ffi.pendingCredentialRemovals().map(EngineFFI.fromFFI)
    }

    /// 包装核心引擎持有的 ``FfiHostingAccountsEngine`` 句柄。
    ///
    /// - Parameter ffi: 底层 Rust 托管账号引擎句柄。
    package init(ffi: FfiHostingAccountsEngine) {
        hasEventBus = true
        self.ffi = ffi
        items = ffi.items().map(EngineFFI.fromFFI)
        pendingCredentialRemovals = ffi.pendingCredentialRemovals().map(EngineFFI.fromFFI)
    }

    /// 返回属于指定托管实例的账号列表。
    public func accounts(on instance: HostingInstance) -> [HostingAccount] {
        ffi.accountsOn(instance: EngineFFI.toFFI(instance)).map(EngineFFI.fromFFI)
    }

    /// 按标识查找账号。
    public func account(id: UUID) -> HostingAccount? {
        ffi.account(accountId: id.uuidString).map(EngineFFI.fromFFI)
    }

    /// 判断指定账号令牌是否曾被 Git 拒绝。
    public func isGitTokenRejected(_ id: UUID) -> Bool {
        ffi.isGitTokenRejected(accountId: id.uuidString)
    }

    /// 保存校验过的令牌原文。
    @discardableResult
    public func saveToken(
        _ user: HostingUser,
        on instance: HostingInstance,
        authentication: HostingAuthentication,
        token: String
    ) throws -> HostingAccount {
        receivedBusEvent = false

        let saved: FfiHostingAccount

        do {
            saved = try ffi.saveToken(
                user: EngineFFI.toFFI(user),
                instance: EngineFFI.toFFI(instance),
                authentication: EngineFFI.toFFI(authentication),
                token: token
            )
        } catch {
            throw EngineFFI.mapHostingAccountStoreError(error)
        }

        if !hasEventBus || !receivedBusEvent {
            syncAndNotify()
        }

        return EngineFFI.fromFFI(saved)
    }

    /// 保存 OAuth 令牌结构并登记账号。
    @discardableResult
    public func saveOAuthToken(
        _ user: HostingUser,
        on instance: HostingInstance,
        authentication: HostingAuthentication,
        token: OAuthToken
    ) throws -> HostingAccount {
        receivedBusEvent = false

        let saved: FfiHostingAccount

        do {
            saved = try ffi.saveOauthToken(
                user: EngineFFI.toFFI(user),
                instance: EngineFFI.toFFI(instance),
                authentication: EngineFFI.toFFI(authentication),
                token: EngineFFI.toFFI(token)
            )
        } catch {
            throw EngineFFI.mapHostingAccountStoreError(error)
        }

        if !hasEventBus || !receivedBusEvent {
            syncAndNotify()
        }

        return EngineFFI.fromFFI(saved)
    }

    /// 按确认时刻捕获的账号快照及其凭据修订号原子移除活跃账号并删除安全凭据；
    /// 若账号已被并发删除或重新登录轮换凭据则抛出 ``HostingAccountStoreError/conflict``。
    @discardableResult
    public func remove(_ account: HostingAccount) throws -> Bool {
        receivedBusEvent = false

        var succeeded = false

        defer {
            if !succeeded, !hasEventBus || !receivedBusEvent {
                syncIfChanged()
            }
        }

        let removed: Bool

        do {
            removed = try ffi.removeAccount(
                accountId: account.id.uuidString,
                expectedCredentialRevision: account.credentialRevision
            )
            succeeded = true
        } catch {
            throw EngineFFI.mapHostingAccountStoreError(error)
        }

        if !hasEventBus || !receivedBusEvent {
            syncAndNotify()
        }

        return removed
    }

    /// 重试清理单条已授权的待清理钥匙串旧凭据墓碑；绝不触碰活跃账号凭据。
    @discardableResult
    public func retryPendingCredentialRemoval(_ accountID: UUID) throws -> Bool {
        receivedBusEvent = false

        var succeeded = false

        defer {
            if !succeeded, !hasEventBus || !receivedBusEvent {
                syncIfChanged()
            }
        }

        let removed: Bool

        do {
            removed = try ffi.retryPendingCredentialRemoval(accountId: accountID.uuidString)
            succeeded = true
        } catch {
            throw EngineFFI.mapHostingAccountStoreError(error)
        }

        if !hasEventBus || !receivedBusEvent {
            syncAndNotify()
        }

        return removed
    }

    /// 移除指定账号并删除安全凭据；成功移除返回 `true`，账号不存在返回 `false`，存储或凭据失败抛出 ``HostingAccountStoreError``。
    @discardableResult
    public func remove(_ accountID: UUID) throws -> Bool {
        receivedBusEvent = false

        var succeeded = false

        defer {
            if !succeeded, !hasEventBus || !receivedBusEvent {
                syncIfChanged()
            }
        }

        let removed: Bool

        do {
            removed = try ffi.remove(accountId: accountID.uuidString)
            succeeded = true
        } catch {
            throw EngineFFI.mapHostingAccountStoreError(error)
        }

        if !hasEventBus || !receivedBusEvent {
            syncAndNotify()
        }

        return removed
    }

    /// 批量重试清理全部待清理钥匙串旧凭据墓碑，返回成功清理的条数。
    @discardableResult
    public func retryPendingCredentialRemovals() throws -> Int {
        receivedBusEvent = false

        var succeeded = false

        defer {
            if !succeeded, !hasEventBus || !receivedBusEvent {
                syncIfChanged()
            }
        }

        let cleaned: UInt64

        do {
            cleaned = try ffi.retryPendingCredentialRemovals()
            succeeded = true
        } catch {
            throw EngineFFI.mapHostingAccountStoreError(error)
        }

        if !hasEventBus || !receivedBusEvent {
            syncAndNotify()
        }

        return Int(cleaned)
    }

    /// 标记指定账号需要重新认证。
    public func markNeedsReauthentication(_ accountID: UUID) {
        receivedBusEvent = false
        ffi.markNeedsReauthentication(accountId: accountID.uuidString)

        if !hasEventBus || !receivedBusEvent {
            syncAndNotify()
        }
    }

    /// 记录指定账号令牌被 Git 拒绝。
    public func markGitTokenRejected(_ accountID: UUID) {
        ffi.markGitTokenRejected(accountId: accountID.uuidString)
    }

    /// 从持久化端口重新加载账号列表。
    @discardableResult
    public func reload() -> [HostingAccount] {
        receivedBusEvent = false
        let reloaded = ffi.reload().map(EngineFFI.fromFFI)
        let reloadedPending = ffi.pendingCredentialRemovals().map(EngineFFI.fromFFI)

        if !hasEventBus || !receivedBusEvent {
            items = reloaded
            pendingCredentialRemovals = reloadedPending
            onChange?()
        }

        return items
    }

    /// 异步读取账号可用访问令牌（即将过期时自动同账号串行续期）。
    public func token(for accountID: UUID) async throws -> String? {
        let cancel = FfiCancelToken()

        do {
            let value = try await withTaskCancellationHandler {
                try await ffi.tokenForAccount(accountId: accountID.uuidString, cancelToken: cancel)
            } onCancel: {
                cancel.cancel()
            }

            syncItemsOnly()
            return value
        } catch {
            syncItemsOnly()
            throw EngineFFI.mapHostingError(error)
        }
    }

    /// 为指定账号创建带动态续期的 ``FfiHostingClient``。
    package func clientHandle(for accountID: UUID) -> FfiHostingClient? {
        ffi.clientForAccount(accountId: accountID.uuidString)
    }

    /// 接收事件总线推送的账号列表变更事件。
    package func handleBusChanged() {
        receivedBusEvent = true
        syncAndNotify()
    }

    /// 仅从 FFI 同步当前账号列表与待清理墓碑列表（不重复发送事件）。
    package func syncItemsOnly() {
        items = ffi.items().map(EngineFFI.fromFFI)
        pendingCredentialRemovals = ffi.pendingCredentialRemovals().map(EngineFFI.fromFFI)
    }

    /// 供认证编排服务在保存成功后同步账号列表；无事件总线时主动触发变更回调。
    package func syncAfterAuthServiceSave() {
        if hasEventBus {
            syncItemsOnly()
        } else {
            syncAndNotify()
        }
    }

    /// 从 FFI 同步最新账号列表与待清理墓碑列表，仅在确有变化时触发监听回调。
    private func syncIfChanged() {
        let latest = ffi.items().map(EngineFFI.fromFFI)
        let latestPending = ffi.pendingCredentialRemovals().map(EngineFFI.fromFFI)

        if latest != items || latestPending != pendingCredentialRemovals {
            items = latest
            pendingCredentialRemovals = latestPending
            onChange?()
        }
    }

    /// 从 FFI 同步最新账号列表并触发监听回调。
    private func syncAndNotify() {
        syncItemsOnly()
        onChange?()
    }
}

// MARK: - HeadlessHostingAccountAuthService

/// 托管账号无 UI 认证编排服务：薄转发至 Rust ``FfiHostingAccountAuthService``。
@MainActor
public final class HeadlessHostingAccountAuthService {
    /// 关联的账号存储引擎。
    public let accounts: HeadlessHostingAccountsEngine

    /// 底层 Rust 认证编排服务句柄。
    package let ffi: FfiHostingAccountAuthService

    /// 构造认证编排服务。
    ///
    /// - Parameter accounts: 托管账号存储引擎。
    public init(accounts: HeadlessHostingAccountsEngine) {
        self.accounts = accounts
        ffi = FfiHostingAccountAuthService(accounts: accounts.ffi)
    }

    /// 判断同一实例上是否已存在同名账号。
    public static func isExisting(
        _ username: String,
        on instance: HostingInstance,
        reauthenticating: HostingAccount?,
        among accounts: [HostingAccount]
    ) -> Bool {
        ffiHostingIsExistingAccount(
            username: username,
            instance: EngineFFI.toFFI(instance),
            reauthenticatingId: reauthenticating?.id.uuidString,
            accounts: accounts.map(EngineFFI.toFFI)
        )
    }

    /// 将 ``FfiHostingAccountSaveError`` 映射为 ``HeadlessHostingAccountSaveError`` 或取消错误。
    private static func mapSaveError(_ error: any Error) -> any Error {
        guard let saveError = error as? FfiHostingAccountSaveError else {
            return EngineFFI.mapHostingError(error)
        }

        switch saveError {
        case .ExistingAccount:
            return HeadlessHostingAccountSaveError.existingAccount

        case .AccountRemoved:
            return HeadlessHostingAccountSaveError.accountRemoved

        case .Hosting(let inner):
            let mapped = EngineFFI.mapHostingError(inner)

            if mapped is CancellationError {
                return mapped
            }

            if let hosting = mapped as? HostingError {
                return HeadlessHostingAccountSaveError.hosting(hosting)
            }

            return mapped

        case .SecretStore(let inner):
            return HeadlessHostingAccountSaveError.secretStore(EngineFFI.mapSecretStoreError(inner))

        case .SecretRollbackFailed(let inner):
            return HeadlessHostingAccountSaveError.secretRollbackFailed(EngineFFI.mapSecretStoreError(inner))

        case .CorruptedStorage:
            return HeadlessHostingAccountSaveError.corruptedStorage

        case .StorageWriteFailed:
            return HeadlessHostingAccountSaveError.storageWriteFailed
        }
    }

    /// 校验并保存个人访问令牌账号。
    @discardableResult
    public func verifyAndSavePersonalAccessToken(
        _ token: String,
        on instance: HostingInstance,
        reauthenticatingID: UUID?
    ) async throws -> HostingAccount {
        let cancel = FfiCancelToken()

        do {
            let saved = try await withTaskCancellationHandler {
                try await ffi.verifyAndSavePat(
                    token: token,
                    instance: EngineFFI.toFFI(instance),
                    reauthenticatingId: reauthenticatingID?.uuidString,
                    cancelToken: cancel
                )
            } onCancel: {
                cancel.cancel()
            }

            accounts.syncAfterAuthServiceSave()
            return EngineFFI.fromFFI(saved)
        } catch {
            throw Self.mapSaveError(error)
        }
    }

    /// 使用 GitLab 用户名与密码换取 OAuth 令牌并保存账号。
    @discardableResult
    public func signInAndSaveGitLab(
        username: String,
        password: String,
        on instance: HostingInstance,
        reauthenticatingID: UUID?
    ) async throws -> HostingAccount {
        let cancel = FfiCancelToken()

        do {
            let saved = try await withTaskCancellationHandler {
                try await ffi.signInAndSaveGitlab(
                    username: username,
                    password: password,
                    instance: EngineFFI.toFFI(instance),
                    reauthenticatingId: reauthenticatingID?.uuidString,
                    cancelToken: cancel
                )
            } onCancel: {
                cancel.cancel()
            }

            accounts.syncAfterAuthServiceSave()
            return EngineFFI.fromFFI(saved)
        } catch {
            throw Self.mapSaveError(error)
        }
    }

    /// 启动 GitHub Device Flow 申请一次性设备验证码。
    public func startGitHubDeviceFlow(clientID: String) async throws -> HeadlessDeviceAuthorization {
        let cancel = FfiCancelToken()

        do {
            let auth = try await withTaskCancellationHandler {
                try await ffi.startGithubDeviceFlow(clientId: clientID, cancelToken: cancel)
            } onCancel: {
                cancel.cancel()
            }

            return HeadlessDeviceAuthorization(ffi: auth)
        } catch {
            throw EngineFFI.mapHostingError(error)
        }
    }

    /// 轮询完成 GitHub Device Flow 授权、校验用户并保存账号。
    @discardableResult
    public func completeGitHubDeviceFlow(
        clientID: String,
        authorization: HeadlessDeviceAuthorization,
        reauthenticatingID: UUID?
    ) async throws -> HostingAccount {
        let cancel = FfiCancelToken()

        do {
            let saved = try await withTaskCancellationHandler {
                try await ffi.completeGithubDeviceFlow(
                    clientId: clientID,
                    authorization: authorization.ffiValue,
                    reauthenticatingId: reauthenticatingID?.uuidString,
                    sleeper: nil,
                    cancelToken: cancel
                )
            } onCancel: {
                cancel.cancel()
            }

            accounts.syncAfterAuthServiceSave()
            return EngineFFI.fromFFI(saved)
        } catch {
            throw Self.mapSaveError(error)
        }
    }
}

// MARK: - HeadlessAccountGitCredentialsEngine

/// 托管账号 Git 凭据助手无头引擎：薄转发至 Rust ``FfiAccountGitCredentialsEngine``。
@MainActor
public final class HeadlessAccountGitCredentialsEngine {
    /// 底层 Rust 凭据助手引擎句柄。
    package let ffi: FfiAccountGitCredentialsEngine

    /// 凭据作用域变化回调。
    public var onScopesChanged: (@MainActor ([String]) -> Void)? = nil

    /// 独立构造托管账号 Git 凭据助手引擎。
    ///
    /// - Parameters:
    ///   - accounts: 托管账号存储引擎。
    ///   - persistence: 持久化端口。
    public init(accounts: HeadlessHostingAccountsEngine, persistence: any PersistencePort) {
        ffi = FfiAccountGitCredentialsEngine(
            accounts: accounts.ffi,
            persistence: PersistencePortBridge(persistence: persistence)
        )
    }

    /// 包装核心引擎持有的 ``FfiAccountGitCredentialsEngine`` 句柄。
    ///
    /// - Parameter ffi: 底层 Rust 凭据助手引擎句柄。
    package init(ffi: FfiAccountGitCredentialsEngine) {
        self.ffi = ffi
    }

    /// 绑定底层 Rust Git 与 SSH 运行时并立即同步凭据作用域。
    package func bindRuntimes(gitRuntime: FfiGitRuntime?, sshRuntime: FfiSshRuntime?) {
        ffi.bindRuntimes(gitRuntime: gitRuntime, sshRuntime: sshRuntime)
    }

    /// 重新计算并同步凭据作用域，同时在磁盘载荷完好时清理挂起的远端关联冲突。
    @discardableResult
    public func reload() -> [String] {
        ffi.reload()
    }

    /// 仅重新计算并同步凭据作用域，不清理任何挂起的远端关联冲突。
    @discardableResult
    public func reloadScopesOnly() -> [String] {
        ffi.reloadScopesOnly()
    }

    /// 返回当前生效的 HTTPS 凭据作用域列表。
    public func scopes() -> [String] {
        ffi.scopes()
    }

    /// 设置或删除指定远端地址的手动关联并同步作用域；持久化异常或账号无效时抛出 ``PullRequestAssociationError``。
    @discardableResult
    public func setAssociation(
        _ association: PullRequestAssociation?,
        for remoteURL: String
    ) throws -> PersistenceDisposition {
        do {
            return EngineFFI.fromFFI(
                try ffi.setAssociation(association: association.map(EngineFFI.toFFI), remoteUrl: remoteURL)
            )
        } catch let error as FfiPullRequestAssociationError {
            throw EngineFFI.fromFFI(error)
        }
    }

    /// 携带观察基准设置或删除指定远端地址的手动关联并同步作用域；并发修改、冲突或账号无效时抛出 ``PullRequestAssociationError``。
    @discardableResult
    public func setAssociation(
        _ association: PullRequestAssociation?,
        basedOn expectedBase: PullRequestAssociation?,
        for remoteURL: String
    ) throws -> PersistenceDisposition {
        do {
            return EngineFFI.fromFFI(
                try ffi.setAssociationBasedOn(
                    expectedBase: expectedBase.map(EngineFFI.toFFI),
                    association: association.map(EngineFFI.toFFI),
                    remoteUrl: remoteURL
                )
            )
        } catch let error as FfiPullRequestAssociationError {
            throw EngineFFI.fromFFI(error)
        }
    }

    /// 查找 HTTPS 地址对应的托管账号。
    public func account(for address: String) -> HostingAccount? {
        ffi.accountForAddress(address: address).map(EngineFFI.fromFFI)
    }

    /// 异步回答 Git 凭据助手 `get` / `erase` 请求。
    public func respond(prompt: String, content: String?, operation: String) async -> String? {
        let cancel = FfiCancelToken()

        return await withTaskCancellationHandler {
            await ffi.respond(
                prompt: prompt,
                content: content,
                operation: operation,
                cancelToken: cancel
            )
        } onCancel: {
            cancel.cancel()
        }
    }

    /// 从 askpass 提示文本识别 Git 拒绝过令牌的账号。
    public func rejectedAccount(forPrompt prompt: String) -> HostingAccount? {
        ffi.rejectedAccountForPrompt(prompt: prompt).map(EngineFFI.fromFFI)
    }

    /// 接收事件总线推送的凭据作用域变更事件。
    package func handleScopesChanged(_ scopes: [String]) {
        onScopesChanged?(scopes)
    }
}

// swiftformat:enable acronyms
