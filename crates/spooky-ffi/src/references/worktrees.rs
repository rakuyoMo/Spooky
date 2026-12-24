//! 工作树服务的 UniFFI 接口。

use std::sync::Arc;

use spooky_core::references::worktrees::{self, Worktree, WorktreeRepairProblem};

use crate::git::{FfiGitOperationSink, FfiGitRunner, wrap_operation_sink};
use crate::runtime::FfiCancelToken;

use super::{FfiReferenceError, run_reference_task};

/// Git 登记的一棵工作树。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorktree {
    /// 工作树所在机器上的绝对路径。
    pub path: String,

    /// 检出的提交。
    pub head: Option<String>,

    /// 检出的完整分支引用。
    pub branch: Option<String>,

    /// 是否为主工作树。
    pub is_main: bool,

    /// 是否为当前工作树。
    pub is_current: bool,

    /// 是否为裸仓库。
    pub is_bare: bool,

    /// 工作树锁定原因。
    pub lock_reason: Option<String>,

    /// 工作树失效原因。
    pub prunable_reason: Option<String>,
}

impl From<Worktree> for FfiWorktree {
    fn from(value: Worktree) -> Self {
        Self {
            path: value.path,
            head: value.head,
            branch: value.branch,
            is_main: value.is_main,
            is_current: value.is_current,
            is_bare: value.is_bare,
            lock_reason: value.lock_reason,
            prunable_reason: value.prunable_reason,
        }
    }
}

impl From<FfiWorktree> for Worktree {
    fn from(value: FfiWorktree) -> Self {
        Self {
            path: value.path,
            head: value.head,
            branch: value.branch,
            is_main: value.is_main,
            is_current: value.is_current,
            is_bare: value.is_bare,
            lock_reason: value.lock_reason,
            prunable_reason: value.prunable_reason,
        }
    }
}

/// 修复工作树前发现的第一个问题。
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FfiWorktreeRepairProblem {
    /// 工作树已有效或已不在登记中。
    NotNeeded,

    /// 选中的目录不存在。
    DirectoryMissing,

    /// 选定目录内没有 `.git` 文件。
    GitFileMissing,

    /// `.git` 文件无法读取或没有有效的 gitdir 行。
    GitFileUnreadable,

    /// `.git` 指向另一仓库的登记。
    OtherRepository,
}

impl From<WorktreeRepairProblem> for FfiWorktreeRepairProblem {
    fn from(value: WorktreeRepairProblem) -> Self {
        match value {
            WorktreeRepairProblem::NotNeeded => Self::NotNeeded,
            WorktreeRepairProblem::DirectoryMissing => Self::DirectoryMissing,
            WorktreeRepairProblem::GitFileMissing => Self::GitFileMissing,
            WorktreeRepairProblem::GitFileUnreadable => Self::GitFileUnreadable,
            WorktreeRepairProblem::OtherRepository => Self::OtherRepository,
        }
    }
}

/// 读取工作树清单并标记当前工作树。
#[uniffi::export]
pub async fn worktrees_list(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiWorktree>, FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        worktrees::list(&core, token)
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    })
    .await
}

/// 新建工作树。
#[uniffi::export]
pub async fn worktrees_add(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: String,
    detach: bool,
    force: bool,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();
    let sink = wrap_operation_sink(sink);

    run_reference_task(runner.inner().clone(), move |core| async move {
        worktrees::add(&core, &path, &revision, detach, force, sink, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 移动工作树并保留工作区内容。
#[uniffi::export]
pub async fn worktrees_move(
    runner: Arc<FfiGitRunner>,
    path: String,
    destination: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        worktrees::move_worktree(&core, &path, &destination, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 删除工作树。
#[uniffi::export]
pub async fn worktrees_remove(
    runner: Arc<FfiGitRunner>,
    path: String,
    force: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        worktrees::remove(&core, &path, force, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 修复手动移走的工作树。
#[uniffi::export]
pub async fn worktrees_repair(
    runner: Arc<FfiGitRunner>,
    location: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        worktrees::repair(&core, &location, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 核对所选目录内 Git 登记与仓库匹配。
#[uniffi::export]
pub async fn worktrees_validate_repair(
    runner: Arc<FfiGitRunner>,
    path: String,
    directory: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        worktrees::validate_repair(&core, &path, &directory, token)
            .await
            .map_err(Into::into)
    })
    .await
}
