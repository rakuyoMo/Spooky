//! 工作区状态读取、Diff 快照采样、块级与按行补丁写回及暂存 / 丢弃 / 恢复编排。

use std::collections::HashSet;

use memchr::memmem;

use crate::file_views::path_rules::{file_pathspecs, needs_file_change_scope};
use crate::git::{GitError, GitExecutionOptions, GitRunner, TrashedItem};
use crate::runtime::CancelToken;

use super::file_ops::remove_paths;
use super::types::{
    ApplyPatchRequest, DIFF_ARGUMENTS, DiffContents, DiffOptions, DiffSide, DiffSnapshotResult,
    FileRemoval, IndexFile, PATH_INPUT_OPTIONS, WorkingCopyDiffScope, has_staged_changes,
    has_unstaged_changes, operation_paths, parse_ls_files_verbose, parse_nul_paths, path_input,
    unique_paths,
};
use super::{
    FileChange, MatchHunkInput, MatchLineInput, PatchHunkInput, StatusEntry, StatusEntryKind,
    WorkingCopyError, WorkingCopyServiceError, WorkingCopyStatus, build_hunk_patch,
    compute_diff_snapshot_fingerprint, match_diff_changes, parse_repository_diff, parse_status,
    parse_status_records,
};

/// 读取工作区状态。
///
/// `collapses_untracked_directories` 为 `true` 时将整目录的未跟踪文件折叠为以 `/` 结尾的单条目，
/// 供界面展示；为 `false` 时逐个列出未跟踪文件，供精确操作与核对使用。
pub async fn load_status(
    runner: &GitRunner,
    collapses_untracked_directories: bool,
    cancel: CancelToken,
) -> Result<WorkingCopyStatus, WorkingCopyServiceError> {
    let untracked = if collapses_untracked_directories {
        "--untracked-files=normal"
    } else {
        "--untracked-files=all"
    };

    let args = vec![
        "status".to_owned(),
        "--porcelain=v2".to_owned(),
        "-z".to_owned(),
        "--branch".to_owned(),
        untracked.to_owned(),
    ];

    let output = runner.run(&args, None, cancel).await?;
    Ok(parse_status(&output)?)
}

/// 读取暂存区里的全部索引文件清单；冲突文件的多个 stage 只列出一次。
pub async fn index_files(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<IndexFile>, WorkingCopyServiceError> {
    let args = vec!["ls-files".to_owned(), "-z".to_owned(), "-v".to_owned()];
    let output = runner.run(&args, None, cancel).await?;
    parse_ls_files_verbose(&output)
}

/// 读取被忽略的文件与目录清单；整目录被忽略时只列一项，路径以 `/` 结尾。
pub async fn ignored_files(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<String>, WorkingCopyServiceError> {
    let args = vec![
        "ls-files".to_owned(),
        "-z".to_owned(),
        "--others".to_owned(),
        "--ignored".to_owned(),
        "--exclude-standard".to_owned(),
        "--directory".to_owned(),
        "--no-empty-directory".to_owned(),
    ];

    let output = runner.run(&args, None, cancel).await?;
    parse_nul_paths(&output)
}

/// 读取一次状态取样的真实文件记录与两侧路径范围；祖先重命名时读取完整状态以计算旁支排除子树。
pub async fn diff_scope(
    runner: &GitRunner,
    entry: &StatusEntry,
    cancel: CancelToken,
) -> Result<WorkingCopyDiffScope, WorkingCopyServiceError> {
    let paths = operation_paths(entry);
    let needs_scope = needs_file_change_scope(&paths);

    let mut args = vec![
        "--no-literal-pathspecs".to_owned(),
        "status".to_owned(),
        "--porcelain=v2".to_owned(),
        "-z".to_owned(),
        "--untracked-files=all".to_owned(),
    ];

    if !needs_scope {
        args.push("--".to_owned());
        args.extend(file_pathspecs(&paths, &[]));
    }

    let output = runner.run(&args, None, cancel).await?;
    let parsed = parse_status_records(&output)?;

    let entries: Vec<&StatusEntry> = parsed
        .records
        .iter()
        .filter_map(|record| record.entry.as_ref())
        .collect();

    validate_rename(entry, &entries)?;

    // 保留原始字段（含重命名双 NUL 路径、重复项与旧路径下的独立未跟踪文件），按原始 UTF-8 字节严格匹配。
    let wanted: HashSet<&[u8]> = paths.iter().map(|path| path.as_bytes()).collect();
    let mut status_bytes = Vec::new();

    for record in &parsed.records {
        let Some(record_entry) = &record.entry else {
            continue;
        };

        let matches_new = wanted.contains(record_entry.path.as_bytes());
        let matches_old = record_entry
            .original_path
            .as_ref()
            .is_some_and(|old| wanted.contains(old.as_bytes()));

        if matches_new || matches_old {
            let start = record.raw_start as usize;
            let end = start + record.raw_len as usize;
            status_bytes.extend_from_slice(&output[start..end]);
        }
    }

    let changed_paths: Vec<String> = if needs_scope {
        entries
            .iter()
            .flat_map(|item| {
                std::iter::once(item.path.clone()).chain(item.original_path.iter().cloned())
            })
            .collect()
    } else {
        Vec::new()
    };

    Ok(WorkingCopyDiffScope {
        status: status_bytes,
        staged: file_pathspecs(&paths, &changed_paths),
        unstaged: file_pathspecs(std::slice::from_ref(&entry.path), &[]),
    })
}

/// 按显示选项读取一侧的单文件补丁；未跟踪文件与空设备比较，重命名条目校验前后状态一致性。
pub async fn patch(
    runner: &GitRunner,
    entry: &StatusEntry,
    side: DiffSide,
    options: DiffOptions,
    cancel: CancelToken,
) -> Result<Vec<u8>, WorkingCopyServiceError> {
    if entry.staged != Some(FileChange::Renamed) && entry.unstaged != Some(FileChange::Renamed) {
        let path_list = if side == DiffSide::Staged {
            operation_paths(entry)
        } else {
            vec![entry.path.clone()]
        };

        let paths = file_pathspecs(&path_list, &[]);
        return scoped_patch(runner, entry, side, options, &paths, cancel).await;
    }

    for _ in 0..2 {
        if cancel.is_cancelled() {
            return Err(GitError::cancelled(&["diff".to_owned()]).into());
        }

        let before = diff_scope(runner, entry, cancel.clone()).await?;
        let scoped_paths = if side == DiffSide::Staged {
            &before.staged
        } else {
            &before.unstaged
        };

        let patch_bytes =
            scoped_patch(runner, entry, side, options, scoped_paths, cancel.clone()).await?;

        let after = diff_scope(runner, entry, cancel.clone()).await?;

        if before.status != after.status {
            return Err(WorkingCopyError::StaleSnapshot.into());
        }

        if !before.has_same_paths(&after) {
            continue;
        }

        return Ok(patch_bytes);
    }

    Err(WorkingCopyError::StaleSnapshot.into())
}

/// 读取同一状态快照下的两侧补丁并计算联合指纹；仅旁支排除范围变化时最多重读一轮。
pub async fn snapshot(
    runner: &GitRunner,
    entry: &StatusEntry,
    options: DiffOptions,
    cancel: CancelToken,
) -> Result<DiffContents, WorkingCopyServiceError> {
    let exact_options = DiffOptions {
        ignores_whitespace: false,
        ..options
    };

    for _ in 0..2 {
        if cancel.is_cancelled() {
            return Err(GitError::cancelled(&["diff".to_owned()]).into());
        }

        let before = diff_scope(runner, entry, cancel.clone()).await?;

        let exact_staged = scoped_patch(
            runner,
            entry,
            DiffSide::Staged,
            exact_options,
            &before.staged,
            cancel.clone(),
        )
        .await?;

        let exact_unstaged = scoped_patch(
            runner,
            entry,
            DiffSide::Unstaged,
            exact_options,
            &before.unstaged,
            cancel.clone(),
        )
        .await?;

        let (shown_staged, shown_unstaged) = if options.ignores_whitespace {
            let staged = scoped_patch(
                runner,
                entry,
                DiffSide::Staged,
                options,
                &before.staged,
                cancel.clone(),
            )
            .await?;

            let unstaged = scoped_patch(
                runner,
                entry,
                DiffSide::Unstaged,
                options,
                &before.unstaged,
                cancel.clone(),
            )
            .await?;

            (staged, unstaged)
        } else {
            (exact_staged.clone(), exact_unstaged.clone())
        };

        let after = diff_scope(runner, entry, cancel.clone()).await?;

        if before.status != after.status {
            return Err(WorkingCopyError::StaleSnapshot.into());
        }

        if !before.has_same_paths(&after) {
            continue;
        }

        // 指纹仅计入显示选项、目标状态记录与补丁字节，不计入旁支状态或排除计划。
        let mut payloads: Vec<&[u8]> = vec![&before.status, &exact_staged, &exact_unstaged];

        if options.ignores_whitespace {
            payloads.push(&shown_staged);
            payloads.push(&shown_unstaged);
        }

        let fingerprint = compute_diff_snapshot_fingerprint(&options.arguments(), &payloads);

        return Ok(DiffContents {
            staged: shown_staged,
            unstaged: shown_unstaged,
            exact_staged,
            exact_unstaged,
            fingerprint,
        });
    }

    Err(WorkingCopyError::StaleSnapshot.into())
}

/// 加载单文件工作区 Diff；补丁超出警告阈值且未要求展开、也非二进制时跳过解析。
pub async fn diff(
    runner: &GitRunner,
    entry: &StatusEntry,
    side: DiffSide,
    options: DiffOptions,
    warning_kilobytes: usize,
    show_large: bool,
    cancel: CancelToken,
) -> Result<DiffSnapshotResult, WorkingCopyServiceError> {
    let contents = snapshot(runner, entry, options, cancel).await?;

    let (patch, exact) = match side {
        DiffSide::Staged => (contents.staged, contents.exact_staged),
        DiffSide::Unstaged => (contents.unstaged, contents.exact_unstaged),
    };

    let threshold = warning_kilobytes.saturating_mul(1000);
    let byte_count = patch.len();
    let only_whitespace_changes = patch.is_empty() && !exact.is_empty();
    let is_binary = memmem::find(&patch, b"\nBinary files ").is_some();

    let (parsed_diff, patch_bytes) = if byte_count <= threshold || show_large || is_binary {
        let parsed = parse_repository_diff(&patch)?;
        (Some(parsed), Some(patch))
    } else {
        (None, None)
    };

    Ok(DiffSnapshotResult {
        fingerprint: contents.fingerprint,
        byte_count,
        only_whitespace_changes,
        is_binary,
        parsed_diff,
        patch_bytes,
    })
}

/// 按生成快照时的显示选项重新取样并比对指纹，判断文件或暂存区是否仍处于同一状态。
pub async fn is_current(
    runner: &GitRunner,
    entry: &StatusEntry,
    options: DiffOptions,
    fingerprint: &[u8],
    cancel: CancelToken,
) -> Result<bool, WorkingCopyServiceError> {
    let contents = snapshot(runner, entry, options, cancel).await?;
    Ok(contents.fingerprint.as_slice() == fingerprint)
}

/// 按块或按行应用工作区补丁，快照核对、补丁生成、预检与写回在同一仓库写锁内完成。
pub async fn apply(
    runner: &GitRunner,
    request: &ApplyPatchRequest,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if request.file_count != 1 || (request.discard && request.side != DiffSide::Unstaged) {
        return Err(WorkingCopyError::InvalidSelection.into());
    }

    let reverse = request.discard || request.side == DiffSide::Staged;

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(apply_locked(&scoped, request, reverse, cancel).await)
        })
        .await?
}

/// 暂存或取消暂存指定状态条目，经 NUL 路径输入按字面匹配（重命名包含原路径）。
pub async fn stage(
    runner: &GitRunner,
    entries: &[StatusEntry],
    staged: bool,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if entries.is_empty() {
        return Ok(());
    }

    let paths = unique_paths(
        entries
            .iter()
            .flat_map(operation_paths)
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str),
    );

    let mut args = vec!["--literal-pathspecs".to_owned()];

    if staged {
        args.push("add".to_owned());
        args.push("--all".to_owned());
    } else {
        args.push("reset".to_owned());
        args.push("-q".to_owned());
    }

    args.extend(PATH_INPUT_OPTIONS.iter().map(|opt| (*opt).to_owned()));

    let input = path_input(&paths);
    runner.run(&args, Some(&input), cancel).await?;
    Ok(())
}

/// 在仓库写锁内获取当前状态并暂存或取消暂存全部符合条件的工作区条目。
pub async fn stage_all(
    runner: &GitRunner,
    staged: bool,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(stage_all_locked(&scoped, staged, cancel).await)
        })
        .await?
}

/// 丢弃选中条目的暂存与工作区改动：已跟踪文件恢复到当前 HEAD（或空树），未跟踪项按 `removal` 移走。
pub async fn discard(
    runner: &GitRunner,
    entries: &[StatusEntry],
    removal: FileRemoval,
    cancel: CancelToken,
) -> Result<Vec<TrashedItem>, WorkingCopyServiceError> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(discard_locked(&scoped, entries, removal, cancel).await)
        })
        .await?
}

/// 把所选路径的暂存区与工作区恢复到指定提交或引用，目标版本不存在的文件随之删除。
pub async fn restore(
    runner: &GitRunner,
    paths: &[String],
    revision: &str,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if paths.is_empty() {
        return Ok(());
    }

    let unique = unique_paths(paths.iter().map(String::as_str));

    let mut args = vec![
        "--literal-pathspecs".to_owned(),
        "restore".to_owned(),
        format!("--source={revision}"),
        "--staged".to_owned(),
        "--worktree".to_owned(),
    ];

    args.extend(PATH_INPUT_OPTIONS.iter().map(|opt| (*opt).to_owned()));

    let input = path_input(&unique);
    runner.run(&args, Some(&input), cancel).await?;
    Ok(())
}

/// 计算工作区文件内容的原始 Git 对象哈希（不做过滤器转换）；文件缺失或无法读取时返回 `None`。
pub async fn worktree_hash(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<Option<String>, WorkingCopyServiceError> {
    let args = vec![
        "hash-object".to_owned(),
        "--no-filters".to_owned(),
        "--".to_owned(),
        path.to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 128],
        ..GitExecutionOptions::default()
    };

    let result = runner.execute(&args, None, &options, None, cancel).await?;

    if result.exit_code() != Some(0) {
        return Ok(None);
    }

    let hash = String::from_utf8_lossy(&result.stdout)
        .trim_matches(['\r', '\n'])
        .to_owned();

    Ok(Some(hash))
}

/// 在写事务内执行补丁核对、生成、预检与最终写回。
async fn apply_locked(
    scoped: &GitRunner,
    request: &ApplyPatchRequest,
    reverse: bool,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if !is_current(
        scoped,
        &request.entry,
        request.options,
        &request.fingerprint,
        cancel.clone(),
    )
    .await?
    {
        return Err(WorkingCopyError::StaleSnapshot.into());
    }

    // 补丁在写锁内生成：忽略空白时要读取同一时刻的逐字节整文件 Diff。
    let patch_bytes = writable_patch(scoped, request, reverse, cancel.clone()).await?;

    let mut base_args = vec!["apply".to_owned(), "--whitespace=nowarn".to_owned()];

    if !request.discard {
        base_args.push("--cached".to_owned());
    }

    if reverse {
        base_args.push("--reverse".to_owned());
    }

    let mut check_args = base_args.clone();
    check_args.push("--check".to_owned());
    check_args.push("-".to_owned());

    scoped
        .run(&check_args, Some(&patch_bytes), cancel.clone())
        .await?;

    if !is_current(
        scoped,
        &request.entry,
        request.options,
        &request.fingerprint,
        cancel.clone(),
    )
    .await?
    {
        return Err(WorkingCopyError::StaleSnapshot.into());
    }

    base_args.push("-".to_owned());
    scoped.run(&base_args, Some(&patch_bytes), cancel).await?;
    Ok(())
}

/// 在写事务内加载状态并暂存或取消暂存全部对应条目。
async fn stage_all_locked(
    scoped: &GitRunner,
    staged: bool,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let status = load_status(scoped, false, cancel.clone()).await?;

    let targets: Vec<StatusEntry> = status
        .entries
        .into_iter()
        .filter(|entry| {
            if staged {
                has_unstaged_changes(entry)
            } else {
                has_staged_changes(entry)
            }
        })
        .collect();

    stage(scoped, &targets, staged, cancel).await
}

/// 在写事务内丢弃已跟踪与未跟踪改动。
async fn discard_locked(
    scoped: &GitRunner,
    entries: &[StatusEntry],
    removal: FileRemoval,
    cancel: CancelToken,
) -> Result<Vec<TrashedItem>, WorkingCopyServiceError> {
    let status = load_status(scoped, false, cancel.clone()).await?;
    let mut current = status.entries;

    // 整个未跟踪目录仅在折叠状态下表现为单条 `/` 结尾条目；仍被折叠说明目录内不含已跟踪文件。
    if entries.iter().any(|entry| entry.path.ends_with('/')) {
        let collapsed = load_status(scoped, true, cancel.clone()).await?;

        current.extend(
            collapsed.entries.into_iter().filter(|entry| {
                entry.kind == StatusEntryKind::Untracked && entry.path.ends_with('/')
            }),
        );
    }

    let selected: HashSet<&[u8]> = entries.iter().map(|entry| entry.path.as_bytes()).collect();

    let targets: Vec<StatusEntry> = current
        .into_iter()
        .filter(|entry| selected.contains(entry.path.as_bytes()))
        .collect();

    let tracked: Vec<&StatusEntry> = targets
        .iter()
        .filter(|entry| {
            entry.kind != StatusEntryKind::Untracked && entry.kind != StatusEntryKind::Ignored
        })
        .collect();

    let untracked: Vec<&StatusEntry> = targets
        .iter()
        .filter(|entry| entry.kind == StatusEntryKind::Untracked)
        .collect();

    if !tracked.is_empty() {
        // 空仓库以真实空树为来源，确保新增文件也能恢复为未存在状态。
        let source = if let Some(oid) = &status.branch.oid {
            oid.clone()
        } else {
            let tree_args = vec![
                "hash-object".to_owned(),
                "-w".to_owned(),
                "-t".to_owned(),
                "tree".to_owned(),
                "--stdin".to_owned(),
            ];

            let output = scoped.run(&tree_args, Some(b""), cancel.clone()).await?;

            String::from_utf8_lossy(&output)
                .trim_matches(['\r', '\n'])
                .to_owned()
        };

        let tracked_op_paths = unique_paths(
            tracked
                .iter()
                .flat_map(|entry| operation_paths(entry))
                .collect::<Vec<_>>()
                .iter()
                .map(String::as_str),
        );

        let mut restore_args = vec![
            "--literal-pathspecs".to_owned(),
            "restore".to_owned(),
            format!("--source={source}"),
            "--staged".to_owned(),
            "--worktree".to_owned(),
        ];

        restore_args.extend(PATH_INPUT_OPTIONS.iter().map(|opt| (*opt).to_owned()));

        let input = path_input(&tracked_op_paths);
        scoped
            .run(&restore_args, Some(&input), cancel.clone())
            .await?;
    }

    let tracked_paths: HashSet<&[u8]> = tracked.iter().map(|entry| entry.path.as_bytes()).collect();

    let mut deletions: Vec<String> = unique_paths(
        untracked
            .iter()
            .map(|entry| entry.path.as_str())
            .filter(|path| !tracked_paths.contains(path.as_bytes())),
    );

    // 恢复已跟踪条目后，若仍有待删未跟踪项，再核对状态，避免文件系统别名导致误删。
    if !tracked.is_empty() && !deletions.is_empty() {
        let refreshed = load_status(scoped, false, cancel.clone()).await?;

        let mut still_untracked: HashSet<Vec<u8>> = refreshed
            .entries
            .into_iter()
            .filter(|entry| entry.kind == StatusEntryKind::Untracked)
            .map(|entry| entry.path.into_bytes())
            .collect();

        if deletions.iter().any(|path| path.ends_with('/')) {
            let collapsed = load_status(scoped, true, cancel.clone()).await?;

            still_untracked.extend(
                collapsed
                    .entries
                    .into_iter()
                    .filter(|entry| {
                        entry.kind == StatusEntryKind::Untracked && entry.path.ends_with('/')
                    })
                    .map(|entry| entry.path.into_bytes()),
            );
        }

        deletions.retain(|path| still_untracked.contains(path.as_bytes()));
    }

    deletions.sort();

    remove_paths(scoped, &deletions, removal, cancel).await
}

/// 在同一轮状态范围内读取单文件补丁，不额外请求状态或复用其它快照的排除项。
async fn scoped_patch(
    runner: &GitRunner,
    entry: &StatusEntry,
    side: DiffSide,
    options: DiffOptions,
    paths: &[String],
    cancel: CancelToken,
) -> Result<Vec<u8>, WorkingCopyServiceError> {
    let option_args = options.arguments();

    if side == DiffSide::Unstaged && entry.kind == StatusEntryKind::Untracked {
        if entry.path.ends_with('/') {
            return Err(WorkingCopyError::UnsupportedFile.into());
        }

        let mut args = vec!["diff".to_owned(), "--no-index".to_owned()];
        args.extend(DIFF_ARGUMENTS.iter().map(|arg| (*arg).to_owned()));
        args.extend(option_args);
        args.push("--".to_owned());
        args.push(runner.null_device_path().to_owned());
        args.push(entry.path.clone());

        let exec_options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 1],
            ..GitExecutionOptions::default()
        };

        let result = runner
            .execute(&args, None, &exec_options, None, cancel)
            .await?;

        return Ok(result.stdout);
    }

    let mut args = vec!["--no-literal-pathspecs".to_owned(), "diff".to_owned()];

    if side == DiffSide::Staged {
        args.push("--cached".to_owned());
    }

    args.extend(DIFF_ARGUMENTS.iter().map(|arg| (*arg).to_owned()));
    args.extend(option_args);
    args.push("--".to_owned());
    args.extend(paths.iter().cloned());

    Ok(runner.run(&args, None, cancel).await?)
}

/// 生成可用于 `git apply` 的补丁字节：普通模式直接重组，忽略空白时在逐字节整文件 Diff 中匹配对应改动。
async fn writable_patch(
    runner: &GitRunner,
    request: &ApplyPatchRequest,
    reverse: bool,
    cancel: CancelToken,
) -> Result<Vec<u8>, WorkingCopyServiceError> {
    let Some(hunk_input) = &request.hunk_input else {
        return Err(WorkingCopyError::InvalidSelection.into());
    };

    if !request.has_valid_target {
        return Err(WorkingCopyError::InvalidSelection.into());
    }

    if !request.options.ignores_whitespace {
        return Ok(build_hunk_patch(
            &request.entry.path,
            hunk_input,
            &request.selected_lines,
            reverse,
        )?);
    }

    let shown: Vec<MatchLineInput> = request
        .shown_lines
        .iter()
        .filter(|line| {
            line.is_change()
                && (request.selected_lines.is_empty() || request.selected_lines.contains(&line.id))
        })
        .cloned()
        .collect();

    // 整文件上下文让全部改动落在同一块内，跨空白相隔的行也能一次匹配并写回。
    let exact_options = DiffOptions {
        shows_entire_file: true,
        ..DiffOptions::default()
    };

    let exact_patch = patch(runner, &request.entry, request.side, exact_options, cancel).await?;
    let exact = parse_repository_diff(&exact_patch)?;

    if exact.files.len() != 1 {
        return Err(WorkingCopyError::WhitespaceMismatch.into());
    }

    let exact_file = &exact.files[0];

    let match_hunks: Vec<MatchHunkInput> = exact_file
        .hunks
        .iter()
        .map(|hunk| MatchHunkInput {
            id: hunk.id,
            lines: hunk
                .lines
                .iter()
                .map(|line| {
                    let start = line.content_start as usize;
                    let end = start + line.content_len as usize;

                    MatchLineInput {
                        id: line.id,
                        prefix: line.prefix,
                        content: exact_patch[start..end].to_vec(),
                        old_number: line.old_number,
                        new_number: line.new_number,
                        is_combined: line.combined.is_some(),
                    }
                })
                .collect(),
            is_combined: hunk.combined_ranges.is_some(),
        })
        .collect();

    let Some(matched) = match_diff_changes(&match_hunks, &shown) else {
        return Err(WorkingCopyError::WhitespaceMismatch.into());
    };

    let target_hunk = exact_file
        .hunks
        .iter()
        .find(|hunk| hunk.id == matched.hunk_id)
        .ok_or(WorkingCopyError::InvalidSelection)?;

    let raw_start = target_hunk.raw_start as usize;
    let raw_end = raw_start + target_hunk.raw_len as usize;

    let exact_hunk_input = PatchHunkInput {
        old_start: target_hunk.old_start,
        new_start: target_hunk.new_start,
        raw_content: exact_patch[raw_start..raw_end].to_vec(),
        is_combined: target_hunk.combined_ranges.is_some(),
        is_single_hunk: exact_file.hunks.len() == 1,
        added_mode: exact_file.added_mode.clone(),
        deleted_mode: exact_file.deleted_mode.clone(),
    };

    Ok(build_hunk_patch(
        &request.entry.path,
        &exact_hunk_input,
        &matched.line_ids,
        reverse,
    )?)
}

/// 校验重命名条目身份：必须匹配同一新旧路径原始 UTF-8 字节与相同的暂存 / 未暂存重命名侧。
fn validate_rename(
    requested: &StatusEntry,
    entries: &[&StatusEntry],
) -> Result<(), WorkingCopyServiceError> {
    if requested.staged != Some(FileChange::Renamed)
        && requested.unstaged != Some(FileChange::Renamed)
    {
        return Ok(());
    }

    let Some(original) = &requested.original_path else {
        return Err(WorkingCopyError::StaleSnapshot.into());
    };

    let valid = entries.iter().any(|candidate| {
        let Some(old) = &candidate.original_path else {
            return false;
        };

        candidate.path.as_bytes() == requested.path.as_bytes()
            && old.as_bytes() == original.as_bytes()
            && (candidate.staged == Some(FileChange::Renamed))
                == (requested.staged == Some(FileChange::Renamed))
            && (candidate.unstaged == Some(FileChange::Renamed))
                == (requested.unstaged == Some(FileChange::Renamed))
    });

    if !valid {
        return Err(WorkingCopyError::StaleSnapshot.into());
    }

    Ok(())
}
