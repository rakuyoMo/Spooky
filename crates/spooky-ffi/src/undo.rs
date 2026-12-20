//! 撤销快照、未跟踪文件规划与引用 / 远端 / 标签 / 发布反向操作的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use spooky_core::configuration::ConfigEntry;
use spooky_core::git::{GitErrorKind, GitRunner, TrashedItem};
use spooky_core::undo::{
    self, BranchDeletion, BranchDeletionUpstream, BranchPublication, BranchSetting,
    RemoteRemovalRecord, RepositoryState, StashRecord, UndoError,
};

use crate::configuration::FfiConfigEntry;
use crate::files::FfiRepositoryFileError;
use crate::git::{
    FfiGitCommandResult, FfiGitExecutionError, FfiGitOperationSink, FfiGitRunner, FfiTrashedItem,
    wrap_operation_sink,
};
use crate::references::FfiReferenceError;
use crate::runtime::FfiCancelToken;
use crate::stash::FfiStashError;
use crate::working_copy::{
    FfiRepositoryOperationState, FfiStatusEntry, FfiWorkingCopyServiceError,
};

/// 撤销快照与反向操作失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiUndoError {
    /// 合并、变基、摘取或反转正在进行。
    OperationInProgress,

    /// 索引里有未解决的冲突，写不出树。
    UnresolvedConflicts,

    /// 操作移进废纸篓的项已不在废纸篓里、位置不明，或原位置已被占用，不能移回。
    TrashedItemsUnavailable,

    /// 仓库现状已不是记录时的状态。
    RepositoryChanged,

    /// 未跟踪文件会被覆盖，或要恢复的未跟踪文件找不回内容。
    UntrackedFiles,

    /// 标为 assume-unchanged 的文件有看不到的本地改动，或仓库用了 skip-worktree。
    HiddenChanges,

    /// 远端已有同名分支。
    RemoteBranchExists {
        /// 已存在的分支短名。
        name: String,

        /// Git 远端名。
        remote: String,
    },

    /// 查询参数非法。
    InvalidQuery,

    /// 结构化 Git 输出格式不符合预期，附带命令上下文。
    MalformedOutput {
        /// 出错的读取命令或上下文名称。
        command: String,
    },

    /// Git 命令执行或 SSH 传输层错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },

    /// 仓库文件访问、移动或废纸篓操作错误。
    File {
        /// 底层文件操作错误。
        error: FfiRepositoryFileError,
    },

    /// 引用操作特定错误。
    Reference {
        /// 底层引用错误。
        error: FfiReferenceError,
    },

    /// 工作区服务错误。
    WorkingCopy {
        /// 底层工作区服务错误。
        error: FfiWorkingCopyServiceError,
    },

    /// 储藏操作错误。
    Stash {
        /// 底层储藏错误。
        error: FfiStashError,
    },
}

impl fmt::Display for FfiUndoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OperationInProgress => formatter.write_str("operation is in progress"),

            Self::UnresolvedConflicts => formatter.write_str("unresolved conflicts in index"),

            Self::TrashedItemsUnavailable => formatter.write_str("trashed items are unavailable"),

            Self::RepositoryChanged => formatter.write_str("repository changed since action"),

            Self::UntrackedFiles => formatter.write_str("untracked files block restoration"),

            Self::HiddenChanges => formatter.write_str("hidden changes in working copy"),

            Self::RemoteBranchExists { name, remote } => {
                write!(
                    formatter,
                    "remote branch '{name}' already exists on '{remote}'"
                )
            }

            Self::InvalidQuery => formatter.write_str("invalid undo query"),

            Self::MalformedOutput { command } => {
                write!(formatter, "malformed output ({command})")
            }

            Self::Execution { error } => error.fmt(formatter),

            Self::File { error } => error.fmt(formatter),

            Self::Reference { error } => error.fmt(formatter),

            Self::WorkingCopy { error } => error.fmt(formatter),

            Self::Stash { error } => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FfiUndoError {}

impl From<UndoError> for FfiUndoError {
    fn from(error: UndoError) -> Self {
        match error {
            UndoError::OperationInProgress => Self::OperationInProgress,

            UndoError::UnresolvedConflicts => Self::UnresolvedConflicts,

            UndoError::TrashedItemsUnavailable => Self::TrashedItemsUnavailable,

            UndoError::RepositoryChanged => Self::RepositoryChanged,

            UndoError::UntrackedFiles => Self::UntrackedFiles,

            UndoError::HiddenChanges => Self::HiddenChanges,

            UndoError::RemoteBranchExists { name, remote } => {
                Self::RemoteBranchExists { name, remote }
            }

            UndoError::InvalidQuery => Self::InvalidQuery,

            UndoError::MalformedOutput(command) => Self::MalformedOutput { command },

            UndoError::Execution(error) => Self::Execution {
                error: error.into(),
            },

            UndoError::File(error) => Self::File {
                error: error.into(),
            },

            UndoError::Reference(error) => Self::Reference {
                error: error.into(),
            },

            UndoError::WorkingCopy(error) => Self::WorkingCopy {
                error: error.into(),
            },

            UndoError::Stash(error) => Self::Stash {
                error: error.into(),
            },

            UndoError::Internal(diagnostic) => Self::Execution {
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

/// 储藏列表里的一项 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStashRecord {
    /// 储藏提交的完整哈希。
    pub id: String,

    /// 储藏在引用日志里的说明。
    pub message: String,

    /// 带未跟踪文件保存时的第三个父提交；没有时为 `None`。
    pub untracked: Option<String>,
}

impl From<StashRecord> for FfiStashRecord {
    fn from(record: StashRecord) -> Self {
        Self {
            id: record.id,
            message: record.message,
            untracked: record.untracked,
        }
    }
}

impl From<FfiStashRecord> for StashRecord {
    fn from(record: FfiStashRecord) -> Self {
        Self {
            id: record.id,
            message: record.message,
            untracked: record.untracked,
        }
    }
}

/// 仓库配置里 `branch.<名称>` 段单一项的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBranchSetting {
    /// 段所属的分支名。
    pub branch: String,

    /// 完整的配置键。
    pub key: String,

    /// 配置值；只写键不写值时为 `None`。
    pub value: Option<String>,
}

impl From<BranchSetting> for FfiBranchSetting {
    fn from(setting: BranchSetting) -> Self {
        Self {
            branch: setting.branch,
            key: setting.key,
            value: setting.value,
        }
    }
}

impl From<FfiBranchSetting> for BranchSetting {
    fn from(setting: FfiBranchSetting) -> Self {
        Self {
            branch: setting.branch,
            key: setting.key,
            value: setting.value,
        }
    }
}

/// 撤销与重做比较、恢复的仓库状态快照 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRepositoryState {
    /// HEAD 指向的分支的完整引用名；分离 HEAD 时为 `None`。
    pub head_branch: Option<String>,

    /// HEAD 所在的提交；未出生分支为 `None`。
    pub head: Option<String>,

    /// `refs/heads` 与 `refs/tags` 下的引用指向的对象。
    pub references: HashMap<String, String>,

    /// 同一组引用剥离附注标签后的目标。
    pub peeled_references: HashMap<String, String>,

    /// 仓库配置里各分支段的全部项。
    pub branch_settings: Vec<FfiBranchSetting>,

    /// 储藏列表，从新到旧。
    pub stashes: Vec<FfiStashRecord>,

    /// 索引写成的树。
    pub index: String,

    /// 已跟踪文件在工作区里的内容写成的树。
    pub worktree: String,

    /// 同一时刻的文件状态，未跟踪文件逐个列出。
    pub entries: Vec<FfiStatusEntry>,
}

impl From<RepositoryState> for FfiRepositoryState {
    fn from(state: RepositoryState) -> Self {
        Self {
            head_branch: state.head_branch,
            head: state.head,
            references: state.references.into_iter().collect(),
            peeled_references: state.peeled_references.into_iter().collect(),
            branch_settings: state.branch_settings.into_iter().map(Into::into).collect(),
            stashes: state.stashes.into_iter().map(Into::into).collect(),
            index: state.index,
            worktree: state.worktree,
            entries: state.entries.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<FfiRepositoryState> for RepositoryState {
    fn from(state: FfiRepositoryState) -> Self {
        Self {
            head_branch: state.head_branch,
            head: state.head,
            references: state.references.into_iter().collect(),
            peeled_references: state.peeled_references.into_iter().collect(),
            branch_settings: state.branch_settings.into_iter().map(Into::into).collect(),
            stashes: state.stashes.into_iter().map(Into::into).collect(),
            index: state.index,
            worktree: state.worktree,
            entries: state.entries.into_iter().map(Into::into).collect(),
        }
    }
}

/// 被删除本地分支所跟踪的远端分支记录 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBranchDeletionUpstream {
    /// 远端名。
    pub remote: String,

    /// 远端上的完整引用名。
    pub branch: String,

    /// 本机记录的远端提交。
    pub object: String,
}

impl From<BranchDeletionUpstream> for FfiBranchDeletionUpstream {
    fn from(upstream: BranchDeletionUpstream) -> Self {
        Self {
            remote: upstream.remote,
            branch: upstream.branch,
            object: upstream.object,
        }
    }
}

impl From<FfiBranchDeletionUpstream> for BranchDeletionUpstream {
    fn from(upstream: FfiBranchDeletionUpstream) -> Self {
        Self {
            remote: upstream.remote,
            branch: upstream.branch,
            object: upstream.object,
        }
    }
}

/// 连同跟踪的远端分支一起删除本地分支之前记下的内容 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBranchDeletion {
    /// 本地分支的完整引用名。
    pub branch: String,

    /// 本地分支指向的提交。
    pub object: String,

    /// 本地分支的配置段，含上游设置。
    pub settings: Vec<FfiBranchSetting>,

    /// 跟踪的远端分支；没有远端上游时为 `None`。
    pub upstream: Option<FfiBranchDeletionUpstream>,
}

impl From<BranchDeletion> for FfiBranchDeletion {
    fn from(deletion: BranchDeletion) -> Self {
        Self {
            branch: deletion.branch,
            object: deletion.object,
            settings: deletion.settings.into_iter().map(Into::into).collect(),
            upstream: deletion.upstream.map(Into::into),
        }
    }
}

impl From<FfiBranchDeletion> for BranchDeletion {
    fn from(deletion: FfiBranchDeletion) -> Self {
        Self {
            branch: deletion.branch,
            object: deletion.object,
            settings: deletion.settings.into_iter().map(Into::into).collect(),
            upstream: deletion.upstream.map(Into::into),
        }
    }
}

/// 删除远端之前记下的内容 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRemoteRemovalRecord {
    /// 要删除的远端名。
    pub names: Vec<String>,

    /// 这些远端在仓库配置里的全部项。
    pub settings: Vec<FfiConfigEntry>,

    /// 这些远端的远端跟踪分支指向的对象。
    pub references: HashMap<String, String>,

    /// 远端跟踪分支里的符号引用。
    pub symbolic_references: HashMap<String, String>,

    /// 跟踪或推送到这些远端的分支配置段。
    pub branch_settings: Vec<FfiBranchSetting>,

    /// `remote.pushDefault` 是其中一个远端时它的值。
    pub push_default: Option<String>,
}

impl From<RemoteRemovalRecord> for FfiRemoteRemovalRecord {
    fn from(record: RemoteRemovalRecord) -> Self {
        Self {
            names: record.names,
            settings: record.settings.into_iter().map(Into::into).collect(),
            references: record.references.into_iter().collect(),
            symbolic_references: record.symbolic_references.into_iter().collect(),
            branch_settings: record.branch_settings.into_iter().map(Into::into).collect(),
            push_default: record.push_default,
        }
    }
}

impl From<FfiRemoteRemovalRecord> for RemoteRemovalRecord {
    fn from(record: FfiRemoteRemovalRecord) -> Self {
        Self {
            names: record.names,
            settings: record
                .settings
                .into_iter()
                .map(config_entry_from_ffi)
                .collect(),
            references: record.references.into_iter().collect(),
            symbolic_references: record.symbolic_references.into_iter().collect(),
            branch_settings: record.branch_settings.into_iter().map(Into::into).collect(),
            push_default: record.push_default,
        }
    }
}

/// 发布分支之前记下的内容 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBranchPublication {
    /// 本地分支的短名。
    pub branch: String,

    /// 远端名。
    pub remote: String,

    /// 远端上的分支短名。
    pub destination: String,

    /// 发布的提交。
    pub commit: String,

    /// 发布时是否让本地分支跟踪推上去的远端分支。
    pub sets_upstream: bool,

    /// 发布前本地分支的配置段。
    pub branch_settings: Vec<FfiBranchSetting>,
}

impl From<BranchPublication> for FfiBranchPublication {
    fn from(publication: BranchPublication) -> Self {
        Self {
            branch: publication.branch,
            remote: publication.remote,
            destination: publication.destination,
            commit: publication.commit,
            sets_upstream: publication.sets_upstream,
            branch_settings: publication
                .branch_settings
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

impl From<FfiBranchPublication> for BranchPublication {
    fn from(publication: FfiBranchPublication) -> Self {
        Self {
            branch: publication.branch,
            remote: publication.remote,
            destination: publication.destination,
            commit: publication.commit,
            sets_upstream: publication.sets_upstream,
            branch_settings: publication
                .branch_settings
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// 记下当前仓库状态快照；有进行中的操作或未解决冲突时返回相应错误。
#[uniffi::export]
pub async fn ffi_undo_capture(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiRepositoryState, FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::capture(&core, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 在写事务锁内把仓库从 `expected` 恢复成 `target`。
#[uniffi::export]
pub async fn ffi_undo_restore(
    runner: Arc<FfiGitRunner>,
    target: FfiRepositoryState,
    expected: FfiRepositoryState,
    message: String,
    putting_back: Vec<FfiTrashedItem>,
    trashing: Vec<FfiTrashedItem>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_target: RepositoryState = target.into();
    let core_expected: RepositoryState = expected.into();
    let core_putting_back: Vec<TrashedItem> = putting_back.into_iter().map(Into::into).collect();
    let core_trashing: Vec<TrashedItem> = trashing.into_iter().map(Into::into).collect();
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::restore(
            &core,
            &core_target,
            &core_expected,
            &message,
            &core_putting_back,
            &core_trashing,
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 先把已跟踪文件的本地改动储藏起来，再恢复成 `target` 并保留新储藏。
#[uniffi::export]
pub async fn ffi_undo_restore_stashing(
    runner: Arc<FfiGitRunner>,
    target: FfiRepositoryState,
    expected: FfiRepositoryState,
    message: String,
    stash_message: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_target: RepositoryState = target.into();
    let core_expected: RepositoryState = expected.into();
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::restore_stashing(
            &core,
            &core_target,
            &core_expected,
            &message,
            &stash_message,
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 只判断能否从 `current` 恢复到 `target`，不改动仓库。
#[uniffi::export]
pub async fn ffi_undo_can_restore(
    runner: Arc<FfiGitRunner>,
    target: FfiRepositoryState,
    current: FfiRepositoryState,
    trashed: Vec<FfiTrashedItem>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<bool, FfiUndoError> {
    let core_target: RepositoryState = target.into();
    let core_current: RepositoryState = current.into();
    let core_trashed: Vec<TrashedItem> = trashed.into_iter().map(Into::into).collect();
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::can_restore(&core, &core_target, &core_current, &core_trashed, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 返回停在待解决冲突上的合并或反转操作；没有或不是这两种操作时返回 `None`。
#[uniffi::export]
pub async fn ffi_undo_stopped_operation(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<FfiRepositoryOperationState>, FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::stopped_operation(&core, cancel)
            .await
            .map(|op| op.map(Into::into))
            .map_err(Into::into)
    })
    .await
}

/// 放弃停下的合并或反转操作。
#[uniffi::export]
pub async fn ffi_undo_abort(
    runner: Arc<FfiGitRunner>,
    operation: FfiRepositoryOperationState,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_operation = operation.into();
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::abort(&core, core_operation, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 读取仓库本地配置里各分支段的全部项。
#[uniffi::export]
pub async fn ffi_undo_branch_settings(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiBranchSetting>, FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::branch_settings(&core, cancel)
            .await
            .map(|settings| settings.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    })
    .await
}

/// 把有变化的分支配置段整段替换为目标项。
#[uniffi::export]
pub async fn ffi_undo_restore_branch_settings(
    runner: Arc<FfiGitRunner>,
    current: Vec<FfiBranchSetting>,
    target: Vec<FfiBranchSetting>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_current: Vec<BranchSetting> = current.into_iter().map(Into::into).collect();
    let core_target: Vec<BranchSetting> = target.into_iter().map(Into::into).collect();
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::restore_branch_settings(&core, &core_current, &core_target, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 撤销把远端分支 `name` 改名为 `new_name`。
#[uniffi::export]
pub async fn ffi_undo_undo_rename_remote_branch(
    runner: Arc<FfiGitRunner>,
    name: String,
    remote: String,
    new_name: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::undo_rename_remote_branch(&core, &name, &remote, &new_name, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 删除本地分支连同其跟踪远端分支之前记下撤销所需内容。
#[uniffi::export]
pub async fn ffi_undo_branch_deletion(
    runner: Arc<FfiGitRunner>,
    branch: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiBranchDeletion, FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::branch_deletion(&core, &branch, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 撤销连同远端分支一起删除本地分支。
#[uniffi::export]
pub async fn ffi_undo_undo_delete_branch(
    runner: Arc<FfiGitRunner>,
    deletion: FfiBranchDeletion,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_deletion: BranchDeletion = deletion.into();
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::undo_delete_branch(&core, &core_deletion, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 读取指定远端在仓库配置里的全部项。
#[uniffi::export]
pub async fn ffi_undo_remote_settings(
    runner: Arc<FfiGitRunner>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiConfigEntry>, FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::remote_settings(&core, &name, cancel)
            .await
            .map(|entries| entries.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    })
    .await
}

/// 撤销添加远端。
#[uniffi::export]
pub async fn ffi_undo_undo_add_remote(
    runner: Arc<FfiGitRunner>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::undo_add_remote(&core, &name, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 撤销远端改名。
#[uniffi::export]
pub async fn ffi_undo_undo_rename_remote(
    runner: Arc<FfiGitRunner>,
    name: String,
    new_name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::undo_rename_remote(&core, &name, &new_name, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 把远端配置段换回记下的项。
#[uniffi::export]
pub async fn ffi_undo_restore_remote_settings(
    runner: Arc<FfiGitRunner>,
    settings: Vec<FfiConfigEntry>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_settings: Vec<ConfigEntry> = settings.into_iter().map(config_entry_from_ffi).collect();
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::restore_remote_settings(&core, &core_settings, &name, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 删除远端之前记下撤销要用的完整记录。
#[uniffi::export]
pub async fn ffi_undo_remote_removal_record(
    runner: Arc<FfiGitRunner>,
    names: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiRemoteRemovalRecord, FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::remote_removal_record(&core, &names, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 撤销删除远端。
#[uniffi::export]
pub async fn ffi_undo_undo_remove_remotes(
    runner: Arc<FfiGitRunner>,
    record: FfiRemoteRemovalRecord,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_record: RemoteRemovalRecord = record.into();
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::undo_remove_remotes(&core, &core_record, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 发布标签之前读出撤销时的租约对象哈希。
#[uniffi::export]
pub async fn ffi_undo_tag_publication_lease(
    runner: Arc<FfiGitRunner>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<String, FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::tag_publication_lease(&core, &name, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 撤销发布标签，带租约在远端删除它。
#[uniffi::export]
pub async fn ffi_undo_undo_publish_tag(
    runner: Arc<FfiGitRunner>,
    name: String,
    remote: String,
    object: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::undo_publish_tag(&core, &name, &remote, &object, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 发布分支之前读出撤销要用的内容。
#[uniffi::export]
pub async fn ffi_undo_branch_publication(
    runner: Arc<FfiGitRunner>,
    branch: String,
    remote: String,
    destination: String,
    sets_upstream: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiBranchPublication, FfiUndoError> {
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::branch_publication(&core, &branch, &remote, &destination, sets_upstream, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 撤销发布分支，带租约在远端删除它并按需恢复本地分支配置段。
#[uniffi::export]
pub async fn ffi_undo_undo_publish_branch(
    runner: Arc<FfiGitRunner>,
    publication: FfiBranchPublication,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiUndoError> {
    let core_publication: BranchPublication = publication.into();
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_undo_task(runner.inner().clone(), move |core| async move {
        undo::undo_publish_branch(&core, &core_publication, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度撤销任务并统一映射任务调度异常。
async fn run_undo_task<T, F, Fut>(runner: GitRunner, action: F) -> Result<T, FfiUndoError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiUndoError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(UndoError::Internal(format!("undo task failed: {error}")).into())
        })
}

/// 将 `FfiConfigEntry` 转换为核心配置项结构体。
fn config_entry_from_ffi(entry: FfiConfigEntry) -> ConfigEntry {
    ConfigEntry {
        key: entry.key,
        value: entry.value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spooky_core::references::ReferenceError;
    use spooky_core::stash::StashError;
    use spooky_core::working_copy::WorkingCopyServiceError;

    #[test]
    fn error_and_value_conversions_preserve_all_fields() {
        assert_eq!(
            FfiUndoError::from(UndoError::OperationInProgress),
            FfiUndoError::OperationInProgress
        );
        assert_eq!(
            FfiUndoError::from(UndoError::UnresolvedConflicts),
            FfiUndoError::UnresolvedConflicts
        );
        assert_eq!(
            FfiUndoError::from(UndoError::TrashedItemsUnavailable),
            FfiUndoError::TrashedItemsUnavailable
        );
        assert_eq!(
            FfiUndoError::from(UndoError::RepositoryChanged),
            FfiUndoError::RepositoryChanged
        );
        assert_eq!(
            FfiUndoError::from(UndoError::UntrackedFiles),
            FfiUndoError::UntrackedFiles
        );
        assert_eq!(
            FfiUndoError::from(UndoError::HiddenChanges),
            FfiUndoError::HiddenChanges
        );
        assert_eq!(
            FfiUndoError::from(UndoError::RemoteBranchExists {
                name: "feat".to_owned(),
                remote: "origin".to_owned(),
            }),
            FfiUndoError::RemoteBranchExists {
                name: "feat".to_owned(),
                remote: "origin".to_owned(),
            }
        );
        assert_eq!(
            FfiUndoError::from(UndoError::InvalidQuery),
            FfiUndoError::InvalidQuery
        );
        assert_eq!(
            FfiUndoError::from(UndoError::MalformedOutput("ls-files".to_owned())),
            FfiUndoError::MalformedOutput {
                command: "ls-files".to_owned(),
            }
        );

        let ref_err = FfiUndoError::from(UndoError::Reference(ReferenceError::InvalidRefspec(
            "bad".to_owned(),
        )));
        assert!(matches!(ref_err, FfiUndoError::Reference { .. }));

        let wc_err = FfiUndoError::from(UndoError::WorkingCopy(
            WorkingCopyServiceError::ConflictVersionUnavailable,
        ));
        assert!(matches!(wc_err, FfiUndoError::WorkingCopy { .. }));

        let stash_err = FfiUndoError::from(UndoError::Stash(StashError::StashChanged));
        assert!(matches!(stash_err, FfiUndoError::Stash { .. }));

        let publication = BranchPublication {
            branch: "feat".to_owned(),
            remote: "origin".to_owned(),
            destination: "feat".to_owned(),
            commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            sets_upstream: true,
            branch_settings: vec![BranchSetting {
                branch: "feat".to_owned(),
                key: "branch.feat.remote".to_owned(),
                value: Some("origin".to_owned()),
            }],
        };
        let ffi_pub = FfiBranchPublication::from(publication.clone());
        assert_eq!(BranchPublication::from(ffi_pub), publication);
    }
}
