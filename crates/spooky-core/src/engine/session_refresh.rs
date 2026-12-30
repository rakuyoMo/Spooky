//! 工作区快照句柄、代次刷新隔离、自适应远端轮询、`workspaceProgress` 与单文件 Diff 状态。

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{oneshot, watch};

use crate::git::GitRunner;
use crate::runtime::CancelToken;
use crate::ssh::SshConnectionState;
use crate::sync::SyncStep;
use crate::working_copy::{
    BranchStatus, DiffSide, StatusEntry, StatusEntryKind, WorkingCopyServiceError,
    WorkingCopyStatus, compute_staged_index_baseline, has_staged_changes, has_unstaged_changes,
    parse_status, worktree_hash,
};

use super::operation::WorkspaceProgressDescriptor;
use super::repository_handle::{RepositoryEngineEvent, RepositoryEngineHandle};
use super::staging::StatusRowId;

/// 前台活跃窗口的远端状态基础轮询间隔（2 秒）。
pub const FOREGROUND_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// 后台非活跃窗口的远端状态基础轮询间隔（10 秒）。
pub const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// 轮询间隔自适应退避参考的最近读取样本窗口大小。
pub const POLL_READ_WINDOW: usize = 3;

/// 慢服务器自适应退避倍数（最短读取耗时 × 5）。
pub const SLOW_SERVER_MULTIPLIER: u32 = 5;

/// 按轻量行标识构造仅用于可见集与选区判定的最小 `StatusEntry`。
fn status_entry_from_row_id(row_id: &StatusRowId) -> StatusEntry {
    StatusEntry {
        kind: row_id.kind,
        path: row_id.path.clone(),
        original_path: None,
        staged: None,
        unstaged: None,
        conflict: None,
    }
}

/// 判断状态条目是否拥有工作区 Diff 视图（仅已跟踪与未跟踪条目支持单文件 Diff）。
pub fn has_working_copy_diff(entry: &StatusEntry) -> bool {
    matches!(
        entry.kind,
        StatusEntryKind::Tracked | StatusEntryKind::Untracked
    )
}

/// 根据最近轮询读取耗时计算下一次轮询间隔：
/// 未记满 3 次样本时直接返回 `base`；记满 3 次后返回 `max(base, min(recent_reads) * 5)`。
pub fn poll_interval(base: Duration, recent_reads: &[Duration]) -> Duration {
    if recent_reads.len() < POLL_READ_WINDOW {
        return base;
    }

    let Some(&shortest) = recent_reads.iter().min() else {
        return base;
    };

    base.max(shortest.saturating_mul(SLOW_SERVER_MULTIPLIER))
}

/// 从 `SyncStep` 推导工作区整页进度描述符：仅 `SyncStep::Pull` 显示整页进度，`Fetch` 与 `Push` 返回 `None`。
pub fn workspace_progress_for_sync_step(step: SyncStep) -> Option<WorkspaceProgressDescriptor> {
    match step {
        SyncStep::Pull => Some(WorkspaceProgressDescriptor::SyncPull),
        SyncStep::Fetch | SyncStep::Push => None,
    }
}

/// 工作区状态 O(1) 预计算摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingCopySummary {
    /// 当前分支信息。
    pub branch: BranchStatus,

    /// 状态条目总数。
    pub entry_count: usize,

    /// 未解决冲突条目总数。
    pub conflict_count: usize,

    /// 是否存在任意已暂存改动。
    pub has_staged_changes: bool,

    /// 是否存在任意未暂存改动（含未跟踪与冲突）。
    pub has_unstaged_changes: bool,

    /// 工作区是否干净（不含 `Tracked` / `Conflicted` / `Untracked` 条目；未读出快照时为 `false`）。
    pub is_clean: bool,

    /// 当前仍处于冲突状态的文件路径集合。
    pub conflicted_paths: HashSet<String>,
}

impl Default for WorkingCopySummary {
    /// 未读出快照时默认不视为空工作区（`is_clean = false`）。
    fn default() -> Self {
        Self {
            branch: BranchStatus::default(),
            entry_count: 0,
            conflict_count: 0,
            has_staged_changes: false,
            has_unstaged_changes: false,
            is_clean: false,
            conflicted_paths: HashSet::new(),
        }
    }
}

impl WorkingCopySummary {
    /// 从完整工作区状态快照单次线性扫描构建摘要。
    pub fn from_status(status: &WorkingCopyStatus) -> Self {
        let mut conflict_count = 0usize;
        let mut staged = false;
        let mut unstaged = false;
        let mut has_dirty = false;
        let mut conflicted_paths = HashSet::new();

        for entry in &status.entries {
            match entry.kind {
                StatusEntryKind::Tracked | StatusEntryKind::Untracked => {
                    has_dirty = true;
                }

                StatusEntryKind::Conflicted => {
                    has_dirty = true;
                    conflict_count += 1;
                    conflicted_paths.insert(entry.path.clone());
                }

                StatusEntryKind::Ignored | StatusEntryKind::Unchanged => {}
            }

            if has_staged_changes(entry) {
                staged = true;
            }

            if has_unstaged_changes(entry) {
                unstaged = true;
            }
        }

        Self {
            branch: status.branch.clone(),
            entry_count: status.entries.len(),
            conflict_count,
            has_staged_changes: staged,
            has_unstaged_changes: unstaged,
            is_clean: !has_dirty,
            conflicted_paths,
        }
    }
}

/// 成功发起一次刷新后发放的代次与请求票据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshTicket {
    /// 发起本次刷新时的会话代次。
    pub generation: u64,

    /// 单调递增的刷新请求标识。
    pub refresh_id: u64,

    /// 实际是否按完整刷新执行（本机仓库恒为 `true`）。
    pub effective_full: bool,

    /// 本次刷新是否应记入 Activity（仅显式 `full: true` 时为 `true`）。
    pub records_activity: bool,

    /// 轮询轻量刷新时顺带并发探查工作区哈希的当前选中条目。
    pub probe_entry: Option<StatusEntry>,
}

/// 发起刷新时的裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum RefreshBeginOutcome {
    /// 无打开仓库、句柄已关闭或正在执行写操作，拒绝发起。
    Blocked,

    /// 当前已有刷新在进行中，本次请求已合并。
    Coalesced {
        /// 合并后待补做的完整刷新标记。
        pending_full_refresh: bool,
    },

    /// 已分配独立刷新票据并进入刷新中状态。
    Started(RefreshTicket),
}

/// 单次刷新收尾结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishRefreshOutcome {
    /// 会话代次或活跃刷新标识已失效，忽略本次收尾。
    Ignored,

    /// 本次刷新已正常结束。
    Finished {
        /// 刷新期间是否曾合并进 `full: true` 请求，需立即补做一次完整刷新。
        should_run_full_refresh: bool,
    },
}

/// 直接经 Rust `GitRunner` 并发读取状态与可选探测哈希的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshGitReadResult {
    /// 解析后的工作区状态快照。
    pub status: Arc<WorkingCopyStatus>,

    /// `git status --porcelain=v2 -z --branch --untracked-files=normal` 原始输出字节。
    pub raw_porcelain: Arc<Vec<u8>>,

    /// 若本次附带探测条目且哈希读取成功，返回其工作区对象哈希。
    pub probed_hash: Option<String>,

    /// 与句柄上一份缓存快照相比，工作区状态是否完全未发生变化。
    pub status_unchanged_from_previous: bool,
}

/// 在后台完成 Git 状态与探测哈希读取及解析、待主线程原子提交的刷新准备快照。
#[derive(Debug, Clone)]
pub struct PreparedRefreshRead {
    /// 解析后的工作区状态快照。
    pub status: Arc<WorkingCopyStatus>,

    /// 原始 `git status --porcelain=v2 -z` 输出字节。
    pub raw_porcelain: Arc<Vec<u8>>,

    /// 本次顺带探测哈希的目标条目（若有）。
    pub probed_entry: Option<StatusEntry>,

    /// 探测到的工作区文件对象哈希（若有）。
    pub probed_hash: Option<String>,
}

impl PreparedRefreshRead {
    /// 返回本次读取到的工作区状态条目总数。
    pub fn entry_count(&self) -> usize {
        self.status.entries.len()
    }
}

/// 生产刷新快路径单步执行与快照应用结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshExecutionOutcome {
    /// 读到的工作区状态条目总数。
    pub entry_count: usize,

    /// 校验代次与刷新标识后成功应用的快照结果；失效时为 `None`。
    pub applied: Option<ApplyRefreshOutcome>,

    /// 仅当状态相对上一份快照发生变化或首次加载时携带原始 porcelain v2 字节；未变化时为 `None`。
    pub changed_raw_porcelain: Option<Vec<u8>>,
}

/// 成功应用刷新快照后的状态变动摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyRefreshOutcome {
    /// 递增后的工作区快照修订号。
    pub revision: u64,

    /// 与上一份快照相比，状态或分支是否发生实质变化。
    pub status_changed: bool,

    /// 探测条目的工作区文件内容哈希是否相对已加载 Diff 发生变化。
    pub content_changed: bool,

    /// 保留或迁移后的当前选中行标识。
    pub selected_id: Option<StatusRowId>,

    /// 保留或迁移后的当前多选行标识列表。
    pub selected_ids: Vec<StatusRowId>,

    /// `selected_id` 是否在本次刷新后发生了变化。
    pub selection_changed: bool,

    /// 生效的 Diff 显示侧。
    pub diff_side: DiffSide,

    /// 本次快照切换后在 Rust 引擎内同步退役的行选区模型标识列表。
    pub retired_diff_models: Vec<u64>,
}

/// 更新 Diff 外观后的结果摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffAppearanceOutcome {
    /// 生效主题与语法着色状态变化是否要求重置行选区。
    pub should_reset: bool,

    /// 重置时在 Rust 引擎内同步退役的行选区模型标识列表。
    pub retired_diff_models: Vec<u64>,
}

/// 前后台活跃度切换结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetActiveOutcome {
    /// 远端仓库前后台切换时是否需重启后台轮询任务。
    pub restart_polling: bool,

    /// 仅从后台切回前台且有打开仓库时触发一次完整刷新。
    pub trigger_full_refresh: bool,
}

/// 远端后台轮询到期时发出的刷新请求事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollRefreshRequested {
    /// 发起请求时的会话代次。
    pub generation: u64,

    /// 所属轮询周期代数。
    pub epoch: u64,
}

/// 远端轮询到期请求订阅回调类型。
pub type PollRefreshSink = Arc<dyn Fn(PollRefreshRequested) + Send + Sync>;

/// 远端自适应轮询状态机。
#[derive(Debug, Clone)]
pub struct RemotePollingState {
    /// 窗口当前是否位于前台活跃状态（默认 `true`）。
    pub is_active: bool,

    /// 当前轮询代数，前后台切换或重启轮询时递增。
    pub epoch: u64,

    /// 最近至多 3 次实际刷新读取耗时。
    pub recent_reads: VecDeque<Duration>,

    /// 当前在途轮询周期 `(epoch, started_ns)`。
    pub in_flight: Option<(u64, u64)>,
}

impl Default for RemotePollingState {
    fn default() -> Self {
        Self {
            is_active: true,
            epoch: 0,
            recent_reads: VecDeque::with_capacity(POLL_READ_WINDOW),
            in_flight: None,
        }
    }
}

impl RemotePollingState {
    /// 重置轮询代数与读取样本窗口，保留当前窗口活跃标志。
    pub fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.recent_reads.clear();
        self.in_flight = None;
    }

    /// 返回当前前后台对应的基础轮询间隔。
    pub fn base_interval(&self) -> Duration {
        if self.is_active {
            FOREGROUND_POLL_INTERVAL
        } else {
            BACKGROUND_POLL_INTERVAL
        }
    }

    /// 根据当前基础间隔与最近读取样本计算下一拍轮询间隔。
    pub fn current_interval(&self) -> Duration {
        let reads: Vec<Duration> = self.recent_reads.iter().copied().collect();
        poll_interval(self.base_interval(), &reads)
    }

    /// 切换窗口前后台活跃度；远端仓库前后台切换递增代数并清空读取耗时样本。
    pub fn set_active(
        &mut self,
        active: bool,
        has_location: bool,
        is_remote: bool,
    ) -> SetActiveOutcome {
        let was_active = self.is_active;
        self.is_active = active;

        let trigger_full_refresh = active && !was_active && has_location;
        let restart_polling = has_location && is_remote;

        if restart_polling {
            self.reset();
        }

        SetActiveOutcome {
            restart_polling,
            trigger_full_refresh,
        }
    }

    /// 轮询定时器到期判定：仅远端、已连接且开启自动重载时记下在途周期并返回 `Some(epoch)`。
    pub fn on_poll_due(
        &mut self,
        now_ns: u64,
        is_remote: bool,
        is_connected: bool,
        auto_reload_enabled: bool,
    ) -> Option<u64> {
        if !is_remote || !is_connected || !auto_reload_enabled {
            return None;
        }

        self.in_flight = Some((self.epoch, now_ns));
        Some(self.epoch)
    }

    /// 结束当前在途轮询周期：仅当 `epoch` 匹配且实际发起了新刷新时，才将耗时记入样本窗口。
    pub fn finish_poll_cycle(&mut self, epoch: u64, did_start_refresh: bool, finished_ns: u64) {
        let Some((started_epoch, started_ns)) = self.in_flight else {
            return;
        };

        if epoch != self.epoch || started_epoch != epoch {
            return;
        }

        self.in_flight = None;

        if !did_start_refresh {
            return;
        }

        let elapsed = Duration::from_nanos(finished_ns.saturating_sub(started_ns));
        self.recent_reads.push_back(elapsed);

        while self.recent_reads.len() > POLL_READ_WINDOW {
            self.recent_reads.pop_front();
        }
    }
}

/// 远端后台轮询的可控单调时钟抽象：生产环境使用 Tokio 真实时钟，单测使用确定性虚拟时钟。
pub trait PollClock: Send + Sync {
    /// 返回当前单调时钟时刻（纳秒）。
    fn now_ns(&self) -> u64;

    /// 异步等待至 `deadline_ns`；若等待期间 `cancel` 被触发则提前返回 `false`。
    fn sleep_until<'a>(
        &'a self,
        deadline_ns: u64,
        cancel: &'a CancelToken,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
}

/// 基于 `tokio::time::Instant` 与 `tokio::time::sleep_until` 的生产默认轮询时钟。
#[derive(Debug, Clone)]
pub struct SystemPollClock {
    /// 时钟实例化时的单调基准时刻。
    origin: tokio::time::Instant,
}

impl Default for SystemPollClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemPollClock {
    /// 创建生产系统单调时钟。
    pub fn new() -> Self {
        Self {
            origin: tokio::time::Instant::now(),
        }
    }
}

impl PollClock for SystemPollClock {
    fn now_ns(&self) -> u64 {
        self.origin.elapsed().as_nanos().min(u64::MAX as u128) as u64
    }

    fn sleep_until<'a>(
        &'a self,
        deadline_ns: u64,
        cancel: &'a CancelToken,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        let target = self.origin + Duration::from_nanos(deadline_ns);

        Box::pin(async move {
            tokio::select! {
                _ = tokio::time::sleep_until(target) => true,
                _ = cancel.cancelled() => false,
            }
        })
    }
}

/// 受控虚拟时钟内部状态。
#[derive(Default)]
struct ManualPollClockState {
    /// 当前虚拟时间（纳秒）。
    now_ns: u64,

    /// 已挂起的到期唤醒队列 `(deadline_ns, sender, cancel_token)`。
    waiters: Vec<(u64, oneshot::Sender<()>, CancelToken)>,
}

/// 零墙钟等待的确定性虚拟时钟，供异步轮询循环单测精确推进时间。
pub struct ManualPollClock {
    /// 受互斥锁保护的虚拟时间与挂起等待者列表。
    state: Mutex<ManualPollClockState>,

    /// 每次新增等待者时递增，消除挂起等待与唤醒间的竞态。
    waiter_watch: watch::Sender<u64>,
}

impl Default for ManualPollClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ManualPollClock {
    /// 创建初始时刻为 `0` 的虚拟轮询时钟。
    pub fn new() -> Self {
        let (waiter_watch, _) = watch::channel(0u64);

        Self {
            state: Mutex::new(ManualPollClockState::default()),
            waiter_watch,
        }
    }

    /// 返回当前最早挂起的下一拍到期时刻（纳秒），自动忽略已取消的等待者。
    pub fn next_deadline_ns(&self) -> Option<u64> {
        let mut guard = self.state.lock().expect("manual poll clock lock poisoned");
        guard
            .waiters
            .retain(|(_, tx, token)| !tx.is_closed() && !token.is_cancelled());
        guard.waiters.iter().map(|(deadline, _, _)| *deadline).min()
    }

    /// 返回当前正在等待到期的有效挂起睡眠数量。
    pub fn waiter_count(&self) -> usize {
        let mut guard = self.state.lock().expect("manual poll clock lock poisoned");
        guard
            .waiters
            .retain(|(_, tx, token)| !tx.is_closed() && !token.is_cancelled());
        guard.waiters.len()
    }

    /// 将虚拟时间向前推进 `duration`，并唤醒所有到期不晚于新时刻的等待者。
    pub fn advance_by(&self, duration: Duration) {
        let delta_ns = duration.as_nanos().min(u64::MAX as u128) as u64;
        let target = self.now_ns().saturating_add(delta_ns);
        self.advance_to(target);
    }

    /// 将虚拟时间单调推进至 `target_ns`，并唤醒所有到期不晚于 `target_ns` 的等待者。
    pub fn advance_to(&self, target_ns: u64) {
        let ready = {
            let mut guard = self.state.lock().expect("manual poll clock lock poisoned");

            if target_ns > guard.now_ns {
                guard.now_ns = target_ns;
            }

            let current = guard.now_ns;
            let mut ready = Vec::new();
            let mut remaining = Vec::new();

            for (deadline, tx, token) in guard.waiters.drain(..) {
                if tx.is_closed() || token.is_cancelled() {
                    continue;
                }

                if deadline <= current {
                    ready.push(tx);
                } else {
                    remaining.push((deadline, tx, token));
                }
            }

            guard.waiters = remaining;
            ready
        };

        for tx in ready {
            let _ = tx.send(());
        }
    }

    /// 异步等待直到轮询循环在虚拟时钟上挂起至少一个未到期睡眠。
    pub async fn wait_for_waiter(&self) {
        let mut rx = self.waiter_watch.subscribe();

        loop {
            if self.waiter_count() > 0 {
                return;
            }

            if rx.changed().await.is_err() {
                return;
            }
        }
    }
}

impl PollClock for ManualPollClock {
    fn now_ns(&self) -> u64 {
        self.state
            .lock()
            .expect("manual poll clock lock poisoned")
            .now_ns
    }

    fn sleep_until<'a>(
        &'a self,
        deadline_ns: u64,
        cancel: &'a CancelToken,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        let rx = {
            let mut guard = self.state.lock().expect("manual poll clock lock poisoned");

            if cancel.is_cancelled() {
                return Box::pin(async { false });
            }

            if guard.now_ns >= deadline_ns {
                return Box::pin(async move { !cancel.is_cancelled() });
            }

            let (tx, rx) = oneshot::channel();
            guard.waiters.push((deadline_ns, tx, cancel.clone()));
            self.waiter_watch.send_modify(|seq| {
                *seq = seq.wrapping_add(1);
            });
            rx
        };

        Box::pin(async move {
            tokio::select! {
                res = rx => res.is_ok(),
                _ = cancel.cancelled() => false,
            }
        })
    }
}

/// 占用工作区时的整页进度状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceProgressState {
    /// 结构化整页进度种类。
    pub kind: WorkspaceProgressDescriptor,

    /// Git 流式输出的最后一行实时进度说明。
    pub detail: Option<String>,
}

/// 单文件工作区 Diff 与选中状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffViewState {
    /// 当前选中的文件行标识。
    pub selected_id: Option<StatusRowId>,

    /// 当前多选的文件行标识列表。
    pub selected_ids: Vec<StatusRowId>,

    /// 当前显示的工作区 / 暂存区 Diff 侧。
    pub diff_side: DiffSide,

    /// 最近一次开始或完成加载的 Diff 侧。
    pub loaded_diff_side: Option<DiffSide>,

    /// 大 Diff 放行开关（切换 `selected_id` 时重置为 `false`，改警告阈值时保留）。
    pub shows_large_diff: bool,

    /// 单文件 Diff 底栏“显示整个文件”开关。
    pub diff_shows_entire_file: bool,

    /// 是否正在加载单文件 Diff。
    pub is_loading_diff: bool,

    /// 最近一次加载 Diff 对应的选中条目与工作区内容哈希。
    pub content_hash: Option<(StatusRowId, Option<String>)>,

    /// 已观察到的有效主题标识与语法着色开关，用于仅在主题变化且开启着色时重置行选区。
    pub diff_appearance: Option<(String, bool)>,
}

impl Default for DiffViewState {
    fn default() -> Self {
        Self {
            selected_id: None,
            selected_ids: Vec::new(),
            diff_side: DiffSide::Unstaged,
            loaded_diff_side: None,
            shows_large_diff: false,
            diff_shows_entire_file: false,
            is_loading_diff: false,
            content_hash: None,
            diff_appearance: None,
        }
    }
}

/// 工作区刷新、快照托管、远端轮询与单文件 Diff 内部状态（由 `RepositoryEngineHandle` 互斥锁保护）。
pub(crate) struct SessionRefreshState {
    /// 工作区快照修订号。
    pub working_copy_revision: u64,

    /// 最近一次成功读到的工作区状态快照。
    pub working_copy_status: Option<Arc<WorkingCopyStatus>>,

    /// 最近一次成功读到的原始 porcelain v2 字节。
    pub working_copy_porcelain: Option<Arc<Vec<u8>>>,

    /// 最近一次刷新快照对应的规范暂存索引基准指纹（由原始 porcelain v2 计算）。
    pub staged_index_baseline: Option<String>,

    /// O(1) 预计算工作区摘要。
    pub working_copy_summary: WorkingCopySummary,

    /// 当前是否有刷新请求在途。
    pub is_refreshing: bool,

    /// 刷新进行中合并到的 `full: true` 补刷请求。
    pub pending_full_refresh: bool,

    /// 当前在途刷新的请求 ID。
    pub active_refresh_id: Option<u64>,

    /// 自增刷新 ID 计数器。
    pub next_refresh_id: u64,

    /// 当前是否有写操作正在执行。
    pub is_writing: bool,

    /// 当前占用工作区的整页进度。
    pub workspace_progress: Option<WorkspaceProgressState>,

    /// 单文件 Diff 与文件列表选区状态。
    pub diff: DiffViewState,

    /// 远端自适应轮询调度状态。
    pub polling: RemotePollingState,

    /// 当前后台轮询循环的取消令牌。
    pub polling_cancel: Option<CancelToken>,

    /// 最近一次启动后台轮询所使用的可控时钟。
    pub polling_clock: Option<Arc<dyn PollClock>>,

    /// 等待 `complete_poll_refresh` 结算的当前轮询周期通知句柄。
    pub pending_poll_waiter: Option<(u64, oneshot::Sender<()>)>,
}

impl Default for SessionRefreshState {
    fn default() -> Self {
        Self {
            working_copy_revision: 0,
            working_copy_status: None,
            working_copy_porcelain: None,
            staged_index_baseline: None,
            working_copy_summary: WorkingCopySummary::default(),
            is_refreshing: false,
            pending_full_refresh: false,
            active_refresh_id: None,
            next_refresh_id: 1,
            is_writing: false,
            workspace_progress: None,
            diff: DiffViewState::default(),
            polling: RemotePollingState::default(),
            polling_cancel: None,
            polling_clock: None,
            pending_poll_waiter: None,
        }
    }
}

impl SessionRefreshState {
    /// 使在途刷新与后台轮询失效并重置仓库相关快照与选区。
    pub fn reset(&mut self) {
        self.working_copy_revision = 0;
        self.working_copy_status = None;
        self.working_copy_porcelain = None;
        self.staged_index_baseline = None;
        self.working_copy_summary = WorkingCopySummary::default();
        self.is_refreshing = false;
        self.pending_full_refresh = false;
        self.active_refresh_id = None;
        self.is_writing = false;
        self.workspace_progress = None;
        self.diff = DiffViewState::default();
        self.stop_polling_locked();
        self.polling.reset();
    }

    /// 在写入开始前使在途刷新请求失效，避免旧读取在写入完成后覆盖新状态。
    pub fn suspend_reads_for_writing(&mut self) {
        self.active_refresh_id = None;
        self.is_refreshing = false;
        self.pending_full_refresh = false;
    }

    /// 取消当前后台轮询任务并唤醒在途等待者。
    pub fn stop_polling_locked(&mut self) {
        if let Some(cancel) = self.polling_cancel.take() {
            cancel.cancel();
        }

        if let Some((_, tx)) = self.pending_poll_waiter.take() {
            let _ = tx.send(());
        }
    }

    /// 在当前缓存快照中查找指定稳定标识对应的条目引用。
    fn find_entry(&self, row_id: &StatusRowId) -> Option<&StatusEntry> {
        self.working_copy_status
            .as_ref()?
            .entries
            .iter()
            .find(|e| e.kind == row_id.kind && e.path == row_id.path)
    }
}

impl RepositoryEngineHandle {
    /// 返回 O(1) 预计算的工作区状态摘要。
    pub fn working_copy_summary(&self) -> WorkingCopySummary {
        self.with_state(|guard| guard.refresh.working_copy_summary.clone())
    }

    /// 返回当前托管的完整工作区状态快照（若有）。
    pub fn working_copy_status(&self) -> Option<Arc<WorkingCopyStatus>> {
        self.with_state(|guard| guard.refresh.working_copy_status.clone())
    }

    /// 返回最近一次刷新保留的原始 porcelain v2 输出字节（若有）。
    pub fn working_copy_porcelain(&self) -> Option<Arc<Vec<u8>>> {
        self.with_state(|guard| guard.refresh.working_copy_porcelain.clone())
    }

    /// 返回当前工作区快照对应的规范暂存索引基准指纹（若有）。
    pub fn staged_index_baseline(&self) -> Option<String> {
        self.with_state(|guard| guard.refresh.staged_index_baseline.clone())
    }

    /// 按索引按需读取单条工作区状态条目，避免全量跨 FFI 拷贝。
    pub fn working_copy_entry(&self, index: usize) -> Option<StatusEntry> {
        self.with_state(|guard| {
            guard
                .refresh
                .working_copy_status
                .as_ref()
                .and_then(|status| status.entries.get(index).cloned())
        })
    }

    /// 按偏移与上限分页切片读取工作区状态条目。
    pub fn working_copy_entries_slice(&self, offset: usize, limit: usize) -> Vec<StatusEntry> {
        if limit == 0 {
            return Vec::new();
        }

        self.with_state(|guard| {
            let Some(status) = &guard.refresh.working_copy_status else {
                return Vec::new();
            };

            if offset >= status.entries.len() {
                return Vec::new();
            }

            let end = offset.saturating_add(limit).min(status.entries.len());
            status.entries[offset..end].to_vec()
        })
    }

    /// 返回当前是否正在刷新工作区。
    pub fn is_refreshing(&self) -> bool {
        self.with_state(|guard| guard.refresh.is_refreshing)
    }

    /// 返回当前是否正在执行写操作。
    pub fn is_writing(&self) -> bool {
        self.with_state(|guard| guard.refresh.is_writing)
    }

    /// 返回当前工作区整页进度状态（若有）。
    pub fn workspace_progress(&self) -> Option<WorkspaceProgressState> {
        self.with_state(|guard| guard.refresh.workspace_progress.clone())
    }

    /// 返回单文件 Diff 与选中状态的快照拷贝。
    pub fn diff_view_state(&self) -> DiffViewState {
        self.with_state(|guard| guard.refresh.diff.clone())
    }

    /// 返回当前远端自适应轮询状态的只读拷贝。
    pub fn polling_state(&self) -> RemotePollingState {
        self.with_state(|guard| guard.refresh.polling.clone())
    }

    /// 尝试发起一次工作区刷新：写入期间拒绝、刷新中合并、否则分配独立刷新票据。
    pub fn begin_refresh(&self, full: bool, loads_details: bool) -> RefreshBeginOutcome {
        self.with_state_mut(|guard| {
            let Some(location) = &guard.location else {
                return RefreshBeginOutcome::Blocked;
            };

            if guard.closed || guard.refresh.is_writing {
                return RefreshBeginOutcome::Blocked;
            }

            if guard.refresh.is_refreshing {
                guard.refresh.pending_full_refresh |= full;

                return RefreshBeginOutcome::Coalesced {
                    pending_full_refresh: guard.refresh.pending_full_refresh,
                };
            }

            let refresh_id = guard.refresh.next_refresh_id;
            guard.refresh.next_refresh_id = guard.refresh.next_refresh_id.saturating_add(1);
            guard.refresh.is_refreshing = true;
            guard.refresh.active_refresh_id = Some(refresh_id);

            let effective_full = full || location.host().is_none();

            let probe_entry = if !effective_full && loads_details {
                guard
                    .refresh
                    .diff
                    .selected_id
                    .as_ref()
                    .and_then(|id| guard.refresh.find_entry(id))
                    .filter(|entry| has_working_copy_diff(entry))
                    .cloned()
            } else {
                None
            };

            RefreshBeginOutcome::Started(RefreshTicket {
                generation: guard.generation,
                refresh_id,
                effective_full,
                records_activity: full,
                probe_entry,
            })
        })
    }

    /// 直接经 Rust `GitRunner` 并发读取 `status --porcelain=v2 -z` 与可选选中文件工作区哈希，并在 Rust 侧完成判等。
    #[allow(clippy::result_large_err)]
    pub async fn execute_refresh_git_read(
        &self,
        runner: &GitRunner,
        probe: Option<&StatusEntry>,
        cancel: &CancelToken,
    ) -> Result<RefreshGitReadResult, WorkingCopyServiceError> {
        let status_args = vec![
            "status".to_owned(),
            "--porcelain=v2".to_owned(),
            "-z".to_owned(),
            "--branch".to_owned(),
            "--untracked-files=normal".to_owned(),
        ];

        let status_future = runner.run(&status_args, None, cancel.clone());
        let hash_future = async {
            match probe {
                Some(entry) => worktree_hash(runner, &entry.path, cancel.clone())
                    .await
                    .ok()
                    .flatten(),

                None => None,
            }
        };

        let (status_result, probed_hash) = tokio::join!(status_future, hash_future);
        let raw_bytes = status_result?;
        let parsed = parse_status(&raw_bytes)?;
        let status_unchanged_from_previous = self
            .working_copy_status()
            .is_some_and(|prev| prev.as_ref() == &parsed);

        Ok(RefreshGitReadResult {
            status: Arc::new(parsed),
            raw_porcelain: Arc::new(raw_bytes),
            probed_hash,
            status_unchanged_from_previous,
        })
    }

    /// 在后台并发读取工作区状态与可选探测哈希并完成解析，不在工作线程修改句柄状态。
    #[allow(clippy::result_large_err)]
    pub async fn prepare_refresh_read(
        &self,
        request_generation: u64,
        refresh_id: u64,
        runner: &GitRunner,
        probe_row_id: Option<&StatusRowId>,
        cancel: &CancelToken,
    ) -> Result<PreparedRefreshRead, WorkingCopyServiceError> {
        let probe_entry = probe_row_id.and_then(|row_id| {
            self.with_state(|guard| {
                if guard.closed
                    || guard.generation != request_generation
                    || guard.refresh.active_refresh_id != Some(refresh_id)
                {
                    return None;
                }

                guard
                    .refresh
                    .find_entry(row_id)
                    .filter(|entry| has_working_copy_diff(entry))
                    .cloned()
            })
        });

        let read_result = self
            .execute_refresh_git_read(runner, probe_entry.as_ref(), cancel)
            .await?;

        Ok(PreparedRefreshRead {
            status: read_result.status,
            raw_porcelain: read_result.raw_porcelain,
            probed_entry: probe_entry,
            probed_hash: read_result.probed_hash,
        })
    }

    /// 在主线程同步提交已读取并解析完成的刷新快照，按实时选区延续选中状态并广播更新事件。
    pub fn commit_prepared_refresh(
        &self,
        request_generation: u64,
        refresh_id: u64,
        prepared: &PreparedRefreshRead,
        supplementary_row_ids: &[StatusRowId],
        include_porcelain_if_unchanged: bool,
    ) -> RefreshExecutionOutcome {
        let supplementary_rows: Vec<StatusEntry> = supplementary_row_ids
            .iter()
            .map(status_entry_from_row_id)
            .collect();

        let applied = self.apply_refresh_snapshot(
            request_generation,
            refresh_id,
            Arc::clone(&prepared.status),
            Some(Arc::clone(&prepared.raw_porcelain)),
            &supplementary_rows,
            prepared.probed_entry.as_ref(),
            prepared.probed_hash.as_deref(),
        );

        let changed_raw_porcelain = applied
            .as_ref()
            .filter(|outcome| outcome.status_changed || include_porcelain_if_unchanged)
            .map(|_| (*prepared.raw_porcelain).clone());

        RefreshExecutionOutcome {
            entry_count: prepared.entry_count(),
            applied,
            changed_raw_porcelain,
        }
    }

    /// 生产快路径：在单次异步调用内从句柄读取缓存的 `probe_entry`、并发执行 `git status` 与工作区哈希探测，
    /// 直接在 Rust 内存内解析并应用快照，仅在工作区状态发生变化或首次加载时返回原始 porcelain 字节。
    #[allow(clippy::result_large_err, clippy::too_many_arguments)]
    pub async fn execute_and_apply_refresh(
        &self,
        request_generation: u64,
        refresh_id: u64,
        runner: &GitRunner,
        probe_row_id: Option<&StatusRowId>,
        supplementary_row_ids: &[StatusRowId],
        cancel: &CancelToken,
    ) -> Result<RefreshExecutionOutcome, WorkingCopyServiceError> {
        let prepared = self
            .prepare_refresh_read(request_generation, refresh_id, runner, probe_row_id, cancel)
            .await?;

        let outcome = self.commit_prepared_refresh(
            request_generation,
            refresh_id,
            &prepared,
            supplementary_row_ids,
            false,
        );

        if outcome.applied.is_some() {
            let still_current = self.with_state(|guard| {
                !guard.closed && guard.location.is_some() && guard.generation == request_generation
            });

            if still_current {
                self.suggestions
                    .update_head(Some(runner), prepared.status.branch.oid.as_deref());
            }
        }

        Ok(outcome)
    }

    /// 原始 porcelain v2 快路径：直接在 Rust 内解析 `raw_porcelain` 并应用刷新快照，
    /// 消除跨 FFI 的整表 `StatusEntry` 逐项序列化开销。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_refresh_porcelain(
        &self,
        request_generation: u64,
        refresh_id: u64,
        raw_porcelain: Vec<u8>,
        supplementary_row_ids: &[StatusRowId],
        probed_row_id: Option<&StatusRowId>,
        probed_hash: Option<&str>,
    ) -> Option<ApplyRefreshOutcome> {
        let is_active = self.with_state(|guard| {
            !guard.closed
                && guard.location.is_some()
                && guard.generation == request_generation
                && guard.refresh.active_refresh_id == Some(refresh_id)
        });

        if !is_active {
            return None;
        }

        let parsed = parse_status(&raw_porcelain).ok()?;

        let supplementary_rows: Vec<StatusEntry> = supplementary_row_ids
            .iter()
            .map(status_entry_from_row_id)
            .collect();

        let probed_entry = probed_row_id.map(status_entry_from_row_id);

        self.apply_refresh_snapshot(
            request_generation,
            refresh_id,
            Arc::new(parsed),
            Some(Arc::new(raw_porcelain)),
            &supplementary_rows,
            probed_entry.as_ref(),
            probed_hash,
        )
    }

    /// 校验会话代次与刷新标识后原子替换工作区快照、保留并延续文件选区、撤回非等待暂存覆盖并广播更新事件。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_refresh_snapshot(
        &self,
        request_generation: u64,
        refresh_id: u64,
        status: Arc<WorkingCopyStatus>,
        raw_porcelain: Option<Arc<Vec<u8>>>,
        supplementary_rows: &[StatusEntry],
        probed_entry: Option<&StatusEntry>,
        probed_hash: Option<&str>,
    ) -> Option<ApplyRefreshOutcome> {
        let (mut outcome, scope_update) = self.with_state_mut(|guard| {
            if guard.closed
                || guard.location.is_none()
                || guard.generation != request_generation
                || guard.refresh.active_refresh_id != Some(refresh_id)
            {
                return None;
            }

            let status_changed = guard
                .refresh
                .working_copy_status
                .as_ref()
                .is_none_or(|prev| prev.as_ref() != status.as_ref());

            let content_changed = match (probed_entry, &guard.refresh.diff.content_hash) {
                (Some(entry), Some((tracked_id, tracked_hash))) => {
                    *tracked_id == StatusRowId::from_entry(entry)
                        && tracked_hash.as_deref() != probed_hash
                }

                _ => false,
            };

            let new_summary = WorkingCopySummary::from_status(&status);

            // 若进行中的操作存在，将本次状态快照中新近消除的冲突路径并入待消解集合。
            if guard
                .commit
                .context
                .as_ref()
                .and_then(|ctx| ctx.progress.as_ref())
                .is_some()
            {
                let prev_conflicts = &guard.refresh.working_copy_summary.conflicted_paths;

                for resolved in prev_conflicts.difference(&new_summary.conflicted_paths) {
                    guard.commit.pending_resolved_paths.insert(resolved.clone());
                }
            }

            // 基于主状态条目与补充列表共同构建可见行集合，保留原选区并延续未跟踪→已跟踪同路径选区。
            let mut visible_ids = HashSet::new();
            let mut by_path: HashMap<&str, StatusRowId> = HashMap::new();
            let mut entry_by_id: HashMap<StatusRowId, &StatusEntry> = HashMap::new();

            for entry in status.entries.iter().chain(supplementary_rows.iter()) {
                let row_id = StatusRowId::from_entry(entry);
                visible_ids.insert(row_id.clone());
                by_path
                    .entry(entry.path.as_str())
                    .or_insert_with(|| row_id.clone());
                entry_by_id.entry(row_id).or_insert(entry);
            }

            let retain = |id: &StatusRowId| -> Option<StatusRowId> {
                if visible_ids.contains(id) {
                    Some(id.clone())
                } else {
                    by_path.get(id.path.as_str()).cloned()
                }
            };

            let mut retained_multi = Vec::new();
            let mut seen_multi = HashSet::new();

            for id in &guard.refresh.diff.selected_ids {
                if let Some(next_id) = retain(id)
                    && seen_multi.insert(next_id.clone())
                {
                    retained_multi.push(next_id);
                }
            }

            let prev_selected = guard.refresh.diff.selected_id.clone();
            let new_selected = prev_selected.as_ref().and_then(retain);
            let selection_changed = new_selected != prev_selected;

            guard.refresh.diff.selected_ids = retained_multi.clone();
            guard.refresh.diff.selected_id = new_selected.clone();

            let scope_update = if selection_changed {
                guard.refresh.diff.shows_large_diff = false;
                let selected_entry = new_selected.as_ref().and_then(|id| entry_by_id.get(id));
                let next_side = if selected_entry.is_some_and(|e| has_unstaged_changes(e)) {
                    DiffSide::Unstaged
                } else {
                    DiffSide::Staged
                };

                guard.refresh.diff.diff_side = next_side;
                Some((new_selected.clone(), next_side))
            } else {
                None
            };

            let diff_side = guard.refresh.diff.diff_side;
            let entry_count = status.entries.len();

            let staged_index_baseline = raw_porcelain
                .as_deref()
                .and_then(|bytes| compute_staged_index_baseline(bytes).ok())
                .map(|(_, baseline)| baseline);

            guard.refresh.working_copy_status = Some(status);
            guard.refresh.working_copy_porcelain = raw_porcelain;
            guard.refresh.staged_index_baseline = staged_index_baseline;
            guard.refresh.working_copy_summary = new_summary;
            guard.refresh.working_copy_revision =
                guard.refresh.working_copy_revision.wrapping_add(1);

            let outcome = ApplyRefreshOutcome {
                revision: guard.refresh.working_copy_revision,
                status_changed,
                content_changed,
                selected_id: new_selected,
                selected_ids: retained_multi,
                selection_changed,
                diff_side,
                retired_diff_models: Vec::new(),
            };

            Some((outcome, (scope_update, entry_count)))
        })?;

        if let Some((scope_id, side)) = scope_update.0 {
            outcome.retired_diff_models = self.diff_selections.set_scope(scope_id, side);
        }

        self.staging.drop_overrides_if_not_waiting();

        self.emit_event(RepositoryEngineEvent::WorkingCopyUpdated {
            revision: outcome.revision,
            entry_count: scope_update.1,
        });

        Some(outcome)
    }

    /// 刷新失败时保留旧快照，仅校验代次后撤回非等待中的暂存覆盖。
    pub fn fail_refresh(&self, request_generation: u64, refresh_id: u64) -> bool {
        let valid = self.with_state(|guard| {
            !guard.closed
                && guard.generation == request_generation
                && guard.refresh.active_refresh_id == Some(refresh_id)
        });

        if valid {
            self.staging.drop_overrides_if_not_waiting();
        }

        valid
    }

    /// 结束当前刷新并原子消费合并进来的 `full: true` 补刷请求。
    pub fn finish_refresh(&self, request_generation: u64, refresh_id: u64) -> FinishRefreshOutcome {
        self.with_state_mut(|guard| {
            if guard.closed
                || guard.generation != request_generation
                || guard.refresh.active_refresh_id != Some(refresh_id)
            {
                return FinishRefreshOutcome::Ignored;
            }

            guard.refresh.is_refreshing = false;
            guard.refresh.active_refresh_id = None;
            let should_run_full_refresh = guard.refresh.pending_full_refresh;
            guard.refresh.pending_full_refresh = false;

            FinishRefreshOutcome::Finished {
                should_run_full_refresh,
            }
        })
    }

    /// 写入开始前使在途刷新与上下文读取失效，阻止旧读取结果写回。
    pub fn suspend_reads_for_writing(&self) {
        self.with_state_mut(|guard| {
            guard.refresh.suspend_reads_for_writing();
            guard.commit.suspend_reads_for_writing();
        });

        self.history.suspend();
        self.stashes.suspend();
        self.submodules.suspend();
        self.worktrees.suspend();
        self.nested_repositories.suspend();
    }

    /// 进入写操作执行态并按需挂载整页进度，同时使在途刷新失效。
    pub fn begin_writing(
        &self,
        request_generation: u64,
        progress: Option<WorkspaceProgressDescriptor>,
    ) -> bool {
        self.with_state_mut(|guard| {
            if guard.closed || guard.location.is_none() || guard.generation != request_generation {
                return false;
            }

            guard.refresh.suspend_reads_for_writing();
            guard.commit.suspend_reads_for_writing();
            guard.refresh.is_writing = true;
            guard.refresh.workspace_progress =
                progress.map(|kind| WorkspaceProgressState { kind, detail: None });
            true
        })
    }

    /// 在写操作执行期间切换或撤下整页进度（进度种类未变时跳过写入）。
    pub fn show_workspace_progress(
        &self,
        kind: Option<WorkspaceProgressDescriptor>,
        request_generation: u64,
    ) -> bool {
        self.with_state_mut(|guard| {
            if guard.closed || guard.generation != request_generation || !guard.refresh.is_writing {
                return false;
            }

            let unchanged = guard
                .refresh
                .workspace_progress
                .as_ref()
                .map(|progress| &progress.kind)
                == kind.as_ref();

            if unchanged {
                return false;
            }

            guard.refresh.workspace_progress =
                kind.map(|kind| WorkspaceProgressState { kind, detail: None });
            true
        })
    }

    /// 更新当前整页进度的末端输出行；当前没有整页进度时不写入，避免冗余通知。
    pub fn update_workspace_progress_detail(
        &self,
        detail: Option<String>,
        request_generation: u64,
    ) -> bool {
        self.with_state_mut(|guard| {
            if guard.closed || guard.generation != request_generation {
                return false;
            }

            let Some(progress) = guard.refresh.workspace_progress.as_mut() else {
                return false;
            };

            progress.detail = detail;
            true
        })
    }

    /// 结束写操作执行态并清除工作区整页进度。
    pub fn end_writing(&self, request_generation: u64) -> bool {
        self.with_state_mut(|guard| {
            if guard.closed || guard.generation != request_generation {
                return false;
            }

            guard.refresh.is_writing = false;
            guard.refresh.workspace_progress = None;
            true
        })
    }

    /// 手动切换选中的文件行：当 `selected_id` 变化时重置 `shows_large_diff`、切侧并同步行选区作用域。
    pub fn select_entry(
        &self,
        selected_id: Option<StatusRowId>,
        selected_ids: Vec<StatusRowId>,
        selected_entry: Option<&StatusEntry>,
    ) -> Vec<u64> {
        let scope_update = self.with_state_mut(|guard| {
            guard.refresh.diff.selected_ids = selected_ids;

            if guard.refresh.diff.selected_id == selected_id {
                return None;
            }

            guard.refresh.diff.selected_id = selected_id.clone();
            guard.refresh.diff.shows_large_diff = false;

            let owned_entry;
            let resolved_entry = match selected_entry {
                Some(entry) => Some(entry),
                None => {
                    owned_entry = selected_id
                        .as_ref()
                        .and_then(|id| guard.refresh.find_entry(id).cloned());
                    owned_entry.as_ref()
                }
            };

            let next_side = if resolved_entry.is_some_and(has_unstaged_changes) {
                DiffSide::Unstaged
            } else {
                DiffSide::Staged
            };

            guard.refresh.diff.diff_side = next_side;
            Some((selected_id, next_side))
        });

        if let Some((row_id, side)) = scope_update {
            self.diff_selections.set_scope(row_id, side)
        } else {
            Vec::new()
        }
    }

    /// 切换单文件 Diff 显示侧并同步隔离旧行选区。
    pub fn set_diff_side(&self, side: DiffSide) -> Vec<u64> {
        let scope_update = self.with_state_mut(|guard| {
            if guard.refresh.diff.diff_side == side {
                return None;
            }

            guard.refresh.diff.diff_side = side;
            Some(guard.refresh.diff.selected_id.clone())
        });

        if let Some(row_id) = scope_update {
            self.diff_selections.set_scope(row_id, side)
        } else {
            Vec::new()
        }
    }

    /// 记录最近一次加载的 Diff 侧。
    pub fn set_loaded_diff_side(&self, side: Option<DiffSide>) {
        self.with_state_mut(|guard| {
            guard.refresh.diff.loaded_diff_side = side;
        });
    }

    /// 设置当前文件的大 Diff 放行开关。
    pub fn set_shows_large_diff(&self, show: bool) {
        self.with_state_mut(|guard| {
            guard.refresh.diff.shows_large_diff = show;
        });
    }

    /// 设置单文件 Diff 底栏“显示整个文件”开关。
    pub fn set_diff_shows_entire_file(&self, entire: bool) {
        self.with_state_mut(|guard| {
            guard.refresh.diff.diff_shows_entire_file = entire;
        });
    }

    /// 设置 Diff 加载中状态。
    pub fn set_is_loading_diff(&self, loading: bool) {
        self.with_state_mut(|guard| {
            guard.refresh.diff.is_loading_diff = loading;
        });
    }

    /// 更新当前已加载 Diff 对应的条目与工作区内容哈希基线。
    pub fn set_content_hash(&self, content_hash: Option<(StatusRowId, Option<String>)>) {
        self.with_state_mut(|guard| {
            guard.refresh.diff.content_hash = content_hash;
        });
    }

    /// 警告阈值改变时清空行选区，同时保留当前文件的大 Diff 放行开关。
    pub fn notify_diff_warning_threshold_changed(&self) -> Vec<u64> {
        self.diff_selections.reset()
    }

    /// 更新当前生效的主题与语法着色开关；仅当之前已观察过主题、生效主题变化且 `colors_syntax == true` 时重置行选区。
    pub fn update_diff_appearance(
        &self,
        theme_id: String,
        colors_syntax: bool,
    ) -> DiffAppearanceOutcome {
        let should_reset = self.with_state_mut(|guard| {
            let previous = guard
                .refresh
                .diff
                .diff_appearance
                .replace((theme_id.clone(), colors_syntax));

            previous.is_some_and(|(prev_theme, _)| prev_theme != theme_id && colors_syntax)
        });

        let retired_diff_models = if should_reset {
            self.diff_selections.reset()
        } else {
            Vec::new()
        };

        DiffAppearanceOutcome {
            should_reset,
            retired_diff_models,
        }
    }

    /// 订阅远端后台轮询到期触发请求，返回订阅句柄（已关闭时返回 `0`）。
    pub fn subscribe_poll_requests(&self, sink: PollRefreshSink) -> u64 {
        self.subscribe_poll_sink(sink)
    }

    /// 注销远端后台轮询到期触发请求订阅。
    pub fn unsubscribe_poll_requests(&self, id: u64) {
        self.unsubscribe_poll_sink(id);
    }

    /// 切换窗口前后台活跃度；远端仓库前后台切换自动重启后台轮询并清空样本窗口。
    pub fn set_active(&self, active: bool) -> SetActiveOutcome {
        let (outcome, restart_args) = self.with_state_mut(|guard| {
            let has_location = guard.location.is_some();
            let is_remote = guard
                .location
                .as_ref()
                .is_some_and(|loc| loc.host().is_some());

            let outcome = guard
                .refresh
                .polling
                .set_active(active, has_location, is_remote);

            if !outcome.restart_polling || guard.closed {
                return (outcome, None);
            }

            let Some(clock) = guard.refresh.polling_clock.clone() else {
                return (outcome, None);
            };

            guard.refresh.stop_polling_locked();
            let cancel = CancelToken::new();
            guard.refresh.polling_cancel = Some(cancel.clone());
            let args = (guard.generation, guard.refresh.polling.epoch, clock, cancel);

            (outcome, Some(args))
        });

        if let Some((generation, epoch, clock, cancel)) = restart_args {
            self.spawn_polling_task(generation, epoch, clock, cancel);
        }

        outcome
    }

    /// 使用指定可控时钟启动（或重启）当前远端仓库的后台轮询循环。
    pub fn start_remote_polling(&self, clock: Arc<dyn PollClock>) {
        let spawn_args = self.with_state_mut(|guard| {
            guard.refresh.stop_polling_locked();
            guard.refresh.polling_clock = Some(Arc::clone(&clock));

            let is_remote = guard
                .location
                .as_ref()
                .is_some_and(|loc| loc.host().is_some());

            if guard.closed || !is_remote {
                return None;
            }

            guard.refresh.polling.reset();
            let cancel = CancelToken::new();
            guard.refresh.polling_cancel = Some(cancel.clone());
            Some((guard.generation, guard.refresh.polling.epoch, cancel))
        });

        if let Some((generation, epoch, cancel)) = spawn_args {
            self.spawn_polling_task(generation, epoch, clock, cancel);
        }
    }

    /// 停止当前远端后台轮询循环。
    pub fn stop_remote_polling(&self) {
        self.with_state_mut(|guard| {
            guard.refresh.stop_polling_locked();
            guard.refresh.polling.reset();
        });
    }

    /// 在外部处理完本次轮询触发后回告结果，记录耗时并释放下一拍等待。
    pub fn complete_poll_refresh(&self, epoch: u64, did_start_refresh: bool) {
        let waiter = self.with_state_mut(|guard| {
            let now_ns = guard
                .refresh
                .polling_clock
                .as_ref()
                .map_or(0, |clock| clock.now_ns());

            guard
                .refresh
                .polling
                .finish_poll_cycle(epoch, did_start_refresh, now_ns);

            if guard
                .refresh
                .pending_poll_waiter
                .as_ref()
                .is_some_and(|(pending_epoch, _)| *pending_epoch == epoch)
            {
                guard.refresh.pending_poll_waiter.take().map(|(_, tx)| tx)
            } else {
                None
            }
        });

        if let Some(tx) = waiter {
            let _ = tx.send(());
        }
    }

    /// 派生异步远端后台轮询任务。
    fn spawn_polling_task(
        &self,
        target_generation: u64,
        target_epoch: u64,
        clock: Arc<dyn PollClock>,
        cancel: CancelToken,
    ) {
        let Some(handle) = self.upgrade_self() else {
            return;
        };

        crate::runtime::spawn(async move {
            let mut started_ns = clock.now_ns();

            loop {
                let Some(interval) = handle.polling_interval_for(target_generation, target_epoch)
                else {
                    return;
                };

                let delay_ns = interval.as_nanos().min(u64::MAX as u128) as u64;
                let deadline_ns = started_ns.saturating_add(delay_ns);

                if !clock.sleep_until(deadline_ns, &cancel).await || cancel.is_cancelled() {
                    return;
                }

                started_ns = clock.now_ns();

                let Some(wait_rx) =
                    handle.try_trigger_poll(target_generation, target_epoch, started_ns)
                else {
                    if !handle.is_polling_epoch_active(target_generation, target_epoch) {
                        return;
                    }

                    continue;
                };

                tokio::select! {
                    _ = wait_rx => {}
                    _ = cancel.cancelled() => return,
                }
            }
        });
    }

    /// 读取指定代次与轮询代数当前应使用的等待间隔；失效时返回 `None`。
    fn polling_interval_for(&self, generation: u64, epoch: u64) -> Option<Duration> {
        self.with_state(|guard| {
            let is_remote = guard
                .location
                .as_ref()
                .is_some_and(|loc| loc.host().is_some());

            if guard.closed
                || !is_remote
                || guard.generation != generation
                || guard.refresh.polling.epoch != epoch
            {
                return None;
            }

            Some(guard.refresh.polling.current_interval())
        })
    }

    /// 检查指定代次与轮询代数是否仍然有效。
    fn is_polling_epoch_active(&self, generation: u64, epoch: u64) -> bool {
        self.with_state(|guard| {
            let is_remote = guard
                .location
                .as_ref()
                .is_some_and(|loc| loc.host().is_some());

            !guard.closed
                && is_remote
                && guard.generation == generation
                && guard.refresh.polling.epoch == epoch
        })
    }

    /// 到期后检查连接态与 `autoReload` 开关；通过后登记等待并锁外广播轮询请求。
    fn try_trigger_poll(
        &self,
        generation: u64,
        epoch: u64,
        started_ns: u64,
    ) -> Option<oneshot::Receiver<()>> {
        let auto_reload = self.is_auto_reload_enabled();

        let (due_epoch, rx) = self.with_state_mut(|guard| {
            let is_remote = guard
                .location
                .as_ref()
                .is_some_and(|loc| loc.host().is_some());

            if guard.closed
                || !is_remote
                || guard.generation != generation
                || guard.refresh.polling.epoch != epoch
            {
                return (None, None);
            }

            let is_connected =
                guard.connection.connection_state == Some(SshConnectionState::Connected);

            let Some(due_epoch) =
                guard
                    .refresh
                    .polling
                    .on_poll_due(started_ns, true, is_connected, auto_reload)
            else {
                return (None, None);
            };

            let (tx, rx) = oneshot::channel();
            guard.refresh.pending_poll_waiter = Some((due_epoch, tx));
            (Some(due_epoch), Some(rx))
        });

        let due_epoch = due_epoch?;
        self.emit_poll_requested(PollRefreshRequested {
            generation,
            epoch: due_epoch,
        });

        rx
    }
}
