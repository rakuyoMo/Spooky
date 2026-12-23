import Foundation
import SpookyCoreBindings

// MARK: - MarkdownContext

/// Markdown 解析上下文，用于平台感知自动链接与相对资源路径补全。
public struct MarkdownContext: Sendable, Hashable, Decodable {
    /// 对齐 Rust 序列化字段名的解码键。
    private enum CodingKeys: String, CodingKey {
        case service
        case baseURL = "baseUrl"
        case project
    }

    /// 托管服务类型：`"github"` 或 `"gitlab"`；无上下文时为 nil。
    public let service: String?

    /// 实例网页根地址，如 `"https://github.com"` 或 `"https://gitlab.example.com"`。
    public let baseURL: String?

    /// 目标项目路径，如 `"owner/repo"` 或 `"group/subgroup/project"`。
    public let project: String?

    /// 创建解析上下文。
    public init(service: String? = nil, baseURL: String? = nil, project: String? = nil) {
        self.service = service
        self.baseURL = baseURL
        self.project = project
    }

    /// 从托管实例与项目路径构造解析上下文。
    public init(instance: HostingInstance, project: String) {
        service = instance.service.rawValue
        baseURL = instance.webURL.absoluteString
        self.project = project
    }
}

// MARK: - MarkdownAlignment

/// 表格列、段落或图片的对齐方式。
public enum MarkdownAlignment: String, Sendable, Hashable, Decodable {
    /// 左对齐。
    case left

    /// 居中对齐。
    case center

    /// 右对齐。
    case right

    /// 未显式指定对齐，对应 JSON 值 `"none"`。
    case unspecified = "none"
}

// MARK: - MarkdownAlertKind

/// GFM Alert 提示框类型。
public enum MarkdownAlertKind: String, Sendable, Hashable, Decodable {
    /// 普通提示（`[!NOTE]`）。
    case note

    /// 技巧建议（`[!TIP]`）。
    case tip

    /// 重要说明（`[!IMPORTANT]`）。
    case important

    /// 警告信息（`[!WARNING]`）。
    case warning

    /// 危险警示（`[!CAUTION]`）。
    case caution
}

// MARK: - MarkdownFootnote

/// 单条脚注定义及其内部块级内容。
public struct MarkdownFootnote: Sendable, Hashable, Decodable {
    /// 脚注原始标识（不含 `^`）。
    public let label: String

    /// 按首次引用顺序分配的 1-based 编号。
    public let number: Int

    /// 脚注内部块级节点列表。
    public let blocks: [MarkdownBlock]

    /// 创建脚注定义。
    public init(label: String, number: Int, blocks: [MarkdownBlock]) {
        self.label = label
        self.number = number
        self.blocks = blocks
    }
}

// MARK: - MarkdownListItem

/// 列表中的单个条目，支持任务列表勾选状态与任意嵌套块级节点。
public struct MarkdownListItem: Sendable, Hashable, Decodable {
    /// 任务列表勾选状态；普通列表项为 nil。
    public let checked: Bool?

    /// 条目内部的块级节点列表。
    public let blocks: [MarkdownBlock]

    /// 创建列表条目。
    public init(checked: Bool? = nil, blocks: [MarkdownBlock]) {
        self.checked = checked
        self.blocks = blocks
    }
}

// MARK: - MarkdownDefinitionItem

/// HTML 定义列表（`<dl>`）中的单组术语与定义。
public struct MarkdownDefinitionItem: Sendable, Hashable, Decodable {
    /// 定义术语行内节点列表（`<dt>`）。
    public let term: [MarkdownInline]

    /// 对应的定义描述块级列表（一个或多个 `<dd>`）。
    public let definitions: [[MarkdownBlock]]

    /// 创建定义列表条目。
    public init(term: [MarkdownInline], definitions: [[MarkdownBlock]]) {
        self.term = term
        self.definitions = definitions
    }
}

// MARK: - MarkdownTocEntry

/// 目录（`[[_TOC_]]` / `[TOC]`）中的单个标题索引项。
public struct MarkdownTocEntry: Sendable, Hashable, Decodable, Identifiable {
    /// 标题层级（1–6）。
    public let level: Int

    /// 标题纯文本内容。
    public let text: String

    /// 自动生成的标题锚点标识。
    public let id: String

    /// 创建目录条目。
    public init(level: Int, text: String, id: String) {
        self.level = level
        self.text = text
        self.id = id
    }
}

// MARK: - MarkdownBlock

/// Markdown 块级抽象语法树节点。
public enum MarkdownBlock: Sendable, Hashable, Decodable {
    /// 标题块（ATX、Setext 与 `<h1>`–`<h6>`）。
    case heading(level: Int, id: String, content: [MarkdownInline])

    /// 段落块（含可选文本对齐方式）。
    case paragraph(align: MarkdownAlignment?, content: [MarkdownInline])

    /// 代码块（围栏代码块、缩进代码块与 `<pre><code>`）。
    case codeBlock(language: String?, code: String)

    /// 引用块（`>`、`>>> ... >>>` 与 `<blockquote>`）。
    case blockQuote([Self])

    /// GFM 提示框（`> [!NOTE]` 等五种类型）。
    case alert(kind: MarkdownAlertKind, blocks: [Self])

    /// 有序或无序列表块。
    case list(ordered: Bool, start: Int, items: [MarkdownListItem])

    /// 表格块（GFM 管道表格与 HTML `<table>`）。
    case table(alignments: [MarkdownAlignment], headers: [[MarkdownInline]], rows: [[[MarkdownInline]]])

    /// 水平分割线（`---`、`***`、`___` 与 `<hr>`）。
    case thematicBreak

    /// 可折叠详情块（`<details [open]><summary>...</summary>...</details>`）。
    case details(summary: [MarkdownInline], blocks: [Self], isOpen: Bool)

    /// 块级数学公式（`$$...$$` 与 ```` ```math ```` / ```` ```latex ````）。
    case mathBlock(latex: String, rendered: String)

    /// 独立块级图片（含可选外链与对齐方式）。
    case image(
        url: String,
        alt: String,
        title: String?,
        width: Int?,
        height: Int?,
        linkURL: String?,
        align: MarkdownAlignment?
    )

    /// HTML 定义列表块（`<dl><dt><dd>`）。
    case definitionList([MarkdownDefinitionItem])

    /// 自动目录块（GitLab `[[_TOC_]]` 与 `[TOC]`）。
    case toc([MarkdownTocEntry])

    /// 对齐 serde 内部标签 JSON 格式的解码键。
    private enum CodingKeys: String, CodingKey {
        case type
        case level
        case id
        case content
        case align
        case language
        case code
        case blocks
        case kind
        case ordered
        case start
        case items
        case alignments
        case headers
        case rows
        case summary
        case isOpen
        case latex
        case rendered
        case url
        case alt
        case title
        case width
        case height
        case linkURL = "linkUrl"
        case entries
    }

    /// 从 Rust 核心输出的 camelCase JSON 解码块级节点。
    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let type = try container.decode(String.self, forKey: .type)

        if let textBlock = try Self.decodeTextAndContainerBlock(type: type, container: container) {
            self = textBlock

            return
        }

        self = try Self.decodeStructuredBlock(type: type, container: container)
    }
}

// MARK: - MarkdownDocument

/// 顶层 Markdown 解析文档结构。
public struct MarkdownDocument: Sendable, Hashable, Decodable {
    /// 文档顶层块级节点列表。
    public let blocks: [MarkdownBlock]

    /// 文档中引用的脚注定义列表，按首次引用编号升序排列。
    public let footnotes: [MarkdownFootnote]

    /// 创建解析文档结构。
    public init(blocks: [MarkdownBlock] = [], footnotes: [MarkdownFootnote] = []) {
        self.blocks = blocks
        self.footnotes = footnotes
    }

    /// 经 Rust 核心解析 Markdown 文本；解码失败时兜底返回含单个纯文本段落的文档。
    ///
    /// - Parameters:
    ///   - text: 原始 Markdown 文本。
    ///   - context: 可选托管服务上下文，用于平台自动链接与相对资源补全。
    public static func parse(_ text: String, context: MarkdownContext? = nil) -> Self {
        let ffiContext = context.map {
            FfiMarkdownContext(
                service: $0.service,
                // swiftformat:disable:next acronyms
                baseUrl: $0.baseURL,
                project: $0.project
            )
        }

        let json = markdownParseJson(text: text, context: ffiContext)

        guard let document = try? JSONDecoder().decode(Self.self, from: Data(json.utf8)) else {
            let fallbackBlocks: [MarkdownBlock] = text.isEmpty
                ? []
                : [.paragraph(align: nil, content: [.text(text)])]

            return Self(blocks: fallbackBlocks, footnotes: [])
        }

        return document
    }
}

// MARK: - Private

extension MarkdownBlock {
    /// 解码标题、段落、代码块、引用、提示框与分割线等基础块级节点。
    private static func decodeTextAndContainerBlock(
        type: String,
        container: KeyedDecodingContainer<CodingKeys>
    ) throws -> MarkdownBlock? {
        switch type {
        case "heading":
            try .heading(
                level: container.decode(Int.self, forKey: .level),
                id: container.decode(String.self, forKey: .id),
                content: container.decode([MarkdownInline].self, forKey: .content)
            )

        case "paragraph":
            try .paragraph(
                align: container.decodeIfPresent(MarkdownAlignment.self, forKey: .align),
                content: container.decode([MarkdownInline].self, forKey: .content)
            )

        case "codeBlock":
            try .codeBlock(
                language: container.decodeIfPresent(String.self, forKey: .language),
                code: container.decode(String.self, forKey: .code)
            )

        case "blockQuote":
            .blockQuote(try container.decode([Self].self, forKey: .blocks))

        case "alert":
            try .alert(
                kind: container.decode(MarkdownAlertKind.self, forKey: .kind),
                blocks: container.decode([Self].self, forKey: .blocks)
            )

        case "thematicBreak":
            .thematicBreak

        default:
            nil
        }
    }

    /// 解码列表、表格、详情折叠块、数学块、图片、定义列表与目录节点。
    private static func decodeStructuredBlock(
        type: String,
        container: KeyedDecodingContainer<CodingKeys>
    ) throws -> MarkdownBlock {
        switch type {
        case "list":
            return try .list(
                ordered: container.decode(Bool.self, forKey: .ordered),
                start: container.decode(Int.self, forKey: .start),
                items: container.decode([MarkdownListItem].self, forKey: .items)
            )

        case "table":
            return try .table(
                alignments: container.decode([MarkdownAlignment].self, forKey: .alignments),
                headers: container.decode([[MarkdownInline]].self, forKey: .headers),
                rows: container.decode([[[MarkdownInline]]].self, forKey: .rows)
            )

        case "details":
            return try .details(
                summary: container.decode([MarkdownInline].self, forKey: .summary),
                blocks: container.decode([MarkdownBlock].self, forKey: .blocks),
                isOpen: container.decode(Bool.self, forKey: .isOpen)
            )

        case "mathBlock":
            return try .mathBlock(
                latex: container.decode(String.self, forKey: .latex),
                rendered: container.decode(String.self, forKey: .rendered)
            )

        case "image":
            return try .image(
                url: container.decode(String.self, forKey: .url),
                alt: container.decode(String.self, forKey: .alt),
                title: container.decodeIfPresent(String.self, forKey: .title),
                width: container.decodeIfPresent(Int.self, forKey: .width),
                height: container.decodeIfPresent(Int.self, forKey: .height),
                linkURL: container.decodeIfPresent(String.self, forKey: .linkURL),
                align: container.decodeIfPresent(MarkdownAlignment.self, forKey: .align)
            )

        case "definitionList":
            return .definitionList(try container.decode([MarkdownDefinitionItem].self, forKey: .items))

        case "toc":
            return .toc(try container.decode([MarkdownTocEntry].self, forKey: .entries))

        default:
            throw DecodingError.dataCorruptedError(
                forKey: .type,
                in: container,
                debugDescription: "未知的 MarkdownBlock 节点类型：\(type)"
            )
        }
    }
}
