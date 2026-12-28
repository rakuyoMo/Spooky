//! 进行中操作进度、冲突状态解析、三方恢复与变基 / 摘取 / 反转序列推进测试。

use std::collections::HashMap;

use crate::git::test_support::TempGitRepo;
use crate::git::{GitExecutionError, GitExecutionOptions, GitRunner};
use crate::runtime::CancelToken;

use super::conflicts::{
    ConflictVersion, conflict_contents, continue_sequence, finish, parse_cat_file_batch, resolve,
    restore_conflicts, stopped_on_conflicts,
};
use super::operations::{load_status, stage};
use super::progress::{
    OPERATION_STATE_FILES, OperationProgress, OperationStepKind, RepositoryOperationState, context,
    parse_resolve_undo, prepared_message, state_files,
};
use super::{
    ConflictStages, FileChange, StatusEntry, StatusEntryKind, StatusParseError, WorkingCopyError,
    WorkingCopyServiceError, parse_status,
};

/// 构造状态文件映射的测试辅助函数。
fn make_state_files(entries: &[(&str, &str)]) -> HashMap<String, Option<Vec<u8>>> {
    let mut map = HashMap::new();

    for (key, value) in entries {
        map.insert((*key).to_owned(), Some(value.as_bytes().to_vec()));
    }

    map
}

/// 将若干条 porcelain v2 记录按 `-z` 规则拼成以 NUL 结尾的原始字节。
fn porcelain_records(records: &[&str]) -> Vec<u8> {
    let mut bytes = Vec::new();

    for record in records {
        bytes.extend_from_slice(record.as_bytes());
        bytes.push(0);
    }

    bytes
}

/// 在临时仓库内写入或删除给定文件并创建一条提交，可选指定作者。
async fn commit_files(
    repo: &TempGitRepo,
    runner: &GitRunner,
    files: &[(&str, Option<&[u8]>)],
    message: &str,
    author: Option<&str>,
    cancel: &CancelToken,
) {
    for (path, content) in files {
        match content {
            Some(bytes) => repo.write_file(path, bytes),

            None => {
                std::fs::remove_file(repo.path().join(path)).expect("删除测试文件失败");
            }
        }
    }

    runner
        .run(&["add".to_owned(), "-A".to_owned()], None, cancel.clone())
        .await
        .expect("暂存提交改动失败");

    let mut args = vec![
        "commit".to_owned(),
        "-q".to_owned(),
        "-m".to_owned(),
        message.to_owned(),
    ];

    if let Some(name) = author {
        args.push(format!("--author={name} <author@example.invalid>"));
    }

    runner
        .run(&args, None, cancel.clone())
        .await
        .expect("创建测试提交失败");
}

/// 解析引用对应的完整提交哈希。
async fn commit_id(runner: &GitRunner, reference: &str, cancel: &CancelToken) -> String {
    let out = runner
        .run(
            &[
                "rev-parse".to_owned(),
                "--verify".to_owned(),
                format!("{reference}^{{commit}}"),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("rev-parse 失败");

    String::from_utf8_lossy(&out).trim().to_owned()
}

/// 读取指定提交的完整提交信息，末尾保留单个 LF。
async fn full_message(runner: &GitRunner, revision: &str, cancel: &CancelToken) -> String {
    let out = runner
        .run(
            &[
                "log".to_owned(),
                "-1".to_owned(),
                "--format=%B".to_owned(),
                revision.to_owned(),
                "--".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取提交信息失败");

    let text = String::from_utf8_lossy(&out);
    format!("{}\n", text.trim_end_matches(['\r', '\n']))
}

/// 读取当前 HEAD 对应的进行中操作进度。
async fn current_progress(runner: &GitRunner, cancel: &CancelToken) -> OperationProgress {
    let head = load_status(runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .branch
        .oid;
    let ctx = context(runner, head.as_deref(), cancel.clone())
        .await
        .expect("读取上下文失败");

    ctx.progress.expect("应存在进行中的操作进度")
}

/// 从基础提交分叉出 `main`（ours）与 `side`（theirs）两侧提交，返回 `side` 提交哈希并停在 `main`。
async fn diverge_branches(
    repo: &TempGitRepo,
    runner: &GitRunner,
    base: &[(&str, Option<&[u8]>)],
    ours: &[(&str, Option<&[u8]>)],
    theirs: &[(&str, Option<&[u8]>)],
    cancel: &CancelToken,
) -> String {
    commit_files(repo, runner, base, "base", None, cancel).await;

    runner
        .run(
            &[
                "checkout".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "side".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("创建 side 分支失败");
    commit_files(repo, runner, theirs, "theirs", None, cancel).await;
    let side_oid = commit_id(runner, "HEAD", cancel).await;

    runner
        .run(
            &["checkout".to_owned(), "-q".to_owned(), "main".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("切回 main 分支失败");
    commit_files(repo, runner, ours, "ours", None, cancel).await;

    side_oid
}

/// 执行交互式变基并通过临时 todo 文件注入精确指令清单（兼容 Unix 与 Git for Windows 的 POSIX shell）。
async fn rebase_interactively(
    repo: &TempGitRepo,
    runner: &GitRunner,
    todo: &str,
    onto: &str,
    cancel: &CancelToken,
) {
    let todo_path = repo
        .path()
        .parent()
        .expect("应有父目录")
        .join("spooky-rebase-todo");
    std::fs::write(&todo_path, todo).expect("写入交互式 todo 失败");

    let posix_path = todo_path
        .to_string_lossy()
        .replace('\\', "/")
        .replace('\'', "'\"'\"'");
    let editor_cfg = format!("sequence.editor=cp '{posix_path}'");

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    runner
        .execute(
            &[
                "-c".to_owned(),
                editor_cfg,
                "rebase".to_owned(),
                "-i".to_owned(),
                onto.to_owned(),
            ],
            None,
            &options,
            None,
            cancel.clone(),
        )
        .await
        .expect("执行 rebase -i 失败");

    let _ = std::fs::remove_file(&todo_path);
}

/// 验证 `parse_status` 冲突记录（SHA-1 与 SHA-256、7 种 XY、工作区存在性、模式与哈希格式拒收）。
#[test]
fn parse_status_conflict_records_sha1_sha256_and_malformed() {
    let sha256 = "ab".repeat(32);
    let zero_sha1 = "0".repeat(40);
    let oid_a = "1111111111111111111111111111111111111111";
    let oid_b = "2222222222222222222222222222222222222222";
    let oid_c = "3333333333333333333333333333333333333333";
    let oid_d = "4444444444444444444444444444444444444444";

    let raw = porcelain_records(&[
        &format!(
            "u UU N... 100644 100644 100644 100644 {oid_a} {oid_b} {oid_c} 冲突 'x' [*]? 文件.txt"
        ),
        &format!(
            "u DU N... 100644 000000 100644 000000 {oid_a} {zero_sha1} {oid_c} deleted-by-us.txt"
        ),
        &format!(
            "u AA N... 000000 100644 100755 100644 {zero_sha1} {sha256} {oid_d} both-added.sh"
        ),
    ]);

    let status = parse_status(&raw).expect("合法冲突状态应解析成功");
    assert_eq!(status.entries.len(), 3);
    assert_eq!(status.entries[0].path, "冲突 'x' [*]? 文件.txt");
    assert_eq!(
        status.entries[0].conflict,
        Some(ConflictStages {
            base: Some(oid_a.to_owned()),
            ours: Some(oid_b.to_owned()),
            theirs: Some(oid_c.to_owned()),
            exists_in_worktree: true,
            base_mode: Some("100644".to_owned()),
            ours_mode: Some("100644".to_owned()),
            theirs_mode: Some("100644".to_owned()),
        })
    );

    // 我方删除文件时无我方哈希与模式，工作区也不存在。
    assert_eq!(
        status.entries[1].conflict,
        Some(ConflictStages {
            base: Some(oid_a.to_owned()),
            ours: None,
            theirs: Some(oid_c.to_owned()),
            exists_in_worktree: false,
            base_mode: Some("100644".to_owned()),
            ours_mode: None,
            theirs_mode: Some("100644".to_owned()),
        })
    );

    // 两侧新增：无共同祖先，SHA-256 哈希与各自文件模式保留。
    let both_added = status.entries[2].conflict.as_ref().expect("应存在冲突阶段");
    assert_eq!(both_added.base, None);
    assert_eq!(both_added.base_mode, None);
    assert_eq!(both_added.ours.as_deref(), Some(sha256.as_str()));
    assert_eq!(both_added.theirs_mode.as_deref(), Some("100755"));

    // 7 种未合并 XY 各自映射为对应的 `staged` / `unstaged` 组合。
    let kinds = [
        ("UU", FileChange::Unmerged, FileChange::Unmerged),
        ("AA", FileChange::Added, FileChange::Added),
        ("DD", FileChange::Deleted, FileChange::Deleted),
        ("AU", FileChange::Added, FileChange::Unmerged),
        ("UA", FileChange::Unmerged, FileChange::Added),
        ("DU", FileChange::Deleted, FileChange::Unmerged),
        ("UD", FileChange::Unmerged, FileChange::Deleted),
    ];

    for (xy, expected_staged, expected_unstaged) in kinds {
        let rec =
            format!("u {xy} N... 100644 100644 100644 100644 {oid_a} {oid_b} {oid_c} file.txt");
        let parsed = parse_status(&porcelain_records(&[&rec])).expect("XY 冲突记录应解析成功");
        assert_eq!(parsed.entries[0].kind, StatusEntryKind::Conflicted);
        assert_eq!(parsed.entries[0].staged, Some(expected_staged));
        assert_eq!(parsed.entries[0].unstaged, Some(expected_unstaged));
    }

    // 非法模式或非法哈希必须拒收。
    let malformed = [
        format!("u UU N... 10064x 100644 100644 100644 {oid_a} {oid_b} {oid_c} file.txt"),
        format!("u UU N... 100644 100644 100644 1006440 {oid_a} {oid_b} {oid_c} file.txt"),
        format!("u UU N... 100644 100644 100644 100644 {oid_a} zzzz {oid_c} file.txt"),
        format!(
            "u UU N... 100644 100644 100644 100644 {oid_a} {} {oid_c} file.txt",
            "B".repeat(40)
        ),
    ];

    for bad in malformed {
        assert_eq!(
            parse_status(&porcelain_records(&[&bad])),
            Err(StatusParseError::new(bad))
        );
    }
}

/// 验证 `parse_cat_file_batch` 能二进制安全解析多个对象、伪头部文本与 `missing` 标记，并拒绝畸形输出。
#[test]
fn parse_cat_file_batch_handles_binary_pseudo_header_missing_and_malformed() {
    let oid_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let oid_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let oid_c = "cccccccccccccccccccccccccccccccccccccccc";
    let oid_d = "dddddddddddddddddddddddddddddddddddddddd";

    let binary = [0u8, 1, 10, 255];
    let pseudo_header = format!("line\n{oid_a} blob 3\n");

    let mut raw = Vec::new();
    raw.extend_from_slice(format!("{oid_a} blob {}\n", binary.len()).as_bytes());
    raw.extend_from_slice(&binary);
    raw.push(b'\n');
    raw.extend_from_slice(format!("{oid_b} missing\n").as_bytes());
    raw.extend_from_slice(format!("{oid_c} blob {}\n", pseudo_header.len()).as_bytes());
    raw.extend_from_slice(pseudo_header.as_bytes());
    raw.push(b'\n');
    raw.extend_from_slice(format!("{oid_d} blob 0\n\n").as_bytes());

    let parsed = parse_cat_file_batch(&raw).expect("合法批量输出应解析成功");
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed.get(oid_a).map(Vec::as_slice), Some(&binary[..]));
    assert_eq!(
        parsed.get(oid_c).map(Vec::as_slice),
        Some(pseudo_header.as_bytes())
    );
    assert_eq!(parsed.get(oid_d).map(Vec::as_slice), Some(&b""[..]));
    assert!(
        parse_cat_file_batch(b"")
            .expect("空输出应返回空映射")
            .is_empty()
    );

    let bad_inputs: Vec<Vec<u8>> = vec![
        b"not-a-header".to_vec(),
        b"zzzz blob 1\na\n".to_vec(),
        format!("{oid_a} blob\nabc\n").into_bytes(),
        format!("{oid_a} blob -1\n\n").into_bytes(),
        format!("{oid_a} blob 10\nabc\n").into_bytes(),
        format!("{oid_a} blob 3\nabcX").into_bytes(),
        format!("{oid_a} blob 3").into_bytes(),
    ];

    for bad in &bad_inputs {
        assert_eq!(
            parse_cat_file_batch(bad),
            Err(WorkingCopyServiceError::MalformedOutput(
                "cat-file".to_owned()
            ))
        );
    }
}

/// 验证 `parse_resolve_undo` 对保序去重、空格与 Tab 路径及畸形输入的处理。
#[test]
fn parse_resolve_undo_handles_valid_and_malformed_outputs() {
    assert_eq!(parse_resolve_undo(b"").unwrap(), Vec::<String>::new());

    let valid = "100644 aaaa 1\t已解决 [1].txt\x00100644 bbbb 2\t已解决 [1].txt\x00100644 cccc 3\tother\tname\0".as_bytes();
    assert_eq!(
        parse_resolve_undo(valid).unwrap(),
        vec!["已解决 [1].txt".to_owned(), "other\tname".to_owned()]
    );

    let malformed: &[&[u8]] = &[
        b"100644 aaaa 1\tno-nul",
        b"100644 aaaa 1 no-tab\0",
        b"100644 aaaa 4\tbad-stage.txt\0",
        b"100644 aaaa 0\tzero-stage.txt\0",
        b"100644 aaaa\tmissing-stage.txt\0",
        b"100644 aaaa 1\t\0",
    ];

    for raw in malformed {
        assert_eq!(
            parse_resolve_undo(raw),
            Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files".to_owned()
            ))
        );
    }
}

/// 验证 `OperationProgress::from_files` 与 `prepared_message` 对所有操作态、停顿类型与消息优先级的规则。
#[test]
fn operation_progress_and_prepared_message_rules() {
    let oid_a = "1111111111111111111111111111111111111111";
    let oid_b = "2222222222222222222222222222222222222222";
    let oid_c = "3333333333333333333333333333333333333333";

    assert!(OperationProgress::from_files(&HashMap::new(), Some(oid_a)).is_none());

    // 残留 `MERGE_MSG` 不应识别为进行中的合并。
    let leftover_merge_msg = make_state_files(&[("MERGE_MSG", "leftover\n")]);
    assert!(OperationProgress::from_files(&leftover_merge_msg, Some(oid_a)).is_none());

    // merge 后端变基支持新旧两种 `done` 标题写法。
    for subject in ["# feature two", "feature two"] {
        let files = make_state_files(&[
            ("rebase-merge/head-name", "refs/heads/feature\n"),
            ("rebase-merge/onto", &format!("{oid_a}\n")),
            ("rebase-merge/orig-head", &format!("{oid_b}\n")),
            ("rebase-merge/msgnum", "2\n"),
            ("rebase-merge/end", "3\n"),
            (
                "rebase-merge/done",
                &format!("pick {oid_c} # feature one\npick {oid_b} {subject}\n"),
            ),
            ("rebase-merge/stopped-sha", &format!("{oid_b}\n")),
        ]);

        let progress = OperationProgress::from_files(&files, Some(oid_a)).unwrap();
        assert_eq!(progress.state, RepositoryOperationState::Rebase);
        assert_eq!(progress.ours.as_deref(), Some(oid_a));
        assert_eq!(progress.theirs.as_deref(), Some(oid_b));
        assert_eq!(progress.branch.as_deref(), Some("refs/heads/feature"));
        assert_eq!(progress.step, Some(2));
        assert_eq!(progress.step_count, Some(3));
        assert_eq!(progress.step_kind, Some(OperationStepKind::Applying));
        assert_eq!(progress.step_subject.as_deref(), Some("feature two"));
        assert!(!progress.is_pending_interactive);
    }

    // `edit` 停顿 vs `edit` 冲突（无 `amend`）vs `squash`/`fixup` 停顿 vs `exec` 指令。
    let edit_files = make_state_files(&[
        ("rebase-merge/head-name", "refs/heads/feature\n"),
        ("rebase-merge/onto", oid_a),
        ("rebase-merge/orig-head", oid_b),
        (
            "rebase-merge/done",
            &format!("edit {oid_b} # target subject\n"),
        ),
        ("rebase-merge/amend", oid_b),
        ("rebase-merge/stopped-sha", oid_b),
        ("REBASE_HEAD", oid_b),
        ("rebase-merge/message", "edited msg\n# conflict list\n"),
    ]);

    let edit_progress = OperationProgress::from_files(&edit_files, Some(oid_a)).unwrap();
    assert_eq!(edit_progress.step_kind, Some(OperationStepKind::Editing));
    assert_eq!(edit_progress.edited_commit.as_deref(), Some(oid_b));
    assert!(edit_progress.stops_for_edit());
    assert_eq!(edit_progress.theirs_commit(), Some(oid_b));
    assert_eq!(
        prepared_message(&edit_files).as_deref(),
        Some("edited msg\n# conflict list\n")
    );

    let edit_conflict = make_state_files(&[
        ("rebase-merge/head-name", "refs/heads/feature"),
        ("rebase-merge/done", &format!("edit {oid_b} # change\n")),
        ("rebase-merge/stopped-sha", oid_b),
    ]);
    let edit_conflict_progress = OperationProgress::from_files(&edit_conflict, None).unwrap();
    assert_eq!(
        edit_conflict_progress.step_kind,
        Some(OperationStepKind::Applying)
    );
    assert!(!edit_conflict_progress.stops_for_edit());

    let fixup_step = make_state_files(&[
        ("rebase-merge/head-name", "refs/heads/feature"),
        ("rebase-merge/done", &format!("fixup {oid_b} fixup msg\n")),
        ("rebase-merge/amend", oid_a),
        ("rebase-merge/stopped-sha", oid_b),
        ("rebase-merge/message-fixup", "combined fixup\n"),
        ("rebase-merge/message", "fallback\n"),
    ]);
    let fixup_progress = OperationProgress::from_files(&fixup_step, None).unwrap();
    assert!(!fixup_progress.stops_for_edit());
    assert_eq!(fixup_progress.step_kind, Some(OperationStepKind::Applying));
    assert_eq!(
        prepared_message(&fixup_step).as_deref(),
        Some("combined fixup\n")
    );

    let squash_step = make_state_files(&[
        ("rebase-merge/head-name", "detached HEAD\n"),
        ("rebase-merge/onto", oid_a),
        ("rebase-merge/orig-head", oid_b),
        ("rebase-merge/done", &format!("squash {oid_b} squashed\n")),
        ("rebase-merge/amend", oid_a),
        ("rebase-merge/stopped-sha", oid_b),
        ("rebase-merge/message-squash", "combined squash\n"),
        ("rebase-merge/message", "fallback msg\n"),
    ]);
    let squash_progress = OperationProgress::from_files(&squash_step, None).unwrap();
    assert_eq!(squash_progress.branch, None);
    assert_eq!(squash_progress.edited_commit, None);
    assert_eq!(
        prepared_message(&squash_step).as_deref(),
        Some("combined squash\n")
    );

    let exec_step = make_state_files(&[
        ("rebase-merge/head-name", "refs/heads/feature"),
        (
            "rebase-merge/done",
            &format!("edit {oid_a} change\nexec make test\n"),
        ),
    ]);
    let exec_progress = OperationProgress::from_files(&exec_step, None).unwrap();
    assert_eq!(exec_progress.step_subject, None);
    assert_eq!(exec_progress.step_kind, Some(OperationStepKind::Applying));

    // `is_pending_interactive` 在尚未开始处理提交时为 `true`。
    let pending_files = make_state_files(&[
        ("rebase-merge/head-name", "refs/heads/main"),
        ("rebase-merge/onto", oid_a),
        ("rebase-merge/orig-head", oid_b),
    ]);
    assert!(
        OperationProgress::from_files(&pending_files, Some(oid_a))
            .unwrap()
            .is_pending_interactive
    );

    // `rebase-apply` 分离 HEAD 与 `final-commit` 首行标题。
    let apply_files = make_state_files(&[
        ("rebase-apply/head-name", "detached HEAD\n"),
        ("rebase-apply/onto", oid_a),
        ("rebase-apply/orig-head", oid_b),
        ("rebase-apply/next", "1\n"),
        ("rebase-apply/last", "3\n"),
        ("rebase-apply/final-commit", "apply title\n\nbody line\n"),
    ]);
    let apply_progress = OperationProgress::from_files(&apply_files, Some(oid_a)).unwrap();
    assert!(apply_progress.is_apply_backend);
    assert_eq!(apply_progress.branch, None);
    assert_eq!(apply_progress.step, Some(1));
    assert_eq!(apply_progress.step_count, Some(3));
    assert_eq!(apply_progress.step_subject.as_deref(), Some("apply title"));
    assert_eq!(
        prepared_message(&apply_files).as_deref(),
        Some("apply title\n\nbody line\n")
    );

    // 摘取序列、单步反转、章鱼合并与压缩合并优先级。
    let cherry_seq = make_state_files(&[
        (
            "sequencer/todo",
            &format!("pick {oid_a} first commit\npick {oid_b} second\n"),
        ),
        ("sequencer/head", oid_c),
        ("CHERRY_PICK_HEAD", oid_a),
    ]);
    let cp_progress = OperationProgress::from_files(&cherry_seq, Some(oid_c)).unwrap();
    assert_eq!(cp_progress.state, RepositoryOperationState::CherryPick);
    assert!(cp_progress.is_sequence);
    assert_eq!(cp_progress.step, Some(1));
    assert_eq!(cp_progress.step_count, Some(2));
    assert_eq!(cp_progress.step_subject.as_deref(), Some("first commit"));

    let single_revert = make_state_files(&[("REVERT_HEAD", oid_c)]);
    let rev_progress = OperationProgress::from_files(&single_revert, Some(oid_a)).unwrap();
    assert_eq!(rev_progress.state, RepositoryOperationState::Revert);
    assert!(!rev_progress.is_sequence);
    assert_eq!(rev_progress.step, None);
    assert_eq!(rev_progress.step_kind, Some(OperationStepKind::Reverting));

    let octopus_merge = make_state_files(&[
        ("MERGE_HEAD", &format!("{oid_b}\n{oid_c}\n")),
        ("MERGE_MSG", "Merge branch 'x'\n"),
    ]);
    let merge_progress = OperationProgress::from_files(&octopus_merge, Some(oid_a)).unwrap();
    assert_eq!(merge_progress.state, RepositoryOperationState::Merge);
    assert_eq!(merge_progress.theirs.as_deref(), Some(oid_b));
    assert_eq!(
        prepared_message(&octopus_merge).as_deref(),
        Some("Merge branch 'x'\n")
    );

    let squash_merge = make_state_files(&[
        ("MERGE_HEAD", "\n"),
        ("SQUASH_MSG", "Squashed commit\n"),
        ("MERGE_MSG", "ignored\n"),
    ]);
    let sm_progress = OperationProgress::from_files(&squash_merge, Some(oid_a)).unwrap();
    assert_eq!(sm_progress.state, RepositoryOperationState::Squash);
    assert_eq!(sm_progress.theirs, None);
    assert_eq!(
        prepared_message(&squash_merge).as_deref(),
        Some("Squashed commit\n")
    );
}

/// 在真实临时仓库中验证合并冲突读取、恢复各版本、`resolve-undo` 复原、解决、二进制与删改冲突及中止。
#[tokio::test]
async fn real_repo_merge_conflicts_restore_resolve_and_abort() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    let path = "冲突 '文件' [1].txt";
    let side_oid = diverge_branches(
        &repo,
        &runner,
        &[
            (path, Some(b"base\n")),
            ("deleted.txt", Some(b"base\n")),
            ("binary.bin", Some(b"\0base")),
        ],
        &[
            (path, Some(b"ours\n")),
            ("deleted.txt", Some(b"ours\n")),
            ("binary.bin", Some(b"\0ours")),
            ("added.txt", Some(b"ours\n")),
        ],
        &[
            (path, Some(b"theirs\n")),
            ("deleted.txt", None),
            ("binary.bin", Some(b"\0theirs")),
            ("added.txt", Some(b"theirs\n")),
        ],
        &cancel,
    )
    .await;

    let merge_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let merge_res = runner
        .execute(
            &[
                "merge".to_owned(),
                "--no-edit".to_owned(),
                "side".to_owned(),
            ],
            None,
            &merge_options,
            None,
            cancel.clone(),
        )
        .await
        .expect("执行合并失败");
    assert_eq!(merge_res.exit_code(), Some(1));
    assert!(
        stopped_on_conflicts(&runner, "MERGE_HEAD", cancel.clone())
            .await
            .expect("stopped_on_conflicts 失败")
    );

    let status = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败");
    let by_path: HashMap<String, StatusEntry> = status
        .entries
        .iter()
        .cloned()
        .map(|entry| (entry.path.clone(), entry))
        .collect();

    let entry = by_path.get(path).expect("应存在文本冲突条目");
    let deleted = by_path.get("deleted.txt").expect("应存在 deleted.txt");
    let binary = by_path.get("binary.bin").expect("应存在 binary.bin");
    let added = by_path.get("added.txt").expect("应存在 added.txt");

    assert_eq!(deleted.staged, Some(FileChange::Unmerged));
    assert_eq!(deleted.unstaged, Some(FileChange::Deleted));
    assert_eq!(added.staged, Some(FileChange::Added));
    assert_eq!(added.unstaged, Some(FileChange::Added));

    // 非冲突条目调用 `conflict_contents` 报 `UnsupportedFile`。
    let non_conflict = StatusEntry {
        kind: StatusEntryKind::Tracked,
        path: "other.txt".to_owned(),
        original_path: None,
        staged: None,
        unstaged: None,
        conflict: None,
    };
    assert_eq!(
        conflict_contents(&runner, &non_conflict, cancel.clone()).await,
        Err(WorkingCopyServiceError::WorkingCopy(
            WorkingCopyError::UnsupportedFile
        ))
    );

    // 验证文本、二进制、删改与双侧新增冲突的三方内容与上下文。
    let contents = conflict_contents(&runner, entry, cancel.clone())
        .await
        .expect("读取文本冲突内容失败");
    assert_eq!(contents.base.as_deref(), Some(&b"base\n"[..]));
    assert_eq!(contents.ours.as_deref(), Some(&b"ours\n"[..]));
    assert_eq!(contents.theirs.as_deref(), Some(&b"theirs\n"[..]));
    assert!(
        String::from_utf8_lossy(contents.worktree.as_ref().expect("应有工作区内容"))
            .contains("<<<<<<<")
    );
    assert!(contents.worktree_modified_epoch_secs.is_some());

    let ctx = context(&runner, status.branch.oid.as_deref(), cancel.clone())
        .await
        .expect("读取合并上下文失败");
    let progress = ctx.progress.expect("应存在合并进度");
    assert_eq!(progress.state, RepositoryOperationState::Merge);
    assert_eq!(progress.ours, status.branch.oid);
    assert_eq!(progress.theirs.as_deref(), Some(side_oid.as_str()));
    assert_eq!(progress.theirs_commit(), Some(side_oid.as_str()));
    assert!(progress.resolved_paths.is_empty());
    assert!(ctx.prepared_message.starts_with("Merge branch 'side'"));
    assert!(ctx.prepared_message.contains("# Conflicts:"));

    let del_contents = conflict_contents(&runner, deleted, cancel.clone())
        .await
        .expect("读取 deleted.txt 冲突内容失败");
    assert_eq!(del_contents.theirs, None);
    assert_eq!(del_contents.ours.as_deref(), Some(&b"ours\n"[..]));

    let bin_contents = conflict_contents(&runner, binary, cancel.clone())
        .await
        .expect("读取 binary.bin 冲突内容失败");
    assert_eq!(bin_contents.theirs.as_deref(), Some(&b"\0theirs"[..]));

    let add_contents = conflict_contents(&runner, added, cancel.clone())
        .await
        .expect("读取 added.txt 冲突内容失败");
    assert_eq!(add_contents.base, None);

    // 缺失版本拒绝恢复：`bothAdded` 请求 `Base`，`deletedByThem` 请求 `Theirs`。
    assert_eq!(
        restore_conflicts(
            &runner,
            std::slice::from_ref(added),
            ConflictVersion::Base,
            cancel.clone(),
        )
        .await,
        Err(WorkingCopyServiceError::ConflictVersionUnavailable)
    );
    assert_eq!(
        restore_conflicts(
            &runner,
            std::slice::from_ref(deleted),
            ConflictVersion::Theirs,
            cancel.clone(),
        )
        .await,
        Err(WorkingCopyServiceError::ConflictVersionUnavailable)
    );

    // 恢复成 `.ours`、`.theirs`、`.base` 与 `.unmerged`。
    restore_conflicts(
        &runner,
        std::slice::from_ref(entry),
        ConflictVersion::Ours,
        cancel.clone(),
    )
    .await
    .expect("恢复 Ours 应成功");
    assert_eq!(
        std::fs::read(repo.path().join(path)).expect("读取工作区失败"),
        b"ours\n"
    );

    restore_conflicts(
        &runner,
        std::slice::from_ref(entry),
        ConflictVersion::Base,
        cancel.clone(),
    )
    .await
    .expect("恢复 Base 应成功");
    assert_eq!(
        std::fs::read(repo.path().join(path)).expect("读取工作区失败"),
        b"base\n"
    );

    // 手动 `stage` 解决后，仍可通过 `resolve-undo` 经 `.unmerged` 重新生成冲突标记。
    stage(&runner, std::slice::from_ref(entry), true, cancel.clone())
        .await
        .expect("标记解决应成功");
    assert!(
        load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries
            .iter()
            .all(|item| item.path != path || item.kind != StatusEntryKind::Conflicted)
    );

    restore_conflicts(
        &runner,
        std::slice::from_ref(entry),
        ConflictVersion::Unmerged,
        cancel.clone(),
    )
    .await
    .expect("via resolve-undo 复原冲突应成功");
    assert!(
        String::from_utf8_lossy(&std::fs::read(repo.path().join(path)).expect("读取工作区失败"))
            .contains(">>>>>>>")
    );

    // 采用对方解决文本、二进制与对方删除冲突，验证 `resolved_paths` 与磁盘删除。
    resolve(
        &runner,
        &[entry.clone(), deleted.clone(), binary.clone()],
        true,
        cancel.clone(),
    )
    .await
    .expect("resolve 应成功");
    assert!(!repo.path().join("deleted.txt").exists());
    assert_eq!(
        std::fs::read(repo.path().join("binary.bin")).expect("读取 binary.bin 失败"),
        b"\0theirs"
    );

    let after_resolve = context(&runner, status.branch.oid.as_deref(), cancel.clone())
        .await
        .expect("读取上下文失败")
        .progress
        .expect("应存在进度");
    assert!(after_resolve.resolved_paths.contains(&path.to_owned()));

    // 无效 finish action 报错 `InvalidSelection`，合法 `abort` 清空冲突状态。
    assert_eq!(
        finish(
            &runner,
            RepositoryOperationState::Merge,
            "invalid",
            cancel.clone(),
        )
        .await,
        Err(WorkingCopyServiceError::WorkingCopy(
            WorkingCopyError::InvalidSelection
        ))
    );
    finish(
        &runner,
        RepositoryOperationState::Merge,
        "abort",
        cancel.clone(),
    )
    .await
    .expect("abort 合并应成功");
    assert!(
        !stopped_on_conflicts(&runner, "MERGE_HEAD", cancel.clone())
            .await
            .expect("检查失败")
    );

    // 压缩合并冲突时 `theirs_commit` 为 `None`，`abort` 使用 `reset --merge`。
    let squash_res = runner
        .execute(
            &["merge".to_owned(), "--squash".to_owned(), "side".to_owned()],
            None,
            &merge_options,
            None,
            cancel.clone(),
        )
        .await
        .expect("squash 合并执行失败");
    assert_eq!(squash_res.exit_code(), Some(1));
    assert_eq!(
        current_progress(&runner, &cancel).await.theirs_commit(),
        None
    );
    finish(
        &runner,
        RepositoryOperationState::Squash,
        "abort",
        cancel.clone(),
    )
    .await
    .expect("abort squash 应成功");

    // 储藏应用冲突时不识别为进行中仓库操作。
    repo.write_file("added.txt", b"stashed\n");
    runner
        .run(&["stash".to_owned(), "-q".to_owned()], None, cancel.clone())
        .await
        .expect("stash 失败");
    commit_files(
        &repo,
        &runner,
        &[("added.txt", Some(b"changed\n"))],
        "changed",
        None,
        &cancel,
    )
    .await;
    runner
        .execute(
            &["stash".to_owned(), "apply".to_owned(), "-q".to_owned()],
            None,
            &merge_options,
            None,
            cancel.clone(),
        )
        .await
        .expect("stash apply 失败");

    let head_oid = commit_id(&runner, "HEAD", &cancel).await;
    assert_eq!(
        context(&runner, Some(&head_oid), cancel)
            .await
            .expect("读取上下文失败")
            .progress,
        None
    );
}

/// 在真实临时仓库中验证变基（merge 与 `--apply` 后端）在 `commit.cleanup=strip` 下保留注释行与原作者 / 日期。
#[tokio::test]
async fn real_repo_rebase_continue_preserves_comments_author_and_date() {
    for use_apply in [false, true] {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let cancel = CancelToken::new();

        runner
            .run(
                &[
                    "config".to_owned(),
                    "--local".to_owned(),
                    "commit.cleanup".to_owned(),
                    "strip".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("设置 commit.cleanup=strip 失败");

        commit_files(
            &repo,
            &runner,
            &[("x", Some(b"base\n"))],
            "base",
            None,
            &cancel,
        )
        .await;
        runner
            .run(
                &[
                    "checkout".to_owned(),
                    "-q".to_owned(),
                    "-b".to_owned(),
                    "feature".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("创建 feature 分支失败");

        repo.write_file("x", b"feature\n");
        runner
            .run(
                &[
                    "commit".to_owned(),
                    "-q".to_owned(),
                    "-am".to_owned(),
                    "conflicting".to_owned(),
                    "--author=Original Author <author@example.invalid>".to_owned(),
                    "--date=@1600000000 +0530".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("提交冲突原提交失败");
        commit_files(
            &repo,
            &runner,
            &[("y", Some(b"after\n"))],
            "after",
            None,
            &cancel,
        )
        .await;

        let original_author = runner
            .run(
                &[
                    "log".to_owned(),
                    "-1".to_owned(),
                    "--format=%an|%ae|%ad".to_owned(),
                    "--date=raw".to_owned(),
                    "feature~1".to_owned(),
                    "--".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取原作者失败");

        runner
            .run(
                &["checkout".to_owned(), "-q".to_owned(), "main".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("切回 main 失败");
        commit_files(
            &repo,
            &runner,
            &[("x", Some(b"main\n"))],
            "main",
            None,
            &cancel,
        )
        .await;
        runner
            .run(
                &["checkout".to_owned(), "-q".to_owned(), "feature".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("切回 feature 失败");

        let mut rebase_args = vec!["rebase".to_owned()];

        if use_apply {
            rebase_args.push("--apply".to_owned());
        }

        rebase_args.push("main".to_owned());

        let opts = GitExecutionOptions {
            accepted_exit_codes: vec![0, 1],
            ..GitExecutionOptions::default()
        };
        runner
            .execute(&rebase_args, None, &opts, None, cancel.clone())
            .await
            .expect("启动变基失败");

        let head = commit_id(&runner, "HEAD", &cancel).await;
        let prepared = context(&runner, Some(&head), cancel.clone())
            .await
            .expect("读取上下文失败")
            .prepared_message;
        assert!(prepared.starts_with("conflicting"));

        let conflicts = load_status(&runner, false, cancel.clone())
            .await
            .expect("读取冲突状态失败")
            .entries;
        resolve(&runner, &conflicts, true, cancel.clone())
            .await
            .expect("解决冲突失败");

        let subject = "标题 “弯引号” 'single' \"double\" 🎉";
        let body = "第一行\n# 保留的注释\n\n第三段";
        continue_sequence(
            &runner,
            RepositoryOperationState::Rebase,
            subject,
            body,
            false,
            None,
            None,
            None,
            cancel.clone(),
        )
        .await
        .expect("继续变基应成功");

        assert_eq!(
            context(&runner, None, cancel.clone())
                .await
                .expect("读取上下文失败")
                .operation,
            None
        );
        assert_eq!(
            full_message(&runner, "HEAD~1", &cancel).await,
            format!("{subject}\n\n{body}\n")
        );
        assert_eq!(
            runner
                .run(
                    &[
                        "log".to_owned(),
                        "-1".to_owned(),
                        "--format=%an|%ae|%ad".to_owned(),
                        "--date=raw".to_owned(),
                        "HEAD~1".to_owned(),
                        "--".to_owned(),
                    ],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("读取变基后作者失败"),
            original_author
        );
        assert_eq!(full_message(&runner, "HEAD", &cancel).await, "after\n");
    }
}

/// 验证变基 / 摘取序列中 `continue_sequence` 与 `finish("skip")` 停在下一步冲突上时正常推进、
/// 停在空提交上仍抛 `GitError`、`allow_empty = true` 保留空提交及摘取最后一步 1 / 1 结束序列。
#[tokio::test]
async fn real_repo_sequences_next_conflict_empty_step_and_last_cherry_pick() {
    // 1. 3 步序列：第 1 步 `continue_sequence` 停在第 2 步冲突，第 2 步 `skip` 停在第 3 步冲突。
    for kind in ["cherry-pick", "rebase", "rebase-apply"] {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let cancel = CancelToken::new();

        commit_files(
            &repo,
            &runner,
            &[
                ("x", Some(b"base\n")),
                ("y", Some(b"base\n")),
                ("z", Some(b"base\n")),
            ],
            "base",
            None,
            &cancel,
        )
        .await;
        runner
            .run(
                &[
                    "checkout".to_owned(),
                    "-q".to_owned(),
                    "-b".to_owned(),
                    "side".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("创建 side 分支失败");
        commit_files(
            &repo,
            &runner,
            &[("x", Some(b"side\n"))],
            "one",
            None,
            &cancel,
        )
        .await;
        commit_files(
            &repo,
            &runner,
            &[("y", Some(b"side\n"))],
            "two",
            None,
            &cancel,
        )
        .await;
        commit_files(
            &repo,
            &runner,
            &[("z", Some(b"side\n"))],
            "three",
            None,
            &cancel,
        )
        .await;

        runner
            .run(
                &["checkout".to_owned(), "-q".to_owned(), "main".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("切回 main 失败");
        commit_files(
            &repo,
            &runner,
            &[
                ("x", Some(b"main\n")),
                ("y", Some(b"main\n")),
                ("z", Some(b"main\n")),
            ],
            "main",
            None,
            &cancel,
        )
        .await;

        let opts = GitExecutionOptions {
            accepted_exit_codes: vec![0, 1],
            ..GitExecutionOptions::default()
        };

        let operation = if kind == "cherry-pick" {
            runner
                .execute(
                    &[
                        "cherry-pick".to_owned(),
                        "side~2".to_owned(),
                        "side~1".to_owned(),
                        "side".to_owned(),
                    ],
                    None,
                    &opts,
                    None,
                    cancel.clone(),
                )
                .await
                .expect("cherry-pick 失败");
            RepositoryOperationState::CherryPick
        } else {
            runner
                .run(
                    &["checkout".to_owned(), "-q".to_owned(), "side".to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("切到 side 失败");
            let mut args = vec!["rebase".to_owned()];

            if kind == "rebase-apply" {
                args.push("--apply".to_owned());
            }

            args.push("main".to_owned());
            runner
                .execute(&args, None, &opts, None, cancel.clone())
                .await
                .expect("rebase 失败");
            RepositoryOperationState::Rebase
        };

        assert_eq!(
            current_progress(&runner, &cancel)
                .await
                .step_subject
                .as_deref(),
            Some("one")
        );

        let step1_conflicts = load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries;
        resolve(&runner, &step1_conflicts, true, cancel.clone())
            .await
            .expect("解决第 1 步冲突失败");

        continue_sequence(
            &runner,
            operation,
            "one",
            "",
            false,
            None,
            None,
            None,
            cancel.clone(),
        )
        .await
        .expect("继续后停在第 2 步冲突应正常返回");

        assert_eq!(
            current_progress(&runner, &cancel)
                .await
                .step_subject
                .as_deref(),
            Some("two")
        );
        let step2_paths: Vec<String> = load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries
            .into_iter()
            .filter(|e| e.kind == StatusEntryKind::Conflicted)
            .map(|e| e.path)
            .collect();
        assert_eq!(step2_paths, vec!["y"]);

        finish(&runner, operation, "skip", cancel.clone())
            .await
            .expect("skip 后停在第 3 步冲突应正常返回");
        assert_eq!(
            current_progress(&runner, &cancel)
                .await
                .step_subject
                .as_deref(),
            Some("three")
        );
        let step3_paths: Vec<String> = load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries
            .into_iter()
            .filter(|e| e.kind == StatusEntryKind::Conflicted)
            .map(|e| e.path)
            .collect();
        assert_eq!(step3_paths, vec!["z"]);
    }

    // 2. 下一步变成空提交时 Git 返回退出码 1 且无未合并文件：必须照原样抛出 `GitExecutionError::Git`。
    let empty_repo = TempGitRepo::new();
    let empty_runner = empty_repo.runner();
    let cancel = CancelToken::new();

    commit_files(
        &empty_repo,
        &empty_runner,
        &[("x", Some(b"base\n")), ("y", Some(b"base\n"))],
        "base",
        None,
        &cancel,
    )
    .await;
    empty_runner
        .run(
            &[
                "checkout".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "side".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("创建 side 失败");
    commit_files(
        &empty_repo,
        &empty_runner,
        &[("x", Some(b"side\n"))],
        "one",
        None,
        &cancel,
    )
    .await;
    commit_files(
        &empty_repo,
        &empty_runner,
        &[("y", Some(b"same\n"))],
        "two",
        None,
        &cancel,
    )
    .await;
    empty_runner
        .run(
            &["checkout".to_owned(), "-q".to_owned(), "main".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("切回 main 失败");
    commit_files(
        &empty_repo,
        &empty_runner,
        &[("x", Some(b"main\n")), ("y", Some(b"same\n"))],
        "main",
        None,
        &cancel,
    )
    .await;

    let opts = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };
    empty_runner
        .execute(
            &[
                "cherry-pick".to_owned(),
                "side~1".to_owned(),
                "side".to_owned(),
            ],
            None,
            &opts,
            None,
            cancel.clone(),
        )
        .await
        .expect("cherry-pick 失败");

    let step_conflicts = load_status(&empty_runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries;
    resolve(&empty_runner, &step_conflicts, true, cancel.clone())
        .await
        .expect("解决冲突失败");

    let err = continue_sequence(
        &empty_runner,
        RepositoryOperationState::CherryPick,
        "one",
        "",
        false,
        None,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect_err("停在空提交上应抛 Git 错误");

    assert!(matches!(
        err,
        WorkingCopyServiceError::Execution(GitExecutionError::Git(git_err))
            if git_err.exit_code() == Some(1)
    ));
    assert_eq!(
        current_progress(&empty_runner, &cancel)
            .await
            .step_subject
            .as_deref(),
        Some("two")
    );

    // 3. `allow_empty = true` 保留空提交并沿用原作者，以及摘取序列最后一步 1/1 直接结束序列。
    let last_repo = TempGitRepo::new();
    let last_runner = last_repo.runner();

    commit_files(
        &last_repo,
        &last_runner,
        &[("x", Some(b"base\n"))],
        "base",
        None,
        &cancel,
    )
    .await;
    last_runner
        .run(
            &[
                "checkout".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "picked".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("创建 picked 失败");
    commit_files(
        &last_repo,
        &last_runner,
        &[("y", Some(b"first\n"))],
        "first",
        Some("Original Author"),
        &cancel,
    )
    .await;
    commit_files(
        &last_repo,
        &last_runner,
        &[("x", Some(b"picked\n"))],
        "conflicting",
        Some("Original Author"),
        &cancel,
    )
    .await;
    last_runner
        .run(
            &["checkout".to_owned(), "-q".to_owned(), "main".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("切回 main 失败");
    commit_files(
        &last_repo,
        &last_runner,
        &[("x", Some(b"main\n"))],
        "main",
        None,
        &cancel,
    )
    .await;

    last_runner
        .execute(
            &[
                "cherry-pick".to_owned(),
                "picked~1".to_owned(),
                "picked".to_owned(),
            ],
            None,
            &opts,
            None,
            cancel.clone(),
        )
        .await
        .expect("cherry-pick 失败");

    let last_prog = current_progress(&last_runner, &cancel).await;
    assert!(last_prog.is_sequence);
    assert_eq!(last_prog.step, Some(1));
    assert_eq!(last_prog.step_count, Some(1));
    assert_eq!(last_prog.step_subject.as_deref(), Some("conflicting"));

    // 采用我方使最后一步成为空提交，用 `allow_empty = true` 保留并完成序列。
    let last_conflicts = load_status(&last_runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries;
    resolve(&last_runner, &last_conflicts, false, cancel.clone())
        .await
        .expect("采用我方失败");
    continue_sequence(
        &last_runner,
        RepositoryOperationState::CherryPick,
        "edited empty",
        "",
        true,
        None,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("allow_empty=true 提交最后一步应成功");

    assert_eq!(
        context(&last_runner, None, cancel.clone())
            .await
            .expect("读取上下文失败")
            .operation,
        None
    );

    let log = String::from_utf8_lossy(
        &last_runner
            .run(
                &[
                    "log".to_owned(),
                    "-3".to_owned(),
                    "--format=%an|%s".to_owned(),
                ],
                None,
                cancel,
            )
            .await
            .expect("读取日志失败"),
    )
    .into_owned();
    assert_eq!(
        log.replace("\r\n", "\n"),
        "Original Author|edited empty\nOriginal Author|first\nSpooky Tester|main\n"
    );
}

/// 在真实临时仓库中验证 3 步反转序列、单步摘取 / 反转中止及交互式变基（`break`、`edit`、`fixup`/`squash`）。
#[tokio::test]
async fn real_repo_revert_sequence_single_aborts_and_interactive_rebase_stops() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    // 1. 验证 3 步反转序列：第 2 步冲突时剩余 2 步（1 / 2），解决并 `continue` 后完成整个序列。
    commit_files(
        &repo,
        &runner,
        &[("x", Some(b"base\n"))],
        "base",
        None,
        &cancel,
    )
    .await;
    commit_files(&repo, &runner, &[("a", Some(b"a\n"))], "one", None, &cancel).await;
    commit_files(
        &repo,
        &runner,
        &[("x", Some(b"two\n"))],
        "two",
        None,
        &cancel,
    )
    .await;
    commit_files(
        &repo,
        &runner,
        &[("c", Some(b"c\n"))],
        "three",
        None,
        &cancel,
    )
    .await;
    commit_files(
        &repo,
        &runner,
        &[("x", Some(b"again\n"))],
        "again",
        None,
        &cancel,
    )
    .await;

    let opts = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };
    runner
        .execute(
            &[
                "revert".to_owned(),
                "--no-edit".to_owned(),
                "HEAD~3".to_owned(),
                "HEAD~2".to_owned(),
                "HEAD~1".to_owned(),
            ],
            None,
            &opts,
            None,
            cancel.clone(),
        )
        .await
        .expect("启动反转序列失败");

    let rev_seq = current_progress(&runner, &cancel).await;
    assert_eq!(rev_seq.state, RepositoryOperationState::Revert);
    assert!(rev_seq.is_sequence);
    assert_eq!(rev_seq.step, Some(1));
    assert_eq!(rev_seq.step_count, Some(2));
    assert_eq!(rev_seq.step_kind, Some(OperationStepKind::Reverting));
    assert_eq!(rev_seq.step_subject.as_deref(), Some("two"));

    let rev_conflicts = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取反转冲突失败")
        .entries;
    resolve(&runner, &rev_conflicts, true, cancel.clone())
        .await
        .expect("解决反转冲突失败");
    finish(
        &runner,
        RepositoryOperationState::Revert,
        "continue",
        cancel.clone(),
    )
    .await
    .expect("继续反转序列应成功");
    assert_eq!(
        context(&runner, None, cancel.clone())
            .await
            .expect("读取上下文失败")
            .operation,
        None
    );

    // 2. 验证单个摘取与单个反转（均非序列）在冲突后中止回到原 HEAD 并清空冲突残留。
    let single_repo = TempGitRepo::new();
    let single_runner = single_repo.runner();

    commit_files(
        &single_repo,
        &single_runner,
        &[("x", Some(b"base\n"))],
        "base",
        None,
        &cancel,
    )
    .await;
    single_runner
        .run(
            &[
                "checkout".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "side".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("创建 side 分支失败");
    commit_files(
        &single_repo,
        &single_runner,
        &[("x", Some(b"side\n"))],
        "side",
        None,
        &cancel,
    )
    .await;
    single_runner
        .run(
            &["checkout".to_owned(), "-q".to_owned(), "main".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("切回 main 失败");
    commit_files(
        &single_repo,
        &single_runner,
        &[("x", Some(b"change\n"))],
        "change",
        None,
        &cancel,
    )
    .await;
    commit_files(
        &single_repo,
        &single_runner,
        &[("x", Some(b"main\n"))],
        "main",
        None,
        &cancel,
    )
    .await;

    let side_oid = commit_id(&single_runner, "side", &cancel).await;
    let change_oid = commit_id(&single_runner, "HEAD~1", &cancel).await;
    let head_before = commit_id(&single_runner, "HEAD", &cancel).await;

    single_runner
        .execute(
            &["cherry-pick".to_owned(), "side".to_owned()],
            None,
            &opts,
            None,
            cancel.clone(),
        )
        .await
        .expect("启动单步摘取失败");
    let single_pick = current_progress(&single_runner, &cancel).await;
    assert_eq!(single_pick.state, RepositoryOperationState::CherryPick);
    assert!(!single_pick.is_sequence);
    assert_eq!(single_pick.step, None);
    assert_eq!(single_pick.theirs_commit(), Some(side_oid.as_str()));
    finish(
        &single_runner,
        RepositoryOperationState::CherryPick,
        "abort",
        cancel.clone(),
    )
    .await
    .expect("中止单步摘取应成功");

    single_runner
        .execute(
            &[
                "revert".to_owned(),
                "--no-edit".to_owned(),
                "HEAD~1".to_owned(),
            ],
            None,
            &opts,
            None,
            cancel.clone(),
        )
        .await
        .expect("启动单步反转失败");
    let single_rev = current_progress(&single_runner, &cancel).await;
    assert_eq!(single_rev.state, RepositoryOperationState::Revert);
    assert!(!single_rev.is_sequence);
    assert_eq!(single_rev.step, None);
    assert_eq!(single_rev.theirs_commit(), Some(change_oid.as_str()));
    assert_eq!(single_rev.step_kind, Some(OperationStepKind::Reverting));
    finish(
        &single_runner,
        RepositoryOperationState::Revert,
        "abort",
        cancel.clone(),
    )
    .await
    .expect("中止单步反转应成功");
    assert_eq!(
        commit_id(&single_runner, "HEAD", &cancel).await,
        head_before
    );
    assert!(
        load_status(&single_runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries
            .is_empty()
    );

    // 3. 验证交互式变基：`break`、`edit`（含 `edited_commit` 与 `edited_parent`）、`fixup`/`squash` 与 `squash` 合成。
    let it_repo = TempGitRepo::new();
    let it_runner = it_repo.runner();

    commit_files(
        &it_repo,
        &it_runner,
        &[("x", Some(b"base\n"))],
        "base",
        None,
        &cancel,
    )
    .await;
    commit_files(
        &it_repo,
        &it_runner,
        &[("x", Some(b"one\n"))],
        "one",
        None,
        &cancel,
    )
    .await;
    commit_files(
        &it_repo,
        &it_runner,
        &[("x", Some(b"two\n"))],
        "two",
        None,
        &cancel,
    )
    .await;
    commit_files(
        &it_repo,
        &it_runner,
        &[("x", Some(b"three\n"))],
        "three",
        None,
        &cancel,
    )
    .await;

    let base_oid = commit_id(&it_runner, "HEAD~3", &cancel).await;
    let one_oid = commit_id(&it_runner, "HEAD~2", &cancel).await;
    let three_oid = commit_id(&it_runner, "HEAD", &cancel).await;

    // 停在第一条 `break`：`is_pending_interactive == true`。
    rebase_interactively(
        &it_repo,
        &it_runner,
        &format!("break\npick {one_oid} one\n"),
        "HEAD~3",
        &cancel,
    )
    .await;
    let pending = current_progress(&it_runner, &cancel).await;
    assert_eq!(pending.state, RepositoryOperationState::Rebase);
    assert!(pending.is_pending_interactive);
    assert!(!pending.stops_for_edit());
    finish(
        &it_runner,
        RepositoryOperationState::Rebase,
        "abort",
        cancel.clone(),
    )
    .await
    .expect("中止 break 变基失败");

    // 停在 `edit` 指令：`edited_commit == one_oid` 且 `edited_parent == base_oid`。
    rebase_interactively(
        &it_repo,
        &it_runner,
        &format!("edit {one_oid} one\n"),
        "HEAD~3",
        &cancel,
    )
    .await;
    let editing = current_progress(&it_runner, &cancel).await;
    assert!(editing.stops_for_edit());
    assert_eq!(editing.edited_commit.as_deref(), Some(one_oid.as_str()));
    assert_eq!(editing.edited_parent.as_deref(), Some(base_oid.as_str()));
    assert_eq!(editing.step_kind, Some(OperationStepKind::Editing));
    assert_eq!(editing.step_subject.as_deref(), Some("one"));
    assert!(!editing.is_pending_interactive);
    finish(
        &it_runner,
        RepositoryOperationState::Rebase,
        "abort",
        cancel.clone(),
    )
    .await
    .expect("中止 edit 变基失败");

    // 根提交停在 `edit` 时 `edited_parent` 为 `None`。
    let root_edit_files = make_state_files(&[
        ("rebase-merge/head-name", "refs/heads/main\n"),
        ("rebase-merge/onto", &base_oid),
        ("rebase-merge/orig-head", &one_oid),
        ("rebase-merge/done", &format!("edit {base_oid} base\n")),
        ("rebase-merge/amend", &base_oid),
    ]);
    let root_edit = OperationProgress::read(
        &root_edit_files,
        Some(&base_oid),
        &it_runner,
        cancel.clone(),
    )
    .await
    .expect("读取根提交进度失败")
    .expect("应存在根提交进度");
    assert_eq!(root_edit.edited_parent, None);

    // `fixup` 与 `squash` 冲突停顿均不为 `edit`，且 `squash` 预填携带两段提交信息。
    for cmd in ["fixup", "squash"] {
        rebase_interactively(
            &it_repo,
            &it_runner,
            &format!("pick {one_oid} one\n{cmd} {three_oid} three\n"),
            "HEAD~3",
            &cancel,
        )
        .await;

        let stopped = current_progress(&it_runner, &cancel).await;
        assert!(!stopped.stops_for_edit());
        assert_eq!(stopped.edited_parent, None);
        assert_eq!(stopped.step_kind, Some(OperationStepKind::Applying));
        assert!(!stopped.is_pending_interactive);
        assert!(
            load_status(&it_runner, false, cancel.clone())
                .await
                .expect("读取状态失败")
                .entries
                .iter()
                .any(|e| e.kind == StatusEntryKind::Conflicted)
        );

        if cmd == "fixup" {
            finish(
                &it_runner,
                RepositoryOperationState::Rebase,
                "abort",
                cancel.clone(),
            )
            .await
            .expect("中止 fixup 变基失败");
        }
    }

    let head_now = commit_id(&it_runner, "HEAD", &cancel).await;
    let prepared = context(&it_runner, Some(&head_now), cancel.clone())
        .await
        .expect("读取 squash 上下文失败")
        .prepared_message;
    assert!(prepared.contains("one") && prepared.contains("three"));

    let squash_conflicts = load_status(&it_runner, false, cancel.clone())
        .await
        .expect("读取 squash 冲突失败")
        .entries;
    resolve(&it_runner, &squash_conflicts, true, cancel.clone())
        .await
        .expect("解决 squash 冲突失败");

    // 写入与当前索引不匹配的基准时，`continue_sequence` 必须在写事务内返回 `StaleSnapshot` 且不推进序列。
    let stale_err = continue_sequence(
        &it_runner,
        RepositoryOperationState::Rebase,
        "过期基准不应提交",
        "",
        false,
        None,
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
        None,
        cancel.clone(),
    )
    .await
    .expect_err("过期索引基准应阻止继续序列");

    assert!(matches!(
        stale_err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
    ));

    // 写入与当前进行中操作 `theirs` 不匹配的基准时，`continue_sequence` 同样必须在写事务内返回 `StaleSnapshot`。
    let stale_theirs_err = continue_sequence(
        &it_runner,
        RepositoryOperationState::Rebase,
        "过期对方提交不应提交",
        "",
        false,
        None,
        None,
        Some("1111111111111111111111111111111111111111"),
        cancel.clone(),
    )
    .await
    .expect_err("过期 theirs 基准应阻止继续序列");

    assert!(matches!(
        stale_theirs_err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
    ));
    assert_eq!(
        context(&it_runner, None, cancel.clone())
            .await
            .expect("读取上下文失败")
            .operation,
        Some(RepositoryOperationState::Rebase)
    );

    continue_sequence(
        &it_runner,
        RepositoryOperationState::Rebase,
        "合成的提交",
        "",
        false,
        None,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("继续 squash 变基应成功");

    assert_eq!(
        context(&it_runner, None, cancel.clone())
            .await
            .expect("读取上下文失败")
            .operation,
        None
    );
    assert_eq!(
        full_message(&it_runner, "HEAD", &cancel).await,
        "合成的提交\n"
    );
    assert_eq!(full_message(&it_runner, "HEAD~1", &cancel).await, "base\n");

    // 校验 `state_files` 对空输入与完整清单的批量读取行为。
    assert!(
        state_files(&it_runner, &[], cancel.clone())
            .await
            .expect("空 state_files 应成功")
            .is_empty()
    );
    assert_eq!(
        state_files(&it_runner, &OPERATION_STATE_FILES, cancel)
            .await
            .expect("读取完整状态文件清单应成功")
            .len(),
        OPERATION_STATE_FILES.len()
    );
}
