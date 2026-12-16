import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - TransportRuntime

/// 一个引擎独占的 Git 与 SSH 运行环境。共享同一实例的执行器复用队列、连接及只读结果。
public final class TransportRuntime: Sendable {
    /// 配置更新对已有执行器的下一条命令生效。
    package let configuration = TransportConfiguration()

    /// Rust 跨连接共享配置、配额池与规范工作区注册表的 SSH 运行时实例。
    package let sshRuntime: FfiSshRuntime

    /// Rust 跨执行器共享本机队列、不可变读取缓存、设置与凭据作用域的 Git 运行时实例。
    package let gitRuntime: FfiGitRuntime

    /// 打包资源中是否成功读取到远端包装器脚本；缺失时连接打开须报部署错误。
    package let hasBundledWrapper: Bool

    /// 领域层与执行层共用的摘要、安全随机、解压与正则校验端口。
    package let crypto: any CryptoAndRandomPort

    /// 核心层结构化诊断日志端口。
    package let diagnostics: any DiagnosticsPort

    /// 按工作区位置登记的连接，与底层 Rust 规范连接保持一致。
    private let connections = Mutex<[RepositoryLocation: RemoteConnection]>([:])

    /// 开仓库前使用的主机连接。别名按传给 SSH 的 UTF-8 字节比较。
    private let hosts = Mutex<[[UInt8]: RemoteConnection]>([:])

    /// 本机 Git、SSH 与相关工具使用的设置。
    public var localSettings: LocalExecutionSettings {
        get { configuration.local.withLock { $0 } }
        set {
            configuration.local.withLock { $0 = newValue }
            Self.syncLocalSettings(newValue, sshRuntime: sshRuntime, gitRuntime: gitRuntime)
        }
    }

    /// 托管账号负责回答凭据的 HTTPS 地址前缀。
    public var credentialScopes: [String] {
        get { configuration.scopes.withLock { $0 } }
        set {
            configuration.scopes.withLock { $0 = newValue }
            sshRuntime.setCredentialScopes(scopes: newValue)
            gitRuntime.setCredentialScopes(scopes: newValue)
        }
    }

    /// 创建隔离的执行环境，首次访问仓库或主机时才建立连接。
    public init() {
        crypto = RustCryptoAndRandom()
        diagnostics = RustDiagnostics()

        let (runtime, hasWrapper) = Self.makeSshRuntime(using: configuration)
        sshRuntime = runtime
        hasBundledWrapper = hasWrapper
        gitRuntime = FfiGitRuntime()

        Self.syncLocalSettings(LocalExecutionSettings(), sshRuntime: sshRuntime, gitRuntime: gitRuntime)
    }

    /// 注入平台加密与诊断端口，供测试替换默认实现。
    package init(
        crypto: any CryptoAndRandomPort,
        diagnostics: any DiagnosticsPort
    ) {
        self.crypto = crypto
        self.diagnostics = diagnostics

        let (runtime, hasWrapper) = Self.makeSshRuntime(using: configuration)
        sshRuntime = runtime
        hasBundledWrapper = hasWrapper
        gitRuntime = FfiGitRuntime.withDiagnostics(sink: DiagnosticsPortSinkBridge(diagnostics))

        Self.syncLocalSettings(LocalExecutionSettings(), sshRuntime: sshRuntime, gitRuntime: gitRuntime)
    }

    /// 取得工作区连接，本机仓库由本机执行。
    public func connection(for location: RepositoryLocation) -> RemoteConnection? {
        guard case .remote(let host, let path) = location else {
            return nil
        }

        return connections.withLock { connections in
            if let existing = connections[location] {
                return existing
            }

            let connection = RemoteConnection(host: host, path: path, runtime: self)
            connections[location] = connection
            return connection
        }
    }

    /// 取得用于浏览、扫描或创建仓库的主机连接。
    public func host(_ alias: String) -> RemoteConnection {
        host(alias, configuration: SSHConfiguration())
    }

    /// 服务器测试可为主机连接指定专用认证配置。
    package func host(_ alias: String, configuration: SSHConfiguration) -> RemoteConnection {
        hosts.withLock { hosts in
            let key = Array(alias.utf8)

            if let existing = hosts[key] {
                return existing
            }

            let connection = RemoteConnection(
                host: alias,
                path: "",
                hostScoped: true,
                configuration: configuration,
                runtime: self
            )
            hosts[key] = connection
            return connection
        }
    }

    /// 关闭本引擎的全部服务器会话。多个请求位置可能复用同一条连接，只关闭一次。
    public func close() async {
        let repositories = connections.withLock { connections in
            let values = Dictionary(
                connections.values.map { (ObjectIdentifier($0), $0) },
                uniquingKeysWith: { first, _ in first }
            )
            connections.removeAll()
            return Array(values.values)
        }

        let hostConnections = hosts.withLock { hosts in
            let values = Array(hosts.values)
            hosts.removeAll()
            return values
        }

        for connection in repositories + hostConnections {
            await connection.close()
        }

        await sshRuntime.closeAll()
    }
}

// MARK: - Helpers

extension TransportRuntime {
    /// 用打包包装器资源构造底层 Rust SSH 运行时实例；缺失资源时传入空束并标记缺失。
    private static func makeSshRuntime(
        using configuration: TransportConfiguration
    ) -> (runtime: FfiSshRuntime, hasBundledWrapper: Bool) {
        if let bundled = configuration.bundledWrapper() {
            let bundle = FfiWrapperBundle(filename: bundled.filename, source: bundled.source)
            return (FfiSshRuntime(wrapper: bundle), true)
        }

        let empty = FfiWrapperBundle(filename: "", source: Data())
        return (FfiSshRuntime(wrapper: empty), false)
    }

    /// 将本机执行设置同步到 Rust SSH 与 Git 运行时。
    private static func syncLocalSettings(
        _ settings: LocalExecutionSettings,
        sshRuntime: FfiSshRuntime,
        gitRuntime: FfiGitRuntime
    ) {
        let overrides = settings.sshOverrides
            .sorted { $0.key < $1.key }
            .compactMap { key, value in
                value.map { FfiKeyValue(key: key, value: $0) }
            }

        sshRuntime.setLocalSshOverrides(overrides: overrides)

        let callbackPath = LocalCallbackExecutable.resolve()?.path
        gitRuntime.setLocalSettings(
            settings: settings.toFfiGitSettings(callbackExecutable: callbackPath)
        )
    }
}

// MARK: - TransportConfiguration

/// 连接存续期间需要的配置与资源，独立于登记它的连接池。
package final class TransportConfiguration: Sendable {
    /// 本机执行设置在命令启动时读取。
    package let local = Mutex(LocalExecutionSettings())

    /// 凭据范围随账号与手动关联变化。
    package let scopes = Mutex<[String]>([])

    /// 首次连接远端时读取资源并计算文件名，后续体检与部署复用结果。
    package let wrapper = Mutex<WrapperResourceProvider.Resource??>(nil)

    /// 包装器资源缺失时记下空结果，与已成功加载的资源一样在此运行环境中复用。
    package func bundledWrapper() -> WrapperResourceProvider.Resource? {
        wrapper.withLock { loaded in
            if let loaded {
                return loaded
            }

            let resource = WrapperResourceProvider.load()
            loaded = .some(resource)
            return resource
        }
    }
}
