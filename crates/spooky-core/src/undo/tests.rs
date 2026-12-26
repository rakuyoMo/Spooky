//! 撤销快照（`RepositoryUndo` 与 `files`）及引用 / 远端 / 标签 / 同步反向操作全量测试。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::files::{LocalTrashPort, RepositoryFileError};
use crate::git::test_support::TempGitRepo;
use crate::git::{GitExecutionError, GitExecutionOptions, GitRunner, TrashLog, TrashedItem};
use crate::references::{branches, remotes, tags};
use crate::runtime::CancelToken;
use crate::sync::{self, PushOptions};
use crate::working_copy::{FileRemoval, RepositoryOperationState, load_status};

use super::{
    UndoError, abort, branch_deletion, branch_publication, branch_settings, can_restore, capture,
    remote_removal_record, remote_settings, restore, restore_remote_settings, restore_stashing,
    stopped_operation, tag_publication_lease, undo_add_remote, undo_delete_branch,
    undo_publish_branch, undo_publish_tag, undo_remove_remotes, undo_rename_remote,
    undo_rename_remote_branch,
};

// MARK: - Snapshot & File Safety

/// 覆盖撤销 / 重做往返的 9 种代表性写操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteOperation {
    /// 提交已暂存的改动。
    Commit,

    /// 强制删除本地分支（含分支配置段）。
    DeleteBranch,

    /// 检出其他分支。
    Checkout,

    /// 重命名当前分支（含中文分支名）。
    RenameCurrentBranch,

    /// 变基到另一分支（要求干净工作区）。
    Rebase,

    /// 硬重置回退一个提交。
    Reset,

    /// 弹出储藏并恢复索引。
    StashPop,

    /// 暂存未跟踪文件。
    StageUntracked,

    /// 修改排在前面的分支段（验证整段重写移至配置文件末尾不影响重做核对）。
    PinBranch,
}

/// 内存 + 临时目录实现的跨平台本机废纸篓桩，用于验证 `putting_back` 与 `trashing`。
struct MockLocalTrashPort {
    /// 模拟废纸篓存储目录（位于 `TempGitRepo` 根目录内，随仓库自动清理）。
    trash_dir: PathBuf,

    /// 记录每次移入废纸篓调用传入的路径批次。
    moved_batches: Mutex<Vec<Vec<String>>>,

    /// 记录每次移回原处调用传入的条目批次。
    put_back_batches: Mutex<Vec<Vec<TrashedItem>>>,
}

impl MockLocalTrashPort {
    /// 在指定目录中创建真实的跨平台模拟废纸篓。
    fn new(trash_dir: PathBuf) -> Self {
        std::fs::create_dir_all(&trash_dir).expect("创建模拟废纸篓目录失败");

        Self {
            trash_dir,
            moved_batches: Mutex::new(Vec::new()),
            put_back_batches: Mutex::new(Vec::new()),
        }
    }
}

impl LocalTrashPort for MockLocalTrashPort {
    fn move_to_trash(&self, paths: &[String]) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        let mut batches = self.moved_batches.lock().expect("锁未被毒化");
        batches.push(paths.to_vec());
        let batch_id = batches.len();
        drop(batches);

        let mut items = Vec::with_capacity(paths.len());

        for (index, path) in paths.iter().enumerate() {
            let dest = self
                .trash_dir
                .join(format!("batch-{batch_id}-item-{index}"));

            std::fs::rename(path, &dest).map_err(|err| RepositoryFileError::Io {
                message: err.to_string(),
                path: Some(path.clone()),
            })?;

            items.push(TrashedItem {
                path: path.clone(),
                location: Some(dest.to_string_lossy().into_owned()),
            });
        }

        Ok(items)
    }

    fn put_back(&self, items: &[TrashedItem]) -> Result<(), RepositoryFileError> {
        self.put_back_batches
            .lock()
            .expect("锁未被毒化")
            .push(items.to_vec());

        for item in items {
            let Some(location) = &item.location else {
                return Err(RepositoryFileError::TrashedItemsUnavailable);
            };

            if std::fs::symlink_metadata(location).is_err()
                || std::fs::symlink_metadata(&item.path).is_ok()
            {
                return Err(RepositoryFileError::TrashedItemsUnavailable);
            }

            if let Some(parent) = Path::new(&item.path).parent() {
                std::fs::create_dir_all(parent).map_err(|err| RepositoryFileError::Io {
                    message: err.to_string(),
                    path: Some(item.path.clone()),
                })?;
            }

            std::fs::rename(location, &item.path).map_err(|err| RepositoryFileError::Io {
                message: err.to_string(),
                path: Some(item.path.clone()),
            })?;
        }

        Ok(())
    }
}

/// 验证单个写操作的快照变更、撤销还原与重做一致性，并返回操作后快照。
async fn verify_operation_round_trip(
    operation: WriteOperation,
    runner: &GitRunner,
    before: &super::RepositoryState,
    cancel: &CancelToken,
) -> super::RepositoryState {
    perform_operation(operation, runner, cancel).await;

    let after = capture(runner, cancel.clone())
        .await
        .expect("捕获操作后快照");

    assert_ne!(before, &after, "操作 {operation:?} 应改变仓库状态");

    // 撤销回到操作前的引用、HEAD、储藏、分支配置、索引与工作区。
    restore(runner, before, &after, "undo", &[], &[], cancel.clone())
        .await
        .expect("撤销应成功");

    let undone = capture(runner, cancel.clone())
        .await
        .expect("捕获撤销后快照");

    assert_eq!(&undone, before, "操作 {operation:?} 撤销后状态应一致");

    // 重做回到操作后，验证分支配置段移至文件末尾后仍可通过现状核对。
    restore(runner, &after, before, "redo", &[], &[], cancel.clone())
        .await
        .expect("重做应成功");

    let redone = capture(runner, cancel.clone())
        .await
        .expect("捕获重做后快照");

    assert_eq!(redone, after, "操作 {operation:?} 重做后状态应一致");

    after
}

#[tokio::test]
async fn nine_write_operations_round_trip_and_config_order() {
    let cancel = CancelToken::new();
    let dirty_repo = make_undo_repo(true, None, false).await;
    let dirty_runner = dirty_repo.runner();
    let base_before = capture(&dirty_runner, cancel.clone())
        .await
        .expect("捕获基础快照");

    // 1. 共享同一脏工作区基准的 6 种操作，每次重做后撤销回基础状态。
    for operation in [
        WriteOperation::Commit,
        WriteOperation::DeleteBranch,
        WriteOperation::Checkout,
        WriteOperation::RenameCurrentBranch,
        WriteOperation::Reset,
        WriteOperation::StageUntracked,
    ] {
        let after =
            verify_operation_round_trip(operation, &dirty_runner, &base_before, &cancel).await;

        restore(
            &dirty_runner,
            &base_before,
            &after,
            "undo",
            &[],
            &[],
            cancel.clone(),
        )
        .await
        .expect("复位回基础快照应成功");
    }

    // 2. 弹出储藏（重做后恢复脏工作区）与修改前置分支配置段顺序。
    for operation in [WriteOperation::StashPop, WriteOperation::PinBranch] {
        prepare_operation(operation, &dirty_runner, &cancel).await;

        let before = capture(&dirty_runner, cancel.clone())
            .await
            .expect("捕获操作前快照");

        verify_operation_round_trip(operation, &dirty_runner, &before, &cancel).await;
    }

    // 3. 变基要求干净工作区。
    let clean_repo = make_undo_repo(false, None, false).await;
    let clean_runner = clean_repo.runner();
    let clean_before = capture(&clean_runner, cancel.clone())
        .await
        .expect("捕获干净工作区快照");

    verify_operation_round_trip(
        WriteOperation::Rebase,
        &clean_runner,
        &clean_before,
        &cancel,
    )
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn unix_paths_with_quotes_and_wildcards_round_trip() {
    let cancel = CancelToken::new();
    let repo = make_undo_repo(true, None, true).await;
    let runner = repo.runner();

    let before = capture(&runner, cancel.clone())
        .await
        .expect("捕获操作前快照");

    run_git(
        &runner,
        &["--literal-pathspecs", "add", "--", "dir/引号 \"file\".txt"],
        &cancel,
    )
    .await;

    run_git(
        &runner,
        &["commit", "-q", "-m", "提交特殊字符路径"],
        &cancel,
    )
    .await;

    let after = capture(&runner, cancel.clone())
        .await
        .expect("捕获操作后快照");

    restore(&runner, &before, &after, "undo", &[], &[], cancel.clone())
        .await
        .expect("撤销特殊路径提交");
    assert_eq!(
        capture(&runner, cancel.clone()).await.expect("撤销后状态"),
        before
    );

    restore(&runner, &after, &before, "redo", &[], &[], cancel.clone())
        .await
        .expect("重做特殊路径提交");
    assert_eq!(capture(&runner, cancel).await.expect("重做后状态"), after);
}

#[tokio::test]
async fn sha256_commit_and_untracked_stash_round_trip() {
    let cancel = CancelToken::new();
    let repo = make_undo_repo(true, Some("sha256"), false).await;
    let runner = repo.runner();
    let untracked = repo.path().join("new [1].txt");

    // 1. 验证 SHA-256 仓库下提交的撤销。
    let before_commit = capture(&runner, cancel.clone()).await.expect("提交前快照");

    run_git(&runner, &["commit", "-q", "-m", "提交 \"quoted\""], &cancel).await;

    let after_commit = capture(&runner, cancel.clone()).await.expect("提交后快照");

    assert_eq!(after_commit.index.len(), 64);
    assert_eq!(after_commit.worktree.len(), 64);

    restore(
        &runner,
        &before_commit,
        &after_commit,
        "undo",
        &[],
        &[],
        cancel.clone(),
    )
    .await
    .expect("撤销提交");

    assert_eq!(
        capture(&runner, cancel.clone()).await.expect("撤销后快照"),
        before_commit
    );

    // 2. 验证 `stash push -u` 的撤销（从第 3 个父提交 tree 写回未跟踪文件）与重做。
    let before_stash = capture(&runner, cancel.clone()).await.expect("储藏前快照");

    run_git(&runner, &["stash", "push", "-q", "-u"], &cancel).await;

    let after_stash = capture(&runner, cancel.clone()).await.expect("储藏后快照");

    assert!(!untracked.exists(), "储藏 -u 应收走未跟踪文件");
    assert!(
        after_stash
            .stashes
            .first()
            .and_then(|record| record.untracked.as_ref())
            .is_some()
    );

    restore(
        &runner,
        &before_stash,
        &after_stash,
        "undo",
        &[],
        &[],
        cancel.clone(),
    )
    .await
    .expect("撤销储藏");

    assert_eq!(read_repo_file(&repo, "new [1].txt"), "untracked\n");
    assert!(before_stash.stashes.is_empty());
    assert_eq!(
        capture(&runner, cancel.clone()).await.expect("恢复后快照"),
        before_stash
    );

    restore(
        &runner,
        &after_stash,
        &before_stash,
        "redo",
        &[],
        &[],
        cancel.clone(),
    )
    .await
    .expect("重做储藏");

    assert_eq!(
        capture(&runner, cancel).await.expect("重做后快照"),
        after_stash
    );
    assert!(!untracked.exists(), "重做后应再次收走未跟踪文件");
}

#[tokio::test]
async fn untracked_safety_and_repository_changed_guards() {
    let cancel = CancelToken::new();
    let repo = make_undo_repo(true, None, false).await;
    let runner = repo.runner();

    // 1. 删除未跟踪文件后无法找回内容：`can_restore` 为 false 且 `restore` 返回 `UntrackedFiles`。
    let before_del = capture(&runner, cancel.clone()).await.expect("删前快照");
    std::fs::remove_file(repo.path().join("new [1].txt")).expect("删除未跟踪文件");
    let after_del = capture(&runner, cancel.clone()).await.expect("删后快照");

    assert!(
        !can_restore(&runner, &before_del, &after_del, &[], cancel.clone())
            .await
            .expect("can_restore")
    );

    let err = restore(
        &runner,
        &before_del,
        &after_del,
        "undo",
        &[],
        &[],
        cancel.clone(),
    )
    .await
    .expect_err("缺少未跟踪文件来源应失败");

    assert_eq!(err, UndoError::UntrackedFiles);

    // 2. 已修改过的文件再改一次：status 表面条目相同但树内容不同，拒绝恢复并保留工作区内容。
    let before_commit = after_del;
    run_git(&runner, &["commit", "-q", "-m", "next"], &cancel).await;
    let after_commit = capture(&runner, cancel.clone()).await.expect("提交后快照");

    repo.write_file("dir/文件.txt", b"unstaged again\n");

    let changed_err = restore(
        &runner,
        &before_commit,
        &after_commit,
        "undo",
        &[],
        &[],
        cancel.clone(),
    )
    .await
    .expect_err("仓库内容已变动应拒绝恢复");

    assert_eq!(changed_err, UndoError::RepositoryChanged);
    assert_eq!(
        capture(&runner, cancel.clone())
            .await
            .expect("现状快照")
            .head,
        after_commit.head
    );
    assert_eq!(read_repo_file(&repo, "dir/文件.txt"), "unstaged again\n");

    // 3. 混合重置后变成未跟踪的文件被改写：拒绝覆盖并返回 `UntrackedFiles`，改回原内容后恢复成功。
    run_git(&runner, &["reset", "-q", "--hard", "HEAD"], &cancel).await;

    repo.write_file("added [x].txt", b"added\n");
    run_git(
        &runner,
        &["--literal-pathspecs", "add", "--", "added [x].txt"],
        &cancel,
    )
    .await;
    run_git(&runner, &["commit", "-q", "-m", "add"], &cancel).await;

    let before_reset = capture(&runner, cancel.clone()).await.expect("重置前快照");
    run_git(&runner, &["reset", "-q", "HEAD~1"], &cancel).await;
    let after_reset = capture(&runner, cancel.clone()).await.expect("重置后快照");

    repo.write_file("added [x].txt", b"edited while untracked\n");

    let overwrite_err = restore(
        &runner,
        &before_reset,
        &after_reset,
        "undo",
        &[],
        &[],
        cancel.clone(),
    )
    .await
    .expect_err("不应覆盖内容不同的未跟踪文件");

    assert_eq!(overwrite_err, UndoError::UntrackedFiles);
    assert_eq!(
        read_repo_file(&repo, "added [x].txt"),
        "edited while untracked\n"
    );

    repo.write_file("added [x].txt", b"added\n");

    restore(
        &runner,
        &before_reset,
        &after_reset,
        "undo",
        &[],
        &[],
        cancel.clone(),
    )
    .await
    .expect("改回原内容后应能恢复");

    assert_eq!(
        capture(&runner, cancel).await.expect("恢复后快照"),
        before_reset
    );
}

#[tokio::test]
async fn operation_in_progress_conflicts_abort_and_hidden_changes() {
    let cancel = CancelToken::new();

    // 1. 合并冲突停顿：`capture` 报 `OperationInProgress`、`stopped_operation` 为 `Some(Merge)`、`abort` 恢复。
    let repo = make_undo_repo(false, None, false).await;
    let runner = repo.runner();
    let before_merge = capture(&runner, cancel.clone()).await.expect("合并前快照");

    repo.write_file("other.txt", b"main side\n");
    run_git(&runner, &["commit", "-q", "-a", "-m", "main side"], &cancel).await;
    let before_conflict = capture(&runner, cancel.clone()).await.expect("冲突前快照");

    let merge_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    runner
        .execute(
            &["merge".to_owned(), "-q".to_owned(), "feature".to_owned()],
            None,
            &merge_options,
            None,
            cancel.clone(),
        )
        .await
        .expect("执行冲突合并");

    assert_eq!(
        capture(&runner, cancel.clone())
            .await
            .expect_err("进行中操作"),
        UndoError::OperationInProgress
    );
    assert_eq!(
        stopped_operation(&runner, cancel.clone())
            .await
            .expect("stopped_operation"),
        Some(RepositoryOperationState::Merge)
    );

    abort(&runner, RepositoryOperationState::Merge, cancel.clone())
        .await
        .expect("abort 应成功恢复");

    assert_eq!(
        stopped_operation(&runner, cancel.clone())
            .await
            .expect("中止后 stopped_operation"),
        None
    );
    assert_eq!(
        capture(&runner, cancel.clone()).await.expect("中止后快照"),
        before_conflict
    );

    // 外部已中止后再次 `abort` 应返回 `RepositoryChanged`。
    assert_eq!(
        abort(&runner, RepositoryOperationState::Merge, cancel.clone())
            .await
            .expect_err("无进行中操作时 abort"),
        UndoError::RepositoryChanged
    );

    // 2. 删掉 `MERGE_*` 状态文件仅留冲突索引：`capture` 报 `UnresolvedConflicts`。
    runner
        .execute(
            &["merge".to_owned(), "-q".to_owned(), "feature".to_owned()],
            None,
            &merge_options,
            None,
            cancel.clone(),
        )
        .await
        .expect("再次制造冲突合并");

    for name in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE"] {
        let _ = std::fs::remove_file(repo.path().join(".git").join(name));
    }

    assert_eq!(
        capture(&runner, cancel.clone())
            .await
            .expect_err("仅剩冲突索引"),
        UndoError::UnresolvedConflicts
    );
    assert_eq!(
        stopped_operation(&runner, cancel.clone())
            .await
            .expect("无状态文件时 stopped_operation"),
        None
    );

    // 复位回干净状态以测试隐藏改动。
    let _ = before_merge;
    run_git(&runner, &["reset", "-q", "--hard", "HEAD"], &cancel).await;

    // 3. `assume-unchanged` 文件有不可见改动：拒绝恢复并保留原改动。
    run_git(
        &runner,
        &["update-index", "--assume-unchanged", "--", "other.txt"],
        &cancel,
    )
    .await;
    repo.write_file("other.txt", b"hidden\n");

    let before_assumed = capture(&runner, cancel.clone()).await.expect("隐藏前快照");
    run_git(&runner, &["branch", "topic-assumed"], &cancel).await;
    let after_assumed = capture(&runner, cancel.clone())
        .await
        .expect("建分支后快照");

    let assumed_err = restore(
        &runner,
        &before_assumed,
        &after_assumed,
        "undo",
        &[],
        &[],
        cancel.clone(),
    )
    .await
    .expect_err("assume-unchanged 有隐藏改动应拒绝");

    assert_eq!(assumed_err, UndoError::HiddenChanges);
    assert_eq!(read_repo_file(&repo, "other.txt"), "hidden\n");

    // 4. `skip-worktree` 同样返回 `HiddenChanges` 且保留改动。
    run_git(
        &runner,
        &["update-index", "--no-assume-unchanged", "--", "other.txt"],
        &cancel,
    )
    .await;
    run_git(&runner, &["checkout", "-q", "--", "other.txt"], &cancel).await;

    run_git(
        &runner,
        &["update-index", "--skip-worktree", "--", "other.txt"],
        &cancel,
    )
    .await;
    repo.write_file("other.txt", b"skipped\n");

    let before_skip = capture(&runner, cancel.clone()).await.expect("skip 前快照");
    run_git(&runner, &["branch", "topic-skip"], &cancel).await;
    let after_skip = capture(&runner, cancel.clone()).await.expect("skip 后快照");

    let skip_err = restore(
        &runner,
        &before_skip,
        &after_skip,
        "undo",
        &[],
        &[],
        cancel.clone(),
    )
    .await
    .expect_err("skip-worktree 应拒绝恢复");

    assert_eq!(skip_err, UndoError::HiddenChanges);
    assert_eq!(read_repo_file(&repo, "other.txt"), "skipped\n");

    // 5. 未跟踪文件与隐藏改动同时存在时，`UntrackedFiles` 优先于 `HiddenChanges`。
    repo.write_file("lost-untracked.txt", b"lost\n");

    let before_both = capture(&runner, cancel.clone())
        .await
        .expect("双冲突前快照");

    std::fs::remove_file(repo.path().join("lost-untracked.txt")).expect("删除未跟踪文件");

    let after_both = capture(&runner, cancel.clone())
        .await
        .expect("双冲突后快照");

    let both_err = restore(&runner, &before_both, &after_both, "undo", &[], &[], cancel)
        .await
        .expect_err("未跟踪文件冲突应优先于隐藏改动");

    assert_eq!(both_err, UndoError::UntrackedFiles);
}

#[tokio::test]
async fn restore_stashing_preserves_new_stash_first_and_checks_expected() {
    let cancel = CancelToken::new();
    let repo = make_undo_repo(false, None, false).await;
    let runner = repo.runner();

    // 先保留一条较旧的储藏，验证新储藏排在列表最前面。
    repo.write_file("other.txt", b"older stash\n");
    run_git(
        &runner,
        &["stash", "push", "-q", "-m", "older-stash"],
        &cancel,
    )
    .await;

    let before_reset = capture(&runner, cancel.clone()).await.expect("重置前快照");
    run_git(&runner, &["reset", "-q", "--hard", "HEAD~1"], &cancel).await;

    // 重置后用户在工作区写入已跟踪改动。
    repo.write_file("tracked x.txt", b"local work after reset\n");
    let expected = capture(&runner, cancel.clone())
        .await
        .expect("带本地改动快照");

    // expected 不符时拒绝并保持现状，不新建储藏。
    let mismatch_err = restore_stashing(
        &runner,
        &before_reset,
        &before_reset,
        "undo reset",
        "auto-stash",
        cancel.clone(),
    )
    .await
    .expect_err("expected 不符应拒绝");

    assert_eq!(mismatch_err, UndoError::RepositoryChanged);
    assert_eq!(
        capture(&runner, cancel.clone())
            .await
            .expect("拒绝后快照")
            .stashes
            .len(),
        1
    );

    // 正常带储藏恢复：新储藏位于 stash@{0}，仓库回到 `before_reset`。
    restore_stashing(
        &runner,
        &before_reset,
        &expected,
        "undo reset",
        "reset-undo-stash",
        cancel.clone(),
    )
    .await
    .expect("带储藏恢复应成功");

    let restored = capture(&runner, cancel).await.expect("恢复后快照");

    assert_eq!(restored.head, before_reset.head);
    assert_eq!(restored.index, before_reset.index);
    assert_eq!(restored.worktree, before_reset.worktree);
    assert_eq!(restored.references, before_reset.references);
    assert_eq!(restored.stashes.len(), 2);
    assert!(restored.stashes[0].message.contains("reset-undo-stash"));
    assert!(restored.stashes[1].message.contains("older-stash"));
    assert_eq!(read_repo_file(&repo, "tracked x.txt"), "second\n");
}

#[tokio::test]
async fn trash_put_back_redo_and_unavailable_items() {
    let cancel = CancelToken::new();
    let repo = TempGitRepo::new();
    let trash_dir = repo
        .path()
        .parent()
        .expect("TempGitRepo 父目录")
        .join("mock-trash");
    let port = Arc::new(MockLocalTrashPort::new(trash_dir));

    repo.runtime()
        .set_local_trash_port(Some(Arc::clone(&port) as Arc<dyn LocalTrashPort>));

    let runner = repo.runner();

    repo.write_file("tracked x.txt", b"base\n");
    repo.commit_all("base");

    repo.write_file("tracked x.txt", b"changed\n");
    let untracked_rel = "目录/新 文件 [1].txt";
    repo.write_file(untracked_rel, b"untracked\n");

    let before = capture(&runner, cancel.clone()).await.expect("丢弃前快照");
    let initial_log = TrashLog::new();
    let status = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态");

    let trashed = crate::working_copy::discard(
        &runner.recording(Some(initial_log.clone()), None),
        &status.entries,
        FileRemoval::Trash,
        cancel.clone(),
    )
    .await
    .expect("丢弃并移入废纸篓");

    let after = capture(&runner, cancel.clone()).await.expect("丢弃后快照");
    let expected_abs = repo
        .path()
        .join("目录")
        .join("新 文件 [1].txt")
        .to_string_lossy()
        .into_owned();

    assert_eq!(trashed.len(), 1);
    assert_eq!(trashed[0].path, expected_abs);
    assert_eq!(initial_log.items(), trashed);
    assert!(!repo.path().join(untracked_rel).exists());
    assert!(
        can_restore(&runner, &before, &after, &trashed, cancel.clone())
            .await
            .expect("带废纸篓项应可恢复")
    );

    // 1. 撤销：`putting_back` 把未跟踪文件移回原处，已跟踪改动由快照恢复。
    restore(
        &runner,
        &before,
        &after,
        "undo",
        &trashed,
        &[],
        cancel.clone(),
    )
    .await
    .expect("废纸篓撤销应成功");

    assert_eq!(
        capture(&runner, cancel.clone()).await.expect("撤销后快照"),
        before
    );
    assert_eq!(read_repo_file(&repo, untracked_rel), "untracked\n");
    assert_eq!(read_repo_file(&repo, "tracked x.txt"), "changed\n");

    // 2. 重做：`trashing` 重新移进废纸篓并记录新的位置进 `TrashLog`。
    let redo_log = TrashLog::new();

    restore(
        &runner.recording(Some(redo_log.clone()), None),
        &after,
        &before,
        "redo",
        &[],
        &trashed,
        cancel.clone(),
    )
    .await
    .expect("废纸篓重做应成功");

    let redone_items = redo_log.items();

    assert_eq!(
        capture(&runner, cancel.clone()).await.expect("重做后快照"),
        after
    );
    assert_eq!(redone_items.len(), 1);
    assert_eq!(redone_items[0].path, expected_abs);
    assert_ne!(redone_items[0].location, trashed[0].location);

    let new_location = redone_items[0]
        .location
        .as_deref()
        .expect("重做应产生新废纸篓位置");
    assert!(Path::new(new_location).exists());

    // 3. 废纸篓文件已被删掉时返回 `TrashedItemsUnavailable`，仓库保持重做后状态。
    std::fs::remove_file(new_location).expect("清空模拟废纸篓项");

    let missing_file_err = restore(
        &runner,
        &before,
        &after,
        "undo",
        &redone_items,
        &[],
        cancel.clone(),
    )
    .await
    .expect_err("废纸篓文件不存在应失败");

    assert_eq!(missing_file_err, UndoError::TrashedItemsUnavailable);
    assert_eq!(
        capture(&runner, cancel.clone()).await.expect("保持现状"),
        after
    );

    // 4. `location: None` 时同样返回 `TrashedItemsUnavailable`。
    let unknown_location = [TrashedItem {
        path: expected_abs,
        location: None,
    }];

    let none_loc_err = restore(
        &runner,
        &before,
        &after,
        "undo",
        &unknown_location,
        &[],
        cancel,
    )
    .await
    .expect_err("location 为 None 应失败");

    assert_eq!(none_loc_err, UndoError::TrashedItemsUnavailable);
}

#[cfg(unix)]
#[tokio::test]
async fn unix_backslash_untracked_files_can_restore_and_put_back() {
    let cancel = CancelToken::new();
    let repo = TempGitRepo::new();
    let trash_dir = repo
        .path()
        .parent()
        .expect("TempGitRepo 父目录")
        .join("mock-trash-backslash");
    let port = Arc::new(MockLocalTrashPort::new(trash_dir));

    repo.runtime()
        .set_local_trash_port(Some(Arc::clone(&port) as Arc<dyn LocalTrashPort>));

    let runner = repo.runner();

    // 初始化提交后创建对照组 “ab” 与含反斜杠文件名 “a\b”。
    repo.write_file("tracked.txt", b"base\n");
    repo.commit_all("initial");

    repo.write_file("ab", b"content-ab\n");
    repo.write_file(r"a\b", b"content-a-backslash-b\n");

    let before = capture(&runner, cancel.clone()).await.expect("丢弃前快照");

    let status = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态");

    let entry_ab = status
        .entries
        .iter()
        .find(|entry| entry.path == "ab")
        .cloned()
        .expect("应包含未跟踪文件 ab");

    let entry_backslash = status
        .entries
        .iter()
        .find(|entry| entry.path == r"a\b")
        .cloned()
        .expect(r"应包含未跟踪文件 a\b");

    // 先将 “ab” 移进仓库外模拟废纸篓，再以移出前快照核对 `can_restore`。
    let log_ab = TrashLog::new();
    let trashed_ab = crate::working_copy::discard(
        &runner.recording(Some(log_ab.clone()), None),
        &[entry_ab],
        FileRemoval::Trash,
        cancel.clone(),
    )
    .await
    .expect("移出 ab 到模拟废纸篓");

    assert_eq!(log_ab.items(), trashed_ab);

    let after_ab = capture(&runner, cancel.clone())
        .await
        .expect("移出 ab 后快照");

    assert!(
        can_restore(&runner, &before, &after_ab, &trashed_ab, cancel.clone())
            .await
            .expect("ab 应可通过撤销检查")
    );

    // 再将 “a\b” 移进仓库外模拟废纸篓，分别核对单项及合并撤销检查。
    let log_backslash = TrashLog::new();
    let trashed_backslash = crate::working_copy::discard(
        &runner.recording(Some(log_backslash.clone()), None),
        &[entry_backslash],
        FileRemoval::Trash,
        cancel.clone(),
    )
    .await
    .expect(r"移出 a\b 到模拟废纸篓");

    assert_eq!(log_backslash.items(), trashed_backslash);

    let after_both = capture(&runner, cancel.clone())
        .await
        .expect(r"移出 a\b 后快照");

    assert!(!repo.path().join("ab").exists());
    assert!(!repo.path().join(r"a\b").exists());

    assert!(
        can_restore(
            &runner,
            &after_ab,
            &after_both,
            &trashed_backslash,
            cancel.clone(),
        )
        .await
        .expect(r"a\b 应可通过撤销检查")
    );

    let all_trashed = vec![trashed_ab[0].clone(), trashed_backslash[0].clone()];

    assert!(
        can_restore(&runner, &before, &after_both, &all_trashed, cancel.clone())
            .await
            .expect(r"同时撤销 ab 与 a\b 应可通过检查")
    );

    // 恢复后 “ab” 与 “a\b” 均应回到原路径，且文件名与内容保持原样。
    restore(
        &runner,
        &before,
        &after_both,
        "undo",
        &all_trashed,
        &[],
        cancel.clone(),
    )
    .await
    .expect(r"恢复 ab 与 a\b 应成功");

    assert_eq!(read_repo_file(&repo, "ab"), "content-ab\n");
    assert_eq!(read_repo_file(&repo, r"a\b"), "content-a-backslash-b\n");
    assert!(!repo.path().join("a").exists());
    assert_eq!(capture(&runner, cancel).await.expect("恢复后快照"), before);
}

// MARK: - Remote Config Undo

#[tokio::test]
async fn undo_remove_remotes_restores_two_remotes_sections_refs_and_push_default() {
    let cancel = CancelToken::new();
    let (repo, bare) = make_repo_with_bare_origin("sha1").await;
    let runner = repo.runner();
    let name = add_upstream_remote(&bare, &runner, &cancel).await;

    // main 跟踪含点与中文的远端、推送到 origin，另有与远端无关的设置；
    // topic 跟踪本地 main，配置段排在后面不受删除影响。
    run_git(
        &runner,
        &[
            "branch",
            "-q",
            &format!("--set-upstream-to={name}/main"),
            "main",
        ],
        &cancel,
    )
    .await;
    run_git(
        &runner,
        &["config", "--local", "branch.main.pushRemote", "origin"],
        &cancel,
    )
    .await;
    run_git(
        &runner,
        &["config", "--local", "branch.main.rebase", "true"],
        &cancel,
    )
    .await;
    run_git(
        &runner,
        &["branch", "-q", "--track", "topic", "main"],
        &cancel,
    )
    .await;
    run_git(
        &runner,
        &["config", "--local", "remote.pushDefault", &name],
        &cancel,
    )
    .await;

    let sections_before = local_config_sections(&runner, &cancel).await;
    let refs_before = remote_tracking_refs(&runner, &cancel).await;
    let state_before = capture(&runner, cancel.clone()).await.expect("删除前快照");

    let record = remote_removal_record(
        &runner,
        &[name.clone(), "origin".to_owned()],
        cancel.clone(),
    )
    .await
    .expect("记录删除远端前状态");

    remotes::remove(&runner, &name, cancel.clone())
        .await
        .expect("删除上游远端");
    remotes::remove(&runner, "origin", cancel.clone())
        .await
        .expect("删除 origin");

    assert!(remote_tracking_refs(&runner, &cancel).await.is_empty());

    undo_remove_remotes(&runner, &record, cancel.clone())
        .await
        .expect("撤销删除远端");

    assert_eq!(
        local_config_sections(&runner, &cancel).await,
        sections_before
    );
    assert_eq!(remote_tracking_refs(&runner, &cancel).await, refs_before);
    assert_eq!(
        capture(&runner, cancel).await.expect("撤销后快照"),
        state_before
    );
}

#[tokio::test]
async fn undo_add_rename_and_restore_remote_settings() {
    let cancel = CancelToken::new();
    let (repo, bare) = make_repo_with_bare_origin("sha1").await;
    let bare_str = bare.to_string_lossy().into_owned();
    let runner = repo.runner();

    // 1. 添加远端并撤销。
    remotes::add(&runner, "extra", &bare_str, None, cancel.clone())
        .await
        .expect("添加 extra 远端");
    undo_add_remote(&runner, "extra", cancel.clone())
        .await
        .expect("撤销添加 extra 远端");
    assert!(
        remote_settings(&runner, "extra", cancel.clone())
            .await
            .expect("读取 extra 配置")
            .is_empty()
    );

    // 2. 改名与撤销改名。
    let sections_before = local_config_sections(&runner, &cancel).await;
    let refs_before = remote_tracking_refs(&runner, &cancel).await;

    remotes::rename(&runner, "origin", "fork", cancel.clone())
        .await
        .expect("改名为 fork");
    undo_rename_remote(&runner, "origin", "fork", cancel.clone())
        .await
        .expect("撤销改名");

    assert_eq!(
        local_config_sections(&runner, &cancel).await,
        sections_before
    );
    assert_eq!(remote_tracking_refs(&runner, &cancel).await, refs_before);

    // 3. 修改远端设置与整段恢复，保留 refspec 原有先后顺序。
    let settings = remote_settings(&runner, "origin", cancel.clone())
        .await
        .expect("读取 origin 设置");

    remotes::set_url(&runner, &bare_str, "origin", true, None, cancel.clone())
        .await
        .expect("设置 pushurl");
    remotes::add_refspec(
        &runner,
        "+refs/tags/*:refs/tags/*",
        "origin",
        false,
        cancel.clone(),
    )
    .await
    .expect("添加 fetch refspec");
    remotes::add_refspec(
        &runner,
        "HEAD:refs/for/main",
        "origin",
        true,
        cancel.clone(),
    )
    .await
    .expect("添加 push refspec");
    remotes::set_skips_fetch_all(&runner, true, "origin", cancel.clone())
        .await
        .expect("设置 skipFetchAll");

    assert_ne!(
        local_config_sections(&runner, &cancel).await,
        sections_before
    );

    restore_remote_settings(&runner, &settings, "origin", cancel.clone())
        .await
        .expect("整段恢复 origin 设置");

    assert_eq!(
        local_config_sections(&runner, &cancel).await,
        sections_before
    );
}

#[tokio::test]
async fn remote_undo_rejects_with_repository_changed_when_preconditions_break() {
    let cancel = CancelToken::new();
    let (repo, bare) = make_repo_with_bare_origin("sha1").await;
    let bare_str = bare.to_string_lossy().into_owned();
    let runner = repo.runner();

    // 1. 删除后又加回同名远端。
    let record = remote_removal_record(&runner, &["origin".to_owned()], cancel.clone())
        .await
        .expect("记录删除前状态");

    remotes::remove(&runner, "origin", cancel.clone())
        .await
        .expect("移除 origin");
    remotes::add(&runner, "origin", &bare_str, None, cancel.clone())
        .await
        .expect("重加 origin");

    let sections_with_readded = local_config_sections(&runner, &cancel).await;

    assert_eq!(
        undo_remove_remotes(&runner, &record, cancel.clone())
            .await
            .expect_err("同名远端已存在应拒绝"),
        UndoError::RepositoryChanged
    );
    assert_eq!(
        local_config_sections(&runner, &cancel).await,
        sections_with_readded
    );

    // 2. 删除后分支段中与远端无关的配置发生变化。
    remotes::remove(&runner, "origin", cancel.clone())
        .await
        .expect("再次移除 origin");
    run_git(
        &runner,
        &["config", "--local", "branch.main.rebase", "true"],
        &cancel,
    )
    .await;

    let sections_modified_branch = local_config_sections(&runner, &cancel).await;

    assert_eq!(
        undo_remove_remotes(&runner, &record, cancel.clone())
            .await
            .expect_err("分支无关项改变应拒绝"),
        UndoError::RepositoryChanged
    );
    assert_eq!(
        local_config_sections(&runner, &cancel).await,
        sections_modified_branch
    );

    // 3. 加上的远端已被删；改名前的名字已存在；改设置的远端缺失。
    assert_eq!(
        undo_add_remote(&runner, "origin", cancel.clone())
            .await
            .expect_err("远端已被删应拒绝"),
        UndoError::RepositoryChanged
    );

    remotes::add(&runner, "origin", &bare_str, None, cancel.clone())
        .await
        .expect("加回 origin");
    remotes::add(&runner, "fork", &bare_str, None, cancel.clone())
        .await
        .expect("添加 fork");

    assert_eq!(
        undo_rename_remote(&runner, "origin", "fork", cancel.clone())
            .await
            .expect_err("原名已有远端应拒绝"),
        UndoError::RepositoryChanged
    );
    assert_eq!(
        restore_remote_settings(&runner, &[], "missing", cancel.clone())
            .await
            .expect_err("缺失远端应拒绝"),
        UndoError::RepositoryChanged
    );

    let names: Vec<String> = remotes::configurations(&runner, cancel)
        .await
        .expect("读取远端配置")
        .into_iter()
        .map(|cfg| cfg.name)
        .collect();

    assert_eq!(names, vec!["fork", "origin"]);
}

// MARK: - Publication, Deletion & Rename Inverse Undo

#[tokio::test]
async fn undo_rename_branch_publish_branch_and_publish_tag_against_bare_remote() {
    let cancel = CancelToken::new();
    let (repo, bare) = make_repo_with_bare_origin("sha1").await;
    let runner = repo.runner();
    let remote = repo.runner_at(&bare);

    // 1. 撤销重命名远端分支。
    let original_main = remote_ref_object("refs/heads/main", &remote, &cancel)
        .await
        .expect("origin/main 存在");

    branches::rename_remote_branch(&runner, "main", "origin", "功能/改名", None, cancel.clone())
        .await
        .expect("重命名远端分支");
    assert_eq!(
        remote_head_and_tag_refs(&remote, &cancel).await,
        vec!["refs/heads/功能/改名"]
    );

    undo_rename_remote_branch(&runner, "main", "origin", "功能/改名", None, cancel.clone())
        .await
        .expect("撤销重命名远端分支");
    assert_eq!(
        remote_head_and_tag_refs(&remote, &cancel).await,
        vec!["refs/heads/main"]
    );
    assert_eq!(
        remote_ref_object("refs/heads/main", &remote, &cancel).await,
        Some(original_main)
    );

    // 2. 撤销发布分支：删远端、清跟踪引用、恢复分支配置段。
    let branch = "功能/发布";
    run_git(
        &runner,
        &["branch", "-q", "--track", branch, "main"],
        &cancel,
    )
    .await;
    run_git(
        &runner,
        &[
            "config",
            "--local",
            &format!("branch.{branch}.rebase"),
            "true",
        ],
        &cancel,
    )
    .await;

    let settings_before = branch_settings(&runner, cancel.clone())
        .await
        .expect("发布前分支配置");

    let publication = branch_publication(&runner, branch, "origin", branch, true, cancel.clone())
        .await
        .expect("采集分支发布记录");

    sync::push(
        &runner,
        branch,
        "origin",
        branch,
        true,
        PushOptions::default(),
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("发布分支");

    assert!(
        remote_head_and_tag_refs(&remote, &cancel)
            .await
            .contains(&format!("refs/heads/{branch}"))
    );
    assert_ne!(
        branch_settings(&runner, cancel.clone())
            .await
            .expect("发布后分支配置"),
        settings_before
    );

    undo_publish_branch(&runner, &publication, None, cancel.clone())
        .await
        .expect("撤销发布分支");

    assert_eq!(
        remote_head_and_tag_refs(&remote, &cancel).await,
        vec!["refs/heads/main"]
    );
    assert_eq!(
        branch_settings(&runner, cancel.clone())
            .await
            .expect("撤销发布后分支配置"),
        settings_before
    );
    assert_eq!(
        remote_ref_object(&format!("refs/remotes/origin/{branch}"), &runner, &cancel).await,
        None
    );

    // 3. 撤销发布附注标签与远端强推改指后的租约拒绝。
    tags::create(
        &runner,
        "发布/v1",
        "main",
        "说明",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("创建附注标签");

    let lease = tag_publication_lease(&runner, "发布/v1", cancel.clone())
        .await
        .expect("读取标签发布租约");

    assert_eq!(
        remote_ref_object("refs/tags/发布/v1", &remote, &cancel).await,
        None
    );

    tags::publish(&runner, "发布/v1", "origin", false, None, cancel.clone())
        .await
        .expect("发布标签");
    assert_eq!(
        remote_ref_object("refs/tags/发布/v1", &remote, &cancel).await,
        Some(lease.clone())
    );

    undo_publish_tag(&runner, "发布/v1", "origin", &lease, None, cancel.clone())
        .await
        .expect("撤销发布标签");
    assert_eq!(
        remote_ref_object("refs/tags/发布/v1", &remote, &cancel).await,
        None
    );

    // 再发布后强推改指 main 提交对象，撤销时租约拒绝。
    tags::publish(&runner, "发布/v1", "origin", false, None, cancel.clone())
        .await
        .expect("再次发布标签");
    run_git(
        &runner,
        &["push", "-q", "--force", "origin", "main:refs/tags/发布/v1"],
        &cancel,
    )
    .await;

    let tag_lease_err =
        undo_publish_tag(&runner, "发布/v1", "origin", &lease, None, cancel.clone())
            .await
            .expect_err("远端标签被改指应被租约拒绝");

    assert!(matches!(
        tag_lease_err,
        UndoError::Execution(GitExecutionError::Git(_))
    ));
    assert!(
        remote_ref_object("refs/tags/发布/v1", &remote, &cancel)
            .await
            .is_some()
    );
}

#[tokio::test]
async fn branch_deletion_and_undo_delete_branch_covers_upstream_and_guards() {
    let cancel = CancelToken::new();
    let (repo, bare) = make_repo_with_bare_origin("sha1").await;
    let runner = repo.runner();
    let remote = repo.runner_at(&bare);

    // 1. 带远端上游的分支删除与撤销重建。
    run_git(&runner, &["branch", "-q", "topic"], &cancel).await;
    run_git(
        &runner,
        &["config", "--local", "branch.topic.rebase", "true"],
        &cancel,
    )
    .await;

    sync::push(
        &runner,
        "topic",
        "origin",
        "topic",
        true,
        PushOptions::default(),
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("推送 topic 并设置上游");

    let topic_oid = branches::resolve(&runner, "refs/heads/topic", cancel.clone())
        .await
        .expect("解析 topic");
    let deletion = branch_deletion(&runner, "refs/heads/topic", cancel.clone())
        .await
        .expect("采集删除记录");

    assert_eq!(deletion.branch, "refs/heads/topic");
    assert_eq!(deletion.object, topic_oid);
    assert_eq!(
        deletion.upstream.as_ref().map(|u| u.branch.as_str()),
        Some("refs/heads/topic")
    );

    branches::delete_with_upstream(
        &runner,
        "refs/heads/topic",
        true,
        true,
        None,
        cancel.clone(),
    )
    .await
    .expect("连同远端上游删除 topic");

    assert_eq!(
        remote_ref_object("refs/heads/topic", &remote, &cancel).await,
        None
    );

    undo_delete_branch(&runner, &deletion, None, cancel.clone())
        .await
        .expect("撤销删除 topic 并重建远端上游");

    assert_eq!(
        branches::resolve(&runner, "refs/heads/topic", cancel.clone())
            .await
            .expect("本地 topic 已重建"),
        topic_oid
    );
    assert_eq!(
        remote_ref_object("refs/heads/topic", &remote, &cancel).await,
        Some(topic_oid.clone())
    );
    assert!(
        branch_settings(&runner, cancel.clone())
            .await
            .expect("分支配置已恢复")
            .iter()
            .any(|s| s.branch == "topic" && s.key == "branch.topic.rebase")
    );

    // 2. 本地已有同名分支时报 `RepositoryChanged`。
    assert_eq!(
        undo_delete_branch(&runner, &deletion, None, cancel.clone())
            .await
            .expect_err("本地分支已存在"),
        UndoError::RepositoryChanged
    );

    // 3. 只删本地保留远端跟踪分支时报 `RemoteBranchExists`。
    branches::delete(
        &runner,
        &["refs/heads/topic".to_owned()],
        true,
        cancel.clone(),
    )
    .await
    .expect("仅删本地分支");

    let tracking_exists_err = undo_delete_branch(&runner, &deletion, None, cancel.clone())
        .await
        .expect_err("本机已知远端存在同名分支");

    assert_eq!(
        tracking_exists_err,
        UndoError::RemoteBranchExists {
            name: "topic".to_owned(),
            remote: "origin".to_owned(),
        }
    );

    // 4. 删掉本机跟踪分支但远端仍存在同名同提交分支时，推送租约未新建同样报 `RemoteBranchExists`。
    run_git(
        &runner,
        &["update-ref", "-d", "refs/remotes/origin/topic"],
        &cancel,
    )
    .await;

    let remote_exists_err = undo_delete_branch(&runner, &deletion, None, cancel.clone())
        .await
        .expect_err("远端已有同提交分支未新建");

    assert_eq!(
        remote_exists_err,
        UndoError::RemoteBranchExists {
            name: "topic".to_owned(),
            remote: "origin".to_owned(),
        }
    );

    // 5. 有远端上游配置但缺失本机远端跟踪引用时，`branch_deletion` 报 `RepositoryChanged`。
    run_git(&runner, &["branch", "-q", "orphan"], &cancel).await;
    run_git(
        &runner,
        &["config", "--local", "branch.orphan.remote", "origin"],
        &cancel,
    )
    .await;
    run_git(
        &runner,
        &[
            "config",
            "--local",
            "branch.orphan.merge",
            "refs/heads/orphan",
        ],
        &cancel,
    )
    .await;

    assert_eq!(
        branch_deletion(&runner, "refs/heads/orphan", cancel)
            .await
            .expect_err("缺少跟踪引用应拒绝采集删除记录"),
        UndoError::RepositoryChanged
    );
}

#[tokio::test]
async fn rejected_publication_and_rename_undo_guards() {
    let cancel = CancelToken::new();
    let (repo, bare) = make_repo_with_bare_origin("sha1").await;
    let runner = repo.runner();
    let remote = repo.runner_at(&bare);

    run_git(&runner, &["branch", "-q", "feature"], &cancel).await;

    let publication = branch_publication(
        &runner,
        "feature",
        "origin",
        "feature",
        true,
        cancel.clone(),
    )
    .await
    .expect("采集发布记录");

    sync::push(
        &runner,
        "feature",
        "origin",
        "feature",
        true,
        PushOptions::default(),
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("推送 feature");

    // 1. 另一克隆推进远端分支后，撤销发布被租约拒绝且本地配置不变。
    push_commit_from_other_clone(&repo, &bare, "feature", &cancel).await;

    let pushed_oid = remote_ref_object("refs/heads/feature", &remote, &cancel)
        .await
        .expect("远端 feature 提交");
    let settings_snapshot = branch_settings(&runner, cancel.clone())
        .await
        .expect("当前分支配置");

    let lease_err = undo_publish_branch(&runner, &publication, None, cancel.clone())
        .await
        .expect_err("远端分支已推进应被租约拒绝");

    assert!(matches!(
        lease_err,
        UndoError::Execution(GitExecutionError::Git(_))
    ));
    assert_eq!(
        remote_ref_object("refs/heads/feature", &remote, &cancel).await,
        Some(pushed_oid)
    );
    assert_eq!(
        branch_settings(&runner, cancel.clone())
            .await
            .expect("分支配置不变"),
        settings_snapshot
    );

    // 2. 修改跟踪外分支设置后报 `RepositoryChanged` 且不连远端删除分支。
    run_git(
        &runner,
        &["config", "--local", "branch.feature.rebase", "true"],
        &cancel,
    )
    .await;

    assert_eq!(
        undo_publish_branch(&runner, &publication, None, cancel.clone())
            .await
            .expect_err("跟踪外配置被改过应拒绝"),
        UndoError::RepositoryChanged
    );
    assert!(
        remote_head_and_tag_refs(&remote, &cancel)
            .await
            .contains(&"refs/heads/feature".to_owned())
    );

    // 3. 远端跟踪分支缺失或原名已存在时，`undo_rename_remote_branch` 报 `RepositoryChanged`。
    assert_eq!(
        undo_rename_remote_branch(
            &runner,
            "feature",
            "origin",
            "missing",
            None,
            cancel.clone()
        )
        .await
        .expect_err("新跟踪分支不存在应拒绝"),
        UndoError::RepositoryChanged
    );

    run_git(
        &runner,
        &[
            "update-ref",
            "refs/remotes/origin/existing",
            &publication.commit,
        ],
        &cancel,
    )
    .await;

    assert_eq!(
        undo_rename_remote_branch(
            &runner,
            "feature",
            "origin",
            "existing",
            None,
            cancel.clone()
        )
        .await
        .expect_err("原名跟踪分支已存在应拒绝"),
        UndoError::RepositoryChanged
    );

    // 4. 远端被删除后，`undo_publish_branch` 与 `undo_publish_tag` 均报 `RepositoryChanged`。
    remotes::remove(&runner, "origin", cancel.clone())
        .await
        .expect("移除 origin");

    assert_eq!(
        undo_publish_branch(&runner, &publication, None, cancel.clone())
            .await
            .expect_err("远端已删除应拒绝撤销分支发布"),
        UndoError::RepositoryChanged
    );
    assert_eq!(
        undo_publish_tag(
            &runner,
            "v1",
            "origin",
            &publication.commit,
            None,
            cancel.clone(),
        )
        .await
        .expect_err("远端已删除应拒绝撤销标签发布"),
        UndoError::RepositoryChanged
    );
    assert!(
        remote_head_and_tag_refs(&remote, &cancel)
            .await
            .contains(&"refs/heads/feature".to_owned())
    );
}

// MARK: - Helpers

/// 在隔离临时仓库里按固定结构初始化主分支（2 个提交与 1 个附注标签）和 `feature` 分支。
async fn make_undo_repo(
    dirty: bool,
    object_format: Option<&str>,
    include_unix_special_chars: bool,
) -> TempGitRepo {
    let repo = match object_format {
        Some(format) => TempGitRepo::initialize_with_object_format(format),
        None => TempGitRepo::new(),
    };

    let runner = repo.runner();
    let cancel = CancelToken::new();
    let tracked_name = if include_unix_special_chars {
        "tracked *.txt"
    } else {
        "tracked x.txt"
    };

    repo.write_file(tracked_name, b"base\n");
    repo.write_file("dir/文件.txt", b"base\n");
    repo.write_file("other.txt", b"base\n");
    repo.commit_all("root");

    run_git(&runner, &["tag", "-a", "v0", "-m", "第一个标签"], &cancel).await;

    repo.write_file(tracked_name, b"second\n");
    run_git(&runner, &["commit", "-q", "-a", "-m", "second"], &cancel).await;

    run_git(&runner, &["checkout", "-q", "-b", "feature"], &cancel).await;
    repo.write_file("other.txt", b"feature\n");
    run_git(&runner, &["commit", "-q", "-a", "-m", "feature"], &cancel).await;
    run_git(&runner, &["checkout", "-q", "main"], &cancel).await;

    // 分支段附加信息用于验证删改分支或整段重写后配置恢复一致。
    let config_path = repo.path().join(".git/config");
    let mut config_text = std::fs::read_to_string(&config_path).expect("读取 .git/config");
    config_text.push_str("\n[branch \"feature\"]\n\tspooky-parent = refs/heads/main\n");
    std::fs::write(&config_path, config_text).expect("写入 .git/config");

    if dirty {
        repo.write_file(tracked_name, b"staged\n");
        run_git(
            &runner,
            &["--literal-pathspecs", "add", "--", tracked_name],
            &cancel,
        )
        .await;
        repo.write_file("dir/文件.txt", b"unstaged\n");
        repo.write_file("new [1].txt", b"untracked\n");

        if include_unix_special_chars {
            repo.write_file("dir/引号 \"file\".txt", b"special\n");
        }
    }

    repo
}

/// 在执行特定写操作前准备好前置状态。
async fn prepare_operation(operation: WriteOperation, runner: &GitRunner, cancel: &CancelToken) {
    match operation {
        WriteOperation::StashPop => {
            run_git(runner, &["stash", "push", "-q"], cancel).await;
        }

        WriteOperation::PinBranch => {
            run_git(
                runner,
                &["branch", "-q", "--set-upstream-to=feature", "main"],
                cancel,
            )
            .await;
        }

        _ => {}
    }
}

/// 通过 Git 命令执行待验证的写操作。
async fn perform_operation(operation: WriteOperation, runner: &GitRunner, cancel: &CancelToken) {
    match operation {
        WriteOperation::Commit => {
            run_git(runner, &["commit", "-q", "-m", "提交 \"quoted\""], cancel).await;
        }

        WriteOperation::DeleteBranch => {
            run_git(runner, &["branch", "-q", "-D", "feature"], cancel).await;
        }

        WriteOperation::Checkout => {
            run_git(runner, &["checkout", "-q", "feature"], cancel).await;
        }

        WriteOperation::RenameCurrentBranch => {
            run_git(runner, &["branch", "-m", "main", "主干"], cancel).await;
        }

        WriteOperation::Rebase => {
            run_git(runner, &["rebase", "-q", "feature"], cancel).await;
        }

        WriteOperation::Reset => {
            run_git(runner, &["reset", "-q", "--hard", "HEAD~1"], cancel).await;
        }

        WriteOperation::StashPop => {
            run_git(runner, &["stash", "pop", "-q", "--index"], cancel).await;
        }

        WriteOperation::StageUntracked => {
            run_git(
                runner,
                &["--literal-pathspecs", "add", "--", "new [1].txt"],
                cancel,
            )
            .await;
        }

        WriteOperation::PinBranch => {
            run_git(
                runner,
                &["config", "--local", "branch.feature.spooky-pinned", "true"],
                cancel,
            )
            .await;
        }
    }
}

/// 创建带本地 bare 远端 `origin`（已推送 `main`）的测试仓库，并将裸仓库目录排入 `.git/info/exclude`。
async fn make_repo_with_bare_origin(object_format: &str) -> (TempGitRepo, PathBuf) {
    let repo = TempGitRepo::initialize_with_object_format(object_format);
    let runner = repo.runner();
    let cancel = CancelToken::new();

    run_git(
        &runner,
        &["commit", "-q", "--allow-empty", "-m", "root"],
        &cancel,
    )
    .await;

    let info_dir = repo.path().join(".git").join("info");
    std::fs::create_dir_all(&info_dir).expect("创建 .git/info");
    std::fs::write(info_dir.join("exclude"), b"remote.git/\nwt/\n").expect("写入 exclude");

    let bare = repo.path().join("remote.git");
    let bare_str = bare.to_string_lossy().into_owned();

    run_git(
        &runner,
        &[
            "init",
            "-q",
            "--bare",
            &format!("--object-format={object_format}"),
            &bare_str,
        ],
        &cancel,
    )
    .await;
    run_git(&runner, &["remote", "add", "origin", &bare_str], &cancel).await;
    run_git(&runner, &["push", "-q", "-u", "origin", "main"], &cancel).await;

    (repo, bare)
}

/// 添加含点与中文名的远端（带 `pushurl`、多条 `fetch` refspec、`--no-tags` 与 `HEAD` 符号引用）。
async fn add_upstream_remote(bare: &Path, runner: &GitRunner, cancel: &CancelToken) -> String {
    let name = "up.stream/上游";
    let bare_str = bare.to_string_lossy().into_owned();

    run_git(runner, &["remote", "add", "--", name, &bare_str], cancel).await;
    run_git(
        runner,
        &[
            "config",
            "--local",
            &format!("remote.{name}.pushurl"),
            &bare_str,
        ],
        cancel,
    )
    .await;
    run_git(
        runner,
        &[
            "config",
            "--local",
            "--add",
            &format!("remote.{name}.fetch"),
            "+refs/tags/*:refs/tags/*",
        ],
        cancel,
    )
    .await;
    run_git(
        runner,
        &[
            "config",
            "--local",
            &format!("remote.{name}.tagOpt"),
            "--no-tags",
        ],
        cancel,
    )
    .await;
    run_git(runner, &["fetch", "-q", "--", name], cancel).await;
    run_git(
        runner,
        &[
            "symbolic-ref",
            &format!("refs/remotes/{name}/HEAD"),
            &format!("refs/remotes/{name}/main"),
        ],
        cancel,
    )
    .await;

    name.to_owned()
}

/// 在另一个克隆工作区中提交并推送指定分支到裸仓库。
async fn push_commit_from_other_clone(
    repo: &TempGitRepo,
    bare: &Path,
    branch: &str,
    cancel: &CancelToken,
) {
    let clone_dir = repo.path().join("wt");
    let clone_str = clone_dir.to_string_lossy().into_owned();
    let bare_str = bare.to_string_lossy().into_owned();

    run_git(
        &repo.runner(),
        &[
            "clone", "-q", "--branch", branch, "--", &bare_str, &clone_str,
        ],
        cancel,
    )
    .await;

    let other = repo.runner_at(&clone_dir);

    run_git(
        &other,
        &[
            "-c",
            "user.name=Other",
            "-c",
            "user.email=other@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "其它",
        ],
        cancel,
    )
    .await;
    run_git(&other, &["push", "-q", "origin", branch], cancel).await;
}

/// 按节分组读取仓库本地配置（节与节之间不比顺序，节内保留写入先后）。
async fn local_config_sections(runner: &GitRunner, cancel: &CancelToken) -> Vec<String> {
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let output = runner
        .execute(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "--list".to_owned(),
            ],
            None,
            &options,
            None,
            cancel.clone(),
        )
        .await
        .expect("读取本地配置");

    let text = String::from_utf8_lossy(&output.stdout);
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for raw_line in text.lines() {
        let key = raw_line.split('=').next().unwrap_or("");
        let section = match key.rfind('.') {
            Some(pos) => &key[..pos],
            None => key,
        };

        grouped
            .entry(section.to_owned())
            .or_default()
            .push(raw_line.to_owned());
    }

    grouped.into_values().flatten().collect()
}

/// 列出全部远端跟踪分支（含对象与符号引用指向）。
async fn remote_tracking_refs(runner: &GitRunner, cancel: &CancelToken) -> Vec<String> {
    let bytes = run_git(
        runner,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname) %(symref)",
            "refs/remotes",
        ],
        cancel,
    )
    .await;

    String::from_utf8_lossy(&bytes)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// 列出仓库中全部分支与标签完整引用名。
async fn remote_head_and_tag_refs(runner: &GitRunner, cancel: &CancelToken) -> Vec<String> {
    let bytes = run_git(
        runner,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/tags",
        ],
        cancel,
    )
    .await;

    String::from_utf8_lossy(&bytes)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// 读取指定完整引用名指向的对象哈希；引用不存在时返回 `None`。
async fn remote_ref_object(
    reference: &str,
    runner: &GitRunner,
    cancel: &CancelToken,
) -> Option<String> {
    let bytes = run_git(
        runner,
        &["for-each-ref", "--format=%(objectname)", reference],
        cancel,
    )
    .await;

    let text = String::from_utf8_lossy(&bytes).trim().to_owned();

    if text.is_empty() { None } else { Some(text) }
}

/// 读取临时仓库内相对路径文件的 UTF-8 文本。
fn read_repo_file(repo: &TempGitRepo, rel: &str) -> String {
    let bytes = std::fs::read(repo.path().join(rel)).expect("读取测试文件");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// 在测试中执行绝对成功预期的 Git 命令。
async fn run_git(runner: &GitRunner, arguments: &[&str], cancel: &CancelToken) -> Vec<u8> {
    let args: Vec<String> = arguments.iter().map(|arg| (*arg).to_owned()).collect();

    runner
        .run(&args, None, cancel.clone())
        .await
        .unwrap_or_else(|err| panic!("git {:?} failed: {err}", arguments))
}
