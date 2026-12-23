//! GitLab DiffNote 代码片段定位、统一 Diff 片段裁剪与合并差异块解析工具。

use serde::Deserialize;

use crate::runtime::CancelToken;

use super::client::HostingClient;
use super::encoding::gitlab_project_path;
use super::error::HostingError;
use super::pull_request_types::{
    PullRequestCodeLocation, PullRequestDiffSide, PullRequestId, PullRequestReviewThread,
};

/// GitLab MR `/diffs` 接口返回的单个文件差异条目。
#[derive(Deserialize)]
pub(super) struct GitLabMergeRequestDiff {
    /// 文件统一 Diff 文本。
    pub(super) diff: Option<String>,

    /// 变更前的路径。
    pub(super) old_path: Option<String>,

    /// 变更后的路径。
    pub(super) new_path: Option<String>,
}

/// 统一 Diff 块中解析出的单行信息及其在旧 / 新文件中的行号。
pub(super) struct DiffHunkLine<'a> {
    /// 原始行文本（含前缀字符，不含换行符）。
    text: &'a str,

    /// 行前缀字符（`' '`、`'-'`、`'+'` 或 `'\\'`）。
    prefix: char,

    /// 在旧文件中的 1-based 行号；新增行或无换行标记为 `None`。
    old_line: Option<i64>,

    /// 在新文件中的 1-based 行号；删除行或无换行标记为 `None`。
    new_line: Option<i64>,
}

/// 统一 Diff 中的单个 `@@ ... @@` 块。
struct ParsedHunk<'a> {
    /// 块头声明的旧文件起始行号。
    old_start: i64,

    /// 块头声明的新文件起始行号。
    new_start: i64,

    /// 块内全部内容行。
    lines: Vec<DiffHunkLine<'a>>,
}

/// 从单个文件的统一 Diff 中提取与 `location` 对应的上下文片段，并重算 `@@ -a,b +c,d @@` 头部。
///
/// 截取范围包含起始行前最多 4 行上下文、目标行区间，以及结束行后最多 1 行上下文；
/// 若文件 Diff 中无法找到目标行（或目标区间无效），则返回 `None`。
pub fn extract_diff_hunk(file_diff: &str, location: &PullRequestCodeLocation) -> Option<String> {
    if location.is_file_level {
        return None;
    }

    let target_end = location.end_line?;
    let target_start = location.start_line.unwrap_or(target_end);
    let start_side = location.start_side.unwrap_or(location.side);
    let hunks = parse_hunks(file_diff);

    for hunk in hunks {
        let Some(end_idx) = hunk
            .lines
            .iter()
            .position(|line| line_number_for_side(line, location.side) == Some(target_end))
        else {
            continue;
        };

        let start_idx = if location.start_line.is_some() {
            let Some(found_start) = hunk.lines[..=end_idx]
                .iter()
                .position(|line| line_number_for_side(line, start_side) == Some(target_start))
            else {
                // 多行范围未完整落在同一最新块内，判定为已过时。
                return None;
            };

            found_start
        } else {
            end_idx
        };

        // 起始行前保留最多 4 行上下文，避免首行落在 `\ No newline` 标记上。
        let mut slice_start = start_idx.saturating_sub(4);

        if slice_start > 0 && hunk.lines[slice_start].prefix == '\\' {
            slice_start -= 1;
        }

        // 结束行后保留最多 1 行上下文，并附带紧随其后的 `\ No newline` 标记。
        let mut slice_end = (end_idx + 1).min(hunk.lines.len().saturating_sub(1));

        if slice_end + 1 < hunk.lines.len() && hunk.lines[slice_end + 1].prefix == '\\' {
            slice_end += 1;
        }

        return Some(build_hunk_slice(
            hunk.old_start,
            hunk.new_start,
            &hunk.lines,
            slice_start,
            slice_end,
        ));
    }

    None
}

/// 将过长的 GitHub `diff_hunk` 裁剪为末尾最多 `max_lines` 行，并精确重算 `@@ -a,b +c,d @@` 头部行号。
pub(super) fn trim_diff_hunk(diff_hunk: &str, max_lines: usize) -> String {
    if max_lines == 0 {
        return diff_hunk.to_owned();
    }

    let hunks = parse_hunks(diff_hunk);

    let Some(hunk) = hunks.into_iter().next() else {
        return diff_hunk.to_owned();
    };

    if hunk.lines.len() <= max_lines {
        return diff_hunk.to_owned();
    }

    let mut slice_start = hunk.lines.len() - max_lines;

    if slice_start > 0 && hunk.lines[slice_start].prefix == '\\' {
        slice_start -= 1;
    }

    let slice_end = hunk.lines.len() - 1;

    build_hunk_slice(
        hunk.old_start,
        hunk.new_start,
        &hunk.lines,
        slice_start,
        slice_end,
    )
}

impl HostingClient {
    /// 按需读取 GitLab Merge Request 最新文件差异并填充代码评审线程的 `diff_hunk` 与 `is_outdated`。
    ///
    /// 若 `/diffs` 接口返回错误（如旧版 GitLab 返回 404），则优雅降级保留原有路径与行号信息。
    pub(super) async fn populate_gitlab_diff_hunks(
        &self,
        id: &PullRequestId,
        threads: &mut [PullRequestReviewThread],
        cancel: CancelToken,
    ) {
        if threads.is_empty() {
            return;
        }

        let Ok(diffs) = self.fetch_gitlab_diffs(id, cancel).await else {
            return;
        };

        for thread in threads {
            let matched = diffs.iter().find(|entry| {
                entry.new_path.as_deref() == Some(thread.location.path.as_str())
                    || entry.old_path.as_deref() == Some(thread.location.path.as_str())
                    || thread
                        .location
                        .original_path
                        .as_deref()
                        .is_some_and(|orig| entry.old_path.as_deref() == Some(orig))
            });

            let Some(file_entry) = matched else {
                thread.location.is_outdated = true;
                continue;
            };

            if thread.location.is_file_level {
                continue;
            }

            let Some(raw_diff) = file_entry.diff.as_deref() else {
                thread.location.is_outdated = true;
                continue;
            };

            match extract_diff_hunk(raw_diff, &thread.location) {
                Some(hunk) => {
                    thread.location.diff_hunk = hunk;
                }

                None => {
                    thread.location.is_outdated = true;
                }
            }
        }
    }

    /// 逐页拉取 GitLab Merge Request 的最新文件 Diff 列表。
    async fn fetch_gitlab_diffs(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<Vec<GitLabMergeRequestDiff>, HostingError> {
        let path = format!(
            "{}/merge_requests/{}/diffs",
            gitlab_project_path(&id.project),
            id.number
        );
        let mut diffs = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (items, next) = self
                .send_json::<Vec<GitLabMergeRequestDiff>>(
                    "GET",
                    &path,
                    &query,
                    None,
                    cancel.clone(),
                )
                .await?;

            diffs.extend(items);
            page = next;
        }

        Ok(diffs)
    }
}

/// 根据侧别取出该行对应的 1-based 行号。
fn line_number_for_side(line: &DiffHunkLine<'_>, side: PullRequestDiffSide) -> Option<i64> {
    match side {
        PullRequestDiffSide::Left => line.old_line,
        PullRequestDiffSide::Right => line.new_line,
    }
}

/// 将原始统一 Diff 文本拆解为带行号索引的 `ParsedHunk` 列表。
fn parse_hunks(diff_text: &str) -> Vec<ParsedHunk<'_>> {
    let mut hunks = Vec::new();
    let mut current: Option<ParsedHunk<'_>> = None;
    let mut cur_old = 0_i64;
    let mut cur_new = 0_i64;

    for raw_line in diff_text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if line.starts_with("@@ ")
            && let Some((old_start, new_start)) = parse_hunk_header(line)
        {
            if let Some(finished) = current.take() {
                hunks.push(finished);
            }

            cur_old = old_start;
            cur_new = new_start;

            current = Some(ParsedHunk {
                old_start,
                new_start,
                lines: Vec::new(),
            });
            continue;
        }

        let Some(hunk) = current.as_mut() else {
            continue;
        };

        let prefix = line.chars().next().unwrap_or(' ');

        match prefix {
            ' ' => {
                hunk.lines.push(DiffHunkLine {
                    text: line,
                    prefix,
                    old_line: Some(cur_old),
                    new_line: Some(cur_new),
                });
                cur_old += 1;
                cur_new += 1;
            }

            '-' => {
                hunk.lines.push(DiffHunkLine {
                    text: line,
                    prefix,
                    old_line: Some(cur_old),
                    new_line: None,
                });
                cur_old += 1;
            }

            '+' => {
                hunk.lines.push(DiffHunkLine {
                    text: line,
                    prefix,
                    old_line: None,
                    new_line: Some(cur_new),
                });
                cur_new += 1;
            }

            '\\' => {
                hunk.lines.push(DiffHunkLine {
                    text: line,
                    prefix,
                    old_line: None,
                    new_line: None,
                });
            }

            _ => {}
        }
    }

    if let Some(finished) = current {
        hunks.push(finished);
    }

    hunks
}

/// 解析 `@@ -old_start[,old_count] +new_start[,new_count] @@` 中的旧 / 新起始行号。
fn parse_hunk_header(header: &str) -> Option<(i64, i64)> {
    let rest = header.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let ranges = &rest[..end];
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;

    if parts.next().is_some() {
        return None;
    }

    let old_start = old_part.split(',').next()?.parse::<i64>().ok()?;
    let new_start = new_part.split(',').next()?.parse::<i64>().ok()?;

    if old_start < 0 || new_start < 0 {
        return None;
    }

    Some((old_start, new_start))
}

/// 根据截取切片重新计算 `@@ -a,b +c,d @@` 头部并拼接统一 Diff 片段。
fn build_hunk_slice(
    hunk_old_start: i64,
    hunk_new_start: i64,
    lines: &[DiffHunkLine<'_>],
    slice_start: usize,
    slice_end: usize,
) -> String {
    let mut old_cursor = hunk_old_start;
    let mut new_cursor = hunk_new_start;

    for skipped in &lines[..slice_start] {
        match skipped.prefix {
            ' ' => {
                old_cursor += 1;
                new_cursor += 1;
            }

            '-' => {
                old_cursor += 1;
            }

            '+' => {
                new_cursor += 1;
            }

            _ => {}
        }
    }

    let slice = &lines[slice_start..=slice_end];
    let mut kept_old_count = 0_i64;
    let mut kept_new_count = 0_i64;
    let mut first_old_line = None;
    let mut first_new_line = None;

    for line in slice {
        if matches!(line.prefix, ' ' | '-') {
            kept_old_count += 1;
            first_old_line.get_or_insert(line.old_line);
        }

        if matches!(line.prefix, ' ' | '+') {
            kept_new_count += 1;
            first_new_line.get_or_insert(line.new_line);
        }
    }

    let out_old_start = match first_old_line.flatten() {
        Some(line) => line,
        None => old_cursor.saturating_sub(1),
    };

    let out_new_start = match first_new_line.flatten() {
        Some(line) => line,
        None => new_cursor.saturating_sub(1),
    };

    let mut out =
        format!("@@ -{out_old_start},{kept_old_count} +{out_new_start},{kept_new_count} @@");

    for line in slice {
        out.push('\n');
        out.push_str(line.text);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造测试用的代码位置对象。
    fn make_location(
        start_line: Option<i64>,
        end_line: i64,
        side: PullRequestDiffSide,
        start_side: Option<PullRequestDiffSide>,
    ) -> PullRequestCodeLocation {
        PullRequestCodeLocation {
            path: "src/lib.rs".to_owned(),
            original_path: None,
            start_line,
            end_line: Some(end_line),
            side,
            start_side,
            diff_hunk: String::new(),
            is_outdated: false,
            is_file_level: false,
        }
    }

    #[test]
    fn extract_diff_hunk_handles_single_line_multi_line_and_outdated() {
        let diff = "\
@@ -10,12 +10,14 @@ fn demo() {
 line10
 line11
 line12
 line13
 line14
 line15
-old16
+new16
+new17
+new18
 line17
 line18
 line19
 line20
 line21
 line22";

        // 单行匹配右侧第 17 行：应向前保留 4 行（14, 15, -old16, +new16），向后保留 1 行（+new18）。
        let single_right = make_location(None, 17, PullRequestDiffSide::Right, None);
        let extracted = extract_diff_hunk(diff, &single_right).expect("single right hunk");
        assert_eq!(
            extracted,
            "\
@@ -14,3 +14,5 @@
 line14
 line15
-old16
+new16
+new17
+new18"
        );

        // 单行匹配左侧第 16 行。
        let single_left = make_location(None, 16, PullRequestDiffSide::Left, None);
        let left_hunk = extract_diff_hunk(diff, &single_left).expect("single left hunk");
        assert_eq!(
            left_hunk,
            "\
@@ -12,5 +12,5 @@
 line12
 line13
 line14
 line15
-old16
+new16"
        );

        // 多行范围（第 16 行到第 18 行右侧）。
        let multi = make_location(
            Some(16),
            18,
            PullRequestDiffSide::Right,
            Some(PullRequestDiffSide::Right),
        );
        let multi_hunk = extract_diff_hunk(diff, &multi).expect("multi line hunk");
        assert_eq!(
            multi_hunk,
            "\
@@ -13,5 +13,7 @@
 line13
 line14
 line15
-old16
+new16
+new17
+new18
 line17"
        );

        // 找不到目标行时返回 None。
        let missing = make_location(None, 999, PullRequestDiffSide::Right, None);
        assert_eq!(extract_diff_hunk(diff, &missing), None);
    }

    #[test]
    fn trim_diff_hunk_preserves_short_and_recalculates_long_header() {
        let short = "@@ -1,2 +1,2 @@\n a\n-b\n+c";
        assert_eq!(trim_diff_hunk(short, 12), short);

        let long = "\
@@ -1,14 +1,15 @@
 l1
 l2
 l3
 l4
 l5
 l6
 l7
 l8
 l9
 l10
 l11
 l12
-old13
+new13
+new14
 l14";

        let trimmed = trim_diff_hunk(long, 12);
        assert_eq!(
            trimmed,
            "\
@@ -5,10 +5,11 @@
 l5
 l6
 l7
 l8
 l9
 l10
 l11
 l12
-old13
+new13
+new14
 l14"
        );
    }
}
