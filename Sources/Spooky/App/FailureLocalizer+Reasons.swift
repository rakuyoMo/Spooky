import Foundation
import SpookyDomain

// MARK: - Reason Keys

extension FailureLocalizer {
    /// 按结构化错误原因解析标题、原因句子与恢复说明的资源键。
    static func keys(for reason: FailureReason) -> Keys {
        switch reason {
        case .git(let git):
            gitKeys(for: git)

        case .remote(let remote):
            Keys(
                title: "remoteError." + remote.rawValue,
                recovery: "remoteError." + remote.rawValue + ".help"
            )

        case .workingCopy(let working):
            workingCopyKeys(for: working)

        case .stash(let stash):
            stashKeys(for: stash)

        case .rewrite(let rewrite):
            rewriteKeys(for: rewrite)

        case .reference(let reference):
            referenceKeys(for: reference)

        case .submodule(let submodule):
            submoduleKeys(for: submodule)

        case .undo(let undo):
            undoKeys(for: undo)

        case .hosting(let hosting):
            hostingKeys(for: hosting)

        case .persistence(let persistence):
            persistenceKeys(for: persistence)

        case .machine(let machine):
            machineKeys(for: machine)

        case .svn(let failure):
            Keys(title: "svn.failure", cause: "svn.error." + failure.rawValue)

        case .parseFailure:
            Keys(title: "error.parse")

        case .requiresBranch:
            Keys(title: "sync.error.branch.title", cause: "sync.error.branch")

        case .cancelled:
            Keys(title: "error.cancelled")
        }
    }

    /// 映射 Git 执行与打开前置校验错误的文案键。
    private static func gitKeys(for reason: GitFailureReason) -> Keys {
        switch reason {
        case .pushRejected:
            Keys(title: "error.synchronization", cause: "sync.error.rejected")

        case .authenticationFailed:
            Keys(title: "error.remoteConnection", cause: "sync.error.authentication")

        case .remoteNotFound:
            Keys(title: "error.remoteNotFound", cause: "sync.error.remote")

        case .connectionTimedOut:
            Keys(title: "error.remoteConnection", cause: "sync.error.timeout")

        case .connectionUnavailable:
            Keys(title: "error.command", cause: "sync.error.connection")

        case .noUpstream:
            Keys(title: "error.synchronization", cause: "sync.error.upstream")

        case .unmergedBranches(let count, let hasHelp):
            Keys(
                title: count > 1 ? "branch.error.deleteMultiple" : "branch.error.delete",
                cause: "branch.error.unmerged",
                recovery: hasHelp ? "branch.error.unmerged.help" : nil
            )

        case .dirtyWorkingCopy(let blocked):
            Keys(title: blockedTitleKey(for: blocked), cause: "sync.error.dirty")

        case .signingFailed:
            Keys(title: "signing.error.title", cause: "signing.error")

        case .indexLocked:
            Keys(title: "error.indexLocked.title", cause: "error.indexLocked")

        default:
            gitEnvironmentKeys(for: reason)
        }
    }

    /// 映射 Git 进程启动、环境限制与打开前置校验错误的文案键。
    private static func gitEnvironmentKeys(for reason: GitFailureReason) -> Keys {
        switch reason {
        case .commandFailed:
            Keys(title: "error.command")

        case .launchFailed:
            Keys(title: "error.launch")

        case .processIOFailed:
            Keys(title: "error.process")

        case .lfsUnavailable(let remote):
            Keys(
                title: "hostError.lfsUnavailable",
                recovery: remote ? "lfs.unavailable.remote" : "lfs.unavailable.local"
            )

        case .notRepository:
            Keys(title: "error.notRepository")

        case .notWorkingTree:
            Keys(title: "error.notWorkingTree")

        case .pathUnavailable:
            Keys(title: "error.path")

        case .unsafeRepository:
            Keys(title: "error.ownership")

        case .outputLimitExceeded:
            Keys(title: "error.outputLimit", exceededOutputLimit: true)

        case .gitProgramUnavailable:
            Keys(title: "error.gitProgram", recovery: "error.gitProgramHelp")

        case .unsupportedGitVersion:
            Keys(title: "error.version")

        default:
            Keys(title: "error.command")
        }
    }

    /// 被本地改动挡住时的标题键。
    private static func blockedTitleKey(for operation: BlockedOperation) -> String {
        switch operation {
        case .merge: "error.merge"
        case .rebase: "error.rebase"
        case .checkout: "error.checkout"
        case .other: "error.command"
        }
    }

    /// 映射工作区、补丁、冲突与文件删除错误的文案键。
    private static func workingCopyKeys(for reason: WorkingCopyFailureReason) -> Keys {
        switch reason {
        case .staleSnapshot:
            Keys(title: "working.error.stale.title", cause: "working.error.stale")

        case .invalidSelection:
            Keys(title: "working.error.selection.title", cause: "working.error.selection")

        case .unsupportedFile:
            Keys(title: "working.error.file.title", cause: "working.error.file")

        case .whitespaceMismatch:
            Keys(title: "diff.error.whitespace.title", cause: "diff.error.whitespace")

        case .unsupportedPath:
            Keys(title: "working.error.path.title", cause: "working.error.path")

        case .fileTooLarge:
            Keys(title: "error.outputLimit", exceededOutputLimit: true)

        case .trashUnavailable:
            Keys(title: "files.error.trashUnavailable")

        case .trashedItemsUnavailable:
            Keys(title: "files.error.trashedItems")

        case .patchPreimageMismatch:
            Keys(title: "files.error.preimage", recovery: "files.error.preimageHelp")

        case .destinationExists:
            Keys(title: "files.error.destination")

        case .conflictVersion:
            Keys(title: "conflict.error.version.title", cause: "conflict.error.version")

        case .missingFileInRevision:
            Keys(title: "showFile.error.missing")

        case .fileDeletion(let removedAll, _, _):
            removedAll
                ? Keys(title: "files.error.unstagedDeletion", recovery: "files.error.unstagedDeletion.help")
                : Keys(title: "files.error.partialDeletion", recovery: "files.error.partialDeletion.help")
        }
    }

    /// 映射储藏错误的文案键。
    private static func stashKeys(for reason: StashFailureReason) -> Keys {
        switch reason {
        case .noLocalChanges:
            Keys(title: "stash.error.noChanges", recovery: "stash.error.noChanges.help")

        case .stashChanged:
            Keys(title: "stash.error.changed", recovery: "stash.error.changed.help")

        case .conflicts:
            Keys(title: "stash.error.conflicts", recovery: "stash.error.conflicts.help")

        case .operationFailed:
            Keys(title: "stash.error.operation", recovery: "stash.error.operation.help")

        case .operationConflicts:
            Keys(title: "stash.error.operationConflicts", recovery: "stash.error.operationConflicts.help")

        case .reapplyFailed:
            Keys(title: "stash.error.reapply", recovery: "stash.error.reapply.help")
        }
    }

    /// 映射历史改写错误的文案键。
    private static func rewriteKeys(for reason: RewriteFailureReason) -> Keys {
        switch reason {
        case .sequenceChanged:
            Keys(title: "rewrite.error.changed", recovery: "rewrite.error.changed.help")

        case .mergeCommitsInRange:
            Keys(title: "rewrite.error.merges", recovery: "rewrite.error.merges.help")

        case .notInHead:
            Keys(title: "rewrite.error.notInHead", recovery: "rewrite.error.notInHead.help")

        case .rootCommit:
            Keys(title: "rewrite.error.root", recovery: "rewrite.error.root.help")

        case .nothingToAutosquash:
            Keys(title: "rewrite.error.autosquash", recovery: "rewrite.error.autosquash.help")

        case .invalidSelection:
            Keys(title: "rewrite.error.selection", recovery: "rewrite.error.selection.help")
        }
    }

    /// 映射分支与引用错误的文案键。
    private static func referenceKeys(for reason: ReferenceFailureReason) -> Keys {
        switch reason {
        case .invalidName(let problem):
            Keys(
                title: "reference.error.name.title",
                cause: "reference.error.name",
                recovery: problem?.messageKey ?? "reference.error.name.help"
            )

        case .invalidRefspec:
            Keys(
                title: "reference.error.refspec.title",
                cause: "reference.error.refspec",
                recovery: "reference.error.refspec.help"
            )

        case .invalidURL:
            Keys(
                title: "reference.error.url.title",
                cause: "reference.error.url",
                recovery: "reference.error.url.help"
            )

        case .diverged:
            Keys(
                title: "branch.error.diverged.title",
                cause: "branch.error.diverged",
                recovery: "branch.error.diverged.help"
            )

        case .currentBranch:
            Keys(
                title: "branch.error.current.title",
                cause: "branch.error.current",
                recovery: "branch.error.current.help"
            )

        case .remoteBranchExists:
            Keys(
                title: "branch.error.remoteExists.title",
                cause: "branch.error.remoteExists",
                recovery: "branch.error.remoteExists.help"
            )

        case .noWebAddress:
            Keys(
                title: "remote.error.browser.title",
                cause: "remote.error.browser",
                recovery: "remote.error.browser.help"
            )

        case .createdBranchCheckoutFailed:
            Keys(
                title: "branch.error.checkoutCreated.title",
                cause: "branch.error.checkoutCreated",
                recovery: "branch.error.checkoutCreated.help"
            )

        case .checkedOutInWorktree:
            Keys(
                title: "branch.error.inWorktree.title",
                cause: "branch.error.inWorktree",
                recovery: "branch.error.inWorktree.help"
            )

        case .trackingCheckoutFailed:
            Keys(
                title: "branch.error.checkoutTracking.title",
                cause: "branch.error.checkoutTracking",
                recovery: "branch.error.checkoutTracking.help"
            )
        }
    }

    /// 映射子模块错误的文案键。
    private static func submoduleKeys(for reason: SubmoduleFailureReason) -> Keys {
        switch reason {
        case .gitDirectoryExists:
            Keys(title: "submodule.error.gitDirectoryExists", recovery: "submodule.error.gitDirectoryExists.help")

        case .localModifications:
            Keys(title: "submodule.error.localModifications", recovery: "submodule.error.localModifications.help")

        case .nameInUse:
            Keys(title: "submodule.error.nameInUse", recovery: "submodule.error.nameInUse.help")

        case .missingRemoteURL:
            Keys(title: "submodule.error.missingRemoteURL", recovery: "submodule.error.missingRemoteURL.help")
        }
    }

    /// 映射撤销与重做错误的文案键。
    private static func undoKeys(for reason: UndoFailureReason) -> Keys {
        switch reason {
        case .repositoryChanged:
            Keys(title: "undo.error.changed", recovery: "undo.error.changed.help")

        case .untrackedFiles:
            Keys(title: "undo.error.untracked", recovery: "undo.error.untracked.help")

        case .hiddenChanges:
            Keys(title: "undo.error.hidden", recovery: "undo.error.hidden.help")

        case .operationInProgress:
            Keys(title: "undo.error.inProgress", recovery: "undo.error.inProgress.help")

        case .unresolvedConflicts:
            Keys(title: "undo.error.conflicts", recovery: "undo.error.conflicts.help")

        case .trashedItemsUnavailable:
            Keys(title: "undo.error.trash", recovery: "undo.error.trash.help")
        }
    }

    /// 映射托管服务、钥匙串与拉取请求错误的文案键。
    private static func hostingKeys(for reason: HostingFailureReason) -> Keys {
        switch reason {
        case .unauthorized:
            Keys(title: "hosting.error.unauthorized", recovery: "hosting.error.unauthorized.help")

        case .forbidden:
            Keys(title: "hosting.error.forbidden", recovery: "hosting.error.forbidden.help")

        case .rateLimited:
            Keys(title: "hosting.error.rateLimited", recovery: "hosting.error.rateLimited.help")

        case .notFound:
            Keys(title: "hosting.error.notFound", recovery: "hosting.error.notFound.help")

        case .rejected:
            Keys(title: "hosting.error.rejected", recovery: "hosting.error.rejected.help")

        case .mergeConflict:
            Keys(title: "hosting.error.mergeConflict", recovery: "hosting.error.mergeConflict.help")

        case .mergeFailed:
            Keys(title: "hosting.error.mergeFailed", recovery: "hosting.error.mergeFailed.help")

        case .server:
            Keys(title: "hosting.error.server", recovery: "hosting.error.server.help")

        case .unreachable:
            Keys(title: "hosting.error.unreachable", recovery: "hosting.error.unreachable.help")

        case .certificate:
            Keys(title: "hosting.error.certificate", recovery: "hosting.error.certificate.help")

        case .incompatible:
            Keys(title: "hosting.error.incompatible", recovery: "hosting.error.incompatible.help")

        case .authorizationExpired:
            Keys(title: "hosting.error.expired", recovery: "hosting.error.expired.help")

        case .authorizationDenied:
            Keys(title: "hosting.error.denied", recovery: "hosting.error.denied.help")

        case .differentUser:
            Keys(title: "hosting.error.differentUser", recovery: "hosting.error.differentUser.help")

        case .passwordRejected:
            Keys(title: "hosting.error.passwordRejected", recovery: "hosting.error.passwordRejected.help")

        case .clientCredentialsRequired:
            Keys(
                title: "hosting.error.clientCredentialsRequired",
                recovery: "hosting.error.clientCredentialsRequired.help"
            )

        case .passwordGrantUnsupported:
            Keys(
                title: "hosting.error.passwordGrantUnsupported",
                recovery: "hosting.error.passwordGrantUnsupported.help"
            )

        case .keychain:
            Keys(title: "hosting.error.keychain", recovery: "hosting.error.keychain.help")

        case .pullRequestBranchMismatch:
            Keys(title: "pullRequests.error.branchMismatch", recovery: "pullRequests.error.branchMismatch.help")

        case .pullRequestHeadUnavailable:
            Keys(title: "pullRequests.error.headUnavailable", recovery: "pullRequests.error.headUnavailable.help")
        }
    }

    /// 映射本地持久化存储损坏、冲突、写入失败与凭据回滚错误的文案键。
    private static func persistenceKeys(for reason: PersistenceFailureReason) -> Keys {
        switch reason {
        case .corruptedData:
            Keys(title: "storage.error.corrupted", recovery: "storage.error.corrupted.help")

        case .conflict:
            Keys(title: "storage.error.conflict", recovery: "storage.error.conflict.help")

        case .writeFailed:
            Keys(title: "storage.error.writeFailed", recovery: "storage.error.writeFailed.help")

        case .invalidBookmarkTarget:
            Keys(title: "storage.error.invalidTarget", recovery: "storage.error.invalidTarget.help")

        case .invalidAssociationAccount:
            Keys(title: "pullRequests.associate.noAccounts", recovery: nil)

        case .secretRollbackFailed:
            Keys(title: "storage.error.secretRollbackFailed", recovery: "storage.error.secretRollbackFailed.help")

        case .credentialCleanupFailed:
            Keys(
                title: "storage.error.credentialCleanupFailed",
                recovery: "storage.error.credentialCleanupFailed.help"
            )
        }
    }

    /// 映射主机目录、LFS、外部工具与导出错误的文案键。
    private static func machineKeys(for reason: MachineFailureReason) -> Keys {
        switch reason {
        case .terminalLaunch:
            Keys(title: "error.terminal", recovery: "error.terminalHelp")

        case .externalToolLaunch, .externalToolNotInstalled:
            Keys(title: "externalTool.error", recovery: "externalTool.error.help")

        case .customToolbarScript:
            Keys(title: "toolbarButtons.error", recovery: "toolbarButtons.error.help")

        case .hostAbsolutePathRequired:
            Keys(title: "hostError.absolutePath", recovery: "hostError.absolutePath.help")

        case .hostMissingDirectory:
            Keys(title: "hostError.missingDirectory", recovery: "hostError.missingDirectory.help")

        case .hostNotDirectory:
            Keys(title: "hostError.notDirectory", recovery: "hostError.notDirectory.help")

        case .hostPermissionDenied:
            Keys(title: "hostError.permission", recovery: "hostError.permission.help")

        case .hostDiskAccessDenied:
            Keys(title: "remoteError.diskAccess", recovery: "remoteError.diskAccess.help")

        case .hostLFSUnavailable:
            Keys(title: "hostError.lfsUnavailable", recovery: "hostError.lfsUnavailable.help")

        case .lfsPatternsRemain:
            Keys(title: "lfs.patternsRemain", recovery: "lfs.patternsRemain.help")

        case .partialExport:
            Keys(title: "export.error.partial", recovery: "export.error.partial.help")
        }
    }
}

// MARK: - ReferenceNameProblem

extension ReferenceNameProblem {
    /// 说明这个原因的文案键，是一整句话。
    var messageKey: String {
        switch self {
        case .leadingHyphen: "reference.name.leadingHyphen"
        case .character: "reference.name.character"
        case .sequence: "reference.name.sequence"
        case .boundary: "reference.name.boundary"
        case .component: "reference.name.component"
        case .ambiguous: "reference.name.ambiguous"
        case .other: "reference.name.other"
        }
    }
}
