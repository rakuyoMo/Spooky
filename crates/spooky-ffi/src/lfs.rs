//! Git LFS 指针解析、可用性检测、跟踪规则与对象传输的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use spooky_core::git::{GitErrorKind, GitRunner};
use spooky_core::lfs::{self, DiffLfsPointers, LfsServiceError, LfsStatus};

use crate::files::FfiRepositoryFileError;
use crate::git::{
    FfiGitCommandResult, FfiGitExecutionError, FfiGitOperationSink, FfiGitRunner,
    wrap_operation_sink,
};
use crate::runtime::FfiCancelToken;
use crate::working_copy::FfiLfsPointer;

/// 单个 Diff 补丁块还原出的双侧 Git LFS 指针 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffLfsPointers {
    /// 旧侧指针；新增文件为空侧时为 `None`。
    pub old: Option<FfiLfsPointer>,

    /// 新侧指针；删除文件为空侧时为 `None`。
    pub new: Option<FfiLfsPointer>,
}

impl From<DiffLfsPointers> for FfiDiffLfsPointers {
    fn from(pointers: DiffLfsPointers) -> Self {
        Self {
            old: pointers.old.map(Into::into),
            new: pointers.new.map(Into::into),
        }
    }
}

/// 仓库所在机器上 Git LFS 可用性与启用状态的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiLfsStatus {
    /// `git lfs version` 输出的第一行；找不到 Git LFS 时为 `None`。
    pub version: Option<String>,

    /// 仓库是否启用了 Git LFS。
    pub is_enabled: bool,
}

impl From<LfsStatus> for FfiLfsStatus {
    fn from(status: LfsStatus) -> Self {
        Self {
            version: status.version,
            is_enabled: status.is_enabled,
        }
    }
}

/// Git LFS 服务失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiLfsError {
    /// 仓库所在机器上找不到 Git LFS、无法执行或版本低于最低要求。
    Unavailable {
        /// `git lfs version` 的原始输出与结束状态。
        result: FfiGitCommandResult,
    },

    /// 停止跟踪之后 `.gitattributes` 里仍留着这些规则。
    PatternsRemain {
        /// 仍留存在 `.gitattributes` 中的路径模式。
        patterns: Vec<String>,
    },

    /// 仓库现状已不是执行撤销时预期的状态。
    RepositoryChanged,

    /// 结构化 Git 输出格式不符合预期，附带命令上下文。
    MalformedOutput {
        /// 出错的读取命令或上下文名称。
        command: String,
    },

    /// Git 命令执行或 SSH 传输层错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },

    /// 仓库文件访问错误。
    File {
        /// 底层文件操作错误。
        error: FfiRepositoryFileError,
    },
}

impl fmt::Display for FfiLfsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { .. } => {
                formatter.write_str("Git LFS is unavailable or unsupported")
            }

            Self::PatternsRemain { patterns } => {
                write!(formatter, "LFS patterns remain: {}", patterns.join(", "))
            }

            Self::RepositoryChanged => formatter.write_str("repository changed since action"),

            Self::MalformedOutput { command } => {
                write!(formatter, "malformed output ({command})")
            }

            Self::Execution { error } => error.fmt(formatter),

            Self::File { error } => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FfiLfsError {}

impl From<LfsServiceError> for FfiLfsError {
    fn from(error: LfsServiceError) -> Self {
        match error {
            LfsServiceError::Unavailable(result) => Self::Unavailable {
                result: result.into(),
            },

            LfsServiceError::PatternsRemain(patterns) => Self::PatternsRemain { patterns },

            LfsServiceError::RepositoryChanged => Self::RepositoryChanged,

            LfsServiceError::MalformedOutput(command) => Self::MalformedOutput { command },

            LfsServiceError::Execution(error) => Self::Execution {
                error: error.into(),
            },

            LfsServiceError::File(error) => Self::File {
                error: error.into(),
            },

            LfsServiceError::Internal(diagnostic) => Self::Execution {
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

/// 校验摘要是否为 64 位小写十六进制字符串（`0–9` / `a–f`）。
#[uniffi::export]
pub fn ffi_is_valid_lfs_oid(oid: String) -> bool {
    lfs::is_valid_lfs_oid(&oid)
}

/// 从原始字节解析 Git LFS v1 指针；不合法时返回 `None`。
#[uniffi::export]
pub fn ffi_parse_lfs_pointer(data: Vec<u8>) -> Option<FfiLfsPointer> {
    lfs::parse_lfs_pointer(&data).map(Into::into)
}

/// 从按行拆分的字节序列解析 Git LFS v1 指针；不合法时返回 `None`。
#[uniffi::export]
pub fn ffi_parse_lfs_pointer_lines(lines: Vec<Vec<u8>>) -> Option<FfiLfsPointer> {
    lfs::parse_lfs_pointer_lines(&lines).map(Into::into)
}

/// 从单个非组合 Diff 补丁块中还原旧侧与新侧的 Git LFS 指针；任一非空侧不合法时返回 `None`。
#[uniffi::export]
pub fn ffi_parse_diff_lfs_pointers(
    old_start: i64,
    new_start: i64,
    prefixes: Vec<u8>,
    lines: Vec<Vec<u8>>,
) -> Option<FfiDiffLfsPointers> {
    lfs::parse_diff_lfs_pointers(old_start, new_start, &prefixes, &lines).map(Into::into)
}

/// 判断 `git lfs version` 输出的第一行是否为受支持的 Git LFS 版本。
#[uniffi::export]
pub fn ffi_lfs_is_supported_version(version: String) -> bool {
    lfs::is_supported_version(&version)
}

/// 并发读取 Git LFS 版本与仓库启用状态；找不到 Git LFS 不算失败。
#[uniffi::export]
pub async fn ffi_lfs_status(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiLfsStatus, FfiLfsError> {
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::status(&core, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 判断仓库是否已启用 Git LFS。
#[uniffi::export]
pub async fn ffi_lfs_is_enabled(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<bool, FfiLfsError> {
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::is_enabled(&core, cancel).await.map_err(Into::into)
    })
    .await
}

/// 在仓库本地启用 Git LFS。
#[uniffi::export]
pub async fn ffi_lfs_install(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiLfsError> {
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::install(&core, cancel).await.map_err(Into::into)
    })
    .await
}

/// 判断仓库本地配置文件中是否已登记 LFS 过滤器。
#[uniffi::export]
pub async fn ffi_lfs_is_installed_locally(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<bool, FfiLfsError> {
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::is_installed_locally(&core, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在写事务内撤销仓库本地 Git LFS 安装。
#[uniffi::export]
pub async fn ffi_lfs_undo_install(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiLfsError> {
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::undo_install(&core, cancel).await.map_err(Into::into)
    })
    .await
}

/// 按当前版本的 Git LFS 更新仓库中的 LFS 钩子。
#[uniffi::export]
pub async fn ffi_lfs_update(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiLfsError> {
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::update(&core, cancel).await.map_err(Into::into)
    })
    .await
}

/// 把路径模式写进仓库根目录的 `.gitattributes`。
#[uniffi::export]
pub async fn ffi_lfs_track(
    runner: Arc<FfiGitRunner>,
    patterns: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiLfsError> {
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::track(&core, &patterns, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 按字面文件名把指定文件加入 LFS 跟踪。
#[uniffi::export]
pub async fn ffi_lfs_track_files(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiLfsError> {
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::track_files(&core, &paths, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 从 `.gitattributes` 移除指定路径模式并核对是否有模式残留。
#[uniffi::export]
pub async fn ffi_lfs_untrack(
    runner: Arc<FfiGitRunner>,
    patterns: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiLfsError> {
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::untrack(&core, &patterns, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 从指定远端下载当前检出需要的 LFS 对象，不改动工作区。
#[uniffi::export]
pub async fn ffi_lfs_fetch(
    runner: Arc<FfiGitRunner>,
    remote: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiLfsError> {
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::fetch(&core, &remote, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 从指定远端下载当前检出需要的 LFS 对象，并替换工作区里的指针文件。
#[uniffi::export]
pub async fn ffi_lfs_pull(
    runner: Arc<FfiGitRunner>,
    remote: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiLfsError> {
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::pull(&core, &remote, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 把全部本地分支与标签引用的、远端尚未拥有的 LFS 对象推送到远端。
#[uniffi::export]
pub async fn ffi_lfs_push(
    runner: Arc<FfiGitRunner>,
    remote: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiLfsError> {
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_lfs_task(runner.inner().clone(), move |core| async move {
        lfs::push(&core, &remote, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度 LFS 操作并统一映射任务调度异常。
async fn run_lfs_task<T, F, Fut>(runner: GitRunner, action: F) -> Result<T, FfiLfsError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiLfsError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(LfsServiceError::Internal(format!("lfs task failed: {error}")).into())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spooky_core::git::GitCommandResult;
    use spooky_core::process::ProcessTerminationStatus;

    #[test]
    fn exported_parsers_and_conversions_preserve_all_fields() {
        let oid = "c".repeat(64);
        assert!(ffi_is_valid_lfs_oid(oid.clone()));
        assert!(!ffi_is_valid_lfs_oid("C".repeat(64)));

        let pointer_bytes =
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 256\n")
                .into_bytes();

        let parsed = ffi_parse_lfs_pointer(pointer_bytes).expect("合法指针应解析成功");
        assert_eq!(
            parsed,
            FfiLfsPointer {
                oid: oid.clone(),
                size: 256,
            }
        );

        let lines = vec![
            b"version https://git-lfs.github.com/spec/v1".to_vec(),
            format!("oid sha256:{oid}").into_bytes(),
            b"size 256".to_vec(),
        ];

        assert_eq!(
            ffi_parse_lfs_pointer_lines(lines.clone()),
            Some(parsed.clone())
        );

        let diff_parsed = ffi_parse_diff_lfs_pointers(0, 1, vec![b'+'; 3], lines)
            .expect("新增指针 Diff 应解析成功");
        assert_eq!(diff_parsed.old, None);
        assert_eq!(diff_parsed.new, Some(parsed));

        assert!(ffi_lfs_is_supported_version("git-lfs/2.9.0".to_owned()));
        assert!(!ffi_lfs_is_supported_version("git-lfs/2.8.9".to_owned()));

        let status = FfiLfsStatus::from(LfsStatus {
            version: Some("git-lfs/3.4.0".to_owned()),
            is_enabled: true,
        });
        assert_eq!(status.version.as_deref(), Some("git-lfs/3.4.0"));
        assert!(status.is_enabled);

        let unavailable = FfiLfsError::from(LfsServiceError::Unavailable(GitCommandResult::new(
            vec!["lfs".to_owned(), "version".to_owned()],
            Vec::new(),
            Vec::new(),
            Some(ProcessTerminationStatus::Exited(1)),
            false,
        )));
        assert!(matches!(unavailable, FfiLfsError::Unavailable { .. }));

        assert_eq!(
            FfiLfsError::from(LfsServiceError::PatternsRemain(vec!["*.psd".to_owned()])),
            FfiLfsError::PatternsRemain {
                patterns: vec!["*.psd".to_owned()],
            }
        );
        assert_eq!(
            FfiLfsError::from(LfsServiceError::RepositoryChanged),
            FfiLfsError::RepositoryChanged
        );
        assert_eq!(
            FfiLfsError::from(LfsServiceError::MalformedOutput("lfs filters".to_owned())),
            FfiLfsError::MalformedOutput {
                command: "lfs filters".to_owned(),
            }
        );
    }
}
