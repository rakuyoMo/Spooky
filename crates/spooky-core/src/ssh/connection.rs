//! 跨平台 SSH 连接状态机、运行时注册表、重连核对与全套远端操作接口。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(all(test, unix))]
use tokio::sync::Notify;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep};

use crate::callback::{CallbackCore, CallbackHandler, CallbackRequest};
use crate::foundation::SecretBytes;
use crate::foundation::crypto::random_bytes;
use crate::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic,
};
use crate::process::{
    DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, EnvOverride, OutputMode, ProcessEnvironment,
};
use crate::runtime::CancelToken;
use crate::working_copy::parse_status;

use super::channel::{ChannelError, ChannelOutputSink, SshChannel, SshChannelSpawn, SshStdin};
use super::config::{
    build_callback_options, build_remote_shell_command, build_ssh_options, default_ssh_executable,
    global_git_options, validate_location,
};
use super::protocol::{OutputFilter, OutputRedactor, parse_file_records, parse_remote_references};
use super::quota::{QuotaCancelled, SshQuotaPool};
use super::scripts::{
    HOST_STEPS, HealthCheck, HealthStep, REPOSITORY_STEPS, build_deploy_script,
    build_health_check_script, is_supported_git_version, parse_git_executable, parse_git_version,
    parse_host_environment,
};
use super::{
    DEFAULT_HEARTBEAT_TOLERANCE_SECS, DEFAULT_OPERATION_RETENTION_SECS,
    DESTINATION_EXISTS_EXIT_CODE, FILE_MISSING_EXIT_CODE, RemoteCommandResult, RemoteFileRecord,
    RemoteHostEnvironment, RemoteRecoverySnapshot, RemoteRepositoryInfo, SshConfig,
    SshConnectionState, SshError, SshErrorKind, SshOperationError, WrapperBundle,
};

/// 连接诊断日志使用的固定类别名称。
const DIAGNOSTIC_CATEGORY: &str = "RemoteConnection";

/// 后台空闲回收监控任务的轮询间隔。
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// 包装器 `run` 与 `CANCEL` 帧允许的最大宽限秒数。
const MAX_CANCELLATION_GRACE_SECS: u64 = 30;

/// 连接状态变更观察者接口。
pub trait SshStateObserver: Send + Sync {
    /// 当连接生命周期状态发生变化或初次订阅时接收最新状态。
    fn on_state_changed(&self, state: SshConnectionState);
}

/// 远端操作执行期间产生的实时流式事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshOperationEvent {
    /// 命令已取得执行槽并开始在通道上执行。
    Started,

    /// 已脱敏的标准输出分片。
    Stdout(Vec<u8>),

    /// 已剥离完成帧并脱敏的标准错误分片。
    Stderr(Vec<u8>),
}

/// 远端操作实时事件接收端。
pub trait SshOperationSink: Send + Sync {
    /// 接收一条实时操作状态或输出事件。
    fn on_event(&self, event: SshOperationEvent);
}

/// 在主机作用域下执行的远端命令形式（无固定工作区路径）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshHostCommand {
    /// Git 子命令及其参数，自动附加全局选项与通道回调配置。
    Git(Vec<String>),

    /// 其它远端程序，首元素为可执行文件路径或名称。
    Program(Vec<String>),
}

impl SshHostCommand {
    /// 返回记入命令结果与脱敏器的业务参数列表。
    fn result_arguments(&self) -> &[String] {
        match self {
            Self::Git(args) | Self::Program(args) => args,
        }
    }
}

/// 跨连接共享配置、配额池与规范工作区注册表的 SSH 运行时管理器。
pub struct SshRuntime {
    /// 跨主机与仓库共享的并发配额池。
    quota: SshQuotaPool,

    /// 随连接按需部署或校验复用的远端包装器资源包。
    wrapper: WrapperBundle,

    /// 本机启动 `ssh` 进程时附加的动态环境变量覆盖列表。
    local_ssh_overrides: RwLock<Vec<(String, String)>>,

    /// 托管服务配置的 HTTPS 凭据作用域前缀列表。
    credential_scopes: RwLock<Vec<String>>,

    /// 规范工作区连接弱引用表（`<host>\0<path> -> Weak<SshConnection>`）。
    connections: Mutex<HashMap<String, Weak<SshConnection>>>,

    /// 已创建的全部工作区连接弱引用列表，供 `close_all` 统一关闭尚未完成规范登记的连接。
    tracked_connections: Mutex<Vec<Weak<SshConnection>>>,

    /// 主机作用域连接弱引用表（`host -> Weak<SshConnection>`）。
    hosts: Mutex<HashMap<String, Weak<SshConnection>>>,
}

impl fmt::Debug for SshRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SshRuntime")
            .field("wrapper_filename", &self.wrapper.filename)
            .finish()
    }
}

impl SshRuntime {
    /// 使用默认并发配额池创建新的 SSH 运行时管理器。
    pub fn new(wrapper: WrapperBundle) -> Self {
        Self::with_quota(wrapper, SshQuotaPool::new())
    }

    /// 使用指定的并发配额池创建 SSH 运行时管理器。
    pub fn with_quota(wrapper: WrapperBundle, quota: SshQuotaPool) -> Self {
        Self {
            quota,
            wrapper,
            local_ssh_overrides: RwLock::new(Vec::new()),
            credential_scopes: RwLock::new(Vec::new()),
            connections: Mutex::new(HashMap::new()),
            tracked_connections: Mutex::new(Vec::new()),
            hosts: Mutex::new(HashMap::new()),
        }
    }

    /// 返回共享并发配额池引用。
    pub fn quota(&self) -> &SshQuotaPool {
        &self.quota
    }

    /// 返回当前运行时管理的包装器资源包引用。
    pub fn wrapper(&self) -> &WrapperBundle {
        &self.wrapper
    }

    /// 更新本机 `ssh` 子进程环境变量覆盖列表。
    pub fn set_local_ssh_overrides(&self, overrides: Vec<(String, String)>) {
        if let Ok(mut guard) = self.local_ssh_overrides.write() {
            *guard = overrides;
        }
    }

    /// 读取本机 `ssh` 子进程环境变量覆盖列表快照。
    pub fn local_ssh_overrides(&self) -> Vec<(String, String)> {
        self.local_ssh_overrides
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 更新托管服务凭据作用域前缀列表。
    pub fn set_credential_scopes(&self, scopes: Vec<String>) {
        if let Ok(mut guard) = self.credential_scopes.write() {
            *guard = scopes;
        }
    }

    /// 读取托管服务凭据作用域前缀列表快照。
    pub fn credential_scopes(&self) -> Vec<String> {
        self.credential_scopes
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 创建指定远端工作区路径的 `SshConnection`；共享规范会话在体检成功后才按根路径登记。
    pub fn connection(
        self: &Arc<Self>,
        host: impl Into<String>,
        path: impl Into<String>,
        config: SshConfig,
    ) -> Arc<SshConnection> {
        let host = host.into();
        let path = path.into();
        let conn = SshConnection::new_internal(host, path, false, config, Arc::clone(self));

        // 仅登记弱引用以便 `close_all` 回收尚未完成体检的连接，共享规范表待解析出仓库根路径后再写入。
        let mut tracked = lock_mutex(&self.tracked_connections);
        tracked.retain(|weak| weak.strong_count() > 0);
        tracked.push(Arc::downgrade(&conn));
        conn
    }

    /// 获取或创建指定远端主机别名的高阶主机作用域 `SshConnection`。
    pub fn host_connection(
        self: &Arc<Self>,
        host: impl Into<String>,
        config: SshConfig,
    ) -> Arc<SshConnection> {
        let host = host.into();

        let mut table = lock_mutex(&self.hosts);
        prune_dead_weak(&mut table);

        if let Some(existing) = table.get(&host).and_then(Weak::upgrade) {
            return existing;
        }

        let conn = SshConnection::new_internal(
            host.clone(),
            String::new(),
            true,
            config,
            Arc::clone(self),
        );
        table.insert(host, Arc::downgrade(&conn));
        conn
    }

    /// 关闭当前运行时仍存活的全部工作区与主机连接。
    pub async fn close_all(&self) {
        let mut unique: Vec<Arc<SshConnection>> = Vec::new();

        {
            let mut conns = lock_mutex(&self.connections);

            for weak in conns.values() {
                if let Some(conn) = weak.upgrade()
                    && !unique.iter().any(|item| Arc::ptr_eq(item, &conn))
                {
                    unique.push(conn);
                }
            }

            conns.clear();
        }

        {
            let mut tracked = lock_mutex(&self.tracked_connections);

            for weak in tracked.drain(..) {
                if let Some(conn) = weak.upgrade()
                    && !unique.iter().any(|item| Arc::ptr_eq(item, &conn))
                {
                    unique.push(conn);
                }
            }
        }

        {
            let mut hosts = lock_mutex(&self.hosts);

            for weak in hosts.values() {
                if let Some(conn) = weak.upgrade()
                    && !unique.iter().any(|item| Arc::ptr_eq(item, &conn))
                {
                    unique.push(conn);
                }
            }

            hosts.clear();
        }

        for conn in unique {
            conn.close().await;
        }
    }

    /// 体检解析出规范根路径后登记或查找已有规范工作区连接。
    fn register_canonical(
        &self,
        host: &str,
        canonical_path: &str,
        requested_path: &str,
        connection: &Arc<SshConnection>,
    ) -> Option<Arc<SshConnection>> {
        let canonical_key = SshQuotaPool::repo_key(host, canonical_path);
        let requested_key = SshQuotaPool::repo_key(host, requested_path);

        let mut table = lock_mutex(&self.connections);
        prune_dead_weak(&mut table);

        if let Some(existing) = table.get(&canonical_key).and_then(Weak::upgrade)
            && !Arc::ptr_eq(&existing, connection)
        {
            table.insert(requested_key, Arc::downgrade(&existing));
            return Some(existing);
        }

        table.insert(canonical_key, Arc::downgrade(connection));
        None
    }
}

/// 包装动态更新回调处理器的线程安全适配器，支持连接建立前后随时替换处理器。
#[derive(Default)]
struct DynamicCallbackHandler {
    /// 上层安装的回调处理器槽位。
    inner: RwLock<Option<Arc<dyn CallbackHandler>>>,
}

impl DynamicCallbackHandler {
    /// 安装或替换最新回调处理器。
    fn set(&self, handler: Arc<dyn CallbackHandler>) {
        if let Ok(mut guard) = self.inner.write() {
            *guard = Some(handler);
        }
    }
}

impl CallbackHandler for DynamicCallbackHandler {
    fn handle(
        &self,
        request: CallbackRequest,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
        let handler = self
            .inner
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone));

        match handler {
            Some(h) => h.handle(request),
            None => Box::pin(async { None }),
        }
    }

    fn cancel(&self, request_id: &str) {
        let handler = self
            .inner
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone));

        if let Some(h) = handler {
            h.cancel(request_id);
        }
    }
}

/// 并发 `connect` / `open` 任务共享等待句柄。
#[derive(Clone)]
struct SharedConnect {
    /// 广播连接结果的 watch 接收端。
    rx: watch::Receiver<Option<Result<(), SshError>>>,

    /// 供 `close()` 取消在途连接尝试的协同令牌。
    cancel: CancelToken,
}

/// 并发 `close` 任务共享等待句柄。
#[derive(Clone)]
struct SharedClose {
    /// 广播清理完成标记的 watch 接收端。
    rx: watch::Receiver<bool>,
}

/// `SshConnection` 的同步共享状态。
struct ConnectionState {
    /// 当前连接生命周期状态。
    state: SshConnectionState,

    /// 最近一次连接或断线错误。
    failure: Option<SshError>,

    /// 体检确认后的工作区规范身份。
    repository: Option<RemoteRepositoryInfo>,

    /// 写操作断线重连后采集到的仓库核对快照。
    recovery: Option<RemoteRecoverySnapshot>,

    /// 最近一次体检采集到的远端非交互环境信息。
    environment: Option<RemoteHostEnvironment>,

    /// 体检解析到的远端 Git 可执行文件绝对路径。
    git_executable: Option<String>,

    /// 当前会话部署或复用的远端包装器绝对路径。
    wrapper_path: Option<String>,

    /// 当前会话在远端新建的 0700 临时会话目录路径。
    remote_directory: Option<String>,

    /// 尚未经远端关闭确认的旧会话目录列表，重连后按顺序清理。
    unclosed_sessions: Vec<String>,

    /// 子目录连接去重后指向的规范连接实例。
    canonical: Option<Arc<SshConnection>>,

    /// 当前正在使用的单条复用常驻通道。
    channel: Option<Arc<SshChannel>>,

    /// 当前会话绑定的回调中继核心。
    callback_core: Option<Arc<CallbackCore>>,

    /// 写操作断线或取消未确认后是否要求先完成仓库核对。
    requires_reconciliation: bool,

    /// 累计经通道执行的操作计数。
    channel_commands: u64,

    /// 当前正在通道上执行中的操作数量（非零时阻止空闲回收）。
    active_operations: usize,

    /// 最近一次命令结束的单调时间戳。
    last_command_at: Instant,

    /// 已注册的状态变更观察者映射表。
    observers: HashMap<u64, Arc<dyn SshStateObserver>>,

    /// 观察者标识自增计数器。
    next_observer_id: u64,

    /// 后台空闲回收监控任务句柄。
    idle_monitor: Option<JoinHandle<()>>,

    /// 若当前为规范连接的镜像句柄，记录其在 `canonical` 上的观察者 ID。
    canonical_mirror_id: Option<(Arc<SshConnection>, u64)>,

    /// 正在进行的连接任务共享等待句柄。
    connect_task: Option<SharedConnect>,

    /// 正在进行的关闭任务共享等待句柄。
    close_task: Option<SharedClose>,
}

/// 单个远端仓库或远端主机的跨平台 SSH 连接状态机。
pub struct SshConnection {
    /// 指向自身的弱引用，供异步任务与运行时注册表安全升级。
    self_weak: Weak<SshConnection>,

    /// 所属共享运行时。
    runtime: Arc<SshRuntime>,

    /// 用户 SSH 配置中的主机别名。
    host: String,

    /// 用户请求的远端绝对路径（主机连接为空）。
    requested_path: String,

    /// 是否为主机级连接（不绑定特定仓库工作区）。
    is_host_scoped: bool,

    /// 当前连接的 SSH 参数与超时配置。
    config: SshConfig,

    /// 动态替换回调处理器包装器。
    callback_handler: Arc<DynamicCallbackHandler>,

    /// 受短临界区互斥锁保护的连接状态机。
    state: Mutex<ConnectionState>,

    /// 测试用环境探测完成通知，用于确定性等待建连中途写入 `environment`。
    #[cfg(all(test, unix))]
    environment_notify: Arc<Notify>,
}

impl fmt::Debug for SshConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SshConnection")
            .field("host", &self.host)
            .field("requested_path", &self.requested_path)
            .field("is_host_scoped", &self.is_host_scoped)
            .field("state", &self.state())
            .finish()
    }
}

impl SshConnection {
    /// 通过 `Arc::new_cyclic` 创建连接实例并保留自身弱引用。
    fn new_internal(
        host: String,
        requested_path: String,
        is_host_scoped: bool,
        config: SshConfig,
        runtime: Arc<SshRuntime>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|self_weak| Self {
            self_weak: self_weak.clone(),
            runtime,
            host,
            requested_path,
            is_host_scoped,
            config,
            callback_handler: Arc::new(DynamicCallbackHandler::default()),

            #[cfg(all(test, unix))]
            environment_notify: Arc::new(Notify::new()),

            state: Mutex::new(ConnectionState {
                state: SshConnectionState::Unavailable,
                failure: None,
                repository: None,
                recovery: None,
                environment: None,
                git_executable: None,
                wrapper_path: None,
                remote_directory: None,
                unclosed_sessions: Vec::new(),
                canonical: None,
                channel: None,
                callback_core: None,
                requires_reconciliation: false,
                channel_commands: 0,
                active_operations: 0,
                last_command_at: Instant::now(),
                observers: HashMap::new(),
                next_observer_id: 1,
                idle_monitor: None,
                canonical_mirror_id: None,
                connect_task: None,
                close_task: None,
            }),
        })
    }

    /// 返回用户配置的 SSH 主机别名。
    pub fn host(&self) -> &str {
        &self.host
    }

    /// 返回连接请求时指定的远端路径。
    pub fn requested_path(&self) -> &str {
        &self.requested_path
    }

    /// 返回该连接是否为主机级连接。
    pub fn is_host_scoped(&self) -> bool {
        self.is_host_scoped
    }

    /// 返回当前连接生命周期状态。
    pub fn state(&self) -> SshConnectionState {
        lock_mutex(&self.state).state
    }

    /// 返回最近一次连接或断线故障信息。
    pub fn failure(&self) -> Option<SshError> {
        lock_mutex(&self.state).failure.clone()
    }

    /// 返回体检确认后的仓库规范身份。
    pub fn repository(&self) -> Option<RemoteRepositoryInfo> {
        lock_mutex(&self.state).repository.clone()
    }

    /// 返回断线重连核对后取得的远端仓库恢复快照。
    pub fn recovery(&self) -> Option<RemoteRecoverySnapshot> {
        lock_mutex(&self.state).recovery.clone()
    }

    /// 返回最近一次体检采集到的远端非交互环境信息。
    pub fn environment(&self) -> Option<RemoteHostEnvironment> {
        if let Some(canonical) = self.canonical_target() {
            return canonical.environment();
        }

        lock_mutex(&self.state).environment.clone()
    }

    /// 返回当前部署或复用的远端包装器路径。
    pub fn wrapper_path(&self) -> Option<String> {
        if let Some(canonical) = self.canonical_target() {
            return canonical.wrapper_path();
        }

        lock_mutex(&self.state).wrapper_path.clone()
    }

    /// 返回当前会话在远端使用的 0700 临时目录路径。
    pub fn remote_directory(&self) -> Option<String> {
        if let Some(canonical) = self.canonical_target() {
            return canonical.remote_directory();
        }

        lock_mutex(&self.state).remote_directory.clone()
    }

    /// 返回当前活跃连接已部署的远端包装器路径与会话目录；未就绪时返回 `None`。
    pub(crate) fn active_wrapper_and_session(&self) -> Option<(String, String)> {
        if let Some(canonical) = self.canonical_target() {
            return canonical.active_wrapper_and_session();
        }

        let guard = lock_mutex(&self.state);

        if guard.state != SshConnectionState::Connected {
            return None;
        }

        let wrapper = guard
            .wrapper_path
            .as_ref()
            .filter(|value| !value.is_empty())?;
        let session = guard
            .remote_directory
            .as_ref()
            .filter(|value| !value.is_empty())?;

        Some((wrapper.clone(), session.clone()))
    }

    /// 返回体检解析到的远端 Git 绝对路径。
    pub fn git_executable(&self) -> Option<String> {
        if let Some(canonical) = self.canonical_target() {
            return canonical.git_executable();
        }

        lock_mutex(&self.state).git_executable.clone()
    }

    /// 返回经通道累计完成的命令次数。
    pub fn channel_commands(&self) -> u64 {
        if let Some(canonical) = self.canonical_target() {
            return canonical.channel_commands();
        }

        lock_mutex(&self.state).channel_commands
    }

    /// 返回当前是否因写操作中断而要求先核对仓库状态。
    pub fn requires_reconciliation(&self) -> bool {
        if let Some(canonical) = self.canonical_target() {
            return canonical.requires_reconciliation();
        }

        lock_mutex(&self.state).requires_reconciliation
    }

    /// 返回底层常驻通道当前是否已就绪且未关闭。
    pub fn is_channel_ready(&self) -> bool {
        if let Some(canonical) = self.canonical_target() {
            return canonical.is_channel_ready();
        }

        lock_mutex(&self.state)
            .channel
            .as_ref()
            .is_some_and(|ch| ch.is_ready())
    }

    /// 安装或替换交互回调处理器，连接建立前后调用均立即生效并转发给规范连接。
    pub fn set_callback_handler(&self, handler: Arc<dyn CallbackHandler>) {
        self.callback_handler.set(Arc::clone(&handler));

        if let Some(canonical) = self.canonical_target() {
            canonical.set_callback_handler(handler);
        }
    }

    /// 注册连接状态变更观察者并在返回前立即推送一次当前状态。
    pub fn add_state_observer(&self, observer: Arc<dyn SshStateObserver>) -> u64 {
        let (id, current) = {
            let mut guard = lock_mutex(&self.state);
            let id = guard.next_observer_id;
            guard.next_observer_id = guard.next_observer_id.wrapping_add(1).max(1);
            guard.observers.insert(id, Arc::clone(&observer));
            (id, guard.state)
        };

        observer.on_state_changed(current);
        id
    }

    /// 注销先前注册的状态观察者。
    pub fn remove_state_observer(&self, id: u64) {
        lock_mutex(&self.state).observers.remove(&id);
    }

    /// 打开工作区连接并返回体检确认后的仓库规范身份；并发调用合并为同一次连接。
    pub async fn open(&self) -> Result<RemoteRepositoryInfo, SshError> {
        self.connect().await?;

        self.repository()
            .ok_or_else(|| SshError::new(SshErrorKind::Unavailable))
    }

    /// 建立或复用工作区或主机连接；关闭未结束前先等待旧关闭完毕。
    pub async fn connect(&self) -> Result<(), SshError> {
        loop {
            if let Some(canonical) = self.canonical_target() {
                return Box::pin(canonical.connect()).await;
            }

            let pending_close = lock_mutex(&self.state).close_task.clone();

            if let Some(close) = pending_close {
                let mut rx = close.rx;
                let _ = rx.wait_for(|&done| done).await;
                continue;
            }

            enum ConnectFastCheck {
                Ready,
                Stale(Option<Arc<SshChannel>>),
                Join(SharedConnect),
                StartNew,
            }

            let fast_check = {
                let guard = lock_mutex(&self.state);

                if guard.state == SshConnectionState::Connected
                    && (self.is_host_scoped || guard.repository.is_some())
                {
                    if guard.channel.as_ref().is_some_and(|ch| ch.is_ready()) {
                        ConnectFastCheck::Ready
                    } else {
                        ConnectFastCheck::Stale(guard.channel.clone())
                    }
                } else if let Some(shared) = guard.connect_task.clone() {
                    ConnectFastCheck::Join(shared)
                } else {
                    ConnectFastCheck::StartNew
                }
            };

            match fast_check {
                ConnectFastCheck::Ready => return Ok(()),

                ConnectFastCheck::Stale(stale_channel) => {
                    // 通道已不再就绪但断线回调尚未清理状态时，先清理失效通道再重新建连。
                    self.record_disconnection(stale_channel.as_ref());
                    continue;
                }

                ConnectFastCheck::Join(shared) => {
                    let mut rx = shared.rx;

                    if rx.wait_for(Option::is_some).await.is_ok()
                        && let Some(result) = rx.borrow().clone()
                    {
                        return result;
                    }

                    continue;
                }

                ConnectFastCheck::StartNew => {}
            }

            self.ensure_wrapper_available()?;
            validate_location(&self.host, &self.requested_path, self.is_host_scoped)?;

            let Some(self_arc) = self.self_weak.upgrade() else {
                return Err(SshError::new(SshErrorKind::Unavailable));
            };

            let (tx, rx) = watch::channel(None);
            let cancel = CancelToken::new();

            let shared = {
                let mut guard = lock_mutex(&self.state);

                // 再次 double-check 防止锁外竞态期间已被另一任务创建。
                if let Some(existing) = guard.connect_task.clone() {
                    Some(existing)
                } else {
                    guard.connect_task = Some(SharedConnect {
                        rx: rx.clone(),
                        cancel: cancel.clone(),
                    });
                    None
                }
            };

            if let Some(existing) = shared {
                let mut rx = existing.rx;

                if rx.wait_for(Option::is_some).await.is_ok()
                    && let Some(result) = rx.borrow().clone()
                {
                    return result;
                }

                continue;
            }

            let established = if self.is_host_scoped {
                self.environment().is_some()
            } else {
                self.repository().is_some()
            };

            self.update_state(if established {
                SshConnectionState::Reconnecting
            } else {
                SshConnectionState::Connecting
            });

            let worker_conn = Arc::clone(&self_arc);
            let worker_cancel = cancel.clone();

            tokio::spawn(async move {
                let outcome = worker_conn.establish(worker_cancel).await;

                if let Err(err) = &outcome {
                    worker_conn.tear_down_failed_connect(err.clone()).await;
                }

                {
                    let mut guard = lock_mutex(&worker_conn.state);
                    guard.connect_task = None;
                }

                let _ = tx.send(Some(outcome));
            });

            let mut wait_rx = rx;
            let _ = wait_rx.wait_for(Option::is_some).await;

            return wait_rx
                .borrow()
                .clone()
                .unwrap_or_else(|| Err(SshError::new(SshErrorKind::Unavailable)));
        }
    }

    /// 建立主机级连接并返回体检探测到的远端非交互环境信息。
    pub async fn connect_host(&self) -> Result<RemoteHostEnvironment, SshError> {
        self.connect().await?;

        self.environment()
            .ok_or_else(|| SshError::new(SshErrorKind::Unavailable))
    }

    /// 主动关闭旧会话并以重连状态重新建立连接，断线重连后会自动清理旧会话并核对仓库。
    pub async fn reconnect(&self) -> Result<RemoteRepositoryInfo, SshError> {
        if let Some(canonical) = self.canonical_target() {
            return Box::pin(canonical.reconnect()).await;
        }

        self.close().await;
        self.update_state(SshConnectionState::Reconnecting);
        self.open().await
    }

    /// 优雅关闭连接、尽力关闭远端会话并回收全部本地资源；并发调用合并为同一次关闭。
    pub async fn close(&self) {
        if let Some(canonical) = self.canonical_target() {
            Box::pin(canonical.close()).await;
            self.detach_canonical_mirror();
            self.update_state(SshConnectionState::Unavailable);
            return;
        }

        let existing_close = lock_mutex(&self.state).close_task.clone();

        if let Some(shared) = existing_close {
            let mut rx = shared.rx;
            let _ = rx.wait_for(|&done| done).await;
            return;
        }

        let (tx, rx) = watch::channel(false);

        enum CloseSetup {
            AlreadyRunning(SharedClose),
            Leader(Option<CancelToken>, Option<JoinHandle<()>>),
        }

        let setup = {
            let mut guard = lock_mutex(&self.state);

            if let Some(shared) = guard.close_task.clone() {
                CloseSetup::AlreadyRunning(shared)
            } else {
                guard.close_task = Some(SharedClose { rx: rx.clone() });
                let connect = guard.connect_task.as_ref().map(|item| item.cancel.clone());
                let monitor = guard.idle_monitor.take();
                CloseSetup::Leader(connect, monitor)
            }
        };

        let (in_flight_connect, monitor_handle) = match setup {
            CloseSetup::AlreadyRunning(shared) => {
                let mut existing_rx = shared.rx;
                let _ = existing_rx.wait_for(|&done| done).await;
                return;
            }

            CloseSetup::Leader(connect, monitor) => (connect, monitor),
        };

        if let Some(cancel) = in_flight_connect {
            cancel.cancel();
        }

        if let Some(handle) = monitor_handle {
            handle.abort();
        }

        self.update_state(SshConnectionState::Unavailable);

        if let Some(self_arc) = self.self_weak.upgrade() {
            tokio::spawn(async move {
                // 等待正在进行中的 connect_task 退出，防止清理后又遗留新会话。
                loop {
                    let pending_rx = lock_mutex(&self_arc.state)
                        .connect_task
                        .as_ref()
                        .map(|item| item.rx.clone());

                    let Some(mut pending_rx) = pending_rx else {
                        break;
                    };

                    let _ = pending_rx.wait_for(Option::is_some).await;
                }

                self_arc.tear_down_graceful().await;

                {
                    let mut guard = lock_mutex(&self_arc.state);
                    guard.close_task = None;
                }

                let _ = tx.send(true);
            });
        } else {
            let _ = tx.send(true);
        }

        let mut wait_rx = rx;
        let _ = wait_rx.wait_for(|&done| done).await;
    }

    /// 检查当前常驻通道是否仍然活跃可用。
    pub async fn check(&self) -> Result<(), SshError> {
        if let Some(canonical) = self.canonical_target() {
            return Box::pin(canonical.check()).await;
        }

        if self.is_channel_ready() {
            return Ok(());
        }

        let err = self
            .failure()
            .unwrap_or_else(|| SshError::new(SshErrorKind::Unavailable));
        self.set_failure_and_unavailable(err.clone());
        Err(err)
    }

    /// 模拟通道突然断线：强杀本地 `ssh` 进程树、记录未关闭会话并转入 `Unavailable` 状态。
    pub async fn interrupt_transport(&self) {
        if let Some(canonical) = self.canonical_target() {
            Box::pin(canonical.interrupt_transport()).await;
            return;
        }

        let channel = lock_mutex(&self.state).channel.clone();

        if let Some(ch) = channel {
            ch.interrupt().await;
        }

        self.record_disconnection(None);
    }

    /// 开启跨多条写命令的仓库写事务并持有串行写锁，返回唯一非零事务 ID。
    pub async fn begin_write_transaction(
        &self,
        cancel: CancelToken,
    ) -> Result<u64, SshOperationError> {
        if cancel.is_cancelled() {
            return Err(SshOperationError::Cancelled(empty_command_result(&[
                "write-transaction",
            ])));
        }

        self.ensure_wrapper_available()?;

        if self.repository().is_none() && !self.is_host_scoped {
            self.open().await?;
        }

        if let Some(canonical) = self.canonical_target() {
            return Box::pin(canonical.begin_write_transaction(cancel)).await;
        }

        let path = self
            .repository()
            .map(|repo| repo.path)
            .unwrap_or_else(|| self.requested_path.clone());

        let tx_id = self
            .runtime
            .quota()
            .begin_write_transaction(&self.host, &path, Some(&cancel))
            .await
            .map_err(|_: QuotaCancelled| {
                SshOperationError::Cancelled(empty_command_result(&["write-transaction"]))
            })?;

        // 取得写锁后若连接已断线或尚未完成核对，立即释放写事务槽并拒绝后续写入。
        if let Err(err) = self.ensure_ready_for_operation(true) {
            self.runtime.quota().end_write_transaction(tx_id);
            return Err(err);
        }

        Ok(tx_id)
    }

    /// 显式结束指定写事务并释放仓库写锁。
    pub fn end_write_transaction(&self, tx_id: u64) {
        self.runtime.quota().end_write_transaction(tx_id);
    }

    /// 在已连接的工作区仓库上执行 Git 命令，自动附加全局选项、回调配置与脱敏处理。
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_git(
        &self,
        arguments: &[String],
        stdin: SshStdin,
        accepted_exit_codes: &[i32],
        output_mode: OutputMode,
        allows_interaction: bool,
        writing: bool,
        transaction_id: Option<u64>,
        sink: Option<Arc<dyn SshOperationSink>>,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        if cancel.is_cancelled() {
            return Err(SshOperationError::Cancelled(RemoteCommandResult::new(
                arguments.to_vec(),
                Vec::new(),
                Vec::new(),
                None,
                true,
            )));
        }

        self.ensure_wrapper_available()?;

        if self.repository().is_none() {
            self.open().await?;
        }

        if let Some(canonical) = self.canonical_target() {
            return Box::pin(canonical.execute_git(
                arguments,
                stdin,
                accepted_exit_codes,
                output_mode,
                allows_interaction,
                writing,
                transaction_id,
                sink,
                cancel,
            ))
            .await;
        }

        let repo_path = self
            .repository()
            .map(|repo| repo.path)
            .unwrap_or_else(|| self.requested_path.clone());
        let repo_key = SshQuotaPool::repo_key(&self.host, &repo_path);

        let _permit = self
            .runtime
            .quota()
            .acquire(
                &self.host,
                Some(&repo_key),
                writing,
                transaction_id,
                Some(&cancel),
            )
            .await
            .map_err(|_: QuotaCancelled| {
                SshOperationError::Cancelled(RemoteCommandResult::new(
                    arguments.to_vec(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    true,
                ))
            })?;

        self.ensure_ready_for_operation(writing)?;

        let wrapper = self.wrapper_path().ok_or_else(|| {
            SshOperationError::Connection(SshError::new(SshErrorKind::Unavailable))
        })?;
        let git = select_git_command(arguments, self.git_executable().as_deref());
        let scopes = self.runtime.credential_scopes();

        let mut command = Vec::with_capacity(
            3 + global_git_options().len() + 14 + scopes.len() * 6 + arguments.len(),
        );
        command.push(git);
        command.push("-C".to_owned());
        command.push(repo_path);
        command.extend(global_git_options().iter().map(|opt| (*opt).to_owned()));
        command.extend(build_callback_options(&wrapper, &scopes));
        command.extend(arguments.iter().cloned());

        if let Some(sink_ref) = &sink {
            sink_ref.on_event(SshOperationEvent::Started);
        }

        self.run_operation(
            &command,
            arguments,
            stdin,
            accepted_exit_codes,
            output_mode,
            allows_interaction,
            writing,
            sink,
            cancel,
        )
        .await
    }

    /// 在主机作用域上针对指定远端路径执行 Git 或任意程序。
    pub async fn execute_host(
        &self,
        command: SshHostCommand,
        at_path: &str,
        writing: bool,
        accepted_exit_codes: &[i32],
        sink: Option<Arc<dyn SshOperationSink>>,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        self.execute_host_with_output_mode(
            command,
            at_path,
            writing,
            accepted_exit_codes,
            OutputMode::Buffered,
            sink,
            cancel,
        )
        .await
    }

    /// 在主机作用域上针对指定远端路径执行 Git 或任意程序，支持显式指定标准输出收集模式。
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_host_with_output_mode(
        &self,
        command: SshHostCommand,
        at_path: &str,
        writing: bool,
        accepted_exit_codes: &[i32],
        output_mode: OutputMode,
        sink: Option<Arc<dyn SshOperationSink>>,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        let result_args = command.result_arguments().to_vec();

        if cancel.is_cancelled() {
            return Err(SshOperationError::Cancelled(RemoteCommandResult::new(
                result_args,
                Vec::new(),
                Vec::new(),
                None,
                true,
            )));
        }

        self.ensure_wrapper_available()?;

        if !self.is_host_channel_ready() {
            self.connect_host().await?;
        }

        let repo_key = SshQuotaPool::repo_key(&self.host, at_path);

        let _permit = self
            .runtime
            .quota()
            .acquire(&self.host, Some(&repo_key), writing, None, Some(&cancel))
            .await
            .map_err(|_: QuotaCancelled| {
                SshOperationError::Cancelled(RemoteCommandResult::new(
                    result_args.clone(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    true,
                ))
            })?;

        self.ensure_ready_for_host_operation()?;

        let wrapper = self.wrapper_path().ok_or_else(|| {
            SshOperationError::Connection(SshError::new(SshErrorKind::Unavailable))
        })?;

        let full_command = match &command {
            SshHostCommand::Git(args) => {
                let git = select_git_command(args, self.git_executable().as_deref());
                let scopes = self.runtime.credential_scopes();
                let mut cmd = Vec::new();
                cmd.push(git);
                cmd.extend(global_git_options().iter().map(|opt| (*opt).to_owned()));
                cmd.extend(build_callback_options(&wrapper, &scopes));
                cmd.extend(args.iter().cloned());
                cmd
            }

            SshHostCommand::Program(program) => program.clone(),
        };

        if let Some(sink_ref) = &sink {
            sink_ref.on_event(SshOperationEvent::Started);
        }

        // 主机级命令没有可核对的仓库，`writing` 传 `false` 避免误置 `requires_reconciliation`。
        self.run_operation(
            &full_command,
            &result_args,
            SshStdin::None,
            accepted_exit_codes,
            output_mode,
            true,
            false,
            sink,
            cancel,
        )
        .await
    }

    /// 直接通过包装器 `run` 执行原始命令，供废纸篓、移除目录及测试调用。
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_raw_operation(
        &self,
        command: &[String],
        arguments: &[String],
        stdin: SshStdin,
        accepted_exit_codes: &[i32],
        output_mode: OutputMode,
        allows_interaction: bool,
        writing: bool,
        transaction_id: Option<u64>,
        acquire_quota: bool,
        sink: Option<Arc<dyn SshOperationSink>>,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        if cancel.is_cancelled() {
            return Err(SshOperationError::Cancelled(RemoteCommandResult::new(
                arguments.to_vec(),
                Vec::new(),
                Vec::new(),
                None,
                true,
            )));
        }

        self.ensure_wrapper_available()?;

        if self.is_host_scoped {
            if !self.is_host_channel_ready() {
                self.connect_host().await?;
            }
        } else if self.repository().is_none() {
            self.open().await?;
        }

        if let Some(canonical) = self.canonical_target() {
            return Box::pin(canonical.execute_raw_operation(
                command,
                arguments,
                stdin,
                accepted_exit_codes,
                output_mode,
                allows_interaction,
                writing,
                transaction_id,
                acquire_quota,
                sink,
                cancel,
            ))
            .await;
        }

        let _permit = if acquire_quota {
            let repo_key = if self.is_host_scoped {
                None
            } else {
                let path = self
                    .repository()
                    .map(|repo| repo.path)
                    .unwrap_or_else(|| self.requested_path.clone());
                Some(SshQuotaPool::repo_key(&self.host, &path))
            };

            Some(
                self.runtime
                    .quota()
                    .acquire(
                        &self.host,
                        repo_key.as_deref(),
                        writing,
                        transaction_id,
                        Some(&cancel),
                    )
                    .await
                    .map_err(|_: QuotaCancelled| {
                        SshOperationError::Cancelled(RemoteCommandResult::new(
                            arguments.to_vec(),
                            Vec::new(),
                            Vec::new(),
                            None,
                            true,
                        ))
                    })?,
            )
        } else {
            None
        };

        if self.is_host_scoped {
            self.ensure_ready_for_host_operation()?;
        } else {
            self.ensure_ready_for_operation(writing)?;
        }

        if let Some(sink_ref) = &sink {
            sink_ref.on_event(SshOperationEvent::Started);
        }

        self.run_operation(
            command,
            arguments,
            stdin,
            accepted_exit_codes,
            output_mode,
            allows_interaction,
            writing && !self.is_host_scoped,
            sink,
            cancel,
        )
        .await
    }

    /// 经远端包装器 `check-gpg` 检查指定仓库生效的 GPG 程序并返回 `--version` 原始输出。
    pub async fn check_remote_gpg(
        &self,
        repo_path: &str,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        let args = vec![repo_path.to_owned()];

        self.execute_remote_gpg_subcommand("check-gpg", &args, SshStdin::None, cancel)
            .await
    }

    /// 经远端包装器 `import-gpg-key` 将受保护内存载荷（口令与导出私钥）导入服务器并写入 `ultimate` 信任度。
    pub async fn import_remote_gpg_key(
        &self,
        repo_path: &str,
        fingerprint: &str,
        payload: SecretBytes,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        let args = vec![repo_path.to_owned(), fingerprint.to_owned()];

        self.execute_remote_gpg_subcommand(
            "import-gpg-key",
            &args,
            SshStdin::SecretBytes(payload),
            cancel,
        )
        .await
    }

    /// 经远端包装器 `trust-gpg-key` 在确认远端已持有目标签名私钥后幂等写入 `ultimate` 信任度。
    pub async fn trust_remote_gpg_key(
        &self,
        repo_path: &str,
        fingerprint: &str,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        let args = vec![repo_path.to_owned(), fingerprint.to_owned()];

        self.execute_remote_gpg_subcommand("trust-gpg-key", &args, SshStdin::None, cancel)
            .await
    }

    /// 统一调度远端包装器的 GPG 子命令（`check-gpg` / `import-gpg-key` / `trust-gpg-key`）。
    async fn execute_remote_gpg_subcommand(
        &self,
        subcommand: &str,
        arguments: &[String],
        stdin: SshStdin,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        let result_args = vec![subcommand.to_owned()];

        if cancel.is_cancelled() {
            return Err(SshOperationError::Cancelled(RemoteCommandResult::new(
                result_args,
                Vec::new(),
                Vec::new(),
                None,
                true,
            )));
        }

        if self.is_host_scoped {
            if !self.is_host_channel_ready() {
                self.connect_host().await?;
            }
        } else if self.repository().is_none() {
            self.open().await?;
        }

        if let Some(canonical) = self.canonical_target() {
            return Box::pin(
                canonical.execute_remote_gpg_subcommand(subcommand, arguments, stdin, cancel),
            )
            .await;
        }

        let Some((wrapper, _)) = self.active_wrapper_and_session() else {
            let err = self
                .failure()
                .unwrap_or_else(|| SshError::new(SshErrorKind::Unavailable));
            return Err(SshOperationError::Connection(err));
        };

        let mut command = Vec::with_capacity(2 + arguments.len());
        command.push(wrapper);
        command.push(subcommand.to_owned());
        command.extend(arguments.iter().cloned());

        self.execute_raw_operation(
            &command,
            &result_args,
            stdin,
            &[0],
            OutputMode::Buffered,
            false,
            false,
            None,
            true,
            None,
            cancel,
        )
        .await
    }

    /// 一次往返批量读取多个远端文件记录，超出 `inline_budget` 的文件仅返回修改时间。
    pub async fn read_files(
        &self,
        paths: &[String],
        inline_budget: u64,
        cancel: CancelToken,
    ) -> Result<Vec<RemoteFileRecord>, SshOperationError> {
        let mut args = Vec::with_capacity(2 + paths.len());
        args.push("read".to_owned());
        args.push(inline_budget.to_string());
        args.extend(paths.iter().cloned());

        let result_args = vec!["read".to_owned()];

        let result = self
            .perform_query_command(&args, &result_args, DEFAULT_STDOUT_LIMIT, cancel)
            .await?;

        if result.exit_code() == Some(255) {
            let err = SshError::with_result(SshErrorKind::Unavailable, result);
            self.set_failure_and_unavailable(err.clone());
            return Err(SshOperationError::Connection(err));
        }

        if result.exit_code() != Some(0) {
            return Err(SshOperationError::IoFailed {
                result,
                diagnostic: None,
            });
        }

        parse_file_records(&result.stdout, paths.len()).ok_or_else(|| {
            SshOperationError::Connection(SshError::with_result(
                SshErrorKind::ProtocolFailure,
                result,
            ))
        })
    }

    /// 经 `read-file` 读取单个文件到内存，超出 `max_bytes` 返回 `OutputLimitExceeded`，文件缺失返回 `Ok(None)`。
    pub async fn read_large_file(
        &self,
        path: &str,
        max_bytes: usize,
        cancel: CancelToken,
    ) -> Result<Option<Vec<u8>>, SshOperationError> {
        let args = vec!["read-file".to_owned(), path.to_owned()];
        let result_args = vec!["read-file".to_owned()];

        let result = self
            .perform_query_command(&args, &result_args, max_bytes, cancel)
            .await?;

        match result.exit_code() {
            Some(0) => Ok(Some(result.stdout)),

            Some(FILE_MISSING_EXIT_CODE) => Ok(None),

            Some(255) => {
                let err = SshError::with_result(SshErrorKind::Unavailable, result);
                self.set_failure_and_unavailable(err.clone());
                Err(SshOperationError::Connection(err))
            }

            _ => Err(SshOperationError::CommandFailed(result)),
        }
    }

    /// 流式下载远端文件并直接落盘到本机 `destination`，文件缺失返回 `Ok(false)`。
    pub async fn download_file(
        &self,
        path: &str,
        destination: &Path,
        cancel: CancelToken,
    ) -> Result<bool, SshOperationError> {
        if cancel.is_cancelled() {
            return Err(SshOperationError::Cancelled(empty_command_result(&[
                "read-file",
            ])));
        }

        if self.repository().is_none() && !self.is_host_scoped {
            self.open().await?;
        }

        if let Some(canonical) = self.canonical_target() {
            return Box::pin(canonical.download_file(path, destination, cancel)).await;
        }

        let _permit = self.acquire_query_permit(&cancel, "read-file").await?;
        self.ensure_query_ready()?;

        let channel = lock_mutex(&self.state).channel.clone();

        let _active_guard = ActiveOperationGuard::new(self);

        let Some(channel) = channel else {
            return Err(SshOperationError::Connection(SshError::new(
                SshErrorKind::Unavailable,
            )));
        };

        let args = vec!["read-file".to_owned(), path.to_owned()];
        let result_args = vec!["read-file".to_owned()];

        let outcome = channel
            .stream_to_file(&args, destination, &result_args, cancel.clone())
            .await;

        if outcome.is_ok() {
            lock_mutex(&self.state).channel_commands += 1;
        }

        match outcome {
            Ok(result) => match result.exit_code() {
                Some(0) => Ok(true),

                Some(255) => {
                    let err = SshError::with_result(SshErrorKind::Unavailable, result);
                    self.set_failure_and_unavailable(err.clone());
                    Err(SshOperationError::Connection(err))
                }

                _ => Err(SshOperationError::CommandFailed(result)),
            },

            Err(ChannelError::FileMissing) => {
                lock_mutex(&self.state).channel_commands += 1;
                Ok(false)
            }

            Err(ChannelError::NotExecuted) => {
                if cancel.is_cancelled() {
                    Err(SshOperationError::Cancelled(empty_command_result(&[
                        "read-file",
                    ])))
                } else {
                    let err = SshError::new(SshErrorKind::Unavailable);
                    self.set_failure_and_unavailable(err.clone());
                    Err(SshOperationError::Connection(err))
                }
            }

            Err(ChannelError::Cancelled(res)) => Err(SshOperationError::Cancelled(res)),
            Err(ChannelError::OutputLimitExceeded(res)) => {
                Err(SshOperationError::OutputLimitExceeded(res))
            }
            Err(ChannelError::IoFailed { result, diagnostic }) => {
                Err(SshOperationError::IoFailed { result, diagnostic })
            }
        }
    }

    /// 原子替换远端文件：大文件或文件流式传输走滑动窗口写入，中断时原文件不变。
    pub async fn replace_file(
        &self,
        path: &str,
        size: u64,
        stdin: SshStdin,
        transaction_id: Option<u64>,
        cancel: CancelToken,
    ) -> Result<(), SshOperationError> {
        self.perform_wrapper_write(
            &["replace"],
            stdin,
            &[0],
            transaction_id,
            cancel,
            |wrapper| {
                vec![
                    wrapper.to_owned(),
                    "replace".to_owned(),
                    path.to_owned(),
                    size.to_string(),
                ]
            },
        )
        .await?;

        Ok(())
    }

    /// 按顺序永久删除多个远端普通文件（遇到首个失败立即停止）。
    pub async fn remove_files(
        &self,
        paths: &[String],
        transaction_id: Option<u64>,
        cancel: CancelToken,
    ) -> Result<(), SshOperationError> {
        self.perform_wrapper_write(
            &["delete"],
            SshStdin::None,
            &[0],
            transaction_id,
            cancel,
            |wrapper| {
                let mut cmd = Vec::with_capacity(2 + paths.len());
                cmd.push(wrapper.to_owned());
                cmd.push("delete".to_owned());
                cmd.extend(paths.iter().cloned());
                cmd
            },
        )
        .await?;

        Ok(())
    }

    /// 移动或重命名远端文件/目录；若目标已存在返回 `Ok(false)` 且不覆盖。
    pub async fn move_file(
        &self,
        path: &str,
        destination: &str,
        transaction_id: Option<u64>,
        cancel: CancelToken,
    ) -> Result<bool, SshOperationError> {
        let result = self
            .perform_wrapper_write(
                &["move"],
                SshStdin::None,
                &[0, DESTINATION_EXISTS_EXIT_CODE],
                transaction_id,
                cancel,
                |wrapper| {
                    vec![
                        wrapper.to_owned(),
                        "move".to_owned(),
                        path.to_owned(),
                        destination.to_owned(),
                    ]
                },
            )
            .await?;

        Ok(result.exit_code() == Some(0))
    }

    /// 递归创建远端目录，已存在时不报错。
    pub async fn create_directory(
        &self,
        path: &str,
        transaction_id: Option<u64>,
        cancel: CancelToken,
    ) -> Result<(), SshOperationError> {
        self.perform_wrapper_write(
            &["mkdir"],
            SshStdin::None,
            &[0],
            transaction_id,
            cancel,
            |wrapper| vec![wrapper.to_owned(), "mkdir".to_owned(), path.to_owned()],
        )
        .await?;

        Ok(())
    }

    /// 递归删除远端目录树（如服务层已核对的 Git 元数据目录）。
    pub async fn remove_tree(
        &self,
        path: &str,
        transaction_id: Option<u64>,
        cancel: CancelToken,
    ) -> Result<(), SshOperationError> {
        self.perform_wrapper_write(
            &["rm"],
            SshStdin::None,
            &[0],
            transaction_id,
            cancel,
            |_| {
                vec![
                    "/bin/rm".to_owned(),
                    "-rf".to_owned(),
                    "--".to_owned(),
                    path.to_owned(),
                ]
            },
        )
        .await?;

        Ok(())
    }

    /// 一次往返检查多个远端路径是否存在。
    pub async fn inspect_paths(
        &self,
        paths: &[String],
        cancel: CancelToken,
    ) -> Result<Vec<bool>, SshOperationError> {
        self.inspect_paths_with_mode(paths, crate::files::PathInspection::Exists, cancel)
            .await
    }

    /// 一次往返按指定检查模式批量探测多个远端路径（存在性、目录项含悬空链接或可执行钩子）。
    pub async fn inspect_paths_with_mode(
        &self,
        paths: &[String],
        checking: crate::files::PathInspection,
        cancel: CancelToken,
    ) -> Result<Vec<bool>, SshOperationError> {
        let mode_arg = match checking {
            crate::files::PathInspection::Exists => "--mode=exists",
            crate::files::PathInspection::DirectoryEntry => "--mode=entry",
            crate::files::PathInspection::Hook => "--mode=hook",
        };

        let mut args = Vec::with_capacity(2 + paths.len());
        args.push("inspect".to_owned());
        args.push(mode_arg.to_owned());
        args.extend(paths.iter().cloned());

        let result_args = vec!["inspect".to_owned()];

        let result = self
            .perform_query_command(&args, &result_args, DEFAULT_STDOUT_LIMIT, cancel)
            .await?;

        if result.exit_code() == Some(255) {
            let err = SshError::with_result(SshErrorKind::Unavailable, result);
            self.set_failure_and_unavailable(err.clone());
            return Err(SshOperationError::Connection(err));
        }

        if result.exit_code() != Some(0) {
            return Err(SshOperationError::Connection(SshError::with_result(
                SshErrorKind::ProtocolFailure,
                result,
            )));
        }

        parse_inspect_flags(&result.stdout, paths.len()).ok_or_else(|| {
            SshOperationError::Connection(SshError::with_result(
                SshErrorKind::ProtocolFailure,
                result,
            ))
        })
    }
}

impl SshConnection {
    /// 执行连接建立主流程：单通道体检（Flow A）或原子部署（Flow B）、去重、启动会话与重连核对。
    async fn establish(&self, cancel: CancelToken) -> Result<(), SshError> {
        let core = Arc::new(
            CallbackCore::new(
                self.host.clone(),
                Arc::clone(&self.callback_handler) as Arc<dyn CallbackHandler>,
            )
            .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))?,
        );

        lock_mutex(&self.state).callback_core = Some(Arc::clone(&core));

        let (channel, wrapper_path, remote_dir, repo_info) =
            self.bootstrap_channel(&core, &cancel).await?;

        if cancel.is_cancelled() {
            {
                let mut guard = lock_mutex(&self.state);

                if !guard.unclosed_sessions.contains(&remote_dir) {
                    guard.unclosed_sessions.push(remote_dir);
                }
            }

            let _ = channel.close_and_wait().await;
            return Err(SshError::new(SshErrorKind::Unavailable));
        }

        // 仓库连接进行规范工作区去重：子目录打开时复用已有规范连接并清理冗余会话目录。
        if let Some(repo) = &repo_info
            && let Some(self_arc) = self.self_weak.upgrade()
            && let Some(existing) = self.runtime.register_canonical(
                &self.host,
                &repo.path,
                &self.requested_path,
                &self_arc,
            )
        {
            if channel.wait_until_ready().await {
                let _ = channel
                    .execute(
                        &["close".to_owned(), remote_dir],
                        SshStdin::None,
                        &["session-close".to_owned()],
                        OutputMode::Buffered,
                        DEFAULT_STDOUT_LIMIT,
                        DEFAULT_STDERR_LIMIT,
                        None,
                        CancelToken::new(),
                    )
                    .await;
            }

            channel.close_and_wait().await;
            core.close();

            {
                let mut guard = lock_mutex(&self.state);
                guard.channel = None;
                guard.callback_core = None;
                guard.wrapper_path = None;
                guard.remote_directory = None;
                guard.canonical = Some(Arc::clone(&existing));
                guard.repository = Some(repo.clone());
            }

            if let Ok(guard) = self.callback_handler.inner.read()
                && let Some(handler) = guard.as_ref()
            {
                existing.set_callback_handler(Arc::clone(handler));
            }

            let pending_rx = lock_mutex(&existing.state)
                .connect_task
                .as_ref()
                .map(|item| item.rx.clone());

            let open_res = if let Some(mut rx) = pending_rx {
                let _ = rx.wait_for(Option::is_some).await;

                rx.borrow()
                    .clone()
                    .unwrap_or_else(|| Err(SshError::new(SshErrorKind::Unavailable)))
            } else if existing.state() == SshConnectionState::Connected {
                Ok(())
            } else {
                Err(existing
                    .failure()
                    .unwrap_or_else(|| SshError::new(SshErrorKind::Unavailable)))
            };

            self.attach_canonical_mirror(&existing);

            {
                let mut guard = lock_mutex(&self.state);
                guard.failure = existing.failure();
                guard.recovery = existing.recovery();
                guard.environment = existing.environment();

                if let Some(existing_repo) = existing.repository() {
                    guard.repository = Some(existing_repo);
                }
            }

            self.update_state(existing.state());
            return open_res;
        }

        {
            let mut guard = lock_mutex(&self.state);
            guard.channel = Some(Arc::clone(&channel));
            guard.wrapper_path = Some(wrapper_path.clone());
            guard.remote_directory = Some(remote_dir.clone());
        }

        if !channel.wait_until_ready().await {
            channel.close_and_wait().await;
            return Err(SshError::with_diagnostic(
                SshErrorKind::Deployment,
                "resident channel failed to become ready",
            ));
        }

        // 启动会话并写入 64 字符会话令牌，由远端分出会话看守。
        let token_input = SshStdin::Bytes(format!("{}\n", core.token()).into_bytes());
        let start_args = vec![
            "start-session".to_owned(),
            remote_dir.clone(),
            format_duration_secs(
                self.config.heartbeat_tolerance_secs,
                DEFAULT_HEARTBEAT_TOLERANCE_SECS,
            ),
            format_duration_secs(
                self.config.operation_retention_secs,
                DEFAULT_OPERATION_RETENTION_SECS,
            ),
        ];

        let start_exec = channel
            .execute(
                &start_args,
                token_input,
                &["session-token".to_owned()],
                OutputMode::Buffered,
                DEFAULT_STDOUT_LIMIT,
                DEFAULT_STDERR_LIMIT,
                None,
                cancel.clone(),
            )
            .await;

        let start_res = match start_exec.result {
            Ok(res) => res,

            Err(ChannelError::NotExecuted) => {
                return Err(SshError::new(SshErrorKind::Deployment));
            }

            Err(ChannelError::Cancelled(res))
            | Err(ChannelError::OutputLimitExceeded(res))
            | Err(ChannelError::IoFailed { result: res, .. }) => {
                return Err(SshError::with_result(SshErrorKind::Deployment, res));
            }

            Err(ChannelError::FileMissing) => {
                return Err(SshError::new(SshErrorKind::Deployment));
            }
        };

        if start_res.exit_code() == Some(255) {
            return Err(SshError::from_ssh_result(start_res));
        }

        if start_res.exit_code() != Some(0) {
            return Err(SshError::with_result(SshErrorKind::Deployment, start_res));
        }

        // 按顺序清理历史未关闭的远端会话，避免旧操作遗留干涉接下来的核对与写入。
        self.close_unclosed_sessions(&channel).await?;

        if cancel.is_cancelled() {
            return Err(SshError::new(SshErrorKind::Unavailable));
        }

        channel.choose_output_compression(self.config.output_compression);

        {
            let mut guard = lock_mutex(&self.state);
            guard.channel = Some(Arc::clone(&channel));
            guard.wrapper_path = Some(wrapper_path.clone());
            guard.remote_directory = Some(remote_dir.clone());
            guard.last_command_at = Instant::now();

            if let Some(repo) = &repo_info {
                guard.repository = Some(repo.clone());
            }
        }

        // 若此前发生过写中断或未确认取消，在允许后续写入前先完成仓库恢复核对。
        let needs_reconcile =
            !self.is_host_scoped && lock_mutex(&self.state).requires_reconciliation;

        if needs_reconcile {
            let repo_path = repo_info
                .as_ref()
                .map(|repo| repo.path.as_str())
                .unwrap_or(&self.requested_path);
            let git_exec = self.git_executable();

            let snapshot = self
                .reconcile_on_channel(
                    &channel,
                    &wrapper_path,
                    repo_path,
                    git_exec.as_deref(),
                    &core,
                    &cancel,
                )
                .await
                .map_err(|op_err| match op_err {
                    SshOperationError::Connection(err) => err,
                    other => {
                        SshError::with_diagnostic(SshErrorKind::StatusFormat, other.to_string())
                    }
                })?;

            let mut guard = lock_mutex(&self.state);
            guard.recovery = Some(snapshot);
            guard.requires_reconciliation = false;
        }

        {
            let mut guard = lock_mutex(&self.state);
            guard.failure = None;
        }

        self.update_state(SshConnectionState::Connected);
        self.start_idle_monitor();
        Ok(())
    }

    /// Flow A 体检复用或 Flow B 原子部署单条通道，返回就绪中的通道、包装器路径、会话目录与仓库信息。
    async fn bootstrap_channel(
        &self,
        core: &Arc<CallbackCore>,
        cancel: &CancelToken,
    ) -> Result<
        (
            Arc<SshChannel>,
            String,
            String,
            Option<RemoteRepositoryInfo>,
        ),
        SshError,
    > {
        let steps: &[HealthStep] = if self.is_host_scoped {
            &HOST_STEPS
        } else {
            &REPOSITORY_STEPS
        };

        let wrapper = self.runtime.wrapper();
        let health_script = build_health_check_script(steps, true);
        let remote_cmd = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            health_script,
            "spooky-check".to_owned(),
            self.requested_path.clone(),
            wrapper.filename.clone(),
            wrapper.source.len().to_string(),
            format_duration_secs(
                self.config.heartbeat_tolerance_secs,
                DEFAULT_HEARTBEAT_TOLERANCE_SECS,
            ),
            format_duration_secs(
                self.config.operation_retention_secs,
                DEFAULT_OPERATION_RETENTION_SECS,
            ),
        ];

        let channel = self.spawn_channel(
            &remote_cmd,
            None,
            vec!["health-check".to_owned()],
            Some(Arc::clone(core)),
        );

        let preamble_raw = tokio::select! {
            biased;

            () = cancel.cancelled() => {
                channel.close_and_wait().await;
                return Err(SshError::new(SshErrorKind::Unavailable));
            }

            outcome = channel.preamble_result() => outcome,
        };

        let preamble_res = match preamble_raw {
            Ok(res) => res,

            Err(err) => {
                channel.close_and_wait().await;
                return Err(map_preamble_channel_error(err));
            }
        };

        if preamble_res.exit_code() == Some(255) {
            channel.close_and_wait().await;
            return Err(SshError::from_ssh_result(preamble_res));
        }

        let checks = HealthCheck::parse(preamble_res, steps);

        if let Err(err) = self.validate_health_environment(&checks) {
            channel.close_and_wait().await;
            return Err(err);
        }

        if let Err(err) = self.validate_health_git(&checks) {
            channel.close_and_wait().await;
            return Err(err);
        }

        let repo_info = if self.is_host_scoped {
            None
        } else {
            match self.validate_health_repository(&checks) {
                Ok(repo) => Some(repo),

                Err(err) => {
                    channel.close_and_wait().await;
                    return Err(err);
                }
            }
        };

        // Flow A：若 `Session` 步骤成功，同一条通道已经进入 `serve`。
        if let Some(session_res) = checks.completed(HealthStep::Session, "deployment")
            && session_res.exit_code() == Some(0)
            && let Ok((wrapper_path, remote_dir)) = parse_session_output(&session_res.stdout)
        {
            emit_wrapper_ready_diagnostic(&wrapper_path);
            return Ok((channel, wrapper_path, remote_dir, repo_info));
        }

        // Flow B：关闭体检通道，改用 `initial_raw_stdin` 原子部署并直接转入 `serve`。
        channel.close_and_wait().await;

        if cancel.is_cancelled() {
            return Err(SshError::new(SshErrorKind::Unavailable));
        }

        let deploy_script = build_deploy_script(&wrapper.filename, wrapper.source.len(), true);
        let deploy_cmd = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            deploy_script,
            "spooky-deploy".to_owned(),
        ];

        let deploy_channel = self.spawn_channel(
            &deploy_cmd,
            Some(wrapper.source.clone()),
            vec!["deployment".to_owned()],
            Some(Arc::clone(core)),
        );

        let deploy_outcome = tokio::select! {
            biased;

            () = cancel.cancelled() => {
                deploy_channel.close_and_wait().await;
                return Err(SshError::new(SshErrorKind::Unavailable));
            }

            outcome = deploy_channel.preamble_result() => outcome,
        };

        let deploy_res = match deploy_outcome {
            Ok(res) => res,

            Err(err) => {
                deploy_channel.close_and_wait().await;
                return Err(map_preamble_channel_error(err));
            }
        };

        if deploy_res.exit_code() == Some(255) {
            deploy_channel.close_and_wait().await;
            return Err(SshError::from_ssh_result(deploy_res));
        }

        if deploy_res.exit_code() != Some(0) {
            deploy_channel.close_and_wait().await;
            return Err(SshError::with_result(SshErrorKind::Deployment, deploy_res));
        }

        let deploy_checks = HealthCheck::parse(deploy_res, &[HealthStep::Session]);

        let session_step =
            match deploy_checks.require(HealthStep::Session, SshErrorKind::Deployment) {
                Ok(res) => res,

                Err(err) => {
                    deploy_channel.close_and_wait().await;
                    return Err(err);
                }
            };

        let Ok((wrapper_path, remote_dir)) = parse_session_output(&session_step.stdout) else {
            deploy_channel.close_and_wait().await;
            return Err(SshError::with_result(
                SshErrorKind::Deployment,
                session_step,
            ));
        };

        emit_wrapper_ready_diagnostic(&wrapper_path);
        Ok((deploy_channel, wrapper_path, remote_dir, repo_info))
    }

    /// 构造并启动单条 `SshChannel`，并在断线回调中校验其是否为当前已建立连接的活跃通道。
    fn spawn_channel(
        &self,
        remote_command: &[String],
        initial_raw_stdin: Option<Vec<u8>>,
        preamble_arguments: Vec<String>,
        callback_core: Option<Arc<CallbackCore>>,
    ) -> Arc<SshChannel> {
        let executable = self
            .config
            .ssh_executable
            .clone()
            .unwrap_or_else(default_ssh_executable);

        let shell_command = build_remote_shell_command(&self.config, remote_command);
        let mut arguments = build_ssh_options(&self.config);
        arguments.push("--".to_owned());
        arguments.push(self.host.clone());
        arguments.push(shell_command);

        let environment = self.build_local_ssh_environment();
        let readiness_timeout = Duration::from_millis(self.config.readiness_timeout_ms.max(1));
        let cancellation_grace = Duration::from_millis(self.config.cancellation_grace_ms);

        let self_weak = self.self_weak.clone();
        let channel_slot: Arc<Mutex<Option<Weak<SshChannel>>>> = Arc::new(Mutex::new(None));
        let slot_for_callback = Arc::clone(&channel_slot);

        let on_disconnect: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let Some(conn) = self_weak.upgrade() else {
                return;
            };

            let target = lock_mutex(&slot_for_callback)
                .as_ref()
                .and_then(Weak::upgrade);

            conn.record_disconnection(target.as_ref());
        });

        let channel = Arc::new(SshChannel::spawn(SshChannelSpawn {
            executable,
            arguments,
            environment,
            initial_raw_stdin,
            has_preamble: true,
            preamble_arguments,
            callback_core,
            readiness_timeout,
            cancellation_grace,
            on_disconnect: Some(on_disconnect),
        }));

        *lock_mutex(&channel_slot) = Some(Arc::downgrade(&channel));
        channel
    }

    /// 构造运行本机 `ssh` 进程时应用的环境变量，继承宿主环境并固定英文 locale。
    fn build_local_ssh_environment(&self) -> ProcessEnvironment {
        let mut overrides: Vec<EnvOverride> = self
            .runtime
            .local_ssh_overrides()
            .into_iter()
            .map(|(key, value)| EnvOverride {
                key,
                value: Some(value),
            })
            .collect();

        overrides.push(EnvOverride {
            key: "LANG".to_owned(),
            value: Some("en_US.UTF-8".to_owned()),
        });
        overrides.push(EnvOverride {
            key: "LC_ALL".to_owned(),
            value: Some("en_US.UTF-8".to_owned()),
        });

        ProcessEnvironment {
            inherit_current: true,
            overrides,
        }
    }

    /// 解析并保存体检采集到的远端非交互环境，以便后续步骤失败时仍保留诊断提示。
    fn validate_health_environment(&self, checks: &HealthCheck) -> Result<(), SshError> {
        let env_res = checks.result(HealthStep::Environment, "environment")?;

        if env_res.exit_code() == Some(255) {
            return Err(SshError::from_ssh_result(env_res));
        }

        let env = if env_res.exit_code() == Some(0) {
            let mut excluded: HashSet<String> = self
                .config
                .remote_environment
                .iter()
                .map(|(key, _)| key.clone())
                .collect();
            excluded.insert("GIT_TERMINAL_PROMPT".to_owned());

            parse_host_environment(&env_res.stdout, &excluded)
        } else {
            None
        };

        lock_mutex(&self.state).environment = env.clone();

        #[cfg(all(test, unix))]
        self.environment_notify.notify_waiters();

        if self.is_host_scoped && env.is_none() {
            return Err(SshError::with_diagnostic(
                SshErrorKind::Deployment,
                "environment probe failed",
            ));
        }

        Ok(())
    }

    /// 校验体检步骤中的远端 Git 路径与最低版本要求（`>= 2.41.0`）。
    fn validate_health_git(&self, checks: &HealthCheck) -> Result<(), SshError> {
        let git_path_res = match checks.require(HealthStep::GitPath, SshErrorKind::GitUnavailable) {
            Ok(res) => res,

            Err(err) if err.kind == SshErrorKind::GitUnavailable => {
                let diag = self
                    .environment()
                    .map(|env| format!("PATH={}", env.search_path.join(":")));

                return Err(SshError::from_parts(
                    SshErrorKind::GitUnavailable,
                    err.result,
                    diag,
                ));
            }

            Err(err) => return Err(err),
        };

        lock_mutex(&self.state).git_executable = parse_git_executable(&git_path_res.stdout);

        let version_res = checks.require(HealthStep::GitVersion, SshErrorKind::GitUnavailable)?;
        let version_text = String::from_utf8_lossy(&version_res.stdout)
            .trim()
            .to_owned();

        if let Some(env) = lock_mutex(&self.state).environment.as_mut() {
            env.git_version = Some(version_text);
        }

        let Some(parsed_version) = parse_git_version(&version_res.stdout) else {
            return Err(SshError::with_result(SshErrorKind::GitVersion, version_res));
        };

        if !is_supported_git_version(parsed_version) {
            return Err(SshError::with_result(SshErrorKind::GitVersion, version_res));
        }

        Ok(())
    }

    /// 校验工作区目录存在性、权限、目录列举、工作树标识、状态格式与规范根路径。
    fn validate_health_repository(
        &self,
        checks: &HealthCheck,
    ) -> Result<RemoteRepositoryInfo, SshError> {
        checks.require(HealthStep::Directory, SshErrorKind::PathUnavailable)?;
        checks.require(HealthStep::Permission, SshErrorKind::PathPermission)?;
        checks.require_access(HealthStep::Listing, SshErrorKind::PathPermission)?;

        let worktree = checks.require_access(HealthStep::WorkTree, SshErrorKind::NotWorkingTree)?;

        if worktree.stdout != b"true\n" {
            return Err(SshError::with_result(
                SshErrorKind::NotWorkingTree,
                worktree,
            ));
        }

        let status = checks.require_access(HealthStep::Status, SshErrorKind::StatusFormat)?;

        if parse_status(&status.stdout).is_err() {
            return Err(SshError::with_result(SshErrorKind::StatusFormat, status));
        }

        let root = checks.require(HealthStep::Root, SshErrorKind::NotWorkingTree)?;

        let Ok(root_text) = std::str::from_utf8(&root.stdout) else {
            return Err(SshError::with_result(SshErrorKind::NotWorkingTree, root));
        };

        let Some(trimmed) = root_text.strip_suffix('\n') else {
            return Err(SshError::with_result(SshErrorKind::NotWorkingTree, root));
        };

        if !trimmed.starts_with('/') {
            return Err(SshError::with_result(SshErrorKind::NotWorkingTree, root));
        }

        Ok(RemoteRepositoryInfo {
            host: self.host.clone(),
            path: trimmed.to_owned(),
        })
    }

    /// 经当前就绪通道依次清理旧未关闭的远端会话，通道断开时留待下次重连继续。
    async fn close_unclosed_sessions(&self, channel: &Arc<SshChannel>) -> Result<(), SshError> {
        let pending = lock_mutex(&self.state).unclosed_sessions.clone();

        for session in pending {
            let exec = channel
                .execute(
                    &["close".to_owned(), session.clone()],
                    SshStdin::None,
                    &["session-close".to_owned()],
                    OutputMode::Buffered,
                    DEFAULT_STDOUT_LIMIT,
                    DEFAULT_STDERR_LIMIT,
                    None,
                    CancelToken::new(),
                )
                .await;

            let result = match exec.result {
                Ok(res) => res,

                Err(ChannelError::NotExecuted) => {
                    return Err(SshError::new(SshErrorKind::Unavailable));
                }

                Err(ChannelError::Cancelled(res))
                | Err(ChannelError::OutputLimitExceeded(res))
                | Err(ChannelError::IoFailed { result: res, .. }) => {
                    return Err(SshError::from_ssh_result(res));
                }

                Err(ChannelError::FileMissing) => {
                    return Err(SshError::new(SshErrorKind::Unavailable));
                }
            };

            if result.exit_code() == Some(255) {
                return Err(SshError::from_ssh_result(result));
            }

            {
                let mut guard = lock_mutex(&self.state);
                guard.unclosed_sessions.retain(|item| item != &session);
            }

            let closed = result.exit_code() == Some(0);
            let fields = [
                DiagnosticEntry {
                    label: "host".to_owned(),
                    value: DiagnosticField::Private(self.host.clone()),
                },
                DiagnosticEntry {
                    label: "closed".to_owned(),
                    value: DiagnosticField::Public(closed.to_string()),
                },
            ];

            emit_diagnostic(
                DIAGNOSTIC_CATEGORY,
                if closed {
                    DiagnosticLevel::Info
                } else {
                    DiagnosticLevel::Error
                },
                if closed {
                    "已关闭上一个远端会话"
                } else {
                    "上一个远端会话里的操作未能确认结束，不再重试"
                },
                &fields,
            );
        }

        Ok(())
    }

    /// 在刚刚就绪的通道上采集状态、锁标志与远端引用，构建写中断恢复快照。
    async fn reconcile_on_channel(
        &self,
        channel: &Arc<SshChannel>,
        wrapper_path: &str,
        repo_path: &str,
        git_executable: Option<&str>,
        core: &Arc<CallbackCore>,
        cancel: &CancelToken,
    ) -> Result<RemoteRecoverySnapshot, SshOperationError> {
        let remote_dir = lock_mutex(&self.state)
            .remote_directory
            .clone()
            .ok_or_else(|| {
                SshOperationError::Connection(SshError::new(SshErrorKind::Unavailable))
            })?;

        let status_args = vec![
            "status".to_owned(),
            "--porcelain=v2".to_owned(),
            "-z".to_owned(),
            "--branch".to_owned(),
            "--untracked-files=normal".to_owned(),
        ];

        let raw_status = self
            .run_wrapped_git_on_parts(
                channel,
                wrapper_path,
                &remote_dir,
                repo_path,
                git_executable,
                core,
                &status_args,
                cancel,
            )
            .await?;

        let lock_names = ["index.lock", "MERGE_HEAD", "rebase-merge", "rebase-apply"];
        let mut lock_paths = Vec::with_capacity(lock_names.len());

        for name in lock_names {
            let rev_args = vec![
                "rev-parse".to_owned(),
                "--path-format=absolute".to_owned(),
                "--git-path".to_owned(),
                name.to_owned(),
            ];

            let path_res = self
                .run_wrapped_git_on_parts(
                    channel,
                    wrapper_path,
                    &remote_dir,
                    repo_path,
                    git_executable,
                    core,
                    &rev_args,
                    cancel,
                )
                .await?;

            let trimmed = path_res
                .stdout
                .strip_suffix(b"\n")
                .unwrap_or(&path_res.stdout);
            lock_paths.push(String::from_utf8_lossy(trimmed).into_owned());
        }

        let refs_args = vec![
            "for-each-ref".to_owned(),
            "--format=%(refname)%00%(objectname)".to_owned(),
            "refs/remotes".to_owned(),
        ];

        let references_res = self
            .run_wrapped_git_on_parts(
                channel,
                wrapper_path,
                &remote_dir,
                repo_path,
                git_executable,
                core,
                &refs_args,
                cancel,
            )
            .await?;

        let mut inspect_args = Vec::with_capacity(1 + lock_paths.len());
        inspect_args.push("inspect".to_owned());
        inspect_args.extend(lock_paths.iter().cloned());

        let inspect_exec = channel
            .execute(
                &inspect_args,
                SshStdin::None,
                &["inspect".to_owned()],
                OutputMode::Buffered,
                DEFAULT_STDOUT_LIMIT,
                DEFAULT_STDERR_LIMIT,
                None,
                cancel.clone(),
            )
            .await;

        let inspect_res = match inspect_exec.result {
            Ok(res) => res,
            Err(ChannelError::NotExecuted) => {
                return Err(SshOperationError::Connection(SshError::new(
                    SshErrorKind::Unavailable,
                )));
            }
            Err(ChannelError::Cancelled(res)) => return Err(SshOperationError::Cancelled(res)),
            Err(ChannelError::OutputLimitExceeded(res)) => {
                return Err(SshOperationError::OutputLimitExceeded(res));
            }
            Err(ChannelError::IoFailed { result, diagnostic }) => {
                return Err(SshOperationError::IoFailed { result, diagnostic });
            }
            Err(ChannelError::FileMissing) => {
                return Err(SshOperationError::Connection(SshError::new(
                    SshErrorKind::ProtocolFailure,
                )));
            }
        };

        if inspect_res.exit_code() == Some(255) {
            return Err(SshOperationError::Connection(SshError::with_result(
                SshErrorKind::Unavailable,
                inspect_res,
            )));
        }

        if inspect_res.exit_code() != Some(0) {
            return Err(SshOperationError::Connection(SshError::with_result(
                SshErrorKind::ProtocolFailure,
                inspect_res,
            )));
        }

        let flags =
            parse_inspect_flags(&inspect_res.stdout, lock_paths.len()).ok_or_else(|| {
                SshOperationError::Connection(SshError::with_result(
                    SshErrorKind::ProtocolFailure,
                    inspect_res,
                ))
            })?;

        if parse_status(&raw_status.stdout).is_err() {
            return Err(SshOperationError::Connection(SshError::with_result(
                SshErrorKind::StatusFormat,
                raw_status,
            )));
        }

        let remote_references = parse_remote_references(&references_res.stdout)
            .map_err(SshOperationError::Connection)?;

        let now = SystemTime::now().duration_since(UNIX_EPOCH);

        let checked_at_unix_secs = now
            .as_ref()
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0);

        let checked_at_unix_secs_f64 = now.as_ref().map(|d| d.as_secs_f64()).unwrap_or(0.0);

        Ok(RemoteRecoverySnapshot {
            raw_status_porcelain_v2: raw_status.stdout,
            index_locked: flags[0],
            merging: flags[1],
            rebasing: flags[2] || flags[3],
            checked_at_unix_secs,
            checked_at_unix_secs_f64,
            remote_references,
        })
    }

    /// 核对专用：直接在指定通道上执行一条非交互只读 Git 命令。
    #[allow(clippy::too_many_arguments)]
    async fn run_wrapped_git_on_parts(
        &self,
        channel: &Arc<SshChannel>,
        wrapper_path: &str,
        remote_dir: &str,
        repo_path: &str,
        git_executable: Option<&str>,
        core: &Arc<CallbackCore>,
        arguments: &[String],
        cancel: &CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        let git = select_git_command(arguments, git_executable);
        let scopes = self.runtime.credential_scopes();

        let mut command = Vec::new();
        command.push(git);
        command.push("-C".to_owned());
        command.push(repo_path.to_owned());
        command.extend(global_git_options().iter().map(|opt| (*opt).to_owned()));
        command.extend(build_callback_options(wrapper_path, &scopes));
        command.extend(arguments.iter().cloned());

        self.run_operation_on(
            channel,
            wrapper_path,
            remote_dir,
            core,
            &command,
            arguments,
            SshStdin::None,
            &[0],
            OutputMode::Buffered,
            false,
            false,
            None,
            cancel.clone(),
        )
        .await
    }

    /// 通过当前连接持有的活跃通道与会话执行包装器 `run` 操作。
    #[allow(clippy::too_many_arguments)]
    async fn run_operation(
        &self,
        command: &[String],
        result_arguments: &[String],
        stdin: SshStdin,
        accepted_exit_codes: &[i32],
        output_mode: OutputMode,
        allows_interaction: bool,
        writing: bool,
        sink: Option<Arc<dyn SshOperationSink>>,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        let (channel, wrapper_path, remote_dir, core) = {
            let guard = lock_mutex(&self.state);
            (
                guard.channel.clone(),
                guard.wrapper_path.clone(),
                guard.remote_directory.clone(),
                guard.callback_core.clone(),
            )
        };

        let (Some(channel), Some(wrapper_path), Some(remote_dir), Some(core)) =
            (channel, wrapper_path, remote_dir, core)
        else {
            return Err(SshOperationError::Connection(SshError::new(
                SshErrorKind::Unavailable,
            )));
        };

        self.run_operation_on(
            &channel,
            &wrapper_path,
            &remote_dir,
            &core,
            command,
            result_arguments,
            stdin,
            accepted_exit_codes,
            output_mode,
            allows_interaction,
            writing,
            sink,
            cancel,
        )
        .await
    }

    /// 执行核心操作流程：分配 UUID、登记回调、流式过滤完成帧与口令脱敏、异常时发送 `CANCEL` 确认。
    #[allow(clippy::too_many_arguments)]
    async fn run_operation_on(
        &self,
        channel: &Arc<SshChannel>,
        wrapper_path: &str,
        remote_dir: &str,
        core: &Arc<CallbackCore>,
        command: &[String],
        result_arguments: &[String],
        stdin: SshStdin,
        accepted_exit_codes: &[i32],
        output_mode: OutputMode,
        allows_interaction: bool,
        writing: bool,
        sink: Option<Arc<dyn SshOperationSink>>,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        let _active_guard = ActiveOperationGuard::new(self);
        let op_uuid = generate_uuid_v4()
            .map_err(|_| SshOperationError::Connection(SshError::new(SshErrorKind::Deployment)))?;

        core.register(&op_uuid, allows_interaction);
        let _op_guard = CallbackOperationGuard::new(Arc::clone(core), op_uuid.clone());

        let grace_ms = self
            .config
            .cancellation_grace_ms
            .min(MAX_CANCELLATION_GRACE_SECS * 1000);
        let grace_secs = format_grace_secs(grace_ms);

        let mut wrapped_command = Vec::with_capacity(4 + command.len());
        wrapped_command.push("run".to_owned());
        wrapped_command.push(remote_dir.to_owned());
        wrapped_command.push(op_uuid.clone());
        wrapped_command.push(grace_secs);
        wrapped_command.extend(command.iter().cloned());

        let stream_adapter = Arc::new(OperationOutputAdapter::new(
            result_arguments,
            &op_uuid,
            Arc::clone(core),
            sink.clone(),
        ));

        let execution = channel
            .execute(
                &wrapped_command,
                stdin,
                result_arguments,
                output_mode,
                DEFAULT_STDOUT_LIMIT,
                DEFAULT_STDERR_LIMIT,
                Some(Arc::clone(&stream_adapter) as Arc<dyn ChannelOutputSink>),
                cancel.clone(),
            )
            .await;

        let secrets = core.sensitive_values(&op_uuid);

        match execution.result {
            Ok(raw) => {
                lock_mutex(&self.state).channel_commands += 1;

                match stream_adapter.complete(raw, &secrets) {
                    Ok(cleaned) => {
                        if let Some(code) = cleaned.exit_code()
                            && accepted_exit_codes.contains(&code)
                        {
                            Ok(cleaned)
                        } else {
                            Err(SshOperationError::CommandFailed(cleaned))
                        }
                    }

                    Err(SshOperationError::Connection(conn_err)) => {
                        if matches!(
                            conn_err.kind,
                            SshErrorKind::Unavailable | SshErrorKind::ProtocolFailure
                        ) {
                            let mut guard = lock_mutex(&self.state);
                            guard.requires_reconciliation |= writing;
                            drop(guard);
                            self.set_failure_and_unavailable(conn_err.clone());
                        }

                        Err(SshOperationError::Connection(conn_err))
                    }

                    Err(other) => Err(other),
                }
            }

            Err(ChannelError::NotExecuted) => {
                if cancel.is_cancelled() {
                    return Err(SshOperationError::Cancelled(RemoteCommandResult::new(
                        result_arguments.to_vec(),
                        Vec::new(),
                        Vec::new(),
                        None,
                        true,
                    )));
                }

                {
                    let mut guard = lock_mutex(&self.state);
                    guard.requires_reconciliation |= writing;
                }

                let err = SshError::new(SshErrorKind::Unavailable);
                self.set_failure_and_unavailable(err.clone());
                Err(SshOperationError::Connection(err))
            }

            Err(err) => {
                lock_mutex(&self.state).channel_commands += 1;
                stream_adapter.flush_remaining(&secrets);

                let _ = wrapper_path;

                let confirmed = if execution.request_id != 0 {
                    let grace_u32 = u32::try_from(grace_ms).unwrap_or(30_000);
                    let confirmed = channel
                        .cancel_remote(execution.request_id, &op_uuid, grace_u32)
                        .await;
                    self.emit_cancel_diagnostic(confirmed);
                    confirmed
                } else {
                    false
                };

                let (partial, outcome) = match err {
                    ChannelError::Cancelled(res) => {
                        let redacted = stream_adapter.redact_result(res, &secrets);
                        let out = SshOperationError::Cancelled(redacted.clone());
                        (redacted, out)
                    }

                    ChannelError::OutputLimitExceeded(res) => {
                        let redacted = stream_adapter.redact_result(res, &secrets);
                        let out = SshOperationError::OutputLimitExceeded(redacted.clone());
                        (redacted, out)
                    }

                    ChannelError::IoFailed { result, diagnostic } => {
                        let redacted = stream_adapter.redact_result(result, &secrets);
                        let out = SshOperationError::IoFailed {
                            result: redacted.clone(),
                            diagnostic,
                        };
                        (redacted, out)
                    }

                    ChannelError::NotExecuted | ChannelError::FileMissing => {
                        let empty = RemoteCommandResult::new(
                            result_arguments.to_vec(),
                            Vec::new(),
                            Vec::new(),
                            None,
                            false,
                        );
                        let out = SshOperationError::CommandFailed(empty.clone());
                        (empty, out)
                    }
                };

                if !confirmed {
                    lock_mutex(&self.state).requires_reconciliation |= writing;

                    return Err(SshOperationError::Connection(SshError::with_result(
                        SshErrorKind::CancellationUnconfirmed,
                        partial,
                    )));
                }

                Err(outcome)
            }
        }
    }

    /// 通用包装器写操作入口，处理打开、规范代理、写锁申请与 `run_operation`。
    async fn perform_wrapper_write<F>(
        &self,
        result_arguments: &[&str],
        stdin: SshStdin,
        accepted_exit_codes: &[i32],
        transaction_id: Option<u64>,
        cancel: CancelToken,
        build_command: F,
    ) -> Result<RemoteCommandResult, SshOperationError>
    where
        F: FnOnce(&str) -> Vec<String>,
    {
        let owned_args: Vec<String> = result_arguments
            .iter()
            .map(|item| (*item).to_owned())
            .collect();

        if cancel.is_cancelled() {
            return Err(SshOperationError::Cancelled(RemoteCommandResult::new(
                owned_args,
                Vec::new(),
                Vec::new(),
                None,
                true,
            )));
        }

        if self.repository().is_none() && !self.is_host_scoped {
            self.open().await?;
        }

        if let Some(canonical) = self.canonical_target() {
            return Box::pin(canonical.perform_wrapper_write(
                result_arguments,
                stdin,
                accepted_exit_codes,
                transaction_id,
                cancel,
                build_command,
            ))
            .await;
        }

        let repo_path = self
            .repository()
            .map(|repo| repo.path)
            .unwrap_or_else(|| self.requested_path.clone());
        let repo_key = SshQuotaPool::repo_key(&self.host, &repo_path);

        let _permit = self
            .runtime
            .quota()
            .acquire(
                &self.host,
                Some(&repo_key),
                true,
                transaction_id,
                Some(&cancel),
            )
            .await
            .map_err(|_: QuotaCancelled| {
                SshOperationError::Cancelled(RemoteCommandResult::new(
                    owned_args.clone(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    true,
                ))
            })?;

        self.ensure_ready_for_operation(true)?;

        let wrapper = self.wrapper_path().ok_or_else(|| {
            SshOperationError::Connection(SshError::new(SshErrorKind::Unavailable))
        })?;

        let command = build_command(&wrapper);

        self.run_operation(
            &command,
            &owned_args,
            stdin,
            accepted_exit_codes,
            OutputMode::Buffered,
            true,
            true,
            None,
            cancel,
        )
        .await
    }

    /// 直接在就绪通道上执行非 `run` 包装器只读子命令（如 `read`、`inspect`）。
    async fn perform_query_command(
        &self,
        command: &[String],
        result_arguments: &[String],
        stdout_limit: usize,
        cancel: CancelToken,
    ) -> Result<RemoteCommandResult, SshOperationError> {
        if cancel.is_cancelled() {
            return Err(SshOperationError::Cancelled(RemoteCommandResult::new(
                result_arguments.to_vec(),
                Vec::new(),
                Vec::new(),
                None,
                true,
            )));
        }

        if self.repository().is_none() && !self.is_host_scoped {
            self.open().await?;
        }

        if let Some(canonical) = self.canonical_target() {
            return Box::pin(canonical.perform_query_command(
                command,
                result_arguments,
                stdout_limit,
                cancel,
            ))
            .await;
        }

        let label = result_arguments
            .first()
            .map(String::as_str)
            .unwrap_or("query");
        let _permit = self.acquire_query_permit(&cancel, label).await?;
        self.ensure_query_ready()?;

        let channel = lock_mutex(&self.state).channel.clone();

        let _active_guard = ActiveOperationGuard::new(self);

        let Some(channel) = channel else {
            return Err(SshOperationError::Connection(SshError::new(
                SshErrorKind::Unavailable,
            )));
        };

        let execution = channel
            .execute(
                command,
                SshStdin::None,
                result_arguments,
                OutputMode::Buffered,
                stdout_limit,
                DEFAULT_STDERR_LIMIT,
                None,
                cancel.clone(),
            )
            .await;

        match execution.result {
            Ok(result) => {
                lock_mutex(&self.state).channel_commands += 1;
                Ok(result)
            }

            Err(ChannelError::NotExecuted) => {
                if cancel.is_cancelled() {
                    Err(SshOperationError::Cancelled(RemoteCommandResult::new(
                        result_arguments.to_vec(),
                        Vec::new(),
                        Vec::new(),
                        None,
                        true,
                    )))
                } else {
                    let err = SshError::new(SshErrorKind::Unavailable);
                    self.set_failure_and_unavailable(err.clone());
                    Err(SshOperationError::Connection(err))
                }
            }

            Err(ChannelError::Cancelled(res)) => Err(SshOperationError::Cancelled(res)),
            Err(ChannelError::OutputLimitExceeded(res)) => {
                Err(SshOperationError::OutputLimitExceeded(res))
            }
            Err(ChannelError::IoFailed { result, diagnostic }) => {
                Err(SshOperationError::IoFailed { result, diagnostic })
            }
            Err(ChannelError::FileMissing) => Err(SshOperationError::Connection(SshError::new(
                SshErrorKind::ProtocolFailure,
            ))),
        }
    }

    /// 获取只读查询所需的主机并发槽位。
    async fn acquire_query_permit(
        &self,
        cancel: &CancelToken,
        label: &str,
    ) -> Result<super::quota::QuotaPermit, SshOperationError> {
        let repo_key = if self.is_host_scoped {
            None
        } else {
            let path = self
                .repository()
                .map(|repo| repo.path)
                .unwrap_or_else(|| self.requested_path.clone());
            Some(SshQuotaPool::repo_key(&self.host, &path))
        };

        self.runtime
            .quota()
            .acquire(&self.host, repo_key.as_deref(), false, None, Some(cancel))
            .await
            .map_err(|_: QuotaCancelled| {
                SshOperationError::Cancelled(empty_command_result(&[label]))
            })
    }

    /// 获得执行槽后校验仓库连接状态、写核对标志及写入前的通道活性。
    fn ensure_ready_for_operation(&self, writing: bool) -> Result<(), SshOperationError> {
        let guard = lock_mutex(&self.state);

        if guard.state != SshConnectionState::Connected {
            let err = guard
                .failure
                .clone()
                .unwrap_or_else(|| SshError::new(SshErrorKind::Unavailable));
            return Err(SshOperationError::Connection(err));
        }

        if writing && guard.requires_reconciliation {
            return Err(SshOperationError::Connection(SshError::new(
                SshErrorKind::InterruptedWrite,
            )));
        }

        if writing && !guard.channel.as_ref().is_some_and(|ch| ch.is_ready()) {
            let err = SshError::new(SshErrorKind::Unavailable);
            drop(guard);
            self.set_failure_and_unavailable(err.clone());
            return Err(SshOperationError::Connection(err));
        }

        Ok(())
    }

    /// 获得主机槽位后校验主机连接是否处于就绪状态。
    fn ensure_ready_for_host_operation(&self) -> Result<(), SshOperationError> {
        let guard = lock_mutex(&self.state);

        if guard.state != SshConnectionState::Connected
            || !guard.channel.as_ref().is_some_and(|ch| ch.is_ready())
        {
            let err = guard
                .failure
                .clone()
                .unwrap_or_else(|| SshError::new(SshErrorKind::Unavailable));
            drop(guard);
            self.set_failure_and_unavailable(err.clone());
            return Err(SshOperationError::Connection(err));
        }

        Ok(())
    }

    /// 获得只读查询槽位后校验连接状态。
    fn ensure_query_ready(&self) -> Result<(), SshOperationError> {
        let guard = lock_mutex(&self.state);

        if guard.state != SshConnectionState::Connected {
            let err = guard
                .failure
                .clone()
                .unwrap_or_else(|| SshError::new(SshErrorKind::Unavailable));
            return Err(SshOperationError::Connection(err));
        }

        Ok(())
    }

    /// 连接建立失败时尽力清理已分配的远端会话、关闭通道并记录错误与 `Unavailable`。
    async fn tear_down_failed_connect(&self, err: SshError) {
        self.tear_down_graceful().await;
        self.set_failure_and_unavailable(err);
    }

    /// 优雅清理活跃通道、尽量经通道发送 `close` 清理远端会话、停用回调核心与空闲监控。
    async fn tear_down_graceful(&self) {
        let (channel, remote_dir, core, monitor) = {
            let mut guard = lock_mutex(&self.state);
            let monitor = guard.idle_monitor.take();
            let channel = guard.channel.take();
            let remote_dir = guard.remote_directory.take();
            let core = guard.callback_core.take();
            guard.wrapper_path = None;
            (channel, remote_dir, core, monitor)
        };

        if let Some(handle) = monitor {
            handle.abort();
        }

        if let (Some(ch), Some(dir)) = (&channel, &remote_dir) {
            let mut closed_ok = false;

            if ch.is_ready() {
                let exec = ch
                    .execute(
                        &["close".to_owned(), dir.clone()],
                        SshStdin::None,
                        &["session-close".to_owned()],
                        OutputMode::Buffered,
                        DEFAULT_STDOUT_LIMIT,
                        DEFAULT_STDERR_LIMIT,
                        None,
                        CancelToken::new(),
                    )
                    .await;

                if let Ok(res) = exec.result
                    && res.exit_code() == Some(0)
                {
                    closed_ok = true;
                }
            }

            if !closed_ok {
                let mut guard = lock_mutex(&self.state);

                if !guard.unclosed_sessions.contains(dir) {
                    guard.unclosed_sessions.push(dir.clone());
                }

                let fields = [DiagnosticEntry {
                    label: "host".to_owned(),
                    value: DiagnosticField::Private(self.host.clone()),
                }];
                emit_diagnostic(
                    DIAGNOSTIC_CATEGORY,
                    DiagnosticLevel::Error,
                    "远端会话未能关闭，重新连接后再关闭",
                    &fields,
                );
            }
        }

        if let Some(ch) = channel {
            ch.close_and_wait().await;
        }

        if let Some(core) = core {
            core.close();
        }
    }

    /// 通道意外断开时把远端会话目录移入未关闭队列并切为 `Unavailable`。
    fn record_disconnection(&self, expected_channel: Option<&Arc<SshChannel>>) {
        let (core, monitor) = {
            let mut guard = lock_mutex(&self.state);

            if let Some(expected) = expected_channel {
                let matches = guard.state == SshConnectionState::Connected
                    && guard
                        .channel
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, expected));

                if !matches {
                    return;
                }
            }

            guard.channel = None;
            guard.wrapper_path = None;

            if let Some(dir) = guard.remote_directory.take()
                && !guard.unclosed_sessions.contains(&dir)
            {
                guard.unclosed_sessions.push(dir);
            }

            if guard.failure.is_none() {
                guard.failure = Some(SshError::new(SshErrorKind::Unavailable));
            }

            (guard.callback_core.take(), guard.idle_monitor.take())
        };

        if let Some(handle) = monitor {
            handle.abort();
        }

        if let Some(core) = core {
            core.close();
        }

        self.update_state(SshConnectionState::Unavailable);
    }

    /// 启动后台空闲回收监控任务，无活跃命令持续超过 `idle_timeout_secs` 时自动关闭。
    fn start_idle_monitor(&self) {
        if self.config.idle_timeout_secs == 0 {
            return;
        }

        let Some(self_arc) = self.self_weak.upgrade() else {
            return;
        };

        let idle_limit = Duration::from_secs(self.config.idle_timeout_secs);

        let handle = tokio::spawn(async move {
            loop {
                sleep(IDLE_CHECK_INTERVAL).await;

                let (should_exit, should_close) = {
                    let guard = lock_mutex(&self_arc.state);

                    if guard.state != SshConnectionState::Connected
                        || !guard.channel.as_ref().is_some_and(|ch| ch.is_ready())
                    {
                        (true, false)
                    } else if guard.active_operations == 0
                        && guard.last_command_at.elapsed() >= idle_limit
                    {
                        (true, true)
                    } else {
                        (false, false)
                    }
                };

                if should_close {
                    self_arc.close().await;
                    return;
                }

                if should_exit {
                    return;
                }
            }
        });

        let previous = lock_mutex(&self.state).idle_monitor.replace(handle);

        if let Some(old) = previous {
            old.abort();
        }
    }

    /// 为子目录重定向连接建立规范连接状态镜像订阅。
    fn attach_canonical_mirror(&self, canonical: &Arc<SshConnection>) {
        self.detach_canonical_mirror();

        let Some(self_arc) = self.self_weak.upgrade() else {
            return;
        };

        let canonical_arc = Arc::clone(canonical);
        let observer = Arc::new(CanonicalMirrorObserver {
            target: Arc::downgrade(&self_arc),
            canonical: Arc::downgrade(&canonical_arc),
        });

        let observer_id = canonical.add_state_observer(observer);
        lock_mutex(&self.state).canonical_mirror_id = Some((canonical_arc, observer_id));
    }

    /// 解除子目录连接在规范连接上的状态镜像订阅。
    fn detach_canonical_mirror(&self) {
        let mirror = lock_mutex(&self.state).canonical_mirror_id.take();

        if let Some((canonical, id)) = mirror {
            canonical.remove_state_observer(id);
        }
    }

    /// 确认运行时已提供非空远端包装器资源，缺失时记录部署失败并返回错误。
    fn ensure_wrapper_available(&self) -> Result<(), SshError> {
        let wrapper = self.runtime.wrapper();

        if wrapper.filename.is_empty() || wrapper.source.is_empty() {
            let err = SshError::new(SshErrorKind::Deployment);
            self.set_failure_and_unavailable(err.clone());
            return Err(err);
        }

        Ok(())
    }

    /// 更新连接失败信息并切为 `Unavailable`。
    fn set_failure_and_unavailable(&self, err: SshError) {
        lock_mutex(&self.state).failure = Some(err);
        self.update_state(SshConnectionState::Unavailable);
    }

    /// 广播连接生命周期状态变更并在真正变化时按诊断日志规范记录状态转移。
    fn update_state(&self, new_state: SshConnectionState) {
        let (changed, old_state, failure_kind, observers) = {
            let mut guard = lock_mutex(&self.state);
            let old_state = guard.state;
            let changed = old_state != new_state;
            guard.state = new_state;

            let failure_kind = if new_state == SshConnectionState::Unavailable {
                guard
                    .failure
                    .as_ref()
                    .map(|err| err.kind.as_str().to_owned())
                    .unwrap_or_else(|| "-".to_owned())
            } else {
                "-".to_owned()
            };

            let observers: Vec<Arc<dyn SshStateObserver>> =
                guard.observers.values().cloned().collect();

            (changed, old_state, failure_kind, observers)
        };

        if changed {
            let fields = [
                DiagnosticEntry {
                    label: "host".to_owned(),
                    value: DiagnosticField::Private(self.host.clone()),
                },
                DiagnosticEntry {
                    label: "from".to_owned(),
                    value: DiagnosticField::Public(old_state.as_str().to_owned()),
                },
                DiagnosticEntry {
                    label: "to".to_owned(),
                    value: DiagnosticField::Public(new_state.as_str().to_owned()),
                },
                DiagnosticEntry {
                    label: "failure".to_owned(),
                    value: DiagnosticField::Public(failure_kind),
                },
            ];

            emit_diagnostic(
                DIAGNOSTIC_CATEGORY,
                DiagnosticLevel::Info,
                &format!("连接状态 {} → {}", old_state.as_str(), new_state.as_str()),
                &fields,
            );
        }

        for observer in observers {
            observer.on_state_changed(new_state);
        }
    }

    /// 记录远端取消确认结果日志。
    fn emit_cancel_diagnostic(&self, confirmed: bool) {
        let fields = [
            DiagnosticEntry {
                label: "host".to_owned(),
                value: DiagnosticField::Private(self.host.clone()),
            },
            DiagnosticEntry {
                label: "confirmed".to_owned(),
                value: DiagnosticField::Public(confirmed.to_string()),
            },
        ];

        emit_diagnostic(
            DIAGNOSTIC_CATEGORY,
            if confirmed {
                DiagnosticLevel::Info
            } else {
                DiagnosticLevel::Error
            },
            if confirmed {
                "远端取消已确认，进程组已退出"
            } else {
                "远端取消未得到确认"
            },
            &fields,
        );
    }

    /// 判断主机级连接的常驻通道、状态与远端环境是否均已就绪。
    fn is_host_channel_ready(&self) -> bool {
        let guard = lock_mutex(&self.state);

        guard.state == SshConnectionState::Connected
            && guard.environment.is_some()
            && guard.channel.as_ref().is_some_and(|ch| ch.is_ready())
    }

    /// 确定性等待直到远端非交互环境信息完成探测并写入连接状态。
    #[cfg(all(test, unix))]
    pub(crate) async fn wait_for_environment(&self) {
        loop {
            let notified = self.environment_notify.notified();
            tokio::pin!(notified);

            // 先注册唤醒器再检查条件，防止并发唤醒丢失。
            notified.as_mut().enable();

            if self.environment().is_some() {
                return;
            }

            notified.await;
        }
    }

    /// 供单元测试核对当前活跃操作计数是否归零，确保查询与下载路径无计数泄漏。
    #[cfg(all(test, unix))]
    pub(crate) fn active_operations_count(&self) -> usize {
        lock_mutex(&self.state).active_operations
    }

    /// 返回当前连接的规范连接目标（若有）。
    fn canonical_target(&self) -> Option<Arc<SshConnection>> {
        lock_mutex(&self.state).canonical.clone()
    }
}

impl Drop for SshConnection {
    fn drop(&mut self) {
        let (monitor, mirror, core, channel) = {
            let mut guard = lock_mutex(&self.state);
            (
                guard.idle_monitor.take(),
                guard.canonical_mirror_id.take(),
                guard.callback_core.take(),
                guard.channel.take(),
            )
        };

        if let Some(handle) = monitor {
            handle.abort();
        }

        if let Some((canonical, id)) = mirror {
            canonical.remove_state_observer(id);
        }

        if let Some(ch) = channel {
            ch.close();
        }

        if let Some(core) = core {
            core.close();
        }
    }
}

/// 将规范工作区连接的状态、诊断与恢复快照镜像到子目录连接观察者。
struct CanonicalMirrorObserver {
    /// 子目录连接弱引用。
    target: Weak<SshConnection>,

    /// 规范连接弱引用。
    canonical: Weak<SshConnection>,
}

impl SshStateObserver for CanonicalMirrorObserver {
    fn on_state_changed(&self, state: SshConnectionState) {
        let (Some(target), Some(canonical)) = (self.target.upgrade(), self.canonical.upgrade())
        else {
            return;
        };

        let failure = canonical.failure();
        let recovery = canonical.recovery();
        let repository = canonical.repository();
        let environment = canonical.environment();

        {
            let mut guard = lock_mutex(&target.state);
            guard.failure = failure;
            guard.recovery = recovery;
            guard.environment = environment;

            if let Some(repo) = repository {
                guard.repository = Some(repo);
            }
        }

        target.update_state(state);
    }
}

/// 包装 `OutputFilter` 与 `OutputRedactor` 的实时流适配器，确保 stderr 完成帧剥离与双向口令实时脱敏。
struct OperationOutputAdapter {
    /// 关联操作 UUID。
    operation: String,

    /// 关联回调核心，用于动态提取最新口令集合。
    core: Arc<CallbackCore>,

    /// 上层事件接收端。
    sink: Option<Arc<dyn SshOperationSink>>,

    /// 受锁保护的流过滤器与脱敏器状态。
    inner: Mutex<OperationOutputState>,
}

/// `OperationOutputAdapter` 内部流状态。
struct OperationOutputState {
    /// 延迟剥离完成帧的过滤器。
    filter: OutputFilter,

    /// 跨块口令脱敏器。
    redactor: OutputRedactor,
}

impl OperationOutputAdapter {
    /// 为单次远端操作构建实时脱敏与完成帧剥离适配器。
    fn new(
        arguments: &[String],
        operation: &str,
        core: Arc<CallbackCore>,
        sink: Option<Arc<dyn SshOperationSink>>,
    ) -> Self {
        Self {
            operation: operation.to_owned(),
            core,
            sink,
            inner: Mutex::new(OperationOutputState {
                filter: OutputFilter::new(operation),
                redactor: OutputRedactor::new(arguments),
            }),
        }
    }

    /// 处理命令正常结束时收集到的原始结果，剥离完成帧并执行完整脱敏。
    fn complete(
        &self,
        raw: RemoteCommandResult,
        secrets: &[Vec<u8>],
    ) -> Result<RemoteCommandResult, SshOperationError> {
        let mut guard = lock_mutex(&self.inner);

        match guard.filter.completed(raw) {
            Ok((cleaned, trailing_stderr)) => {
                if !trailing_stderr.is_empty() {
                    let chunk = guard
                        .redactor
                        .push_stderr(&trailing_stderr, secrets)
                        .into_owned();

                    if !chunk.is_empty()
                        && let Some(sink) = &self.sink
                    {
                        sink.on_event(SshOperationEvent::Stderr(chunk));
                    }
                }

                let (out_tail, err_tail) = guard.redactor.finish(secrets);
                emit_tails(self.sink.as_deref(), out_tail, err_tail);

                Ok(guard.redactor.redact_result(cleaned, secrets))
            }

            Err(SshOperationError::Cancelled(cleaned)) => {
                let (out_tail, err_tail) = guard.redactor.finish(secrets);
                emit_tails(self.sink.as_deref(), out_tail, err_tail);
                Err(SshOperationError::Cancelled(
                    guard.redactor.redact_result(cleaned, secrets),
                ))
            }

            Err(SshOperationError::Connection(mut conn_err)) => {
                let drained = guard.filter.drain_tail();

                if !drained.is_empty() {
                    let chunk = guard.redactor.push_stderr(&drained, secrets).into_owned();

                    if !chunk.is_empty()
                        && let Some(sink) = &self.sink
                    {
                        sink.on_event(SshOperationEvent::Stderr(chunk));
                    }
                }

                let (out_tail, err_tail) = guard.redactor.finish(secrets);
                emit_tails(self.sink.as_deref(), out_tail, err_tail);

                conn_err.result = conn_err
                    .result
                    .map(|res| guard.redactor.redact_result(res, secrets));
                Err(SshOperationError::Connection(conn_err))
            }

            Err(other) => {
                let (out_tail, err_tail) = guard.redactor.finish(secrets);
                emit_tails(self.sink.as_deref(), out_tail, err_tail);
                Err(other)
            }
        }
    }

    /// 在通道级错误中止时排空脱敏器滞留尾部字节并推送给实时接收端。
    fn flush_remaining(&self, secrets: &[Vec<u8>]) {
        let mut guard = lock_mutex(&self.inner);
        let (out_tail, err_tail) = guard.redactor.finish(secrets);
        emit_tails(self.sink.as_deref(), out_tail, err_tail);
    }

    /// 对结果中的 `stdout` 与 `stderr` 执行完整口令脱敏。
    fn redact_result(
        &self,
        result: RemoteCommandResult,
        secrets: &[Vec<u8>],
    ) -> RemoteCommandResult {
        lock_mutex(&self.inner)
            .redactor
            .redact_result(result, secrets)
    }
}

impl ChannelOutputSink for OperationOutputAdapter {
    fn on_output(&self, data: &[u8], is_error: bool) {
        let secrets = self.core.sensitive_values(&self.operation);
        let mut guard = lock_mutex(&self.inner);

        if is_error {
            let safe = guard.filter.receive_stderr(data);

            if safe.is_empty() {
                return;
            }

            let redacted = guard.redactor.push_stderr(&safe, &secrets).into_owned();

            if !redacted.is_empty()
                && let Some(sink) = &self.sink
            {
                sink.on_event(SshOperationEvent::Stderr(redacted));
            }
        } else {
            let redacted = guard.redactor.push_stdout(data, &secrets).into_owned();

            if !redacted.is_empty()
                && let Some(sink) = &self.sink
            {
                sink.on_event(SshOperationEvent::Stdout(redacted));
            }
        }
    }
}

/// 活跃操作计数与最后命令时间戳守卫，确保操作中途退出或提前返回也能递减计数。
struct ActiveOperationGuard<'a> {
    /// 所属连接引用。
    connection: &'a SshConnection,
}

impl<'a> ActiveOperationGuard<'a> {
    /// 构造守卫并立即递增活跃计数。
    fn new(connection: &'a SshConnection) -> Self {
        lock_mutex(&connection.state).active_operations += 1;
        Self { connection }
    }
}

impl Drop for ActiveOperationGuard<'_> {
    fn drop(&mut self) {
        let mut guard = lock_mutex(&self.connection.state);
        guard.active_operations = guard.active_operations.saturating_sub(1);
        guard.last_command_at = Instant::now();
    }
}

/// 回调核心操作注册 RAII 守卫，退出时自动注销操作并清空敏感口令缓存。
struct CallbackOperationGuard {
    /// 回调核心句柄。
    core: Arc<CallbackCore>,

    /// 当前操作 UUID。
    operation: String,
}

impl CallbackOperationGuard {
    /// 创建回调操作生命周期守卫。
    fn new(core: Arc<CallbackCore>, operation: String) -> Self {
        Self { core, operation }
    }
}

impl Drop for CallbackOperationGuard {
    fn drop(&mut self) {
        self.core.unregister(&self.operation);
    }
}

/// 按 `crate::git::command::is_git_read_only` 的严格规则判断远端 Git 命令是否为纯只读查询。
pub fn is_git_read_only(arguments: &[String]) -> bool {
    crate::git::command::is_git_read_only(arguments)
}

/// 只读 Git 命令优先直接执行体检找到的绝对路径，绕过 macOS `/usr/bin/git` shim 开销。
fn select_git_command(arguments: &[String], executable: Option<&str>) -> String {
    match executable {
        Some(path) if is_git_read_only(arguments) => path.to_owned(),
        _ => "git".to_owned(),
    }
}

/// 使用安全随机字节生成符合 RFC 4122 规范的小写 UUID v4 字符串。
pub(crate) fn generate_uuid_v4() -> Result<String, crate::foundation::FoundationError> {
    let mut bytes = random_bytes(16)?;
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;

    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    ))
}

/// 从 `Session` 步骤或部署前导标准输出解析包装器路径与远端会话目录。
pub(crate) fn parse_session_output(output: &[u8]) -> Result<(String, String), ()> {
    let text = std::str::from_utf8(output).map_err(|_| ())?;
    let trimmed = text.strip_suffix('\n').ok_or(())?;
    let (wrapper_part, session_part) = trimmed.rsplit_once('\n').ok_or(())?;

    if !wrapper_part.starts_with('/') || !session_part.starts_with("/tmp/spooky-") {
        return Err(());
    }

    Ok((wrapper_part.to_owned(), session_part.to_owned()))
}

/// 解析包装器 `inspect` 子命令输出的多行 `0`/`1` 存在标记。
fn parse_inspect_flags(output: &[u8], expected_count: usize) -> Option<Vec<bool>> {
    let text = std::str::from_utf8(output).ok()?;
    let lines: Vec<&str> = text.split('\n').filter(|line| !line.is_empty()).collect();

    if lines.len() != expected_count {
        return None;
    }

    let mut flags = Vec::with_capacity(expected_count);

    for line in lines {
        match line {
            "0" => flags.push(false),
            "1" => flags.push(true),
            _ => return None,
        }
    }

    Some(flags)
}

/// 格式化传给 `run` 命令的宽限秒数字符串（合法十进制且严格 `<= 30`）。
pub(crate) fn format_grace_secs(grace_ms: u64) -> String {
    let capped_ms = grace_ms.min(MAX_CANCELLATION_GRACE_SECS * 1000);

    if capped_ms.is_multiple_of(1000) {
        (capped_ms / 1000).to_string()
    } else {
        let secs = (capped_ms as f64) / 1000.0;
        let formatted = format!("{secs:.3}");
        formatted
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

/// 格式化心跳容忍期或保留期秒数为合法非负十进制字符串。
fn format_duration_secs(value: f64, fallback: f64) -> String {
    let valid = if value.is_finite() && value >= 0.0 {
        value
    } else {
        fallback
    };

    valid.to_string()
}

/// 将前导等待阶段产生的 `ChannelError` 映射为 `SshError`。
fn map_preamble_channel_error(err: ChannelError) -> SshError {
    match err {
        ChannelError::Cancelled(res) => SshError::with_result(SshErrorKind::Unavailable, res),

        ChannelError::OutputLimitExceeded(res) => {
            SshError::with_result(SshErrorKind::Deployment, res)
        }

        ChannelError::IoFailed { result, diagnostic } => {
            if result.exit_code() == Some(255) {
                SshError::from_ssh_result(result)
            } else {
                SshError::from_parts(SshErrorKind::Unavailable, Some(result), diagnostic)
            }
        }

        ChannelError::NotExecuted | ChannelError::FileMissing => {
            SshError::new(SshErrorKind::Unavailable)
        }
    }
}

/// 推送脱敏器排空的末尾 stdout 与 stderr 分片。
fn emit_tails(sink: Option<&dyn SshOperationSink>, out_tail: Vec<u8>, err_tail: Vec<u8>) {
    let Some(sink) = sink else {
        return;
    };

    if !out_tail.is_empty() {
        sink.on_event(SshOperationEvent::Stdout(out_tail));
    }

    if !err_tail.is_empty() {
        sink.on_event(SshOperationEvent::Stderr(err_tail));
    }
}

/// 发射脱敏后的包装器文件名就绪诊断日志。
fn emit_wrapper_ready_diagnostic(wrapper_path: &str) {
    let filename = wrapper_path
        .rsplit('/')
        .next()
        .unwrap_or(wrapper_path)
        .to_owned();

    let fields = [DiagnosticEntry {
        label: "wrapper".to_owned(),
        value: DiagnosticField::Public(filename),
    }];

    emit_diagnostic(
        DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Info,
        "远端包装器已就绪",
        &fields,
    );
}

/// 清理哈希表内已失效的弱引用条目。
fn prune_dead_weak<T>(table: &mut HashMap<String, Weak<T>>) {
    table.retain(|_, weak| weak.strong_count() > 0);
}

/// 构造空的 `RemoteCommandResult` 占位结果。
fn empty_command_result(args: &[&str]) -> RemoteCommandResult {
    RemoteCommandResult::new(
        args.iter().map(|item| (*item).to_owned()).collect(),
        Vec::new(),
        Vec::new(),
        None,
        true,
    )
}

/// 统一恢复中毒互斥锁，保证异步清理路径不会二次崩溃。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
