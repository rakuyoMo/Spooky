import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestConversationEventRow

/// 讨论时间线上的事件变更记录行：语义图标、操作者头像、事件文案与可选标签胶囊或评审正文。
struct PullRequestConversationEventRow: View {
    /// 标签增删事件单行混排时的分段元素。
    enum LabelEventSegment: Equatable {
        /// 普通本地化文本片段。
        case text(String)

        /// 内联展示的标签胶囊。
        case label(PullRequestLabel)
    }

    /// 所在窗口的会话。
    let session: RepositorySession

    /// 所属的请求，用于解析 Markdown 链接与图片上下文。
    let request: PullRequest

    /// 这一行对应的单个事件或聚合标签事件组。
    let group: PullRequestTimelineEventGroup

    /// 可选外部折叠块展开状态接管回调。
    var detailsExpansion: PullRequestMarkdownView.DetailsExpansion? = nil

    /// 内嵌 Markdown 正文高度变化时的回调。
    var onHeightChange: (() -> Void)? = nil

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
                    detailsExpansion: detailsExpansion,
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

// MARK: - Label Segments

extension PullRequestConversationEventRow {
    /// 按当前语言句式将操作者与增删标签交错展开为单行流式分段，避免二次 `String(format:)` 注入风险。
    static func labelEventSegments(
        actor: String,
        added: [PullRequestLabel],
        removed: [PullRequestLabel],
        formatProvider: (String) -> String = AppLocalization.format
    ) -> [LabelEventSegment] {
        guard !added.isEmpty || !removed.isEmpty else {
            return []
        }

        // 先按单复数模板分别展开 “添加” 与 “移除” 两个标签子句
        let addedClause: [LabelEventSegment]? =
            if added.isEmpty {
                nil
            } else {
                expandTemplate(
                    formatProvider(
                        added.count == 1
                            ? "pullRequests.event.label.added.one"
                            : "pullRequests.event.label.added"
                    ),
                    slots: [added.map(LabelEventSegment.label)]
                )
            }

        let removedClause: [LabelEventSegment]? =
            if removed.isEmpty {
                nil
            } else {
                expandTemplate(
                    formatProvider(
                        removed.count == 1
                            ? "pullRequests.event.label.removed.one"
                            : "pullRequests.event.label.removed"
                    ),
                    slots: [removed.map(LabelEventSegment.label)]
                )
            }

        // 再把操作者名称与非空子句拼入对应句式模板，支持不同语言语序
        let raw: [LabelEventSegment] =
            switch (addedClause, removedClause) {
            case (let addedSegments?, let removedSegments?):
                expandTemplate(
                    formatProvider("pullRequests.event.label.both"),
                    slots: [[.text(actor)], addedSegments, removedSegments]
                )

            case (let addedSegments?, nil):
                expandTemplate(
                    formatProvider("pullRequests.event.label.single"),
                    slots: [[.text(actor)], addedSegments]
                )

            case (nil, let removedSegments?):
                expandTemplate(
                    formatProvider("pullRequests.event.label.single"),
                    slots: [[.text(actor)], removedSegments]
                )

            case (nil, nil):
                []
            }

        // 最后合并相邻文本段并裁去首尾空白，避免流式布局产生多余间距
        return normalizeSegments(raw)
    }

    /// 单遍线性扫描 `%@`、`%<n>$@` 与 `%%` 占位符，将对应槽位分段直接拼接而不重新解析槽位内容。
    private static func expandTemplate(
        _ template: String,
        slots: [[LabelEventSegment]]
    ) -> [LabelEventSegment] {
        var result: [LabelEventSegment] = []
        var buffer = ""
        var index = template.startIndex
        var nextPositional = 0

        func flushBuffer() {
            guard !buffer.isEmpty else { return }

            result.append(.text(buffer))
            buffer.removeAll(keepingCapacity: true)
        }

        // 单遍扫描模板字符，仅对模板自身占位符做槽位替换
        while index < template.endIndex {
            let char = template[index]

            guard char == "%" else {
                buffer.append(char)
                index = template.index(after: index)
                continue
            }

            let nextIndex = template.index(after: index)

            guard nextIndex < template.endIndex else {
                buffer.append(char)
                index = nextIndex
                continue
            }

            // 还原转义百分号 `%%`
            if template[nextIndex] == "%" {
                buffer.append("%")
                index = template.index(after: nextIndex)
                continue
            }

            // 展开顺序占位符 `%@`
            if template[nextIndex] == "@" {
                flushBuffer()

                if nextPositional < slots.count {
                    result.append(contentsOf: slots[nextPositional])
                }

                nextPositional += 1
                index = template.index(after: nextIndex)
                continue
            }

            // 展开带 1 基序号的索引占位符 `%<n>$@`
            if let (slotNumber, afterToken) = parseIndexedPlaceholder(in: template, from: nextIndex) {
                flushBuffer()

                if slotNumber >= 1, slotNumber <= slots.count {
                    result.append(contentsOf: slots[slotNumber - 1])
                }

                index = afterToken
                continue
            }

            buffer.append(char)
            index = nextIndex
        }

        // 刷出末尾残留的普通文本
        flushBuffer()
        return result
    }

    /// 解析位于 `%` 之后的 `<正整数>$@` 索引占位符；匹配失败时返回 nil。
    private static func parseIndexedPlaceholder(
        in template: String,
        from start: String.Index
    ) -> (Int, String.Index)? {
        var cursor = start

        while cursor < template.endIndex, template[cursor].isASCII, template[cursor].isNumber {
            cursor = template.index(after: cursor)
        }

        guard
            cursor > start,
            cursor < template.endIndex,
            template[cursor] == "$",
            let slotNumber = Int(template[start ..< cursor]),
            slotNumber > 0
        else {
            return nil
        }

        let typeIndex = template.index(after: cursor)

        guard typeIndex < template.endIndex, template[typeIndex] == "@" else {
            return nil
        }

        return (slotNumber, template.index(after: typeIndex))
    }

    /// 合并相邻文本段并裁去首尾空格，过滤空文本段。
    private static func normalizeSegments(_ raw: [LabelEventSegment]) -> [LabelEventSegment] {
        var merged: [LabelEventSegment] = []

        for segment in raw {
            switch segment {
            case .text(let value):
                if case .text(let previous) = merged.last {
                    merged[merged.count - 1] = .text(previous + value)
                } else {
                    merged.append(.text(value))
                }

            case .label:
                merged.append(segment)
            }
        }

        return merged.compactMap { segment in
            switch segment {
            case .text(let value):
                let trimmed = value.trimmingCharacters(in: .whitespaces)
                return trimmed.isEmpty ? nil : .text(trimmed)

            case .label:
                return segment
            }
        }
    }
}

// MARK: - Layout

extension PullRequestConversationEventRow {
    /// 事件行主体：语义图标、操作者头像、语义说明或标签流与右侧绝对时间。
    private var mainLine: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: icon.symbol)
                .font(.system(size: 13))
                .foregroundStyle(icon.color)
                .frame(width: 20, height: 20)
                .accessibilityHidden(true)

            contentArea
                .frame(maxWidth: .infinity, alignment: .leading)

            Text(timestampText)
                .font(.system(size: 11))
                .foregroundStyle(.tertiary)
                .monospacedDigit()
                .fixedSize()
                .padding(.top, 2)
        }
    }

    /// 头像与事件内容区：标签增删走单行流式混排，其余走常规文本或系统说明 Markdown。
    private var contentArea: some View {
        HStack(alignment: .top, spacing: 6) {
            if let actor = group.actor {
                HostingUserAvatar(user: actor, size: 17)
                    .padding(.top, 1)
            }

            if group.isLabelGroup {
                labelFlowView
            } else {
                descriptionView
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    /// 标签增删事件单行混排流：文字与不透明标签胶囊按语言词序垂直居中排布。
    private var labelFlowView: some View {
        let segments = Self.labelEventSegments(
            actor: actorName,
            added: group.addedLabels,
            removed: group.removedLabels
        )

        return PullRequestLabelFlow(verticalAlignment: .center) {
            ForEach(segments.indices, id: \.self) { index in
                switch segments[index] {
                case .text(let text):
                    Text(text)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)

                case .label(let label):
                    PullRequestLabelChip(label: label)
                }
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
                detailsExpansion: detailsExpansion,
                onHeightChange: onHeightChange
            )
            .textSelection(.enabled)
        } else {
            Text(eventSummary)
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
    /// 右侧展示的带时分秒绝对时间文案。
    var timestampText: String {
        CommitDateFormat.absoluteTimestamp(from: group.createdAt)
    }

    /// 触发操作者的显示名，缺失或仅含空白时退回本地化 “某人”。
    var actorName: String {
        let trimmed = group.actor?.username.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? AppLocalization.text("pullRequests.event.someone") : trimmed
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
        switch group.primaryEvent.kind {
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
