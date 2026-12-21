//! 托管服务错误模型、HTTP 状态码分类、错误正文提取与分页头解析。

use std::fmt;

use serde_json::Value;
use url::Url;

use super::http::HttpResponse;

/// 托管服务 API 与认证流程的统一错误类型，绝不携带令牌、密码或完整请求 URL。
#[derive(Clone, Debug, PartialEq)]
pub enum HostingError {
    /// 令牌无效、过期或已撤销（HTTP 401 或刷新令牌失效）。
    Unauthorized(String),

    /// 令牌缺少权限或账号对项目无权限（HTTP 403 且非速率限制）。
    Forbidden(String),

    /// 触发服务端速率限制；携带可选限制解除时间戳（Unix 秒）与服务端消息。
    RateLimited {
        /// 速率限制解除的 Unix 时间戳（秒）。
        reset_epoch_secs: Option<f64>,

        /// 服务端返回的错误说明。
        message: String,
    },

    /// 目标资源不存在或当前账号不可见（HTTP 404）。
    NotFound(String),

    /// 服务端因业务校验或参数问题拒绝请求。
    Rejected {
        /// 原始 HTTP 状态码。
        status: i64,

        /// 服务端返回的错误说明。
        message: String,
    },

    /// 合并接口报告源分支与目标分支存在冲突。
    MergeConflict(String),

    /// 合并接口返回成功但请求未能合并。
    MergeFailed(String),

    /// 服务端内部错误（HTTP 5xx）。
    Server {
        /// 原始 HTTP 状态码。
        status: i64,

        /// 服务端返回的错误说明。
        message: String,
    },

    /// 网络不可达、超时、连接被拒或非证书类传输故障。
    Unreachable(String),

    /// 目标主机 TLS 证书不受信任。
    UntrustedCertificate(String),

    /// 实例 API 不兼容或响应无法按预期格式解析。
    Incompatible(String),

    /// 设备授权验证码已过期。
    AuthorizationExpired,

    /// 用户在浏览器中拒绝了授权请求。
    AuthorizationDenied,

    /// 重新认证得到的令牌属于其他用户。
    DifferentUser(String),

    /// GitLab 密码授权被拒（`invalid_grant`）。
    PasswordRejected(String),

    /// 实例要求提供 OAuth 应用凭据（`invalid_client`）。
    ClientCredentialsRequired(String),

    /// 实例不支持密码授权方式（`unsupported_grant_type`）。
    PasswordGrantUnsupported(String),

    /// 操作被协作取消令牌主动取消。
    Cancelled,

    /// 宿主令牌提供方抛出的非 `HostingError` 不透明错误透传通道。
    ProviderOpaque {
        /// 宿主分配的不透明请求编号。
        request_id: u64,

        /// 宿主错误描述文本。
        message: String,
    },
}

impl fmt::Display for HostingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized(message) => write!(formatter, "unauthorized: {message}"),
            Self::Forbidden(message) => write!(formatter, "forbidden: {message}"),
            Self::RateLimited { message, .. } => write!(formatter, "rate limited: {message}"),
            Self::NotFound(message) => write!(formatter, "not found: {message}"),
            Self::Rejected { status, message } => {
                write!(formatter, "rejected ({status}): {message}")
            }
            Self::MergeConflict(message) => write!(formatter, "merge conflict: {message}"),
            Self::MergeFailed(message) => write!(formatter, "merge failed: {message}"),
            Self::Server { status, message } => {
                write!(formatter, "server error ({status}): {message}")
            }
            Self::Unreachable(message) => write!(formatter, "unreachable: {message}"),
            Self::UntrustedCertificate(message) => {
                write!(formatter, "untrusted certificate: {message}")
            }
            Self::Incompatible(message) => write!(formatter, "incompatible: {message}"),
            Self::AuthorizationExpired => formatter.write_str("authorization expired"),
            Self::AuthorizationDenied => formatter.write_str("authorization denied"),
            Self::DifferentUser(message) => write!(formatter, "different user: {message}"),
            Self::PasswordRejected(message) => write!(formatter, "password rejected: {message}"),
            Self::ClientCredentialsRequired(message) => {
                write!(formatter, "client credentials required: {message}")
            }
            Self::PasswordGrantUnsupported(message) => {
                write!(formatter, "password grant unsupported: {message}")
            }
            Self::Cancelled => formatter.write_str("cancelled"),
            Self::ProviderOpaque { message, .. } => formatter.write_str(message),
        }
    }
}

impl std::error::Error for HostingError {}

/// 按 HTTP 状态码、响应体与限流响应头对非 2xx 响应进行分类。
pub fn classify_status(
    status: u16,
    data: &[u8],
    response: &HttpResponse,
    now_epoch_secs: f64,
) -> HostingError {
    let message = message_in(data);
    let remaining = response.header("x-ratelimit-remaining");
    let rate_limited = status == 429
        || (status == 403
            && (remaining == Some("0") || message.to_lowercase().contains("rate limit")));

    if rate_limited {
        return HostingError::RateLimited {
            reset_epoch_secs: reset_epoch_secs(response, now_epoch_secs),
            message,
        };
    }

    match status {
        401 => HostingError::Unauthorized(message),
        403 => HostingError::Forbidden(message),
        404 => HostingError::NotFound(message),
        500.. => HostingError::Server {
            status: i64::from(status),
            message,
        },
        _ => HostingError::Rejected {
            status: i64::from(status),
            message,
        },
    }
}

/// 从响应体中提取错误说明：JSON 对象依次读取 `message`、`error`、`error_description` 与 `errors`，非 JSON 对象取前 4096 字节并裁去首尾空白。
pub fn message_in(data: &[u8]) -> String {
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(data) else {
        let prefix = &data[..data.len().min(4096)];
        return String::from_utf8_lossy(prefix).trim().to_owned();
    };

    let mut parts = Vec::new();

    for key in ["message", "error", "error_description"] {
        if let Some(value) = map.get(key) {
            match value {
                Value::String(text) => parts.push(text.clone()),

                Value::Object(_) | Value::Array(_) => {
                    if let Ok(serialized) = serde_json::to_string(value) {
                        parts.push(serialized);
                    }
                }

                Value::Null | Value::Bool(_) | Value::Number(_) => {}
            }
        }
    }

    // GitHub 校验错误会将细分原因放在 `errors` 数组中。
    if let Some(Value::Array(errors)) = map.get("errors") {
        for item in errors {
            match item {
                Value::Object(object) => {
                    if let Some(Value::String(text)) = object.get("message") {
                        parts.push(text.clone());
                    }
                }

                Value::String(text) => parts.push(text.clone()),

                _ => {}
            }
        }
    }

    parts.join("\n")
}

/// 解析 `Link` 响应头中 `rel="next"` 链接里的 `page` 查询参数。
pub fn next_page(response: &HttpResponse) -> Option<i64> {
    let link = response.header("link")?;

    for part in link.split(',') {
        if !part.contains(r#"rel="next""#) {
            continue;
        }

        let Some(start) = part.find('<') else {
            continue;
        };

        let Some(rel_end) = part[start + 1..].find('>') else {
            continue;
        };

        let raw_url = &part[start + 1..start + 1 + rel_end];

        let parsed = Url::parse(raw_url).or_else(|_| {
            Url::parse("https://placeholder.invalid").and_then(|base| base.join(raw_url))
        });

        let Ok(url) = parsed else {
            continue;
        };

        return url
            .query_pairs()
            .find(|(key, _)| key == "page")
            .and_then(|(_, value)| value.parse::<i64>().ok());
    }

    None
}

/// 从响应头推导速率限制解除的 Unix 时间戳（秒）。
fn reset_epoch_secs(response: &HttpResponse, now_epoch_secs: f64) -> Option<f64> {
    for header in ["x-ratelimit-reset", "ratelimit-reset"] {
        if let Some(value) = response.header(header)
            && let Ok(seconds) = value.parse::<f64>()
            && seconds.is_finite()
        {
            return Some(seconds);
        }
    }

    response
        .header("retry-after")
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite())
        .map(|seconds| now_epoch_secs + seconds)
}
