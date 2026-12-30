//! 基于单条系统 SSH 标准输入输出通道的 serve v3 多路复用引擎。

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use crate::callback::{CallbackCore, WireResponse};
use crate::foundation::{RawDeflateInflater, SecretBytes};
use crate::process::platform::{
    current_platform, effective_env_value, is_valid_env_name, resolve_executable,
};
use crate::process::{
    DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, OutputMode, ProcessEnvironment,
    ProcessTerminationStatus,
};
use crate::runtime::CancelToken;

#[cfg(unix)]
use crate::process::unix as platform_proc;

#[cfg(windows)]
use crate::process::windows as platform_proc;

use super::protocol::{
    COMPRESSION_CAPABILITY, FRAME_CHUNK_LIMIT, FRAME_INLINE_REQUEST_LIMIT, FrameDecoder,
    FrameEvent, HealthSplitter, SERVE_VERSION, STDIN_WINDOW_BYTES, STDOUT_ACK_THRESHOLD,
    STDOUT_FLOW_CONTROL_CAPABILITY, encode_abort, encode_callback_response, encode_cancel,
    encode_exec_start, encode_probe, encode_stdin_data, encode_stdin_eof, encode_stdout_ack,
    exec_start_size,
};
use super::{FILE_MISSING_EXIT_CODE, RemoteCommandResult, SshOutputCompression};

/// 通道进程前导之后保留的自身标准错误诊断字节上限（64 KiB）。
const CHANNEL_DIAGNOSTIC_LIMIT: usize = 64 * 1024;

/// 写入器与管道读取器使用的单次缓冲区大小（64 KiB）。
const IO_CHUNK_SIZE: usize = 64 * 1024;

/// 进程被主动终止后排空未结束读写任务的最长等待时长。
const REAP_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);

/// 进程正常退出后排空读写任务的最长等待时长，避免高负载下截断前导输出。
const NORMAL_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// 自动压缩策略下发送往返探测帧的次数。
const PROBE_COUNT: usize = 3;

/// 启用标准输出压缩的最低往返时延阈值。
const COMPRESSION_ROUND_TRIP_THRESHOLD: Duration = Duration::from_millis(3);

/// 单个批处理周期内最多连续处理的低优先级数据帧数量，防止饥饿控制帧。
const LOW_PRIORITY_BATCH_LIMIT: usize = 16;

/// 经复用通道执行远端命令时提供的标准输入来源。
#[derive(Clone, PartialEq, Eq)]
pub enum SshStdin {
    /// 不提供标准输入，远端命令读取空设备。
    None,

    /// 内存字节切片，未超内联上限时随 `EXEC_START` 一并发送，否则自动切换流式传输。
    Bytes(Vec<u8>),

    /// 敏感内存字节，内联或流式帧编码并在写出或释放后自动擦零，且 `Debug` 输出脱敏。
    SecretBytes(SecretBytes),

    /// 本机文件路径，通过滑动窗口流式分块发送至远端。
    FilePath(PathBuf),
}

impl fmt::Debug for SshStdin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => formatter.write_str("None"),

            Self::Bytes(bytes) => formatter.debug_tuple("Bytes").field(bytes).finish(),

            Self::SecretBytes(_) => formatter.write_str("SecretBytes([REDACTED])"),

            Self::FilePath(path) => formatter.debug_tuple("FilePath").field(path).finish(),
        }
    }
}

/// 通道命令的实时输出接收回调接口。
pub trait ChannelOutputSink: Send + Sync {
    /// 接收一段来自远端命令的标准输出或标准错误分片。
    fn on_output(&self, data: &[u8], is_error: bool);
}

/// 经 `SshChannel` 执行或流式下载操作产生的错误类别。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelError {
    /// 请求尚未开始写出（或入队前已取消、通道未就绪或已关闭），远端未执行。
    NotExecuted,

    /// 请求已开始执行期间被协同取消。
    Cancelled(RemoteCommandResult),

    /// 缓冲输出或标准错误超出配置上限。
    OutputLimitExceeded(RemoteCommandResult),

    /// 本机文件读写、管道 I/O 或进程启动发生故障。
    IoFailed {
        /// 故障前已收集到的部分命令结果。
        result: RemoteCommandResult,

        /// 不含敏感信息的内部诊断说明。
        diagnostic: Option<String>,
    },

    /// `read-file` 目标文件在远端不存在（退出码 `2`）。
    FileMissing,
}

impl fmt::Display for ChannelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotExecuted => formatter.write_str("channel request was not executed"),
            Self::Cancelled(_) => formatter.write_str("channel request was cancelled"),
            Self::OutputLimitExceeded(_) => {
                formatter.write_str("channel request output limit exceeded")
            }
            Self::IoFailed {
                diagnostic: Some(msg),
                ..
            } => write!(formatter, "channel I/O failed: {msg}"),
            Self::IoFailed {
                diagnostic: None, ..
            } => formatter.write_str("channel I/O failed"),
            Self::FileMissing => formatter.write_str("remote file does not exist"),
        }
    }
}

impl std::error::Error for ChannelError {}

/// 单次通道执行返回的结果封装，携带分配的请求标识以便上层按需发送 `CANCEL` 帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelExecution {
    /// 本次请求分配的协议标识；入队前即拒绝或失败时为 `0`。
    pub request_id: u32,

    /// 远端命令结果或通道层执行错误。
    pub result: Result<RemoteCommandResult, ChannelError>,
}

/// 启动一条 `SshChannel` 所需的进程、前导、回调与超时配置。
#[derive(Clone)]
pub struct SshChannelSpawn {
    /// 本地 SSH 可执行文件名或路径。
    pub executable: String,

    /// 传递给 SSH 可执行文件的参数列表。
    pub arguments: Vec<String>,

    /// 本地 SSH 子进程环境变量配置。
    pub environment: ProcessEnvironment,

    /// 在任何 v3 协议帧之前先写入通道标准输入的原始字节（用于 `deploy-and-serve`）。
    pub initial_raw_stdin: Option<Vec<u8>>,

    /// 是否先用 `HealthSplitter` 解析体检或部署前导输出后再转入 `FrameDecoder`。
    pub has_preamble: bool,

    /// 记入前导结果 `RemoteCommandResult` 的业务参数列表。
    pub preamble_arguments: Vec<String>,

    /// 可选的通道内回调中继核心，用于应答 `CALLBACK_REQ` 帧。
    pub callback_core: Option<Arc<CallbackCore>>,

    /// 前导结束后等待远端 `READY` 帧的超时时长。
    pub readiness_timeout: Duration,

    /// 主动关闭通道进程树时 `SIGTERM` 与 `SIGKILL` 之间的宽限时长。
    pub cancellation_grace: Duration,

    /// 通道非持有者主动 `close()` 断开时的通知回调。
    pub on_disconnect: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for SshChannelSpawn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SshChannelSpawn")
            .field("executable", &self.executable)
            .field("arguments", &self.arguments)
            .field("has_initial_raw_stdin", &self.initial_raw_stdin.is_some())
            .field("has_preamble", &self.has_preamble)
            .field("preamble_arguments", &self.preamble_arguments)
            .field("has_callback_core", &self.callback_core.is_some())
            .field("readiness_timeout", &self.readiness_timeout)
            .field("cancellation_grace", &self.cancellation_grace)
            .finish()
    }
}

/// 单条 SSH 常驻多路复用通道句柄，支持并发读写、流式输入输出、压缩与进程组级取消。
#[derive(Clone)]
pub struct SshChannel {
    /// 共享内部引擎实例。
    inner: Arc<ChannelInner>,
}

impl fmt::Debug for SshChannel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SshChannel")
            .field("is_ready", &self.is_ready())
            .field("is_closed", &self.is_closed())
            .finish()
    }
}

/// 请求在 `writer_task` 写通道中的进度阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestProgress {
    /// 已登记并在高优先级写队列中排队等待写出。
    Queued,

    /// `writer_task` 正在将请求帧写入 `ssh.stdin`。
    Writing,

    /// 请求帧已完整写出并刷新至远端，远端可能已开始执行。
    Written,
}

/// 派发给单个正在执行的通道请求的事件。
enum ChannelEvent {
    /// 远端进程的一段标准输出分片。
    Stdout(Vec<u8>),

    /// 远端进程的一段标准错误分片。
    Stderr(Vec<u8>),

    /// 远端进程的一段 raw deflate 压缩标准输出分片。
    StdoutCompressed(Vec<u8>),

    /// 远端进程已退出并携带退出码。
    Exit(i32),

    /// 通道在请求写出后断开，附带通道自身收集的诊断标准错误。
    Disconnected(Vec<u8>),

    /// 请求未完整写出或被提前放弃，远端未执行。
    NotExecuted,

    /// 流式标准输入文件读取发生本机 I/O 故障。
    StdinIoFailed(String),
}

/// 流式标准输入写入子任务的滑动窗口信用控制器。
struct StdinCredit {
    /// 当前剩余可发送的滑动窗口字节数。
    available: AtomicUsize,

    /// 流式输入是否因请求结束、取消或通道关闭而中止。
    closed: AtomicBool,

    /// 信用增加或状态关闭时的异步唤醒器。
    notify: Notify,
}

impl StdinCredit {
    /// 使用协议规定的 1 MiB 滑动窗口初始化信用控制器。
    fn new() -> Arc<Self> {
        Arc::new(Self {
            available: AtomicUsize::new(STDIN_WINDOW_BYTES),
            closed: AtomicBool::new(false),
            notify: Notify::new(),
        })
    }

    /// 原子消费指定字节数的窗口信用；不足时返回 `false`。
    fn try_consume(&self, bytes: usize) -> bool {
        let mut current = self.available.load(Ordering::Acquire);

        loop {
            if current < bytes {
                return false;
            }

            match self.available.compare_exchange_weak(
                current,
                current - bytes,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// 收到远端 `STDIN_ACK` 后归还相应字节信用并唤醒等待中的写入任务。
    fn grant(&self, bytes: usize) {
        self.available.fetch_add(bytes, Ordering::AcqRel);
        self.notify.notify_one();
    }

    /// 标记流式输入中止并唤醒所有等待信用的任务。
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// 等待直到成功扣减指定字节数或信用控制器已关闭。
    async fn wait_consume(&self, bytes: usize) -> bool {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);

            // 先注册唤醒器再检查关闭标记与信用，避免并发 `close()` 的 `notify_waiters()` 丢失唤醒。
            notified.as_mut().enable();

            if self.closed.load(Ordering::Acquire) {
                return false;
            }

            if self.try_consume(bytes) {
                return true;
            }

            notified.await;
        }
    }
}

/// 活跃请求在通道状态表中的登记记录。
struct RequestEntry {
    /// 写入进度阶段。
    progress: RequestProgress,

    /// 无界事件发送端，保证解码线程派发永不阻塞。
    events: mpsc::UnboundedSender<ChannelEvent>,

    /// 流式标准输入窗口信用控制器。
    stdin_credit: Arc<StdinCredit>,
}

/// 待写出至 SSH 通道的协议帧载荷，敏感帧在写出或丢弃时自动擦零。
enum FrameBytes {
    /// 普通非敏感协议帧。
    Plain(Vec<u8>),

    /// 包含敏感输入的协议帧，释放时自动以 `write_volatile` 擦零。
    Secret(SecretBytes),
}

impl FrameBytes {
    /// 返回完整已编码协议帧的只读字节切片。
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Plain(bytes) => bytes,
            Self::Secret(secret) => secret.as_slice(),
        }
    }
}

/// 高优先级控制帧写入指令（严格优先于流式标准输入数据帧）。
enum HighPriorityWrite {
    /// 写出单个请求的 `EXEC_START` 帧。
    ExecStart {
        /// 请求标识。
        id: u32,

        /// 已编码的完整帧字节。
        frame: FrameBytes,
    },

    /// 写出控制帧（`ABORT` / `PROBE` / `CANCEL` / `CALLBACK_RESP`）。
    Control(Vec<u8>),
}

/// 低优先级流式标准输入写入指令。
enum LowPriorityWrite {
    /// 写出 `STDIN_DATA` 帧。
    StdinData {
        /// 请求标识。
        id: u32,

        /// 已编码的完整帧字节。
        frame: FrameBytes,
    },

    /// 写出 `STDIN_EOF` 帧。
    StdinEof {
        /// 请求标识。
        id: u32,

        /// 已编码的完整帧字节。
        frame: Vec<u8>,
    },
}

/// 通道的可变共享状态，所有持锁操作均为纯内存更新且绝不跨越 `.await`。
struct ChannelState {
    /// 是否已收到合法版本 `SERVE_VERSION` 的 `READY` 帧。
    is_ready: bool,

    /// 远端就绪帧宣告的能力位集合。
    capabilities: u8,

    /// 后续请求是否默认开启标准输出压缩。
    compresses_output: bool,

    /// 通道是否已经关闭，不再接纳新请求。
    is_closed: bool,

    /// 递增的非零请求 / 探测 / 取消标识生成器。
    next_identifier: u32,

    /// 所有尚未退出或被放弃的活跃请求表。
    requests: HashMap<u32, RequestEntry>,

    /// 等待通道就绪或关闭的一次性通知列表。
    readiness_waiters: Vec<oneshot::Sender<bool>>,

    /// 等待 `PROBE_REPLY` 的一次性通知表。
    probes: HashMap<u32, oneshot::Sender<bool>>,

    /// 等待 `CANCEL_RESULT` 的一次性通知表。
    cancellations: HashMap<u32, oneshot::Sender<bool>>,

    /// 通道自身在 `:channel` 之后累积的标准错误诊断，最多保留 64 KiB。
    diagnostic: Vec<u8>,

    /// 是否已向进程回收任务发送过终止请求。
    terminate_requested: bool,

    /// 是否由持有者主动调用 `close()` 关闭，用于抑制 `on_disconnect`。
    by_owner: bool,

    /// 下一次终止进程树时是否立即强杀（`interrupt()` 模拟突然断线）。
    force_kill: bool,
}

/// 连接体检或部署前导的解析与等待状态。
struct PreambleState {
    /// 尚待遇到 `:channel` 标记的输出流路数（初始为 2）。
    remaining_streams: usize,

    /// 前导期间收集的标准输出缓冲。
    stdout: Vec<u8>,

    /// 前导期间收集的标准错误缓冲。
    stderr: Vec<u8>,

    /// 已定格的前导最终结果。
    outcome: Option<Result<RemoteCommandResult, ChannelError>>,

    /// 等待前导结果的一次性通知列表。
    waiters: Vec<oneshot::Sender<Result<RemoteCommandResult, ChannelError>>>,
}

/// 前导协调器，负责在两路输出都到达 `:channel` 或进程提前退出时完成前导结果。
struct PreambleCoordinator {
    /// 记入前导结果的参数列表。
    arguments: Vec<String>,

    /// 受互斥锁保护的前导累积缓冲与完成状态。
    state: Mutex<PreambleState>,
}

impl PreambleCoordinator {
    /// 创建处于待接收状态的前导协调器。
    fn new(arguments: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            arguments,
            state: Mutex::new(PreambleState {
                remaining_streams: 2,
                stdout: Vec::new(),
                stderr: Vec::new(),
                outcome: None,
                waiters: Vec::new(),
            }),
        })
    }

    /// 异步等待前导完成并返回其命令结果或失败原因。
    async fn wait_outcome(&self) -> Result<RemoteCommandResult, ChannelError> {
        let rx = {
            let mut guard = lock_mutex(&self.state);

            if let Some(outcome) = &guard.outcome {
                return outcome.clone();
            }

            let (tx, rx) = oneshot::channel();
            guard.waiters.push(tx);
            rx
        };

        rx.await.unwrap_or(Err(ChannelError::NotExecuted))
    }

    /// 将前导某一流切出的非通道字节记入缓冲；若超出上限则立即以超限结束前导。
    fn record_bytes(&self, data: &[u8], is_error: bool) -> Result<(), ChannelError> {
        if data.is_empty() {
            return Ok(());
        }

        let mut exceeded_result = None;
        let waiters = {
            let mut guard = lock_mutex(&self.state);

            if guard.outcome.is_some() {
                return Ok(());
            }

            let limit = if is_error {
                DEFAULT_STDERR_LIMIT
            } else {
                DEFAULT_STDOUT_LIMIT
            };

            let target = if is_error {
                &mut guard.stderr
            } else {
                &mut guard.stdout
            };

            let remaining = limit.saturating_sub(target.len());
            let take = data.len().min(remaining);

            if take > 0 {
                target.extend_from_slice(&data[..take]);
            }

            if data.len() > remaining {
                let result = RemoteCommandResult::new(
                    self.arguments.clone(),
                    std::mem::take(&mut guard.stdout),
                    std::mem::take(&mut guard.stderr),
                    None,
                    false,
                );
                let err = ChannelError::OutputLimitExceeded(result);
                guard.outcome = Some(Err(err.clone()));
                exceeded_result = Some(err);
                std::mem::take(&mut guard.waiters)
            } else {
                Vec::new()
            }
        };

        if let Some(err) = exceeded_result {
            for waiter in waiters {
                let _ = waiter.send(Err(err.clone()));
            }

            return Err(err);
        }

        Ok(())
    }

    /// 标记其中一路输出到达 `:channel`；当两路都到达时以退出码 `0` 结束前导并返回 `true`。
    fn mark_stream_passed(&self) -> bool {
        let (passed_both, outcome_and_waiters) = {
            let mut guard = lock_mutex(&self.state);

            if guard.outcome.is_some() {
                return false;
            }

            guard.remaining_streams = guard.remaining_streams.saturating_sub(1);

            if guard.remaining_streams == 0 {
                let result = RemoteCommandResult::new(
                    self.arguments.clone(),
                    std::mem::take(&mut guard.stdout),
                    std::mem::take(&mut guard.stderr),
                    Some(ProcessTerminationStatus::Exited(0)),
                    false,
                );
                let outcome = Ok(result);
                guard.outcome = Some(outcome.clone());
                let waiters = std::mem::take(&mut guard.waiters);
                (true, Some((outcome, waiters)))
            } else {
                (false, None)
            }
        };

        if let Some((outcome, waiters)) = outcome_and_waiters {
            for waiter in waiters {
                let _ = waiter.send(outcome.clone());
            }
        }

        passed_both
    }

    /// 在前导尚未完成时按进程退出状态或失败原因结束前导。
    fn finish_with_status(
        &self,
        termination: Option<ProcessTerminationStatus>,
        cancelled: bool,
        io_diagnostic: Option<String>,
    ) {
        let outcome_and_waiters = {
            let mut guard = lock_mutex(&self.state);

            if guard.outcome.is_some() {
                return;
            }

            let result = RemoteCommandResult::new(
                self.arguments.clone(),
                std::mem::take(&mut guard.stdout),
                std::mem::take(&mut guard.stderr),
                termination,
                cancelled,
            );

            let outcome = if cancelled {
                Err(ChannelError::Cancelled(result))
            } else if let Some(diag) = io_diagnostic {
                Err(ChannelError::IoFailed {
                    result,
                    diagnostic: Some(diag),
                })
            } else if result.exit_code().is_some() {
                Ok(result)
            } else {
                Err(ChannelError::IoFailed {
                    result,
                    diagnostic: Some("channel process terminated without exit code".to_owned()),
                })
            };

            guard.outcome = Some(outcome.clone());
            let waiters = std::mem::take(&mut guard.waiters);
            (outcome, waiters)
        };

        let (outcome, waiters) = outcome_and_waiters;

        for waiter in waiters {
            let _ = waiter.send(outcome.clone());
        }
    }
}

/// 通道内部共享核心结构，负责协调读写任务、进程回收与断线收尾。
struct ChannelInner {
    /// 通道共享状态。
    state: Mutex<ChannelState>,

    /// 高优先级控制帧发送端。
    high_tx: mpsc::UnboundedSender<HighPriorityWrite>,

    /// 低优先级流式标准输入发送端。
    low_tx: mpsc::UnboundedSender<LowPriorityWrite>,

    /// 可选的前导协调器。
    preamble: Option<Arc<PreambleCoordinator>>,

    /// 可选的通道内回调中继核心。
    callback_core: Option<Arc<CallbackCore>>,

    /// 等待 `READY` 帧的超时期限。
    readiness_timeout: Duration,

    /// 主动关闭时发送 `SIGTERM` 后的宽限时长。
    cancellation_grace: Duration,

    /// 意外断开回调（由持有者主动 `close()` 时不触发）。
    on_disconnect: Option<Arc<dyn Fn() + Send + Sync>>,

    /// 通知 `writer_task` 关闭标准输入并退出的唤醒器。
    writer_stop: Notify,

    /// 通知 `process_reaper_task` 终止子进程树的唤醒器。
    terminate_notify: Notify,

    /// 指示子进程已被回收且 `shutdown` 已执行完毕的广播接收端。
    reaped_rx: watch::Receiver<bool>,

    /// 仅在 Unix 测试下观测未消费标准输出积压与消费进度的统计器。
    #[cfg(all(test, unix))]
    stdout_backlog: Arc<StdoutBacklogStats>,

    /// 仅在 Unix 测试下用于确定性暂停 `writer_task` 推进 `ExecStart` 的互斥锁。
    #[cfg(all(test, unix))]
    writer_pause: Arc<tokio::sync::Mutex<()>>,
}

/// 仅在 Unix 测试下用于确定性观测未消费标准输出积压与消费进度的统计器。
#[cfg(all(test, unix))]
struct StdoutBacklogStats {
    /// 当前尚未被请求消费端取出的标准输出字节数。
    current: AtomicUsize,

    /// 观测到的历史峰值未消费标准输出字节数。
    peak: AtomicUsize,

    /// 已由请求消费端完成消费的累计原始标准输出字节数。
    consumed: AtomicUsize,

    /// 已从远端收到的标准输出帧数（含压缩与未压缩分片）。
    frames: AtomicUsize,

    /// 积压或消费进度更新时的唤醒器。
    notify: Notify,
}

#[cfg(all(test, unix))]
impl StdoutBacklogStats {
    /// 创建初始计数值全部为零的统计器。
    fn new() -> Arc<Self> {
        Arc::new(Self {
            current: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            consumed: AtomicUsize::new(0),
            frames: AtomicUsize::new(0),
            notify: Notify::new(),
        })
    }

    /// 记入一段已入队待消费的标准输出字节并刷新峰值。
    fn record_add(&self, bytes: usize) {
        self.frames.fetch_add(1, Ordering::AcqRel);

        if bytes > 0 {
            let updated = self.current.fetch_add(bytes, Ordering::AcqRel) + bytes;
            self.peak.fetch_max(updated, Ordering::AcqRel);
        }

        self.notify.notify_waiters();
    }

    /// 在消费端取出或放弃分片时扣减未消费积压字节数。
    fn record_sub(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }

        self.current.fetch_sub(bytes, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    /// 在消费端完成 `append_output` 后累加已消费的原始标准输出字节数。
    fn record_consumed(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }

        self.consumed.fetch_add(bytes, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    /// 确定性挂起直到统计状态满足给定条件。
    async fn wait_until(&self, predicate: impl Fn(&Self) -> bool) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);

            // 先注册唤醒器再检查条件，避免并发更新丢失唤醒。
            notified.as_mut().enable();

            if predicate(self) {
                return;
            }

            notified.await;
        }
    }
}

impl ChannelInner {
    /// 触发进程终止流程（可选择立即强杀），同时唤醒写任务退出。
    fn request_terminate(&self, by_owner: bool, force_kill: bool) {
        let should_notify = {
            let mut guard = lock_mutex(&self.state);

            if by_owner {
                guard.by_owner = true;
            }

            if force_kill {
                guard.force_kill = true;
            }

            if guard.terminate_requested {
                false
            } else {
                guard.terminate_requested = true;
                true
            }
        };

        self.writer_stop.notify_waiters();

        if should_notify {
            self.terminate_notify.notify_one();
        } else if force_kill {
            // 若此前已在温和终止过程中，再次唤醒确保读取最新 force_kill 标记。
            self.terminate_notify.notify_one();
        }
    }

    /// 统一关闭通道：清理活跃请求、唤醒所有等待者并在非持有者主动关闭时触发 `on_disconnect`。
    fn shutdown(&self) {
        let (finished, waiters, probes, cancellations, by_owner) = {
            let mut guard = lock_mutex(&self.state);

            if guard.is_closed {
                return;
            }

            guard.is_closed = true;

            let was_ready = guard.is_ready;
            let diagnostic = guard.diagnostic.clone();

            let mut completed_requests = Vec::new();
            let mut remaining_requests = HashMap::new();

            for (id, entry) in guard.requests.drain() {
                if entry.progress == RequestProgress::Writing {
                    // 正在写的请求由 writer_task 写完或失败时决定最终归宿。
                    remaining_requests.insert(id, entry);
                } else {
                    entry.stdin_credit.close();
                    let event = if entry.progress == RequestProgress::Written && was_ready {
                        ChannelEvent::Disconnected(diagnostic.clone())
                    } else {
                        ChannelEvent::NotExecuted
                    };
                    completed_requests.push((entry.events, event));
                }
            }

            guard.requests = remaining_requests;

            let waiters = std::mem::take(&mut guard.readiness_waiters);
            let probes: Vec<oneshot::Sender<bool>> =
                guard.probes.drain().map(|(_, tx)| tx).collect();
            let cancellations: Vec<oneshot::Sender<bool>> =
                guard.cancellations.drain().map(|(_, tx)| tx).collect();

            (
                completed_requests,
                waiters,
                probes,
                cancellations,
                guard.by_owner,
            )
        };

        self.writer_stop.notify_waiters();

        for (tx, event) in finished {
            let _ = tx.send(event);
        }

        for waiter in waiters {
            let _ = waiter.send(false);
        }

        for probe in probes {
            let _ = probe.send(false);
        }

        for cancel in cancellations {
            let _ = cancel.send(false);
        }

        if !by_owner && let Some(callback) = &self.on_disconnect {
            callback();
        }
    }

    /// 在 `writer_task` 确认退出（含超时中止）后，收尾因写管道卡死仍滞留在状态表中的 `Writing` 请求。
    fn finish_aborted_writing_requests(&self) {
        let remaining = {
            let mut guard = lock_mutex(&self.state);

            if guard.requests.is_empty() {
                return;
            }

            let was_ready = guard.is_ready;
            let diagnostic = guard.diagnostic.clone();

            guard
                .requests
                .drain()
                .map(|(_, entry)| {
                    entry.stdin_credit.close();
                    let event = if was_ready {
                        ChannelEvent::Disconnected(diagnostic.clone())
                    } else {
                        ChannelEvent::NotExecuted
                    };
                    (entry.events, event)
                })
                .collect::<Vec<_>>()
        };

        for (tx, event) in remaining {
            let _ = tx.send(event);
        }
    }

    /// 分配下一个非零请求 / 探测 / 取消标识。
    fn allocate_identifier(guard: &mut ChannelState) -> u32 {
        loop {
            let id = guard.next_identifier;
            guard.next_identifier = guard.next_identifier.wrapping_add(1);

            if guard.next_identifier == 0 {
                guard.next_identifier = 1;
            }

            if id != 0
                && !guard.requests.contains_key(&id)
                && !guard.probes.contains_key(&id)
                && !guard.cancellations.contains_key(&id)
            {
                return id;
            }
        }
    }

    /// 启动就绪帧超时监控任务；超期仍未收到 `READY` 时终止通道进程。
    fn arm_readiness_timeout(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let timeout_duration = self.readiness_timeout;

        tokio::spawn(async move {
            sleep(timeout_duration).await;

            let Some(inner) = weak.upgrade() else {
                return;
            };

            let should_stop = {
                let guard = lock_mutex(&inner.state);
                !guard.is_ready && !guard.is_closed
            };

            if should_stop {
                inner.request_terminate(false, false);
            }
        });
    }

    /// 在请求解压缩失败或收到非法帧时立即中止该请求并销毁通道。
    fn break_channel(&self, dropping_id: u32) -> Vec<u8> {
        let (removed, diagnostic) = {
            let mut guard = lock_mutex(&self.state);
            let removed = guard.requests.remove(&dropping_id);
            (removed, guard.diagnostic.clone())
        };

        if let Some(entry) = removed {
            entry.stdin_credit.close();
            drop(entry.events);
        }

        self.request_terminate(false, false);
        diagnostic
    }

    /// 放弃或中止指定请求：排队阶段直接移除并返回 `true`，已开始写出时发送 `ABORT` 并返回 `false`。
    fn abort_request(&self, id: u32) -> bool {
        let removed = {
            let mut guard = lock_mutex(&self.state);
            guard.requests.remove(&id)
        };

        let Some(entry) = removed else {
            return false;
        };

        entry.stdin_credit.close();

        if entry.progress == RequestProgress::Queued {
            let _ = entry.events.send(ChannelEvent::NotExecuted);
            return true;
        }

        let is_closed = lock_mutex(&self.state).is_closed;

        if !is_closed {
            let _ = self
                .high_tx
                .send(HighPriorityWrite::Control(encode_abort(id)));
        }

        false
    }

    /// 派发 `stdout_reader_task` 解码出的单条 v3 协议帧事件，永不阻塞于下游消费。
    fn deliver_frame_event(self: &Arc<Self>, event: FrameEvent) -> bool {
        match event {
            FrameEvent::Ready {
                version,
                capabilities,
            } => {
                if version != SERVE_VERSION {
                    return false;
                }

                let (ready, waiters) = {
                    let mut guard = lock_mutex(&self.state);

                    if !guard.is_closed {
                        guard.is_ready = true;
                        guard.capabilities = capabilities;
                    }

                    let waiters = std::mem::take(&mut guard.readiness_waiters);
                    (guard.is_ready && !guard.is_closed, waiters)
                };

                for waiter in waiters {
                    let _ = waiter.send(ready);
                }

                true
            }

            FrameEvent::Stdout { id, data } => {
                // 在通道状态锁内同步完成积压记账与事件投递，避免提前丢弃 Future 时观测到短暂未归零。
                let guard = lock_mutex(&self.state);

                if let Some(entry) = guard.requests.get(&id) {
                    #[cfg(all(test, unix))]
                    let len = data.len();

                    #[cfg(all(test, unix))]
                    self.stdout_backlog.record_add(len);

                    let sent = entry.events.send(ChannelEvent::Stdout(data));

                    #[cfg(all(test, unix))]
                    if sent.is_err() {
                        self.stdout_backlog.record_sub(len);
                    }

                    let _ = sent;
                }

                true
            }

            FrameEvent::Stderr { id, data } => {
                let tx = {
                    let guard = lock_mutex(&self.state);
                    guard.requests.get(&id).map(|entry| entry.events.clone())
                };

                if let Some(tx) = tx {
                    let _ = tx.send(ChannelEvent::Stderr(data));
                }

                true
            }

            FrameEvent::StdoutCompressed { id, data } => {
                // 与非压缩分片保持同一原子顺序，防止状态表移除与排空期间出现积压统计竞态。
                let guard = lock_mutex(&self.state);

                if let Some(entry) = guard.requests.get(&id) {
                    #[cfg(all(test, unix))]
                    let len = data.len();

                    #[cfg(all(test, unix))]
                    self.stdout_backlog.record_add(len);

                    let sent = entry.events.send(ChannelEvent::StdoutCompressed(data));

                    #[cfg(all(test, unix))]
                    if sent.is_err() {
                        self.stdout_backlog.record_sub(len);
                    }

                    let _ = sent;
                }

                true
            }

            FrameEvent::Exit { id, code } => {
                let removed = {
                    let mut guard = lock_mutex(&self.state);
                    guard.requests.remove(&id)
                };

                if let Some(entry) = removed {
                    entry.stdin_credit.close();
                    let _ = entry.events.send(ChannelEvent::Exit(i32::from(code)));
                }

                true
            }

            FrameEvent::ProbeReply { id } => {
                let waiter = {
                    let mut guard = lock_mutex(&self.state);
                    guard.probes.remove(&id)
                };

                if let Some(tx) = waiter {
                    let _ = tx.send(true);
                }

                true
            }

            FrameEvent::StdinAck { id, bytes } => {
                let credit = {
                    let guard = lock_mutex(&self.state);
                    guard
                        .requests
                        .get(&id)
                        .map(|entry| Arc::clone(&entry.stdin_credit))
                };

                if let Some(credit) = credit {
                    credit.grant(bytes as usize);
                }

                true
            }

            FrameEvent::CancelResult { id, confirmed } => {
                let waiter = {
                    let mut guard = lock_mutex(&self.state);
                    guard.cancellations.remove(&id)
                };

                if let Some(tx) = waiter {
                    let _ = tx.send(confirmed);
                }

                true
            }

            FrameEvent::CallbackRequest { id, payload } => {
                let core = self.callback_core.clone();
                let high_tx = self.high_tx.clone();
                let weak = Arc::downgrade(self);

                tokio::spawn(async move {
                    let response = match core {
                        Some(core) => core.handle_raw_request(&payload).await,
                        None => WireResponse::rejected(),
                    };

                    let Some(inner) = weak.upgrade() else {
                        return;
                    };

                    if lock_mutex(&inner.state).is_closed {
                        return;
                    }

                    let mut bytes = serde_json::to_vec(&response)
                        .unwrap_or_else(|_| b"{\"accepted\":false,\"value\":null}".to_vec());

                    if bytes.len() > crate::callback::MAX_MESSAGE_BYTES {
                        bytes = b"{\"accepted\":false,\"value\":null}".to_vec();
                    }

                    let _ = high_tx.send(HighPriorityWrite::Control(encode_callback_response(
                        id, &bytes,
                    )));
                });

                true
            }
        }
    }

    /// 记录通道进程在前导之后发出的诊断标准错误，截断至 64 KiB。
    fn append_diagnostic(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }

        let mut guard = lock_mutex(&self.state);
        let remaining = CHANNEL_DIAGNOSTIC_LIMIT.saturating_sub(guard.diagnostic.len());
        let take = bytes.len().min(remaining);

        if take > 0 {
            guard.diagnostic.extend_from_slice(&bytes[..take]);
        }
    }

    /// 发送一次 `PROBE` 探测帧并等待往返时间。
    async fn probe(&self) -> Option<Duration> {
        let start = Instant::now();
        let (tx, rx) = oneshot::channel();

        let id = {
            let mut guard = lock_mutex(&self.state);

            if guard.is_closed {
                return None;
            }

            let id = Self::allocate_identifier(&mut guard);
            guard.probes.insert(id, tx);
            id
        };

        if self
            .high_tx
            .send(HighPriorityWrite::Control(encode_probe(id)))
            .is_err()
        {
            let mut guard = lock_mutex(&self.state);
            guard.probes.remove(&id);
            return None;
        }

        match rx.await {
            Ok(true) => Some(start.elapsed()),
            _ => None,
        }
    }
}

impl SshChannel {
    /// 启动单条 SSH 通道子进程并派生读写与回收任务，管道或进程创建失败时返回已关闭的通道。
    pub fn spawn(config: SshChannelSpawn) -> Self {
        let (high_tx, high_rx) = mpsc::unbounded_channel();
        let (low_tx, low_rx) = mpsc::unbounded_channel();
        let (reaped_tx, reaped_rx) = watch::channel(false);

        let preamble = if config.has_preamble {
            Some(PreambleCoordinator::new(config.preamble_arguments.clone()))
        } else {
            None
        };

        let inner = Arc::new(ChannelInner {
            state: Mutex::new(ChannelState {
                is_ready: false,
                capabilities: 0,
                compresses_output: false,
                is_closed: false,
                next_identifier: 1,
                requests: HashMap::new(),
                readiness_waiters: Vec::new(),
                probes: HashMap::new(),
                cancellations: HashMap::new(),
                diagnostic: Vec::new(),
                terminate_requested: false,
                by_owner: false,
                force_kill: false,
            }),
            high_tx,
            low_tx,
            preamble: preamble.clone(),
            callback_core: config.callback_core,
            readiness_timeout: config.readiness_timeout,
            cancellation_grace: config.cancellation_grace,
            on_disconnect: config.on_disconnect,
            writer_stop: Notify::new(),
            terminate_notify: Notify::new(),
            reaped_rx,
            #[cfg(all(test, unix))]
            stdout_backlog: StdoutBacklogStats::new(),

            #[cfg(all(test, unix))]
            writer_pause: Arc::new(tokio::sync::Mutex::new(())),
        });

        let mut command =
            build_ssh_command(&config.executable, &config.arguments, &config.environment);

        let mut child = match command.spawn() {
            Ok(child) => child,

            Err(error) => {
                if let Some(preamble) = &preamble {
                    preamble.finish_with_status(
                        None,
                        false,
                        Some(format!(
                            "failed to launch ssh ({:?}): {error}",
                            error.kind()
                        )),
                    );
                }

                inner.shutdown();
                let _ = reaped_tx.send(true);
                return Self { inner };
            }
        };

        let platform_handle = PlatformProcessHandle::attach(&child);
        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let writer_handle = tokio::spawn(writer_task(
            Arc::clone(&inner),
            stdin_pipe,
            config.initial_raw_stdin,
            high_rx,
            low_rx,
        ));

        let stdout_handle = tokio::spawn(stdout_reader_task(
            Arc::clone(&inner),
            stdout_pipe,
            preamble.clone(),
        ));

        let stderr_handle = tokio::spawn(stderr_reader_task(
            Arc::clone(&inner),
            stderr_pipe,
            preamble.clone(),
        ));

        tokio::spawn(process_reaper_task(
            Arc::clone(&inner),
            child,
            platform_handle,
            writer_handle,
            stdout_handle,
            stderr_handle,
            reaped_tx,
        ));

        // 无前导的通道直接从启动后开始计算就绪超时；有前导则在双方通过 `:channel` 后启动。
        if !config.has_preamble {
            inner.arm_readiness_timeout();
        }

        Self { inner }
    }

    /// 判断通道是否已收到 `READY` 帧且尚未关闭。
    pub fn is_ready(&self) -> bool {
        let guard = lock_mutex(&self.inner.state);
        guard.is_ready && !guard.is_closed
    }

    /// 判断通道是否已关闭。
    pub fn is_closed(&self) -> bool {
        lock_mutex(&self.inner.state).is_closed
    }

    /// 返回远端在 `READY` 帧中报告的能力位。
    pub fn capabilities(&self) -> u8 {
        lock_mutex(&self.inner.state).capabilities
    }

    /// 等待通道进入就绪状态或关闭，返回最终是否就绪。
    pub async fn wait_until_ready(&self) -> bool {
        let rx = {
            let mut guard = lock_mutex(&self.inner.state);

            if guard.is_closed {
                return false;
            }

            if guard.is_ready {
                return true;
            }

            let (tx, rx) = oneshot::channel();
            guard.readiness_waiters.push(tx);
            rx
        };

        rx.await.unwrap_or(false)
    }

    /// 等待连接体检或原子部署的前导阶段结束并返回完整命令结果。
    pub async fn preamble_result(&self) -> Result<RemoteCommandResult, ChannelError> {
        let Some(preamble) = &self.inner.preamble else {
            return Err(ChannelError::NotExecuted);
        };

        preamble.wait_outcome().await
    }

    /// 根据远端能力位与配置策略决定是否对后续请求启用标准输出压缩。
    pub fn choose_output_compression(&self, mode: SshOutputCompression) {
        let capable = (self.capabilities() & COMPRESSION_CAPABILITY) != 0;

        if !capable || mode != SshOutputCompression::Automatic {
            let enabled = compresses_output(None, capable, mode);
            lock_mutex(&self.inner.state).compresses_output = enabled;
            return;
        }

        let inner = Arc::clone(&self.inner);

        tokio::spawn(async move {
            let mut shortest: Option<Duration> = None;

            for _ in 0..PROBE_COUNT {
                let Some(round_trip) = inner.probe().await else {
                    return;
                };

                shortest = Some(match shortest {
                    Some(prev) => prev.min(round_trip),
                    None => round_trip,
                });
            }

            let enabled = compresses_output(shortest, true, SshOutputCompression::Automatic);
            lock_mutex(&inner.state).compresses_output = enabled;
        });
    }

    /// 经通道并发执行单条包装器请求，返回已分配的请求标识与最终执行结果。
    #[allow(clippy::too_many_arguments)]
    pub async fn execute(
        &self,
        arguments: &[String],
        stdin: SshStdin,
        result_arguments: &[String],
        output_mode: OutputMode,
        stdout_limit: usize,
        stderr_limit: usize,
        sink: Option<Arc<dyn ChannelOutputSink>>,
        cancel: CancelToken,
    ) -> ChannelExecution {
        if cancel.is_cancelled() {
            return ChannelExecution {
                request_id: 0,
                result: Err(ChannelError::NotExecuted),
            };
        }

        let prepared_stdin = match prepare_channel_stdin(arguments, stdin, result_arguments).await {
            Ok(prepared) => prepared,
            Err(error) => {
                return ChannelExecution {
                    request_id: 0,
                    result: Err(error),
                };
            }
        };

        enum InlineInput {
            Plain(Vec<u8>),
            Secret(SecretBytes),
        }

        let (inline_input, stream_source) = match prepared_stdin {
            PreparedStdin::Inline(bytes) => (InlineInput::Plain(bytes), None),
            PreparedStdin::InlineSecret(secret) => (InlineInput::Secret(secret), None),
            PreparedStdin::Streamed(source) => (InlineInput::Plain(Vec::new()), Some(source)),
        };

        let stream_stdin = stream_source.is_some();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let stdin_credit = StdinCredit::new();

        let registration = {
            let mut guard = lock_mutex(&self.inner.state);

            if guard.is_closed {
                None
            } else {
                let id = ChannelInner::allocate_identifier(&mut guard);
                let compresses = guard.compresses_output;
                let flow_control_stdout =
                    (guard.capabilities & STDOUT_FLOW_CONTROL_CAPABILITY) != 0;

                guard.requests.insert(
                    id,
                    RequestEntry {
                        progress: RequestProgress::Queued,
                        events: events_tx.clone(),
                        stdin_credit: Arc::clone(&stdin_credit),
                    },
                );

                Some((id, compresses, flow_control_stdout))
            }
        };

        let Some((request_id, compresses_output, flow_control_stdout)) = registration else {
            return ChannelExecution {
                request_id: 0,
                result: Err(ChannelError::NotExecuted),
            };
        };

        // 敏感输入编码为受保护的 `SecretBytes` 帧后立即释放源缓冲，写出或放弃时再自动擦零帧缓冲。
        let exec_frame = match inline_input {
            InlineInput::Plain(bytes) => FrameBytes::Plain(encode_exec_start(
                request_id,
                arguments,
                &bytes,
                compresses_output,
                stream_stdin,
                flow_control_stdout,
            )),

            InlineInput::Secret(secret) => {
                let frame = encode_exec_start(
                    request_id,
                    arguments,
                    secret.as_slice(),
                    compresses_output,
                    stream_stdin,
                    flow_control_stdout,
                );
                drop(secret);
                FrameBytes::Secret(SecretBytes::new(frame))
            }
        };

        if self
            .inner
            .high_tx
            .send(HighPriorityWrite::ExecStart {
                id: request_id,
                frame: exec_frame,
            })
            .is_err()
        {
            let removed = lock_mutex(&self.inner.state).requests.remove(&request_id);

            if let Some(entry) = removed {
                entry.stdin_credit.close();
            }

            return ChannelExecution {
                request_id,
                result: Err(ChannelError::NotExecuted),
            };
        }

        let stdin_task = stream_source.map(|source| {
            tokio::spawn(stream_stdin_task(
                request_id,
                source,
                stdin_credit,
                self.inner.low_tx.clone(),
                events_tx,
            ))
        });

        let result = receive_request_events(
            Arc::clone(&self.inner),
            request_id,
            events_rx,
            stdin_task,
            result_arguments,
            output_mode,
            stdout_limit,
            stderr_limit,
            sink,
            flow_control_stdout,
            cancel,
        )
        .await;

        ChannelExecution { request_id, result }
    }

    /// 流式执行 `read-file` 并直接将标准输出写入本机新文件 `destination`。
    ///
    /// 任何错误、取消或非零退出时删除残留的目标文件；退出码等于 `FILE_MISSING_EXIT_CODE` 时返回 `FileMissing`。
    pub async fn stream_to_file(
        &self,
        arguments: &[String],
        destination: &Path,
        result_arguments: &[String],
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, ChannelError> {
        /// `stream_to_file` 提前释放时的局部清理守卫，负责中止取消桥接任务并删除未落盘文件。
        struct StreamToFileGuard {
            /// 监听调用方取消令牌并转发至内部合并令牌的桥接任务。
            cancel_bridge: Option<JoinHandle<()>>,

            /// 目标文件流式写入接收器。
            sink: Arc<FileStreamSink>,

            /// 析构时是否删除尚未确认成功落盘的目标文件。
            remove_file_on_drop: bool,
        }

        impl StreamToFileGuard {
            /// 在正常路径中止并等待取消桥接任务结束。
            async fn stop_bridge(&mut self) {
                if let Some(handle) = self.cancel_bridge.take() {
                    handle.abort();
                    let _ = handle.await;
                }
            }

            /// 目标文件成功落盘后解除析构删档武装。
            fn disarm_file(&mut self) {
                self.remove_file_on_drop = false;
            }
        }

        impl Drop for StreamToFileGuard {
            fn drop(&mut self) {
                if let Some(handle) = self.cancel_bridge.take() {
                    handle.abort();
                }

                if self.remove_file_on_drop {
                    self.sink.remove_file();
                }
            }
        }

        if cancel.is_cancelled() {
            return Err(ChannelError::NotExecuted);
        }

        if std::fs::symlink_metadata(destination).is_ok() {
            return Err(ChannelError::IoFailed {
                result: RemoteCommandResult::new(
                    result_arguments.to_vec(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    false,
                ),
                diagnostic: Some("destination already exists".to_owned()),
            });
        }

        let sink = Arc::new(FileStreamSink::new(destination.to_path_buf()));
        let combined_cancel = CancelToken::new();

        let bridge_cancel = combined_cancel.clone();
        let caller_cancel = cancel.clone();
        let cancel_bridge = tokio::spawn(async move {
            caller_cancel.cancelled().await;
            bridge_cancel.cancel();
        });

        sink.set_abort_token(combined_cancel.clone());

        let mut file_guard = StreamToFileGuard {
            cancel_bridge: Some(cancel_bridge),
            sink: Arc::clone(&sink),
            remove_file_on_drop: true,
        };

        let execution = self
            .execute(
                arguments,
                SshStdin::None,
                result_arguments,
                OutputMode::Streamed,
                DEFAULT_STDOUT_LIMIT,
                DEFAULT_STDERR_LIMIT,
                Some(Arc::clone(&sink) as Arc<dyn ChannelOutputSink>),
                combined_cancel,
            )
            .await;

        file_guard.stop_bridge().await;

        if let Some(io_error) = sink.take_write_error() {
            sink.remove_file();

            if cancel.is_cancelled() {
                return Err(ChannelError::Cancelled(RemoteCommandResult::new(
                    result_arguments.to_vec(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    true,
                )));
            }

            let partial = match execution.result {
                Ok(result) => result,
                Err(ChannelError::Cancelled(result))
                | Err(ChannelError::OutputLimitExceeded(result))
                | Err(ChannelError::IoFailed { result, .. }) => result,
                Err(ChannelError::NotExecuted) | Err(ChannelError::FileMissing) => {
                    RemoteCommandResult::new(
                        result_arguments.to_vec(),
                        Vec::new(),
                        Vec::new(),
                        None,
                        false,
                    )
                }
            };

            return Err(ChannelError::IoFailed {
                result: partial,
                diagnostic: Some(io_error),
            });
        }

        match execution.result {
            Ok(result) => {
                if result.exit_code() == Some(FILE_MISSING_EXIT_CODE) {
                    sink.remove_file();
                    return Err(ChannelError::FileMissing);
                }

                if result.exit_code() != Some(0) {
                    sink.remove_file();
                    return Ok(result);
                }

                if let Err(err) = sink.finalize_empty_or_flush() {
                    sink.remove_file();
                    return Err(ChannelError::IoFailed {
                        result,
                        diagnostic: Some(err),
                    });
                }

                file_guard.disarm_file();
                Ok(result)
            }

            Err(err) => {
                sink.remove_file();
                Err(err)
            }
        }
    }

    /// 通过高优先级控制队列发送 `CANCEL` 帧，等待远端确认目标操作进程组已退出。
    pub async fn cancel_remote(&self, target_req_id: u32, op_uuid: &str, grace_ms: u32) -> bool {
        let (tx, rx) = oneshot::channel();
        let bounded_grace = grace_ms.min(30_000);

        let cancel_id = {
            let mut guard = lock_mutex(&self.inner.state);

            if guard.is_closed {
                return false;
            }

            let id = ChannelInner::allocate_identifier(&mut guard);
            guard.cancellations.insert(id, tx);
            id
        };

        let frame = encode_cancel(cancel_id, target_req_id, bounded_grace, op_uuid);

        if self
            .inner
            .high_tx
            .send(HighPriorityWrite::Control(frame))
            .is_err()
        {
            let mut guard = lock_mutex(&self.inner.state);
            guard.cancellations.remove(&cancel_id);
            return false;
        }

        rx.await.unwrap_or(false)
    }

    /// 持有者主动优雅关闭通道：关闭写入端、终止并回收进程且不触发 `on_disconnect`。
    pub fn close(&self) {
        self.inner.request_terminate(true, false);
        self.inner.shutdown();
    }

    /// 主动优雅关闭通道并等待底层子进程与读写任务完全回收结束。
    pub async fn close_and_wait(&self) {
        self.close();
        self.wait_reaped().await;
    }

    /// 模拟突然断线：不发优雅关闭请求，直接强杀本地 SSH 进程树并等待断开收尾完成。
    pub async fn interrupt(&self) {
        self.inner.request_terminate(false, true);
        self.wait_reaped().await;
    }

    /// 等待进程回收任务完成最终清理与断线回调。
    async fn wait_reaped(&self) {
        let mut rx = self.inner.reaped_rx.clone();

        if *rx.borrow_and_update() {
            return;
        }

        let _ = rx.wait_for(|&done| done).await;
    }

    /// 返回当前仍登记在通道状态表中的活跃请求数量。
    #[cfg(all(test, unix))]
    pub(crate) fn active_request_count(&self) -> usize {
        lock_mutex(&self.inner.state).requests.len()
    }

    /// 返回进程回收任务是否已完整执行到终点（未因 panic 提前退出）。
    #[cfg(all(test, unix))]
    pub(crate) fn is_reaped(&self) -> bool {
        *self.inner.reaped_rx.borrow()
    }

    /// 获取写任务暂停锁，确定性地将后续 `ExecStart` 请求停留在 `Queued` 阶段。
    #[cfg(all(test, unix))]
    pub(crate) async fn pause_writer(&self) -> tokio::sync::OwnedMutexGuard<()> {
        Arc::clone(&self.inner.writer_pause).lock_owned().await
    }

    /// 返回当前尚未被请求消费端取出的标准输出积压字节数。
    #[cfg(all(test, unix))]
    pub(crate) fn stdout_backlog_bytes(&self) -> usize {
        self.inner.stdout_backlog.current.load(Ordering::Acquire)
    }

    /// 返回通道生命周期内观测到的峰值未消费标准输出积压字节数。
    #[cfg(all(test, unix))]
    pub(crate) fn peak_stdout_backlog_bytes(&self) -> usize {
        self.inner.stdout_backlog.peak.load(Ordering::Acquire)
    }

    /// 返回通道生命周期内已被请求消费端累计消费的原始标准输出字节数。
    #[cfg(all(test, unix))]
    pub(crate) fn stdout_consumed_bytes(&self) -> usize {
        self.inner.stdout_backlog.consumed.load(Ordering::Acquire)
    }

    /// 返回通道生命周期内已收到的标准输出帧总数。
    #[cfg(all(test, unix))]
    pub(crate) fn stdout_frames_received(&self) -> usize {
        self.inner.stdout_backlog.frames.load(Ordering::Acquire)
    }

    /// 确定性等待直到未消费标准输出积压字节数达到至少 `threshold`。
    #[cfg(all(test, unix))]
    pub(crate) async fn wait_for_stdout_backlog_at_least(&self, threshold: usize) {
        self.inner
            .stdout_backlog
            .wait_until(|stats| stats.current.load(Ordering::Acquire) >= threshold)
            .await;
    }

    /// 确定性等待直到消费端累计消费的原始标准输出字节数达到至少 `threshold`。
    #[cfg(all(test, unix))]
    pub(crate) async fn wait_for_stdout_consumed_at_least(&self, threshold: usize) {
        self.inner
            .stdout_backlog
            .wait_until(|stats| stats.consumed.load(Ordering::Acquire) >= threshold)
            .await;
    }

    /// 确定性等待直到已收到的标准输出帧数达到至少 `threshold`。
    #[cfg(all(test, unix))]
    pub(crate) async fn wait_for_stdout_frames_at_least(&self, threshold: usize) {
        self.inner
            .stdout_backlog
            .wait_until(|stats| stats.frames.load(Ordering::Acquire) >= threshold)
            .await;
    }
}

/// 根据远端压缩能力、实测 RTT 与策略决定是否启用输出压缩。
pub(crate) fn compresses_output(
    round_trip: Option<Duration>,
    capable: bool,
    mode: SshOutputCompression,
) -> bool {
    if !capable {
        return false;
    }

    match mode {
        SshOutputCompression::Automatic => {
            round_trip.is_some_and(|rtt| rtt >= COMPRESSION_ROUND_TRIP_THRESHOLD)
        }

        SshOutputCompression::Always => true,

        SshOutputCompression::Never => false,
    }
}

/// 预先准备好的标准输入形态：内联字节、内联敏感字节或流式数据源。
enum PreparedStdin {
    /// 随 `EXEC_START` 内联发出的字节切片。
    Inline(Vec<u8>),

    /// 随 `EXEC_START` 内联发出的敏感字节容器。
    InlineSecret(SecretBytes),

    /// 需要通过滑动窗口流式写出的数据源。
    Streamed(StreamStdinSource),
}

/// 流式标准输入的实际数据来源。
enum StreamStdinSource {
    /// 超过内联限制的内存字节数组。
    Bytes(Vec<u8>),

    /// 超过内联限制的敏感字节容器。
    SecretBytes(SecretBytes),

    /// 已打开的只读本机文件句柄。
    File(std::fs::File),
}

/// 判断请求标准输入应走内联还是流式传输，并在需要时预先打开本机输入文件。
async fn prepare_channel_stdin(
    arguments: &[String],
    stdin: SshStdin,
    result_arguments: &[String],
) -> Result<PreparedStdin, ChannelError> {
    match stdin {
        SshStdin::None => Ok(PreparedStdin::Inline(Vec::new())),

        SshStdin::Bytes(bytes) => {
            if exec_start_size(arguments, bytes.len()) <= FRAME_INLINE_REQUEST_LIMIT {
                Ok(PreparedStdin::Inline(bytes))
            } else {
                Ok(PreparedStdin::Streamed(StreamStdinSource::Bytes(bytes)))
            }
        }

        SshStdin::SecretBytes(secret) => {
            if exec_start_size(arguments, secret.len()) <= FRAME_INLINE_REQUEST_LIMIT {
                Ok(PreparedStdin::InlineSecret(secret))
            } else {
                Ok(PreparedStdin::Streamed(StreamStdinSource::SecretBytes(
                    secret,
                )))
            }
        }

        SshStdin::FilePath(path) => {
            let open_res = tokio::task::spawn_blocking(move || std::fs::File::open(&path))
                .await
                .map_err(|err| ChannelError::IoFailed {
                    result: RemoteCommandResult::new(
                        result_arguments.to_vec(),
                        Vec::new(),
                        Vec::new(),
                        None,
                        false,
                    ),
                    diagnostic: Some(format!("failed to join stdin open task: {err}")),
                })?;

            match open_res {
                Ok(file) => Ok(PreparedStdin::Streamed(StreamStdinSource::File(file))),

                Err(error) => Err(ChannelError::IoFailed {
                    result: RemoteCommandResult::new(
                        result_arguments.to_vec(),
                        Vec::new(),
                        Vec::new(),
                        None,
                        false,
                    ),
                    diagnostic: Some(format!(
                        "failed to open stdin file ({:?}): {error}",
                        error.kind()
                    )),
                }),
            }
        }
    }
}

/// 异步分块发送流式标准输入并遵循 1 MiB 滑动窗口流控。
async fn stream_stdin_task(
    request_id: u32,
    source: StreamStdinSource,
    credit: Arc<StdinCredit>,
    low_tx: mpsc::UnboundedSender<LowPriorityWrite>,
    events_tx: mpsc::UnboundedSender<ChannelEvent>,
) {
    match source {
        StreamStdinSource::Bytes(bytes) => {
            for chunk in bytes.chunks(FRAME_CHUNK_LIMIT) {
                if !credit.wait_consume(chunk.len()).await {
                    return;
                }

                if low_tx
                    .send(LowPriorityWrite::StdinData {
                        id: request_id,
                        frame: FrameBytes::Plain(encode_stdin_data(request_id, chunk)),
                    })
                    .is_err()
                {
                    return;
                }
            }
        }

        StreamStdinSource::SecretBytes(secret) => {
            for chunk in secret.as_slice().chunks(FRAME_CHUNK_LIMIT) {
                if !credit.wait_consume(chunk.len()).await {
                    return;
                }

                let frame = SecretBytes::new(encode_stdin_data(request_id, chunk));

                if low_tx
                    .send(LowPriorityWrite::StdinData {
                        id: request_id,
                        frame: FrameBytes::Secret(frame),
                    })
                    .is_err()
                {
                    return;
                }
            }
        }

        StreamStdinSource::File(mut file) => {
            use std::io::Read;

            loop {
                let read_task = tokio::task::spawn_blocking(move || {
                    let mut buffer = vec![0u8; FRAME_CHUNK_LIMIT];
                    let outcome = file.read(&mut buffer);
                    (file, buffer, outcome)
                });

                let Ok((returned_file, buffer, outcome)) = read_task.await else {
                    let _ = events_tx.send(ChannelEvent::StdinIoFailed(
                        "failed to join stdin read task".to_owned(),
                    ));
                    return;
                };

                file = returned_file;

                match outcome {
                    Ok(0) => break,

                    Ok(count) => {
                        if !credit.wait_consume(count).await {
                            return;
                        }

                        if low_tx
                            .send(LowPriorityWrite::StdinData {
                                id: request_id,
                                frame: FrameBytes::Plain(encode_stdin_data(
                                    request_id,
                                    &buffer[..count],
                                )),
                            })
                            .is_err()
                        {
                            return;
                        }
                    }

                    Err(error) => {
                        let _ = events_tx.send(ChannelEvent::StdinIoFailed(format!(
                            "failed to read stdin file ({:?}): {error}",
                            error.kind()
                        )));
                        return;
                    }
                }
            }
        }
    }

    if !credit.closed.load(Ordering::Acquire) {
        let _ = low_tx.send(LowPriorityWrite::StdinEof {
            id: request_id,
            frame: encode_stdin_eof(request_id),
        });
    }
}

/// 请求事件循环退出或被提前丢弃时排空未取出的标准输出分片，确保测试统计精确归零。
#[cfg(all(test, unix))]
struct BacklogDrainGuard {
    /// 通道积压统计器句柄。
    stats: Arc<StdoutBacklogStats>,

    /// 请求级事件接收端。
    events_rx: mpsc::UnboundedReceiver<ChannelEvent>,
}

#[cfg(all(test, unix))]
impl Drop for BacklogDrainGuard {
    fn drop(&mut self) {
        self.events_rx.close();

        while let Ok(event) = self.events_rx.try_recv() {
            match event {
                ChannelEvent::Stdout(data) | ChannelEvent::StdoutCompressed(data) => {
                    self.stats.record_sub(data.len());
                }

                _ => {}
            }
        }
    }
}

/// 单条通道请求在事件循环退出或 Future 被提前释放时的 RAII 清理守卫。
struct RequestCleanupGuard {
    /// 通道内部共享核心。
    inner: Arc<ChannelInner>,

    /// 当前请求的协议标识。
    request_id: u32,

    /// 流式标准输入写入任务句柄。
    stdin_task: Option<JoinHandle<()>>,

    /// 析构时是否仍需调用 `abort_request` 清理通道状态表。
    armed: bool,
}

impl RequestCleanupGuard {
    /// 创建处于武装状态的请求清理守卫。
    fn new(inner: Arc<ChannelInner>, request_id: u32, stdin_task: Option<JoinHandle<()>>) -> Self {
        Self {
            inner,
            request_id,
            stdin_task,
            armed: true,
        }
    }

    /// 在正常退出路径中止并等待流式输入任务结束，确保底层文件句柄立刻释放。
    async fn abort_stdin(&mut self) {
        abort_stdin_task(self.stdin_task.take()).await;
    }

    /// 解除析构时的 `abort_request` 清理。
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RequestCleanupGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.stdin_task.take() {
            handle.abort();
        }

        if self.armed {
            self.inner.abort_request(self.request_id);
        }
    }
}

/// 消费单条通道请求的事件流，执行流控、解压、限流与取消清理。
#[allow(clippy::too_many_arguments)]
async fn receive_request_events(
    inner: Arc<ChannelInner>,
    request_id: u32,
    events_rx: mpsc::UnboundedReceiver<ChannelEvent>,
    stdin_task: Option<JoinHandle<()>>,
    result_arguments: &[String],
    output_mode: OutputMode,
    stdout_limit: usize,
    stderr_limit: usize,
    sink: Option<Arc<dyn ChannelOutputSink>>,
    flow_control_stdout: bool,
    cancel: CancelToken,
) -> Result<RemoteCommandResult, ChannelError> {
    #[cfg(all(test, unix))]
    let mut backlog_guard = BacklogDrainGuard {
        stats: Arc::clone(&inner.stdout_backlog),
        events_rx,
    };

    #[cfg(all(test, unix))]
    let events_rx_ref = &mut backlog_guard.events_rx;

    #[cfg(not(all(test, unix)))]
    let mut events_rx = events_rx;

    #[cfg(not(all(test, unix)))]
    let events_rx_ref = &mut events_rx;

    // 声明在 `backlog_guard` 之后，按逆序析构确保先移除请求并发送 `ABORT` 再排空事件队列。
    let mut request_guard = RequestCleanupGuard::new(Arc::clone(&inner), request_id, stdin_task);

    receive_request_events_loop(
        inner,
        request_id,
        events_rx_ref,
        &mut request_guard,
        result_arguments,
        output_mode,
        stdout_limit,
        stderr_limit,
        sink,
        flow_control_stdout,
        cancel,
    )
    .await
}

/// 在事件循环内处理通道分片、消费后触发标准输出滑动窗口确认与退出收尾。
#[allow(clippy::too_many_arguments)]
async fn receive_request_events_loop(
    inner: Arc<ChannelInner>,
    request_id: u32,
    events_rx: &mut mpsc::UnboundedReceiver<ChannelEvent>,
    request_guard: &mut RequestCleanupGuard,
    result_arguments: &[String],
    output_mode: OutputMode,
    stdout_limit: usize,
    stderr_limit: usize,
    sink: Option<Arc<dyn ChannelOutputSink>>,
    flow_control_stdout: bool,
    cancel: CancelToken,
) -> Result<RemoteCommandResult, ChannelError> {
    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let mut termination: Option<ProcessTerminationStatus> = None;
    let mut inflater: Option<RawDeflateInflater> = None;
    let mut unacked_stdout: usize = 0;

    loop {
        let next_event = tokio::select! {
            biased;

            () = cancel.cancelled() => {
                request_guard.abort_stdin().await;
                let was_queued = inner.abort_request(request_id);
                request_guard.disarm();

                if was_queued {
                    return Err(ChannelError::NotExecuted);
                }

                let partial = RemoteCommandResult::new(
                    result_arguments.to_vec(),
                    stdout_buf,
                    stderr_buf,
                    None,
                    true,
                );
                return Err(ChannelError::Cancelled(partial));
            }

            maybe_event = events_rx.recv() => maybe_event,
        };

        let Some(event) = next_event else {
            break;
        };

        match event {
            ChannelEvent::NotExecuted => {
                request_guard.abort_stdin().await;
                request_guard.disarm();
                return Err(ChannelError::NotExecuted);
            }

            ChannelEvent::StdinIoFailed(diagnostic) => {
                request_guard.abort_stdin().await;
                let was_queued = inner.abort_request(request_id);
                request_guard.disarm();

                if was_queued {
                    return Err(ChannelError::IoFailed {
                        result: RemoteCommandResult::new(
                            result_arguments.to_vec(),
                            stdout_buf,
                            stderr_buf,
                            None,
                            false,
                        ),
                        diagnostic: Some(diagnostic),
                    });
                }

                return Err(ChannelError::IoFailed {
                    result: RemoteCommandResult::new(
                        result_arguments.to_vec(),
                        stdout_buf,
                        stderr_buf,
                        None,
                        false,
                    ),
                    diagnostic: Some(diagnostic),
                });
            }

            ChannelEvent::Stdout(data) => {
                #[cfg(all(test, unix))]
                inner.stdout_backlog.record_sub(data.len());

                if !append_output(
                    &data,
                    false,
                    output_mode,
                    stdout_limit,
                    &mut stdout_buf,
                    sink.as_deref(),
                ) {
                    request_guard.abort_stdin().await;
                    inner.abort_request(request_id);
                    request_guard.disarm();

                    return Err(output_limit_or_cancelled(
                        &cancel,
                        result_arguments,
                        stdout_buf,
                        stderr_buf,
                    ));
                }

                #[cfg(all(test, unix))]
                inner.stdout_backlog.record_consumed(data.len());

                if flow_control_stdout {
                    unacked_stdout += data.len();
                    send_stdout_ack(&inner, request_id, &mut unacked_stdout, &cancel);
                }
            }

            ChannelEvent::Stderr(data) => {
                if !append_output(
                    &data,
                    true,
                    output_mode,
                    stderr_limit,
                    &mut stderr_buf,
                    sink.as_deref(),
                ) {
                    request_guard.abort_stdin().await;
                    inner.abort_request(request_id);
                    request_guard.disarm();

                    return Err(output_limit_or_cancelled(
                        &cancel,
                        result_arguments,
                        stdout_buf,
                        stderr_buf,
                    ));
                }
            }

            ChannelEvent::StdoutCompressed(data) => {
                #[cfg(all(test, unix))]
                inner.stdout_backlog.record_sub(data.len());

                let current_inflater = inflater.get_or_insert_with(RawDeflateInflater::new);

                // 远端单块原始输出上限为 64 KiB，按 256 KiB 上限拦截恶意高压缩比数据帧。
                let Ok(plain) = current_inflater.inflate_with_limit(&data, 256 * 1024) else {
                    request_guard.abort_stdin().await;
                    let diag = inner.break_channel(request_id);
                    request_guard.disarm();
                    let _ = append_output(
                        &diag,
                        true,
                        output_mode,
                        stderr_limit,
                        &mut stderr_buf,
                        sink.as_deref(),
                    );
                    termination = Some(ProcessTerminationStatus::Exited(255));
                    break;
                };

                if !append_output(
                    &plain,
                    false,
                    output_mode,
                    stdout_limit,
                    &mut stdout_buf,
                    sink.as_deref(),
                ) {
                    request_guard.abort_stdin().await;
                    inner.abort_request(request_id);
                    request_guard.disarm();

                    return Err(output_limit_or_cancelled(
                        &cancel,
                        result_arguments,
                        stdout_buf,
                        stderr_buf,
                    ));
                }

                #[cfg(all(test, unix))]
                inner.stdout_backlog.record_consumed(plain.len());

                if flow_control_stdout {
                    // 远端按未压缩原始字节扣减信用，确认必须按解压后的原始字节数上报。
                    unacked_stdout += plain.len();
                    send_stdout_ack(&inner, request_id, &mut unacked_stdout, &cancel);
                }
            }

            ChannelEvent::Exit(code) => {
                request_guard.abort_stdin().await;
                termination = Some(ProcessTerminationStatus::Exited(code));
            }

            ChannelEvent::Disconnected(diag) => {
                request_guard.abort_stdin().await;
                let _ = append_output(
                    &diag,
                    true,
                    output_mode,
                    stderr_limit,
                    &mut stderr_buf,
                    sink.as_deref(),
                );
                termination = Some(ProcessTerminationStatus::Exited(255));
            }
        }
    }

    request_guard.abort_stdin().await;
    request_guard.disarm();

    if cancel.is_cancelled() || termination.is_none() {
        let partial = RemoteCommandResult::new(
            result_arguments.to_vec(),
            stdout_buf,
            stderr_buf,
            termination,
            true,
        );
        return Err(ChannelError::Cancelled(partial));
    }

    Ok(RemoteCommandResult::new(
        result_arguments.to_vec(),
        stdout_buf,
        stderr_buf,
        termination,
        false,
    ))
}

/// 当已消费的原始标准输出累计达到确认阈值且未取消时，经高优先级控制队列发送 `STDOUT_ACK`。
fn send_stdout_ack(
    inner: &ChannelInner,
    request_id: u32,
    unacked_stdout: &mut usize,
    cancel: &CancelToken,
) {
    if *unacked_stdout < STDOUT_ACK_THRESHOLD || cancel.is_cancelled() {
        return;
    }

    let mut remaining = std::mem::take(unacked_stdout);

    while remaining > 0 {
        let ack = remaining.min(u32::MAX as usize) as u32;
        remaining -= ack as usize;

        if inner
            .high_tx
            .send(HighPriorityWrite::Control(encode_stdout_ack(
                request_id, ack,
            )))
            .is_err()
        {
            break;
        }
    }
}

/// 立即中止并等待流式输入写入任务，确保底层文件句柄立刻释放。
async fn abort_stdin_task(task: Option<JoinHandle<()>>) {
    if let Some(handle) = task {
        handle.abort();
        let _ = handle.await;
    }
}

/// 将一段输出按收集模式写入缓冲或直接流式转发，超出上限时截断并返回 `false`。
fn append_output(
    data: &[u8],
    is_error: bool,
    output_mode: OutputMode,
    limit: usize,
    buffer: &mut Vec<u8>,
    sink: Option<&dyn ChannelOutputSink>,
) -> bool {
    if data.is_empty() {
        return true;
    }

    if !is_error && output_mode == OutputMode::Streamed {
        if let Some(sink) = sink {
            sink.on_output(data, false);
        }

        return true;
    }

    let remaining = limit.saturating_sub(buffer.len());
    let keep = data.len().min(remaining);

    if keep > 0 {
        buffer.extend_from_slice(&data[..keep]);

        if let Some(sink) = sink {
            sink.on_output(&data[..keep], is_error);
        }
    }

    data.len() <= remaining
}

/// 输出超限或同时已被取消时生成对应的错误返回值。
fn output_limit_or_cancelled(
    cancel: &CancelToken,
    arguments: &[String],
    stdout: Vec<u8>,
    stderr: Vec<u8>,
) -> ChannelError {
    let is_cancelled = cancel.is_cancelled();
    let result = RemoteCommandResult::new(arguments.to_vec(), stdout, stderr, None, is_cancelled);

    if is_cancelled {
        ChannelError::Cancelled(result)
    } else {
        ChannelError::OutputLimitExceeded(result)
    }
}

/// 独占 `ssh.stdin` 的并发写入任务：优先写完前导源码，再严格按优先级批量写出控制帧与数据帧。
async fn writer_task(
    inner: Arc<ChannelInner>,
    stdin_pipe: Option<ChildStdin>,
    initial_raw_stdin: Option<Vec<u8>>,
    mut high_rx: mpsc::UnboundedReceiver<HighPriorityWrite>,
    mut low_rx: mpsc::UnboundedReceiver<LowPriorityWrite>,
) {
    let Some(mut stdin) = stdin_pipe else {
        inner.request_terminate(false, false);
        return;
    };

    // Swift 宿主可能保留 SIGPIPE 的默认动作。只保护当前管道，让部署源码与协议帧的断管写入都返回 EPIPE。
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;

        // 写任务独占 stdin，描述符在调用期间有效。设置失败时沿用写入失败的通道回收路径。
        if unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETNOSIGPIPE, 1) } == -1 {
            inner.request_terminate(false, false);
            return;
        }
    }

    if let Some(raw_bytes) = initial_raw_stdin {
        for chunk in raw_bytes.chunks(IO_CHUNK_SIZE) {
            if stdin.write_all(chunk).await.is_err() {
                inner.request_terminate(false, false);
                return;
            }
        }

        if stdin.flush().await.is_err() {
            inner.request_terminate(false, false);
            return;
        }
    }

    let mut high_closed = false;
    let mut low_closed = false;

    loop {
        if high_closed && low_closed {
            break;
        }

        let stop_notified = inner.writer_stop.notified();
        tokio::pin!(stop_notified);

        // 先注册停止唤醒器再检查通道状态，防止终止信号在批处理写入期间丢失。
        stop_notified.as_mut().enable();

        {
            let guard = lock_mutex(&inner.state);

            if guard.is_closed || guard.terminate_requested {
                break;
            }
        }

        let first = tokio::select! {
            biased;

            () = &mut stop_notified => break,

            msg = high_rx.recv(), if !high_closed => match msg {
                Some(item) => Ok(item),
                None => {
                    high_closed = true;
                    continue;
                }
            },

            msg = low_rx.recv(), if !low_closed => match msg {
                Some(item) => Err(item),
                None => {
                    low_closed = true;
                    continue;
                }
            },
        };

        let ok = match first {
            Ok(high_item) => write_high_item(&inner, &mut stdin, high_item).await,
            Err(low_item) => write_low_item(&inner, &mut stdin, low_item).await,
        };

        if !ok {
            inner.request_terminate(false, false);
            return;
        }

        // 排空立即可读的一批帧，始终先处理高优先级控制帧再处理有限个数据帧。
        let mut low_processed = 0usize;

        loop {
            if let Ok(high_item) = high_rx.try_recv() {
                if !write_high_item(&inner, &mut stdin, high_item).await {
                    inner.request_terminate(false, false);
                    return;
                }

                continue;
            }

            if low_processed < LOW_PRIORITY_BATCH_LIMIT
                && let Ok(low_item) = low_rx.try_recv()
            {
                low_processed += 1;

                if !write_low_item(&inner, &mut stdin, low_item).await {
                    inner.request_terminate(false, false);
                    return;
                }

                continue;
            }

            break;
        }

        if stdin.flush().await.is_err() {
            inner.request_terminate(false, false);
            return;
        }
    }
}

/// 写出单个高优先级帧并按需推进 `ExecStart` 请求的 `Queued -> Writing -> Written` 状态机。
async fn write_high_item(
    inner: &Arc<ChannelInner>,
    stdin: &mut ChildStdin,
    item: HighPriorityWrite,
) -> bool {
    match item {
        HighPriorityWrite::Control(frame) => stdin.write_all(&frame).await.is_ok(),

        HighPriorityWrite::ExecStart { id, frame } => {
            // 测试持有暂停锁时停留在 `Queued` 阶段，待锁释放后再推进状态与写出帧。
            #[cfg(all(test, unix))]
            drop(inner.writer_pause.lock().await);

            let proceeds = {
                let mut guard = lock_mutex(&inner.state);

                if guard.is_closed {
                    false
                } else if let Some(entry) = guard.requests.get_mut(&id)
                    && entry.progress == RequestProgress::Queued
                {
                    entry.progress = RequestProgress::Writing;
                    true
                } else {
                    false
                }
            };

            if !proceeds {
                return true;
            }

            let write_ok = stdin.write_all(frame.as_slice()).await.is_ok();
            drop(frame);

            let finished = {
                let mut guard = lock_mutex(&inner.state);

                if !write_ok {
                    guard
                        .requests
                        .remove(&id)
                        .map(|entry| (entry, ChannelEvent::NotExecuted))
                } else if guard.is_closed {
                    let was_ready = guard.is_ready;
                    let diag = guard.diagnostic.clone();

                    guard.requests.remove(&id).map(|entry| {
                        let ev = if was_ready {
                            ChannelEvent::Disconnected(diag)
                        } else {
                            ChannelEvent::NotExecuted
                        };
                        (entry, ev)
                    })
                } else {
                    if let Some(entry) = guard.requests.get_mut(&id) {
                        entry.progress = RequestProgress::Written;
                    }

                    None
                }
            };

            if let Some((entry, event)) = finished {
                entry.stdin_credit.close();
                let _ = entry.events.send(event);
            }

            write_ok
        }
    }
}

/// 写出单个低优先级流式标准输入帧，若请求已被移除或放弃则跳过。
async fn write_low_item(
    inner: &Arc<ChannelInner>,
    stdin: &mut ChildStdin,
    item: LowPriorityWrite,
) -> bool {
    let (id, frame) = match item {
        LowPriorityWrite::StdinData { id, frame } => (id, frame),
        LowPriorityWrite::StdinEof { id, frame } => (id, FrameBytes::Plain(frame)),
    };

    let still_active = {
        let guard = lock_mutex(&inner.state);
        !guard.is_closed && guard.requests.contains_key(&id)
    };

    if !still_active {
        return true;
    }

    let ok = stdin.write_all(frame.as_slice()).await.is_ok();
    drop(frame);
    ok
}

/// 独立读取通道标准输出流：消费前导并在 `:channel` 后立即转入 v3 帧解码器。
async fn stdout_reader_task(
    inner: Arc<ChannelInner>,
    stdout_pipe: Option<impl AsyncRead + Unpin>,
    preamble: Option<Arc<PreambleCoordinator>>,
) {
    let Some(mut reader) = stdout_pipe else {
        return;
    };

    let mut buffer = vec![0u8; IO_CHUNK_SIZE];
    let mut splitter = preamble.as_ref().map(|_| HealthSplitter::new());
    let mut preamble_passed = preamble.is_none();
    let mut decoder = FrameDecoder::new();

    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => {
                if !preamble_passed
                    && let (Some(preamble_ref), Some(splitter_ref)) = (&preamble, &mut splitter)
                {
                    let tail = splitter_ref.finish();
                    let _ = preamble_ref.record_bytes(&tail, false);
                }

                break;
            }

            Ok(count) => {
                let chunk = &buffer[..count];

                let channel_bytes = if !preamble_passed {
                    let (Some(preamble_ref), Some(splitter_ref)) = (&preamble, &mut splitter)
                    else {
                        break;
                    };

                    let scan = splitter_ref.receive(chunk);

                    if preamble_ref.record_bytes(&scan.released, false).is_err() {
                        inner.request_terminate(false, false);
                        break;
                    }

                    if splitter_ref.is_malformed() {
                        preamble_ref.finish_with_status(
                            Some(ProcessTerminationStatus::Exited(0)),
                            false,
                            None,
                        );
                        inner.request_terminate(false, false);
                        break;
                    }

                    let Some(passed) = scan.channel else {
                        continue;
                    };

                    preamble_passed = true;

                    if preamble_ref.mark_stream_passed() {
                        inner.arm_readiness_timeout();
                    }

                    passed
                } else {
                    chunk.to_vec()
                };

                if channel_bytes.is_empty() {
                    continue;
                }

                let Ok(events) = decoder.decode(&channel_bytes) else {
                    inner.request_terminate(false, false);
                    break;
                };

                for event in events {
                    if !inner.deliver_frame_event(event) {
                        inner.request_terminate(false, false);
                        return;
                    }
                }
            }

            Err(error) => {
                if !preamble_passed && let Some(preamble_ref) = &preamble {
                    preamble_ref.finish_with_status(
                        None,
                        false,
                        Some(format!(
                            "stdout pipe read failed ({:?}): {error}",
                            error.kind()
                        )),
                    );
                }

                inner.request_terminate(false, false);
                break;
            }
        }
    }
}

/// 独立读取通道标准错误流：消费前导并在 `:channel` 后保留最多 64 KiB 通道诊断。
async fn stderr_reader_task(
    inner: Arc<ChannelInner>,
    stderr_pipe: Option<impl AsyncRead + Unpin>,
    preamble: Option<Arc<PreambleCoordinator>>,
) {
    let Some(mut reader) = stderr_pipe else {
        return;
    };

    let mut buffer = vec![0u8; IO_CHUNK_SIZE];
    let mut splitter = preamble.as_ref().map(|_| HealthSplitter::new());
    let mut preamble_passed = preamble.is_none();

    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => {
                if !preamble_passed
                    && let (Some(preamble_ref), Some(splitter_ref)) = (&preamble, &mut splitter)
                {
                    let tail = splitter_ref.finish();
                    let _ = preamble_ref.record_bytes(&tail, true);
                }

                break;
            }

            Ok(count) => {
                let chunk = &buffer[..count];

                if !preamble_passed {
                    let (Some(preamble_ref), Some(splitter_ref)) = (&preamble, &mut splitter)
                    else {
                        break;
                    };

                    let scan = splitter_ref.receive(chunk);

                    if preamble_ref.record_bytes(&scan.released, true).is_err() {
                        inner.request_terminate(false, false);
                        break;
                    }

                    if splitter_ref.is_malformed() {
                        preamble_ref.finish_with_status(
                            Some(ProcessTerminationStatus::Exited(0)),
                            false,
                            None,
                        );
                        inner.request_terminate(false, false);
                        break;
                    }

                    let Some(passed) = scan.channel else {
                        continue;
                    };

                    preamble_passed = true;

                    if preamble_ref.mark_stream_passed() {
                        inner.arm_readiness_timeout();
                    }

                    inner.append_diagnostic(&passed);
                } else {
                    inner.append_diagnostic(chunk);
                }
            }

            Err(error) => {
                if !preamble_passed && let Some(preamble_ref) = &preamble {
                    preamble_ref.finish_with_status(
                        None,
                        false,
                        Some(format!(
                            "stderr pipe read failed ({:?}): {error}",
                            error.kind()
                        )),
                    );
                }

                inner.request_terminate(false, false);
                break;
            }
        }
    }
}

/// 等待或终止子进程树、回收读写任务并在最后统一关闭通道。
async fn process_reaper_task(
    inner: Arc<ChannelInner>,
    mut child: Child,
    mut platform_handle: PlatformProcessHandle,
    writer_handle: JoinHandle<()>,
    stdout_handle: JoinHandle<()>,
    stderr_handle: JoinHandle<()>,
    reaped_tx: watch::Sender<bool>,
) {
    let mut child_status: Option<std::io::Result<std::process::ExitStatus>> = None;
    let mut terminated = false;

    tokio::select! {
        biased;

        status = child.wait() => {
            child_status = Some(status);
        }

        () = inner.terminate_notify.notified() => {
            terminated = true;
        }
    }

    // 主动关闭或强杀先唤醒了 `writer_task` 关管，子进程可能抢在 `terminate_notify` 前退出；
    // 此时仍须按主动终止语义回收同组后代、采用短排空超时并标记前导已取消。
    let (explicit_terminate, grace) = {
        let guard = lock_mutex(&inner.state);
        let grace = if guard.force_kill {
            Duration::ZERO
        } else {
            inner.cancellation_grace
        };
        (guard.by_owner || guard.force_kill, grace)
    };

    if explicit_terminate {
        terminated = true;
    }

    if terminated {
        let pending_child = if child_status.is_none() {
            Some(&mut child)
        } else {
            None
        };

        platform_handle.terminate_tree(pending_child, grace).await;
    } else {
        platform_handle.disarm();
    }

    let drain_timeout = if terminated {
        REAP_DRAIN_TIMEOUT
    } else {
        NORMAL_DRAIN_TIMEOUT
    };

    drain_task_handles(Some(stdout_handle), Some(stderr_handle), drain_timeout).await;

    if let Some(preamble) = &inner.preamble {
        let by_owner = lock_mutex(&inner.state).by_owner;

        let (termination, io_diag) = match child_status {
            Some(Ok(status)) => (Some(platform_proc::termination_status(status)), None),
            Some(Err(err)) => (None, Some(format!("failed to wait ssh: {err}"))),
            None => (None, None),
        };

        preamble.finish_with_status(termination, terminated && by_owner, io_diag);
    }

    inner.shutdown();
    drain_task_handles(Some(writer_handle), None, REAP_DRAIN_TIMEOUT).await;
    inner.finish_aborted_writing_requests();
    let _ = reaped_tx.send(true);
}

/// 并发排空最多两个后台 I/O 任务，超时后仅中止并回收尚未完成的任务。
///
/// 任一 `JoinHandle` 完成后立即置为 `None`，防止超时分支重复 poll 已完成句柄触发 Tokio panic。
pub(super) async fn drain_task_handles(
    mut first_handle: Option<JoinHandle<()>>,
    mut second_handle: Option<JoinHandle<()>>,
    drain_timeout: Duration,
) {
    let drain_tasks = async {
        let wait_first = async {
            if let Some(handle) = first_handle.as_mut() {
                let _ = handle.await;
                first_handle = None;
            }
        };

        let wait_second = async {
            if let Some(handle) = second_handle.as_mut() {
                let _ = handle.await;
                second_handle = None;
            }
        };

        tokio::join!(wait_first, wait_second);
    };

    if timeout(drain_timeout, drain_tasks).await.is_err() {
        // 先并发发出中止信号，再等待仍未结束的任务退出，避免串行等待放大回收耗时。
        if let Some(handle) = first_handle.as_ref() {
            handle.abort();
        }

        if let Some(handle) = second_handle.as_ref() {
            handle.abort();
        }

        let wait_first = async {
            if let Some(handle) = first_handle {
                let _ = handle.await;
            }
        };

        let wait_second = async {
            if let Some(handle) = second_handle {
                let _ = handle.await;
            }
        };

        tokio::join!(wait_first, wait_second);
    }
}

/// 平台进程生命周期守卫封装，复用 `crate::process::{unix, windows}` 隔离并清理整棵进程树。
enum PlatformProcessHandle {
    /// 类 Unix 进程组 ID 与守卫。
    #[cfg(unix)]
    Unix {
        /// 会话领头进程组 ID。
        pid: libc::pid_t,

        /// 析构兜底强杀守卫。
        guard: platform_proc::ProcessGroupGuard,
    },

    /// Windows Job Object 封装。
    #[cfg(windows)]
    Windows {
        /// 绑定至子进程的 Job Object。
        job: Option<platform_proc::JobObject>,
    },
}

impl PlatformProcessHandle {
    /// 在子进程启动后立即绑定进程树隔离上下文。
    fn attach(child: &Child) -> Self {
        #[cfg(unix)]
        {
            let pid = child
                .id()
                .and_then(|raw| libc::pid_t::try_from(raw).ok())
                .unwrap_or(0);

            Self::Unix {
                pid,
                guard: platform_proc::ProcessGroupGuard::new(pid),
            }
        }

        #[cfg(windows)]
        {
            let job = platform_proc::JobObject::create();

            if let Some(job_ref) = &job {
                job_ref.assign(child);
            }

            Self::Windows { job }
        }
    }

    /// 终止完整子进程树并解除兜底守卫。
    async fn terminate_tree(&mut self, child: Option<&mut Child>, grace: Duration) {
        #[cfg(unix)]
        {
            let Self::Unix { pid, guard } = self;
            platform_proc::terminate_process_tree(child, *pid, grace).await;
            guard.disarm();
        }

        #[cfg(windows)]
        {
            let Self::Windows { job } = self;
            platform_proc::terminate_process_tree(child, job.as_ref(), grace).await;
        }
    }

    /// 进程已自然退出时解除兜底强杀。
    fn disarm(&mut self) {
        #[cfg(unix)]
        {
            let Self::Unix { guard, .. } = self;
            guard.disarm();
        }
    }
}

/// 构造隔离环境与进程组的 `tokio::process::Command`。
fn build_ssh_command(
    executable: &str,
    arguments: &[String],
    environment: &ProcessEnvironment,
) -> Command {
    let resolved = resolve_ssh_executable(executable, environment);
    let mut command = Command::new(resolved);

    command.args(arguments);

    if !environment.inherit_current {
        command.env_clear();
    }

    for entry in &environment.overrides {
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

    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command.kill_on_drop(false);

    platform_proc::configure_command(&mut command);

    command
}

/// 按目标平台与有效 `PATH` / `PATHEXT` 解析 `ssh` 可执行文件路径。
fn resolve_ssh_executable(executable: &str, environment: &ProcessEnvironment) -> PathBuf {
    #[cfg(unix)]
    if executable.contains('/') {
        return PathBuf::from(executable);
    }

    let platform = current_platform();
    let effective_path = effective_env_value(environment, "PATH", platform);
    let effective_pathext = effective_env_value(environment, "PATHEXT", platform);

    resolve_executable(
        executable,
        effective_path.as_deref(),
        effective_pathext.as_deref(),
    )
    .unwrap_or_else(|| PathBuf::from(executable))
}

/// 流式下载目标文件写入器，仅在收到首个有效分片或成功收尾时创建目标文件。
struct FileStreamSink {
    /// 目标本地文件路径。
    destination: PathBuf,

    /// 写入互斥状态（文件句柄与错误记录）。
    state: Mutex<FileStreamState>,

    /// 发生磁盘写错误时用于中止通道请求的取消令牌。
    abort_token: Mutex<Option<CancelToken>>,
}

/// 流式下载写入器内部状态。
struct FileStreamState {
    /// 懒惰打开的目标文件句柄。
    file: Option<std::fs::File>,

    /// 目标文件是否由本次流式下载独占新建，防止出错或取消时误删已有文件。
    created_file: bool,

    /// 首次发生的本地磁盘写入错误描述。
    write_error: Option<String>,
}

impl FileStreamSink {
    /// 为指定本地目标路径创建流式写入接收器。
    fn new(destination: PathBuf) -> Self {
        Self {
            destination,
            state: Mutex::new(FileStreamState {
                file: None,
                created_file: false,
                write_error: None,
            }),
            abort_token: Mutex::new(None),
        }
    }

    /// 注入磁盘写失败时用于提前中止命令的取消令牌。
    fn set_abort_token(&self, token: CancelToken) {
        *lock_mutex(&self.abort_token) = Some(token);
    }

    /// 取出磁盘写入期间发生的错误信息。
    fn take_write_error(&self) -> Option<String> {
        lock_mutex(&self.state).write_error.take()
    }

    /// 确保零字节文件也能以独占新建方式创建并把缓冲刷新到磁盘。
    fn finalize_empty_or_flush(&self) -> Result<(), String> {
        use std::io::Write;

        let mut guard = lock_mutex(&self.state);

        if let Some(error) = &guard.write_error {
            return Err(error.clone());
        }

        if guard.file.is_none() {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.destination)
                .map_err(|err| format!("failed to create destination file: {err}"))?;
            guard.file = Some(file);
            guard.created_file = true;
        }

        if let Some(file) = guard.file.as_mut() {
            file.flush()
                .map_err(|err| format!("failed to flush destination file: {err}"))?;
        }

        Ok(())
    }

    /// 关闭文件句柄，并仅在本次调用新建了目标文件时删除半截残留文件。
    fn remove_file(&self) {
        let should_remove = {
            let mut guard = lock_mutex(&self.state);
            guard.file.take();
            let created = guard.created_file;
            guard.created_file = false;
            created
        };

        if should_remove {
            let _ = std::fs::remove_file(&self.destination);
        }
    }
}

impl ChannelOutputSink for FileStreamSink {
    fn on_output(&self, data: &[u8], is_error: bool) {
        use std::io::Write;

        if is_error || data.is_empty() {
            return;
        }

        let failed = {
            let mut guard = lock_mutex(&self.state);

            if guard.write_error.is_some() {
                return;
            }

            if guard.file.is_none() {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&self.destination)
                {
                    Ok(file) => {
                        guard.file = Some(file);
                        guard.created_file = true;
                    }

                    Err(err) => {
                        guard.write_error =
                            Some(format!("failed to create destination file: {err}"));
                    }
                }
            }

            if guard.write_error.is_none()
                && let Some(file) = guard.file.as_mut()
                && let Err(err) = file.write_all(data)
            {
                guard.write_error = Some(format!("failed to write destination file: {err}"));
                true
            } else {
                guard.write_error.is_some()
            }
        };

        if failed && let Some(token) = lock_mutex(&self.abort_token).as_ref() {
            token.cancel();
        }
    }
}

/// 统一恢复中毒互斥锁，保证异步清理路径不会二次崩溃。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod secret_stdin_tests {
    use super::*;
    use crate::runtime::runtime;

    #[test]
    fn ssh_stdin_secret_bytes_redacts_debug_and_routes_inline_or_streamed() {
        let small = SecretBytes::from_string("remote-passphrase".to_owned());
        let stdin = SshStdin::SecretBytes(small.clone());
        let debug_text = format!("{stdin:?}");

        assert_eq!(debug_text, "SecretBytes([REDACTED])");
        assert!(!debug_text.contains("remote-passphrase"));

        let args = vec!["import-gpg-key".to_owned()];

        let inline_prepared = runtime()
            .block_on(prepare_channel_stdin(&args, stdin, &args))
            .expect("inline secret stdin should prepare");

        match inline_prepared {
            PreparedStdin::InlineSecret(secret) => {
                assert_eq!(secret.as_slice(), small.as_slice());
            }

            _ => panic!("expected InlineSecret for small payload"),
        }

        let oversized = SecretBytes::new(vec![0x5A; FRAME_INLINE_REQUEST_LIMIT + 128]);
        let streamed_prepared = runtime()
            .block_on(prepare_channel_stdin(
                &args,
                SshStdin::SecretBytes(oversized),
                &args,
            ))
            .expect("streamed secret stdin should prepare");

        match streamed_prepared {
            PreparedStdin::Streamed(StreamStdinSource::SecretBytes(secret)) => {
                assert_eq!(secret.len(), FRAME_INLINE_REQUEST_LIMIT + 128);
            }

            _ => panic!("expected Streamed(SecretBytes) for oversized payload"),
        }
    }
}
