//! Windows 盘符 / UNC / 卷 GUID 路径语义、长路径、符号链接权限退化与文件锁冲突处理薄重导出。
//!
//! 跨平台核心实现位于 `spooky_core::files::windows_path`，本模块保持 `spooky_windows::filesystem` 公开契约兼容。

pub use spooky_core::engine::wire::{normalize_windows_path, windows_path_equivalence_key};
pub use spooky_core::files::windows_path::{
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

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::{Path, PathBuf};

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

        // 对齐 NTFS 语义：同规范形式下忽略大小写，但 NFC 与 NFD 不折叠合并。
        assert_eq!(
            windows_path_equivalence_key(r"C:\Users\Café\Repo\"),
            windows_path_equivalence_key("c:/users/CAFÉ/repo")
        );
        assert_eq!(
            windows_path_equivalence_key("C:\\Users\\Cafe\u{0301}\\Repo\\"),
            windows_path_equivalence_key("c:/users/CAFE\u{0301}/repo")
        );
        assert_ne!(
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
        assert_eq!(
            join_worktree_windows_path(
                Path::new(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"),
                "src/lib.rs"
            )
            .unwrap(),
            PathBuf::from(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\src\lib.rs")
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

        // 已规范的逐字路径保持不变；含 `/` 变体的逐字或设备路径转为合法反斜杠形态且绝不拼出 `\\?\UNC\?\...`。
        assert_eq!(to_extended_length_path(&extended_drive), extended_drive);

        let deep_backslash = vec!["segment_0123456789"; 20].join(r"\");
        assert_eq!(
            to_extended_length_path(Path::new(&format!("//?/C:/{deep_segments}/file.txt"))),
            PathBuf::from(format!(r"\\?\C:\{deep_backslash}\file.txt"))
        );
        assert_eq!(
            to_extended_length_path(Path::new(&format!(r"\\?/C:\{deep_backslash}\file.txt"))),
            PathBuf::from(format!(r"\\?\C:\{deep_backslash}\file.txt"))
        );
        assert_eq!(
            to_extended_length_path(Path::new(&format!("//./C:/{deep_segments}/file.txt"))),
            PathBuf::from(format!(r"\\.\C:\{deep_backslash}\file.txt"))
        );
        assert_eq!(
            to_extended_length_path(Path::new(&format!(r"\\./pipe/{deep_segments}"))),
            PathBuf::from(format!(r"\\.\pipe\{deep_backslash}"))
        );

        // UNC 服务器名或共享名为 `.`、`..`、`?` 时拒绝误转。
        for bad_unc in [
            format!(r"\\.\share\{deep_backslash}\file.txt"),
            format!(r"\\..\share\{deep_backslash}\file.txt"),
            format!(r"\\?\share\{deep_backslash}\file.txt"),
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

    #[test]
    fn extended_length_path_normalizes_existing_verbatim_volume_and_device_paths() {
        let cases = [
            (r"\\?\C:/foo/../bar", r"\\?\C:\bar"),
            (r"//?/unc/server/share/a/../b", r"\\?\UNC\server\share\b"),
            (
                r"//?/volume{12345678-1234-1234-1234-123456789abc}/a/../b",
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\b",
            ),
            (
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\a\..\",
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\",
            ),
            (r"\\?\//?/C:/foo/./bar/../baz", r"\\?\C:\foo\baz"),
            (r"//./C:/foo/../bar", r"\\.\C:\bar"),
            (r"\\./pipe/openssh-ssh-agent", r"\\.\pipe\openssh-ssh-agent"),
        ];

        for (raw, expected) in cases {
            let converted = to_extended_length_path(Path::new(raw));
            assert_eq!(converted, PathBuf::from(expected), "input: {raw}");
            assert_eq!(
                to_extended_length_path(&converted),
                converted,
                "must be idempotent for: {raw}"
            );
        }
    }
}
