//! 自定义工具栏脚本专用的本地回环 TCP 回调服务端，负责 256 位令牌鉴权、防重放与有序同步交付。

use std::collections::HashSet;
use std::fmt::Write as _;
use std::net::{Ipv4Addr, TcpListener as StdTcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use spooky_core::callback::constant_time_eq;
use spooky_core::foundation::random_bytes;
use spooky_core::platform::ScriptCallbackCommand;
use spooky_core::platform::script_runner::ScriptCommandSink;
use spooky_core::runtime::CancelToken;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

/// 单条工具栏回调 JSON 报文最大字节数（8 MiB）。
pub(crate) const MAX_TOOLBAR_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// 单个一次性防重放请求标识允许的最大字节长度，防止恶意超长 `id` 放大防重放集合堆内存。
pub(crate) const MAX_REQUEST_ID_BYTES: usize = 128;

/// 会话令牌随机字节数（256 位）。
const SESSION_TOKEN_BYTES: usize = 32;

/// 同一工具栏回调服务端允许的最大并发活跃客户端处理数；超出时异步排队等待而非丢弃连接。
pub(crate) const MAX_CONCURRENT_CLIENTS: usize = 32;

/// 优雅关闭时单次从内核已握手队列吸收的在途连接上限。
const MAX_SHUTDOWN_DRAIN_ACCEPTS: usize = 256;

/// 单次脚本运行期间防重放追踪的一次性请求标识上限。
const MAX_TRACKED_REQUEST_IDS: usize = 100_000;

/// 读取单行请求时的分片缓冲大小（4 KiB）。
const READ_CHUNK_BYTES: usize = 4096;

/// 单条客户端连接读取与处理超时上限。
const REQUEST_IO_TIMEOUT: Duration = Duration::from_secs(30);

/// 回写单行 JSON 应答的最大宽限时长。
const WRITE_GRACE_TIMEOUT: Duration = Duration::from_secs(5);

/// 发出写半边 FIN 后等待对端关闭并排空残余输入的最大宽限时长，防止 BSD / macOS 发出 TCP RST。
const DRAIN_GRACE_TIMEOUT: Duration = Duration::from_millis(500);

/// 脚本正常结束后等待已接受连接完成交付与应答的最大宽限时长。
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// 客户端经回环 TCP 发来的工具栏回调请求信封。
#[derive(Debug, Deserialize)]
struct ToolbarWireRequest {
    /// 256 位十六进制随机会话令牌。
    token: String,

    /// 用于防重放校验的一次性请求标识。
    id: String,

    /// 工具栏回调指令载荷。
    payload: ScriptCallbackCommand,
}

/// 服务端返回给 `spooky` 命令的单行 JSON 应答信封。
#[derive(Debug, Serialize)]
struct ToolbarWireResponse {
    /// 请求是否已通过鉴权并同步交付给宿主。
    accepted: bool,
}

impl ToolbarWireResponse {
    /// 构造表示已接收并交付完成的应答。
    const fn accepted() -> Self {
        Self { accepted: true }
    }

    /// 构造表示校验失败或已关闭拒绝的应答。
    const fn rejected() -> Self {
        Self { accepted: false }
    }
}

/// 服务端受锁保护的防重放与生命周期状态。
struct ToolbarRelayState {
    /// 服务端是否已关闭拒绝新请求。
    closed: bool,

    /// 已接受过的一次性请求标识集合。
    used_request_ids: HashSet<String>,
}

/// 无传输层依赖的工具栏回调校验与有序交付核心。
pub(crate) struct ToolbarCallbackCore {
    /// 256 位随机生成的 64 字符小写十六进制令牌。
    token: String,

    /// 宿主提供的同步指令接收闭包。
    on_command: ScriptCommandSink,

    /// 受短临界区互斥锁保护的关闭标记与防重放集合。
    state: Mutex<ToolbarRelayState>,

    /// 异步交付互斥锁，确保多连接并发时先排队再复检 `closed`、不阻塞 Tokio 线程且不与 `close()` 死锁。
    delivery_lock: AsyncMutex<()>,
}

impl ToolbarCallbackCore {
    /// 生成 256 位随机会话令牌并构造工具栏回调核心。
    pub(crate) fn new(on_command: ScriptCommandSink) -> Result<Self, String> {
        let token_bytes = random_bytes(SESSION_TOKEN_BYTES)
            .map_err(|_| "system random source unavailable".to_owned())?;

        let mut token = String::with_capacity(token_bytes.len() * 2);

        for byte in token_bytes {
            let _ = write!(token, "{byte:02x}");
        }

        Ok(Self {
            token,
            on_command,
            state: Mutex::new(ToolbarRelayState {
                closed: false,
                used_request_ids: HashSet::new(),
            }),
            delivery_lock: AsyncMutex::new(()),
        })
    }

    /// 返回当前会话使用的 64 字符十六进制认证令牌。
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    /// 标记核心关闭并清空已追踪的请求标识（仅锁定短临界区 `state`，绝不竞争 `delivery_lock`）。
    pub(crate) fn close(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        guard.closed = true;
        guard.used_request_ids.clear();
    }

    /// 校验单行 JSON 报文并按串行交付锁有序调用宿主回调；若等待或阻塞回调期间收到强制关闭则返回 `None`。
    async fn handle_raw_request(
        &self,
        payload: &[u8],
        force_shutdown: &CancelToken,
    ) -> Option<ToolbarWireResponse> {
        if payload.len() > MAX_TOOLBAR_MESSAGE_BYTES {
            return Some(ToolbarWireResponse::rejected());
        }

        let Ok(wire) = serde_json::from_slice::<ToolbarWireRequest>(payload) else {
            return Some(ToolbarWireResponse::rejected());
        };

        if !constant_time_eq(self.token.as_bytes(), wire.token.as_bytes()) {
            return Some(ToolbarWireResponse::rejected());
        }

        if wire.id.is_empty()
            || wire.id.len() > MAX_REQUEST_ID_BYTES
            || !is_valid_command(&wire.payload)
        {
            return Some(ToolbarWireResponse::rejected());
        }

        // 先异步获取交付锁（可随时被 `force_shutdown` 中断），再在持锁状态下复检 `closed` 与防重放，
        // 杜绝前一个回调触发取消 / 关闭后排队中的并发请求产生幽灵回调。
        let _delivery_guard = tokio::select! {
            biased;

            () = force_shutdown.cancelled() => return None,

            guard = self.delivery_lock.lock() => guard,
        };

        let authorized = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            let can_accept = !guard.closed
                && !guard.used_request_ids.contains(&wire.id)
                && guard.used_request_ids.len() < MAX_TRACKED_REQUEST_IDS;

            if can_accept {
                guard.used_request_ids.insert(wire.id);
                true
            } else {
                false
            }
        };

        if !authorized {
            return Some(ToolbarWireResponse::rejected());
        }

        // 在专用阻塞线程池中执行宿主回调（如模态 `dialog`），避免占用 Tokio 异步 I/O 工作线程，
        // 同时配合 `force_shutdown` 允许脚本取消时立即释放连接等待。
        let on_command = Arc::clone(&self.on_command);
        let command = wire.payload;

        let delivery_task = tokio::task::spawn_blocking(move || {
            (on_command)(command);
        });

        tokio::select! {
            biased;

            () = force_shutdown.cancelled() => return None,

            join_result = delivery_task => {
                if join_result.is_err() {
                    return Some(ToolbarWireResponse::rejected());
                }
            }
        }

        Some(ToolbarWireResponse::accepted())
    }
}

/// 从单条 TCP 连接读取请求行后的结果分类。
enum ReadLineOutcome {
    /// 成功读到不含尾部 `\n` 的单行报文。
    Line(Vec<u8>),

    /// 遇到 EOF、超时、超长或 I/O 错误，按拒绝应答处理。
    Rejected,

    /// 收到强制关闭信号，直接终止连接处理。
    Shutdown,
}

/// 绑定在 `127.0.0.1:0` 的工具栏脚本回调服务端，随脚本生命周期启停并排空在途请求。
pub(crate) struct ToolbarCallbackServer {
    /// 回调校验与交付核心。
    core: Arc<ToolbarCallbackCore>,

    /// 实际绑定的本地回环端口。
    port: u16,

    /// 停止接受新连接的协作取消令牌（已接受及内核就绪连接继续完成交付）。
    accept_shutdown: CancelToken,

    /// 强制中断在途连接读写的协作取消令牌（用于取消或优雅排空超时兜底）。
    force_shutdown: CancelToken,

    /// 后台接受与排空循环的任务句柄。
    loop_handle: Option<JoinHandle<()>>,

    /// 测试专用状态观测通道：记录监听套接字是否已关闭，便于零 `sleep` 确定性验证优雅排空时序。
    #[cfg(test)]
    listener_closed_rx: tokio::sync::watch::Receiver<bool>,

    /// 测试专用状态观测通道：记录已被接受并派发的连接累计数量，便于零 `sleep` 确定性验证静默连接中止。
    #[cfg(test)]
    accepted_count_rx: tokio::sync::watch::Receiver<usize>,
}

impl ToolbarCallbackServer {
    /// 启动本地回环 TCP 工具栏回调服务端。
    pub(crate) fn start(on_command: ScriptCommandSink) -> Result<Self, String> {
        let core = Arc::new(ToolbarCallbackCore::new(on_command)?);

        let std_listener = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|err| format!("failed to bind toolbar callback listener: {err}"))?;

        std_listener
            .set_nonblocking(true)
            .map_err(|err| format!("failed to configure toolbar callback listener: {err}"))?;

        let port = std_listener
            .local_addr()
            .map_err(|err| format!("failed to query toolbar callback port: {err}"))?
            .port();

        let accept_shutdown = CancelToken::new();
        let force_shutdown = CancelToken::new();

        // 优先复用当前调用方的 Tokio 运行时，避免在独立测试运行时下脱离上下文；无当前运行时则回退共享运行时。
        let runtime_handle = tokio::runtime::Handle::try_current()
            .unwrap_or_else(|_| spooky_core::runtime::runtime().handle().clone());

        let _runtime_guard = runtime_handle.enter();

        let listener = TcpListener::from_std(std_listener)
            .map_err(|err| format!("failed to adopt toolbar callback listener: {err}"))?;

        let loop_core = Arc::clone(&core);
        let loop_accept = accept_shutdown.clone();
        let loop_force = force_shutdown.clone();

        #[cfg(test)]
        let (listener_closed_tx, listener_closed_rx) = tokio::sync::watch::channel(false);

        #[cfg(test)]
        let (accepted_count_tx, accepted_count_rx) = tokio::sync::watch::channel(0usize);

        let loop_handle = runtime_handle.spawn(async move {
            run_accept_loop(
                listener,
                loop_core,
                loop_accept,
                loop_force,
                #[cfg(test)]
                listener_closed_tx,
                #[cfg(test)]
                accepted_count_tx,
            )
            .await;
        });

        Ok(Self {
            core,
            port,
            accept_shutdown,
            force_shutdown,
            loop_handle: Some(loop_handle),
            #[cfg(test)]
            listener_closed_rx,
            #[cfg(test)]
            accepted_count_rx,
        })
    }

    /// 返回当前服务端监听的本地回环端口号。
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// 返回当前会话使用的 64 字符十六进制认证令牌。
    pub(crate) fn token(&self) -> &str {
        self.core.token()
    }

    /// 显式标记回调核心关闭（拒绝后续及排队中的回调），主要用于测试验证关闭竞态。
    #[cfg(test)]
    pub(crate) fn close_core(&self) {
        self.core.close();
    }

    /// 返回监听套接字关闭状态观测端，仅用于测试确定性同步。
    #[cfg(test)]
    pub(crate) fn listener_closed_watcher(&self) -> tokio::sync::watch::Receiver<bool> {
        self.listener_closed_rx.clone()
    }

    /// 返回已接受连接计数观测端，仅用于测试确定性同步。
    #[cfg(test)]
    pub(crate) fn accepted_count_watcher(&self) -> tokio::sync::watch::Receiver<usize> {
        self.accepted_count_rx.clone()
    }

    /// 优雅关闭监听：接收内核队列中已握手的连接后释放监听套接字，等待所有在途连接完成交付。
    pub(crate) async fn finish_gracefully(mut self) {
        self.accept_shutdown.cancel();

        if let Some(mut handle) = self.loop_handle.take() {
            let drained = tokio::select! {
                biased;

                _ = &mut handle => true,

                () = tokio::time::sleep(GRACEFUL_SHUTDOWN_TIMEOUT) => false,
            };

            if !drained {
                self.core.close();
                self.force_shutdown.cancel();
                let _ = handle.await;
            }
        }

        self.core.close();
        self.force_shutdown.cancel();
    }

    /// 立即中止监听与所有在途连接并等待后台任务退出（用于取消或启动失败路径）。
    pub(crate) async fn abort_and_join(mut self) {
        self.core.close();
        self.accept_shutdown.cancel();
        self.force_shutdown.cancel();

        if let Some(handle) = self.loop_handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for ToolbarCallbackServer {
    fn drop(&mut self) {
        self.core.close();
        self.accept_shutdown.cancel();
        self.force_shutdown.cancel();
    }
}

/// 将任意异步双工流派发至在途任务集合，先异步等待并发信号量许可（响应 `force_shutdown`）再处理请求。
pub(crate) fn spawn_client_stream<S>(
    stream: S,
    semaphore: &Arc<Semaphore>,
    core: &Arc<ToolbarCallbackCore>,
    force_shutdown: &CancelToken,
    in_flight: &mut JoinSet<()>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let client_semaphore = Arc::clone(semaphore);
    let client_core = Arc::clone(core);
    let client_force = force_shutdown.clone();

    in_flight.spawn(async move {
        handle_client_with_permit(stream, client_semaphore, client_core, client_force).await;
    });
}

/// 持续接受本地回环客户端连接，停止接受前先非阻塞接收内核已完成握手的连接，再等待所有在途连接排空。
async fn run_accept_loop(
    listener: TcpListener,
    core: Arc<ToolbarCallbackCore>,
    accept_shutdown: CancelToken,
    force_shutdown: CancelToken,
    #[cfg(test)] listener_closed_tx: tokio::sync::watch::Sender<bool>,
    #[cfg(test)] accepted_count_tx: tokio::sync::watch::Sender<usize>,
) {
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CLIENTS));
    let mut in_flight = JoinSet::new();

    loop {
        tokio::select! {
            biased;

            () = accept_shutdown.cancelled() => {
                break;
            }

            Some(_) = in_flight.join_next(), if !in_flight.is_empty() => {}

            accept_result = listener.accept() => {
                let Ok((stream, peer_addr)) = accept_result else {
                    continue;
                };

                if spawn_loopback_client(
                    stream,
                    peer_addr,
                    &semaphore,
                    &core,
                    &force_shutdown,
                    &mut in_flight,
                ) {
                    #[cfg(test)]
                    accepted_count_tx.send_modify(|count| *count += 1);
                }
            }
        }
    }

    // 优雅关闭时转为底层非阻塞 `std::net::TcpListener` 直接调用系统 `accept`，
    // 绕过 Tokio / Mio 尚未刷新的就绪缓存，确保内核队列中已完成握手的连接全部进入排空集合而不发 RST。
    if force_shutdown.is_cancelled() {
        drop(listener);
    } else if let Ok(std_listener) = listener.into_std() {
        let _ = std_listener.set_nonblocking(true);

        for _ in 0..MAX_SHUTDOWN_DRAIN_ACCEPTS {
            match std_listener.accept() {
                Ok((std_stream, peer_addr)) => {
                    if std_stream.set_nonblocking(true).is_err() {
                        continue;
                    }

                    let Ok(stream) = TcpStream::from_std(std_stream) else {
                        continue;
                    };

                    if spawn_loopback_client(
                        stream,
                        peer_addr,
                        &semaphore,
                        &core,
                        &force_shutdown,
                        &mut in_flight,
                    ) {
                        #[cfg(test)]
                        accepted_count_tx.send_modify(|count| *count += 1);
                    }
                }

                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,

                Err(_) => break,
            }
        }
    }

    #[cfg(test)]
    let _ = listener_closed_tx.send(true);

    while in_flight.join_next().await.is_some() {}
}

/// 校验回环地址后将单条客户端连接派发至在途任务集合，并发满载时异步排队等待信号量许可。
fn spawn_loopback_client(
    stream: TcpStream,
    peer_addr: std::net::SocketAddr,
    semaphore: &Arc<Semaphore>,
    core: &Arc<ToolbarCallbackCore>,
    force_shutdown: &CancelToken,
    in_flight: &mut JoinSet<()>,
) -> bool {
    if !peer_addr.ip().is_loopback() {
        drop(stream);
        return false;
    }

    spawn_client_stream(stream, semaphore, core, force_shutdown, in_flight);
    true
}

/// 在信号量队列中异步等待并发许可（可被 `force_shutdown` 立即唤醒中止），获取许可后处理单条客户端连接。
async fn handle_client_with_permit<S>(
    stream: S,
    semaphore: Arc<Semaphore>,
    core: Arc<ToolbarCallbackCore>,
    force_shutdown: CancelToken,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let permit = tokio::select! {
        biased;

        () = force_shutdown.cancelled() => return,

        acquired = semaphore.acquire_owned() => match acquired {
            Ok(permit) => permit,
            Err(_) => return,
        },
    };

    let _permit = permit;
    handle_client_connection(stream, core, force_shutdown).await;
}

/// 处理单条客户端连接：有界读取单行 JSON 请求、串行交付宿主并带写宽限回写应答。
async fn handle_client_connection<S>(
    mut stream: S,
    core: Arc<ToolbarCallbackCore>,
    force_shutdown: CancelToken,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let deadline = Instant::now() + REQUEST_IO_TIMEOUT;

    let response = match read_request_line(&mut stream, &force_shutdown, deadline).await {
        ReadLineOutcome::Line(line) => {
            let Some(resp) = core.handle_raw_request(&line, &force_shutdown).await else {
                return;
            };

            resp
        }

        ReadLineOutcome::Rejected => ToolbarWireResponse::rejected(),

        ReadLineOutcome::Shutdown => return,
    };

    write_response_with_grace(&mut stream, &force_shutdown, &response).await;
}

/// 在截止时间与 8 MiB 上限约束下读取以 `\n` 结尾的单行请求报文。
async fn read_request_line<S>(
    stream: &mut S,
    force_shutdown: &CancelToken,
    deadline: Instant,
) -> ReadLineOutcome
where
    S: AsyncRead + Unpin,
{
    let mut line = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];

    loop {
        tokio::select! {
            biased;

            () = force_shutdown.cancelled() => {
                return ReadLineOutcome::Shutdown;
            }

            () = tokio::time::sleep_until(deadline) => {
                return ReadLineOutcome::Rejected;
            }

            read_result = stream.read(&mut chunk) => {
                let bytes_read = match read_result {
                    Ok(0) | Err(_) => return ReadLineOutcome::Rejected,
                    Ok(count) => count,
                };

                let slice = &chunk[..bytes_read];

                if let Some(newline_pos) = slice.iter().position(|&byte| byte == b'\n') {
                    if line.len() + newline_pos > MAX_TOOLBAR_MESSAGE_BYTES {
                        return ReadLineOutcome::Rejected;
                    }

                    line.extend_from_slice(&slice[..newline_pos]);
                    return ReadLineOutcome::Line(line);
                }

                if line.len() + bytes_read > MAX_TOOLBAR_MESSAGE_BYTES {
                    return ReadLineOutcome::Rejected;
                }

                line.extend_from_slice(slice);
            }
        }
    }
}

/// 写出单行 JSON 应答与换行符，发出写半边 FIN 后做有界排空再关闭连接。
async fn write_response_with_grace<S>(
    stream: &mut S,
    force_shutdown: &CancelToken,
    response: &ToolbarWireResponse,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let Ok(mut encoded) = serde_json::to_vec(response) else {
        return;
    };

    encoded.push(b'\n');

    let grace_deadline = Instant::now() + WRITE_GRACE_TIMEOUT;

    let write_future = async {
        if stream.write_all(&encoded).await.is_err() {
            return false;
        }

        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
        true
    };

    let wrote_response = tokio::select! {
        biased;

        () = force_shutdown.cancelled() => false,

        () = tokio::time::sleep_until(grace_deadline) => false,

        completed = write_future => completed,
    };

    if !wrote_response {
        return;
    }

    // 发出写半边 FIN 后短时有界排空残余输入字节，避免 BSD / macOS 直接 close 时向对端发送 RST。
    let drain_deadline = Instant::now() + DRAIN_GRACE_TIMEOUT;
    let mut discard = [0u8; READ_CHUNK_BYTES];
    let mut drained = 0usize;

    while drained < MAX_TOOLBAR_MESSAGE_BYTES {
        tokio::select! {
            biased;

            () = force_shutdown.cancelled() => break,

            () = tokio::time::sleep_until(drain_deadline) => break,

            read_result = stream.read(&mut discard) => match read_result {
                Ok(0) | Err(_) => break,

                Ok(count) => {
                    drained = drained.saturating_add(count);
                }
            },
        }
    }
}

/// 校验反序列化后的 `ScriptCallbackCommand` 满足领域不变式（通知与对话框标题非空）。
fn is_valid_command(command: &ScriptCallbackCommand) -> bool {
    match command {
        ScriptCallbackCommand::Notify { title, .. }
        | ScriptCallbackCommand::Dialog { title, .. } => !title.is_empty(),

        ScriptCallbackCommand::DiffView { .. } | ScriptCallbackCommand::Sidebar { .. } => true,
    }
}
