import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - OperationDescriptor & Engine Model Conversions

extension EngineFFI {
    /// 将领域层 ``OperationDescriptor`` 扁平化转为 ``FfiOperationDescriptor``（零 JSON）。
    static func toFFI(_ descriptor: OperationDescriptor) -> FfiOperationDescriptor {
        var wraps: [FfiOperationWrap] = []
        var current = descriptor

        while true {
            switch current {
            case .undo(let inner):
                wraps.append(.undo)
                current = inner

            case .redo(let inner):
                wraps.append(.redo)
                current = inner

            default:
                return FfiOperationDescriptor(wraps: wraps, base: toFFIBase(current))
            }
        }
    }

    /// 将 ``FfiOperationDescriptor`` 还原为领域层 ``OperationDescriptor``（零 JSON）。
    static func fromFFI(_ descriptor: FfiOperationDescriptor) -> OperationDescriptor {
        var result = fromFFIBase(descriptor.base)

        for wrap in descriptor.wraps.reversed() {
            switch wrap {
            case .undo:
                result = .undo(result)

            case .redo:
                result = .redo(result)
            }
        }

        return result
    }

    /// 将非递归基础 ``OperationDescriptor`` 转为 ``FfiBaseOperationDescriptor``。
    private static func toFFIBase(_ descriptor: OperationDescriptor) -> FfiBaseOperationDescriptor {
        switch descriptor {
        case .workingCopy(let kind):
            .workingCopy(kind: toFFI(kind))

        case .files(let kind):
            .files(kind: toFFI(kind))

        case .branch(let kind):
            .branch(kind: toFFI(kind))

        case .tag(let kind):
            .tag(kind: toFFI(kind))

        case .remote(let kind):
            .remote(kind: toFFI(kind))

        case .sync(let kind):
            .sync(kind: toFFI(kind))

        case .svn(let op):
            .svn(operation: toFFI(op))

        case .rewrite(let kind):
            .rewrite(kind: toFFI(kind))

        case .stash(let kind):
            .stash(kind: toFFI(kind))

        case .submodule(let kind):
            .submodule(kind: toFFI(kind))

        case .worktree(let kind):
            .worktree(kind: toFFI(kind))

        case .lfs(let kind):
            .lfs(kind: toFFI(kind))

        case .settings(let kind):
            .settings(kind: toFFI(kind))

        case .hosting(let kind):
            .hosting(kind: toFFI(kind))

        case .read(let kind):
            .read(kind: toFFI(kind))

        case .custom(let name):
            .custom(name: name)

        case .undo, .redo:
            .custom(name: descriptor.logName)
        }
    }

    /// 将 ``FfiBaseOperationDescriptor`` 转为领域层 ``OperationDescriptor``。
    private static func fromFFIBase(_ base: FfiBaseOperationDescriptor) -> OperationDescriptor {
        switch base {
        case .workingCopy(let kind):
            .workingCopy(fromFFI(kind))

        case .files(let kind):
            .files(fromFFI(kind))

        case .branch(let kind):
            .branch(fromFFI(kind))

        case .tag(let kind):
            .tag(fromFFI(kind))

        case .remote(let kind):
            .remote(fromFFI(kind))

        case .sync(let kind):
            .sync(fromFFI(kind))

        case .svn(let op):
            .svn(fromFFI(op))

        case .rewrite(let kind):
            .rewrite(fromFFI(kind))

        case .stash(let kind):
            .stash(fromFFI(kind))

        case .submodule(let kind):
            .submodule(fromFFI(kind))

        case .worktree(let kind):
            .worktree(fromFFI(kind))

        case .lfs(let kind):
            .lfs(fromFFI(kind))

        case .settings(let kind):
            .settings(fromFFI(kind))

        case .hosting(let kind):
            .hosting(fromFFI(kind))

        case .read(let kind):
            .read(fromFFI(kind))

        case .custom(let name):
            .custom(name)
        }
    }

    /// 将领域层 ``WorkspaceProgressDescriptor`` 转为 ``FfiWorkspaceProgressDescriptor``。
    static func toFFI(_ descriptor: WorkspaceProgressDescriptor) -> FfiWorkspaceProgressDescriptor {
        switch descriptor {
        case .checkoutBranch(let name): .checkoutBranch(name: name)
        case .checkoutRevision(let reference): .checkoutRevision(reference: reference)
        case .merge: .merge
        case .rebase: .rebase
        case .svn(let op): .svn(operation: toFFI(op))
        case .reset: .reset
        case .syncPull: .syncPull
        }
    }

    /// 将 ``FfiWorkspaceProgressDescriptor`` 转为领域层 ``WorkspaceProgressDescriptor``。
    static func fromFFI(_ descriptor: FfiWorkspaceProgressDescriptor) -> WorkspaceProgressDescriptor {
        switch descriptor {
        case .checkoutBranch(let name): .checkoutBranch(name)
        case .checkoutRevision(let reference): .checkoutRevision(reference)
        case .merge: .merge
        case .rebase: .rebase
        case .svn(let op): .svn(fromFFI(op))
        case .reset: .reset
        case .syncPull: .syncPull
        }
    }

    /// 将领域层 ``UndoBlockedReason`` 转为 ``FfiUndoBlockedReason``。
    static func toFFI(_ reason: UndoBlockedReason) -> FfiUndoBlockedReason {
        switch reason {
        case .busy: .busy
        case .disconnected: .disconnected
        case .changed: .changed
        }
    }

    /// 将 ``FfiUndoBlockedReason`` 转为领域层 ``UndoBlockedReason``。
    static func fromFFI(_ reason: FfiUndoBlockedReason) -> UndoBlockedReason {
        switch reason {
        case .busy: .busy
        case .disconnected: .disconnected
        case .changed: .changed
        }
    }

    /// 将领域层 ``PostUndoEffect`` 转为 ``FfiPostUndoEffect``。
    static func toFFI(_ effect: PostUndoEffect) -> FfiPostUndoEffect {
        switch effect {
        case .selectRemote(let target, let whenSelected):
            .selectRemote(target: target, whenSelected: whenSelected)
        }
    }

    /// 将 ``FfiPostUndoEffect`` 转为领域层 ``PostUndoEffect``。
    static func fromFFI(_ effect: FfiPostUndoEffect) -> PostUndoEffect {
        switch effect {
        case .selectRemote(let target, let whenSelected):
            .selectRemote(target, whenSelected: whenSelected)
        }
    }

    /// 将 ``FfiQueueLogNote`` 转为领域层 ``ActivityLogNote``。
    static func fromFFI(_ note: FfiQueueLogNote) -> ActivityLogNote {
        switch note {
        case .queueCancelledAfterFailure(let operation):
            .queueCancelledAfterFailure(fromFFI(operation))

        case .queueSkipped:
            .queueSkipped

        case .queueCancelledDisconnected:
            .queueCancelledDisconnected

        case .autoFetchYielded(let operation):
            .autoFetchYielded(fromFFI(operation))
        }
    }
}

// MARK: - Repository Handle, Staging, Diff & Undo Snapshot Conversions

extension EngineFFI {
    /// 将 ``FfiRepositoryEngineEvent`` 转为领域层 ``RepositoryEngineEvent``。
    static func fromFFI(_ event: FfiRepositoryEngineEvent) -> RepositoryEngineEvent {
        if let mapped = mapViewStateEvent(event) {
            return mapped
        }

        return mapCoreSessionEvent(event)
    }

    /// 映射历史、比较、文件视图、储藏、Reflog、子模块、工作树、嵌套仓库、分支整理与 PR 视图状态更新事件。
    private static func mapViewStateEvent(_ event: FfiRepositoryEngineEvent) -> RepositoryEngineEvent? {
        switch event {
        case .revisionComparisonUpdated(let revision, let commitCount):
            .revisionComparisonUpdated(revision: revision, commitCount: Int(commitCount))

        case .historyUpdated(let revision, let commitCount):
            .historyUpdated(revision: revision, commitCount: Int(commitCount))

        case .fileHistoryUpdated(let revision, let commitCount):
            .fileHistoryUpdated(revision: revision, commitCount: Int(commitCount))

        case .fileContentUpdated(let revision):
            .fileContentUpdated(revision: revision)

        case .stashesUpdated(let revision, let count):
            .stashesUpdated(revision: revision, count: Int(count))

        case .reflogUpdated(let revision, let entryCount):
            .reflogUpdated(revision: revision, entryCount: Int(entryCount))

        case .submodulesUpdated(let revision, let count):
            .submodulesUpdated(revision: revision, count: Int(count))

        case .worktreesUpdated(let revision, let count):
            .worktreesUpdated(revision: revision, count: Int(count))

        case .nestedRepositoriesUpdated(let revision, let count):
            .nestedRepositoriesUpdated(revision: revision, count: Int(count))

        case .branchesReviewUpdated(let revision, let itemCount):
            .branchesReviewUpdated(revision: revision, itemCount: Int(itemCount))

        case .pullRequestsUpdated(let revision, let itemCount):
            .pullRequestsUpdated(revision: revision, itemCount: Int(itemCount))

        case .pullRequestChecksUpdated(let revision):
            .pullRequestChecksUpdated(revision: revision)

        case .pullRequestConversationUpdated(let revision):
            .pullRequestConversationUpdated(revision: revision)

        default:
            nil
        }
    }

    /// 映射仓库打开、工作区、暂存、选区、写队列、撤销、连接、设置、轮询与关闭事件。
    private static func mapCoreSessionEvent(_ event: FfiRepositoryEngineEvent) -> RepositoryEngineEvent {
        switch event {
        case .opened(let location, let generation):
            return .opened(location: fromFFI(location), generation: Int(generation))

        case .workingCopyUpdated(let revision, let entryCount):
            return .workingCopyUpdated(revision: revision, entryCount: Int(entryCount))

        case .stagingChanged(let phase, let overrides):
            var mapped: [StatusRowID: Bool] = [:]

            for (row, staged) in overrides {
                mapped[fromFFI(row)] = staged
            }

            return .stagingChanged(phase: fromFFI(phase), overrides: mapped)

        case .diffSelectionChanged(let scope, let revision, let hunk, let publishedCount):
            return .diffSelectionChanged(
                scope: scope.map(fromFFI),
                revision: UUID(uuidString: revision) ?? UUID(),
                hunk: hunk.map(fromFFI),
                publishedCount: Int(publishedCount)
            )

        case .writeQueueChanged(let location, let isIdle, let hasUserWrite, let activeOperation):
            return .writeQueueChanged(
                location: fromFFI(location),
                isIdle: isIdle,
                hasUserWrite: hasUserWrite,
                activeOperation: activeOperation.map(fromFFI)
            )

        case .undoHistoryChanged(let location, let canUndo, let canRedo):
            return .undoHistoryChanged(location: fromFFI(location), canUndo: canUndo, canRedo: canRedo)

        case .connectionStateChanged(let state):
            return .connectionStateChanged(state.map(fromFFI))

        case .settingsChanged(let settings):
            return .settingsChanged(EngineSettings(ffi: settings))

        case .pollRefreshRequested(let generation, let epoch):
            return .pollRefreshRequested(generation: Int(generation), epoch: epoch)

        case .closed(let generation):
            return .closed(generation: Int(generation))

        case .revisionComparisonUpdated,
             .historyUpdated,
             .fileHistoryUpdated,
             .fileContentUpdated,
             .stashesUpdated,
             .reflogUpdated,
             .submodulesUpdated,
             .worktreesUpdated,
             .nestedRepositoriesUpdated,
             .branchesReviewUpdated,
             .pullRequestsUpdated,
             .pullRequestChecksUpdated,
             .pullRequestConversationUpdated:
            preconditionFailure("视图状态事件已在上一步处理")
        }
    }

    // swiftformat:disable acronyms

    /// 将领域层 ``StatusRowID`` 转为 ``FfiStatusRowId``。
    static func toFFI(_ row: StatusRowID) -> FfiStatusRowId {
        FfiStatusRowId(path: row.path, kind: row.kind.ffiValue)
    }

    /// 将 ``FfiStatusRowId`` 转为领域层 ``StatusRowID``。
    static func fromFFI(_ row: FfiStatusRowId) -> StatusRowID {
        StatusRowID(path: row.path, kind: StatusEntry.Kind(ffi: row.kind))
    }

    // swiftformat:enable acronyms

    /// 将 ``FfiStagingPhase`` 转为领域层 ``StagingPhase``。
    static func fromFFI(_ phase: FfiStagingPhase) -> StagingPhase {
        switch phase {
        case .idle: .idle
        case .waiting: .waiting
        case .running: .running
        }
    }

    /// 将领域层 ``RemoteConnectionState`` 转为 ``FfiSshConnectionState``。
    static func toFFI(_ state: RemoteConnectionState) -> FfiSshConnectionState {
        switch state {
        case .connecting: .connecting
        case .connected: .connected
        case .reconnecting: .reconnecting
        case .unavailable: .unavailable
        }
    }

    /// 将 ``FfiSshConnectionState`` 转为领域层 ``RemoteConnectionState``。
    static func fromFFI(_ state: FfiSshConnectionState) -> RemoteConnectionState {
        switch state {
        case .connecting: .connecting
        case .connected: .connected
        case .reconnecting: .reconnecting
        case .unavailable: .unavailable
        }
    }

    /// 将领域层 ``StatusEntry`` 转为 ``FfiStatusEntry``。
    static func toFFI(_ entry: StatusEntry) -> FfiStatusEntry {
        entry.ffiValue
    }

    /// 将 ``FfiStatusEntry`` 转为领域层 ``StatusEntry``。
    static func fromFFI(_ entry: FfiStatusEntry) -> StatusEntry {
        StatusEntry(ffi: entry)
    }

    /// 将领域层 ``RepositoryState`` 转为 ``FfiRepositoryState``。
    static func toFFI(_ state: RepositoryState) -> FfiRepositoryState {
        FfiRepositoryState(
            headBranch: state.headBranch,
            head: state.head,
            references: state.references,
            peeledReferences: state.peeledReferences,
            branchSettings: state.branchSettings.map {
                FfiBranchSetting(branch: $0.branch, key: $0.key, value: $0.value)
            },
            stashes: state.stashes.map {
                FfiStashRecord(id: $0.id, message: $0.message, untracked: $0.untracked)
            },
            index: state.index,
            worktree: state.worktree,
            entries: state.entries.map(toFFI)
        )
    }

    /// 将 ``FfiRepositoryState`` 转为领域层 ``RepositoryState``。
    static func fromFFI(_ state: FfiRepositoryState) -> RepositoryState {
        RepositoryState(
            headBranch: state.headBranch,
            head: state.head,
            references: state.references,
            peeledReferences: state.peeledReferences,
            branchSettings: state.branchSettings.map {
                BranchSetting(branch: $0.branch, key: $0.key, value: $0.value)
            },
            stashes: state.stashes.map {
                StashRecord(id: $0.id, message: $0.message, untracked: $0.untracked)
            },
            index: state.index,
            worktree: state.worktree,
            entries: state.entries.map(fromFFI)
        )
    }

    /// 将领域层 ``TrashedItem`` 转为 ``FfiTrashedItem``。
    static func toFFI(_ item: TrashedItem) -> FfiTrashedItem {
        FfiTrashedItem(path: item.path, location: item.location)
    }

    /// 将 ``FfiTrashedItem`` 转为领域层 ``TrashedItem``。
    static func fromFFI(_ item: FfiTrashedItem) -> TrashedItem {
        TrashedItem(path: item.path, location: item.location)
    }

    /// 将领域层 ``DiffSide`` 转为 ``FfiDiffSide``。
    static func toFFI(_ side: DiffSide) -> FfiDiffSide {
        switch side {
        case .staged: .staged
        case .unstaged: .unstaged
        }
    }

    /// 将 ``FfiDiffSide`` 转为领域层 ``DiffSide``。
    static func fromFFI(_ side: FfiDiffSide) -> DiffSide {
        switch side {
        case .staged: .staged
        case .unstaged: .unstaged
        }
    }

    /// 将 ``FfiDiffHunkAddress`` 转为领域层 ``DiffHunkAddress``。
    static func fromFFI(_ address: FfiDiffHunkAddress) -> DiffHunkAddress {
        // swiftformat:disable:next acronyms
        DiffHunkAddress(fileID: Int(address.fileId), hunkID: Int(address.hunkId))
    }

    /// 将 ``FfiDiffSelectionScope`` 转为领域层 ``DiffSelectionScope``。
    static func fromFFI(_ scope: FfiDiffSelectionScope) -> DiffSelectionScope {
        DiffSelectionScope(row: fromFFI(scope.row), side: fromFFI(scope.side))
    }
}
