//! `history_suggestions`、`history_aux` 与 `revision_comparison` 无头状态机单元测试（零真实延时）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::file_views::{FileContributor, TreeEntry};
use crate::git::GitRunner;
use crate::git::test_support::TempGitRepo;
use crate::history::{
    CommitFileChange, CommitSignature, HistoryCommitIndex, HistoryPageRaw, HistoryQuerySpec,
    SignatureStatus, encode_history_records, parse_history_commits_indexed,
};
use crate::runtime::{CancelToken, runtime};

use super::CoreEngine;
use super::history_aux::{CommitSelectorEngine, CommitSignatureEngine, CommitTreeEngine};
use super::history_suggestions::{
    CompactHistoryStore, HistoryFileSearchKind, HistorySearchConditionKind,
    HistorySearchSuggestionsEngine, filter_commit_file_changes, match_contributors, match_files,
};
use super::ports::{InMemoryPersistence, PersistencePort};
use super::repository_handle::RepositoryEngineEvent;
use super::revision_comparison::{ComparisonSide, RevisionComparisonEngine};

/// 在异步测试上下文中通过 `GitRunner` 执行一条简短 Git 命令并返回去空白的标准输出。
async fn git_output(runner: &GitRunner, args: &[&str]) -> String {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let bytes = runner
        .run(&owned, None, CancelToken::new())
        .await
        .expect("git helper command should succeed");

    String::from_utf8_lossy(&bytes).trim().to_owned()
}

/// 构造包含两笔提交的真实测试页原始数据，用于校验 `CompactHistoryStore`。
fn make_sample_page(commits: &[(&str, &str, &str)]) -> HistoryPageRaw {
    let mut raw = Vec::new();

    for (id, author, subject) in commits {
        let tree = "1111111111111111111111111111111111111111";
        let line = format!(
            "{id}\0{tree}\0\0{author}\0{author}@example.invalid\01700000000\0{author}\0{author}@example.invalid\01700000000\0{subject}\0"
        );
        raw.extend_from_slice(line.as_bytes());
    }

    let indices: Vec<HistoryCommitIndex> =
        parse_history_commits_indexed(&raw).expect("sample page should parse");

    HistoryPageRaw {
        raw_bytes: raw,
        records: encode_history_records(&indices),
        has_more: false,
    }
}

#[test]
fn compact_history_store_appends_slices_and_looks_up_ids() {
    let page1 = make_sample_page(&[
        ("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "Alice", "first"),
        ("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "Bob", "second"),
    ]);

    let page2 = make_sample_page(&[("cccccccccccccccccccccccccccccccccccccccc", "Carol", "third")]);

    let mut store = CompactHistoryStore::new();
    assert!(store.is_empty());

    store.append_raw(page1);
    store.append_raw(page2);

    assert_eq!(store.len(), 3);
    assert!(store.contains_id("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
    assert!(!store.contains_id("dddddddddddddddddddddddddddddddddddddddd"));
    assert_eq!(
        store.index_of("cccccccccccccccccccccccccccccccccccccccc"),
        Some(2)
    );
    assert_eq!(
        store.id_at(1),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );

    let sliced = store.slice_raw(1, 2, true);
    assert!(sliced.has_more);

    let reparsed = parse_history_commits_indexed(&sliced.raw_bytes)
        .expect("sliced raw bytes should stay NUL-terminated");
    assert_eq!(reparsed.len(), 2);
    assert_eq!(sliced.records, encode_history_records(&reparsed));

    let mut sliced_store = CompactHistoryStore::new();
    sliced_store.replace_raw(sliced);
    let materialized = sliced_store.materialize_all();
    assert_eq!(materialized.len(), 2);
    assert_eq!(materialized[0].subject(), "second");
    assert_eq!(materialized[1].subject(), "third");

    store.clear();
    assert!(store.is_empty());
    assert_eq!(
        store.index_of("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        None
    );
}

#[test]
fn file_search_kind_and_suggestion_matchers_match_rules() {
    assert!(HistoryFileSearchKind::FileName.matches("Sources/Toolbar.sql", None, ".SQL"));
    assert!(HistoryFileSearchKind::FileName.matches("Sources/Café.txt", None, "cafe"));
    assert!(!HistoryFileSearchKind::FileName.matches("Sources/Toolbar.sql", None, "Sources"));

    assert!(HistoryFileSearchKind::Path.matches("Tests/Unit/Test.swift", None, "Tests/"));
    assert!(!HistoryFileSearchKind::Path.matches("Tests/Unit/Test.swift", None, "Test.swift"));
    assert!(HistoryFileSearchKind::Path.matches("New/Name.swift", Some("Old/Name.swift"), "Old/"));

    let changes = vec![
        CommitFileChange {
            path: "Sources/App.swift".to_owned(),
            original_path: None,
            status: "M".to_owned(),
            additions: Some(1),
            deletions: Some(0),
        },
        CommitFileChange {
            path: "Tests/AppTests.swift".to_owned(),
            original_path: None,
            status: "M".to_owned(),
            additions: Some(2),
            deletions: Some(1),
        },
    ];

    assert_eq!(
        filter_commit_file_changes(&changes, Some(HistoryFileSearchKind::Path), "Tests/"),
        vec![1]
    );

    let contributors = vec![
        FileContributor {
            name: "Alice".to_owned(),
            email: "alice@work.invalid".to_owned(),
            commit_count: 2,
        },
        FileContributor {
            name: "José".to_owned(),
            email: "jose@example.invalid".to_owned(),
            commit_count: 1,
        },
        FileContributor {
            name: "Alice".to_owned(),
            email: "alice@home.invalid".to_owned(),
            commit_count: 1,
        },
    ];

    let matched = match_contributors("alice", &contributors);
    assert_eq!(matched.len(), 3);
    assert_eq!(matched[0].text, "Alice");
    assert_eq!(matched[0].email, None);
    assert_eq!(matched[1].email.as_deref(), Some("alice@work.invalid"));
    assert_eq!(matched[2].email.as_deref(), Some("alice@home.invalid"));

    let accented = match_contributors("jose", &contributors);
    assert_eq!(accented.len(), 1);
    assert_eq!(accented[0].name, "José");

    let paths = vec![
        "z/sub/file10.txt".to_owned(),
        "a/file2.txt".to_owned(),
        "a/other_file.txt".to_owned(),
        "file_path/readme.md".to_owned(),
    ];

    let files = match_files("file", &paths, 10);
    assert_eq!(
        files,
        vec![
            "a/file2.txt".to_owned(),
            "a/other_file.txt".to_owned(),
            "z/sub/file10.txt".to_owned(),
            "file_path/readme.md".to_owned(),
        ]
    );
}

#[test]
fn suggestions_engine_deduplicates_scope_and_drops_failed_cache() {
    let repo = TempGitRepo::new();
    repo.write_file("Sources/Main.swift", b"hello\n");
    repo.commit_all("init");

    let valid_runner = repo.runner();
    let invalid_path = repo.path().join("nonexistent");
    let invalid_runner = repo.runner_at(&invalid_path);

    let engine = Arc::new(HistorySearchSuggestionsEngine::new());
    let cancel = CancelToken::new();

    runtime().block_on(async {
        let head = git_output(&valid_runner, &["rev-parse", "HEAD"]).await;

        // 失败的读取不能留下缓存，后续换成有效执行器或重试应重新读取。
        let failed = engine.contributors(&invalid_runner, &head).await;
        assert!(failed.authors.is_empty());

        let loaded = engine.contributors(&valid_runner, &head).await;
        assert_eq!(loaded.authors.len(), 1);

        let file_items = engine
            .suggestions(
                HistorySearchConditionKind::File,
                "Main",
                &valid_runner,
                &head,
                &cancel,
            )
            .await;

        assert_eq!(file_items.len(), 1);
        assert_eq!(file_items[0].text, "Sources/Main.swift");
        assert!(!file_items[0].shows_avatar);

        engine.update_head(None, None);
    });
}

#[test]
fn commit_signature_engine_batches_rolls_back_and_resets() {
    let engine = CommitSignatureEngine::new();
    assert!(!engine.request("aaaa"));

    engine.set_can_verify(true);
    assert!(engine.request("aaaa"));
    assert!(!engine.request("aaaa"));
    assert!(!engine.request("bbbb"));

    let batch = engine.take_pending_batch().expect("batch should be ready");
    assert_eq!(batch.commits, vec!["aaaa".to_owned(), "bbbb".to_owned()]);

    // 失败回滚允许重新请求同一提交。
    assert!(!engine.apply_batch_result(batch.generation, &batch.commits, None));
    assert!(engine.request("aaaa"));

    let retry = engine.take_pending_batch().expect("retry batch");
    let mut map = HashMap::new();
    map.insert(
        "aaaa".to_owned(),
        CommitSignature::with_status(SignatureStatus::Unsigned),
    );
    assert!(engine.apply_batch_result(retry.generation, &retry.commits, Some(map)));
    assert_eq!(
        engine.signature("aaaa").map(|s| s.status),
        Some(SignatureStatus::Unsigned)
    );

    engine.reset();
    assert!(engine.signatures().is_empty());
    assert!(!engine.apply_batch_result(retry.generation, &retry.commits, Some(HashMap::new())));
}

#[test]
fn commit_selector_and_tree_engines_enforce_generation_and_highlight_bounds() {
    let repo = TempGitRepo::new();
    repo.write_file("dir/a.txt", b"1\n");
    repo.commit_all("first commit");
    repo.write_file("dir/b.txt", b"2\n");
    repo.commit_all("second target");

    let runner = repo.runner();
    let selector = CommitSelectorEngine::new();
    let tree = CommitTreeEngine::new();
    let cancel = CancelToken::new();

    runtime().block_on(async {
        let head = git_output(&runner, &["rev-parse", "HEAD"]).await;
        let tree_id = git_output(&runner, &["rev-parse", "HEAD^{tree}"]).await;

        selector.open(Some(head.clone()));
        let first = selector
            .reload(&runner, &cancel)
            .await
            .expect("selector reload should succeed");

        assert!(first.applied);
        assert_eq!(selector.snapshot().commit_count, 2);
        let top_id = first.highlighted_id.expect("first commit highlighted");

        assert_eq!(
            selector.move_highlight(-1).as_deref(),
            Some(top_id.as_str())
        );
        let second_id = selector.move_highlight(10).expect("clamped to bottom");
        assert_ne!(second_id, top_id);

        assert!(selector.set_search_text("target"));
        let filtered = selector
            .reload(&runner, &cancel)
            .await
            .expect("filtered reload");
        assert_eq!(filtered.highlighted_id.as_deref(), Some(head.as_str()));
        assert_eq!(selector.snapshot().commit_count, 1);

        selector.close();
        assert_eq!(selector.snapshot().commit_count, 0);

        let opened = tree
            .open(&runner, &head, &tree_id, &cancel)
            .await
            .expect("tree open");
        assert!(opened);
        assert_eq!(tree.rows().len(), 1);
        assert!(tree.rows()[0].entry.is_directory());

        let dir_entry = tree.rows()[0].entry.clone();
        let expanded = tree
            .toggle(&runner, &dir_entry, &cancel)
            .await
            .expect("tree expand");
        assert!(expanded);
        assert_eq!(tree.rows().len(), 3);

        // 再次切换收起目录并保留已缓存子条目，不触发重复加载。
        let collapsed = tree
            .toggle(&runner, &dir_entry, &cancel)
            .await
            .expect("tree collapse");
        assert!(!collapsed);
        assert_eq!(tree.rows().len(), 1);
    });

    // 校验票据层面对过期提交的隔离。
    let ticket = tree
        .begin_open(
            "cccccccccccccccccccccccccccccccccccccccc",
            "dddddddddddddddddddddddddddddddddddddddd",
        )
        .expect("new commit ticket");
    let _ = tree
        .begin_open(
            "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            "ffffffffffffffffffffffffffffffffffffffff",
        )
        .expect("newer commit ticket");

    assert!(!tree.apply_entries(
        &ticket,
        vec![TreeEntry {
            mode: "100644".to_owned(),
            entry_type: "blob".to_owned(),
            object_id: "1111111111111111111111111111111111111111".to_owned(),
            path: "stale.txt".to_owned(),
        }]
    ));
}

#[test]
fn revision_comparison_engine_isolates_generations_auto_expands_and_emits_events() {
    let repo = TempGitRepo::new();
    repo.write_file("README.md", b"base\n");
    repo.commit_all("root");

    let runner = repo.runner();

    let (base_id, target_id) = runtime().block_on(async {
        let base_id = git_output(&runner, &["rev-parse", "HEAD"]).await;
        let _ = git_output(&runner, &["switch", "-q", "-c", "feature"]).await;
        repo.write_file("Sources/Core.swift", b"core\n");
        repo.commit_all("feat: alpha core");
        repo.write_file("Sources/UIView.swift", b"ui\n");
        repo.commit_all("fix: beta UI");
        let target_id = git_output(&runner, &["rev-parse", "HEAD"]).await;
        (base_id, target_id)
    });

    let persistence = Arc::new(InMemoryPersistence::default());
    persistence.set_integer(RevisionComparisonEngine::AUTO_EXPAND_KEY, 5);

    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    handle.comparison.set_persistence(persistence);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let sub_id = handle.subscribe(Arc::new(move |event| {
        if let RepositoryEngineEvent::RevisionComparisonUpdated {
            revision,
            commit_count,
        } = event
        {
            let _ = tx.send((revision, commit_count));
        }
    }));

    let cancel = CancelToken::new();

    runtime().block_on(async {
        handle.comparison.open(
            ComparisonSide {
                id: base_id.clone(),
                title: "main".to_owned(),
            },
            ComparisonSide {
                id: target_id.clone(),
                title: "feature".to_owned(),
            },
        );

        let commits_outcome = handle
            .comparison
            .load_commits(&runner, None, &cancel)
            .await
            .expect("comparison load_commits");
        assert!(commits_outcome.applied);
        assert_eq!(handle.comparison.snapshot().commit_count, 2);
        assert_eq!(handle.comparison.snapshot().unfiltered_commit_count, 2);

        let changes_outcome = handle
            .comparison
            .load_changes(&runner, &cancel)
            .await
            .expect("comparison load_changes");
        assert!(changes_outcome.applied);
        assert_eq!(changes_outcome.changes.len(), 2);

        // 自动展开阈值设置为 5，2 个文件应全部进入展开与自动加载列表。
        assert_eq!(changes_outcome.auto_expand_paths.len(), 2);
        assert!(handle.comparison.all_items_expanded());

        for path in &changes_outcome.auto_expand_paths {
            let loaded = handle
                .comparison
                .load_diff(&runner, path, false, &cancel)
                .await
                .expect("load_diff");
            assert!(loaded.is_some());
        }

        // 文件搜索生效时，只筛选与展开可见文件，不扰动未过滤提交缓存。
        handle
            .comparison
            .set_file_search(Some(HistoryFileSearchKind::FileName), "UI".to_owned());
        assert_eq!(handle.comparison.filtered_changes().len(), 1);
        assert_eq!(
            handle.comparison.filtered_changes()[0].path,
            "Sources/UIView.swift"
        );

        let collapsed = handle.comparison.expand_all(false);
        assert!(collapsed.is_empty());

        let expanded: HashSet<String> = handle.comparison.expanded_paths().into_iter().collect();
        assert_eq!(expanded, HashSet::from(["Sources/Core.swift".to_owned()]));

        // 按提交说明重载提交分页，应保留 `unfiltered_commits` 与已缓存单文件补丁。
        handle.comparison.reset_commits_for_reload();
        let filtered_query = HistoryQuerySpec {
            messages: vec!["alpha".to_owned()],
            ..HistoryQuerySpec::default()
        };

        let filtered_outcome = handle
            .comparison
            .load_commits(&runner, Some(filtered_query), &cancel)
            .await
            .expect("filtered load_commits");
        assert!(filtered_outcome.applied);
        assert_eq!(handle.comparison.snapshot().commit_count, 1);
        assert_eq!(handle.comparison.snapshot().unfiltered_commit_count, 2);
        assert!(handle.comparison.diff("Sources/UIView.swift").is_some());

        // 补丁选项重载应清空旧补丁并返回仍处于展开状态的可见路径。
        let to_reload = handle.comparison.reload_diffs();
        assert_eq!(to_reload, vec!["Sources/Core.swift".to_owned()]);
        assert!(handle.comparison.diff("Sources/UIView.swift").is_none());

        // 范围文件补全应命中变更集中的路径。
        let file_suggestions = handle
            .comparison
            .search_suggestions(&runner, HistorySearchConditionKind::File, "UIView", &cancel)
            .await;
        assert_eq!(file_suggestions.len(), 1);
        assert_eq!(file_suggestions[0].text, "Sources/UIView.swift");

        handle.comparison.close();
        assert!(!handle.comparison.is_active());
        assert_eq!(handle.comparison.snapshot().unfiltered_commit_count, 0);
    });

    handle.unsubscribe(sub_id);
    handle.close();
    core.close();

    let mut events = Vec::new();

    while let Ok(item) = rx.try_recv() {
        events.push(item);
    }

    assert!(!events.is_empty());
    assert!(events.iter().any(|(_, count)| *count == 2));
    assert!(events.iter().any(|(_, count)| *count == 1));
    assert_eq!(events.last().map(|(_, count)| *count), Some(0));
}

#[test]
fn suggestions_cache_lifecycle_immediate_cancellation_and_file_lazy_load() {
    let repo = TempGitRepo::new();
    repo.write_file("Sources/First.swift", b"1\n");
    repo.commit_all("first");
    repo.write_file("Sources/Second.swift", b"2\n");
    repo.commit_all("second");

    let runner = repo.runner();
    let engine = Arc::new(HistorySearchSuggestionsEngine::new());

    runtime().block_on(async {
        let head1 = git_output(&runner, &["rev-parse", "HEAD~1"]).await;
        let head2 = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // 发起贡献者预读取后，在首次请求 `.file` 条件前绝不创建文件清单槽位。
        engine.prepare_contributors(&runner, &head1);
        assert!(!engine.has_files_slot());

        let (contrib_cancel_1, files_cancel_1) = engine.slot_cancel_tokens();
        let contrib_token_1 = contrib_cancel_1.expect("contributors cancel token");
        assert!(files_cancel_1.is_none());

        // 切换到 `head2` 时，旧的贡献者读取令牌立即被取消。
        engine.update_head(Some(&runner), Some(&head2));
        assert!(contrib_token_1.is_cancelled());
        assert!(!engine.has_files_slot());

        // 验证 `close()` 立即取消在途的贡献者与文件清单读取令牌。
        let _ = engine
            .suggestions(
                HistorySearchConditionKind::File,
                "Second",
                &runner,
                &head2,
                &CancelToken::new(),
            )
            .await;
        assert!(engine.has_files_slot());

        let (contrib_token_2, files_token_2) = engine.slot_cancel_tokens();
        let contrib_token_2 = contrib_token_2.expect("head2 contributors token");
        let files_token_2 = files_token_2.expect("head2 files token");

        engine.close();
        assert!(contrib_token_2.is_cancelled());
        assert!(files_token_2.is_cancelled());
        assert!(!engine.has_files_slot());
    });

    // 在 Unix 上用计数 + FIFO 阻塞包装脚本确定性验证（零 sleep）：
    // 1. 同一 `(location, head)` 仅读取一次贡献者与一次文件清单；
    // 2. 切换 `HEAD` 或 `close()` 立即终止阻塞中的 Git 子进程。
    #[cfg(unix)]
    runtime().block_on(async {
        use std::os::unix::fs::PermissionsExt;

        use crate::git::LocalGitSettings;

        let head = git_output(&runner, &["rev-parse", "HEAD"]).await;
        let head_prev = git_output(&runner, &["rev-parse", "HEAD~1"]).await;

        let log_path = repo.path().join(".git/suggestions-calls.log");
        let wrapper_path = repo.path().join(".git/counting-git.sh");
        let real_git = repo.git_executable();

        let wrapper_script = format!(
            "#!/bin/sh\necho \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
            log_path.display(),
            real_git
        );
        std::fs::write(&wrapper_path, wrapper_script).expect("write counting wrapper");
        let mut perms = std::fs::metadata(&wrapper_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&wrapper_path, perms).unwrap();

        let counting_runtime = Arc::new(crate::git::GitRuntime::new());
        let counting_runner = GitRunner::new_local(repo.path_str(), counting_runtime)
            .with_fixed_settings(LocalGitSettings {
                git_executable: wrapper_path.to_string_lossy().into_owned(),
                ..LocalGitSettings::default()
            });

        let cached_engine = Arc::new(HistorySearchSuggestionsEngine::new());
        let cancel = CancelToken::new();

        // 首次读取贡献者前不读文件清单。
        let _ = cached_engine.contributors(&counting_runner, &head).await;
        let _ = cached_engine.contributors(&counting_runner, &head).await;
        let _ = cached_engine
            .suggestions(
                HistorySearchConditionKind::Author,
                "Spooky",
                &counting_runner,
                &head,
                &cancel,
            )
            .await;

        let log_before_file = std::fs::read_to_string(&log_path).expect("read call log");
        let contrib_calls = log_before_file
            .lines()
            .filter(|line| line.contains("--format=%aN%x00%aE%x00%cN%x00%cE"))
            .count();
        let ls_tree_before = log_before_file
            .lines()
            .filter(|line| line.contains("ls-tree"))
            .count();
        // `contributors_at` 仅发 1 条 `git log`，且重复请求命中缓存不再增。
        assert_eq!(contrib_calls, 1);
        assert_eq!(ls_tree_before, 0);

        // 首次请求 `.file` 后才调用一次 `ls-tree`，再次请求直接命中缓存。
        let first_files = cached_engine
            .suggestions(
                HistorySearchConditionKind::File,
                "Second",
                &counting_runner,
                &head,
                &cancel,
            )
            .await;
        assert_eq!(first_files.len(), 1);

        let second_files = cached_engine
            .suggestions(
                HistorySearchConditionKind::File,
                "First",
                &counting_runner,
                &head,
                &cancel,
            )
            .await;
        assert_eq!(second_files.len(), 1);

        let log_after_file = std::fs::read_to_string(&log_path).expect("read call log");
        let ls_tree_after = log_after_file
            .lines()
            .filter(|line| line.contains("ls-tree"))
            .count();
        assert_eq!(ls_tree_after, 1);

        // 验证阻塞中的子进程在切换 `HEAD` 与 `close()` 时立即中止（用命名管道内核阻塞，零轮询）。
        let fifo_path = repo.path().join(".git/blocking.fifo");
        let mkfifo_status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("mkfifo status");
        assert!(mkfifo_status.success());

        let blocking_script_path = repo.path().join(".git/blocking-git.sh");
        let blocking_script = format!(
            "#!/bin/sh\nread _unused < \"{}\"\n",
            fifo_path.display()
        );
        std::fs::write(&blocking_script_path, blocking_script).expect("write blocking script");
        let mut b_perms = std::fs::metadata(&blocking_script_path)
            .unwrap()
            .permissions();
        b_perms.set_mode(0o755);
        std::fs::set_permissions(&blocking_script_path, b_perms).unwrap();

        let blocking_runtime = Arc::new(crate::git::GitRuntime::new());
        let blocking_runner = GitRunner::new_local(repo.path_str(), blocking_runtime)
            .with_fixed_settings(LocalGitSettings {
                git_executable: blocking_script_path.to_string_lossy().into_owned(),
                ..LocalGitSettings::default()
            });

        let inflight_engine = Arc::new(HistorySearchSuggestionsEngine::new());
        let mut contrib_fut = std::pin::pin!(inflight_engine.contributors(&blocking_runner, &head));

        tokio::select! {
            biased;
            _ = &mut contrib_fut => panic!("blocking contributors request should wait before update_head"),
            _ = std::future::ready(()) => {}
        }

        let (inflight_contrib, _) = inflight_engine.slot_cancel_tokens();
        let inflight_contrib = inflight_contrib.expect("inflight contrib token");

        // 切换 HEAD 立即取消并唤醒等待者返回空结果，绝不阻塞等待。
        inflight_engine.update_head(Some(&counting_runner), Some(&head_prev));
        assert!(inflight_contrib.is_cancelled());
        let aborted_contrib = contrib_fut.await;
        assert!(aborted_contrib.authors.is_empty());

        // 文件清单阻塞读取在 `close()` 时同样立即取消并结束等待。
        let mut files_fut = std::pin::pin!(inflight_engine.files(&blocking_runner, &head_prev));

        tokio::select! {
            biased;
            _ = &mut files_fut => panic!("blocking files request should wait before close"),
            _ = std::future::ready(()) => {}
        }

        let (_, inflight_files) = inflight_engine.slot_cancel_tokens();
        let inflight_files = inflight_files.expect("inflight files cancel token");
        inflight_engine.close();
        assert!(inflight_files.is_cancelled());

        let aborted_files = files_fut.await;
        assert!(aborted_files.is_empty());
    });
}

#[test]
fn aux_engines_cover_tag_fallback_selector_paging_tree_reopen_and_rename_suggestions() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();

    runtime().block_on(async {
        let mut stream = String::new();

        for i in 0..60 {
            let msg = if i == 55 {
                format!("target special {i}")
            } else {
                format!("commit {i}")
            };
            let content = format!("content {i}\n");
            stream.push_str("commit refs/heads/main\n");
            stream.push_str(&format!("mark :{}\n", i + 1));
            stream.push_str(&format!(
                "committer Spooky Test <spooky@example.invalid> {} +0000\n",
                1_700_000_000 + (i as i64) * 60
            ));
            stream.push_str(&format!("data {}\n{msg}\n", msg.len()));

            if i > 0 {
                stream.push_str(&format!("from :{i}\n"));
            }

            stream.push_str(&format!(
                "M 100644 inline dir/file.txt\ndata {}\n{content}\n",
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
            .expect("fast-import");
        git_output(&runner, &["reset", "-q", "--hard"]).await;

        let head = git_output(&runner, &["rev-parse", "HEAD"]).await;
        let older = git_output(&runner, &["rev-parse", "HEAD~5"]).await;

        // 1. `CommitSignatureEngine` 标签失败回退 `CannotCheck`。
        let signatures = CommitSignatureEngine::new();
        assert!(
            signatures
                .verify_tag(&runner, "refs/tags/missing", &CancelToken::new())
                .await
                .is_none()
        );
        signatures.set_can_verify(true);
        let fallback_sig = signatures
            .verify_tag(&runner, "refs/tags/missing", &CancelToken::new())
            .await
            .expect("cannot check fallback");
        assert_eq!(fallback_sig.status, SignatureStatus::CannotCheck);

        // 2. `CommitSelectorEngine` 分页（60 条 > 50 条）与搜索高亮保留/回退首行。
        let selector = CommitSelectorEngine::new();
        selector.open(Some(head.clone()));
        let page1 = selector
            .reload(&runner, &CancelToken::new())
            .await
            .expect("selector page 1");
        assert!(page1.has_more);
        assert_eq!(selector.snapshot().commit_count, 50);

        let page2 = selector
            .load_next_page(&runner, &CancelToken::new())
            .await
            .expect("selector page 2");
        assert!(!page2.has_more);
        assert_eq!(selector.snapshot().commit_count, 60);

        // 选中 `older`，若仍在搜索结果中则保留高亮，否则回退首行。
        selector.set_highlighted_id(Some(older.clone()));
        assert!(selector.set_search_text("commit 5"));
        let kept = selector
            .reload(&runner, &CancelToken::new())
            .await
            .expect("kept highlight");
        assert_eq!(kept.highlighted_id.as_deref(), Some(older.as_str()));

        assert!(selector.set_search_text("target special 55"));
        let fallback = selector
            .reload(&runner, &CancelToken::new())
            .await
            .expect("fallback highlight");
        assert!(fallback.highlighted_id.is_some());
        assert_ne!(fallback.highlighted_id.as_deref(), Some(older.as_str()));

        // 3. `CommitTreeEngine` 失败重试 `reopen` 与延迟目录结果丢弃。
        let tree = CommitTreeEngine::new();
        let bad_tree = "0000000000000000000000000000000000000000";
        let failed = tree
            .open(&runner, &head, bad_tree, &CancelToken::new())
            .await;
        assert!(failed.is_err());

        let valid_tree = git_output(&runner, &["rev-parse", "HEAD^{tree}"]).await;
        let reopened = tree
            .reopen(&runner, &head, &valid_tree, &CancelToken::new())
            .await
            .expect("reopen should succeed");
        assert!(reopened);
        assert_eq!(tree.rows().len(), 1);

        let dir_entry = tree.rows()[0].entry.clone();
        let stale_toggle = tree.begin_toggle(&dir_entry).expect("dir toggle ticket");
        // 切走提交后迟到子条目不得污染新树。
        let _ = tree.begin_open(&older, &valid_tree).expect("switch commit");
        assert!(!tree.apply_entries(&stale_toggle, Vec::new()));

        // 4. `RevisionComparisonEngine` 范围独立贡献者与重命名新旧路径补全。
        git_output(&runner, &["mv", "dir/file.txt", "dir/renamed.txt"]).await;
        git_output(&runner, &["commit", "-qm", "rename file"]).await;
        let renamed_head = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let comparison = Arc::new(RevisionComparisonEngine::new(Arc::new(
            InMemoryPersistence::default(),
        )));
        comparison.open(
            ComparisonSide {
                id: head.clone(),
                title: "before".to_owned(),
            },
            ComparisonSide {
                id: renamed_head,
                title: "after".to_owned(),
            },
        );

        let ch = comparison
            .load_changes(&runner, &CancelToken::new())
            .await
            .expect("comparison changes");
        assert_eq!(ch.changes.len(), 1);

        let old_path_suggestions = comparison
            .search_suggestions(
                &runner,
                HistorySearchConditionKind::File,
                "file.txt",
                &CancelToken::new(),
            )
            .await;
        assert_eq!(old_path_suggestions.len(), 1);
        assert_eq!(old_path_suggestions[0].text, "dir/file.txt");

        let author_suggestions = comparison
            .search_suggestions(
                &runner,
                HistorySearchConditionKind::Author,
                "Tester",
                &CancelToken::new(),
            )
            .await;
        assert_eq!(author_suggestions.len(), 1);
    });
}
