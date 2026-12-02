import Foundation

// MARK: - TextSegmentStyle

/// 渲染片段的前景语义，不含具体平台颜色值。
public enum TextSegmentStyle: Sendable, Equatable, Hashable {
    /// 正文默认色。
    case plain

    /// 语法高亮类别。
    case syntax(SyntaxStyle)

    /// 不可见字符标记色（对应主题 `invisible` 键）。
    case invisible
}

// MARK: - TextLineSegment

/// 经过 Tab 展开、语法分段与高亮切分后的单段纯值文本。
public struct TextLineSegment: Sendable, Equatable {
    /// 显示文本片段。
    public let text: String

    /// 前景语义样式。
    public let style: TextSegmentStyle

    /// 是否落在行内高亮底色范围内。
    public let isHighlighted: Bool

    /// 构造单个显示文本片段。
    public init(text: String, style: TextSegmentStyle, isHighlighted: Bool) {
        self.text = text
        self.style = style
        self.isHighlighted = isHighlighted
    }
}

// MARK: - TextLineLayoutResult

/// 一行文本的纯值排版结果：连续语义片段、显示到原文的 UTF-16 映射及原空格位置上的不可见字符标记。
public struct TextLineLayoutResult: Sendable, Equatable {
    /// 依次覆盖整行的语义片段。
    public let segments: [TextLineSegment]

    /// 显示字符与源字符的 UTF-16 对应关系。
    public let mapping: TextSourceMap

    /// 占用原空格位置的可见符号，键为显示串 UTF-16 偏移。
    public let markers: [Int: String]

    /// 构造纯值行排版结果。
    public init(segments: [TextLineSegment], mapping: TextSourceMap, markers: [Int: String]) {
        self.segments = segments
        self.mapping = mapping
        self.markers = markers
    }
}

// MARK: - TextLineLayout

/// 纯值行排版引擎：按 Tab 宽度展开制表符、按需生成不可见字符标记并沿语法与高亮边界切分片段，
/// 不依赖 SwiftUI / AppKit 颜色或富文本类型。
public enum TextLineLayout {
    /// 制表符的标记，其后用空格补齐到下一个 Tab 位置。
    public static let tabMarker = "»"

    /// 空格的标记。
    public static let spaceMarker = "·"

    /// 行内回车（CRLF 的 CR）的标记。
    public static let returnMarker = "␍"

    /// 计算一行的纯值显示片段、源字符映射与不可见字符标记。
    ///
    /// - Parameters:
    ///   - line: 不含换行符的一行文本。
    ///   - spans: 依次覆盖整行的语法片段，长度按 UTF-16 计；为空时整行按正文处理。
    ///   - highlights: 行内高亮的 UTF-16 范围，升序且互不重叠；超出行尾的部分忽略。
    ///   - tabWidth: 一个制表符占用的列数。
    ///   - showsInvisibles: 是否标出制表符、空格与回车。
    public static func layout(
        _ line: String,
        spans: [SyntaxSpan]?,
        highlights: [Range<Int>] = [],
        tabWidth: Int,
        showsInvisibles: Bool
    ) -> TextLineLayoutResult {
        var builder = LineLayoutBuilder(tabWidth: tabWidth, showsInvisibles: showsInvisibles)
        let units = Array(line.utf16)
        var pieces: [(range: Range<Int>, style: TextSegmentStyle)] = []
        var offset = 0

        // 片段与行的长度不一致时（如忽略空白的上下文行取自另一侧），剩余部分按正文显示
        for span in spans ?? [] where offset < units.count {
            let end = min(units.count, offset + span.length)
            let style: TextSegmentStyle = span.style.map(TextSegmentStyle.syntax) ?? .plain

            pieces.append((offset ..< end, style))
            offset = end
        }

        if offset < units.count {
            pieces.append((offset ..< units.count, .plain))
        }

        // 同语义的片段再按高亮范围边界切开，前景样式与高亮标记各自生效
        for piece in pieces {
            for part in split(piece.range, by: highlights) {
                builder.append(
                    String(decoding: units[part.range], as: UTF16.self),
                    style: piece.style,
                    highlighted: part.highlighted
                )
            }
        }

        builder.flush()
        return TextLineLayoutResult(segments: builder.segments, mapping: builder.mapping, markers: builder.markers)
    }

    /// 把一段范围按高亮范围的边界切开，标出每一部分是否落在高亮里。
    private static func split(
        _ range: Range<Int>,
        by highlights: [Range<Int>]
    ) -> [(range: Range<Int>, highlighted: Bool)] {
        var parts: [(range: Range<Int>, highlighted: Bool)] = []
        var start = range.lowerBound

        for highlight in highlights where highlight.overlaps(range) {
            let lower = max(highlight.lowerBound, start)
            let upper = min(highlight.upperBound, range.upperBound)

            if start < lower {
                parts.append((start ..< lower, false))
            }

            if lower < upper {
                parts.append((lower ..< upper, true))
            }

            start = max(start, upper)
        }

        if start < range.upperBound {
            parts.append((start ..< range.upperBound, false))
        }

        return parts
    }
}

// MARK: - LineLayoutBuilder

/// 逐字符累积同语义与高亮状态的连续文字，减少输出片段数量；列号用于计算制表符宽度。
private struct LineLayoutBuilder {
    /// 制表符宽度。
    let tabWidth: Int

    /// 是否标出不可见字符。
    let showsInvisibles: Bool

    /// 已生成的片段。
    var segments: [TextLineSegment] = []

    /// 显示串对应的源字符范围。
    var mapping = TextSourceMap()

    /// Tab 与源空格的标记位置。
    var markers: [Int: String] = [:]

    /// 当前列，从 0 开始。
    var column = 0

    /// 尚未写入的同样式文字。
    var pending = ""

    /// 待写文字的前景样式。
    var pendingStyle = TextSegmentStyle.plain

    /// 待写文字是否落在行内高亮内。
    var pendingHighlighted = false

    /// 追加一段同样式、同高亮状态的文字，空白按设置展开并记录标记。
    mutating func append(_ text: String, style: TextSegmentStyle, highlighted: Bool) {
        if style != pendingStyle || highlighted != pendingHighlighted {
            flush()
            pendingStyle = style
            pendingHighlighted = highlighted
        }

        for character in text {
            switch character {
            case "\t":

                // 补齐到下一个 Tab 位置，标记占第一格
                let step = max(1, tabWidth)
                let width = step - column % step

                if showsInvisibles {
                    markers[mapping.displayLength] = TextLineLayout.tabMarker
                }

                mapping.append(source: 1, display: width)
                column += width

                guard showsInvisibles else {
                    pending += String(repeating: " ", count: width)
                    continue
                }

                mark(TextLineLayout.tabMarker)
                pending += String(repeating: " ", count: width - 1)

            case " " where showsInvisibles:
                markers[mapping.displayLength] = TextLineLayout.spaceMarker
                mapping.append(source: 1, display: 1)
                column += 1
                mark(TextLineLayout.spaceMarker)

            case "\r":

                // 不标出时直接省略，避免回车在文本视图里另起一行
                mapping.append(source: 1, display: showsInvisibles ? 1 : 0)

                if showsInvisibles {
                    mark(TextLineLayout.returnMarker)
                }

            default:
                let length = character.utf16.count
                mapping.append(source: length, display: length)
                column += 1
                pending.append(character)
            }
        }
    }

    /// 写入待写文字片段。
    mutating func flush() {
        guard !pending.isEmpty else {
            return
        }

        segments.append(TextLineSegment(
            text: pending,
            style: pendingStyle,
            isHighlighted: pendingHighlighted
        ))
        pending = ""
    }

    /// 写入一个不可见字符标记片段，保留当前行内高亮状态。
    private mutating func mark(_ marker: String) {
        flush()
        segments.append(TextLineSegment(
            text: marker,
            style: .invisible,
            isHighlighted: pendingHighlighted
        ))
    }
}
