// MARK: - SyntaxStyle

/// 语法片段的类别，原始值即主题里的颜色键。
public enum SyntaxStyle: String, Sendable, Equatable, Hashable, Codable {
    /// 关键字、字面量、内置名与类型。
    case keyword

    /// 名称、变量、参数与符号。
    case identifier

    /// 函数名与调用名称。
    case function

    /// 数字。
    case number

    /// 字符串。
    case string

    /// 注释。
    case comment

    /// 预处理指令、注解等元信息。
    case preprocessor

    /// 标记语言的标签。
    case xmlTag

    /// 属性名、样式表的属性与配置文件的键。
    case attributeName

    /// XML 与 HTML 标签里的属性值。
    case attributeValue

    /// 样式表的选择器。
    case cssSelector

    /// 运算符、标点与列表符号。
    case symbol

    /// 文档标题。
    case heading

    /// 斜体强调。
    case emphasized

    /// 粗体强调。
    case stronglyEmphasized

    /// 行内代码与代码块。
    case codeBlock

    /// 链接地址。
    case url

    /// highlight.js 记号类别对应的颜色，键是去掉 `hljs-` 前缀后的类名，分层类名保留原样。
    ///
    /// 表里没有的类别（如字符串里的插值）沿用外层记号的颜色，与样式表的颜色继承一致。
    public static let scopes: [String: Self] = [
        "keyword": .keyword,
        "built_in": .keyword,
        "literal": .keyword,
        "type": .keyword,

        "params": .identifier,
        "symbol": .identifier,
        "title": .identifier,
        "variable": .identifier,

        "function_": .function,

        "bullet": .symbol,
        "operator": .symbol,
        "punctuation": .symbol,

        "attribute": .attributeName,
        "attr": .attributeName,

        "selector-attr": .cssSelector,
        "selector-class": .cssSelector,
        "selector-id": .cssSelector,
        "selector-pseudo": .cssSelector,
        "selector-tag": .cssSelector,

        "number": .number,
        "string": .string,
        "comment": .comment,
        "meta": .preprocessor,
        "tag": .xmlTag,
        "section": .heading,
        "emphasis": .emphasized,
        "strong": .stronglyEmphasized,
        "code": .codeBlock,
        "link": .url,
    ]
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
}

// MARK: - SyntaxEnginePort

/// 语法识别与着色引擎端口，输出纯值 `[[SyntaxSpan]]`，不包含平台颜色与富文本类型。
package protocol SyntaxEnginePort: Sendable {
    /// 按语言名或别名查找引擎规范语言名，不区分大小写。
    func language(named name: String) async -> String?

    /// 按文本内容自动识别语言规范名；无法识别时返回 nil。
    func detectLanguage(in text: String) async -> String?

    /// 按指定语言对整段文本逐行切分语法片段；取消或无法着色时返回 nil。
    func highlight(_ text: String, as language: String) async -> [[SyntaxSpan]]?
}

// MARK: - NoopSyntaxEngine

/// 不执行语法着色的空引擎，供无头核心引擎与单元测试使用。
package struct NoopSyntaxEngine: SyntaxEnginePort {
    /// 创建空语法引擎。
    package init() { }

    /// 无已知语言。
    package func language(named _: String) async -> String? { nil }

    /// 不自动识别语言。
    package func detectLanguage(in _: String) async -> String? { nil }

    /// 不产生语法片段。
    package func highlight(_: String, as _: String) async -> [[SyntaxSpan]]? { nil }
}
