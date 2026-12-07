import AppKit
import SpookyMacAdapters

// MARK: - DiffTextContent

/// 整块正文的显示串、源串与逐显示行范围；末尾 LF 属于源串。
struct DiffTextContent {
    /// 一个显示行在整块中的范围，以及行内显示字符到原文的映射。
    struct Row {
        /// 逻辑行、提示种类与行号；两栏视图里的空白格没有。
        let line: DiffDisplayLine?

        /// 在行选择模型里的显示行位置；空白格没有。
        let position: Int?

        /// 含末尾 LF 的显示范围。
        let range: NSRange

        /// 含末尾 LF 的原文范围；空白格没有原文。
        let sourceRange: NSRange

        /// 行内字符映射，包含末尾 LF。
        let mapping: TextSourceMap
    }

    /// 两栏视图里两栏共用的已渲染行：上下文行在两栏里是同一个显示行，后排的一栏直接取用先排的一栏的结果。
    final class RenderedRows {
        /// 按显示行位置记下的渲染结果。
        var rows: [Int: RenderedRow] = [:]
    }

    /// 一个显示行的渲染结果。
    struct RenderedRow {
        /// 不含末尾 LF 的显示内容。
        let text: NSAttributedString

        /// 末尾 LF 的显示内容。
        let lineFeed: NSAttributedString

        /// 行内字符映射，包含末尾 LF。
        let mapping: TextSourceMap
    }

    /// 不含 Git 前缀与行号的整块原文。
    let source: [UInt16]

    /// TextKit 使用的显示内容。
    let attributed: NSAttributedString

    /// 按显示顺序排列的行映射。
    let rows: [Row]

    /// 一列行号的宽度，包含右侧边线。
    let columnWidth: CGFloat

    /// 行号的列数：单栏每个版本一列，两栏的一栏只有本侧一列。
    let columns: Int

    /// 通过共用行渲染器构造整块正文，同时保留语法色和行内高亮底色。
    ///
    /// - Parameters:
    ///   - hunk: 原始补丁块。
    ///   - side: 两栏视图里只排这一侧的各排，没有对应行的排是一个空行；单栏为 nil。
    ///   - style: 字体、颜色与显示设置。
    ///   - syntax: 两侧全文的语法片段。
    ///   - highlights: 逻辑行上的行内高亮。
    ///   - rendered: 两栏视图里两栏共用的已渲染行；单栏为 nil。
    init(
        hunk: DiffHunk,
        side: DiffSideBySideRow.Side? = nil,
        style: TextStyle,
        syntax: DiffSyntax?,
        highlights: [Int: [Range<Int>]],
        rendered: RenderedRows? = nil
    ) {
        let display = DiffDisplayLine.rows(in: hunk)
        let attributes = Self.attributes(style: style)

        let content = NSMutableAttributedString()
        let original = NSMutableString()
        var mapped: [Row] = []

        let lines = Dictionary(uniqueKeysWithValues: hunk.lines.map { ($0.id, $0) })

        for cell in Self.cells(display, in: hunk, side: side) {
            let start = content.length
            let sourceStart = original.length

            guard let (row, position) = cell else {
                // 空白格只占一个空行，没有原文，也不参与复制
                content.append(NSAttributedString(string: "\n", attributes: attributes))

                mapped.append(Row(
                    line: nil,
                    position: nil,
                    range: NSRange(location: start, length: 1),
                    sourceRange: NSRange(location: sourceStart, length: 0),
                    mapping: TextSourceMap()
                ))

                continue
            }

            // 两栏里另一栏已经渲染过的显示行直接取用，没有的现在渲染并记下
            let piece = rendered?.rows[position] ?? Self.rendered(
                row,
                line: lines[row.lineID],
                attributes: attributes,
                style: style,
                syntax: syntax,
                highlights: highlights
            )

            rendered?.rows[position] = piece

            content.append(piece.text)
            content.append(piece.lineFeed)
            original.append(row.source + "\n")

            mapped.append(Row(
                line: row,
                position: position,
                range: NSRange(location: start, length: content.length - start),
                sourceRange: NSRange(location: sourceStart, length: original.length - sourceStart),
                mapping: piece.mapping
            ))
        }

        source = Array((original as String).utf16)
        attributed = content
        rows = mapped

        // 两栏按整块的最大行号取同一个列宽，两侧正文的折行宽度因此相同
        columnWidth = DiffDisplayLine.columnWidth(in: display, font: style.theme.font)
        columns = side == nil ? (display.first?.numbers.count ?? 2) : 1
    }

    /// 正文与行号使用相同的最小行高，不限制字体回退所需的高度。
    static func attributes(style: TextStyle) -> [NSAttributedString.Key: Any] {
        let font = style.theme.font
        let paragraph = NSMutableParagraphStyle()
        paragraph.minimumLineHeight = (font.ascender - font.descender + 4).rounded()
        paragraph.lineSpacing = 2
        return [
            .font: font,
            .foregroundColor: style.theme.colors["text"]?.calibratedNSColor ?? NSColor.textColor,
            .paragraphStyle: paragraph,
        ]
    }

    /// 按显示顺序排出各格：单栏是全部显示行，位置就是自己的序号；两栏的一栏取各排在这一侧的格。
    private static func cells(
        _ display: [DiffDisplayLine],
        in hunk: DiffHunk,
        side: DiffSideBySideRow.Side?
    ) -> [(line: DiffDisplayLine, position: Int)?] {
        guard let side else {
            return display.enumerated().map { (line: $1, position: $0) }
        }

        return DiffSideBySideRow.rows(in: hunk).map { row in
            row[side].map { (line: $0.line, position: $0.position) }
        }
    }

    /// 经共用行渲染器渲染一个显示行，连同末尾的 LF 与字符映射。
    ///
    /// - Parameters:
    ///   - row: 显示行。
    ///   - line: 显示行所属的逻辑行。
    ///   - attributes: 整块正文的基础属性。
    ///   - style: 字体、颜色与显示设置。
    ///   - syntax: 两侧全文的语法片段。
    ///   - highlights: 逻辑行上的行内高亮。
    private static func rendered(
        _ row: DiffDisplayLine,
        line: DiffLine?,
        attributes: [NSAttributedString.Key: Any],
        style: TextStyle,
        syntax: DiffSyntax?,
        highlights: [Int: [Range<Int>]]
    ) -> RenderedRow {
        let rendered = TextLineRenderer.rendered(
            row.source,
            spans: row.isNotice ? nil : line.flatMap { syntax?.spans(for: $0) },
            highlights: row.isNotice ? [] : (highlights[row.lineID] ?? []),
            highlightColor: style.inlineHighlightColor(added: row.prefix == 43),
            style: style
        )

        var values = attributes

        if row.isNotice {
            values[.foregroundColor] = style.theme.colors["invisible"]?.calibratedNSColor
        }

        var mapping = rendered.mapping
        mapping.append(source: 1, display: 1)

        return RenderedRow(
            text: rendered.appKit(attributes: values, style: style),
            lineFeed: TextInvisibleLayoutManager.lineFeed(
                after: row.source,
                style: style,
                attributes: values
            ),
            mapping: mapping
        )
    }

    /// 只复制实际选中的原文字符；跨行选择自然包含源串中已有的 LF。
    func copiedText(in range: NSRange) -> String {
        guard range.length > 0 else { return "" }

        var result = ""

        for row in rows where row.line != nil {
            let intersection = NSIntersectionRange(range, row.range)
            guard intersection.length > 0 else { continue }

            let local = NSRange(
                location: intersection.location - row.range.location,
                length: intersection.length
            )

            let mapped = row.mapping.sourceRange(for: local)
            let start = row.sourceRange.location + mapped.location

            result += String(decoding: source[start ..< start + mapped.length], as: UTF16.self)
        }

        return result
    }
}
