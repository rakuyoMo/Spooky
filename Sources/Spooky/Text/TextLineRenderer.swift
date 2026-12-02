import SpookyDomain
import SwiftUI

// MARK: - TextStyle

/// 文本区的显示样式：主题的字体与颜色、Tab 宽度和是否标出不可见字符，Diff 与文件文本共用。
struct TextStyle: Equatable {
    /// 当前外观的主题。
    let theme: TextTheme

    /// 一个制表符占的空格数。
    let tabWidth: Int

    /// 用主题的不可见字符色标出制表符、空格与回车。
    let showsInvisibles: Bool

    /// 主题字体。
    var font: Font { .custom(theme.fontName, size: theme.fontSize) }

    /// 主题正文色。
    var textColor: Color { color("text") }

    /// Diff 行号的文字色：正文色各分量加减 0.2，正文是深色时加、浅色时减，透明度与正文相同。
    var lineNumberColor: Color {
        guard let text = theme.colors["text"] else {
            return .secondary
        }

        return text.offset(by: text.isDark ? 0.2 : -0.2).color
    }

    /// 按语义键取主题色，主题缺少的键按正文色处理。
    func color(_ key: String) -> Color {
        (theme.colors[key] ?? theme.colors["text"])?.calibratedColor ?? .primary
    }
}

// MARK: - TextLineRenderer

/// 把纯值排版结果着色成 macOS 富文本：复用 `TextLineLayout` 展开制表符、标记空白与建立源映射，再套用主题颜色。
enum TextLineRenderer {
    /// 制表符的标记，其后用空格补齐到下一个 Tab 位置。
    static let tabMarker = TextLineLayout.tabMarker

    /// 空格的标记。
    static let spaceMarker = TextLineLayout.spaceMarker

    /// 行内回车（CRLF 的 CR）的标记。
    static let returnMarker = TextLineLayout.returnMarker

    /// 生成一行的显示内容。
    ///
    /// - Parameters:
    ///   - line: 不含换行符的一行文本。
    ///   - spans: 依次覆盖整行的语法片段，长度按 UTF-16 计；为空时整行按正文显示。
    ///   - highlights: 行内高亮的范围，偏移按 UTF-16 计，升序且互不重叠；超出行尾的部分忽略。
    ///   - highlightColor: 行内高亮的底色，与语法片段的文字色同时生效。
    ///   - style: 主题、Tab 宽度与不可见字符设置。
    static func attributed(
        _ line: String,
        spans: [SyntaxSpan]?,
        highlights: [Range<Int>] = [],
        highlightColor: Color = .clear,
        style: TextStyle
    ) -> AttributedString {
        rendered(
            line,
            spans: spans,
            highlights: highlights,
            highlightColor: highlightColor,
            style: style
        ).attributed
    }

    /// 将纯值行排版结果映射为带颜色的富文本与原文范围映射，供文本区复制与绘制使用。
    static func rendered(
        _ line: String,
        spans: [SyntaxSpan]?,
        highlights: [Range<Int>] = [],
        highlightColor: Color = .clear,
        style: TextStyle
    ) -> RenderedTextLine {
        let layout = TextLineLayout.layout(
            line,
            spans: spans,
            highlights: highlights,
            tabWidth: style.tabWidth,
            showsInvisibles: style.showsInvisibles
        )

        var attributed = AttributedString()

        for segment in layout.segments {
            var piece = AttributedString(segment.text)

            switch segment.style {
            case .plain:
                break

            case .syntax(let syntaxStyle):
                piece.foregroundColor = style.color(syntaxStyle.rawValue)

            case .invisible:
                piece.foregroundColor = style.color("invisible")
            }

            if segment.isHighlighted {
                piece.backgroundColor = highlightColor
            }

            attributed += piece
        }

        return RenderedTextLine(
            attributed: attributed,
            mapping: layout.mapping,
            markers: layout.markers
        )
    }
}
