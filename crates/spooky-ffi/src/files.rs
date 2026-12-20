//! 跨平台仓库文件读写与路径检查服务的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use spooky_core::files::{
    FileSnapshotEntry, LocalTrashPort, PathInspection, RepositoryFileError, RepositoryFiles,
    RepositoryTrashResult,
};
use spooky_core::git::{GitError, GitExecutionError, GitRunner, TrashedItem};
use spooky_core::ssh::SshError;

use crate::git::{
    FfiGitCommandResult, FfiGitErrorKind, FfiGitRunner, FfiTrashedItem, format_git_error,
};
use crate::runtime::FfiCancelToken;
use crate::ssh::{FfiRemoteCommandResult, FfiSshErrorKind, format_ssh_error};

/// 批量检查路径存在性或可执行位时的检查模式 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPathInspection {
    /// 跟随符号链接检查目标是否存在。
    Exists,

    /// 不跟随符号链接检查目录项自身是否存在。
    DirectoryEntry,

    /// 检查路径是否为可执行的普通文件（Git 钩子）。
    Hook,
}

impl From<FfiPathInspection> for PathInspection {
    fn from(mode: FfiPathInspection) -> Self {
        match mode {
            FfiPathInspection::Exists => Self::Exists,
            FfiPathInspection::DirectoryEntry => Self::DirectoryEntry,
            FfiPathInspection::Hook => Self::Hook,
        }
    }
}

/// 把整个仓库目录移进废纸篓结果的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiRepositoryTrashResult {
    /// 已移进废纸篓。
    Moved,

    /// 目录已不存在，跳过。
    Missing,

    /// 是家目录、它的上级目录，或是卷、挂载点的顶层，没有移动。
    Protected,
}

impl From<RepositoryTrashResult> for FfiRepositoryTrashResult {
    fn from(result: RepositoryTrashResult) -> Self {
        match result {
            RepositoryTrashResult::Moved => Self::Moved,
            RepositoryTrashResult::Missing => Self::Missing,
            RepositoryTrashResult::Protected => Self::Protected,
        }
    }
}

/// 宿主侧实现的本机废纸篓访问端口回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiLocalTrashPort: Send + Sync {
    /// 把本机文件或目录移进废纸篓，返回与输入路径一一对应的转移记录。
    fn move_to_trash(
        &self,
        paths: Vec<String>,
    ) -> Result<Vec<FfiTrashedItem>, FfiRepositoryFileError>;

    /// 把废纸篓中的项移回原处；缺少的上级目录由宿主实现一并建出。
    fn put_back(&self, items: Vec<FfiTrashedItem>) -> Result<(), FfiRepositoryFileError>;
}

/// 批量文件读取快照返回的单条文件记录 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiFileSnapshotEntry {
    /// 文件在工作区所在机器上的路径。
    pub path: String,

    /// 读取到的文件原始字节内容。
    pub data: Vec<u8>,

    /// 相对 `UNIX_EPOCH` 的修改时间戳（秒）；未请求或不可得时为 `None`。
    pub modified_unix_secs: Option<f64>,
}

impl From<FileSnapshotEntry> for FfiFileSnapshotEntry {
    fn from(entry: FileSnapshotEntry) -> Self {
        Self {
            path: entry.path,
            data: entry.data,
            modified_unix_secs: entry.modified_unix_secs,
        }
    }
}

/// 仓库文件访问失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiRepositoryFileError {
    /// 路径包含不受支持的换行或空字符。
    UnsupportedPath,

    /// 文件内容超出最大读取字节上限。
    TooLarge,

    /// 远端或当前环境没有可用的废纸篓。
    TrashUnavailable,

    /// 要从废纸篓恢复的条目位置不明、已移出或原位置被占用。
    TrashedItemsUnavailable,

    /// 移动文件时目标路径已经存在。
    DestinationExists,

    /// 源文件或目标路径不存在。
    NotFound {
        /// 不存在的路径。
        path: String,
    },

    /// 本机文件系统 I/O 失败。
    Io {
        /// 底层系统错误说明。
        message: String,

        /// 出错时关联的路径（若有）。
        path: Option<String>,
    },

    /// 底层 Git 命令执行失败。
    Git {
        /// 本次调用已取得的结果。
        result: FfiGitCommandResult,

        /// 分类后的错误类别。
        kind: FfiGitErrorKind,

        /// 进程基础设施诊断文本。
        diagnostic: Option<String>,
    },

    /// 底层 SSH 传输通道错误。
    Ssh {
        /// 错误分类。
        kind: FfiSshErrorKind,

        /// 关联的命令执行结果（若有）。
        result: Option<FfiRemoteCommandResult>,

        /// 不含敏感路径或输出的基础设施诊断信息。
        diagnostic: Option<String>,
    },
}

impl fmt::Display for FfiRepositoryFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPath => formatter.write_str("unsupported file path"),
            Self::TooLarge => formatter.write_str("file exceeds maximum read size"),
            Self::TrashUnavailable => formatter.write_str("trash is unavailable"),
            Self::TrashedItemsUnavailable => formatter.write_str("trashed items are unavailable"),
            Self::DestinationExists => formatter.write_str("destination path already exists"),
            Self::NotFound { path } => write!(formatter, "file not found: {path}"),

            Self::Io {
                message,
                path: Some(path),
            } => write!(formatter, "file I/O error at {path}: {message}"),

            Self::Io {
                message,
                path: None,
            } => write!(formatter, "file I/O error: {message}"),

            Self::Git {
                result,
                kind,
                diagnostic,
            } => format_git_error(formatter, result, *kind, diagnostic.as_deref()),

            Self::Ssh {
                kind, diagnostic, ..
            } => format_ssh_error(formatter, *kind, diagnostic.as_deref()),
        }
    }
}

impl std::error::Error for FfiRepositoryFileError {}

impl From<RepositoryFileError> for FfiRepositoryFileError {
    fn from(error: RepositoryFileError) -> Self {
        match error {
            RepositoryFileError::UnsupportedPath => Self::UnsupportedPath,
            RepositoryFileError::TooLarge => Self::TooLarge,
            RepositoryFileError::TrashUnavailable => Self::TrashUnavailable,
            RepositoryFileError::TrashedItemsUnavailable => Self::TrashedItemsUnavailable,
            RepositoryFileError::DestinationExists => Self::DestinationExists,
            RepositoryFileError::NotFound { path } => Self::NotFound { path },
            RepositoryFileError::Io { message, path } => Self::Io { message, path },

            RepositoryFileError::Execution(GitExecutionError::Git(err)) => Self::Git {
                result: err.result.into(),
                kind: err.kind.into(),
                diagnostic: err.diagnostic,
            },

            RepositoryFileError::Execution(GitExecutionError::Ssh(err)) => Self::Ssh {
                kind: err.kind.into(),
                result: err.result.map(Into::into),
                diagnostic: err.diagnostic,
            },
        }
    }
}

impl From<FfiRepositoryFileError> for RepositoryFileError {
    fn from(error: FfiRepositoryFileError) -> Self {
        match error {
            FfiRepositoryFileError::UnsupportedPath => Self::UnsupportedPath,
            FfiRepositoryFileError::TooLarge => Self::TooLarge,
            FfiRepositoryFileError::TrashUnavailable => Self::TrashUnavailable,
            FfiRepositoryFileError::TrashedItemsUnavailable => Self::TrashedItemsUnavailable,
            FfiRepositoryFileError::DestinationExists => Self::DestinationExists,
            FfiRepositoryFileError::NotFound { path } => Self::NotFound { path },
            FfiRepositoryFileError::Io { message, path } => Self::Io { message, path },

            FfiRepositoryFileError::Git {
                result,
                kind,
                diagnostic,
            } => Self::Execution(GitExecutionError::Git(GitError {
                result: result.into(),
                kind: kind.into(),
                diagnostic,
            })),

            FfiRepositoryFileError::Ssh {
                kind,
                result,
                diagnostic,
            } => Self::Execution(GitExecutionError::Ssh(SshError::from_parts(
                kind.into(),
                result.map(Into::into),
                diagnostic,
            ))),
        }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for FfiRepositoryFileError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Io {
            message: error.reason,
            path: None,
        }
    }
}

/// 批量读取多个绝对路径的原始内容；缺失的文件跳过，其它权限或传输错误返回失败。
#[uniffi::export]
pub async fn repository_files_read(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiFileSnapshotEntry>, FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        let entries = files.read(&paths, cancel).await?;

        Ok(entries
            .into_iter()
            .map(|(path, data)| FfiFileSnapshotEntry {
                path,
                data,
                modified_unix_secs: None,
            })
            .collect())
    })
    .await
}

/// 批量读取多个绝对路径的内容与修改时间；缺失的文件跳过，超限返回 `TooLarge`。
#[uniffi::export]
pub async fn repository_files_read_with_dates(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiFileSnapshotEntry>, FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        files
            .read_with_modification_dates(&paths, cancel)
            .await
            .map(|entries| entries.into_iter().map(Into::into).collect())
    })
    .await
}

/// 在仓库写事务锁内写入或覆盖文件内容；本机沿用已有文件权限，远端原子替换。
#[uniffi::export]
pub async fn repository_files_write(
    runner: Arc<FfiGitRunner>,
    path: String,
    data: Vec<u8>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        files.write(&path, &data, cancel).await
    })
    .await
}

/// 将工作区所在机器上的文件复制到本机 `destination_path`，目标已存在时返回错误。
#[uniffi::export]
pub async fn repository_files_download(
    runner: Arc<FfiGitRunner>,
    path: String,
    destination_path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        files
            .download(&path, Path::new(&destination_path), cancel)
            .await
    })
    .await
}

/// 永久删除指定路径列表；空列表直接返回成功。
#[uniffi::export]
pub async fn repository_files_remove(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        files.remove(&paths, cancel).await
    })
    .await
}

/// 在仓库写事务锁内移动或重命名文件或目录；目标已存在时返回 `DestinationExists`。
#[uniffi::export]
pub async fn repository_files_move(
    runner: Arc<FfiGitRunner>,
    path: String,
    destination: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        files.move_file(&path, &destination, cancel).await
    })
    .await
}

/// 递归创建目录，各级目录已存在时同样返回成功。
#[uniffi::export]
pub async fn repository_files_create_directory(
    runner: Arc<FfiGitRunner>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        files.create_directory(&path, cancel).await
    })
    .await
}

/// 递归删除指定文件或目录树；目标不存在时视为空操作直接返回成功。
#[uniffi::export]
pub async fn repository_files_remove_tree(
    runner: Arc<FfiGitRunner>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        files.remove_tree(&path, cancel).await
    })
    .await
}

/// 按指定检查模式批量判断路径状态；空列表短路返回空数组。
#[uniffi::export]
pub async fn repository_files_inspect(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    checking: FfiPathInspection,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<bool>, FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        files.inspect(&paths, checking.into(), cancel).await
    })
    .await
}

/// 规范化路径：远端执行纯 POSIX 点分量消解，本机解析最长已存在祖先的符号链接后清理剩余分量。
#[uniffi::export]
pub fn repository_files_normalized(runner: Arc<FfiGitRunner>, path: String) -> String {
    RepositoryFiles::new(runner.inner().clone()).normalized(&path)
}

/// 把文件或目录移进工作区所在机器的废纸篓，并记进当前写操作的 `TrashLog`。
#[uniffi::export]
pub async fn repository_files_move_to_trash(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiTrashedItem>, FfiRepositoryFileError> {
    let cancel = cancel_token.inner();

    run_file_task(runner.inner().clone(), move |files| async move {
        files
            .move_to_trash(&paths, &cancel)
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
    })
    .await
}

/// 把废纸篓里的项移回原处，缺少的上级目录一并建出；任何一项位置不明时返回 `TrashedItemsUnavailable`。
#[uniffi::export]
pub async fn repository_files_put_back(
    runner: Arc<FfiGitRunner>,
    items: Vec<FfiTrashedItem>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRepositoryFileError> {
    let cancel = cancel_token.inner();
    let core_items: Vec<TrashedItem> = items.into_iter().map(Into::into).collect();

    run_file_task(runner.inner().clone(), move |files| async move {
        files.put_back(&core_items, &cancel).await
    })
    .await
}

/// 将 `FfiLocalTrashPort` 回调接口适配为 `spooky_core::files::LocalTrashPort`。
pub(crate) struct FfiLocalTrashPortAdapter {
    /// 宿主侧提供的本机废纸篓回调实现。
    inner: Box<dyn FfiLocalTrashPort>,
}

impl FfiLocalTrashPortAdapter {
    /// 使用宿主侧废纸篓端口实现构造适配器实例。
    pub(crate) fn new(inner: Box<dyn FfiLocalTrashPort>) -> Self {
        Self { inner }
    }
}

impl LocalTrashPort for FfiLocalTrashPortAdapter {
    fn move_to_trash(&self, paths: &[String]) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        self.inner
            .move_to_trash(paths.to_vec())
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    }

    fn put_back(&self, items: &[TrashedItem]) -> Result<(), RepositoryFileError> {
        let ffi_items = items.iter().cloned().map(Into::into).collect();

        self.inner.put_back(ffi_items).map_err(Into::into)
    }
}

/// 在共享 Tokio 运行时上执行仓库文件任务并统一映射调度异常。
async fn run_file_task<T, F, Fut>(runner: GitRunner, action: F) -> Result<T, FfiRepositoryFileError>
where
    T: Send + 'static,
    F: FnOnce(RepositoryFiles) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, RepositoryFileError>> + Send + 'static,
{
    let files = RepositoryFiles::new(runner);

    spooky_core::runtime::spawn(async move { action(files).await.map_err(Into::into) })
        .await
        .unwrap_or_else(|error| {
            Err(FfiRepositoryFileError::Io {
                message: format!("repository files task failed: {error}"),
                path: None,
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::FfiGitRuntime;
    use crate::process::FfiProcessEnvironment;
    use spooky_core::git::{GitCommandResult, GitError, GitErrorKind};
    use spooky_core::process::ProcessTerminationStatus;
    use spooky_core::ssh::{SshError, SshErrorKind};

    #[test]
    fn error_and_snapshot_conversions_preserve_all_variants() {
        let cases = [
            (
                RepositoryFileError::UnsupportedPath,
                FfiRepositoryFileError::UnsupportedPath,
                "unsupported file path",
            ),
            (
                RepositoryFileError::TooLarge,
                FfiRepositoryFileError::TooLarge,
                "file exceeds maximum read size",
            ),
            (
                RepositoryFileError::TrashUnavailable,
                FfiRepositoryFileError::TrashUnavailable,
                "trash is unavailable",
            ),
            (
                RepositoryFileError::TrashedItemsUnavailable,
                FfiRepositoryFileError::TrashedItemsUnavailable,
                "trashed items are unavailable",
            ),
            (
                RepositoryFileError::DestinationExists,
                FfiRepositoryFileError::DestinationExists,
                "destination path already exists",
            ),
            (
                RepositoryFileError::NotFound {
                    path: "/repo/missing.txt".to_owned(),
                },
                FfiRepositoryFileError::NotFound {
                    path: "/repo/missing.txt".to_owned(),
                },
                "file not found: /repo/missing.txt",
            ),
            (
                RepositoryFileError::Io {
                    message: "permission denied".to_owned(),
                    path: Some("/repo/secret.txt".to_owned()),
                },
                FfiRepositoryFileError::Io {
                    message: "permission denied".to_owned(),
                    path: Some("/repo/secret.txt".to_owned()),
                },
                "file I/O error at /repo/secret.txt: permission denied",
            ),
        ];

        for (core_err, expected_ffi, expected_msg) in cases {
            let converted = FfiRepositoryFileError::from(core_err);
            assert_eq!(converted, expected_ffi);
            assert_eq!(converted.to_string(), expected_msg);
        }

        let git_err = RepositoryFileError::Execution(GitExecutionError::Git(GitError {
            result: GitCommandResult::new(
                vec!["status".to_owned()],
                Vec::new(),
                Vec::new(),
                Some(ProcessTerminationStatus::Exited(1)),
                false,
            ),
            kind: GitErrorKind::CommandFailed,
            diagnostic: None,
        }));
        let ffi_git_err = FfiRepositoryFileError::from(git_err.clone());
        assert_eq!(ffi_git_err.to_string(), git_err.to_string());

        let ssh_err = RepositoryFileError::Execution(GitExecutionError::Ssh(
            SshError::with_diagnostic(SshErrorKind::Unavailable, "channel closed"),
        ));
        let ffi_ssh_err = FfiRepositoryFileError::from(ssh_err.clone());
        assert_eq!(ffi_ssh_err.to_string(), ssh_err.to_string());

        let snapshot = FileSnapshotEntry {
            path: "/repo/a.txt".to_owned(),
            data: b"hello".to_vec(),
            modified_unix_secs: Some(1_700_000_000.5),
        };
        let ffi_snapshot = FfiFileSnapshotEntry::from(snapshot);
        assert_eq!(ffi_snapshot.path, "/repo/a.txt");
        assert_eq!(ffi_snapshot.data, b"hello");
        assert_eq!(ffi_snapshot.modified_unix_secs, Some(1_700_000_000.5));

        assert_eq!(
            PathInspection::from(FfiPathInspection::Exists),
            PathInspection::Exists
        );
        assert_eq!(
            PathInspection::from(FfiPathInspection::DirectoryEntry),
            PathInspection::DirectoryEntry
        );
        assert_eq!(
            PathInspection::from(FfiPathInspection::Hook),
            PathInspection::Hook
        );
    }

    #[tokio::test]
    async fn repository_files_ffi_round_trip_on_temp_directory() {
        let dir = std::env::temp_dir().join(format!("spooky-ffi-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let runtime = FfiGitRuntime::new();
        let runner = runtime.new_local_runner(
            dir.to_string_lossy().into_owned(),
            FfiProcessEnvironment {
                inherit_current: true,
                overrides: Vec::new(),
            },
            None,
        );
        let cancel = FfiCancelToken::new();

        let file_path = dir.join("note.txt").to_string_lossy().into_owned();
        repository_files_write(
            Arc::clone(&runner),
            file_path.clone(),
            b"content".to_vec(),
            Arc::clone(&cancel),
        )
        .await
        .expect("write file");

        let read_entries = repository_files_read(
            Arc::clone(&runner),
            vec![file_path.clone()],
            Arc::clone(&cancel),
        )
        .await
        .expect("read file");
        assert_eq!(read_entries.len(), 1);
        assert_eq!(read_entries[0].data, b"content");
        assert_eq!(read_entries[0].modified_unix_secs, None);

        let dated_entries = repository_files_read_with_dates(
            Arc::clone(&runner),
            vec![file_path.clone()],
            Arc::clone(&cancel),
        )
        .await
        .expect("read with dates");
        assert!(dated_entries[0].modified_unix_secs.is_some());

        let inspected = repository_files_inspect(
            Arc::clone(&runner),
            vec![file_path.clone()],
            FfiPathInspection::Exists,
            Arc::clone(&cancel),
        )
        .await
        .expect("inspect file");
        assert_eq!(inspected, vec![true]);

        let normalized = repository_files_normalized(
            Arc::clone(&runner),
            dir.join("sub/../note.txt").to_string_lossy().into_owned(),
        );
        assert!(normalized.ends_with("note.txt"));

        repository_files_remove_tree(
            Arc::clone(&runner),
            dir.to_string_lossy().into_owned(),
            cancel,
        )
        .await
        .expect("cleanup temp dir");
    }

    /// 内存桩实现的 `FfiLocalTrashPort`，用于验证 FFI 废纸篓回调往返。
    struct StubFfiLocalTrashPort;

    impl FfiLocalTrashPort for StubFfiLocalTrashPort {
        fn move_to_trash(
            &self,
            paths: Vec<String>,
        ) -> Result<Vec<FfiTrashedItem>, FfiRepositoryFileError> {
            Ok(paths
                .into_iter()
                .map(|path| FfiTrashedItem {
                    location: Some(format!("/Trash{path}")),
                    path,
                })
                .collect())
        }

        fn put_back(&self, items: Vec<FfiTrashedItem>) -> Result<(), FfiRepositoryFileError> {
            if items.iter().any(|item| item.location.is_none()) {
                return Err(FfiRepositoryFileError::TrashedItemsUnavailable);
            }

            Ok(())
        }
    }

    #[tokio::test]
    async fn repository_files_trash_ffi_delegates_to_local_port_and_converts_results() {
        assert_eq!(
            FfiRepositoryTrashResult::from(RepositoryTrashResult::Moved),
            FfiRepositoryTrashResult::Moved
        );
        assert_eq!(
            FfiRepositoryTrashResult::from(RepositoryTrashResult::Missing),
            FfiRepositoryTrashResult::Missing
        );
        assert_eq!(
            FfiRepositoryTrashResult::from(RepositoryTrashResult::Protected),
            FfiRepositoryTrashResult::Protected
        );

        let runtime = FfiGitRuntime::new();
        runtime.set_local_trash_port(Some(Box::new(StubFfiLocalTrashPort)));

        let trash_log = crate::git::FfiTrashLog::new();
        let runner = runtime
            .new_local_runner(
                "/tmp/repo".to_owned(),
                FfiProcessEnvironment {
                    inherit_current: true,
                    overrides: Vec::new(),
                },
                None,
            )
            .recording(Some(Arc::clone(&trash_log)), None);
        let cancel = FfiCancelToken::new();

        let moved = repository_files_move_to_trash(
            Arc::clone(&runner),
            vec!["/tmp/repo/a.txt".to_owned()],
            Arc::clone(&cancel),
        )
        .await
        .expect("ffi move_to_trash");

        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].location.as_deref(), Some("/Trash/tmp/repo/a.txt"));
        assert_eq!(trash_log.items(), moved);

        repository_files_put_back(Arc::clone(&runner), moved, cancel)
            .await
            .expect("ffi put_back");
    }
}
