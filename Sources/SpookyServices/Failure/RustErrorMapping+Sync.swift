import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustErrorMapping + Sync

extension RustErrorMapping {
    /// 将 Rust FFI 储藏错误映射为 ``StashError``、``WorkingCopyError``、``RepositoryReadError`` 或底层执行错误。
    package static func mapStashError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiStashError else {
            return error
        }

        switch ffiError {
        case .NoLocalChanges(let result):
            return StashError.noLocalChanges(GitCommandResult(ffiResult: result))

        case .StashChanged:
            return StashError.stashChanged

        case .Conflicts(let result):
            return StashError.conflicts(GitCommandResult(ffiResult: result))

        case .OperationFailed(
            let stash,
            let execution,
            let malformedContext,
            let invalidSelection,
            let diagnostic
        ):
            let underlying = restoreStashUnderlying(
                execution: execution,
                malformedContext: malformedContext,
                invalidSelection: invalidSelection,
                diagnostic: diagnostic
            )

            return StashError.operationFailed(stash: stash, underlying: underlying)

        case .OperationConflicts(let stash):
            return StashError.operationConflicts(stash: stash)

        case .ReapplyFailed(
            let stash,
            let execution,
            let malformedContext,
            let invalidSelection,
            let diagnostic
        ):
            let underlying = restoreStashUnderlying(
                execution: execution,
                malformedContext: malformedContext,
                invalidSelection: invalidSelection,
                diagnostic: diagnostic
            )

            return StashError.reapplyFailed(stash: stash, underlying: underlying)

        case .InvalidSelection:
            return WorkingCopyError.invalidSelection

        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .Execution(let error):
            return mapGitExecutionError(error)

        case .Cancelled:
            return CancellationError()
        }
    }

    /// 将 Rust FFI 同步错误映射为 ``RepositorySyncError``、``RepositoryReadError``、``ReferenceError`` 或底层执行错误。
    package static func mapSyncError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiSyncError else {
            return error
        }

        switch ffiError {
        case .DirtyWorkingCopy(let rebase):
            return RepositorySyncError.dirtyWorkingCopy(rebase: rebase)

        case .RequiresBranch:
            return RepositorySyncError.requiresBranch

        case .MissingRemote:
            return RepositorySyncError.missingRemote

        case .MissingUpstream:
            return RepositorySyncError.missingUpstream

        case .InvalidQuery:
            return RepositoryReadError.invalidQuery

        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .Reference(let error):
            return mapReferenceError(error)

        case .Execution(let error):
            return mapGitExecutionError(error)

        case .Cancelled:
            return CancellationError()
        }
    }

    /// 将 Rust FFI SVN 错误映射为 ``SVNFailure`` 或 ``CancellationError``。
    package static func mapSvnFailure(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiSvnFailure else {
            return error
        }

        switch ffiError {
        case .Unavailable:
            return SVNFailure.unavailable

        case .Authentication:
            return SVNFailure.authentication

        case .Certificate:
            return SVNFailure.certificate

        case .Target:
            return SVNFailure.target

        case .Destination:
            return SVNFailure.destination

        case .Dirty:
            return SVNFailure.dirty

        case .History:
            return SVNFailure.history

        case .Empty:
            return SVNFailure.empty

        case .Behind:
            return SVNFailure.behind

        case .Pending:
            return SVNFailure.pending

        case .Command:
            return SVNFailure.command

        case .Cancelled:
            return CancellationError()
        }
    }

    /// 还原 ``FfiStashError`` 中扁平展开的底层失败原因。
    private static func restoreStashUnderlying(
        execution: FfiGitExecutionError?,
        malformedContext: String?,
        invalidSelection: Bool,
        diagnostic: String?
    ) -> any Error {
        if let execution {
            return mapGitExecutionError(execution)
        }

        if let malformedContext {
            return RepositoryReadError.malformedOutput(malformedContext)
        }

        if invalidSelection {
            return WorkingCopyError.invalidSelection
        }

        return NSError(
            domain: "com.rakuyo.spooky.stash",
            code: 1,
            userInfo: [NSLocalizedDescriptionKey: diagnostic ?? "unknown error"]
        )
    }
}
