//! HTML 安全过滤、实体解码、属性解析与块级 HTML 元素转换。

use super::ast::{
    MarkdownAlignment, MarkdownBlock, MarkdownContext, MarkdownDefinitionItem, MarkdownInline,
    MarkdownListItem,
};
use super::block::{ParseState, parse_blocks_with_state};
use super::inline::parse_inlines_with_state;

/// 解析得到的 HTML 标签结构。
#[derive(Debug, Clone)]
pub struct HtmlTag {
    /// 小写标签名。
    pub name: String,

    /// 是否为闭合标签（`</tag>`）。
    pub is_closing: bool,

    /// 是否为自闭合标签（`<tag />`）。
    pub is_self_closing: bool,

    /// 小写属性名与已解码属性值的键值对列表。
    pub attrs: Vec<(String, String)>,

    /// 标签结束 `>` 之后的字节偏移。
    pub end_pos: usize,
}

/// 从 `<img>` 或 `<picture>` 提取出的安全图片属性。
#[derive(Debug, Clone)]
pub struct HtmlImageAttrs {
    /// 解析并校验后的图片地址。
    pub url: String,

    /// 替代文本。
    pub alt: String,

    /// 可选悬停标题。
    pub title: Option<String>,

    /// 可选宽度。
    pub width: Option<u32>,

    /// 可选高度。
    pub height: Option<u32>,
}

/// 解码字符串中的命名、十进制（`&#123;`）与十六进制（`&#x1F600;`）HTML 实体。
pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }

    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] != b'&' {
            let next_amp = bytes[index..]
                .iter()
                .position(|&b| b == b'&')
                .map_or(bytes.len(), |offset| index + offset);

            out.push_str(&input[index..next_amp]);
            index = next_amp;
            continue;
        }

        // HTML 实体最长通常不超过 32 字节
        let max_end = (index + 32).min(bytes.len());

        if let Some(semi_offset) = bytes[index + 1..max_end].iter().position(|&b| b == b';') {
            let entity = &input[index + 1..index + 1 + semi_offset];

            if let Some(decoded) = decode_single_entity(entity) {
                out.push_str(&decoded);
                index = index + 1 + semi_offset + 1;
                continue;
            }
        }

        out.push('&');
        index += 1;
    }

    out
}

/// 解析单个不含 `&` 与 `;` 的实体主体。
fn decode_single_entity(entity: &str) -> Option<String> {
    if let Some(hex_body) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        if hex_body.is_empty()
            || hex_body.len() > 8
            || !hex_body.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }

        let code = u32::from_str_radix(hex_body, 16).ok()?;

        return Some(decode_numeric_codepoint(code).to_string());
    }

    if let Some(dec_body) = entity.strip_prefix('#') {
        if dec_body.is_empty()
            || dec_body.len() > 10
            || !dec_body.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }

        let code = dec_body.parse::<u32>().ok()?;

        return Some(decode_numeric_codepoint(code).to_string());
    }

    lookup_named_entity(entity).map(str::to_owned)
}

/// 按 HTML5 规范将数值码点安全转换为 Unicode 字符。
fn decode_numeric_codepoint(code: u32) -> char {
    if code == 0 || code > 0x10FFFF || (0xD800..=0xDFFF).contains(&code) {
        return '\u{FFFD}';
    }

    char::from_u32(code).unwrap_or('\u{FFFD}')
}

/// 查找常用命名 HTML 实体。
fn lookup_named_entity(name: &str) -> Option<&'static str> {
    match name {
        "amp" => Some("&"),
        "lt" => Some("<"),
        "gt" => Some(">"),
        "quot" => Some("\""),
        "apos" => Some("'"),
        "nbsp" => Some("\u{00A0}"),
        "ensp" => Some("\u{2002}"),
        "emsp" => Some("\u{2003}"),
        "thinsp" => Some("\u{2009}"),
        "mdash" => Some("—"),
        "ndash" => Some("–"),
        "hellip" => Some("…"),
        "copy" => Some("©"),
        "reg" => Some("®"),
        "trade" => Some("™"),
        "lsquo" => Some("‘"),
        "rsquo" => Some("’"),
        "ldquo" => Some("“"),
        "rdquo" => Some("”"),
        "laquo" => Some("«"),
        "raquo" => Some("»"),
        "bull" => Some("•"),
        "middot" => Some("·"),
        "times" => Some("×"),
        "divide" => Some("÷"),
        "plusmn" => Some("±"),
        "minus" => Some("−"),
        "ne" => Some("≠"),
        "le" => Some("≤"),
        "ge" => Some("≥"),
        "larr" => Some("←"),
        "rarr" => Some("→"),
        "uarr" => Some("↑"),
        "darr" => Some("↓"),
        "harr" => Some("↔"),
        "sect" => Some("§"),
        "para" => Some("¶"),
        "deg" => Some("°"),
        "euro" => Some("€"),
        "pound" => Some("£"),
        "yen" => Some("¥"),
        "cent" => Some("¢"),
        "frac12" => Some("½"),
        "frac14" => Some("¼"),
        "frac34" => Some("¾"),
        "alpha" => Some("α"),
        "beta" => Some("β"),
        "gamma" => Some("γ"),
        "delta" => Some("δ"),
        "pi" => Some("π"),
        "omega" => Some("ω"),
        "infin" => Some("∞"),
        "check" => Some("✓"),
        "cross" => Some("✗"),
        _ => None,
    }
}

/// 校验链接或图片 URL 协议安全性，拒绝 `javascript:` / `vbscript:` / `data:` 等危险协议。
pub fn sanitize_url(raw: &str) -> Option<String> {
    let decoded = decode_html_entities(raw);
    let trimmed = decoded.trim();

    if trimmed.is_empty() {
        return None;
    }

    // 剥离空白与控制字符后再检查协议前缀，防止 `java\nscript:` 等绕过
    let normalized_for_scheme: String = trimmed
        .chars()
        .filter(|ch| !ch.is_control() && !ch.is_whitespace())
        .collect();

    if let Some(colon_pos) = normalized_for_scheme.find(':') {
        let before_colon = &normalized_for_scheme[..colon_pos];
        let has_delimiter =
            before_colon.contains('/') || before_colon.contains('?') || before_colon.contains('#');

        if !has_delimiter {
            let scheme = before_colon.to_ascii_lowercase();

            if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
                return None;
            }
        }
    }

    Some(trimmed.to_owned())
}

/// 基于上下文补全相对链接与 GitLab `/uploads/...` 资源地址。
pub fn resolve_url(url: &str, context: Option<&MarkdownContext>, is_image: bool) -> String {
    let trimmed = url.trim();

    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("mailto:")
    {
        return trimmed.to_owned();
    }

    let Some(ctx) = context else {
        return trimmed.to_owned();
    };

    let Some(base_raw) = ctx.base_url.as_deref() else {
        return trimmed.to_owned();
    };

    let base = base_raw.trim().trim_end_matches('/');

    if base.is_empty() {
        return trimmed.to_owned();
    }

    let service = ctx.service.as_deref().unwrap_or("").trim();
    let project = ctx
        .project
        .as_deref()
        .map(|p| p.trim().trim_matches('/'))
        .filter(|p| !p.is_empty());

    if service.eq_ignore_ascii_case("gitlab") {
        if let Some(proj) = project {
            let no_leading_slash = trimmed.trim_start_matches('/');

            if no_leading_slash.starts_with("uploads/") {
                return format!("{base}/{proj}/{no_leading_slash}");
            }

            let clean_path = clean_relative_path(trimmed);
            let segment = if is_image {
                "-/raw/HEAD"
            } else {
                "-/blob/HEAD"
            };

            return format!("{base}/{proj}/{segment}/{clean_path}");
        }
    } else if service.eq_ignore_ascii_case("github")
        && let Some(proj) = project
    {
        let clean_path = clean_relative_path(trimmed);
        let segment = if is_image { "raw/HEAD" } else { "blob/HEAD" };

        return format!("{base}/{proj}/{segment}/{clean_path}");
    }

    if trimmed.starts_with('/') {
        return format!("{base}{trimmed}");
    }

    trimmed.to_owned()
}

/// 清理相对路径中的前导 `./` 与 `/`。
fn clean_relative_path(path: &str) -> &str {
    let mut current = path.trim();

    while let Some(rest) = current.strip_prefix("./") {
        current = rest;
    }

    current.trim_start_matches('/')
}

/// 判断标签是否为必须连同内容丢弃的危险标签。
pub fn is_dangerous_tag(tag_name: &str) -> bool {
    matches!(
        tag_name,
        "script" | "style" | "iframe" | "object" | "embed" | "form"
    )
}

/// 判断标签是否为自闭合空标签。
pub fn is_void_tag(tag_name: &str) -> bool {
    matches!(
        tag_name,
        "br" | "hr" | "img" | "input" | "source" | "meta" | "link" | "embed" | "wbr"
    )
}

/// 在切片起始位置尝试解析一个 HTML 标签（不支持注释与声明，需先行处理）。
pub fn parse_html_tag(input: &str) -> Option<HtmlTag> {
    if !input.starts_with('<') {
        return None;
    }

    let bytes = input.as_bytes();

    if bytes.len() < 3 {
        return None;
    }

    let mut pos = 1;
    let is_closing = bytes[pos] == b'/';

    if is_closing {
        pos += 1;
    }

    let name_start = pos;

    while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'-') {
        pos += 1;
    }

    if pos == name_start || !bytes[name_start].is_ascii_alphabetic() {
        return None;
    }

    let name = input[name_start..pos].to_ascii_lowercase();

    // 标签名后必须跟随空白、`/` 或 `>`
    if pos >= bytes.len()
        || (!bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' && bytes[pos] != b'/')
    {
        return None;
    }

    let mut attrs = Vec::new();
    let mut is_self_closing = false;

    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }

        if pos >= bytes.len() {
            return None;
        }

        if bytes[pos] == b'>' {
            let self_closing = is_self_closing || is_void_tag(&name);

            return Some(HtmlTag {
                name,
                is_closing,
                is_self_closing: self_closing,
                attrs,
                end_pos: pos + 1,
            });
        }

        if bytes[pos] == b'/' {
            is_self_closing = true;
            pos += 1;
            continue;
        }

        if is_closing {
            // 闭合标签不允许带属性，容错跳过直到 `>`
            pos += 1;
            continue;
        }

        let attr_start = pos;

        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && bytes[pos] != b'='
            && bytes[pos] != b'>'
            && bytes[pos] != b'/'
        {
            pos += 1;
        }

        if pos == attr_start {
            pos += 1;
            continue;
        }

        let attr_name = input[attr_start..pos].to_ascii_lowercase();

        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }

        let mut attr_val = String::new();

        if pos < bytes.len() && bytes[pos] == b'=' {
            pos += 1;

            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }

            if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                let quote = bytes[pos];

                pos += 1;

                let val_start = pos;

                while pos < bytes.len() && bytes[pos] != quote {
                    pos += 1;
                }

                attr_val = decode_html_entities(&input[val_start..pos]);

                if pos < bytes.len() && bytes[pos] == quote {
                    pos += 1;
                }
            } else {
                let val_start = pos;

                while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' {
                    pos += 1;
                }

                attr_val = decode_html_entities(&input[val_start..pos]);
            }
        }

        attrs.push((attr_name, attr_val));
    }

    None
}

/// 从属性列表中按小写名读取属性值。
pub fn attr_value<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, val)| val.as_str())
}

/// 判断属性列表中是否存在指定属性名。
pub fn has_attr(attrs: &[(String, String)], name: &str) -> bool {
    attrs.iter().any(|(key, _)| key == name)
}

/// 从 `align` 或 `style="text-align: ..."` 属性中提取对齐方式。
pub fn parse_alignment_from_attrs(attrs: &[(String, String)]) -> Option<MarkdownAlignment> {
    if let Some(align_val) = attr_value(attrs, "align") {
        return parse_alignment_keyword(align_val);
    }

    if let Some(style_val) = attr_value(attrs, "style") {
        for decl in style_val.split(';') {
            let Some((prop, val)) = decl.split_once(':') else {
                continue;
            };

            if prop.trim().eq_ignore_ascii_case("text-align") {
                return parse_alignment_keyword(val);
            }
        }
    }

    None
}

/// 将对齐关键词映射为 `MarkdownAlignment`。
fn parse_alignment_keyword(keyword: &str) -> Option<MarkdownAlignment> {
    match keyword.trim().to_ascii_lowercase().as_str() {
        "left" => Some(MarkdownAlignment::Left),
        "center" => Some(MarkdownAlignment::Center),
        "right" => Some(MarkdownAlignment::Right),
        _ => None,
    }
}

/// 解析像素宽高属性（支持 `"120"` 或 `"120px"`）。
pub fn parse_dimension(raw: &str) -> Option<u32> {
    let trimmed = raw.trim().trim_end_matches("px").trim();

    trimmed.parse::<u32>().ok().filter(|&v| v > 0)
}

/// 在开启标签之后的位置查找匹配的闭合标签（支持同名嵌套），返回 `(内部结束偏移, 闭合标签后偏移)`。
pub fn find_matching_closing_tag(after_open: &str, tag_name: &str) -> Option<(usize, usize)> {
    let mut depth = 1usize;
    let mut pos = 0;

    while pos < after_open.len() {
        let Some(rel_lt) = after_open[pos..].find('<') else {
            break;
        };

        pos += rel_lt;

        if after_open[pos..].starts_with("<!--") {
            if let Some(end_comment) = after_open[pos + 4..].find("-->") {
                pos += 4 + end_comment + 3;
                continue;
            }

            return None;
        }

        if let Some(tag) = parse_html_tag(&after_open[pos..]) {
            if tag.name == tag_name {
                if tag.is_closing {
                    depth = depth.saturating_sub(1);

                    if depth == 0 {
                        return Some((pos, pos + tag.end_pos));
                    }
                } else if !tag.is_self_closing {
                    depth += 1;
                }
            }

            pos += tag.end_pos;
        } else {
            pos += 1;
        }
    }

    None
}

/// 静默剔除 HTML 注释与危险标签（`<script>` / `<style>` / `<iframe>` / `<object>` / `<embed>` / `<form>`）。
pub fn strip_comments_and_dangerous_html(input: &str) -> String {
    if !input.contains('<') {
        return input.to_owned();
    }

    let mut out = String::with_capacity(input.len());
    let mut pos = 0;

    while pos < input.len() {
        let Some(rel_lt) = input[pos..].find('<') else {
            out.push_str(&input[pos..]);
            break;
        };

        out.push_str(&input[pos..pos + rel_lt]);
        pos += rel_lt;

        if input[pos..].starts_with("<!--") {
            if let Some(end_comment) = input[pos + 4..].find("-->") {
                pos += 4 + end_comment + 3;
            } else {
                // 未闭合注释丢弃到末尾
                break;
            }

            continue;
        }

        if let Some(tag) = parse_html_tag(&input[pos..])
            && is_dangerous_tag(&tag.name)
        {
            if tag.is_closing || tag.is_self_closing {
                pos += tag.end_pos;
                continue;
            }

            let after_open = &input[pos + tag.end_pos..];

            if let Some((_, after_close)) = find_matching_closing_tag(after_open, &tag.name) {
                pos += tag.end_pos + after_close;
            } else {
                // 未闭合危险标签整段丢弃
                break;
            }

            continue;
        }

        out.push('<');
        pos += 1;
    }

    out
}

/// 从 `<img>` 标签提取安全校验与上下文补全后的图片属性。
pub fn image_attrs_from_tag(
    tag: &HtmlTag,
    context: Option<&MarkdownContext>,
) -> Option<HtmlImageAttrs> {
    if tag.name != "img" || tag.is_closing {
        return None;
    }

    let raw_src = attr_value(&tag.attrs, "src")?;
    let safe_src = sanitize_url(raw_src)?;
    let url = resolve_url(&safe_src, context, true);
    let alt = attr_value(&tag.attrs, "alt").unwrap_or("").to_owned();
    let title = attr_value(&tag.attrs, "title")
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let width = attr_value(&tag.attrs, "width").and_then(parse_dimension);
    let height = attr_value(&tag.attrs, "height").and_then(parse_dimension);

    Some(HtmlImageAttrs {
        url,
        alt,
        title,
        width,
        height,
    })
}

/// 从 `<picture>` 片段内部查找第一个合法 `<img>`。
pub fn extract_image_from_picture(
    inner: &str,
    context: Option<&MarkdownContext>,
) -> Option<HtmlImageAttrs> {
    let mut pos = 0;

    while pos < inner.len() {
        let Some(rel_lt) = inner[pos..].find('<') else {
            break;
        };

        pos += rel_lt;

        if let Some(tag) = parse_html_tag(&inner[pos..]) {
            if tag.name == "img"
                && !tag.is_closing
                && let Some(attrs) = image_attrs_from_tag(&tag, context)
            {
                return Some(attrs);
            }

            pos += tag.end_pos;
        } else {
            pos += 1;
        }
    }

    None
}

/// 尝试在文本行流起始位置解析块级 HTML 元素，成功时返回 `(块列表, 消耗字节数)`。
pub fn try_parse_html_block(
    input: &str,
    state: &mut ParseState<'_>,
) -> Option<(Vec<MarkdownBlock>, usize)> {
    let trimmed_start = input.trim_start_matches([' ', '\t']);
    let leading_spaces = input.len() - trimmed_start.len();

    if leading_spaces > 3 || !trimmed_start.starts_with('<') {
        return None;
    }

    // 静默剔除注释块
    if let Some(after_comment_open) = trimmed_start.strip_prefix("<!--") {
        let consumed_in_trimmed = if let Some(end_comment) = after_comment_open.find("-->") {
            let after_comment = 4 + end_comment + 3;
            let rest_line = trimmed_start[after_comment..]
                .find('\n')
                .map_or(trimmed_start.len(), |nl| after_comment + nl + 1);

            if trimmed_start[after_comment..rest_line].trim().is_empty() {
                rest_line
            } else {
                after_comment
            }
        } else {
            trimmed_start.len()
        };

        return Some((Vec::new(), leading_spaces + consumed_in_trimmed));
    }

    let tag = parse_html_tag(trimmed_start)?;

    if tag.is_closing {
        // 游离闭合标签直接跳过该行
        let line_end = trimmed_start
            .find('\n')
            .map_or(trimmed_start.len(), |nl| nl + 1);

        if trimmed_start[..line_end].trim() == trimmed_start[..tag.end_pos].trim() {
            return Some((Vec::new(), leading_spaces + line_end));
        }

        return None;
    }

    // 危险标签整块丢弃
    if is_dangerous_tag(&tag.name) {
        if tag.is_self_closing {
            return Some((Vec::new(), leading_spaces + tag.end_pos));
        }

        let after_open = &trimmed_start[tag.end_pos..];
        let consumed =
            if let Some((_, after_close)) = find_matching_closing_tag(after_open, &tag.name) {
                tag.end_pos + after_close
            } else {
                trimmed_start.len()
            };

        return Some((Vec::new(), leading_spaces + consumed));
    }

    match tag.name.as_str() {
        "hr" => {
            let rest = &trimmed_start[tag.end_pos..];

            if rest.lines().next().unwrap_or("").trim().is_empty() {
                let line_end = trimmed_start
                    .find('\n')
                    .map_or(trimmed_start.len(), |nl| nl + 1);

                return Some((
                    vec![MarkdownBlock::ThematicBreak],
                    leading_spaces + line_end,
                ));
            }

            None
        }

        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag.name[1..].parse::<u8>().unwrap_or(1);
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, &tag.name)?;
            let inner = &after_open[..inner_end];
            let content = parse_inlines_with_state(inner.trim(), state);
            let id = state.allocate_heading_id(attr_value(&tag.attrs, "id"), &content);

            Some((
                vec![MarkdownBlock::Heading { level, id, content }],
                leading_spaces + tag.end_pos + after_close,
            ))
        }

        "pre" => {
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "pre")?;
            let inner = &after_open[..inner_end];
            let block = parse_html_pre_block(inner);

            Some((vec![block], leading_spaces + tag.end_pos + after_close))
        }

        "blockquote" => {
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "blockquote")?;
            let inner = &after_open[..inner_end];
            let blocks = parse_blocks_with_state(inner, state);

            Some((
                vec![MarkdownBlock::BlockQuote { blocks }],
                leading_spaces + tag.end_pos + after_close,
            ))
        }

        "details" => {
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "details")?;
            let inner = &after_open[..inner_end];
            let is_open = has_attr(&tag.attrs, "open");
            let block = parse_html_details_block(inner, is_open, state);

            Some((vec![block], leading_spaces + tag.end_pos + after_close))
        }

        "table" => {
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "table")?;
            let inner = &after_open[..inner_end];

            if let Some(table) = parse_html_table_block(inner, state) {
                return Some((vec![table], leading_spaces + tag.end_pos + after_close));
            }

            Some((Vec::new(), leading_spaces + tag.end_pos + after_close))
        }

        "ul" | "ol" => {
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, &tag.name)?;
            let inner = &after_open[..inner_end];
            let ordered = tag.name == "ol";
            let start = attr_value(&tag.attrs, "start")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(1);
            let list = parse_html_list_block(inner, ordered, start, state);

            Some((vec![list], leading_spaces + tag.end_pos + after_close))
        }

        "dl" => {
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "dl")?;
            let inner = &after_open[..inner_end];
            let dl = parse_html_dl_block(inner, state);

            Some((vec![dl], leading_spaces + tag.end_pos + after_close))
        }

        "picture" => {
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "picture")?;
            let inner = &after_open[..inner_end];
            let rest_of_line = trimmed_start[tag.end_pos + after_close..]
                .lines()
                .next()
                .unwrap_or("")
                .trim();

            if !rest_of_line.is_empty() {
                return None;
            }

            let blocks = extract_image_from_picture(inner, state.context)
                .map(|img| {
                    vec![MarkdownBlock::Image {
                        url: img.url,
                        alt: img.alt,
                        title: img.title,
                        width: img.width,
                        height: img.height,
                        link_url: None,
                        align: None,
                    }]
                })
                .unwrap_or_default();

            Some((blocks, leading_spaces + tag.end_pos + after_close))
        }

        "img" => {
            let after_tag = &trimmed_start[tag.end_pos..];
            let rest_of_line = after_tag.lines().next().unwrap_or("").trim();

            // 若整行只有这一张 `<img>`，升级为块级图片；否则交给段落行内解析
            if !rest_of_line.is_empty() {
                return None;
            }

            let blocks = image_attrs_from_tag(&tag, state.context)
                .map(|img| {
                    vec![MarkdownBlock::Image {
                        url: img.url,
                        alt: img.alt,
                        title: img.title,
                        width: img.width,
                        height: img.height,
                        link_url: None,
                        align: parse_alignment_from_attrs(&tag.attrs),
                    }]
                })
                .unwrap_or_default();

            Some((blocks, leading_spaces + tag.end_pos))
        }

        "p" => {
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "p")?;
            let inner = &after_open[..inner_end];
            let align = parse_alignment_from_attrs(&tag.attrs);
            let content = parse_inlines_with_state(inner.trim(), state);
            let block = super::block::collapse_single_image_paragraph(align, content);

            Some((vec![block], leading_spaces + tag.end_pos + after_close))
        }

        "div" | "center" | "section" | "article" | "header" | "footer" | "main" | "figure" => {
            let after_open = &trimmed_start[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, &tag.name)?;
            let inner = &after_open[..inner_end];
            let align = if tag.name == "center" {
                Some(MarkdownAlignment::Center)
            } else {
                parse_alignment_from_attrs(&tag.attrs)
            };

            let mut blocks = parse_blocks_with_state(inner, state);

            if let Some(a) = align {
                for block in &mut blocks {
                    match block {
                        MarkdownBlock::Paragraph { align: p_align, .. } if p_align.is_none() => {
                            *p_align = Some(a);
                        }

                        MarkdownBlock::Image { align: i_align, .. } if i_align.is_none() => {
                            *i_align = Some(a);
                        }

                        _ => {}
                    }
                }
            }

            Some((blocks, leading_spaces + tag.end_pos + after_close))
        }

        _ => None,
    }
}

/// 解析 `<pre>` 或 `<pre><code class="language-...">` 为代码块。
fn parse_html_pre_block(inner: &str) -> MarkdownBlock {
    let trimmed = inner.trim();

    if let Some(code_tag) = parse_html_tag(trimmed)
        && code_tag.name == "code"
        && !code_tag.is_closing
    {
        let after_code = &trimmed[code_tag.end_pos..];

        if let Some((inner_end, _)) = find_matching_closing_tag(after_code, "code") {
            let language = attr_value(&code_tag.attrs, "class").and_then(|classes| {
                classes
                    .split_whitespace()
                    .find_map(|c| {
                        c.strip_prefix("language-")
                            .or_else(|| c.strip_prefix("lang-"))
                    })
                    .map(str::to_owned)
            });

            let code = decode_html_entities(&after_code[..inner_end]);

            return MarkdownBlock::CodeBlock { language, code };
        }
    }

    MarkdownBlock::CodeBlock {
        language: None,
        code: decode_html_entities(inner.trim_matches('\n')),
    }
}

/// 解析 `<details>` 折叠块。
fn parse_html_details_block(
    inner: &str,
    is_open: bool,
    state: &mut ParseState<'_>,
) -> MarkdownBlock {
    let mut summary = Vec::new();
    let mut body_parts = String::with_capacity(inner.len());
    let mut pos = 0;
    let mut found_summary = false;

    while pos < inner.len() {
        let Some(rel_lt) = inner[pos..].find('<') else {
            body_parts.push_str(&inner[pos..]);
            break;
        };

        body_parts.push_str(&inner[pos..pos + rel_lt]);
        pos += rel_lt;

        if !found_summary
            && let Some(tag) = parse_html_tag(&inner[pos..])
            && tag.name == "summary"
            && !tag.is_closing
        {
            let after_open = &inner[pos + tag.end_pos..];

            if let Some((inner_end, after_close)) = find_matching_closing_tag(after_open, "summary")
            {
                let summary_raw = after_open[..inner_end].trim();

                summary = parse_inlines_with_state(summary_raw, state);
                found_summary = true;
                pos += tag.end_pos + after_close;
                continue;
            }
        }

        // 若遇到内层嵌套 `<details>`，整段保留给外层体部再由递归块解析处理
        if let Some(tag) = parse_html_tag(&inner[pos..])
            && tag.name == "details"
            && !tag.is_closing
            && let Some((_, after_close)) =
                find_matching_closing_tag(&inner[pos + tag.end_pos..], "details")
        {
            let end = pos + tag.end_pos + after_close;

            body_parts.push_str(&inner[pos..end]);
            pos = end;
            continue;
        }

        body_parts.push('<');
        pos += 1;
    }

    let blocks = parse_blocks_with_state(&body_parts, state);

    MarkdownBlock::Details {
        summary,
        blocks,
        is_open,
    }
}

/// 解析 HTML `<table>` 为 `MarkdownBlock::Table`。
fn parse_html_table_block(inner: &str, state: &mut ParseState<'_>) -> Option<MarkdownBlock> {
    let mut header_row: Option<Vec<(Vec<MarkdownInline>, MarkdownAlignment)>> = None;
    let mut body_rows: Vec<Vec<(Vec<MarkdownInline>, MarkdownAlignment)>> = Vec::new();
    let mut pos = 0;
    let mut in_thead = false;

    while pos < inner.len() {
        let Some(rel_lt) = inner[pos..].find('<') else {
            break;
        };

        pos += rel_lt;

        if inner[pos..].starts_with("<!--") {
            if let Some(end_c) = inner[pos + 4..].find("-->") {
                pos += 4 + end_c + 3;
                continue;
            }

            break;
        }

        let Some(tag) = parse_html_tag(&inner[pos..]) else {
            pos += 1;
            continue;
        };

        match tag.name.as_str() {
            "thead" => {
                in_thead = !tag.is_closing;
                pos += tag.end_pos;
            }

            "tr" if !tag.is_closing => {
                let after_tr = &inner[pos + tag.end_pos..];

                if let Some((tr_end, after_close)) = find_matching_closing_tag(after_tr, "tr") {
                    let tr_inner = &after_tr[..tr_end];
                    let (cells, all_th) = parse_html_table_row(tr_inner, state);

                    if !cells.is_empty() {
                        if header_row.is_none() && (in_thead || (body_rows.is_empty() && all_th)) {
                            header_row = Some(cells);
                        } else {
                            body_rows.push(cells);
                        }
                    }

                    pos += tag.end_pos + after_close;
                    continue;
                }

                pos += tag.end_pos;
            }

            _ => {
                pos += tag.end_pos;
            }
        }
    }

    let col_count = header_row
        .as_ref()
        .map(Vec::len)
        .into_iter()
        .chain(body_rows.iter().map(Vec::len))
        .max()
        .unwrap_or(0);

    if col_count == 0 {
        return None;
    }

    let mut alignments = vec![MarkdownAlignment::None; col_count];

    if let Some(ref headers) = header_row {
        for (idx, (_, align)) in headers.iter().enumerate() {
            if *align != MarkdownAlignment::None {
                alignments[idx] = *align;
            }
        }
    } else if let Some(first_row) = body_rows.first() {
        for (idx, (_, align)) in first_row.iter().enumerate() {
            if *align != MarkdownAlignment::None {
                alignments[idx] = *align;
            }
        }
    }

    let mut headers: Vec<Vec<MarkdownInline>> = header_row
        .map(|row| row.into_iter().map(|(inlines, _)| inlines).collect())
        .unwrap_or_default();

    if !headers.is_empty() {
        headers.resize_with(col_count, Vec::new);
    }

    let rows: Vec<Vec<Vec<MarkdownInline>>> = body_rows
        .into_iter()
        .map(|row| {
            let mut r: Vec<Vec<MarkdownInline>> =
                row.into_iter().map(|(inlines, _)| inlines).collect();

            r.resize_with(col_count, Vec::new);
            r
        })
        .collect();

    Some(MarkdownBlock::Table {
        alignments,
        headers,
        rows,
    })
}

/// 解析单个 `<tr>` 中的 `<th>` / `<td>` 单元格。
fn parse_html_table_row(
    tr_inner: &str,
    state: &mut ParseState<'_>,
) -> (Vec<(Vec<MarkdownInline>, MarkdownAlignment)>, bool) {
    let mut cells = Vec::new();
    let mut all_th = true;
    let mut pos = 0;

    while pos < tr_inner.len() {
        let Some(rel_lt) = tr_inner[pos..].find('<') else {
            break;
        };

        pos += rel_lt;

        let Some(tag) = parse_html_tag(&tr_inner[pos..]) else {
            pos += 1;
            continue;
        };

        if (tag.name == "th" || tag.name == "td") && !tag.is_closing {
            if tag.name == "td" {
                all_th = false;
            }

            let after_cell = &tr_inner[pos + tag.end_pos..];

            if let Some((cell_end, after_close)) = find_matching_closing_tag(after_cell, &tag.name)
            {
                let cell_raw = after_cell[..cell_end].trim();
                let align =
                    parse_alignment_from_attrs(&tag.attrs).unwrap_or(MarkdownAlignment::None);
                let inlines = parse_inlines_with_state(cell_raw, state);

                cells.push((inlines, align));
                pos += tag.end_pos + after_close;
                continue;
            }
        }

        pos += tag.end_pos;
    }

    let is_all_th = all_th && !cells.is_empty();

    (cells, is_all_th)
}

/// 解析 HTML `<ul>` / `<ol>` 为 `MarkdownBlock::List`。
fn parse_html_list_block(
    inner: &str,
    ordered: bool,
    start: u32,
    state: &mut ParseState<'_>,
) -> MarkdownBlock {
    let mut items = Vec::new();
    let mut pos = 0;

    while pos < inner.len() {
        let Some(rel_lt) = inner[pos..].find('<') else {
            break;
        };

        pos += rel_lt;

        let Some(tag) = parse_html_tag(&inner[pos..]) else {
            pos += 1;
            continue;
        };

        if tag.name == "li" && !tag.is_closing {
            let after_li = &inner[pos + tag.end_pos..];

            if let Some((li_end, after_close)) = find_matching_closing_tag(after_li, "li") {
                let li_raw = after_li[..li_end].trim();
                let (checked, cleaned_li) = extract_html_checkbox(li_raw);
                let blocks = parse_blocks_with_state(cleaned_li, state);

                items.push(MarkdownListItem { checked, blocks });
                pos += tag.end_pos + after_close;
                continue;
            }
        }

        pos += tag.end_pos;
    }

    MarkdownBlock::List {
        ordered,
        start,
        items,
    }
}

/// 检查 HTML `<li>` 开头是否包含任务列表 `<input type="checkbox">`。
fn extract_html_checkbox(li_raw: &str) -> (Option<bool>, &str) {
    let trimmed = li_raw.trim_start();

    if let Some(tag) = parse_html_tag(trimmed)
        && tag.name == "input"
        && attr_value(&tag.attrs, "type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox"))
    {
        let checked = has_attr(&tag.attrs, "checked");

        return (Some(checked), trimmed[tag.end_pos..].trim_start());
    }

    (None, li_raw)
}

/// 解析 HTML `<dl><dt><dd>` 为 `MarkdownBlock::DefinitionList`。
fn parse_html_dl_block(inner: &str, state: &mut ParseState<'_>) -> MarkdownBlock {
    let mut items: Vec<MarkdownDefinitionItem> = Vec::new();
    let mut pos = 0;

    while pos < inner.len() {
        let Some(rel_lt) = inner[pos..].find('<') else {
            break;
        };

        pos += rel_lt;

        let Some(tag) = parse_html_tag(&inner[pos..]) else {
            pos += 1;
            continue;
        };

        if tag.name == "dt" && !tag.is_closing {
            let after_dt = &inner[pos + tag.end_pos..];

            if let Some((dt_end, after_close)) = find_matching_closing_tag(after_dt, "dt") {
                let term = parse_inlines_with_state(after_dt[..dt_end].trim(), state);

                items.push(MarkdownDefinitionItem {
                    term,
                    definitions: Vec::new(),
                });
                pos += tag.end_pos + after_close;
                continue;
            }
        } else if tag.name == "dd" && !tag.is_closing {
            let after_dd = &inner[pos + tag.end_pos..];

            if let Some((dd_end, after_close)) = find_matching_closing_tag(after_dd, "dd") {
                let blocks = parse_blocks_with_state(after_dd[..dd_end].trim(), state);

                if items.is_empty() {
                    items.push(MarkdownDefinitionItem {
                        term: Vec::new(),
                        definitions: vec![blocks],
                    });
                } else if let Some(last) = items.last_mut() {
                    last.definitions.push(blocks);
                }

                pos += tag.end_pos + after_close;
                continue;
            }
        }

        pos += tag.end_pos;
    }

    MarkdownBlock::DefinitionList { items }
}
