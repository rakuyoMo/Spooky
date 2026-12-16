import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - StateObserverAdapter

/// 将 Rust `FfiSshStateObserver` 状态变更回调桥接为 Swift 异步流的观察者适配器。
final class StateObserverAdapter: FfiSshStateObserver {
    /// 接收转换后连接生命周期状态的回调闭包。
    private let handler: @Sendable (RemoteConnectionState) -> Void

    /// 使用状态接收闭包初始化适配器。
    ///
    /// - Parameter handler: 接收连接状态切换通知的闭包。
    init(handler: @escaping @Sendable (RemoteConnectionState) -> Void) {
        self.handler = handler
    }

    /// 接收底层状态切换通知并转发给上层。
    func onStateChanged(state: FfiSshConnectionState) {
        handler(RemoteConnection.convert(state))
    }
}

// MARK: - OperationSinkAdapter

/// 将 Rust `FfiSshOperationSink` 实时事件转发给 Swift 操作回调的轻量适配器。
final class OperationSinkAdapter: FfiSshOperationSink {
    /// 接收底层操作流式事件的回调闭包。
    private let handler: @Sendable (FfiSshOperationEvent) -> Void

    /// 使用事件接收闭包初始化适配器。
    ///
    /// - Parameter handler: 接收开始信号及输出分片的闭包。
    init(handler: @escaping @Sendable (FfiSshOperationEvent) -> Void) {
        self.handler = handler
    }

    /// 接收并转发单条操作实时事件。
    func onEvent(event: FfiSshOperationEvent) {
        handler(event)
    }
}

// MARK: - FFI Conversions

extension RemoteConnection {
    /// 将 Rust FFI 连接状态转换为领域层状态枚举。
    static func convert(_ state: FfiSshConnectionState) -> RemoteConnectionState {
        switch state {
        case .connecting:
            .connecting
        case .connected:
            .connected
        case .reconnecting:
            .reconnecting
        case .unavailable:
            .unavailable
        }
    }

    /// 将 Rust FFI 错误分类转换为领域层连接错误分类。
    static func convert(_ kind: FfiSshErrorKind) -> RemoteConnectionError.Kind {
        switch kind {
        case .invalidHost:
            .invalidHost
        case .absolutePathRequired:
            .absolutePathRequired
        case .unknownHostKey:
            .unknownHostKey
        case .changedHostKey:
            .changedHostKey
        case .authentication:
            .authentication
        case .unavailable:
            .unavailable
        case .gitUnavailable:
            .gitUnavailable
        case .gitVersion:
            .gitVersion
        case .pathUnavailable:
            .pathUnavailable
        case .pathPermission:
            .pathPermission
        case .diskAccess:
            .diskAccess
        case .notWorkingTree:
            .notWorkingTree
        case .statusFormat:
            .statusFormat
        case .deployment:
            .deployment
        case .protocolFailure:
            .protocolFailure
        case .cancellationUnconfirmed:
            .cancellationUnconfirmed
        case .interruptedWrite:
            .interruptedWrite
        }
    }

    /// 将 Rust FFI 终止状态转换为领域层终止状态。
    static func convert(_ termination: FfiTerminationStatus?) -> GitTerminationStatus? {
        switch termination {
        case .exited(let code):
            .exited(code)
        case .signaled(let signal):
            .signaled(signal)
        case nil:
            nil
        }
    }

    /// 将 Rust FFI 命令结果转换为领域层 ``GitCommandResult``。
    static func convert(_ result: FfiRemoteCommandResult) -> GitCommandResult {
        GitCommandResult(
            arguments: result.arguments,
            standardOutput: result.stdout,
            standardError: result.stderr,
            terminationStatus: convert(result.termination),
            isCancelled: result.isCancelled
        )
    }

    /// 将 Rust FFI 故障快照转换为 ``RemoteConnectionError``。
    static func convert(_ info: FfiSshErrorInfo) -> RemoteConnectionError {
        RemoteConnectionError(
            convert(info.kind),
            result: info.result.map(convert),
            diagnostic: info.diagnostic
        )
    }

    /// 将 Rust FFI 仓库身份转换为领域层 ``RemoteRepository``。
    static func convert(_ repository: FfiRemoteRepository) -> RemoteRepository {
        RemoteRepository(host: repository.host, path: repository.path)
    }

    /// 将 Rust FFI 废纸篓程序转换为适配层 ``RemoteTrash``。
    static func convert(_ trash: FfiRemoteTrashProgram) -> RemoteTrash {
        switch trash {
        case .macOs:
            .macOS
        case .gio(let program):
            .gio(program)
        case .trashPut(let program):
            .trashPut(program)
        }
    }

    /// 将 Rust FFI 远端环境快照转换为适配层 ``RemoteHostEnvironment``。
    static func convert(_ environment: FfiRemoteHostEnvironment) -> RemoteHostEnvironment {
        RemoteHostEnvironment(
            homeDirectory: environment.homeDirectory,
            searchPath: environment.searchPath,
            gitPath: environment.gitPath,
            gitVersion: environment.gitVersion,
            trash: environment.trash.map(convert),
            gitVariables: environment.gitVariables
        )
    }

    /// 将 Rust FFI 恢复快照转换为领域层 ``RemoteRecoverySnapshot``，状态解析失败时返回 `nil`。
    static func convert(_ snapshot: FfiRemoteRecoverySnapshot) -> RemoteRecoverySnapshot? {
        guard let status = try? WorkingCopyStatus(porcelainV2: snapshot.rawStatusPorcelainV2) else {
            return nil
        }

        let references = Dictionary(
            snapshot.remoteReferences.map { ($0.key, $0.value) },
            uniquingKeysWith: { _, latest in latest }
        )

        return RemoteRecoverySnapshot(
            status: status,
            indexLocked: snapshot.indexLocked,
            merging: snapshot.merging,
            rebasing: snapshot.rebasing,
            checkedAt: Date(timeIntervalSince1970: TimeInterval(snapshot.checkedAtUnixSecs)),
            remoteReferences: references
        )
    }

    /// 将 Rust FFI 远端文件记录转换为 Swift 枚举。
    static func convert(_ record: FfiRemoteFileRecord) -> RemoteFileRecord {
        switch record {
        case .missing:
            .missing
        case .content(let data, let modifiedUnixSecs):
            .content(data, modified: Date(timeIntervalSince1970: TimeInterval(modifiedUnixSecs)))
        case .oversized(let modifiedUnixSecs):
            .oversized(modified: Date(timeIntervalSince1970: TimeInterval(modifiedUnixSecs)))
        }
    }

    /// 将可选字节数据或本地文件路径映射为 Rust FFI 标准输入来源。
    static func makeProcessStdin(input: Data?, inputFile: URL?) -> FfiProcessStdin {
        if let inputFile {
            return .filePath(inputFile.path)
        }

        if let input, !input.isEmpty {
            return .bytes(input)
        }

        return .none
    }

    /// 将连接生命周期调用抛出的 ``FfiSshError`` 映射为 ``CancellationError`` 或 ``RemoteConnectionError``。
    static func mapConnectionError(_ error: any Error) -> any Error {
        guard case FfiSshError.Failed(let kind, let result, let diagnostic) = error else {
            return error
        }

        if Task.isCancelled, kind == .unavailable, result == nil, diagnostic == "connection cancelled" {
            return CancellationError()
        }

        return RemoteConnectionError(
            convert(kind),
            result: result.map(convert),
            diagnostic: diagnostic
        )
    }

    /// 将远端操作调用抛出的 ``FfiSshOperationError`` 映射为取消、连接错误或 ``GitError``。
    static func mapOperationError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiSshOperationError else {
            return error
        }

        switch ffiError {
        case .Cancelled:
            return CancellationError()

        case .Connection(let kind, let result, let diagnostic):
            return RemoteConnectionError(
                convert(kind),
                result: result.map(convert),
                diagnostic: diagnostic
            )

        case .OutputLimitExceeded(let result):
            return GitError(
                result: convert(result),
                category: .outputLimitExceeded,
                diagnostic: nil
            )

        case .IoFailed(let result, let diagnostic):
            return GitError(
                result: convert(result),
                category: .processIOFailed,
                diagnostic: diagnostic
            )

        case .CommandFailed(let result):
            let mapped = convert(result)
            return GitError(
                result: mapped,
                category: GitError.category(for: mapped),
                diagnostic: nil
            )
        }
    }
}
