//! 单窗口仓库引擎句柄：组合写队列、乐观暂存、补丁行选区、撤销栈与断线 / 关窗生命周期联动。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use crate::ssh::SshConnectionState;
use crate::working_copy::DiffSide;

use super::branches_review::BranchesReviewStateEngine;
use super::diff_selection::{
    DiffHunkAddress, DiffSelectionEngine, DiffSelectionEvent, DiffSelectionScope,
};
use super::extension_states::{
    NestedRepositoryStateEngine, ReflogStateEngine, StashStateEngine, SubmoduleStateEngine,
    WorktreeStateEngine,
};
use super::file_views_state::{FileContentStateEngine, FileHistoryStateEngine};
use super::history_aux::CommitSignatureEngine;
use super::history_state::HistoryStateEngine;
use super::history_suggestions::HistorySearchSuggestionsEngine;
use super::hosting_accounts::HostingAccountsEngine;
use super::operation::{OperationDescriptor, WorkingCopyOperationKind};
use super::ports::{CoreEngineEvent, EngineEventBus, PersistencePort};
use super::pull_requests::RepositoryPullRequestStateEngine;
use super::revision_comparison::RevisionComparisonEngine;
use super::session_availability::ReferenceAvailabilitySummary;
use super::session_commit::SessionCommitState;
use super::session_connection::SessionConnectionState;
use super::session_refresh::{PollRefreshRequested, PollRefreshSink, SessionRefreshState};
use super::settings::{EngineSettings, EngineSettingsStore};
use super::staging::{
    StagingPhase, StatusRowId, WorkingCopyStagingEngine, WorkingCopyStagingEvent,
};
use super::undo::{RepositoryUndoEngine, UndoHistoryEvent, UndoHistoryRegistry};
use super::wire::{EngineRepositoryLocation, generate_uuid_v4_upper};
use super::write_queue::{WriteQueueEngine, WriteQueueEvent, WriteQueueOutcome};

/// 无头仓库引擎面向表现层发布的增量事件。
#[derive(Debug, Clone, PartialEq)]
pub enum RepositoryEngineEvent {
    /// 仓库身份已打开或切换，版本号递增。
    Opened {
        /// 当前打开的仓库位置。
        location: EngineRepositoryLocation,

        /// 递增后的会话代次。
        generation: u64,
    },

    /// 工作区状态快照已更新（携带修订号与条目数量，按需读取完整条目）。
    WorkingCopyUpdated {
        /// 工作区快照修订号。
        revision: u64,

        /// 工作区状态条目总数。
        entry_count: usize,
    },

    /// 乐观暂存状态或行级勾选覆盖发生增量变化。
    StagingChanged {
        /// 当前暂存阶段。
        phase: StagingPhase,

        /// 行级临时勾选覆盖映射。
        overrides: HashMap<StatusRowId, bool>,
    },

    /// 单个补丁块的逻辑行选区计数或选区范围发生变化。
    DiffSelectionChanged {
        /// 当前选区作用域。
        scope: Option<DiffSelectionScope>,

        /// 当前选区修订版本 UUID。
        revision: String,

        /// 发生选区发布的块地址（作用域切换或重置时为 `None`）。
        hunk: Option<DiffHunkAddress>,

        /// 本次发布的已选逻辑行计数（作用域切换或重置时为 `0`）。
        published_count: usize,
    },

    /// 仓库写队列忙碌状态或执行中的操作发生变化。
    WriteQueueChanged {
        /// 发生变化的仓库位置。
        location: EngineRepositoryLocation,

        /// 通道是否完全空闲。
        is_idle: bool,

        /// 是否有用户写操作正在执行或排队。
        has_user_write: bool,

        /// 当前正在执行的写操作描述符。
        active_operation: Option<OperationDescriptor>,
    },

    /// 仓库撤销或重做栈发生变化。
    UndoHistoryChanged {
        /// 发生变化的仓库位置。
        location: EngineRepositoryLocation,

        /// 是否存在可撤销操作。
        can_undo: bool,

        /// 是否存在可重做操作。
        can_redo: bool,
    },

    /// 远端连接状态发生变化。
    ConnectionStateChanged(Option<SshConnectionState>),

    /// 引擎设置快照更新。
    SettingsChanged(EngineSettings),

    /// 远端后台轮询周期到期，请求执行一次轻量工作区刷新。
    PollRefreshRequested {
        /// 发起请求时的会话代次。
        generation: u64,

        /// 所属轮询周期代数。
        epoch: u64,
    },

    /// 双版本比较状态、提交列表或变更集已更新（携带修订号与已加载提交数）。
    RevisionComparisonUpdated {
        /// 比较状态修订号。
        revision: u64,

        /// 已加载的提交数量。
        commit_count: usize,
    },

    /// 历史列表状态、分页或引用快照已更新（携带修订号与已加载提交数）。
    HistoryUpdated {
        /// 历史状态修订号。
        revision: u64,

        /// 已加载的提交数量。
        commit_count: usize,
    },

    /// 文件历史列表、筛选或详情状态已更新（携带修订号与已加载提交数）。
    FileHistoryUpdated {
        /// 文件历史状态修订号。
        revision: u64,

        /// 已加载的提交数量。
        commit_count: usize,
    },

    /// 文件原文、Blame 或贡献者状态已更新（携带修订号）。
    FileContentUpdated {
        /// 文件内容状态修订号。
        revision: u64,
    },

    /// 储藏列表或详情状态已更新（携带修订号与储藏条数）。
    StashesUpdated {
        /// 储藏状态修订号。
        revision: u64,

        /// 当前储藏条数。
        count: usize,
    },

    /// 引用日志列表状态已更新（携带修订号与已加载条数）。
    ReflogUpdated {
        /// 引用日志状态修订号。
        revision: u64,

        /// 已加载的引用日志条数。
        entry_count: usize,
    },

    /// 子模块清单或概况状态已更新（携带修订号与子模块条数）。
    SubmodulesUpdated {
        /// 子模块状态修订号。
        revision: u64,

        /// 当前子模块条数。
        count: usize,
    },

    /// 工作树清单状态已更新（携带修订号与工作树条数）。
    WorktreesUpdated {
        /// 工作树状态修订号。
        revision: u64,

        /// 当前工作树条数。
        count: usize,
    },

    /// 嵌套仓库清单状态已更新（携带修订号与嵌套仓库条数）。
    NestedRepositoriesUpdated {
        /// 嵌套仓库状态修订号。
        revision: u64,

        /// 当前嵌套仓库条数。
        count: usize,
    },

    /// 分支整理状态、批量比较或搜索范围已更新（携带修订号与候选条数）。
    BranchesReviewUpdated {
        /// 分支整理状态修订号。
        revision: u64,

        /// 剔除基准分支后的候选分支数量。
        item_count: usize,
    },

    /// Pull Request / Merge Request 列表、详情或冲突状态已更新（携带修订号与列表条数）。
    PullRequestsUpdated {
        /// 请求主状态修订号。
        revision: u64,

        /// 当前列表请求数量。
        item_count: usize,
    },

    /// Pull Request / Merge Request CI/CD 检查状态、步骤或日志已更新（携带修订号）。
    PullRequestChecksUpdated {
        /// 检查状态修订号。
        revision: u64,
    },

    /// Pull Request / Merge Request 讨论提交与参与者状态已更新（携带修订号）。
    PullRequestConversationUpdated {
        /// 讨论状态修订号。
        revision: u64,
    },

    /// 仓库引擎句柄已分离当前仓库或显式关闭。
    Closed {
        /// 递增后的会话代次。
        generation: u64,
    },
}

/// 仓库句柄事件接收回调类型。
pub type RepositoryEventSink = Arc<dyn Fn(RepositoryEngineEvent) + Send + Sync>;

/// 仓库句柄内部无锁派发事件总线受互斥锁保护的订阅者表。
struct RepositoryEventBusState {
    /// 订阅者自增句柄计数。
    next_id: u64,

    /// 是否已关闭。
    closed: bool,

    /// 活跃订阅者列表。
    subscribers: HashMap<u64, RepositoryEventSink>,
}

impl Default for RepositoryEventBusState {
    fn default() -> Self {
        Self {
            next_id: 1,
            closed: false,
            subscribers: HashMap::new(),
        }
    }
}

/// 无锁重入安全的单句柄事件总线：派发前先释放锁，避免在回调中读取句柄状态引发死锁。
pub struct RepositoryEventBus {
    /// 受互斥锁保护的订阅者状态。
    state: Mutex<RepositoryEventBusState>,
}

impl Default for RepositoryEventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl RepositoryEventBus {
    /// 创建仓库句柄事件总线。
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RepositoryEventBusState::default()),
        }
    }

    /// 订阅句柄事件，返回订阅句柄；已关闭时返回 `0`。
    pub fn subscribe(&self, sink: RepositoryEventSink) -> u64 {
        let mut guard = self.state.lock().expect("repository event bus poisoned");

        if guard.closed {
            return 0;
        }

        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        guard.subscribers.insert(id, sink);
        id
    }

    /// 注销指定句柄对应的订阅回调。
    pub fn unsubscribe(&self, id: u64) {
        if id == 0 {
            return;
        }

        let mut guard = self.state.lock().expect("repository event bus poisoned");
        guard.subscribers.remove(&id);
    }

    /// 拷贝订阅列表并在释放锁后广播事件。
    pub fn emit(&self, event: RepositoryEngineEvent) {
        let sinks: Vec<RepositoryEventSink> = {
            let guard = self.state.lock().expect("repository event bus poisoned");

            if guard.closed || guard.subscribers.is_empty() {
                return;
            }

            guard.subscribers.values().cloned().collect()
        };

        for sink in sinks {
            sink(event.clone());
        }
    }

    /// 关闭事件总线并清空全部订阅者。
    pub fn close(&self) {
        let mut guard = self.state.lock().expect("repository event bus poisoned");
        guard.closed = true;
        guard.subscribers.clear();
    }
}

/// 句柄向各共享或子引擎注册的内部订阅 ID 集合，供 `close` 精准注销。
#[derive(Default)]
struct HandleSubscriptions {
    /// 乐观暂存状态机订阅 ID。
    staging_sub: u64,

    /// 补丁行选区引擎订阅 ID。
    diff_sub: u64,

    /// 核心引擎全局事件总线订阅 ID。
    core_sub: u64,

    /// 写队列引擎订阅 ID。
    write_queue_sub: u64,

    /// 撤销栈注册表订阅 ID。
    undo_sub: u64,
}

/// 无锁重入安全的轮询请求订阅总线。
#[derive(Default)]
struct PollRequestBusState {
    /// 订阅者自增句柄计数。
    next_id: u64,

    /// 是否已关闭。
    closed: bool,

    /// 活跃轮询请求订阅者。
    subscribers: HashMap<u64, PollRefreshSink>,
}

/// 仓库句柄内部受互斥锁保护的会话状态。
#[derive(Default)]
pub(crate) struct HandleState {
    /// 当前打开的仓库位置；未打开或已分离时为 `None`。
    pub location: Option<EngineRepositoryLocation>,

    /// 会话代次，每次 `open`、`detach_repository` 与 `close` 递增。
    pub generation: u64,

    /// 远端连接与断线恢复编排状态。
    pub connection: SessionConnectionState,

    /// 工作区快照、代次刷新、自适应轮询与单文件 Diff 状态。
    pub refresh: SessionRefreshState,

    /// 进行中操作、冲突过渡、提交草稿、配置与 SVN 远端状态。
    pub commit: SessionCommitState,

    /// 引用快照可用性摘要（远端列表、URL 与本地 / 远端分支集合）。
    pub reference_summary: ReferenceAvailabilitySummary,

    /// 是否已显式关闭。
    pub closed: bool,

    /// 内部跨模块事件转发订阅 ID。
    subscriptions: Option<HandleSubscriptions>,
}

/// 单窗口仓库无头引擎句柄：集中管理会话状态、子状态机与跨模块事件联动。
pub struct RepositoryEngineHandle {
    /// 句柄唯一标识（大写 UUID v4），同时作为提交写操作的 `owner_id`。
    pub id: String,

    /// 工作区乐观暂存状态机。
    pub staging: Arc<WorkingCopyStagingEngine>,

    /// 补丁块行选区状态机。
    pub diff_selections: Arc<DiffSelectionEngine>,

    /// 历史与文件历史搜索补全缓存引擎。
    pub suggestions: Arc<HistorySearchSuggestionsEngine>,

    /// 提交与标签签名校验状态机。
    pub signatures: Arc<CommitSignatureEngine>,

    /// 仓库历史列表、引用刷新合并、范围记忆与详情状态机。
    pub history: Arc<HistoryStateEngine>,

    /// 双版本比较无头状态机。
    pub comparison: Arc<RevisionComparisonEngine>,

    /// 文件历史无头状态机。
    pub file_history: Arc<FileHistoryStateEngine>,

    /// 文件原文与 Blame 无头状态机。
    pub file_content: Arc<FileContentStateEngine>,

    /// 储藏列表、选择与详情无头状态机。
    pub stashes: Arc<StashStateEngine>,

    /// 引用日志与右栏详情无头状态机。
    pub reflog: Arc<ReflogStateEngine>,

    /// 子模块清单与概况无头状态机。
    pub submodules: Arc<SubmoduleStateEngine>,

    /// 工作树清单无头状态机。
    pub worktrees: Arc<WorktreeStateEngine>,

    /// 嵌套仓库清单无头状态机。
    pub nested_repositories: Arc<NestedRepositoryStateEngine>,

    /// 分支整理无头状态机。
    pub branches_review: Arc<BranchesReviewStateEngine>,

    /// Pull Request / Merge Request、CI 检查与讨论无头状态机。
    pub pull_requests: Arc<RepositoryPullRequestStateEngine>,

    /// 共享写队列引擎。
    write_queue: Arc<WriteQueueEngine>,

    /// 跨关窗撤销历史注册表。
    undo_histories: Arc<UndoHistoryRegistry>,

    /// 应用级事件总线。
    core_event_bus: Arc<EngineEventBus>,

    /// 应用级运行配置存储（供轮询自动重载开关检查）。
    settings: Arc<EngineSettingsStore>,

    /// 宿主持久化端口（供 PR 关联配置加载等读取）。
    persistence: Arc<dyn PersistencePort>,

    /// 托管服务账号存储引擎（供 PR / 发布可用性判定读取）。
    hosting_accounts: Arc<HostingAccountsEngine>,

    /// 所属 `CoreEngine` 的活跃句柄注册表弱引用。
    handles_registry: Weak<Mutex<HashMap<String, Arc<RepositoryEngineHandle>>>>,

    /// 指向自身的弱引用，供外部首次订阅时按需惰性绑定子模块转发器。
    self_weak: Weak<RepositoryEngineHandle>,

    /// 受互斥锁保护的内部会话状态。
    state: Mutex<HandleState>,

    /// 面向表现层的无锁派发事件总线。
    event_bus: RepositoryEventBus,

    /// 远端轮询到期请求订阅表。
    poll_bus: Mutex<PollRequestBusState>,
}

impl RepositoryEngineHandle {
    /// 创建仓库句柄实例；子模块事件转发器延后至首次 `subscribe` 时惰性绑定，常规无订阅运行期零开销。
    pub(crate) fn create(
        write_queue: Arc<WriteQueueEngine>,
        undo_histories: Arc<UndoHistoryRegistry>,
        core_event_bus: Arc<EngineEventBus>,
        settings: Arc<EngineSettingsStore>,
        persistence: Arc<dyn PersistencePort>,
        hosting_accounts: Arc<HostingAccountsEngine>,
        handles_registry: Weak<Mutex<HashMap<String, Arc<RepositoryEngineHandle>>>>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak: &Weak<Self>| {
            let weak_for_history = weak.clone();
            let history_persistence = Arc::clone(&persistence);

            let history = Arc::new(HistoryStateEngine::with_event_sink(
                history_persistence,
                Arc::new(move |revision, commit_count| {
                    if let Some(this) = weak_for_history.upgrade() {
                        this.event_bus.emit(RepositoryEngineEvent::HistoryUpdated {
                            revision,
                            commit_count,
                        });
                    }
                }),
            ));

            let weak_for_comparison = weak.clone();
            let comparison_persistence = Arc::clone(&persistence);

            let comparison = Arc::new(RevisionComparisonEngine::with_event_sink(
                comparison_persistence,
                Arc::new(move |revision, commit_count| {
                    if let Some(this) = weak_for_comparison.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::RevisionComparisonUpdated {
                                revision,
                                commit_count,
                            });
                    }
                }),
            ));

            let weak_for_file_history = weak.clone();
            let file_history_persistence = Arc::clone(&persistence);

            let file_history = Arc::new(FileHistoryStateEngine::with_event_sink(
                file_history_persistence,
                Arc::new(move |revision, commit_count| {
                    if let Some(this) = weak_for_file_history.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::FileHistoryUpdated {
                                revision,
                                commit_count,
                            });
                    }
                }),
            ));

            let weak_for_file_content = weak.clone();

            let file_content = Arc::new(FileContentStateEngine::with_event_sink(Arc::new(
                move |revision| {
                    if let Some(this) = weak_for_file_content.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::FileContentUpdated { revision });
                    }
                },
            )));

            let weak_for_stashes = weak.clone();
            let stashes_persistence = Arc::clone(&persistence);

            let stashes = Arc::new(StashStateEngine::with_event_sink(
                stashes_persistence,
                Arc::new(move |revision, count| {
                    if let Some(this) = weak_for_stashes.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::StashesUpdated { revision, count });
                    }
                }),
            ));

            let weak_for_reflog = weak.clone();
            let reflog_persistence = Arc::clone(&persistence);

            let reflog = Arc::new(ReflogStateEngine::with_event_sink(
                reflog_persistence,
                Arc::new(move |revision, entry_count| {
                    if let Some(this) = weak_for_reflog.upgrade() {
                        this.event_bus.emit(RepositoryEngineEvent::ReflogUpdated {
                            revision,
                            entry_count,
                        });
                    }
                }),
            ));

            let weak_for_submodules = weak.clone();

            let submodules = Arc::new(SubmoduleStateEngine::with_event_sink(Arc::new(
                move |revision, count| {
                    if let Some(this) = weak_for_submodules.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::SubmodulesUpdated { revision, count });
                    }
                },
            )));

            let weak_for_worktrees = weak.clone();

            let worktrees = Arc::new(WorktreeStateEngine::with_event_sink(Arc::new(
                move |revision, count| {
                    if let Some(this) = weak_for_worktrees.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::WorktreesUpdated { revision, count });
                    }
                },
            )));

            let weak_for_nested_repositories = weak.clone();

            let nested_repositories = Arc::new(NestedRepositoryStateEngine::with_event_sink(
                Arc::new(move |revision, count| {
                    if let Some(this) = weak_for_nested_repositories.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::NestedRepositoriesUpdated {
                                revision,
                                count,
                            });
                    }
                }),
            ));

            let weak_for_branches_review = weak.clone();
            let branches_review_persistence = Arc::clone(&persistence);

            let branches_review = Arc::new(BranchesReviewStateEngine::with_event_sink(
                branches_review_persistence,
                Arc::new(move |revision, item_count| {
                    if let Some(this) = weak_for_branches_review.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::BranchesReviewUpdated {
                                revision,
                                item_count,
                            });
                    }
                }),
            ));

            let weak_for_pr_state = weak.clone();
            let weak_for_pr_checks = weak.clone();
            let weak_for_pr_conversation = weak.clone();
            let pull_requests_persistence = Arc::clone(&persistence);

            let pull_requests = Arc::new(RepositoryPullRequestStateEngine::with_event_sinks(
                pull_requests_persistence,
                Arc::new(move |revision, item_count| {
                    if let Some(this) = weak_for_pr_state.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::PullRequestsUpdated {
                                revision,
                                item_count,
                            });
                    }
                }),
                Arc::new(move |revision| {
                    if let Some(this) = weak_for_pr_checks.upgrade() {
                        this.event_bus
                            .emit(RepositoryEngineEvent::PullRequestChecksUpdated { revision });
                    }
                }),
                Arc::new(move |revision| {
                    if let Some(this) = weak_for_pr_conversation.upgrade() {
                        this.event_bus.emit(
                            RepositoryEngineEvent::PullRequestConversationUpdated { revision },
                        );
                    }
                }),
            ));

            Self {
                id: generate_uuid_v4_upper(),
                staging: Arc::new(WorkingCopyStagingEngine::new()),
                diff_selections: Arc::new(DiffSelectionEngine::new()),
                suggestions: Arc::new(HistorySearchSuggestionsEngine::new()),
                signatures: Arc::new(CommitSignatureEngine::new()),
                history,
                comparison,
                file_history,
                file_content,
                stashes,
                reflog,
                submodules,
                worktrees,
                nested_repositories,
                branches_review,
                pull_requests,
                write_queue,
                undo_histories,
                core_event_bus,
                settings,
                persistence,
                hosting_accounts,
                handles_registry,
                self_weak: weak.clone(),
                state: Mutex::new(HandleState::default()),
                event_bus: RepositoryEventBus::new(),
                poll_bus: Mutex::new(PollRequestBusState {
                    next_id: 1,
                    closed: false,
                    subscribers: HashMap::new(),
                }),
            }
        })
    }

    /// 返回宿主持久化端口引用。
    pub(crate) fn persistence(&self) -> &Arc<dyn PersistencePort> {
        &self.persistence
    }

    /// 返回托管服务账号存储引擎引用。
    pub(crate) fn hosting_accounts(&self) -> &Arc<HostingAccountsEngine> {
        &self.hosting_accounts
    }

    /// 在持锁状态下读取会话内部状态。
    pub(crate) fn with_state<R>(&self, reader: impl FnOnce(&HandleState) -> R) -> R {
        let guard = self.state.lock().expect("repository handle lock poisoned");
        reader(&guard)
    }

    /// 在持锁状态下修改会话内部状态。
    pub(crate) fn with_state_mut<R>(&self, mutator: impl FnOnce(&mut HandleState) -> R) -> R {
        let mut guard = self.state.lock().expect("repository handle lock poisoned");
        mutator(&mut guard)
    }

    /// 在锁外广播增量事件。
    pub(crate) fn emit_event(&self, event: RepositoryEngineEvent) {
        self.event_bus.emit(event);
    }

    /// 通知写队列远端连接已断开，取消本仓库尚未执行的排队写入。
    pub(crate) fn write_queue_disconnected(
        &self,
        location: &EngineRepositoryLocation,
    ) -> WriteQueueOutcome {
        self.write_queue.disconnected(location)
    }

    /// 将内部弱引用升级为强引用。
    pub(crate) fn upgrade_self(&self) -> Option<Arc<Self>> {
        self.self_weak.upgrade()
    }

    /// 读取当前自动重载仓库设置开关。
    pub(crate) fn is_auto_reload_enabled(&self) -> bool {
        self.settings.current().auto_reloads_repository
    }

    /// 注册远端轮询到期请求订阅者。
    pub(crate) fn subscribe_poll_sink(&self, sink: PollRefreshSink) -> u64 {
        let mut guard = self.poll_bus.lock().expect("poll bus lock poisoned");

        if guard.closed {
            return 0;
        }

        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        guard.subscribers.insert(id, sink);
        id
    }

    /// 注销远端轮询到期请求订阅者。
    pub(crate) fn unsubscribe_poll_sink(&self, id: u64) {
        if id == 0 {
            return;
        }

        let mut guard = self.poll_bus.lock().expect("poll bus lock poisoned");
        guard.subscribers.remove(&id);
    }

    /// 在锁外向所有轮询订阅者广播到期刷新请求，并同步发往仓库增量事件总线。
    pub(crate) fn emit_poll_requested(&self, event: PollRefreshRequested) {
        let sinks: Vec<PollRefreshSink> = {
            let guard = self.poll_bus.lock().expect("poll bus lock poisoned");

            if guard.closed {
                return;
            }

            guard.subscribers.values().cloned().collect()
        };

        for sink in sinks {
            sink(event);
        }

        self.event_bus
            .emit(RepositoryEngineEvent::PollRefreshRequested {
                generation: event.generation,
                epoch: event.epoch,
            });
    }

    /// 解除全部子模块转发订阅。
    fn detach_subscriptions(&self, subs: HandleSubscriptions) {
        self.staging.unsubscribe(subs.staging_sub);
        self.diff_selections.unsubscribe(subs.diff_sub);
        self.core_event_bus.unsubscribe(subs.core_sub);
        self.write_queue.unsubscribe(subs.write_queue_sub);
        self.undo_histories.unsubscribe(subs.undo_sub);
    }

    /// 绑定各子模块与全局总线事件转发（全部回调仅持 `Weak`，避免引用环）。
    fn attach_subscriptions(handle: &Arc<Self>) -> HandleSubscriptions {
        let weak_for_staging = Arc::downgrade(handle);
        let staging_sub = handle.staging.subscribe(Arc::new(move |event| {
            let Some(this) = weak_for_staging.upgrade() else {
                return;
            };

            let WorkingCopyStagingEvent::Changed { phase, overrides } = event;
            this.event_bus
                .emit(RepositoryEngineEvent::StagingChanged { phase, overrides });
        }));

        let weak_for_diff = Arc::downgrade(handle);
        let diff_sub = handle.diff_selections.subscribe(Arc::new(move |event| {
            let Some(this) = weak_for_diff.upgrade() else {
                return;
            };

            match event {
                DiffSelectionEvent::ScopeChanged { scope, revision } => {
                    this.event_bus
                        .emit(RepositoryEngineEvent::DiffSelectionChanged {
                            scope,
                            revision,
                            hunk: None,
                            published_count: 0,
                        });
                }

                DiffSelectionEvent::HunkSelectionPublished {
                    address,
                    selected_line_ids,
                } => {
                    let scope = this.diff_selections.scope();
                    let revision = this.diff_selections.revision();

                    this.event_bus
                        .emit(RepositoryEngineEvent::DiffSelectionChanged {
                            scope,
                            revision,
                            hunk: Some(address),
                            published_count: selected_line_ids.len(),
                        });
                }
            }
        }));

        let weak_for_core = Arc::downgrade(handle);
        let core_sub = handle.core_event_bus.subscribe(Arc::new(move |event| {
            let Some(this) = weak_for_core.upgrade() else {
                return;
            };

            if let CoreEngineEvent::SettingsChanged(settings) = event {
                this.event_bus
                    .emit(RepositoryEngineEvent::SettingsChanged(settings));
            }
        }));

        let weak_for_wq = Arc::downgrade(handle);
        let write_queue_sub = handle.write_queue.subscribe(Arc::new(move |event| {
            let Some(this) = weak_for_wq.upgrade() else {
                return;
            };

            if let WriteQueueEvent::LaneChanged {
                location,
                is_idle,
                has_user_write,
                executing_operation,
                ..
            } = event
                && this.location().as_ref() == Some(&location)
            {
                this.event_bus
                    .emit(RepositoryEngineEvent::WriteQueueChanged {
                        location,
                        is_idle,
                        has_user_write,
                        active_operation: executing_operation,
                    });
            }
        }));

        let weak_for_undo = Arc::downgrade(handle);
        let undo_sub = handle
            .undo_histories
            .subscribe(Arc::new(move |location, event| {
                let Some(this) = weak_for_undo.upgrade() else {
                    return;
                };

                if this.location().as_ref() != Some(&location) {
                    return;
                }

                let UndoHistoryEvent::Updated {
                    undo_count,
                    redo_count,
                    ..
                } = event;

                this.event_bus
                    .emit(RepositoryEngineEvent::UndoHistoryChanged {
                        location,
                        can_undo: undo_count > 0,
                        can_redo: redo_count > 0,
                    });
            }));

        HandleSubscriptions {
            staging_sub,
            diff_sub,
            core_sub,
            write_queue_sub,
            undo_sub,
        }
    }

    /// 返回句柄唯一标识（与写队列 `owner_id` 一致）。
    pub fn id(&self) -> &str {
        &self.id
    }

    /// 返回当前打开的仓库位置（若有）。
    pub fn location(&self) -> Option<EngineRepositoryLocation> {
        self.state
            .lock()
            .expect("repository handle lock poisoned")
            .location
            .clone()
    }

    /// 返回当前会话代次。
    pub fn generation(&self) -> u64 {
        self.state
            .lock()
            .expect("repository handle lock poisoned")
            .generation
    }

    /// 返回当前工作区快照修订号。
    pub fn working_copy_revision(&self) -> u64 {
        self.state
            .lock()
            .expect("repository handle lock poisoned")
            .refresh
            .working_copy_revision
    }

    /// 返回句柄是否已关闭。
    pub fn is_closed(&self) -> bool {
        self.state
            .lock()
            .expect("repository handle lock poisoned")
            .closed
    }

    /// 注册仓库句柄增量事件订阅者，返回订阅句柄；已关闭时返回 `0`。
    pub fn subscribe(&self, sink: RepositoryEventSink) -> u64 {
        let needs_attach = {
            let guard = self.state.lock().expect("repository handle lock poisoned");

            if guard.closed {
                return 0;
            }

            guard.subscriptions.is_none()
        };

        if needs_attach && let Some(strong) = self.self_weak.upgrade() {
            let subs = Self::attach_subscriptions(&strong);
            let mut guard = self.state.lock().expect("repository handle lock poisoned");

            if guard.closed || guard.subscriptions.is_some() {
                drop(guard);
                self.detach_subscriptions(subs);
            } else {
                guard.subscriptions = Some(subs);
            }
        }

        self.event_bus.subscribe(sink)
    }

    /// 注销指定句柄对应的订阅回调。
    pub fn unsubscribe(&self, id: u64) {
        self.event_bus.unsubscribe(id);
    }

    /// 打开或切换当前窗口的仓库，先重置旧仓库状态再递增代次并广播 `Opened`。
    pub fn open(&self, repository: EngineRepositoryLocation) -> (u64, WriteQueueOutcome, Vec<u64>) {
        if self.is_closed() {
            return (self.generation(), WriteQueueOutcome::default(), Vec::new());
        }

        let (cancelled_previous_writes, retired_diff_models) = self.reset_repository_state();

        let generation = {
            let mut guard = self.state.lock().expect("repository handle lock poisoned");

            if guard.closed {
                return (
                    guard.generation,
                    cancelled_previous_writes,
                    retired_diff_models,
                );
            }

            guard.location = Some(repository.clone());
            guard.generation = guard.generation.saturating_add(1);
            guard.generation
        };

        self.event_bus.emit(RepositoryEngineEvent::Opened {
            location: repository,
            generation,
        });

        (generation, cancelled_previous_writes, retired_diff_models)
    }

    /// 记下一次新的工作区状态快照，递增修订号、按需撤回乐观暂存覆盖并广播 `WorkingCopyUpdated`。
    pub fn record_working_copy_snapshot(&self, entry_count: usize) -> u64 {
        let revision = {
            let mut guard = self.state.lock().expect("repository handle lock poisoned");
            guard.refresh.working_copy_revision =
                guard.refresh.working_copy_revision.wrapping_add(1);
            guard.refresh.working_copy_revision
        };

        self.staging.drop_overrides_if_not_waiting();

        self.event_bus
            .emit(RepositoryEngineEvent::WorkingCopyUpdated {
                revision,
                entry_count,
            });

        revision
    }

    /// 分离当前仓库并重置会话内部状态，但保留句柄及外层事件订阅供同一窗口切换到下一仓库复用。
    pub fn detach_repository(&self) -> (u64, WriteQueueOutcome, Vec<u64>) {
        if self.is_closed() {
            return (self.generation(), WriteQueueOutcome::default(), Vec::new());
        }

        let (cancelled_previous_writes, retired_diff_models) = self.reset_repository_state();

        let generation = {
            let mut guard = self.state.lock().expect("repository handle lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.generation
        };

        self.event_bus
            .emit(RepositoryEngineEvent::Closed { generation });

        (generation, cancelled_previous_writes, retired_diff_models)
    }

    /// 显式关闭句柄（幂等）：清理内部订阅与子状态机、发出最后一条 `Closed` 事件并从活跃注册表移除。
    pub fn close(&self) -> Option<(u64, WriteQueueOutcome, Vec<u64>)> {
        let (prev_loc, generation, subscriptions) = {
            let mut guard = self.state.lock().expect("repository handle lock poisoned");

            if guard.closed {
                return None;
            }

            guard.closed = true;
            let prev_loc = guard.location.take();
            guard.connection.reset();
            guard.refresh.reset();
            guard.commit.reset();
            guard.reference_summary = ReferenceAvailabilitySummary::default();
            guard.generation = guard.generation.saturating_add(1);
            let generation = guard.generation;
            let subs = guard.subscriptions.take();
            (prev_loc, generation, subs)
        };

        if let Some(subs) = subscriptions {
            self.detach_subscriptions(subs);
        }

        let cancelled_previous_writes = match prev_loc {
            Some(loc) => self.write_queue.closed_owner(&self.id, &loc),
            None => WriteQueueOutcome::default(),
        };

        self.staging.close();
        let retired_diff_models = self.diff_selections.close();
        self.suggestions.close();
        self.history.close();
        self.signatures.set_can_verify(false);
        self.signatures.reset();
        self.comparison.close();
        self.file_history.close();
        self.file_content.close();
        self.stashes.close();
        self.reflog.close();
        self.submodules.close();
        self.worktrees.close();
        self.nested_repositories.close();
        self.branches_review.close();
        self.pull_requests.close();

        {
            let mut poll_guard = self.poll_bus.lock().expect("poll bus lock poisoned");
            poll_guard.closed = true;
            poll_guard.subscribers.clear();
        }

        self.event_bus
            .emit(RepositoryEngineEvent::Closed { generation });
        self.event_bus.close();

        if let Some(registry) = self.handles_registry.upgrade() {
            registry
                .lock()
                .expect("core handles lock poisoned")
                .remove(&self.id);
        }

        Some((generation, cancelled_previous_writes, retired_diff_models))
    }

    /// 仓库当前是否具备写入前提：本机仓库直接可写，远端仓库需已建立连接且未处于等待断线恢复核对状态。
    pub fn can_write(&self) -> bool {
        let guard = self.state.lock().expect("repository handle lock poisoned");

        let Some(location) = &guard.location else {
            return false;
        };

        if guard.connection.awaiting_recovery {
            return false;
        }

        location.host().is_none()
            || guard.connection.connection_state == Some(SshConnectionState::Connected)
    }

    /// 当前仓库写队列是否完全空闲（无排队与执行中写操作）。
    pub fn is_write_queue_idle(&self) -> bool {
        let Some(location) = self.location() else {
            return false;
        };

        self.write_queue.is_idle(&location)
    }

    /// 当前仓库写队列中是否存在用户发起的写操作。
    pub fn has_user_write(&self) -> bool {
        let Some(location) = self.location() else {
            return false;
        };

        self.write_queue.has_user_write(&location)
    }

    /// 是否有涉及工作区或索引的其它写操作正在执行（本句柄发起的暂存写操作除外）。
    pub fn is_working_copy_locked(&self) -> bool {
        let Some(location) = self.location() else {
            return false;
        };

        self.write_queue
            .executing(&location)
            .is_some_and(|exec| exec.touches_working_copy)
            && !self.is_own_staging_executing()
    }

    /// 当前是否允许发起修改工作区文件或索引的写操作。
    pub fn can_write_files(&self) -> bool {
        self.can_write() && !self.is_working_copy_locked() && !self.is_own_staging_executing()
    }

    /// 当前是否允许点击文件列表的暂存勾选框（允许在暂存进行中继续合并排队）。
    pub fn can_toggle_staging(&self) -> bool {
        self.can_write_files() || self.is_own_staging_executing()
    }

    /// 本句柄发起的文件级暂存写操作是否仍在执行（含 `dequeue_next` 回到 `Idle` 后的撤销快照结算窗口）。
    fn is_own_staging_executing(&self) -> bool {
        if self.staging.is_running() {
            return true;
        }

        let Some(location) = self.location() else {
            return false;
        };

        self.write_queue.executing(&location).is_some_and(|exec| {
            exec.owner_id.as_deref() == Some(self.id.as_str())
                && matches!(
                    exec.operation,
                    OperationDescriptor::WorkingCopy(
                        WorkingCopyOperationKind::Stage | WorkingCopyOperationKind::Unstage
                    )
                )
        })
    }

    /// 返回当前打开仓库对应的跨关窗撤销栈引擎句柄（未打开仓库时为 `None`）。
    pub fn undo_history(&self) -> Option<Arc<RepositoryUndoEngine>> {
        self.location()
            .map(|location| self.undo_histories.for_repository(&location))
    }

    /// 重置当前仓库关联的临时状态（取消本句柄待执行写入、撤回暂存覆盖、清空补丁选区作用域与连接 / 刷新 / 提交状态）。
    fn reset_repository_state(&self) -> (WriteQueueOutcome, Vec<u64>) {
        let prev_loc = {
            let mut guard = self.state.lock().expect("repository handle lock poisoned");
            guard.connection.reset();
            guard.refresh.reset();
            guard.commit.reset();
            guard.reference_summary = ReferenceAvailabilitySummary::default();
            guard.location.take()
        };

        let cancelled = match prev_loc {
            Some(loc) => self.write_queue.closed_owner(&self.id, &loc),
            None => WriteQueueOutcome::default(),
        };

        self.staging.withdraw();
        let retired = self.diff_selections.set_scope(None, DiffSide::Unstaged);
        self.suggestions.close();
        self.history.close();
        self.signatures.set_can_verify(false);
        self.signatures.reset();
        self.comparison.close();
        self.file_history.close();
        self.file_content.close();
        self.stashes.close();
        self.reflog.close();
        self.submodules.close();
        self.worktrees.close();
        self.nested_repositories.close();
        self.branches_review.close();
        self.pull_requests.close();

        (cancelled, retired)
    }
}
