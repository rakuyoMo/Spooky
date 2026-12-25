import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessConversationItemKey

/// 讨论列表行身份键，对应 Rust ``FfiConversationItemKey``。
public enum HeadlessConversationItemKey: Sendable, Equatable, Hashable {
    /// 头部。
    case header

    /// 标签行。
    case labels

    /// 描述。
    case description

    /// 评论。
    case comment(Int)

    /// 时间线事件组。
    case event(String)

    /// 代码评审线程。
    case reviewThread(String)

    /// 提交组（日历日零点整秒数）。
    case group(Int64)

    /// 组内提交（完整提交哈希）。
    case commit(String)

    /// 组末空白（日历日零点整秒数）。
    case spacer(Int64)

    /// 发表评论按钮。
    case addComment

    /// 转换为 Rust FFI 身份键枚举。
    package var ffiValue: FfiConversationItemKey {
        switch self {
        case .header: .header
        case .labels: .labels
        case .description: .description
        case .comment(let id): .comment(id: Int64(id))
        case .event(let id): .event(id: id)
        case .reviewThread(let id): .reviewThread(id: id)
        case .group(let dayEpochSecs): .group(dayEpochSecs: dayEpochSecs)
        case .commit(let id): .commit(id: id)
        case .spacer(let dayEpochSecs): .spacer(dayEpochSecs: dayEpochSecs)
        case .addComment: .addComment
        }
    }

    /// 从 Rust FFI 身份键枚举构造。
    package init(ffi: FfiConversationItemKey) {
        switch ffi {
        case .header: self = .header
        case .labels: self = .labels
        case .description: self = .description
        case .comment(let id): self = .comment(Int(id))
        case .event(let id): self = .event(id)
        case .reviewThread(let id): self = .reviewThread(id)
        case .group(let dayEpochSecs): self = .group(dayEpochSecs)
        case .commit(let id): self = .commit(id)
        case .spacer(let dayEpochSecs): self = .spacer(dayEpochSecs)
        case .addComment: self = .addComment
        }
    }
}

// MARK: - HeadlessPullRequestConversationSnapshot

/// 讨论状态机只读快照，对应 Rust ``FfiPullRequestConversationSnapshot``。
public struct HeadlessPullRequestConversationSnapshot: Sendable, Equatable {
    /// 单调递增修订号。
    public let revision: UInt64

    /// 比较范围里的全部提交。
    public let commits: [HistoryCommit]?

    /// 比较范围里的提交作者列表。
    public let contributors: [FileContributor]?

    /// 从 Rust FFI 快照构造。
    package init(ffi: FfiPullRequestConversationSnapshot) {
        revision = ffi.revision
        commits = ffi.commits?.map(EngineFFI.fromFFI)
        contributors = ffi.contributors?.map(FileContributor.init(ffi:))
    }
}

// MARK: - HeadlessPullRequestCommitGroup

/// 讨论时间线中按日聚合的提交组，对应 Rust ``FfiPullRequestCommitGroup``。
public struct HeadlessPullRequestCommitGroup: Sendable, Equatable {
    /// 该组所属日历日零点时间戳。
    public let day: Date

    /// 排序锚定时间（该组首条或代表提交时刻）。
    public let date: Date

    /// 组内提交列表。
    public let commits: [HistoryCommit]

    /// 直接按字段构造按日提交组。
    package init(day: Date, date: Date, commits: [HistoryCommit]) {
        self.day = day
        self.date = date
        self.commits = commits
    }

    /// 从 Rust FFI 提交组构造。
    package init(ffi: FfiPullRequestCommitGroup) {
        day = Date(timeIntervalSince1970: ffi.dayEpochSecs)
        date = Date(timeIntervalSince1970: ffi.dateEpochSecs)
        commits = ffi.commits.map(EngineFFI.fromFFI)
    }
}

// MARK: - HeadlessPullRequestTimelineEventGroup

/// 讨论时间线中相邻同操作者聚合后的事件组，对应 Rust ``FfiPullRequestTimelineEventGroup``。
public struct HeadlessPullRequestTimelineEventGroup: Sendable, Equatable {
    /// 聚合组标识（首条事件标识）。
    public let id: String

    /// 触发事件的用户。
    public let actor: HostingUser?

    /// 聚合组时间。
    public let createdAt: Date

    /// 组内原始事件列表。
    public let events: [PullRequestEvent]

    /// 聚合出的新增标签列表。
    public let addedLabels: [PullRequestLabel]

    /// 聚合出的移除标签列表。
    public let removedLabels: [PullRequestLabel]

    /// 直接按字段构造聚合事件组。
    package init(
        id: String,
        actor: HostingUser?,
        createdAt: Date,
        events: [PullRequestEvent],
        addedLabels: [PullRequestLabel],
        removedLabels: [PullRequestLabel]
    ) {
        self.id = id
        self.actor = actor
        self.createdAt = createdAt
        self.events = events
        self.addedLabels = addedLabels
        self.removedLabels = removedLabels
    }

    /// 从 Rust FFI 事件组构造。
    package init(ffi: FfiPullRequestTimelineEventGroup) {
        id = ffi.id
        actor = ffi.actor.map(HostingUser.init(ffi:))
        createdAt = Date(timeIntervalSince1970: ffi.createdAtEpochSecs)
        events = ffi.events.map(PullRequestEvent.init(ffi:))
        addedLabels = ffi.addedLabels.map(PullRequestLabel.init(ffi:))
        removedLabels = ffi.removedLabels.map(PullRequestLabel.init(ffi:))
    }
}

// MARK: - HeadlessPullRequestTimelineEntry

/// 讨论时间线条目，对应 Rust ``FfiPullRequestTimelineEntry``。
public enum HeadlessPullRequestTimelineEntry: Sendable, Equatable {
    /// 普通评论。
    case comment(PullRequestComment)

    /// 聚合事件组。
    case event(HeadlessPullRequestTimelineEventGroup)

    /// 代码评审线程。
    case reviewThread(PullRequestReviewThread)

    /// 按日提交组。
    case commitGroup(HeadlessPullRequestCommitGroup)

    /// 从 Rust FFI 时间线条目构造。
    package init(ffi: FfiPullRequestTimelineEntry) {
        switch ffi {
        case .comment(let comment):
            self = .comment(PullRequestComment(ffi: comment))

        case .event(let group):
            self = .event(HeadlessPullRequestTimelineEventGroup(ffi: group))

        case .reviewThread(let thread):
            self = .reviewThread(PullRequestReviewThread(ffi: thread))

        case .commitGroup(let group):
            self = .commitGroup(HeadlessPullRequestCommitGroup(ffi: group))
        }
    }
}

// MARK: - HeadlessDiffHunkLineNumber

/// 补丁块单行的新旧行号对，对应 Rust ``FfiDiffHunkLineNumber``。
public struct HeadlessDiffHunkLineNumber: Sendable, Equatable, Hashable {
    /// 旧版本行号。
    public let oldNumber: Int?

    /// 新版本行号。
    public let newNumber: Int?

    /// 转换为 Rust FFI 行号对。
    package var ffiValue: FfiDiffHunkLineNumber {
        FfiDiffHunkLineNumber(
            oldNumber: oldNumber.map(Int64.init),
            newNumber: newNumber.map(Int64.init)
        )
    }

    /// 创建补丁块行号对。
    public init(oldNumber: Int?, newNumber: Int?) {
        self.oldNumber = oldNumber
        self.newNumber = newNumber
    }
}

// MARK: - HeadlessDiffHunkAnchorInput

/// 补丁块行号清单输入，供评审线程锚定算法使用。
public struct HeadlessDiffHunkAnchorInput: Sendable, Equatable, Hashable {
    /// 补丁块序号。
    public let hunkID: Int

    /// 块内各行的新旧行号列表。
    public let lines: [HeadlessDiffHunkLineNumber]

    /// 转换为 Rust FFI 锚定输入记录。
    package var ffiValue: FfiDiffHunkAnchorInput {
        FfiDiffHunkAnchorInput(
            // swiftformat:disable:next acronyms
            hunkId: Int64(hunkID),
            lines: lines.map(\.ffiValue)
        )
    }

    /// 创建补丁块锚定输入。
    public init(hunkID: Int, lines: [HeadlessDiffHunkLineNumber]) {
        self.hunkID = hunkID
        self.lines = lines
    }
}

// MARK: - HeadlessHunkAnchoredThreads

/// 锚定到单个补丁块的评审线程集合。
public struct HeadlessHunkAnchoredThreads: Sendable, Equatable {
    /// 目标补丁块序号。
    public let hunkID: Int

    /// 锚定到该块的线程列表。
    public let threads: [PullRequestReviewThread]

    /// 直接按字段构造块锚定结果。
    package init(hunkID: Int, threads: [PullRequestReviewThread]) {
        self.hunkID = hunkID
        self.threads = threads
    }

    /// 从 Rust FFI 块锚定结果构造。
    package init(ffi: FfiHunkAnchoredThreads) {
        // swiftformat:disable:next acronyms
        hunkID = Int(ffi.hunkId)
        threads = ffi.threads.map(PullRequestReviewThread.init(ffi:))
    }
}

// MARK: - HeadlessAnchoredReviewThreads

/// 文件级与补丁块级评审线程的锚定划分结果。
public struct HeadlessAnchoredReviewThreads: Sendable, Equatable {
    /// 文件头展示的线程（文件级或过时/无法锚定行号的线程）。
    public let headerThreads: [PullRequestReviewThread]

    /// 锚定到各补丁块的线程分组列表。
    public let hunkThreads: [HeadlessHunkAnchoredThreads]

    /// 直接按字段构造锚定划分结果。
    package init(
        headerThreads: [PullRequestReviewThread],
        hunkThreads: [HeadlessHunkAnchoredThreads]
    ) {
        self.headerThreads = headerThreads
        self.hunkThreads = hunkThreads
    }

    /// 从 Rust FFI 锚定划分结果构造。
    package init(ffi: FfiAnchoredReviewThreads) {
        headerThreads = ffi.headerThreads.map(PullRequestReviewThread.init(ffi:))
        hunkThreads = ffi.hunkThreads.map(HeadlessHunkAnchoredThreads.init(ffi:))
    }
}

// MARK: - HeadlessReviewFileRef

/// 变更集文件新旧路径引用，供按文件统计评审评论数使用。
public struct HeadlessReviewFileRef: Sendable, Equatable, Hashable {
    /// 当前路径。
    public let path: String

    /// 重命名前路径（若有）。
    public let originalPath: String?

    /// 转换为 Rust FFI 文件引用。
    package var ffiValue: FfiReviewFileRef {
        FfiReviewFileRef(path: path, originalPath: originalPath)
    }

    /// 创建变更集文件引用。
    public init(path: String, originalPath: String? = nil) {
        self.path = path
        self.originalPath = originalPath
    }
}

// MARK: - HeadlessDiffSnippetRowKind

/// 评审线程内嵌 Diff 片段的行类型，对应 Rust ``FfiDiffSnippetRowKind``。
public enum HeadlessDiffSnippetRowKind: Sendable, Equatable, Hashable {
    /// 新增行。
    case added

    /// 删除行。
    case deleted

    /// 上下文行。
    case context

    /// 从 Rust FFI 行类型构造。
    package init(ffi: FfiDiffSnippetRowKind) {
        switch ffi {
        case .added: self = .added
        case .deleted: self = .deleted
        case .context: self = .context
        }
    }
}

// MARK: - HeadlessDiffSnippetRow

/// 评审线程内嵌 Diff 片段的单行数据，对应 Rust ``FfiDiffSnippetRow``。
public struct HeadlessDiffSnippetRow: Sendable, Equatable, Identifiable {
    /// 片段内行序号。
    public let id: Int

    /// 行类型。
    public let kind: HeadlessDiffSnippetRowKind

    /// 旧文件行号。
    public let oldNumber: Int?

    /// 新文件行号。
    public let newNumber: Int?

    /// 去除前缀符号后的代码原文。
    public let code: String

    /// 是否属于评论指向的目标行范围。
    public let isTarget: Bool

    /// 从 Rust FFI 片段行构造。
    package init(ffi: FfiDiffSnippetRow) {
        id = Int(ffi.id)
        kind = HeadlessDiffSnippetRowKind(ffi: ffi.kind)
        oldNumber = ffi.oldNumber.map(Int.init)
        newNumber = ffi.newNumber.map(Int.init)
        code = ffi.code
        isTarget = ffi.isTarget
    }
}

// MARK: - HeadlessMentionTrigger

/// `@` 提及补全的触发范围与查询词，对应 Rust ``FfiMentionTrigger``。
public struct HeadlessMentionTrigger: Sendable, Equatable, Hashable {
    /// `@` 之后的查询前缀文本。
    public let query: String

    /// 触发区间起始 UTF-16 偏移（包含 `@`）。
    public let utf16Location: Int

    /// 触发区间 UTF-16 长度（包含 `@`）。
    public let utf16Length: Int

    /// 从 Rust FFI 提及触发记录构造。
    package init(ffi: FfiMentionTrigger) {
        query = ffi.query
        utf16Location = Int(ffi.utf16Location)
        utf16Length = Int(ffi.utf16Length)
    }
}
