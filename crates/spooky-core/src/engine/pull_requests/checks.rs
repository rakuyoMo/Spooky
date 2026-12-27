//! 请求 CI/CD 检查状态机：列表并发读取、15 秒轮询、展开步骤与日志静默刷新及立即取消释放。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinSet;

use crate::hosting::{
    HostingClient, HostingError, PullRequest, PullRequestCheck, PullRequestCheckState,
    PullRequestCheckStep, PullRequestChecks, PullRequestId,
};
use crate::runtime::CancelToken;

use super::super::operation::{HostingOperationKind, OperationDescriptor};
use super::super::wire::EngineRepositoryLocation;
use super::{
    CoreFailure, NoopPrActivitySink, PrActivitySink, PrClock, PrPollSleeper, SystemPrClock,
    TokioPrPollSleeper, combine_cancel_tokens, hosting_error_to_core_failure,
};

/// CI/CD 检查状态变更回调（参数为单调递增修订号）。
pub type PullRequestChecksEventSink = Arc<dyn Fn(u64) + Send + Sync>;

/// 列表内单个请求整体 CI 状态最近一次读取的指纹与时刻。
#[derive(Debug, Clone, PartialEq)]
pub struct CheckReading {
    /// 读取时请求的源分支提交哈希。
    pub sha: String,

    /// 读取完成的 Unix 时间戳（秒）。
    pub timestamp: f64,
}

/// CI/CD 检查状态机的只读快照。
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestChecksSnapshot {
    /// 单调递增修订号。
    pub revision: u64,

    /// 列表各请求最新的整体检查状态映射。
    pub states: HashMap<PullRequestId, PullRequestCheckState>,

    /// 当前所选请求的完整检查项状态。
    pub selected: Option<PullRequestChecks>,

    /// 读取所选请求状态的最近一次失败。
    pub failure: Option<CoreFailure>,

    /// 当前展开查看步骤或日志的检查项 ID 有序集合。
    pub expanded_checks: Vec<String>,

    /// 按检查项 ID 存放的分块日志（每块至多 `LOG_CHUNK_LINES` 行）。
    pub logs: HashMap<String, Vec<String>>,

    /// 按检查项 ID 存放的日志读取失败。
    pub log_failures: HashMap<String, CoreFailure>,

    /// 按检查项 ID 存放的 GitHub Actions 作业步骤列表。
    pub steps: HashMap<String, Vec<PullRequestCheckStep>>,

    /// 按检查项 ID 存放的步骤读取失败。
    pub step_failures: HashMap<String, CoreFailure>,

    /// 当前正在读取步骤的检查项 ID 列表（有序）。
    pub active_step_ids: Vec<String>,

    /// 当前正在读取日志的检查项 ID 列表（有序）。
    pub active_log_ids: Vec<String>,
}

/// 展开项后台静默刷新时计划执行的任务动作。
enum RefreshExpandedAction {
    /// 静默读取日志（`records_activity = false`）。
    LoadLog {
        /// 目标检查项。
        check: PullRequestCheck,

        /// 本次刷新所属的选择代次。
        generation: u64,

        /// 本次读取专属取消令牌。
        cancel: Arc<CancelToken>,
    },

    /// 静默读取步骤（`records_activity = false`）。
    LoadSteps {
        /// 目标检查项。
        check: PullRequestCheck,

        /// 本次刷新所属的选择代次。
        generation: u64,

        /// 本次读取专属取消令牌。
        cancel: Arc<CancelToken>,
    },
}

/// `PullRequestChecksStateEngine` 受互斥锁保护的内部状态。
#[derive(Default)]
struct ChecksInner {
    /// 列表各请求的整体 CI 状态。
    states: HashMap<PullRequestId, PullRequestCheckState>,

    /// 列表各请求最近一次读取记录（失败亦记录）。
    readings: HashMap<PullRequestId, CheckReading>,

    /// 所选请求的完整检查项状态。
    selected: Option<PullRequestChecks>,

    /// 所选请求读取失败。
    failure: Option<CoreFailure>,

    /// 当前处于展开状态的检查项 ID 集合。
    expanded_checks: BTreeSet<String>,

    /// 已清洗并按 100 行分块的日志。
    logs: HashMap<String, Vec<String>>,

    /// 日志读取失败记录。
    log_failures: HashMap<String, CoreFailure>,

    /// 已读取的 GitHub Actions 作业步骤。
    steps: HashMap<String, Vec<PullRequestCheckStep>>,

    /// 步骤读取失败记录。
    step_failures: HashMap<String, CoreFailure>,

    /// 列表读取代次（`restarts == true` 或 `close()` 时递增）。
    list_generation: u64,

    /// 在途列表读取任务的取消令牌列表。
    list_cancels: Vec<Arc<CancelToken>>,

    /// 所选请求代次（`clear_selected()` 或 `close()` 时递增）。
    selection_generation: u64,

    /// 当前轮询任务唯一编号。
    watch_id: u64,

    /// 当前轮询任务的取消令牌。
    watch_cancel: Option<Arc<CancelToken>>,

    /// 按检查项 ID 存放的在途日志读取取消令牌。
    log_cancels: HashMap<String, Arc<CancelToken>>,

    /// 按检查项 ID 存放的在途步骤读取取消令牌。
    step_cancels: HashMap<String, Arc<CancelToken>>,

    /// 对外发布的单调递增状态修订号。
    revision: u64,
}

/// CI/CD 检查无头状态机。
///
/// 负责列表 4 并发状态读取（60 秒缓存）、所选请求 15 秒轮询（仅首次记入 Activity）、
/// 展开项步骤 / 日志切换、跳过自动收起与取消释放。
pub struct PullRequestChecksStateEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<ChecksInner>,

    /// 可注入时钟（生产默认系统时钟，测试注入手动时钟）。
    clock: Arc<dyn PrClock>,

    /// 可注入轮询延时器（生产默认 Tokio 定时器，测试可运行时注入手动门控）。
    sleeper: RwLock<Arc<dyn PrPollSleeper>>,

    /// 可选状态变更通知回调（绝不在持锁期间调用）。
    event_sink: Option<PullRequestChecksEventSink>,

    /// 额外动态注册的状态变更监听器（绝不在持锁期间调用）。
    listeners: Mutex<(u64, HashMap<u64, PullRequestChecksEventSink>)>,

    /// 当前后台静默展开刷新在途任务计数（供测试确定性等待）。
    in_flight_expanded: Arc<AtomicUsize>,

    /// 后台静默展开刷新任务全部归零时的通知器。
    expanded_drained: Arc<Notify>,
}

impl PullRequestChecksStateEngine {
    /// 自动刷新轮询间隔（秒）。
    pub const REFRESH_INTERVAL_SECS: u64 = 15;

    /// 列表整体 CI 状态缓存有效期（秒）。
    pub const LIST_CACHE_TTL_SECS: f64 = 60.0;

    /// 列表同时查询 CI 状态的并发上限。
    pub const LIST_CONCURRENCY: usize = 4;

    /// 清洗后日志按段分块时每段最大行数。
    pub const LOG_CHUNK_LINES: usize = 100;

    /// 使用默认系统时钟与 Tokio 轮询延时器创建状态机。
    pub fn new() -> Self {
        Self::with_dependencies(Arc::new(SystemPrClock), Arc::new(TokioPrPollSleeper), None)
    }

    /// 使用自定义事件回调创建状态机（时钟与轮询延时器使用生产默认实现）。
    pub fn with_event_sink(event_sink: PullRequestChecksEventSink) -> Self {
        Self::with_dependencies(
            Arc::new(SystemPrClock),
            Arc::new(TokioPrPollSleeper),
            Some(event_sink),
        )
    }

    /// 使用可注入时钟、轮询延时器与事件回调创建状态机（用于零延时单元测试）。
    pub fn with_dependencies(
        clock: Arc<dyn PrClock>,
        sleeper: Arc<dyn PrPollSleeper>,
        event_sink: Option<PullRequestChecksEventSink>,
    ) -> Self {
        Self {
            inner: Mutex::new(ChecksInner::default()),
            clock,
            sleeper: RwLock::new(sleeper),
            event_sink,
            listeners: Mutex::new((0, HashMap::new())),
            in_flight_expanded: Arc::new(AtomicUsize::new(0)),
            expanded_drained: Arc::new(Notify::new()),
        }
    }

    /// 动态替换轮询延时器；传入 `None` 时恢复生产默认 Tokio 定时器。
    pub fn set_poll_sleeper(&self, sleeper: Option<Arc<dyn PrPollSleeper>>) {
        let next = sleeper.unwrap_or_else(|| Arc::new(TokioPrPollSleeper));
        *self.sleeper.write().expect("checks sleeper lock poisoned") = next;
    }

    /// 读取当前生效的轮询延时器。
    fn current_sleeper(&self) -> Arc<dyn PrPollSleeper> {
        Arc::clone(&self.sleeper.read().expect("checks sleeper lock poisoned"))
    }

    /// 注册状态变更监听器，返回用于注销的订阅编号。
    pub fn subscribe_changes(&self, sink: PullRequestChecksEventSink) -> u64 {
        let mut guard = self
            .listeners
            .lock()
            .expect("checks listeners lock poisoned");
        guard.0 = guard.0.saturating_add(1);
        let id = guard.0;
        guard.1.insert(id, sink);
        id
    }

    /// 注销指定编号的状态变更监听器。
    pub fn unsubscribe_changes(&self, id: u64) {
        self.listeners
            .lock()
            .expect("checks listeners lock poisoned")
            .1
            .remove(&id);
    }

    /// 将清洗后的日志各行按 `LOG_CHUNK_LINES`（100）行一段拼接为文本块列表。
    pub fn chunks_of_lines(lines: &[String]) -> Vec<String> {
        if lines.is_empty() {
            return Vec::new();
        }

        lines
            .chunks(Self::LOG_CHUNK_LINES)
            .map(|chunk| chunk.join("\n"))
            .collect()
    }

    /// 读取完整只读状态快照。
    pub fn snapshot(&self) -> PullRequestChecksSnapshot {
        let guard = self.inner.lock().expect("checks engine lock poisoned");

        let mut active_step_ids: Vec<String> = guard.step_cancels.keys().cloned().collect();
        active_step_ids.sort();

        let mut active_log_ids: Vec<String> = guard.log_cancels.keys().cloned().collect();
        active_log_ids.sort();

        PullRequestChecksSnapshot {
            revision: guard.revision,
            states: guard.states.clone(),
            selected: guard.selected.clone(),
            failure: guard.failure.clone(),
            expanded_checks: guard.expanded_checks.iter().cloned().collect(),
            logs: guard.logs.clone(),
            log_failures: guard.log_failures.clone(),
            steps: guard.steps.clone(),
            step_failures: guard.step_failures.clone(),
            active_step_ids,
            active_log_ids,
        }
    }

    /// 读取指定请求的列表整体 CI 状态。
    pub fn state_for(&self, id: &PullRequestId) -> Option<PullRequestCheckState> {
        self.inner
            .lock()
            .expect("checks engine lock poisoned")
            .states
            .get(id)
            .copied()
    }

    /// 读取当前所选请求的完整检查项状态。
    pub fn selected(&self) -> Option<PullRequestChecks> {
        self.inner
            .lock()
            .expect("checks engine lock poisoned")
            .selected
            .clone()
    }

    /// 读取当前已展开的检查项 ID 集合。
    pub fn expanded_checks(&self) -> BTreeSet<String> {
        self.inner
            .lock()
            .expect("checks engine lock poisoned")
            .expanded_checks
            .clone()
    }

    /// 读取指定检查项的日志分块。
    pub fn logs_for(&self, check_id: &str) -> Option<Vec<String>> {
        self.inner
            .lock()
            .expect("checks engine lock poisoned")
            .logs
            .get(check_id)
            .cloned()
    }

    /// 读取指定检查项的作业步骤。
    pub fn steps_for(&self, check_id: &str) -> Option<Vec<PullRequestCheckStep>> {
        self.inner
            .lock()
            .expect("checks engine lock poisoned")
            .steps
            .get(check_id)
            .cloned()
    }

    /// 读取指定检查项的读取记录（供状态核对与测试断言）。
    pub fn reading_for(&self, id: &PullRequestId) -> Option<CheckReading> {
        self.inner
            .lock()
            .expect("checks engine lock poisoned")
            .readings
            .get(id)
            .cloned()
    }

    /// 等待所有由 `refresh_expanded` 派发的后台展开刷新任务完成（无在途任务时立即返回）。
    pub async fn drain_expanded_tasks(&self) {
        loop {
            let notified = self.expanded_drained.notified();
            tokio::pin!(notified);

            // 先注册唤醒器再检查在途计数，避免后台任务恰好归零时的 `notify_waiters()` 丢失唤醒。
            notified.as_mut().enable();

            if self.in_flight_expanded.load(Ordering::Acquire) == 0 {
                return;
            }

            notified.await;
        }
    }

    /// 并发读取一页请求的整体 CI 状态（并发上限 `LIST_CONCURRENCY = 4`）。
    ///
    /// - 60 秒内读过、源分支提交未变且当前非活跃状态的请求直接跳过；
    /// - 整页合并记入 **1 条** Activity（`HostingOperationKind::LoadChecks`）；
    /// - 单项失败不打断其余请求，保留已有状态并记录首个失败。
    pub async fn execute_load_states(
        &self,
        requests: &[PullRequest],
        restarts: bool,
        client: Arc<HostingClient>,
        repository: Option<EngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) {
        let now = self.clock.now_unix_secs();

        let (generation, task_cancel, old_cancels, pending) = {
            let mut guard = self.inner.lock().expect("checks engine lock poisoned");
            let mut old_cancels = Vec::new();

            if restarts {
                guard.list_generation = guard.list_generation.saturating_add(1);
                old_cancels = std::mem::take(&mut guard.list_cancels);
            }

            let pending: Vec<PullRequest> = requests
                .iter()
                .filter(|request| {
                    let Some(reading) = guard.readings.get(&request.id) else {
                        return true;
                    };

                    if reading.sha != request.source.sha {
                        return true;
                    }

                    let is_active = guard
                        .states
                        .get(&request.id)
                        .is_some_and(|state| state.is_active());

                    is_active || (now - reading.timestamp) >= Self::LIST_CACHE_TTL_SECS
                })
                .cloned()
                .collect();

            if pending.is_empty() {
                (guard.list_generation, None, old_cancels, Vec::new())
            } else {
                let cancel = Arc::new(CancelToken::new());
                guard.list_cancels.push(Arc::clone(&cancel));
                (guard.list_generation, Some(cancel), old_cancels, pending)
            }
        };

        for cancel in old_cancels {
            cancel.cancel();
        }

        let Some(task_cancel) = task_cancel else {
            return;
        };

        let sink: Arc<dyn PrActivitySink> =
            activity_sink.unwrap_or_else(|| Arc::new(NoopPrActivitySink));
        let token = sink.begin(
            OperationDescriptor::Hosting(HostingOperationKind::LoadChecks),
            repository.clone(),
        );

        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &task_cancel);
        let semaphore = Arc::new(Semaphore::new(Self::LIST_CONCURRENCY));
        let mut join_set = JoinSet::new();

        for request in pending {
            let permit_sem = Arc::clone(&semaphore);
            let req_client = Arc::clone(&client);
            let req_cancel = combined_cancel.clone();

            join_set.spawn(async move {
                let permit = tokio::select! {
                    biased;

                    () = req_cancel.cancelled() => {
                        return (request, Err(HostingError::Cancelled));
                    }

                    acquired = permit_sem.acquire_owned() => {
                        match acquired {
                            Ok(permit) => permit,
                            Err(_) => return (request, Err(HostingError::Cancelled)),
                        }
                    }
                };

                if req_cancel.is_cancelled() {
                    drop(permit);
                    return (request, Err(HostingError::Cancelled));
                }

                let result = req_client.check_state(&request, req_cancel).await;
                drop(permit);
                (request, result)
            });
        }

        let mut first_error: Option<HostingError> = None;

        while let Some(joined) = join_set.join_next().await {
            let Ok((request, result)) = joined else {
                continue;
            };

            if combined_cancel.is_cancelled() {
                continue;
            }

            let finished_at = self.clock.now_unix_secs();

            let revision_to_emit = {
                let mut guard = self.inner.lock().expect("checks engine lock poisoned");

                if guard.list_generation != generation {
                    None
                } else {
                    match result {
                        Ok(state) => {
                            guard.readings.insert(
                                request.id.clone(),
                                CheckReading {
                                    sha: request.source.sha.clone(),
                                    timestamp: finished_at,
                                },
                            );

                            match state {
                                Some(value) => {
                                    guard.states.insert(request.id, value);
                                }

                                None => {
                                    guard.states.remove(&request.id);
                                }
                            }

                            Some(bump_revision_locked(&mut guard))
                        }

                        Err(HostingError::Cancelled) => None,

                        Err(error) => {
                            guard.readings.insert(
                                request.id.clone(),
                                CheckReading {
                                    sha: request.source.sha.clone(),
                                    timestamp: finished_at,
                                },
                            );

                            if first_error.is_none() {
                                first_error = Some(error);
                            }

                            None
                        }
                    }
                }
            };

            if let Some(revision) = revision_to_emit {
                self.emit(revision);
            }
        }

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        {
            let mut guard = self.inner.lock().expect("checks engine lock poisoned");
            guard
                .list_cancels
                .retain(|item| !Arc::ptr_eq(item, &task_cancel));
        }

        if combined_cancel.is_cancelled() {
            sink.finish(token, true, None);
        } else if let Some(error) = first_error {
            sink.finish(
                token,
                false,
                Some(hosting_error_to_core_failure(&error, repository)),
            );
        } else {
            sink.finish(token, false, None);
        }
    }

    /// 持续监视所选请求的 CI/CD 状态：存在等待或运行中项时每 15 秒轮询一次，直到全部完成或被取消。
    ///
    /// 仅首轮读取记入 Activity（`LoadChecks`），后续轮询静默执行不记入 Activity；
    /// 每轮结果同步更新列表 `states` / `readings` 并自动刷新已展开的检查项。
    pub async fn execute_watch_checks(
        self: &Arc<Self>,
        request: PullRequest,
        client: Arc<HostingClient>,
        repository: Option<EngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) {
        let (selection_generation, watch_id, watch_cancel, old_watch_cancel) = {
            let mut guard = self.inner.lock().expect("checks engine lock poisoned");

            if outer_cancel.is_cancelled() {
                return;
            }

            guard.watch_id = guard.watch_id.saturating_add(1);
            let watch_id = guard.watch_id;
            let next_cancel = Arc::new(CancelToken::new());
            let old = guard.watch_cancel.replace(Arc::clone(&next_cancel));

            (guard.selection_generation, watch_id, next_cancel, old)
        };

        if let Some(old) = old_watch_cancel {
            old.cancel();
        }

        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &watch_cancel);
        let sink: Arc<dyn PrActivitySink> =
            activity_sink.unwrap_or_else(|| Arc::new(NoopPrActivitySink));
        let mut records_activity = true;

        loop {
            if combined_cancel.is_cancelled() {
                break;
            }

            if !self.is_watch_current(selection_generation, watch_id) {
                break;
            }

            let read_result = if records_activity {
                let token = sink.begin(
                    OperationDescriptor::Hosting(HostingOperationKind::LoadChecks),
                    repository.clone(),
                );

                let res = client.checks(&request, combined_cancel.clone()).await;

                match &res {
                    Ok(_) => sink.finish(token, false, None),
                    Err(HostingError::Cancelled) => sink.finish(token, true, None),
                    Err(error) => sink.finish(
                        token,
                        false,
                        Some(hosting_error_to_core_failure(error, repository.clone())),
                    ),
                }

                res
            } else {
                client.checks(&request, combined_cancel.clone()).await
            };

            match read_result {
                Ok(checks) => {
                    if combined_cancel.is_cancelled() {
                        break;
                    }

                    let finished_at = self.clock.now_unix_secs();

                    let applied = {
                        let mut guard = self.inner.lock().expect("checks engine lock poisoned");

                        if guard.selection_generation != selection_generation
                            || guard.watch_id != watch_id
                        {
                            None
                        } else {
                            let previous = guard.selected.clone();
                            guard.selected = Some(checks.clone());
                            guard.failure = None;

                            match checks.state {
                                Some(value) => {
                                    guard.states.insert(request.id.clone(), value);
                                }

                                None => {
                                    guard.states.remove(&request.id);
                                }
                            }

                            guard.readings.insert(
                                request.id.clone(),
                                CheckReading {
                                    sha: request.source.sha.clone(),
                                    timestamp: finished_at,
                                },
                            );

                            let (cancels_to_abort, actions) = plan_refresh_expanded_locked(
                                &mut guard,
                                previous.as_ref(),
                                &checks,
                                selection_generation,
                            );

                            let revision = bump_revision_locked(&mut guard);

                            Some((revision, cancels_to_abort, actions))
                        }
                    };

                    let Some((revision, cancels_to_abort, actions)) = applied else {
                        break;
                    };

                    for cancel in cancels_to_abort {
                        cancel.cancel();
                    }

                    self.spawn_expanded_actions(actions, Arc::clone(&client));
                    self.emit(revision);

                    if !checks.is_active() {
                        break;
                    }

                    let should_continue = self
                        .current_sleeper()
                        .sleep(Self::REFRESH_INTERVAL_SECS, &combined_cancel)
                        .await;

                    if !should_continue {
                        break;
                    }
                }

                Err(HostingError::Cancelled) => {
                    break;
                }

                Err(error) => {
                    if combined_cancel.is_cancelled() {
                        break;
                    }

                    let revision_to_emit = {
                        let mut guard = self.inner.lock().expect("checks engine lock poisoned");

                        if guard.selection_generation != selection_generation
                            || guard.watch_id != watch_id
                        {
                            None
                        } else {
                            guard.failure = Some(hosting_error_to_core_failure(&error, None));
                            Some(bump_revision_locked(&mut guard))
                        }
                    };

                    if let Some(revision) = revision_to_emit {
                        self.emit(revision);
                    }

                    break;
                }
            }

            records_activity = false;
        }

        if let Some(handle) = bridge_handle {
            handle.abort();
        }
    }

    /// 展开或收起所选请求中的一项检查。
    ///
    /// - `expanded == false`：立即收起、取消在途步骤 / 日志读取并清空缓存；
    /// - `expanded == true`：校验当前 `selected` 中存在该项且可展开，有 `log_path` 则拉取日志（记 `.load_check_log`），否则拉取步骤（记 `.load_check_steps`）。
    pub async fn execute_set_expanded(
        &self,
        check_id: &str,
        expanded: bool,
        client: Arc<HostingClient>,
        repository: Option<EngineRepositoryLocation>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) {
        if !expanded {
            self.collapse(check_id);
            return;
        }

        let plan = {
            let mut guard = self.inner.lock().expect("checks engine lock poisoned");

            let current = guard
                .selected
                .as_ref()
                .and_then(|checks| checks.items.iter().find(|item| item.id == check_id))
                .cloned();

            let Some(check) = current else {
                return;
            };

            if !check.is_expandable() {
                return;
            }

            let generation = guard.selection_generation;
            guard.expanded_checks.insert(check.id.clone());

            let (old_cancel, action) = if check.log_path.is_some() {
                let next_cancel = Arc::new(CancelToken::new());
                let old = guard
                    .log_cancels
                    .insert(check.id.clone(), Arc::clone(&next_cancel));
                guard.log_failures.remove(&check.id);

                (
                    old,
                    Some(RefreshExpandedAction::LoadLog {
                        check,
                        generation,
                        cancel: next_cancel,
                    }),
                )
            } else if guard.step_cancels.contains_key(&check.id) {
                (None, None)
            } else {
                let next_cancel = Arc::new(CancelToken::new());
                guard
                    .step_cancels
                    .insert(check.id.clone(), Arc::clone(&next_cancel));
                guard.step_failures.remove(&check.id);

                (
                    None,
                    Some(RefreshExpandedAction::LoadSteps {
                        check,
                        generation,
                        cancel: next_cancel,
                    }),
                )
            };

            let revision = bump_revision_locked(&mut guard);
            (revision, old_cancel, action)
        };

        let (revision, old_cancel, action) = plan;

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(revision);

        let Some(action) = action else {
            return;
        };

        let sink: Arc<dyn PrActivitySink> =
            activity_sink.unwrap_or_else(|| Arc::new(NoopPrActivitySink));

        match action {
            RefreshExpandedAction::LoadLog {
                check,
                generation,
                cancel,
            } => {
                self.run_load_log(
                    check,
                    client,
                    repository,
                    true,
                    generation,
                    cancel,
                    Some(sink),
                    outer_cancel,
                )
                .await;
            }

            RefreshExpandedAction::LoadSteps {
                check,
                generation,
                cancel,
            } => {
                self.run_load_steps(
                    check,
                    client,
                    repository,
                    true,
                    generation,
                    cancel,
                    Some(sink),
                    outer_cancel,
                )
                .await;
            }
        }
    }

    /// 立即收起单项检查：移出展开集合、取消在途任务并释放日志与步骤缓存。
    pub fn collapse(&self, check_id: &str) {
        let (cancels, revision_to_emit) = {
            let mut guard = self.inner.lock().expect("checks engine lock poisoned");
            let mut cancels = Vec::new();
            let changed = collapse_locked(&mut guard, check_id, &mut cancels);
            let rev = changed.then(|| bump_revision_locked(&mut guard));
            (cancels, rev)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        if let Some(revision) = revision_to_emit {
            self.emit(revision);
        }
    }

    /// 切换所选请求或离开 CI/CD 分段时调用：递增选择代次、取消轮询并收起清空全部展开项。
    pub fn clear_selected(&self) {
        let (cancels, revision) = {
            let mut guard = self.inner.lock().expect("checks engine lock poisoned");
            let mut cancels = Vec::new();
            clear_selected_locked(&mut guard, &mut cancels);
            let revision = bump_revision_locked(&mut guard);
            (cancels, revision)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        self.emit(revision);
    }

    /// 关闭仓库或切换远端时调用：取消并清空列表读取与所选请求全部状态。
    pub fn close(&self) {
        let (cancels, revision) = {
            let mut guard = self.inner.lock().expect("checks engine lock poisoned");
            guard.list_generation = guard.list_generation.saturating_add(1);
            let mut cancels = std::mem::take(&mut guard.list_cancels);
            guard.states.clear();
            guard.readings.clear();
            clear_selected_locked(&mut guard, &mut cancels);
            let revision = bump_revision_locked(&mut guard);
            (cancels, revision)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        self.emit(revision);
    }

    /// 检查给定轮询是否仍匹配最新选择代次与轮询编号。
    fn is_watch_current(&self, selection_generation: u64, watch_id: u64) -> bool {
        let guard = self.inner.lock().expect("checks engine lock poisoned");
        guard.selection_generation == selection_generation && guard.watch_id == watch_id
    }

    /// 派发一轮展开项静默刷新后台任务并追踪在途计数。
    fn spawn_expanded_actions(
        self: &Arc<Self>,
        actions: Vec<RefreshExpandedAction>,
        client: Arc<HostingClient>,
    ) {
        for action in actions {
            let engine = Arc::clone(self);
            let task_client = Arc::clone(&client);
            self.in_flight_expanded.fetch_add(1, Ordering::AcqRel);

            crate::runtime::spawn(async move {
                let outer = CancelToken::new();

                match action {
                    RefreshExpandedAction::LoadLog {
                        check,
                        generation,
                        cancel,
                    } => {
                        engine
                            .run_load_log(
                                check,
                                task_client,
                                None,
                                false,
                                generation,
                                cancel,
                                None,
                                &outer,
                            )
                            .await;
                    }

                    RefreshExpandedAction::LoadSteps {
                        check,
                        generation,
                        cancel,
                    } => {
                        engine
                            .run_load_steps(
                                check,
                                task_client,
                                None,
                                false,
                                generation,
                                cancel,
                                None,
                                &outer,
                            )
                            .await;
                    }
                }

                if engine.in_flight_expanded.fetch_sub(1, Ordering::AcqRel) == 1 {
                    engine.expanded_drained.notify_waiters();
                }
            });
        }
    }

    /// 读取单项检查日志并按代次与展开状态写回分块结果。
    #[allow(clippy::too_many_arguments)]
    async fn run_load_log(
        &self,
        check: PullRequestCheck,
        client: Arc<HostingClient>,
        repository: Option<EngineRepositoryLocation>,
        records_activity: bool,
        generation: u64,
        cancel: Arc<CancelToken>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) {
        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &cancel);

        let token = if records_activity {
            activity_sink.as_ref().map(|sink| {
                sink.begin(
                    OperationDescriptor::Hosting(HostingOperationKind::LoadCheckLog),
                    repository.clone(),
                )
            })
        } else {
            None
        };

        let result = client.log(&check, combined_cancel.clone()).await;

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        if let (Some(sink), Some(tok)) = (activity_sink.as_ref(), token) {
            match &result {
                Ok(_) => sink.finish(tok, false, None),
                Err(HostingError::Cancelled) => sink.finish(tok, true, None),
                Err(error) => sink.finish(
                    tok,
                    false,
                    Some(hosting_error_to_core_failure(error, repository)),
                ),
            }
        }

        let revision_to_emit = {
            let mut guard = self.inner.lock().expect("checks engine lock poisoned");

            // 仅当任务映射仍指向本次令牌时清除在途登记，避免误清更新的一轮任务。
            let removed_in_flight = if guard
                .log_cancels
                .get(&check.id)
                .is_some_and(|current| Arc::ptr_eq(current, &cancel))
            {
                guard.log_cancels.remove(&check.id);
                true
            } else {
                false
            };

            if combined_cancel.is_cancelled()
                || guard.selection_generation != generation
                || !guard.expanded_checks.contains(&check.id)
            {
                removed_in_flight.then(|| bump_revision_locked(&mut guard))
            } else {
                match result {
                    Ok(log) => {
                        let lines = log.map(|entry| entry.lines).unwrap_or_default();
                        guard
                            .logs
                            .insert(check.id.clone(), Self::chunks_of_lines(&lines));
                        guard.log_failures.remove(&check.id);

                        // 完整日志到达后释放对应的作业步骤缓存。
                        guard.steps.remove(&check.id);
                        guard.step_failures.remove(&check.id);

                        Some(bump_revision_locked(&mut guard))
                    }

                    Err(HostingError::Cancelled) => {
                        removed_in_flight.then(|| bump_revision_locked(&mut guard))
                    }

                    Err(error) => {
                        if records_activity || !guard.logs.contains_key(&check.id) {
                            guard.log_failures.insert(
                                check.id.clone(),
                                hosting_error_to_core_failure(&error, None),
                            );
                            Some(bump_revision_locked(&mut guard))
                        } else {
                            removed_in_flight.then(|| bump_revision_locked(&mut guard))
                        }
                    }
                }
            }
        };

        if let Some(revision) = revision_to_emit {
            self.emit(revision);
        }
    }

    /// 读取单项 GitHub Actions 作业步骤并按代次与展开状态写回结果。
    #[allow(clippy::too_many_arguments)]
    async fn run_load_steps(
        &self,
        check: PullRequestCheck,
        client: Arc<HostingClient>,
        repository: Option<EngineRepositoryLocation>,
        records_activity: bool,
        generation: u64,
        cancel: Arc<CancelToken>,
        activity_sink: Option<Arc<dyn PrActivitySink>>,
        outer_cancel: &CancelToken,
    ) {
        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &cancel);

        let token = if records_activity {
            activity_sink.as_ref().map(|sink| {
                sink.begin(
                    OperationDescriptor::Hosting(HostingOperationKind::LoadCheckSteps),
                    repository.clone(),
                )
            })
        } else {
            None
        };

        let result = client.steps(&check, combined_cancel.clone()).await;

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        if let (Some(sink), Some(tok)) = (activity_sink.as_ref(), token) {
            match &result {
                Ok(_) => sink.finish(tok, false, None),
                Err(HostingError::Cancelled) => sink.finish(tok, true, None),
                Err(error) => sink.finish(
                    tok,
                    false,
                    Some(hosting_error_to_core_failure(error, repository)),
                ),
            }
        }

        let revision_to_emit = {
            let mut guard = self.inner.lock().expect("checks engine lock poisoned");

            let removed_in_flight = if guard
                .step_cancels
                .get(&check.id)
                .is_some_and(|current| Arc::ptr_eq(current, &cancel))
            {
                guard.step_cancels.remove(&check.id);
                true
            } else {
                false
            };

            if combined_cancel.is_cancelled()
                || guard.selection_generation != generation
                || !guard.expanded_checks.contains(&check.id)
            {
                removed_in_flight.then(|| bump_revision_locked(&mut guard))
            } else {
                match result {
                    Ok(progress) => {
                        guard
                            .steps
                            .insert(check.id.clone(), progress.unwrap_or_default());
                        guard.step_failures.remove(&check.id);
                        Some(bump_revision_locked(&mut guard))
                    }

                    Err(HostingError::Cancelled) => {
                        removed_in_flight.then(|| bump_revision_locked(&mut guard))
                    }

                    Err(error) => {
                        if !guard.steps.contains_key(&check.id) {
                            guard.step_failures.insert(
                                check.id.clone(),
                                hosting_error_to_core_failure(&error, None),
                            );
                            Some(bump_revision_locked(&mut guard))
                        } else {
                            removed_in_flight.then(|| bump_revision_locked(&mut guard))
                        }
                    }
                }
            }
        };

        if let Some(revision) = revision_to_emit {
            self.emit(revision);
        }
    }

    /// 锁外触发事件通知回调与全部已注册变更监听器。
    fn emit(&self, revision: u64) {
        if let Some(sink) = &self.event_sink {
            sink(revision);
        }

        let listeners: Vec<PullRequestChecksEventSink> = self
            .listeners
            .lock()
            .expect("checks listeners lock poisoned")
            .1
            .values()
            .cloned()
            .collect();

        for listener in listeners {
            listener(revision);
        }
    }
}

impl Default for PullRequestChecksStateEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// 递增状态修订号并返回最新值。
fn bump_revision_locked(guard: &mut ChecksInner) -> u64 {
    guard.revision = guard.revision.saturating_add(1);
    guard.revision
}

/// 持锁收起单项检查并收集需要取消的在途令牌。
fn collapse_locked(
    guard: &mut ChecksInner,
    check_id: &str,
    cancels: &mut Vec<Arc<CancelToken>>,
) -> bool {
    let mut changed = guard.expanded_checks.remove(check_id);

    if let Some(cancel) = guard.log_cancels.remove(check_id) {
        cancels.push(cancel);
        changed = true;
    }

    if let Some(cancel) = guard.step_cancels.remove(check_id) {
        cancels.push(cancel);
        changed = true;
    }

    changed |= guard.logs.remove(check_id).is_some();
    changed |= guard.log_failures.remove(check_id).is_some();
    changed |= guard.steps.remove(check_id).is_some();
    changed |= guard.step_failures.remove(check_id).is_some();

    changed
}

/// 持锁清空所选请求的全部状态，先递增选择代次再逐项收起展开项。
fn clear_selected_locked(guard: &mut ChecksInner, cancels: &mut Vec<Arc<CancelToken>>) {
    guard.selection_generation = guard.selection_generation.saturating_add(1);
    guard.watch_id = guard.watch_id.saturating_add(1);

    if let Some(cancel) = guard.watch_cancel.take() {
        cancels.push(cancel);
    }

    guard.selected = None;
    guard.failure = None;

    let expanded_ids: Vec<String> = guard.expanded_checks.iter().cloned().collect();

    for id in expanded_ids {
        collapse_locked(guard, &id, cancels);
    }

    for (_, cancel) in guard.log_cancels.drain() {
        cancels.push(cancel);
    }

    for (_, cancel) in guard.step_cancels.drain() {
        cancels.push(cancel);
    }
}

/// 在持锁状态下规划一轮刷新后的展开项收起与静默刷新动作。
fn plan_refresh_expanded_locked(
    guard: &mut ChecksInner,
    previous: Option<&PullRequestChecks>,
    current: &PullRequestChecks,
    generation: u64,
) -> (Vec<Arc<CancelToken>>, Vec<RefreshExpandedAction>) {
    let mut cancels_to_abort = Vec::new();
    let mut actions = Vec::new();

    let expandable_ids: HashSet<&str> = current
        .items
        .iter()
        .filter(|item| item.is_expandable())
        .map(|item| item.id.as_str())
        .collect();

    let stale_ids: Vec<String> = guard
        .expanded_checks
        .iter()
        .filter(|id| !expandable_ids.contains(id.as_str()))
        .cloned()
        .collect();

    for stale_id in stale_ids {
        collapse_locked(guard, &stale_id, &mut cancels_to_abort);
    }

    let Some(previous) = previous else {
        return (cancels_to_abort, actions);
    };

    for check in &current.items {
        if !guard.expanded_checks.contains(&check.id) {
            continue;
        }

        if check.log_path.is_some() {
            // GitHub Actions 作业结束后取消在途步骤读取，保留展开状态并自动切到完整日志。
            if let Some(step_cancel) = guard.step_cancels.remove(&check.id) {
                cancels_to_abort.push(step_cancel);
            }

            let before = previous.items.iter().find(|item| item.id == check.id);
            let log_path_changed = before.map(|b| &b.log_path) != Some(&check.log_path);
            let state_changed = before.map(|b| b.state) != Some(check.state);

            if log_path_changed || state_changed || check.state.is_active() {
                let next_cancel = Arc::new(CancelToken::new());

                if let Some(old_log_cancel) = guard
                    .log_cancels
                    .insert(check.id.clone(), Arc::clone(&next_cancel))
                {
                    cancels_to_abort.push(old_log_cancel);
                }

                guard.log_failures.remove(&check.id);

                actions.push(RefreshExpandedAction::LoadLog {
                    check: check.clone(),
                    generation,
                    cancel: next_cancel,
                });
            }
        } else if !guard.step_cancels.contains_key(&check.id) {
            let next_cancel = Arc::new(CancelToken::new());
            guard
                .step_cancels
                .insert(check.id.clone(), Arc::clone(&next_cancel));

            actions.push(RefreshExpandedAction::LoadSteps {
                check: check.clone(),
                generation,
                cancel: next_cancel,
            });
        }
    }

    (cancels_to_abort, actions)
}
