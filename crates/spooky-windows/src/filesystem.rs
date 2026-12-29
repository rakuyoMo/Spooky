//! Windows 盘符 / UNC 路径语义、长路径、符号链接权限退化与文件锁冲突处理辅助。

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

pub use spooky_core::engine::wire::{normalize_windows_path, windows_path_equivalence_key};
use spooky_core::files::strip_windows_verbatim_prefix;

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
/// 规范化分隔符与点分量并附加 `\\?\` 或 `\\?\UNC\` 逐字长路径前缀，供底层长路径文件读写使用。
pub fn to_extended_length_path(path: &Path) -> PathBuf {
    to_extended_length_path_with_threshold(path, WINDOWS_MAX_DIR_PATH)
}

/// 使用自定义 UTF-16 码元长度阈值将绝对 Windows 路径转为 `\\?\` / `\\?\UNC\` 长路径形式。
///
/// 若原始路径已超阈值但词法清理 `.` / `..` 后低于阈值，则返回清理后的常规绝对路径而非未清理的超长原串。
pub fn to_extended_length_path_with_threshold(
    path: &Path,
    threshold_utf16_units: usize,
) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };

    // 已经具备逐字前缀或 Win32 设备命名空间前缀（含 `/` 与 `\` 变体）的路径直接保留，绝不重复叠加前缀。
    if has_windows_verbatim_or_device_prefix(raw) {
        return path.to_path_buf();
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

/// 剥离 Windows 逐字长路径前缀（`\\?\UNC\` → `\\`，`\\?\` → 常规路径）。
pub fn strip_extended_length_prefix(path: &Path) -> PathBuf {
    strip_windows_verbatim_prefix(path)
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

/// 统一校验并拆解工作区相对路径分量：拒绝空串、NUL、绝对路径、盘符 / 流冒号与 `..` 逃逸。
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

/// 规整 Windows 根目录末尾多余分隔符，保留盘符根 `C:\`、逐字前缀与 UNC 共享根结构。
fn trim_non_root_trailing_windows_separators(root: &str) -> String {
    if has_windows_verbatim_or_device_prefix(root) {
        let mut trimmed = root.to_owned();

        // 保留形如 `\\?\C:\`（长度 7）的盘符根反斜杠，仅剥离更深层路径的末尾分隔符。
        while trimmed.ends_with(['\\', '/']) && trimmed.len() > 7 {
            trimmed.pop();
        }

        return trimmed;
    }

    normalize_windows_path(root)
}

/// 对绝对 Windows 盘符或 UNC 路径执行分隔符统一与 `.` / `..` 词法消解，供逐字长路径与 Shell 解析共享。
pub(crate) fn clean_absolute_windows_path_for_verbatim(raw: &str) -> Option<(String, bool)> {
    if has_windows_verbatim_or_device_prefix(raw) {
        return None;
    }

    let is_slash_unc = raw.starts_with("//")
        && raw
            .as_bytes()
            .get(2)
            .is_some_and(|byte| !matches!(byte, b'/' | b'\\'));

    if raw.starts_with(r"\\") || is_slash_unc {
        let mut iter = raw[2..].split(['/', '\\']).filter(|seg| !seg.is_empty());
        let server = iter.next()?;
        let share = iter.next()?;

        // 拒绝将 `.`、`..` 或 `?` 当作 UNC 服务器名或共享名，防止伪造路径误入 UNC 分支。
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

        let mut out = String::with_capacity(raw.len() + 2);
        out.push_str(r"\\");
        out.push_str(server);
        out.push('\\');
        out.push_str(share);

        for segment in stack {
            out.push('\\');
            out.push_str(segment);
        }

        return Some((out, true));
    }

    let bytes = raw.as_bytes();

    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        let drive = bytes[0].to_ascii_uppercase() as char;
        let mut stack: Vec<&str> = Vec::new();

        for segment in raw[3..].split(['/', '\\']).filter(|seg| !seg.is_empty()) {
            match segment {
                "." => continue,
                ".." => {
                    stack.pop();
                }
                other => stack.push(other),
            }
        }

        let mut out = String::with_capacity(raw.len() + 1);
        out.push(drive);
        out.push_str(r":\");

        for (index, segment) in stack.iter().enumerate() {
            if index > 0 {
                out.push('\\');
            }

            out.push_str(segment);
        }

        return Some((out, false));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_path_normalization_and_equivalence_cover_drive_unc_and_verbatim() {
        // 盘符路径正反斜杠、末尾分隔符与盘符根保留。
        assert_eq!(normalize_windows_path("c:/foo/bar/"), r"C:\foo\bar");
        assert_eq!(normalize_windows_path(r"C:\Foo\Bar"), r"C:\Foo\Bar");
        assert_eq!(normalize_windows_path("c:/"), r"C:\");
        assert_eq!(normalize_windows_path(r"C:\\\"), r"C:\");
        assert_eq!(normalize_windows_path(r"\\?\C:\Foo\Bar\"), r"C:\Foo\Bar");
        assert_eq!(normalize_windows_path(r"\\?\c:\"), r"C:\");

        assert_eq!(
            windows_path_equivalence_key("c:/foo/bar/"),
            windows_path_equivalence_key(r"C:\Foo\Bar")
        );
        assert_eq!(
            windows_path_equivalence_key("c:/"),
            windows_path_equivalence_key(r"\\?\C:\")
        );

        // UNC 路径、共享根保留与 `\\?\UNC\` 逐字前缀剥离。
        assert_eq!(
            normalize_windows_path(r"\\Server\Share\Dir\"),
            r"\\Server\Share\Dir"
        );
        assert_eq!(
            normalize_windows_path("//server/share/dir"),
            r"\\server\share\dir"
        );
        assert_eq!(
            normalize_windows_path(r"\\?\UNC\Server\Share\"),
            r"\\Server\Share"
        );
        assert_eq!(
            windows_path_equivalence_key(r"\\Server\Share\Dir\"),
            windows_path_equivalence_key("//server/share/dir")
        );
        assert_eq!(
            windows_path_equivalence_key(r"\\?\UNC\SERVER\share\dir/"),
            windows_path_equivalence_key(r"\\server\Share\DIR")
        );
        assert_eq!(
            windows_path_equivalence_key(r"\\Server\Share\"),
            r"\\server\share"
        );

        // Unicode NFC 与大小写折叠等价。
        assert_eq!(
            windows_path_equivalence_key(r"C:\Users\Café\Repo\"),
            windows_path_equivalence_key("c:/users/CAFE\u{0301}/repo")
        );
    }

    #[test]
    fn git_and_windows_relative_path_round_trip_and_reject_unsafe_inputs() {
        let converted =
            git_path_to_windows_relative("src/engine/wire.rs").expect("valid git path converts");
        assert_eq!(converted, PathBuf::from(r"src\engine\wire.rs"));

        let back = windows_relative_to_git_path(&converted).expect("round-trip succeeds");
        assert_eq!(back, "src/engine/wire.rs");

        // 冗余分隔符与单点分量会被规范清理。
        assert_eq!(
            git_path_to_windows_relative("src//./dir/file.txt").unwrap(),
            PathBuf::from(r"src\dir\file.txt")
        );
        assert_eq!(
            windows_relative_to_git_path(Path::new(r"src\\dir\.\file.txt")).unwrap(),
            "src/dir/file.txt"
        );

        // 拒绝空串、NUL、绝对路径、盘符、UNC、NTFS 流冒号与 `..` 逃逸。
        assert_eq!(
            git_path_to_windows_relative(""),
            Err(WindowsFsError::EmptyPath)
        );
        assert_eq!(
            git_path_to_windows_relative("./."),
            Err(WindowsFsError::EmptyPath)
        );
        assert_eq!(
            git_path_to_windows_relative("a\0b"),
            Err(WindowsFsError::ContainsNul)
        );
        assert_eq!(
            git_path_to_windows_relative("/etc/passwd"),
            Err(WindowsFsError::AbsoluteOrPrefixedPath)
        );
        assert_eq!(
            git_path_to_windows_relative(r"\Windows\System32"),
            Err(WindowsFsError::AbsoluteOrPrefixedPath)
        );
        assert_eq!(
            git_path_to_windows_relative("C:/work/file.txt"),
            Err(WindowsFsError::AbsoluteOrPrefixedPath)
        );
        assert_eq!(
            git_path_to_windows_relative(r"\\server\share\file.txt"),
            Err(WindowsFsError::AbsoluteOrPrefixedPath)
        );
        assert_eq!(
            git_path_to_windows_relative("file.txt:Zone.Identifier"),
            Err(WindowsFsError::ContainsColon)
        );
        assert_eq!(
            git_path_to_windows_relative("../secret.txt"),
            Err(WindowsFsError::PathTraversal)
        );
        assert_eq!(
            git_path_to_windows_relative(r"a\..\secret.txt"),
            Err(WindowsFsError::PathTraversal)
        );

        assert_eq!(
            windows_relative_to_git_path(Path::new(r"C:\work\a.rs")),
            Err(WindowsFsError::AbsoluteOrPrefixedPath)
        );
        assert_eq!(
            windows_relative_to_git_path(Path::new(r"\\server\share\a.rs")),
            Err(WindowsFsError::AbsoluteOrPrefixedPath)
        );
        assert_eq!(
            windows_relative_to_git_path(Path::new("/abs/path")),
            Err(WindowsFsError::AbsoluteOrPrefixedPath)
        );
        assert_eq!(
            windows_relative_to_git_path(Path::new(r"dir\..\escape")),
            Err(WindowsFsError::PathTraversal)
        );
    }

    #[test]
    fn join_worktree_and_extended_length_path_handle_drive_and_unc_boundaries() {
        assert_eq!(
            join_worktree_windows_path(Path::new(r"C:\Work\Repo"), "src/main.rs").unwrap(),
            PathBuf::from(r"C:\Work\Repo\src\main.rs")
        );
        assert_eq!(
            join_worktree_windows_path(Path::new("c:/"), "README.md").unwrap(),
            PathBuf::from(r"C:\README.md")
        );
        assert_eq!(
            join_worktree_windows_path(Path::new(r"\\server\share\repo\"), "docs/a.md").unwrap(),
            PathBuf::from(r"\\server\share\repo\docs\a.md")
        );

        // 未超过目录安全阈值（248 UTF-16 码元）时保持原路径不变。
        let short_drive = Path::new(r"C:\Work\Repo\src\lib.rs");
        assert_eq!(to_extended_length_path(short_drive), short_drive);

        // 248–259 码元区间（超出 `CreateDirectoryW` 248 上限但低于 260）同样自动附加 `\\?\` 前缀。
        let dir_boundary_len = format!(r"C:\{}", "a".repeat(245));
        assert_eq!(dir_boundary_len.encode_utf16().count(), 248);
        assert_eq!(
            to_extended_length_path(Path::new(&dir_boundary_len)),
            PathBuf::from(format!(r"\\?\{dir_boundary_len}"))
        );

        let below_dir_boundary = format!(r"C:\{}", "a".repeat(244));
        assert_eq!(below_dir_boundary.encode_utf16().count(), 247);
        assert_eq!(
            to_extended_length_path(Path::new(&below_dir_boundary)),
            PathBuf::from(&below_dir_boundary)
        );

        // 原始路径超 248 码元但词法清理 `.` / `..` 后低于阈值时，返回清理后的常规短路径而非超长原串。
        let collapsible_padding = vec!["drop/.."; 40].join("/");
        let collapsible_path = PathBuf::from(format!("c:/work/{collapsible_padding}/file.txt"));
        assert!(collapsible_path.to_string_lossy().encode_utf16().count() >= WINDOWS_MAX_DIR_PATH);
        assert_eq!(
            to_extended_length_path(&collapsible_path),
            PathBuf::from(r"C:\work\file.txt")
        );

        // 超过阈值的盘符路径自动转为 `\\?\C:\...` 且清理 `/` 与 `..`。
        let deep_segments = vec!["segment_0123456789"; 20].join("/");
        let long_drive = PathBuf::from(format!("c:/work/./drop/../{deep_segments}/file.txt"));
        let extended_drive = to_extended_length_path(&long_drive);
        let extended_str = extended_drive.to_string_lossy();
        assert!(extended_str.starts_with(r"\\?\C:\work\segment_0123456789\"));
        assert!(!extended_str.contains('/'));
        assert!(!extended_str.contains(".."));
        assert!(!extended_str.contains("drop"));

        // 超过阈值的 UNC 路径自动转为 `\\?\UNC\server\share\...`。
        let long_unc = PathBuf::from(format!("//filesrv/share/{deep_segments}/file.txt"));
        let extended_unc = to_extended_length_path(&long_unc);
        assert!(
            extended_unc
                .to_string_lossy()
                .starts_with(r"\\?\UNC\filesrv\share\segment_0123456789\")
        );

        // 已带 `\\?\`、`//?/`、`\\?/`、`//./`、`\\./` 逐字或设备前缀的路径均原样保留，绝不拼出 `\\?\UNC\?\...`。
        for prefixed in [
            extended_drive.to_string_lossy().into_owned(),
            format!("//?/C:/{deep_segments}/file.txt"),
            format!(r"\\?/C:\{deep_segments}\file.txt"),
            format!("//./C:/{deep_segments}/file.txt"),
            format!(r"\\./pipe/{deep_segments}"),
        ] {
            let input = PathBuf::from(&prefixed);
            assert_eq!(
                to_extended_length_path(&input),
                input,
                "prefixed path must remain unchanged: {prefixed}"
            );
        }

        // UNC 服务器名或共享名为 `.`、`..`、`?` 时拒绝误转。
        for bad_unc in [
            format!(r"\\.\share\{deep_segments}\file.txt"),
            format!(r"\\..\share\{deep_segments}\file.txt"),
            format!(r"\\?\share\{deep_segments}\file.txt"),
            format!("//server/../{deep_segments}/file.txt"),
            format!("//server/./{deep_segments}/file.txt"),
            format!("//server/?/{deep_segments}/file.txt"),
        ] {
            let input = PathBuf::from(&bad_unc);
            assert_eq!(
                to_extended_length_path(&input),
                input,
                "invalid UNC server/share must not be rewritten: {bad_unc}"
            );
        }

        // 相对路径原样保留。
        let long_relative = PathBuf::from(format!("{deep_segments}/file.txt"));
        assert_eq!(to_extended_length_path(&long_relative), long_relative);

        // 剥离逐字前缀恢复常规路径。
        assert_eq!(
            strip_extended_length_prefix(Path::new(r"\\?\UNC\filesrv\share\repo")),
            PathBuf::from(r"\\filesrv\share\repo")
        );
        assert_eq!(
            strip_extended_length_prefix(Path::new(r"\\?\C:\Work\Repo")),
            PathBuf::from(r"C:\Work\Repo")
        );
    }

    #[test]
    fn windows_io_error_classification_and_symlink_privilege_diagnostic() {
        let sharing = io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION);
        let lock = io::Error::from_raw_os_error(ERROR_LOCK_VIOLATION);
        let denied = io::Error::from_raw_os_error(ERROR_ACCESS_DENIED);
        let symlink = io::Error::from_raw_os_error(ERROR_PRIVILEGE_NOT_HELD);
        let too_long = io::Error::from_raw_os_error(ERROR_FILENAME_EXCED_RANGE);
        let custom = io::Error::other("other error");

        assert_eq!(
            classify_windows_io_error(&sharing),
            WindowsIoErrorKind::SharingViolation
        );
        assert_eq!(
            classify_windows_io_error(&lock),
            WindowsIoErrorKind::LockViolation
        );
        assert_eq!(
            classify_windows_io_error(&denied),
            WindowsIoErrorKind::AccessDenied
        );
        assert_eq!(
            classify_windows_io_error(&symlink),
            WindowsIoErrorKind::SymlinkPrivilegeNotHeld
        );
        assert_eq!(
            classify_windows_io_error(&too_long),
            WindowsIoErrorKind::PathTooLong
        );
        assert_eq!(
            classify_windows_io_error(&custom),
            WindowsIoErrorKind::Other
        );

        assert!(is_sharing_or_lock_violation(&sharing));
        assert!(is_sharing_or_lock_violation(&lock));
        assert!(!is_sharing_or_lock_violation(&denied));

        assert!(is_file_in_use_error(&sharing));
        assert!(is_file_in_use_error(&lock));
        assert!(is_file_in_use_error(&denied));
        assert!(!is_file_in_use_error(&symlink));

        assert!(is_symlink_privilege_error(&symlink));
        assert!(!is_symlink_privilege_error(&denied));

        let diagnostic = symlink_privilege_diagnostic(&symlink).expect("expected diagnostic");
        assert_eq!(diagnostic.os_error_code, ERROR_PRIVILEGE_NOT_HELD);
        assert!(diagnostic.remediation.contains("Developer Mode"));
        assert!(diagnostic.remediation.contains("core.symlinks=false"));
        assert!(symlink_privilege_diagnostic(&sharing).is_none());
    }

    #[test]
    fn windows_reserved_device_names_and_illegal_file_name_validation() {
        for reserved in [
            "CON",
            "con",
            "PRN",
            "AUX",
            "NUL",
            "COM1",
            "com9",
            "LPT1",
            "lpt9",
            "con.txt",
            "NUL.tar.gz",
            "COM3 .log",
        ] {
            assert!(
                is_reserved_windows_device_name(reserved),
                "expected reserved device name: {reserved}"
            );
            assert_eq!(
                validate_windows_file_name(reserved),
                Err(WindowsFileNameIssue::ReservedDeviceName),
                "expected validation failure for: {reserved}"
            );
        }

        // 合法相近名称不得误报为保留设备名。
        for allowed in [
            "COM0",
            "LPT0",
            "COM10",
            "LPT10",
            "CONSOLE",
            "AUXILIARY",
            "NULL",
            "icon.png",
            "README.md",
            "中文文件.txt",
        ] {
            assert!(
                !is_reserved_windows_device_name(allowed),
                "unexpected reserved match: {allowed}"
            );
            assert_eq!(
                validate_windows_file_name(allowed),
                Ok(()),
                "expected valid file name: {allowed}"
            );
        }

        // 禁用字符、控制字符与末尾空格 / 点号校验。
        for forbidden in ['<', '>', ':', '"', '|', '?', '*'] {
            let name = format!("bad{forbidden}name.txt");
            assert_eq!(
                validate_windows_file_name(&name),
                Err(WindowsFileNameIssue::ForbiddenCharacter(forbidden))
            );
        }

        assert_eq!(
            validate_windows_file_name("trailing "),
            Err(WindowsFileNameIssue::TrailingSpaceOrDot)
        );
        assert_eq!(
            validate_windows_file_name("trailing."),
            Err(WindowsFileNameIssue::TrailingSpaceOrDot)
        );
        assert_eq!(
            validate_windows_file_name("line\x07bell"),
            Err(WindowsFileNameIssue::ControlCharacter)
        );

        assert_eq!(
            validate_windows_relative_path("src/aux.rs"),
            Err(WindowsFsError::InvalidWindowsFileName {
                segment: "aux.rs".to_owned(),
                reason: WindowsFileNameIssue::ReservedDeviceName,
            })
        );
        assert_eq!(validate_windows_relative_path("src/normal/file.rs"), Ok(()));
    }
}
