//! 主机级操作（路径规范化、目录浏览、状态检查、仓库扫描、初始化与克隆）的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use spooky_core::git::GitOperationEvent;
use spooky_core::host::{
    self, CloneOperationSink, CloneOptions, CloneProgress, CloneProgressPhase, HostDirectoryEntry,
    HostOperationError, HostPathStatus, HostScanSink, SvnCloneLayout,
};

use crate::git::{FfiGitCommandResult, FfiGitExecutionError, FfiGitOperationEvent, FfiGitRunner};
use crate::runtime::FfiCancelToken;
use crate::ssh::FfiSshConnection;
use crate::svn::FfiSvnFailure;

/// 主机目录浏览中的单个子目录条目 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostDirectoryEntry {
    /// 目录名称。
    pub name: String,

    /// 目标机器上的绝对路径。
    pub path: String,

    /// 当前登录用户能否打开并列出该目录。
    pub is_readable: bool,

    /// 目录中是否包含 `.git`，即已是 Git 工作区。
    pub is_repository: bool,
}

impl From<HostDirectoryEntry> for FfiHostDirectoryEntry {
    fn from(entry: HostDirectoryEntry) -> Self {
        Self {
            name: entry.name,
            path: entry.path,
            is_readable: entry.is_readable,
            is_repository: entry.is_repository,
        }
    }
}

/// 主机路径存在性与权限快照的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostPathStatus {
    /// 路径是否存在；符号链接按指向目标判断。
    pub exists: bool,

    /// 路径是否为目录。
    pub is_directory: bool,

    /// 目录能否打开列出，或文件能否读取。
    pub is_readable: bool,

    /// 当前登录用户能否在该路径下写入。
    pub is_writable: bool,

    /// 是否为空目录（除 `.` 与 `..` 外没有任何条目）。
    pub is_empty: bool,

    /// 目录中是否包含 `.git`，即已是 Git 工作区。
    pub is_repository: bool,
}

impl From<HostPathStatus> for FfiHostPathStatus {
    fn from(status: HostPathStatus) -> Self {
        Self {
            exists: status.exists,
            is_directory: status.is_directory,
            is_readable: status.is_readable,
            is_writable: status.is_writable,
            is_empty: status.is_empty,
            is_repository: status.is_repository,
        }
    }
}

/// 克隆实时进度阶段的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiCloneProgressPhase {
    /// 远端列举要发送的对象。
    Enumerating,

    /// 远端清点对象。
    Counting,

    /// 远端压缩对象。
    Compressing,

    /// 接收对象数据包。
    Receiving,

    /// 解析增量链。
    Resolving,

    /// 检出文件到工作区（`Updating files`）。
    CheckingOut,

    /// Git LFS 下载并替换大文件内容。
    Filtering,

    /// `git-svn` 已导入的最新 SVN 修订号。
    SvnRevision,
}

impl From<CloneProgressPhase> for FfiCloneProgressPhase {
    fn from(phase: CloneProgressPhase) -> Self {
        match phase {
            CloneProgressPhase::Enumerating => Self::Enumerating,
            CloneProgressPhase::Counting => Self::Counting,
            CloneProgressPhase::Compressing => Self::Compressing,
            CloneProgressPhase::Receiving => Self::Receiving,
            CloneProgressPhase::Resolving => Self::Resolving,
            CloneProgressPhase::CheckingOut => Self::CheckingOut,
            CloneProgressPhase::Filtering => Self::Filtering,
            CloneProgressPhase::SvnRevision => Self::SvnRevision,
        }
    }
}

/// 克隆实时进度快照的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiCloneProgress {
    /// 当前阶段。
    pub phase: FfiCloneProgressPhase,

    /// 阶段内百分比（`0–100`）；仅报数量的阶段为 `None`。
    pub percent: Option<u32>,

    /// 当前已完成的对象数或修订号。
    pub completed: u64,

    /// 阶段对象总数；仅报数量的阶段为 `None`。
    pub total: Option<u64>,
}

impl From<CloneProgress> for FfiCloneProgress {
    fn from(progress: CloneProgress) -> Self {
        Self {
            phase: progress.phase.into(),
            percent: progress.percent,
            completed: progress.completed,
            total: progress.total,
        }
    }
}

/// 仓库克隆行为可选控制项的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiCloneOptions {
    /// 是否同时克隆并检出全部子模块。
    pub recurse_submodules: bool,

    /// 是否要求目标机器已安装并启用 Git LFS 过滤器。
    pub lfs: bool,
}

impl From<FfiCloneOptions> for CloneOptions {
    fn from(options: FfiCloneOptions) -> Self {
        Self {
            recurse_submodules: options.recurse_submodules,
            lfs: options.lfs,
        }
    }
}

/// `git-svn` 克隆仓库目录布局的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSvnCloneLayout {
    /// 单一路径导入。
    Single,

    /// 标准 `trunk` / `branches` / `tags` 布局。
    Standard,

    /// 自定义主干、分支与标签相对路径。
    Custom {
        /// 主干路径。
        trunk: String,

        /// 分支目录路径。
        branches: String,

        /// 标签目录路径。
        tags: String,
    },
}

impl From<FfiSvnCloneLayout> for SvnCloneLayout {
    fn from(layout: FfiSvnCloneLayout) -> Self {
        match layout {
            FfiSvnCloneLayout::Single => Self::Single,
            FfiSvnCloneLayout::Standard => Self::Standard,
            FfiSvnCloneLayout::Custom {
                trunk,
                branches,
                tags,
            } => Self::Custom {
                trunk,
                branches,
                tags,
            },
        }
    }
}

/// 主机级操作失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiHostOperationError {
    /// 目标路径不是合法的绝对路径，或包含 NUL 字节。
    AbsolutePathRequired,

    /// 目标目录不存在。
    MissingDirectory {
        /// 关联的命令执行结果（若有）。
        result: Option<FfiGitCommandResult>,
    },

    /// 路径已存在，但不是目录。
    NotDirectory {
        /// 关联的命令执行结果（若有）。
        result: Option<FfiGitCommandResult>,
    },

    /// 当前用户没有读取或搜索该目录的权限。
    PermissionDenied {
        /// 关联的命令执行结果（若有）。
        result: Option<FfiGitCommandResult>,
    },

    /// 系统隐私保护拒绝访问该目录（`Operation not permitted`）。
    DiskAccessDenied {
        /// 关联的命令执行结果（若有）。
        result: Option<FfiGitCommandResult>,
    },

    /// 克隆启用了 Git LFS，但目标机器上未安装或未配置 LFS 过滤器。
    LfsUnavailable {
        /// `git lfs version` 或过滤器检查命令的结果。
        result: FfiGitCommandResult,
    },

    /// 提供的远端仓库地址格式不合法或包含受限控制字符。
    InvalidUrl {
        /// 已脱敏密码的地址文本。
        url: String,
    },

    /// 主机检查脚本的输出格式不符合预期。
    MalformedOutput {
        /// 出错的读取上下文名称。
        context: String,
    },

    /// `git-svn` 克隆失败原因。
    Svn {
        /// 底层 SVN 失败原因。
        failure: FfiSvnFailure,
    },

    /// 底层 Git 执行或 SSH 传输层错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },

    /// 本机文件系统 I/O 错误。
    Io {
        /// 底层系统错误说明。
        message: String,

        /// 出错时关联的路径（若有）。
        path: Option<String>,
    },
}

impl fmt::Display for FfiHostOperationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AbsolutePathRequired => formatter.write_str("absolute path is required"),

            Self::MissingDirectory { .. } => formatter.write_str("directory does not exist"),

            Self::NotDirectory { .. } => formatter.write_str("path is not a directory"),

            Self::PermissionDenied { .. } => formatter.write_str("permission denied"),

            Self::DiskAccessDenied { .. } => formatter.write_str("disk access denied"),

            Self::LfsUnavailable { .. } => {
                formatter.write_str("Git LFS is unavailable or not installed")
            }

            Self::InvalidUrl { url } => write!(formatter, "invalid URL: {url}"),

            Self::MalformedOutput { context } => write!(formatter, "malformed output ({context})"),

            Self::Svn { failure } => failure.fmt(formatter),

            Self::Execution { error } => error.fmt(formatter),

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

impl std::error::Error for FfiHostOperationError {}

impl From<HostOperationError> for FfiHostOperationError {
    fn from(error: HostOperationError) -> Self {
        match error {
            HostOperationError::AbsolutePathRequired => Self::AbsolutePathRequired,

            HostOperationError::MissingDirectory(result) => Self::MissingDirectory {
                result: result.map(Into::into),
            },

            HostOperationError::NotDirectory(result) => Self::NotDirectory {
                result: result.map(Into::into),
            },

            HostOperationError::PermissionDenied(result) => Self::PermissionDenied {
                result: result.map(Into::into),
            },

            HostOperationError::DiskAccessDenied(result) => Self::DiskAccessDenied {
                result: result.map(Into::into),
            },

            HostOperationError::LfsUnavailable(result) => Self::LfsUnavailable {
                result: result.into(),
            },

            HostOperationError::InvalidUrl(url) => Self::InvalidUrl { url },

            HostOperationError::MalformedOutput(context) => Self::MalformedOutput { context },

            HostOperationError::Svn(failure) => Self::Svn {
                failure: failure.into(),
            },

            HostOperationError::Execution(error) => Self::Execution {
                error: error.into(),
            },

            HostOperationError::Io { message, path } => Self::Io { message, path },
        }
    }
}

/// 宿主侧实现的仓库扫描结果流式接收端回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiHostScanSink: Send + Sync {
    /// 每发现一个 Git 仓库根路径时接收回调通知。
    fn on_repository(&self, path: String);
}

/// 宿主侧实现的克隆操作事件与进度接收端回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiCloneOperationSink: Send + Sync {
    /// 接收底层 Git 生命周期与流式输出事件。
    fn on_event(&self, event: FfiGitOperationEvent);

    /// 接收从流式输出解析出的最新克隆进度。
    fn on_progress(&self, progress: FfiCloneProgress);
}

/// 从仓库地址提取默认目标目录名。
#[uniffi::export]
pub fn host_clone_directory_name_for_url(url: String) -> Option<String> {
    host::directory_name_for_url(&url)
}

/// 在本机列出指定目录下的全部子目录。
#[uniffi::export]
pub async fn host_list_local(
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiHostDirectoryEntry>, FfiHostOperationError> {
    let cancel = cancel_token.inner();

    run_host_task(move || async move {
        let entries = host::list_local(&path, cancel).await?;
        Ok(entries
            .into_iter()
            .map(FfiHostDirectoryEntry::from)
            .collect::<Vec<_>>())
    })
    .await
}

/// 在远端主机列出指定目录下的全部子目录。
#[uniffi::export]
pub async fn host_list_remote(
    connection: Arc<FfiSshConnection>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiHostDirectoryEntry>, FfiHostOperationError> {
    let conn = connection.inner();
    let cancel = cancel_token.inner();

    run_host_task(move || async move {
        let entries = host::list_remote(&conn, &path, cancel).await?;
        Ok(entries
            .into_iter()
            .map(FfiHostDirectoryEntry::from)
            .collect::<Vec<_>>())
    })
    .await
}

/// 检查本机路径的存在性与权限。
#[uniffi::export]
pub async fn host_status_local(
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiHostPathStatus, FfiHostOperationError> {
    let cancel = cancel_token.inner();

    run_host_task(move || async move { host::status_local(&path, cancel).await }).await
}

/// 在远端主机检查路径的存在性与权限。
#[uniffi::export]
pub async fn host_status_remote(
    connection: Arc<FfiSshConnection>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiHostPathStatus, FfiHostOperationError> {
    let conn = connection.inner();
    let cancel = cancel_token.inner();

    run_host_task(move || async move { host::status_remote(&conn, &path, cancel).await }).await
}

/// 在本机流式扫描指定目录下的 Git 仓库。
#[uniffi::export]
pub async fn host_scan_local(
    path: String,
    sink: Box<dyn FfiHostScanSink>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiHostOperationError> {
    let core_sink: Arc<dyn HostScanSink> = Arc::new(FfiHostScanSinkAdapter { inner: sink });
    let cancel = cancel_token.inner();

    run_host_task(move || async move { host::scan_local(&path, core_sink, cancel).await }).await
}

/// 在远端主机流式扫描指定目录下的 Git 仓库。
#[uniffi::export]
pub async fn host_scan_remote(
    connection: Arc<FfiSshConnection>,
    path: String,
    sink: Box<dyn FfiHostScanSink>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiHostOperationError> {
    let conn = connection.inner();
    let core_sink: Arc<dyn HostScanSink> = Arc::new(FfiHostScanSinkAdapter { inner: sink });
    let cancel = cancel_token.inner();

    run_host_task(move || async move { host::scan_remote(&conn, &path, core_sink, cancel).await })
        .await
}

/// 在本机目标路径初始化空 Git 仓库。
#[uniffi::export]
pub async fn host_initialize_local(
    runner: Arc<FfiGitRunner>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<String, FfiHostOperationError> {
    let core_runner = runner.inner().clone();
    let cancel = cancel_token.inner();

    run_host_task(move || async move { host::initialize_local(&core_runner, &path, cancel).await })
        .await
}

/// 在远端主机目标路径初始化空 Git 仓库。
#[uniffi::export]
pub async fn host_initialize_remote(
    connection: Arc<FfiSshConnection>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<String, FfiHostOperationError> {
    let conn = connection.inner();
    let cancel = cancel_token.inner();

    run_host_task(move || async move { host::initialize_remote(&conn, &path, cancel).await }).await
}

/// 在本机目标路径上级目录检查克隆源地址连接与认证。
#[uniffi::export]
pub async fn host_check_clone_connection_local(
    runner: Arc<FfiGitRunner>,
    url: String,
    destination_path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiHostOperationError> {
    let core_runner = runner.inner().clone();
    let cancel = cancel_token.inner();

    run_host_task(move || async move {
        host::check_connection_local(&core_runner, &url, &destination_path, cancel).await
    })
    .await
}

/// 在远端主机目标路径上级目录检查克隆源地址连接与认证。
#[uniffi::export]
pub async fn host_check_clone_connection_remote(
    connection: Arc<FfiSshConnection>,
    url: String,
    destination_path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiHostOperationError> {
    let conn = connection.inner();
    let cancel = cancel_token.inner();

    run_host_task(move || async move {
        host::check_connection_remote(&conn, &url, &destination_path, cancel).await
    })
    .await
}

/// 在本机克隆 Git 或 SVN 仓库。
#[uniffi::export]
pub async fn host_clone_local(
    runner: Arc<FfiGitRunner>,
    url: String,
    destination_path: String,
    options: FfiCloneOptions,
    svn_layout: Option<FfiSvnCloneLayout>,
    sink: Option<Box<dyn FfiCloneOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiGitCommandResult, FfiHostOperationError> {
    let core_runner = runner.inner().clone();
    let core_options: CloneOptions = options.into();
    let core_layout: Option<SvnCloneLayout> = svn_layout.map(Into::into);
    let core_sink = wrap_clone_sink(sink);
    let cancel = cancel_token.inner();

    run_host_task(move || async move {
        host::clone_local(
            &core_runner,
            &url,
            &destination_path,
            &core_options,
            core_layout.as_ref(),
            core_sink,
            cancel,
        )
        .await
    })
    .await
}

/// 在远端主机克隆 Git 仓库。
#[uniffi::export]
pub async fn host_clone_remote(
    connection: Arc<FfiSshConnection>,
    url: String,
    destination_path: String,
    options: FfiCloneOptions,
    svn_layout: Option<FfiSvnCloneLayout>,
    sink: Option<Box<dyn FfiCloneOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiGitCommandResult, FfiHostOperationError> {
    let conn = connection.inner();
    let core_options: CloneOptions = options.into();
    let core_layout: Option<SvnCloneLayout> = svn_layout.map(Into::into);
    let core_sink = wrap_clone_sink(sink);
    let cancel = cancel_token.inner();

    run_host_task(move || async move {
        host::clone_remote(
            &conn,
            &url,
            &destination_path,
            &core_options,
            core_layout.as_ref(),
            core_sink,
            cancel,
        )
        .await
    })
    .await
}

/// 将 `FfiHostScanSink` 回调接口适配为 `spooky_core::host::HostScanSink`。
struct FfiHostScanSinkAdapter {
    /// 宿主侧提供的扫描结果接收端实现。
    inner: Box<dyn FfiHostScanSink>,
}

impl HostScanSink for FfiHostScanSinkAdapter {
    fn on_repository(&self, path: String) {
        self.inner.on_repository(path);
    }
}

/// 将 `FfiCloneOperationSink` 回调接口适配为 `spooky_core::host::CloneOperationSink`。
struct FfiCloneOperationSinkAdapter {
    /// 宿主侧提供的克隆事件与进度接收端实现。
    inner: Box<dyn FfiCloneOperationSink>,
}

impl CloneOperationSink for FfiCloneOperationSinkAdapter {
    fn on_event(&self, event: GitOperationEvent) {
        self.inner.on_event(event.into());
    }

    fn on_progress(&self, progress: CloneProgress) {
        self.inner.on_progress(progress.into());
    }
}

/// 将可选的 FFI 克隆接收端包装为线程安全核心 trait 对象。
fn wrap_clone_sink(
    sink: Option<Box<dyn FfiCloneOperationSink>>,
) -> Option<Arc<dyn CloneOperationSink>> {
    sink.map(|inner| {
        Arc::new(FfiCloneOperationSinkAdapter { inner }) as Arc<dyn CloneOperationSink>
    })
}

/// 在共享 Tokio 运行时上调度主机操作并统一映射任务异常与返回结果。
async fn run_host_task<T, R, F, Fut>(action: F) -> Result<R, FfiHostOperationError>
where
    T: Send + 'static,
    R: From<T> + Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, HostOperationError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action().await.map(Into::into).map_err(Into::into) })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostOperationError::Io {
                message: format!("host task failed: {error}"),
                path: None,
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spooky_core::git::GitCommandResult;
    use spooky_core::process::ProcessTerminationStatus;
    use spooky_core::svn::SvnFailure;

    #[test]
    fn ffi_host_conversions_and_pure_helpers_preserve_all_fields() {
        assert_eq!(
            host_clone_directory_name_for_url("git@github.com:rakuyoMo/Spooky.git".to_owned()),
            Some("Spooky".to_owned())
        );

        let progress = FfiCloneProgress::from(CloneProgress {
            phase: CloneProgressPhase::Receiving,
            percent: Some(45),
            completed: 555,
            total: Some(1234),
        });
        assert_eq!(progress.phase, FfiCloneProgressPhase::Receiving);
        assert_eq!(progress.percent, Some(45));

        let err = FfiHostOperationError::from(HostOperationError::Svn(SvnFailure::Destination));
        assert_eq!(
            err,
            FfiHostOperationError::Svn {
                failure: FfiSvnFailure::Destination,
            }
        );

        let lfs_err =
            FfiHostOperationError::from(HostOperationError::LfsUnavailable(GitCommandResult::new(
                vec!["lfs".to_owned(), "version".to_owned()],
                Vec::new(),
                Vec::new(),
                Some(ProcessTerminationStatus::Exited(1)),
                false,
            )));
        assert!(matches!(
            lfs_err,
            FfiHostOperationError::LfsUnavailable { .. }
        ));
    }
}
