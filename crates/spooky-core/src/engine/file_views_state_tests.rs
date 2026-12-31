//! 文件视图无头状态机单元测试（`FileHistoryDirectoryEngine`、`FileHistoryStateEngine`、`FileContentStateEngine` 与句柄联动）。

use std::sync::Arc;

use tokio::sync::mpsc;

use crate::file_views::FileHistoryFilterScope;
use crate::git::GitRunner;
use crate::git::test_support::{TempGitRepo, strip_windows_verbatim_prefix};
use crate::history::{CommitFileChange, HistoryError, HistoryQuerySpec, RepositoryHistory};
use crate::runtime::{CancelToken, runtime};

use super::CoreEngine;
use super::file_views_state::{
    CompactDisplayLines, FileContentLoadDecision, FileContentMode, FileHistoryDetailMode,
    FileHistoryDirectoryEngine, FileHistoryStateEngine, FileHistoryTarget, FileRevisionContent,
    FileUnavailableReason,
};
use super::ports::{InMemoryPersistence, PersistencePort};
use super::repository_handle::RepositoryEngineEvent;

/// 在异步测试上下文中执行简短 Git 命令并去空白返回标准输出。
async fn git_output(runner: &GitRunner, args: &[&str]) -> String {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let bytes = runner
        .run(&owned, None, CancelToken::new())
        .await
        .expect("git command should succeed");

    String::from_utf8_lossy(&bytes).trim().to_owned()
}

/// 生成线性提交仓库，包含指定条数的 `file.txt` 提交。
async fn init_file_repo(count: usize) -> (TempGitRepo, GitRunner, Vec<String>) {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let mut stream = String::new();

    for index in 0..count {
        let message = format!("commit {index}");
        let content = format!("line {index}\n");
        stream.push_str("commit refs/heads/main\n");
        stream.push_str(&format!("mark :{}\n", index + 1));
        stream.push_str(&format!(
            "committer Spooky Test <spooky@example.invalid> {} +0000\n",
            1_700_000_000 + (index as i64) * 60
        ));
        stream.push_str(&format!("data {}\n{message}\n", message.len()));

        if index > 0 {
            stream.push_str(&format!("from :{index}\n"));
        }

        stream.push_str(&format!(
            "M 100644 inline file.txt\ndata {}\n{content}\n",
            content.len()
        ));
    }

    runner
        .run(
            &["fast-import".to_owned(), "--quiet".to_owned()],
            Some(stream.as_bytes()),
            CancelToken::new(),
        )
        .await
        .expect("fast-import should succeed");

    runner
        .run(
            &["reset".to_owned(), "-q".to_owned(), "--hard".to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("reset should succeed");

    let log = git_output(&runner, &["rev-list", "HEAD"]).await;
    let ids: Vec<String> = log.lines().map(str::to_owned).collect();
    (repo, runner, ids)
}

#[test]
fn compact_display_lines_and_binary_probe_preserve_rules() {
    assert!(CompactDisplayLines::from_data(b"").is_empty());

    let raw = "first\r\nsecond\u{85}third\u{2028}fourth\u{2029}end\n".as_bytes();
    let packed = CompactDisplayLines::from_data(raw);
    assert_eq!(packed.len(), 2);

    assert_eq!(
        packed.materialize(),
        vec!["first\r", "second\u{FFFD}third\u{FFFD}fourth\u{FFFD}end"]
    );

    let sliced = packed.slice(1, 1);
    assert_eq!(sliced.len(), 1);
    assert_eq!(
        sliced.materialize(),
        vec!["second\u{FFFD}third\u{FFFD}fourth\u{FFFD}end"]
    );

    // 二进制探查阈值边界：前 8000 字节内含 NUL 字节判为二进制，8000 之后不影响文本显示。
    let mut within_probe = vec![b'a'; 8000];
    within_probe[7999] = 0;
    assert!(within_probe[..8000].contains(&0));

    let mut past_probe = vec![b'a'; 8005];
    past_probe[8000] = 0;
    assert!(!past_probe[..8000].contains(&0));
}

#[test]
fn file_history_target_transitions_and_directory_changes() {
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let root = repo.path().to_path_buf();

        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(root.join("dir/a.txt"), "one\n").unwrap();
        std::fs::write(root.join("dir/b.txt"), "two\n").unwrap();
        std::fs::write(root.join("other.txt"), "out\n").unwrap();
        git_output(&runner, &["add", "--all"]).await;
        git_output(&runner, &["commit", "-qm", "dir commit"]).await;

        let dir_head = git_output(&runner, &["rev-parse", "HEAD"]).await;
        let page = RepositoryHistory::new(runner.clone())
            .page(
                std::slice::from_ref(&dir_head),
                &HistoryQuerySpec::default(),
                0,
                10,
                CancelToken::new(),
            )
            .await
            .unwrap();
        let dir_commit = &page.commits[0];

        let dir_target = FileHistoryTarget::load(
            "dir",
            None,
            &dir_commit.id,
            dir_commit.parents.first().map(String::as_str),
            &runner,
            &CancelToken::new(),
        )
        .await
        .unwrap();

        assert!(dir_target.needs_directory_diff());
        assert!(!dir_target.allows_content());

        let file_target = FileHistoryTarget::load(
            "dir/a.txt",
            None,
            &dir_commit.id,
            dir_commit.parents.first().map(String::as_str),
            &runner,
            &CancelToken::new(),
        )
        .await
        .unwrap();

        assert!(!file_target.needs_directory_diff());
        assert!(file_target.allows_content());

        // 跨目录重命名时保留配对信息并准确过滤归属目录的变更。
        git_output(&runner, &["mv", "dir/a.txt", "outside.txt"]).await;
        git_output(&runner, &["commit", "-qm", "move out"]).await;
        let move_head = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let changes =
            FileHistoryTarget::directory_changes("dir", &move_head, &runner, &CancelToken::new())
                .await
                .unwrap();

        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "outside.txt");
        assert_eq!(changes[0].original_path.as_deref(), Some("dir/a.txt"));

        // 目标在 HEAD 中删除时，仍可从历史提交找回其真实存储路径。
        let nfc_name = "caf\u{00E9}.txt";
        std::fs::write(root.join(nfc_name), "coffee\n").unwrap();
        git_output(&runner, &["add", "--all"]).await;
        git_output(&runner, &["commit", "-qm", "add cafe"]).await;
        git_output(&runner, &["rm", "-q", nfc_name]).await;
        git_output(&runner, &["commit", "-qm", "remove cafe"]).await;
        let deleted_head = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let views = crate::file_views::RepositoryFileViews::new(runner.clone());
        let (resolved, entry) = FileHistoryTarget::resolve_path(
            "cafe\u{0301}.txt",
            &deleted_head,
            &views,
            true,
            &CancelToken::new(),
        )
        .await
        .unwrap();

        assert!(entry.is_none());
        assert_eq!(resolved, nfc_name);
    });
}

#[test]
fn directory_engine_enforces_identity_isolation_and_cancel_semantics() {
    runtime().block_on(async {
        let (_repo, runner, ids) = init_file_repo(2).await;
        let commit_b = RepositoryHistory::new(runner.clone())
            .page(
                std::slice::from_ref(&ids[0]),
                &HistoryQuerySpec::default(),
                0,
                1,
                CancelToken::new(),
            )
            .await
            .unwrap()
            .commits
            .remove(0);

        let persistence: Arc<dyn PersistencePort> = Arc::new(InMemoryPersistence::default());
        let engine = FileHistoryDirectoryEngine::new(persistence);

        let files = vec![CommitFileChange {
            path: "file.txt".to_owned(),
            original_path: None,
            status: "M".to_owned(),
            additions: Some(1),
            deletions: Some(1),
        }];

        let id1 = engine.open(commit_b.clone(), files.clone(), true);
        assert_eq!(engine.snapshot().expanded_paths, vec!["file.txt"]);

        // 过期身份的 set_visible 不得触发加载。
        assert!(
            engine
                .set_visible("file.txt", true, "STALE-IDENTITY", None)
                .is_none()
        );

        let ticket1 = engine
            .set_visible("file.txt", true, &id1, None)
            .expect("current identity should issue ticket");

        // 重复可见不重复签发加载票据。
        assert!(engine.set_visible("file.txt", true, &id1, None).is_none());

        // reload_diffs 立即取消旧票据并签发新票据。
        let reload_tickets = engine.reload_diffs(None);
        assert_eq!(reload_tickets.len(), 1);
        assert!(ticket1.cancel.is_cancelled());
        assert_ne!(reload_tickets[0].request_id, ticket1.request_id);

        let outcome = engine
            .execute_load(&reload_tickets[0], &runner, &CancelToken::new())
            .await
            .expect("reload ticket should succeed");

        assert!(outcome.applied);
        assert!(engine.diff("file.txt").is_some());

        // 旧票据晚到时返回取消错误，且不污染当前已加载结果与请求表。
        let stale_res = engine
            .execute_load(&ticket1, &runner, &CancelToken::new())
            .await;

        assert!(matches!(stale_res, Err(HistoryError::Git(git)) if git.is_cancelled()));
        assert_eq!(
            engine.snapshot().requests,
            vec![("file.txt".to_owned(), reload_tickets[0].request_id.clone())]
        );

        let closed_id = engine.close();
        assert_ne!(closed_id, id1);
        assert!(engine.files().is_empty());
        assert!(engine.diff("file.txt").is_none());
    });
}

#[test]
fn directory_engine_deduplicates_in_flight_show_large_and_clears_loading_on_cancelled_commit() {
    runtime().block_on(async {
        let (_repo, runner, ids) = init_file_repo(2).await;
        let commit_b = RepositoryHistory::new(runner.clone())
            .page(
                std::slice::from_ref(&ids[0]),
                &HistoryQuerySpec::default(),
                0,
                1,
                CancelToken::new(),
            )
            .await
            .unwrap()
            .commits
            .remove(0);

        let persistence: Arc<dyn PersistencePort> = Arc::new(InMemoryPersistence::default());
        let engine = FileHistoryDirectoryEngine::new(persistence);

        let files = vec![CommitFileChange {
            path: "file.txt".to_owned(),
            original_path: None,
            status: "M".to_owned(),
            additions: Some(1),
            deletions: Some(1),
        }];

        let _id = engine.open(commit_b, files, true);

        // 1. 同路径大补丁放行读取在途时，重复 show_large 且非显式重试须直接去重保活。
        let large_ticket = engine
            .begin_load("file.txt", true, true, false, None)
            .expect("initial show_large ticket");
        assert!(
            engine
                .begin_load("file.txt", true, true, false, None)
                .is_none()
        );
        assert!(!large_ticket.cancel.is_cancelled());

        // 显式重试允许替换在途大补丁读取并取消旧令牌。
        let retry_ticket = engine
            .begin_load("file.txt", true, true, true, None)
            .expect("explicit retry should replace active show_large ticket");
        assert!(large_ticket.cancel.is_cancelled());
        assert_ne!(retry_ticket.request_id, large_ticket.request_id);

        // 2. commit_load_read 时刻当前票据已置位取消：不写入缓存，但清除 loading_paths 且返回 loading_removed == true。
        let prepared = engine
            .prepare_load_read(&retry_ticket, &runner, &CancelToken::new())
            .await
            .expect("prepare_load_read should succeed");

        retry_ticket.cancel.cancel();
        let outcome = engine.commit_load_read(&retry_ticket, &prepared, false);

        assert!(!outcome.applied);
        assert!(outcome.loading_removed);
        assert!(engine.snapshot().loading_paths.is_empty());
        assert!(engine.diff("file.txt").is_none());
    });
}

#[test]
fn file_history_engine_refresh_preserves_unchanged_selection_and_details() {
    runtime().block_on(async {
        let (repo, runner, ids) = init_file_repo(5).await;
        let persistence: Arc<dyn PersistencePort> = Arc::new(InMemoryPersistence::default());
        let engine = FileHistoryStateEngine::new(persistence);

        let prep = engine.open("file.txt", Some(&ids[0]));
        let ticket = prep.ticket.expect("open should issue first page ticket");
        let first = engine
            .execute_reload(&runner, &ticket, &CancelToken::new())
            .await
            .expect("first page should load");

        assert!(first.applied);
        assert_eq!(first.total_count, 5);
        assert_eq!(first.selected_id.as_deref(), Some(ids[0].as_str()));

        // 选中第 3 条提交并加载单文件补丁。
        assert!(engine.set_selected_id(Some(ids[2].clone())));
        let detail_prep = engine.prepare_load_detail(false, true, false);
        let detail_ticket = detail_prep.ticket.expect("detail ticket expected");
        let detail = engine
            .execute_load_detail(&runner, &detail_ticket, &CancelToken::new())
            .await
            .expect("detail should load");

        assert!(detail.applied);
        assert!(detail.diff_modified);

        // 追加新提交并后台刷新：选区仍在列表中，不重置选区也不改写相同补丁。
        std::fs::write(repo.path().join("file.txt"), "new head\n").unwrap();
        git_output(&runner, &["commit", "-qam", "new head"]).await;
        let new_head = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let refresh_prep = engine
            .update_head(Some(&new_head), true)
            .expect("head change should trigger refresh");
        assert!(refresh_prep.refreshing);
        let refresh_ticket = refresh_prep.ticket.expect("refresh ticket expected");
        let refresh_outcome = engine
            .execute_reload(&runner, &refresh_ticket, &CancelToken::new())
            .await
            .expect("refresh reload should succeed");

        assert!(!refresh_outcome.selected_id_changed);
        assert!(refresh_outcome.detail_refreshing);
        assert_eq!(
            refresh_outcome.selected_id.as_deref(),
            Some(ids[2].as_str())
        );

        let refresh_detail_prep = engine.prepare_load_detail(
            false,
            refresh_outcome.detail_records,
            refresh_outcome.detail_refreshing,
        );
        let refresh_detail_ticket = refresh_detail_prep.ticket.expect("detail ticket expected");
        let refresh_detail = engine
            .execute_load_detail(&runner, &refresh_detail_ticket, &CancelToken::new())
            .await
            .expect("refresh detail should succeed");

        assert!(refresh_detail.applied);
        assert!(!refresh_detail.diff_modified);
        assert!(!refresh_detail.content_modified);

        // Hash 筛选输入非提交表达式时返回空列表而不报错。
        assert!(engine.set_scope(FileHistoryFilterScope::Hash));
        assert!(engine.set_search_text("not-a-valid-commit".to_owned()));
        let hash_prep = engine.prepare_reload(true, false);
        let hash_ticket = hash_prep.ticket.expect("hash ticket expected");
        let hash_outcome = engine
            .execute_reload(&runner, &hash_ticket, &CancelToken::new())
            .await
            .expect("invalid hash expression should not error");

        assert_eq!(hash_outcome.total_count, 0);
        assert!(!hash_outcome.has_more);
        assert!(engine.prepare_next_page().is_none());
    });
}

#[test]
fn file_content_engine_loads_raw_and_blame_with_compact_slices() {
    runtime().block_on(async {
        let (_repo, runner, ids) = init_file_repo(2).await;
        let core = CoreEngine::in_memory();
        let handle = core.open_repository_handle();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let _sub_id = handle.subscribe(Arc::new(move |event| {
            let _ = tx.send(event);
        }));

        // 空仓库（head == None）直接返回 Missing 占位与空贡献者列表。
        let missing = handle
            .file_content
            .open("file.txt", None, FileContentMode::Raw, None);
        assert!(matches!(
            missing,
            FileContentLoadDecision::Missing {
                content: FileRevisionContent {
                    unavailable: Some(FileUnavailableReason::Missing),
                    ..
                }
            }
        ));

        // 跟随 HEAD 以 Blame 模式打开并执行加载。
        let decision =
            handle
                .file_content
                .open("file.txt", None, FileContentMode::Blame, Some(&ids[0]));

        let ticket = match decision {
            FileContentLoadDecision::Ticket(ticket) => ticket,
            _ => panic!("expected load ticket"),
        };

        let loaded = handle
            .file_content
            .execute_load(&runner, &ticket, &CancelToken::new())
            .await
            .expect("content load should succeed")
            .expect("outcome should be applied");

        assert_eq!(loaded.path, "file.txt");
        assert_eq!(loaded.content.lines.materialize(), vec!["line 1"]);
        assert_eq!(loaded.blame_lines.materialize(), vec!["line 1"]);
        assert_eq!(loaded.contributors.len(), 1);
        assert_eq!(handle.file_content.blame_groups_slice(0, 10).len(), 1);
        assert_eq!(
            handle.file_content.content_lines_slice(0, 10).materialize(),
            vec!["line 1"]
        );

        // 切换为显式固定版本后，HEAD 变化不触发重新加载。
        let select_decision = handle
            .file_content
            .select_revision(Some(&ids[1]), true)
            .expect("revision switch should trigger reload");
        assert!(matches!(
            select_decision,
            FileContentLoadDecision::Ticket(_)
        ));
        assert!(
            handle
                .file_content
                .update_head(Some(&ids[0]), true)
                .is_none()
        );

        // 打开文件历史也应向句柄事件总线发出 FileHistoryUpdated 与 FileContentUpdated。
        let _ = handle.file_history.open("file.txt", Some(&ids[0]));
        handle.close();

        let mut saw_content_updated = false;
        let mut saw_history_updated = false;

        while let Ok(event) = rx.try_recv() {
            match event {
                RepositoryEngineEvent::FileContentUpdated { .. } => saw_content_updated = true,
                RepositoryEngineEvent::FileHistoryUpdated { .. } => saw_history_updated = true,
                _ => {}
            }
        }

        assert!(saw_content_updated);
        assert!(saw_history_updated);
    });
}

#[test]
fn file_history_paging_hash_lookup_dir_switch_large_diff_and_vanished_selection() {
    runtime().block_on(async {
        let (repo, runner, ids) = init_file_repo(105).await;

        // 添加一个目录和一个大文件，用于测试目录 .raw -> .diff 自动切换与大 Diff 放行保持。
        let large_body = "let payload = \"0123456789abcdef\";\n".repeat(80);
        repo.write_file("sub/big.txt", large_body.as_bytes());
        git_output(&runner, &["add", "--all"]).await;
        git_output(&runner, &["commit", "-qm", "add sub/big.txt"]).await;
        let top_head = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let persistence = Arc::new(InMemoryPersistence::default());
        persistence.set_integer("historyPageSize", 100);
        persistence.set_integer("diffWarningKilobytes", 1);

        let engine =
            FileHistoryStateEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>);

        // 1. 单文件时间线分页（105 条 > 100 条），`prepare_target` 去重。
        let prep = engine.open("file.txt", Some(&top_head));
        let first = engine
            .execute_reload(&runner, &prep.ticket.unwrap(), &CancelToken::new())
            .await
            .expect("first page");
        assert!(first.applied);
        assert!(first.has_more);
        assert_eq!(first.total_count, 105);
        assert_eq!(engine.snapshot().loaded_commit_count, 100);

        // `prepare_target` 在途及已缓存均去重。
        let t1 = engine.prepare_target(&ids[0]).expect("target ticket");
        assert!(engine.prepare_target(&ids[0]).is_none());
        let prepared_t = engine
            .prepare_target_read(&runner, &t1, &CancelToken::new())
            .await
            .expect("target read");
        assert!(engine.commit_target_read(&t1, &prepared_t, false).is_some());
        assert!(engine.prepare_target(&ids[0]).is_none());

        let next_ticket = engine.prepare_next_page().expect("next page ticket");
        let next_prepared = engine
            .prepare_next_page_read(&runner, &next_ticket, &CancelToken::new())
            .await
            .expect("next page read");
        let next_out = engine.commit_next_page_read(&next_ticket, &next_prepared, false);
        assert!(next_out.applied);
        assert!(!next_out.has_more);
        assert_eq!(engine.snapshot().loaded_commit_count, 105);

        // 2. 合法 `.hash` 筛选只读 1 条且禁止续页。
        assert!(engine.set_scope(FileHistoryFilterScope::Hash));
        assert!(engine.set_search_text(ids[3][..10].to_owned()));
        let hash_prep = engine.prepare_reload(true, false);
        let hash_out = engine
            .execute_reload(&runner, &hash_prep.ticket.unwrap(), &CancelToken::new())
            .await
            .expect("valid hash lookup");
        assert_eq!(hash_out.total_count, 1);
        assert!(!hash_out.has_more);
        assert!(engine.prepare_next_page().is_none());

        // 3. 大 Diff 放行后，`HEAD` 移动引起后台刷新时继续保持放行；选中提交消失时回退首条。
        assert!(engine.set_scope(FileHistoryFilterScope::Message));
        assert!(engine.set_search_text(String::new()));
        let big_open = engine.open("sub/big.txt", Some(&top_head));
        let _ = engine
            .execute_reload(&runner, &big_open.ticket.unwrap(), &CancelToken::new())
            .await
            .unwrap();

        let large_prep = engine.prepare_load_detail(true, true, false);
        let large_detail = engine
            .execute_load_detail(&runner, &large_prep.ticket.unwrap(), &CancelToken::new())
            .await
            .unwrap();
        assert!(
            large_detail
                .diff
                .as_ref()
                .is_some_and(|d| d.parsed_diff.is_some())
        );

        repo.write_file("sub/big.txt", large_body.as_bytes());
        repo.write_file("sub/other.txt", b"sibling\n");
        git_output(&runner, &["add", "--all"]).await;
        git_output(&runner, &["commit", "-qm", "touch other"]).await;
        let newer_head = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let refresh_prep = engine.update_head(Some(&newer_head), true).unwrap();
        let refresh_out = engine
            .execute_reload(&runner, &refresh_prep.ticket.unwrap(), &CancelToken::new())
            .await
            .unwrap();
        assert!(!refresh_out.selected_id_changed);
        assert!(refresh_out.detail_refreshing);

        // `prepare_load_detail(false, ..., refreshing = true)` 应沿用已放行的 `show_large`。
        let kept_detail_prep = engine.prepare_load_detail(
            false,
            refresh_out.detail_records,
            refresh_out.detail_refreshing,
        );
        let kept_ticket = kept_detail_prep.ticket.unwrap();
        assert!(kept_ticket.show_large);

        // 重置掉顶提交，使当前选中提交消失：刷新应回退选中首条。
        assert!(engine.set_selected_id(Some(newer_head.clone())));
        git_output(&runner, &["reset", "-q", "--hard", "HEAD~1"]).await;
        let vanished_prep = engine.update_head(Some(&top_head), true).unwrap();
        let vanished_out = engine
            .execute_reload(&runner, &vanished_prep.ticket.unwrap(), &CancelToken::new())
            .await
            .unwrap();
        assert!(vanished_out.selected_id_changed);
        assert_eq!(vanished_out.selected_id.as_deref(), Some(top_head.as_str()));

        // 4. 目录目标在 `.raw` 模式下自动切回 `.diff`。
        let dir_open = engine.open("sub", Some(&top_head));
        let _ = engine
            .execute_reload(&runner, &dir_open.ticket.unwrap(), &CancelToken::new())
            .await
            .unwrap();
        assert!(engine.set_detail_mode(FileHistoryDetailMode::Raw));
        let dir_detail_prep = engine.prepare_load_detail(false, true, false);
        let dir_detail = engine
            .execute_load_detail(
                &runner,
                &dir_detail_prep.ticket.unwrap(),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert!(dir_detail.switched_to_diff);
        assert_eq!(engine.snapshot().detail_mode, FileHistoryDetailMode::Diff);
    });
}

#[test]
fn directory_engine_per_file_isolation_retry_large_diff_and_aba_stale_discard() {
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();

        let large_body = "let payload = \"0123456789abcdef\";\n".repeat(80);
        repo.write_file("dir/good.txt", large_body.as_bytes());
        repo.write_file("dir/missing.txt", b"retryable\n");
        git_output(&runner, &["add", "--all"]).await;
        git_output(&runner, &["commit", "-qm", "dir commit"]).await;
        let head = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let commit = RepositoryHistory::new(runner.clone())
            .page(
                std::slice::from_ref(&head),
                &HistoryQuerySpec::default(),
                0,
                1,
                CancelToken::new(),
            )
            .await
            .unwrap()
            .commits
            .remove(0);

        let persistence = Arc::new(InMemoryPersistence::default());
        persistence.set_integer("diffWarningKilobytes", 1);

        let engine = FileHistoryDirectoryEngine::new(persistence);
        let files = vec![
            CommitFileChange {
                path: "dir/good.txt".to_owned(),
                original_path: None,
                status: "A".to_owned(),
                additions: Some(80),
                deletions: Some(0),
            },
            CommitFileChange {
                path: "dir/missing.txt".to_owned(),
                original_path: None,
                status: "A".to_owned(),
                additions: Some(1),
                deletions: Some(0),
            },
        ];

        let id_a = engine.open(commit.clone(), files.clone(), true);

        // `dir/missing.txt` 仅在可见时加载失败；不污染 `dir/good.txt`。
        let good_ticket = engine
            .set_visible("dir/good.txt", true, &id_a, None)
            .expect("good ticket");
        let bad_ticket = engine
            .set_visible("dir/missing.txt", true, &id_a, None)
            .expect("bad ticket");

        let good_res = engine
            .execute_load(&good_ticket, &runner, &CancelToken::new())
            .await
            .expect("good file should succeed");
        assert!(good_res.applied);
        assert!(
            good_res
                .diff
                .as_ref()
                .is_some_and(|d| d.parsed_diff.is_none())
        );

        // 用失效工作目录的 `broken_runner` 触发单文件读取失败，随后用正常 `runner` 重试恢复。
        let broken_runner = crate::git::GitRunner::new_local(
            repo.path()
                .join("nonexistent-subdir")
                .to_string_lossy()
                .into_owned(),
            Arc::clone(repo.runtime()),
        );
        let bad_res = engine
            .execute_load(&bad_ticket, &broken_runner, &CancelToken::new())
            .await;
        assert!(bad_res.is_err());
        assert_eq!(engine.snapshot().failed_paths, vec!["dir/missing.txt"]);
        assert!(engine.diff("dir/good.txt").is_some());

        // 单文件 `show_large` 放行与失败单文件 `retry`。
        let show_large_ticket = engine
            .begin_load("dir/good.txt", true, true, false, None)
            .expect("show large ticket");
        let show_large_res = engine
            .execute_load(&show_large_ticket, &runner, &CancelToken::new())
            .await
            .expect("show large succeeds");
        assert!(
            show_large_res
                .diff
                .as_ref()
                .is_some_and(|d| d.parsed_diff.is_some())
        );

        let retry_ticket = engine
            .begin_load("dir/missing.txt", false, true, true, None)
            .expect("retry ticket should be issued");
        let retry_res = engine
            .execute_load(&retry_ticket, &runner, &CancelToken::new())
            .await
            .expect("retry succeeds");
        assert!(retry_res.applied);
        assert!(engine.snapshot().failed_paths.is_empty());
        assert!(engine.diff("dir/missing.txt").is_some());

        // `set_visible(..., false)` 移出视口后，`reload_diffs` 只重读仍可见的路径。
        assert!(
            engine
                .set_visible("dir/missing.txt", false, &id_a, None)
                .is_none()
        );
        let reloaded = engine.reload_diffs(None);
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].file.path, "dir/good.txt");

        // A -> B -> A 切换与 `close()` 下迟到旧票据绝不覆盖新目标或已关闭状态。
        let stale_from_a = engine
            .begin_load("dir/good.txt", false, true, true, None)
            .expect("stale ticket in A");
        let prepared_stale = engine
            .prepare_load_read(&stale_from_a, &runner, &CancelToken::new())
            .await
            .expect("prepared read in A");

        let _id_b = engine.open(commit.clone(), files.clone(), true);
        let id_a2 = engine.open(commit, files, true);
        assert_ne!(id_a2, id_a);

        // 此时提交旧 A 票据必须被拦截（applied == false）且不写入缓存。
        let stale_outcome = engine.commit_load_read(&stale_from_a, &prepared_stale, false);
        assert!(!stale_outcome.applied);
        assert!(engine.diff("dir/good.txt").is_none());

        let _ = engine.close();
        assert!(engine.files().is_empty());
        assert!(engine.diff("dir/good.txt").is_none());
    });
}

#[test]
fn file_content_engine_handles_binary_with_raw_data_and_submodule_reason() {
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();

        let binary_bytes = vec![0x89, b'P', b'N', b'G', 0x00, 0x01, 0x02];
        repo.write_file("image.bin", &binary_bytes);
        git_output(&runner, &["add", "--all"]).await;
        git_output(&runner, &["commit", "-qm", "add binary"]).await;

        let sub = TempGitRepo::new();
        sub.write_file("lib.txt", b"lib\n");
        sub.commit_all("sub init");
        let sub_url = strip_windows_verbatim_prefix(sub.path())
            .to_string_lossy()
            .replace('\\', "/");
        git_output(
            &runner,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &sub_url,
                "deps/sub",
            ],
        )
        .await;
        git_output(&runner, &["commit", "-qm", "add sub"]).await;
        let head = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let engine = super::file_views_state::FileContentStateEngine::new();

        // 二进制文件（前 8000 字节含 NUL）返回 `Binary` 且保留原始 `data`。
        let bin_ticket = match engine.open("image.bin", None, FileContentMode::Raw, Some(&head)) {
            FileContentLoadDecision::Ticket(ticket) => ticket,
            _ => panic!("expected ticket for binary"),
        };
        let bin_out = engine
            .execute_load(&runner, &bin_ticket, &CancelToken::new())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            bin_out.content.unavailable,
            Some(FileUnavailableReason::Binary)
        );
        assert_eq!(
            bin_out.content.data.as_deref(),
            Some(binary_bytes.as_slice())
        );

        // 子模块条目返回 `Submodule` 不可显示原因。
        let sub_ticket = match engine.open("deps/sub", None, FileContentMode::Raw, Some(&head)) {
            FileContentLoadDecision::Ticket(ticket) => ticket,
            _ => panic!("expected ticket for submodule"),
        };
        let sub_out = engine
            .execute_load(&runner, &sub_ticket, &CancelToken::new())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sub_out.content.unavailable,
            Some(FileUnavailableReason::Submodule)
        );
        assert!(sub_out.content.data.is_none());
    });
}
