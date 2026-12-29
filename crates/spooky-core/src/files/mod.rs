//! 跨平台仓库文件读写与路径检查服务，统一抽象本机文件系统与远端 SSH 包装器通道。

#![allow(clippy::result_large_err)]

use std::borrow::Cow;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::foundation::diagnostics::{DiagnosticEntry, DiagnosticField, DiagnosticLevel};
use crate::git::{GitError, GitExecutionError, GitLocation, GitRunner};
use crate::runtime::CancelToken;
use crate::ssh::{RemoteFileRecord, SshError, SshErrorKind, SshOperationError, SshStdin};

#[cfg(test)]
mod tests;

pub mod trash;
pub mod windows_path;

pub use trash::{LocalTrashPort, RepositoryTrashResult};
pub use windows_path::{
    ERROR_ACCESS_DENIED, ERROR_FILENAME_EXCED_RANGE, ERROR_LOCK_VIOLATION,
    ERROR_PRIVILEGE_NOT_HELD, ERROR_SHARING_VIOLATION, LocalRemoveKind, SymlinkPrivilegeDiagnostic,
    WINDOWS_FILE_ATTRIBUTE_DIRECTORY, WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT,
    WINDOWS_IO_RETRY_BACKOFF_MS, WINDOWS_MAX_DIR_PATH, WINDOWS_MAX_PATH, WindowsFileNameIssue,
    WindowsFsError, WindowsIoErrorKind, classify_windows_io_error, classify_windows_io_error_code,
    classify_windows_remove_kind, clean_absolute_windows_path_for_verbatim,
    git_path_to_windows_relative, is_file_in_use_error, is_reserved_windows_device_name,
    is_sharing_or_lock_violation, is_symlink_privilege_error, join_worktree_windows_path,
    retry_transient_windows_io, retry_transient_windows_io_with, strip_extended_length_prefix,
    strip_windows_verbatim_prefix, symlink_privilege_diagnostic, to_extended_length_path,
    to_extended_length_path_with_threshold, validate_windows_file_name,
    validate_windows_relative_path, windows_relative_to_git_path,
};

/// 远端批量读取时随记录内联取回的内容总字节上限（16 MiB）。
pub const INLINE_READ_BUDGET: u64 = 16 * 1024 * 1024;

/// 单文件读取允许的最大字节数（256 MiB）。
pub const MAX_READ_BYTES: usize = 256 * 1024 * 1024;

/// 批量检查路径存在性或可执行位时的检查模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathInspection {
    /// 跟随符号链接检查目标是否存在。
    Exists,

    /// 不跟随符号链接检查目录项自身是否存在（悬空符号链接也视为存在）。
    DirectoryEntry,

    /// 检查路径是否为可执行的普通文件（Git 钩子）。
    Hook,
}

/// 批量文件快照读取返回的单条文件记录。
#[derive(Debug, Clone, PartialEq)]
pub struct FileSnapshotEntry {
    /// 文件在工作区所在机器上的路径。
    pub path: String,

    /// 读取到的文件原始字节内容。
    pub data: Vec<u8>,

    /// 相对 `UNIX_EPOCH` 的修改时间戳（秒）；未请求或不可得时为 `None`。
    pub modified_unix_secs: Option<f64>,
}

/// 仓库文件访问失败错误分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryFileError {
    /// 路径包含不受支持的换行或空字符。
    UnsupportedPath,

    /// 文件内容超出 `MAX_READ_BYTES` 读取上限。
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

    /// 底层 Git 执行或 SSH 传输通道错误。
    Execution(GitExecutionError),
}

impl fmt::Display for RepositoryFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPath => write!(formatter, "unsupported file path"),
            Self::TooLarge => write!(formatter, "file exceeds maximum read size"),
            Self::TrashUnavailable => write!(formatter, "trash is unavailable"),
            Self::TrashedItemsUnavailable => write!(formatter, "trashed items are unavailable"),
            Self::DestinationExists => write!(formatter, "destination path already exists"),
            Self::NotFound { path } => write!(formatter, "file not found: {path}"),

            Self::Io {
                message,
                path: Some(path),
            } => write!(formatter, "file I/O error at {path}: {message}"),

            Self::Io {
                message,
                path: None,
            } => write!(formatter, "file I/O error: {message}"),

            Self::Execution(err) => err.fmt(formatter),
        }
    }
}

impl std::error::Error for RepositoryFileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Execution(err) => Some(err),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for RepositoryFileError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

/// 工作区所在机器的文件访问服务：本机直接调用文件系统 API，远端经 SSH 通道包装器收发。
#[derive(Debug, Clone)]
pub struct RepositoryFiles {
    /// 关联的 Git 执行器，用于区分本机/远端位置、共享 SSH 连接与排队写事务。
    runner: GitRunner,
}

impl RepositoryFiles {
    /// 基于指定 `GitRunner` 创建文件访问服务，不立即触发磁盘或网络操作。
    pub fn new(runner: GitRunner) -> Self {
        Self { runner }
    }

    /// 批量读取多个绝对路径的原始内容；缺失的文件跳过，其它权限或传输错误返回失败。
    pub async fn read(
        &self,
        paths: &[String],
        cancel: CancelToken,
    ) -> Result<Vec<(String, Vec<u8>)>, RepositoryFileError> {
        let entries = self
            .snapshot(paths, false, cancel)
            .await?
            .into_iter()
            .map(|entry| (entry.path, entry.data))
            .collect();

        Ok(entries)
    }

    /// 批量读取多个绝对路径的内容与修改时间；缺失的文件跳过，超过 `MAX_READ_BYTES` 返回 `TooLarge`。
    pub async fn read_with_modification_dates(
        &self,
        paths: &[String],
        cancel: CancelToken,
    ) -> Result<Vec<FileSnapshotEntry>, RepositoryFileError> {
        self.snapshot(paths, true, cancel).await
    }

    /// 在仓库写事务锁内写入或覆盖文件内容；本机沿用已有文件权限，远端原子替换。
    pub async fn write(
        &self,
        path: &str,
        data: &[u8],
        cancel: CancelToken,
    ) -> Result<(), RepositoryFileError> {
        let path_owned = path.to_owned();
        let data_owned = data.to_vec();

        self.runner
            .write_transaction(cancel.clone(), |scoped| async move {
                if let Some(remote) = scoped.remote() {
                    let remote_res = remote
                        .replace_file(
                            &path_owned,
                            data_owned.len() as u64,
                            SshStdin::Bytes(data_owned),
                            scoped.active_remote_transaction_id(),
                            cancel,
                        )
                        .await;

                    if let Err(err) = remote_res {
                        return Ok(Err(map_ssh_error(err)));
                    }

                    return Ok(Ok(()));
                }

                if matches!(scoped.location(), GitLocation::Remote { .. }) {
                    return Ok(Err(remote_unavailable_error()));
                }

                let io_path = local_io_path(Path::new(&path_owned));

                if let Err(err) =
                    retry_transient_windows_io(|| std::fs::write(io_path.as_ref(), &data_owned))
                {
                    emit_file_io_error(&scoped, "write", &path_owned, &err);
                    return Ok(Err(io_error_with_path(err, &path_owned)));
                }

                Ok(Ok(()))
            })
            .await?
    }

    /// 将工作区所在机器上的文件复制到本机 `destination`，目标已存在时返回错误。
    pub async fn download(
        &self,
        path: &str,
        destination: &Path,
        cancel: CancelToken,
    ) -> Result<(), RepositoryFileError> {
        if cancel.is_cancelled() {
            return Err(cancelled_error("download"));
        }

        if let Some(remote) = self.runner.remote() {
            return self
                .download_remote(remote, path, destination, cancel)
                .await;
        }

        if matches!(self.runner.location(), GitLocation::Remote { .. }) {
            return Err(remote_unavailable_error());
        }

        self.download_local(path, destination)
    }

    /// 永久删除指定路径列表（不递归进入嵌套仓库）；空切片直接返回成功。
    pub async fn remove(
        &self,
        paths: &[String],
        cancel: CancelToken,
    ) -> Result<(), RepositoryFileError> {
        if paths.is_empty() {
            return Ok(());
        }

        if cancel.is_cancelled() {
            return Err(cancelled_error("remove"));
        }

        if let Some(remote) = self.runner.remote() {
            remote
                .remove_files(paths, self.runner.active_remote_transaction_id(), cancel)
                .await
                .map_err(map_ssh_error)?;

            return Ok(());
        }

        if matches!(self.runner.location(), GitLocation::Remote { .. }) {
            return Err(remote_unavailable_error());
        }

        for path in paths {
            if let Err(err) = remove_local_entry(Path::new(path)) {
                emit_file_io_error(&self.runner, "remove", path, &err);
                return Err(io_error_with_path(err, path));
            }
        }

        Ok(())
    }

    /// 在仓库写事务锁内移动或重命名文件/目录；目标已存在时返回 `DestinationExists`。
    pub async fn move_file(
        &self,
        path: &str,
        destination: &str,
        cancel: CancelToken,
    ) -> Result<(), RepositoryFileError> {
        let src_owned = path.to_owned();
        let dst_owned = destination.to_owned();

        self.runner
            .write_transaction(cancel.clone(), |scoped| async move {
                if let Some(remote) = scoped.remote() {
                    let moved = match remote
                        .move_file(
                            &src_owned,
                            &dst_owned,
                            scoped.active_remote_transaction_id(),
                            cancel,
                        )
                        .await
                    {
                        Ok(flag) => flag,
                        Err(err) => return Ok(Err(map_ssh_error(err))),
                    };

                    if !moved {
                        return Ok(Err(RepositoryFileError::DestinationExists));
                    }

                    return Ok(Ok(()));
                }

                if matches!(scoped.location(), GitLocation::Remote { .. }) {
                    return Ok(Err(remote_unavailable_error()));
                }

                let src_io = local_io_path(Path::new(&src_owned));
                let dst_io = local_io_path(Path::new(&dst_owned));

                match retry_transient_windows_io(|| std::fs::symlink_metadata(dst_io.as_ref())) {
                    Ok(_) => return Ok(Err(RepositoryFileError::DestinationExists)),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}

                    Err(err) => {
                        emit_file_io_error(&scoped, "move", &dst_owned, &err);
                        return Ok(Err(io_error_with_path(err, &dst_owned)));
                    }
                }

                if let Err(err) =
                    retry_transient_windows_io(|| std::fs::rename(src_io.as_ref(), dst_io.as_ref()))
                {
                    emit_file_io_error(&scoped, "move", &src_owned, &err);
                    return Ok(Err(io_error_with_path(err, &src_owned)));
                }

                Ok(Ok(()))
            })
            .await?
    }

    /// 递归创建目录，各级目录已存在时同样返回成功。
    pub async fn create_directory(
        &self,
        path: &str,
        cancel: CancelToken,
    ) -> Result<(), RepositoryFileError> {
        if cancel.is_cancelled() {
            return Err(cancelled_error("create-directory"));
        }

        if let Some(remote) = self.runner.remote() {
            remote
                .create_directory(path, self.runner.active_remote_transaction_id(), cancel)
                .await
                .map_err(map_ssh_error)?;

            return Ok(());
        }

        if matches!(self.runner.location(), GitLocation::Remote { .. }) {
            return Err(remote_unavailable_error());
        }

        let io_path = local_io_path(Path::new(path));

        if let Err(err) = retry_transient_windows_io(|| std::fs::create_dir_all(io_path.as_ref())) {
            emit_file_io_error(&self.runner, "create-directory", path, &err);
            return Err(io_error_with_path(err, path));
        }

        Ok(())
    }

    /// 递归删除指定文件或目录树；目标不存在时视为空操作直接返回成功。
    pub async fn remove_tree(
        &self,
        path: &str,
        cancel: CancelToken,
    ) -> Result<(), RepositoryFileError> {
        if cancel.is_cancelled() {
            return Err(cancelled_error("remove-tree"));
        }

        if let Some(remote) = self.runner.remote() {
            remote
                .remove_tree(path, self.runner.active_remote_transaction_id(), cancel)
                .await
                .map_err(map_ssh_error)?;

            return Ok(());
        }

        if matches!(self.runner.location(), GitLocation::Remote { .. }) {
            return Err(remote_unavailable_error());
        }

        if let Err(err) = remove_local_entry_if_exists(Path::new(path)) {
            emit_file_io_error(&self.runner, "remove-tree", path, &err);
            return Err(io_error_with_path(err, path));
        }

        Ok(())
    }

    /// 按指定检查模式批量判断路径状态；空切片短路返回空数组。
    pub async fn inspect(
        &self,
        paths: &[String],
        checking: PathInspection,
        cancel: CancelToken,
    ) -> Result<Vec<bool>, RepositoryFileError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }

        if cancel.is_cancelled() {
            return Err(cancelled_error("inspect"));
        }

        if let Some(remote) = self.runner.remote() {
            return remote
                .inspect_paths_with_mode(paths, checking, cancel)
                .await
                .map_err(map_ssh_error);
        }

        if matches!(self.runner.location(), GitLocation::Remote { .. }) {
            return Err(remote_unavailable_error());
        }

        let flags = paths
            .iter()
            .map(|path| {
                let io_path = local_io_path(Path::new(path));

                match checking {
                    PathInspection::Exists => std::fs::metadata(io_path.as_ref()).is_ok(),

                    PathInspection::DirectoryEntry => {
                        std::fs::symlink_metadata(io_path.as_ref()).is_ok()
                    }

                    PathInspection::Hook => is_executable_file(path),
                }
            })
            .collect();

        Ok(flags)
    }

    /// 规范化路径：远端执行纯 POSIX 点分量消解，本机解析最长已存在祖先的符号链接后清理剩余分量。
    pub fn normalized(&self, path: &str) -> String {
        if self.runner.location().host().is_some() {
            return normalize_remote_posix_path(path);
        }

        normalize_local_path(path)
    }

    /// 统一执行本机或远端批量文件快照读取。
    async fn snapshot(
        &self,
        paths: &[String],
        preserving_dates: bool,
        cancel: CancelToken,
    ) -> Result<Vec<FileSnapshotEntry>, RepositoryFileError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }

        if cancel.is_cancelled() {
            return Err(cancelled_error("read"));
        }

        if let Some(remote) = self.runner.remote() {
            return self
                .snapshot_remote(remote, paths, preserving_dates, cancel)
                .await;
        }

        if matches!(self.runner.location(), GitLocation::Remote { .. }) {
            return Err(remote_unavailable_error());
        }

        self.snapshot_local(paths, preserving_dates)
    }

    /// 逐个执行本机有界文件读取并按需提取修改时间戳。
    fn snapshot_local(
        &self,
        paths: &[String],
        preserving_dates: bool,
    ) -> Result<Vec<FileSnapshotEntry>, RepositoryFileError> {
        let mut entries = Vec::new();

        for path in paths {
            let io_path = local_io_path(Path::new(path));

            let file = match retry_transient_windows_io(|| File::open(io_path.as_ref())) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,

                Err(err) => {
                    emit_file_io_error(&self.runner, "read", path, &err);
                    return Err(io_error_with_path(err, path));
                }
            };

            let metadata = file.metadata().map_err(|err| {
                emit_file_io_error(&self.runner, "read", path, &err);
                io_error_with_path(err, path)
            })?;

            if metadata.len() > MAX_READ_BYTES as u64 {
                return Err(RepositoryFileError::TooLarge);
            }

            let capacity = usize::try_from(metadata.len()).unwrap_or(0);
            let mut data = Vec::with_capacity(capacity);
            let mut limited = file.take((MAX_READ_BYTES + 1) as u64);

            if let Err(err) = limited.read_to_end(&mut data) {
                emit_file_io_error(&self.runner, "read", path, &err);
                return Err(io_error_with_path(err, path));
            }

            if data.len() > MAX_READ_BYTES {
                return Err(RepositoryFileError::TooLarge);
            }

            let modified_unix_secs = if preserving_dates {
                metadata.modified().ok().and_then(system_time_to_unix_secs)
            } else {
                None
            };

            entries.push(FileSnapshotEntry {
                path: path.clone(),
                data,
                modified_unix_secs,
            });
        }

        Ok(entries)
    }

    /// 通过远端批量通道读取内容，超出内联预算的大文件再逐个走大文件通道取回。
    async fn snapshot_remote(
        &self,
        remote: &crate::ssh::SshConnection,
        paths: &[String],
        preserving_dates: bool,
        cancel: CancelToken,
    ) -> Result<Vec<FileSnapshotEntry>, RepositoryFileError> {
        let records = remote
            .read_files(paths, INLINE_READ_BUDGET, cancel.clone())
            .await
            .map_err(map_ssh_error)?;

        let mut slots: Vec<Option<FileSnapshotEntry>> = vec![None; paths.len()];
        let mut oversized = Vec::new();

        for (idx, (path, record)) in paths.iter().zip(records).enumerate() {
            match record {
                RemoteFileRecord::Missing => {}

                RemoteFileRecord::Content {
                    data,
                    modified_unix_secs,
                } => {
                    slots[idx] = Some(FileSnapshotEntry {
                        path: path.clone(),
                        data,
                        modified_unix_secs: preserving_dates.then_some(modified_unix_secs as f64),
                    });
                }

                RemoteFileRecord::Oversized { modified_unix_secs } => {
                    oversized.push((idx, path, modified_unix_secs));
                }
            }
        }

        for (idx, path, modified_unix_secs) in oversized {
            match remote
                .read_large_file(path, MAX_READ_BYTES, cancel.clone())
                .await
            {
                Ok(Some(data)) => {
                    slots[idx] = Some(FileSnapshotEntry {
                        path: path.clone(),
                        data,
                        modified_unix_secs: preserving_dates.then_some(modified_unix_secs as f64),
                    });
                }

                // 读取期间已被删除的大文件按缺失跳过。
                Ok(None) => {}

                Err(SshOperationError::OutputLimitExceeded(_)) => {
                    return Err(RepositoryFileError::TooLarge);
                }

                Err(err) => return Err(map_ssh_error(err)),
            }
        }

        Ok(slots.into_iter().flatten().collect())
    }

    /// 从本机源路径流式拷贝文件到新目标路径，失败时先释放句柄再删除半截文件。
    fn download_local(&self, path: &str, destination: &Path) -> Result<(), RepositoryFileError> {
        let dest_str = destination.to_string_lossy().into_owned();
        let src_io = local_io_path(Path::new(path));
        let dst_io = local_io_path(destination);

        match retry_transient_windows_io(|| std::fs::symlink_metadata(dst_io.as_ref())) {
            Ok(_) => {
                return Err(RepositoryFileError::Io {
                    message: "destination already exists".to_owned(),
                    path: Some(dest_str),
                });
            }

            Err(err) if err.kind() == io::ErrorKind::NotFound => {}

            Err(err) => {
                emit_file_io_error(&self.runner, "download", &dest_str, &err);
                return Err(io_error_with_path(err, &dest_str));
            }
        }

        let mut source_file = match retry_transient_windows_io(|| File::open(src_io.as_ref())) {
            Ok(file) => file,

            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(RepositoryFileError::NotFound {
                    path: path.to_owned(),
                });
            }

            Err(err) => {
                emit_file_io_error(&self.runner, "download", path, &err);
                return Err(io_error_with_path(err, path));
            }
        };

        let mut dest_file = match retry_transient_windows_io(|| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dst_io.as_ref())
        }) {
            Ok(file) => file,

            Err(err) => {
                emit_file_io_error(&self.runner, "download", &dest_str, &err);
                return Err(io_error_with_path(err, &dest_str));
            }
        };

        let copy_result = io::copy(&mut source_file, &mut dest_file);

        // 先显式关闭并释放文件句柄，确保 Windows 上清理半截文件时不触发占用冲突。
        drop(dest_file);
        drop(source_file);

        if let Err(err) = copy_result {
            let _ = remove_local_entry_if_exists(destination);
            emit_file_io_error(&self.runner, "download", &dest_str, &err);
            return Err(io_error_with_path(err, &dest_str));
        }

        Ok(())
    }

    /// 通过远端读取或流式通道将文件下载到本机新目标路径，目标已存在时拒绝覆盖且出错不误删原文件。
    async fn download_remote(
        &self,
        remote: &crate::ssh::SshConnection,
        path: &str,
        destination: &Path,
        cancel: CancelToken,
    ) -> Result<(), RepositoryFileError> {
        let dest_str = destination.to_string_lossy().into_owned();
        let dst_io = local_io_path(destination);

        match retry_transient_windows_io(|| std::fs::symlink_metadata(dst_io.as_ref())) {
            Ok(_) => {
                return Err(RepositoryFileError::Io {
                    message: "destination already exists".to_owned(),
                    path: Some(dest_str),
                });
            }

            Err(err) if err.kind() == io::ErrorKind::NotFound => {}

            Err(err) => {
                emit_file_io_error(&self.runner, "download", &dest_str, &err);
                return Err(io_error_with_path(err, &dest_str));
            }
        }

        let records = remote
            .read_files(&[path.to_owned()], INLINE_READ_BUDGET, cancel.clone())
            .await
            .map_err(map_ssh_error)?;

        let record = records
            .into_iter()
            .next()
            .unwrap_or(RemoteFileRecord::Missing);

        match record {
            RemoteFileRecord::Missing => Err(RepositoryFileError::NotFound {
                path: path.to_owned(),
            }),

            RemoteFileRecord::Content { data, .. } => {
                use std::io::Write;

                let mut dest_file = retry_transient_windows_io(|| {
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(dst_io.as_ref())
                })
                .map_err(|err| {
                    emit_file_io_error(&self.runner, "download", &dest_str, &err);
                    io_error_with_path(err, &dest_str)
                })?;

                let write_res = dest_file.write_all(&data);
                drop(dest_file);

                if let Err(err) = write_res {
                    let _ = remove_local_entry_if_exists(destination);
                    emit_file_io_error(&self.runner, "download", &dest_str, &err);
                    return Err(io_error_with_path(err, &dest_str));
                }

                Ok(())
            }

            RemoteFileRecord::Oversized { .. } => {
                let found = remote
                    .download_file(path, destination, cancel)
                    .await
                    .map_err(map_ssh_error)?;

                if !found {
                    return Err(RepositoryFileError::NotFound {
                        path: path.to_owned(),
                    });
                }

                Ok(())
            }
        }
    }
}

/// 按 POSIX 斜杠语义消解 `.`、`..` 与多重斜杠，与 Swift `RemotePosixPath.standardized` 完全一致。
pub(crate) fn normalize_remote_posix_path(path: &str) -> String {
    let is_absolute = path.starts_with('/');
    let mut components: Vec<&str> = Vec::new();

    for component in path.split('/').filter(|segment| !segment.is_empty()) {
        match component {
            "." => continue,

            ".." if !components.is_empty() && components.last() != Some(&"..") => {
                components.pop();
            }

            ".." if is_absolute => continue,

            _ => components.push(component),
        }
    }

    let prefix = if is_absolute { "/" } else { "" };
    format!("{prefix}{}", components.join("/"))
}

/// 按平台原语删除单个本机文件、目录符号链接 / NTFS Junction 或目录树；
/// Windows 上对超长路径自动应用逐字前缀，并对瞬时共享 / 区域锁冲突执行有界重试。
pub(crate) fn remove_local_entry(path: &Path) -> io::Result<()> {
    let io_path = local_io_path(path);
    let meta = retry_transient_windows_io(|| std::fs::symlink_metadata(io_path.as_ref()))?;

    match remove_kind_from_metadata(&meta) {
        LocalRemoveKind::File => {
            retry_transient_windows_io(|| std::fs::remove_file(io_path.as_ref()))
        }

        LocalRemoveKind::DirectoryLink => {
            retry_transient_windows_io(|| std::fs::remove_dir(io_path.as_ref()))
        }

        LocalRemoveKind::DirectoryTree => {
            retry_transient_windows_io(|| std::fs::remove_dir_all(io_path.as_ref()))
        }
    }
}

/// 删除本机路径（若目标已不存在则视为空操作直接返回成功）。
pub(crate) fn remove_local_entry_if_exists(path: &Path) -> io::Result<()> {
    match remove_local_entry(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// 构造远端连接尚未就绪时的统一传输不可用错误。
pub(super) fn remote_unavailable_error() -> RepositoryFileError {
    RepositoryFileError::Execution(GitExecutionError::Ssh(SshError::new(
        SshErrorKind::Unavailable,
    )))
}

/// 构造协作取消错误。
pub(super) fn cancelled_error(operation: &str) -> RepositoryFileError {
    RepositoryFileError::Execution(GitExecutionError::Git(GitError::cancelled(&[
        operation.to_owned()
    ])))
}

/// 解析最长已存在本机祖先的符号链接并剥离 Windows 逐字前缀，再拼接并清理剩余路径分量。
fn normalize_local_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }

    let raw = Path::new(path);
    let components: Vec<Component<'_>> = raw.components().collect();

    for split_idx in (1..=components.len()).rev() {
        let prefix: PathBuf = components[..split_idx].iter().collect();
        let io_prefix = local_io_path(&prefix);

        if let Ok(canonical) = std::fs::canonicalize(io_prefix.as_ref()) {
            let base = strip_windows_verbatim_prefix(&canonical);
            let joined = append_and_clean_components(base, &components[split_idx..]);
            return joined.to_string_lossy().into_owned();
        }
    }

    if raw.is_relative()
        && let Ok(canonical_cwd) = std::fs::canonicalize(".")
    {
        let base = strip_windows_verbatim_prefix(&canonical_cwd);
        let joined = append_and_clean_components(base, &components);
        return joined.to_string_lossy().into_owned();
    }

    clean_components_lexically(&components)
        .to_string_lossy()
        .into_owned()
}

/// 将剩余路径分量拼接到已规范化的祖先路径上，同时消解 `.` 与 `..`。
fn append_and_clean_components(mut base: PathBuf, remainder: &[Component<'_>]) -> PathBuf {
    for component in remainder {
        match component {
            Component::CurDir => {}

            Component::ParentDir => {
                base.pop();
            }

            Component::Normal(segment) => {
                base.push(segment);
            }

            Component::RootDir | Component::Prefix(_) => {}
        }
    }

    base
}

/// 无可用已存在祖先时的纯词法路径清理回退。
fn clean_components_lexically(components: &[Component<'_>]) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();

    for &component in components {
        match component {
            Component::CurDir => {}

            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }

                Some(Component::RootDir | Component::Prefix(_)) => {}

                _ => stack.push(Component::ParentDir),
            },

            other => stack.push(other),
        }
    }

    stack.iter().collect()
}

/// 将 `SystemTime` 转换为相对 `UNIX_EPOCH` 的秒数（兼容早于 1970 年的负时间戳）。
fn system_time_to_unix_secs(time: SystemTime) -> Option<f64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => Some(duration.as_secs_f64()),
        Err(err) => Some(-err.duration().as_secs_f64()),
    }
}

/// Unix 平台检查路径是否为具备当前用户可执行权限的普通文件。
#[cfg(unix)]
fn is_executable_file(path: &str) -> bool {
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }

    let Ok(c_path) = std::ffi::CString::new(path) else {
        return false;
    };

    // SAFETY: `c_path` 以 NUL 结尾且仅在本调用期间以只读指针传给 POSIX `access`。
    unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

/// Windows 平台检查路径是否为普通文件（超长路径自动转换逐字前缀）。
#[cfg(windows)]
fn is_executable_file(path: &str) -> bool {
    let io_path = local_io_path(Path::new(path));
    std::fs::metadata(io_path.as_ref()).is_ok_and(|meta| meta.is_file())
}

/// 将本机路径转换为适合当前平台文件系统 API 使用的路径；
/// Windows 上自动对超长路径与已有逐字前缀执行规范长路径转换，非 Windows 零分配直通。
fn local_io_path(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    {
        Cow::Owned(to_extended_length_path(path))
    }

    #[cfg(not(windows))]
    {
        Cow::Borrowed(path)
    }
}

/// 根据 `symlink_metadata` 判断本机删除条目应调用的原语分类。
fn remove_kind_from_metadata(meta: &std::fs::Metadata) -> LocalRemoveKind {
    #[cfg(windows)]
    {
        use std::os::windows::fs::{FileTypeExt, MetadataExt};

        classify_windows_remove_kind(
            meta.file_type().is_symlink_dir(),
            meta.file_attributes(),
            meta.is_dir(),
        )
    }

    #[cfg(not(windows))]
    {
        if meta.is_dir() {
            LocalRemoveKind::DirectoryTree
        } else {
            LocalRemoveKind::File
        }
    }
}

/// 将 `SshOperationError` 映射为统一的 `RepositoryFileError::Execution`。
fn map_ssh_error(error: SshOperationError) -> RepositoryFileError {
    RepositoryFileError::Execution(GitExecutionError::from_ssh_operation_error(error))
}

/// 将 `std::io::Error` 封装为携带上下文路径的 `RepositoryFileError::Io`。
fn io_error_with_path(error: io::Error, path: &str) -> RepositoryFileError {
    RepositoryFileError::Io {
        message: error.to_string(),
        path: Some(path.to_owned()),
    }
}

/// 记录隐私安全的文件 I/O 失败日志：路径放入 `Private` 字段，错误类别放在 `Public` 字段。
fn emit_file_io_error(runner: &GitRunner, operation: &str, path: &str, error: &io::Error) {
    runner.runtime().emit_log(
        "RepositoryFiles",
        DiagnosticLevel::Error,
        "文件操作失败",
        &[
            DiagnosticEntry {
                label: "操作".to_owned(),
                value: DiagnosticField::Public(operation.to_owned()),
            },
            DiagnosticEntry {
                label: "类别".to_owned(),
                value: DiagnosticField::Public(format!("{:?}", error.kind())),
            },
            DiagnosticEntry {
                label: "路径".to_owned(),
                value: DiagnosticField::Private(path.to_owned()),
            },
        ],
    );
}
