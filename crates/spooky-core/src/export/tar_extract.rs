//! 纯 Rust 安全 tar 解包器：防御绝对路径、目录穿越、符号链接逃逸与设备节点。

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tar::{Archive, Entry, EntryType};

use crate::runtime::CancelToken;

use super::ExportError;

/// 文件流式拷贝缓冲区大小（64 KiB）。
const COPY_BUFFER_BYTES: usize = 64 * 1024;

/// 延迟应用元数据与权限的目录记录，等待全部条目解包后再按深度逆序收口。
struct DeferredDir {
    /// 相对于解包根目录的层级深度。
    depth: usize,

    /// 目录在文件系统上的完整路径。
    path: PathBuf,

    /// tar 头部记录的权限模式（若有效）。
    mode: Option<u32>,

    /// tar 头部记录的修改时间（若有效）。
    mtime: Option<SystemTime>,
}

/// 将 `source` tar 归档安全解包到 `destination` 目录，过程中响应 `cancel` 取消信号。
pub fn extract_tar_safely(
    source: &Path,
    destination: &Path,
    cancel: &CancelToken,
) -> Result<(), ExportError> {
    if cancel.is_cancelled() {
        return Err(ExportError::Cancelled);
    }

    ensure_safe_root_directory(destination)?;

    let canonical_destination = fs::canonicalize(destination).map_err(|err| {
        ExportError::Archive(format!(
            "failed to canonicalize destination directory: {err}"
        ))
    })?;

    let file = File::open(source)
        .map_err(|err| ExportError::Archive(format!("failed to open tar archive: {err}")))?;

    let mut archive = Archive::new(file);

    let entries = archive
        .entries()
        .map_err(|err| ExportError::Archive(format!("failed to read tar entries: {err}")))?;

    let mut deferred_dirs: Vec<DeferredDir> = Vec::new();
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];

    for entry_result in entries {
        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        let mut entry = entry_result
            .map_err(|err| ExportError::Archive(format!("invalid tar entry: {err}")))?;

        let entry_type = entry.header().entry_type();

        // 跳过 PAX 与 GNU 扩展元数据条目，`tar::Archive::entries` 已将其属性合并至后续成员。
        if is_metadata_entry(entry_type) {
            continue;
        }

        let is_legacy_dir =
            entry.header().as_ustar().is_none() && entry.path_bytes().ends_with(b"/");

        let is_dir = entry_type.is_dir() || (entry_type.is_file() && is_legacy_dir);

        let segments = parse_safe_entry_path(&entry)?;

        // 规范化后为空的路径仅在目录条目（如 `.` 或 `./`）时跳过，其它类型一律拒绝。
        if segments.is_empty() {
            if is_dir {
                continue;
            }

            return Err(ExportError::Archive(
                "non-directory tar entry has empty path".to_owned(),
            ));
        }

        let target_path = ensure_safe_parent_dirs(destination, &segments[..segments.len() - 1])?
            .join(&segments[segments.len() - 1]);

        if is_dir {
            extract_directory(&entry, &target_path, segments.len(), &mut deferred_dirs)?;
            continue;
        }

        if entry_type.is_file() || entry_type.is_contiguous() {
            extract_regular_file(&mut entry, &target_path, &mut buffer, cancel)?;
            continue;
        }

        if entry_type.is_symlink() {
            extract_symlink(&entry, &target_path)?;
            continue;
        }

        if entry_type.is_hard_link() {
            extract_hard_link(&entry, destination, &canonical_destination, &target_path)?;
            continue;
        }

        // 拒绝设备节点、命名管道及稀疏文件等非常规条目。
        return Err(ExportError::Archive(format!(
            "unsupported tar entry type: {:?}",
            entry_type
        )));
    }

    apply_deferred_directory_metadata(deferred_dirs, cancel)
}

/// 判断条目是否为 PAX 或 GNU 长路径扩展元数据条目。
fn is_metadata_entry(entry_type: EntryType) -> bool {
    entry_type.is_pax_global_extensions()
        || entry_type.is_pax_local_extensions()
        || entry_type.is_gnu_longname()
        || entry_type.is_gnu_longlink()
}

/// 确保解包根目录自身存在、为真实目录且非符号链接或重解析点。
fn ensure_safe_root_directory(destination: &Path) -> Result<(), ExportError> {
    match fs::symlink_metadata(destination) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                return Err(ExportError::Archive(format!(
                    "extraction destination is not a real directory: {}",
                    destination.display()
                )));
            }

            Ok(())
        }

        Err(err) if err.kind() == io::ErrorKind::NotFound => fs::create_dir(destination)
            .map_err(|create_err| ExportError::Io(create_err.to_string())),

        Err(err) => Err(ExportError::Io(err.to_string())),
    }
}

/// 从 tar 条目解析并校验相对路径分量，返回安全的普通路径段列表。
fn parse_safe_entry_path<R: Read>(entry: &Entry<'_, R>) -> Result<Vec<OsString>, ExportError> {
    let raw_bytes = entry.path_bytes();

    let entry_path = entry
        .path()
        .map_err(|err| ExportError::Archive(format!("invalid tar entry path: {err}")))?;

    sanitize_relative_path(raw_bytes.as_ref(), entry_path.as_ref())
}

/// 校验路径字节与 `Path` 组件：拒绝 NUL、平台前导路径分隔符、Windows 反斜杠、绝对路径、盘符前缀与 `..`。
fn sanitize_relative_path(raw_bytes: &[u8], path: &Path) -> Result<Vec<OsString>, ExportError> {
    if raw_bytes.contains(&0) {
        return Err(ExportError::Archive(
            "archive path contains NUL byte".to_owned(),
        ));
    }

    // 仅 Windows 将前导 `\` 视作根路径分隔符；Unix 下 `\` 属于普通文件名的合法首字符。
    let has_leading_separator =
        raw_bytes.starts_with(b"/") || (cfg!(windows) && raw_bytes.starts_with(b"\\"));

    if has_leading_separator || path.is_absolute() {
        return Err(ExportError::Archive(format!(
            "archive path must be relative: {}",
            path.display()
        )));
    }

    // Windows 上 `Path::components` 会将任意位置的 `\` 视作目录分隔符并拆成多层路径，
    // 为避免与 POSIX tar 路径语义产生歧义，Windows 统一拒绝包含 `\` 的条目路径。
    if cfg!(windows) && raw_bytes.contains(&b'\\') {
        return Err(ExportError::Archive(format!(
            "archive path contains unsupported backslash on Windows: {}",
            path.display()
        )));
    }

    let mut segments = Vec::new();

    for component in path.components() {
        match component {
            Component::CurDir => {}

            Component::Normal(segment) => {
                segments.push(segment.to_os_string());
            }

            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ExportError::Archive(format!(
                    "unsafe archive path component in: {}",
                    path.display()
                )));
            }
        }
    }

    Ok(segments)
}

/// 从 `destination` 起逐级校验并创建中间父目录，遇到已存在的符号链接或非目录时立即拒绝。
fn ensure_safe_parent_dirs(
    destination: &Path,
    parent_segments: &[OsString],
) -> Result<PathBuf, ExportError> {
    let mut current = destination.to_path_buf();

    for segment in parent_segments {
        current.push(segment);

        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return Err(ExportError::Archive(format!(
                        "unsafe intermediate path during extraction: {}",
                        current.display()
                    )));
                }
            }

            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|create_err| {
                    ExportError::Io(format!(
                        "failed to create directory {}: {create_err}",
                        current.display()
                    ))
                })?;

                ensure_dir_writable(&current)?;
            }

            Err(err) => {
                return Err(ExportError::Io(format!(
                    "failed to inspect parent directory {}: {err}",
                    current.display()
                )));
            }
        }
    }

    Ok(current)
}

/// 确认最终目标路径不存在；若已存在（包括悬空符号链接）则拒绝覆盖。
fn ensure_target_absent(target_path: &Path) -> Result<(), ExportError> {
    match fs::symlink_metadata(target_path) {
        Ok(_) => Err(ExportError::Archive(format!(
            "target path already exists or is a symlink: {}",
            target_path.display()
        ))),

        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),

        Err(err) => Err(ExportError::Io(format!(
            "failed to inspect target path {}: {err}",
            target_path.display()
        ))),
    }
}

/// 解包目录条目：先以可写权限确保存在，再将最终权限与修改时间记入延迟列表。
fn extract_directory<R: Read>(
    entry: &Entry<'_, R>,
    target_path: &Path,
    depth: usize,
    deferred_dirs: &mut Vec<DeferredDir>,
) -> Result<(), ExportError> {
    match fs::symlink_metadata(target_path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                return Err(ExportError::Archive(format!(
                    "directory entry collides with non-directory or symlink: {}",
                    target_path.display()
                )));
            }
        }

        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(target_path).map_err(|create_err| {
                ExportError::Io(format!(
                    "failed to create directory {}: {create_err}",
                    target_path.display()
                ))
            })?;
        }

        Err(err) => {
            return Err(ExportError::Io(format!(
                "failed to inspect directory {}: {err}",
                target_path.display()
            )));
        }
    }

    ensure_dir_writable(target_path)?;

    let mode = entry.header().mode().ok();
    let mtime = extract_valid_mtime(entry);

    if mode.is_some() || mtime.is_some() {
        deferred_dirs.push(DeferredDir {
            depth,
            path: target_path.to_path_buf(),
            mode,
            mtime,
        });
    }

    Ok(())
}

/// 解包普通文件：拒绝已有符号链接目标、启用 `O_NOFOLLOW` 独占创建并分块拷贝。
fn extract_regular_file<R: Read>(
    entry: &mut Entry<'_, R>,
    target_path: &Path,
    buffer: &mut [u8],
    cancel: &CancelToken,
) -> Result<(), ExportError> {
    ensure_target_absent(target_path)?;

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = options.open(target_path).map_err(|err| {
        ExportError::Archive(format!(
            "failed to create extracted file {}: {err}",
            target_path.display()
        ))
    })?;

    loop {
        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        let read_bytes = entry
            .read(buffer)
            .map_err(|err| ExportError::Archive(format!("failed to read tar entry data: {err}")))?;

        if read_bytes == 0 {
            break;
        }

        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        file.write_all(&buffer[..read_bytes]).map_err(|err| {
            ExportError::Io(format!(
                "failed to write extracted file {}: {err}",
                target_path.display()
            ))
        })?;
    }

    // 先同步修改时间再收紧只读权限，避免权限收紧后影响元数据写入。
    if let Some(mtime) = extract_valid_mtime(entry) {
        file.set_modified(mtime).map_err(|err| {
            ExportError::Io(format!(
                "failed to set modified time for {}: {err}",
                target_path.display()
            ))
        })?;
    }

    if let Ok(raw_mode) = entry.header().mode() {
        apply_file_permissions(&file, raw_mode).map_err(|err| {
            ExportError::Io(format!(
                "failed to set permissions for {}: {err}",
                target_path.display()
            ))
        })?;
    }

    Ok(())
}

/// 解包符号链接条目：允许相对或悬空链接目标，但链接文件自身路径已通过祖先安全校验。
fn extract_symlink<R: Read>(entry: &Entry<'_, R>, target_path: &Path) -> Result<(), ExportError> {
    ensure_target_absent(target_path)?;

    let raw_link = entry
        .link_name_bytes()
        .ok_or_else(|| ExportError::Archive("symlink entry missing link target".to_owned()))?;

    if raw_link.is_empty() || raw_link.contains(&0) {
        return Err(ExportError::Archive(
            "symlink target is empty or contains NUL byte".to_owned(),
        ));
    }

    let link_target = entry
        .link_name()
        .map_err(|err| ExportError::Archive(format!("invalid symlink target path: {err}")))?
        .ok_or_else(|| ExportError::Archive("symlink entry missing link target".to_owned()))?;

    create_symlink(link_target.as_ref(), target_path).map_err(|err| {
        ExportError::Io(format!(
            "failed to create symlink {}: {err}",
            target_path.display()
        ))
    })
}

/// 解包硬链接条目：严格校验链接源位于解包根目录内部、无中间符号链接且非目录或符号链接。
fn extract_hard_link<R: Read>(
    entry: &Entry<'_, R>,
    destination: &Path,
    canonical_destination: &Path,
    target_path: &Path,
) -> Result<(), ExportError> {
    ensure_target_absent(target_path)?;

    let raw_link = entry
        .link_name_bytes()
        .ok_or_else(|| ExportError::Archive("hard link entry missing link target".to_owned()))?;

    if raw_link.is_empty() {
        return Err(ExportError::Archive("hard link target is empty".to_owned()));
    }

    let link_path = entry
        .link_name()
        .map_err(|err| ExportError::Archive(format!("invalid hard link target path: {err}")))?
        .ok_or_else(|| ExportError::Archive("hard link entry missing link target".to_owned()))?;

    let link_segments = sanitize_relative_path(raw_link.as_ref(), link_path.as_ref())?;

    if link_segments.is_empty() {
        return Err(ExportError::Archive(
            "hard link target resolves to empty path".to_owned(),
        ));
    }

    // 逐级检查链接源路径的每一段，阻止经由中间符号链接或已存在符号链接创建硬链接。
    let mut link_source = destination.to_path_buf();

    for segment in &link_segments[..link_segments.len() - 1] {
        link_source.push(segment);

        let meta = fs::symlink_metadata(&link_source).map_err(|err| {
            ExportError::Archive(format!(
                "hard link source ancestor unavailable {}: {err}",
                link_source.display()
            ))
        })?;

        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            return Err(ExportError::Archive(format!(
                "unsafe hard link source ancestor: {}",
                link_source.display()
            )));
        }
    }

    link_source.push(&link_segments[link_segments.len() - 1]);

    let source_meta = fs::symlink_metadata(&link_source).map_err(|err| {
        ExportError::Archive(format!(
            "hard link source unavailable {}: {err}",
            link_source.display()
        ))
    })?;

    if is_symlink_or_reparse(&source_meta) || !source_meta.is_file() {
        return Err(ExportError::Archive(format!(
            "hard link source must be a regular non-symlink file: {}",
            link_source.display()
        )));
    }

    let canonical_source = fs::canonicalize(&link_source).map_err(|err| {
        ExportError::Archive(format!(
            "failed to canonicalize hard link source {}: {err}",
            link_source.display()
        ))
    })?;

    if !canonical_source.starts_with(canonical_destination) {
        return Err(ExportError::Archive(format!(
            "hard link source escapes destination directory: {}",
            link_source.display()
        )));
    }

    fs::hard_link(&link_source, target_path).map_err(|err| {
        ExportError::Io(format!(
            "failed to create hard link {}: {err}",
            target_path.display()
        ))
    })
}

/// 按深度从深到浅回放目录的修改时间与权限模式。
fn apply_deferred_directory_metadata(
    mut deferred_dirs: Vec<DeferredDir>,
    cancel: &CancelToken,
) -> Result<(), ExportError> {
    deferred_dirs.sort_by_key(|dir| std::cmp::Reverse(dir.depth));

    for dir in deferred_dirs {
        if cancel.is_cancelled() {
            return Err(ExportError::Cancelled);
        }

        let meta = fs::symlink_metadata(&dir.path).map_err(|err| {
            ExportError::Archive(format!(
                "deferred directory missing {}: {err}",
                dir.path.display()
            ))
        })?;

        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            return Err(ExportError::Archive(format!(
                "deferred directory became symlink or non-directory: {}",
                dir.path.display()
            )));
        }

        if let Some(mtime) = dir.mtime {
            apply_directory_mtime(&dir.path, mtime)?;
        }

        if let Some(raw_mode) = dir.mode {
            apply_path_permissions(&dir.path, raw_mode).map_err(|err| {
                ExportError::Io(format!(
                    "failed to apply directory permissions for {}: {err}",
                    dir.path.display()
                ))
            })?;
        }
    }

    Ok(())
}

/// 从 tar 头部提取有效的修改时间（忽略 0 与溢出值）。
fn extract_valid_mtime<R: Read>(entry: &Entry<'_, R>) -> Option<SystemTime> {
    let secs = entry.header().mtime().ok()?;

    if secs == 0 {
        return None;
    }

    UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

/// 判断元数据是否表示符号链接（Windows 同时检测重解析点属性）。
#[cfg(unix)]
fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// 判断元数据是否表示符号链接或 Windows 重解析点。
#[cfg(windows)]
fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

/// 解包阶段保证目录在 Unix 下至少具备所有者可读写执行权限，以免子项写入失败。
#[cfg(unix)]
fn ensure_dir_writable(path: &Path) -> Result<(), ExportError> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|err| {
        ExportError::Io(format!(
            "failed to make directory writable {}: {err}",
            path.display()
        ))
    })
}

/// Windows 新建目录默认可写，此处为空实现。
#[cfg(windows)]
fn ensure_dir_writable(_path: &Path) -> Result<(), ExportError> {
    Ok(())
}

/// 在 Unix 下对已打开的普通文件句柄设置 `mode & 0o777`（剥离 setuid/setgid/sticky）。
#[cfg(unix)]
fn apply_file_permissions(file: &File, raw_mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    file.set_permissions(fs::Permissions::from_mode(raw_mode & 0o777))
}

/// 在 Windows 下根据写位决定是否标记文件为只读。
#[cfg(windows)]
fn apply_file_permissions(file: &File, raw_mode: u32) -> io::Result<()> {
    if raw_mode & 0o200 != 0 {
        return Ok(());
    }

    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)
}

/// 在 Unix 下对目录路径设置 `mode & 0o777`。
#[cfg(unix)]
fn apply_path_permissions(path: &Path, raw_mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(raw_mode & 0o777))
}

/// 在 Windows 下仅当目录模式缺少写位时设置只读标记。
#[cfg(windows)]
fn apply_path_permissions(path: &Path, raw_mode: u32) -> io::Result<()> {
    if raw_mode & 0o200 != 0 {
        return Ok(());
    }

    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions)
}

/// 在 Unix 下打开目录句柄并设置修改时间。
#[cfg(unix)]
fn apply_directory_mtime(path: &Path, mtime: SystemTime) -> Result<(), ExportError> {
    let dir = File::open(path).map_err(|err| {
        ExportError::Io(format!(
            "failed to open directory for mtime {}: {err}",
            path.display()
        ))
    })?;

    dir.set_modified(mtime).map_err(|err| {
        ExportError::Io(format!(
            "failed to set directory mtime {}: {err}",
            path.display()
        ))
    })
}

/// Windows 上标准库 `File::open` 不支持直接打开目录句柄，跳过目录时间戳回放。
#[cfg(windows)]
fn apply_directory_mtime(_path: &Path, _mtime: SystemTime) -> Result<(), ExportError> {
    Ok(())
}

/// 在 Unix 上创建符号链接。
#[cfg(unix)]
fn create_symlink(link_target: &Path, destination: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(link_target, destination)
}

/// 在 Windows 上根据相对目标是否为已有目录选择目录或文件符号链接。
#[cfg(windows)]
fn create_symlink(link_target: &Path, destination: &Path) -> io::Result<()> {
    let target_is_dir = !link_target.is_absolute()
        && destination
            .parent()
            .and_then(|parent| fs::metadata(parent.join(link_target)).ok())
            .is_some_and(|meta| meta.is_dir());

    if target_is_dir {
        std::os::windows::fs::symlink_dir(link_target, destination)
    } else {
        std::os::windows::fs::symlink_file(link_target, destination)
    }
}
