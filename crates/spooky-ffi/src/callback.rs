//! 跨平台本地回调中继与命令转义辅助的 UniFFI 导出层。

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spooky_core::callback::protocol::{
    quote_git_shell_command_current, quote_git_shell_path_current,
};
use spooky_core::callback::{
    CallbackError, CallbackHandler, CallbackKind, CallbackRequest, TcpCallbackRelay,
};
use tokio::sync::oneshot;

/// Git 与 SSH 交互回调类别的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiCallbackKind {
    /// Git HTTPS / HTTP 凭据提示（`GIT_ASKPASS`）。
    Askpass,

    /// SSH 口令或密钥短语提示（`SSH_ASKPASS`）。
    SshAskpass,

    /// 提交信息或变基脚本编辑器（`GIT_EDITOR`）。
    Editor,

    /// GPG / SSH 提交与标签签名口令提示。
    Signing,

    /// Git 凭据助手协议请求（`git-credential`）。
    Credential,
}

impl From<CallbackKind> for FfiCallbackKind {
    fn from(kind: CallbackKind) -> Self {
        match kind {
            CallbackKind::Askpass => Self::Askpass,
            CallbackKind::SshAskpass => Self::SshAskpass,
            CallbackKind::Editor => Self::Editor,
            CallbackKind::Signing => Self::Signing,
            CallbackKind::Credential => Self::Credential,
        }
    }
}

/// 经过核心中继校验后转发给宿主界面的回调请求 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCallbackRequest {
    /// 当前会话关联的主机别名或本地标识。
    pub host: String,

    /// 当前请求的唯一标识。
    pub id: String,

    /// 发起当前回调的 Git 操作标识。
    pub operation: String,

    /// 解析后的回调类别。
    pub kind: FfiCallbackKind,

    /// 展示给用户的提示文字。
    pub prompt: String,

    /// 可选的初始文本内容（主要用于 `Editor` 类别）。
    pub content: Option<String>,

    /// 所属操作是否允许弹出交互界面询问用户。
    pub is_interactive: bool,
}

impl From<CallbackRequest> for FfiCallbackRequest {
    fn from(request: CallbackRequest) -> Self {
        Self {
            host: request.host,
            id: request.id,
            operation: request.operation,
            kind: request.kind.into(),
            prompt: request.prompt,
            content: request.content,
            is_interactive: request.is_interactive,
        }
    }
}

/// 回调中继初始化或传输过程中发生错误的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiCallbackError {
    /// 系统安全随机源生成会话令牌失败。
    TokenGenerationFailed {
        /// 底层失败原因描述。
        reason: String,
    },

    /// 绑定本地回环监听端口或配置套接字失败。
    BindFailed {
        /// 底层失败原因描述。
        reason: String,
    },

    /// 回调通道读写过程中发生底层 I/O 错误。
    IoFailed {
        /// 底层失败原因描述。
        reason: String,
    },
}

impl fmt::Display for FfiCallbackError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TokenGenerationFailed { reason } => {
                write!(
                    formatter,
                    "failed to generate callback session token: {reason}"
                )
            }

            Self::BindFailed { reason } => {
                write!(
                    formatter,
                    "failed to bind callback relay listener: {reason}"
                )
            }

            Self::IoFailed { reason } => {
                write!(formatter, "callback relay I/O failed: {reason}")
            }
        }
    }
}

impl std::error::Error for FfiCallbackError {}

impl From<CallbackError> for FfiCallbackError {
    fn from(error: CallbackError) -> Self {
        match error {
            CallbackError::TokenGenerationFailed(reason) => Self::TokenGenerationFailed { reason },
            CallbackError::BindFailed(reason) => Self::BindFailed { reason },
            CallbackError::IoFailed(reason) => Self::IoFailed { reason },
        }
    }
}

/// 用于从宿主层异步回传单次回调应答的幂等响应器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiCallbackResponder {
    /// 一次性应答发送端；取走后置为 `None` 以保证幂等。
    sender: Mutex<Option<oneshot::Sender<Option<String>>>>,
}

#[uniffi::export]
impl FfiCallbackResponder {
    /// 回传用户或凭据存储的应答；`None` 表示取消或拒绝。
    pub fn respond(&self, value: Option<String>) {
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();

        if let Some(tx) = sender {
            let _ = tx.send(value);
        }
    }
}

/// 宿主侧实现的回调处理接口，通过响应器异步回传结果并响应取消通知。
#[uniffi::export(callback_interface)]
pub trait FfiCallbackHandler: Send + Sync {
    /// 接收一次已通过安全校验的回调请求，并在完成后调用 `responder.respond(...)`。
    fn handle(&self, request: FfiCallbackRequest, responder: Arc<FfiCallbackResponder>);

    /// 在请求超时、操作注销或中继关闭时通知宿主层取消对应请求。
    fn cancel(&self, request_id: String);
}

/// 基于本地回环 TCP 的跨平台回调中继 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiCallbackRelay {
    /// 底层回环 TCP 回调中继实例。
    inner: TcpCallbackRelay,
}

#[uniffi::export]
impl FfiCallbackRelay {
    /// 使用默认请求超时时间启动回环 TCP 回调中继。
    #[uniffi::constructor]
    pub fn start(
        host: String,
        handler: Box<dyn FfiCallbackHandler>,
    ) -> Result<Arc<Self>, FfiCallbackError> {
        let adapter = Arc::new(FfiCallbackHandlerAdapter::new(handler));
        let inner = TcpCallbackRelay::start(host, adapter)?;

        Ok(Arc::new(Self { inner }))
    }

    /// 使用指定的请求超时毫秒数（下限 1 ms）启动回环 TCP 回调中继。
    #[uniffi::constructor]
    pub fn start_with_timeout(
        host: String,
        timeout_ms: u64,
        handler: Box<dyn FfiCallbackHandler>,
    ) -> Result<Arc<Self>, FfiCallbackError> {
        let adapter = Arc::new(FfiCallbackHandlerAdapter::new(handler));
        let timeout = Duration::from_millis(timeout_ms.max(1));
        let inner = TcpCallbackRelay::start_with_timeout(host, timeout, adapter)?;

        Ok(Arc::new(Self { inner }))
    }

    /// 返回当前中继监听的本地回环端口号。
    pub fn port(&self) -> u16 {
        self.inner.port()
    }

    /// 返回当前会话使用的 64 字符十六进制认证令牌。
    pub fn token(&self) -> String {
        self.inner.token().to_owned()
    }

    /// 登记一个正在执行的操作及其交互权限。
    pub fn register(&self, operation: String, allows_interaction: bool) {
        self.inner.register(operation, allows_interaction);
    }

    /// 注销已结束的操作并取消关联的在途请求。
    pub fn unregister(&self, operation: String) {
        self.inner.unregister(&operation);
    }

    /// 读取指定操作当前累积的敏感口令字节列表快照。
    pub fn sensitive_values(&self, operation: String) -> Vec<Vec<u8>> {
        self.inner.sensitive_values(&operation)
    }

    /// 停止中继服务并通知所有在途请求退出。
    pub fn stop(&self) {
        self.inner.stop();
    }
}

/// 按当前编译平台规则将本地回调路径转义为适用于 Git 内部 shell 的参数形式。
#[uniffi::export]
pub fn quote_local_callback_path(path: String) -> String {
    quote_git_shell_path_current(&path)
}

/// 按当前编译平台规则将本地回调程序与固定参数拼装为适用于 Git 内部 shell 的完整命令串。
#[uniffi::export]
pub fn quote_local_callback_command(executable: String, arguments: Vec<String>) -> String {
    let arg_refs: Vec<&str> = arguments.iter().map(String::as_str).collect();
    quote_git_shell_command_current(&executable, &arg_refs)
}

/// 将 `FfiCallbackHandler` 回调接口适配为 `spooky_core::callback::CallbackHandler`。
pub(crate) struct FfiCallbackHandlerAdapter {
    /// 宿主侧提供的回调处理器实现。
    inner: Box<dyn FfiCallbackHandler>,
}

impl FfiCallbackHandlerAdapter {
    /// 使用宿主侧回调处理器构造内部适配器实例。
    pub(crate) fn new(inner: Box<dyn FfiCallbackHandler>) -> Self {
        Self { inner }
    }
}

impl CallbackHandler for FfiCallbackHandlerAdapter {
    fn handle(
        &self,
        request: CallbackRequest,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
        let (tx, rx) = oneshot::channel();
        let responder = Arc::new(FfiCallbackResponder {
            sender: Mutex::new(Some(tx)),
        });

        self.inner.handle(request.into(), responder);

        Box::pin(async move { rx.await.ok().flatten() })
    }

    fn cancel(&self, request_id: &str) {
        self.inner.cancel(request_id.to_owned());
    }
}
