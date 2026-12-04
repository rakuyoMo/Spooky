import AppKit
import SpookyDomain
import SwiftUI

// MARK: - RenderedTextLine

/// 一行的显示属性与原文偏移映射；复制只读取原文，不反向替换可见标记。
struct RenderedTextLine {
    /// 带语法色与行内底色的显示内容。
    let attributed: AttributedString

    /// 显示字符与源字符的 UTF-16 对应关系。
    let mapping: TextSourceMap

    /// 占用原空格位置的可见符号，不能用符号本身的宽度参与排版。
    let markers: [Int: String]

    /// 转成 TextKit 使用的属性，保留正文、语法色、字形与行内高亮底色。
    ///
    /// - Parameters:
    ///   - attributes: 整行的基础属性，含主题字体与段落样式。
    ///   - style: 取粗体、斜体字体的显示样式。
    func appKit(attributes: [NSAttributedString.Key: Any], style: TextStyle) -> NSAttributedString {
        let result = NSMutableAttributedString()

        for run in attributed.runs {
            var values = attributes

            if let color = run.foregroundColor {
                values[.foregroundColor] = NSColor(color)
            }

            if let intent = run.inlinePresentationIntent {
                values[.font] = style.font(TextTheme.FontStyle(
                    bold: intent.contains(.stronglyEmphasized),
                    italic: intent.contains(.emphasized)
                ))
            }

            if let color = run.backgroundColor {
                values[.backgroundColor] = NSColor(color)
            }

            result.append(NSAttributedString(
                string: String(attributed[run.range].characters),
                attributes: values
            ))
        }

        for (index, symbol) in markers {
            let range = NSRange(location: index, length: 1)
            let color = result.attribute(.foregroundColor, at: index, effectiveRange: nil) ?? NSColor.secondaryLabelColor
            result.replaceCharacters(in: range, with: " ")
            result.addAttributes([
                TextInvisibleLayoutManager.symbol: symbol,
                TextInvisibleLayoutManager.color: color,
            ], range: range)
        }

        return result
    }
}

// MARK: - TextSourceMap + NSRange

extension TextSourceMap {
    /// 将 `NSRange` 显示选区还原为源字符范围，供 macOS TextKit 视图桥接调用。
    func sourceRange(for range: NSRange) -> NSRange {
        let mapped = sourceRange(for: UTF16Range(location: range.location, length: range.length))
        return NSRange(location: mapped.location, length: mapped.length)
    }
}
