import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Session Refresh, Connection & Recovery Conversions

extension EngineFFI {
    /// 将领域层 ``BranchStatus`` 转为 ``FfiBranchStatus``。
    static func toFFI(_ branch: BranchStatus) -> FfiBranchStatus {
        FfiBranchStatus(
            head: branch.head,
            oid: branch.oid,
            upstream: branch.upstream,
            ahead: UInt64(max(0, branch.ahead)),
            behind: UInt64(max(0, branch.behind))
        )
    }

    /// 将领域层 ``WorkingCopyStatus`` 转为 ``FfiWorkingCopyStatus``。
    static func toFFI(_ status: WorkingCopyStatus) -> FfiWorkingCopyStatus {
        FfiWorkingCopyStatus(
            branch: toFFI(status.branch),
            entries: status.entries.map(\.ffiValue)
        )
    }

    /// 将领域层 ``SyncStep`` 转为 ``FfiSyncStep``。
    static func toFFI(_ step: SyncStep) -> FfiSyncStep {
        switch step {
        case .fetch: .fetch
        case .pull: .pull
        case .push: .push
        }
    }

    /// 将 ``FfiWorkingCopySummary`` 转为 ``HeadlessWorkingCopySummary``。
    static func fromFFI(_ summary: FfiWorkingCopySummary) -> HeadlessWorkingCopySummary {
        HeadlessWorkingCopySummary(
            branch: BranchStatus(ffi: summary.branch),
            entryCount: Int(summary.entryCount),
            conflictCount: Int(summary.conflictCount),
            hasStagedChanges: summary.hasStagedChanges,
            hasUnstagedChanges: summary.hasUnstagedChanges,
            isClean: summary.isClean,
            conflictedPaths: Set(summary.conflictedPaths)
        )
    }

    /// 将 ``FfiRefreshTicket`` 转为 ``HeadlessRefreshTicket``。
    static func fromFFI(_ ticket: FfiRefreshTicket) -> HeadlessRefreshTicket {
        // swiftformat:disable acronyms
        HeadlessRefreshTicket(
            generation: Int(ticket.generation),
            refreshID: ticket.refreshId,
            effectiveFull: ticket.effectiveFull,
            recordsActivity: ticket.recordsActivity,
            probeEntry: ticket.probeEntry.map(StatusEntry.init(ffi:))
        )
        // swiftformat:enable acronyms
    }

    /// 将 ``FfiRefreshBeginOutcome`` 转为 ``HeadlessRefreshBeginOutcome``。
    static func fromFFI(_ outcome: FfiRefreshBeginOutcome) -> HeadlessRefreshBeginOutcome {
        switch outcome {
        case .blocked:
            .blocked

        case .coalesced(let pendingFullRefresh):
            .coalesced(pendingFullRefresh: pendingFullRefresh)

        case .started(let ticket):
            .started(fromFFI(ticket))
        }
    }

    /// 将 ``FfiApplyRefreshOutcome`` 转为 ``HeadlessApplyRefreshOutcome``。
    static func fromFFI(_ outcome: FfiApplyRefreshOutcome) -> HeadlessApplyRefreshOutcome {
        // swiftformat:disable acronyms
        HeadlessApplyRefreshOutcome(
            revision: outcome.revision,
            statusChanged: outcome.statusChanged,
            contentChanged: outcome.contentChanged,
            selectedID: outcome.selectedId.map(fromFFI),
            selectedIDs: outcome.selectedIds.map(fromFFI),
            selectionChanged: outcome.selectionChanged,
            diffSide: fromFFI(outcome.diffSide),
            retiredDiffModels: outcome.retiredDiffModels
        )
        // swiftformat:enable acronyms
    }

    /// 将 ``FfiRefreshExecutionOutcome`` 转为 ``HeadlessRefreshExecutionOutcome``。
    static func fromFFI(_ outcome: FfiRefreshExecutionOutcome) -> HeadlessRefreshExecutionOutcome {
        HeadlessRefreshExecutionOutcome(
            entryCount: Int(outcome.entryCount),
            applied: outcome.applied.map(fromFFI),
            changedRawPorcelain: outcome.changedRawPorcelain
        )
    }

    /// 将 ``FfiFinishRefreshOutcome`` 转为 ``HeadlessFinishRefreshOutcome``。
    static func fromFFI(_ outcome: FfiFinishRefreshOutcome) -> HeadlessFinishRefreshOutcome {
        switch outcome {
        case .ignored:
            .ignored

        case .finished(let shouldRunFullRefresh):
            .finished(shouldRunFullRefresh: shouldRunFullRefresh)
        }
    }

    /// 将 ``FfiSetActiveOutcome`` 转为 ``HeadlessSetActiveOutcome``。
    static func fromFFI(_ outcome: FfiSetActiveOutcome) -> HeadlessSetActiveOutcome {
        HeadlessSetActiveOutcome(
            restartPolling: outcome.restartPolling,
            triggerFullRefresh: outcome.triggerFullRefresh
        )
    }

    /// 将 ``FfiWorkspaceProgressState`` 转为 ``HeadlessWorkspaceProgressState``。
    static func fromFFI(_ state: FfiWorkspaceProgressState) -> HeadlessWorkspaceProgressState {
        HeadlessWorkspaceProgressState(
            kind: fromFFI(state.kind),
            detail: state.detail
        )
    }

    /// 将 ``FfiDiffViewState`` 转为 ``HeadlessDiffViewState``。
    static func fromFFI(_ state: FfiDiffViewState) -> HeadlessDiffViewState {
        // swiftformat:disable acronyms
        HeadlessDiffViewState(
            selectedID: state.selectedId.map(fromFFI),
            selectedIDs: state.selectedIds.map(fromFFI),
            diffSide: fromFFI(state.diffSide),
            loadedDiffSide: state.loadedDiffSide.map(fromFFI),
            showsLargeDiff: state.showsLargeDiff,
            diffShowsEntireFile: state.diffShowsEntireFile,
            isLoadingDiff: state.isLoadingDiff,
            contentHash: state.contentHash.map { (fromFFI($0.rowId), $0.contentHash) },
            diffAppearance: state.diffAppearance.map { ($0.themeId, $0.colorsSyntax) }
        )
        // swiftformat:enable acronyms
    }

    /// 将 ``FfiRemotePollingState`` 转为 ``HeadlessRemotePollingState``。
    static func fromFFI(_ state: FfiRemotePollingState) -> HeadlessRemotePollingState {
        HeadlessRemotePollingState(
            isActive: state.isActive,
            epoch: state.epoch,
            recentReads: state.recentReadSecs.map { .seconds($0) },
            baseInterval: .seconds(state.baseIntervalSecs),
            currentInterval: .seconds(state.currentIntervalSecs)
        )
    }

    /// 将领域层 ``InterruptedWrite`` 转为 ``FfiInterruptedWriteRecord``。
    static func toFFI(_ write: InterruptedWrite) -> FfiInterruptedWriteRecord {
        FfiInterruptedWriteRecord(
            operation: toFFI(write.operation),
            branch: write.branch.map(toFFI),
            interruptedAtUnixSecs: write.time.timeIntervalSince1970,
            remoteReferences: write.remoteReferences
        )
    }

    /// 将 ``FfiInterruptedWriteRecord`` 转为领域层 ``InterruptedWrite``。
    static func fromFFI(_ record: FfiInterruptedWriteRecord) -> InterruptedWrite {
        InterruptedWrite(
            operation: fromFFI(record.operation),
            branch: record.branch.map(BranchStatus.init(ffi:)),
            time: Date(timeIntervalSince1970: record.interruptedAtUnixSecs),
            remoteReferences: record.remoteReferences
        )
    }

    /// 将领域层 ``RemoteRecoverySnapshot`` 转为 ``FfiRemoteRecoveryRecord``。
    static func toFFI(_ snapshot: RemoteRecoverySnapshot) -> FfiRemoteRecoveryRecord {
        FfiRemoteRecoveryRecord(
            status: toFFI(snapshot.status),
            indexLocked: snapshot.indexLocked,
            merging: snapshot.merging,
            rebasing: snapshot.rebasing,
            checkedAtUnixSecs: snapshot.checkedAt.timeIntervalSince1970,
            remoteReferences: snapshot.remoteReferences
        )
    }

    /// 将 ``FfiRemoteRecoveryRecord`` 转为领域层 ``RemoteRecoverySnapshot``。
    static func fromFFI(_ record: FfiRemoteRecoveryRecord) -> RemoteRecoverySnapshot {
        RemoteRecoverySnapshot(
            status: WorkingCopyStatus(ffi: record.status),
            indexLocked: record.indexLocked,
            merging: record.merging,
            rebasing: record.rebasing,
            checkedAt: Date(timeIntervalSince1970: record.checkedAtUnixSecs),
            remoteReferences: record.remoteReferences
        )
    }

    /// 将 ``FfiReconnectionRecoveryOutcome`` 转为 ``HeadlessReconnectionRecoveryOutcome``。
    static func fromFFI(_ outcome: FfiReconnectionRecoveryOutcome) -> HeadlessReconnectionRecoveryOutcome {
        HeadlessReconnectionRecoveryOutcome(
            interruptedWrite: outcome.interruptedWrite.map(fromFFI),
            verifiedRecovery: outcome.verifiedRecovery.map(fromFFI),
            recovery: outcome.recovery.map(fromFFI),
            serverHasTrash: outcome.serverHasTrash
        )
    }
}

// MARK: - Commit, Configuration, SVN & Availability Conversions

extension EngineFFI {
    /// 将 ``HeadlessCommitDraft`` 转为 ``FfiCommitDraft``。
    static func toFFI(_ draft: HeadlessCommitDraft) -> FfiCommitDraft {
        FfiCommitDraft(subject: draft.subject, body: draft.body)
    }

    /// 将 ``FfiCommitDraft`` 转为 ``HeadlessCommitDraft``。
    static func fromFFI(_ draft: FfiCommitDraft) -> HeadlessCommitDraft {
        HeadlessCommitDraft(subject: draft.subject, body: draft.body)
    }

    /// 将 ``FfiCommitMessagePlan`` 转为 ``HeadlessCommitMessagePlan``。
    static func fromFFI(_ plan: FfiCommitMessagePlan) -> HeadlessCommitMessagePlan {
        switch plan {
        case .ready(let text):
            .ready(text)

        case .needsPrompt(let stripped, let original, let strippedIsEmpty):
            .needsPrompt(stripped: stripped, original: original, strippedIsEmpty: strippedIsEmpty)
        }
    }

    /// 将领域层 ``SigningFormat`` 转为 ``FfiSigningFormat``。
    static func toFFI(_ format: SigningFormat) -> FfiSigningFormat {
        switch format {
        case .openpgp: .openPgp
        case .x509: .x509
        case .ssh: .ssh
        }
    }

    /// 将领域层 ``CommitConfiguration`` 转为 ``FfiCommitConfiguration``。
    static func toFFI(_ config: CommitConfiguration) -> FfiCommitConfiguration {
        FfiCommitConfiguration(
            userName: config.userName,
            userEmail: config.userEmail,
            signingKey: config.signingKey,
            signingFormat: toFFI(config.signingFormat),
            signsCommits: config.signsCommits,
            commentPrefix: config.commentPrefix,
            hasCommitHooks: config.hasCommitHooks
        )
    }

    /// 将领域层 ``SVNRemote`` 转为 ``FfiSvnRemote``。
    static func toFFI(_ remote: SVNRemote) -> FfiSvnRemote {
        FfiSvnRemote(
            id: remote.id,
            url: remote.url,
            mappings: remote.mappings.map { FfiSvnMapping(path: $0.path, reference: $0.reference) },
            trackedReferences: Array(remote.trackedReferences)
        )
    }

    /// 将 ``FfiSvnRemote`` 转为领域层 ``SVNRemote``。
    static func fromFFI(_ remote: FfiSvnRemote) -> SVNRemote {
        SVNRemote(
            id: remote.id,
            url: remote.url,
            mappings: remote.mappings.map { SVNRemote.Mapping(path: $0.path, reference: $0.reference) },
            trackedReferences: Set(remote.trackedReferences)
        )
    }

    /// 将 ``FfiCommitDraftSnapshot`` 转为 ``HeadlessCommitDraftSnapshot``。
    static func fromFFI(_ snapshot: FfiCommitDraftSnapshot) -> HeadlessCommitDraftSnapshot {
        HeadlessCommitDraftSnapshot(
            commitSubject: snapshot.commitSubject,
            commitBody: snapshot.commitBody,
            amend: snapshot.amend,
            originalDraft: snapshot.originalDraft.map(fromFFI),
            skipHooks: snapshot.skipHooks,
            isCommitting: snapshot.isCommitting,
            showsCommitProgress: snapshot.showsCommitProgress
        )
    }

    /// 将 ``FfiSessionCommitSnapshot`` 转为 ``HeadlessSessionCommitSnapshot``。
    static func fromFFI(_ snapshot: FfiSessionCommitSnapshot) -> HeadlessSessionCommitSnapshot {
        // swiftformat:disable acronyms
        HeadlessSessionCommitSnapshot(
            commitSubject: snapshot.commitSubject,
            commitBody: snapshot.commitBody,
            amend: snapshot.amend,
            originalDraft: snapshot.originalDraft.map(fromFFI),
            skipHooks: snapshot.skipHooks,
            isCommitting: snapshot.isCommitting,
            showsCommitProgress: snapshot.showsCommitProgress,
            commitAttemptID: snapshot.commitAttemptId,
            isAwaitingCommitReset: snapshot.isAwaitingCommitReset,
            context: snapshot.context,
            pendingResolvedPaths: Set(snapshot.pendingResolvedPaths),
            commitConfiguration: snapshot.commitConfiguration.map(CommitConfiguration.init(ffi:)),
            svnRemotes: snapshot.svnRemotes.map(fromFFI),
            pendingSVNRemote: snapshot.pendingSvnRemote
        )
        // swiftformat:enable acronyms
    }

    /// 将 ``HeadlessEntryAvailabilityFlags`` 转为 ``FfiEntryAvailabilityFlags``。
    static func toFFI(_ flags: HeadlessEntryAvailabilityFlags) -> FfiEntryAvailabilityFlags {
        FfiEntryAvailabilityFlags(
            hasUnstaged: flags.hasUnstaged,
            hasStaged: flags.hasStaged,
            hasDiscardable: flags.hasDiscardable,
            hasConflicted: flags.hasConflicted
        )
    }

    /// 将 ``FfiReferenceAvailabilitySummary`` 转为 ``HeadlessReferenceAvailabilitySummary``。
    static func fromFFI(_ summary: FfiReferenceAvailabilitySummary) -> HeadlessReferenceAvailabilitySummary {
        // swiftformat:disable acronyms
        HeadlessReferenceAvailabilitySummary(
            isLoaded: summary.isLoaded,
            remoteNames: summary.remoteNames,
            remoteURLs: summary.remoteUrls,
            localBranchIDs: Set(summary.localBranchIds),
            remoteBranchIDs: Set(summary.remoteBranchIds)
        )
        // swiftformat:enable acronyms
    }

    /// 将 ``HeadlessReferenceCandidate`` 转为 ``FfiReferenceCandidate``。
    static func toFFI(_ candidate: HeadlessReferenceCandidate) -> FfiReferenceCandidate {
        FfiReferenceCandidate(
            id: candidate.id,
            isLocal: candidate.isLocal,
            isRemote: candidate.isRemote,
            upstream: candidate.upstream
        )
    }

    /// 将领域层 ``ConflictVersion`` 转为 ``FfiConflictVersion``。
    static func toFFI(_ version: ConflictVersion) -> FfiConflictVersion {
        switch version {
        case .unmerged: .unmerged
        case .ours: .ours
        case .theirs: .theirs
        case .base: .base
        }
    }
}
