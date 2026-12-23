import Foundation

// MARK: - PullRequestReviewState

/// 代码评审提交的状态。
public enum PullRequestReviewState: String, Sendable, Hashable {
    /// 批准通过。
    case approved

    /// 要求修改。
    case changesRequested

    /// 仅发表评审意见。
    case commented

    /// 评审已被驳回或撤销。
    case dismissed
}

// MARK: - PullRequestEventKind

/// 请求讨论时间线中的事件类型。
public enum PullRequestEventKind: Sendable, Hashable {
    /// 添加了标签。
    case labeled(PullRequestLabel)

    /// 移除了标签。
    case unlabeled(PullRequestLabel)

    /// 关联了里程碑。
    case milestoned(String)

    /// 取消了里程碑。
    case demilestoned(String)

    /// 指派了负责人。
    case assigned(HostingUser)

    /// 取消了负责人。
    case unassigned(HostingUser)

    /// 请求指定用户或团队评审。
    case reviewRequested(String)

    /// 取消了对指定用户或团队的评审请求。
    case reviewRequestRemoved(String)

    /// 修改了标题。
    case renamed(from: String, to: String)

    /// 关闭了请求。
    case closed

    /// 重新打开了请求。
    case reopened

    /// 合并了请求。
    case merged

    /// 转为草稿状态。
    case markedDraft

    /// 标记为可评审状态。
    case markedReady

    /// 修改了目标分支。
    case targetBranchChanged(from: String?, to: String?)

    /// 源分支被强制推送更新。
    case forcePushed

    /// 源分支被删除。
    case sourceBranchDeleted

    /// 源分支被恢复。
    case sourceBranchRestored

    /// 锁定了对话。
    case locked(reason: String?)

    /// 解锁了对话。
    case unlocked

    /// 提交了一次代码评审。
    case reviewSubmitted(state: PullRequestReviewState, body: String)

    /// 托管服务生成的其余系统事件文本。
    case systemNote(String)
}

// MARK: - PullRequestEvent

/// 请求讨论区中的一条时间线事件。
public struct PullRequestEvent: Sendable, Hashable, Identifiable {
    /// 事件唯一标识。
    public let id: String

    /// 触发事件的用户；系统操作或账号已注销时为 nil。
    public let actor: HostingUser?

    /// 事件发生时间。
    public let createdAt: Date

    /// 事件类型与详情。
    public let kind: PullRequestEventKind

    /// 创建时间线事件。
    public init(id: String, actor: HostingUser?, createdAt: Date, kind: PullRequestEventKind) {
        self.id = id
        self.actor = actor
        self.createdAt = createdAt
        self.kind = kind
    }
}

// MARK: - PullRequestDiffSide

/// 代码评审评论所在的 Diff 侧别。
public enum PullRequestDiffSide: String, Sendable, Hashable {
    /// 变更前（左侧 / 旧版本）。
    case left

    /// 变更后（右侧 / 新版本）。
    case right
}

// MARK: - PullRequestCodeLocation

/// 代码评审评论在 Diff 中的精确位置及片段上下文。
public struct PullRequestCodeLocation: Sendable, Hashable {
    /// 文件路径（通常为新版本路径）。
    public let path: String

    /// 重命名前的旧路径；未重命名或服务端未给出时为 nil。
    public let originalPath: String?

    /// 多行评论的起始行号；单行或文件级评论为 nil。
    public let startLine: Int?

    /// 目标行号（单行评论所在行，或多行评论的结束行）；文件级评论为 nil。
    public let endLine: Int?

    /// 目标行所在的 Diff 侧别。
    public let side: PullRequestDiffSide

    /// 多行评论起始行所在的 Diff 侧别；未单独给出时为 nil。
    public let startSide: PullRequestDiffSide?

    /// 带 `@@ ... @@` 头的统一 Diff 上下文片段。
    public let diffHunk: String

    /// 对应代码行在最新提交中是否已过时或被移动。
    public let isOutdated: Bool

    /// 是否为整文件级评论（不指向具体代码行）。
    public let isFileLevel: Bool

    /// 创建代码位置描述。
    public init(
        path: String,
        originalPath: String? = nil,
        startLine: Int? = nil,
        endLine: Int? = nil,
        side: PullRequestDiffSide,
        startSide: PullRequestDiffSide? = nil,
        diffHunk: String,
        isOutdated: Bool = false,
        isFileLevel: Bool = false
    ) {
        self.path = path
        self.originalPath = originalPath
        self.startLine = startLine
        self.endLine = endLine
        self.side = side
        self.startSide = startSide
        self.diffHunk = diffHunk
        self.isOutdated = isOutdated
        self.isFileLevel = isFileLevel
    }
}

// MARK: - PullRequestReviewThread

/// 一组围绕同一代码位置展开的评审评论线程。
public struct PullRequestReviewThread: Sendable, Hashable, Identifiable {
    /// 线程唯一标识（GitHub 为根评论编号字符串，GitLab 为讨论 ID）。
    public let id: String

    /// 线程关联的代码位置与 Diff 片段。
    public let location: PullRequestCodeLocation

    /// 线程是否已标记为已解决。
    public let isResolved: Bool

    /// 线程内的评论列表，按时间先后排序。
    public let comments: [PullRequestComment]

    /// 线程的创建时间，取首条评论时间；空线程回退为 `.distantPast`。
    public var createdAt: Date {
        comments.first?.createdAt ?? .distantPast
    }

    /// 创建代码评审评论线程。
    public init(
        id: String,
        location: PullRequestCodeLocation,
        isResolved: Bool,
        comments: [PullRequestComment]
    ) {
        self.id = id
        self.location = location
        self.isResolved = isResolved
        self.comments = comments
    }
}

// MARK: - PullRequestDiscussion

/// 请求讨论区的完整内容：普通评论、时间线事件与代码评审线程。
public struct PullRequestDiscussion: Sendable, Hashable {
    /// 普通对话评论列表。
    public let comments: [PullRequestComment]

    /// 时间线事件列表。
    public let events: [PullRequestEvent]

    /// 行内或文件级代码评审线程列表。
    public let reviewThreads: [PullRequestReviewThread]

    /// 创建请求讨论区内容。
    public init(
        comments: [PullRequestComment] = [],
        events: [PullRequestEvent] = [],
        reviewThreads: [PullRequestReviewThread] = []
    ) {
        self.comments = comments
        self.events = events
        self.reviewThreads = reviewThreads
    }
}
