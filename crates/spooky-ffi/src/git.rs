//! 跨平台 Git 执行器、运行时、写事务守卫与命令辅助工具的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use spooky_core::callback::CallbackHandler;
use spooky_core::files::LocalTrashPort;
use spooky_core::foundation::DiagnosticsSink;
use spooky_core::git::{
    self, GitCommandResult, GitErrorKind, GitExecutionError, GitExecutionOptions, GitLocation,
    GitOperationEvent, GitOperationSink, GitOutputEvent, GitRunner, GitRuntime,
    GitWriteTransaction, LocalGitSettings, PushLog, PushLogEntry, PushResult, TrashLog,
    TrashedItem,
};
use spooky_core::process::ProcessTerminationStatus;
use spooky_core::ssh;

use crate::callback::{FfiCallbackHandler, FfiCallbackHandlerAdapter};
use crate::files::{FfiLocalTrashPort, FfiLocalTrashPortAdapter};
use crate::foundation::{FfiDiagnosticsSink, FfiDiagnosticsSinkAdapter};
use crate::process::{FfiOutputMode, FfiProcessEnvironment, FfiTerminationStatus};
use crate::runtime::FfiCancelToken;
use crate::ssh::{
    FfiKeyValue, FfiRemoteCommandResult, FfiSshConnection, FfiSshErrorKind, format_ssh_error,
};

/// Git 仓库所在位置的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiGitLocation {
    /// 本机文件系统上的仓库目录。
    Local {
        /// 工作区路径。
        path: String,
    },

    /// 远端 SSH 主机上的仓库目录。
    Remote {
        /// 用户 SSH 配置中的主机别名。
        host: String,

        /// 远端工作区绝对路径。
        path: String,
    },
}

impl From<GitLocation> for FfiGitLocation {
    fn from(location: GitLocation) -> Self {
        match location {
            GitLocation::Local { path } => Self::Local { path },
            GitLocation::Remote { host, path } => Self::Remote { host, path },
        }
    }
}

/// Git 命令执行结果的 FFI 表示（参数中携带的 URL 密码已脱敏）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiGitCommandResult {
    /// 调用方传入的子命令及参数；地址里的口令已替换为 `[REDACTED]`。
    pub arguments: Vec<String>,

    /// 标准输出的原始字节。
    pub stdout: Vec<u8>,

    /// 标准错误的原始字节。
    pub stderr: Vec<u8>,

    /// 已取得的进程结束状态；启动或管道失败时可能缺失。
    pub termination: Option<FfiTerminationStatus>,

    /// 调用是否因协作取消而结束。
    pub is_cancelled: bool,
}

impl From<GitCommandResult> for FfiGitCommandResult {
    fn from(result: GitCommandResult) -> Self {
        Self {
            arguments: result.arguments,
            stdout: result.stdout,
            stderr: result.stderr,
            termination: result.termination.map(Into::into),
            is_cancelled: result.is_cancelled,
        }
    }
}

impl From<FfiGitCommandResult> for GitCommandResult {
    fn from(result: FfiGitCommandResult) -> Self {
        Self::new(
            result.arguments,
            result.stdout,
            result.stderr,
            result.termination.map(core_termination_status),
            result.is_cancelled,
        )
    }
}

/// Git 错误细粒度分类（共 20 类）的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiGitErrorKind {
    /// 可执行文件无法启动。
    LaunchFailed,

    /// 目录不是 Git 仓库。
    NotRepository,

    /// 仓库没有可供操作的工作区。
    NotWorkingTree,

    /// Git 无法进入所选目录。
    PathUnavailable,

    /// Git 拒绝访问所有权不可信的仓库。
    UnsafeRepository,

    /// 另一个 Git 进程持有暂存区锁，不能自动删除锁文件。
    IndexLocked,

    /// 推送被远端拒绝，包括非快进与服务端钩子拒绝。
    PushRejected,

    /// Git 远端认证失败。
    AuthenticationFailed,

    /// Git 远端仓库或已配置的远端不存在。
    RemoteNotFound,

    /// 网络连接超时。
    ConnectionTimedOut,

    /// Git 访问远端时连接中断或不可达。
    ConnectionUnavailable,

    /// 当前分支未设置上游。
    NoUpstream,

    /// 普通删除因分支尚未合并而被拒绝。
    BranchNotMerged,

    /// 检出或合并会覆盖未提交改动。
    LocalChanges,

    /// gpg 或 ssh-keygen 没能为提交签名。
    SigningFailed,

    /// Git 执行 LFS 过滤器时找不到 git-lfs。
    LfsUnavailable,

    /// 命令因协作取消而结束。
    Cancelled,

    /// 输出超过内存收集上限。
    OutputLimitExceeded,

    /// 进程管道读写或退出状态监测失败。
    ProcessIoFailed,

    /// Git 或 SSH 返回了调用方未接受的状态。
    CommandFailed,
}

impl FfiGitErrorKind {
    /// 返回与 `GitErrorKind::as_str` 一致的静态错误类别标识。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::LaunchFailed => "launchFailed",
            Self::NotRepository => "notRepository",
            Self::NotWorkingTree => "notWorkingTree",
            Self::PathUnavailable => "pathUnavailable",
            Self::UnsafeRepository => "unsafeRepository",
            Self::IndexLocked => "indexLocked",
            Self::PushRejected => "pushRejected",
            Self::AuthenticationFailed => "authenticationFailed",
            Self::RemoteNotFound => "remoteNotFound",
            Self::ConnectionTimedOut => "connectionTimedOut",
            Self::ConnectionUnavailable => "connectionUnavailable",
            Self::NoUpstream => "noUpstream",
            Self::BranchNotMerged => "branchNotMerged",
            Self::LocalChanges => "localChanges",
            Self::SigningFailed => "signingFailed",
            Self::LfsUnavailable => "lfsUnavailable",
            Self::Cancelled => "cancelled",
            Self::OutputLimitExceeded => "outputLimitExceeded",
            Self::ProcessIoFailed => "processIOFailed",
            Self::CommandFailed => "commandFailed",
        }
    }
}

impl From<GitErrorKind> for FfiGitErrorKind {
    fn from(kind: GitErrorKind) -> Self {
        match kind {
            GitErrorKind::LaunchFailed => Self::LaunchFailed,
            GitErrorKind::NotRepository => Self::NotRepository,
            GitErrorKind::NotWorkingTree => Self::NotWorkingTree,
            GitErrorKind::PathUnavailable => Self::PathUnavailable,
            GitErrorKind::UnsafeRepository => Self::UnsafeRepository,
            GitErrorKind::IndexLocked => Self::IndexLocked,
            GitErrorKind::PushRejected => Self::PushRejected,
            GitErrorKind::AuthenticationFailed => Self::AuthenticationFailed,
            GitErrorKind::RemoteNotFound => Self::RemoteNotFound,
            GitErrorKind::ConnectionTimedOut => Self::ConnectionTimedOut,
            GitErrorKind::ConnectionUnavailable => Self::ConnectionUnavailable,
            GitErrorKind::NoUpstream => Self::NoUpstream,
            GitErrorKind::BranchNotMerged => Self::BranchNotMerged,
            GitErrorKind::LocalChanges => Self::LocalChanges,
            GitErrorKind::SigningFailed => Self::SigningFailed,
            GitErrorKind::LfsUnavailable => Self::LfsUnavailable,
            GitErrorKind::Cancelled => Self::Cancelled,
            GitErrorKind::OutputLimitExceeded => Self::OutputLimitExceeded,
            GitErrorKind::ProcessIoFailed => Self::ProcessIoFailed,
            GitErrorKind::CommandFailed => Self::CommandFailed,
        }
    }
}

impl From<FfiGitErrorKind> for GitErrorKind {
    fn from(kind: FfiGitErrorKind) -> Self {
        match kind {
            FfiGitErrorKind::LaunchFailed => Self::LaunchFailed,
            FfiGitErrorKind::NotRepository => Self::NotRepository,
            FfiGitErrorKind::NotWorkingTree => Self::NotWorkingTree,
            FfiGitErrorKind::PathUnavailable => Self::PathUnavailable,
            FfiGitErrorKind::UnsafeRepository => Self::UnsafeRepository,
            FfiGitErrorKind::IndexLocked => Self::IndexLocked,
            FfiGitErrorKind::PushRejected => Self::PushRejected,
            FfiGitErrorKind::AuthenticationFailed => Self::AuthenticationFailed,
            FfiGitErrorKind::RemoteNotFound => Self::RemoteNotFound,
            FfiGitErrorKind::ConnectionTimedOut => Self::ConnectionTimedOut,
            FfiGitErrorKind::ConnectionUnavailable => Self::ConnectionUnavailable,
            FfiGitErrorKind::NoUpstream => Self::NoUpstream,
            FfiGitErrorKind::BranchNotMerged => Self::BranchNotMerged,
            FfiGitErrorKind::LocalChanges => Self::LocalChanges,
            FfiGitErrorKind::SigningFailed => Self::SigningFailed,
            FfiGitErrorKind::LfsUnavailable => Self::LfsUnavailable,
            FfiGitErrorKind::Cancelled => Self::Cancelled,
            FfiGitErrorKind::OutputLimitExceeded => Self::OutputLimitExceeded,
            FfiGitErrorKind::ProcessIoFailed => Self::ProcessIoFailed,
            FfiGitErrorKind::CommandFailed => Self::CommandFailed,
        }
    }
}

/// 统一涵盖本机与远端 Git 执行失败的 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiGitExecutionError {
    /// Git 命令启动失败、被取消、I/O 故障或返回非可接受退出码。
    Git {
        /// 本次调用已取得的结果，包括失败前收到的输出。
        result: FfiGitCommandResult,

        /// 分类后的错误类别。
        kind: FfiGitErrorKind,

        /// 进程基础设施的内部诊断文本。
        diagnostic: Option<String>,
    },

    /// 远端 SSH 连接、部署、认证或协议层面错误。
    Ssh {
        /// 错误分类。
        kind: FfiSshErrorKind,

        /// 关联的命令执行结果（若有）。
        result: Option<FfiRemoteCommandResult>,

        /// 不含敏感路径或输出的基础设施诊断信息。
        diagnostic: Option<String>,
    },
}

impl fmt::Display for FfiGitExecutionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git {
                result,
                kind,
                diagnostic,
            } => format_git_error(formatter, result, *kind, diagnostic.as_deref()),

            Self::Ssh {
                kind, diagnostic, ..
            } => format_ssh_error(formatter, *kind, diagnostic.as_deref()),
        }
    }
}

impl std::error::Error for FfiGitExecutionError {}

impl From<GitExecutionError> for FfiGitExecutionError {
    fn from(error: GitExecutionError) -> Self {
        match error {
            GitExecutionError::Git(err) => Self::Git {
                result: err.result.into(),
                kind: err.kind.into(),
                diagnostic: err.diagnostic,
            },

            GitExecutionError::Ssh(err) => Self::Ssh {
                kind: err.kind.into(),
                result: err.result.map(Into::into),
                diagnostic: err.diagnostic,
            },
        }
    }
}

/// 一次 Git 命令执行期间向宿主层发射的实时流式事件 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiGitOperationEvent {
    /// 命令已取得并发槽位并开始执行。
    Started,

    /// 标准输出数据分片。
    Stdout {
        /// 输出字节分片。
        data: Vec<u8>,
    },

    /// 标准错误数据分片。
    Stderr {
        /// 错误输出字节分片。
        data: Vec<u8>,
    },
}

impl From<GitOperationEvent> for FfiGitOperationEvent {
    fn from(event: GitOperationEvent) -> Self {
        match event {
            GitOperationEvent::Started => Self::Started,
            GitOperationEvent::Output(GitOutputEvent::Stdout(data)) => Self::Stdout { data },
            GitOperationEvent::Output(GitOutputEvent::Stderr(data)) => Self::Stderr { data },
        }
    }
}

/// 宿主侧实现的 Git 命令执行事件接收端回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiGitOperationSink: Send + Sync {
    /// 接收一条命令状态或流式输出事件。
    fn on_event(&self, event: FfiGitOperationEvent);
}

/// 单次 Git 执行的可选控制选项 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiGitExecutionOptions {
    /// 视为调用成功的退出码列表。
    pub accepted_exit_codes: Vec<i32>,

    /// 标准输出收集模式（内存缓冲或纯流式）。
    pub output_mode: FfiOutputMode,

    /// 是否允许本次执行在认证或签名回调时向用户弹出交互界面。
    pub allows_interaction: bool,
}

impl From<FfiGitExecutionOptions> for GitExecutionOptions {
    fn from(options: FfiGitExecutionOptions) -> Self {
        Self {
            accepted_exit_codes: options.accepted_exit_codes,
            output_mode: options.output_mode.into(),
            allows_interaction: options.allows_interaction,
        }
    }
}

/// 本机 Git 执行所需程序路径与环境变量设置的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiLocalGitSettings {
    /// 本机 `git` 可执行文件路径；为空时回退按 `PATH` 解析 `“git”`。
    pub git_executable: String,

    /// 可选覆盖的本机 `ssh` 可执行文件路径；缺失时回退平台默认 `ssh`。
    pub ssh_executable: Option<String>,

    /// 可选的本机 `spooky-callback` 可执行文件路径；缺失时仅无回调命令可执行。
    pub callback_executable: Option<String>,

    /// 注入本机 Git 子进程的环境变量列表。
    pub environment_variables: Vec<FfiKeyValue>,
}

impl From<FfiLocalGitSettings> for LocalGitSettings {
    fn from(settings: FfiLocalGitSettings) -> Self {
        Self {
            git_executable: settings.git_executable,
            ssh_executable: settings.ssh_executable,
            callback_executable: settings.callback_executable,
            environment_variables: settings
                .environment_variables
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// 移进废纸篓的文件或目录记录 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiTrashedItem {
    /// 原来的工作区绝对路径。
    pub path: String,

    /// 在废纸篓中的绝对路径；未知时为 `None`。
    pub location: Option<String>,
}

impl From<TrashedItem> for FfiTrashedItem {
    fn from(item: TrashedItem) -> Self {
        Self {
            path: item.path,
            location: item.location,
        }
    }
}

impl From<FfiTrashedItem> for TrashedItem {
    fn from(item: FfiTrashedItem) -> Self {
        Self {
            path: item.path,
            location: item.location,
        }
    }
}

/// 推送单个远端引用结果的 FFI 枚举表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPushResult {
    /// 远端原本不存在该引用，推送新建了它。
    Created,

    /// 远端原本存在该引用，推送将其更新为新对象。
    Updated,

    /// 远端引用已经指向目标对象，推送未产生改动。
    UpToDate,
}

impl From<PushResult> for FfiPushResult {
    fn from(result: PushResult) -> Self {
        match result {
            PushResult::Created => Self::Created,
            PushResult::Updated => Self::Updated,
            PushResult::UpToDate => Self::UpToDate,
        }
    }
}

/// 写操作期间收集的单条远端引用推送记录 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPushLogEntry {
    /// 远端名称。
    pub remote: String,

    /// Git 协议中的状态标志字符串。
    pub flag: String,

    /// 目标完整引用名称，如 `refs/heads/main`。
    pub reference: String,

    /// 推送或更新前的旧对象标识。
    pub old_object: Option<String>,

    /// 推送或更新后的新对象标识。
    pub new_object: Option<String>,

    /// 推送源引用名称。
    pub source: Option<String>,

    /// 推送结果摘要说明原文。
    pub summary: Option<String>,
}

impl From<PushLogEntry> for FfiPushLogEntry {
    fn from(entry: PushLogEntry) -> Self {
        Self {
            remote: entry.remote,
            flag: entry.flag,
            reference: entry.reference,
            old_object: entry.old_object,
            new_object: entry.new_object,
            source: entry.source,
            summary: entry.summary,
        }
    }
}

impl From<FfiPushLogEntry> for PushLogEntry {
    fn from(entry: FfiPushLogEntry) -> Self {
        Self {
            remote: entry.remote,
            flag: entry.flag,
            reference: entry.reference,
            old_object: entry.old_object,
            new_object: entry.new_object,
            source: entry.source,
            summary: entry.summary,
        }
    }
}

/// 写操作期间共享的废纸篓转移日志 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiTrashLog {
    /// 底层线程安全废纸篓记录句柄。
    inner: TrashLog,
}

#[uniffi::export]
impl FfiTrashLog {
    /// 创建空的废纸篓记录。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: TrashLog::new(),
        })
    }

    /// 追加一批移入废纸篓的条目。
    pub fn append(&self, items: Vec<FfiTrashedItem>) {
        self.inner.append(items.into_iter().map(Into::into));
    }

    /// 返回当前已记录的全部条目快照。
    pub fn items(&self) -> Vec<FfiTrashedItem> {
        self.inner.items().into_iter().map(Into::into).collect()
    }
}

impl FfiTrashLog {
    /// 取出底层 `TrashLog` 句柄，供派生执行器共享。
    pub(crate) fn inner(&self) -> TrashLog {
        self.inner.clone()
    }
}

impl Default for FfiTrashLog {
    fn default() -> Self {
        Self {
            inner: TrashLog::new(),
        }
    }
}

/// 写操作期间共享的远端引用推送日志 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiPushLog {
    /// 底层线程安全推送记录句柄。
    inner: PushLog,
}

#[uniffi::export]
impl FfiPushLog {
    /// 创建空的推送日志。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: PushLog::new(),
        })
    }

    /// 记录一批远端引用推送条目。
    pub fn record(&self, entries: Vec<FfiPushLogEntry>) {
        self.inner.record(entries.into_iter().map(Into::into));
    }

    /// 查询最近一次推送到指定 `remote` 时 `reference` 的结果；未推送过时返回 `None`。
    pub fn result_of(&self, reference: String, remote: String) -> Option<FfiPushResult> {
        self.inner.result_of(&reference, &remote).map(Into::into)
    }

    /// 返回当前已记录的全部推送条目快照。
    pub fn entries(&self) -> Vec<FfiPushLogEntry> {
        self.inner.entries().into_iter().map(Into::into).collect()
    }
}

impl FfiPushLog {
    /// 取出底层 `PushLog` 句柄，供派生执行器共享。
    pub(crate) fn inner(&self) -> PushLog {
        self.inner.clone()
    }
}

impl Default for FfiPushLog {
    fn default() -> Self {
        Self {
            inner: PushLog::new(),
        }
    }
}

/// 跨执行器共享队列、不可变缓存、设置、凭据作用域与诊断出口的 Git 运行时 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiGitRuntime {
    /// 底层跨平台 Git 运行时实例。
    inner: Arc<GitRuntime>,
}

#[uniffi::export]
impl FfiGitRuntime {
    /// 创建使用默认队列、缓存与全局诊断总线的 Git 运行时。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(GitRuntime::new()),
        })
    }

    /// 创建绑定独立诊断日志接收端的 Git 运行时。
    #[uniffi::constructor]
    pub fn with_diagnostics(sink: Box<dyn FfiDiagnosticsSink>) -> Arc<Self> {
        let adapter: Arc<dyn DiagnosticsSink> = Arc::new(FfiDiagnosticsSinkAdapter::new(sink));

        Arc::new(Self {
            inner: Arc::new(GitRuntime::with_diagnostics(adapter)),
        })
    }

    /// 更新本机 Git 执行设置。
    pub fn set_local_settings(&self, settings: FfiLocalGitSettings) {
        self.inner.set_local_settings(settings.into());
    }

    /// 更新托管服务 HTTPS 凭据作用域前缀列表。
    pub fn set_credential_scopes(&self, scopes: Vec<String>) {
        self.inner.set_credential_scopes(scopes);
    }

    /// 注册或清除本机废纸篓访问端口。
    pub fn set_local_trash_port(&self, port: Option<Box<dyn FfiLocalTrashPort>>) {
        let adapter = port
            .map(|inner| Arc::new(FfiLocalTrashPortAdapter::new(inner)) as Arc<dyn LocalTrashPort>);

        self.inner.set_local_trash_port(adapter);
    }

    /// 返回当前不可变只读结果缓存中的条目数量。
    pub fn immutable_cache_count(&self) -> u64 {
        self.inner.immutable_cache().len() as u64
    }

    /// 创建针对本机工作区路径的 `FfiGitRunner`。
    pub fn new_local_runner(
        &self,
        path: String,
        base_environment: FfiProcessEnvironment,
        fixed_settings: Option<FfiLocalGitSettings>,
    ) -> Arc<FfiGitRunner> {
        let mut runner = GitRunner::new_local(path, Arc::clone(&self.inner))
            .with_base_environment(base_environment.into());

        if let Some(settings) = fixed_settings {
            runner = runner.with_fixed_settings(settings.into());
        }

        Arc::new(FfiGitRunner { inner: runner })
    }

    /// 创建经共享 `FfiSshConnection` 在远端执行的 `FfiGitRunner`。
    pub fn new_remote_runner(
        &self,
        host: String,
        path: String,
        remote: Arc<FfiSshConnection>,
    ) -> Arc<FfiGitRunner> {
        let location = GitLocation::Remote { host, path };
        let runner = GitRunner::new_remote(location, remote.inner(), Arc::clone(&self.inner));

        Arc::new(FfiGitRunner { inner: runner })
    }
}

impl FfiGitRuntime {
    /// 取出底层 `GitRuntime` 句柄，供同 crate 内凭据作用域联动模块复用。
    pub(crate) fn inner(&self) -> Arc<GitRuntime> {
        Arc::clone(&self.inner)
    }
}

impl Default for FfiGitRuntime {
    fn default() -> Self {
        Self {
            inner: Arc::new(GitRuntime::new()),
        }
    }
}

/// Git 写事务守卫的 FFI 对象；支持显式幂等结束，并在析构时兜底释放仓库写锁。
#[derive(uniffi::Object)]
pub struct FfiGitWriteTransaction {
    /// 构造时独立保存的事务作用域执行器，`finish()` 后仍可安全读取且内部句柄已失活。
    runner: Arc<FfiGitRunner>,

    /// 底层写事务守卫；通过 `take()` 保证幂等释放，未调用 `finish()` 时由 `Drop` 自动归还写锁。
    guard: Mutex<Option<GitWriteTransaction>>,
}

#[uniffi::export]
impl FfiGitWriteTransaction {
    /// 返回绑定了本事务作用域的 `FfiGitRunner`。
    pub fn runner(&self) -> Arc<FfiGitRunner> {
        Arc::clone(&self.runner)
    }

    /// 若当前为活跃远端写事务，返回其底层事务标识；本机或事务已结束时返回 `None`。
    pub fn remote_transaction_id(&self) -> Option<u64> {
        self.runner.active_remote_transaction_id()
    }

    /// 幂等结束写事务并归还仓库写锁；调用后派生执行器自动失去重入许可。
    pub fn finish(&self) {
        let transaction = lock_mutex(&self.guard).take();

        if let Some(tx) = transaction {
            tx.finish();
        }
    }
}

/// 面向本机与远端仓库的统一 Git 命令执行器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiGitRunner {
    /// 底层跨平台 Git 执行器实例。
    inner: GitRunner,
}

#[uniffi::export]
impl FfiGitRunner {
    /// 返回目标仓库位置。
    pub fn location(&self) -> FfiGitLocation {
        self.inner.location().clone().into()
    }

    /// 返回当前执行器是否允许弹出交互提示。
    pub fn allows_interaction(&self) -> bool {
        self.inner.allows_interaction()
    }

    /// 派生指定交互权限的执行器，保留连接、凭据处理器、当前事务与已有日志。
    pub fn allowing_interaction(&self, allowed: bool) -> Arc<FfiGitRunner> {
        Arc::new(Self {
            inner: self.inner.allowing_interaction(allowed),
        })
    }

    /// 派生安装或清除本机认证与签名回调处理器的执行器。
    pub fn with_credential_handler(
        &self,
        handler: Option<Box<dyn FfiCallbackHandler>>,
    ) -> Arc<FfiGitRunner> {
        let updated = match handler {
            Some(inner) => {
                let adapter: Arc<dyn CallbackHandler> =
                    Arc::new(FfiCallbackHandlerAdapter::new(inner));

                self.inner.clone().with_credential_handler(adapter)
            }

            None => self.inner.clone().without_credential_handler(),
        };

        Arc::new(Self { inner: updated })
    }

    /// 派生绑定废纸篓或推送记录的执行器，传入 `None` 的一方保留原有日志引用。
    pub fn recording(
        &self,
        trash: Option<Arc<FfiTrashLog>>,
        pushes: Option<Arc<FfiPushLog>>,
    ) -> Arc<FfiGitRunner> {
        let core_trash = trash.map(|log| log.inner());
        let core_pushes = pushes.map(|log| log.inner());

        Arc::new(Self {
            inner: self.inner.recording(core_trash, core_pushes),
        })
    }

    /// 返回当前活跃的远端写事务标识；本机执行器或无活跃事务时返回 `None`。
    pub fn active_remote_transaction_id(&self) -> Option<u64> {
        self.inner.active_remote_transaction_id()
    }

    /// 执行一条 Git 子命令，成功时返回标准输出原始字节。
    pub async fn run(
        &self,
        arguments: Vec<String>,
        input: Option<Vec<u8>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<u8>, FfiGitExecutionError> {
        let cancel = cancel_token.inner();

        run_git_task(self.inner.clone(), move |runner| async move {
            runner.run(&arguments, input.as_deref(), cancel).await
        })
        .await
    }

    /// 执行 Git 子命令并返回完整结果，按读写属性自动排队。
    pub async fn execute(
        &self,
        arguments: Vec<String>,
        input: Option<Vec<u8>>,
        options: FfiGitExecutionOptions,
        sink: Option<Box<dyn FfiGitOperationSink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiGitCommandResult, FfiGitExecutionError> {
        let core_options: GitExecutionOptions = options.into();
        let core_sink = wrap_operation_sink(sink);
        let cancel = cancel_token.inner();

        run_git_task(self.inner.clone(), move |runner| async move {
            runner
                .execute(
                    &arguments,
                    input.as_deref(),
                    &core_options,
                    core_sink,
                    cancel,
                )
                .await
                .map(Into::into)
        })
        .await
    }

    /// 执行输出完全由对象哈希决定的只读查询并复用运行时 LRU 缓存。
    pub async fn immutable_run(
        &self,
        arguments: Vec<String>,
        input: Option<Vec<u8>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<u8>, FfiGitExecutionError> {
        let cancel = cancel_token.inner();

        run_git_task(self.inner.clone(), move |runner| async move {
            runner
                .immutable_run(&arguments, input.as_deref(), cancel)
                .await
        })
        .await
    }

    /// 以流式模式执行命令并将标准输出实时写入本机目标文件。
    pub async fn stream_to_file(
        &self,
        arguments: Vec<String>,
        destination_path: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiGitExecutionError> {
        let cancel = cancel_token.inner();

        run_git_task(self.inner.clone(), move |runner| async move {
            runner
                .stream_to_file(&arguments, Path::new(&destination_path), cancel)
                .await
        })
        .await
    }

    /// 开启跨多条写命令的仓库写事务。
    pub async fn begin_write_transaction(
        &self,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiGitWriteTransaction>, FfiGitExecutionError> {
        let cancel = cancel_token.inner();

        run_git_task(self.inner.clone(), move |runner| async move {
            let tx = runner.begin_write_transaction(cancel).await?;
            let scoped_runner = Arc::new(FfiGitRunner {
                inner: tx.runner().clone(),
            });

            Ok(Arc::new(FfiGitWriteTransaction {
                runner: scoped_runner,
                guard: Mutex::new(Some(tx)),
            }))
        })
        .await
    }
}

impl FfiGitRunner {
    /// 返回底层 `GitRunner` 切片，供文件服务与配置服务直接复用。
    pub(crate) fn inner(&self) -> &GitRunner {
        &self.inner
    }
}

/// 跳过受支持的前置全局参数，返回真正的 Git 子命令名称。
#[uniffi::export]
pub fn git_command_name(arguments: Vec<String>) -> Option<String> {
    git::git_command_name(&arguments).map(str::to_owned)
}

/// 按严格白名单判断 Git 命令是否为纯只读查询；未知命令按写操作处理。
#[uniffi::export]
pub fn git_is_read_only(arguments: Vec<String>) -> bool {
    git::is_git_read_only(&arguments)
}

/// 对已脱敏的 Git 命令执行结果执行错误分类。
#[uniffi::export]
pub fn git_classify_error(result: FfiGitCommandResult) -> FfiGitErrorKind {
    let core_result: GitCommandResult = result.into();
    git::classify_git_error(&core_result).into()
}

/// 将单个参数中携带的 URL 口令替换为 `[REDACTED]`。
#[uniffi::export]
pub fn git_redact_url_passwords_in_arg(argument: String) -> String {
    ssh::redact_url_passwords_in_arg(&argument)
}

/// 从命令行参数列表中提取需要额外脱敏的 URL 口令字节序列。
#[uniffi::export]
pub fn git_extract_url_passwords(arguments: Vec<String>) -> Vec<Vec<u8>> {
    ssh::extract_url_passwords(&arguments)
}

/// 根据已转义回调命令与凭据作用域列表构建 Git `-c` 凭据配置项。
#[uniffi::export]
pub fn git_build_credential_scope_options(
    callback_quoted: String,
    scopes: Vec<String>,
) -> Vec<String> {
    git::build_credential_scope_options(&callback_quoted, &scopes)
}

/// 返回所有本地与远端 Git 命令统一前置的全局选项列表。
#[uniffi::export]
pub fn git_global_options() -> Vec<String> {
    git::global_git_options()
        .iter()
        .map(|option| (*option).to_owned())
        .collect()
}

/// 将 `FfiGitOperationSink` 回调接口适配为 `spooky_core::git::GitOperationSink`。
struct FfiGitOperationSinkAdapter {
    /// 宿主侧提供的事件接收端实现。
    inner: Box<dyn FfiGitOperationSink>,
}

impl GitOperationSink for FfiGitOperationSinkAdapter {
    fn on_event(&self, event: GitOperationEvent) {
        self.inner.on_event(event.into());
    }
}

/// 将可选 FFI 事件接收端包装为线程安全核心 trait 对象。
pub(crate) fn wrap_operation_sink(
    sink: Option<Box<dyn FfiGitOperationSink>>,
) -> Option<Arc<dyn GitOperationSink>> {
    sink.map(|inner| Arc::new(FfiGitOperationSinkAdapter { inner }) as Arc<dyn GitOperationSink>)
}

/// 在共享 Tokio 运行时上调度异步 Git 任务并统一映射调度异常。
pub(crate) async fn run_git_task<T, F, Fut>(
    runner: GitRunner,
    action: F,
) -> Result<T, FfiGitExecutionError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, GitExecutionError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await.map_err(Into::into) })
        .await
        .unwrap_or_else(|error| Err(map_git_join_error(error)))
}

/// 将 Tokio 任务 join 错误映射为 `FfiGitExecutionError`。
fn map_git_join_error(error: tokio::task::JoinError) -> FfiGitExecutionError {
    FfiGitExecutionError::Git {
        result: FfiGitCommandResult {
            arguments: Vec::new(),
            stdout: Vec::new(),
            stderr: Vec::new(),
            termination: None,
            is_cancelled: false,
        },
        kind: FfiGitErrorKind::ProcessIoFailed,
        diagnostic: Some(format!("git task failed: {error}")),
    }
}

/// 将 `FfiTerminationStatus` 转换回核心进程终止状态枚举。
pub(crate) fn core_termination_status(status: FfiTerminationStatus) -> ProcessTerminationStatus {
    match status {
        FfiTerminationStatus::Exited(code) => ProcessTerminationStatus::Exited(code),
        FfiTerminationStatus::Signaled(signal) => ProcessTerminationStatus::Signaled(signal),
    }
}

/// 按核心 `GitError::fmt` 一致的格式渲染 `FfiGitExecutionError::Git` 与复用方错误文案。
pub(crate) fn format_git_error(
    formatter: &mut fmt::Formatter<'_>,
    result: &FfiGitCommandResult,
    kind: FfiGitErrorKind,
    diagnostic: Option<&str>,
) -> fmt::Result {
    let exit_code = match result.termination {
        Some(FfiTerminationStatus::Exited(code)) => Some(code),
        _ => None,
    };

    match (diagnostic, exit_code) {
        (Some(text), _) => write!(formatter, "git error ({}): {text}", kind.as_str()),

        (None, Some(code)) => write!(
            formatter,
            "git error ({}) with exit code {code}",
            kind.as_str()
        ),

        (None, None) => write!(formatter, "git error ({})", kind.as_str()),
    }
}

/// 统一恢复中毒互斥锁，确保写事务释放路径不会二次崩溃。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::FfiProcessEnvironment;
    use spooky_core::git::GitError;
    use spooky_core::process::ProcessTerminationStatus;
    use spooky_core::ssh::{RemoteCommandResult, SshError, SshErrorKind};

    #[test]
    fn error_kind_and_execution_error_conversions_preserve_all_20_variants() {
        let kinds = [
            (GitErrorKind::LaunchFailed, FfiGitErrorKind::LaunchFailed),
            (GitErrorKind::NotRepository, FfiGitErrorKind::NotRepository),
            (
                GitErrorKind::NotWorkingTree,
                FfiGitErrorKind::NotWorkingTree,
            ),
            (
                GitErrorKind::PathUnavailable,
                FfiGitErrorKind::PathUnavailable,
            ),
            (
                GitErrorKind::UnsafeRepository,
                FfiGitErrorKind::UnsafeRepository,
            ),
            (GitErrorKind::IndexLocked, FfiGitErrorKind::IndexLocked),
            (GitErrorKind::PushRejected, FfiGitErrorKind::PushRejected),
            (
                GitErrorKind::AuthenticationFailed,
                FfiGitErrorKind::AuthenticationFailed,
            ),
            (
                GitErrorKind::RemoteNotFound,
                FfiGitErrorKind::RemoteNotFound,
            ),
            (
                GitErrorKind::ConnectionTimedOut,
                FfiGitErrorKind::ConnectionTimedOut,
            ),
            (
                GitErrorKind::ConnectionUnavailable,
                FfiGitErrorKind::ConnectionUnavailable,
            ),
            (GitErrorKind::NoUpstream, FfiGitErrorKind::NoUpstream),
            (
                GitErrorKind::BranchNotMerged,
                FfiGitErrorKind::BranchNotMerged,
            ),
            (GitErrorKind::LocalChanges, FfiGitErrorKind::LocalChanges),
            (GitErrorKind::SigningFailed, FfiGitErrorKind::SigningFailed),
            (
                GitErrorKind::LfsUnavailable,
                FfiGitErrorKind::LfsUnavailable,
            ),
            (GitErrorKind::Cancelled, FfiGitErrorKind::Cancelled),
            (
                GitErrorKind::OutputLimitExceeded,
                FfiGitErrorKind::OutputLimitExceeded,
            ),
            (
                GitErrorKind::ProcessIoFailed,
                FfiGitErrorKind::ProcessIoFailed,
            ),
            (GitErrorKind::CommandFailed, FfiGitErrorKind::CommandFailed),
        ];

        assert_eq!(kinds.len(), 20);

        for (core_kind, expected_ffi) in kinds {
            assert_eq!(FfiGitErrorKind::from(core_kind), expected_ffi);
            assert_eq!(expected_ffi.as_str(), core_kind.as_str());
        }

        let core_result = GitCommandResult::new(
            vec![
                "clone".to_owned(),
                "https://alice:secret@example.com/repo.git".to_owned(),
            ],
            b"ok".to_vec(),
            b"fatal: not a git repository".to_vec(),
            Some(ProcessTerminationStatus::Exited(128)),
            false,
        );

        let git_err = GitExecutionError::Git(GitError {
            result: core_result.clone(),
            kind: GitErrorKind::NotRepository,
            diagnostic: None,
        });
        let ffi_git_err = FfiGitExecutionError::from(git_err.clone());
        assert_eq!(ffi_git_err.to_string(), git_err.to_string());

        let ffi_result = FfiGitCommandResult::from(core_result);
        assert_eq!(
            ffi_result.arguments[1],
            "https://alice:[REDACTED]@example.com/repo.git"
        );
        assert_eq!(
            git_classify_error(ffi_result),
            FfiGitErrorKind::NotRepository
        );

        let ssh_err = GitExecutionError::Ssh(SshError::from_parts(
            SshErrorKind::Unavailable,
            Some(RemoteCommandResult::new(
                vec!["status".to_owned()],
                Vec::new(),
                Vec::new(),
                Some(ProcessTerminationStatus::Exited(255)),
                false,
            )),
            Some("connection lost".to_owned()),
        ));
        let ffi_ssh_err = FfiGitExecutionError::from(ssh_err.clone());
        assert_eq!(ffi_ssh_err.to_string(), ssh_err.to_string());
    }

    #[test]
    fn logs_runtime_and_exported_helpers_preserve_semantics() {
        let trash_log = FfiTrashLog::new();
        trash_log.append(vec![FfiTrashedItem {
            path: "/repo/a.txt".to_owned(),
            location: Some("/Trash/a.txt".to_owned()),
        }]);
        assert_eq!(trash_log.items().len(), 1);

        let push_log = FfiPushLog::new();
        push_log.record(vec![
            FfiPushLogEntry {
                remote: "origin".to_owned(),
                flag: "*".to_owned(),
                reference: "refs/heads/feat".to_owned(),
                old_object: None,
                new_object: Some("abc".to_owned()),
                source: Some("refs/heads/feat".to_owned()),
                summary: None,
            },
            FfiPushLogEntry {
                remote: "origin".to_owned(),
                flag: "=".to_owned(),
                reference: "refs/heads/main".to_owned(),
                old_object: Some("def".to_owned()),
                new_object: Some("def".to_owned()),
                source: Some("refs/heads/main".to_owned()),
                summary: Some("[up to date]".to_owned()),
            },
        ]);
        assert_eq!(
            push_log.result_of("refs/heads/feat".to_owned(), "origin".to_owned()),
            Some(FfiPushResult::Created)
        );
        assert_eq!(
            push_log.result_of("refs/heads/main".to_owned(), "origin".to_owned()),
            Some(FfiPushResult::UpToDate)
        );
        assert_eq!(push_log.entries().len(), 2);

        assert_eq!(
            git_command_name(vec!["-c".to_owned(), "a=b".to_owned(), "status".to_owned(),]),
            Some("status".to_owned())
        );
        assert!(git_is_read_only(vec![
            "status".to_owned(),
            "--porcelain=v2".to_owned(),
        ]));
        assert!(!git_is_read_only(vec!["commit".to_owned()]));
        assert_eq!(
            git_redact_url_passwords_in_arg("https://u:p@example.com/r.git".to_owned()),
            "https://u:[REDACTED]@example.com/r.git"
        );
        assert_eq!(
            git_extract_url_passwords(vec!["https://u:s3cr3t@example.com/r.git".to_owned()]),
            vec![b"s3cr3t".to_vec()]
        );
        assert!(!git_global_options().is_empty());

        let scope_opts = git_build_credential_scope_options(
            "'/usr/local/bin/cb'".to_owned(),
            vec!["https://github.com".to_owned()],
        );
        assert!(scope_opts.contains(&"credential.https://github.com.useHttpPath=true".to_owned()));

        let runtime = FfiGitRuntime::new();
        assert_eq!(runtime.immutable_cache_count(), 0);

        let runner = runtime.new_local_runner(
            "/tmp/repo".to_owned(),
            FfiProcessEnvironment {
                inherit_current: true,
                overrides: Vec::new(),
            },
            None,
        );
        assert_eq!(
            runner.location(),
            FfiGitLocation::Local {
                path: "/tmp/repo".to_owned(),
            }
        );
        assert!(runner.allows_interaction());
        assert!(
            !runner
                .allowing_interaction(false)
                .with_credential_handler(None)
                .allows_interaction()
        );
        assert_eq!(runner.active_remote_transaction_id(), None);
    }

    #[tokio::test]
    async fn write_transaction_finish_is_idempotent_and_runner_stays_usable() {
        let runtime = FfiGitRuntime::new();
        let runner = runtime.new_local_runner(
            "/tmp/spooky-ffi-tx-test".to_owned(),
            FfiProcessEnvironment {
                inherit_current: true,
                overrides: Vec::new(),
            },
            None,
        );
        let cancel = FfiCancelToken::new();

        let tx = runner
            .begin_write_transaction(cancel)
            .await
            .expect("begin write transaction");
        assert_eq!(tx.remote_transaction_id(), None);

        let scoped = tx.runner();
        assert_eq!(
            scoped.location(),
            FfiGitLocation::Local {
                path: "/tmp/spooky-ffi-tx-test".to_owned(),
            }
        );

        tx.finish();
        tx.finish();

        // 事务结束后再次读取派生 runner 仍应安全返回同一位置执行器。
        assert_eq!(tx.runner().location(), scoped.location());
    }
}
