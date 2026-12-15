//! 与传输层解耦的回调中继核心状态机，负责令牌鉴权、防重放、敏感值脱敏与请求调度。

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::foundation::crypto::random_bytes;
use crate::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic,
};
use crate::runtime::CancelToken;

use super::protocol::{WireRequest, WireResponse};
use super::{
    CallbackError, CallbackHandler, CallbackKind, CallbackRequest, DEFAULT_REQUEST_TIMEOUT,
    MAX_MESSAGE_BYTES, MAX_TRACKED_REQUEST_IDS, SESSION_TOKEN_BYTES,
};

/// 回调日志使用的固定诊断类别名称。
const DIAGNOSTIC_CATEGORY: &str = "CallbackRelay";

/// 脱敏替换后写入输出流的固定占位字节串。
const REDACTED_MARKER: &[u8] = b"[REDACTED]";

/// 单个在途 Git 操作在回调核心中的登记状态。
struct OperationEntry {
    /// 该操作是否允许向用户展示交互界面。
    allows_interaction: bool,

    /// 绑定当前操作生命周期的协作取消令牌。
    cancel: CancelToken,

    /// 该操作期间经回调交付的敏感口令字节列表。
    secrets: Vec<Vec<u8>>,
}

/// 受互斥锁保护的回调核心可变状态。
struct CallbackState {
    /// 中继是否已被显式关闭。
    closed: bool,

    /// 当前已登记且仍活跃的操作映射表。
    operations: HashMap<String, OperationEntry>,

    /// 已使用过的一次性请求标识集合，用于防重放拦截。
    used_request_ids: HashSet<String>,
}

/// 请求进入鉴权与准入检查后的分流结果。
enum AuthorizeOutcome {
    /// 心跳请求校验通过，直接返回空成功应答。
    HeartbeatAccepted,

    /// 交互回调请求校验通过，携带操作上下文继续调度。
    Callback {
        /// 已解析的回调类别。
        kind: CallbackKind,

        /// 所属操作的协作取消令牌。
        op_cancel: CancelToken,

        /// 所属操作是否允许交互。
        is_interactive: bool,
    },

    /// 请求未通过鉴权或状态检查，应当拒绝。
    Rejected,
}

/// 常量时间比较两段非空字节切片，避免令牌长度或内容通过时序侧信道泄露。
pub fn constant_time_eq(expected: &[u8], candidate: &[u8]) -> bool {
    if expected.is_empty() || expected.len() != candidate.len() {
        return false;
    }

    let mut diff = 0u8;

    for (&lhs, &rhs) in expected.iter().zip(candidate.iter()) {
        diff |= lhs ^ rhs;
    }

    std::hint::black_box(diff) == 0
}

/// 根据回调类别与提示文本，从上层应答中提取需要脱敏的敏感口令字节。
pub fn extract_secret(kind: CallbackKind, prompt: &str, response: &str) -> Option<Vec<u8>> {
    if response.is_empty() {
        return None;
    }

    match kind {
        CallbackKind::Editor => None,

        // Git 凭据助手输出按行组织，只遮蔽非空的 password= 字段值，保留 username= 等非敏感行。
        CallbackKind::Credential => response
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .find_map(|line| line.strip_prefix("password="))
            .filter(|password| !password.is_empty())
            .map(|password| password.as_bytes().to_vec()),

        // askpass / ssh-askpass / signing 若提示以 username 开头则视为用户名，不纳入脱敏集合。
        CallbackKind::Askpass | CallbackKind::SshAskpass | CallbackKind::Signing => {
            if prompt.to_ascii_lowercase().starts_with("username") {
                return None;
            }

            Some(response.as_bytes().to_vec())
        }
    }
}

/// 将字节切片中出现的所有非空敏感值按字节长度降序替换为 `b"[REDACTED]"`。
pub fn redact_bytes(input: &[u8], secrets: &[Vec<u8>]) -> Vec<u8> {
    if input.is_empty() {
        return Vec::new();
    }

    let mut sorted: Vec<&[u8]> = secrets
        .iter()
        .map(Vec::as_slice)
        .filter(|secret| !secret.is_empty())
        .collect();

    if sorted.is_empty() {
        return input.to_vec();
    }

    // 优先匹配更长的口令，防止较短子串提前截断长口令导致尾段泄露。
    sorted.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    sorted.dedup();

    let mut output = Vec::with_capacity(input.len());
    let mut index = 0usize;

    while index < input.len() {
        let matched = sorted
            .iter()
            .copied()
            .find(|secret| input[index..].starts_with(secret));

        if let Some(secret) = matched {
            output.extend_from_slice(REDACTED_MARKER);
            index += secret.len();
            continue;
        }

        output.push(input[index]);
        index += 1;
    }

    output
}

/// 无传输层依赖的回调中继核心，既可由回环 TCP 监听驱动，也可直接接入 SSH 复用通道。
pub struct CallbackCore {
    /// 当前会话关联的主机别名或本地标识。
    host: String,

    /// 256 位随机生成的 64 字符小写十六进制会话令牌。
    token: String,

    /// 单次回调请求默认等待上限。
    timeout: Duration,

    /// 上层实现的异步回调处理器。
    handler: Arc<dyn CallbackHandler>,

    /// 全局关闭协作取消令牌。
    shutdown: CancelToken,

    /// 受锁保护的操作登记表、敏感值缓存与防重放集合。
    state: Mutex<CallbackState>,
}

impl CallbackCore {
    /// 使用默认请求超时时间创建新的回调核心实例。
    pub fn new(host: String, handler: Arc<dyn CallbackHandler>) -> Result<Self, CallbackError> {
        Self::with_timeout(host, DEFAULT_REQUEST_TIMEOUT, handler)
    }

    /// 使用指定请求超时时间创建新的回调核心实例，零超时会被钳位为至少 1 毫秒。
    pub fn with_timeout(
        host: String,
        timeout: Duration,
        handler: Arc<dyn CallbackHandler>,
    ) -> Result<Self, CallbackError> {
        let token_bytes = random_bytes(SESSION_TOKEN_BYTES).map_err(|_| {
            CallbackError::TokenGenerationFailed("system random source unavailable".to_owned())
        })?;

        let mut token = String::with_capacity(token_bytes.len() * 2);

        for byte in token_bytes {
            let _ = write!(token, "{byte:02x}");
        }

        let effective_timeout = if timeout.is_zero() {
            Duration::from_millis(1)
        } else {
            timeout
        };

        Ok(Self {
            host,
            token,
            timeout: effective_timeout,
            handler,
            shutdown: CancelToken::new(),
            state: Mutex::new(CallbackState {
                closed: false,
                operations: HashMap::new(),
                used_request_ids: HashSet::new(),
            }),
        })
    }

    /// 返回当前会话使用的 64 字符十六进制认证令牌。
    pub fn token(&self) -> &str {
        &self.token
    }

    /// 返回当前会话关联的主机别名或本地标识。
    pub fn host(&self) -> &str {
        &self.host
    }

    /// 返回当前中继配置的单次请求超时时长。
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// 返回在全局关闭时触发的协作取消令牌克隆。
    pub fn shutdown_token(&self) -> CancelToken {
        self.shutdown.clone()
    }

    /// 判断当前回调核心是否已关闭。
    pub fn is_closed(&self) -> bool {
        self.lock_state().closed
    }

    /// 登记一个正在执行的操作；若同名操作已存在则先取消旧令牌再重置状态。
    pub fn register(&self, operation: impl Into<String>, allows_interaction: bool) {
        let operation = operation.into();

        let previous = {
            let mut guard = self.lock_state();

            if guard.closed {
                return;
            }

            let entry = OperationEntry {
                allows_interaction,
                cancel: CancelToken::new(),
                secrets: Vec::new(),
            };

            guard.operations.insert(operation, entry)
        };

        if let Some(mut old_entry) = previous {
            old_entry.secrets.clear();
            old_entry.cancel.cancel();
        }
    }

    /// 注销已结束的操作，立即清空其敏感口令并取消所有关联的在途请求。
    pub fn unregister(&self, operation: &str) {
        let removed = {
            let mut guard = self.lock_state();
            guard.operations.remove(operation)
        };

        if let Some(mut entry) = removed {
            entry.secrets.clear();
            entry.cancel.cancel();
        }
    }

    /// 读取指定操作当前累积的敏感口令字节列表快照。
    pub fn sensitive_values(&self, operation: &str) -> Vec<Vec<u8>> {
        let guard = self.lock_state();

        guard
            .operations
            .get(operation)
            .map(|entry| entry.secrets.clone())
            .unwrap_or_default()
    }

    /// 使用指定操作已记录的敏感口令对输出字节切片执行脱敏替换。
    pub fn redact_output(&self, operation: &str, data: &[u8]) -> Vec<u8> {
        let secrets = self.sensitive_values(operation);
        redact_bytes(data, &secrets)
    }

    /// 关闭回调核心，清空所有已登记操作与敏感值并唤醒全局取消令牌。
    pub fn close(&self) {
        let drained = {
            let mut guard = self.lock_state();
            guard.closed = true;
            guard.used_request_ids.clear();
            std::mem::take(&mut guard.operations)
        };

        for (_, mut entry) in drained {
            entry.secrets.clear();
            entry.cancel.cancel();
        }

        self.shutdown.cancel();
    }

    /// 使用实例配置的默认超时时间处理单条原始 JSON 请求报文。
    pub async fn handle_raw_request(&self, payload: &[u8]) -> WireResponse {
        let deadline = tokio::time::Instant::now() + self.timeout;
        self.handle_raw_request_until(payload, deadline).await
    }

    /// 在指定截止时间前完成单条原始 JSON 请求报文的校验、调度与应答。
    pub async fn handle_raw_request_until(
        &self,
        payload: &[u8],
        deadline: tokio::time::Instant,
    ) -> WireResponse {
        if payload.len() > MAX_MESSAGE_BYTES {
            return WireResponse::rejected();
        }

        let Ok(wire) = serde_json::from_slice::<WireRequest>(payload) else {
            return WireResponse::rejected();
        };

        if !constant_time_eq(self.token.as_bytes(), wire.token.as_bytes()) {
            return WireResponse::rejected();
        }

        if wire.id.is_empty() {
            return WireResponse::rejected();
        }

        let (kind, op_cancel, is_interactive) = match self.authorize_request(&wire) {
            AuthorizeOutcome::HeartbeatAccepted => return WireResponse::accepted(String::new()),

            AuthorizeOutcome::Rejected => return WireResponse::rejected(),

            AuthorizeOutcome::Callback {
                kind,
                op_cancel,
                is_interactive,
            } => (kind, op_cancel, is_interactive),
        };

        emit_kind_diagnostic("收到回调请求", kind);

        let prompt = wire.prompt.unwrap_or_default();
        let prompt_for_secret = prompt.clone();
        let operation = wire.operation;

        let request = CallbackRequest {
            host: self.host.clone(),
            id: wire.id,
            operation: operation.clone(),
            kind,
            prompt,
            content: wire.content,
            is_interactive,
        };

        let response = self
            .await_handler_response(request, &op_cancel, deadline)
            .await;

        self.finalize_response(&operation, kind, &prompt_for_secret, &op_cancel, response)
    }

    /// 加锁访问内部状态，若锁曾因外部 panic 中毒则恢复内部数据以保证清理路径可执行。
    fn lock_state(&self) -> std::sync::MutexGuard<'_, CallbackState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 校验会话活跃状态、防重放标识、回调类别与操作登记状态。
    fn authorize_request(&self, wire: &WireRequest) -> AuthorizeOutcome {
        if wire.kind == "heartbeat" {
            let guard = self.lock_state();

            let valid = !guard.closed
                && !guard.used_request_ids.contains(&wire.id)
                && guard.used_request_ids.len() < MAX_TRACKED_REQUEST_IDS;

            drop(guard);

            if !valid {
                emit_error_diagnostic("拒绝回调请求：心跳请求重复或会话已关闭");
                return AuthorizeOutcome::Rejected;
            }

            return AuthorizeOutcome::HeartbeatAccepted;
        }

        let Some(kind) = CallbackKind::parse(&wire.kind) else {
            emit_error_diagnostic("拒绝回调请求：未知的请求类型");
            return AuthorizeOutcome::Rejected;
        };

        let mut guard = self.lock_state();

        let can_accept = !guard.closed
            && !guard.used_request_ids.contains(&wire.id)
            && guard.used_request_ids.len() < MAX_TRACKED_REQUEST_IDS;

        if !can_accept {
            drop(guard);
            emit_error_diagnostic("拒绝回调请求：请求重复、数量超限或会话已关闭");
            return AuthorizeOutcome::Rejected;
        }

        let Some(entry) = guard.operations.get(&wire.operation) else {
            drop(guard);
            emit_error_diagnostic("拒绝回调请求：所属操作未登记");
            return AuthorizeOutcome::Rejected;
        };

        let op_cancel = entry.cancel.clone();
        let is_interactive = entry.allows_interaction;
        guard.used_request_ids.insert(wire.id.clone());

        AuthorizeOutcome::Callback {
            kind,
            op_cancel,
            is_interactive,
        }
    }

    /// 并发等待上层应答、操作注销、全局关闭或超时，取消时主动通知上层清理请求。
    async fn await_handler_response(
        &self,
        request: CallbackRequest,
        op_cancel: &CancelToken,
        deadline: tokio::time::Instant,
    ) -> Option<String> {
        let request_id = request.id.clone();
        let handler_future = self.handler.handle(request);

        tokio::select! {
            biased;

            () = op_cancel.cancelled() => {
                self.handler.cancel(&request_id);
                None
            }

            () = self.shutdown.cancelled() => {
                self.handler.cancel(&request_id);
                None
            }

            () = tokio::time::sleep_until(deadline) => {
                self.handler.cancel(&request_id);
                None
            }

            value = handler_future => value,
        }
    }

    /// 在锁内二次确认操作仍然有效后提取敏感口令，并生成最终线缆应答。
    fn finalize_response(
        &self,
        operation: &str,
        kind: CallbackKind,
        prompt: &str,
        op_cancel: &CancelToken,
        response: Option<String>,
    ) -> WireResponse {
        let accepted_value = response.and_then(|text| {
            let mut guard = self.lock_state();

            if guard.closed || op_cancel.is_cancelled() {
                return None;
            }

            let entry = guard.operations.get_mut(operation)?;

            if let Some(secret) = extract_secret(kind, prompt, &text) {
                entry.secrets.push(secret);
            }

            Some(text)
        });

        match accepted_value {
            Some(value) => {
                emit_kind_diagnostic("回调请求已应答", kind);
                WireResponse::accepted(value)
            }

            None => {
                emit_kind_diagnostic("回调请求未应答，按取消处理", kind);
                WireResponse::rejected()
            }
        }
    }
}

/// 发射仅包含公开 `kind` 字段的回调处理信息日志，严禁附带任何敏感载荷。
fn emit_kind_diagnostic(message: &str, kind: CallbackKind) {
    let fields = [DiagnosticEntry {
        label: "kind".to_owned(),
        value: DiagnosticField::Public(kind.as_str().to_owned()),
    }];

    emit_diagnostic(DIAGNOSTIC_CATEGORY, DiagnosticLevel::Info, message, &fields);
}

/// 发射不含敏感载荷的回调拒绝错误日志。
fn emit_error_diagnostic(message: &str) {
    emit_diagnostic(DIAGNOSTIC_CATEGORY, DiagnosticLevel::Error, message, &[]);
}
