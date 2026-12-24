//! 基于首行特征与多信号词法打分的无扩展名文本语言自动识别。

use super::languages::LanguageRegistry;

/// 词法打分最多扫描的前缀字节数，保证对超大文本也在微秒级返回。
const DETECT_SCAN_BYTES: usize = 8 * 1024;

/// 词法打分最多扫描的非空行数。
const DETECT_SCAN_LINES: usize = 128;

/// 按内容自动识别文本语言，无法高置信度判断时返回 `None`。
pub(crate) fn detect_language_with_registry(
    registry: &LanguageRegistry,
    content: &str,
) -> Option<String> {
    if content.trim().is_empty() {
        return None;
    }

    if let Some(lang) = interpreter_language(registry, content) {
        return Some(lang);
    }

    let trimmed = content.trim();

    if let Some(markup) = detect_markup_prefix(trimmed) {
        return registry.language_named(markup);
    }

    let first_line = content
        .split('\n')
        .next()
        .unwrap_or("")
        .trim_end_matches('\r');

    if let Some(syntax) = registry.syntax_set().find_syntax_by_first_line(first_line)
        && !syntax.hidden
        && !syntax.name.eq_ignore_ascii_case("Plain Text")
    {
        return Some(syntax.name.clone());
    }

    score_content(trimmed).and_then(|name| registry.language_named(name))
}

/// 解析首行 `#!` 解释器声明并返回规范语言名。
pub(crate) fn interpreter_language(registry: &LanguageRegistry, content: &str) -> Option<String> {
    let rest = content.strip_prefix("#!")?;
    let first_line = rest.split('\n').next()?.trim_end_matches('\r');
    let mut words = first_line
        .split_whitespace()
        .map(|token| token.rsplit('/').next().unwrap_or(token));

    let first = words.next()?;

    // 遇到 `env` 时跳过以 `-` 开头的标志参数（如 `env -S python3.12`）
    let program = if first == "env" {
        words.find(|word| !word.starts_with('-'))?
    } else {
        first
    };

    // 剥离末尾数字与小数点版本号（如 `python3.12` → `python`）
    let base = program.trim_end_matches(|ch: char| ch.is_ascii_digit() || ch == '.');

    let alias = match base {
        "node" | "nodejs" => "javascript",
        "python" => "python",
        "ruby" => "ruby",
        "php" => "php",
        "perl" => "perl",
        "lua" => "lua",
        "sh" | "bash" | "zsh" | "ksh" | "dash" => "bash",
        _ => return None,
    };

    registry.language_named(alias)
}

/// 按多特征词法锚点对未知扩展名文本进行确定性语言识别。
fn score_content(trimmed: &str) -> Option<&'static str> {
    if looks_like_json(trimmed) {
        return Some("json");
    }

    let sample = truncate_utf8_prefix(trimmed, DETECT_SCAN_BYTES);
    let lines: Vec<&str> = sample
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.trim().is_empty())
        .take(DETECT_SCAN_LINES)
        .collect();

    if looks_like_diff(&lines) {
        return Some("diff");
    }

    if looks_like_dockerfile(&lines) {
        return Some("dockerfile");
    }

    if looks_like_makefile(sample) {
        return Some("makefile");
    }

    score_structured_or_code(&lines, sample)
}

/// 判断是否为合法的 JSON 对象或数组文本。
fn looks_like_json(trimmed: &str) -> bool {
    let is_container = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));

    is_container && serde_json::from_str::<serde::de::IgnoredAny>(trimmed).is_ok()
}

/// 根据文档开头尖括号前缀识别 HTML 与 XML。
fn detect_markup_prefix(trimmed: &str) -> Option<&'static str> {
    let prefix = truncate_utf8_prefix(trimmed, 128).to_ascii_lowercase();

    if prefix.starts_with("<!doctype html") || prefix.starts_with("<html") {
        return Some("html");
    }

    if (prefix.starts_with("<?xml") || prefix.starts_with("<svg") || prefix.starts_with("<plist"))
        && trimmed.contains('>')
    {
        return Some("xml");
    }

    None
}

/// 识别 Unified Diff 或 `git diff` 补丁。
fn looks_like_diff(lines: &[&str]) -> bool {
    if lines.iter().any(|line| line.starts_with("diff --git ")) {
        return true;
    }

    let has_from = lines.iter().any(|line| line.starts_with("--- "));
    let has_to = lines.iter().any(|line| line.starts_with("+++ "));
    let has_hunk = lines.iter().any(|line| line.starts_with("@@ -"));

    has_from && has_to && has_hunk
}

/// 识别包含 `FROM` 与随附构建指令的 Dockerfile。
fn looks_like_dockerfile(lines: &[&str]) -> bool {
    let mut has_from = false;
    let mut has_from_as = false;
    let mut has_instruction = false;

    for raw in lines {
        let line = raw.trim_start();

        if line.starts_with('#') {
            continue;
        }

        let upper = line.to_ascii_uppercase();

        if let Some(rest) = upper.strip_prefix("FROM ") {
            if !rest.trim().is_empty() {
                has_from = true;

                if rest.contains(" AS ") {
                    has_from_as = true;
                }
            }
        } else if [
            "WORKDIR ",
            "RUN ",
            "COPY ",
            "ADD ",
            "CMD ",
            "ENTRYPOINT ",
            "ENV ",
            "ARG ",
            "EXPOSE ",
            "USER ",
            "LABEL ",
        ]
        .iter()
        .any(|kw| upper.starts_with(kw))
        {
            has_instruction = true;
        }
    }

    has_from && (has_from_as || has_instruction)
}

/// 识别 `.PHONY:` 或 `target:` 后跟 Tab 缩进命令行的 Makefile。
fn looks_like_makefile(sample: &str) -> bool {
    let mut prev_was_target = false;

    for raw in sample.split('\n').take(DETECT_SCAN_LINES) {
        let line = raw.trim_end_matches('\r');

        if line.starts_with(".PHONY:") {
            return true;
        }

        if prev_was_target && line.starts_with('\t') && !line.trim().is_empty() {
            return true;
        }

        prev_was_target = is_makefile_target_line(line);
    }

    false
}

/// 判断单行是否形如 Makefile 目标规则 `target: ...`。
fn is_makefile_target_line(line: &str) -> bool {
    if line.is_empty() || line.starts_with([' ', '\t', '#']) {
        return false;
    }

    let Some((target, rest)) = line.split_once(':') else {
        return false;
    };

    !target.is_empty()
        && !rest.starts_with('/')
        && !rest.starts_with(':')
        && target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
}

/// 对编程语言与配置格式执行多锚点评分，仅在命中至少 2 项独立特征时返回语言。
fn score_structured_or_code(lines: &[&str], sample: &str) -> Option<&'static str> {
    let candidates: &[(&str, u32)] = &[
        (
            "rust",
            count_matches(
                sample,
                &[
                    "fn ",
                    "impl ",
                    "pub struct ",
                    "pub enum ",
                    "#[derive(",
                    "let mut ",
                    "use std::",
                ],
            ),
        ),
        (
            "swift",
            count_matches(
                sample,
                &[
                    "import Foundation",
                    "import SwiftUI",
                    "guard let ",
                    "if let ",
                    "@MainActor",
                    "@Observable",
                    "func ",
                    "protocol ",
                ],
            ),
        ),
        (
            "python",
            count_matches(
                sample,
                &[
                    "def ",
                    "elif ",
                    "if __name__ ==",
                    "self.",
                    "from ",
                    "import ",
                ],
            ),
        ),
        (
            "go",
            count_matches(
                sample,
                &["package ", "func ", " := ", "import (", "defer ", "go func"],
            ),
        ),
        (
            "cpp",
            count_matches(
                sample,
                &[
                    "#include <",
                    "#include \"",
                    "std::",
                    "namespace ",
                    "template<",
                    "nullptr",
                    "int main(",
                ],
            ),
        ),
        (
            "javascript",
            count_matches(
                sample,
                &[
                    "const ",
                    " => ",
                    "function ",
                    "module.exports",
                    "export default ",
                    "console.log(",
                    "===",
                ],
            ),
        ),
        (
            "bash",
            count_matches(
                sample,
                &[
                    "export ", "local ", "[[ ", "if [ ", "echo ", "${", "set -e", "\nfi\n",
                    "\ndone\n",
                ],
            ),
        ),
        ("sql", score_sql(sample)),
        ("toml", score_toml(lines)),
        ("yaml", score_yaml(lines)),
    ];

    candidates
        .iter()
        .filter(|&&(_, score)| score >= 2)
        .max_by_key(|&&(_, score)| score)
        .map(|&(lang, _)| lang)
}

/// 统计样本命中的不重复特征子串数量。
fn count_matches(sample: &str, patterns: &[&str]) -> u32 {
    patterns.iter().filter(|&&pat| sample.contains(pat)).count() as u32
}

/// 计算 SQL 语句特征得分。
fn score_sql(sample: &str) -> u32 {
    let upper = sample.to_ascii_uppercase();
    let clauses = [
        "SELECT ",
        " FROM ",
        " WHERE ",
        "INSERT INTO ",
        "CREATE TABLE ",
        "JOIN ",
        "GROUP BY ",
        "ORDER BY ",
    ];

    let hits = clauses.iter().filter(|&&kw| upper.contains(kw)).count() as u32;

    if hits >= 2 && sample.contains(';') {
        hits + 1
    } else {
        hits
    }
}

/// 计算 TOML `[section]` 与 `key = value` 特征得分。
fn score_toml(lines: &[&str]) -> u32 {
    let mut has_section = false;
    let mut kv_count = 0u32;

    for raw in lines {
        let line = raw.trim();

        if line.starts_with('#') {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') && line.len() > 2 && !line.contains(' ') {
            has_section = true;
            continue;
        }

        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim();

            if !key.is_empty()
                && !val.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                && (val.starts_with('"')
                    || val.starts_with('\'')
                    || val.starts_with('[')
                    || val == "true"
                    || val == "false"
                    || val.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            {
                kv_count += 1;
            }
        }
    }

    if has_section && kv_count >= 1 {
        2 + kv_count
    } else {
        0
    }
}

/// 计算 YAML 映射与列表缩进特征得分。
fn score_yaml(lines: &[&str]) -> u32 {
    let mut has_doc_marker = false;
    let mut mapping_lines = 0u32;
    let mut list_items = 0u32;

    for raw in lines {
        let trimmed = raw.trim();

        if trimmed == "---" {
            has_doc_marker = true;
            continue;
        }

        if trimmed.starts_with("- ") {
            list_items += 1;
            continue;
        }

        if let Some((key, rest)) = trimmed.split_once(':')
            && !key.is_empty()
            && !key.contains(' ')
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            && (rest.is_empty() || rest.starts_with(' '))
        {
            mapping_lines += 1;
        }
    }

    let total = u32::from(has_doc_marker) + mapping_lines + u32::from(list_items >= 2);

    if mapping_lines >= 2 || (mapping_lines >= 1 && list_items >= 1 && has_doc_marker) {
        total
    } else {
        0
    }
}

/// 在 UTF-8 字符边界处安全截取不超过 `max_bytes` 的前缀。
fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }

    let mut end = max_bytes;

    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }

    &s[..end]
}
