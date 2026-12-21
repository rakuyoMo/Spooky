//! 储藏列表解析、工作区储藏保存 / 快照 / 应用 / 删除、单文件应用与自动储藏单元测试。

use std::collections::HashSet;
use std::error::Error as _;
use std::path::Path;

use crate::git::test_support::TempGitRepo;
use crate::git::{
    GitCommandResult, GitError, GitErrorKind, GitExecutionError, GitRunner, is_git_read_only,
};
use crate::history::HistoryError;
use crate::process::ProcessTerminationStatus;
use crate::runtime::{CancelToken, runtime};
use crate::ssh::{SshError, SshErrorKind};
use crate::working_copy::{
    FileChange, StatusEntry, StatusEntryKind, WorkingCopyError, WorkingCopyServiceError,
    load_status, stopped_on_conflicts,
};

use super::{
    StashEntry, StashError, apply, apply_file, changes, drop_stashes, has_conflicts,
    has_no_local_changes, list, parse_stash_list, reapply_auto_stash, save, snapshot,
    split_stash_subject, stashing_local_changes,
};

/// 在共享多线程运行时上同步驱动异步测试块。
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    runtime().block_on(future)
}

/// 将静态字符串切片转为参数列表。
fn args<const N: usize>(items: [&str; N]) -> Vec<String> {
    items.into_iter().map(str::to_owned).collect()
}

/// 读取 `Tests/SpookyKitTests/Fixtures/` 中的固定二进制夹具。
fn read_fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../Tests/SpookyKitTests/Fixtures")
        .join(name);

    std::fs::read(&path).unwrap_or_else(|err| panic!("failed to read fixture {name}: {err}"))
}

/// 构造包含两个已提交文件（路径含方括号与空格）的隔离临时仓库。
fn make_repo() -> TempGitRepo {
    let repo = TempGitRepo::new();
    repo.write_file("tracked [a].txt", b"base\n");
    repo.write_file("tracked x.txt", b"base\n");
    repo.commit_all("root");
    repo
}

/// 读取仓库内文件的 UTF-8 文本内容。
fn read_repo_file(repo: &TempGitRepo, rel: &str) -> String {
    std::fs::read_to_string(repo.path().join(rel)).expect("failed to read repo file")
}

/// 丢掉工作区与暂存区里的全部改动，连同未跟踪文件。
async fn discard_local_changes(runner: &GitRunner) {
    runner
        .run(&args(["reset", "-q", "--hard"]), None, CancelToken::new())
        .await
        .expect("reset --hard");

    runner
        .run(&args(["clean", "-q", "-f"]), None, CancelToken::new())
        .await
        .expect("clean -f");
}

/// 在 `feature` 分支上提交指定文件并切回 `main`，返回 `feature` 的提交哈希。
async fn commit_on_feature(repo: &TempGitRepo, path: &str, content: &[u8]) -> String {
    let runner = repo.runner();

    runner
        .run(
            &args(["switch", "-q", "-c", "feature"]),
            None,
            CancelToken::new(),
        )
        .await
        .expect("switch -c feature");

    repo.write_file(path, content);

    runner
        .run(
            &args(["--literal-pathspecs", "add", "--", path]),
            None,
            CancelToken::new(),
        )
        .await
        .expect("add feature file");

    runner
        .run(
            &args(["commit", "-q", "-m", "feature"]),
            None,
            CancelToken::new(),
        )
        .await
        .expect("commit feature");

    runner
        .run(&args(["switch", "-q", "main"]), None, CancelToken::new())
        .await
        .expect("switch main");

    let oid = runner
        .run(
            &args(["rev-parse", "--verify", "refs/heads/feature"]),
            None,
            CancelToken::new(),
        )
        .await
        .expect("resolve feature");

    String::from_utf8_lossy(&oid).trim().to_owned()
}

/// 在写事务内执行合并：遇到非冲突失败时直接抛出 `StashError`。
async fn run_merge_fail_on_conflicts(
    runner: &GitRunner,
    revision: &str,
    cancel: CancelToken,
) -> Result<(), StashError> {
    let merge_args = args([
        "-c",
        "merge.autoStash=false",
        "merge",
        "--no-edit",
        "--no-autostash",
        "--end-of-options",
        revision,
    ]);

    runner.run(&merge_args, None, cancel).await?;
    Ok(())
}

/// 在写事务内执行合并：停在待解决的冲突上时返回 `Ok(())`。
async fn run_merge_allow_conflicts(
    runner: &GitRunner,
    revision: &str,
    cancel: CancelToken,
) -> Result<(), StashError> {
    let merge_args = args([
        "-c",
        "merge.autoStash=false",
        "merge",
        "--no-edit",
        "--no-autostash",
        "--end-of-options",
        revision,
    ]);

    match runner.run(&merge_args, None, cancel.clone()).await {
        Ok(_) => Ok(()),

        Err(GitExecutionError::Git(git_err)) if git_err.exit_code() == Some(1) => {
            if stopped_on_conflicts(runner, "MERGE_HEAD", cancel).await? {
                Ok(())
            } else {
                Err(git_err.into())
            }
        }

        Err(other) => Err(other.into()),
    }
}

/// 核对没有改动时 `save` 与 `snapshot` 都返回 `NoLocalChanges` 并保留 Git 原文。
async fn expect_nothing_to_save(runner: &GitRunner) {
    let save_err = save(runner, "", false, None, CancelToken::new())
        .await
        .expect_err("没有改动时保存应失败");

    match save_err {
        StashError::NoLocalChanges(result) => {
            assert_eq!(result.exit_code(), Some(0));
            assert!(String::from_utf8_lossy(&result.stdout).contains("No local changes to save"));
        }

        other => panic!("unexpected save error: {other:?}"),
    }

    let snap_err = snapshot(runner, "", false, None, CancelToken::new())
        .await
        .expect_err("没有改动时快照应失败");

    assert!(matches!(snap_err, StashError::NoLocalChanges(_)));
    assert!(
        list(runner, CancelToken::new())
            .await
            .expect("list")
            .is_empty()
    );
}

/// 核对自动储藏在原操作失败或停在冲突上时保留储藏、工作区存在冲突且本地改动未套回。
async fn expect_stash_kept(repo: &TempGitRepo, messages: &[&str]) {
    let runner = repo.runner();
    let entries = list(&runner, CancelToken::new()).await.expect("list");

    let actual_messages: Vec<String> = entries
        .iter()
        .map(|entry| entry.message().expect("stash message"))
        .collect();

    assert_eq!(actual_messages, messages);

    let status = load_status(&runner, false, CancelToken::new())
        .await
        .expect("status");

    assert!(
        status
            .entries
            .iter()
            .any(|entry| entry.kind == StatusEntryKind::Conflicted)
    );
    assert_eq!(read_repo_file(repo, "tracked x.txt"), "base\n");
}

/// 清空现有储藏并制造序号 `0` 与 `2` 共享哈希 `A`、序号 `1` 为哈希 `B` 的储藏列表。
async fn build_shared_hash_stashes(
    repo: &TempGitRepo,
    runner: &GitRunner,
) -> (String, String, Vec<StashEntry>) {
    runner
        .run(&args(["stash", "clear"]), None, CancelToken::new())
        .await
        .expect("stash clear");

    repo.write_file("tracked x.txt", b"stash A\n");
    let id_a = save(runner, "A", false, None, CancelToken::new())
        .await
        .expect("save A");

    repo.write_file("tracked x.txt", b"stash B\n");
    let id_b = save(runner, "B", false, None, CancelToken::new())
        .await
        .expect("save B");

    runner
        .run(
            &args(["stash", "store", "-m", "On main: A", &id_a]),
            None,
            CancelToken::new(),
        )
        .await
        .expect("stash store A");

    let entries = list(runner, CancelToken::new()).await.expect("list shared");

    let actual: Vec<(usize, &str)> = entries
        .iter()
        .map(|entry| (entry.index, entry.id.as_str()))
        .collect();

    let expected = [(0, id_a.as_str()), (1, id_b.as_str()), (2, id_a.as_str())];
    assert_eq!(actual, expected);

    (id_a, id_b, entries)
}

#[test]
fn parse_fixtures_malformed_and_command_classification() {
    let stashes = parse_stash_list(&read_fixture("stash-list.bin")).expect("sha1 stash list");
    assert_eq!(
        stashes.iter().map(|entry| entry.index).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert!(stashes.iter().all(|entry| entry.id.len() == 40));

    // 快照经 `stash store` 登记，提交标题仍是 `stash create` 写下的 “On <分支>: <说明>”。
    assert_eq!(stashes[0].branch().as_deref(), Some("main"));
    assert_eq!(stashes[0].message().as_deref(), Some("snapshot note"));
    assert_eq!(stashes[0].untracked_commit(), None);
    assert_eq!(stashes[0].date_unix, 1_767_323_220);

    // 说明里的冒号属于说明本身，分支名不含冒号。
    assert_eq!(stashes[1].branch().as_deref(), Some("功能/分支"));
    assert_eq!(stashes[1].message().as_deref(), Some("说明: 带冒号"));
    assert_eq!(stashes[1].parents.len(), 3);
    assert_eq!(
        stashes[1].untracked_commit(),
        Some(stashes[1].parents[2].as_str())
    );

    // Git 自动生成的标题没有用户说明，基准提交是第一个父提交。
    assert_eq!(stashes[2].branch().as_deref(), Some("功能/分支"));
    assert_eq!(stashes[2].message(), None);
    assert_eq!(stashes[2].base(), stashes[2].parents[0]);
    assert_eq!(stashes[2].reference(), "stash@{2}");

    // SHA-256 仓库的哈希同样可以解析。
    let sha256 =
        parse_stash_list(&read_fixture("stash-list-sha256.bin")).expect("sha256 stash list");
    assert_eq!(sha256.len(), 3);
    assert!(
        sha256
            .iter()
            .all(|entry| entry.id.len() == 64 && entry.parents.iter().all(|p| p.len() == 64))
    );

    // 核对标题切分与非标准标题回退语义。
    assert_eq!(split_stash_subject("custom"), None);
    assert_eq!(split_stash_subject("On main: "), Some(("main", "", false)));

    let custom_entry = StashEntry {
        index: 0,
        id: "a".repeat(40),
        parents: vec!["b".repeat(40), "c".repeat(40)],
        date_unix: 100,
        subject: "custom note".to_owned(),
    };
    assert_eq!(custom_entry.branch(), None);
    assert_eq!(custom_entry.message().as_deref(), Some("custom note"));

    let empty_subject_entry = StashEntry {
        subject: String::new(),
        ..custom_entry.clone()
    };
    assert_eq!(empty_subject_entry.message(), None);

    let empty_rest_entry = StashEntry {
        subject: "On main: ".to_owned(),
        ..custom_entry
    };
    assert_eq!(empty_rest_entry.message(), None);

    // 7 种畸形输出必须整份拒绝。
    let hash = "a".repeat(40);
    let parents = format!("{hash} {}", "b".repeat(40));
    let valid = format!("stash@{{0}}\0{hash}\0{parents}\0100\0On main: x\0");

    assert_eq!(parse_stash_list(valid.as_bytes()).unwrap().len(), 1);
    assert!(parse_stash_list(&[]).unwrap().is_empty());

    let broken = [
        valid[..valid.len() - 1].to_owned(),
        format!("stash@{{0}}\0{hash}\0{parents}\0100\0"),
        format!("stash@{{2026-01-01}}\0{hash}\0{parents}\0100\0x\0"),
        format!("refs/stash@{{0}}\0{hash}\0{parents}\0100\0x\0"),
        format!("stash@{{0}}\0{hash}\0{hash}\0100\0x\0"),
        format!("stash@{{0}}\0HEAD\0{parents}\0100\0x\0"),
        format!("stash@{{0}}\0{hash}\0{parents}\0soon\0x\0"),
    ];

    for bad in broken {
        assert_eq!(
            parse_stash_list(bad.as_bytes()),
            Err(StashError::MalformedOutput("stash list".to_owned()))
        );
    }

    // 只有列出与查看储藏属于只读查询，其余全部按写操作排队。
    assert!(is_git_read_only(&args([
        "-c",
        "log.date=default",
        "stash",
        "list",
        "-z"
    ])));
    assert!(is_git_read_only(&args([
        "stash",
        "show",
        "-p",
        "stash@{0}"
    ])));

    let writes = [
        vec!["stash".to_owned()],
        vec!["stash".to_owned(), "push".to_owned()],
        vec![
            "--literal-pathspecs".to_owned(),
            "stash".to_owned(),
            "push".to_owned(),
            "-u".to_owned(),
        ],
        vec!["stash".to_owned(), "apply".to_owned()],
        vec!["stash".to_owned(), "pop".to_owned(), "--index".to_owned()],
        vec!["stash".to_owned(), "drop".to_owned()],
        vec!["stash".to_owned(), "store".to_owned()],
        vec!["stash".to_owned(), "create".to_owned()],
    ];

    for write_args in writes {
        assert!(!is_git_read_only(&write_args));
    }
}

#[test]
fn stash_error_passthrough_conversions_and_text_detectors() {
    let no_changes_result = GitCommandResult::new(
        args(["stash", "push"]),
        b"No local changes to save\r\n".to_vec(),
        Vec::new(),
        Some(ProcessTerminationStatus::Exited(0)),
        false,
    );
    assert!(has_no_local_changes(&no_changes_result));
    assert!(!has_conflicts(&no_changes_result));

    let conflict_result = GitCommandResult::new(
        args(["stash", "pop"]),
        b"CONFLICT (content): Merge conflict in a.txt\r\n".to_vec(),
        Vec::new(),
        Some(ProcessTerminationStatus::Exited(1)),
        false,
    );
    assert!(has_conflicts(&conflict_result));

    let stderr_conflict_result = GitCommandResult::new(
        args(["stash", "pop"]),
        Vec::new(),
        b"CONFLICT (modify/delete): b.txt\n".to_vec(),
        Some(ProcessTerminationStatus::Exited(1)),
        false,
    );
    assert!(has_conflicts(&stderr_conflict_result));

    let cancelled_git = GitError::cancelled(&args(["stash"]));
    let non_cancelled_git = GitError {
        result: conflict_result.clone(),
        kind: GitErrorKind::CommandFailed,
        diagnostic: None,
    };
    let ssh_error = SshError::new(SshErrorKind::Unavailable);

    // 取消、SSH 断线及所有储藏专有变体均穿透，其余包装为 `OperationFailed` / `ReapplyFailed`。
    assert!(StashError::Cancelled.is_auto_stash_passthrough());
    assert!(StashError::from(ssh_error.clone()).is_auto_stash_passthrough());
    assert!(StashError::from(cancelled_git).is_auto_stash_passthrough());
    assert!(!StashError::from(non_cancelled_git.clone()).is_auto_stash_passthrough());

    assert!(StashError::NoLocalChanges(no_changes_result).is_auto_stash_passthrough());
    assert!(StashError::StashChanged.is_auto_stash_passthrough());
    assert!(StashError::Conflicts(conflict_result).is_auto_stash_passthrough());
    assert!(
        StashError::OperationConflicts {
            stash: "s".to_owned(),
        }
        .is_auto_stash_passthrough()
    );

    let op_failed = StashError::OperationFailed {
        stash: "s".to_owned(),
        underlying: Box::new(StashError::InvalidSelection),
    };
    assert!(op_failed.is_auto_stash_passthrough());
    assert!(op_failed.source().is_some());
    assert!(op_failed.to_string().contains("operation failed"));

    let reapply_failed = StashError::ReapplyFailed {
        stash: "s".to_owned(),
        underlying: Box::new(StashError::Internal("boom".to_owned())),
    };
    assert!(reapply_failed.is_auto_stash_passthrough());
    assert!(reapply_failed.source().is_some());
    assert!(reapply_failed.to_string().contains("reapply failed"));

    assert!(!StashError::InvalidSelection.is_auto_stash_passthrough());
    assert!(!StashError::MalformedOutput("x".to_owned()).is_auto_stash_passthrough());
    assert!(!StashError::Internal("x".to_owned()).is_auto_stash_passthrough());

    // 转换链检查。
    assert_eq!(
        StashError::from(HistoryError::InvalidQuery),
        StashError::InvalidSelection
    );
    assert_eq!(
        StashError::from(HistoryError::MalformedOutput("log".to_owned())),
        StashError::MalformedOutput("log".to_owned())
    );
    assert_eq!(
        StashError::from(HistoryError::WorkingCopy(
            WorkingCopyError::InvalidSelection
        )),
        StashError::InvalidSelection
    );
    assert_eq!(
        StashError::from(HistoryError::Ssh(ssh_error.clone())),
        StashError::Execution(GitExecutionError::Ssh(ssh_error))
    );
    assert_eq!(
        StashError::from(WorkingCopyServiceError::MalformedOutput(
            "status".to_owned()
        )),
        StashError::MalformedOutput("status".to_owned())
    );
    assert_eq!(
        StashError::from(WorkingCopyServiceError::InvalidQuery),
        StashError::InvalidSelection
    );
    assert_eq!(
        StashError::from(GitExecutionError::Git(non_cancelled_git.clone())),
        StashError::Execution(GitExecutionError::Git(non_cancelled_git))
    );
}

#[test]
fn save_apply_pop_and_drop() {
    let repo = make_repo();
    let runner = repo.runner();

    block_on(async {
        // 只有未跟踪文件但不包含未跟踪文件时没有可储藏的改动。
        repo.write_file("未跟踪.txt", b"new\n");
        expect_nothing_to_save(&runner).await;

        repo.write_file("tracked [a].txt", b"staged\n");
        runner
            .run(
                &args(["--literal-pathspecs", "add", "--", "tracked [a].txt"]),
                None,
                CancelToken::new(),
            )
            .await
            .expect("stage");
        repo.write_file("tracked x.txt", b"unstaged\n");

        let saved_id = save(&runner, "说明 -m", true, None, CancelToken::new())
            .await
            .expect("save");

        assert!(
            load_status(&runner, false, CancelToken::new())
                .await
                .expect("status")
                .entries
                .is_empty()
        );

        let listed = list(&runner, CancelToken::new()).await.expect("list");
        assert_eq!(listed.len(), 1);
        let saved = &listed[0];
        assert_eq!(saved.id, saved_id);
        assert_eq!(saved.message().as_deref(), Some("说明 -m"));
        assert_eq!(saved.branch().as_deref(), Some("main"));
        assert!(saved.untracked_commit().is_some());

        // 应用保留储藏；恢复暂存区后已暂存的文件仍是已暂存状态。
        apply(&runner, saved, true, false, CancelToken::new())
            .await
            .expect("apply");

        let restored = load_status(&runner, false, CancelToken::new())
            .await
            .expect("status")
            .entries;

        assert_eq!(
            restored
                .iter()
                .find(|entry| entry.path == "tracked [a].txt")
                .and_then(|entry| entry.staged),
            Some(FileChange::Modified)
        );
        assert_eq!(
            restored
                .iter()
                .find(|entry| entry.path == "tracked x.txt")
                .and_then(|entry| entry.unstaged),
            Some(FileChange::Modified)
        );
        assert!(
            restored
                .iter()
                .any(|entry| entry.path == "未跟踪.txt" && entry.kind == StatusEntryKind::Untracked)
        );
        assert_eq!(
            list(&runner, CancelToken::new()).await.expect("list").len(),
            1
        );

        // 不恢复暂存区的 Pop：改动全部回到工作区且未暂存，成功后储藏被删除。
        discard_local_changes(&runner).await;

        let current = list(&runner, CancelToken::new()).await.expect("list");
        apply(&runner, &current[0], false, true, CancelToken::new())
            .await
            .expect("pop");

        let popped = load_status(&runner, false, CancelToken::new())
            .await
            .expect("status")
            .entries;

        let popped_a = popped
            .iter()
            .find(|entry| entry.path == "tracked [a].txt")
            .expect("tracked [a].txt");
        assert_eq!(popped_a.staged, None);
        assert_eq!(popped_a.unstaged, Some(FileChange::Modified));
        assert!(
            list(&runner, CancelToken::new())
                .await
                .expect("list")
                .is_empty()
        );

        // 空列表删除直接返回，不触碰仓库。
        drop_stashes(&runner, &[], CancelToken::new())
            .await
            .expect("empty drop");

        // 存下三个储藏，删除第一个与第三个。
        discard_local_changes(&runner).await;

        for message in ["one", "two", "three"] {
            repo.write_file("tracked x.txt", format!("{message}\n").as_bytes());
            save(&runner, message, false, None, CancelToken::new())
                .await
                .expect("save item");
        }

        let all = list(&runner, CancelToken::new()).await.expect("list");
        drop_stashes(
            &runner,
            &[all[0].clone(), all[2].clone()],
            CancelToken::new(),
        )
        .await
        .expect("drop selected");

        let remaining: Vec<Option<String>> = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .iter()
            .map(StashEntry::message)
            .collect();

        assert_eq!(remaining, vec![Some("two".to_owned())]);
    });
}

#[test]
fn partial_stash_and_snapshots() {
    let repo = make_repo();
    let runner = repo.runner();

    block_on(async {
        let empty: [StatusEntry; 0] = [];
        assert_eq!(
            save(&runner, "empty", false, Some(&empty), CancelToken::new()).await,
            Err(StashError::InvalidSelection)
        );
        assert_eq!(
            snapshot(&runner, "empty", true, Some(&empty), CancelToken::new()).await,
            Err(StashError::InvalidSelection)
        );

        repo.write_file("tracked [a].txt", b"changed\n");
        repo.write_file("tracked x.txt", b"changed\n");
        repo.write_file("新 [b].txt", b"new\n");
        repo.write_file("新 a.txt", b"new\n");

        let entries = load_status(&runner, false, CancelToken::new())
            .await
            .expect("status")
            .entries;

        let selected: Vec<StatusEntry> = entries
            .into_iter()
            .filter(|entry| entry.path == "tracked [a].txt" || entry.path == "新 [b].txt")
            .collect();

        save(
            &runner,
            "partial",
            true,
            Some(&selected),
            CancelToken::new(),
        )
        .await
        .expect("partial save");

        let remaining: HashSet<String> = load_status(&runner, false, CancelToken::new())
            .await
            .expect("status")
            .entries
            .into_iter()
            .map(|entry| entry.path)
            .collect();

        assert_eq!(
            remaining,
            HashSet::from(["tracked x.txt".to_owned(), "新 a.txt".to_owned()])
        );

        let stash = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .into_iter()
            .next()
            .expect("stash");

        let files = changes(&runner, &stash, CancelToken::new())
            .await
            .expect("changes");

        let file_paths: HashSet<String> = files.iter().map(|item| item.file.path.clone()).collect();
        assert_eq!(
            file_paths,
            HashSet::from(["tracked [a].txt".to_owned(), "新 [b].txt".to_owned()])
        );
        assert!(
            files
                .iter()
                .find(|item| item.file.path == "新 [b].txt")
                .is_some_and(|item| item.is_untracked)
        );

        // 清空工作区与储藏，从新的改动开始核对快照。
        discard_local_changes(&runner).await;
        runner
            .run(&args(["stash", "clear"]), None, CancelToken::new())
            .await
            .expect("stash clear");

        repo.write_file("tracked [a].txt", b"staged\n");
        runner
            .run(
                &args(["--literal-pathspecs", "add", "--", "tracked [a].txt"]),
                None,
                CancelToken::new(),
            )
            .await
            .expect("stage");
        repo.write_file("tracked x.txt", b"unstaged\n");
        repo.write_file("untracked.txt", b"new\n");

        let before = load_status(&runner, false, CancelToken::new())
            .await
            .expect("before status");

        snapshot(&runner, "全部", false, None, CancelToken::new())
            .await
            .expect("whole snapshot");

        assert_eq!(
            load_status(&runner, false, CancelToken::new())
                .await
                .expect("after whole"),
            before
        );

        let partial_entries: Vec<StatusEntry> = before
            .entries
            .iter()
            .filter(|entry| entry.path == "tracked x.txt" || entry.path == "untracked.txt")
            .cloned()
            .collect();

        snapshot(
            &runner,
            "部分",
            true,
            Some(&partial_entries),
            CancelToken::new(),
        )
        .await
        .expect("partial snapshot");

        assert_eq!(
            load_status(&runner, false, CancelToken::new())
                .await
                .expect("after partial"),
            before
        );
        assert_eq!(read_repo_file(&repo, "tracked x.txt"), "unstaged\n");

        let stashes = list(&runner, CancelToken::new()).await.expect("list");
        let messages: Vec<Option<String>> = stashes.iter().map(StashEntry::message).collect();
        assert_eq!(
            messages,
            vec![Some("部分".to_owned()), Some("全部".to_owned())]
        );

        let whole_paths: HashSet<String> = changes(&runner, &stashes[1], CancelToken::new())
            .await
            .expect("whole changes")
            .into_iter()
            .map(|item| item.file.path)
            .collect();
        assert_eq!(
            whole_paths,
            HashSet::from(["tracked [a].txt".to_owned(), "tracked x.txt".to_owned()])
        );

        // Git 的部分储藏总是记下整个暂存区，所选文件之外已暂存的改动也在储藏里。
        let partial_paths: HashSet<String> = changes(&runner, &stashes[0], CancelToken::new())
            .await
            .expect("partial changes")
            .into_iter()
            .map(|item| item.file.path)
            .collect();

        let expected_subset =
            HashSet::from(["tracked x.txt".to_owned(), "untracked.txt".to_owned()]);
        assert!(partial_paths.is_superset(&expected_subset));
    });
}

#[test]
fn changed_index_and_apply_conflict() {
    let repo = make_repo();
    let runner = repo.runner();

    block_on(async {
        repo.write_file("tracked x.txt", b"first\n");
        save(&runner, "first", false, None, CancelToken::new())
            .await
            .expect("save first");

        let listed = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .into_iter()
            .next()
            .expect("first stash");

        // 模拟终端里的另一次储藏，旧记录的序号 0 现在指向新储藏。
        repo.write_file("tracked x.txt", b"second\n");
        runner
            .run(
                &args(["stash", "push", "-q", "-m", "terminal"]),
                None,
                CancelToken::new(),
            )
            .await
            .expect("terminal stash");

        assert_eq!(
            drop_stashes(&runner, std::slice::from_ref(&listed), CancelToken::new()).await,
            Err(StashError::StashChanged)
        );
        assert_eq!(
            apply(&runner, &listed, false, false, CancelToken::new()).await,
            Err(StashError::StashChanged)
        );

        let messages: Vec<Option<String>> = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .iter()
            .map(StashEntry::message)
            .collect();
        assert_eq!(
            messages,
            vec![Some("terminal".to_owned()), Some("first".to_owned())]
        );
        assert!(
            load_status(&runner, false, CancelToken::new())
                .await
                .expect("status")
                .entries
                .is_empty()
        );

        // 储藏之后同一个文件又提交了别的内容，Pop 停在冲突上。
        repo.write_file("tracked x.txt", b"stashed\n");
        save(&runner, "conflict", false, None, CancelToken::new())
            .await
            .expect("save conflict");

        repo.write_file("tracked x.txt", b"committed\n");
        runner
            .run(
                &args(["commit", "-q", "-am", "change"]),
                None,
                CancelToken::new(),
            )
            .await
            .expect("commit");

        let conflicting = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .into_iter()
            .next()
            .expect("conflict stash");

        match apply(&runner, &conflicting, false, true, CancelToken::new()).await {
            Err(StashError::Conflicts(result)) => {
                assert_eq!(result.exit_code(), Some(1));
            }

            other => panic!("expected StashError::Conflicts, got {other:?}"),
        }

        let kept_messages: Vec<Option<String>> = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .iter()
            .map(StashEntry::message)
            .collect();
        assert_eq!(
            kept_messages,
            vec![
                Some("conflict".to_owned()),
                Some("terminal".to_owned()),
                Some("first".to_owned()),
            ]
        );
        assert!(
            load_status(&runner, false, CancelToken::new())
                .await
                .expect("status")
                .entries
                .iter()
                .any(|entry| entry.kind == StatusEntryKind::Conflicted)
        );
    });
}

#[test]
fn drop_stashes_duplicate_indices_and_shared_hashes() {
    let repo = make_repo();
    let runner = repo.runner();

    block_on(async {
        for message in ["one", "two", "three"] {
            repo.write_file("tracked x.txt", format!("{message}\n").as_bytes());
            save(&runner, message, false, None, CancelToken::new())
                .await
                .expect("save item");
        }

        let all = list(&runner, CancelToken::new()).await.expect("list");

        let expected_messages = vec![
            Some("three".to_owned()),
            Some("two".to_owned()),
            Some("one".to_owned()),
        ];

        // 同一 `stash@{0}` 重复传入两次时必须在写入前整批拒绝，不能误删 `two` 与 `one`。
        let duplicate_same = [all[0].clone(), all[0].clone()];

        assert_eq!(
            drop_stashes(&runner, &duplicate_same, CancelToken::new()).await,
            Err(StashError::InvalidSelection)
        );

        let after_same = list(&runner, CancelToken::new()).await.expect("list");

        let after_same_messages: Vec<Option<String>> =
            after_same.iter().map(StashEntry::message).collect();

        assert_eq!(after_same, all);
        assert_eq!(after_same_messages, expected_messages);

        // 同一序号对应不同哈希时整批拒绝，三条储藏均保持原样。
        let conflicting_hash = [
            all[0].clone(),
            StashEntry {
                index: all[0].index,
                ..all[1].clone()
            },
        ];

        assert_eq!(
            drop_stashes(&runner, &conflicting_hash, CancelToken::new()).await,
            Err(StashError::InvalidSelection)
        );

        let after_conflict = list(&runner, CancelToken::new()).await.expect("list");
        assert_eq!(after_conflict, all);

        // 混入另一条有效记录 `stash@{1}` 时同样必须在写入前整批拒绝，有效记录也不能被删。
        let mixed_with_valid = [
            all[1].clone(),
            all[0].clone(),
            StashEntry {
                index: all[0].index,
                ..all[1].clone()
            },
        ];

        assert_eq!(
            drop_stashes(&runner, &mixed_with_valid, CancelToken::new()).await,
            Err(StashError::InvalidSelection)
        );

        let after_mixed = list(&runner, CancelToken::new()).await.expect("list");
        assert_eq!(after_mixed, all);

        // 序号 `0` 与 `2` 共享同一哈希 `A`、序号 `1` 为 `B`：仅删除 `stash@{2}` 时保留 `0` 与 `1`。
        let (id_a, id_b, shared_for_single) = build_shared_hash_stashes(&repo, &runner).await;

        drop_stashes(&runner, &[shared_for_single[2].clone()], CancelToken::new())
            .await
            .expect("drop index 2 with shared hash");

        let remaining_after_single: Vec<(usize, String)> = list(&runner, CancelToken::new())
            .await
            .expect("list after single drop")
            .into_iter()
            .map(|entry| (entry.index, entry.id))
            .collect();

        assert_eq!(remaining_after_single, vec![(0, id_a), (1, id_b)]);

        // 同时删除共享同一哈希的 `stash@{0}` 与 `stash@{2}` 时应按降序删除，只保留 `B`。
        let (_, expected_b, shared_for_both) = build_shared_hash_stashes(&repo, &runner).await;

        drop_stashes(
            &runner,
            &[shared_for_both[0].clone(), shared_for_both[2].clone()],
            CancelToken::new(),
        )
        .await
        .expect("drop indices 0 and 2 with shared hash");

        let remaining_after_both: Vec<(usize, String)> = list(&runner, CancelToken::new())
            .await
            .expect("list after dropping 0 and 2")
            .into_iter()
            .map(|entry| (entry.index, entry.id))
            .collect();

        assert_eq!(remaining_after_both, vec![(0, expected_b)]);
    });
}

#[test]
fn apply_single_file() {
    let repo = make_repo();
    let runner = repo.runner();

    block_on(async {
        repo.write_file("tracked [a].txt", b"stashed\n");
        repo.write_file("tracked x.txt", b"stashed\n");
        repo.write_file("新 文件.txt", b"new\n");

        save(&runner, "files", true, None, CancelToken::new())
            .await
            .expect("save");

        let stash = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .into_iter()
            .next()
            .expect("stash");

        let files = changes(&runner, &stash, CancelToken::new())
            .await
            .expect("changes");

        let tracked_a = files
            .iter()
            .find(|item| item.file.path == "tracked [a].txt")
            .expect("tracked [a].txt");
        let untracked_file = files
            .iter()
            .find(|item| item.file.path == "新 文件.txt")
            .expect("新 文件.txt");

        apply_file(&runner, tracked_a, &stash, CancelToken::new())
            .await
            .expect("apply tracked");
        apply_file(&runner, untracked_file, &stash, CancelToken::new())
            .await
            .expect("apply untracked");

        let entries = load_status(&runner, false, CancelToken::new())
            .await
            .expect("status")
            .entries;

        let paths: HashSet<String> = entries.iter().map(|entry| entry.path.clone()).collect();
        assert_eq!(
            paths,
            HashSet::from(["tracked [a].txt".to_owned(), "新 文件.txt".to_owned()])
        );
        assert_eq!(
            entries
                .iter()
                .find(|entry| entry.path == "tracked [a].txt")
                .and_then(|entry| entry.staged),
            None
        );
        assert_eq!(read_repo_file(&repo, "新 文件.txt"), "new\n");

        // 本地改动与储藏冲突时 `git apply` 失败，工作区保持原样。
        repo.write_file("tracked x.txt", b"local\n");

        let tracked_x = files
            .iter()
            .find(|item| item.file.path == "tracked x.txt")
            .expect("tracked x.txt");

        match apply_file(&runner, tracked_x, &stash, CancelToken::new()).await {
            Err(StashError::Execution(GitExecutionError::Git(git_err))) => {
                assert_eq!(git_err.exit_code(), Some(1));
                assert!(
                    String::from_utf8_lossy(&git_err.result.stderr)
                        .contains("patch does not apply")
                );
            }

            other => panic!("expected git apply failure, got {other:?}"),
        }

        assert_eq!(read_repo_file(&repo, "tracked x.txt"), "local\n");
    });
}

#[cfg(unix)]
#[test]
fn wildcard_star_filenames_on_unix() {
    let repo = TempGitRepo::new();
    repo.write_file("tracked *.txt", b"base\n");
    repo.write_file("tracked x.txt", b"base\n");
    repo.commit_all("root");

    let runner = repo.runner();

    block_on(async {
        repo.write_file("tracked *.txt", b"changed\n");
        repo.write_file("tracked x.txt", b"changed\n");
        repo.write_file("新 [*].txt", b"new\n");
        repo.write_file("新 a.txt", b"new\n");

        let entries = load_status(&runner, false, CancelToken::new())
            .await
            .expect("status")
            .entries;

        let selected: Vec<StatusEntry> = entries
            .into_iter()
            .filter(|entry| entry.path == "tracked *.txt" || entry.path == "新 [*].txt")
            .collect();

        save(&runner, "star", true, Some(&selected), CancelToken::new())
            .await
            .expect("partial save with *");

        let stash = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .into_iter()
            .next()
            .expect("stash");

        let files = changes(&runner, &stash, CancelToken::new())
            .await
            .expect("changes");

        let star_file = files
            .iter()
            .find(|item| item.file.path == "tracked *.txt")
            .expect("tracked *.txt");

        apply_file(&runner, star_file, &stash, CancelToken::new())
            .await
            .expect("apply_file with *");

        assert_eq!(read_repo_file(&repo, "tracked *.txt"), "changed\n");
    });
}

#[test]
fn auto_stash_merge_cancel_and_keep() {
    let repo = make_repo();
    let runner = repo.runner();

    block_on(async {
        commit_on_feature(&repo, "feature.txt", b"feature\n").await;

        repo.write_file("tracked x.txt", b"local\n");
        runner
            .run(
                &args(["--literal-pathspecs", "add", "--", "tracked x.txt"]),
                None,
                CancelToken::new(),
            )
            .await
            .expect("stage");
        repo.write_file("未跟踪.txt", b"new\n");

        stashing_local_changes(
            &runner,
            "auto",
            true,
            CancelToken::new(),
            |scoped| async move {
                run_merge_allow_conflicts(&scoped, "refs/heads/feature", CancelToken::new()).await
            },
        )
        .await
        .expect("auto stash merge");

        assert_eq!(read_repo_file(&repo, "feature.txt"), "feature\n");

        let entries = load_status(&runner, false, CancelToken::new())
            .await
            .expect("status")
            .entries;

        assert_eq!(
            entries
                .iter()
                .find(|entry| entry.path == "tracked x.txt")
                .and_then(|entry| entry.staged),
            Some(FileChange::Modified)
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry.path == "未跟踪.txt" && entry.kind == StatusEntryKind::Untracked)
        );
        assert!(
            list(&runner, CancelToken::new())
                .await
                .expect("list")
                .is_empty()
        );

        // 储藏之后原操作被取消：不包装成 `OperationFailed`，储藏保留。
        let cancel_err =
            stashing_local_changes(&runner, "cancelled", true, CancelToken::new(), |_| async {
                Err(StashError::Cancelled)
            })
            .await
            .expect_err("cancelled operation");

        assert_eq!(cancel_err, StashError::Cancelled);

        let messages_after_cancel: Vec<Option<String>> = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .iter()
            .map(StashEntry::message)
            .collect();
        assert_eq!(messages_after_cancel, vec![Some("cancelled".to_owned())]);

        // 不恢复：操作完成后储藏保留，改动不回到工作区。
        repo.write_file("tracked x.txt", b"kept\n");

        stashing_local_changes(
            &runner,
            "kept",
            false,
            CancelToken::new(),
            |scoped| async move {
                run_merge_allow_conflicts(&scoped, "refs/heads/feature", CancelToken::new()).await
            },
        )
        .await
        .expect("auto stash keep");

        let messages_after_keep: Vec<Option<String>> = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .iter()
            .map(StashEntry::message)
            .collect();
        assert_eq!(
            messages_after_keep,
            vec![Some("kept".to_owned()), Some("cancelled".to_owned())]
        );
        assert_eq!(read_repo_file(&repo, "tracked x.txt"), "base\n");
    });
}

#[test]
fn auto_stash_operation_failed_and_conflicts() {
    let repo = make_repo();
    let runner = repo.runner();

    block_on(async {
        // `main` 与 `feature` 改了同一个文件，另有本地改动需要先储藏。
        commit_on_feature(&repo, "tracked [a].txt", b"feature\n").await;
        repo.write_file("tracked [a].txt", b"main\n");
        runner
            .run(
                &args(["commit", "-q", "-am", "main change"]),
                None,
                CancelToken::new(),
            )
            .await
            .expect("main commit");
        repo.write_file("tracked x.txt", b"local\n");

        // 拉取里的合并把冲突当作失败抛出。
        let failed = stashing_local_changes(
            &runner,
            "failed",
            true,
            CancelToken::new(),
            |scoped| async move {
                run_merge_fail_on_conflicts(&scoped, "refs/heads/feature", CancelToken::new()).await
            },
        )
        .await
        .expect_err("failed merge should report OperationFailed");

        match failed {
            StashError::OperationFailed { stash, underlying } => {
                assert_eq!(stash, "failed");

                match *underlying {
                    StashError::Execution(GitExecutionError::Git(git_err)) => {
                        assert_eq!(git_err.exit_code(), Some(1));
                    }

                    other => panic!("expected underlying GitError, got {other:?}"),
                }
            }

            other => panic!("expected OperationFailed, got {other:?}"),
        }

        expect_stash_kept(&repo, &["failed"]).await;

        // 放弃这次合并，同样的本地改动再经停在冲突上的合并储藏一次。
        runner
            .run(&args(["merge", "--abort"]), None, CancelToken::new())
            .await
            .expect("merge --abort");
        repo.write_file("tracked x.txt", b"local\n");

        let conflicts_err = stashing_local_changes(
            &runner,
            "auto",
            true,
            CancelToken::new(),
            |scoped| async move {
                run_merge_allow_conflicts(&scoped, "refs/heads/feature", CancelToken::new()).await
            },
        )
        .await
        .expect_err("conflicted merge should report OperationConflicts");

        assert_eq!(
            conflicts_err,
            StashError::OperationConflicts {
                stash: "auto".to_owned(),
            }
        );

        expect_stash_kept(&repo, &["auto", "failed"]).await;
    });
}

#[test]
fn auto_stash_reapply_failure_and_missing_stash() {
    let repo = make_repo();
    let runner = repo.runner();

    block_on(async {
        let feature = commit_on_feature(&repo, "tracked x.txt", b"feature\n").await;

        // 已暂存的本地改动与合并进来的版本冲突，带暂存区状态的恢复无法完成。
        repo.write_file("tracked x.txt", b"local\n");
        runner
            .run(
                &args(["--literal-pathspecs", "add", "--", "tracked x.txt"]),
                None,
                CancelToken::new(),
            )
            .await
            .expect("stage");

        let err = stashing_local_changes(
            &runner,
            "auto",
            true,
            CancelToken::new(),
            |scoped| async move {
                run_merge_allow_conflicts(&scoped, "refs/heads/feature", CancelToken::new()).await
            },
        )
        .await
        .expect_err("reapply conflict should fail");

        match err {
            StashError::ReapplyFailed { stash, underlying } => {
                assert_eq!(stash, "auto");

                match *underlying {
                    StashError::Execution(GitExecutionError::Git(git_err)) => {
                        assert!(
                            String::from_utf8_lossy(&git_err.result.stderr)
                                .contains("Try without --index")
                        );
                    }

                    other => panic!("expected underlying GitError, got {other:?}"),
                }
            }

            other => panic!("expected ReapplyFailed, got {other:?}"),
        }

        let head = runner
            .run(&args(["rev-parse", "HEAD"]), None, CancelToken::new())
            .await
            .expect("HEAD");
        assert_eq!(String::from_utf8_lossy(&head).trim(), feature);

        let messages: Vec<Option<String>> = list(&runner, CancelToken::new())
            .await
            .expect("list")
            .iter()
            .map(StashEntry::message)
            .collect();
        assert_eq!(messages, vec![Some("auto".to_owned())]);
        assert!(
            load_status(&runner, false, CancelToken::new())
                .await
                .expect("status")
                .entries
                .is_empty()
        );

        // 直接调用 `reapply_auto_stash` 查找不存在的哈希时返回 `StashChanged`。
        assert_eq!(
            reapply_auto_stash(&runner, &"0".repeat(40), "missing", CancelToken::new()).await,
            Err(StashError::StashChanged)
        );
    });
}
