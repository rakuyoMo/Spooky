//! 托管服务领域基础类型定义。

use std::fmt;

use url::Url;

use super::encoding::percent_decode_utf8;

/// 支持的托管服务：GitHub 使用 Pull Request，GitLab 使用 Merge Request。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostingService {
    /// `github.com`。
    GitHub,

    /// `gitlab.com` 或私有部署的 GitLab。
    GitLab,
}

impl HostingService {
    /// 当前托管服务的评论是否支持回复：GitLab 支持，GitHub 不支持。
    pub fn supports_comment_replies(self) -> bool {
        self == Self::GitLab
    }
}

/// 托管服务实例：由服务类型与网页根地址（不含末尾 `/`）组成。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostingInstance {
    /// 所属托管服务类型。
    pub service: HostingService,

    /// 实例网页根地址，例如 `https://git.example.com:8443/gitlab`。
    pub web_url: String,
}

impl HostingInstance {
    /// 创建 `github.com` 实例。
    pub fn github() -> Self {
        Self {
            service: HostingService::GitHub,
            web_url: "https://github.com".to_owned(),
        }
    }

    /// 创建 `gitlab.com` 实例。
    pub fn gitlab_com() -> Self {
        Self {
            service: HostingService::GitLab,
            web_url: "https://gitlab.com".to_owned(),
        }
    }

    /// REST API 根地址：GitHub 固定为 `https://api.github.com`，GitLab 为 `web_url` 去掉末尾 `/` 后拼接 `/api/v4`。
    pub fn api_url(&self) -> String {
        match self.service {
            HostingService::GitHub => "https://api.github.com".to_owned(),

            HostingService::GitLab => {
                format!("{}/api/v4", self.web_url.trim_end_matches('/'))
            }
        }
    }

    /// 用于界面列表与提示中的显示地址：主机名 + 可选 `:port` + 去掉末尾 `/` 的路径。
    pub fn display_name(&self) -> String {
        let Ok(parsed) = Url::parse(&self.web_url) else {
            return self.web_url.clone();
        };

        let host = parsed.host_str().unwrap_or("");
        let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        let raw_path = parsed.path().trim_end_matches('/');
        let decoded_path = percent_decode_utf8(raw_path).unwrap_or_else(|| raw_path.to_owned());

        format!("{host}{port}{decoded_path}")
    }
}

/// 托管账号的认证方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostingAuthentication {
    /// 浏览器设备流授权获得的 OAuth 令牌。
    OAuth,

    /// 用户在托管服务上创建的个人访问令牌。
    PersonalAccessToken,

    /// 私有部署 GitLab 通过用户名与密码换取的 OAuth 令牌。
    Password,
}

/// 托管服务的 OAuth 令牌，包含访问令牌、可选刷新令牌及到期时间（Unix 秒）。
#[derive(Clone, PartialEq)]
pub struct OAuthToken {
    /// 接口请求使用的访问令牌。
    pub access_token: String,

    /// 续期使用的刷新令牌；未下发时为 `None`。
    pub refresh_token: Option<String>,

    /// 访问令牌到期的 Unix 时间戳（秒）；未下发有效期时为 `None`。
    pub expires_at_epoch_secs: Option<f64>,
}

impl OAuthToken {
    /// 判断在指定时间 `now_epoch_secs` 是否需要预先续期：距到期不足 60 秒且存在刷新令牌时返回 `true`。
    pub fn needs_refresh_at(&self, now_epoch_secs: f64) -> bool {
        match (self.expires_at_epoch_secs, &self.refresh_token) {
            (Some(expires_at), Some(_)) => (expires_at - now_epoch_secs) < 60.0,
            _ => false,
        }
    }
}

impl fmt::Debug for OAuthToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OAuthToken")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at_epoch_secs", &self.expires_at_epoch_secs)
            .finish()
    }
}

/// 托管服务用户信息。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostingUser {
    /// 登录用户名。
    pub username: String,

    /// 用户显示名；未设置或接口未返回时为 `None`。
    pub name: Option<String>,

    /// 用户头像地址；未提供时为 `None`。
    pub avatar_url: Option<String>,
}

/// 可用于新建仓库的所有者（个人账号、GitHub 组织或 GitLab 命名空间）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostingOwner {
    /// GitHub 为登录名，GitLab 为命名空间编号字符串。
    pub id: String,

    /// 用于显示与拼接项目路径的名称或完整路径。
    pub path: String,

    /// 是否为当前账号本人。
    pub is_user: bool,
}

/// 新建远端仓库的可见性级别；`Internal` 仅 GitLab 支持。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostingVisibility {
    /// 仅成员可见。
    Private,

    /// 实例内已登录用户可见。
    Internal,

    /// 所有人可见。
    Public,
}

impl HostingVisibility {
    /// 返回与托管 API 协议对应的可见性字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Internal => "internal",
            Self::Public => "public",
        }
    }
}

/// 新建成功的远端仓库摘要信息。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostingRepository {
    /// 完整项目路径，例如 `owner/repo`。
    pub project: String,

    /// 网页地址。
    pub web_url: Option<String>,

    /// HTTPS 克隆地址。
    pub https_url: String,
}

/// 托管服务中处于打开状态的 Issue 摘要。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostingIssue {
    /// 项目内 Issue 编号（GitHub 为 `number`，GitLab 为 `iid`）。
    pub number: i64,

    /// Issue 标题。
    pub title: String,
}

/// GitHub 设备授权流程返回的一次性授权信息。
#[derive(Clone, PartialEq)]
pub struct DeviceAuthorization {
    /// 轮询换取令牌时提交给 GitHub 的设备码。
    pub device_code: String,

    /// 用户在网页端输入的验证码，例如 `WDJB-MJHT`。
    pub user_code: String,

    /// 用户打开的验证页面 URL。
    pub verification_url: String,

    /// 两次轮询之间的最小间隔秒数。
    pub interval: i64,

    /// 验证码过期时间的 Unix 时间戳（秒）。
    pub expires_at_epoch_secs: f64,
}

impl fmt::Debug for DeviceAuthorization {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DeviceAuthorization")
            .field("device_code", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("verification_url", &self.verification_url)
            .field("interval", &self.interval)
            .field("expires_at_epoch_secs", &self.expires_at_epoch_secs)
            .finish()
    }
}

/// 原始 API 响应体与分页下一页页码。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawHostingResponse {
    /// 原始响应字节。
    pub body: Vec<u8>,

    /// 解析 `Link` 响应头得到的下一页页码；无下一页时为 `None`。
    pub next_page: Option<i64>,
}
