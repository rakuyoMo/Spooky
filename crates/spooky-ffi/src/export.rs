//! 仓库版本归档、整树导出、条目导出与补丁生成服务的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use spooky_core::export::{
    ArchiveFormat, ExportError, ExportFailureItem, PatchPlan, PatchPlanItem, RevisionExport,
    existing_items, patch_name,
};
use spooky_core::git::GitRunner;

use crate::git::{FfiGitCommandResult, FfiGitErrorKind, FfiGitRunner, format_git_error};
use crate::runtime::FfiCancelToken;
use crate::ssh::{FfiRemoteCommandResult, FfiSshErrorKind, format_ssh_error};

/// 导出版本归档时支持的归档格式 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiArchiveFormat {
    /// ZIP 归档格式。
    Zip,

    /// TAR 归档格式。
    Tar,
}

impl From<FfiArchiveFormat> for ArchiveFormat {
    fn from(format: FfiArchiveFormat) -> Self {
        match format {
            FfiArchiveFormat::Zip => Self::Zip,
            FfiArchiveFormat::Tar => Self::Tar,
        }
    }
}

impl From<ArchiveFormat> for FfiArchiveFormat {
    fn from(format: ArchiveFormat) -> Self {
        match format {
            ArchiveFormat::Zip => Self::Zip,
            ArchiveFormat::Tar => Self::Tar,
        }
    }
}

/// 批量导出条目时单个失败条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiExportFailureItem {
    /// 条目在仓库树中的相对路径。
    pub path: String,

    /// 文件系统或替换阶段返回的失败原因。
    pub reason: String,
}

impl From<ExportFailureItem> for FfiExportFailureItem {
    fn from(item: ExportFailureItem) -> Self {
        Self {
            path: item.path,
            reason: item.reason,
        }
    }
}

impl From<FfiExportFailureItem> for ExportFailureItem {
    fn from(item: FfiExportFailureItem) -> Self {
        Self {
            path: item.path,
            reason: item.reason,
        }
    }
}

/// 单个非合并提交对应补丁计划项的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPatchPlanItem {
    /// 提交的完整对象哈希。
    pub commit: String,

    /// 按原始输入顺序分配的 1-based 补丁序号。
    pub number: u32,

    /// 规范化后的补丁文件名（含 `.patch` 后缀）。
    pub file_name: String,
}

impl From<PatchPlanItem> for FfiPatchPlanItem {
    fn from(item: PatchPlanItem) -> Self {
        Self {
            commit: item.commit,
            number: item.number,
            file_name: item.file_name,
        }
    }
}

impl From<FfiPatchPlanItem> for PatchPlanItem {
    fn from(item: FfiPatchPlanItem) -> Self {
        Self {
            commit: item.commit,
            number: item.number,
            file_name: item.file_name,
        }
    }
}

/// 一批提交的补丁导出计划 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPatchPlan {
    /// 仓库配置的 `format.coverLetter` 是否启用布尔封面信输出。
    pub cover_letter: bool,

    /// 排除合并提交后保留的补丁项列表。
    pub items: Vec<FfiPatchPlanItem>,
}

impl From<PatchPlan> for FfiPatchPlan {
    fn from(plan: PatchPlan) -> Self {
        Self {
            cover_letter: plan.cover_letter,
            items: plan.items.into_iter().map(Into::into).collect(),
        }
    }
}

/// 版本导出、归档解包与补丁保存失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiExportError {
    /// 查询参数非法（例如空提交列表、空路径列表或非对象哈希修订）。
    InvalidQuery,

    /// Git 结构化输出损坏或格式不符合预期。
    MalformedOutput {
        /// 出错的读取上下文名称。
        context: String,
    },

    /// 批量导出部分条目失败，其余条目已成功导出。
    PartialExport {
        /// 失败条目的路径与原因列表。
        items: Vec<FfiExportFailureItem>,
    },

    /// 本机文件系统 I/O 或原子替换失败。
    Io {
        /// 底层系统错误说明。
        message: String,
    },

    /// tar 归档损坏、结构非法或触发安全校验拒绝。
    Archive {
        /// 归档校验或解包失败原因。
        message: String,
    },

    /// 操作因协作取消令牌触发而中止。
    Cancelled,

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

impl fmt::Display for FfiExportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::MalformedOutput { context } => {
                write!(formatter, "malformed output ({context})")
            }

            Self::PartialExport { items } => {
                write!(formatter, "partial export failure ({} items)", items.len())
            }

            Self::Io { message } => write!(formatter, "export I/O error: {message}"),

            Self::Archive { message } => write!(formatter, "archive extraction error: {message}"),

            Self::Cancelled => formatter.write_str("export cancelled"),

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

impl std::error::Error for FfiExportError {}

impl From<ExportError> for FfiExportError {
    fn from(error: ExportError) -> Self {
        match error {
            ExportError::InvalidQuery => Self::InvalidQuery,

            ExportError::MalformedOutput(context) => Self::MalformedOutput { context },

            ExportError::PartialExport(items) => Self::PartialExport {
                items: items.into_iter().map(Into::into).collect(),
            },

            ExportError::Io(message) => Self::Io { message },

            ExportError::Archive(message) => Self::Archive { message },

            ExportError::Cancelled => Self::Cancelled,

            ExportError::Git(err) => Self::Git {
                result: err.result.into(),
                kind: err.kind.into(),
                diagnostic: err.diagnostic,
            },

            ExportError::Ssh(err) => Self::Ssh {
                kind: err.kind.into(),
                result: err.result.map(Into::into),
                diagnostic: err.diagnostic,
            },
        }
    }
}

/// 筛选出目标目录中已存在的条目（包括悬空符号链接），保持传入顺序。
#[uniffi::export]
pub fn export_existing_items(paths: Vec<String>, folder_path: String) -> Vec<String> {
    existing_items(&paths, Path::new(&folder_path))
}

/// 构造与 `git format-patch` 一致的补丁文件名（`“四位序号-标题”` 截断至 57 字符并拼 `.patch`）。
#[uniffi::export]
pub fn export_patch_name(number: u32, subject: String) -> String {
    patch_name(number, &subject)
}

/// 异步将指定版本或部分路径打包为 `zip` / `tar` 归档并原子替换本机 `destination_path`。
#[uniffi::export]
pub async fn export_archive(
    runner: Arc<FfiGitRunner>,
    revision: String,
    paths: Vec<String>,
    format: FfiArchiveFormat,
    destination_path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiExportError> {
    let cancel = cancel_token.inner();

    run_export_task(runner.inner().clone(), move |service| async move {
        service
            .archive(
                &revision,
                &paths,
                format.into(),
                Path::new(&destination_path),
                cancel,
            )
            .await
    })
    .await
}

/// 异步将指定版本的整棵树导出为本机目录并原子替换 `destination_path`。
#[uniffi::export]
pub async fn export_tree(
    runner: Arc<FfiGitRunner>,
    revision: String,
    destination_path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiExportError> {
    let cancel = cancel_token.inner();

    run_export_task(runner.inner().clone(), move |service| async move {
        service
            .export_tree(&revision, Path::new(&destination_path), cancel)
            .await
    })
    .await
}

/// 异步将指定版本中的若干条目导出至已存在的本机 `folder_path` 目录。
#[uniffi::export]
pub async fn export_items(
    runner: Arc<FfiGitRunner>,
    revision: String,
    paths: Vec<String>,
    folder_path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiExportError> {
    let cancel = cancel_token.inner();

    run_export_task(runner.inner().clone(), move |service| async move {
        service
            .export_items(&revision, &paths, Path::new(&folder_path), cancel)
            .await
    })
    .await
}

/// 异步预处理一批提交的补丁导出计划，过滤合并提交并按需检查 `format.coverLetter`。
#[uniffi::export]
pub async fn export_prepare_patch_plan(
    runner: Arc<FfiGitRunner>,
    commits: Vec<String>,
    check_cover_letter: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiPatchPlan, FfiExportError> {
    let cancel = cancel_token.inner();

    run_export_task(runner.inner().clone(), move |service| async move {
        service
            .prepare_patch_plan(&commits, check_cover_letter, cancel)
            .await
            .map(Into::into)
    })
    .await
}

/// 异步将单个补丁计划项保存至本机 `directory_path`，若写出封面信则返回其路径。
#[uniffi::export]
pub async fn export_save_single_patch_to_directory(
    runner: Arc<FfiGitRunner>,
    item: FfiPatchPlanItem,
    omits_prefixes: bool,
    directory_path: String,
    write_cover_letter: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiExportError> {
    let cancel = cancel_token.inner();

    run_export_task(runner.inner().clone(), move |service| async move {
        let core_item: PatchPlanItem = item.into();

        let cover_path = service
            .save_single_patch_to_directory(
                &core_item,
                omits_prefixes,
                Path::new(&directory_path),
                write_cover_letter,
                cancel,
            )
            .await?;

        Ok(cover_path.map(|path| path.to_string_lossy().into_owned()))
    })
    .await
}

/// 异步由仓库所在机器的 Git 将单个补丁计划项直接写进仓库根目录。
#[uniffi::export]
pub async fn export_save_single_patch_to_repository_root(
    runner: Arc<FfiGitRunner>,
    item: FfiPatchPlanItem,
    omits_prefixes: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<String>, FfiExportError> {
    let cancel = cancel_token.inner();

    run_export_task(runner.inner().clone(), move |service| async move {
        let core_item: PatchPlanItem = item.into();

        service
            .save_single_patch_to_repository_root(&core_item, omits_prefixes, cancel)
            .await
    })
    .await
}

/// 在共享 Tokio 运行时上执行导出任务并统一映射调度异常。
async fn run_export_task<T, F, Fut>(runner: GitRunner, action: F) -> Result<T, FfiExportError>
where
    T: Send + 'static,
    F: FnOnce(RevisionExport) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ExportError>> + Send + 'static,
{
    let service = RevisionExport::new(runner);

    spooky_core::runtime::spawn(async move { action(service).await.map_err(Into::into) })
        .await
        .unwrap_or_else(|error| {
            Err(FfiExportError::Io {
                message: format!("export task failed: {error}"),
            })
        })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use spooky_core::git::{GitCommandResult, GitError, GitErrorKind};
    use spooky_core::process::ProcessTerminationStatus;
    use spooky_core::ssh::{RemoteCommandResult, SshError, SshErrorKind};

    /// 导出 FFI 测试临时目录并发隔离序号。
    static FFI_EXPORT_TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

    /// 验证 `FfiExportError` 对全部核心导出错误变体的扁平映射与 `Display` 渲染。
    #[test]
    fn export_error_conversions_flatten_all_variants() {
        let cases = [
            (
                ExportError::InvalidQuery,
                FfiExportError::InvalidQuery,
                "invalid query",
            ),
            (
                ExportError::MalformedOutput("log".to_owned()),
                FfiExportError::MalformedOutput {
                    context: "log".to_owned(),
                },
                "malformed output (log)",
            ),
            (
                ExportError::PartialExport(vec![ExportFailureItem {
                    path: "a.txt".to_owned(),
                    reason: "permission denied".to_owned(),
                }]),
                FfiExportError::PartialExport {
                    items: vec![FfiExportFailureItem {
                        path: "a.txt".to_owned(),
                        reason: "permission denied".to_owned(),
                    }],
                },
                "partial export failure (1 items)",
            ),
            (
                ExportError::Io("disk full".to_owned()),
                FfiExportError::Io {
                    message: "disk full".to_owned(),
                },
                "export I/O error: disk full",
            ),
            (
                ExportError::Archive("unsafe symlink".to_owned()),
                FfiExportError::Archive {
                    message: "unsafe symlink".to_owned(),
                },
                "archive extraction error: unsafe symlink",
            ),
            (
                ExportError::Cancelled,
                FfiExportError::Cancelled,
                "export cancelled",
            ),
        ];

        for (core_err, expected_ffi, expected_msg) in cases {
            let converted = FfiExportError::from(core_err);
            assert_eq!(converted, expected_ffi);
            assert_eq!(converted.to_string(), expected_msg);
        }

        let git_err = ExportError::Git(GitError {
            result: GitCommandResult::new(
                vec!["archive".to_owned()],
                Vec::new(),
                Vec::new(),
                Some(ProcessTerminationStatus::Exited(128)),
                false,
            ),
            kind: GitErrorKind::CommandFailed,
            diagnostic: None,
        });
        assert_eq!(
            FfiExportError::from(git_err.clone()).to_string(),
            git_err.to_string()
        );

        let ssh_err = ExportError::Ssh(SshError::from_parts(
            SshErrorKind::Unavailable,
            Some(RemoteCommandResult::new(
                vec!["archive".to_owned()],
                Vec::new(),
                Vec::new(),
                Some(ProcessTerminationStatus::Exited(255)),
                false,
            )),
            Some("timeout".to_owned()),
        ));
        assert_eq!(
            FfiExportError::from(ssh_err.clone()).to_string(),
            ssh_err.to_string()
        );
    }

    /// 验证归档格式、补丁计划往返转换与同步导出辅助函数。
    #[test]
    fn export_types_and_sync_helpers_preserve_behavior() {
        assert_eq!(
            ArchiveFormat::from(FfiArchiveFormat::Zip),
            ArchiveFormat::Zip
        );
        assert_eq!(
            FfiArchiveFormat::from(ArchiveFormat::Tar),
            FfiArchiveFormat::Tar
        );

        let plan = FfiPatchPlan::from(PatchPlan {
            cover_letter: true,
            items: vec![PatchPlanItem {
                commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
                number: 1,
                file_name: "0001-initial.patch".to_owned(),
            }],
        });
        assert!(plan.cover_letter);
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].number, 1);

        let short_name = export_patch_name(1, "fix-bug".to_owned());
        assert_eq!(short_name, "0001-fix-bug.patch");

        let long_subject = "a".repeat(100);
        let long_name = export_patch_name(12, long_subject);
        assert_eq!(long_name.len(), 57 + ".patch".len());
        assert!(long_name.starts_with("0012-"));

        let seq = FFI_EXPORT_TEST_SEQ.fetch_add(1, Ordering::Relaxed);

        let temp_dir =
            std::env::temp_dir().join(format!("spooky-ffi-export-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(temp_dir.join("sub")).expect("create temp dir");
        std::fs::write(temp_dir.join("sub/keep.txt"), b"ok").expect("write existing file");

        let existing = export_existing_items(
            vec!["sub/keep.txt".to_owned(), "sub/missing.txt".to_owned()],
            temp_dir.to_string_lossy().into_owned(),
        );
        assert_eq!(existing, vec!["sub/keep.txt".to_owned()]);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
