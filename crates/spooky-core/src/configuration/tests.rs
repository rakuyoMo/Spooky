use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::files::strip_windows_verbatim_prefix;
use crate::git::test_support::{TempGitRepo, find_git_executable};
use crate::git::{
    GitErrorKind, GitExecutionError, GitRunner, GitRuntime, LocalGitSettings, is_git_read_only,
};
use crate::process::platform::null_device_path;
use crate::process::{EnvOverride, ProcessEnvironment};
use crate::runtime::CancelToken;

use super::*;

/// 生成唯一隔离 `HOME` 测试目录的自增计数器。
static ISOLATED_HOME_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 独占的临时隔离 `HOME` 目录，用于真实运行 `git config --global` 而不污染宿主配置。
struct IsolatedHome {
    /// 含空格与中文字符的临时 `HOME` 目录路径。
    directory: PathBuf,

    /// 本机 `git` 可执行文件路径。
    git_executable: String,
}

impl IsolatedHome {
    /// 创建并初始化临时隔离 `HOME` 目录。
    fn new() -> Self {
        let seq = ISOLATED_HOME_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw =
            std::env::temp_dir().join(format!("Spooky-HOME-{}-{seq} 主目录", std::process::id()));

        std::fs::create_dir_all(&raw).expect("failed to create isolated home");
        let canonical = std::fs::canonicalize(&raw).unwrap_or(raw);
        let directory = strip_windows_verbatim_prefix(&canonical);

        Self {
            directory,
            git_executable: find_git_executable(),
        }
    }

    /// 构造指向本隔离 `HOME`、清空宿主配置变量的本机 `GitRunner`。
    fn runner(&self) -> GitRunner {
        let mut overrides = Vec::new();

        for key in [
            "PATH",
            "SYSTEMROOT",
            "COMSPEC",
            "TEMP",
            "TMP",
            "PATHEXT",
            "WINDIR",
        ] {
            if let Ok(value) = std::env::var(key) {
                overrides.push(EnvOverride {
                    key: key.to_owned(),
                    value: Some(value),
                });
            }
        }

        let home_str = self.directory.to_string_lossy().into_owned();

        overrides.extend([
            EnvOverride {
                key: "HOME".to_owned(),
                value: Some(home_str.clone()),
            },
            EnvOverride {
                key: "USERPROFILE".to_owned(),
                value: Some(home_str.clone()),
            },
            EnvOverride {
                key: "GIT_CONFIG_GLOBAL".to_owned(),
                value: None,
            },
            EnvOverride {
                key: "XDG_CONFIG_HOME".to_owned(),
                value: None,
            },
            EnvOverride {
                key: "GIT_CONFIG_SYSTEM".to_owned(),
                value: Some(null_device_path().to_owned()),
            },
            EnvOverride {
                key: "GIT_CONFIG_NOSYSTEM".to_owned(),
                value: Some("1".to_owned()),
            },
            EnvOverride {
                key: "GIT_CONFIG_PARAMETERS".to_owned(),
                value: None,
            },
            EnvOverride {
                key: "GIT_CONFIG_COUNT".to_owned(),
                value: None,
            },
        ]);

        let environment = ProcessEnvironment {
            inherit_current: false,
            overrides,
        };

        let runtime = Arc::new(GitRuntime::new());

        GitRunner::new_local(home_str, runtime)
            .with_base_environment(environment)
            .with_fixed_settings(LocalGitSettings {
                git_executable: self.git_executable.clone(),
                ..LocalGitSettings::default()
            })
    }
}

impl Drop for IsolatedHome {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let _ =
                std::fs::set_permissions(&self.directory, std::fs::Permissions::from_mode(0o700));
        }

        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
fn signing_format_roundtrips_and_infers_ssh_vs_openpgp() {
    assert_eq!(
        SigningFormat::parse("openpgp"),
        Some(SigningFormat::OpenPgp)
    );
    assert_eq!(SigningFormat::parse("x509"), Some(SigningFormat::X509));
    assert_eq!(SigningFormat::parse("ssh"), Some(SigningFormat::Ssh));
    assert_eq!(SigningFormat::parse("unknown"), None);

    assert_eq!(SigningFormat::OpenPgp.as_str(), "openpgp");
    assert_eq!(SigningFormat::X509.as_str(), "x509");
    assert_eq!(SigningFormat::Ssh.as_str(), "ssh");

    assert_eq!(
        SigningFormat::infer_from_key("key::ssh-ed25519 AAAA"),
        SigningFormat::Ssh
    );
    assert_eq!(
        SigningFormat::infer_from_key("ssh-ed25519 AAAA"),
        SigningFormat::Ssh
    );
    assert_eq!(
        SigningFormat::infer_from_key("sk-ssh-ed25519@openssh.com AAAA"),
        SigningFormat::Ssh
    );
    assert_eq!(
        SigningFormat::infer_from_key("ecdsa-sha2-nistp256 AAAA"),
        SigningFormat::Ssh
    );
    assert_eq!(
        SigningFormat::infer_from_key("sk-ecdsa-sha2-nistp256@openssh.com AAAA"),
        SigningFormat::Ssh
    );
    assert_eq!(
        SigningFormat::infer_from_key("~/.ssh/id_ed25519.pub"),
        SigningFormat::Ssh
    );
    assert_eq!(
        SigningFormat::infer_from_key("/keys/signing"),
        SigningFormat::Ssh
    );
    assert_eq!(SigningFormat::infer_from_key("id.pub"), SigningFormat::Ssh);
    assert_eq!(
        SigningFormat::infer_from_key("ABCD1234EF567890"),
        SigningFormat::OpenPgp
    );
}

#[test]
fn config_entries_and_records_preserve_order_and_reject_malformed_data() {
    let raw = b"remote.origin.url\nhttps://a.example\0commit.gpgsign\0remote.origin.url\nhttps://b.example\0empty.val\n\0";
    let entries = parse_config_entries(raw);

    assert_eq!(
        entries,
        vec![
            ConfigEntry {
                key: "remote.origin.url".to_owned(),
                value: Some("https://a.example".to_owned()),
            },
            ConfigEntry {
                key: "commit.gpgsign".to_owned(),
                value: None,
            },
            ConfigEntry {
                key: "remote.origin.url".to_owned(),
                value: Some("https://b.example".to_owned()),
            },
            ConfigEntry {
                key: "empty.val".to_owned(),
                value: Some(String::new()),
            },
        ]
    );

    assert!(
        parse_config_records_raw(b"", "test")
            .expect("empty")
            .is_empty()
    );

    let truncated = parse_config_records_raw(b"user.name\nTruncated", "test")
        .expect_err("missing NUL must fail");
    assert_eq!(
        truncated,
        ConfigurationError::MalformedOutput {
            context: "test".to_owned(),
        }
    );

    let matched = parse_config_records_matching(
        b"user.name\nFirst\0user.name\nSecond\0commit.gpgsign\0",
        |key| matches!(key, "user.name" | "commit.gpgsign"),
        "test",
    )
    .expect("matching records");

    assert_eq!(matched.get("user.name"), Some(&Some("Second".to_owned())));
    assert_eq!(matched.get("commit.gpgsign"), Some(&None));

    let disallowed =
        parse_config_records_matching(b"core.editor\nvim\0", |key| key == "user.name", "test")
            .expect_err("disallowed key must fail");

    assert_eq!(
        disallowed,
        ConfigurationError::MalformedOutput {
            context: "test".to_owned(),
        }
    );
}

#[test]
fn config_booleans_and_non_empty_values_follow_git_semantics() {
    assert!(parse_config_boolean(None));
    assert!(parse_config_boolean(Some("true")));
    assert!(parse_config_boolean(Some("TRUE")));
    assert!(parse_config_boolean(Some("Yes")));
    assert!(parse_config_boolean(Some("ON")));
    assert!(parse_config_boolean(Some("1")));
    assert!(parse_config_boolean(Some("-2")));

    assert!(!parse_config_boolean(Some("false")));
    assert!(!parse_config_boolean(Some("False")));
    assert!(!parse_config_boolean(Some("NO")));
    assert!(!parse_config_boolean(Some("off")));
    assert!(!parse_config_boolean(Some("")));
    assert!(!parse_config_boolean(Some("0")));
    assert!(!parse_config_boolean(Some("not-a-bool")));

    let mut map: HashMap<String, Option<String>> = HashMap::new();
    map.insert("present".to_owned(), Some("value".to_owned()));
    map.insert("empty".to_owned(), Some(String::new()));
    map.insert("valueless".to_owned(), None);

    assert_eq!(
        config_non_empty(map.get("present")),
        Some("value".to_owned())
    );
    assert_eq!(config_non_empty(map.get("empty")), None);
    assert_eq!(config_non_empty(map.get("valueless")), None);
    assert_eq!(config_non_empty(map.get("missing")), None);
}

#[test]
fn parses_global_configuration_and_resolves_file_paths() {
    let records = [
        "user.name\n旧名字",
        "user.name\n新 名字",
        "user.email\nme@example.invalid",
        "user.signingkey\nkey::ssh-ed25519 AAAA",
        "gpg.format\nssh",
        "commit.gpgsign",
        "gpg.program\n/opt/homebrew/bin/gpg",
        "gpg.ssh.program\n/Applications/签 名",
        "gpg.ssh.allowedsignersfile\n~/.ssh/allowed_signers",
    ];
    let output = records.map(|item| format!("{item}\0")).concat();
    let parsed = parse_global_git_configuration(output.as_bytes()).expect("valid global config");

    assert_eq!(parsed.user_name.as_deref(), Some("新 名字"));
    assert_eq!(parsed.user_email.as_deref(), Some("me@example.invalid"));
    assert_eq!(parsed.signing_key.as_deref(), Some("key::ssh-ed25519 AAAA"));
    assert_eq!(parsed.signing_format, Some(SigningFormat::Ssh));
    assert!(parsed.signs_commits);
    assert_eq!(parsed.gpg_program.as_deref(), Some("/opt/homebrew/bin/gpg"));
    assert_eq!(parsed.ssh_program.as_deref(), Some("/Applications/签 名"));
    assert_eq!(
        parsed.allowed_signers_file.as_deref(),
        Some("~/.ssh/allowed_signers")
    );

    // 未知格式名与空输出均安全回退。
    let unknown = parse_global_git_configuration(b"gpg.format\nsomething\0commit.gpgsign\nfalse\0")
        .expect("unknown format");
    assert_eq!(unknown.signing_format, None);
    assert!(!unknown.signs_commits);
    assert_eq!(
        parse_global_git_configuration(b"").expect("empty output"),
        GlobalGitConfiguration::default()
    );

    // 同键先非空后置空 / 后置纯空白、跨键后置空值与纯空白值均清空 `effective_gpg_program` 与对应字段。
    let cleared_same_key =
        parse_global_git_configuration(b"gpg.program\n/opt/gpg\0gpg.program\n\0")
            .expect("same key cleared");
    assert_eq!(cleared_same_key.gpg_program, None);
    assert_eq!(cleared_same_key.effective_gpg_program, None);

    let whitespace_same_key =
        parse_global_git_configuration(b"gpg.program\n/opt/gpg\0gpg.program\n   \t \0")
            .expect("same key whitespace");
    assert_eq!(whitespace_same_key.gpg_program, None);
    assert_eq!(whitespace_same_key.effective_gpg_program, None);

    let cross_key_cleared =
        parse_global_git_configuration(b"gpg.program\n/opt/gpg\0gpg.openpgp.program\n\0")
            .expect("cross key cleared");
    assert_eq!(cross_key_cleared.gpg_program.as_deref(), Some("/opt/gpg"));
    assert_eq!(cross_key_cleared.gpg_openpgp_program, None);
    assert_eq!(cross_key_cleared.effective_gpg_program, None);

    let cross_key_whitespace =
        parse_global_git_configuration(b"gpg.openpgp.program\n/opt/openpgp\0gpg.program\n   \0")
            .expect("cross key whitespace");
    assert_eq!(cross_key_whitespace.gpg_program, None);
    assert_eq!(
        cross_key_whitespace.gpg_openpgp_program.as_deref(),
        Some("/opt/openpgp")
    );
    assert_eq!(cross_key_whitespace.effective_gpg_program, None);

    let whitespace_only =
        parse_global_git_configuration(b"gpg.program\n   \0").expect("whitespace only");
    assert_eq!(whitespace_only.gpg_program, None);
    assert_eq!(whitespace_only.effective_gpg_program, None);

    for malformed in [
        b"user.name\nTruncated".as_slice(),
        b"core.editor\nvim\0".as_slice(),
    ] {
        let err = parse_global_git_configuration(malformed).expect_err("malformed must fail");
        assert_eq!(
            err,
            ConfigurationError::MalformedOutput {
                context: "global config".to_owned(),
            }
        );
    }

    // 路径选择优先级：GIT_CONFIG_GLOBAL > 仅 XDG 存在时取 XDG > 其余情况取 ~/.gitconfig。
    let home_path = Path::new("/Users/test");
    let expected_legacy = home_path.join(".gitconfig").to_string_lossy().into_owned();
    let expected_xdg = home_path
        .join(".config")
        .join("git")
        .join("config")
        .to_string_lossy()
        .into_owned();

    let home_env = vec![("HOME".to_owned(), "/Users/test".to_owned())];
    assert_eq!(
        global_config_file_path(&home_env, "/fallback", |_| false),
        expected_legacy
    );
    assert_eq!(
        global_config_file_path(&home_env, "/fallback", |path| path == expected_xdg),
        expected_xdg
    );
    assert_eq!(
        global_config_file_path(&home_env, "/fallback", |_| true),
        expected_legacy
    );

    let custom_xdg_base = "/tmp/配置";
    let expected_custom_xdg = Path::new(custom_xdg_base)
        .join("git")
        .join("config")
        .to_string_lossy()
        .into_owned();
    let custom_env = vec![
        ("HOME".to_owned(), "/Users/test".to_owned()),
        ("XDG_CONFIG_HOME".to_owned(), custom_xdg_base.to_owned()),
    ];
    assert_eq!(
        global_config_file_path(&custom_env, "/fallback", |path| path == expected_custom_xdg),
        expected_custom_xdg
    );

    let overridden_env = vec![
        ("HOME".to_owned(), "/Users/test".to_owned()),
        ("GIT_CONFIG_GLOBAL".to_owned(), "/tmp/指定 文件".to_owned()),
    ];
    assert_eq!(
        global_config_file_path(&overridden_env, "/fallback", |_| false),
        "/tmp/指定 文件"
    );

    #[cfg(windows)]
    {
        let profile_env = vec![("USERPROFILE".to_owned(), r"C:\Users\win-user".to_owned())];
        assert_eq!(
            global_config_file_path(&profile_env, r"C:\fallback", |_| false),
            r"C:\Users\win-user\.gitconfig"
        );
    }

    // 确认全局读取登记为只读，而写入与清除登记为写操作。
    let read_args = vec![
        "config".to_owned(),
        "--global".to_owned(),
        "--includes".to_owned(),
        "-z".to_owned(),
        "--get-regexp".to_owned(),
        GLOBAL_CONFIG_PATTERN.to_owned(),
    ];
    assert!(is_git_read_only(&read_args));
    assert!(!is_git_read_only(&[
        "config".to_owned(),
        "--global".to_owned(),
        "--replace-all".to_owned(),
        "--".to_owned(),
        "user.name".to_owned(),
        "x".to_owned(),
    ]));
    assert!(!is_git_read_only(&[
        "config".to_owned(),
        "--global".to_owned(),
        "--unset-all".to_owned(),
        "--".to_owned(),
        "user.name".to_owned(),
    ]));
}

#[test]
fn parses_global_gpg_openpgp_program_in_order() {
    let only_openpgp = b"gpg.openpgp.program\n/opt/openpgp/gpg\0";
    let parsed = parse_global_git_configuration(only_openpgp)
        .expect("global config must accept gpg.openpgp.program");
    assert_eq!(parsed.gpg_program, None);
    assert_eq!(
        parsed.gpg_openpgp_program.as_deref(),
        Some("/opt/openpgp/gpg")
    );
    assert_eq!(
        parsed.effective_gpg_program.as_deref(),
        Some("/opt/openpgp/gpg")
    );

    // 与真实 Git 末项覆盖语义一致：openpgp 在前、gpg.program 在后时，后者生效。
    let openpgp_then_legacy =
        b"gpg.openpgp.program\n/opt/openpgp/gpg\0gpg.program\n/opt/legacy/gpg\0";
    let parsed_legacy_last = parse_global_git_configuration(openpgp_then_legacy)
        .expect("openpgp followed by gpg.program");
    assert_eq!(
        parsed_legacy_last.gpg_program.as_deref(),
        Some("/opt/legacy/gpg")
    );
    assert_eq!(
        parsed_legacy_last.gpg_openpgp_program.as_deref(),
        Some("/opt/openpgp/gpg")
    );
    assert_eq!(
        parsed_legacy_last.effective_gpg_program.as_deref(),
        Some("/opt/legacy/gpg")
    );

    // gpg.program 在前、openpgp 在后时，openpgp 生效。
    let legacy_then_openpgp =
        b"gpg.program\n/opt/legacy/gpg\0gpg.openpgp.program\n/opt/openpgp/gpg\0";
    let parsed_openpgp_last = parse_global_git_configuration(legacy_then_openpgp)
        .expect("gpg.program followed by openpgp");
    assert_eq!(
        parsed_openpgp_last.effective_gpg_program.as_deref(),
        Some("/opt/openpgp/gpg")
    );

    // 末尾空值按同槽末项覆盖语义清除生效路径，与真实 Git 一致。
    let trailing_empty = b"gpg.program\n/opt/legacy/gpg\0gpg.openpgp.program\n\0";
    let parsed_trailing_empty =
        parse_global_git_configuration(trailing_empty).expect("trailing empty openpgp value");
    assert_eq!(
        parsed_trailing_empty.gpg_program.as_deref(),
        Some("/opt/legacy/gpg")
    );
    assert_eq!(parsed_trailing_empty.gpg_openpgp_program, None);
    assert_eq!(parsed_trailing_empty.effective_gpg_program, None);
}

#[tokio::test]
async fn isolated_home_reads_gpg_openpgp_program_and_last_override() {
    let home = IsolatedHome::new();
    let runner = home.runner();
    let cancel = CancelToken::new();

    set_global_git_configuration(
        &runner,
        &[(
            "gpg.openpgp.program".to_owned(),
            Some("/opt/openpgp/gpg".to_owned()),
        )],
        cancel.clone(),
    )
    .await
    .expect("set global gpg.openpgp.program");

    let read_openpgp = read_global_git_configuration(&runner, cancel.clone())
        .await
        .expect("read global gpg.openpgp.program");
    assert_eq!(read_openpgp.gpg_program, None);
    assert_eq!(
        read_openpgp.gpg_openpgp_program.as_deref(),
        Some("/opt/openpgp/gpg")
    );
    assert_eq!(
        read_openpgp.effective_gpg_program.as_deref(),
        Some("/opt/openpgp/gpg")
    );

    // 在 ~/.gitconfig 中追加 gpg.program 后，Git 末项覆盖使其成为生效程序，同时不删除 gpg.openpgp.program。
    set_global_git_configuration(
        &runner,
        &[("gpg.program".to_owned(), Some("/opt/legacy/gpg".to_owned()))],
        cancel.clone(),
    )
    .await
    .expect("set global gpg.program");

    let read_both = read_global_git_configuration(&runner, cancel)
        .await
        .expect("read both gpg keys");
    assert_eq!(read_both.gpg_program.as_deref(), Some("/opt/legacy/gpg"));
    assert_eq!(
        read_both.gpg_openpgp_program.as_deref(),
        Some("/opt/openpgp/gpg")
    );
    assert_eq!(
        read_both.effective_gpg_program.as_deref(),
        Some("/opt/legacy/gpg")
    );
}

#[tokio::test]
async fn isolated_home_global_config_read_write_includes_and_failures() {
    let home = IsolatedHome::new();
    let runner = home.runner();
    let cancel = CancelToken::new();

    // 1. 初始为空时返回全部未配置快照。
    let initial = read_global_git_configuration(&runner, cancel.clone())
        .await
        .expect("empty initial global config");
    assert_eq!(initial, GlobalGitConfiguration::default());

    // 2. 写入五个键值（包含以短横线开头的名字及空格）并读回。
    set_global_git_configuration(
        &runner,
        &[
            ("user.name".to_owned(), Some("-名字 带空格".to_owned())),
            (
                "user.email".to_owned(),
                Some("me@example.invalid".to_owned()),
            ),
            (
                "user.signingkey".to_owned(),
                Some("key::ssh-ed25519 AAAA test".to_owned()),
            ),
            ("gpg.format".to_owned(), Some("ssh".to_owned())),
            ("commit.gpgsign".to_owned(), Some("true".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect("set global config");

    let gitconfig_path = home.directory.join(".gitconfig");
    assert!(gitconfig_path.exists());

    let read_back = read_global_git_configuration(&runner, cancel.clone())
        .await
        .expect("read back global config");
    assert_eq!(read_back.user_name.as_deref(), Some("-名字 带空格"));
    assert_eq!(read_back.user_email.as_deref(), Some("me@example.invalid"));
    assert_eq!(
        read_back.signing_key.as_deref(),
        Some("key::ssh-ed25519 AAAA test")
    );
    assert_eq!(read_back.signing_format, Some(SigningFormat::Ssh));
    assert!(read_back.signs_commits);

    // 3. 删除已有键与从未设置过的键。
    set_global_git_configuration(
        &runner,
        &[
            ("user.signingkey".to_owned(), None),
            ("gpg.program".to_owned(), None),
        ],
        cancel.clone(),
    )
    .await
    .expect("unset global keys");

    let after_unset = read_global_git_configuration(&runner, cancel.clone())
        .await
        .expect("read after unset");
    assert_eq!(after_unset.signing_key, None);
    assert_eq!(after_unset.user_name.as_deref(), Some("-名字 带空格"));

    // 4. `[include]` 引入的文件生效。
    let included_path = home.directory.join("身份.inc");
    std::fs::write(
        &included_path,
        "[user]\n\temail = included@example.invalid\n",
    )
    .expect("write included file");
    let include_target = included_path.to_string_lossy().replace('\\', "/");
    std::fs::write(
        &gitconfig_path,
        format!("[include]\n\tpath = {include_target}\n"),
    )
    .expect("write include directive");

    let included_config = read_global_git_configuration(&runner, cancel.clone())
        .await
        .expect("read included config");
    assert_eq!(
        included_config.user_email.as_deref(),
        Some("included@example.invalid")
    );

    // 5. 锁文件冲突导致写入失败（跨平台创建 `.gitconfig.lock` 验证 Git 原文及退出码）。
    let lock_path = home.directory.join(".gitconfig.lock");
    std::fs::write(&lock_path, "").expect("create lock file");

    let locked_err = set_global_git_configuration(
        &runner,
        &[("user.name".to_owned(), Some("x".to_owned()))],
        cancel.clone(),
    )
    .await
    .expect_err("lock file must block write");

    let _ = std::fs::remove_file(&lock_path);

    match locked_err {
        ConfigurationError::Execution(GitExecutionError::Git(git_err)) => {
            assert_eq!(git_err.kind, GitErrorKind::CommandFailed);
            assert_eq!(git_err.exit_code(), Some(255));
            let stderr = String::from_utf8_lossy(&git_err.result.stderr);
            assert!(
                stderr.contains("could not lock config file"),
                "unexpected stderr: {stderr}"
            );
        }

        other => panic!("unexpected lock failure variant: {other:?}"),
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        std::fs::set_permissions(&home.directory, std::fs::Permissions::from_mode(0o500))
            .expect("chmod 0500");

        let perm_err = set_global_git_configuration(
            &runner,
            &[("user.name".to_owned(), Some("x".to_owned()))],
            cancel.clone(),
        )
        .await
        .expect_err("read-only home must block write");

        std::fs::set_permissions(&home.directory, std::fs::Permissions::from_mode(0o700))
            .expect("restore 0700");

        if let ConfigurationError::Execution(GitExecutionError::Git(git_err)) = perm_err {
            assert_eq!(git_err.exit_code(), Some(255));
            assert!(
                String::from_utf8_lossy(&git_err.result.stderr)
                    .contains("could not lock config file")
            );
        } else {
            panic!("expected Git error for read-only home");
        }
    }

    // 6. 语法错误导致读取失败，保留退出码 128 与 Git 原文。
    std::fs::write(&gitconfig_path, "[user\n name = x\n").expect("write broken gitconfig");

    let syntax_err = read_global_git_configuration(&runner, cancel)
        .await
        .expect_err("broken gitconfig must fail");

    match syntax_err {
        ConfigurationError::Execution(GitExecutionError::Git(git_err)) => {
            assert_eq!(git_err.exit_code(), Some(128));
            let stderr = String::from_utf8_lossy(&git_err.result.stderr);
            assert!(
                stderr.contains("bad config line 1"),
                "unexpected stderr: {stderr}"
            );
        }

        other => panic!("unexpected syntax failure variant: {other:?}"),
    }
}

#[test]
fn parses_rule_and_lfs_patterns_including_crlf_comments_quotes_and_escapes() {
    assert!(parse_rule_patterns(None).is_empty());

    let rules_data = b"  # comment\r\n\n\r  *.log  \r\n\tbuild/\t\r  # indented comment\r\n*.tmp";
    assert_eq!(
        parse_rule_patterns(Some(rules_data)),
        vec!["*.log", "build/", "*.tmp"]
    );

    let attributes = concat!(
        "# Git LFS rules\n",
        "*.psd filter=lfs diff=lfs merge=lfs -text\r\n",
        "\"my assets/hero banner.png\" filter=lfs diff=lfs merge=lfs -text\n",
        "\"quoted/\\\"name\\\"\\\\file.bin\" -text filter=lfs\n",
        "*.png filter=lfs_custom\n",
        "*.md text\n",
        "\"unclosed/no-attrs\n",
    );

    assert_eq!(
        parse_lfs_patterns(Some(attributes.as_bytes())),
        vec![
            "*.psd",
            "my assets/hero banner.png",
            "quoted/\"name\"\\file.bin",
        ]
    );

    let repo_cfg = parse_repository_settings_config(
        b"commit.gpgsign\ntrue\0user.signingkey\nKEY123\0gpg.ssh.allowedsignersfile\n/tmp/signers\0",
    )
    .expect("valid repo config");
    assert_eq!(
        repo_cfg.get("commit.gpgsign"),
        Some(&Some("true".to_owned()))
    );
    assert_eq!(
        repo_cfg.get("user.signingkey"),
        Some(&Some("KEY123".to_owned()))
    );

    let invalid = parse_repository_settings_config(b"user.name\nNope\0")
        .expect_err("disallowed key must fail");
    assert_eq!(
        invalid,
        ConfigurationError::MalformedOutput {
            context: "repository config".to_owned(),
        }
    );
}

#[tokio::test]
async fn repository_settings_reads_rule_files_and_updates_local_config() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    // 默认 `TempGitRepo` 写入了 `commit.gpgsign = false`，未创建三份规则文件。
    let initial = read_repository_settings(&runner, cancel.clone())
        .await
        .expect("read initial repository settings");
    assert_eq!(initial.signs_commits, Some(false));
    assert_eq!(initial.signing_key, None);
    assert_eq!(initial.allowed_signers_file, None);
    assert!(!initial.ignore.exists);
    assert!(initial.ignore.patterns.is_empty());
    assert!(!initial.lfs.exists);
    assert!(initial.lfs.patterns.is_empty());

    // 写入 `.gitignore`、`info/exclude` 与 `.gitattributes`。
    repo.write_file(".gitignore", b"# ignored\ntarget/\r\n*.ds_store\n");
    repo.write_file(
        ".gitattributes",
        b"\"large files/*.bin\" filter=lfs diff=lfs merge=lfs -text\n*.rs text\n",
    );
    std::fs::write(&initial.exclude.path, b"local-scratch/\n").expect("write info/exclude");

    // 写入、更新、删除本地配置键，并验证删除不存在键不报错。
    set_local_config(&runner, "commit.gpgsign", Some("true"), cancel.clone())
        .await
        .expect("enable commit.gpgsign");
    set_local_config(
        &runner,
        "user.signingkey",
        Some("key::ssh-ed25519 AAAA"),
        cancel.clone(),
    )
    .await
    .expect("set signing key");
    set_local_config(
        &runner,
        "gpg.ssh.allowedsignersfile",
        Some("~/.ssh/allowed"),
        cancel.clone(),
    )
    .await
    .expect("set allowed signers");

    let updated = read_repository_settings(&runner, cancel.clone())
        .await
        .expect("read updated repository settings");
    assert_eq!(updated.signs_commits, Some(true));
    assert_eq!(
        updated.signing_key.as_deref(),
        Some("key::ssh-ed25519 AAAA")
    );
    assert_eq!(
        updated.allowed_signers_file.as_deref(),
        Some("~/.ssh/allowed")
    );

    assert!(updated.ignore.exists);
    assert_eq!(updated.ignore.patterns, vec!["target/", "*.ds_store"]);

    assert!(updated.exclude.exists);
    assert_eq!(updated.exclude.patterns, vec!["local-scratch/"]);

    assert!(updated.lfs.exists);
    assert_eq!(updated.lfs.patterns, vec!["large files/*.bin"]);

    // 更新已有值，随后删除已有键与不存在键。
    set_local_config(&runner, "user.signingkey", Some("GPGKEY99"), cancel.clone())
        .await
        .expect("update signing key");
    set_local_config(&runner, "commit.gpgsign", None, cancel.clone())
        .await
        .expect("unset commit.gpgsign");
    set_local_config(&runner, "gpg.ssh.allowedsignersfile", None, cancel.clone())
        .await
        .expect("unset missing/existing allowed signers");
    set_local_config(&runner, "user.name", None, cancel.clone())
        .await
        .expect("unset user.name");
    set_local_config(&runner, "gpg.program", None, cancel.clone())
        .await
        .expect("unset absent key must succeed");

    let after_unset = read_repository_settings(&runner, cancel)
        .await
        .expect("read after unset");
    assert_eq!(after_unset.signs_commits, None);
    assert_eq!(after_unset.signing_key.as_deref(), Some("GPGKEY99"));
    assert_eq!(after_unset.allowed_signers_file, None);
}

#[cfg(unix)]
#[tokio::test]
async fn set_local_configs_commits_atomically_and_rolls_back_on_partial_failure() {
    use std::os::unix::fs::PermissionsExt;

    let repo = TempGitRepo::new();
    let base_runner = repo.runner();
    let cancel = CancelToken::new();

    // 预置既有 SSH 签名配置。
    set_local_configs(
        &base_runner,
        &[
            ("user.signingkey".to_owned(), Some("OLD_SSH_KEY".to_owned())),
            ("gpg.format".to_owned(), Some("ssh".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect("seed initial local signing config");

    // 构造在写入 `gpg.format` 时强制失败的隔离 git 包装器，验证第二项失败会完整回滚第一项。
    let wrapper_dir = repo.path().join(".spooky-test-bin");
    std::fs::create_dir_all(&wrapper_dir).expect("create wrapper dir");
    let wrapper_git = wrapper_dir.join("fail-gpg-format-git");
    let real_git = find_git_executable();
    let script = format!(
        "#!/bin/sh\nset -eu\nfor arg in \"$@\"; do\n    if [ \"$arg\" = \"gpg.format\" ]; then\n        echo 'simulated format write failure' >&2\n        exit 2\n    fi\ndone\nexec '{}' \"$@\"\n",
        real_git.replace('\'', "'\\''")
    );
    std::fs::write(&wrapper_git, script).expect("write failing git wrapper");
    std::fs::set_permissions(&wrapper_git, std::fs::Permissions::from_mode(0o755))
        .expect("chmod failing git wrapper");

    let failing_runner = base_runner.clone().with_fixed_settings(LocalGitSettings {
        git_executable: wrapper_git.to_string_lossy().into_owned(),
        ..LocalGitSettings::default()
    });

    let err = set_local_configs(
        &failing_runner,
        &[
            (
                "user.signingkey".to_owned(),
                Some("NEW_GPG_FINGERPRINT".to_owned()),
            ),
            ("gpg.format".to_owned(), Some("openpgp".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect_err("second entry failure must fail batch");
    assert!(matches!(err, ConfigurationError::Execution(_)));

    // 回滚后 `user.signingkey` 与 `gpg.format` 均保持原值，不残留撕裂状态。
    let settings = read_repository_settings(&base_runner, cancel.clone())
        .await
        .expect("read settings after rollback");
    assert_eq!(settings.signing_key.as_deref(), Some("OLD_SSH_KEY"));

    let format_res = base_runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "--get".to_owned(),
                "gpg.format".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("read gpg.format after rollback");
    assert_eq!(String::from_utf8_lossy(&format_res).trim(), "ssh");

    // 正常单事务批量写入同时落盘两项配置。
    set_local_configs(
        &base_runner,
        &[
            (
                "user.signingkey".to_owned(),
                Some("NEW_GPG_FINGERPRINT".to_owned()),
            ),
            ("gpg.format".to_owned(), Some("openpgp".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect("atomic batch write should succeed");

    let updated = read_repository_settings(&base_runner, cancel.clone())
        .await
        .expect("read updated settings");
    assert_eq!(updated.signing_key.as_deref(), Some("NEW_GPG_FINGERPRINT"));

    let updated_format = base_runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "--get".to_owned(),
                "gpg.format".to_owned(),
            ],
            None,
            cancel,
        )
        .await
        .expect("read updated gpg.format");
    assert_eq!(String::from_utf8_lossy(&updated_format).trim(), "openpgp");
}

#[cfg(unix)]
#[tokio::test]
async fn rollback_aborts_key_restore_when_unset_all_fails_with_non_five_exit_code() {
    use std::os::unix::fs::PermissionsExt;

    let repo = TempGitRepo::new();
    let base_runner = repo.runner();
    let cancel = CancelToken::new();

    // 预置原配置键，随后让第二项写入失败并在回滚的 `--unset-all` 上注入退出码 255（锁竞争）。
    set_local_configs(
        &base_runner,
        &[
            ("user.signingkey".to_owned(), Some("OLD_KEY".to_owned())),
            ("gpg.format".to_owned(), Some("ssh".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect("seed initial local config");

    let wrapper_dir = repo.path().join(".spooky-rollback-unset-fail");
    std::fs::create_dir_all(&wrapper_dir).expect("create wrapper dir");
    let add_log = wrapper_dir.join("add-calls.log");
    let wrapper_git = wrapper_dir.join("unset-fail-git");
    let real_git = find_git_executable();

    let script = format!(
        "#!/bin/sh\n\
set -eu\n\
has_unset=0\n\
has_add=0\n\
has_format=0\n\
for arg in \"$@\"; do\n\
    if [ \"$arg\" = \"--unset-all\" ]; then has_unset=1; fi\n\
    if [ \"$arg\" = \"--add\" ]; then has_add=1; fi\n\
    if [ \"$arg\" = \"gpg.format\" ]; then has_format=1; fi\n\
done\n\
if [ \"$has_format\" = \"1\" ]; then\n\
    echo 'simulated format failure' >&2\n\
    exit 2\n\
fi\n\
if [ \"$has_unset\" = \"1\" ]; then\n\
    echo 'error: could not lock config file .git/config: File exists' >&2\n\
    exit 255\n\
fi\n\
if [ \"$has_add\" = \"1\" ]; then\n\
    printf '%s\\n' \"$*\" >> '{}'\n\
fi\n\
exec '{}' \"$@\"\n",
        add_log.to_string_lossy().replace('\'', "'\\''"),
        real_git.replace('\'', "'\\''"),
    );

    std::fs::write(&wrapper_git, script).expect("write unset-fail git wrapper");
    std::fs::set_permissions(&wrapper_git, std::fs::Permissions::from_mode(0o755))
        .expect("chmod unset-fail git wrapper");

    let failing_runner = base_runner.clone().with_fixed_settings(LocalGitSettings {
        git_executable: wrapper_git.to_string_lossy().into_owned(),
        ..LocalGitSettings::default()
    });

    let err = set_local_configs(
        &failing_runner,
        &[
            ("user.signingkey".to_owned(), Some("NEW_KEY".to_owned())),
            ("gpg.format".to_owned(), Some("openpgp".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect_err("batch must fail when second key fails");
    assert!(matches!(err, ConfigurationError::Execution(_)));

    // `--unset-all` 以非 5 退出码失败时严禁继续执行 `--add`，避免残留新旧值重复并存。
    assert!(
        !add_log.exists(),
        "rollback must not invoke --add after non-5 --unset-all failure"
    );

    let all_values = base_runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "--get-all".to_owned(),
                "user.signingkey".to_owned(),
            ],
            None,
            cancel,
        )
        .await
        .expect("read all user.signingkey values");
    let lines: Vec<&str> = std::str::from_utf8(&all_values)
        .expect("utf8")
        .lines()
        .collect();
    assert_eq!(lines, vec!["NEW_KEY"]);
}

#[cfg(unix)]
#[tokio::test]
async fn set_global_git_configuration_rolls_back_on_partial_failure() {
    use std::os::unix::fs::PermissionsExt;

    let home = IsolatedHome::new();
    let base_runner = home.runner();
    let cancel = CancelToken::new();
    let real_git = find_git_executable();

    // 1. `user.signingkey` + `gpg.format`：第二项失败时须回滚第一项，避免残留新 GPG 指纹 + 旧 `ssh` 格式撕裂态。
    set_global_git_configuration(
        &base_runner,
        &[
            ("user.signingkey".to_owned(), Some("OLD_SSH_KEY".to_owned())),
            ("gpg.format".to_owned(), Some("ssh".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect("seed global signing config");

    let wrapper_dir = home.directory.join("bin");
    std::fs::create_dir_all(&wrapper_dir).expect("create wrapper dir");
    let fail_format_git = wrapper_dir.join("fail-global-format-git");
    let fail_format_script = format!(
        "#!/bin/sh\n\
set -eu\n\
for arg in \"$@\"; do\n\
    if [ \"$arg\" = \"gpg.format\" ]; then\n\
        echo 'simulated global format failure' >&2\n\
        exit 2\n\
    fi\n\
done\n\
exec '{}' \"$@\"\n",
        real_git.replace('\'', "'\\''"),
    );
    std::fs::write(&fail_format_git, fail_format_script).expect("write fail-format wrapper");
    std::fs::set_permissions(&fail_format_git, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fail-format wrapper");

    let fail_format_runner = base_runner.clone().with_fixed_settings(LocalGitSettings {
        git_executable: fail_format_git.to_string_lossy().into_owned(),
        ..LocalGitSettings::default()
    });

    let err = set_global_git_configuration(
        &fail_format_runner,
        &[
            (
                "user.signingkey".to_owned(),
                Some("NEW_GPG_FINGERPRINT".to_owned()),
            ),
            ("gpg.format".to_owned(), Some("openpgp".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect_err("second global key failure must fail batch");
    assert!(matches!(err, ConfigurationError::Execution(_)));

    let after_signing_fail = read_global_git_configuration(&base_runner, cancel.clone())
        .await
        .expect("read global config after signing rollback");
    assert_eq!(
        after_signing_fail.signing_key.as_deref(),
        Some("OLD_SSH_KEY")
    );
    assert_eq!(after_signing_fail.signing_format, Some(SigningFormat::Ssh));

    // 2. 先删 `gpg.openpgp.program` 后写 `gpg.program` 失败时须恢复原 `gpg.openpgp.program`，不得永久丢失。
    set_global_git_configuration(
        &base_runner,
        &[
            ("gpg.program".to_owned(), Some("/opt/legacy/gpg".to_owned())),
            (
                "gpg.openpgp.program".to_owned(),
                Some("/opt/openpgp/gpg".to_owned()),
            ),
        ],
        cancel.clone(),
    )
    .await
    .expect("seed global gpg program config");

    let fail_program_git = wrapper_dir.join("fail-global-program-git");
    let fail_program_script = format!(
        "#!/bin/sh\n\
set -eu\n\
for arg in \"$@\"; do\n\
    if [ \"$arg\" = \"gpg.program\" ]; then\n\
        echo 'simulated global program failure' >&2\n\
        exit 2\n\
    fi\n\
done\n\
exec '{}' \"$@\"\n",
        real_git.replace('\'', "'\\''"),
    );
    std::fs::write(&fail_program_git, fail_program_script).expect("write fail-program wrapper");
    std::fs::set_permissions(&fail_program_git, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fail-program wrapper");

    let fail_program_runner = base_runner.clone().with_fixed_settings(LocalGitSettings {
        git_executable: fail_program_git.to_string_lossy().into_owned(),
        ..LocalGitSettings::default()
    });

    let program_err = set_global_git_configuration(
        &fail_program_runner,
        &[
            ("gpg.openpgp.program".to_owned(), None),
            ("gpg.program".to_owned(), Some("/opt/new/gpg".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect_err("second gpg.program write failure must fail batch");
    assert!(matches!(program_err, ConfigurationError::Execution(_)));

    let after_program_fail = read_global_git_configuration(&base_runner, cancel.clone())
        .await
        .expect("read global config after program rollback");
    assert_eq!(
        after_program_fail.gpg_openpgp_program.as_deref(),
        Some("/opt/openpgp/gpg")
    );
    assert_eq!(
        after_program_fail.gpg_program.as_deref(),
        Some("/opt/legacy/gpg")
    );
    assert_eq!(
        after_program_fail.effective_gpg_program.as_deref(),
        Some("/opt/openpgp/gpg")
    );

    // 3. 尚未创建 `.gitconfig` 的空白主目录中多键批写第二项失败时，须清除首项并返回错误。
    let fresh_home = IsolatedHome::new();
    let fresh_base_runner = fresh_home.runner();
    let fresh_fail_runner = fresh_base_runner
        .clone()
        .with_fixed_settings(LocalGitSettings {
            git_executable: fail_format_git.to_string_lossy().into_owned(),
            ..LocalGitSettings::default()
        });

    let fresh_err = set_global_git_configuration(
        &fresh_fail_runner,
        &[
            ("user.signingkey".to_owned(), Some("TEMP_KEY".to_owned())),
            ("gpg.format".to_owned(), Some("openpgp".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect_err("second entry failure on fresh home must fail");
    assert!(matches!(fresh_err, ConfigurationError::Execution(_)));

    let fresh_after = read_global_git_configuration(&fresh_base_runner, cancel)
        .await
        .expect("read fresh global config after rollback");
    assert_eq!(fresh_after.signing_key, None);
    assert_eq!(fresh_after.signing_format, None);
}

#[cfg(unix)]
#[tokio::test]
async fn rollback_preserves_multivalue_order_and_stops_on_connection_error() {
    use std::os::unix::fs::PermissionsExt;

    let repo = TempGitRepo::new();
    let base_runner = repo.runner();
    let cancel = CancelToken::new();
    let real_git = find_git_executable();

    // 1. 预置多值键，验证第二项失败回滚后原多值按原有顺序完整恢复。
    for value in ["first-value", "second-value"] {
        base_runner
            .run(
                &[
                    "config".to_owned(),
                    "--local".to_owned(),
                    "--add".to_owned(),
                    "spooky.multi".to_owned(),
                    value.to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("seed multi value");
    }

    let wrapper_dir = repo.path().join(".spooky-rollback-edges");
    std::fs::create_dir_all(&wrapper_dir).expect("create wrapper dir");
    let fail_second_git = wrapper_dir.join("fail-second-git");
    let fail_second_script = format!(
        "#!/bin/sh\n\
set -eu\n\
for arg in \"$@\"; do\n\
    if [ \"$arg\" = \"spooky.failkey\" ]; then\n\
        echo 'simulated second key failure' >&2\n\
        exit 2\n\
    fi\n\
done\n\
exec '{}' \"$@\"\n",
        real_git.replace('\'', "'\\''"),
    );
    std::fs::write(&fail_second_git, fail_second_script).expect("write fail-second wrapper");
    std::fs::set_permissions(&fail_second_git, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fail-second wrapper");

    let fail_second_runner = base_runner.clone().with_fixed_settings(LocalGitSettings {
        git_executable: fail_second_git.to_string_lossy().into_owned(),
        ..LocalGitSettings::default()
    });

    let err = set_local_configs(
        &fail_second_runner,
        &[
            ("spooky.multi".to_owned(), Some("replaced".to_owned())),
            ("spooky.failkey".to_owned(), Some("boom".to_owned())),
        ],
        cancel.clone(),
    )
    .await
    .expect_err("second entry must fail");
    assert!(matches!(err, ConfigurationError::Execution(_)));

    let restored_multi = base_runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "--get-all".to_owned(),
                "spooky.multi".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("read restored multi values");
    let multi_lines: Vec<&str> = std::str::from_utf8(&restored_multi)
        .expect("utf8")
        .lines()
        .collect();
    assert_eq!(multi_lines, vec!["first-value", "second-value"]);

    // 2. 回滚中某键 `--unset-all` 遭遇连接中断时立即中止剩余键的回滚请求。
    let unset_log = wrapper_dir.join("disconnect-unset.log");
    let disconnect_git = wrapper_dir.join("disconnect-rollback-git");
    let disconnect_script = format!(
        "#!/bin/sh\n\
set -eu\n\
has_unset=0\n\
key=''\n\
for arg in \"$@\"; do\n\
    if [ \"$arg\" = \"--unset-all\" ]; then has_unset=1; fi\n\
    if [ \"$arg\" = \"spooky.k1\" ] || [ \"$arg\" = \"spooky.k2\" ] || [ \"$arg\" = \"spooky.k3\" ]; then key=\"$arg\"; fi\n\
done\n\
if [ \"$key\" = \"spooky.k3\" ]; then\n\
    echo 'simulated k3 write failure' >&2\n\
    exit 2\n\
fi\n\
if [ \"$has_unset\" = \"1\" ]; then\n\
    printf '%s\\n' \"$key\" >> '{}'\n\
    if [ \"$key\" = \"spooky.k2\" ]; then\n\
        echo 'fatal: connection reset by peer' >&2\n\
        exit 128\n\
    fi\n\
fi\n\
exec '{}' \"$@\"\n",
        unset_log.to_string_lossy().replace('\'', "'\\''"),
        real_git.replace('\'', "'\\''"),
    );
    std::fs::write(&disconnect_git, disconnect_script).expect("write disconnect wrapper");
    std::fs::set_permissions(&disconnect_git, std::fs::Permissions::from_mode(0o755))
        .expect("chmod disconnect wrapper");

    let disconnect_runner = base_runner.clone().with_fixed_settings(LocalGitSettings {
        git_executable: disconnect_git.to_string_lossy().into_owned(),
        ..LocalGitSettings::default()
    });

    let disconnect_err = set_local_configs(
        &disconnect_runner,
        &[
            ("spooky.k1".to_owned(), Some("v1".to_owned())),
            ("spooky.k2".to_owned(), Some("v2".to_owned())),
            ("spooky.k3".to_owned(), Some("v3".to_owned())),
        ],
        cancel,
    )
    .await
    .expect_err("k3 failure must fail batch");
    assert!(matches!(disconnect_err, ConfigurationError::Execution(_)));

    // 逆序回滚 `spooky.k2` 遭遇连接中断时立即中止，跳过对 `spooky.k1` 的 `--unset-all`。
    let recorded_unsets = std::fs::read_to_string(&unset_log).expect("read unset log");
    let unset_keys: Vec<&str> = recorded_unsets.lines().collect();
    assert_eq!(unset_keys, vec!["spooky.k2"]);
}
