import Foundation

// MARK: - MarkdownInline

/// Markdown 行内抽象语法树节点。
public enum MarkdownInline: Sendable, Hashable, Decodable {
    /// 普通文本片段。
    case text(String)

    /// 软换行（单个换行符）。
    case softBreak

    /// 硬换行（行尾双空格、`\` 换行或 `<br>`）。
    case hardBreak

    /// 行内代码（支持色值芯片提取）。
    case code(value: String, colorHex: String?)

    /// 斜体强调（`*...*`、`_..._`、`<em>`、`<i>`）。
    case emphasis([Self])

    /// 粗体强调（`**...**`、`__...__`、`<strong>`、`<b>`）。
    case strong([Self])

    /// 删除线（`~~...~~`、`<s>`、`<del>`、`<strike>`）。
    case strikethrough([Self])

    /// 下划线（`<u>`、`<ins>`）。
    case underline([Self])

    /// 高亮文本（`<mark>`）。
    case highlight([Self])

    /// 上标（`^...^`、`<sup>`）。
    case superscript([Self])

    /// 下标（`~...~`、`<sub>`）。
    case `subscript`([Self])

    /// 键盘按键（`<kbd>`）。
    case keyboard(String)

    /// 行内数学公式（`$...$` 与 `` $`...`$ ``）。
    case math(latex: String, rendered: String)

    /// 超链接（含自动链接与上下文平台引用）。
    case link(url: String, title: String?, content: [Self])

    /// 行内图片或徽章。
    case image(url: String, alt: String, title: String?, width: Int?, height: Int?)

    /// 脚注引用标记（`[^id]`）。
    case footnoteReference(label: String, number: Int)

    /// 对齐 serde 内部标签 JSON 格式的解码键。
    private enum CodingKeys: String, CodingKey {
        case type
        case value
        case colorHex
        case content
        case latex
        case rendered
        case url
        case title
        case alt
        case width
        case height
        case label
        case number
    }

    /// 从 Rust 核心输出的 camelCase JSON 解码行内节点。
    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let type = try container.decode(String.self, forKey: .type)

        if let leafOrStyle = try Self.decodeLeafOrStyle(type: type, container: container) {
            self = leafOrStyle

            return
        }

        self = try Self.decodeMediaOrReference(type: type, container: container)
    }
}

// MARK: - Private

extension MarkdownInline {
    /// 解码叶子节点与纯容器强调节点。
    private static func decodeLeafOrStyle(
        type: String,
        container: KeyedDecodingContainer<CodingKeys>
    ) throws -> MarkdownInline? {
        switch type {
        case "text":
            .text(try container.decode(String.self, forKey: .value))

        case "softBreak":
            .softBreak

        case "hardBreak":
            .hardBreak

        case "code":
            try .code(
                value: container.decode(String.self, forKey: .value),
                colorHex: container.decodeIfPresent(String.self, forKey: .colorHex)
            )

        case "emphasis":
            .emphasis(try container.decode([Self].self, forKey: .content))

        case "strong":
            .strong(try container.decode([Self].self, forKey: .content))

        case "strikethrough":
            .strikethrough(try container.decode([Self].self, forKey: .content))

        case "underline":
            .underline(try container.decode([Self].self, forKey: .content))

        case "highlight":
            .highlight(try container.decode([Self].self, forKey: .content))

        case "superscript":
            .superscript(try container.decode([Self].self, forKey: .content))

        case "subscript":
            .subscript(try container.decode([Self].self, forKey: .content))

        default:
            nil
        }
    }

    /// 解码键盘按键、数学公式、链接、图片与脚注引用节点。
    private static func decodeMediaOrReference(
        type: String,
        container: KeyedDecodingContainer<CodingKeys>
    ) throws -> MarkdownInline {
        switch type {
        case "keyboard":
            return .keyboard(try container.decode(String.self, forKey: .value))

        case "math":
            return try .math(
                latex: container.decode(String.self, forKey: .latex),
                rendered: container.decode(String.self, forKey: .rendered)
            )

        case "link":
            return try .link(
                url: container.decode(String.self, forKey: .url),
                title: container.decodeIfPresent(String.self, forKey: .title),
                content: container.decode([MarkdownInline].self, forKey: .content)
            )

        case "image":
            return try .image(
                url: container.decode(String.self, forKey: .url),
                alt: container.decode(String.self, forKey: .alt),
                title: container.decodeIfPresent(String.self, forKey: .title),
                width: container.decodeIfPresent(Int.self, forKey: .width),
                height: container.decodeIfPresent(Int.self, forKey: .height)
            )

        case "footnoteReference":
            return try .footnoteReference(
                label: container.decode(String.self, forKey: .label),
                number: container.decode(Int.self, forKey: .number)
            )

        default:
            throw DecodingError.dataCorruptedError(
                forKey: .type,
                in: container,
                debugDescription: "未知的 MarkdownInline 节点类型：\(type)"
            )
        }
    }
}
