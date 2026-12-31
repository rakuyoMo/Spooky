import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - GitRunner

/// 在仓库所在的位置执行 git：本机与服务器命令均经 Rust `FfiGitRunner` 执行与队列调度。
public struct GitRunner: Sendable {
    /// 本执行器发起的回调是否可以询问用户。
    public private(set) var allowsInteraction = true

    /// 此次写操作收集的废纸篓位置与推送结果。派生执行器与原执行器共享连接。
    public private(set) var trashLog: TrashLog?

    /// 此次写操作的推送记录。
    package private(set) var pushLog: PushLog?

    /// 仅在组合写操作内有效的仓库写锁。
    package private(set) var transaction: RepositoryWriteHandle?

    /// 目标仓库。
    public let location: RepositoryLocation

    /// 远端会话由执行器持有，多条命令共享同一主连接。
    public let remote: RemoteConnection?

    /// 本机网络操作的口令输入入口；服务器沿用连接上的回调处理器。
    public var credentialHandler: RemoteCallbackHandler? {
        didSet {
            let bridge = credentialHandler.map { CallbackHandlerBridge(handler: $0) }
            ffi = ffi.withCredentialHandler(handler: bridge)
        }
    }

    /// 所属运行环境管理命令队列与跨执行器的缓存。
    package let transport: TransportRuntime

    /// 测试注入的固定执行设置；生产命令从所属运行环境取最新设置。
    package let settings: LocalExecutionSettings?

    /// 子进程继承的基础环境，测试用它隔离用户的全局 Git 配置；不写入结果或错误。
    package let environment: ProcessEnvironment

    /// 底层跨平台 Rust FFI Git 执行器。
    package private(set) var ffi: FfiGitRunner

    /// 创建在指定仓库上执行 git 的实例。
    ///
    /// - Parameters:
    ///   - location: 目标仓库。
    ///   - transport: 共享运行环境。
    public init(location: RepositoryLocation, transport: TransportRuntime = TransportRuntime()) {
        self.location = location
        self.transport = transport

        let resolvedRemote = transport.connection(for: location)
        remote = resolvedRemote
        settings = nil
        environment = .inherit

        if let resolvedRemote {
            ffi = transport.gitRuntime.newRemoteRunner(
                host: resolvedRemote.host,
                path: location.path,
                remote: resolvedRemote.ffi
            )
        } else {
            ffi = transport.gitRuntime.newLocalRunner(
                path: location.path,
                baseEnvironment: environment.toFfiEnvironment(),
                fixedSettings: nil
            )
        }
    }

    /// 用隔离环境执行测试，避免读取用户全局 Git 配置；测试可使用临时程序验证启动和取消边界。
    package init(
        location: RepositoryLocation,
        executablePath: String = "/usr/bin/git",
        environment: ProcessEnvironment,
        transport: TransportRuntime = TransportRuntime()
    ) {
        self.init(
            location: location,
            settings: LocalExecutionSettings(gitExecutable: executablePath),
            environment: environment,
            transport: transport
        )
    }

    /// 用固定的设置执行测试，验证所选程序与环境变量的覆盖顺序，不读写全局设置。
    package init(
        location: RepositoryLocation,
        settings: LocalExecutionSettings,
        environment: ProcessEnvironment = .inherit,
        transport: TransportRuntime = TransportRuntime()
    ) {
        self.location = location
        self.transport = transport

        let resolvedRemote = transport.connection(for: location)
        remote = resolvedRemote
        self.settings = settings
        self.environment = environment

        if let resolvedRemote {
            ffi = transport.gitRuntime.newRemoteRunner(
                host: resolvedRemote.host,
                path: location.path,
                remote: resolvedRemote.ffi
            )
        } else {
            let callbackPath = LocalCallbackExecutable.resolve()?.path

            ffi = transport.gitRuntime.newLocalRunner(
                path: location.path,
                baseEnvironment: environment.toFfiEnvironment(),
                fixedSettings: settings.toFfiGitSettings(callbackExecutable: callbackPath)
            )
        }
    }

    /// 在集成测试中沿用专用认证配置对应的已建立连接。
    package init(
        location: RepositoryLocation,
        remote: RemoteConnection,
        transport: TransportRuntime = TransportRuntime()
    ) {
        self.transport = transport
        self.location = location
        self.remote = remote
        settings = nil
        environment = .inherit

        ffi = transport.gitRuntime.newRemoteRunner(
            host: remote.host,
            path: location.path,
            remote: remote.ffi
        )
    }

    /// 按 POSIX shell 的规则给参数加单引号，参数里的单引号写成 `'\''`。
    public static func shellQuoted(_ argument: String) -> String {
        sshPosixShellQuote(arg: argument)
    }

    /// 执行一条 git 子命令，成功时返回标准输出。
    ///
    /// - Parameters:
    ///   - arguments: 子命令及其参数，如 `["status", "--porcelain=v2", "-z"]`。
    ///   - input: 写入 git 标准输入的内容，供 `commit -F -` 这类命令使用。
    /// - Throws: git 或 ssh 以非零状态退出时抛出 ``GitError``。
    public func run(
        _ arguments: [String],
        input: Data? = nil
    ) async throws -> Data {
        try await execute(arguments, input: input).standardOutput
    }

    /// 执行 Git 并返回完整结果；取消持有本次调用的 Task 即可终止本机子进程。
    ///
    /// 输出回调接收原始数据块，调用方自行处理跨块文本；可接受退出码由具体命令声明。
    public func execute(
        _ arguments: [String],
        input: Data? = nil,
        acceptedExitCodes: Set<Int32> = [0],
        outputMode: OutputMode = .buffered,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> GitCommandResult {
        try await operation(
            arguments,
            input: input,
            acceptedExitCodes: acceptedExitCodes,
            outputMode: outputMode,
            onOutput: onOutput
        ).value
    }

    /// 每条命令使用相同的操作模型，本机与服务器都能观察开始、输出及结束。
    public func operation(
        _ arguments: [String],
        input: Data? = nil,
        acceptedExitCodes: Set<Int32> = [0],
        outputMode: OutputMode = .buffered,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) -> GitOperation {
        let options = FfiGitExecutionOptions(
            acceptedExitCodes: acceptedExitCodes.sorted(),
            outputMode: outputMode == .streamed ? .streamed : .buffered,
            allowsInteraction: allowsInteraction
        )

        return GitOperation { event in
            try await remote?.requireBundledWrapper()

            let sink = GitOperationSinkAdapter(event: event, onOutput: onOutput)

            do {
                let result = try await withRustCancellation { token in
                    try await ffi.execute(
                        arguments: arguments,
                        input: input,
                        options: options,
                        sink: sink,
                        cancelToken: token
                    )
                }

                return GitCommandResult(ffiResult: result)
            } catch {
                throw RustErrorMapping.mapGitExecutionError(error)
            }
        }
    }

    /// 将校验与多条写命令作为一个仓库操作，避免其它窗口在中间插入写入。
    package func writeTransaction<T: Sendable>(
        _ action: @Sendable (Self) async throws -> T
    ) async throws -> T {
        try await remote?.requireBundledWrapper()

        let tx: FfiGitWriteTransaction

        do {
            tx = try await withRustCancellation { token in
                try await ffi.beginWriteTransaction(cancelToken: token)
            }
        } catch {
            throw RustErrorMapping.mapGitExecutionError(error)
        }

        let targetLocation: RepositoryLocation =
            if let remote, let canonical = await remote.repository?.location {
                canonical
            } else {
                location
            }

        let handle = RepositoryWriteHandle(
            location: targetLocation,

            // swiftformat:disable:next acronyms
            remoteTransactionID: tx.remoteTransactionId()
        )

        defer {
            handle.finish()
            tx.finish()
        }

        var scoped = self
        scoped.ffi = tx.runner()
        scoped.transaction = handle

        try Task.checkCancellation()
        return try await action(scoped)
    }

    /// 执行输出完全由参数中对象哈希决定的只读查询；成功结果按仓库缓存，失败与取消不缓存。
    package func immutableRun(_ arguments: [String], input: Data? = nil) async throws -> Data {
        try await remote?.requireBundledWrapper()

        do {
            return try await withRustCancellation { token in
                try await ffi.immutableRun(
                    arguments: arguments,
                    input: input,
                    cancelToken: token
                )
            }
        } catch {
            throw RustErrorMapping.mapGitExecutionError(error)
        }
    }

    /// 把只读命令的标准输出边读边写进本机文件，不整份留在内存里；失败或取消时删除写了一半的文件。
    package func stream(_ arguments: [String], to destination: URL) async throws {
        try await remote?.requireBundledWrapper()

        do {
            try await withRustCancellation { token in
                try await ffi.streamToFile(
                    arguments: arguments,
                    destinationPath: destination.path,
                    cancelToken: token
                )
            }
        } catch {
            throw RustErrorMapping.mapGitExecutionError(error)
        }
    }
}

// MARK: GitTransportPort

extension GitRunner: GitTransportPort {
    /// 用传入的选项选择当前运行环境的本机或 SSH 执行路径。
    package func execute(
        _ arguments: [String],
        input: Data?,
        options: ExecutionOptions,
        onOutput: (@Sendable (GitOutputEvent) -> Void)?
    ) async throws -> GitCommandResult {
        try await allowingInteraction(options.allowsInteraction).execute(
            arguments,
            input: input,
            acceptedExitCodes: options.acceptedExitCodes,
            outputMode: options.outputMode,
            onOutput: onOutput
        )
    }
}

// MARK: - Execution Configuration

extension GitRunner {
    /// 当前 Git 执行环境中的空设备。
    package var nullDevicePath: String {
        localNullDevicePath()
    }

    /// 给同一仓库的一组命令指定交互方式，同时保留连接、凭据与写操作记录。
    public func allowingInteraction(_ allowed: Bool) -> Self {
        var runner = self
        runner.allowsInteraction = allowed
        runner.ffi = ffi.allowingInteraction(allowed: allowed)
        return runner
    }

    /// 将记录绑定到本次写操作；同时运行的其它操作各自保留自己的记录。
    public func recording(trash: TrashLog? = nil, pushes: PushLog? = nil) -> Self {
        var runner = self
        runner.trashLog = trash ?? trashLog
        runner.pushLog = pushes ?? pushLog
        runner.ffi = ffi.recording(trash: trash?.ffi, pushes: pushes?.ffi)
        return runner
    }
}

// MARK: - GitOperationSinkAdapter

/// 将 Rust `FfiGitOperationSink` 事件转发至 ``GitOperation`` 事件流及可选输出回调。
final class GitOperationSinkAdapter: FfiGitOperationSink {
    /// 转发给操作流的状态或输出回调。
    private let event: @Sendable (GitOperationEvent) -> Void

    /// 可选的调用方增量输出回调。
    private let onOutput: (@Sendable (GitOutputEvent) -> Void)?

    /// 使用事件流与增量输出回调初始化适配器。
    init(
        event: @escaping @Sendable (GitOperationEvent) -> Void,
        onOutput: (@Sendable (GitOutputEvent) -> Void)?
    ) {
        self.event = event
        self.onOutput = onOutput
    }

    /// 接收 Rust FFI 执行事件并分发为领域事件。
    func onEvent(event ffiEvent: FfiGitOperationEvent) {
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

// MARK: - Blob Reading & Diff Syntax

extension GitRunner {
    /// 直接经 Rust 核心与不可变缓存按双侧完整 Blob 哈希批量读取并并行着色；
    /// 禁用、纯文本、超限或非 Blob 对象正常返回 `nil`；非法或缩写哈希、对象缺失、Git / SSH 失败或取消时抛出对应错误。
    ///
    /// - Parameters:
    ///   - oldObjectID: 旧版完整 Blob 对象哈希；新增文件时为空。
    ///   - oldPath: 旧版文件路径。
    ///   - newObjectID: 新版完整 Blob 对象哈希；删除文件时为空。
    ///   - newPath: 新版文件路径。
    ///   - scope: 可选视图作用域，同作用域新请求会非阻塞抢占旧任务。
    ///   - syntaxEnabled: 语法着色总开关。
    ///   - diffSyntaxEnabled: Diff 语法着色子开关。
    ///   - warningBytes: 单侧允许着色的最大字节上限。
    ///   - coordinator: 执行着色的协调器；默认复用进程级共享实例与缓存。
    public func highlightDiffBlobs(
        oldObjectID: String?,
        oldPath: String,
        newObjectID: String?,
        newPath: String,
        scope: String? = nil,
        syntaxEnabled: Bool = true,
        diffSyntaxEnabled: Bool = true,
        warningBytes: Int,
        coordinator: SyntaxHighlightCoordinator = .shared
    ) async throws -> (old: [[SyntaxSpan]], new: [[SyntaxSpan]])? {
        try Task.checkCancellation()
        try await remote?.requireBundledWrapper()

        let request = FfiGitDiffBlobsRequest(
            scope: scope,
            oldOid: oldObjectID,
            oldPath: oldPath,
            newOid: newObjectID,
            newPath: newPath,
            syntaxEnabled: syntaxEnabled,
            diffSyntaxEnabled: diffSyntaxEnabled,
            warningBytes: UInt64(max(0, warningBytes))
        )

        let ffiRunner = ffi
        let ffiCoordinator = coordinator.ffiCoordinator
        let result: FfiDiffSyntaxHighlightResult?

        do {
            // 经 `withRustCancellation` 透传取消并等待底层子进程清理完毕后再返回。
            result = try await withRustCancellation { token in
                try await ffiCoordinator.highlightDiffBlobs(
                    runner: ffiRunner,
                    request: request,
                    cancel: token
                )
            }
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }

        try Task.checkCancellation()

        guard let result else {
            return nil
        }

        return (
            old: SyntaxSpan.decodeLines(from: result.oldSpansBlob),
            new: SyntaxSpan.decodeLines(from: result.newSpansBlob)
        )
    }

    /// 按完整对象哈希读取不可变 Blob 原始内容；复用运行时不可变缓存并禁用交互提示。
    ///
    /// - Parameter objectID: 完整的 40 位（SHA-1）或 64 位（SHA-256）小写十六进制对象哈希。
    /// - Throws: 对象哈希非法或缩写时抛出 ``RepositoryReadError/invalidQuery``，Git 或 SSH 失败时抛出 ``GitError``。
    public func readBlob(objectID: String) async throws -> Data {
        guard GitObjectID.isFull(objectID) else {
            throw RepositoryReadError.invalidQuery
        }

        return try await allowingInteraction(false).immutableRun(["cat-file", "blob", objectID])
    }
}
