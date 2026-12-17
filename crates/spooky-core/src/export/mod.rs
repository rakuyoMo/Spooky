//! 仓库版本导出、归档解包、安全落盘与补丁生成核心模块。

use std::fmt;

use crate::git::{GitError, GitExecutionError};
use crate::ssh::SshError;

pub mod replace;
pub mod service;
pub mod tar_extract;

#[cfg(test)]
mod tests;

pub use replace::{TempSiblingDir, move_or_replace, with_same_volume_replacement};
pub use service::{COVER_LETTER_NAME, RevisionExport, existing_items, patch_name};
pub use tar_extract::extract_tar_safely;

/// 导出版本归档时支持的归档格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    /// ZIP 归档格式。
    Zip,

    /// TAR 归档格式。
    Tar,
}

impl ArchiveFormat {
    /// 返回传给 `git archive --format=...` 的格式标识符。
    pub fn as_git_format(&self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
        }
    }
}

/// 批量导出条目时未能写入目标位置的单个失败记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportFailureItem {
    /// 条目在仓库树中的相对路径。
    pub path: String,

    /// 文件系统或替换阶段返回的失败原因。
    pub reason: String,
}

/// 单个非合并提交对应的补丁生成计划项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchPlanItem {
    /// 提交的完整对象哈希。
    pub commit: String,

    /// 按原始输入顺序分配的 1-based 补丁序号。
    pub number: u32,

    /// 规范化后的补丁文件名（含 `.patch` 后缀）。
    pub file_name: String,
}

/// 为一批提交准备的补丁导出计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchPlan {
    /// 仓库配置的 `format.coverLetter` 是否启用布尔封面信输出。
    pub cover_letter: bool,

    /// 排除合并提交后保留的补丁项，保持原提交顺序与序号。
    pub items: Vec<PatchPlanItem>,
}

/// 版本导出、归档解包与补丁保存过程中的统一错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    /// 查询参数非法（例如空的提交列表、空路径列表或非对象哈希修订）。
    InvalidQuery,

    /// Git 结构化输出损坏或格式不符合预期，附带上下文说明。
    MalformedOutput(String),

    /// 批量导出部分条目失败，其余条目已成功导出。
    PartialExport(Vec<ExportFailureItem>),

    /// 本机文件系统 I/O 或原子替换失败。
    Io(String),

    /// tar 归档损坏、结构非法或触发安全校验拒绝。
    Archive(String),

    /// 操作因协作取消令牌触发而中止。
    Cancelled,

    /// Git 命令执行失败、启动失败或被取消。
    Git(GitError),

    /// 远端 SSH 连接或传输失败。
    Ssh(SshError),
}

impl ExportError {
    /// 判断错误是否源于操作取消（显式取消或底层 Git 命令被取消）。
    pub fn is_cancelled(&self) -> bool {
        match self {
            Self::Cancelled => true,
            Self::Git(error) => error.is_cancelled(),
            _ => false,
        }
    }
}

impl fmt::Display for ExportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output ({context})")
            }

            Self::PartialExport(items) => {
                write!(formatter, "partial export failure ({} items)", items.len())
            }

            Self::Io(message) => write!(formatter, "export I/O error: {message}"),

            Self::Archive(message) => write!(formatter, "archive extraction error: {message}"),

            Self::Cancelled => formatter.write_str("export cancelled"),

            Self::Git(error) => error.fmt(formatter),

            Self::Ssh(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Git(error) => Some(error),
            Self::Ssh(error) => Some(error),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for ExportError {
    fn from(error: GitExecutionError) -> Self {
        match error {
            GitExecutionError::Git(git_error) => Self::Git(git_error),
            GitExecutionError::Ssh(ssh_error) => Self::Ssh(ssh_error),
        }
    }
}

impl From<GitError> for ExportError {
    fn from(error: GitError) -> Self {
        Self::Git(error)
    }
}

impl From<SshError> for ExportError {
    fn from(error: SshError) -> Self {
        Self::Ssh(error)
    }
}
