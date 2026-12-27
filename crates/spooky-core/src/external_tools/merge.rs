//! 外部合并工具的四文件准备、结果变更判定与写回暂存服务。

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::files::RepositoryFiles;
use crate::git::GitRunner;
use crate::runtime::CancelToken;
use crate::working_copy::{ConflictStages, StatusEntry, StatusEntryKind, stage};

use super::files::{read_blob, read_version_contents};
use super::{
    ExternalToolServiceError, RepositoryFileCache, io_error, join_repo_path,
    record_external_tool_outcome,
};

/// 交给外部合并工具的四个本机文件：共同祖先、我方、对方，以及工具写入结果的文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeToolFiles {
    /// 冲突文件在仓库内的相对路径。
    pub path: String,

    /// 共同祖先版本副本路径；两侧各自新增同名文件时是空文件。
    pub base: PathBuf,

    /// 是否有共同祖先版本。
    pub has_base: bool,

    /// 我方版本副本路径。
    pub local: PathBuf,

    /// 对方版本副本路径。
    pub remote: PathBuf,

    /// 工具写入合并结果的文件路径，与原文件同名。
    pub merged: PathBuf,

    /// 准备时工作区里的文件内容，写回前据此核对文件未在别处改过；文件不在工作区时为 `None`。
    pub original: Option<Vec<u8>>,

    /// 写进结果文件的初值字节。
    pub prepared_content: Vec<u8>,

    /// 写好初值后结果文件的修改时间戳（自 `UNIX_EPOCH` 起的纳秒数）。
    pub prepared_modified_ns: Option<i128>,
}

impl MergeToolFiles {
    /// 检查并读取工具产生的合并结果：修改时间晚于准备时或内容与初值不同时返回 `Some`，否则 `None`。
    pub fn result(&self) -> Result<Option<Vec<u8>>, ExternalToolServiceError> {
        let metadata =
            std::fs::metadata(&self.merged).map_err(|err| io_error(&err, &self.merged))?;
        let modified_ns = metadata.modified().ok().map(system_time_nanos);
        let content = std::fs::read(&self.merged).map_err(|err| io_error(&err, &self.merged))?;

        let time_changed = match (modified_ns, self.prepared_modified_ns) {
            (Some(current), Some(prepared)) => current > prepared,
            _ => false,
        };

        if time_changed || content != self.prepared_content {
            Ok(Some(content))
        } else {
            Ok(None)
        }
    }
}

/// 生成带版本标记的副本文件名：`<主名>.<标记>.<扩展名>`，无扩展名或以点开头且无其它点时追加在末尾。
pub fn marked_filename(path: &str, marker: &str) -> String {
    #[cfg(windows)]
    let name = path
        .split(['/', '\\'])
        .rfind(|segment| !segment.is_empty())
        .unwrap_or(path);

    #[cfg(not(windows))]
    let name = path
        .split('/')
        .rfind(|segment| !segment.is_empty())
        .unwrap_or(path);

    // 仅首字符为点号的文件名（如 `.gitignore`）整体视作主名，标记追加在末尾。
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{}.{marker}{}", &name[..dot], &name[dot..]),
        _ => format!("{name}.{marker}"),
    }
}

/// 为两侧均为普通文件的冲突准备外部合并工具所需的四个本机副本。
pub async fn prepare_merge(
    cache: &RepositoryFileCache,
    path: &str,
    conflict: Option<&ConflictStages>,
    cancel: CancelToken,
) -> Result<MergeToolFiles, ExternalToolServiceError> {
    let Some(stages) = conflict else {
        return Err(ExternalToolServiceError::VersionUnavailable);
    };

    if !has_regular_files_on_both_sides(stages) {
        return Err(ExternalToolServiceError::VersionUnavailable);
    }

    let (Some(ours), Some(theirs)) = (stages.ours.as_deref(), stages.theirs.as_deref()) else {
        return Err(ExternalToolServiceError::VersionUnavailable);
    };

    let runner = cache.runner();
    let absolute = join_repo_path(runner.location().path(), path, runner.is_remote())?;
    let base_version = super::FileVersion::Blob(stages.base.clone());
    let child_cancel = CancelToken::new();
    let mut parent_cancelled = cancel.is_cancelled();

    if parent_cancelled {
        child_cancel.cancel();
    }

    // 三方对象与工作区原文件互不依赖，派生独立 Tokio 任务并行读取。
    let base_runner = runner.clone();
    let base_path = path.to_owned();
    let base_cancel = child_cancel.clone();
    let mut base_handle = tokio::spawn(async move {
        read_version_contents(&base_runner, &base_path, &base_version, base_cancel).await
    });

    let ours_runner = runner.clone();
    let ours_id = ours.to_owned();
    let ours_cancel = child_cancel.clone();
    let mut ours_handle =
        tokio::spawn(async move { read_blob(&ours_runner, &ours_id, ours_cancel).await });

    let theirs_runner = runner.clone();
    let theirs_id = theirs.to_owned();
    let theirs_cancel = child_cancel.clone();
    let mut theirs_handle =
        tokio::spawn(async move { read_blob(&theirs_runner, &theirs_id, theirs_cancel).await });

    let worktree_runner = runner.clone();
    let worktree_path = absolute.clone();
    let worktree_cancel = child_cancel.clone();
    let mut worktree_handle = tokio::spawn(async move {
        RepositoryFiles::new(worktree_runner)
            .read(std::slice::from_ref(&worktree_path), worktree_cancel)
            .await
            .map_err(ExternalToolServiceError::from)
    });

    let mut base_outcome = None;
    let mut ours_outcome = None;
    let mut theirs_outcome = None;
    let mut worktree_outcome = None;
    let mut first_error: Option<ExternalToolServiceError> = None;

    // 任一读取失败或父取消触发时立即取消剩余任务，并等待全部任务彻底退出。
    while base_outcome.is_none()
        || ours_outcome.is_none()
        || theirs_outcome.is_none()
        || worktree_outcome.is_none()
    {
        tokio::select! {
            joined = &mut base_handle, if base_outcome.is_none() => {
                base_outcome = Some(record_external_tool_outcome(
                    joined,
                    &mut first_error,
                    &child_cancel,
                ));
            }

            joined = &mut ours_handle, if ours_outcome.is_none() => {
                ours_outcome = Some(record_external_tool_outcome(
                    joined,
                    &mut first_error,
                    &child_cancel,
                ));
            }

            joined = &mut theirs_handle, if theirs_outcome.is_none() => {
                theirs_outcome = Some(record_external_tool_outcome(
                    joined,
                    &mut first_error,
                    &child_cancel,
                ));
            }

            joined = &mut worktree_handle, if worktree_outcome.is_none() => {
                worktree_outcome = Some(record_external_tool_outcome(
                    joined,
                    &mut first_error,
                    &child_cancel,
                ));
            }

            _ = cancel.cancelled(), if !parent_cancelled => {
                parent_cancelled = true;
                child_cancel.cancel();
            }
        }
    }

    if let Some(error) = first_error {
        return Err(error);
    }

    let base_data = base_outcome.expect("base task completed")?;
    let ours_data = ours_outcome.expect("ours task completed")?;
    let theirs_data = theirs_outcome.expect("theirs task completed")?;
    let worktree_entries = worktree_outcome.expect("worktree task completed")?;

    let original = worktree_entries
        .into_iter()
        .find(|(item_path, _)| item_path == &absolute)
        .map(|(_, data)| data);

    let prepared = original.clone().unwrap_or_default();

    // 三方副本保留扩展名并附带版本标记，便于外部合并工具识别标题与语法高亮。
    let base = cache.store(
        base_data.as_deref().unwrap_or(&[]),
        &marked_filename(path, "BASE"),
    )?;
    let local = cache.store(&ours_data, &marked_filename(path, "LOCAL"))?;
    let remote = cache.store(&theirs_data, &marked_filename(path, "REMOTE"))?;
    let merged = cache.store(&prepared, path)?;

    let prepared_modified_ns = std::fs::metadata(&merged)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(system_time_nanos);

    Ok(MergeToolFiles {
        path: path.to_owned(),
        base,
        has_base: stages.base.is_some(),
        local,
        remote,
        merged,
        original,
        prepared_content: prepared,
        prepared_modified_ns,
    })
}

/// 在仓库写锁内核对原文件未改动后备份（可选）、写回合并结果并 `git add` 标记解决。
pub async fn apply_merge_result(
    runner: &GitRunner,
    result: &[u8],
    files: &MergeToolFiles,
    keep_backup: bool,
    overwrite: bool,
    cancel: CancelToken,
) -> Result<(), ExternalToolServiceError> {
    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = tx.runner();
    let files_service = RepositoryFiles::new(scoped.clone());
    let absolute = join_repo_path(scoped.location().path(), &files.path, scoped.is_remote())?;

    let entries = files_service
        .read(std::slice::from_ref(&absolute), cancel.clone())
        .await?;

    let current = entries
        .into_iter()
        .find(|(item_path, _)| item_path == &absolute)
        .map(|(_, data)| data);

    if !overwrite && current.as_deref() != files.original.as_deref() {
        tx.finish();
        return Err(ExternalToolServiceError::FileChanged);
    }

    // 按原工作区内容留存 `.orig` 备份，再覆盖写入合并结果。
    if keep_backup && let Some(current_data) = current {
        let backup_path = format!("{absolute}.orig");

        files_service
            .write(&backup_path, &current_data, cancel.clone())
            .await?;
    }

    files_service
        .write(&absolute, result, cancel.clone())
        .await?;

    let entry = StatusEntry {
        kind: StatusEntryKind::Conflicted,
        path: files.path.clone(),
        original_path: None,
        staged: None,
        unstaged: None,
        conflict: None,
    };

    stage(scoped, &[entry], true, cancel).await?;
    tx.finish();
    Ok(())
}

/// 判断冲突两侧是否均为普通文件（八进制模式以 `100` 开头）。
fn has_regular_files_on_both_sides(stages: &ConflictStages) -> bool {
    stages
        .ours_mode
        .as_deref()
        .is_some_and(|mode| mode.starts_with("100"))
        && stages
            .theirs_mode
            .as_deref()
            .is_some_and(|mode| mode.starts_with("100"))
}

/// 将 `SystemTime` 转换为自 `UNIX_EPOCH` 起的纳秒时间戳。
fn system_time_nanos(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i128::try_from(duration.as_nanos()).unwrap_or(i128::MAX),
        Err(err) => -i128::try_from(err.duration().as_nanos()).unwrap_or(i128::MAX),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn marked_filename_handles_nested_extensions_no_extension_and_dotfiles() {
        assert_eq!(marked_filename("dir/a.tar.gz", "LOCAL"), "a.tar.LOCAL.gz");
        assert_eq!(marked_filename("Makefile", "BASE"), "Makefile.BASE");
        assert_eq!(marked_filename(".gitignore", "REMOTE"), ".gitignore.REMOTE");
        assert_eq!(marked_filename(".env.local", "LOCAL"), ".env.LOCAL.local");
    }

    #[test]
    fn merge_tool_files_result_detects_mtime_or_content_changes() {
        let base = std::env::temp_dir().join(format!("spooky-merge-result-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create temp dir");

        let merged = base.join("merged.txt");
        std::fs::write(&merged, b"initial").expect("write merged");

        // Windows 修改文件时间需要写权限句柄。
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&merged)
            .expect("open merged");
        let t0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        file.set_modified(t0).expect("set initial mtime");
        drop(file);

        let files = MergeToolFiles {
            path: "merged.txt".to_owned(),
            base: base.join("merged.BASE.txt"),
            has_base: true,
            local: base.join("merged.LOCAL.txt"),
            remote: base.join("merged.REMOTE.txt"),
            merged: merged.clone(),
            original: Some(b"initial".to_vec()),
            prepared_content: b"initial".to_vec(),
            prepared_modified_ns: Some(system_time_nanos(t0)),
        };

        assert_eq!(files.result().expect("unchanged check"), None);

        // 仅修改时间为更晚但内容相同时（例如用户未改内容直接保存），同样视作产生了结果（Windows 修改文件时间需要写权限句柄）。
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&merged)
            .expect("open merged");
        file.set_modified(t0 + Duration::from_secs(2))
            .expect("advance mtime");
        drop(file);

        assert_eq!(
            files.result().expect("mtime changed"),
            Some(b"initial".to_vec())
        );

        // 时间回退回原值但内容变化时，仍返回新内容（Windows 修改文件时间需要写权限句柄）。
        std::fs::write(&merged, b"resolved").expect("write new content");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&merged)
            .expect("open merged");
        file.set_modified(t0).expect("reset mtime");
        drop(file);

        assert_eq!(
            files.result().expect("content changed"),
            Some(b"resolved".to_vec())
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
