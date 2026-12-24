import Foundation

// MARK: - SyntaxStyle

/// 语法片段的类别，原始值即主题里的颜色键。
public enum SyntaxStyle: String, Sendable, Equatable, Hashable, Codable, CaseIterable {
    /// 关键字，以及 `this`、`self` 这类语言自带的变量。
    case keyword

    /// 类型名，如 `Int`、`bool`。
    case type

    /// 内置的函数、对象与命令，如 `print`、`console`。
    case builtIn

    /// `true`、`false`、`null` 这类字面量。
    case literal

    /// 变量。
    case identifier

    /// 函数声明里的参数列表。
    case parameter

    /// 类、结构与接口的名称。
    case className

    /// 函数名与调用名称。
    case function

    /// 数字。
    case number

    /// 字符串。
    case string

    /// 字符串里的插值，如 `${value}`、`\(value)`。
    case interpolation

    /// 正则表达式字面量。
    case regexp

    /// 符号字面量，如 Ruby 的 `:name`、HTML 的字符实体。
    case symbol

    /// 运算符。
    case `operator`

    /// 标点。
    case punctuation

    /// 注释。
    case comment

    /// 文档注释里的标记，如 `@param`。
    case docTag

    /// 预处理指令、注解等元信息。
    case preprocessor

    /// 标记语言的标签。
    case xmlTag

    /// 标签名。
    case tagName

    /// 属性名、样式表的属性与配置文件的键。
    case attributeName

    /// XML 与 HTML 标签里的属性值。
    case attributeValue

    /// 样式表的类、ID 与属性选择器。
    case cssSelector

    /// 样式表的标签选择器与伪类、伪元素。
    case cssTagSelector

    /// 文档标题。
    case heading

    /// 列表记号。
    case delimiter

    /// 斜体强调。
    case emphasized

    /// 粗体强调。
    case stronglyEmphasized

    /// 行内代码与代码块。
    case codeBlock

    /// 链接地址。
    case url

    /// 引用块。
    case quote

    /// 补丁文件里的新增行。
    case addition

    /// 补丁文件里的删除行。
    case deletion

    /// 与 Rust `SyntaxStyle::ALL` 一一对应的标签顺序表（下标 `0...32` 对应标签 `1...33`）。
    private static let ffiOrderedStyles: [Self] = [
        .keyword,
        .type,
        .builtIn,
        .literal,
        .identifier,
        .parameter,
        .className,
        .function,
        .number,
        .string,
        .interpolation,
        .regexp,
        .symbol,
        .operator,
        .punctuation,
        .comment,
        .docTag,
        .preprocessor,
        .xmlTag,
        .tagName,
        .attributeName,
        .attributeValue,
        .cssSelector,
        .cssTagSelector,
        .heading,
        .delimiter,
        .emphasized,
        .stronglyEmphasized,
        .codeBlock,
        .url,
        .quote,
        .addition,
        .deletion,
    ]

    /// 从 Rust 紧凑平面缓冲区的 `u8` 标签值（`1...33`）还原语义类别，越界值返回 nil。
    package init?(ffiTag: UInt8) {
        let index = Int(ffiTag) - 1

        guard Self.ffiOrderedStyles.indices.contains(index) else {
            return nil
        }

        self = Self.ffiOrderedStyles[index]
    }
}

// MARK: - SyntaxSpan

/// 一行中连续的一段同类文字，长度按 UTF-16 计，没有类别的片段按正文显示。
public struct SyntaxSpan: Sendable, Equatable, Hashable, Codable {
    /// 片段长度（UTF-16 码元数）。
    public let length: Int

    /// 片段类别；nil 表示正文色。
    public let style: SyntaxStyle?

    /// 构造单个语法片段。
    ///
    /// - Parameters:
    ///   - length: UTF-16 码元长度。
    ///   - style: 语法类别。
    public init(length: Int, style: SyntaxStyle?) {
        self.length = length
        self.style = style
    }

    /// 将 Rust 端编码的紧凑 Little-Endian 平面缓冲区解码为逐行片段；缓冲区为空或损坏时返回空数组。
    ///
    /// - Parameter blob: Rust 语法协调器返回的二进制缓冲区。
    package static func decodeLines(from blob: Data) -> [[Self]] {
        guard blob.count >= 8 else {
            return []
        }

        return blob.withUnsafeBytes { decodeLines(from: $0) }
    }

    /// 从原始字节视图解码平面缓冲区，校验头部声明的总长度与各行片段数一致。
    private static func decodeLines(from rawBytes: UnsafeRawBufferPointer) -> [[Self]] {
        let lineCount = Int(UInt32(littleEndian: rawBytes.loadUnaligned(fromByteOffset: 0, as: UInt32.self)))
        let totalSpans = Int(UInt32(littleEndian: rawBytes.loadUnaligned(fromByteOffset: 4, as: UInt32.self)))

        // 校验头部声明的行数与总片段数是否与缓冲总字节严格匹配，防止越界或溢出
        let (tableBytes, tableOverflow) = lineCount.multipliedReportingOverflow(by: 4)
        let (spansBytes, spansOverflow) = totalSpans.multipliedReportingOverflow(by: 8)
        let (spansOffset, offsetOverflow) = 8.addingReportingOverflow(tableBytes)
        let (expectedCount, totalOverflow) = spansOffset.addingReportingOverflow(spansBytes)

        guard
            !tableOverflow,
            !spansOverflow,
            !offsetOverflow,
            !totalOverflow,
            expectedCount == rawBytes.count
        else { return [] }

        var lines: [[Self]] = []
        lines.reserveCapacity(lineCount)
        var cursor = spansOffset
        var countedSpans = 0

        // 依次按行片段计数表读取每行的定长 8 字节片段记录
        for index in 0 ..< lineCount {
            let countOffset = 8 + index * 4
            let spanCount = Int(
                UInt32(littleEndian: rawBytes.loadUnaligned(fromByteOffset: countOffset, as: UInt32.self))
            )
            countedSpans += spanCount

            guard
                countedSpans <= totalSpans,
                let line = decodeLine(from: rawBytes, spanCount: spanCount, cursor: &cursor)
            else { return [] }

            lines.append(line)
        }

        return countedSpans == totalSpans ? lines : []
    }

    /// 读取单行中的指定数量片段；遇到非法样式标签时返回 nil。
    private static func decodeLine(
        from rawBytes: UnsafeRawBufferPointer,
        spanCount: Int,
        cursor: inout Int
    ) -> [Self]? {
        var line: [Self] = []
        line.reserveCapacity(spanCount)

        for _ in 0 ..< spanCount {
            let length = Int(
                UInt32(littleEndian: rawBytes.loadUnaligned(fromByteOffset: cursor, as: UInt32.self))
            )
            let tag = rawBytes[cursor + 4]
            let style: SyntaxStyle?

            if tag == 0 {
                style = nil
            } else if let decoded = SyntaxStyle(ffiTag: tag) {
                style = decoded
            } else {
                return nil
            }

            line.append(Self(length: length, style: style))
            cursor += 8
        }

        return line
    }
}
