import Foundation
import SpookyDomain

// MARK: - HostCommand

/// 在主机上执行的命令：仓库还不存在时没有工作区，命令不带 `-C`，路径都作为参数传入。
enum HostCommand: Sendable {
    /// Git 子命令及参数，执行时带上全局选项与回调配置。
    case git([String])

    /// 其它程序，第一个元素是可执行文件的绝对路径。
    case program([String])

    /// 记进结果与错误的业务参数。
    var arguments: [String] {
        switch self {
        case .git(let arguments), .program(let arguments): arguments
        }
    }
}

// MARK: - Host

extension RemoteConnection {
    /// 建立主机连接并返回体检读到的 B 端环境，其中有 B 上用户的主目录；已连接时直接返回。
    ///
    /// 凭据与口令请求经 ``setCallbackHandler(_:)`` 安装的处理器回到 A，处理器要在第一次连接前安装。
    public func connectHost() async throws -> RemoteHostEnvironment {
        try await connect()

        guard let environment else { throw RemoteConnectionError(.unavailable) }
        return environment
    }

    /// 建立可取消、可观察的主机操作；取消经包装器按操作标识终止 B 上的进程组。
    ///
    /// - Parameters:
    ///   - command: 要执行的命令。
    ///   - path: 命令作用的 B 上路径，按它占用写槽，同一路径上的写入串行。
    ///   - writing: 是否为写入。
    ///   - acceptedExitCodes: 视为成功的退出码。
    ///   - onOutput: 流式输出，块边界不代表行或字符边界。
    nonisolated func hostOperation(
        _ command: HostCommand,
        at path: String,
        writing: Bool,
        acceptedExitCodes: Set<Int32> = [0],
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) -> GitOperation {
        GitOperation { event in
            try await self.runOnHost(
                command,
                at: path,
                writing: writing,
                acceptedExitCodes: acceptedExitCodes
            ) {
                event($0)
                if case .output(let output) = $0 { onOutput?(output) }
            }
        }
    }

    /// 先确认主机连接，再按目标路径占用主机槽与写槽，最后交给包装器执行。
    func runOnHost(
        _ command: HostCommand,
        at path: String,
        writing: Bool,
        acceptedExitCodes: Set<Int32>,
        event: @escaping @Sendable (GitOperationEvent) -> Void
    ) async throws -> GitCommandResult {
        _ = try await connectHost()
        let location = RepositoryLocation.remote(host: host, path: path)

        return try await queue.perform(at: location, writing: writing) {
            try await self.runHostConnected(command, acceptedExitCodes: acceptedExitCodes, event: event)
        }
    }

    /// 获得执行槽后再次确认主连接，排队期间的断线不能被忽略。
    ///
    /// 主机级命令没有可核对的仓库：断线或取消未确认时只如实报告，不阻止之后的写入。
    private func runHostConnected(
        _ command: HostCommand,
        acceptedExitCodes: Set<Int32>,
        event: @escaping @Sendable (GitOperationEvent) -> Void
    ) async throws -> GitCommandResult {
        guard state == .connected, let wrapper else { throw failure ?? RemoteConnectionError(.unavailable) }

        try await check()
        event(.started)

        let full: [String] =
            switch command {
            case .git(let arguments):
                [Self.gitCommand(for: arguments, executable: gitExecutable)]
                    + GitRunner.globalOptions
                    + Self.callbackOptions(wrapper: wrapper, scopes: transportConfiguration.scopes.withLock { $0 })
                    + arguments

            case .program(let program):
                program
            }

        return try await runOperation(
            full,
            arguments: command.arguments,
            acceptedExitCodes: acceptedExitCodes,
            writing: false,
            onOutput: { event(.output($0)) }
        )
    }
}
