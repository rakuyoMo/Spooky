import SpookyMacAdapters
import SpookyServices

extension RepositorySession {
    /// 仓库能接受写入：有仓库，服务器仓库已连上。仓库正有写操作时同样为真，新的写操作排进队列。
    var canWrite: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canWrite
    }

    /// 文件列表的勾选与文件动作能否点：仓库能接受写入，改动工作区或索引的写操作又没有在执行（文件列表没有变灰），
    /// 本会话的暂存执行期间只有勾选框可点；获取、推送这类写操作执行或排队时照样可点，点了排队。
    var canWriteFiles: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        touchWriteQueue()
        return engineHandle.canWriteFiles
    }

    /// 文件列表的勾选框能否点：文件动作可用，或本会话正在暂存、新的请求并进它。
    var canToggleStaging: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        touchWriteQueue()
        return engineHandle.canToggleStaging
    }

    /// 这个仓库有用户发起的写操作在执行或排队，不论是哪个窗口提交的；只有后台自动获取在执行时为假。
    var hasUserWrite: Bool {
        _ = engineStateRevision
        touchWriteQueue()
        return engineHandle.hasUserWrite
    }

    /// 改动工作区或索引的写操作正在执行（含别的窗口提交的），又不是本会话正在执行的文件级暂存；文件列表的图标与文件名随之变灰。
    var isWorkingCopyLocked: Bool {
        _ = engineStateRevision
        touchWriteQueue()
        return engineHandle.isWorkingCopyLocked
    }

    /// 新建请求的条件：有远端属于已登录账号的托管服务，对应到一个账号或同一实例上有几个账号待选都算。
    var canCreatePullRequest: Bool {
        _ = engineStateRevision
        _ = pullRequests.remotes
        _ = pullRequests.accounts.items

        let remoteURLs = pullRequests.remotes.compactMap(\.url)

        if pullRequests.accounts.core === engine.core.hostingAccounts {
            return engineHandle.canCreatePullRequest(remoteURLsOverride: remoteURLs)
        }

        let associations = PullRequestAssociations.load(from: engine.persistence)
        let accounts = pullRequests.accounts.items

        return remoteURLs.contains { url in
            switch PullRequestTarget.resolve(remoteURL: url, accounts: accounts, associations: associations) {
            case .resolved, .chooseAccount: true
            case .noAccount, .unsupported: false
            }
        }
    }

    /// 菜单、工具栏、右键菜单与拖放共用的获取条件：需要已配置远端。
    var canFetch: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot
        return engineHandle.canFetch
    }

    /// 拉取需要可同步的当前分支，以及至少一个远端分支。
    var canPull: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot
        return engineHandle.canPull
    }

    /// 推送当前分支需要已出生的本地分支与远端。
    var canPush: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot
        return engineHandle.canPush
    }

    /// 没有远端时推送 HEAD 的入口改为发布仓库；引用快照还没读出时不算没有远端。
    var pushPublishesRepository: Bool {
        _ = engineStateRevision
        _ = history.snapshot
        return engineHandle.pushPublishesRepository
    }

    /// 工具栏、主菜单与工作区右键的 Push：有远端时同 ``canPush``；没有远端时转到发布仓库，
    /// 仍要求 HEAD 是已有提交的本地分支，并且能发布仓库。
    var canPushHead: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot
        _ = pullRequests.accounts.items
        return engineHandle.canPushHead(hasAccountsOverride: !pullRequests.accounts.items.isEmpty)
    }

    /// 发布仓库把新仓库建在登录的账号下，没有账号时不可用。
    var canPublishRepository: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = pullRequests.accounts.items
        return engineHandle.canPublishRepository(hasAccountsOverride: !pullRequests.accounts.items.isEmpty)
    }

    /// 发布需要本地分支与远端。
    var canPublish: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot
        return engineHandle.canPublish
    }

    /// 合并需要可同步的当前分支，以及它以外的分支。
    var canMerge: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot
        return engineHandle.canMerge
    }

    /// 新建分支需要 HEAD 已有提交，且没有进行中的操作。
    var canCreateBranch: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canCreateBranch
    }

    /// 从指定引用或提交新建分支，起点不依赖当前 HEAD。
    var canCreateBranchFromReference: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canCreateBranchFromReference
    }

    /// 当前分支已附着、已有提交且没有进行中的操作。
    var hasCurrentBranch: Bool {
        _ = engineStateRevision
        return engineHandle.hasCurrentBranch
    }

    /// 双击或右键检出指定分支；远端分支检出已有或新建的跟踪分支。
    func canCheckout(_ reference: RepositoryReference) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canCheckoutReference(HeadlessReferenceCandidate(reference))
    }

    /// 把指定分支合并到当前分支。
    func canMerge(_ reference: RepositoryReference) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canMergeReference(HeadlessReferenceCandidate(reference))
    }

    /// 从指定远端分支拉取到当前分支。
    func canPull(from reference: RepositoryReference) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canPullFromReference(HeadlessReferenceCandidate(reference))
    }

    /// 推送或发布指定的本地分支。
    func canPush(_ reference: RepositoryReference) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot
        return engineHandle.canPushReference(HeadlessReferenceCandidate(reference))
    }

    /// 安全强推指定的本地分支：租约要拿上游作比较，上游须是仍然存在的远端分支。
    func canForcePush(_ reference: RepositoryReference) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot
        return engineHandle.canForcePushReference(HeadlessReferenceCandidate(reference))
    }

    /// 为指定远端分支新建跟踪分支。
    func canTrack(_ reference: RepositoryReference) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canTrackReference(HeadlessReferenceCandidate(reference))
    }

    /// 删除只针对本地分支，当前分支不能删除。
    func canDelete(_ references: [RepositoryReference]) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canDeleteReferences(references.map(HeadlessReferenceCandidate.init))
    }

    /// 所选文件中存在未暂存的改动。
    func canStage(_ entries: [StatusEntry]) -> Bool {
        _ = engineStateRevision
        touchWriteQueue()

        let hasUnstaged = entries.contains(where: \.hasUnstagedChanges)
        return engineHandle.canStageFlags(HeadlessEntryAvailabilityFlags(hasUnstaged: hasUnstaged))
    }

    /// 所选文件中存在已暂存的改动。
    func canUnstage(_ entries: [StatusEntry]) -> Bool {
        _ = engineStateRevision
        touchWriteQueue()

        let hasStaged = entries.contains(where: \.hasStagedChanges)
        return engineHandle.canUnstageFlags(HeadlessEntryAvailabilityFlags(hasStaged: hasStaged))
    }

    /// 丢弃需要至少一个有改动的文件，未改动与被忽略的文件没有可丢弃的内容；执行前仍会确认。
    func canDiscard(_ entries: [StatusEntry]) -> Bool {
        _ = engineStateRevision
        touchWriteQueue()

        let hasDiscardable = entries.contains { $0.kind != .unchanged && $0.kind != .ignored }
        return engineHandle.canDiscardFlags(HeadlessEntryAvailabilityFlags(hasDiscardable: hasDiscardable))
    }

    /// 采用一侧与标记已解决只作用于冲突文件。
    func canResolve(_ entries: [StatusEntry]) -> Bool {
        _ = engineStateRevision
        touchWriteQueue()

        let hasConflicted = entries.contains { $0.kind == .conflicted }
        return engineHandle.canResolveFlags(HeadlessEntryAvailabilityFlags(hasConflicted: hasConflicted))
    }
}
