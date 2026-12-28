import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestMarkdownDetailsView

/// 原生 `<details><summary>` 折叠块视图：支持外部状态接管与独立本地展开，点击标题同步切换并重算行高。
struct PullRequestMarkdownDetailsView: View {
    /// 独立本地展开模式下的内容身份，用于视图被宿主复用切换不同内容时自动复位。
    private struct ResetIdentity: Equatable {
        /// 摘要行内节点。
        let summary: [MarkdownInline]

        /// 折叠块内部子块节点。
        let blocks: [MarkdownBlock]

        /// 文档声明的初始展开状态。
        let isOpen: Bool
    }

    /// 摘要行内节点；为空时使用默认本地化文案。
    let summary: [MarkdownInline]

    /// 展开后显示的子块列表。
    let blocks: [MarkdownBlock]

    /// 初始展开状态。
    let isOpen: Bool

    /// 主题存储。
    let themes: ThemeStore?

    /// 托管服务客户端。
    let imageClient: HostingClient?

    /// 是否位于引用块内部。
    let isQuoted: Bool

    /// 列表嵌套深度。
    let listDepth: Int

    /// 当前折叠块在文档 AST 中的确定性路径。
    let detailsPath: String

    /// 可选外部折叠块展开状态接管回调；为空时回退本地 `@State`。
    let detailsExpansion: PullRequestMarkdownView.DetailsExpansion?

    /// 本地模式切换展开状态后的高度重算回调。
    let onHeightChange: (() -> Void)?

    /// 独立渲染模式（无外部接管）下的本地展开状态。
    @State
    private var localExpanded: Bool

    /// 摘要触发按钮与可选展开区。
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            summaryButton

            if isExpanded {
                PullRequestMarkdownBlockList(
                    blocks: blocks,
                    themes: themes,
                    imageClient: imageClient,
                    isQuoted: isQuoted,
                    listDepth: listDepth,
                    spacing: 8,
                    pathPrefix: "\(detailsPath).d",
                    detailsExpansion: detailsExpansion,
                    onHeightChange: onHeightChange
                )
                .padding(.leading, 16)
            }
        }
        .onChange(of: resetIdentity) { _, newValue in
            // 仅在独立本地展开模式下响应内容或初始态切换并复位本地状态
            if let newValue {
                localExpanded = newValue.isOpen
            }
        }
    }

    /// 当前生效的展开状态：优先读取外部协调器真相源，否则回退本地状态。
    private var isExpanded: Bool {
        detailsExpansion?.isExpanded(detailsPath, isOpen) ?? localExpanded
    }

    /// 供独立本地模式监听内容切换复位的身份快照；外部接管时返回 `nil`，跳过深度 AST 比较与无效状态写回。
    private var resetIdentity: ResetIdentity? {
        guard detailsExpansion == nil else {
            return nil
        }

        return ResetIdentity(summary: summary, blocks: blocks, isOpen: isOpen)
    }

    /// 点击后切换展开或收起状态的折叠标题按钮。
    private var summaryButton: some View {
        Button {
            toggleExpanded()
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .rotationEffect(.degrees(isExpanded ? 90 : 0))

                if summary.isEmpty {
                    Text(AppLocalization.text("pullRequests.markdown.details"))
                        .font(.system(size: 13, weight: .medium))
                } else {
                    Text(summaryAttributedString)
                        .multilineTextAlignment(.leading)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    /// 摘要行内富文本，既保留粗体、代码等格式又保证整行按钮可点击。
    private var summaryAttributedString: AttributedString {
        let rich = PullRequestMarkdownInline.attributedString(
            from: summary,
            baseFont: .systemFont(ofSize: 13, weight: .medium),
            baseColor: isQuoted ? .secondaryLabelColor : .labelColor
        )

        return (try? AttributedString(rich, including: \.appKit)) ?? AttributedString(rich.string)
    }

    /// 用文档初始 `open` 属性初始化折叠块视图。
    init(
        summary: [MarkdownInline],
        blocks: [MarkdownBlock],
        isOpen: Bool,
        themes: ThemeStore?,
        imageClient: HostingClient?,
        isQuoted: Bool,
        listDepth: Int,
        detailsPath: String = "b.0",
        detailsExpansion: PullRequestMarkdownView.DetailsExpansion? = nil,
        onHeightChange: (() -> Void)?
    ) {
        self.summary = summary
        self.blocks = blocks
        self.isOpen = isOpen
        self.themes = themes
        self.imageClient = imageClient
        self.isQuoted = isQuoted
        self.listDepth = listDepth
        self.detailsPath = detailsPath
        self.detailsExpansion = detailsExpansion
        self.onHeightChange = onHeightChange
        _localExpanded = State(initialValue: isOpen)
    }

    /// 按是否存在外部接管分流展开切换：外部接管时交由协调器统一刷新，否则更新本地状态并回调重算高度。
    private func toggleExpanded() {
        // 外部接管时由协调器统一写入状态、刷新行视图并重算行高，避免重复触发 onHeightChange
        if let detailsExpansion {
            detailsExpansion.toggle(detailsPath, isOpen)
            return
        }

        // 无外部接管时切换本地状态并通知外层重算高度
        localExpanded.toggle()
        onHeightChange?()
    }
}

// MARK: - PullRequestMarkdownFootnotesView

/// 文档末尾脚注区视图：分隔线引出编号列表，每条脚注递归渲染内部子块。
struct PullRequestMarkdownFootnotesView: View {
    /// 按首次引用编号升序排列的脚注列表。
    let footnotes: [MarkdownFootnote]

    /// 主题存储。
    var themes: ThemeStore? = nil

    /// 托管服务客户端。
    var imageClient: HostingClient? = nil

    /// 可选外部折叠块展开状态接管回调。
    var detailsExpansion: PullRequestMarkdownView.DetailsExpansion? = nil

    /// 高度变化回调。
    var onHeightChange: (() -> Void)? = nil

    /// 脚注标题与编号条目列表。
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Divider()
                .padding(.top, 4)

            Text(AppLocalization.text("pullRequests.markdown.footnotes"))
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.secondary)

            ForEach(footnotes, id: \.number) { footnote in
                HStack(alignment: .top, spacing: 6) {
                    Text("\(footnote.number).")
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .monospacedDigit()
                        .fixedSize()

                    PullRequestMarkdownBlockList(
                        blocks: footnote.blocks,
                        themes: themes,
                        imageClient: imageClient,
                        spacing: 6,
                        pathPrefix: "f.\(footnote.number)",
                        detailsExpansion: detailsExpansion,
                        onHeightChange: onHeightChange
                    )
                }
            }
        }
    }
}
