//! 外部比较工具、合并工具、编辑器副本与会话级私有文件缓存的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use spooky_core::external_tools::{
    self, ComparedFile, EditingCopy, ExternalToolFiles, ExternalToolServiceError, FileVersion,
    MergeToolFiles, RepositoryFileCache,
};

use crate::files::FfiRepositoryFileError;
use crate::git::{FfiGitExecutionError, FfiGitRunner};
use crate::history::FfiHistoryError;
use crate::runtime::FfiCancelToken;
use crate::working_copy::{FfiConflictStages, FfiWorkingCopyServiceError};

/// 交给外部比较工具的一侧文件版本 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiFileVersion {
    /// 某个提交里的文件，参数是提交完整哈希。
    Commit {
        /// 提交哈希。
        commit: String,
    },

    /// 当前 `HEAD` 里的文件。
    Head,

    /// 暂存区里的文件。
    Index,

    /// 工作区里的文件。
    WorkingTree,

    /// 指定对象的内容，如冲突某一方；`None` 表示这一侧没有文件。
    Blob {
        /// 对象哈希（可选）。
        object_id: Option<String>,
    },
}

impl From<FfiFileVersion> for FileVersion {
    fn from(version: FfiFileVersion) -> Self {
        match version {
            FfiFileVersion::Commit { commit } => Self::Commit(commit),
            FfiFileVersion::Head => Self::Head,
            FfiFileVersion::Index => Self::Index,
            FfiFileVersion::WorkingTree => Self::WorkingTree,
            FfiFileVersion::Blob { object_id } => Self::Blob(object_id),
        }
    }
}

impl From<FileVersion> for FfiFileVersion {
    fn from(version: FileVersion) -> Self {
        match version {
            FileVersion::Commit(commit) => Self::Commit { commit },
            FileVersion::Head => Self::Head,
            FileVersion::Index => Self::Index,
            FileVersion::WorkingTree => Self::WorkingTree,
            FileVersion::Blob(object_id) => Self::Blob { object_id },
        }
    }
}

/// 参与比较的单个文件 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiComparedFile {
    /// 右侧的路径，相对仓库根目录。
    pub path: String,

    /// 左侧的路径；未重命名时为 `None`。
    pub original_path: Option<String>,
}

impl From<FfiComparedFile> for ComparedFile {
    fn from(file: FfiComparedFile) -> Self {
        Self {
            path: file.path,
            original_path: file.original_path,
        }
    }
}

impl From<ComparedFile> for FfiComparedFile {
    fn from(file: ComparedFile) -> Self {
        Self {
            path: file.path,
            original_path: file.original_path,
        }
    }
}

/// 目录对比左右两侧本机临时目录路径对的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDirectoryComparisonPair {
    /// 左侧本机对比目录路径。
    pub left: String,

    /// 右侧本机对比目录路径。
    pub right: String,
}

/// 外部工具与编辑器副本服务失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiExternalToolServiceError {
    /// 仓库工作区原文件自准备副本后已在别处被修改。
    FileChanged,

    /// 冲突缺少可供外部合并工具使用的普通文件版本。
    VersionUnavailable,

    /// 要打开编辑的文件在仓库所在机器上不存在。
    FileNotFound {
        /// 缺失文件的绝对路径。
        path: String,
    },

    /// 查询参数非法。
    InvalidQuery,

    /// 仓库文件访问错误。
    File {
        /// 底层文件操作错误。
        error: FfiRepositoryFileError,
    },

    /// 工作区服务错误。
    WorkingCopy {
        /// 底层工作区操作错误。
        error: FfiWorkingCopyServiceError,
    },

    /// 文件视图只读查询错误。
    FileView {
        /// 底层文件视图 / 历史错误。
        error: FfiHistoryError,
    },

    /// 底层 Git 命令执行或 SSH 传输错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },

    /// 本机缓存或临时文件的系统 I/O 错误。
    Io {
        /// 底层系统错误说明。
        message: String,

        /// 关联的本机路径（若有）。
        path: Option<String>,
    },
}

impl fmt::Display for FfiExternalToolServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileChanged => {
                formatter.write_str("file changed in repository since copy was prepared")
            }

            Self::VersionUnavailable => formatter.write_str("merge tool version is unavailable"),

            Self::FileNotFound { path } => write!(formatter, "file not found: {path}"),

            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::File { error } => error.fmt(formatter),

            Self::WorkingCopy { error } => error.fmt(formatter),

            Self::FileView { error } => error.fmt(formatter),

            Self::Execution { error } => error.fmt(formatter),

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

impl std::error::Error for FfiExternalToolServiceError {}

impl From<ExternalToolServiceError> for FfiExternalToolServiceError {
    fn from(error: ExternalToolServiceError) -> Self {
        match error {
            ExternalToolServiceError::FileChanged => Self::FileChanged,

            ExternalToolServiceError::VersionUnavailable => Self::VersionUnavailable,

            ExternalToolServiceError::FileNotFound { path } => Self::FileNotFound { path },

            ExternalToolServiceError::InvalidQuery => Self::InvalidQuery,

            ExternalToolServiceError::File(error) => Self::File {
                error: error.into(),
            },

            ExternalToolServiceError::WorkingCopy(error) => Self::WorkingCopy {
                error: error.into(),
            },

            ExternalToolServiceError::FileView(error) => Self::FileView {
                error: error.into(),
            },

            ExternalToolServiceError::Execution(error) => Self::Execution {
                error: error.into(),
            },

            ExternalToolServiceError::Io { message, path } => Self::Io { message, path },
        }
    }
}

/// 交给外部编辑器打开的仓库文件副本 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiEditingCopy {
    /// 底层跨平台编辑器副本实例。
    inner: Arc<EditingCopy>,
}

#[uniffi::export]
impl FfiEditingCopy {
    /// 返回原文件在仓库所在机器上的绝对路径。
    pub fn path(&self) -> String {
        self.inner.path.clone()
    }

    /// 返回交给编辑器打开的本机缓存副本路径。
    pub fn file_path(&self) -> String {
        self.inner.file.to_string_lossy().into_owned()
    }
}

/// 交给外部合并工具的四个本机文件 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiMergeToolFiles {
    /// 底层跨平台合并工具文件集合。
    inner: Arc<MergeToolFiles>,
}

#[uniffi::export]
impl FfiMergeToolFiles {
    /// 返回冲突文件在仓库内的相对路径。
    pub fn path(&self) -> String {
        self.inner.path.clone()
    }

    /// 返回共同祖先版本本机副本路径。
    pub fn base_path(&self) -> String {
        self.inner.base.to_string_lossy().into_owned()
    }

    /// 返回是否存在共同祖先版本。
    pub fn has_base(&self) -> bool {
        self.inner.has_base
    }

    /// 返回我方版本本机副本路径。
    pub fn local_path(&self) -> String {
        self.inner.local.to_string_lossy().into_owned()
    }

    /// 返回对方版本本机副本路径。
    pub fn remote_path(&self) -> String {
        self.inner.remote.to_string_lossy().into_owned()
    }

    /// 返回工具写入合并结果的本机文件路径。
    pub fn merged_path(&self) -> String {
        self.inner.merged.to_string_lossy().into_owned()
    }

    /// 读取合并结果：修改时间晚于准备时或内容与初值不同时返回新字节，否则返回 `None`。
    pub fn result(&self) -> Result<Option<Vec<u8>>, FfiExternalToolServiceError> {
        self.inner.result().map_err(Into::into)
    }
}

/// 交给本机程序打开的会话级私有文件缓存 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiRepositoryFileCache {
    /// 底层跨平台会话文件缓存实例。
    inner: Arc<RepositoryFileCache>,
}

#[uniffi::export]
impl FfiRepositoryFileCache {
    /// 基于指定执行器与宿主机临时父目录创建文件缓存，不立即访问磁盘或网络。
    #[uniffi::constructor]
    pub fn new(runner: Arc<FfiGitRunner>, base_directory: String) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(RepositoryFileCache::new(
                runner.inner().clone(),
                PathBuf::from(base_directory),
            )),
        })
    }

    /// 把字节内容写成缓存中的同名本机副本并返回其路径。
    pub fn store(
        &self,
        data: Vec<u8>,
        named: String,
    ) -> Result<String, FfiExternalToolServiceError> {
        self.inner
            .store(&data, &named)
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(Into::into)
    }

    /// 在缓存中新建空目录并返回其路径。
    pub fn directory(&self, named: String) -> Result<String, FfiExternalToolServiceError> {
        self.inner
            .directory(&named)
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(Into::into)
    }

    /// 删除本缓存创建的全部副本与目录；后续仍可继续按需重建使用。
    pub fn remove_all(&self) {
        self.inner.remove_all();
    }

    /// 获取工作区文件的本机路径（本机直接返回原路径，远端下载到缓存）。
    pub async fn working_tree_file(
        &self,
        path: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<String, FfiExternalToolServiceError> {
        let cache = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        run_external_tool_task(move || async move {
            cache
                .working_tree_file(&path, cancel)
                .await
                .map(|item| item.to_string_lossy().into_owned())
                .map_err(Into::into)
        })
        .await
    }

    /// 把仓库所在机器上的文件取到缓存，返回供编辑器打开的副本对象。
    pub async fn editing_copy(
        &self,
        path: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiEditingCopy>, FfiExternalToolServiceError> {
        let cache = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        run_external_tool_task(move || async move {
            let copy = cache.editing_copy(&path, cancel).await?;

            Ok(Arc::new(FfiEditingCopy {
                inner: Arc::new(copy),
            }))
        })
        .await
    }

    /// 编辑器保存后把副本写回仓库原文件；内容未变时返回 `false`。
    pub async fn write_back(
        &self,
        copy: Arc<FfiEditingCopy>,
        overwrite: bool,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<bool, FfiExternalToolServiceError> {
        let cache = Arc::clone(&self.inner);
        let core_copy = Arc::clone(&copy.inner);
        let cancel = cancel_token.inner();

        run_external_tool_task(move || async move {
            cache
                .write_back(&core_copy, overwrite, cancel)
                .await
                .map_err(Into::into)
        })
        .await
    }
}

/// 获取单个文件指定版本的本机路径。
#[uniffi::export]
pub async fn ffi_external_tool_file(
    cache: Arc<FfiRepositoryFileCache>,
    path: String,
    version: FfiFileVersion,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<String, FfiExternalToolServiceError> {
    let core_cache = Arc::clone(&cache.inner);
    let core_version: FileVersion = version.into();
    let cancel = cancel_token.inner();

    run_external_tool_task(move || async move {
        ExternalToolFiles::new(&core_cache)
            .file(&path, &core_version, cancel)
            .await
            .map(|item| item.to_string_lossy().into_owned())
            .map_err(Into::into)
    })
    .await
}

/// 生成目录对比的左右两侧本机临时目录。
#[uniffi::export]
pub async fn ffi_external_tool_directories(
    cache: Arc<FfiRepositoryFileCache>,
    files: Vec<FfiComparedFile>,
    left_version: FfiFileVersion,
    left_name: String,
    right_version: FfiFileVersion,
    right_name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiDirectoryComparisonPair, FfiExternalToolServiceError> {
    let core_cache = Arc::clone(&cache.inner);
    let core_files: Vec<ComparedFile> = files.into_iter().map(Into::into).collect();
    let core_left: FileVersion = left_version.into();
    let core_right: FileVersion = right_version.into();
    let cancel = cancel_token.inner();

    run_external_tool_task(move || async move {
        let (left, right) = ExternalToolFiles::new(&core_cache)
            .directories(
                &core_files,
                &core_left,
                &left_name,
                &core_right,
                &right_name,
                cancel,
            )
            .await?;

        Ok(FfiDirectoryComparisonPair {
            left: left.to_string_lossy().into_owned(),
            right: right.to_string_lossy().into_owned(),
        })
    })
    .await
}

/// 为冲突文件准备外部合并工具所需的四个本机副本。
#[uniffi::export]
pub async fn ffi_external_tool_prepare_merge(
    cache: Arc<FfiRepositoryFileCache>,
    path: String,
    conflict: Option<FfiConflictStages>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Arc<FfiMergeToolFiles>, FfiExternalToolServiceError> {
    let core_cache = Arc::clone(&cache.inner);
    let core_conflict = conflict.map(Into::into);
    let cancel = cancel_token.inner();

    run_external_tool_task(move || async move {
        let prepared =
            external_tools::prepare_merge(&core_cache, &path, core_conflict.as_ref(), cancel)
                .await?;

        Ok(Arc::new(FfiMergeToolFiles {
            inner: Arc::new(prepared),
        }))
    })
    .await
}

/// 在仓库写锁内备份（可选）、写回合并结果并暂存冲突文件标记解决。
#[uniffi::export]
pub async fn ffi_external_tool_apply_merge_result(
    runner: Arc<FfiGitRunner>,
    result: Vec<u8>,
    files: Arc<FfiMergeToolFiles>,
    keep_backup: bool,
    overwrite: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiExternalToolServiceError> {
    let core_runner = runner.inner().clone();
    let core_files = Arc::clone(&files.inner);
    let cancel = cancel_token.inner();

    run_external_tool_task(move || async move {
        external_tools::apply_merge_result(
            &core_runner,
            &result,
            &core_files,
            keep_backup,
            overwrite,
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度外部工具任务并统一映射调度异常。
async fn run_external_tool_task<T, F, Fut>(action: F) -> Result<T, FfiExternalToolServiceError>
where
    T: Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiExternalToolServiceError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action().await })
        .await
        .unwrap_or_else(|error| {
            Err(FfiExternalToolServiceError::Io {
                message: format!("external tool task failed: {error}"),
                path: None,
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::FfiGitRuntime;
    use crate::process::FfiProcessEnvironment;

    #[test]
    fn exported_types_and_cache_methods_round_trip() {
        let base = std::env::temp_dir().join(format!("spooky-ffi-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let runtime = FfiGitRuntime::new();
        let runner = runtime.new_local_runner(
            "/tmp/nonexistent-repo".to_owned(),
            FfiProcessEnvironment {
                inherit_current: true,
                overrides: Vec::new(),
            },
            None,
        );

        let cache = FfiRepositoryFileCache::new(runner, base.to_string_lossy().into_owned());
        let stored_path = cache
            .store(b"abc".to_vec(), "sample.txt".to_owned())
            .expect("store");
        assert_eq!(std::fs::read(&stored_path).unwrap(), b"abc");

        let dir_path = cache.directory("left".to_owned()).expect("directory");
        assert!(std::path::Path::new(&dir_path).is_dir());

        cache.remove_all();
        let _ = std::fs::remove_dir_all(&base);
    }
}
