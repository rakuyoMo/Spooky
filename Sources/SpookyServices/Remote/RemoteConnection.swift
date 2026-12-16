import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RemoteConnection

/// 每个服务器工作区或主机的专属 SSH 连接代理，将生命周期、通道调度、体检与回调转发至 Rust 核心。
public actor RemoteConnection {
    /// 前台轮询间隔。
    public static let foregroundPollInterval = Duration.seconds(2)

    /// 后台窗口轮询间隔。
    public static let backgroundPollInterval = Duration.seconds(10)

    /// 重连失败后的重试间隔。
    public static let reconnectInterval = Duration.seconds(5)

    /// 底层跨平台 Rust SSH 连接状态机实例。
    package nonisolated let ffi: FfiSshConnection

    /// 打包资源中是否包含远端包装器脚本；缺失时连接打开须报部署错误。
    package nonisolated let hasBundledWrapper: Bool

    /// 在已有连接上使用最新的执行设置和凭据范围。
    package nonisolated let transportConfiguration: TransportConfiguration

    /// SSH 配置中的主机别名。
    public nonisolated let host: String

    /// 用户指定的绝对路径，体检成功后可由规范连接提供根路径。
    public nonisolated let requestedPath: String

    /// 为 true 时连接整台主机而不是某个工作区：新建、克隆、扫描与目录浏览在仓库存在之前使用。
    public nonisolated let isHostScoped: Bool

    /// 打包资源缺失时本地记录的部署故障。
    private var deploymentFailure: RemoteConnectionError? = nil

    /// 当前连接状态。
    public var state: RemoteConnectionState {
        Self.convert(ffi.state())
    }

    /// 上次连接错误。
    public var failure: RemoteConnectionError? {
        ffi.failure().map(Self.convert) ?? deploymentFailure
    }

    /// 最近一次体检确认的仓库身份。
    public var repository: RemoteRepository? {
        ffi.repository().map(Self.convert)
    }

    /// 写操作断线后取得的核对结果。
    public var recovery: RemoteRecoverySnapshot? {
        ffi.recovery().flatMap(Self.convert)
    }

    /// 最近一次体检读到的 B 端环境，体检失败时同样保留，供界面给出修复方向。
    public var environment: RemoteHostEnvironment? {
        ffi.environment().map(Self.convert)
    }

    /// 最近一次体检找到的 Git 绝对路径，只读命令直接执行它；没有找到绝对路径时为 nil。
    package var gitExecutable: String? {
        ffi.gitExecutable()
    }

    /// 已原子部署或复用的远端包装器路径。
    package var wrapper: String? {
        ffi.wrapperPath()
    }

    /// B 上的 0700 会话目录。
    package var remoteDirectory: String? {
        ffi.remoteDirectory()
    }

    /// 经常驻通道执行完的命令数，测试据此确认命令走了通道。
    package var channelCommands: Int {
        Int(ffi.channelCommands())
    }

    /// 写操作断线或取消未确认时阻止继续写入。
    package var requiresReconciliation: Bool {
        ffi.requiresReconciliation()
    }

    /// 创建会话不产生网络访问，首次 open 或 execute 才建立连接。
    ///
    /// - Parameters:
    ///   - host: 用户 SSH 配置中的主机别名。
    ///   - path: 远端工作区绝对路径。
    ///   - hostScoped: 是否连接整台主机；主机连接不检查工作区，`path` 不使用。
    ///   - configuration: 系统 SSH 参数与隔离测试选项。
    ///   - runtime: 共享传输运行环境；未指定时创建独立运行时以便单测直接使用。
    package init(
        host: String,
        path: String,
        hostScoped: Bool = false,
        configuration: SSHConfiguration = SSHConfiguration(),
        runtime: TransportRuntime? = nil
    ) {
        let resolvedRuntime = runtime ?? TransportRuntime()
        let ffiConfig = configuration.toFfiConfig()

        self.host = host
        requestedPath = path
        isHostScoped = hostScoped
        hasBundledWrapper = resolvedRuntime.hasBundledWrapper
        transportConfiguration = resolvedRuntime.configuration

        if hostScoped {
            ffi = resolvedRuntime.sshRuntime.hostConnection(host: host, config: ffiConfig)
        } else {
            ffi = resolvedRuntime.sshRuntime.connection(host: host, path: path, config: ffiConfig)
        }
    }

    /// 在连接建立前后安装或替换交互回调处理器，由底层立即生效并转发给规范连接。
    public func setCallbackHandler(_ handler: @escaping RemoteCallbackHandler) async {
        ffi.setCallbackHandler(handler: CallbackHandlerBridge(handler: handler))
    }

    /// 每个窗口拥有独立的状态订阅，不互相抢占事件。
    public func states() -> AsyncStream<RemoteConnectionState> {
        let (stream, continuation) = AsyncStream<RemoteConnectionState>.makeStream()
        let observer = StateObserverAdapter { state in
            continuation.yield(state)
        }
        let observerID = ffi.addStateObserver(observer: observer)
        let connection = ffi

        continuation.onTermination = { _ in
            connection.removeStateObserver(id: observerID)
        }

        return stream
    }

    /// 按规定顺序完成 SSH、Git、路径、工作区与状态格式检查，返回规范仓库身份。
    public func open() async throws -> RemoteRepository {
        try requireBundledWrapper()

        do {
            let repo = try await withRustCancellation { token in
                try await self.ffi.open(cancelToken: token)
            }

            return Self.convert(repo)
        } catch {
            throw Self.mapConnectionError(error)
        }
    }

    /// 建立或复用主连接：工作区连接按顺序体检后启动会话，主机连接只体检 Git 与 B 端环境。
    package func connect() async throws {
        try requireBundledWrapper()

        do {
            try await withRustCancellation { token in
                try await self.ffi.connect(cancelToken: token)
            }
        } catch {
            throw Self.mapConnectionError(error)
        }
    }

    /// 主动关闭旧会话并重新建立连接，绝不触碰用户的控制 socket。
    public func reconnect() async throws -> RemoteRepository {
        try requireBundledWrapper()

        do {
            let repo = try await withRustCancellation { token in
                try await self.ffi.reconnect(cancelToken: token)
            }

            return Self.convert(repo)
        } catch {
            throw Self.mapConnectionError(error)
        }
    }

    /// 仓库或应用关闭时优雅关闭连接、尽力关闭远端会话并回收本机资源。
    public func close() async {
        await ffi.close()
    }

    /// 检查当前常驻通道是否仍然活跃可用。
    public func check() async throws {
        do {
            try await ffi.check()
        } catch {
            throw Self.mapConnectionError(error)
        }
    }

    /// 用于断线验收：模拟通道突然断线并转入不可用状态。
    package func interruptMaster() async throws {
        await ffi.interruptTransport()
    }

    /// 开启跨多条写命令的仓库写事务并持有 Rust 串行写锁，返回唯一非零事务标识。
    package func beginWriteTransaction() async throws -> UInt64 {
        try requireBundledWrapper()

        do {
            return try await withRustCancellation { token in
                try await self.ffi.beginWriteTransaction(cancelToken: token)
            }
        } catch {
            throw Self.mapOperationError(error)
        }
    }

    /// 显式结束指定写事务并释放 Rust 仓库写锁。
    package nonisolated func endWriteTransaction(_ txID: UInt64) {
        // swiftformat:disable:next acronyms
        ffi.endWriteTransaction(txId: txID)
    }

    /// 创建可取消、可观察的远端操作；未知命令按写操作处理。
    public nonisolated func operation(
        _ arguments: [String],
        input: Data? = nil,
        acceptedExitCodes: Set<Int32> = [0],
        outputMode: OutputMode = .buffered,
        allowsInteraction: Bool = true,
        transaction: RepositoryWriteHandle? = nil,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) -> GitOperation {
        let options = ExecutionOptions(
            acceptedExitCodes: acceptedExitCodes,
            outputMode: outputMode,
            allowsInteraction: allowsInteraction
        )

        return GitOperation { event in
            try await self.executeGitOperation(
                arguments: arguments,
                input: input,
                options: options,
                transaction: transaction,
                event: event,
                onOutput: onOutput
            )
        }
    }

    /// 与本机相同的完整命令结果接口，等待任务的取消传播至操作对象。
    public func execute(
        _ arguments: [String],
        input: Data? = nil,
        acceptedExitCodes: Set<Int32> = [0],
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> GitCommandResult {
        try await operation(
            arguments,
            input: input,
            acceptedExitCodes: acceptedExitCodes,
            onOutput: onOutput
        ).value
    }

    /// 经包装器在独立进程组里执行原始远端命令，供废纸篓、移除目录及测试调用。
    package func runOperation(
        _ command: [String],
        arguments: [String],
        input: Data? = nil,
        inputFile: URL? = nil,
        acceptedExitCodes: Set<Int32> = [0],
        outputMode: OutputMode = .buffered,
        allowsInteraction: Bool = true,
        writing: Bool,
        onOutput: @escaping @Sendable (GitOutputEvent) -> Void
    ) async throws -> GitCommandResult {
        try requireBundledWrapper()

        let stdin = Self.makeProcessStdin(input: input, inputFile: inputFile)
        let sink = Self.makeOutputSink(onOutput: onOutput)

        do {
            let result = try await withRustCancellation { token in
                try await self.ffi.executeRawOperation(
                    command: command,
                    arguments: arguments,
                    stdin: stdin,
                    acceptedExitCodes: acceptedExitCodes.sorted(),
                    outputMode: outputMode == .streamed ? .streamed : .buffered,
                    allowsInteraction: allowsInteraction,
                    writing: writing,

                    // swiftformat:disable:next acronyms
                    transactionId: nil,
                    acquireQuota: true,
                    sink: sink,
                    cancelToken: token
                )
            }

            return Self.convert(result)
        } catch {
            throw Self.mapOperationError(error)
        }
    }

    /// 确认打包的包装器资源可用，缺失时记录并返回部署错误。
    package func requireBundledWrapper() throws {
        guard hasBundledWrapper else {
            let error = RemoteConnectionError(.deployment)
            deploymentFailure = error
            throw error
        }

        deploymentFailure = nil
    }
}

// MARK: - Helpers

extension RemoteConnection {
    /// 构造向 ``GitOperation`` 事件流和可选增量回调分发的 FFI 事件接收端。
    package nonisolated static func makeOperationSink(
        event: @escaping @Sendable (GitOperationEvent) -> Void,
        onOutput: (@Sendable (GitOutputEvent) -> Void)?
    ) -> OperationSinkAdapter {
        OperationSinkAdapter { ffiEvent in
            switch ffiEvent {
            case .started:
                event(.started)

            case .stdout(let data):
                let chunk = GitOutputEvent.standardOutput(data)
                event(.output(chunk))
                onOutput?(chunk)

            case .stderr(let data):
                let chunk = GitOutputEvent.standardError(data)
                event(.output(chunk))
                onOutput?(chunk)
            }
        }
    }

    /// 构造仅向 ``GitOutputEvent`` 回调转发字节分片的 FFI 事件接收端。
    private nonisolated static func makeOutputSink(
        onOutput: @escaping @Sendable (GitOutputEvent) -> Void
    ) -> OperationSinkAdapter {
        OperationSinkAdapter { ffiEvent in
            switch ffiEvent {
            case .started:
                break

            case .stdout(let data):
                onOutput(.standardOutput(data))

            case .stderr(let data):
                onOutput(.standardError(data))
            }
        }
    }

    /// 转发已连接的远端 Git 执行请求给 Rust `FfiSshConnection` 并映射结果与错误。
    private func executeGitOperation(
        arguments: [String],
        input: Data?,
        options: ExecutionOptions,
        transaction: RepositoryWriteHandle?,
        event: @escaping @Sendable (GitOperationEvent) -> Void,
        onOutput: (@Sendable (GitOutputEvent) -> Void)?
    ) async throws -> GitCommandResult {
        try requireBundledWrapper()

        let stdin = Self.makeProcessStdin(input: input, inputFile: nil)
        let writing = !GitCommand.isReadOnly(arguments)
        let transactionID = transaction?.remoteTransactionID
        let outputMode: FfiOutputMode = options.outputMode == .streamed ? .streamed : .buffered
        let sink = Self.makeOperationSink(event: event, onOutput: onOutput)

        do {
            let result = try await withRustCancellation { token in
                try await self.ffi.executeGit(
                    arguments: arguments,
                    stdin: stdin,
                    acceptedExitCodes: options.acceptedExitCodes.sorted(),
                    outputMode: outputMode,
                    allowsInteraction: options.allowsInteraction,
                    writing: writing,

                    // swiftformat:disable:next acronyms
                    transactionId: transactionID,
                    sink: sink,
                    cancelToken: token
                )
            }

            return Self.convert(result)
        } catch {
            throw Self.mapOperationError(error)
        }
    }
}
