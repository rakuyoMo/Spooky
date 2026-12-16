import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - CommandExecutor

/// Git 与 SSH 共用的异步进程边界，通过 Rust 执行器保留原始输出并完成进程树取消回收。
enum CommandExecutor {
    /// 取消时 TERM 与 KILL 之间的宽限期，与服务器包装器的默认宽限期一致。
    static let cancellationGrace = Duration.seconds(2)

    /// 缓冲模式下标准输出允许保留的默认字节上限（256 MiB）。
    static let defaultStdoutLimit: UInt64 = 256 * 1024 * 1024

    /// 标准错误允许保留的默认字节上限（1 MiB）。
    static let defaultStderrLimit: UInt64 = 1024 * 1024

    /// 启动本机进程并并发排空双管道，公开结果只包含业务参数，不记录环境变量与标准输入。
    ///
    /// - Parameters:
    ///   - executable: 可执行文件名或路径。
    ///   - processArguments: 原生传递给可执行文件的参数列表。
    ///   - arguments: 记入结果与错误的业务参数。
    ///   - environment: 子进程环境变量配置。
    ///   - input: 写进标准输入的内容；为空数据时等同于空输入。
    ///   - inputFile: 标准输入改从指定本机文件读取，`input` 不再使用。
    ///   - acceptedExitCodes: 视为调用成功的退出码集合。
    ///   - outputMode: 标准输出收集模式。
    ///   - stdoutLimit: 缓冲模式下标准输出允许保留的最大字节数。
    ///   - stderrLimit: 标准错误允许保留的最大字节数。
    ///   - cancellationGrace: 取消时向进程组发送强杀信号前的优雅退出宽限期。
    ///   - onOutput: 可选的实时输出回调。
    static func execute(
        executable: String,
        processArguments: [String],
        arguments: [String] = [],
        environment: ProcessEnvironment = .inherit,
        input: Data? = nil,
        inputFile: URL? = nil,
        acceptedExitCodes: Set<Int32> = [0],
        outputMode: OutputMode = .buffered,
        stdoutLimit: UInt64 = defaultStdoutLimit,
        stderrLimit: UInt64 = defaultStderrLimit,
        cancellationGrace: Duration = cancellationGrace,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> GitCommandResult {
        guard !Task.isCancelled else {
            let cancelledResult = GitCommandResult(
                arguments: arguments,
                standardOutput: Data(),
                standardError: Data(),
                terminationStatus: nil,
                isCancelled: true
            )

            throw GitError(result: cancelledResult, category: .cancelled, diagnostic: nil)
        }

        let request = FfiLocalProcessRequest(
            executable: executable,
            arguments: processArguments,
            workingDirectory: nil,
            environment: environment.toFfiEnvironment(),
            stdin: makeProcessStdin(input: input, inputFile: inputFile),
            outputMode: outputMode == .streamed ? .streamed : .buffered,
            stdoutLimit: stdoutLimit,
            stderrLimit: stderrLimit,
            cancellationGraceMs: milliseconds(from: cancellationGrace)
        )

        let sink = onOutput.map(OutputSinkAdapter.init)

        let ffiResult = try await withRustCancellation { token in
            await executeLocalProcess(
                request: request,
                cancelToken: token,
                outputSink: sink
            )
        }

        return try mapResult(
            ffiResult,
            arguments: arguments,
            acceptedExitCodes: acceptedExitCodes
        )
    }
}

// MARK: - OutputSinkAdapter

/// 将 Rust `FfiProcessOutputSink` 实时回调桥接为 ``GitOutputEvent`` 订阅回调。
private final class OutputSinkAdapter: FfiProcessOutputSink {
    /// 下游输出事件处理闭包。
    private let handler: @Sendable (GitOutputEvent) -> Void

    /// 使用指定输出事件闭包初始化适配器。
    ///
    /// - Parameter handler: 接收标准输出与标准错误数据块的回调。
    init(handler: @escaping @Sendable (GitOutputEvent) -> Void) {
        self.handler = handler
    }

    /// 接收 Rust 执行器转发的单个输出分片并分发为对应流事件。
    func onOutput(data: Data, isError: Bool) {
        handler(isError ? .standardError(data) : .standardOutput(data))
    }
}

// MARK: - Private

extension CommandExecutor {
    /// 将标准输入参数映射为 Rust FFI 标准输入描述。
    private static func makeProcessStdin(input: Data?, inputFile: URL?) -> FfiProcessStdin {
        if let inputFile {
            return .filePath(inputFile.path)
        }

        if let input, !input.isEmpty {
            return .bytes(input)
        }

        return .none
    }

    /// 将 Rust 执行结果转换为 ``GitCommandResult`` 或对应类别的 ``GitError``。
    private static func mapResult(
        _ ffiResult: FfiLocalProcessResult,
        arguments: [String],
        acceptedExitCodes: Set<Int32>
    ) throws -> GitCommandResult {
        let termination = mapTermination(ffiResult.termination)
        let isCancelled = ffiResult.isCancelled || Task.isCancelled

        let result = GitCommandResult(
            arguments: arguments,
            standardOutput: ffiResult.stdout,
            standardError: ffiResult.stderr,
            terminationStatus: termination,
            isCancelled: isCancelled
        )

        guard !isCancelled else {
            throw GitError(result: result, category: .cancelled, diagnostic: nil)
        }

        switch ffiResult.failureKind {
        case .none:
            guard let code = result.exitCode, acceptedExitCodes.contains(code) else {
                throw GitError(
                    result: result,
                    category: GitError.category(for: result),
                    diagnostic: nil
                )
            }

            return result

        case .launchFailed:
            throw GitError(
                result: result,
                category: .launchFailed,
                diagnostic: ffiResult.diagnostic
            )

        case .outputLimitExceeded:
            throw GitError(
                result: result,
                category: .outputLimitExceeded,
                diagnostic: nil
            )

        case .ioFailed:
            throw GitError(
                result: result,
                category: .processIOFailed,
                diagnostic: ffiResult.diagnostic
            )
        }
    }

    /// 将 `Duration` 饱和转换为毫秒数供 Rust 进程树取消宽限期使用。
    private static func milliseconds(from duration: Duration) -> UInt64 {
        let (seconds, attoseconds) = duration.components

        guard seconds >= 0, attoseconds >= 0 else {
            return 0
        }

        let millis = seconds.multipliedReportingOverflow(by: 1000)

        guard !millis.overflow else {
            return UInt64.max
        }

        let subMillis = attoseconds / 1_000_000_000_000_000
        let total = millis.partialValue.addingReportingOverflow(subMillis)

        return total.overflow ? UInt64.max : UInt64(clamping: total.partialValue)
    }

    /// 将 Rust 进程终止状态转换为领域层 ``GitTerminationStatus``。
    private static func mapTermination(_ status: FfiTerminationStatus?) -> GitTerminationStatus? {
        switch status {
        case .exited(let code):
            .exited(code)

        case .signaled(let signal):
            .signaled(signal)

        case nil:
            nil
        }
    }
}
