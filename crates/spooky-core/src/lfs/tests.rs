//! `lfs` 模块跨平台单元测试（指针与版本纯解析 + 能力缺失与过滤器错误 + 真实 `git-lfs` 集成测试）。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::configuration::{ConfigurationError, parse_lfs_patterns};
use crate::files::strip_windows_verbatim_prefix;
use crate::git::test_support::{TempGitRepo, build_isolated_git_environment};
use crate::git::{
    GitCommandResult, GitError, GitErrorKind, GitExecutionError, GitOperationEvent,
    GitOperationSink, GitOutputEvent, GitRunner, LocalGitSettings, classify_git_error,
};
use crate::process::ProcessTerminationStatus;
use crate::process::platform::{prepend_to_path, resolve_executable};
use crate::runtime::CancelToken;

use super::{
    DiffLfsPointers, LFS_MAX_BYTE_COUNT, LFS_VERSION_LINE, LfsPointer, LfsServiceError, LfsStatus,
    fetch, first_line, install, is_enabled, is_installed_locally, is_supported_version,
    is_valid_lfs_oid, parse_diff_lfs_pointers, parse_lfs_pointer, parse_lfs_pointer_lines, pull,
    push, status, track, track_files, undo_install, untrack, update,
};

/// 收集命令实时标准输出与标准错误文本的测试接收端。
#[derive(Default)]
struct RecordingOutputSink {
    /// 已收到的输出字节流。
    bytes: Mutex<Vec<u8>>,
}

impl RecordingOutputSink {
    /// 读取已收集到的 UTF-8 文本快照。
    fn text(&self) -> String {
        let guard = self.bytes.lock().expect("output sink lock");
        String::from_utf8_lossy(&guard).into_owned()
    }
}

impl GitOperationSink for RecordingOutputSink {
    fn on_event(&self, event: GitOperationEvent) {
        if let GitOperationEvent::Output(
            GitOutputEvent::Stdout(chunk) | GitOutputEvent::Stderr(chunk),
        ) = event
        {
            self.bytes
                .lock()
                .expect("output sink lock")
                .extend_from_slice(&chunk);
        }
    }
}

/// 跨平台查找真实 `git-lfs`（Windows 为 `git-lfs.exe`）所在目录。
fn find_git_lfs_dir() -> Option<PathBuf> {
    let search_path = std::env::var("PATH").ok();
    let pathext = std::env::var("PATHEXT").ok();

    if let Some(found) = resolve_executable("git-lfs", search_path.as_deref(), pathext.as_deref()) {
        return found.parent().map(strip_windows_verbatim_prefix);
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(found) =
            resolve_executable("git-lfs", Some("/opt/homebrew/bin:/usr/local/bin"), None)
        {
            return found.parent().map(strip_windows_verbatim_prefix);
        }
    }

    None
}

/// 构造不带 `git-lfs` 或仅带模拟旧版 `git-lfs` 的隔离 `GitRunner`。
fn runner_with_fake_lfs_env(
    repo: &TempGitRepo,
    bin_dir: &Path,
    intercept_add_as_missing_lfs: bool,
) -> GitRunner {
    #[cfg(unix)]
    {
        let system_git = Path::new("/usr/bin/git");
        let system_lfs = Path::new("/usr/bin/git-lfs");

        // macOS `/usr/bin/git` 同目录不含 `git-lfs`，可直接通过隔离 `PATH` 真实运行 Git。
        if system_git.exists() && !system_lfs.exists() && !intercept_add_as_missing_lfs {
            let search_path = format!("{}:/usr/bin:/bin", bin_dir.display());
            let home_dir = repo.path().parent().expect("repo root").join("home");
            let mut env = build_isolated_git_environment(&home_dir);

            for entry in &mut env.overrides {
                if entry.key == "PATH" {
                    entry.value = Some(search_path.clone());
                }
            }

            return GitRunner::new_local(repo.path_str(), Arc::clone(repo.runtime()))
                .with_base_environment(env)
                .with_fixed_settings(LocalGitSettings {
                    git_executable: "/usr/bin/git".to_owned(),
                    environment_variables: vec![("PATH".to_owned(), search_path)],
                    ..LocalGitSettings::default()
                });
        }

        if system_git.exists() && !system_lfs.exists() && intercept_add_as_missing_lfs {
            let search_path = "/usr/bin:/bin".to_owned();
            let home_dir = repo.path().parent().expect("repo root").join("home");
            let mut env = build_isolated_git_environment(&home_dir);

            for entry in &mut env.overrides {
                if entry.key == "PATH" {
                    entry.value = Some(search_path.clone());
                }
            }

            return GitRunner::new_local(repo.path_str(), Arc::clone(repo.runtime()))
                .with_base_environment(env)
                .with_fixed_settings(LocalGitSettings {
                    git_executable: "/usr/bin/git".to_owned(),
                    environment_variables: vec![("PATH".to_owned(), search_path)],
                    ..LocalGitSettings::default()
                });
        }

        // 若系统 `/usr/bin/git` 不可用或同目录自带 `git-lfs`，改用隔离目录中的包装脚本。
        use std::os::unix::fs::PermissionsExt;

        let wrapper_path = bin_dir.join("git");
        let real_git = repo.git_executable().replace('\'', "'\\''");
        let add_branch = if intercept_add_as_missing_lfs {
            "    if [ \"$arg\" = \"add\" ]; then\n        printf 'git-lfs: command not found\\n' >&2\n        exit 128\n    fi\n"
        } else {
            ""
        };

        let script = format!(
            "#!/bin/sh\n\
             for arg in \"$@\"; do\n\
                 if [ \"$arg\" = \"lfs\" ]; then\n\
                     if [ -x \"$(dirname \"$0\")/git-lfs\" ]; then\n\
                         exec \"$(dirname \"$0\")/git-lfs\" \"$@\"\n\
                     fi\n\
                     printf \"git: 'lfs' is not a git command. See 'git --help'.\\n\" >&2\n\
                     exit 1\n\
                 fi\n\
             {add_branch}\
             done\n\
             exec '{real_git}' \"$@\"\n"
        );

        std::fs::write(&wrapper_path, script.as_bytes()).expect("写入 Unix git 包装脚本失败");
        std::fs::set_permissions(&wrapper_path, std::fs::Permissions::from_mode(0o755))
            .expect("设置 Unix git 包装脚本权限失败");

        GitRunner::new_local(repo.path_str(), Arc::clone(repo.runtime()))
            .with_base_environment(build_isolated_git_environment(
                &repo.path().parent().expect("repo root").join("home"),
            ))
            .with_fixed_settings(LocalGitSettings {
                git_executable: wrapper_path.to_string_lossy().into_owned(),
                ..LocalGitSettings::default()
            })
    }

    #[cfg(windows)]
    {
        // Git for Windows 自带 `git-lfs.exe`，通过包装 `git.cmd` 严格隔离 LFS 与过滤器行为。
        let wrapper_path = bin_dir.join("git.cmd");
        let real_git = repo.git_executable();
        let add_branch = if intercept_add_as_missing_lfs {
            "echo %* | findstr /r /c:\" add \" >nul\r\n\
             if not errorlevel 1 (\r\n\
                 echo git-lfs: command not found 1>&2\r\n\
                 exit /b 128\r\n\
             )\r\n"
        } else {
            ""
        };

        let script = format!(
            "@echo off\r\n\
             echo %* | findstr /r /c:\" lfs \" /c:\" lfs$\" >nul\r\n\
             if not errorlevel 1 (\r\n\
                 if exist \"%~dp0git-lfs.cmd\" (\r\n\
                     call \"%~dp0git-lfs.cmd\"\r\n\
                     exit /b %errorlevel%\r\n\
                 )\r\n\
                 echo git: 'lfs' is not a git command. See 'git --help'. 1>&2\r\n\
                 exit /b 1\r\n\
             )\r\n\
             {add_branch}\
             \"{real_git}\" %*\r\n"
        );

        std::fs::write(&wrapper_path, script.as_bytes()).expect("写入 Windows git.cmd 包装失败");

        GitRunner::new_local(repo.path_str(), Arc::clone(repo.runtime()))
            .with_base_environment(build_isolated_git_environment(
                &repo.path().parent().expect("repo root").join("home"),
            ))
            .with_fixed_settings(LocalGitSettings {
                git_executable: wrapper_path.to_string_lossy().into_owned(),
                ..LocalGitSettings::default()
            })
    }
}

/// 写出伪造旧版 `git-lfs`（`2.8.0`）的可执行脚本，兼容 Unix 与 Windows。
fn write_outdated_git_lfs(bin_dir: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let version = "git-lfs/2.8.0 (GitHub; darwin arm64; go 1.12.7)";
        let program = bin_dir.join("git-lfs");
        let script = format!("#!/bin/sh\necho '{version}'\n");

        std::fs::write(&program, script.as_bytes()).expect("写入旧版 git-lfs 脚本失败");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))
            .expect("设置 git-lfs 权限失败");

        version.to_owned()
    }

    #[cfg(windows)]
    {
        let version = "git-lfs/2.8.0 (GitHub; windows amd64; go 1.12.7)";
        let program = bin_dir.join("git-lfs.cmd");
        let script = format!("@echo {version}\r\n");

        std::fs::write(&program, script.as_bytes()).expect("写入旧版 git-lfs.cmd 失败");

        version.to_owned()
    }
}

/// 构造注入真实 `git-lfs` 所在目录 `PATH` 的隔离 `GitRunner`。
fn runner_with_real_lfs(repo: &TempGitRepo, path: &Path, lfs_dir: &Path) -> GitRunner {
    let existing_path = std::env::var("PATH").ok();
    let updated_path = prepend_to_path(existing_path.as_deref(), &lfs_dir.to_string_lossy());

    repo.runner_at(path).with_fixed_settings(LocalGitSettings {
        git_executable: repo.git_executable().to_owned(),
        environment_variables: vec![("PATH".to_owned(), updated_path)],
        ..LocalGitSettings::default()
    })
}

/// 递归统计目录下的普通文件数；目录不存在时返回 `0`。
fn count_regular_files(dir: &Path) -> usize {
    if !dir.exists() {
        return 0;
    }

    let mut total = 0usize;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };

    for entry in entries.flatten() {
        let entry_path = entry.path();

        if entry_path.is_dir() {
            total += count_regular_files(&entry_path);
        } else if entry_path.is_file() {
            total += 1;
        }
    }

    total
}

// MARK: - Pure Parsing Unit Tests

#[test]
fn pointer_construction_relative_path_and_validation_matrix() {
    let oid = "12c41c47b51f8ce16f93c1320343d1bcc18c346be1c2dc0b6da924da2b313906";
    let pointer = LfsPointer::new(oid.to_owned(), 180_794).expect("合法指针应构造成功");

    assert_eq!(pointer.oid, oid);
    assert_eq!(pointer.size, 180_794);
    assert_eq!(pointer.object_relative_path(), format!("12/c4/{oid}"));

    assert!(is_valid_lfs_oid(oid));
    assert!(!is_valid_lfs_oid(&oid.to_uppercase()));
    assert!(!is_valid_lfs_oid("abcd"));
    assert_eq!(LfsPointer::new(oid.to_uppercase(), 1), None);
    assert_eq!(LfsPointer::new("abc".to_owned(), 1), None);
    assert_eq!(LfsPointer::new(oid.to_owned(), (i64::MAX as u64) + 1), None);
    assert!(LfsPointer::new(oid.to_owned(), i64::MAX as u64).is_some());

    // 标准 LF 指针解析。
    let standard = format!("{LFS_VERSION_LINE}\noid sha256:{oid}\nsize 180794\n");
    assert_eq!(parse_lfs_pointer(standard.as_bytes()), Some(pointer));

    // 兼容 CRLF 行尾、扩展字段与 0 字节对象。
    let extended = format!("{LFS_VERSION_LINE}\r\next-0-foo bar\r\noid sha256:{oid}\r\nsize 0\r\n");
    assert_eq!(
        parse_lfs_pointer(extended.as_bytes()),
        Some(LfsPointer {
            oid: oid.to_owned(),
            size: 0,
        })
    );

    // 恰好 1024 字节应合法，超过 1024 字节应拒绝。
    let prefix = format!("{LFS_VERSION_LINE}\noid sha256:{oid}\nsize 10\next-0-pad ");
    let exact_len_val = "a".repeat(LFS_MAX_BYTE_COUNT - prefix.len() - 1);
    let exact_1024 = format!("{prefix}{exact_len_val}\n");
    assert_eq!(exact_1024.len(), LFS_MAX_BYTE_COUNT);
    assert!(parse_lfs_pointer(exact_1024.as_bytes()).is_some());

    let over_1024 = format!("{prefix}{exact_len_val}x\n");
    assert!(over_1024.len() > LFS_MAX_BYTE_COUNT);
    assert_eq!(parse_lfs_pointer(over_1024.as_bytes()), None);

    // 全量非法指针输入矩阵。
    let over_i64_max = (i64::MAX as u64) + 1;
    let invalid_inputs = [
        String::new(),
        format!("version https://git-lfs.github.com/spec/v2\noid sha256:{oid}\nsize 10\n"),
        format!(
            "{LFS_VERSION_LINE}\noid sha256:{}\nsize 10\n",
            oid.to_uppercase()
        ),
        format!("{LFS_VERSION_LINE}\noid sha256:abcd\nsize 10\n"),
        format!("{LFS_VERSION_LINE}\noid md5:{oid}\nsize 10\n"),
        format!("{LFS_VERSION_LINE}\noid sha256:{oid}\nsize -1\n"),
        format!("{LFS_VERSION_LINE}\noid sha256:{oid}\nsize abc\n"),
        format!("{LFS_VERSION_LINE}\noid sha256:{oid}\nsize {over_i64_max}\n"),
        format!("{LFS_VERSION_LINE}\noid sha256:{oid}\noid sha256:{oid}\nsize 10\n"),
        format!("{LFS_VERSION_LINE}\noid sha256:{oid}\n"),
        format!("{LFS_VERSION_LINE}\noid sha256:{oid}\nsize 10\nextra\n"),
        format!("{LFS_VERSION_LINE}\noid sha256:{oid}\nsize 10\next-0-bad value with space\n"),
        format!("{LFS_VERSION_LINE}\noid sha256:{oid}\nsize 10\nBadKey val\n"),
    ];

    for input in &invalid_inputs {
        assert_eq!(
            parse_lfs_pointer(input.as_bytes()),
            None,
            "非法输入不应解析成功: {input:?}"
        );
    }

    // 含 NUL 字节与非 UTF-8 字节的内容一律拒绝。
    let mut with_nul = standard.as_bytes().to_vec();
    with_nul.push(0);
    assert_eq!(parse_lfs_pointer(&with_nul), None);

    let oid_line = format!("oid sha256:{oid}");
    let invalid_utf8: &[&[u8]] = &[
        LFS_VERSION_LINE.as_bytes(),
        oid_line.as_bytes(),
        b"size \xff",
    ];
    assert_eq!(parse_lfs_pointer_lines(invalid_utf8), None);
    assert_eq!(
        parse_lfs_pointer_lines(&[LFS_VERSION_LINE.as_bytes(), b"size 10"]),
        None
    );
}

#[test]
fn parse_diff_lfs_pointers_handles_add_delete_modify_and_invalid() {
    let old_oid = "8c81ac49183106eefadb2c639a1bed3b93c5b3795f74c35b1af821458e0c809e";
    let new_oid = "77677e89205f2f55d9fc425a95aa6a1dd16321db05f63287f21a1c9840fd2950";

    let added_lines = vec![
        LFS_VERSION_LINE.as_bytes().to_vec(),
        format!("oid sha256:{new_oid}").into_bytes(),
        b"size 95770".to_vec(),
    ];
    let added_prefixes = vec![b'+'; added_lines.len()];

    assert_eq!(
        parse_diff_lfs_pointers(0, 1, &added_prefixes, &added_lines),
        Some(DiffLfsPointers {
            old: None,
            new: Some(LfsPointer {
                oid: new_oid.to_owned(),
                size: 95_770,
            }),
        })
    );

    // 新增文件但旧侧起始行号非 0 时应拒绝。
    assert_eq!(
        parse_diff_lfs_pointers(1, 1, &added_prefixes, &added_lines),
        None
    );

    let deleted_prefixes = vec![b'-'; added_lines.len()];

    assert_eq!(
        parse_diff_lfs_pointers(1, 0, &deleted_prefixes, &added_lines),
        Some(DiffLfsPointers {
            old: Some(LfsPointer {
                oid: new_oid.to_owned(),
                size: 95_770,
            }),
            new: None,
        })
    );
    assert_eq!(
        parse_diff_lfs_pointers(1, 1, &deleted_prefixes, &added_lines),
        None
    );

    let modified_lines = vec![
        LFS_VERSION_LINE.as_bytes().to_vec(),
        format!("oid sha256:{old_oid}").into_bytes(),
        format!("oid sha256:{new_oid}").into_bytes(),
        b"size 97786".to_vec(),
        b"size 95770".to_vec(),
    ];
    let modified_prefixes = vec![b' ', b'-', b'+', b'-', b'+'];

    assert_eq!(
        parse_diff_lfs_pointers(1, 1, &modified_prefixes, &modified_lines),
        Some(DiffLfsPointers {
            old: Some(LfsPointer {
                oid: old_oid.to_owned(),
                size: 97_786,
            }),
            new: Some(LfsPointer {
                oid: new_oid.to_owned(),
                size: 95_770,
            }),
        })
    );

    // 长度不匹配、双侧皆空、非指针文本或起始行号 > 1 均返回 `None`。
    assert_eq!(parse_diff_lfs_pointers(0, 0, &[], &[]), None);
    assert_eq!(parse_diff_lfs_pointers(1, 1, b" ", &modified_lines), None);
    assert_eq!(
        parse_diff_lfs_pointers(2, 1, &modified_prefixes, &modified_lines),
        None
    );
    assert_eq!(
        parse_diff_lfs_pointers(
            1,
            1,
            b"-+",
            &[b"<svg/>".to_vec(), b"<svg width=\"10\"/>".to_vec()]
        ),
        None
    );
}

#[test]
fn version_first_line_and_error_conversions_cover_boundaries() {
    assert!(is_supported_version(
        "git-lfs/3.8.1 (GitHub; darwin arm64; go 1.27.3)"
    ));
    assert!(is_supported_version(
        "git-lfs/2.9.0 (GitHub; linux amd64; go 1.12.7)"
    ));
    assert!(is_supported_version("git-lfs/2.10.0"));
    assert!(is_supported_version(
        "git-lfs/3.5.0-rc1 (GitHub; darwin arm64; go 1.21)"
    ));
    assert!(is_supported_version("git-lfs/3.4.0.1"));

    assert!(!is_supported_version(
        "git-lfs/2.8.9 (GitHub; darwin arm64; go 1.12)"
    ));
    assert!(!is_supported_version("git-lfs/2.9"));
    assert!(!is_supported_version("git-lfs/ 3.0.0"));
    assert!(!is_supported_version("git-lfs/x.y.z"));
    assert!(!is_supported_version(
        "git: 'lfs' is not a git command. See 'git --help'."
    ));
    assert!(!is_supported_version(""));

    assert_eq!(
        first_line(b"\r\n  git-lfs/3.4.0 (GitHub)  \r\nsecond\r\n"),
        Some("git-lfs/3.4.0 (GitHub)".to_owned())
    );
    assert_eq!(first_line(b"   \ngit-lfs/3.4.0\n"), None);
    assert_eq!(first_line(b""), None);

    let supported_status = LfsStatus {
        version: Some("git-lfs/3.4.0".to_owned()),
        is_enabled: true,
    };
    assert!(supported_status.is_supported());

    let old_status = LfsStatus {
        version: Some("git-lfs/2.8.0".to_owned()),
        is_enabled: false,
    };
    assert!(!old_status.is_supported());

    let cmd_result = GitCommandResult::new(
        vec!["lfs".to_owned(), "version".to_owned()],
        Vec::new(),
        b"git: 'lfs' is not a git command".to_vec(),
        Some(ProcessTerminationStatus::Exited(1)),
        false,
    );

    assert_eq!(
        LfsServiceError::Unavailable(cmd_result).to_string(),
        "Git LFS is unavailable or unsupported"
    );
    assert_eq!(
        LfsServiceError::PatternsRemain(vec!["*.psd".to_owned(), "a b.bin".to_owned()]).to_string(),
        "LFS patterns remain: *.psd, a b.bin"
    );
    assert_eq!(
        LfsServiceError::RepositoryChanged.to_string(),
        "repository changed since action"
    );

    let malformed = LfsServiceError::from(ConfigurationError::MalformedOutput {
        context: "lfs filters".to_owned(),
    });
    assert_eq!(
        malformed,
        LfsServiceError::MalformedOutput("lfs filters".to_owned())
    );
    assert_eq!(malformed.to_string(), "malformed output (lfs filters)");
}

// MARK: - Unconditional TempGitRepo Tests (Capability Missing & Filter Classification)

#[tokio::test]
async fn real_repo_detects_filters_hook_and_undo_guard() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    assert!(
        !is_installed_locally(&runner, cancel.clone())
            .await
            .expect("检查本地安装失败")
    );
    assert!(
        !is_enabled(&runner, cancel.clone())
            .await
            .expect("检查启用状态失败")
    );

    // 仅写入本地过滤器配置但无 pre-push 钩子时：本地已登记，但整体不算启用。
    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "filter.lfs.clean".to_owned(),
                "git-lfs clean -- %f".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("写入 clean 过滤器失败");

    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "filter.lfs.smudge".to_owned(),
                "git-lfs smudge -- %f".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("写入 smudge 过滤器失败");

    assert!(
        is_installed_locally(&runner, cancel.clone())
            .await
            .expect("检查本地安装失败")
    );
    assert!(
        !is_enabled(&runner, cancel.clone())
            .await
            .expect("检查启用状态失败")
    );

    // 写入不含 `git lfs pre-push` 的钩子时仍不算启用。
    repo.write_file(".git/hooks/pre-push", b"#!/bin/sh\nexit 0\n");
    assert!(
        !is_enabled(&runner, cancel.clone())
            .await
            .expect("检查启用状态失败")
    );

    // 钩子包含 `git lfs pre-push` 时判定为已启用。
    repo.write_file(
        ".git/hooks/pre-push",
        b"#!/bin/sh\ncommand -v git-lfs >/dev/null 2>&1 || exit 2\ngit lfs pre-push \"$@\"\n",
    );
    assert!(
        is_enabled(&runner, cancel.clone())
            .await
            .expect("检查启用状态失败")
    );

    // 移除本地过滤器配置后，撤销安装应被前置守卫拦截并报 `RepositoryChanged`。
    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "--remove-section".to_owned(),
                "filter.lfs".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("移除本地配置段失败");

    let undo_err = undo_install(&runner, cancel)
        .await
        .expect_err("本地未安装时撤销应返回 RepositoryChanged");
    assert_eq!(undo_err, LfsServiceError::RepositoryChanged);
}

#[tokio::test]
async fn capability_missing_outdated_and_filter_unavailable() {
    let cancel = CancelToken::new();

    // 1. 无 `git-lfs` 时：`status` 返回 `version: None, is_enabled: false`，`track` 报 `Unavailable` 且不创建 `.gitattributes`。
    let missing_repo = TempGitRepo::new();
    let empty_bin = missing_repo
        .path()
        .parent()
        .expect("repo root")
        .join("empty-bin");
    std::fs::create_dir_all(&empty_bin).expect("创建空 bin 目录失败");

    let missing_runner = runner_with_fake_lfs_env(&missing_repo, &empty_bin, false);
    let missing_status = status(&missing_runner, cancel.clone())
        .await
        .expect("缺失 git-lfs 时 status 不应失败");

    assert_eq!(missing_status.version, None);
    assert!(!missing_status.is_supported());
    assert!(!missing_status.is_enabled);

    let track_err = track(&missing_runner, &["*.psd".to_owned()], cancel.clone())
        .await
        .expect_err("缺失 git-lfs 时 track 应返回 Unavailable");

    match track_err {
        LfsServiceError::Unavailable(result) => {
            assert_eq!(
                result.arguments,
                vec!["lfs".to_owned(), "version".to_owned()]
            );
            assert_eq!(result.exit_code(), Some(1));
        }

        other => panic!("预期 LfsServiceError::Unavailable，实际得到 {other:?}"),
    }

    assert!(!missing_repo.path().join(".gitattributes").exists());

    // 2. 伪造旧版 `git-lfs`（`2.8.0`）：`status` 报告版本但 `!is_supported()`，`install` 返回 `Unavailable`。
    let outdated_repo = TempGitRepo::new();
    let outdated_bin = outdated_repo
        .path()
        .parent()
        .expect("repo root")
        .join("outdated-bin");
    std::fs::create_dir_all(&outdated_bin).expect("创建旧版 bin 目录失败");
    let expected_version = write_outdated_git_lfs(&outdated_bin);

    let outdated_runner = runner_with_fake_lfs_env(&outdated_repo, &outdated_bin, false);
    let outdated_status = status(&outdated_runner, cancel.clone())
        .await
        .expect("旧版 git-lfs 时 status 不应失败");

    assert_eq!(
        outdated_status.version.as_deref(),
        Some(expected_version.as_str())
    );
    assert!(!outdated_status.is_supported());
    assert!(!outdated_status.is_enabled);

    let install_err = install(&outdated_runner, cancel.clone())
        .await
        .expect_err("旧版 git-lfs 时 install 应返回 Unavailable");
    assert!(matches!(install_err, LfsServiceError::Unavailable(_)));
    assert!(
        !is_enabled(&outdated_runner, cancel.clone())
            .await
            .expect("检查启用状态失败")
    );

    // 3. 配置了 `filter.lfs.process` 但找不到 `git-lfs` 时，`git add` 失败归类为 `GitErrorKind::LfsUnavailable`。
    let filter_repo = TempGitRepo::new();
    let filter_bin = filter_repo
        .path()
        .parent()
        .expect("repo root")
        .join("filter-bin");
    std::fs::create_dir_all(&filter_bin).expect("创建 filter bin 目录失败");

    let filter_runner = runner_with_fake_lfs_env(&filter_repo, &filter_bin, true);
    filter_runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "filter.lfs.process".to_owned(),
                "git-lfs filter-process".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("写入 filter.lfs.process 失败");
    filter_runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "filter.lfs.required".to_owned(),
                "true".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("写入 filter.lfs.required 失败");

    filter_repo.write_file(".gitattributes", b"*.psd filter=lfs\n");
    filter_repo.write_file("layer.psd", b"layer\n");

    let add_err = filter_runner
        .run(
            &["add".to_owned(), "--".to_owned(), "layer.psd".to_owned()],
            None,
            cancel,
        )
        .await
        .expect_err("缺失 git-lfs 过滤器时 git add 应失败");

    assert!(matches!(
        add_err,
        GitExecutionError::Git(GitError {
            kind: GitErrorKind::LfsUnavailable,
            ..
        })
    ));

    // 另测远端 dash `/bin/sh` 的 `"git-lfs: not found"` 错误分类。
    let dash_result = GitCommandResult::new(
        vec!["switch".to_owned(), "--".to_owned(), "main".to_owned()],
        Vec::new(),
        b"git-lfs filter-process: 1: git-lfs: not found\n".to_vec(),
        Some(ProcessTerminationStatus::Exited(128)),
        false,
    );
    assert_eq!(
        classify_git_error(&dash_result),
        GitErrorKind::LfsUnavailable
    );
}

// MARK: - Real git-lfs Integration Tests

#[tokio::test]
async fn real_lfs_install_undo_track_and_untrack() {
    let Some(lfs_dir) = find_git_lfs_dir() else {
        return;
    };

    let repo = TempGitRepo::new();
    let runner = runner_with_real_lfs(&repo, repo.path(), &lfs_dir);
    let cancel = CancelToken::new();

    install(&runner, cancel.clone())
        .await
        .expect("安装本地 LFS 失败");
    assert!(
        is_installed_locally(&runner, cancel.clone())
            .await
            .expect("检查本地安装失败")
    );

    undo_install(&runner, cancel.clone())
        .await
        .expect("撤销安装失败");
    assert!(
        !is_installed_locally(&runner, cancel.clone())
            .await
            .expect("检查本地安装失败")
    );
    assert!(
        !status(&runner, cancel.clone())
            .await
            .expect("读取状态失败")
            .is_enabled
    );
    assert!(!repo.path().join(".git/hooks/pre-push").exists());

    // 重复撤销安装应报 `RepositoryChanged`。
    assert_eq!(
        undo_install(&runner, cancel.clone()).await,
        Err(LfsServiceError::RepositoryChanged)
    );

    let current_status = status(&runner, cancel.clone()).await.expect("读取状态失败");
    assert!(current_status.is_supported() && !current_status.is_enabled);

    install(&runner, cancel.clone())
        .await
        .expect("重新安装 LFS 失败");
    update(&runner, cancel.clone())
        .await
        .expect("更新 LFS 钩子失败");

    assert!(
        status(&runner, cancel.clone())
            .await
            .expect("读取状态失败")
            .is_enabled
    );

    let hook = std::fs::read_to_string(repo.path().join(".git/hooks/pre-push"))
        .expect("读取 pre-push 失败");
    assert!(hook.contains("git lfs pre-push"));

    track(
        &runner,
        &["*.psd".to_owned(), "设计 稿/*.sketch".to_owned()],
        cancel.clone(),
    )
    .await
    .expect("track 模式失败");
    track_files(&runner, &["图 [1].bin".to_owned()], cancel.clone())
        .await
        .expect("track_files 失败");

    let literal = r"图[[:space:]]\[1\].bin".to_owned();
    let raw_attrs =
        std::fs::read(repo.path().join(".gitattributes")).expect("读取 .gitattributes 失败");
    let mut tracked = parse_lfs_patterns(Some(&raw_attrs));
    tracked.sort();

    let mut expected = vec![
        "*.psd".to_owned(),
        "设计[[:space:]]稿/*.sketch".to_owned(),
        literal.clone(),
    ];
    expected.sort();
    assert_eq!(tracked, expected);

    untrack(
        &runner,
        &["*.psd".to_owned(), "设计[[:space:]]稿/*.sketch".to_owned()],
        cancel.clone(),
    )
    .await
    .expect("untrack 规则失败");

    let after_attrs =
        std::fs::read(repo.path().join(".gitattributes")).expect("回读 .gitattributes 失败");
    assert_eq!(
        parse_lfs_patterns(Some(&after_attrs)),
        vec![literal.clone()]
    );

    // Git LFS 无法直接识别带转义方括号的字面量模式，回读后报 `PatternsRemain`。
    assert_eq!(
        untrack(&runner, std::slice::from_ref(&literal), cancel).await,
        Err(LfsServiceError::PatternsRemain(vec![literal]))
    );
}

#[tokio::test]
async fn real_lfs_push_fetch_and_pull() {
    let Some(lfs_dir) = find_git_lfs_dir() else {
        return;
    };

    let cancel = CancelToken::new();
    let root_repo = TempGitRepo::new();
    let workspace = root_repo.path().parent().expect("workspace");

    // 路径避免包含 Windows 非法文件名字符以及会干扰 Git LFS 引用的通配符。
    let remote_path = workspace.join("远 端.git");
    let work_path = workspace.join("工作 区");
    let clone_path = workspace.join("克 隆");

    let setup_runner = runner_with_real_lfs(&root_repo, workspace, &lfs_dir);
    let remote_str = strip_windows_verbatim_prefix(&remote_path)
        .to_string_lossy()
        .replace('\\', "/");
    let work_str = strip_windows_verbatim_prefix(&work_path)
        .to_string_lossy()
        .into_owned();
    let clone_str = strip_windows_verbatim_prefix(&clone_path)
        .to_string_lossy()
        .into_owned();

    setup_runner
        .run(
            &[
                "-c".to_owned(),
                "init.templateDir=".to_owned(),
                "init".to_owned(),
                "-q".to_owned(),
                "--bare".to_owned(),
                "-b".to_owned(),
                "main".to_owned(),
                "--".to_owned(),
                remote_str.clone(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("初始化裸远端失败");

    setup_runner
        .run(
            &[
                "-c".to_owned(),
                "init.templateDir=".to_owned(),
                "init".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "main".to_owned(),
                "--".to_owned(),
                work_str,
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("初始化工作区失败");

    let work_runner = runner_with_real_lfs(&root_repo, &work_path, &lfs_dir);

    for (key, value) in [
        ("user.name", "Spooky Tester"),
        ("user.email", "tester@spooky.local"),
        ("core.autocrlf", "false"),
        ("core.eol", "lf"),
        ("commit.gpgsign", "false"),
    ] {
        work_runner
            .run(
                &[
                    "config".to_owned(),
                    "--local".to_owned(),
                    key.to_owned(),
                    value.to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("写入工作区本地配置失败");
    }

    work_runner
        .run(
            &[
                "remote".to_owned(),
                "add".to_owned(),
                "origin".to_owned(),
                remote_str.clone(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("添加 origin 远端失败");

    install(&work_runner, cancel.clone())
        .await
        .expect("工作区安装 LFS 失败");
    track(&work_runner, &["*.bin".to_owned()], cancel.clone())
        .await
        .expect("跟踪 *.bin 失败");

    // 构造不可压缩的伪随机 64 KiB 内容并提交，验证索引内保存的是 LFS 指针。
    let content: Vec<u8> = (0..65_536u32)
        .map(|index| ((index.wrapping_mul(1_103_515_245).wrapping_add(12_345)) >> 16) as u8)
        .collect();
    std::fs::write(work_path.join("大 文件.bin"), &content).expect("写入大文件失败");

    work_runner
        .run(
            &[
                "add".to_owned(),
                "--".to_owned(),
                ".gitattributes".to_owned(),
                "大 文件.bin".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存大文件失败");
    work_runner
        .run(
            &[
                "commit".to_owned(),
                "-q".to_owned(),
                "-m".to_owned(),
                "添加大文件".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("提交大文件失败");

    let stored = work_runner
        .run(
            &[
                "cat-file".to_owned(),
                "-p".to_owned(),
                "HEAD:大 文件.bin".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取仓库对象失败");
    assert!(stored.starts_with(LFS_VERSION_LINE.as_bytes()));

    // 只推送引用时远端还没有 LFS 对象。
    work_runner
        .run(
            &[
                "push".to_owned(),
                "--no-verify".to_owned(),
                "-q".to_owned(),
                "origin".to_owned(),
                "main".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("跳过钩子推送失败");
    assert_eq!(count_regular_files(&remote_path.join("lfs/objects")), 0);

    let push_sink = Arc::new(RecordingOutputSink::default());
    push(
        &work_runner,
        "origin",
        Some(Arc::clone(&push_sink) as Arc<dyn GitOperationSink>),
        cancel.clone(),
    )
    .await
    .expect("LFS push 失败");

    assert_eq!(count_regular_files(&remote_path.join("lfs/objects")), 1);
    let push_text = push_sink.text();
    assert!(
        push_text.contains("Uploading LFS objects") && push_text.contains("(0/1)"),
        "LFS push 应包含实时进度输出: {push_text}"
    );

    // 未配置全局 LFS 过滤器时克隆只检出指针文本。
    setup_runner
        .run(
            &[
                "clone".to_owned(),
                "-q".to_owned(),
                "--".to_owned(),
                remote_str,
                clone_str,
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("克隆远端失败");

    let cloned_file = clone_path.join("大 文件.bin");
    let pointer_bytes = std::fs::read(&cloned_file).expect("读取克隆指针文件失败");
    assert!(pointer_bytes.starts_with(LFS_VERSION_LINE.as_bytes()));

    let clone_runner = runner_with_real_lfs(&root_repo, &clone_path, &lfs_dir);
    install(&clone_runner, cancel.clone())
        .await
        .expect("克隆仓库安装 LFS 失败");

    let fetch_sink = Arc::new(RecordingOutputSink::default());
    fetch(
        &clone_runner,
        "origin",
        Some(Arc::clone(&fetch_sink) as Arc<dyn GitOperationSink>),
        cancel.clone(),
    )
    .await
    .expect("LFS fetch 失败");

    let fetch_text = fetch_sink.text();
    assert!(
        fetch_text.contains("Downloading LFS objects") && fetch_text.contains("(0/1)"),
        "LFS fetch 应包含实时进度输出: {fetch_text}"
    );
    assert_eq!(count_regular_files(&clone_path.join(".git/lfs/objects")), 1);
    assert_eq!(
        std::fs::read(&cloned_file).expect("读取 fetch 后工作区文件失败"),
        pointer_bytes
    );

    pull(&clone_runner, "origin", None, cancel)
        .await
        .expect("LFS pull 失败");
    assert_eq!(
        std::fs::read(&cloned_file).expect("读取 pull 后工作区文件失败"),
        content
    );
}
