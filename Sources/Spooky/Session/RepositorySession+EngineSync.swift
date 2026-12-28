import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - Engine Synchronization & Fast Refresh

extension RepositorySession {
    /// 递增引擎状态修订号，通知订阅计算属性的 SwiftUI 视图重求值。
    func bumpEngineRevision() {
        engineStateRevision &+= 1
    }

    /// 触发跨窗口写队列与当前会话仓位的 `@Observable` 依赖追踪。
    func touchWriteQueue() {
        _ = repository.map {
            _ = engine.writeQueue.executing(in: $0)
            _ = engine.writeQueue.hasUserWrite(in: $0)
        }
    }

    /// 仅将轻量草稿与提交锁定标量同步回 `@Observable` 属性，避免拷贝上下文、SVN 远端与提交配置。
    func syncCommitDraftFromEngine() {
        let draft = engineHandle.commitDraftState

        withEngineSync {
            syncCommitDraftFields(from: draft)
        }

        bumpEngineRevision()
    }

    /// 在应用上下文后同步草稿与待消解冲突路径集合，不拷贝 SVN 远端与提交配置。
    func syncCommitContextFromEngine() {
        let draft = engineHandle.commitDraftState
        let pending = engineHandle.pendingResolvedPaths

        withEngineSync {
            syncCommitDraftFields(from: draft)

            if pendingResolvedPaths != pending {
                pendingResolvedPaths = pending
            }
        }

        bumpEngineRevision()
    }

    /// 仅将生效提交配置同步回 `@Observable` 属性。
    func syncCommitConfigurationFromEngine() {
        let configuration = engineHandle.commitConfiguration

        withEngineSync {
            if commitConfiguration != configuration {
                commitConfiguration = configuration
            }
        }

        bumpEngineRevision()
    }

    /// 仅将本机 `git-svn` 远端列表与待核对远端同步回 `@Observable` 属性。
    func syncSVNRemotesFromEngine() {
        let state = engineHandle.svnRemotesState

        withEngineSync {
            if svnRemotes != state.remotes {
                svnRemotes = state.remotes
            }

            if pendingSVNRemote != state.pendingRemote {
                pendingSVNRemote = state.pendingRemote
            }
        }

        bumpEngineRevision()
    }

    /// 将无头提交状态同步回 `@Observable` 属性，不触发 `didSet` 回写循环。
    func syncCommitStateFromEngine() {
        let snapshot = engineHandle.commitState

        withEngineSync {
            syncCommitDraftFields(from: HeadlessCommitDraftSnapshot(
                commitSubject: snapshot.commitSubject,
                commitBody: snapshot.commitBody,
                amend: snapshot.amend,
                originalDraft: snapshot.originalDraft,
                skipHooks: snapshot.skipHooks,
                isCommitting: snapshot.isCommitting,
                showsCommitProgress: snapshot.showsCommitProgress
            ))
            syncCommitExecutionFields(from: snapshot)
        }

        bumpEngineRevision()
    }

    /// 同步提交草稿、修补状态、钩子选项与提交中锁定状态。
    private func syncCommitDraftFields(from snapshot: HeadlessCommitDraftSnapshot) {
        if commitSubject != snapshot.commitSubject {
            commitSubject = snapshot.commitSubject
        }

        if commitBody != snapshot.commitBody {
            commitBody = snapshot.commitBody
        }

        if amend != snapshot.amend {
            amend = snapshot.amend
        }

        let mappedDraft = snapshot.originalDraft.map { (subject: $0.subject, body: $0.body) }

        if originalDraft?.subject != mappedDraft?.subject || originalDraft?.body != mappedDraft?.body {
            originalDraft = mappedDraft
        }

        if skipHooks != snapshot.skipHooks {
            skipHooks = snapshot.skipHooks
        }

        if isCommitting != snapshot.isCommitting {
            isCommitting = snapshot.isCommitting
        }

        if showsCommitProgress != snapshot.showsCommitProgress {
            showsCommitProgress = snapshot.showsCommitProgress
        }
    }

    /// 同步冲突消解与配置 / SVN 状态。
    private func syncCommitExecutionFields(from snapshot: HeadlessSessionCommitSnapshot) {
        if pendingResolvedPaths != snapshot.pendingResolvedPaths {
            pendingResolvedPaths = snapshot.pendingResolvedPaths
        }

        if commitConfiguration != snapshot.commitConfiguration {
            commitConfiguration = snapshot.commitConfiguration
        }

        if svnRemotes != snapshot.svnRemotes {
            svnRemotes = snapshot.svnRemotes
        }

        if pendingSVNRemote != snapshot.pendingSVNRemote {
            pendingSVNRemote = snapshot.pendingSVNRemote
        }
    }

    /// 处理选中行变更并同步引擎 Diff 视图状态。
    func handleSelectedIDDidSet(from oldValue: StatusRowID?) {
        guard !isSyncingFromEngine, selectedID != oldValue else { return }

        diffSnapshot = nil
        engineHandle.selectEntry(
            selectedID: selectedID,
            selectedIDs: Array(selectedIDs),
            selectedEntry: selectedEntry
        )
        syncDiffViewStateFromEngine()
        loadDiff()
    }

    /// 处理多选行变更并同步引擎句柄。
    func handleSelectedIDsDidSet(from oldValue: Set<StatusRowID>) {
        guard !isSyncingFromEngine, selectedIDs != oldValue else { return }

        engineHandle.selectEntry(
            selectedID: selectedID,
            selectedIDs: Array(selectedIDs),
            selectedEntry: selectedEntry
        )
        bumpEngineRevision()
    }

    /// 处理 Diff 侧切换并隔离行选区。
    func handleDiffSideDidSet(from oldValue: DiffSide) {
        guard !isSyncingFromEngine, diffSide != oldValue else { return }

        engineHandle.setDiffSide(diffSide)
        diffSelections.setScope(selectedID, side: diffSide)
        bumpEngineRevision()
    }

    /// 处理提交标题编辑并同步引擎句柄；仅在标题跨越全空白与非空白边界时推进引擎修订号。
    func handleCommitSubjectDidSet(from oldValue: String) {
        guard !isSyncingFromEngine, commitSubject != oldValue else { return }

        engineHandle.setCommitMessage(subject: commitSubject, body: commitBody)

        // `canCommit` 仅依赖标题是否全为空白，同侧变化不推进全窗引擎修订号
        let wasBlank = oldValue.unicodeScalars.allSatisfy(\.properties.isWhitespace)
        let isBlank = commitSubject.unicodeScalars.allSatisfy(\.properties.isWhitespace)

        if wasBlank != isBlank {
            bumpEngineRevision()
        }
    }

    /// 处理提交正文编辑并同步引擎句柄；引擎动作可用性不依赖正文内容，不推进引擎修订号。
    func handleCommitBodyDidSet(from oldValue: String) {
        guard !isSyncingFromEngine, commitBody != oldValue else { return }

        engineHandle.setCommitMessage(subject: commitSubject, body: commitBody)
    }

    /// 处理 `contentHash` 变更并同步引擎句柄。
    func handleContentHashDidSet(from oldValue: (id: StatusRowID, hash: String?)?) {
        guard
            !isSyncingFromEngine,
            contentHash?.id != oldValue?.id || contentHash?.hash != oldValue?.hash
        else { return }

        engineHandle.setContentHash(rowID: contentHash?.id, contentHash: contentHash?.hash)
    }

    /// 关闭或切换仓库时批量重置 `@Observable` 引擎镜像字段。
    func resetObservableEngineMirrorFields() {
        withEngineSync {
            isWriting = false
            workspaceProgress = nil
            isLoadingDiff = false
            pendingResolvedPaths = []
            contentHash = nil
            selectedIDs = []
            selectedID = nil
            diffSide = .unstaged
            loadedDiffSide = nil
            showsLargeDiff = false
            diffShowsEntireFile = false
            commitSubject = ""
            commitBody = ""
            amend = false
            originalDraft = nil
            skipHooks = false
            connectionState = nil
            serverHasTrash = false
            resetRecoveryMirror()
            isRefreshing = false
        }
    }

    /// 将无头 Diff 视图与选区状态同步回 `@Observable` 属性。
    func syncDiffViewStateFromEngine() {
        let state = engineHandle.diffViewState

        withEngineSync {
            let nextIDs = Set(state.selectedIDs)

            if selectedIDs != nextIDs {
                selectedIDs = nextIDs
            }

            if selectedID != state.selectedID {
                selectedID = state.selectedID
            }

            if diffSide != state.diffSide {
                diffSide = state.diffSide
            }

            if loadedDiffSide != state.loadedDiffSide {
                loadedDiffSide = state.loadedDiffSide
            }

            if showsLargeDiff != state.showsLargeDiff {
                showsLargeDiff = state.showsLargeDiff
            }

            if diffShowsEntireFile != state.diffShowsEntireFile {
                diffShowsEntireFile = state.diffShowsEntireFile
            }

            if isLoadingDiff != state.isLoadingDiff {
                isLoadingDiff = state.isLoadingDiff
            }

            let nextHash = state.contentHash.map { (id: $0.rowID, hash: $0.hash) }

            if contentHash?.id != nextHash?.id || contentHash?.hash != nextHash?.hash {
                contentHash = nextHash
            }
        }

        bumpEngineRevision()
    }

    /// 历史引用快照变更时向 `engineHandle` 同步轻量可用性摘要。
    func syncReferenceSummary(_ snapshot: ReferenceSnapshot?) {
        guard let snapshot else {
            bumpEngineRevision()
            return
        }

        let remoteNames = snapshot.remotes.map(\.name)
        let remoteURLs = pullRequests.remotes.compactMap(\.url)
        let localBranchIDs = Set(snapshot.references.filter(\.isLocal).map(\.id))
        let remoteBranchIDs = Set(
            snapshot.references
                .filter { $0.isRemote && $0.symbolicTarget == nil }
                .map(\.id)
        )

        engineHandle.syncReferenceSummary(
            requestGeneration: generation,
            remoteNames: remoteNames,
            remoteURLs: remoteURLs,
            localBranchIDs: localBranchIDs,
            remoteBranchIDs: remoteBranchIDs
        )
        bumpEngineRevision()
    }

    /// 仅在存在补充清单或已解决冲突路径时提取当前选区对应的轻量行标识，默认列表模式下返回空数组。
    func supplementarySelectionRowIDs() -> [StatusRowID] {
        let hasSupplementarySource = !workingTreeFiles.indexPaths.isEmpty
            || !workingTreeFiles.ignoredPaths.isEmpty
            || !resolvedConflictPaths.isEmpty

        guard hasSupplementarySource else {
            return []
        }

        var result: [StatusRowID] = []
        var seen: Set<StatusRowID> = []
        let candidates = ([selectedID].compactMap { $0 }) + Array(selectedIDs)

        for id in candidates {
            for kind: StatusEntry.Kind in [id.kind, .unchanged, .ignored] {
                let probe = StatusRowID(path: id.path, kind: kind)

                if seen.insert(probe).inserted, supplementaryEntry(probe) != nil {
                    result.append(probe)
                }
            }
        }

        return result
    }

    /// 为自定义 `loadStatus` 会话构造选区关联的补充条目。
    func supplementaryEntriesForSelection() -> [StatusEntry] {
        supplementarySelectionRowIDs().compactMap(supplementaryEntry)
    }

    /// 应用生产快路径返回的刷新结果，仅在状态变化时按平面偏移解析器重建 `status`。
    func applyExecutionOutcome(
        _ outcome: HeadlessRefreshExecutionOutcome,
        in repository: RepositoryLocation,
        full: Bool,
        records: Bool
    ) throws {
        guard let applied = outcome.applied else {
            return
        }

        let activeStatus: WorkingCopyStatus

        if let rawPorcelain = outcome.changedRawPorcelain {
            let parsed = try WorkingCopyStatus(porcelainV2: rawPorcelain)
            status = parsed
            activeStatus = parsed
        } else if let existing = status {
            activeStatus = existing
        } else if let fallback = engineHandle.workingCopyStatus() {
            status = fallback
            activeStatus = fallback
        } else {
            return
        }

        applyPostStatusSync(activeStatus, applied: applied, records: records)

        if loadsRepositoryDetails {
            loadDetails(
                of: activeStatus,
                in: repository,
                full: full,
                records: records,
                statusChanged: applied.statusChanged,
                contentChanged: applied.contentChanged || applied.selectionChanged
            )
        }
    }

    /// 应用自定义状态源返回的刷新快照（用于测试注入的 `loadStatus`）。
    func applyCustomStatusOutcome(
        _ loadedStatus: WorkingCopyStatus,
        request: Int,
        refreshID: UInt64,
        records: Bool
    ) {
        guard
            let applied = engineHandle.applyRefreshSnapshot(
                requestGeneration: request,
                refreshID: refreshID,
                status: loadedStatus,
                supplementaryRows: supplementaryEntriesForSelection()
            )
        else {
            return
        }

        status = loadedStatus
        applyPostStatusSync(loadedStatus, applied: applied, records: records)

        if applied.selectionChanged {
            loadDiff(records: records)
        }
    }

    /// 刷新快照应用后同步文件视图、选区与待消解冲突路径。
    func applyPostStatusSync(
        _ activeStatus: WorkingCopyStatus,
        applied: HeadlessApplyRefreshOutcome,
        records: Bool
    ) {
        fileHistory.update(head: activeStatus.branch.oid, records: records)
        fileContent.update(head: activeStatus.branch.oid, records: records)

        history.suggestions.updateHead(runner: runner, head: activeStatus.branch.oid)

        withEngineSync {
            let nextIDs = Set(applied.selectedIDs)

            if selectedIDs != nextIDs {
                selectedIDs = nextIDs
            }

            if applied.selectionChanged {
                diffSnapshot = nil
                selectedID = applied.selectedID
                diffSide = applied.diffSide
                showsLargeDiff = engineHandle.diffViewState.showsLargeDiff
            } else if selectedID != applied.selectedID {
                selectedID = applied.selectedID
            }

            let pending = engineHandle.pendingResolvedPaths

            if pendingResolvedPaths != pending {
                pendingResolvedPaths = pending
            }
        }

        bumpEngineRevision()
    }

    /// 结束当前刷新并按需补做刷新期间合并进来的完整刷新请求。
    func finishRefresh(requestGeneration: Int, refreshID: UInt64) {
        let outcome = engineHandle.finishRefresh(
            requestGeneration: requestGeneration,
            refreshID: refreshID
        )

        guard case .finished(let shouldRunFullRefresh) = outcome else {
            return
        }

        isRefreshing = false
        refreshTask = nil
        bumpEngineRevision()

        if shouldRunFullRefresh {
            refresh(full: true)
        }
    }
}
