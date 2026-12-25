import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessPollRefreshRequested

/// 远端后台轮询到期触发的刷新请求。
public struct HeadlessPollRefreshRequested: Sendable, Equatable {
    /// 发起请求时的会话代次。
    public let generation: Int

    /// 所属轮询周期代数。
    public let epoch: UInt64

    /// 构造轮询刷新请求。
    public init(generation: Int, epoch: UInt64) {
        self.generation = generation
        self.epoch = epoch
    }
}

// MARK: - HeadlessWorkingCopySummary

/// 工作区状态 O(1) 预计算摘要。
public struct HeadlessWorkingCopySummary: Sendable, Equatable {
    /// 当前分支信息。
    public let branch: BranchStatus

    /// 状态条目总数。
    public let entryCount: Int

    /// 未解决冲突条目总数。
    public let conflictCount: Int

    /// 是否存在任意已暂存改动。
    public let hasStagedChanges: Bool

    /// 是否存在任意未暂存改动（含未跟踪与冲突）。
    public let hasUnstagedChanges: Bool

    /// 工作区是否干净。
    public let isClean: Bool

    /// 当前仍处于冲突状态的文件路径集合。
    public let conflictedPaths: Set<String>
}

// MARK: - HeadlessRefreshTicket

/// 成功发起一次刷新后发放的代次与请求票据。
public struct HeadlessRefreshTicket: Sendable, Equatable {
    /// 发起本次刷新时的会话代次。
    public let generation: Int

    /// 单调递增刷新标识。
    public let refreshID: UInt64

    /// 实际是否按完整刷新执行（本机仓库恒为 `true`）。
    public let effectiveFull: Bool

    /// 本次刷新是否记入 Activity。
    public let recordsActivity: Bool

    /// 轮询轻量刷新时顺带探查工作区哈希的当前选中条目。
    public let probeEntry: StatusEntry?
}

// MARK: - HeadlessRefreshBeginOutcome

/// 发起刷新时的裁决结果。
public enum HeadlessRefreshBeginOutcome: Sendable, Equatable {
    /// 无打开仓库、已关闭或正在写入，拒绝发起。
    case blocked

    /// 已合并到当前进行中的刷新。
    case coalesced(pendingFullRefresh: Bool)

    /// 已分配独立票据并开始刷新。
    case started(HeadlessRefreshTicket)
}

// MARK: - HeadlessApplyRefreshOutcome

/// 成功应用刷新快照后的状态变动摘要。
public struct HeadlessApplyRefreshOutcome: Sendable, Equatable {
    /// 递增后的工作区快照修订号。
    public let revision: UInt64

    /// 与上一份快照相比，状态或分支是否发生实质变化。
    public let statusChanged: Bool

    /// 探测条目的工作区内容哈希是否变化。
    public let contentChanged: Bool

    /// 保留或迁移后的当前选中行标识。
    public let selectedID: StatusRowID?

    /// 保留或迁移后的当前多选行标识列表。
    public let selectedIDs: [StatusRowID]

    /// `selectedID` 是否发生变化。
    public let selectionChanged: Bool

    /// 生效的 Diff 显示侧。
    public let diffSide: DiffSide

    /// 本次快照切换后在 Rust 引擎内同步退役的行选区模型标识列表。
    public let retiredDiffModels: [UInt64]
}

// MARK: - HeadlessRefreshExecutionOutcome

/// 生产刷新快路径单步执行与快照应用结果。
public struct HeadlessRefreshExecutionOutcome: Sendable, Equatable {
    /// 读到的工作区状态条目总数。
    public let entryCount: Int

    /// 校验代次与刷新标识后成功应用的快照结果；失效时为 `nil`。
    public let applied: HeadlessApplyRefreshOutcome?

    /// 仅当状态相对上一份快照发生变化或首次加载时携带原始 porcelain v2 字节。
    public let changedRawPorcelain: Data?
}

// MARK: - HeadlessFinishRefreshOutcome

/// 单次刷新收尾结果。
public enum HeadlessFinishRefreshOutcome: Sendable, Equatable {
    /// 代次或标识已失效，忽略收尾。
    case ignored

    /// 本次刷新正常结束。
    case finished(shouldRunFullRefresh: Bool)
}

// MARK: - HeadlessSetActiveOutcome

/// 前后台活跃度切换结果。
public struct HeadlessSetActiveOutcome: Sendable, Equatable {
    /// 远端仓库前后台切换时是否需重启后台轮询。
    public let restartPolling: Bool

    /// 从后台切回前台时是否触发一次完整刷新。
    public let triggerFullRefresh: Bool
}

// MARK: - HeadlessWorkspaceProgressState

/// 占用工作区整页进度状态。
public struct HeadlessWorkspaceProgressState: Sendable, Equatable {
    /// 结构化整页进度种类。
    public let kind: WorkspaceProgressDescriptor

    /// Git 流式输出末端实时进度说明。
    public let detail: String?
}

// MARK: - HeadlessDiffViewState

/// 单文件工作区 Diff 与选中状态快照。
public struct HeadlessDiffViewState: Sendable, Equatable {
    /// 当前选中文件行标识。
    public let selectedID: StatusRowID?

    /// 当前多选文件行标识列表。
    public let selectedIDs: [StatusRowID]

    /// 当前显示的 Diff 侧。
    public let diffSide: DiffSide

    /// 最近一次开始或完成加载的 Diff 侧。
    public let loadedDiffSide: DiffSide?

    /// 大 Diff 放行开关。
    public let showsLargeDiff: Bool

    /// 单文件 Diff 底栏 “显示整个文件” 开关。
    public let diffShowsEntireFile: Bool

    /// 是否正在加载单文件 Diff。
    public let isLoadingDiff: Bool

    /// 最近一次加载 Diff 对应的条目与工作区内容哈希基线。
    public let contentHash: (rowID: StatusRowID, hash: String?)?

    /// 已观察到的有效主题与语法着色开关。
    public let diffAppearance: (themeID: String, colorsSyntax: Bool)?

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.selectedID == rhs.selectedID
            && lhs.selectedIDs == rhs.selectedIDs
            && lhs.diffSide == rhs.diffSide
            && lhs.loadedDiffSide == rhs.loadedDiffSide
            && lhs.showsLargeDiff == rhs.showsLargeDiff
            && lhs.diffShowsEntireFile == rhs.diffShowsEntireFile
            && lhs.isLoadingDiff == rhs.isLoadingDiff
            && lhs.contentHash?.rowID == rhs.contentHash?.rowID
            && lhs.contentHash?.hash == rhs.contentHash?.hash
            && lhs.diffAppearance?.themeID == rhs.diffAppearance?.themeID
            && lhs.diffAppearance?.colorsSyntax == rhs.diffAppearance?.colorsSyntax
    }
}

// MARK: - HeadlessRemotePollingState

/// 远端自适应轮询调度只读快照。
public struct HeadlessRemotePollingState: Sendable, Equatable {
    /// 窗口当前是否位于前台活跃状态。
    public let isActive: Bool

    /// 当前轮询代数。
    public let epoch: UInt64

    /// 最近读取耗时样本。
    public let recentReads: [Duration]

    /// 当前基础轮询间隔。
    public let baseInterval: Duration

    /// 当前生效轮询间隔。
    public let currentInterval: Duration
}

// MARK: - HeadlessReconnectionRecoveryOutcome

/// 重连核对完成后的结算结果。
public struct HeadlessReconnectionRecoveryOutcome: Sendable, Equatable {
    /// 此前登记并被消费的中断写操作。
    public let interruptedWrite: InterruptedWrite?

    /// 晚于中断时刻的有效核对记录。
    public let verifiedRecovery: RemoteRecoverySnapshot?

    /// 本次重连写入的最新恢复快照。
    public let recovery: RemoteRecoverySnapshot?

    /// 远端服务器是否具备可用废纸篓程序。
    public let serverHasTrash: Bool
}

// MARK: - HeadlessCommitDraft

/// 提交标题与正文草稿。
public struct HeadlessCommitDraft: Sendable, Equatable {
    /// 标题草稿。
    public let subject: String

    /// 正文草稿。
    public let body: String

    /// 构造提交草稿。
    public init(subject: String, body: String) {
        self.subject = subject
        self.body = body
    }
}

// MARK: - HeadlessCommitMessagePlan

/// 按注释配置整理提交信息后的处理计划。
public enum HeadlessCommitMessagePlan: Sendable, Equatable {
    /// 无需询问，直接采用最终文本。
    case ready(String)

    /// 存在注释行且需要用户选择保留或删除。
    case needsPrompt(stripped: String, original: String, strippedIsEmpty: Bool)
}

// MARK: - HeadlessCommitDraftSnapshot

/// 提交草稿与提交锁定标量的轻量只读快照。
public struct HeadlessCommitDraftSnapshot: Sendable, Equatable {
    /// 当前标题草稿。
    public let commitSubject: String

    /// 当前正文草稿。
    public let commitBody: String

    /// 是否处于修补（Amend）模式。
    public let amend: Bool

    /// 进入修补前保存的普通草稿。
    public let originalDraft: HeadlessCommitDraft?

    /// 本次提交是否跳过提交钩子。
    public let skipHooks: Bool

    /// 是否正在提交中。
    public let isCommitting: Bool

    /// 是否显示提交转圈进度。
    public let showsCommitProgress: Bool

    /// 构造轻量提交草稿快照。
    public init(
        commitSubject: String,
        commitBody: String,
        amend: Bool,
        originalDraft: HeadlessCommitDraft?,
        skipHooks: Bool,
        isCommitting: Bool,
        showsCommitProgress: Bool
    ) {
        self.commitSubject = commitSubject
        self.commitBody = commitBody
        self.amend = amend
        self.originalDraft = originalDraft
        self.skipHooks = skipHooks
        self.isCommitting = isCommitting
        self.showsCommitProgress = showsCommitProgress
    }
}

// MARK: - HeadlessSessionCommitSnapshot

/// 提交区与进行中操作状态只读快照。
public struct HeadlessSessionCommitSnapshot: Sendable {
    /// 当前标题草稿。
    public let commitSubject: String

    /// 当前正文草稿。
    public let commitBody: String

    /// 是否处于修补（Amend）模式。
    public let amend: Bool

    /// 进入修补前保存的普通草稿。
    public let originalDraft: HeadlessCommitDraft?

    /// 本次提交是否跳过提交钩子。
    public let skipHooks: Bool

    /// 是否正在提交中。
    public let isCommitting: Bool

    /// 是否显示提交转圈进度。
    public let showsCommitProgress: Bool

    /// 当前提交尝试递增标识。
    public let commitAttemptID: UInt64

    /// 是否处于提交成功后的等待重置窗口。
    public let isAwaitingCommitReset: Bool

    /// 当前工作区进行中操作与最近提交上下文（FFI 结构，供跨层组装）。
    package let context: FfiWorkingCopyContext?

    /// 已解决但尚未被上下文读取消解的冲突路径集合。
    public let pendingResolvedPaths: Set<String>

    /// 仓库生效的提交配置。
    public let commitConfiguration: CommitConfiguration?

    /// 本机 `git-svn` 远端列表。
    public let svnRemotes: [SVNRemote]

    /// 待核对的 `git-svn` 发布远端名。
    public let pendingSVNRemote: String?
}

// MARK: - HeadlessEntryAvailabilityFlags

/// 工作区文件选区 O(1) 布尔摘要标记。
public struct HeadlessEntryAvailabilityFlags: Sendable, Equatable {
    /// 是否存在未暂存改动。
    public let hasUnstaged: Bool

    /// 是否存在已暂存改动。
    public let hasStaged: Bool

    /// 是否存在可丢弃文件。
    public let hasDiscardable: Bool

    /// 是否存在冲突文件。
    public let hasConflicted: Bool

    /// 构造选区可用性标记。
    public init(
        hasUnstaged: Bool = false,
        hasStaged: Bool = false,
        hasDiscardable: Bool = false,
        hasConflicted: Bool = false
    ) {
        self.hasUnstaged = hasUnstaged
        self.hasStaged = hasStaged
        self.hasDiscardable = hasDiscardable
        self.hasConflicted = hasConflicted
    }
}

// MARK: - HeadlessReferenceAvailabilitySummary

/// 引用可用性摘要。
public struct HeadlessReferenceAvailabilitySummary: Sendable, Equatable {
    /// 引用快照是否已读出。
    public let isLoaded: Bool

    /// 已配置的远端名称列表。
    public let remoteNames: [String]

    /// 已配置的远端 URL 列表。
    public let remoteURLs: [String]

    /// 本地分支完整引用名集合。
    public let localBranchIDs: Set<String>

    /// 非符号远端跟踪分支完整引用名集合。
    public let remoteBranchIDs: Set<String>
}

// MARK: - HeadlessReferenceCandidate

/// 引用级可用性判定候选信息。
public struct HeadlessReferenceCandidate: Sendable, Equatable {
    /// 完整引用名。
    public let id: String

    /// 是否为本地分支。
    public let isLocal: Bool

    /// 是否为远端跟踪分支。
    public let isRemote: Bool

    /// 配置的上游完整引用名。
    public let upstream: String?

    /// 构造引用级可用性候选信息。
    public init(id: String, isLocal: Bool, isRemote: Bool, upstream: String? = nil) {
        self.id = id
        self.isLocal = isLocal
        self.isRemote = isRemote
        self.upstream = upstream
    }

    /// 从领域引用模型直接构造候选信息。
    public init(_ reference: RepositoryReference) {
        self.init(
            id: reference.id,
            isLocal: reference.isLocal,
            isRemote: reference.isRemote,
            upstream: reference.upstream
        )
    }
}
