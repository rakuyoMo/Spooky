//! 本机进程执行器集成测试，覆盖原生传参、标准输入隔离、并发排空、限流与进程树级取消。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use crate::runtime::{CancelToken, runtime};

use super::*;

/// 生成唯一临时测试目录的全局自增计数。
static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 临时测试目录 RAII 守卫，测试结束时自动清理。
struct TempTestDir {
    /// 创建的临时目录路径。
    path: PathBuf,
}

impl TempTestDir {
    /// 创建唯一的隔离临时目录。
    fn new(prefix: &str) -> Self {
        let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));

        std::fs::create_dir_all(&dir).expect("failed to create temporary test directory");
        Self { path: dir }
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 内存态实时输出收集器，记录回调收到的全部分片。
#[derive(Default)]
struct RecordingSink {
    /// 已接收的标准输出字节。
    stdout: Mutex<Vec<u8>>,

    /// 已接收的标准错误字节。
    stderr: Mutex<Vec<u8>>,

    /// 每次收到任何输出时唤醒等待方。
    notify: Notify,
}

impl RecordingSink {
    /// 获取当前已累计的标准输出与标准错误拷贝。
    fn snapshot(&self) -> (Vec<u8>, Vec<u8>) {
        let out = self.stdout.lock().expect("sink stdout lock").clone();
        let err = self.stderr.lock().expect("sink stderr lock").clone();
        (out, err)
    }
}

impl ProcessOutputSink for RecordingSink {
    fn on_output(&self, data: &[u8], is_error: bool) {
        if is_error {
            self.stderr
                .lock()
                .expect("sink stderr lock")
                .extend_from_slice(data);
        } else {
            self.stdout
                .lock()
                .expect("sink stdout lock")
                .extend_from_slice(data);
        }

        self.notify.notify_waiters();
    }
}

/// 构造带默认限制的本机进程请求。
fn base_request(executable: &str, arguments: Vec<String>) -> LocalProcessRequest {
    LocalProcessRequest {
        executable: executable.to_owned(),
        arguments,
        working_directory: None,
        environment: ProcessEnvironment::default(),
        stdin: ProcessStdin::None,
        output_mode: OutputMode::Buffered,
        stdout_limit: DEFAULT_STDOUT_LIMIT,
        stderr_limit: DEFAULT_STDERR_LIMIT,
        cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
    }
}

#[test]
fn default_limits_match_contract() {
    assert_eq!(DEFAULT_STDOUT_LIMIT, 256 * 1024 * 1024);
    assert_eq!(DEFAULT_STDERR_LIMIT, 1024 * 1024);
    assert_eq!(DEFAULT_CANCELLATION_GRACE_MS, 2_000);
}

#[cfg(unix)]
#[test]
fn native_arguments_pass_special_characters_without_shell_expansion() {
    let raw_args = vec![
        "with spaces".to_owned(),
        "single'quote".to_owned(),
        r#"double"quote"#.to_owned(),
        r"back\slash\path".to_owned(),
        "line1\nline2".to_owned(),
        "$HOME".to_owned(),
        "$(echo bad)".to_owned(),
        "[*]?glob".to_owned(),
        "中文 UTF-8 参数 🚀".to_owned(),
    ];

    let mut command_args = vec![
        "-c".to_owned(),
        r#"for arg in "$@"; do printf '%s\0' "$arg"; done"#.to_owned(),
        "_".to_owned(),
    ];
    command_args.extend(raw_args.iter().cloned());

    let request = base_request("/bin/sh", command_args);

    let result = runtime().block_on(execute_local_process(request, CancelToken::new(), None));

    assert_eq!(
        result.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert!(!result.is_cancelled);
    assert_eq!(result.failure_kind, ProcessFailureKind::None);

    let expected: Vec<u8> = raw_args
        .iter()
        .flat_map(|item| {
            let mut bytes = item.as_bytes().to_vec();
            bytes.push(0);
            bytes
        })
        .collect();

    assert_eq!(result.stdout, expected);
}

/// 稀疏的高位描述符也要在执行 Git 前关闭，父进程中的同一描述符保持可用。
#[cfg(target_os = "macos")]
#[test]
fn child_does_not_inherit_sparse_descriptors() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // F_DUPFD 创建一个允许跨 exec 继承的副本，特意在中间留出空洞。
    let file = std::fs::File::open("/dev/null").unwrap();
    let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 128) };
    assert!(fd >= 128);

    // 副本归测试独占，断言失败时也由 OwnedFd 回收。
    let copy = unsafe { OwnedFd::from_raw_fd(fd) };
    let request = base_request(
        "/bin/test",
        vec!["!".into(), "-e".into(), format!("/dev/fd/{fd}")],
    );
    let result = runtime().block_on(execute_local_process(request, CancelToken::new(), None));

    assert_eq!(
        result.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(unsafe { libc::fcntl(copy.as_raw_fd(), libc::F_GETFD) }, 0);
}

#[cfg(unix)]
#[test]
fn stdin_supports_binary_bytes_file_path_and_closed_pipe_without_sigpipe() {
    // 1. 含 NUL 的二进制字节输入。
    let binary_input = b"\x00\x01\xffspooky-binary\x00end\n".to_vec();
    let mut binary_req = base_request("/bin/cat", Vec::new());
    binary_req.stdin = ProcessStdin::Bytes(binary_input.clone());

    let binary_res =
        runtime().block_on(execute_local_process(binary_req, CancelToken::new(), None));

    assert_eq!(
        binary_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(binary_res.stdout, binary_input);

    // 2. 文件路径输入。
    let temp_dir = TempTestDir::new("spooky-stdin-file");
    let file_path = temp_dir.path.join("input.bin");
    let file_bytes = b"file-stdin-payload\x00line2\n";
    std::fs::write(&file_path, file_bytes).expect("failed to write stdin fixture");

    let mut file_req = base_request("/bin/cat", Vec::new());
    file_req.stdin = ProcessStdin::FilePath(file_path);

    let file_res = runtime().block_on(execute_local_process(file_req, CancelToken::new(), None));

    assert_eq!(
        file_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(file_res.stdout, file_bytes);

    // 3. 子进程立刻关闭标准输入并带退出码 7 与 stderr 退出时，写入 4 MiB 不触发 SIGPIPE。
    let mut early_close_req = base_request(
        "/bin/sh",
        vec![
            "-c".to_owned(),
            "exec 0<&-; printf 'closed-early' >&2; exit 7".to_owned(),
        ],
    );
    early_close_req.stdin = ProcessStdin::Bytes(vec![b'A'; 4 * 1024 * 1024]);

    let early_close_res = runtime().block_on(execute_local_process(
        early_close_req,
        CancelToken::new(),
        None,
    ));

    assert_eq!(
        early_close_res.termination,
        Some(ProcessTerminationStatus::Exited(7))
    );
    assert!(!early_close_res.is_cancelled);
    assert_eq!(early_close_res.failure_kind, ProcessFailureKind::None);
    assert_eq!(early_close_res.stderr, b"closed-early");
}

#[cfg(unix)]
#[test]
fn concurrent_pipe_draining_avoids_deadlock_above_os_pipe_buffer() {
    let script = r#"
awk 'BEGIN {
    chunk = "";
    for (i = 0; i < 1024; i++) chunk = chunk "O";
    err_chunk = "";
    for (i = 0; i < 1024; i++) err_chunk = err_chunk "E";
    for (n = 0; n < 128; n++) {
        printf "%s", chunk;
        printf "%s", err_chunk > "/dev/stderr";
    }
}'
"#;

    let request = base_request("/bin/sh", vec!["-c".to_owned(), script.to_owned()]);

    let result = runtime().block_on(execute_local_process(request, CancelToken::new(), None));

    assert_eq!(
        result.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(result.failure_kind, ProcessFailureKind::None);
    assert_eq!(result.stdout.len(), 128 * 1024);
    assert_eq!(result.stderr.len(), 128 * 1024);
    assert!(result.stdout.iter().all(|&byte| byte == b'O'));
    assert!(result.stderr.iter().all(|&byte| byte == b'E'));
}

#[cfg(unix)]
#[test]
fn buffered_and_streamed_output_limits_enforce_exact_prefix_and_pass_through() {
    // 1. 缓冲模式 stdout 超限：精确保留到上限并通知 sink。
    let out_sink = Arc::new(RecordingSink::default());
    let mut out_limit_req = base_request(
        "/bin/sh",
        vec![
            "-c".to_owned(),
            "dd if=/dev/zero bs=1024 count=64 2>/dev/null; sleep 10".to_owned(),
        ],
    );
    out_limit_req.stdout_limit = 4096;

    let out_limit_res = runtime().block_on(execute_local_process(
        out_limit_req,
        CancelToken::new(),
        Some(Arc::clone(&out_sink) as Arc<dyn ProcessOutputSink>),
    ));

    assert!(!out_limit_res.is_cancelled);
    assert_eq!(out_limit_res.termination, None);
    assert_eq!(
        out_limit_res.failure_kind,
        ProcessFailureKind::OutputLimitExceeded
    );
    assert_eq!(out_limit_res.diagnostic, None);
    assert_eq!(out_limit_res.stdout.len(), 4096);
    assert_eq!(out_sink.snapshot().0.len(), 4096);

    // 2. 缓冲模式 stderr 1 MiB 限流：保留精确 1_048_576 字节且 is_cancelled == false。
    let mut err_limit_req = base_request(
        "/bin/sh",
        vec![
            "-c".to_owned(),
            "dd if=/dev/zero bs=65536 count=24 >&2 2>/dev/null".to_owned(),
        ],
    );
    err_limit_req.stderr_limit = DEFAULT_STDERR_LIMIT;

    let err_limit_res = runtime().block_on(execute_local_process(
        err_limit_req,
        CancelToken::new(),
        None,
    ));

    assert!(!err_limit_res.is_cancelled);
    assert_eq!(err_limit_res.termination, None);
    assert_eq!(
        err_limit_res.failure_kind,
        ProcessFailureKind::OutputLimitExceeded
    );
    assert_eq!(err_limit_res.stderr.len(), DEFAULT_STDERR_LIMIT);

    // 3. Streamed 模式：stdout 超过 stdout_limit 仍完整透传至 sink，stderr 仍受 stderr_limit 限制。
    let streamed_sink = Arc::new(RecordingSink::default());
    let mut streamed_req = base_request(
        "/bin/sh",
        vec![
            "-c".to_owned(),
            "dd if=/dev/zero bs=1024 count=64 2>/dev/null; printf 'ok' >&2".to_owned(),
        ],
    );
    streamed_req.output_mode = OutputMode::Streamed;
    streamed_req.stdout_limit = 1024;
    streamed_req.stderr_limit = 64;

    let streamed_res = runtime().block_on(execute_local_process(
        streamed_req,
        CancelToken::new(),
        Some(Arc::clone(&streamed_sink) as Arc<dyn ProcessOutputSink>),
    ));

    assert_eq!(
        streamed_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(streamed_res.failure_kind, ProcessFailureKind::None);
    assert!(streamed_res.stdout.is_empty());
    assert_eq!(streamed_res.stderr, b"ok");

    let (sink_out, sink_err) = streamed_sink.snapshot();
    assert_eq!(sink_out.len(), 64 * 1024);
    assert_eq!(sink_err, b"ok");
}

#[cfg(unix)]
#[test]
fn pre_cancelled_request_never_spawns_child() {
    let temp_dir = TempTestDir::new("spooky-pre-cancel");
    let sentinel = temp_dir.path.join("should-not-exist");

    let token = CancelToken::new();
    token.cancel();

    let request = base_request(
        "/usr/bin/touch",
        vec![sentinel.to_string_lossy().into_owned()],
    );

    let result = runtime().block_on(execute_local_process(request, token, None));

    assert!(result.is_cancelled);
    assert_eq!(result.termination, None);
    assert_eq!(result.failure_kind, ProcessFailureKind::None);
    assert!(!sentinel.exists());
}

#[cfg(unix)]
#[test]
fn runtime_cancellation_kills_process_and_term_ignoring_descendants() {
    runtime().block_on(async {
        // 1. 验证运行中取消保留已收输出并彻底回收子进程 PID。
        let single_sink = Arc::new(RecordingSink::default());
        let single_token = CancelToken::new();

        let mut single_req = base_request(
            "/bin/sh",
            vec![
                "-c".to_owned(),
                "printf 'READY:%s\\n' \"$$\"; sleep 30".to_owned(),
            ],
        );
        single_req.cancellation_grace_ms = 100;

        let exec_sink = Arc::clone(&single_sink) as Arc<dyn ProcessOutputSink>;
        let exec_token = single_token.clone();
        let single_handle =
            tokio::spawn(async move { execute_local_process(single_req, exec_token, Some(exec_sink)).await });

        let child_pid = wait_for_pid_line(&single_sink, "READY:").await;
        single_token.cancel();

        let single_res = single_handle.await.expect("executor join should succeed");
        assert!(single_res.is_cancelled);
        assert_eq!(single_res.termination, None);
        assert!(
            String::from_utf8_lossy(&single_res.stdout).contains(&format!("READY:{child_pid}"))
        );
        assert!(is_pid_gone(child_pid));

        // 2. 验证进程树清理：孙进程忽略 SIGTERM 时，到达短宽限期后被 SIGKILL 完整回收。
        let tree_sink = Arc::new(RecordingSink::default());
        let tree_token = CancelToken::new();

        let mut tree_req = base_request(
            "/bin/sh",
            vec![
                "-c".to_owned(),
                r#"sh -c 'trap "" TERM; exec sleep 30' & grand=$!; printf 'PIDS:%s:%s\n' "$$" "$grand"; wait"#.to_owned(),
            ],
        );
        tree_req.cancellation_grace_ms = 150;

        let tree_exec_sink = Arc::clone(&tree_sink) as Arc<dyn ProcessOutputSink>;
        let tree_exec_token = tree_token.clone();
        let tree_handle =
            tokio::spawn(async move { execute_local_process(tree_req, tree_exec_token, Some(tree_exec_sink)).await });

        let (parent_pid, grandchild_pid) = wait_for_parent_and_grandchild_pids(&tree_sink).await;
        tree_token.cancel();

        let tree_res = tree_handle.await.expect("tree executor join should succeed");
        assert!(tree_res.is_cancelled);
        assert_eq!(tree_res.termination, None);
        assert!(is_pid_gone(parent_pid));
        assert!(is_pid_gone(grandchild_pid));
    });
}

#[test]
fn missing_executable_returns_launch_failed_without_leaking_arguments() {
    let mut request = base_request(
        "spooky-definitely-missing-executable-42",
        vec!["--secret-arg".to_owned()],
    );
    request.environment.inherit_current = false;

    let result = runtime().block_on(execute_local_process(request, CancelToken::new(), None));

    assert_eq!(result.failure_kind, ProcessFailureKind::LaunchFailed);
    assert_eq!(result.termination, None);
    assert!(!result.is_cancelled);

    let diagnostic = result
        .diagnostic
        .expect("launch failure should carry diagnostic");
    assert!(!diagnostic.contains("--secret-arg"));
    assert!(!diagnostic.contains("spooky-definitely-missing-executable-42"));
}

#[cfg(unix)]
async fn wait_for_pid_line(sink: &RecordingSink, prefix: &str) -> libc::pid_t {
    loop {
        // 先注册并激活通知再读快照，彻底消除状态更新发生在检查与 await 之间导致的遗漏唤醒。
        let notified = sink.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let (stdout, _) = sink.snapshot();
        let text = String::from_utf8_lossy(&stdout);

        for line in text.lines() {
            if let Some(rest) = line.strip_prefix(prefix)
                && let Ok(pid) = rest.trim().parse::<libc::pid_t>()
            {
                return pid;
            }
        }

        notified.await;
    }
}

#[cfg(unix)]
async fn wait_for_parent_and_grandchild_pids(sink: &RecordingSink) -> (libc::pid_t, libc::pid_t) {
    loop {
        // 先注册并激活通知再读快照，彻底消除状态更新发生在检查与 await 之间导致的遗漏唤醒。
        let notified = sink.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let (stdout, _) = sink.snapshot();
        let text = String::from_utf8_lossy(&stdout);

        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("PIDS:") {
                let mut parts = rest.trim().split(':');

                if let (Some(parent_str), Some(grand_str)) = (parts.next(), parts.next())
                    && let (Ok(parent), Ok(grand)) = (
                        parent_str.parse::<libc::pid_t>(),
                        grand_str.parse::<libc::pid_t>(),
                    )
                {
                    return (parent, grand);
                }
            }
        }

        notified.await;
    }
}

#[cfg(unix)]
fn is_pid_gone(pid: libc::pid_t) -> bool {
    let result = unsafe { libc::kill(pid, 0) };

    result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}
