import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - GitRunner

/// 在仓库所在的位置执行 git：本机直接调用 git，远端经系统 ssh 在对方机器上调用
public struct GitRunner: Sendable {
    /// 每条 git 调用都带上的全局选项
    ///
    /// - `--no-pager`、`color.ui=never`：输出交给程序解析，不要分页，也不要颜色
    /// - `--no-optional-locks`：读状态时不顺手回写 index，免得和终端里、对方机器上 agent 的 git 操作抢锁
    /// - `core.quotepath=off`：中文等非 ASCII 路径原样输出，不转成八进制转义
    /// - `lfs.forceprogress=true`：输出不是终端时 Git LFS 也写出传输进度，检出、拉取与推送的 LFS 进度留在 Activity 里
    static let globalOptions = [
        "--no-pager",
        "--no-optional-locks",
        "-c", "color.ui=never",
        "-c", "core.quotepath=off",
        "-c", "lfs.forceprogress=true",
    ]

    /// 固定错误输出语言，并清除会让 Git 越过 `-C` 访问其它仓库的环境变量。
    private static let environmentOverrides: [String: String?] = [
        "LANG": "en_US.UTF-8",
        "LC_ALL": "en_US.UTF-8",
        "GIT_TERMINAL_PROMPT": "0",
        "GIT_EDITOR": nil,
        "GIT_SEQUENCE_EDITOR": nil,
        "GIT_DIR": nil,
        "GIT_WORK_TREE": nil,
        "GIT_COMMON_DIR": nil,
        "GIT_INDEX_FILE": nil,
        "GIT_OBJECT_DIRECTORY": nil,
        "GIT_ALTERNATE_OBJECT_DIRECTORIES": nil,
        "GIT_NAMESPACE": nil,
        "GIT_PREFIX": nil,
        "GIT_LITERAL_PATHSPECS": nil,
        "GIT_GLOB_PATHSPECS": nil,
        "GIT_NOGLOB_PATHSPECS": nil,
        "GIT_ICASE_PATHSPECS": nil,
    ]

    /// 本执行器发起的回调是否可以询问用户。
    public private(set) var allowsInteraction = true

    /// 此次写操作收集的废纸篓位置与推送结果。派生执行器与原执行器共享连接。
    public private(set) var trashLog: TrashLog?

    /// 此次写操作的推送记录。
    private(set) var pushLog: PushLog?

    /// 仅在组合写操作内有效的仓库写锁。
    private(set) var transaction: RepositoryWriteHandle?

    /// 目标仓库
    public let location: RepositoryLocation

    /// 远端会话由执行器持有，多条命令共享同一主连接。
    public let remote: RemoteConnection?

    /// 本机网络操作的口令输入入口；服务器沿用连接上的回调处理器。
    public var credentialHandler: RemoteCallbackHandler?

    /// 测试注入的固定执行设置；生产命令从所属运行环境取最新设置。
    private let settings: LocalExecutionSettings?

    /// 所属运行环境管理命令队列与跨执行器的缓存。
    let transport: TransportRuntime

    /// 子进程继承的基础环境，测试用它隔离用户的全局 Git 配置；不写入结果或错误。
    private let environment: ProcessEnvironment

    /// 创建在指定仓库上执行 git 的实例
    ///
    /// - Parameter location: 目标仓库
    public init(location: RepositoryLocation, transport: TransportRuntime = TransportRuntime()) {
        self.location = location
        self.transport = transport
        remote = transport.connection(for: location)
        settings = nil
        environment = .inherit
    }

    /// 用隔离环境执行测试，避免读取用户全局 Git 配置；测试可使用临时程序验证启动和取消边界。
    init(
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
    init(
        location: RepositoryLocation,
        settings: LocalExecutionSettings,
        environment: ProcessEnvironment = .inherit,
        transport: TransportRuntime = TransportRuntime()
    ) {
        self.location = location
        self.transport = transport
        remote = transport.connection(for: location)
        self.settings = settings
        self.environment = environment
    }

    /// 在集成测试中沿用专用认证配置对应的已建立连接。
    init(location: RepositoryLocation, remote: RemoteConnection, transport: TransportRuntime = TransportRuntime()) {
        self.transport = transport
        self.location = location
        self.remote = remote
        settings = nil
        environment = .inherit
    }

    /// 按 POSIX shell 的规则给参数加单引号，参数里的单引号写成 `'\''`
    public static func shellQuoted(_ argument: String) -> String {
        "'" + argument.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    /// 执行一条 git 子命令，成功时返回标准输出
    ///
    /// - Parameters:
    ///   - arguments: 子命令及其参数，如 `["status", "--porcelain=v2", "-z"]`
    ///   - input: 写入 git 标准输入的内容，供 `commit -F -` 这类命令使用
    /// - Throws: git 或 ssh 以非零状态退出时抛出 ``GitError``
    public func run(
        _ arguments: [String],
        input: Data? = nil
    ) async throws -> Data {
        // 兼容原有只读取 stdout 的入口；退出码、stderr 与取消由统一执行层处理。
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
        do {
            return try await operation(
                arguments,
                input: input,
                acceptedExitCodes: acceptedExitCodes,
                outputMode: outputMode,
                onOutput: onOutput
            ).value
        } catch let error as GitError {
            let command = GitCommand.command(in: arguments) ?? "git"
            let exitCode = error.exitCode.map(String.init) ?? "-"
            let category = String(describing: error.category)

            // 远端取消同样以 GitError 返回，只作信息记录；其余失败带上退出码与错误类别。
            transport.diagnostics.log(
                category: "GitRunner",
                level: error.isCancelled ? .info : .error,
                message: error.isCancelled ? "Git 子命令已取消" : "Git 子命令失败",
                fields: [
                    DiagnosticEntry("子命令", .public(command)),
                    DiagnosticEntry("退出码", .public(exitCode)),
                    DiagnosticEntry("类别", .public(category)),
                ]
            )

            throw error
        } catch is CancellationError {
            let command = GitCommand.command(in: arguments) ?? "git"
            transport.diagnostics.log(
                category: "GitRunner",
                level: .info,
                message: "Git 子命令在排队或执行中被取消",
                fields: [DiagnosticEntry("子命令", .public(command))]
            )

            // 保留 M1 的取消错误语义，排队取消同样携带原始业务参数。
            throw GitError(
                result: GitCommandResult(
                    arguments: arguments,
                    standardOutput: Data(),
                    standardError: Data(),
                    terminationStatus: nil,
                    isCancelled: true
                ),
                category: .cancelled,
                diagnostic: nil
            )
        }
    }

    /// 每条命令使用相同的操作模型，本机与服务器都能观察开始、输出及结束。
    public func operation(
        _ arguments: [String],
        input: Data? = nil,
        acceptedExitCodes: Set<Int32> = [0],
        outputMode: OutputMode = .buffered,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) -> GitOperation {
        if let remote {
            return remote.operation(
                arguments,
                input: input,
                acceptedExitCodes: acceptedExitCodes,
                outputMode: outputMode,
                allowsInteraction: allowsInteraction,
                transaction: transaction,
                onOutput: onOutput
            )
        }

        return GitOperation { event in
            try await transport.queue.perform(
                at: location,
                writing: !GitCommand.isReadOnly(arguments),
                transaction: transaction
            ) {
                event(.started)

                return try await executeLocally(
                    arguments,
                    input: input,
                    acceptedExitCodes: acceptedExitCodes,
                    outputMode: outputMode
                ) {
                    event(.output($0))
                    onOutput?($0)
                }
            }
        }
    }

    /// 将校验与多条写命令作为一个仓库操作，避免其它窗口在中间插入写入。
    func writeTransaction<T: Sendable>(
        _ action: @Sendable (Self) async throws -> T
    ) async throws -> T {
        if let remote {
            // 已打开过的工作区连接不再重新打开，避免断线状态下静默重连。
            let target =
                if let existing = await remote.repository {
                    existing.location
                } else {
                    try await remote.open().location
                }

            if let transaction, transaction.holds(target) {
                return try await action(self)
            }

            let txID = try await remote.beginWriteTransaction()
            let handle = RepositoryWriteHandle(location: target, remoteTransactionID: txID)

            defer {
                handle.finish()
                remote.endWriteTransaction(txID)
            }

            var scoped = self
            scoped.transaction = handle
            try Task.checkCancellation()
            return try await action(scoped)
        }

        if let transaction, transaction.holds(location) {
            return try await action(self)
        }

        // 只把句柄交给持锁期间的子操作。等候该仓库的其它窗口仍从队列取得写锁。
        let pool = await transport.queue.permits(for: location).write

        return try await pool.withPermit {
            let handle = RepositoryWriteHandle(location: location)
            defer { handle.finish() }

            var scoped = self
            scoped.transaction = handle
            try Task.checkCancellation()
            return try await action(scoped)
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
    var nullDevicePath: String { localNullDevicePath() }

    /// 给同一仓库的一组命令指定交互方式，同时保留连接、凭据与写操作记录。
    public func allowingInteraction(_ allowed: Bool) -> Self {
        var runner = self
        runner.allowsInteraction = allowed
        return runner
    }

    /// 将记录绑定到本次写操作；同时运行的其它操作各自保留自己的记录。
    public func recording(trash: TrashLog? = nil, pushes: PushLog? = nil) -> Self {
        var runner = self
        runner.trashLog = trash
        runner.pushLog = pushes
        return runner
    }

    /// 版本检查在文件系统根目录进行，避免失效的仓库路径掩盖 Git 版本问题。
    ///
    /// - Throws: 所选的 Git 程序不存在或不可执行时抛出 ``RepositoryOpenError/gitUnavailable(path:)``。
    func versionResult() async throws -> GitCommandResult {
        let settings = settings ?? transport.localSettings

        // 先确认程序还在：所选的程序被删除或移动后，报出它的路径，而不是笼统的启动失败。
        guard FileManager.default.isExecutableFile(atPath: settings.gitExecutable) else {
            throw RepositoryOpenError.gitUnavailable(path: settings.gitExecutable)
        }

        let runner = Self(
            location: .local(path: "/"),
            settings: settings,
            environment: environment,
            transport: transport
        )

        return try await runner.execute(["--version"])
    }

    /// 在本机启动 Git；配有口令入口的网络命令经凭据中继执行。
    private func executeLocally(
        _ arguments: [String],
        input: Data?,
        acceptedExitCodes: Set<Int32>,
        outputMode: OutputMode,
        onOutput: @escaping @Sendable (GitOutputEvent) -> Void
    ) async throws -> GitCommandResult {
        let process = localProcess()

        // 网络命令需要 askpass，本机 SSH 解锁后由系统 agent 保留密钥；会生成提交与标签的命令可能经 ssh-keygen 签名，私钥口令同样经中继询问。
        // 添加与更新子模块会克隆或获取子模块仓库，Git LFS 的传输要向 LFS 服务器认证，读取以外的 submodule 与 lfs 子命令同样经中继执行。
        let command = GitCommand.command(in: arguments) ?? ""
        let authenticates =
            ["fetch", "push", "ls-remote", "clone", "commit", "merge", "rebase", "cherry-pick", "revert", "tag"]
                .contains(command)
                || (["submodule", "lfs"].contains(command) && !GitCommand.isReadOnly(arguments))

        if let credentialHandler, authenticates {
            return try await LocalGitAuthentication.execute(
                process,
                location: location,
                arguments: arguments,
                input: input,
                options: ExecutionOptions(
                    acceptedExitCodes: acceptedExitCodes,
                    outputMode: outputMode,
                    allowsInteraction: allowsInteraction
                ),
                credentials: (transport.credentialScopes, credentialHandler),
                onOutput: onOutput
            )
        }

        // 不经中继的命令同样把参数里地址带的口令从输出、结果与错误里替换掉
        let redactor = RemoteOutputRedactor(arguments: arguments, values: { [] }, output: onOutput)
        defer { redactor.finish() }

        do {
            let result = try await CommandExecutor.execute(
                executable: process.executable,
                processArguments: ["-C", location.path] + Self.globalOptions + arguments,
                arguments: arguments,
                environment: process.environment,
                input: input,
                acceptedExitCodes: acceptedExitCodes,
                outputMode: outputMode,
                onOutput: { redactor.receive($0) }
            )
            return redactor.result(result)
        } catch let error as GitError {
            throw GitError(
                result: redactor.result(error.result),
                category: error.category,
                diagnostic: error.diagnostic
            )
        }
    }

    /// 本机这条命令的程序与环境：继承的环境之上依次叠加设置里的变量与 SSH agent，最后固定语言与仓库定位相关的变量。
    private func localProcess() -> (executable: String, environment: ProcessEnvironment) {
        let settings = settings ?? transport.localSettings
        let inheritedPath = ProcessInfo.processInfo.environment["PATH"]

        let environment = environment
            .updating(settings.gitOverrides(inheritedPath: inheritedPath))
            .updating(Self.environmentOverrides)

        return (settings.gitExecutable, environment)
    }
}
