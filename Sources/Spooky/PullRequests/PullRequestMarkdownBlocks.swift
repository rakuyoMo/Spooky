import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestMarkdownBlockList

/// 递归块级列表容器：按统一的垂直间距纵向排布一组 `MarkdownBlock` 节点。
struct PullRequestMarkdownBlockList: View {
    /// 待渲染的块级节点数组。
    let blocks: [MarkdownBlock]

    /// 文本主题存储。
    var themes: ThemeStore? = nil

    /// 托管服务客户端。
    var imageClient: HostingClient? = nil

    /// 是否位于引用块内部。
    var isQuoted = false

    /// 当前无序列表嵌套深度。
    var listDepth = 0

    /// 相邻块级节点之间的垂直间距。
    var spacing: CGFloat = 10

    /// 折叠切换或图片加载后的高度重算回调。
    var onHeightChange: (() -> Void)? = nil

    /// 纵向排布所有块级节点。
    var body: some View {
        VStack(alignment: .leading, spacing: spacing) {
            ForEach(blocks.indices, id: \.self) { index in
                PullRequestMarkdownBlockView(
                    block: blocks[index],
                    themes: themes,
                    imageClient: imageClient,
                    isQuoted: isQuoted,
                    listDepth: listDepth,
                    onHeightChange: onHeightChange
                )
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

// MARK: - PullRequestMarkdownBlockView

/// 单个 `MarkdownBlock` 节点的原生分发视图，覆盖全部 13 种块级 AST 类型。
struct PullRequestMarkdownBlockView: View {
    /// 目标块级 AST 节点。
    let block: MarkdownBlock

    /// 文本主题存储。
    var themes: ThemeStore? = nil

    /// 托管服务客户端。
    var imageClient: HostingClient? = nil

    /// 是否位于引用块内部。
    var isQuoted = false

    /// 当前列表嵌套深度。
    var listDepth = 0

    /// 高度变化回调。
    var onHeightChange: (() -> Void)? = nil

    /// 根据 AST 类型渲染对应原生组件。
    var body: some View {
        switch block {
        case .heading(let level, _, let content):
            headingView(level: level, content: content)

        case .paragraph(let align, let content):
            PullRequestMarkdownRichText(
                inlines: content,
                baseFont: PullRequestMarkdown.Style.body,
                baseColor: isQuoted ? .secondaryLabelColor : .labelColor,
                alignment: Self.nsAlignment(align),
                imageClient: imageClient,
                onHeightChange: onHeightChange
            )

        case .codeBlock(let language, let code):
            PullRequestMarkdownCodeBlockView(language: language, code: code, themes: themes)

        case .blockQuote(let children):
            blockQuoteView(children)

        case .alert(let kind, let children):
            PullRequestMarkdownAlertView(
                kind: kind,
                blocks: children,
                themes: themes,
                imageClient: imageClient,
                listDepth: listDepth,
                onHeightChange: onHeightChange
            )

        case .list(let ordered, let start, let items):
            PullRequestMarkdownListView(
                ordered: ordered,
                start: start,
                items: items,
                themes: themes,
                imageClient: imageClient,
                isQuoted: isQuoted,
                listDepth: listDepth,
                onHeightChange: onHeightChange
            )

        case .table(let alignments, let headers, let rows):
            PullRequestMarkdownTableView(
                alignments: alignments,
                headers: headers,
                rows: rows,
                isQuoted: isQuoted,
                imageClient: imageClient,
                onHeightChange: onHeightChange
            )

        case .thematicBreak:
            Divider()
                .padding(.vertical, 4)

        case .details(let summary, let children, let isOpen):
            PullRequestMarkdownDetailsView(
                summary: summary,
                blocks: children,
                isOpen: isOpen,
                themes: themes,
                imageClient: imageClient,
                isQuoted: isQuoted,
                listDepth: listDepth,
                onHeightChange: onHeightChange
            )

        case .mathBlock(let latex, let rendered):
            PullRequestMarkdownMathBlockView(latex: latex, rendered: rendered)

        case .image(let url, let alt, let title, let width, let height, let linkURL, let align):
            PullRequestMarkdownImageView(
                url: url,
                alt: alt,
                title: title,
                width: width,
                height: height,
                linkURL: linkURL,
                align: align,
                imageClient: imageClient,
                onHeightChange: onHeightChange
            )

        case .definitionList(let items):
            definitionListView(items)

        case .toc(let entries):
            tocView(entries)
        }
    }
}

// MARK: - PullRequestMarkdownBlockView + Subviews

extension PullRequestMarkdownBlockView {
    /// 映射段落对齐方式到 AppKit 枚举。
    private static func nsAlignment(_ align: MarkdownAlignment?) -> NSTextAlignment {
        switch align {
        case .left: .left
        case .center: .center
        case .right: .right
        case .unspecified, nil: .natural
        }
    }

    /// 渲染 H1–H6 标题；H1 与 H2 底部带 1 pt 淡分隔线，H6 使用次级文字色。
    private func headingView(level: Int, content: [MarkdownInline]) -> some View {
        let color: NSColor = level >= 6 || isQuoted ? .secondaryLabelColor : .labelColor

        return VStack(alignment: .leading, spacing: 4) {
            PullRequestMarkdownRichText(
                inlines: content,
                baseFont: PullRequestMarkdown.Style.header(level: level),
                baseColor: color,
                imageClient: imageClient,
                onHeightChange: onHeightChange
            )

            if level <= 2 {
                Rectangle()
                    .fill(AppPalette.color("general_border_color").opacity(0.6))
                    .frame(height: 1)
            }
        }
    }

    /// 渲染引用块：左侧 3.5 pt 竖条、次级文字色与内部递归子块。
    private func blockQuoteView(_ children: [MarkdownBlock]) -> some View {
        PullRequestMarkdownBlockList(
            blocks: children,
            themes: themes,
            imageClient: imageClient,
            isQuoted: true,
            listDepth: listDepth,
            spacing: 8,
            onHeightChange: onHeightChange
        )
        .padding(.leading, 12)
        .padding(.vertical, 2)
        .overlay(alignment: .leading) {
            Rectangle()
                .fill(AppPalette.color("general_border_color"))
                .frame(width: 3.5)
        }
    }

    /// 渲染 `<dl><dt><dd>` 定义列表：粗体术语配缩进定义块。
    private func definitionListView(_ items: [MarkdownDefinitionItem]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(items.indices, id: \.self) { index in
                let item = items[index]

                VStack(alignment: .leading, spacing: 4) {
                    PullRequestMarkdownRichText(
                        inlines: item.term,
                        baseFont: .systemFont(ofSize: 13, weight: .semibold),
                        baseColor: isQuoted ? .secondaryLabelColor : .labelColor,
                        imageClient: imageClient,
                        onHeightChange: onHeightChange
                    )

                    ForEach(item.definitions.indices, id: \.self) { defIndex in
                        PullRequestMarkdownBlockList(
                            blocks: item.definitions[defIndex],
                            themes: themes,
                            imageClient: imageClient,
                            isQuoted: isQuoted,
                            listDepth: listDepth,
                            spacing: 6,
                            onHeightChange: onHeightChange
                        )
                        .padding(.leading, 16)
                    }
                }
            }
        }
    }

    /// 渲染 GitLab `[[_TOC_]]` / `[TOC]` 自动目录卡片。
    @ViewBuilder
    private func tocView(_ entries: [MarkdownTocEntry]) -> some View {
        if !entries.isEmpty {
            VStack(alignment: .leading, spacing: 6) {
                Text(AppLocalization.text("pullRequests.markdown.toc"))
                    .font(.system(size: 13, weight: .semibold))

                VStack(alignment: .leading, spacing: 4) {
                    ForEach(entries) { entry in
                        HStack(alignment: .top, spacing: 6) {
                            Text("•")
                                .foregroundStyle(.secondary)
                                .fixedSize()

                            Text(entry.text)
                                .foregroundStyle(.secondary)
                        }
                        .font(.system(size: 12.5))
                        .padding(.leading, CGFloat(max(0, entry.level - 1)) * 14)
                    }
                }
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(AppPalette.color("general_alternate_row_background_color"))
            .clipShape(RoundedRectangle(cornerRadius: 6))
            .overlay {
                RoundedRectangle(cornerRadius: 6)
                    .strokeBorder(AppPalette.color("general_border_color"), lineWidth: 1)
            }
        }
    }
}

// MARK: - PullRequestMarkdownAlertView

/// GFM Alert 提示框视图：五种语义配色与图标、3.5 pt 左侧彩色竖条及递归子块。
private struct PullRequestMarkdownAlertView: View {
    /// 提示框语义类型。
    let kind: MarkdownAlertKind

    /// 内部块级内容。
    let blocks: [MarkdownBlock]

    /// 主题存储。
    let themes: ThemeStore?

    /// 托管服务客户端。
    let imageClient: HostingClient?

    /// 列表嵌套深度。
    let listDepth: Int

    /// 高度变化回调。
    let onHeightChange: (() -> Void)?

    /// 带左竖条和淡底色的提示框主体。
    var body: some View {
        let appearance = Self.appearance(for: kind)

        VStack(alignment: .leading, spacing: 6) {
            Label(appearance.title, systemImage: appearance.symbol)
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(appearance.color)

            PullRequestMarkdownBlockList(
                blocks: blocks,
                themes: themes,
                imageClient: imageClient,
                isQuoted: false,
                listDepth: listDepth,
                spacing: 6,
                onHeightChange: onHeightChange
            )
        }
        .padding(.vertical, 8)
        .padding(.trailing, 10)
        .padding(.leading, 14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(appearance.color.opacity(0.08))
        .overlay(alignment: .leading) {
            Rectangle()
                .fill(appearance.color)
                .frame(width: 3.5)
        }
        .clipShape(RoundedRectangle(cornerRadius: 6))
    }

    /// 每种 Alert 对应的配色、SF Symbol 图标与本地化标题。
    private static func appearance(
        for kind: MarkdownAlertKind
    ) -> (color: Color, symbol: String, title: String) {
        switch kind {
        case .note:
            (.blue, "info.circle", AppLocalization.text("pullRequests.markdown.alert.note"))

        case .tip:
            (.green, "lightbulb", AppLocalization.text("pullRequests.markdown.alert.tip"))

        case .important:
            (.purple, "exclamationmark.bubble", AppLocalization.text("pullRequests.markdown.alert.important"))

        case .warning:
            (.orange, "exclamationmark.triangle", AppLocalization.text("pullRequests.markdown.alert.warning"))

        case .caution:
            (.red, "exclamationmark.octagon", AppLocalization.text("pullRequests.markdown.alert.caution"))
        }
    }
}

// MARK: - PullRequestMarkdownListView

/// 有序列表、无序列表与 GFM 任务列表视图：支持嵌套深度圆点符号、起始编号及任务复选框。
private struct PullRequestMarkdownListView: View {
    /// 是否为有序列表。
    let ordered: Bool

    /// 有序列表起始编号。
    let start: Int

    /// 列表项数组。
    let items: [MarkdownListItem]

    /// 主题存储。
    let themes: ThemeStore?

    /// 托管服务客户端。
    let imageClient: HostingClient?

    /// 是否位于引用块内部。
    let isQuoted: Bool

    /// 当前列表嵌套深度。
    let listDepth: Int

    /// 高度变化回调。
    let onHeightChange: (() -> Void)?

    /// 逐条渲染列表标记与子块内容。
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(items.indices, id: \.self) { index in
                let item = items[index]

                HStack(alignment: .top, spacing: 6) {
                    markerView(for: item, index: index)
                        .fixedSize()

                    PullRequestMarkdownBlockList(
                        blocks: item.blocks,
                        themes: themes,
                        imageClient: imageClient,
                        isQuoted: isQuoted,
                        listDepth: listDepth + 1,
                        spacing: 6,
                        onHeightChange: onHeightChange
                    )
                }
            }
        }
    }

    /// 根据嵌套深度返回无序列表项目符号：`•` / `◦` / `▪`。
    private static func bullet(at depth: Int) -> String {
        switch depth {
        case 0: "•"
        case 1: "◦"
        default: "▪"
        }
    }

    /// 渲染任务复选框、有序编号或按深度变化的无序项目符号。
    @ViewBuilder
    private func markerView(for item: MarkdownListItem, index: Int) -> some View {
        if let checked = item.checked {
            Image(systemName: checked ? "checkmark.square.fill" : "square")
                .font(.system(size: 13))
                .foregroundStyle(checked ? Color.accentColor : Color.secondary)
                .padding(.top, 1)
        } else if ordered {
            Text("\(start + index).")
                .font(.system(size: 13))
                .foregroundStyle(isQuoted ? .secondary : .primary)
                .monospacedDigit()
        } else {
            Text(Self.bullet(at: listDepth))
                .font(.system(size: 13))
                .foregroundStyle(isQuoted ? .secondary : .primary)
        }
    }
}

// MARK: - PullRequestMarkdownDetailsView

/// 原生 `<details><summary>` 折叠块视图：点击标题切换展开与收起，并立即通知外层重算行高。
private struct PullRequestMarkdownDetailsView: View {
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

    /// 展开状态切换后的高度重算回调。
    let onHeightChange: (() -> Void)?

    /// 当前交互展开状态。
    @State
    private var expanded: Bool

    /// 摘要触发按钮与可选展开区。
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            summaryButton

            if expanded {
                PullRequestMarkdownBlockList(
                    blocks: blocks,
                    themes: themes,
                    imageClient: imageClient,
                    isQuoted: isQuoted,
                    listDepth: listDepth,
                    spacing: 8,
                    onHeightChange: onHeightChange
                )
                .padding(.leading, 16)
            }
        }
        .onChange(of: isOpen) { _, newValue in
            expanded = newValue
        }
    }

    /// 点击后切换展开或收起状态的折叠标题按钮。
    private var summaryButton: some View {
        Button {
            expanded.toggle()
            onHeightChange?()
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .rotationEffect(.degrees(expanded ? 90 : 0))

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

    /// 用文档初始 `open` 属性初始化折叠状态。
    init(
        summary: [MarkdownInline],
        blocks: [MarkdownBlock],
        isOpen: Bool,
        themes: ThemeStore?,
        imageClient: HostingClient?,
        isQuoted: Bool,
        listDepth: Int,
        onHeightChange: (() -> Void)?
    ) {
        self.summary = summary
        self.blocks = blocks
        self.isOpen = isOpen
        self.themes = themes
        self.imageClient = imageClient
        self.isQuoted = isQuoted
        self.listDepth = listDepth
        self.onHeightChange = onHeightChange
        _expanded = State(initialValue: isOpen)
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
                        onHeightChange: onHeightChange
                    )
                }
            }
        }
    }
}
