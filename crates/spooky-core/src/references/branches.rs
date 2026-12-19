//! 本地与远端分支的读写，组合操作共用仓库写事务。

use std::sync::Arc;

use crate::git::{
    GitErrorKind, GitExecutionError, GitExecutionOptions, GitOperationSink, GitRunner,
    is_valid_object_id,
};
use crate::runtime::CancelToken;

use super::comparison::divergence;
use super::metadata::{self, BranchFlag};
use super::names::{validate_branch, validate_remote};
use super::snapshot::is_newline;
use super::{ReferenceError, args, worktrees};

/// 操作接受的本地分支完整引用名前缀。
const LOCAL: &str = "refs/heads/";

/// 操作接受的远端跟踪分支完整引用名前缀。
const TRACKING: &str = "refs/remotes/";

/// 启动新建分支操作的参数。
pub struct BranchCreation<'a> {
    /// 新分支的短名。
    pub name: &'a str,

    /// 分支起点，可以是 Git 能解析的提交表达式。
    pub start: &'a str,

    /// 是否跟踪起点所指的分支。
    pub track: bool,

    /// 是否使用单条 switch 同时创建并检出。
    pub checkout: bool,

    /// 是否把新分支置顶。
    pub pinned: bool,

    /// 可选的父分支完整引用名。
    pub parent: Option<&'a str>,
}

/// 跟踪分支在远端的实际位置。
pub struct RemoteUpstream {
    /// Git 配置里的远端名。
    pub remote: String,

    /// 远端仓库里的完整分支引用名。
    pub branch: String,
}

/// 将表达式解析成一个提交标识。
pub async fn resolve(
    runner: &GitRunner,
    revision: &str,
    cancel: CancelToken,
) -> Result<String, ReferenceError> {
    let revision = format!("{revision}^{{commit}}");
    let output = runner
        .run(
            &args(["rev-parse", "--verify", "--end-of-options", &revision]),
            None,
            cancel,
        )
        .await?;
    let value = String::from_utf8_lossy(&output);
    let hash = value.trim_matches(is_newline);

    if !is_valid_object_id(hash) {
        return Err(ReferenceError::MalformedOutput("rev-parse".to_owned()));
    }

    Ok(hash.to_owned())
}

/// 新建分支及附加信息；要求同时检出时依赖 switch 的原子检查。
pub async fn create(
    runner: &GitRunner,
    request: BranchCreation<'_>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let runner = tx.runner();

    validate_branch(runner, request.name, cancel.clone()).await?;
    let revision = resolve(runner, request.start, cancel.clone()).await?;
    let target = if request.track {
        if !is_branch(request.start) {
            return Err(ReferenceError::InvalidQuery);
        }

        request.start
    } else {
        &revision
    };

    let mut command = if request.checkout {
        args(["switch", "-c", request.name])
    } else {
        args(["branch", request.name])
    };

    command.extend(args([
        if request.track {
            "--track=direct"
        } else {
            "--no-track"
        },
        target,
    ]));
    runner.run(&command, None, cancel.clone()).await?;

    // 分支创建成功后才设置附加信息，同时持有事务锁。
    let id = format!("{LOCAL}{}", request.name);

    if request.pinned {
        metadata::set_flag(
            runner,
            std::slice::from_ref(&id),
            BranchFlag::Pinned(true),
            cancel.clone(),
        )
        .await?;
    }

    if let Some(parent) = request.parent {
        metadata::set_parent(runner, &id, Some(parent), cancel).await?;
    }

    Ok(())
}

/// 只检出明确指定的本地分支，由 Git 做最终工作树占用校验。
pub async fn checkout(
    runner: &GitRunner,
    branch: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let name = local_name(branch)?;
    runner
        .run(&args(["switch", "--no-guess", "--", name]), None, cancel)
        .await?;
    Ok(())
}

/// 在一个事务内核对工作树占用、设置上游与检出分支。
pub async fn checkout_tracking(
    runner: &GitRunner,
    branch: &str,
    upstream: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let name = local_name(branch)?;
    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let runner = tx.runner();

    // 已在别的工作树检出的分支在写上游前拒绝；switch 仍执行 Git 的占用检查。
    if let Some(occupied) = worktrees::list(runner, cancel.clone())
        .await?
        .into_iter()
        .find(|worktree| !worktree.is_current && worktree.branch.as_deref() == Some(branch))
    {
        return Err(ReferenceError::CheckedOutInWorktree {
            name: name.to_owned(),
            path: occupied.path,
        });
    }

    set_upstream(runner, branch, upstream, cancel.clone()).await?;

    match checkout(runner, branch, cancel).await {
        Err(ReferenceError::Git(error)) if !error.is_cancelled() => {
            Err(ReferenceError::TrackingCheckoutFailed {
                name: name.to_owned(),
                upstream: upstream.to_owned(),
                error,
            })
        }

        outcome => outcome,
    }
}

/// 将本地或远端跟踪分支设为另一个本地分支的上游。
pub async fn set_upstream(
    runner: &GitRunner,
    branch: &str,
    upstream: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let name = local_name(branch)?;

    if branch == upstream || !is_branch(upstream) {
        return Err(ReferenceError::InvalidQuery);
    }

    runner
        .run(
            &args([
                "branch",
                &format!("--set-upstream-to={upstream}"),
                "--",
                name,
            ]),
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 清除指定本地分支的上游配置。
pub async fn unset_upstream(
    runner: &GitRunner,
    branch: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let name = local_name(branch)?;
    runner
        .run(
            &args(["branch", "--unset-upstream", "--", name]),
            None,
            cancel,
        )
        .await?;
    Ok(())
}

/// 快进到上游，Git 的 fetch 对引用应用自身的快进与占用保护。
pub async fn fast_forward(
    runner: &GitRunner,
    branch: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let name = local_name(branch)?;
    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let runner = tx.runner();

    // Git 上游表达式中的分支名使用短名。
    let tracking = format!("{name}@{{upstream}}");
    let upstream = runner
        .run(
            &args([
                "rev-parse",
                "--verify",
                "--symbolic-full-name",
                "--end-of-options",
                &tracking,
            ]),
            None,
            cancel.clone(),
        )
        .await?;
    let upstream = String::from_utf8_lossy(&upstream);
    let upstream = upstream.trim_matches(is_newline);

    let head = runner
        .execute(
            &args(["symbolic-ref", "--quiet", "HEAD"]),
            None,
            &GitExecutionOptions {
                accepted_exit_codes: vec![0, 1],
                ..GitExecutionOptions::default()
            },
            None,
            cancel.clone(),
        )
        .await?;

    if String::from_utf8_lossy(&head.stdout).trim_matches(is_newline) == branch {
        return Err(ReferenceError::CurrentBranch(name.to_owned()));
    }

    let local_hash = resolve(runner, branch, cancel.clone()).await?;
    let upstream_hash = resolve(runner, upstream, cancel.clone()).await?;
    let counts = divergence(runner, &local_hash, &upstream_hash, cancel.clone()).await?;

    if counts.ahead != 0 {
        return Err(ReferenceError::Diverged {
            branch: name.to_owned(),
            upstream: upstream.to_owned(),
        });
    }

    if counts.behind != 0 {
        runner
            .execute(
                &args([
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--no-recurse-submodules",
                    "--no-auto-maintenance",
                    "--",
                    ".",
                    &format!("{upstream}:{branch}"),
                ]),
                None,
                &GitExecutionOptions::default(),
                sink,
                cancel,
            )
            .await?;
    }

    Ok(())
}

/// 重命名本地分支，并迁移引用该分支的父分支关系。
pub async fn rename(
    runner: &GitRunner,
    branch: &str,
    name: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let old_name = local_name(branch)?;
    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let runner = tx.runner();

    validate_branch(runner, name, cancel.clone()).await?;
    let metadata = metadata::read(runner, cancel.clone()).await?;
    runner
        .run(
            &args(["branch", "-m", "--", old_name, name]),
            None,
            cancel.clone(),
        )
        .await?;

    let new_branch = format!("{LOCAL}{name}");

    for (child, values) in metadata {
        if values.parent.as_deref() == Some(branch) {
            metadata::set_parent(runner, &child, Some(&new_branch), cancel.clone()).await?;
        }
    }

    Ok(())
}

/// 删除本地分支，普通删除保留 Git 的未合并检查及部分成功语义。
pub async fn delete(
    runner: &GitRunner,
    branches: &[String],
    force: bool,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    if branches.is_empty() {
        return Err(ReferenceError::InvalidQuery);
    }

    let mut command = args(["branch", if force { "-D" } else { "-d" }, "--"]);

    for branch in branches {
        command.push(local_name(branch)?.to_owned());
    }

    match runner.run(&command, None, cancel).await {
        Err(GitExecutionError::Git(error)) if error.kind == GitErrorKind::BranchNotMerged => {
            let names = unmerged_branches(&String::from_utf8_lossy(&error.result.stderr));
            Err(ReferenceError::UnmergedBranches(names, error))
        }

        result => result.map(|_| ()).map_err(Into::into),
    }
}

/// 先删除本地分支，再按需删除其远端上游。
pub async fn delete_with_upstream(
    runner: &GitRunner,
    branch: &str,
    force: bool,
    deleting_upstream: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let runner = tx.runner();

    let upstream = if deleting_upstream {
        remote_upstream(runner, branch, cancel.clone()).await?
    } else {
        None
    };
    delete(runner, &[branch.to_owned()], force, cancel.clone()).await?;

    if let Some(upstream) = upstream {
        delete_remote_branches(runner, &[upstream.branch], &upstream.remote, sink, cancel).await?;
    }

    Ok(())
}

/// 一次推送删除远端若干分支。
pub async fn delete_remote_branches(
    runner: &GitRunner,
    branches: &[String],
    remote: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    if branches.is_empty() || !branches.iter().all(|branch| branch.starts_with(LOCAL)) {
        return Err(ReferenceError::InvalidQuery);
    }

    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let runner = tx.runner();

    validate_remote(runner, remote, cancel.clone()).await?;
    let mut command = push_command(remote);
    command.extend(args(["--", remote]));
    command.extend(branches.iter().map(|branch| format!(":{branch}")));

    runner
        .execute(
            &command,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;
    Ok(())
}

/// 经两次带租约的推送重命名远端分支；第二步失败时保留两个名字。
pub async fn rename_remote_branch(
    runner: &GitRunner,
    name: &str,
    remote: &str,
    new_name: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let runner = tx.runner();

    validate_remote(runner, remote, cancel.clone()).await?;
    validate_branch(runner, name, cancel.clone()).await?;
    validate_branch(runner, new_name, cancel.clone()).await?;
    let object = resolve(
        runner,
        &format!("{TRACKING}{remote}/{name}"),
        cancel.clone(),
    )
    .await?;

    // 已存在且指向同一提交时推送会报告最新，租约不能单独识别，先核对本机跟踪引用。
    let existing = runner
        .execute(
            &args([
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{TRACKING}{remote}/{new_name}"),
            ]),
            None,
            &GitExecutionOptions {
                accepted_exit_codes: vec![0, 1],
                ..GitExecutionOptions::default()
            },
            None,
            cancel.clone(),
        )
        .await?;

    if existing.exit_code() == Some(0) {
        return Err(ReferenceError::RemoteBranchExists {
            name: new_name.to_owned(),
            remote: remote.to_owned(),
        });
    }

    let mut create = push_command(remote);
    create.extend(args([
        &format!("--force-with-lease={LOCAL}{new_name}:"),
        "--",
        remote,
        &format!("{object}:{LOCAL}{new_name}"),
    ]));
    runner
        .execute(
            &create,
            None,
            &GitExecutionOptions::default(),
            sink.clone(),
            cancel.clone(),
        )
        .await?;

    let mut remove = push_command(remote);
    remove.extend(args([
        &format!("--force-with-lease={LOCAL}{name}:{object}"),
        "--",
        remote,
        &format!(":{LOCAL}{name}"),
    ]));
    runner
        .execute(&remove, None, &GitExecutionOptions::default(), sink, cancel)
        .await?;
    Ok(())
}

/// 查询指定分支的远端上游；无上游或跟踪本机时返回空值。
pub async fn remote_upstream(
    runner: &GitRunner,
    branch: &str,
    cancel: CancelToken,
) -> Result<Option<RemoteUpstream>, ReferenceError> {
    let output = runner
        .run(
            &args([
                "for-each-ref",
                "--format=%(upstream:remotename)%00%(upstream:remoteref)",
                branch,
            ]),
            None,
            cancel,
        )
        .await?;
    let value = String::from_utf8_lossy(&output);
    let mut fields = value.trim_matches(is_newline).split('\0');

    match (fields.next(), fields.next(), fields.next()) {
        (Some(remote), Some(branch), None)
            if !matches!(remote, "" | ".") && branch.starts_with(LOCAL) =>
        {
            Ok(Some(RemoteUpstream {
                remote: remote.to_owned(),
                branch: branch.to_owned(),
            }))
        }

        _ => Ok(None),
    }
}

/// 固定推送参数；远端名插入配置项前应经过名称校验。
pub fn push_command(remote: &str) -> Vec<String> {
    args([
        "-c",
        "push.followTags=false",
        "-c",
        &format!("remote.{remote}.mirror=false"),
        "push",
        "--porcelain",
        "--progress",
        "--no-recurse-submodules",
    ])
}

/// 取出完整本地分支名的短名部分。
fn local_name(branch: &str) -> Result<&str, ReferenceError> {
    branch
        .strip_prefix(LOCAL)
        .ok_or(ReferenceError::InvalidQuery)
}

/// 本地或远端跟踪分支的完整引用名。
fn is_branch(branch: &str) -> bool {
    branch.starts_with(LOCAL) || branch.starts_with(TRACKING)
}

/// 提取 Git 对普通删除的逐行拒绝列表，保留原始分支名。
fn unmerged_branches(message: &str) -> Vec<String> {
    const PREFIX: &str = "error: the branch '";
    const SUFFIX: &str = "' is not fully merged";

    message
        .lines()
        .filter_map(|line| {
            let lower = line.to_ascii_lowercase();
            let end = lower.rfind(SUFFIX)?;

            if !lower.starts_with(PREFIX) || end < PREFIX.len() {
                return None;
            }

            Some(format!("{LOCAL}{}", &line[PREFIX.len()..end]))
        })
        .collect()
}
