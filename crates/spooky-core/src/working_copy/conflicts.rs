//! 冲突三方原文读取、恢复指定版本、单侧解决与变基 / 摘取 / 反转序列推进服务。

use std::collections::{HashMap, HashSet};

use memchr::memchr;

use crate::files::{FileSnapshotEntry, RepositoryFiles};
use crate::git::{GitExecutionError, GitRunner};
use crate::runtime::CancelToken;

use super::commit::{commit_message_text, verify_commit_baseline_locked};
use super::file_ops::join_repository_path;
use super::operations::{load_status, stage};
use super::progress::{RepositoryOperationState, parse_resolve_undo, state_files};
use super::types::{PATH_INPUT_OPTIONS, path_input};
use super::{
    StatusEntry, StatusEntryKind, WorkingCopyError, WorkingCopyServiceError, is_valid_object_id,
};

/// 冲突文件可以恢复到的版本；恢复只改工作区，索引中的冲突保持不变。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictVersion {
    /// 由三方版本重新生成带冲突标记的合并结果，撤回已做的编辑或解决。
    Unmerged,

    /// 我方版本。
    Ours,

    /// 对方版本。
    Theirs,

    /// 共同祖先版本。
    Base,
}

/// 冲突向导显示的三方原文与工作区里的当前文件；缺少的一侧为 `None`。
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictContents {
    /// 共同祖先版本。
    pub base: Option<Vec<u8>>,

    /// 我方版本。
    pub ours: Option<Vec<u8>>,

    /// 对方版本。
    pub theirs: Option<Vec<u8>>,

    /// 工作区里的当前文件；文件已不在工作区时为 `None`。
    pub worktree: Option<Vec<u8>>,

    /// 工作区文件在它所在机器上的修改时间戳（秒）；文件不在工作区或不可得时为 `None`。
    pub worktree_modified_epoch_secs: Option<f64>,
}

/// 解析 `cat-file --batch` 的二进制安全输出：
/// 每个对象为 `<oid> <type> <size>\n<bytes>\n`，不存在的对象为 `<oid> missing\n`。
pub fn parse_cat_file_batch(
    output: &[u8],
) -> Result<HashMap<String, Vec<u8>>, WorkingCopyServiceError> {
    let mut objects = HashMap::new();
    let mut index = 0usize;

    while index < output.len() {
        let Some(offset) = memchr(b'\n', &output[index..]) else {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "cat-file".to_owned(),
            ));
        };

        let newline = index + offset;
        let header_text = String::from_utf8_lossy(&output[index..newline]);
        let header: Vec<&str> = header_text
            .split(' ')
            .filter(|part| !part.is_empty())
            .collect();

        index = newline + 1;

        // 子模块等不在本仓库对象库中的对象会报告为 `missing`，这一侧没有可显示内容。
        if header.len() == 2 && header[1] == "missing" {
            continue;
        }

        if header.len() != 3 || !is_valid_object_id(header[0]) {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "cat-file".to_owned(),
            ));
        }

        let Ok(size) = header[2].parse::<usize>() else {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "cat-file".to_owned(),
            ));
        };

        if output.len() - index <= size || output[index + size] != b'\n' {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "cat-file".to_owned(),
            ));
        }

        objects.insert(header[0].to_owned(), output[index..index + size].to_vec());
        index += size + 1;
    }

    Ok(objects)
}

/// 并发读取冲突文件的索引三方对象与工作区当前文件内容。
pub async fn conflict_contents(
    runner: &GitRunner,
    entry: &StatusEntry,
    cancel: CancelToken,
) -> Result<ConflictContents, WorkingCopyServiceError> {
    let Some(stages) = &entry.conflict else {
        return Err(WorkingCopyError::UnsupportedFile.into());
    };

    let mut hashes = Vec::with_capacity(3);

    for hash in [&stages.base, &stages.ours, &stages.theirs]
        .into_iter()
        .flatten()
    {
        hashes.push(hash.clone());
    }

    let path = join_repository_path(runner, &entry.path);

    let (found, worktree_entry) = tokio::try_join!(
        read_blobs(runner, &hashes, cancel.clone()),
        read_worktree_entry(runner, &path, stages.exists_in_worktree, cancel)
    )?;

    Ok(ConflictContents {
        base: stages.base.as_ref().and_then(|oid| found.get(oid).cloned()),
        ours: stages.ours.as_ref().and_then(|oid| found.get(oid).cloned()),
        theirs: stages
            .theirs
            .as_ref()
            .and_then(|oid| found.get(oid).cloned()),
        worktree: worktree_entry.as_ref().map(|item| item.data.clone()),
        worktree_modified_epoch_secs: worktree_entry.and_then(|item| item.modified_unix_secs),
    })
}

/// 把冲突文件的工作区恢复到指定版本，索引里的冲突保持不变。
pub async fn restore_conflicts(
    runner: &GitRunner,
    entries: &[StatusEntry],
    version: ConflictVersion,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(restore_conflicts_locked(&scoped, entries, version, cancel).await)
        })
        .await?
}

/// 采用一侧后立即通过 Git 标记解决，缺失的一侧对应删除。
pub async fn resolve(
    runner: &GitRunner,
    entries: &[StatusEntry],
    theirs: bool,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(resolve_locked(&scoped, entries, theirs, cancel).await)
        })
        .await?
}

/// 中止、继续或跳过进行中的仓库操作；序列继续或跳过停在下一步冲突上时正常返回。
pub async fn finish(
    runner: &GitRunner,
    operation: RepositoryOperationState,
    action: &str,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if !matches!(action, "abort" | "continue" | "skip") {
        return Err(WorkingCopyError::InvalidSelection.into());
    }

    let command = match operation {
        RepositoryOperationState::Merge => "merge",

        RepositoryOperationState::Squash => {
            if action != "abort" {
                return Err(WorkingCopyError::InvalidSelection.into());
            }

            let args = vec!["reset".to_owned(), "--merge".to_owned()];
            runner.run(&args, None, cancel).await?;
            return Ok(());
        }

        RepositoryOperationState::Rebase => "rebase",
        RepositoryOperationState::CherryPick => "cherry-pick",
        RepositoryOperationState::Revert => "revert",
    };

    // 序列的继续与跳过会接着处理后面的步骤，下一步停在冲突上不算失败。
    if operation != RepositoryOperationState::Merge && action != "abort" {
        return runner
            .write_transaction(cancel.clone(), |scoped| async move {
                Ok(proceed_sequence(&scoped, operation, action, cancel).await)
            })
            .await?;
    }

    let args = vec![
        "-c".to_owned(),
        "core.editor=:".to_owned(),
        "-c".to_owned(),
        "core.trustctime=false".to_owned(),
        command.to_owned(),
        format!("--{action}"),
    ];

    runner.run(&args, None, cancel).await?;
    Ok(())
}

/// 用编辑后的信息提交序列的当前一步，再交给 Git 继续处理后续步骤；后续步骤停在冲突上时正常返回。
///
/// 当传入期望的 `HEAD`、暂存索引基准或对方提交 `theirs` 时，在同一写事务内先实时核对再执行序列提交。
#[expect(
    clippy::too_many_arguments,
    reason = "显式透传序列操作、提交文本、空提交开关、写前基准与取消令牌"
)]
pub async fn continue_sequence(
    runner: &GitRunner,
    operation: RepositoryOperationState,
    subject: &str,
    body: &str,
    allow_empty: bool,
    expected_head: Option<&str>,
    expected_index_baseline: Option<&str>,
    expected_theirs: Option<&str>,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if !matches!(
        operation,
        RepositoryOperationState::Rebase
            | RepositoryOperationState::CherryPick
            | RepositoryOperationState::Revert
    ) {
        return Err(WorkingCopyError::InvalidSelection.into());
    }

    let message = commit_message_text(subject, body).into_bytes();
    let expected_head = expected_head.map(str::to_owned);
    let expected_baseline = expected_index_baseline.map(str::to_owned);
    let expected_theirs = expected_theirs.map(str::to_owned);

    let mut commit_args = vec![
        "-c".to_owned(),
        "i18n.commitencoding=UTF-8".to_owned(),
        "-c".to_owned(),
        "commit.verbose=false".to_owned(),
        "commit".to_owned(),
        "--cleanup=whitespace".to_owned(),
        "-q".to_owned(),
    ];

    if allow_empty {
        commit_args.push("--allow-empty".to_owned());
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(continue_sequence_verified_locked(
                &scoped,
                operation,
                &commit_args,
                &message,
                expected_head.as_deref(),
                expected_baseline.as_deref(),
                expected_theirs.as_deref(),
                cancel,
            )
            .await)
        })
        .await?
}

/// 判断操作是否停在待解决的冲突上：存在对应停顿标记文件且工作区中有未合并文件。
pub async fn stopped_on_conflicts(
    runner: &GitRunner,
    marker: &str,
    cancel: CancelToken,
) -> Result<bool, WorkingCopyServiceError> {
    let files = state_files(runner, &[marker], cancel.clone()).await?;

    if !matches!(files.get(marker), Some(Some(_))) {
        return Ok(false);
    }

    let status = load_status(runner, false, cancel).await?;

    Ok(status
        .entries
        .iter()
        .any(|entry| entry.kind == StatusEntryKind::Conflicted))
}

/// 按哈希一次取回多个不可变对象；对象内容由哈希决定，结果沿用不可变缓存。
async fn read_blobs(
    runner: &GitRunner,
    hashes: &[String],
    cancel: CancelToken,
) -> Result<HashMap<String, Vec<u8>>, WorkingCopyServiceError> {
    if hashes.is_empty() {
        return Ok(HashMap::new());
    }

    let mut input = String::new();

    for hash in hashes {
        input.push_str(hash);
        input.push('\n');
    }

    let args = vec!["cat-file".to_owned(), "--batch".to_owned()];
    let output = runner
        .immutable_run(&args, Some(input.as_bytes()), cancel)
        .await?;

    parse_cat_file_batch(&output)
}

/// 在工作区中存在该文件时读取其内容与修改时间。
async fn read_worktree_entry(
    runner: &GitRunner,
    path: &str,
    exists_in_worktree: bool,
    cancel: CancelToken,
) -> Result<Option<FileSnapshotEntry>, WorkingCopyServiceError> {
    if !exists_in_worktree {
        return Ok(None);
    }

    let entries = RepositoryFiles::new(runner.clone())
        .read_with_modification_dates(&[path.to_owned()], cancel)
        .await?;

    Ok(entries.into_iter().next())
}

/// 在写事务内筛选可恢复路径并恢复工作区冲突文件到指定版本。
async fn restore_conflicts_locked(
    scoped: &GitRunner,
    entries: &[StatusEntry],
    version: ConflictVersion,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let paths = restorable_paths(scoped, entries, version, cancel.clone()).await?;

    if paths.is_empty() {
        return Err(WorkingCopyServiceError::ConflictVersionUnavailable);
    }

    // 路径都经 NUL 输入传递；`checkout-index` 不认路径规格，按字面读取 stdin 里的路径。
    let mut args = match version {
        ConflictVersion::Unmerged => {
            vec![
                "--literal-pathspecs".to_owned(),
                "checkout".to_owned(),
                "--merge".to_owned(),
            ]
        }

        ConflictVersion::Ours => {
            vec![
                "--literal-pathspecs".to_owned(),
                "checkout".to_owned(),
                "--ours".to_owned(),
            ]
        }

        ConflictVersion::Theirs => {
            vec![
                "--literal-pathspecs".to_owned(),
                "checkout".to_owned(),
                "--theirs".to_owned(),
            ]
        }

        ConflictVersion::Base => {
            vec![
                "checkout-index".to_owned(),
                "-f".to_owned(),
                "--stage=1".to_owned(),
                "-z".to_owned(),
                "--stdin".to_owned(),
            ]
        }
    };

    if version != ConflictVersion::Base {
        args.extend(PATH_INPUT_OPTIONS.iter().map(|opt| (*opt).to_owned()));
    }

    let input = path_input(&paths);
    scoped.run(&args, Some(&input), cancel).await?;
    Ok(())
}

/// 计算当前状态中可恢复到指定版本的冲突文件路径列表。
async fn restorable_paths(
    runner: &GitRunner,
    entries: &[StatusEntry],
    version: ConflictVersion,
    cancel: CancelToken,
) -> Result<Vec<String>, WorkingCopyServiceError> {
    let wanted: HashSet<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    let status = load_status(runner, false, cancel.clone()).await?;

    let conflicted: Vec<StatusEntry> = status
        .entries
        .into_iter()
        .filter(|entry| {
            entry.kind == StatusEntryKind::Conflicted && wanted.contains(entry.path.as_str())
        })
        .collect();

    let available: Vec<String> = conflicted
        .iter()
        .filter(|entry| match version {
            ConflictVersion::Unmerged => true,
            ConflictVersion::Ours => entry.conflict.as_ref().is_some_and(|c| c.ours.is_some()),
            ConflictVersion::Theirs => entry.conflict.as_ref().is_some_and(|c| c.theirs.is_some()),
            ConflictVersion::Base => entry.conflict.as_ref().is_some_and(|c| c.base.is_some()),
        })
        .map(|entry| entry.path.clone())
        .collect();

    if version != ConflictVersion::Unmerged {
        return Ok(available);
    }

    // 已经标记解决的文件靠 Git 的 `resolve-undo` 记录重新生成冲突。
    let ls_args = vec![
        "ls-files".to_owned(),
        "--resolve-undo".to_owned(),
        "-z".to_owned(),
    ];

    let resolve_output = runner.run(&ls_args, None, cancel).await?;
    let resolved: HashSet<String> = parse_resolve_undo(&resolve_output)?.into_iter().collect();
    let conflicted_paths: HashSet<&str> =
        conflicted.iter().map(|entry| entry.path.as_str()).collect();

    let mut resolved_only: Vec<String> = wanted
        .into_iter()
        .filter(|path| !conflicted_paths.contains(path) && resolved.contains(*path))
        .map(str::to_owned)
        .collect();

    resolved_only.sort();

    let mut result = available;
    result.extend(resolved_only);
    Ok(result)
}

/// 在写事务内采用一侧并标记解决，缺失的一侧通过 `git rm` 移除。
async fn resolve_locked(
    scoped: &GitRunner,
    entries: &[StatusEntry],
    theirs: bool,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let wanted: HashSet<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    let status = load_status(scoped, false, cancel.clone()).await?;

    let targets: Vec<StatusEntry> = status
        .entries
        .into_iter()
        .filter(|entry| {
            entry.kind == StatusEntryKind::Conflicted && wanted.contains(entry.path.as_str())
        })
        .collect();

    let mut kept = Vec::new();
    let mut removed = Vec::new();

    for entry in targets {
        let has_selected_side = entry.conflict.as_ref().is_some_and(|stages| {
            if theirs {
                stages.theirs.is_some()
            } else {
                stages.ours.is_some()
            }
        });

        if has_selected_side {
            kept.push(entry);
        } else {
            removed.push(entry.path);
        }
    }

    if !kept.is_empty() {
        let mut checkout_args = vec![
            "--literal-pathspecs".to_owned(),
            "checkout".to_owned(),
            if theirs { "--theirs" } else { "--ours" }.to_owned(),
        ];

        checkout_args.extend(PATH_INPUT_OPTIONS.iter().map(|opt| (*opt).to_owned()));

        let kept_paths: Vec<String> = kept.iter().map(|entry| entry.path.clone()).collect();
        let input = path_input(&kept_paths);

        scoped
            .run(&checkout_args, Some(&input), cancel.clone())
            .await?;

        stage(scoped, &kept, true, cancel.clone()).await?;
    }

    // 采用的一侧删除了文件，解决的结果就是删除。
    if !removed.is_empty() {
        let mut rm_args = vec![
            "--literal-pathspecs".to_owned(),
            "rm".to_owned(),
            "-f".to_owned(),
            "-q".to_owned(),
        ];

        rm_args.extend(PATH_INPUT_OPTIONS.iter().map(|opt| (*opt).to_owned()));

        let input = path_input(&removed);
        scoped.run(&rm_args, Some(&input), cancel).await?;
    }

    Ok(())
}

/// 在写事务锁内先核对 `HEAD`、暂存索引基准与对方提交 `theirs`，再提交序列当前一步并推进后续步骤。
#[expect(
    clippy::too_many_arguments,
    reason = "写事务内集中核对序列操作、提交文本与全部写前基准"
)]
async fn continue_sequence_verified_locked(
    scoped: &GitRunner,
    operation: RepositoryOperationState,
    commit_args: &[String],
    message: &[u8],
    expected_head: Option<&str>,
    expected_index_baseline: Option<&str>,
    expected_theirs: Option<&str>,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let verify_operation =
        expected_head.is_some() || expected_index_baseline.is_some() || expected_theirs.is_some();

    verify_commit_baseline_locked(
        scoped,
        expected_head,
        expected_index_baseline,
        verify_operation,
        Some(operation),
        expected_theirs,
        cancel.clone(),
    )
    .await?;

    continue_sequence_locked(scoped, operation, commit_args, message, cancel).await
}

/// 在写事务内提交序列当前一步并推进后续步骤。
async fn continue_sequence_locked(
    scoped: &GitRunner,
    operation: RepositoryOperationState,
    commit_args: &[String],
    message: &[u8],
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if operation == RepositoryOperationState::Rebase {
        return continue_rebase(scoped, commit_args, message, cancel).await;
    }

    // 摘取作者由 Git 从 `CHERRY_PICK_HEAD` 取，反转作者为当前身份；钩子照常运行。
    let mut args = commit_args.to_vec();
    args.push("-F".to_owned());
    args.push("-".to_owned());
    scoped.run(&args, Some(message), cancel.clone()).await?;

    // 冲突在最后一步时，提交即结束序列、Git 删除 `sequencer`，不能再继续。
    let todo = state_files(scoped, &["sequencer/todo"], cancel.clone()).await?;

    if !matches!(todo.get("sequencer/todo"), Some(Some(_))) {
        return Ok(());
    }

    proceed_sequence(scoped, operation, "continue", cancel).await
}

/// 提交变基的当前一步并推进变基；与命令行 Git 一致跳过提交钩子。
async fn continue_rebase(
    scoped: &GitRunner,
    commit_args: &[String],
    message: &[u8],
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let files = state_files(
        scoped,
        &["rebase-merge/amend", "rebase-apply/head-name"],
        cancel.clone(),
    )
    .await?;

    if matches!(files.get("rebase-merge/amend"), Some(Some(_))) {
        let mut args = commit_args.to_vec();
        args.push("--amend".to_owned());
        args.push("--no-verify".to_owned());
        args.push("-F".to_owned());
        args.push("-".to_owned());

        scoped.run(&args, Some(message), cancel.clone()).await?;
    } else {
        // 冲突停下时没有 `CHERRY_PICK_HEAD`，作者与作者日期从这一步的原提交取。
        let log_args = vec![
            "log".to_owned(),
            "-1".to_owned(),
            "--no-show-signature".to_owned(),
            "--format=%an%x00%ae%x00%ad".to_owned(),
            "--date=raw".to_owned(),
            "REBASE_HEAD".to_owned(),
            "--".to_owned(),
        ];

        let author_output = scoped.run(&log_args, None, cancel.clone()).await?;
        let author_text = String::from_utf8_lossy(&author_output);
        let trimmed = author_text.trim_matches(['\r', '\n']);
        let fields: Vec<&str> = trimmed.split('\0').collect();

        if fields.len() != 3 {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "rebase author".to_owned(),
            ));
        }

        let mut args = commit_args.to_vec();
        args.push("--no-verify".to_owned());
        args.push(format!("--author={} <{}>", fields[0], fields[1]));
        args.push(format!("--date=@{}", fields[2]));
        args.push("-F".to_owned());
        args.push("-".to_owned());

        scoped.run(&args, Some(message), cancel.clone()).await?;
    }

    // apply 后端自行提交后再 `--continue` 会报没有改动并停住，改为跳过这一步。
    let apply = matches!(files.get("rebase-apply/head-name"), Some(Some(_)));
    let next_action = if apply { "skip" } else { "continue" };

    proceed_sequence(
        scoped,
        RepositoryOperationState::Rebase,
        next_action,
        cancel,
    )
    .await
}

/// 让 Git 接着处理序列后面的步骤，不启动编辑器；下一步停在冲突上时不当作失败。
async fn proceed_sequence(
    runner: &GitRunner,
    operation: RepositoryOperationState,
    action: &str,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let (command, marker) = match operation {
        RepositoryOperationState::Rebase => ("rebase", "REBASE_HEAD"),
        RepositoryOperationState::CherryPick => ("cherry-pick", "CHERRY_PICK_HEAD"),
        RepositoryOperationState::Revert => ("revert", "REVERT_HEAD"),
        RepositoryOperationState::Merge | RepositoryOperationState::Squash => {
            return Err(WorkingCopyError::InvalidSelection.into());
        }
    };

    let args = vec![
        "-c".to_owned(),
        "core.editor=:".to_owned(),
        "-c".to_owned(),
        "core.trustctime=false".to_owned(),
        command.to_owned(),
        format!("--{action}"),
    ];

    match runner.run(&args, None, cancel.clone()).await {
        Ok(_) => Ok(()),

        Err(GitExecutionError::Git(git_err)) if git_err.exit_code() == Some(1) => {
            if stopped_on_conflicts(runner, marker, cancel).await? {
                Ok(())
            } else {
                Err(git_err.into())
            }
        }

        Err(other) => Err(other.into()),
    }
}
