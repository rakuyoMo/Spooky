import AppKit
import SpookyDomain

// MARK: - Table & Paragraph Helpers

extension PullRequestMarkdown.AttributedBuilder {
    /// 描述表格单元格所在位置与对齐方式。
    private struct TableCellPosition {
        /// 所属 `NSTextTable`。
        let table: NSTextTable

        /// 行索引（含表头）。
        let row: Int

        /// 列索引。
        let column: Int

        /// 单元格对齐方式。
        let alignment: NSTextAlignment
    }

    /// 渲染 GFM / HTML 表格为 `NSTextTable` / `NSTextTableBlock`：表头粗体，按列对齐，空单元格补齐，表后空一行。
    mutating func appendTable(
        alignments: [MarkdownAlignment],
        headers: [[MarkdownInline]],
        rows: [[[MarkdownInline]]],
        stack: PullRequestMarkdown.ContainerStack
    ) {
        let columnCount = max(1, alignments.count, headers.count, rows.map(\.count).max() ?? 0)
        appendBlankLines(before: stack)

        let textTable = NSTextTable()
        textTable.numberOfColumns = columnCount

        var allRows: [[[MarkdownInline]]] = []

        if !headers.isEmpty {
            allRows.append(headers)
        }

        allRows.append(contentsOf: rows)

        let bodyFont = PullRequestMarkdown.Style.body
        let headerFont = PullRequestMarkdown.Style.adding(.bold, to: bodyFont)
        let color = Self.textColor(in: stack)

        for (rowIndex, row) in allRows.enumerated() {
            let isHeader = !headers.isEmpty && rowIndex == 0
            let font = isHeader ? headerFont : bodyFont

            for colIndex in 0 ..< columnCount {
                let cellInlines = colIndex < row.count ? row[colIndex] : []
                let align = colIndex < alignments.count ? alignments[colIndex] : .unspecified

                appendTableCell(
                    inlines: cellInlines,
                    position: TableCellPosition(
                        table: textTable,
                        row: rowIndex,
                        column: colIndex,
                        alignment: Self.nsAlignment(align)
                    ),
                    font: font,
                    color: color,
                    stack: stack
                )
            }
        }

        previousStack = stack
        blankLines += 1
    }

    /// 补上之前记下的空行，空行只带前后两个块共有的框与列表。
    mutating func appendBlankLines(before stack: PullRequestMarkdown.ContainerStack) {
        defer { blankLines = 0 }

        guard blankLines > 0, output.length > 0 else {
            return
        }

        let shared = previousStack.sharedPrefix(with: stack)
        let style = Self.paragraphStyle(for: shared, alignment: .natural, spacing: 0)
        let attributes: [NSAttributedString.Key: Any] = [
            .font: PullRequestMarkdown.Style.body,
            .foregroundColor: NSColor.labelColor,
            .paragraphStyle: style,
        ]

        output.append(NSAttributedString(string: String(repeating: "\n", count: blankLines), attributes: attributes))
    }

    /// 写出一个块的多行内容，软换行断开的前置行不加段后间距。
    mutating func appendParagraphLines(
        _ content: NSMutableAttributedString,
        style: NSParagraphStyle,
        font: NSFont,
        color: NSColor,
        stack: PullRequestMarkdown.ContainerStack
    ) {
        let lineStyle = NSMutableParagraphStyle()
        lineStyle.setParagraphStyle(style)
        lineStyle.paragraphSpacing = 0

        let terminator: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color]
        content.append(NSAttributedString(string: "\n", attributes: terminator))
        content.addAttribute(.paragraphStyle, value: style, range: NSRange(location: 0, length: content.length))

        let newline = UInt16(UInt8(ascii: "\n"))
        var start = 0

        for (offset, unit) in content.string.utf16.enumerated() where unit == newline {
            guard offset < content.length - 1 else {
                break
            }

            content.addAttribute(
                .paragraphStyle,
                value: lineStyle,
                range: NSRange(location: start, length: offset + 1 - start)
            )

            start = offset + 1
        }

        output.append(content)
        previousStack = stack
    }

    /// 写出单个表格单元格段落并配置 1 pt 共享格线与 4 pt 内边距。
    private mutating func appendTableCell(
        inlines: [MarkdownInline],
        position: TableCellPosition,
        font: NSFont,
        color: NSColor,
        stack: PullRequestMarkdown.ContainerStack
    ) {
        let cell = NSTextTableBlock(
            table: position.table,
            startingRow: position.row,
            rowSpan: 1,
            startingColumn: position.column,
            columnSpan: 1
        )

        cell.setWidth(1, type: .absoluteValueType, for: .border, edge: .maxX)
        cell.setWidth(1, type: .absoluteValueType, for: .border, edge: .maxY)
        cell.setWidth(position.column == 0 ? 1 : 0, type: .absoluteValueType, for: .border, edge: .minX)
        cell.setWidth(position.row == 0 ? 1 : 0, type: .absoluteValueType, for: .border, edge: .minY)
        cell.setBorderColor(AppPalette.nsColor("general_border_color"))
        cell.setWidth(4, type: .absoluteValueType, for: .padding)

        let style = Self.paragraphStyle(for: stack, alignment: position.alignment, spacing: 0)
        style.textBlocks.append(cell)

        let content = PullRequestMarkdownInline.attributedString(from: inlines, baseFont: font, baseColor: color)
        let terminator: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color]
        content.append(NSAttributedString(string: "\n", attributes: terminator))
        content.addAttribute(.paragraphStyle, value: style, range: NSRange(location: 0, length: content.length))
        output.append(content)
    }
}

// MARK: - Style Factories

extension PullRequestMarkdown.AttributedBuilder {
    /// 构建包含引用框、列表、对齐与缩进的段落样式。
    static func paragraphStyle(
        for stack: PullRequestMarkdown.ContainerStack,
        alignment: NSTextAlignment,
        spacing: CGFloat
    ) -> NSMutableParagraphStyle {
        let style = NSMutableParagraphStyle()
        style.textBlocks = stack.textBlocks
        style.textLists = stack.textLists
        style.alignment = alignment
        style.paragraphSpacing = spacing

        let indent = PullRequestMarkdown.Style.listIndentation * CGFloat(stack.listDepth) + stack.extraIndent
        style.firstLineHeadIndent = indent
        style.headIndent = indent
        return style
    }

    /// 构造代码块的边框与底色块。
    static func codeTextBlock() -> NSTextBlock {
        let block = NSTextBlock()
        block.setWidth(1, type: .absoluteValueType, for: .border)
        block.setBorderColor(AppPalette.nsColor("general_border_color"))
        block.setWidth(8, type: .absoluteValueType, for: .padding)
        block.setContentWidth(100, type: .percentageValueType)
        block.backgroundColor = AppPalette.nsColor("repository_pullrequests_code_block_background_color")
        return block
    }

    /// 构造引用块的左侧 4 pt 竖条框。
    static func quoteTextBlock() -> NSTextBlock {
        let block = NSTextBlock()
        block.setWidth(4, type: .absoluteValueType, for: .border)
        block.setBorderColor(AppPalette.nsColor("general_border_color"), for: .minX)
        block.setWidth(8, type: .absoluteValueType, for: .padding, edge: .minX)
        block.setWidth(8, type: .absoluteValueType, for: .padding, edge: .maxX)
        block.setContentWidth(100, type: .percentageValueType)
        return block
    }

    /// 构造 Alert 提示框的左侧彩色竖条与微透明语义底色。
    static func alertTextBlock(for kind: MarkdownAlertKind) -> NSTextBlock {
        let color = alertColor(for: kind)
        let block = NSTextBlock()
        block.setWidth(4, type: .absoluteValueType, for: .border)
        block.setBorderColor(color, for: .minX)
        block.setWidth(8, type: .absoluteValueType, for: .padding)
        block.setContentWidth(100, type: .percentageValueType)
        block.backgroundColor = color.withAlphaComponent(0.08)
        return block
    }

    /// 按列表类型与深度生成条目标记（含 GFM 任务复选框）。
    static func listMarker(checked: Bool?, ordered: Bool, number: Int, depth: Int) -> String {
        if let checked {
            return checked ? "☑ " : "☐ "
        }

        if ordered {
            return "\(number). "
        }

        return switch depth {
        case 0: "• "
        case 1: "◦ "
        default: "▪ "
        }
    }

    /// 引用块内部使用次级停用控件文字色，其余使用标准正文色。
    static func textColor(in stack: PullRequestMarkdown.ContainerStack) -> NSColor {
        stack.isQuoted ? .disabledControlTextColor : .labelColor
    }

    /// 映射 AST 对齐方式到 AppKit 段落对齐方式。
    static func nsAlignment(_ align: MarkdownAlignment?) -> NSTextAlignment {
        switch align {
        case .left: .left
        case .center: .center
        case .right: .right
        case .unspecified, nil: .natural
        }
    }

    /// Alert 语义主题色。
    static func alertColor(for kind: MarkdownAlertKind) -> NSColor {
        switch kind {
        case .note: .systemBlue
        case .tip: .systemGreen
        case .important: .systemPurple
        case .warning: .systemOrange
        case .caution: .systemRed
        }
    }

    /// Alert 本地化标题文案。
    static func alertTitle(for kind: MarkdownAlertKind) -> String {
        switch kind {
        case .note: AppLocalization.text("pullRequests.markdown.alert.note")
        case .tip: AppLocalization.text("pullRequests.markdown.alert.tip")
        case .important: AppLocalization.text("pullRequests.markdown.alert.important")
        case .warning: AppLocalization.text("pullRequests.markdown.alert.warning")
        case .caution: AppLocalization.text("pullRequests.markdown.alert.caution")
        }
    }
}
