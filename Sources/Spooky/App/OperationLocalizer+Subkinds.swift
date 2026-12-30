import Foundation
import SpookyDomain

// MARK: - Subkind Localization

extension OperationLocalizer {
    /// 渲染工作区操作名称。
    static func workingCopyTitle(_ kind: WorkingCopyOperationKind) -> String {
        switch kind {
        case .stage: AppLocalization.text("working.stage")
        case .unstage: AppLocalization.text("working.unstage")
        case .discard: AppLocalization.text("working.discard")
        case .discardChunk: AppLocalization.text("working.discardChunk")
        case .discardLine: AppLocalization.text("working.discardLine")
        case .discardLines: AppLocalization.text("working.discardLines")
        case .stageChunk: AppLocalization.text("working.stageChunk")
        case .stageLine: AppLocalization.text("working.stageLine")
        case .stageLines: AppLocalization.text("working.stageLines")
        case .unstageChunk: AppLocalization.text("working.unstageChunk")
        case .unstageLine: AppLocalization.text("working.unstageLine")
        case .unstageLines: AppLocalization.text("working.unstageLines")
        case .commit: AppLocalization.text("working.commit")
        case .amend: AppLocalization.text("working.amend")
        case .continueOperation: AppLocalization.text("working.continue")
        case .abortOperation: AppLocalization.text("working.abort")
        case .skipOperation: AppLocalization.text("working.skip")
        case .resolveConflict(let side):
            AppLocalization.text("conflict.resolveUsingVersion", conflictSide(side))
        case .restoreConflict(let restore):
            conflictRestoreTitle(restore)
        }
    }

    /// 渲染冲突恢复操作的标题。
    private static func conflictRestoreTitle(_ restore: ConflictRestoreKind) -> String {
        switch restore {
        case .unmerged(let itemName, let count):
            if count == 1, let itemName {
                AppLocalization.text("conflict.restoreUnmerged.one", itemName)
            } else if count > 1 {
                AppLocalization.text("conflict.restoreUnmerged.many", count)
            } else {
                AppLocalization.text("conflict.restoreUnmerged")
            }

        case .version(.applied):
            AppLocalization.text("conflict.restoreVersion.applied")

        case .version(let side):
            AppLocalization.text("conflict.restoreVersion", conflictSide(side))

        case .ancestor:
            AppLocalization.text("conflict.restoreAncestor")
        }
    }

    /// 渲染文件级操作与导出名称。
    static func fileTitle(_ kind: FileOperationKind) -> String {
        switch kind {
        case .untrack: AppLocalization.text("files.untrack")
        case .trash: AppLocalization.text("files.trash")
        case .delete: AppLocalization.text("files.delete")
        case .move: AppLocalization.text("files.move")
        case .revert: AppLocalization.text("files.revert")
        case .ignore: AppLocalization.text("files.ignore")
        case .exclude: AppLocalization.text("files.exclude")
        case .setAssumeUnchanged: AppLocalization.text("files.assumeUnchanged.set")
        case .unsetAssumeUnchanged: AppLocalization.text("files.assumeUnchanged.unset")
        case .applyPatch: AppLocalization.text("files.applyPatch")
        case .restoreFile: AppLocalization.text("fileHistory.restoreTitle")
        case .formatPatch: AppLocalization.text("patch.formatPatch")
        case .exportFiles: AppLocalization.text("export.files")
        case .createArchive: AppLocalization.text("export.createArchive")
        case .openInEditor: AppLocalization.text("repositorySettings.openInEditor")
        case .saveCopy(let fileName): AppLocalization.text("externalTool.saveCopy", fileName)
        }
    }

    /// 渲染分支操作名称。
    static func branchTitle(_ kind: BranchOperationKind) -> String {
        switch kind {
        case .create: AppLocalization.text("branch.create")
        case .track: AppLocalization.text("branch.track")
        case .checkoutNamed(let name): AppLocalization.text("branch.checkoutNamed", name)
        case .fastForward(let name): AppLocalization.text("branch.fastForward", name)
        case .setTracking: AppLocalization.text("branch.tracking.set")
        case .removeTracking: AppLocalization.text("branch.tracking.remove")
        case .setParent: AppLocalization.text("branch.parent.set")
        case .removeParent: AppLocalization.text("branch.parent.remove")
        case .delete: AppLocalization.text("branch.delete")
        case .deleteMultiple: AppLocalization.text("branch.deleteMultiple")
        case .deleteRemote: AppLocalization.text("branch.deleteRemote")
        case .deleteRemoteMultiple: AppLocalization.text("branch.deleteRemoteMultiple")
        case .rename: AppLocalization.text("branch.rename")
        case .renameRemote: AppLocalization.text("branch.renameRemote")
        default: branchReviewTitle(kind)
        }
    }

    /// 渲染分支整理、固定与归档操作名称。
    private static func branchReviewTitle(_ kind: BranchOperationKind) -> String {
        switch kind {
        case .pin: AppLocalization.text("branch.pin")
        case .unpin: AppLocalization.text("branch.unpin")
        case .archive: AppLocalization.text("branch.archive")
        case .unarchive: AppLocalization.text("branch.unarchive")
        case .autoArchive: AppLocalization.text("review.autoArchive")
        case .skipAutoArchive: AppLocalization.text("review.skipAutoArchive")
        case .markReviewed: AppLocalization.text("review.markReviewed")
        case .updateBranch: AppLocalization.text("review.updateBranch")
        case .resolveConflicts: AppLocalization.text("review.resolveConflicts")
        default: ""
        }
    }

    /// 渲染标签操作名称。
    static func tagTitle(_ kind: TagOperationKind) -> String {
        switch kind {
        case .create: AppLocalization.text("tag.create.submit")
        case .publish: AppLocalization.text("tag.publish")
        case .delete: AppLocalization.text("tag.delete")
        case .deleteMultiple: AppLocalization.text("tag.deleteMultiple")
        case .pushAll(let remote): AppLocalization.text("tag.pushAll", remote)
        }
    }

    /// 渲染远端配置操作名称。
    static func remoteTitle(_ kind: RemoteOperationKind) -> String {
        switch kind {
        case .add: AppLocalization.text("remote.add.submit")
        case .rename: AppLocalization.text("remote.rename")
        case .remove: AppLocalization.text("remote.delete.submit")
        case .removeMultiple: AppLocalization.text("remote.deleteMultiple.submit")
        case .editFetchURL: AppLocalization.text("remote.fetchURL.edit")
        case .editPushURL: AppLocalization.text("remote.pushURL.edit")
        case .unsetPushURL: AppLocalization.text("remote.pushURL.unset")
        case .addFetchRefspec: AppLocalization.text("remote.refspec.addFetch")
        case .addPushRefspec: AppLocalization.text("remote.refspec.addPush")
        case .editFetchRefspec: AppLocalization.text("remote.refspec.editFetch")
        case .editPushRefspec: AppLocalization.text("remote.refspec.editPush")
        case .deleteFetchRefspec: AppLocalization.text("remote.refspec.deleteFetch")
        case .deletePushRefspec: AppLocalization.text("remote.refspec.deletePush")
        case .skipFetchAll: AppLocalization.text("remote.skipFetchAll.title")
        }
    }

    /// 渲染同步与传输操作名称。
    static func syncTitle(_ kind: SyncOperationKind) -> String {
        switch kind {
        case .fetch: AppLocalization.text("sync.fetch")
        case .quickFetch: AppLocalization.text("sync.quickFetch")
        case .autoFetch: AppLocalization.text("sync.autoFetch")
        case .pull: AppLocalization.text("sync.pull")
        case .quickPull: AppLocalization.text("sync.quickPull")
        case .push: AppLocalization.text("sync.push")
        case .pushHead: AppLocalization.text("sync.pushHead")
        case .quickPush: AppLocalization.text("sync.quickPush")
        case .forcePush: AppLocalization.text("sync.forcePush")
        case .pushRevision: AppLocalization.text("sync.pushRevision")
        case .publishBranch: AppLocalization.text("sync.publish")
        case .sync: AppLocalization.text("sync.sync")
        case .merge: AppLocalization.text("sync.merge")
        case .quickMerge: AppLocalization.text("sync.quickMerge")
        case .rebaseHead: AppLocalization.text("sync.rebaseHead")
        case .quickRebase: AppLocalization.text("sync.quickRebase")
        }
    }

    /// 渲染历史改写操作名称。
    static func rewriteTitle(_ kind: RewriteOperationKind) -> String {
        switch kind {
        case .revert: AppLocalization.text("rewrite.revert.title")
        case .cherryPick: AppLocalization.text("rewrite.cherryPick")
        case .reset: AppLocalization.text("rewrite.reset")
        case .checkout: AppLocalization.text("rewrite.checkout")
        case .rebaseOnto: AppLocalization.text("rewrite.rebaseOnto")
        case .squash: AppLocalization.text("rewrite.squash")
        case .fixup: AppLocalization.text("rewrite.fixup")
        case .edit: AppLocalization.text("rewrite.edit")
        case .reword: AppLocalization.text("rewrite.reword")
        case .amend: AppLocalization.text("rewrite.amend")
        case .drop: AppLocalization.text("rewrite.drop")
        case .move: AppLocalization.text("rewrite.move")
        case .autosquash: AppLocalization.text("rewrite.autosquash")
        case .restoreReflog: AppLocalization.text("reflog.restore.title")
        }
    }

    /// 渲染储藏操作名称。
    static func stashTitle(_ kind: StashOperationKind) -> String {
        switch kind {
        case .save: AppLocalization.text("stash.save")
        case .snapshot: AppLocalization.text("stash.snapshot")
        case .apply: AppLocalization.text("stash.apply")
        case .applyFile: AppLocalization.text("stash.applyFile")
        case .delete: AppLocalization.text("stash.delete")
        case .deleteMultiple: AppLocalization.text("stash.deleteStashes")
        }
    }

    /// 渲染子模块操作名称。
    static func submoduleTitle(_ kind: SubmoduleOperationKind) -> String {
        switch kind {
        case .add: AppLocalization.text("submodule.add")
        case .fetch: AppLocalization.text("submodule.fetch")
        case .fetchAll: AppLocalization.text("submodule.fetchAll")
        case .update: AppLocalization.text("submodule.update")
        case .updateAll: AppLocalization.text("submodule.updateAll")
        case .initialize: AppLocalization.text("submodule.initialize")
        case .synchronize: AppLocalization.text("submodule.synchronize")
        case .editURL: AppLocalization.text("submodule.editURL")
        case .setFetchMode(let isUnset):
            AppLocalization.text(isUnset ? "submodule.unsetFetchMode" : "submodule.setFetchMode")
        case .setIgnoreMode(let isUnset):
            AppLocalization.text(isUnset ? "submodule.unsetIgnoreMode" : "submodule.setIgnoreMode")
        case .setUpdateStrategy(let isUnset):
            AppLocalization.text(isUnset ? "submodule.unsetUpdateStrategy" : "submodule.setUpdateStrategy")
        case .checkoutRevision: AppLocalization.text("submodule.checkoutSubmoduleRevision")
        case .move: AppLocalization.text("submodule.move")
        case .rename: AppLocalization.text("submodule.rename")
        case .delete: AppLocalization.text("submodule.deleteSubmodules")
        case .repair: AppLocalization.text("submodule.repair")
        }
    }

    /// 渲染工作树操作名称。
    static func worktreeTitle(_ kind: WorktreeOperationKind) -> String {
        switch kind {
        case .add: AppLocalization.text("worktree.add")
        case .move: AppLocalization.text("worktree.move")
        case .remove: AppLocalization.text("worktree.remove")
        case .repair: AppLocalization.text("worktree.repair")
        }
    }

    /// 渲染 Git LFS 操作名称。
    static func lfsTitle(_ kind: LFSOperationKind) -> String {
        switch kind {
        case .enable: AppLocalization.text("lfs.enable")
        case .update: AppLocalization.text("lfs.update")
        case .track: AppLocalization.text("lfs.track")
        case .remove: AppLocalization.text("lfs.remove.title")
        case .fetch: AppLocalization.text("lfs.fetch")
        case .pull: AppLocalization.text("lfs.pull")
        case .push: AppLocalization.text("lfs.push")
        }
    }

    /// 渲染设置与工具操作名称。
    static func settingsTitle(_ kind: SettingsOperationKind) -> String {
        switch kind {
        case .write: AppLocalization.text("repositorySettings.write")
        case .editDescription: AppLocalization.text("bookmarks.description.edit")
        case .editIdentity: AppLocalization.text("bookmarks.identity.edit")
        case .clearIdentity: AppLocalization.text("bookmarks.detail.unset")
        case .applyProfile: AppLocalization.text("profiles.apply")
        case .setGlobalUser: AppLocalization.text("quickActions.setGlobalUser")
        case .openMergeTool: AppLocalization.text("externalTool.openMergeTool")
        }
    }

    /// 渲染托管服务与拉取请求操作名称。
    static func hostingTitle(_ kind: HostingOperationKind) -> String {
        switch kind {
        case .verifyAccount: AppLocalization.text("accounts.verify.title")
        case .loadOwners: AppLocalization.text("publish.loadOwners.title")
        case .checkRepositoryName: AppLocalization.text("publish.checkName.title")
        case .publishRepository: AppLocalization.text("publish.title")
        case .publishPush: AppLocalization.text("publish.push.title")
        case .loadChecks: AppLocalization.text("pullRequests.loadChecks.title")
        case .loadCheckLog: AppLocalization.text("pullRequests.loadCheckLog.title")
        case .loadCheckSteps: AppLocalization.text("pullRequests.loadCheckSteps.title")
        case .loadLabels: AppLocalization.text("pullRequests.loadLabels.title")
        case .loadIssues: AppLocalization.text("pullRequests.loadIssues.title")
        case .loadMembers: AppLocalization.text("pullRequests.loadMembers.title")
        case .addLabel(let name): AppLocalization.text("pullRequests.addLabel.title", name)
        case .removeLabel(let name): AppLocalization.text("pullRequests.removeLabel.title", name)
        case .createLabel: AppLocalization.text("pullRequests.createLabel.title")
        case .loadMergeOptions: AppLocalization.text("pullRequests.loadMergeOptions.title")
        case .pullRequest(let operation, let service):
            pullRequestTitle(operation, service: service)
        }
    }

    /// 渲染只读操作名称。
    static func readTitle(_ kind: ReadOperationKind) -> String {
        switch kind {
        case .status: AppLocalization.text("activity.read.status")
        case .commits: AppLocalization.text("activity.read.commits")
        case .commitCount: AppLocalization.text("activity.read.commitCount")
        case .branches: AppLocalization.text("activity.read.branches")
        case .remotes: AppLocalization.text("activity.read.remotes")
        case .tags: AppLocalization.text("activity.read.tags")
        case .stashes: AppLocalization.text("activity.read.stashes")
        case .submodules: AppLocalization.text("activity.read.submodules")
        case .worktrees: AppLocalization.text("activity.read.worktrees")
        case .nestedRepositories: AppLocalization.text("activity.read.nestedRepositories")
        case .stagedDiff: AppLocalization.text("activity.read.stagedDiff")
        case .unstagedDiff: AppLocalization.text("activity.read.unstagedDiff")
        case .blob: AppLocalization.text("activity.read.blob")
        case .blame: AppLocalization.text("activity.read.blame")
        case .commitDiffs: AppLocalization.text("activity.read.commitDiffs")
        }
    }

    /// 按托管服务术语（PR / MR）渲染请求操作名称。
    private static func pullRequestTitle(_ operation: PullRequestOperationKind, service: HostingService) -> String {
        let prefix = service == .gitlab ? "mr." : "pr."

        return switch operation {
        case .load:
            AppLocalization.text(prefix + "load.title")

        case .loadDetail:
            AppLocalization.text(prefix + "loadDetail.title")

        case .create(let instance):
            AppLocalization.text(prefix + "create.title", instance.map(serviceTitle) ?? "")

        case .edit(let instance, let ref):
            AppLocalization.text(prefix + "edit.title", serviceTitle(instance), ref)

        case .comment(let instance):
            AppLocalization.text(prefix + "comment.title", serviceTitle(instance))

        case .editComment:
            AppLocalization.text(prefix + "editComment.title")

        case .replyComment:
            AppLocalization.text(prefix + "replyComment.title")

        case .deleteComment(let instance):
            AppLocalization.text(prefix + "deleteComment.title", serviceTitle(instance))

        case .editDescription:
            AppLocalization.text(prefix + "editDescription.title")

        case .editTitle:
            AppLocalization.text(prefix + "editTitle.title")

        case .close(let instance):
            AppLocalization.text(prefix + "close.title", serviceTitle(instance))

        case .accept(let instance):
            AppLocalization.text(prefix + "accept.title", serviceTitle(instance))

        case .fetchHead(let ref):
            AppLocalization.text(prefix + "fetchHead.title", ref)

        case .checkout:
            AppLocalization.text(prefix + "checkout.title")
        }
    }

    /// 渲染托管服务实例名称（GitHub / GitLab / 私有部署 GitLab）。
    static func serviceTitle(_ instance: HostingInstance) -> String {
        switch instance.service {
        case .github:
            AppLocalization.text("accounts.kind.github")

        case .gitlab:
            AppLocalization.text(instance.isSelfManaged ? "accounts.kind.gitlabSelfManaged" : "accounts.kind.gitlab")
        }
    }
}
