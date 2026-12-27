//! 工作区文件删除、撤销删除、停止跟踪、重命名、标记维护、忽略规则与补丁前像校验服务。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use memchr::memchr;
use unicode_normalization::UnicodeNormalization;

use crate::files::{PathInspection, RepositoryFileError, RepositoryFiles};
use crate::git::{GitExecutionOptions, GitRunner, TrashedItem};
use crate::runtime::CancelToken;

use super::types::{
    FileRemoval, IgnoreFile, IgnorePatternScope, PATH_INPUT_OPTIONS, TrackedIndexEntries,
    parse_ls_files_verbose, parse_tracked_index_entries, path_input, unique_paths,
};
use super::{WorkingCopyFileError, WorkingCopyServiceError, preimages};

/// 查询指定路径下已跟踪文件的索引项与 assume-unchanged 标记；目录展开成其中的文件。
pub async fn tracked_index_entries(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<TrackedIndexEntries, WorkingCopyServiceError> {
    if paths.is_empty() {
        return Ok(TrackedIndexEntries::default());
    }

    let mut args = vec![
        "--literal-pathspecs".to_owned(),
        "ls-files".to_owned(),
        "-s".to_owned(),
        "-v".to_owned(),
        "-z".to_owned(),
        "--".to_owned(),
    ];

    args.extend(
        paths
            .iter()
            .map(|path| path.strip_suffix('/').unwrap_or(path).to_owned()),
    );

    let output = runner.run(&args, None, cancel).await?;
    parse_tracked_index_entries(&output)
}

/// 从磁盘移走文件或目录：移进废纸篓或永久删除；以 `/` 结尾的目录整个移走。
pub async fn remove_paths(
    runner: &GitRunner,
    paths: &[String],
    removal: FileRemoval,
    cancel: CancelToken,
) -> Result<Vec<TrashedItem>, WorkingCopyServiceError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    let files = RepositoryFiles::new(runner.clone());

    if removal == FileRemoval::Trash {
        let abs_paths: Vec<String> = paths
            .iter()
            .map(|path| {
                let trimmed = path.strip_suffix('/').unwrap_or(path);
                join_repository_path(runner, trimmed)
            })
            .collect();

        return Ok(files.move_to_trash(&abs_paths, &cancel).await?);
    }

    // 永久删除仅直接移除文件；整个目录交由 `git clean` 清理，确保嵌套仓库被安全跳过。
    let file_abs_paths: Vec<String> = paths
        .iter()
        .filter(|path| !path.ends_with('/'))
        .map(|path| join_repository_path(runner, path))
        .collect();

    files.remove(&file_abs_paths, cancel.clone()).await?;

    let directories: Vec<&str> = paths
        .iter()
        .filter(|path| path.ends_with('/'))
        .map(String::as_str)
        .collect();

    if !directories.is_empty() {
        let mut clean_args = vec![
            "--literal-pathspecs".to_owned(),
            "clean".to_owned(),
            "-q".to_owned(),
            "-f".to_owned(),
            "-d".to_owned(),
            "-x".to_owned(),
            "--".to_owned(),
        ];

        clean_args.extend(directories.into_iter().map(str::to_owned));
        runner.run(&clean_args, None, cancel).await?;
    }

    Ok(Vec::new())
}

/// 删除工作区文件与目录，并将其中已跟踪文件从索引移除；部分失败或取消后已移走部分项时返回 `FileDeletion`。
pub async fn delete(
    runner: &GitRunner,
    paths: &[String],
    removal: FileRemoval,
    cancel: CancelToken,
) -> Result<Vec<TrashedItem>, WorkingCopyServiceError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(delete_locked(&scoped, paths, removal, cancel).await)
        })
        .await?
}

/// 撤销删除：先确认原位置与索引均未重新出现目标路径，再将废纸篓项放回并恢复索引项与 assume-unchanged 标记。
pub async fn restore_deleted(
    runner: &GitRunner,
    trashed: &[TrashedItem],
    entries: &TrackedIndexEntries,
    contents: Option<&str>,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(restore_deleted_locked(&scoped, trashed, entries, contents, cancel).await)
        })
        .await?
}

/// 停止跟踪指定路径：仅从暂存区移除，工作区文件保留。
pub async fn untrack(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if paths.is_empty() {
        return Ok(());
    }

    let unique = unique_paths(paths.iter().map(String::as_str));

    let mut args = vec![
        "--literal-pathspecs".to_owned(),
        "rm".to_owned(),
        "-q".to_owned(),
        "-f".to_owned(),
        "-r".to_owned(),
        "--cached".to_owned(),
        "--ignore-unmatch".to_owned(),
    ];

    args.extend(PATH_INPUT_OPTIONS.iter().map(|opt| (*opt).to_owned()));

    let input = path_input(&unique);
    runner.run(&args, Some(&input), cancel).await?;
    Ok(())
}

/// 移动或重命名文件：已跟踪文件走 `git mv`（仅改大小写时自动加 `-f`），未跟踪文件走 `RepositoryFiles::move_file`。
pub async fn move_path(
    runner: &GitRunner,
    path: &str,
    destination: &str,
    tracked: bool,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if path == destination {
        return Ok(());
    }

    if !tracked {
        let src = join_repository_path(runner, path);
        let dst = join_repository_path(runner, destination);

        return RepositoryFiles::new(runner.clone())
            .move_file(&src, &dst, cancel)
            .await
            .map_err(|error| match error {
                RepositoryFileError::DestinationExists => WorkingCopyServiceError::WorkingCopyFile(
                    WorkingCopyFileError::DestinationExists,
                ),

                other => WorkingCopyServiceError::File(other),
            });
    }

    let case_only = path.to_lowercase() == destination.to_lowercase();
    let mut args = vec!["mv".to_owned()];

    if case_only {
        args.push("-f".to_owned());
    }

    args.push("--".to_owned());
    args.push(path.to_owned());
    args.push(destination.to_owned());

    runner.run(&args, None, cancel).await?;
    Ok(())
}

/// 设置或清除 assume-unchanged 标记；若存在不在暂存区的路径则整批失败。
pub async fn set_assume_unchanged(
    runner: &GitRunner,
    paths: &[String],
    assume_unchanged: bool,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if paths.is_empty() {
        return Ok(());
    }

    let unique = unique_paths(paths.iter().map(String::as_str));

    let flag = if assume_unchanged {
        "--assume-unchanged"
    } else {
        "--no-assume-unchanged"
    };

    let args = vec![
        "update-index".to_owned(),
        flag.to_owned(),
        "-z".to_owned(),
        "--stdin".to_owned(),
    ];

    let input = path_input(&unique);
    runner.run(&args, Some(&input), cancel).await?;
    Ok(())
}

/// 查询指定路径里当前已标为 assume-unchanged 的路径；不在暂存区的路径不会出现。
pub async fn assumed_unchanged(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<Vec<String>, WorkingCopyServiceError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut args = vec![
        "--literal-pathspecs".to_owned(),
        "ls-files".to_owned(),
        "-z".to_owned(),
        "-v".to_owned(),
        "--".to_owned(),
    ];

    args.extend(paths.iter().cloned());

    let output = runner.run(&args, None, cancel).await?;

    let filtered = parse_ls_files_verbose(&output)?
        .into_iter()
        .filter(|entry| entry.assume_unchanged)
        .map(|entry| entry.path)
        .collect();

    Ok(filtered)
}

/// 查询指定路径中 Git 视为二进制的文件（内容含 NUL 或属性取消了 `text`）。
pub async fn binary_paths(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<Vec<String>, WorkingCopyServiceError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut args = vec![
        "--literal-pathspecs".to_owned(),
        "ls-files".to_owned(),
        "-z".to_owned(),
        "--eol".to_owned(),
        "--".to_owned(),
    ];

    args.extend(paths.iter().cloned());

    let output = runner.run(&args, None, cancel).await?;
    parse_binary_paths_eol(&output)
}

/// 解析 `ls-files -z --eol` 的输出：每条记录是 “i/… w/… attr/…”、Tab 与路径。
pub fn parse_binary_paths_eol(output: &[u8]) -> Result<Vec<String>, WorkingCopyServiceError> {
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut paths = Vec::new();

    for record in output
        .split(|&byte| byte == 0)
        .filter(|seg| !seg.is_empty())
    {
        let Some(tab) = memchr(b'\t', record) else {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files --eol".to_owned(),
            ));
        };

        let header = String::from_utf8_lossy(&record[..tab]);
        let fields: Vec<&str> = header.split(' ').filter(|part| !part.is_empty()).collect();

        if !fields.first().is_some_and(|first| first.starts_with("i/")) {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files --eol".to_owned(),
            ));
        }

        // 暂存区、工作区或属性栏任意一处为 `-text`，即视为二进制文件。
        if fields
            .iter()
            .any(|field| matches!(*field, "i/-text" | "w/-text" | "attr/-text"))
        {
            let path = String::from_utf8_lossy(&record[tab + 1..]).into_owned();

            if seen.insert(path.as_bytes().to_vec()) {
                paths.push(path);
            }
        }
    }

    Ok(paths)
}

/// 将不重复的忽略规则追加到 `.gitignore` 或 `info/exclude` 末尾；文件不存在时新建。
pub async fn add_ignore_patterns(
    runner: &GitRunner,
    patterns: &[String],
    file: IgnoreFile,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if patterns.is_empty() {
        return Ok(());
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(add_ignore_patterns_locked(&scoped, patterns, file, cancel).await)
        })
        .await?
}

/// 文件名的扩展名：最后一个 `.` 之后的部分；无 `.` 或仅以 `.` 开头的隐藏文件返回空串。
pub fn path_extension(name: &str) -> String {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name[dot + 1..].to_owned(),
        _ => String::new(),
    }
}

/// 由所选路径与范围生成去重后的字面忽略规则；含换行的路径跳过，无扩展名文件不生成类型规则。
pub fn ignore_patterns(paths: &[String], scope: IgnorePatternScope) -> Vec<String> {
    let mut patterns: Vec<String> = Vec::new();

    for path in paths {
        if path.contains('\n') || path.contains('\r') {
            continue;
        }

        let directory = path.ends_with('/');
        let trimmed = if directory {
            &path[..path.len() - 1]
        } else {
            path.as_str()
        };

        let name = trimmed
            .split('/')
            .rfind(|segment| !segment.is_empty())
            .unwrap_or(trimmed);

        let pattern = match scope {
            IgnorePatternScope::Items => {
                let suffix = if directory { "/" } else { "" };
                Some(format!("/{}{suffix}", escaped_pattern(trimmed)))
            }

            IgnorePatternScope::Name => {
                let escaped = escaped_pattern(name);

                let literal = if escaped.starts_with('#') || escaped.starts_with('!') {
                    format!("\\{escaped}")
                } else {
                    escaped
                };

                let suffix = if directory { "/" } else { "" };
                Some(format!("{literal}{suffix}"))
            }

            IgnorePatternScope::Type => {
                let suffix = path_extension(name);

                if directory || suffix.is_empty() {
                    None
                } else {
                    Some(format!("*.{}", escaped_pattern(&suffix)))
                }
            }
        };

        if let Some(rule) = pattern
            && !patterns.contains(&rule)
        {
            patterns.push(rule);
        }
    }

    patterns
}

/// 把补丁应用到工作区：先由 Git 预检，再核对前像哈希与当前文件一致，全通过后正式写入。
pub async fn apply_patch(
    runner: &GitRunner,
    patch: &[u8],
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(apply_patch_locked(&scoped, patch, cancel).await)
        })
        .await?
}

/// 在写事务内执行删除并跟踪中途已移走的项。
async fn delete_locked(
    scoped: &GitRunner,
    paths: &[String],
    removal: FileRemoval,
    cancel: CancelToken,
) -> Result<Vec<TrashedItem>, WorkingCopyServiceError> {
    let tracked = tracked_index_entries(scoped, paths, cancel.clone())
        .await?
        .paths;

    let trashed = match remove_paths(scoped, paths, removal, cancel.clone()).await {
        Ok(items) => items,

        Err(error) => {
            // 移走阶段失败或被取消时，在同一写事务内使用全新未取消令牌核对已从磁盘消失的项。
            if let Some(removed) = removed_paths(scoped, paths).await
                && !removed.is_empty()
            {
                return Err(WorkingCopyServiceError::FileDeletion {
                    removed,
                    removed_all: false,
                    source: Box::new(error),
                });
            }

            return Err(error);
        }
    };

    if tracked.is_empty() {
        return Ok(trashed);
    }

    let args = vec![
        "update-index".to_owned(),
        "-z".to_owned(),
        "--force-remove".to_owned(),
        "--stdin".to_owned(),
    ];

    let input = path_input(&tracked);

    if let Err(error) = scoped.run(&args, Some(&input), cancel).await {
        return Err(WorkingCopyServiceError::FileDeletion {
            removed: paths.to_vec(),
            removed_all: true,
            source: Box::new(error.into()),
        });
    }

    Ok(trashed)
}

/// 查询在当前写事务中已从磁盘移走的路径；检查本身失败时返回 `None`。
async fn removed_paths(scoped: &GitRunner, paths: &[String]) -> Option<Vec<String>> {
    let absolute: Vec<String> = paths
        .iter()
        .map(|path| {
            let trimmed = path.strip_suffix('/').unwrap_or(path);
            join_repository_path(scoped, trimmed)
        })
        .collect();

    let files = RepositoryFiles::new(scoped.clone());

    let flags = files
        .inspect(
            &absolute,
            PathInspection::DirectoryEntry,
            CancelToken::new(),
        )
        .await
        .ok()?;

    Some(
        paths
            .iter()
            .zip(flags)
            .filter(|(_, exists)| !*exists)
            .map(|(path, _)| path.clone())
            .collect(),
    )
}

/// 在写事务内撤销删除，确保全有或全无。
async fn restore_deleted_locked(
    scoped: &GitRunner,
    trashed: &[TrashedItem],
    entries: &TrackedIndexEntries,
    contents: Option<&str>,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    // 按 256 条路径与 24 KiB 参数字节上限分批查询，防止大目录恢复时命令行参数触发 `ARG_MAX`。
    const LS_FILES_BATCH_MAX_PATHS: usize = 256;
    const LS_FILES_BATCH_MAX_BYTES: usize = 24 * 1024;

    if !entries.paths.is_empty() {
        let mut batch: Vec<String> = Vec::new();
        let mut batch_bytes = 0usize;

        for path in &entries.paths {
            let entry_bytes = path.len() + 1;

            if !batch.is_empty()
                && (batch.len() >= LS_FILES_BATCH_MAX_PATHS
                    || batch_bytes + entry_bytes > LS_FILES_BATCH_MAX_BYTES)
            {
                let mut check_args = vec![
                    "--literal-pathspecs".to_owned(),
                    "ls-files".to_owned(),
                    "-z".to_owned(),
                    "--cached".to_owned(),
                    "--others".to_owned(),
                    "--".to_owned(),
                ];

                check_args.append(&mut batch);
                batch_bytes = 0;

                let present = scoped.run(&check_args, None, cancel.clone()).await?;

                if !present.is_empty() {
                    return Err(WorkingCopyServiceError::UndoRepositoryChanged);
                }
            }

            batch.push(path.clone());
            batch_bytes += entry_bytes;
        }

        if !batch.is_empty() {
            let mut check_args = vec![
                "--literal-pathspecs".to_owned(),
                "ls-files".to_owned(),
                "-z".to_owned(),
                "--cached".to_owned(),
                "--others".to_owned(),
                "--".to_owned(),
            ];

            check_args.append(&mut batch);

            let present = scoped.run(&check_args, None, cancel.clone()).await?;

            if !present.is_empty() {
                return Err(WorkingCopyServiceError::UndoRepositoryChanged);
            }
        }
    }

    RepositoryFiles::new(scoped.clone())
        .put_back(trashed, &cancel)
        .await
        .map_err(|error| match error {
            RepositoryFileError::TrashedItemsUnavailable => {
                WorkingCopyServiceError::UndoTrashedItemsUnavailable
            }

            other => WorkingCopyServiceError::File(other),
        })?;

    if entries.records.is_empty() {
        return Ok(());
    }

    let info_args = vec![
        "update-index".to_owned(),
        "-z".to_owned(),
        "--index-info".to_owned(),
    ];

    let info_input = path_input(&entries.records);
    scoped
        .run(&info_args, Some(&info_input), cancel.clone())
        .await?;

    // 永久删除的已跟踪文件只恢复工作区内容，索引已按记录原样重建。
    if let Some(contents_tree) = contents {
        let mut restore_args = vec![
            "--literal-pathspecs".to_owned(),
            "restore".to_owned(),
            format!("--source={contents_tree}"),
            "--worktree".to_owned(),
        ];

        restore_args.extend(PATH_INPUT_OPTIONS.iter().map(|opt| (*opt).to_owned()));

        let restore_input = path_input(&entries.paths);
        scoped
            .run(&restore_args, Some(&restore_input), cancel.clone())
            .await?;
    }

    if !entries.assumed_unchanged.is_empty() {
        let mark_args = vec![
            "update-index".to_owned(),
            "--assume-unchanged".to_owned(),
            "-z".to_owned(),
            "--stdin".to_owned(),
        ];

        let mark_input = path_input(&entries.assumed_unchanged);
        scoped.run(&mark_args, Some(&mark_input), cancel).await?;
    }

    Ok(())
}

/// 在写事务内去重并追加忽略规则。
async fn add_ignore_patterns_locked(
    scoped: &GitRunner,
    patterns: &[String],
    file: IgnoreFile,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let files = RepositoryFiles::new(scoped.clone());
    let path = ignore_file_path(scoped, file, cancel.clone()).await?;

    let existing = files
        .read(std::slice::from_ref(&path), cancel.clone())
        .await?
        .into_iter()
        .next()
        .map(|(_, data)| data)
        .unwrap_or_default();

    // 统一按 NFC 与剥除 CRLF 后的行对比，避免远端 NFD 或 Windows 行尾导致重复写入。
    let existing_text = String::from_utf8_lossy(&existing);

    let existing_lines: HashSet<String> = existing_text
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.strip_suffix('\r')
                .unwrap_or(line)
                .nfc()
                .collect::<String>()
        })
        .collect();

    let mut added_nfc: HashSet<String> = HashSet::new();
    let mut additions: Vec<String> = Vec::new();

    for pattern in patterns {
        let normalized: String = pattern.nfc().collect();

        if !existing_lines.contains(&normalized) && added_nfc.insert(normalized) {
            additions.push(pattern.clone());
        }
    }

    if additions.is_empty() {
        return Ok(());
    }

    let mut data = existing;

    if !data.is_empty() && data.last() != Some(&b'\n') {
        data.push(b'\n');
    }

    let appended = format!("{}\n", additions.join("\n"));
    data.extend_from_slice(appended.as_bytes());

    if file == IgnoreFile::Exclude {
        let directory = parent_directory(scoped, &path);
        files.create_directory(&directory, cancel.clone()).await?;
    }

    files.write(&path, &data, cancel).await?;
    Ok(())
}

/// 解析目标忽略文件在工作区所在机器上的绝对路径。
async fn ignore_file_path(
    runner: &GitRunner,
    file: IgnoreFile,
    cancel: CancelToken,
) -> Result<String, WorkingCopyServiceError> {
    match file {
        IgnoreFile::Gitignore => Ok(join_repository_path(runner, ".gitignore")),

        IgnoreFile::Exclude => {
            let args = vec![
                "rev-parse".to_owned(),
                "--path-format=absolute".to_owned(),
                "--git-path".to_owned(),
                "info/exclude".to_owned(),
            ];

            let output = runner.run(&args, None, cancel).await?;

            let path = String::from_utf8_lossy(&output)
                .trim_matches(['\r', '\n'])
                .to_owned();

            if path.is_empty() || path.contains('\n') || path.contains('\r') {
                return Err(WorkingCopyServiceError::MalformedOutput(
                    "rev-parse".to_owned(),
                ));
            }

            Ok(path)
        }
    }
}

/// 在写事务内预检、核对前像并应用补丁。
async fn apply_patch_locked(
    scoped: &GitRunner,
    patch: &[u8],
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let check_args = vec!["apply".to_owned(), "--check".to_owned(), "-".to_owned()];

    scoped.run(&check_args, Some(patch), cancel.clone()).await?;

    let expected = preimages(patch);

    if !expected.is_empty() {
        let paths: Vec<String> = expected.iter().map(|item| item.path.clone()).collect();
        let hashes = current_hashes(scoped, &paths, cancel.clone()).await?;

        let mismatched: Vec<String> = expected
            .iter()
            .zip(hashes)
            .filter(|(preimage, hash)| {
                !hash
                    .as_deref()
                    .is_some_and(|value| value.starts_with(&preimage.hash))
            })
            .map(|(preimage, _)| preimage.path.clone())
            .collect();

        if !mismatched.is_empty() {
            return Err(WorkingCopyFileError::PatchPreimageMismatch(mismatched).into());
        }
    }

    let apply_args = vec!["apply".to_owned(), "-".to_owned()];
    scoped.run(&apply_args, Some(patch), cancel).await?;
    Ok(())
}

/// 按 Git 清理规则批量计算工作区文件的对象哈希；整批失败时逐个重算以定位缺失文件。
async fn current_hashes(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<Vec<Option<String>>, WorkingCopyServiceError> {
    let mut batch_args = vec!["hash-object".to_owned(), "--".to_owned()];
    batch_args.extend(paths.iter().cloned());

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 128],
        ..GitExecutionOptions::default()
    };

    let batch = runner
        .execute(&batch_args, None, &options, None, cancel.clone())
        .await?;

    let lines: Vec<String> = String::from_utf8_lossy(&batch.stdout)
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
        .collect();

    if batch.exit_code() == Some(0) && lines.len() == paths.len() {
        return Ok(lines.into_iter().map(Some).collect());
    }

    let mut hashes = Vec::with_capacity(paths.len());

    for path in paths {
        let single_args = vec!["hash-object".to_owned(), "--".to_owned(), path.clone()];

        let single = runner
            .execute(&single_args, None, &options, None, cancel.clone())
            .await?;

        let hash = String::from_utf8_lossy(&single.stdout)
            .trim_matches(['\r', '\n'])
            .to_owned();

        let valid = if single.exit_code() == Some(0) && !hash.is_empty() {
            Some(hash)
        } else {
            None
        };

        hashes.push(valid);
    }

    Ok(hashes)
}

/// 将文本转义成字面 `.gitignore` 规则：通配符与反斜杠前加 `\`，行尾空格逐个转义。
fn escaped_pattern(text: &str) -> String {
    let mut result = String::with_capacity(text.len());

    for ch in text.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[') {
            result.push('\\');
        }

        result.push(ch);
    }

    let trailing_spaces = result
        .bytes()
        .rev()
        .take_while(|&byte| byte == b' ')
        .count();

    if trailing_spaces > 0 {
        result.truncate(result.len() - trailing_spaces);

        for _ in 0..trailing_spaces {
            result.push_str("\\ ");
        }
    }

    result
}

/// 提取文件所在父目录；远端按 POSIX `/` 分割，本机交由 `Path::parent` 处理平台分隔符。
fn parent_directory(runner: &GitRunner, path: &str) -> String {
    if runner.location().host().is_some() {
        return match path.rsplit_once('/') {
            Some(("", _)) => "/".to_owned(),
            Some((dir, _)) => dir.to_owned(),
            None => path.to_owned(),
        };
    }

    Path::new(path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|parent| !parent.is_empty())
        .unwrap_or_else(|| path.to_owned())
}

/// 将仓库相对路径拼接为工作区所在机器上的绝对路径；远端按 POSIX 拼接，本机按平台分隔符拼接。
pub(crate) fn join_repository_path(runner: &GitRunner, relative: &str) -> String {
    let root = runner.location().path();

    if runner.location().host().is_some() {
        if root.is_empty() || root.ends_with('/') {
            return format!("{root}{relative}");
        }

        return format!("{root}/{relative}");
    }

    let mut path = PathBuf::from(root);

    for segment in relative.split('/').filter(|seg| !seg.is_empty()) {
        path.push(segment);
    }

    path.to_string_lossy().into_owned()
}
