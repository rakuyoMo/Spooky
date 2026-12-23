//! 纯 Rust 实现的 GitHub / GitLab Flavored Markdown 与安全 HTML 解析器。

pub mod ast;
mod block;
pub mod emoji;
pub mod html;
mod inline;
pub mod math;

#[cfg(test)]
mod tests;

pub use ast::{
    MarkdownAlertKind, MarkdownAlignment, MarkdownBlock, MarkdownContext, MarkdownDefinitionItem,
    MarkdownDocument, MarkdownFootnote, MarkdownInline, MarkdownListItem, MarkdownTocEntry,
};

use block::{
    ParseState, extract_definitions, normalize_line_endings, parse_blocks_with_state,
    populate_toc_blocks, resolve_referenced_footnotes,
};

/// 将 Markdown 文本解析为结构化 `MarkdownDocument` 抽象语法树。
pub fn parse_markdown(text: &str, context: Option<&MarkdownContext>) -> MarkdownDocument {
    if text.is_empty() {
        return MarkdownDocument::default();
    }

    let normalized = normalize_line_endings(text);
    let (body, link_defs, footnote_defs) = extract_definitions(&normalized);
    let mut state = ParseState::new(context, link_defs, footnote_defs);
    let mut blocks = parse_blocks_with_state(&body, &mut state);
    let footnotes = resolve_referenced_footnotes(&mut state);

    populate_toc_blocks(&mut blocks);

    MarkdownDocument { blocks, footnotes }
}

/// 解析 Markdown 文本并序列化为 camelCase JSON 字符串，供 FFI 与跨语言解码使用。
pub fn parse_markdown_json(text: &str, context: Option<&MarkdownContext>) -> String {
    let doc = parse_markdown(text, context);

    serde_json::to_string(&doc).unwrap_or_else(|_| "{\"blocks\":[],\"footnotes\":[]}".to_owned())
}
