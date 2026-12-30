import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Stash, Submodule, Worktree, LFS, Settings, Hosting & Read Conversions

extension EngineFFI {
    /// 将领域层 ``StashOperationKind`` 转为 ``FfiStashOperationKind``。
    static func toFFI(_ kind: StashOperationKind) -> FfiStashOperationKind {
        switch kind {
        case .save: .save
        case .snapshot: .snapshot
        case .apply: .apply
        case .applyFile: .applyFile
        case .delete: .delete
        case .deleteMultiple: .deleteMultiple
        }
    }

    /// 将 ``FfiStashOperationKind`` 转为领域层 ``StashOperationKind``。
    static func fromFFI(_ kind: FfiStashOperationKind) -> StashOperationKind {
        switch kind {
        case .save: .save
        case .snapshot: .snapshot
        case .apply: .apply
        case .applyFile: .applyFile
        case .delete: .delete
        case .deleteMultiple: .deleteMultiple
        }
    }

    // swiftformat:disable acronyms

    /// 将领域层 ``SubmoduleOperationKind`` 转为 ``FfiSubmoduleOperationKind``。
    static func toFFI(_ kind: SubmoduleOperationKind) -> FfiSubmoduleOperationKind {
        switch kind {
        case .add: .add
        case .fetch: .fetch
        case .fetchAll: .fetchAll
        case .update: .update
        case .updateAll: .updateAll
        case .initialize: .initialize
        case .synchronize: .synchronize
        case .editURL: .editUrl
        case .setFetchMode(let isUnset): .setFetchMode(isUnset: isUnset)
        case .setIgnoreMode(let isUnset): .setIgnoreMode(isUnset: isUnset)
        case .setUpdateStrategy(let isUnset): .setUpdateStrategy(isUnset: isUnset)
        case .checkoutRevision: .checkoutRevision
        case .move: .move
        case .rename: .rename
        case .delete: .delete
        case .repair: .repair
        }
    }

    /// 将 ``FfiSubmoduleOperationKind`` 转为领域层 ``SubmoduleOperationKind``。
    static func fromFFI(_ kind: FfiSubmoduleOperationKind) -> SubmoduleOperationKind {
        switch kind {
        case .add: .add
        case .fetch: .fetch
        case .fetchAll: .fetchAll
        case .update: .update
        case .updateAll: .updateAll
        case .initialize: .initialize
        case .synchronize: .synchronize
        case .editUrl: .editURL
        case .setFetchMode(let isUnset): .setFetchMode(isUnset: isUnset)
        case .setIgnoreMode(let isUnset): .setIgnoreMode(isUnset: isUnset)
        case .setUpdateStrategy(let isUnset): .setUpdateStrategy(isUnset: isUnset)
        case .checkoutRevision: .checkoutRevision
        case .move: .move
        case .rename: .rename
        case .delete: .delete
        case .repair: .repair
        }
    }

    // swiftformat:enable acronyms

    /// 将领域层 ``WorktreeOperationKind`` 转为 ``FfiWorktreeOperationKind``。
    static func toFFI(_ kind: WorktreeOperationKind) -> FfiWorktreeOperationKind {
        switch kind {
        case .add: .add
        case .move: .move
        case .remove: .remove
        case .repair: .repair
        }
    }

    /// 将 ``FfiWorktreeOperationKind`` 转为领域层 ``WorktreeOperationKind``。
    static func fromFFI(_ kind: FfiWorktreeOperationKind) -> WorktreeOperationKind {
        switch kind {
        case .add: .add
        case .move: .move
        case .remove: .remove
        case .repair: .repair
        }
    }

    /// 将领域层 ``LFSOperationKind`` 转为 ``FfiLfsOperationKind``。
    static func toFFI(_ kind: LFSOperationKind) -> FfiLfsOperationKind {
        switch kind {
        case .enable: .enable
        case .update: .update
        case .track: .track
        case .remove: .remove
        case .fetch: .fetch
        case .pull: .pull
        case .push: .push
        }
    }

    /// 将 ``FfiLfsOperationKind`` 转为领域层 ``LFSOperationKind``。
    static func fromFFI(_ kind: FfiLfsOperationKind) -> LFSOperationKind {
        switch kind {
        case .enable: .enable
        case .update: .update
        case .track: .track
        case .remove: .remove
        case .fetch: .fetch
        case .pull: .pull
        case .push: .push
        }
    }

    /// 将领域层 ``SettingsOperationKind`` 转为 ``FfiSettingsOperationKind``。
    static func toFFI(_ kind: SettingsOperationKind) -> FfiSettingsOperationKind {
        switch kind {
        case .write: .write
        case .editDescription: .editDescription
        case .editIdentity: .editIdentity
        case .clearIdentity: .clearIdentity
        case .applyProfile: .applyProfile
        case .setGlobalUser: .setGlobalUser
        case .openMergeTool: .openMergeTool
        }
    }

    /// 将 ``FfiSettingsOperationKind`` 转为领域层 ``SettingsOperationKind``。
    static func fromFFI(_ kind: FfiSettingsOperationKind) -> SettingsOperationKind {
        switch kind {
        case .write: .write
        case .editDescription: .editDescription
        case .editIdentity: .editIdentity
        case .clearIdentity: .clearIdentity
        case .applyProfile: .applyProfile
        case .setGlobalUser: .setGlobalUser
        case .openMergeTool: .openMergeTool
        }
    }

    /// 将领域层 ``PullRequestOperationKind`` 转为 ``FfiPullRequestOperationKind``。
    static func toFFI(_ kind: PullRequestOperationKind) -> FfiPullRequestOperationKind {
        switch kind {
        case .load: .load
        case .loadDetail: .loadDetail
        case .create(let instance): .create(instance: instance.map(toFFI))
        case .edit(let instance, let reference): .edit(instance: toFFI(instance), reference: reference)
        case .comment(let instance): .comment(instance: toFFI(instance))
        case .editComment: .editComment
        case .replyComment: .replyComment
        case .deleteComment(let instance): .deleteComment(instance: toFFI(instance))
        case .editDescription: .editDescription
        case .editTitle: .editTitle
        case .close(let instance): .close(instance: toFFI(instance))
        case .accept(let instance): .accept(instance: toFFI(instance))
        case .fetchHead(let reference): .fetchHead(reference: reference)
        case .checkout: .checkout
        }
    }

    /// 将 ``FfiPullRequestOperationKind`` 转为领域层 ``PullRequestOperationKind``。
    static func fromFFI(_ kind: FfiPullRequestOperationKind) -> PullRequestOperationKind {
        switch kind {
        case .load: .load
        case .loadDetail: .loadDetail
        case .create(let instance): .create(instance: instance.map(fromFFI))
        case .edit(let instance, let reference): .edit(instance: fromFFI(instance), reference: reference)
        case .comment(let instance): .comment(instance: fromFFI(instance))
        case .editComment: .editComment
        case .replyComment: .replyComment
        case .deleteComment(let instance): .deleteComment(instance: fromFFI(instance))
        case .editDescription: .editDescription
        case .editTitle: .editTitle
        case .close(let instance): .close(instance: fromFFI(instance))
        case .accept(let instance): .accept(instance: fromFFI(instance))
        case .fetchHead(let reference): .fetchHead(reference: reference)
        case .checkout: .checkout
        }
    }

    /// 将领域层 ``HostingOperationKind`` 转为 ``FfiHostingOperationKind``。
    static func toFFI(_ kind: HostingOperationKind) -> FfiHostingOperationKind {
        switch kind {
        case .verifyAccount: .verifyAccount
        case .loadOwners: .loadOwners
        case .checkRepositoryName: .checkRepositoryName
        case .publishRepository: .publishRepository
        case .publishPush: .publishPush
        case .loadChecks: .loadChecks
        case .loadCheckLog: .loadCheckLog
        case .loadCheckSteps: .loadCheckSteps
        case .loadLabels: .loadLabels
        case .loadIssues: .loadIssues
        case .loadMembers: .loadMembers
        case .addLabel(let name): .addLabel(name: name)
        case .removeLabel(let name): .removeLabel(name: name)
        case .createLabel: .createLabel
        case .loadMergeOptions: .loadMergeOptions
        case .pullRequest(let prKind, let service):
            .pullRequest(kind: toFFI(prKind), service: toFFI(service))
        }
    }

    /// 将 ``FfiHostingOperationKind`` 转为领域层 ``HostingOperationKind``。
    static func fromFFI(_ kind: FfiHostingOperationKind) -> HostingOperationKind {
        switch kind {
        case .verifyAccount: .verifyAccount
        case .loadOwners: .loadOwners
        case .checkRepositoryName: .checkRepositoryName
        case .publishRepository: .publishRepository
        case .publishPush: .publishPush
        case .loadChecks: .loadChecks
        case .loadCheckLog: .loadCheckLog
        case .loadCheckSteps: .loadCheckSteps
        case .loadLabels: .loadLabels
        case .loadIssues: .loadIssues
        case .loadMembers: .loadMembers
        case .addLabel(let name): .addLabel(name)
        case .removeLabel(let name): .removeLabel(name)
        case .createLabel: .createLabel
        case .loadMergeOptions: .loadMergeOptions
        case .pullRequest(let prKind, let service):
            .pullRequest(fromFFI(prKind), service: fromFFI(service))
        }
    }

    /// 将领域层 ``ReadOperationKind`` 转为 ``FfiReadOperationKind``。
    static func toFFI(_ kind: ReadOperationKind) -> FfiReadOperationKind {
        switch kind {
        case .status: .status
        case .commits: .commits
        case .commitCount: .commitCount
        case .branches: .branches
        case .remotes: .remotes
        case .tags: .tags
        case .stashes: .stashes
        case .submodules: .submodules
        case .worktrees: .worktrees
        case .nestedRepositories: .nestedRepositories
        case .stagedDiff: .stagedDiff
        case .unstagedDiff: .unstagedDiff
        case .blob: .blob
        case .blame: .blame
        case .commitDiffs: .commitDiffs
        }
    }

    /// 将 ``FfiReadOperationKind`` 转为领域层 ``ReadOperationKind``。
    static func fromFFI(_ kind: FfiReadOperationKind) -> ReadOperationKind {
        switch kind {
        case .status: .status
        case .commits: .commits
        case .commitCount: .commitCount
        case .branches: .branches
        case .remotes: .remotes
        case .tags: .tags
        case .stashes: .stashes
        case .submodules: .submodules
        case .worktrees: .worktrees
        case .nestedRepositories: .nestedRepositories
        case .stagedDiff: .stagedDiff
        case .unstagedDiff: .unstagedDiff
        case .blob: .blob
        case .blame: .blame
        case .commitDiffs: .commitDiffs
        }
    }
}
