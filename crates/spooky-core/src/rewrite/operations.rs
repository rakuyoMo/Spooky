//! 反转、摘取、重置、检出、变基到别处及交互式变基计划与执行的异步 Git 服务操作。

use std::collections::HashSet;
use std::sync::Arc;

use crate::git::{
    GitExecutionError, GitExecutionOptions, GitOperationSink, GitRunner, LOG_OPTIONS,
    is_valid_object_id,
};
use crate::history::{HISTORY_COMMIT_FORMAT, HistoryCommit, parse_history_commits};
use crate::references::branches;
use crate::runtime::CancelToken;
use crate::stash::PATCH_OPTIONS;
use crate::working_copy::state_files;

use super::editor::{
    LocalRewriteEditorSession, RemoteRewriteEditorSession, RewriteEditorSpec,
    build_rebase_arguments,
};
use super::plan::{
    build_instructions, check_preconditions, normalize_action, oldest_autosquash_target,
    parse_containing_references, selection_of,
};
use super::{
    CheckoutTarget, PickOptions, ResetMode, RewriteAction, RewriteError, RewriteImpact, RewritePlan,
};

/// 校验提交标识必须是长度 ≥ 4 的十六进制对象哈希，拒绝空列表、选项与修订表达式。
pub fn validate_commits(commits: &[String]) -> Result<(), RewriteError> {
    if commits.is_empty() || !commits.iter().all(|id| is_valid_object_id(id)) {
        return Err(RewriteError::InvalidQuery);
    }

    Ok(())
}

/// 按给定顺序读取提交的元信息，供对话框显示标题与判断合并提交。
pub async fn commits(
    runner: &GitRunner,
    ids: &[String],
    cancel: CancelToken,
) -> Result<Vec<HistoryCommit>, RewriteError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    validate_commits(ids)?;

    let mut arguments: Vec<String> = LOG_OPTIONS.iter().map(|opt| (*opt).to_owned()).collect();
    arguments.extend([
        "log".to_owned(),
        "--no-color".to_owned(),
        "--no-decorate".to_owned(),
        "--no-patch".to_owned(),
        "--no-walk=unsorted".to_owned(),
        "-z".to_owned(),
        HISTORY_COMMIT_FORMAT.to_owned(),
    ]);
    arguments.extend(ids.iter().cloned());

    let output = runner.run(&arguments, None, cancel).await?;
    Ok(parse_history_commits(&output)?)
}

/// 在当前 HEAD 上生成抵消所给提交的提交；多个提交按给定顺序反转。
pub async fn revert(
    runner: &GitRunner,
    commits: &[String],
    options: PickOptions,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), RewriteError> {
    validate_commits(commits)?;

    let mut arguments = vec![
        "-c".to_owned(),
        "core.trustctime=false".to_owned(),
        "revert".to_owned(),
        "--no-edit".to_owned(),
    ];

    if let Some(mainline) = options.mainline {
        arguments.push("--mainline".to_owned());
        arguments.push(mainline.to_string());
    }

    if !options.commit {
        arguments.push("--no-commit".to_owned());
    }

    arguments.extend(commits.iter().cloned());

    runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    Ok(())
}

/// 把所给提交的改动按给定顺序应用到当前 HEAD。
pub async fn cherry_pick(
    runner: &GitRunner,
    commits: &[String],
    options: PickOptions,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), RewriteError> {
    validate_commits(commits)?;

    let mut arguments = vec![
        "-c".to_owned(),
        "core.trustctime=false".to_owned(),
        "cherry-pick".to_owned(),
    ];

    if let Some(mainline) = options.mainline {
        arguments.push("--mainline".to_owned());
        arguments.push(mainline.to_string());
    }

    if !options.commit {
        arguments.push("--no-commit".to_owned());
    } else if options.fast_forward {
        arguments.push("--ff".to_owned());
    }

    arguments.extend(commits.iter().cloned());

    runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    Ok(())
}

/// 只把一个提交里单个文件的改动套用到工作区，不改暂存区；空补丁返回 `WorkingCopyInvalidSelection`。
pub async fn cherry_pick_file(
    runner: &GitRunner,
    path: &str,
    original_path: Option<&str>,
    commit: &str,
    cancel: CancelToken,
) -> Result<(), RewriteError> {
    validate_commits(&[commit.to_owned()])?;

    let mut arguments = vec![
        "--literal-pathspecs".to_owned(),
        "show".to_owned(),
        "--format=".to_owned(),
        "--diff-merges=first-parent".to_owned(),
        "-M".to_owned(),
    ];
    arguments.extend(PATCH_OPTIONS.iter().map(|opt| (*opt).to_owned()));
    arguments.push(commit.to_owned());
    arguments.push("--".to_owned());
    arguments.push(path.to_owned());

    if let Some(orig) = original_path {
        arguments.push(orig.to_owned());
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let patch = scoped.run(&arguments, None, cancel.clone()).await?;

            if patch.is_empty() {
                return Ok(Err(RewriteError::WorkingCopyInvalidSelection));
            }

            let apply_args = vec![
                "apply".to_owned(),
                "--whitespace=nowarn".to_owned(),
                "-".to_owned(),
            ];

            scoped.run(&apply_args, Some(&patch), cancel).await?;
            Ok(Ok(()))
        })
        .await?
}

/// 把 HEAD 重置到指定版本；先在写事务内解析提交，末尾 `--` 阻止把提交误当作路径。
pub async fn reset(
    runner: &GitRunner,
    revision: &str,
    mode: ResetMode,
    cancel: CancelToken,
) -> Result<(), RewriteError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let commit = match resolve(&scoped, revision, cancel.clone()).await {
                Ok(id) => id,
                Err(err) => return Ok(Err(err)),
            };

            let arguments = vec![
                "reset".to_owned(),
                "-q".to_owned(),
                format!("--{}", mode.as_str()),
                commit,
                "--".to_owned(),
            ];

            scoped.run(&arguments, None, cancel).await?;
            Ok(Ok(()))
        })
        .await?
}

/// 查询重置到指定版本后离开当前分支的提交（从新到旧，最多 `limit` 个）。
pub async fn commits_leaving(
    runner: &GitRunner,
    revision: &str,
    limit: usize,
    cancel: CancelToken,
) -> Result<Vec<HistoryCommit>, RewriteError> {
    let commit = resolve(runner, revision, cancel.clone()).await?;
    commits_leaving_resolved(runner, &commit, limit, cancel).await
}

/// 判断检出的去向：已存在的本地分支或分支名返回 `Branch`，其余版本解析为提交后分离 HEAD。
pub async fn checkout_target(
    runner: &GitRunner,
    revision: &str,
    cancel: CancelToken,
) -> Result<CheckoutTarget, RewriteError> {
    let reference = if revision.starts_with("refs/heads/") {
        revision.to_owned()
    } else {
        format!("refs/heads/{revision}")
    };

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1, 128],
        ..GitExecutionOptions::default()
    };

    let branch = runner
        .execute(
            &[
                "rev-parse".to_owned(),
                "--verify".to_owned(),
                "--quiet".to_owned(),
                "--end-of-options".to_owned(),
                reference.clone(),
            ],
            None,
            &options,
            None,
            cancel.clone(),
        )
        .await?;

    if branch.exit_code() == Some(0) {
        return Ok(CheckoutTarget::Branch(reference));
    }

    Ok(CheckoutTarget::Detached(
        resolve(runner, revision, cancel).await?,
    ))
}

/// 检出任意版本：本地分支照常切换，其余版本分离 HEAD；判断与切换在同一写事务内完成。
pub async fn checkout(
    runner: &GitRunner,
    revision: &str,
    cancel: CancelToken,
) -> Result<(), RewriteError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let target = match checkout_target(&scoped, revision, cancel.clone()).await {
                Ok(target) => target,
                Err(err) => return Ok(Err(err)),
            };

            match target {
                CheckoutTarget::Branch(reference) => {
                    if let Err(err) = branches::checkout(&scoped, &reference, cancel).await {
                        return Ok(Err(err.into()));
                    }
                }

                CheckoutTarget::Detached(commit) => {
                    scoped
                        .run(
                            &["switch".to_owned(), "--detach".to_owned(), commit],
                            None,
                            cancel,
                        )
                        .await?;
                }
            }

            Ok(Ok(()))
        })
        .await?
}

/// 把当前分支上不在 `from` 里的提交重放到 `onto` 之上（`rebase --onto`）。
pub async fn rebase(
    runner: &GitRunner,
    onto: &str,
    from: &str,
    skip_hooks: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), RewriteError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let (onto_id, upstream_id) = match tokio::try_join!(
                resolve(&scoped, onto, cancel.clone()),
                resolve(&scoped, from, cancel.clone()),
            ) {
                Ok(pair) => pair,
                Err(err) => return Ok(Err(err)),
            };

            let mut arguments = vec![
                "-c".to_owned(),
                "core.trustctime=false".to_owned(),
                "-c".to_owned(),
                "core.editor=:".to_owned(),
                "rebase".to_owned(),
                "--no-autostash".to_owned(),
                "--no-autosquash".to_owned(),
            ];

            if skip_hooks {
                arguments.push("--no-verify".to_owned());
            }

            arguments.extend(["--onto".to_owned(), onto_id, upstream_id]);

            scoped
                .execute(
                    &arguments,
                    None,
                    &GitExecutionOptions::default(),
                    sink,
                    cancel,
                )
                .await?;

            Ok(Ok(()))
        })
        .await?
}

/// 预览变基到别处会移动的提交（`from` 之后、HEAD 之前），并标出已推送与已并入其它分支的提交。
pub async fn rebase_preview(
    runner: &GitRunner,
    from: &str,
    limit: usize,
    cancel: CancelToken,
) -> Result<RewriteImpact, RewriteError> {
    let base = resolve(runner, from, cancel.clone()).await?;
    let leaving = commits_leaving_resolved(runner, &base, limit, cancel.clone()).await?;
    let reversed: Vec<HistoryCommit> = leaving.iter().cloned().rev().collect();
    let (pushed, merged) = impact(runner, &reversed, Some(&base), cancel).await?;

    Ok(RewriteImpact {
        commits: leaving,
        pushed,
        merged,
    })
}

/// 读取会被改写的范围、校验前提条件并生成包含影响分析与 todo 的 `RewritePlan`。
pub async fn plan(
    runner: &GitRunner,
    action: &RewriteAction,
    cancel: CancelToken,
) -> Result<RewritePlan, RewriteError> {
    let requested = selection_of(action);

    // 非 Autosquash 动作有明确选区，可并发解析 HEAD 与读取选区提交详情。
    let (head, loaded_commits) = if requested.is_empty() {
        (resolve(runner, "HEAD", cancel.clone()).await?, Vec::new())
    } else {
        tokio::try_join!(
            resolve(runner, "HEAD", cancel.clone()),
            commits(runner, &requested, cancel.clone()),
        )?
    };

    let selection: Vec<String> = loaded_commits
        .iter()
        .map(|commit| commit.id.clone())
        .collect();

    let unique: HashSet<&str> = selection.iter().map(String::as_str).collect();

    // 重复的提交会让读回列表变短，导致与动作里的位置对不上。
    if selection.len() != requested.len() || unique.len() != selection.len() {
        return Err(RewriteError::InvalidSelection);
    }

    let normalized = normalize_action(action, &selection);
    let oldest = oldest_commit(runner, &normalized, &selection, cancel.clone()).await?;

    // 除 Autosquash 外，最旧提交已在选区列表内，直接复用已读出的提交元信息。
    let start = if let Some(found) = loaded_commits
        .into_iter()
        .find(|commit| commit.id == oldest)
    {
        found
    } else {
        let Some(found) = commits(runner, &[oldest], cancel.clone())
            .await?
            .into_iter()
            .next()
        else {
            return Err(RewriteError::MergeCommitsInRange);
        };

        found
    };

    if start.parents.len() > 1 {
        return Err(RewriteError::MergeCommitsInRange);
    }

    let base = start.parents.first().cloned();
    let range = range_commits(runner, base.as_deref(), cancel.clone()).await?;

    if !range.iter().all(|commit| commit.parents.len() <= 1) {
        return Err(RewriteError::MergeCommitsInRange);
    }

    let range_ids: HashSet<&str> = range.iter().map(|commit| commit.id.as_str()).collect();

    if !selection.iter().all(|id| range_ids.contains(id.as_str())) {
        return Err(RewriteError::NotInHead);
    }

    check_preconditions(&normalized, &range)?;
    let instructions = build_instructions(&normalized, &range)?;

    let onto_future = async {
        if let RewriteAction::Rebase { onto: target, .. } = &normalized {
            Ok(Some(resolve(runner, target, cancel.clone()).await?))
        } else {
            Ok(None)
        }
    };

    let ((pushed, merged), onto) = tokio::try_join!(
        impact(runner, &range, base.as_deref(), cancel.clone()),
        onto_future,
    )?;

    Ok(RewritePlan {
        action: normalized,
        head,
        base,
        onto,
        commits: range,
        instructions,
        pushed,
        merged,
    })
}

/// 按计划在写事务内执行交互式变基；HEAD 变化或 Git todo 序列不一致时不改写任何提交。
pub async fn perform(
    runner: &GitRunner,
    plan: &RewritePlan,
    skip_hooks: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), RewriteError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let current_head = match resolve(&scoped, "HEAD", cancel.clone()).await {
                Ok(id) => id,
                Err(err) => return Ok(Err(err)),
            };

            if current_head != plan.head {
                return Ok(Err(RewriteError::SequenceChanged(None)));
            }

            let spec = RewriteEditorSpec::from_plan(plan);

            let exec_result = if let Some(remote) = scoped.remote() {
                let tx_id = scoped.active_remote_transaction_id();

                let editor_session =
                    match RemoteRewriteEditorSession::create(remote, tx_id, &spec, cancel.clone())
                        .await
                    {
                        Ok(session) => session,
                        Err(err) => return Ok(Err(err.into())),
                    };

                let arguments = build_rebase_arguments(
                    plan,
                    skip_hooks,
                    editor_session.sequence_editor(),
                    editor_session.message_editor(),
                );

                let outcome = scoped
                    .execute(
                        &arguments,
                        None,
                        &GitExecutionOptions::default(),
                        sink,
                        cancel.clone(),
                    )
                    .await;

                editor_session.cleanup().await;
                outcome
            } else {
                let settings = scoped.effective_local_settings();

                let editor_session = match LocalRewriteEditorSession::create(
                    settings.callback_executable.as_deref(),
                    &spec,
                ) {
                    Ok(session) => session,
                    Err(err) => return Ok(Err(err.into())),
                };

                let arguments = build_rebase_arguments(
                    plan,
                    skip_hooks,
                    editor_session.sequence_editor(),
                    editor_session.message_editor(),
                );

                scoped
                    .execute_with_local_env(
                        &arguments,
                        None,
                        &GitExecutionOptions::default(),
                        editor_session.extra_env(),
                        sink,
                        cancel.clone(),
                    )
                    .await
            };

            if let Err(err) = exec_result {
                if let GitExecutionError::Git(git_err) = &err
                    && RewritePlan::is_sequence_change(&git_err.result)
                {
                    return Ok(Err(RewriteError::SequenceChanged(Some(
                        git_err.result.clone(),
                    ))));
                }

                return Ok(Err(err.into()));
            }

            if matches!(plan.action, RewriteAction::Edit(_))
                && let Err(err) = reopen_edited_commit(&scoped, cancel).await
            {
                return Ok(Err(err));
            }

            Ok(Ok(()))
        })
        .await?
}

/// 计划执行完后，返回改写信息的提交或压缩合成提交的新哈希；其余动作返回 `None`。
pub async fn rewritten_commit(
    runner: &GitRunner,
    plan: &RewritePlan,
    cancel: CancelToken,
) -> Result<Option<String>, RewriteError> {
    let focus = match &plan.action {
        RewriteAction::Reword { commit, .. } => plan
            .instructions
            .iter()
            .position(|inst| inst.commit == *commit),

        RewriteAction::Squash { .. } => plan
            .instructions
            .iter()
            .position(|inst| inst.command == super::RebaseInstructionCommand::Squash)
            .and_then(|idx| idx.checked_sub(1)),

        _ => None,
    };

    let Some(focus) = focus else {
        return Ok(None);
    };

    let producing_count = plan.instructions[..=focus]
        .iter()
        .filter(|inst| {
            !matches!(
                inst.command,
                super::RebaseInstructionCommand::Squash
                    | super::RebaseInstructionCommand::Fixup
                    | super::RebaseInstructionCommand::Drop
            )
        })
        .count();

    let Some(position) = producing_count.checked_sub(1) else {
        return Ok(None);
    };

    let range = match &plan.base {
        Some(base) => format!("{base}..HEAD"),
        None => "HEAD".to_owned(),
    };

    let output = runner
        .run(
            &[
                "rev-list".to_owned(),
                "--first-parent".to_owned(),
                "--reverse".to_owned(),
                range,
                "--".to_owned(),
            ],
            None,
            cancel,
        )
        .await?;

    let text = String::from_utf8_lossy(&output);

    let commits: Vec<&str> = text
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();

    Ok(commits.get(position).map(|id| (*id).to_owned()))
}

/// 把任意版本表达式解析成完整提交哈希；`--end-of-options` 阻止输入被当作 Git 选项。
pub async fn resolve(
    runner: &GitRunner,
    revision: &str,
    cancel: CancelToken,
) -> Result<String, RewriteError> {
    Ok(branches::resolve(runner, revision, cancel).await?)
}

/// 按已解析的提交哈希查询离开当前分支的提交（从新到旧，最多 `limit` 个）。
async fn commits_leaving_resolved(
    runner: &GitRunner,
    commit_id: &str,
    limit: usize,
    cancel: CancelToken,
) -> Result<Vec<HistoryCommit>, RewriteError> {
    let mut arguments: Vec<String> = LOG_OPTIONS.iter().map(|opt| (*opt).to_owned()).collect();
    arguments.extend([
        "log".to_owned(),
        "--no-color".to_owned(),
        "--no-decorate".to_owned(),
        "--no-patch".to_owned(),
        "--topo-order".to_owned(),
        "-z".to_owned(),
        format!("--max-count={limit}"),
        HISTORY_COMMIT_FORMAT.to_owned(),
        "HEAD".to_owned(),
        format!("^{commit_id}"),
        "--".to_owned(),
    ]);

    let output = runner.run(&arguments, None, cancel).await?;
    Ok(parse_history_commits(&output)?)
}

/// 计算范围里已在上游分支与已并入其它分支的提交哈希集合。
async fn impact(
    runner: &GitRunner,
    range: &[HistoryCommit],
    base: Option<&str>,
    cancel: CancelToken,
) -> Result<(HashSet<String>, HashSet<String>), RewriteError> {
    let Some(oldest) = range.first() else {
        return Ok((HashSet::new(), HashSet::new()));
    };

    let output = runner
        .run(
            &[
                "for-each-ref".to_owned(),
                "--format=%(refname)%00%(upstream)%00%(symref)%00%(HEAD)".to_owned(),
                "--contains".to_owned(),
                oldest.id.clone(),
                "refs/heads".to_owned(),
                "refs/remotes".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await?;

    let references = parse_containing_references(&output)?;
    let current = references.iter().find(|reference| reference.is_head);

    let upstream = current.and_then(|head| {
        references
            .iter()
            .find(|reference| reference.name == head.upstream)
            .map(|reference| reference.name.clone())
    });

    // 远端 HEAD 只是指向默认远端分支的符号引用，不单独计入其它分支。
    let others: Vec<String> = references
        .iter()
        .filter(|reference| {
            !reference.is_symbolic
                && current.is_none_or(|head| reference.name != head.name)
                && upstream.as_deref() != Some(reference.name.as_str())
        })
        .map(|reference| reference.name.clone())
        .collect();

    let ids: HashSet<String> = range.iter().map(|commit| commit.id.clone()).collect();

    let pushed_future = async {
        match &upstream {
            Some(name) => {
                let missing =
                    unreachable(runner, std::slice::from_ref(name), base, cancel.clone()).await?;
                Ok(ids.difference(&missing).cloned().collect())
            }

            None => Ok(HashSet::new()),
        }
    };

    let merged_future = async {
        if others.is_empty() {
            Ok(HashSet::new())
        } else {
            let missing = unreachable(runner, &others, base, cancel.clone()).await?;
            Ok(ids.difference(&missing).cloned().collect())
        }
    };

    tokio::try_join!(pushed_future, merged_future)
}

/// 求出范围里从给定引用集合够不到的提交；修订经标准输入传入以规避参数长度限制。
async fn unreachable(
    runner: &GitRunner,
    references: &[String],
    base: Option<&str>,
    cancel: CancelToken,
) -> Result<HashSet<String>, RewriteError> {
    let mut revisions = vec!["HEAD".to_owned()];

    if let Some(base_id) = base {
        revisions.push(format!("^{base_id}"));
    }

    for reference in references {
        revisions.push(format!("^{reference}"));
    }

    let mut payload = revisions.join("\n");
    payload.push('\n');

    let output = runner
        .run(
            &["rev-list".to_owned(), "--stdin".to_owned()],
            Some(payload.as_bytes()),
            cancel,
        )
        .await?;

    let text = String::from_utf8_lossy(&output);

    Ok(text
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
        .collect())
}

/// 确定范围里最旧的提交：所选提交位于同一条历史线上时，它们的公共祖先即为其中最旧者。
async fn oldest_commit(
    runner: &GitRunner,
    action: &RewriteAction,
    selection: &[String],
    cancel: CancelToken,
) -> Result<String, RewriteError> {
    if matches!(action, RewriteAction::Autosquash) {
        return autosquash_oldest(runner, cancel).await;
    }

    let Some(first) = selection.first() else {
        return Err(RewriteError::InvalidSelection);
    };

    if selection.len() == 1 {
        return Ok(first.clone());
    }

    let mut arguments = vec!["merge-base".to_owned(), "--octopus".to_owned()];
    arguments.extend(selection.iter().cloned());

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner
        .execute(&arguments, None, &options, None, cancel)
        .await?;

    let oldest = String::from_utf8_lossy(&result.stdout).trim().to_owned();

    if !selection.iter().any(|id| id == &oldest) {
        return Err(RewriteError::NotInHead);
    }

    Ok(oldest)
}

/// 从 HEAD 往回最多 1000 个提交里寻找带标记提交的目标里最旧的一个。
async fn autosquash_oldest(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<String, RewriteError> {
    let mut arguments: Vec<String> = LOG_OPTIONS.iter().map(|opt| (*opt).to_owned()).collect();
    arguments.extend([
        "log".to_owned(),
        "--no-color".to_owned(),
        "--no-decorate".to_owned(),
        "--no-patch".to_owned(),
        "--topo-order".to_owned(),
        "-z".to_owned(),
        "--max-count=1000".to_owned(),
        HISTORY_COMMIT_FORMAT.to_owned(),
        "HEAD".to_owned(),
        "--".to_owned(),
    ]);

    let output = runner.run(&arguments, None, cancel).await?;
    let history = parse_history_commits(&output)?;

    let Some(oldest_index) = oldest_autosquash_target(&history) else {
        return Err(RewriteError::NothingToAutosquash);
    };

    Ok(history[oldest_index].id.clone())
}

/// 查询上游之后到 HEAD 的提交（从旧到新排列）；上游为 `None` 时返回 HEAD 的全部历史。
async fn range_commits(
    runner: &GitRunner,
    base: Option<&str>,
    cancel: CancelToken,
) -> Result<Vec<HistoryCommit>, RewriteError> {
    let spec = match base {
        Some(base_id) => format!("{base_id}..HEAD"),
        None => "HEAD".to_owned(),
    };

    let mut arguments: Vec<String> = LOG_OPTIONS.iter().map(|opt| (*opt).to_owned()).collect();
    arguments.extend([
        "log".to_owned(),
        "--no-color".to_owned(),
        "--no-decorate".to_owned(),
        "--no-patch".to_owned(),
        "--topo-order".to_owned(),
        "--reverse".to_owned(),
        "-z".to_owned(),
        HISTORY_COMMIT_FORMAT.to_owned(),
        spec,
        "--".to_owned(),
    ]);

    let output = runner.run(&arguments, None, cancel).await?;
    Ok(parse_history_commits(&output)?)
}

/// 停在 edit 上之后撤下这个提交，让它的改动回到工作区；未停在 edit 上时不做任何事。
async fn reopen_edited_commit(runner: &GitRunner, cancel: CancelToken) -> Result<(), RewriteError> {
    let state = state_files(runner, &["rebase-merge/amend"], cancel.clone()).await?;

    if state
        .get("rebase-merge/amend")
        .and_then(Option::as_ref)
        .is_none()
    {
        return Ok(());
    }

    runner
        .run(
            &[
                "reset".to_owned(),
                "-q".to_owned(),
                "HEAD^".to_owned(),
                "--".to_owned(),
            ],
            None,
            cancel,
        )
        .await?;

    Ok(())
}
