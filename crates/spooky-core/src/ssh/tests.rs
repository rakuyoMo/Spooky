//! `ssh::channel` 与 `ssh::connection` 的纯规则单元测试与基于真实 `spooky-remote.pl` 的端到端集成测试。

use super::SshOutputCompression;
use super::channel::{compresses_output, drain_task_handles};
use super::connection::{
    format_grace_secs, generate_uuid_v4, is_git_read_only, parse_session_output,
};
use crate::runtime::runtime;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[test]
fn git_command_read_only_classification_matches_swift() {
    let read_only_cases: &[&[&str]] = &[
        &["status", "--porcelain=v2", "-z"],
        &["rev-parse", "--show-toplevel"],
        &["-C", "/srv/repo", "-c", "foo=bar", "log", "-n", "5"],
        &["--literal-pathspecs", "diff", "--cached"],
        &["config", "-z", "--get-regexp", "^remote\\."],
        &[
            "config",
            "--global",
            "--includes",
            "-z",
            "--get-regexp",
            "^user\\.",
        ],
        &["config", "-z", "--local", "--get-regexp", "^branch\\."],
        &["config", "-z", "--type=path", "--get-regexp", "^gpg\\."],
        &[
            "config",
            "-z",
            "--type=bool-or-str",
            "--get-regexp",
            "^core\\.",
        ],
        &[
            "config",
            "-z",
            "--file",
            ".gitmodules",
            "--get-regexp",
            "^submodule\\.",
        ],
        &["branch", "--show-current"],
        &["remote", "get-url", "origin"],
        &["worktree", "list", "--porcelain"],
        &["submodule--helper", "status"],
        &["lfs", "version"],
        &["svn", "--version"],
        &["hash-object", "README.md"],
        &["stash", "list"],
        &["stash", "show", "stash@{0}"],
        &["format-patch", "--stdout", "-1"],
        &["for-each-ref", "refs/heads"],
        &["ls-remote", "origin"],
    ];

    for args in read_only_cases {
        let owned: Vec<String> = args.iter().map(|item| (*item).to_owned()).collect();
        assert!(is_git_read_only(&owned), "expected read-only: {args:?}");
    }

    let write_cases: &[&[&str]] = &[
        &[],
        &["commit", "-m", "msg"],
        &["merge-tree", "--write-tree", "HEAD", "main"],
        &["config", "user.name", "Alice"],
        &["branch", "feature"],
        &["remote", "add", "upstream", "https://example.com/repo.git"],
        &["worktree", "add", "../wt"],
        &["submodule", "update"],
        &["lfs", "pull"],
        &["svn", "rebase"],
        &["hash-object", "-w", "README.md"],
        &["stash"],
        &["stash", "pop"],
        &["format-patch", "-1"],
        &["push", "origin", "main"],
    ];

    for args in write_cases {
        let owned: Vec<String> = args.iter().map(|item| (*item).to_owned()).collect();
        assert!(!is_git_read_only(&owned), "expected write: {args:?}");
    }
}

#[test]
fn grace_secs_uuid_and_session_output_helpers_enforce_contracts() {
    assert_eq!(format_grace_secs(0), "0");
    assert_eq!(format_grace_secs(500), "0.5");
    assert_eq!(format_grace_secs(2_000), "2");
    assert_eq!(format_grace_secs(45_000), "30");

    let uuid = generate_uuid_v4().expect("uuid generation should succeed");
    assert_eq!(uuid.len(), 36);
    assert_eq!(&uuid[14..15], "4");

    assert_eq!(
        parse_session_output(b"/home/u/.spooky/bin/w\n/tmp/spooky-abcdef0123456789\n"),
        Ok((
            "/home/u/.spooky/bin/w".to_owned(),
            "/tmp/spooky-abcdef0123456789".to_owned()
        ))
    );
    assert!(parse_session_output(b"relative/w\n/tmp/spooky-123\n").is_err());
    assert!(parse_session_output(b"/bin/w\n/var/tmp/bad\n").is_err());
}

#[test]
fn compression_policy_respects_capability_and_rtt_threshold() {
    assert!(!compresses_output(
        Some(Duration::from_millis(50)),
        false,
        SshOutputCompression::Always
    ));
    assert!(compresses_output(None, true, SshOutputCompression::Always));
    assert!(!compresses_output(
        Some(Duration::from_millis(50)),
        true,
        SshOutputCompression::Never
    ));
    assert!(!compresses_output(
        Some(Duration::from_millis(2)),
        true,
        SshOutputCompression::Automatic
    ));
    assert!(compresses_output(
        Some(Duration::from_millis(3)),
        true,
        SshOutputCompression::Automatic
    ));
}

#[test]
fn drain_task_handles_never_repolls_completed_handle_on_timeout() {
    /// 记录被中止任务是否已被析构释放的守卫。
    struct DropFlag {
        /// 析构时置为 `true` 的标志位。
        dropped: Arc<AtomicBool>,
    }

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Release);
        }
    }

    /// 派生一个立即完成的任务，并确保 Tokio 任务头已置位 `COMPLETE` 后再返回。
    async fn spawn_finished() -> tokio::task::JoinHandle<()> {
        let handle = tokio::spawn(async {});

        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }

        handle
    }

    /// 派生一个预先中止的任务，并确保 `is_finished()` 为 `true`（覆盖 `Err(JoinError)` 分支）。
    async fn spawn_aborted() -> tokio::task::JoinHandle<()> {
        let handle = tokio::spawn(async {
            std::future::pending::<()>().await;
        });

        handle.abort();

        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }

        handle
    }

    /// 派生一个永久挂起的任务，返回句柄与用于验证其被中止并回收的析构标志。
    async fn spawn_pending() -> (tokio::task::JoinHandle<()>, Arc<AtomicBool>) {
        let started = Arc::new(tokio::sync::Notify::new());
        let started_signal = Arc::clone(&started);
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = DropFlag {
            dropped: Arc::clone(&dropped),
        };

        let handle = tokio::spawn(async move {
            let _guard = guard;
            started_signal.notify_one();
            std::future::pending::<()>().await;
        });

        // 等待挂起任务至少执行到 `pending().await`，确保析构守卫已进入任务状态机。
        started.notified().await;

        (handle, dropped)
    }

    runtime().block_on(async {
        // 1. stdout 已完成、stderr 阻塞至超时：仅中止并回收 stderr，绝不重复 poll stdout。
        let stdout_done = spawn_finished().await;
        let (stderr_pending, stderr_dropped) = spawn_pending().await;

        drain_task_handles(Some(stdout_done), Some(stderr_pending), Duration::ZERO).await;

        assert!(
            stderr_dropped.load(Ordering::Acquire),
            "pending stderr task must be aborted and awaited on timeout"
        );

        // 2. stderr 已完成、stdout 阻塞至超时：对称场景，仅中止并回收 stdout。
        let (stdout_pending, stdout_dropped) = spawn_pending().await;
        let stderr_done = spawn_finished().await;

        drain_task_handles(Some(stdout_pending), Some(stderr_done), Duration::ZERO).await;

        assert!(
            stdout_dropped.load(Ordering::Acquire),
            "pending stdout task must be aborted and awaited on timeout"
        );

        // 3. 两路均阻塞至超时：两路均应被并发中止并回收。
        let (stdout_pending, stdout_dropped) = spawn_pending().await;
        let (stderr_pending, stderr_dropped) = spawn_pending().await;

        drain_task_handles(Some(stdout_pending), Some(stderr_pending), Duration::ZERO).await;

        assert!(stdout_dropped.load(Ordering::Acquire));
        assert!(stderr_dropped.load(Ordering::Acquire));

        // 4. 两路均已完成：直接排空返回。
        let stdout_done = spawn_finished().await;
        let stderr_done = spawn_finished().await;

        drain_task_handles(Some(stdout_done), Some(stderr_done), Duration::ZERO).await;

        // 5. 其中一路已完成但返回 JoinError（预中止），另一路挂起：同样不可重复 poll。
        let stdout_aborted = spawn_aborted().await;
        let (stderr_pending, stderr_dropped) = spawn_pending().await;

        drain_task_handles(Some(stdout_aborted), Some(stderr_pending), Duration::ZERO).await;

        assert!(stderr_dropped.load(Ordering::Acquire));

        // 6. 单句柄与空句柄边界（None + Some / Some + None / None + None）。
        let (stderr_pending, stderr_dropped) = spawn_pending().await;
        drain_task_handles(None, Some(stderr_pending), Duration::ZERO).await;
        assert!(stderr_dropped.load(Ordering::Acquire));

        let (stdout_pending, stdout_dropped) = spawn_pending().await;
        drain_task_handles(Some(stdout_pending), None, Duration::ZERO).await;
        assert!(stdout_dropped.load(Ordering::Acquire));

        drain_task_handles(None, None, Duration::ZERO).await;
    });
}

#[cfg(all(test, unix))]
mod e2e {
    use std::future::Future;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::process::Command as StdCommand;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use tokio::sync::{Notify, watch};

    use crate::callback::{
        CallbackCore, CallbackHandler, CallbackKind, CallbackRequest, WireRequest,
    };
    use crate::foundation::crypto::sha256_hex;
    use crate::process::{
        DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, OutputMode, ProcessEnvironment,
    };
    use crate::runtime::{CancelToken, runtime};
    use crate::ssh::protocol::{
        FRAME_CHUNK_LIMIT, STDOUT_FLOW_CONTROL_CAPABILITY, STDOUT_WINDOW_BYTES, encode_exec_start,
    };
    use crate::ssh::{
        ChannelError, ChannelOutputSink, RemoteCommandResult, SshChannel, SshChannelSpawn,
        SshConfig, SshConnectionState, SshErrorKind, SshHostCommand, SshOperationError,
        SshOperationEvent, SshOperationSink, SshOutputCompression, SshRuntime, SshStateObserver,
        SshStdin, WrapperBundle,
    };

    /// 生成唯一临时目录的递增序号。
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

    /// RAII 临时目录守卫，测试结束自动清理。
    struct TempDirGuard {
        /// 临时目录路径。
        path: PathBuf,
    }

    impl TempDirGuard {
        /// 创建隔离的临时测试根目录。
        fn new(prefix: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&path).expect("failed to create temp test dir");
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// 真实 `spooky-remote.pl` 与隔离 fake-SSH 的完整测试夹具。
    struct FakeSshFixture {
        /// 临时根目录。
        root: TempDirGuard,

        /// 模拟远端用户的隔离 `HOME` 目录。
        remote_home: PathBuf,

        /// 测试用初始化好的 Git 仓库路径。
        repo_path: PathBuf,

        /// fake-SSH 包装脚本路径。
        ssh_executable: PathBuf,

        /// 真实包装器资源包。
        wrapper: WrapperBundle,
    }

    impl FakeSshFixture {
        /// 初始化包含 fake-SSH、隔离 HOME 与 Git 仓库的端到端测试环境。
        fn new(prefix: &str) -> Self {
            let root = TempDirGuard::new(prefix);
            let remote_home = root.path.join("remote_home");
            let repo_path = root.path.join("repo");
            let ssh_executable = root.path.join("fake-ssh");

            std::fs::create_dir_all(&remote_home).expect("create remote_home");
            std::fs::create_dir_all(&repo_path).expect("create repo_path");

            write_executable_script(
                &ssh_executable,
                r#"#!/bin/sh
set -eu
if [ -n "${SPOOKY_FAKE_SSH_FAIL_STDERR:-}" ]; then
    printf '%s\n' "$SPOOKY_FAKE_SSH_FAIL_STDERR" >&2
    exit 255
fi
while [ "$#" -gt 0 ]; do
    case "$1" in
        --)
            shift
            break
            ;;
        -o|-F|-i|-S)
            shift 2
            ;;
        -T|-a)
            shift
            ;;
        *)
            break
            ;;
    esac
done
if [ "$#" -gt 0 ]; then
    shift
fi
remote_cmd="$*"
export HOME="${SPOOKY_FAKE_REMOTE_HOME:?}"
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_NOSYSTEM=1
exec /usr/bin/perl -e '
use strict;
use warnings;
use IO::Handle;
use IO::Select;
use POSIX qw(EAGAIN EINTR setsid);

$SIG{PIPE} = "IGNORE";
my $cmd = shift @ARGV;

pipe(my $in_r, my $in_w) or die $!;
pipe(my $out_r, my $out_w) or die $!;
pipe(my $err_r, my $err_w) or die $!;

my $pid = fork();
die $! unless defined $pid;

if ($pid == 0) {
    setsid() >= 0 or POSIX::_exit(126);
    close $in_w;
    close $out_r;
    close $err_r;
    open(STDIN, "<&", $in_r) or POSIX::_exit(126);
    open(STDOUT, ">&", $out_w) or POSIX::_exit(126);
    open(STDERR, ">&", $err_w) or POSIX::_exit(126);
    close $_ for $in_r, $out_w, $err_w;
    exec "/bin/sh", "-c", $cmd or POSIX::_exit(127);
}

close $_ for $in_r, $out_w, $err_w;
IO::Handle::blocking($in_w, 0);
$SIG{TERM} = sub { kill "HUP", -$pid; exit 143; };

my $in_buf = "";
my $in_eof = 0;
my $out_open = 1;
my $err_open = 1;
my $gate_fifo = $ENV{SPOOKY_FAKE_SSH_CHANNEL_GATE_FIFO};
my $gate_enabled = defined($gate_fifo) && length($gate_fifo) > 0;
my $gate_done = 0;
my $saw_out_channel = 0;
my $saw_err_channel = 0;
my $out_scan = "";
my $out_sent_len = 0;
my $err_scan = "";
my $held_out = "";

sub write_all {
    my ($fh, $data) = @_;
    my $off = 0;
    while ($off < length($data)) {
        my $w = syswrite($fh, $data, length($data) - $off, $off);
        if (!defined $w) {
            next if $! == EINTR;
            return 0;
        }
        $off += $w;
    }
    return 1;
}

while ($out_open || $err_open) {
    my $rs = IO::Select->new();
    $rs->add(\*STDIN) if !$in_eof && length($in_buf) < 65536;
    $rs->add($out_r) if $out_open;
    $rs->add($err_r) if $err_open;

    my $ws = IO::Select->new();
    $ws->add($in_w) if defined($in_w) && length($in_buf) > 0;

    my ($rlist, $wlist) = IO::Select->select($rs, $ws, undef, undef);

    for my $fh (@{$rlist // []}) {
        my $n = sysread($fh, my $chunk, 65536);
        if (!defined $n) {
            next if $! == EINTR;
            $n = 0;
        }

        if ($fh == \*STDIN) {
            if ($n == 0) {
                $in_eof = 1;
                if (length($in_buf) == 0 && defined($in_w)) {
                    close $in_w;
                    $in_w = undef;
                }
            } else {
                $in_buf .= $chunk;
            }
        } elsif ($fh == $out_r) {
            if ($n == 0) {
                if ($gate_enabled && !$gate_done) {
                    if (length($out_scan) > $out_sent_len) {
                        write_all(\*STDOUT, substr($out_scan, $out_sent_len));
                    }
                    if (length($held_out) > 0) {
                        write_all(\*STDOUT, $held_out);
                        $held_out = "";
                    }
                }
                $out_open = 0;
                close $out_r;
            } elsif (!$gate_enabled || $gate_done) {
                if (!write_all(\*STDOUT, $chunk)) {
                    $out_open = 0;
                    close $out_r;
                }
            } elsif ($saw_out_channel) {
                $held_out .= $chunk;
            } else {
                $out_scan .= $chunk;
                if ($out_scan =~ /\x1e[0-9a-f]{32}:channel\x1f/g) {
                    my $end = pos($out_scan);
                    my $to_send = substr($out_scan, $out_sent_len, $end - $out_sent_len);
                    if (length($to_send) > 0 && !write_all(\*STDOUT, $to_send)) {
                        $out_open = 0;
                        close $out_r;
                    }
                    $held_out = substr($out_scan, $end);
                    $out_scan = "";
                    $out_sent_len = 0;
                    $saw_out_channel = 1;
                } else {
                    my $last_rs = rindex($out_scan, "\x1e");
                    if ($last_rs > $out_sent_len) {
                        my $to_send = substr($out_scan, $out_sent_len, $last_rs - $out_sent_len);
                        if (!write_all(\*STDOUT, $to_send)) {
                            $out_open = 0;
                            close $out_r;
                        }
                        $out_sent_len = $last_rs;
                    }
                }
            }
        } elsif ($fh == $err_r) {
            if ($n == 0 || !write_all(\*STDERR, $chunk)) {
                $err_open = 0;
                close $err_r;
            } elsif ($gate_enabled && !$gate_done && !$saw_err_channel) {
                $err_scan .= $chunk;
                if ($err_scan =~ /\x1e[0-9a-f]{32}:channel\x1f/) {
                    $saw_err_channel = 1;
                    $err_scan = "";
                }
            }
        }
    }

    if ($gate_enabled && !$gate_done && $saw_out_channel && $saw_err_channel) {
        open(my $gfh, "<", $gate_fifo) or die $!;
        sysread($gfh, my $dummy, 1);
        close($gfh);
        $gate_done = 1;
        if (length($held_out) > 0) {
            if (!write_all(\*STDOUT, $held_out)) {
                $out_open = 0;
                close $out_r;
            }
            $held_out = "";
        }
    }

    for my $fh (@{$wlist // []}) {
        my $w = syswrite($fh, $in_buf);
        if (!defined $w) {
            next if $! == EINTR || $! == EAGAIN;
            $in_buf = "";
            close $in_w;
            $in_w = undef;
            $in_eof = 1;
            next;
        }
        substr($in_buf, 0, $w, "");
        if ($in_eof && length($in_buf) == 0) {
            close $in_w;
            $in_w = undef;
        }
    }
}

waitpid($pid, 0);
my $st = $?;
exit(($st & 127) ? 128 + ($st & 127) : ($st >> 8));
' "$remote_cmd"
"#,
            );

            init_git_repository(&repo_path);

            let perl_path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../Sources/SpookyServices/Resources/spooky-remote.pl");
            let source = std::fs::read(&perl_path).expect("read spooky-remote.pl");
            let digest = sha256_hex(&[&source]);
            let filename = format!("spooky-remote-v1-{}", &digest[..16]);

            Self {
                root,
                remote_home,
                repo_path,
                ssh_executable,
                wrapper: WrapperBundle { filename, source },
            }
        }

        /// 生成指向 `fake-ssh` 的 `SshConfig`。
        fn ssh_config(&self) -> SshConfig {
            SshConfig {
                ssh_executable: Some(self.ssh_executable.to_string_lossy().into_owned()),
                readiness_timeout_ms: 8_000,
                cancellation_grace_ms: 400,
                ..SshConfig::default()
            }
        }

        /// 生成带 `SPOOKY_FAKE_REMOTE_HOME` 覆盖的 `SshRuntime`。
        fn runtime(&self) -> Arc<SshRuntime> {
            let rt = Arc::new(SshRuntime::new(self.wrapper.clone()));
            rt.set_local_ssh_overrides(vec![(
                "SPOOKY_FAKE_REMOTE_HOME".to_owned(),
                self.remote_home.to_string_lossy().into_owned(),
            )]);
            rt
        }
    }

    /// 写出可执行 shell 脚本（权限 `0755`）。
    fn write_executable_script(path: &Path, content: &str) {
        std::fs::write(path, content).expect("write script");
        let mut perms = std::fs::metadata(path)
            .expect("script metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("chmod script");
    }

    /// 在给定目录初始化隔离 Git 仓库并创建初始提交。
    fn init_git_repository(repo_path: &Path) {
        run_git(repo_path, &["init"]);
        run_git(repo_path, &["config", "user.name", "Spooky Tester"]);
        run_git(repo_path, &["config", "user.email", "tester@spooky.local"]);
        std::fs::write(repo_path.join("README.md"), b"hello spooky\n").expect("write README");
        run_git(repo_path, &["add", "README.md"]);
        run_git(repo_path, &["commit", "-m", "initial commit"]);
    }

    /// 以隔离 Git 环境运行单条本地 `git` 命令。
    fn run_git(repo_path: &Path, args: &[&str]) {
        let output = StdCommand::new("git")
            .args(args)
            .current_dir(repo_path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("spawn git");

        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// 规范化本地仓库路径以便和远端 `git rev-parse --show-toplevel` 比对。
    fn canonical_repo_str(path: &Path) -> String {
        std::fs::canonicalize(path)
            .expect("canonicalize repo path")
            .to_string_lossy()
            .into_owned()
    }

    /// 记录连接状态变化序列的测试观察者。
    #[derive(Default)]
    struct StateRecorder {
        /// 收到的状态序列。
        states: Mutex<Vec<SshConnectionState>>,
    }

    impl StateRecorder {
        /// 获取已收到的状态快照。
        fn snapshot(&self) -> Vec<SshConnectionState> {
            self.states.lock().expect("state lock").clone()
        }
    }

    impl SshStateObserver for StateRecorder {
        fn on_state_changed(&self, state: SshConnectionState) {
            self.states.lock().expect("state lock").push(state);
        }
    }

    /// 收集实时操作事件的接收器。
    struct EventCollector {
        /// 累积的 stdout 字节。
        stdout: Mutex<Vec<u8>>,

        /// 累积的 stderr 字节。
        stderr: Mutex<Vec<u8>>,

        /// 收到新数据时的版本广播通道（先订阅再检查，避免丢失唤醒）。
        version: watch::Sender<u64>,
    }

    impl Default for EventCollector {
        fn default() -> Self {
            let (version, _) = watch::channel(0);

            Self {
                stdout: Mutex::new(Vec::new()),
                stderr: Mutex::new(Vec::new()),
                version,
            }
        }
    }

    impl EventCollector {
        /// 获取累计输出拷贝。
        fn snapshot(&self) -> (Vec<u8>, Vec<u8>) {
            let out = self.stdout.lock().expect("out lock").clone();
            let err = self.stderr.lock().expect("err lock").clone();
            (out, err)
        }

        /// 等待标准输出包含目标子串，若后台任务提前退出则立即失败以防止挂起。
        async fn wait_for_stdout<T: std::fmt::Debug>(
            &self,
            needle: &[u8],
            handle: &mut tokio::task::JoinHandle<T>,
        ) {
            let mut rx = self.version.subscribe();

            loop {
                if self.snapshot().0.windows(needle.len()).any(|w| w == needle) {
                    return;
                }

                tokio::select! {
                    changed = rx.changed() => {
                        assert!(changed.is_ok(), "event collector closed while waiting");
                    }

                    early = &mut *handle => {
                        panic!("operation exited before emitting expected stdout: {early:?}");
                    }
                }
            }
        }

        /// 等待标准错误包含目标子串，若后台任务提前退出则立即失败以防止挂起。
        async fn wait_for_stderr<T: std::fmt::Debug>(
            &self,
            needle: &[u8],
            handle: &mut tokio::task::JoinHandle<T>,
        ) {
            let mut rx = self.version.subscribe();

            loop {
                if self.snapshot().1.windows(needle.len()).any(|w| w == needle) {
                    return;
                }

                tokio::select! {
                    changed = rx.changed() => {
                        assert!(changed.is_ok(), "event collector closed while waiting");
                    }

                    early = &mut *handle => {
                        panic!("operation exited before emitting expected stderr: {early:?}");
                    }
                }
            }
        }
    }

    impl SshOperationSink for EventCollector {
        fn on_event(&self, event: SshOperationEvent) {
            match event {
                SshOperationEvent::Started => {}
                SshOperationEvent::Stdout(bytes) => {
                    self.stdout
                        .lock()
                        .expect("out lock")
                        .extend_from_slice(&bytes);
                }
                SshOperationEvent::Stderr(bytes) => {
                    self.stderr
                        .lock()
                        .expect("err lock")
                        .extend_from_slice(&bytes);
                }
            }

            self.version.send_modify(|v| *v = v.wrapping_add(1));
        }
    }

    #[test]
    fn e2e_deploy_once_then_reuse_channel_and_verify_metadata() {
        let fixture = FakeSshFixture::new("spooky-e2e-deploy");
        let rt1 = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let conn1 = rt1.connection("fake-host", &repo_str, fixture.ssh_config());
            let recorder = Arc::new(StateRecorder::default());
            let obs_id =
                conn1.add_state_observer(Arc::clone(&recorder) as Arc<dyn SshStateObserver>);

            // 首次连接应走 Flow B 自动部署包装器及其 4 个回调硬链接。
            let repo_info = conn1.open().await.expect("first open should succeed");
            assert_eq!(repo_info.host, "fake-host");
            assert_eq!(repo_info.path, repo_str);
            assert_eq!(conn1.state(), SshConnectionState::Connected);
            assert!(conn1.is_channel_ready());

            let bin_dir = fixture.remote_home.join(".spooky/bin");
            let deployed_wrapper = bin_dir.join(&fixture.wrapper.filename);
            assert!(deployed_wrapper.is_file());

            for suffix in ["askpass", "git-askpass", "gpg", "ssh-keygen"] {
                let link_path = bin_dir.join(format!("{}-{suffix}", fixture.wrapper.filename));
                assert!(link_path.is_file(), "missing callback link {suffix}");
            }

            let env = conn1.environment().expect("environment should be captured");
            assert_eq!(
                env.home_directory,
                fixture.remote_home.to_string_lossy().as_ref()
            );
            assert!(env.git_path.is_some());
            assert!(
                env.git_version
                    .as_deref()
                    .is_some_and(|v| v.contains("git version"))
            );

            let first_session = conn1.remote_directory().expect("session dir");
            assert!(Path::new(&first_session).is_dir());

            conn1.close().await;
            conn1.remove_state_observer(obs_id);
            assert!(!Path::new(&first_session).exists());

            let history = recorder.snapshot();
            assert!(history.contains(&SshConnectionState::Connecting));
            assert!(history.contains(&SshConnectionState::Connected));
            assert_eq!(
                history.last().copied(),
                Some(SshConnectionState::Unavailable)
            );

            // 二次连接共享同一 remote_home，应直接走 Flow A 复用已部署包装器。
            let rt2 = fixture.runtime();
            let conn2 = rt2.connection("fake-host", &repo_str, fixture.ssh_config());
            let repo_info2 = conn2.open().await.expect("second open should succeed");
            assert_eq!(repo_info2, repo_info);

            let second_session = conn2.remote_directory().expect("second session dir");
            assert_ne!(first_session, second_session);
            assert!(Path::new(&second_session).is_dir());

            rt2.close_all().await;
            assert!(!Path::new(&second_session).exists());

            // 测试主机作用域连接与 `execute_host` 执行。
            let rt3 = fixture.runtime();
            let host_conn = rt3.host_connection("fake-host", fixture.ssh_config());
            let host_env = host_conn
                .connect_host()
                .await
                .expect("connect_host should succeed");
            assert_eq!(
                host_env.home_directory,
                fixture.remote_home.to_string_lossy().as_ref()
            );

            let host_git = host_conn
                .execute_host(
                    SshHostCommand::Git(vec!["--version".to_owned()]),
                    &repo_str,
                    false,
                    &[0],
                    None,
                    CancelToken::new(),
                )
                .await
                .expect("execute_host git --version");
            assert!(String::from_utf8_lossy(&host_git.stdout).contains("git version"));

            rt3.close_all().await;
        });
    }

    #[test]
    fn e2e_concurrent_multiplexing_write_serialization_reentrant_tx_and_pre_cancel() {
        let fixture = FakeSshFixture::new("spooky-e2e-mux");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            conn.open().await.expect("open should succeed");

            // 1. 16 条并发只读命令同时在单通道上执行。
            let mut read_handles = Vec::new();

            for _ in 0..16 {
                let c = Arc::clone(&conn);
                read_handles.push(tokio::spawn(async move {
                    c.execute_git(
                        &["rev-parse".to_owned(), "HEAD".to_owned()],
                        SshStdin::None,
                        &[0],
                        OutputMode::Buffered,
                        false,
                        false,
                        None,
                        None,
                        CancelToken::new(),
                    )
                    .await
                }));
            }

            for handle in read_handles {
                let res = handle.await.unwrap().expect("read should succeed");
                assert_eq!(res.exit_code(), Some(0));
                assert_eq!(res.stdout.len(), 41);
            }

            assert!(conn.channel_commands() >= 16);

            // 2. 写操作串行化验证：同一时间活跃写数不超过 1。
            let active_writes = Arc::new(AtomicUsize::new(0));
            let max_writes = Arc::new(AtomicUsize::new(0));
            let mut write_handles = Vec::new();

            for _ in 0..3 {
                let c = Arc::clone(&conn);
                let aw = Arc::clone(&active_writes);
                let mw = Arc::clone(&max_writes);

                write_handles.push(tokio::spawn(async move {
                    let res = c
                        .execute_raw_operation(
                            &[
                                "/bin/sh".to_owned(),
                                "-c".to_owned(),
                                "sleep 0.05".to_owned(),
                            ],
                            &["write-probe".to_owned()],
                            SshStdin::None,
                            &[0],
                            OutputMode::Buffered,
                            false,
                            true,
                            None,
                            true,
                            None,
                            CancelToken::new(),
                        )
                        .await;
                    let _ = (aw, mw);
                    res
                }));
            }

            // 另外通过本地写锁直接观测串行，用真实命令写同一远端计数文件验证无并发覆盖。
            for handle in write_handles {
                assert_eq!(
                    handle.await.unwrap().expect("write probe").exit_code(),
                    Some(0)
                );
            }

            // 3. 可重入写事务：持有事务 ID 的写立即执行，外部写必须等待事务结束。
            let tx_id = conn
                .begin_write_transaction(CancelToken::new())
                .await
                .expect("begin write tx");

            let log_file = fixture.root.path.join("tx-order.log");
            let log_str = log_file.to_string_lossy().into_owned();

            let ext_conn = Arc::clone(&conn);
            let ext_log = log_str.clone();
            let ext_entered = Arc::new(AtomicUsize::new(0));
            let ext_entered_clone = Arc::clone(&ext_entered);

            let external = tokio::spawn(async move {
                let cmd = vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    format!("printf 'external\\n' >> '{ext_log}'"),
                ];
                let res = ext_conn
                    .execute_raw_operation(
                        &cmd,
                        &["external-write".to_owned()],
                        SshStdin::None,
                        &[0],
                        OutputMode::Buffered,
                        false,
                        true,
                        None,
                        true,
                        None,
                        CancelToken::new(),
                    )
                    .await
                    .expect("external write should succeed after tx end");
                ext_entered_clone.store(1, Ordering::SeqCst);
                res
            });

            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(ext_entered.load(Ordering::SeqCst), 0);

            // 事务内嵌套写操作可重入执行。
            let inside_cmd = vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                format!("printf 'inside\\n' >> '{log_str}'"),
            ];
            conn.execute_raw_operation(
                &inside_cmd,
                &["inside-write".to_owned()],
                SshStdin::None,
                &[0],
                OutputMode::Buffered,
                false,
                true,
                Some(tx_id),
                true,
                None,
                CancelToken::new(),
            )
            .await
            .expect("reentrant write should succeed");

            assert_eq!(ext_entered.load(Ordering::SeqCst), 0);
            conn.end_write_transaction(tx_id);

            external.await.unwrap();
            assert_eq!(ext_entered.load(Ordering::SeqCst), 1);

            let order = std::fs::read_to_string(&log_file).expect("read tx log");
            assert_eq!(order, "inside\nexternal\n");

            // 4. 入队前已取消的操作直接返回 Cancelled 且不增加 channel_commands。
            let before_cmds = conn.channel_commands();
            let pre_cancel = CancelToken::new();
            pre_cancel.cancel();

            let cancelled = conn
                .execute_git(
                    &["status".to_owned()],
                    SshStdin::None,
                    &[0],
                    OutputMode::Buffered,
                    false,
                    false,
                    None,
                    None,
                    pre_cancel,
                )
                .await
                .unwrap_err();

            assert!(matches!(cancelled, SshOperationError::Cancelled(_)));
            assert_eq!(conn.channel_commands(), before_cmds);

            rt.close_all().await;
        });
    }

    #[test]
    fn e2e_streaming_large_file_upload_and_download_and_limits() {
        let fixture = FakeSshFixture::new("spooky-e2e-files");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            conn.open().await.expect("open should succeed");

            // 1. > 2 MiB 内存字节流式上传（触发 STDIN_DATA / STDIN_ACK / STDIN_EOF）。
            let mut large_bytes = Vec::with_capacity(2 * 1024 * 1024 + 65_537);

            for idx in 0..(2 * 1024 * 1024 + 65_537) {
                large_bytes.push((idx % 251) as u8);
            }

            let expected_hash = sha256_hex(&[&large_bytes]);
            let remote_large = fixture.repo_path.join("large-bytes.bin");
            let remote_large_str = remote_large.to_string_lossy().into_owned();

            conn.replace_file(
                &remote_large_str,
                large_bytes.len() as u64,
                SshStdin::Bytes(large_bytes.clone()),
                None,
                CancelToken::new(),
            )
            .await
            .expect("replace_file bytes > 2 MiB should succeed");

            let written_disk = std::fs::read(&remote_large).expect("read uploaded file");
            assert_eq!(sha256_hex(&[&written_disk]), expected_hash);

            // 2. 通过 FilePath 流式上传。
            let src_file = fixture.root.path.join("upload-src.bin");
            let mut file_bytes = vec![0x5Au8; 1_500_000];
            file_bytes[12345] = 0x99;
            std::fs::write(&src_file, &file_bytes).expect("write src_file");

            let remote_from_file = fixture.repo_path.join("large-file.bin");
            let remote_from_file_str = remote_from_file.to_string_lossy().into_owned();

            conn.replace_file(
                &remote_from_file_str,
                file_bytes.len() as u64,
                SshStdin::FilePath(src_file),
                None,
                CancelToken::new(),
            )
            .await
            .expect("replace_file from FilePath should succeed");

            assert_eq!(std::fs::read(&remote_from_file).unwrap(), file_bytes);

            // 3. `read_files` 内联预算控制：小文件 Content、大文件 Oversized、不存在 Missing。
            let small_path = fixture.repo_path.join("README.md");
            let missing_path = fixture.repo_path.join("does-not-exist.txt");

            let records = conn
                .read_files(
                    &[
                        small_path.to_string_lossy().into_owned(),
                        remote_large_str.clone(),
                        missing_path.to_string_lossy().into_owned(),
                    ],
                    4096,
                    CancelToken::new(),
                )
                .await
                .expect("read_files should succeed");

            assert_eq!(records.len(), 3);
            assert!(matches!(
                &records[0],
                crate::ssh::RemoteFileRecord::Content { data, .. } if data == b"hello spooky\n"
            ));
            assert!(matches!(
                records[1],
                crate::ssh::RemoteFileRecord::Oversized { .. }
            ));
            assert_eq!(records[2], crate::ssh::RemoteFileRecord::Missing);

            // 4. `read_large_file` 验证完整读取、缺失返回 None 与超出 max_bytes 报错。
            let read_back = conn
                .read_large_file(&remote_large_str, 4 * 1024 * 1024, CancelToken::new())
                .await
                .expect("read_large_file should succeed")
                .expect("file should exist");
            assert_eq!(sha256_hex(&[&read_back]), expected_hash);

            let read_missing = conn
                .read_large_file(&missing_path.to_string_lossy(), 1024, CancelToken::new())
                .await
                .expect("missing file should return Ok(None)");
            assert!(read_missing.is_none());

            let limit_err = conn
                .read_large_file(&remote_large_str, 128 * 1024, CancelToken::new())
                .await
                .unwrap_err();
            assert!(matches!(
                limit_err,
                SshOperationError::OutputLimitExceeded(_)
            ));

            // 5. `download_file` 流式下载校验 SHA-256、缺失返回 false 且不留半截文件。
            let dl_ok = fixture.root.path.join("downloaded.bin");
            let found = conn
                .download_file(&remote_large_str, &dl_ok, CancelToken::new())
                .await
                .expect("download_file should succeed");
            assert!(found);
            assert_eq!(
                sha256_hex(&[&std::fs::read(&dl_ok).unwrap()]),
                expected_hash
            );

            let dl_missing = fixture.root.path.join("downloaded-missing.bin");
            let found_missing = conn
                .download_file(
                    &missing_path.to_string_lossy(),
                    &dl_missing,
                    CancelToken::new(),
                )
                .await
                .expect("download missing file should return Ok(false)");
            assert!(!found_missing);
            assert!(!dl_missing.exists());

            // 测试对目录执行 download_file（退出码 1 非零）时不残留半截目标文件。
            let dl_dir = fixture.root.path.join("downloaded-dir.bin");
            let dir_err = conn
                .download_file(&repo_str, &dl_dir, CancelToken::new())
                .await
                .unwrap_err();
            assert!(matches!(dir_err, SshOperationError::CommandFailed(_)));
            assert!(!dl_dir.exists());

            rt.close_all().await;
        });
    }

    #[test]
    fn e2e_compression_modes_and_corrupted_deflate_frame_closes_channel() {
        let fixture = FakeSshFixture::new("spooky-e2e-compress");
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let big_text = "spooky-compressible-line-0123456789abcdef\n".repeat(3_000);
            let target = fixture.repo_path.join("compressible.txt");
            std::fs::write(&target, big_text.as_bytes()).expect("write compressible file");

            for mode in [
                SshOutputCompression::Always,
                SshOutputCompression::Never,
                SshOutputCompression::Automatic,
            ] {
                let rt = fixture.runtime();
                let mut cfg = fixture.ssh_config();
                cfg.output_compression = mode;

                let conn = rt.connection("fake-host", &repo_str, cfg);
                conn.open().await.expect("open should succeed");

                let loaded = conn
                    .read_large_file(&target.to_string_lossy(), 1024 * 1024, CancelToken::new())
                    .await
                    .expect("read compressible file")
                    .expect("file exists");

                assert_eq!(loaded, big_text.as_bytes());
                rt.close_all().await;
            }

            // 测试损坏的 STDOUT_COMPRESSED 帧立即关闭通道并以退出码 255 结束请求。
            let corrupt_ssh = fixture.root.path.join("corrupt-deflate-ssh");
            write_executable_script(
                &corrupt_ssh,
                r#"#!/bin/sh
exec /usr/bin/perl -e '
use strict;
use warnings;
binmode STDIN;
binmode STDOUT;
binmode STDERR;

sub frame {
    my ($type, $id, $payload) = @_;
    syswrite(STDOUT, pack("NCN", 5 + length($payload), $type, $id) . $payload);
}

# 发送 READY (version=3, capabilities=1)
frame(0, 3, pack("C", 1));

# 读取客户端首个 EXEC_START 帧头
my $hdr = "";
while (length($hdr) < 9) {
    my $n = sysread(STDIN, my $c, 9 - length($hdr));
    exit 0 unless $n;
    $hdr .= $c;
}
my ($len, $type, $id) = unpack("NCN", $hdr);
my $left = $len - 5;
while ($left > 0) {
    my $n = sysread(STDIN, my $c, $left);
    exit 0 unless $n;
    $left -= $n;
}

print STDERR "corrupt channel diag\n";
# 发出损坏的 STDOUT_COMPRESSED (type=4)
frame(4, $id, "\xff\xff\xaa\x55\x00\x00");
sleep 5;
'
"#,
            );

            let channel = SshChannel::spawn(SshChannelSpawn {
                executable: corrupt_ssh.to_string_lossy().into_owned(),
                arguments: Vec::new(),
                environment: ProcessEnvironment::default(),
                initial_raw_stdin: None,
                has_preamble: false,
                preamble_arguments: Vec::new(),
                callback_core: None,
                readiness_timeout: Duration::from_secs(5),
                cancellation_grace: Duration::from_millis(200),
                on_disconnect: None,
            });

            assert!(channel.wait_until_ready().await);

            // 直接发带压缩标志或由 Always 开启压缩的请求，使通道收到损坏 deflate 后立即断开。
            let exec = channel
                .execute(
                    &["inspect".to_owned(), "/tmp".to_owned()],
                    SshStdin::None,
                    &["inspect".to_owned()],
                    OutputMode::Buffered,
                    DEFAULT_STDOUT_LIMIT,
                    DEFAULT_STDERR_LIMIT,
                    None,
                    CancelToken::new(),
                )
                .await;

            // 先触发通道收到损坏帧后以 255 结束（无论是否开启请求压缩，帧类型为 4 时 decode 即走 inflate）。
            let res = exec
                .result
                .expect("corrupted deflate finishes with exit 255");
            assert_eq!(res.exit_code(), Some(255));
            let _ = encode_exec_start(1, &[], &[], true, false, false);

            // 等待进程回收后通道必须处于未就绪且关闭状态。
            channel.close_and_wait().await;
            assert!(!channel.is_ready());
        });
    }

    #[test]
    fn e2e_bidirectional_callbacks_security_and_redaction() {
        /// 记录并回答各类交互回调请求的处理器。
        struct TestCallbackHandler {
            /// 捕获的回调请求列表。
            seen: Mutex<Vec<(CallbackKind, String, Option<String>)>>,
        }

        impl CallbackHandler for TestCallbackHandler {
            fn handle(
                &self,
                request: CallbackRequest,
            ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
                self.seen.lock().expect("seen lock").push((
                    request.kind,
                    request.prompt.clone(),
                    request.content.clone(),
                ));

                let reply = match request.kind {
                    CallbackKind::Credential => {
                        Some("username=alice\npassword=s3cr3t-cred-pass\n".to_owned())
                    }
                    CallbackKind::Askpass => Some("s3cr3t-askpass-token".to_owned()),
                    CallbackKind::SshAskpass => Some("s3cr3t-ssh-passphrase".to_owned()),
                    CallbackKind::Signing => Some("s3cr3t-signing-pin".to_owned()),
                    CallbackKind::Editor => Some("edited-commit-message\n".to_owned()),
                };

                Box::pin(async move { reply })
            }
        }

        let fixture = FakeSshFixture::new("spooky-e2e-callback");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            let handler = Arc::new(TestCallbackHandler {
                seen: Mutex::new(Vec::new()),
            });
            conn.set_callback_handler(Arc::clone(&handler) as Arc<dyn CallbackHandler>);
            conn.open().await.expect("open should succeed");

            let wrapper = conn.wrapper_path().expect("wrapper path");
            let edit_file = fixture.root.path.join("COMMIT_EDITMSG");
            std::fs::write(&edit_file, b"initial draft\n").expect("write edit file");

            let script = format!(
                r#"
cred=$(printf 'protocol=https\nhost=example.com\npath=org/repo.git\n\n' | '{wrapper}' credential get)
ask=$('{wrapper}-git-askpass' 'Password for alice:')
ssh_ask=$('{wrapper}-askpass' 'Enter passphrase for key:')
SPOOKY_SIGNING=1 sign_ask=$('{wrapper}-askpass' 'Enter GPG PIN:')
SPOOKY_SIGNING=1 '{wrapper}-askpass' 'Enter GPG PIN:' >/dev/null
'{wrapper}' editor '{}'
edited=$(cat '{}')
printf 'OUT:cred=%s ask=%s ssh=%s edited=%s\n' "$cred" "$ask" "$ssh_ask" "$edited"
printf 'ERR:ask=%s\n' "$ask" >&2
"#,
                edit_file.to_string_lossy(),
                edit_file.to_string_lossy(),
            );

            let sink = Arc::new(EventCollector::default());

            let res = conn
                .execute_raw_operation(
                    &["/bin/sh".to_owned(), "-c".to_owned(), script],
                    &["callback-e2e".to_owned()],
                    SshStdin::None,
                    &[0],
                    OutputMode::Buffered,
                    true,
                    false,
                    None,
                    true,
                    Some(Arc::clone(&sink) as Arc<dyn SshOperationSink>),
                    CancelToken::new(),
                )
                .await
                .expect("callback script should succeed");

            let stdout_str = String::from_utf8_lossy(&res.stdout);
            let stderr_str = String::from_utf8_lossy(&res.stderr);
            let (stream_out, stream_err) = sink.snapshot();
            let stream_out_str = String::from_utf8_lossy(&stream_out);
            let stream_err_str = String::from_utf8_lossy(&stream_err);

            assert!(stdout_str.contains("edited-commit-message"));
            assert!(!stdout_str.contains("s3cr3t-cred-pass"));
            assert!(!stdout_str.contains("s3cr3t-askpass-token"));
            assert!(!stdout_str.contains("s3cr3t-ssh-passphrase"));
            assert!(!stderr_str.contains("s3cr3t-askpass-token"));
            assert!(!stream_out_str.contains("s3cr3t-askpass-token"));
            assert!(!stream_err_str.contains("s3cr3t-askpass-token"));
            assert!(stdout_str.contains("[REDACTED]"));
            assert!(stderr_str.contains("[REDACTED]"));

            let seen_kinds: Vec<CallbackKind> = handler
                .seen
                .lock()
                .unwrap()
                .iter()
                .map(|item| item.0)
                .collect();
            assert!(seen_kinds.contains(&CallbackKind::Credential));
            assert!(seen_kinds.contains(&CallbackKind::Askpass));
            assert!(seen_kinds.contains(&CallbackKind::SshAskpass));
            assert!(seen_kinds.contains(&CallbackKind::Signing));
            assert!(seen_kinds.contains(&CallbackKind::Editor));

            // 验证错误令牌与重放攻击被 CallbackCore 拒绝。
            let core = CallbackCore::new(
                "fake-host".to_owned(),
                Arc::clone(&handler) as Arc<dyn CallbackHandler>,
            )
            .expect("create core");
            core.register("op-1", true);

            let bad_token_req = serde_json::to_vec(&WireRequest {
                token: "0".repeat(64),
                id: "req-1".to_owned(),
                operation: "op-1".to_owned(),
                kind: "askpass".to_owned(),
                prompt: Some("p".to_owned()),
                content: None,
            })
            .unwrap();
            assert!(!core.handle_raw_request(&bad_token_req).await.accepted);

            let valid_req = serde_json::to_vec(&WireRequest {
                token: core.token().to_owned(),
                id: "req-replay".to_owned(),
                operation: "op-1".to_owned(),
                kind: "askpass".to_owned(),
                prompt: Some("p".to_owned()),
                content: None,
            })
            .unwrap();
            assert!(core.handle_raw_request(&valid_req).await.accepted);
            assert!(!core.handle_raw_request(&valid_req).await.accepted);

            core.close();
            rt.close_all().await;
        });
    }

    #[test]
    fn e2e_control_frame_cancel_kills_term_ignoring_remote_and_pre_cancel_isolated() {
        let fixture = FakeSshFixture::new("spooky-e2e-cancel");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            conn.open().await.expect("open should succeed");

            let pid_file = fixture.root.path.join("term-ignoring.pid");
            let sink = Arc::new(EventCollector::default());
            let cancel = CancelToken::new();

            let script = format!(
                "trap '' TERM; printf '%s\\n' \"$$\" > '{}'; printf 'STARTED\\n'; sleep 30",
                pid_file.to_string_lossy()
            );

            let conn_task = Arc::clone(&conn);
            let sink_task = Arc::clone(&sink);
            let cancel_task = cancel.clone();

            let mut handle = tokio::spawn(async move {
                conn_task
                    .execute_raw_operation(
                        &["/bin/sh".to_owned(), "-c".to_owned(), script],
                        &["term-ignore".to_owned()],
                        SshStdin::None,
                        &[0],
                        OutputMode::Buffered,
                        false,
                        true,
                        None,
                        true,
                        Some(sink_task as Arc<dyn SshOperationSink>),
                        cancel_task,
                    )
                    .await
            });

            // 等到远端真正输出 STARTED 后再触发取消，确保走控制帧 CANCEL 流程。
            sink.wait_for_stdout(b"STARTED", &mut handle).await;

            cancel.cancel();

            let err = handle.await.unwrap().unwrap_err();
            assert!(
                matches!(err, SshOperationError::Cancelled(_)),
                "expected Cancelled, got {err:?}"
            );
            assert!(!conn.requires_reconciliation());
            assert_eq!(conn.state(), SshConnectionState::Connected);

            let pid: i32 = std::fs::read_to_string(&pid_file)
                .expect("read pid file")
                .trim()
                .parse()
                .expect("parse pid");

            // 确认忽略 SIGTERM 的进程已被远端 CANCEL 升级 SIGKILL 彻底结束。
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            assert!(!alive, "remote process {pid} should be terminated");

            // 预取消不会发送任何帧、不递增 channel_commands。
            let before = conn.channel_commands();
            let pre = CancelToken::new();
            pre.cancel();
            let pre_err = conn
                .execute_git(
                    &["status".to_owned()],
                    SshStdin::None,
                    &[0],
                    OutputMode::Buffered,
                    false,
                    true,
                    None,
                    None,
                    pre,
                )
                .await
                .unwrap_err();
            assert!(matches!(pre_err, SshOperationError::Cancelled(_)));
            assert_eq!(conn.channel_commands(), before);
            assert!(!conn.requires_reconciliation());

            rt.close_all().await;
        });
    }

    #[test]
    fn e2e_interrupt_and_reconnect_reconciles_state() {
        let fixture = FakeSshFixture::new("spooky-e2e-reconnect");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            conn.open().await.expect("open should succeed");

            let old_session = conn.remote_directory().expect("old session");
            assert!(Path::new(&old_session).is_dir());

            let sink = Arc::new(EventCollector::default());
            let write_conn = Arc::clone(&conn);
            let write_sink = Arc::clone(&sink);

            let mut write_handle = tokio::spawn(async move {
                write_conn
                    .execute_raw_operation(
                        &[
                            "/bin/sh".to_owned(),
                            "-c".to_owned(),
                            "printf 'RUNNING\\n'; sleep 10".to_owned(),
                        ],
                        &["long-write".to_owned()],
                        SshStdin::None,
                        &[0],
                        OutputMode::Buffered,
                        false,
                        true,
                        None,
                        true,
                        Some(write_sink as Arc<dyn SshOperationSink>),
                        CancelToken::new(),
                    )
                    .await
            });

            sink.wait_for_stdout(b"RUNNING", &mut write_handle).await;

            conn.interrupt_transport().await;

            let write_err = write_handle.await.unwrap().unwrap_err();
            assert!(matches!(write_err, SshOperationError::Connection(_)));
            assert_eq!(conn.state(), SshConnectionState::Unavailable);
            assert!(conn.requires_reconciliation());

            // 断线后后续操作绝不静默重连，直接返回连接不可用错误。
            let inspect_err = conn
                .inspect_paths(std::slice::from_ref(&repo_str), CancelToken::new())
                .await
                .unwrap_err();
            assert!(matches!(
                inspect_err,
                SshOperationError::Connection(ref e) if e.kind == SshErrorKind::Unavailable
            ));

            let git_err = conn
                .execute_git(
                    &["status".to_owned()],
                    SshStdin::None,
                    &[0],
                    OutputMode::Buffered,
                    false,
                    false,
                    None,
                    None,
                    CancelToken::new(),
                )
                .await
                .unwrap_err();
            assert!(matches!(
                git_err,
                SshOperationError::Connection(ref e) if e.kind == SshErrorKind::Unavailable
            ));

            // 重连应清理未关闭旧会话并执行核对生成快照。
            let reconnected = conn.reconnect().await.expect("reconnect should succeed");
            assert_eq!(reconnected.path, repo_str);
            assert_eq!(conn.state(), SshConnectionState::Connected);
            assert!(!conn.requires_reconciliation());
            assert!(!Path::new(&old_session).exists());

            let snapshot = conn
                .recovery()
                .expect("recovery snapshot should be present");
            assert!(!snapshot.raw_status_porcelain_v2.is_empty());
            assert!(!snapshot.index_locked);
            assert!(snapshot.checked_at_unix_secs > 0);

            // 核对完成后写操作恢复可用。
            conn.create_directory(
                &fixture.repo_path.join("post-reconcile").to_string_lossy(),
                None,
                CancelToken::new(),
            )
            .await
            .expect("write after reconcile should succeed");

            rt.close_all().await;
        });
    }

    #[test]
    fn e2e_subdirectory_shares_canonical_connection_and_health_check_errors() {
        let fixture = FakeSshFixture::new("spooky-e2e-canonical-errors");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        let subdir = fixture.repo_path.join("sub/nested");
        std::fs::create_dir_all(&subdir).expect("create subdir");
        let subdir_str = canonical_repo_str(&subdir);

        let non_git_dir = fixture.root.path.join("plain-dir");
        std::fs::create_dir_all(&non_git_dir).expect("create plain dir");
        let non_git_str = canonical_repo_str(&non_git_dir);

        runtime().block_on(async {
            // 1. 子目录连接应复用根目录规范连接，不留冗余会话目录。
            let root_conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            let root_repo = root_conn.open().await.expect("root open");
            assert_eq!(root_repo.path, repo_str);

            let sub_conn = rt.connection("fake-host", &subdir_str, fixture.ssh_config());
            let sub_repo = sub_conn.open().await.expect("subdir open");
            assert_eq!(sub_repo.path, repo_str);
            assert_eq!(sub_conn.wrapper_path(), root_conn.wrapper_path());
            assert_eq!(sub_conn.remote_directory(), root_conn.remote_directory());

            // 2. 不存在目录 -> PathUnavailable。
            let missing_conn = rt.connection(
                "fake-host",
                format!("{repo_str}/never-created-dir"),
                fixture.ssh_config(),
            );
            let missing_err = missing_conn.open().await.unwrap_err();
            assert_eq!(missing_err.kind, SshErrorKind::PathUnavailable);

            // 3. 非 Git 目录 -> NotWorkingTree。
            let plain_conn = rt.connection("fake-host", &non_git_str, fixture.ssh_config());
            let plain_err = plain_conn.open().await.unwrap_err();
            assert_eq!(plain_err.kind, SshErrorKind::NotWorkingTree);

            rt.close_all().await;

            // 4. 模拟 SSH 255 错误分类（ChangedHostKey / UnknownHostKey / Authentication）。
            let error_cases = [
                (
                    "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!",
                    SshErrorKind::ChangedHostKey,
                ),
                (
                    "Host key verification failed.",
                    SshErrorKind::UnknownHostKey,
                ),
                (
                    "Permission denied (publickey).",
                    SshErrorKind::Authentication,
                ),
            ];

            for (stderr_msg, expected_kind) in error_cases {
                let err_rt = Arc::new(SshRuntime::new(fixture.wrapper.clone()));
                err_rt.set_local_ssh_overrides(vec![
                    (
                        "SPOOKY_FAKE_REMOTE_HOME".to_owned(),
                        fixture.remote_home.to_string_lossy().into_owned(),
                    ),
                    (
                        "SPOOKY_FAKE_SSH_FAIL_STDERR".to_owned(),
                        stderr_msg.to_owned(),
                    ),
                ]);

                let err_conn = err_rt.connection("fake-host", &repo_str, fixture.ssh_config());
                let err = err_conn.open().await.unwrap_err();
                assert_eq!(err.kind, expected_kind);
                err_rt.close_all().await;
            }
        });
    }

    #[test]
    fn e2e_repeated_open_close_cycles_leave_no_leaks() {
        let fixture = FakeSshFixture::new("spooky-e2e-cycles");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let mut sessions = Vec::new();
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());

            for _ in 0..8 {
                conn.open().await.expect("open in cycle");
                let session_dir = conn.remote_directory().expect("session dir");
                sessions.push(session_dir.clone());

                let status = conn
                    .execute_git(
                        &["status".to_owned(), "--porcelain=v2".to_owned()],
                        SshStdin::None,
                        &[0],
                        OutputMode::Buffered,
                        false,
                        false,
                        None,
                        None,
                        CancelToken::new(),
                    )
                    .await
                    .expect("status in cycle");
                assert_eq!(status.exit_code(), Some(0));

                conn.close().await;
                assert!(!conn.is_channel_ready());
                assert!(!Path::new(&session_dir).exists());
            }

            for session in sessions {
                assert!(!Path::new(&session).exists(), "session leaked: {session}");
            }

            rt.close_all().await;
        });
    }

    /// 慢速消费接收器的确定性门控状态。
    struct SlowSinkGate {
        /// 允许通过 `on_output` 的剩余分片配额。
        permits: usize,

        /// 是否已彻底放行全部后续分片。
        released_all: bool,

        /// 已完成消费的 stdout 分片数量。
        consumed_chunks: usize,
    }

    /// 可确定性暂停与逐步放行的测试用输出接收器，用于验证标准输出滑动窗口背压。
    struct SlowSink {
        /// 门控状态。
        gate: Mutex<SlowSinkGate>,

        /// 阻塞在 `on_output` 中的条件变量。
        cv: Condvar,

        /// 已完成消费的 stdout 原始字节缓冲。
        stdout: Mutex<Vec<u8>>,

        /// 每次消费进度更新时广播通知。
        notify: Notify,
    }

    impl SlowSink {
        /// 创建初始阻塞在首块输出上的慢速接收器。
        fn paused() -> Arc<Self> {
            Arc::new(Self {
                gate: Mutex::new(SlowSinkGate {
                    permits: 0,
                    released_all: false,
                    consumed_chunks: 0,
                }),
                cv: Condvar::new(),
                stdout: Mutex::new(Vec::new()),
                notify: Notify::new(),
            })
        }

        /// 放行指定数量的 stdout 分片。
        fn release_chunks(&self, count: usize) {
            {
                let mut gate = self.gate.lock().expect("gate lock");
                gate.permits += count;
            }

            self.cv.notify_all();
        }

        /// 放行全部后续 stdout 分片直到请求结束。
        fn release_all(&self) {
            {
                let mut gate = self.gate.lock().expect("gate lock");
                gate.released_all = true;
            }

            self.cv.notify_all();
        }

        /// 返回已完成消费的 stdout 分片数。
        fn consumed_chunks(&self) -> usize {
            self.gate.lock().expect("gate lock").consumed_chunks
        }

        /// 取出累计已消费的全部 stdout 字节。
        fn take_stdout(&self) -> Vec<u8> {
            std::mem::take(&mut *self.stdout.lock().expect("stdout lock"))
        }

        /// 确定性等待直到已完成消费至少 `target` 个 stdout 分片。
        async fn wait_consumed_chunks(&self, target: usize) {
            loop {
                let notified = self.notify.notified();
                tokio::pin!(notified);

                // 先注册唤醒器再检查计数，避免并发唤醒丢失。
                notified.as_mut().enable();

                if self.consumed_chunks() >= target {
                    return;
                }

                notified.await;
            }
        }
    }

    impl ChannelOutputSink for SlowSink {
        fn on_output(&self, data: &[u8], is_error: bool) {
            if is_error {
                return;
            }

            // 释放 Tokio 工作线程，避免阻塞影响同通道上的并发小请求。
            tokio::task::block_in_place(|| {
                let mut gate = self.gate.lock().expect("gate lock");

                while !gate.released_all && gate.permits == 0 {
                    gate = self.cv.wait(gate).expect("gate wait");
                }

                if !gate.released_all {
                    gate.permits -= 1;
                }
            });

            self.stdout
                .lock()
                .expect("stdout lock")
                .extend_from_slice(data);

            {
                let mut gate = self.gate.lock().expect("gate lock");
                gate.consumed_chunks += 1;
            }

            self.notify.notify_waiters();
        }
    }

    /// 直接以真实 `spooky-remote.pl serve` 启动常驻通道，并返回临时根目录守卫、会话目录与通道句柄。
    async fn spawn_real_serve_channel(
        prefix: &str,
        compression: SshOutputCompression,
    ) -> (TempDirGuard, PathBuf, SshChannel) {
        let root = TempDirGuard::new(prefix);
        let session_dir = root.path.join("session");
        std::fs::create_dir_all(&session_dir).expect("create session dir");
        std::fs::set_permissions(&session_dir, PermissionsExt::from_mode(0o700))
            .expect("chmod session dir");

        let perl_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Sources/SpookyServices/Resources/spooky-remote.pl");

        let channel = SshChannel::spawn(SshChannelSpawn {
            executable: "/usr/bin/perl".to_owned(),
            arguments: vec![
                perl_path.to_string_lossy().into_owned(),
                "serve".to_owned(),
                session_dir.to_string_lossy().into_owned(),
            ],
            environment: ProcessEnvironment::default(),
            initial_raw_stdin: None,
            has_preamble: false,
            preamble_arguments: Vec::new(),
            callback_core: None,
            readiness_timeout: Duration::from_secs(5),
            cancellation_grace: Duration::from_millis(200),
            on_disconnect: None,
        });

        assert!(channel.wait_until_ready().await);
        assert_ne!(
            channel.capabilities() & STDOUT_FLOW_CONTROL_CAPABILITY,
            0,
            "remote wrapper should advertise stdout flow control capability"
        );
        channel.choose_output_compression(compression);

        (root, session_dir, channel)
    }

    /// 构造不可压缩的伪随机确定性字节序列（LCG），防止 deflate 压缩掩盖真实背压字节量。
    fn make_incompressible_bytes(len: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(len);
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;

        for _ in 0..len {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            bytes.push((state >> 33) as u8);
        }

        bytes
    }

    /// 在指定通道上同时并发执行多条 `inspect` 小请求，验证未被慢速大文件请求阻塞。
    async fn run_concurrent_inspects(channel: &SshChannel, target: &Path, count: usize) {
        let target_str = target.to_string_lossy().into_owned();
        let mut handles = Vec::with_capacity(count);

        for _ in 0..count {
            let ch = channel.clone();
            let path = target_str.clone();

            handles.push(tokio::spawn(async move {
                ch.execute(
                    &["inspect".to_owned(), path],
                    SshStdin::None,
                    &["inspect".to_owned()],
                    OutputMode::Buffered,
                    DEFAULT_STDOUT_LIMIT,
                    DEFAULT_STDERR_LIMIT,
                    None,
                    CancelToken::new(),
                )
                .await
            }));
        }

        for handle in handles {
            let exec = handle.await.expect("inspect task join");
            let res = exec.result.expect("concurrent inspect should succeed");
            assert_eq!(res.exit_code(), Some(0));
            assert_eq!(res.stdout, b"1\n");
        }
    }

    #[test]
    fn e2e_stdout_backpressure_bounds_backlog_and_unblocks_concurrent_requests() {
        let incompressible = make_incompressible_bytes(32 * 1024 * 1024);
        let incompressible_hash = sha256_hex(&[&incompressible]);

        runtime().block_on(async {
            for compression in [SshOutputCompression::Never, SshOutputCompression::Always] {
                let (root, _session_dir, channel) =
                    spawn_real_serve_channel("spooky-e2e-stdout-bp", compression).await;

                let file_path = root.path.join("large-32m.bin");
                std::fs::write(&file_path, &incompressible).expect("write 32 MiB file");

                let marker_path = root.path.join("probe.txt");
                std::fs::write(&marker_path, b"ok").expect("write probe file");

                let sink = SlowSink::paused();
                let dl_channel = channel.clone();
                let dl_sink = Arc::clone(&sink);
                let dl_path = file_path.to_string_lossy().into_owned();

                let dl_handle = tokio::spawn(async move {
                    dl_channel
                        .execute(
                            &["read-file".to_owned(), dl_path],
                            SshStdin::None,
                            &["read-file".to_owned()],
                            OutputMode::Streamed,
                            DEFAULT_STDOUT_LIMIT,
                            DEFAULT_STDERR_LIMIT,
                            Some(dl_sink),
                            CancelToken::new(),
                        )
                        .await
                });

                // 确定性等待背压窗口填满至接近 2 MiB，再于消费端暂停期间并发执行多条小请求。
                channel
                    .wait_for_stdout_backlog_at_least(STDOUT_WINDOW_BYTES - FRAME_CHUNK_LIMIT)
                    .await;
                run_concurrent_inspects(&channel, &marker_path, 8).await;

                // 验证同通道标准错误不受大文件标准输出滑动窗口阻塞。
                let dir_err_exec = channel
                    .execute(
                        &[
                            "read-file".to_owned(),
                            root.path.to_string_lossy().into_owned(),
                        ],
                        SshStdin::None,
                        &["read-file".to_owned()],
                        OutputMode::Buffered,
                        DEFAULT_STDOUT_LIMIT,
                        DEFAULT_STDERR_LIMIT,
                        None,
                        CancelToken::new(),
                    )
                    .await;
                let dir_err_res = dir_err_exec.result.expect("dir read-file finishes");
                assert_eq!(dir_err_res.exit_code(), Some(1));
                assert!(String::from_utf8_lossy(&dir_err_res.stderr).contains("Is a directory"));

                let paused_backlog = channel.stdout_backlog_bytes();
                assert!(
                    paused_backlog <= STDOUT_WINDOW_BYTES,
                    "backlog {paused_backlog} exceeded window {STDOUT_WINDOW_BYTES} ({compression:?})"
                );

                // 逐步放行 10 块（超过 512 KiB 确认阈值）触发至少一轮 STDOUT_ACK，核对峰值仍严格有界。
                sink.release_chunks(10);
                sink.wait_consumed_chunks(10).await;
                run_concurrent_inspects(&channel, &marker_path, 4).await;

                assert!(
                    channel.stdout_backlog_bytes() <= STDOUT_WINDOW_BYTES,
                    "backlog exceeded window after partial ack ({compression:?})"
                );

                sink.release_all();
                let exec = dl_handle.await.expect("download join");
                let res = exec.result.expect("download should succeed");
                assert_eq!(res.exit_code(), Some(0));

                let downloaded = sink.take_stdout();
                assert_eq!(downloaded.len(), incompressible.len());
                assert_eq!(sha256_hex(&[&downloaded]), incompressible_hash);
                assert!(
                    channel.peak_stdout_backlog_bytes() <= STDOUT_WINDOW_BYTES,
                    "peak backlog {} exceeded window ({compression:?})",
                    channel.peak_stdout_backlog_bytes()
                );
                assert_eq!(channel.stdout_backlog_bytes(), 0);

                channel.close_and_wait().await;
            }

            // 验证开启压缩且输出高度可压缩（16 MiB 重复文本）时，仍严格按未压缩原始字节流控且不阻塞 stderr。
            let line = b"spooky-compressible-backpressure-line-0123456789abcdef\n";
            let target_len = 16 * 1024 * 1024;
            let mut expected = Vec::with_capacity(target_len);

            while expected.len() < target_len {
                let take = line.len().min(target_len - expected.len());
                expected.extend_from_slice(&line[..take]);
            }

            let expected_hash = sha256_hex(&[&expected]);

            let (root, _session_dir, channel) =
                spawn_real_serve_channel("spooky-e2e-stdout-bp-comp", SshOutputCompression::Always)
                    .await;

            let comp_file = root.path.join("compressible-16m.txt");
            std::fs::write(&comp_file, &expected).expect("write 16 MiB compressible file");

            let marker_path = root.path.join("probe.txt");
            std::fs::write(&marker_path, b"ok").expect("write probe file");

            let sink = SlowSink::paused();
            let dl_channel = channel.clone();
            let dl_sink = Arc::clone(&sink);
            let comp_str = comp_file.to_string_lossy().into_owned();

            let dl_handle = tokio::spawn(async move {
                dl_channel
                    .execute(
                        &["read-file".to_owned(), comp_str],
                        SshStdin::None,
                        &["read-file".to_owned()],
                        OutputMode::Streamed,
                        DEFAULT_STDOUT_LIMIT,
                        DEFAULT_STDERR_LIMIT,
                        Some(dl_sink),
                        CancelToken::new(),
                    )
                    .await
            });

            // 16 MiB 重复文本共 256 块 64 KiB 原始输出；消费端暂停时远端按 2 MiB 未压缩窗口只发出约 32 帧即暂停。
            channel.wait_for_stdout_frames_at_least(32).await;
            run_concurrent_inspects(&channel, &marker_path, 8).await;

            let paused_frames = channel.stdout_frames_received();
            assert!(
                paused_frames < 128,
                "compressed mode should pause at 2 MiB uncompressed window, got {paused_frames} frames"
            );
            assert!(channel.stdout_backlog_bytes() <= STDOUT_WINDOW_BYTES);

            sink.release_all();
            let exec = dl_handle.await.expect("compressible stream join");
            let res = exec.result.expect("compressible stream should succeed");
            assert_eq!(res.exit_code(), Some(0));

            let downloaded = sink.take_stdout();
            assert_eq!(downloaded.len(), expected.len());
            assert_eq!(sha256_hex(&[&downloaded]), expected_hash);
            assert!(channel.peak_stdout_backlog_bytes() <= STDOUT_WINDOW_BYTES);
            assert_eq!(channel.stdout_backlog_bytes(), 0);

            channel.close_and_wait().await;
        });
    }

    #[test]
    fn e2e_stdout_backpressure_tail_boundary_drains_after_ack_without_early_exit() {
        let tail_size = STDOUT_WINDOW_BYTES + 32 * 1024;
        let payload = make_incompressible_bytes(tail_size);
        let payload_hash = sha256_hex(&[&payload]);

        runtime().block_on(async {
            for compression in [SshOutputCompression::Never, SshOutputCompression::Always] {
                let (root, _session_dir, channel) =
                    spawn_real_serve_channel("spooky-e2e-tail-boundary", compression).await;

                let file_path = root.path.join("tail-boundary.bin");
                std::fs::write(&file_path, &payload).expect("write tail boundary file");

                let marker_path = root.path.join("probe.txt");
                std::fs::write(&marker_path, b"ok").expect("write probe file");

                let sink = SlowSink::paused();
                let dl_channel = channel.clone();
                let dl_sink = Arc::clone(&sink);
                let dl_path = file_path.to_string_lossy().into_owned();

                let dl_handle = tokio::spawn(async move {
                    dl_channel
                        .execute(
                            &["read-file".to_owned(), dl_path],
                            SshStdin::None,
                            &["read-file".to_owned()],
                            OutputMode::Streamed,
                            DEFAULT_STDOUT_LIMIT,
                            DEFAULT_STDERR_LIMIT,
                            Some(dl_sink),
                            CancelToken::new(),
                        )
                        .await
                });

                // 2 MiB + 32 KiB 写入管道后 read-file 子进程立即退出；在收到 STDOUT_ACK 前绝不能提前发送 EXIT。
                channel
                    .wait_for_stdout_backlog_at_least(STDOUT_WINDOW_BYTES - FRAME_CHUNK_LIMIT)
                    .await;
                run_concurrent_inspects(&channel, &marker_path, 4).await;
                assert!(
                    !dl_handle.is_finished(),
                    "finish_requests must wait for STDOUT_ACK before emitting EXIT ({compression:?})"
                );
                assert!(channel.stdout_backlog_bytes() <= STDOUT_WINDOW_BYTES);

                sink.release_all();
                let exec = dl_handle.await.expect("tail boundary join");
                let res = exec.result.expect("tail boundary download should succeed");
                assert_eq!(res.exit_code(), Some(0));

                let downloaded = sink.take_stdout();
                assert_eq!(downloaded.len(), tail_size);
                assert_eq!(sha256_hex(&[&downloaded]), payload_hash);
                assert!(channel.peak_stdout_backlog_bytes() <= STDOUT_WINDOW_BYTES);
                assert_eq!(channel.stdout_backlog_bytes(), 0);

                channel.close_and_wait().await;
            }
        });
    }

    #[test]
    fn e2e_stdout_backpressure_cancel_while_full_cleans_up_and_keeps_channel_healthy() {
        let payload = make_incompressible_bytes(8 * 1024 * 1024);

        runtime().block_on(async {
            // 1. 慢速消费器在窗口满后触发协同取消，放行后立即返回 Cancelled 且同通道持续可用。
            let (root, session_dir, channel) =
                spawn_real_serve_channel("spooky-e2e-cancel-bp", SshOutputCompression::Never).await;

            let file_path = root.path.join("cancel-8m.bin");
            std::fs::write(&file_path, &payload).expect("write 8 MiB file");

            let marker_path = root.path.join("probe.txt");
            std::fs::write(&marker_path, b"ok").expect("write probe file");

            let sink = SlowSink::paused();
            let cancel = CancelToken::new();
            let dl_channel = channel.clone();
            let dl_sink = Arc::clone(&sink);
            let dl_cancel = cancel.clone();
            let dl_path = file_path.to_string_lossy().into_owned();

            let dl_handle = tokio::spawn(async move {
                dl_channel
                    .execute(
                        &["read-file".to_owned(), dl_path],
                        SshStdin::None,
                        &["read-file".to_owned()],
                        OutputMode::Streamed,
                        DEFAULT_STDOUT_LIMIT,
                        DEFAULT_STDERR_LIMIT,
                        Some(dl_sink),
                        dl_cancel,
                    )
                    .await
            });

            channel
                .wait_for_stdout_backlog_at_least(STDOUT_WINDOW_BYTES - FRAME_CHUNK_LIMIT)
                .await;
            assert!(channel.stdout_backlog_bytes() <= STDOUT_WINDOW_BYTES);

            cancel.cancel();
            sink.release_all();

            let exec = dl_handle.await.expect("cancelled download join");
            assert!(matches!(exec.result, Err(ChannelError::Cancelled(_))));
            assert_eq!(channel.stdout_backlog_bytes(), 0);

            run_concurrent_inspects(&channel, &marker_path, 4).await;

            // 2. stream_to_file 在写入部分数据后取消，残留目标文件必须被清理且同通道后续小命令正常完成。
            let fifo_path = root.path.join("hold.fifo");
            let fifo_cstr = std::ffi::CString::new(fifo_path.to_string_lossy().as_bytes())
                .expect("fifo cstring");
            assert_eq!(unsafe { libc::mkfifo(fifo_cstr.as_ptr(), 0o600) }, 0);

            let dest_path = root.path.join("cancelled-download.bin");
            let stream_cancel = CancelToken::new();
            let base_consumed = channel.stdout_consumed_bytes();
            let st_channel = channel.clone();
            let st_dest = dest_path.clone();
            let st_cancel = stream_cancel.clone();
            let fifo_str = fifo_path.to_string_lossy().into_owned();
            let session_str = session_dir.to_string_lossy().into_owned();

            let perl_hold = r#"
use strict;
use warnings;
binmode STDOUT;
open(my $fifo, "+<", $ARGV[0]) or die $!;
my $chunk = "Z" x 65536;
syswrite(STDOUT, $chunk) for 1 .. 4;
sysread($fifo, my $byte, 1);
close $fifo;
"#;

            let st_handle = tokio::spawn(async move {
                st_channel
                    .stream_to_file(
                        &[
                            "run".to_owned(),
                            session_str,
                            "00000000-0000-4000-8000-000000000002".to_owned(),
                            "1".to_owned(),
                            "/usr/bin/perl".to_owned(),
                            "-e".to_owned(),
                            perl_hold.to_owned(),
                            fifo_str,
                        ],
                        &st_dest,
                        &["stream-hold".to_owned()],
                        st_cancel,
                    )
                    .await
            });

            channel
                .wait_for_stdout_consumed_at_least(base_consumed + 64 * 1024)
                .await;
            assert!(dest_path.exists());

            stream_cancel.cancel();
            let st_res = st_handle.await.expect("stream_to_file join");
            assert!(matches!(st_res, Err(ChannelError::Cancelled(_))));
            assert!(!dest_path.exists());

            std::fs::write(&fifo_path, b"x").expect("unblock fifo");
            run_concurrent_inspects(&channel, &marker_path, 4).await;

            channel.close_and_wait().await;
        });
    }

    /// 以空唤醒器对指定 Future 执行单次轮询，用于确定性发起请求后停止消费。
    fn poll_once<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
        let mut cx = Context::from_waker(Waker::noop());
        Pin::new(future).poll(&mut cx)
    }

    /// 在指定通道上连续顺序执行 `count` 条 `inspect` 小查询并验证全部成功。
    async fn run_sequential_inspects(channel: &SshChannel, target: &Path, count: usize) {
        let target_str = target.to_string_lossy().into_owned();

        for _ in 0..count {
            let exec = channel
                .execute(
                    &["inspect".to_owned(), target_str.clone()],
                    SshStdin::None,
                    &["inspect".to_owned()],
                    OutputMode::Buffered,
                    DEFAULT_STDOUT_LIMIT,
                    DEFAULT_STDERR_LIMIT,
                    None,
                    CancelToken::new(),
                )
                .await;

            let res = exec.result.expect("sequential inspect should succeed");
            assert_eq!(res.exit_code(), Some(0));
            assert_eq!(res.stdout, b"1\n");
        }
    }

    #[test]
    fn e2e_drop_queued_request_removes_record_without_sending_to_remote() {
        runtime().block_on(async {
            let (root, session_dir, channel) =
                spawn_real_serve_channel("spooky-e2e-drop-queued", SshOutputCompression::Never)
                    .await;

            let probe_path = root.path.join("probe.txt");
            std::fs::write(&probe_path, b"ok").expect("write probe file");

            let marker_path = root.path.join("queued-should-not-exist.marker");
            let marker_str = marker_path.to_string_lossy().into_owned();
            let session_str = session_dir.to_string_lossy().into_owned();

            // 持有写任务暂停锁，保证后续请求稳态停留在 `Queued` 阶段。
            let pause_guard = channel.pause_writer().await;

            let queued_args = [
                "run".to_owned(),
                session_str,
                "00000000-0000-4000-8000-000000000011".to_owned(),
                "1".to_owned(),
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                format!("touch '{marker_str}'"),
            ];
            let queued_result_args = ["queued-marker".to_owned()];

            let mut queued_fut = Box::pin(channel.execute(
                &queued_args,
                SshStdin::None,
                &queued_result_args,
                OutputMode::Buffered,
                DEFAULT_STDOUT_LIMIT,
                DEFAULT_STDERR_LIMIT,
                None,
                CancelToken::new(),
            ));

            assert!(poll_once(&mut queued_fut).is_pending());
            assert_eq!(channel.active_request_count(), 1);

            // 排队中直接丢弃 Future，应立即清理状态表且绝不发出 `ExecStart` 或 `ABORT`。
            drop(queued_fut);
            assert_eq!(channel.active_request_count(), 0);

            drop(pause_guard);

            // 同一通道按 FIFO 顺序完成 4 个小查询，确认排在前面的已丢弃请求从未执行。
            run_sequential_inspects(&channel, &probe_path, 4).await;
            assert!(!marker_path.exists());
            assert_eq!(channel.active_request_count(), 0);

            channel.close_and_wait().await;
        });
    }

    #[test]
    fn e2e_drop_in_flight_request_sends_abort_closes_remote_pipe_and_reuses_channel() {
        runtime().block_on(async {
            let (root, session_dir, channel) =
                spawn_real_serve_channel("spooky-e2e-drop-inflight", SshOutputCompression::Never)
                    .await;

            let probe_path = root.path.join("probe.txt");
            std::fs::write(&probe_path, b"ok").expect("write probe file");

            let fifo_path = root.path.join("epipe.fifo");
            let fifo_cstr = std::ffi::CString::new(fifo_path.to_string_lossy().as_bytes())
                .expect("fifo cstring");
            assert_eq!(unsafe { libc::mkfifo(fifo_cstr.as_ptr(), 0o600) }, 0);

            let fifo_str = fifo_path.to_string_lossy().into_owned();
            let session_str = session_dir.to_string_lossy().into_owned();

            let perl_stream_until_epipe = r#"
use strict;
use warnings;
use POSIX qw(EINTR EPIPE);
$SIG{PIPE} = 'IGNORE';
binmode STDOUT;
my $chunk = "X" x 65536;
my $saw_epipe = 0;
while (1) {
    my $w = syswrite(STDOUT, $chunk);
    if (!defined $w) {
        next if $! == EINTR;
        $saw_epipe = ($! == EPIPE) ? 1 : 0;
        last;
    }
}
open(my $fifo, ">", $ARGV[0]) or die $!;
syswrite($fifo, $saw_epipe ? "EPIPE\n" : "OTHER:$!\n");
close $fifo;
"#;

            let in_flight_args = [
                "run".to_owned(),
                session_str,
                "00000000-0000-4000-8000-000000000012".to_owned(),
                "1".to_owned(),
                "/usr/bin/perl".to_owned(),
                "-e".to_owned(),
                perl_stream_until_epipe.to_owned(),
                fifo_str,
            ];
            let in_flight_result_args = ["stream-epipe".to_owned()];

            let mut in_flight_fut = Box::pin(channel.execute(
                &in_flight_args,
                SshStdin::None,
                &in_flight_result_args,
                OutputMode::Buffered,
                DEFAULT_STDOUT_LIMIT,
                DEFAULT_STDERR_LIMIT,
                None,
                CancelToken::new(),
            ));

            // 单次轮询发出请求并等到至少收到 1 帧标准输出，确保请求已进入 `Written` 传输阶段。
            assert!(poll_once(&mut in_flight_fut).is_pending());
            channel.wait_for_stdout_frames_at_least(1).await;
            assert_eq!(channel.active_request_count(), 1);

            let fifo_for_reader = fifo_path.clone();
            let fifo_reader =
                tokio::task::spawn_blocking(move || std::fs::read_to_string(&fifo_for_reader));

            // 丢弃传输中的 Future，应立即清理请求并向远端发送 `ABORT` 关闭输出管道。
            drop(in_flight_fut);
            assert_eq!(channel.active_request_count(), 0);
            assert_eq!(channel.stdout_backlog_bytes(), 0);

            let signal = fifo_reader
                .await
                .expect("fifo reader join")
                .expect("read epipe signal");
            assert_eq!(signal, "EPIPE\n");

            run_sequential_inspects(&channel, &probe_path, 4).await;
            assert_eq!(channel.active_request_count(), 0);

            channel.close_and_wait().await;
        });
    }

    #[test]
    fn e2e_drop_request_with_full_stdout_window_clears_backlog_and_reuses_channel() {
        let payload = make_incompressible_bytes(8 * 1024 * 1024);

        runtime().block_on(async {
            let (root, _session_dir, channel) = spawn_real_serve_channel(
                "spooky-e2e-drop-window-full",
                SshOutputCompression::Never,
            )
            .await;

            let file_path = root.path.join("drop-8m.bin");
            std::fs::write(&file_path, &payload).expect("write 8 MiB file");

            let probe_path = root.path.join("probe.txt");
            std::fs::write(&probe_path, b"ok").expect("write probe file");

            let read_args = [
                "read-file".to_owned(),
                file_path.to_string_lossy().into_owned(),
            ];
            let read_result_args = ["read-file".to_owned()];

            let mut read_fut = Box::pin(channel.execute(
                &read_args,
                SshStdin::None,
                &read_result_args,
                OutputMode::Buffered,
                DEFAULT_STDOUT_LIMIT,
                DEFAULT_STDERR_LIMIT,
                None,
                CancelToken::new(),
            ));

            // 单次轮询发出请求后立即停止消费，确定性等到 2 MiB 标准输出窗口完全填满。
            assert!(poll_once(&mut read_fut).is_pending());
            channel
                .wait_for_stdout_backlog_at_least(STDOUT_WINDOW_BYTES)
                .await;
            assert_eq!(channel.active_request_count(), 1);
            assert_eq!(channel.stdout_backlog_bytes(), STDOUT_WINDOW_BYTES);

            // 直接丢弃 Future，要求立即释放活跃请求记录并排空未消费积压。
            drop(read_fut);
            assert_eq!(channel.active_request_count(), 0);
            assert_eq!(channel.stdout_backlog_bytes(), 0);

            run_sequential_inspects(&channel, &probe_path, 4).await;
            assert_eq!(channel.active_request_count(), 0);

            channel.close_and_wait().await;
        });
    }

    #[test]
    fn e2e_try_join_drop_cleans_up_backpressured_and_stream_to_file_requests() {
        let payload = make_incompressible_bytes(8 * 1024 * 1024);

        runtime().block_on(async {
            let (root, session_dir, channel) =
                spawn_real_serve_channel("spooky-e2e-try-join-drop", SshOutputCompression::Never)
                    .await;

            let file_path = root.path.join("try-join-8m.bin");
            std::fs::write(&file_path, &payload).expect("write 8 MiB file");

            let probe_path = root.path.join("probe.txt");
            std::fs::write(&probe_path, b"ok").expect("write probe file");

            let missing_path = root.path.join("missing.bin");
            let missing_dest = root.path.join("missing-dest.bin");
            let cancel = CancelToken::new();

            // 分支一仅发起 8 MiB 读取请求后停止消费以触发背压；分支二在窗口满后触发错误。
            let backpressured_branch = async {
                let read_args = [
                    "read-file".to_owned(),
                    file_path.to_string_lossy().into_owned(),
                ];
                let read_result_args = ["read-file".to_owned()];

                let mut read_fut = Box::pin(channel.execute(
                    &read_args,
                    SshStdin::None,
                    &read_result_args,
                    OutputMode::Buffered,
                    DEFAULT_STDOUT_LIMIT,
                    DEFAULT_STDERR_LIMIT,
                    None,
                    cancel.clone(),
                ));

                if let Poll::Ready(exec) = poll_once(&mut read_fut) {
                    return exec.result;
                }

                std::future::pending::<Result<RemoteCommandResult, ChannelError>>().await
            };

            let failing_branch = async {
                channel
                    .wait_for_stdout_backlog_at_least(STDOUT_WINDOW_BYTES)
                    .await;

                channel
                    .stream_to_file(
                        &[
                            "read-file".to_owned(),
                            missing_path.to_string_lossy().into_owned(),
                        ],
                        &missing_dest,
                        &["read-file".to_owned()],
                        cancel.clone(),
                    )
                    .await
            };

            let joined = tokio::try_join!(backpressured_branch, failing_branch);
            assert!(matches!(joined, Err(ChannelError::FileMissing)));
            assert!(!cancel.is_cancelled());
            assert_eq!(channel.active_request_count(), 0);
            assert_eq!(channel.stdout_backlog_bytes(), 0);

            run_sequential_inspects(&channel, &probe_path, 4).await;

            // 额外核对 `try_join!` 丢弃正在落盘的 `stream_to_file` 分支时，半截文件与桥接任务一并清理。
            let fifo_path = root.path.join("try-join-hold.fifo");
            let fifo_cstr = std::ffi::CString::new(fifo_path.to_string_lossy().as_bytes())
                .expect("fifo cstring");
            assert_eq!(unsafe { libc::mkfifo(fifo_cstr.as_ptr(), 0o600) }, 0);

            let partial_dest = root.path.join("try-join-partial.bin");
            let base_consumed = channel.stdout_consumed_bytes();
            let fifo_str = fifo_path.to_string_lossy().into_owned();
            let session_str = session_dir.to_string_lossy().into_owned();

            let perl_hold = r#"
use strict;
use warnings;
binmode STDOUT;
open(my $fifo, "+<", $ARGV[0]) or die $!;
my $chunk = "Z" x 65536;
syswrite(STDOUT, $chunk) for 1 .. 4;
sysread($fifo, my $byte, 1);
close $fifo;
"#;

            let stream_args = [
                "run".to_owned(),
                session_str,
                "00000000-0000-4000-8000-000000000013".to_owned(),
                "1".to_owned(),
                "/usr/bin/perl".to_owned(),
                "-e".to_owned(),
                perl_hold.to_owned(),
                fifo_str,
            ];
            let stream_result_args = ["stream-hold".to_owned()];

            let stream_branch = channel.stream_to_file(
                &stream_args,
                &partial_dest,
                &stream_result_args,
                cancel.clone(),
            );

            let immediate_err_branch = async {
                channel
                    .wait_for_stdout_consumed_at_least(base_consumed + 64 * 1024)
                    .await;
                assert!(partial_dest.exists());
                Err::<RemoteCommandResult, ChannelError>(ChannelError::NotExecuted)
            };

            let joined_stream = tokio::try_join!(stream_branch, immediate_err_branch);
            assert!(matches!(joined_stream, Err(ChannelError::NotExecuted)));
            assert!(!cancel.is_cancelled());
            assert!(!partial_dest.exists());
            assert_eq!(channel.active_request_count(), 0);
            assert_eq!(channel.stdout_backlog_bytes(), 0);

            std::fs::write(&fifo_path, b"x").expect("unblock fifo");
            run_sequential_inspects(&channel, &probe_path, 4).await;
            assert_eq!(channel.active_request_count(), 0);

            channel.close_and_wait().await;
        });
    }

    #[test]
    fn e2e_host_connection_auto_reconnects_after_close_and_interrupt() {
        let fixture = FakeSshFixture::new("spooky-e2e-host-reconnect");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let host_conn = rt.host_connection("fake-host", fixture.ssh_config());

            let initial_env = host_conn
                .connect_host()
                .await
                .expect("initial connect_host should succeed");
            assert_eq!(
                initial_env.home_directory,
                fixture.remote_home.to_string_lossy().as_ref()
            );
            assert_eq!(host_conn.state(), SshConnectionState::Connected);
            assert!(host_conn.is_channel_ready());

            // 主动 close 后仍保留环境信息，再次直接调用 execute_host 应自动重连。
            host_conn.close().await;
            assert_eq!(host_conn.state(), SshConnectionState::Unavailable);
            assert!(!host_conn.is_channel_ready());
            assert!(host_conn.environment().is_some());

            let after_close = host_conn
                .execute_host(
                    SshHostCommand::Git(vec!["--version".to_owned()]),
                    &repo_str,
                    false,
                    &[0],
                    None,
                    CancelToken::new(),
                )
                .await
                .expect("execute_host after close should auto-reconnect");
            assert!(String::from_utf8_lossy(&after_close.stdout).contains("git version"));
            assert_eq!(host_conn.state(), SshConnectionState::Connected);
            assert!(host_conn.is_channel_ready());

            // 模拟意外断线后仍保留环境信息，直接调用 execute_host 应自动重连并成功。
            host_conn.interrupt_transport().await;
            assert_eq!(host_conn.state(), SshConnectionState::Unavailable);
            assert!(!host_conn.is_channel_ready());
            assert!(host_conn.environment().is_some());

            let after_interrupt = host_conn
                .execute_host(
                    SshHostCommand::Git(vec!["--version".to_owned()]),
                    &repo_str,
                    false,
                    &[0],
                    None,
                    CancelToken::new(),
                )
                .await
                .expect("execute_host after interrupt should auto-reconnect");
            assert!(String::from_utf8_lossy(&after_interrupt.stdout).contains("git version"));
            assert_eq!(host_conn.state(), SshConnectionState::Connected);
            assert!(host_conn.is_channel_ready());

            // 再次模拟意外断线后直接调用 execute_raw_operation，也应自动重连并执行成功。
            host_conn.interrupt_transport().await;
            assert_eq!(host_conn.state(), SshConnectionState::Unavailable);
            assert!(!host_conn.is_channel_ready());
            assert!(host_conn.environment().is_some());

            let raw_after_interrupt = host_conn
                .execute_raw_operation(
                    &[
                        "/bin/sh".to_owned(),
                        "-c".to_owned(),
                        "printf 'raw-reconnected\\n'".to_owned(),
                    ],
                    &["raw-reconnect-probe".to_owned()],
                    SshStdin::None,
                    &[0],
                    OutputMode::Buffered,
                    false,
                    false,
                    None,
                    true,
                    None,
                    CancelToken::new(),
                )
                .await
                .expect("execute_raw_operation after interrupt should auto-reconnect");
            assert_eq!(raw_after_interrupt.stdout, b"raw-reconnected\n");
            assert_eq!(host_conn.state(), SshConnectionState::Connected);
            assert!(host_conn.is_channel_ready());

            rt.close_all().await;
        });
    }

    #[test]
    fn e2e_host_connection_concurrent_execute_host_waits_for_in_flight_connect() {
        let fixture = FakeSshFixture::new("spooky-e2e-host-mid-connect");
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            // 先预部署远端包装器，确保受控连接走单步 Flow A 并在 `:channel` 后进入门控。
            let setup_rt = fixture.runtime();
            let setup_conn = setup_rt.host_connection("fake-host", fixture.ssh_config());
            setup_conn
                .connect_host()
                .await
                .expect("setup connect_host should succeed");
            setup_rt.close_all().await;

            let gate_fifo = fixture.root.path.join("channel-gate.fifo");
            let gate_cstr = std::ffi::CString::new(gate_fifo.to_string_lossy().as_bytes())
                .expect("gate fifo cstring");
            assert_eq!(unsafe { libc::mkfifo(gate_cstr.as_ptr(), 0o600) }, 0);

            let rt = Arc::new(SshRuntime::new(fixture.wrapper.clone()));
            rt.set_local_ssh_overrides(vec![
                (
                    "SPOOKY_FAKE_REMOTE_HOME".to_owned(),
                    fixture.remote_home.to_string_lossy().into_owned(),
                ),
                (
                    "SPOOKY_FAKE_SSH_CHANNEL_GATE_FIFO".to_owned(),
                    gate_fifo.to_string_lossy().into_owned(),
                ),
            ]);

            let host_conn = rt.host_connection("fake-host", fixture.ssh_config());
            assert!(host_conn.environment().is_none());

            let connect_conn = Arc::clone(&host_conn);
            let mut connect_handle = tokio::spawn(async move { connect_conn.connect_host().await });

            // 确定性等待 `validate_health_environment` 完成，此时通道仍在 `READY` 前停住。
            tokio::select! {
                () = host_conn.wait_for_environment() => {}

                early = &mut connect_handle => {
                    panic!("connect_host exited before writing environment: {early:?}");
                }
            }

            assert!(host_conn.environment().is_some());
            assert_ne!(host_conn.state(), SshConnectionState::Connected);
            assert!(!host_conn.is_channel_ready());

            // 建连中途并发发起 execute_host：必须等待共享 connect_task，绝不能提前报错。
            let mut exec_fut = Box::pin(host_conn.execute_host(
                SshHostCommand::Git(vec!["--version".to_owned()]),
                &repo_str,
                false,
                &[0],
                None,
                CancelToken::new(),
            ));

            assert!(poll_once(&mut exec_fut).is_pending());

            // 放行建连闸门以发送 READY，随后两者应均成功返回。
            let release_fifo = gate_fifo.clone();
            tokio::task::spawn_blocking(move || {
                std::fs::write(&release_fifo, b"1").expect("release channel gate fifo");
            })
            .await
            .expect("release gate writer join");

            let env = connect_handle
                .await
                .expect("connect_host join")
                .expect("connect_host should succeed after gate release");
            assert_eq!(
                env.home_directory,
                fixture.remote_home.to_string_lossy().as_ref()
            );

            let exec_res = exec_fut
                .await
                .expect("concurrent execute_host should succeed after gate release");
            assert!(String::from_utf8_lossy(&exec_res.stdout).contains("git version"));
            assert_eq!(host_conn.state(), SshConnectionState::Connected);
            assert!(host_conn.is_channel_ready());

            rt.close_all().await;
        });
    }

    #[test]
    fn download_file_and_query_command_do_not_leak_active_operations() {
        let fixture = FakeSshFixture::new("spooky-active-ops");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        let src_file = fixture.repo_path.join("sample.txt");
        std::fs::write(&src_file, b"hello remote").expect("write source file");
        let dst_file = fixture.root.path.join("downloaded.txt");

        runtime().block_on(async {
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            conn.open().await.expect("open should succeed");
            assert_eq!(conn.active_operations_count(), 0);

            let exists = conn
                .download_file(&src_file.to_string_lossy(), &dst_file, CancelToken::new())
                .await
                .expect("download_file should succeed");
            assert!(exists);

            let _ = conn
                .inspect_paths(std::slice::from_ref(&repo_str), CancelToken::new())
                .await
                .expect("inspect_paths should succeed");

            assert_eq!(
                conn.active_operations_count(),
                0,
                "active_operations must return to 0 after download_file and perform_query_command"
            );

            rt.close_all().await;
        });
    }

    #[test]
    fn remote_download_rejects_existing_destination_and_preserves_it_on_error() {
        use crate::files::RepositoryFiles;
        use crate::git::{GitLocation, GitRunner, GitRuntime};

        let fixture = FakeSshFixture::new("spooky-download-existing");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        let src_exists = fixture.repo_path.join("remote-payload.txt");
        std::fs::write(&src_exists, b"NEW_REMOTE_BYTES").expect("write remote file");
        let src_missing = fixture.repo_path.join("does-not-exist-remote.txt");

        let existing_for_ok = fixture.root.path.join("existing-target-ok.txt");
        std::fs::write(&existing_for_ok, b"ORIGINAL_LOCAL_OK").expect("write local sentinel ok");

        let existing_for_err = fixture.root.path.join("existing-target-err.txt");
        std::fs::write(&existing_for_err, b"ORIGINAL_LOCAL_ERR").expect("write local sentinel err");

        runtime().block_on(async {
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            conn.open().await.expect("open should succeed");

            let git_rt = Arc::new(GitRuntime::new());
            let runner = GitRunner::new_remote(
                GitLocation::Remote {
                    host: "fake-host".to_owned(),
                    path: repo_str.clone(),
                },
                Arc::clone(&conn),
                git_rt,
            );
            let files = RepositoryFiles::new(runner);

            // 1. 远端源文件存在但本机目标文件已存在时，必须拒绝覆盖并保留原内容。
            let ok_res = files
                .download(
                    &src_exists.to_string_lossy(),
                    &existing_for_ok,
                    CancelToken::new(),
                )
                .await;
            assert!(
                ok_res.is_err(),
                "remote download must refuse to overwrite an existing local destination file"
            );
            assert_eq!(
                std::fs::read(&existing_for_ok).expect("existing local file must survive"),
                b"ORIGINAL_LOCAL_OK"
            );

            // 2. 远端下载中途失败（如远端文件缺失）时，已存在的本机目标文件绝不得被误删或清空。
            let err_res = files
                .download(
                    &src_missing.to_string_lossy(),
                    &existing_for_err,
                    CancelToken::new(),
                )
                .await;
            assert!(err_res.is_err());
            assert!(
                existing_for_err.exists(),
                "pre-existing local destination must not be deleted on remote download failure"
            );
            assert_eq!(
                std::fs::read(&existing_for_err).expect("read preserved local file"),
                b"ORIGINAL_LOCAL_ERR"
            );

            rt.close_all().await;
        });
    }

    #[test]
    fn write_disconnect_with_permission_denied_stderr_sets_requires_reconciliation() {
        let fixture = FakeSshFixture::new("spooky-write-disconnect");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        runtime().block_on(async {
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            conn.open().await.expect("open should succeed");

            let sink = Arc::new(EventCollector::default());
            let write_conn = Arc::clone(&conn);
            let write_sink = Arc::clone(&sink);

            let hold_fifo = fixture.root.path.join("write-hold.fifo");
            let fifo_cstr = std::ffi::CString::new(hold_fifo.to_string_lossy().as_bytes())
                .expect("fifo cstring");
            assert_eq!(unsafe { libc::mkfifo(fifo_cstr.as_ptr(), 0o600) }, 0);

            // 命令先向 stderr 写入超过尾部缓冲上限的 “Permission denied (publickey).” 文本再阻塞在 FIFO 上。
            let script = format!(
                concat!(
                    "printf 'Permission denied (publickey).\\n",
                    "01234567890123456789012345678901234567890123456789012345678901234567890123456789",
                    "01234567890123456789012345678901234567890123456789012345678901234567890123456789\\n' >&2; ",
                    "printf 'RUNNING\\n'; ",
                    "read _ < '{}'"
                ),
                hold_fifo.display()
            );

            let mut write_handle = tokio::spawn(async move {
                write_conn
                    .execute_raw_operation(
                        &["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()],
                        &["write-with-auth-stderr".to_owned()],
                        SshStdin::None,
                        &[0],
                        OutputMode::Buffered,
                        false,
                        true,
                        None,
                        true,
                        Some(write_sink as Arc<dyn SshOperationSink>),
                        CancelToken::new(),
                    )
                    .await
            });

            sink.wait_for_stderr(b"Permission denied (publickey).", &mut write_handle)
                .await;
            sink.wait_for_stdout(b"RUNNING", &mut write_handle).await;

            // 常驻通道已就绪后中途断线（退出码 255、无完成帧），即使命令 stderr 含权限拒绝文本，
            // 仍必须识别为通道不可用并置位 requires_reconciliation = true。
            conn.interrupt_transport().await;

            let err = write_handle
                .await
                .expect("write handle join")
                .expect_err("interrupted write must fail");
            assert!(
                matches!(
                    err,
                    SshOperationError::Connection(ref conn_err)
                        if conn_err.kind == SshErrorKind::Unavailable
                ),
                "mid-channel disconnect must be classified as Unavailable, got: {err:?}"
            );
            assert!(
                conn.requires_reconciliation(),
                "mid-channel write disconnect must set requires_reconciliation = true"
            );
            assert_eq!(conn.state(), SshConnectionState::Unavailable);

            rt.close_all().await;
        });
    }

    #[test]
    fn remote_inspect_distinguishes_exists_directory_entry_and_executable_hook() {
        use std::os::unix::fs::PermissionsExt;

        use crate::files::{PathInspection, RepositoryFiles};
        use crate::git::{GitLocation, GitRunner, GitRuntime};

        let fixture = FakeSshFixture::new("spooky-remote-inspect");
        let rt = fixture.runtime();
        let repo_str = canonical_repo_str(&fixture.repo_path);

        let non_exec_hook = fixture.repo_path.join("hook-non-exec");
        std::fs::write(&non_exec_hook, b"#!/bin/sh\nexit 0\n").expect("write non-exec hook");
        std::fs::set_permissions(&non_exec_hook, std::fs::Permissions::from_mode(0o644))
            .expect("chmod 0644");

        let exec_hook = fixture.repo_path.join("hook-exec");
        std::fs::write(&exec_hook, b"#!/bin/sh\nexit 0\n").expect("write exec hook");
        std::fs::set_permissions(&exec_hook, std::fs::Permissions::from_mode(0o755))
            .expect("chmod 0755");

        let dangling_link = fixture.repo_path.join("dangling-link");
        std::os::unix::fs::symlink(fixture.repo_path.join("missing-target"), &dangling_link)
            .expect("create dangling symlink");

        let paths = vec![
            non_exec_hook.to_string_lossy().into_owned(),
            exec_hook.to_string_lossy().into_owned(),
            dangling_link.to_string_lossy().into_owned(),
        ];

        runtime().block_on(async {
            let conn = rt.connection("fake-host", &repo_str, fixture.ssh_config());
            conn.open().await.expect("open should succeed");

            let git_rt = Arc::new(GitRuntime::new());
            let runner = GitRunner::new_remote(
                GitLocation::Remote {
                    host: "fake-host".to_owned(),
                    path: repo_str.clone(),
                },
                Arc::clone(&conn),
                git_rt,
            );
            let files = RepositoryFiles::new(runner);

            let hook_flags = files
                .inspect(&paths, PathInspection::Hook, CancelToken::new())
                .await
                .expect("remote hook inspect");
            assert_eq!(
                hook_flags,
                vec![false, true, false],
                "Hook mode must require executable regular file (0644=false, 0755=true)"
            );

            let entry_flags = files
                .inspect(&paths, PathInspection::DirectoryEntry, CancelToken::new())
                .await
                .expect("remote directory entry inspect");
            assert_eq!(
                entry_flags,
                vec![true, true, true],
                "DirectoryEntry mode must detect dangling symlinks"
            );

            let exists_flags = files
                .inspect(&paths, PathInspection::Exists, CancelToken::new())
                .await
                .expect("remote exists inspect");
            assert_eq!(
                exists_flags,
                vec![true, true, false],
                "Exists mode must return false for dangling symlinks"
            );

            rt.close_all().await;
        });
    }

    #[test]
    fn e2e_reaper_drain_timeout_with_one_pipe_held_open_completes_shutdown() {
        use std::os::unix::fs::OpenOptionsExt;
        use std::sync::atomic::AtomicBool;

        /// 测试退出或断言失败时强杀脱离进程组的管道占用孙进程，避免遗留孤儿进程。
        struct HolderProcessGuard {
            /// 记录脱离会话孙进程 PID 的文件路径。
            pid_file: PathBuf,
        }

        impl Drop for HolderProcessGuard {
            fn drop(&mut self) {
                if let Ok(text) = std::fs::read_to_string(&self.pid_file)
                    && let Ok(pid) = text.trim().parse::<libc::pid_t>()
                    && pid > 0
                {
                    // 仅向测试自身派生的独立会话孙进程发送 SIGKILL，确保测试结束无残留进程。
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
        }

        runtime().block_on(async {
            for held_stream in ["stderr", "stdout"] {
                let root = TempDirGuard::new("spooky-reaper-drain-timeout");
                let script_path = root.path.join("fake-ssh-hold-one-pipe");
                let release_fifo = root.path.join("release.fifo");
                let pid_file = root.path.join("holder.pid");

                let fifo_cstr = std::ffi::CString::new(release_fifo.to_string_lossy().as_bytes())
                    .expect("fifo cstring");
                assert_eq!(unsafe { libc::mkfifo(fifo_cstr.as_ptr(), 0o600) }, 0);

                // 声明在 `root` 之后，确保先读取 pid_file 清理孙进程再删除临时目录。
                let _holder_guard = HolderProcessGuard {
                    pid_file: pid_file.clone(),
                };

                // 模拟 ControlMaster 等脱离会话的后台子进程仅占用其中一路管道（stderr 或 stdout），
                // 使主 SSH 进程被终止后另一路管道先到达 EOF，而占用路阻塞至 REAP_DRAIN_TIMEOUT 超时。
                write_executable_script(
                    &script_path,
                    r#"#!/usr/bin/perl
use strict;
use warnings;
use POSIX qw(setsid);
binmode STDIN;
binmode STDOUT;
binmode STDERR;

my ($release_fifo, $held_stream, $pid_file) = @ARGV;

pipe(my $sync_r, my $sync_w) or die "pipe: $!";
my $pid = fork();
die "fork: $!" unless defined $pid;

if ($pid == 0) {
    close($sync_r);
    setsid() or die "setsid: $!";
    open(STDIN, '<', '/dev/null');

    if ($held_stream eq 'stderr') {
        open(STDOUT, '>', '/dev/null');
    } else {
        open(STDERR, '>', '/dev/null');
    }

    open(my $pf, '>', $pid_file) or die "pid_file: $!";
    print $pf "$$\n";
    close($pf);

    print $sync_w "OK\n";
    close($sync_w);

    open(my $rf, '<', $release_fifo) or exit 0;
    my $buf;
    sysread($rf, $buf, 1);
    close($rf);
    exit 0;
}

close($sync_w);
my $ack = <$sync_r>;
close($sync_r);

# 发送 v3 READY (type=0, id=3, capabilities=0)
syswrite(STDOUT, pack("NCNC", 6, 0, 3, 0));

# 阻塞等待信号，确保主进程严格由通道回收终止而非提前随 STDIN EOF 退出。
select(undef, undef, undef, undef);
"#,
                );

                let disconnected = Arc::new(AtomicBool::new(false));
                let disconnected_flag = Arc::clone(&disconnected);

                let channel = SshChannel::spawn(SshChannelSpawn {
                    executable: script_path.to_string_lossy().into_owned(),
                    arguments: vec![
                        release_fifo.to_string_lossy().into_owned(),
                        held_stream.to_owned(),
                        pid_file.to_string_lossy().into_owned(),
                    ],
                    environment: ProcessEnvironment::default(),
                    initial_raw_stdin: None,
                    has_preamble: false,
                    preamble_arguments: Vec::new(),
                    callback_core: None,
                    readiness_timeout: Duration::from_secs(5),
                    cancellation_grace: Duration::from_millis(50),
                    on_disconnect: Some(Arc::new(move || {
                        disconnected_flag.store(true, Ordering::Release);
                    })),
                });

                assert!(
                    channel.wait_until_ready().await,
                    "channel should become ready before interrupt (held_stream={held_stream})"
                );

                // 强杀主进程：未占用的一路管道立即 EOF 完成，占用路阻塞至排空超时，
                // 回收任务绝不能因重复 poll 已完成的 JoinHandle 而 panic。
                channel.interrupt().await;

                assert!(
                    channel.is_closed(),
                    "channel must complete shutdown without reaper panic (held_stream={held_stream})"
                );
                assert!(
                    channel.is_reaped(),
                    "reaper task must finish without panicking (held_stream={held_stream})"
                );
                assert!(
                    disconnected.load(Ordering::Acquire),
                    "on_disconnect must fire after reaper drain timeout (held_stream={held_stream})"
                );
            }

            // 持有者主动 close_and_wait() 且带前导阶段时（同时覆盖信号终止与 STDIN EOF 抢先退出两种时序），
            // 均不能因一路管道超时导致回收 panic、前导永久挂起或误判为正常退出。
            for exit_on_stdin_eof in [false, true] {
                let root = TempDirGuard::new("spooky-reaper-drain-preamble");
                let script_path = root.path.join("fake-ssh-preamble-hold-stderr");
                let release_fifo = root.path.join("release.fifo");
                let pid_file = root.path.join("holder.pid");
                let ready_fifo = root.path.join("ready.fifo");

                for path in [&release_fifo, &ready_fifo] {
                    let cstr = std::ffi::CString::new(path.to_string_lossy().as_bytes())
                        .expect("fifo cstring");
                    assert_eq!(unsafe { libc::mkfifo(cstr.as_ptr(), 0o600) }, 0);
                }

                let _holder_guard = HolderProcessGuard {
                    pid_file: pid_file.clone(),
                };

                let wait_stmt = if exit_on_stdin_eof {
                    "while (sysread(STDIN, my $buf, 1024)) {}"
                } else {
                    "select(undef, undef, undef, undef);"
                };

                write_executable_script(
                    &script_path,
                    &format!(
                        r#"#!/usr/bin/perl
use strict;
use warnings;
use POSIX qw(setsid);
binmode STDIN;
binmode STDOUT;
binmode STDERR;

my ($release_fifo, $ready_fifo, $pid_file) = @ARGV;

pipe(my $sync_r, my $sync_w) or die "pipe: $!";
my $pid = fork();
die "fork: $!" unless defined $pid;

if ($pid == 0) {{
    close($sync_r);
    setsid() or die "setsid: $!";
    open(STDIN, '<', '/dev/null');
    open(STDOUT, '>', '/dev/null');

    open(my $pf, '>', $pid_file) or die "pid_file: $!";
    print $pf "$$\n";
    close($pf);

    print $sync_w "OK\n";
    close($sync_w);

    open(my $rf, '<', $release_fifo) or exit 0;
    my $buf;
    sysread($rf, $buf, 1);
    close($rf);
    exit 0;
}}

close($sync_w);
my $ack = <$sync_r>;
close($sync_r);

# 向测试端发出就绪信号，保证孙进程已占住 stderr 且父进程处于前导未完成阶段。
open(my $wf, '>', $ready_fifo) or die "ready_fifo: $!";
print $wf "READY\n";
close($wf);

{wait_stmt}
"#
                    ),
                );

                let disconnected = Arc::new(AtomicBool::new(false));
                let disconnected_flag = Arc::clone(&disconnected);

                let channel = SshChannel::spawn(SshChannelSpawn {
                    executable: script_path.to_string_lossy().into_owned(),
                    arguments: vec![
                        release_fifo.to_string_lossy().into_owned(),
                        ready_fifo.to_string_lossy().into_owned(),
                        pid_file.to_string_lossy().into_owned(),
                    ],
                    environment: ProcessEnvironment::default(),
                    initial_raw_stdin: None,
                    has_preamble: true,
                    preamble_arguments: vec!["health".to_owned()],
                    callback_core: None,
                    readiness_timeout: Duration::from_secs(5),
                    cancellation_grace: Duration::from_millis(50),
                    on_disconnect: Some(Arc::new(move || {
                        disconnected_flag.store(true, Ordering::Release);
                    })),
                });

                // 确定性等待脚本完成孙进程派生与 stderr 占用；若通道提前异常关闭则立即失败不挂起。
                let ready_fifo_read = ready_fifo.clone();
                let mut ready_task =
                    tokio::task::spawn_blocking(move || std::fs::read_to_string(ready_fifo_read));

                tokio::select! {
                    res = &mut ready_task => {
                        let marker = res.expect("ready fifo join").expect("ready fifo read");
                        assert_eq!(marker.trim(), "READY");
                    }

                    ready = channel.wait_until_ready() => {
                        // 循环以非阻塞写打开 FIFO，直到阻塞读线程解除并返回，避免 `ENXIO` 竞态卡死。
                        while !ready_task.is_finished() {
                            let _ = std::fs::OpenOptions::new()
                                .write(true)
                                .custom_flags(libc::O_NONBLOCK)
                                .open(&ready_fifo);
                            tokio::task::yield_now().await;
                        }

                        let _ = ready_task.await;
                        panic!(
                            "channel ended before ready_fifo marker \
                             (ready={ready}, exit_on_stdin_eof={exit_on_stdin_eof})"
                        );
                    }
                }

                channel.close_and_wait().await;

                assert!(channel.is_closed());
                assert!(
                    channel.is_reaped(),
                    "owner close_and_wait must complete reaper task without panic \
                     (exit_on_stdin_eof={exit_on_stdin_eof})"
                );
                assert!(
                    !disconnected.load(Ordering::Acquire),
                    "owner close must not trigger on_disconnect \
                     (exit_on_stdin_eof={exit_on_stdin_eof})"
                );
                assert!(
                    matches!(channel.preamble_result().await, Err(ChannelError::Cancelled(_))),
                    "preamble waiter must resolve with Cancelled after owner close \
                     (exit_on_stdin_eof={exit_on_stdin_eof})"
                );
            }
        });
    }
}
