//! 历史改写、交互式变基计划与执行的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use spooky_core::git::{GitErrorKind, GitExecutionError, GitRunner};
use spooky_core::history::HistoryCommit;
use spooky_core::rewrite::{
    self, CheckoutTarget, MovePosition, PickOptions, RebaseInstruction, RebaseInstructionCommand,
    ResetMode, RewriteAction, RewriteError, RewriteImpact, RewritePlan,
};

use crate::git::{
    FfiGitCommandResult, FfiGitExecutionError, FfiGitOperationSink, FfiGitRunner,
    wrap_operation_sink,
};
use crate::runtime::FfiCancelToken;

/// 改写历史操作的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiRewriteError {
    /// Git 给出的提交序列与计划时不一致，交互式变基未开始。
    SequenceChanged {
        /// 包含 Git 原始输出的命令结果（若有）。
        result: Option<FfiGitCommandResult>,
    },

    /// 改写范围里包含合并提交。
    MergeCommitsInRange,

    /// 所选提交不在当前 HEAD 历史中或不在同一条线上。
    NotInHead,

    /// 根提交没有父提交，不能撤回到工作区编辑。
    RootCommit,

    /// 没有可匹配目标的 `fixup!`、`squash!` 或 `amend!` 提交。
    NothingToAutosquash,

    /// 所选动作缺少必要提交，或目标与所选提交重合。
    InvalidSelection,

    /// 单文件摘取所选路径未产生任何补丁内容。
    WorkingCopyInvalidSelection,

    /// 查询参数或提交标识非法。
    InvalidQuery,

    /// Git 结构化输出格式不符合预期。
    MalformedOutput {
        /// 出错的子命令上下文。
        command: String,
    },

    /// Git 命令执行失败、SSH 传输层错误或运行时故障。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },
}

impl fmt::Display for FfiRewriteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SequenceChanged { .. } => {
                formatter.write_str("commit sequence changed before interactive rebase")
            }

            Self::MergeCommitsInRange => formatter.write_str("merge commits in rewrite range"),

            Self::NotInHead => formatter.write_str("selected commits are not in current HEAD"),

            Self::RootCommit => formatter.write_str("cannot edit root commit"),

            Self::NothingToAutosquash => formatter.write_str("nothing to autosquash"),

            Self::InvalidSelection => formatter.write_str("invalid rewrite selection"),

            Self::WorkingCopyInvalidSelection => {
                formatter.write_str("invalid working copy file selection")
            }

            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::MalformedOutput { command } => {
                write!(formatter, "malformed output ({command})")
            }

            Self::Execution { error } => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FfiRewriteError {}

impl From<RewriteError> for FfiRewriteError {
    fn from(error: RewriteError) -> Self {
        match error {
            RewriteError::SequenceChanged(result) => Self::SequenceChanged {
                result: result.map(Into::into),
            },

            RewriteError::MergeCommitsInRange => Self::MergeCommitsInRange,

            RewriteError::NotInHead => Self::NotInHead,

            RewriteError::RootCommit => Self::RootCommit,

            RewriteError::NothingToAutosquash => Self::NothingToAutosquash,

            RewriteError::InvalidSelection => Self::InvalidSelection,

            RewriteError::WorkingCopyInvalidSelection => Self::WorkingCopyInvalidSelection,

            RewriteError::InvalidQuery => Self::InvalidQuery,

            RewriteError::MalformedOutput(command) => Self::MalformedOutput { command },

            RewriteError::Execution(error) => Self::Execution {
                error: error.into(),
            },

            RewriteError::Ssh(error) => Self::Execution {
                error: GitExecutionError::Ssh(error).into(),
            },

            RewriteError::Internal(diagnostic) => Self::Execution {
                error: FfiGitExecutionError::Git {
                    result: FfiGitCommandResult {
                        arguments: Vec::new(),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                        termination: None,
                        is_cancelled: false,
                    },
                    kind: GitErrorKind::ProcessIoFailed.into(),
                    diagnostic: Some(diagnostic),
                },
            },
        }
    }
}

/// 历史提交元信息的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryCommit {
    /// 完整对象标识。
    pub id: String,

    /// 提交对应的树对象标识。
    pub tree: String,

    /// 按 Git 原始顺序排列的父提交哈希列表。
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

    /// 提交人 Unix 时间戳（秒）。
    pub commit_timestamp: i64,

    /// 包含标题和正文的完整提交信息。
    pub message: String,
}

impl From<HistoryCommit> for FfiHistoryCommit {
    fn from(commit: HistoryCommit) -> Self {
        Self {
            id: commit.id,
            tree: commit.tree,
            parents: commit.parents,
            author: commit.author,
            author_email: commit.author_email,
            author_timestamp: commit.author_timestamp,
            committer: commit.committer,
            committer_email: commit.committer_email,
            commit_timestamp: commit.commit_timestamp,
            message: commit.message,
        }
    }
}

impl From<FfiHistoryCommit> for HistoryCommit {
    fn from(commit: FfiHistoryCommit) -> Self {
        Self {
            id: commit.id,
            tree: commit.tree,
            parents: commit.parents,
            author: commit.author,
            author_email: commit.author_email,
            author_timestamp: commit.author_timestamp,
            committer: commit.committer,
            committer_email: commit.committer_email,
            commit_timestamp: commit.commit_timestamp,
            message: commit.message,
        }
    }
}

/// 反转与摘取选项的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiPickOptions {
    /// 是否直接提交；关闭时对应 `--no-commit`。
    pub commit: bool,

    /// 合并提交的主线父提交序号（从 1 开始）。
    pub mainline: Option<u32>,

    /// 能否直接快进（`--ff`）。
    pub fast_forward: bool,
}

impl From<PickOptions> for FfiPickOptions {
    fn from(options: PickOptions) -> Self {
        Self {
            commit: options.commit,
            mainline: options.mainline,
            fast_forward: options.fast_forward,
        }
    }
}

impl From<FfiPickOptions> for PickOptions {
    fn from(options: FfiPickOptions) -> Self {
        Self {
            commit: options.commit,
            mainline: options.mainline,
            fast_forward: options.fast_forward,
        }
    }
}

/// 重置 HEAD 模式的 FFI 枚举表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiResetMode {
    /// 只移动 HEAD，改动留在暂存区。
    Soft,

    /// 移动 HEAD 并重置暂存区，改动留在工作区。
    Mixed,

    /// 移动 HEAD 并丢弃未提交改动。
    Hard,
}

impl From<ResetMode> for FfiResetMode {
    fn from(mode: ResetMode) -> Self {
        match mode {
            ResetMode::Soft => Self::Soft,
            ResetMode::Mixed => Self::Mixed,
            ResetMode::Hard => Self::Hard,
        }
    }
}

impl From<FfiResetMode> for ResetMode {
    fn from(mode: FfiResetMode) -> Self {
        match mode {
            FfiResetMode::Soft => Self::Soft,
            FfiResetMode::Mixed => Self::Mixed,
            FfiResetMode::Hard => Self::Hard,
        }
    }
}

/// 检出版本去向的 FFI 枚举表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiCheckoutTarget {
    /// 切换到本地分支完整引用名。
    Branch {
        /// 本地分支完整引用名。
        reference: String,
    },

    /// 分离 HEAD 到指定提交哈希。
    Detached {
        /// 目标提交哈希。
        commit: String,
    },
}

impl From<CheckoutTarget> for FfiCheckoutTarget {
    fn from(target: CheckoutTarget) -> Self {
        match target {
            CheckoutTarget::Branch(reference) => Self::Branch { reference },
            CheckoutTarget::Detached(commit) => Self::Detached { commit },
        }
    }
}

/// 改写影响范围预览的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRewriteImpact {
    /// 会被改写的提交列表（从新到旧）。
    pub commits: Vec<FfiHistoryCommit>,

    /// 已在上游分支中的提交哈希列表。
    pub pushed: Vec<String>,

    /// 已并入其它分支的提交哈希列表。
    pub merged: Vec<String>,
}

impl From<RewriteImpact> for FfiRewriteImpact {
    fn from(impact: RewriteImpact) -> Self {
        Self {
            commits: impact.commits.into_iter().map(Into::into).collect(),
            pushed: sorted_set(impact.pushed),
            merged: sorted_set(impact.merged),
        }
    }
}

/// 移动提交目标位置的 FFI 枚举表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiMovePosition {
    /// 落在目标上方（比目标更新）。
    Above,

    /// 落在目标下方（比目标更旧）。
    Below,
}

impl From<MovePosition> for FfiMovePosition {
    fn from(position: MovePosition) -> Self {
        match position {
            MovePosition::Above => Self::Above,
            MovePosition::Below => Self::Below,
        }
    }
}

impl From<FfiMovePosition> for MovePosition {
    fn from(position: FfiMovePosition) -> Self {
        match position {
            FfiMovePosition::Above => Self::Above,
            FfiMovePosition::Below => Self::Below,
        }
    }
}

/// 交互式变基动作的 FFI 枚举表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiRewriteAction {
    /// 压缩若干提交并保留合并信息。
    Squash {
        /// 所选提交哈希列表。
        selected: Vec<String>,

        /// 指定压入的目标提交；`None` 时取最旧选中提交。
        into: Option<String>,
    },

    /// 压缩若干提交并仅保留目标信息。
    Fixup {
        /// 所选提交哈希列表。
        selected: Vec<String>,

        /// 指定并入的目标提交；`None` 时取最旧选中提交。
        into: Option<String>,
    },

    /// 停在指定提交并将改动撤回工作区编辑。
    Edit {
        /// 目标提交哈希。
        commit: String,
    },

    /// 改写指定提交的提交信息。
    Reword {
        /// 目标提交哈希。
        commit: String,

        /// 整理后的新提交信息。
        message: String,
    },

    /// 删除若干提交。
    Drop {
        /// 所选提交哈希列表。
        selected: Vec<String>,
    },

    /// 将若干提交整体移动到目标旁边。
    Move {
        /// 所选提交哈希列表。
        selected: Vec<String>,

        /// 参照目标提交哈希。
        target: String,

        /// 落在目标上方或下方。
        position: FfiMovePosition,
    },

    /// 停在指定提交供修补后继续。
    Amend {
        /// 目标提交哈希。
        commit: String,
    },

    /// 按标记自动压缩。
    Autosquash,

    /// 只重放所选提交到新基点之上。
    Rebase {
        /// 所选提交哈希列表。
        selected: Vec<String>,

        /// 新的目标基点版本表达式。
        onto: String,
    },
}

impl From<RewriteAction> for FfiRewriteAction {
    fn from(action: RewriteAction) -> Self {
        match action {
            RewriteAction::Squash { selected, into } => Self::Squash { selected, into },
            RewriteAction::Fixup { selected, into } => Self::Fixup { selected, into },
            RewriteAction::Edit(commit) => Self::Edit { commit },
            RewriteAction::Reword { commit, message } => Self::Reword { commit, message },
            RewriteAction::Drop(selected) => Self::Drop { selected },
            RewriteAction::Move {
                selected,
                target,
                position,
            } => Self::Move {
                selected,
                target,
                position: position.into(),
            },
            RewriteAction::Amend(commit) => Self::Amend { commit },
            RewriteAction::Autosquash => Self::Autosquash,
            RewriteAction::Rebase { selected, onto } => Self::Rebase { selected, onto },
        }
    }
}

impl From<FfiRewriteAction> for RewriteAction {
    fn from(action: FfiRewriteAction) -> Self {
        match action {
            FfiRewriteAction::Squash { selected, into } => Self::Squash { selected, into },
            FfiRewriteAction::Fixup { selected, into } => Self::Fixup { selected, into },
            FfiRewriteAction::Edit { commit } => Self::Edit(commit),
            FfiRewriteAction::Reword { commit, message } => Self::Reword { commit, message },
            FfiRewriteAction::Drop { selected } => Self::Drop(selected),
            FfiRewriteAction::Move {
                selected,
                target,
                position,
            } => Self::Move {
                selected,
                target,
                position: position.into(),
            },
            FfiRewriteAction::Amend { commit } => Self::Amend(commit),
            FfiRewriteAction::Autosquash => Self::Autosquash,
            FfiRewriteAction::Rebase { selected, onto } => Self::Rebase { selected, onto },
        }
    }
}

/// 交互式变基 todo 指令命令字的 FFI 枚举表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiRebaseInstructionCommand {
    /// 原样重放。
    Pick,

    /// 并入上一条并合并信息。
    Squash,

    /// 并入上一条并仅保留上一条信息。
    Fixup,

    /// 重放后停下编辑。
    Edit,

    /// 重放后改写信息。
    Reword,

    /// 不再重放。
    Drop,
}

impl From<RebaseInstructionCommand> for FfiRebaseInstructionCommand {
    fn from(command: RebaseInstructionCommand) -> Self {
        match command {
            RebaseInstructionCommand::Pick => Self::Pick,
            RebaseInstructionCommand::Squash => Self::Squash,
            RebaseInstructionCommand::Fixup => Self::Fixup,
            RebaseInstructionCommand::Edit => Self::Edit,
            RebaseInstructionCommand::Reword => Self::Reword,
            RebaseInstructionCommand::Drop => Self::Drop,
        }
    }
}

impl From<FfiRebaseInstructionCommand> for RebaseInstructionCommand {
    fn from(command: FfiRebaseInstructionCommand) -> Self {
        match command {
            FfiRebaseInstructionCommand::Pick => Self::Pick,
            FfiRebaseInstructionCommand::Squash => Self::Squash,
            FfiRebaseInstructionCommand::Fixup => Self::Fixup,
            FfiRebaseInstructionCommand::Edit => Self::Edit,
            FfiRebaseInstructionCommand::Reword => Self::Reword,
            FfiRebaseInstructionCommand::Drop => Self::Drop,
        }
    }
}

/// 交互式变基单条 todo 指令的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRebaseInstruction {
    /// 指令命令字。
    pub command: FfiRebaseInstructionCommand,

    /// 处理的提交哈希。
    pub commit: String,

    /// 提交标题。
    pub subject: String,
}

impl From<RebaseInstruction> for FfiRebaseInstruction {
    fn from(instruction: RebaseInstruction) -> Self {
        Self {
            command: instruction.command.into(),
            commit: instruction.commit,
            subject: instruction.subject,
        }
    }
}

impl From<FfiRebaseInstruction> for RebaseInstruction {
    fn from(instruction: FfiRebaseInstruction) -> Self {
        Self {
            command: instruction.command.into(),
            commit: instruction.commit,
            subject: instruction.subject,
        }
    }
}

/// 交互式变基计划的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRewritePlan {
    /// 计划的改写动作。
    pub action: FfiRewriteAction,

    /// 计划时 HEAD 所在的提交哈希。
    pub head: String,

    /// 变基的上游提交哈希；从根提交开始时为 `None`。
    pub base: Option<String>,

    /// 重放所选提交的新基点提交哈希。
    pub onto: Option<String>,

    /// 会被改写的提交（从旧到新）。
    pub commits: Vec<FfiHistoryCommit>,

    /// 替换 Git 生成 todo 的指令列表。
    pub instructions: Vec<FfiRebaseInstruction>,

    /// 已在上游分支中的提交哈希列表。
    pub pushed: Vec<String>,

    /// 已并入其它分支的提交哈希列表。
    pub merged: Vec<String>,
}

impl From<RewritePlan> for FfiRewritePlan {
    fn from(plan: RewritePlan) -> Self {
        Self {
            action: plan.action.into(),
            head: plan.head,
            base: plan.base,
            onto: plan.onto,
            commits: plan.commits.into_iter().map(Into::into).collect(),
            instructions: plan.instructions.into_iter().map(Into::into).collect(),
            pushed: sorted_set(plan.pushed),
            merged: sorted_set(plan.merged),
        }
    }
}

impl From<FfiRewritePlan> for RewritePlan {
    fn from(plan: FfiRewritePlan) -> Self {
        Self {
            action: plan.action.into(),
            head: plan.head,
            base: plan.base,
            onto: plan.onto,
            commits: plan.commits.into_iter().map(Into::into).collect(),
            instructions: plan.instructions.into_iter().map(Into::into).collect(),
            pushed: plan.pushed.into_iter().collect(),
            merged: plan.merged.into_iter().collect(),
        }
    }
}

/// 供同步统计 Autosquash 数量使用的轻量提交视图 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiAutosquashCommit {
    /// 提交哈希。
    pub id: String,

    /// 提交标题行。
    pub subject: String,
}

/// 统计从新到旧排列的提交中能找到目标的 `fixup!`、`squash!`、`amend!` 提交数量。
#[uniffi::export]
pub fn ffi_rewrite_autosquash_commit_count(commits: Vec<FfiAutosquashCommit>) -> u32 {
    let pairs: Vec<(String, String)> = commits
        .into_iter()
        .map(|commit| (commit.id, commit.subject))
        .collect();

    u32::try_from(rewrite::autosquash_commit_count(&pairs)).unwrap_or(u32::MAX)
}

/// 按给定顺序读取提交的元信息。
#[uniffi::export]
pub async fn ffi_rewrite_commits(
    runner: Arc<FfiGitRunner>,
    ids: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiHistoryCommit>, FfiRewriteError> {
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        let items = rewrite::commits(&core, &ids, cancel).await?;
        Ok(items.into_iter().map(Into::into).collect())
    })
    .await
}

/// 在当前 HEAD 上生成抵消所给提交的提交。
#[uniffi::export]
pub async fn ffi_rewrite_revert(
    runner: Arc<FfiGitRunner>,
    commits: Vec<String>,
    options: FfiPickOptions,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRewriteError> {
    let core_options: PickOptions = options.into();
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::revert(&core, &commits, core_options, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 把所给提交的改动按给定顺序应用到当前 HEAD。
#[uniffi::export]
pub async fn ffi_rewrite_cherry_pick(
    runner: Arc<FfiGitRunner>,
    commits: Vec<String>,
    options: FfiPickOptions,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRewriteError> {
    let core_options: PickOptions = options.into();
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::cherry_pick(&core, &commits, core_options, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 只把一个提交里单个文件的改动套用到工作区，不改暂存区。
#[uniffi::export]
pub async fn ffi_rewrite_cherry_pick_file(
    runner: Arc<FfiGitRunner>,
    path: String,
    original_path: Option<String>,
    commit: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRewriteError> {
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::cherry_pick_file(&core, &path, original_path.as_deref(), &commit, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 把 HEAD 重置到指定版本。
#[uniffi::export]
pub async fn ffi_rewrite_reset(
    runner: Arc<FfiGitRunner>,
    revision: String,
    mode: FfiResetMode,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRewriteError> {
    let core_mode: ResetMode = mode.into();
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::reset(&core, &revision, core_mode, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 查询重置到指定版本后离开当前分支的提交。
#[uniffi::export]
pub async fn ffi_rewrite_commits_leaving(
    runner: Arc<FfiGitRunner>,
    revision: String,
    limit: u64,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiHistoryCommit>, FfiRewriteError> {
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        let limit = to_usize(limit)?;
        let items = rewrite::commits_leaving(&core, &revision, limit, cancel).await?;
        Ok(items.into_iter().map(Into::into).collect())
    })
    .await
}

/// 判断检出目标去向（本地分支或分离 HEAD 提交）。
#[uniffi::export]
pub async fn ffi_rewrite_checkout_target(
    runner: Arc<FfiGitRunner>,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiCheckoutTarget, FfiRewriteError> {
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::checkout_target(&core, &revision, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 检出任意版本：本地分支切换，其余版本分离 HEAD。
#[uniffi::export]
pub async fn ffi_rewrite_checkout(
    runner: Arc<FfiGitRunner>,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRewriteError> {
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::checkout(&core, &revision, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 把当前分支上不在 `from` 里的提交重放到 `onto` 之上。
#[uniffi::export]
pub async fn ffi_rewrite_rebase(
    runner: Arc<FfiGitRunner>,
    onto: String,
    from: String,
    skip_hooks: bool,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRewriteError> {
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::rebase(&core, &onto, &from, skip_hooks, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 预览变基到别处会移动的提交及上游/并入影响范围。
#[uniffi::export]
pub async fn ffi_rewrite_rebase_preview(
    runner: Arc<FfiGitRunner>,
    from: String,
    limit: u64,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiRewriteImpact, FfiRewriteError> {
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        let limit = to_usize(limit)?;

        rewrite::rebase_preview(&core, &from, limit, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 生成交互式变基计划。
#[uniffi::export]
pub async fn ffi_rewrite_plan(
    runner: Arc<FfiGitRunner>,
    action: FfiRewriteAction,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiRewritePlan, FfiRewriteError> {
    let core_action: RewriteAction = action.into();
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::plan(&core, &core_action, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 执行交互式变基计划。
#[uniffi::export]
pub async fn ffi_rewrite_perform(
    runner: Arc<FfiGitRunner>,
    plan: FfiRewritePlan,
    skip_hooks: bool,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRewriteError> {
    let core_plan: RewritePlan = plan.into();
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::perform(&core, &core_plan, skip_hooks, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 读取改写后目标提交的新哈希（适用于 Reword 与 Squash）。
#[uniffi::export]
pub async fn ffi_rewrite_rewritten_commit(
    runner: Arc<FfiGitRunner>,
    plan: FfiRewritePlan,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiRewriteError> {
    let core_plan: RewritePlan = plan.into();
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::rewritten_commit(&core, &core_plan, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 把任意版本表达式解析成完整提交哈希。
#[uniffi::export]
pub async fn ffi_rewrite_resolve(
    runner: Arc<FfiGitRunner>,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<String, FfiRewriteError> {
    let cancel = cancel_token.inner();

    run_rewrite_task(runner.inner().clone(), move |core| async move {
        rewrite::resolve(&core, &revision, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度改写历史任务并统一映射调度异常。
async fn run_rewrite_task<T, F, Fut>(runner: GitRunner, action: F) -> Result<T, FfiRewriteError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiRewriteError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(RewriteError::Internal(format!("rewrite task failed: {error}")).into())
        })
}

/// 将 `u64` 上限转换为当前平台的 `usize`。
fn to_usize(value: u64) -> Result<usize, FfiRewriteError> {
    usize::try_from(value).map_err(|_| FfiRewriteError::InvalidQuery)
}

/// 将集合转为确定顺序的排序向量，保证跨 FFI 与测试结果稳定。
fn sorted_set(set: HashSet<String>) -> Vec<String> {
    let mut values: Vec<String> = set.into_iter().collect();
    values.sort();
    values
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::FfiGitErrorKind;
    use spooky_core::git::{GitCommandResult, GitError};
    use spooky_core::process::ProcessTerminationStatus;

    #[test]
    fn value_round_trips_and_autosquash_count_work() {
        let options = FfiPickOptions {
            commit: false,
            mainline: Some(2),
            fast_forward: true,
        };
        assert_eq!(FfiPickOptions::from(PickOptions::from(options)), options);

        let action = FfiRewriteAction::Move {
            selected: vec!["11111111".to_owned()],
            target: "22222222".to_owned(),
            position: FfiMovePosition::Above,
        };
        assert_eq!(
            FfiRewriteAction::from(RewriteAction::from(action.clone())),
            action
        );

        let plan = FfiRewritePlan {
            action: FfiRewriteAction::Reword {
                commit: "11111111".to_owned(),
                message: "Updated".to_owned(),
            },
            head: "22222222".to_owned(),
            base: Some("00000000".to_owned()),
            onto: None,
            commits: vec![FfiHistoryCommit {
                id: "11111111".to_owned(),
                tree: "33333333".to_owned(),
                parents: vec!["00000000".to_owned()],
                author: "Ada".to_owned(),
                author_email: "ada@example.com".to_owned(),
                author_timestamp: 1_700_000_000,
                committer: "Ada".to_owned(),
                committer_email: "ada@example.com".to_owned(),
                commit_timestamp: 1_700_000_000,
                message: "Title\n\nBody".to_owned(),
            }],
            instructions: vec![FfiRebaseInstruction {
                command: FfiRebaseInstructionCommand::Reword,
                commit: "11111111".to_owned(),
                subject: "Title".to_owned(),
            }],
            pushed: vec!["11111111".to_owned()],
            merged: Vec::new(),
        };
        assert_eq!(FfiRewritePlan::from(RewritePlan::from(plan.clone())), plan);

        let count = ffi_rewrite_autosquash_commit_count(vec![
            FfiAutosquashCommit {
                id: "22222222".to_owned(),
                subject: "fixup! Initial".to_owned(),
            },
            FfiAutosquashCommit {
                id: "11111111".to_owned(),
                subject: "Initial".to_owned(),
            },
        ]);
        assert_eq!(count, 1);
    }

    #[test]
    fn error_conversions_preserve_all_variants() {
        let result = GitCommandResult::new(
            vec!["rebase".to_owned()],
            Vec::new(),
            b"spooky-rewrite: commit sequence changed\n".to_vec(),
            Some(ProcessTerminationStatus::Exited(1)),
            false,
        );

        assert!(matches!(
            FfiRewriteError::from(RewriteError::SequenceChanged(Some(result))),
            FfiRewriteError::SequenceChanged { result: Some(_) }
        ));

        assert_eq!(
            FfiRewriteError::from(RewriteError::MergeCommitsInRange),
            FfiRewriteError::MergeCommitsInRange
        );
        assert_eq!(
            FfiRewriteError::from(RewriteError::WorkingCopyInvalidSelection),
            FfiRewriteError::WorkingCopyInvalidSelection
        );

        let git_err = GitError {
            result: GitCommandResult::new(
                vec!["reset".to_owned()],
                Vec::new(),
                Vec::new(),
                Some(ProcessTerminationStatus::Exited(128)),
                false,
            ),
            kind: GitErrorKind::CommandFailed,
            diagnostic: None,
        };

        assert!(matches!(
            FfiRewriteError::from(RewriteError::Execution(GitExecutionError::Git(git_err))),
            FfiRewriteError::Execution {
                error: FfiGitExecutionError::Git {
                    kind: FfiGitErrorKind::CommandFailed,
                    ..
                }
            }
        ));
    }
}
