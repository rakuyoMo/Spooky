//! 引用日志模型、104 字节零拷贝索引打包以及分支引用日志读取与恢复服务。

use memchr::{memchr_iter, memmem};

use crate::git::{GitRunner, LOG_OPTIONS, is_valid_object_id};
use crate::runtime::CancelToken;

use super::HistoryError;
use super::commit::{
    HistoryCommit, HistoryCommitIndex, decode_span, materialize_commit, parse_commit_record_spans,
    slice_span, write_commit_index_le,
};

/// 与 `parse_reflog_entries_indexed` 配套的 `git log` 格式：选择器与说明在前，后接提交的 10 个字段。
pub const REFLOG_FORMAT: &str =
    "--format=tformat:%gD%x00%gs%x00%H%x00%T%x00%P%x00%an%x00%ae%x00%at%x00%cn%x00%ce%x00%ct%x00%B";

/// 平面索引记录表中每条引用日志描述符的固定字节步长（80 字节提交描述符 + 24 字节引用日志扩展字段）。
pub const REFLOG_RECORD_STRIDE: usize = 104;

/// 引用日志动作标记的三类配色：合并类、移动类与提交类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReflogCategory {
    /// 合并、拉取与变基。
    Merge,

    /// 检出、重置与分支操作等只移动引用的动作。
    Move,

    /// 提交、摘取与反转等生成新提交的动作。
    Commit,
}

/// 引用日志条目在原始字节缓冲区中的零拷贝偏移索引。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReflogEntryIndex {
    /// 记录在本次查询结果中的位置，从 `offset` 起编号。
    pub id: u64,

    /// 记录写入的 Unix 秒时间戳。
    pub date: i64,

    /// 引用日志说明切片的偏移与长度。
    pub message: (u32, u32),

    /// 这次移动后引用指向的提交偏移索引。
    pub commit: HistoryCommitIndex,
}

/// 引用日志里的一条记录：引用在某一时刻移到的提交，以及这次移动的说明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogEntry {
    /// 记录在本次查询结果中的位置，从 `offset` 起编号；同一提交可以出现多次，靠位置区分。
    pub id: u64,

    /// 记录写入的 Unix 秒时间戳。
    pub date: i64,

    /// 引用日志的说明，如 `checkout: moving from main to feature`。
    pub message: String,

    /// 这次移动后引用指向的提交。
    pub commit: HistoryCommit,
}

impl ReflogEntry {
    /// 说明里的命令名：第一个词去掉结尾的冒号，如 `commit`、`checkout`、`reset`。
    pub fn command(&self) -> &str {
        let word = self.message.split(' ').next().unwrap_or("");
        word.strip_suffix(':').unwrap_or(word)
    }

    /// 动作标记的配色类别，由命令名决定。
    pub fn category(&self) -> ReflogCategory {
        match self.command() {
            "merge" | "pull" | "rebase" => ReflogCategory::Merge,
            "commit" | "cherry-pick" | "revert" | "am" => ReflogCategory::Commit,
            _ => ReflogCategory::Move,
        }
    }
}

/// 一页引用日志与继续加载标记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogPage {
    /// 当前页的记录，从新到旧。
    pub entries: Vec<ReflogEntry>,

    /// 下一页是否仍有记录。
    pub has_more: bool,
}

/// 供跨 FFI 零拷贝传输的原始引用日志分页数据与 104 字节小端序定长描述符表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogPageRaw {
    /// 经 NUL 分隔的原始引用日志字节，已截断至本页末条记录结束位置。
    pub raw_bytes: Vec<u8>,

    /// 按 `REFLOG_RECORD_STRIDE`（104 字节）打包的连续描述符表。
    pub records: Vec<u8>,

    /// 下一页是否仍有记录。
    pub has_more: bool,
}

/// 单遍扫描 `REFLOG_FORMAT` 输出（每条记录 12 个 NUL 字段），校验选择器时间与提交字段并生成偏移索引。
pub fn parse_reflog_entries_indexed(
    data: &[u8],
    offset: u64,
) -> Result<Vec<ReflogEntryIndex>, HistoryError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    if data.last() != Some(&0) || data.len() > u32::MAX as usize {
        return Err(HistoryError::MalformedOutput("reflog".to_owned()));
    }

    let mut indices = Vec::new();
    let mut spans = [(0u32, 0u32); 12];
    let mut field_idx = 0usize;
    let mut start = 0usize;
    let mut position = 0u64;

    for end in memchr_iter(0, data) {
        let len = end - start;
        spans[field_idx] = (start as u32, len as u32);
        start = end + 1;
        field_idx += 1;

        if field_idx == 12 {
            let date = parse_selector_date(slice_span(data, spans[0]))?;

            let commit_spans: [(u32, u32); 10] = spans[2..12]
                .try_into()
                .map_err(|_| HistoryError::MalformedOutput("reflog".to_owned()))?;

            let commit = parse_commit_record_spans(data, &commit_spans, start, "log")?;

            let id = offset
                .checked_add(position)
                .ok_or_else(|| HistoryError::MalformedOutput("reflog".to_owned()))?;

            indices.push(ReflogEntryIndex {
                id,
                date,
                message: spans[1],
                commit,
            });

            field_idx = 0;
            position += 1;
        }
    }

    if field_idx != 0 {
        return Err(HistoryError::MalformedOutput("reflog".to_owned()));
    }

    Ok(indices)
}

/// 将 `ReflogEntryIndex` 切片打包为 104 字节小端序定长描述符表。
pub fn encode_reflog_records(indices: &[ReflogEntryIndex]) -> Vec<u8> {
    let mut out = Vec::with_capacity(indices.len() * REFLOG_RECORD_STRIDE);

    for index in indices {
        write_commit_index_le(&index.commit, &mut out);
        out.extend_from_slice(&index.id.to_le_bytes());
        out.extend_from_slice(&index.date.to_le_bytes());
        out.extend_from_slice(&index.message.0.to_le_bytes());
        out.extend_from_slice(&index.message.1.to_le_bytes());
    }

    out
}

/// 单遍解析 `REFLOG_FORMAT` 输出并构造 `ReflogEntry` 列表。
pub fn parse_reflog_entries(data: &[u8], offset: u64) -> Result<Vec<ReflogEntry>, HistoryError> {
    let indices = parse_reflog_entries_indexed(data, offset)?;

    Ok(indices
        .iter()
        .map(|index| ReflogEntry {
            id: index.id,
            date: index.date,
            message: decode_span(data, index.message),
            commit: materialize_commit(data, &index.commit),
        })
        .collect())
}

/// `HEAD` 与本地分支的引用日志：分页读取、按说明搜索，以及把分支恢复到某条记录。
#[derive(Debug, Clone)]
pub struct RepositoryReflog {
    /// 共享的本机或服务器执行器。
    runner: GitRunner,
}

impl RepositoryReflog {
    /// 创建引用日志服务。
    pub fn new(runner: GitRunner) -> Self {
        Self { runner }
    }

    /// 返回关联的 Git 执行器引用。
    pub fn runner(&self) -> &GitRunner {
        &self.runner
    }

    /// 只接受 `HEAD` 与本地分支完整引用名，挡住选项与修订表达式。
    pub fn is_valid_reference(reference: &str) -> bool {
        reference == "HEAD"
            || (reference.starts_with("refs/heads/")
                && !reference.contains("@{")
                && !reference.contains(".."))
    }

    /// 读取一页引用日志；搜索只匹配记录说明，不区分大小写，按字面匹配。
    pub async fn page(
        &self,
        reference: &str,
        matching: &str,
        offset: u64,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<ReflogPage, HistoryError> {
        let (raw_bytes, indices, has_more) = self
            .fetch_page_indexed(reference, matching, offset, limit, cancel)
            .await?;

        let entries = indices
            .iter()
            .map(|index| ReflogEntry {
                id: index.id,
                date: index.date,
                message: decode_span(&raw_bytes, index.message),
                commit: materialize_commit(&raw_bytes, &index.commit),
            })
            .collect();

        Ok(ReflogPage { entries, has_more })
    }

    /// 读取一页引用日志原始字节与 104 字节小端序描述符表；存在下一页时截断多余记录。
    pub async fn page_raw(
        &self,
        reference: &str,
        matching: &str,
        offset: u64,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<ReflogPageRaw, HistoryError> {
        let (raw_bytes, indices, has_more) = self
            .fetch_page_indexed(reference, matching, offset, limit, cancel)
            .await?;

        Ok(ReflogPageRaw {
            raw_bytes,
            records: encode_reflog_records(&indices),
            has_more,
        })
    }

    /// 把本地分支移回某条记录的提交，不动索引与工作区；分支已不在 `expected` 上时 Git 拒绝更新。
    pub async fn restore(
        &self,
        branch: &str,
        to: &str,
        expected: &str,
        cancel: CancelToken,
    ) -> Result<(), HistoryError> {
        if !branch.starts_with("refs/heads/")
            || !Self::is_valid_reference(branch)
            || !is_valid_object_id(to)
            || !is_valid_object_id(expected)
        {
            return Err(HistoryError::InvalidQuery);
        }

        let args = vec![
            "update-ref".to_owned(),
            "-m".to_owned(),
            format!("reflog: moving to {to}"),
            branch.to_owned(),
            to.to_owned(),
            expected.to_owned(),
        ];

        self.runner.run(&args, None, cancel).await?;
        Ok(())
    }

    /// 读取一页引用日志并生成截断后的零拷贝索引表，供 `page` 与 `page_raw` 共用。
    async fn fetch_page_indexed(
        &self,
        reference: &str,
        matching: &str,
        offset: u64,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<(Vec<u8>, Vec<ReflogEntryIndex>, bool), HistoryError> {
        if !Self::is_valid_reference(reference) || limit == 0 {
            return Err(HistoryError::InvalidQuery);
        }

        let filter = matching.trim();

        let mut args: Vec<String> = LOG_OPTIONS.iter().map(|opt| (*opt).to_owned()).collect();
        args.extend([
            "log".to_owned(),
            "--walk-reflogs".to_owned(),
            "--no-color".to_owned(),
            "--no-decorate".to_owned(),
            "--no-patch".to_owned(),
            "-z".to_owned(),
            "--date=unix".to_owned(),
            REFLOG_FORMAT.to_owned(),
        ]);

        if !filter.is_empty() {
            args.push("--regexp-ignore-case".to_owned());
            args.push("--fixed-strings".to_owned());
            args.push(format!("--grep-reflog={filter}"));
        }

        args.push(format!("--max-count={}", limit + 1));
        args.push(format!("--skip={offset}"));
        args.push(reference.to_owned());
        args.push("--".to_owned());

        let mut output = self.runner.run(&args, None, cancel).await?;
        let mut indices = parse_reflog_entries_indexed(&output, offset)?;
        let has_more = indices.len() > limit;

        if has_more {
            indices.truncate(limit);
            let byte_end = indices.last().map_or(0, |index| index.commit.record_end);
            output.truncate(byte_end);
        }

        Ok((output, indices, has_more))
    }
}

/// 从 `HEAD@{1792839575}` 这样的选择器里取出 Unix 秒；取最后一个 `@{` 兼容任意引用名。
fn parse_selector_date(selector: &[u8]) -> Result<i64, HistoryError> {
    let Some(without_brace) = selector.strip_suffix(b"}") else {
        return Err(HistoryError::MalformedOutput("reflog".to_owned()));
    };

    let Some(open_pos) = memmem::rfind(without_brace, b"@{") else {
        return Err(HistoryError::MalformedOutput("reflog".to_owned()));
    };

    let seconds_bytes = &without_brace[open_pos + 2..];

    std::str::from_utf8(seconds_bytes)
        .ok()
        .and_then(|text| text.parse::<i64>().ok())
        .ok_or_else(|| HistoryError::MalformedOutput("reflog".to_owned()))
}
