//! 跨平台托管服务运行时、REST API 客户端、Pull Request / Merge Request、CI/CD 与认证流程的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spooky_core::hosting::{
    DeviceAuthorization, DeviceFlowSleeper, GitHubDeviceFlow, GitLabPasswordGrant,
    HostingAuthentication, HostingClient, HostingError, HostingInstance, HostingIssue,
    HostingOwner, HostingRepository, HostingRuntime, HostingService, HostingUser,
    HostingVisibility, HttpRequest, HttpResponse, HttpTransport, OAuthToken, PullRequest,
    PullRequestCheck, PullRequestDraft, PullRequestId, PullRequestMergeMethod, StaticTokenProvider,
    TokenProvider,
};
use spooky_core::runtime::CancelToken;
use tokio::sync::oneshot;

use crate::runtime::FfiCancelToken;

pub mod pull_requests;
pub mod repo_pull_requests;

pub use pull_requests::*;
pub use repo_pull_requests::*;

/// 托管服务类型的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHostingService {
    /// `github.com`。
    GitHub,

    /// `gitlab.com` 或私有部署的 GitLab。
    GitLab,
}

impl From<HostingService> for FfiHostingService {
    fn from(service: HostingService) -> Self {
        match service {
            HostingService::GitHub => Self::GitHub,
            HostingService::GitLab => Self::GitLab,
        }
    }
}

impl From<FfiHostingService> for HostingService {
    fn from(service: FfiHostingService) -> Self {
        match service {
            FfiHostingService::GitHub => Self::GitHub,
            FfiHostingService::GitLab => Self::GitLab,
        }
    }
}

/// 托管账号认证方式的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHostingAuthentication {
    /// 浏览器设备流授权获得的 OAuth 令牌。
    OAuth,

    /// 用户在托管服务上创建的个人访问令牌。
    PersonalAccessToken,

    /// 私有部署 GitLab 通过用户名与密码换取的 OAuth 令牌。
    Password,
}

impl From<HostingAuthentication> for FfiHostingAuthentication {
    fn from(authentication: HostingAuthentication) -> Self {
        match authentication {
            HostingAuthentication::OAuth => Self::OAuth,
            HostingAuthentication::PersonalAccessToken => Self::PersonalAccessToken,
            HostingAuthentication::Password => Self::Password,
        }
    }
}

impl From<FfiHostingAuthentication> for HostingAuthentication {
    fn from(authentication: FfiHostingAuthentication) -> Self {
        match authentication {
            FfiHostingAuthentication::OAuth => Self::OAuth,
            FfiHostingAuthentication::PersonalAccessToken => Self::PersonalAccessToken,
            FfiHostingAuthentication::Password => Self::Password,
        }
    }
}

/// 新建远端仓库可见性级别的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHostingVisibility {
    /// 仅成员可见。
    Private,

    /// 实例内已登录用户可见（仅 GitLab 支持）。
    Internal,

    /// 所有人可见。
    Public,
}

impl From<HostingVisibility> for FfiHostingVisibility {
    fn from(visibility: HostingVisibility) -> Self {
        match visibility {
            HostingVisibility::Private => Self::Private,
            HostingVisibility::Internal => Self::Internal,
            HostingVisibility::Public => Self::Public,
        }
    }
}

impl From<FfiHostingVisibility> for HostingVisibility {
    fn from(visibility: FfiHostingVisibility) -> Self {
        match visibility {
            FfiHostingVisibility::Private => Self::Private,
            FfiHostingVisibility::Internal => Self::Internal,
            FfiHostingVisibility::Public => Self::Public,
        }
    }
}

/// 托管服务实例的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostingInstance {
    /// 所属托管服务类型。
    pub service: FfiHostingService,

    /// 实例网页根地址（不含末尾 `/`）。
    pub web_url: String,
}

impl From<HostingInstance> for FfiHostingInstance {
    fn from(instance: HostingInstance) -> Self {
        Self {
            service: instance.service.into(),
            web_url: instance.web_url,
        }
    }
}

impl From<FfiHostingInstance> for HostingInstance {
    fn from(instance: FfiHostingInstance) -> Self {
        Self {
            service: instance.service.into(),
            web_url: instance.web_url,
        }
    }
}

/// 托管服务 OAuth 令牌的 FFI 表示；`Debug` 输出对令牌字段脱敏。
#[derive(Clone, PartialEq, uniffi::Record)]
pub struct FfiOAuthToken {
    /// 接口请求使用的访问令牌。
    pub access_token: String,

    /// 续期使用的刷新令牌；未下发时为 `None`。
    pub refresh_token: Option<String>,

    /// 访问令牌到期的 Unix 时间戳（秒）；未下发有效期时为 `None`。
    pub expires_at_epoch_secs: Option<f64>,
}

impl fmt::Debug for FfiOAuthToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FfiOAuthToken")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at_epoch_secs", &self.expires_at_epoch_secs)
            .finish()
    }
}

impl From<OAuthToken> for FfiOAuthToken {
    fn from(token: OAuthToken) -> Self {
        Self {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_at_epoch_secs: token.expires_at_epoch_secs,
        }
    }
}

impl From<FfiOAuthToken> for OAuthToken {
    fn from(token: FfiOAuthToken) -> Self {
        Self {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_at_epoch_secs: token.expires_at_epoch_secs,
        }
    }
}

/// 托管服务用户信息的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostingUser {
    /// 登录用户名。
    pub username: String,

    /// 用户显示名；未设置或接口未返回时为 `None`。
    pub name: Option<String>,

    /// 用户头像地址；未提供时为 `None`。
    pub avatar_url: Option<String>,
}

impl From<HostingUser> for FfiHostingUser {
    fn from(user: HostingUser) -> Self {
        Self {
            username: user.username,
            name: user.name,
            avatar_url: user.avatar_url,
        }
    }
}

impl From<FfiHostingUser> for HostingUser {
    fn from(user: FfiHostingUser) -> Self {
        Self {
            username: user.username,
            name: user.name,
            avatar_url: user.avatar_url,
        }
    }
}

/// 可用于新建仓库所有者的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostingOwner {
    /// GitHub 为登录名，GitLab 为命名空间编号字符串。
    pub id: String,

    /// 用于显示与拼接项目路径的名称或完整路径。
    pub path: String,

    /// 是否为当前账号本人。
    pub is_user: bool,
}

impl From<HostingOwner> for FfiHostingOwner {
    fn from(owner: HostingOwner) -> Self {
        Self {
            id: owner.id,
            path: owner.path,
            is_user: owner.is_user,
        }
    }
}

impl From<FfiHostingOwner> for HostingOwner {
    fn from(owner: FfiHostingOwner) -> Self {
        Self {
            id: owner.id,
            path: owner.path,
            is_user: owner.is_user,
        }
    }
}

/// 新建远端仓库摘要信息的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostingRepository {
    /// 完整项目路径，例如 `owner/repo`。
    pub project: String,

    /// 网页地址。
    pub web_url: Option<String>,

    /// HTTPS 克隆地址。
    pub https_url: String,
}

impl From<HostingRepository> for FfiHostingRepository {
    fn from(repository: HostingRepository) -> Self {
        Self {
            project: repository.project,
            web_url: repository.web_url,
            https_url: repository.https_url,
        }
    }
}

/// 处于打开状态的 Issue 摘要的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostingIssue {
    /// 项目内 Issue 编号（GitHub 为 `number`，GitLab 为 `iid`）。
    pub number: i64,

    /// Issue 标题。
    pub title: String,
}

impl From<HostingIssue> for FfiHostingIssue {
    fn from(issue: HostingIssue) -> Self {
        Self {
            number: issue.number,
            title: issue.title,
        }
    }
}

/// GitHub 设备授权一次性授权信息的 FFI 表示；`Debug` 输出对设备码脱敏。
#[derive(Clone, PartialEq, uniffi::Record)]
pub struct FfiDeviceAuthorization {
    /// 轮询换取令牌时提交给 GitHub 的设备码。
    pub device_code: String,

    /// 用户在网页端输入的验证码。
    pub user_code: String,

    /// 用户打开的验证页面 URL。
    pub verification_url: String,

    /// 两次轮询之间的最小间隔秒数。
    pub interval: i64,

    /// 验证码过期时间的 Unix 时间戳（秒）。
    pub expires_at_epoch_secs: f64,
}

impl fmt::Debug for FfiDeviceAuthorization {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FfiDeviceAuthorization")
            .field("device_code", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("verification_url", &self.verification_url)
            .field("interval", &self.interval)
            .field("expires_at_epoch_secs", &self.expires_at_epoch_secs)
            .finish()
    }
}

impl From<DeviceAuthorization> for FfiDeviceAuthorization {
    fn from(authorization: DeviceAuthorization) -> Self {
        Self {
            device_code: authorization.device_code,
            user_code: authorization.user_code,
            verification_url: authorization.verification_url,
            interval: authorization.interval,
            expires_at_epoch_secs: authorization.expires_at_epoch_secs,
        }
    }
}

impl From<FfiDeviceAuthorization> for DeviceAuthorization {
    fn from(authorization: FfiDeviceAuthorization) -> Self {
        Self {
            device_code: authorization.device_code,
            user_code: authorization.user_code,
            verification_url: authorization.verification_url,
            interval: authorization.interval,
            expires_at_epoch_secs: authorization.expires_at_epoch_secs,
        }
    }
}

/// HTTP 请求头或响应头键值对的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHttpHeader {
    /// 头部名称。
    pub name: String,

    /// 头部取值。
    pub value: String,
}

/// 纯值语义 HTTP 请求描述的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHttpRequest {
    /// 请求的完整目标 URL。
    pub url: String,

    /// HTTP 方法名称，例如 `GET` 或 `POST`。
    pub method: String,

    /// 随请求发出的请求头列表。
    pub headers: Vec<FfiHttpHeader>,

    /// 可选的原始请求体字节。
    pub body: Option<Vec<u8>>,

    /// 是否要求跳过本机缓存直接向服务端发起请求。
    pub reloads_cache: bool,

    /// 是否自动跟随 HTTP 重定向响应。
    pub follows_redirects: bool,
}

impl From<HttpRequest> for FfiHttpRequest {
    fn from(request: HttpRequest) -> Self {
        Self {
            url: request.url,
            method: request.method,
            headers: request
                .headers
                .into_iter()
                .map(|(name, value)| FfiHttpHeader { name, value })
                .collect(),
            body: request.body,
            reloads_cache: request.reloads_cache,
            follows_redirects: request.follows_redirects,
        }
    }
}

/// HTTP 原始响应的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHttpResponse {
    /// 服务端返回的 HTTP 状态码。
    pub status_code: u16,

    /// 响应头集合。
    pub headers: Vec<FfiHttpHeader>,

    /// 未经转码的原始响应体字节。
    pub body: Vec<u8>,
}

impl From<FfiHttpResponse> for HttpResponse {
    fn from(response: FfiHttpResponse) -> Self {
        let headers = response
            .headers
            .into_iter()
            .map(|header| (header.name, header.value))
            .collect();

        HttpResponse::new(response.status_code, headers, response.body)
    }
}

/// 托管服务 API 与认证流程统一错误的 FFI 表示（含协作取消与不透明宿主错误透传）。
#[derive(Debug, Clone, PartialEq, uniffi::Error)]
pub enum FfiHostingError {
    /// 令牌无效、过期或已撤销（HTTP 401 或刷新令牌失效）。
    Unauthorized {
        /// 服务端返回的错误说明。
        message: String,
    },

    /// 令牌缺少权限或账号对项目无权限（HTTP 403 且非速率限制）。
    Forbidden {
        /// 服务端返回的错误说明。
        message: String,
    },

    /// 触发服务端速率限制。
    RateLimited {
        /// 速率限制解除的 Unix 时间戳（秒）。
        reset_epoch_secs: Option<f64>,

        /// 服务端返回的错误说明。
        message: String,
    },

    /// 目标资源不存在或当前账号不可见（HTTP 404）。
    NotFound {
        /// 服务端返回的错误说明。
        message: String,
    },

    /// 服务端因业务校验或参数问题拒绝请求。
    Rejected {
        /// 原始 HTTP 状态码。
        status: i64,

        /// 服务端返回的错误说明。
        message: String,
    },

    /// 合并接口报告源分支与目标分支存在冲突。
    MergeConflict {
        /// 服务端返回的错误说明。
        message: String,
    },

    /// 合并接口返回成功但请求未能合并。
    MergeFailed {
        /// 服务端返回的错误说明。
        message: String,
    },

    /// 服务端内部错误（HTTP 5xx）。
    Server {
        /// 原始 HTTP 状态码。
        status: i64,

        /// 服务端返回的错误说明。
        message: String,
    },

    /// 网络不可达、超时、连接被拒或非证书类传输故障。
    Unreachable {
        /// 错误说明。
        message: String,
    },

    /// 目标主机 TLS 证书不受信任。
    UntrustedCertificate {
        /// 错误说明。
        message: String,
    },

    /// 实例 API 不兼容或响应无法按预期格式解析。
    Incompatible {
        /// 错误说明。
        message: String,
    },

    /// 设备授权验证码已过期。
    AuthorizationExpired,

    /// 用户在浏览器中拒绝了授权请求。
    AuthorizationDenied,

    /// 重新认证得到的令牌属于其他用户。
    DifferentUser {
        /// 重新认证读到的用户名。
        message: String,
    },

    /// GitLab 密码授权被拒（`invalid_grant`）。
    PasswordRejected {
        /// 服务端返回的错误说明。
        message: String,
    },

    /// 实例要求提供 OAuth 应用凭据（`invalid_client`）。
    ClientCredentialsRequired {
        /// 服务端返回的错误说明。
        message: String,
    },

    /// 实例不支持密码授权方式（`unsupported_grant_type`）。
    PasswordGrantUnsupported {
        /// 服务端返回的错误说明。
        message: String,
    },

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

impl fmt::Display for FfiHostingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        HostingError::from(self.clone()).fmt(formatter)
    }
}

impl std::error::Error for FfiHostingError {}

impl From<HostingError> for FfiHostingError {
    fn from(error: HostingError) -> Self {
        match error {
            HostingError::Unauthorized(message) => Self::Unauthorized { message },
            HostingError::Forbidden(message) => Self::Forbidden { message },
            HostingError::RateLimited {
                reset_epoch_secs,
                message,
            } => Self::RateLimited {
                reset_epoch_secs,
                message,
            },
            HostingError::NotFound(message) => Self::NotFound { message },
            HostingError::Rejected { status, message } => Self::Rejected { status, message },
            HostingError::MergeConflict(message) => Self::MergeConflict { message },
            HostingError::MergeFailed(message) => Self::MergeFailed { message },
            HostingError::Server { status, message } => Self::Server { status, message },
            HostingError::Unreachable(message) => Self::Unreachable { message },
            HostingError::UntrustedCertificate(message) => Self::UntrustedCertificate { message },
            HostingError::Incompatible(message) => Self::Incompatible { message },
            HostingError::AuthorizationExpired => Self::AuthorizationExpired,
            HostingError::AuthorizationDenied => Self::AuthorizationDenied,
            HostingError::DifferentUser(message) => Self::DifferentUser { message },
            HostingError::PasswordRejected(message) => Self::PasswordRejected { message },
            HostingError::ClientCredentialsRequired(message) => {
                Self::ClientCredentialsRequired { message }
            }
            HostingError::PasswordGrantUnsupported(message) => {
                Self::PasswordGrantUnsupported { message }
            }
            HostingError::Cancelled => Self::Cancelled,
            HostingError::ProviderOpaque {
                request_id,
                message,
            } => Self::ProviderOpaque {
                request_id,
                message,
            },
        }
    }
}

impl From<FfiHostingError> for HostingError {
    fn from(error: FfiHostingError) -> Self {
        match error {
            FfiHostingError::Unauthorized { message } => Self::Unauthorized(message),
            FfiHostingError::Forbidden { message } => Self::Forbidden(message),
            FfiHostingError::RateLimited {
                reset_epoch_secs,
                message,
            } => Self::RateLimited {
                reset_epoch_secs,
                message,
            },
            FfiHostingError::NotFound { message } => Self::NotFound(message),
            FfiHostingError::Rejected { status, message } => Self::Rejected { status, message },
            FfiHostingError::MergeConflict { message } => Self::MergeConflict(message),
            FfiHostingError::MergeFailed { message } => Self::MergeFailed(message),
            FfiHostingError::Server { status, message } => Self::Server { status, message },
            FfiHostingError::Unreachable { message } => Self::Unreachable(message),
            FfiHostingError::UntrustedCertificate { message } => {
                Self::UntrustedCertificate(message)
            }
            FfiHostingError::Incompatible { message } => Self::Incompatible(message),
            FfiHostingError::AuthorizationExpired => Self::AuthorizationExpired,
            FfiHostingError::AuthorizationDenied => Self::AuthorizationDenied,
            FfiHostingError::DifferentUser { message } => Self::DifferentUser(message),
            FfiHostingError::PasswordRejected { message } => Self::PasswordRejected(message),
            FfiHostingError::ClientCredentialsRequired { message } => {
                Self::ClientCredentialsRequired(message)
            }
            FfiHostingError::PasswordGrantUnsupported { message } => {
                Self::PasswordGrantUnsupported(message)
            }
            FfiHostingError::Cancelled => Self::Cancelled,
            FfiHostingError::ProviderOpaque {
                request_id,
                message,
            } => Self::ProviderOpaque {
                request_id,
                message,
            },
        }
    }
}

/// 宿主 HTTP 传输异步回调的幂等响应器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiHttpTransportResponder {
    /// 一次性应答发送端；取走后置为 `None` 以保证幂等。
    sender: Mutex<Option<oneshot::Sender<Result<HttpResponse, HostingError>>>>,
}

#[uniffi::export]
impl FfiHttpTransportResponder {
    /// 回传 HTTP 响应。
    pub fn succeed(&self, response: FfiHttpResponse) {
        if let Some(tx) = take_sender(&self.sender) {
            let _ = tx.send(Ok(response.into()));
        }
    }

    /// 回传传输或协议错误。
    pub fn fail(&self, error: FfiHostingError) {
        if let Some(tx) = take_sender(&self.sender) {
            let _ = tx.send(Err(error.into()));
        }
    }
}

/// 宿主侧实现的异步 HTTP 传输端口回调接口，支持按请求编号取消。
#[uniffi::export(callback_interface)]
pub trait FfiHttpTransportPort: Send + Sync {
    /// 发起一次 HTTP 请求并在完成后调用 `responder.succeed` 或 `responder.fail`。
    fn send(
        &self,
        request_id: u64,
        request: FfiHttpRequest,
        responder: Arc<FfiHttpTransportResponder>,
    );

    /// 取消对应请求编号关联的在途 HTTP 请求。
    fn cancel(&self, request_id: u64);
}

/// 宿主令牌提供方异步回调的幂等响应器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiTokenResponder {
    /// 一次性应答发送端；取走后置为 `None` 以保证幂等。
    sender: Mutex<Option<oneshot::Sender<Result<String, HostingError>>>>,
}

#[uniffi::export]
impl FfiTokenResponder {
    /// 回传获取到的访问令牌。
    pub fn succeed(&self, token: String) {
        if let Some(tx) = take_sender(&self.sender) {
            let _ = tx.send(Ok(token));
        }
    }

    /// 回传令牌获取或续期错误。
    pub fn fail(&self, error: FfiHostingError) {
        if let Some(tx) = take_sender(&self.sender) {
            let _ = tx.send(Err(error.into()));
        }
    }
}

/// 宿主侧实现的动态令牌提供方回调接口，支持按请求编号取消。
#[uniffi::export(callback_interface)]
pub trait FfiTokenProvider: Send + Sync {
    /// 异步获取本次请求应使用的访问令牌，完成后调用 `responder.succeed` 或 `responder.fail`。
    fn fetch_token(&self, request_id: u64, responder: Arc<FfiTokenResponder>);

    /// 取消对应请求编号关联的令牌获取或续期操作。
    fn cancel(&self, request_id: u64);
}

/// 宿主设备授权等待异步回调的幂等响应器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiSleepResponder {
    /// 一次性应答发送端；取走后置为 `None` 以保证幂等。
    sender: Mutex<Option<oneshot::Sender<Result<(), HostingError>>>>,
}

#[uniffi::export]
impl FfiSleepResponder {
    /// 通知等待已正常结束。
    pub fn complete(&self) {
        if let Some(tx) = take_sender(&self.sender) {
            let _ = tx.send(Ok(()));
        }
    }

    /// 回传等待期间发生的错误或取消信号。
    pub fn fail(&self, error: FfiHostingError) {
        if let Some(tx) = take_sender(&self.sender) {
            let _ = tx.send(Err(error.into()));
        }
    }
}

/// 宿主侧实现的设备授权轮询等待接口，支持按请求编号取消。
#[uniffi::export(callback_interface)]
pub trait FfiDeviceFlowSleeper: Send + Sync {
    /// 异步等待指定秒数，完成后调用 `responder.complete` 或 `responder.fail`。
    fn sleep(&self, request_id: u64, seconds: f64, responder: Arc<FfiSleepResponder>);

    /// 取消对应请求编号关联的等待操作。
    fn cancel(&self, request_id: u64);
}

/// 托管运行时环境 FFI 对象：持有共享 HTTP 传输端口与 GitLab 项目编号缓存。
#[derive(uniffi::Object)]
pub struct FfiHostingRuntime {
    /// 底层跨平台托管运行时实例。
    inner: Arc<HostingRuntime>,
}

#[uniffi::export]
impl FfiHostingRuntime {
    /// 使用 Rust 原生 `ReqwestHttpTransport` 创建托管运行时。
    #[uniffi::constructor]
    pub fn new() -> Result<Arc<Self>, FfiHostingError> {
        let runtime = HostingRuntime::new()?;

        Ok(Arc::new(Self {
            inner: Arc::new(runtime),
        }))
    }

    /// 使用宿主注入的 `FfiHttpTransportPort` 创建托管运行时。
    #[uniffi::constructor]
    pub fn with_transport(transport: Box<dyn FfiHttpTransportPort>) -> Arc<Self> {
        let adapter: Arc<dyn HttpTransport> = Arc::new(FfiHttpTransportAdapter::new(transport));

        Arc::new(Self {
            inner: Arc::new(HostingRuntime::with_transport(adapter)),
        })
    }
}

impl FfiHostingRuntime {
    /// 取出底层 `HostingRuntime` 句柄，供同 crate 内引擎模块复用。
    pub(crate) fn inner(&self) -> Arc<HostingRuntime> {
        Arc::clone(&self.inner)
    }

    /// 用已有的 `HostingRuntime` 包装为 FFI 对象。
    pub(crate) fn from_inner(inner: Arc<HostingRuntime>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

/// 托管服务 REST API 客户端 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiHostingClient {
    /// 底层跨平台托管客户端实例。
    inner: Arc<HostingClient>,
}

impl FfiHostingClient {
    /// 用已有的 `HostingClient` 包装为 FFI 对象。
    pub(crate) fn from_inner(inner: Arc<HostingClient>) -> Arc<Self> {
        Arc::new(Self { inner })
    }

    /// 取出底层 `HostingClient` 共享句柄，供同 crate 引擎模块复用。
    pub(crate) fn inner(&self) -> Arc<HostingClient> {
        Arc::clone(&self.inner)
    }
}

#[uniffi::export]
impl FfiHostingClient {
    /// 使用固定令牌创建托管客户端（不经异步回调取令牌）。
    #[uniffi::constructor]
    pub fn with_static_token(
        instance: FfiHostingInstance,
        authentication: FfiHostingAuthentication,
        token: String,
        runtime: Arc<FfiHostingRuntime>,
    ) -> Arc<Self> {
        let client = HostingClient::new(
            instance.into(),
            authentication.into(),
            Arc::clone(&runtime.inner),
            Arc::new(StaticTokenProvider::new(token)),
        );

        Arc::new(Self {
            inner: Arc::new(client),
        })
    }

    /// 使用动态令牌回调提供方创建托管客户端。
    #[uniffi::constructor]
    pub fn with_token_provider(
        instance: FfiHostingInstance,
        authentication: FfiHostingAuthentication,
        runtime: Arc<FfiHostingRuntime>,
        provider: Box<dyn FfiTokenProvider>,
    ) -> Arc<Self> {
        let adapter: Arc<dyn TokenProvider> = Arc::new(FfiTokenProviderAdapter::new(provider));
        let client = HostingClient::new(
            instance.into(),
            authentication.into(),
            Arc::clone(&runtime.inner),
            adapter,
        );

        Arc::new(Self {
            inner: Arc::new(client),
        })
    }

    /// 读取当前令牌对应的托管用户信息。
    pub async fn current_user(
        &self,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHostingUser, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.current_user(cancel).await.map(Into::into)
        })
        .await
    }

    /// 列出可用于新建仓库的所有者。
    pub async fn owners(
        &self,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiHostingOwner>, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            let items = client.owners(cancel).await?;
            Ok(items.into_iter().map(Into::into).collect())
        })
        .await
    }

    /// 判断远端项目是否已存在。
    pub async fn repository_exists(
        &self,
        project: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<bool, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.repository_exists(&project, cancel).await
        })
        .await
    }

    /// 在指定所有者下新建空的远端仓库。
    pub async fn create_repository(
        &self,
        name: String,
        description: String,
        visibility: FfiHostingVisibility,
        owner: FfiHostingOwner,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHostingRepository, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_visibility: HostingVisibility = visibility.into();
        let core_owner: HostingOwner = owner.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .create_repository(&name, &description, core_visibility, &core_owner, cancel)
                .await
                .map(Into::into)
        })
        .await
    }

    /// 逐页读取项目全部成员。
    pub async fn members(
        &self,
        project: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiHostingUser>, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            let items = client.members(&project, cancel).await?;
            Ok(items.into_iter().map(Into::into).collect())
        })
        .await
    }

    /// 读取最近更新的一百条打开状态 Issue。
    pub async fn open_issues(
        &self,
        project: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiHostingIssue>, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            let items = client.open_issues(&project, cancel).await?;
            Ok(items.into_iter().map(Into::into).collect())
        })
        .await
    }

    /// 仅在与托管实例同主机时附带认证头安全读取二进制资源，绝不向第三方主机发送认证令牌。
    pub async fn same_host_bytes(
        &self,
        url: String,
        max_bytes: u64,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Option<Vec<u8>>, FfiHostingError> {
        let cancel = cancel_token.inner();
        let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.same_host_bytes(&url, limit, cancel).await
        })
        .await
    }

    /// 分页读取 Pull Request 或 Merge Request 列表。
    pub async fn pull_requests(
        &self,
        project: String,
        page: i64,
        includes_closed: bool,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiPullRequestPage, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .pull_requests(&project, page, includes_closed, cancel)
                .await
                .map(Into::into)
        })
        .await
    }

    /// 读取单个请求详情。
    pub async fn pull_request(
        &self,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiPullRequest, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.pull_request(&core_id, cancel).await.map(Into::into)
        })
        .await
    }

    /// 查找同源分支和目标分支下已存在且处于打开状态的 Pull Request / Merge Request。
    pub async fn find_open_pull_request(
        &self,
        source_project: String,
        source_branch: String,
        target_project: String,
        target_branch: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Option<FfiPullRequest>, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            let found = client
                .find_open_pull_request(
                    &source_project,
                    &source_branch,
                    &target_project,
                    &target_branch,
                    cancel,
                )
                .await?;
            Ok(found.map(Into::into))
        })
        .await
    }

    /// 读取请求下的全部评论。
    pub async fn comments(
        &self,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiPullRequestComment>, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            let items = client.comments(&core_id, cancel).await?;
            Ok(items.into_iter().map(Into::into).collect())
        })
        .await
    }

    /// 读取请求的完整讨论区：普通评论、时间线事件与代码评审线程。
    pub async fn discussion(
        &self,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiPullRequestDiscussion, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.discussion(&core_id, cancel).await.map(Into::into)
        })
        .await
    }

    /// 发表一条评论。
    pub async fn add_comment(
        &self,
        body: String,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.add_comment(&body, &core_id, cancel).await
        })
        .await
    }

    /// 修改一条评论的内容。
    pub async fn edit_comment(
        &self,
        comment_id: i64,
        body: String,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .edit_comment(comment_id, &body, &core_id, cancel)
                .await
        })
        .await
    }

    /// 删除一条评论。
    pub async fn delete_comment(
        &self,
        comment_id: i64,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.delete_comment(comment_id, &core_id, cancel).await
        })
        .await
    }

    /// 回复一条评论。
    pub async fn reply_to_comment(
        &self,
        comment_id: i64,
        body: String,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .reply_to_comment(comment_id, &body, &core_id, cancel)
                .await
        })
        .await
    }

    /// 修改一条代码评审评论的正文。
    pub async fn edit_review_comment(
        &self,
        comment_id: i64,
        body: String,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .edit_review_comment(comment_id, &body, &core_id, cancel)
                .await
        })
        .await
    }

    /// 删除一条代码评审评论。
    pub async fn delete_review_comment(
        &self,
        comment_id: i64,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .delete_review_comment(comment_id, &core_id, cancel)
                .await
        })
        .await
    }

    /// 回复一条代码评审评论（或指定讨论线程）。
    pub async fn reply_to_review_comment(
        &self,
        comment_id: i64,
        discussion_id: Option<String>,
        body: String,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .reply_to_review_comment(
                    comment_id,
                    discussion_id.as_deref(),
                    &body,
                    &core_id,
                    cancel,
                )
                .await
        })
        .await
    }

    /// 只修改请求描述。
    pub async fn update_description(
        &self,
        body: String,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.update_description(&body, &core_id, cancel).await
        })
        .await
    }

    /// 只修改请求标题。
    pub async fn update_title(
        &self,
        title: String,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.update_title(&title, &core_id, cancel).await
        })
        .await
    }

    /// 新建 Pull Request 或 Merge Request。
    pub async fn create_pull_request(
        &self,
        draft: FfiPullRequestDraft,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiPullRequest, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_draft: PullRequestDraft = draft.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .create_pull_request(&core_draft, cancel)
                .await
                .map(Into::into)
        })
        .await
    }

    /// 更新请求的标题、描述与目标分支。
    pub async fn update_pull_request(
        &self,
        id: FfiPullRequestId,
        title: String,
        body: String,
        target_branch: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .update_pull_request(&core_id, &title, &body, &target_branch, cancel)
                .await
        })
        .await
    }

    /// 关闭请求，不合并。
    pub async fn close_pull_request(
        &self,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.close_pull_request(&core_id, cancel).await
        })
        .await
    }

    /// 查询请求的合并选项与阻塞原因。
    pub async fn merge_options(
        &self,
        request: FfiPullRequest,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiPullRequestMergeOptions, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_request: PullRequest = request.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .merge_options(&core_request, cancel)
                .await
                .map(Into::into)
        })
        .await
    }

    /// 在托管服务上合并请求。
    pub async fn merge(
        &self,
        request: FfiPullRequest,
        method: FfiPullRequestMergeMethod,
        deletes_source_branch: bool,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiPullRequestMergeResult, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_request: PullRequest = request.into();
        let core_method: PullRequestMergeMethod = method.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .merge(&core_request, core_method, deletes_source_branch, cancel)
                .await
                .map(Into::into)
        })
        .await
    }

    /// 查询请求源分支是否允许删除。
    pub async fn can_delete_source_branch(
        &self,
        request: FfiPullRequest,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<bool, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_request: PullRequest = request.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.can_delete_source_branch(&core_request, cancel).await
        })
        .await
    }

    /// 读取项目里可用的全部标签。
    pub async fn labels(
        &self,
        project: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiPullRequestLabel>, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            let items = client.labels(&project, cancel).await?;
            Ok(items.into_iter().map(Into::into).collect())
        })
        .await
    }

    /// 在项目里新建一个标签。
    pub async fn create_label(
        &self,
        name: String,
        color: String,
        project: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.create_label(&name, &color, &project, cancel).await
        })
        .await
    }

    /// 给请求加上项目里已有的一个标签。
    pub async fn add_label(
        &self,
        name: String,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.add_label(&name, &core_id, cancel).await
        })
        .await
    }

    /// 从请求上去掉一个标签。
    pub async fn remove_label(
        &self,
        name: String,
        id: FfiPullRequestId,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_id: PullRequestId = id.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.remove_label(&name, &core_id, cancel).await
        })
        .await
    }

    /// 读取请求的 CI/CD 检查项与整体状态。
    pub async fn checks(
        &self,
        request: FfiPullRequest,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiPullRequestChecks, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_request: PullRequest = request.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.checks(&core_request, cancel).await.map(Into::into)
        })
        .await
    }

    /// 仅读取请求的 CI/CD 整体状态。
    pub async fn check_state(
        &self,
        request: FfiPullRequest,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Option<FfiPullRequestCheckState>, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_request: PullRequest = request.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            let state = client.check_state(&core_request, cancel).await?;
            Ok(state.map(Into::into))
        })
        .await
    }

    /// 读取并清理一项检查或作业的日志；无日志路径时返回 `None`。
    pub async fn log(
        &self,
        check: FfiPullRequestCheck,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Option<FfiPullRequestCheckLog>, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_check: PullRequestCheck = check.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            let log = client.log(&core_check, cancel).await?;
            Ok(log.map(Into::into))
        })
        .await
    }

    /// 读取 GitHub Actions 作业的步骤列表；无步骤路径时返回 `None`。
    pub async fn steps(
        &self,
        check: FfiPullRequestCheck,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Option<Vec<FfiPullRequestCheckStep>>, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_check: PullRequestCheck = check.into();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            let steps = client.steps(&core_check, cancel).await?;
            Ok(steps.map(|list| list.into_iter().map(Into::into).collect()))
        })
        .await
    }
}

/// GitHub 设备授权客户端 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiGitHubDeviceFlow {
    /// 底层跨平台设备授权流程实例。
    inner: Arc<GitHubDeviceFlow>,
}

#[uniffi::export]
impl FfiGitHubDeviceFlow {
    /// 创建 GitHub 设备授权客户端；未提供宿主等待器时使用默认 Tokio 定时器等待器。
    #[uniffi::constructor]
    pub fn new(
        client_id: String,
        runtime: Arc<FfiHostingRuntime>,
        sleeper: Option<Box<dyn FfiDeviceFlowSleeper>>,
    ) -> Arc<Self> {
        let transport = Arc::clone(runtime.inner.transport());

        let flow = match sleeper {
            Some(custom) => {
                let adapter: Arc<dyn DeviceFlowSleeper> =
                    Arc::new(FfiDeviceFlowSleeperAdapter::new(custom));

                GitHubDeviceFlow::with_sleeper(client_id, transport, adapter)
            }

            None => GitHubDeviceFlow::new(client_id, transport),
        };

        Arc::new(Self {
            inner: Arc::new(flow),
        })
    }

    /// 向 GitHub 申请一次性设备验证码。
    pub async fn start(
        &self,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiDeviceAuthorization, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |flow| async move {
            flow.start(cancel).await.map(Into::into)
        })
        .await
    }

    /// 按间隔轮询换取 OAuth 令牌。
    pub async fn token(
        &self,
        authorization: FfiDeviceAuthorization,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiOAuthToken, FfiHostingError> {
        let cancel = cancel_token.inner();
        let core_auth: DeviceAuthorization = authorization.into();

        run_hosting_task(Arc::clone(&self.inner), move |flow| async move {
            flow.token(&core_auth, cancel).await.map(Into::into)
        })
        .await
    }

    /// 使用刷新令牌换取新令牌。
    pub async fn refresh(
        &self,
        refresh_token: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiOAuthToken, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |flow| async move {
            flow.refresh(&refresh_token, cancel).await.map(Into::into)
        })
        .await
    }
}

/// 私有部署 GitLab OAuth 密码授权客户端 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiGitLabPasswordGrant {
    /// 底层跨平台 GitLab 密码授权客户端实例。
    inner: Arc<GitLabPasswordGrant>,
}

#[uniffi::export]
impl FfiGitLabPasswordGrant {
    /// 创建指向指定 GitLab 实例的密码授权客户端。
    #[uniffi::constructor]
    pub fn new(instance: FfiHostingInstance, runtime: Arc<FfiHostingRuntime>) -> Arc<Self> {
        let transport = Arc::clone(runtime.inner.transport());
        let grant = GitLabPasswordGrant::new(instance.into(), transport);

        Arc::new(Self {
            inner: Arc::new(grant),
        })
    }

    /// 使用用户名与密码换取 OAuth 令牌。
    pub async fn token(
        &self,
        username: String,
        password: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiOAuthToken, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |grant| async move {
            grant
                .token(&username, &password, cancel)
                .await
                .map(Into::into)
        })
        .await
    }

    /// 使用刷新令牌换取新令牌。
    pub async fn refresh(
        &self,
        refresh_token: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiOAuthToken, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |grant| async move {
            grant.refresh(&refresh_token, cancel).await.map(Into::into)
        })
        .await
    }
}

/// 将 `FfiHttpTransportPort` 回调接口适配为 `spooky_core::hosting::HttpTransport`。
struct FfiHttpTransportAdapter {
    /// 宿主侧提供的 HTTP 传输端口实现。
    inner: Box<dyn FfiHttpTransportPort>,

    /// 递增分配的请求编号序列。
    next_request_id: AtomicU64,
}

impl FfiHttpTransportAdapter {
    /// 使用宿主侧传输端口构造适配器。
    fn new(inner: Box<dyn FfiHttpTransportPort>) -> Self {
        Self {
            inner,
            next_request_id: AtomicU64::new(1),
        }
    }
}

impl HttpTransport for FfiHttpTransportAdapter {
    fn send(
        &self,
        request: HttpRequest,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send + '_>> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let ffi_request: FfiHttpRequest = request.into();

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            let (tx, rx) = oneshot::channel();
            let responder = Arc::new(FfiHttpTransportResponder {
                sender: Mutex::new(Some(tx)),
            });

            self.inner.send(request_id, ffi_request, responder);

            // 无论经 `CancelToken` 取消还是 Future 提前 drop，均由守卫在退出时触发一次取消。
            let mut cancel_guard = DropCancelGuard::new(|| self.inner.cancel(request_id));

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(HostingError::Cancelled),

                res = rx => {
                    cancel_guard.disarm();

                    match res {
                        Ok(result) => result,
                        Err(_) => Err(HostingError::Unreachable(
                            "http transport responder dropped".to_owned(),
                        )),
                    }
                }
            }
        })
    }
}

/// 将 `FfiTokenProvider` 回调接口适配为 `spooky_core::hosting::TokenProvider`。
struct FfiTokenProviderAdapter {
    /// 宿主侧提供的动态令牌提供方实现。
    inner: Box<dyn FfiTokenProvider>,

    /// 递增分配的请求编号序列。
    next_request_id: AtomicU64,
}

impl FfiTokenProviderAdapter {
    /// 使用宿主侧令牌提供方构造适配器。
    fn new(inner: Box<dyn FfiTokenProvider>) -> Self {
        Self {
            inner,
            next_request_id: AtomicU64::new(1),
        }
    }
}

impl TokenProvider for FfiTokenProviderAdapter {
    fn token(
        &self,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<String, HostingError>> + Send + '_>> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            let (tx, rx) = oneshot::channel();
            let responder = Arc::new(FfiTokenResponder {
                sender: Mutex::new(Some(tx)),
            });

            self.inner.fetch_token(request_id, responder);

            // 无论经 `CancelToken` 取消还是 Future 提前 drop，均由守卫在退出时触发一次取消。
            let mut cancel_guard = DropCancelGuard::new(|| self.inner.cancel(request_id));

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(HostingError::Cancelled),

                res = rx => {
                    cancel_guard.disarm();

                    match res {
                        Ok(result) => result,
                        Err(_) => Err(HostingError::Unauthorized(
                            "token provider responder dropped".to_owned(),
                        )),
                    }
                }
            }
        })
    }
}

/// 将 `FfiDeviceFlowSleeper` 回调接口适配为 `spooky_core::hosting::DeviceFlowSleeper`。
pub(crate) struct FfiDeviceFlowSleeperAdapter {
    /// 宿主侧提供的设备流等待器实现。
    inner: Box<dyn FfiDeviceFlowSleeper>,

    /// 递增分配的请求编号序列。
    next_request_id: AtomicU64,
}

impl FfiDeviceFlowSleeperAdapter {
    /// 使用宿主侧等待器构造适配器。
    pub(crate) fn new(inner: Box<dyn FfiDeviceFlowSleeper>) -> Self {
        Self {
            inner,
            next_request_id: AtomicU64::new(1),
        }
    }
}

impl DeviceFlowSleeper for FfiDeviceFlowSleeperAdapter {
    fn sleep(
        &self,
        duration: Duration,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), HostingError>> + Send + '_>> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let seconds = duration.as_secs_f64();

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            let (tx, rx) = oneshot::channel();
            let responder = Arc::new(FfiSleepResponder {
                sender: Mutex::new(Some(tx)),
            });

            self.inner.sleep(request_id, seconds, responder);

            // 无论经 `CancelToken` 取消还是 Future 提前 drop，均由守卫在退出时触发一次取消。
            let mut cancel_guard = DropCancelGuard::new(|| self.inner.cancel(request_id));

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(HostingError::Cancelled),

                res = rx => {
                    cancel_guard.disarm();

                    match res {
                        Ok(result) => result,
                        Err(_) => Err(HostingError::Cancelled),
                    }
                }
            }
        })
    }
}

/// 在异步等待提前退出（显式取消或 Future 被 drop）时兜底触发宿主取消回调的 RAII 守卫。
struct DropCancelGuard<F: FnOnce()> {
    /// 尚未解除的取消闭包；执行或解除后置为 `None` 以保证至多调用一次。
    cancel: Option<F>,
}

impl<F: FnOnce()> DropCancelGuard<F> {
    /// 使用待执行的取消闭包构造守卫。
    fn new(cancel: F) -> Self {
        Self {
            cancel: Some(cancel),
        }
    }

    /// 在正常收到宿主应答后解除取消回调。
    fn disarm(&mut self) {
        self.cancel = None;
    }
}

impl<F: FnOnce()> Drop for DropCancelGuard<F> {
    /// 若守卫未解除，则在析构时触发一次宿主取消回调。
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

/// 在共享 Tokio 运行时上调度托管异步任务，并统一映射返回值与调度异常。
async fn run_hosting_task<C, T, F, Fut>(context: Arc<C>, action: F) -> Result<T, FfiHostingError>
where
    C: Send + Sync + 'static,
    T: Send + 'static,
    F: FnOnce(Arc<C>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, HostingError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(context).await.map_err(Into::into) })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostingError::Incompatible {
                message: format!("hosting task failed: {error}"),
            })
        })
}

/// 幂等取走一次性应答通道发送端，恢复中毒互斥锁以确保清理安全。
fn take_sender<T>(mutex: &Mutex<Option<oneshot::Sender<T>>>) -> Option<oneshot::Sender<T>> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use tokio::sync::Notify;

    use super::*;

    /// 供三种 FFI 回调适配器复用的在途请求集合与取消计数状态。
    #[derive(Default)]
    struct MockPortState {
        /// 尚未收到应答或取消的在途请求编号集合。
        in_flight: Mutex<HashSet<u64>>,

        /// 每个请求编号累计收到的 `cancel` 回调次数。
        cancel_counts: Mutex<HashMap<u64, usize>>,
    }

    impl MockPortState {
        /// 登记一条新派发的在途请求。
        fn insert_in_flight(&self, request_id: u64) {
            self.in_flight
                .lock()
                .expect("in_flight lock")
                .insert(request_id);
        }

        /// 在请求完成回复时从在途集合移除记录。
        fn finish_in_flight(&self, request_id: u64) {
            self.in_flight
                .lock()
                .expect("in_flight lock")
                .remove(&request_id);
        }

        /// 记录一次取消回调并将请求从在途集合移除。
        fn record_cancel(&self, request_id: u64) {
            let mut counts = self.cancel_counts.lock().expect("cancel_counts lock");
            *counts.entry(request_id).or_insert(0) += 1;

            self.in_flight
                .lock()
                .expect("in_flight lock")
                .remove(&request_id);
        }

        /// 读取指定请求编号收到的取消次数。
        fn cancel_count(&self, request_id: u64) -> usize {
            self.cancel_counts
                .lock()
                .expect("cancel_counts lock")
                .get(&request_id)
                .copied()
                .unwrap_or(0)
        }

        /// 判断当前是否已无在途请求。
        fn is_empty(&self) -> bool {
            self.in_flight.lock().expect("in_flight lock").is_empty()
        }
    }

    /// 模拟宿主 `FfiHttpTransportPort` 以验证取消与在途任务清理。
    struct MockHttpTransportPort {
        /// 共享在途与取消计数状态。
        state: Arc<MockPortState>,

        /// 每次 `send` 调用时执行的测试脚本回调。
        on_send: Box<dyn Fn(u64, FfiHttpRequest, Arc<FfiHttpTransportResponder>) + Send + Sync>,
    }

    impl FfiHttpTransportPort for MockHttpTransportPort {
        fn send(
            &self,
            request_id: u64,
            request: FfiHttpRequest,
            responder: Arc<FfiHttpTransportResponder>,
        ) {
            self.state.insert_in_flight(request_id);
            (self.on_send)(request_id, request, responder);
        }

        fn cancel(&self, request_id: u64) {
            self.state.record_cancel(request_id);
        }
    }

    /// 模拟宿主 `FfiTokenProvider` 以验证提前 drop 时的取消清理。
    struct MockTokenProvider {
        /// 共享在途与取消计数状态。
        state: Arc<MockPortState>,

        /// 每次 `fetch_token` 调用时执行的测试脚本回调。
        on_fetch: Box<dyn Fn(u64, Arc<FfiTokenResponder>) + Send + Sync>,
    }

    impl FfiTokenProvider for MockTokenProvider {
        fn fetch_token(&self, request_id: u64, responder: Arc<FfiTokenResponder>) {
            self.state.insert_in_flight(request_id);
            (self.on_fetch)(request_id, responder);
        }

        fn cancel(&self, request_id: u64) {
            self.state.record_cancel(request_id);
        }
    }

    /// 模拟宿主 `FfiDeviceFlowSleeper` 以验证提前 drop 时的取消清理。
    struct MockDeviceFlowSleeper {
        /// 共享在途与取消计数状态。
        state: Arc<MockPortState>,

        /// 每次 `sleep` 调用时执行的测试脚本回调。
        on_sleep: Box<dyn Fn(u64, f64, Arc<FfiSleepResponder>) + Send + Sync>,
    }

    impl FfiDeviceFlowSleeper for MockDeviceFlowSleeper {
        fn sleep(&self, request_id: u64, seconds: f64, responder: Arc<FfiSleepResponder>) {
            self.state.insert_in_flight(request_id);
            (self.on_sleep)(request_id, seconds, responder);
        }

        fn cancel(&self, request_id: u64) {
            self.state.record_cancel(request_id);
        }
    }

    #[test]
    fn error_round_trip_preserves_all_variants() {
        let cases = vec![
            HostingError::Unauthorized("u".to_owned()),
            HostingError::Forbidden("f".to_owned()),
            HostingError::RateLimited {
                reset_epoch_secs: Some(123.5),
                message: "rl".to_owned(),
            },
            HostingError::NotFound("nf".to_owned()),
            HostingError::Rejected {
                status: 422,
                message: "rej".to_owned(),
            },
            HostingError::MergeConflict("mc".to_owned()),
            HostingError::MergeFailed("mf".to_owned()),
            HostingError::Server {
                status: 502,
                message: "srv".to_owned(),
            },
            HostingError::Unreachable("unr".to_owned()),
            HostingError::UntrustedCertificate("cert".to_owned()),
            HostingError::Incompatible("inc".to_owned()),
            HostingError::AuthorizationExpired,
            HostingError::AuthorizationDenied,
            HostingError::DifferentUser("du".to_owned()),
            HostingError::PasswordRejected("pr".to_owned()),
            HostingError::ClientCredentialsRequired("cc".to_owned()),
            HostingError::PasswordGrantUnsupported("pgu".to_owned()),
            HostingError::Cancelled,
            HostingError::ProviderOpaque {
                request_id: 42,
                message: "opaque".to_owned(),
            },
        ];

        assert_eq!(cases.len(), 19);

        for core_err in cases {
            let ffi_err = FfiHostingError::from(core_err.clone());
            assert_eq!(ffi_err.to_string(), core_err.to_string());
            let round_tripped = HostingError::from(ffi_err);
            assert_eq!(round_tripped, core_err);
        }
    }

    #[test]
    fn sensitive_debug_outputs_redact_tokens_and_codes() {
        let token = FfiOAuthToken {
            access_token: "secret-at".to_owned(),
            refresh_token: Some("secret-rt".to_owned()),
            expires_at_epoch_secs: Some(1000.0),
        };
        let token_debug = format!("{token:?}");
        assert!(!token_debug.contains("secret-at"));
        assert!(!token_debug.contains("secret-rt"));

        let auth = FfiDeviceAuthorization {
            device_code: "secret-dc".to_owned(),
            user_code: "ABCD-1234".to_owned(),
            verification_url: "https://github.com/login/device".to_owned(),
            interval: 5,
            expires_at_epoch_secs: 2000.0,
        };
        let auth_debug = format!("{auth:?}");
        assert!(!auth_debug.contains("secret-dc"));
    }

    #[tokio::test]
    async fn responders_are_idempotent() {
        let (tx, rx) = oneshot::channel();
        let responder = FfiTokenResponder {
            sender: Mutex::new(Some(tx)),
        };

        responder.succeed("first".to_owned());
        responder.succeed("second".to_owned());
        assert_eq!(rx.await.expect("receive token"), Ok("first".to_owned()));

        let (tx, rx) = oneshot::channel();
        let sleeper = FfiSleepResponder {
            sender: Mutex::new(Some(tx)),
        };

        sleeper.complete();
        sleeper.fail(FfiHostingError::Cancelled);
        assert_eq!(rx.await.expect("receive sleep"), Ok(()));
    }

    #[tokio::test]
    async fn http_transport_concurrent_failure_cancels_dropped_in_flight_request() {
        let state = Arc::new(MockPortState::default());
        let first_dispatched = Arc::new(Notify::new());
        let pending_responders = Arc::new(Mutex::new(Vec::new()));
        let first_id = Arc::new(AtomicU64::new(0));
        let second_id = Arc::new(AtomicU64::new(0));

        let port = MockHttpTransportPort {
            state: Arc::clone(&state),
            on_send: Box::new({
                let state = Arc::clone(&state);
                let first_dispatched = Arc::clone(&first_dispatched);
                let pending_responders = Arc::clone(&pending_responders);
                let first_id = Arc::clone(&first_id);
                let second_id = Arc::clone(&second_id);

                move |request_id, request, responder| {
                    if request.url == "https://example.test/first" {
                        first_id.store(request_id, Ordering::Release);
                        pending_responders
                            .lock()
                            .expect("pending_responders lock")
                            .push(responder);
                        first_dispatched.notify_one();
                        return;
                    }

                    second_id.store(request_id, Ordering::Release);

                    let state = Arc::clone(&state);
                    let first_dispatched = Arc::clone(&first_dispatched);

                    // 等待第一条请求已进入在途状态后再让第二条请求失败，触发 `try_join!` 提前 drop 第一条 Future。
                    tokio::spawn(async move {
                        first_dispatched.notified().await;
                        state.finish_in_flight(request_id);
                        responder.fail(FfiHostingError::Cancelled);
                    });
                }
            }),
        };

        let adapter = FfiHttpTransportAdapter::new(Box::new(port));
        let cancel = CancelToken::new();

        let result = tokio::try_join!(
            adapter.send(
                HttpRequest::new("https://example.test/first", true),
                cancel.clone(),
            ),
            adapter.send(
                HttpRequest::new("https://example.test/second", true),
                cancel.clone(),
            ),
        );

        assert_eq!(result, Err(HostingError::Cancelled));
        assert!(!cancel.is_cancelled());
        assert_eq!(state.cancel_count(first_id.load(Ordering::Acquire)), 1);
        assert_eq!(state.cancel_count(second_id.load(Ordering::Acquire)), 0);
        assert!(state.is_empty());
    }

    #[tokio::test]
    async fn http_transport_explicit_cancel_triggers_single_cancel_and_clears_in_flight() {
        let state = Arc::new(MockPortState::default());
        let dispatched = Arc::new(Notify::new());
        let pending_responders = Arc::new(Mutex::new(Vec::new()));
        let captured_id = Arc::new(AtomicU64::new(0));

        let port = MockHttpTransportPort {
            state: Arc::clone(&state),
            on_send: Box::new({
                let dispatched = Arc::clone(&dispatched);
                let pending_responders = Arc::clone(&pending_responders);
                let captured_id = Arc::clone(&captured_id);

                move |request_id, _, responder| {
                    captured_id.store(request_id, Ordering::Release);
                    pending_responders
                        .lock()
                        .expect("pending_responders lock")
                        .push(responder);
                    dispatched.notify_one();
                }
            }),
        };

        let adapter = FfiHttpTransportAdapter::new(Box::new(port));
        let cancel = CancelToken::new();
        let cancel_trigger = cancel.clone();

        let (result, ()) = tokio::join!(
            adapter.send(HttpRequest::new("https://example.test/slow", true), cancel),
            async move {
                dispatched.notified().await;
                cancel_trigger.cancel();
            },
        );

        assert_eq!(result, Err(HostingError::Cancelled));
        assert_eq!(state.cancel_count(captured_id.load(Ordering::Acquire)), 1);
        assert!(state.is_empty());
    }

    #[tokio::test]
    async fn http_transport_normal_completion_never_cancels_and_clears_in_flight() {
        let state = Arc::new(MockPortState::default());
        let captured_id = Arc::new(AtomicU64::new(0));

        let port = MockHttpTransportPort {
            state: Arc::clone(&state),
            on_send: Box::new({
                let state = Arc::clone(&state);
                let captured_id = Arc::clone(&captured_id);

                move |request_id, _, responder| {
                    captured_id.store(request_id, Ordering::Release);

                    let state = Arc::clone(&state);

                    tokio::spawn(async move {
                        state.finish_in_flight(request_id);
                        responder.succeed(FfiHttpResponse {
                            status_code: 200,
                            headers: Vec::new(),
                            body: b"ok".to_vec(),
                        });
                    });
                }
            }),
        };

        let adapter = FfiHttpTransportAdapter::new(Box::new(port));
        let result = adapter
            .send(
                HttpRequest::new("https://example.test/ok", true),
                CancelToken::new(),
            )
            .await;

        assert_eq!(
            result,
            Ok(HttpResponse::new(200, Vec::new(), b"ok".to_vec())),
        );
        assert_eq!(state.cancel_count(captured_id.load(Ordering::Acquire)), 0);
        assert!(state.is_empty());
    }

    #[tokio::test]
    async fn token_provider_early_drop_triggers_single_cancel_and_clears_in_flight() {
        let state = Arc::new(MockPortState::default());
        let first_dispatched = Arc::new(Notify::new());
        let pending_responders = Arc::new(Mutex::new(Vec::new()));
        let call_index = Arc::new(AtomicU64::new(0));
        let first_id = Arc::new(AtomicU64::new(0));
        let second_id = Arc::new(AtomicU64::new(0));

        let provider = MockTokenProvider {
            state: Arc::clone(&state),
            on_fetch: Box::new({
                let state = Arc::clone(&state);
                let first_dispatched = Arc::clone(&first_dispatched);
                let pending_responders = Arc::clone(&pending_responders);
                let call_index = Arc::clone(&call_index);
                let first_id = Arc::clone(&first_id);
                let second_id = Arc::clone(&second_id);

                move |request_id, responder| {
                    if call_index.fetch_add(1, Ordering::AcqRel) == 0 {
                        first_id.store(request_id, Ordering::Release);
                        pending_responders
                            .lock()
                            .expect("pending_responders lock")
                            .push(responder);
                        first_dispatched.notify_one();
                        return;
                    }

                    second_id.store(request_id, Ordering::Release);

                    let state = Arc::clone(&state);
                    let first_dispatched = Arc::clone(&first_dispatched);

                    tokio::spawn(async move {
                        first_dispatched.notified().await;
                        state.finish_in_flight(request_id);
                        responder.fail(FfiHostingError::Cancelled);
                    });
                }
            }),
        };

        let adapter = FfiTokenProviderAdapter::new(Box::new(provider));
        let cancel = CancelToken::new();

        let first = adapter.token(cancel.clone());
        let second = adapter.token(cancel.clone());
        let result = tokio::try_join!(first, second);

        assert_eq!(result, Err(HostingError::Cancelled));
        assert!(!cancel.is_cancelled());
        assert_eq!(state.cancel_count(first_id.load(Ordering::Acquire)), 1);
        assert_eq!(state.cancel_count(second_id.load(Ordering::Acquire)), 0);
        assert!(state.is_empty());
    }

    #[tokio::test]
    async fn device_flow_sleeper_early_drop_triggers_single_cancel_and_clears_in_flight() {
        let state = Arc::new(MockPortState::default());
        let dispatched = Arc::new(Notify::new());
        let pending_responders = Arc::new(Mutex::new(Vec::new()));
        let captured_id = Arc::new(AtomicU64::new(0));

        let sleeper = MockDeviceFlowSleeper {
            state: Arc::clone(&state),
            on_sleep: Box::new({
                let dispatched = Arc::clone(&dispatched);
                let pending_responders = Arc::clone(&pending_responders);
                let captured_id = Arc::clone(&captured_id);

                move |request_id, _, responder| {
                    captured_id.store(request_id, Ordering::Release);
                    pending_responders
                        .lock()
                        .expect("pending_responders lock")
                        .push(responder);
                    dispatched.notify_one();
                }
            }),
        };

        let adapter = FfiDeviceFlowSleeperAdapter::new(Box::new(sleeper));

        // 第一分支挂起并完成派发通知后，由 `select!` 主动 drop 等待中的 `sleep` Future。
        tokio::select! {
            biased;

            result = adapter.sleep(Duration::from_secs(60), CancelToken::new()) => {
                panic!("sleep should stay pending until dropped: {result:?}");
            }

            () = dispatched.notified() => {}
        }

        assert_eq!(state.cancel_count(captured_id.load(Ordering::Acquire)), 1);
        assert!(state.is_empty());
    }
}
