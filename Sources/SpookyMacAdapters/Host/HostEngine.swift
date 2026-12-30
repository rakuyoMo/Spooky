import Foundation
import SpookyDomain

/// 新建、扫描与打开工作区共用的主机操作。连接与认证在所属引擎内复用。
public struct HostEngine: Sendable {
    /// 进程与服务器连接的所有者。
    private let transport: TransportRuntime

    /// 平台提供的凭据与编辑器回调。
    private let callbacks: RemoteCallbackHandler?

    /// 由应用传入运行环境与回调，测试可独立运行。
    public init(
        transport: TransportRuntime = TransportRuntime(localTrash: MacLocalTrashPort()),
        callbacks: RemoteCallbackHandler? = nil
    ) {
        self.transport = transport
        self.callbacks = callbacks
    }

    /// 验证仓库，返回已有连接使用的规范位置。
    public func verify(_ location: RepositoryLocation, allowsInteraction: Bool = true) async throws -> RepositoryLocation {
        let runner = GitRunner(location: location, transport: transport).allowingInteraction(allowsInteraction)

        if let remote = runner.remote {
            await connectCallbacks(to: remote)
            return try await remote.open().location
        }

        return try await runner.openLocalRepository().location
    }

    /// 远端位置通过体检后返回其规范根路径及可能改变 Git 行为的环境变量名。
    public func inspectRepository(_ location: RepositoryLocation) async throws -> (
        location: RepositoryLocation,
        variables: [String]
    ) {
        guard let remote = transport.connection(for: location) else {
            return (try await verify(location), [])
        }

        await connectCallbacks(to: remote)

        do {
            let repository = try await remote.open()
            let variables = await remote.environment?.gitVariables ?? []
            try Task.checkCancellation()
            return (repository.location, variables)
        } catch {
            await remote.close()
            throw error
        }
    }

    /// 体检主机并读取非交互 shell 的环境。
    public func environment(on alias: String) async throws -> RemoteHostEnvironment {
        let host = transport.host(alias)
        await connectCallbacks(to: host)
        return try await host.connectHost()
    }

    /// 列出指定路径下的服务器目录。
    public func directories(on alias: String, at path: String) async throws -> [HostDirectoryEntry] {
        await connectCallbacks(to: transport.host(alias))
        return try await HostDirectories.list(.remote(host: alias, path: path), transport: transport)
    }

    /// 检查新建工作树的目标目录，远端请求复用主机连接的凭据处理器。
    public func pathStatus(_ location: RepositoryLocation) async throws -> HostPathStatus {
        if let host = location.host {
            await connectCallbacks(to: transport.host(host))
        }

        return try await HostDirectories.status(of: location, transport: transport)
    }

    /// 流式扫描已选目录中的仓库，取消订阅时结束扫描进程。
    public func repositories(in directory: RepositoryLocation) async -> AsyncThrowingStream<RepositoryLocation, any Error> {
        if let host = directory.host {
            await connectCallbacks(to: transport.host(host))
        }

        return RepositoryScan.repositories(in: directory, transport: transport)
    }

    /// 在指定位置初始化仓库，中途失败沿用创建服务的清理规则。
    @discardableResult
    public func initialize(_ location: RepositoryLocation) async throws -> RepositoryLocation {
        if let host = location.host {
            await connectCallbacks(to: transport.host(host))
        }

        return try await RepositoryCreation.initialize(location, transport: transport)
    }

    /// 在克隆的目标机器上校验 URL 与认证。
    public func checkClone(_ clone: RepositoryClone) async throws {
        try await clone.checkConnection(transport: transport, credentialHandler: callbacks)
    }

    /// 开始克隆，运行环境持续持有这次使用的连接。
    public func startClone(
        _ clone: RepositoryClone,
        onProgress: (@Sendable (CloneProgress) -> Void)? = nil
    ) -> GitOperation {
        clone.start(transport: transport, credentialHandler: callbacks, onProgress: onProgress)
    }

    /// 先完成原生仓库检查，再把已连接的执行器交给仓库会话。
    public func openedRunner(for location: RepositoryLocation, allowsInteraction: Bool = true) async throws -> GitRunner {
        let runner = GitRunner(location: location, transport: transport).allowingInteraction(allowsInteraction)

        if let remote = runner.remote {
            await connectCallbacks(to: remote)
            _ = try await remote.open()
        } else {
            _ = try await runner.openLocalRepository()
        }

        return runner
    }

    /// 读取当前配置的本机 Git 程序路径及其版本输出。
    public func localGitVersion() async -> (executable: String, version: Result<String, any Error>) {
        let executable = transport.localSettings.gitExecutable

        do {
            let version = try await GitRunner(
                location: .local(path: NSHomeDirectory()),
                transport: transport
            ).localGitVersion()
            return (executable, .success(version))
        } catch {
            return (executable, .failure(error))
        }
    }

    /// 检查本机仓库目录是否仍可打开。
    public func isLocalRepositoryAvailable(_ location: RepositoryLocation) async -> Bool {
        do {
            _ = try await GitRunner(location: location, transport: transport).openLocalRepository()
            return true
        } catch {
            return false
        }
    }

    /// 列出指定仓库的全部工作树；本机仓库直接读取，服务器仓库按打开检查经主连接读取。
    public func listWorktrees(at location: RepositoryLocation, allowsInteraction: Bool = true) async throws -> [Worktree] {
        let runner: GitRunner =
            if location.host == nil {
                GitRunner(location: location, transport: transport).allowingInteraction(allowsInteraction)
            } else {
                try await openedRunner(for: location, allowsInteraction: allowsInteraction)
            }

        return try await RepositoryWorktrees(runner: runner).list()
    }

    /// 读取本机全局 Git 配置中生效的 OpenPGP 签名程序并展开开头的 `~`；未配置或读取失败时返回 nil。
    public func localConfiguredGPGProgram() async -> String? {
        let program = try? await GlobalGitConfig(transport: transport).read().effectiveGPGProgram
        return SigningKeys.expandedPath(program)
    }

    /// 列出本机可用的 OpenPGP 与 SSH 签名密钥。
    ///
    /// - Parameter configuredProgram: 显式配置的本机 `gpg.program`；未配置时为 nil。
    public func localSigningKeys(configuredProgram: String? = nil) async -> [SigningKey] {
        await SigningKeys.local(configuredProgram: configuredProgram, settings: transport.localSettings)
    }

    /// 探测本机可用的 GPG 程序与版本。
    ///
    /// - Parameter configuredProgram: 显式配置的本机 `gpg.program`；未配置时为 nil。
    public func resolveLocalGPG(configuredProgram: String? = nil) async -> LocalGPGAvailability {
        await SigningKeys.resolveLocalGPG(configuredProgram: configuredProgram)
    }

    /// 在本机 GPG 钥匙环中以纯内存批处理方式新建签名专用 GPG 密钥并返回其签名密钥记录。
    ///
    /// - Parameters:
    ///   - request: 姓名、邮箱、可选口令、算法与有效期。
    ///   - configuredProgram: 显式配置的本机 `gpg.program`；未配置时为 nil。
    public func createLocalGPGKey(
        _ request: CreateGPGKeyRequest,
        configuredProgram: String? = nil
    ) async throws -> SigningKey {
        try await SigningKeys.createLocalGPGKey(
            request,
            configuredProgram: configuredProgram
        )
    }

    /// 修改指定仓库的 `.git/description` 描述。
    public func setRepositoryDescription(_ text: String, at location: RepositoryLocation) async throws {
        let runner = try await openedRunner(for: location)
        try await runner.setRepositoryDescription(text)
    }

    /// 将指定姓名、邮箱与可选签名密钥写入仓库本地配置。
    public func applyIdentity(
        name: String,
        email: String,
        signingKey: String?,
        at location: RepositoryLocation
    ) async throws {
        let runner = try await openedRunner(for: location)
        try await WorkingCopyOperations(runner: runner).applyIdentity(name: name, email: email, signingKey: signingKey)
    }

    /// 清除指定仓库本地配置中的提交人身份。
    public func clearIdentity(at location: RepositoryLocation) async throws {
        let runner = try await openedRunner(for: location)
        try await WorkingCopyOperations(runner: runner).clearIdentity()
    }

    /// 仅在仓库或主机打开前安装应用提供的凭据处理器。
    private func connectCallbacks(to remote: RemoteConnection) async {
        if let callbacks {
            await remote.setCallbackHandler(callbacks)
        }
    }
}
