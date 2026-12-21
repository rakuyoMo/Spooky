//! 跨平台托管服务模块：HTTP 传输、托管 API 客户端核心与 GitHub / GitLab 账号认证。

pub mod auth;
pub mod client;
pub mod encoding;
pub mod error;
pub mod http;
pub mod runtime;
pub mod types;

#[cfg(test)]
mod tests;

pub use auth::{DeviceFlowSleeper, GitHubDeviceFlow, GitLabPasswordGrant, TokioDeviceFlowSleeper};
pub use client::{HostingClient, StaticTokenProvider, TokenProvider};
pub use encoding::{
    build_api_url, encoded_segment, form_body, github_repository_path, gitlab_project_path,
    percent_decode_utf8,
};
pub use error::{HostingError, classify_status, message_in, next_page};
pub use http::{HttpRequest, HttpResponse, HttpTransport, ReqwestHttpTransport};
pub use runtime::HostingRuntime;
pub use types::{
    DeviceAuthorization, HostingAuthentication, HostingInstance, HostingIssue, HostingOwner,
    HostingRepository, HostingService, HostingUser, HostingVisibility, OAuthToken,
    RawHostingResponse,
};
