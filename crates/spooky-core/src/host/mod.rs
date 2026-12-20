//! 跨平台主机级操作模块：路径规范化、目录浏览与检查、仓库扫描、仓库初始化与克隆。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::io;
use std::path::Path;

use crate::git::{GitCommandResult, GitError, GitExecutionError, classify_git_error};
use crate::ssh::{SshError, SshOperationError};
use crate::svn::SvnFailure;

pub mod clone;
pub mod creation;
pub mod directories;
pub mod progress;
pub mod scan;

#[cfg(test)]
mod tests;

pub use clone::{
    CloneOperationSink, CloneOptions, SvnCloneLayout, check_connection_local,
    check_connection_remote, clone_arguments, clone_local, clone_remote, directory_name_for_url,
};
pub use creation::{initialize_local, initialize_remote};
pub use directories::{
    HostDirectoryEntry, HostPathStatus, list_local, list_remote, parse_directory_list,
    parse_path_status, status_local, status_remote,
};
pub use progress::{CloneProgress, CloneProgressParser, CloneProgressPhase};
pub use scan::{HostScanSink, ScanCollector, scan_local, scan_remote};

/// 仓库尚未打开或位于主机作用域时的操作失败原因，保留原始命令输出以便诊断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostOperationError {
    /// 目标路径不是合法的绝对路径，或包含 NUL 字节。
    AbsolutePathRequired,

    /// 目标目录不存在。
    MissingDirectory(Option<GitCommandResult>),

    /// 路径已存在，但不是目录。
    NotDirectory(Option<GitCommandResult>),

    /// 当前用户没有读取或搜索该目录的权限。
    PermissionDenied(Option<GitCommandResult>),

    /// 系统隐私保护拒绝访问该目录（`Operation not permitted`）。
    DiskAccessDenied(Option<GitCommandResult>),

    /// 克隆启用了 Git LFS，但目标机器上未安装或未配置 LFS 过滤器。
    LfsUnavailable(GitCommandResult),

    /// 提供的远端仓库地址格式不合法或包含受限控制字符。
    InvalidUrl(String),

    /// 主机检查脚本的输出格式不符合预期。
    MalformedOutput(String),

    /// `git-svn` 克隆失败原因。
    Svn(SvnFailure),

    /// 底层 Git 执行或 SSH 传输层错误。
    Execution(GitExecutionError),

    /// 本机文件系统 I/O 错误。
    Io {
        /// 底层系统错误说明。
        message: String,

        /// 出错时关联的路径（若有）。
        path: Option<String>,
    },
}

impl fmt::Display for HostOperationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AbsolutePathRequired => formatter.write_str("absolute path is required"),

            Self::MissingDirectory(_) => formatter.write_str("directory does not exist"),

            Self::NotDirectory(_) => formatter.write_str("path is not a directory"),

            Self::PermissionDenied(_) => formatter.write_str("permission denied"),

            Self::DiskAccessDenied(_) => formatter.write_str("disk access denied"),

            Self::LfsUnavailable(_) => {
                formatter.write_str("Git LFS is unavailable or not installed")
            }

            Self::InvalidUrl(url) => write!(formatter, "invalid URL: {url}"),

            Self::MalformedOutput(context) => write!(formatter, "malformed output ({context})"),

            Self::Svn(failure) => failure.fmt(formatter),

            Self::Execution(error) => error.fmt(formatter),

            Self::Io {
                message,
                path: Some(path),
            } => write!(formatter, "host I/O error at {path}: {message}"),

            Self::Io {
                message,
                path: None,
            } => write!(formatter, "host I/O error: {message}"),
        }
    }
}

impl std::error::Error for HostOperationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Svn(failure) => Some(failure),
            Self::Execution(error) => Some(error),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for HostOperationError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<SvnFailure> for HostOperationError {
    fn from(failure: SvnFailure) -> Self {
        Self::Svn(failure)
    }
}

impl From<SshError> for HostOperationError {
    fn from(error: SshError) -> Self {
        Self::Execution(GitExecutionError::Ssh(error))
    }
}

/// 校验并规范化主机路径：禁止含 `\0` 字节，按本机平台或远端 POSIX 规则剥离末尾多余斜杠。
pub fn normalize_host_path(path: &str, is_remote: bool) -> Result<String, HostOperationError> {
    if path.as_bytes().contains(&0) {
        return Err(HostOperationError::AbsolutePathRequired);
    }

    if is_remote {
        return normalize_posix_path(path);
    }

    #[cfg(unix)]
    {
        normalize_posix_path(path)
    }

    #[cfg(windows)]
    {
        normalize_windows_path(path)
    }
}

/// 计算主机路径的父目录；路径本身已是根目录时回退原路径。
pub fn parent_path(path: &str, is_remote: bool) -> String {
    if is_remote {
        return match path.rfind('/') {
            Some(0) => "/".to_owned(),
            Some(index) => path[..index].to_owned(),
            None => path.to_owned(),
        };
    }

    Path::new(path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}

/// 将目录路径与子项名称拼接为主机绝对路径，避免根目录处出现双斜杠。
pub fn join_host_path(dir: &str, name: &str, is_remote: bool) -> String {
    if is_remote {
        return join_posix_path(dir, name);
    }

    #[cfg(unix)]
    {
        join_posix_path(dir, name)
    }

    #[cfg(windows)]
    {
        join_windows_path(dir, name)
    }
}

/// 将本机文件系统 I/O 错误分类为语义化的 `HostOperationError`。
pub fn classify_local_io_error(error: &io::Error, path: &str) -> HostOperationError {
    if error.kind() == io::ErrorKind::NotFound {
        return HostOperationError::MissingDirectory(None);
    }

    #[cfg(unix)]
    {
        if let Some(raw) = error.raw_os_error() {
            if raw == libc::ENOTDIR {
                return HostOperationError::NotDirectory(None);
            }

            if raw == libc::EPERM {
                return HostOperationError::DiskAccessDenied(None);
            }

            if raw == libc::EACCES {
                return HostOperationError::PermissionDenied(None);
            }
        }
    }

    if error.kind() == io::ErrorKind::PermissionDenied {
        return HostOperationError::PermissionDenied(None);
    }

    HostOperationError::Io {
        message: error.to_string(),
        path: Some(path.to_owned()),
    }
}

/// 按远端目录检查脚本的约定退出码将 `SshOperationError` 分类为 `HostOperationError`。
pub fn classify_remote_script_error(error: SshOperationError) -> HostOperationError {
    match error {
        SshOperationError::CommandFailed(remote) if !remote.is_cancelled => {
            match remote.exit_code() {
                Some(2) => HostOperationError::MissingDirectory(Some(remote.into())),

                Some(3) => {
                    let stderr = String::from_utf8_lossy(&remote.stderr);

                    if stderr.contains("Operation not permitted") {
                        HostOperationError::DiskAccessDenied(Some(remote.into()))
                    } else {
                        HostOperationError::PermissionDenied(Some(remote.into()))
                    }
                }

                Some(4) => HostOperationError::NotDirectory(Some(remote.into())),

                _ => {
                    let result: GitCommandResult = remote.into();
                    let kind = classify_git_error(&result);

                    HostOperationError::Execution(GitExecutionError::Git(GitError {
                        result,
                        kind,
                        diagnostic: None,
                    }))
                }
            }
        }

        other => HostOperationError::Execution(GitExecutionError::from_ssh_operation_error(other)),
    }
}

/// 确保本机目标目录存在：已存在且为目录返回 `Ok(false)`，不存在则递归创建并返回 `Ok(true)`。
pub fn prepare_local_directory(path: &str) -> Result<bool, HostOperationError> {
    match std::fs::metadata(path) {
        Ok(meta) => {
            if meta.is_dir() {
                Ok(false)
            } else {
                Err(HostOperationError::NotDirectory(None))
            }
        }

        Err(err) if err.kind() == io::ErrorKind::NotFound => std::fs::create_dir_all(path)
            .map(|()| true)
            .map_err(|create_err| classify_local_io_error(&create_err, path)),

        Err(err) => Err(classify_local_io_error(&err, path)),
    }
}

/// 构造代表主机操作被协作取消的 `HostOperationError`。
pub(crate) fn cancelled_host_error(operation: &str) -> HostOperationError {
    HostOperationError::Execution(GitExecutionError::Git(GitError::cancelled(&[
        operation.to_owned()
    ])))
}

/// 校验并规范化 POSIX 绝对路径：必须以 `'/'` 开头，去掉末尾多余 `'/'` 并保留根目录 `"/"`。
fn normalize_posix_path(path: &str) -> Result<String, HostOperationError> {
    if !path.starts_with('/') {
        return Err(HostOperationError::AbsolutePathRequired);
    }

    let mut trimmed = path;

    while trimmed.len() > 1 && trimmed.ends_with('/') {
        trimmed = &trimmed[..trimmed.len() - 1];
    }

    Ok(trimmed.to_owned())
}

/// 校验并规范化 Windows 绝对盘符路径或 UNC 路径，保留盘符根如 `C:\`。
#[cfg(any(windows, test))]
fn normalize_windows_path(path: &str) -> Result<String, HostOperationError> {
    let bytes = path.as_bytes();

    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        let mut trimmed = path;

        while trimmed.len() > 3 && (trimmed.ends_with('\\') || trimmed.ends_with('/')) {
            trimmed = &trimmed[..trimmed.len() - 1];
        }

        return Ok(trimmed.to_owned());
    }

    if let Some(after) = path.strip_prefix(r"\\")
        && let Some((server, after_server)) = after.split_once('\\')
    {
        let share = after_server.split(['\\', '/']).next().unwrap_or("");

        if !server.is_empty() && !server.contains('/') && !share.is_empty() {
            let min_len = 2 + server.len() + 1 + share.len();
            let mut trimmed = path;

            while trimmed.len() > min_len && (trimmed.ends_with('\\') || trimmed.ends_with('/')) {
                trimmed = &trimmed[..trimmed.len() - 1];
            }

            return Ok(trimmed.to_owned());
        }
    }

    if let Some(after) = path.strip_prefix("//")
        && let Some((server, after_server)) = after.split_once('/')
    {
        let share = after_server.split(['/', '\\']).next().unwrap_or("");

        if !server.is_empty() && !server.contains('\\') && !share.is_empty() {
            let min_len = 2 + server.len() + 1 + share.len();
            let mut trimmed = path;

            while trimmed.len() > min_len && (trimmed.ends_with('/') || trimmed.ends_with('\\')) {
                trimmed = &trimmed[..trimmed.len() - 1];
            }

            return Ok(trimmed.to_owned());
        }
    }

    Err(HostOperationError::AbsolutePathRequired)
}

/// 拼接 POSIX 目录路径与子项名称，避免根目录处出现双斜杠。
fn join_posix_path(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// 拼接 Windows 目录路径与子项名称，避免盘符根目录处出现双斜杠。
#[cfg(any(windows, test))]
fn join_windows_path(dir: &str, name: &str) -> String {
    if dir.ends_with('\\') || dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!(r"{dir}\{name}")
    }
}
