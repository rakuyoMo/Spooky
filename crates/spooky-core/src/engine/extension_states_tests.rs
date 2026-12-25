//! 扩展视图无头状态机单元测试（储藏、引用日志、子模块、工作树与句柄生命周期联动，零墙钟等待）。

use std::sync::Arc;

use tokio::sync::mpsc;

use crate::git::GitRunner;
use crate::git::test_support::{TempGitRepo, strip_windows_verbatim_prefix};
use crate::history::reflog::{REFLOG_RECORD_STRIDE, RepositoryReflog};
use crate::references::worktrees::Worktree;
use crate::runtime::{CancelToken, runtime};
use crate::stash::StashEntry;

use super::CoreEngine;
use super::extension_states::{
    CompactReflogStore, REFLOG_PAGE_SIZE, ReflogStateEngine, StashSelectionId, StashStateEngine,
    SubmoduleStateEngine, WorktreeStateEngine, stash_selection_after_refresh,
};
use super::history_state::HISTORY_AUTO_EXPAND_KEY;
use super::ports::{InMemoryPersistence, PersistencePort};
use super::repository_handle::RepositoryEngineEvent;
use super::wire::EngineRepositoryLocation;

/// 在异步测试上下文中执行简短 Git 命令并去空白返回标准输出。
async fn git_output(runner: &GitRunner, args: &[&str]) -> String {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let bytes = runner
        .run(&owned, None, CancelToken::new())
        .await
        .expect("git command should succeed");

    String::from_utf8_lossy(&bytes).trim().to_owned()
}

/// 构造测试用储藏条目。
fn make_stash(index: usize, id: &str, subject: &str) -> StashEntry {
    StashEntry {
        index,
        id: id.to_owned(),
        parents: vec!["base".to_owned()],
        date_unix: 1_700_000_000,
        subject: subject.to_owned(),
    }
}

#[test]
fn stash_duplicate_hash_selection_migration_and_filtering() {
    let id_zero_a = StashSelectionId::new(0, "A");
    let id_two_a = StashSelectionId::new(2, "A");
    let id_one_b = StashSelectionId::new(1, "B");

    let previous = vec![
        make_stash(0, "A", "On main: A"),
        make_stash(1, "B", "On main: B"),
        make_stash(2, "A", "On main: A"),
    ];

    // 顶部新增 C：2:A 迁移到 3:A，{0:A, 2:A} 迁移到 {1:A, 3:A}。
    let added_top = vec![
        make_stash(0, "C", "On main: C"),
        make_stash(1, "A", "On main: A"),
        make_stash(2, "B", "On main: B"),
        make_stash(3, "A", "On main: A"),
    ];

    assert_eq!(
        stash_selection_after_refresh(std::slice::from_ref(&id_two_a), &previous, &added_top),
        vec![StashSelectionId::new(3, "A")]
    );
    assert_eq!(
        stash_selection_after_refresh(
            &[id_zero_a.clone(), id_two_a.clone()],
            &previous,
            &added_top
        ),
        vec![StashSelectionId::new(1, "A"), StashSelectionId::new(3, "A")]
    );

    // 删除 0:A：原选中 0:A 回退到 0:B，原选中 2:A 保留为 1:A。
    let dropped_first = vec![
        make_stash(0, "B", "On main: B"),
        make_stash(1, "A", "On main: A"),
    ];

    assert_eq!(
        stash_selection_after_refresh(std::slice::from_ref(&id_zero_a), &previous, &dropped_first),
        vec![StashSelectionId::new(0, "B")]
    );
    assert_eq!(
        stash_selection_after_refresh(std::slice::from_ref(&id_two_a), &previous, &dropped_first),
        vec![StashSelectionId::new(1, "A")]
    );

    // 删除 2:A：原选中 2:A 回退到 1:B，原选中 0:A 保留为 0:A。
    let dropped_last = vec![
        make_stash(0, "A", "On main: A"),
        make_stash(1, "B", "On main: B"),
    ];

    assert_eq!(
        stash_selection_after_refresh(std::slice::from_ref(&id_two_a), &previous, &dropped_last),
        vec![id_one_b]
    );
    assert_eq!(
        stash_selection_after_refresh(std::slice::from_ref(&id_zero_a), &previous, &dropped_last),
        vec![id_zero_a.clone()]
    );

    // 删除 1:B：原选中 2:A 保留为 1:A。
    let dropped_middle = vec![
        make_stash(0, "A", "On main: A"),
        make_stash(1, "A", "On main: A"),
    ];

    assert_eq!(
        stash_selection_after_refresh(std::slice::from_ref(&id_two_a), &previous, &dropped_middle),
        vec![StashSelectionId::new(1, "A")]
    );

    // 空列表清空选择；首次加载前已有匹配选择时直接保留。
    assert!(stash_selection_after_refresh(&[id_zero_a], &previous, &[]).is_empty());
    assert_eq!(
        stash_selection_after_refresh(std::slice::from_ref(&id_two_a), &[], &previous),
        vec![id_two_a]
    );
}

#[test]
fn stash_refresh_changes_auto_expand_and_stale_discard() {
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();

        std::fs::write(repo.path().join("tracked.txt"), "base\n").expect("write base");
        git_output(&runner, &["add", "--all"]).await;
        git_output(&runner, &["commit", "-qm", "root"]).await;

        std::fs::write(repo.path().join("tracked.txt"), "stash 1\n").expect("write s1");
        std::fs::write(repo.path().join("extra.txt"), "untracked 1\n").expect("write u1");
        git_output(&runner, &["stash", "push", "-u", "-m", "Café One"]).await;

        std::fs::write(repo.path().join("tracked.txt"), "stash 2\n").expect("write s2");
        git_output(&runner, &["stash", "push", "-m", "Second"]).await;

        let persistence = Arc::new(InMemoryPersistence::default());
        persistence.set_integer(HISTORY_AUTO_EXPAND_KEY, 5);
        let engine = StashStateEngine::new(persistence);

        // 单飞守卫：刷新期间再次请求返回 `None`。
        let ticket1 = engine.begin_refresh().expect("first refresh ticket");
        assert!(engine.begin_refresh().is_none());

        let outcome = engine
            .execute_refresh(&runner, &ticket1, &CancelToken::new())
            .await
            .expect("refresh succeeds");

        assert!(outcome.applied);
        assert_eq!(outcome.entries.len(), 2);
        assert_eq!(outcome.selected_ids.len(), 1);
        assert_eq!(outcome.selected_ids[0].index, 0);

        // 变音符号与大小写不敏感过滤。
        assert_eq!(engine.filtered("cafe").len(), 1);
        assert_eq!(engine.filtered("   ").len(), 2);

        // 选中序号 1（包含两个文件）并验证自动展开阈值。
        let second_id = StashSelectionId::from_entry(&outcome.entries[1]);
        assert!(engine.set_selected_ids(vec![second_id.clone()]));

        let changes_ticket = engine
            .begin_load_changes()
            .expect("changes ticket should exist");
        let changes_outcome = engine
            .execute_load_changes(&runner, &changes_ticket, &CancelToken::new())
            .await
            .expect("changes load succeeds");

        assert!(changes_outcome.applied);
        assert_eq!(changes_outcome.changes.len(), 2);
        assert_eq!(changes_outcome.auto_expand_paths.len(), 2);
        assert!(engine.all_items_expanded());

        // 切到序号 0 后，旧序号 1 的迟到变更清单必须丢弃。
        let first_id = StashSelectionId::from_entry(&outcome.entries[0]);
        let late_ticket = engine
            .begin_load_changes()
            .expect("prepare late ticket for current selection");
        assert!(engine.set_selected_ids(vec![first_id]));

        let late_outcome = engine
            .execute_load_changes(&runner, &late_ticket, &CancelToken::new())
            .await
            .expect("late outcome should return stale cleanly");
        assert!(!late_outcome.applied);
        assert!(engine.snapshot().changes.is_empty());

        // 验证单文件补丁加载（包含已跟踪文件）。
        let first_changes_ticket = engine.begin_load_changes().expect("changes for 0");
        let first_changes = engine
            .execute_load_changes(&runner, &first_changes_ticket, &CancelToken::new())
            .await
            .expect("changes for 0");
        assert_eq!(first_changes.changes.len(), 1);

        let diff_ticket = engine
            .begin_load_diff("tracked.txt", false)
            .expect("diff ticket");
        let diff_outcome = engine
            .execute_load_diff(&runner, &diff_ticket, &CancelToken::new())
            .await
            .expect("diff loads");
        assert!(diff_outcome.applied);
        assert!(engine.cached_diff("tracked.txt").is_some());

        engine.close();
        assert!(engine.entries().is_empty());
        assert!(!engine.snapshot().is_loaded);
    });
}

#[test]
fn reflog_compact_store_slicing_paging_and_triple_selection_recovery() {
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();

        // 创建 35 条提交，确保超过 `REFLOG_PAGE_SIZE = 30` 触发分页与 `has_more`。
        for i in 0..35 {
            std::fs::write(repo.path().join("f.txt"), format!("v{i}\n")).expect("write");
            git_output(&runner, &["add", "f.txt"]).await;
            git_output(&runner, &["commit", "-qm", &format!("step {i}")]).await;
        }

        // 先验证 `CompactReflogStore` 104 字节紧凑缓冲切片与偏移重定位。
        let service = RepositoryReflog::new(runner.clone());
        let page0 = service
            .page_raw("HEAD", "", 0, 10, CancelToken::new())
            .await
            .expect("page0 raw");
        let page1 = service
            .page_raw("HEAD", "", 10, 10, CancelToken::new())
            .await
            .expect("page1 raw");

        let mut store = CompactReflogStore::new();
        store.replace_raw(page0);
        store.append_raw(page1);
        assert_eq!(store.len(), 20);

        let slice = store.slice_raw(5, 7, true);
        assert_eq!(slice.records.len(), 7 * REFLOG_RECORD_STRIDE);
        assert!(slice.has_more);

        let mut restored_store = CompactReflogStore::new();
        restored_store.replace_raw(slice);
        assert_eq!(restored_store.len(), 7);
        assert_eq!(
            restored_store.entry_at(0).expect("entry 0").id,
            store.entry_at(5).expect("entry 5").id
        );
        assert_eq!(
            restored_store.entry_at(6).expect("entry 6").commit.id,
            store.entry_at(11).expect("entry 11").commit.id
        );

        // 验证 `ReflogStateEngine` 首屏 30 条、续载第 2 页与三元组选区找回。
        let persistence = Arc::new(InMemoryPersistence::default());
        let engine = ReflogStateEngine::new(persistence);
        let location = EngineRepositoryLocation::Local {
            path: repo.path().to_string_lossy().into_owned(),
        };

        let reload_ticket = engine.open_or_reload(location);
        assert_eq!(reload_ticket.limit, REFLOG_PAGE_SIZE);

        let first_outcome = engine
            .execute_page(&runner, &reload_ticket, &CancelToken::new())
            .await
            .expect("first reflog page");
        assert!(first_outcome.applied);
        assert!(first_outcome.has_more);
        assert_eq!(first_outcome.selected_id, Some(0));
        assert!(first_outcome.should_refresh_detail);
        assert_eq!(engine.snapshot().entry_count, REFLOG_PAGE_SIZE);

        // 续载下一页，仅返回增量切片并追加到缓冲。
        let next_ticket = engine.load_next_page().expect("next page ticket");
        let next_outcome = engine
            .execute_page(&runner, &next_ticket, &CancelToken::new())
            .await
            .expect("next page");
        assert!(next_outcome.applied);
        assert!(!next_outcome.is_reload);
        assert!(!next_outcome.has_more);
        assert_eq!(next_outcome.page.records.len() / REFLOG_RECORD_STRIDE, 5);
        assert_eq!(engine.snapshot().entry_count, 35);

        // 选中第 2 行并在新增一次提交后重读，应按 `(commit_id, date, message)` 三元组找回原记录（行号后移到 3）。
        let (_, selected_commit) = engine.set_selected_id(Some(2));
        let target_commit_id = selected_commit.expect("commit at 2").id;
        let expected_msg = engine.selected_entry().expect("entry 2").message;

        std::fs::write(repo.path().join("f.txt"), "new-head\n").expect("write");
        git_output(&runner, &["commit", "-qam", "extra commit"]).await;

        let reload_after_commit = engine.reload();
        assert!(reload_after_commit.limit > REFLOG_PAGE_SIZE);

        let reload_outcome = engine
            .execute_page(&runner, &reload_after_commit, &CancelToken::new())
            .await
            .expect("reload after commit");
        assert!(reload_outcome.applied);
        assert_eq!(reload_outcome.selected_id, Some(3));
        assert_eq!(
            reload_outcome.selected_commit.expect("commit").id,
            target_commit_id
        );
        assert_eq!(
            engine.selected_entry().expect("entry").message,
            expected_msg
        );

        // 搜索过滤与切换引用。
        let search_ticket = engine.search("  step 10  ").expect("search ticket");
        let search_outcome = engine
            .execute_page(&runner, &search_ticket, &CancelToken::new())
            .await
            .expect("search");
        assert!(search_outcome.applied);
        assert!(engine.snapshot().entry_count >= 1);

        let branch_ticket = engine
            .show_reference("refs/heads/main".to_owned())
            .expect("branch ticket");
        let branch_outcome = engine
            .execute_page(&runner, &branch_ticket, &CancelToken::new())
            .await
            .expect("branch reflog");
        assert!(branch_outcome.applied);
        assert_eq!(engine.snapshot().reference, "refs/heads/main");
    });
}

#[test]
fn submodule_single_flight_partial_failure_degradation_and_reset() {
    runtime().block_on(async {
        let parent_repo = TempGitRepo::new();
        let parent_runner = parent_repo.runner();
        std::fs::write(parent_repo.path().join("root.txt"), "root\n").expect("write root");
        git_output(&parent_runner, &["add", "root.txt"]).await;
        git_output(&parent_runner, &["commit", "-qm", "root"]).await;

        let upstream = TempGitRepo::new();
        let upstream_runner = upstream.runner();
        std::fs::write(upstream.path().join("lib.txt"), "lib\n").expect("write lib");
        git_output(&upstream_runner, &["add", "lib.txt"]).await;
        git_output(&upstream_runner, &["commit", "-qm", "lib"]).await;

        let upstream_path = strip_windows_verbatim_prefix(upstream.path())
            .to_string_lossy()
            .replace('\\', "/");

        // 添加一个已检出子模块和一个指向不存在路径导致未初始化的子模块（验证单个子模块概览不影响整表）。
        git_output(
            &parent_runner,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &upstream_path,
                "deps/ok",
            ],
        )
        .await;
        git_output(&parent_runner, &["commit", "-qm", "add ok submodule"]).await;

        // 破坏 `.gitmodules` 里未初始化条目的共享配置（缺指针）以验证配置不完整条目仍保留在列表中。
        let gitmodules_path = parent_repo.path().join(".gitmodules");
        let mut gm = std::fs::read_to_string(&gitmodules_path).expect("read .gitmodules");
        gm.push_str("\n[submodule \"deps/broken\"]\n\tpath = deps/broken\n\turl = /nonexistent\n");
        std::fs::write(&gitmodules_path, gm).expect("write .gitmodules");

        let engine = SubmoduleStateEngine::new();
        let ticket = engine.begin_refresh().expect("first ticket");
        assert!(engine.begin_refresh().is_none());

        let outcome = engine
            .execute_refresh(&parent_runner, &ticket, &CancelToken::new())
            .await
            .expect("submodule refresh succeeds");

        assert!(outcome.applied);
        assert_eq!(outcome.items.len(), 2);
        assert!(outcome.superproject.is_none());
        assert!(outcome.summaries.contains_key("deps/ok"));
        assert!(!outcome.summaries.contains_key("deps/broken"));
        assert!(outcome.revisions.contains_key("deps/ok"));
        assert_eq!(engine.initialized().len(), 1);

        assert!(engine.set_selected_path(Some("deps/ok".to_owned())));
        assert_eq!(
            engine.selected().expect("selected").path,
            "deps/ok".to_owned()
        );

        engine.suspend();
        assert!(engine.begin_refresh().is_some());

        engine.close();
        assert!(engine.items().is_empty());
        assert!(!engine.snapshot().is_loaded);
    });
}

#[test]
fn worktree_others_of_branch_map_and_handle_events() {
    let items = vec![
        Worktree {
            path: "/repo/main".to_owned(),
            head: Some("1111".to_owned()),
            branch: Some("refs/heads/main".to_owned()),
            is_main: true,
            is_current: true,
            is_bare: false,
            lock_reason: None,
            prunable_reason: None,
        },
        Worktree {
            path: "/repo/bare".to_owned(),
            head: None,
            branch: None,
            is_main: false,
            is_current: false,
            is_bare: true,
            lock_reason: None,
            prunable_reason: None,
        },
        Worktree {
            path: "/repo/wt-10".to_owned(),
            head: Some("2222".to_owned()),
            branch: Some("refs/heads/feat".to_owned()),
            is_main: false,
            is_current: false,
            is_bare: false,
            lock_reason: None,
            prunable_reason: None,
        },
        Worktree {
            path: "/repo/wt-2".to_owned(),
            head: Some("3333".to_owned()),
            branch: Some("refs/heads/feat".to_owned()),
            is_main: false,
            is_current: false,
            is_bare: false,
            lock_reason: None,
            prunable_reason: None,
        },
    ];

    let others = WorktreeStateEngine::others_of(&items);
    assert_eq!(
        others.iter().map(|w| w.path.as_str()).collect::<Vec<_>>(),
        vec!["/repo/wt-2", "/repo/wt-10"]
    );

    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        std::fs::write(repo.path().join("a.txt"), "a\n").expect("write");
        git_output(&runner, &["add", "a.txt"]).await;
        git_output(&runner, &["commit", "-qm", "root"]).await;

        let wt_holder = TempGitRepo::new();
        let wt_path = wt_holder.path().join("side");
        let wt_path_str = strip_windows_verbatim_prefix(&wt_path)
            .to_string_lossy()
            .replace('\\', "/");
        git_output(
            &runner,
            &["worktree", "add", "-q", "-b", "side", &wt_path_str],
        )
        .await;

        let core = CoreEngine::in_memory();
        let handle = core.open_repository_handle();
        let location = EngineRepositoryLocation::Local {
            path: repo.path().to_string_lossy().into_owned(),
        };

        let (tx, mut rx) = mpsc::unbounded_channel();
        handle.subscribe(Arc::new(move |event| {
            let _ = tx.send(event);
        }));

        handle.open(location.clone());

        let wt_ticket = handle.worktrees.begin_refresh().expect("wt ticket");
        assert!(handle.worktrees.begin_refresh().is_none());

        let wt_outcome = handle
            .worktrees
            .execute_refresh(&runner, &wt_ticket, &CancelToken::new())
            .await
            .expect("wt refresh");
        assert!(wt_outcome.applied);
        assert_eq!(handle.worktrees.others().len(), 1);
        assert!(
            handle
                .worktrees
                .branch_worktrees()
                .contains_key("refs/heads/side")
        );

        let stash_ticket = handle.stashes.begin_refresh().expect("stash ticket");
        let _ = handle
            .stashes
            .execute_refresh(&runner, &stash_ticket, &CancelToken::new())
            .await
            .expect("stash refresh");

        let reflog_ticket = handle.reflog.open_or_reload(location);
        let _ = handle
            .reflog
            .execute_page(&runner, &reflog_ticket, &CancelToken::new())
            .await
            .expect("reflog refresh");

        let sub_ticket = handle.submodules.begin_refresh().expect("sub ticket");
        let _ = handle
            .submodules
            .execute_refresh(&runner, &sub_ticket, &CancelToken::new())
            .await
            .expect("sub refresh");

        handle.suspend_reads_for_writing();
        assert!(handle.stashes.begin_refresh().is_some());
        assert!(handle.submodules.begin_refresh().is_some());
        assert!(handle.worktrees.begin_refresh().is_some());

        handle.close();

        let mut saw_stash = false;
        let mut saw_reflog = false;
        let mut saw_submodule = false;
        let mut saw_worktree = false;

        while let Ok(event) = rx.try_recv() {
            match event {
                RepositoryEngineEvent::StashesUpdated { .. } => saw_stash = true,
                RepositoryEngineEvent::ReflogUpdated { .. } => saw_reflog = true,
                RepositoryEngineEvent::SubmodulesUpdated { .. } => saw_submodule = true,
                RepositoryEngineEvent::WorktreesUpdated { .. } => saw_worktree = true,
                _ => {}
            }
        }

        assert!(saw_stash);
        assert!(saw_reflog);
        assert!(saw_submodule);
        assert!(saw_worktree);
    });
}

#[test]
fn extension_engines_two_phase_interleaving_and_reload_diffs_contracts() {
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();

        std::fs::write(repo.path().join("tracked.txt"), "base\n").expect("write base");
        git_output(&runner, &["add", "tracked.txt"]).await;
        git_output(&runner, &["commit", "-qm", "root"]).await;

        std::fs::write(repo.path().join("tracked.txt"), "modified\n").expect("write mod");
        git_output(&runner, &["stash", "push", "-m", "WIP"]).await;

        let persistence = Arc::new(InMemoryPersistence::default());
        persistence.set_integer(HISTORY_AUTO_EXPAND_KEY, 5);
        let stash_engine =
            StashStateEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>);

        // Stash 两阶段读取 + `suspend()` 拦截迟到提交。
        let stash_ticket = stash_engine.begin_refresh().expect("stash refresh");
        let stash_prepared = stash_engine
            .prepare_refresh_read(&runner, &stash_ticket, &CancelToken::new())
            .await
            .expect("stash prepare");
        stash_engine.suspend();
        let stale_stash = stash_engine.commit_refresh_read(&stash_ticket, &stash_prepared, false);
        assert!(!stale_stash.applied);
        assert!(stash_engine.entries().is_empty());

        let stash_ticket2 = stash_engine.begin_refresh().expect("stash refresh 2");
        let stash_prepared2 = stash_engine
            .prepare_refresh_read(&runner, &stash_ticket2, &CancelToken::new())
            .await
            .expect("stash prepare 2");
        let applied_stash =
            stash_engine.commit_refresh_read(&stash_ticket2, &stash_prepared2, false);
        assert!(applied_stash.applied);
        assert_eq!(applied_stash.entries.len(), 1);

        let changes_ticket = stash_engine.begin_load_changes().expect("changes ticket");
        let changes_prepared = stash_engine
            .prepare_changes_read(&runner, &changes_ticket, &CancelToken::new())
            .await
            .expect("changes prepare");
        let changes_out =
            stash_engine.commit_changes_read(&changes_ticket, &changes_prepared, false);
        assert!(changes_out.applied);
        assert_eq!(changes_out.auto_expand_paths, vec!["tracked.txt"]);

        let diff_ticket = stash_engine
            .begin_load_diff("tracked.txt", false)
            .expect("diff ticket");
        let diff_prepared = stash_engine
            .prepare_diff_read(&runner, &diff_ticket, &CancelToken::new())
            .await
            .expect("diff prepare");
        let diff_out = stash_engine.commit_diff_read(&diff_ticket, &diff_prepared, false);
        assert!(diff_out.applied);
        assert_eq!(stash_engine.reload_diffs(), vec!["tracked.txt".to_owned()]);
        assert!(stash_engine.cached_diff("tracked.txt").is_none());

        // Reflog 两阶段读取与切片读取。
        let reflog_engine = ReflogStateEngine::new(persistence);
        let location = EngineRepositoryLocation::Local {
            path: repo.path().to_string_lossy().into_owned(),
        };
        let reflog_ticket = reflog_engine.open_or_reload(location);
        let reflog_prepared = reflog_engine
            .prepare_page_read(&runner, &reflog_ticket, &CancelToken::new())
            .await
            .expect("reflog prepare");
        let reflog_out = reflog_engine.commit_page_read(&reflog_ticket, &reflog_prepared, false);
        assert!(reflog_out.applied);
        assert_eq!(
            reflog_engine.entries_slice(0, 10).records.len() / REFLOG_RECORD_STRIDE,
            reflog_engine.snapshot().entry_count
        );

        reflog_engine.suspend();
        reflog_engine.close();
        assert_eq!(reflog_engine.snapshot().entry_count, 0);

        // Submodule 与 Worktree 两阶段读取 + `suspend()` 拦截迟到提交。
        let sub_engine = SubmoduleStateEngine::new();
        let sub_ticket = sub_engine.begin_refresh().expect("sub ticket");
        let sub_prepared = sub_engine
            .prepare_refresh_read(&runner, &sub_ticket, &CancelToken::new())
            .await
            .expect("sub prepare");
        let sub_out = sub_engine.commit_refresh_read(&sub_ticket, &sub_prepared, false);
        assert!(sub_out.applied);
        assert!(sub_engine.snapshot().is_loaded);

        let wt_engine = WorktreeStateEngine::new();
        let wt_ticket = wt_engine.begin_refresh().expect("wt ticket");
        let wt_prepared = wt_engine
            .prepare_refresh_read(&runner, &wt_ticket, &CancelToken::new())
            .await
            .expect("wt prepare");
        wt_engine.suspend();
        let stale_wt = wt_engine.commit_refresh_read(&wt_ticket, &wt_prepared, false);
        assert!(!stale_wt.applied);
        assert!(wt_engine.items().is_empty());
    });
}
