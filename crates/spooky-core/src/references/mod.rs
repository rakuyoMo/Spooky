//! 分支、标签、远端与工作树的 Git 业务操作及结构化读取。

#![allow(clippy::result_large_err)]

use std::fmt;

use crate::files::RepositoryFileError;
use crate::git::{GitCommandResult, GitError, GitExecutionError};
use crate::ssh::SshError;

pub mod branches;
pub mod comparison;
pub mod metadata;
pub mod names;
pub mod remotes;
pub mod snapshot;
pub mod tags;
pub mod worktrees;

use names::ReferenceNameProblem;
use worktrees::WorktreeRepairProblem;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod management_tests;

/// 引用操作中可供调用方识别的失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferenceError {
    /// 引用或查询参数不符合操作的要求。
    InvalidQuery,

    /// Git 输出不符合预期，附带读取上下文。
    MalformedOutput(String),

    /// Git 命令失败，保留原始结果与分类。
    Git(GitError),

    /// 远端 SSH 传输失败。
    Ssh(SshError),

    /// 文件读取或检查失败。
    File(RepositoryFileError),

    /// 运行时基础设施失败。
    Internal(String),

    /// 分支、标签或远端名不合法。
    InvalidName {
        /// 用户输入的短名。
        name: String,

        /// 分支名不合法的细分类别。
        problem: Option<ReferenceNameProblem>,

        /// Git 拒绝分支名时的命令结果。
        output: Option<GitCommandResult>,
    },

    /// refspec 不符合 Git 规则。
    InvalidRefspec(String),

    /// 远端地址无法作为安全的 Git 参数使用。
    InvalidUrl(String),

    /// 分支有上游尚未包含的提交。
    Diverged {
        /// 目标分支短名。
        branch: String,

        /// 上游完整引用名。
        upstream: String,
    },

    /// 当前分支需要随工作区更新。
    CurrentBranch(String),

    /// 远端已有同名分支。
    RemoteBranchExists {
        /// 已存在的分支短名。
        name: String,

        /// Git 远端名。
        remote: String,
    },

    /// 普通删除被 Git 的未合并保护拒绝。
    UnmergedBranches(Vec<String>, GitError),

    /// 分支在另一个工作树里检出。
    CheckedOutInWorktree {
        /// 分支短名。
        name: String,

        /// 另一个工作树所在机器上的路径。
        path: String,
    },

    /// 上游已设好，之后的检出失败。
    TrackingCheckoutFailed {
        /// 分支短名。
        name: String,

        /// 已设好的上游完整引用名。
        upstream: String,

        /// 检出失败的原始 Git 结果。
        error: GitError,
    },

    /// 选中的目录不能用于修复工作树。
    WorktreeRepair(WorktreeRepairProblem),
}

impl fmt::Display for ReferenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidQuery => formatter.write_str("invalid reference query"),
            Self::MalformedOutput(context) => write!(formatter, "malformed output ({context})"),
            Self::Git(error)
            | Self::UnmergedBranches(_, error)
            | Self::TrackingCheckoutFailed { error, .. } => error.fmt(formatter),
            Self::Ssh(error) => error.fmt(formatter),
            Self::File(error) => error.fmt(formatter),
            Self::Internal(diagnostic) => formatter.write_str(diagnostic),
            Self::InvalidName { .. } => formatter.write_str("invalid reference name"),
            Self::InvalidRefspec(_) => formatter.write_str("invalid refspec"),
            Self::InvalidUrl(_) => formatter.write_str("invalid remote URL"),
            Self::Diverged { .. } => formatter.write_str("branch diverged from upstream"),
            Self::CurrentBranch(_) => {
                formatter.write_str("branch is checked out in the current worktree")
            }
            Self::RemoteBranchExists { .. } => formatter.write_str("remote branch exists"),
            Self::CheckedOutInWorktree { .. } => {
                formatter.write_str("branch is checked out in another worktree")
            }
            Self::WorktreeRepair(_) => {
                formatter.write_str("cannot repair worktree at the selected location")
            }
        }
    }
}

impl std::error::Error for ReferenceError {}

impl From<GitExecutionError> for ReferenceError {
    fn from(error: GitExecutionError) -> Self {
        match error {
            GitExecutionError::Git(error) => Self::Git(error),
            GitExecutionError::Ssh(error) => Self::Ssh(error),
        }
    }
}

impl From<RepositoryFileError> for ReferenceError {
    fn from(error: RepositoryFileError) -> Self {
        Self::File(error)
    }
}

/// 转成执行器使用的参数列表，动态值与固定选项都按原样传递。
pub(super) fn args<const N: usize>(values: [&str; N]) -> Vec<String> {
    values.into_iter().map(str::to_owned).collect()
}
