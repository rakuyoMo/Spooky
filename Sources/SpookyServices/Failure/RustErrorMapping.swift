import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustErrorMapping

/// 将 Rust UniFFI 导出的扁平化执行、文件、配置与传输错误统一映射为领域层错误类型。
package enum RustErrorMapping {
    /// 将 Rust FFI Git 执行错误映射为 ``GitError`` 或 ``RemoteConnectionError``。
    package static func mapGitExecutionError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiGitExecutionError else {
            return error
        }

        switch ffiError {
        case .Git(let result, let kind, let diagnostic):
            return GitError(
                result: GitCommandResult(ffiResult: result),
                category: GitError.Category(ffiKind: kind),
                diagnostic: diagnostic
            )

        case .Ssh(let kind, let result, let diagnostic):
            return RemoteConnectionError(
                mapSshErrorKind(kind),
                result: result.map(mapRemoteCommandResult),
                diagnostic: diagnostic
            )
        }
    }

    /// 将 Rust FFI 仓库文件错误映射为 ``RepositoryFileError``、``WorkingCopyFileError``、``CocoaError`` 或底层执行错误。
    package static func mapRepositoryFileError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiRepositoryFileError else {
            return error
        }

        switch ffiError {
        case .UnsupportedPath:
            return RepositoryFileError.unsupportedPath

        case .TooLarge:
            return RepositoryFileError.tooLarge

        case .TrashUnavailable:
            return RepositoryFileError.trashUnavailable

        case .TrashedItemsUnavailable:
            return RepositoryFileError.trashedItemsUnavailable

        case .DestinationExists:
            return WorkingCopyFileError.destinationExists

        case .NotFound(let path):
            return CocoaError(.fileReadNoSuchFile, userInfo: [NSFilePathErrorKey: path])

        case .Io(let message, let path):
            return fileIoError(message: message, path: path)

        case .Git(let result, let kind, let diagnostic):
            return GitError(
                result: GitCommandResult(ffiResult: result),
                category: GitError.Category(ffiKind: kind),
                diagnostic: diagnostic
            )

        case .Ssh(let kind, let result, let diagnostic):
            return RemoteConnectionError(
                mapSshErrorKind(kind),
                result: result.map(mapRemoteCommandResult),
                diagnostic: diagnostic
            )
        }
    }

    /// 将 Rust FFI 配置读写错误映射为 ``RepositoryReadError``、文件错误或底层执行错误。
    package static func mapConfigurationError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiConfigurationError else {
            return error
        }

        switch ffiError {
        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .Git(let result, let kind, let diagnostic):
            return GitError(
                result: GitCommandResult(ffiResult: result),
                category: GitError.Category(ffiKind: kind),
                diagnostic: diagnostic
            )

        case .Ssh(let kind, let result, let diagnostic):
            return RemoteConnectionError(
                mapSshErrorKind(kind),
                result: result.map(mapRemoteCommandResult),
                diagnostic: diagnostic
            )

        case .FileTooLarge:
            return RepositoryFileError.tooLarge

        case .FileUnsupportedPath:
            return RepositoryFileError.unsupportedPath

        case .FileDestinationExists:
            return WorkingCopyFileError.destinationExists

        case .FileNotFound(let path):
            return CocoaError(.fileReadNoSuchFile, userInfo: [NSFilePathErrorKey: path])

        case .FileIo(let message, let path):
            return fileIoError(message: message, path: path)
        }
    }

    /// 将 Rust FFI SSH 错误分类映射为领域层 ``RemoteConnectionError/Kind``。
    package static func mapSshErrorKind(_ kind: FfiSshErrorKind) -> RemoteConnectionError.Kind {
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

    /// 将 Rust FFI 远端命令结果映射为领域层 ``GitCommandResult``。
    package static func mapRemoteCommandResult(_ result: FfiRemoteCommandResult) -> GitCommandResult {
        GitCommandResult(
            arguments: result.arguments,
            standardOutput: result.stdout,
            standardError: result.stderr,
            terminationStatus: result.termination.map(GitTerminationStatus.init(ffiStatus:)),
            isCancelled: result.isCancelled
        )
    }
}

// MARK: - Private

extension RustErrorMapping {
    /// 构造保留底层系统说明与可选路径的文件 I/O 错误。
    private static func fileIoError(message: String, path: String?) -> CocoaError {
        var userInfo: [String: Any] = [NSLocalizedDescriptionKey: message]

        if let path {
            userInfo[NSFilePathErrorKey] = path
        }

        return CocoaError(.fileReadUnknown, userInfo: userInfo)
    }
}
