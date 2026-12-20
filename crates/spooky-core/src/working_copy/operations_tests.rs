//! 工作区状态读取、Diff 快照采样、块级与按行补丁写回及暂存 / 丢弃 / 恢复单元测试。

use std::sync::Arc;

use unicode_normalization::UnicodeNormalization;

use crate::git::test_support::TempGitRepo;
use crate::git::{GitErrorKind, GitExecutionError, GitLocation, GitRunner, GitRuntime};
use crate::runtime::CancelToken;

use super::operations::{
    apply, diff, discard, index_files, is_current, load_status, patch, restore, snapshot, stage,
    stage_all, worktree_hash,
};
use super::types::{ApplyPatchRequest, DiffOptions, DiffSide, DiffSnapshotResult, FileRemoval};
use super::{
    FileChange, MatchLineInput, PatchHunkInput, StatusEntry, StatusEntryKind, WorkingCopyError,
    WorkingCopyServiceError,
};

/// 根据 Diff 快照和目标块序号构造 `ApplyPatchRequest`，供各工作区测试复用。
pub(super) fn build_apply_request(
    entry: &StatusEntry,
    side: DiffSide,
    options: DiffOptions,
    snap: &DiffSnapshotResult,
    hunk_index: usize,
    selected_lines: Vec<i64>,
    discard_change: bool,
) -> ApplyPatchRequest {
    let parsed = snap.parsed_diff.as_ref().expect("应存在解析后的 Diff");
    let patch_bytes = snap.patch_bytes.as_ref().expect("应存在补丁原始字节");
    let first_file = parsed.files.first();
    let target_hunk = first_file.and_then(|file| file.hunks.get(hunk_index));

    let hunk_input = first_file.zip(target_hunk).map(|(file, hunk)| {
        let raw_start = hunk.raw_start as usize;
        let raw_end = raw_start + hunk.raw_len as usize;

        PatchHunkInput {
            old_start: hunk.old_start,
            new_start: hunk.new_start,
            raw_content: patch_bytes[raw_start..raw_end].to_vec(),
            is_combined: false,
            is_single_hunk: file.hunks.len() == 1,
            added_mode: file.added_mode.clone(),
            deleted_mode: file.deleted_mode.clone(),
        }
    });

    let shown_lines = target_hunk
        .map(|hunk| {
            hunk.lines
                .iter()
                .map(|line| {
                    let start = line.content_start as usize;
                    let end = start + line.content_len as usize;

                    MatchLineInput {
                        id: line.id,
                        prefix: line.prefix,
                        content: patch_bytes[start..end].to_vec(),
                        old_number: line.old_number,
                        new_number: line.new_number,
                        is_combined: line.combined.is_some(),
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    ApplyPatchRequest {
        entry: entry.clone(),
        side,
        options,
        fingerprint: snap.fingerprint.to_vec(),
        file_count: parsed.files.len(),
        has_valid_target: target_hunk.is_some(),
        hunk_input,
        shown_lines,
        selected_lines,
        discard: discard_change,
    }
}

/// 在当前工作区状态中查找条目（优先按原始字节匹配，兼容 macOS `core.precomposeunicode` 的 NFC 规范化输出）。
pub(super) async fn find_entry(
    runner: &GitRunner,
    path: &str,
    cancel: &CancelToken,
) -> StatusEntry {
    let entries = load_status(runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries;

    if let Some(exact) = entries
        .iter()
        .find(|entry| entry.path.as_bytes() == path.as_bytes())
    {
        return exact.clone();
    }

    let expected_nfc: String = path.nfc().collect();

    entries
        .into_iter()
        .find(|entry| entry.path.nfc().collect::<String>() == expected_nfc)
        .unwrap_or_else(|| panic!("应存在路径 {path}"))
}

/// 验证 `GitRunner::null_device_path` 本机与远端约定。
#[test]
fn runner_null_device_path_respects_location() {
    let runtime = Arc::new(GitRuntime::new());
    let local = GitRunner::new_local("/tmp/repo", Arc::clone(&runtime));
    assert_eq!(
        local.null_device_path(),
        crate::process::platform::null_device_path()
    );

    let remote_location = GitLocation::Remote {
        host: "demo".to_owned(),
        path: "/srv/repo".to_owned(),
    };
    assert!(!local.is_remote());

    // 通过 `GitLocation::Remote` 构造远端位置，验证空设备固定为 `"/dev/null"`。
    let wrapper = crate::ssh::WrapperBundle {
        filename: "spooky-test-wrapper".to_owned(),
        source: Vec::new(),
    };
    let remote_pool = Arc::new(crate::ssh::SshRuntime::new(wrapper));
    let remote_runner = GitRunner::new_remote(
        remote_location,
        remote_pool.connection("demo", "/srv/repo", crate::ssh::SshConfig::default()),
        Arc::new(GitRuntime::new()),
    );
    assert_eq!(remote_runner.null_device_path(), "/dev/null");
}

/// 验证跨平台字面特殊路径暂存、取消暂存重命名、丢弃回到 HEAD、恢复到指定提交及未跟踪目录折叠丢弃规则。
#[tokio::test]
async fn special_paths_stage_unstage_discard_and_restore() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    for name in ["a[1]", "a1", "old"] {
        repo.write_file(name, b"base\n");
    }

    repo.write_file("文件 [1].txt", b"one\n");
    repo.write_file("文件 其它.txt", b"keep\n");

    stage_all(&runner, true, cancel.clone())
        .await
        .expect("初始暂存应成功");
    repo.commit_all("base");

    let revision = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .branch
        .oid
        .expect("应存在 HEAD 提交");

    // 只暂存带方括号的文件 `a[1]`，名字相近的 `a1` 留在工作区。
    repo.write_file("a[1]", b"changed\n");
    repo.write_file("a1", b"changed\n");

    let entry_bracket = find_entry(&runner, "a[1]", &cancel).await;
    stage(&runner, &[entry_bracket], true, cancel.clone())
        .await
        .expect("字面暂存应成功");

    let show_a1 = runner
        .run(&["show".to_owned(), ":a1".to_owned()], None, cancel.clone())
        .await
        .expect("读取索引 a1 失败");
    assert_eq!(show_a1, b"base\n");

    // 取消暂存重命名不影响已暂存的 `a[1]`。
    runner
        .run(
            &["mv".to_owned(), "old".to_owned(), "new".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("git mv 应成功");

    let renamed = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries
        .into_iter()
        .find(|entry| entry.staged == Some(FileChange::Renamed))
        .expect("应存在重命名条目");

    stage(&runner, &[renamed], false, cancel.clone())
        .await
        .expect("取消暂存重命名应成功");

    let cached_names = runner
        .run(
            &[
                "diff".to_owned(),
                "--cached".to_owned(),
                "--name-only".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取暂存文件名失败");
    assert_eq!(cached_names, b"a[1]\n");

    // 全部暂存后统一丢弃回到 HEAD，重命名随之撤销。
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("全量暂存应成功");
    let all = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries;
    discard(&runner, &all, FileRemoval::Permanent, cancel.clone())
        .await
        .expect("丢弃应成功");

    assert!(
        load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries
            .is_empty()
    );
    assert!(repo.path().join("old").exists());
    assert!(!repo.path().join("new").exists());

    // 新提交改写目标并加入新文件，之后把两者恢复到第一版，相似路径保持工作区修改。
    repo.write_file("文件 [1].txt", b"two\n");
    repo.write_file("added.txt", b"new\n");
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("第二次提交前暂存应成功");
    repo.commit_all("two");

    repo.write_file("文件 [1].txt", b"three\n");
    repo.write_file("文件 其它.txt", b"changed\n");

    restore(
        &runner,
        &["文件 [1].txt".to_owned(), "added.txt".to_owned()],
        &revision,
        cancel.clone(),
    )
    .await
    .expect("restore 应成功");

    assert_eq!(
        std::fs::read(repo.path().join("文件 [1].txt")).expect("读取目标失败"),
        b"one\n"
    );
    let show_target = runner
        .run(
            &["show".to_owned(), ":文件 [1].txt".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取索引目标失败");
    assert_eq!(show_target, b"one\n");
    assert!(!repo.path().join("added.txt").exists());
    assert_eq!(
        std::fs::read(repo.path().join("文件 其它.txt")).expect("读取相似路径失败"),
        b"changed\n"
    );

    // 未跟踪的整个目录：里面有了已跟踪的文件时不再按目录误删。
    repo.write_file("新目录 [x]/a.txt", b"a\n");
    repo.write_file("新目录 [x]/b.txt", b"b\n");
    runner
        .run(
            &[
                "--literal-pathspecs".to_owned(),
                "add".to_owned(),
                "--".to_owned(),
                "新目录 [x]/a.txt".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存目录内文件应成功");

    let dir_entry = StatusEntry {
        kind: StatusEntryKind::Untracked,
        path: "新目录 [x]/".to_owned(),
        original_path: None,
        staged: None,
        unstaged: None,
        conflict: None,
    };

    discard(
        &runner,
        std::slice::from_ref(&dir_entry),
        FileRemoval::Permanent,
        cancel.clone(),
    )
    .await
    .expect("含已跟踪文件时调用 discard 不应报错");
    assert!(repo.path().join("新目录 [x]/b.txt").exists());

    // 把目录内文件移出索引后，仍被 Git 折叠成一项的目录整个永久删除。
    runner
        .run(
            &[
                "--literal-pathspecs".to_owned(),
                "rm".to_owned(),
                "-q".to_owned(),
                "--cached".to_owned(),
                "--".to_owned(),
                "新目录 [x]/a.txt".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("移出索引应成功");

    discard(&runner, &[dir_entry], FileRemoval::Permanent, cancel)
        .await
        .expect("折叠未跟踪目录丢弃应成功");
    assert!(!repo.path().join("新目录 [x]").exists());
}

/// 在 Unix 上验证含 `*`、`?`、`"`、`\t`、`\n`、`-option` 与 `:(glob)` 魔法前缀的字面路径补丁与恢复。
#[cfg(unix)]
#[tokio::test]
async fn unix_special_paths_and_literal_diff_patches() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    // 验证含 `*` 的路径在 `restore` 时只匹配字面目标，不影响同名模式下的其它文件。
    repo.write_file("文件 *.txt", b"one\n");
    repo.write_file("文件 其它.txt", b"keep\n");
    repo.commit_all("base");
    let rev1 = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .branch
        .oid
        .expect("应存在 HEAD 提交");

    repo.write_file("文件 *.txt", b"two\n");
    repo.write_file("文件 其它.txt", b"changed\n");
    restore(&runner, &["文件 *.txt".to_owned()], &rev1, cancel.clone())
        .await
        .expect("字面 restore 应成功");
    assert_eq!(
        std::fs::read(repo.path().join("文件 *.txt")).expect("读取文件失败"),
        b"one\n"
    );
    assert_eq!(
        std::fs::read(repo.path().join("文件 其它.txt")).expect("读取文件失败"),
        b"changed\n"
    );

    // 验证以 `-` 开头与含 `:(glob)`、反斜杠、Tab、换行和 NFD 的路径在 no-index 与 tracked 补丁均按字面匹配。
    for special in [
        "-option [*]?",
        ":(glob)中文 back\\slash\ttab\nline cafe\u{301}",
    ] {
        repo.write_file(special, b"first\nsecond\n");
        let entry = find_entry(&runner, special, &cancel).await;
        let initial = diff(
            &runner,
            &entry,
            DiffSide::Unstaged,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("no-index Diff 应成功");
        assert_eq!(
            initial
                .parsed_diff
                .as_ref()
                .expect("应有解析结果")
                .files
                .len(),
            1
        );

        let initial_req = build_apply_request(
            &entry,
            DiffSide::Unstaged,
            DiffOptions::default(),
            &initial,
            0,
            Vec::new(),
            false,
        );
        apply(&runner, &initial_req, cancel.clone())
            .await
            .expect("no-index 暂存应成功");
        repo.commit_all("tracked special");

        repo.write_file(special, b"changed\nsecond\n");
        let changed = find_entry(&runner, special, &cancel).await;
        let snap = diff(
            &runner,
            &changed,
            DiffSide::Unstaged,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("tracked Diff 应成功");
        assert_eq!(
            snap.parsed_diff.as_ref().expect("应有解析结果").files.len(),
            1
        );

        let req = build_apply_request(
            &changed,
            DiffSide::Unstaged,
            DiffOptions::default(),
            &snap,
            0,
            Vec::new(),
            false,
        );
        apply(&runner, &req, cancel.clone())
            .await
            .expect("tracked 暂存应成功");

        let indexed = runner
            .run(
                &["show".to_owned(), format!(":{}", changed.path)],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取索引内容失败");
        assert_eq!(indexed, b"changed\nsecond\n");
    }

    // 验证含引号、`*`、`?`、`\t`、`\n` 的新增文件按非连续行暂存与取消暂存。
    let tricky = "你好 ' \" [*]?\t\n.txt";
    repo.write_file(tricky, b"one\ntwo\nthree");
    let tricky_entry = find_entry(&runner, tricky, &cancel).await;
    let tricky_snap = diff(
        &runner,
        &tricky_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("tricky Diff 应成功");

    let line_req = build_apply_request(
        &tricky_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &tricky_snap,
        0,
        vec![0, 2],
        false,
    );
    apply(&runner, &line_req, cancel.clone())
        .await
        .expect("非连续行暂存应成功");

    let shown = runner
        .run(
            &["show".to_owned(), format!(":{tricky}")],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取索引失败");
    assert_eq!(shown, b"one\nthree");
    assert_eq!(
        std::fs::read(repo.path().join(tricky)).expect("读取工作区失败"),
        b"one\ntwo\nthree"
    );

    let staged_entry = find_entry(&runner, tricky, &cancel).await;
    let staged_snap = diff(
        &runner,
        &staged_entry,
        DiffSide::Staged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("staged Diff 应成功");
    let unstage_line_req = build_apply_request(
        &staged_entry,
        DiffSide::Staged,
        DiffOptions::default(),
        &staged_snap,
        0,
        vec![0],
        false,
    );
    apply(&runner, &unstage_line_req, cancel.clone())
        .await
        .expect("按行取消暂存应成功");
    let shown_after = runner
        .run(
            &["show".to_owned(), format!(":{tricky}")],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取索引失败");
    assert_eq!(shown_after, b"three");
}

/// 验证新增与删除文件的非连续行暂存、整块暂存 / 取消暂存不留空文件，以及末尾无换行删除文件按行暂存与丢弃。
#[tokio::test]
async fn added_and_deleted_files_line_and_whole_hunk_operations() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    repo.write_file("deleted", b"a\nb\nc");
    repo.write_file("whole", b"one\ntwo");
    runner
        .run(
            &["add".to_owned(), "--".to_owned(), "deleted".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存 deleted 失败");
    runner
        .run(
            &["commit".to_owned(), "-m".to_owned(), "base".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("提交 base 失败");

    // 1. 新文件按非连续行暂存，再按行取消，最后整体取消暂存回到未跟踪。
    let new_path = "你好 ' [1] café.txt";
    repo.write_file(new_path, b"one\ntwo\nthree");

    let new_entry = find_entry(&runner, new_path, &cancel).await;
    let new_snap = diff(
        &runner,
        &new_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("新文件 Diff 应成功");

    let stage_lines = build_apply_request(
        &new_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &new_snap,
        0,
        vec![0, 2],
        false,
    );
    apply(&runner, &stage_lines, cancel.clone())
        .await
        .expect("非连续行暂存应成功");

    let idx_bytes = runner
        .run(
            &["show".to_owned(), format!(":{}", new_entry.path)],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取索引失败");
    assert_eq!(idx_bytes, b"one\nthree");
    assert_eq!(
        std::fs::read(repo.path().join(new_path)).expect("读取工作区失败"),
        b"one\ntwo\nthree"
    );

    let staged_new_entry = find_entry(&runner, new_path, &cancel).await;
    let staged_new_snap = diff(
        &runner,
        &staged_new_entry,
        DiffSide::Staged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("已暂存 Diff 应成功");

    let unstage_first = build_apply_request(
        &staged_new_entry,
        DiffSide::Staged,
        DiffOptions::default(),
        &staged_new_snap,
        0,
        vec![0],
        false,
    );
    apply(&runner, &unstage_first, cancel.clone())
        .await
        .expect("按行取消暂存应成功");

    let idx_after = runner
        .run(
            &["show".to_owned(), format!(":{}", new_entry.path)],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取索引失败");
    assert_eq!(idx_after, b"three");

    stage_all(&runner, false, cancel.clone())
        .await
        .expect("整体取消暂存应成功");
    assert_eq!(
        find_entry(&runner, new_path, &cancel).await.kind,
        StatusEntryKind::Untracked
    );

    // 2. 整块暂存与取消暂存新文件不留空文件，提交后删除再整块暂存得到删除记录。
    let whole_entry = find_entry(&runner, "whole", &cancel).await;
    let whole_snap = diff(
        &runner,
        &whole_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("whole Diff 应成功");
    let stage_whole = build_apply_request(
        &whole_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &whole_snap,
        0,
        Vec::new(),
        false,
    );
    apply(&runner, &stage_whole, cancel.clone())
        .await
        .expect("整块暂存应成功");

    let added_entry = find_entry(&runner, "whole", &cancel).await;
    let added_snap = diff(
        &runner,
        &added_entry,
        DiffSide::Staged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("整块取消暂存 Diff 应成功");
    let unstage_whole = build_apply_request(
        &added_entry,
        DiffSide::Staged,
        DiffOptions::default(),
        &added_snap,
        0,
        Vec::new(),
        false,
    );
    apply(&runner, &unstage_whole, cancel.clone())
        .await
        .expect("整块取消暂存应成功");

    let ls_whole = runner
        .run(
            &[
                "ls-files".to_owned(),
                "-z".to_owned(),
                "--".to_owned(),
                "whole".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("ls-files 失败");
    assert!(ls_whole.is_empty());
    assert_eq!(
        std::fs::read(repo.path().join("whole")).expect("读取 whole 失败"),
        b"one\ntwo"
    );

    runner
        .run(
            &["add".to_owned(), "--".to_owned(), "whole".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存 whole 失败");
    repo.commit_all("whole");
    std::fs::remove_file(repo.path().join("whole")).expect("删除 whole 失败");

    let deleted_whole_entry = find_entry(&runner, "whole", &cancel).await;
    let deleted_whole_snap = diff(
        &runner,
        &deleted_whole_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("删除 whole Diff 应成功");
    let stage_delete = build_apply_request(
        &deleted_whole_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &deleted_whole_snap,
        0,
        Vec::new(),
        false,
    );
    apply(&runner, &stage_delete, cancel.clone())
        .await
        .expect("整块暂存删除应成功");
    assert_eq!(
        find_entry(&runner, "whole", &cancel).await.staged,
        Some(FileChange::Deleted)
    );
    assert!(
        runner
            .run(
                &[
                    "ls-files".to_owned(),
                    "-z".to_owned(),
                    "--".to_owned(),
                    "whole".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("ls-files 失败")
            .is_empty()
    );

    // 3. 末尾无换行的删除文件：按行暂存中间删除行 [1]，再按行丢弃 [1] 恢复工作区单行。
    std::fs::remove_file(repo.path().join("deleted")).expect("删除 deleted 失败");

    let del_entry = find_entry(&runner, "deleted", &cancel).await;
    let del_snap = diff(
        &runner,
        &del_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("deleted Diff 应成功");
    let stage_del_line = build_apply_request(
        &del_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &del_snap,
        0,
        vec![1],
        false,
    );
    apply(&runner, &stage_del_line, cancel.clone())
        .await
        .expect("按行暂存删除应成功");

    assert_eq!(
        runner
            .run(
                &["show".to_owned(), ":deleted".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取索引 deleted 失败"),
        b"a\nc"
    );
    assert!(!repo.path().join("deleted").exists());

    let del_entry2 = find_entry(&runner, "deleted", &cancel).await;
    let del_snap2 = diff(
        &runner,
        &del_entry2,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("二次 deleted Diff 应成功");
    let discard_del_line = build_apply_request(
        &del_entry2,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &del_snap2,
        0,
        vec![1],
        true,
    );
    apply(&runner, &discard_del_line, cancel)
        .await
        .expect("按行丢弃删除应成功");
    assert_eq!(
        std::fs::read(repo.path().join("deleted")).expect("读取恢复文件失败"),
        b"c"
    );
}

/// 验证新旧 4 种末尾 LF 组合 × stage / unstage / discard × 删除行 / 新增行 / 配对行，逐字节保留未选字节。
#[tokio::test]
async fn line_endings_preserve_unselected_bytes() {
    // 6 组用例覆盖全部 4 种 (old_lf, new_lf)、全部 3 种动作与全部 3 种选行类型。
    let cases = [
        ((false, true), ("stage", Some(b'-'))),
        ((true, false), ("stage", Some(b'+'))),
        ((false, false), ("unstage", None)),
        ((true, true), ("unstage", Some(b'-'))),
        ((true, false), ("discard", Some(b'+'))),
        ((false, true), ("discard", None)),
    ];

    for ((old_lf, new_lf), (action, prefix_filter)) in cases {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let cancel = CancelToken::new();

        let path = "末行 [1].txt";
        let old = format!("a\nold{}", if old_lf { "\n" } else { "" });
        let new = format!("a\nnew{}", if new_lf { "\n" } else { "" });

        repo.write_file(path, old.as_bytes());
        stage_all(&runner, true, cancel.clone())
            .await
            .expect("初始暂存应成功");
        repo.commit_all("base");
        repo.write_file(path, new.as_bytes());

        if action == "unstage" {
            stage_all(&runner, true, cancel.clone())
                .await
                .expect("unstage 预备暂存应成功");
        }

        let side = if action == "unstage" {
            DiffSide::Staged
        } else {
            DiffSide::Unstaged
        };

        let entry = find_entry(&runner, path, &cancel).await;
        let snap = diff(
            &runner,
            &entry,
            side,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("读取行尾 Diff 失败");

        let hunk = &snap.parsed_diff.as_ref().expect("应存在 Diff").files[0].hunks[0];
        let selected: Vec<i64> = hunk
            .lines
            .iter()
            .filter(|line| {
                line.prefix != b' ' && prefix_filter.is_none_or(|expected| line.prefix == expected)
            })
            .map(|line| line.id)
            .collect();

        assert_eq!(selected.len(), if prefix_filter.is_none() { 2 } else { 1 });

        let req = build_apply_request(
            &entry,
            side,
            DiffOptions::default(),
            &snap,
            0,
            selected,
            action == "discard",
        );
        apply(&runner, &req, cancel.clone())
            .await
            .expect("应用行尾补丁应成功");

        let result = match prefix_filter {
            None => {
                if action == "stage" {
                    new.clone()
                } else {
                    old.clone()
                }
            }

            Some(prefix) if (action == "stage") == (prefix == b'-') => "a\n".to_owned(),

            Some(_) => format!("{old}new{}", if new_lf { "\n" } else { "" }),
        };

        let expected_index = if action == "discard" { &old } else { &result };
        let expected_worktree = if action == "discard" { &result } else { &new };

        let actual_index = runner
            .run(
                &["show".to_owned(), format!(":{path}")],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取索引失败");
        assert_eq!(
            actual_index,
            expected_index.as_bytes(),
            "old_lf={old_lf}, new_lf={new_lf}, action={action}, prefix={prefix_filter:?}"
        );
        assert_eq!(
            std::fs::read(repo.path().join(path)).expect("读取工作区失败"),
            expected_worktree.as_bytes(),
            "old_lf={old_lf}, new_lf={new_lf}, action={action}, prefix={prefix_filter:?}"
        );
    }
}

/// 验证 CRLF 多块定位不带入前一块偏移量，以及外部改动后丢弃旧快照返回 `StaleSnapshot`。
#[tokio::test]
async fn crlf_later_hunk_offset_and_stale_snapshot_rejection() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    let original: String = (1..=30).map(|n| format!("line {n}\r\n")).collect();
    repo.write_file("file", original.as_bytes());
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存应成功");
    repo.commit_all("base");

    let edited = format!("extra\r\n{}", original.replace("line 25", "changed 25"));
    repo.write_file("file", edited.as_bytes());

    let entry = find_entry(&runner, "file", &cancel).await;
    let snap = diff(
        &runner,
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("CRLF Diff 应成功");
    assert_eq!(snap.parsed_diff.as_ref().unwrap().files[0].hunks.len(), 2);

    let second_hunk_req = build_apply_request(
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &snap,
        1,
        Vec::new(),
        false,
    );
    apply(&runner, &second_hunk_req, cancel.clone())
        .await
        .expect("暂存第二块应成功");

    let index = runner
        .run(
            &["show".to_owned(), ":file".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取索引失败");
    assert_eq!(index, original.replace("line 25", "changed 25").as_bytes());

    // 取样之后文件再次被修改，旧快照丢弃必须被拒绝且工作区不被覆盖。
    let current = find_entry(&runner, "file", &cancel).await;
    let stale_snap = diff(
        &runner,
        &current,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("读取旧快照失败");

    let externally_edited = format!("{edited}external\r\n");
    repo.write_file("file", externally_edited.as_bytes());

    let stale_req = build_apply_request(
        &current,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &stale_snap,
        0,
        Vec::new(),
        true,
    );
    let err = apply(&runner, &stale_req, cancel)
        .await
        .expect_err("过期快照丢弃应报错");
    assert_eq!(
        err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
    );
    assert_eq!(
        std::fs::read(repo.path().join("file")).expect("读取工作区失败"),
        externally_edited.as_bytes()
    );
}

/// 验证 NFD 路径上的非 UTF-8 原始字节按行暂存后逐字节保留。
#[tokio::test]
async fn nfd_path_non_utf8_raw_bytes_line_staging() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    let raw_bytes = [0xE9u8, 10, 0xF1, 10];
    repo.write_file("cafe\u{301}.txt", &raw_bytes);

    let entry = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries
        .into_iter()
        .find(|item| item.path.starts_with("caf"))
        .expect("应存在 cafe 条目");

    let snap = diff(
        &runner,
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("非 UTF-8 Diff 应成功");

    let req = build_apply_request(
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &snap,
        0,
        vec![1],
        false,
    );
    apply(&runner, &req, cancel.clone())
        .await
        .expect("按行暂存非 UTF-8 应成功");

    let staged = runner
        .run(
            &["show".to_owned(), format!(":{}", entry.path)],
            None,
            cancel,
        )
        .await
        .expect("读取索引内容失败");
    assert_eq!(staged, &[0xF1u8, 10]);
    assert_eq!(
        std::fs::read(repo.path().join(&entry.path)).expect("读取工作区失败"),
        raw_bytes
    );
}

/// 验证二进制、空文件、大 Diff 阈值抑制与展开、未跟踪目录误传与已取消令牌。
#[tokio::test]
async fn binary_empty_large_diff_and_unsupported_dir() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    repo.write_file("untracked/one.txt", b"hello\n");
    repo.write_file("binary.bin", &[0, 1, 2, 3]);
    repo.write_file("empty.txt", b"");
    repo.write_file("large.txt", "text\n".repeat(600).as_bytes());

    let collapsed = load_status(&runner, true, cancel.clone())
        .await
        .expect("折叠状态加载应成功");
    assert!(
        collapsed
            .entries
            .iter()
            .any(|entry| entry.kind == StatusEntryKind::Untracked && entry.path == "untracked/")
    );

    let binary_entry = find_entry(&runner, "binary.bin", &cancel).await;
    let binary_diff = diff(
        &runner,
        &binary_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        1,
        false,
        cancel.clone(),
    )
    .await
    .expect("二进制 Diff 应成功");
    assert!(binary_diff.is_binary);
    assert!(binary_diff.parsed_diff.is_some());
    assert!(binary_diff.patch_bytes.is_some());

    let empty_entry = find_entry(&runner, "empty.txt", &cancel).await;
    let empty_diff = diff(
        &runner,
        &empty_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("空文件 Diff 应成功");
    assert!(empty_diff.parsed_diff.unwrap().files[0].hunks.is_empty());

    let large_entry = find_entry(&runner, "large.txt", &cancel).await;
    let skipped = diff(
        &runner,
        &large_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        1,
        false,
        cancel.clone(),
    )
    .await
    .expect("大 Diff 跳过解析应成功");
    assert!(skipped.byte_count > 1000);
    assert!(skipped.parsed_diff.is_none());
    assert!(skipped.patch_bytes.is_none());

    let expanded = diff(
        &runner,
        &large_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        1,
        true,
        cancel.clone(),
    )
    .await
    .expect("大 Diff 显式展开应成功");
    assert!(expanded.parsed_diff.is_some());
    assert!(expanded.patch_bytes.is_some());

    // 未跟踪目录请求 Diff 时返回 `UnsupportedFile`。
    let dir_entry = StatusEntry {
        kind: StatusEntryKind::Untracked,
        path: "untracked/".to_owned(),
        original_path: None,
        staged: None,
        unstaged: None,
        conflict: None,
    };
    let dir_err = patch(
        &runner,
        &dir_entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        cancel,
    )
    .await
    .expect_err("未跟踪目录不应生成补丁");
    assert_eq!(
        dir_err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::UnsupportedFile)
    );

    // 验证已取消的令牌立即返回 `Cancelled`。
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let cancel_err = index_files(&runner, cancelled)
        .await
        .expect_err("已取消应报错");
    assert!(matches!(
        cancel_err,
        WorkingCopyServiceError::Execution(GitExecutionError::Git(git_err))
            if git_err.kind == GitErrorKind::Cancelled
    ));
}

/// 验证 `context_lines`、`shows_entire_file` 与大 Diff 警告下的按块和按行写回。
#[tokio::test]
async fn context_lines_and_entire_file_diff_options() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    let base_text: String = (1..=3000).map(|n| format!("line {n}\n")).collect();
    repo.write_file("file", base_text.as_bytes());
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存应成功");
    repo.commit_all("base");

    let changed_lines = [3usize, 1500, 2000, 2998];
    let edited_text: String = (1..=3000)
        .map(|n| {
            if changed_lines.contains(&n) {
                format!("changed {n}\n")
            } else {
                format!("line {n}\n")
            }
        })
        .collect();
    repo.write_file("file", edited_text.as_bytes());

    let entry = find_entry(&runner, "file", &cancel).await;
    let narrow_opts = DiffOptions {
        context_lines: 1,
        ..DiffOptions::default()
    };
    let narrow = diff(
        &runner,
        &entry,
        DiffSide::Unstaged,
        narrow_opts,
        1,
        false,
        cancel.clone(),
    )
    .await
    .expect("1 行上下文 Diff 应成功");
    assert!(narrow.byte_count < 1000);
    assert_eq!(narrow.parsed_diff.as_ref().unwrap().files[0].hunks.len(), 4);
    assert_eq!(
        narrow.parsed_diff.as_ref().unwrap().files[0].hunks[0]
            .lines
            .len(),
        4
    );

    let last_hunk_req = build_apply_request(
        &entry,
        DiffSide::Unstaged,
        narrow_opts,
        &narrow,
        3,
        Vec::new(),
        false,
    );
    apply(&runner, &last_hunk_req, cancel.clone())
        .await
        .expect("暂存最后一块应成功");

    let staged_text = String::from_utf8(
        runner
            .run(
                &["show".to_owned(), ":file".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取索引失败"),
    )
    .expect("索引内容应为 UTF-8");
    assert!(staged_text.contains("changed 2998\n"));
    assert!(!staged_text.contains("changed 3\n"));

    // 同一处改动在 `shows_entire_file` 下超过阈值被抑制，放行后整份文件成一块。
    let entire_opts = DiffOptions {
        shows_entire_file: true,
        ..DiffOptions::default()
    };
    let warning = diff(
        &runner,
        &entry,
        DiffSide::Unstaged,
        entire_opts,
        1,
        false,
        cancel.clone(),
    )
    .await
    .expect("大 Diff 警告检查应成功");
    assert!(warning.byte_count > 1000);
    assert!(warning.parsed_diff.is_none());

    let expanded = diff(
        &runner,
        &entry,
        DiffSide::Unstaged,
        entire_opts,
        1,
        true,
        cancel.clone(),
    )
    .await
    .expect("展开整文件 Diff 应成功");

    let patch_bytes = expanded.patch_bytes.as_ref().expect("应存在补丁字节");
    let parsed = expanded.parsed_diff.as_ref().expect("应存在解析结果");
    assert_eq!(parsed.files[0].hunks.len(), 1);
    assert_eq!(parsed.files[0].hunks[0].lines.len(), 3003);

    // 选中第 1500 行的删增配对进行暂存。
    let pair_1500: Vec<i64> = parsed.files[0].hunks[0]
        .lines
        .iter()
        .filter(|line| {
            let start = line.content_start as usize;
            let end = start + line.content_len as usize;
            line.prefix != b' '
                && patch_bytes[start..end]
                    .windows(4)
                    .any(|window| window == b"1500")
        })
        .map(|line| line.id)
        .collect();

    let stage_pair_req = build_apply_request(
        &entry,
        DiffSide::Unstaged,
        entire_opts,
        &expanded,
        0,
        pair_1500,
        false,
    );
    apply(&runner, &stage_pair_req, cancel.clone())
        .await
        .expect("整文件暂存指定行配对应成功");

    let expected_staged: String = (1..=3000)
        .map(|n| {
            if n == 1500 || n == 2998 {
                format!("changed {n}\n")
            } else {
                format!("line {n}\n")
            }
        })
        .collect();
    assert_eq!(
        runner
            .run(
                &["show".to_owned(), ":file".to_owned()],
                None,
                cancel.clone()
            )
            .await
            .expect("读取索引失败"),
        expected_staged.as_bytes()
    );

    // 丢弃第 2000 行的改动，第 3 行仍保留在工作区。
    let current = find_entry(&runner, "file", &cancel).await;
    let unstaged = diff(
        &runner,
        &current,
        DiffSide::Unstaged,
        entire_opts,
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("重新读取整文件 Diff 应成功");

    let unstaged_bytes = unstaged.patch_bytes.as_ref().expect("应存在补丁字节");
    let pair_2000: Vec<i64> = unstaged.parsed_diff.as_ref().unwrap().files[0].hunks[0]
        .lines
        .iter()
        .filter(|line| {
            let start = line.content_start as usize;
            let end = start + line.content_len as usize;
            line.prefix != b' '
                && unstaged_bytes[start..end]
                    .windows(4)
                    .any(|window| window == b"2000")
        })
        .map(|line| line.id)
        .collect();

    let discard_pair_req = build_apply_request(
        &current,
        DiffSide::Unstaged,
        entire_opts,
        &unstaged,
        0,
        pair_2000,
        true,
    );
    apply(&runner, &discard_pair_req, cancel)
        .await
        .expect("丢弃指定行配对应成功");

    let working = std::fs::read_to_string(repo.path().join("file")).expect("读取工作区失败");
    assert!(working.contains("changed 3\n"));
    assert!(working.contains("line 2000\n"));
}

/// 验证 `ignores_whitespace` 下的暂存、丢弃、仅空白改动标记、外部改空白拒绝与行不匹配拒绝。
#[tokio::test]
async fn ignores_whitespace_stage_discard_and_rejections() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    repo.write_file("ws.txt", b"func a() {\none\ntwo\n}\n");
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存应成功");
    repo.commit_all("base");

    // 缩进变化留在工作区，真正的新增行进入暂存区。
    repo.write_file("ws.txt", b"func a() {\n    one\n    two\n}\nthree\n");
    let ws_opts = DiffOptions {
        ignores_whitespace: true,
        ..DiffOptions::default()
    };

    let entry = find_entry(&runner, "ws.txt", &cancel).await;
    let snap = diff(
        &runner,
        &entry,
        DiffSide::Unstaged,
        ws_opts,
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("忽略空白 Diff 应成功");

    let patch_bytes = snap.patch_bytes.as_ref().unwrap();
    let changes: Vec<&[u8]> = snap.parsed_diff.as_ref().unwrap().files[0].hunks[0]
        .lines
        .iter()
        .filter(|line| line.prefix != b' ')
        .map(|line| {
            let start = line.content_start as usize;
            let end = start + line.content_len as usize;
            &patch_bytes[start..end]
        })
        .collect();
    assert_eq!(changes, vec![b"three".as_slice()]);

    let stage_req = build_apply_request(
        &entry,
        DiffSide::Unstaged,
        ws_opts,
        &snap,
        0,
        Vec::new(),
        false,
    );
    apply(&runner, &stage_req, cancel.clone())
        .await
        .expect("忽略空白整块暂存应成功");
    assert_eq!(
        runner
            .run(
                &["show".to_owned(), ":ws.txt".to_owned()],
                None,
                cancel.clone()
            )
            .await
            .expect("读取索引失败"),
        b"func a() {\none\ntwo\n}\nthree\n"
    );

    // 丢弃同样只撤掉显示出的改动，缩进仍留在工作区。
    repo.write_file("ws.txt", b"func a() {\n    one\n    two\n}\nthree\nfour\n");
    let refreshed = find_entry(&runner, "ws.txt", &cancel).await;
    let unstaged = diff(
        &runner,
        &refreshed,
        DiffSide::Unstaged,
        ws_opts,
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("读取未暂存忽略空白 Diff 应成功");
    let discard_req = build_apply_request(
        &refreshed,
        DiffSide::Unstaged,
        ws_opts,
        &unstaged,
        0,
        Vec::new(),
        true,
    );
    apply(&runner, &discard_req, cancel.clone())
        .await
        .expect("忽略空白丢弃应成功");
    assert_eq!(
        std::fs::read(repo.path().join("ws.txt")).expect("读取工作区失败"),
        b"func a() {\n    one\n    two\n}\nthree\n"
    );

    // 新文件专门验证 `only_whitespace_changes`、外部只改空白导致 `StaleSnapshot` 与 `WhitespaceMismatch`。
    repo.write_file("plain.txt", b"a\nb\n");
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存 plain.txt 应成功");
    repo.commit_all("plain");

    repo.write_file("plain.txt", b"a \nb\n");
    let plain_entry = find_entry(&runner, "plain.txt", &cancel).await;
    let plain_contents = snapshot(&runner, &plain_entry, ws_opts, cancel.clone())
        .await
        .expect("仅空白快照应成功");
    assert!(plain_contents.unstaged.is_empty());
    assert!(!plain_contents.exact_unstaged.is_empty());

    let plain_diff = diff(
        &runner,
        &plain_entry,
        DiffSide::Unstaged,
        ws_opts,
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("仅空白 Diff 应成功");
    assert!(plain_diff.only_whitespace_changes);
    assert!(plain_diff.parsed_diff.as_ref().unwrap().files.is_empty());

    // 加入实质行后再只修改空白字符，触发 `StaleSnapshot`。
    repo.write_file("plain.txt", b"a \nb\nc\n");
    let real_snap = diff(
        &runner,
        &plain_entry,
        DiffSide::Unstaged,
        ws_opts,
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("含实质改动 Diff 应成功");
    assert!(!real_snap.only_whitespace_changes);
    assert!(
        is_current(
            &runner,
            &plain_entry,
            ws_opts,
            &real_snap.fingerprint,
            cancel.clone(),
        )
        .await
        .expect("is_current 应成功")
    );

    repo.write_file("plain.txt", b"a  \nb\nc\n");
    assert!(
        !is_current(
            &runner,
            &plain_entry,
            ws_opts,
            &real_snap.fingerprint,
            cancel.clone(),
        )
        .await
        .expect("外部改空白后 is_current 应为 false")
    );

    let stale_req = build_apply_request(
        &plain_entry,
        DiffSide::Unstaged,
        ws_opts,
        &real_snap,
        0,
        Vec::new(),
        false,
    );
    let stale_err = apply(&runner, &stale_req, cancel.clone())
        .await
        .expect_err("外部改空白应报 StaleSnapshot");
    assert_eq!(
        stale_err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
    );

    // 两行交换并带空白，忽略空白的删除行在逐字节补丁中对齐不上，报 `WhitespaceMismatch`。
    repo.write_file("plain.txt", b"b \na\n");
    let swapped = diff(
        &runner,
        &plain_entry,
        DiffSide::Unstaged,
        ws_opts,
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("交换行 Diff 应成功");

    let deletion_id = swapped.parsed_diff.as_ref().unwrap().files[0].hunks[0]
        .lines
        .iter()
        .find(|line| line.prefix == b'-')
        .expect("应存在删除行")
        .id;

    let mismatch_req = build_apply_request(
        &plain_entry,
        DiffSide::Unstaged,
        ws_opts,
        &swapped,
        0,
        vec![deletion_id],
        false,
    );
    let mismatch_err = apply(&runner, &mismatch_req, cancel.clone())
        .await
        .expect_err("行对齐不上应报 WhitespaceMismatch");
    assert_eq!(
        mismatch_err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::WhitespaceMismatch)
    );
    assert_eq!(
        runner
            .run(&["show".to_owned(), ":plain.txt".to_owned()], None, cancel)
            .await
            .expect("读取索引失败"),
        b"a\nb\n"
    );
}

/// 验证空仓库 `discard` 恢复为空树，以及 `worktree_hash` 随文件增、改、删变化。
#[tokio::test]
async fn empty_repo_discard_and_worktree_hash_lifecycle() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    // 空仓库暂存后丢弃应清空工作区与索引。
    repo.write_file("first.txt", b"hello\n");
    let first_entry = StatusEntry {
        kind: StatusEntryKind::Untracked,
        path: "first.txt".to_owned(),
        original_path: None,
        staged: None,
        unstaged: None,
        conflict: None,
    };
    stage(&runner, &[first_entry], true, cancel.clone())
        .await
        .expect("空仓库暂存应成功");

    let staged_first = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries;
    discard(
        &runner,
        &staged_first,
        FileRemoval::Permanent,
        cancel.clone(),
    )
    .await
    .expect("空仓库 discard 应成功");
    assert!(
        load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries
            .is_empty()
    );

    // 验证 `worktree_hash` 随新增、修改与删除变化。
    assert_eq!(
        worktree_hash(&runner, "missing.txt", cancel.clone())
            .await
            .expect("缺失文件不应报错"),
        None
    );

    repo.write_file("tracked.txt", b"v1\n");
    let hash_v1 = worktree_hash(&runner, "tracked.txt", cancel.clone())
        .await
        .expect("计算 v1 哈希失败")
        .expect("v1 应有哈希");

    repo.write_file("tracked.txt", b"v2\n");
    let hash_v2 = worktree_hash(&runner, "tracked.txt", cancel.clone())
        .await
        .expect("计算 v2 哈希失败")
        .expect("v2 应有哈希");
    assert_ne!(hash_v1, hash_v2);

    std::fs::remove_file(repo.path().join("tracked.txt")).expect("删除文件失败");
    assert_eq!(
        worktree_hash(&runner, "tracked.txt", cancel)
            .await
            .expect("删除后查询不应报错"),
        None
    );
}
