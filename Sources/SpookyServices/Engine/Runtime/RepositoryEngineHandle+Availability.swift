import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Reference Summary & Action Availability

extension RepositoryEngineHandle {
    /// 引用快照是否已加载完成。
    public var isReferenceSnapshotLoaded: Bool {
        ffi.isReferenceSnapshotLoaded()
    }

    /// 当前引用可用性摘要拷贝。
    public var referenceSummary: HeadlessReferenceAvailabilitySummary {
        EngineFFI.fromFFI(ffi.referenceSummary())
    }

    /// 当前仓库是否已加载引用快照且至少配置了一个远端。
    public var hasRemotes: Bool {
        ffi.hasRemotes()
    }

    /// 当前没有远端时推送 HEAD 转为发布仓库入口；快照尚未读出时为 `false`。
    public var pushPublishesRepository: Bool {
        ffi.pushPublishesRepository()
    }

    /// 当前分支是否已附着、已有提交且没有进行中的操作。
    public var hasCurrentBranch: Bool {
        ffi.hasCurrentBranch()
    }

    /// 当前分支的完整引用名；分离或未出生时返回空字符串。
    public var currentBranchID: String {
        // swiftformat:disable:next acronyms
        ffi.currentBranchId()
    }

    /// 获取远端更新的可用性。
    public var canFetch: Bool {
        ffi.canFetch()
    }

    /// 拉取到当前分支的可用性。
    public var canPull: Bool {
        ffi.canPull()
    }

    /// 推送当前分支的可用性。
    public var canPush: Bool {
        ffi.canPush()
    }

    /// 发布分支的可用性。
    public var canPublish: Bool {
        ffi.canPublish()
    }

    /// 合并分支的可用性。
    public var canMerge: Bool {
        ffi.canMerge()
    }

    /// Sync HEAD 对话框入口可用性。
    public var canSync: Bool {
        ffi.canSync()
    }

    /// 变基当前分支的可用性。
    public var canRebase: Bool {
        ffi.canRebase()
    }

    /// 将任意版本推送到远端引用的对话框入口可用性。
    public var canPushRevision: Bool {
        ffi.canPushRevision()
    }

    /// 从当前 HEAD 新建分支的可用性。
    public var canCreateBranch: Bool {
        ffi.canCreateBranch()
    }

    /// 从指定引用或提交新建分支的可用性。
    public var canCreateBranchFromReference: Bool {
        ffi.canCreateBranchFromReference()
    }

    /// 校验会话代次后同步引用快照可用性摘要。
    @discardableResult
    public func syncReferenceSummary(
        requestGeneration: Int,
        remoteNames: [String],
        remoteURLs: [String],
        localBranchIDs: Set<String>,
        remoteBranchIDs: Set<String>
    ) -> Bool {
        guard requestGeneration >= 0 else { return false }

        // swiftformat:disable acronyms
        return ffi.syncReferenceSummary(
            requestGeneration: UInt64(requestGeneration),
            remoteNames: remoteNames,
            remoteUrls: remoteURLs,
            localBranchIds: Array(localBranchIDs),
            remoteBranchIds: Array(remoteBranchIDs)
        )
        // swiftformat:enable acronyms
    }

    /// 新建 Pull Request / Merge Request 的可用性。
    public func canCreatePullRequest(remoteURLsOverride: [String]? = nil) -> Bool {
        // swiftformat:disable:next acronyms
        ffi.canCreatePullRequest(remoteUrlsOverride: remoteURLsOverride)
    }

    /// 发布无远端仓库的可用性。
    public func canPublishRepository(hasAccountsOverride: Bool? = nil) -> Bool {
        ffi.canPublishRepository(hasAccountsOverride: hasAccountsOverride)
    }

    /// 工具栏 / 主菜单 / 右键推送 HEAD 的可用性。
    public func canPushHead(hasAccountsOverride: Bool? = nil) -> Bool {
        ffi.canPushHead(hasAccountsOverride: hasAccountsOverride)
    }

    /// 检出指定分支引用的可用性。
    public func canCheckoutReference(_ reference: HeadlessReferenceCandidate) -> Bool {
        ffi.canCheckoutReference(reference: EngineFFI.toFFI(reference))
    }

    /// 将指定分支合并到当前分支的可用性。
    public func canMergeReference(_ reference: HeadlessReferenceCandidate) -> Bool {
        ffi.canMergeReference(reference: EngineFFI.toFFI(reference))
    }

    /// 从指定远端分支拉取到当前分支的可用性。
    public func canPullFromReference(_ reference: HeadlessReferenceCandidate) -> Bool {
        ffi.canPullFromReference(reference: EngineFFI.toFFI(reference))
    }

    /// 推送或发布指定本地分支的可用性。
    public func canPushReference(_ reference: HeadlessReferenceCandidate) -> Bool {
        ffi.canPushReference(reference: EngineFFI.toFFI(reference))
    }

    /// 安全强推指定本地分支的可用性。
    public func canForcePushReference(_ reference: HeadlessReferenceCandidate) -> Bool {
        ffi.canForcePushReference(reference: EngineFFI.toFFI(reference))
    }

    /// 为指定远端分支新建跟踪分支的可用性。
    public func canTrackReference(_ reference: HeadlessReferenceCandidate) -> Bool {
        ffi.canTrackReference(reference: EngineFFI.toFFI(reference))
    }

    /// 批量删除本地分支引用的可用性。
    public func canDeleteReferences(_ references: [HeadlessReferenceCandidate]) -> Bool {
        ffi.canDeleteReferences(references: references.map(EngineFFI.toFFI))
    }

    /// 所选条目中是否存在可暂存改动。
    public func canStageEntries(_ entries: [StatusEntry]) -> Bool {
        ffi.canStageEntries(entries: entries.map(\.ffiValue))
    }

    /// 按 O(1) 选区标记判定是否允许暂存。
    public func canStageFlags(_ flags: HeadlessEntryAvailabilityFlags) -> Bool {
        ffi.canStageFlags(flags: EngineFFI.toFFI(flags))
    }

    /// 所选条目中是否存在可取消暂存改动。
    public func canUnstageEntries(_ entries: [StatusEntry]) -> Bool {
        ffi.canUnstageEntries(entries: entries.map(\.ffiValue))
    }

    /// 按 O(1) 选区标记判定是否允许取消暂存。
    public func canUnstageFlags(_ flags: HeadlessEntryAvailabilityFlags) -> Bool {
        ffi.canUnstageFlags(flags: EngineFFI.toFFI(flags))
    }

    /// 所选条目中是否存在可丢弃改动。
    public func canDiscardEntries(_ entries: [StatusEntry]) -> Bool {
        ffi.canDiscardEntries(entries: entries.map(\.ffiValue))
    }

    /// 按 O(1) 选区标记判定是否允许丢弃改动。
    public func canDiscardFlags(_ flags: HeadlessEntryAvailabilityFlags) -> Bool {
        ffi.canDiscardFlags(flags: EngineFFI.toFFI(flags))
    }

    /// 所选条目中是否存在冲突文件。
    public func canResolveEntries(_ entries: [StatusEntry]) -> Bool {
        ffi.canResolveEntries(entries: entries.map(\.ffiValue))
    }

    /// 按 O(1) 选区标记判定是否允许冲突解决。
    public func canResolveFlags(_ flags: HeadlessEntryAvailabilityFlags) -> Bool {
        ffi.canResolveFlags(flags: EngineFFI.toFFI(flags))
    }

    /// 所选文件中是否存在可恢复到指定冲突版本的条目。
    public func canRestoreConflicts(_ entries: [StatusEntry], to version: ConflictVersion) -> Bool {
        ffi.canRestoreConflicts(
            entries: entries.map(\.ffiValue),
            version: EngineFFI.toFFI(version)
        )
    }

    /// 按 O(1) 标志判定是否允许恢复冲突文件至指定版本。
    public func canRestoreConflictFlags(
        hasUnmergedOrResolved: Bool,
        hasOurs: Bool,
        hasTheirs: Bool,
        hasBase: Bool,
        to version: ConflictVersion
    ) -> Bool {
        ffi.canRestoreConflictFlags(
            hasUnmergedOrResolved: hasUnmergedOrResolved,
            hasOurs: hasOurs,
            hasTheirs: hasTheirs,
            hasBase: hasBase,
            version: EngineFFI.toFFI(version)
        )
    }

    /// 判断本机仓库当前是否可执行指定 `git-svn` 远端操作。
    public func canUseSVN(_ operation: SVNOperation, remote: String) -> Bool {
        ffi.canUseSvn(operation: EngineFFI.toFFI(operation), remote: remote)
    }
}
