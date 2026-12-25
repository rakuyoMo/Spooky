//! 仓库提交历史查询、筛选、提交详情、引用日志与签名校验核心模块。

use std::fmt;

use crate::file_views::FileViewsError;
use crate::git::{GitError, GitExecutionError};
use crate::ssh::SshError;
use crate::working_copy::WorkingCopyError;

pub mod commit;
pub mod graph;
pub mod query;
pub mod reflog;
pub mod regex_validator;
pub mod service;
pub mod signature;

#[cfg(test)]
mod tests;

pub use commit::{
    CommitDiffRaw, CommitFileChange, HISTORY_COMMIT_FORMAT, HISTORY_RECORD_STRIDE, HistoryCommit,
    HistoryCommitIndex, HistoryPage, HistoryPageRaw, MergeDiffMode, build_commit_diff,
    encode_history_records, parse_commit_file_changes, parse_history_commits,
    parse_history_commits_indexed,
};
pub use graph::{CommitGraph, CommitGraphRow, CommitGraphSegment, encode_graph_rows_packed};
pub use query::{
    HistoryOrder, HistoryPatternType, HistoryQuerySpec, patterns_compile, resolve_pattern_type,
    resolve_query,
};
pub use reflog::{
    REFLOG_FORMAT, REFLOG_RECORD_STRIDE, ReflogCategory, ReflogEntry, ReflogEntryIndex, ReflogPage,
    ReflogPageRaw, RepositoryReflog, encode_reflog_records, parse_reflog_entries,
    parse_reflog_entries_indexed,
};
pub use regex_validator::accepts_posix_regex;
pub use service::{RepositoryHistory, RevisionComparison};
pub use signature::{
    COMMIT_SIGNATURE_FORMAT, CommitObject, CommitSignature, SignatureStatus, has_signature_header,
    parse_commit_objects, parse_commit_signatures, parse_tag_verification,
    verify_commit_signatures, verify_tag_signature,
};

/// 未指定偏好时的默认 Diff 上下文行数。
pub const DEFAULT_CONTEXT_LINES: i32 = 7;

/// 按单次补丁计算的大 Diff 默认阈值，单位为 kB（按 1000 字节换算）。
pub const DEFAULT_WARNING_KILOBYTES: usize = 20_000;

/// 显示整个文件时的上下文行数：改动前后 10 万行以内的内容都会显示。
pub const ENTIRE_FILE_CONTEXT: i32 = 100_000;

/// 历史查询、结构化输出解析、补丁读取与签名校验的统一错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    /// 查询参数非法，无法对应到有效对象、引用或有界分页范围。
    InvalidQuery,

    /// 结构化 Git 输出损坏或错位，附带出错的查询上下文。
    MalformedOutput(String),

    /// 补丁解析失败。
    WorkingCopy(WorkingCopyError),

    /// Git 命令执行失败、启动失败或被协作取消。
    Git(GitError),

    /// 远端 SSH 传输、连接或回调部署错误。
    Ssh(SshError),
}

impl fmt::Display for HistoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output ({context})")
            }

            Self::WorkingCopy(error) => error.fmt(formatter),

            Self::Git(error) => error.fmt(formatter),

            Self::Ssh(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for HistoryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidQuery | Self::MalformedOutput(_) => None,
            Self::WorkingCopy(error) => Some(error),
            Self::Git(error) => Some(error),
            Self::Ssh(error) => Some(error),
        }
    }
}

impl From<GitExecutionError> for HistoryError {
    fn from(error: GitExecutionError) -> Self {
        match error {
            GitExecutionError::Git(git_error) => Self::Git(git_error),
            GitExecutionError::Ssh(ssh_error) => Self::Ssh(ssh_error),
        }
    }
}

impl From<GitError> for HistoryError {
    fn from(error: GitError) -> Self {
        Self::Git(error)
    }
}

impl From<SshError> for HistoryError {
    fn from(error: SshError) -> Self {
        Self::Ssh(error)
    }
}

impl From<FileViewsError> for HistoryError {
    fn from(error: FileViewsError) -> Self {
        match error {
            FileViewsError::InvalidQuery => Self::InvalidQuery,
            FileViewsError::MalformedOutput(context) => Self::MalformedOutput(context),
            FileViewsError::Git(git_error) => Self::Git(git_error),
            FileViewsError::Ssh(ssh_error) => Self::Ssh(ssh_error),
        }
    }
}

impl From<WorkingCopyError> for HistoryError {
    fn from(error: WorkingCopyError) -> Self {
        Self::WorkingCopy(error)
    }
}

/// Diff 的显示选项：上下文行数、显示整个文件与忽略空白，工作区与历史共用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffOptions {
    /// 改动前后保留的上下文行数；不足 1 行按 1 行处理。
    pub context_lines: i32,

    /// 显示整个文件，此时忽略 `context_lines`。
    pub shows_entire_file: bool,

    /// 忽略所有空白差异。
    pub ignores_whitespace: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            context_lines: DEFAULT_CONTEXT_LINES,
            shows_entire_file: false,
            ignores_whitespace: false,
        }
    }
}

impl DiffOptions {
    /// 传给 `git show` 或 `git diff` 的上下文与空白参数。
    pub fn arguments(&self) -> Vec<String> {
        let context = if self.shows_entire_file {
            ENTIRE_FILE_CONTEXT
        } else {
            self.context_lines.max(1)
        };

        let mut args = vec![format!("--unified={context}")];

        if self.ignores_whitespace {
            args.push("--ignore-all-space".to_owned());
        }

        args
    }
}
