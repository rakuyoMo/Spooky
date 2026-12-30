//! 单窗口仓库引擎句柄的 UniFFI 导出层。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use spooky_core::engine::repository_handle::{
    RepositoryEngineEvent, RepositoryEngineHandle, RepositoryEventSink,
};
use spooky_core::engine::session_availability::ReferenceCandidate;
use spooky_core::engine::session_refresh::SystemPollClock;
use spooky_core::engine::staging::StatusRowId;
use spooky_core::references::snapshot::RepositoryReference;
use spooky_core::svn::SvnRemote;
use spooky_core::working_copy::{StatusEntry, WorkingCopyServiceError, WorkingCopyStatus};

use crate::git::FfiGitRunner;
use crate::references::FfiRepositoryReference;
use crate::runtime::FfiCancelToken;
use crate::ssh::FfiSshConnectionState;
use crate::svn::FfiSvnRemote;
use crate::working_copy::{
    FfiCommitConfiguration, FfiConflictVersion, FfiDiffSide, FfiRepositoryOperationState,
    FfiStatusEntry, FfiWorkingCopyContext, FfiWorkingCopyServiceError, FfiWorkingCopyStatus,
};

use super::FfiEngineRepositoryLocation;
use super::branches_review::FfiBranchesReviewStateEngine;
use super::extension_states::{
    FfiNestedRepositoryStateEngine, FfiReflogStateEngine, FfiStashStateEngine,
    FfiSubmoduleStateEngine, FfiWorktreeStateEngine,
};
use super::file_views_states::{FfiFileContentStateEngine, FfiFileHistoryStateEngine};
use super::history_state_engine::FfiHistoryStateEngine;
use super::history_states::{
    FfiCommitSignatureEngine, FfiHistorySearchSuggestionsEngine, FfiRevisionComparisonEngine,
};
use super::operation::{
    FfiConflictSideLabel, FfiOperationDescriptor, FfiSvnOperation, FfiWorkspaceProgressDescriptor,
};
use super::pull_requests_engine::FfiPullRequestStateEngine;
use super::session::{
    FfiApplyRefreshOutcome, FfiCommitDraft, FfiCommitDraftSnapshot, FfiCommitMessagePlan,
    FfiCommitterIdentity, FfiContextReadTicket, FfiDiffAppearanceOutcome, FfiDiffViewState,
    FfiEntryAvailabilityFlags, FfiFinishRefreshOutcome, FfiInterruptedWriteRecord,
    FfiPollRefreshSink, FfiPollRefreshSinkAdapter, FfiPreparedRefreshRead,
    FfiReconnectionRecoveryOutcome, FfiReferenceAvailabilitySummary, FfiReferenceCandidate,
    FfiRefreshBeginOutcome, FfiRefreshExecutionOutcome, FfiRefreshGitReadResult,
    FfiRemotePollingState, FfiRemoteRecoveryRecord, FfiSessionCommitSnapshot, FfiSetActiveOutcome,
    FfiSvnRemotesState, FfiWorkingCopySummary, FfiWorkspaceProgressState,
};
use super::settings_bookmarks::FfiEngineSettings;
use super::staging_diff::{
    FfiDiffHunkAddress, FfiDiffSelectionScope, FfiDiffSelectionStore, FfiStagingPhase,
    FfiStatusRowId, FfiWorkingCopyStagingEngine,
};
use super::undo::FfiRepositoryUndoEngine;
use super::write_queue::FfiWriteQueueOutcome;

/// 无头仓库引擎面向表现层发布增量事件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiRepositoryEngineEvent {
    /// 仓库身份已打开或切换，版本号递增。
    Opened {
        /// 当前打开的仓库位置。
        location: FfiEngineRepositoryLocation,

        /// 递增后的会话代次。
        generation: u64,
    },

    /// 工作区状态快照已更新。
    WorkingCopyUpdated {
        /// 工作区快照修订号。
        revision: u64,

        /// 工作区状态条目总数。
        entry_count: u64,
    },

    /// 乐观暂存状态或行级勾选覆盖发生增量变化。
    StagingChanged {
        /// 当前暂存阶段。
        phase: FfiStagingPhase,

        /// 行级临时勾选覆盖映射。
        overrides: HashMap<FfiStatusRowId, bool>,
    },

    /// 单个补丁块的逻辑行选区计数或选区范围发生变化。
    DiffSelectionChanged {
        /// 当前选区作用域。
        scope: Option<FfiDiffSelectionScope>,

        /// 当前选区修订版本 UUID。
        revision: String,

        /// 发生选区发布的块地址。
        hunk: Option<FfiDiffHunkAddress>,

        /// 本次发布的已选逻辑行计数。
        published_count: u64,
    },

    /// 仓库写队列忙碌状态或执行中的操作发生变化。
    WriteQueueChanged {
        /// 发生变化的仓库位置。
        location: FfiEngineRepositoryLocation,

        /// 通道是否完全空闲。
        is_idle: bool,

        /// 是否有用户写操作正在执行或排队。
        has_user_write: bool,

        /// 当前正在执行的写操作描述符。
        active_operation: Option<FfiOperationDescriptor>,
    },

    /// 仓库撤销或重做栈发生变化。
    UndoHistoryChanged {
        /// 发生变化的仓库位置。
        location: FfiEngineRepositoryLocation,

        /// 是否存在可撤销操作。
        can_undo: bool,

        /// 是否存在可重做操作。
        can_redo: bool,
    },

    /// 远端连接状态发生变化。
    ConnectionStateChanged {
        /// 远端 SSH 连接状态。
        state: Option<FfiSshConnectionState>,
    },

    /// 引擎设置快照更新。
    SettingsChanged {
        /// 最新配置快照。
        settings: FfiEngineSettings,
    },

    /// 远端后台轮询周期到期，请求执行一次轻量工作区刷新。
    PollRefreshRequested {
        /// 发起请求时的会话代次。
        generation: u64,

        /// 所属轮询周期代数。
        epoch: u64,
    },

    /// 双版本比较状态、提交列表或变更集已更新。
    RevisionComparisonUpdated {
        /// 比较状态修订号。
        revision: u64,

        /// 已加载的提交数量。
        commit_count: u64,
    },

    /// 历史列表状态、分页或引用快照已更新。
    HistoryUpdated {
        /// 历史状态修订号。
        revision: u64,

        /// 已加载的提交数量。
        commit_count: u64,
    },

    /// 文件历史列表、筛选或详情状态已更新。
    FileHistoryUpdated {
        /// 文件历史状态修订号。
        revision: u64,

        /// 已加载的提交数量。
        commit_count: u64,
    },

    /// 文件原文、Blame 或贡献者状态已更新。
    FileContentUpdated {
        /// 文件内容状态修订号。
        revision: u64,
    },

    /// 储藏列表或详情状态已更新。
    StashesUpdated {
        /// 储藏状态修订号。
        revision: u64,

        /// 当前储藏条数。
        count: u64,
    },

    /// 引用日志列表状态已更新。
    ReflogUpdated {
        /// 引用日志状态修订号。
        revision: u64,

        /// 已加载的引用日志条数。
        entry_count: u64,
    },

    /// 子模块清单或概况状态已更新。
    SubmodulesUpdated {
        /// 子模块状态修订号。
        revision: u64,

        /// 当前子模块条数。
        count: u64,
    },

    /// 工作树清单状态已更新。
    WorktreesUpdated {
        /// 工作树状态修订号。
        revision: u64,

        /// 当前工作树条数。
        count: u64,
    },

    /// 嵌套仓库清单状态已更新。
    NestedRepositoriesUpdated {
        /// 嵌套仓库状态修订号。
        revision: u64,

        /// 当前嵌套仓库条数。
        count: u64,
    },

    /// 分支整理状态、批量比较或搜索范围已更新。
    BranchesReviewUpdated {
        /// 分支整理状态修订号。
        revision: u64,

        /// 剔除基准分支后的候选分支条数。
        item_count: u64,
    },

    /// Pull Request / Merge Request 列表、详情或冲突状态已更新。
    PullRequestsUpdated {
        /// 请求主状态修订号。
        revision: u64,

        /// 当前列表请求条数。
        item_count: u64,
    },

    /// Pull Request / Merge Request CI/CD 检查状态、步骤或日志已更新。
    PullRequestChecksUpdated {
        /// 检查状态修订号。
        revision: u64,
    },

    /// Pull Request / Merge Request 讨论提交与参与者状态已更新。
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

impl From<RepositoryEngineEvent> for FfiRepositoryEngineEvent {
    fn from(event: RepositoryEngineEvent) -> Self {
        match event {
            RepositoryEngineEvent::Opened {
                location,
                generation,
            } => Self::Opened {
                location: location.into(),
                generation,
            },

            RepositoryEngineEvent::WorkingCopyUpdated {
                revision,
                entry_count,
            } => Self::WorkingCopyUpdated {
                revision,
                entry_count: entry_count as u64,
            },

            RepositoryEngineEvent::StagingChanged { phase, overrides } => Self::StagingChanged {
                phase: phase.into(),
                overrides: overrides
                    .into_iter()
                    .map(|(row, staged)| (row.into(), staged))
                    .collect(),
            },

            RepositoryEngineEvent::DiffSelectionChanged {
                scope,
                revision,
                hunk,
                published_count,
            } => Self::DiffSelectionChanged {
                scope: scope.map(Into::into),
                revision,
                hunk: hunk.map(Into::into),
                published_count: published_count as u64,
            },

            RepositoryEngineEvent::WriteQueueChanged {
                location,
                is_idle,
                has_user_write,
                active_operation,
            } => Self::WriteQueueChanged {
                location: location.into(),
                is_idle,
                has_user_write,
                active_operation: active_operation.map(Into::into),
            },

            RepositoryEngineEvent::UndoHistoryChanged {
                location,
                can_undo,
                can_redo,
            } => Self::UndoHistoryChanged {
                location: location.into(),
                can_undo,
                can_redo,
            },

            RepositoryEngineEvent::ConnectionStateChanged(state) => Self::ConnectionStateChanged {
                state: state.map(Into::into),
            },

            RepositoryEngineEvent::SettingsChanged(settings) => Self::SettingsChanged {
                settings: settings.into(),
            },

            RepositoryEngineEvent::PollRefreshRequested { generation, epoch } => {
                Self::PollRefreshRequested { generation, epoch }
            }

            RepositoryEngineEvent::RevisionComparisonUpdated {
                revision,
                commit_count,
            } => Self::RevisionComparisonUpdated {
                revision,
                commit_count: commit_count as u64,
            },

            RepositoryEngineEvent::HistoryUpdated {
                revision,
                commit_count,
            } => Self::HistoryUpdated {
                revision,
                commit_count: commit_count as u64,
            },

            RepositoryEngineEvent::FileHistoryUpdated {
                revision,
                commit_count,
            } => Self::FileHistoryUpdated {
                revision,
                commit_count: commit_count as u64,
            },

            RepositoryEngineEvent::FileContentUpdated { revision } => {
                Self::FileContentUpdated { revision }
            }

            RepositoryEngineEvent::StashesUpdated { revision, count } => Self::StashesUpdated {
                revision,
                count: count as u64,
            },

            RepositoryEngineEvent::ReflogUpdated {
                revision,
                entry_count,
            } => Self::ReflogUpdated {
                revision,
                entry_count: entry_count as u64,
            },

            RepositoryEngineEvent::SubmodulesUpdated { revision, count } => {
                Self::SubmodulesUpdated {
                    revision,
                    count: count as u64,
                }
            }

            RepositoryEngineEvent::WorktreesUpdated { revision, count } => Self::WorktreesUpdated {
                revision,
                count: count as u64,
            },

            RepositoryEngineEvent::NestedRepositoriesUpdated { revision, count } => {
                Self::NestedRepositoriesUpdated {
                    revision,
                    count: count as u64,
                }
            }

            RepositoryEngineEvent::BranchesReviewUpdated {
                revision,
                item_count,
            } => Self::BranchesReviewUpdated {
                revision,
                item_count: item_count as u64,
            },

            RepositoryEngineEvent::PullRequestsUpdated {
                revision,
                item_count,
            } => Self::PullRequestsUpdated {
                revision,
                item_count: item_count as u64,
            },

            RepositoryEngineEvent::PullRequestChecksUpdated { revision } => {
                Self::PullRequestChecksUpdated { revision }
            }

            RepositoryEngineEvent::PullRequestConversationUpdated { revision } => {
                Self::PullRequestConversationUpdated { revision }
            }

            RepositoryEngineEvent::Closed { generation } => Self::Closed { generation },
        }
    }
}

/// 仓库句柄事件宿主回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiRepositoryEventSink: Send + Sync {
    /// 接收一条仓库句柄增量事件。
    fn on_event(&self, event: FfiRepositoryEngineEvent);
}

/// 将 `FfiRepositoryEventSink` 适配为 `RepositoryEventSink`。
struct FfiRepositoryEventSinkAdapter {
    /// 宿主事件接收端。
    inner: Box<dyn FfiRepositoryEventSink>,
}

impl FfiRepositoryEventSinkAdapter {
    /// 包装事件接收端。
    fn into_sink(sink: Box<dyn FfiRepositoryEventSink>) -> RepositoryEventSink {
        let adapter = Self { inner: sink };
        Arc::new(move |event| {
            adapter.inner.on_event(event.into());
        })
    }
}

/// 仓库句柄打开、分离或关闭返回的生命周期结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHandleLifecycleOutcome {
    /// 递增后的会话代次。
    pub generation: u64,

    /// 本次清理取消的写队列项与下一步推进票据。
    pub write_outcome: FfiWriteQueueOutcome,

    /// 本次退役的补丁行选区模型 ID 列表。
    pub retired_diff_models: Vec<u64>,
}

impl
    From<(
        u64,
        spooky_core::engine::write_queue::WriteQueueOutcome,
        Vec<u64>,
    )> for FfiHandleLifecycleOutcome
{
    fn from(
        (generation, write_outcome, retired_diff_models): (
            u64,
            spooky_core::engine::write_queue::WriteQueueOutcome,
            Vec<u64>,
        ),
    ) -> Self {
        Self {
            generation,
            write_outcome: write_outcome.into(),
            retired_diff_models,
        }
    }
}

/// 单窗口仓库无头引擎句柄的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiRepositoryEngineHandle {
    /// 底层单窗口仓库引擎句柄。
    inner: Arc<RepositoryEngineHandle>,
}

impl FfiRepositoryEngineHandle {
    /// 包装已有仓库引擎句柄。
    pub(crate) fn from_inner(inner: Arc<RepositoryEngineHandle>) -> Arc<Self> {
        Arc::new(Self { inner })
    }

    /// 取出底层仓库引擎句柄共享引用。
    pub(crate) fn inner(&self) -> &Arc<RepositoryEngineHandle> {
        &self.inner
    }
}

#[uniffi::export]
impl FfiRepositoryEngineHandle {
    /// 返回句柄唯一标识（与写队列 `owner_id` 一致）。
    pub fn id(&self) -> String {
        self.inner.id().to_owned()
    }

    /// 返回当前打开的仓库位置（若有）。
    pub fn location(&self) -> Option<FfiEngineRepositoryLocation> {
        self.inner.location().map(Into::into)
    }

    /// 返回当前会话代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation()
    }

    /// 返回当前工作区快照修订号。
    pub fn working_copy_revision(&self) -> u64 {
        self.inner.working_copy_revision()
    }

    /// 返回当前远端连接状态。
    pub fn connection_state(&self) -> Option<FfiSshConnectionState> {
        self.inner.connection_state().map(Into::into)
    }

    /// 返回工作区乐观暂存状态机句柄。
    pub fn staging(&self) -> Arc<FfiWorkingCopyStagingEngine> {
        FfiWorkingCopyStagingEngine::from_inner(Arc::clone(&self.inner.staging))
    }

    /// 返回补丁块行选区存储句柄。
    pub fn diff_selections(&self) -> Arc<FfiDiffSelectionStore> {
        FfiDiffSelectionStore::from_inner(Arc::clone(&self.inner.diff_selections))
    }

    /// 返回当前打开仓库对应的跨关窗撤销栈引擎句柄（未打开仓库时为 `None`）。
    pub fn undo_history(&self) -> Option<Arc<FfiRepositoryUndoEngine>> {
        self.inner
            .undo_history()
            .map(FfiRepositoryUndoEngine::from_inner)
    }

    /// 仓库当前是否具备写入前提。
    pub fn can_write(&self) -> bool {
        self.inner.can_write()
    }

    /// 当前仓库写队列中是否存在用户发起的写操作。
    pub fn has_user_write(&self) -> bool {
        self.inner.has_user_write()
    }

    /// 是否有涉及工作区或索引的其它写操作正在执行。
    pub fn is_working_copy_locked(&self) -> bool {
        self.inner.is_working_copy_locked()
    }

    /// 当前是否允许发起修改工作区文件或索引的写操作。
    pub fn can_write_files(&self) -> bool {
        self.inner.can_write_files()
    }

    /// 当前是否允许点击文件列表的暂存勾选框。
    pub fn can_toggle_staging(&self) -> bool {
        self.inner.can_toggle_staging()
    }

    /// 注册仓库句柄增量事件订阅者，返回订阅句柄；已关闭时返回 `0`。
    pub fn subscribe_events(&self, sink: Box<dyn FfiRepositoryEventSink>) -> u64 {
        self.inner
            .subscribe(FfiRepositoryEventSinkAdapter::into_sink(sink))
    }

    /// 注销指定句柄对应的订阅回调。
    pub fn unsubscribe_events(&self, id: u64) {
        self.inner.unsubscribe(id);
    }

    /// 打开或切换当前窗口的仓库。
    pub fn open(&self, repository: FfiEngineRepositoryLocation) -> FfiHandleLifecycleOutcome {
        self.inner.open(repository.into()).into()
    }

    /// 记下一次新的工作区状态快照。
    pub fn record_working_copy_snapshot(&self, entry_count: u64) -> u64 {
        let count = usize::try_from(entry_count).unwrap_or(usize::MAX);
        self.inner.record_working_copy_snapshot(count)
    }

    /// 更新远端连接状态；若从 `Connected` 切换到断线状态则取消当前仓库未执行写队列条目。
    pub fn update_connection_state(
        &self,
        state: Option<FfiSshConnectionState>,
    ) -> Option<FfiWriteQueueOutcome> {
        self.inner
            .update_connection_state(state.map(Into::into))
            .map(Into::into)
    }

    /// 分离当前仓库并重置会话内部状态。
    pub fn detach_repository(&self) -> FfiHandleLifecycleOutcome {
        self.inner.detach_repository().into()
    }

    /// 显式关闭句柄（幂等）。
    pub fn close(&self) -> Option<FfiHandleLifecycleOutcome> {
        self.inner.close().map(Into::into)
    }

    /// 返回句柄是否已关闭。
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// 返回远端服务器是否具备可用的废纸篓程序。
    pub fn server_has_trash(&self) -> bool {
        self.inner.server_has_trash()
    }

    /// 返回当前待核对的中断写操作记录（若有）。
    pub fn interrupted_write(&self) -> Option<FfiInterruptedWriteRecord> {
        self.inner.interrupted_write().map(Into::into)
    }

    /// 返回最近一次重连核对记录（若有）。
    pub fn recovery(&self) -> Option<FfiRemoteRecoveryRecord> {
        self.inner.recovery().map(Into::into)
    }

    /// 返回当前是否正等待重连核对完成解锁写入。
    pub fn is_awaiting_recovery(&self) -> bool {
        self.inner.is_awaiting_recovery()
    }

    /// 登记写入中途因远端断线失败的记录，并启用重连核对解锁门槛。
    pub fn record_interrupted_write(&self, record: FfiInterruptedWriteRecord) {
        self.inner.record_interrupted_write(record.into());
    }

    /// 在重连成功后结算核对快照、更新服务器能力并解除 `awaiting_recovery` 锁定。
    pub fn complete_reconnection_recovery(
        &self,
        request_generation: u64,
        recovery: Option<FfiRemoteRecoveryRecord>,
        server_has_trash: bool,
    ) -> Option<FfiReconnectionRecoveryOutcome> {
        self.inner
            .complete_reconnection_recovery(
                request_generation,
                recovery.map(Into::into),
                server_has_trash,
            )
            .map(Into::into)
    }

    /// 返回 O(1) 预计算的工作区状态摘要。
    pub fn working_copy_summary(&self) -> FfiWorkingCopySummary {
        self.inner.working_copy_summary().into()
    }

    /// 返回当前托管的完整工作区状态快照（若有）。
    pub fn working_copy_status(&self) -> Option<FfiWorkingCopyStatus> {
        self.inner
            .working_copy_status()
            .map(|status| (*status).clone().into())
    }

    /// 返回最近一次刷新保留的原始 porcelain v2 输出字节（若有）。
    pub fn working_copy_porcelain(&self) -> Option<Vec<u8>> {
        self.inner
            .working_copy_porcelain()
            .map(|bytes| (*bytes).clone())
    }

    /// 返回当前工作区快照对应的规范暂存索引基准指纹（若有）。
    pub fn staged_index_baseline(&self) -> Option<String> {
        self.inner.staged_index_baseline()
    }

    /// 按索引按需读取单条工作区状态条目。
    pub fn working_copy_entry(&self, index: u64) -> Option<FfiStatusEntry> {
        let idx = usize::try_from(index).ok()?;
        self.inner.working_copy_entry(idx).map(Into::into)
    }

    /// 按偏移与上限分页切片读取工作区状态条目。
    pub fn working_copy_entries_slice(&self, offset: u64, limit: u64) -> Vec<FfiStatusEntry> {
        let Ok(offset_usize) = usize::try_from(offset) else {
            return Vec::new();
        };
        let limit_usize = usize::try_from(limit).unwrap_or(usize::MAX);

        self.inner
            .working_copy_entries_slice(offset_usize, limit_usize)
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回当前是否正在刷新工作区。
    pub fn is_refreshing(&self) -> bool {
        self.inner.is_refreshing()
    }

    /// 返回当前是否正在执行写操作。
    pub fn is_writing(&self) -> bool {
        self.inner.is_writing()
    }

    /// 当前仓库写队列是否完全空闲。
    pub fn is_write_queue_idle(&self) -> bool {
        self.inner.is_write_queue_idle()
    }

    /// 返回当前工作区整页进度状态（若有）。
    pub fn workspace_progress(&self) -> Option<FfiWorkspaceProgressState> {
        self.inner.workspace_progress().map(Into::into)
    }

    /// 返回单文件 Diff 与选中状态快照。
    pub fn diff_view_state(&self) -> FfiDiffViewState {
        self.inner.diff_view_state().into()
    }

    /// 返回当前远端自适应轮询状态的只读拷贝。
    pub fn polling_state(&self) -> FfiRemotePollingState {
        self.inner.polling_state().into()
    }

    /// 尝试发起一次工作区刷新。
    pub fn begin_refresh(&self, full: bool, loads_details: bool) -> FfiRefreshBeginOutcome {
        self.inner.begin_refresh(full, loads_details).into()
    }

    /// 直接经 Rust `GitRunner` 并发读取工作区状态与可选探测文件工作区哈希。
    #[allow(clippy::result_large_err)]
    pub async fn execute_refresh_git_read(
        &self,
        runner: Arc<FfiGitRunner>,
        probe: Option<FfiStatusEntry>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRefreshGitReadResult, FfiWorkingCopyServiceError> {
        let handle = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_probe: Option<StatusEntry> = probe.map(Into::into);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            handle
                .execute_refresh_git_read(&core_runner, core_probe.as_ref(), &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
        .unwrap_or_else(|error| {
            Err(
                WorkingCopyServiceError::Internal(format!("refresh git read task failed: {error}"))
                    .into(),
            )
        })
    }

    /// 在后台 Tokio 线程读取工作区状态与可选探测哈希，不修改句柄状态。
    #[allow(clippy::result_large_err)]
    pub async fn prepare_refresh_read(
        &self,
        request_generation: u64,
        refresh_id: u64,
        runner: Arc<FfiGitRunner>,
        probe_row_id: Option<FfiStatusRowId>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedRefreshRead>, FfiWorkingCopyServiceError> {
        let handle = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_probe: Option<StatusRowId> = probe_row_id.map(Into::into);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            handle
                .prepare_refresh_read(
                    request_generation,
                    refresh_id,
                    &core_runner,
                    core_probe.as_ref(),
                    &cancel,
                )
                .await
                .map(FfiPreparedRefreshRead::from_inner)
                .map_err(Into::into)
        })
        .await
        .unwrap_or_else(|error| {
            Err(WorkingCopyServiceError::Internal(format!(
                "prepare refresh read task failed: {error}"
            ))
            .into())
        })
    }

    /// 在调用方线程同步提交已准备好的刷新快照，按最新选区延续状态并广播更新事件。
    pub fn commit_prepared_refresh(
        &self,
        request_generation: u64,
        refresh_id: u64,
        prepared: Arc<FfiPreparedRefreshRead>,
        supplementary_row_ids: Vec<FfiStatusRowId>,
        include_porcelain_if_unchanged: bool,
    ) -> FfiRefreshExecutionOutcome {
        let core_supplementary: Vec<StatusRowId> =
            supplementary_row_ids.into_iter().map(Into::into).collect();

        self.inner
            .commit_prepared_refresh(
                request_generation,
                refresh_id,
                prepared.inner(),
                &core_supplementary,
                include_porcelain_if_unchanged,
            )
            .into()
    }

    /// 生产快路径：在单次 Tokio 任务内读取句柄缓存的探测条目、并发执行 `git status` 与工作区哈希探测，
    /// 直接在 Rust 内存内应用快照，仅在状态发生变化或首次加载时返回原始 porcelain 字节。
    #[allow(clippy::result_large_err, clippy::too_many_arguments)]
    pub async fn execute_and_apply_refresh(
        &self,
        request_generation: u64,
        refresh_id: u64,
        runner: Arc<FfiGitRunner>,
        probe_row_id: Option<FfiStatusRowId>,
        supplementary_row_ids: Vec<FfiStatusRowId>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRefreshExecutionOutcome, FfiWorkingCopyServiceError> {
        let handle = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_probe: Option<StatusRowId> = probe_row_id.map(Into::into);
        let core_supplementary: Vec<StatusRowId> =
            supplementary_row_ids.into_iter().map(Into::into).collect();
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            handle
                .execute_and_apply_refresh(
                    request_generation,
                    refresh_id,
                    &core_runner,
                    core_probe.as_ref(),
                    &core_supplementary,
                    &cancel,
                )
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
        .unwrap_or_else(|error| {
            Err(WorkingCopyServiceError::Internal(format!(
                "execute and apply refresh task failed: {error}"
            ))
            .into())
        })
    }

    /// 校验代次与刷新标识后原子替换工作区快照并延续文件选区。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_refresh_snapshot(
        &self,
        request_generation: u64,
        refresh_id: u64,
        status: FfiWorkingCopyStatus,
        raw_porcelain: Option<Vec<u8>>,
        supplementary_rows: Vec<FfiStatusEntry>,
        probed_entry: Option<FfiStatusEntry>,
        probed_hash: Option<String>,
    ) -> Option<FfiApplyRefreshOutcome> {
        let core_status = Arc::new(WorkingCopyStatus::from(status));
        let core_porcelain = raw_porcelain.map(Arc::new);
        let core_supplementary: Vec<StatusEntry> =
            supplementary_rows.into_iter().map(Into::into).collect();
        let core_probed: Option<StatusEntry> = probed_entry.map(Into::into);

        self.inner
            .apply_refresh_snapshot(
                request_generation,
                refresh_id,
                core_status,
                core_porcelain,
                &core_supplementary,
                core_probed.as_ref(),
                probed_hash.as_deref(),
            )
            .map(Into::into)
    }

    /// 原始 porcelain v2 快路径：直接在 Rust 内解析字节并应用刷新快照，
    /// 消除跨 FFI 逐项构造 `FfiStatusEntry` 的开销。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_refresh_porcelain(
        &self,
        request_generation: u64,
        refresh_id: u64,
        raw_porcelain: Vec<u8>,
        supplementary_row_ids: Vec<FfiStatusRowId>,
        probed_row_id: Option<FfiStatusRowId>,
        probed_hash: Option<String>,
    ) -> Option<FfiApplyRefreshOutcome> {
        let core_supplementary: Vec<StatusRowId> =
            supplementary_row_ids.into_iter().map(Into::into).collect();
        let core_probed: Option<StatusRowId> = probed_row_id.map(Into::into);

        self.inner
            .apply_refresh_porcelain(
                request_generation,
                refresh_id,
                raw_porcelain,
                &core_supplementary,
                core_probed.as_ref(),
                probed_hash.as_deref(),
            )
            .map(Into::into)
    }

    /// 刷新失败时保留旧快照并按代次撤回非等待中的暂存覆盖。
    pub fn fail_refresh(&self, request_generation: u64, refresh_id: u64) -> bool {
        self.inner.fail_refresh(request_generation, refresh_id)
    }

    /// 结束当前刷新并原子消费合并进来的 `full: true` 补刷请求。
    pub fn finish_refresh(
        &self,
        request_generation: u64,
        refresh_id: u64,
    ) -> FfiFinishRefreshOutcome {
        self.inner
            .finish_refresh(request_generation, refresh_id)
            .into()
    }

    /// 写入开始前使在途刷新与上下文读取失效。
    pub fn suspend_reads_for_writing(&self) {
        self.inner.suspend_reads_for_writing();
    }

    /// 进入写操作执行态并按需挂载整页进度。
    pub fn begin_writing(
        &self,
        request_generation: u64,
        progress: Option<FfiWorkspaceProgressDescriptor>,
    ) -> bool {
        self.inner
            .begin_writing(request_generation, progress.map(Into::into))
    }

    /// 在写操作执行期间切换或撤下整页进度。
    pub fn show_workspace_progress(
        &self,
        kind: Option<FfiWorkspaceProgressDescriptor>,
        request_generation: u64,
    ) -> bool {
        self.inner
            .show_workspace_progress(kind.map(Into::into), request_generation)
    }

    /// 更新当前整页进度的末端输出行。
    pub fn update_workspace_progress_detail(
        &self,
        detail: Option<String>,
        request_generation: u64,
    ) -> bool {
        self.inner
            .update_workspace_progress_detail(detail, request_generation)
    }

    /// 结束写操作执行态并清除工作区整页进度。
    pub fn end_writing(&self, request_generation: u64) -> bool {
        self.inner.end_writing(request_generation)
    }

    /// 手动切换选中的文件行，返回因此退役的行选区模型标识列表。
    pub fn select_entry(
        &self,
        selected_id: Option<FfiStatusRowId>,
        selected_ids: Vec<FfiStatusRowId>,
        selected_entry: Option<FfiStatusEntry>,
    ) -> Vec<u64> {
        let core_selected = selected_id.map(Into::into);
        let core_ids = selected_ids.into_iter().map(Into::into).collect();
        let core_entry: Option<StatusEntry> = selected_entry.map(Into::into);

        self.inner
            .select_entry(core_selected, core_ids, core_entry.as_ref())
    }

    /// 切换单文件 Diff 显示侧并同步隔离旧行选区，返回退役模型标识列表。
    pub fn set_diff_side(&self, side: FfiDiffSide) -> Vec<u64> {
        self.inner.set_diff_side(side.into())
    }

    /// 记录最近一次加载的 Diff 侧。
    pub fn set_loaded_diff_side(&self, side: Option<FfiDiffSide>) {
        self.inner.set_loaded_diff_side(side.map(Into::into));
    }

    /// 设置当前文件的大 Diff 放行开关。
    pub fn set_shows_large_diff(&self, show: bool) {
        self.inner.set_shows_large_diff(show);
    }

    /// 设置单文件 Diff 底栏“显示整个文件”开关。
    pub fn set_diff_shows_entire_file(&self, entire: bool) {
        self.inner.set_diff_shows_entire_file(entire);
    }

    /// 设置 Diff 加载中状态。
    pub fn set_is_loading_diff(&self, loading: bool) {
        self.inner.set_is_loading_diff(loading);
    }

    /// 更新当前已加载 Diff 对应的条目与工作区内容哈希基线。
    pub fn set_content_hash(&self, row_id: Option<FfiStatusRowId>, content_hash: Option<String>) {
        self.inner
            .set_content_hash(row_id.map(|id| (id.into(), content_hash)));
    }

    /// 警告阈值改变时清空行选区，同时保留大 Diff 放行开关，并返回退役模型标识列表。
    pub fn notify_diff_warning_threshold_changed(&self) -> Vec<u64> {
        self.inner.notify_diff_warning_threshold_changed()
    }

    /// 更新当前生效的主题与语法着色开关；主题变化且开启着色时重置行选区并返回退役模型列表。
    pub fn update_diff_appearance(
        &self,
        theme_id: String,
        colors_syntax: bool,
    ) -> FfiDiffAppearanceOutcome {
        self.inner
            .update_diff_appearance(theme_id, colors_syntax)
            .into()
    }

    /// 订阅远端后台轮询到期触发请求，返回订阅句柄。
    pub fn subscribe_poll_requests(&self, sink: Box<dyn FfiPollRefreshSink>) -> u64 {
        self.inner
            .subscribe_poll_requests(FfiPollRefreshSinkAdapter::into_sink(sink))
    }

    /// 注销远端后台轮询到期触发请求订阅。
    pub fn unsubscribe_poll_requests(&self, id: u64) {
        self.inner.unsubscribe_poll_requests(id);
    }

    /// 切换窗口前后台活跃度。
    pub fn set_active(&self, active: bool) -> FfiSetActiveOutcome {
        self.inner.set_active(active).into()
    }

    /// 使用默认系统单调时钟启动或重启远端后台轮询循环。
    pub fn start_remote_polling(&self) {
        self.inner
            .start_remote_polling(Arc::new(SystemPollClock::new()));
    }

    /// 停止当前远端后台轮询循环。
    pub fn stop_remote_polling(&self) {
        self.inner.stop_remote_polling();
    }

    /// 回告轮询刷新周期结果，记录耗时样本并释放下一拍等待。
    pub fn complete_poll_refresh(&self, epoch: u64, did_start_refresh: bool) {
        self.inner.complete_poll_refresh(epoch, did_start_refresh);
    }

    /// 返回提交区与进行中操作状态的只读快照。
    pub fn commit_state(&self) -> FfiSessionCommitSnapshot {
        self.inner.commit_state().into()
    }

    /// 返回仅含草稿与提交锁定标量的轻量只读快照。
    pub fn commit_draft_state(&self) -> FfiCommitDraftSnapshot {
        self.inner.commit_draft_state().into()
    }

    /// 返回当前提交尝试的自增标识。
    pub fn commit_attempt_id(&self) -> u64 {
        self.inner.commit_attempt_id()
    }

    /// 返回状态快照已消除冲突、但尚未被上下文读取消解的冲突路径列表。
    pub fn pending_resolved_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.inner.pending_resolved_paths().into_iter().collect();
        paths.sort();
        paths
    }

    /// 返回仓库生效的提交配置（若有）。
    pub fn commit_configuration(&self) -> Option<FfiCommitConfiguration> {
        self.inner.commit_configuration().map(Into::into)
    }

    /// 返回本机 `git-svn` 远端列表与待核对发布远端名。
    pub fn svn_remotes_state(&self) -> FfiSvnRemotesState {
        let (remotes, pending_svn_remote) = self.inner.svn_remotes_state();
        FfiSvnRemotesState {
            svn_remotes: remotes.into_iter().map(Into::into).collect(),
            pending_svn_remote,
        }
    }

    /// 更新提交标题与正文草稿。
    pub fn set_commit_message(&self, subject: String, body: String) {
        self.inner.set_commit_message(subject, body);
    }

    /// 从完整提交文本拆分并更新标题与正文草稿。
    pub fn set_commit_message_from_text(&self, message: String) {
        self.inner.set_commit_message_from_text(&message);
    }

    /// 从窗口视图缓存切回仓库时恢复提交草稿与修补模式状态。
    pub fn restore_commit_draft(
        &self,
        subject: String,
        body: String,
        amend: bool,
        original_draft: Option<FfiCommitDraft>,
    ) {
        self.inner
            .restore_commit_draft(subject, body, amend, original_draft.map(Into::into));
    }

    /// 设置本次提交是否跳过提交钩子。
    pub fn set_skip_hooks(&self, skip: bool) {
        self.inner.set_skip_hooks(skip);
    }

    /// 当前 HEAD 是否为可修补的提交。
    pub fn is_head_amendable(&self) -> bool {
        self.inner.is_head_amendable()
    }

    /// 提交区当前是否允许开启修补。
    pub fn can_amend(&self) -> bool {
        self.inner.can_amend()
    }

    /// 提交区当前是否允许发起提交。
    pub fn can_commit(&self) -> bool {
        self.inner.can_commit()
    }

    /// 排队的提交轮到执行时核对本次尝试标识、暂存索引基准、可选进行中操作上下文及当前工作区前置条件是否依然满足。
    #[expect(
        clippy::too_many_arguments,
        reason = "显式透传尝试标识、提交选项、暂存基准与进行中操作上下文"
    )]
    pub fn can_execute_queued_commit(
        &self,
        attempt_id: u64,
        subject: String,
        amend: bool,
        allow_empty: bool,
        expected_amend_head: Option<String>,
        expected_index_baseline: Option<String>,
        verify_operation: bool,
        expected_operation: Option<FfiRepositoryOperationState>,
        expected_theirs: Option<String>,
    ) -> bool {
        self.inner.can_execute_queued_commit(
            attempt_id,
            &subject,
            amend,
            allow_empty,
            expected_amend_head.as_deref(),
            expected_index_baseline.as_deref(),
            verify_operation,
            expected_operation.map(Into::into),
            expected_theirs.as_deref(),
        )
    }

    /// 切换修补模式。
    pub fn set_amend(&self, enabled: bool) -> bool {
        self.inner.set_amend(enabled)
    }

    /// 启动上下文读取前记录当前代次与待消解冲突路径快照。
    pub fn begin_context_read(&self) -> FfiContextReadTicket {
        let (generation, paths) = self.inner.begin_context_read();
        let mut pending_resolved_paths: Vec<String> = paths.into_iter().collect();
        pending_resolved_paths.sort();

        FfiContextReadTicket {
            generation,
            pending_resolved_paths,
        }
    }

    /// 应用读取到的进行中上下文。
    pub fn apply_context(
        &self,
        request_generation: u64,
        covered_resolved: Vec<String>,
        context: FfiWorkingCopyContext,
    ) -> bool {
        let covered: HashSet<String> = covered_resolved.into_iter().collect();
        self.inner
            .apply_context(request_generation, &covered, context.into())
    }

    /// 取出修补成功后需要恢复的普通草稿。
    pub fn amend_restoration_draft(&self) -> Option<FfiCommitDraft> {
        self.inner.amend_restoration_draft().map(Into::into)
    }

    /// 开始一次提交尝试，返回递增后的 `commit_attempt_id`。
    pub fn begin_committing(&self) -> u64 {
        self.inner.begin_committing()
    }

    /// 在匹配当前提交尝试时显示提交转圈进度。
    pub fn show_commit_progress(&self, attempt_id: u64) -> bool {
        self.inner.show_commit_progress(attempt_id)
    }

    /// 仅当 `attempt_id` 匹配当前提交尝试时结束提交中状态。
    pub fn end_committing_if_matches(&self, attempt_id: u64) -> bool {
        self.inner.end_committing_if_matches(attempt_id)
    }

    /// 结束当前提交中状态并隐藏转圈进度。
    pub fn end_committing(&self) {
        self.inner.end_committing();
    }

    /// 提交成功后立即停止转圈并进入延迟重置窗口。
    pub fn begin_successful_commit_reset(&self, restoring_draft: Option<FfiCommitDraft>) {
        self.inner
            .begin_successful_commit_reset(restoring_draft.map(Into::into));
    }

    /// 重置已提交信息并结束等待重置锁定。
    pub fn reset_committed_message(&self) {
        self.inner.reset_committed_message();
    }

    /// 若正处于提交成功后等待重置窗口，在捕获视图状态前立即完成重置。
    pub fn finalize_pending_commit_reset(&self) -> bool {
        self.inner.finalize_pending_commit_reset()
    }

    /// 按托管提交配置与注释设置生成提交信息处理计划。
    pub fn prepare_commit_message_plan(
        &self,
        message: Option<String>,
        warns_comments: bool,
        strips_comments: bool,
    ) -> FfiCommitMessagePlan {
        self.inner
            .prepare_commit_message_plan(message.as_deref(), warns_comments, strips_comments)
            .into()
    }

    /// 返回进行中操作里所有已解决的冲突文件路径列表。
    pub fn resolved_conflict_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.inner.resolved_conflict_paths().into_iter().collect();
        paths.sort();
        paths
    }

    /// 返回进行中操作里已解决且当前不再冲突的文件数量。
    pub fn resolved_conflict_count(&self) -> u64 {
        self.inner.resolved_conflict_count() as u64
    }

    /// 返回“只看冲突”过滤模式下的可见路径列表。
    pub fn conflict_paths(&self) -> Option<Vec<String>> {
        self.inner.conflict_paths().map(|set| {
            let mut paths: Vec<String> = set.into_iter().collect();
            paths.sort();
            paths
        })
    }

    /// 当前工作区是否干净（未读出快照时返回 `false`）。
    pub fn is_working_copy_clean(&self) -> bool {
        self.inner.is_working_copy_clean()
    }

    /// 当前操作提交或继续是否会创建空提交。
    pub fn commits_empty(&self) -> bool {
        self.inner.commits_empty()
    }

    /// 提交区主按钮是否继续当前序列。
    pub fn continues_sequence(&self) -> bool {
        self.inner.continues_sequence()
    }

    /// 工作区是否显示提交区。
    pub fn shows_commit_area(&self) -> bool {
        self.inner.shows_commit_area()
    }

    /// 横幅是否显示 Skip 按钮。
    pub fn offers_skip(&self) -> bool {
        self.inner.offers_skip()
    }

    /// 返回我方的结构化冲突来源标识。
    pub fn ours_label(&self, references: Vec<FfiRepositoryReference>) -> FfiConflictSideLabel {
        let core_refs: Vec<RepositoryReference> = references.into_iter().map(Into::into).collect();
        self.inner.ours_label(&core_refs).into()
    }

    /// 返回对方的结构化冲突来源标识。
    pub fn theirs_label(&self, references: Vec<FfiRepositoryReference>) -> FfiConflictSideLabel {
        let core_refs: Vec<RepositoryReference> = references.into_iter().map(Into::into).collect();
        self.inner.theirs_label(&core_refs).into()
    }

    /// 返回提交区展示的生效提交人。
    pub fn committer(&self) -> FfiCommitterIdentity {
        let (name, email) = self.inner.committer();
        FfiCommitterIdentity { name, email }
    }

    /// 判断给定完整引用是否为当前仓库中 `git-svn` 维护的跟踪引用。
    pub fn is_svn_tracking_reference(&self, reference: String) -> bool {
        self.inner.is_svn_tracking_reference(&reference)
    }

    /// 校验会话代次后写入生效提交配置。
    pub fn apply_commit_configuration(
        &self,
        request_generation: u64,
        config: FfiCommitConfiguration,
    ) -> bool {
        self.inner
            .apply_commit_configuration(request_generation, config.into())
    }

    /// 校验会话代次后写入本机 `git-svn` 远端配置与待核对发布远端。
    pub fn apply_svn_remotes(
        &self,
        request_generation: u64,
        remotes: Vec<FfiSvnRemote>,
        pending_remote: Option<String>,
    ) -> bool {
        let core_remotes: Vec<SvnRemote> = remotes.into_iter().map(Into::into).collect();
        self.inner
            .apply_svn_remotes(request_generation, core_remotes, pending_remote)
    }

    /// 异步读取仓库提交配置并按 `generation` 隔离写回句柄。
    pub async fn load_commit_configuration(
        &self,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> bool {
        let handle = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            handle
                .load_commit_configuration(&core_runner, &cancel)
                .await
        })
        .await
        .unwrap_or(false)
    }

    /// 异步读取本机 `git-svn` 远端配置与待核对发布标记并按 `generation` 隔离写回句柄。
    pub async fn load_svn_remotes(
        &self,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> bool {
        let handle = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(
            async move { handle.load_svn_remotes(&core_runner, &cancel).await },
        )
        .await
        .unwrap_or(false)
    }

    /// 校验会话代次后同步引用快照可用性摘要。
    pub fn sync_reference_summary(
        &self,
        request_generation: u64,
        remote_names: Vec<String>,
        remote_urls: Vec<String>,
        local_branch_ids: Vec<String>,
        remote_branch_ids: Vec<String>,
    ) -> bool {
        self.inner.sync_reference_summary(
            request_generation,
            remote_names,
            remote_urls,
            local_branch_ids.into_iter().collect(),
            remote_branch_ids.into_iter().collect(),
        )
    }

    /// 返回当前引用快照是否已加载完成。
    pub fn is_reference_snapshot_loaded(&self) -> bool {
        self.inner.is_reference_snapshot_loaded()
    }

    /// 返回当前引用可用性摘要拷贝。
    pub fn reference_summary(&self) -> FfiReferenceAvailabilitySummary {
        self.inner.reference_summary().into()
    }

    /// 当前仓库是否已加载引用快照且至少配置了一个远端。
    pub fn has_remotes(&self) -> bool {
        self.inner.has_remotes()
    }

    /// 当前没有远端时推送 HEAD 转为发布仓库入口；快照尚未读出时为 `false`。
    pub fn push_publishes_repository(&self) -> bool {
        self.inner.push_publishes_repository()
    }

    /// 当前分支是否已附着、已有提交且没有进行中的操作。
    pub fn has_current_branch(&self) -> bool {
        self.inner.has_current_branch()
    }

    /// 当前分支的完整引用名；分离或未出生时返回空字符串。
    pub fn current_branch_id(&self) -> String {
        self.inner.current_branch_id()
    }

    /// 新建 Pull Request / Merge Request 的可用性。
    pub fn can_create_pull_request(&self, remote_urls_override: Option<Vec<String>>) -> bool {
        self.inner
            .can_create_pull_request(remote_urls_override.as_deref())
    }

    /// 获取远端更新的可用性。
    pub fn can_fetch(&self) -> bool {
        self.inner.can_fetch()
    }

    /// 拉取到当前分支的可用性。
    pub fn can_pull(&self) -> bool {
        self.inner.can_pull()
    }

    /// 推送当前分支的可用性。
    pub fn can_push(&self) -> bool {
        self.inner.can_push()
    }

    /// 发布无远端仓库的可用性。
    pub fn can_publish_repository(&self, has_accounts_override: Option<bool>) -> bool {
        self.inner.can_publish_repository(has_accounts_override)
    }

    /// 工具栏 / 主菜单 / 右键推送 HEAD 的可用性。
    pub fn can_push_head(&self, has_accounts_override: Option<bool>) -> bool {
        self.inner.can_push_head(has_accounts_override)
    }

    /// 发布分支的可用性。
    pub fn can_publish(&self) -> bool {
        self.inner.can_publish()
    }

    /// 合并分支的可用性。
    pub fn can_merge(&self) -> bool {
        self.inner.can_merge()
    }

    /// Sync HEAD 对话框入口可用性。
    pub fn can_sync(&self) -> bool {
        self.inner.can_sync()
    }

    /// 变基当前分支的可用性。
    pub fn can_rebase(&self) -> bool {
        self.inner.can_rebase()
    }

    /// 将任意版本推送到远端引用的对话框入口可用性。
    pub fn can_push_revision(&self) -> bool {
        self.inner.can_push_revision()
    }

    /// 从当前 HEAD 新建分支的可用性。
    pub fn can_create_branch(&self) -> bool {
        self.inner.can_create_branch()
    }

    /// 从指定引用或提交新建分支的可用性。
    pub fn can_create_branch_from_reference(&self) -> bool {
        self.inner.can_create_branch_from_reference()
    }

    /// 检出指定分支引用的可用性。
    pub fn can_checkout_reference(&self, reference: FfiReferenceCandidate) -> bool {
        self.inner.can_checkout_reference(&reference.into())
    }

    /// 将指定分支合并到当前分支的可用性。
    pub fn can_merge_reference(&self, reference: FfiReferenceCandidate) -> bool {
        self.inner.can_merge_reference(&reference.into())
    }

    /// 从指定远端分支拉取到当前分支的可用性。
    pub fn can_pull_from_reference(&self, reference: FfiReferenceCandidate) -> bool {
        self.inner.can_pull_from_reference(&reference.into())
    }

    /// 推送或发布指定本地分支的可用性。
    pub fn can_push_reference(&self, reference: FfiReferenceCandidate) -> bool {
        self.inner.can_push_reference(&reference.into())
    }

    /// 安全强推指定本地分支的可用性。
    pub fn can_force_push_reference(&self, reference: FfiReferenceCandidate) -> bool {
        self.inner.can_force_push_reference(&reference.into())
    }

    /// 为指定远端分支新建跟踪分支的可用性。
    pub fn can_track_reference(&self, reference: FfiReferenceCandidate) -> bool {
        self.inner.can_track_reference(&reference.into())
    }

    /// 批量删除本地分支引用的可用性。
    pub fn can_delete_references(&self, references: Vec<FfiReferenceCandidate>) -> bool {
        let core_refs: Vec<ReferenceCandidate> = references.into_iter().map(Into::into).collect();
        self.inner.can_delete_references(&core_refs)
    }

    /// 所选条目中是否存在可暂存改动。
    pub fn can_stage_entries(&self, entries: Vec<FfiStatusEntry>) -> bool {
        let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
        self.inner.can_stage_entries(&core_entries)
    }

    /// 按 O(1) 选区标记判定是否允许暂存。
    pub fn can_stage_flags(&self, flags: FfiEntryAvailabilityFlags) -> bool {
        self.inner.can_stage_flags(flags.into())
    }

    /// 所选条目中是否存在可取消暂存改动。
    pub fn can_unstage_entries(&self, entries: Vec<FfiStatusEntry>) -> bool {
        let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
        self.inner.can_unstage_entries(&core_entries)
    }

    /// 按 O(1) 选区标记判定是否允许取消暂存。
    pub fn can_unstage_flags(&self, flags: FfiEntryAvailabilityFlags) -> bool {
        self.inner.can_unstage_flags(flags.into())
    }

    /// 所选条目中是否存在可丢弃改动。
    pub fn can_discard_entries(&self, entries: Vec<FfiStatusEntry>) -> bool {
        let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
        self.inner.can_discard_entries(&core_entries)
    }

    /// 按 O(1) 选区标记判定是否允许丢弃改动。
    pub fn can_discard_flags(&self, flags: FfiEntryAvailabilityFlags) -> bool {
        self.inner.can_discard_flags(flags.into())
    }

    /// 所选条目中是否存在冲突文件。
    pub fn can_resolve_entries(&self, entries: Vec<FfiStatusEntry>) -> bool {
        let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
        self.inner.can_resolve_entries(&core_entries)
    }

    /// 按 O(1) 选区标记判定是否允许冲突解决。
    pub fn can_resolve_flags(&self, flags: FfiEntryAvailabilityFlags) -> bool {
        self.inner.can_resolve_flags(flags.into())
    }

    /// 所选文件中是否存在可恢复到指定冲突版本的条目。
    pub fn can_restore_conflicts(
        &self,
        entries: Vec<FfiStatusEntry>,
        version: FfiConflictVersion,
    ) -> bool {
        let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
        self.inner
            .can_restore_conflicts(&core_entries, version.into())
    }

    /// 按 O(1) 标志判定是否允许恢复冲突文件至指定版本。
    pub fn can_restore_conflict_flags(
        &self,
        has_unmerged_or_resolved: bool,
        has_ours: bool,
        has_theirs: bool,
        has_base: bool,
        version: FfiConflictVersion,
    ) -> bool {
        self.inner.can_restore_conflict_flags(
            has_unmerged_or_resolved,
            has_ours,
            has_theirs,
            has_base,
            version.into(),
        )
    }

    /// 判断本机仓库当前是否可执行指定 `git-svn` 远端操作。
    pub fn can_use_svn(&self, operation: FfiSvnOperation, remote: String) -> bool {
        self.inner.can_use_svn(operation.into(), &remote)
    }

    /// 返回当前窗口绑定的历史与文件历史搜索补全缓存引擎句柄。
    pub fn suggestions(&self) -> Arc<FfiHistorySearchSuggestionsEngine> {
        FfiHistorySearchSuggestionsEngine::from_core(Arc::clone(&self.inner.suggestions))
    }

    /// 返回当前窗口绑定的提交签名校验状态机句柄。
    pub fn signatures(&self) -> Arc<FfiCommitSignatureEngine> {
        FfiCommitSignatureEngine::from_core(Arc::clone(&self.inner.signatures))
    }

    /// 返回当前窗口绑定的仓库历史列表与提交详情状态机句柄。
    pub fn history(&self) -> Arc<FfiHistoryStateEngine> {
        FfiHistoryStateEngine::from_core(Arc::clone(&self.inner.history))
    }

    /// 返回当前窗口绑定的双版本比较状态机句柄。
    pub fn comparison(&self) -> Arc<FfiRevisionComparisonEngine> {
        FfiRevisionComparisonEngine::from_core(Arc::clone(&self.inner.comparison))
    }

    /// 返回当前窗口绑定的文件历史无头状态机句柄。
    pub fn file_history(&self) -> Arc<FfiFileHistoryStateEngine> {
        FfiFileHistoryStateEngine::from_core(Arc::clone(&self.inner.file_history))
    }

    /// 返回当前窗口绑定的文件原文与 Blame 无头状态机句柄。
    pub fn file_content(&self) -> Arc<FfiFileContentStateEngine> {
        FfiFileContentStateEngine::from_core(Arc::clone(&self.inner.file_content))
    }

    /// 返回当前窗口绑定的储藏列表与详情无头状态机句柄。
    pub fn stashes(&self) -> Arc<FfiStashStateEngine> {
        FfiStashStateEngine::from_core(Arc::clone(&self.inner.stashes))
    }

    /// 返回当前窗口绑定的引用日志无头状态机句柄。
    pub fn reflog(&self) -> Arc<FfiReflogStateEngine> {
        FfiReflogStateEngine::from_core(Arc::clone(&self.inner.reflog))
    }

    /// 返回当前窗口绑定的子模块清单与概况无头状态机句柄。
    pub fn submodules(&self) -> Arc<FfiSubmoduleStateEngine> {
        FfiSubmoduleStateEngine::from_core(Arc::clone(&self.inner.submodules))
    }

    /// 返回当前窗口绑定的工作树清单无头状态机句柄。
    pub fn worktrees(&self) -> Arc<FfiWorktreeStateEngine> {
        FfiWorktreeStateEngine::from_core(Arc::clone(&self.inner.worktrees))
    }

    /// 返回当前窗口绑定的嵌套仓库清单无头状态机句柄。
    pub fn nested_repositories(&self) -> Arc<FfiNestedRepositoryStateEngine> {
        FfiNestedRepositoryStateEngine::from_core(Arc::clone(&self.inner.nested_repositories))
    }

    /// 返回当前窗口绑定的分支整理无头状态机句柄。
    pub fn branches_review(&self) -> Arc<FfiBranchesReviewStateEngine> {
        FfiBranchesReviewStateEngine::from_core(Arc::clone(&self.inner.branches_review))
    }

    /// 返回当前窗口绑定的 Pull Request / Merge Request 无头状态机句柄。
    pub fn pull_requests(&self) -> Arc<FfiPullRequestStateEngine> {
        FfiPullRequestStateEngine::from_inner(Arc::clone(&self.inner.pull_requests))
    }
}
