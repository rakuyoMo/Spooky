//! 跨平台托管服务模块：HTTP 传输、托管 API 客户端核心、Pull Request / Merge Request 与账号认证。

pub mod auth;
pub mod check_log;
pub mod checks;
pub mod client;
pub mod encoding;
pub mod error;
pub mod github;
pub mod gitlab;
pub mod gitlab_diff;
pub mod gitlab_merge;
pub mod http;
pub mod iso8601;
pub mod pull_request_types;
pub mod pull_requests;
pub mod repo_pull_requests;
pub mod runtime;
pub mod types;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pr_tests;

pub use auth::{DeviceFlowSleeper, GitHubDeviceFlow, GitLabPasswordGrant, TokioDeviceFlowSleeper};
pub use check_log::{PullRequestCheckLog, clean_check_log};
pub use client::{HostingClient, StaticTokenProvider, TokenProvider};
pub use encoding::{
    build_api_url, encoded_segment, form_body, github_repository_path, gitlab_project_path,
    percent_decode_utf8,
};
pub use error::{HostingError, classify_status, message_in, next_page};
pub use gitlab_diff::extract_diff_hunk;
pub use http::{HttpRequest, HttpResponse, HttpTransport, ReqwestHttpTransport};
pub use iso8601::parse_iso8601_epoch_secs;
pub use pull_request_types::{
    PullRequest, PullRequestBranch, PullRequestCheck, PullRequestCheckState, PullRequestCheckStep,
    PullRequestChecks, PullRequestCodeLocation, PullRequestComment, PullRequestConflictStatus,
    PullRequestDiffSide, PullRequestDiscussion, PullRequestDraft, PullRequestEvent,
    PullRequestEventKind, PullRequestId, PullRequestLabel, PullRequestMergeBlock,
    PullRequestMergeMethod, PullRequestMergeOptions, PullRequestMergeResult, PullRequestPage,
    PullRequestReviewState, PullRequestReviewThread, PullRequestState, normalize_label_color,
};
pub use repo_pull_requests::{
    PullRequestRepositoryError, checkout, comparison_base, fetch_head, has_commit, head_reference,
    preview_merge,
};
pub use runtime::HostingRuntime;
pub use types::{
    DeviceAuthorization, HostingAuthentication, HostingInstance, HostingIssue, HostingOwner,
    HostingRepository, HostingService, HostingUser, HostingVisibility, OAuthToken,
};
