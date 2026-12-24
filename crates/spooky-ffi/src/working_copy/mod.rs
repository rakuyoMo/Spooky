//! 工作区状态解析、Diff 扫描、行内比较、快照校验、文件操作与工作流控制的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;

use spooky_core::git::GitRunner;
use spooky_core::working_copy::{
    self, BranchStatus, CombinedDiffLine, CombinedDiffRange, ConflictStages, DiffFileMetadata,
    DiffFileMode, DiffFileModeKind, DiffFileRename, FileChange, InlineDiffHunkLine,
    InlineDiffToken, MatchHunkInput, MatchLineInput, MatchedChanges, ParsedDiff,
    ParsedStatusRecord, ParsedStatusRecords, PatchHunkInput, PatchPreimage, StatusEntry,
    StatusEntryKind, StatusParseError, Utf16Range, WorkingCopyError, WorkingCopyServiceError,
    WorkingCopyStatus,
};

mod error;
mod file_ops;
mod operations;
mod values;
mod workflow;

pub use error::*;
pub use file_ops::*;
pub use operations::*;
pub use values::*;
pub use workflow::*;

/// `git status` 输出不符合 porcelain v2 格式时抛出的 FFI 错误。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiStatusParseError {
    /// 无法解析的那条状态记录原文。
    InvalidRecord {
        /// 解析失败的记录文本。
        record: String,
    },
}

impl fmt::Display for FfiStatusParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRecord { record } => {
                write!(formatter, "无法解析 git status 记录：{record}")
            }
        }
    }
}

impl std::error::Error for FfiStatusParseError {}

impl From<StatusParseError> for FfiStatusParseError {
    fn from(error: StatusParseError) -> Self {
        Self::InvalidRecord {
            record: error.record,
        }
    }
}

/// 工作区 Diff 解析与补丁重组校验失败的 FFI 错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Error)]
pub enum FfiWorkingCopyError {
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

impl fmt::Display for FfiWorkingCopyError {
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

impl std::error::Error for FfiWorkingCopyError {}

impl From<WorkingCopyError> for FfiWorkingCopyError {
    fn from(error: WorkingCopyError) -> Self {
        match error {
            WorkingCopyError::StaleSnapshot => Self::StaleSnapshot,
            WorkingCopyError::MalformedDiff => Self::MalformedDiff,
            WorkingCopyError::InvalidSelection => Self::InvalidSelection,
            WorkingCopyError::UnsupportedFile => Self::UnsupportedFile,
            WorkingCopyError::WhitespaceMismatch => Self::WhitespaceMismatch,
        }
    }
}

/// 分支头与上游同步状态的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBranchStatus {
    /// 当前分支名；分离 HEAD 时为空。
    pub head: Option<String>,

    /// HEAD 指向的提交；空仓库无提交时为空。
    pub oid: Option<String>,

    /// 上游分支名；未配置上游时为空。
    pub upstream: Option<String>,

    /// 领先上游的提交数。
    pub ahead: u64,

    /// 落后上游的提交数。
    pub behind: u64,
}

impl From<BranchStatus> for FfiBranchStatus {
    fn from(branch: BranchStatus) -> Self {
        Self {
            head: branch.head,
            oid: branch.oid,
            upstream: branch.upstream,
            ahead: branch.ahead,
            behind: branch.behind,
        }
    }
}

impl From<FfiBranchStatus> for BranchStatus {
    fn from(branch: FfiBranchStatus) -> Self {
        Self {
            head: branch.head,
            oid: branch.oid,
            upstream: branch.upstream,
            ahead: branch.ahead,
            behind: branch.behind,
        }
    }
}

/// 文件变化类型的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiFileChange {
    /// 内容修改（`M`）。
    Modified,

    /// 文件类型变化（`T`）。
    TypeChanged,

    /// 新增（`A`）。
    Added,

    /// 删除（`D`）。
    Deleted,

    /// 重命名（`R`）。
    Renamed,

    /// 复制（`C`）。
    Copied,

    /// 未合并（`U`）。
    Unmerged,
}

impl From<FileChange> for FfiFileChange {
    fn from(change: FileChange) -> Self {
        match change {
            FileChange::Modified => Self::Modified,
            FileChange::TypeChanged => Self::TypeChanged,
            FileChange::Added => Self::Added,
            FileChange::Deleted => Self::Deleted,
            FileChange::Renamed => Self::Renamed,
            FileChange::Copied => Self::Copied,
            FileChange::Unmerged => Self::Unmerged,
        }
    }
}

impl From<FfiFileChange> for FileChange {
    fn from(change: FfiFileChange) -> Self {
        match change {
            FfiFileChange::Modified => Self::Modified,
            FfiFileChange::TypeChanged => Self::TypeChanged,
            FfiFileChange::Added => Self::Added,
            FfiFileChange::Deleted => Self::Deleted,
            FfiFileChange::Renamed => Self::Renamed,
            FfiFileChange::Copied => Self::Copied,
            FfiFileChange::Unmerged => Self::Unmerged,
        }
    }
}

/// 状态条目类别的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiStatusEntryKind {
    /// 已跟踪文件，包括重命名与复制。
    Tracked,

    /// 处于合并冲突中的文件。
    Conflicted,

    /// 未跟踪文件。
    Untracked,

    /// 被忽略文件。
    Ignored,

    /// 无变化的已跟踪文件。
    Unchanged,
}

impl From<StatusEntryKind> for FfiStatusEntryKind {
    fn from(kind: StatusEntryKind) -> Self {
        match kind {
            StatusEntryKind::Tracked => Self::Tracked,
            StatusEntryKind::Conflicted => Self::Conflicted,
            StatusEntryKind::Untracked => Self::Untracked,
            StatusEntryKind::Ignored => Self::Ignored,
            StatusEntryKind::Unchanged => Self::Unchanged,
        }
    }
}

impl From<FfiStatusEntryKind> for StatusEntryKind {
    fn from(kind: FfiStatusEntryKind) -> Self {
        match kind {
            FfiStatusEntryKind::Tracked => Self::Tracked,
            FfiStatusEntryKind::Conflicted => Self::Conflicted,
            FfiStatusEntryKind::Untracked => Self::Untracked,
            FfiStatusEntryKind::Ignored => Self::Ignored,
            FfiStatusEntryKind::Unchanged => Self::Unchanged,
        }
    }
}

/// 冲突文件在索引中三方版本的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiConflictStages {
    /// 共同祖先版本的对象哈希。
    pub base: Option<String>,

    /// 我方版本的对象哈希。
    pub ours: Option<String>,

    /// 对方版本的对象哈希。
    pub theirs: Option<String>,

    /// 工作区里是否仍存在该文件。
    pub exists_in_worktree: bool,

    /// 共同祖先版本的文件模式。
    pub base_mode: Option<String>,

    /// 我方版本的文件模式。
    pub ours_mode: Option<String>,

    /// 对方版本的文件模式。
    pub theirs_mode: Option<String>,
}

impl From<ConflictStages> for FfiConflictStages {
    fn from(stages: ConflictStages) -> Self {
        Self {
            base: stages.base,
            ours: stages.ours,
            theirs: stages.theirs,
            exists_in_worktree: stages.exists_in_worktree,
            base_mode: stages.base_mode,
            ours_mode: stages.ours_mode,
            theirs_mode: stages.theirs_mode,
        }
    }
}

impl From<FfiConflictStages> for ConflictStages {
    fn from(stages: FfiConflictStages) -> Self {
        Self {
            base: stages.base,
            ours: stages.ours,
            theirs: stages.theirs,
            exists_in_worktree: stages.exists_in_worktree,
            base_mode: stages.base_mode,
            ours_mode: stages.ours_mode,
            theirs_mode: stages.theirs_mode,
        }
    }
}

/// 单个文件状态条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStatusEntry {
    /// 条目类别。
    pub kind: FfiStatusEntryKind,

    /// 相对仓库根目录的路径。
    pub path: String,

    /// 重命名或复制前的原始路径。
    pub original_path: Option<String>,

    /// 暂存区变化。
    pub staged: Option<FfiFileChange>,

    /// 工作区未暂存变化。
    pub unstaged: Option<FfiFileChange>,

    /// 冲突三方版本信息。
    pub conflict: Option<FfiConflictStages>,
}

impl From<StatusEntry> for FfiStatusEntry {
    fn from(entry: StatusEntry) -> Self {
        Self {
            kind: entry.kind.into(),
            path: entry.path,
            original_path: entry.original_path,
            staged: entry.staged.map(Into::into),
            unstaged: entry.unstaged.map(Into::into),
            conflict: entry.conflict.map(Into::into),
        }
    }
}

impl From<FfiStatusEntry> for StatusEntry {
    fn from(entry: FfiStatusEntry) -> Self {
        Self {
            kind: entry.kind.into(),
            path: entry.path,
            original_path: entry.original_path,
            staged: entry.staged.map(Into::into),
            unstaged: entry.unstaged.map(Into::into),
            conflict: entry.conflict.map(Into::into),
        }
    }
}

/// 完整工作区状态的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorkingCopyStatus {
    /// 当前分支信息。
    pub branch: FfiBranchStatus,

    /// 有变化的文件条目列表。
    pub entries: Vec<FfiStatusEntry>,
}

impl From<WorkingCopyStatus> for FfiWorkingCopyStatus {
    fn from(status: WorkingCopyStatus) -> Self {
        Self {
            branch: status.branch.into(),
            entries: status.entries.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<FfiWorkingCopyStatus> for WorkingCopyStatus {
    fn from(status: FfiWorkingCopyStatus) -> Self {
        Self {
            branch: status.branch.into(),
            entries: status.entries.into_iter().map(Into::into).collect(),
        }
    }
}

/// 保留原始输入字节偏移的单条状态记录切片。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStatusRecordSlice {
    /// 原始记录在输入字节中的起始偏移。
    pub raw_start: u32,

    /// 原始记录字节长度（含终止 NUL；重命名 / 复制包含两段 NUL）。
    pub raw_len: u32,

    /// 分支头记录为空，其余为严格解析后的状态条目。
    pub entry: Option<FfiStatusEntry>,
}

impl From<ParsedStatusRecord> for FfiStatusRecordSlice {
    fn from(record: ParsedStatusRecord) -> Self {
        Self {
            raw_start: record.raw_start,
            raw_len: record.raw_len,
            entry: record.entry.map(Into::into),
        }
    }
}

/// 带原始字节偏移的状态记录解析结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorkingCopyStatusRecords {
    /// 当前分支信息。
    pub branch: FfiBranchStatus,

    /// 原始记录偏移切片列表。
    pub records: Vec<FfiStatusRecordSlice>,
}

impl From<ParsedStatusRecords> for FfiWorkingCopyStatusRecords {
    fn from(parsed: ParsedStatusRecords) -> Self {
        Self {
            branch: parsed.branch.into(),
            records: parsed.records.into_iter().map(Into::into).collect(),
        }
    }
}

/// Diff 文件模式类别的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiDiffFileModeKind {
    /// 普通文件（`100644`）。
    Regular,

    /// 可执行文件（`100755`）。
    Executable,

    /// 符号链接（`120000`）。
    SymbolicLink,

    /// 目录树（`040000`）。
    Directory,

    /// 子模块（`160000`）。
    Submodule,

    /// 不存在或其它合法八进制模式。
    Unspecified,
}

impl From<DiffFileModeKind> for FfiDiffFileModeKind {
    fn from(kind: DiffFileModeKind) -> Self {
        match kind {
            DiffFileModeKind::Regular => Self::Regular,
            DiffFileModeKind::Executable => Self::Executable,
            DiffFileModeKind::SymbolicLink => Self::SymbolicLink,
            DiffFileModeKind::Directory => Self::Directory,
            DiffFileModeKind::Submodule => Self::Submodule,
            DiffFileModeKind::Unspecified => Self::Unspecified,
        }
    }
}

/// Diff 文件六位八进制模式的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffFileMode {
    /// Git 输出的原始六位八进制字符串。
    pub value: String,

    /// 模式对应的摘要文件类别。
    pub kind: FfiDiffFileModeKind,
}

impl From<DiffFileMode> for FfiDiffFileMode {
    fn from(mode: DiffFileMode) -> Self {
        let kind = mode.kind().into();

        Self {
            value: mode.value,
            kind,
        }
    }
}

/// 文件重命名元数据的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffFileRename {
    /// 重命名原路径。
    pub old_path: String,

    /// 重命名新路径。
    pub new_path: String,

    /// 相似度百分比（`0`–`100`）。
    pub similarity: u8,
}

impl From<DiffFileRename> for FfiDiffFileRename {
    fn from(rename: DiffFileRename) -> Self {
        Self {
            old_path: rename.old_path,
            new_path: rename.new_path,
            similarity: rename.similarity,
        }
    }
}

/// 从 Git diff 扩展头提取的文件元数据 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffFileMetadata {
    /// 各父侧的文件模式列表。
    pub old_modes: Vec<FfiDiffFileMode>,

    /// 结果侧的文件模式。
    pub new_mode: Option<FfiDiffFileMode>,

    /// 明确的新建文件标记。
    pub is_added: bool,

    /// 明确的删除文件标记。
    pub is_deleted: bool,

    /// 合法的重命名摘要信息。
    pub rename: Option<FfiDiffFileRename>,
}

impl From<DiffFileMetadata> for FfiDiffFileMetadata {
    fn from(metadata: DiffFileMetadata) -> Self {
        Self {
            old_modes: metadata.old_modes.into_iter().map(Into::into).collect(),
            new_mode: metadata.new_mode.map(Into::into),
            is_added: metadata.is_added,
            is_deleted: metadata.is_deleted,
            rename: metadata.rename.map(Into::into),
        }
    }
}

/// 组合 Diff 单侧行号范围的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCombinedDiffRange {
    /// 起始行号。
    pub start: i64,

    /// 消耗行数。
    pub count: i64,
}

impl From<CombinedDiffRange> for FfiCombinedDiffRange {
    fn from(range: CombinedDiffRange) -> Self {
        Self {
            start: range.start,
            count: range.count,
        }
    }
}

/// 组合 Diff 单行逐父前缀与列号的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCombinedDiffLine {
    /// 逐父前缀字节列表。
    pub prefixes: Vec<u8>,

    /// 各父侧及末尾结果侧的行号。
    pub numbers: Vec<i64>,
}

impl From<CombinedDiffLine> for FfiCombinedDiffLine {
    fn from(combined: CombinedDiffLine) -> Self {
        Self {
            prefixes: combined.prefixes,
            numbers: combined.numbers,
        }
    }
}

/// 单条差异行在平面缓冲区中的固定字节步长。
const DIFF_LINE_RECORD_STRIDE: usize = 36;

/// 平面缓冲区行标记位：末尾缺少换行符。
const DIFF_LINE_FLAG_NO_NEWLINE: u8 = 1 << 0;

/// 平面缓冲区行标记位：存在组合 Diff 逐父元数据。
const DIFF_LINE_FLAG_HAS_COMBINED: u8 = 1 << 1;

/// 保留原始块字节切片偏移的 Diff 块 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiParsedDiffHunk {
    /// 文件内块序号。
    pub id: i64,

    /// 原始块头文本。
    pub header: String,

    /// 旧版范围起点。
    pub old_start: i64,

    /// 新版范围起点。
    pub new_start: i64,

    /// 块内首行在 `FfiParsedDiff.lines_blob` 中的行索引。
    pub line_start: u32,

    /// 块内行数。
    pub line_count: u32,

    /// 整块在原补丁中的起始字节偏移。
    pub raw_start: u32,

    /// 整块原始切片字节长度。
    pub raw_len: u32,

    /// 组合块按父顺序排列的范围列表。
    pub combined_ranges: Option<Vec<FfiCombinedDiffRange>>,
}

/// 单个文件 Diff 段的 FFI 表示，附带解析好的文件摘要元数据。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiParsedDiffFile {
    /// 补丁内文件段序号。
    pub id: i64,

    /// Git 原始扩展头列表。
    pub headers: Vec<String>,

    /// 从扩展头一次解析出的结构化文件元数据。
    pub metadata: FfiDiffFileMetadata,

    /// 是否为二进制文件差异。
    pub is_binary: bool,

    /// 新增文件模式。
    pub added_mode: Option<String>,

    /// 删除文件模式。
    pub deleted_mode: Option<String>,

    /// 文本改动块列表。
    pub hunks: Vec<FfiParsedDiffHunk>,
}

/// 完整解析结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiParsedDiff {
    /// 文件段列表。
    pub files: Vec<FfiParsedDiffFile>,

    /// 全部差异行的紧凑定长 Little-Endian 平面缓冲区，每条记录固定 36 字节。
    ///
    /// 单条记录字段偏移布局：
    /// - `[0..4]`：`id: u32`
    /// - `[4..8]`：`content_start: u32`
    /// - `[8..12]`：`content_len: u32`
    /// - `[12..20]`：`old_number: i64`（`-1` 表示 `None`）
    /// - `[20..28]`：`new_number: i64`（`-1` 表示 `None`）
    /// - `[28]`：`prefix: u8`
    /// - `[29]`：`flags: u8`（`bit 0 = no_newline`，`bit 1 = has_combined`）
    /// - `[30..32]`：`pad: u16`（固定填 `0`）
    /// - `[32..36]`：`combined_index: u32`（仅 `has_combined` 置位时有效，否则填 `0`）
    pub lines_blob: Vec<u8>,

    /// 组合 Diff 行的稀疏补充列表；普通 Diff 为空。
    pub combined_lines: Vec<FfiCombinedDiffLine>,
}

/// 将核心解析结果 `ParsedDiff` 编码为包含 36 字节定长平面行缓冲区的 `FfiParsedDiff`。
pub(crate) fn encode_parsed_diff(diff: ParsedDiff) -> Result<FfiParsedDiff, FfiWorkingCopyError> {
    // 提前汇总总行数以一次性预分配紧凑平面缓冲区，避免中途多次扩容。
    let total_lines: usize = diff
        .files
        .iter()
        .flat_map(|file| file.hunks.iter())
        .map(|hunk| hunk.lines.len())
        .sum();

    let blob_capacity = total_lines
        .checked_mul(DIFF_LINE_RECORD_STRIDE)
        .ok_or(FfiWorkingCopyError::MalformedDiff)?;

    let mut lines_blob = Vec::with_capacity(blob_capacity);
    let mut combined_lines = Vec::new();
    let mut files = Vec::with_capacity(diff.files.len());

    for file in diff.files {
        let mut hunks = Vec::with_capacity(file.hunks.len());

        for hunk in file.hunks {
            let line_start = u32::try_from(lines_blob.len() / DIFF_LINE_RECORD_STRIDE)
                .map_err(|_| FfiWorkingCopyError::MalformedDiff)?;
            let line_count =
                u32::try_from(hunk.lines.len()).map_err(|_| FfiWorkingCopyError::MalformedDiff)?;

            // 将块内每行按 36 字节 Little-Endian 定长结构连续写入平面缓冲区。
            for line in hunk.lines {
                let line_id =
                    u32::try_from(line.id).map_err(|_| FfiWorkingCopyError::MalformedDiff)?;
                let old_number = line.old_number.unwrap_or(-1);
                let new_number = line.new_number.unwrap_or(-1);

                let mut flags = 0u8;

                if line.no_newline {
                    flags |= DIFF_LINE_FLAG_NO_NEWLINE;
                }

                let combined_index = if let Some(combined) = line.combined {
                    flags |= DIFF_LINE_FLAG_HAS_COMBINED;

                    let index = u32::try_from(combined_lines.len())
                        .map_err(|_| FfiWorkingCopyError::MalformedDiff)?;
                    combined_lines.push((*combined).into());
                    index
                } else {
                    0
                };

                lines_blob.extend_from_slice(&line_id.to_le_bytes());
                lines_blob.extend_from_slice(&line.content_start.to_le_bytes());
                lines_blob.extend_from_slice(&line.content_len.to_le_bytes());
                lines_blob.extend_from_slice(&old_number.to_le_bytes());
                lines_blob.extend_from_slice(&new_number.to_le_bytes());
                lines_blob.push(line.prefix);
                lines_blob.push(flags);
                lines_blob.extend_from_slice(&0u16.to_le_bytes());
                lines_blob.extend_from_slice(&combined_index.to_le_bytes());
            }

            hunks.push(FfiParsedDiffHunk {
                id: hunk.id,
                header: hunk.header,
                old_start: hunk.old_start,
                new_start: hunk.new_start,
                line_start,
                line_count,
                raw_start: hunk.raw_start,
                raw_len: hunk.raw_len,
                combined_ranges: hunk
                    .combined_ranges
                    .map(|ranges| ranges.into_iter().map(Into::into).collect()),
            });
        }

        files.push(FfiParsedDiffFile {
            id: file.id,
            headers: file.headers,
            metadata: file.metadata.into(),
            is_binary: file.is_binary,
            added_mode: file.added_mode,
            deleted_mode: file.deleted_mode,
            hunks,
        });
    }

    Ok(FfiParsedDiff {
        files,
        lines_blob,
        combined_lines,
    })
}

impl TryFrom<ParsedDiff> for FfiParsedDiff {
    type Error = FfiWorkingCopyError;

    fn try_from(diff: ParsedDiff) -> Result<Self, Self::Error> {
        encode_parsed_diff(diff)
    }
}

/// 重组单块补丁所需的 FFI 输入。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPatchHunkInput {
    /// 旧版范围起点。
    pub old_start: i64,

    /// 新版范围起点。
    pub new_start: i64,

    /// 是否为组合块。
    pub is_combined: bool,

    /// 所在文件段是否仅包含这一个块。
    pub is_single_hunk: bool,

    /// 文件的 `new file mode `。
    pub added_mode: Option<String>,

    /// 文件的 `deleted file mode `。
    pub deleted_mode: Option<String>,

    /// 包含块头与无换行标记的原始块字节。
    pub raw_content: Vec<u8>,
}

impl From<FfiPatchHunkInput> for PatchHunkInput {
    fn from(hunk: FfiPatchHunkInput) -> Self {
        Self {
            old_start: hunk.old_start,
            new_start: hunk.new_start,
            raw_content: hunk.raw_content,
            is_combined: hunk.is_combined,
            is_single_hunk: hunk.is_single_hunk,
            added_mode: hunk.added_mode,
            deleted_mode: hunk.deleted_mode,
        }
    }
}

/// 忽略空白匹配时的单行 FFI 输入。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMatchLineInput {
    /// 块内行序号。
    pub id: i64,

    /// 行前缀字节。
    pub prefix: u8,

    /// 不含前缀与换行符的行原始字节。
    pub content: Vec<u8>,

    /// 旧版行号。
    pub old_number: Option<i64>,

    /// 新版行号。
    pub new_number: Option<i64>,

    /// 是否来自组合 Diff 行。
    pub is_combined: bool,
}

impl From<FfiMatchLineInput> for MatchLineInput {
    fn from(line: FfiMatchLineInput) -> Self {
        Self {
            id: line.id,
            prefix: line.prefix,
            content: line.content,
            old_number: line.old_number,
            new_number: line.new_number,
            is_combined: line.is_combined,
        }
    }
}

/// 忽略空白匹配时的块 FFI 输入。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMatchHunkInput {
    /// 文件内块序号。
    pub id: i64,

    /// 块内全部行。
    pub lines: Vec<FfiMatchLineInput>,

    /// 是否为组合块。
    pub is_combined: bool,
}

impl From<FfiMatchHunkInput> for MatchHunkInput {
    fn from(hunk: FfiMatchHunkInput) -> Self {
        Self {
            id: hunk.id,
            lines: hunk.lines.into_iter().map(Into::into).collect(),
            is_combined: hunk.is_combined,
        }
    }
}

/// 忽略空白匹配命中的块与行序号集合。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMatchedChanges {
    /// 命中的逐字节块序号。
    pub hunk_id: i64,

    /// 块内对应行的序号列表。
    pub line_ids: Vec<i64>,
}

impl From<MatchedChanges> for FfiMatchedChanges {
    fn from(matched: MatchedChanges) -> Self {
        Self {
            hunk_id: matched.hunk_id,
            line_ids: matched.line_ids,
        }
    }
}

/// 按 UTF-16 code unit 计数的半开高亮区间 `[start, end)`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiUtf16Range {
    /// 起始 UTF-16 偏移（含）。
    pub start: u32,

    /// 结束 UTF-16 偏移（不含）。
    pub end: u32,
}

impl From<Utf16Range> for FfiUtf16Range {
    fn from(range: Utf16Range) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}

/// 行内分词结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiInlineDiffToken {
    /// 片段 UTF-8 起始字节偏移。
    pub byte_start: u32,

    /// 片段 UTF-8 字节长度。
    pub byte_len: u32,

    /// 片段 UTF-16 起始偏移。
    pub utf16_start: u32,

    /// 片段 UTF-16 结束偏移。
    pub utf16_end: u32,

    /// 扩展字素簇数量。
    pub grapheme_len: u32,
}

impl From<InlineDiffToken> for FfiInlineDiffToken {
    fn from(token: InlineDiffToken) -> Self {
        Self {
            byte_start: token.byte_start,
            byte_len: token.byte_len,
            utf16_start: token.utf16_start,
            utf16_end: token.utf16_end,
            grapheme_len: token.grapheme_len,
        }
    }
}

/// 块内行内 Diff 计算的输入行结构。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiInlineDiffHunkLine {
    /// 块内行序号。
    pub id: i64,

    /// 行前缀字节（空格、`+` 或 `-`）。
    pub prefix: u8,

    /// 不含前缀与换行符的行原始字节。
    pub content: Vec<u8>,
}

impl From<FfiInlineDiffHunkLine> for InlineDiffHunkLine {
    fn from(line: FfiInlineDiffHunkLine) -> Self {
        Self {
            id: line.id,
            prefix: line.prefix,
            content: line.content,
        }
    }
}

/// 块内单行需要高亮的 UTF-16 区间集合。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiInlineDiffLineRanges {
    /// 块内行序号。
    pub line_id: i64,

    /// 升序合并后的高亮范围列表。
    pub ranges: Vec<FfiUtf16Range>,
}

/// 一对删除行与新增行各自的高亮范围结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiInlineDiffPair {
    /// 删除行需要高亮的 UTF-16 区间。
    pub deleted: Vec<FfiUtf16Range>,

    /// 新增行需要高亮的 UTF-16 区间。
    pub added: Vec<FfiUtf16Range>,
}

/// 补丁文件前像的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPatchPreimage {
    /// 应用前的文件路径，相对仓库根目录。
    pub path: String,

    /// `index` 行记录的前像对象哈希。
    pub hash: String,
}

impl From<PatchPreimage> for FfiPatchPreimage {
    fn from(preimage: PatchPreimage) -> Self {
        Self {
            path: preimage.path,
            hash: preimage.hash,
        }
    }
}

/// 1. 解析 `git status --porcelain=v2 -z --branch` 输出，返回分支信息与文件条目。
#[uniffi::export]
pub fn parse_working_copy_status(
    output: Vec<u8>,
) -> Result<FfiWorkingCopyStatus, FfiStatusParseError> {
    let status = working_copy::parse_status(&output)?;
    Ok(status.into())
}

/// 2. 解析状态输出并保留每条原始记录的字节偏移切片与条目。
#[uniffi::export]
pub fn parse_working_copy_status_records(
    output: Vec<u8>,
) -> Result<FfiWorkingCopyStatusRecords, FfiStatusParseError> {
    let records = working_copy::parse_status_records(&output)?;
    Ok(records.into())
}

/// 3. 解析统一 diff 与多父组合 diff，返回紧凑平面缓冲区偏移切片及结构化文件元数据。
#[uniffi::export]
pub fn parse_repository_diff(patch: Vec<u8>) -> Result<FfiParsedDiff, FfiWorkingCopyError> {
    let diff = working_copy::parse_repository_diff(&patch)?;
    FfiParsedDiff::try_from(diff)
}

/// 4. 按选中行与方向重组可直接交给 `git apply` 的单块补丁字节。
#[uniffi::export]
pub fn build_hunk_patch(
    path: String,
    hunk: FfiPatchHunkInput,
    selected_lines: Vec<i64>,
    reverse: bool,
) -> Result<Vec<u8>, FfiWorkingCopyError> {
    let core_hunk: PatchHunkInput = hunk.into();
    let patch = working_copy::build_hunk_patch(&path, &core_hunk, &selected_lines, reverse)?;
    Ok(patch)
}

/// 5. 在逐字节 Diff 中匹配忽略空白时选中的改动行。
#[uniffi::export]
pub fn match_diff_changes(
    hunks: Vec<FfiMatchHunkInput>,
    lines: Vec<FfiMatchLineInput>,
) -> Option<FfiMatchedChanges> {
    let core_hunks: Vec<MatchHunkInput> = hunks.into_iter().map(Into::into).collect();
    let core_lines: Vec<MatchLineInput> = lines.into_iter().map(Into::into).collect();

    working_copy::match_diff_changes(&core_hunks, &core_lines).map(Into::into)
}

/// 6. 计算块内全部成对修改行需要高亮的 UTF-16 范围。
#[uniffi::export]
pub fn inline_diff_ranges(lines: Vec<FfiInlineDiffHunkLine>) -> Vec<FfiInlineDiffLineRanges> {
    let core_lines: Vec<InlineDiffHunkLine> = lines.into_iter().map(Into::into).collect();

    working_copy::ranges_in_hunk(&core_lines)
        .into_iter()
        .map(|(line_id, ranges)| FfiInlineDiffLineRanges {
            line_id,
            ranges: ranges.into_iter().map(Into::into).collect(),
        })
        .collect()
}

/// 7. 比较一对删除行与新增行，返回各自需要高亮的 UTF-16 范围。
#[uniffi::export]
pub fn inline_diff_compare(deleted: String, added: String) -> Option<FfiInlineDiffPair> {
    let (deleted_ranges, added_ranges) = working_copy::compare(&deleted, &added)?;

    Some(FfiInlineDiffPair {
        deleted: deleted_ranges.into_iter().map(Into::into).collect(),
        added: added_ranges.into_iter().map(Into::into).collect(),
    })
}

/// 8. 将单行文本切分为连续单词、连续空白与其它字素簇 token。
#[uniffi::export]
pub fn inline_diff_tokens(line: String) -> Vec<FfiInlineDiffToken> {
    working_copy::tokens_of(&line)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 9. 提取补丁文件头中的各文件前像路径与对象哈希。
#[uniffi::export]
pub fn patch_preimages(patch: Vec<u8>) -> Vec<FfiPatchPreimage> {
    working_copy::preimages(&patch)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 10. 反转义 Git C 风格引号路径；`requires_end` 为 `true` 时要求闭引号位于末尾。
#[uniffi::export]
pub fn patch_unquoted(value: String, requires_end: bool) -> Option<String> {
    working_copy::unquoted(&value, requires_end)
}

/// 11. 计算工作区 Diff 快照的 SHA-256 指纹。
#[uniffi::export]
pub fn compute_diff_snapshot_fingerprint(
    arguments: Vec<String>,
    payloads: Vec<Vec<u8>>,
) -> Vec<u8> {
    let refs: Vec<&[u8]> = payloads.iter().map(Vec::as_slice).collect();
    working_copy::compute_diff_snapshot_fingerprint(&arguments, &refs).to_vec()
}

/// 在共享 Tokio 运行时调度工作区操作，并统一映射任务调度异常。
pub(crate) async fn run_working_copy_task<T, F, Fut>(
    runner: GitRunner,
    action: F,
) -> Result<T, FfiWorkingCopyServiceError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiWorkingCopyServiceError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(
                WorkingCopyServiceError::Internal(format!("working copy task failed: {error}"))
                    .into(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::FfiRepositoryFileError;
    use crate::git::{FfiGitErrorKind, FfiGitExecutionError};
    use crate::history::FfiDiffOptions;
    use spooky_core::files::RepositoryFileError;
    use spooky_core::git::{GitCommandResult, GitError, GitErrorKind, GitExecutionError};
    use spooky_core::process::ProcessTerminationStatus;
    use spooky_core::ssh::{SshError, SshErrorKind};
    use spooky_core::working_copy::WorkingCopyFileError;

    /// 校验普通 Diff 的 36 字节平面缓冲区编码与空 `combined_lines`。
    #[test]
    fn ordinary_diff_encodes_36_byte_records() {
        let patch = concat!(
            "diff --git a/a.txt b/a.txt\n",
            "index 1111111..2222222 100644\n",
            "--- a/a.txt\n",
            "+++ b/a.txt\n",
            "@@ -1,2 +1,2 @@\n",
            " keep\n",
            "-old\n",
            "\\ No newline at end of file\n",
            "+new\n",
        )
        .as_bytes()
        .to_vec();

        let parsed = parse_repository_diff(patch).expect("ordinary diff should parse");
        assert_eq!(parsed.files.len(), 1);
        assert!(parsed.combined_lines.is_empty());

        let hunk = &parsed.files[0].hunks[0];
        assert_eq!(hunk.line_start, 0);
        assert_eq!(hunk.line_count, 3);
        assert_eq!(parsed.lines_blob.len(), 3 * DIFF_LINE_RECORD_STRIDE);

        // 第 1 条为删除行且带 `no_newline` 标记。
        let second = &parsed.lines_blob[DIFF_LINE_RECORD_STRIDE..2 * DIFF_LINE_RECORD_STRIDE];
        assert_eq!(u32::from_le_bytes(second[0..4].try_into().unwrap()), 1);
        assert_eq!(i64::from_le_bytes(second[12..20].try_into().unwrap()), 2);
        assert_eq!(i64::from_le_bytes(second[20..28].try_into().unwrap()), -1);
        assert_eq!(second[28], b'-');
        assert_eq!(second[29], DIFF_LINE_FLAG_NO_NEWLINE);
        assert_eq!(u16::from_le_bytes(second[30..32].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(second[32..36].try_into().unwrap()), 0);
    }

    /// 校验组合 Diff 的稀疏 `combined_lines` 追加与索引引用。
    #[test]
    fn combined_diff_encodes_sparse_combined_lines() {
        let patch = concat!(
            "diff --cc a.txt\n",
            "index 1111111,2222222..3333333\n",
            "--- a/a.txt\n",
            "+++ b/a.txt\n",
            "@@@ -1,1 -1,2 +1,2 @@@\n",
            " -deleted\n",
            "++added\n",
            "  context\n",
        )
        .as_bytes()
        .to_vec();

        let parsed = parse_repository_diff(patch).expect("combined diff should parse");
        assert_eq!(parsed.combined_lines.len(), 3);

        let hunk = &parsed.files[0].hunks[0];
        assert_eq!(hunk.line_count, 3);

        let second = &parsed.lines_blob[DIFF_LINE_RECORD_STRIDE..2 * DIFF_LINE_RECORD_STRIDE];
        assert_eq!(second[29], DIFF_LINE_FLAG_HAS_COMBINED);
        assert_eq!(u32::from_le_bytes(second[32..36].try_into().unwrap()), 1);
        assert_eq!(parsed.combined_lines[1].prefixes, vec![b'+', b'+']);
    }

    /// 校验 `FfiWorkingCopyServiceError` 无损保留所有变体及非递归 `FileDeletion` 底层错误。
    #[test]
    fn service_error_conversions_preserve_all_variants_and_file_deletion_source() {
        let git_err = GitError {
            result: GitCommandResult::new(
                vec!["update-index".to_owned()],
                Vec::new(),
                b"fatal: locked".to_vec(),
                Some(ProcessTerminationStatus::Exited(128)),
                false,
            ),
            kind: GitErrorKind::IndexLocked,
            diagnostic: None,
        };

        let deletion_exec = WorkingCopyServiceError::FileDeletion {
            removed: vec!["a.txt".to_owned()],
            removed_all: true,
            source: Box::new(WorkingCopyServiceError::Execution(GitExecutionError::Git(
                git_err.clone(),
            ))),
        };

        match FfiWorkingCopyServiceError::from(deletion_exec) {
            FfiWorkingCopyServiceError::FileDeletion {
                removed,
                removed_all,
                execution,
                file,
                diagnostic,
            } => {
                assert_eq!(removed, vec!["a.txt"]);
                assert!(removed_all);
                assert!(matches!(
                    execution,
                    Some(FfiGitExecutionError::Git {
                        kind: FfiGitErrorKind::IndexLocked,
                        ..
                    })
                ));
                assert!(file.is_none());
                assert!(diagnostic.is_none());
            }

            other => panic!("unexpected variant: {other:?}"),
        }

        let deletion_file = WorkingCopyServiceError::FileDeletion {
            removed: vec!["b.txt".to_owned()],
            removed_all: false,
            source: Box::new(WorkingCopyServiceError::File(
                RepositoryFileError::TrashUnavailable,
            )),
        };

        match FfiWorkingCopyServiceError::from(deletion_file) {
            FfiWorkingCopyServiceError::FileDeletion {
                removed,
                removed_all,
                execution,
                file,
                diagnostic,
            } => {
                assert_eq!(removed, vec!["b.txt"]);
                assert!(!removed_all);
                assert!(execution.is_none());
                assert_eq!(file, Some(FfiRepositoryFileError::TrashUnavailable));
                assert!(diagnostic.is_none());
            }

            other => panic!("unexpected variant: {other:?}"),
        }

        let ssh_deletion = WorkingCopyServiceError::FileDeletion {
            removed: vec!["c.txt".to_owned()],
            removed_all: false,
            source: Box::new(WorkingCopyServiceError::Execution(GitExecutionError::Ssh(
                SshError::with_diagnostic(SshErrorKind::Unavailable, "lost"),
            ))),
        };

        assert!(matches!(
            FfiWorkingCopyServiceError::from(ssh_deletion),
            FfiWorkingCopyServiceError::FileDeletion {
                execution: Some(FfiGitExecutionError::Ssh { .. }),
                ..
            }
        ));

        let other_cases = [
            (
                WorkingCopyServiceError::WorkingCopyFile(
                    WorkingCopyFileError::PatchPreimageMismatch(vec!["p.txt".to_owned()]),
                ),
                FfiWorkingCopyServiceError::PatchPreimageMismatch {
                    paths: vec!["p.txt".to_owned()],
                },
            ),
            (
                WorkingCopyServiceError::WorkingCopyFile(WorkingCopyFileError::DestinationExists),
                FfiWorkingCopyServiceError::DestinationExists,
            ),
            (
                WorkingCopyServiceError::ConflictVersionUnavailable,
                FfiWorkingCopyServiceError::ConflictVersionUnavailable,
            ),
            (
                WorkingCopyServiceError::MalformedOutput("ls-files".to_owned()),
                FfiWorkingCopyServiceError::MalformedOutput {
                    context: "ls-files".to_owned(),
                },
            ),
            (
                WorkingCopyServiceError::InvalidQuery,
                FfiWorkingCopyServiceError::InvalidQuery,
            ),
            (
                WorkingCopyServiceError::UndoRepositoryChanged,
                FfiWorkingCopyServiceError::UndoRepositoryChanged,
            ),
            (
                WorkingCopyServiceError::UndoTrashedItemsUnavailable,
                FfiWorkingCopyServiceError::UndoTrashedItemsUnavailable,
            ),
        ];

        for (core_err, expected_ffi) in other_cases {
            assert_eq!(FfiWorkingCopyServiceError::from(core_err), expected_ffi);
        }
    }

    /// 校验双向值转换与纯解析导出函数的往返语义。
    #[test]
    fn value_round_trips_and_pure_parsers_match_core() {
        let ffi_entry = FfiStatusEntry {
            kind: FfiStatusEntryKind::Conflicted,
            path: "conflict.txt".to_owned(),
            original_path: Some("old.txt".to_owned()),
            staged: Some(FfiFileChange::Renamed),
            unstaged: Some(FfiFileChange::Modified),
            conflict: Some(FfiConflictStages {
                base: Some("1111".to_owned()),
                ours: Some("2222".to_owned()),
                theirs: Some("3333".to_owned()),
                exists_in_worktree: true,
                base_mode: Some("100644".to_owned()),
                ours_mode: Some("100644".to_owned()),
                theirs_mode: Some("100755".to_owned()),
            }),
        };

        let core_entry: StatusEntry = ffi_entry.clone().into();
        assert_eq!(FfiStatusEntry::from(core_entry), ffi_entry);

        let ffi_options = FfiDiffOptions {
            context_lines: 3,
            shows_entire_file: true,
            ignores_whitespace: true,
        };
        let core_options: working_copy::DiffOptions = ffi_options.into();
        assert_eq!(core_options.context_lines, 3);
        assert_eq!(FfiDiffOptions::from(core_options), ffi_options);

        assert_eq!(working_copy_path_extension("photo.png".to_owned()), "png");
        assert_eq!(working_copy_path_extension(".gitignore".to_owned()), "");

        let patterns = working_copy_ignore_patterns(
            vec!["#note.txt".to_owned(), "dir/".to_owned()],
            FfiIgnorePatternScope::Name,
        );
        assert_eq!(patterns, vec!["\\#note.txt", "dir/"]);

        let progress = working_copy_operation_progress_from_files(
            vec![FfiStateFileEntry {
                name: "MERGE_HEAD".to_owned(),
                content: Some(b"deadbeef\n".to_vec()),
            }],
            Some("cafebabe".to_owned()),
        )
        .expect("merge progress");
        assert_eq!(progress.state, FfiRepositoryOperationState::Merge);
        assert_eq!(progress.ours.as_deref(), Some("cafebabe"));
        assert_eq!(progress.theirs.as_deref(), Some("deadbeef"));

        assert_eq!(
            working_copy_ssh_literal_fingerprint(
                "key::ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKeyData00000000000000000000000000000000 ada@host"
                    .to_owned()
            ),
            working_copy_ssh_literal_fingerprint(
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKeyData00000000000000000000000000000000"
                    .to_owned()
            )
        );
    }
}
