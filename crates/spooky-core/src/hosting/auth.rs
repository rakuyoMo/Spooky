//! 托管服务账号认证流程：GitHub Device Flow 与私有部署 GitLab OAuth 密码授权。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use url::Url;

use crate::runtime::CancelToken;

use super::client::{incompatible_body_error, now_epoch_secs};
use super::encoding::form_body;
use super::error::{HostingError, classify_status};
use super::http::{HttpRequest, HttpResponse, HttpTransport};
use super::types::{DeviceAuthorization, HostingInstance, OAuthToken};

/// GitHub 设备授权轮询等待抽象，测试可注入确定性实现以消除时序依赖。
pub trait DeviceFlowSleeper: Send + Sync {
    /// 挂起指定时长；若取消令牌触发则立即返回 `HostingError::Cancelled`。
    fn sleep(
        &self,
        duration: Duration,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), HostingError>> + Send + '_>>;
}

/// 基于 Tokio 定时器的默认可取消等待实现。
#[derive(Debug, Default)]
pub struct TokioDeviceFlowSleeper;

impl DeviceFlowSleeper for TokioDeviceFlowSleeper {
    fn sleep(
        &self,
        duration: Duration,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), HostingError>> + Send + '_>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(HostingError::Cancelled),
                () = tokio::time::sleep(duration) => Ok(()),
            }
        })
    }
}

/// `github.com` 设备授权客户端：申请一次性验证码、轮询换取令牌以及刷新即将过期的 OAuth 令牌。
pub struct GitHubDeviceFlow {
    /// OAuth App 公开 Client ID。
    client_id: String,

    /// 设备授权请求根地址（默认 `https://github.com`）。
    base_url: String,

    /// 底层 HTTP 传输端口。
    transport: Arc<dyn HttpTransport>,

    /// 两次轮询之间的可取消等待器。
    sleeper: Arc<dyn DeviceFlowSleeper>,
}

impl GitHubDeviceFlow {
    /// 申请的权限范围：读写私有仓库与 Pull Request，并读取所属组织。
    pub const SCOPES: &[&str] = &["repo", "read:org"];

    /// 使用默认 Tokio 等待器创建指向 `https://github.com` 的设备授权流程。
    pub fn new(client_id: impl Into<String>, transport: Arc<dyn HttpTransport>) -> Self {
        Self::with_sleeper(client_id, transport, Arc::new(TokioDeviceFlowSleeper))
    }

    /// 使用自定义等待器创建设备授权流程。
    pub fn with_sleeper(
        client_id: impl Into<String>,
        transport: Arc<dyn HttpTransport>,
        sleeper: Arc<dyn DeviceFlowSleeper>,
    ) -> Self {
        Self {
            client_id: client_id.into(),
            base_url: "https://github.com".to_owned(),
            transport,
            sleeper,
        }
    }

    /// 使用自定义根地址与等待器创建设备授权流程，供本地 HTTP / HTTPS 测试使用。
    #[cfg(test)]
    pub fn with_base_url(
        client_id: impl Into<String>,
        base_url: impl Into<String>,
        transport: Arc<dyn HttpTransport>,
        sleeper: Arc<dyn DeviceFlowSleeper>,
    ) -> Self {
        Self {
            client_id: client_id.into(),
            base_url: base_url.into(),
            transport,
            sleeper,
        }
    }

    /// 向 GitHub 申请一次性设备验证码。
    pub async fn start(&self, cancel: CancelToken) -> Result<DeviceAuthorization, HostingError> {
        let scope = Self::SCOPES.join(" ");
        let (data, received) = self
            .post_json_raw(
                "login/device/code",
                &[("client_id", &self.client_id), ("scope", &scope)],
                cancel,
            )
            .await?;

        let response: CodeResponse =
            serde_json::from_slice(&data).map_err(|_| incompatible_body_error(&data))?;

        let parsed_url = Url::parse(&response.verification_uri)
            .map_err(|_| HostingError::Incompatible(response.verification_uri.clone()))?;

        Ok(DeviceAuthorization {
            device_code: response.device_code,
            user_code: response.user_code,
            verification_url: parsed_url.into(),
            interval: response.interval,
            expires_at_epoch_secs: received + response.expires_in as f64,
        })
    }

    /// 按间隔轮询换取 OAuth 令牌，直至授权成功、被拒绝、验证码过期或任务取消。
    pub async fn token(
        &self,
        authorization: &DeviceAuthorization,
        cancel: CancelToken,
    ) -> Result<OAuthToken, HostingError> {
        let mut interval = authorization.interval;

        while now_epoch_secs() < authorization.expires_at_epoch_secs {
            let sleep_secs = u64::try_from(interval.max(0)).unwrap_or(0);

            self.sleeper
                .sleep(Duration::from_secs(sleep_secs), cancel.clone())
                .await?;

            let (data, received) = self
                .post_json_raw(
                    "login/oauth/access_token",
                    &[
                        ("client_id", &self.client_id),
                        ("device_code", &authorization.device_code),
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ],
                    cancel.clone(),
                )
                .await?;

            let response: TokenResponse =
                serde_json::from_slice(&data).map_err(|_| incompatible_body_error(&data))?;

            if let Some(token) = response.to_oauth_token(received) {
                return Ok(token);
            }

            match response.error.as_deref() {
                Some("authorization_pending") => continue,

                // 轮询过快时采纳服务端给出的新间隔，若未给出则在原间隔上加 5 秒。
                Some("slow_down") => {
                    interval = response.interval.unwrap_or(interval + 5);
                }

                Some("expired_token") => return Err(HostingError::AuthorizationExpired),

                Some("access_denied") => return Err(HostingError::AuthorizationDenied),

                _ => {
                    let message = response
                        .error_description
                        .or(response.error)
                        .unwrap_or_default();

                    return Err(HostingError::Rejected {
                        status: 400,
                        message,
                    });
                }
            }
        }

        Err(HostingError::AuthorizationExpired)
    }

    /// 使用刷新令牌换取新令牌；刷新令牌失效或被撤销时转为 `HostingError::Unauthorized`。
    pub async fn refresh(
        &self,
        refresh_token: &str,
        cancel: CancelToken,
    ) -> Result<OAuthToken, HostingError> {
        let (response, received) = self
            .post_data(
                "login/oauth/access_token",
                &[
                    ("client_id", &self.client_id),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh_token),
                ],
                cancel,
            )
            .await?;

        // GitHub 在刷新令牌失效时既可能返回 HTTP 4xx，也可能返回 HTTP 200 携带错误体。
        if !(200..300).contains(&response.status_code) {
            if let Some(err) = Self::refresh_failure_in(&response.body) {
                return Err(err);
            }

            return Err(classify_status(
                response.status_code,
                &response.body,
                &response,
                received,
            ));
        }

        let decoded: TokenResponse = serde_json::from_slice(&response.body)
            .map_err(|_| incompatible_body_error(&response.body))?;

        if let Some(token) = decoded.to_oauth_token(received) {
            return Ok(token);
        }

        if let Some(err) = Self::refresh_failure_from(&decoded) {
            return Err(err);
        }

        if decoded.error.is_some() {
            let message = decoded
                .error_description
                .or(decoded.error)
                .unwrap_or_default();

            return Err(HostingError::Rejected {
                status: 400,
                message,
            });
        }

        Err(incompatible_body_error(&response.body))
    }

    /// 提交表单请求并校验 2xx 状态码，返回原始响应体与本机接收时间戳。
    async fn post_json_raw(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        cancel: CancelToken,
    ) -> Result<(Vec<u8>, f64), HostingError> {
        let (response, received) = self.post_data(path, fields, cancel).await?;

        if !(200..300).contains(&response.status_code) {
            return Err(classify_status(
                response.status_code,
                &response.body,
                &response,
                received,
            ));
        }

        Ok((response.body, received))
    }

    /// 将表单提交至 `<base_url>/<path>`，返回完整 HTTP 响应与收到响应时的本机时间戳。
    async fn post_data(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        cancel: CancelToken,
    ) -> Result<(HttpResponse, f64), HostingError> {
        let trimmed_base = self.base_url.trim_end_matches('/');
        let clean_path = path.strip_prefix('/').unwrap_or(path);
        let raw_url = format!("{trimmed_base}/{clean_path}");

        let parsed = Url::parse(&raw_url).map_err(|_| HostingError::Incompatible(raw_url))?;

        let mut request = HttpRequest::new(String::from(parsed), true);
        request.method = "POST".to_owned();
        request.set_header("Accept", "application/json");
        request.set_header("Content-Type", "application/x-www-form-urlencoded");
        request.set_header("User-Agent", "Spooky");
        request.body = Some(form_body(fields));

        let response = self.transport.send(request, cancel).await?;
        let received = now_epoch_secs();

        Ok((response, received))
    }

    /// 从非 2xx 响应体中尝试识别刷新令牌失效错误。
    fn refresh_failure_in(data: &[u8]) -> Option<HostingError> {
        let response = serde_json::from_slice::<TokenResponse>(data).ok()?;
        Self::refresh_failure_from(&response)
    }

    /// 将 `bad_refresh_token` 与 `invalid_grant` 统一映射为 `Unauthorized` 以触发重新认证。
    fn refresh_failure_from(response: &TokenResponse) -> Option<HostingError> {
        match response.error.as_deref() {
            Some("bad_refresh_token" | "invalid_grant") => {
                let message = response
                    .error_description
                    .as_deref()
                    .or(response.error.as_deref())
                    .unwrap_or("")
                    .to_owned();

                Some(HostingError::Unauthorized(message))
            }

            _ => None,
        }
    }
}

/// 私有部署 GitLab 的 OAuth 密码授权客户端：换取令牌与续期；失败一律不自动重试以避免锁号。
pub struct GitLabPasswordGrant {
    /// 账号所属的 GitLab 实例。
    pub instance: HostingInstance,

    /// 底层 HTTP 传输端口。
    transport: Arc<dyn HttpTransport>,
}

impl GitLabPasswordGrant {
    /// 申请的权限范围。
    pub const SCOPE: &str = "api";

    /// 创建指向指定 GitLab 实例的密码授权客户端。
    pub fn new(instance: HostingInstance, transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            instance,
            transport,
        }
    }

    /// 使用用户名与密码换取 OAuth 令牌（不发送 `client_id`，密码仅置于本次请求表单体中）。
    pub async fn token(
        &self,
        username: &str,
        password: &str,
        cancel: CancelToken,
    ) -> Result<OAuthToken, HostingError> {
        self.post(
            &[
                ("grant_type", "password"),
                ("username", username),
                ("password", password),
                ("scope", Self::SCOPE),
            ],
            cancel,
        )
        .await
    }

    /// 使用刷新令牌换取新令牌；续期遇到 `invalid_grant` 时转为 `HostingError::Unauthorized`。
    pub async fn refresh(
        &self,
        refresh_token: &str,
        cancel: CancelToken,
    ) -> Result<OAuthToken, HostingError> {
        match self
            .post(
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh_token),
                ],
                cancel,
            )
            .await
        {
            Ok(token) => Ok(token),

            // 续期阶段遇到 invalid_grant 说明刷新令牌已失效，须触发重新认证。
            Err(HostingError::PasswordRejected(message)) => {
                Err(HostingError::Unauthorized(message))
            }

            Err(err) => Err(err),
        }
    }

    /// 向 `<web_url>/oauth/token` 发送表单请求并按本机接收时间推算有效期，绝不自动重试。
    async fn post(
        &self,
        fields: &[(&str, &str)],
        cancel: CancelToken,
    ) -> Result<OAuthToken, HostingError> {
        let raw_url = format!(
            "{}/oauth/token",
            self.instance.web_url.trim_end_matches('/')
        );
        let parsed = Url::parse(&raw_url)
            .map_err(|_| HostingError::Incompatible(self.instance.display_name()))?;

        let mut request = HttpRequest::new(String::from(parsed), true);
        request.method = "POST".to_owned();
        request.set_header("Accept", "application/json");
        request.set_header("Content-Type", "application/x-www-form-urlencoded");
        request.set_header("User-Agent", "Spooky");
        request.body = Some(form_body(fields));

        let response = self.transport.send(request, cancel).await?;
        let received = now_epoch_secs();

        if !(200..300).contains(&response.status_code) {
            return Err(Self::classify(
                response.status_code,
                &response.body,
                &response,
                received,
            ));
        }

        let token: GitLabTokenResponse = serde_json::from_slice(&response.body)
            .map_err(|_| incompatible_body_error(&response.body))?;

        Ok(OAuthToken {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_at_epoch_secs: token.expires_in.map(|secs| received + secs as f64),
        })
    }

    /// 精确映射三种 OAuth 授权错误码，其余错误回退至通用 HTTP 状态分类。
    fn classify(
        status: u16,
        data: &[u8],
        response: &HttpResponse,
        now_epoch_secs: f64,
    ) -> HostingError {
        let reply = serde_json::from_slice::<GitLabErrorResponse>(data).ok();
        let message = reply
            .as_ref()
            .and_then(|item| item.error_description.as_deref().or(item.error.as_deref()))
            .unwrap_or("")
            .to_owned();

        match reply.as_ref().and_then(|item| item.error.as_deref()) {
            Some("invalid_grant") => HostingError::PasswordRejected(message),
            Some("invalid_client") => HostingError::ClientCredentialsRequired(message),
            Some("unsupported_grant_type") => HostingError::PasswordGrantUnsupported(message),
            _ => classify_status(status, data, response, now_epoch_secs),
        }
    }
}

/// GitHub `login/device/code` 响应。
#[derive(Deserialize)]
struct CodeResponse {
    /// 设备码。
    device_code: String,

    /// 用户输入的验证码。
    user_code: String,

    /// 验证页地址。
    verification_uri: String,

    /// 验证码有效秒数。
    expires_in: i64,

    /// 轮询间隔秒数。
    interval: i64,
}

/// GitHub `login/oauth/access_token` 响应（成功字段与错误字段共用同一结构）。
#[derive(Deserialize)]
struct TokenResponse {
    /// 访问令牌。
    access_token: Option<String>,

    /// 刷新令牌。
    refresh_token: Option<String>,

    /// 有效秒数。
    expires_in: Option<i64>,

    /// 错误码。
    error: Option<String>,

    /// 错误说明。
    error_description: Option<String>,

    /// `slow_down` 时返回的新轮询间隔。
    interval: Option<i64>,
}

impl TokenResponse {
    /// 当响应包含非空 `access_token` 时转换为 `OAuthToken`。
    fn to_oauth_token(&self, received_epoch_secs: f64) -> Option<OAuthToken> {
        let access_token = self
            .access_token
            .as_ref()
            .filter(|token| !token.is_empty())?
            .clone();

        Some(OAuthToken {
            access_token,
            refresh_token: self.refresh_token.clone(),
            expires_at_epoch_secs: self
                .expires_in
                .map(|secs| received_epoch_secs + secs as f64),
        })
    }
}

/// GitLab `oauth/token` 成功响应。
#[derive(Deserialize)]
struct GitLabTokenResponse {
    /// 访问令牌。
    access_token: String,

    /// 刷新令牌。
    refresh_token: Option<String>,

    /// 有效秒数。
    expires_in: Option<i64>,
}

/// GitLab `oauth/token` 失败响应。
#[derive(Deserialize)]
struct GitLabErrorResponse {
    /// OAuth 错误码。
    error: Option<String>,

    /// 错误详细说明。
    error_description: Option<String>,
}
