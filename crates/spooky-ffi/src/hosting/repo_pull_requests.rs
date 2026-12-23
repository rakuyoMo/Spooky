//! 请求在仓库所在机器上的 Git 操作（取回源分支提交、比较基准与检出本地分支）的 UniFFI 导出。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use spooky_core::git::{GitErrorKind, GitRunner};
use spooky_core::hosting::{self, PullRequestRepositoryError};

use crate::git::{
    FfiGitCommandResult, FfiGitExecutionError, FfiGitOperationSink, FfiGitRunner,
    wrap_operation_sink,
};
use crate::references::{FfiReferenceError, FfiReferenceMergePreview};
use crate::runtime::FfiCancelToken;

use super::FfiHostingService;

/// 仓库内 Pull Request / Merge Request Git 操作的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiPullRequestRepositoryError {
    /// 同名本地分支已存在，但指向了其他提交。
    BranchMismatch {
        /// 发生冲突的本地分支名称。
        name: String,
    },

    /// 托管服务已不再保留请求的源分支引用。
    HeadUnavailable {
        /// 缺失的远端引用名称。
        reference: String,
    },

    /// 分支名或引用操作错误。
    Reference {
        /// 底层引用操作错误。
        error: FfiReferenceError,
    },

    /// 底层 Git 或 SSH 执行错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },
}

impl fmt::Display for FfiPullRequestRepositoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BranchMismatch { name } => {
                write!(
                    formatter,
                    "local branch already points to another commit: {name}"
                )
            }

            Self::HeadUnavailable { reference } => {
                write!(formatter, "pull request head ref unavailable: {reference}")
            }

            Self::Reference { error } => error.fmt(formatter),
            Self::Execution { error } => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FfiPullRequestRepositoryError {}

impl From<PullRequestRepositoryError> for FfiPullRequestRepositoryError {
    fn from(error: PullRequestRepositoryError) -> Self {
        match error {
            PullRequestRepositoryError::BranchMismatch(name) => Self::BranchMismatch { name },
            PullRequestRepositoryError::HeadUnavailable(reference) => {
                Self::HeadUnavailable { reference }
            }
            PullRequestRepositoryError::Reference(error) => Self::Reference {
                error: error.into(),
            },
            PullRequestRepositoryError::Execution(error) => Self::Execution {
                error: error.into(),
            },
        }
    }
}

/// 判断仓库中是否已经存在指定的提交对象。
#[uniffi::export]
pub async fn ffi_pr_has_commit(
    runner: Arc<FfiGitRunner>,
    sha: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<bool, FfiPullRequestRepositoryError> {
    let cancel = cancel_token.inner();

    run_pr_repo_task(runner.inner().clone(), move |core| async move {
        hosting::has_commit(&core, &sha, cancel).await
    })
    .await
}

/// 计算请求的比较基准提交；提交缺失时返回 `None`。
#[uniffi::export]
pub async fn ffi_pr_comparison_base(
    runner: Arc<FfiGitRunner>,
    merge_base: Option<String>,
    target_branch: String,
    target_sha: String,
    source_sha: String,
    remote: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiPullRequestRepositoryError> {
    let cancel = cancel_token.inner();

    run_pr_repo_task(runner.inner().clone(), move |core| async move {
        hosting::comparison_base(
            &core,
            merge_base.as_deref(),
            &target_branch,
            &target_sha,
            &source_sha,
            remote.as_deref(),
            cancel,
        )
        .await
    })
    .await
}

/// 从远端取回请求的源分支提交写入 `FETCH_HEAD`；引用不存在时返回 `HeadUnavailable`。
#[uniffi::export]
pub async fn ffi_pr_fetch_head(
    runner: Arc<FfiGitRunner>,
    service: FfiHostingService,
    number: i64,
    remote: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiPullRequestRepositoryError> {
    let cancel = cancel_token.inner();
    let core_sink = wrap_operation_sink(sink);

    run_pr_repo_task(runner.inner().clone(), move |core| async move {
        hosting::fetch_head(&core, service.into(), number, &remote, core_sink, cancel).await
    })
    .await
}

/// 在仓库写事务中检出请求对应的本地分支。
#[allow(clippy::too_many_arguments)]
#[uniffi::export]
pub async fn ffi_pr_checkout(
    runner: Arc<FfiGitRunner>,
    service: FfiHostingService,
    number: i64,
    source_branch: String,
    source_sha: String,
    is_from_fork: bool,
    remote: String,
    local_name: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiPullRequestRepositoryError> {
    let cancel = cancel_token.inner();
    let core_sink = wrap_operation_sink(sink);

    run_pr_repo_task(runner.inner().clone(), move |core| async move {
        hosting::checkout(
            &core,
            service.into(),
            number,
            &source_branch,
            &source_sha,
            is_from_fork,
            &remote,
            &local_name,
            core_sink,
            cancel,
        )
        .await
    })
    .await
}

/// 预览把 `head` 并入 `base` 时的合并与冲突情况，不改动工作树。
#[uniffi::export]
pub async fn ffi_pr_preview_merge(
    runner: Arc<FfiGitRunner>,
    base: String,
    head: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiReferenceMergePreview, FfiPullRequestRepositoryError> {
    let cancel = cancel_token.inner();

    run_pr_repo_task(runner.inner().clone(), move |core| async move {
        hosting::preview_merge(&core, &base, &head, cancel)
            .await
            .map(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度请求仓库操作并统一映射调度异常。
async fn run_pr_repo_task<T, F, Fut>(
    runner: GitRunner,
    action: F,
) -> Result<T, FfiPullRequestRepositoryError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, PullRequestRepositoryError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await.map_err(Into::into) })
        .await
        .unwrap_or_else(|error| {
            Err(FfiPullRequestRepositoryError::Execution {
                error: FfiGitExecutionError::Git {
                    result: FfiGitCommandResult {
                        arguments: Vec::new(),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                        termination: None,
                        is_cancelled: false,
                    },
                    kind: GitErrorKind::ProcessIoFailed.into(),
                    diagnostic: Some(format!("pull request repository task failed: {error}")),
                },
            })
        })
}

#[cfg(test)]
mod tests {
    use spooky_core::git::{GitCommandResult, GitError, GitExecutionError};
    use spooky_core::references::ReferenceError;

    use super::*;

    #[test]
    fn repository_error_conversions_preserve_variants_and_messages() {
        let mismatch = PullRequestRepositoryError::BranchMismatch("feat".to_owned());
        let ffi_mismatch = FfiPullRequestRepositoryError::from(mismatch.clone());
        assert_eq!(
            ffi_mismatch,
            FfiPullRequestRepositoryError::BranchMismatch {
                name: "feat".to_owned(),
            }
        );
        assert_eq!(ffi_mismatch.to_string(), mismatch.to_string());

        let unavailable =
            PullRequestRepositoryError::HeadUnavailable("refs/pull/42/head".to_owned());
        let ffi_unavailable = FfiPullRequestRepositoryError::from(unavailable.clone());
        assert_eq!(
            ffi_unavailable,
            FfiPullRequestRepositoryError::HeadUnavailable {
                reference: "refs/pull/42/head".to_owned(),
            }
        );
        assert_eq!(ffi_unavailable.to_string(), unavailable.to_string());

        let ref_err = PullRequestRepositoryError::Reference(ReferenceError::InvalidQuery);
        let ffi_ref_err = FfiPullRequestRepositoryError::from(ref_err);
        assert_eq!(
            ffi_ref_err,
            FfiPullRequestRepositoryError::Reference {
                error: FfiReferenceError::InvalidQuery,
            }
        );

        let git_err = GitExecutionError::Git(GitError {
            result: GitCommandResult::new(vec!["fetch".to_owned()], vec![], vec![], None, false),
            kind: GitErrorKind::CommandFailed,
            diagnostic: Some("fetch failed".to_owned()),
        });
        let exec_err = PullRequestRepositoryError::Execution(git_err.clone());
        let ffi_exec_err = FfiPullRequestRepositoryError::from(exec_err.clone());
        assert_eq!(ffi_exec_err.to_string(), exec_err.to_string());
    }
}
