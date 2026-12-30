//! 跨平台本机进程执行器，协调原生参数传递、双管道并发读取、限流与进程树取消回收。

use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::timeout;

use crate::foundation::SecretBytes;
use crate::runtime::CancelToken;

use super::platform::{
    current_platform, effective_env_value, is_valid_env_name, resolve_executable,
};
use super::stdin::prepare_stdin;
use super::{
    LocalProcessRequest, LocalProcessResult, OutputMode, ProcessFailureKind, ProcessOutputSink,
    ProcessStdin,
};

#[cfg(unix)]
use super::unix as platform_impl;

#[cfg(windows)]
use super::windows as platform_impl;

/// 每次从标准输出或标准错误管道读取的最大分片大小（64 KiB）。
const PIPE_READ_CHUNK_SIZE: usize = 64 * 1024;

/// 进程被取消后排空剩余输出管道的最大等待时长（毫秒）。
const CANCEL_DRAIN_TIMEOUT_MS: u64 = 200;

/// 单个输出管道读取任务的退出原因。
enum PipeOutcome {
    /// 管道正常到达 EOF。
    Completed,

    /// 缓冲数据量超过配置的上限。
    LimitExceeded,

    /// 读取管道时发生 I/O 错误。
    IoFailed(String),
}

/// 协调循环提前中断的原因。
enum EarlyStop {
    /// 收到协作取消信号。
    Cancelled,

    /// 任一管道超过内存缓冲上限。
    LimitExceeded,

    /// 任一管道发生 I/O 读取故障。
    IoFailed(String),
}

/// 平台进程生命周期守卫封装，确保清理未完成时兜底回收子进程树。
enum PlatformProcessHandle {
    /// 类 Unix 进程组 ID 与守卫。
    #[cfg(unix)]
    Unix {
        /// 与子进程会话领头进程一致的进程组 ID。
        pid: libc::pid_t,

        /// 离开作用域时兜底强杀进程组的守卫。
        guard: platform_impl::ProcessGroupGuard,
    },

    /// Windows Job Object 句柄封装。
    #[cfg(windows)]
    Windows {
        /// 绑定至子进程的 Job Object。
        job: Option<platform_impl::JobObject>,
    },
}

impl PlatformProcessHandle {
    /// 在子进程启动后立即绑定平台进程树隔离上下文。
    fn attach(child: &Child) -> Self {
        #[cfg(unix)]
        {
            let pid = child
                .id()
                .and_then(|raw_id| libc::pid_t::try_from(raw_id).ok())
                .unwrap_or(0);

            Self::Unix {
                pid,
                guard: platform_impl::ProcessGroupGuard::new(pid),
            }
        }

        #[cfg(windows)]
        {
            let job = platform_impl::JobObject::create();

            if let Some(job_ref) = &job {
                job_ref.assign(child);
            }

            Self::Windows { job }
        }
    }

    /// 显式终止并回收完整子进程树，同时解除兜底守卫。
    async fn terminate_tree(&mut self, child: Option<&mut Child>, grace: Duration) {
        #[cfg(unix)]
        {
            let Self::Unix { pid, guard } = self;
            platform_impl::terminate_process_tree(child, *pid, grace).await;
            guard.disarm();
        }

        #[cfg(windows)]
        {
            let Self::Windows { job } = self;
            platform_impl::terminate_process_tree(child, job.as_ref(), grace).await;
        }
    }

    /// 在子进程树已正常完成并回收后解除兜底强杀守卫。
    fn disarm(&mut self) {
        #[cfg(unix)]
        {
            let Self::Unix { guard, .. } = self;
            guard.disarm();
        }
    }
}

/// 执行单个本机进程，支持原生传参、隔离标准输入、并发双管道收集、限流与进程树级取消。
pub async fn execute_local_process(
    request: LocalProcessRequest,
    cancel_token: CancelToken,
    output_sink: Option<Arc<dyn ProcessOutputSink>>,
) -> LocalProcessResult {
    if cancel_token.is_cancelled() {
        return cancelled_result(Vec::new(), Vec::new());
    }

    let prepared_stdin = match prepare_stdin(&request.stdin) {
        Ok(stdin) => stdin,

        Err(error) => {
            tracing::error!(
                target: "spooky.process",
                error_kind = ?error.kind(),
                "准备本机进程标准输入失败"
            );

            return failed_result(
                Vec::new(),
                Vec::new(),
                ProcessFailureKind::IoFailed,
                Some(format!(
                    "failed to prepare stdin ({:?}): {error}",
                    error.kind()
                )),
            );
        }
    };

    let mut command = build_command(&request, prepared_stdin.into_stdio());

    // 在启动前接管 `PipedSecret` 所有权，确保启动失败或写任务中止时立即触发擦零。
    let piped_secret = match request.stdin {
        ProcessStdin::PipedSecret(secret) if !secret.is_empty() => Some(secret),
        _ => None,
    };

    let mut child = match command.spawn() {
        Ok(child) => child,

        Err(error) => {
            tracing::error!(
                target: "spooky.process",
                error_kind = ?error.kind(),
                "启动本机进程失败"
            );

            return failed_result(
                Vec::new(),
                Vec::new(),
                ProcessFailureKind::LaunchFailed,
                Some(format!(
                    "failed to launch process ({:?}): {error}",
                    error.kind()
                )),
            );
        }
    };

    let mut platform_handle = PlatformProcessHandle::attach(&child);

    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let mut stdin_task = piped_secret.map(|secret| spawn_secret_stdin_writer(stdin_pipe, secret));

    let stdout_buffer = Arc::new(Mutex::new(Vec::new()));
    let stderr_buffer = Arc::new(Mutex::new(Vec::new()));

    let stdout_streamed = matches!(
        request.output_mode,
        OutputMode::Streamed | OutputMode::StreamedAll
    );

    let stderr_streamed = matches!(request.output_mode, OutputMode::StreamedAll);

    let mut stdout_task = spawn_pipe_reader(
        stdout_pipe,
        Arc::clone(&stdout_buffer),
        request.stdout_limit,
        stdout_streamed,
        false,
        output_sink.clone(),
    );

    let mut stderr_task = spawn_pipe_reader(
        stderr_pipe,
        Arc::clone(&stderr_buffer),
        request.stderr_limit,
        stderr_streamed,
        true,
        output_sink,
    );

    let mut child_status: Option<std::io::Result<ExitStatus>> = None;
    let mut stdout_done = false;
    let mut stderr_done = false;

    let early_stop = loop {
        if child_status.is_some() && stdout_done && stderr_done {
            break None;
        }

        tokio::select! {
            biased;

            () = cancel_token.cancelled() => {
                break Some(EarlyStop::Cancelled);
            }

            result = async {
                stdin_task
                    .as_mut()
                    .expect("stdin_task checked by select guard")
                    .await
            }, if stdin_task.is_some() => {
                stdin_task = None;

                if let Some(stop) = map_pipe_join_result(result) {
                    break Some(stop);
                }
            }

            result = &mut stdout_task, if !stdout_done => {
                stdout_done = true;

                if let Some(stop) = map_pipe_join_result(result) {
                    break Some(stop);
                }
            }

            result = &mut stderr_task, if !stderr_done => {
                stderr_done = true;

                if let Some(stop) = map_pipe_join_result(result) {
                    break Some(stop);
                }
            }

            status = child.wait(), if child_status.is_none() => {
                child_status = Some(status);
            }
        }
    };

    let pending_stdout = (!stdout_done).then_some(stdout_task);
    let pending_stderr = (!stderr_done).then_some(stderr_task);
    let pending_child = if child_status.is_none() {
        Some(&mut child)
    } else {
        None
    };

    let grace = Duration::from_millis(request.cancellation_grace_ms);

    match early_stop {
        Some(EarlyStop::Cancelled) => {
            // 优先中止敏感输入写任务以立即关闭写端并触发内存擦零。
            abort_stdin_task(stdin_task).await;
            platform_handle.terminate_tree(pending_child, grace).await;
            drain_remaining_pipes(pending_stdout, pending_stderr).await;

            return cancelled_result(take_buffer(&stdout_buffer), take_buffer(&stderr_buffer));
        }

        Some(EarlyStop::LimitExceeded) => {
            abort_stdin_task(stdin_task).await;
            abort_pending_pipes(pending_stdout, pending_stderr).await;
            platform_handle.terminate_tree(pending_child, grace).await;

            let stdout = take_buffer(&stdout_buffer);
            let stderr = take_buffer(&stderr_buffer);

            if cancel_token.is_cancelled() {
                return cancelled_result(stdout, stderr);
            }

            return failed_result(
                stdout,
                stderr,
                ProcessFailureKind::OutputLimitExceeded,
                None,
            );
        }

        Some(EarlyStop::IoFailed(diagnostic)) => {
            abort_stdin_task(stdin_task).await;
            abort_pending_pipes(pending_stdout, pending_stderr).await;
            platform_handle.terminate_tree(pending_child, grace).await;

            let stdout = take_buffer(&stdout_buffer);
            let stderr = take_buffer(&stderr_buffer);

            if cancel_token.is_cancelled() {
                return cancelled_result(stdout, stderr);
            }

            return failed_result(
                stdout,
                stderr,
                ProcessFailureKind::IoFailed,
                Some(diagnostic),
            );
        }

        None => {
            abort_stdin_task(stdin_task).await;
        }
    }

    if cancel_token.is_cancelled() {
        platform_handle.terminate_tree(None, grace).await;
        return cancelled_result(take_buffer(&stdout_buffer), take_buffer(&stderr_buffer));
    }

    platform_handle.disarm();

    let stdout = take_buffer(&stdout_buffer);
    let stderr = take_buffer(&stderr_buffer);

    match child_status {
        Some(Ok(status)) => LocalProcessResult {
            stdout,
            stderr,
            termination: Some(platform_impl::termination_status(status)),
            is_cancelled: false,
            failure_kind: ProcessFailureKind::None,
            diagnostic: None,
        },

        Some(Err(error)) => {
            tracing::error!(
                target: "spooky.process",
                error_kind = ?error.kind(),
                "等待本机进程退出状态失败"
            );

            failed_result(
                stdout,
                stderr,
                ProcessFailureKind::IoFailed,
                Some(format!(
                    "failed to wait for process ({:?}): {error}",
                    error.kind()
                )),
            )
        }

        None => failed_result(
            stdout,
            stderr,
            ProcessFailureKind::IoFailed,
            Some("process finished without exit status".to_owned()),
        ),
    }
}

/// 根据请求配置构造原生传递参数与隔离环境的 `tokio::process::Command`。
fn build_command(request: &LocalProcessRequest, stdin_stdio: Stdio) -> Command {
    let executable = resolve_command_executable(request);
    let mut command = Command::new(executable);

    command.args(&request.arguments);

    if let Some(working_directory) = &request.working_directory {
        command.current_dir(working_directory);
    }

    apply_environment(&mut command, request);

    command.stdin(stdin_stdio);
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command.kill_on_drop(false);

    platform_impl::configure_command(&mut command);

    command
}

/// 按平台规则与合并后的有效 `PATH` / `PATHEXT` 解析可执行文件路径。
fn resolve_command_executable(request: &LocalProcessRequest) -> PathBuf {
    #[cfg(unix)]
    if request.executable.contains('/') {
        return PathBuf::from(&request.executable);
    }

    let platform = current_platform();
    let effective_path = effective_env_value(&request.environment, "PATH", platform);
    let effective_pathext = effective_env_value(&request.environment, "PATHEXT", platform);

    resolve_executable(
        &request.executable,
        effective_path.as_deref(),
        effective_pathext.as_deref(),
    )
    .unwrap_or_else(|| PathBuf::from(&request.executable))
}

/// 将 `ProcessEnvironment` 应用至子进程命令并过滤非法变量名。
fn apply_environment(command: &mut Command, request: &LocalProcessRequest) {
    if !request.environment.inherit_current {
        command.env_clear();
    }

    for entry in &request.environment.overrides {
        if !is_valid_env_name(&entry.key) {
            continue;
        }

        match &entry.value {
            Some(value) => {
                command.env(&entry.key, value);
            }

            None => {
                command.env_remove(&entry.key);
            }
        }
    }
}

/// 派生独立的异步敏感输入管道写入任务，写完、遇 `BrokenPipe` 或被中止时立即关闭写端并擦零内存。
fn spawn_secret_stdin_writer(
    pipe: Option<ChildStdin>,
    secret: SecretBytes,
) -> JoinHandle<PipeOutcome> {
    tokio::spawn(async move {
        // 明确绑定敏感字节所有权至任务作用域，无论正常完成、断管还是被 `abort` 均立即析构擦零。
        let secret_guard = secret;

        let Some(mut stdin) = pipe else {
            return PipeOutcome::Completed;
        };

        // macOS 上由 Swift 宿主加载时可能保留 `SIGPIPE` 默认动作，对写端管道单独屏蔽 `SIGPIPE`。
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;

            // SAFETY: 写任务独占 `stdin`，描述符在当前函数调用期间始终有效。
            if unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETNOSIGPIPE, 1) } == -1 {
                let error = std::io::Error::last_os_error();

                return PipeOutcome::IoFailed(format!(
                    "stdin pipe configuration failed ({:?}): {error}",
                    error.kind()
                ));
            }
        }

        for chunk in secret_guard.as_slice().chunks(PIPE_READ_CHUNK_SIZE) {
            if let Err(error) = stdin.write_all(chunk).await {
                if error.kind() == std::io::ErrorKind::BrokenPipe {
                    return PipeOutcome::Completed;
                }

                return PipeOutcome::IoFailed(format!(
                    "stdin pipe write failed ({:?}): {error}",
                    error.kind()
                ));
            }
        }

        if let Err(error) = stdin.shutdown().await
            && error.kind() != std::io::ErrorKind::BrokenPipe
        {
            return PipeOutcome::IoFailed(format!(
                "stdin pipe shutdown failed ({:?}): {error}",
                error.kind()
            ));
        }

        PipeOutcome::Completed
    })
}

/// 中止并等待尚未结束的敏感输入管道写入任务退出，确保写端关闭且敏感内存立即擦零。
async fn abort_stdin_task(stdin_task: Option<JoinHandle<PipeOutcome>>) {
    if let Some(handle) = stdin_task {
        handle.abort();
        let _ = handle.await;
    }
}

/// 派生独立的异步管道读取任务。
fn spawn_pipe_reader<R>(
    pipe: Option<R>,
    buffer: Arc<Mutex<Vec<u8>>>,
    limit: usize,
    streamed: bool,
    is_error: bool,
    sink: Option<Arc<dyn ProcessOutputSink>>,
) -> JoinHandle<PipeOutcome>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let Some(reader) = pipe else {
            return PipeOutcome::Completed;
        };

        read_pipe_loop(reader, buffer, limit, streamed, is_error, sink).await
    })
}

/// 以 64 KiB 堆缓冲持续读取管道输出，并在不持锁的情况下转发给接收端。
async fn read_pipe_loop<R>(
    mut reader: R,
    buffer: Arc<Mutex<Vec<u8>>>,
    limit: usize,
    streamed: bool,
    is_error: bool,
    sink: Option<Arc<dyn ProcessOutputSink>>,
) -> PipeOutcome
where
    R: AsyncRead + Unpin,
{
    let mut chunk = vec![0u8; PIPE_READ_CHUNK_SIZE];

    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => return PipeOutcome::Completed,

            Ok(read_len) => {
                let bytes = &chunk[..read_len];

                if streamed {
                    if let Some(output_sink) = &sink {
                        output_sink.on_output(bytes, is_error);
                    }

                    continue;
                }

                let (kept_len, exceeded) = append_bounded(&buffer, bytes, limit);

                if kept_len > 0
                    && let Some(output_sink) = &sink
                {
                    output_sink.on_output(&bytes[..kept_len], is_error);
                }

                if exceeded {
                    return PipeOutcome::LimitExceeded;
                }
            }

            Err(error) => {
                tracing::error!(
                    target: "spooky.process",
                    is_error,
                    error_kind = ?error.kind(),
                    "读取本机进程输出管道失败"
                );

                return PipeOutcome::IoFailed(format!(
                    "pipe read failed ({:?}): {error}",
                    error.kind()
                ));
            }
        }
    }
}

/// 在临界区内将本次读取的字节追加到共享缓冲并截断至容量上限。
fn append_bounded(buffer: &Arc<Mutex<Vec<u8>>>, bytes: &[u8], limit: usize) -> (usize, bool) {
    let mut guard = match buffer.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };

    let remaining = limit.saturating_sub(guard.len());
    let kept_len = bytes.len().min(remaining);

    if kept_len > 0 {
        guard.extend_from_slice(&bytes[..kept_len]);
    }

    let exceeded = bytes.len() > remaining;

    (kept_len, exceeded)
}

/// 将管道任务的 `JoinHandle` 结果转换为协调循环的中断信号（正常完成返回 `None`）。
fn map_pipe_join_result(result: Result<PipeOutcome, JoinError>) -> Option<EarlyStop> {
    match result {
        Ok(PipeOutcome::Completed) => None,
        Ok(PipeOutcome::LimitExceeded) => Some(EarlyStop::LimitExceeded),
        Ok(PipeOutcome::IoFailed(diagnostic)) => Some(EarlyStop::IoFailed(diagnostic)),
        Err(join_error) => Some(EarlyStop::IoFailed(format!(
            "pipe reader task failed: {join_error}"
        ))),
    }
}

/// 在取消进程树后短暂并发排空剩余输出管道，超时则强制终止未完成任务。
async fn drain_remaining_pipes(
    mut stdout_task: Option<JoinHandle<PipeOutcome>>,
    mut stderr_task: Option<JoinHandle<PipeOutcome>>,
) {
    let drain_future = async {
        let wait_stdout = async {
            if let Some(handle) = stdout_task.as_mut() {
                let _ = handle.await;
                stdout_task = None;
            }
        };

        let wait_stderr = async {
            if let Some(handle) = stderr_task.as_mut() {
                let _ = handle.await;
                stderr_task = None;
            }
        };

        tokio::join!(wait_stdout, wait_stderr);
    };

    if timeout(Duration::from_millis(CANCEL_DRAIN_TIMEOUT_MS), drain_future)
        .await
        .is_err()
    {
        abort_pending_pipes(stdout_task, stderr_task).await;
    }
}

/// 立即中止尚未结束的管道读取任务并等待其彻底退出。
async fn abort_pending_pipes(
    stdout_task: Option<JoinHandle<PipeOutcome>>,
    stderr_task: Option<JoinHandle<PipeOutcome>>,
) {
    if let Some(handle) = stdout_task {
        handle.abort();
        let _ = handle.await;
    }

    if let Some(handle) = stderr_task {
        handle.abort();
        let _ = handle.await;
    }
}

/// 从共享输出缓冲中移出已收集的全部字节。
fn take_buffer(buffer: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    let mut guard = match buffer.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };

    std::mem::take(&mut *guard)
}

/// 构造因取消而提前返回的结果。
fn cancelled_result(stdout: Vec<u8>, stderr: Vec<u8>) -> LocalProcessResult {
    LocalProcessResult {
        stdout,
        stderr,
        termination: None,
        is_cancelled: true,
        failure_kind: ProcessFailureKind::None,
        diagnostic: None,
    }
}

/// 构造执行器故障或限流中止的结果。
fn failed_result(
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    failure_kind: ProcessFailureKind,
    diagnostic: Option<String>,
) -> LocalProcessResult {
    LocalProcessResult {
        stdout,
        stderr,
        termination: None,
        is_cancelled: false,
        failure_kind,
        diagnostic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::process::{
        DEFAULT_CANCELLATION_GRACE_MS, ProcessEnvironment, ProcessStdin, ProcessTerminationStatus,
    };
    use crate::runtime::runtime;

    /// 统计实时收到的标准输出与标准错误字节数的测试接收端。
    #[derive(Default)]
    struct CountingSink {
        /// 累计收到的标准输出字节数。
        stdout_bytes: AtomicUsize,

        /// 累计收到的标准错误字节数。
        stderr_bytes: AtomicUsize,
    }

    impl ProcessOutputSink for CountingSink {
        fn on_output(&self, data: &[u8], is_error: bool) {
            if is_error {
                self.stderr_bytes.fetch_add(data.len(), Ordering::SeqCst);
            } else {
                self.stdout_bytes.fetch_add(data.len(), Ordering::SeqCst);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn streamed_all_drains_unbounded_stdout_and_stderr_while_streamed_keeps_stderr_limit() {
        let sink = Arc::new(CountingSink::default());

        let streamed_all_req = LocalProcessRequest {
            executable: "/bin/sh".to_owned(),
            arguments: vec![
                "-c".to_owned(),
                "dd if=/dev/zero bs=1024 count=64 2>/dev/null; dd if=/dev/zero bs=1024 count=96 >&2 2>/dev/null; exit 3"
                    .to_owned(),
            ],
            working_directory: None,
            environment: ProcessEnvironment::default(),
            stdin: ProcessStdin::None,
            output_mode: OutputMode::StreamedAll,
            stdout_limit: 512,
            stderr_limit: 512,
            cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
        };

        let result = runtime().block_on(execute_local_process(
            streamed_all_req,
            CancelToken::new(),
            Some(Arc::clone(&sink) as Arc<dyn ProcessOutputSink>),
        ));

        assert_eq!(result.failure_kind, ProcessFailureKind::None);
        assert_eq!(
            result.termination,
            Some(ProcessTerminationStatus::Exited(3))
        );
        assert!(result.stdout.is_empty());
        assert!(result.stderr.is_empty());
        assert_eq!(sink.stdout_bytes.load(Ordering::SeqCst), 64 * 1024);
        assert_eq!(sink.stderr_bytes.load(Ordering::SeqCst), 96 * 1024);

        // 核对 `OutputMode::Streamed` 原有契约不变：标准错误超过 `stderr_limit` 仍触发限流中止。
        let streamed_req = LocalProcessRequest {
            executable: "/bin/sh".to_owned(),
            arguments: vec![
                "-c".to_owned(),
                "dd if=/dev/zero bs=1024 count=32 >&2 2>/dev/null".to_owned(),
            ],
            working_directory: None,
            environment: ProcessEnvironment::default(),
            stdin: ProcessStdin::None,
            output_mode: OutputMode::Streamed,
            stdout_limit: 512,
            stderr_limit: 1024,
            cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
        };

        let streamed_res = runtime().block_on(execute_local_process(
            streamed_req,
            CancelToken::new(),
            None,
        ));

        assert_eq!(
            streamed_res.failure_kind,
            ProcessFailureKind::OutputLimitExceeded
        );
        assert_eq!(streamed_res.stderr.len(), 1024);
    }

    #[cfg(windows)]
    #[test]
    fn windows_streamed_all_drains_unbounded_stdout_and_stderr_while_streamed_keeps_stderr_limit() {
        let sink = Arc::new(CountingSink::default());

        let streamed_all_req = LocalProcessRequest {
            executable: "powershell.exe".to_owned(),
            arguments: vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                concat!(
                    "$out = [Console]::OpenStandardOutput(); ",
                    "$err = [Console]::OpenStandardError(); ",
                    "$b1 = New-Object byte[] 65536; ",
                    "$b2 = New-Object byte[] 98304; ",
                    "$out.Write($b1, 0, $b1.Length); $out.Flush(); ",
                    "$err.Write($b2, 0, $b2.Length); $err.Flush(); ",
                    "exit 3"
                )
                .to_owned(),
            ],
            working_directory: None,
            environment: ProcessEnvironment::default(),
            stdin: ProcessStdin::None,
            output_mode: OutputMode::StreamedAll,
            stdout_limit: 512,
            stderr_limit: 512,
            cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
        };

        let result = runtime().block_on(execute_local_process(
            streamed_all_req,
            CancelToken::new(),
            Some(Arc::clone(&sink) as Arc<dyn ProcessOutputSink>),
        ));

        assert_eq!(result.failure_kind, ProcessFailureKind::None);
        assert_eq!(
            result.termination,
            Some(ProcessTerminationStatus::Exited(3))
        );
        assert!(result.stdout.is_empty());
        assert!(result.stderr.is_empty());
        assert_eq!(sink.stdout_bytes.load(Ordering::SeqCst), 64 * 1024);
        assert_eq!(sink.stderr_bytes.load(Ordering::SeqCst), 96 * 1024);

        // 核对 `OutputMode::Streamed` 原有契约不变：标准错误超过 `stderr_limit` 仍触发限流中止。
        let streamed_req = LocalProcessRequest {
            executable: "powershell.exe".to_owned(),
            arguments: vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                concat!(
                    "$err = [Console]::OpenStandardError(); ",
                    "$b = New-Object byte[] 32768; ",
                    "$err.Write($b, 0, $b.Length); $err.Flush()"
                )
                .to_owned(),
            ],
            working_directory: None,
            environment: ProcessEnvironment::default(),
            stdin: ProcessStdin::None,
            output_mode: OutputMode::Streamed,
            stdout_limit: 512,
            stderr_limit: 1024,
            cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
        };

        let streamed_res = runtime().block_on(execute_local_process(
            streamed_req,
            CancelToken::new(),
            None,
        ));

        assert_eq!(
            streamed_res.failure_kind,
            ProcessFailureKind::OutputLimitExceeded
        );
        assert_eq!(streamed_res.stderr.len(), 1024);
    }
}
