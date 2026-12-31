//! `HistoryStateEngine` 与 `CommitGraph` 平面编码 / `CompactHistoryStore::parents_at` 无头单元测试（零真实延时）。

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::git::GitRunner;
use crate::git::test_support::TempGitRepo;
use crate::history::{
    CommitFileChange, CommitGraph, CommitGraphRow, CommitGraphSegment, HistoryQuerySpec,
    encode_graph_rows_packed,
};
use crate::runtime::{CancelToken, runtime};
use crate::working_copy::BranchStatus;

use super::CoreEngine;
use super::history_state::compare_lookup::HistoryPageLookupOutcome;
use super::history_state::{
    COMMIT_FLAG_PARENT, COMMIT_FLAG_UNPULLED, COMMIT_FLAG_UNPUSHED, HISTORY_AUTO_EXPAND_KEY,
    HISTORY_COMPARES_BRANCHES_KEY, HISTORY_COUNT_LIMIT, HISTORY_SLOW_LOOKUP_THRESHOLD,
    HistoryContinueLookupAction, HistoryLookupCheckAction, HistoryLookupPositionOutcome,
    HistoryStateEngine,
};
use super::history_suggestions::HistoryFileSearchKind;
use super::ports::{InMemoryPersistence, PersistencePort};
use super::repository_handle::RepositoryEngineEvent;

/// 在异步测试上下文中通过 `GitRunner` 执行简短 Git 命令并返回去空白的标准输出。
async fn git_output(runner: &GitRunner, args: &[&str]) -> String {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let bytes = runner
        .run(&owned, None, CancelToken::new())
        .await
        .expect("git command should succeed");

    String::from_utf8_lossy(&bytes).trim().to_owned()
}

/// 生成带 `N` 条顺序提交的临时仓库及执行器。
async fn init_linear_repo(count: usize) -> (TempGitRepo, GitRunner, Vec<String>) {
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
fn graph_append_slices_and_packed_encoding_match_layout() {
    let mut graph_a = CommitGraph::new();
    let mut graph_b = CommitGraph::new();

    let c3 = "3333333333333333333333333333333333333333";
    let c2 = "2222222222222222222222222222222222222222";
    let c1 = "1111111111111111111111111111111111111111";

    let row_a = graph_a.append(c3, &[c2.to_owned(), c1.to_owned()], false);
    let row_b = graph_b.append_slices(c3, &[c2, c1], false);
    assert_eq!(row_a, row_b);

    let packed = encode_graph_rows_packed(&[CommitGraphRow {
        column: 2,
        segments: vec![
            CommitGraphSegment {
                line: 4,
                start: 1,
                end: 2,
                starts_at_commit: true,
                ends_at_commit: false,
            },
            CommitGraphSegment {
                line: 7,
                start: 2,
                end: 0,
                starts_at_commit: false,
                ends_at_commit: true,
            },
        ],
    }]);

    // 1 行头 (8B) + 2 条线段 (32B) = 40 字节。
    assert_eq!(packed.len(), 40);
    assert_eq!(u32::from_le_bytes(packed[0..4].try_into().unwrap()), 2);
    assert_eq!(u32::from_le_bytes(packed[4..8].try_into().unwrap()), 2);

    // 第 1 条线段：line=4, start=1, end=2, flags=1。
    assert_eq!(u32::from_le_bytes(packed[8..12].try_into().unwrap()), 4);
    assert_eq!(u32::from_le_bytes(packed[12..16].try_into().unwrap()), 1);
    assert_eq!(u32::from_le_bytes(packed[16..20].try_into().unwrap()), 2);
    assert_eq!(u32::from_le_bytes(packed[20..24].try_into().unwrap()), 1);

    // 第 2 条线段：line=7, start=2, end=0, flags=2。
    assert_eq!(u32::from_le_bytes(packed[24..28].try_into().unwrap()), 7);
    assert_eq!(u32::from_le_bytes(packed[28..32].try_into().unwrap()), 2);
    assert_eq!(u32::from_le_bytes(packed[32..36].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(packed[36..40].try_into().unwrap()), 2);
}

#[test]
fn reference_refresh_coalesces_pending_and_clears_on_suspend() {
    let persistence = Arc::new(InMemoryPersistence::default());
    let engine = HistoryStateEngine::new(persistence);

    let s1 = BranchStatus {
        head: Some("main".to_owned()),
        oid: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()),
        ..BranchStatus::default()
    };
    let s2 = BranchStatus {
        head: Some("main".to_owned()),
        oid: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned()),
        ..BranchStatus::default()
    };
    let s3 = BranchStatus {
        head: Some("feat".to_owned()),
        oid: Some("cccccccccccccccccccccccccccccccccccccccc".to_owned()),
        ..BranchStatus::default()
    };

    let t1 = engine
        .begin_reference_refresh(s1, false, false)
        .expect("first refresh should start");

    // 飞行中收到的两次刷新合并保留最新状态并将 reload / records 按 OR 累加。
    assert!(engine.begin_reference_refresh(s2, true, false).is_none());
    assert!(
        engine
            .begin_reference_refresh(s3.clone(), false, true)
            .is_none()
    );

    let t2 = engine
        .finish_reference_refresh(t1.generation)
        .expect("pending refresh should be popped");
    assert_eq!(t2.branch_status, s3);
    assert!(t2.records);

    // `suspend` 应作废飞行中刷新及后续补刷请求。
    assert!(
        engine
            .begin_reference_refresh(s3.clone(), false, false)
            .is_none()
    );
    engine.suspend();
    assert!(engine.finish_reference_refresh(t2.generation).is_none());
}

#[test]
fn restore_vanished_references_and_scope_memory_round_trip() {
    runtime().block_on(async {
        let (_repo, runner, ids) = init_linear_repo(5).await;
        let persistence = Arc::new(InMemoryPersistence::default());
        let engine = HistoryStateEngine::new(persistence);

        git_output(&runner, &["branch", "gone"]).await;
        let ticket = engine
            .begin_reference_refresh(
                BranchStatus {
                    head: Some("main".to_owned()),
                    oid: Some(ids[0].clone()),
                    ..BranchStatus::default()
                },
                false,
                true,
            )
            .expect("refresh ticket");

        let read = engine
            .execute_reference_refresh(&runner, &ticket, &CancelToken::new())
            .await
            .expect("reference refresh should succeed");
        assert!(read.outcome.applied);
        assert!(engine.finish_reference_refresh(ticket.generation).is_none());

        // 切到 `refs/heads/gone` 并选中提交，切回全部历史再切回时应记住选区与滚动偏移。
        let gone_set: HashSet<String> = ["refs/heads/gone".to_owned()].into_iter().collect();
        let sel = engine.select_references(gone_set.clone());
        assert!(sel.changed);
        assert_eq!(sel.pending_scroll, Some(0.0));

        let picked: HashSet<String> = [ids[1].clone()].into_iter().collect();
        assert!(engine.set_selected_ids(picked.clone()));
        engine.remember_scroll(240.5, &gone_set);

        let all_sel = engine.select_references(HashSet::new());
        assert!(all_sel.selected_ids.is_empty());

        let back = engine.select_references(gone_set.clone());
        assert_eq!(back.selected_ids, vec![ids[1].clone()]);
        assert_eq!(back.pending_scroll, Some(240.5));

        // 删除 `gone` 并再次刷新：消失引用应被自动剔除并退回全部历史。
        git_output(&runner, &["branch", "-q", "-D", "gone"]).await;
        let ticket2 = engine
            .begin_reference_refresh(
                BranchStatus {
                    head: Some("main".to_owned()),
                    oid: Some(ids[0].clone()),
                    ..BranchStatus::default()
                },
                false,
                true,
            )
            .expect("refresh ticket 2");

        let read2 = engine
            .execute_reference_refresh(&runner, &ticket2, &CancelToken::new())
            .await
            .expect("refresh 2 should succeed");
        assert!(read2.outcome.selected_references_changed);
        assert!(read2.outcome.selected_references.is_empty());
        assert!(
            engine
                .finish_reference_refresh(ticket2.generation)
                .is_none()
        );

        // 测试 `restore` 对已不存在引用的单次失败校验。
        let missing_set: HashSet<String> = ["refs/heads/never".to_owned()].into_iter().collect();
        let restored = engine.restore(missing_set, picked);
        assert_eq!(restored.pending_scroll, None);

        let ticket3 = engine
            .begin_reference_refresh(
                BranchStatus {
                    head: Some("main".to_owned()),
                    oid: Some(ids[0].clone()),
                    ..BranchStatus::default()
                },
                false,
                true,
            )
            .expect("refresh ticket 3");
        let read3 = engine
            .execute_reference_refresh(&runner, &ticket3, &CancelToken::new())
            .await
            .expect("refresh 3 should succeed");
        assert!(read3.outcome.restore_failed);
        assert!(read3.outcome.selected_references.is_empty());
    });
}

#[test]
fn refreshing_reload_keeps_commits_and_unchanged_details() {
    runtime().block_on(async {
        let (_repo, runner, ids) = init_linear_repo(8).await;
        let persistence = Arc::new(InMemoryPersistence::default());
        persistence.set_integer("historyPageSize", 100);
        persistence.set_integer(HISTORY_AUTO_EXPAND_KEY, 0);

        let engine = HistoryStateEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>);

        let ref_ticket = engine
            .begin_reference_refresh(
                BranchStatus {
                    head: Some("main".to_owned()),
                    oid: Some(ids[0].clone()),
                    ..BranchStatus::default()
                },
                true,
                true,
            )
            .expect("ref ticket");
        engine
            .execute_reference_refresh(&runner, &ref_ticket, &CancelToken::new())
            .await
            .expect("refs");
        engine.finish_reference_refresh(ref_ticket.generation);

        let prep = engine.prepare_reload_commits(HistoryQuerySpec::default(), false, true);
        let page_ticket = prep.page_ticket.expect("page ticket");
        let page_out = engine
            .execute_load_page(&runner, page_ticket, &CancelToken::new())
            .await
            .expect("page load");
        assert!(page_out.applied);
        assert_eq!(page_out.total_count, 8);

        // 选中第 3 条提交，读取变更集与单文件补丁。
        let target_id = ids[3].clone();
        assert!(engine.set_selected_ids([target_id.clone()].into_iter().collect()));
        let ch_ticket = engine.prepare_load_changes().expect("changes ticket");
        let ch_out = engine
            .execute_load_changes(&runner, ch_ticket, &CancelToken::new())
            .await
            .expect("changes");
        assert!(ch_out.applied);
        assert_eq!(ch_out.changes.len(), 1);
        assert_eq!(ch_out.changes[0].path, "file.txt");

        engine.set_expanded_paths(["file.txt".to_owned()].into_iter().collect());
        engine.set_selected_path(Some("file.txt".to_owned()));
        let diff_ticket = engine
            .prepare_load_diff("file.txt", false, false)
            .expect("diff ticket");
        let diff_out = engine
            .execute_load_diff(&runner, diff_ticket, &CancelToken::new())
            .await
            .expect("diff");
        assert!(diff_out.diff_modified);

        // 后台刷新重载：准备阶段绝不清空既有提交列表。
        let refresh_prep = engine.prepare_reload_commits(HistoryQuerySpec::default(), true, false);
        assert!(!refresh_prep.cleared_commits);
        assert_eq!(engine.loaded_commit_count(), 8);

        let refresh_page = engine
            .execute_load_page(
                &runner,
                refresh_prep.page_ticket.unwrap(),
                &CancelToken::new(),
            )
            .await
            .expect("refresh page");
        assert!(!refresh_page.selection_changed);
        assert!(refresh_page.should_reload_changes);

        // 后台重读同一未变提交的变更集与补丁：内容无变化时 `*_modified` 全为 `false`。
        let rech_ticket = engine.prepare_reload_changes().expect("reload changes");
        assert!(!engine.snapshot().is_loading_changes);
        let rech_out = engine
            .execute_load_changes(&runner, rech_ticket, &CancelToken::new())
            .await
            .expect("reload changes out");
        assert!(!rech_out.changes_modified);
        assert!(!rech_out.expanded_paths_modified);
        assert!(!rech_out.selected_path_changed);
        assert!(!rech_out.diffs_pruned);
        assert_eq!(rech_out.refresh_diff_targets.len(), 1);

        let target = &rech_out.refresh_diff_targets[0];
        let rediff_ticket = engine
            .prepare_load_diff(&target.path, target.show_large, true)
            .expect("reload diff");
        let rediff_out = engine
            .execute_load_diff(&runner, rediff_ticket, &CancelToken::new())
            .await
            .expect("reload diff out");
        assert!(!rediff_out.diff_modified);
        assert!(!rediff_out.failure_cleared);

        // 验证文件过滤与路径排序只操作内存变更集且不改变 HistoryQuery。
        engine.set_file_search(Some(HistoryFileSearchKind::FileName), "nope".to_owned());
        assert!(engine.filtered_changes().is_empty());
        assert!(engine.path_ordered_changes().is_empty());
        engine.clear_file_search();
        assert_eq!(engine.filtered_changes().len(), 1);
        assert!(engine.all_items_expanded());
    });
}

#[test]
fn comparison_flags_lookup_and_handle_lifecycle_contracts() {
    runtime().block_on(async {
        let (repo, runner, ids) = init_linear_repo(6).await;

        // 创建一条从 ids[3] 分叉的分支 `feat`，并把 `main` 设成基准，验证分叉点、置灰位标记与查找。
        git_output(&runner, &["branch", "feat", &ids[3]]).await;
        let feat_tip = git_output(&runner, &["rev-parse", "feat"]).await;
        let (ahead_id, _) = {
            runner
                .run(
                    &["checkout".to_owned(), "-q".to_owned(), "feat".to_owned()],
                    None,
                    CancelToken::new(),
                )
                .await
                .unwrap();
            std::fs::write(repo.path().join("extra.txt"), "hi\n").unwrap();
            runner
                .run(
                    &["add".to_owned(), "extra.txt".to_owned()],
                    None,
                    CancelToken::new(),
                )
                .await
                .unwrap();
            runner
                .run(
                    &[
                        "commit".to_owned(),
                        "-q".to_owned(),
                        "-m".to_owned(),
                        "feat commit".to_owned(),
                    ],
                    None,
                    CancelToken::new(),
                )
                .await
                .unwrap();
            let tip = git_output(&runner, &["rev-parse", "HEAD"]).await;
            (tip, feat_tip)
        };

        let persistence = Arc::new(InMemoryPersistence::default());
        persistence.set_bool(HISTORY_COMPARES_BRANCHES_KEY, true);

        let engine = CoreEngine::in_memory();
        let handle = engine.open_repository_handle();
        handle
            .history
            .set_persistence(Arc::clone(&persistence) as Arc<dyn PersistencePort>);

        let (tx, mut rx) = mpsc::unbounded_channel();
        let sub_id = handle.subscribe(Arc::new(move |event| {
            let _ = tx.send(event);
        }));

        handle.open(super::wire::EngineRepositoryLocation::Local {
            path: repo.path().to_string_lossy().into_owned(),
        });

        let ref_ticket = handle
            .history
            .begin_reference_refresh(
                BranchStatus {
                    head: Some("feat".to_owned()),
                    oid: Some(ahead_id.clone()),
                    ..BranchStatus::default()
                },
                true,
                true,
            )
            .unwrap();
        handle
            .history
            .execute_reference_refresh(&runner, &ref_ticket, &CancelToken::new())
            .await
            .unwrap();
        handle
            .history
            .finish_reference_refresh(ref_ticket.generation);

        handle
            .history
            .select_references(["refs/heads/feat".to_owned()].into_iter().collect());

        let prep = handle
            .history
            .prepare_reload_commits(HistoryQuerySpec::default(), false, true);
        let cmp_ticket = prep.comparison_ticket.expect("comparison ticket");
        handle
            .history
            .execute_load_page(&runner, prep.page_ticket.unwrap(), &CancelToken::new())
            .await
            .unwrap();

        let cmp_out = handle
            .history
            .execute_load_comparison(&runner, cmp_ticket, &CancelToken::new())
            .await;
        assert!(cmp_out.applied);
        let base_cmp = cmp_out.base_comparison.expect("base comparison");
        assert_eq!(base_cmp.base.id, "refs/heads/main");
        assert_eq!(base_cmp.fork_point.as_deref(), Some(ids[3].as_str()));

        // 验证位标记：`ahead_id` 不是基准祖先，而 `ids[3]` 及更早祖先带有 `COMMIT_FLAG_PARENT`。
        let slice = handle.history.commits_slice(0, 10);
        let commits = crate::history::parse_history_commits(&slice.raw_bytes).unwrap();
        let flags = handle.history.commit_flags();
        let ahead_idx = commits.iter().position(|c| c.id == ahead_id).unwrap();
        let fork_idx = commits.iter().position(|c| c.id == ids[3]).unwrap();
        assert_eq!(flags[ahead_idx] & COMMIT_FLAG_PARENT, 0);
        assert_ne!(flags[fork_idx] & COMMIT_FLAG_PARENT, 0);
        let _ = COMMIT_FLAG_UNPUSHED | COMMIT_FLAG_UNPULLED;

        // 常量核对及查找位置验证。
        assert_eq!(HISTORY_COUNT_LIMIT, 50_000);
        assert_eq!(HISTORY_SLOW_LOOKUP_THRESHOLD, 10_000);

        let check_action =
            handle
                .history
                .confirm_lookup(&ids[5], &HistoryQuerySpec::default(), false);
        match check_action {
            HistoryLookupCheckAction::CheckPosition { ticket } => {
                let pos = handle
                    .history
                    .execute_lookup_check(&runner, ticket, &CancelToken::new())
                    .await;
                assert_eq!(
                    pos,
                    HistoryLookupPositionOutcome::ReleaseAndProceed { id: ids[5].clone() }
                );
            }
            _ => panic!("expected CheckPosition when filtered to feat"),
        }

        let locate_out = handle.history.locate(&ids[5], false);
        assert!(locate_out.should_reload_commits);
        if let HistoryContinueLookupAction::CheckPosition { ticket } =
            locate_out.continue_lookup_action
        {
            let _ = handle
                .history
                .execute_page_lookup_position(&runner, ticket, &CancelToken::new())
                .await
                .unwrap();
        } else if let HistoryContinueLookupAction::Found { id, .. } =
            locate_out.continue_lookup_action
        {
            assert_eq!(id, ids[5]);
        }

        // 切换 `suspend_reads_for_writing` 与 `detach_repository` / `close` 清理。
        let gen_before_suspend = handle.history.snapshot().generation;
        handle.suspend_reads_for_writing();
        assert_eq!(handle.history.snapshot().generation, gen_before_suspend + 1);

        let _ = HistoryPageLookupOutcome::Stale;
        handle.detach_repository();
        assert_eq!(handle.history.loaded_commit_count(), 0);
        assert!(handle.history.reference_snapshot().is_none());

        let mut saw_history_event = false;

        while let Ok(event) = rx.try_recv() {
            if matches!(event, RepositoryEngineEvent::HistoryUpdated { .. }) {
                saw_history_event = true;
                break;
            }
        }

        assert!(saw_history_event);
        handle.unsubscribe(sub_id);
        engine.close();
    });
}

#[test]
fn refreshing_reload_multi_page_vanished_selection_and_two_phase_interleaving() {
    runtime().block_on(async {
        let (_repo, runner, ids) = init_linear_repo(120).await;
        let persistence = Arc::new(InMemoryPersistence::default());
        persistence.set_integer("historyPageSize", 100);
        persistence.set_integer(HISTORY_AUTO_EXPAND_KEY, 0);

        let engine = HistoryStateEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>);

        let ref_ticket = engine
            .begin_reference_refresh(
                BranchStatus {
                    head: Some("main".to_owned()),
                    oid: Some(ids[0].clone()),
                    ..BranchStatus::default()
                },
                true,
                true,
            )
            .expect("ref ticket");
        let ref_prepared = engine
            .prepare_reference_refresh(&runner, &ref_ticket, &CancelToken::new())
            .await
            .expect("prepare ref");
        let ref_result = engine.commit_reference_refresh(&ref_ticket, &ref_prepared, false);
        assert!(ref_result.outcome.applied);
        engine.finish_reference_refresh(ref_ticket.generation);

        let prep = engine.prepare_reload_commits(HistoryQuerySpec::default(), false, true);
        let page1_ticket = prep.page_ticket.expect("page 1 ticket");
        let count_ticket = prep.count_ticket.expect("count ticket");
        let page1 = engine
            .execute_load_page(&runner, page1_ticket, &CancelToken::new())
            .await
            .expect("page 1");
        assert_eq!(page1.slice_count, 100);
        assert!(page1.has_more);

        let count_out = engine
            .execute_load_count(&runner, count_ticket, &CancelToken::new())
            .await;
        assert!(count_out.applied);
        assert_eq!(count_out.count, Some(120));

        // 续载第 2 页，累计加载 120 条（超过单页 100 条）。
        let page2_ticket = engine
            .prepare_next_page(None, false, 0, true)
            .expect("page 2 ticket");
        let page2 = engine
            .execute_load_page(&runner, page2_ticket, &CancelToken::new())
            .await
            .expect("page 2");
        assert_eq!(page2.slice_count, 20);
        assert_eq!(page2.total_count, 120);
        assert!(!page2.has_more);

        // 验证紧凑切片读取与平面图/位标记切片。
        let slice = engine.commits_slice(95, 10);
        let slice_commits = crate::history::parse_history_commits(&slice.raw_bytes).unwrap();
        assert_eq!(slice_commits.len(), 10);
        assert_eq!(slice_commits[0].id, ids[95]);
        assert!(!engine.graph_rows_slice_packed(0, 5).is_empty());
        assert_eq!(engine.commit_flags_slice(95, 10).len(), 10);

        // 选中顶部提交 ids[0]（首屏加载默认已选中首条），随后后台刷新至少重读 120 条；读完前旧列表与计数不清空。
        assert_eq!(engine.snapshot().selected_ids, vec![ids[0].clone()]);
        let refresh_prep = engine.prepare_reload_commits(HistoryQuerySpec::default(), true, false);
        assert!(!refresh_prep.cleared_commits);
        assert_eq!(engine.loaded_commit_count(), 120);
        assert_eq!(engine.snapshot().total_commit_count, Some(120));

        let refresh_ticket = refresh_prep.page_ticket.expect("refresh ticket");
        assert_eq!(refresh_ticket.keeping, 120);
        let prepared_refresh = engine
            .prepare_load_page(&runner, &refresh_ticket, &CancelToken::new())
            .await
            .expect("prepare refresh");
        assert_eq!(prepared_refresh.slice_count(), 120);

        let committed_refresh = engine.commit_load_page(&refresh_ticket, &prepared_refresh, false);
        assert!(committed_refresh.applied);
        assert_eq!(committed_refresh.total_count, 120);
        assert!(!committed_refresh.selection_changed);
        assert_eq!(committed_refresh.selected_ids, vec![ids[0].clone()]);

        // 验证两阶段 `prepare_load_page` 期间并发 `locate` / `cancel_page` 不会篡改新选区。
        let race_prep = engine.prepare_reload_commits(HistoryQuerySpec::default(), true, false);
        let race_ticket = race_prep.page_ticket.expect("race ticket");
        let race_prepared = engine
            .prepare_load_page(&runner, &race_ticket, &CancelToken::new())
            .await
            .expect("race prepared");

        // 在 Tokio 读完但主线程尚未 commit 前，`locate` 切到新选区并递增分页代次。
        let locate_out = engine.locate(&ids[50], false);
        assert_eq!(engine.snapshot().selected_ids, vec![ids[50].clone()]);
        assert!(!locate_out.should_reload_commits);

        // `cancel_page` 递增 `page_generation`，迟到页提交必须被拒绝且不篡改 `ids[50]` 选区。
        engine.cancel_page();
        let stale_commit = engine.commit_load_page(&race_ticket, &race_prepared, false);
        assert!(!stale_commit.applied);
        assert_eq!(engine.snapshot().selected_ids, vec![ids[50].clone()]);

        // 选中提交消失（`git reset --hard HEAD~1`）时，后台刷新清空选区与详情。
        assert!(engine.set_selected_ids([ids[0].clone()].into_iter().collect()));
        git_output(&runner, &["reset", "-q", "--hard", "HEAD~1"]).await;
        let post_reset_ref = engine
            .begin_reference_refresh(
                BranchStatus {
                    head: Some("main".to_owned()),
                    oid: Some(ids[1].clone()),
                    ..BranchStatus::default()
                },
                true,
                false,
            )
            .expect("post reset ref");
        let post_reset_prepared = engine
            .prepare_reference_refresh(&runner, &post_reset_ref, &CancelToken::new())
            .await
            .expect("post reset ref read");
        let _ = engine.commit_reference_refresh(&post_reset_ref, &post_reset_prepared, false);
        engine.finish_reference_refresh(post_reset_ref.generation);

        let reset_reload = engine.prepare_reload_commits(HistoryQuerySpec::default(), true, false);
        let reset_page = engine
            .execute_load_page(
                &runner,
                reset_reload.page_ticket.unwrap(),
                &CancelToken::new(),
            )
            .await
            .expect("reset reload page");
        assert!(reset_page.applied);
        assert!(reset_page.selection_changed);
        assert!(reset_page.selected_ids.is_empty());
        assert!(engine.snapshot().selected_ids.is_empty());
    });
}

#[test]
fn merge_changes_keeps_large_diff_prunes_vanished_paths_and_filters_path_search() {
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();

        repo.write_file("README.md", b"root\n");
        repo.write_file("OldDir/Move.swift", b"move\n");
        repo.commit_all("base");

        // 构造超过 1 KiB 的 `Sources/App.swift` 以测试 `show_large` 在后台刷新中保持放行。
        let large_body = "let line = \"0123456789abcdef\";\n".repeat(80);
        repo.write_file("Sources/App.swift", large_body.as_bytes());
        repo.write_file("Sources/Removed.swift", b"removed\n");
        std::fs::create_dir_all(repo.path().join("NewDir")).expect("create NewDir");
        git_output(&runner, &["mv", "OldDir/Move.swift", "NewDir/Move.swift"]).await;
        git_output(&runner, &["add", "--all"]).await;
        git_output(&runner, &["commit", "-qm", "changes commit"]).await;
        let head = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let persistence = Arc::new(InMemoryPersistence::default());
        persistence.set_integer("diffWarningKilobytes", 1);
        persistence.set_integer(HISTORY_AUTO_EXPAND_KEY, 0);

        let engine = HistoryStateEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>);

        let ref_ticket = engine
            .begin_reference_refresh(
                BranchStatus {
                    head: Some("main".to_owned()),
                    oid: Some(head.clone()),
                    ..BranchStatus::default()
                },
                true,
                true,
            )
            .unwrap();
        let ref_res = engine
            .execute_reference_refresh(&runner, &ref_ticket, &CancelToken::new())
            .await
            .unwrap();
        assert!(ref_res.outcome.applied);
        engine.finish_reference_refresh(ref_ticket.generation);

        let reload = engine.prepare_reload_commits(HistoryQuerySpec::default(), false, true);
        let _ = engine
            .execute_load_page(&runner, reload.page_ticket.unwrap(), &CancelToken::new())
            .await
            .unwrap();

        assert_eq!(engine.snapshot().selected_ids, vec![head.clone()]);
        let ch_ticket = engine.prepare_load_changes().unwrap();
        let ch_out = engine
            .execute_load_changes(&runner, ch_ticket, &CancelToken::new())
            .await
            .unwrap();
        assert_eq!(ch_out.changes.len(), 3);

        // 先验证未放行时大 Diff 返回警告（parsed_diff 为 None），放行后解析出补丁。
        let warn_ticket = engine
            .prepare_load_diff("Sources/App.swift", false, false)
            .unwrap();
        let warn_out = engine
            .execute_load_diff(&runner, warn_ticket, &CancelToken::new())
            .await
            .unwrap();
        assert!(
            warn_out
                .diff
                .as_ref()
                .is_some_and(|d| d.parsed_diff.is_none())
        );

        let large_ticket = engine
            .prepare_load_diff("Sources/App.swift", true, false)
            .unwrap();
        let large_out = engine
            .execute_load_diff(&runner, large_ticket, &CancelToken::new())
            .await
            .unwrap();
        assert!(
            large_out
                .diff
                .as_ref()
                .is_some_and(|d| d.parsed_diff.is_some())
        );

        // 展开并选中 `Sources/Removed.swift`，以便测试后台重读裁剪。
        engine.set_expanded_paths(
            [
                "Sources/App.swift".to_owned(),
                "Sources/Removed.swift".to_owned(),
            ]
            .into_iter()
            .collect(),
        );
        let _ = engine.set_shows_commit_page(true);
        engine.set_selected_path(Some("Sources/Removed.swift".to_owned()));

        let rem_ticket = engine
            .prepare_load_diff("Sources/Removed.swift", false, false)
            .unwrap();
        let _ = engine
            .execute_load_diff(&runner, rem_ticket, &CancelToken::new())
            .await
            .unwrap();

        // 验证 `.path` 父目录过滤（含重命名 `original_path`，根文件 `README.md` 不命中 `.path`），且不改动 `HistoryQuery`。
        let query_before = engine.snapshot().active_query;
        engine.set_changes(vec![
            CommitFileChange {
                path: "README.md".to_owned(),
                original_path: None,
                status: "M".to_owned(),
                additions: Some(1),
                deletions: Some(0),
            },
            CommitFileChange {
                path: "Sources/App.swift".to_owned(),
                original_path: None,
                status: "M".to_owned(),
                additions: Some(10),
                deletions: Some(0),
            },
            CommitFileChange {
                path: "NewDir/Move.swift".to_owned(),
                original_path: Some("OldDir/Move.swift".to_owned()),
                status: "R".to_owned(),
                additions: Some(0),
                deletions: Some(0),
            },
        ]);

        engine.set_file_search(Some(HistoryFileSearchKind::Path), "Sources/".to_owned());
        assert_eq!(
            engine
                .filtered_changes()
                .iter()
                .map(|c| c.path.as_str())
                .collect::<Vec<_>>(),
            vec!["Sources/App.swift"]
        );

        engine.set_file_search(Some(HistoryFileSearchKind::Path), "OldDir/".to_owned());
        assert_eq!(
            engine
                .filtered_changes()
                .iter()
                .map(|c| c.path.as_str())
                .collect::<Vec<_>>(),
            vec!["NewDir/Move.swift"]
        );

        // 根目录无 `/` 文件不命中 `.path`。
        engine.set_file_search(Some(HistoryFileSearchKind::Path), "README".to_owned());
        assert!(engine.filtered_changes().is_empty());
        engine.clear_file_search();
        assert_eq!(engine.snapshot().active_query, query_before);

        // 通过 `prepare_reload_changes` + `commit_changes_read` 模拟后台重读变更集丢失 `Sources/Removed.swift`：
        // 必须自动剔除 `expanded_paths`、`selected_path` 与 `diffs`，并保留 `Sources/App.swift` 的 `show_large`。
        let reload_ch_ticket = engine.prepare_reload_changes().unwrap();
        let trimmed_prepared = super::history_state::PreparedHistoryChanges {
            files: ch_out
                .changes
                .into_iter()
                .filter(|c| c.path != "Sources/Removed.swift")
                .collect(),
        };
        let merged = engine.commit_changes_read(&reload_ch_ticket, &trimmed_prepared, false);

        assert!(merged.applied);
        assert!(merged.refreshing);
        assert!(merged.expanded_paths_modified);
        assert_eq!(merged.expanded_paths, vec!["Sources/App.swift".to_owned()]);
        assert!(merged.selected_path_changed);
        assert_eq!(merged.selected_path, None);
        assert!(merged.diffs_pruned);
        assert!(engine.cached_diff("Sources/Removed.swift").is_none());

        let app_target = merged
            .refresh_diff_targets
            .iter()
            .find(|t| t.path == "Sources/App.swift")
            .expect("app target");
        assert!(app_target.show_large);

        // 按 `show_large = true` 后台重读补丁内容未变：保持放行且 `diff_modified == false`。
        let rediff_ticket = engine
            .prepare_load_diff(&app_target.path, app_target.show_large, true)
            .unwrap();
        let rediff_out = engine
            .execute_load_diff(&runner, rediff_ticket, &CancelToken::new())
            .await
            .unwrap();
        assert!(rediff_out.applied);
        assert!(!rediff_out.diff_modified);
        assert!(
            engine
                .cached_diff("Sources/App.swift")
                .is_some_and(|d| d.parsed_diff.is_some())
        );
    });
}

#[test]
fn reload_changes_preserves_in_flight_initial_diff_and_replaces_when_metadata_changes() {
    let persistence = Arc::new(InMemoryPersistence::new(
        std::path::PathBuf::from("/tmp/spooky-history-reload-inflight-test"),
        std::path::PathBuf::from("/tmp/spooky-history-reload-inflight-cache"),
    ));
    persistence.set_integer(HISTORY_AUTO_EXPAND_KEY, 0);

    let engine = HistoryStateEngine::new(persistence as Arc<dyn PersistencePort>);
    let commit_id = "1111111111111111111111111111111111111111".to_owned();
    let commit = crate::history::HistoryCommit {
        id: commit_id.clone(),
        tree: "2222222222222222222222222222222222222222".to_owned(),
        parents: Vec::new(),
        author: "Tester".to_owned(),
        author_email: "tester@example.invalid".to_owned(),
        author_timestamp: 1_700_000_000,
        committer: "Tester".to_owned(),
        committer_email: "tester@example.invalid".to_owned(),
        commit_timestamp: 1_700_000_000,
        message: "Commit A".to_owned(),
    };
    let initial_file = CommitFileChange {
        path: "foo.swift".to_owned(),
        original_path: None,
        status: "M".to_owned(),
        additions: Some(1),
        deletions: Some(0),
    };

    engine.show_commit(Some(commit));

    let load_ticket = engine
        .prepare_load_changes()
        .expect("initial changes ticket");
    let loaded = engine.commit_changes_read(
        &load_ticket,
        &super::history_state::PreparedHistoryChanges {
            files: vec![initial_file.clone()],
        },
        false,
    );
    assert!(loaded.applied);

    engine.set_expanded_paths(HashSet::from(["foo.swift".to_owned()]));

    // 1. 首次补丁读取仍在途且同一提交的文件元信息未变时，后台刷新不得触发取消重刷。
    let ticket_1 = engine
        .prepare_load_diff("foo.swift", false, false)
        .expect("initial diff ticket");
    assert!(
        engine
            .snapshot()
            .loading_paths
            .contains(&"foo.swift".to_owned())
    );

    let reload_same_ticket = engine
        .prepare_reload_changes()
        .expect("reload changes ticket");
    let merged_same = engine.commit_changes_read(
        &reload_same_ticket,
        &super::history_state::PreparedHistoryChanges {
            files: vec![initial_file],
        },
        false,
    );

    assert!(merged_same.applied);
    assert!(
        merged_same.refresh_diff_targets.is_empty(),
        "in-flight initial diff with unchanged metadata must not be cancelled by reload_changes"
    );
    assert!(!ticket_1.cancel.is_cancelled());

    // 2. 若文件元信息已变，则发射刷新目标并通过 `request_id` 原子替换在途票据（不得返回 `None`）。
    let changed_file = CommitFileChange {
        path: "foo.swift".to_owned(),
        original_path: None,
        status: "M".to_owned(),
        additions: Some(3),
        deletions: Some(1),
    };

    let reload_changed_ticket = engine
        .prepare_reload_changes()
        .expect("reload changes changed ticket");
    let merged_changed = engine.commit_changes_read(
        &reload_changed_ticket,
        &super::history_state::PreparedHistoryChanges {
            files: vec![changed_file],
        },
        false,
    );

    assert_eq!(merged_changed.refresh_diff_targets.len(), 1);
    assert_eq!(merged_changed.refresh_diff_targets[0].path, "foo.swift");

    let ticket_2 = engine
        .prepare_load_diff("foo.swift", false, true)
        .expect("replacement refresh ticket must not be blocked by loading_paths");
    assert!(ticket_1.cancel.is_cancelled());

    let stale_fail = engine.fail_diff_read(&ticket_1, true);
    assert!(!stale_fail.loading_removed);
    assert!(
        engine
            .snapshot()
            .loading_paths
            .contains(&"foo.swift".to_owned())
    );

    let final_fail = engine.fail_diff_read(&ticket_2, true);
    assert!(final_fail.loading_removed);
    assert!(engine.snapshot().loading_paths.is_empty());
}
