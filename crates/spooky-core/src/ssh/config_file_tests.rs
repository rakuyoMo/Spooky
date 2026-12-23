//! SSH 配置文件解析、编辑、原子写入（含符号链接）与状态管理单元测试。

use std::fs;
use std::path::{Path, PathBuf};

use crate::foundation::random_bytes;

use super::*;

/// 测试用临时目录，析构时自动恢复权限并清理全部测试文件。
struct TempTestDir {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempTestDir {
    /// 在系统临时目录下创建唯一子目录。
    fn create(prefix: &str) -> Self {
        let bytes = random_bytes(8).expect("random bytes for temp dir");
        let mut suffix = String::with_capacity(bytes.len() * 2);

        for byte in bytes {
            suffix.push_str(&format!("{byte:02x}"));
        }

        let dir = std::env::temp_dir().join(format!("com.rakuyo.spooky.{prefix}.{suffix}"));
        fs::create_dir_all(&dir).expect("create temp test dir");

        Self { path: dir }
    }

    /// 返回目录路径。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o700));
        }

        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn parses_ssh_config_lines_according_to_openssh_rules() {
    assert_eq!(SshConfigLine::parse(""), None);
    assert_eq!(SshConfigLine::parse("   # comment"), None);
    assert_eq!(SshConfigLine::parse("\"Host unclosed"), None);

    let line =
        SshConfigLine::parse("  HostName = \"al ex\" 'two words' a\\ b \"a\\ b\" # tail\u{0C}")
            .expect("valid line");

    assert_eq!(line.keyword, "hostname");
    assert_eq!(line.arguments.len(), 4);
    assert_eq!(line.arguments[0].value, "al ex");
    assert_eq!(line.arguments[1].value, "two words");
    assert_eq!(line.arguments[2].value, "a b");

    // 引号内的反斜杠空格不触发空格转义，原样保留反斜杠
    assert_eq!(line.arguments[3].value, "a\\ b");
}

#[test]
fn lists_only_manageable_single_host_aliases() {
    let file = SshConfigFile::new(concat!(
        "# 全局默认\n",
        "Host *\n",
        "    AddKeysToAgent yes\n",
        "    User fallback\n",
        "\n",
        "# 工作\n",
        "Host work   # 行尾注释\n",
        "\tHostName = 10.0.0.8   # 机房\n",
        "\tuser \"al ex\"\n",
        "\tPort=2222\n",
        "\tIdentityFile \"~/Library/Application Support/k\\\"e\\\\y\"\n",
        "\tIdentityFile ~/.ssh/second\n",
        "\tHostName ignored.example.com\n",
        "\n",
        "\"Host\" quoted\n",
        "    HostName quoted.example.com\n",
        "\n",
        "Host first second\n",
        "    User shared\n",
        "\n",
        "Host *.example.com !skip\n",
        "    User pattern\n",
        "\n",
        "Host bare\n",
        "Match host bare\n",
        "    User matched\n",
        "\n",
        "Host crlf\r\n",
        "    HostName crlf.example.com\r\n",
        "    Port\r\n",
    ));

    assert_eq!(
        file.aliases(),
        vec![
            SshHostAlias {
                alias: "work".to_owned(),
                host_name: "10.0.0.8".to_owned(),
                user: "al ex".to_owned(),
                port: "2222".to_owned(),
                identity_file: "~/Library/Application Support/k\"e\\y".to_owned(),
            },
            SshHostAlias {
                alias: "quoted".to_owned(),
                host_name: "quoted.example.com".to_owned(),
                ..SshHostAlias::default()
            },
            SshHostAlias::new("bare"),
            SshHostAlias {
                alias: "crlf".to_owned(),
                host_name: "crlf.example.com".to_owned(),
                ..SshHostAlias::default()
            },
        ]
    );

    assert!(file.contains_host("second", None));
    assert!(file.contains_host("work", None));
    assert!(!file.contains_host("work", Some(0)));
    assert!(file.contains_host("quoted", Some(0)));
    assert!(!file.contains_host("fallback", None));
}

#[test]
fn replaces_alias_in_place_preserving_unrelated_lines() {
    let mut file = SshConfigFile::new(concat!(
        "# 说明\n",
        "Host *\n",
        "    User fallback\n",
        "\n",
        "# 工作\n",
        "Host work   # 行尾注释\n",
        "\tHostName = 10.0.0.8   # 机房\n",
        "\tProxyJump bastion\n",
        "\tuser alex\n",
        "\tIdentityFile \"~/.ssh/work key\"\n",
        "\n",
        "Host other\n",
        "    HostName other.example.com\n",
        "    User first\n",
        "    User second\n",
    ));

    file.replace(
        0,
        &SshHostAlias {
            alias: "office".to_owned(),
            host_name: "10.0.0.9".to_owned(),
            user: String::new(),
            port: "2200".to_owned(),
            identity_file: "~/.ssh/work key".to_owned(),
        },
    );

    file.replace(
        1,
        &SshHostAlias {
            alias: "other".to_owned(),
            host_name: "other.example.com".to_owned(),
            user: "changed".to_owned(),
            port: String::new(),
            identity_file: String::new(),
        },
    );

    file.replace(2, &SshHostAlias::new("missing"));

    assert_eq!(
        file.text(),
        concat!(
            "# 说明\n",
            "Host *\n",
            "    User fallback\n",
            "\n",
            "# 工作\n",
            "Host office   # 行尾注释\n",
            "\tHostName = 10.0.0.9   # 机房\n",
            "\tPort 2200\n",
            "\tProxyJump bastion\n",
            "\tIdentityFile \"~/.ssh/work key\"\n",
            "\n",
            "Host other\n",
            "    HostName other.example.com\n",
            "    User changed\n",
            "    User second\n",
        )
    );

    let mut bare = SshConfigFile::new("Host bare");

    bare.replace(
        0,
        &SshHostAlias {
            alias: "bare".to_owned(),
            host_name: "h".to_owned(),
            user: "u".to_owned(),
            port: "22".to_owned(),
            identity_file: "~/k".to_owned(),
        },
    );

    assert_eq!(
        bare.text(),
        "Host bare\n    HostName h\n    User u\n    Port 22\n    IdentityFile ~/k"
    );
}

#[test]
fn removes_blocks_and_collapses_surrounding_blank_lines() {
    let cases = [
        (
            "Host a\n  x 1\n\n# 关于 b\nHost b\n  # 段内\n  y 2\n  # 段尾\n\nHost c\n  z 3\n",
            1,
            "Host a\n  x 1\n\n# 关于 b\n  # 段尾\n\nHost c\n  z 3\n",
        ),
        (
            "Host a\n  x 1\n\nHost b\n  y 2\n\nHost c\n  z 3\n",
            1,
            "Host a\n  x 1\n\nHost c\n  z 3\n",
        ),
        ("Host a\n  x 1\n\nHost b\n  y 2\n", 1, "Host a\n  x 1\n"),
        ("Host a\n  x 1\n\nHost b\n  y 2\n", 0, "Host b\n  y 2\n"),
        ("Host a\n  x 1\n", 0, ""),
        (
            "Host a\n  x 1\nHost b\n  y 2\nHost c\n  z 3",
            1,
            "Host a\n  x 1\nHost c\n  z 3",
        ),
        ("Host a\n  x 1\nMatch all\n  y 2\n", 0, "Match all\n  y 2\n"),
        ("Host a\nHost b\n  y 2\n", 0, "Host b\n  y 2\n"),
        ("Host a\n  x 1\n", 1, "Host a\n  x 1\n"),
    ];

    for (text, index, expected) in cases {
        let mut file = SshConfigFile::new(text);
        file.remove(index);
        assert_eq!(file.text(), expected, "failed for input: {text:?}");
    }
}

#[test]
fn adds_blocks_before_general_sections_or_at_eof() {
    let alias = SshHostAlias {
        alias: "new".to_owned(),
        host_name: "203.0.113.10".to_owned(),
        user: String::new(),
        port: String::new(),
        identity_file: "~/my keys/k\"1".to_owned(),
    };

    let cases = [
        (
            "",
            "Host new\n    HostName 203.0.113.10\n    IdentityFile \"~/my keys/k\\\"1\"\n",
            0,
        ),
        (
            "Host a\n  x 1",
            "Host a\n  x 1\n\nHost new\n    HostName 203.0.113.10\n    IdentityFile \"~/my keys/k\\\"1\"\n",
            1,
        ),
        (
            "# 说明\n\n",
            "# 说明\n\nHost new\n    HostName 203.0.113.10\n    IdentityFile \"~/my keys/k\\\"1\"\n",
            0,
        ),
        (
            "Host a\n  x 1\n\n# 默认\nHost *\n  y 2\n",
            "Host a\n  x 1\n\nHost new\n    HostName 203.0.113.10\n    IdentityFile \"~/my keys/k\\\"1\"\n\n# 默认\nHost *\n  y 2\n",
            1,
        ),
        (
            "Host a\n  x 1\nMatch all\n  y 2\n\nHost b",
            "Host a\n  x 1\n\nHost new\n    HostName 203.0.113.10\n    IdentityFile \"~/my keys/k\\\"1\"\n\nMatch all\n  y 2\n\nHost b",
            1,
        ),
        (
            "Host *.example.com !a\n  y 2\n",
            "Host new\n    HostName 203.0.113.10\n    IdentityFile \"~/my keys/k\\\"1\"\n\nHost *.example.com !a\n  y 2\n",
            0,
        ),
    ];

    for (text, expected, expected_index) in cases {
        let mut file = SshConfigFile::new(text);
        let index = file.add(&alias);
        assert_eq!(index, expected_index, "index mismatch for {text:?}");
        assert_eq!(file.text(), expected, "text mismatch for {text:?}");
        assert_eq!(
            file.aliases().iter().position(|item| item == &alias),
            Some(expected_index)
        );
    }
}

#[test]
fn validates_alias_fields() {
    let cases = [
        (
            SshHostAlias {
                alias: "driftwood-server".to_owned(),
                host_name: "203.0.113.10".to_owned(),
                user: "alex".to_owned(),
                port: "22".to_owned(),
                identity_file: String::new(),
            },
            None,
        ),
        (
            SshHostAlias {
                alias: "nas".to_owned(),
                identity_file: "~/Library/Application Support/key".to_owned(),
                ..SshHostAlias::default()
            },
            None,
        ),
        (SshHostAlias::new(""), Some(SshHostField::Alias)),
        (
            SshHostAlias::new("-oProxyCommand"),
            Some(SshHostField::Alias),
        ),
        (SshHostAlias::new("two words"), Some(SshHostField::Alias)),
        (SshHostAlias::new("alex@host"), Some(SshHostField::Alias)),
        (
            SshHostAlias::new("*.example.com"),
            Some(SshHostField::Alias),
        ),
        (SshHostAlias::new("host?"), Some(SshHostField::Alias)),
        (SshHostAlias::new("!host"), Some(SshHostField::Alias)),
        (
            SshHostAlias {
                alias: "host".to_owned(),
                host_name: "exam ple.com".to_owned(),
                ..SshHostAlias::default()
            },
            Some(SshHostField::HostName),
        ),
        (
            SshHostAlias {
                alias: "host".to_owned(),
                user: "al\tex".to_owned(),
                ..SshHostAlias::default()
            },
            Some(SshHostField::User),
        ),
        (
            SshHostAlias {
                alias: "host".to_owned(),
                port: "0".to_owned(),
                ..SshHostAlias::default()
            },
            Some(SshHostField::Port),
        ),
        (
            SshHostAlias {
                alias: "host".to_owned(),
                port: "65536".to_owned(),
                ..SshHostAlias::default()
            },
            Some(SshHostField::Port),
        ),
        (
            SshHostAlias {
                alias: "host".to_owned(),
                port: "ssh".to_owned(),
                ..SshHostAlias::default()
            },
            Some(SshHostField::Port),
        ),
        (
            SshHostAlias {
                alias: "host".to_owned(),
                port: "+22".to_owned(),
                ..SshHostAlias::default()
            },
            Some(SshHostField::Port),
        ),
        (
            SshHostAlias {
                alias: "host".to_owned(),
                port: "65535".to_owned(),
                ..SshHostAlias::default()
            },
            None,
        ),
        (
            SshHostAlias {
                alias: "host".to_owned(),
                identity_file: "~/key\nHost *".to_owned(),
                ..SshHostAlias::default()
            },
            Some(SshHostField::IdentityFile),
        ),
        (
            SshHostAlias {
                alias: "host\u{0007}".to_owned(),
                ..SshHostAlias::default()
            },
            Some(SshHostField::Alias),
        ),
    ];

    for (alias, expected) in cases {
        assert_eq!(alias.invalid_field(), expected, "failed for {alias:?}");
    }
}

#[test]
fn read_missing_returns_empty_and_invalid_utf8_fails_cleanly() {
    let dir = TempTestDir::create("ssh-config-read");
    let missing = dir.path().join("nonexistent");
    let read_missing = SshConfigFile::read_from_path(&missing).expect("missing file is empty");
    assert_eq!(read_missing, SshConfigFile::default());

    let bad = dir.path().join("bad-utf8");
    fs::write(&bad, [0xFF, 0xFE]).expect("write invalid utf8");
    let err = SshConfigFile::read_from_path(&bad).expect_err("invalid utf8 must fail");
    assert_eq!(err, SshConfigIoError::InvalidUtf8);
    assert!(!err.to_string().contains("bad-utf8"));
}

#[cfg(unix)]
#[test]
fn write_replaces_symlink_targets_and_preserves_or_applies_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = TempTestDir::create("ssh-config-symlink");

    // 场景 1：已存在目标文件的符号链接，保留既有 0o640 权限且不覆写符号链接本身
    let real_file = dir.path().join("real_config");
    fs::write(&real_file, "Host old\n").expect("write real file");
    fs::set_permissions(&real_file, fs::Permissions::from_mode(0o640)).expect("chmod 640");

    let link_existing = dir.path().join("link_existing");
    symlink(&real_file, &link_existing).expect("create symlink to existing file");

    let updated = SshConfigFile::new("Host updated\n    User alice\n");
    updated
        .write_to_path(&link_existing)
        .expect("write through existing symlink");

    assert!(
        fs::symlink_metadata(&link_existing)
            .expect("link meta")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(&real_file).expect("read target"),
        "Host updated\n    User alice\n"
    );
    assert_eq!(
        fs::metadata(&real_file)
            .expect("target meta")
            .permissions()
            .mode()
            & 0o777,
        0o640
    );

    // 场景 2：悬空符号链接指向尚不存在的子目录，只为新目录设 0o700 并为目标设 0o600，已有父目录权限不变
    let pre_dir_mode = fs::metadata(dir.path())
        .expect("dir meta")
        .permissions()
        .mode()
        & 0o777;

    let dangling_target = dir.path().join("new_sub").join("nested").join("config");
    let link_dangling = dir.path().join("link_dangling");
    symlink(&dangling_target, &link_dangling).expect("create dangling symlink");

    let fresh = SshConfigFile::new("Host fresh\n");
    fresh
        .write_to_path(&link_dangling)
        .expect("write through dangling symlink");

    assert!(
        fs::symlink_metadata(&link_dangling)
            .expect("dangling link meta")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(&dangling_target).expect("read dangling target"),
        "Host fresh\n"
    );
    assert_eq!(
        fs::metadata(dir.path().join("new_sub"))
            .expect("new_sub meta")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(dir.path().join("new_sub").join("nested"))
            .expect("nested meta")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&dangling_target)
            .expect("target meta")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(dir.path())
            .expect("dir meta after")
            .permissions()
            .mode()
            & 0o777,
        pre_dir_mode
    );

    // 场景 3：符号链接循环不超过 40 跳即报错且错误消息不泄漏路径
    let loop_a = dir.path().join("loop_a");
    let loop_b = dir.path().join("loop_b");
    symlink(&loop_b, &loop_a).expect("loop a -> b");
    symlink(&loop_a, &loop_b).expect("loop b -> a");

    let loop_err = fresh
        .write_to_path(&loop_a)
        .expect_err("symlink loop must fail");

    let loop_msg = loop_err.to_string();
    assert!(!loop_msg.contains("loop_a"));
    assert!(!loop_msg.contains("loop_b"));
}

#[test]
fn ssh_hosts_state_detects_concurrent_changes_and_io_errors() {
    let dir = TempTestDir::create("ssh-hosts-state");
    let config_path = dir.path().join("config");

    fs::write(
        &config_path,
        "Host first\n    User a\n\nHost second\n    User b\n",
    )
    .expect("seed config");

    let mut state = SshHostsState::new(&config_path);
    state.reload();
    state.set_selection(Some(1));

    let listed_aliases: Vec<String> = state
        .file()
        .aliases()
        .into_iter()
        .map(|a| a.alias)
        .collect();
    assert_eq!(listed_aliases, vec!["first", "second"]);

    // 内容未变化时重新加载保留选中项
    state.reload();
    assert_eq!(state.selection(), Some(1));

    // 外部程序修改了文件，写入基于旧快照的操作必须被拦截
    let listed_text = state.file().text().to_owned();
    let external = "Host second\n    User b\n\nHost third\n    User c\n";
    fs::write(&config_path, external).expect("external write");

    assert!(!state.save_with(&listed_text, |file| file.remove(1)));
    assert_eq!(state.failure(), Some(&SshHostsFailure::Changed));
    assert_eq!(state.selection(), None);
    assert_eq!(
        state
            .file()
            .aliases()
            .into_iter()
            .map(|a| a.alias)
            .collect::<Vec<_>>(),
        vec!["second", "third"]
    );
    assert_eq!(fs::read_to_string(&config_path).unwrap(), external);

    // 再次以过期快照保存仍被拒绝
    assert!(!state.save_with(&listed_text, |file| file.remove(1)));
    assert_eq!(fs::read_to_string(&config_path).unwrap(), external);

    // 基于最新快照保存成功并清掉失败状态
    let current_text = state.file().text().to_owned();
    assert!(state.save_with(&current_text, |file| file.remove(1)));
    assert_eq!(state.failure(), None);
    assert_eq!(
        fs::read_to_string(&config_path).unwrap(),
        "Host second\n    User b\n"
    );

    // 不可写目录导致写出失败时保留原文件内容，且错误信息不泄漏路径
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).expect("chmod 500");

        let snapshot_text = state.file().text().to_owned();

        assert!(!state.save_with(&snapshot_text, |file| {
            file.add(&SshHostAlias::new("fourth"));
        }));

        match state.failure() {
            Some(SshHostsFailure::Write(message)) => {
                assert!(!message.contains(&dir.path().to_string_lossy().into_owned()));
                assert!(!message.contains("fourth"));
            }

            other => panic!("expected Write failure, got {other:?}"),
        }

        assert_eq!(
            state
                .file()
                .aliases()
                .into_iter()
                .map(|a| a.alias)
                .collect::<Vec<_>>(),
            vec!["second"]
        );

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod 700");
    }

    // 文件读不出非 UTF-8 字节时不覆写磁盘文件
    fs::write(&config_path, [0xFF, 0xFE]).expect("write invalid utf8");
    let snapshot_text = state.file().text().to_owned();

    assert!(!state.save_with(&snapshot_text, |file| {
        file.add(&SshHostAlias::new("fourth"));
    }));

    assert!(matches!(state.failure(), Some(SshHostsFailure::Read(_))));
    assert_eq!(fs::read(&config_path).unwrap(), vec![0xFF, 0xFE]);
}

#[cfg(unix)]
#[test]
fn written_config_is_readable_by_openssh_when_available() {
    let ssh_path = Path::new("/usr/bin/ssh");

    if !ssh_path.is_file() {
        return;
    }

    let dir = TempTestDir::create("ssh-config-openssh");
    let config_path = dir.path().join("config");

    let mut file = SshConfigFile::new(
        "Host old\n    HostName = old.example.com # 旧\n\nHost *\n    User fallback\n    ServerAliveInterval 30\n",
    );

    let added = file.add(&SshHostAlias {
        alias: "driftwood-server".to_owned(),
        host_name: "203.0.113.10".to_owned(),
        user: "alex".to_owned(),
        ..SshHostAlias::default()
    });

    file.replace(
        added,
        &SshHostAlias {
            alias: "driftwood-server".to_owned(),
            host_name: "203.0.113.11".to_owned(),
            user: "alex".to_owned(),
            port: "2222".to_owned(),
            identity_file: "~/Library/Application Support/k\"e\\y".to_owned(),
        },
    );

    file.replace(
        0,
        &SshHostAlias {
            alias: "renamed".to_owned(),
            host_name: "new.example.com".to_owned(),
            ..SshHostAlias::default()
        },
    );

    file.write_to_path(&config_path).expect("write ssh config");

    let query = |host: &str| -> std::collections::BTreeMap<String, Vec<String>> {
        let output = std::process::Command::new(ssh_path)
            .args(["-F", &config_path.to_string_lossy(), "-G", host])
            .output()
            .expect("run /usr/bin/ssh -G");

        assert!(output.status.success(), "ssh -G failed for {host}");

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut options = std::collections::BTreeMap::<String, Vec<String>>::new();

        for line in stdout.lines() {
            let mut parts = line.splitn(2, ' ');
            let key = parts.next().unwrap_or_default().to_owned();
            let val = parts.next().unwrap_or_default().to_owned();
            options.entry(key).or_default().push(val);
        }

        options
    };

    let server = query("driftwood-server");
    assert_eq!(
        server.get("hostname"),
        Some(&vec!["203.0.113.11".to_owned()])
    );
    assert_eq!(server.get("user"), Some(&vec!["alex".to_owned()]));
    assert_eq!(server.get("port"), Some(&vec!["2222".to_owned()]));
    assert_eq!(
        server.get("identityfile"),
        Some(&vec!["~/Library/Application Support/k\"e\\y".to_owned()])
    );
    assert_eq!(
        server.get("serveraliveinterval"),
        Some(&vec!["30".to_owned()])
    );

    let renamed = query("renamed");
    assert_eq!(
        renamed.get("hostname"),
        Some(&vec!["new.example.com".to_owned()])
    );
    assert_eq!(renamed.get("user"), Some(&vec!["fallback".to_owned()]));

    let old = query("old");
    assert_eq!(old.get("hostname"), Some(&vec!["old".to_owned()]));
}
