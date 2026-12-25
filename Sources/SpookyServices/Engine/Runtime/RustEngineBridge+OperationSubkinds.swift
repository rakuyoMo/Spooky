import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - WorkingCopy, Files & Branch Operation Conversions

extension EngineFFI {
    /// 将领域层 ``ConflictSideLabel`` 转为 ``FfiConflictSideLabel``。
    static func toFFI(_ label: ConflictSideLabel) -> FfiConflictSideLabel {
        switch label {
        case .named(let name): .named(name: name)
        case .applied: .applied
        case .noHead: .noHead
        }
    }

    /// 将 ``FfiConflictSideLabel`` 转为领域层 ``ConflictSideLabel``。
    static func fromFFI(_ label: FfiConflictSideLabel) -> ConflictSideLabel {
        switch label {
        case .named(let name): .named(name)
        case .applied: .applied
        case .noHead: .noHead
        }
    }

    /// 将领域层 ``ConflictRestoreKind`` 转为 ``FfiConflictRestoreKind``。
    static func toFFI(_ kind: ConflictRestoreKind) -> FfiConflictRestoreKind {
        switch kind {
        case .unmerged(let itemName, let count):
            .unmerged(itemName: itemName, count: UInt64(max(0, count)))

        case .version(let side):
            .version(side: toFFI(side))

        case .ancestor:
            .ancestor
        }
    }

    /// 将 ``FfiConflictRestoreKind`` 转为领域层 ``ConflictRestoreKind``。
    static func fromFFI(_ kind: FfiConflictRestoreKind) -> ConflictRestoreKind {
        switch kind {
        case .unmerged(let itemName, let count):
            .unmerged(itemName: itemName, count: Int(count))

        case .version(let side):
            .version(fromFFI(side))

        case .ancestor:
            .ancestor
        }
    }

    /// 将领域层 ``WorkingCopyOperationKind`` 转为 ``FfiWorkingCopyOperationKind``。
    static func toFFI(_ kind: WorkingCopyOperationKind) -> FfiWorkingCopyOperationKind {
        switch kind {
        case .stage: .stage
        case .unstage: .unstage
        case .discard: .discard
        case .discardChunk: .discardChunk
        case .discardLine: .discardLine
        case .discardLines: .discardLines
        case .stageChunk: .stageChunk
        case .stageLine: .stageLine
        case .stageLines: .stageLines
        case .unstageChunk: .unstageChunk
        case .unstageLine: .unstageLine
        case .unstageLines: .unstageLines
        case .commit: .commit
        case .amend: .amend
        case .continueOperation: .continueOperation
        case .abortOperation: .abortOperation
        case .skipOperation: .skipOperation
        case .resolveConflict(let side): .resolveConflict(side: toFFI(side))
        case .restoreConflict(let restore): .restoreConflict(restore: toFFI(restore))
        }
    }

    /// 将 ``FfiWorkingCopyOperationKind`` 转为领域层 ``WorkingCopyOperationKind``。
    static func fromFFI(_ kind: FfiWorkingCopyOperationKind) -> WorkingCopyOperationKind {
        switch kind {
        case .stage: .stage
        case .unstage: .unstage
        case .discard: .discard
        case .discardChunk: .discardChunk
        case .discardLine: .discardLine
        case .discardLines: .discardLines
        case .stageChunk: .stageChunk
        case .stageLine: .stageLine
        case .stageLines: .stageLines
        case .unstageChunk: .unstageChunk
        case .unstageLine: .unstageLine
        case .unstageLines: .unstageLines
        case .commit: .commit
        case .amend: .amend
        case .continueOperation: .continueOperation
        case .abortOperation: .abortOperation
        case .skipOperation: .skipOperation
        case .resolveConflict(let side): .resolveConflict(fromFFI(side))
        case .restoreConflict(let restore): .restoreConflict(fromFFI(restore))
        }
    }

    /// 将领域层 ``FileOperationKind`` 转为 ``FfiFileOperationKind``。
    static func toFFI(_ kind: FileOperationKind) -> FfiFileOperationKind {
        switch kind {
        case .untrack: .untrack
        case .trash: .trash
        case .delete: .delete
        case .move: .move
        case .revert: .revert
        case .ignore: .ignore
        case .exclude: .exclude
        case .setAssumeUnchanged: .setAssumeUnchanged
        case .unsetAssumeUnchanged: .unsetAssumeUnchanged
        case .applyPatch: .applyPatch
        case .restoreFile: .restoreFile
        case .formatPatch: .formatPatch
        case .exportFiles: .exportFiles
        case .createArchive: .createArchive
        case .openInEditor: .openInEditor
        case .saveCopy(let fileName): .saveCopy(fileName: fileName)
        }
    }

    /// 将 ``FfiFileOperationKind`` 转为领域层 ``FileOperationKind``。
    static func fromFFI(_ kind: FfiFileOperationKind) -> FileOperationKind {
        switch kind {
        case .untrack: .untrack
        case .trash: .trash
        case .delete: .delete
        case .move: .move
        case .revert: .revert
        case .ignore: .ignore
        case .exclude: .exclude
        case .setAssumeUnchanged: .setAssumeUnchanged
        case .unsetAssumeUnchanged: .unsetAssumeUnchanged
        case .applyPatch: .applyPatch
        case .restoreFile: .restoreFile
        case .formatPatch: .formatPatch
        case .exportFiles: .exportFiles
        case .createArchive: .createArchive
        case .openInEditor: .openInEditor
        case .saveCopy(let fileName): .saveCopy(fileName: fileName)
        }
    }

    /// 将领域层 ``BranchOperationKind`` 转为 ``FfiBranchOperationKind``。
    static func toFFI(_ kind: BranchOperationKind) -> FfiBranchOperationKind {
        mapBranchCreateToFFI(kind) ?? mapBranchManageToFFI(kind)
    }

    /// 将 ``FfiBranchOperationKind`` 转为领域层 ``BranchOperationKind``。
    static func fromFFI(_ kind: FfiBranchOperationKind) -> BranchOperationKind {
        mapBranchCreateFromFFI(kind) ?? mapBranchManageFromFFI(kind)
    }

    /// 映射分支创建、检出与跟踪类操作为 FFI 枚举。
    private static func mapBranchCreateToFFI(_ kind: BranchOperationKind) -> FfiBranchOperationKind? {
        switch kind {
        case .create: .create
        case .track: .track
        case .checkoutNamed(let name): .checkoutNamed(name: name)
        case .fastForward(let name): .fastForward(name: name)
        case .setTracking: .setTracking
        case .removeTracking: .removeTracking
        case .setParent: .setParent
        case .removeParent: .removeParent
        case .delete: .delete
        case .deleteMultiple: .deleteMultiple
        case .deleteRemote: .deleteRemote
        case .deleteRemoteMultiple: .deleteRemoteMultiple
        default: nil
        }
    }

    /// 映射分支改名、归档与审查类操作为 FFI 枚举。
    private static func mapBranchManageToFFI(_ kind: BranchOperationKind) -> FfiBranchOperationKind {
        switch kind {
        case .rename: .rename
        case .renameRemote: .renameRemote
        case .pin: .pin
        case .unpin: .unpin
        case .archive: .archive
        case .unarchive: .unarchive
        case .autoArchive: .autoArchive
        case .skipAutoArchive: .skipAutoArchive
        case .markReviewed: .markReviewed
        case .updateBranch: .updateBranch
        case .resolveConflicts: .resolveConflicts
        default: .create
        }
    }

    /// 映射 FFI 分支创建、检出与跟踪类操作为领域枚举。
    private static func mapBranchCreateFromFFI(_ kind: FfiBranchOperationKind) -> BranchOperationKind? {
        switch kind {
        case .create: .create
        case .track: .track
        case .checkoutNamed(let name): .checkoutNamed(name)
        case .fastForward(let name): .fastForward(name)
        case .setTracking: .setTracking
        case .removeTracking: .removeTracking
        case .setParent: .setParent
        case .removeParent: .removeParent
        case .delete: .delete
        case .deleteMultiple: .deleteMultiple
        case .deleteRemote: .deleteRemote
        case .deleteRemoteMultiple: .deleteRemoteMultiple
        default: nil
        }
    }

    /// 映射 FFI 分支改名、归档与审查类操作为领域枚举。
    private static func mapBranchManageFromFFI(_ kind: FfiBranchOperationKind) -> BranchOperationKind {
        switch kind {
        case .rename: .rename
        case .renameRemote: .renameRemote
        case .pin: .pin
        case .unpin: .unpin
        case .archive: .archive
        case .unarchive: .unarchive
        case .autoArchive: .autoArchive
        case .skipAutoArchive: .skipAutoArchive
        case .markReviewed: .markReviewed
        case .updateBranch: .updateBranch
        case .resolveConflicts: .resolveConflicts
        default: .create
        }
    }
}

// MARK: - Tag, Remote, Sync, SVN & Rewrite Operation Conversions

extension EngineFFI {
    /// 将领域层 ``TagOperationKind`` 转为 ``FfiTagOperationKind``。
    static func toFFI(_ kind: TagOperationKind) -> FfiTagOperationKind {
        switch kind {
        case .create: .create
        case .publish: .publish
        case .delete: .delete
        case .deleteMultiple: .deleteMultiple
        case .pushAll(let remote): .pushAll(remote: remote)
        }
    }

    /// 将 ``FfiTagOperationKind`` 转为领域层 ``TagOperationKind``。
    static func fromFFI(_ kind: FfiTagOperationKind) -> TagOperationKind {
        switch kind {
        case .create: .create
        case .publish: .publish
        case .delete: .delete
        case .deleteMultiple: .deleteMultiple
        case .pushAll(let remote): .pushAll(remote: remote)
        }
    }

    // swiftformat:disable acronyms

    /// 将领域层 ``RemoteOperationKind`` 转为 ``FfiRemoteOperationKind``。
    static func toFFI(_ kind: RemoteOperationKind) -> FfiRemoteOperationKind {
        switch kind {
        case .add: .add
        case .rename: .rename
        case .remove: .remove
        case .removeMultiple: .removeMultiple
        case .editFetchURL: .editFetchUrl
        case .editPushURL: .editPushUrl
        case .unsetPushURL: .unsetPushUrl
        case .addFetchRefspec: .addFetchRefspec
        case .addPushRefspec: .addPushRefspec
        case .editFetchRefspec: .editFetchRefspec
        case .editPushRefspec: .editPushRefspec
        case .deleteFetchRefspec: .deleteFetchRefspec
        case .deletePushRefspec: .deletePushRefspec
        case .skipFetchAll: .skipFetchAll
        }
    }

    /// 将 ``FfiRemoteOperationKind`` 转为领域层 ``RemoteOperationKind``。
    static func fromFFI(_ kind: FfiRemoteOperationKind) -> RemoteOperationKind {
        switch kind {
        case .add: .add
        case .rename: .rename
        case .remove: .remove
        case .removeMultiple: .removeMultiple
        case .editFetchUrl: .editFetchURL
        case .editPushUrl: .editPushURL
        case .unsetPushUrl: .unsetPushURL
        case .addFetchRefspec: .addFetchRefspec
        case .addPushRefspec: .addPushRefspec
        case .editFetchRefspec: .editFetchRefspec
        case .editPushRefspec: .editPushRefspec
        case .deleteFetchRefspec: .deleteFetchRefspec
        case .deletePushRefspec: .deletePushRefspec
        case .skipFetchAll: .skipFetchAll
        }
    }

    // swiftformat:enable acronyms

    /// 将领域层 ``SyncOperationKind`` 转为 ``FfiSyncOperationKind``。
    static func toFFI(_ kind: SyncOperationKind) -> FfiSyncOperationKind {
        switch kind {
        case .fetch: .fetch
        case .quickFetch: .quickFetch
        case .autoFetch: .autoFetch
        case .pull: .pull
        case .quickPull: .quickPull
        case .push: .push
        case .pushHead: .pushHead
        case .quickPush: .quickPush
        case .forcePush: .forcePush
        case .pushRevision: .pushRevision
        case .publishBranch: .publishBranch
        case .sync: .sync
        case .merge: .merge
        case .quickMerge: .quickMerge
        case .rebaseHead: .rebaseHead
        case .quickRebase: .quickRebase
        }
    }

    /// 将 ``FfiSyncOperationKind`` 转为领域层 ``SyncOperationKind``。
    static func fromFFI(_ kind: FfiSyncOperationKind) -> SyncOperationKind {
        switch kind {
        case .fetch: .fetch
        case .quickFetch: .quickFetch
        case .autoFetch: .autoFetch
        case .pull: .pull
        case .quickPull: .quickPull
        case .push: .push
        case .pushHead: .pushHead
        case .quickPush: .quickPush
        case .forcePush: .forcePush
        case .pushRevision: .pushRevision
        case .publishBranch: .publishBranch
        case .sync: .sync
        case .merge: .merge
        case .quickMerge: .quickMerge
        case .rebaseHead: .rebaseHead
        case .quickRebase: .quickRebase
        }
    }

    /// 将领域层 ``SVNOperation`` 转为 ``FfiSvnOperation``。
    static func toFFI(_ op: SVNOperation) -> FfiSvnOperation {
        switch op {
        case .fetch: .fetch
        case .update: .update
        case .publish: .publish
        case .verify: .verify
        }
    }

    /// 将 ``FfiSvnOperation`` 转为领域层 ``SVNOperation``。
    static func fromFFI(_ op: FfiSvnOperation) -> SVNOperation {
        switch op {
        case .fetch: .fetch
        case .update: .update
        case .publish: .publish
        case .verify: .verify
        }
    }

    /// 将领域层 ``RewriteOperationKind`` 转为 ``FfiRewriteOperationKind``。
    static func toFFI(_ kind: RewriteOperationKind) -> FfiRewriteOperationKind {
        switch kind {
        case .revert: .revert
        case .cherryPick: .cherryPick
        case .reset: .reset
        case .checkout: .checkout
        case .rebaseOnto: .rebaseOnto
        case .squash: .squash
        case .fixup: .fixup
        case .edit: .edit
        case .reword: .reword
        case .amend: .amend
        case .drop: .drop
        case .move: .move
        case .autosquash: .autosquash
        case .restoreReflog: .restoreReflog
        }
    }

    /// 将 ``FfiRewriteOperationKind`` 转为领域层 ``RewriteOperationKind``。
    static func fromFFI(_ kind: FfiRewriteOperationKind) -> RewriteOperationKind {
        switch kind {
        case .revert: .revert
        case .cherryPick: .cherryPick
        case .reset: .reset
        case .checkout: .checkout
        case .rebaseOnto: .rebaseOnto
        case .squash: .squash
        case .fixup: .fixup
        case .edit: .edit
        case .reword: .reword
        case .amend: .amend
        case .drop: .drop
        case .move: .move
        case .autosquash: .autosquash
        case .restoreReflog: .restoreReflog
        }
    }
}
