//! 工作区读写服务、文件操作与工作流控制的统一 FFI 错误类型。

use std::fmt;

use spooky_core::git::GitErrorKind;
use spooky_core::working_copy::{WorkingCopyFileError, WorkingCopyServiceError};

use crate::files::FfiRepositoryFileError;
use crate::git::{FfiGitCommandResult, FfiGitExecutionError};

use super::{FfiStatusParseError, FfiWorkingCopyError};

/// 工作区状态加载、Diff 快照、补丁应用、文件管理与工作流操作的扁平化 FFI 错误。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiWorkingCopyServiceError {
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

    /// `git status --porcelain=v2 -z` 输出解析失败。
    StatusParse {
        /// 底层状态解析错误。
        error: FfiStatusParseError,
    },

    /// 补丁解析、快照失效或选区校验失败。
    WorkingCopy {
        /// 底层工作区 Diff 与补丁错误。
        error: FfiWorkingCopyError,
    },

    /// 补丁要修改的文件已经不是生成补丁时的版本。
    PatchPreimageMismatch {
        /// 前像不匹配的仓库相对路径列表。
        paths: Vec<String>,
    },

    /// 移动的目标位置已经有文件，不覆盖。
    DestinationExists,

    /// 冲突一侧的版本在当前索引中不存在。
    ConflictVersionUnavailable,

    /// 结构化 Git 输出格式不符合预期，附带上下文说明。
    MalformedOutput {
        /// 出错的读取上下文名称。
        context: String,
    },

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

        /// 中断删除的底层 Git 或 SSH 执行错误（若有）。
        execution: Option<FfiGitExecutionError>,

        /// 中断删除的底层文件或废纸篓操作错误（若有）。
        file: Option<FfiRepositoryFileError>,

        /// 既非执行错误也非文件错误时的补充诊断文本。
        diagnostic: Option<String>,
    },
}

impl fmt::Display for FfiWorkingCopyServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Execution { error } => error.fmt(formatter),

            Self::File { error } => error.fmt(formatter),

            Self::StatusParse { error } => error.fmt(formatter),

            Self::WorkingCopy { error } => error.fmt(formatter),

            Self::PatchPreimageMismatch { paths } => {
                write!(formatter, "patch preimage mismatch: {}", paths.join(", "))
            }

            Self::DestinationExists => formatter.write_str("destination already exists"),

            Self::ConflictVersionUnavailable => {
                formatter.write_str("conflict version is unavailable")
            }

            Self::MalformedOutput { context } => {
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
                execution,
                file,
                diagnostic,
            } => {
                let detail = if let Some(err) = execution {
                    err.to_string()
                } else if let Some(err) = file {
                    err.to_string()
                } else if let Some(text) = diagnostic {
                    text.clone()
                } else {
                    "unknown error".to_owned()
                };

                write!(
                    formatter,
                    "file deletion failed (removed={}, removed_all={removed_all}): {detail}",
                    removed.len()
                )
            }
        }
    }
}

impl std::error::Error for FfiWorkingCopyServiceError {}

impl From<WorkingCopyServiceError> for FfiWorkingCopyServiceError {
    fn from(error: WorkingCopyServiceError) -> Self {
        match error {
            WorkingCopyServiceError::Execution(err) => Self::Execution { error: err.into() },

            WorkingCopyServiceError::File(err) => Self::File { error: err.into() },

            WorkingCopyServiceError::StatusParse(err) => Self::StatusParse { error: err.into() },

            WorkingCopyServiceError::WorkingCopy(err) => Self::WorkingCopy { error: err.into() },

            WorkingCopyServiceError::WorkingCopyFile(
                WorkingCopyFileError::PatchPreimageMismatch(paths),
            ) => Self::PatchPreimageMismatch { paths },

            WorkingCopyServiceError::WorkingCopyFile(WorkingCopyFileError::DestinationExists) => {
                Self::DestinationExists
            }

            WorkingCopyServiceError::ConflictVersionUnavailable => Self::ConflictVersionUnavailable,

            WorkingCopyServiceError::MalformedOutput(context) => Self::MalformedOutput { context },

            WorkingCopyServiceError::InvalidQuery => Self::InvalidQuery,

            WorkingCopyServiceError::UndoRepositoryChanged => Self::UndoRepositoryChanged,

            WorkingCopyServiceError::UndoTrashedItemsUnavailable => {
                Self::UndoTrashedItemsUnavailable
            }

            WorkingCopyServiceError::FileDeletion {
                removed,
                removed_all,
                source,
            } => {
                let mut execution = None;
                let mut file = None;
                let mut diagnostic = None;

                match *source {
                    WorkingCopyServiceError::Execution(err) => execution = Some(err.into()),

                    WorkingCopyServiceError::File(err) => file = Some(err.into()),

                    other => diagnostic = Some(other.to_string()),
                }

                Self::FileDeletion {
                    removed,
                    removed_all,
                    execution,
                    file,
                    diagnostic,
                }
            }

            WorkingCopyServiceError::Internal(diagnostic) => Self::Execution {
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

impl From<FfiWorkingCopyError> for FfiWorkingCopyServiceError {
    fn from(error: FfiWorkingCopyError) -> Self {
        Self::WorkingCopy { error }
    }
}
