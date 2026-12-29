//! Windows 盘符 / UNC / 卷 GUID 路径语义、长路径转换、文件名校验、目录重解析点判定与瞬时锁重试辅助。

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

pub use crate::engine::wire::{normalize_windows_path, windows_path_equivalence_key};

/// Windows 传统 `MAX_PATH` 字符容量上限（UTF-16 码元数，含末尾 NUL）。
pub const WINDOWS_MAX_PATH: usize = 260;

/// Windows 传统目录路径安全上限（`MAX_PATH - 12 = 248` UTF-16 码元，对齐 `CreateDirectoryW` 限制）。
pub const WINDOWS_MAX_DIR_PATH: usize = 248;

/// Win32 错误码：`ERROR_ACCESS_DENIED`（权限不足、目标只读或句柄阻止删除 / 重命名）。
pub const ERROR_ACCESS_DENIED: i32 = 5;

/// Win32 错误码：`ERROR_SHARING_VIOLATION`（另一进程以不兼容共享模式打开了文件）。
pub const ERROR_SHARING_VIOLATION: i32 = 32;

/// Win32 错误码：`ERROR_LOCK_VIOLATION`（文件字节区间被另一句柄锁定）。
pub const ERROR_LOCK_VIOLATION: i32 = 33;

/// Win32 错误码：`ERROR_FILENAME_EXCED_RANGE`（路径超过传统 `MAX_PATH` 长度限制）。
pub const ERROR_FILENAME_EXCED_RANGE: i32 = 206;

/// Win32 错误码：`ERROR_PRIVILEGE_NOT_HELD`（缺少 `SeCreateSymbolicLinkPrivilege`）。
pub const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// Win32 文件属性位：`FILE_ATTRIBUTE_DIRECTORY`。
pub const WINDOWS_FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;

/// Win32 文件属性位：`FILE_ATTRIBUTE_REPARSE_POINT`。
pub const WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

/// Windows 文件操作遭遇瞬时共享或区域锁冲突时的默认有界退避序列（毫秒，共 4 次重试）。
pub const WINDOWS_IO_RETRY_BACKOFF_MS: [u64; 4] = [5, 8, 12, 15];

/// Windows 单个路径分量（文件名或目录名）不合法的具体原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowsFileNameIssue {
    /// 文件名为空。
    Empty,

    /// 文件名包含 ASCII 控制字符（`0x00–0x1F`）。
    ControlCharacter,

    /// 文件名包含 Windows 禁止字符（`< > : " / \ | ? *`）。
    ForbiddenCharacter(char),

    /// 文件名以空格或点号结尾（含 `.` 与 `..`）。
    TrailingSpaceOrDot,

    /// 文件名命中 Windows 保留设备名（`CON`、`PRN`、`AUX`、`NUL`、`COM1`–`COM9`、`LPT1`–`LPT9` 及其带扩展名形式）。
    ReservedDeviceName,
}

impl fmt::Display for WindowsFileNameIssue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("file name is empty"),
            Self::ControlCharacter => formatter.write_str("file name contains control character"),
            Self::ForbiddenCharacter(ch) => {
                write!(formatter, "file name contains forbidden character '{ch}'")
            }
            Self::TrailingSpaceOrDot => formatter.write_str("file name ends with a space or dot"),
            Self::ReservedDeviceName => {
                formatter.write_str("file name uses a reserved Windows device name")
            }
        }
    }
}

/// Windows 路径转换与文件名校验的结构化错误分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsFsError {
    /// 输入路径为空或清洗后不含任何有效路径分量。
    EmptyPath,

    /// 路径包含 NUL 字节。
    ContainsNul,

    /// 期望工作区相对路径，但输入为绝对路径、盘符前缀或 UNC 路径。
    AbsoluteOrPrefixedPath,

    /// 路径包含逃逸工作区的 `..` 分量。
    PathTraversal,

    /// 相对路径包含非法冒号（如 NTFS Alternate Data Stream 流前缀）。
    ContainsColon,

    /// 本机路径不是合法 UTF-8。
    InvalidUtf8,

    /// 相对路径中的某个文件名分量不满足 Windows 命名约束。
    InvalidWindowsFileName {
        /// 触发校验失败的分量文本。
        segment: String,

        /// 具体违反的 Windows 文件名规则。
        reason: WindowsFileNameIssue,
    },
}

impl fmt::Display for WindowsFsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPath => formatter.write_str("path is empty"),
            Self::ContainsNul => formatter.write_str("path contains NUL byte"),
            Self::AbsoluteOrPrefixedPath => {
                formatter.write_str("expected relative path, got absolute or prefixed path")
            }
            Self::PathTraversal => formatter.write_str("path contains parent traversal '..'"),
            Self::ContainsColon => formatter.write_str("relative path contains forbidden ':'"),
            Self::InvalidUtf8 => formatter.write_str("path is not valid UTF-8"),

            Self::InvalidWindowsFileName { segment, reason } => {
                write!(formatter, "invalid Windows file name '{segment}': {reason}")
            }
        }
    }
}

impl std::error::Error for WindowsFsError {}

/// Windows 特殊文件系统 I/O 错误的结构化分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowsIoErrorKind {
    /// `ERROR_SHARING_VIOLATION` (32)：文件正被其他进程占用且共享模式冲突。
    SharingViolation,

    /// `ERROR_LOCK_VIOLATION` (33)：文件区间锁被占用。
    LockViolation,

    /// `ERROR_ACCESS_DENIED` (5)：权限不足、目标为只读文件或句柄阻止删除 / 重命名。
    AccessDenied,

    /// `ERROR_PRIVILEGE_NOT_HELD` (1314)：缺少创建符号链接特权（未开启开发者模式且非管理员）。
    SymlinkPrivilegeNotHeld,

    /// `ERROR_FILENAME_EXCED_RANGE` (206)：路径超出传统 `MAX_PATH` 限制。
    PathTooLong,

    /// 其他未特殊归类的系统 I/O 错误。
    Other,
}

/// 创建符号链接因缺少特权失败时提供的安全降级与诊断信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SymlinkPrivilegeDiagnostic {
    /// 触发退化的 Win32 错误码（固定为 `ERROR_PRIVILEGE_NOT_HELD = 1314`）。
    pub os_error_code: i32,

    /// 供诊断日志记录的安全脱敏错误类别名。
    pub diagnostic_code: &'static str,

    /// 面向用户与排障的恢复及安全降级建议。
    pub remediation: &'static str,
}

/// 本机删除单个目录项时应调用的底层删除原语分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalRemoveKind {
    /// 普通文件或文件型符号链接（调用 `remove_file`）。
    File,

    /// 目录型符号链接或 NTFS 目录重解析点，仅移除链接自身而不递归目标目录（调用 `remove_dir`）。
    DirectoryLink,

    /// 真实目录及其子树（调用 `remove_dir_all`）。
    DirectoryTree,
}

/// 剥离 Windows 逐字长路径前缀后的结构化分类结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StrippedVerbatim<'a> {
    /// 输入不带 `\\?\` 或 `//?/` 逐字前缀。
    Unchanged(&'a str),

    /// 循环剥离一层或多层普通逐字前缀后的剩余切片。
    Plain(&'a str),

    /// 命中大小写不敏感的 `\\?\UNC\` 或 `//?/UNC/` 前缀后的 `<server>\<share>...` 切片。
    Unc(&'a str),

    /// 命中无盘符挂载卷 GUID 路径 `\\?\Volume{<guid>}<tail>`，必须保留逐字卷前缀。
    VolumeGuid {
        /// 花括号内的卷 GUID 标识。
        guid: &'a str,

        /// 卷 GUID 之后的剩余尾部切片（可能为空，或以 `/` / `\` 开头）。
        tail: &'a str,
    },
}

/// 剥离 Windows 逐字长路径前缀：
/// 大小写不敏感地将 `\\?\UNC\` / `//?/UNC/` 还原为 `\\`，循环剥离嵌套逐字前缀，
/// 同时保留无盘符挂载卷 GUID 路径 `\\?\Volume{...}\...` 并统一其分隔符为 `\`。
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();

    match strip_verbatim_prefixes_str(&raw) {
        StrippedVerbatim::Unchanged(_) => path.to_path_buf(),
        StrippedVerbatim::Plain(rest) => PathBuf::from(rest),

        StrippedVerbatim::Unc(rest) => {
            let trimmed = rest.trim_start_matches(['/', '\\']);
            PathBuf::from(format!(r"\\{}", trimmed.replace('/', r"\")))
        }

        StrippedVerbatim::VolumeGuid { guid, tail } => {
            PathBuf::from(format!(r"\\?\Volume{{{guid}}}{}", tail.replace('/', r"\")))
        }
    }
}

/// 剥离 Windows 逐字长路径前缀（`strip_windows_verbatim_prefix` 的语义别名）。
pub fn strip_extended_length_prefix(path: &Path) -> PathBuf {
    strip_windows_verbatim_prefix(path)
}

/// 将 Git 内部以 `/` 分隔的工作区相对路径转换为 Windows 本机以 `\` 分隔的相对 `PathBuf`。
///
/// 拒绝空路径、绝对路径、盘符前缀、`:` 流前缀、NUL 字符与任何 `..` 分量。
pub fn git_path_to_windows_relative(git_path: &str) -> Result<PathBuf, WindowsFsError> {
    let segments = parse_validated_relative_segments(git_path)?;
    Ok(PathBuf::from(segments.join(r"\")))
}

/// 将 Windows 工作区相对 `Path` 规范转换为 Git 内部使用的 `/` 分隔 UTF-8 相对路径。
///
/// 拒绝空路径、非 UTF-8、绝对路径、盘符 / UNC 前缀、`:` 流前缀、NUL 字符与 `..` 分量。
pub fn windows_relative_to_git_path(rel_path: &Path) -> Result<String, WindowsFsError> {
    if rel_path.is_absolute() || rel_path.has_root() {
        return Err(WindowsFsError::AbsoluteOrPrefixedPath);
    }

    if matches!(rel_path.components().next(), Some(Component::Prefix(_))) {
        return Err(WindowsFsError::AbsoluteOrPrefixedPath);
    }

    let raw = rel_path.to_str().ok_or(WindowsFsError::InvalidUtf8)?;
    let segments = parse_validated_relative_segments(raw)?;
    Ok(segments.join("/"))
}

/// 将工作区根目录与 Git 内部相对路径安全拼接为本机路径，防止 `..`、盘符与流前缀逃逸。
pub fn join_worktree_windows_path(
    worktree_root: &Path,
    git_path: &str,
) -> Result<PathBuf, WindowsFsError> {
    let relative = git_path_to_windows_relative(git_path)?;
    let root_str = worktree_root.to_str().ok_or(WindowsFsError::InvalidUtf8)?;

    if root_str.is_empty() {
        return Err(WindowsFsError::EmptyPath);
    }

    let rel_str = relative.to_str().ok_or(WindowsFsError::InvalidUtf8)?;

    if is_windows_style_path_str(root_str) {
        let trimmed_root = trim_non_root_trailing_windows_separators(root_str);

        if trimmed_root.ends_with('\\') {
            return Ok(PathBuf::from(format!("{trimmed_root}{rel_str}")));
        }

        return Ok(PathBuf::from(format!(r"{trimmed_root}\{rel_str}")));
    }

    let mut joined = worktree_root.to_path_buf();

    for segment in rel_str.split('\\') {
        joined.push(segment);
    }

    Ok(joined)
}

/// 当绝对 Windows 路径达到或超过 `WINDOWS_MAX_DIR_PATH`（248 UTF-16 码元，覆盖 `CreateDirectoryW` 上限）时，
/// 规范化分隔符与点分量并附加 `\\?\` 或 `\\?\UNC\` 逐字长路径前缀；
/// 对已带 `\\?\` / `//?/` / `\\.\` / `//./` 前缀的路径同样规范分隔符并在根边界内消解 `.` / `..`。
pub fn to_extended_length_path(path: &Path) -> PathBuf {
    to_extended_length_path_with_threshold(path, WINDOWS_MAX_DIR_PATH)
}

/// 使用自定义 UTF-16 码元长度阈值将绝对 Windows 路径规范为合法逐字长路径形式。
///
/// - 已带 `\\.\` / `//./` 设备前缀的路径会统一 `\` 并在根边界内折叠 `.` / `..`。
/// - 已带 `\\?\` / `//?/` 逐字前缀的路径会解析盘符根、UNC 共享根或卷 GUID 根，统一 `\` 并折叠 `.` / `..`。
/// - 常规绝对路径若原始串超阈值但词法清理 `.` / `..` 后低于阈值，返回清理后的常规短路径。
pub fn to_extended_length_path_with_threshold(
    path: &Path,
    threshold_utf16_units: usize,
) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };

    // 处理 Win32 设备命名空间前缀（`\\.\` / `//./` / `\\./` / `//.\`）。
    if has_windows_device_prefix(raw) {
        return PathBuf::from(normalize_device_namespace_path(&raw[4..]));
    }

    // 处理已带 `\\?\` 或 `//?/` 逐字前缀（含嵌套前缀）的路径，确保不含非法 `/` 或未消解的 `.` / `..`。
    match strip_verbatim_prefixes_str(raw) {
        StrippedVerbatim::VolumeGuid { guid, tail } => {
            return PathBuf::from(format_clean_volume_guid_path(guid, tail));
        }

        StrippedVerbatim::Unc(rest) => {
            if let Some(cleaned_unc) = clean_unc_body(rest) {
                return PathBuf::from(format!(r"\\?\UNC\{}", &cleaned_unc[2..]));
            }

            return path.to_path_buf();
        }

        StrippedVerbatim::Plain(rest) => {
            if has_windows_device_prefix(rest) {
                return PathBuf::from(normalize_device_namespace_path(&rest[4..]));
            }

            if let Some((cleaned, is_unc)) = clean_absolute_windows_path_for_verbatim(rest) {
                if is_unc {
                    return PathBuf::from(format!(r"\\?\UNC\{}", &cleaned[2..]));
                }

                return PathBuf::from(format!(r"\\?\{cleaned}"));
            }

            return path.to_path_buf();
        }

        StrippedVerbatim::Unchanged(_) => {}
    }

    let Some((normalized, is_unc)) = clean_absolute_windows_path_for_verbatim(raw) else {
        return path.to_path_buf();
    };

    if normalized.encode_utf16().count() < threshold_utf16_units {
        if raw.encode_utf16().count() >= threshold_utf16_units {
            return PathBuf::from(normalized);
        }

        return path.to_path_buf();
    }

    if is_unc {
        PathBuf::from(format!(r"\\?\UNC\{}", &normalized[2..]))
    } else {
        PathBuf::from(format!(r"\\?\{normalized}"))
    }
}

/// 校验单个 Windows 文件或目录名是否命中保留设备名、禁用字符、控制字符或末尾空格 / 点号。
pub fn validate_windows_file_name(name: &str) -> Result<(), WindowsFileNameIssue> {
    if name.is_empty() {
        return Err(WindowsFileNameIssue::Empty);
    }

    if name == "." || name == ".." {
        return Err(WindowsFileNameIssue::TrailingSpaceOrDot);
    }

    for ch in name.chars() {
        if (ch as u32) < 0x20 {
            return Err(WindowsFileNameIssue::ControlCharacter);
        }

        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            return Err(WindowsFileNameIssue::ForbiddenCharacter(ch));
        }
    }

    if name.ends_with(' ') || name.ends_with('.') {
        return Err(WindowsFileNameIssue::TrailingSpaceOrDot);
    }

    if is_reserved_windows_device_name(name) {
        return Err(WindowsFileNameIssue::ReservedDeviceName);
    }

    Ok(())
}

/// 判断文件名是否命中 Windows 保留设备名（含带扩展名及主干末尾空格变体，如 `con.txt`、`nul .rs`）。
pub fn is_reserved_windows_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');

    match stem.len() {
        3 => {
            stem.eq_ignore_ascii_case("CON")
                || stem.eq_ignore_ascii_case("PRN")
                || stem.eq_ignore_ascii_case("AUX")
                || stem.eq_ignore_ascii_case("NUL")
        }

        4 => {
            let bytes = stem.as_bytes();
            let digit = bytes[3];

            if !matches!(digit, b'1'..=b'9') {
                return false;
            }

            let prefix = &stem[..3];
            prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT")
        }

        _ => false,
    }
}

/// 校验一条 Git 相对路径的全部路径分量是否都能合法落盘到 Windows 文件系统。
pub fn validate_windows_relative_path(git_path: &str) -> Result<(), WindowsFsError> {
    let segments = parse_validated_relative_segments(git_path)?;

    for segment in segments {
        if let Err(reason) = validate_windows_file_name(segment) {
            return Err(WindowsFsError::InvalidWindowsFileName {
                segment: segment.to_owned(),
                reason,
            });
        }
    }

    Ok(())
}

/// 按 Win32 原始错误码精确分类常见 Windows 文件系统特殊错误。
pub const fn classify_windows_io_error_code(raw_os_error: i32) -> WindowsIoErrorKind {
    match raw_os_error {
        ERROR_SHARING_VIOLATION => WindowsIoErrorKind::SharingViolation,
        ERROR_LOCK_VIOLATION => WindowsIoErrorKind::LockViolation,
        ERROR_ACCESS_DENIED => WindowsIoErrorKind::AccessDenied,
        ERROR_PRIVILEGE_NOT_HELD => WindowsIoErrorKind::SymlinkPrivilegeNotHeld,
        ERROR_FILENAME_EXCED_RANGE => WindowsIoErrorKind::PathTooLong,
        _ => WindowsIoErrorKind::Other,
    }
}

/// 对 `std::io::Error` 进行 Windows 特殊 I/O 错误分类。
pub fn classify_windows_io_error(error: &io::Error) -> WindowsIoErrorKind {
    error
        .raw_os_error()
        .map(classify_windows_io_error_code)
        .unwrap_or(WindowsIoErrorKind::Other)
}

/// 判断错误是否为可短暂退避重试的文件共享或区域锁冲突（32 / 33）。
pub fn is_sharing_or_lock_violation(error: &io::Error) -> bool {
    matches!(
        classify_windows_io_error(error),
        WindowsIoErrorKind::SharingViolation | WindowsIoErrorKind::LockViolation
    )
}

/// 判断错误是否属于文件占用、共享冲突或只读 / 句柄阻塞访问拒绝（32 / 33 / 5）。
pub fn is_file_in_use_error(error: &io::Error) -> bool {
    matches!(
        classify_windows_io_error(error),
        WindowsIoErrorKind::SharingViolation
            | WindowsIoErrorKind::LockViolation
            | WindowsIoErrorKind::AccessDenied
    )
}

/// 判断错误是否为 Windows 未授予符号链接特权导致的退化错误（`ERROR_PRIVILEGE_NOT_HELD = 1314`）。
pub fn is_symlink_privilege_error(error: &io::Error) -> bool {
    classify_windows_io_error(error) == WindowsIoErrorKind::SymlinkPrivilegeNotHeld
}

/// 若给定 I/O 错误为 Windows 符号链接权限不足（1314），返回结构化安全降级与排障诊断说明。
pub fn symlink_privilege_diagnostic(error: &io::Error) -> Option<SymlinkPrivilegeDiagnostic> {
    if !is_symlink_privilege_error(error) {
        return None;
    }

    Some(SymlinkPrivilegeDiagnostic {
        os_error_code: ERROR_PRIVILEGE_NOT_HELD,
        diagnostic_code: "windows_symlink_privilege_not_held",
        remediation: "Enable Windows Developer Mode, run with symlink creation privilege, or configure Git core.symlinks=false to fall back safely to plain-text link files.",
    })
}

/// 按固定短退避序列重试遇到 Windows 瞬时共享 / 区域锁冲突（32 / 33）的本机文件系统操作。
///
/// 退避动作由调用方或单元测试注入，避免测试依赖真实等待或墙钟耗时；非瞬时锁错误立即原样返回。
pub fn retry_transient_windows_io_with<T, F, S>(mut op: F, mut on_backoff: S) -> io::Result<T>
where
    F: FnMut() -> io::Result<T>,
    S: FnMut(u64),
{
    let mut attempt = 0usize;

    loop {
        match op() {
            Ok(value) => return Ok(value),

            Err(error) => {
                if is_sharing_or_lock_violation(&error)
                    && attempt < WINDOWS_IO_RETRY_BACKOFF_MS.len()
                {
                    on_backoff(WINDOWS_IO_RETRY_BACKOFF_MS[attempt]);
                    attempt += 1;
                    continue;
                }

                return Err(error);
            }
        }
    }
}

/// 在 Windows 上遇到 `ERROR_SHARING_VIOLATION (32)` 或 `ERROR_LOCK_VIOLATION (33)` 时执行有界短退避重试；
/// 在非 Windows 平台上直接执行一次操作，避免把 POSIX `EPIPE (32)` / `EDOM (33)` 误判为文件锁冲突。
pub fn retry_transient_windows_io<T, F>(op: F) -> io::Result<T>
where
    F: FnMut() -> io::Result<T>,
{
    #[cfg(windows)]
    {
        retry_transient_windows_io_with(op, |delay_ms| {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        })
    }

    #[cfg(not(windows))]
    {
        let mut op = op;
        op()
    }
}

/// 根据 Windows `symlink_metadata` 的符号链接方向、属性位与目录标志，判定删除条目应调用的原语分类。
///
/// 目录型符号链接（`mklink /D`）与 NTFS Junction（`mklink /J`）均携带目录与重解析点属性，
/// 必须使用 `remove_dir` 仅移除重解析点自身，防止 `remove_file` 触发 `ERROR_ACCESS_DENIED (5)`
/// 或误递归进入目标目录。
pub const fn classify_windows_remove_kind(
    is_symlink_dir: bool,
    file_attributes: u32,
    is_dir: bool,
) -> LocalRemoveKind {
    let dir_reparse_mask = WINDOWS_FILE_ATTRIBUTE_DIRECTORY | WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT;

    if is_symlink_dir || (file_attributes & dir_reparse_mask) == dir_reparse_mask {
        return LocalRemoveKind::DirectoryLink;
    }

    if is_dir {
        LocalRemoveKind::DirectoryTree
    } else {
        LocalRemoveKind::File
    }
}

/// 对不带逐字前缀的绝对 Windows 盘符或 UNC 路径执行分隔符统一与 `.` / `..` 词法消解。
///
/// 返回 `Some((规范常规路径, 是否为 UNC))`；相对路径、设备 / 逐字前缀或非法 UNC 服务器 / 共享名返回 `None`。
pub fn clean_absolute_windows_path_for_verbatim(raw: &str) -> Option<(String, bool)> {
    if has_windows_verbatim_or_device_prefix(raw) {
        return None;
    }

    let is_slash_unc = raw.starts_with("//")
        && raw
            .as_bytes()
            .get(2)
            .is_some_and(|byte| !matches!(byte, b'/' | b'\\'));

    if raw.starts_with(r"\\") || is_slash_unc {
        return clean_unc_body(&raw[2..]).map(|cleaned| (cleaned, true));
    }

    clean_drive_absolute_path(raw).map(|cleaned| (cleaned, false))
}

/// 剥离一层或多层 Windows 逐字前缀，返回结构化分类结果（供路径规范化、逐字剥离与长路径转换共享）。
pub(crate) fn strip_verbatim_prefixes_str(raw: &str) -> StrippedVerbatim<'_> {
    let mut current = raw;
    let mut stripped_any = false;

    loop {
        let bytes = current.as_bytes();

        if bytes.len() < 4
            || !matches!(bytes[0], b'\\' | b'/')
            || !matches!(bytes[1], b'\\' | b'/')
            || bytes[2] != b'?'
            || !matches!(bytes[3], b'\\' | b'/')
        {
            break;
        }

        let mut after_prefix = &current[4..];
        stripped_any = true;

        loop {
            // 识别无盘符卷 GUID 前缀 `Volume{...}`：立即停下并保留逐字卷命名空间。
            if let Some((guid, tail)) = split_volume_guid_prefix(after_prefix) {
                return StrippedVerbatim::VolumeGuid { guid, tail };
            }

            // 识别大小写不敏感的 `UNC\` / `UNC/` 逐字网络共享前缀。
            if after_prefix.len() >= 4
                && after_prefix[..3].eq_ignore_ascii_case("unc")
                && matches!(after_prefix.as_bytes()[3], b'\\' | b'/')
            {
                let unc_rest = after_prefix[4..].trim_start_matches(['/', '\\']);

                // 若 `UNC` 后的首段服务器名为 `?` 且后接分隔符，直接拼出 `\\?\...` 会在二次调用时被当作逐字前缀剥离；
                // 此处直接跳过该伪造逐字层并在同层继续收敛，保证任意畸形前缀均严格幂等。
                if unc_rest.len() >= 2
                    && unc_rest.as_bytes()[0] == b'?'
                    && matches!(unc_rest.as_bytes()[1], b'\\' | b'/')
                {
                    after_prefix = &unc_rest[2..];
                    continue;
                }

                return StrippedVerbatim::Unc(unc_rest);
            }

            break;
        }

        current = after_prefix;
    }

    if stripped_any {
        StrippedVerbatim::Plain(current)
    } else {
        StrippedVerbatim::Unchanged(raw)
    }
}

/// 识别并拆分 `Volume{<非空 GUID>}` 前缀（ASCII 大小写不敏感，后接分隔符或串尾）。
pub(crate) fn split_volume_guid_prefix(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();

    if bytes.len() < 9 || !input[..7].eq_ignore_ascii_case("volume{") {
        return None;
    }

    let rest_after_brace = &input[7..];
    let close_brace = rest_after_brace.find('}')?;

    if close_brace == 0 {
        return None;
    }

    let guid = &rest_after_brace[..close_brace];

    if guid
        .bytes()
        .any(|byte| matches!(byte, b'/' | b'\\' | b'{' | b'}' | 0))
    {
        return None;
    }

    let tail = &rest_after_brace[close_brace + 1..];

    if !tail.is_empty() && !matches!(tail.as_bytes()[0], b'\\' | b'/') {
        return None;
    }

    Some((guid, tail))
}

/// 将卷 GUID 与尾部路径统一为 `\` 并在卷根边界内消解 `.` / `..`，卷根保留末尾 `\`。
pub(crate) fn format_clean_volume_guid_path(guid: &str, tail: &str) -> String {
    let stack = fold_rooted_segments(tail);
    let mut out = String::with_capacity(13 + guid.len() + tail.len());
    out.push_str(r"\\?\Volume{");
    out.push_str(guid);
    out.push_str(r"}\");

    for (index, segment) in stack.iter().enumerate() {
        if index > 0 {
            out.push('\\');
        }

        out.push_str(segment);
    }

    out
}

/// 规范化 Win32 设备命名空间路径（`\\.\...`），统一分隔符并在根边界内消解 `.` / `..`。
pub(crate) fn normalize_device_namespace_path(body: &str) -> String {
    let trimmed = body.trim_start_matches(['/', '\\']);

    if let Some(clean_drive) = clean_drive_absolute_path(trimmed) {
        return format!(r"\\.\{clean_drive}");
    }

    let stack = fold_rooted_segments(trimmed);
    let mut out = String::with_capacity(4 + trimmed.len());
    out.push_str(r"\\.\");

    for (index, segment) in stack.iter().enumerate() {
        if index > 0 {
            out.push('\\');
        }

        // 当消解前导 `.` 分量后露出带子路径的盘符段（如 `c:`）时统一大写盘符，确保再次调用严格幂等。
        if index == 0
            && stack.len() > 1
            && segment.len() == 2
            && segment.as_bytes()[0].is_ascii_alphabetic()
            && segment.as_bytes()[1] == b':'
        {
            out.push(segment.as_bytes()[0].to_ascii_uppercase() as char);
            out.push(':');
        } else {
            out.push_str(segment);
        }
    }

    out
}

/// 判断路径是否已具备 Win32 设备命名空间前缀（`\\.\`、`//./`、`\\./`、`//.\`）。
pub(crate) fn has_windows_device_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();

    bytes.len() >= 4
        && matches!(bytes[0], b'\\' | b'/')
        && matches!(bytes[1], b'\\' | b'/')
        && bytes[2] == b'.'
        && matches!(bytes[3], b'\\' | b'/')
}

/// 校验并拆解工作区相对路径分量：拒绝空串、NUL、绝对路径、盘符 / 流冒号与 `..` 逃逸。
fn parse_validated_relative_segments(raw: &str) -> Result<Vec<&str>, WindowsFsError> {
    if raw.is_empty() {
        return Err(WindowsFsError::EmptyPath);
    }

    if raw.as_bytes().contains(&0) {
        return Err(WindowsFsError::ContainsNul);
    }

    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(WindowsFsError::AbsoluteOrPrefixedPath);
    }

    let bytes = raw.as_bytes();

    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(WindowsFsError::AbsoluteOrPrefixedPath);
    }

    if raw.contains(':') {
        return Err(WindowsFsError::ContainsColon);
    }

    let mut segments = Vec::new();

    for segment in raw.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }

        if segment == ".." {
            return Err(WindowsFsError::PathTraversal);
        }

        segments.push(segment);
    }

    if segments.is_empty() {
        return Err(WindowsFsError::EmptyPath);
    }

    Ok(segments)
}

/// 清理 UNC 主体（不含前导 `\\`），拒绝 `.`、`..`、`?` 作为服务器名或共享名，并在共享根内消解 `.` / `..`。
fn clean_unc_body(body: &str) -> Option<String> {
    let mut iter = body.split(['/', '\\']).filter(|seg| !seg.is_empty());
    let server = iter.next()?;
    let share = iter.next()?;

    if matches!(server, "." | ".." | "?") || matches!(share, "." | ".." | "?") {
        return None;
    }

    let mut stack: Vec<&str> = Vec::new();

    for segment in iter {
        match segment {
            "." => continue,

            ".." => {
                stack.pop();
            }

            other => stack.push(other),
        }
    }

    let mut out = String::with_capacity(body.len() + 2);
    out.push_str(r"\\");
    out.push_str(server);
    out.push('\\');
    out.push_str(share);

    for segment in stack {
        out.push('\\');
        out.push_str(segment);
    }

    Some(out)
}

/// 清理带根盘符路径（`C:\...` 或 `c:/...`），统一大写盘符与反斜杠并在盘符根内消解 `.` / `..`。
fn clean_drive_absolute_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();

    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'/' | b'\\')
    {
        return None;
    }

    let drive = bytes[0].to_ascii_uppercase() as char;
    let stack = fold_rooted_segments(&raw[3..]);

    let mut out = String::with_capacity(raw.len() + 1);
    out.push(drive);
    out.push_str(r":\");

    for (index, segment) in stack.iter().enumerate() {
        if index > 0 {
            out.push('\\');
        }

        out.push_str(segment);
    }

    Some(out)
}

/// 在绝对根边界内对斜杠分隔的尾部段执行词法 `.` 与 `..` 消解。
fn fold_rooted_segments(tail: &str) -> Vec<&str> {
    let mut stack = Vec::new();

    for segment in tail.split(['/', '\\']).filter(|seg| !seg.is_empty()) {
        match segment {
            "." => continue,

            ".." => {
                stack.pop();
            }

            other => stack.push(other),
        }
    }

    stack
}

/// 判断字符串是否表现出典型的 Windows 路径样式（盘符、UNC、含反斜杠或当前运行于 Windows）。
fn is_windows_style_path_str(path: &str) -> bool {
    if cfg!(windows) {
        return true;
    }

    let bytes = path.as_bytes();
    let has_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';

    has_drive || path.contains('\\') || path.starts_with("//")
}

/// 判断路径是否已具备 Win32 逐字（`\\?\`）或设备命名空间（`\\.\`）前缀（含正反斜杠变体）。
fn has_windows_verbatim_or_device_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();

    bytes.len() >= 4
        && matches!(bytes[0], b'\\' | b'/')
        && matches!(bytes[1], b'\\' | b'/')
        && matches!(bytes[2], b'?' | b'.')
        && matches!(bytes[3], b'\\' | b'/')
}

/// 规整 Windows 根目录末尾多余分隔符，保留盘符根 `C:\`、卷 GUID 根与 UNC 共享根结构。
fn trim_non_root_trailing_windows_separators(root: &str) -> String {
    if has_windows_verbatim_or_device_prefix(root) {
        let converted = to_extended_length_path_with_threshold(Path::new(root), 0);
        let mut trimmed = converted.to_string_lossy().into_owned();

        // 保留形如 `\\?\C:\`（长度 7）的盘符根与 `\\?\Volume{...}\` 的卷根反斜杠。
        let is_volume_root = matches!(
            strip_verbatim_prefixes_str(&trimmed),
            StrippedVerbatim::VolumeGuid {
                tail: r"\" | "",
                ..
            }
        );

        if is_volume_root {
            return trimmed;
        }

        while trimmed.ends_with(['\\', '/']) && trimmed.len() > 7 {
            trimmed.pop();
        }

        return trimmed;
    }

    normalize_windows_path(root)
}
