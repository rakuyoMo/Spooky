//! 目标同卷临时目录与跨平台原子替换工具，保证写入失败或取消时不破坏原有目标。

use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};

use crate::foundation::random_bytes;
use crate::runtime::CancelToken;

use super::ExportError;

/// 创建在目标同卷父目录下的隐藏临时工作目录，析构时尽力清理全部残留文件与只读子目录。
#[derive(Debug)]
pub struct TempSiblingDir {
    /// 临时目录完整路径（形如 `<parent>/.spooky-export-<16 位 hex>`）。
    path: PathBuf,
}

impl TempSiblingDir {
    /// 在 `parent` 目录下创建随机隐藏临时目录；Unix 下强制设为 `0o700`。
    pub fn create_in(parent: &Path) -> io::Result<Self> {
        let base = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };

        for _ in 0..16 {
            let suffix = random_hex_16()?;
            let candidate = base.join(format!(".spooky-export-{suffix}"));

            match fs::create_dir(&candidate) {
                Ok(()) => {
                    set_private_dir_permissions(&candidate)?;
                    return Ok(Self { path: candidate });
                }

                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,

                Err(err) => return Err(err),
            }
        }

        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to allocate unique temporary staging directory",
        ))
    }

    /// 返回临时工作目录路径引用。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempSiblingDir {
    fn drop(&mut self) {
        let _ = remove_path_best_effort(&self.path);
    }
}

/// 将 `source` 移动或原子替换到 `destination`，悬空符号链接也视为已存在目标。
pub fn move_or_replace(source: &Path, destination: &Path) -> io::Result<()> {
    if let Some(parent) = destination
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }

    match fs::symlink_metadata(destination) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => fs::rename(source, destination),

        Err(err) => Err(err),

        Ok(_) => replace_existing(source, destination),
    }
}

/// 在目标同卷临时目录内写入 `<temp>/item`，核对未取消后再原子替换 `destination`。
pub async fn with_same_volume_replacement<F, Fut>(
    destination: &Path,
    cancel: &CancelToken,
    write: F,
) -> Result<(), ExportError>
where
    F: FnOnce(PathBuf) -> Fut,
    Fut: Future<Output = Result<(), ExportError>>,
{
    if cancel.is_cancelled() {
        return Err(ExportError::Cancelled);
    }

    let parent = destination
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    fs::create_dir_all(parent).map_err(|err| ExportError::Io(err.to_string()))?;

    let staging =
        TempSiblingDir::create_in(parent).map_err(|err| ExportError::Io(err.to_string()))?;

    let item = staging.path().join("item");
    write(item.clone()).await?;

    if cancel.is_cancelled() {
        return Err(ExportError::Cancelled);
    }

    move_or_replace(&item, destination).map_err(|err| ExportError::Io(err.to_string()))
}

/// macOS 优先使用 `renamex_np(RENAME_SWAP)` 原子互换，不支持时回退至同卷两步替换。
#[cfg(target_os = "macos")]
fn replace_existing(source: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let src_c = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;

    let dst_c = CString::new(destination.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination path contains NUL")
    })?;

    // SAFETY: 两个指针均来自有效且以 NUL 结尾的 `CString`，并在调用期间保持存活。
    let rc = unsafe { libc::renamex_np(src_c.as_ptr(), dst_c.as_ptr(), libc::RENAME_SWAP) };

    if rc == 0 {
        let _ = remove_path_best_effort(source);
        return Ok(());
    }

    let err = io::Error::last_os_error();

    if matches!(
        err.raw_os_error(),
        Some(libc::ENOTSUP | libc::EINVAL | libc::EXDEV)
    ) {
        return two_step_replace(source, destination);
    }

    Err(err)
}

/// 非 macOS 平台统一采用同卷两步备份替换。
#[cfg(not(target_os = "macos"))]
fn replace_existing(source: &Path, destination: &Path) -> io::Result<()> {
    two_step_replace(source, destination)
}

/// 先把原目标重命名至同卷临时备份路径，再把新条目重命名到目标；失败时自动回滚原目标。
pub(crate) fn two_step_replace(source: &Path, destination: &Path) -> io::Result<()> {
    let parent = destination
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let backup = allocate_backup_path(parent)?;
    fs::rename(destination, &backup)?;

    if let Err(err) = fs::rename(source, destination) {
        let _ = fs::rename(&backup, destination);
        return Err(err);
    }

    let _ = remove_path_best_effort(&backup);
    Ok(())
}

/// 在同卷父目录下分配尚不存在的备份路径名。
fn allocate_backup_path(parent: &Path) -> io::Result<PathBuf> {
    for _ in 0..16 {
        let suffix = random_hex_16()?;
        let candidate = parent.join(format!(".spooky-backup-{suffix}"));

        match fs::symlink_metadata(&candidate) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Ok(_) => continue,
            Err(err) => return Err(err),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate unique backup path",
    ))
}

/// 生成 16 位小写十六进制随机后缀。
fn random_hex_16() -> io::Result<String> {
    let bytes = random_bytes(8).map_err(|err| io::Error::other(err.to_string()))?;
    let mut hex = String::with_capacity(bytes.len() * 2);

    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }

    Ok(hex)
}

/// Unix 下将临时目录权限设为仅所有者可访问的 `0o700`。
#[cfg(unix)]
fn set_private_dir_permissions(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

/// Windows 平台沿用目录默认 ACL。
#[cfg(windows)]
fn set_private_dir_permissions(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// 尽力删除文件、符号链接或目录；遇到只读目录或文件时自动补齐写权限后重试。
fn remove_path_best_effort(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };

    if meta.file_type().is_symlink() || !meta.is_dir() {
        if fs::remove_file(path).is_ok() {
            return Ok(());
        }

        clear_readonly_if_needed(path, &meta);
        return remove_non_dir_fallback(path);
    }

    if fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }

    make_tree_writable(path);
    fs::remove_dir_all(path)
}

/// 递归放宽目录树中所有目录与非符号链接文件的写权限，确保清理阶段不被只读位阻断。
fn make_tree_writable(dir: &Path) {
    let _ = set_writable_dir(dir);

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let child_path = entry.path();

        let Ok(meta) = fs::symlink_metadata(&child_path) else {
            continue;
        };

        if meta.file_type().is_symlink() {
            continue;
        }

        if meta.is_dir() {
            make_tree_writable(&child_path);
        } else {
            let _ = set_writable_file(&child_path, &meta);
        }
    }
}

/// Unix 下将目录权限放宽为 `0o700`。
#[cfg(unix)]
fn set_writable_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

/// Windows 下清除目录的只读标记。
#[cfg(windows)]
#[expect(
    clippy::permissions_set_readonly_false,
    reason = "Windows 清理只读目录与文件前需清除只读属性，不涉及 Unix 权限位"
)]
fn set_writable_dir(path: &Path) -> io::Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();

    if permissions.readonly() {
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }

    Ok(())
}

/// Unix 下为普通文件补齐所有者读写权限 `0o600`。
#[cfg(unix)]
fn set_writable_file(path: &Path, _meta: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

/// Windows 下清除文件的只读标记。
#[cfg(windows)]
#[expect(
    clippy::permissions_set_readonly_false,
    reason = "Windows 清理只读目录与文件前需清除只读属性，不涉及 Unix 权限位"
)]
fn set_writable_file(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    let mut permissions = meta.permissions();

    if permissions.readonly() {
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }

    Ok(())
}

/// Windows 上非目录清理时清除只读标记；Unix 清理非目录条目时不依赖只读属性，此处为空实现。
#[cfg(unix)]
fn clear_readonly_if_needed(_path: &Path, _meta: &fs::Metadata) {}

/// Windows 上清除非符号链接文件的只读标记以允许删除。
#[cfg(windows)]
fn clear_readonly_if_needed(path: &Path, meta: &fs::Metadata) {
    if !meta.file_type().is_symlink() {
        let _ = set_writable_file(path, meta);
    }
}

/// Unix 下移除非目录或符号链接条目。
#[cfg(unix)]
fn remove_non_dir_fallback(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

/// Windows 下移除文件或目录符号链接（目录符号链接需调用 `remove_dir`）。
#[cfg(windows)]
fn remove_non_dir_fallback(path: &Path) -> io::Result<()> {
    fs::remove_file(path).or_else(|_| fs::remove_dir(path))
}
