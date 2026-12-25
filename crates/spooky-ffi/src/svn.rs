//! `git-svn` 同步、URL 规范化、配置解析与发布事务的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use spooky_core::git::GitRunner;
use spooky_core::process::OutputMode;
use spooky_core::svn::{self, SvnFailure, SvnMapping, SvnPublishPlan, SvnPublishResult, SvnRemote};

use crate::git::{FfiGitCommandResult, FfiGitOperationSink, FfiGitRunner, wrap_operation_sink};
use crate::process::FfiOutputMode;
use crate::runtime::FfiCancelToken;

/// SVN 操作失败的可本地化 FFI 原因；原始输出由核心执行层剥离以防凭据泄露。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Error)]
pub enum FfiSvnFailure {
    /// 所选 Git 没有 `git-svn` 或其运行依赖。
    Unavailable,

    /// 缓存认证不可用、被拒绝，或账户没有访问权限。
    Authentication,

    /// SVN 服务器证书未通过校验。
    Certificate,

    /// URL、分支或跟踪引用无法确定，或确认后发生变化。
    Target,

    /// 克隆目标目录已经有内容。
    Destination,

    /// 工作区有改动或正在进行其它 Git 操作。
    Dirty,

    /// 待发布提交含合并或空提交，无法逐笔核对。
    History,

    /// 当前分支没有待发布的提交。
    Empty,

    /// SVN 跟踪引用已有更新，需要先更新当前分支。
    Behind,

    /// 上一次发布仍须核对。
    Pending,

    /// Git 或 SVN 命令失败。
    Command,

    /// 操作因协作取消而中止。
    Cancelled,
}

impl fmt::Display for FfiSvnFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Unavailable => "git-svn is unavailable",
            Self::Authentication => "SVN authentication failed",
            Self::Certificate => "SVN server certificate verification failed",
            Self::Target => "invalid or changed SVN target",
            Self::Destination => "destination directory is not empty",
            Self::Dirty => "working tree has uncommitted changes or an active operation",
            Self::History => "publish history contains merge or empty commits",
            Self::Empty => "no commits to publish",
            Self::Behind => "SVN tracking reference is ahead of local branch",
            Self::Pending => "pending SVN publish requires verification",
            Self::Command => "Git or SVN command failed",
            Self::Cancelled => "SVN operation was cancelled",
        };

        formatter.write_str(message)
    }
}

impl std::error::Error for FfiSvnFailure {}

impl From<SvnFailure> for FfiSvnFailure {
    fn from(failure: SvnFailure) -> Self {
        match failure {
            SvnFailure::Unavailable => Self::Unavailable,
            SvnFailure::Authentication => Self::Authentication,
            SvnFailure::Certificate => Self::Certificate,
            SvnFailure::Target => Self::Target,
            SvnFailure::Destination => Self::Destination,
            SvnFailure::Dirty => Self::Dirty,
            SvnFailure::History => Self::History,
            SvnFailure::Empty => Self::Empty,
            SvnFailure::Behind => Self::Behind,
            SvnFailure::Pending => Self::Pending,
            SvnFailure::Command => Self::Command,
            SvnFailure::Cancelled => Self::Cancelled,
        }
    }
}

/// SVN 目录到 Git 引用的映射 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiSvnMapping {
    /// SVN URL 下的相对路径或模式。
    pub path: String,

    /// 完整 Git 引用或模式。
    pub reference: String,
}

impl From<SvnMapping> for FfiSvnMapping {
    fn from(mapping: SvnMapping) -> Self {
        Self {
            path: mapping.path,
            reference: mapping.reference,
        }
    }
}

impl From<FfiSvnMapping> for SvnMapping {
    fn from(mapping: FfiSvnMapping) -> Self {
        Self {
            path: mapping.path,
            reference: mapping.reference,
        }
    }
}

/// 仓库配置中 SVN 远端及其引用映射的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSvnRemote {
    /// `svn-remote` 小节名称，与 Git 远端名称属于不同配置。
    pub id: String,

    /// 用于展示的 SVN 根 URL，已经去除认证信息。
    pub url: String,

    /// 主线、分支与标签的路径映射。
    pub mappings: Vec<FfiSvnMapping>,

    /// 已由 `git-svn` 建立修订映射的本地引用。
    pub tracked_references: Vec<String>,
}

impl From<SvnRemote> for FfiSvnRemote {
    fn from(remote: SvnRemote) -> Self {
        Self {
            id: remote.id,
            url: remote.url,
            mappings: remote.mappings.into_iter().map(Into::into).collect(),
            tracked_references: remote.tracked_references,
        }
    }
}

impl From<FfiSvnRemote> for SvnRemote {
    fn from(remote: FfiSvnRemote) -> Self {
        Self {
            id: remote.id,
            url: remote.url,
            mappings: remote.mappings.into_iter().map(Into::into).collect(),
            tracked_references: remote.tracked_references,
        }
    }
}

/// SVN 发布确认快照与范围的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSvnPublishPlan {
    /// 实际发布的 SVN URL，已经去除用户名。
    pub url: String,

    /// `git-svn` 配置的远端名称。
    pub remote: String,

    /// 发布前选中远端的根地址。
    pub remote_url: String,

    /// 当前分支的完整引用。
    pub branch: String,

    /// 对应的 SVN 跟踪引用。
    pub reference: String,

    /// 发布路径使用的配置映射。
    pub mappings: Vec<FfiSvnMapping>,

    /// 本地待发布范围的 SVN 起点。
    pub base: String,

    /// 按发布顺序排列的本地提交。
    pub commits: Vec<String>,
}

impl From<SvnPublishPlan> for FfiSvnPublishPlan {
    fn from(plan: SvnPublishPlan) -> Self {
        Self {
            url: plan.url,
            remote: plan.remote,
            remote_url: plan.remote_url,
            branch: plan.branch,
            reference: plan.reference,
            mappings: plan.mappings.into_iter().map(Into::into).collect(),
            base: plan.base,
            commits: plan.commits,
        }
    }
}

impl From<FfiSvnPublishPlan> for SvnPublishPlan {
    fn from(plan: FfiSvnPublishPlan) -> Self {
        Self {
            url: plan.url,
            remote: plan.remote,
            remote_url: plan.remote_url,
            branch: plan.branch,
            reference: plan.reference,
            mappings: plan.mappings.into_iter().map(Into::into).collect(),
            base: plan.base,
            commits: plan.commits,
        }
    }
}

/// SVN 发布后从跟踪历史中回读核对结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSvnPublishResult {
    /// 与本次发布内容一致、由 SVN 回读确认的修订号。
    pub revisions: Vec<i64>,

    /// 核实仍待发布的提交数；无法确认时为 `None`。
    pub remaining: Option<u64>,
}

impl From<SvnPublishResult> for FfiSvnPublishResult {
    fn from(result: SvnPublishResult) -> Self {
        Self {
            revisions: result.revisions,
            remaining: result
                .remaining
                .map(|count| u64::try_from(count).unwrap_or(u64::MAX)),
        }
    }
}

/// 宿主侧接收 SVN 发布回读核对结果的回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiSvnVerificationSink: Send + Sync {
    /// 发布结束、失败或被取消后回读 SVN 时触发一次核对结果通知。
    fn on_verification(&self, result: FfiSvnPublishResult);
}

/// 校验并规范化 SVN 地址：非展示模式拒绝携带密码，展示模式剥离用户信息，并保留路径百分号编码。
#[uniffi::export]
pub fn svn_normalize_url(value: String, for_display: bool) -> Option<String> {
    svn::normalize_url(&value, for_display)
}

/// 探测所选 Git 是否具备 `git-svn` 及运行依赖。
#[uniffi::export]
pub async fn svn_require_available(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSvnFailure> {
    let cancel = cancel_token.inner();

    run_svn_task(runner.inner().clone(), move |core| async move {
        svn::require_available(&core, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 执行 `git svn` 子命令，仅返回结构化结果或脱敏后的失败分类。
#[uniffi::export]
pub async fn svn_run(
    runner: Arc<FfiGitRunner>,
    arguments: Vec<String>,
    output_mode: FfiOutputMode,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiGitCommandResult, FfiSvnFailure> {
    let core_mode: OutputMode = output_mode.into();
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_svn_task(runner.inner().clone(), move |core| async move {
        svn::run(&core, &arguments, core_mode, core_sink, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 从本地仓库配置读取 SVN 远端及其主线、分支、标签映射。
#[uniffi::export]
pub async fn svn_remotes(
    runner: Arc<FfiGitRunner>,
    including_tracked_references: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiSvnRemote>, FfiSvnFailure> {
    let cancel = cancel_token.inner();

    run_svn_task(runner.inner().clone(), move |core| async move {
        let remotes = svn::remotes(&core, including_tracked_references, cancel).await?;
        Ok(remotes.into_iter().map(Into::into).collect())
    })
    .await
}

/// 更新所选 SVN 远端的跟踪引用。
#[uniffi::export]
pub async fn svn_fetch(
    runner: Arc<FfiGitRunner>,
    remote: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSvnFailure> {
    let cancel = cancel_token.inner();

    run_svn_task(runner.inner().clone(), move |core| async move {
        svn::fetch(&core, &remote, cancel).await.map_err(Into::into)
    })
    .await
}

/// 在写事务内从 SVN 变基更新当前分支。
#[uniffi::export]
pub async fn svn_update(
    runner: Arc<FfiGitRunner>,
    remote: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSvnFailure> {
    let cancel = cancel_token.inner();

    run_svn_task(runner.inner().clone(), move |core| async move {
        svn::update(&core, &remote, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 有待核对的发布时返回其远端名，供重开窗口后恢复核对入口。
#[uniffi::export]
pub async fn svn_pending_remote(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiSvnFailure> {
    let cancel = cancel_token.inner();

    run_svn_task(runner.inner().clone(), move |core| async move {
        svn::pending_remote(&core, cancel).await.map_err(Into::into)
    })
    .await
}

/// 生成 SVN 发布确认所用的实际目标及按顺序排列的待发布提交。
#[uniffi::export]
pub async fn svn_plan_publish(
    runner: Arc<FfiGitRunner>,
    remote: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiSvnPublishPlan, FfiSvnFailure> {
    let cancel = cancel_token.inner();

    run_svn_task(runner.inner().clone(), move |core| async move {
        svn::plan_publish(&core, &remote, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 再次核对确认范围并在写入前登记计划，结束后无论成败或取消都回读核对 SVN 并将结果交给 `sink`。
#[uniffi::export]
pub async fn svn_publish(
    runner: Arc<FfiGitRunner>,
    confirmed: FfiSvnPublishPlan,
    sink: Box<dyn FfiSvnVerificationSink>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSvnFailure> {
    let core_plan: SvnPublishPlan = confirmed.into();
    let cancel = cancel_token.inner();

    run_svn_task(runner.inner().clone(), move |core| async move {
        let on_verification = move |result: SvnPublishResult| {
            sink.on_verification(result.into());
        };

        svn::publish(&core, &core_plan, on_verification, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 重试回读上一次发布并核对本地剩余提交；未核实前保留待核对引用。
#[uniffi::export]
pub async fn svn_verify_publish(
    runner: Arc<FfiGitRunner>,
    remote: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiSvnPublishResult, FfiSvnFailure> {
    let cancel = cancel_token.inner();

    run_svn_task(runner.inner().clone(), move |core| async move {
        svn::verify_publish(&core, &remote, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度 SVN 操作，并统一映射任务调度异常。
async fn run_svn_task<T, F, Fut>(runner: GitRunner, action: F) -> Result<T, FfiSvnFailure>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiSvnFailure>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or(Err(FfiSvnFailure::Command))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_parsers_and_conversions_preserve_all_fields() {
        assert_eq!(
            svn_normalize_url(
                "https://alice@svn.example.com/repos/proj/trunk/".to_owned(),
                true
            ),
            Some("https://svn.example.com/repos/proj/trunk".to_owned())
        );

        assert_eq!(
            svn_normalize_url(
                "https://alice:secret@svn.example.com/repos/proj".to_owned(),
                false
            ),
            None
        );

        let oid = "0123456789abcdef0123456789abcdef01234567";

        let ffi_plan = FfiSvnPublishPlan {
            url: "https://svn.example.com/repo/trunk".to_owned(),
            remote: "svn".to_owned(),
            remote_url: "https://svn.example.com/repo".to_owned(),
            branch: "refs/heads/main".to_owned(),
            reference: "refs/remotes/git-svn".to_owned(),
            mappings: vec![FfiSvnMapping {
                path: "trunk".to_owned(),
                reference: "refs/remotes/git-svn".to_owned(),
            }],
            base: oid.to_owned(),
            commits: vec![oid.to_owned()],
        };
        assert_eq!(
            FfiSvnPublishPlan::from(SvnPublishPlan::from(ffi_plan.clone())),
            ffi_plan
        );

        let ffi_result = FfiSvnPublishResult::from(SvnPublishResult {
            revisions: vec![42],
            remaining: Some(0),
        });
        assert_eq!(ffi_result.revisions, vec![42]);
        assert_eq!(ffi_result.remaining, Some(0));

        assert_eq!(
            FfiSvnFailure::from(SvnFailure::Cancelled),
            FfiSvnFailure::Cancelled
        );
    }
}
