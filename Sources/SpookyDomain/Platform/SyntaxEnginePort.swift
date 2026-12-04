// MARK: - SyntaxStyle

/// 语法片段的类别，原始值即主题里的颜色键。
public enum SyntaxStyle: String, Sendable, Equatable, Hashable, Codable {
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

    /// highlight.js 记号类别对应的颜色，键是去掉 `hljs-` 前缀后的类名，分层类名保留原样。
    ///
    /// 表里没有的类别（如属性访问、字符串里的转义）沿用外层记号的颜色，与样式表的颜色继承一致。
    public static let scopes: [String: Self] = [
        "keyword": .keyword,
        "language_": .keyword,
        "template-tag": .keyword,
        "template-variable": .keyword,

        "type": .type,
        "built_in": .builtIn,
        "literal": .literal,
        "variable": .identifier,
        "params": .parameter,
        "title": .className,
        "function_": .function,

        "number": .number,
        "string": .string,
        "subst": .interpolation,
        "regexp": .regexp,
        "symbol": .symbol,
        "operator": .operator,
        "punctuation": .punctuation,

        "comment": .comment,
        "doctag": .docTag,
        "meta": .preprocessor,

        "tag": .xmlTag,
        "name": .tagName,
        "attr": .attributeName,
        "attribute": .attributeName,

        "selector-attr": .cssSelector,
        "selector-class": .cssSelector,
        "selector-id": .cssSelector,
        "selector-pseudo": .cssTagSelector,
        "selector-tag": .cssTagSelector,

        "section": .heading,
        "bullet": .delimiter,
        "emphasis": .emphasized,
        "strong": .stronglyEmphasized,
        "code": .codeBlock,
        "formula": .codeBlock,
        "link": .url,
        "quote": .quote,
        "addition": .addition,
        "deletion": .deletion,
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
