//! 仓库状态快照捕获、完整恢复、储藏后恢复及停顿操作放弃逻辑。

use std::collections::{BTreeMap, BTreeSet};

use crate::files::{RepositoryFileError, RepositoryFiles};
use crate::git::{GitExecutionOptions, GitRunner, TrashedItem, is_valid_object_id};
use crate::runtime::CancelToken;
use crate::working_copy::{
    OPERATION_STATE_FILES, OperationProgress, RepositoryOperationState, StatusEntryKind, finish,
    load_status, state_files,
};

use super::{
    BranchSetting, REFERENCE_FORMAT, RepositoryState, STASH_FORMAT, StashRecord, UndoError, files,
    parse_branch_settings, parse_references, parse_stashes,
};

/// 记下当前状态；有进行中的操作或未解决的冲突时拒绝，这时的状态不能安全恢复。
pub async fn capture(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<RepositoryState, UndoError> {
    let refs_args = vec![
        "for-each-ref".to_owned(),
        REFERENCE_FORMAT.to_owned(),
        "refs/heads".to_owned(),
        "refs/tags".to_owned(),
        "refs/stash".to_owned(),
    ];

    // 四项只读查询互不依赖，并发执行。
    let (status, refs_output, state_file_map, settings) = tokio::try_join!(
        async {
            load_status(runner, false, cancel.clone())
                .await
                .map_err(UndoError::from)
        },
        async {
            runner
                .run(&refs_args, None, cancel.clone())
                .await
                .map_err(UndoError::from)
        },
        async {
            state_files(runner, &OPERATION_STATE_FILES, cancel.clone())
                .await
                .map_err(UndoError::from)
        },
        branch_settings(runner, cancel.clone()),
    )?;

    let parsed = parse_references(&refs_output)?;

    if OperationProgress::from_files(&state_file_map, status.branch.oid.as_deref()).is_some() {
        return Err(UndoError::OperationInProgress);
    }

    if status
        .entries
        .iter()
        .any(|entry| entry.kind == StatusEntryKind::Conflicted)
    {
        return Err(UndoError::UnresolvedConflicts);
    }

    // 只有已跟踪文件在工作区里还有未暂存的改动时，工作区才与索引不同。
    let dirty = status
        .entries
        .iter()
        .any(|entry| entry.kind == StatusEntryKind::Tracked && entry.unstaged.is_some());

    let stash_future = async {
        if parsed.has_stash {
            stash_list(runner, cancel.clone()).await
        } else {
            Ok(Vec::new())
        }
    };

    let trees_future = async {
        let index = object_id(runner, &["write-tree".to_owned()], cancel.clone()).await?;

        let worktree = if dirty {
            worktree_tree(runner, &index, cancel.clone()).await?
        } else {
            index.clone()
        };

        Ok::<_, UndoError>((index, worktree))
    };

    // 储藏列表读取与写索引树 / 工作区树互不依赖，并发执行。
    let (stashes, (index, worktree)) = tokio::try_join!(stash_future, trees_future)?;

    Ok(RepositoryState {
        head_branch: status.branch.head.map(|head| format!("refs/heads/{head}")),
        head: status.branch.oid,
        references: parsed.references,
        peeled_references: parsed.peeled,
        branch_settings: settings,
        stashes,
        index,
        worktree,
        entries: status.entries,
    })
}

/// 把仓库从 `expected` 恢复成 `target`：先完整核对现状仍是 `expected`，不一致时不做任何改动。
///
/// 操作移进废纸篓的文件不靠快照恢复：撤销时从废纸篓移回原处，重做时重新移进废纸篓，新的位置记进当前的 `TrashLog`。
pub async fn restore(
    runner: &GitRunner,
    target: &RepositoryState,
    expected: &RepositoryState,
    message: &str,
    putting_back: &[TrashedItem],
    trashing: &[TrashedItem],
    cancel: CancelToken,
) -> Result<(), UndoError> {
    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(restore_locked(
                &tx,
                target,
                expected,
                message,
                putting_back,
                trashing,
                None,
                cancel,
            )
            .await)
        })
        .await?
}

/// 先把已跟踪文件的本地改动储藏起来，再恢复成 `target`；新储藏留在储藏列表的最前面。撤销重置时使用。
///
/// 储藏前仓库必须仍是 `expected`；储藏后按储藏后的状态核对，恢复时保留新储藏。
pub async fn restore_stashing(
    runner: &GitRunner,
    target: &RepositoryState,
    expected: &RepositoryState,
    message: &str,
    stash_message: &str,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(
                restore_stashing_locked(&tx, target, expected, message, stash_message, cancel)
                    .await,
            )
        })
        .await?
}

/// 只判断能否从 `current` 恢复到 `target`，不改动仓库；未跟踪文件找不回内容时返回 `false`。
pub async fn can_restore(
    runner: &GitRunner,
    target: &RepositoryState,
    current: &RepositoryState,
    trashed: &[TrashedItem],
    cancel: CancelToken,
) -> Result<bool, UndoError> {
    match files::plan(runner, current, target, trashed, cancel).await {
        Ok(_) => Ok(true),
        Err(UndoError::UntrackedFiles) => Ok(false),
        Err(error) => Err(error),
    }
}

/// 停在待解决冲突上的合并或反转；没有进行中的操作、是别的操作或没有冲突时为 `None`。
///
/// 这两种操作停下后，撤销就是放弃它，仓库回到操作前。
pub async fn stopped_operation(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Option<RepositoryOperationState>, UndoError> {
    let (status, file_map) = tokio::try_join!(
        async {
            load_status(runner, false, cancel.clone())
                .await
                .map_err(UndoError::from)
        },
        async {
            state_files(runner, &OPERATION_STATE_FILES, cancel.clone())
                .await
                .map_err(UndoError::from)
        },
    )?;

    let Some(progress) = OperationProgress::from_files(&file_map, status.branch.oid.as_deref())
    else {
        return Ok(None);
    };

    if !matches!(
        progress.state,
        RepositoryOperationState::Merge | RepositoryOperationState::Revert
    ) {
        return Ok(None);
    }

    if !status
        .entries
        .iter()
        .any(|entry| entry.kind == StatusEntryKind::Conflicted)
    {
        return Ok(None);
    }

    Ok(Some(progress.state))
}

/// 放弃停下的合并或反转；冲突已解决了一部分时同样放弃。
///
/// 已没有进行中的操作或换成了别的操作时返回 `UndoError::RepositoryChanged`，不做任何改动。
pub async fn abort(
    runner: &GitRunner,
    operation: RepositoryOperationState,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(abort_locked(&tx, operation, cancel).await)
        })
        .await?
}

/// 仓库配置里各分支段的全部项：按分支名排列，同一分支的项按配置文件中的顺序。
///
/// 恢复时整段重写的分支段会移到配置文件末尾，所以分支段之间的先后不算状态的一部分。
pub async fn branch_settings(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<BranchSetting>, UndoError> {
    // 只读仓库自己的配置文件；没有分支段时 config 以 1 退出。
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let output = runner
        .execute(
            &[
                "config".to_owned(),
                "-z".to_owned(),
                "--local".to_owned(),
                "--get-regexp".to_owned(),
                r"^branch\..+\.".to_owned(),
            ],
            None,
            &options,
            None,
            cancel,
        )
        .await?;

    let mut sections: BTreeMap<String, Vec<BranchSetting>> = BTreeMap::new();

    for setting in parse_branch_settings(&output.stdout)? {
        sections
            .entry(setting.branch.clone())
            .or_default()
            .push(setting);
    }

    Ok(sections.into_values().flatten().collect())
}

/// 内容有变化的分支段整段换掉：先删掉现有的段，再按目标的顺序逐项写回；只改仓库自己的配置文件。
///
/// 只写键不写值的项写回为 `true`，Git 对布尔项按同样的意思读取。
pub async fn restore_branch_settings(
    runner: &GitRunner,
    current: &[BranchSetting],
    target: &[BranchSetting],
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let now = group_branch_settings(current);
    let wanted = group_branch_settings(target);

    let mut branches: BTreeSet<&str> = now.keys().copied().collect();
    branches.extend(wanted.keys().copied());

    let changed: Vec<&str> = branches
        .into_iter()
        .filter(|branch| now.get(branch) != wanted.get(branch))
        .collect();

    if changed.is_empty() {
        return Ok(());
    }

    let current_owned = current.to_vec();
    let target_owned = target.to_vec();

    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(restore_branch_settings_locked(&tx, &current_owned, &target_owned, cancel).await)
        })
        .await?
}

/// 执行只输出一个对象哈希的命令。
pub async fn object_id(
    runner: &GitRunner,
    arguments: &[String],
    cancel: CancelToken,
) -> Result<String, UndoError> {
    let output = runner.run(arguments, None, cancel).await?;
    let text = String::from_utf8_lossy(&output);
    let value = text.trim();

    if !is_valid_object_id(value) {
        let context = arguments.first().cloned().unwrap_or_default();
        return Err(UndoError::MalformedOutput(context));
    }

    Ok(value.to_owned())
}

/// 在写事务锁内按原顺序执行完整状态恢复；传入 `precaptured` 时直接复用刚捕获的现状，免除重复扫描。
#[allow(clippy::too_many_arguments)]
async fn restore_locked(
    tx: &GitRunner,
    target: &RepositoryState,
    expected: &RepositoryState,
    message: &str,
    putting_back: &[TrashedItem],
    trashing: &[TrashedItem],
    precaptured: Option<RepositoryState>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let current = match precaptured {
        Some(state) => state,
        None => capture(tx, cancel.clone()).await?,
    };

    if current != *expected {
        return Err(UndoError::RepositoryChanged);
    }

    let mut all_trashed = Vec::with_capacity(putting_back.len() + trashing.len());
    all_trashed.extend_from_slice(putting_back);
    all_trashed.extend_from_slice(trashing);

    // 未跟踪文件规划与隐藏改动检查均为只读操作，并发执行后再按原顺序校验错误优先级。
    let (plan_result, hidden_result) = tokio::join!(
        files::plan(tx, &current, target, &all_trashed, cancel.clone()),
        files::check_hidden_changes(tx, cancel.clone()),
    );

    let plan = plan_result?;
    hidden_result?;

    // 废纸篓里的文件先移回原处，要重新移进废纸篓的先移走，其余文件再按快照恢复。
    let repo_files = RepositoryFiles::new(tx.clone());

    if let Err(error) = repo_files.put_back(putting_back, &cancel).await {
        return Err(match error {
            RepositoryFileError::TrashedItemsUnavailable => UndoError::TrashedItemsUnavailable,
            other => UndoError::File(other),
        });
    }

    if !trashing.is_empty() {
        let paths: Vec<String> = trashing.iter().map(|item| item.path.clone()).collect();
        repo_files.move_to_trash(&paths, &cancel).await?;
    }

    // 树对象哈希相同、无未跟踪文件计划且无废纸篓变动时，工作区与索引已处于目标状态。
    let files_unchanged = current.worktree == target.worktree
        && current.index == target.index
        && plan.is_empty()
        && putting_back.is_empty()
        && trashing.is_empty();

    if !files_unchanged {
        // 文件最容易失败，先恢复；引用、分支配置与储藏随后更新。
        files::restore_files(tx, target, &plan, cancel.clone()).await?;
    }

    restore_references(tx, &current, target, message, cancel.clone()).await?;
    restore_branch_settings_locked(
        tx,
        &current.branch_settings,
        &target.branch_settings,
        cancel.clone(),
    )
    .await?;
    restore_stashes(tx, &current, target, cancel).await?;

    Ok(())
}

/// 在可重入写事务锁内先储藏已跟踪改动，再恢复目标状态并保留新储藏。
async fn restore_stashing_locked(
    tx: &GitRunner,
    target: &RepositoryState,
    expected: &RepositoryState,
    message: &str,
    stash_message: &str,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    if capture(tx, cancel.clone()).await? != *expected {
        return Err(UndoError::RepositoryChanged);
    }

    let _ = crate::stash::save(tx, stash_message, false, None, cancel.clone()).await?;
    let stashed = capture(tx, cancel.clone()).await?;

    // 储藏列表以储藏后的为准，恢复时不删掉新储藏。
    let mut kept = target.clone();
    kept.stashes = stashed.stashes.clone();

    let expected_stashed = stashed.clone();

    restore_locked(
        tx,
        &kept,
        &expected_stashed,
        message,
        &[],
        &[],
        Some(stashed),
        cancel,
    )
    .await
}

/// 在写事务锁内验证并放弃进行中的合并或反转操作。
async fn abort_locked(
    tx: &GitRunner,
    operation: RepositoryOperationState,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let (status, file_map) = tokio::try_join!(
        async {
            load_status(tx, false, cancel.clone())
                .await
                .map_err(UndoError::from)
        },
        async {
            state_files(tx, &OPERATION_STATE_FILES, cancel.clone())
                .await
                .map_err(UndoError::from)
        },
    )?;

    let current_state =
        OperationProgress::from_files(&file_map, status.branch.oid.as_deref()).map(|p| p.state);

    if current_state != Some(operation) {
        return Err(UndoError::RepositoryChanged);
    }

    finish(tx, operation, "abort", cancel).await?;
    Ok(())
}

/// 在写事务内按分支逐段替换有变化的分支配置。
async fn restore_branch_settings_locked(
    tx: &GitRunner,
    current: &[BranchSetting],
    target: &[BranchSetting],
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let now = group_branch_settings(current);
    let wanted = group_branch_settings(target);

    let mut branches: BTreeSet<&str> = now.keys().copied().collect();
    branches.extend(wanted.keys().copied());

    for branch in branches {
        let now_section = now.get(branch);
        let wanted_section = wanted.get(branch);

        if now_section == wanted_section {
            continue;
        }

        if now_section.is_some() {
            tx.run(
                &[
                    "config".to_owned(),
                    "--local".to_owned(),
                    "--remove-section".to_owned(),
                    format!("branch.{branch}"),
                ],
                None,
                cancel.clone(),
            )
            .await?;
        }

        if let Some(settings) = wanted_section {
            for setting in settings {
                let value = setting.value.clone().unwrap_or_else(|| "true".to_owned());

                tx.run(
                    &[
                        "config".to_owned(),
                        "--local".to_owned(),
                        "--add".to_owned(),
                        setting.key.clone(),
                        value,
                    ],
                    None,
                    cancel.clone(),
                )
                .await?;
            }
        }
    }

    Ok(())
}

/// 储藏列表，从新到旧；屏蔽用户的签名与编码配置。
async fn stash_list(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<StashRecord>, UndoError> {
    let output = runner
        .run(
            &[
                "-c".to_owned(),
                "log.showSignature=false".to_owned(),
                "-c".to_owned(),
                "i18n.logOutputEncoding=UTF-8".to_owned(),
                "stash".to_owned(),
                "list".to_owned(),
                "-z".to_owned(),
                "--no-color".to_owned(),
                STASH_FORMAT.to_owned(),
            ],
            None,
            cancel,
        )
        .await?;

    parse_stashes(&output)
}

/// 已跟踪文件在工作区里的内容：`stash create` 不改动工作区、索引与储藏列表，只写出储藏提交。
///
/// 工作区与 HEAD 没有差别时它不输出任何内容，这时工作区就是索引。
async fn worktree_tree(
    runner: &GitRunner,
    index: &str,
    cancel: CancelToken,
) -> Result<String, UndoError> {
    // 只有时间戳变了的已跟踪文件会先被算作改动，刷新索引后又找不到改动时 Git 以 1 退出、不输出任何内容；
    // 这时索引已经刷新，再执行一次就得到确定的结果，真正的失败在第二次照常抛出。
    let args = vec!["stash".to_owned(), "create".to_owned()];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let first = runner
        .execute(&args, None, &options, None, cancel.clone())
        .await?;

    let output = if first.exit_code() == Some(1) {
        runner.run(&args, None, cancel.clone()).await?
    } else {
        first.stdout
    };

    let text = String::from_utf8_lossy(&output);
    let commit = text.trim();

    if commit.is_empty() {
        return Ok(index.to_owned());
    }

    if !is_valid_object_id(commit) {
        return Err(UndoError::MalformedOutput("stash create".to_owned()));
    }

    object_id(
        runner,
        &[
            "rev-parse".to_owned(),
            "--verify".to_owned(),
            "-q".to_owned(),
            format!("{commit}^{{tree}}"),
        ],
        cancel,
    )
    .await
}

/// 分支与标签在一个 `update-ref --stdin` 事务里更新，旧值不符时整体失败；HEAD 随后单独指回。
async fn restore_references(
    runner: &GitRunner,
    current: &RepositoryState,
    target: &RepositoryState,
    message: &str,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let mut names: BTreeSet<&str> = current.references.keys().map(String::as_str).collect();
    names.extend(target.references.keys().map(String::as_str));

    let mut commands = Vec::new();

    for name in names {
        match (current.references.get(name), target.references.get(name)) {
            (Some(old), Some(new)) if old != new => {
                commands.extend_from_slice(format!("update {name}\0{new}\0{old}\0").as_bytes());
            }

            (None, Some(new)) => {
                commands.extend_from_slice(format!("create {name}\0{new}\0").as_bytes());
            }

            (Some(old), None) => {
                commands.extend_from_slice(format!("delete {name}\0{old}\0").as_bytes());
            }

            _ => {}
        }
    }

    if !commands.is_empty() {
        runner
            .run(
                &[
                    "update-ref".to_owned(),
                    "-m".to_owned(),
                    message.to_owned(),
                    "-z".to_owned(),
                    "--stdin".to_owned(),
                ],
                Some(&commands),
                cancel.clone(),
            )
            .await?;
    }

    // 指向的分支没变时，HEAD 已随分支一起回到原处。
    if let Some(branch) = &target.head_branch
        && target.head_branch != current.head_branch
    {
        runner
            .run(
                &[
                    "symbolic-ref".to_owned(),
                    "-m".to_owned(),
                    message.to_owned(),
                    "HEAD".to_owned(),
                    branch.clone(),
                ],
                None,
                cancel,
            )
            .await?;
    } else if target.head_branch.is_none()
        && let Some(head) = &target.head
        && (current.head_branch.is_some() || current.head.as_deref() != Some(head.as_str()))
    {
        runner
            .run(
                &[
                    "update-ref".to_owned(),
                    "--no-deref".to_owned(),
                    "-m".to_owned(),
                    message.to_owned(),
                    "HEAD".to_owned(),
                    head.clone(),
                ],
                None,
                cancel,
            )
            .await?;
    }

    Ok(())
}

/// 储藏列表保留两边共同的较旧部分：先删掉现状多出的较新储藏，再从旧到新登记目标里的较新储藏。
async fn restore_stashes(
    runner: &GitRunner,
    current: &RepositoryState,
    target: &RepositoryState,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let now = &current.stashes;
    let wanted = &target.stashes;
    let mut shared = 0usize;

    while shared < now.len()
        && shared < wanted.len()
        && now[now.len() - 1 - shared].id == wanted[wanted.len() - 1 - shared].id
    {
        shared += 1;
    }

    for _ in 0..(now.len() - shared) {
        runner
            .run(
                &[
                    "stash".to_owned(),
                    "drop".to_owned(),
                    "-q".to_owned(),
                    "stash@{0}".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await?;
    }

    for record in wanted[..(wanted.len() - shared)].iter().rev() {
        runner
            .run(
                &[
                    "stash".to_owned(),
                    "store".to_owned(),
                    "-q".to_owned(),
                    "-m".to_owned(),
                    record.message.clone(),
                    record.id.clone(),
                ],
                None,
                cancel.clone(),
            )
            .await?;
    }

    Ok(())
}

/// 按分支名分组分支配置项，保留组内原有顺序。
fn group_branch_settings(settings: &[BranchSetting]) -> BTreeMap<&str, Vec<&BranchSetting>> {
    let mut grouped: BTreeMap<&str, Vec<&BranchSetting>> = BTreeMap::new();

    for setting in settings {
        grouped
            .entry(setting.branch.as_str())
            .or_default()
            .push(setting);
    }

    grouped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::test_support::TempGitRepo;

    #[tokio::test]
    async fn capture_and_restore_round_trip_on_temp_repo() {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let cancel = CancelToken::new();

        repo.write_file("a.txt", b"v1\n");
        repo.commit_all("initial");

        let before = capture(&runner, cancel.clone())
            .await
            .expect("capture before");

        repo.write_file("a.txt", b"v2\n");
        repo.commit_all("second");

        let after = capture(&runner, cancel.clone())
            .await
            .expect("capture after");
        assert_ne!(before, after);

        // expected 不符时拒绝恢复并保持现状不变。
        let mismatch = restore(&runner, &before, &before, "undo", &[], &[], cancel.clone())
            .await
            .expect_err("mismatch should fail");
        assert_eq!(mismatch, UndoError::RepositoryChanged);

        assert!(
            can_restore(&runner, &before, &after, &[], cancel.clone())
                .await
                .expect("can_restore")
        );

        restore(&runner, &before, &after, "undo", &[], &[], cancel.clone())
            .await
            .expect("restore");

        let restored = capture(&runner, cancel).await.expect("capture restored");
        assert_eq!(restored, before);
    }
}
