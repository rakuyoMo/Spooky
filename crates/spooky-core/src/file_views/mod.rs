//! 文件视图领域核心：路径规则、数据模型与结构化 Git 输出解析。

use std::fmt;

use crate::git::{GitError, GitExecutionError};
use crate::ssh::SshError;

pub mod blame;
pub mod path_rules;
pub mod service;
pub mod types;

#[cfg(test)]
mod tests;

pub use blame::{BlameCommit, BlameGroup, FileBlame, parse_file_blame};
pub use path_rules::{
    FILE_PATH_OPTIONS, STORED_PATH_OPTIONS, directory_contains_path, file_pathspecs,
    needs_file_change_scope,
};
pub use service::RepositoryFileViews;
pub use types::{
    FileContributor, FileHistoryFilter, FileHistoryFilterScope, RepositoryContributors, TreeEntry,
    parse_file_contributors, parse_repository_contributors, parse_tree_entries,
};

/// 文件视图查询与结构化输出解析的错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileViewsError {
    /// 查询参数非法，无法对应到有效对象、路径或分页范围。
    InvalidQuery,

    /// 结构化 Git 输出损坏或错位，附带出错的查询上下文。
    MalformedOutput(String),

    /// Git 命令执行失败、启动失败或被协作取消。
    Git(GitError),

    /// 远端 SSH 传输或连接错误。
    Ssh(SshError),
}

impl fmt::Display for FileViewsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output ({context})")
            }

            Self::Git(error) => error.fmt(formatter),

            Self::Ssh(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FileViewsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidQuery | Self::MalformedOutput(_) => None,
            Self::Git(error) => Some(error),
            Self::Ssh(error) => Some(error),
        }
    }
}

impl From<GitExecutionError> for FileViewsError {
    fn from(error: GitExecutionError) -> Self {
        match error {
            GitExecutionError::Git(git_error) => Self::Git(git_error),
            GitExecutionError::Ssh(ssh_error) => Self::Ssh(ssh_error),
        }
    }
}

impl From<GitError> for FileViewsError {
    fn from(error: GitError) -> Self {
        Self::Git(error)
    }
}

impl From<SshError> for FileViewsError {
    fn from(error: SshError) -> Self {
        Self::Ssh(error)
    }
}
