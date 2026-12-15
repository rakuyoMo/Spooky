//! 跨平台本地回调中继模块，为 Git 与 SSH 交互请求提供安全验证、脱敏与回环传输。

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

pub mod core;
pub mod protocol;
pub mod tcp;

#[cfg(test)]
mod tests;

pub use core::*;
pub use protocol::*;
pub use tcp::*;

/// 单条回调请求或响应 JSON 报文的最大字节数（8 MiB）。
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// 同一回环 TCP 中继同时允许的最大客户端连接数。
pub const MAX_CONCURRENT_CLIENTS: usize = 32;

/// 单个会话最多追踪的一次性请求标识数量上限。
pub const MAX_TRACKED_REQUEST_IDS: usize = 100_000;

/// 单次回调请求等待上层应答的默认超时时间。
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// 生成会话令牌时使用的随机字节长度（256 位）。
pub const SESSION_TOKEN_BYTES: usize = 32;

/// Git 与 SSH 子进程通过中继发起的交互回调类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackKind {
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

impl CallbackKind {
    /// 返回与线缆协议 `kind` 字段一致的静态字符串表示。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Askpass => "askpass",
            Self::SshAskpass => "ssh-askpass",
            Self::Editor => "editor",
            Self::Signing => "signing",
            Self::Credential => "credential",
        }
    }

    /// 从线缆协议的 `kind` 字符串解析回调类别，未知值返回 `None`。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "askpass" => Some(Self::Askpass),
            "ssh-askpass" => Some(Self::SshAskpass),
            "editor" => Some(Self::Editor),
            "signing" => Some(Self::Signing),
            "credential" => Some(Self::Credential),
            _ => None,
        }
    }
}

/// 经过核心中继校验后转发给上层界面的回调请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallbackRequest {
    /// 当前会话关联的主机别名或本地标识。
    pub host: String,

    /// 当前请求的唯一标识。
    pub id: String,

    /// 发起当前回调的 Git 操作标识。
    pub operation: String,

    /// 解析后的回调类别。
    pub kind: CallbackKind,

    /// 展示给用户的提示文字。
    pub prompt: String,

    /// 可选的初始文本内容（主要用于 `Editor` 类别）。
    pub content: Option<String>,

    /// 所属操作是否允许弹出交互界面询问用户。
    pub is_interactive: bool,
}

/// 上层宿主实现的异步回调应答处理接口。
pub trait CallbackHandler: Send + Sync {
    /// 异步处理一次已通过安全校验的回调请求；返回 `None` 表示取消或拒绝。
    fn handle(
        &self,
        request: CallbackRequest,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>;

    /// 在请求超时、操作注销或中继关闭时通知上层中止对应请求。
    fn cancel(&self, _request_id: &str) {}
}

/// 回调中继初始化或网络传输过程中产生的错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallbackError {
    /// 系统安全随机源生成会话令牌失败。
    TokenGenerationFailed(String),

    /// 绑定本地回环监听端口或配置非阻塞套接字失败。
    BindFailed(String),

    /// 回调通道读写过程中发生底层 I/O 错误。
    IoFailed(String),
}

impl fmt::Display for CallbackError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TokenGenerationFailed(reason) => {
                write!(
                    formatter,
                    "failed to generate callback session token: {reason}"
                )
            }

            Self::BindFailed(reason) => {
                write!(
                    formatter,
                    "failed to bind callback relay listener: {reason}"
                )
            }

            Self::IoFailed(reason) => {
                write!(formatter, "callback relay I/O failed: {reason}")
            }
        }
    }
}

impl std::error::Error for CallbackError {}
