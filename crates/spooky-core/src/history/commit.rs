//! 提交元信息、文件变更集与提交补丁的零拷贝扫描与解析。

use std::collections::HashMap;

use memchr::{memchr_iter, memmem};

use crate::git::is_valid_object_id;
use crate::working_copy::{ParsedDiff, parse_repository_diff};

use super::{DiffOptions, HistoryError};

/// 与 `parse_history_commits_indexed` 配套的 `git log` 格式：十个以 NUL 分隔的字段，正文在最后。
pub const HISTORY_COMMIT_FORMAT: &str =
    "--format=tformat:%H%x00%T%x00%P%x00%an%x00%ae%x00%at%x00%cn%x00%ce%x00%ct%x00%B";

/// 平面索引记录表中每条提交描述符的固定字节步长（16 个 `u32` + 2 个 `i64`）。
pub const HISTORY_RECORD_STRIDE: usize = 80;

/// 历史提交在原始字节缓冲区中的零拷贝偏移索引。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryCommitIndex {
    /// 完整对象标识在原始字节中的偏移与长度。
    pub id: (u32, u32),

    /// 提交对应树对象标识的偏移与长度。
    pub tree: (u32, u32),

    /// 按 Git 原始顺序排列的父提交列表切片的偏移与长度。
    pub parents: (u32, u32),

    /// 原始作者姓名切片的偏移与长度。
    pub author: (u32, u32),

    /// 原始作者邮箱切片的偏移与长度。
    pub author_email: (u32, u32),

    /// 作者 Unix 秒时间戳。
    pub author_timestamp: i64,

    /// 实际提交人姓名切片的偏移与长度。
    pub committer: (u32, u32),

    /// 实际提交人邮箱切片的偏移与长度。
    pub committer_email: (u32, u32),

    /// 提交人 Unix 秒时间戳。
    pub commit_timestamp: i64,

    /// 完整提交信息切片的偏移与长度。
    pub message: (u32, u32),

    /// 该条提交末尾 NUL 分隔符之后紧邻的字节位置。
    pub record_end: usize,
}

/// 历史中的不可变提交元信息，时间戳以 64 位 Unix 秒存储。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryCommit {
    /// 完整对象标识，兼容 SHA-1 与 SHA-256。
    pub id: String,

    /// 提交对应的树对象。
    pub tree: String,

    /// 按 Git 原始顺序排列的父提交。
    pub parents: Vec<String>,

    /// 原始作者姓名。
    pub author: String,

    /// 原始作者邮箱。
    pub author_email: String,

    /// 作者 Unix 时间戳（秒）。
    pub author_timestamp: i64,

    /// 实际提交人姓名。
    pub committer: String,

    /// 实际提交人邮箱。
    pub committer_email: String,

    /// 列表使用的提交人 Unix 时间戳（秒）。
    pub commit_timestamp: i64,

    /// 包含标题和正文的完整提交信息。
    pub message: String,
}

impl HistoryCommit {
    /// 列表只展示第一行，详情保留全文。
    pub fn subject(&self) -> &str {
        self.message.split('\n').next().unwrap_or("")
    }

    /// 标题之外的提交正文；没有正文或只有空白行时返回 `None`。
    pub fn body(&self) -> Option<String> {
        let mut lines = self
            .message
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line));

        // 跳过第一行标题；仅有单行时不存在正文。
        lines.next()?;

        let rest: Vec<&str> = lines.collect();

        if rest.is_empty() {
            return None;
        }

        let start = rest
            .iter()
            .position(|line| !line.chars().all(char::is_whitespace))?;

        let end = rest
            .iter()
            .rposition(|line| !line.chars().all(char::is_whitespace))?;

        Some(rest[start..=end].join("\n"))
    }

    /// 短哈希只用于显示，动作始终使用完整对象标识。
    pub fn short_id(&self) -> &str {
        let end = self.id.len().min(8);
        &self.id[..end]
    }
}

/// 一页历史提交与继续加载标记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPage {
    /// 当前页的提交。
    pub commits: Vec<HistoryCommit>,

    /// 下一页是否仍有数据。
    pub has_more: bool,
}

/// 供跨 FFI 零拷贝传输的原始分页历史数据与小端序定长描述符表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPageRaw {
    /// 经 NUL 分隔的原始提交字节，已截断至本页末条提交结束位置。
    pub raw_bytes: Vec<u8>,

    /// 按 `HISTORY_RECORD_STRIDE`（80 字节）打包的连续描述符表。
    pub records: Vec<u8>,

    /// 下一页是否仍有数据。
    pub has_more: bool,
}

/// 合并提交在提交详情里的 Diff 方式；对普通提交没有影响。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MergeDiffMode {
    /// 合并提交不显示改动，变更集为空。
    Off = 0,

    /// 与第一父提交比较，输出与普通提交相同。
    #[default]
    FirstParent = 1,

    /// 组合 Diff：只列出与每个父提交都不同的文件，即合并时真正合过的文件。
    MergedFilePaths = 2,
}

impl MergeDiffMode {
    /// 传给 `git show` 处理合并提交的参数。
    pub fn arguments(&self) -> &'static [&'static str] {
        match self {
            Self::Off => &["--diff-merges=off"],
            Self::FirstParent => &["--diff-merges=first-parent"],
            Self::MergedFilePaths => &["--diff-merges=combined"],
        }
    }
}

/// 提交变更集中的单个文件，路径来自 NUL 字段而非补丁标题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFileChange {
    /// 修改后的路径，删除时为原路径。
    pub path: String,

    /// 重命名或复制的来源路径。
    pub original_path: Option<String>,

    /// Git raw 格式中的状态字母，包含类型变化。
    pub status: String,

    /// 文本新增行数，二进制文件或组合 Diff 摘要为 `None`。
    pub additions: Option<u64>,

    /// 文本删除行数，二进制文件或组合 Diff 摘要为 `None`。
    pub deletions: Option<u64>,
}

/// 历史补丁的原始字节、按阈值条件解析后的结果与纯空白标记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitDiffRaw {
    /// 单次补丁总字节数。
    pub byte_count: usize,

    /// 补丁原始字节；超出阈值且未放行大 Diff 时为空以减少跨边界拷贝。
    pub patch: Vec<u8>,

    /// 未超阈值、已放行或二进制补丁的解析结果；超阈值未放行时为 `None`。
    pub parsed_diff: Option<ParsedDiff>,

    /// 忽略空白后没有剩下任何改动。
    pub only_whitespace_changes: bool,
}

/// 单遍 `memchr` 扫描 `HISTORY_COMMIT_FORMAT` 输出，校验全部哈希与时间戳并生成零拷贝偏移索引。
pub fn parse_history_commits_indexed(data: &[u8]) -> Result<Vec<HistoryCommitIndex>, HistoryError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    if data.last() != Some(&0) || data.len() > u32::MAX as usize {
        return Err(HistoryError::MalformedOutput("log".to_owned()));
    }

    // 按单条提交约 160 字节的下界估算容量，避免千条分页连续扩容。
    let mut indices = Vec::with_capacity(data.len() / 160);
    let mut spans = [(0u32, 0u32); 10];
    let mut field_idx = 0usize;
    let mut start = 0usize;

    for end in memchr_iter(0, data) {
        let len = end - start;
        spans[field_idx] = (start as u32, len as u32);
        start = end + 1;
        field_idx += 1;

        if field_idx == 10 {
            indices.push(parse_commit_record_spans(data, &spans, start, "log")?);
            field_idx = 0;
        }
    }

    // 尾部残留字段说明最后一条提交被截断，整页都不能展示。
    if field_idx != 0 {
        return Err(HistoryError::MalformedOutput("log".to_owned()));
    }

    Ok(indices)
}

/// 将 `HistoryCommitIndex` 切片打包为 80 字节小端序定长描述符表。
pub fn encode_history_records(indices: &[HistoryCommitIndex]) -> Vec<u8> {
    let mut out = Vec::with_capacity(indices.len() * HISTORY_RECORD_STRIDE);

    for index in indices {
        write_commit_index_le(index, &mut out);
    }

    out
}

/// 单遍解析 `HISTORY_COMMIT_FORMAT` 输出并构造 `HistoryCommit` 列表。
pub fn parse_history_commits(data: &[u8]) -> Result<Vec<HistoryCommit>, HistoryError> {
    let indices = parse_history_commits_indexed(data)?;
    Ok(materialize_history_commits(data, &indices))
}

/// 解析 `git show` / `git diff` 的 `--raw --numstat -z` 变更集输出。
///
/// `combined` 为 `true` 时允许合并提交输出 `::` 组合记录并忽略无法配对单父记录的 `numstat`。
pub fn parse_commit_file_changes(
    data: &[u8],
    combined: bool,
) -> Result<Vec<CommitFileChange>, HistoryError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    if data.last() != Some(&0) {
        return Err(HistoryError::MalformedOutput("changeset".to_owned()));
    }

    let body = &data[..data.len() - 1];

    let fields: Vec<String> = body
        .split(|&byte| byte == 0)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect();

    let mut records: Vec<(CommitFileChange, bool)> = Vec::new();
    let mut statistics: Vec<ChangeStatistic> = Vec::new();
    let mut cursor = 0usize;

    // 组合 Diff 的 numstat 排在 raw 之前，先分别收集两种记录，再按路径配对。
    while cursor < fields.len() {
        let field = &fields[cursor];
        cursor += 1;

        if field.starts_with(':') {
            records.push(parse_raw_record(field, &fields, &mut cursor)?);
        } else {
            statistics.push(parse_change_statistic(field, &fields, &mut cursor)?);
        }
    }

    apply_statistics(records, &statistics, !combined)
}

/// 根据大 Diff 阈值与二进制标记构造提交补丁结果；超阈值且未放行时清空原始补丁缓冲。
pub fn build_commit_diff(
    patch: Vec<u8>,
    options: &DiffOptions,
    warning_kilobytes: usize,
    show_large: bool,
) -> Result<CommitDiffRaw, HistoryError> {
    let threshold = warning_kilobytes.saturating_mul(1000);
    let binary = memmem::find(&patch, b"\nBinary files ").is_some();
    let byte_count = patch.len();
    let only_whitespace_changes = options.ignores_whitespace && patch.is_empty();

    if byte_count <= threshold || show_large || binary {
        let parsed = parse_repository_diff(&patch)?;

        return Ok(CommitDiffRaw {
            byte_count,
            patch,
            parsed_diff: Some(parsed),
            only_whitespace_changes,
        });
    }

    Ok(CommitDiffRaw {
        byte_count,
        patch: Vec::new(),
        parsed_diff: None,
        only_whitespace_changes,
    })
}

/// 校验单条提交的 10 个字段区间并构造 `HistoryCommitIndex`，供提交列表与引用日志复用。
pub(crate) fn parse_commit_record_spans(
    data: &[u8],
    spans: &[(u32, u32); 10],
    record_end: usize,
    context: &str,
) -> Result<HistoryCommitIndex, HistoryError> {
    let id_bytes = slice_span(data, spans[0]);
    let tree_bytes = slice_span(data, spans[1]);
    let parents_bytes = slice_span(data, spans[2]);

    if !is_valid_object_id_bytes(id_bytes)
        || !is_valid_object_id_bytes(tree_bytes)
        || !are_valid_parents_bytes(parents_bytes)
    {
        return Err(HistoryError::MalformedOutput(context.to_owned()));
    }

    let Some(author_timestamp) = parse_ascii_i64(slice_span(data, spans[5])) else {
        return Err(HistoryError::MalformedOutput(context.to_owned()));
    };

    let Some(commit_timestamp) = parse_ascii_i64(slice_span(data, spans[8])) else {
        return Err(HistoryError::MalformedOutput(context.to_owned()));
    };

    Ok(HistoryCommitIndex {
        id: spans[0],
        tree: spans[1],
        parents: spans[2],
        author: spans[3],
        author_email: spans[4],
        author_timestamp,
        committer: spans[6],
        committer_email: spans[7],
        commit_timestamp,
        message: spans[9],
        record_end,
    })
}

/// 将单条 `HistoryCommitIndex` 以小端序写入缓冲区（固定 80 字节）。
pub(crate) fn write_commit_index_le(index: &HistoryCommitIndex, out: &mut Vec<u8>) {
    write_span_le(index.id, out);
    write_span_le(index.tree, out);
    write_span_le(index.parents, out);
    write_span_le(index.author, out);
    write_span_le(index.author_email, out);
    out.extend_from_slice(&index.author_timestamp.to_le_bytes());
    write_span_le(index.committer, out);
    write_span_le(index.committer_email, out);
    out.extend_from_slice(&index.commit_timestamp.to_le_bytes());
    write_span_le(index.message, out);
}

/// 从原始字节与已校验的索引表直接物化单个 `HistoryCommit`。
pub(crate) fn materialize_commit(data: &[u8], index: &HistoryCommitIndex) -> HistoryCommit {
    let parents_bytes = slice_span(data, index.parents);

    let parents = if parents_bytes.is_empty() {
        Vec::new()
    } else if parents_bytes.contains(&b' ') {
        parents_bytes
            .split(|&byte| byte == b' ')
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect()
    } else {
        vec![String::from_utf8_lossy(parents_bytes).into_owned()]
    };

    HistoryCommit {
        id: decode_span(data, index.id),
        tree: decode_span(data, index.tree),
        parents,
        author: decode_span(data, index.author),
        author_email: decode_span(data, index.author_email),
        author_timestamp: index.author_timestamp,
        committer: decode_span(data, index.committer),
        committer_email: decode_span(data, index.committer_email),
        commit_timestamp: index.commit_timestamp,
        message: decode_span(data, index.message),
    }
}

/// 从原始字节与已校验的索引列表物化全部 `HistoryCommit`。
pub(crate) fn materialize_history_commits(
    data: &[u8],
    indices: &[HistoryCommitIndex],
) -> Vec<HistoryCommit> {
    indices
        .iter()
        .map(|index| materialize_commit(data, index))
        .collect()
}

/// 从原始字节中截取 `(offset, len)` 区间。
pub(crate) fn slice_span(data: &[u8], span: (u32, u32)) -> &[u8] {
    let start = span.0 as usize;
    let end = start + span.1 as usize;
    &data[start..end]
}

/// 将原始字节中 `(offset, len)` 区间按 UTF-8 容错解码为 `String`。
pub(crate) fn decode_span(data: &[u8], span: (u32, u32)) -> String {
    String::from_utf8_lossy(slice_span(data, span)).into_owned()
}

/// 组装经 `--stdin` 传递给 `git log` / `git rev-list` 的多行哈希输入。
pub(crate) fn roots_input(roots: &[String]) -> Vec<u8> {
    let mut text = roots.join("\n");
    text.push('\n');
    text.into_bytes()
}

/// 一条 `numstat` 记录；二进制文件的增删行数为 `None`。
struct ChangeStatistic {
    /// 修改后的路径。
    path: String,

    /// 重命名或复制的来源路径。
    original: Option<String>,

    /// 新增行数。
    additions: Option<u64>,

    /// 删除行数。
    deletions: Option<u64>,
}

/// 解析一条 `raw` 记录；单父为 “:旧模式 新模式 旧哈希 新哈希 状态”，组合 Diff 随父提交数增加。
fn parse_raw_record(
    header: &str,
    fields: &[String],
    cursor: &mut usize,
) -> Result<(CommitFileChange, bool), HistoryError> {
    let parents = header.bytes().take_while(|&byte| byte == b':').count();
    let parts: Vec<&str> = header[parents..]
        .split(' ')
        .filter(|part| !part.is_empty())
        .collect();

    let expected_parts = 2 * (parents + 1) + 1;

    if parts.len() != expected_parts {
        return Err(HistoryError::MalformedOutput("changeset".to_owned()));
    }

    let modes_valid = parts[..=parents]
        .iter()
        .all(|mode| mode.len() == 6 && mode.bytes().all(|byte| matches!(byte, b'0'..=b'7')));

    let hashes_valid = parts[parents + 1..2 * (parents + 1)]
        .iter()
        .all(|hash| is_valid_object_id(hash));

    let letters = parts[expected_parts - 1];

    if !modes_valid || !hashes_valid || *cursor >= fields.len() {
        return Err(HistoryError::MalformedOutput("changeset".to_owned()));
    }

    // 单父的状态可带相似度分数（如 `R100`）；组合 Diff 每个父提交对应一个字母。
    let statuses = if parents == 1 {
        letters.get(..1).unwrap_or("")
    } else {
        letters
    };

    let statuses_valid = statuses.len() == parents
        && statuses
            .bytes()
            .all(|byte| matches!(byte, b'A' | b'D' | b'M' | b'C' | b'R' | b'T' | b'U'));

    if !statuses_valid {
        return Err(HistoryError::MalformedOutput("changeset".to_owned()));
    }

    let original = &fields[*cursor];
    *cursor += 1;

    // 组合 Diff 只给出合并结果里的路径，重命名的来源路径只出现在单父记录里。
    let renamed = parents == 1 && (statuses == "R" || statuses == "C");

    if renamed && *cursor >= fields.len() {
        return Err(HistoryError::MalformedOutput("changeset".to_owned()));
    }

    let path = if renamed {
        let target = &fields[*cursor];
        *cursor += 1;
        target
    } else {
        original
    };

    if path.is_empty() || original.is_empty() {
        return Err(HistoryError::MalformedOutput("changeset".to_owned()));
    }

    // 组合 Diff 相对各父提交的状态不同时按修改显示。
    let first_byte = statuses.as_bytes()[0];
    let uniform_status = statuses.bytes().all(|byte| byte == first_byte);

    let status = if uniform_status {
        String::from(first_byte as char)
    } else {
        "M".to_owned()
    };

    let file = CommitFileChange {
        path: path.clone(),
        original_path: renamed.then(|| original.clone()),
        status,
        additions: None,
        deletions: None,
    };

    Ok((file, parents > 1))
}

/// 解析 “增\t删\t路径”；重命名的路径字段为空，随后是来源与目标两个 NUL 字段。
fn parse_change_statistic(
    field: &str,
    fields: &[String],
    cursor: &mut usize,
) -> Result<ChangeStatistic, HistoryError> {
    let stats: Vec<&str> = field.splitn(3, '\t').collect();

    if stats.len() != 3 {
        return Err(HistoryError::MalformedOutput("numstat".to_owned()));
    }

    let mut path = stats[2].to_owned();
    let mut original = None;

    if path.is_empty() {
        if *cursor + 1 >= fields.len() {
            return Err(HistoryError::MalformedOutput("numstat".to_owned()));
        }

        original = Some(fields[*cursor].clone());
        path = fields[*cursor + 1].clone();
        *cursor += 2;
    }

    let binary = stats[0] == "-" && stats[1] == "-";
    let additions = stats[0].parse::<u64>().ok();
    let deletions = stats[1].parse::<u64>().ok();

    if !binary && (additions.is_none() || deletions.is_none()) {
        return Err(HistoryError::MalformedOutput("numstat".to_owned()));
    }

    Ok(ChangeStatistic {
        path,
        original,
        additions,
        deletions,
    })
}

/// 把增删行数填回对应的单父记录；严格模式下每条统计都必须配对。
fn apply_statistics(
    records: Vec<(CommitFileChange, bool)>,
    statistics: &[ChangeStatistic],
    strict: bool,
) -> Result<Vec<CommitFileChange>, HistoryError> {
    let mut files: Vec<CommitFileChange> = Vec::with_capacity(records.len());
    let mut combined_flags: Vec<bool> = Vec::with_capacity(records.len());
    let mut indices: HashMap<String, usize> = HashMap::with_capacity(records.len());
    let mut single_parent_count = 0usize;

    for (index, (file, is_combined)) in records.into_iter().enumerate() {
        if indices.contains_key(&file.path) {
            return Err(HistoryError::MalformedOutput("changeset".to_owned()));
        }

        if !is_combined {
            single_parent_count += 1;
        }

        indices.insert(file.path.clone(), index);
        files.push(file);
        combined_flags.push(is_combined);
    }

    let mut counted = vec![false; files.len()];
    let mut counted_count = 0usize;

    for statistic in statistics {
        let Some(&index) = indices.get(&statistic.path) else {
            if strict {
                return Err(HistoryError::MalformedOutput("numstat".to_owned()));
            }

            continue;
        };

        if combined_flags[index]
            || counted[index]
            || files[index].original_path != statistic.original
        {
            if strict {
                return Err(HistoryError::MalformedOutput("numstat".to_owned()));
            }

            continue;
        }

        files[index].additions = statistic.additions;
        files[index].deletions = statistic.deletions;
        counted[index] = true;
        counted_count += 1;
    }

    if counted_count != single_parent_count {
        return Err(HistoryError::MalformedOutput("numstat".to_owned()));
    }

    Ok(files)
}

/// 将 `(offset, len)` 以小端序 `u32` 写入缓冲区。
fn write_span_le(span: (u32, u32), out: &mut Vec<u8>) {
    out.extend_from_slice(&span.0.to_le_bytes());
    out.extend_from_slice(&span.1.to_le_bytes());
}

/// 零分配校验原始字节切片是否为合法对象标识。
fn is_valid_object_id_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 4
        && bytes
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// 零分配校验空格分隔的父提交列表。
fn are_valid_parents_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }

    bytes
        .split(|&byte| byte == b' ')
        .filter(|part| !part.is_empty())
        .all(is_valid_object_id_bytes)
}

/// 零分配解析 ASCII 十进制有符号 64 位整数。
fn parse_ascii_i64(bytes: &[u8]) -> Option<i64> {
    std::str::from_utf8(bytes).ok()?.parse::<i64>().ok()
}
