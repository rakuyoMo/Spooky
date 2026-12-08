import AppKit
import SpookyDomain
import SpookyMacAdapters

// MARK: - DiffTextContent

/// 整块正文的显示串、源串与逐显示行范围；末尾 LF 属于源串。
struct DiffTextContent {
    /// 一个显示行在整块中的范围，以及行内显示字符到原文的映射。
    struct Row {
        /// 逻辑行、提示种类与行号。
        let line: DiffDisplayLine

        /// 在行选择模型里的显示行位置，即在整块显示行里的序号。
        let position: Int

        /// 含末尾 LF 的显示范围。
        let range: NSRange

        /// 含末尾 LF 的原文范围。
        let sourceRange: NSRange

        /// 行内字符映射，包含末尾 LF。
        let mapping: TextSourceMap

        /// 两栏里本行的词级片段：种类与在整块显示串里的范围；单栏为空。
        let fragments: [(kind: DiffWordFragment.Kind, range: NSRange)]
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

    /// 两栏视图里整块分成的段，两栏按它对应同步滚动；单栏为空。
    let segments: [DiffHunkSegment]

    /// 两栏里有词级片段的修改组，是 `segments` 的下标；正文里这些组的底色淡化，片段另铺整色。
    let wordSegments: IndexSet

    /// 通过共用行渲染器构造整块正文，同时保留语法色和行内高亮底色。
    ///
    /// - Parameters:
    ///   - hunk: 原始补丁块。
    ///   - side: 两栏视图里只连续排这一侧的显示行；单栏为 nil。
    ///   - style: 字体、颜色与显示设置。
    ///   - syntax: 两侧全文的语法片段。
    ///   - highlights: 逻辑行上的行内高亮。
    ///   - fragments: 两栏里逻辑行上的词级片段，由文本区按显示范围铺底色。
    ///   - rendered: 两栏视图里两栏共用的已渲染行；单栏为 nil。
    ///   - columnWidth: 两栏视图里整个文件在这一栏共用的行号列宽；为 nil 时按本块的最大行号取。
    init(
        hunk: DiffHunk,
        side: DiffHunkSegment.Side? = nil,
        style: TextStyle,
        syntax: DiffSyntax?,
        highlights: [Int: [Range<Int>]] = [:],
        fragments: [Int: [DiffWordFragment]] = [:],
        rendered: RenderedRows? = nil,
        columnWidth: CGFloat? = nil
    ) {
        let display = DiffDisplayLine.rows(in: hunk)
        let attributes = Self.attributes(style: style)

        // 两栏把整块分成未改动的段与改动组，每栏依次取各段在本侧的显示行
        let segments = side == nil ? [] : DiffHunkSegment.segments(in: display)

        let content = NSMutableAttributedString()
        let original = NSMutableString()
        var mapped: [Row] = []

        let lines = Dictionary(uniqueKeysWithValues: hunk.lines.map { ($0.id, $0) })

        for (row, position) in Self.cells(display, lines: lines, segments: segments, side: side) {
            let start = content.length
            let sourceStart = original.length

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

            // 词级片段的原文范围换成整块显示串里的范围，绘制时按它取字形的位置；无换行提示不是原文
            let words = row.isNotice
                ? []
                : (fragments[row.lineID] ?? []).map {
                    (kind: $0.kind, range: Self.displayRange(of: $0.range, in: piece.mapping, from: start))
                }

            mapped.append(Row(
                line: row,
                position: position,
                range: NSRange(location: start, length: content.length - start),
                sourceRange: NSRange(location: sourceStart, length: original.length - sourceStart),
                mapping: piece.mapping,
                fragments: words
            ))
        }

        source = Array((original as String).utf16)
        attributed = content
        rows = mapped
        self.segments = segments

        // 一组任一侧的行有词级片段，两栏里这一组都淡化底色
        wordSegments = IndexSet(segments.indices.filter { index in
            let segment = segments[index]

            return [segment.old, segment.new].joined().contains { fragments[display[$0].lineID] != nil }
        })

        // 两栏的各块在一栏里共用整个文件的列宽，各块的行号栏与正文上下对齐
        self.columnWidth = columnWidth ?? DiffDisplayLine.columnWidth(in: display, font: style.theme.font)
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

    /// 按显示顺序排出各行：单栏是全部显示行，位置就是自己的序号；两栏的一栏依次取各段在这一侧的显示行。
    ///
    /// 两栏的一栏只有一列行号：旧版一侧取补丁行的旧版行号，新版一侧取新版行号，无换行提示没有行号。
    private static func cells(
        _ display: [DiffDisplayLine],
        lines: [Int: DiffLine],
        segments: [DiffHunkSegment],
        side: DiffHunkSegment.Side?
    ) -> [(line: DiffDisplayLine, position: Int)] {
        guard let side else {
            return display.enumerated().map { (line: $1, position: $0) }
        }

        return segments
            .flatMap { side == .old ? $0.old : $0.new }
            .map { position in
                let row = display[position]
                let line = lines[row.lineID]

                // 本侧的每一行都推进本侧的行号，相邻两行不会同号，不用像单栏那样去重
                let number = row.isNotice ? nil : (side == .old ? line?.oldNumber : line?.newNumber)

                return (
                    line: DiffDisplayLine(
                        lineID: row.lineID,
                        source: row.source,
                        numbers: [number.map(String.init) ?? ""],
                        prefix: row.prefix
                    ),
                    position: position
                )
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

    /// 行内一段原文在整块显示串里的范围：制表符展开成的几格跟着制表符，隐藏的回车不占位置。
    ///
    /// - Parameters:
    ///   - range: 行内原文的 UTF-16 范围。
    ///   - mapping: 这一行的字符映射。
    ///   - start: 这一行在整块显示串里的起点。
    private static func displayRange(of range: Range<Int>, in mapping: TextSourceMap, from start: Int) -> NSRange {
        // 一对一的段按偏移换算；制表符、回车各占一段，偏移落在段首。超出各段时在显示串末尾
        func offset(_ source: Int) -> Int {
            guard let segment = mapping.segments.first(where: { source < $0.source.upperBound }) else {
                return mapping.displayLength
            }

            let identity = segment.source.length == segment.display.length

            return segment.display.location + (identity ? source - segment.source.location : 0)
        }

        let lower = offset(range.lowerBound)

        return NSRange(location: start + lower, length: offset(range.upperBound) - lower)
    }

    /// 只复制实际选中的原文字符；跨行选择自然包含源串中已有的 LF。
    func copiedText(in range: NSRange) -> String {
        guard range.length > 0 else { return "" }

        var result = ""

        for row in rows {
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
