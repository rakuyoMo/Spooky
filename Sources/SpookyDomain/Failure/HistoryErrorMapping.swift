import Foundation
import SpookyCoreBindings

// MARK: - HistoryErrorMapping

/// 将 Rust ``FfiHistoryError`` 映射为领域层 ``RepositoryReadError``、``WorkingCopyError``、``GitError`` 或 ``RemoteConnectionError``。
package enum HistoryErrorMapping {
    /// 将 Rust FFI 历史与文件视图错误映射为领域层错误类型。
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

    /// 将 Rust FFI 引用读取错误映射为领域层 ``RepositoryReadError``、``GitError`` 或 ``RemoteConnectionError``。
    package static func mapReferenceReadError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiReferenceError else {
            return error
        }

        switch ffiError {
        case .InvalidQuery:
            return RepositoryReadError.invalidQuery

        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .Execution(let execError):
            switch execError {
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

        default:
            return ffiError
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
