//! 撤销恢复时的未跟踪文件规划、隐藏改动检查及工作区 / 索引恢复逻辑。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use crate::files::strip_windows_verbatim_prefix;
use crate::git::{
    GitExecutionError, GitExecutionOptions, GitLocation, GitRunner, TrashedItem, is_valid_object_id,
};
use crate::runtime::CancelToken;

use super::{
    RepositoryState, StashRecord, TreeEntry, UndoError, nul_list, nul_paths, parse_tree_entries,
};

/// 为避免 Windows 32 KiB 命令行上限，单批最多传递的路径个数。
const PATH_BATCH_SIZE: usize = 256;

/// 为避免超长路径触发命令行长度限制，单批路径总字节数软上限（24 KiB）。
const PATH_BATCH_BYTES: usize = 24 * 1024;

/// 恢复工作区时对未跟踪文件的处理；快照不含未跟踪文件的内容，只有找得回内容的变化才能恢复。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UntrackedPlan {
    /// 在目标状态里是未跟踪文件、现在已被跟踪的路径：只从索引拿掉，文件原样留在磁盘上。
    pub released: Vec<String>,

    /// 现在是未跟踪文件、目标状态里没有的路径：内容找得回，先登记进索引，再随恢复从磁盘删除。
    pub removed: Vec<String>,

    /// 目标状态里的未跟踪文件现在不存在：按储藏里的内容重新写出。
    pub recreated: Vec<TreeEntry>,
}

impl UntrackedPlan {
    /// 是否没有任何需要释放、移除或补回的未跟踪文件处理项。
    pub(crate) fn is_empty(&self) -> bool {
        self.released.is_empty() && self.removed.is_empty() && self.recreated.is_empty()
    }
}

/// 规划未跟踪文件的处理：会被覆盖或删除的磁盘文件，内容必须能从两份快照或储藏里找回；要补回的未跟踪文件必须找得到内容。
///
/// `stash create` 的树也包含从索引删掉、仍留在磁盘上的 HEAD 文件，这些未跟踪文件的内容同样在快照里。
///
/// `trashed` 是经废纸篓移回或重新移进废纸篓的项；它们以及目录里的文件不按快照处理。
pub async fn plan(
    runner: &GitRunner,
    current: &RepositoryState,
    target: &RepositoryState,
    trashed: &[TrashedItem],
    cancel: CancelToken,
) -> Result<UntrackedPlan, UndoError> {
    let untracked_now: HashSet<&str> = current.untracked().into_iter().collect();
    let untracked_then: HashSet<&str> = target.untracked().into_iter().collect();

    // 废纸篓里的项按仓库内的相对路径比较，目录覆盖其中的全部文件。
    let is_remote = matches!(runner.location(), GitLocation::Remote { .. });
    let root = runner.location().path();

    let via_trash: Vec<String> = trashed
        .iter()
        .filter_map(|item| relativize_trashed_path(root, &item.path, is_remote))
        .collect();

    let is_handled = |path: &str| {
        via_trash.iter().any(|trashed_path| {
            path == trashed_path
                || path
                    .strip_prefix(trashed_path.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    };

    // 恢复后成为未跟踪文件的路径，与恢复后不再是未跟踪文件的路径。
    let arriving: Vec<String> = untracked_then
        .difference(&untracked_now)
        .copied()
        .filter(|path| !is_handled(path))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let leaving: Vec<String> = untracked_now
        .difference(&untracked_then)
        .copied()
        .filter(|path| !is_handled(path))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // 目标的已跟踪内容里新出现的路径会写到磁盘上，那里可能已有未跟踪或被忽略的文件。
    let added = added_paths(runner, &current.worktree, &target.worktree, cancel.clone()).await?;
    let occupied = untracked_files(runner, &added, cancel.clone()).await?;

    let concerned: Vec<String> = arriving
        .iter()
        .chain(leaving.iter())
        .chain(occupied.iter())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    if concerned.is_empty() {
        return Ok(UntrackedPlan::default());
    }

    let combined_stashes: Vec<StashRecord> = current
        .stashes
        .iter()
        .chain(target.stashes.iter())
        .cloned()
        .collect();

    // 三项读取互不依赖，并发查询当前树、目标树与储藏里的未跟踪来源。
    let (now, then, sources) = tokio::try_join!(
        entries(runner, &current.worktree, &concerned, cancel.clone()),
        entries(runner, &target.worktree, &concerned, cancel.clone()),
        untracked_sources(runner, &combined_stashes, cancel.clone()),
    )?;

    let mut result = UntrackedPlan::default();

    // 目标的已跟踪内容不含的未跟踪文件：现在被跟踪的留在磁盘上，已经不在的从储藏里补回。
    for path in &arriving {
        if then.contains_key(path) {
            continue;
        }

        if now.contains_key(path) {
            result.released.push(path.clone());
        } else if let Some(source) = sources.get(path) {
            result.recreated.push(source.clone());
        } else {
            return Err(UndoError::UntrackedFiles);
        }
    }

    // 会被覆盖或删除的磁盘文件，内容必须是三处来源之一。
    let exposed: Vec<String> = leaving
        .iter()
        .chain(occupied.iter())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    if !exposed.is_empty() {
        let hashes = match content_hashes(runner, &exposed, cancel).await {
            Ok(hashes) => hashes,

            Err(UndoError::Execution(GitExecutionError::Git(git_err)))
                if !git_err.is_cancelled() =>
            {
                return Err(UndoError::UntrackedFiles);
            }

            Err(UndoError::MalformedOutput(_)) => return Err(UndoError::UntrackedFiles),

            Err(other) => return Err(other),
        };

        for (path, hash) in exposed.iter().zip(hashes.iter()) {
            let matches_now = now.get(path).map(|entry| &entry.object_id) == Some(hash);
            let matches_then = then.get(path).map(|entry| &entry.object_id) == Some(hash);
            let matches_source = sources.get(path).map(|entry| &entry.object_id) == Some(hash);

            if !matches_now && !matches_then && !matches_source {
                return Err(UndoError::UntrackedFiles);
            }
        }
    }

    result.removed = leaving
        .into_iter()
        .filter(|path| !then.contains_key(path))
        .collect();

    Ok(result)
}

/// 恢复会改写所有与目标不同的已跟踪文件：标为 assume-unchanged 的文件不能有快照看不到的改动，skip-worktree 不支持。
pub async fn check_hidden_changes(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let listing = runner
        .run(
            &["ls-files".to_owned(), "-v".to_owned(), "-z".to_owned()],
            None,
            cancel.clone(),
        )
        .await?;

    let mut assumed = Vec::new();

    for record in listing
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
    {
        let text = String::from_utf8_lossy(record);
        let mut chars = text.chars();

        let Some(tag) = chars.next() else {
            return Err(UndoError::MalformedOutput("ls-files".to_owned()));
        };

        if chars.next() != Some(' ') {
            return Err(UndoError::MalformedOutput("ls-files".to_owned()));
        }

        if tag == 'S' || tag == 's' {
            return Err(UndoError::HiddenChanges);
        }

        if tag.is_lowercase() {
            assumed.push(chars.as_str().to_owned());
        }
    }

    if assumed.is_empty() {
        return Ok(());
    }

    let mut objects: HashMap<String, String> = HashMap::new();

    for batch in batch_paths(&assumed) {
        let mut args = vec![
            "--literal-pathspecs".to_owned(),
            "ls-files".to_owned(),
            "-s".to_owned(),
            "-z".to_owned(),
            "--".to_owned(),
        ];

        args.extend(batch.iter().cloned());

        let staged = runner.run(&args, None, cancel.clone()).await?;

        for record in staged
            .split(|&byte| byte == 0)
            .filter(|record| !record.is_empty())
        {
            let text = String::from_utf8_lossy(record);

            let Some((header, path)) = text.split_once('\t') else {
                continue;
            };

            let fields: Vec<&str> = header.split(' ').filter(|part| !part.is_empty()).collect();

            if fields.len() == 3 {
                objects
                    .entry(path.to_owned())
                    .or_insert_with(|| fields[1].to_owned());
            }
        }
    }

    // 文件被删掉时读不出内容，同样当作有看不到的改动。
    let hashes = match content_hashes(runner, &assumed, cancel).await {
        Ok(hashes) => hashes,

        Err(UndoError::Execution(GitExecutionError::Git(git_err))) if git_err.is_cancelled() => {
            return Err(UndoError::Execution(GitExecutionError::Git(git_err)));
        }

        Err(UndoError::Execution(GitExecutionError::Ssh(ssh_err))) => {
            return Err(UndoError::Execution(GitExecutionError::Ssh(ssh_err)));
        }

        Err(_) => return Err(UndoError::HiddenChanges),
    };

    let all_match = assumed
        .iter()
        .zip(hashes.iter())
        .all(|(path, hash)| objects.get(path) == Some(hash));

    if !all_match {
        return Err(UndoError::HiddenChanges);
    }

    Ok(())
}

/// 把索引与已跟踪文件改成目标状态，未跟踪文件按规划处理。
pub async fn restore_files(
    runner: &GitRunner,
    target: &RepositoryState,
    plan: &UntrackedPlan,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    if !plan.released.is_empty() {
        let input = nul_list(&plan.released);

        runner
            .run(
                &[
                    "update-index".to_owned(),
                    "-z".to_owned(),
                    "--force-remove".to_owned(),
                    "--stdin".to_owned(),
                ],
                Some(&input),
                cancel.clone(),
            )
            .await?;
    }

    if !plan.removed.is_empty() {
        let input = nul_list(&plan.removed);

        runner
            .run(
                &[
                    "update-index".to_owned(),
                    "-z".to_owned(),
                    "--add".to_owned(),
                    "--stdin".to_owned(),
                ],
                Some(&input),
                cancel.clone(),
            )
            .await?;
    }

    // 工作区按目标的已跟踪内容整体复位，不在目标里的已跟踪文件从磁盘删除。
    runner
        .run(
            &[
                "read-tree".to_owned(),
                "-u".to_owned(),
                "--reset".to_owned(),
                target.worktree.clone(),
            ],
            None,
            cancel.clone(),
        )
        .await?;

    // 补回的文件随写出更新文件信息，之后的单树合并才能把它们移出索引。
    if !plan.recreated.is_empty() {
        let records: Vec<String> = plan
            .recreated
            .iter()
            .map(|entry| format!("{} {}\t{}", entry.mode, entry.object_id, entry.path))
            .collect();

        let record_input = nul_list(&records);

        runner
            .run(
                &[
                    "update-index".to_owned(),
                    "-z".to_owned(),
                    "--index-info".to_owned(),
                ],
                Some(&record_input),
                cancel.clone(),
            )
            .await?;

        let paths: Vec<String> = plan
            .recreated
            .iter()
            .map(|entry| entry.path.clone())
            .collect();

        let path_input = nul_list(&paths);

        runner
            .run(
                &[
                    "checkout-index".to_owned(),
                    "-f".to_owned(),
                    "-u".to_owned(),
                    "-z".to_owned(),
                    "--stdin".to_owned(),
                ],
                Some(&path_input),
                cancel.clone(),
            )
            .await?;
    }

    // 目标索引与目标工作区树相同且无补回项时，前一步 `read-tree -u --reset` 已同步同一棵树。
    if target.index != target.worktree || !plan.recreated.is_empty() {
        // 单树合并换成目标索引，内容没变的条目保留原有的文件信息。
        runner
            .run(
                &[
                    "read-tree".to_owned(),
                    "-m".to_owned(),
                    target.index.clone(),
                ],
                None,
                cancel.clone(),
            )
            .await?;
    }

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    runner
        .execute(
            &[
                "update-index".to_owned(),
                "-q".to_owned(),
                "--refresh".to_owned(),
            ],
            None,
            &options,
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 目标树比现状树多出的文件路径。
async fn added_paths(
    runner: &GitRunner,
    current: &str,
    target: &str,
    cancel: CancelToken,
) -> Result<Vec<String>, UndoError> {
    if current == target {
        return Ok(Vec::new());
    }

    let output = runner
        .run(
            &[
                "diff-tree".to_owned(),
                "-r".to_owned(),
                "-z".to_owned(),
                "--name-only".to_owned(),
                "--no-renames".to_owned(),
                "--diff-filter=A".to_owned(),
                current.to_owned(),
                target.to_owned(),
            ],
            None,
            cancel,
        )
        .await?;

    Ok(nul_paths(&output))
}

/// 给定路径中磁盘上存在、又不在索引里的文件，包括被忽略的文件。
async fn untracked_files(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<Vec<String>, UndoError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut found = Vec::new();

    for batch in batch_paths(paths) {
        let mut args = vec![
            "--literal-pathspecs".to_owned(),
            "ls-files".to_owned(),
            "-z".to_owned(),
            "--others".to_owned(),
            "--".to_owned(),
        ];

        args.extend(batch.iter().cloned());

        let output = runner.run(&args, None, cancel.clone()).await?;
        found.extend(nul_paths(&output));
    }

    Ok(found)
}

/// 树里给定路径的文件，以路径为键；不在树里的路径没有对应的值。
async fn entries(
    runner: &GitRunner,
    tree: &str,
    paths: &[String],
    cancel: CancelToken,
) -> Result<HashMap<String, TreeEntry>, UndoError> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }

    let wanted: HashSet<&str> = paths.iter().map(String::as_str).collect();
    let mut map = HashMap::new();

    for batch in batch_paths(paths) {
        let mut args = vec![
            "--literal-pathspecs".to_owned(),
            "ls-tree".to_owned(),
            "-r".to_owned(),
            "-z".to_owned(),
            "--full-tree".to_owned(),
            tree.to_owned(),
            "--".to_owned(),
        ];

        args.extend(batch.iter().cloned());

        let output = runner.run(&args, None, cancel.clone()).await?;

        for entry in parse_tree_entries(&output)? {
            if entry.entry_type == "blob" && wanted.contains(entry.path.as_str()) {
                map.entry(entry.path.clone()).or_insert(entry);
            }
        }
    }

    Ok(map)
}

/// 储藏里随未跟踪文件一起保存的内容，以路径为键；较新的储藏优先。
async fn untracked_sources(
    runner: &GitRunner,
    stashes: &[StashRecord],
    cancel: CancelToken,
) -> Result<HashMap<String, TreeEntry>, UndoError> {
    let mut sources: HashMap<String, TreeEntry> = HashMap::new();
    let mut seen: HashSet<&str> = HashSet::new();

    for commit in stashes
        .iter()
        .filter_map(|record| record.untracked.as_deref())
    {
        if !seen.insert(commit) {
            continue;
        }

        let listing = runner
            .run(
                &[
                    "ls-tree".to_owned(),
                    "-r".to_owned(),
                    "-z".to_owned(),
                    "--full-tree".to_owned(),
                    commit.to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await?;

        for entry in parse_tree_entries(&listing)? {
            if entry.entry_type == "blob" {
                sources.entry(entry.path.clone()).or_insert(entry);
            }
        }
    }

    Ok(sources)
}

/// 文件内容按仓库的过滤规则算出的 blob 哈希，与给定路径一一对应；只计算，不写入对象库。
async fn content_hashes(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<Vec<String>, UndoError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut all_hashes = Vec::with_capacity(paths.len());

    for batch in batch_paths(paths) {
        let mut args = vec!["hash-object".to_owned(), "--".to_owned()];
        args.extend(batch.iter().cloned());

        let output = runner.run(&args, None, cancel.clone()).await?;
        let text = String::from_utf8_lossy(&output);

        let hashes: Vec<String> = text
            .split('\n')
            .filter(|line| !line.is_empty())
            .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
            .collect();

        if hashes.len() != batch.len() || !hashes.iter().all(|hash| is_valid_object_id(hash)) {
            return Err(UndoError::MalformedOutput("hash-object".to_owned()));
        }

        all_hashes.extend(hashes);
    }

    Ok(all_hashes)
}

/// 把废纸篓路径相对化为仓库内 POSIX 路径；按路径所属平台处理分隔符，不在仓库根目录下时返回 `None`。
fn relativize_trashed_path(root: &str, item_path: &str, is_remote: bool) -> Option<String> {
    if !is_remote
        && (cfg!(windows)
            || (is_windows_style_raw_path(root) && is_windows_style_raw_path(item_path)))
    {
        let root_norm = normalize_windows_slash_path(root);
        let item_norm = normalize_windows_slash_path(item_path);
        let prefix = format!("{root_norm}/");

        return strip_case_insensitive_prefix(&item_norm, &prefix);
    }

    // 远端与 Unix / macOS 本机 POSIX 路径保留原始 `\` 且不做逐字前缀剥离，按区分大小写方式匹配前缀。
    let prefix = format!("{}/", root.trim_end_matches('/'));

    item_path
        .strip_prefix(&prefix)
        .filter(|relative| !relative.is_empty())
        .map(str::to_owned)
}

/// 剥离 Windows 逐字路径前缀、统一斜杠为 `/` 并去掉末尾斜杠。
fn normalize_windows_slash_path(raw: &str) -> String {
    let stripped = strip_windows_verbatim_prefix(Path::new(raw));

    stripped
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned()
}

/// 判断原始路径是否带有 Windows 逐字 / UNC 前缀（`\\...`）或盘符前缀（如 `C:\...`、`C:/...`）。
fn is_windows_style_raw_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();

    raw.starts_with(r"\\")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// 按字符逐个执行不区分大小写的前缀剥离，并保留剩余相对路径的原始大小写。
fn strip_case_insensitive_prefix(path: &str, prefix: &str) -> Option<String> {
    let mut path_chars = path.char_indices();

    for prefix_ch in prefix.chars() {
        let (_, path_ch) = path_chars.next()?;

        if !path_ch.to_lowercase().eq(prefix_ch.to_lowercase()) {
            return None;
        }
    }

    let (rest_start, _) = path_chars.next()?;
    Some(path[rest_start..].to_owned())
}

/// 按数量上限与字节预算将路径列表切分为安全批次，避免超出平台命令行长度限制。
fn batch_paths(paths: &[String]) -> Vec<&[String]> {
    let mut batches = Vec::new();
    let mut start = 0usize;

    while start < paths.len() {
        let mut end = start;
        let mut bytes = 0usize;

        while end < paths.len() && end - start < PATH_BATCH_SIZE {
            let cost = paths[end].len() + 1;

            if end > start && bytes + cost > PATH_BATCH_BYTES {
                break;
            }

            bytes += cost;
            end += 1;
        }

        batches.push(&paths[start..end]);
        start = end;
    }

    batches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relativize_trashed_path_supports_local_windows_and_remote_posix() {
        assert_eq!(
            relativize_trashed_path("/tmp/repo", "/tmp/repo/dir/a.txt", false).as_deref(),
            Some("dir/a.txt")
        );

        assert_eq!(
            relativize_trashed_path(
                r"\\?\C:\Users\dev\repo\",
                r"C:\Users\dev\repo\sub\file.txt",
                false
            )
            .as_deref(),
            Some("sub/file.txt")
        );

        assert_eq!(
            relativize_trashed_path(
                r"\\?\C:\Users\dev\repo\",
                r"c:\users\dev\repo\sub\File.txt",
                false
            )
            .as_deref(),
            Some("sub/File.txt")
        );

        assert_eq!(
            relativize_trashed_path(
                r"\\?\UNC\server\share\repo",
                r"\\SERVER\Share\repo\a\b.txt",
                false
            )
            .as_deref(),
            Some("a/b.txt")
        );

        #[cfg(unix)]
        assert_eq!(
            relativize_trashed_path("/Tmp/repo", "/tmp/repo/a.txt", false),
            None
        );

        #[cfg(unix)]
        assert_eq!(
            relativize_trashed_path("/tmp/repo", r"/tmp/repo/a\b", false).as_deref(),
            Some(r"a\b")
        );

        #[cfg(unix)]
        assert_eq!(
            relativize_trashed_path("/tmp/repo", r"/tmp/repo/dir/a\b", false).as_deref(),
            Some(r"dir/a\b")
        );

        #[cfg(unix)]
        assert_eq!(
            relativize_trashed_path("/tmp/repo", r"/tmp/repo/dir\sub/a\b", false).as_deref(),
            Some(r"dir\sub/a\b")
        );

        #[cfg(unix)]
        assert_eq!(
            relativize_trashed_path("/", r"/a\b", false).as_deref(),
            Some(r"a\b")
        );

        #[cfg(unix)]
        assert_eq!(relativize_trashed_path("/", "/", false), None);

        assert_eq!(
            relativize_trashed_path("/srv/repo/", "/srv/repo/a/b.txt", true).as_deref(),
            Some("a/b.txt")
        );

        assert_eq!(
            relativize_trashed_path("/srv/repo", r"/srv/repo/a\b", true).as_deref(),
            Some(r"a\b")
        );

        assert_eq!(
            relativize_trashed_path("/srv/repo/", r"/srv/repo/dir\sub/a\b", true).as_deref(),
            Some(r"dir\sub/a\b")
        );

        assert_eq!(
            relativize_trashed_path("/srv/repo", "/srv/other/a.txt", true),
            None
        );
    }

    #[test]
    fn batch_paths_respects_count_and_byte_limits() {
        let many: Vec<String> = (0..300).map(|index| format!("file-{index}.txt")).collect();
        let batches = batch_paths(&many);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), 256);
        assert_eq!(batches[1].len(), 44);

        let huge_single = vec!["a".repeat(30_000)];
        let huge_batches = batch_paths(&huge_single);
        assert_eq!(huge_batches.len(), 1);
        assert_eq!(huge_batches[0].len(), 1);
    }
}
