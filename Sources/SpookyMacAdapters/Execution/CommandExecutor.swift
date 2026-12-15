import Foundation
import SpookyCoreBindings
import SpookyDomain
import Subprocess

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

    /// 把启动进程或读取输出时抛出的错误转成 ``GitError``，结果带上此前收到的输出；常驻通道的前导同样按它处理。
    ///
    /// - Parameters:
    ///   - error: 抛出的错误。
    ///   - collector: 这次执行的输出收集器。
    ///   - arguments: 记进结果与错误的业务参数。
    static func failure(_ error: any Error, collector: GitOutputCollector, arguments: [String]) async -> GitError {
        let cancelled = Task.isCancelled || error is CancellationError

        let result = await collector.result(
            arguments: arguments,
            termination: nil,
            cancelled: cancelled
        )

        let category: GitError.Category =
            if cancelled {
                .cancelled
            } else if error is GitOutputLimitError {
                .outputLimitExceeded
            } else if
                let processError = error as? SubprocessError,
                [.spawnFailed, .executableNotFound, .failedToChangeWorkingDirectory]
                    .contains(processError.code)
            {
                .launchFailed
            } else {
                .processIOFailed
            }

        return GitError(
            result: result,
            category: category,
            diagnostic: cancelled || error is GitOutputLimitError ? nil : String(describing: error)
        )
    }
}

// MARK: - GitOutputLimitError

/// 输出超限时结束读取，由常驻通道负责结束命令。
struct GitOutputLimitError: Error { }

// MARK: - GitOutputCollector

/// 同时收集两条输出管道，失败时仍能取回此前收到的数据；供常驻通道及前导使用。
actor GitOutputCollector {
    /// 已收集的标准输出。
    private var standardOutput = Data()

    /// 已收集的标准错误。
    private var standardError = Data()

    /// 可选的流式输出订阅者。
    private let onOutput: (@Sendable (GitOutputEvent) -> Void)?

    /// 标准输出只转交订阅者，不收集。
    private let outputMode: OutputMode

    /// 创建一次命令专用的输出收集器。
    init(outputMode: OutputMode = .buffered, onOutput: (@Sendable (GitOutputEvent) -> Void)?) {
        self.outputMode = outputMode
        self.onOutput = onOutput
    }

    /// 收下一块输出并转交订阅者；超出上限时只保留上限内的字节并抛出 ``GitOutputLimitError``。
    ///
    /// - Parameters:
    ///   - data: 这一块输出。
    ///   - isError: 是否来自标准错误。
    func receive(_ data: Data, isError: Bool) throws {
        // 写盘的输出可能远超内存上限，原样转交后不再保留
        if !isError, outputMode == .streamed {
            onOutput?(.standardOutput(data))
            return
        }

        let limit = isError ? 1024 * 1024 : 256 * 1024 * 1024
        let count = isError ? standardError.count : standardOutput.count
        let retained = data.prefix(max(0, limit - count))

        if isError {
            standardError.append(retained)
            onOutput?(.standardError(Data(retained)))
        } else {
            standardOutput.append(retained)
            onOutput?(.standardOutput(Data(retained)))
        }

        guard data.count <= limit - count else {
            throw GitOutputLimitError()
        }
    }

    /// 为成功、失败或取消建立同一种结果快照。
    func result(
        arguments: [String],
        termination: GitTerminationStatus?,
        cancelled: Bool
    ) -> GitCommandResult {
        GitCommandResult(
            arguments: arguments,
            standardOutput: standardOutput,
            standardError: standardError,
            terminationStatus: termination,
            isCancelled: cancelled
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
