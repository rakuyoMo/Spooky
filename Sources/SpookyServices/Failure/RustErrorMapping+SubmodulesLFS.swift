import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustErrorMapping + Submodules & LFS

extension RustErrorMapping {
    /// 将 Rust FFI 子模块错误映射为 ``SubmoduleError``、``RepositoryUndoError``、``RepositoryReadError``、文件或底层执行错误。
    package static func mapSubmoduleError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiSubmoduleError else {
            return error
        }

        switch ffiError {
        case .GitDirectoryExists(let name):
            return SubmoduleError.gitDirectoryExists(name: name)

        case .LocalModifications:
            return SubmoduleError.localModifications

        case .NameInUse(let name):
            return SubmoduleError.nameInUse(name)

        // swiftformat:disable:next acronyms
        case .MissingRemoteUrl:
            return SubmoduleError.missingRemoteURL

        case .RepositoryChanged:
            return RepositoryUndoError.repositoryChanged

        case .UntrackedFiles:
            return RepositoryUndoError.untrackedFiles

        case .UnresolvedConflicts:
            return RepositoryUndoError.unresolvedConflicts

        case .MalformedOutput(let command):
            return RepositoryReadError.malformedOutput(command)

        case .Execution(let error):
            return mapGitExecutionError(error)

        case .File(let error):
            return mapRepositoryFileError(error)
        }
    }

    /// 将 Rust FFI Git LFS 错误映射为 ``LFSError``、``RepositoryUndoError``、``RepositoryReadError``、文件或底层执行错误。
    package static func mapLfsError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiLfsError else {
            return error
        }

        switch ffiError {
        case .Unavailable(let result):
            return LFSError.unavailable(GitCommandResult(ffiResult: result))

        case .PatternsRemain(let patterns):
            return LFSError.patternsRemain(patterns)

        case .RepositoryChanged:
            return RepositoryUndoError.repositoryChanged

        case .MalformedOutput(let command):
            return RepositoryReadError.malformedOutput(command)

        case .Execution(let error):
            return mapGitExecutionError(error)

        case .File(let error):
            return mapRepositoryFileError(error)
        }
    }
}
