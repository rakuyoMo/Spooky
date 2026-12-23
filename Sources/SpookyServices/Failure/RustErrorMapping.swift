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

    /// 将引用、工作树修复与执行错误映射回现有领域类型。
    package static func mapReferenceError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiReferenceError else {
            return error
        }

        switch ffiError {
        case .InvalidQuery:
            return RepositoryReadError.invalidQuery

        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .Execution(let error):
            return mapGitExecutionError(error)

        case .File(let error):
            return mapRepositoryFileError(error)

        case .InvalidName(let name, let problem, let output):
            return ReferenceError.invalidName(
                name,
                problem: problem.map(ReferenceNameProblem.init(ffi:)),
                output: output.map(GitCommandResult.init(ffiResult:))
            )

        case .InvalidRefspec(let refspec):
            return ReferenceError.invalidRefspec(refspec)

        // swiftformat:disable:next acronyms
        case .InvalidUrl(let url):
            return ReferenceError.invalidURL(url)

        case .Diverged(let branch, let upstream):
            return ReferenceError.diverged(branch: branch, upstream: upstream)

        case .CurrentBranch(let name):
            return ReferenceError.currentBranch(name)

        case .RemoteBranchExists(let name, let remote):
            return ReferenceError.remoteBranchExists(name, remote: remote)

        case .UnmergedBranches(let branches, let failure):
            return ReferenceError.unmergedBranches(branches, gitError(failure))

        case .CheckedOutInWorktree(let name, let path):
            return ReferenceError.checkedOutInWorktree(name, path: path)

        case .TrackingCheckoutFailed(let name, let upstream, let failure):
            return ReferenceError.trackingCheckoutFailed(name, upstream: upstream, gitError(failure))

        case .WorktreeRepair(let problem):
            switch problem {
            case .notNeeded: return WorktreeRepairProblem.notNeeded

            case .directoryMissing: return WorktreeRepairProblem.directoryMissing

            case .gitFileMissing: return WorktreeRepairProblem.gitFileMissing

            case .gitFileUnreadable: return WorktreeRepairProblem.gitFileUnreadable

            case .otherRepository: return WorktreeRepairProblem.otherRepository
            }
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

    /// 将 Rust FFI 工作区服务错误映射回既有 Swift 领域与服务错误类型。
    package static func mapWorkingCopyServiceError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiWorkingCopyServiceError else {
            return error
        }

        switch ffiError {
        case .Execution(let error):
            return mapGitExecutionError(error)

        case .File(let error):
            return mapRepositoryFileError(error)

        case .StatusParse(let error):
            return StatusParseError(ffi: error)

        case .WorkingCopy(let error):
            return WorkingCopyError(ffi: error)

        case .PatchPreimageMismatch(let paths):
            return WorkingCopyFileError.patchPreimageMismatch(paths)

        case .DestinationExists:
            return WorkingCopyFileError.destinationExists

        case .ConflictVersionUnavailable:
            return ConflictResolutionError.versionUnavailable

        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .InvalidQuery:
            return RepositoryReadError.invalidQuery

        case .UndoRepositoryChanged:
            return RepositoryUndoError.repositoryChanged

        case .UndoTrashedItemsUnavailable:
            return RepositoryUndoError.trashedItemsUnavailable

        case .FileDeletion(let removed, let removedAll, let execution, let file, let diagnostic):
            let underlying: any Error =
                if let execution {
                    mapGitExecutionError(execution)
                } else if let file {
                    mapRepositoryFileError(file)
                } else {
                    fileIoError(message: diagnostic ?? "file deletion failed", path: nil)
                }

            return FileDeletionError(
                removed: removed,
                removedAll: removedAll,
                underlying: underlying
            )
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

// MARK: - SSH Config

extension RustErrorMapping {
    /// 将 Rust FFI SSH 配置文件读写错误映射为脱敏后的 ``CocoaError``。
    package static func mapSshConfigIoError(_ error: any Error, reading: Bool) -> any Error {
        guard let ffiError = error as? FfiSshConfigIoError else {
            return error
        }

        switch ffiError {
        case .InvalidUtf8:
            return CocoaError(
                reading ? .fileReadInapplicableStringEncoding : .fileWriteInapplicableStringEncoding
            )

        case .Io(let message):
            return CocoaError(
                reading ? .fileReadUnknown : .fileWriteUnknown,
                userInfo: [NSLocalizedDescriptionKey: message]
            )
        }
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

    /// 从附带的 Git 失败中保留原始结果及分类。
    private static func gitError(_ failure: FfiReferenceGitFailure) -> GitError {
        gitError(result: failure.result, kind: failure.kind, diagnostic: failure.diagnostic)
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

// MARK: - ReferenceNameProblem

extension ReferenceNameProblem {
    /// UniFFI 传回的名称规则，与应用已有提示类别对应。
    fileprivate init(ffi: FfiReferenceNameProblem) {
        switch ffi {
        case .leadingHyphen: self = .leadingHyphen

        case .character: self = .character

        case .sequence: self = .sequence

        case .boundary: self = .boundary

        case .component: self = .component

        case .ambiguous: self = .ambiguous

        case .other: self = .other
        }
    }
}
