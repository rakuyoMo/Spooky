import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - PullRequestConversationItem

/// 讨论列表的一行：头部、标签、描述、评论、提交组与组里的提交，最后是发表评论。
enum PullRequestConversationItem {
    /// 标题与编号、状态与合并说明、指派人与作者头像。
    case header

    /// 请求的标签；没有标签、也不能增删标签时没有这一行。
    case labels

    /// 请求的描述。
    case description

    /// 一条评论。
    case comment(PullRequestComment)

    /// 一条或聚合后的时间线事件记录。
    case event(PullRequestTimelineEventGroup)

    /// 一组围绕特定代码位置的评审线程卡片。
    case reviewThread(PullRequestReviewThread)

    /// 同一天加入的提交，可以折叠。
    case group(PullRequestCommitGroup)

    /// 组里的一个提交。
    case commit(HistoryCommit)

    /// 组末的空白；带组所在那天的零点。
    case spacer(Date)

    /// 发表评论的按钮。
    case addComment

    /// 行的身份：选择与折叠按它记在底层无头引擎里，重新读取后据此恢复。
    enum Key: Hashable {
        /// 头部。
        case header

        /// 标签。
        case labels

        /// 描述。
        case description

        /// 评论，带托管服务上的编号。
        case comment(Int)

        /// 时间线事件组，带首条事件编号。
        case event(String)

        /// 代码评审线程，带线程编号。
        case reviewThread(String)

        /// 提交组，带组所在那天的零点。
        case group(Date)

        /// 提交，带完整哈希。
        case commit(String)

        /// 组末的空白，带组所在那天的零点。
        case spacer(Date)

        /// 发表评论。
        case addComment

        /// 转换为无头讨论引擎行身份键。
        var headless: HeadlessConversationItemKey {
            switch self {
            case .header: .header
            case .labels: .labels
            case .description: .description
            case .comment(let id): .comment(id)
            case .event(let id): .event(id)
            case .reviewThread(let id): .reviewThread(id)
            case .group(let day): .group(Int64(day.timeIntervalSince1970.rounded()))
            case .commit(let id): .commit(id)
            case .spacer(let day): .spacer(Int64(day.timeIntervalSince1970.rounded()))
            case .addComment: .addComment
            }
        }

        /// 从无头讨论引擎行身份键构造。
        init(headless: HeadlessConversationItemKey) {
            switch headless {
            case .header: self = .header
            case .labels: self = .labels
            case .description: self = .description
            case .comment(let id): self = .comment(id)
            case .event(let id): self = .event(id)
            case .reviewThread(let id): self = .reviewThread(id)
            case .group(let secs): self = .group(Date(timeIntervalSince1970: TimeInterval(secs)))
            case .commit(let id): self = .commit(id)
            case .spacer(let secs): self = .spacer(Date(timeIntervalSince1970: TimeInterval(secs)))
            case .addComment: self = .addComment
            }
        }
    }

    /// 行的身份。
    var key: Key {
        switch self {
        case .header: .header
        case .labels: .labels
        case .description: .description
        case .comment(let comment): .comment(comment.id)
        case .event(let group): .event(group.id)
        case .reviewThread(let thread): .reviewThread(thread.id)
        case .group(let group): .group(group.day)
        case .commit(let commit): .commit(commit.id)
        case .spacer(let day): .spacer(day)
        case .addComment: .addComment
        }
    }

    /// 描述、评论、提交组与提交可以选中；头部、标签、时间线事件、评审线程、组末的空白与发表评论不能。
    var isSelectable: Bool {
        switch self {
        case .description, .comment, .group, .commit: true
        case .header, .labels, .event, .reviewThread, .spacer, .addComment: false
        }
    }

    /// 描述之后的时间线：委托 Rust ``HeadlessPullRequestConversationEngine.buildTimeline`` 完成稳定归并。
    static func timeline(
        comments: [PullRequestComment],
        events: [PullRequestEvent] = [],
        reviewThreads: [PullRequestReviewThread] = [],
        commits: [HistoryCommit],
        calendar: Calendar = .current
    ) -> [Self] {
        let dayStarts = commits.map { calendar.startOfDay(for: $0.commitDate) }

        return HeadlessPullRequestConversationEngine.buildTimeline(
            comments: comments,
            events: events,
            reviewThreads: reviewThreads,
            commits: commits,
            dayStarts: dayStarts
        )
        .map { entry in
            switch entry {
            case .comment(let comment):
                .comment(comment)

            case .event(let group):
                .event(PullRequestTimelineEventGroup(headless: group))

            case .reviewThread(let thread):
                .reviewThread(thread)

            case .commitGroup(let group):
                .group(PullRequestCommitGroup(headless: group))
            }
        }
    }
}

// MARK: - PullRequestTimelineEventGroup

/// 讨论时间线上的一条事件或连续聚合的标签变更事件组。
struct PullRequestTimelineEventGroup: Equatable {
    /// 事件组的唯一标识，取组内第一条事件编号。
    let id: String

    /// 触发操作的用户。
    let actor: HostingUser?

    /// 组内第一条事件的时间。
    let createdAt: Date

    /// 组内包含的原始事件，按发生先后排列。
    let events: [PullRequestEvent]

    /// 组内新增的标签列表（去重并保持首次出现顺序）。
    let addedLabels: [PullRequestLabel]

    /// 组内移除的标签列表（去重并保持首次出现顺序）。
    let removedLabels: [PullRequestLabel]

    /// 组内首条事件；常规非标签事件组直接取用它来渲染语义。
    var primaryEvent: PullRequestEvent { events[0] }

    /// 是否为标签增删事件组。
    var isLabelGroup: Bool { !addedLabels.isEmpty || !removedLabels.isEmpty }

    /// 从无头引擎聚合事件组构造。
    init(headless: HeadlessPullRequestTimelineEventGroup) {
        id = headless.id
        actor = headless.actor
        createdAt = headless.createdAt
        events = headless.events
        addedLabels = headless.addedLabels
        removedLabels = headless.removedLabels
    }

    /// 委托 Rust ``HeadlessPullRequestConversationEngine.groupTimelineEvents`` 将 5 秒窗口内同操作者标签增删事件聚合。
    static func group(_ events: [PullRequestEvent]) -> [Self] {
        HeadlessPullRequestConversationEngine.groupTimelineEvents(events)
            .map(Self.init(headless:))
    }
}

// MARK: - PullRequestCommitGroup

/// 讨论里同一个本机日历日加入的提交。
struct PullRequestCommitGroup {
    /// 提交者时间所在那天的零点，也是组的身份。
    let day: Date

    /// 组的时间：最早的提交者时间往前 2 秒，组排在当天的提交与同一时刻的评论之前。
    let date: Date

    /// 组里的提交，按提交者时间从早到晚。
    let commits: [HistoryCommit]

    /// 从无头引擎按日提交组构造。
    init(headless: HeadlessPullRequestCommitGroup) {
        day = headless.day
        date = headless.date
        commits = headless.commits
    }

    /// 委托 Rust ``HeadlessPullRequestConversationEngine.groupCommitsByDay`` 按提交者时间所在日历日分组。
    static func groups(of commits: [HistoryCommit], calendar: Calendar) -> [Self] {
        let dayStarts = commits.map { calendar.startOfDay(for: $0.commitDate) }

        return HeadlessPullRequestConversationEngine.groupCommitsByDay(
            commits,
            dayStarts: dayStarts
        )
        .map(Self.init(headless:))
    }

    /// 组的标题：几个提交在哪天加入，始终使用组所属日历日的绝对短日期，避免 `-2s` 排序偏移在午夜跨日。
    func title(calendar: Calendar = .current) -> String {
        let formattedDay = CommitDateFormat.absolute.string(from: day, calendar: calendar)

        guard commits.count != 1 else {
            return AppLocalization.text("pullRequests.commitGroup.one", formattedDay)
        }

        return AppLocalization.text("pullRequests.commitGroup", commits.count, formattedDay)
    }
}
