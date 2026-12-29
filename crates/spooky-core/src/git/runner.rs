//! 跨平台 Git 执行器、运行时环境、写事务守卫、流式落盘与诊断日志边界。

use std::fmt;
use std::fs::File;
use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use crate::callback::CallbackHandler;
use crate::files::LocalTrashPort;
use crate::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink, emit_diagnostic,
};
use crate::process::platform::{
    current_platform, effective_env_value, is_valid_env_name, prepend_to_path,
};
use crate::process::{
    DEFAULT_CANCELLATION_GRACE_MS, DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, EnvOverride,
    LocalProcessRequest, LocalProcessResult, OutputMode, ProcessEnvironment, ProcessFailureKind,
    ProcessOutputSink, ProcessStdin, execute_local_process,
};
use crate::runtime::CancelToken;
use crate::ssh::protocol::OutputRedactor;
use crate::ssh::quota::{QuotaCancelled, SshQuotaPool};
use crate::ssh::{
    SshConnection, SshError, SshErrorKind, SshOperationEvent, SshOperationSink, SshStdin,
};

use super::auth::LocalAuthSession;
use super::cache::{ImmutableReadCache, ImmutableReadKey};
use super::command::{
    COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, git_command_name, global_git_options,
    is_git_read_only, requires_local_authentication,
};
use super::error::{
    GitCommandResult, GitError, GitErrorKind, GitExecutionError, classify_git_error,
};
use super::queue::LocalOperationQueue;
use super::{
    GitExecutionOptions, GitLocation, GitOperationEvent, GitOperationSink, GitOutputEvent,
    LocalGitSettings, PushLog, TrashLog,
};

/// 组合写操作持有的仓库写锁句柄；事务结束或句柄失效后，后续写入命令仍须重新排队。
#[derive(Clone, Debug)]
pub struct WriteTransactionHandle {
    /// 锁是否仍处于活跃有效状态。
    active: Arc<AtomicBool>,

    /// 锁定的规范仓库标识（本机为路径，远端为 `<host>\0<canonical_path>`）。
    repo_key: String,

    /// 底层排队器分配的非零写事务 ID。
    tx_id: u64,

    /// 是否为远端 SSH 写事务。
    is_remote: bool,
}

impl WriteTransactionHandle {
    /// 创建处于活跃状态的写事务句柄。
    fn new(repo_key: String, tx_id: u64, is_remote: bool) -> Self {
        Self {
            active: Arc::new(AtomicBool::new(true)),
            repo_key,
            tx_id,
            is_remote,
        }
    }

    /// 检查当前句柄是否仍活跃且锁定在指定的规范仓库标识上。
    pub fn holds(&self, repo_key: &str) -> bool {
        self.repo_key == repo_key && self.active.load(Ordering::Acquire)
    }

    /// 标记句柄失效，关闭重入许可。
    pub fn finish(&self) {
        self.active.store(false, Ordering::Release);
    }

    /// 若当前为活跃远端写事务，返回其底层事务 ID；本机或已失效时返回 `None`。
    pub fn remote_transaction_id(&self) -> Option<u64> {
        if self.is_remote && self.active.load(Ordering::Acquire) {
            Some(self.tx_id)
        } else {
            None
        }
    }

    /// 若当前为活跃本机写事务，返回其底层事务 ID；远端或已失效时返回 `None`。
    fn local_transaction_id(&self) -> Option<u64> {
        if !self.is_remote && self.active.load(Ordering::Acquire) {
            Some(self.tx_id)
        } else {
            None
        }
    }
}

/// Git 写事务的 RAII 守卫；持有期间的嵌套写命令可重入跳过仓库写锁，离开作用域自动释放写锁。
#[derive(Debug)]
pub struct GitWriteTransaction {
    /// 绑定了当前写事务作用域的派生执行器。
    runner: GitRunner,

    /// 是否由本守卫真正拥有底层写锁（可重入嵌套守卫为 `false`，退出时不重复释放）。
    owns_lock: bool,
}

impl GitWriteTransaction {
    /// 返回绑定了本事务作用域的 `GitRunner`，用于执行事务内的多条写命令。
    pub fn runner(&self) -> &GitRunner {
        &self.runner
    }

    /// 显式结束写事务；仅当本守卫真正拥有写锁时才使句柄失效并释放底层写锁。
    pub fn finish(mut self) {
        if self.owns_lock {
            self.release_lock();
            self.owns_lock = false;
        }
    }

    /// 使事务句柄失效并向对应本机或远端队列归还写锁。
    fn release_lock(&self) {
        let Some(handle) = &self.runner.transaction else {
            return;
        };

        handle.finish();

        if handle.is_remote {
            if let Some(remote) = &self.runner.remote {
                remote.end_write_transaction(handle.tx_id);
            }
        } else {
            self.runner
                .runtime
                .local_queue()
                .end_write_transaction(handle.tx_id);
        }
    }
}

impl Drop for GitWriteTransaction {
    fn drop(&mut self) {
        if self.owns_lock {
            self.release_lock();
            self.owns_lock = false;
        }
    }
}

/// 跨 `GitRunner` 实例共享的 Git 运行时，管理本机并发队列、不可变读取缓存、设置、凭据作用域与诊断出口。
pub struct GitRuntime {
    /// 本机 Git 并发槽位与仓库串行写锁队列。
    local_queue: LocalOperationQueue,

    /// 按仓库隔离的不可变只读结果 LRU 缓存。
    immutable_cache: ImmutableReadCache,

    /// 本机 Git 可执行文件、SSH 程序、回调程序与环境变量设置。
    local_settings: RwLock<LocalGitSettings>,

    /// 托管服务配置的 HTTPS 凭据作用域前缀列表。
    credential_scopes: RwLock<Vec<String>>,

    /// 宿主平台提供的本机废纸篓访问端口。
    local_trash: Mutex<Option<Arc<dyn LocalTrashPort>>>,

    /// 可选的运行时专属诊断接收端；未设置时转发到全局诊断总线。
    diagnostics: Option<Arc<dyn DiagnosticsSink>>,
}

impl fmt::Debug for GitRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GitRuntime")
            .field("has_diagnostics", &self.diagnostics.is_some())
            .finish()
    }
}

impl Default for GitRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl GitRuntime {
    /// 创建使用默认队列、缓存与全局诊断总线的 Git 运行时。
    pub fn new() -> Self {
        Self {
            local_queue: LocalOperationQueue::new(),
            immutable_cache: ImmutableReadCache::default(),
            local_settings: RwLock::new(LocalGitSettings::default()),
            credential_scopes: RwLock::new(Vec::new()),
            local_trash: Mutex::new(None),
            diagnostics: None,
        }
    }

    /// 创建绑定独立诊断日志接收端的 Git 运行时，便于隔离测试或自定义宿主接线。
    pub fn with_diagnostics(sink: Arc<dyn DiagnosticsSink>) -> Self {
        Self {
            local_queue: LocalOperationQueue::new(),
            immutable_cache: ImmutableReadCache::default(),
            local_settings: RwLock::new(LocalGitSettings::default()),
            credential_scopes: RwLock::new(Vec::new()),
            local_trash: Mutex::new(None),
            diagnostics: Some(sink),
        }
    }

    /// 更新本机 Git 执行设置。
    pub fn set_local_settings(&self, settings: LocalGitSettings) {
        if let Ok(mut guard) = self.local_settings.write() {
            *guard = settings;
        }
    }

    /// 读取本机 Git 执行设置快照。
    pub fn local_settings(&self) -> LocalGitSettings {
        self.local_settings
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 更新托管服务 HTTPS 凭据作用域前缀列表。
    pub fn set_credential_scopes(&self, scopes: Vec<String>) {
        if let Ok(mut guard) = self.credential_scopes.write() {
            *guard = scopes;
        }
    }

    /// 读取托管服务 HTTPS 凭据作用域前缀列表快照。
    pub fn credential_scopes(&self) -> Vec<String> {
        self.credential_scopes
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 注册或清除本机废纸篓访问端口。
    pub fn set_local_trash_port(&self, port: Option<Arc<dyn LocalTrashPort>>) {
        *lock_mutex(&self.local_trash) = port;
    }

    /// 返回当前已注册的本机废纸篓访问端口（若有）。
    pub fn local_trash_port(&self) -> Option<Arc<dyn LocalTrashPort>> {
        lock_mutex(&self.local_trash).clone()
    }

    /// 返回不可变只读结果缓存引用。
    pub fn immutable_cache(&self) -> &ImmutableReadCache {
        &self.immutable_cache
    }

    /// 返回本机操作并发队列引用。
    pub fn local_queue(&self) -> &LocalOperationQueue {
        &self.local_queue
    }

    /// 投递结构化诊断日志；若配置了运行时专属接收端则直接投递，否则走全局诊断总线。
    pub fn emit_log(
        &self,
        category: &str,
        level: DiagnosticLevel,
        message: &str,
        fields: &[DiagnosticEntry],
    ) {
        if let Some(sink) = &self.diagnostics {
            sink.log(category, level, message, fields);
        } else {
            emit_diagnostic(category, level, message, fields);
        }
    }
}

/// 面向本机与远端仓库的统一 Git 命令执行器，承载排队、认证、脱敏、缓存与写事务上下文。
#[derive(Clone)]
pub struct GitRunner {
    /// 目标仓库位置（本机路径或远端主机别名加路径）。
    location: GitLocation,

    /// 所属共享 Git 运行时。
    runtime: Arc<GitRuntime>,

    /// 远端连接实例；本机执行器为 `None`。
    remote: Option<Arc<SshConnection>>,

    /// 本机子进程继承的基础环境配置。
    base_environment: ProcessEnvironment,

    /// 可选的固定本机设置覆盖（主要用于隔离测试）。
    fixed_settings: Option<LocalGitSettings>,

    /// 该执行器发起的回调是否允许弹出交互提示。
    allows_interaction: bool,

    /// 本机网络与签名操作使用的回调处理器。
    credential_handler: Option<Arc<dyn CallbackHandler>>,

    /// 写操作期间记录的废纸篓转移日志。
    trash_log: Option<TrashLog>,

    /// 写操作期间记录的远端引用推送日志。
    push_log: Option<PushLog>,

    /// 当前活跃的写事务句柄（存在时同仓库写命令可重入跳过写锁）。
    transaction: Option<WriteTransactionHandle>,
}

impl fmt::Debug for GitRunner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GitRunner")
            .field("location", &self.location)
            .field("has_remote", &self.remote.is_some())
            .field("allows_interaction", &self.allows_interaction)
            .field("has_transaction", &self.transaction.is_some())
            .finish()
    }
}

impl GitRunner {
    /// 创建针对本机工作区路径的 `GitRunner`。
    pub fn new_local(path: impl Into<String>, runtime: Arc<GitRuntime>) -> Self {
        Self {
            location: GitLocation::Local { path: path.into() },
            runtime,
            remote: None,
            base_environment: ProcessEnvironment::default(),
            fixed_settings: None,
            allows_interaction: true,
            credential_handler: None,
            trash_log: None,
            push_log: None,
            transaction: None,
        }
    }

    /// 创建经共享 `SshConnection` 在远端执行的 `GitRunner`。
    pub fn new_remote(
        location: GitLocation,
        remote: Arc<SshConnection>,
        runtime: Arc<GitRuntime>,
    ) -> Self {
        Self {
            location,
            runtime,
            remote: Some(remote),
            base_environment: ProcessEnvironment::default(),
            fixed_settings: None,
            allows_interaction: true,
            credential_handler: None,
            trash_log: None,
            push_log: None,
            transaction: None,
        }
    }

    /// 注入本机子进程基础环境变量配置（测试隔离用）。
    pub fn with_base_environment(mut self, environment: ProcessEnvironment) -> Self {
        self.base_environment = environment;
        self
    }

    /// 注入固定本机 Git 设置，不读取运行时全局设置。
    pub fn with_fixed_settings(mut self, settings: LocalGitSettings) -> Self {
        self.fixed_settings = Some(settings);
        self
    }

    /// 安装本机认证与签名操作使用的回调处理器。
    pub fn with_credential_handler(mut self, handler: Arc<dyn CallbackHandler>) -> Self {
        self.credential_handler = Some(handler);
        self
    }

    /// 移除已安装的本机认证与签名回调处理器。
    pub fn without_credential_handler(mut self) -> Self {
        self.credential_handler = None;
        self
    }

    /// 派生指定交互权限的执行器，保留连接、凭据处理器、当前事务与已有日志。
    pub fn allowing_interaction(&self, allowed: bool) -> Self {
        let mut runner = self.clone();
        runner.allows_interaction = allowed;
        runner
    }

    /// 派生指向指定本机路径的执行器，复用运行时与设置但不继承远端连接或原写事务句柄。
    pub fn for_local_path(&self, path: impl Into<String>) -> Self {
        Self {
            location: GitLocation::Local { path: path.into() },
            runtime: Arc::clone(&self.runtime),
            remote: None,
            base_environment: self.base_environment.clone(),
            fixed_settings: self.fixed_settings.clone(),
            allows_interaction: self.allows_interaction,
            credential_handler: self.credential_handler.clone(),
            trash_log: self.trash_log.clone(),
            push_log: self.push_log.clone(),
            transaction: None,
        }
    }

    /// 派生绑定废纸篓或推送记录的执行器，传入 `None` 的一方保留原有日志引用。
    pub fn recording(&self, trash: Option<TrashLog>, pushes: Option<PushLog>) -> Self {
        let mut runner = self.clone();

        if let Some(trash) = trash {
            runner.trash_log = Some(trash);
        }

        if let Some(pushes) = pushes {
            runner.push_log = Some(pushes);
        }

        runner
    }

    /// 返回目标仓库位置引用。
    pub fn location(&self) -> &GitLocation {
        &self.location
    }

    /// 返回所属运行时引用。
    pub fn runtime(&self) -> &Arc<GitRuntime> {
        &self.runtime
    }

    /// 返回绑定的远端 SSH 连接引用（若有）。
    pub fn remote(&self) -> Option<&Arc<SshConnection>> {
        self.remote.as_ref()
    }

    /// 返回当前执行器是否允许弹出交互提示。
    pub fn allows_interaction(&self) -> bool {
        self.allows_interaction
    }

    /// 返回绑定的废纸篓日志（若有）。
    pub fn trash_log(&self) -> Option<&TrashLog> {
        self.trash_log.as_ref()
    }

    /// 返回绑定的推送日志（若有）。
    pub fn push_log(&self) -> Option<&PushLog> {
        self.push_log.as_ref()
    }

    /// 返回当前执行器是否指向远端 SSH 仓库。
    pub(crate) fn is_remote(&self) -> bool {
        self.remote.is_some() || matches!(self.location, GitLocation::Remote { .. })
    }

    /// 返回仓库所在机器的空设备路径：远端固定为 `"/dev/null"`，本机取当前平台空设备。
    pub fn null_device_path(&self) -> &'static str {
        if self.is_remote() {
            "/dev/null"
        } else {
            crate::process::platform::null_device_path()
        }
    }

    /// 返回当前生效的本机 Git 设置：优先使用固定设置，否则读取运行时共享设置快照。
    pub(crate) fn effective_local_settings(&self) -> LocalGitSettings {
        self.fixed_settings
            .clone()
            .unwrap_or_else(|| self.runtime.local_settings())
    }

    /// 返回当前活跃的远端写事务 ID，供上层文件服务与 FFI 桥接读取。
    pub fn active_remote_transaction_id(&self) -> Option<u64> {
        self.transaction
            .as_ref()
            .and_then(WriteTransactionHandle::remote_transaction_id)
    }

    /// 执行一条 Git 子命令，成功时返回标准输出原始字节。
    pub async fn run(
        &self,
        arguments: &[String],
        input: Option<&[u8]>,
        cancel: CancelToken,
    ) -> Result<Vec<u8>, GitExecutionError> {
        let result = self
            .execute(
                arguments,
                input,
                &GitExecutionOptions::default(),
                None,
                cancel,
            )
            .await?;

        Ok(result.stdout)
    }

    /// 执行 Git 子命令并返回完整结果，按读写属性自动排队，并对失败或取消记录隐私安全的诊断日志。
    pub async fn execute(
        &self,
        arguments: &[String],
        input: Option<&[u8]>,
        options: &GitExecutionOptions,
        sink: Option<Arc<dyn GitOperationSink>>,
        cancel: CancelToken,
    ) -> Result<GitCommandResult, GitExecutionError> {
        self.execute_with_local_env(arguments, input, options, &[], sink, cancel)
            .await
    }

    /// 执行 Git 子命令并返回完整结果，允许调用方在仅限本机执行时追加额外环境变量覆盖。
    pub(crate) async fn execute_with_local_env(
        &self,
        arguments: &[String],
        input: Option<&[u8]>,
        options: &GitExecutionOptions,
        extra_local_env: &[EnvOverride],
        sink: Option<Arc<dyn GitOperationSink>>,
        cancel: CancelToken,
    ) -> Result<GitCommandResult, GitExecutionError> {
        let effective_interaction = options.allows_interaction && self.allows_interaction;

        if let Some(remote) = &self.remote {
            let stdin = match input {
                Some(bytes) if !bytes.is_empty() => SshStdin::Bytes(bytes.to_vec()),
                _ => SshStdin::None,
            };

            let ssh_sink = sink.map(|git_sink| {
                Arc::new(SshToGitSink { sink: git_sink }) as Arc<dyn SshOperationSink>
            });

            let result = remote
                .execute_git(
                    arguments,
                    stdin,
                    &options.accepted_exit_codes,
                    options.output_mode,
                    effective_interaction,
                    !is_git_read_only(arguments),
                    self.active_remote_transaction_id(),
                    ssh_sink,
                    cancel,
                )
                .await
                .map(GitCommandResult::from)
                .map_err(GitExecutionError::from_ssh_operation_error);

            if let Err(GitExecutionError::Git(err)) = &result {
                self.log_git_error(arguments, err);
            }

            return result;
        }

        if self.is_remote() {
            return Err(GitExecutionError::Ssh(SshError::new(
                SshErrorKind::Unavailable,
            )));
        }

        let writing = !is_git_read_only(arguments);
        let local_tx_id = self
            .transaction
            .as_ref()
            .and_then(WriteTransactionHandle::local_transaction_id);

        let _permit = match self
            .runtime
            .local_queue()
            .acquire(self.location.path(), writing, local_tx_id, Some(&cancel))
            .await
        {
            Ok(permit) => permit,

            Err(QuotaCancelled) => {
                self.log_queue_cancellation(arguments);
                return Err(GitExecutionError::Git(GitError::cancelled(arguments)));
            }
        };

        if cancel.is_cancelled() {
            self.log_queue_cancellation(arguments);
            return Err(GitExecutionError::Git(GitError::cancelled(arguments)));
        }

        if let Some(sink_ref) = &sink {
            sink_ref.on_event(GitOperationEvent::Started);
        }

        let result = self
            .execute_locally(
                arguments,
                input,
                options,
                extra_local_env,
                effective_interaction,
                sink,
                cancel,
            )
            .await;

        if let Err(GitExecutionError::Git(err)) = &result {
            self.log_git_error(arguments, err);
        }

        result
    }

    /// 执行输出完全由对象哈希决定的只读查询；成功结果写入 LRU 缓存，失败与取消不缓存。
    pub async fn immutable_run(
        &self,
        arguments: &[String],
        input: Option<&[u8]>,
        cancel: CancelToken,
    ) -> Result<Vec<u8>, GitExecutionError> {
        let key = ImmutableReadKey::new(self.location.clone(), arguments, input);

        if let Some(cached) = self.runtime.immutable_cache().get(&key) {
            return Ok(cached);
        }

        let output = self.run(arguments, input, cancel).await?;
        self.runtime.immutable_cache().store(key, output.clone());
        Ok(output)
    }

    /// 以流式模式执行命令并实时将标准输出写入目标文件；任何失败、写盘错误、取消或提前 drop 均立即中止命令并清理半截文件。
    pub async fn stream_to_file(
        &self,
        arguments: &[String],
        destination: &Path,
        cancel: CancelToken,
    ) -> Result<(), GitExecutionError> {
        /// 流式落盘 RAII 清理守卫：提前 drop 或出错时中止桥接任务、关闭句柄并清理半截目标文件。
        struct StreamToFileGuard {
            /// 监听外部取消并转发至内部合并令牌的桥接任务。
            cancel_bridge: Option<tokio::task::JoinHandle<()>>,

            /// 内部合并取消令牌，提前 drop 时主动取消在途命令。
            combined_cancel: CancelToken,

            /// 目标文件写入接收器。
            sink: Arc<FileStreamSink>,

            /// 目标本地文件路径。
            destination: std::path::PathBuf,

            /// 析构时是否删除尚未确认成功落盘的目标文件。
            remove_file_on_drop: bool,
        }

        impl StreamToFileGuard {
            /// 正常收尾前停止取消桥接任务。
            async fn stop_bridge(&mut self) {
                if let Some(handle) = self.cancel_bridge.take() {
                    handle.abort();
                    let _ = handle.await;
                }
            }

            /// 落盘成功后解除析构删档武装。
            fn disarm(&mut self) {
                self.remove_file_on_drop = false;
            }
        }

        impl Drop for StreamToFileGuard {
            fn drop(&mut self) {
                if let Some(handle) = self.cancel_bridge.take() {
                    handle.abort();
                }

                if self.remove_file_on_drop {
                    self.combined_cancel.cancel();
                    let _ = self.sink.close_and_take_error();
                    let _ = std::fs::remove_file(&self.destination);
                }
            }
        }

        if cancel.is_cancelled() {
            self.log_queue_cancellation(arguments);
            return Err(GitExecutionError::Git(GitError::cancelled(arguments)));
        }

        let file = File::create(destination).map_err(|err| {
            GitExecutionError::Git(GitError {
                result: GitCommandResult::new(
                    arguments.to_vec(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    false,
                ),
                kind: GitErrorKind::ProcessIoFailed,
                diagnostic: Some(err.to_string()),
            })
        })?;

        let combined_cancel = CancelToken::new();
        let bridge_cancel = combined_cancel.clone();
        let caller_cancel = cancel.clone();
        let cancel_bridge = tokio::spawn(async move {
            caller_cancel.cancelled().await;
            bridge_cancel.cancel();
        });

        let sink = Arc::new(FileStreamSink::new(file, combined_cancel.clone()));
        let mut guard = StreamToFileGuard {
            cancel_bridge: Some(cancel_bridge),
            combined_cancel: combined_cancel.clone(),
            sink: Arc::clone(&sink),
            destination: destination.to_path_buf(),
            remove_file_on_drop: true,
        };

        let options = GitExecutionOptions {
            output_mode: OutputMode::Streamed,
            ..GitExecutionOptions::default()
        };

        let exec_result = self
            .execute(
                arguments,
                None,
                &options,
                Some(Arc::clone(&sink) as Arc<dyn GitOperationSink>),
                combined_cancel,
            )
            .await;

        guard.stop_bridge().await;
        let write_failure = sink.close_and_take_error();

        if let Some(diagnostic) = write_failure {
            let _ = std::fs::remove_file(destination);
            guard.disarm();

            if cancel.is_cancelled() {
                return Err(GitExecutionError::Git(GitError::cancelled(arguments)));
            }

            let partial = match exec_result {
                Ok(cmd_result) => cmd_result,

                Err(GitExecutionError::Git(err)) => err.result,

                Err(GitExecutionError::Ssh(_)) => {
                    GitCommandResult::new(arguments.to_vec(), Vec::new(), Vec::new(), None, false)
                }
            };

            return Err(GitExecutionError::Git(GitError {
                result: partial,
                kind: GitErrorKind::ProcessIoFailed,
                diagnostic: Some(diagnostic),
            }));
        }

        match exec_result {
            Err(err) => {
                let _ = std::fs::remove_file(destination);
                guard.disarm();
                Err(err)
            }

            Ok(_) => {
                guard.disarm();
                Ok(())
            }
        }
    }

    /// 开启跨多条写命令的仓库写事务；同一执行器上同仓库嵌套开启时返回可重入无锁守卫。
    pub async fn begin_write_transaction(
        &self,
        cancel: CancelToken,
    ) -> Result<GitWriteTransaction, GitExecutionError> {
        let tx_args = ["write-transaction".to_owned()];

        if cancel.is_cancelled() {
            return Err(GitExecutionError::Git(GitError::cancelled(&tx_args)));
        }

        if let Some(remote) = &self.remote {
            // 已打开过的工作区连接直接复用规范身份，避免断线状态静默重连。
            let target = match remote.repository() {
                Some(existing) => existing,
                None => remote.open().await?,
            };

            let repo_key = SshQuotaPool::repo_key(&target.host, &target.path);

            if self
                .transaction
                .as_ref()
                .is_some_and(|handle| handle.holds(&repo_key))
            {
                return Ok(GitWriteTransaction {
                    runner: self.clone(),
                    owns_lock: false,
                });
            }

            let tx_id = remote
                .begin_write_transaction(cancel)
                .await
                .map_err(GitExecutionError::from_ssh_operation_error)?;

            let handle = WriteTransactionHandle::new(repo_key, tx_id, true);
            let mut scoped = self.clone();
            scoped.transaction = Some(handle);

            return Ok(GitWriteTransaction {
                runner: scoped,
                owns_lock: true,
            });
        }

        if self.is_remote() {
            return Err(GitExecutionError::Ssh(SshError::new(
                SshErrorKind::Unavailable,
            )));
        }

        let repo_key = self
            .runtime
            .local_queue()
            .repo_lock_key(self.location.path());

        if self
            .transaction
            .as_ref()
            .is_some_and(|handle| handle.holds(&repo_key))
        {
            return Ok(GitWriteTransaction {
                runner: self.clone(),
                owns_lock: false,
            });
        }

        let tx_id = self
            .runtime
            .local_queue()
            .begin_write_transaction(&repo_key, Some(&cancel))
            .await
            .map_err(|QuotaCancelled| GitExecutionError::Git(GitError::cancelled(&tx_args)))?;

        let handle = WriteTransactionHandle::new(repo_key, tx_id, false);
        let mut scoped = self.clone();
        scoped.transaction = Some(handle);

        Ok(GitWriteTransaction {
            runner: scoped,
            owns_lock: true,
        })
    }

    /// 在仓库写事务守卫内执行异步组合写操作，确保正常返回、报错或取消均可靠释放写锁。
    pub async fn write_transaction<T, F, Fut>(
        &self,
        cancel: CancelToken,
        action: F,
    ) -> Result<T, GitExecutionError>
    where
        F: FnOnce(GitRunner) -> Fut,
        Fut: Future<Output = Result<T, GitExecutionError>>,
    {
        let tx = self.begin_write_transaction(cancel).await?;
        let scoped_runner = tx.runner().clone();
        let outcome = action(scoped_runner).await;
        tx.finish();
        outcome
    }

    /// 在本机启动 Git 子进程；需要认证或签名的命令在挂载回调处理器时经 `LocalAuthSession` 执行。
    #[expect(
        clippy::too_many_arguments,
        reason = "本机执行需要透传额外环境变量与回调参数"
    )]
    async fn execute_locally(
        &self,
        arguments: &[String],
        input: Option<&[u8]>,
        options: &GitExecutionOptions,
        extra_local_env: &[EnvOverride],
        effective_interaction: bool,
        sink: Option<Arc<dyn GitOperationSink>>,
        cancel: CancelToken,
    ) -> Result<GitCommandResult, GitExecutionError> {
        let settings = self.effective_local_settings();

        let git_executable = settings.effective_git_executable().to_owned();
        let mut environment = self.build_local_environment(&settings, &git_executable);

        // 追加调用方指定的本机额外环境变量（在固定 Git 变量之后、认证会话覆盖之前，避免覆盖认证会话变量）。
        environment
            .overrides
            .extend(extra_local_env.iter().cloned());

        let session = if requires_local_authentication(arguments)
            && let Some(handler) = &self.credential_handler
        {
            Some(Arc::new(LocalAuthSession::start(
                self.location.display_path(),
                effective_interaction,
                settings.callback_executable.as_deref(),
                Arc::clone(handler),
            )?))
        } else {
            None
        };

        let mut process_arguments = Vec::with_capacity(
            2 + global_git_options().len()
                + arguments.len()
                + if session.is_some() { 12 } else { 0 },
        );

        process_arguments.push("-C".to_owned());
        process_arguments.push(self.location.path().to_owned());
        process_arguments.extend(global_git_options().iter().map(|opt| (*opt).to_owned()));

        if let Some(active_session) = &session {
            let scopes = self.runtime.credential_scopes();
            let ssh_executable = settings.effective_ssh_executable();

            process_arguments
                .extend(active_session.build_local_callback_options(&scopes, &ssh_executable));
            environment
                .overrides
                .extend(active_session.env_overrides(&git_executable));
        }

        process_arguments.extend(arguments.iter().cloned());

        let stdin = match input {
            Some(bytes) if !bytes.is_empty() => ProcessStdin::Bytes(bytes.to_vec()),
            _ => ProcessStdin::None,
        };

        let output_adapter = Arc::new(RedactingLocalSink {
            redactor: Mutex::new(OutputRedactor::new(arguments)),
            session: session.clone(),
            sink,
        });

        let request = LocalProcessRequest {
            executable: git_executable,
            arguments: process_arguments,
            working_directory: None,
            environment,
            stdin,
            output_mode: options.output_mode,
            stdout_limit: DEFAULT_STDOUT_LIMIT,
            stderr_limit: DEFAULT_STDERR_LIMIT,
            cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
        };

        let raw = execute_local_process(
            request,
            cancel.clone(),
            Some(Arc::clone(&output_adapter) as Arc<dyn ProcessOutputSink>),
        )
        .await;

        let secrets = session
            .as_ref()
            .map(|active| active.sensitive_values())
            .unwrap_or_default();

        output_adapter.flush(&secrets);

        let result =
            output_adapter.build_redacted_result(raw, arguments, &secrets, cancel.is_cancelled());

        // 确保结果脱敏完成后再释放认证会话与临时目录。
        drop(session);

        map_local_process_result(result.0, result.1, result.2, &options.accepted_exit_codes)
            .map_err(GitExecutionError::Git)
    }

    /// 组装本机 Git 子进程环境变量：基础环境 → 设置变量与 Git 父目录前置 `PATH` → 移除干扰变量 → 固定 locale 与禁用终端提示。
    fn build_local_environment(
        &self,
        settings: &LocalGitSettings,
        git_executable: &str,
    ) -> ProcessEnvironment {
        let mut environment = self.base_environment.clone();

        for (key, value) in &settings.environment_variables {
            if is_valid_env_name(key) {
                environment.overrides.push(EnvOverride {
                    key: key.clone(),
                    value: Some(value.clone()),
                });
            }
        }

        // 若 Git 可执行文件带父目录且不在当前 `PATH` 中，将其前置以便查找同目录随附的 `git-lfs` 等辅助程序。
        if let Some(parent) = Path::new(git_executable)
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
        {
            let parent_str = parent.to_string_lossy();
            let existing_path = effective_env_value(&environment, "PATH", current_platform());
            let updated_path = prepend_to_path(existing_path.as_deref(), &parent_str);

            if Some(updated_path.as_str()) != existing_path.as_deref() {
                environment.overrides.push(EnvOverride {
                    key: "PATH".to_owned(),
                    value: Some(updated_path),
                });
            }
        }

        for key in COMMON_REMOVED_GIT_ENV_VARS {
            environment.overrides.push(EnvOverride {
                key: (*key).to_owned(),
                value: None,
            });
        }

        for (key, value) in FIXED_GIT_ENV_VARS {
            environment.overrides.push(EnvOverride {
                key: (*key).to_owned(),
                value: Some((*value).to_owned()),
            });
        }

        environment
    }

    /// 记录 Git 命令失败或执行期间取消日志（仅含公开字段，不记录参数、输出与路径）。
    fn log_git_error(&self, arguments: &[String], error: &GitError) {
        let command = git_command_name(arguments).unwrap_or("git");

        let exit_code = error
            .exit_code()
            .map(|code| code.to_string())
            .unwrap_or_else(|| "-".to_owned());

        let category = error.kind.as_str();

        let (level, message) = if error.is_cancelled() {
            (DiagnosticLevel::Info, "Git 子命令已取消")
        } else {
            (DiagnosticLevel::Error, "Git 子命令失败")
        };

        self.runtime.emit_log(
            "GitRunner",
            level,
            message,
            &[
                DiagnosticEntry {
                    label: "子命令".to_owned(),
                    value: DiagnosticField::Public(command.to_owned()),
                },
                DiagnosticEntry {
                    label: "退出码".to_owned(),
                    value: DiagnosticField::Public(exit_code),
                },
                DiagnosticEntry {
                    label: "类别".to_owned(),
                    value: DiagnosticField::Public(category.to_owned()),
                },
            ],
        );
    }

    /// 记录命令在排队或进入执行前被取消的日志（仅包含子命令名）。
    fn log_queue_cancellation(&self, arguments: &[String]) {
        let command = git_command_name(arguments).unwrap_or("git");

        self.runtime.emit_log(
            "GitRunner",
            DiagnosticLevel::Info,
            "Git 子命令在排队或执行中被取消",
            &[DiagnosticEntry {
                label: "子命令".to_owned(),
                value: DiagnosticField::Public(command.to_owned()),
            }],
        );
    }
}

/// 将 `SshOperationEvent` 桥接为统一的 `GitOperationEvent`。
struct SshToGitSink {
    /// 上层 Git 事件接收端。
    sink: Arc<dyn GitOperationSink>,
}

impl SshOperationSink for SshToGitSink {
    fn on_event(&self, event: SshOperationEvent) {
        let mapped = match event {
            SshOperationEvent::Started => GitOperationEvent::Started,
            SshOperationEvent::Stdout(data) => {
                GitOperationEvent::Output(GitOutputEvent::Stdout(data))
            }
            SshOperationEvent::Stderr(data) => {
                GitOperationEvent::Output(GitOutputEvent::Stderr(data))
            }
        };

        self.sink.on_event(mapped);
    }
}

/// 包装 `OutputRedactor` 的本机输出适配器，对流式回调与最终缓冲输出执行一致脱敏。
struct RedactingLocalSink {
    /// 流式跨块脱敏器。
    redactor: Mutex<OutputRedactor>,

    /// 可选的活跃本机认证会话，用于动态读取回调收集的敏感口令。
    session: Option<Arc<LocalAuthSession>>,

    /// 可选的上层事件接收端。
    sink: Option<Arc<dyn GitOperationSink>>,
}

impl RedactingLocalSink {
    /// 排空跨块滞留缓冲区并将尾部脱敏输出交付给上层接收端。
    fn flush(&self, secrets: &[Vec<u8>]) {
        let (tail_out, tail_err) = {
            let mut redactor = lock_mutex(&self.redactor);
            redactor.finish(secrets)
        };

        let Some(sink) = &self.sink else {
            return;
        };

        if !tail_out.is_empty() {
            sink.on_event(GitOperationEvent::Output(GitOutputEvent::Stdout(tail_out)));
        }

        if !tail_err.is_empty() {
            sink.on_event(GitOperationEvent::Output(GitOutputEvent::Stderr(tail_err)));
        }
    }

    /// 使用合并后的敏感口令集合对完整缓冲结果执行终态脱敏。
    fn build_redacted_result(
        &self,
        raw: LocalProcessResult,
        arguments: &[String],
        secrets: &[Vec<u8>],
        token_cancelled: bool,
    ) -> (GitCommandResult, ProcessFailureKind, Option<String>) {
        let (stdout, stderr) = {
            let redactor = lock_mutex(&self.redactor);
            (
                redactor.redact_bytes_with(&raw.stdout, secrets),
                redactor.redact_bytes_with(&raw.stderr, secrets),
            )
        };

        let result = GitCommandResult::new(
            arguments.to_vec(),
            stdout,
            stderr,
            raw.termination,
            raw.is_cancelled || token_cancelled,
        );

        (result, raw.failure_kind, raw.diagnostic)
    }
}

impl ProcessOutputSink for RedactingLocalSink {
    fn on_output(&self, data: &[u8], is_error: bool) {
        let secrets = self
            .session
            .as_ref()
            .map(|active| active.sensitive_values())
            .unwrap_or_default();

        let chunk = {
            let mut redactor = lock_mutex(&self.redactor);

            if is_error {
                redactor.push_stderr(data, &secrets).into_owned()
            } else {
                redactor.push_stdout(data, &secrets).into_owned()
            }
        };

        if chunk.is_empty() {
            return;
        }

        if let Some(sink) = &self.sink {
            let event = if is_error {
                GitOutputEvent::Stderr(chunk)
            } else {
                GitOutputEvent::Stdout(chunk)
            };

            sink.on_event(GitOperationEvent::Output(event));
        }
    }
}

/// 流式落盘写入器：只接收标准输出写入目标文件，遇 I/O 错误立即取消在途命令并在结束时显式关闭句柄。
struct FileStreamSink {
    /// 打开中的文件句柄与首个写盘错误信息。
    state: Mutex<(Option<File>, Option<String>)>,

    /// 写盘出错时用于立即中止在途命令的内部取消令牌。
    abort_token: CancelToken,
}

impl FileStreamSink {
    /// 使用已创建的可写文件与取消令牌初始化流式写入器。
    fn new(file: File, abort_token: CancelToken) -> Self {
        Self {
            state: Mutex::new((Some(file), None)),
            abort_token,
        }
    }

    /// 刷盘、关闭并显式释放 `File` 句柄（保证 Windows 在删除半截文件前不再占用句柄），返回首个写盘错误。
    fn close_and_take_error(&self) -> Option<String> {
        let mut guard = lock_mutex(&self.state);
        let mut file = guard.0.take();
        let mut failure = guard.1.take();

        if let Some(mut handle) = file.take()
            && let Err(err) = handle.flush()
            && failure.is_none()
        {
            failure = Some(err.to_string());
        }

        failure
    }
}

impl GitOperationSink for FileStreamSink {
    fn on_event(&self, event: GitOperationEvent) {
        let GitOperationEvent::Output(GitOutputEvent::Stdout(bytes)) = event else {
            return;
        };

        let failed = {
            let mut guard = lock_mutex(&self.state);

            if guard.1.is_some() {
                return;
            }

            if let Some(file) = guard.0.as_mut()
                && let Err(err) = file.write_all(&bytes)
            {
                guard.1 = Some(err.to_string());
                true
            } else {
                false
            }
        };

        if failed {
            self.abort_token.cancel();
        }
    }
}

/// 将本机进程执行结果按可接受退出码与失败类别映射为 `GitCommandResult` 或 `GitError`。
fn map_local_process_result(
    result: GitCommandResult,
    failure_kind: ProcessFailureKind,
    diagnostic: Option<String>,
    accepted_exit_codes: &[i32],
) -> Result<GitCommandResult, GitError> {
    if result.is_cancelled {
        return Err(GitError {
            result,
            kind: GitErrorKind::Cancelled,
            diagnostic: None,
        });
    }

    match failure_kind {
        ProcessFailureKind::None => {
            let accepted = result
                .exit_code()
                .is_some_and(|code| accepted_exit_codes.contains(&code));

            if accepted {
                Ok(result)
            } else {
                let kind = classify_git_error(&result);

                Err(GitError {
                    result,
                    kind,
                    diagnostic: None,
                })
            }
        }

        ProcessFailureKind::LaunchFailed => Err(GitError {
            result,
            kind: GitErrorKind::LaunchFailed,
            diagnostic,
        }),

        ProcessFailureKind::OutputLimitExceeded => Err(GitError {
            result,
            kind: GitErrorKind::OutputLimitExceeded,
            diagnostic: None,
        }),

        ProcessFailureKind::IoFailed => Err(GitError {
            result,
            kind: GitErrorKind::ProcessIoFailed,
            diagnostic,
        }),
    }
}

/// 统一恢复中毒互斥锁，保证异步执行与流式收尾路径不会二次崩溃。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
