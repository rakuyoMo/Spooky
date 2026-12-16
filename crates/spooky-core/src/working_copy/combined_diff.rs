//! 多父合并提交的组合 Diff（`diff --combined` / `diff --cc`）解析。

use super::diff::{
    NO_NEWLINE_MARKER, ParsedDiffHunk, ParsedDiffLine, WorkingCopyError, parse_range,
};

/// 组合补丁中单个父提交或结果侧的完整行号范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombinedDiffRange {
    /// 该侧在文件中的起始行号。
    pub start: i64,

    /// 该侧在本块中应消耗的行数；空侧为零。
    pub count: i64,
}

/// 组合补丁的逐父前缀与完整列号向量；双侧兼容投影另由 `ParsedDiffLine` 保留。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombinedDiffLine {
    /// 每个父提交对应的原始空格、加号或减号字节。
    pub prefixes: Vec<u8>,

    /// 按父提交顺序、最后为结果侧排列的行号；未推进的侧保留上一行号。
    pub numbers: Vec<i64>,
}

/// 判断一行字节是否为文件段起始头（`diff --git `、`diff --combined ` 或 `diff --cc `）。
pub(crate) fn is_file_header(line: &[u8]) -> bool {
    line.starts_with(b"diff --git ")
        || line.starts_with(b"diff --combined ")
        || line.starts_with(b"diff --cc ")
}

/// 解析多父组合块，保留全部父侧与结果侧范围、逐父列号及零拷贝原始字节区间。
pub(crate) fn parse_combined_hunk(
    patch: &[u8],
    spans: &[(usize, usize)],
    cursor: &mut usize,
    id: i64,
) -> Result<ParsedDiffHunk, WorkingCopyError> {
    let start = *cursor;
    let (header_start, header_end) = spans[*cursor];
    let header = String::from_utf8_lossy(&patch[header_start..header_end]).into_owned();
    let marker_len = header.bytes().take_while(|&byte| byte == b'@').count();

    let parents = marker_len.saturating_sub(1);
    let marker = &header[..marker_len];
    let parts: Vec<&str> = header.split(' ').filter(|part| !part.is_empty()).collect();

    if parents < 2
        || parts.len() < parents + 3
        || parts[0] != marker
        || parts[parents + 2] != marker
    {
        return Err(WorkingCopyError::MalformedDiff);
    }

    // 每个父提交与合并结果各对应一段范围，全部计数均消耗完毕才算块结束。
    let mut ranges = Vec::with_capacity(parents + 1);

    for (index, part) in parts.iter().enumerate().skip(1).take(parents + 1) {
        let prefix = if index <= parents { '-' } else { '+' };
        let (range_start, range_count) = parse_range(part, prefix)?;

        ranges.push(CombinedDiffRange {
            start: range_start,
            count: range_count,
        });
    }

    let mut counter = CombinedLineCounter::new(ranges);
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

        if counter.is_complete() {
            break;
        }

        let line = counter.parse_line(raw, line_start, line_end, lines.len() as i64)?;
        lines.push(line);
        *cursor += 1;
    }

    if !counter.is_complete() {
        return Err(WorkingCopyError::MalformedDiff);
    }

    let raw_start = spans[start].0 as u32;
    let raw_end = (spans[*cursor - 1].1 + 1) as u32;
    let raw_len = raw_end - raw_start;
    let old_start = counter.ranges[0].start;
    let new_start = counter.ranges[parents].start;

    Ok(ParsedDiffHunk {
        id,
        header,
        old_start,
        new_start,
        lines,
        raw_start,
        raw_len,
        combined_ranges: Some(counter.ranges),
    })
}

/// 组合块内部各侧行号与已消费行数的推进器。
struct CombinedLineCounter {
    /// 每个父提交与结果侧的范围，结果侧始终在最后。
    ranges: Vec<CombinedDiffRange>,

    /// 每侧目前已读取到的行数。
    counts: Vec<i64>,

    /// 每侧当前显示行号，未推进的侧保持上一行号。
    numbers: Vec<i64>,
}

impl CombinedLineCounter {
    /// 组合零范围同样以起点前一行为显示锚点。
    fn new(ranges: Vec<CombinedDiffRange>) -> Self {
        let count = ranges.len();
        let numbers = ranges
            .iter()
            .map(|range| (range.start - 1).max(0))
            .collect();

        Self {
            ranges,
            counts: vec![0; count],
            numbers,
        }
    }

    /// 只有所有父侧与结果侧都精确消耗完各自计数时，块才完整。
    fn is_complete(&self) -> bool {
        self.counts
            .iter()
            .zip(self.ranges.iter())
            .all(|(&consumed, range)| consumed == range.count)
    }

    /// 校验逐父前缀并按真实存在关系推进各侧行号，同时生成双侧兼容投影。
    fn parse_line(
        &mut self,
        raw: &[u8],
        line_start: usize,
        line_end: usize,
        id: i64,
    ) -> Result<ParsedDiffLine, WorkingCopyError> {
        let parents = self.ranges.len() - 1;

        if raw.len() < parents {
            return Err(WorkingCopyError::MalformedDiff);
        }

        let columns = &raw[..parents];
        let valid_columns = columns
            .iter()
            .all(|&byte| byte == b' ' || byte == b'+' || byte == b'-');

        if !valid_columns || (columns.contains(&b'+') && columns.contains(&b'-')) {
            return Err(WorkingCopyError::MalformedDiff);
        }

        let removed = columns.contains(&b'-');
        let prefix = if removed {
            b'-'
        } else if columns.contains(&b'+') {
            b'+'
        } else {
            b' '
        };

        // 删除行只存在于带减号的父侧；其它行存在于空格父侧和结果侧。
        for index in 0..self.ranges.len() {
            let is_present = if index < parents {
                let column = columns[index];
                column == b'-' || (!removed && column == b' ')
            } else {
                !removed
            };

            if !is_present {
                continue;
            }

            if self.counts[index] >= self.ranges[index].count {
                return Err(WorkingCopyError::MalformedDiff);
            }

            self.numbers[index] = self.ranges[index].start + self.counts[index];
            self.counts[index] += 1;
        }

        let first_parent_present = columns[0] == b'-' || (!removed && columns[0] == b' ');
        let old_number = if first_parent_present && prefix != b'+' {
            Some(self.numbers[0])
        } else {
            None
        };

        let new_number = if removed {
            None
        } else {
            Some(self.numbers[parents])
        };

        let content_start = (line_start + parents) as u32;
        let content_len = (line_end - (line_start + parents)) as u32;

        Ok(ParsedDiffLine {
            id,
            prefix,
            content_start,
            content_len,
            old_number,
            new_number,
            combined: Some(Box::new(CombinedDiffLine {
                prefixes: columns.to_vec(),
                numbers: self.numbers.clone(),
            })),
            no_newline: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::diff::parse_repository_diff;
    use super::*;

    /// 校验文件头识别与手写组合 Diff 的列号、无换行标记及原始偏移。
    #[test]
    fn combined_hunk_parsing_and_no_newline() {
        assert!(is_file_header(b"diff --git a/f b/f"));
        assert!(is_file_header(b"diff --combined f"));
        assert!(is_file_header(b"diff --cc f"));
        assert!(!is_file_header(b"diff --raw f"));

        let patch = b"diff --cc f\n@@@ -1 -1 +1 @@@\n- a\n\\ No newline at end of file\n -b\n++c\n";
        let diff = parse_repository_diff(patch).expect("合法组合补丁应当解析成功");
        assert_eq!(diff.files.len(), 1);

        let hunk = &diff.files[0].hunks[0];
        assert_eq!(hunk.old_start, 1);
        assert_eq!(hunk.new_start, 1);
        assert_eq!(
            &patch[hunk.raw_start as usize..(hunk.raw_start + hunk.raw_len) as usize],
            &patch[b"diff --cc f\n".len()..]
        );

        assert_eq!(hunk.lines.len(), 3);
        assert_eq!(
            hunk.lines
                .iter()
                .map(|line| line.no_newline)
                .collect::<Vec<_>>(),
            vec![true, false, false]
        );
        assert_eq!(
            hunk.lines
                .iter()
                .map(|line| {
                    let start = line.content_start as usize;
                    let end = start + line.content_len as usize;
                    &patch[start..end]
                })
                .collect::<Vec<_>>(),
            vec![b"a".as_slice(), b"b".as_slice(), b"c".as_slice()]
        );
        assert_eq!(
            hunk.lines
                .iter()
                .map(|line| line.combined.as_ref().unwrap().numbers.clone())
                .collect::<Vec<_>>(),
            vec![vec![1, 0, 0], vec![1, 1, 0], vec![1, 1, 1]]
        );
    }

    /// 校验各类畸形组合块都会被拒绝并返回 `MalformedDiff`。
    #[test]
    fn malformed_combined_hunks() {
        let invalid_bodies = [
            "@@@ -1 -1 +1 @@@\n-+a\n",
            "@@@ -1 -1 +1 @@@\n+-a\n",
            "@@@ -1 -1 +1 @@@\n xa\n",
            "@@@ -1 -1 +1 @@@\n a\n",
            "@@@ -1 +1 @@@\n  a\n",
            "@@@@ -1 -1 +1 @@@@\n  a\n",
            "@@@ -1,2 -1,2 +1,2 @@@\n  a\n",
            "@@@ -1 -1 +1 @@@\n  a\n  b\n",
            "@@@ -1,0 -1 +1 @@@\n  a\n",
            "@@@ -1 -1 +1 @@@\n\\ No newline at end of file\n  a\n",
            "@@@ -1 -1 +1 @@@\n  a\n\\ No newline at end of file\n\\ No newline at end of file\n",
            "@@@ -9223372036854775807,2 -1 +1 @@@\n  a\n",
            "@@@ -1 -1 +1 @@@\n  a",
        ];

        for body in invalid_bodies {
            let patch = format!("diff --cc f\n{body}");
            assert_eq!(
                parse_repository_diff(patch.as_bytes()),
                Err(WorkingCopyError::MalformedDiff),
                "畸形输入应当被拒绝: {body}"
            );
        }
    }
}
