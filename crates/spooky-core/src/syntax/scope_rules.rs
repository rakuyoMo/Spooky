//! 按前缀匹配顺序排列的 TextMate / Sublime 静态作用域映射规则表。

use super::style::SyntaxStyle;

/// 单条前缀映射规则类型别名。
pub(crate) type ScopeRule = (&'static [&'static str], SyntaxStyle);

/// 文档标签与注释规则（文档标签需先于常规 `comment.*` 与 `meta.tag*` 匹配）。
const DOC_AND_COMMENT_RULES: &[ScopeRule] = &[
    (
        &[
            "keyword.other.documentation",
            "storage.type.class.jsdoc",
            "entity.name.tag.documentation",
            "comment.keyword",
            "meta.tag.jsdoc",
            "punctuation.definition.block.tag.jsdoc",
        ],
        SyntaxStyle::DocTag,
    ),
    (
        &["comment", "punctuation.definition.comment"],
        SyntaxStyle::Comment,
    ),
];

/// 字符串插值、正则与链接规则。
const STRING_DECORATION_RULES: &[ScopeRule] = &[
    (
        &[
            "punctuation.section.interpolation",
            "punctuation.definition.interpolation",
            "punctuation.section.embedded",
            "punctuation.definition.template-expression",
            "support.punctuation.expression",
        ],
        SyntaxStyle::Interpolation,
    ),
    (&["string.regexp"], SyntaxStyle::Regexp),
    (
        &["string.other.link", "markup.underline.link"],
        SyntaxStyle::Url,
    ),
];

/// 预处理、注解与装饰器规则（需早于 `storage.modifier*` 与 `entity.name.function*`）。
const PREPROCESSOR_RULES: &[ScopeRule] = &[(
    &[
        "meta.preprocessor",
        "meta.annotation",
        "variable.annotation",
        "storage.modifier.attribute",
        "entity.name.function.decorator",
        "entity.name.function.preprocessor",
        "punctuation.definition.annotation",
        "punctuation.definition.directive",
        "punctuation.definition.preprocessor",
        "keyword.control.directive",
        "keyword.preprocessor",
    ],
    SyntaxStyle::Preprocessor,
)];

/// CSS、XML、HTML 与 INI 键名标签规则。
const MARKUP_TAG_AND_CSS_RULES: &[ScopeRule] = &[
    (
        &[
            "entity.name.tag.css",
            "entity.other.attribute-name.pseudo-class",
            "entity.other.attribute-name.pseudo-element",
            "entity.other.pseudo-class",
            "entity.other.pseudo-element",
        ],
        SyntaxStyle::CssTagSelector,
    ),
    (
        &[
            "entity.other.attribute-name.class.css",
            "entity.other.attribute-name.id.css",
            "entity.other.attribute-name.attribute.css",
            "meta.attribute-selector.css",
        ],
        SyntaxStyle::CssSelector,
    ),
    (&["entity.name.tag.yaml"], SyntaxStyle::Type),
    (&["entity.name.tag"], SyntaxStyle::TagName),
    (
        &[
            "entity.other.attribute-name",
            "keyword.other.definition.ini",
            "keyword.name.ini",
            "support.type.property-name",
        ],
        SyntaxStyle::AttributeName,
    ),
];

/// Markdown、文档与 Diff 规则（`meta.tag.section.ini` 优先归为 `Heading`）。
const DOCUMENT_AND_DIFF_RULES: &[ScopeRule] = &[
    (
        &[
            "markup.heading",
            "entity.name.section",
            "entity.section",
            "meta.tag.section",
            "punctuation.definition.heading",
        ],
        SyntaxStyle::Heading,
    ),
    (
        &["meta.tag", "punctuation.definition.tag"],
        SyntaxStyle::XmlTag,
    ),
    (
        &[
            "punctuation.definition.list_item",
            "markup.list.numbered.bullet",
            "markup.list.unnumbered.bullet",
        ],
        SyntaxStyle::Delimiter,
    ),
    (
        &["markup.italic", "punctuation.definition.italic"],
        SyntaxStyle::Emphasized,
    ),
    (
        &["markup.bold", "punctuation.definition.bold"],
        SyntaxStyle::StronglyEmphasized,
    ),
    (
        &[
            "markup.raw",
            "markup.inline.raw",
            "markup.fenced_code",
            "punctuation.definition.raw",
        ],
        SyntaxStyle::CodeBlock,
    ),
    (
        &["markup.quote", "punctuation.definition.blockquote"],
        SyntaxStyle::Quote,
    ),
    (&["markup.inserted"], SyntaxStyle::Addition),
    (&["markup.deleted"], SyntaxStyle::Deletion),
];

/// 关键字、声明词与运算符规则。
const KEYWORD_AND_OPERATOR_RULES: &[ScopeRule] = &[
    (
        &[
            "storage.modifier",
            "storage.type.keyword",
            "storage.type.function",
            "storage.type.method",
            "storage.type.class",
            "storage.type.struct",
            "storage.type.enum",
            "storage.type.interface",
            "storage.type.protocol",
            "storage.type.trait",
            "storage.type.extension",
            "storage.type.impl",
            "storage.type.type",
            "storage.type.var",
            "storage.type.val",
            "storage.type.let",
            "storage.type.def",
            "storage.type.module",
            "storage.type.namespace",
            "storage.type.package",
            "storage.type.import",
            "storage.type.export",
            "storage.type.template",
            "storage.type.operator",
            "storage.type.property",
            "storage.type.swift",
            "storage.type.js",
            "storage.type.ts",
        ],
        SyntaxStyle::Keyword,
    ),
    (&["storage.type"], SyntaxStyle::Type),
    (
        &[
            "keyword.operator.word",
            "keyword.operator.logical.python",
            "keyword.operator.new",
            "keyword.operator.expression",
            "keyword.operator.cast",
            "keyword.operator.sizeof",
            "keyword.operator.alignof",
            "keyword.operator.instanceof",
            "keyword.operator.typeof",
            "keyword.operator.delete",
            "keyword.operator.void",
            "keyword.operator.in",
            "keyword.operator.is",
            "keyword.operator.as",
        ],
        SyntaxStyle::Keyword,
    ),
    (&["keyword.other.unit"], SyntaxStyle::Number),
    (&["keyword.literal"], SyntaxStyle::Literal),
    (&["keyword.operator"], SyntaxStyle::Operator),
    (&["keyword", "variable.language"], SyntaxStyle::Keyword),
];

/// 常量、数字、符号、内置函数与支持类型规则。
const CONSTANT_AND_BUILTIN_RULES: &[ScopeRule] = &[
    (&["constant.numeric"], SyntaxStyle::Number),
    (&["constant.language"], SyntaxStyle::Literal),
    (
        &[
            "constant.other.symbol",
            "constant.character.entity",
            "constant.other.placeholder",
            "entity.name.symbol",
        ],
        SyntaxStyle::Symbol,
    ),
    (&["constant.character"], SyntaxStyle::String),
    (&["support.type", "support.class"], SyntaxStyle::Type),
    (&["support.function.magic"], SyntaxStyle::Function),
    (
        &[
            "support.constant",
            "support.function",
            "support.variable",
            "support.macro",
        ],
        SyntaxStyle::BuiltIn,
    ),
];

/// 函数、类名、参数与变量规则。
const SYMBOL_AND_VARIABLE_RULES: &[ScopeRule] = &[
    (
        &[
            "entity.name.function",
            "entity.type.function",
            "variable.function",
        ],
        SyntaxStyle::Function,
    ),
    (
        &[
            "entity.name.class",
            "entity.name.struct",
            "entity.name.enum",
            "entity.name.trait",
            "entity.name.interface",
            "entity.name.impl",
            "entity.name.union",
            "entity.name.module",
            "entity.name.namespace",
            "entity.name.type",
            "entity.other.inherited-class",
        ],
        SyntaxStyle::ClassName,
    ),
    (&["variable.parameter"], SyntaxStyle::Parameter),
    (
        &["variable.other", "variable.readwrite", "variable.member"],
        SyntaxStyle::Identifier,
    ),
];

/// 标点符号规则。
const PUNCTUATION_RULES: &[ScopeRule] = &[(
    &[
        "punctuation.separator",
        "punctuation.terminator",
        "punctuation.accessor",
        "punctuation.section.brackets",
        "punctuation.section.parens",
        "punctuation.section.braces",
        "punctuation.section.block",
        "punctuation.section.group",
        "punctuation.section.arguments",
        "punctuation.section.parameters",
        "punctuation.section.mapping",
        "punctuation.section.sequence",
    ],
    SyntaxStyle::Punctuation,
)];

/// 按优先级顺序排列的全部静态作用域规则分组。
pub(crate) const SCOPE_RULE_GROUPS: &[&[ScopeRule]] = &[
    DOC_AND_COMMENT_RULES,
    STRING_DECORATION_RULES,
    PREPROCESSOR_RULES,
    MARKUP_TAG_AND_CSS_RULES,
    DOCUMENT_AND_DIFF_RULES,
    KEYWORD_AND_OPERATOR_RULES,
    CONSTANT_AND_BUILTIN_RULES,
    SYMBOL_AND_VARIABLE_RULES,
    PUNCTUATION_RULES,
];
