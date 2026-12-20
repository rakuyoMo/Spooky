import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustErrorMapping + Repository

extension RustErrorMapping {
    /// 将 Rust FFI 打开本机仓库错误映射为 ``RepositoryOpenError`` 或底层执行错误。
    package static func mapRepositoryOpenError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiRepositoryOpenError else {
            return error
        }

        switch ffiError {
        case .RequiresLocalAbsolutePath:
            return RepositoryOpenError.requiresLocalAbsolutePath

        case .GitUnavailable(let path):
            return RepositoryOpenError.gitUnavailable(path: path)

        case .InvalidGitVersion(let result):
            return RepositoryOpenError.invalidGitVersion(GitCommandResult(ffiResult: result))

        case .UnsupportedGitVersion(let result):
            return RepositoryOpenError.unsupportedGitVersion(GitCommandResult(ffiResult: result))

        case .InvalidWorktreeResponse(let result):
            return RepositoryOpenError.invalidWorktreeResponse(GitCommandResult(ffiResult: result))

        case .Execution(let error):
            return mapGitExecutionError(error)
        }
    }

    /// 将 Rust FFI 仓库概况错误映射为 ``RepositoryReadError``、文件、引用或底层执行错误。
    package static func mapRepositorySummaryError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiRepositorySummaryError else {
            return error
        }

        switch ffiError {
        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .File(let error):
            return mapRepositoryFileError(error)

        case .Execution(let error):
            return mapGitExecutionError(error)

        case .Reference(let error):
            return mapReferenceError(error)
        }
    }
}
