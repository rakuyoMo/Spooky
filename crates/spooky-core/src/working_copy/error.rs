//! 工作区读写服务与文件操作统一错误定义。

use std::fmt;

use crate::files::RepositoryFileError;
use crate::git::{GitError, GitExecutionError};
use crate::ssh::SshError;

use super::{StatusParseError, WorkingCopyError};

/// 工作区文件操作在交给 Git 之前就能判断的失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkingCopyFileError {
    /// 补丁要修改的文件已经不是生成补丁时的版本，关联值为这些文件的路径。
    PatchPreimageMismatch(Vec<String>),

    /// 移动的目标位置已经有文件，不覆盖。
    DestinationExists,
}

impl fmt::Display for WorkingCopyFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PatchPreimageMismatch(paths) => {
                write!(formatter, "patch preimage mismatch: {}", paths.join(", "))
            }

            Self::DestinationExists => formatter.write_str("destination already exists"),
        }
    }
}

impl std::error::Error for WorkingCopyFileError {}

/// 工作区状态加载、Diff 快照、补丁应用与文件管理服务错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkingCopyServiceError {
    /// Git 命令执行或 SSH 传输层错误。
    Execution(GitExecutionError),

    /// 仓库文件访问、移动或废纸篓操作错误。
    File(RepositoryFileError),

    /// `git status --porcelain=v2 -z` 输出解析失败。
    StatusParse(StatusParseError),

    /// 补丁解析、快照失效或选区校验失败。
    WorkingCopy(WorkingCopyError),

    /// 补丁前像不匹配或目标文件已存在。
    WorkingCopyFile(WorkingCopyFileError),

    /// 冲突一侧的版本在当前索引中不存在。
    ConflictVersionUnavailable,

    /// 结构化 Git 输出格式不符合预期，附带上下文说明。
    MalformedOutput(String),

    /// 查询参数非法。
    InvalidQuery,

    /// 撤销删除时发现仓库状态或磁盘原位置已变化。
    UndoRepositoryChanged,

    /// 撤销删除时废纸篓中的条目不可用或无法移回。
    UndoTrashedItemsUnavailable,

    /// 删除中途失败：部分或全部条目已从磁盘移走。
    FileDeletion {
        /// 已从磁盘移走的仓库相对路径列表。
        removed: Vec<String>,

        /// 为 `true` 时所有请求项均已从磁盘移走，仅索引移除失败；为 `false` 时失败发生在移走阶段。
        removed_all: bool,

        /// 中断删除的原始错误。
        source: Box<WorkingCopyServiceError>,
    },

    /// 内部或运行时基础设施错误。
    Internal(String),
}

impl fmt::Display for WorkingCopyServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Execution(error) => error.fmt(formatter),

            Self::File(error) => error.fmt(formatter),

            Self::StatusParse(error) => error.fmt(formatter),

            Self::WorkingCopy(error) => error.fmt(formatter),

            Self::WorkingCopyFile(error) => error.fmt(formatter),

            Self::ConflictVersionUnavailable => {
                formatter.write_str("conflict version is unavailable")
            }

            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output ({context})")
            }

            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::UndoRepositoryChanged => formatter.write_str("repository changed since action"),

            Self::UndoTrashedItemsUnavailable => {
                formatter.write_str("trashed items are unavailable")
            }

            Self::FileDeletion {
                removed,
                removed_all,
                source,
            } => write!(
                formatter,
                "file deletion failed (removed={}, removed_all={removed_all}): {source}",
                removed.len()
            ),

            Self::Internal(message) => write!(formatter, "internal error: {message}"),
        }
    }
}

impl std::error::Error for WorkingCopyServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Execution(error) => Some(error),
            Self::File(error) => Some(error),
            Self::StatusParse(error) => Some(error),
            Self::WorkingCopy(error) => Some(error),
            Self::WorkingCopyFile(error) => Some(error),
            Self::FileDeletion { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for WorkingCopyServiceError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<GitError> for WorkingCopyServiceError {
    fn from(error: GitError) -> Self {
        Self::Execution(GitExecutionError::Git(error))
    }
}

impl From<SshError> for WorkingCopyServiceError {
    fn from(error: SshError) -> Self {
        Self::Execution(GitExecutionError::Ssh(error))
    }
}

impl From<RepositoryFileError> for WorkingCopyServiceError {
    fn from(error: RepositoryFileError) -> Self {
        Self::File(error)
    }
}

impl From<StatusParseError> for WorkingCopyServiceError {
    fn from(error: StatusParseError) -> Self {
        Self::StatusParse(error)
    }
}

impl From<WorkingCopyError> for WorkingCopyServiceError {
    fn from(error: WorkingCopyError) -> Self {
        Self::WorkingCopy(error)
    }
}

impl From<WorkingCopyFileError> for WorkingCopyServiceError {
    fn from(error: WorkingCopyFileError) -> Self {
        Self::WorkingCopyFile(error)
    }
}
