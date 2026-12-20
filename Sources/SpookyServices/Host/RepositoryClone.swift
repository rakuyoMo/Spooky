import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - CloneOptions

/// 克隆的选项。
public struct CloneOptions: Sendable, Hashable {
    /// 同时克隆并检出全部子模块（`--recurse-submodules`）。
    public var recurseSubmodules: Bool

    /// 要求目标机器上的 Git LFS 已安装并启用：LFS 文件由 Git 的 LFS 过滤器在检出时下载，不可用时在克隆前失败。
    public var lfs: Bool

    /// 转换为 Rust FFI 克隆选项记录。
    var ffiValue: FfiCloneOptions {
        FfiCloneOptions(recurseSubmodules: recurseSubmodules, lfs: lfs)
    }

    /// 创建克隆选项，默认两项都不选。
    public init(recurseSubmodules: Bool = false, lfs: Bool = false) {
        self.recurseSubmodules = recurseSubmodules
        self.lfs = lfs
    }
}

// MARK: - SVNCloneLayout + FFI

extension SVNCloneLayout {
    /// 转换为 Rust FFI SVN 克隆布局枚举。
    var ffiValue: FfiSvnCloneLayout {
        switch self {
        case .single:
            .single

        case .standard:
            .standard

        case .custom(let trunk, let branches, let tags):
            .custom(trunk: trunk, branches: branches, tags: tags)
        }
    }
}

// MARK: - RepositoryClone

/// 一次克隆：远端地址、目标位置与选项；重试就是对同一个值再调用一次 ``start(transport:credentialHandler:onProgress:)``。
///
/// 克隆编排、进度解析、LFS 校验与本机 `git-svn` 原子克隆均委托给 Rust 核心；本机目标在 A 上克隆，服务器目标在 B 上克隆。
public struct RepositoryClone: Sendable, Hashable {
    /// 远端仓库地址，原样交给 Git。
    public let url: String

    /// 克隆到的位置：本机或服务器上的绝对路径，目录不存在或为空。
    public let destination: RepositoryLocation

    /// 克隆选项。
    public let options: CloneOptions

    /// SVN 导入布局；Git 克隆沿用原有选项。
    public let svnLayout: SVNCloneLayout?

    /// 创建克隆请求，不访问磁盘或网络。
    public init(
        url: String,
        destination: RepositoryLocation,
        options: CloneOptions = CloneOptions(),
        svnLayout: SVNCloneLayout? = nil
    ) {
        self.url = url
        self.destination = destination
        self.options = options
        self.svnLayout = svnLayout
    }

    /// 地址里的仓库名，克隆的目标目录默认以它命名：去掉协议、结尾的 `/` 与 `.git`，取最后一个 `/` 或 `:` 之后的部分。
    ///
    /// 与 Git 在没有给出目标目录时的取名一致，如 `git@host:team/app.git` 与 `https://host/team/app/` 都取 `app`；取不出时为 nil。
    public static func directoryName(for url: String) -> String? {
        // swiftformat:disable:next acronyms
        hostCloneDirectoryNameForUrl(url: url)
    }

    /// 发起克隆，返回可取消、可观察的操作；取消不算失败，也不会自动重试。
    ///
    /// 执行 `git clone --progress [--recurse-submodules] -- <地址> <目标>`。失败时 ``GitError`` 保留 Git 的原始输出与错误类别；
    /// 取消时本机终止进程组，服务器经包装器按操作标识终止 B 上的进程组。
    ///
    /// - Parameters:
    ///   - transport: 共享运行环境。
    ///   - credentialHandler: 用户名、密码与 SSH 私钥口令的询问入口；服务器目标装到主机连接上，之后的主机操作共用。
    ///   - onProgress: 从 stderr 解析出的进度，每个数据块最多回调一次。
    public func start(
        transport: TransportRuntime = TransportRuntime(),
        credentialHandler: RemoteCallbackHandler? = nil,
        onProgress: (@Sendable (CloneProgress) -> Void)? = nil
    ) -> GitOperation {
        start(transport: transport, credentialHandler: credentialHandler, onProgress: onProgress) {
            GitRunner(location: $0, transport: transport)
        }
    }

    /// 与公开的 ``start(transport:credentialHandler:onProgress:)`` 相同，本机克隆经指定方式创建执行器，测试据此隔离用户的 Git 配置。
    package func start(
        transport: TransportRuntime = TransportRuntime(),
        credentialHandler: RemoteCallbackHandler?,
        onProgress: (@Sendable (CloneProgress) -> Void)?,
        localRunner: @escaping @Sendable (RepositoryLocation) -> GitRunner
    ) -> GitOperation {
        GitOperation { event in
            try await executeClone(
                transport: transport,
                credentialHandler: credentialHandler,
                onProgress: onProgress,
                localRunner: localRunner,
                event: event
            )
        }
    }

    /// 在目标所在的机器上确认地址能连上并通过认证：列一次远端分支，凭据经回调询问；服务器目标在 B 上连接。
    ///
    /// - Parameters:
    ///   - transport: 共享运行环境。
    ///   - credentialHandler: 用户名、密码与 SSH 私钥口令的询问入口；服务器目标装到主机连接上。
    public func checkConnection(
        transport: TransportRuntime = TransportRuntime(),
        credentialHandler: RemoteCallbackHandler? = nil
    ) async throws {
        try await checkConnection(transport: transport, credentialHandler: credentialHandler) {
            GitRunner(location: $0, transport: transport)
        }
    }

    /// 与公开的 ``checkConnection(transport:credentialHandler:)`` 相同，本机检查经指定方式创建执行器，测试据此隔离用户的 Git 配置。
    package func checkConnection(
        transport: TransportRuntime = TransportRuntime(),
        credentialHandler: RemoteCallbackHandler?,
        localRunner: (RepositoryLocation) -> GitRunner
    ) async throws {
        do {
            if let host = destination.host {
                let connection = transport.host(host)
                try await connection.requireBundledWrapper()

                if let credentialHandler {
                    await connection.setCallbackHandler(credentialHandler)
                }

                let ffiConnection = connection.ffi

                try await withRustCancellation { token in
                    try await hostCheckCloneConnectionRemote(
                        connection: ffiConnection,
                        url: url,
                        destinationPath: destination.path,
                        cancelToken: token
                    )
                }
            } else {
                var runner = localRunner(.local(path: destination.path))
                runner.credentialHandler = credentialHandler
                let ffiRunner = runner.ffi

                try await withRustCancellation { token in
                    try await hostCheckCloneConnectionLocal(
                        runner: ffiRunner,
                        url: url,
                        destinationPath: destination.path,
                        cancelToken: token
                    )
                }
            }
        } catch {
            throw RustErrorMapping.mapHostOperationError(error)
        }
    }
}

// MARK: - Private

extension RepositoryClone {
    /// 经 Rust 核心在本机或远端主机执行克隆，并转发事件流、进度与语义化错误。
    private func executeClone(
        transport: TransportRuntime,
        credentialHandler: RemoteCallbackHandler?,
        onProgress: (@Sendable (CloneProgress) -> Void)?,
        localRunner: @Sendable (RepositoryLocation) -> GitRunner,
        event: @escaping @Sendable (GitOperationEvent) -> Void
    ) async throws -> GitCommandResult {
        let ffiOptions = options.ffiValue
        let ffiLayout = svnLayout?.ffiValue
        let sink = CloneOperationSinkAdapter(event: event, onProgress: onProgress)

        do {
            let result: FfiGitCommandResult

            if let host = destination.host {
                let connection = transport.host(host)
                try await connection.requireBundledWrapper()

                if let credentialHandler {
                    await connection.setCallbackHandler(credentialHandler)
                }

                let ffiConnection = connection.ffi

                result = try await withRustCancellation { token in
                    try await hostCloneRemote(
                        connection: ffiConnection,
                        url: url,
                        destinationPath: destination.path,
                        options: ffiOptions,
                        svnLayout: ffiLayout,
                        sink: sink,
                        cancelToken: token
                    )
                }
            } else {
                var runner = localRunner(.local(path: destination.path))
                runner.credentialHandler = credentialHandler
                let ffiRunner = runner.ffi

                result = try await withRustCancellation { token in
                    try await hostCloneLocal(
                        runner: ffiRunner,
                        url: url,
                        destinationPath: destination.path,
                        options: ffiOptions,
                        svnLayout: ffiLayout,
                        sink: sink,
                        cancelToken: token
                    )
                }
            }

            return GitCommandResult(ffiResult: result)
        } catch {
            throw RustErrorMapping.mapHostOperationError(error)
        }
    }
}

// MARK: - CloneOperationSinkAdapter

/// 将 Rust ``FfiCloneOperationSink`` 事件与进度回调转发给 ``GitOperation`` 事件流及宿主进度闭包。
private final class CloneOperationSinkAdapter: FfiCloneOperationSink {
    /// 转发给操作流的状态或输出回调。
    private let event: @Sendable (GitOperationEvent) -> Void

    /// 可选的克隆进度回调。
    private let onProgress: (@Sendable (CloneProgress) -> Void)?

    /// 使用操作事件回调与进度回调构造适配器。
    init(
        event: @escaping @Sendable (GitOperationEvent) -> Void,
        onProgress: (@Sendable (CloneProgress) -> Void)?
    ) {
        self.event = event
        self.onProgress = onProgress
    }

    /// 接收 Rust FFI 执行事件并分发为领域事件。
    func onEvent(event ffiEvent: FfiGitOperationEvent) {
        switch ffiEvent {
        case .started:
            event(.started)

        case .stdout(let data):
            event(.output(.standardOutput(data)))

        case .stderr(let data):
            event(.output(.standardError(data)))
        }
    }

    /// 接收 Rust 侧解析出的克隆进度并转换为领域模型。
    func onProgress(progress: FfiCloneProgress) {
        onProgress?(CloneProgress(ffi: progress))
    }
}
