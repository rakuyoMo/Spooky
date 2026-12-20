//! `git-svn` 发布计划生成、基于共用 Git 目录锁与原子引用的发布事务以及事后回读核对。

use std::future::Future;

use crate::git::{GitExecutionOptions, GitRunner, is_valid_object_id};
use crate::process::OutputMode;
use crate::runtime::CancelToken;

use super::command::{self, normalize_url, require_available};
use super::service::{clean_branch, configured_remote, current_branch, fetch, upstream};
use super::{PendingSvnPublish, REF, SvnFailure, SvnMapping, SvnPublishPlan, SvnPublishResult};

/// 核对 SVN 修订和 Git 提交时比较的内容。
struct CommitSnapshot {
    /// 提交对应的树对象标识。
    tree: String,

    /// SVN 修订对应 Git 提交的父对象。
    parent: String,

    /// 去掉 `git-svn-id` 尾注后的规范提交信息。
    message: String,

    /// 从尾注解析出的 SVN 路径及修订号。
    metadata: Option<(String, i64)>,
}

/// 解析 `git svn dcommit --dry-run` 声明的实际目标 URL 和待发布提交；格式不明时拒绝写入。
pub fn parse_publish_preview(data: &[u8]) -> Result<(String, Vec<String>), SvnFailure> {
    let text = String::from_utf8_lossy(data);
    let lines: Vec<&str> = text.lines().collect();

    let targets: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| line.starts_with("Committing to "))
        .collect();

    if targets.len() != 1 {
        return Err(SvnFailure::Target);
    }

    let url = targets[0]
        .strip_prefix("Committing to ")
        .and_then(|rest| rest.strip_suffix(" ..."))
        .ok_or(SvnFailure::Target)?;

    let mut commits = Vec::new();

    for line in lines
        .into_iter()
        .filter(|line| line.starts_with("diff-tree "))
    {
        let fields: Vec<&str> = line.split(' ').filter(|part| !part.is_empty()).collect();

        if fields.len() != 3
            || !is_valid_object_id(fields[2])
            || fields[1].strip_suffix("~1") != Some(fields[2])
        {
            return Err(SvnFailure::Target);
        }

        commits.push(fields[2].to_owned());
    }

    Ok((url.to_owned(), commits))
}

/// 解析 `git-svn-id: <url>@<rev> <uuid>` 尾注，并对解析出的 URL 做展示级规范化。
pub fn parse_git_svn_id_trailer(line: &str) -> Option<(String, i64)> {
    let rest = line.strip_prefix("git-svn-id: ")?;
    let (url_and_rev, uuid) = rest.rsplit_once(' ')?;

    if uuid.is_empty()
        || !uuid
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    {
        return None;
    }

    let (raw_url, rev_str) = url_and_rev.rsplit_once('@')?;

    if raw_url.is_empty()
        || rev_str.is_empty()
        || !rev_str.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }

    let revision = rev_str.parse::<i64>().ok()?;
    let url = normalize_url(raw_url, true)?;
    Some((url, revision))
}

/// 生成发布确认所用的实际目标及按顺序排列的待发布提交。
pub async fn plan_publish(
    runner: &GitRunner,
    remote: &str,
    cancel: CancelToken,
) -> Result<SvnPublishPlan, SvnFailure> {
    if runner.is_remote() {
        return Err(SvnFailure::Target);
    }

    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = tx.runner();

    require_available(scoped, cancel.clone()).await?;

    if pending_publish(scoped, cancel.clone()).await?.is_some() {
        return Err(SvnFailure::Pending);
    }

    let (plan, _) = inspect_publish(scoped, remote, cancel).await?;
    tx.finish();
    Ok(plan)
}

/// 再次核对确认范围，在网络写入前登记计划，无论 `dcommit` 成功、失败还是被取消都以新令牌回读核对 SVN。
pub async fn publish(
    runner: &GitRunner,
    confirmed: &SvnPublishPlan,
    on_verification: impl Fn(SvnPublishResult) + Send + Sync,
    cancel: CancelToken,
) -> Result<(), SvnFailure> {
    publish_transaction(runner, cancel.clone(), |scoped| async move {
        if pending_publish(&scoped, cancel.clone()).await?.is_some() {
            return Err(SvnFailure::Pending);
        }

        fetch(&scoped, &confirmed.remote, cancel.clone()).await?;
        let (actual, command_url) =
            inspect_publish(&scoped, &confirmed.remote, cancel.clone()).await?;

        if actual != *confirmed {
            return Err(SvnFailure::Target);
        }

        let pending = begin_publish(&scoped, &actual, cancel.clone()).await?;

        // 显式指定本轮确认的发布 URL，防止 Git 启动后因配置变更切换到其它路径。
        let dcommit_args = ["dcommit".to_owned(), format!("--commit-url={command_url}")];

        match command::run(&scoped, &dcommit_args, OutputMode::Streamed, None, cancel).await {
            Ok(_) => {
                let result = verify(&scoped, &pending, false, CancelToken::new())
                    .await
                    .ok();

                on_verification(result.clone().unwrap_or(SvnPublishResult {
                    revisions: Vec::new(),
                    remaining: None,
                }));

                if result.as_ref().and_then(|item| item.remaining) == Some(0) {
                    Ok(())
                } else {
                    Err(SvnFailure::Pending)
                }
            }

            Err(error) => {
                // 子进程已回收后使用全新的 `CancelToken` 回读核对，避免外层取消导致跳过核对与状态恢复。
                let cancelled = error == SvnFailure::Cancelled;
                let result = verify(&scoped, &pending, cancelled, CancelToken::new())
                    .await
                    .ok();

                on_verification(result.unwrap_or(SvnPublishResult {
                    revisions: Vec::new(),
                    remaining: None,
                }));

                Err(error)
            }
        }
    })
    .await
}

/// 重试回读上一次发布并核对本地剩余提交；未核实前保留待核对引用。
pub async fn verify_publish(
    runner: &GitRunner,
    remote: &str,
    cancel: CancelToken,
) -> Result<SvnPublishResult, SvnFailure> {
    publish_transaction(runner, cancel.clone(), |scoped| async move {
        require_available(&scoped, cancel.clone()).await?;

        let Some(pending) = pending_publish(&scoped, cancel.clone()).await? else {
            return Err(SvnFailure::Pending);
        };

        if pending.plan.remote != remote {
            return Err(SvnFailure::Pending);
        }

        verify(&scoped, &pending, false, cancel).await
    })
    .await
}

/// 读取并校验中断记录；记录损坏或格式异常时同样拦截后续发布。
pub(super) async fn pending_publish(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Option<PendingSvnPublish>, SvnFailure> {
    let verify_args = [
        "rev-parse".to_owned(),
        "--verify".to_owned(),
        "--quiet".to_owned(),
        REF.to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner
        .execute(&verify_args, None, &options, None, cancel.clone())
        .await?;

    if result.exit_code() != Some(0) {
        return Ok(None);
    }

    let hash = String::from_utf8_lossy(&result.stdout)
        .trim_matches(['\r', '\n'])
        .to_owned();

    if !is_valid_object_id(&hash) {
        return Err(SvnFailure::Pending);
    }

    let cat_args = ["cat-file".to_owned(), "blob".to_owned(), hash.clone()];
    let data = runner.run(&cat_args, None, cancel).await?;
    let Ok(plan) = serde_json::from_slice::<SvnPublishPlan>(&data) else {
        return Err(SvnFailure::Pending);
    };

    if !plan.branch.starts_with("refs/heads/")
        || !plan.reference.starts_with("refs/")
        || !is_valid_object_id(&plan.base)
        || plan.commits.is_empty()
        || !plan.commits.iter().all(|commit| is_valid_object_id(commit))
        || normalize_url(&plan.url, true).as_deref() != Some(plan.url.as_str())
    {
        return Err(SvnFailure::Pending);
    }

    Ok(Some(PendingSvnPublish { object: hash, plan }))
}

/// 确认 Git 实际选中的发布 URL、完整线性范围与跟踪引用。
async fn inspect_publish(
    runner: &GitRunner,
    remote: &str,
    cancel: CancelToken,
) -> Result<(SvnPublishPlan, String), SvnFailure> {
    let branch = clean_branch(runner, cancel.clone()).await?;
    let (upstream_ref, upstream_url) = upstream(runner, remote, cancel.clone()).await?;
    let configured = configured_remote(runner, remote, cancel.clone()).await?;
    let dry_run_args = ["dcommit".to_owned(), "--dry-run".to_owned()];
    let result = command::run(
        runner,
        &dry_run_args,
        OutputMode::Buffered,
        None,
        cancel.clone(),
    )
    .await?;

    let (preview_url, preview_commits) = parse_publish_preview(&result.stdout)?;
    let command_url = normalize_url(&preview_url, false).ok_or(SvnFailure::Target)?;

    // 只有发布目标与跟踪引用回读指向同一 SVN 路径时，才能逐笔核对修订。
    if normalize_url(&command_url, true).as_deref() != Some(upstream_url.as_str()) {
        return Err(SvnFailure::Target);
    }

    let Some(first) = preview_commits.first() else {
        return Err(SvnFailure::Empty);
    };

    let base = object_id(runner, &format!("{first}^1"), cancel.clone()).await?;

    if object_id(runner, &upstream_ref, cancel.clone()).await? != base {
        return Err(SvnFailure::Behind);
    }

    let range = commits(runner, &base, "HEAD", cancel.clone()).await?;

    if range != preview_commits {
        return Err(SvnFailure::History);
    }

    // 逐笔校验树哈希发生变化，拦截空提交导致回读无法唯一对应的问题。
    let mut previous_tree = object_id(runner, &format!("{base}^{{tree}}"), cancel.clone()).await?;

    for commit in &range {
        let tree = object_id(runner, &format!("{commit}^{{tree}}"), cancel.clone()).await?;

        if tree == previous_tree {
            return Err(SvnFailure::History);
        }

        previous_tree = tree;
    }

    let mappings = configured
        .mappings
        .into_iter()
        .filter(|mapping| mapping.contains(&upstream_ref))
        .collect();

    let plan = SvnPublishPlan {
        url: upstream_url,
        remote: remote.to_owned(),
        remote_url: configured.url,
        branch,
        reference: upstream_ref,
        mappings,
        base,
        commits: range,
    };

    Ok((plan, command_url))
}

/// 串行共用 Git 目录里的发布与核对，并占住当前工作树的写入事务；路径相同时仅加锁一次以防死锁。
async fn publish_transaction<T, F, Fut>(
    runner: &GitRunner,
    cancel: CancelToken,
    action: F,
) -> Result<T, SvnFailure>
where
    F: FnOnce(GitRunner) -> Fut,
    Fut: Future<Output = Result<T, SvnFailure>>,
{
    if runner.is_remote() {
        return Err(SvnFailure::Target);
    }

    let common_args = [
        "rev-parse".to_owned(),
        "--path-format=absolute".to_owned(),
        "--git-common-dir".to_owned(),
    ];

    let data = runner.run(&common_args, None, cancel.clone()).await?;
    let common_path = String::from_utf8_lossy(&data)
        .trim_end_matches(['\r', '\n'])
        .to_owned();

    let common_tx = if common_path == runner.location().path() {
        None
    } else {
        let common_runner = runner.for_local_path(common_path);
        Some(
            common_runner
                .begin_write_transaction(cancel.clone())
                .await?,
        )
    };

    let worktree_tx = runner.begin_write_transaction(cancel).await?;
    let outcome = action(worktree_tx.runner().clone()).await;

    worktree_tx.finish();

    if let Some(tx) = common_tx {
        tx.finish();
    }

    outcome
}

/// 把确认范围写成 Git 对象，再以比较并交换独占待核对引用，硬退出后仍可安全重读。
pub(super) async fn begin_publish(
    runner: &GitRunner,
    plan: &SvnPublishPlan,
    cancel: CancelToken,
) -> Result<PendingSvnPublish, SvnFailure> {
    let data = serde_json::to_vec(plan).map_err(|_| SvnFailure::Pending)?;
    let hash_args = [
        "hash-object".to_owned(),
        "-w".to_owned(),
        "--stdin".to_owned(),
    ];

    let written = runner.run(&hash_args, Some(&data), cancel.clone()).await?;
    let hash = String::from_utf8_lossy(&written)
        .trim_matches(['\r', '\n'])
        .to_owned();

    if !is_valid_object_id(&hash) {
        return Err(SvnFailure::Pending);
    }

    let update_args = [
        "update-ref".to_owned(),
        REF.to_owned(),
        hash.clone(),
        String::new(),
    ];

    runner.run(&update_args, None, cancel).await?;
    Ok(PendingSvnPublish {
        object: hash,
        plan: plan.clone(),
    })
}

/// 从原发布路径刷新跟踪引用，以连续的 SVN 修订、树与提交信息确认发布前缀。
async fn verify(
    runner: &GitRunner,
    pending: &PendingSvnPublish,
    may_have_in_flight_revision: bool,
    cancel: CancelToken,
) -> Result<SvnPublishResult, SvnFailure> {
    let plan = &pending.plan;
    let remote = configured_remote(runner, &plan.remote, cancel.clone()).await?;

    let active_mappings: Vec<SvnMapping> = remote
        .mappings
        .into_iter()
        .filter(|mapping| mapping.contains(&plan.reference))
        .collect();

    if remote.url != plan.remote_url || active_mappings != plan.mappings {
        return Err(SvnFailure::Target);
    }

    let fetch_args = [
        "fetch".to_owned(),
        "--no-checkout".to_owned(),
        "--".to_owned(),
        plan.remote.clone(),
    ];

    command::run(
        runner,
        &fetch_args,
        OutputMode::Streamed,
        None,
        cancel.clone(),
    )
    .await?;

    let tip = object_id(runner, &plan.reference, cancel.clone()).await?;
    let imported = commits(runner, &plan.base, &tip, cancel.clone()).await?;
    let mut revisions = Vec::new();
    let mut parent = plan.base.clone();

    // 连续前缀之外出现其它服务器提交时，仍返回已核实的修订，但保留待核对状态。
    for (remote_commit, local_commit) in imported.iter().zip(plan.commits.iter()) {
        let incoming = snapshot(runner, remote_commit, cancel.clone()).await?;
        let outgoing = snapshot(runner, local_commit, cancel.clone()).await?;

        let Some((url, revision)) = incoming.metadata else {
            return Ok(SvnPublishResult {
                revisions,
                remaining: None,
            });
        };

        if incoming.parent != parent
            || url != plan.url
            || incoming.tree != outgoing.tree
            || incoming.message != outgoing.message
        {
            return Ok(SvnPublishResult {
                revisions,
                remaining: None,
            });
        }

        revisions.push(revision);
        parent = remote_commit.clone();
    }

    let leftover = &plan.commits[revisions.len()..];

    // 进程取消时服务器可能仍在处理一笔事务；已确认的前缀可展示，剩余范围留待下次核对。
    if may_have_in_flight_revision && !leftover.is_empty() {
        return Ok(SvnPublishResult {
            revisions,
            remaining: None,
        });
    }

    let remaining = SvnPublishResult {
        revisions,
        remaining: Some(leftover.len()),
    };

    if current_branch(runner, cancel.clone()).await?.as_deref() != Some(plan.branch.as_str()) {
        return Ok(remaining);
    }

    // 只有当前分支从已确认的修订继续，且剩余提交逐笔与原计划相同，才解除重试门闩。
    let local = match commits(runner, &parent, "HEAD", cancel.clone()).await {
        Ok(list) => list,
        Err(SvnFailure::Cancelled) => return Err(SvnFailure::Cancelled),
        Err(_) => return Ok(remaining),
    };

    if local.len() != leftover.len() {
        return Ok(remaining);
    }

    let head = object_id(runner, "HEAD", cancel.clone()).await?;
    let expected_head = local.last().map(String::as_str).unwrap_or(parent.as_str());

    if head != expected_head {
        return Ok(remaining);
    }

    for (actual, original) in local.iter().zip(leftover.iter()) {
        let current = snapshot(runner, actual, cancel.clone()).await?;
        let previous = snapshot(runner, original, cancel.clone()).await?;

        if current.tree != previous.tree || current.message != previous.message {
            return Ok(remaining);
        }
    }

    let delete_args = [
        "update-ref".to_owned(),
        "-d".to_owned(),
        REF.to_owned(),
        pending.object.clone(),
    ];

    runner.run(&delete_args, None, cancel).await?;
    Ok(remaining)
}

/// 核对发布状态只依赖单个有效 Git 对象标识，拒绝意外格式及多个对象。
async fn object_id(
    runner: &GitRunner,
    revision: &str,
    cancel: CancelToken,
) -> Result<String, SvnFailure> {
    let args = [
        "rev-parse".to_owned(),
        "--verify".to_owned(),
        "--end-of-options".to_owned(),
        revision.to_owned(),
    ];

    let output = runner.run(&args, None, cancel).await?;
    let hash = String::from_utf8_lossy(&output)
        .trim_matches(['\r', '\n'])
        .to_owned();

    if !is_valid_object_id(&hash) {
        return Err(SvnFailure::Target);
    }

    Ok(hash)
}

/// 读取无合并的完整线性提交范围，与 `git-svn` 实际发布顺序一致。
async fn commits(
    runner: &GitRunner,
    base: &str,
    tip: &str,
    cancel: CancelToken,
) -> Result<Vec<String>, SvnFailure> {
    let range = format!("{base}..{tip}");
    let args = [
        "rev-list".to_owned(),
        "--reverse".to_owned(),
        "--parents".to_owned(),
        range,
        "--".to_owned(),
    ];

    let output = runner.run(&args, None, cancel).await?;
    let text = String::from_utf8_lossy(&output);
    let mut parent = base.to_owned();
    let mut result = Vec::new();

    for line in text.lines() {
        let columns: Vec<&str> = line.split(' ').filter(|part| !part.is_empty()).collect();

        if columns.len() != 2 || columns[1] != parent || !is_valid_object_id(columns[0]) {
            return Err(SvnFailure::History);
        }

        parent = columns[0].to_owned();
        result.push(parent.clone());
    }

    Ok(result)
}

/// 读取用于回读比对的树、父提交及信息，并分离 `git-svn` 增补的修订尾注。
async fn snapshot(
    runner: &GitRunner,
    commit: &str,
    cancel: CancelToken,
) -> Result<CommitSnapshot, SvnFailure> {
    let args = [
        "show".to_owned(),
        "-s".to_owned(),
        "--format=%T%x00%P%x00%B".to_owned(),
        commit.to_owned(),
        "--".to_owned(),
    ];

    let data = runner.run(&args, None, cancel).await?;
    let mut parts = data.splitn(3, |&byte| byte == 0);

    let (Some(tree_bytes), Some(parent_bytes), Some(body_bytes)) =
        (parts.next(), parts.next(), parts.next())
    else {
        return Err(SvnFailure::Pending);
    };

    let message = String::from_utf8_lossy(body_bytes).trim().to_owned();
    let lines: Vec<&str> = message.split('\n').collect();

    let metadata = lines
        .last()
        .and_then(|line| parse_git_svn_id_trailer(line.trim_end_matches('\r')));

    let normalized = if metadata.is_some() {
        lines[..lines.len() - 1].join("\n").trim().to_owned()
    } else {
        message
    };

    Ok(CommitSnapshot {
        tree: String::from_utf8_lossy(tree_bytes).into_owned(),
        parent: String::from_utf8_lossy(parent_bytes).into_owned(),
        message: normalized,
        metadata,
    })
}
