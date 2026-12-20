//! 仓库同步核心模块：获取、拉取、合并、变基、分支更新、推送与安全强推预览。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::git::{
    GitError, GitExecutionError, GitOperationEvent, GitOperationSink, GitOutputEvent, PushLogEntry,
    PushResult,
};
use crate::references::ReferenceError;
use crate::ssh::SshError;
use crate::working_copy::WorkingCopyServiceError;

pub mod fetch;
pub mod merge;
pub mod parsing;
pub mod push;

#[cfg(test)]
mod tests;

pub use crate::references::comparison::MergePreview;
pub use fetch::{auto_fetch_targets, fetch, fetch_pull_target};
pub use merge::{merge, perform_merge, preview_merge, pull, rebase, sync, update_branch};
pub use parsing::{
    parse_fetch, parse_fetch_line, parse_push, parse_skipped_remotes, remote_address_host,
};
pub use push::{
    REFLOG_CANDIDATE_LIMIT, force_push_preview, push, push_branches_and_tags, push_revision,
};

/// 同步的三个步骤，按 Fetch → Pull → Push 的顺序执行。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SyncStep {
    /// 获取所选远端。
    Fetch,

    /// 把所选远端分支并入当前分支。
    Pull,

    /// 把当前分支推回同一个远端分支。
    Push,
}

/// 合并对话框的显式选项，不依赖用户的 `merge.ff` 等全局默认。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeOptions {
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

impl Default for MergeOptions {
    /// 默认允许快进，普通合并自动提交。
    fn default() -> Self {
        Self {
            squash: false,
            always_create_commit: false,
            commit: true,
            verify_signatures: false,
            skip_hooks: false,
        }
    }
}

/// 合并的结果：Git 完成了合并，或停在待解决的冲突上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MergeOutcome {
    /// 合并完成；不提交的合并与压缩合并停在提交之前，同样算完成。
    Merged,

    /// 合并停在待解决的冲突上，由工作区里的横幅接着收尾。
    Conflicts,
}

/// 推送时对子模块的处理，对应 `push --recurse-submodules` 的两种取值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmodulePushMode {
    /// 先推送子模块里远端还没有的提交。
    OnDemand,

    /// 推送前确认子模块引用的提交都已在远端，否则拒绝推送。
    Check,
}

impl SubmodulePushMode {
    /// 返回传给 Git `--recurse-submodules=` 参数的字符串值。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OnDemand => "on-demand",
            Self::Check => "check",
        }
    }
}

/// 推送对话框的附带选项；默认不推标签、不处理子模块、照常运行钩子。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PushOptions {
    /// 在本次 refspec 之外推送全部标签。
    pub all_tags: bool,

    /// 递归处理子模块的方式；`None` 表示不处理子模块。
    pub submodules: Option<SubmodulePushMode>,

    /// 用户明确要求跳过 `pre-push` 钩子。
    pub skip_hooks: bool,
}

/// 同步对话框的选项：拉取部分的合并方式与签名校验，推送部分的标签、子模块与钩子。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncOptions {
    /// 以变基代替合并并入远端分支。
    pub rebase: bool,

    /// 要求取回的提交有可信签名。
    pub verify_signatures: bool,

    /// 推送的附带选项；其中的跳过钩子同样作用于拉取。
    pub push: PushOptions,
}

/// 远端分支当前版本与改写历史前最后一次见到的版本的关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForcePushStatus {
    /// 远端分支只落后于本地分支，推送是快进，不会覆盖任何提交。
    FastForward,

    /// 远端分支正是本地分支改写历史前的版本，可以放心覆盖。
    MatchesLastKnown,

    /// 两侧是同一个版本，不需要推送。
    SameRevision,

    /// 远端分支既不是改写前的版本，也没有本地从未见过的提交，覆盖前需要核对。
    DiffersFromLastKnown,

    /// 远端分支有本地从未见过的提交，个数为关联值。
    NewerOnRemote(i64),
}

/// 安全强推前的核对结果：会推上去与会被覆盖的提交数，以及远端分支相对改写前版本的状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForcePushPreview {
    /// 本地分支的提交。
    pub source: String,

    /// 远端跟踪分支的提交，也是强推租约的期望值。
    pub destination: String,

    /// 推送后远端分支新增的提交数。
    pub introduced: i64,

    /// 推送后远端分支上被覆盖的提交数。
    pub overwritten: i64,

    /// 远端分支相对改写前版本的状态。
    pub status: ForcePushStatus,
}

/// Fetch / Push porcelain 的引用更新结果，原始输出仍留在命令结果中。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteReferenceUpdate {
    /// Git 协议中的状态标志。
    pub flag: char,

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

impl RemoteReferenceUpdate {
    /// 根据推送状态标志返回推送结果分类；删除或被拒等标志返回 `None`。
    pub fn push_result(&self) -> Option<PushResult> {
        let mut buffer = [0u8; 4];
        let flag = self.flag.encode_utf8(&mut buffer);
        PushResult::from_flag(flag)
    }

    /// 转为写入 `PushLog` 的条目记录。
    pub fn to_push_log_entry(&self, remote: &str) -> PushLogEntry {
        PushLogEntry {
            remote: remote.to_owned(),
            flag: self.flag.to_string(),
            reference: self.reference.clone(),
            old_object: self.old_object.clone(),
            new_object: self.new_object.clone(),
            source: self.source.clone(),
            summary: self.summary.clone(),
        }
    }
}

/// 同步操作统一错误类型，涵盖条件检查、解析、引用、Git 与 SSH 传输错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// 合并、变基、拉取与同步必须从干净工作区开始；`rebase` 指示是否由变基类操作触发。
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
    MalformedOutput(String),

    /// 引用校验、快照或检出等引用层特定错误。
    Reference(ReferenceError),

    /// Git 命令执行失败。
    Git(GitError),

    /// 远端 SSH 连接或传输失败。
    Ssh(SshError),

    /// 操作被协作取消。
    Cancelled,

    /// 内部或工作区基础设施失败。
    Internal(String),
}

impl SyncError {
    /// 判断错误是否源自协作取消。
    pub fn is_cancelled(&self) -> bool {
        match self {
            Self::Cancelled => true,
            Self::Git(error) => error.is_cancelled(),
            Self::Reference(ReferenceError::Git(error)) => error.is_cancelled(),
            _ => false,
        }
    }
}

impl fmt::Display for SyncError {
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

            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output ({context})")
            }

            Self::Reference(error) => error.fmt(formatter),

            Self::Git(error) => error.fmt(formatter),

            Self::Ssh(error) => error.fmt(formatter),

            Self::Cancelled => formatter.write_str("sync cancelled"),

            Self::Internal(message) => write!(formatter, "internal error: {message}"),
        }
    }
}

impl std::error::Error for SyncError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Reference(error) => Some(error),
            Self::Git(error) => Some(error),
            Self::Ssh(error) => Some(error),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for SyncError {
    fn from(error: GitExecutionError) -> Self {
        match error {
            GitExecutionError::Git(git_error) => Self::Git(git_error),
            GitExecutionError::Ssh(ssh_error) => Self::Ssh(ssh_error),
        }
    }
}

impl From<GitError> for SyncError {
    fn from(error: GitError) -> Self {
        Self::Git(error)
    }
}

impl From<SshError> for SyncError {
    fn from(error: SshError) -> Self {
        Self::Ssh(error)
    }
}

impl From<ReferenceError> for SyncError {
    fn from(error: ReferenceError) -> Self {
        match error {
            ReferenceError::Git(git_error) => Self::Git(git_error),
            ReferenceError::Ssh(ssh_error) => Self::Ssh(ssh_error),
            ReferenceError::InvalidQuery => Self::InvalidQuery,
            ReferenceError::MalformedOutput(context) => Self::MalformedOutput(context),
            other => Self::Reference(other),
        }
    }
}

impl From<WorkingCopyServiceError> for SyncError {
    fn from(error: WorkingCopyServiceError) -> Self {
        match error {
            WorkingCopyServiceError::Execution(exec_error) => exec_error.into(),
            WorkingCopyServiceError::MalformedOutput(context) => Self::MalformedOutput(context),
            WorkingCopyServiceError::InvalidQuery => Self::InvalidQuery,
            WorkingCopyServiceError::Internal(message) => Self::Internal(message),
            other => Self::Internal(other.to_string()),
        }
    }
}

/// 同步事件接收端接口，保证远端通知、步骤切换与命令输出处于同一调用流顺序中。
pub trait SyncEventSink: Send + Sync {
    /// 在开始获取某个远端之前同步通知远端名称。
    fn on_remote(&self, _name: &str) {}

    /// 接收 Git 命令的标准输出与标准错误流式分片。
    fn on_output(&self, _event: GitOutputEvent) {}

    /// 在同步操作切换到某个步骤前异步通知步骤名。
    fn on_step(&self, _step: SyncStep) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

/// 将 `Arc<dyn SyncEventSink>` 适配为 `Arc<dyn GitOperationSink>`，转发输出分片事件。
pub struct OutputSinkAdapter {
    /// 下游同步事件接收端。
    sink: Arc<dyn SyncEventSink>,
}

impl OutputSinkAdapter {
    /// 构造适配给定 `SyncEventSink` 的实例。
    pub fn new(sink: Arc<dyn SyncEventSink>) -> Self {
        Self { sink }
    }

    /// 将可选同步事件接收端包装为可供 `GitRunner::execute` 使用的操作接收端。
    pub fn adapt(sink: Option<&Arc<dyn SyncEventSink>>) -> Option<Arc<dyn GitOperationSink>> {
        sink.map(|inner| Arc::new(Self::new(Arc::clone(inner))) as Arc<dyn GitOperationSink>)
    }
}

impl GitOperationSink for OutputSinkAdapter {
    fn on_event(&self, event: GitOperationEvent) {
        if let GitOperationEvent::Output(output) = event {
            self.sink.on_output(output);
        }
    }
}

/// 将静态字符串切片转为 `Vec<String>` 命令参数列表。
pub(super) fn args<const N: usize>(values: [&str; N]) -> Vec<String> {
    values.into_iter().map(str::to_owned).collect()
}
