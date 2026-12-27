//! Pull Request / Merge Request 主干状态机：远端与目标解析、列表追页、详情与讨论加载、
//! GitHub 未知冲突状态 4 并发探测、标签编辑锁、权限规则及分支 / Issue / 成员 60 秒缓存。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};

use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

use crate::git::GitRunner;
use crate::hosting::{
    HostingClient, HostingError, HostingIssue, HostingService, HostingUser, PullRequest,
    PullRequestComment, PullRequestConflictStatus, PullRequestEvent, PullRequestId,
    PullRequestReviewThread, PullRequestState, comparison_base, has_commit,
};
use crate::references::comparison::ReferenceDivergence;
use crate::references::remotes::{RemoteConfiguration, configurations as read_remote_configs};
use crate::references::snapshot::RepositoryReference;
use crate::runtime::CancelToken;

use super::super::credentials::{PullRequestAssociations, PullRequestServices, PullRequestTarget};
use super::super::hosting_accounts::HostingAccount;
use super::super::operation::{
    HostingOperationKind, OperationDescriptor, PullRequestOperationKind,
};
use super::super::ports::PersistencePort;
use super::super::revision_comparison::{ComparisonSide, RevisionComparisonEngine};
use super::super::wire::EngineRepositoryLocation;
use super::{
    CoreFailure, NoopPrActivitySink, PrActivitySink, PrClock, PrPollSleeper,
    PullRequestChecksEventSink, PullRequestChecksStateEngine, PullRequestConversationEventSink,
    PullRequestConversationStateEngine, SystemPrClock, TokioPrPollSleeper, combine_cancel_tokens,
    hosting_error_to_core_failure, pr_repo_error_to_core_failure, reference_error_to_core_failure,
};

/// 请求列表与详情状态变更通知回调（参数为单调递增修订号与当前列表条数）。
pub type PullRequestStateEventSink = Arc<dyn Fn(u64, usize) + Send + Sync>;

/// 请求详情视图的四段分页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PullRequestDetailPage {
    /// 描述与评论时间线。
    #[default]
    Conversation,

    /// 源分支中的提交列表。
    Commits,

    /// 合并基准到源分支的文件变更集。
    Changeset,

    /// CI/CD 整体状态与各检查项。
    Checks,
}

/// 远端配置变化后请求视图应采取的刷新动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestRemotesChangeAction {
    /// 无需动作。
    None,

    /// 请求列表尚未加载，仅静默读出远端配置供新建请求表单使用。
    ReadRemotesOnly,

    /// 请求列表已加载且远端发生变化，重新加载远端与列表。
    ReloadList,
}

/// 列表请求冲突状态后台读取的提交指纹与完成时刻。
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictReading {
    /// 读取时源分支提交哈希。
    pub source_sha: String,

    /// 读取时目标分支提交哈希。
    pub target_sha: String,

    /// 读取完成的 Unix 时间戳（秒）。
    pub timestamp: f64,
}

/// `#` 补全打开中 Issue 的 60 秒缓存条目。
#[derive(Debug, Clone)]
struct IssueCacheEntry {
    /// 缓存所属项目路径。
    project: String,

    /// 缓存的打开中 Issue 列表。
    issues: Vec<HostingIssue>,

    /// 写入缓存时的 Unix 时间戳（秒）。
    timestamp: f64,
}

/// `@` 补全项目成员的 60 秒单飞缓存槽位。
struct MemberCacheSlot {
    /// 自增唯一拉取编号，用于失败清理时精确比对槽位身份，避免误删更新缓存。
    fetch_id: u64,

    /// 缓存所属项目路径。
    project: String,

    /// 开始拉取时的 Unix 时间戳（秒）。
    timestamp: f64,

    /// 本次拉取专属取消令牌。
    cancel: Arc<CancelToken>,

    /// 结果发送端（`None` 表示仍在拉取，`Some(Some(users))` 表示成功，`Some(None)` 表示失败或取消）。
    tx: watch::Sender<Option<Option<Vec<HostingUser>>>>,

    /// 供并发调用方复等的结果接收端。
    rx: watch::Receiver<Option<Option<Vec<HostingUser>>>>,

    /// 测试用于确定性观测单飞等待者加入数量的通道（非测试构建完全剥离）。
    #[cfg(test)]
    waiter_count_tx: watch::Sender<usize>,
}

impl MemberCacheSlot {
    /// 立即取消并唤醒全部等待者返回空结果。
    fn abort(&self) {
        self.cancel.cancel();
        let _ = self.tx.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }

            *current = Some(None);
            true
        });
    }
}

/// 请求状态机的完整只读快照。
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestStateSnapshot {
    /// 单调递增状态修订号。
    pub revision: u64,

    /// 关联的仓库位置。
    pub location: Option<EngineRepositoryLocation>,

    /// 已读出的远端配置列表。
    pub remotes: Vec<RemoteConfiguration>,

    /// 当前选中的远端名。
    pub selected_remote: Option<String>,

    /// 选中远端解析出的目标（账号与项目）。
    pub target: Option<PullRequestTarget>,

    /// 是否已经读出过该仓库的远端配置。
    pub has_read_remotes: bool,

    /// 列表筛选：是否包含已关闭与已合并请求（纯内存）。
    pub includes_closed: bool,

    /// 已加载的请求列表。
    pub items: Vec<PullRequest>,

    /// 下一页页码；无更多页时为 `None`。
    pub next_page: Option<i64>,

    /// 是否正在加载列表。
    pub is_loading: bool,

    /// 是否已完成至少一次列表读取。
    pub is_loaded: bool,

    /// 列表读取最近一次失败。
    pub failure: Option<CoreFailure>,

    /// 列表读取失败时的原始托管错误。
    pub failure_error: Option<HostingError>,

    /// 当前选中的请求 ID。
    pub selected_id: Option<PullRequestId>,

    /// 当前选中请求的完整详情。
    pub detail: Option<PullRequest>,

    /// 当前选中请求的普通评论。
    pub comments: Vec<PullRequestComment>,

    /// 当前选中请求的时间线事件。
    pub events: Vec<PullRequestEvent>,

    /// 当前选中请求的代码评审线程。
    pub review_threads: Vec<PullRequestReviewThread>,

    /// 是否正在加载详情。
    pub is_loading_detail: bool,

    /// 详情读取最近一次失败。
    pub detail_failure: Option<CoreFailure>,

    /// 详情成功读取次数。
    pub detail_revision: u64,

    /// 是否正在增删标签（防重入锁）。
    pub is_editing_labels: bool,

    /// 源分支提交尚未在本地仓库中，需要先获取。
    pub needs_fetch: bool,

    /// 详情当前展示的分段页。
    pub page: PullRequestDetailPage,

    /// 已知的各请求合并冲突状态表。
    pub conflict_statuses: HashMap<PullRequestId, PullRequestConflictStatus>,

    /// 分支整理用的各源分支最近请求映射。
    pub branch_requests: Option<HashMap<String, PullRequest>>,

    /// 读取分支整理请求的失败。
    pub branch_requests_failure: Option<CoreFailure>,
}

/// `RepositoryPullRequestStateEngine` 受互斥锁保护的内部状态。
#[derive(Default)]
struct PullRequestStateInner {
    /// 关联仓库位置。
    location: Option<EngineRepositoryLocation>,

    /// 仓库远端配置列表。
    remotes: Vec<RemoteConfiguration>,

    /// 当前选中的远端名。
    selected_remote: Option<String>,

    /// 选中远端解析结果。
    target: Option<PullRequestTarget>,

    /// 是否已读取过远端配置。
    has_read_remotes: bool,

    /// 是否包含已关闭和已合并请求（默认 `false`，纯内存）。
    includes_closed: bool,

    /// 请求列表条目。
    items: Vec<PullRequest>,

    /// 下一页页码。
    next_page: Option<i64>,

    /// 是否正在读取列表。
    is_loading: bool,

    /// 是否已加载完成过至少一次。
    is_loaded: bool,

    /// 列表读取失败。
    failure: Option<CoreFailure>,

    /// 列表读取原始托管错误。
    failure_error: Option<HostingError>,

    /// 选中的请求 ID。
    selected_id: Option<PullRequestId>,

    /// 选中请求详情。
    detail: Option<PullRequest>,

    /// 选中请求普通评论。
    comments: Vec<PullRequestComment>,

    /// 选中请求时间线事件。
    events: Vec<PullRequestEvent>,

    /// 选中请求代码评审线程。
    review_threads: Vec<PullRequestReviewThread>,

    /// 是否正在读取详情。
    is_loading_detail: bool,

    /// 详情读取失败。
    detail_failure: Option<CoreFailure>,

    /// 详情成功加载计数器。
    detail_revision: u64,

    /// 标签编辑锁。
    is_editing_labels: bool,

    /// 源分支提交未在本地时为 `true`。
    needs_fetch: bool,

    /// 详情四段当前页。
    page: PullRequestDetailPage,

    /// 各请求已探明的合并冲突状态。
    conflict_statuses: HashMap<PullRequestId, PullRequestConflictStatus>,

    /// 各请求上次冲突状态读取指纹与时刻。
    conflict_readings: HashMap<PullRequestId, ConflictReading>,

    /// 分支整理用各源分支最近一条请求。
    branch_requests: Option<HashMap<String, PullRequest>>,

    /// 分支整理请求读取失败。
    branch_requests_failure: Option<CoreFailure>,

    /// 上次读取分支整理请求的 Unix 秒时间戳。
    branch_requests_ts: Option<f64>,

    /// `#` 补全打开中 Issue 缓存。
    issue_cache: Option<IssueCacheEntry>,

    /// `@` 补全项目成员单飞缓存槽位。
    member_cache: Option<Arc<MemberCacheSlot>>,

    /// 成员单飞拉取自增 ID。
    member_fetch_seq: u64,

    /// 列表读取代次。
    list_generation: u64,

    /// 当前在途列表任务取消令牌。
    list_cancel: Option<Arc<CancelToken>>,

    /// 详情读取代次。
    detail_generation: u64,

    /// 当前在途详情任务取消令牌。
    detail_cancel: Option<Arc<CancelToken>>,

    /// 列表冲突状态后台探测代次。
    conflict_generation: u64,

    /// 列表冲突状态后台探测在途令牌列表。
    conflict_cancels: Vec<Arc<CancelToken>>,

    /// 分支整理请求在途令牌。
    branch_requests_cancel: Option<Arc<CancelToken>>,

    /// 切换远端或关闭时递增的缓存代次，拦截切换前发起的 Issue / 分支请求回写。
    cache_generation: u64,

    /// 对外发布的状态单调递增修订号。
    revision: u64,
}

/// 判断托管账号列表变更本身是否要求重新加载已打开的请求列表。
///
/// - 账号集合发生增删时返回 `true`；
/// - 任一账号的 `needs_reauthentication` 从 `true` 变为 `false` 时返回 `true`；
/// - 仅新增 `needs_reauthentication`（例如令牌被拒时自动打标）返回 `false`，防止重试循环。
pub fn accounts_change_requires_reload(
    previous: &[HostingAccount],
    current: &[HostingAccount],
) -> bool {
    let previous_ids: HashSet<&str> = previous.iter().map(|item| item.id.as_str()).collect();
    let current_ids: HashSet<&str> = current.iter().map(|item| item.id.as_str()).collect();

    if previous_ids != current_ids {
        return true;
    }

    current.iter().any(|account| {
        !account.needs_reauthentication
            && previous
                .iter()
                .any(|old| old.id == account.id && old.needs_reauthentication)
    })
}

/// 计算单条请求的有效冲突状态：非打开状态固定为 `Unknown`，否则优先取已知缓存再回退条目自身字段。
pub fn effective_conflict_status_for(
    request: &PullRequest,
    conflict_statuses: &HashMap<PullRequestId, PullRequestConflictStatus>,
) -> PullRequestConflictStatus {
    if request.state != PullRequestState::Open {
        return PullRequestConflictStatus::Unknown;
    }

    if let Some(&cached) = conflict_statuses.get(&request.id)
        && cached != PullRequestConflictStatus::Unknown
    {
        return cached;
    }

    request.conflict_status
}

/// 能否回复指定评论：有可用账号时，代码评审评论在 GitHub 与 GitLab 均可回复；其余评论取决于服务支持。
pub fn can_reply(
    comment: &PullRequestComment,
    service: Option<HostingService>,
    has_account: bool,
) -> bool {
    if !has_account {
        return false;
    }

    comment.is_review_comment || service.is_some_and(HostingService::supports_comment_replies)
}

/// 能否修改或删除指定评论：评论作者为当前账号（忽略大小写）且内容非空。
pub fn can_modify_comment(comment: &PullRequestComment, current_user: Option<&str>) -> bool {
    let Some(username) = current_user else {
        return false;
    };

    !comment.body.is_empty() && comment.author.username.eq_ignore_ascii_case(username)
}

/// 能否修改请求描述：请求作者为当前账号（忽略大小写）。
pub fn can_edit_description(request: &PullRequest, current_user: Option<&str>) -> bool {
    current_user.is_some_and(|username| request.author.username.eq_ignore_ascii_case(username))
}

/// 能否修改请求标题：请求作者为当前账号（忽略大小写）。
pub fn can_edit_title(request: &PullRequest, current_user: Option<&str>) -> bool {
    current_user.is_some_and(|username| request.author.username.eq_ignore_ascii_case(username))
}

/// 能否增删请求的标签：有可用账号即可（项目写权限由服务端核对）。
pub fn can_edit_labels(has_account: bool) -> bool {
    has_account
}

/// 能否编辑请求的标题、描述与目标分支：作者为当前账号且源分支所在项目仍存在。
pub fn can_edit_pull_request(request: &PullRequest, current_user: Option<&str>) -> bool {
    if request.source.project.is_none() {
        return false;
    }

    current_user.is_some_and(|username| request.author.username.eq_ignore_ascii_case(username))
}

/// 能否检出请求为本地分支（严格对齐 `RepositorySession+PullRequestComments.swift`）。
pub fn can_check_out_pull_request(
    request: &PullRequest,
    can_write: bool,
    selected_remote: Option<&str>,
    branches: &[RepositoryReference],
    divergence: &HashMap<String, ReferenceDivergence>,
    head_branch: Option<&str>,
) -> bool {
    let Some(remote) = selected_remote else {
        return false;
    };

    if !can_write {
        return false;
    }

    if request.is_from_fork() {
        return true;
    }

    let tracking = format!("refs/remotes/{remote}/{}", request.source.branch);

    let Some(branch) = branches
        .iter()
        .find(|item| item.is_local() && item.upstream.as_deref() == Some(tracking.as_str()))
    else {
        return true;
    };

    if divergence
        .get(&branch.id)
        .is_some_and(|counts| counts.ahead > 0)
    {
        return false;
    }

    let is_current = head_branch.is_some_and(|head| head == branch.name());

    !(is_current
        && !request.source.sha.is_empty()
        && branch.object_id.eq_ignore_ascii_case(&request.source.sha))
}

/// 仓库级 Pull Request / Merge Request 主干无头状态机。
pub struct RepositoryPullRequestStateEngine {
    /// CI/CD 检查子状态机。
    pub checks: Arc<PullRequestChecksStateEngine>,

    /// 讨论提交与参与者子状态机。
    pub conversation: Arc<PullRequestConversationStateEngine>,

    /// 请求提交与变更集双版本比较子状态机（共享持久化端口）。
    pub comparison: Arc<RevisionComparisonEngine>,

    /// 持久化端口（读写 `PullRequestAssociations` 与 `PullRequestServices`），支持运行时替换（如测试注入内存实现）。
    persistence: RwLock<Arc<dyn PersistencePort>>,

    /// 可注入时钟。
    clock: Arc<dyn PrClock>,

    /// 受互斥锁保护的内部状态。
    inner: Arc<Mutex<PullRequestStateInner>>,

    /// 可选主状态变更事件回调（绝不在持锁期间调用）。
    event_sink: Option<PullRequestStateEventSink>,

    /// 额外动态注册的状态变更监听器（绝不在持锁期间调用）。
    listeners: Mutex<(u64, HashMap<u64, PullRequestStateEventSink>)>,
}

impl RepositoryPullRequestStateEngine {
    /// 列表未知冲突状态后台探测并发上限。
    pub const CONFLICT_CONCURRENCY: usize = 4;

    /// 列表冲突状态缓存有效期（秒）。
    pub const CONFLICT_CACHE_TTL_SECS: f64 = 60.0;

    /// 分支整理 PR、Issue 与项目成员缓存有效期（秒）。
    pub const CACHE_TTL_SECS: f64 = 60.0;

    /// 分支整理最多拉取的请求页数。
    pub const BRANCH_REQUESTS_MAX_PAGES: i64 = 3;

    /// 使用生产默认时钟与轮询延时器创建状态机。
    pub fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self::with_dependencies(
            persistence,
            Arc::new(SystemPrClock),
            Arc::new(TokioPrPollSleeper),
            None,
            None,
            None,
        )
    }

    /// 使用各子模块事件回调创建状态机（供挂载到 `RepositoryEngineHandle`）。
    pub fn with_event_sinks(
        persistence: Arc<dyn PersistencePort>,
        state_sink: PullRequestStateEventSink,
        checks_sink: PullRequestChecksEventSink,
        conversation_sink: PullRequestConversationEventSink,
    ) -> Self {
        Self::with_dependencies(
            persistence,
            Arc::new(SystemPrClock),
            Arc::new(TokioPrPollSleeper),
            Some(state_sink),
            Some(checks_sink),
            Some(conversation_sink),
        )
    }

    /// 使用可注入时钟、轮询延时器与事件回调创建状态机（用于零延时单元测试）。
    pub fn with_dependencies(
        persistence: Arc<dyn PersistencePort>,
        clock: Arc<dyn PrClock>,
        sleeper: Arc<dyn PrPollSleeper>,
        state_sink: Option<PullRequestStateEventSink>,
        checks_sink: Option<PullRequestChecksEventSink>,
        conversation_sink: Option<PullRequestConversationEventSink>,
    ) -> Self {
        let comparison = Arc::new(RevisionComparisonEngine::new(Arc::clone(&persistence)));
        let checks = Arc::new(PullRequestChecksStateEngine::with_dependencies(
            Arc::clone(&clock),
            sleeper,
            checks_sink,
        ));
        let conversation = match conversation_sink {
            Some(sink) => Arc::new(PullRequestConversationStateEngine::with_event_sink(sink)),
            None => Arc::new(PullRequestConversationStateEngine::new()),
        };

        Self {
            checks,
            conversation,
            comparison,
            persistence: RwLock::new(persistence),
            clock,
            inner: Arc::new(Mutex::new(PullRequestStateInner::default())),
            event_sink: state_sink,
            listeners: Mutex::new((0, HashMap::new())),
        }
    }

    /// 替换底层持久化端口，并同步更新内部双版本比较状态机。
    pub fn set_persistence(&self, persistence: Arc<dyn PersistencePort>) {
        self.comparison.set_persistence(Arc::clone(&persistence));
        *self
            .persistence
            .write()
            .expect("pull request persistence lock poisoned") = persistence;
    }

    /// 读取当前持久化端口共享引用。
    fn current_persistence(&self) -> Arc<dyn PersistencePort> {
        Arc::clone(
            &self
                .persistence
                .read()
                .expect("pull request persistence lock poisoned"),
        )
    }

    /// 注册状态变更监听器，返回用于注销的订阅编号。
    pub fn subscribe_changes(&self, sink: PullRequestStateEventSink) -> u64 {
        let mut guard = self
            .listeners
            .lock()
            .expect("pull request listeners lock poisoned");
        guard.0 = guard.0.saturating_add(1);
        let id = guard.0;
        guard.1.insert(id, sink);
        id
    }

    /// 注销指定编号的状态变更监听器。
    pub fn unsubscribe_changes(&self, id: u64) {
        self.listeners
            .lock()
            .expect("pull request listeners lock poisoned")
            .1
            .remove(&id);
    }

    /// 读取完整只读状态快照。
    pub fn snapshot(&self) -> PullRequestStateSnapshot {
        let guard = self
            .inner
            .lock()
            .expect("pull request engine lock poisoned");

        PullRequestStateSnapshot {
            revision: guard.revision,
            location: guard.location.clone(),
            remotes: guard.remotes.clone(),
            selected_remote: guard.selected_remote.clone(),
            target: guard.target.clone(),
            has_read_remotes: guard.has_read_remotes,
            includes_closed: guard.includes_closed,
            items: guard.items.clone(),
            next_page: guard.next_page,
            is_loading: guard.is_loading,
            is_loaded: guard.is_loaded,
            failure: guard.failure.clone(),
            failure_error: guard.failure_error.clone(),
            selected_id: guard.selected_id.clone(),
            detail: guard.detail.clone(),
            comments: guard.comments.clone(),
            events: guard.events.clone(),
            review_threads: guard.review_threads.clone(),
            is_loading_detail: guard.is_loading_detail,
            detail_failure: guard.detail_failure.clone(),
            detail_revision: guard.detail_revision,
            is_editing_labels: guard.is_editing_labels,
            needs_fetch: guard.needs_fetch,
            page: guard.page,
            conflict_statuses: guard.conflict_statuses.clone(),
            branch_requests: guard.branch_requests.clone(),
            branch_requests_failure: guard.branch_requests_failure.clone(),
        }
    }

    /// 返回选中远端对应的托管服务类型；远端读出前从持久化 `PullRequestServices` 回退。
    pub fn resolved_service(
        &self,
        repository: Option<&EngineRepositoryLocation>,
    ) -> Option<HostingService> {
        let (has_read_remotes, target_service, stored_location) = {
            let guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            (
                guard.has_read_remotes,
                guard.target.as_ref().and_then(PullRequestTarget::service),
                guard.location.clone(),
            )
        };

        if has_read_remotes {
            return target_service;
        }

        let effective_repo = repository.or(stored_location.as_ref());
        let persistence = self.current_persistence();
        effective_repo.and_then(|repo| PullRequestServices::stored(repo, persistence.as_ref()))
    }

    /// 选中远端对应 GitLab 时返回 `true`（使用 “Merge Request” 称谓），其余返回 `false`。
    pub fn uses_merge_requests(&self, repository: Option<&EngineRepositoryLocation>) -> bool {
        self.resolved_service(repository) == Some(HostingService::GitLab)
    }

    /// 返回当前选中的远端获取地址。
    pub fn selected_remote_url(&self) -> Option<String> {
        let guard = self
            .inner
            .lock()
            .expect("pull request engine lock poisoned");
        selected_remote_url_locked(&guard)
    }

    /// 返回当前解析到的托管账号（若为 `PullRequestTarget::Resolved`）。
    pub fn resolved_account(&self) -> Option<HostingAccount> {
        let guard = self
            .inner
            .lock()
            .expect("pull request engine lock poisoned");

        match &guard.target {
            Some(PullRequestTarget::Resolved { account, .. }) => Some(account.clone()),
            _ => None,
        }
    }

    /// 返回当前解析到的项目路径（`Resolved` 或 `ChooseAccount`）。
    pub fn resolved_project(&self) -> Option<String> {
        let guard = self
            .inner
            .lock()
            .expect("pull request engine lock poisoned");

        match &guard.target {
            Some(PullRequestTarget::Resolved { project, .. })
            | Some(PullRequestTarget::ChooseAccount { project, .. }) => Some(project.clone()),
            _ => None,
        }
    }

    /// 设置当前仓库位置。
    pub fn set_location(&self, location: Option<EngineRepositoryLocation>) {
        let mut guard = self
            .inner
            .lock()
            .expect("pull request engine lock poisoned");
        guard.location = location;
    }

    /// 设置详情当前展示的分段页。
    pub fn set_page(&self, page: PullRequestDetailPage) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.page == page {
                return;
            }

            guard.page = page;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 切换是否包含已关闭和已合并请求的筛选，返回状态是否确实发生变化。
    pub fn set_includes_closed(&self, includes_closed: bool) -> bool {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.includes_closed == includes_closed {
                return false;
            }

            guard.includes_closed = includes_closed;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
        true
    }

    /// 设置已读出的远端配置列表，沿用仍存在的已选远端，否则选 `origin` 或第一项。
    pub fn set_remotes(&self, remotes: Vec<RemoteConfiguration>) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            select_remotes_locked(&mut guard, remotes);
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 切换选中的远端：清空旧远端列表、冲突缓存、CI 状态、分支请求、Issue 与成员缓存及详情，返回是否实际切换。
    pub fn select_remote(&self, name: &str) -> bool {
        let (cancels, member_slot, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.selected_remote.as_deref() == Some(name) {
                return false;
            }

            guard.selected_remote = Some(name.to_owned());
            guard.items.clear();
            guard.next_page = None;
            guard.selected_id = None;
            guard.cache_generation = guard.cache_generation.saturating_add(1);

            let mut cancels = clear_conflicts_locked(&mut guard);
            clear_detail_locked(&mut guard, &mut cancels);

            if let Some(cancel) = guard.branch_requests_cancel.take() {
                cancels.push(cancel);
            }

            guard.branch_requests = None;
            guard.branch_requests_failure = None;
            guard.branch_requests_ts = None;
            guard.issue_cache = None;
            let member_slot = guard.member_cache.take();

            let payload = bump_revision_locked(&mut guard);
            (cancels, member_slot, payload)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        if let Some(slot) = member_slot {
            slot.abort();
        }

        self.checks.close();
        self.comparison.close();
        self.conversation.close();
        self.emit(payload);
        true
    }

    /// 选中或取消选中一个请求；切选时立即清空旧详情并通知外部按需重新拉取。
    pub fn select_item(&self, id: Option<PullRequestId>) -> bool {
        let (cancels, should_close_children, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.selected_id == id && (id.is_none() || guard.detail.is_some()) {
                return false;
            }

            guard.selected_id = id;
            let mut cancels = Vec::new();
            clear_detail_locked(&mut guard, &mut cancels);
            let payload = bump_revision_locked(&mut guard);
            (cancels, true, payload)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        if should_close_children {
            self.comparison.close();
            self.conversation.close();
            self.checks.clear_selected();
        }

        self.emit(payload);
        true
    }

    /// 按选中远端地址、已登录账号与手动关联解析 `PullRequestTarget`；若已读出远端则持久化服务类型。
    pub fn resolve_target(&self, accounts: &[HostingAccount]) -> Option<PullRequestTarget> {
        let persistence = self.current_persistence();
        let associations = PullRequestAssociations::load(persistence.as_ref());

        let (resolved, service_to_store, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            let url = selected_remote_url_locked(&guard);
            let target = url.map(|u| PullRequestTarget::resolve(&u, accounts, &associations));
            guard.target = target.clone();

            let store = if guard.has_read_remotes {
                guard
                    .location
                    .clone()
                    .map(|loc| (loc, target.as_ref().and_then(PullRequestTarget::service)))
            } else {
                None
            };

            let payload = bump_revision_locked(&mut guard);
            (target, store, payload)
        };

        if let Some((location, service)) = service_to_store {
            PullRequestServices::store(service, &location, persistence.as_ref());
        }

        self.emit(payload);
        resolved
    }

    /// 首次进入请求视图时是否需要加载列表。
    pub fn should_reload_on_enter(&self) -> bool {
        !self
            .inner
            .lock()
            .expect("pull request engine lock poisoned")
            .is_loaded
    }

    /// 恢复窗口视图时是否需要重载请求列表。
    pub fn should_reload_on_restore(&self, is_pr_view: bool) -> bool {
        is_pr_view
    }

    /// 手动点击刷新时是否需要重载请求列表。
    pub fn should_reload_on_manual_refresh(&self, is_pr_view: bool) -> bool {
        is_pr_view
    }

    /// 结合 `is_loaded` 状态判断账号变更是否要求重载请求列表。
    pub fn should_reload_on_accounts_change(
        &self,
        previous: &[HostingAccount],
        current: &[HostingAccount],
    ) -> bool {
        let is_loaded = self
            .inner
            .lock()
            .expect("pull request engine lock poisoned")
            .is_loaded;

        is_loaded && accounts_change_requires_reload(previous, current)
    }

    /// 判断远端配置摘要变化后应执行的动作。
    pub fn remotes_change_action(
        &self,
        previous: Option<&HashMap<String, String>>,
        current: Option<&HashMap<String, String>>,
    ) -> PullRequestRemotesChangeAction {
        let Some(current) = current else {
            return PullRequestRemotesChangeAction::None;
        };

        if previous == Some(current) {
            return PullRequestRemotesChangeAction::None;
        }

        let is_loaded = self
            .inner
            .lock()
            .expect("pull request engine lock poisoned")
            .is_loaded;

        if !is_loaded {
            return PullRequestRemotesChangeAction::ReadRemotesOnly;
        }

        if previous.is_none() {
            return PullRequestRemotesChangeAction::None;
        }

        PullRequestRemotesChangeAction::ReloadList
    }

    /// 返回请求的有效合并冲突状态（非打开固定为 `Unknown`）。
    pub fn effective_conflict_status(&self, request: &PullRequest) -> PullRequestConflictStatus {
        let guard = self
            .inner
            .lock()
            .expect("pull request engine lock poisoned");
        effective_conflict_status_for(request, &guard.conflict_statuses)
    }

    /// 尝试获取标签编辑锁；若已在编辑中返回 `false` 拒绝重入。
    pub fn begin_label_edit(&self) -> bool {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.is_editing_labels {
                return false;
            }

            guard.is_editing_labels = true;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
        true
    }

    /// 释放标签编辑锁。
    pub fn end_label_edit(&self) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if !guard.is_editing_labels {
                return;
            }

            guard.is_editing_labels = false;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 当前是否允许发起标签增删操作（未处于编辑锁且未在读取详情）。
    pub fn can_edit_labels_now(&self) -> bool {
        let guard = self
            .inner
            .lock()
            .expect("pull request engine lock poisoned");
        !guard.is_editing_labels && !guard.is_loading_detail
    }

    /// 直接写入单条请求的合并冲突状态（供外部缓存回写与测试规则验证）。
    pub fn set_conflict_status(&self, id: PullRequestId, status: PullRequestConflictStatus) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            guard.conflict_statuses.insert(id, status);
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 标记一轮列表加载开始（递增代次、取消旧加载任务并置位 `is_loading`），返回本轮代次。
    pub fn begin_loading(&self, location: Option<EngineRepositoryLocation>) -> u64 {
        let (generation, old_cancel, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            guard.list_generation = guard.list_generation.saturating_add(1);
            let old_cancel = guard.list_cancel.take();

            if let Some(loc) = location {
                guard.location = Some(loc);
            }

            guard.is_loading = true;
            let payload = bump_revision_locked(&mut guard);
            (guard.list_generation, old_cancel, payload)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(payload);
        generation
    }

    /// 当列表加载代次仍匹配时写入读出的远端并解析目标，返回代次是否仍然有效。
    pub fn apply_remotes_if_current(
        &self,
        generation: u64,
        remotes: Vec<RemoteConfiguration>,
        accounts: &[HostingAccount],
    ) -> bool {
        let persistence = self.current_persistence();
        let associations = PullRequestAssociations::load(persistence.as_ref());

        let outcome = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.list_generation != generation {
                None
            } else {
                select_remotes_locked(&mut guard, remotes);

                let url = selected_remote_url_locked(&guard);
                let target = url.map(|u| PullRequestTarget::resolve(&u, accounts, &associations));
                let service = target.as_ref().and_then(PullRequestTarget::service);
                guard.target = target;

                let store = guard.location.clone().map(|loc| (loc, service));
                Some((store, bump_revision_locked(&mut guard)))
            }
        };

        let Some((store, payload)) = outcome else {
            return false;
        };

        if let Some((location, service)) = store {
            PullRequestServices::store(service, &location, persistence.as_ref());
        }

        self.emit(payload);
        true
    }

    /// 当前远端没有可用客户端或项目时结束本轮加载：清空列表与失败态并标记已加载。
    pub fn finish_without_client(&self, generation: u64) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.list_generation != generation {
                return;
            }

            guard.items.clear();
            guard.next_page = None;
            guard.failure = None;
            guard.failure_error = None;
            guard.is_loading = false;
            guard.is_loaded = true;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 列表前置步骤失败（如读取远端失败）且代次仍匹配时记录失败并结束加载。
    pub fn record_load_failure(&self, generation: u64, failure: CoreFailure) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.list_generation != generation {
                return;
            }

            guard.failure = Some(failure);
            guard.failure_error = None;
            guard.is_loading = false;
            guard.is_loaded = true;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 无对应远端目标时清空分支整理请求并记下本次检查时刻（60 秒内不重复探测）。
    pub fn clear_branch_requests(&self) {
        let now = self.clock.now_unix_secs();

        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            guard.branch_requests_ts = Some(now);
            guard.branch_requests = None;
            guard.branch_requests_failure = None;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 仅静默读出远端并解析目标（请求列表尚未加载时供新建请求表单使用）。
    pub async fn execute_read_remotes(
        &self,
        runner: &GitRunner,
        location: EngineRepositoryLocation,
        accounts: &[HostingAccount],
        outer_cancel: &CancelToken,
    ) {
        let expected_gen = {
            let guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.is_loading || guard.is_loaded {
                return;
            }

            guard.list_generation
        };

        let Ok(remotes) = read_remote_configs(runner, outer_cancel.clone()).await else {
            return;
        };

        if outer_cancel.is_cancelled() {
            return;
        }

        let persistence = self.current_persistence();
        let associations = PullRequestAssociations::load(persistence.as_ref());

        let outcome = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.list_generation != expected_gen || guard.is_loading || guard.is_loaded {
                None
            } else {
                guard.location = Some(location.clone());
                select_remotes_locked(&mut guard, remotes);

                let url = selected_remote_url_locked(&guard);
                let target = url.map(|u| PullRequestTarget::resolve(&u, accounts, &associations));
                let service = target.as_ref().and_then(PullRequestTarget::service);
                guard.target = target;

                Some((service, bump_revision_locked(&mut guard)))
            }
        };

        if let Some((service, payload)) = outcome {
            PullRequestServices::store(service, &location, persistence.as_ref());
            self.emit(payload);
        }
    }

    /// 加载请求列表并按需追页直到找到先前选中的请求、达到原条数上限或无下一页。
    ///
    /// 整次追页循环合并记为 **1 条** Activity（`PullRequestOperationKind::Load`）。
    pub async fn execute_load_list(
        &self,
        project: &str,
        client: Arc<HostingClient>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) -> Result<Vec<PullRequest>, HostingError> {
        let (
            generation,
            task_cancel,
            old_cancel,
            target_selected,
            previous_count,
            includes_closed,
            location,
            begin_payload,
        ) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if outer_cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            guard.list_generation = guard.list_generation.saturating_add(1);
            let next_cancel = Arc::new(CancelToken::new());
            let old_cancel = guard.list_cancel.replace(Arc::clone(&next_cancel));
            guard.is_loading = true;

            let target_selected = guard.selected_id.clone();
            let previous_count = guard.items.len();
            let includes_closed = guard.includes_closed;
            let location = guard.location.clone();
            let payload = bump_revision_locked(&mut guard);

            (
                guard.list_generation,
                next_cancel,
                old_cancel,
                target_selected,
                previous_count,
                includes_closed,
                location,
                payload,
            )
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(begin_payload);

        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &task_cancel);
        let sink: Arc<dyn PrActivitySink> =
            activity_sink.unwrap_or_else(|| Arc::new(NoopPrActivitySink));

        let token = sink.begin(
            OperationDescriptor::Hosting(HostingOperationKind::PullRequest {
                kind: PullRequestOperationKind::Load,
                service: client.instance.service,
            }),
            location.clone(),
        );

        let load_result: Result<(Vec<PullRequest>, Option<i64>), HostingError> = async {
            let mut accumulated: Vec<PullRequest> = Vec::new();
            let mut seen_ids: HashSet<PullRequestId> = HashSet::new();
            let mut page = Some(1_i64);

            while let Some(current) = page {
                if combined_cancel.is_cancelled() {
                    return Err(HostingError::Cancelled);
                }

                let fetched = client
                    .pull_requests(project, current, includes_closed, combined_cancel.clone())
                    .await?;

                for item in fetched.items {
                    if seen_ids.insert(item.id.clone()) {
                        accumulated.push(item);
                    }
                }

                page = fetched.next_page;

                let should_continue = match target_selected.as_ref() {
                    Some(selected) => {
                        accumulated.len() < previous_count
                            && !seen_ids.contains(selected)
                            && page.is_some()
                    }

                    None => false,
                };

                if !should_continue {
                    break;
                }
            }

            Ok((accumulated, page))
        }
        .await;

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        match load_result {
            Ok((items, next_page)) => {
                sink.finish(token, false, None);

                let (cancels_to_abort, cleared_detail, payload) = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("pull request engine lock poisoned");

                    if combined_cancel.is_cancelled() || guard.list_generation != generation {
                        return Ok(Vec::new());
                    }

                    guard.items = items.clone();
                    guard.next_page = next_page;
                    guard.failure = None;
                    guard.failure_error = None;
                    guard.is_loading = false;
                    guard.is_loaded = true;

                    let mut cancels = Vec::new();
                    let mut cleared_detail = false;

                    if let Some(selected) = guard.selected_id.as_ref()
                        && !guard.items.iter().any(|item| &item.id == selected)
                    {
                        guard.selected_id = None;
                        clear_detail_locked(&mut guard, &mut cancels);
                        cleared_detail = true;
                    }

                    (cancels, cleared_detail, bump_revision_locked(&mut guard))
                };

                for cancel in cancels_to_abort {
                    cancel.cancel();
                }

                if cleared_detail {
                    self.comparison.close();
                    self.conversation.close();
                    self.checks.clear_selected();
                }

                self.emit(payload);
                Ok(items)
            }

            Err(HostingError::Cancelled) => {
                sink.finish(token, true, None);
                self.finish_cancelled_list(generation);
                Err(HostingError::Cancelled)
            }

            Err(error) => {
                let core_failure = hosting_error_to_core_failure(&error, None);
                sink.finish(token, false, Some(core_failure.clone()));

                let payload = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("pull request engine lock poisoned");

                    if combined_cancel.is_cancelled() || guard.list_generation != generation {
                        None
                    } else {
                        guard.failure = Some(core_failure);
                        guard.failure_error = Some(error.clone());
                        guard.is_loading = false;
                        guard.is_loaded = true;
                        Some(bump_revision_locked(&mut guard))
                    }
                };

                if let Some(p) = payload {
                    self.emit(p);
                }

                Err(error)
            }
        }
    }

    /// 翻页加载更多请求：从 `next_page` 拉取下一页并按 `id` 去重追加，返回新增条目列表。
    pub async fn execute_load_more(
        &self,
        project: &str,
        client: Arc<HostingClient>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) -> Result<Vec<PullRequest>, HostingError> {
        let (generation, page, includes_closed, location, task_cancel, begin_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.is_loading {
                return Ok(Vec::new());
            }

            let Some(page) = guard.next_page else {
                return Ok(Vec::new());
            };

            guard.is_loading = true;
            let next_cancel = Arc::new(CancelToken::new());
            guard.list_cancel = Some(Arc::clone(&next_cancel));

            let payload = bump_revision_locked(&mut guard);

            (
                guard.list_generation,
                page,
                guard.includes_closed,
                guard.location.clone(),
                next_cancel,
                payload,
            )
        };

        self.emit(begin_payload);

        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &task_cancel);
        let sink: Arc<dyn PrActivitySink> =
            activity_sink.unwrap_or_else(|| Arc::new(NoopPrActivitySink));

        let token = sink.begin(
            OperationDescriptor::Hosting(HostingOperationKind::PullRequest {
                kind: PullRequestOperationKind::Load,
                service: client.instance.service,
            }),
            location,
        );

        let result = client
            .pull_requests(project, page, includes_closed, combined_cancel.clone())
            .await;

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        match result {
            Ok(fetched) => {
                sink.finish(token, false, None);

                let (added, payload) = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("pull request engine lock poisoned");

                    if combined_cancel.is_cancelled() || guard.list_generation != generation {
                        return Ok(Vec::new());
                    }

                    let existing: HashSet<PullRequestId> =
                        guard.items.iter().map(|item| item.id.clone()).collect();

                    let mut added = Vec::new();

                    for item in fetched.items {
                        if !existing.contains(&item.id) {
                            guard.items.push(item.clone());
                            added.push(item);
                        }
                    }

                    guard.next_page = fetched.next_page;
                    guard.is_loading = false;

                    (added, bump_revision_locked(&mut guard))
                };

                self.emit(payload);
                Ok(added)
            }

            Err(HostingError::Cancelled) => {
                sink.finish(token, true, None);
                self.finish_cancelled_list(generation);
                Err(HostingError::Cancelled)
            }

            Err(error) => {
                let core_failure = hosting_error_to_core_failure(&error, None);
                sink.finish(token, false, Some(core_failure.clone()));

                let payload = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("pull request engine lock poisoned");

                    if combined_cancel.is_cancelled() || guard.list_generation != generation {
                        None
                    } else {
                        guard.failure = Some(core_failure);
                        guard.failure_error = Some(error.clone());
                        guard.is_loading = false;
                        guard.is_loaded = true;
                        Some(bump_revision_locked(&mut guard))
                    }
                };

                if let Some(p) = payload {
                    self.emit(p);
                }

                Err(error)
            }
        }
    }

    /// 并行加载所选请求的详情与完整讨论区（合并记 1 条 Activity `.load_detail`），
    /// 回写冲突状态并按需更新 `comparison` 与 `conversation`。
    pub async fn execute_load_detail(
        &self,
        id: PullRequestId,
        client: Arc<HostingClient>,
        runner: Option<&GitRunner>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) -> Result<(), HostingError> {
        let (generation, task_cancel, old_cancel, location, selected_remote, begin_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if outer_cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            guard.selected_id = Some(id.clone());
            guard.detail_generation = guard.detail_generation.saturating_add(1);
            let next_cancel = Arc::new(CancelToken::new());
            let old_cancel = guard.detail_cancel.replace(Arc::clone(&next_cancel));
            guard.is_loading_detail = true;

            let location = guard.location.clone();
            let remote = guard.selected_remote.clone();
            let payload = bump_revision_locked(&mut guard);

            (
                guard.detail_generation,
                next_cancel,
                old_cancel,
                location,
                remote,
                payload,
            )
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(begin_payload);

        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &task_cancel);
        let sink: Arc<dyn PrActivitySink> =
            activity_sink.unwrap_or_else(|| Arc::new(NoopPrActivitySink));

        let token = sink.begin(
            OperationDescriptor::Hosting(HostingOperationKind::PullRequest {
                kind: PullRequestOperationKind::LoadDetail,
                service: client.instance.service,
            }),
            location.clone(),
        );

        let fetch_result = tokio::try_join!(
            client.pull_request(&id, combined_cancel.clone()),
            client.discussion(&id, combined_cancel.clone()),
        );

        match fetch_result {
            Ok((loaded_detail, discussion)) => {
                sink.finish(token, false, None);

                let (applied, applied_payload) = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("pull request engine lock poisoned");

                    if combined_cancel.is_cancelled()
                        || guard.detail_generation != generation
                        || guard.selected_id.as_ref() != Some(&id)
                    {
                        let reset_payload =
                            if guard.detail_generation == generation && guard.is_loading_detail {
                                guard.is_loading_detail = false;
                                Some(bump_revision_locked(&mut guard))
                            } else {
                                None
                            };

                        (false, reset_payload)
                    } else {
                        guard.detail = Some(loaded_detail.clone());
                        guard.comments = discussion.comments;
                        guard.events = discussion.events;
                        guard.review_threads = discussion.review_threads;
                        guard.detail_failure = None;
                        guard.detail_revision = guard.detail_revision.saturating_add(1);

                        if loaded_detail.conflict_status != PullRequestConflictStatus::Unknown {
                            guard
                                .conflict_statuses
                                .insert(id.clone(), loaded_detail.conflict_status);
                        }

                        replace_item_if_present_locked(&mut guard, &loaded_detail);

                        if runner.is_none() {
                            guard.is_loading_detail = false;
                        }

                        (true, Some(bump_revision_locked(&mut guard)))
                    }
                };

                if let Some(payload) = applied_payload {
                    self.emit(payload);
                }

                if !applied {
                    if let Some(handle) = bridge_handle {
                        handle.abort();
                    }

                    return Ok(());
                }

                if let Some(git_runner) = runner {
                    let compare_res = self
                        .open_comparison_for_detail(
                            &loaded_detail,
                            selected_remote.as_deref(),
                            git_runner,
                            generation,
                            &id,
                            &combined_cancel,
                        )
                        .await;

                    if let Err(failure) = compare_res {
                        let err_payload = {
                            let mut guard = self
                                .inner
                                .lock()
                                .expect("pull request engine lock poisoned");

                            if !combined_cancel.is_cancelled()
                                && guard.detail_generation == generation
                                && guard.selected_id.as_ref() == Some(&id)
                            {
                                guard.detail_failure = Some(*failure);
                                guard.is_loading_detail = false;
                                Some(bump_revision_locked(&mut guard))
                            } else if guard.detail_generation == generation
                                && guard.is_loading_detail
                            {
                                guard.is_loading_detail = false;
                                Some(bump_revision_locked(&mut guard))
                            } else {
                                None
                            }
                        };

                        if let Some(p) = err_payload {
                            self.emit(p);
                        }
                    } else {
                        let done_payload = {
                            let mut guard = self
                                .inner
                                .lock()
                                .expect("pull request engine lock poisoned");

                            if guard.detail_generation == generation {
                                guard.is_loading_detail = false;
                                Some(bump_revision_locked(&mut guard))
                            } else {
                                None
                            }
                        };

                        if let Some(p) = done_payload {
                            self.emit(p);
                        }
                    }
                }

                if let Some(handle) = bridge_handle {
                    handle.abort();
                }

                Ok(())
            }

            Err(HostingError::Cancelled) => {
                if let Some(handle) = bridge_handle {
                    handle.abort();
                }

                sink.finish(token, true, None);
                self.finish_cancelled_detail(generation);
                Err(HostingError::Cancelled)
            }

            Err(error) => {
                if let Some(handle) = bridge_handle {
                    handle.abort();
                }

                let core_failure = hosting_error_to_core_failure(&error, None);
                sink.finish(token, false, Some(core_failure.clone()));

                let payload = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("pull request engine lock poisoned");

                    if combined_cancel.is_cancelled()
                        || guard.detail_generation != generation
                        || guard.selected_id.as_ref() != Some(&id)
                    {
                        if guard.detail_generation == generation && guard.is_loading_detail {
                            guard.is_loading_detail = false;
                            Some(bump_revision_locked(&mut guard))
                        } else {
                            None
                        }
                    } else {
                        guard.detail_failure = Some(core_failure);
                        guard.is_loading_detail = false;
                        Some(bump_revision_locked(&mut guard))
                    }
                };

                if let Some(p) = payload {
                    self.emit(p);
                }

                Err(error)
            }
        }
    }

    /// 刷新列表内打开中请求的冲突状态：
    /// - 已知非 `Unknown`（如 GitLab）直接回写，不发请求；
    /// - `Unknown`（如 GitHub）在 60 秒内且 `(source_sha, target_sha)` 未变时跳过，其余按并发上限 4 静默拉取详情；
    /// - `restarts == true` 时递增代次并取消所有在途冲突探测任务。
    pub async fn execute_refresh_conflicts(
        &self,
        requests: &[PullRequest],
        restarts: bool,
        client: Arc<HostingClient>,
        outer_cancel: &CancelToken,
    ) {
        let now = self.clock.now_unix_secs();

        let (generation, task_cancel, old_cancels, pending, immediate_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            let mut old_cancels = Vec::new();

            if restarts {
                guard.conflict_generation = guard.conflict_generation.saturating_add(1);
                old_cancels = std::mem::take(&mut guard.conflict_cancels);
            }

            let mut pending = Vec::new();
            let mut wrote_immediate = false;

            for request in requests {
                if request.state != PullRequestState::Open {
                    continue;
                }

                if request.conflict_status != PullRequestConflictStatus::Unknown {
                    guard
                        .conflict_statuses
                        .insert(request.id.clone(), request.conflict_status);
                    guard.conflict_readings.insert(
                        request.id.clone(),
                        ConflictReading {
                            source_sha: request.source.sha.clone(),
                            target_sha: request.target.sha.clone(),
                            timestamp: now,
                        },
                    );
                    wrote_immediate = true;
                    continue;
                }

                if let Some(reading) = guard.conflict_readings.get(&request.id)
                    && reading.source_sha == request.source.sha
                    && reading.target_sha == request.target.sha
                    && (now - reading.timestamp) < Self::CONFLICT_CACHE_TTL_SECS
                {
                    continue;
                }

                pending.push(request.clone());
            }

            let task_cancel = if pending.is_empty() {
                None
            } else {
                let cancel = Arc::new(CancelToken::new());
                guard.conflict_cancels.push(Arc::clone(&cancel));
                Some(cancel)
            };

            let immediate_payload = wrote_immediate.then(|| bump_revision_locked(&mut guard));

            (
                guard.conflict_generation,
                task_cancel,
                old_cancels,
                pending,
                immediate_payload,
            )
        };

        for cancel in old_cancels {
            cancel.cancel();
        }

        if let Some(payload) = immediate_payload {
            self.emit(payload);
        }

        let Some(task_cancel) = task_cancel else {
            return;
        };

        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &task_cancel);
        let semaphore = Arc::new(Semaphore::new(Self::CONFLICT_CONCURRENCY));
        let mut join_set = JoinSet::new();

        for request in pending {
            let sem = Arc::clone(&semaphore);
            let req_client = Arc::clone(&client);
            let req_cancel = combined_cancel.clone();

            join_set.spawn(async move {
                let permit = tokio::select! {
                    biased;

                    () = req_cancel.cancelled() => return (request, None),

                    acquired = sem.acquire_owned() => match acquired {
                        Ok(permit) => permit,
                        Err(_) => return (request, None),
                    },
                };

                if req_cancel.is_cancelled() {
                    drop(permit);
                    return (request, None);
                }

                // 静默忽略错误，不触发列表错误态。
                let loaded = req_client.pull_request(&request.id, req_cancel).await.ok();
                drop(permit);
                (request, loaded)
            });
        }

        while let Some(joined) = join_set.join_next().await {
            let Ok((request, Some(loaded))) = joined else {
                continue;
            };

            if combined_cancel.is_cancelled() {
                continue;
            }

            let finished_at = self.clock.now_unix_secs();

            let payload = {
                let mut guard = self
                    .inner
                    .lock()
                    .expect("pull request engine lock poisoned");

                if guard.conflict_generation != generation {
                    None
                } else {
                    guard.conflict_readings.insert(
                        request.id.clone(),
                        ConflictReading {
                            source_sha: request.source.sha,
                            target_sha: request.target.sha,
                            timestamp: finished_at,
                        },
                    );

                    if loaded.conflict_status != PullRequestConflictStatus::Unknown {
                        guard
                            .conflict_statuses
                            .insert(loaded.id.clone(), loaded.conflict_status);
                    }

                    replace_item_if_present_locked(&mut guard, &loaded);
                    Some(bump_revision_locked(&mut guard))
                }
            };

            if let Some(p) = payload {
                self.emit(p);
            }
        }

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            guard
                .conflict_cancels
                .retain(|item| !Arc::ptr_eq(item, &task_cancel));
        }
    }

    /// 取消所有在途冲突探测任务并清空冲突状态与节流缓存。
    pub fn clear_conflicts(&self) {
        let (cancels, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            let cancels = clear_conflicts_locked(&mut guard);
            let payload = bump_revision_locked(&mut guard);
            (cancels, payload)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        self.emit(payload);
    }

    /// 加载分支整理用的最近 3 页请求（合并记 1 条 Activity `.load`），60 秒内缓存命中直接返回。
    pub async fn execute_load_branch_requests(
        &self,
        project: &str,
        client: Arc<HostingClient>,
        repository: Option<EngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) {
        let now = self.clock.now_unix_secs();

        let (cache_generation, task_cancel, old_cancel) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if outer_cancel.is_cancelled() {
                return;
            }

            if let Some(ts) = guard.branch_requests_ts
                && (now - ts) < Self::CACHE_TTL_SECS
            {
                return;
            }

            let next_cancel = Arc::new(CancelToken::new());
            let old = guard
                .branch_requests_cancel
                .replace(Arc::clone(&next_cancel));
            (guard.cache_generation, next_cancel, old)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &task_cancel);
        let sink: Arc<dyn PrActivitySink> =
            activity_sink.unwrap_or_else(|| Arc::new(NoopPrActivitySink));

        let token = sink.begin(
            OperationDescriptor::Hosting(HostingOperationKind::PullRequest {
                kind: PullRequestOperationKind::Load,
                service: client.instance.service,
            }),
            repository.clone(),
        );

        let fetch_result: Result<HashMap<String, PullRequest>, HostingError> = async {
            let mut requests: HashMap<String, PullRequest> = HashMap::new();
            let mut page = Some(1_i64);

            while let Some(current) = page {
                if current > Self::BRANCH_REQUESTS_MAX_PAGES {
                    break;
                }

                if combined_cancel.is_cancelled() {
                    return Err(HostingError::Cancelled);
                }

                let fetched = client
                    .pull_requests(project, current, true, combined_cancel.clone())
                    .await?;

                for request in fetched.items {
                    if request.source.project.as_deref() == Some(project) {
                        requests
                            .entry(request.source.branch.clone())
                            .or_insert(request);
                    }
                }

                page = fetched.next_page;
            }

            Ok(requests)
        }
        .await;

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        match fetch_result {
            Ok(requests) => {
                sink.finish(token, false, None);

                let finished_at = self.clock.now_unix_secs();

                let payload = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("pull request engine lock poisoned");

                    if combined_cancel.is_cancelled() || guard.cache_generation != cache_generation
                    {
                        None
                    } else {
                        guard.branch_requests = Some(requests);
                        guard.branch_requests_failure = None;
                        guard.branch_requests_ts = Some(finished_at);
                        Some(bump_revision_locked(&mut guard))
                    }
                };

                if let Some(p) = payload {
                    self.emit(p);
                }
            }

            Err(HostingError::Cancelled) => {
                sink.finish(token, true, None);
            }

            Err(error) => {
                let failure = hosting_error_to_core_failure(&error, repository);
                sink.finish(token, false, Some(failure.clone()));

                let payload = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("pull request engine lock poisoned");

                    if combined_cancel.is_cancelled() || guard.cache_generation != cache_generation
                    {
                        None
                    } else {
                        guard.branch_requests = None;
                        guard.branch_requests_failure = Some(failure);
                        Some(bump_revision_locked(&mut guard))
                    }
                };

                if let Some(p) = payload {
                    self.emit(p);
                }
            }
        }
    }

    /// 读取提交信息 `#` 补全用的打开中 Issue（同一项目 60 秒缓存，失败不缓存且返回空列表）。
    pub async fn execute_load_open_issues(
        &self,
        project: &str,
        client: Arc<HostingClient>,
        repository: Option<EngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) -> Vec<HostingIssue> {
        let now = self.clock.now_unix_secs();

        let cache_generation = {
            let guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if outer_cancel.is_cancelled() {
                return Vec::new();
            }

            if let Some(cache) = guard.issue_cache.as_ref()
                && cache.project == project
                && (now - cache.timestamp) < Self::CACHE_TTL_SECS
            {
                return cache.issues.clone();
            }

            guard.cache_generation
        };

        let sink: Arc<dyn PrActivitySink> =
            activity_sink.unwrap_or_else(|| Arc::new(NoopPrActivitySink));

        let token = sink.begin(
            OperationDescriptor::Hosting(HostingOperationKind::LoadIssues),
            repository.clone(),
        );

        let result = client.open_issues(project, outer_cancel.clone()).await;

        match result {
            Ok(issues) => {
                sink.finish(token, false, None);

                let finished_at = self.clock.now_unix_secs();
                let mut guard = self
                    .inner
                    .lock()
                    .expect("pull request engine lock poisoned");

                if !outer_cancel.is_cancelled() && guard.cache_generation == cache_generation {
                    guard.issue_cache = Some(IssueCacheEntry {
                        project: project.to_owned(),
                        issues: issues.clone(),
                        timestamp: finished_at,
                    });
                }

                issues
            }

            Err(HostingError::Cancelled) => {
                sink.finish(token, true, None);
                Vec::new()
            }

            Err(error) => {
                sink.finish(
                    token,
                    false,
                    Some(hosting_error_to_core_failure(&error, repository)),
                );
                Vec::new()
            }
        }
    }

    /// 供单元测试确定性等待至少 `target` 个并发请求进入当前单飞成员缓存的复等路径。
    #[cfg(test)]
    pub(crate) async fn wait_for_member_waiters(&self, target: usize) {
        let mut rx = {
            let guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            guard
                .member_cache
                .as_ref()
                .expect("in-flight member cache slot should exist")
                .waiter_count_tx
                .subscribe()
        };

        let _ = rx.wait_for(|&count| count >= target).await;
    }

    /// 读取 `@` 提及补全用的项目成员：
    /// - 60 秒内命中同一项目直接复用；
    /// - 正在拉取中时经 `watch` 通道单飞复等，绝不重复发请求；
    /// - 拉取失败时按 `fetch_id` 精确移除槽位（绝不缓存失败），对外返回空列表降级为仅列参与者。
    pub async fn execute_load_members(
        &self,
        project: &str,
        client: Arc<HostingClient>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) -> Vec<HostingUser> {
        let now = self.clock.now_unix_secs();

        enum MemberLookup {
            Cached(Vec<HostingUser>),
            Wait(watch::Receiver<Option<Option<Vec<HostingUser>>>>),
            Fetch {
                slot: Arc<MemberCacheSlot>,
                old_slot: Option<Arc<MemberCacheSlot>>,
                location: Option<EngineRepositoryLocation>,
            },
        }

        let lookup = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if let Some(slot) = guard.member_cache.as_ref()
                && slot.project == project
                && (now - slot.timestamp) < Self::CACHE_TTL_SECS
            {
                let borrowed = slot.rx.borrow().clone();

                match borrowed {
                    Some(Some(users)) => MemberLookup::Cached(users),
                    Some(None) => MemberLookup::Cached(Vec::new()),
                    None => {
                        #[cfg(test)]
                        slot.waiter_count_tx.send_modify(|count| *count += 1);

                        MemberLookup::Wait(slot.rx.clone())
                    }
                }
            } else {
                guard.member_fetch_seq = guard.member_fetch_seq.saturating_add(1);
                let fetch_id = guard.member_fetch_seq;
                let (tx, rx) = watch::channel(None);

                #[cfg(test)]
                let (waiter_count_tx, _waiter_count_rx) = watch::channel(0usize);

                let slot = Arc::new(MemberCacheSlot {
                    fetch_id,
                    project: project.to_owned(),
                    timestamp: now,
                    cancel: Arc::new(CancelToken::new()),
                    tx,
                    rx,
                    #[cfg(test)]
                    waiter_count_tx,
                });

                let old_slot = guard.member_cache.replace(Arc::clone(&slot));
                let location = guard.location.clone();

                MemberLookup::Fetch {
                    slot,
                    old_slot,
                    location,
                }
            }
        };

        match lookup {
            MemberLookup::Cached(users) => users,

            MemberLookup::Wait(mut rx) => {
                let waited = tokio::select! {
                    biased;

                    () = outer_cancel.cancelled() => None,

                    res = rx.wait_for(|value| value.is_some()) => {
                        res.ok().and_then(|guard| guard.clone().flatten())
                    }
                };

                waited.unwrap_or_default()
            }

            MemberLookup::Fetch {
                slot,
                old_slot,
                location,
            } => {
                if let Some(old) = old_slot {
                    old.abort();
                }

                let mut rx = slot.rx.clone();
                let inner_for_task = Arc::clone(&self.inner);
                let project_owned = project.to_owned();
                let slot_for_task = Arc::clone(&slot);
                let sink: Arc<dyn PrActivitySink> =
                    activity_sink.unwrap_or_else(|| Arc::new(NoopPrActivitySink));

                // 共享单飞请求仅绑定槽位内部令牌，单个调用方的 `outer_cancel` 绝不中止其它等待者。
                tokio::spawn(async move {
                    let token = sink.begin(
                        OperationDescriptor::Hosting(HostingOperationKind::LoadMembers),
                        location.clone(),
                    );

                    let result = client
                        .members(&project_owned, (*slot_for_task.cancel).clone())
                        .await;

                    match result {
                        Ok(users) => {
                            sink.finish(token, false, None);
                            let _ = slot_for_task.tx.send(Some(Some(users)));
                        }

                        Err(HostingError::Cancelled) => {
                            sink.finish(token, true, None);
                            let _ = slot_for_task.tx.send(Some(None));
                            evict_member_slot_in_inner(&inner_for_task, slot_for_task.fetch_id);
                        }

                        Err(error) => {
                            sink.finish(
                                token,
                                false,
                                Some(hosting_error_to_core_failure(&error, location)),
                            );
                            let _ = slot_for_task.tx.send(Some(None));
                            evict_member_slot_in_inner(&inner_for_task, slot_for_task.fetch_id);
                        }
                    }
                });

                let waited = tokio::select! {
                    biased;

                    () = outer_cancel.cancelled() => None,

                    res = rx.wait_for(|value| value.is_some()) => {
                        res.ok().and_then(|guard| guard.clone().flatten())
                    }
                };

                waited.unwrap_or_default()
            }
        }
    }

    /// 清空当前选中请求的详情、比较、讨论提交与选中 CI 状态，并复位 `is_editing_labels`。
    pub fn clear_detail(&self) {
        let (cancels, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            let mut cancels = Vec::new();
            clear_detail_locked(&mut guard, &mut cancels);
            let payload = bump_revision_locked(&mut guard);
            (cancels, payload)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        self.comparison.close();
        self.conversation.close();
        self.checks.clear_selected();
        self.emit(payload);
    }

    /// 关闭仓库时清空并取消全部读取、缓存与子状态机。
    pub fn close(&self) {
        let (cancels, member_slot, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            let mut cancels = Vec::new();

            guard.list_generation = guard.list_generation.saturating_add(1);
            guard.cache_generation = guard.cache_generation.saturating_add(1);

            if let Some(cancel) = guard.list_cancel.take() {
                cancels.push(cancel);
            }

            if let Some(cancel) = guard.branch_requests_cancel.take() {
                cancels.push(cancel);
            }

            let conflict_cancels = clear_conflicts_locked(&mut guard);
            cancels.extend(conflict_cancels);
            clear_detail_locked(&mut guard, &mut cancels);

            let member_slot = guard.member_cache.take();
            guard.issue_cache = None;
            guard.branch_requests = None;
            guard.branch_requests_failure = None;
            guard.branch_requests_ts = None;
            guard.location = None;
            guard.has_read_remotes = false;
            guard.remotes.clear();
            guard.selected_remote = None;
            guard.target = None;
            guard.items.clear();
            guard.next_page = None;
            guard.is_loading = false;
            guard.is_loaded = false;
            guard.failure = None;
            guard.failure_error = None;
            guard.selected_id = None;

            let payload = bump_revision_locked(&mut guard);
            (cancels, member_slot, payload)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        if let Some(slot) = member_slot {
            slot.abort();
        }

        self.checks.close();
        self.comparison.close();
        self.conversation.close();
        self.emit(payload);
    }

    /// 源分支提交存在于本地仓库时打开比较并加载讨论提交与参与者，否则标记 `needs_fetch`。
    async fn open_comparison_for_detail(
        &self,
        request: &PullRequest,
        remote: Option<&str>,
        runner: &GitRunner,
        generation: u64,
        id: &PullRequestId,
        cancel: &CancelToken,
    ) -> Result<(), Box<CoreFailure>> {
        let present = has_commit(runner, &request.source.sha, cancel.clone())
            .await
            .map_err(|error| Box::new(pr_repo_error_to_core_failure(&error, None)))?;

        let base = if present {
            comparison_base(
                runner,
                request.merge_base.as_deref(),
                &request.target.branch,
                &request.target.sha,
                &request.source.sha,
                remote,
                cancel.clone(),
            )
            .await
            .map_err(|error| Box::new(pr_repo_error_to_core_failure(&error, None)))?
        } else {
            None
        };

        let is_still_current = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if cancel.is_cancelled()
                || guard.detail_generation != generation
                || guard.selected_id.as_ref() != Some(id)
            {
                false
            } else {
                guard.needs_fetch = base.is_none();
                true
            }
        };

        if !is_still_current {
            return Ok(());
        }

        let Some(base_sha) = base else {
            self.comparison.close();
            self.conversation.close();
            return Ok(());
        };

        self.comparison.open(
            ComparisonSide {
                id: base_sha.clone(),
                title: request.target.branch.clone(),
            },
            ComparisonSide {
                id: request.source.sha.clone(),
                title: request.source.branch.clone(),
            },
        );

        // 锁外打开 comparison 后二次核对 `(detail_generation, selected_id)`，防止并发切换或关闭被旧 PR 污染。
        let still_active_after_open = {
            let guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            !cancel.is_cancelled()
                && guard.detail_generation == generation
                && guard.selected_id.as_ref() == Some(id)
        };

        if !still_active_after_open {
            let current_base = self.comparison.base().map(|side| side.id);
            let current_target = self.comparison.target().map(|side| side.id);

            if current_base.as_deref() == Some(base_sha.as_str())
                && current_target.as_deref() == Some(request.source.sha.as_str())
            {
                self.comparison.close();
                self.conversation.close();
            }

            return Ok(());
        }

        self.conversation
            .execute_load(base_sha, request.source.sha.clone(), runner, cancel)
            .await;

        Ok(())
    }

    /// 列表读取被取消时复位 `is_loading`（仅匹配当前代次）。
    fn finish_cancelled_list(&self, generation: u64) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.list_generation != generation {
                return;
            }

            guard.is_loading = false;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 详情读取被取消时复位 `is_loading_detail`（仅匹配当前代次）。
    fn finish_cancelled_detail(&self, generation: u64) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");

            if guard.detail_generation != generation {
                return;
            }

            guard.is_loading_detail = false;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 锁外触发事件通知回调与全部已注册变更监听器。
    fn emit(&self, payload: (u64, usize)) {
        if let Some(sink) = &self.event_sink {
            sink(payload.0, payload.1);
        }

        let listeners: Vec<PullRequestStateEventSink> = self
            .listeners
            .lock()
            .expect("pull request listeners lock poisoned")
            .1
            .values()
            .cloned()
            .collect();

        for listener in listeners {
            listener(payload.0, payload.1);
        }
    }

    /// 当读取远端发生 `ReferenceError` 时统一记录列表失败状态（供编排层使用）。
    pub fn record_remotes_failure(
        &self,
        error: &crate::references::ReferenceError,
        location: Option<EngineRepositoryLocation>,
    ) {
        let core_failure = reference_error_to_core_failure(error, location);
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("pull request engine lock poisoned");
            guard.failure = Some(core_failure);
            guard.failure_error = None;
            guard.is_loading = false;
            guard.is_loaded = true;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }
}

/// 递增状态修订号并返回 `(revision, items.len())`。
fn bump_revision_locked(guard: &mut PullRequestStateInner) -> (u64, usize) {
    guard.revision = guard.revision.saturating_add(1);
    (guard.revision, guard.items.len())
}

/// 记下远端列表，沿用仍存在的已选远端，否则选择 `origin` 或第一项。
fn select_remotes_locked(guard: &mut PullRequestStateInner, remotes: Vec<RemoteConfiguration>) {
    let names: Vec<&str> = remotes.iter().map(|r| r.name.as_str()).collect();
    let keep = guard
        .selected_remote
        .as_deref()
        .filter(|name| names.contains(name))
        .map(str::to_owned);

    let resolved = keep.or_else(|| {
        if names.contains(&"origin") {
            Some("origin".to_owned())
        } else {
            names.first().map(|first| (*first).to_owned())
        }
    });

    guard.remotes = remotes;
    guard.has_read_remotes = true;
    guard.selected_remote = resolved;
}

/// 取当前选中远端的首个获取地址。
fn selected_remote_url_locked(guard: &PullRequestStateInner) -> Option<String> {
    let selected = guard.selected_remote.as_deref()?;

    guard
        .remotes
        .iter()
        .find(|remote| remote.name == selected)
        .and_then(|remote| remote.urls.first())
        .cloned()
}

/// 若列表中存在同 ID 请求则原地替换（使冲突状态等字段立即同步到列表行）。
fn replace_item_if_present_locked(guard: &mut PullRequestStateInner, updated: &PullRequest) {
    if let Some(existing) = guard.items.iter_mut().find(|item| item.id == updated.id) {
        *existing = updated.clone();
    }
}

/// 持锁清空详情、取消在途详情读取并复位 `is_editing_labels`。
fn clear_detail_locked(guard: &mut PullRequestStateInner, cancels: &mut Vec<Arc<CancelToken>>) {
    guard.detail_generation = guard.detail_generation.saturating_add(1);

    if let Some(cancel) = guard.detail_cancel.take() {
        cancels.push(cancel);
    }

    guard.detail = None;
    guard.comments.clear();
    guard.events.clear();
    guard.review_threads.clear();
    guard.is_loading_detail = false;
    guard.is_editing_labels = false;
    guard.detail_failure = None;
    guard.needs_fetch = false;
}

/// 持锁递增冲突探测代次、取出在途取消令牌并清空冲突表与节流记录。
fn clear_conflicts_locked(guard: &mut PullRequestStateInner) -> Vec<Arc<CancelToken>> {
    guard.conflict_generation = guard.conflict_generation.saturating_add(1);
    let cancels = std::mem::take(&mut guard.conflict_cancels);
    guard.conflict_statuses.clear();
    guard.conflict_readings.clear();
    cancels
}

/// 仅当 `member_cache` 仍指向 `fetch_id` 时移除槽位，确保失败绝不缓存且不误删更新槽位。
fn evict_member_slot_in_inner(inner: &Mutex<PullRequestStateInner>, fetch_id: u64) {
    let mut guard = inner.lock().expect("pull request engine lock poisoned");

    if guard
        .member_cache
        .as_ref()
        .is_some_and(|slot| slot.fetch_id == fetch_id)
    {
        guard.member_cache = None;
    }
}
