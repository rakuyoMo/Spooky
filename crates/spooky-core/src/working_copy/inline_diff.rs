//! 修改行内的单词级 Diff 计算与 UTF-16 高亮范围合并。

use std::borrow::Cow;
use std::collections::BTreeMap;

use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

/// 参与行内比较的单行最大字素簇数量，任一行超过时整对不比较。
pub const MAXIMUM_LENGTH: usize = 1000;

/// 单行改动字素簇占比上限；超过该阈值时不高亮整行改写。
pub const MAXIMUM_CHANGED_RATIO: f64 = 0.75;

/// 按 UTF-16 code unit 计数的半开高亮区间 `[start, end)`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utf16Range {
    /// 区间起始 UTF-16 偏移（含）。
    pub start: u32,

    /// 区间结束 UTF-16 偏移（不含）。
    pub end: u32,
}

/// 分词后的一段文字及其 UTF-8 字节区间、UTF-16 区间与字素簇个数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineDiffToken {
    /// 片段在原始行字符串中的 UTF-8 起始字节偏移。
    pub byte_start: u32,

    /// 片段的 UTF-8 字节长度。
    pub byte_len: u32,

    /// 片段在原始行中的 UTF-16 起始偏移。
    pub utf16_start: u32,

    /// 片段在原始行中的 UTF-16 结束偏移。
    pub utf16_end: u32,

    /// 片段包含的扩展字素簇数量，用于计算改动比例。
    pub grapheme_len: u32,
}

/// 传给 `ranges_in_hunk` 的块内行输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineDiffHunkLine {
    /// 块内行序号。
    pub id: i64,

    /// 行前缀字节（空格、`+` 或 `-`）。
    pub prefix: u8,

    /// 不含前缀与换行符的行原始字节。
    pub content: Vec<u8>,
}

/// 分词类别，按扩展字素簇的首个 Unicode 标量判断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    /// 字母、数字、组合标记、连接标点与零宽连字。
    Word,

    /// 空格、制表符等空白字符。
    Whitespace,

    /// 标点、符号与 emoji 等各自成段的字符。
    Other,
}

impl TokenKind {
    /// 与 Swift `Unicode.Scalar.Properties` 一致地判定字素簇类别。
    fn classify(grapheme: &str) -> Self {
        let Some(scalar) = grapheme.chars().next() else {
            return Self::Other;
        };

        if scalar.is_whitespace() {
            return Self::Whitespace;
        }

        if scalar.is_alphabetic() || matches!(scalar, '\u{200C}' | '\u{200D}') {
            return Self::Word;
        }

        match get_general_category(scalar) {
            GeneralCategory::NonspacingMark
            | GeneralCategory::SpacingMark
            | GeneralCategory::EnclosingMark
            | GeneralCategory::DecimalNumber
            | GeneralCategory::ConnectorPunctuation => Self::Word,
            _ => Self::Other,
        }
    }
}

/// 将不含换行符的一行文本切分为连续单词、连续空白与独立的其它字素簇。
pub fn tokens_of(line: &str) -> Vec<InlineDiffToken> {
    if line.len() > u32::MAX as usize {
        return Vec::new();
    }

    let mut tokens = Vec::new();
    let mut current_kind: Option<TokenKind> = None;
    let mut current_byte_start = 0usize;
    let mut current_byte_end = 0usize;
    let mut current_utf16_start = 0u32;
    let mut current_utf16_end = 0u32;
    let mut current_grapheme_len = 0u32;
    let mut running_utf16 = 0u32;

    for (byte_index, grapheme) in UnicodeSegmentation::grapheme_indices(line, true) {
        let next_kind = TokenKind::classify(grapheme);
        let byte_len = grapheme.len();
        let utf16_len = grapheme.encode_utf16().count() as u32;

        // 单词与空白延续到类别改变为止，其它字素簇各自成段。
        if let Some(kind) = current_kind {
            if kind == next_kind && kind != TokenKind::Other {
                current_byte_end += byte_len;
                current_utf16_end += utf16_len;
                current_grapheme_len += 1;
                running_utf16 += utf16_len;
                continue;
            }

            tokens.push(InlineDiffToken {
                byte_start: current_byte_start as u32,
                byte_len: (current_byte_end - current_byte_start) as u32,
                utf16_start: current_utf16_start,
                utf16_end: current_utf16_end,
                grapheme_len: current_grapheme_len,
            });
        }

        current_kind = Some(next_kind);
        current_byte_start = byte_index;
        current_byte_end = byte_index + byte_len;
        current_utf16_start = running_utf16;
        current_utf16_end = running_utf16 + utf16_len;
        current_grapheme_len = 1;
        running_utf16 += utf16_len;
    }

    if current_kind.is_some() {
        tokens.push(InlineDiffToken {
            byte_start: current_byte_start as u32,
            byte_len: (current_byte_end - current_byte_start) as u32,
            utf16_start: current_utf16_start,
            utf16_end: current_utf16_end,
            grapheme_len: current_grapheme_len,
        });
    }

    tokens
}

/// 比较一对删除行与新增行，返回各自需要高亮的 UTF-16 范围列表；超限则返回空。
pub fn compare(deleted: &str, added: &str) -> Option<(Vec<Utf16Range>, Vec<Utf16Range>)> {
    let old_length = deleted.graphemes(true).take(MAXIMUM_LENGTH + 1).count();

    if old_length > MAXIMUM_LENGTH {
        return None;
    }

    let new_length = added.graphemes(true).take(MAXIMUM_LENGTH + 1).count();

    if new_length > MAXIMUM_LENGTH {
        return None;
    }

    let old_tokens = tokens_of(deleted);
    let new_tokens = tokens_of(added);
    let old_texts = normalize_tokens(deleted, &old_tokens);
    let new_texts = normalize_tokens(added, &new_tokens);
    let (removed, inserted) = myers_diff(&old_texts, &new_texts);

    if changed_ratio(&removed, &old_tokens, old_length) > MAXIMUM_CHANGED_RATIO {
        return None;
    }

    if changed_ratio(&inserted, &new_tokens, new_length) > MAXIMUM_CHANGED_RATIO {
        return None;
    }

    Some((
        merge_ranges(&removed, &old_tokens),
        merge_ranges(&inserted, &new_tokens),
    ))
}

/// 计算块内全部成对修改行的高亮范围；按上下文行分组，仅当组内删增行数相等且非空时配对比较。
pub fn ranges_in_hunk(lines: &[InlineDiffHunkLine]) -> Vec<(i64, Vec<Utf16Range>)> {
    let mut result: BTreeMap<i64, Vec<Utf16Range>> = BTreeMap::new();
    let mut deleted: Vec<&InlineDiffHunkLine> = Vec::new();
    let mut added: Vec<&InlineDiffHunkLine> = Vec::new();

    for line in lines {
        match line.prefix {
            b'-' => deleted.push(line),
            b'+' => added.push(line),
            _ => {
                // 上下文行结束当前连续改动组。
                compare_group(&deleted, &added, &mut result);
                deleted.clear();
                added.clear();
            }
        }
    }

    compare_group(&deleted, &added, &mut result);
    result.into_iter().collect()
}

/// 当连续改动组中删除行与新增行数量一致时按顺序逐对比较，并写入有高亮的行结果。
fn compare_group(
    deleted: &[&InlineDiffHunkLine],
    added: &[&InlineDiffHunkLine],
    result: &mut BTreeMap<i64, Vec<Utf16Range>>,
) {
    if deleted.is_empty() || deleted.len() != added.len() {
        return;
    }

    for (old_line, new_line) in deleted.iter().zip(added.iter()) {
        let old_text = String::from_utf8_lossy(&old_line.content);
        let new_text = String::from_utf8_lossy(&new_line.content);

        let Some((deleted_ranges, added_ranges)) = compare(&old_text, &new_text) else {
            continue;
        };

        if !deleted_ranges.is_empty() {
            result.insert(old_line.id, deleted_ranges);
        }

        if !added_ranges.is_empty() {
            result.insert(new_line.id, added_ranges);
        }
    }
}

/// 为每个分词准备 Unicode 标准等价文本；纯 ASCII 切片走零分配借用路径。
fn normalize_tokens<'a>(line: &'a str, tokens: &[InlineDiffToken]) -> Vec<Cow<'a, str>> {
    tokens
        .iter()
        .map(|token| {
            let start = token.byte_start as usize;
            let end = start + token.byte_len as usize;
            let slice = &line[start..end];

            if slice.is_ascii() {
                Cow::Borrowed(slice)
            } else {
                Cow::Owned(slice.nfc().collect())
            }
        })
        .collect()
}

/// 计算被修改分词占整行字素簇总数的比例；空行返回 `0.0`。
fn changed_ratio(indices: &[usize], tokens: &[InlineDiffToken], total_graphemes: usize) -> f64 {
    if total_graphemes == 0 {
        return 0.0;
    }

    let changed: usize = indices
        .iter()
        .map(|&index| tokens[index].grapheme_len as usize)
        .sum();

    changed as f64 / total_graphemes as f64
}

/// 合并相邻的 UTF-16 范围，减少绘制高亮背景时的分段数量。
fn merge_ranges(indices: &[usize], tokens: &[InlineDiffToken]) -> Vec<Utf16Range> {
    let mut ranges: Vec<Utf16Range> = Vec::new();

    for &index in indices {
        let token = &tokens[index];

        if let Some(last) = ranges.last_mut()
            && last.end == token.utf16_start
        {
            last.end = token.utf16_end;
            continue;
        }

        ranges.push(Utf16Range {
            start: token.utf16_start,
            end: token.utf16_end,
        });
    }

    ranges
}

/// Myers 最短编辑脚本算法，返回升序排列的 `old` 删除下标与 `new` 插入下标。
fn myers_diff<'a>(old: &[Cow<'a, str>], new: &[Cow<'a, str>]) -> (Vec<usize>, Vec<usize>) {
    if old.is_empty() && new.is_empty() {
        return (Vec::new(), Vec::new());
    }

    if old.is_empty() {
        return (Vec::new(), (0..new.len()).collect());
    }

    if new.is_empty() {
        return ((0..old.len()).collect(), Vec::new());
    }

    let n = old.len();
    let m = new.len();
    let max_d = n + m;
    let offset = max_d as isize;
    let mut v = vec![0usize; 2 * max_d + 1];
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut final_d = 0usize;

    'outer: for d in 0..=max_d {
        trace.push(v.clone());

        if d == 0 {
            let mut x = 0usize;
            let mut y = 0usize;

            while x < n && y < m && old[x] == new[y] {
                x += 1;
                y += 1;
            }

            v[offset as usize] = x;

            if x >= n && y >= m {
                final_d = 0;
                break 'outer;
            }

            continue;
        }

        let d_isize = d as isize;
        let mut k = -d_isize;

        while k <= d_isize {
            let move_down = k == -d_isize
                || (k != d_isize && v[(offset + k - 1) as usize] < v[(offset + k + 1) as usize]);

            let mut x = if move_down {
                v[(offset + k + 1) as usize]
            } else {
                v[(offset + k - 1) as usize] + 1
            };

            let mut y = (x as isize - k) as usize;

            while x < n && y < m && old[x] == new[y] {
                x += 1;
                y += 1;
            }

            v[(offset + k) as usize] = x;

            if x >= n && y >= m {
                final_d = d;
                break 'outer;
            }

            k += 2;
        }
    }

    let mut removed = Vec::new();
    let mut inserted = Vec::new();
    let mut x = n;
    let mut y = m;

    // 从终点反向回溯最短编辑路径，分别收集删除与插入的分词下标。
    for d in (1..=final_d).rev() {
        let prev_v = &trace[d];
        let d_isize = d as isize;
        let k = x as isize - y as isize;

        let move_down = k == -d_isize
            || (k != d_isize
                && prev_v[(offset + k - 1) as usize] < prev_v[(offset + k + 1) as usize]);

        let prev_k = if move_down { k + 1 } else { k - 1 };
        let prev_x = prev_v[(offset + prev_k) as usize];
        let prev_y = (prev_x as isize - prev_k) as usize;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
        }

        if x == prev_x {
            inserted.push(prev_y);
        } else {
            removed.push(prev_x);
        }

        x = prev_x;
        y = prev_y;
    }

    removed.sort_unstable();
    inserted.sort_unstable();
    (removed, inserted)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验分词切分、UTF-16 偏移计算与相邻高亮合并。
    #[test]
    fn tokenize_and_compare_basic_and_unicode() {
        let line = "foo_bar(1,  2)";
        let tokens = tokens_of(line);
        let texts: Vec<&str> = tokens
            .iter()
            .map(|token| {
                let start = token.byte_start as usize;
                let end = start + token.byte_len as usize;
                &line[start..end]
            })
            .collect();

        assert_eq!(texts, vec!["foo_bar", "(", "1", ",", "  ", "2", ")"]);
        assert_eq!(
            tokens
                .iter()
                .map(|token| token.utf16_start)
                .collect::<Vec<_>>(),
            vec![0, 7, 8, 9, 10, 12, 13]
        );
        assert_eq!(tokens.last().map(|token| token.utf16_end), Some(14));

        // 校验多字节中文与复合 emoji 的 UTF-16 偏移。
        let pair = compare("let 名字 = \"张三\" 👍", "let 名字 = \"李四\" 👨‍👩‍👧")
            .expect("多字节行应当返回高亮区间");

        assert_eq!(
            pair.0,
            vec![
                Utf16Range { start: 10, end: 12 },
                Utf16Range { start: 14, end: 16 },
            ]
        );
        assert_eq!(
            pair.1,
            vec![
                Utf16Range { start: 10, end: 12 },
                Utf16Range { start: 14, end: 22 },
            ]
        );

        // NFC 与 NFD 等价字符不应产生差异高亮。
        let canonical =
            compare("let cafe\u{0301} = 1", "let café = 2").expect("标准等价字符应当正常比较");
        assert_eq!(canonical.0, vec![Utf16Range { start: 12, end: 13 }]);
        assert_eq!(canonical.1, vec![Utf16Range { start: 11, end: 12 }]);
    }

    /// 校验长度上限（1000 字素簇）与 75% 改动比例门限。
    #[test]
    fn length_and_ratio_limits() {
        let prefix = "字".repeat(995);
        let ok_deleted = format!("{prefix} abcd");
        let ok_added = format!("{prefix} wxyz");

        let accepted = compare(&ok_deleted, &ok_added).expect("恰好 1000 字素簇应当比较");
        assert_eq!(
            accepted.0,
            vec![Utf16Range {
                start: 996,
                end: 1000,
            }]
        );
        assert_eq!(
            accepted.1,
            vec![Utf16Range {
                start: 996,
                end: 1000,
            }]
        );

        assert!(compare(&ok_deleted, &format!("{ok_added}!")).is_none());
        assert!(compare(&format!("{prefix} abcde"), &ok_added).is_none());

        assert!(compare("alpha beta", "gamma delta").is_none());
        assert!(compare("ab cd", "ab xyzxyzxyzxyz").is_none());

        // 8 个字素簇中改动 6 个，恰好为 75% 边界。
        let boundary = compare("abcdef g", "xyz g").expect("75% 边界应当保留高亮");
        assert_eq!(boundary.0, vec![Utf16Range { start: 0, end: 6 }]);
        assert_eq!(boundary.1, vec![Utf16Range { start: 0, end: 3 }]);
    }

    /// 校验块内按上下文分组、仅等长改动组配对比较的规则。
    #[test]
    fn ranges_in_hunk_grouping() {
        let lines = vec![
            InlineDiffHunkLine {
                id: 0,
                prefix: b'-',
                content: b"let a = 1".to_vec(),
            },
            InlineDiffHunkLine {
                id: 1,
                prefix: b'-',
                content: b"let b = 2".to_vec(),
            },
            InlineDiffHunkLine {
                id: 2,
                prefix: b'+',
                content: b"let a = 10".to_vec(),
            },
            InlineDiffHunkLine {
                id: 3,
                prefix: b'+',
                content: b"let b = 20".to_vec(),
            },
            InlineDiffHunkLine {
                id: 4,
                prefix: b' ',
                content: b"let c = 3".to_vec(),
            },
            InlineDiffHunkLine {
                id: 5,
                prefix: b'-',
                content: b"let d = 4".to_vec(),
            },
            InlineDiffHunkLine {
                id: 6,
                prefix: b'+',
                content: b"let d = 40".to_vec(),
            },
            InlineDiffHunkLine {
                id: 7,
                prefix: b'+',
                content: b"let e = 5".to_vec(),
            },
        ];

        let ranges = ranges_in_hunk(&lines);
        assert_eq!(
            ranges,
            vec![
                (0, vec![Utf16Range { start: 8, end: 9 }]),
                (1, vec![Utf16Range { start: 8, end: 9 }]),
                (2, vec![Utf16Range { start: 8, end: 10 }]),
                (3, vec![Utf16Range { start: 8, end: 10 }]),
            ]
        );
    }
}
