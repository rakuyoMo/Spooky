//! 请求在仓库所在机器上的 Git 操作：取回源分支提交、计算比较基准与检出本地分支。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::sync::Arc;

use crate::git::{
    GitExecutionError, GitExecutionOptions, GitOperationSink, GitRunner, is_valid_object_id,
};
use crate::references::ReferenceError;
use crate::references::comparison::{MergePreview, merge_preview};
use crate::references::names::validate_branch;
use crate::runtime::CancelToken;

use super::types::HostingService;

/// 仓库内 Pull Request / Merge Request Git 操作的错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullRequestRepositoryError {
    /// 同名本地分支已存在，但指向了其他提交。
    BranchMismatch(String),

    /// 托管服务已不再保留请求的源分支引用。
    HeadUnavailable(String),

    /// 分支名或引用操作错误。
    Reference(ReferenceError),

    /// 底层 Git 或 SSH 执行错误。
    Execution(GitExecutionError),
}

impl fmt::Display for PullRequestRepositoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BranchMismatch(name) => {
                write!(
                    formatter,
                    "local branch already points to another commit: {name}"
                )
            }

            Self::HeadUnavailable(reference) => {
                write!(formatter, "pull request head ref unavailable: {reference}")
            }

            Self::Reference(error) => error.fmt(formatter),
            Self::Execution(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for PullRequestRepositoryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Reference(error) => Some(error),
            Self::Execution(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ReferenceError> for PullRequestRepositoryError {
    fn from(error: ReferenceError) -> Self {
        Self::Reference(error)
    }
}

impl From<GitExecutionError> for PullRequestRepositoryError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

/// 托管服务在目标项目里为请求保留的源分支引用：GitHub 为 `refs/pull/<n>/head`，GitLab 为 `refs/merge-requests/<n>/head`。
pub fn head_reference(service: HostingService, number: i64) -> String {
    match service {
        HostingService::GitHub => format!("refs/pull/{number}/head"),
        HostingService::GitLab => format!("refs/merge-requests/{number}/head"),
    }
}

/// 判断仓库中是否已经存在指定的提交对象。
pub async fn has_commit(
    runner: &GitRunner,
    sha: &str,
    cancel: CancelToken,
) -> Result<bool, PullRequestRepositoryError> {
    if !is_valid_object_id(sha) {
        return Ok(false);
    }

    let args = vec![
        "rev-parse".to_owned(),
        "--verify".to_owned(),
        "--quiet".to_owned(),
        "--end-of-options".to_owned(),
        format!("{sha}^{{commit}}"),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner.execute(&args, None, &options, None, cancel).await?;
    Ok(result.exit_code() == Some(0))
}

/// 计算请求的比较基准提交：优先采纳托管服务提供的 `merge_base`，否则在本地计算 `merge-base`；提交缺失时返回 `Ok(None)`。
pub async fn comparison_base(
    runner: &GitRunner,
    merge_base: Option<&str>,
    target_branch: &str,
    target_sha: &str,
    source_sha: &str,
    remote: Option<&str>,
    cancel: CancelToken,
) -> Result<Option<String>, PullRequestRepositoryError> {
    if let Some(base) = merge_base
        && has_commit(runner, base, cancel.clone()).await?
    {
        return Ok(Some(base.to_owned()));
    }

    let mut target = target_sha.to_owned();

    // GitLab 10.8 以前没有 `diff_refs`，请求里不带目标分支提交时回退到远端跟踪分支。
    if target.is_empty()
        && let Some(remote_name) = remote
    {
        let remote_ref = format!("refs/remotes/{remote_name}/{target_branch}");
        target = commit_of(runner, &remote_ref, cancel.clone())
            .await?
            .unwrap_or_default();
    }

    if !has_commit(runner, &target, cancel.clone()).await?
        || !has_commit(runner, source_sha, cancel.clone()).await?
    {
        return Ok(None);
    }

    let args = vec!["merge-base".to_owned(), target, source_sha.to_owned()];
    let output = runner.run(&args, None, cancel).await?;
    let text = String::from_utf8_lossy(&output);
    let base = text.trim_matches(['\r', '\n']);

    Ok(is_valid_object_id(base).then(|| base.to_owned()))
}

/// 从远端取回请求的源分支提交写入 `FETCH_HEAD`；若远端已删除该引用则返回 `HeadUnavailable`。
pub async fn fetch_head(
    runner: &GitRunner,
    service: HostingService,
    number: i64,
    remote: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), PullRequestRepositoryError> {
    let reference = head_reference(service, number);
    let args = vec![
        "fetch".to_owned(),
        "--progress".to_owned(),
        "--no-recurse-submodules".to_owned(),
        "--no-auto-maintenance".to_owned(),
        "--".to_owned(),
        remote.to_owned(),
        reference.clone(),
    ];

    match runner
        .execute(
            &args,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel.clone(),
        )
        .await
    {
        Ok(_) => Ok(()),

        Err(GitExecutionError::Git(err)) if !err.is_cancelled() => {
            if is_missing(runner, &reference, remote, cancel).await {
                Err(PullRequestRepositoryError::HeadUnavailable(reference))
            } else {
                Err(PullRequestRepositoryError::Execution(
                    GitExecutionError::Git(err),
                ))
            }
        }

        Err(other) => Err(PullRequestRepositoryError::Execution(other)),
    }
}

/// 在仓库写事务中检出请求对应的本地分支：先校验分支名并取回源分支提交，若同仓库跟踪分支一致则建立直连跟踪。
#[allow(clippy::too_many_arguments)]
pub async fn checkout(
    runner: &GitRunner,
    service: HostingService,
    number: i64,
    source_branch: &str,
    source_sha: &str,
    is_from_fork: bool,
    remote: &str,
    local_name: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), PullRequestRepositoryError> {
    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let tx_runner = tx.runner();

    validate_branch(tx_runner, local_name, cancel.clone()).await?;

    match fetch_head(
        tx_runner,
        service,
        number,
        remote,
        sink.clone(),
        cancel.clone(),
    )
    .await
    {
        Ok(()) => {}

        // 引用已被托管服务删除时，只要仓库里已有所指提交仍可继续检出。
        Err(err @ PullRequestRepositoryError::HeadUnavailable(_)) => {
            if !has_commit(tx_runner, source_sha, cancel.clone()).await? {
                return Err(err);
            }
        }

        Err(err) => return Err(err),
    }

    let local_ref = format!("refs/heads/{local_name}");

    if let Some(existing) = commit_of(tx_runner, &local_ref, cancel.clone()).await? {
        if existing != source_sha {
            return Err(PullRequestRepositoryError::BranchMismatch(
                local_name.to_owned(),
            ));
        }

        let switch_args = vec![
            "switch".to_owned(),
            "--no-guess".to_owned(),
            "--".to_owned(),
            local_name.to_owned(),
        ];
        tx_runner
            .execute(
                &switch_args,
                None,
                &GitExecutionOptions::default(),
                sink,
                cancel,
            )
            .await?;

        return Ok(());
    }

    let tracking = format!("refs/remotes/{remote}/{source_branch}");

    let tracks = if !is_from_fork {
        commit_of(tx_runner, &tracking, cancel.clone())
            .await?
            .as_deref()
            == Some(source_sha)
    } else {
        false
    };

    let mut switch_args = vec!["switch".to_owned(), "-c".to_owned(), local_name.to_owned()];

    if tracks {
        switch_args.push("--track=direct".to_owned());
        switch_args.push(tracking);
    } else {
        switch_args.push("--no-track".to_owned());
        switch_args.push(source_sha.to_owned());
    }

    tx_runner
        .execute(
            &switch_args,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    Ok(())
}

/// 使用 `git merge-tree` 预览将 `head` 并入 `base` 时的合并与冲突情况，不改动工作区。
pub async fn preview_merge(
    runner: &GitRunner,
    base: &str,
    head: &str,
    cancel: CancelToken,
) -> Result<MergePreview, PullRequestRepositoryError> {
    if base == head {
        return Ok(MergePreview::Unchanged);
    }

    let Some(base_sha) = commit_of(runner, base, cancel.clone()).await? else {
        return Ok(MergePreview::Unavailable(format!(
            "unresolved revision: {base}"
        )));
    };

    let Some(head_sha) = commit_of(runner, head, cancel.clone()).await? else {
        return Ok(MergePreview::Unavailable(format!(
            "unresolved revision: {head}"
        )));
    };

    if base_sha == head_sha {
        return Ok(MergePreview::Unchanged);
    }

    let ancestor_args = vec![
        "merge-base".to_owned(),
        "--is-ancestor".to_owned(),
        head_sha.clone(),
        base_sha.clone(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    match runner
        .execute(&ancestor_args, None, &options, None, cancel.clone())
        .await
    {
        Ok(res) if res.exit_code() == Some(0) => return Ok(MergePreview::Unchanged),
        Ok(_) => {}

        Err(GitExecutionError::Git(err)) if !err.is_cancelled() => {
            return Ok(MergePreview::Unavailable(
                String::from_utf8_lossy(&err.result.stderr).into_owned(),
            ));
        }

        Err(err) => return Err(err.into()),
    }

    merge_preview(runner, &head_sha, &base_sha, cancel)
        .await
        .map_err(Into::into)
}

/// 查询引用当前指向的提交哈希；引用不存在时返回 `Ok(None)`。
async fn commit_of(
    runner: &GitRunner,
    reference: &str,
    cancel: CancelToken,
) -> Result<Option<String>, PullRequestRepositoryError> {
    let args = vec![
        "rev-parse".to_owned(),
        "--verify".to_owned(),
        "--quiet".to_owned(),
        "--end-of-options".to_owned(),
        format!("{reference}^{{commit}}"),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner.execute(&args, None, &options, None, cancel).await?;
    let text = String::from_utf8_lossy(&result.stdout);
    let value = text.trim_matches(['\r', '\n']);

    Ok((result.exit_code() == Some(0) && is_valid_object_id(value)).then(|| value.to_owned()))
}

/// 非交互探测远端是否明确已不存在指定引用（`ls-remote --exit-code` 退出码为 2）。
async fn is_missing(
    runner: &GitRunner,
    reference: &str,
    remote: &str,
    cancel: CancelToken,
) -> bool {
    let args = vec![
        "ls-remote".to_owned(),
        "--exit-code".to_owned(),
        "--".to_owned(),
        remote.to_owned(),
        reference.to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 2],
        ..GitExecutionOptions::default()
    };

    let result = runner
        .allowing_interaction(false)
        .execute(&args, None, &options, None, cancel)
        .await;

    matches!(result, Ok(res) if res.exit_code() == Some(2))
}
