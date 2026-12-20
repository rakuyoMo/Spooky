//! 远端获取、自动获取目标筛选、拉取目标解析与子模块递归获取。

use std::collections::HashSet;
use std::sync::Arc;

use crate::git::{GitExecutionOptions, GitOperationSink, GitRunner};
use crate::references;
use crate::runtime::CancelToken;

use super::parsing::{parse_fetch, parse_skipped_remotes, remote_address_host};
use super::{OutputSinkAdapter, RemoteReferenceUpdate, SyncError, SyncEventSink, args};

/// 获取远端引用更新；`remote` 为 `None` 时获取全部未配置 `skipFetchAll` 的远端。
///
/// 明确指定 `remote` 时即使配置了 `skipFetchAll` 也照常获取；每个远端开始前同步调用 `sink.on_remote`，
/// 随后通过同一流转发命令输出；`submodules` 为真且有选定远端时在最后递归获取子模块。
pub async fn fetch(
    runner: &GitRunner,
    remote: Option<&str>,
    prune: bool,
    all_tags: bool,
    submodules: bool,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<Vec<RemoteReferenceUpdate>, SyncError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(fetch_locked(
                &scoped, remote, prune, all_tags, submodules, true, sink, cancel,
            )
            .await)
        })
        .await?
}

/// 筛选自动获取的目标远端：跳过配置了 `skipFetchAll` 的远端，本机仓库额外跳过解析不出主机的远端。
///
/// 地址取 `git remote get-url` 的结果（含 `insteadOf` 改写）；读不出地址时按解析不出主机处理。
pub async fn auto_fetch_targets(
    runner: &GitRunner,
    remotes: &[String],
    requires_host: bool,
    cancel: CancelToken,
) -> Result<Vec<String>, SyncError> {
    let skipped = skipped_remotes(runner, cancel.clone()).await?;
    let mut targets = Vec::new();

    for name in remotes {
        if skipped.contains(name) {
            continue;
        }

        if cancel.is_cancelled() {
            return Err(SyncError::Cancelled);
        }

        if requires_host {
            let result = runner
                .execute(
                    &["remote".to_owned(), "get-url".to_owned(), name.clone()],
                    None,
                    &GitExecutionOptions::default(),
                    None,
                    cancel.clone(),
                )
                .await;

            // 读取中途若已被取消则立即返回取消错误，否则仅把读出的地址送入主机解析。
            if cancel.is_cancelled() {
                return Err(SyncError::Cancelled);
            }

            let url = result
                .map(|cmd| String::from_utf8_lossy(&cmd.stdout).into_owned())
                .unwrap_or_default();

            if remote_address_host(url.trim_matches(['\r', '\n'])).is_none() {
                continue;
            }
        }

        targets.push(name.clone());
    }

    Ok(targets)
}

/// 只获取拉取目标这一个分支，返回本次获取写入 `FETCH_HEAD` 的提交哈希。
pub async fn fetch_pull_target(
    runner: &GitRunner,
    remote: &str,
    branch: &str,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<String, SyncError> {
    let op_sink = OutputSinkAdapter::adapt(sink.as_ref());

    let arguments = [
        "fetch",
        "--porcelain",
        "--progress",
        "--no-recurse-submodules",
        "--no-auto-maintenance",
        "--no-tags",
        "--",
        remote,
        branch,
    ];

    let result = runner
        .execute(
            &arguments.into_iter().map(str::to_owned).collect::<Vec<_>>(),
            None,
            &GitExecutionOptions::default(),
            op_sink,
            cancel.clone(),
        )
        .await?;

    let _ = parse_fetch(&result.stdout)?;

    // `FETCH_HEAD` 固定为本次单分支获取结果，不能复用可能陈旧的跟踪引用。
    Ok(references::branches::resolve(runner, "FETCH_HEAD", cancel).await?)
}

/// 在持有写事务锁的前提下执行获取；`emit_remote` 为 `false` 时跳过 `on_remote`（供 `sync` 复用）。
#[expect(
    clippy::too_many_arguments,
    reason = "内部锁内获取入口需要完整透传获取选项与通知控制标志"
)]
pub(super) async fn fetch_locked(
    scoped: &GitRunner,
    remote: Option<&str>,
    prune: bool,
    all_tags: bool,
    submodules: bool,
    emit_remote: bool,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<Vec<RemoteReferenceUpdate>, SyncError> {
    let selected = fetch_targets(scoped, remote, cancel.clone()).await?;
    let op_sink = OutputSinkAdapter::adapt(sink.as_ref());
    let mut updates = Vec::new();

    for name in &selected {
        if cancel.is_cancelled() {
            return Err(SyncError::Cancelled);
        }

        if emit_remote && let Some(sink_ref) = &sink {
            sink_ref.on_remote(name);
        }

        let mut arguments = args([
            "fetch",
            "--porcelain",
            "--progress",
            "--no-recurse-submodules",
            "--no-auto-maintenance",
            if prune { "--prune" } else { "--no-prune" },
        ]);

        if all_tags {
            arguments.push("--tags".to_owned());
        }

        arguments.push("--".to_owned());
        arguments.push(name.clone());

        let result = scoped
            .execute(
                &arguments,
                None,
                &GitExecutionOptions::default(),
                op_sink.clone(),
                cancel.clone(),
            )
            .await?;

        updates.extend(parse_fetch(&result.stdout)?);
    }

    if submodules && !selected.is_empty() {
        fetch_submodules(scoped, op_sink, cancel).await?;
    }

    Ok(updates)
}

/// 解析拉取或同步的目标远端与完整分支引用；未显式指定时读取当前分支的跟踪上游。
pub(super) async fn pull_target(
    runner: &GitRunner,
    remote: Option<&str>,
    branch: Option<&str>,
    current: &str,
    cancel: CancelToken,
) -> Result<(String, String), SyncError> {
    let snapshot = references::snapshot::snapshot(runner, cancel.clone()).await?;
    let current_ref = format!("refs/heads/{current}");
    let head = snapshot
        .references
        .iter()
        .find(|reference| reference.id == current_ref);

    let resolved_remote = remote
        .map(str::to_owned)
        .or_else(|| head.and_then(|reference| reference.upstream_remote.clone()));

    let resolved_branch = branch
        .map(str::to_owned)
        .or_else(|| head.and_then(|reference| reference.upstream_branch.clone()));

    let (Some(target_remote), Some(target_branch)) = (resolved_remote, resolved_branch) else {
        // 缺失上游时让 Git 校验 `@{upstream}` 以保留原始 Git 错误与分类。
        runner
            .run(
                &args(["rev-parse", "--verify", "@{upstream}"]),
                None,
                cancel,
            )
            .await?;

        return Err(SyncError::RequiresBranch);
    };

    if target_remote != "." && !snapshot.remotes.iter().any(|item| item == &target_remote) {
        return Err(SyncError::MissingRemote);
    }

    let Some(short_branch) = target_branch.strip_prefix("refs/heads/") else {
        return Err(SyncError::InvalidQuery);
    };

    references::names::validate_branch(runner, short_branch, cancel).await?;

    Ok((target_remote, target_branch))
}

/// 确定本次要获取的远端列表；指定远端必须存在，未指定时过滤 `skipFetchAll`。
async fn fetch_targets(
    runner: &GitRunner,
    remote: Option<&str>,
    cancel: CancelToken,
) -> Result<Vec<String>, SyncError> {
    let remotes = references::snapshot::snapshot(runner, cancel.clone())
        .await?
        .remotes;

    if remotes.is_empty()
        || remote.is_some_and(|name| !remotes.iter().any(|existing| existing == name))
    {
        return Err(SyncError::MissingRemote);
    }

    if let Some(name) = remote {
        return Ok(vec![name.to_owned()]);
    }

    let skipped = skipped_remotes(runner, cancel).await?;

    Ok(remotes
        .into_iter()
        .filter(|name| !skipped.contains(name))
        .collect())
}

/// 从仓库配置读取启用了 `skipFetchAll` 的远端集合。
async fn skipped_remotes(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<HashSet<String>, SyncError> {
    // 没有任何记录时 `git config` 以退出码 1 退出，视为正常的空结果。
    let result = runner
        .execute(
            &args([
                "config",
                "-z",
                "--get-regexp",
                "^remote\\..*\\.skipfetchall$",
            ]),
            None,
            &GitExecutionOptions {
                accepted_exit_codes: vec![0, 1],
                ..GitExecutionOptions::default()
            },
            None,
            cancel,
        )
        .await?;

    parse_skipped_remotes(&result.stdout)
}

/// porcelain 输出不能与递归子模块同用，子模块在主仓库获取完之后逐个递归获取。
async fn fetch_submodules(
    runner: &GitRunner,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), SyncError> {
    runner
        .execute(
            &args([
                "submodule",
                "--quiet",
                "foreach",
                "--recursive",
                "git fetch --progress --no-auto-maintenance",
            ]),
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    Ok(())
}
