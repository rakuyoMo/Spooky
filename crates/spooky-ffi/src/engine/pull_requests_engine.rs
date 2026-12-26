//! Pull Request / Merge Request 主干状态机、CI 检查状态机、讨论状态机、新建表单状态机与纯函数的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use spooky_core::engine::command_plan::RepositoryCommandPlan;
use spooky_core::engine::hosting_accounts::HostingAccount;
use spooky_core::engine::ports::PersistencePort;
use spooky_core::engine::pull_requests::{
    ConversationItemKey, CoreFailure, CreatePullRequestComparisonTicket,
    CreatePullRequestDuplicateTicket, CreatePullRequestFormEngine, DiffHunkAnchorInput,
    PullRequestChecksStateEngine, PullRequestConversationStateEngine, PullRequestFailureReason,
    RepositoryPullRequestStateEngine, ReviewFileRef, accounts_change_requires_reload,
    anchor_thread_indices_packed, anchor_threads_to_hunks, build_timeline, build_timeline_packed,
    can_check_out_pull_request, can_edit_description, can_edit_labels, can_edit_pull_request,
    can_edit_title, can_modify_comment, can_reply, can_submit_form, detect_mention,
    effective_conflict_status_for, file_review_comment_counts, file_review_comment_counts_packed,
    group_commits_by_day, group_commits_by_day_with_tz_offset, group_timeline_events,
    group_timeline_events_packed, is_identical_branches, match_mentions,
    matching_thread_indices_packed, matching_threads_for_file, mention_candidates,
    parse_diff_snippet,
};
use spooky_core::history::HistoryCommit;
use spooky_core::hosting::{
    HostingUser, PullRequest, PullRequestCodeLocation, PullRequestComment,
    PullRequestConflictStatus, PullRequestEvent, PullRequestId, PullRequestReviewThread,
};
use spooky_core::references::comparison::ReferenceDivergence;
use spooky_core::references::remotes::RemoteConfiguration;
use spooky_core::references::snapshot::RepositoryReference;

use crate::git::FfiGitRunner;
use crate::hosting::{
    FfiHostingClient, FfiHostingError, FfiHostingIssue, FfiHostingService, FfiHostingUser,
    FfiPullRequest, FfiPullRequestCheckState, FfiPullRequestCodeLocation, FfiPullRequestComment,
    FfiPullRequestConflictStatus, FfiPullRequestEvent, FfiPullRequestId,
    FfiPullRequestReviewThread,
};
use crate::references::{FfiReferenceDivergence, FfiRemoteConfiguration, FfiRepositoryReference};
use crate::rewrite::FfiHistoryCommit;
use crate::runtime::FfiCancelToken;

use super::activity::FfiActivityTarget;
use super::history_states::FfiRevisionComparisonEngine;
use super::hosting_credentials::{FfiHostingAccount, FfiPullRequestTarget};
use super::pull_requests_models::{
    FfiAnchoredReviewThreads, FfiConversationItemKey, FfiCoreFailureKind,
    FfiCreatePullRequestBranchInput, FfiCreatePullRequestFormSnapshot, FfiDiffHunkAnchorInput,
    FfiDiffSnippetRow, FfiDuplicatePullRequestState, FfiMentionTrigger, FfiPullRequestActivitySink,
    FfiPullRequestActivitySinkAdapter, FfiPullRequestChangeListener, FfiPullRequestChecksSnapshot,
    FfiPullRequestCommitGroup, FfiPullRequestConflictEntry, FfiPullRequestConversationSnapshot,
    FfiPullRequestDetailPage, FfiPullRequestPollSleeper, FfiPullRequestPollSleeperAdapter,
    FfiPullRequestRemotesChangeAction, FfiPullRequestStateSnapshot, FfiPullRequestTimelineEntry,
    FfiPullRequestTimelineEventGroup, FfiRepositoryCommandExecutionMeta, FfiRepositoryCommandPlan,
    FfiReviewFileRef,
};
use super::{
    FfiEngineRepositoryLocation, FfiFilePersistence, FfiPersistenceAdapter, FfiPersistencePort,
};

/// CI/CD 检查状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiPullRequestChecksEngine {
    /// 底层 CI 检查无头状态机。
    inner: Arc<PullRequestChecksStateEngine>,
}

impl FfiPullRequestChecksEngine {
    /// 包装已有 CI 检查状态机。
    pub(crate) fn from_inner(inner: Arc<PullRequestChecksStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiPullRequestChecksEngine {
    /// 创建独立的 CI 检查状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(PullRequestChecksStateEngine::new()),
        })
    }

    /// 读取完整只读状态快照。
    pub fn snapshot(&self) -> FfiPullRequestChecksSnapshot {
        self.inner.snapshot().into()
    }

    /// 查询单个请求最新的整体 CI 状态。
    pub fn state_for(&self, id: FfiPullRequestId) -> Option<FfiPullRequestCheckState> {
        self.inner.state_for(&id.into()).map(Into::into)
    }

    /// 并发读取一页请求的整体 CI 状态（上限 4 并发、60 秒缓存、整页 1 条 Activity）。
    pub async fn execute_load_states(
        &self,
        requests: Vec<FfiPullRequest>,
        restarts: bool,
        client: Arc<FfiHostingClient>,
        repository: Option<FfiEngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_requests: Vec<PullRequest> = requests.into_iter().map(Into::into).collect();
        let core_client = client.inner();
        let core_repo = repository.map(Into::into);
        let core_sink = FfiPullRequestActivitySinkAdapter::wrap(activity_sink);
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_load_states(
                    &core_requests,
                    restarts,
                    core_client,
                    core_repo,
                    core_sink,
                    &cancel,
                )
                .await;
        })
        .await;
    }

    /// 持续监视所选请求的 CI/CD 状态，每 15 秒轮询直到全部完成或被取消。
    pub async fn execute_watch_checks(
        &self,
        request: FfiPullRequest,
        client: Arc<FfiHostingClient>,
        repository: Option<FfiEngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_request: PullRequest = request.into();
        let core_client = client.inner();
        let core_repo = repository.map(Into::into);
        let core_sink = FfiPullRequestActivitySinkAdapter::wrap(activity_sink);
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_watch_checks(core_request, core_client, core_repo, core_sink, &cancel)
                .await;
        })
        .await;
    }

    /// 展开或收起所选请求中的一项检查。
    pub async fn execute_set_expanded(
        &self,
        check_id: String,
        expanded: bool,
        client: Arc<FfiHostingClient>,
        repository: Option<FfiEngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_client = client.inner();
        let core_repo = repository.map(Into::into);
        let core_sink = FfiPullRequestActivitySinkAdapter::wrap(activity_sink);
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_set_expanded(
                    &check_id,
                    expanded,
                    core_client,
                    core_repo,
                    core_sink,
                    &cancel,
                )
                .await;
        })
        .await;
    }

    /// 立即收起单项检查并取消其读取任务。
    pub fn collapse(&self, check_id: String) {
        self.inner.collapse(&check_id);
    }

    /// 切换请求或离开 CI/CD 分段时清空所选请求状态。
    pub fn clear_selected(&self) {
        self.inner.clear_selected();
    }

    /// 关闭或切换远端时取消并清空全部检查状态。
    pub fn close(&self) {
        self.inner.close();
    }

    /// 注册状态变更监听器，返回用于注销的订阅编号。
    pub fn subscribe_changes(&self, listener: Box<dyn FfiPullRequestChangeListener>) -> u64 {
        self.inner.subscribe_changes(Arc::new(move |revision| {
            listener.on_change(revision);
        }))
    }

    /// 注销指定编号的状态变更监听器。
    pub fn unsubscribe_changes(&self, id: u64) {
        self.inner.unsubscribe_changes(id);
    }

    /// 注入自定义轮询延时器（传入 `None` 恢复默认 15 秒 Tokio 定时器）。
    pub fn set_poll_sleeper(&self, sleeper: Option<Box<dyn FfiPullRequestPollSleeper>>) {
        let adapted = sleeper.map(FfiPullRequestPollSleeperAdapter::into_sleeper);
        self.inner.set_poll_sleeper(adapted);
    }

    /// 等待所有由自动刷新派发的后台展开项任务完成。
    pub async fn drain_expanded_tasks(&self) {
        let engine = Arc::clone(&self.inner);

        let _ = spooky_core::runtime::spawn(async move {
            engine.drain_expanded_tasks().await;
        })
        .await;
    }
}

/// 讨论与参与者状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiPullRequestConversationEngine {
    /// 底层讨论无头状态机。
    inner: Arc<PullRequestConversationStateEngine>,
}

impl FfiPullRequestConversationEngine {
    /// 包装已有讨论状态机。
    pub(crate) fn from_inner(inner: Arc<PullRequestConversationStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiPullRequestConversationEngine {
    /// 创建独立的讨论状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(PullRequestConversationStateEngine::new()),
        })
    }

    /// 读取只读快照。
    pub fn snapshot(&self) -> FfiPullRequestConversationSnapshot {
        self.inner.snapshot().into()
    }

    /// 读取指定请求的讨论选中行键列表。
    pub fn selection(&self, id: FfiPullRequestId) -> Vec<FfiConversationItemKey> {
        self.inner
            .selection(&id.into())
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 保存指定请求的讨论选中行键列表。
    pub fn set_selection(&self, id: FfiPullRequestId, keys: Vec<FfiConversationItemKey>) {
        let set: HashSet<ConversationItemKey> = keys.into_iter().map(Into::into).collect();
        self.inner.set_selection(id.into(), set);
    }

    /// 读取指定请求的折叠提交组（日历日零点整秒数列表）。
    pub fn collapsed_groups(&self, id: FfiPullRequestId) -> Vec<i64> {
        self.inner
            .collapsed_groups(&id.into())
            .into_iter()
            .collect()
    }

    /// 切换指定请求某个提交组的折叠状态，返回切换后是否折叠。
    pub fn toggle_collapsed_group(&self, id: FfiPullRequestId, day_epoch_secs: i64) -> bool {
        self.inner
            .toggle_collapsed_group(&id.into(), day_epoch_secs)
    }

    /// 覆盖设置指定请求的折叠提交组集合。
    pub fn set_collapsed_groups(&self, id: FfiPullRequestId, days: Vec<i64>) {
        let set: HashSet<i64> = days.into_iter().collect();
        self.inner.set_collapsed_groups(id.into(), set);
    }

    /// 异步读取比较范围 `base..target` 的全部提交与参与者。
    pub async fn execute_load(
        &self,
        base: String,
        target: String,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_load(base, target, &core_runner, &cancel)
                .await;
        })
        .await;
    }

    /// 清空已加载提交与参与者（保留讨论选区与提交组折叠记忆）。
    pub fn close(&self) {
        self.inner.close();
    }

    /// 注册状态变更监听器，返回用于注销的订阅编号。
    pub fn subscribe_changes(&self, listener: Box<dyn FfiPullRequestChangeListener>) -> u64 {
        self.inner.subscribe_changes(Arc::new(move |revision| {
            listener.on_change(revision);
        }))
    }

    /// 注销指定编号的状态变更监听器。
    pub fn unsubscribe_changes(&self, id: u64) {
        self.inner.unsubscribe_changes(id);
    }
}

/// 仓库级 Pull Request / Merge Request 主干状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiPullRequestStateEngine {
    /// 底层请求主干状态机。
    inner: Arc<RepositoryPullRequestStateEngine>,
}

impl FfiPullRequestStateEngine {
    /// 包装已有请求主干状态机。
    pub(crate) fn from_inner(inner: Arc<RepositoryPullRequestStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiPullRequestStateEngine {
    /// 使用宿主持久化端口创建独立请求状态机。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(RepositoryPullRequestStateEngine::new(port)),
        })
    }

    /// 返回聚合的 CI/CD 检查状态机句柄。
    pub fn checks(&self) -> Arc<FfiPullRequestChecksEngine> {
        FfiPullRequestChecksEngine::from_inner(Arc::clone(&self.inner.checks))
    }

    /// 返回聚合的讨论与参与者状态机句柄。
    pub fn conversation(&self) -> Arc<FfiPullRequestConversationEngine> {
        FfiPullRequestConversationEngine::from_inner(Arc::clone(&self.inner.conversation))
    }

    /// 返回聚合的双版本比较状态机句柄。
    pub fn comparison(&self) -> Arc<FfiRevisionComparisonEngine> {
        FfiRevisionComparisonEngine::from_core(Arc::clone(&self.inner.comparison))
    }

    /// 读取完整只读状态快照。
    pub fn snapshot(&self) -> FfiPullRequestStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 返回选中远端对应的托管服务类型（远端未读出前回退持久化缓存）。
    pub fn resolved_service(
        &self,
        repository: Option<FfiEngineRepositoryLocation>,
    ) -> Option<FfiHostingService> {
        let core_repo = repository.map(Into::into);
        self.inner
            .resolved_service(core_repo.as_ref())
            .map(Into::into)
    }

    /// 选中远端对应 GitLab 时返回 `true`。
    pub fn uses_merge_requests(&self, repository: Option<FfiEngineRepositoryLocation>) -> bool {
        let core_repo = repository.map(Into::into);
        self.inner.uses_merge_requests(core_repo.as_ref())
    }

    /// 设置当前关联仓库位置。
    pub fn set_location(&self, location: Option<FfiEngineRepositoryLocation>) {
        self.inner.set_location(location.map(Into::into));
    }

    /// 设置详情四段当前页。
    pub fn set_page(&self, page: FfiPullRequestDetailPage) {
        self.inner.set_page(page.into());
    }

    /// 切换是否包含已关闭与已合并请求筛选，返回是否发生变化。
    pub fn set_includes_closed(&self, includes_closed: bool) -> bool {
        self.inner.set_includes_closed(includes_closed)
    }

    /// 设置远端配置列表并自动选择远端。
    pub fn set_remotes(&self, remotes: Vec<FfiRemoteConfiguration>) {
        let core_remotes: Vec<RemoteConfiguration> = remotes.into_iter().map(Into::into).collect();
        self.inner.set_remotes(core_remotes);
    }

    /// 切换选中的远端并清空旧远端数据。
    pub fn select_remote(&self, name: String) -> bool {
        self.inner.select_remote(&name)
    }

    /// 选中或取消选中一个请求。
    pub fn select_item(&self, id: Option<FfiPullRequestId>) -> bool {
        self.inner.select_item(id.map(Into::into))
    }

    /// 解析当前选中远端对应的 `PullRequestTarget` 并在已读远端时持久化服务类型。
    pub fn resolve_target(&self, accounts: Vec<FfiHostingAccount>) -> Option<FfiPullRequestTarget> {
        let core_accounts: Vec<HostingAccount> = accounts.into_iter().map(Into::into).collect();
        self.inner.resolve_target(&core_accounts).map(Into::into)
    }

    /// 进入请求视图时是否需要加载列表。
    pub fn should_reload_on_enter(&self) -> bool {
        self.inner.should_reload_on_enter()
    }

    /// 恢复窗口视图时是否需要重载列表。
    pub fn should_reload_on_restore(&self, is_pr_view: bool) -> bool {
        self.inner.should_reload_on_restore(is_pr_view)
    }

    /// 手动刷新时是否需要重载列表。
    pub fn should_reload_on_manual_refresh(&self, is_pr_view: bool) -> bool {
        self.inner.should_reload_on_manual_refresh(is_pr_view)
    }

    /// 结合 `is_loaded` 判断账号变化是否需要重载列表。
    pub fn should_reload_on_accounts_change(
        &self,
        previous: Vec<FfiHostingAccount>,
        current: Vec<FfiHostingAccount>,
    ) -> bool {
        let prev: Vec<HostingAccount> = previous.into_iter().map(Into::into).collect();
        let curr: Vec<HostingAccount> = current.into_iter().map(Into::into).collect();
        self.inner.should_reload_on_accounts_change(&prev, &curr)
    }

    /// 判定远端摘要变更后应采取的动作。
    pub fn remotes_change_action(
        &self,
        previous: Option<HashMap<String, String>>,
        current: Option<HashMap<String, String>>,
    ) -> FfiPullRequestRemotesChangeAction {
        self.inner
            .remotes_change_action(previous.as_ref(), current.as_ref())
            .into()
    }

    /// 查询单条请求的有效合并冲突状态。
    pub fn effective_conflict_status(
        &self,
        request: FfiPullRequest,
    ) -> FfiPullRequestConflictStatus {
        self.inner.effective_conflict_status(&request.into()).into()
    }

    /// 尝试获取标签编辑锁。
    pub fn begin_label_edit(&self) -> bool {
        self.inner.begin_label_edit()
    }

    /// 释放标签编辑锁。
    pub fn end_label_edit(&self) {
        self.inner.end_label_edit();
    }

    /// 当前是否允许增删标签。
    pub fn can_edit_labels_now(&self) -> bool {
        self.inner.can_edit_labels_now()
    }

    /// 仅静默读出远端并解析目标（列表未加载时使用）。
    pub async fn execute_read_remotes(
        &self,
        runner: Arc<FfiGitRunner>,
        location: FfiEngineRepositoryLocation,
        accounts: Vec<FfiHostingAccount>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_loc = location.into();
        let core_accounts: Vec<HostingAccount> = accounts.into_iter().map(Into::into).collect();
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_read_remotes(&core_runner, core_loc, &core_accounts, &cancel)
                .await;
        })
        .await;
    }

    /// 加载请求列表并按需追页，整次追页记 1 条 Activity。
    pub async fn execute_load_list(
        &self,
        project: String,
        client: Arc<FfiHostingClient>,
        activity_sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiPullRequest>, FfiHostingError> {
        let engine = Arc::clone(&self.inner);
        let core_client = client.inner();
        let core_sink = FfiPullRequestActivitySinkAdapter::wrap(activity_sink);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            let items = engine
                .execute_load_list(&project, core_client, core_sink, &cancel)
                .await?;
            Ok(items.into_iter().map(Into::into).collect())
        })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostingError::Incompatible {
                message: format!("load pull request list task failed: {error}"),
            })
        })
    }

    /// 翻页加载更多请求并返回本次新增条目。
    pub async fn execute_load_more(
        &self,
        project: String,
        client: Arc<FfiHostingClient>,
        activity_sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiPullRequest>, FfiHostingError> {
        let engine = Arc::clone(&self.inner);
        let core_client = client.inner();
        let core_sink = FfiPullRequestActivitySinkAdapter::wrap(activity_sink);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            let added = engine
                .execute_load_more(&project, core_client, core_sink, &cancel)
                .await?;
            Ok(added.into_iter().map(Into::into).collect())
        })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostingError::Incompatible {
                message: format!("load more pull requests task failed: {error}"),
            })
        })
    }

    /// 并行加载所选请求的详情与完整讨论区（合并记 1 条 Activity），并按需打开比较。
    pub async fn execute_load_detail(
        &self,
        id: FfiPullRequestId,
        client: Arc<FfiHostingClient>,
        runner: Option<Arc<FfiGitRunner>>,
        activity_sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiHostingError> {
        let engine = Arc::clone(&self.inner);
        let core_id: PullRequestId = id.into();
        let core_client = client.inner();
        let core_runner = runner.map(|r| r.inner().clone());
        let core_sink = FfiPullRequestActivitySinkAdapter::wrap(activity_sink);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            engine
                .execute_load_detail(
                    core_id,
                    core_client,
                    core_runner.as_ref(),
                    core_sink,
                    &cancel,
                )
                .await
                .map_err(Into::into)
        })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostingError::Incompatible {
                message: format!("load pull request detail task failed: {error}"),
            })
        })
    }

    /// 刷新列表打开中请求的冲突状态（已知直接回写，未知按并发上限 4 + 60 秒缓存静默探测）。
    pub async fn execute_refresh_conflicts(
        &self,
        requests: Vec<FfiPullRequest>,
        restarts: bool,
        client: Arc<FfiHostingClient>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_requests: Vec<PullRequest> = requests.into_iter().map(Into::into).collect();
        let core_client = client.inner();
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_refresh_conflicts(&core_requests, restarts, core_client, &cancel)
                .await;
        })
        .await;
    }

    /// 取消并清空冲突状态缓存。
    pub fn clear_conflicts(&self) {
        self.inner.clear_conflicts();
    }

    /// 加载分支整理用的最近 3 页请求（60 秒缓存）。
    pub async fn execute_load_branch_requests(
        &self,
        project: String,
        client: Arc<FfiHostingClient>,
        repository: Option<FfiEngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_client = client.inner();
        let core_repo = repository.map(Into::into);
        let core_sink = FfiPullRequestActivitySinkAdapter::wrap(activity_sink);
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_load_branch_requests(&project, core_client, core_repo, core_sink, &cancel)
                .await;
        })
        .await;
    }

    /// 加载 `#` 补全打开中 Issue（60 秒缓存）。
    pub async fn execute_load_open_issues(
        &self,
        project: String,
        client: Arc<FfiHostingClient>,
        repository: Option<FfiEngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Vec<FfiHostingIssue> {
        let engine = Arc::clone(&self.inner);
        let core_client = client.inner();
        let core_repo = repository.map(Into::into);
        let core_sink = FfiPullRequestActivitySinkAdapter::wrap(activity_sink);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            engine
                .execute_load_open_issues(&project, core_client, core_repo, core_sink, &cancel)
                .await
                .into_iter()
                .map(Into::into)
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// 加载 `@` 提及补全项目成员（60 秒缓存 + 单飞 + 失败不缓存）。
    pub async fn execute_load_members(
        &self,
        project: String,
        client: Arc<FfiHostingClient>,
        activity_sink: Option<Arc<dyn FfiPullRequestActivitySink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Vec<FfiHostingUser> {
        let engine = Arc::clone(&self.inner);
        let core_client = client.inner();
        let core_sink = FfiPullRequestActivitySinkAdapter::wrap(activity_sink);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            engine
                .execute_load_members(&project, core_client, core_sink, &cancel)
                .await
                .into_iter()
                .map(Into::into)
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// 清空当前选中请求详情并复位标签编辑锁。
    pub fn clear_detail(&self) {
        self.inner.clear_detail();
    }

    /// 关闭仓库时取消并清空全部请求、冲突、CI 与讨论状态。
    pub fn close(&self) {
        self.inner.close();
    }

    /// 替换底层持久化端口（同时同步至内部双版本比较状态机）。
    pub fn set_persistence(&self, persistence: Box<dyn FfiPersistencePort>) {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));
        self.inner.set_persistence(port);
    }

    /// 替换为 Rust 原生 `FfiFilePersistence`，消除跨 FFI 回调开销。
    pub fn set_file_persistence(&self, persistence: Arc<FfiFilePersistence>) {
        self.inner.set_persistence(persistence.inner());
    }

    /// 注册状态变更监听器，返回用于注销的订阅编号。
    pub fn subscribe_changes(&self, listener: Box<dyn FfiPullRequestChangeListener>) -> u64 {
        self.inner
            .subscribe_changes(Arc::new(move |revision, _count| {
                listener.on_change(revision);
            }))
    }

    /// 注销指定编号的状态变更监听器。
    pub fn unsubscribe_changes(&self, id: u64) {
        self.inner.unsubscribe_changes(id);
    }

    /// 直接写入单条请求的合并冲突状态。
    pub fn set_conflict_status(&self, id: FfiPullRequestId, status: FfiPullRequestConflictStatus) {
        self.inner.set_conflict_status(id.into(), status.into());
    }

    /// 标记一轮列表加载开始并返回本轮代次。
    pub fn begin_loading(&self, location: Option<FfiEngineRepositoryLocation>) -> u64 {
        self.inner.begin_loading(location.map(Into::into))
    }

    /// 若列表加载代次仍匹配，写入读出的远端并解析目标，返回代次是否有效。
    pub fn apply_remotes_if_current(
        &self,
        generation: u64,
        remotes: Vec<FfiRemoteConfiguration>,
        accounts: Vec<FfiHostingAccount>,
    ) -> bool {
        let core_remotes: Vec<RemoteConfiguration> = remotes.into_iter().map(Into::into).collect();
        let core_accounts: Vec<HostingAccount> = accounts.into_iter().map(Into::into).collect();
        self.inner
            .apply_remotes_if_current(generation, core_remotes, &core_accounts)
    }

    /// 无可用客户端或项目时结束本轮加载并置为已加载。
    pub fn finish_without_client(&self, generation: u64) {
        self.inner.finish_without_client(generation);
    }

    /// 记录列表前置步骤失败（如读远端出错）并结束本轮加载。
    pub fn record_load_failure(
        &self,
        generation: u64,
        kind: FfiCoreFailureKind,
        diagnostic: Option<String>,
        location: Option<FfiEngineRepositoryLocation>,
    ) {
        let failure = CoreFailure {
            kind: kind.into(),
            reason: PullRequestFailureReason::Other,
            diagnostic,
            location: location.map(Into::into),
            hosting_error: None,
        };
        self.inner.record_load_failure(generation, failure);
    }

    /// 清空分支整理请求并记下 60 秒节流时刻。
    pub fn clear_branch_requests(&self) {
        self.inner.clear_branch_requests();
    }
}

/// 新建请求表单比较与冲突预览任务的不透明 FFI 票据。
#[derive(uniffi::Object)]
pub struct FfiCreatePullRequestComparisonTicket {
    /// 底层比较票据。
    inner: CreatePullRequestComparisonTicket,
}

#[uniffi::export]
impl FfiCreatePullRequestComparisonTicket {
    /// 返回本次任务代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回对应的比较指纹键。
    pub fn comparison_key(&self) -> String {
        self.inner.comparison_key.clone()
    }
}

/// 新建请求表单查重任务的不透明 FFI 票据。
#[derive(uniffi::Object)]
pub struct FfiCreatePullRequestDuplicateTicket {
    /// 底层查重票据。
    inner: CreatePullRequestDuplicateTicket,
}

#[uniffi::export]
impl FfiCreatePullRequestDuplicateTicket {
    /// 返回本次任务代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回对应的查重指纹键。
    pub fn duplicate_key(&self) -> String {
        self.inner.duplicate_key.clone()
    }
}

/// 更新新建 / 编辑请求表单分支后的规划结果 FFI 表示。
#[derive(uniffi::Record)]
pub struct FfiCreatePullRequestBranchUpdateOutcome {
    /// 比较与预填票据（无需触发时为 `None`）。
    pub comparison_ticket: Option<Arc<FfiCreatePullRequestComparisonTicket>>,

    /// 查重票据（无需触发时为 `None`）。
    pub duplicate_ticket: Option<Arc<FfiCreatePullRequestDuplicateTicket>>,
}

/// 新建 / 编辑 Pull Request 表单状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiCreatePullRequestFormEngine {
    /// 底层表单状态机。
    inner: Arc<CreatePullRequestFormEngine>,
}

#[uniffi::export]
impl FfiCreatePullRequestFormEngine {
    /// 创建新建模式表单状态机。
    #[uniffi::constructor]
    pub fn new_create(
        source_remote: String,
        source_branch: String,
        source_project: String,
        target_remote: String,
        target_branch: String,
        target_project: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(CreatePullRequestFormEngine::new_create(
                source_remote,
                source_branch,
                source_project,
                target_remote,
                target_branch,
                target_project,
            )),
        })
    }

    /// 创建编辑模式表单状态机。
    #[uniffi::constructor]
    pub fn new_edit(
        request: FfiPullRequest,
        target_remote: String,
        target_project: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(CreatePullRequestFormEngine::new_edit(
                request.into(),
                target_remote,
                target_project,
            )),
        })
    }

    /// 读取表单只读快照。
    pub fn snapshot(&self) -> FfiCreatePullRequestFormSnapshot {
        self.inner.snapshot().into()
    }

    /// 用户手动修改标题。
    pub fn set_user_title(&self, title: String) {
        self.inner.set_user_title(title);
    }

    /// 用户手动修改描述。
    pub fn set_user_description(&self, description: String) {
        self.inner.set_user_description(description);
    }

    /// 两侧是否为同一分支。
    pub fn is_identical(&self) -> bool {
        self.inner.is_identical()
    }

    /// 当前表单是否允许提交。
    pub fn can_submit(&self, can_write: bool) -> bool {
        self.inner.can_submit(can_write)
    }

    /// 更新分支组合并返回需要执行的异步任务票据。
    pub fn update_branches(
        &self,
        input: FfiCreatePullRequestBranchInput,
    ) -> FfiCreatePullRequestBranchUpdateOutcome {
        let outcome = self.inner.update_branches(input.into());

        FfiCreatePullRequestBranchUpdateOutcome {
            comparison_ticket: outcome
                .comparison_ticket
                .map(|inner| Arc::new(FfiCreatePullRequestComparisonTicket { inner })),
            duplicate_ticket: outcome
                .duplicate_ticket
                .map(|inner| Arc::new(FfiCreatePullRequestDuplicateTicket { inner })),
        }
    }

    /// 异步执行唯一提交预填。
    pub async fn execute_commit_prefill(
        &self,
        ticket: Arc<FfiCreatePullRequestComparisonTicket>,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_commit_prefill(&core_ticket, &core_runner, &cancel)
                .await;
        })
        .await;
    }

    /// 异步执行本地合并冲突预览。
    pub async fn execute_conflict_preview(
        &self,
        ticket: Arc<FfiCreatePullRequestComparisonTicket>,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_conflict_preview(&core_ticket, &core_runner, &cancel)
                .await;
        })
        .await;
    }

    /// 异步执行同方向打开中请求查重。
    pub async fn execute_duplicate_check(
        &self,
        ticket: Arc<FfiCreatePullRequestDuplicateTicket>,
        client: Arc<FfiHostingClient>,
        cancel_token: Arc<FfiCancelToken>,
    ) {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let core_client = client.inner();
        let cancel = cancel_token.inner();

        let _ = spooky_core::runtime::spawn(async move {
            engine
                .execute_duplicate_check(&core_ticket, &core_client, &cancel)
                .await;
        })
        .await;
    }

    /// 缺少客户端时标记查重失败（放行提交）。
    pub fn mark_duplicate_check_unavailable(
        &self,
        ticket: Arc<FfiCreatePullRequestDuplicateTicket>,
    ) {
        self.inner.mark_duplicate_check_unavailable(&ticket.inner);
    }

    /// 关闭表单并取消在途异步任务。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 将连续 5 秒窗口内同操作者的标签增删事件聚合为事件组（紧凑小端二进制索引规划版）。
#[uniffi::export]
pub fn ffi_pr_group_timeline_events_packed(input: Vec<u8>) -> Vec<u8> {
    group_timeline_events_packed(&input)
}

/// 一次性完成事件 5 秒聚合、提交按日分组与四路稳定归并（紧凑小端二进制索引规划版）。
#[uniffi::export]
pub fn ffi_pr_build_timeline_packed(input: Vec<u8>) -> Vec<u8> {
    build_timeline_packed(&input)
}

/// O(T + F) 批量统计变更集中每个文件的评审评论总数（紧凑小端二进制索引版，返回与文件一一对应的计数数组）。
#[uniffi::export]
pub fn ffi_pr_file_review_comment_counts_packed(input: Vec<u8>) -> Vec<u32> {
    file_review_comment_counts_packed(&input)
}

/// 按当前路径或重命名前路径筛选归属目标文件的评审线程下标（紧凑小端二进制索引版）。
#[uniffi::export]
pub fn ffi_pr_matching_thread_indices_packed(input: Vec<u8>) -> Vec<u32> {
    matching_thread_indices_packed(&input)
}

/// 按单栏 / 双栏模式将评审线程锚定到各差异块或文件头（紧凑小端二进制零字符串下标规划版）。
#[uniffi::export]
pub fn ffi_pr_anchor_thread_indices_packed(input: Vec<u8>) -> Vec<u8> {
    anchor_thread_indices_packed(&input)
}

/// 将连续 5 秒窗口内同操作者的标签增删事件聚合为事件组。
#[uniffi::export]
pub fn ffi_pr_group_timeline_events(
    events: Vec<FfiPullRequestEvent>,
) -> Vec<FfiPullRequestTimelineEventGroup> {
    let core_events: Vec<PullRequestEvent> = events.into_iter().map(Into::into).collect();
    group_timeline_events(&core_events)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 按调用方提供的每日零点时间戳将提交分组。
#[uniffi::export]
pub fn ffi_pr_group_commits_by_day(
    commits: Vec<FfiHistoryCommit>,
    day_starts_epoch_secs: Vec<f64>,
) -> Vec<FfiPullRequestCommitGroup> {
    let core_commits: Vec<HistoryCommit> = commits.into_iter().map(Into::into).collect();
    group_commits_by_day(&core_commits, &day_starts_epoch_secs)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 按固定时区偏移（秒）将提交按日分组。
#[uniffi::export]
pub fn ffi_pr_group_commits_by_day_with_tz_offset(
    commits: Vec<FfiHistoryCommit>,
    tz_offset_secs: i64,
) -> Vec<FfiPullRequestCommitGroup> {
    let core_commits: Vec<HistoryCommit> = commits.into_iter().map(Into::into).collect();
    group_commits_by_day_with_tz_offset(&core_commits, tz_offset_secs)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 构建完整讨论时间线（普通评论、聚合事件组、代码评审线程与按日提交组稳定归并）。
#[uniffi::export]
pub fn ffi_pr_build_timeline(
    comments: Vec<FfiPullRequestComment>,
    events: Vec<FfiPullRequestEvent>,
    review_threads: Vec<FfiPullRequestReviewThread>,
    commits: Vec<FfiHistoryCommit>,
    day_starts_epoch_secs: Vec<f64>,
) -> Vec<FfiPullRequestTimelineEntry> {
    let core_comments: Vec<PullRequestComment> = comments.into_iter().map(Into::into).collect();
    let core_events: Vec<PullRequestEvent> = events.into_iter().map(Into::into).collect();
    let core_threads: Vec<PullRequestReviewThread> =
        review_threads.into_iter().map(Into::into).collect();
    let core_commits: Vec<HistoryCommit> = commits.into_iter().map(Into::into).collect();

    build_timeline(
        &core_comments,
        &core_events,
        &core_threads,
        &core_commits,
        &day_starts_epoch_secs,
    )
    .into_iter()
    .map(Into::into)
    .collect()
}

/// 按文件路径或重命名前路径筛选归属该文件的代码评审线程。
#[uniffi::export]
pub fn ffi_pr_matching_threads_for_file(
    path: String,
    original_path: Option<String>,
    review_threads: Vec<FfiPullRequestReviewThread>,
) -> Vec<FfiPullRequestReviewThread> {
    let core_threads: Vec<PullRequestReviewThread> =
        review_threads.into_iter().map(Into::into).collect();

    matching_threads_for_file(&path, original_path.as_deref(), &core_threads)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 按单栏 / 双栏模式将评审线程锚定到各差异块或文件顶部汇总区。
#[uniffi::export]
pub fn ffi_pr_anchor_threads_to_hunks(
    hunks: Vec<FfiDiffHunkAnchorInput>,
    threads: Vec<FfiPullRequestReviewThread>,
    is_unified: bool,
) -> FfiAnchoredReviewThreads {
    let core_hunks: Vec<DiffHunkAnchorInput> = hunks.into_iter().map(Into::into).collect();
    let core_threads: Vec<PullRequestReviewThread> = threads.into_iter().map(Into::into).collect();

    anchor_threads_to_hunks(&core_hunks, &core_threads, is_unified).into()
}

/// O(T + F) 批量统计变更集中每个文件的代码评审评论总数。
#[uniffi::export]
pub fn ffi_pr_file_review_comment_counts(
    files: Vec<FfiReviewFileRef>,
    review_threads: Vec<FfiPullRequestReviewThread>,
) -> HashMap<String, u64> {
    let core_files: Vec<ReviewFileRef> = files.into_iter().map(Into::into).collect();
    let core_threads: Vec<PullRequestReviewThread> =
        review_threads.into_iter().map(Into::into).collect();

    file_review_comment_counts(&core_files, &core_threads)
        .into_iter()
        .map(|(path, count)| (path, count as u64))
        .collect()
}

/// 解析评审线程的 `diff_hunk` 片段并按 14 行窗口围绕目标行裁剪。
#[uniffi::export]
pub fn ffi_pr_parse_diff_snippet(location: FfiPullRequestCodeLocation) -> Vec<FfiDiffSnippetRow> {
    let core_location: PullRequestCodeLocation = location.into();
    parse_diff_snippet(&core_location)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 检测光标处正在输入的 `@` 提及（UTF-16 偏移与长度，排除邮箱）。
#[uniffi::export]
pub fn ffi_pr_detect_mention(text: String, utf16_caret: u64) -> Option<FfiMentionTrigger> {
    let caret = usize::try_from(utf16_caret).ok()?;
    detect_mention(&text, caret).map(Into::into)
}

/// 构建 `@` 提及候选列表（作者 → 评论作者 → 指派人 → 项目成员，去重并过滤 `[bot]`）。
#[uniffi::export]
pub fn ffi_pr_mention_candidates(
    request: FfiPullRequest,
    comments: Vec<FfiPullRequestComment>,
    members: Vec<FfiHostingUser>,
) -> Vec<FfiHostingUser> {
    let core_request: PullRequest = request.into();
    let core_comments: Vec<PullRequestComment> = comments.into_iter().map(Into::into).collect();
    let core_members: Vec<HostingUser> = members.into_iter().map(Into::into).collect();

    mention_candidates(&core_request, &core_comments, &core_members)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 按关键字筛选 `@` 提及候选列表。
#[uniffi::export]
pub fn ffi_pr_match_mentions(
    query: String,
    candidates: Vec<FfiHostingUser>,
) -> Vec<FfiHostingUser> {
    let core_candidates: Vec<HostingUser> = candidates.into_iter().map(Into::into).collect();
    match_mentions(&query, &core_candidates)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 计算单条请求的有效合并冲突状态。
#[uniffi::export]
pub fn ffi_pr_effective_conflict_status(
    request: FfiPullRequest,
    conflict_statuses: Vec<FfiPullRequestConflictEntry>,
) -> FfiPullRequestConflictStatus {
    let core_request: PullRequest = request.into();
    let map: HashMap<PullRequestId, PullRequestConflictStatus> = conflict_statuses
        .into_iter()
        .map(|entry| (entry.id.into(), entry.status.into()))
        .collect();

    effective_conflict_status_for(&core_request, &map).into()
}

/// 判断托管账号集合变化本身是否要求重新加载已加载的请求列表。
#[uniffi::export]
pub fn ffi_pr_accounts_change_requires_reload(
    previous: Vec<FfiHostingAccount>,
    current: Vec<FfiHostingAccount>,
) -> bool {
    let prev: Vec<HostingAccount> = previous.into_iter().map(Into::into).collect();
    let curr: Vec<HostingAccount> = current.into_iter().map(Into::into).collect();
    accounts_change_requires_reload(&prev, &curr)
}

/// 判断当前是否允许回复指定评论。
#[uniffi::export]
pub fn ffi_pr_can_reply(
    comment: FfiPullRequestComment,
    service: Option<FfiHostingService>,
    has_account: bool,
) -> bool {
    can_reply(&comment.into(), service.map(Into::into), has_account)
}

/// 判断当前用户是否允许修改或删除指定评论。
#[uniffi::export]
pub fn ffi_pr_can_modify_comment(
    comment: FfiPullRequestComment,
    current_user: Option<String>,
) -> bool {
    can_modify_comment(&comment.into(), current_user.as_deref())
}

/// 判断当前用户是否允许修改请求描述。
#[uniffi::export]
pub fn ffi_pr_can_edit_description(request: FfiPullRequest, current_user: Option<String>) -> bool {
    can_edit_description(&request.into(), current_user.as_deref())
}

/// 判断当前用户是否允许修改请求标题。
#[uniffi::export]
pub fn ffi_pr_can_edit_title(request: FfiPullRequest, current_user: Option<String>) -> bool {
    can_edit_title(&request.into(), current_user.as_deref())
}

/// 判断是否允许增删标签。
#[uniffi::export]
pub fn ffi_pr_can_edit_labels(has_account: bool) -> bool {
    can_edit_labels(has_account)
}

/// 判断当前用户是否允许编辑请求。
#[uniffi::export]
pub fn ffi_pr_can_edit_pull_request(request: FfiPullRequest, current_user: Option<String>) -> bool {
    can_edit_pull_request(&request.into(), current_user.as_deref())
}

/// 判断当前是否允许将请求检出为本地分支。
#[uniffi::export]
pub fn ffi_pr_can_check_out_pull_request(
    request: FfiPullRequest,
    can_write: bool,
    selected_remote: Option<String>,
    branches: Vec<FfiRepositoryReference>,
    divergence: HashMap<String, FfiReferenceDivergence>,
    head_branch: Option<String>,
) -> bool {
    let core_branches: Vec<RepositoryReference> = branches.into_iter().map(Into::into).collect();
    let core_divergence: HashMap<String, ReferenceDivergence> =
        divergence.into_iter().map(|(k, v)| (k, v.into())).collect();

    can_check_out_pull_request(
        &request.into(),
        can_write,
        selected_remote.as_deref(),
        &core_branches,
        &core_divergence,
        head_branch.as_deref(),
    )
}

/// 判断新建 / 编辑请求表单是否允许提交。
#[uniffi::export]
pub fn ffi_pr_can_submit_form(
    has_branches: bool,
    title: String,
    is_identical: bool,
    can_write: bool,
    duplicate_state: FfiDuplicatePullRequestState,
    is_editing: bool,
) -> bool {
    let core_duplicate = duplicate_state.into();

    can_submit_form(
        has_branches,
        &title,
        is_identical,
        can_write,
        &core_duplicate,
        is_editing,
    )
}

/// 判断新建 / 编辑请求表单两侧是否为同一分支。
#[uniffi::export]
pub fn ffi_pr_is_identical_branches(
    source_remote: String,
    source_branch: String,
    target_remote: String,
    target_branch: String,
    editing_request: Option<FfiPullRequest>,
) -> bool {
    let core_request: Option<PullRequest> = editing_request.map(Into::into);

    is_identical_branches(
        &source_remote,
        &source_branch,
        &target_remote,
        &target_branch,
        core_request.as_ref(),
    )
}

/// 派生仓库命令对应的 Activity 远端传输目标（对齐 `RepositoryCommand.activityTarget` 8 种规则）。
#[uniffi::export]
pub fn ffi_command_plan_activity_target(
    plan: FfiRepositoryCommandPlan,
) -> Option<FfiActivityTarget> {
    RepositoryCommandPlan::from(plan)
        .activity_target()
        .map(Into::into)
}

/// 计算仓库命令的静态执行元数据（Activity 传输目标与是否触碰工作区）。
#[uniffi::export]
pub fn ffi_command_plan_execution_meta(
    plan: FfiRepositoryCommandPlan,
) -> FfiRepositoryCommandExecutionMeta {
    RepositoryCommandPlan::from(plan).execution_meta().into()
}

#[cfg(test)]
mod tests {
    use spooky_core::hosting::{HostingInstance, HostingService};

    use super::*;
    use crate::engine::activity::FfiActivityTransfer;
    use crate::hosting::{FfiHostingInstance, FfiPullRequestBranch, FfiPullRequestState};

    #[test]
    fn ffi_pull_request_pure_helpers_and_command_plan_round_trip() {
        let trigger = ffi_pr_detect_mention("hello @ali".to_owned(), 10)
            .expect("should detect mention trigger");
        assert_eq!(trigger.query, "ali");
        assert_eq!(trigger.utf16_location, 6);
        assert_eq!(trigger.utf16_length, 4);

        let pr = FfiPullRequest {
            id: FfiPullRequestId {
                instance: FfiHostingInstance::from(HostingInstance::github()),
                project: "owner/repo".to_owned(),
                number: 7,
            },
            title: "Test".to_owned(),
            body: String::new(),
            state: FfiPullRequestState::Open,
            is_draft: false,
            author: FfiHostingUser {
                username: "alice".to_owned(),
                name: Some("Alice".to_owned()),
                avatar_url: None,
            },
            created_at_epoch_secs: 1.0,
            updated_at_epoch_secs: 2.0,
            source: FfiPullRequestBranch {
                project: Some("owner/repo".to_owned()),
                branch: "feat".to_owned(),
                sha: "1111111111111111111111111111111111111111".to_owned(),
            },
            target: FfiPullRequestBranch {
                project: Some("owner/repo".to_owned()),
                branch: "main".to_owned(),
                sha: "2222222222222222222222222222222222222222".to_owned(),
            },
            assignees: Vec::new(),
            labels: Vec::new(),
            web_url: None,
            merge_base: None,
            conflict_status: FfiPullRequestConflictStatus::Unknown,
        };

        let effective = ffi_pr_effective_conflict_status(
            pr.clone(),
            vec![FfiPullRequestConflictEntry {
                id: pr.id.clone(),
                status: FfiPullRequestConflictStatus::Conflicts,
            }],
        );
        assert_eq!(effective, FfiPullRequestConflictStatus::Conflicts);

        assert!(ffi_pr_can_edit_title(pr.clone(), Some("ALICE".to_owned())));
        assert!(!ffi_pr_can_edit_title(pr, Some("bob".to_owned())));

        let meta = ffi_command_plan_execution_meta(FfiRepositoryCommandPlan::Push {
            remote: "origin".to_owned(),
            branch: "feat".to_owned(),
            destination: "main".to_owned(),
        });
        assert!(!meta.touches_working_copy);
        let target = meta.activity_target.expect("push has activity target");
        assert_eq!(target.transfer, FfiActivityTransfer::Push);
        assert_eq!(target.remote.as_deref(), Some("origin"));
        assert_eq!(
            target.refspec.as_deref(),
            Some("refs/heads/feat:refs/heads/main")
        );

        let _service: FfiHostingService = HostingService::GitLab.into();
    }
}
