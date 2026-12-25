//! 仓库后台自动获取调度状态机的 UniFFI 导出层。

use std::sync::Arc;

use spooky_core::engine::auto_fetch::{AutoFetchCheckPlan, AutoFetchEngine};
use spooky_core::engine::hosting_accounts::ClockFn;

use crate::git::FfiGitRunner;
use crate::runtime::FfiCancelToken;

use super::FfiEngineRepositoryLocation;
use super::hosting_credentials::FfiEngineClock;
use super::repository_handle::FfiRepositoryEngineHandle;
use super::settings_bookmarks::{FfiEngineSettings, FfiEngineSettingsStore};

/// 一次周期检查调度裁决结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiAutoFetchCheckPlan {
    /// 不满足前提条件，本次跳过。
    Skip,

    /// 进入仓库触发但快照或连接尚未就绪，保留待执行状态等待下一拍。
    DeferredUntilReady,

    /// 已筛出到期远端候选名单，交由外层过滤并逐一入队获取。
    Candidates {
        /// 本次检查锁定的仓库位置。
        repository: FfiEngineRepositoryLocation,

        /// 尚未获取或已超过间隔的到期远端名单。
        due_remotes: Vec<String>,

        /// 本机仓库须校验远端地址含可解析主机，远端仓库交由服务器 Git 处理。
        requires_host: bool,

        /// 本次是否由进入仓库视图触发。
        entering: bool,
    },
}

impl From<AutoFetchCheckPlan> for FfiAutoFetchCheckPlan {
    fn from(value: AutoFetchCheckPlan) -> Self {
        match value {
            AutoFetchCheckPlan::Skip => Self::Skip,
            AutoFetchCheckPlan::DeferredUntilReady => Self::DeferredUntilReady,
            AutoFetchCheckPlan::Candidates {
                repository,
                due_remotes,
                requires_host,
                entering,
            } => Self::Candidates {
                repository: repository.into(),
                due_remotes,
                requires_host,
                entering,
            },
        }
    }
}

/// 跨平台无头自动获取调度状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiAutoFetchEngine {
    /// 底层自动获取调度状态机。
    inner: Arc<AutoFetchEngine>,
}

#[uniffi::export]
impl FfiAutoFetchEngine {
    /// 构造自动获取调度状态机；不传 `clock` 时默认读取系统 Unix 时间。
    #[uniffi::constructor]
    pub fn new(
        handle: Arc<FfiRepositoryEngineHandle>,
        settings: Arc<FfiEngineSettingsStore>,
        clock: Option<Box<dyn FfiEngineClock>>,
    ) -> Arc<Self> {
        let clock_fn: ClockFn = match clock {
            Some(clk) => Arc::new(move || clk.now_epoch_secs()),

            None => Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs_f64())
                    .unwrap_or(0.0)
            }),
        };

        Arc::new(Self {
            inner: AutoFetchEngine::new(
                Arc::clone(handle.inner()),
                Arc::clone(settings.inner()),
                clock_fn,
            ),
        })
    }

    /// 读取当前持久化配置中的自动获取间隔（秒）。
    pub fn interval(&self) -> i64 {
        self.inner.interval()
    }

    /// 读取当前持久化配置中的“进入仓库视图时获取”开关。
    pub fn fetches_on_enter(&self) -> bool {
        self.inner.fetches_on_enter()
    }

    /// 返回下一次计划检查的 Unix 秒时间戳。
    pub fn next_check(&self) -> Option<f64> {
        self.inner.next_check()
    }

    /// 返回当前是否仍有待执行的进入获取请求。
    pub fn is_pending_enter_fetch(&self) -> bool {
        self.inner.is_pending_enter_fetch()
    }

    /// 返回调度器是否已启动。
    pub fn is_started(&self) -> bool {
        self.inner.is_started()
    }

    /// 返回当前是否正在进行检查。
    pub fn is_checking(&self) -> bool {
        self.inner.is_checking()
    }

    /// 标记或清除检查进行中状态。
    pub fn set_checking(&self, checking: bool) {
        self.inner.set_checking(checking);
    }

    /// 启动调度并订阅配置变更。
    pub fn start(&self) {
        self.inner.start();
    }

    /// 停止调度并退订配置变更。
    pub fn stop(&self) {
        self.inner.stop();
    }

    /// 进入仓库视图时安排进入获取或回退为周期重新计时。
    pub fn entered(&self) {
        self.inner.entered();
    }

    /// 从当前时刻起重新计时（10 秒后检查，间隔为 `0` 时停止）。
    pub fn restart(&self) {
        self.inner.restart();
    }

    /// 暂停周期检查与待执行进入获取。
    pub fn pause(&self) {
        self.inner.pause();
    }

    /// 显式推送运行配置快照变化给调度状态机。
    pub fn on_settings_changed(&self, snapshot: FfiEngineSettings) {
        self.inner.on_settings_changed(snapshot.into());
    }

    /// 判定在 `now_unix_secs` 时刻是否到期且未处于检查重入中。
    pub fn is_due(&self, now_unix_secs: f64) -> bool {
        self.inner.is_due(now_unix_secs)
    }

    /// 在指定时刻评估本次自动获取检查条件并筛出到期远端。
    pub fn prepare_check(
        &self,
        now_unix_secs: f64,
        shows_repository: bool,
        is_network_available: bool,
    ) -> FfiAutoFetchCheckPlan {
        self.inner
            .prepare_check(now_unix_secs, shows_repository, is_network_available)
            .into()
    }

    /// 异步过滤 `skipFetchAll` 及本机仓库中无主机地址的远端。
    pub async fn filter_targets(
        &self,
        runner: Arc<FfiGitRunner>,
        due_remotes: Vec<String>,
        requires_host: bool,
        cancel_token: Option<Arc<FfiCancelToken>>,
    ) -> Vec<String> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.map(|token| token.inner()).unwrap_or_default();

        spooky_core::runtime::spawn(async move {
            engine
                .filter_targets_with_cancel(&core_runner, &due_remotes, requires_host, cancel)
                .await
        })
        .await
        .unwrap_or_default()
    }

    /// 逐远端入队前复核是否允许继续获取下一个远端。
    pub fn can_continue_step(
        &self,
        expected_repository: FfiEngineRepositoryLocation,
        entering: bool,
        shows_repository: bool,
    ) -> bool {
        self.inner
            .can_continue_step(&expected_repository.into(), entering, shows_repository)
    }
}
