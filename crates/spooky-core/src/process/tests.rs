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

/// 平台相关的进程标识整数类型。
#[cfg(unix)]
type PlatformPid = libc::pid_t;

/// 平台相关的进程标识整数类型。
#[cfg(windows)]
type PlatformPid = u32;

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

#[cfg(windows)]
#[test]
fn windows_native_arguments_and_environment_overrides() {
    // 1. 通过 PowerShell `-File` 验证原生参数传递与 UTF-8 字符保留。
    let temp_dir = TempTestDir::new("spooky-win-args");
    let script_path = temp_dir.path.join("dump-args.ps1");

    let script = concat!(
        "$out = [Console]::OpenStandardOutput()\n",
        "foreach ($item in $args) {\n",
        "    $bytes = [System.Text.Encoding]::UTF8.GetBytes($item)\n",
        "    $out.Write($bytes, 0, $bytes.Length)\n",
        "    $out.WriteByte(0)\n",
        "}\n",
        "$out.Flush()\n",
    );

    std::fs::write(&script_path, script).expect("failed to write powershell args script");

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
        "-NoProfile".to_owned(),
        "-NonInteractive".to_owned(),
        "-File".to_owned(),
        script_path.to_string_lossy().into_owned(),
    ];

    command_args.extend(raw_args.iter().cloned());

    let args_req = base_request("powershell.exe", command_args);

    let args_res = runtime().block_on(execute_local_process(args_req, CancelToken::new(), None));

    assert_eq!(
        args_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert!(!args_res.is_cancelled);
    assert_eq!(args_res.failure_kind, ProcessFailureKind::None);

    let expected_args: Vec<u8> = raw_args
        .iter()
        .flat_map(|item| {
            let mut bytes = item.as_bytes().to_vec();

            bytes.push(0);
            bytes
        })
        .collect();

    assert_eq!(args_res.stdout, expected_args);

    // 2. 验证环境变量覆盖与 `None` 移除语义。
    let mut env_req = base_request(
        "powershell.exe",
        vec![
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            concat!(
                "$out = [Console]::OpenStandardOutput(); ",
                "$text = '{0}|{1}' -f ",
                "[Environment]::GetEnvironmentVariable('SPOOKY_KEEP'), ",
                "([Environment]::GetEnvironmentVariable('SPOOKY_DROP') -eq $null); ",
                "$b = [System.Text.Encoding]::UTF8.GetBytes($text); ",
                "$out.Write($b, 0, $b.Length); ",
                "$out.Flush()"
            )
            .to_owned(),
        ],
    );

    env_req.environment.overrides = vec![
        EnvOverride {
            key: "SPOOKY_KEEP".to_owned(),
            value: Some("win-override-值".to_owned()),
        },
        EnvOverride {
            key: "SPOOKY_DROP".to_owned(),
            value: Some("temporary".to_owned()),
        },
        EnvOverride {
            key: "SPOOKY_DROP".to_owned(),
            value: None,
        },
    ];

    let env_res = runtime().block_on(execute_local_process(env_req, CancelToken::new(), None));

    assert_eq!(
        env_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(env_res.failure_kind, ProcessFailureKind::None);
    assert_eq!(env_res.stdout, "win-override-值|True".as_bytes());

    // 3. 验证 `inherit_current = false` 时清理父进程环境变量。
    let mut isolated_req = base_request(
        "cmd.exe",
        vec![
            "/C".to_owned(),
            "if defined PATH (echo HAS_PATH) else (echo %SPOOKY_ONLY%)".to_owned(),
        ],
    );

    isolated_req.environment.inherit_current = false;
    isolated_req.environment.overrides = vec![EnvOverride {
        key: "SPOOKY_ONLY".to_owned(),
        value: Some("isolated".to_owned()),
    }];

    let isolated_res = runtime().block_on(execute_local_process(
        isolated_req,
        CancelToken::new(),
        None,
    ));

    assert_eq!(
        isolated_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(
        String::from_utf8_lossy(&isolated_res.stdout).trim(),
        "isolated"
    );
}

#[cfg(windows)]
#[test]
fn windows_stdin_supports_binary_bytes_file_path_and_early_close() {
    // 1. 含 NUL 的二进制字节输入（经 `DELETE_ON_CLOSE` 临时文件送入子进程）。
    let binary_input = b"\x00\x01\xffspooky-win-binary\x00end\n".to_vec();

    let mut binary_req = base_request(
        "powershell.exe",
        vec![
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            "[Console]::OpenStandardInput().CopyTo([Console]::OpenStandardOutput())".to_owned(),
        ],
    );

    binary_req.stdin = ProcessStdin::Bytes(binary_input.clone());

    let binary_res =
        runtime().block_on(execute_local_process(binary_req, CancelToken::new(), None));

    assert_eq!(
        binary_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(binary_res.failure_kind, ProcessFailureKind::None);
    assert_eq!(binary_res.stdout, binary_input);

    // 2. 文件路径输入。
    let temp_dir = TempTestDir::new("spooky-win-stdin-file");
    let file_path = temp_dir.path.join("input.bin");
    let file_bytes = b"file-stdin-payload\x00line2\n";

    std::fs::write(&file_path, file_bytes).expect("failed to write stdin fixture");

    let mut file_req = base_request(
        "powershell.exe",
        vec![
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            "[Console]::OpenStandardInput().CopyTo([Console]::OpenStandardOutput())".to_owned(),
        ],
    );

    file_req.stdin = ProcessStdin::FilePath(file_path);

    let file_res = runtime().block_on(execute_local_process(file_req, CancelToken::new(), None));

    assert_eq!(
        file_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(file_res.stdout, file_bytes);

    // 3. 子进程不读取大输入并立即带 stderr 与退出码 7 退出。
    let mut early_close_req = base_request(
        "cmd.exe",
        vec![
            "/C".to_owned(),
            "echo closed-early>&2 & exit /B 7".to_owned(),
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
    assert_eq!(
        String::from_utf8_lossy(&early_close_res.stderr).trim(),
        "closed-early"
    );
}

#[cfg(windows)]
#[test]
fn windows_buffered_and_streamed_output_limits_enforce_exact_prefix_and_pass_through() {
    // 1. 缓冲模式 stdout 超限：精确保留到上限并通知 sink。
    let out_sink = Arc::new(RecordingSink::default());

    let mut out_limit_req = base_request(
        "powershell.exe",
        vec![
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            concat!(
                "$b = New-Object byte[] 65536; ",
                "$out = [Console]::OpenStandardOutput(); ",
                "$out.Write($b, 0, $b.Length); ",
                "$out.Flush(); ",
                "Start-Sleep -Seconds 10"
            )
            .to_owned(),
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

    // 2. Streamed 模式：stdout 超过 stdout_limit 仍完整透传至 sink，stderr 仍受 stderr_limit 限制。
    let streamed_sink = Arc::new(RecordingSink::default());

    let mut streamed_req = base_request(
        "powershell.exe",
        vec![
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            concat!(
                "$out = [Console]::OpenStandardOutput(); ",
                "$b = New-Object byte[] 65536; ",
                "$out.Write($b, 0, $b.Length); ",
                "$out.Flush(); ",
                "$err = [Console]::OpenStandardError(); ",
                "$ok = [System.Text.Encoding]::UTF8.GetBytes('ok'); ",
                "$err.Write($ok, 0, $ok.Length); ",
                "$err.Flush()"
            )
            .to_owned(),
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

#[cfg(windows)]
#[test]
fn windows_runtime_cancellation_terminates_process_tree_via_job_object() {
    runtime().block_on(async {
        // 1. 验证运行中取消保留已收输出并立即回收单进程 PID。
        let single_sink = Arc::new(RecordingSink::default());
        let single_token = CancelToken::new();

        let mut single_req = base_request(
            "powershell.exe",
            vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                "[Console]::Out.WriteLine('READY:' + $PID); [Console]::Out.Flush(); Start-Sleep -Seconds 30".to_owned(),
            ],
        );

        single_req.cancellation_grace_ms = 100;

        let exec_sink = Arc::clone(&single_sink) as Arc<dyn ProcessOutputSink>;
        let exec_token = single_token.clone();

        let single_handle = tokio::spawn(async move {
            execute_local_process(single_req, exec_token, Some(exec_sink)).await
        });

        let child_pid = wait_for_pid_line(&single_sink, "READY:").await;

        single_token.cancel();

        let single_res = single_handle.await.expect("executor join should succeed");

        assert!(single_res.is_cancelled);
        assert_eq!(single_res.termination, None);
        assert!(
            String::from_utf8_lossy(&single_res.stdout).contains(&format!("READY:{child_pid}"))
        );
        assert!(is_pid_gone(child_pid));

        // 2. 验证 Job Object 进程树清理：父进程与派生的后代进程均被彻底终止。
        let tree_sink = Arc::new(RecordingSink::default());
        let tree_token = CancelToken::new();

        let mut tree_req = base_request(
            "powershell.exe",
            vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                concat!(
                    "$psi = New-Object System.Diagnostics.ProcessStartInfo; ",
                    "$psi.FileName = 'powershell.exe'; ",
                    "$psi.Arguments = '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 30'; ",
                    "$psi.UseShellExecute = $false; ",
                    "$psi.CreateNoWindow = $true; ",
                    "$grand = [System.Diagnostics.Process]::Start($psi); ",
                    "[Console]::Out.WriteLine(('PIDS:{0}:{1}' -f $PID, $grand.Id)); ",
                    "[Console]::Out.Flush(); ",
                    "Start-Sleep -Seconds 30"
                )
                .to_owned(),
            ],
        );

        tree_req.cancellation_grace_ms = 150;

        let tree_exec_sink = Arc::clone(&tree_sink) as Arc<dyn ProcessOutputSink>;
        let tree_exec_token = tree_token.clone();

        let tree_handle = tokio::spawn(async move {
            execute_local_process(tree_req, tree_exec_token, Some(tree_exec_sink)).await
        });

        let (parent_pid, grandchild_pid) = wait_for_parent_and_grandchild_pids(&tree_sink).await;

        tree_token.cancel();

        let tree_res = tree_handle
            .await
            .expect("tree executor join should succeed");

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

#[test]
fn piped_secret_stdin_redacts_debug_output() {
    use crate::foundation::SecretBytes;

    let stdin = ProcessStdin::PipedSecret(SecretBytes::from_string("super-secret-pass".to_owned()));
    let debug_text = format!("{stdin:?}");

    assert_eq!(debug_text, "PipedSecret([REDACTED])");
    assert!(!debug_text.contains("super-secret-pass"));
}

#[cfg(unix)]
#[test]
fn piped_secret_stdin_uses_anonymous_pipe_handles_broken_pipe_and_cancellation() {
    use crate::foundation::SecretBytes;

    // 1. 核对子进程收到的标准输入是匿名内存管道（FIFO）而非落盘临时文件，且超管道缓冲的大数据完整送达。
    let mut payload = Vec::with_capacity(200 * 1024);
    payload.extend_from_slice(b"Passphrase: secret\x00line\n");
    payload.resize(200 * 1024, b'S');

    let mut pipe_req = base_request(
        "/usr/bin/perl",
        vec![
            "-e".to_owned(),
            "die 'stdin is not a pipe' unless -p STDIN; binmode STDIN; binmode STDOUT; local $/; print <STDIN>;"
                .to_owned(),
        ],
    );
    pipe_req.stdin = ProcessStdin::PipedSecret(SecretBytes::new(payload.clone()));

    let pipe_res = runtime().block_on(execute_local_process(pipe_req, CancelToken::new(), None));

    assert_eq!(
        pipe_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(pipe_res.failure_kind, ProcessFailureKind::None);
    assert_eq!(pipe_res.stdout, payload);

    // 2. 空敏感输入绑定空设备，子进程立即读到 EOF。
    let mut empty_req = base_request("/bin/cat", Vec::new());
    empty_req.stdin = ProcessStdin::PipedSecret(SecretBytes::new(Vec::new()));

    let empty_res = runtime().block_on(execute_local_process(empty_req, CancelToken::new(), None));

    assert_eq!(
        empty_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert!(empty_res.stdout.is_empty());

    // 3. 子进程提前关闭 stdin 并以非零退出码退出时，容忍 BrokenPipe 并原样返回子进程退出码与 stderr。
    let mut broken_req = base_request(
        "/bin/sh",
        vec![
            "-c".to_owned(),
            "exec 0<&-; printf 'early-reject' >&2; exit 9".to_owned(),
        ],
    );
    broken_req.stdin = ProcessStdin::PipedSecret(SecretBytes::new(vec![b'P'; 1024 * 1024]));

    let broken_res =
        runtime().block_on(execute_local_process(broken_req, CancelToken::new(), None));

    assert_eq!(
        broken_res.termination,
        Some(ProcessTerminationStatus::Exited(9))
    );
    assert!(!broken_res.is_cancelled);
    assert_eq!(broken_res.failure_kind, ProcessFailureKind::None);
    assert_eq!(broken_res.stderr, b"early-reject");

    // 4. 写任务阻塞在满管道期间收到取消信号时，立即中止写任务并回收子进程树。
    runtime().block_on(async {
        let sink = Arc::new(RecordingSink::default());
        let token = CancelToken::new();

        let mut cancel_req = base_request(
            "/bin/sh",
            vec![
                "-c".to_owned(),
                "printf 'READY:%s\\n' \"$$\"; sleep 30".to_owned(),
            ],
        );
        cancel_req.stdin = ProcessStdin::PipedSecret(SecretBytes::new(vec![b'X'; 1024 * 1024]));
        cancel_req.cancellation_grace_ms = 100;

        let exec_sink = Arc::clone(&sink) as Arc<dyn ProcessOutputSink>;
        let exec_token = token.clone();
        let handle = tokio::spawn(async move {
            execute_local_process(cancel_req, exec_token, Some(exec_sink)).await
        });

        let pid = wait_for_pid_line(&sink, "READY:").await;
        token.cancel();

        let res = handle
            .await
            .expect("piped secret cancel join should succeed");
        assert!(res.is_cancelled);
        assert_eq!(res.termination, None);
        assert!(is_pid_gone(pid));
    });
}

#[cfg(windows)]
#[test]
fn windows_piped_secret_stdin_delivers_payload_and_tolerates_early_exit() {
    use crate::foundation::SecretBytes;

    let payload = b"Passphrase: win-secret\x00end\n".to_vec();

    let mut pipe_req = base_request(
        "powershell.exe",
        vec![
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            "[Console]::OpenStandardInput().CopyTo([Console]::OpenStandardOutput())".to_owned(),
        ],
    );
    pipe_req.stdin = ProcessStdin::PipedSecret(SecretBytes::new(payload.clone()));

    let pipe_res = runtime().block_on(execute_local_process(pipe_req, CancelToken::new(), None));

    assert_eq!(
        pipe_res.termination,
        Some(ProcessTerminationStatus::Exited(0))
    );
    assert_eq!(pipe_res.failure_kind, ProcessFailureKind::None);
    assert_eq!(pipe_res.stdout, payload);

    let mut early_req = base_request(
        "cmd.exe",
        vec![
            "/C".to_owned(),
            "echo early-reject>&2 & exit /B 9".to_owned(),
        ],
    );
    early_req.stdin = ProcessStdin::PipedSecret(SecretBytes::new(vec![b'P'; 512 * 1024]));

    let early_res = runtime().block_on(execute_local_process(early_req, CancelToken::new(), None));

    assert_eq!(
        early_res.termination,
        Some(ProcessTerminationStatus::Exited(9))
    );
    assert!(!early_res.is_cancelled);
    assert_eq!(early_res.failure_kind, ProcessFailureKind::None);
}

#[test]
fn windows_path_resolution_ignores_extensionless_posix_scripts() {
    use crate::process::platform::{TargetPlatform, resolve_executable_for};

    let fixtures = [r"C:\Git\usr\bin\git", r"C:\Git\cmd\git.exe"];

    let resolved = resolve_executable_for(
        "git",
        Some(r"C:\Git\usr\bin;C:\Git\cmd"),
        None,
        TargetPlatform::Windows,
        |path| {
            let candidate = path.to_string_lossy();
            fixtures
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(&candidate))
        },
    );

    assert_eq!(resolved, Some(PathBuf::from(r"C:\Git\cmd\git.EXE")));
}

/// 等待实时输出中出现指定前缀的进程 PID 行。
async fn wait_for_pid_line(sink: &RecordingSink, prefix: &str) -> PlatformPid {
    loop {
        // 先注册并激活通知再读快照，彻底消除状态更新发生在检查与 await 之间导致的遗漏唤醒。
        let notified = sink.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let (stdout, _) = sink.snapshot();
        let text = String::from_utf8_lossy(&stdout);

        for line in text.lines() {
            if let Some(rest) = line.strip_prefix(prefix)
                && let Ok(pid) = rest.trim().parse::<PlatformPid>()
            {
                return pid;
            }
        }

        notified.await;
    }
}

/// 等待实时输出中出现 `PIDS:<parent>:<grandchild>` 行并返回两个进程 PID。
async fn wait_for_parent_and_grandchild_pids(sink: &RecordingSink) -> (PlatformPid, PlatformPid) {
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
                        parent_str.parse::<PlatformPid>(),
                        grand_str.parse::<PlatformPid>(),
                    )
                {
                    return (parent, grand);
                }
            }
        }

        notified.await;
    }
}

/// 检查指定 Unix 进程是否已彻底退出并被回收。
#[cfg(unix)]
fn is_pid_gone(pid: PlatformPid) -> bool {
    let result = unsafe { libc::kill(pid, 0) };

    result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// 检查指定 Windows 进程是否已终止并退出。
#[cfg(windows)]
fn is_pid_gone(pid: PlatformPid) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };

    if handle.is_null() {
        return true;
    }

    let wait_result = unsafe { WaitForSingleObject(handle, 5_000) };

    unsafe {
        CloseHandle(handle);
    }

    wait_result == WAIT_OBJECT_0
}
