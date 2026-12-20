//! `repository` 模块跨平台单元测试：Git 版本校验、工作区打开与仓库概况读写。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::files::strip_windows_verbatim_prefix;
use crate::git::test_support::{TempGitRepo, build_isolated_git_environment, find_git_executable};
use crate::git::{
    GitError, GitErrorKind, GitExecutionError, GitRunner, GitRuntime, LocalGitSettings,
};
use crate::runtime::CancelToken;

use super::{
    GitVersion, RepositoryOpenError, RepositorySummaryCommit, RepositorySummaryError,
    RepositorySummaryIdentity, open_local_repository, parse_summary_commit, parse_summary_identity,
    repository_description, repository_summary, set_repository_description,
};

#[cfg(unix)]
use super::LocalRepository;

/// 生成唯一临时目录的全局自增计数器。
static TEMP_REPO_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 自动清理的临时目录测试夹具。
struct TempDirGuard {
    /// 规范化后的根目录绝对路径。
    root: PathBuf,
}

impl TempDirGuard {
    /// 创建带唯一后缀的临时目录。
    fn new(prefix: &str) -> Self {
        let seq = TEMP_REPO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw =
            std::env::temp_dir().join(format!("spooky-{prefix}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&raw);
        std::fs::create_dir_all(&raw).expect("create temp dir");

        let canonical = std::fs::canonicalize(&raw).unwrap_or(raw);
        let root = strip_windows_verbatim_prefix(&canonical);

        Self { root }
    }

    /// 返回根目录路径引用。
    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn git_version_parse_covers_vendor_suffixes_comparisons_and_invalid_inputs() {
    assert_eq!(
        GitVersion::parse(b"git version 2.41.0 (Apple Git-200)\n"),
        Some(GitVersion::MINIMUM)
    );
    assert_eq!(
        GitVersion::parse(b"git version 2.47.1.windows.1\r\n"),
        Some(GitVersion {
            major: 2,
            minor: 47,
            patch: 1,
        })
    );

    let old = GitVersion::parse(b"git version 2.9.9\n").expect("valid 2.9.9");
    assert!(old < GitVersion::MINIMUM);

    assert_eq!(GitVersion::parse(b"2.99.0"), None);
    assert_eq!(GitVersion::parse(b"git version 2.41.0bad"), None);
    assert_eq!(GitVersion::parse(b"git version 2.41"), None);
}

#[tokio::test]
async fn open_local_repository_normalizes_root_and_preserves_special_characters() {
    let temp = TempDirGuard::new("repo-open-root");
    let home_dir = temp.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("create home");

    #[cfg(unix)]
    let repo_name = "根目录\n末尾 ";

    #[cfg(windows)]
    let repo_name = "根目录 末尾";

    let root = temp.path().join(repo_name);
    let subdirectory = root.join("子目录");
    std::fs::create_dir_all(&subdirectory).expect("create subdirectory");

    let git = find_git_executable();
    let env = build_isolated_git_environment(&home_dir);

    let init_status = Command::new(&git)
        .current_dir(&root)
        .args(["-c", "init.templateDir=", "init", "-q", "-b", "main"])
        .status()
        .expect("run git init");
    assert!(init_status.success());

    let runtime = Arc::new(GitRuntime::new());
    let settings = LocalGitSettings {
        git_executable: git,
        ..LocalGitSettings::default()
    };

    let direct_runner = GitRunner::new_local(root.to_string_lossy(), Arc::clone(&runtime))
        .with_base_environment(env.clone())
        .with_fixed_settings(settings.clone());

    let sub_runner = GitRunner::new_local(subdirectory.to_string_lossy(), Arc::clone(&runtime))
        .with_base_environment(env.clone())
        .with_fixed_settings(settings.clone());

    let direct = open_local_repository(&direct_runner, CancelToken::new())
        .await
        .expect("open direct root");
    let from_sub = open_local_repository(&sub_runner, CancelToken::new())
        .await
        .expect("open subdirectory");

    assert_eq!(from_sub, direct);
    assert!(direct.path.ends_with(repo_name));

    #[cfg(unix)]
    {
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&subdirectory, &alias).expect("create alias symlink");

        let alias_runner = GitRunner::new_local(alias.to_string_lossy(), Arc::clone(&runtime))
            .with_base_environment(env)
            .with_fixed_settings(settings);

        let opened = open_local_repository(&alias_runner, CancelToken::new())
            .await
            .expect("open symlink alias");

        assert_eq!(opened, LocalRepository { path: direct.path });
    }
}

#[tokio::test]
async fn open_local_repository_reports_git_unavailable_version_and_worktree_failures() {
    let temp = TempDirGuard::new("repo-open-fail");
    let home_dir = temp.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("create home");

    let git = find_git_executable();
    let env = build_isolated_git_environment(&home_dir);
    let runtime = Arc::new(GitRuntime::new());

    // 1. 非仓库目录。
    let non_repo_runner = GitRunner::new_local(temp.path().to_string_lossy(), Arc::clone(&runtime))
        .with_base_environment(env.clone())
        .with_fixed_settings(LocalGitSettings {
            git_executable: git.clone(),
            ..LocalGitSettings::default()
        });

    let not_repo = open_local_repository(&non_repo_runner, CancelToken::new())
        .await
        .expect_err("non-repo must fail");
    assert!(matches!(
        not_repo,
        RepositoryOpenError::Execution(GitExecutionError::Git(GitError {
            kind: GitErrorKind::NotRepository,
            result,
            ..
        })) if result.exit_code() == Some(128)
            && String::from_utf8_lossy(&result.stderr)
                .to_ascii_lowercase()
                .contains("not a git repository")
    ));

    // 2. 缺失路径。
    let missing_path = temp.path().join("missing");
    let missing_runner = GitRunner::new_local(missing_path.to_string_lossy(), Arc::clone(&runtime))
        .with_base_environment(env.clone())
        .with_fixed_settings(LocalGitSettings {
            git_executable: git.clone(),
            ..LocalGitSettings::default()
        });

    let missing_err = open_local_repository(&missing_runner, CancelToken::new())
        .await
        .expect_err("missing path must fail");
    assert!(matches!(
        missing_err,
        RepositoryOpenError::Execution(GitExecutionError::Git(GitError {
            kind: GitErrorKind::PathUnavailable,
            result,
            ..
        })) if result.exit_code() == Some(128)
    ));

    // 3. 显式指定的 Git 可执行文件不存在或不可执行。
    let missing_git = temp.path().join("no-such-git");
    let unavailable_runner =
        GitRunner::new_local(temp.path().to_string_lossy(), Arc::clone(&runtime))
            .with_base_environment(env.clone())
            .with_fixed_settings(LocalGitSettings {
                git_executable: missing_git.to_string_lossy().into_owned(),
                ..LocalGitSettings::default()
            });

    let unavailable_err = open_local_repository(&unavailable_runner, CancelToken::new())
        .await
        .expect_err("missing git binary must fail");
    assert_eq!(
        unavailable_err,
        RepositoryOpenError::GitUnavailable {
            path: missing_git.to_string_lossy().into_owned(),
        }
    );

    // 不可执行文件同样报 `GitUnavailable`。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let non_exec = temp.path().join("plain-file-git");
        std::fs::write(&non_exec, b"not executable").expect("write non-exec");
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644))
            .expect("chmod 0644");

        let non_exec_runner =
            GitRunner::new_local(temp.path().to_string_lossy(), Arc::clone(&runtime))
                .with_base_environment(env.clone())
                .with_fixed_settings(LocalGitSettings {
                    git_executable: non_exec.to_string_lossy().into_owned(),
                    ..LocalGitSettings::default()
                });

        let non_exec_err = open_local_repository(&non_exec_runner, CancelToken::new())
            .await
            .expect_err("non-executable git must fail");
        assert_eq!(
            non_exec_err,
            RepositoryOpenError::GitUnavailable {
                path: non_exec.to_string_lossy().into_owned(),
            }
        );

        // 4. 低版本假 Git 指向不存在的路径时，必须先报 `UnsupportedGitVersion` 并保留 stdout 与 stderr。
        let old_git = temp.path().join("version-git");
        std::fs::write(
            &old_git,
            "#!/bin/sh\nprintf 'git version 2.40.9 (Apple Git-100)\\n'\nprintf 'version diagnostic\\n' >&2\n",
        )
        .expect("write old git");
        std::fs::set_permissions(&old_git, std::fs::Permissions::from_mode(0o700))
            .expect("chmod 0700");

        let old_runner = GitRunner::new_local("/missing-open-target", Arc::clone(&runtime))
            .with_base_environment(env.clone())
            .with_fixed_settings(LocalGitSettings {
                git_executable: old_git.to_string_lossy().into_owned(),
                ..LocalGitSettings::default()
            });

        let unsupported = open_local_repository(&old_runner, CancelToken::new())
            .await
            .expect_err("old git must report UnsupportedGitVersion");

        match unsupported {
            RepositoryOpenError::UnsupportedGitVersion(result) => {
                assert_eq!(result.arguments, vec!["--version"]);
                assert!(String::from_utf8_lossy(&result.stdout).contains("2.40.9"));
                assert_eq!(
                    String::from_utf8_lossy(&result.stderr),
                    "version diagnostic\n"
                );
            }

            other => panic!("expected UnsupportedGitVersion, got {other:?}"),
        }
    }

    // 5. 裸仓库报错 `NotWorkingTree`。
    let bare_dir = temp.path().join("bare.git");
    std::fs::create_dir_all(&bare_dir).expect("create bare dir");

    let bare_init = Command::new(&git)
        .current_dir(&bare_dir)
        .args(["-c", "init.templateDir=", "init", "--bare", "-q"])
        .status()
        .expect("init bare repo");
    assert!(bare_init.success());

    let bare_runner = GitRunner::new_local(bare_dir.to_string_lossy(), runtime)
        .with_base_environment(env)
        .with_fixed_settings(LocalGitSettings {
            git_executable: git,
            ..LocalGitSettings::default()
        });

    let bare_err = open_local_repository(&bare_runner, CancelToken::new())
        .await
        .expect_err("bare repo must fail");
    assert!(matches!(
        bare_err,
        RepositoryOpenError::Execution(GitExecutionError::Git(GitError {
            kind: GitErrorKind::NotWorkingTree,
            result,
            ..
        })) if !result.stderr.is_empty()
    ));
}

#[test]
fn summary_parsers_cover_valid_empty_and_malformed_inputs() {
    assert_eq!(parse_summary_commit(b"").expect("empty commit"), None);
    assert!(matches!(
        parse_summary_commit(b"\xe6\xa0\x87\xe9\xa2\x98"),
        Err(RepositorySummaryError::MalformedOutput(ctx)) if ctx == "last commit"
    ));

    let commit = parse_summary_commit(b"Initial subject\x001700000123\0")
        .expect("parse commit")
        .expect("commit present");
    assert_eq!(
        commit,
        RepositorySummaryCommit {
            subject: "Initial subject".to_owned(),
            timestamp_secs: 1_700_000_123,
        }
    );

    let identity = parse_summary_identity(
        "Ann “A” O'Neil <ann@example.invalid> 1700000000 +0800\n".as_bytes(),
    );
    assert_eq!(
        identity,
        Some(RepositorySummaryIdentity {
            name: "Ann “A” O'Neil".to_owned(),
            email: "ann@example.invalid".to_owned(),
        })
    );
    assert_eq!(parse_summary_identity(b"broken"), None);
}

#[tokio::test]
async fn repository_summary_and_description_work_across_unborn_and_committed_states() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();

    // 1. 未出生分支状态：无提交，本地身份默认在 `TempGitRepo` 中已设置。
    let unborn = repository_summary(&runner, CancelToken::new())
        .await
        .expect("unborn summary");
    assert_eq!(unborn.branch.as_deref(), Some("main"));
    assert_eq!(unborn.last_commit, None);
    assert_eq!(
        unborn.committer,
        Some(RepositorySummaryIdentity {
            name: "Spooky Tester".to_owned(),
            email: "tester@spooky.local".to_owned(),
        })
    );
    assert!(unborn.has_repository_identity);
    assert_eq!(unborn.signing_key, None);
    assert!(unborn.remotes.is_empty());

    // 2. 添加提交、签名密钥与远端配置，并写入自定义描述。
    repo.write_file("README.md", b"hello\n");
    repo.commit_all("首次提交");

    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "user.signingkey".to_owned(),
                "ABCD1234".to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("set signing key");

    runner
        .run(
            &[
                "remote".to_owned(),
                "add".to_owned(),
                "origin".to_owned(),
                "https://example.invalid/team/repo.git".to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("add remote");

    set_repository_description(&runner, "项目描述\n第二行", CancelToken::new())
        .await
        .expect("write description");

    let summary = repository_summary(&runner, CancelToken::new())
        .await
        .expect("committed summary");

    assert_eq!(summary.branch.as_deref(), Some("main"));
    assert_eq!(
        summary.last_commit,
        Some(RepositorySummaryCommit {
            subject: "首次提交".to_owned(),
            timestamp_secs: 1_700_000_000,
        })
    );
    assert_eq!(summary.signing_key.as_deref(), Some("ABCD1234"));
    assert_eq!(summary.description.as_deref(), Some("项目描述\n第二行"));
    assert_eq!(summary.remotes.len(), 1);
    assert_eq!(summary.remotes[0].name, "origin");
    assert_eq!(
        summary.remotes[0].urls,
        vec!["https://example.invalid/team/repo.git"]
    );

    // 3. 空值覆盖描述并再次读取；取消本地身份后 `has_repository_identity` 变为 `false`。
    set_repository_description(&runner, "", CancelToken::new())
        .await
        .expect("overwrite empty description");
    assert_eq!(
        repository_description(&runner, CancelToken::new())
            .await
            .expect("read empty description")
            .as_deref(),
        Some("")
    );

    for key in ["user.name", "user.email"] {
        runner
            .run(
                &[
                    "config".to_owned(),
                    "--local".to_owned(),
                    "--unset-all".to_owned(),
                    key.to_owned(),
                ],
                None,
                CancelToken::new(),
            )
            .await
            .expect("unset local identity");
    }

    let without_local_id = repository_summary(&runner, CancelToken::new())
        .await
        .expect("summary without local identity");
    assert!(!without_local_id.has_repository_identity);
}
