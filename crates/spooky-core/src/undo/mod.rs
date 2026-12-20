//! 撤销快照与反向操作核心模块：状态捕获、未跟踪文件规划、隐藏改动核对及引用 / 远端 / 标签 / 发布撤销。

#![allow(clippy::result_large_err)]

use std::collections::BTreeMap;
use std::fmt;

use crate::configuration::ConfigEntry;
use crate::file_views::FileViewsError;
use crate::files::RepositoryFileError;
use crate::git::{GitError, GitExecutionError};
use crate::references::ReferenceError;
use crate::ssh::SshError;
use crate::stash::StashError;
use crate::sync::SyncError;
use crate::working_copy::{StatusEntry, StatusEntryKind, WorkingCopyServiceError};

pub mod files;
pub mod inverse;
pub mod parsing;
pub mod snapshot;

#[cfg(test)]
mod tests;

pub use files::{UntrackedPlan, check_hidden_changes, plan, restore_files};
pub use inverse::{
    branch_deletion, branch_publication, remote_removal_record, remote_settings,
    restore_remote_settings, tag_publication_lease, undo_add_remote, undo_delete_branch,
    undo_publish_branch, undo_publish_tag, undo_remove_remotes, undo_rename_remote,
    undo_rename_remote_branch,
};
pub use parsing::{
    ParsedReferences, REFERENCE_FORMAT, STASH_FORMAT, TreeEntry, nul_list, nul_paths,
    parse_branch_settings, parse_references, parse_stashes, parse_tree_entries,
};
pub use snapshot::{
    abort, branch_settings, can_restore, capture, object_id, restore, restore_branch_settings,
    restore_stashing, stopped_operation,
};

/// 记录或恢复仓库状态，以及执行撤销反向操作时的错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoError {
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
    MalformedOutput(String),

    /// Git 命令执行或 SSH 传输层错误。
    Execution(GitExecutionError),

    /// 仓库文件访问、移动或废纸篓操作错误。
    File(RepositoryFileError),

    /// 引用操作特定错误。
    Reference(ReferenceError),

    /// 工作区服务错误。
    WorkingCopy(WorkingCopyServiceError),

    /// 储藏操作错误。
    Stash(StashError),

    /// 内部或运行时基础设施错误。
    Internal(String),
}

impl fmt::Display for UndoError {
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

            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output ({context})")
            }

            Self::Execution(error) => error.fmt(formatter),

            Self::File(error) => error.fmt(formatter),

            Self::Reference(error) => error.fmt(formatter),

            Self::WorkingCopy(error) => error.fmt(formatter),

            Self::Stash(error) => error.fmt(formatter),

            Self::Internal(message) => write!(formatter, "internal error: {message}"),
        }
    }
}

impl std::error::Error for UndoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Execution(error) => Some(error),
            Self::File(error) => Some(error),
            Self::Reference(error) => Some(error),
            Self::WorkingCopy(error) => Some(error),
            Self::Stash(error) => Some(error),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for UndoError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<GitError> for UndoError {
    fn from(error: GitError) -> Self {
        Self::Execution(GitExecutionError::Git(error))
    }
}

impl From<SshError> for UndoError {
    fn from(error: SshError) -> Self {
        Self::Execution(GitExecutionError::Ssh(error))
    }
}

impl From<RepositoryFileError> for UndoError {
    fn from(error: RepositoryFileError) -> Self {
        Self::File(error)
    }
}

impl From<ReferenceError> for UndoError {
    fn from(error: ReferenceError) -> Self {
        match error {
            ReferenceError::InvalidQuery => Self::InvalidQuery,

            ReferenceError::MalformedOutput(context) => Self::MalformedOutput(context),

            ReferenceError::Git(err) => Self::Execution(GitExecutionError::Git(err)),

            ReferenceError::Ssh(err) => Self::Execution(GitExecutionError::Ssh(err)),

            ReferenceError::File(err) => Self::File(err),

            ReferenceError::RemoteBranchExists { name, remote } => {
                Self::RemoteBranchExists { name, remote }
            }

            ReferenceError::Internal(message) => Self::Internal(message),

            other => Self::Reference(other),
        }
    }
}

impl From<WorkingCopyServiceError> for UndoError {
    fn from(error: WorkingCopyServiceError) -> Self {
        match error {
            WorkingCopyServiceError::Execution(err) => Self::Execution(err),

            WorkingCopyServiceError::File(err) => Self::File(err),

            WorkingCopyServiceError::MalformedOutput(context) => Self::MalformedOutput(context),

            WorkingCopyServiceError::InvalidQuery => Self::InvalidQuery,

            WorkingCopyServiceError::Internal(message) => Self::Internal(message),

            other => Self::WorkingCopy(other),
        }
    }
}

impl From<StashError> for UndoError {
    fn from(error: StashError) -> Self {
        match error {
            StashError::Execution(err) => Self::Execution(err),

            StashError::MalformedOutput(context) => Self::MalformedOutput(context),

            StashError::Internal(message) => Self::Internal(message),

            other => Self::Stash(other),
        }
    }
}

impl From<SyncError> for UndoError {
    fn from(error: SyncError) -> Self {
        match error {
            SyncError::InvalidQuery => Self::InvalidQuery,

            SyncError::MalformedOutput(context) => Self::MalformedOutput(context),

            SyncError::Reference(err) => err.into(),

            SyncError::Git(err) => Self::Execution(GitExecutionError::Git(err)),

            SyncError::Ssh(err) => Self::Execution(GitExecutionError::Ssh(err)),

            SyncError::Internal(message) => Self::Internal(message),

            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<FileViewsError> for UndoError {
    fn from(error: FileViewsError) -> Self {
        match error {
            FileViewsError::InvalidQuery => Self::InvalidQuery,

            FileViewsError::MalformedOutput(context) => Self::MalformedOutput(context),

            FileViewsError::Git(err) => Self::Execution(GitExecutionError::Git(err)),

            FileViewsError::Ssh(err) => Self::Execution(GitExecutionError::Ssh(err)),
        }
    }
}

/// 储藏列表里的一项，恢复储藏列表时按原说明重新登记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashRecord {
    /// 储藏提交的完整哈希。
    pub id: String,

    /// 储藏在引用日志里的说明，即 `stash list` 显示的那一句。
    pub message: String,

    /// 带未跟踪文件保存时的第三个父提交；没有时为 `None`。
    pub untracked: Option<String>,
}

/// 仓库配置里 `branch.<名称>` 段的一项：上游、合并方式，以及置顶、归档与父分支。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchSetting {
    /// 段所属的分支名。
    pub branch: String,

    /// 完整的配置键，如 `branch.main.remote`。
    pub key: String,

    /// 配置值；只写键不写值时为 `None`。
    pub value: Option<String>,
}

/// 撤销与重做比较、恢复的仓库状态：分支与标签、HEAD、分支的配置段、储藏列表、索引与工作区。
///
/// 工作区只记已跟踪文件的内容（`stash create` 写出的树）；未跟踪文件只记路径，内容不进快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryState {
    /// HEAD 指向的分支的完整引用名；分离 HEAD 时为 `None`。
    pub head_branch: Option<String>,

    /// HEAD 所在的提交；未出生分支为 `None`。
    pub head: Option<String>,

    /// `refs/heads` 与 `refs/tags` 下的引用指向的对象；附注标签是标签对象本身。
    pub references: BTreeMap<String, String>,

    /// 同一组引用剥离附注标签后的目标，与界面的引用快照比较时使用。
    pub peeled_references: BTreeMap<String, String>,

    /// 仓库配置里各分支段的全部项：按分支名排列，同一分支的项按配置文件中的顺序。
    pub branch_settings: Vec<BranchSetting>,

    /// 储藏列表，从新到旧。
    pub stashes: Vec<StashRecord>,

    /// 索引写成的树。
    pub index: String,

    /// 已跟踪文件在工作区里的内容写成的树；工作区与索引一致时与 `index` 相同。
    pub worktree: String,

    /// 同一时刻的文件状态，未跟踪文件逐个列出。
    pub entries: Vec<StatusEntry>,
}

impl RepositoryState {
    /// 未跟踪文件的路径。
    pub fn untracked(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == StatusEntryKind::Untracked)
            .map(|entry| entry.path.as_str())
            .collect()
    }
}

/// 被删除本地分支所跟踪的远端分支记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchDeletionUpstream {
    /// 远端名。
    pub remote: String,

    /// 远端上的完整引用名。
    pub branch: String,

    /// 本机记录的远端提交。
    pub object: String,
}

/// 连同跟踪的远端分支一起删除本地分支之前记下的内容，撤销时据此重建。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchDeletion {
    /// 本地分支的完整引用名。
    pub branch: String,

    /// 本地分支指向的提交。
    pub object: String,

    /// 本地分支的配置段，含上游设置。
    pub settings: Vec<BranchSetting>,

    /// 跟踪的远端分支；分支跟踪本地分支或没有上游时为 `None`。
    pub upstream: Option<BranchDeletionUpstream>,
}

/// 删除远端之前记下的内容，撤销删除时据此恢复。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRemovalRecord {
    /// 要删除的远端名。
    pub names: Vec<String>,

    /// 这些远端在仓库配置里的全部项，按配置文件中的顺序。
    pub settings: Vec<ConfigEntry>,

    /// 这些远端的远端跟踪分支指向的对象，以完整引用名为键；符号引用记在 `symbolic_references`。
    pub references: BTreeMap<String, String>,

    /// 远端跟踪分支里的符号引用，如 `refs/remotes/origin/HEAD`，值是它指向的引用名。
    pub symbolic_references: BTreeMap<String, String>,

    /// 跟踪这些远端或推送到这些远端的分支，各分支的配置段整段记下。
    pub branch_settings: Vec<BranchSetting>,

    /// `remote.pushDefault` 是其中一个远端时它的值。
    pub push_default: Option<String>,
}

/// 发布分支之前记下的内容，撤销发布时据此在远端删掉分支，并把本地分支的配置段换回发布前。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchPublication {
    /// 本地分支的短名。
    pub branch: String,

    /// 远端名。
    pub remote: String,

    /// 远端上的分支短名。
    pub destination: String,

    /// 发布的提交；撤销时远端分支必须仍指向它。
    pub commit: String,

    /// 发布时让本地分支跟踪推上去的远端分支。
    pub sets_upstream: bool,

    /// 发布前本地分支的配置段，按配置文件中的顺序。
    pub branch_settings: Vec<BranchSetting>,
}
