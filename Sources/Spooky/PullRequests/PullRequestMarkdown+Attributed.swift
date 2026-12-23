import AppKit
import SpookyDomain

// MARK: - PullRequestMarkdown.AttributedBuilder

extension PullRequestMarkdown {
    /// 基于 `MarkdownDocument` AST 生成兼容既有 TextKit 1 排版结构的 `NSAttributedString`。
    struct AttributedBuilder {
        /// 当前累积输出的富文本。
        let output = NSMutableAttributedString()

        /// 在下一个块之前待补上的空行数。
        var blankLines = 0

        /// 上一个输出块所在的外层框与列表栈，用于空行共享样式对齐。
        var previousStack = ContainerStack()

        /// 写出整份文档的顶层块与文末脚注区。
        mutating func appendDocument(_ document: MarkdownDocument) {
            renderBlocks(document.blocks, in: ContainerStack())

            if !document.footnotes.isEmpty {
                appendFootnotes(document.footnotes)
            }
        }

        /// 收尾并去掉末尾多余的一个换行符。
        mutating func finish() -> NSAttributedString {
            if output.string.hasSuffix("\n") {
                output.deleteCharacters(in: NSRange(location: output.length - 1, length: 1))
            }

            return output
        }
    }
}

// MARK: - PullRequestMarkdown.ContainerStack

extension PullRequestMarkdown {
    /// 记录当前递归渲染路径上的引用/提示框、列表与列表项前缀。
    struct ContainerStack {
        /// 从外到内叠加的 `NSTextBlock`（引用块或 Alert 提示框）。
        var textBlocks: [NSTextBlock] = []

        /// 从外到内叠加的 `NSTextList`。
        var textLists: [NSTextList] = []

        /// 是否处于引用块或提示框内部，决定正文是否采用次级文字色。
        var isQuoted = false

        /// 列表缩进深度，仅按列表层级计。
        var listDepth: Int { textLists.count }

        /// 紧邻当前列表项、尚未写入正文的列表项标记，写入首个块后清空。
        var pendingListMarker: String? = nil

        /// 额外缩进（如定义列表 `<dd>` 的缩进偏移）。
        var extraIndent: CGFloat = 0

        /// 比较前后两个容器栈的最长共同前缀，使空行只带前后共有的框与列表。
        func sharedPrefix(with other: Self) -> Self {
            let sharedBlocksCount = zip(textBlocks, other.textBlocks)
                .prefix { $0 === $1 }
                .count

            let sharedListsCount = zip(textLists, other.textLists)
                .prefix { $0 === $1 }
                .count

            return Self(
                textBlocks: Array(textBlocks.prefix(sharedBlocksCount)),
                textLists: Array(textLists.prefix(sharedListsCount)),
                isQuoted: isQuoted && other.isQuoted,
                pendingListMarker: nil,
                extraIndent: min(extraIndent, other.extraIndent)
            )
        }
    }
}

// MARK: - Block Rendering

extension PullRequestMarkdown.AttributedBuilder {
    /// 依次渲染一组块级节点；可由列表项或引用块消耗一次待写入的列表标记。
    private mutating func renderBlocks(
        _ blocks: [MarkdownBlock],
        in stack: PullRequestMarkdown.ContainerStack
    ) {
        var currentStack = stack

        for block in blocks {
            renderBlock(block, stack: &currentStack)
        }
    }

    /// 渲染单个块级节点，并在顶层列表结束时补齐空行。
    private mutating func renderBlock(
        _ block: MarkdownBlock,
        stack: inout PullRequestMarkdown.ContainerStack
    ) {
        switch block {
        case .heading(let level, _, let content):
            let color: NSColor =
                if level >= 6, !stack.isQuoted {
                    .secondaryLabelColor
                } else {
                    Self.textColor(in: stack)
                }

            appendInlineBlock(
                content,
                font: PullRequestMarkdown.Style.header(level: level),
                color: color,
                alignment: .natural,
                spacing: PullRequestMarkdown.Style.paragraphSpacing,
                stack: &stack
            )

        case .paragraph(let align, let content):
            let spacing = stack.textLists.isEmpty ? PullRequestMarkdown.Style.paragraphSpacing : 0
            appendInlineBlock(
                content,
                font: PullRequestMarkdown.Style.body,
                color: Self.textColor(in: stack),
                alignment: Self.nsAlignment(align),
                spacing: spacing,
                stack: &stack
            )

        case .codeBlock(_, let code):
            appendCodeBlock(code, stack: &stack)

        case .blockQuote(let children):
            var nested = stack
            nested.isQuoted = true
            nested.textBlocks.append(Self.quoteTextBlock())
            renderBlocks(children, in: nested)
            stack.pendingListMarker = nil

        case .alert(let kind, let children):
            appendAlert(kind: kind, blocks: children, stack: &stack)

        case .list(let ordered, let start, let items):
            appendList(ordered: ordered, start: start, items: items, stack: &stack)

        case .table(let alignments, let headers, let rows):
            appendTable(alignments: alignments, headers: headers, rows: rows, stack: stack)

        case .thematicBreak:
            appendThematicBreak(stack: &stack)

        case .details(let summary, let children, let isOpen):
            appendDetails(summary: summary, blocks: children, isOpen: isOpen, stack: &stack)

        case .mathBlock(_, let rendered):
            appendMathBlock(rendered, stack: &stack)

        case .image(let url, let alt, let title, _, _, let linkURL, let align):
            let target = linkURL ?? url
            let label = alt.isEmpty ? url : alt
            let inline: [MarkdownInline] = [.link(url: target, title: title, content: [.text(label)])]
            appendInlineBlock(
                inline,
                font: PullRequestMarkdown.Style.body,
                color: Self.textColor(in: stack),
                alignment: Self.nsAlignment(align),
                spacing: PullRequestMarkdown.Style.paragraphSpacing,
                stack: &stack
            )

        case .definitionList(let items):
            appendDefinitionList(items, stack: &stack)

        case .toc(let entries):
            appendToc(entries, stack: &stack)
        }
    }
}

// MARK: - Basic & Container Blocks

extension PullRequestMarkdown.AttributedBuilder {
    /// 渲染段落、标题或带列表标记的富文本块。
    private mutating func appendInlineBlock(
        _ inlines: [MarkdownInline],
        font: NSFont,
        color: NSColor,
        alignment: NSTextAlignment,
        spacing: CGFloat,
        stack: inout PullRequestMarkdown.ContainerStack
    ) {
        let content = PullRequestMarkdownInline.attributedString(
            from: inlines,
            baseFont: font,
            baseColor: color
        )

        let marker = stack.pendingListMarker
        stack.pendingListMarker = nil

        guard content.length > 0 || marker != nil else {
            return
        }

        appendBlankLines(before: stack)

        if let marker, !marker.isEmpty {
            let markerAttributes: [NSAttributedString.Key: Any] = [
                .font: font,
                .foregroundColor: color,
            ]

            content.insert(NSAttributedString(string: marker, attributes: markerAttributes), at: 0)
        }

        let style = Self.paragraphStyle(for: stack, alignment: alignment, spacing: spacing)
        appendParagraphLines(content, style: style, font: font, color: color, stack: stack)
    }

    /// 渲染围栏或缩进代码块，保留 1 pt 边框与 8 pt 内边距，块后空一行。
    private mutating func appendCodeBlock(
        _ code: String,
        stack: inout PullRequestMarkdown.ContainerStack
    ) {
        let trimmed = code.hasSuffix("\n") ? String(code.dropLast()) : code
        let font = PullRequestMarkdown.Style.code
        let color = AppPalette.nsColor("repository_pullrequests_code_block_text_color")
        let attributes: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color]
        let content = NSMutableAttributedString(string: trimmed, attributes: attributes)

        appendBlankLines(before: stack)
        stack.pendingListMarker = nil

        let style = Self.paragraphStyle(for: stack, alignment: .natural, spacing: 0)
        style.textBlocks.append(Self.codeTextBlock())

        appendParagraphLines(content, style: style, font: font, color: color, stack: stack)
        blankLines += 1
    }

    /// 渲染 GFM Alert 提示框：彩色竖条 + 本地化标题 + 内部递归子块。
    private mutating func appendAlert(
        kind: MarkdownAlertKind,
        blocks: [MarkdownBlock],
        stack: inout PullRequestMarkdown.ContainerStack
    ) {
        var nested = stack
        nested.isQuoted = true
        nested.textBlocks.append(Self.alertTextBlock(for: kind))

        let title = Self.alertTitle(for: kind)
        let titleFont = PullRequestMarkdown.Style.adding(.bold, to: PullRequestMarkdown.Style.body)
        let titleColor = Self.alertColor(for: kind)

        appendInlineBlock(
            [.text(title)],
            font: titleFont,
            color: titleColor,
            alignment: .natural,
            spacing: 4,
            stack: &nested
        )

        renderBlocks(blocks, in: nested)
        stack.pendingListMarker = nil
    }

    /// 渲染有序、无序与任务列表；最外层非引用列表结束时补空一行。
    private mutating func appendList(
        ordered: Bool,
        start: Int,
        items: [MarkdownListItem],
        stack: inout PullRequestMarkdown.ContainerStack
    ) {
        let format: NSTextList.MarkerFormat =
            if ordered {
                .decimal
            } else {
                stack.textLists.isEmpty ? .disc : .circle
            }

        let textList = NSTextList(markerFormat: format, options: 0)
        let isOutermost = stack.textLists.isEmpty && !stack.isQuoted

        for (offset, item) in items.enumerated() {
            var itemStack = stack
            itemStack.textLists.append(textList)
            itemStack.pendingListMarker = Self.listMarker(
                checked: item.checked,
                ordered: ordered,
                number: start + offset,
                depth: stack.listDepth
            )

            renderBlocks(item.blocks, in: itemStack)
        }

        stack.pendingListMarker = nil

        if isOutermost {
            blankLines += 1
        }
    }
}

// MARK: - Structured Blocks

extension PullRequestMarkdown.AttributedBuilder {
    /// 渲染分隔线。
    private mutating func appendThematicBreak(stack: inout PullRequestMarkdown.ContainerStack) {
        appendInlineBlock(
            [.text("――――――――――――")],
            font: PullRequestMarkdown.Style.body,
            color: .separatorColor,
            alignment: .natural,
            spacing: PullRequestMarkdown.Style.paragraphSpacing,
            stack: &stack
        )
    }

    /// 渲染 `<details><summary>` 折叠块。
    private mutating func appendDetails(
        summary: [MarkdownInline],
        blocks: [MarkdownBlock],
        isOpen: Bool,
        stack: inout PullRequestMarkdown.ContainerStack
    ) {
        let arrow = isOpen ? "▾ " : "▸ "
        let summaryInlines: [MarkdownInline] = summary.isEmpty
            ? [.text(arrow + AppLocalization.text("pullRequests.markdown.details"))]
            : [.text(arrow)] + summary

        let bold = PullRequestMarkdown.Style.adding(.bold, to: PullRequestMarkdown.Style.body)

        appendInlineBlock(
            summaryInlines,
            font: bold,
            color: Self.textColor(in: stack),
            alignment: .natural,
            spacing: 6,
            stack: &stack
        )

        var indented = stack
        indented.extraIndent += PullRequestMarkdown.Style.listIndentation
        renderBlocks(blocks, in: indented)
    }

    /// 渲染块级数学公式卡片。
    private mutating func appendMathBlock(
        _ rendered: String,
        stack: inout PullRequestMarkdown.ContainerStack
    ) {
        let font = PullRequestMarkdown.Style.serifItalic(size: 14)
        let color = Self.textColor(in: stack)
        let content = NSMutableAttributedString(
            string: rendered,
            attributes: [.font: font, .foregroundColor: color]
        )

        appendBlankLines(before: stack)
        stack.pendingListMarker = nil

        let style = Self.paragraphStyle(for: stack, alignment: .center, spacing: 0)
        style.textBlocks.append(Self.codeTextBlock())

        appendParagraphLines(content, style: style, font: font, color: color, stack: stack)
        blankLines += 1
    }

    /// 渲染 `<dl><dt><dd>` 定义列表。
    private mutating func appendDefinitionList(
        _ items: [MarkdownDefinitionItem],
        stack: inout PullRequestMarkdown.ContainerStack
    ) {
        let bold = PullRequestMarkdown.Style.adding(.bold, to: PullRequestMarkdown.Style.body)

        for item in items {
            appendInlineBlock(
                item.term,
                font: bold,
                color: Self.textColor(in: stack),
                alignment: .natural,
                spacing: 4,
                stack: &stack
            )

            var indented = stack
            indented.extraIndent += PullRequestMarkdown.Style.listIndentation * 2

            for definition in item.definitions {
                renderBlocks(definition, in: indented)
            }
        }
    }

    /// 渲染目录块。
    private mutating func appendToc(
        _ entries: [MarkdownTocEntry],
        stack: inout PullRequestMarkdown.ContainerStack
    ) {
        guard !entries.isEmpty else {
            return
        }

        let bold = PullRequestMarkdown.Style.adding(.bold, to: PullRequestMarkdown.Style.body)
        appendInlineBlock(
            [.text(AppLocalization.text("pullRequests.markdown.toc"))],
            font: bold,
            color: Self.textColor(in: stack),
            alignment: .natural,
            spacing: 4,
            stack: &stack
        )

        for entry in entries {
            var entryStack = stack
            entryStack.extraIndent += CGFloat(max(0, entry.level - 1)) * 12

            appendInlineBlock(
                [.text("• \(entry.text)")],
                font: PullRequestMarkdown.Style.body,
                color: Self.textColor(in: stack),
                alignment: .natural,
                spacing: 2,
                stack: &entryStack
            )
        }
    }

    /// 渲染文档末尾脚注区。
    private mutating func appendFootnotes(_ footnotes: [MarkdownFootnote]) {
        var stack = PullRequestMarkdown.ContainerStack()
        appendThematicBreak(stack: &stack)

        let bold = PullRequestMarkdown.Style.adding(.bold, to: PullRequestMarkdown.Style.body)
        appendInlineBlock(
            [.text(AppLocalization.text("pullRequests.markdown.footnotes"))],
            font: bold,
            color: .secondaryLabelColor,
            alignment: .natural,
            spacing: 6,
            stack: &stack
        )

        for footnote in footnotes {
            var itemStack = stack
            itemStack.pendingListMarker = "\(footnote.number). "
            itemStack.extraIndent += PullRequestMarkdown.Style.listIndentation
            renderBlocks(footnote.blocks, in: itemStack)
        }
    }
}
