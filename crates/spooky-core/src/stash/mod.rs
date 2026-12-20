//! 储藏列表解析、工作区储藏保存 / 快照 / 应用 / 删除及自动储藏封装核心模块。

#![allow(clippy::result_large_err)]

use std::fmt;

use crate::git::{GitCommandResult, GitError, GitExecutionError};
use crate::history::{CommitFileChange, HistoryError};
use crate::ssh::SshError;
use crate::working_copy::{WorkingCopyError, WorkingCopyServiceError};

pub mod parsing;
pub mod service;

#[cfg(test)]
mod tests;

pub use parsing::{has_conflicts, has_no_local_changes, parse_stash_list, split_stash_subject};
pub use service::{
    apply, apply_file, changes, drop_stashes, list, reapply_auto_stash, save, snapshot,
    stashing_local_changes,
};

/// 生成要套用的单文件补丁选项：二进制可还原，不使用外部 Diff 与文本转换。
pub const PATCH_OPTIONS: &[&str] = &[
    "--binary",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--full-index",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

/// 储藏列表中的一条记录；序号随列表增减而变化，哈希唯一确定储藏的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashEntry {
    /// `stash@{N}` 中的 N，从 0 开始，取自 Git 的引用日志选择器。
    pub index: usize,

    /// 储藏提交的完整哈希，长度由仓库的哈希算法决定。
    pub id: String,

    /// 储藏提交的父提交：基准提交、暂存区，带未跟踪文件保存时还有第三个。
    pub parents: Vec<String>,

    /// 创建储藏的时间，取提交人 Unix 秒时间戳。
    pub date_unix: i64,

    /// 储藏提交信息的标题行，如 `On main: 说明` 或 `WIP on main: abc1234 标题`。
    pub subject: String,
}

impl StashEntry {
    /// 按序号操作储藏时交给 Git 的引用，格式为 `stash@{N}`。
    pub fn reference(&self) -> String {
        format!("stash@{{{}}}", self.index)
    }

    /// 保存储藏时 HEAD 所在的基准提交哈希。
    pub fn base(&self) -> &str {
        &self.parents[0]
    }

    /// 带未跟踪文件保存时，记录这些文件的第三个父提交哈希。
    pub fn untracked_commit(&self) -> Option<&str> {
        self.parents.get(2).map(String::as_str)
    }

    /// 保存储藏时所在的分支；分离 HEAD 时为 Git 写下的 `(no branch)`，无法识别的标题为 `None`。
    pub fn branch(&self) -> Option<String> {
        split_stash_subject(&self.subject).map(|(branch, _, _)| branch.to_owned())
    }

    /// 用户写下的说明；Git 自动生成的 `WIP on …` 标题没有说明。
    pub fn message(&self) -> Option<String> {
        let Some((_, rest, generated)) = split_stash_subject(&self.subject) else {
            return (!self.subject.is_empty()).then(|| self.subject.clone());
        };

        if generated || rest.is_empty() {
            None
        } else {
            Some(rest.to_owned())
        }
    }
}

/// 储藏详情中的一个文件；已跟踪文件的改动在储藏提交里，未跟踪文件在第三个父提交里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashFileChange {
    /// 读取这个文件补丁时使用的提交哈希。
    pub commit: String,

    /// 文件的变更记录。
    pub file: CommitFileChange,

    /// 文件是否随 “包含未跟踪文件” 一起保存。
    pub is_untracked: bool,
}

/// 储藏操作中 Git 退出码不能表达的失败与统一错误类型；储藏失败时始终保留。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StashError {
    /// 没有可储藏的改动；Git 此时以 0 退出，结果中保留它的原文。
    NoLocalChanges(GitCommandResult),

    /// 列表里的序号已不再指向同一个储藏，可能有终端或其它工具同时改动了储藏列表。
    StashChanged,

    /// 储藏已应用但产生冲突，冲突留在工作区，储藏保留。
    Conflicts(GitCommandResult),

    /// 自动储藏之后原操作失败；本地改动保存在说明为 `stash` 的储藏里。
    OperationFailed {
        /// 自动储藏时写入的说明。
        stash: String,

        /// 中断原操作的原始错误。
        underlying: Box<StashError>,
    },

    /// 自动储藏之后原操作停在待解决的冲突上，储藏没有恢复；本地改动保存在说明为 `stash` 的储藏里。
    OperationConflicts {
        /// 自动储藏时写入的说明。
        stash: String,
    },

    /// 原操作已完成，但恢复自动储藏失败；储藏保留。
    ReapplyFailed {
        /// 自动储藏时写入的说明。
        stash: String,

        /// 恢复储藏失败的原始错误。
        underlying: Box<StashError>,
    },

    /// 选中的文件或补丁无效，无法执行部分储藏或单文件应用。
    InvalidSelection,

    /// 结构化 Git 输出格式不符合预期，附带出错的查询上下文。
    MalformedOutput(String),

    /// Git 命令执行或 SSH 传输层错误。
    Execution(GitExecutionError),

    /// 操作被协作取消。
    Cancelled,

    /// 内部或运行时基础设施错误。
    Internal(String),
}

impl StashError {
    /// 判断错误是否应原样穿透自动储藏包装；取消、SSH 断线及储藏自身专有变体不重复包装。
    pub fn is_auto_stash_passthrough(&self) -> bool {
        match self {
            Self::Cancelled
            | Self::Execution(GitExecutionError::Ssh(_))
            | Self::NoLocalChanges(_)
            | Self::StashChanged
            | Self::Conflicts(_)
            | Self::OperationFailed { .. }
            | Self::OperationConflicts { .. }
            | Self::ReapplyFailed { .. } => true,

            Self::Execution(GitExecutionError::Git(git)) => git.is_cancelled(),

            Self::InvalidSelection | Self::MalformedOutput(_) | Self::Internal(_) => false,
        }
    }
}

impl fmt::Display for StashError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLocalChanges(_) => formatter.write_str("no local changes to save"),

            Self::StashChanged => formatter.write_str("stash list changed"),

            Self::Conflicts(_) => formatter.write_str("stash apply resulted in conflicts"),

            Self::OperationFailed { stash, underlying } => {
                write!(
                    formatter,
                    "operation failed with stash '{stash}': {underlying}"
                )
            }

            Self::OperationConflicts { stash } => {
                write!(
                    formatter,
                    "operation stopped on conflicts with stash '{stash}'"
                )
            }

            Self::ReapplyFailed { stash, underlying } => {
                write!(
                    formatter,
                    "reapply failed for stash '{stash}': {underlying}"
                )
            }

            Self::InvalidSelection => formatter.write_str("invalid selection"),

            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output ({context})")
            }

            Self::Execution(error) => error.fmt(formatter),

            Self::Cancelled => formatter.write_str("cancelled"),

            Self::Internal(message) => write!(formatter, "internal error: {message}"),
        }
    }
}

impl std::error::Error for StashError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::OperationFailed { underlying, .. } | Self::ReapplyFailed { underlying, .. } => {
                Some(underlying.as_ref())
            }

            Self::Execution(error) => Some(error),

            _ => None,
        }
    }
}

impl From<GitExecutionError> for StashError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<GitError> for StashError {
    fn from(error: GitError) -> Self {
        Self::Execution(GitExecutionError::Git(error))
    }
}

impl From<SshError> for StashError {
    fn from(error: SshError) -> Self {
        Self::Execution(GitExecutionError::Ssh(error))
    }
}

impl From<HistoryError> for StashError {
    fn from(error: HistoryError) -> Self {
        match error {
            HistoryError::InvalidQuery => Self::InvalidSelection,

            HistoryError::MalformedOutput(context) => Self::MalformedOutput(context),

            HistoryError::WorkingCopy(WorkingCopyError::InvalidSelection) => Self::InvalidSelection,

            HistoryError::WorkingCopy(other) => Self::Internal(other.to_string()),

            HistoryError::Git(git_error) => Self::Execution(GitExecutionError::Git(git_error)),

            HistoryError::Ssh(ssh_error) => Self::Execution(GitExecutionError::Ssh(ssh_error)),
        }
    }
}

impl From<WorkingCopyServiceError> for StashError {
    fn from(error: WorkingCopyServiceError) -> Self {
        match error {
            WorkingCopyServiceError::Execution(exec_error) => Self::Execution(exec_error),

            WorkingCopyServiceError::MalformedOutput(context) => Self::MalformedOutput(context),

            WorkingCopyServiceError::WorkingCopy(WorkingCopyError::InvalidSelection)
            | WorkingCopyServiceError::InvalidQuery => Self::InvalidSelection,

            other => Self::Internal(other.to_string()),
        }
    }
}
