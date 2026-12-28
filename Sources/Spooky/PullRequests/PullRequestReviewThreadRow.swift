import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestReviewThreadRow

/// 代码评审线程卡片：展示代码位置、可选局部 Diff 预览与线程内的逐条评审评论。
struct PullRequestReviewThreadRow: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 所属的请求，用于解析 Markdown 上下文与调用评论动作。
    let request: PullRequest

    /// 代码评审评论线程。
    let thread: PullRequestReviewThread

    /// 是否在卡片中嵌入局部代码预览；在 Changeset 内联到对应 hunk 下方时设为 false。
    var showsDiffSnippet = true

    /// 卡片外侧留白；讨论页与正文对齐，Changeset 页左右收窄。
    var contentPadding = EdgeInsets(top: 8, leading: 60, bottom: 8, trailing: 20)

    /// 由外部宿主接管展开状态时传入；为 nil 时使用视图内部状态。
    var externalExpanded: Bool? = nil

    /// 由外部宿主接管展开切换时的动作。
    var onToggleExpanded: (() -> Void)? = nil

    /// 可选外部折叠块展开状态接管回调。
    var detailsExpansion: PullRequestMarkdownView.DetailsExpansion? = nil

    /// 内容展开、收起或异步图片加载引起高度变化时的通知。
    var onHeightChange: (() -> Void)? = nil

    /// 独立嵌入 SwiftUI 列表时使用的本地展开状态；已解决线程默认收起。
    @State
    private var localExpanded: Bool

    /// 卡片本体：顶栏始终显示，未解决或已手动展开时渲染代码片段与评论串。
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            cardHeader

            if isBodyVisible {
                if showsDiffSnippet, !thread.location.diffHunk.isEmpty {
                    Divider()

                    PullRequestDiffSnippetView(location: thread.location, themes: session.engine.themes)
                }

                ForEach(thread.comments) { comment in
                    Divider()

                    commentRow(comment)
                }
            }
        }
        .background(AppPalette.color("general_background_color"))
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .overlay(
            RoundedRectangle(cornerRadius: 6)
                .strokeBorder(AppPalette.color("general_border_color"), lineWidth: 1)
        )
        .padding(contentPadding)
        .frame(maxWidth: .infinity, alignment: .topLeading)
    }

    /// 创建代码评审线程卡片。
    init(
        session: RepositorySession,
        request: PullRequest,
        thread: PullRequestReviewThread,
        showsDiffSnippet: Bool = true,
        contentPadding: EdgeInsets = EdgeInsets(top: 8, leading: 60, bottom: 8, trailing: 20),
        externalExpanded: Bool? = nil,
        onToggleExpanded: (() -> Void)? = nil,
        detailsExpansion: PullRequestMarkdownView.DetailsExpansion? = nil,
        onHeightChange: (() -> Void)? = nil
    ) {
        self.session = session
        self.request = request
        self.thread = thread
        self.showsDiffSnippet = showsDiffSnippet
        self.contentPadding = contentPadding
        self.externalExpanded = externalExpanded
        self.onToggleExpanded = onToggleExpanded
        self.detailsExpansion = detailsExpansion
        self.onHeightChange = onHeightChange
        _localExpanded = State(initialValue: !thread.isResolved)
    }
}

// MARK: - Layout

extension PullRequestReviewThreadRow {
    /// 卡片内容区是否可见。
    private var isBodyVisible: Bool {
        !thread.isResolved || (externalExpanded ?? localExpanded)
    }

    /// 卡片顶栏：文件图标、路径、行号范围、状态徽标以及已解决线程的展开控制。
    private var cardHeader: some View {
        HStack(spacing: 6) {
            Image(systemName: "doc.text")
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)

            Text(thread.location.path)
                .font(.system(size: 12, design: .monospaced))
                .foregroundStyle(.primary)
                .lineLimit(1)
                .truncationMode(.middle)
                .textSelection(.enabled)

            badge(text: lineLabel, foreground: .secondary, background: Color.secondary.opacity(0.12))

            if thread.location.isOutdated {
                badge(
                    text: AppLocalization.text("pullRequests.review.outdated"),
                    foreground: .orange,
                    background: Color.orange.opacity(0.14)
                )
            }

            if thread.isResolved {
                badge(
                    text: AppLocalization.text("pullRequests.review.resolved"),
                    foreground: .green,
                    background: Color.green.opacity(0.12)
                )
            }

            Spacer(minLength: 4)

            if thread.isResolved {
                resolvedControls
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 30)
        .background(AppPalette.color("general_alternate_row_background_color"))
    }

    /// 已解决线程右侧的评论数提示与展开 / 收起按钮。
    private var resolvedControls: some View {
        HStack(spacing: 8) {
            if !isBodyVisible {
                Text(commentsCountText)
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)
                    .fixedSize()
            }

            Button(
                AppLocalization
                    .text(isBodyVisible ? "pullRequests.review.hideResolved" : "pullRequests.review.showResolved")
            ) {
                toggleExpanded()
            }
            .buttonStyle(.link)
            .font(.system(size: 11))
            .fixedSize()
        }
    }

    /// 单条代码评审评论行。
    private func commentRow(_ comment: PullRequestComment) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .center, spacing: 8) {
                HostingUserAvatar(user: comment.author, size: 24)

                Text(comment.author.username)
                    .font(.system(size: 12, weight: .semibold))
                    .lineLimit(1)

                Text(commentTimestamp(comment))
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
                    .lineLimit(1)
                    .fixedSize()

                Spacer(minLength: 0)

                let actions = commentActions(comment)

                if !actions.isEmpty {
                    FileActionBar(actions: actions, hovering: true, segmented: false)
                }
            }

            commentBody(comment)
                .font(.system(size: 13))
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.leading, 32)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// 评论 Markdown 正文或已删除占位提示。
    @ViewBuilder
    private func commentBody(_ comment: PullRequestComment) -> some View {
        if comment.body.isEmpty {
            Text(AppLocalization.text("pullRequests.comment.deleted"))
                .foregroundStyle(.secondary)
        } else {
            PullRequestMarkdownView(
                text: comment.body,
                context: PullRequestMarkdown.context(for: request),
                themes: session.engine.themes,
                imageClient: session.pullRequests.client,
                detailsExpansion: detailsExpansion?.scoped("c\(comment.id)"),
                onHeightChange: onHeightChange
            )
        }
    }

    /// 顶栏中的紧凑小徽标。
    private func badge(text: String, foreground: Color, background: Color) -> some View {
        Text(text)
            .font(.system(size: 10, weight: .medium))
            .foregroundStyle(foreground)
            .padding(.horizontal, 6)
            .padding(.vertical, 1)
            .background(Capsule().fill(background))
            .fixedSize()
    }
}

// MARK: - Helpers

extension PullRequestReviewThreadRow {
    /// 行号范围徽标文案。
    private var lineLabel: String {
        guard !thread.location.isFileLevel, let endLine = thread.location.endLine else {
            return AppLocalization.text("pullRequests.review.fileComment")
        }

        if let startLine = thread.location.startLine, startLine != endLine {
            return AppLocalization.text("pullRequests.review.lines", min(startLine, endLine), max(startLine, endLine))
        }

        return AppLocalization.text("pullRequests.review.line", endLine)
    }

    /// 收起状态下的评论数文案。
    private var commentsCountText: String {
        let count = thread.comments.count

        if count == 1 {
            return AppLocalization.text("pullRequests.review.commentsCount.one")
        }

        return AppLocalization.text("pullRequests.review.commentsCount", count)
    }

    /// 单条评论的发布或编辑绝对时间文案（含时分秒）。
    func commentTimestamp(_ comment: PullRequestComment) -> String {
        let date = (comment.updatedAt ?? comment.createdAt) > comment.createdAt
            ? (comment.updatedAt ?? comment.createdAt)
            : comment.createdAt

        return CommitDateFormat.absoluteTimestamp(from: date)
    }

    /// 单条评论的 Edit / Delete / Reply 动作列表。
    private func commentActions(_ comment: PullRequestComment) -> [FileViewAction] {
        var actions: [FileViewAction] = []

        if session.canModify(comment) {
            actions.append(FileViewAction(title: AppLocalization.text("pullRequests.comment.edit")) {
                session.requestPullRequest(.editComment(request, comment))
            })

            actions.append(FileViewAction(title: AppLocalization.text("pullRequests.comment.delete")) {
                session.requestPullRequest(.deleteComment(request, comment))
            })
        }

        if session.canReply(to: comment) {
            actions.append(FileViewAction(title: AppLocalization.text("pullRequests.comment.reply")) {
                session.requestPullRequest(.replyToComment(request, comment))
            })
        }

        return actions
    }

    /// 切换已解决线程的展开与收起状态，并通知容器重新计算行高。
    private func toggleExpanded() {
        if let onToggleExpanded {
            onToggleExpanded()
        } else {
            localExpanded.toggle()
            onHeightChange?()
        }
    }
}
