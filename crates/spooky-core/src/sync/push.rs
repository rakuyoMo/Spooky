//! 推送、安全强推租约预览、任意版本推送（含 `refs/for/`）与全部分支标签发布。

use std::collections::HashSet;
use std::sync::Arc;

use crate::git::{GitExecutionOptions, GitRunner, is_valid_object_id};
use crate::references;
use crate::runtime::CancelToken;

use super::parsing::parse_push;
use super::{
    ForcePushPreview, ForcePushStatus, OutputSinkAdapter, PushOptions, RemoteReferenceUpdate,
    SyncError, SyncEventSink, args,
};

/// 从本地分支的 reflog 里寻找改写历史前版本时，最多检查的不同提交个数。
pub const REFLOG_CANDIDATE_LIMIT: usize = 20;

/// 推送指定本地分支到远端分支；支持写明期望值的 `--force-with-lease`，并把推送结果写入 `PushLog`。
#[expect(
    clippy::too_many_arguments,
    reason = "推送入口需要同时接收源分支、远端、目标分支、上游标志、选项、租约与事件流"
)]
pub async fn push(
    runner: &GitRunner,
    branch: &str,
    remote: &str,
    destination: &str,
    set_upstream: bool,
    options: PushOptions,
    lease: Option<&str>,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<Vec<RemoteReferenceUpdate>, SyncError> {
    if let Some(expected) = lease
        && !expected.is_empty()
        && !is_valid_object_id(expected)
    {
        return Err(SyncError::InvalidQuery);
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(push_locked(
                &scoped,
                branch,
                remote,
                destination,
                set_upstream,
                options,
                lease,
                sink,
                cancel,
            )
            .await)
        })
        .await?
}

/// 计算安全强推前的双向提交计数与远端分支相对改写前版本的状态；只读不改写仓库。
pub async fn force_push_preview(
    runner: &GitRunner,
    branch: &str,
    destination: &str,
    cancel: CancelToken,
) -> Result<ForcePushPreview, SyncError> {
    if !branch.starts_with("refs/heads/") || !destination.starts_with("refs/remotes/") {
        return Err(SyncError::InvalidQuery);
    }

    let source = references::branches::resolve(runner, branch, cancel.clone()).await?;
    let target = references::branches::resolve(runner, destination, cancel.clone()).await?;

    if source == target {
        return Ok(ForcePushPreview {
            source,
            destination: target,
            introduced: 0,
            overwritten: 0,
            status: ForcePushStatus::SameRevision,
        });
    }

    let counts =
        references::comparison::divergence(runner, &source, &target, cancel.clone()).await?;

    let status = lease_status(runner, branch, &source, &target, counts.behind, cancel).await?;

    Ok(ForcePushPreview {
        source,
        destination: target,
        introduced: counts.ahead,
        overwritten: counts.behind,
        status,
    })
}

/// 把任意版本普通推送到远端指定引用；支持 `refs/for/` 与附注标签对象保留，不写入 `PushLog`。
pub async fn push_revision(
    runner: &GitRunner,
    revision: &str,
    remote: &str,
    destination: &str,
    skip_hooks: bool,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<Vec<RemoteReferenceUpdate>, SyncError> {
    let target = if destination.starts_with("refs/") {
        destination.to_owned()
    } else {
        format!("refs/heads/{destination}")
    };

    if destination.is_empty() || destination.starts_with('-') || target.contains("@{") {
        return Err(SyncError::InvalidQuery);
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let outcome = async {
                scoped
                    .run(
                        &["check-ref-format".to_owned(), target.clone()],
                        None,
                        cancel.clone(),
                    )
                    .await?;

                let snapshot = references::snapshot::snapshot(&scoped, cancel.clone()).await?;

                if !snapshot.remotes.iter().any(|existing| existing == remote) {
                    return Err(SyncError::MissingRemote);
                }

                // 先解析出对象哈希，防止 refspec 两侧被解释为选项或强推标志。
                let object = pushed_object(&scoped, revision, &target, cancel.clone()).await?;
                let options = PushOptions {
                    skip_hooks,
                    ..PushOptions::default()
                };

                let mut arguments = push_prefix(remote);
                arguments.push("--no-force".to_owned());
                arguments.extend(push_arguments(options));
                arguments.push("--".to_owned());
                arguments.push(remote.to_owned());
                arguments.push(format!("{object}:{target}"));

                let op_sink = OutputSinkAdapter::adapt(sink.as_ref());

                let result = scoped
                    .execute(
                        &arguments,
                        None,
                        &GitExecutionOptions::default(),
                        op_sink,
                        cancel,
                    )
                    .await?;

                parse_push(&result.stdout)
            }
            .await;

            Ok(outcome)
        })
        .await?
}

/// 把全部本地分支与标签推到远端；仅给推送前没有上游的本地分支设置新远端同名分支为上游。
pub async fn push_branches_and_tags(
    runner: &GitRunner,
    remote: &str,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<Vec<RemoteReferenceUpdate>, SyncError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let outcome = async {
                let snapshot = references::snapshot::snapshot(&scoped, cancel.clone()).await?;

                if !snapshot.remotes.iter().any(|existing| existing == remote) {
                    return Err(SyncError::MissingRemote);
                }

                let mut arguments = push_prefix(remote);
                arguments.push("--no-force".to_owned());
                arguments.extend(push_arguments(PushOptions::default()));
                arguments.extend(args([
                    "--",
                    remote,
                    "refs/heads/*:refs/heads/*",
                    "refs/tags/*:refs/tags/*",
                ]));

                let op_sink = OutputSinkAdapter::adapt(sink.as_ref());

                let result = scoped
                    .execute(
                        &arguments,
                        None,
                        &GitExecutionOptions::default(),
                        op_sink,
                        cancel.clone(),
                    )
                    .await?;

                let updates = parse_push(&result.stdout)?;

                // 逐个为原先无上游的本地分支设置上游，避免 `--set-upstream` 覆盖已有上游。
                for branch in snapshot
                    .references
                    .iter()
                    .filter(|reference| reference.is_local() && reference.upstream.is_none())
                {
                    let name = branch
                        .id
                        .strip_prefix("refs/heads/")
                        .ok_or(SyncError::InvalidQuery)?;

                    let upstream = format!("refs/remotes/{remote}/{name}");
                    references::branches::set_upstream(
                        &scoped,
                        &branch.id,
                        &upstream,
                        cancel.clone(),
                    )
                    .await?;
                }

                Ok(updates)
            }
            .await;

            Ok(outcome)
        })
        .await?
}

/// 在持有写事务锁的前提下执行分支推送并记录 `PushLog`（供 `push` 与 `sync` 共用）。
#[expect(
    clippy::too_many_arguments,
    reason = "锁内推送复用需要接收完整分支、远端、选项与租约参数"
)]
pub(super) async fn push_locked(
    scoped: &GitRunner,
    branch: &str,
    remote: &str,
    destination: &str,
    set_upstream: bool,
    options: PushOptions,
    lease: Option<&str>,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<Vec<RemoteReferenceUpdate>, SyncError> {
    references::names::validate_branch(scoped, branch, cancel.clone()).await?;
    references::names::validate_branch(scoped, destination, cancel.clone()).await?;

    let snapshot = references::snapshot::snapshot(scoped, cancel.clone()).await?;

    if !snapshot.remotes.iter().any(|existing| existing == remote) {
        return Err(SyncError::MissingRemote);
    }

    let local_ref = format!("refs/heads/{branch}");

    if !snapshot
        .references
        .iter()
        .any(|reference| reference.id == local_ref)
    {
        return Err(SyncError::RequiresBranch);
    }

    let force = lease.map_or_else(
        || "--no-force".to_owned(),
        |expected| format!("--force-with-lease=refs/heads/{destination}:{expected}"),
    );

    let mut arguments = push_prefix(remote);
    arguments.push(force);
    arguments.extend(push_arguments(options));

    if set_upstream {
        arguments.push("--set-upstream".to_owned());
    }

    arguments.push("--".to_owned());
    arguments.push(remote.to_owned());
    arguments.push(format!("refs/heads/{branch}:refs/heads/{destination}"));

    let op_sink = OutputSinkAdapter::adapt(sink.as_ref());

    let result = scoped
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            op_sink,
            cancel,
        )
        .await?;

    let updates = parse_push(&result.stdout)?;

    if let Some(log) = scoped.push_log() {
        log.record(
            updates
                .iter()
                .map(|update| update.to_push_log_entry(remote)),
        );
    }

    Ok(updates)
}

/// 解析待推送的对象哈希；推到标签时保留标签对象，推到其它引用时解析为提交。
async fn pushed_object(
    runner: &GitRunner,
    revision: &str,
    target: &str,
    cancel: CancelToken,
) -> Result<String, SyncError> {
    if !target.starts_with("refs/tags/") {
        return Ok(references::branches::resolve(runner, revision, cancel).await?);
    }

    let output = runner
        .run(
            &args([
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{revision}^{{object}}"),
            ]),
            None,
            cancel,
        )
        .await?;

    let text = String::from_utf8_lossy(&output);
    let object = text.trim_matches(['\r', '\n']);

    if !is_valid_object_id(object) {
        return Err(SyncError::MalformedOutput("rev-parse".to_owned()));
    }

    Ok(object.to_owned())
}

/// 构造推送命令公共前缀：固定 porcelain 与进度输出，关掉会扩大推送范围的配置。
fn push_prefix(remote: &str) -> Vec<String> {
    let mirror_override = format!("remote.{remote}.mirror=false");

    args([
        "-c",
        "push.followTags=false",
        "-c",
        &mirror_override,
        "push",
        "--porcelain",
        "--progress",
    ])
}

/// 将推送选项转换为显式命令行参数，避免受仓库默认配置影响。
fn push_arguments(options: PushOptions) -> Vec<String> {
    let mut arguments = vec![options.submodules.map_or_else(
        || "--no-recurse-submodules".to_owned(),
        |mode| format!("--recurse-submodules={}", mode.as_str()),
    )];

    if options.all_tags {
        arguments.push("--tags".to_owned());
    }

    if options.skip_hooks {
        arguments.push("--no-verify".to_owned());
    }

    arguments
}

/// 依据本地改写前版本与远端独有提交数判定安全强推状态。
async fn lease_status(
    runner: &GitRunner,
    branch: &str,
    source: &str,
    target: &str,
    overwritten: i64,
    cancel: CancelToken,
) -> Result<ForcePushStatus, SyncError> {
    if overwritten <= 0 {
        return Ok(ForcePushStatus::FastForward);
    }

    let last_known = last_known_revision(runner, branch, source, cancel.clone()).await?;

    if last_known.as_deref() == Some(target) {
        return Ok(ForcePushStatus::MatchesLastKnown);
    }

    // 远端独有提交：既不在当前本地分支上，也不在改写前的版本上。
    let mut arguments = args(["rev-list", "--count", target, "--not", source]);

    if let Some(known) = last_known {
        arguments.push(known);
    }

    arguments.push("--".to_owned());

    let output = runner.run(&arguments, None, cancel).await?;
    let text = String::from_utf8_lossy(&output);

    let newer: i64 = text
        .trim()
        .parse()
        .map_err(|_| SyncError::MalformedOutput("rev-list --count".to_owned()))?;

    Ok(if newer > 0 {
        ForcePushStatus::NewerOnRemote(newer)
    } else {
        ForcePushStatus::DiffersFromLastKnown
    })
}

/// 查找本地分支 reflog 中最近一个不再是当前提交祖先的旧提交。
async fn last_known_revision(
    runner: &GitRunner,
    branch: &str,
    current: &str,
    cancel: CancelToken,
) -> Result<Option<String>, SyncError> {
    let limit = (REFLOG_CANDIDATE_LIMIT * 4).to_string();

    let output = runner
        .run(
            &args(["log", "-g", "--format=%H", "-n", &limit, branch, "--"]),
            None,
            cancel.clone(),
        )
        .await?;

    let mut seen = HashSet::from([current.to_owned()]);
    let text = String::from_utf8_lossy(&output);

    let candidates: Vec<String> = text
        .split('\n')
        .map(|line| line.trim_matches('\r'))
        .filter(|candidate| is_valid_object_id(candidate) && seen.insert((*candidate).to_owned()))
        .take(REFLOG_CANDIDATE_LIMIT)
        .map(str::to_owned)
        .collect();

    for candidate in candidates {
        if cancel.is_cancelled() {
            return Err(SyncError::Cancelled);
        }

        // 已被回收的对象可能以 128 退出，按不可用候选跳过。
        let ancestor = runner
            .execute(
                &args(["merge-base", "--is-ancestor", &candidate, current]),
                None,
                &GitExecutionOptions {
                    accepted_exit_codes: vec![0, 1, 128],
                    ..GitExecutionOptions::default()
                },
                None,
                cancel.clone(),
            )
            .await?;

        if ancestor.exit_code() == Some(1) {
            return Ok(Some(candidate));
        }
    }

    Ok(None)
}
