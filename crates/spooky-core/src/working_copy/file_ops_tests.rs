//! 工作区文件删除、废纸篓撤销、停止跟踪、移动重命名、忽略规则与补丁前像校验测试。

use std::sync::{Arc, Mutex};

use crate::files::{LocalTrashPort, RepositoryFileError};
use crate::git::test_support::TempGitRepo;
use crate::git::{GitExecutionError, GitRunner, TrashedItem};
use crate::runtime::CancelToken;

use super::file_ops::{
    add_ignore_patterns, apply_patch, assumed_unchanged, binary_paths, delete, ignore_patterns,
    move_path, parse_binary_paths_eol, path_extension, remove_paths, restore_deleted,
    set_assume_unchanged, tracked_index_entries, untrack,
};
use super::operations::{ignored_files, index_files, load_status, stage_all};
use super::types::{
    FileRemoval, IgnoreFile, IgnorePatternScope, IndexFile, parse_ls_files_verbose,
    parse_nul_paths, parse_tracked_index_entries,
};
use super::{FileChange, StatusEntryKind, WorkingCopyFileError, WorkingCopyServiceError};

/// 支持预设故障与部分移走记录的内存废纸篓桩实现。
struct MockTrashPort {
    /// 真实承接移走文件与目录的临时目录。
    trash_dir: std::path::PathBuf,

    /// 在处理第 `fail_at_index` 个路径前返回预设错误（从 0 开始）。
    fail_at_index: Option<usize>,

    /// 触发失败前是否先触发取消令牌。
    cancel_on_fail: Option<CancelToken>,

    /// 记录每次调用 `move_to_trash` 传入的路径批次。
    moved_batches: Mutex<Vec<Vec<String>>>,
}

impl MockTrashPort {
    /// 创建在指定目录中真实搬移文件以模拟废纸篓的桩实现。
    fn new(trash_dir: std::path::PathBuf) -> Self {
        std::fs::create_dir_all(&trash_dir).expect("创建模拟废纸篓目录失败");

        Self {
            trash_dir,
            fail_at_index: None,
            cancel_on_fail: None,
            moved_batches: Mutex::new(Vec::new()),
        }
    }
}

impl LocalTrashPort for MockTrashPort {
    fn move_to_trash(&self, paths: &[String]) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        self.moved_batches.lock().unwrap().push(paths.to_vec());
        let mut items = Vec::with_capacity(paths.len());

        for (index, path) in paths.iter().enumerate() {
            if self.fail_at_index == Some(index) {
                if let Some(token) = &self.cancel_on_fail {
                    token.cancel();
                }

                return Err(RepositoryFileError::Io {
                    message: "simulated trash failure".to_owned(),
                    path: Some(path.clone()),
                });
            }

            let batch_id = self.moved_batches.lock().unwrap().len();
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
        for item in items {
            let Some(location) = &item.location else {
                return Err(RepositoryFileError::TrashedItemsUnavailable);
            };

            if std::fs::symlink_metadata(location).is_err()
                || std::fs::symlink_metadata(&item.path).is_ok()
            {
                return Err(RepositoryFileError::TrashedItemsUnavailable);
            }

            if let Some(parent) = std::path::Path::new(&item.path).parent() {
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

/// 初始化包含未修改、已暂存、部分暂存、`assume-unchanged` 与子目录方括号文件的临时仓库。
async fn prepare_staging_repo() -> (TempGitRepo, GitRunner, CancelToken) {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    for path in [
        "tracked [1].txt",
        "staged.txt",
        "partial.txt",
        "assumed.txt",
        "dir/[x].txt",
    ] {
        repo.write_file(path, b"base\n");
    }

    repo.commit_all("files");

    repo.write_file("staged.txt", b"staged\n");
    repo.write_file("partial.txt", b"index\n");
    runner
        .run(
            &[
                "add".to_owned(),
                "--".to_owned(),
                "staged.txt".to_owned(),
                "partial.txt".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存测试改动失败");
    repo.write_file("partial.txt", b"worktree\n");

    runner
        .run(
            &[
                "update-index".to_owned(),
                "--assume-unchanged".to_owned(),
                "--".to_owned(),
                "assumed.txt".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("设置 assume-unchanged 失败");
    repo.write_file("assumed.txt", b"hidden\n");

    (repo, runner, cancel)
}

/// 验证 `IndexFile`、`TrackedIndexEntries` 与 `ls-files --eol` 解析器对合法和畸形输入的处理。
#[test]
fn parsers_handle_valid_and_malformed_outputs() {
    let verbose = b"M c.txt\0M c.txt\0h a b.txt\0S skip.txt\0";
    let parsed = parse_ls_files_verbose(verbose).expect("合法 ls-files -v 输出应解析成功");

    assert_eq!(
        parsed,
        vec![
            IndexFile {
                path: "c.txt".to_owned(),
                assume_unchanged: false,
            },
            IndexFile {
                path: "a b.txt".to_owned(),
                assume_unchanged: true,
            },
            IndexFile {
                path: "skip.txt".to_owned(),
                assume_unchanged: false,
            },
        ]
    );

    for malformed in [b"H x.txt".as_slice(), b"Hx.txt\0", b"\0"] {
        assert_eq!(
            parse_ls_files_verbose(malformed),
            Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files".to_owned()
            ))
        );
    }

    assert!(parse_nul_paths(b"").expect("空输出应返回空列表").is_empty());
    assert!(parse_nul_paths(b"a").is_err());

    let tracked_raw = b"H 100644 aaaa 0\ta.txt\0h 100644 bbbb 0\tdir/b.txt\0";
    let tracked = parse_tracked_index_entries(tracked_raw).expect("合法 -s -v 输出应解析成功");

    assert_eq!(tracked.paths, vec!["a.txt", "dir/b.txt"]);
    assert_eq!(tracked.assumed_unchanged, vec!["dir/b.txt"]);
    assert_eq!(
        tracked.records,
        vec!["100644 aaaa 0\ta.txt", "100644 bbbb 0\tdir/b.txt"]
    );
    assert!(parse_tracked_index_entries(b"Hx\0").is_err());

    let eol = "i/lf    w/-text attr/                 \t空格 [*].txt\0i/lf    w/-text attr/                 \t空格 [*].txt\0".as_bytes();
    assert_eq!(
        parse_binary_paths_eol(eol).expect("合法 --eol 输出应解析成功并去重"),
        vec!["空格 [*].txt"]
    );
    assert_eq!(
        parse_binary_paths_eol(b"i/lf w/lf\0"),
        Err(WorkingCopyServiceError::MalformedOutput(
            "ls-files --eol".to_owned()
        ))
    );
    assert_eq!(
        parse_binary_paths_eol(b"badheader\tfile.bin\0"),
        Err(WorkingCopyServiceError::MalformedOutput(
            "ls-files --eol".to_owned()
        ))
    );
}

/// 验证 `delete`、`restore_deleted`（含废纸篓移回、永久删除按树写回、`UndoRepositoryChanged` 与 `UndoTrashedItemsUnavailable`）。
#[tokio::test]
async fn delete_and_restore_deleted_across_tracked_states_and_trash() {
    let (repo, runner, cancel) = prepare_staging_repo().await;

    let trash_dir = repo.path().parent().expect("父目录存在").join("mock-trash");
    let port = Arc::new(MockTrashPort::new(trash_dir));
    repo.runtime()
        .set_local_trash_port(Some(Arc::clone(&port) as Arc<dyn LocalTrashPort>));

    repo.write_file("new.txt", b"new\n");
    repo.write_file("build [x]/a.o", b"a\n");

    let tracked_paths = vec![
        "tracked [1].txt".to_owned(),
        "staged.txt".to_owned(),
        "partial.txt".to_owned(),
        "assumed.txt".to_owned(),
        "dir/[x].txt".to_owned(),
    ];
    let mut all_paths = tracked_paths.clone();
    all_paths.extend(["new.txt".to_owned(), "build [x]/".to_owned()]);

    let index_before = runner
        .run(
            &[
                "ls-files".to_owned(),
                "-s".to_owned(),
                "-v".to_owned(),
                "-z".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取 ls-files 失败");

    let entries = tracked_index_entries(&runner, &all_paths, cancel.clone())
        .await
        .expect("查询 tracked_index_entries 失败");

    let trashed = delete(&runner, &all_paths, FileRemoval::Trash, cancel.clone())
        .await
        .expect("删除到模拟废纸篓应成功");
    assert_eq!(trashed.len(), all_paths.len());
    assert_eq!(port.moved_batches.lock().unwrap().len(), 1);

    // 已跟踪文件都成为已暂存删除，未跟踪文件与目录从工作区移走。
    let status_entries = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries;
    let mut actual_paths: Vec<String> = status_entries.iter().map(|e| e.path.clone()).collect();
    actual_paths.sort();
    let mut expected_tracked = tracked_paths.clone();
    expected_tracked.sort();
    assert_eq!(actual_paths, expected_tracked);
    assert!(
        status_entries
            .iter()
            .all(|e| e.staged == Some(FileChange::Deleted) && e.unstaged.is_none())
    );
    assert!(!repo.path().join("new.txt").exists());
    assert!(!repo.path().join("build [x]").exists());

    // 撤销删除：索引、`assume-unchanged` 与工作区内容原样复原。
    restore_deleted(&runner, &trashed, &entries, None, cancel.clone())
        .await
        .expect("撤销删除应成功");
    assert_eq!(
        runner
            .run(
                &[
                    "ls-files".to_owned(),
                    "-s".to_owned(),
                    "-v".to_owned(),
                    "-z".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取 ls-files 失败"),
        index_before
    );
    assert_eq!(
        std::fs::read(repo.path().join("partial.txt")).expect("读取 partial.txt 失败"),
        b"worktree\n"
    );
    assert_eq!(
        std::fs::read(repo.path().join("assumed.txt")).expect("读取 assumed.txt 失败"),
        b"hidden\n"
    );
    assert_eq!(
        std::fs::read(repo.path().join("build [x]/a.o")).expect("读取 build [x]/a.o 失败"),
        b"a\n"
    );

    // 清空废纸篓项后尝试撤销删除，必须返回 `UndoTrashedItemsUnavailable`。
    let single_entry = tracked_index_entries(&runner, &["new.txt".to_owned()], cancel.clone())
        .await
        .expect("查询索引项失败");
    let trashed_new = delete(
        &runner,
        &["new.txt".to_owned()],
        FileRemoval::Trash,
        cancel.clone(),
    )
    .await
    .expect("删除 new.txt 应成功");
    std::fs::remove_file(trashed_new[0].location.as_ref().expect("应有废纸篓路径"))
        .expect("清空废纸篓文件失败");

    let missing_err = restore_deleted(&runner, &trashed_new, &single_entry, None, cancel.clone())
        .await
        .expect_err("废纸篓文件缺失应报错");
    assert_eq!(
        missing_err,
        WorkingCopyServiceError::UndoTrashedItemsUnavailable
    );

    // 原路径再次被写入并暂存后，撤销删除必须返回 `UndoRepositoryChanged` 且不动废纸篓。
    let staged_single = tracked_index_entries(&runner, &["staged.txt".to_owned()], cancel.clone())
        .await
        .expect("查询索引项失败");
    let trashed_staged = delete(
        &runner,
        &["staged.txt".to_owned()],
        FileRemoval::Trash,
        cancel.clone(),
    )
    .await
    .expect("删除 staged.txt 应成功");

    repo.write_file("staged.txt", b"other\n");
    runner
        .run(
            &["add".to_owned(), "--".to_owned(), "staged.txt".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存新 staged.txt 失败");

    let changed_err = restore_deleted(
        &runner,
        &trashed_staged,
        &staged_single,
        None,
        cancel.clone(),
    )
    .await
    .expect_err("路径重现后撤销应报 UndoRepositoryChanged");
    assert_eq!(changed_err, WorkingCopyServiceError::UndoRepositoryChanged);
    assert!(
        std::path::Path::new(
            trashed_staged[0]
                .location
                .as_ref()
                .expect("应保留废纸篓位置")
        )
        .exists()
    );

    // 永久删除已跟踪文件后，通过 `contents` 树对象写回工作区并恢复索引与 `assume-unchanged`。
    let head_tree = String::from_utf8_lossy(
        &runner
            .run(
                &["rev-parse".to_owned(), "HEAD^{tree}".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取 HEAD tree 失败"),
    )
    .trim()
    .to_owned();

    let perm_targets = vec!["tracked [1].txt".to_owned(), "assumed.txt".to_owned()];
    let perm_entries = tracked_index_entries(&runner, &perm_targets, cancel.clone())
        .await
        .expect("查询永久删除索引项失败");
    let perm_trashed = delete(
        &runner,
        &perm_targets,
        FileRemoval::Permanent,
        cancel.clone(),
    )
    .await
    .expect("永久删除应成功");
    assert!(perm_trashed.is_empty());
    assert!(!repo.path().join("tracked [1].txt").exists());
    assert!(!repo.path().join("assumed.txt").exists());

    restore_deleted(
        &runner,
        &[],
        &perm_entries,
        Some(&head_tree),
        cancel.clone(),
    )
    .await
    .expect("永久删除按树恢复应成功");
    assert_eq!(
        std::fs::read(repo.path().join("tracked [1].txt")).expect("读取恢复文件失败"),
        b"base\n"
    );
    assert_eq!(
        assumed_unchanged(&runner, &perm_targets, cancel)
            .await
            .expect("读取 assume-unchanged 失败"),
        vec!["assumed.txt"]
    );
}

/// 验证部分移走失败（`removed_all == false`）与全部移走后 `.git/index.lock` 阻断暂存（`removed_all == true`）。
#[tokio::test]
async fn file_deletion_reports_partial_and_index_lock_failures() {
    let (repo, runner, cancel) = prepare_staging_repo().await;

    let trash_dir = repo.path().parent().expect("父目录存在").join("mock-trash");

    // 第 2 项触发失败并取消令牌，仍可准确查出仅第 1 项已从磁盘移走。
    let fail_token = CancelToken::new();
    let mut partial_port = MockTrashPort::new(trash_dir.join("partial"));
    partial_port.fail_at_index = Some(1);
    partial_port.cancel_on_fail = Some(fail_token.clone());
    repo.runtime()
        .set_local_trash_port(Some(Arc::new(partial_port) as Arc<dyn LocalTrashPort>));

    let partial_err = delete(
        &runner,
        &["partial.txt".to_owned(), "staged.txt".to_owned()],
        FileRemoval::Trash,
        fail_token,
    )
    .await
    .expect_err("部分失败应返回 FileDeletion");

    match partial_err {
        WorkingCopyServiceError::FileDeletion {
            removed,
            removed_all,
            ..
        } => {
            assert_eq!(removed, vec!["partial.txt"]);
            assert!(!removed_all);
        }

        other => panic!("期望 FileDeletion，实际为 {other:?}"),
    }

    assert!(repo.path().join("staged.txt").exists());
    let partial_status = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries
        .into_iter()
        .find(|e| e.path == "partial.txt")
        .expect("应存在 partial.txt");
    assert_eq!(partial_status.unstaged, Some(FileChange::Deleted));

    // 全部移进模拟废纸篓后 `.git/index.lock` 阻断索引移除：`removed_all == true` 且文件留在废纸篓。
    let lock_port = Arc::new(MockTrashPort::new(trash_dir.join("locked")));
    repo.runtime()
        .set_local_trash_port(Some(Arc::clone(&lock_port) as Arc<dyn LocalTrashPort>));

    let lock_path = repo.path().join(".git/index.lock");
    std::fs::write(&lock_path, b"").expect("写入 index.lock 失败");

    let lock_err = delete(
        &runner,
        &["tracked [1].txt".to_owned()],
        FileRemoval::Trash,
        cancel.clone(),
    )
    .await
    .expect_err("索引锁阻断暂存应返回 FileDeletion");

    std::fs::remove_file(&lock_path).expect("清理 index.lock 失败");

    match lock_err {
        WorkingCopyServiceError::FileDeletion {
            removed,
            removed_all,
            ..
        } => {
            assert_eq!(removed, vec!["tracked [1].txt"]);
            assert!(removed_all);
        }

        other => panic!("期望 FileDeletion，实际为 {other:?}"),
    }

    assert_eq!(lock_port.moved_batches.lock().unwrap().len(), 1);
    let tracked_status = load_status(&runner, false, cancel)
        .await
        .expect("读取状态失败")
        .entries
        .into_iter()
        .find(|e| e.path == "tracked [1].txt")
        .expect("应存在 tracked [1].txt");
    assert_eq!(tracked_status.unstaged, Some(FileChange::Deleted));
}

/// 验证 `untrack`、`move_path`（含仅改大小写 `-f`、`-` 开头路径与目标已存在拒绝）及 `remove_paths` 永久清理目录。
#[tokio::test]
async fn untrack_and_move_path_semantics() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    let special = "文件 ' [1].txt";
    repo.write_file(special, format!("{special}\n").as_bytes());
    repo.write_file("文件 x.txt", b"other\n");
    repo.write_file("-dash.txt", b"dash\n");
    repo.write_file("case.txt", b"case\n");
    repo.commit_all("base");

    repo.write_file("新 文件.txt", b"new\n");

    // 以 `-` 开头的文件重命名为带方括号的名字。
    move_path(
        &runner,
        "-dash.txt",
        "renamed [1].txt",
        true,
        cancel.clone(),
    )
    .await
    .expect("git mv 应成功");
    let renamed = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries
        .into_iter()
        .find(|e| e.path == "renamed [1].txt")
        .expect("应存在 renamed [1].txt");
    assert_eq!(renamed.staged, Some(FileChange::Renamed));
    assert_eq!(renamed.original_path.as_deref(), Some("-dash.txt"));

    // 仅大小写变化时自动传 `-f` 成功。
    move_path(&runner, "case.txt", "Case.txt", true, cancel.clone())
        .await
        .expect("仅大小写变更应成功");
    assert!(
        load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries
            .iter()
            .any(|e| e.path == "Case.txt" && e.staged == Some(FileChange::Renamed))
    );

    // 未跟踪移动与目标冲突检查。
    move_path(&runner, "新 文件.txt", "移动后.txt", false, cancel.clone())
        .await
        .expect("未跟踪移动应成功");
    assert!(repo.path().join("移动后.txt").exists());

    let tracked_dup_err = move_path(&runner, special, "renamed [1].txt", true, cancel.clone())
        .await
        .expect_err("tracked 目标已存在应报 Git 错误");
    assert!(matches!(
        tracked_dup_err,
        WorkingCopyServiceError::Execution(GitExecutionError::Git(git_err))
            if git_err.exit_code() == Some(128)
    ));

    let untracked_dup_err = move_path(&runner, "移动后.txt", special, false, cancel.clone())
        .await
        .expect_err("untracked 目标已存在应报 DestinationExists");
    assert_eq!(
        untracked_dup_err,
        WorkingCopyServiceError::WorkingCopyFile(WorkingCopyFileError::DestinationExists)
    );
    assert_eq!(
        std::fs::read(repo.path().join(special)).expect("读取 special 失败"),
        format!("{special}\n").as_bytes()
    );

    // `untrack` 后保留工作区文件且产生已暂存删除 + 未跟踪条目，相似路径不受影响。
    untrack(&runner, &[special.to_owned()], cancel.clone())
        .await
        .expect("untrack 应成功");
    let entries = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries;
    assert!(
        entries
            .iter()
            .any(|e| e.path == special && e.staged == Some(FileChange::Deleted))
    );
    assert!(
        entries
            .iter()
            .any(|e| e.path == special && e.kind == StatusEntryKind::Untracked)
    );
    assert!(!entries.iter().any(|e| e.path == "文件 x.txt"));
    assert!(repo.path().join(special).exists());

    // `remove_paths` 永久清理未跟踪目录。
    repo.write_file("tmp-dir/a.txt", b"a\n");
    remove_paths(
        &runner,
        &["tmp-dir/".to_owned()],
        FileRemoval::Permanent,
        cancel,
    )
    .await
    .expect("永久清理目录应成功");
    assert!(!repo.path().join("tmp-dir").exists());
}

/// 在 Unix 上补充验证含反斜杠、`*`、`?` 特殊字符的 `untrack` 与 `move_path`。
#[cfg(unix)]
#[tokio::test]
async fn unix_special_path_untrack_and_move() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    let special = "文件 ' \\ [*]?.txt";
    repo.write_file(special, b"special\n");
    repo.commit_all("base");

    move_path(
        &runner,
        special,
        "moved ' \\ [*]?.txt",
        true,
        cancel.clone(),
    )
    .await
    .expect("Unix 特殊路径 git mv 应成功");
    untrack(&runner, &["moved ' \\ [*]?.txt".to_owned()], cancel.clone())
        .await
        .expect("Unix 特殊路径 untrack 应成功");
    assert!(repo.path().join("moved ' \\ [*]?.txt").exists());
}

/// 验证 `set_assume_unchanged`、`assumed_unchanged` 与缺失路径整批失败保护。
#[tokio::test]
async fn assume_unchanged_set_clear_and_batch_rejection() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    let special = "文件 ' [1].txt";
    repo.write_file(special, b"base\n");
    repo.write_file("other.txt", b"other\n");
    repo.commit_all("base");

    repo.write_file(special, b"changed\n");
    set_assume_unchanged(&runner, &[special.to_owned()], true, cancel.clone())
        .await
        .expect("设置 assume-unchanged 应成功");

    assert!(
        load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries
            .is_empty()
    );
    assert_eq!(
        index_files(&runner, cancel.clone())
            .await
            .expect("读取 index_files 失败"),
        vec![
            IndexFile {
                path: "other.txt".to_owned(),
                assume_unchanged: false,
            },
            IndexFile {
                path: special.to_owned(),
                assume_unchanged: true,
            },
        ]
    );
    assert_eq!(
        assumed_unchanged(
            &runner,
            &[
                special.to_owned(),
                "other.txt".to_owned(),
                "missing.txt".to_owned(),
            ],
            cancel.clone(),
        )
        .await
        .expect("读取 assumed_unchanged 应成功"),
        vec![special]
    );

    set_assume_unchanged(&runner, &[special.to_owned()], false, cancel.clone())
        .await
        .expect("清除 assume-unchanged 应成功");
    assert!(
        assumed_unchanged(&runner, &[special.to_owned()], cancel.clone())
            .await
            .expect("读取 assumed_unchanged 应成功")
            .is_empty()
    );

    // 批量中包含不存在的路径时整批失败且不污染已跟踪文件标记。
    let batch_err = set_assume_unchanged(
        &runner,
        &["other.txt".to_owned(), "missing.txt".to_owned()],
        true,
        cancel.clone(),
    )
    .await
    .expect_err("含缺失路径应整批失败");
    assert!(matches!(
        batch_err,
        WorkingCopyServiceError::Execution(GitExecutionError::Git(git_err))
            if git_err.exit_code() == Some(128)
    ));
    assert!(
        index_files(&runner, cancel)
            .await
            .expect("读取 index_files 失败")
            .into_iter()
            .all(|item| !item.assume_unchanged)
    );
}

/// 验证 `binary_paths`、`path_extension`、`ignore_patterns` 与 `add_ignore_patterns` 的跨平台行为。
#[tokio::test]
async fn binary_paths_and_ignore_patterns_and_files() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    // `path_extension` 对正常扩展名、无扩展名与隐藏文件处理。
    assert_eq!(path_extension("a.log"), "log");
    assert_eq!(path_extension("archive.tar.gz"), "gz");
    assert_eq!(path_extension(".gitignore"), "");
    assert_eq!(path_extension("Makefile"), "");

    // `ignore_patterns` 覆盖 Items / Name / Type 转义、前缀 `#`/`!`、换行跳过与去重。
    assert_eq!(
        ignore_patterns(
            &[
                "dir/file [1] \\.txt".to_owned(),
                "#注释 ".to_owned(),
                "bad\nline.txt".to_owned(),
                "#注释 ".to_owned(),
            ],
            IgnorePatternScope::Items,
        ),
        vec!["/dir/file \\[1] \\\\.txt", "/#注释\\ "]
    );
    assert_eq!(
        ignore_patterns(
            &[
                "dir/#注释 ".to_owned(),
                "!important".to_owned(),
                "build/".to_owned(),
            ],
            IgnorePatternScope::Name,
        ),
        vec!["\\#注释\\ ", "\\!important", "build/"]
    );
    assert_eq!(
        ignore_patterns(
            &[
                "logs/a.log".to_owned(),
                "logs/b.log".to_owned(),
                "dir/".to_owned(),
                "keep".to_owned(),
                ".gitignore".to_owned(),
            ],
            IgnorePatternScope::Type,
        ),
        vec!["*.log"]
    );

    // 验证 `info/exclude` 自动建目录、NFC/NFD 去重且不建 `.gitignore`。
    let info_dir = repo.path().join(".git/info");
    let _ = std::fs::remove_dir_all(&info_dir);
    repo.write_file("café.txt", b"cafe\n");

    add_ignore_patterns(
        &runner,
        &["/café.txt".to_owned()],
        IgnoreFile::Exclude,
        cancel.clone(),
    )
    .await
    .expect("写入 info/exclude 应成功");
    add_ignore_patterns(
        &runner,
        &["/cafe\u{301}.txt".to_owned()],
        IgnoreFile::Exclude,
        cancel.clone(),
    )
    .await
    .expect("NFD 去重写入应成功");

    let exclude_content =
        std::fs::read_to_string(info_dir.join("exclude")).expect("读取 exclude 失败");
    assert_eq!(exclude_content.lines().count(), 1);
    assert_eq!(
        ignored_files(&runner, cancel.clone())
            .await
            .expect("读取 ignored_files 失败"),
        vec!["café.txt"]
    );
    assert!(!repo.path().join(".gitignore").exists());

    // `.gitignore` 中已有 CRLF 规则且无末尾换行时去重并补换行，被忽略目录只列一项。
    let special = "文件 ' [1].txt";
    let hash_prefixed = "#注释";
    for path in [
        special,
        "文件 x.txt",
        hash_prefixed,
        "logs/a.log",
        "logs/b.log",
        "keep.txt",
    ] {
        repo.write_file(path, b"x\n");
    }

    let items = ignore_patterns(
        &[special.to_owned(), hash_prefixed.to_owned()],
        IgnorePatternScope::Items,
    );
    repo.write_file(
        ".gitignore",
        format!("{}\r\n{}", items[0], items[1]).as_bytes(),
    );

    let mut combined = items.clone();
    combined.push("*.log".to_owned());
    add_ignore_patterns(&runner, &combined, IgnoreFile::Gitignore, cancel.clone())
        .await
        .expect("追加 .gitignore 应成功");

    let gitignore_text =
        std::fs::read_to_string(repo.path().join(".gitignore")).expect("读取 .gitignore 失败");
    assert_eq!(
        gitignore_text,
        format!("{}\r\n{}\n*.log\n", items[0], items[1])
    );

    let ignored = ignored_files(&runner, cancel.clone())
        .await
        .expect("读取 ignored_files 失败");
    let ignored_set: std::collections::HashSet<&str> = ignored.iter().map(String::as_str).collect();
    for expected in [special, hash_prefixed, "logs/", "café.txt"] {
        assert!(
            ignored_set.contains(expected),
            "缺少期望忽略项 {expected}, 实际: {ignored:?}"
        );
    }

    let visible: Vec<String> = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert!(visible.contains(&"文件 x.txt".to_owned()));
    assert!(visible.contains(&"keep.txt".to_owned()));

    // 验证 `binary_paths` 对含 NUL 二进制文件与文本文件的区分。
    repo.write_file("bin [1].dat", &[0, 1, 2]);
    repo.write_file("txt [1].txt", b"plain\n");
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存二进制与文本文件应成功");
    repo.commit_all("binary check");

    assert_eq!(
        binary_paths(
            &runner,
            &["bin [1].dat".to_owned(), "txt [1].txt".to_owned()],
            cancel,
        )
        .await
        .expect("binary_paths 应成功"),
        vec!["bin [1].dat"]
    );
}

/// 在 Unix 上验证含末尾空格的文件名写盘后能与转义后的 `.gitignore` 规则精确匹配（Windows NTFS 会剥离末尾空格）。
#[cfg(unix)]
#[tokio::test]
async fn unix_trailing_space_gitignore_pattern() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    let trailing_space = "#注释 ";
    repo.write_file(trailing_space, b"x\n");

    let items = ignore_patterns(&[trailing_space.to_owned()], IgnorePatternScope::Items);
    assert_eq!(items, vec!["/#注释\\ "]);

    add_ignore_patterns(&runner, &items, IgnoreFile::Gitignore, cancel.clone())
        .await
        .expect("写入末尾空格忽略规则应成功");

    let ignored = ignored_files(&runner, cancel)
        .await
        .expect("读取 ignored_files 失败");
    assert_eq!(ignored, vec![trailing_space]);
}

/// 验证 `apply_patch` 的前像哈希校验（匹配应用、远处行变化触发 `PatchPreimageMismatch` 与损坏补丁返回退出码 `128`）。
#[tokio::test]
async fn apply_patch_validates_preimage_and_preserves_git_errors() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    let special = "文件 ' [1].txt";
    let original = b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
    let changed = b"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n";
    let edited = b"1\n2\n3\n4\n5\n6\n7\n8\n9\nTEN\n";

    repo.write_file(special, original);
    repo.commit_all("lines");

    repo.write_file(special, changed);
    let patch_data = runner
        .run(
            &[
                "diff".to_owned(),
                "--full-index".to_owned(),
                "--".to_owned(),
                special.to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("生成补丁失败");

    repo.write_file(special, original);
    apply_patch(&runner, &patch_data, cancel.clone())
        .await
        .expect("前像匹配时应用补丁应成功");
    assert_eq!(
        std::fs::read(repo.path().join(special)).expect("读取文件失败"),
        changed
    );

    // 修改远处第 10 行：`git apply --check` 仍能对上上下文，但前像哈希核对必须拒绝。
    repo.write_file(special, edited);
    let mismatch_err = apply_patch(&runner, &patch_data, cancel.clone())
        .await
        .expect_err("前像不匹配时应报错");
    assert_eq!(
        mismatch_err,
        WorkingCopyServiceError::WorkingCopyFile(WorkingCopyFileError::PatchPreimageMismatch(
            vec![special.to_owned()]
        ))
    );
    assert_eq!(
        std::fs::read(repo.path().join(special)).expect("读取文件失败"),
        edited
    );

    // 损坏补丁在 `git apply --check` 阶段即被拒绝，保留退出码 `128`。
    let broken_err = apply_patch(&runner, b"diff --git a/x b/x\n@@ broken\n", cancel)
        .await
        .expect_err("损坏补丁应被 Git 拒绝");
    match broken_err {
        WorkingCopyServiceError::Execution(GitExecutionError::Git(git_err)) => {
            assert_eq!(git_err.exit_code(), Some(128));
            assert!(!git_err.result.stderr.is_empty());
        }

        other => panic!("期望 GitExecutionError::Git，实际为 {other:?}"),
    }
    assert_eq!(
        std::fs::read(repo.path().join(special)).expect("读取文件失败"),
        edited
    );
}
