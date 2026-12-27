//! 基于本地回环 TCP 的回调中继传输层实现。

use std::net::{Ipv4Addr, TcpListener as StdTcpListener};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::time::Instant;

use super::core::CallbackCore;
use super::protocol::WireResponse;
use super::{CallbackError, CallbackHandler, MAX_CONCURRENT_CLIENTS, MAX_MESSAGE_BYTES};

/// 读取请求单行时的分片缓冲区大小（4 KiB）。
const READ_CHUNK_BYTES: usize = 4096;

/// 向客户端回写应答时的最大宽限时长。
const WRITE_GRACE_TIMEOUT: Duration = Duration::from_secs(5);

/// 发出写半边 FIN 后等待对端读完关闭并排空残余输入字节的最大宽限时长。
const DRAIN_GRACE_TIMEOUT: Duration = Duration::from_millis(500);

/// 从单条 TCP 连接读取请求行后的状态分类。
enum ReadLineOutcome {
    /// 成功读到不含尾部换行符的单行报文。
    Line(Vec<u8>),

    /// 遇到 EOF、超时、报文超长或读取错误，需要按拒绝应答处理。
    Rejected,

    /// 在读取过程中收到中继全局关闭信号，应直接退出。
    Shutdown,
}

/// 监听本地 `127.0.0.1` 随机端口并将单行 JSON 请求路由至 `CallbackCore` 的传输封装。
pub struct TcpCallbackRelay {
    /// 与传输层解耦的回调中继核心实例。
    core: Arc<CallbackCore>,

    /// 实际绑定成功的本地回环监听端口。
    port: u16,
}

impl TcpCallbackRelay {
    /// 使用默认请求超时时间启动回环 TCP 回调中继。
    pub fn start(host: String, handler: Arc<dyn CallbackHandler>) -> Result<Self, CallbackError> {
        let core = Arc::new(CallbackCore::new(host, handler)?);
        Self::start_with_core(core)
    }

    /// 使用指定请求超时时间启动回环 TCP 回调中继。
    pub fn start_with_timeout(
        host: String,
        timeout: Duration,
        handler: Arc<dyn CallbackHandler>,
    ) -> Result<Self, CallbackError> {
        let core = Arc::new(CallbackCore::with_timeout(host, timeout, handler)?);
        Self::start_with_core(core)
    }

    /// 基于已有 `CallbackCore` 绑定 `127.0.0.1:0` 并启动后台接受循环。
    pub fn start_with_core(core: Arc<CallbackCore>) -> Result<Self, CallbackError> {
        let std_listener = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|err| CallbackError::BindFailed(err.to_string()))?;

        std_listener
            .set_nonblocking(true)
            .map_err(|err| CallbackError::BindFailed(err.to_string()))?;

        let port = std_listener
            .local_addr()
            .map_err(|err| CallbackError::BindFailed(err.to_string()))?
            .port();

        // 在进入共享运行时上下文后转换异步监听套接字并派生接受循环。
        let _runtime_guard = crate::runtime::runtime().enter();

        let listener = TcpListener::from_std(std_listener)
            .map_err(|err| CallbackError::BindFailed(err.to_string()))?;

        let loop_core = Arc::clone(&core);

        crate::runtime::spawn(async move {
            run_accept_loop(listener, loop_core).await;
        });

        Ok(Self { core, port })
    }

    /// 返回当前中继监听的本地回环端口号。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 返回当前会话使用的 64 字符十六进制认证令牌。
    pub fn token(&self) -> &str {
        self.core.token()
    }

    /// 返回底层解耦的回调中继核心引用。
    pub fn core(&self) -> &Arc<CallbackCore> {
        &self.core
    }

    /// 委托登记一个正在执行的操作及其交互权限。
    pub fn register(&self, operation: impl Into<String>, allows_interaction: bool) {
        self.core.register(operation, allows_interaction);
    }

    /// 委托注销已结束的操作并取消关联在途请求。
    pub fn unregister(&self, operation: &str) {
        self.core.unregister(operation);
    }

    /// 委托读取指定操作已累积的敏感口令字节快照。
    pub fn sensitive_values(&self, operation: &str) -> Vec<Vec<u8>> {
        self.core.sensitive_values(operation)
    }

    /// 停止中继服务，关闭核心状态并通知接受循环与在途连接退出。
    pub fn stop(&self) {
        self.core.close();
    }
}

impl Drop for TcpCallbackRelay {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 持续接受来自本地回环地址的客户端连接，并按信号量限制最大并发数。
async fn run_accept_loop(listener: TcpListener, core: Arc<CallbackCore>) {
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CLIENTS));
    let shutdown = core.shutdown_token();

    loop {
        tokio::select! {
            biased;

            () = shutdown.cancelled() => {
                break;
            }

            accept_result = listener.accept() => {
                let (stream, peer_addr) = match accept_result {
                    Ok(accepted) => accepted,
                    Err(_) => continue,
                };

                if !peer_addr.ip().is_loopback() {
                    drop(stream);
                    continue;
                }

                let Ok(permit) = Arc::clone(&semaphore).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };

                let client_core = Arc::clone(&core);

                crate::runtime::spawn(async move {
                    let _permit = permit;
                    handle_client_connection(stream, client_core).await;
                });
            }
        }
    }
}

/// 处理单条客户端连接：有界读取单行请求、委托核心应答并带写宽限回写结果。
async fn handle_client_connection(mut stream: TcpStream, core: Arc<CallbackCore>) {
    let deadline = Instant::now() + core.timeout();

    let response = match read_request_line(&mut stream, &core, deadline).await {
        ReadLineOutcome::Line(line) => core.handle_raw_request_until(&line, deadline).await,
        ReadLineOutcome::Rejected => WireResponse::rejected(),
        ReadLineOutcome::Shutdown => return,
    };

    write_response_with_grace(&mut stream, &core, &response).await;
}

/// 在截止时间与报文上限约束下读取单行请求，遇 `\n` 停止且不包含尾部 `\n`。
async fn read_request_line(
    stream: &mut TcpStream,
    core: &CallbackCore,
    deadline: Instant,
) -> ReadLineOutcome {
    let shutdown = core.shutdown_token();
    let mut line = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];

    loop {
        tokio::select! {
            biased;

            () = shutdown.cancelled() => {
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
                    if line.len() + newline_pos > MAX_MESSAGE_BYTES {
                        return ReadLineOutcome::Rejected;
                    }

                    line.extend_from_slice(&slice[..newline_pos]);
                    return ReadLineOutcome::Line(line);
                }

                if line.len() + bytes_read > MAX_MESSAGE_BYTES {
                    return ReadLineOutcome::Rejected;
                }

                line.extend_from_slice(slice);
            }
        }
    }
}

/// 以不超过 5 秒写宽限写出 JSON 应答与换行符，发出写半边 FIN 后执行有界排空再关闭连接。
async fn write_response_with_grace(
    stream: &mut TcpStream,
    core: &CallbackCore,
    response: &WireResponse,
) {
    let Ok(mut encoded) = serde_json::to_vec(response) else {
        return;
    };

    encoded.push(b'\n');

    let shutdown = core.shutdown_token();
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

        () = shutdown.cancelled() => false,

        () = tokio::time::sleep_until(grace_deadline) => false,

        completed = write_future => completed,
    };

    if !wrote_response {
        return;
    }

    // 在 BSD / macOS 上，若接收缓冲区仍有未读残余字节即 close(fd) 会发送 TCP RST 冲毁对端尚未读出的应答；
    // 因此在已发写半边 FIN 后做短时有界排空，等待对端读完关闭或达到上限。
    let drain_deadline = Instant::now() + DRAIN_GRACE_TIMEOUT;
    let mut discard = [0u8; READ_CHUNK_BYTES];
    let mut drained = 0usize;

    while drained < MAX_MESSAGE_BYTES {
        tokio::select! {
            biased;

            () = shutdown.cancelled() => break,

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
