import Foundation
import SpookyMacAdapters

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

    /// 行的身份：选择与折叠按它记在内存里，重新读取后据此恢复。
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

    /// 描述之后的时间线：普通评论、事件组、代码评审线程与提交组按时间从早到晚排列，时间相同的保持原始相对顺序。
    ///
    /// - Parameters:
    ///   - comments: 请求的普通评论。
    ///   - events: 请求的时间线事件记录。
    ///   - reviewThreads: 请求的代码评审线程。
    ///   - commits: 比较范围里的提交，按拓扑序从新到旧。
    ///   - calendar: 分天用的日历，默认是本机的。
    static func timeline(
        comments: [PullRequestComment],
        events: [PullRequestEvent] = [],
        reviewThreads: [PullRequestReviewThread] = [],
        commits: [HistoryCommit],
        calendar: Calendar = .current
    ) -> [Self] {
        let groups = PullRequestCommitGroup.groups(of: commits, calendar: calendar)
        let eventGroups = PullRequestTimelineEventGroup.group(events)

        let entries =
            comments.map { (date: $0.createdAt, item: Self.comment($0)) }
                + eventGroups.map { (date: $0.createdAt, item: Self.event($0)) }
                + reviewThreads.map { (date: $0.createdAt, item: Self.reviewThread($0)) }
                + groups.map { (date: $0.date, item: Self.group($0)) }

        // 时间相同的按原来的先后排，排序结果不随运行变化
        return entries.enumerated()
            .sorted { ($0.element.date, $0.offset) < ($1.element.date, $1.offset) }
            .map(\.element.item)
    }
}

// MARK: - PullRequestTimelineEventGroup

/// 讨论时间线上的一条事件或连续聚合的标签变更事件组。
struct PullRequestTimelineEventGroup: Equatable {
    /// 聚合窗口上限（秒）。
    private static let labelMergeWindow: TimeInterval = 5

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

    /// 将同一操作者在 5 秒窗口内连续产生的标签增删事件聚合为单条事件组，其余事件单条成组。
    ///
    /// - Parameter events: 原始时间线事件列表。
    /// - Returns: 聚合后的事件组列表，按时间升序排列。
    static func group(_ events: [PullRequestEvent]) -> [Self] {
        let sorted = events.enumerated()
            .sorted { ($0.element.createdAt, $0.offset) < ($1.element.createdAt, $1.offset) }
            .map(\.element)

        var groups: [Self] = []

        for event in sorted {
            if let last = groups.last, canMerge(event, into: last) {
                groups[groups.count - 1] = merging(event, into: last)
            } else {
                groups.append(makeGroup(from: event))
            }
        }

        return groups
    }

    /// 判断事件是否可以合并进上一条标签事件组。
    private static func canMerge(_ event: PullRequestEvent, into group: Self) -> Bool {
        guard group.isLabelGroup, isLabelChange(event.kind) else {
            return false
        }

        guard sameActor(event.actor, group.actor) else {
            return false
        }

        return abs(event.createdAt.timeIntervalSince(group.createdAt)) <= labelMergeWindow
    }

    /// 将一条标签事件并入既有事件组。
    private static func merging(_ event: PullRequestEvent, into group: Self) -> Self {
        var added = group.addedLabels
        var removed = group.removedLabels

        switch event.kind {
        case .labeled(let label):
            appendUnique(label, to: &added)

        case .unlabeled(let label):
            appendUnique(label, to: &removed)

        default:
            break
        }

        return Self(
            id: group.id,
            actor: group.actor,
            createdAt: group.createdAt,
            events: group.events + [event],
            addedLabels: added,
            removedLabels: removed
        )
    }

    /// 从单条事件构建事件组。
    private static func makeGroup(from event: PullRequestEvent) -> Self {
        var added: [PullRequestLabel] = []
        var removed: [PullRequestLabel] = []

        switch event.kind {
        case .labeled(let label):
            added = [label]

        case .unlabeled(let label):
            removed = [label]

        default:
            break
        }

        return Self(
            id: event.id,
            actor: event.actor,
            createdAt: event.createdAt,
            events: [event],
            addedLabels: added,
            removedLabels: removed
        )
    }

    /// 是否为标签增删事件。
    private static func isLabelChange(_ kind: PullRequestEventKind) -> Bool {
        switch kind {
        case .labeled, .unlabeled: true
        default: false
        }
    }

    /// 判断两个事件的操作者是否为同一用户。
    private static func sameActor(_ lhs: HostingUser?, _ rhs: HostingUser?) -> Bool {
        switch (lhs, rhs) {
        case (nil, nil):
            true

        case (let left?, let right?):
            left.username.caseInsensitiveCompare(right.username) == .orderedSame

        default:
            false
        }
    }

    /// 按标签名去重追加标签。
    private static func appendUnique(_ label: PullRequestLabel, to list: inout [PullRequestLabel]) {
        guard !list.contains(where: { $0.name == label.name }) else {
            return
        }

        list.append(label)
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

    /// 按提交者时间所在的日历日分组，组按时间从早到晚。
    ///
    /// - Parameters:
    ///   - commits: 比较范围里的提交，按拓扑序从新到旧。
    ///   - calendar: 分天用的日历。
    static func groups(of commits: [HistoryCommit], calendar: Calendar) -> [Self] {
        let days = Dictionary(grouping: commits.enumerated()) { calendar.startOfDay(for: $0.element.commitDate) }

        return days
            .compactMap { day, entries in
                // 提交者时间相同的按拓扑序，父提交在前
                let sorted = entries
                    .sorted { left, right in
                        left.element.commitDate == right.element.commitDate
                            ? left.offset > right.offset
                            : left.element.commitDate < right.element.commitDate
                    }
                    .map(\.element)

                guard let first = sorted.first else {
                    return nil
                }

                return Self(day: day, date: first.commitDate.addingTimeInterval(-2), commits: sorted)
            }
            .sorted { $0.date < $1.date }
    }

    /// 组的标题：几个提交在哪天加入，日期按 Settings → General 的日期格式。
    func title(format: CommitDateFormat) -> String {
        let date = format.string(from: date)

        guard commits.count != 1 else {
            return AppLocalization.text("pullRequests.commitGroup.one", date)
        }

        return AppLocalization.text("pullRequests.commitGroup", commits.count, date)
    }
}
