//! 拉取、合并预览、普通与压缩合并、变基、分支更新及三步同步编排。

use std::sync::Arc;

use crate::git::{GitExecutionOptions, GitRunner, is_valid_object_id};
use crate::references;
use crate::runtime::CancelToken;
use crate::working_copy::{self, StatusEntryKind, WorkingCopyStatus};

use super::fetch::{fetch_locked, fetch_pull_target, pull_target};
use super::push::push_locked;
use super::{
    MergeOptions, MergeOutcome, MergePreview, OutputSinkAdapter, SyncError, SyncEventSink,
    SyncOptions, SyncStep, args,
};

/// 获取选定远端分支后显式执行 merge 或 rebase，两个阶段共用同一仓库写事务。
///
/// 已跟踪文件有改动或冲突时不开始；仅存在未跟踪文件时照常执行，若会覆盖同名文件则由 Git 拒绝。
#[expect(
    clippy::too_many_arguments,
    reason = "拉取入口需要显式接收远端、分支、策略与事件流参数"
)]
pub async fn pull(
    runner: &GitRunner,
    remote: Option<&str>,
    branch: Option<&str>,
    rebase: bool,
    verify_signatures: bool,
    skip_hooks: bool,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<(), SyncError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(pull_locked(
                &scoped,
                remote,
                branch,
                rebase,
                verify_signatures,
                skip_hooks,
                sink,
                cancel,
            )
            .await)
        })
        .await?
}

/// 预览把指定版本并入 `HEAD` 时的结果，不改动工作树。
///
/// 取消转为 `SyncError::Cancelled`，SSH 断线原样转为 `SyncError::Ssh`，其余失败降级为 `MergePreview::Unavailable`。
pub async fn preview_merge(
    runner: &GitRunner,
    revision: &str,
    cancel: CancelToken,
) -> Result<MergePreview, SyncError> {
    match preview_merge_inner(runner, revision, cancel.clone()).await {
        Ok(preview) => Ok(preview),

        Err(error) => {
            if cancel.is_cancelled() || error.is_cancelled() {
                return Err(SyncError::Cancelled);
            }

            if let SyncError::Ssh(ssh_error) = error {
                return Err(SyncError::Ssh(ssh_error));
            }

            let details = match &error {
                SyncError::Git(git_error) => {
                    let mut combined = git_error.result.stderr.clone();
                    combined.extend_from_slice(&git_error.result.stdout);
                    String::from_utf8_lossy(&combined).into_owned()
                }

                _ => error.to_string(),
            };

            Ok(MergePreview::Unavailable(details))
        }
    }
}

/// 合并指定版本到当前分支，停在待解决冲突上时返回 `MergeOutcome::Conflicts`。
///
/// 钩子或签名校验失败等非冲突原因仍原样返回 `GitError`。
pub async fn merge(
    runner: &GitRunner,
    revision: &str,
    options: MergeOptions,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<MergeOutcome, SyncError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            match perform_merge(&scoped, revision, options, sink, cancel.clone()).await {
                Ok(()) => Ok(Ok(MergeOutcome::Merged)),

                Err(SyncError::Git(error)) if error.exit_code() == Some(1) => {
                    // 钩子与签名校验失败同样以 1 退出；只有留下合并状态并存在冲突文件才是冲突停顿。
                    let marker = if options.squash {
                        "SQUASH_MSG"
                    } else {
                        "MERGE_HEAD"
                    };

                    match working_copy::stopped_on_conflicts(&scoped, marker, cancel).await {
                        Ok(true) => Ok(Ok(MergeOutcome::Conflicts)),
                        Ok(false) => Ok(Err(SyncError::Git(error))),
                        Err(check_error) => Ok(Err(check_error.into())),
                    }
                }

                Err(error) => Ok(Err(error)),
            }
        })
        .await?
}

/// 在写事务内执行合并；冲突与其它失败一样直接返回错误。
///
/// 合并前重新检查已跟踪改动，避免对话框打开期间新增的修改被覆盖；`refs/` 前缀经短名保留默认合并说明。
pub async fn perform_merge(
    runner: &GitRunner,
    revision: &str,
    options: MergeOptions,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<(), SyncError> {
    let status = working_copy::load_status(runner, false, cancel.clone()).await?;

    if has_tracked_changes(&status) {
        return Err(SyncError::DirtyWorkingCopy { rebase: false });
    }

    // 先核对目标可解析为提交；再针对完整引用取出不含糊短名以生成友好的默认合并提交说明。
    let _ = references::branches::resolve(runner, revision, cancel.clone()).await?;

    let name = if revision.starts_with("refs/") {
        short_name(runner, revision, cancel.clone()).await?
    } else {
        revision.to_owned()
    };

    let mut arguments = args([
        "-c",
        "merge.autoStash=false",
        "merge",
        "--no-edit",
        "--no-autostash",
    ]);

    if options.squash {
        arguments.extend(args(["--squash", "--ff", "--no-commit"]));
    } else {
        arguments.push(
            if options.always_create_commit {
                "--no-ff"
            } else {
                "--ff"
            }
            .to_owned(),
        );
        arguments.push(
            if options.commit {
                "--commit"
            } else {
                "--no-commit"
            }
            .to_owned(),
        );
    }

    arguments.push(
        if options.verify_signatures && !options.squash {
            "--verify-signatures"
        } else {
            "--no-verify-signatures"
        }
        .to_owned(),
    );

    if options.skip_hooks {
        arguments.push("--no-verify".to_owned());
    }

    arguments.push("--end-of-options".to_owned());
    arguments.push(name);

    let op_sink = OutputSinkAdapter::adapt(sink.as_ref());

    runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            op_sink,
            cancel,
        )
        .await?;

    Ok(())
}

/// 把当前分支变基到指定提交之上；要求工作区完全干净，冲突时留下进行中的变基。
pub async fn rebase(
    runner: &GitRunner,
    onto: &str,
    skip_hooks: bool,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<(), SyncError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let outcome = async {
                let status = working_copy::load_status(&scoped, false, cancel.clone()).await?;

                if status.branch.head.is_none() || status.branch.oid.is_none() {
                    return Err(SyncError::RequiresBranch);
                }

                if !status.entries.is_empty() {
                    return Err(SyncError::DirtyWorkingCopy { rebase: true });
                }

                let target = references::branches::resolve(&scoped, onto, cancel.clone()).await?;

                rebase_current_branch(&scoped, &target, skip_hooks, sink, cancel).await
            }
            .await;

            Ok(outcome)
        })
        .await?
}

/// 把父分支的新提交并入指定本地分支（合并或变基）；非当前分支时先检出目标分支。
pub async fn update_branch(
    runner: &GitRunner,
    branch: &str,
    parent: &str,
    rebase: bool,
    options: MergeOptions,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<(), SyncError> {
    if !branch.starts_with("refs/heads/") || !parent.starts_with("refs/") || branch == parent {
        return Err(SyncError::InvalidQuery);
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let outcome = async {
                let status = working_copy::load_status(&scoped, false, cancel.clone()).await?;

                if !status.entries.is_empty() {
                    return Err(SyncError::DirtyWorkingCopy { rebase });
                }

                let target = references::branches::resolve(&scoped, parent, cancel.clone()).await?;
                let current_full = status
                    .branch
                    .head
                    .as_deref()
                    .map(|head| format!("refs/heads/{head}"));

                if current_full.as_deref() != Some(branch) {
                    references::branches::checkout(&scoped, branch, cancel.clone()).await?;
                }

                if rebase {
                    rebase_current_branch(&scoped, &target, options.skip_hooks, sink, cancel).await
                } else {
                    perform_merge(&scoped, parent, options, sink, cancel).await
                }
            }
            .await;

            Ok(outcome)
        })
        .await?
}

/// 在单个写事务内按 Fetch → Pull → Push 顺序同步当前分支与远端分支。
///
/// 任一步失败即停下并保留已完成步骤的状态；每步开始前先异步等待 `sink.on_step(step)` 完成。
pub async fn sync(
    runner: &GitRunner,
    remote: &str,
    branch: &str,
    options: SyncOptions,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<(), SyncError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let outcome = async {
                let status = working_copy::load_status(&scoped, false, cancel.clone()).await?;

                let Some(current) = status.branch.head.clone() else {
                    return Err(SyncError::RequiresBranch);
                };

                if status.branch.oid.is_none() {
                    return Err(SyncError::RequiresBranch);
                }

                // 工作区不干净时在 Fetch 之前就拒绝，给自动储藏留出介入点。
                if !status.entries.is_empty() {
                    return Err(SyncError::DirtyWorkingCopy {
                        rebase: options.rebase,
                    });
                }

                let (target_remote, target_branch) = pull_target(
                    &scoped,
                    Some(remote),
                    Some(branch),
                    &current,
                    cancel.clone(),
                )
                .await?;

                if let Some(sink_ref) = &sink {
                    sink_ref.on_step(SyncStep::Fetch).await;
                }

                let _ = fetch_locked(
                    &scoped,
                    Some(&target_remote),
                    false,
                    false,
                    false,
                    false,
                    sink.clone(),
                    cancel.clone(),
                )
                .await?;

                if let Some(sink_ref) = &sink {
                    sink_ref.on_step(SyncStep::Pull).await;
                }

                pull_locked(
                    &scoped,
                    Some(&target_remote),
                    Some(&target_branch),
                    options.rebase,
                    options.verify_signatures,
                    options.push.skip_hooks,
                    sink.clone(),
                    cancel.clone(),
                )
                .await?;

                if let Some(sink_ref) = &sink {
                    sink_ref.on_step(SyncStep::Push).await;
                }

                let destination = target_branch
                    .strip_prefix("refs/heads/")
                    .ok_or(SyncError::InvalidQuery)?;

                let _ = push_locked(
                    &scoped,
                    &current,
                    &target_remote,
                    destination,
                    false,
                    options.push,
                    None,
                    sink,
                    cancel,
                )
                .await?;

                Ok(())
            }
            .await;

            Ok(outcome)
        })
        .await?
}

/// 在持有写事务锁的前提下执行拉取（供 `pull` 与 `sync` 共用）。
#[expect(
    clippy::too_many_arguments,
    reason = "锁内拉取复用需要接收全部拉取选项与流式输出接收端"
)]
async fn pull_locked(
    scoped: &GitRunner,
    remote: Option<&str>,
    branch: Option<&str>,
    rebase: bool,
    verify_signatures: bool,
    skip_hooks: bool,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<(), SyncError> {
    let status = working_copy::load_status(scoped, false, cancel.clone()).await?;

    let Some(current) = status.branch.head.as_deref() else {
        return Err(SyncError::RequiresBranch);
    };

    if status.branch.oid.is_none() {
        return Err(SyncError::RequiresBranch);
    }

    if has_tracked_changes(&status) {
        return Err(SyncError::DirtyWorkingCopy { rebase });
    }

    let (target_remote, target_branch) =
        pull_target(scoped, remote, branch, current, cancel.clone()).await?;

    let fetched = fetch_pull_target(
        scoped,
        &target_remote,
        &target_branch,
        sink.clone(),
        cancel.clone(),
    )
    .await?;

    if !rebase {
        let options = MergeOptions {
            verify_signatures,
            skip_hooks,
            ..MergeOptions::default()
        };

        // 直接合并 `FETCH_HEAD` 以保留 Git 默认的 “Merge branch '<分支>' of <地址>” 提交说明。
        return perform_merge(scoped, "FETCH_HEAD", options, sink, cancel).await;
    }

    // 变基没有 merge 的签名校验参数，因此先单独验证取回的提交再执行变基。
    if verify_signatures {
        let op_sink = OutputSinkAdapter::adapt(sink.as_ref());

        scoped
            .execute(
                &["verify-commit".to_owned(), fetched.clone()],
                None,
                &GitExecutionOptions::default(),
                op_sink,
                cancel.clone(),
            )
            .await?;
    }

    rebase_current_branch(scoped, &fetched, skip_hooks, sink, cancel).await
}

/// 执行无降级包装的 `merge-tree` 合并预览查询。
async fn preview_merge_inner(
    runner: &GitRunner,
    revision: &str,
    cancel: CancelToken,
) -> Result<MergePreview, SyncError> {
    let head = references::branches::resolve(runner, "HEAD", cancel.clone()).await?;
    let target = references::branches::resolve(runner, revision, cancel.clone()).await?;

    let ancestor = runner
        .execute(
            &args(["merge-base", "--is-ancestor", &target, &head]),
            None,
            &GitExecutionOptions {
                accepted_exit_codes: vec![0, 1],
                ..GitExecutionOptions::default()
            },
            None,
            cancel.clone(),
        )
        .await?;

    if ancestor.exit_code() == Some(0) {
        return Ok(MergePreview::Unchanged);
    }

    let result = runner
        .execute(
            &args([
                "merge-tree",
                "--write-tree",
                "--name-only",
                "-z",
                "--no-messages",
                &head,
                &target,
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

    let mut fields = result
        .stdout
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| String::from_utf8_lossy(field).into_owned());

    let Some(tree) = fields.next() else {
        return Err(SyncError::MalformedOutput("merge-tree".to_owned()));
    };

    if !is_valid_object_id(&tree) {
        return Err(SyncError::MalformedOutput("merge-tree".to_owned()));
    }

    if result.exit_code() == Some(0) {
        Ok(MergePreview::Clean)
    } else {
        Ok(MergePreview::Conflicts(fields.collect()))
    }
}

/// 取出完整引用的不含糊短名（如 `feature`、`origin/main`），避免默认合并说明带 `refs/heads/`。
async fn short_name(
    runner: &GitRunner,
    reference: &str,
    cancel: CancelToken,
) -> Result<String, SyncError> {
    let output = runner
        .run(
            &args(["rev-parse", "--abbrev-ref", reference]),
            None,
            cancel,
        )
        .await?;

    let text = String::from_utf8_lossy(&output);
    let name = text.trim_matches(['\r', '\n']);

    if name.is_empty() {
        Ok(reference.to_owned())
    } else {
        Ok(name.to_owned())
    }
}

/// 把当前分支变基到目标提交上；禁用自动储藏与编辑器，按选择控制钩子。
async fn rebase_current_branch(
    runner: &GitRunner,
    target: &str,
    skip_hooks: bool,
    sink: Option<Arc<dyn SyncEventSink>>,
    cancel: CancelToken,
) -> Result<(), SyncError> {
    let op_sink = OutputSinkAdapter::adapt(sink.as_ref());

    let arguments = args([
        "-c",
        "core.editor=:",
        "-c",
        "rebase.autoStash=false",
        "rebase",
        "--merge",
        "--no-autostash",
        "--no-rebase-merges",
        "--no-update-refs",
        if skip_hooks {
            "--no-verify"
        } else {
            "--verify"
        },
        target,
    ]);

    runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            op_sink,
            cancel,
        )
        .await?;

    Ok(())
}

/// 判断工作区是否存在已跟踪改动或冲突；未跟踪与被忽略文件不算。
fn has_tracked_changes(status: &WorkingCopyStatus) -> bool {
    status.entries.iter().any(|entry| {
        matches!(
            entry.kind,
            StatusEntryKind::Tracked | StatusEntryKind::Conflicted
        )
    })
}
