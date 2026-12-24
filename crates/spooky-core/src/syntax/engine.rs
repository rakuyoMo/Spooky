//! 逐行 UTF-16 语法着色引擎入口与单行状态机解析。

use syntect::parsing::{ParseState, ScopeStack, ScopeStackOp, SyntaxReference, SyntaxSet};

use crate::runtime::CancelToken;

use super::languages::LanguageRegistry;
use super::parallel;
use super::scopes::{classify_scope_stack, scope_is_invalid_illegal};
use super::style::SyntaxSpan;

/// 单行超过该字节阈值时跳过正则状态机，直接回退为纯文本片段。
pub const MAX_LINE_BYTES: usize = 16_384;

/// 启用并行推测分块着色的最小行数阈值。
const PARALLEL_LINE_THRESHOLD: usize = 1_024;

/// 检查点记录与取消轮询的行步长。
pub(crate) const CHECKPOINT_INTERVAL: usize = 64;

/// 对整段文本按指定语言（或别名）执行逐行 UTF-16 着色；已取消或语言不可着色时返回 `None`。
pub fn highlight_lines(
    text: &str,
    language: &str,
    cancel: &CancelToken,
) -> Option<Vec<Vec<SyntaxSpan>>> {
    if cancel.is_cancelled() {
        return None;
    }

    let registry = LanguageRegistry::global();
    let syntax = registry.syntax_for_language(language)?;
    let syntax_set = registry.syntax_set();
    let is_json = syntax.name.eq_ignore_ascii_case("json");
    let lines: Vec<&str> = text.split('\n').collect();

    if lines.len() >= PARALLEL_LINE_THRESHOLD {
        parallel::highlight_parallel(&lines, syntax_set, syntax, is_json, cancel)
    } else {
        highlight_sequential(&lines, syntax_set, syntax, is_json, cancel)
    }
}

/// 强制单线程顺序着色入口，供并行一致性测试直接对比。
#[cfg(test)]
pub(crate) fn highlight_lines_sequential(
    text: &str,
    language: &str,
    cancel: &CancelToken,
) -> Option<Vec<Vec<SyntaxSpan>>> {
    let registry = LanguageRegistry::global();
    let syntax = registry.syntax_for_language(language)?;
    let syntax_set = registry.syntax_set();
    let is_json = syntax.name.eq_ignore_ascii_case("json");
    let lines: Vec<&str> = text.split('\n').collect();

    highlight_sequential(&lines, syntax_set, syntax, is_json, cancel)
}

/// 计算字符串占用的精确 UTF-16 码元长度，纯 ASCII 切片走快速通道。
#[inline]
pub(crate) fn utf16_len(slice: &str) -> u32 {
    if slice.is_ascii() {
        slice.len() as u32
    } else {
        slice.chars().map(|ch| ch.len_utf16() as u32).sum()
    }
}

/// 单线程从头到尾顺序着色。
pub(crate) fn highlight_sequential(
    lines: &[&str],
    syntax_set: &SyntaxSet,
    syntax: &SyntaxReference,
    is_json: bool,
    cancel: &CancelToken,
) -> Option<Vec<Vec<SyntaxSpan>>> {
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut output = Vec::with_capacity(lines.len());
    let mut saw_illegal = false;

    for (idx, &line) in lines.iter().enumerate() {
        if idx % CHECKPOINT_INTERVAL == 0 && cancel.is_cancelled() {
            return None;
        }

        let (spans, illegal) = parse_single_line(line, syntax_set, &mut state, &mut stack, is_json);

        if illegal {
            saw_illegal = true;
        }

        output.push(spans);
    }

    if is_json && saw_illegal {
        return Some(plain_text_lines(lines));
    }

    Some(output)
}

/// 解析单行文本，严格保留 CRLF 末尾 `\r`、UTF-16 码元对齐与邻接同色合并。
pub(crate) fn parse_single_line(
    line: &str,
    syntax_set: &SyntaxSet,
    state: &mut ParseState,
    stack: &mut ScopeStack,
    check_illegal: bool,
) -> (Vec<SyntaxSpan>, bool) {
    if line.len() > MAX_LINE_BYTES {
        return (
            vec![SyntaxSpan {
                length: utf16_len(line),
                style: None,
            }],
            false,
        );
    }

    let (clean, has_trailing_cr) = match line.strip_suffix('\r') {
        Some(prefix) => (prefix, true),
        None => (line, false),
    };

    let Ok(ops) = state.parse_line(clean, syntax_set) else {
        if line.is_empty() {
            return (Vec::new(), false);
        }

        return (
            vec![SyntaxSpan {
                length: utf16_len(line),
                style: None,
            }],
            false,
        );
    };

    let mut spans = Vec::new();
    let mut pos = 0usize;
    let mut saw_illegal = false;

    for (idx, op) in ops {
        let clamped = idx.min(clean.len());

        if clamped > pos {
            let slice = &clean[pos..clamped];
            let style = classify_scope_stack(stack);
            push_merged_span(&mut spans, utf16_len(slice), style);
            pos = clamped;
        }

        if check_illegal
            && let ScopeStackOp::Push(scope) = op
            && scope_is_invalid_illegal(scope)
        {
            saw_illegal = true;
        }

        let _ = stack.apply(&op);
    }

    if pos < clean.len() {
        let slice = &clean[pos..];
        let style = classify_scope_stack(stack);
        push_merged_span(&mut spans, utf16_len(slice), style);
    }

    if has_trailing_cr {
        push_merged_span(&mut spans, 1, None);
    }

    (spans, saw_illegal)
}

/// 生成整份文本的纯文本行片段回退结果。
pub(crate) fn plain_text_lines(lines: &[&str]) -> Vec<Vec<SyntaxSpan>> {
    lines
        .iter()
        .map(|&line| {
            if line.is_empty() {
                Vec::new()
            } else {
                vec![SyntaxSpan {
                    length: utf16_len(line),
                    style: None,
                }]
            }
        })
        .collect()
}

/// 推入非零长度片段并与相邻同样式片段合并。
#[inline]
fn push_merged_span(
    spans: &mut Vec<SyntaxSpan>,
    length: u32,
    style: Option<super::style::SyntaxStyle>,
) {
    if length == 0 {
        return;
    }

    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.length += length;
    } else {
        spans.push(SyntaxSpan { length, style });
    }
}
