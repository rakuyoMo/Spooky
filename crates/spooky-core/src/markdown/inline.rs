//! 行内 Markdown、GFM / GLFM 扩展语法、色值芯片与平台引用解析。

use unicode_general_category::{GeneralCategory, get_general_category};

use super::ast::{MarkdownContext, MarkdownInline};
use super::block::ParseState;
use super::emoji::replace_emoji_shortcodes;
use super::html::{
    attr_value, decode_html_entities, extract_image_from_picture, find_matching_closing_tag,
    image_attrs_from_tag, is_dangerous_tag, parse_html_tag, resolve_url, sanitize_url,
};
use super::math::render_latex_math;

/// 最大行内递归嵌套深度，防止极端畸形输入栈溢出。
const MAX_INLINE_DEPTH: usize = 32;

/// 规范化链接引用标识（去除首尾空白、折叠内部空白并转为小写）。
pub fn normalize_reference_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut first_word = true;

    for word in label.split_whitespace() {
        if !first_word {
            out.push(' ');
        }

        out.push_str(&word.to_ascii_lowercase());
        first_word = false;
    }

    out
}

/// 提取行内节点序列的纯文本表示，用于标题锚点与目录生成。
pub fn inlines_plain_text(inlines: &[MarkdownInline]) -> String {
    let mut out = String::new();

    append_plain_text(inlines, &mut out);
    out
}

/// 递归追加行内节点的纯文本。
fn append_plain_text(inlines: &[MarkdownInline], out: &mut String) {
    for node in inlines {
        match node {
            MarkdownInline::Text { value }
            | MarkdownInline::Code { value, .. }
            | MarkdownInline::Keyboard { value } => {
                out.push_str(value);
            }

            MarkdownInline::SoftBreak | MarkdownInline::HardBreak => {
                out.push(' ');
            }

            MarkdownInline::Math { rendered, .. } => {
                out.push_str(rendered);
            }

            MarkdownInline::Image { alt, .. } => {
                out.push_str(alt);
            }

            MarkdownInline::Emphasis { content }
            | MarkdownInline::Strong { content }
            | MarkdownInline::Strikethrough { content }
            | MarkdownInline::Underline { content }
            | MarkdownInline::Highlight { content }
            | MarkdownInline::Superscript { content }
            | MarkdownInline::Subscript { content }
            | MarkdownInline::Link { content, .. } => {
                append_plain_text(content, out);
            }

            MarkdownInline::FootnoteReference { .. } => {}
        }
    }
}

/// 从行内代码内容中提取并归一化十六进制颜色芯片（`#rrggbb` 或 `#rrggbbaa`）。
pub fn extract_color_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();

    if let Some(hex) = trimmed.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }

        return match hex.len() {
            3 => {
                let bytes = hex.as_bytes();
                let r = char::from(bytes[0]).to_ascii_lowercase();
                let g = char::from(bytes[1]).to_ascii_lowercase();
                let b = char::from(bytes[2]).to_ascii_lowercase();

                Some(format!("#{r}{r}{g}{g}{b}{b}"))
            }

            6 => Some(format!("#{}", hex.to_ascii_lowercase())),

            8 => Some(format!("#{}", hex.to_ascii_lowercase())),

            _ => None,
        };
    }

    let lower = trimmed.to_ascii_lowercase();

    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return parse_rgb_color(inner, true);
    }

    if let Some(inner) = lower.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        return parse_rgb_color(inner, false);
    }

    if let Some(inner) = lower
        .strip_prefix("hsla(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return parse_hsl_color(inner, true);
    }

    if let Some(inner) = lower.strip_prefix("hsl(").and_then(|s| s.strip_suffix(')')) {
        return parse_hsl_color(inner, false);
    }

    None
}

/// 解析 `rgb(...)` 与 `rgba(...)` 颜色表达。
fn parse_rgb_color(inner: &str, force_alpha: bool) -> Option<String> {
    let (rgb_part, slash_alpha) = split_color_alpha(inner);
    let parts = split_color_channels(rgb_part);

    let (r, g, b, alpha_opt) = match parts.len() {
        3 => (
            parse_rgb_channel(parts[0])?,
            parse_rgb_channel(parts[1])?,
            parse_rgb_channel(parts[2])?,
            match slash_alpha {
                Some(a) => Some(parse_alpha_channel(a)?),
                None => None,
            },
        ),

        4 if slash_alpha.is_none() => (
            parse_rgb_channel(parts[0])?,
            parse_rgb_channel(parts[1])?,
            parse_rgb_channel(parts[2])?,
            Some(parse_alpha_channel(parts[3])?),
        ),

        _ => return None,
    };

    if let Some(alpha) = alpha_opt {
        Some(format!("#{r:02x}{g:02x}{b:02x}{alpha:02x}"))
    } else if force_alpha {
        None
    } else {
        Some(format!("#{r:02x}{g:02x}{b:02x}"))
    }
}

/// 解析 `hsl(...)` 与 `hsla(...)` 颜色表达。
fn parse_hsl_color(inner: &str, force_alpha: bool) -> Option<String> {
    let (hsl_part, slash_alpha) = split_color_alpha(inner);
    let parts = split_color_channels(hsl_part);

    let (h, s, l, alpha_opt) = match parts.len() {
        3 => (
            parse_hue_degrees(parts[0])?,
            parse_percentage_unit(parts[1])?,
            parse_percentage_unit(parts[2])?,
            match slash_alpha {
                Some(a) => Some(parse_alpha_channel(a)?),
                None => None,
            },
        ),

        4 if slash_alpha.is_none() => (
            parse_hue_degrees(parts[0])?,
            parse_percentage_unit(parts[1])?,
            parse_percentage_unit(parts[2])?,
            Some(parse_alpha_channel(parts[3])?),
        ),

        _ => return None,
    };

    let (r, g, b) = hsl_to_rgb(h, s, l);

    if let Some(alpha) = alpha_opt {
        Some(format!("#{r:02x}{g:02x}{b:02x}{alpha:02x}"))
    } else if force_alpha {
        None
    } else {
        Some(format!("#{r:02x}{g:02x}{b:02x}"))
    }
}

/// 拆分 CSS 颜色字符串中的 `/` 透明度部分。
fn split_color_alpha(inner: &str) -> (&str, Option<&str>) {
    if let Some((left, right)) = inner.split_once('/') {
        (left.trim(), Some(right.trim()))
    } else {
        (inner.trim(), None)
    }
}

/// 拆分逗号分隔或空白分隔的颜色通道参数。
fn split_color_channels(part: &str) -> Vec<&str> {
    if part.contains(',') {
        part.split(',').map(str::trim).collect()
    } else {
        part.split_whitespace().collect()
    }
}

/// 解析单个 RGB 通道（`0..=255` 或 `0%..=100%`）。
fn parse_rgb_channel(raw: &str) -> Option<u8> {
    if let Some(pct_str) = raw.strip_suffix('%') {
        let pct = pct_str.trim().parse::<f64>().ok()?;

        if !(0.0..=100.0).contains(&pct) {
            return None;
        }

        return Some(((pct / 100.0) * 255.0).round() as u8);
    }

    let val = raw.parse::<u16>().ok()?;

    if val > 255 {
        return None;
    }

    Some(val as u8)
}

/// 解析透明度通道（`0.0..=1.0` 或 `0%..=100%`）。
fn parse_alpha_channel(raw: &str) -> Option<u8> {
    if let Some(pct_str) = raw.strip_suffix('%') {
        let pct = pct_str.trim().parse::<f64>().ok()?;

        if !(0.0..=100.0).contains(&pct) {
            return None;
        }

        return Some(((pct / 100.0) * 255.0).round() as u8);
    }

    let val = raw.parse::<f64>().ok()?;

    if !(0.0..=1.0).contains(&val) {
        return None;
    }

    Some((val * 255.0).round() as u8)
}

/// 解析色相角度（支持 `deg` 后缀）。
fn parse_hue_degrees(raw: &str) -> Option<f64> {
    let cleaned = raw.trim().strip_suffix("deg").unwrap_or(raw.trim());
    let deg = cleaned.parse::<f64>().ok()?;

    if !deg.is_finite() {
        return None;
    }

    Some(deg.rem_euclid(360.0))
}

/// 解析百分比并归一化到 `0.0..=1.0`。
fn parse_percentage_unit(raw: &str) -> Option<f64> {
    let pct_str = raw.trim().strip_suffix('%')?;
    let pct = pct_str.trim().parse::<f64>().ok()?;

    if !(0.0..=100.0).contains(&pct) {
        return None;
    }

    Some(pct / 100.0)
}

/// 将 HSL 分量转换为 8-bit sRGB 三元组。
fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h_prime = h / 60.0;
    let x = c * (1.0 - (h_prime % 2.0 - 1.0).abs());

    let (r1, g1, b1) = if (0.0..1.0).contains(&h_prime) {
        (c, x, 0.0)
    } else if (1.0..2.0).contains(&h_prime) {
        (x, c, 0.0)
    } else if (2.0..3.0).contains(&h_prime) {
        (0.0, c, x)
    } else if (3.0..4.0).contains(&h_prime) {
        (0.0, x, c)
    } else if (4.0..5.0).contains(&h_prime) {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };

    let m = l - c / 2.0;
    let r = ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;

    (r, g, b)
}

/// 解析一段完整的行内 Markdown 文本，并执行自动链接、平台引用与 Emoji 短码替换。
pub fn parse_inlines_with_state(input: &str, state: &mut ParseState<'_>) -> Vec<MarkdownInline> {
    let raw_nodes = parse_inlines_raw(input, state, 0);
    let mut expanded = Vec::with_capacity(raw_nodes.len());

    post_process_inlines(raw_nodes, state.context, false, &mut expanded);
    coalesce_text_nodes(expanded)
}

/// 扫描行内标记并应用 CommonMark 定界符栈（不执行裸链接与 Emoji 二次替换）。
fn parse_inlines_raw(input: &str, state: &mut ParseState<'_>, depth: usize) -> Vec<MarkdownInline> {
    if input.is_empty() {
        return Vec::new();
    }

    if depth >= MAX_INLINE_DEPTH {
        return vec![MarkdownInline::Text {
            value: input.to_owned(),
        }];
    }

    let tokens = tokenize_inlines(input, state, depth);

    resolve_delimiters(tokens)
}

/// 行内定界符类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DelimKind {
    /// `*` / `**`
    Asterisk,

    /// `_` / `__`
    Underscore,

    /// `~~`
    DoubleTilde,

    /// `~`
    SingleTilde,

    /// `^`
    Caret,
}

/// 行内扫描生成的中间流元素。
#[derive(Debug, Clone)]
enum InlineToken {
    /// 已归约的 AST 节点。
    Node(MarkdownInline),

    /// 字面文本。
    Text(String),

    /// 强调/删除线/上下标定界符。
    Delim {
        /// 定界符类别。
        kind: DelimKind,

        /// 当前剩余定界符字符个数。
        count: usize,

        /// 能否作为左开定界符。
        can_open: bool,

        /// 能否作为右闭定界符。
        can_close: bool,

        /// 原始定界符字符。
        ch: char,
    },
}

/// 扫描行内输入，优先识别转义、反引号代码、数学公式、HTML、自动链接与 `[...]` 链接/图片。
fn tokenize_inlines(input: &str, state: &mut ParseState<'_>, depth: usize) -> Vec<InlineToken> {
    let mut tokens: Vec<InlineToken> = Vec::new();
    let bytes = input.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        let ch = input[pos..].chars().next().unwrap_or('\0');

        match ch {
            '\\' => {
                if pos + 1 < bytes.len() && bytes[pos + 1] == b'\n' {
                    trim_trailing_spaces_in_tokens(&mut tokens);
                    tokens.push(InlineToken::Node(MarkdownInline::HardBreak));
                    pos += 2;
                    continue;
                }

                if pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_punctuation() {
                    push_text_token(&mut tokens, char::from(bytes[pos + 1]).to_string());
                    pos += 2;
                    continue;
                }

                push_text_token(&mut tokens, "\\".to_owned());
                pos += 1;
            }

            '\n' => {
                let trailing_spaces = count_trailing_spaces_in_tokens(&tokens);

                trim_trailing_spaces_in_tokens(&mut tokens);

                if trailing_spaces >= 2 {
                    tokens.push(InlineToken::Node(MarkdownInline::HardBreak));
                } else {
                    tokens.push(InlineToken::Node(MarkdownInline::SoftBreak));
                }

                pos += 1;

                // 跳过续行行首的普通缩进空白
                while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
                    pos += 1;
                }
            }

            '`' => {
                let tick_len = bytes[pos..].iter().take_while(|&&b| b == b'`').count();

                if let Some((code_val, next_pos)) = scan_backtick_code_span(input, pos, tick_len) {
                    let color_hex = extract_color_hex(&code_val);

                    tokens.push(InlineToken::Node(MarkdownInline::Code {
                        value: code_val,
                        color_hex,
                    }));
                    pos = next_pos;
                } else {
                    push_text_token(&mut tokens, "`".repeat(tick_len));
                    pos += tick_len;
                }
            }

            '$' => {
                if let Some((latex, next_pos)) = try_scan_inline_math(input, pos) {
                    let rendered = render_latex_math(&latex);

                    tokens.push(InlineToken::Node(MarkdownInline::Math { latex, rendered }));
                    pos = next_pos;
                } else {
                    push_text_token(&mut tokens, "$".to_owned());
                    pos += 1;
                }
            }

            '<' => {
                if let Some((produced, next_pos)) = try_scan_angle_or_html(input, pos, state, depth)
                {
                    tokens.extend(produced);
                    pos = next_pos;
                } else {
                    push_text_token(&mut tokens, "<".to_owned());
                    pos += 1;
                }
            }

            '!' if bytes.get(pos + 1) == Some(&b'[') => {
                if let Some((node, next_pos)) =
                    try_scan_link_or_image(input, pos, true, state, depth)
                {
                    tokens.push(node);
                    pos = next_pos;
                } else {
                    push_text_token(&mut tokens, "![".to_owned());
                    pos += 2;
                }
            }

            '[' => {
                if let Some((node, next_pos)) =
                    try_scan_link_or_image(input, pos, false, state, depth)
                {
                    tokens.push(node);
                    pos = next_pos;
                } else {
                    push_text_token(&mut tokens, "[".to_owned());
                    pos += 1;
                }
            }

            '*' | '_' | '~' | '^' => {
                let count = input[pos..].chars().take_while(|&c| c == ch).count();
                let next_pos = pos + count * ch.len_utf8();
                let prev_ch = input[..pos].chars().next_back().unwrap_or(' ');
                let next_ch = input[next_pos..].chars().next().unwrap_or(' ');
                let (left_flanking, right_flanking) = compute_flanking(prev_ch, next_ch);
                let prev_punct = is_commonmark_punctuation(prev_ch);
                let next_punct = is_commonmark_punctuation(next_ch);

                match ch {
                    '*' => {
                        tokens.push(InlineToken::Delim {
                            kind: DelimKind::Asterisk,
                            count,
                            can_open: left_flanking,
                            can_close: right_flanking,
                            ch,
                        });
                    }

                    '_' => {
                        tokens.push(InlineToken::Delim {
                            kind: DelimKind::Underscore,
                            count,
                            can_open: left_flanking && (!right_flanking || prev_punct),
                            can_close: right_flanking && (!left_flanking || next_punct),
                            ch,
                        });
                    }

                    '~' => {
                        if count == 2 {
                            tokens.push(InlineToken::Delim {
                                kind: DelimKind::DoubleTilde,
                                count: 2,
                                can_open: left_flanking,
                                can_close: right_flanking,
                                ch,
                            });
                        } else if count == 1 {
                            tokens.push(InlineToken::Delim {
                                kind: DelimKind::SingleTilde,
                                count: 1,
                                can_open: left_flanking,
                                can_close: right_flanking,
                                ch,
                            });
                        } else {
                            push_text_token(&mut tokens, "~".repeat(count));
                        }
                    }

                    '^' => {
                        if count == 1 {
                            tokens.push(InlineToken::Delim {
                                kind: DelimKind::Caret,
                                count: 1,
                                can_open: left_flanking,
                                can_close: right_flanking,
                                ch,
                            });
                        } else {
                            push_text_token(&mut tokens, "^".repeat(count));
                        }
                    }

                    _ => {}
                }

                pos = next_pos;
            }

            '&' => {
                // 扫描行内 HTML 实体
                let max_end = (pos + 32).min(bytes.len());

                if let Some(semi) = bytes[pos + 1..max_end].iter().position(|&b| b == b';') {
                    let raw_entity = &input[pos..pos + 1 + semi + 1];
                    let decoded = decode_html_entities(raw_entity);

                    if decoded != raw_entity {
                        push_text_token(&mut tokens, decoded);
                        pos += 1 + semi + 1;
                        continue;
                    }
                }

                push_text_token(&mut tokens, "&".to_owned());
                pos += 1;
            }

            _ => {
                let start = pos;

                pos += ch.len_utf8();

                while pos < bytes.len() {
                    let b = bytes[pos];

                    if matches!(
                        b,
                        b'\\'
                            | b'\n'
                            | b'`'
                            | b'$'
                            | b'<'
                            | b'!'
                            | b'['
                            | b'*'
                            | b'_'
                            | b'~'
                            | b'^'
                            | b'&'
                    ) {
                        break;
                    }

                    pos += 1;
                }

                push_text_token(&mut tokens, input[start..pos].to_owned());
            }
        }
    }

    tokens
}

/// 扫描成对多反引号行内代码片段，按 CommonMark 规则清理换行与首尾单空格。
fn scan_backtick_code_span(input: &str, start: usize, tick_len: usize) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut pos = start + tick_len;

    while pos < bytes.len() {
        if bytes[pos] == b'`' {
            let run = bytes[pos..].iter().take_while(|&&b| b == b'`').count();

            if run == tick_len {
                let raw = &input[start + tick_len..pos];
                let normalized = normalize_code_span_content(raw);

                return Some((normalized, pos + run));
            }

            pos += run;
        } else {
            pos += 1;
        }
    }

    None
}

/// 按 CommonMark 规范折叠代码片段内部换行并剥离首尾成对空格。
fn normalize_code_span_content(raw: &str) -> String {
    let replaced: String = raw
        .chars()
        .map(|ch| if ch == '\n' { ' ' } else { ch })
        .collect();

    if replaced.len() >= 2
        && replaced.starts_with(' ')
        && replaced.ends_with(' ')
        && replaced.bytes().any(|b| b != b' ')
    {
        return replaced[1..replaced.len() - 1].to_owned();
    }

    replaced
}

/// 扫描 `$...$` 与 GitHub `` $`...`$ `` 行内数学公式，严格避免误伤货币金额。
fn try_scan_inline_math(input: &str, start: usize) -> Option<(String, usize)> {
    let bytes = input.as_bytes();

    // 若前一个字符也是 `$`，避免将 `$$` 拆成空行内公式
    if start > 0 && bytes[start - 1] == b'$' {
        return None;
    }

    // 优先尝试 GitHub `` $`...`$ `` 写法
    if bytes.get(start + 1) == Some(&b'`') {
        let tick_start = start + 1;
        let tick_len = bytes[tick_start..]
            .iter()
            .take_while(|&&b| b == b'`')
            .count();
        let mut pos = tick_start + tick_len;

        while pos < bytes.len() {
            if bytes[pos] == b'\n' && bytes.get(pos + 1) == Some(&b'\n') {
                break;
            }

            if bytes[pos] == b'`' {
                let run = bytes[pos..].iter().take_while(|&&b| b == b'`').count();

                if run == tick_len && bytes.get(pos + run) == Some(&b'$') {
                    let latex = input[tick_start + tick_len..pos].trim().to_owned();

                    if !latex.is_empty() {
                        return Some((latex, pos + run + 1));
                    }

                    return None;
                }

                pos += run;
            } else {
                pos += 1;
            }
        }
    }

    // 排除 `$$` 块级语法或 `$` 后紧跟空白的情况
    let after_dollar = bytes.get(start + 1).copied()?;

    if after_dollar == b'$' || after_dollar.is_ascii_whitespace() {
        return None;
    }

    let mut pos = start + 1;

    while pos < bytes.len() {
        if bytes[pos] == b'\\' {
            pos += 2;
            continue;
        }

        if bytes[pos] == b'\n' && bytes.get(pos + 1) == Some(&b'\n') {
            return None;
        }

        if bytes[pos] == b'$' {
            // 排除 `$$`
            if bytes.get(pos + 1) == Some(&b'$') {
                pos += 2;
                continue;
            }

            // 结束 `$` 前不能是空白，且其后不能紧跟数字（如 `$5 and $10` / `$5-$10`）
            let prev_is_ws = bytes[pos - 1].is_ascii_whitespace();
            let next_is_digit = bytes.get(pos + 1).is_some_and(u8::is_ascii_digit);

            if !prev_is_ws && !next_is_digit {
                let latex = input[start + 1..pos].trim().to_owned();

                if !latex.is_empty() {
                    return Some((latex, pos + 1));
                }
            }

            return None;
        }

        pos += 1;
    }

    None
}

/// 扫描 `<https://...>`、`<user@host>` 自动链接或行内 HTML 标签/注释。
fn try_scan_angle_or_html(
    input: &str,
    start: usize,
    state: &mut ParseState<'_>,
    depth: usize,
) -> Option<(Vec<InlineToken>, usize)> {
    let rest = &input[start..];

    // 静默剔除行内 HTML 注释
    if let Some(after_comment_open) = rest.strip_prefix("<!--") {
        let end_pos = after_comment_open
            .find("-->")
            .map_or(rest.len(), |offset| 4 + offset + 3);

        return Some((Vec::new(), start + end_pos));
    }

    // 尝试 `<url>` / `<email>` 自动链接
    if let Some(gt_offset) = rest[1..].find('>') {
        let candidate = &rest[1..1 + gt_offset];

        if !candidate.is_empty()
            && !candidate.contains('<')
            && !candidate.chars().any(char::is_whitespace)
        {
            if is_autolink_uri(candidate) {
                if let Some(safe_url) = sanitize_url(candidate) {
                    let resolved = resolve_url(&safe_url, state.context, false);

                    return Some((
                        vec![InlineToken::Node(MarkdownInline::Link {
                            url: resolved,
                            title: None,
                            content: vec![MarkdownInline::Text {
                                value: candidate.to_owned(),
                            }],
                        })],
                        start + 1 + gt_offset + 1,
                    ));
                }

                // 不安全协议（如 `<javascript:...>`）仅保留纯文本，不生成链接
                return Some((
                    vec![InlineToken::Text(format!("<{candidate}>"))],
                    start + 1 + gt_offset + 1,
                ));
            }

            if is_valid_email(candidate) {
                return Some((
                    vec![InlineToken::Node(MarkdownInline::Link {
                        url: format!("mailto:{candidate}"),
                        title: None,
                        content: vec![MarkdownInline::Text {
                            value: candidate.to_owned(),
                        }],
                    })],
                    start + 1 + gt_offset + 1,
                ));
            }
        }
    }

    // 解析行内 HTML 标签
    let tag = parse_html_tag(rest)?;

    if tag.is_closing {
        // 游离闭合标签直接跳过
        return Some((Vec::new(), start + tag.end_pos));
    }

    if is_dangerous_tag(&tag.name) {
        if tag.is_self_closing {
            return Some((Vec::new(), start + tag.end_pos));
        }

        let after_open = &rest[tag.end_pos..];
        let consumed = find_matching_closing_tag(after_open, &tag.name)
            .map_or(rest.len(), |(_, after_close)| tag.end_pos + after_close);

        return Some((Vec::new(), start + consumed));
    }

    match tag.name.as_str() {
        "br" => Some((
            vec![InlineToken::Node(MarkdownInline::HardBreak)],
            start + tag.end_pos,
        )),

        "img" => {
            let tokens = image_attrs_from_tag(&tag, state.context)
                .map(|img| {
                    vec![InlineToken::Node(MarkdownInline::Image {
                        url: img.url,
                        alt: img.alt,
                        title: img.title,
                        width: img.width,
                        height: img.height,
                    })]
                })
                .unwrap_or_default();

            Some((tokens, start + tag.end_pos))
        }

        "picture" => {
            let after_open = &rest[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "picture")?;
            let tokens = extract_image_from_picture(&after_open[..inner_end], state.context)
                .map(|img| {
                    vec![InlineToken::Node(MarkdownInline::Image {
                        url: img.url,
                        alt: img.alt,
                        title: img.title,
                        width: img.width,
                        height: img.height,
                    })]
                })
                .unwrap_or_default();

            Some((tokens, start + tag.end_pos + after_close))
        }

        "kbd" => {
            let after_open = &rest[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "kbd")?;
            let value = decode_html_entities(&after_open[..inner_end]);

            Some((
                vec![InlineToken::Node(MarkdownInline::Keyboard { value })],
                start + tag.end_pos + after_close,
            ))
        }

        "code" => {
            let after_open = &rest[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "code")?;
            let value = decode_html_entities(&after_open[..inner_end]);
            let color_hex = extract_color_hex(&value);

            Some((
                vec![InlineToken::Node(MarkdownInline::Code { value, color_hex })],
                start + tag.end_pos + after_close,
            ))
        }

        "em" | "i" | "strong" | "b" | "s" | "del" | "strike" | "u" | "ins" | "mark" | "sup"
        | "sub" => {
            let after_open = &rest[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, &tag.name)?;
            let inner = parse_inlines_raw(&after_open[..inner_end], state, depth + 1);
            let wrapped = match tag.name.as_str() {
                "em" | "i" => MarkdownInline::Emphasis { content: inner },
                "strong" | "b" => MarkdownInline::Strong { content: inner },
                "s" | "del" | "strike" => MarkdownInline::Strikethrough { content: inner },
                "u" | "ins" => MarkdownInline::Underline { content: inner },
                "mark" => MarkdownInline::Highlight { content: inner },
                "sup" => MarkdownInline::Superscript { content: inner },
                "sub" => MarkdownInline::Subscript { content: inner },
                _ => unreachable!(),
            };

            Some((
                vec![InlineToken::Node(wrapped)],
                start + tag.end_pos + after_close,
            ))
        }

        "a" => {
            let after_open = &rest[tag.end_pos..];
            let (inner_end, after_close) = find_matching_closing_tag(after_open, "a")?;
            let inner = parse_inlines_raw(&after_open[..inner_end], state, depth + 1);

            if let Some(raw_href) = attr_value(&tag.attrs, "href")
                && let Some(safe_href) = sanitize_url(raw_href)
            {
                let resolved = resolve_url(&safe_href, state.context, false);
                let title = attr_value(&tag.attrs, "title")
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned);

                return Some((
                    vec![InlineToken::Node(MarkdownInline::Link {
                        url: resolved,
                        title,
                        content: inner,
                    })],
                    start + tag.end_pos + after_close,
                ));
            }

            // 危险链接剥离 `<a>` 外壳并保留安全文本内容
            let fallback: Vec<InlineToken> = inner.into_iter().map(InlineToken::Node).collect();

            Some((fallback, start + tag.end_pos + after_close))
        }

        "span" | "font" | "small" | "abbr" | "cite" | "q" | "time" | "var" | "samp" => {
            if tag.is_self_closing {
                return Some((Vec::new(), start + tag.end_pos));
            }

            let after_open = &rest[tag.end_pos..];

            if let Some((inner_end, after_close)) = find_matching_closing_tag(after_open, &tag.name)
            {
                let inner = parse_inlines_raw(&after_open[..inner_end], state, depth + 1);
                let tokens = inner.into_iter().map(InlineToken::Node).collect();

                return Some((tokens, start + tag.end_pos + after_close));
            }

            Some((Vec::new(), start + tag.end_pos))
        }

        _ => None,
    }
}

/// 扫描 `[text](url)` / `![alt](url)` / 引用链接 / 脚注引用 `[^id]`。
fn try_scan_link_or_image(
    input: &str,
    start: usize,
    is_image: bool,
    state: &mut ParseState<'_>,
    depth: usize,
) -> Option<(InlineToken, usize)> {
    let bracket_start = if is_image { start + 1 } else { start };
    let bracket_close = find_matching_bracket(input, bracket_start)?;
    let label_raw = &input[bracket_start + 1..bracket_close];

    // 检查脚注引用 `[^label]`
    if !is_image
        && let Some(fn_label_raw) = label_raw.strip_prefix('^')
        && !fn_label_raw.is_empty()
        && !fn_label_raw.chars().any(char::is_whitespace)
        && !fn_label_raw.contains(['[', ']'])
    {
        let normalized = normalize_reference_label(fn_label_raw);

        if let Some((canonical_label, number)) = state.reference_footnote(&normalized) {
            return Some((
                InlineToken::Node(MarkdownInline::FootnoteReference {
                    label: canonical_label,
                    number,
                }),
                bracket_close + 1,
            ));
        }
    }

    let after_bracket = &input[bracket_close + 1..];

    // 1. 内联形式 `[text](url "title")`（支持平衡括号 URL）
    if let Some(after_paren) = after_bracket.strip_prefix('(')
        && let Some((raw_url, title, paren_consumed)) = parse_inline_link_destination(after_paren)
    {
        let next_pos = bracket_close + 1 + 1 + paren_consumed;

        if let Some(safe_url) = sanitize_url(&raw_url) {
            let resolved = resolve_url(&safe_url, state.context, is_image);

            if is_image {
                let alt_inlines = parse_inlines_raw(label_raw, state, depth + 1);
                let alt = inlines_plain_text(&alt_inlines);

                return Some((
                    InlineToken::Node(MarkdownInline::Image {
                        url: resolved,
                        alt,
                        title,
                        width: None,
                        height: None,
                    }),
                    next_pos,
                ));
            }

            let content = parse_inlines_raw(label_raw, state, depth + 1);

            return Some((
                InlineToken::Node(MarkdownInline::Link {
                    url: resolved,
                    title,
                    content,
                }),
                next_pos,
            ));
        }

        // 拒绝危险 URL（如 `javascript:`）
        if is_image {
            return Some((InlineToken::Text(String::new()), next_pos));
        }

        let content = parse_inlines_raw(label_raw, state, depth + 1);

        return Some((InlineToken::Text(inlines_plain_text(&content)), next_pos));
    }

    // 2. 完整引用 `[text][ref]` 与折叠引用 `[ref][]`
    if after_bracket.starts_with('[')
        && let Some(ref_close) = find_matching_bracket(input, bracket_close + 1)
    {
        let ref_raw = &input[bracket_close + 2..ref_close];
        let lookup_key = if ref_raw.is_empty() {
            normalize_reference_label(label_raw)
        } else {
            normalize_reference_label(ref_raw)
        };

        if let Some(def) = state.link_defs.get(&lookup_key).cloned() {
            let resolved = resolve_url(&def.url, state.context, is_image);
            let next_pos = ref_close + 1;

            if is_image {
                let alt_inlines = parse_inlines_raw(label_raw, state, depth + 1);
                let alt = inlines_plain_text(&alt_inlines);

                return Some((
                    InlineToken::Node(MarkdownInline::Image {
                        url: resolved,
                        alt,
                        title: def.title,
                        width: None,
                        height: None,
                    }),
                    next_pos,
                ));
            }

            let content = parse_inlines_raw(label_raw, state, depth + 1);

            return Some((
                InlineToken::Node(MarkdownInline::Link {
                    url: resolved,
                    title: def.title,
                    content,
                }),
                next_pos,
            ));
        }
    }

    // 3. 简写引用 `[ref]`
    if !after_bracket.starts_with('[') && !after_bracket.starts_with('(') {
        let lookup_key = normalize_reference_label(label_raw);

        if let Some(def) = state.link_defs.get(&lookup_key).cloned() {
            let resolved = resolve_url(&def.url, state.context, is_image);
            let next_pos = bracket_close + 1;

            if is_image {
                let alt_inlines = parse_inlines_raw(label_raw, state, depth + 1);
                let alt = inlines_plain_text(&alt_inlines);

                return Some((
                    InlineToken::Node(MarkdownInline::Image {
                        url: resolved,
                        alt,
                        title: def.title,
                        width: None,
                        height: None,
                    }),
                    next_pos,
                ));
            }

            let content = parse_inlines_raw(label_raw, state, depth + 1);

            return Some((
                InlineToken::Node(MarkdownInline::Link {
                    url: resolved,
                    title: def.title,
                    content,
                }),
                next_pos,
            ));
        }
    }

    None
}

/// 查找与 `open_pos` 处 `[` 配对的 `]`，跳过转义与行内代码片段。
fn find_matching_bracket(input: &str, open_pos: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 1usize;
    let mut pos = open_pos + 1;

    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => {
                pos += 2;
            }

            b'`' => {
                let tick_len = bytes[pos..].iter().take_while(|&&b| b == b'`').count();

                if let Some((_, next_pos)) = scan_backtick_code_span(input, pos, tick_len) {
                    pos = next_pos;
                } else {
                    pos += tick_len;
                }
            }

            b'[' => {
                depth += 1;
                pos += 1;
            }

            b']' => {
                depth = depth.saturating_sub(1);

                if depth == 0 {
                    return Some(pos);
                }

                pos += 1;
            }

            _ => {
                pos += 1;
            }
        }
    }

    None
}

/// 解析 `(...)` 中的链接目标地址与可选标题，支持平衡括号 URL。
pub fn parse_inline_link_destination(
    after_open_paren: &str,
) -> Option<(String, Option<String>, usize)> {
    let bytes = after_open_paren.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }

    if pos >= bytes.len() {
        return None;
    }

    // 尖括号形式 `<url>`
    let url = if bytes[pos] == b'<' {
        pos += 1;

        let url_start = pos;

        while pos < bytes.len() && bytes[pos] != b'>' {
            if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                pos += 2;
                continue;
            }

            if bytes[pos] == b'\n' || bytes[pos] == b'<' {
                return None;
            }

            pos += 1;
        }

        if pos >= bytes.len() {
            return None;
        }

        let extracted = unescape_markdown_url(&after_open_paren[url_start..pos]);

        pos += 1;
        extracted
    } else {
        // 平衡括号形式 URL
        let mut paren_depth = 0usize;
        let url_start = pos;

        while pos < bytes.len() {
            let b = bytes[pos];

            if b == b'\\' && pos + 1 < bytes.len() {
                pos += 2;
                continue;
            }

            if b.is_ascii_whitespace() {
                break;
            }

            if b == b'(' {
                paren_depth += 1;
            } else if b == b')' {
                if paren_depth == 0 {
                    break;
                }

                paren_depth -= 1;
            }

            pos += 1;
        }

        if paren_depth != 0 {
            return None;
        }

        unescape_markdown_url(&after_open_paren[url_start..pos])
    };

    let mut had_space_after_url = false;

    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        had_space_after_url = true;
        pos += 1;
    }

    if pos >= bytes.len() {
        return None;
    }

    if bytes[pos] == b')' {
        return Some((url, None, pos + 1));
    }

    if !had_space_after_url {
        return None;
    }

    // 解析可选标题 `"..."` / `'...'` / `(...)`
    let quote = bytes[pos];
    let close_quote = match quote {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return None,
    };

    pos += 1;

    let title_start = pos;

    while pos < bytes.len() && bytes[pos] != close_quote {
        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
            pos += 2;
            continue;
        }

        pos += 1;
    }

    if pos >= bytes.len() {
        return None;
    }

    let title = unescape_markdown_url(&after_open_paren[title_start..pos]);

    pos += 1;

    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }

    if pos < bytes.len() && bytes[pos] == b')' {
        return Some((url, Some(title), pos + 1));
    }

    None
}

/// 剥离链接地址或标题中的 Markdown 反斜杠转义并解码实体。
fn unescape_markdown_url(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            out.push(char::from(bytes[i + 1]));
            i += 2;
        } else {
            let ch = raw[i..].chars().next().unwrap_or('\0');

            out.push(ch);
            i += ch.len_utf8();
        }
    }

    decode_html_entities(&out)
}

/// 计算 CommonMark 左右侧翼（flanking）判定结果。
fn compute_flanking(prev_ch: char, next_ch: char) -> (bool, bool) {
    let prev_ws = prev_ch.is_whitespace();
    let next_ws = next_ch.is_whitespace();
    let prev_punct = is_commonmark_punctuation(prev_ch);
    let next_punct = is_commonmark_punctuation(next_ch);

    let left_flanking = !next_ws && (!next_punct || prev_ws || prev_punct);
    let right_flanking = !prev_ws && (!prev_punct || next_ws || next_punct);

    (left_flanking, right_flanking)
}

/// 判断字符是否属于 CommonMark 标点符号类别。
fn is_commonmark_punctuation(ch: char) -> bool {
    if ch.is_ascii_punctuation() {
        return true;
    }

    matches!(
        get_general_category(ch),
        GeneralCategory::ConnectorPunctuation
            | GeneralCategory::DashPunctuation
            | GeneralCategory::OpenPunctuation
            | GeneralCategory::ClosePunctuation
            | GeneralCategory::InitialPunctuation
            | GeneralCategory::FinalPunctuation
            | GeneralCategory::OtherPunctuation
            | GeneralCategory::MathSymbol
            | GeneralCategory::CurrencySymbol
            | GeneralCategory::ModifierSymbol
            | GeneralCategory::OtherSymbol
    )
}

/// 使用 CommonMark 栈归约算法处理强调、删除线、上标与下标定界符。
fn resolve_delimiters(mut tokens: Vec<InlineToken>) -> Vec<MarkdownInline> {
    let mut closer_idx = 0;

    while closer_idx < tokens.len() {
        let (kind, closer_count, can_close, can_open_closer) = match tokens[closer_idx] {
            InlineToken::Delim {
                kind,
                count,
                can_close,
                can_open,
                ..
            } if can_close && count > 0 => (kind, count, can_close, can_open),

            _ => {
                closer_idx += 1;
                continue;
            }
        };

        let _ = can_close;

        // 从后向前查找匹配的开启定界符
        let mut opener_idx_opt = None;
        let mut scan = closer_idx;

        while scan > 0 {
            scan -= 1;

            if let InlineToken::Delim {
                kind: op_kind,
                count: op_count,
                can_open: op_can_open,
                can_close: op_can_close,
                ..
            } = tokens[scan]
            {
                if !op_can_open || op_count == 0 || op_kind != kind {
                    continue;
                }

                // CommonMark 三倍数碰撞规则
                if (can_open_closer || op_can_close)
                    && (op_count + closer_count).is_multiple_of(3)
                    && (!op_count.is_multiple_of(3) || !closer_count.is_multiple_of(3))
                {
                    continue;
                }

                opener_idx_opt = Some(scan);
                break;
            }
        }

        let Some(opener_idx) = opener_idx_opt else {
            closer_idx += 1;
            continue;
        };

        let opener_count = match tokens[opener_idx] {
            InlineToken::Delim { count, .. } => count,
            _ => 0,
        };

        let consume = match kind {
            DelimKind::Asterisk | DelimKind::Underscore => {
                if opener_count >= 2 && closer_count >= 2 {
                    2
                } else {
                    1
                }
            }

            DelimKind::DoubleTilde => 2,
            DelimKind::SingleTilde | DelimKind::Caret => 1,
        };

        // 收集内层已完成节点（丢弃未配对的中间定界符，转为字面文本）
        let mut inner_nodes = Vec::new();

        for tok in tokens.drain(opener_idx + 1..closer_idx) {
            match tok {
                InlineToken::Node(n) => inner_nodes.push(n),
                InlineToken::Text(t) => inner_nodes.push(MarkdownInline::Text { value: t }),
                InlineToken::Delim { ch, count, .. } => {
                    if count > 0 {
                        inner_nodes.push(MarkdownInline::Text {
                            value: ch.to_string().repeat(count),
                        });
                    }
                }
            }
        }

        let new_closer_idx = opener_idx + 1;
        let inner_clean = coalesce_text_nodes(inner_nodes);

        let wrapped = match kind {
            DelimKind::Asterisk | DelimKind::Underscore => {
                if consume == 2 {
                    MarkdownInline::Strong {
                        content: inner_clean,
                    }
                } else {
                    MarkdownInline::Emphasis {
                        content: inner_clean,
                    }
                }
            }

            DelimKind::DoubleTilde => MarkdownInline::Strikethrough {
                content: inner_clean,
            },

            DelimKind::SingleTilde => MarkdownInline::Subscript {
                content: inner_clean,
            },

            DelimKind::Caret => MarkdownInline::Superscript {
                content: inner_clean,
            },
        };

        // 扣减开启与闭合定界符计数
        if let InlineToken::Delim { count, .. } = &mut tokens[opener_idx] {
            *count = count.saturating_sub(consume);
        }

        if let InlineToken::Delim { count, .. } = &mut tokens[new_closer_idx] {
            *count = count.saturating_sub(consume);
        }

        tokens.insert(new_closer_idx, InlineToken::Node(wrapped));

        // 若闭合定界符已用完，向右推进；否则继续留在当前闭合位置尝试匹配外层
        let remaining_closer = match tokens[new_closer_idx + 1] {
            InlineToken::Delim { count, .. } => count,
            _ => 0,
        };

        if remaining_closer == 0 {
            closer_idx = new_closer_idx + 2;
        } else {
            closer_idx = new_closer_idx + 1;
        }
    }

    // 将全部剩余未匹配的定界符还原为普通文本
    let mut nodes = Vec::with_capacity(tokens.len());

    for tok in tokens {
        match tok {
            InlineToken::Node(n) => nodes.push(n),
            InlineToken::Text(t) => nodes.push(MarkdownInline::Text { value: t }),
            InlineToken::Delim { ch, count, .. } => {
                if count > 0 {
                    nodes.push(MarkdownInline::Text {
                        value: ch.to_string().repeat(count),
                    });
                }
            }
        }
    }

    coalesce_text_nodes(nodes)
}

/// 后处理普通文本节点：展开 GFM 裸自动链接、平台引用（`#123`/`!123`/`@user`/SHA）与 Emoji 短码。
fn post_process_inlines(
    nodes: Vec<MarkdownInline>,
    context: Option<&MarkdownContext>,
    inside_link: bool,
    out: &mut Vec<MarkdownInline>,
) {
    for node in nodes {
        match node {
            MarkdownInline::Text { value } => {
                if inside_link {
                    out.push(MarkdownInline::Text {
                        value: replace_emoji_shortcodes(&value),
                    });
                } else {
                    expand_plain_text(&value, context, out);
                }
            }

            MarkdownInline::Emphasis { content } => {
                let mut inner = Vec::new();

                post_process_inlines(content, context, inside_link, &mut inner);
                out.push(MarkdownInline::Emphasis { content: inner });
            }

            MarkdownInline::Strong { content } => {
                let mut inner = Vec::new();

                post_process_inlines(content, context, inside_link, &mut inner);
                out.push(MarkdownInline::Strong { content: inner });
            }

            MarkdownInline::Strikethrough { content } => {
                let mut inner = Vec::new();

                post_process_inlines(content, context, inside_link, &mut inner);
                out.push(MarkdownInline::Strikethrough { content: inner });
            }

            MarkdownInline::Underline { content } => {
                let mut inner = Vec::new();

                post_process_inlines(content, context, inside_link, &mut inner);
                out.push(MarkdownInline::Underline { content: inner });
            }

            MarkdownInline::Highlight { content } => {
                let mut inner = Vec::new();

                post_process_inlines(content, context, inside_link, &mut inner);
                out.push(MarkdownInline::Highlight { content: inner });
            }

            MarkdownInline::Superscript { content } => {
                let mut inner = Vec::new();

                post_process_inlines(content, context, inside_link, &mut inner);
                out.push(MarkdownInline::Superscript { content: inner });
            }

            MarkdownInline::Subscript { content } => {
                let mut inner = Vec::new();

                post_process_inlines(content, context, inside_link, &mut inner);
                out.push(MarkdownInline::Subscript { content: inner });
            }

            MarkdownInline::Link {
                url,
                title,
                content,
            } => {
                let mut inner = Vec::new();

                post_process_inlines(content, context, true, &mut inner);
                out.push(MarkdownInline::Link {
                    url,
                    title,
                    content: inner,
                });
            }

            other => out.push(other),
        }
    }
}

/// 在纯文本切片中按优先级识别裸 URL、邮箱、平台引用与 Emoji 短码。
fn expand_plain_text(text: &str, context: Option<&MarkdownContext>, out: &mut Vec<MarkdownInline>) {
    let bytes = text.as_bytes();
    let mut pos = 0;
    let mut plain_start = 0;

    while pos < bytes.len() {
        // 1. GFM 裸 URL（`https://` / `http://` / `www.`）
        if (text[pos..].starts_with("https://")
            || text[pos..].starts_with("http://")
            || text[pos..].starts_with("www."))
            && is_autolink_boundary_before(text, pos)
            && let Some((display, href, consumed)) = scan_bare_url(&text[pos..])
        {
            flush_plain_emoji_segment(&text[plain_start..pos], out);
            out.push(MarkdownInline::Link {
                url: href,
                title: None,
                content: vec![MarkdownInline::Text { value: display }],
            });
            pos += consumed;
            plain_start = pos;
            continue;
        }

        // 2. 裸邮箱自动链接（在 `@` 检测前匹配，确保 `user@example.com` 不会触发 `@example`）
        if is_email_start_char(bytes[pos])
            && is_email_boundary_before(text, pos)
            && let Some((email, consumed)) = scan_bare_email(&text[pos..])
        {
            flush_plain_emoji_segment(&text[plain_start..pos], out);
            out.push(MarkdownInline::Link {
                url: format!("mailto:{email}"),
                title: None,
                content: vec![MarkdownInline::Text { value: email }],
            });
            pos += consumed;
            plain_start = pos;
            continue;
        }

        // 3. 上下文平台引用（`#123` / `!123` / `@username` / 7–40 位 commit SHA）
        if let Some(ctx) = context
            && let Some((display, href, consumed)) = try_scan_platform_ref(text, pos, ctx)
        {
            flush_plain_emoji_segment(&text[plain_start..pos], out);
            out.push(MarkdownInline::Link {
                url: href,
                title: None,
                content: vec![MarkdownInline::Text { value: display }],
            });
            pos += consumed;
            plain_start = pos;
            continue;
        }

        let ch = text[pos..].chars().next().unwrap_or('\0');

        pos += ch.len_utf8();
    }

    flush_plain_emoji_segment(&text[plain_start..], out);
}

/// 将纯文本切片替换 Emoji 短码后推入输出列表。
fn flush_plain_emoji_segment(segment: &str, out: &mut Vec<MarkdownInline>) {
    if segment.is_empty() {
        return;
    }

    let replaced = replace_emoji_shortcodes(segment);

    if !replaced.is_empty() {
        out.push(MarkdownInline::Text { value: replaced });
    }
}

/// 扫描裸 URL 并按 GFM 规则修剪尾部标点与不平衡括号。
fn scan_bare_url(rest: &str) -> Option<(String, String, usize)> {
    let mut end = 0;

    for ch in rest.chars() {
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '`') {
            break;
        }

        end += ch.len_utf8();
    }

    // 修剪尾部标点与不平衡的 `)`
    while end > 0 {
        let slice = &rest[..end];
        let Some(last) = slice.chars().next_back() else {
            break;
        };

        if matches!(last, '.' | ',' | ':' | ';' | '!' | '?' | '\'' | '"') {
            end -= last.len_utf8();
            continue;
        }

        if last == ')' {
            let opens = slice.bytes().filter(|&b| b == b'(').count();
            let closes = slice.bytes().filter(|&b| b == b')').count();

            if closes > opens {
                end -= 1;
                continue;
            }
        }

        break;
    }

    let display = &rest[..end];

    if display == "http://" || display == "https://" || display == "www." {
        return None;
    }

    if display.starts_with("www.") && !display[4..].contains('.') {
        return None;
    }

    let href = if display.starts_with("www.") {
        format!("https://{display}")
    } else {
        display.to_owned()
    };

    Some((display.to_owned(), href, end))
}

/// 扫描 `user@example.com` 裸邮箱地址。
fn scan_bare_email(rest: &str) -> Option<(String, usize)> {
    let bytes = rest.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() && is_email_local_char(bytes[pos]) {
        pos += 1;
    }

    if pos == 0 || pos >= bytes.len() || bytes[pos] != b'@' {
        return None;
    }

    pos += 1;

    let domain_start = pos;

    while pos < bytes.len()
        && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'.' || bytes[pos] == b'-')
    {
        pos += 1;
    }

    // 剥离域名末尾紧跟的标点（如句末的 `.`）
    while pos > domain_start && matches!(bytes[pos - 1], b'.' | b'-') {
        pos -= 1;
    }

    let domain = &rest[domain_start..pos];

    if !domain.contains('.') || domain.starts_with('.') {
        return None;
    }

    let tld = domain.rsplit('.').next()?;

    if tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }

    Some((rest[..pos].to_owned(), pos))
}

/// 根据托管平台上下文匹配 `#123`、`!123`、`@username` 与 7–40 位 commit SHA。
fn try_scan_platform_ref(
    text: &str,
    pos: usize,
    ctx: &MarkdownContext,
) -> Option<(String, String, usize)> {
    let service = ctx.service.as_deref()?.trim();
    let is_github = service.eq_ignore_ascii_case("github");
    let is_gitlab = service.eq_ignore_ascii_case("gitlab");

    if !is_github && !is_gitlab {
        return None;
    }

    let base = ctx.base_url.as_deref()?.trim().trim_end_matches('/');

    if base.is_empty() {
        return None;
    }

    let project = ctx
        .project
        .as_deref()
        .map(|p| p.trim().trim_matches('/'))
        .filter(|p| !p.is_empty());

    let bytes = text.as_bytes();
    let rest = &text[pos..];

    // `#123`（GitHub Issue/PR 或 GitLab Issue）
    if bytes[pos] == b'#'
        && is_ref_boundary_before(text, pos)
        && let Some(proj) = project
    {
        let digits = rest[1..].bytes().take_while(u8::is_ascii_digit).count();

        if digits > 0 && is_ref_boundary_after(text, pos + 1 + digits) {
            let num = &rest[1..1 + digits];
            let href = if is_github {
                format!("{base}/{proj}/issues/{num}")
            } else {
                format!("{base}/{proj}/-/issues/{num}")
            };

            return Some((format!("#{num}"), href, 1 + digits));
        }
    }

    // `!123`（仅 GitLab Merge Request）
    if is_gitlab
        && bytes[pos] == b'!'
        && is_ref_boundary_before(text, pos)
        && let Some(proj) = project
    {
        let digits = rest[1..].bytes().take_while(u8::is_ascii_digit).count();

        if digits > 0 && is_ref_boundary_after(text, pos + 1 + digits) {
            let num = &rest[1..1 + digits];
            let href = format!("{base}/{proj}/-/merge_requests/{num}");

            return Some((format!("!{num}"), href, 1 + digits));
        }
    }

    // `@username` 成员提及
    if bytes[pos] == b'@' && is_mention_boundary_before(text, pos) {
        let mut len = 0;

        for b in rest[1..].bytes() {
            if b.is_ascii_alphanumeric() || b == b'-' || (is_gitlab && (b == b'_' || b == b'.')) {
                len += 1;
            } else {
                break;
            }
        }

        while len > 0 && matches!(rest.as_bytes()[1 + len - 1], b'.' | b'-' | b'_') {
            len -= 1;
        }

        if len > 0 && len <= 39 {
            let username = &rest[1..1 + len];

            if username
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            {
                let href = format!("{base}/{username}");

                return Some((format!("@{username}"), href, 1 + len));
            }
        }
    }

    // 7–40 位小写十六进制 Commit SHA
    if is_lower_hex(bytes[pos])
        && is_sha_boundary_before(text, pos)
        && let Some(proj) = project
    {
        let hex_len = rest.bytes().take_while(|&b| is_lower_hex(b)).count();

        if (7..=40).contains(&hex_len) && is_sha_boundary_after(text, pos + hex_len) {
            let sha = &rest[..hex_len];
            let href = if is_github {
                format!("{base}/{proj}/commit/{sha}")
            } else {
                format!("{base}/{proj}/-/commit/{sha}")
            };

            return Some((sha.to_owned(), href, hex_len));
        }
    }

    None
}

/// 判断字符是否为小写十六进制字符。
fn is_lower_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

/// 判断 URI 自动链接协议名合法性。
fn is_autolink_uri(candidate: &str) -> bool {
    let Some((scheme, rest)) = candidate.split_once(':') else {
        return false;
    };

    !rest.is_empty()
        && (2..=32).contains(&scheme.len())
        && scheme
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// 校验 `<user@host>` 邮箱自动链接格式。
fn is_valid_email(candidate: &str) -> bool {
    let Some((local, domain)) = candidate.split_once('@') else {
        return false;
    };

    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && local.bytes().all(is_email_local_char)
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// 判断裸 URL 前方是否为合法边界。
fn is_autolink_boundary_before(text: &str, pos: usize) -> bool {
    if pos == 0 {
        return true;
    }

    let prev = text[..pos].chars().next_back().unwrap_or(' ');

    prev.is_whitespace() || matches!(prev, '(' | '[' | '{' | '<' | '*' | '_' | '~' | '"' | '\'')
}

/// 判断裸邮箱起始字符是否合法。
fn is_email_start_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

/// 判断裸邮箱本地部分字符是否合法。
fn is_email_local_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-')
}

/// 判断裸邮箱前方是否为合法边界。
fn is_email_boundary_before(text: &str, pos: usize) -> bool {
    if pos == 0 {
        return true;
    }

    let prev = text[..pos].chars().next_back().unwrap_or(' ');

    !prev.is_ascii_alphanumeric() && !matches!(prev, '.' | '_' | '+' | '-' | '@' | '/')
}

/// 判断 `#123` / `!123` 前方边界。
fn is_ref_boundary_before(text: &str, pos: usize) -> bool {
    if pos == 0 {
        return true;
    }

    let prev = text[..pos].chars().next_back().unwrap_or(' ');

    !prev.is_ascii_alphanumeric() && !matches!(prev, '#' | '!' | '&' | '/')
}

/// 判断 `#123` / `!123` 后方边界。
fn is_ref_boundary_after(text: &str, end_pos: usize) -> bool {
    if end_pos >= text.len() {
        return true;
    }

    let next = text[end_pos..].chars().next().unwrap_or(' ');

    !next.is_ascii_alphanumeric() && next != '_'
}

/// 判断 `@username` 前方边界。
fn is_mention_boundary_before(text: &str, pos: usize) -> bool {
    if pos == 0 {
        return true;
    }

    let prev = text[..pos].chars().next_back().unwrap_or(' ');

    !prev.is_ascii_alphanumeric() && !matches!(prev, '.' | '_' | '+' | '-' | '@' | '/')
}

/// 判断 commit SHA 前方边界。
fn is_sha_boundary_before(text: &str, pos: usize) -> bool {
    if pos == 0 {
        return true;
    }

    let prev = text[..pos].chars().next_back().unwrap_or(' ');

    !prev.is_ascii_alphanumeric() && !matches!(prev, '_' | '-' | '#' | '@' | '/')
}

/// 判断 commit SHA 后方边界。
fn is_sha_boundary_after(text: &str, end_pos: usize) -> bool {
    if end_pos >= text.len() {
        return true;
    }

    let next = text[end_pos..].chars().next().unwrap_or(' ');

    !next.is_ascii_alphanumeric() && !matches!(next, '_' | '-')
}

/// 向令牌列表追加文本并合并相邻文本片段。
fn push_text_token(tokens: &mut Vec<InlineToken>, text: String) {
    if text.is_empty() {
        return;
    }

    if let Some(InlineToken::Text(prev)) = tokens.last_mut() {
        prev.push_str(&text);
    } else {
        tokens.push(InlineToken::Text(text));
    }
}

/// 统计尾部文本令牌末尾连续空格数量。
fn count_trailing_spaces_in_tokens(tokens: &[InlineToken]) -> usize {
    if let Some(InlineToken::Text(last)) = tokens.last() {
        last.bytes().rev().take_while(|&b| b == b' ').count()
    } else {
        0
    }
}

/// 剥离尾部文本令牌末尾的空格。
fn trim_trailing_spaces_in_tokens(tokens: &mut Vec<InlineToken>) {
    if let Some(InlineToken::Text(last)) = tokens.last_mut() {
        while last.ends_with(' ') {
            last.pop();
        }

        if last.is_empty() {
            tokens.pop();
        }
    }
}

/// 合并结果序列中相邻的 `MarkdownInline::Text` 节点。
pub fn coalesce_text_nodes(nodes: Vec<MarkdownInline>) -> Vec<MarkdownInline> {
    let mut out: Vec<MarkdownInline> = Vec::with_capacity(nodes.len());

    for node in nodes {
        match node {
            MarkdownInline::Text { value } => {
                if value.is_empty() {
                    continue;
                }

                if let Some(MarkdownInline::Text { value: prev }) = out.last_mut() {
                    prev.push_str(&value);
                } else {
                    out.push(MarkdownInline::Text { value });
                }
            }

            other => out.push(other),
        }
    }

    out
}
