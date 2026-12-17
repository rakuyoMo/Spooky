//! 仓库提交历史查询、版本比较、引用日志、提交图与签名校验的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use spooky_core::file_views::FileViewsError;
use spooky_core::git::{GitCommandResult, GitRunner};
use spooky_core::history::{
    CommitDiffRaw, CommitFileChange, CommitGraph, CommitGraphRow, CommitGraphSegment, CommitObject,
    CommitSignature, DiffOptions, HistoryError, HistoryOrder, HistoryPageRaw, HistoryPatternType,
    HistoryQuerySpec, MergeDiffMode, ReflogPageRaw, RepositoryHistory, RepositoryReflog,
    RevisionComparison, SignatureStatus, accepts_posix_regex, encode_history_records,
    encode_reflog_records, has_signature_header, parse_commit_file_changes, parse_commit_objects,
    parse_commit_signatures, parse_history_commits_indexed, parse_reflog_entries_indexed,
    parse_tag_verification, verify_commit_signatures, verify_tag_signature,
};
use spooky_core::working_copy::WorkingCopyError;

use crate::file_views::{FfiFileContributor, FfiRepositoryContributors};
use crate::git::{FfiGitCommandResult, FfiGitErrorKind, FfiGitRunner, format_git_error};
use crate::runtime::FfiCancelToken;
use crate::ssh::{FfiRemoteCommandResult, FfiSshErrorKind, format_ssh_error};
use crate::working_copy::{FfiParsedDiff, FfiWorkingCopyError, encode_parsed_diff};

/// 历史查询、补丁解析与签名校验失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiHistoryError {
    /// 查询参数非法，无法对应到有效对象、引用或分页范围。
    InvalidQuery,

    /// 结构化 Git 输出损坏或格式不符合预期。
    MalformedOutput {
        /// 出错的读取上下文名称。
        context: String,
    },

    /// 补丁结构或行数不符合统一 diff 格式。
    MalformedDiff,

    /// 底层 Git 命令执行失败。
    Git {
        /// 本次调用已取得的结果。
        result: FfiGitCommandResult,

        /// 分类后的错误类别。
        kind: FfiGitErrorKind,

        /// 进程基础设施诊断文本。
        diagnostic: Option<String>,
    },

    /// 底层 SSH 传输通道错误。
    Ssh {
        /// 错误分类。
        kind: FfiSshErrorKind,

        /// 关联的命令执行结果（若有）。
        result: Option<FfiRemoteCommandResult>,

        /// 不含敏感路径或输出的基础设施诊断信息。
        diagnostic: Option<String>,
    },
}

impl fmt::Display for FfiHistoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::MalformedOutput { context } => {
                write!(formatter, "malformed output ({context})")
            }

            Self::MalformedDiff => formatter.write_str("malformed diff"),

            Self::Git {
                result,
                kind,
                diagnostic,
            } => format_git_error(formatter, result, *kind, diagnostic.as_deref()),

            Self::Ssh {
                kind, diagnostic, ..
            } => format_ssh_error(formatter, *kind, diagnostic.as_deref()),
        }
    }
}

impl std::error::Error for FfiHistoryError {}

impl From<HistoryError> for FfiHistoryError {
    fn from(error: HistoryError) -> Self {
        match error {
            HistoryError::InvalidQuery => Self::InvalidQuery,

            HistoryError::MalformedOutput(context) => Self::MalformedOutput { context },

            HistoryError::WorkingCopy(WorkingCopyError::MalformedDiff) => Self::MalformedDiff,

            HistoryError::WorkingCopy(other) => Self::MalformedOutput {
                context: other.to_string(),
            },

            HistoryError::Git(err) => Self::Git {
                result: err.result.into(),
                kind: err.kind.into(),
                diagnostic: err.diagnostic,
            },

            HistoryError::Ssh(err) => Self::Ssh {
                kind: err.kind.into(),
                result: err.result.map(Into::into),
                diagnostic: err.diagnostic,
            },
        }
    }
}

impl From<FileViewsError> for FfiHistoryError {
    fn from(error: FileViewsError) -> Self {
        HistoryError::from(error).into()
    }
}

impl From<FfiWorkingCopyError> for FfiHistoryError {
    fn from(error: FfiWorkingCopyError) -> Self {
        match error {
            FfiWorkingCopyError::MalformedDiff => Self::MalformedDiff,

            other => Self::MalformedOutput {
                context: other.to_string(),
            },
        }
    }
}

/// Diff 显示选项的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffOptions {
    /// 改动前后保留的上下文行数；不足 1 行按 1 行处理。
    pub context_lines: i32,

    /// 显示整个文件，此时忽略 `context_lines`。
    pub shows_entire_file: bool,

    /// 忽略所有空白差异。
    pub ignores_whitespace: bool,
}

impl From<FfiDiffOptions> for DiffOptions {
    fn from(options: FfiDiffOptions) -> Self {
        Self {
            context_lines: options.context_lines,
            shows_entire_file: options.shows_entire_file,
            ignores_whitespace: options.ignores_whitespace,
        }
    }
}

impl From<DiffOptions> for FfiDiffOptions {
    fn from(options: DiffOptions) -> Self {
        Self {
            context_lines: options.context_lines,
            shows_entire_file: options.shows_entire_file,
            ignores_whitespace: options.ignores_whitespace,
        }
    }
}

/// 合并提交在提交详情中的 Diff 方式 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiMergeDiffMode {
    /// 合并提交不显示改动，变更集为空。
    Off,

    /// 与第一父提交比较，输出与普通提交相同。
    FirstParent,

    /// 组合 Diff：只列出与每个父提交都不同的文件。
    MergedFilePaths,
}

impl From<FfiMergeDiffMode> for MergeDiffMode {
    fn from(mode: FfiMergeDiffMode) -> Self {
        match mode {
            FfiMergeDiffMode::Off => Self::Off,
            FfiMergeDiffMode::FirstParent => Self::FirstParent,
            FfiMergeDiffMode::MergedFilePaths => Self::MergedFilePaths,
        }
    }
}

impl From<MergeDiffMode> for FfiMergeDiffMode {
    fn from(mode: MergeDiffMode) -> Self {
        match mode {
            MergeDiffMode::Off => Self::Off,
            MergeDiffMode::FirstParent => Self::FirstParent,
            MergeDiffMode::MergedFilePaths => Self::MergedFilePaths,
        }
    }
}

/// 历史提交排列方式的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHistoryOrder {
    /// Git 默认的提交人日期倒序。
    Default,

    /// 子提交总在父提交之前，同一分支上的提交尽量相邻。
    Topological,

    /// 子提交总在父提交之前，其余按提交人日期倒序。
    Date,
}

impl From<FfiHistoryOrder> for HistoryOrder {
    fn from(order: FfiHistoryOrder) -> Self {
        match order {
            FfiHistoryOrder::Default => Self::Default,
            FfiHistoryOrder::Topological => Self::Topological,
            FfiHistoryOrder::Date => Self::Date,
        }
    }
}

impl From<HistoryOrder> for FfiHistoryOrder {
    fn from(order: HistoryOrder) -> Self {
        match order {
            HistoryOrder::Default => Self::Default,
            HistoryOrder::Topological => Self::Topological,
            HistoryOrder::Date => Self::Date,
        }
    }
}

/// 历史查询正则匹配写法的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHistoryPatternType {
    /// 基本正则。
    Basic,

    /// 扩展正则。
    Extended,

    /// 按字面匹配。
    Fixed,

    /// Perl 正则。
    Perl,
}

impl From<FfiHistoryPatternType> for HistoryPatternType {
    fn from(pattern_type: FfiHistoryPatternType) -> Self {
        match pattern_type {
            FfiHistoryPatternType::Basic => Self::Basic,
            FfiHistoryPatternType::Extended => Self::Extended,
            FfiHistoryPatternType::Fixed => Self::Fixed,
            FfiHistoryPatternType::Perl => Self::Perl,
        }
    }
}

impl From<HistoryPatternType> for FfiHistoryPatternType {
    fn from(pattern_type: HistoryPatternType) -> Self {
        match pattern_type {
            HistoryPatternType::Basic => Self::Basic,
            HistoryPatternType::Extended => Self::Extended,
            HistoryPatternType::Fixed => Self::Fixed,
            HistoryPatternType::Perl => Self::Perl,
        }
    }
}

/// 历史列表查询条件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryQuery {
    /// 提交排列方式。
    pub order: FfiHistoryOrder,

    /// 合并提交是否只沿第一父提交向前。
    pub first_parent_only: bool,

    /// 提交信息筛选模式列表。
    pub messages: Vec<String>,

    /// 作者姓名或邮箱筛选模式列表。
    pub authors: Vec<String>,

    /// 提交人姓名或邮箱筛选模式列表。
    pub committers: Vec<String>,

    /// 提交人时间下限（Unix 秒，包含）。
    pub since: Option<i64>,

    /// 提交人时间上限（Unix 秒，包含）。
    pub until: Option<i64>,

    /// 按字面匹配的文件或目录路径列表。
    pub paths: Vec<String>,

    /// 提交哈希前缀列表。
    pub hash_prefixes: Vec<String>,

    /// 说明、作者与提交人条件的匹配写法。
    pub pattern_type: FfiHistoryPatternType,
}

impl From<FfiHistoryQuery> for HistoryQuerySpec {
    fn from(query: FfiHistoryQuery) -> Self {
        Self {
            order: query.order.into(),
            first_parent_only: query.first_parent_only,
            messages: query.messages,
            authors: query.authors,
            committers: query.committers,
            since: query.since,
            until: query.until,
            paths: query.paths,
            hash_prefixes: query.hash_prefixes,
            pattern_type: query.pattern_type.into(),
        }
    }
}

impl From<HistoryQuerySpec> for FfiHistoryQuery {
    fn from(query: HistoryQuerySpec) -> Self {
        Self {
            order: query.order.into(),
            first_parent_only: query.first_parent_only,
            messages: query.messages,
            authors: query.authors,
            committers: query.committers,
            since: query.since,
            until: query.until,
            paths: query.paths,
            hash_prefixes: query.hash_prefixes,
            pattern_type: query.pattern_type.into(),
        }
    }
}

/// 跨 FFI 零拷贝传输的历史提交分页原始字节与定长描述符表。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryPage {
    /// 经 NUL 分隔的原始提交字节，已截断至本页末条提交结束位置。
    pub raw_bytes: Vec<u8>,

    /// 按 80 字节小端序打包的连续提交描述符表。
    pub records: Vec<u8>,

    /// 下一页是否仍有数据。
    pub has_more: bool,
}

impl From<HistoryPageRaw> for FfiHistoryPage {
    fn from(page: HistoryPageRaw) -> Self {
        Self {
            raw_bytes: page.raw_bytes,
            records: page.records,
            has_more: page.has_more,
        }
    }
}

/// 跨 FFI 零拷贝传输的引用日志分页原始字节与定长描述符表。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiReflogPage {
    /// 经 NUL 分隔的原始引用日志字节，已截断至本页末条记录结束位置。
    pub raw_bytes: Vec<u8>,

    /// 按 104 字节小端序打包的连续引用日志描述符表。
    pub records: Vec<u8>,

    /// 下一页是否仍有数据。
    pub has_more: bool,
}

impl From<ReflogPageRaw> for FfiReflogPage {
    fn from(page: ReflogPageRaw) -> Self {
        Self {
            raw_bytes: page.raw_bytes,
            records: page.records,
            has_more: page.has_more,
        }
    }
}

/// 提交变更集中单个文件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitFileChange {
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

impl From<CommitFileChange> for FfiCommitFileChange {
    fn from(change: CommitFileChange) -> Self {
        Self {
            path: change.path,
            original_path: change.original_path,
            status: change.status,
            additions: change.additions,
            deletions: change.deletions,
        }
    }
}

impl From<FfiCommitFileChange> for CommitFileChange {
    fn from(change: FfiCommitFileChange) -> Self {
        Self {
            path: change.path,
            original_path: change.original_path,
            status: change.status,
            additions: change.additions,
            deletions: change.deletions,
        }
    }
}

/// 历史补丁的原始字节、按阈值条件解析后的紧凑 Diff 与纯空白标记 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitDiff {
    /// 单次补丁总字节数。
    pub byte_count: u64,

    /// 忽略空白后没有剩下任何改动。
    pub only_whitespace_changes: bool,

    /// 补丁原始字节；超出阈值且未放行大 Diff 时为空。
    pub patch: Vec<u8>,

    /// 未超阈值、已放行或二进制补丁的解析结果；超阈值未放行时为 `None`。
    pub parsed_diff: Option<FfiParsedDiff>,
}

impl TryFrom<CommitDiffRaw> for FfiCommitDiff {
    type Error = FfiHistoryError;

    fn try_from(diff: CommitDiffRaw) -> Result<Self, Self::Error> {
        let byte_count =
            u64::try_from(diff.byte_count).map_err(|_| FfiHistoryError::MalformedDiff)?;

        let parsed_diff = diff.parsed_diff.map(encode_parsed_diff).transpose()?;

        Ok(Self {
            byte_count,
            only_whitespace_changes: diff.only_whitespace_changes,
            patch: diff.patch,
            parsed_diff,
        })
    }
}

/// 提交图单条线段几何描述的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitGraphSegment {
    /// 同一父链持续使用的颜色标识，从 1 开始。
    pub line: u32,

    /// 上沿列；起始段为圆点列。
    pub start: u32,

    /// 下沿列；终止段为圆点列。
    pub end: u32,

    /// 是否从当前提交圆点出发。
    pub starts_at_commit: bool,

    /// 是否在当前提交圆点终止。
    pub ends_at_commit: bool,
}

impl From<CommitGraphSegment> for FfiCommitGraphSegment {
    fn from(segment: CommitGraphSegment) -> Self {
        Self {
            line: u32::try_from(segment.line).unwrap_or(u32::MAX),
            start: u32::try_from(segment.start).unwrap_or(u32::MAX),
            end: u32::try_from(segment.end).unwrap_or(u32::MAX),
            starts_at_commit: segment.starts_at_commit,
            ends_at_commit: segment.ends_at_commit,
        }
    }
}

/// 单行提交图几何布局的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitGraphRow {
    /// 提交圆点所在列。
    pub column: u32,

    /// 本行的所有线段。
    pub segments: Vec<FfiCommitGraphSegment>,
}

impl From<CommitGraphRow> for FfiCommitGraphRow {
    fn from(row: CommitGraphRow) -> Self {
        Self {
            column: u32::try_from(row.column).unwrap_or(u32::MAX),
            segments: row.segments.into_iter().map(Into::into).collect(),
        }
    }
}

/// 增量计算提交图列号与线段的线程安全 FFI 状态机对象。
#[derive(uniffi::Object)]
pub struct FfiCommitGraph {
    /// 受互斥锁保护的底层提交图状态。
    inner: Mutex<CommitGraph>,
}

#[uniffi::export]
impl FfiCommitGraph {
    /// 创建空提交图状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(CommitGraph::new()),
        })
    }

    /// 复制当前提交图活动线段状态，供分支分页或快照续接使用。
    pub fn duplicate(&self) -> Arc<Self> {
        let cloned = lock_mutex(&self.inner).clone();

        Arc::new(Self {
            inner: Mutex::new(cloned),
        })
    }

    /// 追加单个提交并返回该行圆点列与线段几何布局。
    pub fn append(
        &self,
        commit_id: String,
        parents: Vec<String>,
        first_parent_only: bool,
    ) -> FfiCommitGraphRow {
        lock_mutex(&self.inner)
            .append(&commit_id, &parents, first_parent_only)
            .into()
    }
}

impl Default for FfiCommitGraph {
    fn default() -> Self {
        Self {
            inner: Mutex::new(CommitGraph::new()),
        }
    }
}

/// 签名校验结果状态的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSignatureStatus {
    /// 签名有效且密钥受信任。
    Good,

    /// 签名与内容对不上。
    Bad,

    /// 签名有效但密钥可信度未知。
    UnknownValidity,

    /// 签名有效但已过期。
    Expired,

    /// 签名有效但签名密钥已过期。
    ExpiredKey,

    /// 签名有效但签名密钥已吊销。
    RevokedKey,

    /// 带签名但无法校验。
    CannotCheck,

    /// 没有签名。
    Unsigned,
}

impl From<SignatureStatus> for FfiSignatureStatus {
    fn from(status: SignatureStatus) -> Self {
        match status {
            SignatureStatus::Good => Self::Good,
            SignatureStatus::Bad => Self::Bad,
            SignatureStatus::UnknownValidity => Self::UnknownValidity,
            SignatureStatus::ExpiredSignature => Self::Expired,
            SignatureStatus::ExpiredKey => Self::ExpiredKey,
            SignatureStatus::RevokedKey => Self::RevokedKey,
            SignatureStatus::CannotCheck => Self::CannotCheck,
            SignatureStatus::Unsigned => Self::Unsigned,
        }
    }
}

impl From<FfiSignatureStatus> for SignatureStatus {
    fn from(status: FfiSignatureStatus) -> Self {
        match status {
            FfiSignatureStatus::Good => Self::Good,
            FfiSignatureStatus::Bad => Self::Bad,
            FfiSignatureStatus::UnknownValidity => Self::UnknownValidity,
            FfiSignatureStatus::Expired => Self::ExpiredSignature,
            FfiSignatureStatus::ExpiredKey => Self::ExpiredKey,
            FfiSignatureStatus::RevokedKey => Self::RevokedKey,
            FfiSignatureStatus::CannotCheck => Self::CannotCheck,
            FfiSignatureStatus::Unsigned => Self::Unsigned,
        }
    }
}

/// 提交或附注标签签名的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitSignature {
    /// 校验结果状态。
    pub status: FfiSignatureStatus,

    /// 签名者身份文本。
    pub signer: String,

    /// 签名所用密钥标识或指纹。
    pub key: String,

    /// OpenPGP 主密钥指纹；SSH 签名为空。
    pub primary_fingerprint: String,

    /// 签名所用密钥指纹。
    pub fingerprint: String,
}

impl From<CommitSignature> for FfiCommitSignature {
    fn from(signature: CommitSignature) -> Self {
        Self {
            status: signature.status.into(),
            signer: signature.signer,
            key: signature.key,
            primary_fingerprint: signature.primary_fingerprint,
            fingerprint: signature.fingerprint,
        }
    }
}

impl From<FfiCommitSignature> for CommitSignature {
    fn from(signature: FfiCommitSignature) -> Self {
        Self {
            status: signature.status.into(),
            signer: signature.signer,
            key: signature.key,
            primary_fingerprint: signature.primary_fingerprint,
            fingerprint: signature.fingerprint,
        }
    }
}

/// 提交哈希与对应签名结果的条目 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSignatureEntry {
    /// 提交完整对象哈希。
    pub commit_id: String,

    /// 对应的签名校验结果。
    pub signature: FfiCommitSignature,
}

/// `cat-file --batch` 解析出的单个 Git 提交对象 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitObject {
    /// 对象完整哈希。
    pub id: String,

    /// Git 对象类型。
    pub object_type: String,

    /// 对象原始内容字节。
    pub content: Vec<u8>,
}

impl From<CommitObject> for FfiCommitObject {
    fn from(object: CommitObject) -> Self {
        Self {
            id: object.id,
            object_type: "commit".to_owned(),
            content: object.content,
        }
    }
}

/// 按 POSIX BRE 或 ERE 规则校验正则模式能否编译。
#[uniffi::export]
pub fn history_validate_posix_regex(pattern: String, extended: bool) -> bool {
    accepts_posix_regex(&pattern, extended)
}

/// 单遍扫描 `HISTORY_COMMIT_FORMAT` 输出并生成 80 字节小端序描述符表。
#[uniffi::export]
pub fn history_parse_commits_records(data: Vec<u8>) -> Result<Vec<u8>, FfiHistoryError> {
    let indices = parse_history_commits_indexed(&data)?;
    Ok(encode_history_records(&indices))
}

/// 解析 `git show` / `git diff` 的 `--raw --numstat -z` 变更集输出。
#[uniffi::export]
pub fn history_parse_commit_file_changes(
    data: Vec<u8>,
    combined: bool,
) -> Result<Vec<FfiCommitFileChange>, FfiHistoryError> {
    let changes = parse_commit_file_changes(&data, combined)?;
    Ok(changes.into_iter().map(Into::into).collect())
}

/// 单遍扫描 `REFLOG_FORMAT` 输出并生成 104 字节小端序描述符表。
#[uniffi::export]
pub fn history_parse_reflog_records(
    data: Vec<u8>,
    offset: u64,
) -> Result<Vec<u8>, FfiHistoryError> {
    let indices = parse_reflog_entries_indexed(&data, offset)?;
    Ok(encode_reflog_records(&indices))
}

/// 解析 `COMMIT_SIGNATURE_FORMAT` 的提交签名输出为有序条目列表。
#[uniffi::export]
pub fn history_parse_commit_signatures(
    data: Vec<u8>,
) -> Result<Vec<FfiSignatureEntry>, FfiHistoryError> {
    let signatures = parse_commit_signatures(&data)?;
    Ok(collect_signature_entries(signatures))
}

/// 解析 `cat-file --batch` 读出的 Git 提交对象列表。
#[uniffi::export]
pub fn history_parse_commit_objects(
    data: Vec<u8>,
) -> Result<Vec<FfiCommitObject>, FfiHistoryError> {
    let objects = parse_commit_objects(&data)?;
    Ok(objects.into_iter().map(Into::into).collect())
}

/// 判断提交对象头部是否带有 `gpgsig` 或 `gpgsig-sha256` 签名头。
#[uniffi::export]
pub fn history_commit_object_has_signature(content: Vec<u8>) -> bool {
    has_signature_header(&content)
}

/// 解析 `git verify-tag --raw` 的命令结果并返回签名状态。
#[uniffi::export]
pub fn history_parse_tag_verification(result: FfiGitCommandResult) -> FfiCommitSignature {
    let core_result: GitCommandResult = result.into();
    parse_tag_verification(&core_result).into()
}

/// 从 `rev-list` 每行一个哈希的输出中查找提交的 0-based 下标。
#[uniffi::export]
pub fn history_parse_rev_list_position(
    commit: String,
    output: Vec<u8>,
) -> Result<Option<u64>, FfiHistoryError> {
    let pos = RepositoryHistory::parse_rev_list_position(&commit, &output)?;
    pos.map(|value| u64::try_from(value).map_err(|_| FfiHistoryError::InvalidQuery))
        .transpose()
}

/// 异步读取固定根集合的一页原始提交字节与 80 字节定长描述符表。
#[uniffi::export]
pub async fn history_page(
    runner: Arc<FfiGitRunner>,
    roots: Vec<String>,
    query: FfiHistoryQuery,
    offset: u64,
    limit: u64,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiHistoryPage, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let offset = to_usize(offset)?;
        let limit = to_usize(limit)?;
        let core_query: HistoryQuerySpec = query.into();

        let page = RepositoryHistory::new(core_runner)
            .page_raw(&roots, &core_query, offset, limit, cancel)
            .await?;

        Ok(page.into())
    })
    .await
}

/// 异步读取指定提交的文件变更集。
#[uniffi::export]
pub async fn history_changes(
    runner: Arc<FfiGitRunner>,
    commit: String,
    merge_mode: FfiMergeDiffMode,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiCommitFileChange>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let changes = RepositoryHistory::new(core_runner)
            .changes(&commit, merge_mode.into(), cancel)
            .await?;

        Ok(changes.into_iter().map(Into::into).collect())
    })
    .await
}

/// 异步加载指定提交下单个文件的补丁与按阈值解析后的 Diff。
#[expect(
    clippy::too_many_arguments,
    reason = "FFI 导出入口需透传合并模式、Diff 选项、阈值与放行开关"
)]
#[uniffi::export]
pub async fn history_diff(
    runner: Arc<FfiGitRunner>,
    commit: String,
    file: FfiCommitFileChange,
    merge_mode: FfiMergeDiffMode,
    options: FfiDiffOptions,
    warning_kilobytes: u64,
    show_large: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiCommitDiff, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let warning_kb = to_usize(warning_kilobytes)?;
        let core_file: CommitFileChange = file.into();
        let core_options: DiffOptions = options.into();

        let raw = RepositoryHistory::new(core_runner)
            .diff(
                &commit,
                &core_file,
                merge_mode.into(),
                &core_options,
                warning_kb,
                show_large,
                cancel,
            )
            .await?;

        FfiCommitDiff::try_from(raw)
    })
    .await
}

/// 异步统计固定根集合按查询筛选后的提交数，最多数到 `limit`。
#[uniffi::export]
pub async fn history_count(
    runner: Arc<FfiGitRunner>,
    roots: Vec<String>,
    query: FfiHistoryQuery,
    limit: u64,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<u64, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let limit = to_usize(limit)?;
        let core_query: HistoryQuerySpec = query.into();

        let total = RepositoryHistory::new(core_runner)
            .count(&roots, &core_query, limit, cancel)
            .await?;

        u64::try_from(total).map_err(|_| FfiHistoryError::InvalidQuery)
    })
    .await
}

/// 异步查询提交在固定根集合历史中的 0-based 位置下标，只检查前 `limit` 条。
#[uniffi::export]
pub async fn history_position(
    runner: Arc<FfiGitRunner>,
    commit: String,
    roots: Vec<String>,
    query: FfiHistoryQuery,
    limit: u64,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<u64>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let limit = to_usize(limit)?;
        let core_query: HistoryQuerySpec = query.into();

        let pos = RepositoryHistory::new(core_runner)
            .position(&commit, &roots, &core_query, limit, cancel)
            .await?;

        pos.map(|value| u64::try_from(value).map_err(|_| FfiHistoryError::InvalidQuery))
            .transpose()
    })
    .await
}

/// 异步判断指定提交是否可从固定根集合中的某一个到达。
#[uniffi::export]
pub async fn history_contains(
    runner: Arc<FfiGitRunner>,
    commit: String,
    roots: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<bool, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        RepositoryHistory::new(core_runner)
            .contains(&commit, &roots, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 异步查询仓库当前生效的 `grep` 正则写法。
#[uniffi::export]
pub async fn history_pattern_type(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiHistoryPatternType, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        RepositoryHistory::new(core_runner)
            .pattern_type(cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 异步批量校验一组提交的签名，返回各提交的签名校验状态条目列表。
#[uniffi::export]
pub async fn history_verify_commit_signatures(
    runner: Arc<FfiGitRunner>,
    commits: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiSignatureEntry>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let signatures = verify_commit_signatures(&core_runner, &commits, cancel).await?;
        Ok(collect_signature_entries(signatures))
    })
    .await
}

/// 异步校验单个附注标签的签名。
#[uniffi::export]
pub async fn history_verify_tag_signature(
    runner: Arc<FfiGitRunner>,
    reference: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiCommitSignature, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        verify_tag_signature(&core_runner, &reference, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 异步读取两个版本比较中目标独有的一页原始提交字节与 80 字节描述符表。
#[uniffi::export]
pub async fn comparison_commits(
    runner: Arc<FfiGitRunner>,
    base: String,
    target: String,
    offset: u64,
    limit: u64,
    query: FfiHistoryQuery,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiHistoryPage, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let offset = to_usize(offset)?;
        let limit = to_usize(limit)?;
        let core_query: HistoryQuerySpec = query.into();

        let page = RevisionComparison::new(core_runner, base, target)
            .commits_raw(offset, limit, &core_query, cancel)
            .await?;

        Ok(page.into())
    })
    .await
}

/// 异步读取目标独有提交中未经 `.mailmap` 合并的原始作者与提交人列表。
#[uniffi::export]
pub async fn comparison_search_contributors(
    runner: Arc<FfiGitRunner>,
    base: String,
    target: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiRepositoryContributors, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        RevisionComparison::new(core_runner, base, target)
            .search_contributors(cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 异步读取目标独有提交中经 `.mailmap` 合并的作者列表（按提交数降序）。
#[uniffi::export]
pub async fn comparison_contributors(
    runner: Arc<FfiGitRunner>,
    base: String,
    target: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiFileContributor>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let contributors = RevisionComparison::new(core_runner, base, target)
            .contributors(cancel)
            .await?;

        Ok(contributors.into_iter().map(Into::into).collect())
    })
    .await
}

/// 异步读取从 `base` 到 `target` 改动的文件清单。
#[uniffi::export]
pub async fn comparison_changes(
    runner: Arc<FfiGitRunner>,
    base: String,
    target: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiCommitFileChange>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let changes = RevisionComparison::new(core_runner, base, target)
            .changes(cancel)
            .await?;

        Ok(changes.into_iter().map(Into::into).collect())
    })
    .await
}

/// 异步读取两个版本比较下单个文件的补丁与解析结果。
#[expect(
    clippy::too_many_arguments,
    reason = "FFI 导出入口需透传基准/目标版本、文件变更、Diff 选项、阈值与放行开关"
)]
#[uniffi::export]
pub async fn comparison_diff(
    runner: Arc<FfiGitRunner>,
    base: String,
    target: String,
    file: FfiCommitFileChange,
    options: FfiDiffOptions,
    warning_kilobytes: u64,
    show_large: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiCommitDiff, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let warning_kb = to_usize(warning_kilobytes)?;
        let core_file: CommitFileChange = file.into();
        let core_options: DiffOptions = options.into();

        let raw = RevisionComparison::new(core_runner, base, target)
            .diff(&core_file, &core_options, warning_kb, show_large, cancel)
            .await?;

        FfiCommitDiff::try_from(raw)
    })
    .await
}

/// 异步读取引用日志分页原始字节与 104 字节小端序描述符表。
#[uniffi::export]
pub async fn reflog_page(
    runner: Arc<FfiGitRunner>,
    reference: String,
    matching: String,
    offset: u64,
    limit: u64,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiReflogPage, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let limit = to_usize(limit)?;

        let page = RepositoryReflog::new(core_runner)
            .page_raw(&reference, &matching, offset, limit, cancel)
            .await?;

        Ok(page.into())
    })
    .await
}

/// 异步将本地分支恢复到指定提交，要求分支当前仍指向 `expected`。
#[uniffi::export]
pub async fn reflog_restore(
    runner: Arc<FfiGitRunner>,
    branch: String,
    to: String,
    expected: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        RepositoryReflog::new(core_runner)
            .restore(&branch, &to, &expected, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度异步历史任务并统一映射调度异常。
pub(crate) async fn run_history_task<T, F, Fut>(
    runner: GitRunner,
    action: F,
) -> Result<T, FfiHistoryError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiHistoryError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHistoryError::Git {
                result: FfiGitCommandResult {
                    arguments: Vec::new(),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    termination: None,
                    is_cancelled: false,
                },
                kind: FfiGitErrorKind::ProcessIoFailed,
                diagnostic: Some(format!("history task failed: {error}")),
            })
        })
}

/// 将 `u64` 长度或偏移安全转换为当前平台 `usize`。
pub(crate) fn to_usize(value: u64) -> Result<usize, FfiHistoryError> {
    usize::try_from(value).map_err(|_| FfiHistoryError::InvalidQuery)
}

/// 将签名映射表按提交哈希排序并展开为 FFI 条目数组。
fn collect_signature_entries(
    signatures: std::collections::HashMap<String, CommitSignature>,
) -> Vec<FfiSignatureEntry> {
    let mut entries: Vec<FfiSignatureEntry> = signatures
        .into_iter()
        .map(|(commit_id, signature)| FfiSignatureEntry {
            commit_id,
            signature: signature.into(),
        })
        .collect();

    entries.sort_by(|left, right| left.commit_id.cmp(&right.commit_id));
    entries
}

/// 恢复可能中毒的互斥锁，确保提交图状态机不会因意外 panic 级联崩溃。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spooky_core::git::{GitCommandResult, GitError, GitErrorKind};
    use spooky_core::history::{HISTORY_RECORD_STRIDE, REFLOG_RECORD_STRIDE, build_commit_diff};
    use spooky_core::process::ProcessTerminationStatus;
    use spooky_core::ssh::{RemoteCommandResult, SshError, SshErrorKind};

    /// 验证 `FfiHistoryError` 对所有核心错误与工作区错误的映射及展示文案。
    #[test]
    fn history_error_conversions_preserve_all_variants() {
        let invalid = FfiHistoryError::from(HistoryError::InvalidQuery);
        assert_eq!(invalid, FfiHistoryError::InvalidQuery);
        assert_eq!(invalid.to_string(), "invalid query");

        let malformed = FfiHistoryError::from(HistoryError::MalformedOutput("log".to_owned()));
        assert_eq!(
            malformed,
            FfiHistoryError::MalformedOutput {
                context: "log".to_owned(),
            }
        );
        assert_eq!(malformed.to_string(), "malformed output (log)");

        let malformed_diff =
            FfiHistoryError::from(HistoryError::WorkingCopy(WorkingCopyError::MalformedDiff));
        assert_eq!(malformed_diff, FfiHistoryError::MalformedDiff);
        assert_eq!(malformed_diff.to_string(), "malformed diff");

        let stale = FfiHistoryError::from(FfiWorkingCopyError::StaleSnapshot);
        assert_eq!(
            stale,
            FfiHistoryError::MalformedOutput {
                context: "stale snapshot".to_owned(),
            }
        );

        let from_file_views = FfiHistoryError::from(FileViewsError::InvalidQuery);
        assert_eq!(from_file_views, FfiHistoryError::InvalidQuery);

        let git_err = HistoryError::Git(GitError {
            result: GitCommandResult::new(
                vec!["log".to_owned()],
                Vec::new(),
                Vec::new(),
                Some(ProcessTerminationStatus::Exited(128)),
                false,
            ),
            kind: GitErrorKind::NotRepository,
            diagnostic: None,
        });
        assert_eq!(
            FfiHistoryError::from(git_err.clone()).to_string(),
            git_err.to_string()
        );

        let ssh_err = HistoryError::Ssh(SshError::from_parts(
            SshErrorKind::Unavailable,
            Some(RemoteCommandResult::new(
                vec!["log".to_owned()],
                Vec::new(),
                Vec::new(),
                Some(ProcessTerminationStatus::Exited(255)),
                false,
            )),
            Some("broken pipe".to_owned()),
        ));
        assert_eq!(
            FfiHistoryError::from(ssh_err.clone()).to_string(),
            ssh_err.to_string()
        );
    }

    /// 验证 `FfiHistoryPage` 与 `FfiReflogPage` 的原始字节打包、步长校验和错误路径。
    #[test]
    fn history_and_reflog_pages_preserve_binary_strides() {
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let tree = "fedcba9876543210fedcba9876543210fedcba98";
        let parent = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        let raw_commit = format!(
            "{oid}\0{tree}\0{parent}\0Ada\0ada@example.com\01700000000\0Ada\0ada@example.com\01700000001\0Initial commit\n\nBody\0"
        )
        .into_bytes();

        let commit_records =
            history_parse_commits_records(raw_commit.clone()).expect("valid history records");
        assert_eq!(commit_records.len(), HISTORY_RECORD_STRIDE);

        let page = FfiHistoryPage::from(HistoryPageRaw {
            raw_bytes: raw_commit.clone(),
            records: commit_records.clone(),
            has_more: true,
        });
        assert!(page.has_more);
        assert_eq!(page.raw_bytes, raw_commit);
        assert_eq!(page.records, commit_records);

        assert!(matches!(
            history_parse_commits_records(b"bad\0".to_vec()),
            Err(FfiHistoryError::MalformedOutput { context }) if context == "log"
        ));

        let raw_reflog = format!(
            "HEAD@{{1700000123}}\0commit: add feature\0{oid}\0{tree}\0{parent}\0Ada\0ada@example.com\01700000000\0Ada\0ada@example.com\01700000001\0Initial commit\0"
        )
        .into_bytes();

        let reflog_records =
            history_parse_reflog_records(raw_reflog.clone(), 5).expect("valid reflog records");
        assert_eq!(reflog_records.len(), REFLOG_RECORD_STRIDE);

        // 80..88 字节区间为小端序 u64 id，88..96 为小端序 i64 date。
        assert_eq!(
            u64::from_le_bytes(reflog_records[80..88].try_into().unwrap()),
            5
        );
        assert_eq!(
            i64::from_le_bytes(reflog_records[88..96].try_into().unwrap()),
            1_700_000_123
        );

        let reflog_page = FfiReflogPage::from(ReflogPageRaw {
            raw_bytes: raw_reflog.clone(),
            records: reflog_records.clone(),
            has_more: false,
        });
        assert!(!reflog_page.has_more);
        assert_eq!(reflog_page.records.len(), REFLOG_RECORD_STRIDE);
    }

    /// 验证 `FfiCommitGraph` 的增量追加、复制与第一父限制行为。
    #[test]
    fn commit_graph_append_and_duplicate_preserve_lanes() {
        let graph = FfiCommitGraph::new();
        let row1 = graph.append(
            "c3".to_owned(),
            vec!["c2".to_owned(), "b1".to_owned()],
            false,
        );
        assert_eq!(row1.column, 0);
        assert_eq!(row1.segments.len(), 2);

        let snapshot = graph.duplicate();
        let row2_a = graph.append("c2".to_owned(), vec!["c1".to_owned()], false);
        let row2_b = snapshot.append("c2".to_owned(), vec!["c1".to_owned()], false);
        assert_eq!(row2_a, row2_b);

        let fp_graph = FfiCommitGraph::new();
        let fp_row = fp_graph.append(
            "m1".to_owned(),
            vec!["p1".to_owned(), "p2".to_owned()],
            true,
        );
        assert_eq!(fp_row.segments.len(), 1);
    }

    /// 验证 `FfiCommitDiff` 对 `ParsedDiff` 的平面编码与大补丁阈值跳过逻辑。
    #[test]
    fn commit_diff_encodes_parsed_diff_and_respects_threshold() {
        let patch = concat!(
            "diff --git a/file.txt b/file.txt\n",
            "index 1111111..2222222 100644\n",
            "--- a/file.txt\n",
            "+++ b/file.txt\n",
            "@@ -1 +1 @@\n",
            "-old\n",
            "+new\n",
        )
        .as_bytes()
        .to_vec();

        let options = DiffOptions::default();
        let raw =
            build_commit_diff(patch.clone(), &options, 100, false).expect("build commit diff");
        let ffi = FfiCommitDiff::try_from(raw).expect("encode commit diff");

        assert_eq!(ffi.byte_count, patch.len() as u64);
        assert!(!ffi.only_whitespace_changes);
        assert_eq!(ffi.patch, patch);
        assert_eq!(ffi.parsed_diff.as_ref().map(|d| d.files.len()), Some(1));

        let large_raw =
            build_commit_diff(patch.clone(), &options, 0, false).expect("build truncated diff");
        let large_ffi = FfiCommitDiff::try_from(large_raw).expect("encode truncated diff");
        assert_eq!(large_ffi.byte_count, patch.len() as u64);
        assert!(large_ffi.patch.is_empty());
        assert!(large_ffi.parsed_diff.is_none());
    }

    /// 验证历史同步解析与查询往返辅助函数。
    #[test]
    fn history_sync_parsers_and_query_round_trip() {
        assert!(history_validate_posix_regex("^feat".to_owned(), false));
        assert!(!history_validate_posix_regex("(".to_owned(), true));

        let oid = "0123456789abcdef0123456789abcdef01234567";
        let tree = "fedcba9876543210fedcba9876543210fedcba98";

        let changes_raw =
            format!(":100644 100644 {oid} {tree} M\0src/main.rs\03\t1\tsrc/main.rs\0").into_bytes();
        let changes = history_parse_commit_file_changes(changes_raw, false).expect("parse changes");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].additions, Some(3));
        assert_eq!(changes[0].deletions, Some(1));

        let sig_raw = format!("{oid}\0G\0Ada <ada@example.com>\0KEY1\0FP1\0FP2\0").into_bytes();
        let sigs = history_parse_commit_signatures(sig_raw).expect("parse signatures");
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].signature.status, FfiSignatureStatus::Good);

        let obj_body =
            b"tree 1111111111111111111111111111111111111111\ngpgsig -----BEGIN PGP-----\n\nmsg\n";
        let mut cat_raw = format!("{oid} commit {}\n", obj_body.len()).into_bytes();
        cat_raw.extend_from_slice(obj_body);
        cat_raw.push(b'\n');

        let objs = history_parse_commit_objects(cat_raw).expect("parse commit objects");
        assert_eq!(objs.len(), 1);
        assert!(history_commit_object_has_signature(objs[0].content.clone()));

        let tag_sig = history_parse_tag_verification(FfiGitCommandResult {
            arguments: vec!["verify-tag".to_owned()],
            stdout: Vec::new(),
            stderr: b"[GNUPG:] GOODSIG KEYID Ada <ada@example.com>\n[GNUPG:] TRUST_FULLY\n"
                .to_vec(),
            termination: Some(crate::process::FfiTerminationStatus::Exited(0)),
            is_cancelled: false,
        });
        assert_eq!(tag_sig.status, FfiSignatureStatus::Good);

        let rev_list = format!("{tree}\n{oid}\n").into_bytes();
        let pos = history_parse_rev_list_position(oid.to_owned(), rev_list)
            .expect("parse rev-list position");
        assert_eq!(pos, Some(1));

        let ffi_query = FfiHistoryQuery {
            order: FfiHistoryOrder::Date,
            first_parent_only: true,
            messages: vec!["fix".to_owned()],
            authors: vec!["Ada".to_owned()],
            committers: Vec::new(),
            since: Some(100),
            until: Some(200),
            paths: vec!["src".to_owned()],
            hash_prefixes: vec!["0123".to_owned()],
            pattern_type: FfiHistoryPatternType::Extended,
        };
        let core_query = HistoryQuerySpec::from(ffi_query.clone());
        assert_eq!(FfiHistoryQuery::from(core_query), ffi_query);
    }
}
