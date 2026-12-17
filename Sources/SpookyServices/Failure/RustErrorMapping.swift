import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustErrorMapping

/// 将 Rust UniFFI 导出的扁平化执行、文件、配置、历史、导出与传输错误统一映射为领域层错误类型。
package enum RustErrorMapping {
    /// 将 Rust FFI Git 执行错误映射为 ``GitError`` 或 ``RemoteConnectionError``。
    package static func mapGitExecutionError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiGitExecutionError else {
            return error
        }

        switch ffiError {
        case .Git(let result, let kind, let diagnostic):
            return gitError(result: result, kind: kind, diagnostic: diagnostic)

        case .Ssh(let kind, let result, let diagnostic):
            return sshError(kind: kind, result: result, diagnostic: diagnostic)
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
            return gitError(result: result, kind: kind, diagnostic: diagnostic)

        case .Ssh(let kind, let result, let diagnostic):
            return sshError(kind: kind, result: result, diagnostic: diagnostic)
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
            return gitError(result: result, kind: kind, diagnostic: diagnostic)

        case .Ssh(let kind, let result, let diagnostic):
            return sshError(kind: kind, result: result, diagnostic: diagnostic)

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

    /// 将 Rust FFI 历史与文件视图错误映射为 ``RepositoryReadError``、``WorkingCopyError`` 或底层执行错误。
    package static func mapHistoryError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiHistoryError else {
            return error
        }

        switch ffiError {
        case .InvalidQuery:
            return RepositoryReadError.invalidQuery

        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .MalformedDiff:
            return WorkingCopyError.malformedDiff

        case .Git(let result, let kind, let diagnostic):
            return gitError(result: result, kind: kind, diagnostic: diagnostic)

        case .Ssh(let kind, let result, let diagnostic):
            return sshError(kind: kind, result: result, diagnostic: diagnostic)
        }
    }

    /// 将 Rust FFI 导出错误映射为 ``RepositoryReadError``、``RevisionExportFailure``、取消或本机错误。
    package static func mapExportError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiExportError else {
            return error
        }

        switch ffiError {
        case .InvalidQuery:
            return RepositoryReadError.invalidQuery

        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .PartialExport(let items):
            let mapped = items.map {
                RevisionExportFailure.Item(path: $0.path, reason: $0.reason)
            }
            return RevisionExportFailure(items: mapped)

        case .Io(let message):
            return NSError(
                domain: NSCocoaErrorDomain,
                code: NSFileWriteUnknownError,
                userInfo: [NSLocalizedDescriptionKey: message]
            )

        case .Archive(let message):
            return NSError(
                domain: "com.rakuyo.spooky.export",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: message]
            )

        case .Cancelled:
            return CancellationError()

        case .Git(let result, let kind, let diagnostic):
            return gitError(result: result, kind: kind, diagnostic: diagnostic)

        case .Ssh(let kind, let result, let diagnostic):
            return sshError(kind: kind, result: result, diagnostic: diagnostic)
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
    /// 构造保留底层结果、错误分类与基础设施诊断的 ``GitError``。
    private static func gitError(
        result: FfiGitCommandResult,
        kind: FfiGitErrorKind,
        diagnostic: String?
    ) -> GitError {
        GitError(
            result: GitCommandResult(ffiResult: result),
            category: GitError.Category(ffiKind: kind),
            diagnostic: diagnostic
        )
    }

    /// 构造保留远端分类、命令结果与诊断信息的 ``RemoteConnectionError``。
    private static func sshError(
        kind: FfiSshErrorKind,
        result: FfiRemoteCommandResult?,
        diagnostic: String?
    ) -> RemoteConnectionError {
        RemoteConnectionError(
            mapSshErrorKind(kind),
            result: result.map(mapRemoteCommandResult),
            diagnostic: diagnostic
        )
    }

    /// 构造保留底层系统说明与可选路径的文件 I/O 错误。
    private static func fileIoError(message: String, path: String?) -> CocoaError {
        var userInfo: [String: Any] = [NSLocalizedDescriptionKey: message]

        if let path {
            userInfo[NSFilePathErrorKey] = path
        }

        return CocoaError(.fileReadUnknown, userInfo: userInfo)
    }
}
