import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustErrorMapping + Rewrite & Undo

extension RustErrorMapping {
    /// 将 Rust FFI 历史改写错误映射为 ``RewriteError``、``WorkingCopyError``、``RepositoryReadError`` 或底层执行错误。
    package static func mapRewriteError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiRewriteError else {
            return error
        }

        switch ffiError {
        case .SequenceChanged(let result):
            return RewriteError.sequenceChanged(result.map(GitCommandResult.init(ffiResult:)))

        case .MergeCommitsInRange:
            return RewriteError.mergeCommitsInRange

        case .NotInHead:
            return RewriteError.notInHead

        case .RootCommit:
            return RewriteError.rootCommit

        case .NothingToAutosquash:
            return RewriteError.nothingToAutosquash

        case .InvalidSelection:
            return RewriteError.invalidSelection

        case .WorkingCopyInvalidSelection:
            return WorkingCopyError.invalidSelection

        case .InvalidQuery:
            return RepositoryReadError.invalidQuery

        case .MalformedOutput(let command):
            return RepositoryReadError.malformedOutput(command)

        case .Execution(let error):
            return mapGitExecutionError(error)
        }
    }

    /// 将 Rust FFI 撤销错误映射为 ``RepositoryUndoError``、``ReferenceError``、``RepositoryReadError``、文件或底层服务错误。
    package static func mapUndoError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiUndoError else {
            return error
        }

        switch ffiError {
        case .OperationInProgress:
            return RepositoryUndoError.operationInProgress

        case .UnresolvedConflicts:
            return RepositoryUndoError.unresolvedConflicts

        case .TrashedItemsUnavailable:
            return RepositoryUndoError.trashedItemsUnavailable

        case .RepositoryChanged:
            return RepositoryUndoError.repositoryChanged

        case .UntrackedFiles:
            return RepositoryUndoError.untrackedFiles

        case .HiddenChanges:
            return RepositoryUndoError.hiddenChanges

        case .RemoteBranchExists(let name, let remote):
            return ReferenceError.remoteBranchExists(name, remote: remote)

        case .InvalidQuery:
            return RepositoryReadError.invalidQuery

        case .MalformedOutput(let command):
            return RepositoryReadError.malformedOutput(command)

        case .Execution(let error):
            return mapGitExecutionError(error)

        case .File(let error):
            return mapRepositoryFileError(error)

        case .Reference(let error):
            return mapReferenceError(error)

        case .WorkingCopy(let error):
            return mapWorkingCopyServiceError(error)

        case .Stash(let error):
            return mapStashError(error)
        }
    }
}
