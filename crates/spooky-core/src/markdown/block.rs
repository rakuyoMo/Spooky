//! 块级 Markdown 解析、引用/脚注预扫描、目录汇总与锚点生成。

use std::collections::HashMap;

use super::ast::{
    MarkdownAlertKind, MarkdownAlignment, MarkdownBlock, MarkdownContext, MarkdownFootnote,
    MarkdownInline, MarkdownListItem, MarkdownTocEntry,
};
use super::html::{sanitize_url, try_parse_html_block};
use super::inline::{inlines_plain_text, normalize_reference_label, parse_inlines_with_state};
use super::math::render_latex_math;

/// 最大块级递归嵌套深度，防止极端恶意输入栈溢出。
const MAX_BLOCK_DEPTH: usize = 32;

/// 预扫描收集到的链接引用定义。
#[derive(Debug, Clone)]
pub struct LinkDefinition {
    /// 安全校验后的目标 URL。
    pub url: String,

    /// 可选悬停标题。
    pub title: Option<String>,
}

/// 预扫描收集到的脚注定义条目。
#[derive(Debug, Clone)]
pub struct FootnoteDefinition {
    /// 原始大小写保留标识。
    pub label: String,

    /// 脚注原始文本体。
    pub raw_body: String,

    /// 按首次引用分配的 1-based 编号。
    pub number: Option<u32>,
}

/// 解析过程共享的上下文与符号表状态。
pub struct ParseState<'a> {
    /// 平台上下文（GitHub / GitLab）。
    pub context: Option<&'a MarkdownContext>,

    /// 规范化标识映射的链接引用定义表。
    pub link_defs: HashMap<String, LinkDefinition>,

    /// 规范化标识映射的脚注定义表。
    pub footnotes: HashMap<String, FootnoteDefinition>,

    /// 按首次引用顺序记录的脚注规范化标识列表。
    pub footnote_order: Vec<String>,

    /// 标题锚点去重计数表。
    pub heading_slug_counts: HashMap<String, usize>,

    /// 当前块级递归深度。
    pub depth: usize,
}

impl<'a> ParseState<'a> {
    /// 创建新的解析状态。
    pub fn new(
        context: Option<&'a MarkdownContext>,
        link_defs: HashMap<String, LinkDefinition>,
        footnotes: HashMap<String, FootnoteDefinition>,
    ) -> Self {
        Self {
            context,
            link_defs,
            footnotes,
            footnote_order: Vec::new(),
            heading_slug_counts: HashMap::new(),
            depth: 0,
        }
    }

    /// 引用脚注并返回其原始标识与 1-based 编号；若无对应定义则返回 `None`。
    pub fn reference_footnote(&mut self, normalized_label: &str) -> Option<(String, u32)> {
        let entry = self.footnotes.get_mut(normalized_label)?;

        if let Some(num) = entry.number {
            return Some((entry.label.clone(), num));
        }

        let next_num = (self.footnote_order.len() as u32) + 1;

        entry.number = Some(next_num);
        self.footnote_order.push(normalized_label.to_owned());
        Some((entry.label.clone(), next_num))
    }

    /// 为标题分配全局唯一的 slug `id`。
    pub fn allocate_heading_id(
        &mut self,
        explicit_id: Option<&str>,
        content: &[MarkdownInline],
    ) -> String {
        let base = if let Some(raw_id) = explicit_id.filter(|s| !s.trim().is_empty()) {
            slugify_heading(raw_id)
        } else {
            slugify_heading(&inlines_plain_text(content))
        };

        let count = self.heading_slug_counts.entry(base.clone()).or_insert(0);
        let id = if *count == 0 {
            base
        } else {
            format!("{base}-{}", *count)
        };

        *count += 1;
        id
    }
}

/// 按 GitHub / GitLab 规则将标题纯文本转为锚点 slug。
pub fn slugify_heading(text: &str) -> String {
    let mut slug = String::with_capacity(text.len());

    for ch in text.trim().chars() {
        if ch.is_whitespace() || ch == '-' {
            slug.push('-');
        } else if ch == '_' || ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                slug.push(lower);
            }
        }
    }

    let trimmed = slug.trim_matches('-');

    if trimmed.is_empty() {
        "section".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 将换行符统一规范化为 `\n`。
pub fn normalize_line_endings(input: &str) -> String {
    if !input.contains('\r') {
        return input.to_owned();
    }

    input.replace("\r\n", "\n").replace('\r', "\n")
}

/// 预扫描文档中的链接引用定义 `[label]: url` 与脚注定义 `[^id]: ...`（忽略代码块内部）。
pub fn extract_definitions(
    input: &str,
) -> (
    String,
    HashMap<String, LinkDefinition>,
    HashMap<String, FootnoteDefinition>,
) {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut consumed = vec![false; lines.len()];
    let mut link_defs: HashMap<String, LinkDefinition> = HashMap::new();
    let mut footnotes: HashMap<String, FootnoteDefinition> = HashMap::new();
    let mut idx = 0;

    while idx < lines.len() {
        let line = lines[idx];

        // 跳过围栏代码块，避免误提取代码中的示例定义
        if let Some((fence_ch, fence_len, _)) = parse_fence_open(line) {
            idx += 1;

            while idx < lines.len() && !is_fence_close(lines[idx], fence_ch, fence_len) {
                idx += 1;
            }

            if idx < lines.len() {
                idx += 1;
            }

            continue;
        }

        // 跳过 `$$` 数学公式块与 `>>>` 多行引用边界外的代码块
        if is_math_fence_open(line) {
            idx += 1;

            while idx < lines.len() && !is_math_fence_close(lines[idx]) {
                idx += 1;
            }

            if idx < lines.len() {
                idx += 1;
            }

            continue;
        }

        // 尝试解析脚注定义 `[^label]: ...`
        if let Some((raw_label, first_body)) = parse_footnote_def_start(line) {
            consumed[idx] = true;

            let mut body_lines = vec![first_body];
            let mut scan = idx + 1;

            while scan < lines.len() {
                let next_line = lines[scan];

                if next_line.trim().is_empty() {
                    // 空行后若紧跟缩进续行，则归入多段落脚注体
                    let mut lookahead = scan + 1;

                    while lookahead < lines.len() && lines[lookahead].trim().is_empty() {
                        lookahead += 1;
                    }

                    if lookahead < lines.len() && has_continuation_indent(lines[lookahead]) {
                        for item in consumed.iter_mut().take(lookahead).skip(scan) {
                            *item = true;
                            body_lines.push(String::new());
                        }

                        scan = lookahead;
                        continue;
                    }

                    break;
                }

                if has_continuation_indent(next_line) {
                    consumed[scan] = true;
                    body_lines.push(strip_up_to_columns(next_line, 4).to_owned());
                    scan += 1;
                } else {
                    break;
                }
            }

            let key = normalize_reference_label(&raw_label);

            footnotes.entry(key).or_insert_with(|| FootnoteDefinition {
                label: raw_label,
                raw_body: body_lines.join("\n"),
                number: None,
            });

            idx = scan;
            continue;
        }

        // 尝试解析链接引用定义 `[label]: url "title"`
        if let Some((key, def, lines_used)) = try_parse_link_definition(&lines[idx..]) {
            for item in consumed.iter_mut().skip(idx).take(lines_used) {
                *item = true;
            }

            link_defs.entry(key).or_insert(def);
            idx += lines_used;
            continue;
        }

        idx += 1;
    }

    let mut remaining = String::with_capacity(input.len());

    for (line_idx, line) in lines.iter().enumerate() {
        if !consumed[line_idx] {
            if !remaining.is_empty() {
                remaining.push('\n');
            }

            remaining.push_str(line);
        }
    }

    (remaining, link_defs, footnotes)
}

/// 解析多行引用与代码块外的块级 Markdown 内容。
pub fn parse_blocks_with_state(input: &str, state: &mut ParseState<'_>) -> Vec<MarkdownBlock> {
    if input.trim().is_empty() || state.depth >= MAX_BLOCK_DEPTH {
        return Vec::new();
    }

    state.depth += 1;

    let mut blocks = Vec::new();
    let mut pos = 0;

    while pos < input.len() {
        let rest = &input[pos..];
        let (line, line_step) = next_line(rest);

        // 1. 跳过空行
        if line.trim().is_empty() {
            pos += line_step;
            continue;
        }

        // 2. HTML 块级元素与危险标签过滤
        if let Some((mut html_blocks, consumed)) = try_parse_html_block(rest, state) {
            blocks.append(&mut html_blocks);
            pos += consumed;

            // 若标签结束于行内尾部空白前，跳过该行剩余空白与换行
            if pos < input.len() {
                let tail = &input[pos..];
                let ws_len = tail
                    .bytes()
                    .take_while(|&b| b == b' ' || b == b'\t')
                    .count();

                if tail.as_bytes().get(ws_len) == Some(&b'\n') {
                    pos += ws_len + 1;
                }
            }

            continue;
        }

        // 3. 围栏代码块（```` ``` ```` / `~~~`，识别 `math` / `latex` 语言为公式块）
        if let Some((fence_ch, fence_len, open_indent, info_str)) = parse_fence_open_with_info(line)
        {
            let (block, consumed) =
                parse_fenced_code_block(rest, fence_ch, fence_len, open_indent, &info_str);

            blocks.push(block);
            pos += consumed;
            continue;
        }

        // 4. `$$` 块级数学公式
        if let Some((block, consumed)) = try_parse_math_block(rest) {
            blocks.push(block);
            pos += consumed;
            continue;
        }

        // 5. ATX 标题（`#`–`######`）
        if let Some((level, heading_text)) = parse_atx_heading_line(line) {
            let content = parse_inlines_with_state(&heading_text, state);
            let id = state.allocate_heading_id(None, &content);

            blocks.push(MarkdownBlock::Heading { level, id, content });
            pos += line_step;
            continue;
        }

        // 6. GitLab `[[_TOC_]]` 与 `[TOC]`
        if is_toc_marker(line) {
            blocks.push(MarkdownBlock::Toc {
                entries: Vec::new(),
            });
            pos += line_step;
            continue;
        }

        // 7. 水平分割线（`---`、`***`、`___`）
        if is_thematic_break(line) {
            blocks.push(MarkdownBlock::ThematicBreak);
            pos += line_step;
            continue;
        }

        // 8. GitLab 多行引用块（`>>> ... >>>`）
        if is_gitlab_multiline_quote_fence(line) {
            let (block, consumed) = parse_gitlab_multiline_quote(rest, state);

            blocks.push(block);
            pos += consumed;
            continue;
        }

        // 9. 标准引用块（`>`）与 GFM Alerts（`[!NOTE]` 等）
        if is_blockquote_line(line) {
            let (block, consumed) = parse_blockquote_or_alert(rest, state);

            blocks.push(block);
            pos += consumed;
            continue;
        }

        // 10. 有序/无序列表与 GFM 任务列表
        if parse_list_marker(line).is_some() {
            let (block, consumed) = parse_list_block(rest, state);

            blocks.push(block);
            pos += consumed;
            continue;
        }

        // 11. 4 空格缩进代码块
        if has_code_indent(line) {
            let (block, consumed) = parse_indented_code_block(rest);

            blocks.push(block);
            pos += consumed;
            continue;
        }

        // 12. GFM 管道表格
        if let Some((table, consumed)) = try_parse_pipe_table(rest, state) {
            blocks.push(table);
            pos += consumed;
            continue;
        }

        // 13. 段落、Setext 标题与独立图片段落升级
        let (block, consumed) = parse_paragraph_or_setext(rest, state);

        blocks.push(block);
        pos += consumed;
    }

    state.depth -= 1;
    blocks
}

/// 解析被正文中引用到的全部脚注定义（支持脚注内嵌套引用其它脚注）。
pub fn resolve_referenced_footnotes(state: &mut ParseState<'_>) -> Vec<MarkdownFootnote> {
    let mut resolved = Vec::new();
    let mut idx = 0;

    while idx < state.footnote_order.len() {
        let key = state.footnote_order[idx].clone();
        let (label, number, raw_body) = match state.footnotes.get(&key) {
            Some(entry) => (
                entry.label.clone(),
                entry.number.unwrap_or((idx as u32) + 1),
                entry.raw_body.clone(),
            ),

            None => {
                idx += 1;
                continue;
            }
        };

        let blocks = parse_blocks_with_state(&raw_body, state);

        resolved.push(MarkdownFootnote {
            label,
            number,
            blocks,
        });
        idx += 1;
    }

    resolved
}

/// 收集文档全部标题并填充所有 `MarkdownBlock::Toc` 节点。
pub fn populate_toc_blocks(blocks: &mut [MarkdownBlock]) {
    let mut entries = Vec::new();

    collect_toc_entries(blocks, &mut entries);

    if entries.is_empty() {
        return;
    }

    fill_toc_entries(blocks, &entries);
}

/// 递归收集标题条目。
fn collect_toc_entries(blocks: &[MarkdownBlock], out: &mut Vec<MarkdownTocEntry>) {
    for block in blocks {
        match block {
            MarkdownBlock::Heading { level, id, content } => {
                out.push(MarkdownTocEntry {
                    level: *level,
                    text: inlines_plain_text(content),
                    id: id.clone(),
                });
            }

            MarkdownBlock::BlockQuote { blocks: inner }
            | MarkdownBlock::Alert { blocks: inner, .. }
            | MarkdownBlock::Details { blocks: inner, .. } => {
                collect_toc_entries(inner, out);
            }

            MarkdownBlock::List { items, .. } => {
                for item in items {
                    collect_toc_entries(&item.blocks, out);
                }
            }

            MarkdownBlock::DefinitionList { items } => {
                for item in items {
                    for def in &item.definitions {
                        collect_toc_entries(def, out);
                    }
                }
            }

            _ => {}
        }
    }
}

/// 将汇总后的目录条目写入文档所有 `Toc` 块。
fn fill_toc_entries(blocks: &mut [MarkdownBlock], entries: &[MarkdownTocEntry]) {
    for block in blocks {
        match block {
            MarkdownBlock::Toc { entries: target } => {
                *target = entries.to_vec();
            }

            MarkdownBlock::BlockQuote { blocks: inner }
            | MarkdownBlock::Alert { blocks: inner, .. }
            | MarkdownBlock::Details { blocks: inner, .. } => {
                fill_toc_entries(inner, entries);
            }

            MarkdownBlock::List { items, .. } => {
                for item in items {
                    fill_toc_entries(&mut item.blocks, entries);
                }
            }

            MarkdownBlock::DefinitionList { items } => {
                for item in items {
                    for def in &mut item.definitions {
                        fill_toc_entries(def, entries);
                    }
                }
            }

            _ => {}
        }
    }
}

/// 若段落仅包含单张图片或单张带外链的图片，则升级为块级 `MarkdownBlock::Image`。
pub fn collapse_single_image_paragraph(
    align: Option<MarkdownAlignment>,
    content: Vec<MarkdownInline>,
) -> MarkdownBlock {
    let significant: Vec<&MarkdownInline> = content
        .iter()
        .filter(|node| match node {
            MarkdownInline::Text { value } => !value.trim().is_empty(),
            MarkdownInline::SoftBreak => false,
            _ => true,
        })
        .collect();

    if significant.len() == 1 {
        match significant[0] {
            MarkdownInline::Image {
                url,
                alt,
                title,
                width,
                height,
            } => {
                return MarkdownBlock::Image {
                    url: url.clone(),
                    alt: alt.clone(),
                    title: title.clone(),
                    width: *width,
                    height: *height,
                    link_url: None,
                    align,
                };
            }

            MarkdownInline::Link {
                url: link_url,
                content: link_content,
                ..
            } => {
                let inner_sig: Vec<&MarkdownInline> = link_content
                    .iter()
                    .filter(|node| match node {
                        MarkdownInline::Text { value } => !value.trim().is_empty(),
                        MarkdownInline::SoftBreak => false,
                        _ => true,
                    })
                    .collect();

                if inner_sig.len() == 1
                    && let MarkdownInline::Image {
                        url,
                        alt,
                        title,
                        width,
                        height,
                    } = inner_sig[0]
                {
                    return MarkdownBlock::Image {
                        url: url.clone(),
                        alt: alt.clone(),
                        title: title.clone(),
                        width: *width,
                        height: *height,
                        link_url: Some(link_url.clone()),
                        align,
                    };
                }
            }

            _ => {}
        }
    }

    MarkdownBlock::Paragraph { align, content }
}

/// 切分第一行及其在原串中的消费字节长度（含换行符）。
fn next_line(input: &str) -> (&str, usize) {
    if let Some(nl) = input.find('\n') {
        (&input[..nl], nl + 1)
    } else {
        (input, input.len())
    }
}

/// 统计前导缩进空格数，并在 `<= 3` 时返回剥离前缀后的切片。
fn strip_up_to_3_spaces(line: &str) -> Option<(usize, &str)> {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();

    if spaces <= 3 {
        Some((spaces, &line[spaces..]))
    } else {
        None
    }
}

/// 判断是否具备至少 4 列代码缩进（4 空格或 Tab）。
fn has_code_indent(line: &str) -> bool {
    line.starts_with("    ") || line.starts_with('\t')
}

/// 判断是否具备脚注或列表续行缩进（至少 2 空格或 Tab）。
fn has_continuation_indent(line: &str) -> bool {
    line.starts_with("  ") || line.starts_with('\t')
}

/// 从行首剥离至多 `cols` 列空白（Tab 按 4 列对齐展开）。
fn strip_up_to_columns(line: &str, cols: usize) -> &str {
    let bytes = line.as_bytes();
    let mut pos = 0;
    let mut removed = 0;

    while pos < bytes.len() && removed < cols {
        if bytes[pos] == b' ' {
            pos += 1;
            removed += 1;
        } else if bytes[pos] == b'\t' {
            let step = 4 - (removed % 4);

            if removed + step > cols {
                break;
            }

            pos += 1;
            removed += step;
        } else {
            break;
        }
    }

    &line[pos..]
}

/// 解析围栏代码块开启行（仅返回围栏字符、长度与前导缩进）。
fn parse_fence_open(line: &str) -> Option<(char, usize, usize)> {
    let (ch, len, indent, _) = parse_fence_open_with_info(line)?;

    Some((ch, len, indent))
}

/// 解析围栏代码块开启行及 info string。
fn parse_fence_open_with_info(line: &str) -> Option<(char, usize, usize, String)> {
    let (indent, rest) = strip_up_to_3_spaces(line)?;
    let first = rest.chars().next()?;

    if first != '`' && first != '~' {
        return None;
    }

    let len = rest.bytes().take_while(|&b| b == first as u8).count();

    if len < 3 {
        return None;
    }

    let info = rest[len..].trim();

    if first == '`' && info.contains('`') {
        return None;
    }

    Some((first, len, indent, info.to_owned()))
}

/// 判断是否为匹配的围栏代码块闭合行。
fn is_fence_close(line: &str, fence_ch: char, min_len: usize) -> bool {
    let Some((_, rest)) = strip_up_to_3_spaces(line) else {
        return false;
    };

    let len = rest.bytes().take_while(|&b| b == fence_ch as u8).count();

    len >= min_len && rest[len..].trim().is_empty()
}

/// 解析围栏代码块或 ```math / ```latex 数学公式块。
fn parse_fenced_code_block(
    rest: &str,
    fence_ch: char,
    fence_len: usize,
    open_indent: usize,
    info_str: &str,
) -> (MarkdownBlock, usize) {
    let (_, first_step) = next_line(rest);
    let mut pos = first_step;
    let mut code_lines = Vec::new();

    while pos < rest.len() {
        let (line, step) = next_line(&rest[pos..]);

        pos += step;

        if is_fence_close(line, fence_ch, fence_len) {
            break;
        }

        code_lines.push(strip_up_to_columns(line, open_indent));
    }

    let code = code_lines.join("\n");
    let lang = info_str
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(ref lang_name) = lang
        && (lang_name.eq_ignore_ascii_case("math") || lang_name.eq_ignore_ascii_case("latex"))
    {
        return (
            MarkdownBlock::MathBlock {
                rendered: render_latex_math(&code),
                latex: code,
            },
            pos,
        );
    }

    (
        MarkdownBlock::CodeBlock {
            language: lang,
            code,
        },
        pos,
    )
}

/// 判断是否为多行 `$$` 数学块开启行。
fn is_math_fence_open(line: &str) -> bool {
    strip_up_to_3_spaces(line).is_some_and(|(_, r)| r.trim() == "$$")
}

/// 判断是否为多行 `$$` 数学块闭合行。
fn is_math_fence_close(line: &str) -> bool {
    strip_up_to_3_spaces(line).is_some_and(|(_, r)| r.trim() == "$$")
}

/// 解析单行或多行 `$$...$$` 块级数学公式。
fn try_parse_math_block(rest: &str) -> Option<(MarkdownBlock, usize)> {
    let (line, first_step) = next_line(rest);
    let (_, trimmed) = strip_up_to_3_spaces(line)?;

    if !trimmed.starts_with("$$") {
        return None;
    }

    let after_open = &trimmed[2..];

    // 单行 `$$ expr $$`
    if let Some(inner) = after_open.trim_end().strip_suffix("$$")
        && !inner.trim().is_empty()
    {
        let latex = inner.trim().to_owned();

        return Some((
            MarkdownBlock::MathBlock {
                rendered: render_latex_math(&latex),
                latex,
            },
            first_step,
        ));
    }

    if !after_open.trim().is_empty() {
        return None;
    }

    let mut pos = first_step;
    let mut math_lines = Vec::new();

    while pos < rest.len() {
        let (next_l, step) = next_line(&rest[pos..]);

        pos += step;

        if is_math_fence_close(next_l) {
            break;
        }

        math_lines.push(next_l);
    }

    let latex = math_lines.join("\n").trim().to_owned();

    Some((
        MarkdownBlock::MathBlock {
            rendered: render_latex_math(&latex),
            latex,
        },
        pos,
    ))
}

/// 解析 ATX 标题行，返回 `(层级 1..=6, 标题内文)`。
fn parse_atx_heading_line(line: &str) -> Option<(u8, String)> {
    let (_, rest) = strip_up_to_3_spaces(line)?;
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();

    if !(1..=6).contains(&hashes) {
        return None;
    }

    let after_hashes = &rest[hashes..];

    if !after_hashes.is_empty() && !after_hashes.starts_with(' ') && !after_hashes.starts_with('\t')
    {
        return None;
    }

    let mut content = after_hashes.trim();

    // 剥离尾部空白后成串的 `#`（前导须为空白或行首）
    let without_trailing_hashes = content.trim_end_matches('#');

    if without_trailing_hashes.len() < content.len()
        && (without_trailing_hashes.is_empty()
            || without_trailing_hashes.ends_with(' ')
            || without_trailing_hashes.ends_with('\t'))
    {
        content = without_trailing_hashes.trim();
    }

    Some((hashes as u8, content.to_owned()))
}

/// 判断是否为 GitLab `[[_TOC_]]` 或 `[TOC]` 目录标记。
fn is_toc_marker(line: &str) -> bool {
    let trimmed = line.trim();

    trimmed.eq_ignore_ascii_case("[[_TOC_]]") || trimmed.eq_ignore_ascii_case("[TOC]")
}

/// 判断是否为水平分割线（`---`、`***`、`___`）。
fn is_thematic_break(line: &str) -> bool {
    let Some((_, rest)) = strip_up_to_3_spaces(line) else {
        return false;
    };

    let mut marker: Option<char> = None;
    let mut count = 0usize;

    for ch in rest.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }

        if ch == '*' || ch == '-' || ch == '_' {
            if let Some(m) = marker {
                if m != ch {
                    return false;
                }
            } else {
                marker = Some(ch);
            }

            count += 1;
        } else {
            return false;
        }
    }

    count >= 3
}

/// 判断是否为 GitLab 多行引用定界行 `>>>`。
fn is_gitlab_multiline_quote_fence(line: &str) -> bool {
    strip_up_to_3_spaces(line).is_some_and(|(_, r)| r.trim() == ">>>")
}

/// 解析 GitLab 多行引用块 `>>> ... >>>`。
fn parse_gitlab_multiline_quote(rest: &str, state: &mut ParseState<'_>) -> (MarkdownBlock, usize) {
    let (_, first_step) = next_line(rest);
    let mut pos = first_step;
    let mut inner_lines = Vec::new();

    while pos < rest.len() {
        let (line, step) = next_line(&rest[pos..]);

        pos += step;

        if is_gitlab_multiline_quote_fence(line) {
            break;
        }

        inner_lines.push(line);
    }

    let inner = inner_lines.join("\n");
    let blocks = parse_blocks_with_state(&inner, state);

    (MarkdownBlock::BlockQuote { blocks }, pos)
}

/// 判断行是否为引用块 `>` 起始行。
fn is_blockquote_line(line: &str) -> bool {
    strip_up_to_3_spaces(line).is_some_and(|(_, r)| r.starts_with('>'))
}

/// 剥离单行引用前缀 `>` 及紧随其后的最多一个可选空格。
fn strip_blockquote_prefix(line: &str) -> Option<&str> {
    let (_, rest) = strip_up_to_3_spaces(line)?;
    let after_gt = rest.strip_prefix('>')?;

    if let Some(after_space) = after_gt.strip_prefix(' ') {
        Some(after_space)
    } else {
        Some(after_gt)
    }
}

/// 解析标准引用块或 GFM Alert 提示框。
fn parse_blockquote_or_alert(rest: &str, state: &mut ParseState<'_>) -> (MarkdownBlock, usize) {
    let mut pos = 0;
    let mut inner_lines: Vec<String> = Vec::new();
    let mut prev_was_blank = false;

    while pos < rest.len() {
        let (line, step) = next_line(&rest[pos..]);

        if let Some(stripped) = strip_blockquote_prefix(line) {
            prev_was_blank = stripped.trim().is_empty();
            inner_lines.push(stripped.to_owned());
            pos += step;
            continue;
        }

        // CommonMark 惰性段落续行：未遇空行且不触发其他块级元素时延续引用
        if !prev_was_blank
            && !line.trim().is_empty()
            && !is_block_interrupting_paragraph(line)
            && !inner_lines.is_empty()
        {
            inner_lines.push(line.to_owned());
            pos += step;
            continue;
        }

        break;
    }

    // 检查首行是否为 GFM Alert 标记 `[!NOTE]` / `[!TIP]` / `[!IMPORTANT]` / `[!WARNING]` / `[!CAUTION]`
    if let Some(first_non_empty_idx) = inner_lines.iter().position(|l| !l.trim().is_empty())
        && let Some((kind, remainder)) = parse_alert_marker(&inner_lines[first_non_empty_idx])
    {
        let mut alert_lines = Vec::new();

        if !remainder.is_empty() {
            alert_lines.push(remainder);
        }

        alert_lines.extend(inner_lines.into_iter().skip(first_non_empty_idx + 1));

        let inner = alert_lines.join("\n");
        let blocks = parse_blocks_with_state(&inner, state);

        return (MarkdownBlock::Alert { kind, blocks }, pos);
    }

    let inner = inner_lines.join("\n");
    let blocks = parse_blocks_with_state(&inner, state);

    (MarkdownBlock::BlockQuote { blocks }, pos)
}

/// 识别 GFM Alert 首行标记及同行附加内容。
fn parse_alert_marker(line: &str) -> Option<(MarkdownAlertKind, String)> {
    let trimmed = line.trim();

    if !trimmed.starts_with("[!") {
        return None;
    }

    let close = trimmed.find(']')?;
    let tag = &trimmed[2..close];

    let kind = if tag.eq_ignore_ascii_case("NOTE") {
        MarkdownAlertKind::Note
    } else if tag.eq_ignore_ascii_case("TIP") {
        MarkdownAlertKind::Tip
    } else if tag.eq_ignore_ascii_case("IMPORTANT") {
        MarkdownAlertKind::Important
    } else if tag.eq_ignore_ascii_case("WARNING") {
        MarkdownAlertKind::Warning
    } else if tag.eq_ignore_ascii_case("CAUTION") {
        MarkdownAlertKind::Caution
    } else {
        return None;
    };

    let remainder = trimmed[close + 1..].trim().to_owned();

    Some((kind, remainder))
}

/// 解析列表标记的元信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ListMarker {
    /// 是否为有序列表。
    ordered: bool,

    /// 分隔符字符（无序为 `-`/`*`/`+`，有序为 `.`/`)`）。
    delimiter: char,

    /// 有序列表起始数值。
    start: u32,

    /// 列表内容期望对齐缩进列数。
    content_col: usize,

    /// 标记自身及后续空白占用的字节偏移。
    after_marker_offset: usize,
}

/// 检测行首是否为有序或无序列表项标记。
fn parse_list_marker(line: &str) -> Option<ListMarker> {
    let (indent, rest) = strip_up_to_3_spaces(line)?;

    if let Some(first) = rest.chars().next()
        && matches!(first, '-' | '*' | '+')
    {
        if is_thematic_break(line) {
            return None;
        }

        let after_bullet = &rest[1..];

        if after_bullet.is_empty() {
            return Some(ListMarker {
                ordered: false,
                delimiter: first,
                start: 1,
                content_col: indent + 2,
                after_marker_offset: indent + 1,
            });
        }

        if after_bullet.starts_with(' ') || after_bullet.starts_with('\t') {
            let spaces = count_spaces_after_marker(after_bullet);
            let effective_spaces = if spaces > 4 { 1 } else { spaces };
            let byte_ws = consume_marker_ws_bytes(after_bullet, effective_spaces);

            return Some(ListMarker {
                ordered: false,
                delimiter: first,
                start: 1,
                content_col: indent + 1 + effective_spaces,
                after_marker_offset: indent + 1 + byte_ws,
            });
        }

        return None;
    }

    // 有序列表 `1.` / `1)`
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();

    if (1..=9).contains(&digits_len) {
        let delim = rest.as_bytes().get(digits_len).copied()?;

        if delim == b'.' || delim == b')' {
            let start = rest[..digits_len].parse::<u32>().ok()?;
            let after_delim = &rest[digits_len + 1..];

            if after_delim.is_empty() {
                return Some(ListMarker {
                    ordered: true,
                    delimiter: char::from(delim),
                    start,
                    content_col: indent + digits_len + 2,
                    after_marker_offset: indent + digits_len + 1,
                });
            }

            if after_delim.starts_with(' ') || after_delim.starts_with('\t') {
                let spaces = count_spaces_after_marker(after_delim);
                let effective_spaces = if spaces > 4 { 1 } else { spaces };
                let byte_ws = consume_marker_ws_bytes(after_delim, effective_spaces);

                return Some(ListMarker {
                    ordered: true,
                    delimiter: char::from(delim),
                    start,
                    content_col: indent + digits_len + 1 + effective_spaces,
                    after_marker_offset: indent + digits_len + 1 + byte_ws,
                });
            }
        }
    }

    None
}

/// 统计列表标记后的空格列数。
fn count_spaces_after_marker(after: &str) -> usize {
    let mut cols = 0;

    for b in after.bytes() {
        if b == b' ' {
            cols += 1;
        } else if b == b'\t' {
            cols += 4 - (cols % 4);
        } else {
            break;
        }
    }

    cols
}

/// 计算从标记后消耗至多 `target_cols` 列空白对应的字节偏移。
fn consume_marker_ws_bytes(after: &str, target_cols: usize) -> usize {
    let bytes = after.as_bytes();
    let mut pos = 0;
    let mut cols = 0;

    while pos < bytes.len() && cols < target_cols {
        if bytes[pos] == b' ' {
            pos += 1;
            cols += 1;
        } else if bytes[pos] == b'\t' {
            pos += 1;
            cols += 4 - (cols % 4);
        } else {
            break;
        }
    }

    pos
}

/// 计算某行首部的展开缩进列数。
fn leading_indent_columns(line: &str) -> usize {
    let mut cols = 0;

    for b in line.bytes() {
        if b == b' ' {
            cols += 1;
        } else if b == b'\t' {
            cols += 4 - (cols % 4);
        } else {
            break;
        }
    }

    cols
}

/// 解析连续同类型列表块及其嵌套子块与 GFM 任务复选框。
fn parse_list_block(rest: &str, state: &mut ParseState<'_>) -> (MarkdownBlock, usize) {
    let (first_line, _) = next_line(rest);
    let first_marker = parse_list_marker(first_line).expect("已校验为列表起始行");
    let ordered = first_marker.ordered;
    let delimiter = first_marker.delimiter;
    let start = first_marker.start;

    let mut items = Vec::new();
    let mut pos = 0;

    while pos < rest.len() {
        let (line, step) = next_line(&rest[pos..]);
        let Some(marker) = parse_list_marker(line) else {
            break;
        };

        if marker.ordered != ordered || marker.delimiter != delimiter {
            break;
        }

        pos += step;

        let mut item_lines = vec![line[marker.after_marker_offset..].to_owned()];
        let mut last_line_blank = item_lines[0].trim().is_empty();

        while pos < rest.len() {
            let (next_l, next_step) = next_line(&rest[pos..]);

            if next_l.trim().is_empty() {
                // 检查空行之后是否仍为缩进续行或同级列表项
                let mut lookahead_pos = pos + next_step;
                let mut blank_count = 1usize;

                while lookahead_pos < rest.len() {
                    let (la_line, la_step) = next_line(&rest[lookahead_pos..]);

                    if la_line.trim().is_empty() {
                        blank_count += 1;
                        lookahead_pos += la_step;
                    } else {
                        break;
                    }
                }

                if lookahead_pos >= rest.len() {
                    pos = lookahead_pos;
                    break;
                }

                let (after_blanks, _) = next_line(&rest[lookahead_pos..]);

                if leading_indent_columns(after_blanks) >= marker.content_col {
                    for _ in 0..blank_count {
                        item_lines.push(String::new());
                    }

                    last_line_blank = true;
                    pos = lookahead_pos;
                    continue;
                }

                if let Some(next_m) = parse_list_marker(after_blanks)
                    && next_m.ordered == ordered
                    && next_m.delimiter == delimiter
                {
                    pos = lookahead_pos;
                }

                break;
            }

            if leading_indent_columns(next_l) >= marker.content_col {
                item_lines.push(strip_up_to_columns(next_l, marker.content_col).to_owned());
                last_line_blank = false;
                pos += next_step;
                continue;
            }

            // 同级或不同级列表开始，结束当前条目
            if parse_list_marker(next_l).is_some() {
                break;
            }

            // 惰性段落续行
            if !last_line_blank && !is_block_interrupting_paragraph(next_l) {
                item_lines.push(next_l.trim_start().to_owned());
                pos += next_step;
                continue;
            }

            break;
        }

        let item_body = item_lines.join("\n");
        let mut blocks = parse_blocks_with_state(&item_body, state);
        let checked = extract_task_list_checkbox(&mut blocks);

        items.push(MarkdownListItem { checked, blocks });
    }

    (
        MarkdownBlock::List {
            ordered,
            start,
            items,
        },
        pos,
    )
}

/// 从列表条目首段落提取 GFM 任务列表勾选框 `[ ]` / `[x]` / `[X]`。
fn extract_task_list_checkbox(blocks: &mut [MarkdownBlock]) -> Option<bool> {
    let first_block = blocks.first_mut()?;
    let MarkdownBlock::Paragraph { content, .. } = first_block else {
        return None;
    };

    let single_inline = content.len() == 1;
    let first_inline = content.first_mut()?;
    let MarkdownInline::Text { value } = first_inline else {
        return None;
    };

    let (checked, rest_len) = if value.starts_with("[ ] ") {
        (false, 4)
    } else if value.starts_with("[x] ") || value.starts_with("[X] ") {
        (true, 4)
    } else if (value == "[ ]" || value == "[x]" || value == "[X]") && single_inline {
        let is_checked = value != "[ ]";

        content.clear();
        return Some(is_checked);
    } else {
        return None;
    };

    let remaining = value[rest_len..].to_owned();

    if remaining.is_empty() {
        content.remove(0);
    } else {
        *value = remaining;
    }

    Some(checked)
}

/// 解析 4 空格缩进代码块。
fn parse_indented_code_block(rest: &str) -> (MarkdownBlock, usize) {
    let mut pos = 0;
    let mut code_lines: Vec<&str> = Vec::new();
    let mut last_non_blank_len = 0;

    while pos < rest.len() {
        let (line, step) = next_line(&rest[pos..]);

        if line.trim().is_empty() {
            code_lines.push("");
            pos += step;
            continue;
        }

        if has_code_indent(line) {
            code_lines.push(strip_up_to_columns(line, 4));
            last_non_blank_len = code_lines.len();
            pos += step;
            continue;
        }

        break;
    }

    code_lines.truncate(last_non_blank_len);

    (
        MarkdownBlock::CodeBlock {
            language: None,
            code: code_lines.join("\n"),
        },
        pos,
    )
}

/// 尝试解析 GFM 管道表格。
fn try_parse_pipe_table(rest: &str, state: &mut ParseState<'_>) -> Option<(MarkdownBlock, usize)> {
    let (header_line, header_step) = next_line(rest);

    if !header_line.contains('|') {
        return None;
    }

    let after_header = &rest[header_step..];

    if after_header.is_empty() {
        return None;
    }

    let (delim_line, delim_step) = next_line(after_header);
    let alignments = parse_table_delimiter_row(delim_line)?;
    let header_cells_raw = split_table_row_cells(header_line);

    if header_cells_raw.len() != alignments.len() {
        return None;
    }

    let col_count = alignments.len();
    let headers: Vec<Vec<MarkdownInline>> = header_cells_raw
        .into_iter()
        .map(|cell| parse_inlines_with_state(&cell, state))
        .collect();

    let mut pos = header_step + delim_step;
    let mut rows: Vec<Vec<Vec<MarkdownInline>>> = Vec::new();

    while pos < rest.len() {
        let (row_line, step) = next_line(&rest[pos..]);

        if row_line.trim().is_empty() || is_block_interrupting_paragraph(row_line) {
            break;
        }

        if !row_line.contains('|') {
            break;
        }

        let mut raw_cells = split_table_row_cells(row_line);

        raw_cells.truncate(col_count);

        while raw_cells.len() < col_count {
            raw_cells.push(String::new());
        }

        let parsed_row: Vec<Vec<MarkdownInline>> = raw_cells
            .into_iter()
            .map(|cell| parse_inlines_with_state(&cell, state))
            .collect();

        rows.push(parsed_row);
        pos += step;
    }

    Some((
        MarkdownBlock::Table {
            alignments,
            headers,
            rows,
        },
        pos,
    ))
}

/// 解析 GFM 表格分隔行（如 `|:---|:---:|---:|`）。
fn parse_table_delimiter_row(line: &str) -> Option<Vec<MarkdownAlignment>> {
    let trimmed = line.trim();

    if !trimmed.contains('|') && !trimmed.contains('-') {
        return None;
    }

    if !trimmed.contains('|') {
        return None;
    }

    let cells = split_table_row_cells(trimmed);

    if cells.is_empty() {
        return None;
    }

    let mut alignments = Vec::with_capacity(cells.len());

    for cell in cells {
        let c = cell.trim();

        if c.is_empty() {
            return None;
        }

        let left_colon = c.starts_with(':');
        let right_colon = c.ends_with(':');
        let body = c
            .strip_prefix(':')
            .unwrap_or(c)
            .strip_suffix(':')
            .unwrap_or_else(|| c.strip_prefix(':').unwrap_or(c));

        if body.is_empty() || !body.bytes().all(|b| b == b'-') {
            return None;
        }

        let align = match (left_colon, right_colon) {
            (true, true) => MarkdownAlignment::Center,
            (true, false) => MarkdownAlignment::Left,
            (false, true) => MarkdownAlignment::Right,
            (false, false) => MarkdownAlignment::None,
        };

        alignments.push(align);
    }

    Some(alignments)
}

/// 拆分表格单行单元格，正确处理 `\|` 转义与行内反引号代码中的 `|`。
fn split_table_row_cells(line: &str) -> Vec<String> {
    let mut trimmed = line.trim();

    if let Some(after) = trimmed.strip_prefix('|') {
        trimmed = after;
    }

    // 仅在尾部未转义时剥离行尾 `|`
    if trimmed.ends_with('|') && !is_escaped_at(trimmed, trimmed.len() - 1) {
        trimmed = &trimmed[..trimmed.len() - 1];
    }

    let bytes = trimmed.as_bytes();
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut pos = 0;

    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' if pos + 1 < bytes.len() && bytes[pos + 1] == b'|' => {
                current.push('|');
                pos += 2;
            }

            b'`' => {
                let tick_len = bytes[pos..].iter().take_while(|&&b| b == b'`').count();

                current.push_str(&trimmed[pos..pos + tick_len]);
                pos += tick_len;

                // 跳过代码片段内部的 `|` 而不拆列
                while pos < bytes.len() {
                    if bytes[pos] == b'`' {
                        let run = bytes[pos..].iter().take_while(|&&b| b == b'`').count();

                        current.push_str(&trimmed[pos..pos + run]);
                        pos += run;

                        if run == tick_len {
                            break;
                        }
                    } else {
                        let ch = trimmed[pos..].chars().next().unwrap_or('\0');

                        current.push(ch);
                        pos += ch.len_utf8();
                    }
                }
            }

            b'|' => {
                cells.push(current.trim().to_owned());
                current.clear();
                pos += 1;
            }

            _ => {
                let ch = trimmed[pos..].chars().next().unwrap_or('\0');

                current.push(ch);
                pos += ch.len_utf8();
            }
        }
    }

    cells.push(current.trim().to_owned());
    cells
}

/// 判断给定偏移位置的字符是否被奇数个反斜杠转义。
fn is_escaped_at(text: &str, idx: usize) -> bool {
    let mut backslashes = 0usize;
    let bytes = text.as_bytes();
    let mut pos = idx;

    while pos > 0 && bytes[pos - 1] == b'\\' {
        backslashes += 1;
        pos -= 1;
    }

    backslashes % 2 == 1
}

/// 解析段落，并在遇到 Setext 下划线（`===` / `---`）时转为 1/2 级标题。
fn parse_paragraph_or_setext(rest: &str, state: &mut ParseState<'_>) -> (MarkdownBlock, usize) {
    let (first_line, first_step) = next_line(rest);
    let mut lines = vec![first_line.trim_start()];
    let mut pos = first_step;
    let mut setext_level: Option<u8> = None;

    while pos < rest.len() {
        let (line, step) = next_line(&rest[pos..]);

        if line.trim().is_empty() {
            break;
        }

        if let Some(level) = parse_setext_underline(line) {
            setext_level = Some(level);
            pos += step;
            break;
        }

        if is_block_interrupting_paragraph(line) {
            break;
        }

        lines.push(line.trim_start());
        pos += step;
    }

    let joined = lines.join("\n");
    let content = parse_inlines_with_state(joined.trim_end(), state);

    if let Some(level) = setext_level {
        let id = state.allocate_heading_id(None, &content);

        return (MarkdownBlock::Heading { level, id, content }, pos);
    }

    (collapse_single_image_paragraph(None, content), pos)
}

/// 判断行是否为 Setext 标题下划线（`===` 为 1 级，`---` 为 2 级）。
fn parse_setext_underline(line: &str) -> Option<u8> {
    let (_, rest) = strip_up_to_3_spaces(line)?;
    let trimmed = rest.trim_end();

    if trimmed.is_empty() {
        return None;
    }

    if trimmed.bytes().all(|b| b == b'=') {
        return Some(1);
    }

    if trimmed.bytes().all(|b| b == b'-') {
        return Some(2);
    }

    None
}

/// 判断某行是否可以打断当前正在收集的段落。
fn is_block_interrupting_paragraph(line: &str) -> bool {
    if parse_fence_open(line).is_some()
        || is_math_fence_open(line)
        || parse_atx_heading_line(line).is_some()
        || is_toc_marker(line)
        || is_thematic_break(line)
        || is_gitlab_multiline_quote_fence(line)
        || is_blockquote_line(line)
    {
        return true;
    }

    if let Some(marker) = parse_list_marker(line)
        && (!marker.ordered || marker.start == 1)
    {
        return true;
    }

    // 块级 HTML 起始标签打断段落
    if let Some((_, trimmed)) = strip_up_to_3_spaces(line)
        && trimmed.starts_with('<')
        && (trimmed.starts_with("<!--")
            || super::html::parse_html_tag(trimmed).is_some_and(|tag| {
                matches!(
                    tag.name.as_str(),
                    "h1" | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "pre"
                        | "blockquote"
                        | "details"
                        | "table"
                        | "ul"
                        | "ol"
                        | "dl"
                        | "hr"
                        | "p"
                        | "div"
                        | "center"
                        | "section"
                        | "article"
                        | "script"
                        | "style"
                        | "iframe"
                        | "object"
                        | "embed"
                        | "form"
                )
            }))
    {
        return true;
    }

    false
}

/// 识别脚注定义首行 `[^label]: body`。
fn parse_footnote_def_start(line: &str) -> Option<(String, String)> {
    let (_, rest) = strip_up_to_3_spaces(line)?;
    let after_open = rest.strip_prefix("[^")?;
    let close = after_open.find("]:")?;
    let label = &after_open[..close];

    if label.is_empty() || label.chars().any(char::is_whitespace) || label.contains(['[', ']']) {
        return None;
    }

    let body = after_open[close + 2..].trim_start().to_owned();

    Some((label.to_owned(), body))
}

/// 尝试从行片起始解析链接引用定义 `[label]: url "title"`。
fn try_parse_link_definition(lines: &[&str]) -> Option<(String, LinkDefinition, usize)> {
    let first = lines.first()?;
    let (_, rest) = strip_up_to_3_spaces(first)?;

    if !rest.starts_with('[') || rest.starts_with("[^") {
        return None;
    }

    let close = rest[1..].find("]:")? + 1;
    let raw_label = &rest[1..close];

    if raw_label.trim().is_empty() || raw_label.contains('[') {
        return None;
    }

    let mut after_colon = rest[close + 2..].trim();
    let mut lines_used = 1usize;

    if after_colon.is_empty() {
        let next_line = lines.get(1)?.trim();

        if next_line.is_empty() {
            return None;
        }

        after_colon = next_line;
        lines_used = 2;
    }

    let (raw_url, rest_after_url) = parse_ref_def_url(after_colon)?;
    let safe_url = sanitize_url(&raw_url)?;
    let mut title = None;

    if !rest_after_url.trim().is_empty() {
        title = Some(parse_ref_def_title(rest_after_url.trim())?);
    } else if let Some(candidate_title_line) = lines.get(lines_used)
        && let Some(parsed_title) = parse_ref_def_title(candidate_title_line.trim())
    {
        title = Some(parsed_title);
        lines_used += 1;
    }

    let key = normalize_reference_label(raw_label);

    Some((
        key,
        LinkDefinition {
            url: safe_url,
            title,
        },
        lines_used,
    ))
}

/// 提取链接引用定义中的目标地址与同行剩余切片。
fn parse_ref_def_url(input: &str) -> Option<(String, &str)> {
    let trimmed = input.trim_start();

    if let Some(after_lt) = trimmed.strip_prefix('<') {
        let end_gt = after_lt.find('>')?;

        return Some((after_lt[..end_gt].to_owned(), &after_lt[end_gt + 1..]));
    }

    let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());

    if end == 0 {
        return None;
    }

    Some((trimmed[..end].to_owned(), &trimmed[end..]))
}

/// 解析链接引用定义中的标题（`"..."`、`'...'` 或 `(...)`）。
fn parse_ref_def_title(input: &str) -> Option<String> {
    if input.len() < 2 {
        return None;
    }

    let bytes = input.as_bytes();
    let close = match bytes[0] {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return None,
    };

    if bytes[bytes.len() - 1] != close {
        return None;
    }

    Some(input[1..input.len() - 1].to_owned())
}
