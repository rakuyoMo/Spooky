import Foundation
import SpookyCoreBindings

// MARK: - GitCommandResult

/// 一次 Git 调用的输出与结束状态，不包含进程环境或标准输入。
public struct GitCommandResult: Sendable, Equatable {
    /// 调用方传入的子命令及参数；地址里的口令已换成 `[REDACTED]`。
    public let arguments: [String]

    /// 标准输出的原始字节。
    public let standardOutput: Data

    /// 标准错误的原始字节。
    public let standardError: Data

    /// 已取得的进程结束状态；启动或管道失败时可能无法取得。
    public let terminationStatus: GitTerminationStatus?

    /// 调用是否因 Swift 任务取消而结束。
    public let isCancelled: Bool

    /// 正常退出时的退出码；信号终止或状态不可得时为 nil。
    public var exitCode: Int32? {
        guard case .exited(let code) = terminationStatus else {
            return nil
        }

        return code
    }

    /// 转换为 Rust FFI 命令结果结构，供跨边界错误分类使用。
    package var ffiResult: FfiGitCommandResult {
        FfiGitCommandResult(
            arguments: arguments,
            stdout: standardOutput,
            stderr: standardError,
            termination: terminationStatus?.ffiStatus,
            isCancelled: isCancelled
        )
    }

    /// 建立结果；参数里地址带的口令在这里换掉，结果与错误都不保留口令，真正执行的参数不受影响。
    package init(
        arguments: [String],
        standardOutput: Data,
        standardError: Data,
        terminationStatus: GitTerminationStatus?,
        isCancelled: Bool
    ) {
        // swiftformat:disable:next acronyms
        self.arguments = arguments.map { gitRedactUrlPasswordsInArg(argument: $0) }
        self.standardOutput = standardOutput
        self.standardError = standardError
        self.terminationStatus = terminationStatus
        self.isCancelled = isCancelled
    }

    /// 从已完成脱敏的 Rust FFI 命令结果直接构造，避免重复扫描参数。
    package init(ffiResult: FfiGitCommandResult) {
        arguments = ffiResult.arguments
        standardOutput = ffiResult.stdout
        standardError = ffiResult.stderr
        terminationStatus = ffiResult.termination.map(GitTerminationStatus.init(ffiStatus:))
        isCancelled = ffiResult.isCancelled
    }
}

// MARK: - URL Passwords

extension GitCommandResult {
    /// 参数里地址带的口令，原样的写法与百分号解码后的写法都算；输出脱敏据此替换 Git 原样打出的地址。
    package static func passwords(in arguments: [String]) -> [Data] {
        // swiftformat:disable:next acronyms
        gitExtractUrlPasswords(arguments: arguments)
    }
}

// MARK: - GitTerminationStatus

/// 与进程库解耦的 Git 结束状态。
public enum GitTerminationStatus: Sendable, Equatable {
    /// 进程自行退出，并提供退出码。
    case exited(Int32)

    /// 进程被指定信号终止。
    case signaled(Int32)

    /// 转换为 Rust FFI 终止状态枚举。
    package var ffiStatus: FfiTerminationStatus {
        switch self {
        case .exited(let code):
            .exited(code)

        case .signaled(let signal):
            .signaled(signal)
        }
    }

    /// 从 Rust FFI 终止状态枚举构造领域层终止状态。
    package init(ffiStatus: FfiTerminationStatus) {
        switch ffiStatus {
        case .exited(let code):
            self = .exited(code)

        case .signaled(let signal):
            self = .signaled(signal)
        }
    }
}

// MARK: - GitOutputEvent

/// 流式输出的数据块；块边界不代表文本行或 UTF-8 字符边界。
public enum GitOutputEvent: Sendable {
    /// 来自标准输出的数据。
    case standardOutput(Data)

    /// 来自标准错误的数据。
    case standardError(Data)
}

// MARK: - GitError

/// Git 调用失败；保留原始输出，并将启动、取消与命令失败分开。
public struct GitError: Error, Sendable {
    /// 可供界面选择本地化说明的错误类别。
    public enum Category: Sendable {
        /// 可执行文件无法启动。
        case launchFailed

        /// 目录不是 Git 仓库。
        case notRepository

        /// 仓库没有可供操作的工作区。
        case notWorkingTree

        /// Git 无法进入所选目录。
        case pathUnavailable

        /// Git 拒绝访问所有权不可信的仓库。
        case unsafeRepository

        /// 另一个 Git 进程持有暂存区锁，不能自动删除锁文件。
        case indexLocked

        /// 推送被远端拒绝，包括非快进与服务端钩子拒绝。
        case pushRejected

        /// Git 远端认证失败。
        case authenticationFailed

        /// Git 远端仓库或已配置的远端不存在。
        case remoteNotFound

        /// 网络连接超时。
        case connectionTimedOut

        /// Git 访问远端时连接中断或不可达。
        case connectionUnavailable

        /// 当前分支未设置上游。
        case noUpstream

        /// 普通删除因分支尚未合并而被拒绝。
        case branchNotMerged

        /// 检出或合并会覆盖未提交改动。
        case localChanges

        /// gpg 或 ssh-keygen 没能为提交签名。
        case signingFailed

        /// Git 执行 LFS 过滤器时找不到 git-lfs。
        case lfsUnavailable

        /// 命令因 Swift 任务取消而结束。
        case cancelled

        /// 输出超过收集上限。
        case outputLimitExceeded

        /// 进程管道读写或退出状态监测失败。
        case processIOFailed

        /// Git 或 SSH 返回了调用方未接受的状态。
        case commandFailed

        /// 从 Rust FFI 错误类别构造领域层错误类别。
        package init(ffiKind: FfiGitErrorKind) {
            switch ffiKind {
            case .launchFailed:
                self = .launchFailed

            case .notRepository:
                self = .notRepository

            case .notWorkingTree:
                self = .notWorkingTree

            case .pathUnavailable:
                self = .pathUnavailable

            case .unsafeRepository:
                self = .unsafeRepository

            case .indexLocked:
                self = .indexLocked

            case .pushRejected:
                self = .pushRejected

            case .authenticationFailed:
                self = .authenticationFailed

            case .remoteNotFound:
                self = .remoteNotFound

            case .connectionTimedOut:
                self = .connectionTimedOut

            case .connectionUnavailable:
                self = .connectionUnavailable

            case .noUpstream:
                self = .noUpstream

            case .branchNotMerged:
                self = .branchNotMerged

            case .localChanges:
                self = .localChanges

            case .signingFailed:
                self = .signingFailed

            case .lfsUnavailable:
                self = .lfsUnavailable

            case .cancelled:
                self = .cancelled

            case .outputLimitExceeded:
                self = .outputLimitExceeded

            case .processIoFailed:
                self = .processIOFailed

            case .commandFailed:
                self = .commandFailed
            }
        }
    }

    /// 本次调用已取得的结果，包括失败前收到的输出。
    public let result: GitCommandResult

    /// 错误类别。
    public let category: Category

    /// 进程基础设施的错误原文；Git 错误仍从结果中的 stderr 读取。
    public let diagnostic: String?

    /// 出错的子命令及其参数，保持原有 API 语义。
    public var arguments: [String] { result.arguments }

    /// 出错的子命令名，跳过 `-c`、`-C` 等全局参数；界面按它说明被挡住的是哪种操作。
    public var command: String? { GitCommand.command(in: result.arguments) }

    /// 正常退出时的退出码，保持原有 API 语义。
    public var exitCode: Int32? { result.exitCode }

    /// Git 或 SSH 的标准错误原文。
    public var message: String { String(decoding: result.standardError, as: UTF8.self) }

    /// 是否被取消，便于调用方忽略已经失效的读取请求。
    public var isCancelled: Bool { result.isCancelled }

    /// 保留退出码、原始输出与平台诊断，调用方按类别判断失败。
    package init(result: GitCommandResult, category: Category, diagnostic: String?) {
        self.result = result
        self.category = category
        self.diagnostic = diagnostic
    }
}

// MARK: - Error Category

extension GitError {
    /// 固定 locale 下区分仓库、分支与网络失败，原始输出仍保留在结果中。
    package static func category(for result: GitCommandResult) -> GitError.Category {
        Category(ffiKind: gitClassifyError(result: result.ffiResult))
    }
}
