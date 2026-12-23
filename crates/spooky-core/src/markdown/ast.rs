//! GitHub / GitLab Flavored Markdown 解析器的核心 AST 与上下文模型。

use serde::{Deserialize, Serialize};

/// Markdown 解析上下文，用于平台感知自动链接与相对资源路径补全。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownContext {
    /// 托管服务类型：`"github"` 或 `"gitlab"`；无上下文时可为 `None`。
    pub service: Option<String>,

    /// 实例网页根地址，如 `"https://github.com"` 或 `"https://gitlab.example.com"`。
    pub base_url: Option<String>,

    /// 目标项目路径，如 `"owner/repo"` 或 `"group/subgroup/project"`。
    pub project: Option<String>,
}

/// 顶层 Markdown 解析文档结构。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownDocument {
    /// 文档顶层块级节点列表。
    pub blocks: Vec<MarkdownBlock>,

    /// 文档中引用的脚注定义列表，按首次引用编号升序排列。
    pub footnotes: Vec<MarkdownFootnote>,
}

/// 单条脚注定义及其内部块级内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownFootnote {
    /// 脚注原始标识（不含 `^`）。
    pub label: String,

    /// 按首次引用顺序分配的 1-based 编号。
    pub number: u32,

    /// 脚注内部块级节点列表。
    pub blocks: Vec<MarkdownBlock>,
}

/// 表格列、段落或图片的对齐方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MarkdownAlignment {
    /// 左对齐。
    Left,

    /// 居中对齐。
    Center,

    /// 右对齐。
    Right,

    /// 未显式指定对齐。
    None,
}

/// GFM Alert 提示框类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MarkdownAlertKind {
    /// 普通提示（`[!NOTE]`）。
    Note,

    /// 技巧建议（`[!TIP]`）。
    Tip,

    /// 重要说明（`[!IMPORTANT]`）。
    Important,

    /// 警告信息（`[!WARNING]`）。
    Warning,

    /// 危险警示（`[!CAUTION]`）。
    Caution,
}

/// 列表中的单个条目，支持任务列表勾选状态与任意嵌套块级节点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownListItem {
    /// 任务列表勾选状态；普通列表项为 `None`。
    pub checked: Option<bool>,

    /// 条目内部的块级节点列表。
    pub blocks: Vec<MarkdownBlock>,
}

/// HTML 定义列表（`<dl>`）中的单组术语与定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownDefinitionItem {
    /// 定义术语行内节点列表（`<dt>`）。
    pub term: Vec<MarkdownInline>,

    /// 对应的定义描述块级列表（一个或多个 `<dd>`）。
    pub definitions: Vec<Vec<MarkdownBlock>>,
}

/// 目录（`[[_TOC_]]` / `[TOC]`）中的单个标题索引项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownTocEntry {
    /// 标题层级（1–6）。
    pub level: u8,

    /// 标题纯文本内容。
    pub text: String,

    /// 自动生成的标题锚点标识。
    pub id: String,
}

/// Markdown 块级抽象语法树节点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum MarkdownBlock {
    /// 标题块（ATX、Setext 与 `<h1>`–`<h6>`）。
    Heading {
        /// 标题层级（1–6）。
        level: u8,

        /// 自动生成的锚点标识。
        id: String,

        /// 标题行内内容。
        content: Vec<MarkdownInline>,
    },

    /// 段落块（含可选文本对齐方式）。
    Paragraph {
        /// 可选对齐方式（来自 `<p align="...">` / `<div align="...">`）。
        align: Option<MarkdownAlignment>,

        /// 段落行内内容。
        content: Vec<MarkdownInline>,
    },

    /// 代码块（围栏代码块、缩进代码块与 `<pre><code>`）。
    CodeBlock {
        /// 可选语言标识。
        language: Option<String>,

        /// 原始代码文本。
        code: String,
    },

    /// 引用块（`>`、`>>> ... >>>` 与 `<blockquote>`）。
    BlockQuote {
        /// 内部嵌套块级节点。
        blocks: Vec<MarkdownBlock>,
    },

    /// GFM 提示框（`> [!NOTE]` 等五种类型）。
    Alert {
        /// 提示框类别。
        kind: MarkdownAlertKind,

        /// 内部嵌套块级节点。
        blocks: Vec<MarkdownBlock>,
    },

    /// 有序或无序列表块。
    List {
        /// 是否为有序列表。
        ordered: bool,

        /// 有序列表起始编号（无序列表固定为 `1`）。
        start: u32,

        /// 列表条目列表。
        items: Vec<MarkdownListItem>,
    },

    /// 表格块（GFM 管道表格与 HTML `<table>`）。
    Table {
        /// 各列对齐方式。
        alignments: Vec<MarkdownAlignment>,

        /// 表头各单元格行内内容。
        headers: Vec<Vec<MarkdownInline>>,

        /// 表体各行各单元格行内内容。
        rows: Vec<Vec<Vec<MarkdownInline>>>,
    },

    /// 水平分割线（`---`、`***`、`___` 与 `<hr>`）。
    ThematicBreak,

    /// 可折叠详情块（`<details [open]><summary>...</summary>...</details>`）。
    Details {
        /// 摘要行内内容。
        summary: Vec<MarkdownInline>,

        /// 折叠体内部的块级节点。
        blocks: Vec<MarkdownBlock>,

        /// 是否默认展开。
        is_open: bool,
    },

    /// 块级数学公式（`$$...$$` 与 ```` ```math ```` / ```` ```latex ````）。
    MathBlock {
        /// 原始 LaTeX 公式文本。
        latex: String,

        /// 美化后的 Unicode 展示文本。
        rendered: String,
    },

    /// 独立块级图片（含可选外链与对齐方式）。
    Image {
        /// 解析并安全校验后的图片地址。
        url: String,

        /// 替代文本。
        alt: String,

        /// 可选悬停标题。
        title: Option<String>,

        /// 可选显式宽度（像素）。
        width: Option<u32>,

        /// 可选显式高度（像素）。
        height: Option<u32>,

        /// 可选外层包裹的超链接目标地址。
        link_url: Option<String>,

        /// 可选对齐方式。
        align: Option<MarkdownAlignment>,
    },

    /// HTML 定义列表块（`<dl><dt><dd>`）。
    DefinitionList {
        /// 定义条目列表。
        items: Vec<MarkdownDefinitionItem>,
    },

    /// 自动目录块（GitLab `[[_TOC_]]` 与 `[TOC]`）。
    Toc {
        /// 文档全部标题的汇总条目。
        entries: Vec<MarkdownTocEntry>,
    },
}

/// Markdown 行内抽象语法树节点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum MarkdownInline {
    /// 普通文本片段。
    Text {
        /// 文本内容。
        value: String,
    },

    /// 软换行（单个换行符）。
    SoftBreak,

    /// 硬换行（行尾双空格、`\` 换行或 `<br>`）。
    HardBreak,

    /// 行内代码（支持色值芯片提取）。
    Code {
        /// 代码字面文本。
        value: String,

        /// 若内容为合法颜色表达，则为归一化后的小写 `#rrggbb` 或 `#rrggbbaa`。
        color_hex: Option<String>,
    },

    /// 斜体强调（`*...*`、`_..._`、`<em>`、`<i>`）。
    Emphasis {
        /// 内部行内节点。
        content: Vec<MarkdownInline>,
    },

    /// 粗体强调（`**...**`、`__...__`、`<strong>`、`<b>`）。
    Strong {
        /// 内部行内节点。
        content: Vec<MarkdownInline>,
    },

    /// 删除线（`~~...~~`、`<s>`、`<del>`、`<strike>`）。
    Strikethrough {
        /// 内部行内节点。
        content: Vec<MarkdownInline>,
    },

    /// 下划线（`<u>`、`<ins>`）。
    Underline {
        /// 内部行内节点。
        content: Vec<MarkdownInline>,
    },

    /// 高亮文本（`<mark>`）。
    Highlight {
        /// 内部行内节点。
        content: Vec<MarkdownInline>,
    },

    /// 上标（`^...^`、`<sup>`）。
    Superscript {
        /// 内部行内节点。
        content: Vec<MarkdownInline>,
    },

    /// 下标（`~...~`、`<sub>`）。
    Subscript {
        /// 内部行内节点。
        content: Vec<MarkdownInline>,
    },

    /// 键盘按键（`<kbd>`）。
    Keyboard {
        /// 按键显示文本。
        value: String,
    },

    /// 行内数学公式（`$...$` 与 `` $`...`$ ``）。
    Math {
        /// 原始 LaTeX 公式文本。
        latex: String,

        /// 美化后的 Unicode 展示文本。
        rendered: String,
    },

    /// 超链接（含自动链接与上下文平台引用）。
    Link {
        /// 解析并安全校验后的目标地址。
        url: String,

        /// 可选悬停标题。
        title: Option<String>,

        /// 链接显示内容。
        content: Vec<MarkdownInline>,
    },

    /// 行内图片或徽章。
    Image {
        /// 解析并安全校验后的图片地址。
        url: String,

        /// 替代文本。
        alt: String,

        /// 可选悬停标题。
        title: Option<String>,

        /// 可选显式宽度（像素）。
        width: Option<u32>,

        /// 可选显式高度（像素）。
        height: Option<u32>,
    },

    /// 脚注引用标记（`[^id]`）。
    FootnoteReference {
        /// 脚注原始标识。
        label: String,

        /// 分配的 1-based 编号。
        number: u32,
    },
}
