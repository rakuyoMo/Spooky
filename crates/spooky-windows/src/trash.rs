//! Windows 回收站移入与原位还原适配器（`LocalTrashPort`）。

#![allow(clippy::result_large_err)]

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
        let resolved_target_str = resolved_target.to_string_lossy();

        let raw_home = self.backend.home_directory();
        let resolved_home = raw_home.as_deref().map(|home| {
            self.backend
                .canonicalize_path(Path::new(home))
                .to_string_lossy()
                .into_owned()
        });

        // 同时保护原始与解析符号链接后的目标与用户主目录（防止主目录为联接点时误删原祖先目录），并拦截卷根。
        if is_protected_repository_path(path, raw_home.as_deref())
            || is_protected_repository_path(path, resolved_home.as_deref())
            || is_protected_repository_path(&resolved_target_str, raw_home.as_deref())
            || is_protected_repository_path(&resolved_target_str, resolved_home.as_deref())
            || self.backend.is_volume_root(target_path)
            || self.backend.is_volume_root(&resolved_target)
        {
            return Ok(RepositoryTrashResult::Protected);
        }

        self.move_to_trash(&[path.to_owned()])?;
        Ok(RepositoryTrashResult::Moved)
    }
}

impl LocalTrashPort for WindowsRecycleBin {
    fn move_to_trash(&self, paths: &[String]) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }

        let mut seen_paths = HashSet::with_capacity(paths.len());

        // 前置校验全部输入路径的合法性、唯一性与存在性，避免部分移入后才暴露无效路径。
        for path in paths {
            validate_trash_path(path)?;

            let path_key = windows_path_equivalence_key(path);

            if !seen_paths.insert(path_key) {
                return Err(RepositoryFileError::NotFound { path: path.clone() });
            }

            match self.backend.check_entry_presence(Path::new(path)) {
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

        // 阶段二：全部前置条件通过后，逐项补建缺失父目录、移回原位并顺带清理配对的 `$Ixxxxxx` 元数据文件。
        for (from_path, to_path) in moves {
            if let Some(parent) = to_path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                self.backend.create_parent_dirs(parent).map_err(|error| {
                    RepositoryFileError::Io {
                        message: error.to_string(),
                        path: Some(to_path.to_string_lossy().into_owned()),
                    }
                })?;
            }

            self.backend.restore_entry(from_path, to_path)?;

            if let Some(companion) = recycle_bin_metadata_companion_path(from_path) {
                self.backend.remove_metadata_file_best_effort(&companion);
            }
        }

        Ok(())
    }
}

/// 判断目标路径是否属于禁止整体移入回收站的受保护目录：
/// 包括用户主目录及其所有祖先、Windows 盘符根（`C:\`）、UNC 共享根（`\\server\share`）以及根目录。
pub fn is_protected_repository_path(target_path: &str, home_dir: Option<&str>) -> bool {
    let target_key = windows_path_equivalence_key(target_path);

    if target_key.is_empty() || target_key == r"\" || target_key == "/" {
        return true;
    }

    if is_drive_root_key(&target_key) || is_unc_share_root_or_above_key(&target_key) {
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
            let parent = if sep_pos == 0 {
                // 单根 `\` 的祖先。
                r"\"
            } else if sep_pos == 2
                && cursor.as_bytes()[0].is_ascii_alphabetic()
                && cursor.as_bytes()[1] == b':'
            {
                // 盘符根保留末尾反斜杠（如 `c:\`）。
                &cursor[..=sep_pos]
            } else {
                &cursor[..sep_pos]
            };

            if parent == cursor {
                break;
            }

            if destination_keys.contains(parent) {
                return true;
            }

            if parent == r"\" || is_drive_root_key(parent) || parent == r"\\" {
                break;
            }

            cursor = parent;
        }
    }

    false
}

/// 跨卷还原时执行纯文件系统安全复制、校验并在完全成功后删除源项（绕开 Windows Shell 对 `$Recycle.Bin` 的 `COPYENGINE_E_CANNOT_MOVE_FROM_RECYCLE_BIN` 限制）。
///
/// 复制中途任何一步失败均会清理半截目标并完整保留回收站中的源项，严禁产生数据丢失。
pub(crate) fn copy_entry_and_remove_source(
    from: &Path,
    to: &Path,
) -> Result<(), RepositoryFileError> {
    copy_entry_recursively(from, to).map_err(|error| RepositoryFileError::Io {
        message: error.to_string(),
        path: Some(to.to_string_lossy().into_owned()),
    })?;

    remove_source_entry_after_copy(from).map_err(|error| RepositoryFileError::Io {
        message: error.to_string(),
        path: Some(from.to_string_lossy().into_owned()),
    })
}

/// 析构回滚守卫：跨卷递归复制目录中途失败时自动删除半截目标目录，绝不遗留残片。
struct CopyRollbackGuard {
    /// 目标路径。
    path: PathBuf,

    /// 目标是否为目录。
    is_dir: bool,

    /// 是否在析构时执行清理。
    active: bool,
}

impl CopyRollbackGuard {
    /// 创建处于激活状态的复制回滚守卫。
    fn new(path: PathBuf, is_dir: bool) -> Self {
        Self {
            path,
            is_dir,
            active: true,
        }
    }

    /// 整棵条目复制与校验全部完成后解除回滚清理。
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CopyRollbackGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }

        if self.is_dir {
            let _ = clear_readonly_recursive(&self.path);
            let _ = fs::remove_dir_all(&self.path);
        } else {
            let _ = clear_readonly_single(&self.path);
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 递归复制文件、符号链接或目录树至不存在的新目标位置，中途失败自动回滚清理半截目标。
fn copy_entry_recursively(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    let file_type = meta.file_type();

    if file_type.is_symlink() {
        return copy_symlink_entry(from, to);
    }

    if file_type.is_file() {
        return copy_regular_file_checked(from, to, &meta);
    }

    if file_type.is_dir() {
        fs::create_dir(to)?;
        let mut guard = CopyRollbackGuard::new(to.to_path_buf(), true);

        for entry_res in fs::read_dir(from)? {
            let entry = entry_res?;
            let child_src = entry.path();
            let child_dst = to.join(entry.file_name());
            copy_entry_recursively(&child_src, &child_dst)?;
        }

        guard.disarm();
        return Ok(());
    }

    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "unsupported filesystem entry type during cross-volume restore",
    ))
}

/// 独占创建新目标文件、完整拷贝并校验写入字节数与落盘状态，失败自动删除半截目标。
fn copy_regular_file_checked(from: &Path, to: &Path, source_meta: &fs::Metadata) -> io::Result<()> {
    let expected_len = source_meta.len();
    let mut reader = fs::File::open(from)?;
    let mut writer = OpenOptions::new().write(true).create_new(true).open(to)?;
    let mut guard = CopyRollbackGuard::new(to.to_path_buf(), false);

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

/// 复制符号链接本身（不跟随目标内容），支持 Unix 与 Windows 文件 / 目录符号链接。
fn copy_symlink_entry(from: &Path, to: &Path) -> io::Result<()> {
    let target = fs::read_link(from)?;

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, to)
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
        let is_dir_link = fs::symlink_metadata(from)
            .map(|meta| (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0)
            .unwrap_or(false)
            || fs::metadata(from).is_ok_and(|meta| meta.is_dir());

        if is_dir_link {
            std::os::windows::fs::symlink_dir(target, to)
        } else {
            std::os::windows::fs::symlink_file(target, to)
        }
    }
}

/// 目标复制校验全部通过后删除回收站中的源条目；若源条目带只读属性（如 Git 对象文件）则先解除只读再删。
fn remove_source_entry_after_copy(from: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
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

    #[cfg(windows)]
    if file_type.is_symlink() {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;

        if (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return fs::remove_dir(from);
        }
    }

    match fs::remove_file(from) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = clear_readonly_single(from);
            fs::remove_file(from)
        }
    }
}

/// 解除单个文件或目录的只读属性，确保删除带只读位的临时回滚文件或回收站源项时不因权限被拒。
fn clear_readonly_single(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;

    if meta.file_type().is_symlink() {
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

/// 递归解除目录树内的只读属性（不跟随符号链接）。
fn clear_readonly_recursive(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;

    if meta.file_type().is_symlink() {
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
    let Some(rest) = key.strip_prefix(r"\\") else {
        return false;
    };

    rest.split('\\')
        .filter(|segment| !segment.is_empty())
        .count()
        <= 2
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

/// 判断 `fs::rename` 错误是否为跨卷移动失败（含 Windows `ERROR_NOT_SAME_DEVICE = 17`）。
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

/// 宿主机系统回收站后端实现：Windows 上调用 COM `IFileOperation`，非 Windows 仅用于纯文件系统逻辑回退。
struct SystemRecycleBinBackend;

impl RecycleBinBackend for SystemRecycleBinBackend {
    fn check_entry_presence(&self, path: &Path) -> io::Result<EntryPresence> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(EntryPresence::Exists),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(EntryPresence::Missing),
            Err(error) => Err(error),
        }
    }

    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        match fs::canonicalize(path) {
            Ok(canonical) => strip_extended_length_prefix(&canonical),
            Err(_) => strip_extended_length_prefix(path),
        }
    }

    fn is_volume_root(&self, path: &Path) -> bool {
        #[cfg(windows)]
        {
            win32::is_volume_root(path)
        }

        #[cfg(not(windows))]
        {
            let _ = path;
            false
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
        fs::create_dir_all(parent)
    }

    fn restore_entry(&self, from: &Path, to: &Path) -> Result<(), RepositoryFileError> {
        #[cfg(windows)]
        let rename_result = win32::rename_with_transient_retry(from, to);

        #[cfg(not(windows))]
        let rename_result = fs::rename(from, to);

        match rename_result {
            Ok(()) => Ok(()),

            Err(error) if is_cross_volume_rename_error(&error) => {
                copy_entry_and_remove_source(from, to)
            }

            Err(error) => Err(RepositoryFileError::Io {
                message: error.to_string(),
                path: Some(to.to_string_lossy().into_owned()),
            }),
        }
    }

    fn remove_metadata_file_best_effort(&self, path: &Path) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(windows)]
mod win32 {
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use spooky_core::engine::wire::{retry_transient_rename_with, windows_path_equivalence_key};
    use spooky_core::files::RepositoryFileError;
    use spooky_core::git::TrashedItem;
    use windows::Win32::Foundation::{E_ABORT, ERROR_NOT_SAME_DEVICE};
    use windows::Win32::Storage::FileSystem::GetVolumePathNameW;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, COPYENGINE_E_RECYCLE_FORCE_NUKE,
        COPYENGINE_E_RECYCLE_PATH_TOO_LONG, COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
        COPYENGINE_E_RECYCLE_UNKNOWN_ERROR, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
        FOF_SILENT, FOFX_ADDUNDORECORD, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOLDERID_Profile,
        FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
        IShellItem, KF_FLAG_DEFAULT, SHCreateItemFromParsingName, SHGetKnownFolderPath,
        SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    use windows_core::{HRESULT, PCWSTR, PWSTR, Ref, Result as WinResult, implement};

    use super::canonicalize_shell_parsing_path_str;

    /// 同卷还原重命名辅助：遭遇杀毒软件或索引器瞬时共享 / 锁冲突时复用核心有界短退避重试。
    pub(super) fn rename_with_transient_retry(from: &Path, to: &Path) -> io::Result<()> {
        retry_transient_rename_with(
            || std::fs::rename(from, to),
            |delay_ms| std::thread::sleep(std::time::Duration::from_millis(delay_ms)),
        )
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
    struct CoTaskMemPwstr(PWSTR);

    impl CoTaskMemPwstr {
        /// 将 UTF-16 缓冲区解码为 Rust `String`。
        fn to_string_checked(&self) -> Result<String, RepositoryFileError> {
            // SAFETY: 指针由成功的 `GetDisplayName` / `SHGetKnownFolderPath` 返回，以 NUL 结尾。
            unsafe { self.0.to_string() }.map_err(|error| RepositoryFileError::Io {
                message: format!("failed to decode Windows Shell path: {error}"),
                path: None,
            })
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
            Ok(())
        }

        fn FinishOperations(&self, _hrresult: HRESULT) -> WinResult<()> {
            Ok(())
        }

        fn PreRenameItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
        ) -> WinResult<()> {
            Ok(())
        }

        fn PostRenameItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
            _hrrename: HRESULT,
            _psinewlycreated: Ref<'_, IShellItem>,
        ) -> WinResult<()> {
            Ok(())
        }

        fn PreMoveItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psidestinationfolder: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
        ) -> WinResult<()> {
            Ok(())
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
            Ok(())
        }

        fn PreCopyItem(
            &self,
            _dwflags: u32,
            _psiitem: Ref<'_, IShellItem>,
            _psidestinationfolder: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
        ) -> WinResult<()> {
            Ok(())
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
            Ok(())
        }

        fn PreDeleteItem(&self, dwflags: u32, psiitem: Ref<'_, IShellItem>) -> WinResult<()> {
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
        }

        fn PostDeleteItem(
            &self,
            _dwflags: u32,
            psiitem: Ref<'_, IShellItem>,
            hrdelete: HRESULT,
            psinewlycreated: Ref<'_, IShellItem>,
        ) -> WinResult<()> {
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
        }

        fn PreNewItem(
            &self,
            _dwflags: u32,
            _psidestinationfolder: Ref<'_, IShellItem>,
            _psznewname: &PCWSTR,
        ) -> WinResult<()> {
            Ok(())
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
            Ok(())
        }

        fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> WinResult<()> {
            Ok(())
        }

        fn ResetTimer(&self) -> WinResult<()> {
            Ok(())
        }

        fn PauseTimer(&self) -> WinResult<()> {
            Ok(())
        }

        fn ResumeTimer(&self) -> WinResult<()> {
            Ok(())
        }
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

    /// 经 Windows `IFileOperation` 与 `FOFX_RECYCLEONDELETE` 将路径批次移入回收站并捕获 `$Recycle.Bin` 落盘路径。
    pub(super) fn move_entries_to_recycle_bin(
        paths: &[String],
    ) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        let paths_owned = paths.to_vec();

        run_on_sta_thread(move || move_entries_on_sta(&paths_owned))
    }

    /// 在已初始化的 STA 线程内执行 `IFileOperation::DeleteItem` 批次删除并汇总 `$Recycle.Bin` 路径。
    fn move_entries_on_sta(paths: &[String]) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        // SAFETY: 当前线程已通过 `ComApartmentGuard` 完成 STA 初始化。
        let file_op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }
            .map_err(|error| RepositoryFileError::Io {
                message: format!("CoCreateInstance(FileOperation) failed: {error}"),
                path: None,
            })?;

        let flags = FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_NOERRORUI
            | FOF_SILENT
            | FOFX_EARLYFAILURE
            | FOFX_RECYCLEONDELETE
            | FOFX_ADDUNDORECORD;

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

            // SAFETY: 所有待删项均已入队，执行同步回收站操作。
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

            return Err(RepositoryFileError::TrashUnavailable);
        }

        if let Some((hr, ref source_path)) = state.first_failure {
            return Err(map_shell_hresult_error(
                hr,
                source_path.clone(),
                "DeleteItem",
            ));
        }

        let mut items = Vec::with_capacity(paths.len());
        let allow_ordered_fallback = state.ordered_recycled.len() == paths.len();

        for (index, original_path) in paths.iter().enumerate() {
            let recycled = state
                .recycled_by_source_key
                .get(&source_keys[index])
                .cloned()
                .flatten()
                .or_else(|| {
                    allow_ordered_fallback
                        .then(|| state.ordered_recycled.get(index).cloned().flatten())
                        .flatten()
                });

            let Some(location) = recycled else {
                return Err(RepositoryFileError::TrashUnavailable);
            };

            items.push(TrashedItem {
                path: original_path.clone(),
                location: Some(location),
            });
        }

        Ok(items)
    }

    /// 判断 `fs::rename` 错误是否为 Windows 跨卷移动失败（`ERROR_NOT_SAME_DEVICE = 17`）。
    pub(super) fn is_cross_volume_error(error: &io::Error) -> bool {
        error.kind() == io::ErrorKind::CrossesDevices
            || error.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE.0 as i32)
    }

    /// 通过 `GetVolumePathNameW` 判断目标路径是否为卷根或 NTFS 目录挂载点。
    pub(super) fn is_volume_root(path: &Path) -> bool {
        let Ok(resolved) = resolve_shell_parsing_path(path) else {
            return false;
        };

        let wide_input = encode_wide_nul(OsStr::new(&resolved));
        let mut buffer = vec![0u16; wide_input.len().saturating_add(64).max(320)];

        // SAFETY: `wide_input` 以 NUL 结尾，`buffer` 为可写 UTF-16 输出缓冲区。
        let ok = unsafe { GetVolumePathNameW(PCWSTR(wide_input.as_ptr()), &mut buffer) };

        if ok.is_err() {
            return false;
        }

        let nul_pos = buffer
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(buffer.len());
        let volume_root = String::from_utf16_lossy(&buffer[..nul_pos]);

        if volume_root.is_empty() {
            return false;
        }

        windows_path_equivalence_key(&volume_root) == windows_path_equivalence_key(&resolved)
    }

    /// 获取当前 Windows 用户主目录：优先环境变量 `USERPROFILE`，缺失时回退 `SHGetKnownFolderPath(FOLDERID_Profile)`。
    pub(super) fn home_directory() -> Option<String> {
        if let Ok(profile) = std::env::var("USERPROFILE")
            && !profile.is_empty()
        {
            return Some(profile);
        }

        if let (Ok(drive), Ok(home_path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH"))
            && !drive.is_empty()
            && !home_path.is_empty()
        {
            return Some(format!("{drive}{home_path}"));
        }

        // SAFETY: 请求系统已知文件夹 `FOLDERID_Profile` 并由 `CoTaskMemPwstr` 释放返回缓冲区。
        let pwstr =
            unsafe { SHGetKnownFolderPath(&FOLDERID_Profile, KF_FLAG_DEFAULT, None) }.ok()?;
        let guard = CoTaskMemPwstr(pwstr);
        guard
            .to_string_checked()
            .ok()
            .filter(|path| !path.is_empty())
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
        guard.to_string_checked()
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

        // 无论宿主卷是否启用回收站，均继续实机校验 `home_directory`、`is_volume_root` 与卷根保护规则。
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
