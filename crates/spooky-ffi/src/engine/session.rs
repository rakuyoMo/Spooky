//! 仓库会话连接恢复、刷新与轮询、三模式提交草稿及操作可用性的 UniFFI 值类型与辅助函数。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use spooky_core::engine::session_availability::{
    EntryAvailabilityFlags, ReferenceAvailabilitySummary, ReferenceCandidate,
};
use spooky_core::engine::session_commit::{
    CommitDraftSnapshot, CommitMessagePlan, SessionCommitSnapshot, format_commit_message,
    has_commit_comments, prepare_commit_message_plan_with_config, removing_commit_comments,
    split_commit_message,
};
use spooky_core::engine::session_connection::{
    InterruptedWriteRecord, ReconnectionRecoveryOutcome, RemoteRecoveryRecord,
};
use spooky_core::engine::session_refresh::{
    ApplyRefreshOutcome, DiffAppearanceOutcome, DiffViewState, FinishRefreshOutcome,
    PollRefreshRequested, PollRefreshSink, PreparedRefreshRead, RefreshBeginOutcome,
    RefreshExecutionOutcome, RefreshGitReadResult, RefreshTicket, RemotePollingState,
    SetActiveOutcome, WorkingCopySummary, WorkspaceProgressState, has_working_copy_diff,
    poll_interval, workspace_progress_for_sync_step,
};

use crate::ssh::FfiRemoteRecoverySnapshot;
use crate::svn::FfiSvnRemote;
use crate::sync::FfiSyncStep;
use crate::working_copy::{
    FfiBranchStatus, FfiCommitConfiguration, FfiDiffSide, FfiStatusEntry, FfiStatusParseError,
    FfiWorkingCopyContext, FfiWorkingCopyStatus,
};

use super::operation::{FfiOperationDescriptor, FfiWorkspaceProgressDescriptor};
use super::staging_diff::FfiStatusRowId;

/// 写入中途因远端断线而结果未知的写操作记录 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiInterruptedWriteRecord {
    /// 结构化操作描述符。
    pub operation: FfiOperationDescriptor,

    /// 写入前状态快照中的分支与 HEAD。
    pub branch: Option<FfiBranchStatus>,

    /// 中断发生时的 Unix 时间戳（秒）。
    pub interrupted_at_unix_secs: f64,

    /// 写入前快照中的远端跟踪引用映射。
    pub remote_references: HashMap<String, String>,
}

impl From<InterruptedWriteRecord> for FfiInterruptedWriteRecord {
    fn from(value: InterruptedWriteRecord) -> Self {
        Self {
            operation: value.operation.into(),
            branch: value.branch.map(Into::into),
            interrupted_at_unix_secs: value.interrupted_at_unix_secs,
            remote_references: value.remote_references,
        }
    }
}

impl From<FfiInterruptedWriteRecord> for InterruptedWriteRecord {
    fn from(value: FfiInterruptedWriteRecord) -> Self {
        Self {
            operation: value.operation.into(),
            branch: value.branch.map(Into::into),
            interrupted_at_unix_secs: value.interrupted_at_unix_secs,
            remote_references: value.remote_references,
        }
    }
}

/// 远端重连后采集到的仓库恢复快照记录 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiRemoteRecoveryRecord {
    /// 解析后的工作区状态快照。
    pub status: FfiWorkingCopyStatus,

    /// `.git/index.lock` 是否存在。
    pub index_locked: bool,

    /// 仓库是否正处于合并状态。
    pub merging: bool,

    /// 仓库是否正处于变基状态。
    pub rebasing: bool,

    /// 核对完成时的 Unix 时间戳（秒）。
    pub checked_at_unix_secs: f64,

    /// 远端跟踪引用映射。
    pub remote_references: HashMap<String, String>,
}

impl From<RemoteRecoveryRecord> for FfiRemoteRecoveryRecord {
    fn from(value: RemoteRecoveryRecord) -> Self {
        Self {
            status: (*value.status).clone().into(),
            index_locked: value.index_locked,
            merging: value.merging,
            rebasing: value.rebasing,
            checked_at_unix_secs: value.checked_at_unix_secs,
            remote_references: value.remote_references,
        }
    }
}

impl From<FfiRemoteRecoveryRecord> for RemoteRecoveryRecord {
    fn from(value: FfiRemoteRecoveryRecord) -> Self {
        Self {
            status: Arc::new(value.status.into()),
            index_locked: value.index_locked,
            merging: value.merging,
            rebasing: value.rebasing,
            checked_at_unix_secs: value.checked_at_unix_secs,
            remote_references: value.remote_references,
        }
    }
}

/// 从 SSH 原始恢复快照解析并构造 `FfiRemoteRecoveryRecord`。
#[uniffi::export]
pub fn ffi_remote_recovery_record_from_snapshot(
    snapshot: FfiRemoteRecoverySnapshot,
) -> Result<FfiRemoteRecoveryRecord, FfiStatusParseError> {
    let core_snapshot = snapshot.into();
    RemoteRecoveryRecord::from_snapshot(&core_snapshot)
        .map(Into::into)
        .map_err(Into::into)
}

/// 重连核对完成后的结算结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiReconnectionRecoveryOutcome {
    /// 此前登记并被消费的中断写操作。
    pub interrupted_write: Option<FfiInterruptedWriteRecord>,

    /// 晚于中断时刻的有效核对记录。
    pub verified_recovery: Option<FfiRemoteRecoveryRecord>,

    /// 本次重连写入的最新恢复快照。
    pub recovery: Option<FfiRemoteRecoveryRecord>,

    /// 远端服务器是否具备可用废纸篓程序。
    pub server_has_trash: bool,
}

impl From<ReconnectionRecoveryOutcome> for FfiReconnectionRecoveryOutcome {
    fn from(value: ReconnectionRecoveryOutcome) -> Self {
        Self {
            interrupted_write: value.interrupted_write.map(Into::into),
            verified_recovery: value.verified_recovery.map(Into::into),
            recovery: value.recovery.map(Into::into),
            server_has_trash: value.server_has_trash,
        }
    }
}

/// 工作区状态 O(1) 预计算摘要 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorkingCopySummary {
    /// 当前分支信息。
    pub branch: FfiBranchStatus,

    /// 状态条目总数。
    pub entry_count: u64,

    /// 未解决冲突条目总数。
    pub conflict_count: u64,

    /// 是否存在任意已暂存改动。
    pub has_staged_changes: bool,

    /// 是否存在任意未暂存改动（含未跟踪与冲突）。
    pub has_unstaged_changes: bool,

    /// 工作区是否干净。
    pub is_clean: bool,

    /// 当前仍处于冲突状态的文件路径列表。
    pub conflicted_paths: Vec<String>,
}

impl From<WorkingCopySummary> for FfiWorkingCopySummary {
    fn from(value: WorkingCopySummary) -> Self {
        let mut conflicted_paths: Vec<String> = value.conflicted_paths.into_iter().collect();
        conflicted_paths.sort();

        Self {
            branch: value.branch.into(),
            entry_count: value.entry_count as u64,
            conflict_count: value.conflict_count as u64,
            has_staged_changes: value.has_staged_changes,
            has_unstaged_changes: value.has_unstaged_changes,
            is_clean: value.is_clean,
            conflicted_paths,
        }
    }
}

/// 成功发起一次刷新后发放的票据 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRefreshTicket {
    /// 发起刷新时的会话代次。
    pub generation: u64,

    /// 单调递增刷新标识。
    pub refresh_id: u64,

    /// 实际是否按完整刷新执行。
    pub effective_full: bool,

    /// 本次刷新是否记入 Activity。
    pub records_activity: bool,

    /// 轮询轻量刷新时顺带探查的工作区条目。
    pub probe_entry: Option<FfiStatusEntry>,
}

impl From<RefreshTicket> for FfiRefreshTicket {
    fn from(value: RefreshTicket) -> Self {
        Self {
            generation: value.generation,
            refresh_id: value.refresh_id,
            effective_full: value.effective_full,
            records_activity: value.records_activity,
            probe_entry: value.probe_entry.map(Into::into),
        }
    }
}

/// 发起刷新时的裁决结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
#[allow(clippy::large_enum_variant)]
pub enum FfiRefreshBeginOutcome {
    /// 无打开仓库、已关闭或正在写入，拒绝发起。
    Blocked,

    /// 已合并到当前进行中的刷新。
    Coalesced {
        /// 合并后是否待补做完整刷新。
        pending_full_refresh: bool,
    },

    /// 已分配独立票据并开始刷新。
    Started {
        /// 刷新票据。
        ticket: FfiRefreshTicket,
    },
}

impl From<RefreshBeginOutcome> for FfiRefreshBeginOutcome {
    fn from(value: RefreshBeginOutcome) -> Self {
        match value {
            RefreshBeginOutcome::Blocked => Self::Blocked,
            RefreshBeginOutcome::Coalesced {
                pending_full_refresh,
            } => Self::Coalesced {
                pending_full_refresh,
            },
            RefreshBeginOutcome::Started(ticket) => Self::Started {
                ticket: ticket.into(),
            },
        }
    }
}

/// 单次刷新收尾结果 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiFinishRefreshOutcome {
    /// 代次或标识已失效，忽略收尾。
    Ignored,

    /// 本次刷新正常结束。
    Finished {
        /// 是否需立即补做一次完整刷新。
        should_run_full_refresh: bool,
    },
}

impl From<FinishRefreshOutcome> for FfiFinishRefreshOutcome {
    fn from(value: FinishRefreshOutcome) -> Self {
        match value {
            FinishRefreshOutcome::Ignored => Self::Ignored,
            FinishRefreshOutcome::Finished {
                should_run_full_refresh,
            } => Self::Finished {
                should_run_full_refresh,
            },
        }
    }
}

/// 直接经 Rust `GitRunner` 并发读取刷新快照的结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRefreshGitReadResult {
    /// 解析后的工作区状态快照。
    pub status: FfiWorkingCopyStatus,

    /// 原始 porcelain v2 输出字节。
    pub raw_porcelain: Vec<u8>,

    /// 可选探测条目的工作区对象哈希。
    pub probed_hash: Option<String>,

    /// 与上一份缓存快照相比工作区状态是否未发生变化。
    pub status_unchanged_from_previous: bool,
}

impl From<RefreshGitReadResult> for FfiRefreshGitReadResult {
    fn from(value: RefreshGitReadResult) -> Self {
        Self {
            status: (*value.status).clone().into(),
            raw_porcelain: (*value.raw_porcelain).clone(),
            probed_hash: value.probed_hash,
            status_unchanged_from_previous: value.status_unchanged_from_previous,
        }
    }
}

/// 后台完成 Git 状态读取但尚未提交至句柄的不透明刷新准备对象。
#[derive(uniffi::Object)]
pub struct FfiPreparedRefreshRead {
    /// 底层刷新准备快照。
    inner: PreparedRefreshRead,
}

impl FfiPreparedRefreshRead {
    /// 从核心刷新准备快照包装生成 FFI 对象。
    pub(crate) fn from_inner(inner: PreparedRefreshRead) -> Arc<Self> {
        Arc::new(Self { inner })
    }

    /// 取出底层刷新准备快照引用。
    pub(crate) fn inner(&self) -> &PreparedRefreshRead {
        &self.inner
    }
}

#[uniffi::export]
impl FfiPreparedRefreshRead {
    /// 返回本次读取到的工作区状态条目总数。
    pub fn entry_count(&self) -> u64 {
        self.inner.entry_count() as u64
    }
}

/// 生产刷新快路径单步执行与快照应用的结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRefreshExecutionOutcome {
    /// 读到的工作区状态条目总数。
    pub entry_count: u64,

    /// 成功应用刷新快照后的状态变动摘要；失效时为 `None`。
    pub applied: Option<FfiApplyRefreshOutcome>,

    /// 仅当状态相对上一份快照发生变化或首次加载时携带原始 porcelain v2 字节。
    pub changed_raw_porcelain: Option<Vec<u8>>,
}

impl From<RefreshExecutionOutcome> for FfiRefreshExecutionOutcome {
    fn from(value: RefreshExecutionOutcome) -> Self {
        Self {
            entry_count: value.entry_count as u64,
            applied: value.applied.map(Into::into),
            changed_raw_porcelain: value.changed_raw_porcelain,
        }
    }
}

/// 成功应用刷新快照后的状态变动摘要 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiApplyRefreshOutcome {
    /// 递增后的工作区快照修订号。
    pub revision: u64,

    /// 状态或分支是否发生实质变化。
    pub status_changed: bool,

    /// 探测条目的工作区内容哈希是否变化。
    pub content_changed: bool,

    /// 保留或迁移后的当前选中行标识。
    pub selected_id: Option<FfiStatusRowId>,

    /// 保留或迁移后的当前多选行标识列表。
    pub selected_ids: Vec<FfiStatusRowId>,

    /// `selected_id` 是否发生变化。
    pub selection_changed: bool,

    /// 生效的 Diff 显示侧。
    pub diff_side: FfiDiffSide,

    /// 本次快照切换同步退役的行选区模型标识列表。
    pub retired_diff_models: Vec<u64>,
}

impl From<ApplyRefreshOutcome> for FfiApplyRefreshOutcome {
    fn from(value: ApplyRefreshOutcome) -> Self {
        Self {
            revision: value.revision,
            status_changed: value.status_changed,
            content_changed: value.content_changed,
            selected_id: value.selected_id.map(Into::into),
            selected_ids: value.selected_ids.into_iter().map(Into::into).collect(),
            selection_changed: value.selection_changed,
            diff_side: value.diff_side.into(),
            retired_diff_models: value.retired_diff_models,
        }
    }
}

/// 更新 Diff 外观后的 FFI 结果摘要。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffAppearanceOutcome {
    /// 是否需要重置行选区。
    pub should_reset: bool,

    /// 本次重置同步退役的行选区模型标识列表。
    pub retired_diff_models: Vec<u64>,
}

impl From<DiffAppearanceOutcome> for FfiDiffAppearanceOutcome {
    fn from(value: DiffAppearanceOutcome) -> Self {
        Self {
            should_reset: value.should_reset,
            retired_diff_models: value.retired_diff_models,
        }
    }
}

/// 前后台活跃度切换结果 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiSetActiveOutcome {
    /// 远端仓库前后台切换时是否需重启后台轮询。
    pub restart_polling: bool,

    /// 从后台切回前台时是否触发一次完整刷新。
    pub trigger_full_refresh: bool,
}

impl From<SetActiveOutcome> for FfiSetActiveOutcome {
    fn from(value: SetActiveOutcome) -> Self {
        Self {
            restart_polling: value.restart_polling,
            trigger_full_refresh: value.trigger_full_refresh,
        }
    }
}

/// 远端后台轮询到期刷新请求事件 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiPollRefreshRequested {
    /// 发起请求时的会话代次。
    pub generation: u64,

    /// 所属轮询周期代数。
    pub epoch: u64,
}

impl From<PollRefreshRequested> for FfiPollRefreshRequested {
    fn from(value: PollRefreshRequested) -> Self {
        Self {
            generation: value.generation,
            epoch: value.epoch,
        }
    }
}

/// 远端轮询到期请求宿主回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiPollRefreshSink: Send + Sync {
    /// 收到一条到期轮询请求。
    fn on_poll_requested(&self, request: FfiPollRefreshRequested);
}

/// 将 `FfiPollRefreshSink` 适配为 `PollRefreshSink`。
pub(crate) struct FfiPollRefreshSinkAdapter {
    /// 宿主回调实现。
    inner: Box<dyn FfiPollRefreshSink>,
}

impl FfiPollRefreshSinkAdapter {
    /// 包装为共享轮询请求回调。
    pub(crate) fn into_sink(sink: Box<dyn FfiPollRefreshSink>) -> PollRefreshSink {
        let adapter = Self { inner: sink };
        Arc::new(move |request| {
            adapter.inner.on_poll_requested(request.into());
        })
    }
}

/// 占用工作区整页进度状态 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorkspaceProgressState {
    /// 结构化整页进度种类。
    pub kind: FfiWorkspaceProgressDescriptor,

    /// 流式输出末端实时进度说明。
    pub detail: Option<String>,
}

impl From<WorkspaceProgressState> for FfiWorkspaceProgressState {
    fn from(value: WorkspaceProgressState) -> Self {
        Self {
            kind: value.kind.into(),
            detail: value.detail,
        }
    }
}

/// 已加载 Diff 对应的条目与工作区内容哈希基线 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffContentHash {
    /// 文件行稳定标识。
    pub row_id: FfiStatusRowId,

    /// 工作区对象哈希。
    pub content_hash: Option<String>,
}

/// 已观察到的 Diff 外观主题与着色开关快照 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffAppearance {
    /// 生效的主题标识。
    pub theme_id: String,

    /// 是否开启语法着色。
    pub colors_syntax: bool,
}

/// 单文件工作区 Diff 与选中状态快照 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffViewState {
    /// 当前选中文件行标识。
    pub selected_id: Option<FfiStatusRowId>,

    /// 当前多选文件行标识列表。
    pub selected_ids: Vec<FfiStatusRowId>,

    /// 当前显示的 Diff 侧。
    pub diff_side: FfiDiffSide,

    /// 最近一次开始或完成加载的 Diff 侧。
    pub loaded_diff_side: Option<FfiDiffSide>,

    /// 大 Diff 放行开关。
    pub shows_large_diff: bool,

    /// 单文件 Diff 底栏“显示整个文件”开关。
    pub diff_shows_entire_file: bool,

    /// 是否正在加载单文件 Diff。
    pub is_loading_diff: bool,

    /// 最近一次加载 Diff 对应的内容哈希基线。
    pub content_hash: Option<FfiDiffContentHash>,

    /// 已观察到的有效主题与着色开关。
    pub diff_appearance: Option<FfiDiffAppearance>,
}

impl From<DiffViewState> for FfiDiffViewState {
    fn from(value: DiffViewState) -> Self {
        Self {
            selected_id: value.selected_id.map(Into::into),
            selected_ids: value.selected_ids.into_iter().map(Into::into).collect(),
            diff_side: value.diff_side.into(),
            loaded_diff_side: value.loaded_diff_side.map(Into::into),
            shows_large_diff: value.shows_large_diff,
            diff_shows_entire_file: value.diff_shows_entire_file,
            is_loading_diff: value.is_loading_diff,
            content_hash: value
                .content_hash
                .map(|(row_id, content_hash)| FfiDiffContentHash {
                    row_id: row_id.into(),
                    content_hash,
                }),
            diff_appearance: value.diff_appearance.map(|(theme_id, colors_syntax)| {
                FfiDiffAppearance {
                    theme_id,
                    colors_syntax,
                }
            }),
        }
    }
}

/// 远端自适应轮询调度只读快照 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiRemotePollingState {
    /// 窗口当前是否位于前台活跃状态。
    pub is_active: bool,

    /// 当前轮询代数。
    pub epoch: u64,

    /// 最近读取耗时样本（秒）。
    pub recent_read_secs: Vec<f64>,

    /// 当前基础轮询间隔（秒）。
    pub base_interval_secs: f64,

    /// 当前生效轮询间隔（秒）。
    pub current_interval_secs: f64,
}

impl From<RemotePollingState> for FfiRemotePollingState {
    fn from(value: RemotePollingState) -> Self {
        Self {
            is_active: value.is_active,
            epoch: value.epoch,
            recent_read_secs: value
                .recent_reads
                .iter()
                .map(Duration::as_secs_f64)
                .collect(),
            base_interval_secs: value.base_interval().as_secs_f64(),
            current_interval_secs: value.current_interval().as_secs_f64(),
        }
    }
}

/// 提交标题与正文草稿键值对 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitDraft {
    /// 标题草稿。
    pub subject: String,

    /// 正文草稿。
    pub body: String,
}

impl From<(String, String)> for FfiCommitDraft {
    fn from((subject, body): (String, String)) -> Self {
        Self { subject, body }
    }
}

impl From<FfiCommitDraft> for (String, String) {
    fn from(value: FfiCommitDraft) -> Self {
        (value.subject, value.body)
    }
}

/// 按注释配置整理提交信息后的处理计划 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiCommitMessagePlan {
    /// 无需询问，直接采用最终文本。
    Ready {
        /// 整理后的完整提交信息。
        text: String,
    },

    /// 存在注释行且需要用户选择保留或删除。
    NeedsPrompt {
        /// 剥离注释行后的正文。
        stripped: String,

        /// 原始带注释提交文本。
        original: String,

        /// 剥离注释后是否为空。
        stripped_is_empty: bool,
    },
}

impl From<CommitMessagePlan> for FfiCommitMessagePlan {
    fn from(value: CommitMessagePlan) -> Self {
        match value {
            CommitMessagePlan::Ready(text) => Self::Ready { text },
            CommitMessagePlan::NeedsPrompt {
                stripped,
                original,
                stripped_is_empty,
            } => Self::NeedsPrompt {
                stripped,
                original,
                stripped_is_empty,
            },
        }
    }
}

/// 提交草稿与提交锁定标量轻量只读快照 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitDraftSnapshot {
    /// 当前标题草稿。
    pub commit_subject: String,

    /// 当前正文草稿。
    pub commit_body: String,

    /// 是否处于修补（Amend）模式。
    pub amend: bool,

    /// 进入修补前保存的普通草稿。
    pub original_draft: Option<FfiCommitDraft>,

    /// 本次提交是否跳过提交钩子。
    pub skip_hooks: bool,

    /// 是否正在提交中。
    pub is_committing: bool,

    /// 是否显示提交转圈进度。
    pub shows_commit_progress: bool,
}

impl From<CommitDraftSnapshot> for FfiCommitDraftSnapshot {
    fn from(value: CommitDraftSnapshot) -> Self {
        Self {
            commit_subject: value.commit_subject,
            commit_body: value.commit_body,
            amend: value.amend,
            original_draft: value.original_draft.map(Into::into),
            skip_hooks: value.skip_hooks,
            is_committing: value.is_committing,
            shows_commit_progress: value.shows_commit_progress,
        }
    }
}

/// 本机 `git-svn` 远端列表与待核对发布远端名 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSvnRemotesState {
    /// 本机 `git-svn` 远端列表。
    pub svn_remotes: Vec<FfiSvnRemote>,

    /// 待核对的 `git-svn` 发布远端名。
    pub pending_svn_remote: Option<String>,
}

/// 提交区与进行中操作状态只读快照 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSessionCommitSnapshot {
    /// 当前标题草稿。
    pub commit_subject: String,

    /// 当前正文草稿。
    pub commit_body: String,

    /// 是否处于修补（Amend）模式。
    pub amend: bool,

    /// 进入修补前保存的普通草稿。
    pub original_draft: Option<FfiCommitDraft>,

    /// 本次提交是否跳过提交钩子。
    pub skip_hooks: bool,

    /// 是否正在提交中。
    pub is_committing: bool,

    /// 是否显示提交转圈进度。
    pub shows_commit_progress: bool,

    /// 当前提交尝试递增标识。
    pub commit_attempt_id: u64,

    /// 是否处于提交成功后的等待重置窗口。
    pub is_awaiting_commit_reset: bool,

    /// 当前工作区进行中操作与最近提交上下文。
    pub context: Option<FfiWorkingCopyContext>,

    /// 已解决但尚未被上下文读取消解的冲突路径列表。
    pub pending_resolved_paths: Vec<String>,

    /// 仓库生效的提交配置。
    pub commit_configuration: Option<FfiCommitConfiguration>,

    /// 本机 `git-svn` 远端列表。
    pub svn_remotes: Vec<FfiSvnRemote>,

    /// 待核对的 `git-svn` 发布远端名。
    pub pending_svn_remote: Option<String>,
}

impl From<SessionCommitSnapshot> for FfiSessionCommitSnapshot {
    fn from(value: SessionCommitSnapshot) -> Self {
        let mut pending_resolved_paths: Vec<String> =
            value.pending_resolved_paths.into_iter().collect();
        pending_resolved_paths.sort();

        Self {
            commit_subject: value.commit_subject,
            commit_body: value.commit_body,
            amend: value.amend,
            original_draft: value.original_draft.map(Into::into),
            skip_hooks: value.skip_hooks,
            is_committing: value.is_committing,
            shows_commit_progress: value.shows_commit_progress,
            commit_attempt_id: value.commit_attempt_id,
            is_awaiting_commit_reset: value.is_awaiting_commit_reset,
            context: value.context.map(Into::into),
            pending_resolved_paths,
            commit_configuration: value.commit_configuration.map(Into::into),
            svn_remotes: value.svn_remotes.into_iter().map(Into::into).collect(),
            pending_svn_remote: value.pending_svn_remote,
        }
    }
}

/// 启动上下文读取前记录的代次与待消解冲突路径票据 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiContextReadTicket {
    /// 发起上下文读取时的会话代次。
    pub generation: u64,

    /// 当时尚未被上下文覆盖的已解决冲突路径快照。
    pub pending_resolved_paths: Vec<String>,
}

/// 提交区展示的生效提交人身份 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitterIdentity {
    /// 生效提交人名称。
    pub name: String,

    /// 生效提交人邮箱。
    pub email: String,
}

/// 引用可用性摘要 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiReferenceAvailabilitySummary {
    /// 引用快照是否已读出。
    pub is_loaded: bool,

    /// 已配置的远端名称列表。
    pub remote_names: Vec<String>,

    /// 已配置的远端 URL 列表。
    pub remote_urls: Vec<String>,

    /// 本地分支完整引用名列表。
    pub local_branch_ids: Vec<String>,

    /// 非符号远端跟踪分支完整引用名列表。
    pub remote_branch_ids: Vec<String>,
}

impl From<ReferenceAvailabilitySummary> for FfiReferenceAvailabilitySummary {
    fn from(value: ReferenceAvailabilitySummary) -> Self {
        let mut local_branch_ids: Vec<String> = value.local_branch_ids.into_iter().collect();
        local_branch_ids.sort();

        let mut remote_branch_ids: Vec<String> = value.remote_branch_ids.into_iter().collect();
        remote_branch_ids.sort();

        Self {
            is_loaded: value.is_loaded,
            remote_names: value.remote_names,
            remote_urls: value.remote_urls,
            local_branch_ids,
            remote_branch_ids,
        }
    }
}

/// 引用级可用性判定候选信息 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiReferenceCandidate {
    /// 完整引用名。
    pub id: String,

    /// 是否为本地分支。
    pub is_local: bool,

    /// 是否为远端跟踪分支。
    pub is_remote: bool,

    /// 配置的上游完整引用名。
    pub upstream: Option<String>,
}

impl From<FfiReferenceCandidate> for ReferenceCandidate {
    fn from(value: FfiReferenceCandidate) -> Self {
        Self {
            id: value.id,
            is_local: value.is_local,
            is_remote: value.is_remote,
            upstream: value.upstream,
        }
    }
}

impl From<ReferenceCandidate> for FfiReferenceCandidate {
    fn from(value: ReferenceCandidate) -> Self {
        Self {
            id: value.id,
            is_local: value.is_local,
            is_remote: value.is_remote,
            upstream: value.upstream,
        }
    }
}

/// 工作区文件选区 O(1) 布尔摘要标记 FFI 表示。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Record)]
pub struct FfiEntryAvailabilityFlags {
    /// 是否存在未暂存改动。
    pub has_unstaged: bool,

    /// 是否存在已暂存改动。
    pub has_staged: bool,

    /// 是否存在可丢弃文件。
    pub has_discardable: bool,

    /// 是否存在冲突文件。
    pub has_conflicted: bool,
}

impl From<EntryAvailabilityFlags> for FfiEntryAvailabilityFlags {
    fn from(value: EntryAvailabilityFlags) -> Self {
        Self {
            has_unstaged: value.has_unstaged,
            has_staged: value.has_staged,
            has_discardable: value.has_discardable,
            has_conflicted: value.has_conflicted,
        }
    }
}

impl From<FfiEntryAvailabilityFlags> for EntryAvailabilityFlags {
    fn from(value: FfiEntryAvailabilityFlags) -> Self {
        Self {
            has_unstaged: value.has_unstaged,
            has_staged: value.has_staged,
            has_discardable: value.has_discardable,
            has_conflicted: value.has_conflicted,
        }
    }
}

/// 判断状态条目是否拥有单文件工作区 Diff 视图。
#[uniffi::export]
pub fn ffi_has_working_copy_diff(entry: FfiStatusEntry) -> bool {
    has_working_copy_diff(&entry.into())
}

/// 计算自适应远端轮询下一次等待间隔（秒）。
#[uniffi::export]
pub fn ffi_poll_interval_secs(base_secs: f64, recent_read_secs: Vec<f64>) -> f64 {
    let base = Duration::from_secs_f64(base_secs.max(0.0));
    let reads: Vec<Duration> = recent_read_secs
        .into_iter()
        .map(|secs| Duration::from_secs_f64(secs.max(0.0)))
        .collect();

    poll_interval(base, &reads).as_secs_f64()
}

/// 以精确整数纳秒计算自适应远端轮询下一次等待间隔，避免浮点转换精度漂移。
#[uniffi::export]
pub fn ffi_poll_interval_nanos(base_nanos: u64, recent_read_nanos: Vec<u64>) -> u64 {
    let base = Duration::from_nanos(base_nanos);
    let reads: Vec<Duration> = recent_read_nanos
        .into_iter()
        .map(Duration::from_nanos)
        .collect();

    u64::try_from(poll_interval(base, &reads).as_nanos()).unwrap_or(u64::MAX)
}

/// 从同步步骤推导工作区整页进度描述符。
#[uniffi::export]
pub fn ffi_workspace_progress_for_sync_step(
    step: FfiSyncStep,
) -> Option<FfiWorkspaceProgressDescriptor> {
    workspace_progress_for_sync_step(step.into()).map(Into::into)
}

/// 将完整提交信息按首个换行符拆分为 `(subject, body)`。
#[uniffi::export]
pub fn ffi_split_commit_message(message: String) -> FfiCommitDraft {
    split_commit_message(&message).into()
}

/// 将标题与正文拼接为 Git 接受的 NFC 规范化提交信息。
#[uniffi::export]
pub fn ffi_format_commit_message(subject: String, body: String) -> String {
    format_commit_message(&subject, &body)
}

/// 判断提交信息中是否存在以 `prefix` 开头的注释行。
#[uniffi::export]
pub fn ffi_has_commit_comments(message: String, prefix: Option<String>) -> bool {
    has_commit_comments(&message, prefix.as_deref())
}

/// 移除所有以 `prefix` 开头的注释行。
#[uniffi::export]
pub fn ffi_removing_commit_comments(message: String, prefix: Option<String>) -> String {
    removing_commit_comments(&message, prefix.as_deref())
}

/// 按给定提交配置与注释偏好生成提交信息处理计划。
#[uniffi::export]
pub fn ffi_prepare_commit_message_plan_with_config(
    message: String,
    commit_configuration: Option<FfiCommitConfiguration>,
    warns_comments: bool,
    strips_comments: bool,
) -> FfiCommitMessagePlan {
    let core_config = commit_configuration.map(Into::into);
    prepare_commit_message_plan_with_config(
        &message,
        core_config.as_ref(),
        warns_comments,
        strips_comments,
    )
    .into()
}

/// 从状态条目列表汇总 O(1) 选区可用性标记。
#[uniffi::export]
pub fn ffi_entry_availability_flags_from_entries(
    entries: Vec<FfiStatusEntry>,
) -> FfiEntryAvailabilityFlags {
    let core_entries: Vec<_> = entries.into_iter().map(Into::into).collect();
    EntryAvailabilityFlags::from_entries(&core_entries).into()
}
