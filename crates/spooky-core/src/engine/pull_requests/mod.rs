//! Pull Request / Merge Request 状态机、CI 检查轮询、讨论时间线与新建表单无头引擎。

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::git::GitExecutionError;
use crate::hosting::{HostingError, PullRequestRepositoryError};
use crate::references::ReferenceError;
use crate::runtime::CancelToken;

use super::operation::OperationDescriptor;
use super::wire::EngineRepositoryLocation;

pub mod checks;
pub mod conversation;
pub mod create_form;
pub mod state;

pub use checks::{
    CheckReading, PullRequestChecksEventSink, PullRequestChecksSnapshot,
    PullRequestChecksStateEngine,
};
pub use conversation::{
    AnchoredReviewThreads, ConversationItemKey, DiffHunkAnchorInput, DiffHunkLineNumber,
    DiffSnippetRow, DiffSnippetRowKind, HunkAnchoredThreads, MentionTrigger,
    PullRequestCommitGroup, PullRequestConversationEventSink, PullRequestConversationSnapshot,
    PullRequestConversationStateEngine, PullRequestTimelineEntry, PullRequestTimelineEventGroup,
    ReviewFileRef, anchor_thread_indices_packed, anchor_threads_to_hunks, build_timeline,
    build_timeline_packed, detect_mention, file_review_comment_counts,
    file_review_comment_counts_packed, group_commits_by_day, group_commits_by_day_with_tz_offset,
    group_timeline_events, group_timeline_events_packed, match_mentions,
    matching_thread_indices_packed, matching_threads_for_file, mention_candidates,
    parse_diff_snippet, threads_matching_hunk,
};
pub use create_form::{
    CreatePullRequestBranchInput, CreatePullRequestBranchUpdateOutcome,
    CreatePullRequestComparisonTicket, CreatePullRequestDuplicateTicket,
    CreatePullRequestFormEngine, CreatePullRequestFormSnapshot, DuplicatePullRequestState,
    MergeConflictPreviewState, can_submit_form, conflict_preview_state_from_merge_preview,
    is_identical_branches, remote_object_id_in_references,
};
pub use state::{
    ConflictReading, PullRequestDetailPage, PullRequestRemotesChangeAction,
    PullRequestStateEventSink, PullRequestStateSnapshot, RepositoryPullRequestStateEngine,
    accounts_change_requires_reload, can_check_out_pull_request, can_edit_description,
    can_edit_labels, can_edit_pull_request, can_edit_title, can_modify_comment, can_reply,
    effective_conflict_status_for,
};

/// 跨平台 PR / CI 状态机的时间源抽象，避免在核心逻辑中硬编码墙钟 `SystemTime::now()`。
pub trait PrClock: Send + Sync {
    /// 返回当前 Unix 纪元秒数。
    fn now_unix_secs(&self) -> f64;
}

/// 生产默认系统时钟。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemPrClock;

impl PrClock for SystemPrClock {
    fn now_unix_secs(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0)
    }
}

/// CI 轮询可取消延时抽象：到期返回 `true`，被取消返回 `false`。
pub trait PrPollSleeper: Send + Sync {
    /// 异步等待指定秒数，期间随时响应取消令牌立即返回 `false`。
    fn sleep<'a>(
        &'a self,
        secs: u64,
        cancel: &'a CancelToken,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
}

/// 生产默认 Tokio 轮询延时器。
#[derive(Debug, Default, Clone, Copy)]
pub struct TokioPrPollSleeper;

impl PrPollSleeper for TokioPrPollSleeper {
    fn sleep<'a>(
        &'a self,
        secs: u64,
        cancel: &'a CancelToken,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return false;
            }

            tokio::select! {
                biased;

                () = cancel.cancelled() => false,
                () = tokio::time::sleep(Duration::from_secs(secs)) => !cancel.is_cancelled(),
            }
        })
    }
}

/// 错误界面的统一结构化大类（与 Swift `FailureKind` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoreFailureKind {
    /// 网络或服务器连接错误。
    Connection,

    /// Git 命令以非预期退出码失败。
    Git,

    /// 输出格式解析失败。
    Output,

    /// 用户主动取消或授权中止。
    Cancelled,

    /// 版本或 API 不兼容。
    Version,

    /// 仓库或托管资源状态不满足操作前提。
    Repository,

    /// 认证、权限、限流、服务端故障或本地环境失败。
    Environment,
}

/// 托管与仓库操作的结构化失败原因（与 Swift `FailureReason.Hosting` 对齐）。
#[derive(Debug, Clone, PartialEq)]
pub enum PullRequestFailureReason {
    /// 令牌无效、过期或已撤销。
    Unauthorized,

    /// 缺少访问权限。
    Forbidden,

    /// 触发服务端速率限制，携带可选解除时刻（Unix 秒）。
    RateLimited {
        /// 限制解除时刻（Unix 秒）。
        reset_epoch_secs: Option<f64>,
    },

    /// 目标资源不存在或不可见。
    NotFound,

    /// 服务端因业务校验拒绝请求。
    Rejected,

    /// 合并接口报告代码冲突。
    MergeConflict,

    /// 合并接口返回失败。
    MergeFailed,

    /// 服务端 5xx 内部错误。
    Server,

    /// 托管服务不可达或网络错误。
    Unreachable,

    /// TLS 证书不受信任。
    Certificate,

    /// 托管实例 API 不兼容或响应无法解析。
    Incompatible,

    /// 设备授权验证码已过期。
    AuthorizationExpired,

    /// 用户拒绝授权。
    AuthorizationDenied,

    /// 重新认证得到的账号与原账号不同。
    DifferentUser,

    /// GitLab 密码授权被拒。
    PasswordRejected,

    /// 实例要求 OAuth 客户端凭据。
    ClientCredentialsRequired,

    /// 实例不支持密码授权方式。
    PasswordGrantUnsupported,

    /// 操作被协作取消。
    Cancelled,

    /// 底层 Git / 引用操作或宿主不透明错误。
    Other,
}

/// 无头核心层结构化失败模型（对应 Swift `CoreFailure` 的跨平台投影）。
#[derive(Debug, Clone, PartialEq)]
pub struct CoreFailure {
    /// 错误类别。
    pub kind: CoreFailureKind,

    /// 结构化错误原因。
    pub reason: PullRequestFailureReason,

    /// 补充的原始诊断信息（非本地化原文）。
    pub diagnostic: Option<String>,

    /// 关联的仓库位置（若有）。
    pub location: Option<EngineRepositoryLocation>,

    /// 原始托管错误（来自托管 API 时保留，供 UI 判断是否提示重新认证）。
    pub hosting_error: Option<HostingError>,
}

/// 将 `HostingError` 统一映射为与 Swift `CoreFailure.classify(_:)` 语义一致的 `CoreFailure`。
pub fn hosting_error_to_core_failure(
    error: &HostingError,
    location: Option<EngineRepositoryLocation>,
) -> CoreFailure {
    let (kind, reason, diagnostic) = match error {
        HostingError::Unauthorized(message) => (
            CoreFailureKind::Environment,
            PullRequestFailureReason::Unauthorized,
            Some(message.clone()),
        ),

        HostingError::Forbidden(message) => (
            CoreFailureKind::Environment,
            PullRequestFailureReason::Forbidden,
            Some(message.clone()),
        ),

        HostingError::RateLimited {
            reset_epoch_secs,
            message,
        } => (
            CoreFailureKind::Environment,
            PullRequestFailureReason::RateLimited {
                reset_epoch_secs: *reset_epoch_secs,
            },
            Some(message.clone()),
        ),

        HostingError::NotFound(message) => (
            CoreFailureKind::Repository,
            PullRequestFailureReason::NotFound,
            Some(message.clone()),
        ),

        HostingError::Rejected { status, message } => (
            CoreFailureKind::Repository,
            PullRequestFailureReason::Rejected,
            Some(format!("HTTP {status}\n{message}")),
        ),

        HostingError::MergeConflict(message) => (
            CoreFailureKind::Repository,
            PullRequestFailureReason::MergeConflict,
            Some(message.clone()),
        ),

        HostingError::MergeFailed(message) => (
            CoreFailureKind::Repository,
            PullRequestFailureReason::MergeFailed,
            Some(message.clone()),
        ),

        HostingError::Server { status, message } => (
            CoreFailureKind::Environment,
            PullRequestFailureReason::Server,
            Some(format!("HTTP {status}\n{message}")),
        ),

        HostingError::Unreachable(message) => (
            CoreFailureKind::Connection,
            PullRequestFailureReason::Unreachable,
            Some(message.clone()),
        ),

        HostingError::UntrustedCertificate(message) => (
            CoreFailureKind::Connection,
            PullRequestFailureReason::Certificate,
            Some(message.clone()),
        ),

        HostingError::Incompatible(message) => (
            CoreFailureKind::Version,
            PullRequestFailureReason::Incompatible,
            Some(message.clone()),
        ),

        HostingError::AuthorizationExpired => (
            CoreFailureKind::Cancelled,
            PullRequestFailureReason::AuthorizationExpired,
            None,
        ),

        HostingError::AuthorizationDenied => (
            CoreFailureKind::Cancelled,
            PullRequestFailureReason::AuthorizationDenied,
            None,
        ),

        HostingError::DifferentUser(username) => (
            CoreFailureKind::Repository,
            PullRequestFailureReason::DifferentUser,
            Some(username.clone()),
        ),

        HostingError::PasswordRejected(message) => (
            CoreFailureKind::Environment,
            PullRequestFailureReason::PasswordRejected,
            Some(message.clone()),
        ),

        HostingError::ClientCredentialsRequired(message) => (
            CoreFailureKind::Environment,
            PullRequestFailureReason::ClientCredentialsRequired,
            Some(message.clone()),
        ),

        HostingError::PasswordGrantUnsupported(message) => (
            CoreFailureKind::Version,
            PullRequestFailureReason::PasswordGrantUnsupported,
            Some(message.clone()),
        ),

        HostingError::Cancelled => (
            CoreFailureKind::Cancelled,
            PullRequestFailureReason::Cancelled,
            None,
        ),

        HostingError::ProviderOpaque { message, .. } => (
            CoreFailureKind::Environment,
            PullRequestFailureReason::Other,
            Some(message.clone()),
        ),
    };

    CoreFailure {
        kind,
        reason,
        diagnostic,
        location,
        hosting_error: Some(error.clone()),
    }
}

/// 将 `ReferenceError` 转换为核心层 `CoreFailure`。
pub fn reference_error_to_core_failure(
    error: &ReferenceError,
    location: Option<EngineRepositoryLocation>,
) -> CoreFailure {
    let kind = match error {
        ReferenceError::Git(git) if git.is_cancelled() => CoreFailureKind::Cancelled,
        ReferenceError::Git(_) => CoreFailureKind::Git,
        ReferenceError::Ssh(_) => CoreFailureKind::Connection,
        ReferenceError::MalformedOutput(_) => CoreFailureKind::Output,
        _ => CoreFailureKind::Repository,
    };

    let reason = if kind == CoreFailureKind::Cancelled {
        PullRequestFailureReason::Cancelled
    } else {
        PullRequestFailureReason::Other
    };

    CoreFailure {
        kind,
        reason,
        diagnostic: Some(error.to_string()),
        location,
        hosting_error: None,
    }
}

/// 将 `PullRequestRepositoryError` 转换为核心层 `CoreFailure`。
pub fn pr_repo_error_to_core_failure(
    error: &PullRequestRepositoryError,
    location: Option<EngineRepositoryLocation>,
) -> CoreFailure {
    let kind = match error {
        PullRequestRepositoryError::Execution(GitExecutionError::Git(git))
            if git.is_cancelled() =>
        {
            CoreFailureKind::Cancelled
        }
        PullRequestRepositoryError::Execution(GitExecutionError::Git(_)) => CoreFailureKind::Git,
        PullRequestRepositoryError::Execution(GitExecutionError::Ssh(_)) => {
            CoreFailureKind::Connection
        }
        PullRequestRepositoryError::Reference(ref_err) => {
            return reference_error_to_core_failure(ref_err, location);
        }
        PullRequestRepositoryError::BranchMismatch(_)
        | PullRequestRepositoryError::HeadUnavailable(_) => CoreFailureKind::Repository,
    };

    let reason = if kind == CoreFailureKind::Cancelled {
        PullRequestFailureReason::Cancelled
    } else {
        PullRequestFailureReason::Other
    };

    CoreFailure {
        kind,
        reason,
        diagnostic: Some(error.to_string()),
        location,
        hosting_error: None,
    }
}

/// 托管与 PR 异步操作的 Activity 记账回调端口。
///
/// 生产环境由宿主注入以同步至 `RepositoryActivities`，单元测试注入记录桩校验精确记账次数与操作类型。
pub trait PrActivitySink: Send + Sync {
    /// 开始一条托管服务活动记录并返回不透明令牌。
    fn begin(
        &self,
        operation: OperationDescriptor,
        repository: Option<EngineRepositoryLocation>,
    ) -> u64;

    /// 结束一条托管服务活动记录，标明是否取消及可选失败详情。
    fn finish(&self, token: u64, cancelled: bool, failure: Option<CoreFailure>);
}

/// 生产默认空活动记账器（未注入宿主 sink 时安全静默忽略）。
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopPrActivitySink;

impl PrActivitySink for NoopPrActivitySink {
    fn begin(
        &self,
        _operation: OperationDescriptor,
        _repository: Option<EngineRepositoryLocation>,
    ) -> u64 {
        0
    }

    fn finish(&self, _token: u64, _cancelled: bool, _failure: Option<CoreFailure>) {}
}

/// 构造组合取消令牌：当外层令牌或内部令牌任一取消时，立即取消组合令牌。
pub(crate) fn combine_cancel_tokens(
    outer: &CancelToken,
    inner: &CancelToken,
) -> (CancelToken, Option<tokio::task::JoinHandle<()>>) {
    let combined = CancelToken::new();

    if outer.is_cancelled() || inner.is_cancelled() {
        combined.cancel();
        return (combined, None);
    }

    let outer_clone = outer.clone();
    let inner_clone = inner.clone();
    let combined_clone = combined.clone();

    let handle = crate::runtime::spawn(async move {
        tokio::select! {
            biased;

            () = combined_clone.cancelled() => {}

            () = outer_clone.cancelled() => {
                combined_clone.cancel();
            }

            () = inner_clone.cancelled() => {
                combined_clone.cancel();
            }
        }
    });

    (combined, Some(handle))
}
