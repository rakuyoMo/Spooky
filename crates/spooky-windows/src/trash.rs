//! Windows 回收站移入与原位还原适配器（`LocalTrashPort`）。

#![allow(clippy::result_large_err)]

#[cfg(any(windows, test))]
use std::collections::HashMap;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use spooky_core::engine::wire::windows_path_equivalence_key;
use spooky_core::files::{LocalTrashPort, RepositoryFileError, RepositoryTrashResult};
use spooky_core::git::TrashedItem;

use crate::filesystem::strip_extended_length_prefix;

#[cfg(any(windows, test))]
use spooky_core::engine::wire::normalize_windows_path;

#[cfg(any(windows, test))]
use crate::filesystem::clean_absolute_windows_path_for_verbatim;

/// Win32 错误码：`ERROR_FILE_EXISTS`（目标文件已存在，非覆盖移动或创建被拒绝）。
#[cfg(windows)]
const WINDOWS_ERROR_FILE_EXISTS: i32 = 80;

/// Win32 错误码：`ERROR_ALREADY_EXISTS`（目标文件或目录已存在）。
#[cfg(windows)]
const WINDOWS_ERROR_ALREADY_EXISTS: i32 = 183;

/// NTFS 重解析点标签：`IO_REPARSE_TAG_MOUNT_POINT`（NTFS Junction 与卷挂载点）。
#[cfg(any(windows, test))]
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

/// NTFS 重解析点标签：`IO_REPARSE_TAG_SYMLINK`（文件或目录符号链接）。
#[cfg(any(windows, test))]
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

/// Windows 云同步占位重解析点基础标签（`IO_REPARSE_TAG_CLOUD`..`IO_REPARSE_TAG_CLOUD_F`）。
#[cfg(any(windows, test))]
const IO_REPARSE_TAG_CLOUD_BASE: u32 = 0x9000_001A;

/// Windows 云同步占位重解析点子版本掩码（`IO_REPARSE_TAG_CLOUD_MASK`）。
#[cfg(any(windows, test))]
const IO_REPARSE_TAG_CLOUD_MASK: u32 = 0x0000_F000;

/// Windows 重解析点缓冲区头部的解析分类。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReparsePointKind {
    /// NTFS Junction 或挂载点（`IO_REPARSE_TAG_MOUNT_POINT`），携带精确的 `REPARSE_DATA_BUFFER` 字节数。
    MountPoint {
        /// 传给 `FSCTL_SET_REPARSE_POINT` 的完整缓冲区字节长度（`8 + ReparseDataLength`）。
        payload_len: usize,
    },

    /// 文件或目录符号链接（`IO_REPARSE_TAG_SYMLINK`）。
    Symlink,

    /// 云同步占位目录或文件（`IO_REPARSE_TAG_CLOUD*`）。
    Cloud,

    /// 其他非符号链接、非挂载点重解析点标签。
    Other(u32),
}

/// 目录项在文件系统上的存在状态（不跟随悬空符号链接）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryPresence {
    /// 目录项自身存在（包含悬空符号链接）。
    Exists,

    /// 目录项不存在。
    Missing,
}

/// Windows 回收站底层文件与 Shell 操作后端抽象，便于全平台确定性单测注入。
pub trait RecycleBinBackend: Send + Sync {
    /// 不跟随符号链接地检查目录项是否存在。
    fn check_entry_presence(&self, path: &Path) -> io::Result<EntryPresence>;

    /// 检查已存在的路径（跟随符号链接后）是否为目录，用于校验还原目标的既有祖先未被普通文件占用。
    fn is_existing_directory(&self, path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|meta| meta.is_dir())
    }

    /// 解析符号链接并剥离逐字前缀，返回规范路径；解析失败时回退原路径。
    fn canonicalize_path(&self, path: &Path) -> PathBuf;

    /// 判断目标路径是否为操作系统卷根或目录挂载点。
    fn is_volume_root(&self, path: &Path) -> bool;

    /// 返回当前用户主目录路径（用于仓库目录删除保护核对）。
    fn home_directory(&self) -> Option<String>;

    /// 返回全部受保护的用户主目录候选路径（默认仅含 `home_directory()`；
    /// 真实 Windows 后端同时收集 `FOLDERID_Profile` 与环境变量，避免修改 `USERPROFILE` 绕过保护）。
    fn protected_home_directories(&self) -> Vec<String> {
        self.home_directory().into_iter().collect()
    }

    /// 前置探测目标路径所在卷是否支持回收站（例如排除远程网络共享与只读光驱）。
    fn check_recycle_bin_supported(&self, path: &Path) -> Result<(), RepositoryFileError> {
        let _ = path;
        Ok(())
    }

    /// 将已校验存在的文件或目录批次移入 Windows 回收站，并返回对应的 `$Recycle.Bin` 路径。
    fn move_entries_to_recycle_bin(
        &self,
        paths: &[String],
    ) -> Result<Vec<TrashedItem>, RepositoryFileError>;

    /// 递归创建缺失的上级目录。
    fn create_parent_dirs(&self, parent: &Path) -> io::Result<()>;

    /// 将单个回收站条目移回原工作区路径（同卷优先重命名，跨卷安全复制校验后删源）。
    fn restore_entry(&self, from: &Path, to: &Path) -> Result<(), RepositoryFileError>;

    /// 尽力清理 `$Recycle.Bin` 内配对的 `$Ixxxxxx` 元数据文件，失败不阻塞主还原流程。
    fn remove_metadata_file_best_effort(&self, path: &Path);
}

/// Windows 平台本机废纸篓访问端口实现（`LocalTrashPort`）与仓库目录移入回收站保护入口。
#[derive(Clone)]
pub struct WindowsRecycleBin {
    /// 可替换的底层文件与 Windows Shell 后端。
    backend: Arc<dyn RecycleBinBackend>,
}

impl Default for WindowsRecycleBin {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsRecycleBin {
    /// 创建绑定宿主机系统回收站后端的 `WindowsRecycleBin` 实例。
    pub fn new() -> Self {
        Self {
            backend: Arc::new(SystemRecycleBinBackend),
        }
    }

    /// 使用自定义后端创建实例（供测试验证全有或全无校验、重复目标拦截与受保护目录规则）。
    pub fn with_backend(backend: Arc<dyn RecycleBinBackend>) -> Self {
        Self { backend }
    }

    /// 删除书签时将整个本机仓库目录移入回收站：
    /// 用户主目录及其祖先、盘符根、UNC 共享根或卷挂载点返回 `Protected`；
    /// 目录不存在返回 `Missing`；普通仓库目录移入回收站后返回 `Moved`。
    pub fn trash_repository_directory(
        &self,
        path: &str,
    ) -> Result<RepositoryTrashResult, RepositoryFileError> {
        validate_trash_path(path)?;

        let target_path = Path::new(path);

        match self.backend.check_entry_presence(target_path) {
            Ok(EntryPresence::Missing) => return Ok(RepositoryTrashResult::Missing),
            Ok(EntryPresence::Exists) => {}

            Err(error) => {
                return Err(RepositoryFileError::Io {
                    message: error.to_string(),
                    path: Some(path.to_owned()),
                });
            }
        }

        let resolved_target = self.backend.canonicalize_path(target_path);

        if self.is_target_protected(path, target_path, &resolved_target) {
            return Ok(RepositoryTrashResult::Protected);
        }

        self.move_to_trash(&[path.to_owned()])?;
        Ok(RepositoryTrashResult::Moved)
    }

    /// 同时保护原始与解析符号链接后的目标路径、全部候选用户主目录及其规范祖先，以及卷根与挂载点。
    fn is_target_protected(
        &self,
        raw_path: &str,
        target_path: &Path,
        resolved_target: &Path,
    ) -> bool {
        let resolved_target_str = resolved_target.to_string_lossy();

        if is_protected_repository_path(raw_path, None)
            || is_protected_repository_path(&resolved_target_str, None)
            || self.backend.is_volume_root(target_path)
            || self.backend.is_volume_root(resolved_target)
        {
            return true;
        }

        for raw_home in self.backend.protected_home_directories() {
            if raw_home.is_empty() {
                continue;
            }

            let resolved_home = self
                .backend
                .canonicalize_path(Path::new(&raw_home))
                .to_string_lossy()
                .into_owned();

            if is_protected_repository_path(raw_path, Some(&raw_home))
                || is_protected_repository_path(raw_path, Some(&resolved_home))
                || is_protected_repository_path(&resolved_target_str, Some(&raw_home))
                || is_protected_repository_path(&resolved_target_str, Some(&resolved_home))
            {
                return true;
            }
        }

        false
    }

    /// 逆序将本批次已还原至工作区的条目移回原回收站 `$R` 路径，返回全部未能回滚的滞留工作区条目及底层错误。
    fn rollback_restored_entries(
        &self,
        restored: &[(&Path, &Path)],
    ) -> Vec<(PathBuf, RepositoryFileError)> {
        let mut failures = Vec::new();

        for &(original_recycled, restored_destination) in restored.iter().rev() {
            if let Err(error) = self
                .backend
                .restore_entry(restored_destination, original_recycled)
            {
                failures.push((restored_destination.to_path_buf(), error));
            }
        }

        failures
    }
}

impl LocalTrashPort for WindowsRecycleBin {
    fn move_to_trash(&self, paths: &[String]) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }

        let mut seen_paths = HashSet::with_capacity(paths.len());

        // 在送入后端前对整批路径做全量前置校验（格式、去重、存在性、受保护目录 / 卷根与回收站支持性）。
        for path in paths {
            validate_trash_path(path)?;

            let path_key = windows_path_equivalence_key(path);

            if !seen_paths.insert(path_key) {
                return Err(RepositoryFileError::NotFound { path: path.clone() });
            }

            let target_path = Path::new(path);

            match self.backend.check_entry_presence(target_path) {
                Ok(EntryPresence::Exists) => {}

                Ok(EntryPresence::Missing) => {
                    return Err(RepositoryFileError::NotFound { path: path.clone() });
                }

                Err(error) => {
                    return Err(RepositoryFileError::Io {
                        message: error.to_string(),
                        path: Some(path.clone()),
                    });
                }
            }

            let resolved_target = self.backend.canonicalize_path(target_path);

            if self.is_target_protected(path, target_path, &resolved_target) {
                return Err(RepositoryFileError::UnsupportedPath);
            }

            self.backend.check_recycle_bin_supported(&resolved_target)?;
        }

        self.backend.move_entries_to_recycle_bin(paths)
    }

    fn put_back(&self, items: &[TrashedItem]) -> Result<(), RepositoryFileError> {
        if items.is_empty() {
            return Ok(());
        }

        let mut moves = Vec::with_capacity(items.len());
        let mut seen_sources = HashSet::with_capacity(items.len());
        let mut seen_destinations = HashSet::with_capacity(items.len());

        // 阶段一（全有或全无）：先核对每一项位置信息完整、无重复源 / 目标、且源在回收站而原位置空闲。
        for item in items {
            let Some(location) = item.location.as_deref().filter(|loc| !loc.is_empty()) else {
                return Err(RepositoryFileError::TrashedItemsUnavailable);
            };

            validate_trash_path(&item.path)?;
            validate_trash_path(location)?;

            let from_key = windows_path_equivalence_key(location);
            let to_key = windows_path_equivalence_key(&item.path);

            if !seen_sources.insert(from_key) || !seen_destinations.insert(to_key) {
                return Err(RepositoryFileError::TrashedItemsUnavailable);
            }

            let from_path = Path::new(location);
            let to_path = Path::new(&item.path);

            match self.backend.check_entry_presence(from_path) {
                Ok(EntryPresence::Exists) => {}
                Ok(EntryPresence::Missing) => {
                    return Err(RepositoryFileError::TrashedItemsUnavailable);
                }

                Err(error) => {
                    return Err(RepositoryFileError::Io {
                        message: error.to_string(),
                        path: Some(location.to_owned()),
                    });
                }
            }

            match self.backend.check_entry_presence(to_path) {
                Ok(EntryPresence::Missing) => {}

                Ok(EntryPresence::Exists) => {
                    return Err(RepositoryFileError::TrashedItemsUnavailable);
                }

                Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                    return Err(RepositoryFileError::TrashedItemsUnavailable);
                }

                Err(error) => {
                    return Err(RepositoryFileError::Io {
                        message: error.to_string(),
                        path: Some(item.path.clone()),
                    });
                }
            }

            // 校验目标路径最近的已存在祖先确实是目录，防止父路径被同名普通文件占用而触发半批还原失败。
            ensure_existing_ancestor_is_directory(self.backend.as_ref(), to_path)?;

            moves.push((from_path, to_path));
        }

        // 拦截同批次内互为祖先与后代的目标路径（例如同时还原 `dir` 与 `dir\a.txt`），避免前一项占位导致后一项半批失败。
        if has_ancestor_destination_conflict(&seen_destinations) {
            return Err(RepositoryFileError::TrashedItemsUnavailable);
        }

        // 阶段二：先还原全部 `$R` 数据项，中途失败时逆序回滚前序项且绝不提前清理任何 `$I` 元数据。
        let mut restored: Vec<(&Path, &Path)> = Vec::with_capacity(moves.len());

        for &(from_path, to_path) in &moves {
            if let Some(parent) = to_path.parent().filter(|dir| !dir.as_os_str().is_empty())
                && let Err(error) = self.backend.create_parent_dirs(parent)
            {
                let rollback_failures = self.rollback_restored_entries(&restored);
                let trigger = RepositoryFileError::Io {
                    message: error.to_string(),
                    path: Some(to_path.to_string_lossy().into_owned()),
                };

                if !rollback_failures.is_empty() {
                    return Err(format_put_back_rollback_failure_error(
                        &trigger,
                        &rollback_failures,
                    ));
                }

                return Err(trigger);
            }

            if let Err(error) = self.backend.restore_entry(from_path, to_path) {
                let rollback_failures = self.rollback_restored_entries(&restored);

                if !rollback_failures.is_empty() {
                    return Err(format_put_back_rollback_failure_error(
                        &error,
                        &rollback_failures,
                    ));
                }

                return Err(match error {
                    RepositoryFileError::DestinationExists => {
                        RepositoryFileError::TrashedItemsUnavailable
                    }

                    other => other,
                });
            }

            restored.push((from_path, to_path));
        }

        // 仅当整批全部数据项均成功就位后，才统一尽力清理配对的 `$Ixxxxxx` 元数据文件。
        for (from_path, _) in moves {
            if let Some(companion) = recycle_bin_metadata_companion_path(from_path) {
                self.backend.remove_metadata_file_best_effort(&companion);
            }
        }

        Ok(())
    }
}

/// 判断目标路径是否属于禁止整体移入回收站的受保护目录：
/// 包括用户主目录及其所有祖先、Windows 盘符根（`C:\`）、UNC 共享根（`\\server\share`）、
/// 无盘符卷 GUID 根（`\\?\Volume{...}\`）以及根目录。
pub fn is_protected_repository_path(target_path: &str, home_dir: Option<&str>) -> bool {
    let target_key = windows_path_equivalence_key(target_path);

    if is_lexical_volume_root_key(&target_key) {
        return true;
    }

    if let Some(home) = home_dir.filter(|value| !value.is_empty()) {
        let home_key = windows_path_equivalence_key(home);

        if is_same_or_ancestor_key(&target_key, &home_key) {
            return true;
        }
    }

    false
}

/// 根据 `$Recycle.Bin` 中被还原数据文件（`$Rxxxxxx...`）路径推导同目录下配对的 `$Ixxxxxx...` 元数据文件路径。
///
/// 仅当路径严格位于 `$Recycle.Bin` 顶层（FAT）或 `$Recycle.Bin\<SID>`（NTFS）下，
/// 且文件名以 `$R` / `$r` 开头并包含非空后缀时返回 `Some`，避免误命中 `$Recycle.Bin` 自身或内部子文件。
pub fn recycle_bin_metadata_companion_path(recycle_item_path: &Path) -> Option<PathBuf> {
    let raw = recycle_item_path.to_str()?;
    let trimmed = raw.trim_end_matches(['/', '\\']);

    if trimmed.is_empty() {
        return None;
    }

    let segments: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty())
        .collect();

    let recycle_bin_pos = segments
        .iter()
        .position(|segment| segment.eq_ignore_ascii_case("$Recycle.Bin"))?;

    // `$Recycle.Bin` 之后必须严格剩余 1 段（FAT: `$Recycle.Bin\$R...`）或 2 段（NTFS: `$Recycle.Bin\<SID>\$R...`）。
    let depth_after_root = segments.len().checked_sub(recycle_bin_pos + 1)?;

    if !matches!(depth_after_root, 1 | 2) {
        return None;
    }

    let file_name = *segments.last()?;
    let suffix = file_name
        .strip_prefix("$R")
        .or_else(|| file_name.strip_prefix("$r"))?;

    if suffix.is_empty() {
        return None;
    }

    let split_pos = trimmed.rfind(['/', '\\'])?;
    let sep = &trimmed[split_pos..=split_pos];
    let dir = &trimmed[..split_pos];

    Some(PathBuf::from(format!("{dir}{sep}$I{suffix}")))
}

/// 将绝对路径剥离逐字前缀并对 `.` / `..` 执行词法消解，生成适合 Shell API 解析的规范 Windows 路径。
#[cfg(any(windows, test))]
pub(crate) fn canonicalize_shell_parsing_path_str(raw: &str) -> String {
    let stripped = strip_extended_length_prefix(Path::new(raw));
    let stripped_str = stripped.to_string_lossy();

    if let Some((cleaned, _)) = clean_absolute_windows_path_for_verbatim(&stripped_str) {
        return cleaned;
    }

    normalize_windows_path(&stripped_str)
}

/// 跨卷还原时执行纯文件系统安全复制、校验并在完全成功后删除源项（绕开 Windows Shell 对 `$Recycle.Bin` 的 `COPYENGINE_E_CANNOT_MOVE_FROM_RECYCLE_BIN` 限制）。
///
/// 目标已存在时返回 `DestinationExists` 且绝不覆盖；复制或删源任一步失败均自动回滚刚复制到工作区的目标副本并保留回收站源项。
pub(crate) fn copy_entry_and_remove_source(
    from: &Path,
    to: &Path,
) -> Result<(), RepositoryFileError> {
    let from_io = trash_io_path(from);
    let to_io = trash_io_path(to);

    copy_entry_and_remove_source_with(
        &from_io,
        &to_io,
        from,
        to,
        remove_source_entry_after_copy,
        remove_copied_target,
    )
}

/// 隔离回调体内的 Rust panic，防止跨越外部 ABI 边界展开导致进程中止。
#[cfg(any(windows, test))]
pub(crate) fn run_callback_panic_isolated<T, E, F>(
    body: F,
    on_panic: impl FnOnce() -> E,
) -> Result<T, E>
where
    F: FnOnce() -> Result<T, E>,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(result) => result,
        Err(_) => Err(on_panic()),
    }
}

/// 汇总一次批量移入回收站后各条目捕获到的 `$Recycle.Bin` 路径。
///
/// 当底层删除已执行完毕但未能取回某项的 `$R` 文件系统路径时，返回明确的 `Io` 错误而非误报 `TrashUnavailable`。
#[cfg(any(windows, test))]
pub(crate) fn collect_recycled_items(
    paths: &[String],
    source_keys: &[String],
    recycled_by_source_key: &HashMap<String, Option<String>>,
    ordered_recycled: &[Option<String>],
) -> Result<Vec<TrashedItem>, RepositoryFileError> {
    let mut items = Vec::with_capacity(paths.len());
    let allow_ordered_fallback = ordered_recycled.len() == paths.len();

    for (index, original_path) in paths.iter().enumerate() {
        let recycled = source_keys
            .get(index)
            .and_then(|key| recycled_by_source_key.get(key))
            .cloned()
            .flatten()
            .or_else(|| {
                allow_ordered_fallback
                    .then(|| ordered_recycled.get(index).cloned().flatten())
                    .flatten()
            })
            .filter(|loc| !loc.is_empty());

        let Some(location) = recycled else {
            return Err(RepositoryFileError::Io {
                message: "Windows Recycle Bin moved the item but did not report its recycled filesystem path".to_owned(),
                path: Some(original_path.clone()),
            });
        };

        items.push(TrashedItem {
            path: original_path.clone(),
            location: Some(location),
        });
    }

    Ok(items)
}

/// 校验传入回收站接口的路径非空且不含 NUL 或回车换行控制字符。
fn validate_trash_path(path: &str) -> Result<(), RepositoryFileError> {
    if path.is_empty() || path.bytes().any(|byte| matches!(byte, 0 | b'\r' | b'\n')) {
        return Err(RepositoryFileError::UnsupportedPath);
    }

    Ok(())
}

/// 向上查找目标路径最近的已存在祖先，确认其为目录而非普通文件或悬空链接。
fn ensure_existing_ancestor_is_directory(
    backend: &dyn RecycleBinBackend,
    target_path: &Path,
) -> Result<(), RepositoryFileError> {
    let mut cursor = target_path.parent();

    while let Some(ancestor) = cursor {
        if ancestor.as_os_str().is_empty() {
            break;
        }

        match backend.check_entry_presence(ancestor) {
            Ok(EntryPresence::Missing) => {
                cursor = ancestor.parent();
            }

            Ok(EntryPresence::Exists) => {
                if !backend.is_existing_directory(ancestor) {
                    return Err(RepositoryFileError::TrashedItemsUnavailable);
                }

                break;
            }

            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                return Err(RepositoryFileError::TrashedItemsUnavailable);
            }

            Err(error) => {
                return Err(RepositoryFileError::Io {
                    message: error.to_string(),
                    path: Some(ancestor.to_string_lossy().into_owned()),
                });
            }
        }
    }

    Ok(())
}

/// 检查一批目标规范键中是否存在互为严格祖先与后代的冲突（例如同时还原 `dir` 与 `dir\a.txt`）。
fn has_ancestor_destination_conflict(destination_keys: &HashSet<String>) -> bool {
    for key in destination_keys {
        let mut cursor = key.as_str();

        while let Some(sep_pos) = cursor.rfind('\\') {
            let candidate_prefix = &cursor[..sep_pos];

            let parent = if sep_pos == 0 {
                // 单根 `\` 的祖先。
                r"\"
            } else if sep_pos == 2
                && cursor.as_bytes()[0].is_ascii_alphabetic()
                && cursor.as_bytes()[1] == b':'
            {
                // 盘符根保留末尾反斜杠（如 `c:\`）。
                &cursor[..=sep_pos]
            } else if is_volume_guid_root_key(candidate_prefix) {
                // 无盘符卷 GUID 根保留末尾反斜杠（如 `\\?\volume{...}\`）。
                &cursor[..=sep_pos]
            } else {
                candidate_prefix
            };

            if parent == cursor {
                break;
            }

            if destination_keys.contains(parent) {
                return true;
            }

            if parent == r"\"
                || is_drive_root_key(parent)
                || is_volume_guid_root_key(parent)
                || parent == r"\\"
            {
                break;
            }

            cursor = parent;
        }
    }

    false
}

/// 构造包含原触发错误与逆序回滚失败详情的 `RepositoryFileError::Io`，如实透传工作区部分残留状态。
fn format_put_back_rollback_failure_error(
    trigger_error: &RepositoryFileError,
    rollback_failures: &[(PathBuf, RepositoryFileError)],
) -> RepositoryFileError {
    let details: Vec<String> = rollback_failures
        .iter()
        .map(|(path, err)| format!("{} ({err})", path.to_string_lossy()))
        .collect();

    let first_path = rollback_failures
        .first()
        .map(|(path, _)| path.to_string_lossy().into_owned());

    RepositoryFileError::Io {
        message: format!(
            "partial restore left items in working copy because rollback failed after error ({trigger_error}): {}",
            details.join("; ")
        ),
        path: first_path,
    }
}

/// 跨卷复制并删源核心流程（支持注入删源与目标回滚清理钩子以便跨平台确定性测试）。
///
/// 仅当复制校验与删源均成功后才解除外层回滚守卫；删源失败时自动清理刚复制到工作区的 `to_io`，
/// 若清理 `to_io` 也失败则在返回的 `RepositoryFileError::Io` 中明确标明双份残留状态。
fn copy_entry_and_remove_source_with<FRemove, FRollback>(
    from_io: &Path,
    to_io: &Path,
    from_display: &Path,
    to_display: &Path,
    remove_source: FRemove,
    rollback_dest: FRollback,
) -> Result<(), RepositoryFileError>
where
    FRemove: FnOnce(&Path) -> io::Result<()>,
    FRollback: FnOnce(&Path) -> io::Result<()>,
{
    // 预检目标路径：非 `NotFound` 的权限或共享冲突错误一律如实透传，绝不误判为目标空闲。
    match fs::symlink_metadata(to_io) {
        Ok(_) => return Err(RepositoryFileError::DestinationExists),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}

        Err(error) => {
            return Err(RepositoryFileError::Io {
                message: error.to_string(),
                path: Some(to_display.to_string_lossy().into_owned()),
            });
        }
    }

    copy_entry_recursively(from_io, to_io).map_err(|error| {
        if is_already_exists_io_error(&error) {
            RepositoryFileError::DestinationExists
        } else {
            RepositoryFileError::Io {
                message: error.to_string(),
                path: Some(to_display.to_string_lossy().into_owned()),
            }
        }
    })?;

    // 外层持有针对新建目标 `to_io` 的回滚清理守卫，确保删源失败或异常展开时不遗留工作区副本。
    let mut dest_guard = CopyRollbackGuard::new(to_io.to_path_buf());

    match remove_source(from_io) {
        Ok(()) => {
            dest_guard.disarm();
            Ok(())
        }

        Err(remove_error) => {
            dest_guard.disarm();

            match rollback_dest(to_io) {
                Ok(()) => Err(RepositoryFileError::Io {
                    message: format!(
                        "failed to remove recycled source after cross-volume copy (copied destination rolled back): {remove_error}"
                    ),
                    path: Some(from_display.to_string_lossy().into_owned()),
                }),

                Err(cleanup_error) => Err(RepositoryFileError::Io {
                    message: format!(
                        "duplicate copy left in working copy and recycle bin: failed to remove recycled source '{}' ({remove_error}) and failed to roll back destination copy ({cleanup_error})",
                        from_display.to_string_lossy()
                    ),
                    path: Some(to_display.to_string_lossy().into_owned()),
                }),
            }
        }
    }
}

/// 析构回滚守卫：跨卷复制或删源中途失败及异常展开时自动删除刚创建的目标，绝不遗留残片。
struct CopyRollbackGuard {
    /// 目标路径。
    path: PathBuf,

    /// 是否在析构时执行清理。
    active: bool,
}

impl CopyRollbackGuard {
    /// 创建处于激活状态的复制回滚守卫。
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    /// 目标复制校验与后续提交全部完成后解除回滚清理。
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CopyRollbackGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }

        let _ = remove_copied_target(&self.path);
    }
}

/// 递归复制文件、符号链接、目录重解析点或目录树至不存在的新目标位置，中途失败自动回滚清理半截目标。
fn copy_entry_recursively(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    let file_type = meta.file_type();

    #[cfg(windows)]
    if file_type.is_symlink() || is_directory_reparse_point(&meta) {
        use std::os::windows::fs::MetadataExt;

        use crate::filesystem::WINDOWS_FILE_ATTRIBUTE_DIRECTORY;

        let raw_reparse = win32::read_reparse_point_buffer(from)?;

        match classify_reparse_point_buffer(&raw_reparse) {
            Some(ReparsePointKind::MountPoint { payload_len }) => {
                return win32::create_mount_point_reparse(to, &raw_reparse[..payload_len]);
            }

            Some(ReparsePointKind::Symlink) => {
                return copy_symlink_entry(from, to, &meta);
            }

            Some(ReparsePointKind::Cloud) => {
                if (meta.file_attributes() & WINDOWS_FILE_ATTRIBUTE_DIRECTORY) != 0 {
                    return copy_directory_tree_recursively(from, to);
                }

                return copy_regular_file_checked(from, to, &meta);
            }

            Some(ReparsePointKind::Other(tag)) => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!(
                        "unsupported Windows reparse point (tag 0x{tag:08X}) during cross-volume restore"
                    ),
                ));
            }

            None => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "malformed Windows reparse point buffer during cross-volume restore",
                ));
            }
        }
    }

    #[cfg(not(windows))]
    if file_type.is_symlink() {
        return copy_symlink_entry(from, to, &meta);
    }

    if file_type.is_file() {
        return copy_regular_file_checked(from, to, &meta);
    }

    if file_type.is_dir() {
        return copy_directory_tree_recursively(from, to);
    }

    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "unsupported filesystem entry type during cross-volume restore",
    ))
}

/// 创建目标目录并递归复制全部子目录项，中途失败通过回滚守卫清理半截目录。
fn copy_directory_tree_recursively(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    let mut guard = CopyRollbackGuard::new(to.to_path_buf());

    for entry_res in fs::read_dir(from)? {
        let entry = entry_res?;
        let child_src = entry.path();
        let child_dst = to.join(entry.file_name());
        copy_entry_recursively(&child_src, &child_dst)?;
    }

    guard.disarm();
    Ok(())
}

/// 独占创建新目标文件、完整拷贝并校验写入字节数与落盘状态，失败自动删除半截目标。
fn copy_regular_file_checked(from: &Path, to: &Path, source_meta: &fs::Metadata) -> io::Result<()> {
    let expected_len = source_meta.len();
    let mut reader = fs::File::open(from)?;
    let mut writer = OpenOptions::new().write(true).create_new(true).open(to)?;
    let mut guard = CopyRollbackGuard::new(to.to_path_buf());

    let copy_result = (|| -> io::Result<()> {
        let copied = io::copy(&mut reader, &mut writer)?;
        writer.flush()?;
        writer.sync_all()?;

        if copied != expected_len {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!("short copy during cross-volume restore: {copied} != {expected_len}"),
            ));
        }

        Ok(())
    })();

    // 在调整权限或可能触发回滚清理前先显式关闭读写句柄，避免 Windows 上句柄占用冲突。
    drop(writer);
    drop(reader);
    copy_result?;

    // 尽量保留原文件的只读等权限位（失败不阻塞内容已校验完成的还原）。
    let _ = fs::set_permissions(to, source_meta.permissions());

    let dest_meta = fs::symlink_metadata(to)?;

    if dest_meta.len() != expected_len {
        return Err(io::Error::other(
            "restored file size mismatch after cross-volume copy",
        ));
    }

    guard.disarm();
    Ok(())
}

/// 复制符号链接本身（不跟随目标内容），准确区分文件与目录型符号链接。
fn copy_symlink_entry(from: &Path, to: &Path, source_meta: &fs::Metadata) -> io::Result<()> {
    let target = fs::read_link(from)?;

    #[cfg(unix)]
    {
        let _ = source_meta;
        std::os::unix::fs::symlink(target, to)
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::{FileTypeExt, MetadataExt};

        use crate::filesystem::WINDOWS_FILE_ATTRIBUTE_DIRECTORY;

        let file_type = source_meta.file_type();
        let is_dir_link = if file_type.is_symlink_dir() {
            true
        } else if file_type.is_symlink_file() {
            false
        } else {
            (source_meta.file_attributes() & WINDOWS_FILE_ATTRIBUTE_DIRECTORY) != 0
        };

        if is_dir_link {
            std::os::windows::fs::symlink_dir(target, to)
        } else {
            std::os::windows::fs::symlink_file(target, to)
        }
    }
}

/// 安全移除跨卷复制刚创建的目标条目（不跟随符号链接或目录重解析点）。
fn remove_copied_target(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };

    if is_directory_reparse_point(&meta) {
        return fs::remove_dir(path);
    }

    if meta.file_type().is_dir() {
        return match fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(_) => {
                let _ = clear_readonly_recursive(path);
                fs::remove_dir_all(path)
            }
        };
    }

    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = clear_readonly_single(path);
            fs::remove_file(path)
        }
    }
}

/// 目标复制校验全部通过后删除回收站中的源条目；若源条目带只读属性（如 Git 对象文件）则先解除只读再删。
fn remove_source_entry_after_copy(from: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;

    if is_directory_reparse_point(&meta) {
        #[cfg(windows)]
        if win32::is_cloud_directory_reparse_point(from) {
            return match fs::remove_dir_all(from) {
                Ok(()) => Ok(()),
                Err(_) => {
                    let _ = clear_readonly_recursive(from);
                    fs::remove_dir_all(from)
                }
            };
        }

        return fs::remove_dir(from);
    }

    let file_type = meta.file_type();

    if file_type.is_dir() {
        return match fs::remove_dir_all(from) {
            Ok(()) => Ok(()),
            Err(_) => {
                let _ = clear_readonly_recursive(from);
                fs::remove_dir_all(from)
            }
        };
    }

    match fs::remove_file(from) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = clear_readonly_single(from);
            fs::remove_file(from)
        }
    }
}

/// 解析 Windows `REPARSE_DATA_BUFFER` 原始缓冲区并校验长度边界，区分 NTFS Junction、符号链接、云占位与其它标签。
#[cfg(any(windows, test))]
fn classify_reparse_point_buffer(buffer: &[u8]) -> Option<ReparsePointKind> {
    if buffer.len() < 8 {
        return None;
    }

    let tag = u32::from_le_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
    let data_len = u16::from_le_bytes([buffer[4], buffer[5]]);
    let payload_len = 8usize.checked_add(usize::from(data_len))?;

    if payload_len > buffer.len() {
        return None;
    }

    if tag == IO_REPARSE_TAG_MOUNT_POINT {
        // `MountPointReparseBuffer` 头部包含 4 个 `u16` 偏移与长度字段，至少需 8 字节数据。
        if data_len < 8 {
            return None;
        }

        return Some(ReparsePointKind::MountPoint { payload_len });
    }

    if tag == IO_REPARSE_TAG_SYMLINK {
        return Some(ReparsePointKind::Symlink);
    }

    if (tag & !IO_REPARSE_TAG_CLOUD_MASK) == IO_REPARSE_TAG_CLOUD_BASE {
        return Some(ReparsePointKind::Cloud);
    }

    Some(ReparsePointKind::Other(tag))
}

/// 解除单个文件或目录的只读属性（不跟随符号链接与目录重解析点），确保删除带只读位的临时回滚文件或回收站源项时不因权限被拒。
fn clear_readonly_single(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;

    if meta.file_type().is_symlink() || is_directory_reparse_point(&meta) {
        return Ok(());
    }

    let mut perms = meta.permissions();

    if perms.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(path, perms)?;
    }

    Ok(())
}

/// 递归解除目录树内的只读属性（绝不穿透符号链接与目录重解析点修改外部目标目录属性）。
fn clear_readonly_recursive(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;

    if meta.file_type().is_symlink() || is_directory_reparse_point(&meta) {
        return Ok(());
    }

    let _ = clear_readonly_single(path);

    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let _ = clear_readonly_recursive(&entry.path());
        }
    }

    Ok(())
}

/// 判断规范等价键是否为 Windows 盘符根（如 `c:\` 或裸盘符 `c:`）。
fn is_drive_root_key(key: &str) -> bool {
    let bytes = key.as_bytes();

    (bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || (bytes.len() == 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\')
}

/// 判断规范等价键是否为 UNC 共享根（`\\server\share`）或其更上层（`\\server`、`\\`）。
fn is_unc_share_root_or_above_key(key: &str) -> bool {
    if key.starts_with(r"\\?\") || key.starts_with(r"\\.\") {
        return false;
    }

    let Some(rest) = key.strip_prefix(r"\\") else {
        return false;
    };

    rest.split('\\')
        .filter(|segment| !segment.is_empty())
        .count()
        <= 2
}

/// 判断规范等价键是否为无盘符挂载卷 GUID 根（`\\?\volume{<guid>}\` 或无尾随斜杠形式）。
fn is_volume_guid_root_key(key: &str) -> bool {
    let Some(after_prefix) = key.strip_prefix(r"\\?\volume{") else {
        return false;
    };

    let Some(close_brace) = after_prefix.find('}') else {
        return false;
    };

    if close_brace == 0 || after_prefix[..close_brace].contains('\\') {
        return false;
    }

    let tail = &after_prefix[close_brace + 1..];
    tail.is_empty() || tail == r"\"
}

/// 判断规范等价键在词法上是否为根路径、盘符根、UNC 共享根或无盘符卷 GUID 根。
fn is_lexical_volume_root_key(key: &str) -> bool {
    key.is_empty()
        || key == r"\"
        || key == "/"
        || is_drive_root_key(key)
        || is_unc_share_root_or_above_key(key)
        || is_volume_guid_root_key(key)
}

/// 判断输入路径经词法规范化后是否为卷根。
fn is_lexical_volume_root_path(path: &Path) -> bool {
    let key = windows_path_equivalence_key(&path.to_string_lossy());
    is_lexical_volume_root_key(&key)
}

/// 判断规范等价键 `candidate` 是否与 `descendant` 相同或是其严格祖先目录（严格按分隔符边界匹配）。
fn is_same_or_ancestor_key(candidate: &str, descendant: &str) -> bool {
    if candidate == descendant {
        return true;
    }

    if candidate.ends_with('\\') {
        return descendant.starts_with(candidate);
    }

    descendant.starts_with(candidate) && descendant.as_bytes().get(candidate.len()) == Some(&b'\\')
}

/// 判断 `io::Error` 是否表示目标路径已存在（Windows 上额外覆盖 `ERROR_FILE_EXISTS` 与 `ERROR_ALREADY_EXISTS`）。
fn is_already_exists_io_error(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        error.kind() == io::ErrorKind::AlreadyExists
            || matches!(
                error.raw_os_error(),
                Some(WINDOWS_ERROR_FILE_EXISTS | WINDOWS_ERROR_ALREADY_EXISTS)
            )
    }

    #[cfg(not(windows))]
    {
        error.kind() == io::ErrorKind::AlreadyExists
    }
}

/// 判断移动错误是否为跨卷失败（含 Windows `ERROR_NOT_SAME_DEVICE = 17`）。
fn is_cross_volume_rename_error(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        win32::is_cross_volume_error(error)
    }

    #[cfg(not(windows))]
    {
        error.kind() == io::ErrorKind::CrossesDevices
    }
}

/// 判断目录项元数据是否为 Windows 目录型符号链接或 NTFS 目录重解析点（Junction）。
fn is_directory_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::{FileTypeExt, MetadataExt};

        use crate::filesystem::{LocalRemoveKind, classify_windows_remove_kind};

        classify_windows_remove_kind(
            meta.file_type().is_symlink_dir(),
            meta.file_attributes(),
            meta.is_dir(),
        ) == LocalRemoveKind::DirectoryLink
    }

    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// 将文件系统路径转换为适合当前平台低层文件 API 使用的路径（Windows 上自动应用逐字长路径）。
fn trash_io_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        crate::filesystem::to_extended_length_path(path)
    }

    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// 在非 Windows 平台上执行非覆盖同卷移动：普通文件采用原子 `hard_link` + 删源，
/// 符号链接采用原子 `symlink` + 删源，目录先校验目标空缺后移动，绝不静默覆盖既有文件。
#[cfg(not(windows))]
fn move_entry_no_replace_unix(from: &Path, to: &Path) -> io::Result<()> {
    let src_meta = fs::symlink_metadata(from)?;
    let file_type = src_meta.file_type();

    if file_type.is_file() {
        fs::hard_link(from, to)?;

        if let Err(error) = fs::remove_file(from)
            && error.kind() != io::ErrorKind::NotFound
        {
            let _ = fs::remove_file(to);
            return Err(error);
        }

        return Ok(());
    }

    if file_type.is_symlink() {
        let target = fs::read_link(from)?;
        std::os::unix::fs::symlink(&target, to)?;

        if let Err(error) = fs::remove_file(from)
            && error.kind() != io::ErrorKind::NotFound
        {
            let _ = fs::remove_file(to);
            return Err(error);
        }

        return Ok(());
    }

    if file_type.is_dir() {
        match fs::symlink_metadata(to) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination directory or file already exists",
                ));
            }

            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        return fs::rename(from, to).map_err(|error| {
            if fs::symlink_metadata(to).is_ok()
                && matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists
                        | io::ErrorKind::DirectoryNotEmpty
                        | io::ErrorKind::NotADirectory
                )
            {
                io::Error::new(io::ErrorKind::AlreadyExists, error.to_string())
            } else {
                error
            }
        });
    }

    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "unsupported filesystem entry type during restore",
    ))
}

/// 宿主机系统回收站后端实现：Windows 上调用 COM `IFileOperation`，非 Windows 仅用于纯文件系统逻辑回退。
struct SystemRecycleBinBackend;

impl RecycleBinBackend for SystemRecycleBinBackend {
    fn check_entry_presence(&self, path: &Path) -> io::Result<EntryPresence> {
        let io_path = trash_io_path(path);

        match fs::symlink_metadata(&io_path) {
            Ok(_) => Ok(EntryPresence::Exists),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(EntryPresence::Missing),
            Err(error) => Err(error),
        }
    }

    fn is_existing_directory(&self, path: &Path) -> bool {
        let io_path = trash_io_path(path);

        crate::filesystem::retry_transient_windows_io(|| fs::metadata(&io_path))
            .is_ok_and(|meta| meta.is_dir())
    }

    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        let io_path = trash_io_path(path);

        match fs::canonicalize(&io_path) {
            Ok(canonical) => strip_extended_length_prefix(&canonical),
            Err(_) => strip_extended_length_prefix(path),
        }
    }

    fn is_volume_root(&self, path: &Path) -> bool {
        #[cfg(windows)]
        {
            is_lexical_volume_root_path(path) || win32::is_volume_root(path)
        }

        #[cfg(not(windows))]
        {
            is_lexical_volume_root_path(path)
        }
    }

    fn home_directory(&self) -> Option<String> {
        #[cfg(windows)]
        {
            win32::home_directory()
        }

        #[cfg(not(windows))]
        {
            std::env::var("HOME").ok().filter(|value| !value.is_empty())
        }
    }

    fn protected_home_directories(&self) -> Vec<String> {
        #[cfg(windows)]
        {
            win32::protected_home_directories()
        }

        #[cfg(not(windows))]
        {
            self.home_directory().into_iter().collect()
        }
    }

    fn check_recycle_bin_supported(&self, path: &Path) -> Result<(), RepositoryFileError> {
        #[cfg(windows)]
        {
            win32::check_recycle_bin_supported(path)
        }

        #[cfg(not(windows))]
        {
            let _ = path;
            Ok(())
        }
    }

    fn move_entries_to_recycle_bin(
        &self,
        paths: &[String],
    ) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        #[cfg(windows)]
        {
            win32::move_entries_to_recycle_bin(paths)
        }

        #[cfg(not(windows))]
        {
            let _ = paths;
            Err(RepositoryFileError::TrashUnavailable)
        }
    }

    fn create_parent_dirs(&self, parent: &Path) -> io::Result<()> {
        let io_path = trash_io_path(parent);
        crate::filesystem::retry_transient_windows_io(|| fs::create_dir_all(&io_path))
    }

    fn restore_entry(&self, from: &Path, to: &Path) -> Result<(), RepositoryFileError> {
        #[cfg(windows)]
        let move_result = win32::move_file_no_replace_with_retry(from, to);

        #[cfg(not(windows))]
        let move_result = move_entry_no_replace_unix(from, to);

        match move_result {
            Ok(()) => Ok(()),

            Err(error) if is_already_exists_io_error(&error) => {
                Err(RepositoryFileError::DestinationExists)
            }

            Err(error)
                if is_cross_volume_rename_error(&error)
                    || error.kind() == io::ErrorKind::Unsupported =>
            {
                copy_entry_and_remove_source(from, to)
            }

            Err(error) => Err(RepositoryFileError::Io {
                message: error.to_string(),
                path: Some(to.to_string_lossy().into_owned()),
            }),
        }
    }

    fn remove_metadata_file_best_effort(&self, path: &Path) {
        let io_path = trash_io_path(path);
        let _ = crate::filesystem::retry_transient_windows_io(|| fs::remove_file(&io_path));
    }
}

#[cfg(windows)]
mod win32 {
    use std::collections::{HashMap, HashSet};
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use spooky_core::engine::wire::windows_path_equivalence_key;
    use spooky_core::files::RepositoryFileError;
    use spooky_core::git::TrashedItem;
    use windows::Win32::Foundation::{E_ABORT, E_FAIL, ERROR_NOT_SAME_DEVICE};
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, COPYENGINE_E_RECYCLE_FORCE_NUKE,
        COPYENGINE_E_RECYCLE_PATH_TOO_LONG, COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
        COPYENGINE_E_RECYCLE_UNKNOWN_ERROR, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
        FOF_SILENT, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOLDERID_Profile, FileOperation,
        IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
        KF_FLAG_DEFAULT, SHCreateItemFromParsingName, SHGetKnownFolderPath, SIGDN_FILESYSPATH,
        TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    use windows_core::{HRESULT, PCWSTR, PWSTR, Ref, Result as WinResult, implement};

    use crate::environment::ComGuard;
    use crate::filesystem::{retry_transient_windows_io, to_extended_length_path};

    use super::{
        CopyRollbackGuard, ReparsePointKind, canonicalize_shell_parsing_path_str,
        classify_reparse_point_buffer, collect_recycled_items, is_lexical_volume_root_key,
        run_callback_panic_isolated,
    };

    /// Win32 `GetDriveTypeW` 返回值：远程网络驱动器（不支持本机回收站）。
    const DRIVE_REMOTE: u32 = 4;

    /// Win32 `GetDriveTypeW` 返回值：只读光盘驱动器（不支持本机回收站）。
    const DRIVE_CDROM: u32 = 5;

    /// Win32 I/O 控制码：`FSCTL_GET_REPARSE_POINT`。
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;

    /// Win32 I/O 控制码：`FSCTL_SET_REPARSE_POINT`。
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;

    /// Win32 重解析点数据缓冲区最大字节容量（`MAXIMUM_REPARSE_DATA_BUFFER_SIZE = 16 KiB`）。
    const MAXIMUM_REPARSE_DATA_BUFFER_SIZE: usize = 16 * 1024;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            hdevice: windows_sys::Win32::Foundation::HANDLE,
            dwiocontrolcode: u32,
            lpinbuffer: *const core::ffi::c_void,
            ninbuffersize: u32,
            lpoutbuffer: *mut core::ffi::c_void,
            noutbuffersize: u32,
            lpbytesreturned: *mut u32,
            lpoverlapped: *mut core::ffi::c_void,
        ) -> i32;
    }

    /// Win32 内核对象句柄 RAII 守卫，确保离开作用域时自动关闭。
    struct WinHandleGuard(windows_sys::Win32::Foundation::HANDLE);

    impl Drop for WinHandleGuard {
        fn drop(&mut self) {
            // SAFETY: 句柄由成功的 `CreateFileW` 返回且仅在此处关闭一次。
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }

    /// 读取指定重解析点的原始 `REPARSE_DATA_BUFFER` 字节（不跟随链接目标）。
    pub(super) fn read_reparse_point_buffer(path: &Path) -> io::Result<Vec<u8>> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };

        let wide = encode_wide_nul(path.as_os_str());

        // SAFETY: `wide` 为以 NUL 结尾的有效 UTF-16 路径，`dwDesiredAccess = 0` 支持读取受限重解析点属性。
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };

        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }

        let _handle_guard = WinHandleGuard(handle);
        let mut buffer = vec![0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE];
        let mut bytes_returned = 0u32;

        // SAFETY: `handle` 有效，`buffer` 为可写输出缓冲区且长度精确传入 `DeviceIoControl`。
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_GET_REPARSE_POINT,
                std::ptr::null(),
                0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };

        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        buffer.truncate(bytes_returned as usize);
        Ok(buffer)
    }

    /// 在不存在的新目标路径上原样重建 NTFS Junction / 挂载点（无需 `SeCreateSymbolicLinkPrivilege`）。
    pub(super) fn create_mount_point_reparse(to: &Path, reparse_payload: &[u8]) -> io::Result<()> {
        use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateDirectoryW, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        };

        let to_wide = encode_wide_nul(to.as_os_str());

        // SAFETY: `to_wide` 为以 NUL 结尾的有效 UTF-16 路径，目标已存在时由系统原子拒绝。
        let created = unsafe { CreateDirectoryW(to_wide.as_ptr(), std::ptr::null()) };

        if created == 0 {
            return Err(io::Error::last_os_error());
        }

        let mut dir_guard = CopyRollbackGuard::new(to.to_path_buf());

        // SAFETY: 刚创建的目标目录存在，`GENERIC_WRITE` 配合 `FILE_FLAG_OPEN_REPARSE_POINT` 满足 `FSCTL_SET_REPARSE_POINT` 权限要求。
        let handle = unsafe {
            CreateFileW(
                to_wide.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };

        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }

        let mut bytes_returned = 0u32;

        // SAFETY: `handle` 为有效目录句柄，`reparse_payload` 已校验为完整的 `REPARSE_DATA_BUFFER`。
        let ok = unsafe {
            let _handle_guard = WinHandleGuard(handle);

            DeviceIoControl(
                handle,
                FSCTL_SET_REPARSE_POINT,
                reparse_payload.as_ptr().cast(),
                reparse_payload.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };

        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        dir_guard.disarm();
        Ok(())
    }

    /// 判断路径是否为 Windows 云同步占位目录重解析点（`IO_REPARSE_TAG_CLOUD*`）。
    pub(super) fn is_cloud_directory_reparse_point(path: &Path) -> bool {
        read_reparse_point_buffer(path)
            .ok()
            .and_then(|buffer| classify_reparse_point_buffer(&buffer))
            == Some(ReparsePointKind::Cloud)
    }

    /// 同卷非覆盖移动辅助：使用 `MoveFileExW(..., 0)` 原子拒绝已存在目标，
    /// 遭遇杀毒软件或索引器瞬时共享 / 区域锁冲突时执行有界短退避重试。
    pub(super) fn move_file_no_replace_with_retry(from: &Path, to: &Path) -> io::Result<()> {
        let from_extended = to_extended_length_path(from);
        let to_extended = to_extended_length_path(to);
        let from_wide = encode_wide_nul(from_extended.as_os_str());
        let to_wide = encode_wide_nul(to_extended.as_os_str());

        retry_transient_windows_io(|| {
            // SAFETY: 源与目标均为以 NUL 结尾的有效 UTF-16 路径，`dwFlags = 0` 保证不覆盖已存在目标。
            let ok = unsafe {
                windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                    from_wide.as_ptr(),
                    to_wide.as_ptr(),
                    0,
                )
            };

            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
    }

    /// STA COM 单元生命周期守卫，离开作用域时自动调用 `CoUninitialize`。
    struct ComApartmentGuard;

    impl ComApartmentGuard {
        /// 在当前线程初始化单线程 COM 单元（STA）。
        fn init_sta() -> Result<Self, RepositoryFileError> {
            crate::environment::ensure_process_mta_pinned();

            // SAFETY: 当前函数仅在专属短生命周期工作线程入口处调用，确保 `CoUninitialize` 严格配对。
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
                .ok()
                .map_err(|error| RepositoryFileError::Io {
                    message: format!("CoInitializeEx(STA) failed: {error}"),
                    path: None,
                })?;

            Ok(Self)
        }
    }

    impl Drop for ComApartmentGuard {
        fn drop(&mut self) {
            // SAFETY: 与 `init_sta` 成功的 `CoInitializeEx` 一一配对。
            unsafe {
                CoUninitialize();
            }
        }
    }

    /// `CoTaskMemFree` 析构守卫，确保从 Shell 接口取回的 UTF-16 字符串绝不泄漏。
    pub(super) struct CoTaskMemPwstr(pub(super) PWSTR);

    impl CoTaskMemPwstr {
        /// 先校验非空指针，再将 COM 任务分配的 UTF-16 缓冲区解码为 Rust `String`。
        pub(super) fn to_string_checked(&self) -> Option<String> {
            if self.0.is_null() {
                return None;
            }

            // SAFETY: 已校验 `self.0` 非空，且指针由成功的 Shell 接口返回并以 NUL 结尾。
            unsafe { self.0.to_string() }.ok()
        }
    }

    impl Drop for CoTaskMemPwstr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: 指针由 COM 任务分配器分配，且仅在此处释放一次。
                unsafe {
                    CoTaskMemFree(Some(self.0.0 as *const core::ffi::c_void));
                }
            }
        }
    }

    /// 记录 `IFileOperationProgressSink` 回调收集到的删除结果与首个失败上下文。
    #[derive(Default)]
    struct DeleteSinkState {
        /// 按源路径规范键映射的 `$Recycle.Bin` 落盘路径。
        recycled_by_source_key: HashMap<String, Option<String>>,

        /// 按回调到达顺序记录的 `$Recycle.Bin` 落盘路径（兜底对齐用）。
        ordered_recycled: Vec<Option<String>>,

        /// 捕获到的首个失败 `HRESULT` 及关联源路径（若有）。
        first_failure: Option<(HRESULT, Option<String>)>,
    }

    /// 自定义 `IFileOperationProgressSink`，在 `PostDeleteItem` 中精确捕获 `$Recycle.Bin` 实际路径。
    #[implement(IFileOperationProgressSink)]
    struct RecycleProgressSink {
        /// 与调用线程共享的进度结果状态。
        state: Arc<Mutex<DeleteSinkState>>,
    }

    impl IFileOperationProgressSink_Impl for RecycleProgressSink_Impl {
        fn StartOperations(&self) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn FinishOperations(&self, _hrresult: HRESULT) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn PreRenameItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
        ) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn PostRenameItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
            _hrrename: HRESULT,
            _psinewlycreated: Ref<'_, IShellItem>,
        ) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn PreMoveItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psidestinationfolder: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
        ) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn PostMoveItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psidestinationfolder: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
            _hrmove: HRESULT,
            _psinewlycreated: Ref<'_, IShellItem>,
        ) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn PreCopyItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psidestinationfolder: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
        ) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn PostCopyItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psidestinationfolder: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
            _hrcopy: HRESULT,
            _psinewlycreated: Ref<'_, IShellItem>,
        ) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn PreDeleteItem(&self, dwflags: u32, psiitem: Ref<'_, IShellItem>) -> WinResult<()> {
            guard_com_callback(|| {
                // 在 `FOF_NOCONFIRMATION` 静默模式下，若目标卷不支持回收站或策略启用了 `NukeOnDelete=1`，
                // CopyEngine 不会置位 `TSF_DELETE_RECYCLE_IF_POSSIBLE`；此处必须在物理删除前硬拦截中止。
                if (dwflags & (TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32)) == 0 {
                    let source_path = psiitem
                        .as_ref()
                        .and_then(|item| shell_item_fs_path(item).ok());

                    let mut guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());

                    if guard.first_failure.is_none() {
                        guard.first_failure = Some((COPYENGINE_E_RECYCLE_FORCE_NUKE, source_path));
                    }

                    return Err(windows_core::Error::from(E_ABORT));
                }

                Ok(())
            })
        }

        fn PostDeleteItem(
            &self,
            _dwflags: u32,
            psiitem: Ref<'_, IShellItem>,
            hrdelete: HRESULT,
            psinewlycreated: Ref<'_, IShellItem>,
        ) -> WinResult<()> {
            guard_com_callback(|| {
                let mut guard = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());

                if hrdelete.is_err() {
                    let source_path = psiitem
                        .as_ref()
                        .and_then(|item| shell_item_fs_path(item).ok());

                    if guard.first_failure.is_none() {
                        guard.first_failure = Some((hrdelete, source_path));
                    }

                    return Ok(());
                }

                let created_path = psinewlycreated
                    .as_ref()
                    .and_then(|item| shell_item_fs_path(item).ok())
                    .filter(|path| !path.is_empty());

                if let Some(source_path) = psiitem
                    .as_ref()
                    .and_then(|item| shell_item_fs_path(item).ok())
                {
                    let key = windows_path_equivalence_key(&source_path);
                    guard
                        .recycled_by_source_key
                        .insert(key, created_path.clone());
                }

                guard.ordered_recycled.push(created_path);
                Ok(())
            })
        }

        fn PreNewItem(
            &self,
            _dwflags: u32,
            _psidestinationfolder: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
        ) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn PostNewItem(
            &self,
            _dwflags: u32,
            _psidestinationfolder: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
            _psztemplatename: &PCWSTR,
            _dwfileattributes: u32,
            _hrnew: HRESULT,
            _psinewlycreated: Ref<'_, IShellItem>,
        ) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn ResetTimer(&self) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn PauseTimer(&self) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }

        fn ResumeTimer(&self) -> WinResult<()> {
            guard_com_callback(|| Ok(()))
        }
    }

    /// 经 Windows `IFileOperation` 与 `FOFX_RECYCLEONDELETE` 将路径批次移入回收站并捕获 `$Recycle.Bin` 落盘路径。
    pub(super) fn move_entries_to_recycle_bin(
        paths: &[String],
    ) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        let paths_owned = paths.to_vec();

        run_on_sta_thread(move || move_entries_on_sta(&paths_owned))
    }

    /// 判断 `MoveFileExW` 错误是否为 Windows 跨卷移动失败（`ERROR_NOT_SAME_DEVICE = 17`）。
    pub(super) fn is_cross_volume_error(error: &io::Error) -> bool {
        error.kind() == io::ErrorKind::CrossesDevices
            || error.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE.0 as i32)
    }

    /// 通过词法卷根判定与 `GetVolumePathNameW` 判断目标路径是否为卷根或 NTFS 目录挂载点。
    pub(super) fn is_volume_root(path: &Path) -> bool {
        let Ok(resolved) = resolve_shell_parsing_path(path) else {
            return false;
        };

        let resolved_key = windows_path_equivalence_key(&resolved);

        if is_lexical_volume_root_key(&resolved_key) {
            return true;
        }

        let Some(volume_root) = query_volume_path_name(&resolved) else {
            return false;
        };

        windows_path_equivalence_key(&volume_root) == resolved_key
    }

    /// 前置检查目标路径所在卷是否支持本机回收站：排除 UNC 网络共享及远程 / 光盘驱动器。
    pub(super) fn check_recycle_bin_supported(path: &Path) -> Result<(), RepositoryFileError> {
        let resolved = resolve_shell_parsing_path(path)?;

        if resolved.starts_with(r"\\")
            && !resolved.starts_with(r"\\?\")
            && !resolved.starts_with(r"\\.\")
        {
            return Err(RepositoryFileError::TrashUnavailable);
        }

        if let Some(volume_root) = query_volume_path_name(&resolved) {
            let wide_root = encode_wide_nul(OsStr::new(&volume_root));

            // SAFETY: `wide_root` 为以 NUL 结尾的有效 UTF-16 卷根路径。
            let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide_root.as_ptr())) };

            if matches!(drive_type, DRIVE_REMOTE | DRIVE_CDROM) {
                return Err(RepositoryFileError::TrashUnavailable);
            }
        }

        Ok(())
    }

    /// 返回全部受保护的当前 Windows 用户主目录候选：同时采集 `SHGetKnownFolderPath(FOLDERID_Profile)`、
    /// `USERPROFILE` 与 `HOMEDRIVE + HOMEPATH`，确保外部篡改环境变量无法解除真实系统主目录的防删保护。
    pub(super) fn protected_home_directories() -> Vec<String> {
        let mut results = Vec::new();
        let mut seen = HashSet::new();

        let mut push_unique = |candidate: String| {
            if candidate.is_empty() {
                return;
            }

            let key = windows_path_equivalence_key(&candidate);

            if seen.insert(key) {
                results.push(candidate);
            }
        };

        if let Some(known_profile) = known_profile_directory() {
            push_unique(known_profile);
        }

        if let Ok(profile) = std::env::var("USERPROFILE") {
            push_unique(profile);
        }

        if let (Ok(drive), Ok(home_path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH"))
            && !drive.is_empty()
            && !home_path.is_empty()
        {
            push_unique(format!("{drive}{home_path}"));
        }

        results
    }

    /// 获取当前 Windows 用户主目录（优先系统 `FOLDERID_Profile`，缺失时回退环境变量）。
    pub(super) fn home_directory() -> Option<String> {
        protected_home_directories().into_iter().next()
    }

    /// 在 COM 回调边界内隔离 Rust panic，捕获时返回 `E_FAIL` 避免跨 `extern "system"` 展开。
    fn guard_com_callback<F>(body: F) -> WinResult<()>
    where
        F: FnOnce() -> WinResult<()>,
    {
        run_callback_panic_isolated(body, || windows_core::Error::from(E_FAIL))
    }

    /// 在专属 STA 线程上运行 COM 任务，隔离调用方线程的 MTA / STA 模式冲突。
    fn run_on_sta_thread<T, F>(task: F) -> Result<T, RepositoryFileError>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, RepositoryFileError> + Send + 'static,
    {
        let handle = std::thread::Builder::new()
            .name("spooky-win-trash-sta".to_owned())
            .spawn(move || {
                let _com = ComApartmentGuard::init_sta()?;
                task()
            })
            .map_err(|error| RepositoryFileError::Io {
                message: format!("failed to spawn STA thread: {error}"),
                path: None,
            })?;

        handle.join().map_err(|_| RepositoryFileError::Io {
            message: "Windows recycle bin STA thread panicked".to_owned(),
            path: None,
        })?
    }

    /// 在已初始化的 STA 线程内执行单次 `IFileOperation` 批次删除并汇总 `$Recycle.Bin` 路径。
    fn move_entries_on_sta(paths: &[String]) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        // SAFETY: 当前线程已通过 `ComApartmentGuard` 完成 STA 初始化。
        let file_op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }
            .map_err(|error| RepositoryFileError::Io {
                message: format!("CoCreateInstance(FileOperation) failed: {error}"),
                path: None,
            })?;

        // 启用 `FOFX_EARLYFAILURE` 并在回收站操作中隔离 Explorer 全局 `Ctrl+Z` 撤销栈。
        let flags = FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_NOERRORUI
            | FOF_SILENT
            | FOFX_EARLYFAILURE
            | FOFX_RECYCLEONDELETE;

        // SAFETY: `file_op` 为有效的本地 COM 接口实例。
        unsafe { file_op.SetOperationFlags(flags) }.map_err(|error| RepositoryFileError::Io {
            message: format!("IFileOperation::SetOperationFlags failed: {error}"),
            path: None,
        })?;

        let sink_state = Arc::new(Mutex::new(DeleteSinkState::default()));
        let sink: IFileOperationProgressSink = RecycleProgressSink {
            state: Arc::clone(&sink_state),
        }
        .into();

        // SAFETY: 注册的进度回调在 `PerformOperations` 结束后立即 `Unadvise`。
        let cookie = unsafe { file_op.Advise(&sink) }.map_err(|error| RepositoryFileError::Io {
            message: format!("IFileOperation::Advise failed: {error}"),
            path: None,
        })?;

        let mut source_keys = Vec::with_capacity(paths.len());

        let perform_result = (|| -> Result<(), RepositoryFileError> {
            for original_path in paths {
                let shell_path = resolve_shell_parsing_path(Path::new(original_path))?;
                let shell_item = create_shell_item(&shell_path, original_path)?;
                let canonical_source =
                    shell_item_fs_path(&shell_item).unwrap_or_else(|_| shell_path.clone());
                source_keys.push(windows_path_equivalence_key(&canonical_source));

                // SAFETY: `shell_item` 由 `SHCreateItemFromParsingName` 成功创建。
                unsafe { file_op.DeleteItem(&shell_item, None) }.map_err(|error| {
                    map_shell_hresult_error(error.code(), Some(original_path.clone()), "DeleteItem")
                })?;
            }

            // SAFETY: 全部通过预检的待删项均已入队，统一执行同步回收站操作。
            unsafe { file_op.PerformOperations() }.map_err(|error| {
                map_shell_hresult_error(error.code(), None, "PerformOperations")
            })?;

            Ok(())
        })();

        // SAFETY: 无论执行成功或失败均注销进度回调，防止 COM 引用残留。
        let _ = unsafe { file_op.Unadvise(cookie) };

        let state = sink_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Err(error) = perform_result {
            if let Some((hr, ref source_path)) = state.first_failure {
                return Err(map_shell_hresult_error(
                    hr,
                    source_path.clone(),
                    "DeleteItem",
                ));
            }

            return Err(error);
        }

        // SAFETY: `file_op` 仍在当前 STA 作用域内有效。
        let aborted = unsafe { file_op.GetAnyOperationsAborted() }
            .map(|flag| flag.as_bool())
            .unwrap_or(false);

        if aborted {
            if let Some((hr, ref source_path)) = state.first_failure {
                return Err(map_shell_hresult_error(
                    hr,
                    source_path.clone(),
                    "DeleteItem",
                ));
            }

            return Err(RepositoryFileError::Io {
                message: "Windows Shell recycle operation was aborted".to_owned(),
                path: None,
            });
        }

        if let Some((hr, ref source_path)) = state.first_failure {
            return Err(map_shell_hresult_error(
                hr,
                source_path.clone(),
                "DeleteItem",
            ));
        }

        collect_recycled_items(
            paths,
            &source_keys,
            &state.recycled_by_source_key,
            &state.ordered_recycled,
        )
    }

    /// 初始化当前线程 COM 后向系统查询真实 `FOLDERID_Profile` 主目录路径。
    fn known_profile_directory() -> Option<String> {
        let _com = ComGuard::initialize(COINIT_APARTMENTTHREADED).ok()?;

        // SAFETY: 当前线程已通过 `ComGuard` 确保 COM 就绪，返回指针由 `CoTaskMemPwstr` 判空解码并释放。
        let pwstr =
            unsafe { SHGetKnownFolderPath(&FOLDERID_Profile, KF_FLAG_DEFAULT, None) }.ok()?;
        let guard = CoTaskMemPwstr(pwstr);
        guard.to_string_checked().filter(|path| !path.is_empty())
    }

    /// 调用 `GetVolumePathNameW` 查询给定规范路径所属的卷根或挂载点路径。
    fn query_volume_path_name(resolved_path: &str) -> Option<String> {
        let wide_input = encode_wide_nul(OsStr::new(resolved_path));
        let mut buffer = vec![0u16; wide_input.len().saturating_add(64).max(320)];

        // SAFETY: `wide_input` 以 NUL 结尾，`buffer` 为可写 UTF-16 输出缓冲区。
        let ok = unsafe { GetVolumePathNameW(PCWSTR(wide_input.as_ptr()), &mut buffer) };

        if ok.is_err() {
            return None;
        }

        let nul_pos = buffer
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(buffer.len());
        let volume_root = String::from_utf16_lossy(&buffer[..nul_pos]);

        (!volume_root.is_empty()).then_some(volume_root)
    }

    /// 将输入路径转为适合 `SHCreateItemFromParsingName` 使用的规范绝对 Windows 路径（消解 `.` 与 `..`）。
    fn resolve_shell_parsing_path(path: &Path) -> Result<String, RepositoryFileError> {
        let absolute: PathBuf = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|error| RepositoryFileError::Io {
                    message: error.to_string(),
                    path: Some(path.to_string_lossy().into_owned()),
                })?
                .join(path)
        };

        Ok(canonicalize_shell_parsing_path_str(
            &absolute.to_string_lossy(),
        ))
    }

    /// 从 Windows 绝对路径字符串创建 `IShellItem`。
    fn create_shell_item(
        shell_path: &str,
        original_display: &str,
    ) -> Result<IShellItem, RepositoryFileError> {
        let wide = encode_wide_nul(OsStr::new(shell_path));

        // SAFETY: `wide` 为以 NUL 结尾的有效 UTF-16 字符串。
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.map_err(|error| {
            RepositoryFileError::Io {
                message: format!("SHCreateItemFromParsingName failed: {error}"),
                path: Some(original_display.to_owned()),
            }
        })
    }

    /// 读取 `IShellItem` 对应的文件系统绝对路径并安全释放 COM 分配的字符串内存。
    fn shell_item_fs_path(item: &IShellItem) -> Result<String, RepositoryFileError> {
        // SAFETY: `item` 为有效的 `IShellItem` 引用，返回指针交由 `CoTaskMemPwstr` 释放。
        let pwstr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.map_err(|error| {
            RepositoryFileError::Io {
                message: format!("IShellItem::GetDisplayName failed: {error}"),
                path: None,
            }
        })?;

        let guard = CoTaskMemPwstr(pwstr);
        guard
            .to_string_checked()
            .ok_or_else(|| RepositoryFileError::Io {
                message: "failed to decode Windows Shell path".to_owned(),
                path: None,
            })
    }

    /// 将 Shell 删除返回的官方 `HRESULT` 分类映射为 `TrashUnavailable` 或 `Io` 错误。
    fn map_shell_hresult_error(
        hr: HRESULT,
        path: Option<String>,
        context: &str,
    ) -> RepositoryFileError {
        if hr == COPYENGINE_E_RECYCLE_UNKNOWN_ERROR
            || hr == COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
            || hr == COPYENGINE_E_RECYCLE_FORCE_NUKE
            || hr == COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
            || hr == COPYENGINE_E_RECYCLE_PATH_TOO_LONG
        {
            return RepositoryFileError::TrashUnavailable;
        }

        RepositoryFileError::Io {
            message: format!(
                "Windows Shell {context} failed with HRESULT 0x{:08X}",
                hr.0 as u32
            ),
            path,
        }
    }

    /// 将 `OsStr` 编码为以 NUL 结尾的 UTF-16 码元数组。
    fn encode_wide_nul(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// 测试隔离临时目录原子序号计数器。
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// 退出作用域时自动清理的临时测试目录守卫。
    struct TempDirGuard {
        /// 临时目录路径。
        root: PathBuf,
    }

    impl TempDirGuard {
        /// 在系统临时目录下创建唯一测试目录。
        fn new(prefix: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let raw = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
            fs::create_dir_all(&raw).expect("create temp test dir");
            let root = fs::canonicalize(&raw).unwrap_or(raw);
            Self { root }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// 基于真实临时目录的可观测模拟回收站后端，用于在全平台验证 `put_back` 与仓库目录保护契约。
    struct MockRecycleBinBackend {
        /// 模拟回收站根目录（形如 `<tmp>/$Recycle.Bin/S-1-5-test`）。
        recycle_dir: PathBuf,

        /// 模拟的用户主目录路径。
        home_dir: Option<String>,

        /// 模拟符号链接规范路径覆盖表（按等价键映射）。
        canonical_overrides: Mutex<HashMap<String, PathBuf>>,

        /// 模拟卷根路径集合（按等价键保存）。
        volume_roots: Mutex<HashSet<String>>,

        /// 记录所有实际触发的 `move_entries_to_recycle_bin` 批次。
        moved_batches: Mutex<Vec<Vec<String>>>,

        /// 记录所有实际触发的 `restore_entry` 对。
        restored_pairs: Mutex<Vec<(PathBuf, PathBuf)>>,

        /// 自增回收站条目序号。
        next_item_id: AtomicU64,
    }

    impl MockRecycleBinBackend {
        /// 创建带模拟 `$Recycle.Bin` 目录与可选主目录的后端。
        fn new(recycle_dir: PathBuf, home_dir: Option<String>) -> Self {
            fs::create_dir_all(&recycle_dir).expect("create mock recycle dir");

            Self {
                recycle_dir,
                home_dir,
                canonical_overrides: Mutex::new(HashMap::new()),
                volume_roots: Mutex::new(HashSet::new()),
                moved_batches: Mutex::new(Vec::new()),
                restored_pairs: Mutex::new(Vec::new()),
                next_item_id: AtomicU64::new(1),
            }
        }
    }

    impl RecycleBinBackend for MockRecycleBinBackend {
        fn check_entry_presence(&self, path: &Path) -> io::Result<EntryPresence> {
            match fs::symlink_metadata(path) {
                Ok(_) => Ok(EntryPresence::Exists),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(EntryPresence::Missing),
                Err(error) => Err(error),
            }
        }

        fn canonicalize_path(&self, path: &Path) -> PathBuf {
            let key = windows_path_equivalence_key(&path.to_string_lossy());

            if let Some(mapped) = self.canonical_overrides.lock().unwrap().get(&key) {
                return mapped.clone();
            }

            fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }

        fn is_volume_root(&self, path: &Path) -> bool {
            let key = windows_path_equivalence_key(&path.to_string_lossy());
            self.volume_roots.lock().unwrap().contains(&key)
        }

        fn home_directory(&self) -> Option<String> {
            self.home_dir.clone()
        }

        fn move_entries_to_recycle_bin(
            &self,
            paths: &[String],
        ) -> Result<Vec<TrashedItem>, RepositoryFileError> {
            self.moved_batches.lock().unwrap().push(paths.to_vec());
            let mut items = Vec::with_capacity(paths.len());

            for path in paths {
                let id = self.next_item_id.fetch_add(1, Ordering::Relaxed);
                let data_name = format!("$R{id:06}.item");
                let meta_name = format!("$I{id:06}.item");
                let recycled_path = self.recycle_dir.join(data_name);
                let meta_path = self.recycle_dir.join(meta_name);

                fs::rename(path, &recycled_path).map_err(|error| RepositoryFileError::Io {
                    message: error.to_string(),
                    path: Some(path.clone()),
                })?;

                // 同步写入模拟 `$Ixxxxxx` 元数据文件，验证还原时顺带清理行为。
                fs::write(&meta_path, path.as_bytes()).expect("write mock $I metadata");

                items.push(TrashedItem {
                    path: path.clone(),
                    location: Some(recycled_path.to_string_lossy().into_owned()),
                });
            }

            Ok(items)
        }

        fn create_parent_dirs(&self, parent: &Path) -> io::Result<()> {
            fs::create_dir_all(parent)
        }

        fn restore_entry(&self, from: &Path, to: &Path) -> Result<(), RepositoryFileError> {
            self.restored_pairs
                .lock()
                .unwrap()
                .push((from.to_path_buf(), to.to_path_buf()));

            fs::rename(from, to).map_err(|error| RepositoryFileError::Io {
                message: error.to_string(),
                path: Some(to.to_string_lossy().into_owned()),
            })
        }

        fn remove_metadata_file_best_effort(&self, path: &Path) {
            let _ = fs::remove_file(path);
        }
    }

    #[test]
    fn protected_repository_path_covers_home_ancestors_drive_roots_and_unc_shares() {
        let home = Some(r"C:\Users\Alice");

        // 盘符根、UNC 共享根、主目录及其祖先目录一律受保护。
        for protected in [
            r"C:\",
            "c:/",
            r"\\?\C:\",
            r"\\server\share",
            r"\\Server\Share\",
            "//server/share/",
            r"\\?\UNC\server\share\",
            r"C:\Users\Alice",
            "c:/users/alice/",
            r"C:\Users",
            "/",
            r"\",
        ] {
            assert!(
                is_protected_repository_path(protected, home),
                "expected protected path: {protected}"
            );
        }

        // 主目录内的仓库、与主目录名前缀相似的兄弟目录、以及 UNC 共享下的子仓库均允许移入。
        for allowed in [
            r"C:\Users\Alice\Projects\Spooky",
            r"C:\Users\Al",
            r"C:\Users\Alice2",
            r"D:\Repos\App",
            r"\\server\share\repo",
        ] {
            assert!(
                !is_protected_repository_path(allowed, home),
                "unexpectedly protected path: {allowed}"
            );
        }
    }

    #[test]
    fn protected_path_resolves_dotdot_and_blocks_volume_guid_roots() {
        let home = Some(r"C:\Users\Alice");

        // 经由 `..` 回到主目录或祖先的路径必须被拦截。
        assert!(is_protected_repository_path(
            r"C:\Users\Alice\Projects\..",
            home
        ));
        assert!(is_protected_repository_path(
            r"C:\Users\Alice\Projects\..\..",
            home
        ));

        // 无盘符卷 GUID 根及其 `..` 折叠回卷根的路径必须被拦截。
        assert!(is_protected_repository_path(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\",
            home
        ));
        assert!(is_protected_repository_path(
            r"//?/volume{12345678-1234-1234-1234-123456789abc}/Repo/..",
            home
        ));

        // 无盘符卷内的普通仓库子目录仍允许移入回收站。
        assert!(!is_protected_repository_path(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Repo",
            home
        ));
    }

    #[test]
    fn put_back_never_overwrites_concurrent_destination_and_rolls_back_preserving_metadata() {
        // 1. 系统后端的同卷还原严禁覆盖已存在的目标文件。
        let dir = TempDirGuard::new("spooky-win-trash-no-overwrite");
        let recycle_src = dir.root.join("$R000001.txt");
        let existing_dst = dir.root.join("target.txt");
        fs::write(&recycle_src, b"from-recycle-bin").expect("write recycle src");
        fs::write(&existing_dst, b"precious-current-file").expect("write existing dst");

        let system_backend = SystemRecycleBinBackend;
        let err = system_backend
            .restore_entry(&recycle_src, &existing_dst)
            .expect_err("restore_entry must refuse to overwrite existing destination");
        assert_eq!(err, RepositoryFileError::DestinationExists);
        assert_eq!(
            fs::read(&existing_dst).expect("existing dst intact"),
            b"precious-current-file"
        );
        assert_eq!(
            fs::read(&recycle_src).expect("recycle src intact"),
            b"from-recycle-bin"
        );

        // 2. 跨卷复制遇已存在目标同样必须返回 `DestinationExists`。
        let cross_err = copy_entry_and_remove_source(&recycle_src, &existing_dst)
            .expect_err("cross-volume copy must refuse existing destination");
        assert_eq!(cross_err, RepositoryFileError::DestinationExists);

        // 3. 多项 `put_back` 阶段二中途失败时，必须回滚已还原的前序项并完整保留全部 `$I` 元数据文件。
        struct RaceOnSecondRestoreBackend {
            /// 内层模拟后端。
            inner: MockRecycleBinBackend,

            /// 触发竞态注入的目标还原路径（命中时模拟外部并发落地同名文件后执行真实非覆盖还原）。
            race_target: PathBuf,
        }

        impl RecycleBinBackend for RaceOnSecondRestoreBackend {
            fn check_entry_presence(&self, path: &Path) -> io::Result<EntryPresence> {
                self.inner.check_entry_presence(path)
            }

            fn canonicalize_path(&self, path: &Path) -> PathBuf {
                self.inner.canonicalize_path(path)
            }

            fn is_volume_root(&self, path: &Path) -> bool {
                self.inner.is_volume_root(path)
            }

            fn home_directory(&self) -> Option<String> {
                self.inner.home_directory()
            }

            fn move_entries_to_recycle_bin(
                &self,
                paths: &[String],
            ) -> Result<Vec<TrashedItem>, RepositoryFileError> {
                self.inner.move_entries_to_recycle_bin(paths)
            }

            fn create_parent_dirs(&self, parent: &Path) -> io::Result<()> {
                self.inner.create_parent_dirs(parent)
            }

            fn restore_entry(&self, from: &Path, to: &Path) -> Result<(), RepositoryFileError> {
                if to == self.race_target {
                    fs::write(to, b"raced-in-before-restore").expect("inject raced destination");
                }

                SystemRecycleBinBackend.restore_entry(from, to)
            }

            fn remove_metadata_file_best_effort(&self, path: &Path) {
                self.inner.remove_metadata_file_best_effort(path);
            }
        }

        let recycle_dir = dir.root.join("$Recycle.Bin").join("S-1-5-race");
        let work_dir = dir.root.join("work");
        fs::create_dir_all(&work_dir).expect("create work dir");

        let file_a = work_dir.join("a.txt");
        let file_b = work_dir.join("b.txt");
        fs::write(&file_a, b"alpha-data").expect("write a");
        fs::write(&file_b, b"beta-data").expect("write b");

        let race_backend = Arc::new(RaceOnSecondRestoreBackend {
            inner: MockRecycleBinBackend::new(recycle_dir, None),
            race_target: file_b.clone(),
        });
        let bin = WindowsRecycleBin::with_backend(
            Arc::clone(&race_backend) as Arc<dyn RecycleBinBackend>
        );

        let trashed = bin
            .move_to_trash(&[
                file_a.to_string_lossy().into_owned(),
                file_b.to_string_lossy().into_owned(),
            ])
            .expect("move both items to trash");

        let put_back_err = bin
            .put_back(&trashed)
            .expect_err("put_back must fail when second item races with concurrent destination");
        assert_eq!(put_back_err, RepositoryFileError::TrashedItemsUnavailable);

        // 第 2 项并发新文件保持原样不被覆盖。
        assert_eq!(
            fs::read(&file_b).expect("raced file intact"),
            b"raced-in-before-restore"
        );

        // 第 1 项必须被回滚回回收站原 `$R` 路径，工作区第 1 项位置恢复空闲。
        assert!(
            !file_a.exists(),
            "first item should be rolled back from work dir"
        );

        for item in &trashed {
            let loc = Path::new(item.location.as_deref().unwrap());
            assert!(
                loc.exists(),
                "recycled data item must remain intact: {loc:?}"
            );

            let companion =
                recycle_bin_metadata_companion_path(loc).expect("expected $I companion");
            assert!(
                companion.exists(),
                "$I metadata must not be deleted on failed batch: {companion:?}"
            );
        }
    }

    #[test]
    fn move_to_trash_blocks_protected_paths_in_batch_before_touching_any_item() {
        let dir = TempDirGuard::new("spooky-win-trash-batch-guard");
        let recycle_dir = dir.root.join("$Recycle.Bin").join("S-1-5-guard");
        let home_dir = dir.root.join("Users").join("Alice");
        let work_file = home_dir.join("Projects").join("a.txt");
        fs::create_dir_all(work_file.parent().unwrap()).expect("create project dir");
        fs::write(&work_file, b"keep-me").expect("write work file");

        let backend = Arc::new(MockRecycleBinBackend::new(
            recycle_dir,
            Some(home_dir.to_string_lossy().into_owned()),
        ));
        let bin =
            WindowsRecycleBin::with_backend(Arc::clone(&backend) as Arc<dyn RecycleBinBackend>);

        let err = bin
            .move_to_trash(&[
                work_file.to_string_lossy().into_owned(),
                home_dir.to_string_lossy().into_owned(),
            ])
            .expect_err("batch containing protected home dir must be rejected");
        assert_eq!(err, RepositoryFileError::UnsupportedPath);
        assert!(backend.moved_batches.lock().unwrap().is_empty());
        assert!(work_file.exists());
    }

    #[test]
    fn callback_panic_isolation_and_missing_recycled_path_reporting() {
        // 1. 回调体触发 panic 时必须被捕获并转为错误结果，严禁跨越外部 ABI 展开。
        let ok: Result<usize, &str> = run_callback_panic_isolated(|| Ok(7), || "E_FAIL");
        assert_eq!(ok, Ok(7));

        let panicked: Result<(), &str> = run_callback_panic_isolated(
            || {
                panic!("simulated callback panic");
            },
            || "E_FAIL",
        );
        assert_eq!(panicked, Err("E_FAIL"));

        // 2. 删除已执行但未捕获 `$R` 路径时，必须返回 `Io` 错误，严禁谎报 `TrashUnavailable`。
        let paths = vec![r"C:\Work\Repo\a.txt".to_owned()];
        let source_keys = vec![windows_path_equivalence_key(&paths[0])];
        let mut by_key = HashMap::new();
        by_key.insert(source_keys[0].clone(), None);
        let ordered = vec![None];

        let missing_err = collect_recycled_items(&paths, &source_keys, &by_key, &ordered)
            .expect_err("missing recycled path must fail");
        assert!(
            matches!(
                missing_err,
                RepositoryFileError::Io {
                    path: Some(ref p),
                    ..
                } if p == &paths[0]
            ),
            "expected RepositoryFileError::Io rather than TrashUnavailable, got: {missing_err:?}"
        );

        // 3. 捕获到 `$R` 路径时正确返回对应的 `TrashedItem`。
        by_key.insert(
            source_keys[0].clone(),
            Some(r"C:\$Recycle.Bin\S-1-5-21-1000\$RABC123.txt".to_owned()),
        );
        let collected =
            collect_recycled_items(&paths, &source_keys, &by_key, &ordered).expect("collect items");
        assert_eq!(
            collected,
            vec![TrashedItem {
                path: paths[0].clone(),
                location: Some(r"C:\$Recycle.Bin\S-1-5-21-1000\$RABC123.txt".to_owned()),
            }]
        );
    }

    #[test]
    fn protected_home_directories_and_batch_recycle_support_and_volume_guid_checks() {
        // 1. 词法卷根识别与 Shell 规范路径支持无盘符卷 GUID 根及 `..` 消解。
        let system = SystemRecycleBinBackend;
        assert!(system.is_volume_root(Path::new(r"C:\")));
        assert!(system.is_volume_root(Path::new(r"C:\Users\..")));
        assert!(system.is_volume_root(Path::new(r"\\server\share\sub\..")));
        assert!(system.is_volume_root(Path::new(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"
        )));
        assert!(system.is_volume_root(Path::new(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Repo\.."
        )));
        assert!(!system.is_volume_root(Path::new(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Repo"
        )));

        assert_eq!(
            canonicalize_shell_parsing_path_str(
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\a\..\b"
            ),
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\b"
        );
        assert_eq!(
            canonicalize_shell_parsing_path_str(
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\a\.."
            ),
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"
        );

        // 无盘符卷 GUID 路径的父子目标冲突同样被拦截。
        let mut guid_dests = HashSet::new();
        guid_dests.insert(windows_path_equivalence_key(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\dir",
        ));
        guid_dests.insert(windows_path_equivalence_key(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\dir\a.txt",
        ));
        assert!(has_ancestor_destination_conflict(&guid_dests));

        // 2. 多来源主目录保护与批次回收站前置校验：即使篡改 `USERPROFILE`，真实 `FOLDERID_Profile` 仍受保护。
        struct MultiHomeAndUnsupportedVolumeBackend {
            /// 内层模拟后端。
            inner: MockRecycleBinBackend,

            /// 同时包含系统主目录与环境变量主目录的受保护列表。
            protected_homes: Vec<String>,

            /// 模拟不支持回收站的目标路径。
            unsupported_path: PathBuf,
        }

        impl RecycleBinBackend for MultiHomeAndUnsupportedVolumeBackend {
            fn check_entry_presence(&self, path: &Path) -> io::Result<EntryPresence> {
                self.inner.check_entry_presence(path)
            }

            fn canonicalize_path(&self, path: &Path) -> PathBuf {
                self.inner.canonicalize_path(path)
            }

            fn is_volume_root(&self, path: &Path) -> bool {
                self.inner.is_volume_root(path)
            }

            fn home_directory(&self) -> Option<String> {
                self.protected_homes.first().cloned()
            }

            fn protected_home_directories(&self) -> Vec<String> {
                self.protected_homes.clone()
            }

            fn check_recycle_bin_supported(&self, path: &Path) -> Result<(), RepositoryFileError> {
                if windows_path_equivalence_key(&path.to_string_lossy())
                    == windows_path_equivalence_key(&self.unsupported_path.to_string_lossy())
                {
                    return Err(RepositoryFileError::TrashUnavailable);
                }

                Ok(())
            }

            fn move_entries_to_recycle_bin(
                &self,
                paths: &[String],
            ) -> Result<Vec<TrashedItem>, RepositoryFileError> {
                self.inner.move_entries_to_recycle_bin(paths)
            }

            fn create_parent_dirs(&self, parent: &Path) -> io::Result<()> {
                self.inner.create_parent_dirs(parent)
            }

            fn restore_entry(&self, from: &Path, to: &Path) -> Result<(), RepositoryFileError> {
                self.inner.restore_entry(from, to)
            }

            fn remove_metadata_file_best_effort(&self, path: &Path) {
                self.inner.remove_metadata_file_best_effort(path);
            }
        }

        let dir = TempDirGuard::new("spooky-win-trash-multi-home");
        let recycle_dir = dir.root.join("$Recycle.Bin").join("S-1-5-multi");
        let real_profile = dir.root.join("RealProfile");
        let spoofed_env_profile = dir.root.join("SpoofedEnvProfile");
        let ok_file = dir.root.join("work").join("ok.txt");
        let unsupported_file = dir.root.join("network").join("remote.txt");

        fs::create_dir_all(&real_profile).expect("create real profile");
        fs::create_dir_all(&spoofed_env_profile).expect("create spoofed profile");
        fs::create_dir_all(ok_file.parent().unwrap()).expect("create work dir");
        fs::create_dir_all(unsupported_file.parent().unwrap()).expect("create network dir");
        fs::write(&ok_file, b"ok").expect("write ok");
        fs::write(&unsupported_file, b"net").expect("write net");

        let backend = Arc::new(MultiHomeAndUnsupportedVolumeBackend {
            inner: MockRecycleBinBackend::new(recycle_dir, None),
            protected_homes: vec![
                spoofed_env_profile.to_string_lossy().into_owned(),
                real_profile.to_string_lossy().into_owned(),
            ],
            unsupported_path: unsupported_file.clone(),
        });
        let bin =
            WindowsRecycleBin::with_backend(Arc::clone(&backend) as Arc<dyn RecycleBinBackend>);

        assert_eq!(
            bin.trash_repository_directory(&real_profile.to_string_lossy()),
            Ok(RepositoryTrashResult::Protected)
        );
        assert_eq!(
            bin.trash_repository_directory(&spoofed_env_profile.to_string_lossy()),
            Ok(RepositoryTrashResult::Protected)
        );

        // 批次中第二项所在卷不支持回收站时，第一项不得被提前移走。
        let batch_err = bin
            .move_to_trash(&[
                ok_file.to_string_lossy().into_owned(),
                unsupported_file.to_string_lossy().into_owned(),
            ])
            .expect_err("batch with unsupported volume must fail upfront");
        assert_eq!(batch_err, RepositoryFileError::TrashUnavailable);
        assert!(backend.inner.moved_batches.lock().unwrap().is_empty());
        assert!(ok_file.exists());
        assert!(unsupported_file.exists());

        // 3. 系统后端对目录与符号链接同样拒绝覆盖既有目标。
        let src_dir = dir.root.join("src-folder");
        let dst_dir = dir.root.join("dst-folder");
        fs::create_dir_all(&src_dir).expect("create src dir");
        fs::create_dir_all(&dst_dir).expect("create dst dir");
        assert_eq!(
            system.restore_entry(&src_dir, &dst_dir),
            Err(RepositoryFileError::DestinationExists)
        );

        #[cfg(unix)]
        {
            let src_link = dir.root.join("src-link");
            let dst_link_target = dir.root.join("existing-target.txt");
            fs::write(&dst_link_target, b"keep-target").expect("write target");
            std::os::unix::fs::symlink(dir.root.join("anywhere"), &src_link)
                .expect("create src link");

            assert_eq!(
                system.restore_entry(&src_link, &dst_link_target),
                Err(RepositoryFileError::DestinationExists)
            );
            assert_eq!(
                fs::read(&dst_link_target).expect("target untouched"),
                b"keep-target"
            );
            assert!(fs::symlink_metadata(&src_link).is_ok());
        }
    }

    #[test]
    fn recycle_bin_metadata_companion_matches_only_recycle_bin_r_files() {
        // NTFS `<SID>\$R...`、FAT 顶层 `\$R...`、带尾随斜杠的目录与 Unicode 后缀均正确配对。
        assert_eq!(
            recycle_bin_metadata_companion_path(Path::new(
                r"C:\$Recycle.Bin\S-1-5-21-1000\$RABCDEF.txt"
            )),
            Some(PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1000\$IABCDEF.txt"))
        );

        assert_eq!(
            recycle_bin_metadata_companion_path(Path::new(
                r"C:\$Recycle.Bin\S-1-5-21-1000\$RDIR123\"
            )),
            Some(PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1000\$IDIR123"))
        );

        assert_eq!(
            recycle_bin_metadata_companion_path(Path::new(r"D:\$Recycle.Bin\$R123456.txt")),
            Some(PathBuf::from(r"D:\$Recycle.Bin\$I123456.txt"))
        );

        assert_eq!(
            recycle_bin_metadata_companion_path(Path::new("/tmp/$Recycle.Bin/S-1-5/$r123456/")),
            Some(PathBuf::from("/tmp/$Recycle.Bin/S-1-5/$I123456"))
        );

        assert_eq!(
            recycle_bin_metadata_companion_path(Path::new(
                r"C:\$Recycle.Bin\S-1-5-21-1000\$R中文.txt"
            )),
            Some(PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1000\$I中文.txt"))
        );

        // 非 ASCII UTF-8 文件名（`$中文.txt` / `中文.txt`）不得触发字节切片 panic；
        // `$Recycle.Bin` 目录自身与已回收目录内部子文件同样必须返回 `None`。
        for rejected in [
            r"C:\Work\Repo\$RABCDEF.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1000\plain.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1000\$R",
            r"C:\$Recycle.Bin\S-1-5-21-1000\$中文.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1000\中文.txt",
            r"C:\$Recycle.Bin",
            r"C:\$Recycle.Bin\",
            r"C:\$Recycle.Bin\S-1-5-21-1000\$RDIR123\$Rnested.txt",
        ] {
            assert_eq!(
                recycle_bin_metadata_companion_path(Path::new(rejected)),
                None,
                "expected None for: {rejected}"
            );
        }
    }

    #[test]
    fn shell_parsing_path_canonicalization_and_cross_volume_copy_restore_safety() {
        // Shell 解析路径会剥离逐字前缀并词法消解 `.` 与 `..`。
        assert_eq!(
            canonicalize_shell_parsing_path_str(r"\\?\C:\Work\Repo\sub\..\a\.\file.txt"),
            r"C:\Work\Repo\a\file.txt"
        );
        assert_eq!(
            canonicalize_shell_parsing_path_str(r"\\?\UNC\srv\share\a\..\b\.\c.txt"),
            r"\\srv\share\b\c.txt"
        );

        // 跨卷复制校验后删源：覆盖普通文件、带嵌套子目录与只读文件的目录树，以及失败时保留源项且无残片。
        let dir = TempDirGuard::new("spooky-win-cross-vol-copy");
        let src_file = dir.root.join("src-file.txt");
        let dst_file = dir.root.join("dst-file.txt");
        fs::write(&src_file, b"cross-volume-payload").expect("write src file");

        copy_entry_and_remove_source(&src_file, &dst_file).expect("copy single file");
        assert!(!src_file.exists());
        assert_eq!(
            fs::read(&dst_file).expect("read dst file"),
            b"cross-volume-payload"
        );

        let src_dir = dir.root.join("src-dir");
        let src_sub = src_dir.join("sub");
        let src_inner = src_sub.join("readonly.obj");
        fs::create_dir_all(&src_sub).expect("create src dir");
        fs::write(&src_inner, b"git-object-bytes").expect("write readonly inner");

        let mut perms = fs::metadata(&src_inner).expect("meta").permissions();
        perms.set_readonly(true);
        fs::set_permissions(&src_inner, perms).expect("set readonly");

        let dst_dir = dir.root.join("dst-dir");
        copy_entry_and_remove_source(&src_dir, &dst_dir).expect("copy dir tree with readonly");
        assert!(!src_dir.exists());
        assert_eq!(
            fs::read(dst_dir.join("sub").join("readonly.obj")).expect("read copied inner"),
            b"git-object-bytes"
        );

        // 目标已存在导致复制失败时：源项必须完好保留且原目标内容不被破坏。
        let keep_src = dir.root.join("keep-src.txt");
        let existing_dst = dir.root.join("existing-dst.txt");
        fs::write(&keep_src, b"precious-recycle-item").expect("write keep src");
        fs::write(&existing_dst, b"existing-data").expect("write existing dst");

        assert!(copy_entry_and_remove_source(&keep_src, &existing_dst).is_err());
        assert_eq!(
            fs::read(&keep_src).expect("source must remain intact"),
            b"precious-recycle-item"
        );
        assert_eq!(
            fs::read(&existing_dst).expect("existing dest untouched"),
            b"existing-data"
        );

        // 清理只读测试文件以便 TempDirGuard 顺利回收目录。
        let _ = clear_readonly_recursive(&dst_dir);
    }

    #[test]
    fn put_back_enforces_all_or_nothing_rejects_duplicates_recreates_parents_and_cleans_metadata() {
        let dir = TempDirGuard::new("spooky-win-trash-putback");
        let recycle_dir = dir.root.join("$Recycle.Bin").join("S-1-5-test");
        let work_dir = dir.root.join("work");
        fs::create_dir_all(&work_dir).expect("create work dir");

        let backend = Arc::new(MockRecycleBinBackend::new(recycle_dir.clone(), None));
        let bin =
            WindowsRecycleBin::with_backend(Arc::clone(&backend) as Arc<dyn RecycleBinBackend>);

        // 空列表短路返回成功。
        assert_eq!(bin.move_to_trash(&[]), Ok(Vec::new()));
        assert_eq!(bin.put_back(&[]), Ok(()));

        // 创建嵌套文件与目录并移入模拟回收站。
        let nested_dir = work_dir.join("nested").join("sub");
        fs::create_dir_all(&nested_dir).expect("create nested dir");
        let file_a = nested_dir.join("a.txt");
        let file_b = work_dir.join("b.txt");
        fs::write(&file_a, b"alpha").expect("write a");
        fs::write(&file_b, b"beta").expect("write b");

        let paths = vec![
            file_a.to_string_lossy().into_owned(),
            file_b.to_string_lossy().into_owned(),
        ];
        let trashed = bin.move_to_trash(&paths).expect("move_to_trash succeeds");
        assert_eq!(trashed.len(), 2);
        assert!(!file_a.exists());
        assert!(!file_b.exists());

        // 删除父目录，验证稍后还原时自动重建缺失父目录。
        fs::remove_dir_all(work_dir.join("nested")).expect("remove parent dir");

        // 1. 任一 location 为 None 或空时整批拒绝，一项也不移动。
        let missing_loc = vec![
            trashed[0].clone(),
            TrashedItem {
                path: trashed[1].path.clone(),
                location: None,
            },
        ];
        assert_eq!(
            bin.put_back(&missing_loc),
            Err(RepositoryFileError::TrashedItemsUnavailable)
        );
        assert!(backend.restored_pairs.lock().unwrap().is_empty());

        let empty_loc = vec![TrashedItem {
            path: trashed[0].path.clone(),
            location: Some(String::new()),
        }];
        assert_eq!(
            bin.put_back(&empty_loc),
            Err(RepositoryFileError::TrashedItemsUnavailable)
        );

        // 2. 同一批次存在重复目标路径（含大小写与斜杠变体）时整批拒绝。
        let duplicate_dest = vec![
            trashed[0].clone(),
            TrashedItem {
                path: trashed[0].path.to_uppercase(),
                location: trashed[1].location.clone(),
            },
        ];
        assert_eq!(
            bin.put_back(&duplicate_dest),
            Err(RepositoryFileError::TrashedItemsUnavailable)
        );
        assert!(backend.restored_pairs.lock().unwrap().is_empty());

        // 3. 原位置之一被新文件占用时整批拒绝，第一项也不得提前移回。
        fs::write(&file_b, b"occupied").expect("write occupied b");
        assert_eq!(
            bin.put_back(&trashed),
            Err(RepositoryFileError::TrashedItemsUnavailable)
        );
        assert!(backend.restored_pairs.lock().unwrap().is_empty());
        assert!(!file_a.exists());
        assert_eq!(fs::read(&file_b).expect("read occupied"), b"occupied");

        // 4. 腾出原位置但伪造一项不存在的回收站源路径时同样整批拒绝。
        fs::remove_file(&file_b).expect("remove occupied b");
        let missing_src = vec![
            trashed[0].clone(),
            TrashedItem {
                path: trashed[1].path.clone(),
                location: Some(
                    recycle_dir
                        .join("$R999999.missing")
                        .to_string_lossy()
                        .into_owned(),
                ),
            },
        ];
        assert_eq!(
            bin.put_back(&missing_src),
            Err(RepositoryFileError::TrashedItemsUnavailable)
        );
        assert!(backend.restored_pairs.lock().unwrap().is_empty());

        // 5. 同批次存在互为父子祖先的目标路径（含字典序夹心兄弟项 `dir-2`）时整批拒绝，一项也不移动。
        let dir_target = work_dir.join("nested");
        let sibling_target = work_dir.join("nested-2").join("s.txt");
        let extra_src = recycle_dir.join("$R000099.extra");
        fs::write(&extra_src, b"extra").expect("write extra src");

        let ancestor_conflict = vec![
            TrashedItem {
                path: dir_target.to_string_lossy().into_owned(),
                location: trashed[1].location.clone(),
            },
            TrashedItem {
                path: sibling_target.to_string_lossy().into_owned(),
                location: Some(extra_src.to_string_lossy().into_owned()),
            },
            trashed[0].clone(),
        ];
        assert_eq!(
            bin.put_back(&ancestor_conflict),
            Err(RepositoryFileError::TrashedItemsUnavailable)
        );
        assert!(backend.restored_pairs.lock().unwrap().is_empty());

        let reverse_ancestor_conflict = vec![
            trashed[0].clone(),
            TrashedItem {
                path: dir_target.to_string_lossy().into_owned(),
                location: trashed[1].location.clone(),
            },
        ];
        assert_eq!(
            bin.put_back(&reverse_ancestor_conflict),
            Err(RepositoryFileError::TrashedItemsUnavailable)
        );
        assert!(backend.restored_pairs.lock().unwrap().is_empty());
        fs::remove_file(&extra_src).expect("remove extra src");

        // 6. 原目标父目录位置被同名普通文件占用时同样整批拒绝，第二项与第一项均不提前移动。
        let blocking_parent = work_dir.join("nested");
        fs::write(&blocking_parent, b"file-blocking-dir").expect("write blocking parent file");
        assert_eq!(
            bin.put_back(&trashed),
            Err(RepositoryFileError::TrashedItemsUnavailable)
        );
        assert!(backend.restored_pairs.lock().unwrap().is_empty());
        assert!(!file_b.exists());
        fs::remove_file(&blocking_parent).expect("remove blocking parent file");

        // 7. 全部前置条件满足后成功还原、补建父目录，并清理配对的 `$Ixxxxxx` 元数据文件。
        bin.put_back(&trashed).expect("put_back succeeds");
        assert_eq!(fs::read(&file_a).expect("read restored a"), b"alpha");
        assert_eq!(fs::read(&file_b).expect("read restored b"), b"beta");

        for item in &trashed {
            let loc = Path::new(item.location.as_deref().unwrap());
            assert!(!loc.exists());
            let companion =
                recycle_bin_metadata_companion_path(loc).expect("expected $I companion");
            assert!(!companion.exists(), "$I metadata file should be cleaned up");
        }
    }

    #[test]
    fn move_to_trash_rejects_missing_and_control_char_paths_before_calling_backend() {
        let dir = TempDirGuard::new("spooky-win-trash-validate");
        let recycle_dir = dir.root.join("$Recycle.Bin").join("S-1-5-test");
        let existing = dir.root.join("ok.txt");
        fs::write(&existing, b"ok").expect("write ok");
        let missing = dir.root.join("missing.txt");

        let backend = Arc::new(MockRecycleBinBackend::new(recycle_dir, None));
        let bin =
            WindowsRecycleBin::with_backend(Arc::clone(&backend) as Arc<dyn RecycleBinBackend>);

        assert_eq!(
            bin.move_to_trash(&[
                existing.to_string_lossy().into_owned(),
                missing.to_string_lossy().into_owned(),
            ]),
            Err(RepositoryFileError::NotFound {
                path: missing.to_string_lossy().into_owned(),
            })
        );
        assert!(backend.moved_batches.lock().unwrap().is_empty());
        assert!(existing.exists());

        assert_eq!(
            bin.move_to_trash(&["bad\npath".to_owned()]),
            Err(RepositoryFileError::UnsupportedPath)
        );
        assert_eq!(
            bin.move_to_trash(&["bad\0path".to_owned()]),
            Err(RepositoryFileError::UnsupportedPath)
        );

        // 同一批次重复传入等价路径（含大小写变体）时在前置阶段即拦截，不触动磁盘。
        let dup_existing = existing.to_string_lossy().to_uppercase();
        assert_eq!(
            bin.move_to_trash(&[
                existing.to_string_lossy().into_owned(),
                dup_existing.clone()
            ]),
            Err(RepositoryFileError::NotFound { path: dup_existing })
        );
        assert!(backend.moved_batches.lock().unwrap().is_empty());
        assert!(existing.exists());
    }

    #[test]
    fn trash_repository_directory_classifies_missing_protected_and_moved() {
        let dir = TempDirGuard::new("spooky-win-trash-repo");
        let recycle_dir = dir.root.join("$Recycle.Bin").join("S-1-5-test");
        let home_dir = dir.root.join("Users").join("Alice");
        let relocated_home = dir.root.join("Profiles").join("Alice");
        let repo_dir = home_dir.join("Projects").join("DemoRepo");
        let mounted_volume = home_dir.join("MountedDrive");
        let link_to_home = dir.root.join("link-to-home");

        fs::create_dir_all(&repo_dir).expect("create repo dir");
        fs::create_dir_all(&relocated_home).expect("create relocated home dir");
        fs::create_dir_all(&mounted_volume).expect("create mounted volume dir");
        fs::create_dir_all(&link_to_home).expect("create simulated link dir");

        let backend = Arc::new(MockRecycleBinBackend::new(
            recycle_dir,
            Some(home_dir.to_string_lossy().into_owned()),
        ));

        // 模拟主目录本身是指向另一卷 / 路径的联接点，以及另一个指向主目录的符号链接与卷挂载点。
        backend.canonical_overrides.lock().unwrap().insert(
            windows_path_equivalence_key(&home_dir.to_string_lossy()),
            relocated_home.clone(),
        );
        backend.canonical_overrides.lock().unwrap().insert(
            windows_path_equivalence_key(&link_to_home.to_string_lossy()),
            relocated_home.clone(),
        );
        backend
            .volume_roots
            .lock()
            .unwrap()
            .insert(windows_path_equivalence_key(
                &mounted_volume.to_string_lossy(),
            ));

        let bin =
            WindowsRecycleBin::with_backend(Arc::clone(&backend) as Arc<dyn RecycleBinBackend>);

        // 1. 不存在的目录返回 Missing。
        let missing = home_dir.join("DoesNotExist");
        assert_eq!(
            bin.trash_repository_directory(&missing.to_string_lossy()),
            Ok(RepositoryTrashResult::Missing)
        );

        // 2. 原始主目录、其原祖先、解析后的主目录祖先、指向主目录的符号链接与卷挂载点全部返回 Protected。
        assert_eq!(
            bin.trash_repository_directory(&home_dir.to_string_lossy()),
            Ok(RepositoryTrashResult::Protected)
        );
        assert_eq!(
            bin.trash_repository_directory(&dir.root.join("Users").to_string_lossy()),
            Ok(RepositoryTrashResult::Protected)
        );
        assert_eq!(
            bin.trash_repository_directory(&dir.root.join("Profiles").to_string_lossy()),
            Ok(RepositoryTrashResult::Protected)
        );
        assert_eq!(
            bin.trash_repository_directory(&link_to_home.to_string_lossy()),
            Ok(RepositoryTrashResult::Protected)
        );
        assert_eq!(
            bin.trash_repository_directory(&mounted_volume.to_string_lossy()),
            Ok(RepositoryTrashResult::Protected)
        );
        assert!(backend.moved_batches.lock().unwrap().is_empty());

        // 3. 普通仓库目录移入回收站并返回 Moved。
        assert_eq!(
            bin.trash_repository_directory(&repo_dir.to_string_lossy()),
            Ok(RepositoryTrashResult::Moved)
        );
        assert!(!repo_dir.exists());
        assert_eq!(backend.moved_batches.lock().unwrap().len(), 1);
    }

    #[test]
    fn put_back_propagates_rollback_failure_instead_of_reporting_unavailable() {
        /// 模拟第 2 项触发 `DestinationExists` 且随后逆序回滚第 1 项也失败的后端。
        struct RollbackFailureBackend {
            /// 内层模拟后端。
            inner: MockRecycleBinBackend,

            /// 触发 `DestinationExists` 的第 2 项工作区目标路径。
            fail_restore_dest: PathBuf,

            /// 触发回滚失败的第 1 项原工作区目标路径（回滚方向为 `from == fail_rollback_from`）。
            fail_rollback_from: PathBuf,
        }

        impl RecycleBinBackend for RollbackFailureBackend {
            fn check_entry_presence(&self, path: &Path) -> io::Result<EntryPresence> {
                self.inner.check_entry_presence(path)
            }

            fn canonicalize_path(&self, path: &Path) -> PathBuf {
                self.inner.canonicalize_path(path)
            }

            fn is_volume_root(&self, path: &Path) -> bool {
                self.inner.is_volume_root(path)
            }

            fn home_directory(&self) -> Option<String> {
                self.inner.home_directory()
            }

            fn move_entries_to_recycle_bin(
                &self,
                paths: &[String],
            ) -> Result<Vec<TrashedItem>, RepositoryFileError> {
                self.inner.move_entries_to_recycle_bin(paths)
            }

            fn create_parent_dirs(&self, parent: &Path) -> io::Result<()> {
                self.inner.create_parent_dirs(parent)
            }

            fn restore_entry(&self, from: &Path, to: &Path) -> Result<(), RepositoryFileError> {
                if to == self.fail_restore_dest {
                    return Err(RepositoryFileError::DestinationExists);
                }

                if from == self.fail_rollback_from {
                    return Err(RepositoryFileError::Io {
                        message: "simulated rollback sharing violation".to_owned(),
                        path: Some(from.to_string_lossy().into_owned()),
                    });
                }

                self.inner.restore_entry(from, to)
            }

            fn remove_metadata_file_best_effort(&self, path: &Path) {
                self.inner.remove_metadata_file_best_effort(path);
            }
        }

        let dir = TempDirGuard::new("spooky-win-trash-rollback-fail");
        let recycle_dir = dir.root.join("$Recycle.Bin").join("S-1-5-rb");
        let work_dir = dir.root.join("work");
        fs::create_dir_all(&work_dir).expect("create work dir");

        let file_a = work_dir.join("a.txt");
        let file_b = work_dir.join("b.txt");
        fs::write(&file_a, b"alpha").expect("write a");
        fs::write(&file_b, b"beta").expect("write b");

        let backend = Arc::new(RollbackFailureBackend {
            inner: MockRecycleBinBackend::new(recycle_dir, None),
            fail_restore_dest: file_b.clone(),
            fail_rollback_from: file_a.clone(),
        });
        let bin =
            WindowsRecycleBin::with_backend(Arc::clone(&backend) as Arc<dyn RecycleBinBackend>);

        let trashed = bin
            .move_to_trash(&[
                file_a.to_string_lossy().into_owned(),
                file_b.to_string_lossy().into_owned(),
            ])
            .expect("move both items");

        let err = bin
            .put_back(&trashed)
            .expect_err("put_back must fail when rollback fails");

        // 第 1 项已留在工作区且未能回滚回回收站，绝不得谎报未作改动的 `TrashedItemsUnavailable`。
        assert!(file_a.exists());
        assert!(
            matches!(
                err,
                RepositoryFileError::Io { ref message, .. }
                    if message.contains("rollback")
                        && message.contains("simulated rollback sharing violation")
            ),
            "expected Io error detailing partial restore and rollback failure, got: {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cross_volume_copy_rolls_back_destination_when_source_removal_fails() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDirGuard::new("spooky-win-trash-src-rm-fail");
        let locked_src_dir = dir.root.join("locked-recycle");
        let work_dir = dir.root.join("work");
        fs::create_dir_all(&locked_src_dir).expect("create locked src dir");
        fs::create_dir_all(&work_dir).expect("create work dir");

        let src_file = locked_src_dir.join("$R000001.txt");
        let dst_file = work_dir.join("restored.txt");
        fs::write(&src_file, b"keep-in-recycle").expect("write src");

        // 将源目录设为不可写（`0o555`），使复制成功而随后的删源必定失败。
        fs::set_permissions(&locked_src_dir, fs::Permissions::from_mode(0o555))
            .expect("lock src dir");

        let result = copy_entry_and_remove_source(&src_file, &dst_file);

        // 恢复目录写权限以便 `TempDirGuard` 清理。
        let _ = fs::set_permissions(&locked_src_dir, fs::Permissions::from_mode(0o755));

        let err = result.expect_err("source removal failure must return error");
        assert!(
            matches!(err, RepositoryFileError::Io { .. }),
            "expected Io error on source removal failure, got: {err:?}"
        );

        // 删源失败时必须自动回滚已复制到工作区的目标文件，避免永久锁死后续重试。
        assert!(
            !dst_file.exists(),
            "destination copy must be rolled back when removing source fails"
        );
        assert!(
            src_file.exists(),
            "source must remain intact in recycle bin"
        );
    }

    #[cfg(unix)]
    #[test]
    fn clear_readonly_recursive_never_traverses_directory_symlink() {
        let dir = TempDirGuard::new("spooky-win-trash-ro-symlink");
        let external_dir = dir.root.join("external-target");
        let external_file = external_dir.join("keep-readonly.txt");
        fs::create_dir_all(&external_dir).expect("create external dir");
        fs::write(&external_file, b"do-not-touch-perms").expect("write external file");

        let mut perms = fs::metadata(&external_file).expect("meta").permissions();
        perms.set_readonly(true);
        fs::set_permissions(&external_file, perms).expect("set external readonly");

        let container = dir.root.join("container");
        fs::create_dir_all(&container).expect("create container");
        let link_in_container = container.join("link-dir");
        std::os::unix::fs::symlink(&external_dir, &link_in_container).expect("create symlink");

        clear_readonly_recursive(&container).expect("clear readonly on container");
        assert!(
            fs::metadata(&external_file)
                .expect("external meta")
                .permissions()
                .readonly(),
            "clear_readonly_recursive must not traverse into symlinked target directory"
        );

        // 清理只读属性以便 `TempDirGuard` 回收。
        let _ = clear_readonly_single(&external_file);
    }

    #[test]
    fn cross_volume_copy_reports_duplicate_copy_when_both_source_removal_and_rollback_fail() {
        let dir = TempDirGuard::new("spooky-win-trash-dup-leftover");
        let src_file = dir.root.join("$R000001.txt");
        let dst_file = dir.root.join("restored.txt");
        fs::write(&src_file, b"payload").expect("write src");

        let err = copy_entry_and_remove_source_with(
            &src_file,
            &dst_file,
            &src_file,
            &dst_file,
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "src locked",
                ))
            },
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "dst locked",
                ))
            },
        )
        .expect_err("double failure must report duplicate leftover state");

        assert!(
            matches!(
                err,
                RepositoryFileError::Io {
                    ref message,
                    path: Some(ref p),
                } if p == &dst_file.to_string_lossy()
                    && message.contains("duplicate copy")
                    && message.contains("src locked")
                    && message.contains("dst locked")
            ),
            "expected Io error detailing duplicate leftover, got: {err:?}"
        );
        assert!(src_file.exists());
        assert!(dst_file.exists());
    }

    #[test]
    fn reparse_point_buffer_classification_and_system_directory_check() {
        // 1. 合法 NTFS Junction（`IO_REPARSE_TAG_MOUNT_POINT`）返回精确负载长度。
        let mut mount_buf = Vec::new();
        mount_buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        mount_buf.extend_from_slice(&12u16.to_le_bytes());
        mount_buf.extend_from_slice(&0u16.to_le_bytes());
        mount_buf.extend_from_slice(&[0u8; 16]);
        assert_eq!(
            classify_reparse_point_buffer(&mount_buf),
            Some(ReparsePointKind::MountPoint { payload_len: 20 })
        );

        // 截断或过短的 Junction 头部必须拒绝，防止传给 `FSCTL_SET_REPARSE_POINT` 越界。
        let mut short_mount = Vec::new();
        short_mount.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        short_mount.extend_from_slice(&4u16.to_le_bytes());
        short_mount.extend_from_slice(&0u16.to_le_bytes());
        short_mount.extend_from_slice(&[0u8; 4]);
        assert_eq!(classify_reparse_point_buffer(&short_mount), None);
        assert_eq!(classify_reparse_point_buffer(&mount_buf[..10]), None);
        assert_eq!(classify_reparse_point_buffer(&[0u8; 7]), None);

        // 2. 符号链接、云同步占位与其它未知重解析点标签分别准确分类。
        let build_buf = |tag: u32, data_len: u16| {
            let mut buf = Vec::new();
            buf.extend_from_slice(&tag.to_le_bytes());
            buf.extend_from_slice(&data_len.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend(std::iter::repeat_n(0u8, usize::from(data_len)));
            buf
        };

        assert_eq!(
            classify_reparse_point_buffer(&build_buf(IO_REPARSE_TAG_SYMLINK, 12)),
            Some(ReparsePointKind::Symlink)
        );
        assert_eq!(
            classify_reparse_point_buffer(&build_buf(IO_REPARSE_TAG_CLOUD_BASE, 0)),
            Some(ReparsePointKind::Cloud)
        );
        assert_eq!(
            classify_reparse_point_buffer(&build_buf(IO_REPARSE_TAG_CLOUD_BASE | 0x0000_3000, 8)),
            Some(ReparsePointKind::Cloud)
        );
        assert_eq!(
            classify_reparse_point_buffer(&build_buf(0x8000_0017, 4)),
            Some(ReparsePointKind::Other(0x8000_0017))
        );

        // 3. `SystemRecycleBinBackend::is_existing_directory` 准确区分目录、普通文件与缺失路径。
        let dir = TempDirGuard::new("spooky-win-trash-is-dir");
        let sub_dir = dir.root.join("existing-dir");
        let regular_file = dir.root.join("plain.txt");
        let missing = dir.root.join("missing");
        fs::create_dir_all(&sub_dir).expect("create sub dir");
        fs::write(&regular_file, b"ok").expect("write file");

        let system = SystemRecycleBinBackend;
        assert!(system.is_existing_directory(&sub_dir));
        assert!(!system.is_existing_directory(&regular_file));
        assert!(!system.is_existing_directory(&missing));

        #[cfg(windows)]
        {
            // 在 Windows 上验证超过 260 字符的超长祖先目录同样能经由 `trash_io_path` 正确识别为目录。
            let mut deep_dir = dir.root.clone();

            while deep_dir.to_string_lossy().encode_utf16().count() < 280 {
                deep_dir = deep_dir.join("segment_0123456789_abcdefghij");
            }

            let io_deep = trash_io_path(&deep_dir);
            fs::create_dir_all(&io_deep).expect("create long nested dir");
            assert!(system.is_existing_directory(&deep_dir));

            let _ = fs::remove_dir_all(trash_io_path(
                &dir.root.join("segment_0123456789_abcdefghij"),
            ));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_recycle_bin_real_round_trip_for_file_and_directory() {
        /// 确保测试异常中断时仍尽力清理写入 `$Recycle.Bin` 的条目与配对 `$I` 元数据。
        struct RecycleCleanupGuard {
            /// 待清理的回收站条目绝对路径。
            locations: Vec<String>,
        }

        impl Drop for RecycleCleanupGuard {
            fn drop(&mut self) {
                for location in &self.locations {
                    let path = Path::new(location);

                    if let Ok(meta) = fs::symlink_metadata(path) {
                        if meta.is_dir() {
                            let _ = clear_readonly_recursive(path);
                            let _ = fs::remove_dir_all(path);
                        } else {
                            let _ = clear_readonly_single(path);
                            let _ = fs::remove_file(path);
                        }
                    }

                    if let Some(companion) = recycle_bin_metadata_companion_path(path) {
                        let _ = fs::remove_file(companion);
                    }
                }
            }
        }

        // 优先在系统盘 `LOCALAPPDATA\Temp` 下创建临时目录（避免部分 CI runner 临时盘禁用回收站），不可用时回退系统默认临时目录。
        let base_temp = std::env::var_os("LOCALAPPDATA")
            .map(|local_app_data| PathBuf::from(local_app_data).join("Temp"))
            .filter(|dir| fs::create_dir_all(dir).is_ok())
            .unwrap_or_else(std::env::temp_dir);

        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw_root = base_temp.join(format!(
            "spooky-win-real-trash-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&raw_root).expect("create Windows real trash temp dir");
        let root = strip_extended_length_prefix(&fs::canonicalize(&raw_root).unwrap_or(raw_root));
        let dir = TempDirGuard { root };

        let file_path = dir.root.join("sample 中文.txt");
        let folder_path = dir.root.join("nested-dir");
        let inner_file = folder_path.join("inner.txt");

        fs::write(&file_path, b"hello recycle bin").expect("write file");
        fs::create_dir_all(&folder_path).expect("create folder");
        fs::write(&inner_file, b"folder payload").expect("write inner file");

        let bin = WindowsRecycleBin::new();
        let targets = vec![
            file_path.to_string_lossy().into_owned(),
            folder_path.to_string_lossy().into_owned(),
        ];

        match bin.move_to_trash(&targets) {
            Ok(trashed) => {
                let mut cleanup = RecycleCleanupGuard {
                    locations: trashed
                        .iter()
                        .filter_map(|item| item.location.clone())
                        .collect(),
                };

                assert_eq!(trashed.len(), 2);
                assert!(!file_path.exists());
                assert!(!folder_path.exists());

                for item in &trashed {
                    let loc = item
                        .location
                        .as_deref()
                        .expect("expected captured $Recycle.Bin path");
                    assert!(Path::new(loc).exists(), "recycle path should exist: {loc}");
                }

                // 原位还原并确认内容、子目录均恢复，且回收站副本与 `$I` 配对元数据均已清理。
                bin.put_back(&trashed)
                    .expect("real Windows put_back succeeds");

                assert_eq!(
                    fs::read(&file_path).expect("read restored file"),
                    b"hello recycle bin"
                );
                assert_eq!(
                    fs::read(&inner_file).expect("read restored inner file"),
                    b"folder payload"
                );

                for item in &trashed {
                    let loc = Path::new(item.location.as_deref().unwrap());
                    assert!(!loc.exists());

                    if let Some(companion) = recycle_bin_metadata_companion_path(loc) {
                        assert!(!companion.exists(), "$I metadata file should be removed");
                    }
                }

                cleanup.locations.clear();
            }

            Err(RepositoryFileError::TrashUnavailable) => {
                if std::env::var("SPOOKY_REQUIRE_REAL_RECYCLE_BIN").as_deref() == Ok("1") {
                    panic!(
                        "SPOOKY_REQUIRE_REAL_RECYCLE_BIN=1 is set, but recycle bin is unavailable"
                    );
                }

                // 在禁用回收站的 Windows Server 宿主卷上，`PreDeleteItem` 必须硬拦截，严禁静默永久删除任何测试项。
                assert_eq!(
                    fs::read(&file_path).expect("file must remain intact when trash unavailable"),
                    b"hello recycle bin"
                );
                assert!(folder_path.exists(), "folder must remain intact");
                assert_eq!(
                    fs::read(&inner_file)
                        .expect("inner file must remain intact when trash unavailable"),
                    b"folder payload"
                );
            }

            Err(other) => panic!("unexpected real Windows move_to_trash error: {other:?}"),
        }

        // 无论宿主卷是否启用回收站，均继续实机校验空指针守卫、`home_directory`、`is_volume_root` 与卷根保护规则。
        assert!(
            win32::CoTaskMemPwstr(windows_core::PWSTR::null())
                .to_string_checked()
                .is_none()
        );
        assert!(!win32::protected_home_directories().is_empty());

        let home = win32::home_directory().expect("expected Windows user home directory");
        assert!(
            Path::new(&home).exists(),
            "home directory should exist: {home}"
        );

        let root_str = dir.root.to_string_lossy();
        let drive_root = PathBuf::from(format!(r"{}:\", &root_str[..1]));
        assert!(win32::is_volume_root(&drive_root));
        assert!(!win32::is_volume_root(&dir.root));
        assert_eq!(
            bin.trash_repository_directory(&drive_root.to_string_lossy()),
            Ok(RepositoryTrashResult::Protected)
        );
    }
}
