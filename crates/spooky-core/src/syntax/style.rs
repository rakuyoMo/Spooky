//! 语法着色语义样式与行内片段表示，定义主题中的 33 种颜色键。

use super::scopes;
use syntect::parsing::ScopeStack;

/// 语法片段的语义类别，对应主题中的 33 种颜色键；`0` 保留给无类别正文。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SyntaxStyle {
    /// 关键字，以及 `this`、`self` 这类语言自带的变量。
    Keyword = 1,

    /// 类型名，如 `Int`、`bool`。
    Type = 2,

    /// 内置函数、对象与命令，如 `print`、`console`。
    BuiltIn = 3,

    /// `true`、`false`、`null` 这类字面量。
    Literal = 4,

    /// 变量与标识符。
    Identifier = 5,

    /// 函数或方法参数。
    Parameter = 6,

    /// 类、结构体、枚举、协议与接口名称。
    ClassName = 7,

    /// 函数名与方法调用名称。
    Function = 8,

    /// 数字字面量与紧随其后的单位。
    Number = 9,

    /// 字符串与字符字面量。
    String = 10,

    /// 字符串插值标记与插值内表达式标识符。
    Interpolation = 11,

    /// 正则表达式字面量。
    Regexp = 12,

    /// 符号字面量、字符实体与占位符。
    Symbol = 13,

    /// 运算符。
    Operator = 14,

    /// 标点与分隔符。
    Punctuation = 15,

    /// 注释。
    Comment = 16,

    /// 文档注释标签，如 `@param`。
    DocTag = 17,

    /// 预处理指令、注解、属性与装饰器。
    Preprocessor = 18,

    /// 标记语言标签整体边界。
    XmlTag = 19,

    /// 标签名称。
    TagName = 20,

    /// 属性名、样式表属性与配置键名。
    AttributeName = 21,

    /// XML 与 HTML 标签中的属性值。
    AttributeValue = 22,

    /// 样式表的类、ID 与属性选择器。
    CssSelector = 23,

    /// 样式表的标签选择器、伪类与伪元素。
    CssTagSelector = 24,

    /// 文档或配置节标题。
    Heading = 25,

    /// 列表项前缀标记。
    Delimiter = 26,

    /// 斜体强调。
    Emphasized = 27,

    /// 粗体强调。
    StronglyEmphasized = 28,

    /// 行内代码与代码块。
    CodeBlock = 29,

    /// 链接地址。
    Url = 30,

    /// 引用块。
    Quote = 31,

    /// 补丁文件的新增行。
    Addition = 32,

    /// 补丁文件的删除行。
    Deletion = 33,
}

impl SyntaxStyle {
    /// 全部 33 种语义样式，按标签值 `1..=33` 顺序排列。
    pub const ALL: [Self; 33] = [
        Self::Keyword,
        Self::Type,
        Self::BuiltIn,
        Self::Literal,
        Self::Identifier,
        Self::Parameter,
        Self::ClassName,
        Self::Function,
        Self::Number,
        Self::String,
        Self::Interpolation,
        Self::Regexp,
        Self::Symbol,
        Self::Operator,
        Self::Punctuation,
        Self::Comment,
        Self::DocTag,
        Self::Preprocessor,
        Self::XmlTag,
        Self::TagName,
        Self::AttributeName,
        Self::AttributeValue,
        Self::CssSelector,
        Self::CssTagSelector,
        Self::Heading,
        Self::Delimiter,
        Self::Emphasized,
        Self::StronglyEmphasized,
        Self::CodeBlock,
        Self::Url,
        Self::Quote,
        Self::Addition,
        Self::Deletion,
    ];

    /// 转换为紧凑缓冲区中的 `u8` 标签值（`1..=33`）。
    #[inline]
    pub const fn to_tag(self) -> u8 {
        self as u8
    }

    /// 从缓冲区中的 `u8` 标签值还原语义样式；`0` 或越界值返回 `None`。
    #[inline]
    pub const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1..=33 => Some(Self::ALL[(tag - 1) as usize]),
            _ => None,
        }
    }

    /// 返回对应的主题颜色键名。
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Keyword => "keyword",
            Self::Type => "type",
            Self::BuiltIn => "builtIn",
            Self::Literal => "literal",
            Self::Identifier => "identifier",
            Self::Parameter => "parameter",
            Self::ClassName => "className",
            Self::Function => "function",
            Self::Number => "number",
            Self::String => "string",
            Self::Interpolation => "interpolation",
            Self::Regexp => "regexp",
            Self::Symbol => "symbol",
            Self::Operator => "operator",
            Self::Punctuation => "punctuation",
            Self::Comment => "comment",
            Self::DocTag => "docTag",
            Self::Preprocessor => "preprocessor",
            Self::XmlTag => "xmlTag",
            Self::TagName => "tagName",
            Self::AttributeName => "attributeName",
            Self::AttributeValue => "attributeValue",
            Self::CssSelector => "cssSelector",
            Self::CssTagSelector => "cssTagSelector",
            Self::Heading => "heading",
            Self::Delimiter => "delimiter",
            Self::Emphasized => "emphasized",
            Self::StronglyEmphasized => "stronglyEmphasized",
            Self::CodeBlock => "codeBlock",
            Self::Url => "url",
            Self::Quote => "quote",
            Self::Addition => "addition",
            Self::Deletion => "deletion",
        }
    }
}

/// 单行中连续的一段同类文字，长度按 UTF-16 码元计数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SyntaxSpan {
    /// 片段占用的 UTF-16 码元长度。
    pub length: u32,

    /// 语义类别；`None` 表示普通正文色。
    pub style: Option<SyntaxStyle>,
}

/// 自外向内解析 `ScopeStack`，返回该栈顶 token 的最终语义样式。
pub fn classify_scope_stack(stack: &ScopeStack) -> Option<SyntaxStyle> {
    scopes::classify_scope_stack(stack)
}
