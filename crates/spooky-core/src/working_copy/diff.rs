//! 单文件与多段 Git diff 的零拷贝解析、块级补丁重组与忽略空白行匹配。

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::io::Write as _;

use memchr::memchr_iter;

use super::combined_diff::{
    CombinedDiffLine, CombinedDiffRange, is_file_header, parse_combined_hunk,
};
use super::diff_metadata::{DiffFileMetadata, parse_diff_file_metadata};

/// Git 在文件末尾缺少换行符时紧跟上一行输出的固定标记。
pub(crate) const NO_NEWLINE_MARKER: &[u8] = b"\\ No newline at end of file";

/// 补丁解析与工作区写回校验的明确错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkingCopyError {
    /// 文件或暂存区已经偏离生成补丁时的快照。
    StaleSnapshot,

    /// 补丁结构或行数不符合统一 diff 格式。
    MalformedDiff,

    /// 当前选择没有可应用的文本改动，或选中了非增删 / 组合块行。
    InvalidSelection,

    /// 目录或子模块不能当作普通文件丢弃。
    UnsupportedFile,

    /// 忽略空白时选中的行在逐字节 Diff 里未落在同一批改动中。
    WhitespaceMismatch,
}

impl fmt::Display for WorkingCopyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::StaleSnapshot => "stale snapshot",
            Self::MalformedDiff => "malformed diff",
            Self::InvalidSelection => "invalid selection",
            Self::UnsupportedFile => "unsupported file",
            Self::WhitespaceMismatch => "whitespace mismatch",
        };

        formatter.write_str(message)
    }
}

impl std::error::Error for WorkingCopyError {}

/// 单行 diff 的零拷贝字节区间与双侧行号，解码不影响补丁原始字节。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDiffLine {
    /// 块内稳定行序号。
    pub id: i64,

    /// 空格、加号或减号字节。
    pub prefix: u8,

    /// 不含前缀与换行符的行正文在原补丁切片中的起始字节偏移。
    pub content_start: u32,

    /// 行正文的字节长度（保留 CRLF 中的 CR）。
    pub content_len: u32,

    /// 旧版行号；新增行为空。
    pub old_number: Option<i64>,

    /// 新版行号；删除行为空。
    pub new_number: Option<i64>,

    /// 组合补丁的全部父前缀与列号；普通补丁为空。
    pub combined: Option<Box<CombinedDiffLine>>,

    /// 原文件该行末尾没有换行符。
    pub no_newline: bool,
}

/// 一块带上下文的文本改动，保留整块原始字节偏移区间。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDiffHunk {
    /// 文件内的块序号。
    pub id: i64,

    /// Git 原始块标题，包含可选函数上下文。
    pub header: String,

    /// 旧版范围起点。
    pub old_start: i64,

    /// 新版范围起点。
    pub new_start: i64,

    /// 包含上下文与增删的行序列。
    pub lines: Vec<ParsedDiffLine>,

    /// 从块头首字节到末行结尾 `0x0A`（含）在原补丁中的起始偏移。
    pub raw_start: u32,

    /// 整个块原始切片的字节长度。
    pub raw_len: u32,

    /// 组合块按父提交顺序排列的范围，最后一项为结果侧；普通块为空。
    pub combined_ranges: Option<Vec<CombinedDiffRange>>,
}

/// 一个文件的单个 diff 段；类型变化可能产生删除与新增两个段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDiffFile {
    /// 补丁内文件段序号。
    pub id: i64,

    /// Git 原始扩展头，用于对象哈希与补丁写回。
    pub headers: Vec<String>,

    /// 从扩展头一次解析出的结构化文件摘要。
    pub metadata: DiffFileMetadata,

    /// 是否为二进制文件差异。
    pub is_binary: bool,

    /// `new file mode ` 声明的新增文件模式。
    pub added_mode: Option<String>,

    /// `deleted file mode ` 声明的删除文件模式。
    pub deleted_mode: Option<String>,

    /// 可选择的文本改动块列表。
    pub hunks: Vec<ParsedDiffHunk>,
}

/// 一次 diff 的完整解析结果，保留多个段以表示文件类型变化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDiff {
    /// 文件段按 Git 输出顺序排列。
    pub files: Vec<ParsedDiffFile>,
}

/// 重组单块补丁所需的块信息与所属文件模式上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchHunkInput {
    /// 旧版范围起点。
    pub old_start: i64,

    /// 新版范围起点。
    pub new_start: i64,

    /// 解析时保留的原始块，含块头、行前缀与无换行标记。
    pub raw_content: Vec<u8>,

    /// 是否为多父组合块；组合块不可重组写回。
    pub is_combined: bool,

    /// 所在文件段是否仅包含这一个块，用于判定整文件新增或删除。
    pub is_single_hunk: bool,

    /// 文件的 `new file mode `。
    pub added_mode: Option<String>,

    /// 文件的 `deleted file mode `。
    pub deleted_mode: Option<String>,
}

/// 忽略空白匹配时描述单行特征的输入结构。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchLineInput {
    /// 块内行序号。
    pub id: i64,

    /// 行前缀字节（空格、`+` 或 `-`）。
    pub prefix: u8,

    /// 不含前缀与换行符的原始行内容。
    pub content: Vec<u8>,

    /// 旧版行号。
    pub old_number: Option<i64>,

    /// 新版行号。
    pub new_number: Option<i64>,

    /// 是否来自组合 Diff 行。
    pub is_combined: bool,
}

impl MatchLineInput {
    /// 只有增删行参与改动匹配。
    pub fn is_change(&self) -> bool {
        self.prefix == b'+' || self.prefix == b'-'
    }
}

/// 忽略空白匹配时待检索的逐字节块输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchHunkInput {
    /// 文件内的块序号。
    pub id: i64,

    /// 块内全部行。
    pub lines: Vec<MatchLineInput>,

    /// 是否为组合块。
    pub is_combined: bool,
}

/// 忽略空白选中行在逐字节 Diff 中的匹配结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedChanges {
    /// 命中的逐字节块序号。
    pub hunk_id: i64,

    /// 该块内对应行的序号集合（升序去重）。
    pub line_ids: Vec<i64>,
}

/// 严格按字节零拷贝扫描并解析统一 diff 与组合 diff，不从有歧义的路径头猜测文件名。
pub fn parse_repository_diff(patch: &[u8]) -> Result<ParsedDiff, WorkingCopyError> {
    if patch.is_empty() {
        return Ok(ParsedDiff { files: Vec::new() });
    }

    if patch.len() > u32::MAX as usize {
        return Err(WorkingCopyError::MalformedDiff);
    }

    if patch.last() != Some(&b'\n') {
        return Err(WorkingCopyError::MalformedDiff);
    }

    let content = &patch[..patch.len() - 1];
    let spans = split_line_spans(content);
    let mut cursor = 0usize;
    let mut files = Vec::new();

    while cursor < spans.len() {
        let (head_start, head_end) = spans[cursor];

        if !is_file_header(&patch[head_start..head_end]) {
            return Err(WorkingCopyError::MalformedDiff);
        }

        let mut headers = Vec::new();
        let mut hunks = Vec::new();
        let mut is_binary = false;
        let mut added_mode = None;
        let mut deleted_mode = None;

        loop {
            let (line_start, line_end) = spans[cursor];
            let raw = &patch[line_start..line_end];

            if raw.starts_with(b"@@ ") {
                let hunk = parse_ordinary_hunk(patch, &spans, &mut cursor, hunks.len() as i64)?;
                hunks.push(hunk);
            } else if raw.starts_with(b"@@@") {
                let hunk = parse_combined_hunk(patch, &spans, &mut cursor, hunks.len() as i64)?;
                hunks.push(hunk);
            } else {
                if !hunks.is_empty() {
                    return Err(WorkingCopyError::MalformedDiff);
                }

                let line = String::from_utf8_lossy(raw).into_owned();

                if line.starts_with("Binary files ") || line == "GIT binary patch" {
                    is_binary = true;
                }

                if let Some(mode) = line.strip_prefix("new file mode ") {
                    added_mode = Some(mode.to_owned());
                }

                if let Some(mode) = line.strip_prefix("deleted file mode ") {
                    deleted_mode = Some(mode.to_owned());
                }

                headers.push(line);
                cursor += 1;
            }

            if cursor >= spans.len() || is_file_header(&patch[spans[cursor].0..spans[cursor].1]) {
                break;
            }
        }

        let metadata = parse_diff_file_metadata(&headers);

        files.push(ParsedDiffFile {
            id: files.len() as i64,
            headers,
            metadata,
            is_binary,
            added_mode,
            deleted_mode,
            hunks,
        });
    }

    Ok(ParsedDiff { files })
}

/// 从已解析的普通块与选中行序号生成可直接交给 `git apply` 的补丁字节流。
pub fn build_hunk_patch(
    path: &str,
    hunk: &PatchHunkInput,
    selected_lines: &[i64],
    reverse: bool,
) -> Result<Vec<u8>, WorkingCopyError> {
    if hunk.is_combined {
        return Err(WorkingCopyError::InvalidSelection);
    }

    // 选区按块内行号递增消费。空选区代表全部改动，重复行号只应用一次。
    let mut selection = selected_lines.to_vec();
    selection.sort_unstable();
    selection.dedup();

    let mut pending = selection.as_slice();
    let mut body = Vec::with_capacity(hunk.raw_content.len());
    let mut old_count = 0i64;
    let mut new_count = 0i64;
    let mut id = 0i64;
    let mut changes = 0;
    let mut included = false;

    // 跳过块头，直接借用原始字节。无换行标记跟随前一行的取舍，不占行号。
    let mut ends = memchr_iter(b'\n', &hunk.raw_content);
    let mut start = ends.next().ok_or(WorkingCopyError::MalformedDiff)? + 1;

    for end in ends {
        let raw = &hunk.raw_content[start..=end];
        start = end + 1;

        if raw[0] == b'\\' && &raw[..raw.len() - 1] == NO_NEWLINE_MARKER {
            if included {
                body.extend_from_slice(raw);
            }

            continue;
        }

        let mut prefix = raw[0];
        included = true;

        if matches!(prefix, b'+' | b'-') {
            changes += 1;

            if pending.first() == Some(&id) {
                pending = &pending[1..];
            } else if !selection.is_empty() {
                // 正向保留旧侧，反向保留新侧；对应的未选行转为上下文。
                included = prefix != if reverse { b'-' } else { b'+' };
                prefix = b' ';
            }
        } else if prefix != b' ' {
            return Err(WorkingCopyError::MalformedDiff);
        }

        id += 1;

        if included {
            old_count += i64::from(prefix != b'+');
            new_count += i64::from(prefix != b'-');
            body.push(prefix);
            body.extend_from_slice(&raw[1..]);
        }
    }

    if start != hunk.raw_content.len() {
        return Err(WorkingCopyError::MalformedDiff);
    }

    // 上下文行、负数与越界行都无法被消费，拒绝写出部分命中的选区。
    if changes == 0 || !pending.is_empty() {
        return Err(WorkingCopyError::InvalidSelection);
    }

    // 目标侧的行号是唯一锚点，另一侧按本块实际增量重算，避免前序块的偏移泄漏。
    let anchor = if reverse {
        hunk.new_start
    } else {
        hunk.old_start
    };

    let old_start = if old_count == 0 {
        anchor.saturating_sub(if reverse { 1 } else { 0 }).max(0)
    } else {
        anchor.max(1)
    };

    let new_start = if new_count == 0 {
        anchor.saturating_sub(if reverse { 0 } else { 1 }).max(0)
    } else {
        anchor.max(1)
    };

    let entire_file = hunk.is_single_hunk && (selection.is_empty() || selection.len() == changes);
    let old_absent = hunk.added_mode.is_some() && (!reverse || entire_file);
    let new_absent = hunk.deleted_mode.is_some() && (reverse || entire_file);
    let old_path = quoted_path("a/", path);
    let new_path = quoted_path("b/", path);

    let mut patch = Vec::with_capacity(body.len() + old_path.len() * 4 + 128);
    let _ = writeln!(patch, "diff --git {old_path} {new_path}");

    if old_absent && let Some(mode) = &hunk.added_mode {
        let _ = writeln!(patch, "new file mode {mode}");
    }

    if new_absent && let Some(mode) = &hunk.deleted_mode {
        let _ = writeln!(patch, "deleted file mode {mode}");
    }

    let old_header_path = if old_absent {
        "/dev/null"
    } else {
        old_path.as_str()
    };

    let new_header_path = if new_absent {
        "/dev/null"
    } else {
        new_path.as_str()
    };

    let header_old_start = if old_absent { 0 } else { old_start };
    let header_new_start = if new_absent { 0 } else { new_start };

    let _ = writeln!(patch, "--- {old_header_path}");
    let _ = writeln!(patch, "+++ {new_header_path}");
    let _ = writeln!(
        patch,
        "@@ -{header_old_start},{old_count} +{header_new_start},{new_count} @@"
    );

    patch.extend_from_slice(&body);
    Ok(patch)
}

/// 在逐字节 Diff 中查找与忽略空白显示行完全一致的改动行，要求全部落在同一个块内。
pub fn match_diff_changes(
    hunks: &[MatchHunkInput],
    lines: &[MatchLineInput],
) -> Option<MatchedChanges> {
    if lines.is_empty() {
        return None;
    }

    if !lines
        .iter()
        .all(|line| line.is_change() && !line.is_combined)
    {
        return None;
    }

    if hunks.iter().any(|hunk| hunk.is_combined) {
        return None;
    }

    for hunk in hunks {
        // 用 `(is_addition, line_number)` 建表，使整文件大块也能线性完成对应。
        let mut by_key: HashMap<(bool, i64), &MatchLineInput> =
            HashMap::with_capacity(hunk.lines.len());

        for line in &hunk.lines {
            if line.prefix == b'-' {
                if let Some(number) = line.old_number {
                    by_key.insert((false, number), line);
                }
            } else if line.prefix == b'+'
                && let Some(number) = line.new_number
            {
                by_key.insert((true, number), line);
            }
        }

        let mut matched = Vec::with_capacity(lines.len());
        let mut all_matched = true;

        for line in lines {
            let number = if line.prefix == b'-' {
                line.old_number
            } else {
                line.new_number
            };

            let Some(number) = number else {
                all_matched = false;
                break;
            };

            let is_addition = line.prefix == b'+';

            let Some(candidate) = by_key.get(&(is_addition, number)) else {
                all_matched = false;
                break;
            };

            if candidate.content != line.content {
                all_matched = false;
                break;
            }

            matched.push(candidate.id);
        }

        if all_matched && matched.len() == lines.len() {
            matched.sort_unstable();
            matched.dedup();

            return Some(MatchedChanges {
                hunk_id: hunk.id,
                line_ids: matched,
            });
        }
    }

    None
}

/// 解析普通 `@@ -old[,count] +new[,count] @@` 范围字段，防止算术溢出。
pub(crate) fn parse_range(value: &str, prefix: char) -> Result<(i64, i64), WorkingCopyError> {
    let rest = value
        .strip_prefix(prefix)
        .ok_or(WorkingCopyError::MalformedDiff)?;

    let parts: Vec<&str> = rest.split(',').collect();

    if parts.is_empty() || parts.len() > 2 {
        return Err(WorkingCopyError::MalformedDiff);
    }

    let start = parts[0]
        .parse::<i64>()
        .map_err(|_| WorkingCopyError::MalformedDiff)?;

    let count = if parts.len() == 2 {
        parts[1]
            .parse::<i64>()
            .map_err(|_| WorkingCopyError::MalformedDiff)?
    } else {
        1
    };

    if start < 0 || count < 0 || start > i64::MAX - count {
        return Err(WorkingCopyError::MalformedDiff);
    }

    Ok((start, count))
}

/// 解析普通块并记录零拷贝行正文区间与整块原始字节区间。
fn parse_ordinary_hunk(
    patch: &[u8],
    spans: &[(usize, usize)],
    cursor: &mut usize,
    id: i64,
) -> Result<ParsedDiffHunk, WorkingCopyError> {
    let start = *cursor;
    let (header_start, header_end) = spans[*cursor];
    let header = String::from_utf8_lossy(&patch[header_start..header_end]).into_owned();
    let parts: Vec<&str> = header.split(' ').filter(|part| !part.is_empty()).collect();

    if parts.len() < 4 || parts[0] != "@@" || parts[3] != "@@" {
        return Err(WorkingCopyError::MalformedDiff);
    }

    let (old_start, old_total) = parse_range(parts[1], '-')?;
    let (new_start, new_total) = parse_range(parts[2], '+')?;
    let mut old_number = old_start;
    let mut new_number = new_start;
    let mut old_count = 0i64;
    let mut new_count = 0i64;
    let mut lines: Vec<ParsedDiffLine> = Vec::new();
    *cursor += 1;

    while *cursor < spans.len() {
        let (line_start, line_end) = spans[*cursor];
        let raw = &patch[line_start..line_end];

        if raw == NO_NEWLINE_MARKER {
            let last = lines.last_mut().ok_or(WorkingCopyError::MalformedDiff)?;

            if last.no_newline {
                return Err(WorkingCopyError::MalformedDiff);
            }

            last.no_newline = true;
            *cursor += 1;
            continue;
        }

        if old_count == old_total && new_count == new_total {
            break;
        }

        let &prefix = raw.first().ok_or(WorkingCopyError::MalformedDiff)?;

        if prefix != b' ' && prefix != b'+' && prefix != b'-' {
            return Err(WorkingCopyError::MalformedDiff);
        }

        if prefix != b'+' && old_count >= old_total {
            return Err(WorkingCopyError::MalformedDiff);
        }

        if prefix != b'-' && new_count >= new_total {
            return Err(WorkingCopyError::MalformedDiff);
        }

        lines.push(ParsedDiffLine {
            id: lines.len() as i64,
            prefix,
            content_start: (line_start + 1) as u32,
            content_len: (line_end - (line_start + 1)) as u32,
            old_number: if prefix == b'+' {
                None
            } else {
                Some(old_number)
            },
            new_number: if prefix == b'-' {
                None
            } else {
                Some(new_number)
            },
            combined: None,
            no_newline: false,
        });

        if prefix != b'+' {
            old_number += 1;
            old_count += 1;
        }

        if prefix != b'-' {
            new_number += 1;
            new_count += 1;
        }

        *cursor += 1;
    }

    if old_count != old_total || new_count != new_total {
        return Err(WorkingCopyError::MalformedDiff);
    }

    let raw_start = spans[start].0 as u32;
    let raw_end = (spans[*cursor - 1].1 + 1) as u32;
    let raw_len = raw_end - raw_start;

    Ok(ParsedDiffHunk {
        id,
        header,
        old_start,
        new_start,
        lines,
        raw_start,
        raw_len,
        combined_ranges: None,
    })
}

/// 将已去掉末尾 `0x0A` 的补丁切片按 `0x0A` 拆分为 `(start, end)` 行偏移区间，保留空行。
fn split_line_spans(content: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0usize;

    for end in memchr_iter(b'\n', content) {
        spans.push((start, end));
        start = end + 1;
    }

    spans.push((start, content.len()));
    spans
}

/// 按 Git C 风格引号格式对路径 UTF-8 字节编码，控制字符与非 ASCII 字节转成三位八进制。
fn quoted_path(prefix: &str, path: &str) -> String {
    let mut result = String::with_capacity(prefix.len() + path.len() + 2);
    result.push('"');

    result.push_str(prefix);

    for byte in path.bytes() {
        match byte {
            b'"' => result.push_str("\\\""),
            b'\\' => result.push_str("\\\\"),
            32..=126 => result.push(byte as char),
            _ => {
                let _ = write!(result, "\\{:03o}", byte);
            }
        }
    }

    result.push('"');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验空补丁、普通补丁零拷贝偏移与二进制标记。
    #[test]
    fn parse_empty_ordinary_and_binary_diffs() {
        let empty = parse_repository_diff(b"").expect("空输入应返回空文件列表");
        assert!(empty.files.is_empty());

        let patch = concat!(
            "diff --git a/file.txt b/file.txt\n",
            "index 1111111..2222222 100644\n",
            "--- a/file.txt\n",
            "+++ b/file.txt\n",
            "@@ -1,2 +1,2 @@\n",
            " keep\r\n",
            "-old\n",
            "\\ No newline at end of file\n",
            "+new\n",
            "\\ No newline at end of file\n",
        )
        .as_bytes();

        let parsed = parse_repository_diff(patch).expect("合法补丁应当解析成功");
        assert_eq!(parsed.files.len(), 1);

        let file = &parsed.files[0];
        assert!(!file.is_binary);
        assert_eq!(file.hunks.len(), 1);

        let hunk = &file.hunks[0];
        let raw_slice = &patch[hunk.raw_start as usize..(hunk.raw_start + hunk.raw_len) as usize];
        assert!(raw_slice.starts_with(b"@@ -1,2 +1,2 @@\n"));
        assert!(raw_slice.ends_with(b"\\ No newline at end of file\n"));
        assert_eq!(hunk.lines.len(), 3);
        assert_eq!(
            &patch[hunk.lines[0].content_start as usize
                ..(hunk.lines[0].content_start + hunk.lines[0].content_len) as usize],
            b"keep\r"
        );
        assert!(hunk.lines[1].no_newline);
        assert!(hunk.lines[2].no_newline);

        let binary_patch = concat!(
            "diff --git a/img.png b/img.png\n",
            "new file mode 100644\n",
            "index 0000000..abcdef1\n",
            "Binary files /dev/null and b/img.png differ\n",
        )
        .as_bytes();

        let binary = parse_repository_diff(binary_patch).expect("二进制补丁应当解析成功");
        assert!(binary.files[0].is_binary);
    }

    /// 校验缺失换行、非法范围、行数不匹配与块后杂行均返回 `MalformedDiff`。
    #[test]
    fn reject_malformed_diffs() {
        let invalid_cases = [
            b"\n".as_slice(),
            b"--- a/f\n+++ b/f\n".as_slice(),
            b"diff --git a/f b/f\n@@ -1 +1 @@\n-old\n".as_slice(),
            b"diff --git a/f b/f\n@@ -x +1 @@\n-old\n+new\n".as_slice(),
            b"diff --git a/f b/f\n@@ -1 +1 @@\n-old\n+new".as_slice(),
            b"diff --git a/f b/f\n@@ -1 +1 @@\n-old\n+new\nextra\n".as_slice(),
            b"diff --git a/f b/f\n@@ -9223372036854775807,1 +1 @@\n-old\n+new\n".as_slice(),
        ];

        for raw in invalid_cases {
            assert_eq!(
                parse_repository_diff(raw),
                Err(WorkingCopyError::MalformedDiff)
            );
        }
    }

    /// 校验部分选中行重组、反向补丁、整文件新增 / 删除归零与 C 风格路径转义。
    #[test]
    fn build_hunk_patch_forward_and_reverse() {
        let hunk = PatchHunkInput {
            old_start: 1,
            new_start: 1,
            raw_content: b"@@ -1,2 +1,2 @@\n ctx\n-old1\n+new1\n\\ No newline at end of file\n"
                .to_vec(),
            is_combined: false,
            is_single_hunk: true,
            added_mode: None,
            deleted_mode: None,
        };

        // 只选删除行正向写回：未选的新增行被跳过，old_count = 2、new_count = 1。
        let forward =
            build_hunk_patch("dir/中\n.txt", &hunk, &[1], false).expect("部分选择正向补丁应当成功");
        let forward_text = String::from_utf8(forward).expect("补丁头与内容应为 UTF-8");

        assert!(forward_text.contains("\"a/dir/\\344\\270\\255\\012.txt\""));
        assert!(forward_text.contains("@@ -1,2 +1,1 @@\n"));
        assert!(forward_text.ends_with(" ctx\n-old1\n"));

        // 反向全选：包含无换行标记。
        let reverse = build_hunk_patch("f.txt", &hunk, &[], true).expect("反向补丁应当成功");
        let reverse_text = String::from_utf8(reverse).expect("反向补丁应为 UTF-8");
        assert!(reverse_text.contains("\\ No newline at end of file\n"));

        // 整文件新增在反向仅选部分行时保留路径而非 `/dev/null`。
        let added_partial = PatchHunkInput {
            old_start: 0,
            new_start: 1,
            raw_content: b"@@ -0,0 +1,2 @@\n+one\n+two\n".to_vec(),
            is_combined: false,
            is_single_hunk: true,
            added_mode: Some("100644".to_owned()),
            deleted_mode: None,
        };

        let partial_reverse = build_hunk_patch("added.txt", &added_partial, &[0], true)
            .expect("新增文件部分反向应当成功");
        let partial_text = String::from_utf8(partial_reverse).unwrap();
        assert!(partial_text.contains("--- \"a/added.txt\"\n"));
        assert!(partial_text.contains("@@ -1,1 +1,2 @@\n"));

        // 拒绝选中上下文行与组合块。
        assert_eq!(
            build_hunk_patch("f.txt", &hunk, &[0], false),
            Err(WorkingCopyError::InvalidSelection)
        );
    }

    /// 无换行标记依附于前一行，跳过该行时不能误写标记或挤占后续行号。
    #[test]
    fn selected_patch_preserves_bytes_and_marker_ownership() {
        let hunk = PatchHunkInput {
            old_start: 1,
            new_start: 1,
            raw_content: b"@@ -1,2 +1,2 @@\n\
                \x20ctx\r\n\
                -\xff\n\
                \\ No newline at end of file\n\
                +new\n\
                \\ No newline at end of file\n"
                .to_vec(),
            is_combined: false,
            is_single_hunk: true,
            added_mode: None,
            deleted_mode: None,
        };

        // 反向仅选新增行时，删除行和它的标记一起消失。
        let reverse = build_hunk_patch("f", &hunk, &[2], true).unwrap();
        assert!(reverse.ends_with(b" ctx\r\n+new\n\\ No newline at end of file\n"));

        // 无序、重复的行号与全选等价，原始字节应逐字节保留。
        let all = build_hunk_patch("f", &hunk, &[2, 1, 2], false).unwrap();
        assert_eq!(all, build_hunk_patch("f", &hunk, &[], false).unwrap());
        assert!(all.ends_with(&hunk.raw_content));

        for selection in [[1, 3], [1, -1], [0, 2]] {
            assert_eq!(
                build_hunk_patch("f", &hunk, &selection, false),
                Err(WorkingCopyError::InvalidSelection)
            );
        }
    }

    /// 校验忽略空白匹配要求逐字节相等、非组合且全部落在同一个块中。
    #[test]
    fn match_diff_changes_within_single_hunk() {
        let hunks = vec![
            MatchHunkInput {
                id: 0,
                lines: vec![MatchLineInput {
                    id: 0,
                    prefix: b'-',
                    content: b"other".to_vec(),
                    old_number: Some(1),
                    new_number: None,
                    is_combined: false,
                }],
                is_combined: false,
            },
            MatchHunkInput {
                id: 1,
                lines: vec![
                    MatchLineInput {
                        id: 0,
                        prefix: b'-',
                        content: b"old".to_vec(),
                        old_number: Some(10),
                        new_number: None,
                        is_combined: false,
                    },
                    MatchLineInput {
                        id: 1,
                        prefix: b'+',
                        content: b"new".to_vec(),
                        old_number: None,
                        new_number: Some(10),
                        is_combined: false,
                    },
                ],
                is_combined: false,
            },
        ];

        let query = vec![
            MatchLineInput {
                id: 99,
                prefix: b'-',
                content: b"old".to_vec(),
                old_number: Some(10),
                new_number: None,
                is_combined: false,
            },
            MatchLineInput {
                id: 100,
                prefix: b'+',
                content: b"new".to_vec(),
                old_number: None,
                new_number: Some(10),
                is_combined: false,
            },
        ];

        assert_eq!(
            match_diff_changes(&hunks, &query),
            Some(MatchedChanges {
                hunk_id: 1,
                line_ids: vec![0, 1],
            })
        );

        assert!(match_diff_changes(&hunks, &[]).is_none());
    }
}
