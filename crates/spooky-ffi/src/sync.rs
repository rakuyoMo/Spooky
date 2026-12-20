//! 仓库同步、合并预览、推送与步骤确认事件流的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use spooky_core::git::{GitErrorKind, GitExecutionError, GitOutputEvent, GitRunner};
use spooky_core::sync::{
    self, ForcePushPreview, ForcePushStatus, MergeOptions, MergeOutcome, PushOptions,
    RemoteReferenceUpdate, SubmodulePushMode, SyncError, SyncEventSink, SyncOptions, SyncStep,
};
use tokio::sync::oneshot;

use crate::git::{FfiGitCommandResult, FfiGitExecutionError, FfiGitRunner};
use crate::references::{FfiReferenceError, FfiReferenceMergePreview};
use crate::runtime::FfiCancelToken;

/// 同步的三个步骤 FFI 枚举，按 Fetch → Pull → Push 顺序执行。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, uniffi::Enum)]
pub enum FfiSyncStep {
    /// 获取所选远端。
    Fetch,

    /// 把所选远端分支并入当前分支。
    Pull,

    /// 把当前分支推回同一个远端分支。
    Push,
}

impl From<SyncStep> for FfiSyncStep {
    fn from(step: SyncStep) -> Self {
        match step {
            SyncStep::Fetch => Self::Fetch,
            SyncStep::Pull => Self::Pull,
            SyncStep::Push => Self::Push,
        }
    }
}

impl From<FfiSyncStep> for SyncStep {
    fn from(step: FfiSyncStep) -> Self {
        match step {
            FfiSyncStep::Fetch => Self::Fetch,
            FfiSyncStep::Pull => Self::Pull,
            FfiSyncStep::Push => Self::Push,
        }
    }
}

/// 合并对话框显式选项的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiMergeOptions {
    /// 把改动放入暂存区，随后由提交区创建压缩提交。
    pub squash: bool,

    /// 即使能够快进也创建合并提交。
    pub always_create_commit: bool,

    /// 非快进合并完成后立即提交。
    pub commit: bool,

    /// 要求目标提交有可信签名。
    pub verify_signatures: bool,

    /// 用户明确要求跳过相关钩子。
    pub skip_hooks: bool,
}

impl From<MergeOptions> for FfiMergeOptions {
    fn from(options: MergeOptions) -> Self {
        Self {
            squash: options.squash,
            always_create_commit: options.always_create_commit,
            commit: options.commit,
            verify_signatures: options.verify_signatures,
            skip_hooks: options.skip_hooks,
        }
    }
}

impl From<FfiMergeOptions> for MergeOptions {
    fn from(options: FfiMergeOptions) -> Self {
        Self {
            squash: options.squash,
            always_create_commit: options.always_create_commit,
            commit: options.commit,
            verify_signatures: options.verify_signatures,
            skip_hooks: options.skip_hooks,
        }
    }
}

/// 合并结果的 FFI 枚举表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiMergeOutcome {
    /// 合并完成；不提交的合并与压缩合并停在提交之前，同样算完成。
    Merged,

    /// 合并停在待解决的冲突上，由工作区里的横幅接着收尾。
    Conflicts,
}

impl From<MergeOutcome> for FfiMergeOutcome {
    fn from(outcome: MergeOutcome) -> Self {
        match outcome {
            MergeOutcome::Merged => Self::Merged,
            MergeOutcome::Conflicts => Self::Conflicts,
        }
    }
}

/// 推送时子模块处理策略的 FFI 枚举表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSubmodulePushMode {
    /// 先推送子模块里远端还没有的提交。
    OnDemand,

    /// 推送前确认子模块引用的提交都已在远端，否则拒绝推送。
    Check,
}

impl From<SubmodulePushMode> for FfiSubmodulePushMode {
    fn from(mode: SubmodulePushMode) -> Self {
        match mode {
            SubmodulePushMode::OnDemand => Self::OnDemand,
            SubmodulePushMode::Check => Self::Check,
        }
    }
}

impl From<FfiSubmodulePushMode> for SubmodulePushMode {
    fn from(mode: FfiSubmodulePushMode) -> Self {
        match mode {
            FfiSubmodulePushMode::OnDemand => Self::OnDemand,
            FfiSubmodulePushMode::Check => Self::Check,
        }
    }
}

/// 推送附带选项的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiPushOptions {
    /// 在本次 refspec 之外推送全部标签。
    pub all_tags: bool,

    /// 递归处理子模块的方式；`None` 表示不处理子模块。
    pub submodules: Option<FfiSubmodulePushMode>,

    /// 用户明确要求跳过 `pre-push` 钩子。
    pub skip_hooks: bool,
}

impl From<PushOptions> for FfiPushOptions {
    fn from(options: PushOptions) -> Self {
        Self {
            all_tags: options.all_tags,
            submodules: options.submodules.map(Into::into),
            skip_hooks: options.skip_hooks,
        }
    }
}

impl From<FfiPushOptions> for PushOptions {
    fn from(options: FfiPushOptions) -> Self {
        Self {
            all_tags: options.all_tags,
            submodules: options.submodules.map(Into::into),
            skip_hooks: options.skip_hooks,
        }
    }
}

/// 同步对话框选项的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiSyncOptions {
    /// 以变基代替合并并入远端分支。
    pub rebase: bool,

    /// 要求取回的提交有可信签名。
    pub verify_signatures: bool,

    /// 推送的附带选项；其中的跳过钩子同样作用于拉取。
    pub push: FfiPushOptions,
}

impl From<SyncOptions> for FfiSyncOptions {
    fn from(options: SyncOptions) -> Self {
        Self {
            rebase: options.rebase,
            verify_signatures: options.verify_signatures,
            push: options.push.into(),
        }
    }
}

impl From<FfiSyncOptions> for SyncOptions {
    fn from(options: FfiSyncOptions) -> Self {
        Self {
            rebase: options.rebase,
            verify_signatures: options.verify_signatures,
            push: options.push.into(),
        }
    }
}

/// 远端分支当前版本与改写历史前最后一次所见版本关系的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiForcePushStatus {
    /// 远端分支只落后于本地分支，推送是快进。
    FastForward,

    /// 远端分支正是本地分支改写历史前的版本，可以放心覆盖。
    MatchesLastKnown,

    /// 两侧是同一个版本，不需要推送。
    SameRevision,

    /// 远端分支既不是改写前的版本，也没有本地从未见过的提交，覆盖前需要核对。
    DiffersFromLastKnown,

    /// 远端分支有本地从未见过的提交。
    NewerOnRemote {
        /// 远端独有提交个数。
        count: i64,
    },
}

impl From<ForcePushStatus> for FfiForcePushStatus {
    fn from(status: ForcePushStatus) -> Self {
        match status {
            ForcePushStatus::FastForward => Self::FastForward,
            ForcePushStatus::MatchesLastKnown => Self::MatchesLastKnown,
            ForcePushStatus::SameRevision => Self::SameRevision,
            ForcePushStatus::DiffersFromLastKnown => Self::DiffersFromLastKnown,
            ForcePushStatus::NewerOnRemote(count) => Self::NewerOnRemote { count },
        }
    }
}

/// 安全强推前核对结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiForcePushPreview {
    /// 本地分支的提交。
    pub source: String,

    /// 远端跟踪分支的提交，也是强推租约的期望值。
    pub destination: String,

    /// 推送后远端分支新增的提交数。
    pub introduced: i64,

    /// 推送后远端分支上被覆盖的提交数。
    pub overwritten: i64,

    /// 远端分支相对改写前版本的状态。
    pub status: FfiForcePushStatus,
}

impl From<ForcePushPreview> for FfiForcePushPreview {
    fn from(preview: ForcePushPreview) -> Self {
        Self {
            source: preview.source,
            destination: preview.destination,
            introduced: preview.introduced,
            overwritten: preview.overwritten,
            status: preview.status.into(),
        }
    }
}

/// Fetch / Push porcelain 引用更新结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRemoteReferenceUpdate {
    /// Git 协议中的状态标志字符串。
    pub flag: String,

    /// 更新的完整目标引用。
    pub reference: String,

    /// Fetch 前的对象标识。
    pub old_object: Option<String>,

    /// Fetch 后的对象标识。
    pub new_object: Option<String>,

    /// Push 的源引用。
    pub source: Option<String>,

    /// Push 的结果说明原文。
    pub summary: Option<String>,
}

impl From<RemoteReferenceUpdate> for FfiRemoteReferenceUpdate {
    fn from(update: RemoteReferenceUpdate) -> Self {
        Self {
            flag: update.flag.to_string(),
            reference: update.reference,
            old_object: update.old_object,
            new_object: update.new_object,
            source: update.source,
            summary: update.summary,
        }
    }
}

/// 同步操作的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiSyncError {
    /// 合并、变基、拉取与同步必须从干净工作区开始。
    DirtyWorkingCopy {
        /// 被挡住的是否为变基（包括变基拉取与变基同步）。
        rebase: bool,
    },

    /// 当前操作需要已出生且附着的本地分支。
    RequiresBranch,

    /// 选择的远端已不存在。
    MissingRemote,

    /// 分支没有配置跟踪上游，无法执行快速拉取。
    MissingUpstream,

    /// 查询或参数不符合操作要求。
    InvalidQuery,

    /// Git 结构化输出格式不符合预期，附带上下文说明。
    MalformedOutput {
        /// 出错的读取上下文名称。
        context: String,
    },

    /// 引用校验、快照或检出等引用层错误。
    Reference {
        /// 底层引用错误。
        error: FfiReferenceError,
    },

    /// Git 命令执行或 SSH 传输层错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },

    /// 操作被协作取消。
    Cancelled,
}

impl fmt::Display for FfiSyncError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DirtyWorkingCopy { rebase: true } => {
                formatter.write_str("working copy has uncommitted changes for rebase")
            }

            Self::DirtyWorkingCopy { rebase: false } => {
                formatter.write_str("working copy has tracked changes for merge")
            }

            Self::RequiresBranch => {
                formatter.write_str("operation requires an attached local branch")
            }

            Self::MissingRemote => formatter.write_str("remote does not exist"),

            Self::MissingUpstream => formatter.write_str("branch has no upstream"),

            Self::InvalidQuery => formatter.write_str("invalid sync query"),

            Self::MalformedOutput { context } => {
                write!(formatter, "malformed output ({context})")
            }

            Self::Reference { error } => error.fmt(formatter),

            Self::Execution { error } => error.fmt(formatter),

            Self::Cancelled => formatter.write_str("sync cancelled"),
        }
    }
}

impl std::error::Error for FfiSyncError {}

impl From<SyncError> for FfiSyncError {
    fn from(error: SyncError) -> Self {
        match error {
            SyncError::DirtyWorkingCopy { rebase } => Self::DirtyWorkingCopy { rebase },

            SyncError::RequiresBranch => Self::RequiresBranch,

            SyncError::MissingRemote => Self::MissingRemote,

            SyncError::MissingUpstream => Self::MissingUpstream,

            SyncError::InvalidQuery => Self::InvalidQuery,

            SyncError::MalformedOutput(context) => Self::MalformedOutput { context },

            SyncError::Reference(error) => Self::Reference {
                error: error.into(),
            },

            SyncError::Git(error) => Self::Execution {
                error: GitExecutionError::Git(error).into(),
            },

            SyncError::Ssh(error) => Self::Execution {
                error: GitExecutionError::Ssh(error).into(),
            },

            SyncError::Cancelled => Self::Cancelled,

            SyncError::Internal(diagnostic) => Self::Execution {
                error: FfiGitExecutionError::Git {
                    result: FfiGitCommandResult {
                        arguments: Vec::new(),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                        termination: None,
                        is_cancelled: false,
                    },
                    kind: GitErrorKind::ProcessIoFailed.into(),
                    diagnostic: Some(diagnostic),
                },
            },
        }
    }
}

/// 同步步骤切换通知的幂等异步确认对象；宿主完成步骤准备后调用 `complete()` 放行下一步 Git 命令。
#[derive(uniffi::Object)]
pub struct FfiSyncStepAck {
    /// 一次性放行发送端；消费后置为 `None` 以保证幂等。
    sender: Mutex<Option<oneshot::Sender<()>>>,
}

impl FfiSyncStepAck {
    /// 使用一次性通道发送端构造步骤确认对象。
    fn new(sender: oneshot::Sender<()>) -> Self {
        Self {
            sender: Mutex::new(Some(sender)),
        }
    }
}

#[uniffi::export]
impl FfiSyncStepAck {
    /// 幂等地标记当前同步步骤已准备就绪并唤醒等待中的 Rust 执行流。
    pub fn complete(&self) {
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();

        if let Some(tx) = sender {
            let _ = tx.send(());
        }
    }
}

/// 同步命令流式输出分片的 FFI 枚举表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSyncOutputEvent {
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

impl From<GitOutputEvent> for FfiSyncOutputEvent {
    fn from(event: GitOutputEvent) -> Self {
        match event {
            GitOutputEvent::Stdout(data) => Self::Stdout { data },
            GitOutputEvent::Stderr(data) => Self::Stderr { data },
        }
    }
}

/// 宿主侧实现的同步事件接收端回调接口，保证远端通知、输出流与步骤确认严格有序。
#[uniffi::export(callback_interface)]
pub trait FfiSyncEventSink: Send + Sync {
    /// 在开始获取某个远端之前同步通知远端名称。
    fn on_remote(&self, name: String);

    /// 接收 Git 命令的标准输出与标准错误流式分片。
    fn on_output(&self, event: FfiSyncOutputEvent);

    /// 在同步操作切换到某个步骤前通知宿主，并在宿主调用 `ack.complete()` 后才继续执行该步骤。
    fn on_step(&self, step: FfiSyncStep, ack: Arc<FfiSyncStepAck>);
}

/// 将 `FfiSyncEventSink` 回调接口适配为 `spooky_core::sync::SyncEventSink`。
struct FfiSyncEventSinkAdapter {
    /// 宿主侧提供的同步事件接收端实现。
    inner: Box<dyn FfiSyncEventSink>,
}

impl SyncEventSink for FfiSyncEventSinkAdapter {
    fn on_remote(&self, name: &str) {
        self.inner.on_remote(name.to_owned());
    }

    fn on_output(&self, event: GitOutputEvent) {
        self.inner.on_output(event.into());
    }

    fn on_step(&self, step: SyncStep) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let (tx, rx) = oneshot::channel();
        let ack = Arc::new(FfiSyncStepAck::new(tx));
        self.inner.on_step(step.into(), ack);

        Box::pin(async move {
            let _ = rx.await;
        })
    }
}

/// 解析 `fetch --porcelain` 的完整标准输出。
#[uniffi::export]
pub fn sync_parse_fetch(data: Vec<u8>) -> Result<Vec<FfiRemoteReferenceUpdate>, FfiSyncError> {
    let updates = sync::parse_fetch(&data)?;
    Ok(updates.into_iter().map(Into::into).collect())
}

/// 解析 `push --porcelain` 的完整标准输出。
#[uniffi::export]
pub fn sync_parse_push(data: Vec<u8>) -> Result<Vec<FfiRemoteReferenceUpdate>, FfiSyncError> {
    let updates = sync::parse_push(&data)?;
    Ok(updates.into_iter().map(Into::into).collect())
}

/// 获取指定或全部未跳过远端的引用更新。
#[uniffi::export]
pub async fn sync_fetch(
    runner: Arc<FfiGitRunner>,
    remote: Option<String>,
    prune: bool,
    all_tags: bool,
    submodules: bool,
    sink: Option<Box<dyn FfiSyncEventSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiRemoteReferenceUpdate>, FfiSyncError> {
    let core_sink = wrap_sync_sink(sink);
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        let updates = sync::fetch(
            &core,
            remote.as_deref(),
            prune,
            all_tags,
            submodules,
            core_sink,
            cancel,
        )
        .await?;

        Ok(updates.into_iter().map(Into::into).collect())
    })
    .await
}

/// 筛选自动获取的目标远端。
#[uniffi::export]
pub async fn sync_auto_fetch_targets(
    runner: Arc<FfiGitRunner>,
    remotes: Vec<String>,
    requires_host: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<String>, FfiSyncError> {
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        sync::auto_fetch_targets(&core, &remotes, requires_host, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 获取选定远端分支并执行 merge 或 rebase 拉取。
#[expect(
    clippy::too_many_arguments,
    reason = "UniFFI 异步拉取导出接口需接收远端、分支、策略与事件流参数"
)]
#[uniffi::export]
pub async fn sync_pull(
    runner: Arc<FfiGitRunner>,
    remote: Option<String>,
    branch: Option<String>,
    rebase: bool,
    verify_signatures: bool,
    skip_hooks: bool,
    sink: Option<Box<dyn FfiSyncEventSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSyncError> {
    let core_sink = wrap_sync_sink(sink);
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        sync::pull(
            &core,
            remote.as_deref(),
            branch.as_deref(),
            rebase,
            verify_signatures,
            skip_hooks,
            core_sink,
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 预览把指定版本并入 `HEAD` 时的结果，不改动工作树。
#[uniffi::export]
pub async fn sync_preview_merge(
    runner: Arc<FfiGitRunner>,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiReferenceMergePreview, FfiSyncError> {
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        sync::preview_merge(&core, &revision, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 合并指定版本到当前分支，停在待解决冲突上时返回 `Conflicts`。
#[uniffi::export]
pub async fn sync_merge(
    runner: Arc<FfiGitRunner>,
    revision: String,
    options: FfiMergeOptions,
    sink: Option<Box<dyn FfiSyncEventSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiMergeOutcome, FfiSyncError> {
    let core_options: MergeOptions = options.into();
    let core_sink = wrap_sync_sink(sink);
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        sync::merge(&core, &revision, core_options, core_sink, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 推送指定本地分支到远端分支，支持 `--force-with-lease` 并记录 `PushLog`。
#[expect(
    clippy::too_many_arguments,
    reason = "UniFFI 异步推送导出接口需接收源分支、远端、目标、租约与事件流参数"
)]
#[uniffi::export]
pub async fn sync_push(
    runner: Arc<FfiGitRunner>,
    branch: String,
    remote: String,
    destination: String,
    set_upstream: bool,
    options: FfiPushOptions,
    lease: Option<String>,
    sink: Option<Box<dyn FfiSyncEventSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiRemoteReferenceUpdate>, FfiSyncError> {
    let core_options: PushOptions = options.into();
    let core_sink = wrap_sync_sink(sink);
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        let updates = sync::push(
            &core,
            &branch,
            &remote,
            &destination,
            set_upstream,
            core_options,
            lease.as_deref(),
            core_sink,
            cancel,
        )
        .await?;

        Ok(updates.into_iter().map(Into::into).collect())
    })
    .await
}

/// 计算安全强推前的双向提交计数与远端状态，只读不改写仓库。
#[uniffi::export]
pub async fn sync_force_push_preview(
    runner: Arc<FfiGitRunner>,
    branch: String,
    destination: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiForcePushPreview, FfiSyncError> {
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        sync::force_push_preview(&core, &branch, &destination, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 把任意版本普通推送到远端指定引用。
#[uniffi::export]
pub async fn sync_push_revision(
    runner: Arc<FfiGitRunner>,
    revision: String,
    remote: String,
    destination: String,
    skip_hooks: bool,
    sink: Option<Box<dyn FfiSyncEventSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiRemoteReferenceUpdate>, FfiSyncError> {
    let core_sink = wrap_sync_sink(sink);
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        let updates = sync::push_revision(
            &core,
            &revision,
            &remote,
            &destination,
            skip_hooks,
            core_sink,
            cancel,
        )
        .await?;

        Ok(updates.into_iter().map(Into::into).collect())
    })
    .await
}

/// 把全部本地分支与标签推到远端，并为原先无上游的本地分支设置上游。
#[uniffi::export]
pub async fn sync_push_branches_and_tags(
    runner: Arc<FfiGitRunner>,
    remote: String,
    sink: Option<Box<dyn FfiSyncEventSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiRemoteReferenceUpdate>, FfiSyncError> {
    let core_sink = wrap_sync_sink(sink);
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        let updates = sync::push_branches_and_tags(&core, &remote, core_sink, cancel).await?;
        Ok(updates.into_iter().map(Into::into).collect())
    })
    .await
}

/// 把当前分支变基到指定提交之上。
#[uniffi::export]
pub async fn sync_rebase(
    runner: Arc<FfiGitRunner>,
    onto: String,
    skip_hooks: bool,
    sink: Option<Box<dyn FfiSyncEventSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSyncError> {
    let core_sink = wrap_sync_sink(sink);
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        sync::rebase(&core, &onto, skip_hooks, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 按 Fetch → Pull → Push 顺序在单个写事务内同步当前分支与远端分支。
#[uniffi::export]
pub async fn sync_sync(
    runner: Arc<FfiGitRunner>,
    remote: String,
    branch: String,
    options: FfiSyncOptions,
    sink: Option<Box<dyn FfiSyncEventSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSyncError> {
    let core_options: SyncOptions = options.into();
    let core_sink = wrap_sync_sink(sink);
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        sync::sync(&core, &remote, &branch, core_options, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 把父分支的新提交并入指定本地分支（合并或变基）；非当前分支时先检出目标分支。
#[uniffi::export]
pub async fn sync_update_branch(
    runner: Arc<FfiGitRunner>,
    branch: String,
    parent: String,
    rebase: bool,
    options: FfiMergeOptions,
    sink: Option<Box<dyn FfiSyncEventSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSyncError> {
    let core_options: MergeOptions = options.into();
    let core_sink = wrap_sync_sink(sink);
    let cancel = cancel_token.inner();

    run_sync_task(runner.inner().clone(), move |core| async move {
        sync::update_branch(
            &core,
            &branch,
            &parent,
            rebase,
            core_options,
            core_sink,
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 将可选 FFI 同步事件接收端包装为线程安全的核心 trait 对象。
fn wrap_sync_sink(sink: Option<Box<dyn FfiSyncEventSink>>) -> Option<Arc<dyn SyncEventSink>> {
    sink.map(|inner| Arc::new(FfiSyncEventSinkAdapter { inner }) as Arc<dyn SyncEventSink>)
}

/// 在共享 Tokio 运行时上调度同步操作，并统一映射任务调度异常。
async fn run_sync_task<T, F, Fut>(runner: GitRunner, action: F) -> Result<T, FfiSyncError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiSyncError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(SyncError::Internal(format!("sync task failed: {error}")).into())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spooky_core::references::ReferenceError;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 模拟宿主同步事件接收端，用于验证异步步骤确认与同流转发顺序。
    struct MockSyncSink {
        /// 记录 `on_remote` 与 `on_output` 事件序号及步骤触发状态。
        events: Arc<Mutex<Vec<String>>>,

        /// 控制是否立即完成 `ack`，用于验证等待行为。
        auto_ack: bool,

        /// 保存最近一次收到的 `ack`，供外部手动放行。
        last_ack: Arc<Mutex<Option<Arc<FfiSyncStepAck>>>>,

        /// 通知测试主流程 `on_step` 已被调用。
        step_entered: Arc<tokio::sync::Notify>,
    }

    impl FfiSyncEventSink for MockSyncSink {
        fn on_remote(&self, name: String) {
            self.events.lock().unwrap().push(format!("remote:{name}"));
        }

        fn on_output(&self, event: FfiSyncOutputEvent) {
            let label = match event {
                FfiSyncOutputEvent::Stdout { data } => {
                    format!("stdout:{}", String::from_utf8_lossy(&data))
                }

                FfiSyncOutputEvent::Stderr { data } => {
                    format!("stderr:{}", String::from_utf8_lossy(&data))
                }
            };

            self.events.lock().unwrap().push(label);
        }

        fn on_step(&self, step: FfiSyncStep, ack: Arc<FfiSyncStepAck>) {
            self.events.lock().unwrap().push(format!("step:{step:?}"));

            if self.auto_ack {
                ack.complete();
                ack.complete();
            } else {
                *self.last_ack.lock().unwrap() = Some(ack);
            }

            self.step_entered.notify_one();
        }
    }

    #[test]
    fn value_round_trips_and_pure_parsers_work() {
        let merge = FfiMergeOptions {
            squash: true,
            always_create_commit: false,
            commit: false,
            verify_signatures: true,
            skip_hooks: true,
        };
        assert_eq!(FfiMergeOptions::from(MergeOptions::from(merge)), merge);

        let sync_opts = FfiSyncOptions {
            rebase: true,
            verify_signatures: true,
            push: FfiPushOptions {
                all_tags: true,
                submodules: Some(FfiSubmodulePushMode::OnDemand),
                skip_hooks: true,
            },
        };
        assert_eq!(
            FfiSyncOptions::from(SyncOptions::from(sync_opts)),
            sync_opts
        );

        let oid1 = "0123456789abcdef0123456789abcdef01234567";
        let oid2 = "1111111111111111111111111111111111111111";
        let fetch_raw = format!("* {oid1} {oid2} refs/remotes/origin/main\n").into_bytes();
        let fetched = sync_parse_fetch(fetch_raw).expect("valid fetch");
        assert_eq!(fetched.len(), 1);
        assert_eq!(fetched[0].flag, "*");
        assert_eq!(fetched[0].reference, "refs/remotes/origin/main");

        let push_raw = b"To origin\n*\trefs/heads/feat:refs/heads/feat\t[new branch]\nDone\n";
        let pushed = sync_parse_push(push_raw.to_vec()).expect("valid push");
        assert_eq!(pushed.len(), 1);
        assert_eq!(pushed[0].flag, "*");
        assert_eq!(pushed[0].source.as_deref(), Some("refs/heads/feat"));

        assert_eq!(
            FfiSyncError::from(SyncError::DirtyWorkingCopy { rebase: true }),
            FfiSyncError::DirtyWorkingCopy { rebase: true }
        );
        assert_eq!(
            FfiSyncError::from(SyncError::Reference(ReferenceError::InvalidRefspec(
                "bad".to_owned()
            ))),
            FfiSyncError::Reference {
                error: FfiReferenceError::InvalidRefspec {
                    refspec: "bad".to_owned()
                }
            }
        );
    }

    #[tokio::test]
    async fn sync_step_ack_blocks_until_completed_and_is_idempotent() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let last_ack = Arc::new(Mutex::new(None));
        let step_entered = Arc::new(tokio::sync::Notify::new());
        let adapter = Arc::new(FfiSyncEventSinkAdapter {
            inner: Box::new(MockSyncSink {
                events: Arc::clone(&events),
                auto_ack: false,
                last_ack: Arc::clone(&last_ack),
                step_entered: Arc::clone(&step_entered),
            }),
        });

        adapter.on_remote("origin");
        adapter.on_output(GitOutputEvent::Stdout(b"hi".to_vec()));

        let finished = Arc::new(AtomicBool::new(false));
        let finished_flag = Arc::clone(&finished);
        let waiter_adapter = Arc::clone(&adapter);

        let handle = tokio::spawn(async move {
            waiter_adapter.on_step(SyncStep::Fetch).await;
            finished_flag.store(true, Ordering::SeqCst);
        });

        step_entered.notified().await;
        assert!(!finished.load(Ordering::SeqCst));

        let ack = last_ack
            .lock()
            .unwrap()
            .take()
            .expect("ack should be delivered");
        ack.complete();
        ack.complete();

        handle.await.expect("step ack waiter should complete");
        assert!(finished.load(Ordering::SeqCst));
        assert_eq!(
            *events.lock().unwrap(),
            vec!["remote:origin", "stdout:hi", "step:Fetch"]
        );
    }
}
