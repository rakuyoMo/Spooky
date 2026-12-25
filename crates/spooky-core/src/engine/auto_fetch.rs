//! 仓库后台自动获取调度状态机：进入时获取、周期检查、配置变更重排、目标筛选与让路控制。

use std::sync::{Arc, Mutex, Weak};

use crate::git::GitRunner;
use crate::runtime::CancelToken;
use crate::sync;

use super::hosting_accounts::ClockFn;
use super::repository_handle::RepositoryEngineHandle;
use super::settings::{EngineSettings, EngineSettingsStore};
use super::storage::RemoteFetchTimesEngine;
use super::wire::EngineRepositoryLocation;

/// 开始或重新计时后首次周期检查的延迟（秒）。
pub const INITIAL_DELAY_SECS: f64 = 10.0;

/// 周期检查之间的固定检查间隔（秒）；各远端是否到期仍按用户设置间隔判定。
pub const CHECK_INTERVAL_SECS: f64 = 160.0;

/// 一次周期检查的调度裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoFetchCheckPlan {
    /// 不满足前提条件，本次跳过获取。
    Skip,

    /// 进入仓库触发但引用快照尚未读出或仓库暂不可写，保留待执行状态等待下一拍。
    DeferredUntilReady,

    /// 已筛出到期远端候选名单，交由外层过滤并逐一入队获取。
    Candidates {
        /// 本次检查锁定的仓库位置。
        repository: EngineRepositoryLocation,

        /// 尚未获取或已超过间隔的到期远端名单。
        due_remotes: Vec<String>,

        /// 本机仓库须校验远端地址含可解析主机，远端仓库交由服务器 Git 处理。
        requires_host: bool,

        /// 本次是否由进入仓库视图触发（忽略上次获取时间）。
        entering: bool,
    },
}

/// 受互斥锁保护的自动获取调度内部状态。
#[derive(Default)]
struct AutoFetchState {
    /// 调度器是否处于启动状态。
    is_started: bool,

    /// 下一次检查的 Unix 秒时间戳；暂停或 `Never` 且无待执行进入获取时为 `None`。
    next_check: Option<f64>,

    /// 进入仓库视图后是否待执行一次忽略间隔的获取。
    is_pending_enter_fetch: bool,

    /// 上次安排计时时采用的自动获取间隔。
    scheduled_interval: Option<i64>,

    /// 当前是否正在执行检查，防止定时循环重入。
    is_checking: bool,

    /// 配置存储变更订阅句柄。
    settings_sub: u64,
}

/// 跨平台无头自动获取调度状态机。
pub struct AutoFetchEngine {
    /// 关联的仓库无头句柄。
    handle: Arc<RepositoryEngineHandle>,

    /// 应用级运行配置存储。
    settings: Arc<EngineSettingsStore>,

    /// 可控时钟函数（返回 Unix 秒）。
    clock: ClockFn,

    /// 弱自引用，供配置变更订阅回调安全升级。
    self_weak: Weak<AutoFetchEngine>,

    /// 受互斥锁保护的内部调度状态。
    state: Mutex<AutoFetchState>,
}

impl AutoFetchEngine {
    /// 创建自动获取调度状态机；外部须显式调用 `start()` 启用配置订阅与首次计时。
    pub fn new(
        handle: Arc<RepositoryEngineHandle>,
        settings: Arc<EngineSettingsStore>,
        clock: ClockFn,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak| Self {
            handle,
            settings,
            clock,
            self_weak: weak.clone(),
            state: Mutex::new(AutoFetchState::default()),
        })
    }

    /// 读取当前持久化配置中的自动获取间隔（秒）；`0` 表示仅手动获取。
    pub fn interval(&self) -> i64 {
        EngineSettings::load_auto_fetch_interval(self.settings.persistence().as_ref())
    }

    /// 读取当前持久化配置中的“进入仓库视图时获取”开关。
    pub fn fetches_on_enter(&self) -> bool {
        EngineSettings::load_fetches_on_enter(self.settings.persistence().as_ref())
    }

    /// 返回下一次计划检查的 Unix 秒时间戳。
    pub fn next_check(&self) -> Option<f64> {
        self.state
            .lock()
            .expect("auto fetch lock poisoned")
            .next_check
    }

    /// 返回当前是否仍有待执行的进入获取请求。
    pub fn is_pending_enter_fetch(&self) -> bool {
        self.state
            .lock()
            .expect("auto fetch lock poisoned")
            .is_pending_enter_fetch
    }

    /// 返回调度器是否已启动。
    pub fn is_started(&self) -> bool {
        self.state
            .lock()
            .expect("auto fetch lock poisoned")
            .is_started
    }

    /// 返回当前是否正在进行检查。
    pub fn is_checking(&self) -> bool {
        self.state
            .lock()
            .expect("auto fetch lock poisoned")
            .is_checking
    }

    /// 标记或清除检查进行中状态。
    pub fn set_checking(&self, checking: bool) {
        self.state
            .lock()
            .expect("auto fetch lock poisoned")
            .is_checking = checking;
    }

    /// 启动调度：先清理旧订阅，再订阅配置变更并从 10 秒延迟重新开始计时。
    pub fn start(&self) {
        self.stop();

        let weak = self.self_weak.clone();
        let sub_id = self.settings.subscribe(Arc::new(move |snapshot| {
            if let Some(this) = weak.upgrade() {
                this.on_settings_changed(snapshot);
            }
        }));

        {
            let mut guard = self.state.lock().expect("auto fetch lock poisoned");
            guard.is_started = true;
            guard.settings_sub = sub_id;
        }

        self.restart();
    }

    /// 停止调度：退订配置变更，清空下一次检查时刻与进入获取标记。
    pub fn stop(&self) {
        let sub_id = {
            let mut guard = self.state.lock().expect("auto fetch lock poisoned");
            guard.is_started = false;
            guard.next_check = None;
            guard.is_pending_enter_fetch = false;
            std::mem::take(&mut guard.settings_sub)
        };

        self.settings.unsubscribe(sub_id);
    }

    /// 进入仓库视图：开启进入获取时立即安排一次忽略间隔检查，否则退回周期重新计时。
    pub fn entered(&self) {
        if !self.fetches_on_enter() {
            self.restart();
            return;
        }

        let interval = self.interval();
        let now = (self.clock)();

        let mut guard = self.state.lock().expect("auto fetch lock poisoned");
        guard.scheduled_interval = Some(interval);
        guard.is_pending_enter_fetch = true;
        guard.next_check = Some(now);
    }

    /// 从当前时刻起重新计时：周期大于 `0` 时 10 秒后检查，`0`（Never）时停止排期。
    pub fn restart(&self) {
        let interval = self.interval();
        let now = (self.clock)();
        self.restart_at(now, interval);
    }

    /// 暂停周期检查与待执行进入获取（如挂起 sheet 或切换到仓库管理页面）。
    pub fn pause(&self) {
        let mut guard = self.state.lock().expect("auto fetch lock poisoned");
        guard.next_check = None;
        guard.is_pending_enter_fetch = false;
    }

    /// 响应运行配置快照变化：关闭进入获取时立即取消待执行进入获取；仅改间隔时保留已安排的进入获取。
    pub fn on_settings_changed(&self, snapshot: EngineSettings) {
        let action = {
            let mut guard = self.state.lock().expect("auto fetch lock poisoned");

            if !guard.is_started {
                return;
            }

            if guard.is_pending_enter_fetch && !snapshot.fetches_on_enter {
                Some(snapshot.auto_fetch_interval)
            } else if Some(snapshot.auto_fetch_interval) != guard.scheduled_interval {
                if guard.is_pending_enter_fetch {
                    guard.scheduled_interval = Some(snapshot.auto_fetch_interval);
                    None
                } else {
                    Some(snapshot.auto_fetch_interval)
                }
            } else {
                None
            }
        };

        if let Some(interval) = action {
            let now = (self.clock)();
            self.restart_at(now, interval);
        }
    }

    /// 判定在 `now` 时刻是否到期且当前未处于检查重入中。
    pub fn is_due(&self, now: f64) -> bool {
        let guard = self.state.lock().expect("auto fetch lock poisoned");
        !guard.is_checking && guard.next_check.is_some_and(|due| now >= due)
    }

    /// 在指定时刻评估本次自动获取检查的前置条件、推进下一次检查时刻并筛出到期远端。
    pub fn prepare_check(
        &self,
        now_unix_secs: f64,
        shows_repository: bool,
        is_network_available: bool,
    ) -> AutoFetchCheckPlan {
        let fetches_on_enter = self.fetches_on_enter();
        let interval = self.interval();

        let pending_enter = {
            self.state
                .lock()
                .expect("auto fetch lock poisoned")
                .is_pending_enter_fetch
        };

        if pending_enter && !fetches_on_enter {
            self.restart_at(now_unix_secs, interval);
            return AutoFetchCheckPlan::Skip;
        }

        let entering = pending_enter;
        let repository = self.handle.location();

        if !(entering || interval > 0) || !shows_repository || repository.is_none() {
            let mut guard = self.state.lock().expect("auto fetch lock poisoned");
            guard.is_pending_enter_fetch = false;
            guard.next_check = if interval > 0 {
                Some(now_unix_secs + CHECK_INTERVAL_SECS)
            } else {
                None
            };

            return AutoFetchCheckPlan::Skip;
        }

        // 进入仓库时首次刷新或服务器连接尚未完成，保留待执行状态等待下一拍。
        if entering && (!self.handle.is_reference_snapshot_loaded() || !self.handle.can_write()) {
            return AutoFetchCheckPlan::DeferredUntilReady;
        }

        {
            let mut guard = self.state.lock().expect("auto fetch lock poisoned");
            guard.is_pending_enter_fetch = false;
            guard.next_check = if interval > 0 {
                Some(now_unix_secs + CHECK_INTERVAL_SECS)
            } else {
                None
            };
        }

        if !self.handle.can_fetch() || !self.handle.is_write_queue_idle() {
            return AutoFetchCheckPlan::Skip;
        }

        let Some(repository) = repository else {
            return AutoFetchCheckPlan::Skip;
        };

        let remotes = self.handle.reference_summary().remote_names;
        let due_remotes = RemoteFetchTimesEngine::due_remotes(
            &remotes,
            &repository,
            now_unix_secs,
            interval,
            entering,
            self.settings.persistence().as_ref(),
        );

        let is_local = repository.host().is_none();

        if due_remotes.is_empty() || (is_local && !is_network_available) {
            return AutoFetchCheckPlan::Skip;
        }

        AutoFetchCheckPlan::Candidates {
            repository,
            due_remotes,
            requires_host: is_local,
            entering,
        }
    }

    /// 过滤配置了 `skipFetchAll` 及本机仓库中无主机地址（本地路径、`file://`）的远端。
    pub async fn filter_targets(
        &self,
        runner: &GitRunner,
        due_remotes: &[String],
        requires_host: bool,
    ) -> Vec<String> {
        self.filter_targets_with_cancel(runner, due_remotes, requires_host, CancelToken::new())
            .await
    }

    /// 带显式取消令牌的目标过滤实现。
    pub async fn filter_targets_with_cancel(
        &self,
        runner: &GitRunner,
        due_remotes: &[String],
        requires_host: bool,
        cancel: CancelToken,
    ) -> Vec<String> {
        sync::auto_fetch_targets(runner, due_remotes, requires_host, cancel)
            .await
            .unwrap_or_default()
    }

    /// 逐远端入队前复核条件：关闭进入获取、切换仓库、不再显示仓库或写队列非空（用户写入 / 让路）时停止后续远端。
    pub fn can_continue_step(
        &self,
        expected_repository: &EngineRepositoryLocation,
        entering: bool,
        shows_repository: bool,
    ) -> bool {
        (!entering || self.fetches_on_enter())
            && self.handle.location().as_ref() == Some(expected_repository)
            && shows_repository
            && self.handle.is_write_queue_idle()
    }

    /// 在指定基准时刻与间隔下重新排期下一次检查。
    fn restart_at(&self, now_unix_secs: f64, interval: i64) {
        let mut guard = self.state.lock().expect("auto fetch lock poisoned");
        guard.scheduled_interval = Some(interval);
        guard.is_pending_enter_fetch = false;
        guard.next_check = if interval > 0 {
            Some(now_unix_secs + INITIAL_DELAY_SECS)
        } else {
            None
        };
    }
}

impl Drop for AutoFetchEngine {
    fn drop(&mut self) {
        let sub_id = {
            let mut guard = self.state.lock().expect("auto fetch lock poisoned");
            std::mem::take(&mut guard.settings_sub)
        };

        self.settings.unsubscribe(sub_id);
    }
}
