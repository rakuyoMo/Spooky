//! 工作区读写、文件操作、冲突处理、提交配置与图片 Diff 的 FFI 值类型与双向转换。

use std::collections::HashMap;
use std::fmt;

use spooky_core::working_copy::{
    ApplyPatchRequest, CommitConfiguration, ConflictContents, ConflictVersion, DiffImageContents,
    DiffImageRequest, DiffImageSideContent, DiffOptions, DiffSide, DiffSnapshotResult, FileRemoval,
    GnuPgVersion, GpgInputErrorKind, GpgKeyAlgorithm, GpgKeyError, GpgKeyExpiration, IgnoreFile,
    IgnorePatternScope, IndexFile, LfsPointer, LocalGpgAvailability, OperationProgress,
    OperationStepKind, RepositoryOperationState, SigningKey, TrackedIndexEntries,
    WorkingCopyContext,
};

use crate::configuration::FfiSigningFormat;
use crate::history::FfiDiffOptions;

use super::{
    FfiMatchLineInput, FfiParsedDiff, FfiPatchHunkInput, FfiStatusEntry, FfiWorkingCopyError,
    encode_parsed_diff,
};

/// 工作区详情的两个比较方向 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiDiffSide {
    /// 暂存区相对 HEAD。
    Staged,

    /// 工作区相对暂存区。
    Unstaged,
}

impl From<DiffSide> for FfiDiffSide {
    fn from(side: DiffSide) -> Self {
        match side {
            DiffSide::Staged => Self::Staged,
            DiffSide::Unstaged => Self::Unstaged,
        }
    }
}

impl From<FfiDiffSide> for DiffSide {
    fn from(side: FfiDiffSide) -> Self {
        match side {
            FfiDiffSide::Staged => Self::Staged,
            FfiDiffSide::Unstaged => Self::Unstaged,
        }
    }
}

impl From<FfiDiffOptions> for DiffOptions {
    fn from(options: FfiDiffOptions) -> Self {
        Self {
            context_lines: u32::try_from(options.context_lines).unwrap_or(0),
            shows_entire_file: options.shows_entire_file,
            ignores_whitespace: options.ignores_whitespace,
        }
    }
}

impl From<DiffOptions> for FfiDiffOptions {
    fn from(options: DiffOptions) -> Self {
        Self {
            context_lines: i32::try_from(options.context_lines).unwrap_or(i32::MAX),
            shows_entire_file: options.shows_entire_file,
            ignores_whitespace: options.ignores_whitespace,
        }
    }
}

/// 从工作区删除文件的方式 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiFileRemoval {
    /// 移进工作区所在机器的废纸篓。
    Trash,

    /// 永久删除；远端没有可用的废纸篓、用户确认后才使用。
    Permanent,
}

impl From<FileRemoval> for FfiFileRemoval {
    fn from(removal: FileRemoval) -> Self {
        match removal {
            FileRemoval::Trash => Self::Trash,
            FileRemoval::Permanent => Self::Permanent,
        }
    }
}

impl From<FfiFileRemoval> for FileRemoval {
    fn from(removal: FfiFileRemoval) -> Self {
        match removal {
            FfiFileRemoval::Trash => Self::Trash,
            FfiFileRemoval::Permanent => Self::Permanent,
        }
    }
}

/// 加载单文件工作区 Diff 的结果 FFI 表示；大 Diff 未展开时不解析也不复制整段补丁字节。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffSnapshotResult {
    /// 快照的 SHA-256 联合摘要。
    pub fingerprint: Vec<u8>,

    /// 所选一侧补丁的字节长度。
    pub byte_count: u64,

    /// 忽略空白后该侧没有剩下任何改动，但逐字节比较仍有差异。
    pub only_whitespace_changes: bool,

    /// 是否包含 `\nBinary files ` 二进制差异标记。
    pub is_binary: bool,

    /// 阈值内、显式展开或二进制 Diff 的解析结果；大 Diff 未展开时为 `None`。
    pub parsed_diff: Option<FfiParsedDiff>,

    /// 解析时保留的补丁原始字节；大 Diff 未展开时为 `None`。
    pub patch_bytes: Option<Vec<u8>>,
}

impl TryFrom<DiffSnapshotResult> for FfiDiffSnapshotResult {
    type Error = FfiWorkingCopyError;

    fn try_from(result: DiffSnapshotResult) -> Result<Self, Self::Error> {
        let parsed_diff = result.parsed_diff.map(encode_parsed_diff).transpose()?;

        Ok(Self {
            fingerprint: result.fingerprint.to_vec(),
            byte_count: result.byte_count as u64,
            only_whitespace_changes: result.only_whitespace_changes,
            is_binary: result.is_binary,
            parsed_diff,
            patch_bytes: result.patch_bytes,
        })
    }
}

/// 按块或按行应用工作区补丁请求的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiApplyPatchRequest {
    /// 用户选择的原始状态条目。
    pub entry: FfiStatusEntry,

    /// 当前显示的暂存侧。
    pub side: FfiDiffSide,

    /// 生成快照时使用的显示选项，写入前按同一选项重新核对。
    pub options: FfiDiffOptions,

    /// 快照的 SHA-256 指纹。
    pub fingerprint: Vec<u8>,

    /// 已解析 Diff 中的文件段数量（必须为 1 才允许写回）。
    pub file_count: u64,

    /// 所选文件索引与块索引在原 Diff 中是否均有效。
    pub has_valid_target: bool,

    /// 目标块重组补丁所需的原始块内容与文件模式上下文。
    pub hunk_input: Option<FfiPatchHunkInput>,

    /// 忽略空白时界面显示出的改动行或块内全量行。
    pub shown_lines: Vec<FfiMatchLineInput>,

    /// 选中的块内行序号；为空时表示整块应用。
    pub selected_lines: Vec<i64>,

    /// 为 `true` 时丢弃未暂存的工作区改动，否则在暂存区与工作区之间移动改动。
    pub discard: bool,
}

impl From<FfiApplyPatchRequest> for ApplyPatchRequest {
    fn from(request: FfiApplyPatchRequest) -> Self {
        Self {
            entry: request.entry.into(),
            side: request.side.into(),
            options: request.options.into(),
            fingerprint: request.fingerprint,
            file_count: usize::try_from(request.file_count).unwrap_or(usize::MAX),
            has_valid_target: request.has_valid_target,
            hunk_input: request.hunk_input.map(Into::into),
            shown_lines: request.shown_lines.into_iter().map(Into::into).collect(),
            selected_lines: request.selected_lines,
            discard: request.discard,
        }
    }
}

/// 暂存区里的单个索引文件 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiIndexFile {
    /// 文件路径，相对仓库根目录。
    pub path: String,

    /// 是否标记了 assume-unchanged。
    pub assume_unchanged: bool,
}

impl From<IndexFile> for FfiIndexFile {
    fn from(file: IndexFile) -> Self {
        Self {
            path: file.path,
            assume_unchanged: file.assume_unchanged,
        }
    }
}

/// 一组路径下已跟踪文件的索引项与 assume-unchanged 标记 FFI 表示。
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct FfiTrackedIndexEntries {
    /// `ls-files -s` 的记录（模式、对象、阶段与路径）。
    pub records: Vec<String>,

    /// 各记录对应的路径，与 `records` 一一对应。
    pub paths: Vec<String>,

    /// 其中标为 assume-unchanged 的路径。
    pub assumed_unchanged: Vec<String>,
}

impl From<TrackedIndexEntries> for FfiTrackedIndexEntries {
    fn from(entries: TrackedIndexEntries) -> Self {
        Self {
            records: entries.records,
            paths: entries.paths,
            assumed_unchanged: entries.assumed_unchanged,
        }
    }
}

impl From<FfiTrackedIndexEntries> for TrackedIndexEntries {
    fn from(entries: FfiTrackedIndexEntries) -> Self {
        Self {
            records: entries.records,
            paths: entries.paths,
            assumed_unchanged: entries.assumed_unchanged,
        }
    }
}

/// 忽略规则写入位置的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiIgnoreFile {
    /// 仓库根目录的 `.gitignore`。
    Gitignore,

    /// Git 目录下的 `info/exclude`。
    Exclude,
}

impl From<IgnoreFile> for FfiIgnoreFile {
    fn from(file: IgnoreFile) -> Self {
        match file {
            IgnoreFile::Gitignore => Self::Gitignore,
            IgnoreFile::Exclude => Self::Exclude,
        }
    }
}

impl From<FfiIgnoreFile> for IgnoreFile {
    fn from(file: FfiIgnoreFile) -> Self {
        match file {
            FfiIgnoreFile::Gitignore => Self::Gitignore,
            FfiIgnoreFile::Exclude => Self::Exclude,
        }
    }
}

/// 由所选文件生成忽略规则的方式 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiIgnorePatternScope {
    /// 只匹配所选的这几项。
    Items,

    /// 匹配所有同名的文件或目录。
    Name,

    /// 匹配所有扩展名相同的文件。
    Type,
}

impl From<IgnorePatternScope> for FfiIgnorePatternScope {
    fn from(scope: IgnorePatternScope) -> Self {
        match scope {
            IgnorePatternScope::Items => Self::Items,
            IgnorePatternScope::Name => Self::Name,
            IgnorePatternScope::Type => Self::Type,
        }
    }
}

impl From<FfiIgnorePatternScope> for IgnorePatternScope {
    fn from(scope: FfiIgnorePatternScope) -> Self {
        match scope {
            FfiIgnorePatternScope::Items => Self::Items,
            FfiIgnorePatternScope::Name => Self::Name,
            FfiIgnorePatternScope::Type => Self::Type,
        }
    }
}

/// 仓库里进行到一半、等待提交或继续的 Git 操作 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiRepositoryOperationState {
    /// 普通合并等待提交。
    Merge,

    /// 压缩合并等待提交。
    Squash,

    /// 变基等待处理。
    Rebase,

    /// 摘取等待处理。
    CherryPick,

    /// 反转等待处理。
    Revert,
}

impl From<RepositoryOperationState> for FfiRepositoryOperationState {
    fn from(state: RepositoryOperationState) -> Self {
        match state {
            RepositoryOperationState::Merge => Self::Merge,
            RepositoryOperationState::Squash => Self::Squash,
            RepositoryOperationState::Rebase => Self::Rebase,
            RepositoryOperationState::CherryPick => Self::CherryPick,
            RepositoryOperationState::Revert => Self::Revert,
        }
    }
}

impl From<FfiRepositoryOperationState> for RepositoryOperationState {
    fn from(state: FfiRepositoryOperationState) -> Self {
        match state {
            FfiRepositoryOperationState::Merge => Self::Merge,
            FfiRepositoryOperationState::Squash => Self::Squash,
            FfiRepositoryOperationState::Rebase => Self::Rebase,
            FfiRepositoryOperationState::CherryPick => Self::CherryPick,
            FfiRepositoryOperationState::Revert => Self::Revert,
        }
    }
}

/// 序列中当前一步的动作 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiOperationStepKind {
    /// 重放一个提交：变基的 pick 或摘取。
    Applying,

    /// 变基停在 edit 指令上。
    Editing,

    /// 反转一个提交。
    Reverting,
}

impl From<OperationStepKind> for FfiOperationStepKind {
    fn from(kind: OperationStepKind) -> Self {
        match kind {
            OperationStepKind::Applying => Self::Applying,
            OperationStepKind::Editing => Self::Editing,
            OperationStepKind::Reverting => Self::Reverting,
        }
    }
}

impl From<FfiOperationStepKind> for OperationStepKind {
    fn from(kind: FfiOperationStepKind) -> Self {
        match kind {
            FfiOperationStepKind::Applying => Self::Applying,
            FfiOperationStepKind::Editing => Self::Editing,
            FfiOperationStepKind::Reverting => Self::Reverting,
        }
    }
}

/// 进行中操作的两侧、序列进度与已解决冲突的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiOperationProgress {
    /// 进行中的操作。
    pub state: FfiRepositoryOperationState,

    /// 我方提交：合并、摘取与反转是当前 HEAD，变基是被变基到的 onto。
    pub ours: Option<String>,

    /// 对方提交：合并是 `MERGE_HEAD`，摘取与反转是正在处理的提交，变基是原分支的 `orig-head`。
    pub theirs: Option<String>,

    /// 正在变基的分支完整引用名；在分离 HEAD 上变基时为 `None`。
    pub branch: Option<String>,

    /// 当前一步的序号（从 1 开始）；单个提交的操作为 `None`。
    pub step: Option<u64>,

    /// 总步数；单个提交的操作为 `None`。
    pub step_count: Option<u64>,

    /// 当前一步处理的提交标题。
    pub step_subject: Option<String>,

    /// 当前一步的动作。
    pub step_kind: Option<FfiOperationStepKind>,

    /// 交互式变基按 edit 指令停下时正在修改的提交。
    pub edited_commit: Option<String>,

    /// 停下时正在修改的提交的第一个父提交。
    pub edited_parent: Option<String>,

    /// 变基这一步正在应用的提交，取自 `REBASE_HEAD`。
    pub rebase_head: Option<String>,

    /// 操作是否为序列，收尾时继续处理后面的步骤。
    pub is_sequence: bool,

    /// 交互式变基是否尚未开始。
    pub is_pending_interactive: bool,

    /// 这次操作中已经标记解决的冲突文件（按出现顺序去重）。
    pub resolved_paths: Vec<String>,

    /// 变基是否使用 `rebase-apply` 后端。
    pub is_apply_backend: bool,
}

impl From<OperationProgress> for FfiOperationProgress {
    fn from(progress: OperationProgress) -> Self {
        Self {
            state: progress.state.into(),
            ours: progress.ours,
            theirs: progress.theirs,
            branch: progress.branch,
            step: progress.step.map(|value| value as u64),
            step_count: progress.step_count.map(|value| value as u64),
            step_subject: progress.step_subject,
            step_kind: progress.step_kind.map(Into::into),
            edited_commit: progress.edited_commit,
            edited_parent: progress.edited_parent,
            rebase_head: progress.rebase_head,
            is_sequence: progress.is_sequence,
            is_pending_interactive: progress.is_pending_interactive,
            resolved_paths: progress.resolved_paths,
            is_apply_backend: progress.is_apply_backend,
        }
    }
}

impl From<FfiOperationProgress> for OperationProgress {
    fn from(progress: FfiOperationProgress) -> Self {
        Self {
            state: progress.state.into(),
            ours: progress.ours,
            theirs: progress.theirs,
            branch: progress.branch,
            step: progress.step.and_then(|value| usize::try_from(value).ok()),
            step_count: progress
                .step_count
                .and_then(|value| usize::try_from(value).ok()),
            step_subject: progress.step_subject,
            step_kind: progress.step_kind.map(Into::into),
            edited_commit: progress.edited_commit,
            edited_parent: progress.edited_parent,
            rebase_head: progress.rebase_head,
            is_sequence: progress.is_sequence,
            is_pending_interactive: progress.is_pending_interactive,
            resolved_paths: progress.resolved_paths,
            is_apply_backend: progress.is_apply_backend,
        }
    }
}

/// 仓库 Git 目录下单个状态文件读取结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStateFileEntry {
    /// 相对仓库 Git 目录的状态文件名。
    pub name: String,

    /// 文件原始字节内容；文件不存在时为 `None`。
    pub content: Option<Vec<u8>>,
}

/// 将 `FfiStateFileEntry` 列表组装为核心函数消费的状态文件映射。
pub(crate) fn state_files_map(entries: Vec<FfiStateFileEntry>) -> HashMap<String, Option<Vec<u8>>> {
    entries
        .into_iter()
        .map(|entry| (entry.name, entry.content))
        .collect()
}

/// 提交区需要的最近提交与进行中状态的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorkingCopyContext {
    /// 最近一次提交信息，Amend 直接使用。
    pub last_message: String,

    /// 已识别的进行中操作。
    pub operation: Option<FfiRepositoryOperationState>,

    /// 进行中操作的两侧、序列进度与已解决的冲突；没有进行中的操作时为 `None`。
    pub progress: Option<FfiOperationProgress>,

    /// 提交区预填的信息，取自 Git 为进行中操作准备的信息文件；没有时为空字符串。
    pub prepared_message: String,
}

impl From<WorkingCopyContext> for FfiWorkingCopyContext {
    fn from(context: WorkingCopyContext) -> Self {
        Self {
            last_message: context.last_message,
            operation: context.operation.map(Into::into),
            progress: context.progress.map(Into::into),
            prepared_message: context.prepared_message,
        }
    }
}

impl From<FfiWorkingCopyContext> for WorkingCopyContext {
    fn from(context: FfiWorkingCopyContext) -> Self {
        Self {
            last_message: context.last_message,
            operation: context.operation.map(Into::into),
            progress: context.progress.map(Into::into),
            prepared_message: context.prepared_message,
        }
    }
}

/// 冲突文件可恢复版本的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiConflictVersion {
    /// 由三方版本重新生成带冲突标记的合并结果。
    Unmerged,

    /// 我方版本。
    Ours,

    /// 对方版本。
    Theirs,

    /// 共同祖先版本。
    Base,
}

impl From<ConflictVersion> for FfiConflictVersion {
    fn from(version: ConflictVersion) -> Self {
        match version {
            ConflictVersion::Unmerged => Self::Unmerged,
            ConflictVersion::Ours => Self::Ours,
            ConflictVersion::Theirs => Self::Theirs,
            ConflictVersion::Base => Self::Base,
        }
    }
}

impl From<FfiConflictVersion> for ConflictVersion {
    fn from(version: FfiConflictVersion) -> Self {
        match version {
            FfiConflictVersion::Unmerged => Self::Unmerged,
            FfiConflictVersion::Ours => Self::Ours,
            FfiConflictVersion::Theirs => Self::Theirs,
            FfiConflictVersion::Base => Self::Base,
        }
    }
}

/// 冲突向导显示的三方原文与工作区当前文件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiConflictContents {
    /// 共同祖先版本。
    pub base: Option<Vec<u8>>,

    /// 我方版本。
    pub ours: Option<Vec<u8>>,

    /// 对方版本。
    pub theirs: Option<Vec<u8>>,

    /// 工作区里的当前文件；文件已不在工作区时为 `None`。
    pub worktree: Option<Vec<u8>>,

    /// 工作区文件在它所在机器上的修改时间戳（秒）。
    pub worktree_modified_epoch_secs: Option<f64>,
}

impl From<ConflictContents> for FfiConflictContents {
    fn from(contents: ConflictContents) -> Self {
        Self {
            base: contents.base,
            ours: contents.ours,
            theirs: contents.theirs,
            worktree: contents.worktree,
            worktree_modified_epoch_secs: contents.worktree_modified_epoch_secs,
        }
    }
}

/// 提交区生效配置的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitConfiguration {
    /// 生效的 `user.name`；未配置时为 `None`。
    pub user_name: Option<String>,

    /// 生效的 `user.email`；未配置时为 `None`。
    pub user_email: Option<String>,

    /// 生效的 `user.signingkey`。
    pub signing_key: Option<String>,

    /// 生效的签名格式。
    pub signing_format: FfiSigningFormat,

    /// `commit.gpgsign` 打开时每次提交都签名。
    pub signs_commits: bool,

    /// 注释行的前缀；`auto` 或空串时记为 `None`。
    pub comment_prefix: Option<String>,

    /// 仓库是否启用了 `pre-commit` 或 `commit-msg` 可执行钩子。
    pub has_commit_hooks: bool,
}

impl From<CommitConfiguration> for FfiCommitConfiguration {
    fn from(config: CommitConfiguration) -> Self {
        Self {
            user_name: config.user_name,
            user_email: config.user_email,
            signing_key: config.signing_key,
            signing_format: config.signing_format.into(),
            signs_commits: config.signs_commits,
            comment_prefix: config.comment_prefix,
            has_commit_hooks: config.has_commit_hooks,
        }
    }
}

impl From<FfiCommitConfiguration> for CommitConfiguration {
    fn from(config: FfiCommitConfiguration) -> Self {
        Self {
            user_name: config.user_name,
            user_email: config.user_email,
            signing_key: config.signing_key,
            signing_format: config.signing_format.into(),
            signs_commits: config.signs_commits,
            comment_prefix: config.comment_prefix,
            has_commit_hooks: config.has_commit_hooks,
        }
    }
}

/// 本机可用提交签名密钥的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiSigningKey {
    /// 签名格式，只会是 `OpenPgp` 或 `Ssh`。
    pub format: FfiSigningFormat,

    /// 写入 `user.signingkey` 的值。
    pub value: String,

    /// 指纹。
    pub fingerprint: String,

    /// OpenPGP 密钥的主用户标识；SSH 密钥为 `None`。
    pub signer: Option<String>,

    /// SSH 公钥的注释；OpenPGP 密钥为 `None`。
    pub comment: Option<String>,
}

impl From<SigningKey> for FfiSigningKey {
    fn from(key: SigningKey) -> Self {
        Self {
            format: key.format.into(),
            value: key.value,
            fingerprint: key.fingerprint,
            signer: key.signer,
            comment: key.comment,
        }
    }
}

/// GnuPG 版本号的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiGnuPgVersion {
    /// 主版本号。
    pub major: u32,

    /// 次版本号。
    pub minor: u32,

    /// 修订号；版本行中缺失时为 0。
    pub patch: u32,
}

impl From<GnuPgVersion> for FfiGnuPgVersion {
    fn from(version: GnuPgVersion) -> Self {
        Self {
            major: version.major,
            minor: version.minor,
            patch: version.patch,
        }
    }
}

/// Git LFS v1 指针文件解析结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiLfsPointer {
    /// 64 位小写十六进制 SHA-256 对象摘要，不含 `sha256:` 前缀。
    pub oid: String,

    /// 原始对象的字节数。
    pub size: u64,
}

impl From<LfsPointer> for FfiLfsPointer {
    fn from(pointer: LfsPointer) -> Self {
        Self {
            oid: pointer.oid,
            size: pointer.size,
        }
    }
}

impl From<FfiLfsPointer> for LfsPointer {
    fn from(pointer: FfiLfsPointer) -> Self {
        Self {
            oid: pointer.oid,
            size: pointer.size,
        }
    }
}

/// 读取图片 Diff 两侧内容所需参数的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffImageRequest {
    /// 仓库内的相对路径，读取工作区版本时使用。
    pub path: String,

    /// 新的一侧是否为工作区文件。
    pub new_from_working_tree: bool,

    /// 文件是否为新增（不存在旧侧）。
    pub is_added: bool,

    /// 文件是否为删除（不存在新侧）。
    pub is_deleted: bool,

    /// 旧侧对象哈希。
    pub old_object_id: Option<String>,

    /// 新侧对象哈希。
    pub new_object_id: Option<String>,

    /// 旧侧已知 Git LFS 指针。
    pub lfs_pointer_old: Option<FfiLfsPointer>,

    /// 新侧已知 Git LFS 指针。
    pub lfs_pointer_new: Option<FfiLfsPointer>,
}

impl From<FfiDiffImageRequest> for DiffImageRequest {
    fn from(request: FfiDiffImageRequest) -> Self {
        Self {
            path: request.path,
            new_from_working_tree: request.new_from_working_tree,
            is_added: request.is_added,
            is_deleted: request.is_deleted,
            old_object_id: request.old_object_id,
            new_object_id: request.new_object_id,
            lfs_pointer_old: request.lfs_pointer_old.map(Into::into),
            lfs_pointer_new: request.lfs_pointer_new.map(Into::into),
        }
    }
}

/// 图片 Diff 单侧读取结果的 FFI 枚举。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiDiffImageSideContent {
    /// 可供解码的原始图片字节。
    Data {
        /// 原始图片字节内容。
        data: Vec<u8>,
    },

    /// 对应的 Git LFS 对象未下载或大小不匹配。
    MissingLfsObject {
        /// 缺失对象对应的 LFS 指针元数据。
        pointer: FfiLfsPointer,
    },
}

impl From<DiffImageSideContent> for FfiDiffImageSideContent {
    fn from(side: DiffImageSideContent) -> Self {
        match side {
            DiffImageSideContent::Data(data) => Self::Data { data },
            DiffImageSideContent::MissingLfsObject(pointer) => Self::MissingLfsObject {
                pointer: pointer.into(),
            },
        }
    }
}

/// 图片 Diff 旧、新两侧读取结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffImageContents {
    /// 旧侧内容。
    pub old: Option<FfiDiffImageSideContent>,

    /// 新侧内容。
    pub new: Option<FfiDiffImageSideContent>,
}

impl From<DiffImageContents> for FfiDiffImageContents {
    fn from(contents: DiffImageContents) -> Self {
        Self {
            old: contents.old.map(Into::into),
            new: contents.new.map(Into::into),
        }
    }
}

/// 新建 GPG 签名密钥算法选项的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiGpgKeyAlgorithm {
    /// RSA 4096 位签名专用主密钥（默认）。
    Rsa4096,

    /// Ed25519 签名专用主密钥。
    Ed25519,
}

impl From<GpgKeyAlgorithm> for FfiGpgKeyAlgorithm {
    fn from(algorithm: GpgKeyAlgorithm) -> Self {
        match algorithm {
            GpgKeyAlgorithm::Rsa4096 => Self::Rsa4096,
            GpgKeyAlgorithm::Ed25519 => Self::Ed25519,
        }
    }
}

impl From<FfiGpgKeyAlgorithm> for GpgKeyAlgorithm {
    fn from(algorithm: FfiGpgKeyAlgorithm) -> Self {
        match algorithm {
            FfiGpgKeyAlgorithm::Rsa4096 => Self::Rsa4096,
            FfiGpgKeyAlgorithm::Ed25519 => Self::Ed25519,
        }
    }
}

/// 新建 GPG 签名密钥有效期选项的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiGpgKeyExpiration {
    /// 永不过期（`0`，默认）。
    Never,

    /// 1 年（`1y`）。
    OneYear,

    /// 2 年（`2y`）。
    TwoYears,
}

impl From<GpgKeyExpiration> for FfiGpgKeyExpiration {
    fn from(expiration: GpgKeyExpiration) -> Self {
        match expiration {
            GpgKeyExpiration::Never => Self::Never,
            GpgKeyExpiration::OneYear => Self::OneYear,
            GpgKeyExpiration::TwoYears => Self::TwoYears,
        }
    }
}

impl From<FfiGpgKeyExpiration> for GpgKeyExpiration {
    fn from(expiration: FfiGpgKeyExpiration) -> Self {
        match expiration {
            FfiGpgKeyExpiration::Never => Self::Never,
            FfiGpgKeyExpiration::OneYear => Self::OneYear,
            FfiGpgKeyExpiration::TwoYears => Self::TwoYears,
        }
    }
}

/// 本机 GPG 可用性探测结果的 FFI 枚举。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiLocalGpgAvailability {
    /// 找到满足最低版本要求（`>= 2.1.0`）的可执行 GnuPG 程序。
    Available {
        /// 探测到的程序路径。
        program: String,

        /// 探测到的版本号。
        version: FfiGnuPgVersion,
    },

    /// 未在搜索目录中找到可用的 GnuPG 程序。
    NotFound,

    /// 显式配置的 `gpg.program` 不可执行或不是有效 GnuPG。
    InvalidConfiguredProgram {
        /// 配置中指定的程序路径或名称。
        program: String,
    },

    /// 仅发现低于最低版本要求（`2.1.0`）的 GnuPG 程序。
    Outdated {
        /// 探测到的程序路径。
        program: String,

        /// 探测到的过旧版本号。
        version: FfiGnuPgVersion,
    },
}

impl From<LocalGpgAvailability> for FfiLocalGpgAvailability {
    fn from(availability: LocalGpgAvailability) -> Self {
        match availability {
            LocalGpgAvailability::Available { program, version } => Self::Available {
                program,
                version: version.into(),
            },

            LocalGpgAvailability::NotFound => Self::NotFound,

            LocalGpgAvailability::InvalidConfiguredProgram { program } => {
                Self::InvalidConfiguredProgram { program }
            }

            LocalGpgAvailability::Outdated { program, version } => Self::Outdated {
                program,
                version: version.into(),
            },
        }
    }
}

/// GPG 密钥输入校验失败细分原因的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiGpgInputErrorKind {
    /// 姓名去除首尾空白后为空。
    EmptyName,

    /// 姓名包含控制字符或尖括号。
    InvalidNameCharacters,

    /// 邮箱去除首尾空白后为空。
    EmptyEmail,

    /// 邮箱格式无效或包含空白、控制字符、尖括号。
    InvalidEmailFormat,

    /// 口令包含换行、控制字符或非法编码。
    InvalidPassphraseCharacters,

    /// 非空口令首尾包含空白字符。
    PassphraseEdgeWhitespace,

    /// 指纹格式无效。
    InvalidFingerprint,
}

impl From<GpgInputErrorKind> for FfiGpgInputErrorKind {
    fn from(kind: GpgInputErrorKind) -> Self {
        match kind {
            GpgInputErrorKind::EmptyName => Self::EmptyName,
            GpgInputErrorKind::InvalidNameCharacters => Self::InvalidNameCharacters,
            GpgInputErrorKind::EmptyEmail => Self::EmptyEmail,
            GpgInputErrorKind::InvalidEmailFormat => Self::InvalidEmailFormat,
            GpgInputErrorKind::InvalidPassphraseCharacters => Self::InvalidPassphraseCharacters,
            GpgInputErrorKind::PassphraseEdgeWhitespace => Self::PassphraseEdgeWhitespace,
            GpgInputErrorKind::InvalidFingerprint => Self::InvalidFingerprint,
        }
    }
}

/// 新建、导出或向服务器导入 GPG 签名密钥的结构化 FFI 错误（绝不携带外部原始标准错误文本）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiGpgKeyError {
    /// 表单字段或指纹未通过合法性校验。
    InvalidInput {
        /// 细分校验失败原因。
        reason: FfiGpgInputErrorKind,
    },

    /// 本机未找到可用的 `gpg` 程序。
    LocalGpgNotFound,

    /// 显式配置的本机 `gpg.program` 不可执行或不是有效 GnuPG。
    InvalidConfiguredLocalGpg {
        /// 配置的程序路径或名称。
        program: String,
    },

    /// 本机 `gpg` 版本低于最低要求 `2.1.0`。
    LocalGpgOutdated {
        /// 探测到的程序路径。
        program: String,

        /// 探测到的过旧版本号。
        version: FfiGnuPgVersion,
    },

    /// 本机生成 GPG 密钥失败或缺少 `KEY_CREATED` 指纹。
    GenerationFailed {
        /// 外部进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 本机导出 GPG 私钥失败或输出为空。
    ExportFailed {
        /// 外部进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 服务器 SSH 连接不可用或目标不是远端仓库。
    RemoteUnavailable,

    /// 服务器未安装 `gpg` 或所配置的 `gpg.program` 不可执行。
    RemoteGpgUnavailable {
        /// 远端进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 服务器 `gpg` 版本低于最低要求 `2.1.0`。
    RemoteGpgOutdated {
        /// 探测到的远端版本号。
        version: FfiGnuPgVersion,
    },

    /// 向服务器导入私钥或核对远端签名私钥失败。
    RemoteImportFailed {
        /// 远端进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 远端私钥已确认导入，但写入 `ultimate` 信任度失败。
    RemoteTrustFailed {
        /// 远端进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 操作被协作取消。
    Cancelled,
}

impl fmt::Display for FfiGpgKeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput { reason } => write!(formatter, "invalid GPG input ({reason:?})"),

            Self::LocalGpgNotFound => formatter.write_str("local gpg program not found"),

            Self::InvalidConfiguredLocalGpg { program } => {
                write!(formatter, "invalid configured local gpg: {program}")
            }

            Self::LocalGpgOutdated { program, version } => {
                write!(
                    formatter,
                    "local gpg {program} version {}.{}.{} is outdated",
                    version.major, version.minor, version.patch
                )
            }

            Self::GenerationFailed { exit_code } => {
                format_ffi_gpg_exit_code(formatter, "failed to generate GPG key", *exit_code)
            }

            Self::ExportFailed { exit_code } => {
                format_ffi_gpg_exit_code(formatter, "failed to export GPG key", *exit_code)
            }

            Self::RemoteUnavailable => formatter.write_str("remote repository unavailable"),

            Self::RemoteGpgUnavailable { exit_code } => {
                format_ffi_gpg_exit_code(formatter, "remote gpg unavailable", *exit_code)
            }

            Self::RemoteGpgOutdated { version } => {
                write!(
                    formatter,
                    "remote gpg version {}.{}.{} is outdated",
                    version.major, version.minor, version.patch
                )
            }

            Self::RemoteImportFailed { exit_code } => format_ffi_gpg_exit_code(
                formatter,
                "failed to import GPG key to remote",
                *exit_code,
            ),

            Self::RemoteTrustFailed { exit_code } => format_ffi_gpg_exit_code(
                formatter,
                "failed to configure remote GPG key trust",
                *exit_code,
            ),

            Self::Cancelled => formatter.write_str("GPG key operation cancelled"),
        }
    }
}

/// 按结构化退出码格式输出 FFI GPG 错误说明。
fn format_ffi_gpg_exit_code(
    formatter: &mut fmt::Formatter<'_>,
    message: &str,
    exit_code: Option<i32>,
) -> fmt::Result {
    match exit_code {
        Some(code) => write!(formatter, "{message} (exit code {code})"),
        None => formatter.write_str(message),
    }
}

impl std::error::Error for FfiGpgKeyError {}

impl From<GpgKeyError> for FfiGpgKeyError {
    fn from(error: GpgKeyError) -> Self {
        match error {
            GpgKeyError::InvalidInput { reason } => Self::InvalidInput {
                reason: reason.into(),
            },

            GpgKeyError::LocalGpgNotFound => Self::LocalGpgNotFound,

            GpgKeyError::InvalidConfiguredLocalGpg { program } => {
                Self::InvalidConfiguredLocalGpg { program }
            }

            GpgKeyError::LocalGpgOutdated { program, version } => Self::LocalGpgOutdated {
                program,
                version: version.into(),
            },

            GpgKeyError::GenerationFailed { exit_code } => Self::GenerationFailed { exit_code },

            GpgKeyError::ExportFailed { exit_code } => Self::ExportFailed { exit_code },

            GpgKeyError::RemoteUnavailable => Self::RemoteUnavailable,

            GpgKeyError::RemoteGpgUnavailable { exit_code } => {
                Self::RemoteGpgUnavailable { exit_code }
            }

            GpgKeyError::RemoteGpgOutdated { version } => Self::RemoteGpgOutdated {
                version: version.into(),
            },

            GpgKeyError::RemoteImportFailed { exit_code } => Self::RemoteImportFailed { exit_code },

            GpgKeyError::RemoteTrustFailed { exit_code } => Self::RemoteTrustFailed { exit_code },

            GpgKeyError::Cancelled => Self::Cancelled,
        }
    }
}
