//! Pull Request / Merge Request、CI 检查、讨论、新建表单与命令规划的 FFI 值类型与活动记账端口。

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

use spooky_core::engine::command_plan::{RepositoryCommandExecutionMeta, RepositoryCommandPlan};
use spooky_core::engine::operation::OperationDescriptor;
use spooky_core::engine::pull_requests::{
    AnchoredReviewThreads, ConversationItemKey, CoreFailure, CoreFailureKind,
    CreatePullRequestBranchInput, CreatePullRequestFormSnapshot, DiffHunkAnchorInput,
    DiffHunkLineNumber, DiffSnippetRow, DiffSnippetRowKind, DuplicatePullRequestState,
    HunkAnchoredThreads, MentionTrigger, MergeConflictPreviewState, PrActivitySink, PrPollSleeper,
    PullRequestChecksSnapshot, PullRequestCommitGroup, PullRequestConversationSnapshot,
    PullRequestDetailPage, PullRequestFailureReason, PullRequestRemotesChangeAction,
    PullRequestStateSnapshot, PullRequestTimelineEntry, PullRequestTimelineEventGroup,
    ReviewFileRef,
};
use spooky_core::engine::wire::EngineRepositoryLocation;
use spooky_core::runtime::CancelToken;

use crate::file_views::FfiFileContributor;
use crate::hosting::{
    FfiHostingError, FfiHostingUser, FfiPullRequest, FfiPullRequestCheckState,
    FfiPullRequestCheckStep, FfiPullRequestChecks, FfiPullRequestComment,
    FfiPullRequestConflictStatus, FfiPullRequestEvent, FfiPullRequestId, FfiPullRequestLabel,
    FfiPullRequestReviewThread,
};
use crate::references::FfiRemoteConfiguration;
use crate::rewrite::FfiHistoryCommit;

use super::FfiEngineRepositoryLocation;
use super::activity::FfiActivityTarget;
use super::hosting_credentials::FfiPullRequestTarget;
use super::operation::FfiOperationDescriptor;

/// 核心层结构化失败类别的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiCoreFailureKind {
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

impl From<CoreFailureKind> for FfiCoreFailureKind {
    fn from(kind: CoreFailureKind) -> Self {
        match kind {
            CoreFailureKind::Connection => Self::Connection,
            CoreFailureKind::Git => Self::Git,
            CoreFailureKind::Output => Self::Output,
            CoreFailureKind::Cancelled => Self::Cancelled,
            CoreFailureKind::Version => Self::Version,
            CoreFailureKind::Repository => Self::Repository,
            CoreFailureKind::Environment => Self::Environment,
        }
    }
}

impl From<FfiCoreFailureKind> for CoreFailureKind {
    fn from(kind: FfiCoreFailureKind) -> Self {
        match kind {
            FfiCoreFailureKind::Connection => Self::Connection,
            FfiCoreFailureKind::Git => Self::Git,
            FfiCoreFailureKind::Output => Self::Output,
            FfiCoreFailureKind::Cancelled => Self::Cancelled,
            FfiCoreFailureKind::Version => Self::Version,
            FfiCoreFailureKind::Repository => Self::Repository,
            FfiCoreFailureKind::Environment => Self::Environment,
        }
    }
}

/// 托管与 PR 失败结构化原因的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiPullRequestFailureReason {
    /// 令牌无效、过期或已撤销。
    Unauthorized,

    /// 缺少访问权限。
    Forbidden,

    /// 触发服务端速率限制。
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

impl From<PullRequestFailureReason> for FfiPullRequestFailureReason {
    fn from(reason: PullRequestFailureReason) -> Self {
        match reason {
            PullRequestFailureReason::Unauthorized => Self::Unauthorized,
            PullRequestFailureReason::Forbidden => Self::Forbidden,
            PullRequestFailureReason::RateLimited { reset_epoch_secs } => {
                Self::RateLimited { reset_epoch_secs }
            }
            PullRequestFailureReason::NotFound => Self::NotFound,
            PullRequestFailureReason::Rejected => Self::Rejected,
            PullRequestFailureReason::MergeConflict => Self::MergeConflict,
            PullRequestFailureReason::MergeFailed => Self::MergeFailed,
            PullRequestFailureReason::Server => Self::Server,
            PullRequestFailureReason::Unreachable => Self::Unreachable,
            PullRequestFailureReason::Certificate => Self::Certificate,
            PullRequestFailureReason::Incompatible => Self::Incompatible,
            PullRequestFailureReason::AuthorizationExpired => Self::AuthorizationExpired,
            PullRequestFailureReason::AuthorizationDenied => Self::AuthorizationDenied,
            PullRequestFailureReason::DifferentUser => Self::DifferentUser,
            PullRequestFailureReason::PasswordRejected => Self::PasswordRejected,
            PullRequestFailureReason::ClientCredentialsRequired => Self::ClientCredentialsRequired,
            PullRequestFailureReason::PasswordGrantUnsupported => Self::PasswordGrantUnsupported,
            PullRequestFailureReason::Cancelled => Self::Cancelled,
            PullRequestFailureReason::Other => Self::Other,
        }
    }
}

/// 核心层结构化失败记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequestFailure {
    /// 错误类别。
    pub kind: FfiCoreFailureKind,

    /// 结构化错误原因。
    pub reason: FfiPullRequestFailureReason,

    /// 补充原始诊断文本。
    pub diagnostic: Option<String>,

    /// 关联的仓库位置（若有）。
    pub location: Option<FfiEngineRepositoryLocation>,

    /// 原始托管错误（若有）。
    pub hosting_error: Option<FfiHostingError>,
}

impl From<CoreFailure> for FfiPullRequestFailure {
    fn from(failure: CoreFailure) -> Self {
        Self {
            kind: failure.kind.into(),
            reason: failure.reason.into(),
            diagnostic: failure.diagnostic,
            location: failure.location.map(Into::into),
            hosting_error: failure.hosting_error.map(Into::into),
        }
    }
}

/// 宿主侧实现的 PR / CI / 讨论状态变化轻量监听回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiPullRequestChangeListener: Send + Sync {
    /// 底层状态修订号递增时触发。
    fn on_change(&self, revision: u64);
}

/// CI 轮询等待的幂等异步应答器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiPullRequestPollSleepResponder {
    /// 一次性应答发送端；发送后置为 `None` 保证幂等。
    sender: Mutex<Option<oneshot::Sender<bool>>>,
}

#[uniffi::export]
impl FfiPullRequestPollSleepResponder {
    /// 通知等待已正常到期，允许继续下一轮轮询。
    pub fn resume(&self) {
        if let Some(tx) = self
            .sender
            .lock()
            .expect("poll sleep responder lock poisoned")
            .take()
        {
            let _ = tx.send(true);
        }
    }

    /// 通知等待被取消或中断，结束当前轮询循环。
    pub fn cancel(&self) {
        if let Some(tx) = self
            .sender
            .lock()
            .expect("poll sleep responder lock poisoned")
            .take()
        {
            let _ = tx.send(false);
        }
    }
}

/// 宿主侧实现的 CI 轮询延时器回调接口，支持按请求编号取消（用于单测零延时门控）。
#[uniffi::export(callback_interface)]
pub trait FfiPullRequestPollSleeper: Send + Sync {
    /// 异步等待指定秒数，完成后调用 `responder.resume()` 或 `responder.cancel()`。
    fn sleep(
        &self,
        request_id: u64,
        seconds: u64,
        responder: Arc<FfiPullRequestPollSleepResponder>,
    );

    /// 取消对应请求编号关联的轮询等待。
    fn cancel(&self, request_id: u64);
}

/// 将 `FfiPullRequestPollSleeper` 适配为跨平台 `PrPollSleeper`。
pub(crate) struct FfiPullRequestPollSleeperAdapter {
    /// 宿主轮询等待实现。
    inner: Box<dyn FfiPullRequestPollSleeper>,

    /// 自增等待请求编号。
    next_id: AtomicU64,
}

impl FfiPullRequestPollSleeperAdapter {
    /// 包装宿主轮询延时器。
    pub(crate) fn into_sleeper(
        sleeper: Box<dyn FfiPullRequestPollSleeper>,
    ) -> Arc<dyn PrPollSleeper> {
        Arc::new(Self {
            inner: sleeper,
            next_id: AtomicU64::new(1),
        })
    }
}

impl PrPollSleeper for FfiPullRequestPollSleeperAdapter {
    fn sleep<'a>(
        &'a self,
        secs: u64,
        cancel: &'a CancelToken,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return false;
            }

            let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = oneshot::channel::<bool>();
            let responder = Arc::new(FfiPullRequestPollSleepResponder {
                sender: Mutex::new(Some(tx)),
            });

            self.inner.sleep(request_id, secs, responder);

            tokio::select! {
                biased;

                () = cancel.cancelled() => {
                    self.inner.cancel(request_id);
                    false
                }

                result = rx => {
                    result.unwrap_or(false) && !cancel.is_cancelled()
                }
            }
        })
    }
}

/// 宿主侧实现的 PR / CI 异步活动记账回调接口（经 `with_foreign` 支持跨多次调用共享 `Arc` 实例）。
#[uniffi::export(with_foreign)]
pub trait FfiPullRequestActivitySink: Send + Sync {
    /// 开始一条托管服务活动记录并返回不透明令牌。
    fn begin(
        &self,
        operation: FfiOperationDescriptor,
        repository: Option<FfiEngineRepositoryLocation>,
    ) -> u64;

    /// 结束一条托管服务活动记录。
    fn finish(&self, token: u64, cancelled: bool, failure: Option<FfiPullRequestFailure>);
}

/// 将 `FfiPullRequestActivitySink` 适配为 `PrActivitySink`。
pub(crate) struct FfiPullRequestActivitySinkAdapter {
    /// 宿主回调接口共享引用。
    inner: Arc<dyn FfiPullRequestActivitySink>,
}

impl FfiPullRequestActivitySinkAdapter {
    /// 包装宿主活动记账器。
    pub(crate) fn wrap(
        sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
    ) -> Option<Arc<dyn PrActivitySink>> {
        sink.map(|inner| Arc::new(Self { inner }) as Arc<dyn PrActivitySink>)
    }
}

impl PrActivitySink for FfiPullRequestActivitySinkAdapter {
    fn begin(
        &self,
        operation: OperationDescriptor,
        repository: Option<EngineRepositoryLocation>,
    ) -> u64 {
        self.inner
            .begin(operation.into(), repository.map(Into::into))
    }

    fn finish(&self, token: u64, cancelled: bool, failure: Option<CoreFailure>) {
        self.inner.finish(token, cancelled, failure.map(Into::into));
    }
}

/// 请求详情视图四段分页的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPullRequestDetailPage {
    /// 描述与评论时间线。
    Conversation,

    /// 源分支中的提交列表。
    Commits,

    /// 合并基准到源分支的文件变更集。
    Changeset,

    /// CI/CD 整体状态与各检查项。
    Checks,
}

impl From<PullRequestDetailPage> for FfiPullRequestDetailPage {
    fn from(page: PullRequestDetailPage) -> Self {
        match page {
            PullRequestDetailPage::Conversation => Self::Conversation,
            PullRequestDetailPage::Commits => Self::Commits,
            PullRequestDetailPage::Changeset => Self::Changeset,
            PullRequestDetailPage::Checks => Self::Checks,
        }
    }
}

impl From<FfiPullRequestDetailPage> for PullRequestDetailPage {
    fn from(page: FfiPullRequestDetailPage) -> Self {
        match page {
            FfiPullRequestDetailPage::Conversation => Self::Conversation,
            FfiPullRequestDetailPage::Commits => Self::Commits,
            FfiPullRequestDetailPage::Changeset => Self::Changeset,
            FfiPullRequestDetailPage::Checks => Self::Checks,
        }
    }
}

/// 远端变化后请求视图动作规划的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPullRequestRemotesChangeAction {
    /// 无需动作。
    None,

    /// 仅静默读出远端配置。
    ReadRemotesOnly,

    /// 重新加载请求列表。
    ReloadList,
}

impl From<PullRequestRemotesChangeAction> for FfiPullRequestRemotesChangeAction {
    fn from(action: PullRequestRemotesChangeAction) -> Self {
        match action {
            PullRequestRemotesChangeAction::None => Self::None,
            PullRequestRemotesChangeAction::ReadRemotesOnly => Self::ReadRemotesOnly,
            PullRequestRemotesChangeAction::ReloadList => Self::ReloadList,
        }
    }
}

/// 单条请求与合并冲突状态配对项（规避 UniFFI 不支持 Record 作为字典键的限制）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPullRequestConflictEntry {
    /// 请求身份。
    pub id: FfiPullRequestId,

    /// 已探明的合并冲突状态。
    pub status: FfiPullRequestConflictStatus,
}

/// 单条请求与 CI/CD 整体状态配对项。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPullRequestCheckStateEntry {
    /// 请求身份。
    pub id: FfiPullRequestId,

    /// 整体检查状态。
    pub state: FfiPullRequestCheckState,
}

/// 主干请求状态机完整只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequestStateSnapshot {
    /// 单调递增修订号。
    pub revision: u64,

    /// 关联仓库位置。
    pub location: Option<FfiEngineRepositoryLocation>,

    /// 已读出的远端配置列表。
    pub remotes: Vec<FfiRemoteConfiguration>,

    /// 当前选中的远端名。
    pub selected_remote: Option<String>,

    /// 选中远端解析结果。
    pub target: Option<FfiPullRequestTarget>,

    /// 是否已读出过远端配置。
    pub has_read_remotes: bool,

    /// 是否包含已关闭与已合并请求。
    pub includes_closed: bool,

    /// 已加载的请求列表。
    pub items: Vec<FfiPullRequest>,

    /// 下一页页码。
    pub next_page: Option<i64>,

    /// 是否正在加载列表。
    pub is_loading: bool,

    /// 是否已完成过首次加载。
    pub is_loaded: bool,

    /// 列表读取最近一次失败。
    pub failure: Option<FfiPullRequestFailure>,

    /// 列表读取失败时的原始托管错误。
    pub failure_error: Option<FfiHostingError>,

    /// 当前选中的请求 ID。
    pub selected_id: Option<FfiPullRequestId>,

    /// 当前选中请求的详情。
    pub detail: Option<FfiPullRequest>,

    /// 当前选中请求的普通评论。
    pub comments: Vec<FfiPullRequestComment>,

    /// 当前选中请求的时间线事件。
    pub events: Vec<FfiPullRequestEvent>,

    /// 当前选中请求的代码评审线程。
    pub review_threads: Vec<FfiPullRequestReviewThread>,

    /// 是否正在加载详情。
    pub is_loading_detail: bool,

    /// 详情读取最近一次失败。
    pub detail_failure: Option<FfiPullRequestFailure>,

    /// 详情成功读取次数。
    pub detail_revision: u64,

    /// 是否正在增删标签。
    pub is_editing_labels: bool,

    /// 源分支提交尚未在本地仓库中。
    pub needs_fetch: bool,

    /// 详情当前分页。
    pub page: FfiPullRequestDetailPage,

    /// 已知的各请求合并冲突状态条目列表。
    pub conflict_statuses: Vec<FfiPullRequestConflictEntry>,

    /// 分支整理用的各源分支最近请求映射。
    pub branch_requests: Option<HashMap<String, FfiPullRequest>>,

    /// 分支整理请求读取失败。
    pub branch_requests_failure: Option<FfiPullRequestFailure>,
}

impl From<PullRequestStateSnapshot> for FfiPullRequestStateSnapshot {
    fn from(snapshot: PullRequestStateSnapshot) -> Self {
        Self {
            revision: snapshot.revision,
            location: snapshot.location.map(Into::into),
            remotes: snapshot.remotes.into_iter().map(Into::into).collect(),
            selected_remote: snapshot.selected_remote,
            target: snapshot.target.map(Into::into),
            has_read_remotes: snapshot.has_read_remotes,
            includes_closed: snapshot.includes_closed,
            items: snapshot.items.into_iter().map(Into::into).collect(),
            next_page: snapshot.next_page,
            is_loading: snapshot.is_loading,
            is_loaded: snapshot.is_loaded,
            failure: snapshot.failure.map(Into::into),
            failure_error: snapshot.failure_error.map(Into::into),
            selected_id: snapshot.selected_id.map(Into::into),
            detail: snapshot.detail.map(Into::into),
            comments: snapshot.comments.into_iter().map(Into::into).collect(),
            events: snapshot.events.into_iter().map(Into::into).collect(),
            review_threads: snapshot
                .review_threads
                .into_iter()
                .map(Into::into)
                .collect(),
            is_loading_detail: snapshot.is_loading_detail,
            detail_failure: snapshot.detail_failure.map(Into::into),
            detail_revision: snapshot.detail_revision,
            is_editing_labels: snapshot.is_editing_labels,
            needs_fetch: snapshot.needs_fetch,
            page: snapshot.page.into(),
            conflict_statuses: snapshot
                .conflict_statuses
                .into_iter()
                .map(|(id, status)| FfiPullRequestConflictEntry {
                    id: id.into(),
                    status: status.into(),
                })
                .collect(),
            branch_requests: snapshot.branch_requests.map(|map| {
                map.into_iter()
                    .map(|(branch, request)| (branch, request.into()))
                    .collect()
            }),
            branch_requests_failure: snapshot.branch_requests_failure.map(Into::into),
        }
    }
}

/// CI/CD 检查状态机只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequestChecksSnapshot {
    /// 单调递增修订号。
    pub revision: u64,

    /// 列表各请求最新整体 CI 状态条目列表。
    pub states: Vec<FfiPullRequestCheckStateEntry>,

    /// 当前所选请求的完整检查项状态。
    pub selected: Option<FfiPullRequestChecks>,

    /// 所选请求最近一次读取失败。
    pub failure: Option<FfiPullRequestFailure>,

    /// 当前展开的检查项 ID 列表。
    pub expanded_checks: Vec<String>,

    /// 按检查项 ID 存放的分块日志。
    pub logs: HashMap<String, Vec<String>>,

    /// 按检查项 ID 存放的日志读取失败。
    pub log_failures: HashMap<String, FfiPullRequestFailure>,

    /// 按检查项 ID 存放的作业步骤列表。
    pub steps: HashMap<String, Vec<FfiPullRequestCheckStep>>,

    /// 按检查项 ID 存放的步骤读取失败。
    pub step_failures: HashMap<String, FfiPullRequestFailure>,

    /// 当前正在读取步骤的检查项 ID 列表。
    pub active_step_ids: Vec<String>,

    /// 当前正在读取日志的检查项 ID 列表。
    pub active_log_ids: Vec<String>,
}

impl From<PullRequestChecksSnapshot> for FfiPullRequestChecksSnapshot {
    fn from(snapshot: PullRequestChecksSnapshot) -> Self {
        Self {
            revision: snapshot.revision,
            states: snapshot
                .states
                .into_iter()
                .map(|(id, state)| FfiPullRequestCheckStateEntry {
                    id: id.into(),
                    state: state.into(),
                })
                .collect(),
            selected: snapshot.selected.map(Into::into),
            failure: snapshot.failure.map(Into::into),
            expanded_checks: snapshot.expanded_checks,
            logs: snapshot.logs,
            log_failures: snapshot
                .log_failures
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
            steps: snapshot
                .steps
                .into_iter()
                .map(|(k, v)| (k, v.into_iter().map(Into::into).collect()))
                .collect(),
            step_failures: snapshot
                .step_failures
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
            active_step_ids: snapshot.active_step_ids,
            active_log_ids: snapshot.active_log_ids,
        }
    }
}

/// 讨论状态机只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequestConversationSnapshot {
    /// 单调递增修订号。
    pub revision: u64,

    /// 比较范围里的全部提交。
    pub commits: Option<Vec<FfiHistoryCommit>>,

    /// 比较范围里的提交作者列表。
    pub contributors: Option<Vec<FfiFileContributor>>,
}

impl From<PullRequestConversationSnapshot> for FfiPullRequestConversationSnapshot {
    fn from(snapshot: PullRequestConversationSnapshot) -> Self {
        Self {
            revision: snapshot.revision,
            commits: snapshot
                .commits
                .map(|list| list.into_iter().map(Into::into).collect()),
            contributors: snapshot
                .contributors
                .map(|list| list.into_iter().map(Into::into).collect()),
        }
    }
}

/// 讨论列表行身份键的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiConversationItemKey {
    /// 头部。
    Header,

    /// 标签行。
    Labels,

    /// 描述。
    Description,

    /// 评论。
    Comment {
        /// 评论编号。
        id: i64,
    },

    /// 时间线事件组。
    Event {
        /// 首条事件标识。
        id: String,
    },

    /// 代码评审线程。
    ReviewThread {
        /// 线程标识。
        id: String,
    },

    /// 提交组。
    Group {
        /// 日历日零点整秒数。
        day_epoch_secs: i64,
    },

    /// 组内提交。
    Commit {
        /// 完整提交哈希。
        id: String,
    },

    /// 组末空白。
    Spacer {
        /// 日历日零点整秒数。
        day_epoch_secs: i64,
    },

    /// 发表评论按钮。
    AddComment,
}

impl From<ConversationItemKey> for FfiConversationItemKey {
    fn from(key: ConversationItemKey) -> Self {
        match key {
            ConversationItemKey::Header => Self::Header,
            ConversationItemKey::Labels => Self::Labels,
            ConversationItemKey::Description => Self::Description,
            ConversationItemKey::Comment(id) => Self::Comment { id },
            ConversationItemKey::Event(id) => Self::Event { id },
            ConversationItemKey::ReviewThread(id) => Self::ReviewThread { id },
            ConversationItemKey::Group(day_epoch_secs) => Self::Group { day_epoch_secs },
            ConversationItemKey::Commit(id) => Self::Commit { id },
            ConversationItemKey::Spacer(day_epoch_secs) => Self::Spacer { day_epoch_secs },
            ConversationItemKey::AddComment => Self::AddComment,
        }
    }
}

impl From<FfiConversationItemKey> for ConversationItemKey {
    fn from(key: FfiConversationItemKey) -> Self {
        match key {
            FfiConversationItemKey::Header => Self::Header,
            FfiConversationItemKey::Labels => Self::Labels,
            FfiConversationItemKey::Description => Self::Description,
            FfiConversationItemKey::Comment { id } => Self::Comment(id),
            FfiConversationItemKey::Event { id } => Self::Event(id),
            FfiConversationItemKey::ReviewThread { id } => Self::ReviewThread(id),
            FfiConversationItemKey::Group { day_epoch_secs } => Self::Group(day_epoch_secs),
            FfiConversationItemKey::Commit { id } => Self::Commit(id),
            FfiConversationItemKey::Spacer { day_epoch_secs } => Self::Spacer(day_epoch_secs),
            FfiConversationItemKey::AddComment => Self::AddComment,
        }
    }
}

/// 聚合后时间线事件组的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequestTimelineEventGroup {
    /// 事件组唯一标识。
    pub id: String,

    /// 触发操作的用户。
    pub actor: Option<FfiHostingUser>,

    /// 首条事件发生的 Unix 纪元秒数。
    pub created_at_epoch_secs: f64,

    /// 组内包含的原始事件列表。
    pub events: Vec<FfiPullRequestEvent>,

    /// 组内新增的标签列表（去重保序）。
    pub added_labels: Vec<FfiPullRequestLabel>,

    /// 组内移除的标签列表（去重保序）。
    pub removed_labels: Vec<FfiPullRequestLabel>,
}

impl From<PullRequestTimelineEventGroup> for FfiPullRequestTimelineEventGroup {
    fn from(group: PullRequestTimelineEventGroup) -> Self {
        Self {
            id: group.id,
            actor: group.actor.map(Into::into),
            created_at_epoch_secs: group.created_at_epoch_secs,
            events: group.events.into_iter().map(Into::into).collect(),
            added_labels: group.added_labels.into_iter().map(Into::into).collect(),
            removed_labels: group.removed_labels.into_iter().map(Into::into).collect(),
        }
    }
}

/// 按日分组提交组的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequestCommitGroup {
    /// 所在日历日零点的 Unix 纪元秒数。
    pub day_epoch_secs: f64,

    /// 组排序时间戳（首提交时间减 2 秒）。
    pub date_epoch_secs: f64,

    /// 组内提交列表。
    pub commits: Vec<FfiHistoryCommit>,
}

impl From<PullRequestCommitGroup> for FfiPullRequestCommitGroup {
    fn from(group: PullRequestCommitGroup) -> Self {
        Self {
            day_epoch_secs: group.day_epoch_secs,
            date_epoch_secs: group.date_epoch_secs,
            commits: group.commits.into_iter().map(Into::into).collect(),
        }
    }
}

/// 讨论时间线条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiPullRequestTimelineEntry {
    /// 普通评论。
    Comment {
        /// 评论内容。
        comment: FfiPullRequestComment,
    },

    /// 聚合事件组。
    Event {
        /// 事件组内容。
        group: FfiPullRequestTimelineEventGroup,
    },

    /// 代码评审线程。
    ReviewThread {
        /// 线程内容。
        thread: FfiPullRequestReviewThread,
    },

    /// 按日提交组。
    CommitGroup {
        /// 提交组内容。
        group: FfiPullRequestCommitGroup,
    },
}

impl From<PullRequestTimelineEntry> for FfiPullRequestTimelineEntry {
    fn from(entry: PullRequestTimelineEntry) -> Self {
        match entry {
            PullRequestTimelineEntry::Comment(comment) => Self::Comment {
                comment: comment.into(),
            },
            PullRequestTimelineEntry::Event(group) => Self::Event {
                group: group.into(),
            },
            PullRequestTimelineEntry::ReviewThread(thread) => Self::ReviewThread {
                thread: thread.into(),
            },
            PullRequestTimelineEntry::CommitGroup(group) => Self::CommitGroup {
                group: group.into(),
            },
        }
    }
}

/// 轻量文件描述的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiReviewFileRef {
    /// 当前文件路径。
    pub path: String,

    /// 重命名前旧路径。
    pub original_path: Option<String>,
}

impl From<FfiReviewFileRef> for ReviewFileRef {
    fn from(value: FfiReviewFileRef) -> Self {
        Self {
            path: value.path,
            original_path: value.original_path,
        }
    }
}

/// 差异块单行双侧行号对的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffHunkLineNumber {
    /// 旧版本行号。
    pub old_number: Option<i64>,

    /// 新版本行号。
    pub new_number: Option<i64>,
}

impl From<FfiDiffHunkLineNumber> for DiffHunkLineNumber {
    fn from(line: FfiDiffHunkLineNumber) -> Self {
        Self {
            old_number: line.old_number,
            new_number: line.new_number,
        }
    }
}

/// 差异块锚定输入的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffHunkAnchorInput {
    /// 差异块唯一标识。
    pub hunk_id: i64,

    /// 块内各行双侧行号列表。
    pub lines: Vec<FfiDiffHunkLineNumber>,
}

impl From<FfiDiffHunkAnchorInput> for DiffHunkAnchorInput {
    fn from(input: FfiDiffHunkAnchorInput) -> Self {
        Self {
            hunk_id: input.hunk_id,
            lines: input.lines.into_iter().map(Into::into).collect(),
        }
    }
}

/// 单个差异块锚定线程列表的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiHunkAnchoredThreads {
    /// 差异块标识。
    pub hunk_id: i64,

    /// 锚定到该差异块的线程列表。
    pub threads: Vec<FfiPullRequestReviewThread>,
}

impl From<HunkAnchoredThreads> for FfiHunkAnchoredThreads {
    fn from(value: HunkAnchoredThreads) -> Self {
        Self {
            hunk_id: value.hunk_id,
            threads: value.threads.into_iter().map(Into::into).collect(),
        }
    }
}

/// 评审线程锚定结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiAnchoredReviewThreads {
    /// 文件顶部汇总区展示的线程列表。
    pub header_threads: Vec<FfiPullRequestReviewThread>,

    /// 单栏模式下内联到各差异块的线程映射。
    pub hunk_threads: Vec<FfiHunkAnchoredThreads>,
}

impl From<AnchoredReviewThreads> for FfiAnchoredReviewThreads {
    fn from(value: AnchoredReviewThreads) -> Self {
        Self {
            header_threads: value.header_threads.into_iter().map(Into::into).collect(),
            hunk_threads: value.hunk_threads.into_iter().map(Into::into).collect(),
        }
    }
}

/// Diff 代码片段单行类型的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiDiffSnippetRowKind {
    /// 新增行。
    Added,

    /// 删除行。
    Deleted,

    /// 上下文行。
    Context,
}

impl From<DiffSnippetRowKind> for FfiDiffSnippetRowKind {
    fn from(kind: DiffSnippetRowKind) -> Self {
        match kind {
            DiffSnippetRowKind::Added => Self::Added,
            DiffSnippetRowKind::Deleted => Self::Deleted,
            DiffSnippetRowKind::Context => Self::Context,
        }
    }
}

/// Diff 代码片段单行记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffSnippetRow {
    /// 片段内稳定行序号。
    pub id: i64,

    /// 行类型。
    pub kind: FfiDiffSnippetRowKind,

    /// 旧版本行号。
    pub old_number: Option<i64>,

    /// 新版本行号。
    pub new_number: Option<i64>,

    /// 去除前缀后的代码文本。
    pub code: String,

    /// 是否命中评论的目标行范围。
    pub is_target: bool,
}

impl From<DiffSnippetRow> for FfiDiffSnippetRow {
    fn from(row: DiffSnippetRow) -> Self {
        Self {
            id: row.id,
            kind: row.kind.into(),
            old_number: row.old_number,
            new_number: row.new_number,
            code: row.code,
            is_target: row.is_target,
        }
    }
}

/// `@` 提及补全光标触发信息的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMentionTrigger {
    /// `@` 之后、光标之前的查询文本。
    pub query: String,

    /// `@` 所在位置的 UTF-16 偏移。
    pub utf16_location: u64,

    /// 从 `@` 到光标的 UTF-16 长度。
    pub utf16_length: u64,
}

impl From<MentionTrigger> for FfiMentionTrigger {
    fn from(trigger: MentionTrigger) -> Self {
        Self {
            query: trigger.query,
            utf16_location: trigger.utf16_location as u64,
            utf16_length: trigger.utf16_length as u64,
        }
    }
}

/// 新建请求表单合并冲突预览状态的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiMergeConflictPreviewState {
    /// 空闲。
    Idle,

    /// 正在计算。
    Checking,

    /// 可干净合并。
    Clean,

    /// 无新增改动。
    Unchanged,

    /// 存在冲突文件列表。
    Conflicts {
        /// 冲突文件路径列表。
        files: Vec<String>,
    },

    /// 无法计算或失败。
    Unavailable,
}

impl From<MergeConflictPreviewState> for FfiMergeConflictPreviewState {
    fn from(state: MergeConflictPreviewState) -> Self {
        match state {
            MergeConflictPreviewState::Idle => Self::Idle,
            MergeConflictPreviewState::Checking => Self::Checking,
            MergeConflictPreviewState::Clean => Self::Clean,
            MergeConflictPreviewState::Unchanged => Self::Unchanged,
            MergeConflictPreviewState::Conflicts(files) => Self::Conflicts { files },
            MergeConflictPreviewState::Unavailable => Self::Unavailable,
        }
    }
}

/// 新建请求表单查重状态的 FFI 表示。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiDuplicatePullRequestState {
    /// 空闲。
    Idle,

    /// 查重进行中。
    Checking,

    /// 已存在重复的打开中请求。
    Found {
        /// 已存在的请求。
        request: FfiPullRequest,
    },

    /// 不存在重复请求。
    Absent,

    /// 查重失败（放行提交）。
    Failed,
}

impl From<DuplicatePullRequestState> for FfiDuplicatePullRequestState {
    fn from(state: DuplicatePullRequestState) -> Self {
        match state {
            DuplicatePullRequestState::Idle => Self::Idle,
            DuplicatePullRequestState::Checking => Self::Checking,
            DuplicatePullRequestState::Found(request) => Self::Found {
                request: (*request).into(),
            },
            DuplicatePullRequestState::Absent => Self::Absent,
            DuplicatePullRequestState::Failed => Self::Failed,
        }
    }
}

impl From<FfiDuplicatePullRequestState> for DuplicatePullRequestState {
    fn from(state: FfiDuplicatePullRequestState) -> Self {
        match state {
            FfiDuplicatePullRequestState::Idle => Self::Idle,
            FfiDuplicatePullRequestState::Checking => Self::Checking,
            FfiDuplicatePullRequestState::Found { request } => {
                Self::Found(Box::new(request.into()))
            }
            FfiDuplicatePullRequestState::Absent => Self::Absent,
            FfiDuplicatePullRequestState::Failed => Self::Failed,
        }
    }
}

/// 更新新建 / 编辑表单分支组合的输入参数 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCreatePullRequestBranchInput {
    /// 源远端名。
    pub source_remote: String,

    /// 源分支短名。
    pub source_branch: String,

    /// 源项目路径。
    pub source_project: String,

    /// 源分支提交哈希。
    pub source_oid: String,

    /// 目标远端名。
    pub target_remote: String,

    /// 目标分支短名。
    pub target_branch: String,

    /// 目标项目路径。
    pub target_project: String,

    /// 目标分支提交哈希。
    pub target_oid: String,
}

impl From<FfiCreatePullRequestBranchInput> for CreatePullRequestBranchInput {
    fn from(input: FfiCreatePullRequestBranchInput) -> Self {
        Self {
            source_remote: input.source_remote,
            source_branch: input.source_branch,
            source_project: input.source_project,
            source_oid: input.source_oid,
            target_remote: input.target_remote,
            target_branch: input.target_branch,
            target_project: input.target_project,
            target_oid: input.target_oid,
        }
    }
}

/// 新建 / 编辑请求表单只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiCreatePullRequestFormSnapshot {
    /// 是否处于编辑模式。
    pub is_editing: bool,

    /// 源远端名。
    pub source_remote: String,

    /// 源分支短名。
    pub source_branch: String,

    /// 源项目路径。
    pub source_project: String,

    /// 目标远端名。
    pub target_remote: String,

    /// 目标分支短名。
    pub target_branch: String,

    /// 目标项目路径。
    pub target_project: String,

    /// 当前标题。
    pub title: String,

    /// 当前描述。
    pub description: String,

    /// 标题是否由用户手动编辑。
    pub title_was_edited: bool,

    /// 描述是否由用户手动编辑。
    pub description_was_edited: bool,

    /// 标题是否由自动预填写入。
    pub title_was_auto_filled: bool,

    /// 描述是否由自动预填写入。
    pub description_was_auto_filled: bool,

    /// 冲突预览状态。
    pub conflict_preview: FfiMergeConflictPreviewState,

    /// 查重状态。
    pub duplicate_state: FfiDuplicatePullRequestState,

    /// 两侧是否为同一分支。
    pub is_identical: bool,

    /// 当前比较指纹键。
    pub commit_comparison_key: String,

    /// 当前查重指纹键。
    pub duplicate_check_key: String,
}

impl From<CreatePullRequestFormSnapshot> for FfiCreatePullRequestFormSnapshot {
    fn from(snapshot: CreatePullRequestFormSnapshot) -> Self {
        Self {
            is_editing: snapshot.is_editing,
            source_remote: snapshot.source_remote,
            source_branch: snapshot.source_branch,
            source_project: snapshot.source_project,
            target_remote: snapshot.target_remote,
            target_branch: snapshot.target_branch,
            target_project: snapshot.target_project,
            title: snapshot.title,
            description: snapshot.description,
            title_was_edited: snapshot.title_was_edited,
            description_was_edited: snapshot.description_was_edited,
            title_was_auto_filled: snapshot.title_was_auto_filled,
            description_was_auto_filled: snapshot.description_was_auto_filled,
            conflict_preview: snapshot.conflict_preview.into(),
            duplicate_state: snapshot.duplicate_state.into(),
            is_identical: snapshot.is_identical,
            commit_comparison_key: snapshot.commit_comparison_key,
            duplicate_check_key: snapshot.duplicate_check_key,
        }
    }
}

/// `RepositoryCommand` 远程传输规划输入的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiRepositoryCommandPlan {
    /// 获取远端更新。
    Fetch {
        /// 目标远端名。
        remote: Option<String>,
    },

    /// 拉取远端分支。
    Pull {
        /// 来源远端名。
        remote: Option<String>,

        /// 来源远端上的完整分支引用名。
        branch: Option<String>,
    },

    /// 推送本地分支。
    Push {
        /// 目标远端名。
        remote: String,

        /// 本地源分支短名。
        branch: String,

        /// 远端目标分支短名。
        destination: String,
    },

    /// 发布本地分支。
    PublishBranch {
        /// 目标远端名。
        remote: String,

        /// 本地源分支短名。
        branch: String,

        /// 远端目标分支短名。
        destination: String,
    },

    /// 推送指定版本。
    PushRevision {
        /// 目标远端名。
        remote: String,
    },

    /// 发布单个标签。
    PublishTag {
        /// 目标远端名。
        remote: String,
    },

    /// 删除本地标签，可选同步删除远端标签。
    DeleteTags {
        /// 可选远端名。
        remote: Option<String>,
    },

    /// 重命名远端分支。
    RenameRemoteBranch {
        /// 目标远端名。
        remote: String,
    },

    /// Git SVN 远端同步操作。
    Svn {
        /// 目标 SVN 远端名。
        remote: String,

        /// 对应的活动传输类别。
        transfer: crate::engine::activity::FfiActivityTransfer,

        /// 是否会修改工作区或索引。
        touches_working_copy: bool,
    },

    /// 仅在本地执行。
    LocalOnly {
        /// 是否修改工作区文件或暂存区索引。
        touches_working_copy: bool,
    },
}

impl From<FfiRepositoryCommandPlan> for RepositoryCommandPlan {
    fn from(plan: FfiRepositoryCommandPlan) -> Self {
        match plan {
            FfiRepositoryCommandPlan::Fetch { remote } => Self::Fetch { remote },
            FfiRepositoryCommandPlan::Pull { remote, branch } => Self::Pull { remote, branch },
            FfiRepositoryCommandPlan::Push {
                remote,
                branch,
                destination,
            } => Self::Push {
                remote,
                branch,
                destination,
            },
            FfiRepositoryCommandPlan::PublishBranch {
                remote,
                branch,
                destination,
            } => Self::PublishBranch {
                remote,
                branch,
                destination,
            },
            FfiRepositoryCommandPlan::PushRevision { remote } => Self::PushRevision { remote },
            FfiRepositoryCommandPlan::PublishTag { remote } => Self::PublishTag { remote },
            FfiRepositoryCommandPlan::DeleteTags { remote } => Self::DeleteTags { remote },
            FfiRepositoryCommandPlan::RenameRemoteBranch { remote } => {
                Self::RenameRemoteBranch { remote }
            }
            FfiRepositoryCommandPlan::Svn {
                remote,
                transfer,
                touches_working_copy,
            } => Self::Svn {
                remote,
                transfer: transfer.into(),
                touches_working_copy,
            },
            FfiRepositoryCommandPlan::LocalOnly {
                touches_working_copy,
            } => Self::LocalOnly {
                touches_working_copy,
            },
        }
    }
}

/// 命令静态执行元数据的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRepositoryCommandExecutionMeta {
    /// 关联的 Activity 远端传输对象。
    pub activity_target: Option<FfiActivityTarget>,

    /// 是否触碰工作区或暂存区。
    pub touches_working_copy: bool,
}

impl From<RepositoryCommandExecutionMeta> for FfiRepositoryCommandExecutionMeta {
    fn from(meta: RepositoryCommandExecutionMeta) -> Self {
        Self {
            activity_target: meta.activity_target.map(Into::into),
            touches_working_copy: meta.touches_working_copy,
        }
    }
}
