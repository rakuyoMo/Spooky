import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestConversationEventRow

/// 讨论时间线上的事件变更记录行：语义图标、操作者头像、事件文案与可选标签胶囊或评审正文。
struct PullRequestConversationEventRow: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 所属的请求，用于解析 Markdown 链接与图片上下文。
    let request: PullRequest

    /// 这一行对应的单个事件或聚合标签事件组。
    let group: PullRequestTimelineEventGroup

    /// 内嵌 Markdown 正文高度变化时的回调。
    var onHeightChange: (() -> Void)? = nil

    /// 日期显示格式跟随 Settings → General 设置。
    @AppStorage(CommitDateFormat.key)
    private var dateFormat = CommitDateFormat.absolute

    /// 左侧 32 pt 留白对齐时间线图标列，下方按需展示评审总评正文。
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            mainLine

            if let body = reviewBody {
                PullRequestMarkdownView(
                    text: body,
                    context: PullRequestMarkdown.context(for: request),
                    themes: session.engine.themes,
                    imageClient: session.pullRequests.client,
                    onHeightChange: onHeightChange
                )
                .font(.system(size: 13))
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.leading, 28)
            }
        }
        .padding(.leading, 32)
        .padding(.trailing, 20)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity, alignment: .topLeading)
    }
}

// MARK: - Layout

extension PullRequestConversationEventRow {
    /// 事件行主体：语义图标、操作者头像、语义说明、内联标签与右侧时间。
    private var mainLine: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: icon.symbol)
                .font(.system(size: 13))
                .foregroundStyle(icon.color)
                .frame(width: 20, height: 20)
                .accessibilityHidden(true)

            contentArea

            Spacer(minLength: 8)

            Text(dateFormat.string(from: group.createdAt))
                .font(.system(size: 11))
                .foregroundStyle(.tertiary)
                .fixedSize()
                .padding(.top, 2)
        }
    }

    /// 头像、事件语义文字以及内联标签胶囊流。
    @ViewBuilder
    private var contentArea: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .top, spacing: 6) {
                if let actor = group.actor {
                    HostingUserAvatar(user: actor, size: 17)
                        .padding(.top, 1)
                }

                descriptionView
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if group.isLabelGroup {
                labelsContent
            }
        }
    }

    /// 常规事件文字或系统说明的 Markdown 渲染视图。
    @ViewBuilder
    private var descriptionView: some View {
        if case .systemNote(let text) = group.primaryEvent.kind {
            PullRequestMarkdownView(
                text: text,
                context: PullRequestMarkdown.context(for: request),
                themes: session.engine.themes,
                imageClient: session.pullRequests.client,
                onHeightChange: onHeightChange
            )
            .textSelection(.enabled)
        } else {
            Text(eventSummary)
        }
    }

    /// 标签增删事件内联展示的彩色标签胶囊。
    @ViewBuilder
    private var labelsContent: some View {
        if !group.addedLabels.isEmpty {
            PullRequestLabelFlow {
                ForEach(group.addedLabels, id: \.name) { label in
                    PullRequestLabelChip(label: label)
                }
            }
        }

        if !group.removedLabels.isEmpty {
            PullRequestLabelFlow {
                ForEach(group.removedLabels, id: \.name) { label in
                    PullRequestLabelChip(label: label)
                        .opacity(0.65)
                }
            }
        }
    }

    /// 代码评审总评或锁定原因的附加正文。
    private var reviewBody: String? {
        switch group.primaryEvent.kind {
        case .reviewSubmitted(_, let body):
            let trimmed = body.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : body

        case .locked(let reason):
            let trimmed = reason?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return trimmed.isEmpty ? nil : trimmed

        default:
            return nil
        }
    }
}

// MARK: - Semantics

extension PullRequestConversationEventRow {
    /// 触发操作者的显示名，缺失时退回本地化“某人”。
    private var actorName: String {
        group.actor?.username ?? AppLocalization.text("pullRequests.event.someone")
    }

    /// 这一行对应的 SF Symbol 与语义颜色。
    private var icon: (symbol: String, color: Color) {
        if group.isLabelGroup {
            return ("tag", .secondary)
        }

        switch group.primaryEvent.kind {
        case .labeled, .unlabeled:
            return ("tag", .secondary)

        case .milestoned, .demilestoned:
            return ("flag", .blue)

        case .assigned, .unassigned:
            return ("person.badge.plus", .secondary)

        case .reviewRequested, .reviewRequestRemoved:
            return ("eye", .secondary)

        case .renamed, .targetBranchChanged:
            return ("pencil", .secondary)

        case .closed:
            return ("xmark.circle", .red)

        case .reopened:
            return ("arrow.uturn.backward.circle", .green)

        case .merged:
            return ("arrow.triangle.merge", .purple)

        case .markedDraft:
            return ("doc.plaintext", .secondary)

        case .markedReady:
            return ("checkmark.circle", .blue)

        case .forcePushed:
            return ("arrow.up.circle", .orange)

        case .sourceBranchDeleted, .sourceBranchRestored:
            return ("arrow.triangle.branch", .secondary)

        case .locked, .unlocked:
            return ("lock", .secondary)

        case .reviewSubmitted(let state, _):
            return reviewIcon(for: state)

        case .systemNote:
            return ("doc.text", .secondary)
        }
    }

    /// 本地化后的事件描述文本。
    private var eventSummary: String {
        if group.isLabelGroup {
            return labelSummary
        }

        switch group.primaryEvent.kind {
        case .labeled:
            return AppLocalization.text("pullRequests.event.labeled", actorName)

        case .unlabeled:
            return AppLocalization.text("pullRequests.event.unlabeled", actorName)

        case .milestoned(let title):
            return AppLocalization.text("pullRequests.event.milestoned", actorName, title)

        case .demilestoned(let title):
            return AppLocalization.text("pullRequests.event.demilestoned", actorName, title)

        case .assigned(let user):
            return AppLocalization.text("pullRequests.event.assigned", actorName, user.username)

        case .unassigned(let user):
            return AppLocalization.text("pullRequests.event.unassigned", actorName, user.username)

        case .reviewRequested(let reviewer):
            return AppLocalization.text("pullRequests.event.reviewRequested", actorName, reviewer)

        case .reviewRequestRemoved(let reviewer):
            return AppLocalization.text("pullRequests.event.reviewRequestRemoved", actorName, reviewer)

        case .renamed(let from, let to):
            return AppLocalization.text("pullRequests.event.renamed", actorName, from, to)

        case .targetBranchChanged(let from, let to):
            if let from, !from.isEmpty {
                return AppLocalization.text("pullRequests.event.targetBranchChangedFrom", actorName, from, to ?? "")
            }

            return AppLocalization.text("pullRequests.event.targetBranchChanged", actorName, to ?? "")

        default:
            return simpleEventSummary
        }
    }

    /// 标签增删事件组的标题文本。
    private var labelSummary: String {
        switch (!group.addedLabels.isEmpty, !group.removedLabels.isEmpty) {
        case (true, true):
            AppLocalization.text("pullRequests.event.labeledAndUnlabeled", actorName)

        case (true, false):
            AppLocalization.text("pullRequests.event.labeled", actorName)

        case (false, true):
            AppLocalization.text("pullRequests.event.unlabeled", actorName)

        case (false, false):
            ""
        }
    }

    /// 只带操作者名称的简洁状态与评审事件文案。
    private var simpleEventSummary: String {
        switch group.primaryEvent.kind {
        case .closed:
            AppLocalization.text("pullRequests.event.closed", actorName)

        case .reopened:
            AppLocalization.text("pullRequests.event.reopened", actorName)

        case .merged:
            AppLocalization.text("pullRequests.event.merged", actorName)

        case .markedDraft:
            AppLocalization.text("pullRequests.event.markedDraft", actorName)

        case .markedReady:
            AppLocalization.text("pullRequests.event.markedReady", actorName)

        case .forcePushed:
            AppLocalization.text("pullRequests.event.forcePushed", actorName)

        case .sourceBranchDeleted:
            AppLocalization.text("pullRequests.event.sourceBranchDeleted", actorName)

        case .sourceBranchRestored:
            AppLocalization.text("pullRequests.event.sourceBranchRestored", actorName)

        case .locked:
            AppLocalization.text("pullRequests.event.locked", actorName)

        case .unlocked:
            AppLocalization.text("pullRequests.event.unlocked", actorName)

        case .reviewSubmitted(let state, _):
            reviewSummary(for: state)

        default:
            ""
        }
    }

    /// 代码评审结果对应的图标与颜色。
    private func reviewIcon(for state: PullRequestReviewState) -> (String, Color) {
        switch state {
        case .approved: ("checkmark.circle.fill", .green)
        case .changesRequested: ("exclamationmark.circle.fill", .orange)
        case .commented: ("eye", .secondary)
        case .dismissed: ("minus.circle", .secondary)
        }
    }

    /// 评审提交状态的本地化描述。
    private func reviewSummary(for state: PullRequestReviewState) -> String {
        switch state {
        case .approved:
            AppLocalization.text("pullRequests.event.reviewApproved", actorName)

        case .changesRequested:
            AppLocalization.text("pullRequests.event.reviewChangesRequested", actorName)

        case .commented:
            AppLocalization.text("pullRequests.event.reviewCommented", actorName)

        case .dismissed:
            AppLocalization.text("pullRequests.event.reviewDismissed", actorName)
        }
    }
}
