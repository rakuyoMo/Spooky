import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - EngineFFI

/// 引擎层专用的领域模型与 Rust FFI 类型静态转换表，不扩展领域类型以免与 `SpookyServices` 的包内扩展冲突。
enum EngineFFI {
    /// 将领域层 ``RepositoryLocation`` 转为 ``FfiEngineRepositoryLocation``。
    static func toFFI(_ location: RepositoryLocation) -> FfiEngineRepositoryLocation {
        switch location {
        case .local(let path): .local(path: path)
        case .remote(let host, let path): .remote(host: host, path: path)
        }
    }

    /// 将 ``FfiEngineRepositoryLocation`` 转为领域层 ``RepositoryLocation``。
    static func fromFFI(_ location: FfiEngineRepositoryLocation) -> RepositoryLocation {
        switch location {
        case .local(let path): .local(path: path)
        case .remote(let host, let path): .remote(host: host, path: path)
        }
    }

    /// 将领域层 ``Worktree`` 转为 ``FfiWorktree``。
    static func toFFI(_ worktree: Worktree) -> FfiWorktree {
        FfiWorktree(
            path: worktree.path,
            head: worktree.head,
            branch: worktree.branch,
            isMain: worktree.isMain,
            isCurrent: worktree.isCurrent,
            isBare: worktree.isBare,
            lockReason: worktree.lockReason,
            prunableReason: worktree.prunableReason
        )
    }

    /// 将 ``FfiWorktree`` 转为领域层 ``Worktree``。
    static func fromFFI(_ worktree: FfiWorktree) -> Worktree {
        Worktree(
            path: worktree.path,
            head: worktree.head,
            branch: worktree.branch,
            isMain: worktree.isMain,
            isCurrent: worktree.isCurrent,
            isBare: worktree.isBare,
            lockReason: worktree.lockReason,
            prunableReason: worktree.prunableReason
        )
    }

    /// 将领域层 ``NestedRepository`` 转为 ``FfiNestedRepository``。
    static func toFFI(_ nestedRepository: NestedRepository) -> FfiNestedRepository {
        FfiNestedRepository(
            relativePath: nestedRepository.relativePath,
            path: nestedRepository.path,
            head: nestedRepository.head,
            branch: nestedRepository.branch
        )
    }

    /// 将 ``FfiNestedRepository`` 转为领域层 ``NestedRepository``。
    static func fromFFI(_ nestedRepository: FfiNestedRepository) -> NestedRepository {
        NestedRepository(
            relativePath: nestedRepository.relativePath,
            path: nestedRepository.path,
            head: nestedRepository.head,
            branch: nestedRepository.branch
        )
    }

    /// 将领域层 ``Bookmark`` 转为 ``FfiBookmark``。
    static func toFFI(_ bookmark: Bookmark) -> FfiBookmark {
        FfiBookmark(
            id: bookmark.id.uuidString,
            name: bookmark.name,
            location: bookmark.location.map(toFFI),
            children: bookmark.children.map(toFFI),
            lastOpenedUnixSecs: bookmark.lastOpened?.timeIntervalSince1970
        )
    }

    /// 将领域层 ``BookmarkDeleteTarget`` 转为 ``FfiBookmarkDeleteTarget``。
    static func toFFI(_ target: BookmarkDeleteTarget) -> FfiBookmarkDeleteTarget {
        FfiBookmarkDeleteTarget(
            bookmark: toFFI(target.bookmark),

            // swiftformat:disable:next acronyms
            parentId: target.parentID?.uuidString
        )
    }

    /// 将 ``FfiBookmark`` 转为领域层 ``Bookmark``。
    static func fromFFI(_ bookmark: FfiBookmark) -> Bookmark {
        Bookmark(
            id: UUID(uuidString: bookmark.id) ?? UUID(),
            name: bookmark.name,
            location: bookmark.location.map(fromFFI),
            children: bookmark.children.map(fromFFI),
            lastOpened: bookmark.lastOpenedUnixSecs.map(Date.init(timeIntervalSince1970:))
        )
    }

    /// 将领域层 ``UserProfile`` 转为 ``FfiUserProfile``。
    static func toFFI(_ profile: UserProfile) -> FfiUserProfile {
        FfiUserProfile(
            id: profile.id.uuidString,
            title: profile.title,
            name: profile.name,
            email: profile.email,
            signingKey: profile.signingKey
        )
    }

    /// 将 ``FfiUserProfile`` 转为领域层 ``UserProfile``。
    static func fromFFI(_ profile: FfiUserProfile) -> UserProfile {
        UserProfile(
            id: UUID(uuidString: profile.id) ?? UUID(),
            title: profile.title,
            name: profile.name,
            email: profile.email,
            signingKey: profile.signingKey
        )
    }

    /// 将 ``FfiUserProfileDuplicate`` 转为领域层 ``UserProfileDuplicate``。
    static func fromFFI(_ duplicate: FfiUserProfileDuplicate) -> UserProfileDuplicate {
        switch duplicate {
        case .Title: .title
        case .Identity: .identity
        }
    }

    /// 将 ``FfiPersistenceDisposition`` 转为领域层 ``PersistenceDisposition``。
    static func fromFFI(_ disposition: FfiPersistenceDisposition) -> PersistenceDisposition {
        switch disposition {
        case .persisted: .persisted
        case .queuedPending: .queuedPending
        case .unchanged: .unchanged
        }
    }

    /// 将 ``FfiStorageCollectionError`` 转为领域层 ``StorageCollectionError``。
    static func fromFFI(_ error: FfiStorageCollectionError) -> StorageCollectionError {
        switch error {
        case .CorruptedData: .corruptedData
        case .Conflict: .conflict
        case .WriteFailed: .writeFailed
        }
    }

    /// 将 ``FfiPullRequestAssociationError`` 转为领域层 ``PullRequestAssociationError``。
    static func fromFFI(_ error: FfiPullRequestAssociationError) -> PullRequestAssociationError {
        switch error {
        case .CorruptedData: .corruptedData
        case .StaleBaseline: .staleBaseline
        case .ReplayConflict: .replayConflict
        case .InvalidAccount: .invalidAccount
        case .WriteFailed: .writeFailed
        }
    }

    /// 将 ``FfiBookmarkMutationError`` 转为领域层 ``BookmarkMutationError``。
    static func fromFFI(_ error: FfiBookmarkMutationError) -> BookmarkMutationError {
        switch error {
        case .CorruptedData: .corruptedData
        case .InvalidTarget: .invalidTarget
        case .Conflict: .conflict
        case .WriteFailed: .writeFailed
        }
    }

    /// 将 ``FfiBookmarkWriteOutcome`` 转为领域层 ``BookmarkWriteOutcome``。
    static func fromFFI(_ outcome: FfiBookmarkWriteOutcome) -> BookmarkWriteOutcome {
        BookmarkWriteOutcome(
            id: UUID(uuidString: outcome.id) ?? UUID(),
            disposition: fromFFI(outcome.disposition)
        )
    }

    /// 将 ``FfiUserProfileError`` 转为领域层 ``UserProfileSaveError``。
    static func fromFFI(_ error: FfiUserProfileError) -> UserProfileSaveError {
        switch error {
        case .DuplicateTitle: .duplicateTitle
        case .DuplicateIdentity: .duplicateIdentity
        case .CorruptedData: .corruptedData
        case .Conflict: .conflict
        case .WriteFailed: .writeFailed
        }
    }

    /// 将 ``FfiProfileWriteOutcome`` 转为领域层 ``ProfileWriteOutcome``。
    static func fromFFI(_ outcome: FfiProfileWriteOutcome) -> ProfileWriteOutcome {
        ProfileWriteOutcome(
            profile: fromFFI(outcome.profile),
            disposition: fromFFI(outcome.disposition)
        )
    }

    /// 将领域层 ``TextTheme`` 转为 ``FfiTextTheme``。
    static func toFFI(_ theme: TextTheme) -> FfiTextTheme {
        FfiTextTheme(
            id: theme.id,
            name: theme.name,
            fontName: theme.fontName,
            fontSize: theme.fontSize,
            colors: theme.colors.mapValues { FfiPaletteColor(hex: $0.hex, alpha: $0.alpha) },
            fontStyles: theme.fontStyles.mapValues { FfiFontStyle(bold: $0.bold, italic: $0.italic) }
        )
    }

    /// 将 ``FfiTextTheme`` 转为领域层 ``TextTheme``。
    static func fromFFI(_ theme: FfiTextTheme) -> TextTheme {
        TextTheme(
            id: theme.id,
            name: theme.name,
            fontName: theme.fontName,
            fontSize: theme.fontSize,
            colors: theme.colors.mapValues { PaletteColor(hex: $0.hex, alpha: $0.alpha) },
            fontStyles: theme.fontStyles.mapValues { TextTheme.FontStyle(bold: $0.bold, italic: $0.italic) }
        )
    }

    /// 将 ``FfiThemeStoreError`` 映射为领域层 ``ThemeStoreError`` 或通用 `NSError`。
    static func mapThemeError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiThemeStoreError else {
            return error
        }

        switch ffiError {
        case .InvalidFile:
            return ThemeStoreError.invalidFile

        case .NameInUse(let name):
            return ThemeStoreError.nameInUse(name)

        case .FileExists(let path):
            return ThemeStoreError.fileExists(URL(fileURLWithPath: path))

        case .Conflict:
            return ThemeStoreError.conflict

        case .Io(let message):
            return CocoaError(.fileWriteUnknown, userInfo: [NSLocalizedDescriptionKey: message])
        }
    }

    /// 将领域层 ``CustomToolbarButton`` 转为 ``FfiCustomToolbarButton``。
    static func toFFI(_ button: CustomToolbarButton) -> FfiCustomToolbarButton {
        FfiCustomToolbarButton(
            id: button.id.uuidString,
            symbol: button.symbol,
            name: button.name,
            script: button.script
        )
    }

    /// 将 ``FfiCustomToolbarButton`` 转为领域层 ``CustomToolbarButton``。
    static func fromFFI(_ button: FfiCustomToolbarButton) -> CustomToolbarButton {
        CustomToolbarButton(
            id: UUID(uuidString: button.id) ?? UUID(),
            symbol: button.symbol,
            name: button.name,
            script: button.script
        )
    }

    /// 将 ``FfiEngineEvent`` 转为 ``CoreEngineDeltaEvent``。
    static func fromFFI(_ event: FfiEngineEvent) -> CoreEngineDeltaEvent {
        switch event {
        case .settingsChanged(let settings):
            .settingsChanged(EngineSettings(ffi: settings))

        case .bookmarksUpdated(let count, let missingCount):
            .bookmarksUpdated(count: Int(count), missingCount: Int(missingCount))

        case .worktreesUpdated(let location):
            .worktreesUpdated(location: fromFFI(location))

        case .worktreeExpansionChanged:
            .worktreeExpansionChanged

        case .userProfilesChanged:
            .userProfilesChanged

        case .themesChanged:
            .themesChanged

        case .toolbarButtonsChanged:
            .toolbarButtonsChanged

        case .hostingAccountsChanged:
            .hostingAccountsChanged

        case .credentialScopesChanged(let scopes):
            .credentialScopesChanged(scopes)

        case .activitiesChanged:
            .activitiesChanged
        }
    }
}

// MARK: - Host Alias Migration Conversions

extension EngineFFI {
    /// 将 ``FfiHostAliasMigrationOutcome`` 转为领域层 ``HostAliasMigrationOutcome``。
    static func fromFFI(_ outcome: FfiHostAliasMigrationOutcome) -> HostAliasMigrationOutcome {
        switch outcome {
        case .persisted: .persisted
        case .queuedPending: .queuedPending
        case .unchanged: .unchanged
        case .conflict: .conflict
        case .partiallyCompleted: .partiallyCompleted
        case .notFound: .notFound
        }
    }

    /// 将 ``FfiHostAliasCancelOutcome`` 转为领域层 ``HostAliasCancelOutcome``。
    static func fromFFI(_ outcome: FfiHostAliasCancelOutcome) -> HostAliasCancelOutcome {
        switch outcome {
        case .cancelled: .cancelled
        case .notFound: .notFound
        case .cleanupIncomplete: .cleanupIncomplete
        }
    }

    /// 将 ``FfiHostAliasRenameResult`` 转为领域层 ``HostAliasRenameResult``。
    static func fromFFI(_ result: FfiHostAliasRenameResult) -> HostAliasRenameResult {
        HostAliasRenameResult(
            // swiftformat:disable:next acronyms
            migrationID: result.migrationId,
            outcome: fromFFI(result.outcome)
        )
    }

    /// 将 ``FfiPendingSidebarMigrationPlan`` 转为领域层 ``PendingSidebarMigrationPlan``。
    static func fromFFI(
        _ plan: FfiPendingSidebarMigrationPlan
    ) -> PendingSidebarMigrationPlan {
        PendingSidebarMigrationPlan(
            // swiftformat:disable:next acronyms
            migrationID: plan.migrationId,
            oldAlias: plan.oldAlias,
            newAlias: plan.newAlias,
            sourceKeys: plan.sourceKeys
        )
    }

    /// 将 ``FfiSidebarMigrationClaim`` 转为领域层 ``SidebarMigrationClaim``。
    static func fromFFI(_ claim: FfiSidebarMigrationClaim) -> SidebarMigrationClaim {
        switch claim {
        case .ready(let plan):
            .ready(fromFFI(plan))

        case .notNeeded:
            .notNeeded

        case .conflict:
            .conflict

        case .transientFailure(let partiallyCompleted):
            .transientFailure(partiallyCompleted: partiallyCompleted)
        }
    }

    /// 将 ``FfiPendingHostAliasMigrationSummary`` 转为领域层 ``PendingHostAliasMigrationSummary``。
    static func fromFFI(
        _ summary: FfiPendingHostAliasMigrationSummary
    ) -> PendingHostAliasMigrationSummary {
        PendingHostAliasMigrationSummary(
            id: summary.id,
            oldAlias: summary.oldAlias,
            newAlias: summary.newAlias,
            partiallyCompleted: summary.partiallyCompleted,
            hasConflict: summary.hasConflict,
            bookmarksCompleted: summary.bookmarksCompleted,
            dictionariesCompleted: summary.dictionariesCompleted,
            credentialsCompleted: summary.credentialsCompleted,
            isCancelling: summary.isCancelling,
            sidebarPending: summary.sidebarPending
        )
    }

    /// 将领域层 ``HostAliasSSHConfigBaseline`` 转为 ``FfiHostAliasSshConfigBaseline``。
    static func toFFI(_ baseline: HostAliasSSHConfigBaseline) -> FfiHostAliasSshConfigBaseline {
        FfiHostAliasSshConfigBaseline(
            configPath: baseline.configPath,
            hostName: baseline.hostName,
            user: baseline.user,
            port: baseline.port,
            identityFile: baseline.identityFile
        )
    }
}

// MARK: - Activity & Git Reference Conversions

extension EngineFFI {
    /// 将领域层 ``ActivityKind`` 转为 ``FfiActivityKind``。
    static func toFFI(_ kind: ActivityKind) -> FfiActivityKind {
        switch kind {
        case .remote: .remote
        case .repository: .repository
        case .service: .service
        }
    }

    /// 将 ``FfiActivityKind`` 转为领域层 ``ActivityKind``。
    static func fromFFI(_ kind: FfiActivityKind) -> ActivityKind {
        switch kind {
        case .remote: .remote
        case .repository: .repository
        case .service: .service
        }
    }

    /// 将领域层 ``ActivityTransfer`` 转为 ``FfiActivityTransfer``。
    static func toFFI(_ transfer: ActivityTransfer) -> FfiActivityTransfer {
        switch transfer {
        case .fetch: .fetch
        case .pull: .pull
        case .push: .push
        }
    }

    /// 将 ``FfiActivityTransfer`` 转为领域层 ``ActivityTransfer``。
    static func fromFFI(_ transfer: FfiActivityTransfer) -> ActivityTransfer {
        switch transfer {
        case .fetch: .fetch
        case .pull: .pull
        case .push: .push
        }
    }

    /// 将领域层 ``ActivityTarget`` 转为 ``FfiActivityTarget``。
    static func toFFI(_ target: ActivityTarget) -> FfiActivityTarget {
        FfiActivityTarget(
            transfer: toFFI(target.transfer),
            remote: target.remote,
            refspec: target.refspec
        )
    }

    /// 将 ``FfiActivityTarget`` 转为领域层 ``ActivityTarget``。
    static func fromFFI(_ target: FfiActivityTarget) -> ActivityTarget {
        ActivityTarget(
            transfer: fromFFI(target.transfer),
            remote: target.remote,
            refspec: target.refspec
        )
    }

    /// 将领域层 ``ActivityStatus`` 转为 ``FfiActivityStatus``。
    static func toFFI(_ status: ActivityStatus) -> FfiActivityStatus {
        switch status {
        case .waiting: .waiting
        case .running: .running
        case .syncStep(.fetch): .syncStep(step: .fetch)
        case .syncStep(.pull): .syncStep(step: .pull)
        case .syncStep(.push): .syncStep(step: .push)
        case .finished: .finished
        case .failed: .failed
        case .cancelled: .cancelled
        case .skipped: .skipped
        }
    }

    /// 将 ``FfiActivityStatus`` 转为领域层 ``ActivityStatus``。
    static func fromFFI(_ status: FfiActivityStatus) -> ActivityStatus {
        switch status {
        case .waiting: .waiting
        case .running: .running
        case .syncStep(.fetch): .syncStep(.fetch)
        case .syncStep(.pull): .syncStep(.pull)
        case .syncStep(.push): .syncStep(.push)
        case .finished: .finished
        case .failed: .failed
        case .cancelled: .cancelled
        case .skipped: .skipped
        }
    }

    /// 将领域层 ``ActivityInventory`` 转为 ``FfiActivityInventory``。
    static func toFFI(_ inventory: ActivityInventory) -> FfiActivityInventory {
        switch inventory {
        case .branches: .branches
        case .remotes: .remotes
        case .stashes: .stashes
        case .submodules: .submodules
        }
    }

    /// 将 ``FfiActivityInventory`` 转为领域层 ``ActivityInventory``。
    static func fromFFI(_ inventory: FfiActivityInventory) -> ActivityInventory {
        switch inventory {
        case .branches: .branches
        case .remotes: .remotes
        case .stashes: .stashes
        case .submodules: .submodules
        }
    }

    /// 将 ``FfiActivityChangeCounts`` 转为领域层 ``ActivityChangeCounts``。
    static func fromFFI(_ counts: FfiActivityChangeCounts) -> ActivityChangeCounts {
        ActivityChangeCounts(
            updated: Int(counts.updated),
            added: Int(counts.added),
            deleted: Int(counts.deleted)
        )
    }

    /// 将领域层 ``RepositoryReference`` 转为 ``FfiRepositoryReference``。
    static func toFFI(_ reference: RepositoryReference) -> FfiRepositoryReference {
        FfiRepositoryReference(
            id: reference.id,

            // swiftformat:disable:next acronyms
            objectId: reference.objectID,
            objectType: reference.objectType,
            upstream: reference.upstream,
            upstreamRemote: reference.upstreamRemote,
            upstreamBranch: reference.upstreamBranch,
            symbolicTarget: reference.symbolicTarget,
            timestamp: reference.date?.timeIntervalSince1970,
            message: reference.message
        )
    }

    /// 将 ``FfiRepositoryReference`` 转为领域层 ``RepositoryReference``。
    static func fromFFI(_ reference: FfiRepositoryReference) -> RepositoryReference {
        RepositoryReference(
            id: reference.id,

            // swiftformat:disable:next acronyms
            objectID: reference.objectId,
            objectType: reference.objectType,
            upstream: reference.upstream,
            upstreamRemote: reference.upstreamRemote,
            upstreamBranch: reference.upstreamBranch,
            symbolicTarget: reference.symbolicTarget,
            date: reference.timestamp.map(Date.init(timeIntervalSince1970:)),
            message: reference.message
        )
    }

    /// 将领域层 ``BranchMetadata`` 转为 ``FfiBranchMetadata``。
    static func toFFI(_ metadata: BranchMetadata) -> FfiBranchMetadata {
        FfiBranchMetadata(
            isPinned: metadata.isPinned,
            isArchived: metadata.isArchived,
            parent: metadata.parent,
            skipsAutoArchive: metadata.skipsAutoArchive,
            needsArchiveReview: metadata.needsArchiveReview
        )
    }

    /// 将领域层 ``BranchCondition`` 转为 ``FfiBranchCondition``。
    static func toFFI(_ condition: BranchCondition) -> FfiBranchCondition {
        FfiBranchCondition(
            reference: condition.reference,
            lastUpdated: condition.lastUpdated?.timeIntervalSince1970,
            missingUpstream: condition.missingUpstream,
            isBase: condition.isBase
        )
    }

    /// 将 ``FfiBranchCondition`` 转为领域层 ``BranchCondition``。
    static func fromFFI(_ condition: FfiBranchCondition) -> BranchCondition {
        BranchCondition(
            reference: condition.reference,
            lastUpdated: condition.lastUpdated.map(Date.init(timeIntervalSince1970:)),
            missingUpstream: condition.missingUpstream,
            isBase: condition.isBase
        )
    }

    /// 将领域层 ``ReferenceDivergence`` 转为 ``FfiReferenceDivergence``。
    static func toFFI(_ divergence: ReferenceDivergence) -> FfiReferenceDivergence {
        FfiReferenceDivergence(
            ahead: Int64(max(0, divergence.ahead)),
            behind: Int64(max(0, divergence.behind))
        )
    }

    // swiftformat:disable acronyms

    /// 将领域层 ``RemoteConfiguration`` 转为 ``FfiRemoteConfiguration``。
    static func toFFI(_ remote: RemoteConfiguration) -> FfiRemoteConfiguration {
        FfiRemoteConfiguration(
            name: remote.name,
            urls: remote.urls,
            pushUrls: remote.pushURLs,
            fetchRefspecs: remote.fetchRefspecs,
            pushRefspecs: remote.pushRefspecs,
            skipsFetchAll: remote.skipsFetchAll
        )
    }

    /// 将 ``FfiRemoteConfiguration`` 转为领域层 ``RemoteConfiguration``。
    static func fromFFI(_ remote: FfiRemoteConfiguration) -> RemoteConfiguration {
        var config = RemoteConfiguration(name: remote.name)
        config.urls = remote.urls
        config.pushURLs = remote.pushUrls
        config.fetchRefspecs = remote.fetchRefspecs
        config.pushRefspecs = remote.pushRefspecs
        config.skipsFetchAll = remote.skipsFetchAll
        return config
    }

    // swiftformat:enable acronyms

    /// 将领域层 ``HistoryCommit`` 转为 ``FfiHistoryCommit``。
    static func toFFI(_ commit: HistoryCommit) -> FfiHistoryCommit {
        FfiHistoryCommit(
            id: commit.id,
            tree: commit.tree,
            parents: commit.parents,
            author: commit.author,
            authorEmail: commit.authorEmail,
            authorTimestamp: Int64(commit.authorDate.timeIntervalSince1970),
            committer: commit.committer,
            committerEmail: commit.committerEmail,
            commitTimestamp: Int64(commit.commitDate.timeIntervalSince1970),
            message: commit.message
        )
    }

    /// 将 ``FfiHistoryCommit`` 转为领域层 ``HistoryCommit``。
    static func fromFFI(_ commit: FfiHistoryCommit) -> HistoryCommit {
        HistoryCommit(
            id: commit.id,
            tree: commit.tree,
            parents: commit.parents,
            author: commit.author,
            authorEmail: commit.authorEmail,
            authorDate: Date(timeIntervalSince1970: TimeInterval(commit.authorTimestamp)),
            committer: commit.committer,
            committerEmail: commit.committerEmail,
            commitDate: Date(timeIntervalSince1970: TimeInterval(commit.commitTimestamp)),
            message: commit.message
        )
    }

    /// 将 ``FfiCoreFailureKind`` 转为领域层 ``FailureKind``。
    static func fromFFI(_ kind: FfiCoreFailureKind) -> FailureKind {
        switch kind {
        case .connection: .connection
        case .git: .git
        case .output: .output
        case .cancelled: .cancelled
        case .version: .version
        case .repository: .repository
        case .environment: .environment
        }
    }
}
