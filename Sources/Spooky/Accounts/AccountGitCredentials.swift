import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - AccountGitCredentials

/// 用托管账号的令牌回答 Git 的凭据请求：薄转发至无头 ``HeadlessAccountGitCredentialsEngine``。
@MainActor
final class AccountGitCredentials {
    /// 底层无头凭据助手引擎。
    let core: HeadlessAccountGitCredentialsEngine

    /// 已绑定的传输运行环境；凭据作用域变更时同步刷新其属性。
    private weak var transport: TransportRuntime? = nil

    /// 绑定核心引擎持有的 ``HeadlessAccountGitCredentialsEngine``。
    ///
    /// - Parameter core: 无头凭据助手引擎。
    init(core: HeadlessAccountGitCredentialsEngine) {
        self.core = core

        core.onScopesChanged = { [weak self] scopes in
            self?.transport?.credentialScopes = scopes
        }
    }

    /// 创建独立凭据回答者（供测试或无共享 `CoreEngine` 场景使用）。
    ///
    /// - Parameters:
    ///   - accounts: 已登录的账号。
    ///   - persistence: 存放手动关联的持久化端口。
    convenience init(accounts: HostingAccounts, persistence: any PersistencePort) {
        self.init(
            core: HeadlessAccountGitCredentialsEngine(
                accounts: accounts.core,
                persistence: persistence
            )
        )
    }

    /// 绑定传输运行环境并立即交出当前凭据地址前缀；后续由账号或手动关联变更触发 ``reload()`` 更新。
    func start(transport: TransportRuntime) {
        self.transport = transport
        core.bindRuntimes(gitRuntime: transport.gitRuntime, sshRuntime: transport.sshRuntime)
        transport.credentialScopes = core.scopes()
    }

    /// 按当前账号列表与手动关联重新计算并同步凭据地址前缀，同时在磁盘载荷完好时消费已上报的挂起远端关联冲突。
    func reload() {
        let updated = core.reload()
        transport?.credentialScopes = updated
    }

    /// 仅按当前账号列表与手动关联重新计算并同步凭据地址前缀，绝不清理其他远端的挂起关联冲突。
    @discardableResult
    func reloadScopes() -> [String] {
        let updated = core.reloadScopesOnly()
        transport?.credentialScopes = updated
        return updated
    }

    /// 交给 Spooky 回答凭据的地址前缀：各账号实例的网页地址，加上关联到已登录账号的远端地址去掉用户名；只取 HTTPS，去重。
    func scopes() -> [String] {
        core.scopes()
    }

    /// 回答一条凭据助手的请求：`get` 用账号令牌回答，`erase` 对照之前的回答记下令牌被拒。
    func respond(to request: RemoteCallbackRequest) async -> String? {
        await core.respond(
            prompt: request.prompt,
            content: request.content,
            operation: request.operation
        )
    }

    /// 地址对应的账号：先看手动关联，再按账号的实例匹配；同一实例几个账号又没有关联时为 nil。
    ///
    /// - Parameter address: 远端地址，可以带用户名。
    func account(for address: String) -> HostingAccount? {
        core.account(for: address)
    }

    /// askpass 提示里的地址属于 Git 拒绝过令牌的账号时，返回这个账号。
    ///
    /// - Parameter prompt: Git 的提示，如 `Username for 'https://example.com/owner/repo.git': `。
    func rejectedAccount(forPrompt prompt: String) -> HostingAccount? {
        core.rejectedAccount(forPrompt: prompt)
    }
}
