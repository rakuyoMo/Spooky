//! 跨平台托管服务运行时、REST API 客户端、认证流程与 HTTP 回调端口的 UniFFI 导出层。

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
    HostingVisibility, HttpRequest, HttpResponse, HttpTransport, OAuthToken, RawHostingResponse,
    StaticTokenProvider, TokenProvider, encoded_segment, github_repository_path,
    gitlab_project_path,
};
use spooky_core::runtime::CancelToken;
use tokio::sync::oneshot;

use crate::runtime::FfiCancelToken;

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

/// 原始 API 响应体与分页下一页页码的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRawHostingResponse {
    /// 原始响应字节。
    pub body: Vec<u8>,

    /// 解析 `Link` 响应头得到的下一页页码；无下一页时为 `None`。
    pub next_page: Option<i64>,
}

impl From<RawHostingResponse> for FfiRawHostingResponse {
    fn from(response: RawHostingResponse) -> Self {
        Self {
            body: response.body,
            next_page: response.next_page,
        }
    }
}

/// URL 查询参数键值对的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiQueryItem {
    /// 查询参数名称。
    pub name: String,

    /// 查询参数值。
    pub value: String,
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

/// 托管服务 REST API 客户端 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiHostingClient {
    /// 底层跨平台托管客户端实例。
    inner: Arc<HostingClient>,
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

    /// 读取纯文本响应体（如作业日志）。
    pub async fn text(
        &self,
        path: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<String, FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.text(&path, cancel).await
        })
        .await
    }

    /// 临时原始请求通道：执行完整的令牌注入、GitLab 编号回退与状态分类，返回原始响应体与下一页页码。
    pub async fn raw_send(
        &self,
        method: String,
        path: String,
        query: Vec<FfiQueryItem>,
        body: Option<Vec<u8>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRawHostingResponse, FfiHostingError> {
        let cancel = cancel_token.inner();
        let pairs: Vec<(String, String)> = query
            .into_iter()
            .map(|item| (item.name, item.value))
            .collect();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client
                .raw_send(&method, &path, &pairs, body, cancel)
                .await
                .map(Into::into)
        })
        .await
    }

    /// 临时无返回值原始请求通道：执行请求并校验 2xx 状态码。
    pub async fn raw_perform(
        &self,
        method: String,
        path: String,
        body: Option<Vec<u8>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let cancel = cancel_token.inner();

        run_hosting_task(Arc::clone(&self.inner), move |client| async move {
            client.raw_perform(&method, &path, body, cancel).await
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

/// 对单个路径段执行严格百分号编码：仅保留 `A-Za-z0-9-._~`，其余 UTF-8 字节转为大写 `%XX`。
#[uniffi::export]
pub fn hosting_encoded_segment(text: String) -> String {
    encoded_segment(&text)
}

/// 构造 GitHub 仓库 API 路径：`repos/<owner>/<repo>`。
#[uniffi::export]
pub fn hosting_github_repository_path(project: String) -> String {
    github_repository_path(&project)
}

/// 构造 GitLab 项目 API 路径：`projects/<转义后的完整路径>`。
#[uniffi::export]
pub fn hosting_gitlab_project_path(project: String) -> String {
    gitlab_project_path(&project)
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

            tokio::select! {
                biased;

                () = cancel.cancelled() => {
                    self.inner.cancel(request_id);
                    Err(HostingError::Cancelled)
                }

                res = rx => match res {
                    Ok(result) => result,
                    Err(_) => Err(HostingError::Unreachable(
                        "http transport responder dropped".to_owned(),
                    )),
                },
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

            tokio::select! {
                biased;

                () = cancel.cancelled() => {
                    self.inner.cancel(request_id);
                    Err(HostingError::Cancelled)
                }

                res = rx => match res {
                    Ok(result) => result,
                    Err(_) => Err(HostingError::Unauthorized(
                        "token provider responder dropped".to_owned(),
                    )),
                },
            }
        })
    }
}

/// 将 `FfiDeviceFlowSleeper` 回调接口适配为 `spooky_core::hosting::DeviceFlowSleeper`。
struct FfiDeviceFlowSleeperAdapter {
    /// 宿主侧提供的设备流等待器实现。
    inner: Box<dyn FfiDeviceFlowSleeper>,

    /// 递增分配的请求编号序列。
    next_request_id: AtomicU64,
}

impl FfiDeviceFlowSleeperAdapter {
    /// 使用宿主侧等待器构造适配器。
    fn new(inner: Box<dyn FfiDeviceFlowSleeper>) -> Self {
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

            tokio::select! {
                biased;

                () = cancel.cancelled() => {
                    self.inner.cancel(request_id);
                    Err(HostingError::Cancelled)
                }

                res = rx => match res {
                    Ok(result) => result,
                    Err(_) => Err(HostingError::Cancelled),
                },
            }
        })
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
    use super::*;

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
    fn sensitive_debug_outputs_and_path_helpers() {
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

        assert_eq!(
            hosting_encoded_segment("group/子 组+x".to_owned()),
            "group%2F%E5%AD%90%20%E7%BB%84%2Bx"
        );
        assert_eq!(
            hosting_github_repository_path("owner/repo".to_owned()),
            "repos/owner/repo"
        );
        assert_eq!(
            hosting_gitlab_project_path("group/sub/repo".to_owned()),
            "projects/group%2Fsub%2Frepo"
        );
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
}
