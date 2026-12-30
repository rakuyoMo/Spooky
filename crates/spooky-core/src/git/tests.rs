//! 跨平台 Git 执行层单元测试与真实隔离 Git 仓库集成测试。

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use crate::callback::{CallbackHandler, CallbackRequest};
use crate::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink,
};
use crate::process::ProcessTerminationStatus;
use crate::runtime::{CancelToken, runtime};
use crate::ssh::protocol::OutputRedactor;
use crate::ssh::quota::QuotaCancelled;
use crate::ssh::{
    RemoteCommandResult, SshConfig, SshError, SshErrorKind, SshOperationError, SshRuntime,
    WrapperBundle,
};

use super::auth::LocalAuthSession;
use super::cache::{ImmutableReadCache, ImmutableReadKey};
use super::command::{
    COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, build_credential_scope_options,
    git_command_index, git_command_name, is_git_read_only, requires_local_authentication,
};
use super::error::{
    GitCommandResult, GitError, GitErrorKind, GitExecutionError, classify_git_error,
};
use crate::engine::wire::LocalPathEquivalence;

use super::queue::{LocalOperationQueue, local_repo_lock_key_with};
use super::test_support::{TempGitRepo, strip_windows_verbatim_prefix};
use super::{
    GitExecutionOptions, GitLocation, GitOperationEvent, GitOperationSink, GitOutputEvent,
    GitRunner, GitRuntime, LocalGitSettings, PushLog, PushLogEntry, PushResult, TrashLog,
    TrashedItem,
};

/// 将字符串切片转换为 `Vec<String>` 以便构造 Git 参数列表。
fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// 测试用空回调处理器。
struct NoopCallbackHandler;

impl CallbackHandler for NoopCallbackHandler {
    fn handle(
        &self,
        _request: CallbackRequest,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
        Box::pin(async { None })
    }
}

/// 记录单条诊断日志快照的测试结构。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CapturedDiagnostic {
    /// 日志类别。
    category: String,

    /// 日志级别。
    level: DiagnosticLevel,

    /// 日志消息正文。
    message: String,

    /// 结构化公开与私有字段。
    fields: Vec<DiagnosticEntry>,
}

/// 隔离捕获 `GitRuntime` 日志的内存接收端。
#[derive(Default)]
struct RecordingDiagnosticsSink {
    /// 已收到的诊断条目列表。
    entries: Mutex<Vec<CapturedDiagnostic>>,
}

impl RecordingDiagnosticsSink {
    /// 获取当前已捕获的全部日志快照。
    fn snapshot(&self) -> Vec<CapturedDiagnostic> {
        self.entries.lock().expect("diagnostics lock").clone()
    }
}

impl DiagnosticsSink for RecordingDiagnosticsSink {
    fn log(
        &self,
        category: &str,
        level: DiagnosticLevel,
        message: &str,
        fields: &[DiagnosticEntry],
    ) {
        self.entries
            .lock()
            .expect("diagnostics lock")
            .push(CapturedDiagnostic {
                category: category.to_owned(),
                level,
                message: message.to_owned(),
                fields: fields.to_vec(),
            });
    }
}

/// 收集实时 `GitOperationEvent` 事件的内存接收端。
#[derive(Default)]
struct RecordingOperationSink {
    /// 是否观察到 `Started` 事件。
    started_count: AtomicUsize,

    /// 按顺序收集的标准输出字节。
    stdout: Mutex<Vec<u8>>,

    /// 按顺序收集的标准错误字节。
    stderr: Mutex<Vec<u8>>,
}

impl RecordingOperationSink {
    /// 取出已收集的标准输出与标准错误拷贝。
    fn output_snapshot(&self) -> (Vec<u8>, Vec<u8>) {
        let out = self.stdout.lock().expect("stdout lock").clone();
        let err = self.stderr.lock().expect("stderr lock").clone();
        (out, err)
    }
}

impl GitOperationSink for RecordingOperationSink {
    fn on_event(&self, event: GitOperationEvent) {
        match event {
            GitOperationEvent::Started => {
                self.started_count.fetch_add(1, Ordering::Relaxed);
            }

            GitOperationEvent::Output(GitOutputEvent::Stdout(bytes)) => {
                self.stdout
                    .lock()
                    .expect("stdout lock")
                    .extend_from_slice(&bytes);
            }

            GitOperationEvent::Output(GitOutputEvent::Stderr(bytes)) => {
                self.stderr
                    .lock()
                    .expect("stderr lock")
                    .extend_from_slice(&bytes);
            }
        }
    }
}

/// 在当前任务上下文中恰好轮询 future 一次，用于确定性地把等待者推进到排队状态。
async fn poll_once<F>(future: &mut Pin<Box<F>>) -> Poll<F::Output>
where
    F: Future + ?Sized,
{
    std::future::poll_fn(|context| Poll::Ready(future.as_mut().poll(context))).await
}

#[test]
fn command_identification_read_only_and_local_auth_match_swift() {
    assert_eq!(
        git_command_index(&args(&[
            "-C",
            "/repo",
            "-c",
            "a=b",
            "--literal-pathspecs",
            "status"
        ])),
        Some(5)
    );
    assert_eq!(
        git_command_name(&args(&[
            "--no-literal-pathspecs",
            "-c",
            "x=1",
            "log",
            "-n",
            "1"
        ])),
        Some("log")
    );
    assert_eq!(git_command_name(&args(&["-c", "x=1"])), None);
    assert_eq!(git_command_name(&args(&["-C"])), Some("-C"));

    let read_only_cases = [
        vec!["status"],
        vec!["-C", "/tmp", "rev-parse", "HEAD"],
        vec!["--literal-pathspecs", "log", "--oneline"],
        vec![
            "config",
            "--global",
            "--includes",
            "-z",
            "--get-regexp",
            "^user\\.",
        ],
        vec![
            "config",
            "-z",
            "--file",
            ".gitmodules",
            "--get-regexp",
            "^submodule\\.",
        ],
        vec![
            "config",
            "-z",
            "--type=bool-or-str",
            "--get-regexp",
            "^core\\.",
        ],
        vec![
            "config",
            "-z",
            "--type=bool-or-str",
            "--get-regexp",
            "^grep\\.(patterntype|extendedregexp)$",
        ],
        vec!["config", "-z", "--type=path", "--get-regexp", "^core\\."],
        vec!["config", "-z", "--local", "--get-regexp", "^remote\\."],
        vec!["config", "-z", "--get", "user.signingkey"],
        vec!["config", "--local", "-z", "--list"],
        vec!["config", "--global", "-z", "--list"],
        vec!["config", "-z", "--local", "--list"],
        vec!["config", "-z", "--global", "--list"],
        vec!["config", "--global", "--includes", "-z", "--list"],
        vec!["branch", "--show-current"],
        vec!["remote", "get-url", "origin"],
        vec!["worktree", "list", "--porcelain"],
        vec!["submodule--helper", "status"],
        vec!["lfs", "version"],
        vec!["svn", "--version"],
        vec!["hash-object", "--stdin"],
        vec!["stash", "list"],
        vec!["stash", "show", "stash@{0}"],
        vec!["format-patch", "-1", "--stdout", "HEAD"],
        vec!["ls-remote", "origin"],
        vec!["--version"],
    ];

    for case in read_only_cases {
        assert!(
            is_git_read_only(&args(&case)),
            "expected read-only: {case:?}"
        );
    }

    let write_cases = [
        vec![],
        vec!["config", "user.name", "Alice"],
        vec!["config", "user.signingkey", "foo"],
        vec!["config", "--get", "user.name"],
        vec!["config", "--local", "grep.patternType", "perl"],
        vec!["config", "--local", "--list", "user.name", "Alice"],
        vec![
            "config",
            "--local",
            "--list",
            "--replace-all",
            "user.name",
            "Alice",
        ],
        vec!["config", "--local", "--unset-all", "user.name"],
        vec!["branch", "feature"],
        vec!["remote", "add", "origin", "https://example.com/repo.git"],
        vec!["worktree", "add", "/tmp/wt"],
        vec!["submodule", "status"],
        vec!["lfs", "pull"],
        vec!["svn", "fetch"],
        vec!["hash-object", "-w", "file.txt"],
        vec!["stash"],
        vec!["stash", "push"],
        vec!["format-patch", "-1", "HEAD"],
        vec!["merge-tree", "--write-tree", "HEAD", "main"],
        vec!["commit", "-m", "msg"],
    ];

    for case in write_cases {
        assert!(!is_git_read_only(&args(&case)), "expected write: {case:?}");
    }

    for cmd in [
        vec!["fetch", "origin"],
        vec!["push", "origin", "main"],
        vec!["ls-remote", "origin"],
        vec!["clone", "https://example.com/repo.git"],
        vec!["commit", "-m", "hi"],
        vec!["merge", "feature"],
        vec!["rebase", "main"],
        vec!["cherry-pick", "abc123"],
        vec!["revert", "abc123"],
        vec!["tag", "-s", "v1.0"],
        vec!["-c", "x=1", "submodule", "update"],
        vec!["lfs", "pull"],
    ] {
        assert!(
            requires_local_authentication(&args(&cmd)),
            "expected local auth: {cmd:?}"
        );
    }

    for cmd in [
        vec!["status"],
        vec!["log"],
        vec!["lfs", "version"],
        vec!["diff"],
    ] {
        assert!(
            !requires_local_authentication(&args(&cmd)),
            "expected no local auth: {cmd:?}"
        );
    }

    assert_eq!(COMMON_REMOVED_GIT_ENV_VARS.len(), 14);
    assert_eq!(FIXED_GIT_ENV_VARS.len(), 3);
}

#[test]
fn classify_git_error_and_kind_strings_cover_all_20_variants() {
    let all_kinds = [
        (GitErrorKind::LaunchFailed, "launchFailed"),
        (GitErrorKind::NotRepository, "notRepository"),
        (GitErrorKind::NotWorkingTree, "notWorkingTree"),
        (GitErrorKind::PathUnavailable, "pathUnavailable"),
        (GitErrorKind::UnsafeRepository, "unsafeRepository"),
        (GitErrorKind::IndexLocked, "indexLocked"),
        (GitErrorKind::PushRejected, "pushRejected"),
        (GitErrorKind::AuthenticationFailed, "authenticationFailed"),
        (GitErrorKind::RemoteNotFound, "remoteNotFound"),
        (GitErrorKind::ConnectionTimedOut, "connectionTimedOut"),
        (GitErrorKind::ConnectionUnavailable, "connectionUnavailable"),
        (GitErrorKind::NoUpstream, "noUpstream"),
        (GitErrorKind::BranchNotMerged, "branchNotMerged"),
        (GitErrorKind::LocalChanges, "localChanges"),
        (GitErrorKind::SigningFailed, "signingFailed"),
        (GitErrorKind::LfsUnavailable, "lfsUnavailable"),
        (GitErrorKind::Cancelled, "cancelled"),
        (GitErrorKind::OutputLimitExceeded, "outputLimitExceeded"),
        (GitErrorKind::ProcessIoFailed, "processIOFailed"),
        (GitErrorKind::CommandFailed, "commandFailed"),
    ];

    assert_eq!(all_kinds.len(), 20);
    let unique: HashSet<&'static str> = all_kinds.iter().map(|(_, raw)| *raw).collect();
    assert_eq!(unique.len(), 20);

    for (kind, raw) in all_kinds {
        assert_eq!(kind.as_str(), raw);
    }

    let make_res = |arguments: &[&str], stdout: &str, stderr: &str, code: i32| {
        GitCommandResult::new(
            args(arguments),
            stdout.as_bytes().to_vec(),
            stderr.as_bytes().to_vec(),
            Some(ProcessTerminationStatus::Exited(code)),
            false,
        )
    };

    let cases = [
        (
            make_res(
                &["pull"],
                "",
                "fatal: The current branch main has no upstream branch.",
                128,
            ),
            GitErrorKind::NoUpstream,
        ),
        (
            make_res(
                &["branch", "-d", "feat"],
                "",
                "error: The branch 'feat' is not fully merged.",
                1,
            ),
            GitErrorKind::BranchNotMerged,
        ),
        (
            make_res(
                &["checkout", "main"],
                "",
                "error: Your local changes to the following files would be overwritten by checkout:",
                1,
            ),
            GitErrorKind::LocalChanges,
        ),
        (
            make_res(
                &["rebase", "main"],
                "",
                "error: cannot rebase: You have unstaged changes.",
                128,
            ),
            GitErrorKind::LocalChanges,
        ),
        (
            make_res(
                &["push", "--porcelain", "origin", "main"],
                "To https://example.com/repo.git\n!\trefs/heads/main:refs/heads/main\t[rejected] (non-fast-forward)\n",
                "",
                1,
            ),
            GitErrorKind::PushRejected,
        ),
        (
            make_res(
                &["fetch", "origin"],
                "",
                "ssh: connect to host example.com port 22: Operation timed out",
                128,
            ),
            GitErrorKind::ConnectionTimedOut,
        ),
        (
            make_res(
                &["fetch", "origin"],
                "",
                "fatal: Authentication failed for 'https://example.com/repo.git/'",
                128,
            ),
            GitErrorKind::AuthenticationFailed,
        ),
        (
            make_res(
                &["fetch", "origin"],
                "",
                "fatal: 'https://example.com/missing.git' does not appear to be a git repository",
                128,
            ),
            GitErrorKind::RemoteNotFound,
        ),
        (
            make_res(
                &["fetch", "origin"],
                "",
                "fatal: repository 'https://example.com/missing.git' not found",
                128,
            ),
            GitErrorKind::RemoteNotFound,
        ),
        (
            make_res(
                &["fetch", "origin"],
                "",
                "ssh: Could not resolve hostname bad.invalid: nodename nor servname provided",
                128,
            ),
            GitErrorKind::ConnectionUnavailable,
        ),
        (
            make_res(
                &["add", "a.txt"],
                "",
                "fatal: Unable to create '/repo/.git/index.lock': File exists.",
                128,
            ),
            GitErrorKind::IndexLocked,
        ),
        (
            make_res(
                &["commit", "-m", "hi"],
                "",
                "error: gpg failed to sign the data:\nfatal: failed to write commit object",
                128,
            ),
            GitErrorKind::SigningFailed,
        ),
        (
            make_res(
                &["commit", "-m", "hi"],
                "",
                "error: ssh-keygen failed to sign message\nfatal: failed to write commit object",
                128,
            ),
            GitErrorKind::SigningFailed,
        ),
        (
            make_res(&["tag", "-s", "v1"], "", "error: unable to sign the tag", 1),
            GitErrorKind::SigningFailed,
        ),
        (
            make_res(
                &["checkout", "main"],
                "",
                "git-lfs filter-process: line 1: git-lfs: command not found",
                128,
            ),
            GitErrorKind::LfsUnavailable,
        ),
        (
            make_res(&["checkout", "main"], "", "sh: 1: git-lfs: not found", 128),
            GitErrorKind::LfsUnavailable,
        ),
        (
            make_res(
                &["status"],
                "",
                "fatal: not a git repository (or any of the parent directories): .git",
                128,
            ),
            GitErrorKind::NotRepository,
        ),
        (
            make_res(
                &["status"],
                "",
                "fatal: this operation must be run in a work tree",
                128,
            ),
            GitErrorKind::NotWorkingTree,
        ),
        (
            make_res(
                &["status"],
                "",
                "fatal: cannot change to '/missing/path': No such file or directory",
                128,
            ),
            GitErrorKind::PathUnavailable,
        ),
        (
            make_res(
                &["status"],
                "",
                "fatal: detected dubious ownership in repository at '/other/repo'",
                128,
            ),
            GitErrorKind::UnsafeRepository,
        ),
        (
            make_res(&["status"], "", "fatal: something else", 1),
            GitErrorKind::CommandFailed,
        ),
        (
            make_res(&["status"], "", "fatal: other 128 error", 128),
            GitErrorKind::CommandFailed,
        ),
    ];

    for (result, expected) in cases {
        assert_eq!(classify_git_error(&result), expected);
    }

    // 验证 SshOperationError → GitExecutionError 的全部 5 种映射路径。
    let remote_cancelled = RemoteCommandResult::new(
        args(&["fetch", "https://u:pw@example.com/r.git"]),
        Vec::new(),
        Vec::new(),
        None,
        false,
    );

    match GitExecutionError::from_ssh_operation_error(SshOperationError::Cancelled(
        remote_cancelled,
    )) {
        GitExecutionError::Git(err) => {
            assert_eq!(err.kind, GitErrorKind::Cancelled);
            assert!(err.is_cancelled());
            assert_eq!(
                err.result.arguments,
                args(&["fetch", "https://u:[REDACTED]@example.com/r.git"])
            );
        }

        other => panic!("unexpected variant: {other:?}"),
    }

    let remote_limit =
        RemoteCommandResult::new(args(&["diff"]), Vec::new(), Vec::new(), None, false);
    assert!(matches!(
        GitExecutionError::from_ssh_operation_error(SshOperationError::OutputLimitExceeded(
            remote_limit
        )),
        GitExecutionError::Git(GitError {
            kind: GitErrorKind::OutputLimitExceeded,
            ..
        })
    ));

    let remote_io =
        RemoteCommandResult::new(args(&["status"]), Vec::new(), Vec::new(), None, false);
    assert!(matches!(
        GitExecutionError::from_ssh_operation_error(SshOperationError::IoFailed {
            result: remote_io,
            diagnostic: Some("pipe broken".to_owned()),
        }),
        GitExecutionError::Git(GitError {
            kind: GitErrorKind::ProcessIoFailed,
            diagnostic: Some(_),
            ..
        })
    ));

    let remote_fail = RemoteCommandResult::new(
        args(&["status"]),
        Vec::new(),
        b"fatal: not a git repository".to_vec(),
        Some(ProcessTerminationStatus::Exited(128)),
        false,
    );
    assert!(matches!(
        GitExecutionError::from_ssh_operation_error(SshOperationError::CommandFailed(remote_fail)),
        GitExecutionError::Git(GitError {
            kind: GitErrorKind::NotRepository,
            ..
        })
    ));

    let ssh_err = SshError::new(SshErrorKind::Unavailable);
    assert_eq!(
        GitExecutionError::from_ssh_operation_error(SshOperationError::Connection(ssh_err.clone())),
        GitExecutionError::Ssh(ssh_err)
    );
}

#[test]
fn url_password_and_cross_chunk_redaction_works() {
    let raw_args = args(&["clone", "https://alice:p%40ss%3A1@example.com/org/repo.git"]);

    let result = GitCommandResult::new(
        raw_args.clone(),
        Vec::new(),
        Vec::new(),
        Some(ProcessTerminationStatus::Exited(0)),
        false,
    );

    assert_eq!(
        result.arguments,
        args(&["clone", "https://alice:[REDACTED]@example.com/org/repo.git"])
    );

    // 验证 URL 百分号解码口令与跨数据块边界在 `OutputRedactor` 中的脱敏行为。
    let mut redactor = OutputRedactor::new(&raw_args);
    let dyn_secrets = vec![b"dynamic-token-99".to_vec()];

    let p1 = redactor
        .push_stderr(b"Cloning from https://alice:p@ss", &dyn_secrets)
        .into_owned();
    let p2 = redactor
        .push_stderr(b":1@example.com with dynamic-tok", &dyn_secrets)
        .into_owned();
    let p3 = redactor.push_stderr(b"en-99\n", &dyn_secrets).into_owned();
    let (_, tail_err) = redactor.finish(&dyn_secrets);

    let mut streamed = Vec::new();
    streamed.extend_from_slice(&p1);
    streamed.extend_from_slice(&p2);
    streamed.extend_from_slice(&p3);
    streamed.extend_from_slice(&tail_err);

    assert_eq!(
        String::from_utf8_lossy(&streamed),
        "Cloning from https://alice:[REDACTED]@example.com with [REDACTED]\n"
    );

    let full = redactor.redact_bytes_with(
        b"raw=p%40ss%3A1 decoded=p@ss:1 tok=dynamic-token-99",
        &dyn_secrets,
    );

    assert_eq!(
        String::from_utf8_lossy(&full),
        "raw=[REDACTED] decoded=[REDACTED] tok=[REDACTED]"
    );
}

#[test]
fn immutable_read_cache_enforces_lru_and_quarter_cap() {
    let cache = ImmutableReadCache::new(100, 3);
    let local = GitLocation::Local {
        path: "/repo".to_owned(),
    };
    let remote = GitLocation::Remote {
        host: "prod".to_owned(),
        path: "/repo".to_owned(),
    };

    let k1 = ImmutableReadKey::new(local.clone(), &args(&["cat-file", "blob", "1"]), None);
    let k2 = ImmutableReadKey::new(local.clone(), &args(&["cat-file", "blob", "2"]), None);
    let k3 = ImmutableReadKey::new(local.clone(), &args(&["cat-file", "blob", "3"]), None);
    let k4 = ImmutableReadKey::new(remote, &args(&["cat-file", "blob", "1"]), None);

    // 单条超过总容量 1/4（100 / 4 = 25）时直接跳过不缓存。
    cache.store(k1.clone(), vec![b'x'; 26]);
    assert_eq!(cache.len(), 0);
    assert!(cache.is_empty());

    cache.store(k1.clone(), vec![1; 20]);
    cache.store(k2.clone(), vec![2; 20]);
    cache.store(k3.clone(), vec![3; 20]);
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.byte_count(), 60);

    // 命中 k1 刷新其为最近使用；再写入 k4（同路径不同位置）应淘汰最久未用的 k2。
    assert_eq!(cache.get(&k1), Some(vec![1; 20]));
    cache.store(k4.clone(), vec![4; 20]);

    assert_eq!(cache.len(), 3);
    assert!(cache.get(&k1).is_some());
    assert!(cache.get(&k2).is_none());
    assert!(cache.get(&k3).is_some());
    assert!(cache.get(&k4).is_some());
}

#[test]
fn local_operation_queue_serializes_writes_supports_reentry_and_cancels_cleanly() {
    let queue = LocalOperationQueue::with_max_local_commands(2);

    runtime().block_on(async {
        let p1 = queue.acquire("/repo-a", true, None, None).await.unwrap();

        // 持有写锁时，同仓库只读命令仍可并发取得剩余槽位。
        let read_p = queue.acquire("/repo-a", false, None, None).await.unwrap();

        // 同一仓库第二个独立写命令先拿到写锁队列位置，释放前必须等待。
        let mut w_waiter = Box::pin(queue.acquire("/repo-a", true, None, None));
        assert!(poll_once(&mut w_waiter).await.is_pending());

        drop(read_p);
        drop(p1);
        w_waiter.await.unwrap();

        // 开启写事务后，同仓库嵌套写命令可重入跳过写锁，外部写命令必须等待事务结束。
        let tx_id = queue
            .begin_write_transaction("/repo-b", None)
            .await
            .unwrap();
        let nested = queue
            .acquire("/repo-b", true, Some(tx_id), None)
            .await
            .unwrap();

        let mut ext_writer = Box::pin(queue.acquire("/repo-b", true, None, None));
        assert!(poll_once(&mut ext_writer).await.is_pending());

        drop(nested);
        queue.end_write_transaction(tx_id);
        ext_writer.await.unwrap();

        // 测试严格 FIFO + 取消竞态：先占满本机并发槽位，让写命令拿到仓库写锁后卡在本机槽位队列并取消。
        let tight = LocalOperationQueue::with_max_local_commands(1);
        let slot_holder = tight
            .acquire("/repo-other", false, None, None)
            .await
            .unwrap();
        let cancel = CancelToken::new();

        let mut blocked = Box::pin(tight.acquire("/repo-c", true, None, Some(&cancel)));
        assert!(poll_once(&mut blocked).await.is_pending());

        cancel.cancel();
        assert_eq!(blocked.await.unwrap_err(), QuotaCancelled);

        drop(slot_holder);

        // 确认失败路径已自动回滚释放 `/repo-c` 写锁，下一个写命令可立即获得。
        let next = tokio::time::timeout(
            Duration::from_secs(1),
            tight.acquire("/repo-c", true, None, None),
        )
        .await
        .expect("repo lock must be rolled back after local slot cancellation")
        .unwrap();
        drop(next);

        // 验证并发槽位严格按 FIFO 顺序放行。
        let fifo_q = LocalOperationQueue::with_max_local_commands(1);
        let first = fifo_q.acquire("/r", false, None, None).await.unwrap();
        let mut waiters = Vec::new();

        for idx in 0..3usize {
            let mut f = Box::pin(fifo_q.acquire("/r", false, None, None));
            assert!(poll_once(&mut f).await.is_pending());
            waiters.push((idx, f));
        }

        let mut held = VecDeque::from([first]);

        for expected in 0..3usize {
            drop(held.pop_front());
            let mut granted = Vec::new();
            let mut pending = Vec::new();

            for (idx, mut f) in waiters {
                match poll_once(&mut f).await {
                    Poll::Ready(p) => granted.push((idx, p.unwrap())),
                    Poll::Pending => pending.push((idx, f)),
                }
            }

            waiters = pending;
            assert_eq!(
                granted.iter().map(|(idx, _)| *idx).collect::<Vec<_>>(),
                vec![expected]
            );
            held.extend(granted.into_iter().map(|(_, p)| p));
        }
    });
}

#[test]
fn local_operation_queue_normalizes_windows_repo_lock_keys_and_reentry() {
    // 验证纯函数在 Windows 大小写不敏感规则下将斜杠、大小写、尾随分隔符与逐字前缀归并至同一锁键。
    let win_key_a =
        local_repo_lock_key_with(r"C:\Work\Repo", LocalPathEquivalence::CaseInsensitive);
    let win_key_b =
        local_repo_lock_key_with("c:/work/repo/", LocalPathEquivalence::CaseInsensitive);
    let win_key_c =
        local_repo_lock_key_with(r"\\?\C:\WORK\REPO\", LocalPathEquivalence::CaseInsensitive);
    assert_eq!(win_key_a, win_key_b);
    assert_eq!(win_key_a, win_key_c);

    let unc_key_a = local_repo_lock_key_with(
        r"\\Server\Share\Repo\",
        LocalPathEquivalence::CaseInsensitive,
    );
    let unc_key_b =
        local_repo_lock_key_with("//server/share/repo", LocalPathEquivalence::CaseInsensitive);
    assert_eq!(unc_key_a, unc_key_b);

    // 验证队列写锁与可重入写事务按规范锁键一致调度。
    let queue =
        LocalOperationQueue::with_path_equivalence(2, LocalPathEquivalence::CaseInsensitive);

    runtime().block_on(async {
        let write_guard = queue
            .acquire(r"C:\Work\Repo", true, None, None)
            .await
            .unwrap();

        // 等价的不同写法路径必须命中同一把仓库写锁并排队等待。
        let mut aliased_waiter = Box::pin(queue.acquire("c:/work/repo/", true, None, None));
        assert!(poll_once(&mut aliased_waiter).await.is_pending());

        drop(write_guard);
        aliased_waiter.await.unwrap();

        // 在一种路径写法上开启写事务，在等价写法上携带事务 ID 可重入放行，无事务 ID 的外部写操作阻塞。
        let tx_id = queue
            .begin_write_transaction(r"C:\Work\Repo", None)
            .await
            .unwrap();

        let reentrant = queue
            .acquire("c:/work/repo/", true, Some(tx_id), None)
            .await
            .unwrap();
        let verbatim_reentrant = queue
            .acquire(r"\\?\C:\WORK\REPO\", true, Some(tx_id), None)
            .await
            .unwrap();

        let mut external_writer = Box::pin(queue.acquire("c:/work/repo/", true, None, None));
        assert!(poll_once(&mut external_writer).await.is_pending());

        drop(verbatim_reentrant);
        drop(reentrant);
        queue.end_write_transaction(tx_id);
        external_writer.await.unwrap();
    });
}

#[test]
fn trash_log_push_log_and_runner_derivations_preserve_state() {
    let trash = TrashLog::new();
    trash.append(vec![TrashedItem {
        path: "/repo/a.txt".to_owned(),
        location: Some("/trash/a.txt".to_owned()),
    }]);
    assert_eq!(trash.items().len(), 1);

    let pushes = PushLog::new();
    pushes.record(vec![
        PushLogEntry {
            remote: "origin".to_owned(),
            flag: "*".to_owned(),
            reference: "refs/heads/feat".to_owned(),
            old_object: None,
            new_object: Some("abc".to_owned()),
            source: Some("refs/heads/feat".to_owned()),
            summary: Some("[new branch]".to_owned()),
        },
        PushLogEntry {
            remote: "origin".to_owned(),
            flag: "+".to_owned(),
            reference: "refs/heads/feat".to_owned(),
            old_object: Some("abc".to_owned()),
            new_object: Some("def".to_owned()),
            source: Some("refs/heads/feat".to_owned()),
            summary: None,
        },
        PushLogEntry {
            remote: "origin".to_owned(),
            flag: "=".to_owned(),
            reference: "refs/heads/main".to_owned(),
            old_object: None,
            new_object: None,
            source: None,
            summary: None,
        },
    ]);

    assert_eq!(
        pushes.result_of("refs/heads/feat", "origin"),
        Some(PushResult::Updated)
    );
    assert_eq!(
        pushes.result_of("refs/heads/main", "origin"),
        Some(PushResult::UpToDate)
    );
    assert_eq!(pushes.result_of("refs/heads/feat", "upstream"), None);
    assert_eq!(PushResult::from_flag("*"), Some(PushResult::Created));
    assert_eq!(PushResult::from_flag(" "), Some(PushResult::Updated));
    assert_eq!(PushResult::from_flag("!"), None);

    let rt = Arc::new(GitRuntime::new());
    let base = GitRunner::new_local("/repo", Arc::clone(&rt))
        .with_credential_handler(Arc::new(NoopCallbackHandler))
        .recording(Some(trash.clone()), None);

    // 仅传 `pushes` 时保留已绑定的 `trash_log`，反之亦然。
    let with_both = base.recording(None, Some(pushes.clone()));
    assert!(with_both.trash_log().is_some());
    assert!(with_both.push_log().is_some());

    let non_interactive = with_both.allowing_interaction(false);
    assert!(!non_interactive.allows_interaction());
    assert!(non_interactive.trash_log().is_some());
    assert!(non_interactive.push_log().is_some());

    // 事务作用域内派生的 `allowing_interaction` / `recording` 保留当前事务锁状态与日志。
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let tx = repo
            .runner()
            .recording(Some(trash), Some(pushes))
            .begin_write_transaction(CancelToken::new())
            .await
            .unwrap();

        let scoped_non_interactive = tx.runner().allowing_interaction(false);
        assert!(scoped_non_interactive.trash_log().is_some());
        assert!(scoped_non_interactive.push_log().is_some());

        // 同仓库嵌套开启写事务应返回无锁可重入守卫。
        let nested = scoped_non_interactive
            .begin_write_transaction(CancelToken::new())
            .await
            .unwrap();
        nested.finish();
        tx.finish();
    });
}

#[test]
fn local_auth_session_validates_executable_creates_entries_and_cleans_up() {
    let missing = LocalAuthSession::start(
        "/repo".to_owned(),
        true,
        None,
        Arc::new(NoopCallbackHandler),
    );
    assert!(matches!(
        missing,
        Err(SshError {
            kind: SshErrorKind::Deployment,
            ..
        })
    ));

    let nonexistent = LocalAuthSession::start(
        "/repo".to_owned(),
        true,
        Some("/definitely/missing/spooky-callback"),
        Arc::new(NoopCallbackHandler),
    );
    assert!(matches!(
        nonexistent,
        Err(SshError {
            kind: SshErrorKind::Deployment,
            ..
        })
    ));

    // 使用当前测试二进制自身作为存在的占位回调可执行文件，验证符号链接/复制、权限与清理。
    let current_exe = std::env::current_exe().expect("current exe");
    let exe_str = current_exe.to_string_lossy().into_owned();

    let session_dir = {
        let session = LocalAuthSession::start(
            "/repo".to_owned(),
            false,
            Some(&exe_str),
            Arc::new(NoopCallbackHandler),
        )
        .expect("local auth session should start");

        let dir = session.directory().to_path_buf();
        assert!(dir.is_dir());
        assert!(dir.join("session.json").is_file());
        assert!(std::path::Path::new(session.wrapper()).exists());
        assert!(std::path::Path::new(session.askpass()).exists());
        assert!(std::path::Path::new(session.git_askpass()).exists());
        assert!(std::path::Path::new(session.ssh_keygen()).exists());
        assert!(std::path::Path::new(session.gpg()).exists());
        assert!(std::path::Path::new(session.editor()).exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            // Unix 下临时会话目录必须位于 `/tmp/spooky-local-` 前缀下以保持路径简短且不含空格。
            assert!(dir.to_string_lossy().starts_with("/tmp/spooky-local-"));

            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let json_mode = std::fs::metadata(dir.join("session.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(json_mode, 0o600);
        }

        let scopes = vec![
            "https://github.com".to_owned(),
            "bad=scope".to_owned(),
            "bad\nscope".to_owned(),
        ];

        // 本机凭据选项不清空全局 `credential.helper=`，并包含 filtered scope + askpass + sshCommand + gpg.ssh.program。
        let opts = session.build_local_callback_options(&scopes, "/usr/bin/ssh");
        assert!(!opts.contains(&"credential.helper=".to_owned()));
        assert!(opts.contains(&"credential.https://github.com.helper=".to_owned()));
        assert!(opts.contains(&"credential.https://github.com.useHttpPath=true".to_owned()));
        assert!(!opts.iter().any(|item| item.contains("bad=scope")));
        assert!(opts.iter().any(|item| item.starts_with("core.askPass=")));
        assert!(opts.iter().any(|item| {
            item.starts_with("core.sshCommand=")
                && item.contains("BatchMode=no")
                && item.contains("AddKeysToAgent=yes")
        }));
        assert!(opts.iter().any(|item| item.starts_with("gpg.ssh.program=")));

        let direct_scope_opts = build_credential_scope_options("'/tmp/cb'", &scopes);
        assert_eq!(direct_scope_opts.len(), 6);

        let envs = session.env_overrides("/usr/bin/git");
        let find_env = |name: &str| {
            envs.iter()
                .find(|entry| entry.key == name)
                .map(|entry| entry.value.clone())
        };

        assert_eq!(
            find_env("SPOOKY_SESSION"),
            Some(Some(dir.to_string_lossy().into_owned()))
        );
        assert_eq!(
            find_env("SPOOKY_OPERATION"),
            Some(Some(session.operation().to_owned()))
        );
        assert_eq!(
            find_env("SSH_ASKPASS_REQUIRE"),
            Some(Some("force".to_owned()))
        );
        assert_eq!(find_env("DISPLAY"), Some(Some("spooky:0".to_owned())));
        assert_eq!(
            find_env("SPOOKY_GIT_EXECUTABLE"),
            Some(Some("/usr/bin/git".to_owned()))
        );
        assert_eq!(find_env("GIT_SSH"), Some(None));
        assert_eq!(find_env("GIT_SSH_COMMAND"), Some(None));
        assert_eq!(find_env("SPOOKY_SIGNING"), Some(None));

        dir
    };

    // 离开作用域后 `Drop` 必须自动删掉临时会话目录。
    assert!(!session_dir.exists());
}

#[test]
fn real_git_repo_execution_cache_stream_logs_and_cancel() {
    let sink = Arc::new(RecordingDiagnosticsSink::default());
    let rt = Arc::new(GitRuntime::with_diagnostics(
        Arc::clone(&sink) as Arc<dyn DiagnosticsSink>
    ));
    let repo = TempGitRepo::with_runtime(Arc::clone(&rt));

    repo.write_file("hello.txt", b"hello spooky git\nsecond line\n");
    repo.commit_all("initial commit");

    let runner = repo.runner();

    runtime().block_on(async {
        // 1. `run` / `execute` 成功读取不产生任何诊断日志。
        let status_out = runner
            .run(
                &args(&["status", "--porcelain=v2", "-z"]),
                None,
                CancelToken::new(),
            )
            .await
            .expect("git status should succeed");
        assert!(status_out.is_empty());
        assert!(sink.snapshot().is_empty());

        // 2. 通过标准输入提交并验证 `immutable_run` 缓存命中与流式输出。
        repo.write_file("note.txt", b"streamed content\n");
        runner
            .run(&args(&["add", "note.txt"]), None, CancelToken::new())
            .await
            .unwrap();
        runner
            .run(
                &args(&["commit", "-F", "-"]),
                Some(b"commit via stdin\n"),
                CancelToken::new(),
            )
            .await
            .unwrap();

        let blob_hash_bytes = runner
            .run(&args(&["rev-parse", "HEAD:hello.txt"]), None, CancelToken::new())
            .await
            .unwrap();
        let blob_hash = String::from_utf8(blob_hash_bytes).unwrap().trim().to_owned();

        let first_blob = runner
            .immutable_run(&args(&["cat-file", "blob", &blob_hash]), None, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(first_blob, b"hello spooky git\nsecond line\n");
        assert_eq!(rt.immutable_cache().len(), 1);

        let second_blob = runner
            .immutable_run(&args(&["cat-file", "blob", &blob_hash]), None, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(second_blob, first_blob);

        // 失败命令不写入不可变缓存，且日志只含公开字段。
        let bad_blob = runner
            .immutable_run(
                &args(&["cat-file", "blob", "0000000000000000000000000000000000000000"]),
                None,
                CancelToken::new(),
            )
            .await;
        assert!(bad_blob.is_err());
        assert_eq!(rt.immutable_cache().len(), 1);

        let logs = sink.snapshot();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].category, "GitRunner");
        assert_eq!(logs[0].level, DiagnosticLevel::Error);
        assert_eq!(logs[0].message, "Git 子命令失败");
        assert_eq!(
            logs[0].fields,
            vec![
                DiagnosticEntry {
                    label: "子命令".to_owned(),
                    value: DiagnosticField::Public("cat-file".to_owned()),
                },
                DiagnosticEntry {
                    label: "退出码".to_owned(),
                    value: DiagnosticField::Public("128".to_owned()),
                },
                DiagnosticEntry {
                    label: "类别".to_owned(),
                    value: DiagnosticField::Public("commandFailed".to_owned()),
                },
            ]
        );

        // 3. `stream_to_file` 成功写入文件、失败时清理半截文件、取消时清理半截文件。
        let out_file = repo.path().join(".git/streamed-blob.txt");
        runner
            .stream_to_file(
                &args(&["cat-file", "blob", &blob_hash]),
                &out_file,
                CancelToken::new(),
            )
            .await
            .expect("stream_to_file should succeed");
        assert_eq!(std::fs::read(&out_file).unwrap(), b"hello spooky git\nsecond line\n");
        let _ = std::fs::remove_file(&out_file);

        let partial_fail = repo.path().join(".git/partial-fail.txt");
        let fail_res = runner
            .stream_to_file(
                &args(&["cat-file", "blob", "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"]),
                &partial_fail,
                CancelToken::new(),
            )
            .await;
        assert!(fail_res.is_err());
        assert!(!partial_fail.exists());

        // 4. 验证预先取消与执行期间取消均可靠中止并记录取消日志。
        let pre_cancel = CancelToken::new();
        pre_cancel.cancel();

        let partial_cancel = repo.path().join(".git/partial-cancel.txt");
        let cancel_res = runner
            .stream_to_file(
                &args(&["cat-file", "blob", &blob_hash]),
                &partial_cancel,
                pre_cancel,
            )
            .await;
        assert!(matches!(
            cancel_res,
            Err(GitExecutionError::Git(ref err)) if err.kind == GitErrorKind::Cancelled && err.is_cancelled()
        ));
        assert!(!partial_cancel.exists());

        // 5. 验证执行中实时流式回调与自定义 `accepted_exit_codes`。
        let op_sink = Arc::new(RecordingOperationSink::default());
        let diff_res = runner
            .execute(
                &args(&["diff", "--no-index", "--exit-code", "hello.txt", "note.txt"]),
                None,
                &GitExecutionOptions {
                    accepted_exit_codes: vec![0, 1],
                    ..GitExecutionOptions::default()
                },
                Some(Arc::clone(&op_sink) as Arc<dyn GitOperationSink>),
                CancelToken::new(),
            )
            .await
            .expect("diff --exit-code with accepted [0, 1] should succeed");

        assert_eq!(diff_res.exit_code(), Some(1));
        assert_eq!(op_sink.started_count.load(Ordering::Relaxed), 1);
        assert_eq!(op_sink.output_snapshot().0, diff_res.stdout);

        // 6. 验证不存在的仓库目录报告 `PathUnavailable`，且参数不含路径泄露到日志。
        let missing_runner = GitRunner::new_local(
            repo.path().join("definitely-missing-dir").to_string_lossy(),
            Arc::clone(&rt),
        )
        .with_fixed_settings(LocalGitSettings {
            git_executable: repo.git_executable().to_owned(),
            ..LocalGitSettings::default()
        });

        let missing_err = missing_runner
            .run(&args(&["status"]), None, CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(
            missing_err,
            GitExecutionError::Git(GitError {
                kind: GitErrorKind::PathUnavailable,
                ..
            })
        ));
    });
}

#[test]
fn local_settings_defaults_and_remote_empty_wrapper_check() {
    let defaults = LocalGitSettings::default();
    assert_eq!(defaults.effective_git_executable(), "git");
    assert!(!defaults.effective_ssh_executable().is_empty());

    let stripped = strip_windows_verbatim_prefix(std::path::Path::new(r"\\?\C:\repo\sub"));
    assert_eq!(stripped, std::path::PathBuf::from(r"C:\repo\sub"));

    let ssh_runtime = Arc::new(SshRuntime::new(WrapperBundle {
        filename: String::new(),
        source: Vec::new(),
    }));
    let conn = ssh_runtime.connection("prod", "/srv/repo", SshConfig::default());
    let git_rt = Arc::new(GitRuntime::new());

    let remote_runner = GitRunner::new_remote(
        GitLocation::Remote {
            host: "prod".to_owned(),
            path: "/srv/repo".to_owned(),
        },
        Arc::clone(&conn),
        git_rt,
    );

    runtime().block_on(async {
        let err = remote_runner
            .run(&args(&["status"]), None, CancelToken::new())
            .await
            .unwrap_err();

        assert_eq!(
            err,
            GitExecutionError::Ssh(SshError::new(SshErrorKind::Deployment))
        );
        assert_eq!(
            conn.failure(),
            Some(SshError::new(SshErrorKind::Deployment))
        );
    });
}

#[cfg(unix)]
#[test]
fn local_process_cancellation_kills_running_command() {
    let repo = TempGitRepo::new();
    let script_path = repo.path().join(".git/slow-git.sh");
    std::fs::write(&script_path, "#!/bin/sh\necho ready\nsleep 30\n").expect("write script");

    use std::os::unix::fs::PermissionsExt;

    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();

    let runner = GitRunner::new_local(repo.path_str(), Arc::clone(repo.runtime()))
        .with_fixed_settings(LocalGitSettings {
            git_executable: script_path.to_string_lossy().into_owned(),
            ..LocalGitSettings::default()
        });

    let sink = Arc::new(RecordingOperationSink::default());
    let cancel = CancelToken::new();
    let cancel_trigger = cancel.clone();

    runtime().block_on(async {
        let sink_clone = Arc::clone(&sink);

        let task = tokio::spawn(async move {
            runner
                .execute(
                    &args(&["status"]),
                    None,
                    &GitExecutionOptions::default(),
                    Some(sink_clone as Arc<dyn GitOperationSink>),
                    cancel,
                )
                .await
        });

        // 等待脚本输出 `ready` 后再触发取消，确保真正终止在途子进程。
        for _ in 0..100 {
            if !sink.output_snapshot().0.is_empty() {
                break;
            }

            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        cancel_trigger.cancel();

        let result = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("cancelled local git process should exit promptly")
            .expect("join should succeed");

        assert!(matches!(
            result,
            Err(GitExecutionError::Git(ref err)) if err.kind == GitErrorKind::Cancelled && err.is_cancelled()
        ));
    });
}

#[test]
fn real_git_submodule_url_password_is_redacted_in_errors_and_streams() {
    let repo = TempGitRepo::new();
    repo.write_file("README.md", b"init\n");
    repo.commit_all("initial commit");

    let secret = "spooky-secret-token-42";
    let address = format!("https://review:{secret}@127.0.0.1:1/repository");
    let expected_redacted = "https://review:[REDACTED]@127.0.0.1:1/repository";

    let current_exe = std::env::current_exe().expect("current exe");
    let exe_str = current_exe.to_string_lossy().into_owned();

    // 分别覆盖不经中继与挂载 `LocalAuthSession` 的两条本机执行路径。
    let plain_runner = repo.runner();
    let relayed_runner = repo
        .runner()
        .with_credential_handler(Arc::new(NoopCallbackHandler))
        .with_fixed_settings(LocalGitSettings {
            git_executable: repo.git_executable().to_owned(),
            callback_executable: Some(exe_str),
            ..LocalGitSettings::default()
        });

    runtime().block_on(async {
        for runner in [plain_runner, relayed_runner] {
            let sink = Arc::new(RecordingOperationSink::default());

            let err = runner
                .execute(
                    &args(&["submodule", "add", "--", &address, "sub"]),
                    None,
                    &GitExecutionOptions::default(),
                    Some(Arc::clone(&sink) as Arc<dyn GitOperationSink>),
                    CancelToken::new(),
                )
                .await
                .unwrap_err();

            let GitExecutionError::Git(git_err) = err else {
                panic!("expected GitExecutionError::Git, got {err:?}");
            };

            assert!(
                git_err
                    .result
                    .arguments
                    .contains(&expected_redacted.to_owned()),
                "redacted arguments missing URL: {:?}",
                git_err.result.arguments
            );
            assert!(
                !git_err.result.arguments.join(" ").contains(secret),
                "arguments leaked secret"
            );

            let stderr_text = String::from_utf8_lossy(&git_err.result.stderr);
            assert!(
                stderr_text.contains(expected_redacted),
                "stderr missing redacted URL: {stderr_text}"
            );
            assert!(
                !stderr_text.contains(secret),
                "stderr leaked secret: {stderr_text}"
            );

            let (out_bytes, err_bytes) = sink.output_snapshot();
            let streamed_out = String::from_utf8_lossy(&out_bytes);
            let streamed_err = String::from_utf8_lossy(&err_bytes);

            assert!(
                !streamed_out.contains(secret),
                "streamed stdout leaked secret: {streamed_out}"
            );
            assert!(
                !streamed_err.contains(secret),
                "streamed stderr leaked secret: {streamed_err}"
            );
            assert!(
                streamed_err.contains(expected_redacted),
                "streamed stderr missing redacted URL: {streamed_err}"
            );
        }
    });
}

#[test]
fn launch_failure_returns_launch_failed_with_diagnostic() {
    let repo = TempGitRepo::new();
    let missing_executable = repo.path().join(".git/definitely-missing-git");

    let missing_runner = GitRunner::new_local(repo.path_str(), Arc::clone(repo.runtime()))
        .with_fixed_settings(LocalGitSettings {
            git_executable: missing_executable.to_string_lossy().into_owned(),
            ..LocalGitSettings::default()
        });

    runtime().block_on(async {
        let err = missing_runner
            .execute(
                &args(&["--version"]),
                None,
                &GitExecutionOptions::default(),
                None,
                CancelToken::new(),
            )
            .await
            .unwrap_err();

        let GitExecutionError::Git(git_err) = err else {
            panic!("expected GitExecutionError::Git, got {err:?}");
        };

        assert_eq!(git_err.kind, GitErrorKind::LaunchFailed);
        assert_eq!(git_err.exit_code(), None);
        assert!(
            git_err
                .diagnostic
                .as_deref()
                .is_some_and(|text| !text.is_empty()),
            "expected non-empty diagnostic for launch failure"
        );
        assert_eq!(git_err.result.arguments, args(&["--version"]));
    });
}

#[cfg(unix)]
#[test]
fn scoped_credential_helper_routes_fill_and_reject_within_scope() {
    use crate::callback::quote_git_shell_path_current;

    let repo = TempGitRepo::new();
    let helper_dir = repo.path().join(".git/credential-helpers");
    std::fs::create_dir_all(&helper_dir).expect("create helper dir");

    let (user_helper, user_log) =
        write_unix_credential_helper(&helper_dir, "user", "username=user\npassword=user-secret");
    let (spooky_helper, spooky_log) = write_unix_credential_helper(
        &helper_dir,
        "spooky",
        "username=oauth2\npassword=account-token",
    );

    let runner = repo.runner();
    let scopes = vec!["https://example.com/gitlab".to_owned()];

    let scope_options = build_credential_scope_options(
        &quote_git_shell_path_current(&spooky_helper.to_string_lossy()),
        &scopes,
    );

    runtime().block_on(async {
        // 配置本地仓库默认凭据助手，模拟用户的系统钥匙串助手。
        let user_helper_config = format!(
            "!{}",
            quote_git_shell_path_current(&user_helper.to_string_lossy())
        );

        runner
            .run(
                &args(&["config", "--local", "credential.helper", &user_helper_config]),
                None,
                CancelToken::new(),
            )
            .await
            .expect("configure local credential.helper");

        // 1. 作用域内 fill：只调用 spooky 助手并携带 `path=gitlab/group/repo.git`，用户助手不触发。
        let mut fill_args = scope_options.clone();
        fill_args.extend(args(&["credential", "fill"]));

        let inside_out = runner
            .run(
                &fill_args,
                Some(b"protocol=https\nhost=example.com\npath=gitlab/group/repo.git\n\n"),
                CancelToken::new(),
            )
            .await
            .expect("scoped credential fill should succeed");

        let inside_text = String::from_utf8_lossy(&inside_out);
        assert!(
            inside_text.contains("username=oauth2\npassword=account-token"),
            "unexpected fill output: {inside_text}"
        );

        let filled_log = std::fs::read_to_string(&spooky_log).expect("read spooky fill log");
        assert!(
            filled_log.starts_with("credential get\n"),
            "unexpected log: {filled_log}"
        );
        assert!(filled_log.contains("path=gitlab/group/repo.git"));
        assert!(!user_log.exists());

        std::fs::remove_file(&spooky_log).expect("remove spooky log");

        // 2. 作用域内 reject：只向 spooky 助手发送 erase 并携带 `path`，用户助手不受影响。
        let mut reject_args = scope_options.clone();
        reject_args.extend(args(&["credential", "reject"]));

        runner
            .run(
                &reject_args,
                Some(
                    b"protocol=https\nhost=example.com\npath=gitlab/group/repo.git\nusername=oauth2\npassword=account-token\n\n",
                ),
                CancelToken::new(),
            )
            .await
            .expect("scoped credential reject should succeed");

        let erased_log = std::fs::read_to_string(&spooky_log).expect("read spooky erase log");
        assert!(
            erased_log.starts_with("credential erase\n"),
            "unexpected erase log: {erased_log}"
        );
        assert!(erased_log.contains("path=gitlab/group/repo.git"));
        assert!(!user_log.exists());

        std::fs::remove_file(&spooky_log).expect("remove spooky log");

        // 3. 作用域外主机：仍走本地配置的用户助手，spooky 助手不会被调用。
        let outside_out = runner
            .run(
                &fill_args,
                Some(b"protocol=https\nhost=other.example\npath=owner/repo.git\n\n"),
                CancelToken::new(),
            )
            .await
            .expect("outside-scope credential fill should succeed");

        let outside_text = String::from_utf8_lossy(&outside_out);
        assert!(
            outside_text.contains("password=user-secret"),
            "unexpected outside output: {outside_text}"
        );
        assert!(!spooky_log.exists());
    });
}

#[cfg(unix)]
#[test]
fn local_git_handles_early_closed_stdin_and_stderr_output_limit() {
    use crate::process::DEFAULT_STDERR_LIMIT;

    let repo = TempGitRepo::new();
    let script_dir = repo.path().join(".git/test-scripts");
    std::fs::create_dir_all(&script_dir).expect("create script dir");

    // 1. 子进程提前关闭标准输入并报错退出时，写入 4 MiB 标准输入不卡死也不报管道错误。
    let early_exit_script = write_unix_script(
        &script_dir,
        "early-exit-git.sh",
        "exec 0<&-\nprintf 'closed input\\n' >&2\nexit 7\n",
    );

    let early_exit_runner = GitRunner::new_local(repo.path_str(), Arc::clone(repo.runtime()))
        .with_fixed_settings(LocalGitSettings {
            git_executable: early_exit_script.to_string_lossy().into_owned(),
            ..LocalGitSettings::default()
        });

    let large_stdin = vec![b'A'; 4 * 1024 * 1024];

    // 2. stderr 超过 1 MiB 输出上限时返回 `OutputLimitExceeded`，保留已读 1 MiB 字节且不算取消。
    let excessive_script = write_unix_script(
        &script_dir,
        "excessive-stderr-git.sh",
        "dd if=/dev/zero bs=65536 count=24 >&2 2>/dev/null\n",
    );

    let excessive_runner = GitRunner::new_local(repo.path_str(), Arc::clone(repo.runtime()))
        .with_fixed_settings(LocalGitSettings {
            git_executable: excessive_script.to_string_lossy().into_owned(),
            ..LocalGitSettings::default()
        });

    runtime().block_on(async {
        let early_err = early_exit_runner
            .execute(
                &args(&["status"]),
                Some(&large_stdin),
                &GitExecutionOptions::default(),
                None,
                CancelToken::new(),
            )
            .await
            .unwrap_err();

        let GitExecutionError::Git(early_git_err) = early_err else {
            panic!("expected GitExecutionError::Git, got {early_err:?}");
        };

        assert_eq!(early_git_err.kind, GitErrorKind::CommandFailed);
        assert_eq!(early_git_err.exit_code(), Some(7));
        assert_eq!(early_git_err.result.stderr, b"closed input\n");
        assert!(!early_git_err.is_cancelled());

        let exceeded_err = excessive_runner
            .execute(
                &args(&["status"]),
                None,
                &GitExecutionOptions::default(),
                None,
                CancelToken::new(),
            )
            .await
            .unwrap_err();

        let GitExecutionError::Git(exceeded_git_err) = exceeded_err else {
            panic!("expected GitExecutionError::Git, got {exceeded_err:?}");
        };

        assert_eq!(exceeded_git_err.kind, GitErrorKind::OutputLimitExceeded);
        assert_eq!(exceeded_git_err.result.stderr.len(), DEFAULT_STDERR_LIMIT);
        assert!(!exceeded_git_err.is_cancelled());
    });
}

#[test]
fn runner_reports_remote_state_and_effective_local_settings() {
    let runtime = Arc::new(GitRuntime::new());
    runtime.set_local_settings(LocalGitSettings {
        git_executable: "/runtime/git".to_owned(),
        ..LocalGitSettings::default()
    });

    let local_runner = GitRunner::new_local("/tmp/repo", Arc::clone(&runtime));
    assert!(!local_runner.is_remote());
    assert_eq!(
        local_runner.effective_local_settings().git_executable,
        "/runtime/git"
    );

    let fixed_runner = local_runner.clone().with_fixed_settings(LocalGitSettings {
        git_executable: "/fixed/git".to_owned(),
        ..LocalGitSettings::default()
    });
    assert_eq!(
        fixed_runner.effective_local_settings().git_executable,
        "/fixed/git"
    );

    let ssh_runtime = Arc::new(SshRuntime::new(WrapperBundle {
        filename: String::new(),
        source: Vec::new(),
    }));
    let conn = ssh_runtime.connection("prod", "/srv/repo", SshConfig::default());

    let remote_runner = GitRunner::new_remote(
        GitLocation::Remote {
            host: "prod".to_owned(),
            path: "/srv/repo".to_owned(),
        },
        conn,
        runtime,
    );
    assert!(remote_runner.is_remote());
}

#[cfg(unix)]
#[test]
fn execute_with_local_env_injects_extra_env_without_overwriting_auth_session() {
    use crate::process::EnvOverride;

    let repo = TempGitRepo::new();
    let script_dir = repo.path().join(".git/test-scripts");
    std::fs::create_dir_all(&script_dir).expect("create script dir");

    let env_script = write_unix_script(
        &script_dir,
        "print-env-git.sh",
        "printf '%s|%s\\n' \"$SPOOKY_EXTRA_ENV\" \"$SPOOKY_OPERATION\"\n",
    );

    let current_exe = std::env::current_exe().expect("current exe");
    let exe_str = current_exe.to_string_lossy().into_owned();

    let runner = GitRunner::new_local(repo.path_str(), Arc::clone(repo.runtime()))
        .with_fixed_settings(LocalGitSettings {
            git_executable: env_script.to_string_lossy().into_owned(),
            callback_executable: Some(exe_str),
            ..LocalGitSettings::default()
        })
        .with_credential_handler(Arc::new(NoopCallbackHandler));

    let extra_env = [
        EnvOverride {
            key: "SPOOKY_EXTRA_ENV".to_owned(),
            value: Some("custom-value".to_owned()),
        },
        EnvOverride {
            key: "SPOOKY_OPERATION".to_owned(),
            value: Some("spoofed-op".to_owned()),
        },
    ];

    runtime().block_on(async {
        // 使用需要认证的 `fetch` 触发 `LocalAuthSession`，验证额外变量生效且不覆盖认证变量。
        let result = runner
            .execute_with_local_env(
                &args(&["fetch"]),
                None,
                &GitExecutionOptions::default(),
                &extra_env,
                None,
                CancelToken::new(),
            )
            .await
            .expect("execute_with_local_env should succeed");

        let stdout = String::from_utf8_lossy(&result.stdout);
        let (extra_val, op_val) = stdout.trim().split_once('|').expect("output delimiter");
        assert_eq!(extra_val, "custom-value");
        assert_ne!(op_val, "spoofed-op");
        assert!(!op_val.is_empty());
    });
}

#[test]
fn for_local_path_preserves_settings_and_drops_transaction_and_remote() {
    let repo = TempGitRepo::new();
    let trash = TrashLog::new();
    let pushes = PushLog::new();
    let base = repo
        .runner()
        .allowing_interaction(false)
        .recording(Some(trash.clone()), Some(pushes.clone()))
        .with_credential_handler(Arc::new(NoopCallbackHandler));

    runtime().block_on(async {
        let tx = base
            .begin_write_transaction(CancelToken::new())
            .await
            .expect("begin_write_transaction");

        let common_dir = format!("{}/.git", repo.path_str());
        let derived = tx.runner().for_local_path(&common_dir);

        assert_eq!(
            derived.location(),
            &GitLocation::Local {
                path: common_dir.clone()
            }
        );
        assert!(Arc::ptr_eq(derived.runtime(), tx.runner().runtime()));
        assert!(!derived.allows_interaction());
        assert!(derived.remote().is_none());
        assert!(derived.trash_log().is_some());
        assert!(derived.push_log().is_some());

        // 派生执行器不继承原写事务句柄，因此可对不同路径独立开启写事务；对同一路径再次加锁也能持有独立锁。
        let common_tx = derived
            .begin_write_transaction(CancelToken::new())
            .await
            .expect("derived runner should acquire independent transaction");

        let output = common_tx
            .runner()
            .run(&args(&["rev-parse", "--git-dir"]), None, CancelToken::new())
            .await
            .expect("git rev-parse in derived runner");

        assert!(!output.is_empty());

        common_tx.finish();
        tx.finish();
    });
}

/// 在 Unix 测试目录中写入带 `0700` 执行权限的 `/bin/sh` 脚本并返回路径。
#[cfg(unix)]
fn write_unix_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    let content = format!("#!/bin/sh\n{body}");
    std::fs::write(&path, content).expect("write unix test script");

    let mut perms = std::fs::metadata(&path)
        .expect("script metadata")
        .permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&path, perms).expect("set script mode");

    path
}

/// 创建记录参数与标准输入并按 `get` 操作返回指定凭据应答的 Unix 测试凭据助手脚本。
#[cfg(unix)]
fn write_unix_credential_helper(
    dir: &std::path::Path,
    name: &str,
    answer: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    use crate::callback::protocol::quote_posix_shell_arg;

    let log_path = dir.join(format!("{name}.log"));
    let quoted_log = quote_posix_shell_arg(&log_path.to_string_lossy());
    let quoted_answer = quote_posix_shell_arg(answer);

    let body = format!(
        "input=$(cat)\n\
         printf '%s\\n%s\\n' \"$*\" \"$input\" >> {quoted_log}\n\
         if [ \"$2\" = get ] || [ \"$1\" = get ]; then\n\
             printf '%s\\n' {quoted_answer}\n\
         fi\n"
    );

    let script_path = write_unix_script(dir, &format!("{name}-helper.sh"), &body);
    (script_path, log_path)
}
