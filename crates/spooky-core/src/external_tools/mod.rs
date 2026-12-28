//! 外部比较工具、外部合并工具、编辑器临时副本与跨平台私有会话文件缓存。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::path::Path;

use crate::file_views::FileViewsError;
use crate::files::RepositoryFileError;
use crate::foundation::FoundationError;
use crate::git::{GitCommandResult, GitError, GitErrorKind, GitExecutionError};
use crate::runtime::CancelToken;
use crate::ssh::SshError;
use crate::working_copy::WorkingCopyServiceError;

pub mod cache;
pub mod editing;
pub mod files;
pub mod merge;

#[cfg(test)]
mod tests;

pub use cache::RepositoryFileCache;
pub use editing::EditingCopy;
pub use files::{ComparedFile, ExternalToolFiles, FileVersion};
pub use merge::{MergeToolFiles, apply_merge_result, marked_filename, prepare_merge};

/// 外部工具文件准备、编辑器写回与合并结果应用服务错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalToolServiceError {
    /// 仓库工作区原文件自准备副本后已在别处被修改。
    FileChanged,

    /// 冲突缺少可供外部合并工具使用的普通文件版本。
    VersionUnavailable,

    /// 要打开编辑的文件在仓库所在机器上不存在。
    FileNotFound {
        /// 缺失文件的绝对路径。
        path: String,
    },

    /// 查询参数非法（例如非法对象哈希）。
    InvalidQuery,

    /// 仓库文件读写或下载错误。
    File(RepositoryFileError),

    /// 工作区暂存或状态操作错误。
    WorkingCopy(WorkingCopyServiceError),

    /// 文件视图只读查询错误。
    FileView(FileViewsError),

    /// 底层 Git 命令执行或 SSH 传输错误。
    Execution(GitExecutionError),

    /// 本机缓存或临时文件的系统 I/O 错误。
    Io {
        /// 底层系统错误说明。
        message: String,

        /// 关联的本机路径（若有）。
        path: Option<String>,
    },
}

impl fmt::Display for ExternalToolServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileChanged => {
                formatter.write_str("file changed in repository since copy was prepared")
            }

            Self::VersionUnavailable => formatter.write_str("merge tool version is unavailable"),

            Self::FileNotFound { path } => write!(formatter, "file not found: {path}"),

            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::File(error) => error.fmt(formatter),

            Self::WorkingCopy(error) => error.fmt(formatter),

            Self::FileView(error) => error.fmt(formatter),

            Self::Execution(error) => error.fmt(formatter),

            Self::Io {
                message,
                path: Some(path),
            } => write!(formatter, "external tool I/O error at {path}: {message}"),

            Self::Io {
                message,
                path: None,
            } => write!(formatter, "external tool I/O error: {message}"),
        }
    }
}

impl std::error::Error for ExternalToolServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::File(error) => Some(error),
            Self::WorkingCopy(error) => Some(error),
            Self::FileView(error) => Some(error),
            Self::Execution(error) => Some(error),
            _ => None,
        }
    }
}

impl From<RepositoryFileError> for ExternalToolServiceError {
    fn from(error: RepositoryFileError) -> Self {
        Self::File(error)
    }
}

impl From<WorkingCopyServiceError> for ExternalToolServiceError {
    fn from(error: WorkingCopyServiceError) -> Self {
        Self::WorkingCopy(error)
    }
}

impl From<FileViewsError> for ExternalToolServiceError {
    fn from(error: FileViewsError) -> Self {
        Self::FileView(error)
    }
}

impl From<GitExecutionError> for ExternalToolServiceError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<GitError> for ExternalToolServiceError {
    fn from(error: GitError) -> Self {
        Self::Execution(GitExecutionError::Git(error))
    }
}

impl From<SshError> for ExternalToolServiceError {
    fn from(error: SshError) -> Self {
        Self::Execution(GitExecutionError::Ssh(error))
    }
}

impl From<FoundationError> for ExternalToolServiceError {
    fn from(error: FoundationError) -> Self {
        Self::Io {
            message: error.to_string(),
            path: None,
        }
    }
}

/// 创建单层私有目录，Unix 下强制设为 `0o700` 权限，防止其它本地用户读取缓存副本。
pub fn create_private_dir(path: &Path) -> Result<(), ExternalToolServiceError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);

    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        builder.mode(0o700);
    }

    builder.create(path).map_err(|err| io_error(&err, path))?;

    // 创建后显式设权，确保目录权限不受进程 `umask` 影响。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|err| io_error(&err, path))?;
    }

    Ok(())
}

/// 逐级创建缺失目录并确保新建层在 Unix 上具备 `0o700` 权限；已存在祖先目录权限保持不变。
pub fn create_private_dir_all(path: &Path) -> Result<(), ExternalToolServiceError> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }

    let mut missing = Vec::new();
    let mut cursor = Some(path);

    while let Some(dir) = cursor {
        if dir.as_os_str().is_empty() || std::fs::symlink_metadata(dir).is_ok() {
            break;
        }

        missing.push(dir);
        cursor = dir.parent();
    }

    for dir in missing.into_iter().rev() {
        match create_private_dir(dir) {
            Ok(()) => {}

            // 并发创建时若目录已由另一任务建立，视为成功继续向下一层推进。
            Err(ExternalToolServiceError::Io { .. }) if dir.is_dir() => {}

            Err(err) => return Err(err),
        }
    }

    if !path.is_dir() {
        return Err(ExternalToolServiceError::Io {
            message: "path exists and is not a directory".to_owned(),
            path: Some(path.to_string_lossy().into_owned()),
        });
    }

    Ok(())
}

/// 提取安全文件名：只取最后一段，阻止目录遍历段（`""`、`"."`、`".."`）落入本机路径。
pub fn safe_filename(name: &str) -> String {
    #[cfg(windows)]
    let last = name
        .split(['/', '\\'])
        .rfind(|segment| !segment.is_empty())
        .unwrap_or("");

    #[cfg(not(windows))]
    let last = name
        .split('/')
        .rfind(|segment| !segment.is_empty())
        .unwrap_or("");

    if matches!(last, "" | "." | "..") {
        "file".to_owned()
    } else {
        last.to_owned()
    }
}

/// 拼接仓库根路径与仓库内相对路径，按仓库所在平台解释分隔符并拦截路径穿越、绝对前缀与 NUL 字节。
pub fn join_repo_path(
    repo_root: &str,
    relative: &str,
    is_remote: bool,
) -> Result<String, ExternalToolServiceError> {
    join_repo_path_for_platform(repo_root, relative, is_remote, cfg!(windows))
}

/// 按指定仓库所在平台规则拼接仓库根路径与仓库内相对路径。
///
/// 远端仓库及本机 POSIX 仓库仅按 `'/'` 分隔目录分量，保留文件名中的字面 `'\\'` 与冒号；
/// 本机 Windows 仓库同时拒绝 `'/'` 与 `'\\'` 绝对前缀、盘符前缀以及按任一分隔符切出的 `".."` 分量。
pub(crate) fn join_repo_path_for_platform(
    repo_root: &str,
    relative: &str,
    is_remote: bool,
    local_is_windows: bool,
) -> Result<String, ExternalToolServiceError> {
    if relative.is_empty() || relative.as_bytes().contains(&0) {
        return Err(ExternalToolServiceError::InvalidQuery);
    }

    let use_posix_rules = is_remote || !local_is_windows;

    if use_posix_rules {
        if relative.starts_with('/') {
            return Err(ExternalToolServiceError::InvalidQuery);
        }

        let mut clean_segments: Vec<&str> = Vec::new();

        for segment in relative.split('/') {
            if segment.is_empty() || segment == "." {
                continue;
            }

            if segment == ".." {
                return Err(ExternalToolServiceError::InvalidQuery);
            }

            clean_segments.push(segment);
        }

        if clean_segments.is_empty() {
            return Err(ExternalToolServiceError::InvalidQuery);
        }

        let joined = clean_segments.join("/");

        if repo_root.is_empty() || repo_root.ends_with('/') {
            return Ok(format!("{repo_root}{joined}"));
        }

        return Ok(format!("{repo_root}/{joined}"));
    }

    if relative.starts_with('/') || relative.starts_with('\\') {
        return Err(ExternalToolServiceError::InvalidQuery);
    }

    let bytes = relative.as_bytes();

    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ExternalToolServiceError::InvalidQuery);
    }

    let mut clean_segments: Vec<&str> = Vec::new();

    for segment in relative.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }

        if segment == ".." {
            return Err(ExternalToolServiceError::InvalidQuery);
        }

        clean_segments.push(segment);
    }

    if clean_segments.is_empty() {
        return Err(ExternalToolServiceError::InvalidQuery);
    }

    let joined = clean_segments.join("\\");

    if repo_root.is_empty() || repo_root.ends_with('\\') || repo_root.ends_with('/') {
        return Ok(format!("{repo_root}{joined}"));
    }

    Ok(format!("{repo_root}\\{joined}"))
}

/// 将本机文件系统的 `std::io::Error` 封装为携带路径上下文的 `ExternalToolServiceError::Io`。
pub(crate) fn io_error(error: &std::io::Error, path: &Path) -> ExternalToolServiceError {
    ExternalToolServiceError::Io {
        message: error.to_string(),
        path: Some(path.to_string_lossy().into_owned()),
    }
}

/// 记录并发读取子任务结果；首次出错时保留首个错误并立即触发子取消令牌。
pub(crate) fn record_external_tool_outcome<T>(
    joined: Result<Result<T, ExternalToolServiceError>, tokio::task::JoinError>,
    first_error: &mut Option<ExternalToolServiceError>,
    child_cancel: &CancelToken,
) -> Result<T, ExternalToolServiceError> {
    let result = match joined {
        Ok(result) => result,

        Err(error) => Err(ExternalToolServiceError::Execution(GitExecutionError::Git(
            GitError {
                result: GitCommandResult::new(Vec::new(), Vec::new(), Vec::new(), None, false),
                kind: GitErrorKind::ProcessIoFailed,
                diagnostic: Some(format!("external tool task failed: {error}")),
            },
        ))),
    };

    if let Err(ref error) = result {
        if first_error.is_none() {
            *first_error = Some(error.clone());
        }

        child_cancel.cancel();
    }

    result
}
