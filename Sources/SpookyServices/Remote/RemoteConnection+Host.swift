import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HostCommand

/// 在主机上执行的命令：仓库还不存在时没有工作区，命令不带 `-C`，路径都作为参数传入。
package enum HostCommand: Sendable {
    /// Git 子命令及参数，执行时带上全局选项与回调配置。
    case git([String])

    /// 其它程序，第一个元素是可执行文件的绝对路径。
    case program([String])

    /// 记进结果与错误的业务参数。
    package var arguments: [String] {
        switch self {
        case .git(let arguments), .program(let arguments):
            arguments
        }
    }

    /// 转换为 Rust FFI 主机命令描述。
    package var ffiCommand: FfiSshHostCommand {
        switch self {
        case .git(let arguments):
            .git(arguments: arguments)

        case .program(let arguments):
            .program(arguments: arguments)
        }
    }
}

// MARK: - Host

extension RemoteConnection {
    /// 建立主机连接并返回体检读到的 B 端环境，其中有 B 上用户的主目录；已连接时直接返回。
    ///
    /// 凭据与口令请求经 ``setCallbackHandler(_:)`` 安装的处理器回到 A，处理器要在第一次连接前安装。
    public func connectHost() async throws -> RemoteHostEnvironment {
        try requireBundledWrapper()

        do {
            let env = try await withRustCancellation { token in
                try await self.ffi.connectHost(cancelToken: token)
            }

            return Self.convert(env)
        } catch {
            throw Self.mapConnectionError(error)
        }
    }

    /// 建立可取消、可观察的主机操作；取消经包装器按操作标识终止 B 上的进程组。
    ///
    /// - Parameters:
    ///   - command: 要执行的命令。
    ///   - path: 命令作用的 B 上路径，按它占用写槽，同一路径上的写入串行。
    ///   - writing: 是否为写入。
    ///   - acceptedExitCodes: 视为成功的退出码。
    ///   - onOutput: 流式输出，块边界不代表行或字符边界。
    package nonisolated func hostOperation(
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

                if case .output(let output) = $0 {
                    onOutput?(output)
                }
            }
        }
    }

    /// 通过底层 Rust 主机连接针对指定远端路径执行命令并实时分发操作事件。
    package func runOnHost(
        _ command: HostCommand,
        at path: String,
        writing: Bool,
        acceptedExitCodes: Set<Int32>,
        event: @escaping @Sendable (GitOperationEvent) -> Void
    ) async throws -> GitCommandResult {
        try requireBundledWrapper()

        let ffiCommand = command.ffiCommand
        let exitCodes = acceptedExitCodes.sorted()
        let sink = Self.makeOperationSink(event: event, onOutput: nil)

        do {
            let result = try await withRustCancellation { token in
                try await self.ffi.executeHost(
                    command: ffiCommand,
                    atPath: path,
                    writing: writing,
                    acceptedExitCodes: exitCodes,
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
