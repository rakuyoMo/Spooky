//! `svn` 模块跨平台单元测试（不依赖外部安装 `svn`）。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink,
};
use crate::git::test_support::TempGitRepo;
use crate::git::{GitLocation, GitRunner, GitRuntime, LocalGitSettings};
use crate::process::OutputMode;
use crate::runtime::{CancelToken, runtime};
use crate::ssh::{SshConfig, SshRuntime, WrapperBundle};

use super::command::{normalize_url, require_available, run};
use super::publish::{
    begin_publish, parse_git_svn_id_trailer, parse_publish_preview, pending_publish,
};
use super::service::{clean_branch, config_entries, pending_remote, remotes};
use super::{REF, SvnFailure, SvnMapping, SvnPublishPlan};

/// 构造用于测试远端分支判断的未连接远端执行器（不实际建立 SSH 会话）。
fn dummy_remote_runner() -> GitRunner {
    let git_runtime = Arc::new(GitRuntime::new());
    let wrapper = WrapperBundle {
        filename: "spooky-test-wrapper".to_owned(),
        source: Vec::new(),
    };

    let ssh_runtime = Arc::new(SshRuntime::new(wrapper));
    let conn = ssh_runtime.connection("test-host", "/remote/repo", SshConfig::default());

    GitRunner::new_remote(
        GitLocation::Remote {
            host: "test-host".to_owned(),
            path: "/remote/repo".to_owned(),
        },
        conn,
        git_runtime,
    )
}

#[test]
fn normalize_url_covers_schemes_auth_paths_and_rejections() {
    assert_eq!(normalize_url("", false), None);
    assert_eq!(normalize_url("   ", false), None);
    assert_eq!(normalize_url("https://example.com/svn trunk", false), None);
    assert_eq!(normalize_url("https://example.com/svn?p=1", false), None);
    assert_eq!(normalize_url("https://example.com/svn?", false), None);
    assert_eq!(normalize_url("https://example.com/svn#frag", false), None);
    assert_eq!(normalize_url("https://example.com/svn#", false), None);
    assert_eq!(normalize_url("ftp://example.com/svn", false), None);
    assert_eq!(normalize_url("https://example.com/svn\n", false), None);

    // 非展示模式拒绝携带密码（包括空密码），保留仅用户名；展示模式剥离完整 userinfo。
    assert_eq!(
        normalize_url("https://alice:secret@Example.COM/svn/", false),
        None
    );
    assert_eq!(
        normalize_url("https://alice:@Example.COM/svn/", false),
        None
    );
    assert_eq!(
        normalize_url("https://alice:secret@Example.COM/svn/", true).as_deref(),
        Some("https://example.com/svn")
    );
    assert_eq!(
        normalize_url("svn+ssh://alice@Example.COM/svn/trunk/", false).as_deref(),
        Some("svn+ssh://alice@example.com/svn/trunk")
    );
    assert_eq!(
        normalize_url("svn+ssh://alice@Example.COM/svn/trunk/", true).as_deref(),
        Some("svn+ssh://example.com/svn/trunk")
    );

    // `file` 协议要求绝对路径，无 host 时补全 `file:///`。
    assert_eq!(
        normalize_url("file:///tmp/svn-repo/", false).as_deref(),
        Some("file:///tmp/svn-repo")
    );
    assert_eq!(
        normalize_url("file:/tmp/svn-repo/", false).as_deref(),
        Some("file:///tmp/svn-repo")
    );
    assert_eq!(
        normalize_url("file://LocalHost/tmp/svn-repo/", false).as_deref(),
        Some("file://localhost/tmp/svn-repo")
    );
    assert_eq!(
        normalize_url("file:///", false).as_deref(),
        Some("file:///")
    );
    assert_eq!(normalize_url("file://", false), None);
    assert_eq!(normalize_url("file://relative", false), None);
    assert_eq!(normalize_url("file:relative", false), None);

    // 非 `file` 协议要求非空 host，保留根路径 `/` 与百分号编码 `%2F`，支持 IPv6 与小写化。
    assert_eq!(normalize_url("https:///tmp/repo", false), None);
    assert_eq!(normalize_url("http:/tmp/repo", false), None);
    assert_eq!(
        normalize_url("HTTPS://Example.COM/", false).as_deref(),
        Some("https://example.com/")
    );
    assert_eq!(
        normalize_url("HTTPS://Example.COM", false).as_deref(),
        Some("https://example.com")
    );
    assert_eq!(
        normalize_url("https://Example.COM/svn/branch%2F1///", false).as_deref(),
        Some("https://example.com/svn/branch%2F1")
    );
    assert_eq!(
        normalize_url("https://Example.COM/svn/branch%2F", false).as_deref(),
        Some("https://example.com/svn/branch%2F")
    );
    assert_eq!(
        normalize_url("http://[2001:DB8::1]:8080/svn/", false).as_deref(),
        Some("http://[2001:db8::1]:8080/svn")
    );
    assert_eq!(normalize_url("http://a@b@example.com/svn", false), None);
    assert_eq!(normalize_url("https://example.com:abc/svn", false), None);
    assert_eq!(normalize_url("https://example.com/bad%2G", false), None);
}

#[test]
fn config_entries_handles_dotted_names_spaces_and_malformed_records() {
    let data = b"svn-remote.site.dev.fetch\napp trunk:refs/remotes/svn/trunk\0\
                 svn-remote.site.dev.branches\napp branches/*:refs/remotes/svn/*\0";

    let entries = config_entries(data).expect("valid config entries");

    assert_eq!(
        entries,
        vec![
            (
                "site.dev".to_owned(),
                "fetch".to_owned(),
                "app trunk:refs/remotes/svn/trunk".to_owned(),
            ),
            (
                "site.dev".to_owned(),
                "branches".to_owned(),
                "app branches/*:refs/remotes/svn/*".to_owned(),
            ),
        ]
    );

    assert_eq!(config_entries(b"").expect("empty config"), Vec::new());

    assert_eq!(
        config_entries(b"svn-remote.site.dev.fetch\0"),
        Err(SvnFailure::Target)
    );
    assert_eq!(
        config_entries(b"remote.origin.url\nhttps://example.com\0"),
        Err(SvnFailure::Target)
    );
    assert_eq!(
        config_entries(b"svn-remote..url\nhttps://example.com\0"),
        Err(SvnFailure::Target)
    );
    assert_eq!(
        config_entries(b"svn-remote.nodot\nvalue\0"),
        Err(SvnFailure::Target)
    );
}

#[test]
fn parse_publish_preview_parses_valid_and_rejects_malformed() {
    let hash_a = "a".repeat(40);
    let hash_b = "b".repeat(40);
    let valid = format!(
        "Committing to svn://example.invalid/svn/trunk ...\n\
         diff-tree {hash_a}~1 {hash_a}\n\
         \tM\ttracked.txt\n\
         diff-tree {hash_b}~1 {hash_b}\n"
    );

    let (url, commits) = parse_publish_preview(valid.as_bytes()).expect("valid preview");
    assert_eq!(url, "svn://example.invalid/svn/trunk");
    assert_eq!(commits, vec![hash_a.clone(), hash_b]);

    let extra_bad = format!("{valid}diff-tree bad record\n");
    assert_eq!(
        parse_publish_preview(extra_bad.as_bytes()),
        Err(SvnFailure::Target)
    );

    let wrong_parent = format!(
        "Committing to svn://example.invalid/svn/trunk ...\n\
         diff-tree {hash_a}~2 {hash_a}\n"
    );
    assert_eq!(
        parse_publish_preview(wrong_parent.as_bytes()),
        Err(SvnFailure::Target)
    );

    let missing_ellipsis = "Committing to svn://example.invalid/svn/trunk\n";
    assert_eq!(
        parse_publish_preview(missing_ellipsis.as_bytes()),
        Err(SvnFailure::Target)
    );

    let duplicate_targets = "Committing to svn://a ...\nCommitting to svn://b ...\n";
    assert_eq!(
        parse_publish_preview(duplicate_targets.as_bytes()),
        Err(SvnFailure::Target)
    );
}

#[test]
fn svn_mapping_contains_exact_and_single_wildcard() {
    let exact = SvnMapping {
        path: "trunk".to_owned(),
        reference: "refs/remotes/svn/trunk".to_owned(),
    };

    assert!(exact.contains("refs/remotes/svn/trunk"));
    assert!(!exact.contains("refs/remotes/svn/trunk/extra"));

    let wildcard = SvnMapping {
        path: "branches/*".to_owned(),
        reference: "refs/remotes/svn/*".to_owned(),
    };

    assert!(wildcard.contains("refs/remotes/svn/dev"));
    assert!(!wildcard.contains("refs/remotes/svn/"));
    assert!(!wildcard.contains("refs/heads/main"));

    let middle = SvnMapping {
        path: "tags/*/rel".to_owned(),
        reference: "refs/remotes/svn/tags/*/rel".to_owned(),
    };

    assert!(middle.contains("refs/remotes/svn/tags/v1/rel"));
    assert!(!middle.contains("refs/remotes/svn/tags//rel"));
}

#[test]
fn parse_git_svn_id_trailer_validates_and_normalizes() {
    assert_eq!(
        parse_git_svn_id_trailer(
            "git-svn-id: https://alice:secret@Example.COM/svn/trunk/@42 1234abcd-5678-90ef-1234-567890abcdef"
        ),
        Some(("https://example.com/svn/trunk".to_owned(), 42))
    );

    assert_eq!(
        parse_git_svn_id_trailer("git-svn-id: svn+ssh://alice@Host.Local/svn/@7 abcd-ef01"),
        Some(("svn+ssh://host.local/svn".to_owned(), 7))
    );

    assert_eq!(parse_git_svn_id_trailer("git-svn-id: @7 abcd"), None);
    assert_eq!(
        parse_git_svn_id_trailer("git-svn-id: https://example.com/svn@abc abcd"),
        None
    );
    assert_eq!(
        parse_git_svn_id_trailer("git-svn-id: https://example.com/svn@7 not_hex"),
        None
    );
    assert_eq!(
        parse_git_svn_id_trailer("git-svn-id: https://example.com/svn?q=1@7 abcd"),
        None
    );
    assert_eq!(parse_git_svn_id_trailer("Signed-off-by: Alice"), None);
}

#[test]
fn publish_plan_json_preserves_remote_url_camel_case_key() {
    let plan = SvnPublishPlan {
        url: "https://example.com/svn/trunk".to_owned(),
        remote: "svn".to_owned(),
        remote_url: "https://example.com/svn".to_owned(),
        branch: "refs/heads/main".to_owned(),
        reference: "refs/remotes/svn/trunk".to_owned(),
        mappings: vec![SvnMapping {
            path: "trunk".to_owned(),
            reference: "refs/remotes/svn/trunk".to_owned(),
        }],
        base: "a".repeat(40),
        commits: vec!["b".repeat(40), "c".repeat(40)],
    };

    assert_eq!(plan.count(), 2);

    let json = serde_json::to_value(&plan).expect("serialize SvnPublishPlan");
    assert_eq!(json["remoteURL"], "https://example.com/svn");
    assert!(json.get("remote_url").is_none());

    let decoded: SvnPublishPlan = serde_json::from_value(json).expect("deserialize SvnPublishPlan");
    assert_eq!(decoded, plan);
}

#[test]
fn remotes_isolates_tracked_svn_references_from_git_remotes_and_ignores_remote_repos() {
    let repo = TempGitRepo::new();
    repo.write_file("tracked.txt", b"base\n");
    repo.commit_all("initial");

    let runner = repo.runner();
    let cancel = CancelToken::new();

    runtime().block_on(async {
        let head = String::from_utf8(
            runner
                .run(
                    &["rev-parse".to_owned(), "HEAD".to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("rev-parse HEAD"),
        )
        .expect("utf8 head")
        .trim()
        .to_owned();

        // 配置同命名空间的 `svn-remote`，其中 `trunk` 有 git-svn 元数据目录而 `git-side` 没有。
        for (key, value) in [
            ("svn-remote.svn.url", "https://Example.COM/svn/"),
            ("svn-remote.svn.fetch", "trunk:refs/remotes/svn/trunk"),
            ("svn-remote.svn.branches", "branches/*:refs/remotes/svn/*"),
        ] {
            runner
                .run(
                    &["config".to_owned(), key.to_owned(), value.to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("set svn-remote config");
        }

        for reference in ["refs/remotes/svn/trunk", "refs/remotes/svn/git-side"] {
            runner
                .run(
                    &["update-ref".to_owned(), reference.to_owned(), head.clone()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("create remote ref");
        }

        let svn_dir = repo.path().join(".git/svn/refs/remotes/svn/trunk");
        std::fs::create_dir_all(&svn_dir).expect("create git-svn metadata dir");

        let without_tracked = remotes(&runner, false, cancel.clone())
            .await
            .expect("remotes without tracked");
        assert_eq!(without_tracked.len(), 1);
        assert_eq!(without_tracked[0].id, "svn");
        assert_eq!(without_tracked[0].url, "https://example.com/svn");
        assert!(without_tracked[0].tracked_references.is_empty());

        let with_tracked = remotes(&runner, true, cancel.clone())
            .await
            .expect("remotes with tracked");
        assert_eq!(with_tracked.len(), 1);
        assert_eq!(
            with_tracked[0].tracked_references,
            vec!["refs/remotes/svn/trunk".to_owned()]
        );

        let remote_runner = dummy_remote_runner();
        assert_eq!(
            remotes(&remote_runner, true, cancel.clone())
                .await
                .expect("remote remotes"),
            Vec::new()
        );
        assert_eq!(
            run(
                &remote_runner,
                &["--version".to_owned()],
                OutputMode::Buffered,
                None,
                cancel
            )
            .await,
            Err(SvnFailure::Target)
        );
    });
}

#[test]
fn pending_publish_roundtrip_and_corrupted_blob_rejection() {
    let repo = TempGitRepo::new();
    repo.write_file("tracked.txt", b"base\n");
    repo.commit_all("initial");

    let runner = repo.runner();
    let cancel = CancelToken::new();

    runtime().block_on(async {
        assert_eq!(pending_publish(&runner, cancel.clone()).await, Ok(None));
        assert_eq!(pending_remote(&runner, cancel.clone()).await, Ok(None));

        let head = String::from_utf8(
            runner
                .run(
                    &["rev-parse".to_owned(), "HEAD".to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("HEAD"),
        )
        .expect("utf8 head")
        .trim()
        .to_owned();

        let plan = SvnPublishPlan {
            url: "https://example.com/svn/trunk".to_owned(),
            remote: "svn".to_owned(),
            remote_url: "https://example.com/svn".to_owned(),
            branch: "refs/heads/main".to_owned(),
            reference: "refs/remotes/svn/trunk".to_owned(),
            mappings: vec![SvnMapping {
                path: "trunk".to_owned(),
                reference: "refs/remotes/svn/trunk".to_owned(),
            }],
            base: head.clone(),
            commits: vec![head.clone()],
        };

        let pending = begin_publish(&runner, &plan, cancel.clone())
            .await
            .expect("begin_publish");

        let loaded = pending_publish(&runner, cancel.clone())
            .await
            .expect("read pending_publish")
            .expect("pending record present");
        assert_eq!(loaded, pending);
        assert_eq!(
            pending_remote(&runner, cancel.clone()).await,
            Ok(Some("svn".to_owned()))
        );

        // 写入损坏 JSON 与非法分支前缀时，必须拦截并返回 `SvnFailure::Pending`。
        let bad_blob = String::from_utf8(
            runner
                .run(
                    &[
                        "hash-object".to_owned(),
                        "-w".to_owned(),
                        "--stdin".to_owned(),
                    ],
                    Some(b"{not-valid-json"),
                    cancel.clone(),
                )
                .await
                .expect("write bad blob"),
        )
        .expect("utf8 hash")
        .trim()
        .to_owned();

        runner
            .run(
                &["update-ref".to_owned(), REF.to_owned(), bad_blob],
                None,
                cancel.clone(),
            )
            .await
            .expect("point ref to bad blob");

        assert_eq!(
            pending_publish(&runner, cancel.clone()).await,
            Err(SvnFailure::Pending)
        );
        assert_eq!(
            pending_remote(&runner, cancel).await,
            Err(SvnFailure::Pending)
        );
    });
}

#[test]
fn clean_branch_detects_dirty_worktree_active_operation_and_detached_head() {
    let repo = TempGitRepo::new();
    repo.write_file("tracked.txt", b"base\n");
    repo.commit_all("initial");

    let runner = repo.runner();
    let cancel = CancelToken::new();

    runtime().block_on(async {
        assert_eq!(
            clean_branch(&runner, cancel.clone()).await,
            Ok("refs/heads/main".to_owned())
        );

        // 未跟踪文件应使工作区判定为脏。
        repo.write_file("untracked.txt", b"dirty\n");
        assert_eq!(
            clean_branch(&runner, cancel.clone()).await,
            Err(SvnFailure::Dirty)
        );
        std::fs::remove_file(repo.path().join("untracked.txt")).expect("remove untracked");

        // 进行中的合并状态即使没有工作区改动也应判定为脏。
        let head = runner
            .run(
                &["rev-parse".to_owned(), "HEAD".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("HEAD");
        std::fs::write(repo.path().join(".git/MERGE_HEAD"), head).expect("write MERGE_HEAD");
        assert_eq!(
            clean_branch(&runner, cancel.clone()).await,
            Err(SvnFailure::Dirty)
        );
        std::fs::remove_file(repo.path().join(".git/MERGE_HEAD")).expect("remove MERGE_HEAD");

        // 分离 HEAD 应返回 `SvnFailure::Target`。
        runner
            .run(
                &[
                    "checkout".to_owned(),
                    "--detach".to_owned(),
                    "HEAD".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("detach HEAD");

        assert_eq!(clean_branch(&runner, cancel).await, Err(SvnFailure::Target));
    });
}

/// 捕获诊断日志的内存接收端，用于核对原始 stderr 不会随诊断输出外泄。
#[derive(Default)]
struct RecordingDiagnosticsSink {
    /// 已收到的诊断条目（消息与结构化字段文本）。
    entries: Mutex<Vec<String>>,
}

impl RecordingDiagnosticsSink {
    /// 返回全部已捕获诊断文本的快照。
    fn texts(&self) -> Vec<String> {
        self.entries.lock().expect("diagnostics lock").clone()
    }
}

impl DiagnosticsSink for RecordingDiagnosticsSink {
    fn log(
        &self,
        _category: &str,
        _level: DiagnosticLevel,
        message: &str,
        fields: &[DiagnosticEntry],
    ) {
        let mut combined = message.to_owned();

        for entry in fields {
            let value = match &entry.value {
                DiagnosticField::Public(text) | DiagnosticField::Private(text) => text,
            };

            combined.push(' ');
            combined.push_str(&entry.label);
            combined.push('=');
            combined.push_str(value);
        }

        self.entries
            .lock()
            .expect("diagnostics lock")
            .push(combined);
    }
}

/// 跨平台写出向标准错误打印指定内容并按给定退出码退出的模拟 `git` 可执行文件。
fn write_fake_git(dir: &Path, name: &str, stderr_line: &str, exit_code: i32) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(format!("{name}.sh"));
        let escaped = stderr_line.replace('\'', "'\\''");
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{escaped}' >&2\nexit {exit_code}\n");

        std::fs::write(&path, script.as_bytes()).expect("write fake unix git");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake unix git");
        path
    }

    #[cfg(windows)]
    {
        let path = dir.join(format!("{name}.cmd"));
        let script = format!("@echo off\r\necho {stderr_line} 1>&2\r\nexit /b {exit_code}\r\n");

        std::fs::write(&path, script.as_bytes()).expect("write fake windows git");
        path
    }
}

#[test]
fn svn_command_classifies_failures_and_redacts_raw_stderr() {
    let repo = TempGitRepo::new();
    let script_dir = repo.path().join(".git/fake-svn-git");
    std::fs::create_dir_all(&script_dir).expect("create script dir");

    let secret = "secret-svn-credential-99";

    let cases = [
        (
            "cert-keyword",
            format!("Server Certificate verify failed {secret}"),
            SvnFailure::Certificate,
        ),
        (
            "cert-e230001",
            format!("svn: E230001: Unable to connect {secret}"),
            SvnFailure::Certificate,
        ),
        (
            "cert-e170001-ssl",
            format!("svn: E170001: Server SSL handshake failed {secret}"),
            SvnFailure::Certificate,
        ),
        (
            "auth-keyword",
            format!("Authentication failed for {secret}"),
            SvnFailure::Authentication,
        ),
        (
            "auth-e170001",
            format!("svn: E170001: Authorization failed {secret}"),
            SvnFailure::Authentication,
        ),
        (
            "auth-e215004",
            format!("svn: E215004: No more credentials {secret}"),
            SvnFailure::Authentication,
        ),
        (
            "auth-forbidden",
            format!("HTTP 403 Forbidden bad password {secret}"),
            SvnFailure::Authentication,
        ),
        (
            "generic-command",
            format!("svn: E155000: working copy locked {secret}"),
            SvnFailure::Command,
        ),
    ];

    let diagnostics = Arc::new(RecordingDiagnosticsSink::default());
    let runtime_with_logs = Arc::new(GitRuntime::with_diagnostics(
        Arc::clone(&diagnostics) as Arc<dyn DiagnosticsSink>
    ));

    runtime().block_on(async {
        for (name, stderr_line, expected) in &cases {
            let executable = write_fake_git(&script_dir, name, stderr_line, 1);

            let fake_runner = GitRunner::new_local(repo.path_str(), Arc::clone(&runtime_with_logs))
                .with_fixed_settings(LocalGitSettings {
                    git_executable: executable.to_string_lossy().into_owned(),
                    ..LocalGitSettings::default()
                });

            let err = run(
                &fake_runner,
                &["fetch".to_owned()],
                OutputMode::Buffered,
                None,
                CancelToken::new(),
            )
            .await
            .expect_err("failing svn command should return SvnFailure");

            assert_eq!(err, *expected, "case: {name}");
            assert!(!err.to_string().contains(secret));
            assert!(!format!("{err:?}").contains(secret));

            // 探测不可用时统一降级为 `SvnFailure::Unavailable`。
            assert_eq!(
                require_available(&fake_runner, CancelToken::new()).await,
                Err(SvnFailure::Unavailable)
            );
        }

        // 预先取消的任务直接返回 `SvnFailure::Cancelled`。
        let cancelled = CancelToken::new();
        cancelled.cancel();

        assert_eq!(
            run(
                &repo.runner(),
                &["--version".to_owned()],
                OutputMode::Buffered,
                None,
                cancelled.clone(),
            )
            .await,
            Err(SvnFailure::Cancelled)
        );

        assert_eq!(
            require_available(&repo.runner(), cancelled).await,
            Err(SvnFailure::Cancelled)
        );
    });

    // 确认诊断日志中也不包含任何原始 stderr 或凭据文本。
    let logged = diagnostics.texts();
    assert!(!logged.is_empty());
    assert!(logged.iter().all(|entry| !entry.contains(secret)));
}
