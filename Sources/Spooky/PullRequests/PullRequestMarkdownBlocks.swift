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

    /// 当前块列表在文档 AST 中的确定性路径前缀。
    var pathPrefix = "b"

    /// 可选外部折叠块展开状态接管回调。
    var detailsExpansion: PullRequestMarkdownView.DetailsExpansion? = nil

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
                    blockPath: "\(pathPrefix).\(index)",
                    detailsExpansion: detailsExpansion,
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

    /// 当前块节点在文档 AST 中的确定性路径。
    var blockPath = "b.0"

    /// 可选外部折叠块展开状态接管回调。
    var detailsExpansion: PullRequestMarkdownView.DetailsExpansion? = nil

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
                pathPrefix: "\(blockPath).a",
                detailsExpansion: detailsExpansion,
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
                blockPath: blockPath,
                detailsExpansion: detailsExpansion,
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
                detailsPath: blockPath,
                detailsExpansion: detailsExpansion,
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
            pathPrefix: "\(blockPath).q",
            detailsExpansion: detailsExpansion,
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
                            pathPrefix: "\(blockPath).dl.\(index).\(defIndex)",
                            detailsExpansion: detailsExpansion,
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

    /// 提示框子块列表的确定性路径前缀。
    let pathPrefix: String

    /// 可选外部折叠块展开状态接管回调。
    let detailsExpansion: PullRequestMarkdownView.DetailsExpansion?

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
                pathPrefix: pathPrefix,
                detailsExpansion: detailsExpansion,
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

    /// 当前列表块在文档 AST 中的确定性路径。
    let blockPath: String

    /// 可选外部折叠块展开状态接管回调。
    let detailsExpansion: PullRequestMarkdownView.DetailsExpansion?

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
                        pathPrefix: "\(blockPath).l.\(index)",
                        detailsExpansion: detailsExpansion,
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
