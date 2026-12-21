//! 储藏列表读取、变更查询、保存 / 快照 / 应用 / 删除、单文件应用与自动储藏写事务服务。

use std::collections::{HashMap, HashSet};
use std::future::Future;

use crate::git::{GitExecutionError, GitExecutionOptions, GitRunner, is_valid_object_id};
use crate::history::{MergeDiffMode, RepositoryHistory};
use crate::runtime::CancelToken;
use crate::working_copy::{
    PATH_INPUT_OPTIONS, StatusEntry, StatusEntryKind, load_status, operation_paths, path_input,
};

use super::{
    PATCH_OPTIONS, StashEntry, StashError, StashFileChange, has_conflicts, has_no_local_changes,
    parse_stash_list,
};

/// 读取全部储藏，序号来自 Git 的引用日志选择器，不按位置推算。
pub async fn list(runner: &GitRunner, cancel: CancelToken) -> Result<Vec<StashEntry>, StashError> {
    let args = vec![
        "-c".to_owned(),
        "log.showSignature=false".to_owned(),
        "-c".to_owned(),
        "i18n.logOutputEncoding=UTF-8".to_owned(),
        "-c".to_owned(),
        "log.date=default".to_owned(),
        "stash".to_owned(),
        "list".to_owned(),
        "-z".to_owned(),
        "--no-color".to_owned(),
        "--format=tformat:%gd%x00%H%x00%P%x00%ct%x00%s".to_owned(),
    ];

    let output = runner.run(&args, None, cancel).await?;
    parse_stash_list(&output)
}

/// 储藏详情的文件列表：已跟踪文件对比基准提交，未跟踪文件全部列为新增。
pub async fn changes(
    runner: &GitRunner,
    stash: &StashEntry,
    cancel: CancelToken,
) -> Result<Vec<StashFileChange>, StashError> {
    let history = RepositoryHistory::new(runner.clone());

    let tracked = history
        .changes(&stash.id, MergeDiffMode::FirstParent, cancel.clone())
        .await?;

    let mut result: Vec<StashFileChange> = tracked
        .into_iter()
        .map(|file| StashFileChange {
            commit: stash.id.clone(),
            file,
            is_untracked: false,
        })
        .collect();

    if let Some(untracked) = stash.untracked_commit() {
        let untracked_changes = history
            .changes(untracked, MergeDiffMode::FirstParent, cancel)
            .await?;

        result.extend(untracked_changes.into_iter().map(|file| StashFileChange {
            commit: untracked.to_owned(),
            file,
            is_untracked: true,
        }));
    }

    Ok(result)
}

/// 保存全部或所选文件的改动并清理工作区，返回新储藏的提交哈希。
///
/// `entries` 为 `None` 时储藏全部改动；为 `Some` 时仅储藏所选条目（为空时返回 `InvalidSelection`）。
pub async fn save(
    runner: &GitRunner,
    message: &str,
    include_untracked: bool,
    entries: Option<&[StatusEntry]>,
    cancel: CancelToken,
) -> Result<String, StashError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(save_locked(&scoped, message, include_untracked, entries, cancel).await)
        })
        .await?
}

/// 把改动存成储藏但保留工作区。
///
/// 全部已跟踪改动用 `stash create` 与 `stash store` 生成，不触碰任何文件；
/// 包含未跟踪文件或只取所选文件时先储藏，再以 `--index` 把同一个储藏原样应用回工作区。
pub async fn snapshot(
    runner: &GitRunner,
    message: &str,
    include_untracked: bool,
    entries: Option<&[StatusEntry]>,
    cancel: CancelToken,
) -> Result<(), StashError> {
    if entries.is_none() && !include_untracked {
        return runner
            .write_transaction(cancel.clone(), |scoped| async move {
                Ok(snapshot_tracked_locked(&scoped, message, cancel).await)
            })
            .await?;
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(
                snapshot_via_save_locked(&scoped, message, include_untracked, entries, cancel)
                    .await,
            )
        })
        .await?
}

/// 应用一个储藏；`drop` 为真时成功后删除它（Pop）。冲突时 Git 保留储藏，以 `StashError::Conflicts` 报告。
pub async fn apply(
    runner: &GitRunner,
    stash: &StashEntry,
    restore_index: bool,
    drop: bool,
    cancel: CancelToken,
) -> Result<(), StashError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(apply_locked(&scoped, stash, restore_index, drop, cancel).await)
        })
        .await?
}

/// 删除所选储藏；先核对全部序号，再按序号降序逐个删除，避免较新储藏改变较旧储藏的序号。
///
/// 写入前会拒绝包含重复序号的批次（无论对应哈希是否相同），整批返回 `InvalidSelection`。
pub async fn drop_stashes(
    runner: &GitRunner,
    stashes: &[StashEntry],
    cancel: CancelToken,
) -> Result<(), StashError> {
    if stashes.is_empty() {
        return Ok(());
    }

    // 写入前校验批次中是否存在重复序号，避免连续删除导致后续条目落到已偏移的序号上。
    let mut seen_indices = HashSet::with_capacity(stashes.len());

    for stash in stashes {
        if !seen_indices.insert(stash.index) {
            return Err(StashError::InvalidSelection);
        }
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(drop_stashes_locked(&scoped, stashes, cancel).await)
        })
        .await?
}

/// 只把储藏里一个文件的改动套用到工作区，不改暂存区；套用不上时整体失败，工作区保持不变。
///
/// 补丁按储藏提交的哈希生成，储藏列表随后的变化不影响结果。
pub async fn apply_file(
    runner: &GitRunner,
    change: &StashFileChange,
    stash: &StashEntry,
    cancel: CancelToken,
) -> Result<(), StashError> {
    if !change.is_untracked && stash.parents.is_empty() {
        return Err(StashError::InvalidSelection);
    }

    let mut paths = vec![change.file.path.clone()];

    if let Some(original) = &change.file.original_path {
        paths.push(original.clone());
    }

    let mut arguments = vec!["--literal-pathspecs".to_owned()];

    if change.is_untracked {
        arguments.push("show".to_owned());
        arguments.push("--format=".to_owned());
        arguments.extend(PATCH_OPTIONS.iter().map(|opt| (*opt).to_owned()));
        arguments.push(change.commit.clone());
    } else {
        arguments.push("diff".to_owned());
        arguments.extend(PATCH_OPTIONS.iter().map(|opt| (*opt).to_owned()));
        arguments.push(stash.base().to_owned());
        arguments.push(stash.id.clone());
    }

    arguments.push("--".to_owned());
    arguments.extend(paths);

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(apply_file_locked(&scoped, &arguments, cancel).await)
        })
        .await?
}

/// 在可重入写事务内恢复此前保存的自动储藏，连同暂存区状态一并应用并在成功后删除。
///
/// 工作区有冲突时不恢复，返回 `StashError::OperationConflicts`；
/// 储藏已不在列表里时返回 `StashError::StashChanged`；非穿透错误包装为 `StashError::ReapplyFailed`。
pub async fn reapply_auto_stash(
    runner: &GitRunner,
    stash_id: &str,
    message: &str,
    cancel: CancelToken,
) -> Result<(), StashError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(reapply_auto_stash_locked(&scoped, stash_id, message, cancel).await)
        })
        .await?
}

/// 先储藏全部本地改动（含未跟踪文件），再在同一仓库写锁中执行 `operation`，按需在完成后恢复。
///
/// 非穿透错误会分别包装成 `OperationFailed` 或 `ReapplyFailed`；取消、SSH 断线与储藏自身专有错误原样透传。
pub async fn stashing_local_changes<F, Fut>(
    runner: &GitRunner,
    message: &str,
    reapply: bool,
    cancel: CancelToken,
    operation: F,
) -> Result<(), StashError>
where
    F: FnOnce(GitRunner) -> Fut,
    Fut: Future<Output = Result<(), StashError>>,
{
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let stash_id = match save(&scoped, message, true, None, cancel.clone()).await {
                Ok(id) => id,

                Err(err) => return Ok(Err(err)),
            };

            if let Err(err) = operation(scoped.clone()).await {
                let wrapped = if err.is_auto_stash_passthrough() {
                    err
                } else {
                    StashError::OperationFailed {
                        stash: message.to_owned(),
                        underlying: Box::new(err),
                    }
                };

                return Ok(Err(wrapped));
            }

            if !reapply {
                return Ok(Ok(()));
            }

            Ok(reapply_auto_stash(&scoped, &stash_id, message, cancel).await)
        })
        .await?
}

/// 在写事务内保存全部或部分改动，返回 `refs/stash` 指向的新储藏哈希。
async fn save_locked(
    scoped: &GitRunner,
    message: &str,
    include_untracked: bool,
    entries: Option<&[StatusEntry]>,
    cancel: CancelToken,
) -> Result<String, StashError> {
    let mut arguments = Vec::new();
    let mut input: Option<Vec<u8>> = None;

    // 部分储藏的路径经 NUL 输入，按字面匹配，不受通配符、数量与远端命令行长度影响。
    // 储藏全部改动时不能加 `--literal-pathspecs`：Git 清理未跟踪文件用的内部路径会被当成字面路径，未跟踪文件留在原处。
    if let Some(selected) = entries {
        if selected.is_empty() {
            return Err(StashError::InvalidSelection);
        }

        let mut paths: Vec<String> = selected
            .iter()
            .flat_map(operation_paths)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        paths.sort();
        input = Some(path_input(&paths));
        arguments.push("--literal-pathspecs".to_owned());
    }

    arguments.push("stash".to_owned());
    arguments.push("push".to_owned());

    if include_untracked {
        arguments.push("--include-untracked".to_owned());
    }

    if !message.is_empty() {
        arguments.push("-m".to_owned());
        arguments.push(message.to_owned());
    }

    if entries.is_some() {
        arguments.extend(PATH_INPUT_OPTIONS.iter().map(|opt| (*opt).to_owned()));
    }

    let result = scoped
        .execute(
            &arguments,
            input.as_deref(),
            &GitExecutionOptions::default(),
            None,
            cancel.clone(),
        )
        .await?;

    if has_no_local_changes(&result) {
        return Err(StashError::NoLocalChanges(result));
    }

    latest_stash_id(scoped, cancel).await
}

/// 在写事务内用 `stash create` + `stash store` 记录全部已跟踪改动，不触碰工作区与暂存区。
async fn snapshot_tracked_locked(
    scoped: &GitRunner,
    message: &str,
    cancel: CancelToken,
) -> Result<(), StashError> {
    let mut create_args = vec!["stash".to_owned(), "create".to_owned()];

    if !message.is_empty() {
        create_args.push(message.to_owned());
    }

    let result = scoped
        .execute(
            &create_args,
            None,
            &GitExecutionOptions::default(),
            None,
            cancel.clone(),
        )
        .await?;

    let stash = String::from_utf8_lossy(&result.stdout).trim().to_owned();

    if !is_valid_object_id(&stash) {
        return Err(StashError::NoLocalChanges(result));
    }

    // 引用日志沿用储藏提交的标题，终端里的 `git stash list` 与其它储藏显示一致。
    let log_args = vec![
        "-c".to_owned(),
        "log.showSignature=false".to_owned(),
        "-c".to_owned(),
        "i18n.logOutputEncoding=UTF-8".to_owned(),
        "log".to_owned(),
        "-1".to_owned(),
        "--format=%s".to_owned(),
        stash.clone(),
        "--".to_owned(),
    ];

    let subject_bytes = scoped.run(&log_args, None, cancel.clone()).await?;
    let subject_text = String::from_utf8_lossy(&subject_bytes);
    let title = subject_text.trim_matches(['\r', '\n']);

    let store_args = vec![
        "stash".to_owned(),
        "store".to_owned(),
        "-m".to_owned(),
        title.to_owned(),
        stash,
    ];

    scoped.run(&store_args, None, cancel).await?;
    Ok(())
}

/// 在写事务内先保存储藏，再以 `--index` 原样应用回工作区。
async fn snapshot_via_save_locked(
    scoped: &GitRunner,
    message: &str,
    include_untracked: bool,
    entries: Option<&[StatusEntry]>,
    cancel: CancelToken,
) -> Result<(), StashError> {
    let stash = save_locked(scoped, message, include_untracked, entries, cancel.clone()).await?;
    let apply_args = vec![
        "stash".to_owned(),
        "apply".to_owned(),
        "--index".to_owned(),
        stash,
    ];

    scoped.run(&apply_args, None, cancel).await?;
    Ok(())
}

/// 在写事务内先核对序号与哈希，再执行 `stash pop` 或 `stash apply`。
async fn apply_locked(
    scoped: &GitRunner,
    stash: &StashEntry,
    restore_index: bool,
    drop: bool,
    cancel: CancelToken,
) -> Result<(), StashError> {
    verify_stashes(scoped, std::slice::from_ref(stash), cancel.clone()).await?;

    let mut arguments = vec![
        "stash".to_owned(),
        if drop { "pop" } else { "apply" }.to_owned(),
    ];

    if restore_index {
        arguments.push("--index".to_owned());
    }

    arguments.push(stash.reference());

    match scoped.run(&arguments, None, cancel).await {
        Ok(_) => Ok(()),

        Err(GitExecutionError::Git(git_err)) if has_conflicts(&git_err.result) => {
            Err(StashError::Conflicts(git_err.result))
        }

        Err(other) => Err(other.into()),
    }
}

/// 在写事务内先一次性核对全部序号，再按 `index` 降序逐个删除储藏。
async fn drop_stashes_locked(
    scoped: &GitRunner,
    stashes: &[StashEntry],
    cancel: CancelToken,
) -> Result<(), StashError> {
    verify_stashes(scoped, stashes, cancel.clone()).await?;

    let mut sorted: Vec<&StashEntry> = stashes.iter().collect();
    sorted.sort_by_key(|left| std::cmp::Reverse(left.index));

    for stash in sorted {
        let args = vec!["stash".to_owned(), "drop".to_owned(), stash.reference()];
        scoped.run(&args, None, cancel.clone()).await?;
    }

    Ok(())
}

/// 在写事务内按哈希生成单文件补丁并套用到工作区。
async fn apply_file_locked(
    scoped: &GitRunner,
    arguments: &[String],
    cancel: CancelToken,
) -> Result<(), StashError> {
    let patch = scoped.run(arguments, None, cancel.clone()).await?;

    if patch.is_empty() {
        return Err(StashError::InvalidSelection);
    }

    let apply_args = vec![
        "apply".to_owned(),
        "--whitespace=nowarn".to_owned(),
        "-".to_owned(),
    ];

    scoped.run(&apply_args, Some(&patch), cancel).await?;
    Ok(())
}

/// 在写事务内恢复自动储藏，并将非穿透错误统一包装为 `StashError::ReapplyFailed`。
async fn reapply_auto_stash_locked(
    scoped: &GitRunner,
    stash_id: &str,
    message: &str,
    cancel: CancelToken,
) -> Result<(), StashError> {
    match reapply_auto_stash_inner(scoped, stash_id, message, cancel).await {
        Ok(()) => Ok(()),

        Err(err) if err.is_auto_stash_passthrough() => Err(err),

        Err(err) => Err(StashError::ReapplyFailed {
            stash: message.to_owned(),
            underlying: Box::new(err),
        }),
    }
}

/// 检查冲突、按哈希查找储藏并恢复与删除。
async fn reapply_auto_stash_inner(
    scoped: &GitRunner,
    stash_id: &str,
    message: &str,
    cancel: CancelToken,
) -> Result<(), StashError> {
    // 储藏套不回有冲突的工作区，留给用户解决冲突后再应用。
    let status = load_status(scoped, false, cancel.clone()).await?;

    if status
        .entries
        .iter()
        .any(|entry| entry.kind == StatusEntryKind::Conflicted)
    {
        return Err(StashError::OperationConflicts {
            stash: message.to_owned(),
        });
    }

    let entry = list(scoped, cancel.clone())
        .await?
        .into_iter()
        .find(|item| item.id == stash_id)
        .ok_or(StashError::StashChanged)?;

    apply_locked(scoped, &entry, true, true, cancel).await
}

/// 核对每个储藏的序号仍指向列表里的哈希；只读一次最新列表，多个储藏共用。
async fn verify_stashes(
    runner: &GitRunner,
    stashes: &[StashEntry],
    cancel: CancelToken,
) -> Result<(), StashError> {
    let current: HashMap<usize, String> = list(runner, cancel)
        .await?
        .into_iter()
        .map(|entry| (entry.index, entry.id))
        .collect();

    let all_match = stashes
        .iter()
        .all(|stash| current.get(&stash.index) == Some(&stash.id));

    if !all_match {
        return Err(StashError::StashChanged);
    }

    Ok(())
}

/// 读取刚保存的 `refs/stash` 顶端提交哈希并校验合法性。
async fn latest_stash_id(runner: &GitRunner, cancel: CancelToken) -> Result<String, StashError> {
    let args = vec![
        "rev-parse".to_owned(),
        "--verify".to_owned(),
        "refs/stash".to_owned(),
    ];

    let output = runner.run(&args, None, cancel).await?;
    let text = String::from_utf8_lossy(&output);
    let stash = text.trim();

    if !is_valid_object_id(stash) {
        return Err(StashError::MalformedOutput("rev-parse".to_owned()));
    }

    Ok(stash.to_owned())
}
