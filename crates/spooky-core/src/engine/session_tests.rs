//! `session_connection`、`session_refresh`、`session_commit` 及其与 `RepositoryEngineHandle` 集成的无头单元测试（零真实延时）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::configuration::SigningFormat;
use crate::git::test_support::TempGitRepo;
use crate::git::{GitLocation, GitRunner, GitRuntime};
use crate::references::snapshot::RepositoryReference;
use crate::runtime::CancelToken;
use crate::ssh::{
    RemoteRecoverySnapshot, SshConfig, SshConnectionState, SshRuntime, WrapperBundle,
};
use crate::svn::{SvnMapping, SvnRemote};
use crate::sync::SyncStep;
use crate::working_copy::{
    BranchStatus, CommitConfiguration, DiffSide, FileChange, OperationProgress, OperationStepKind,
    RepositoryOperationState, StatusEntry, StatusEntryKind, WorkingCopyContext, WorkingCopyStatus,
};

use super::CoreEngine;
use super::diff_selection::{DiffHunkAddress, DiffHunkLineMeta, ReconcileHunkInput};
use super::operation::{
    ConflictSideLabel, OperationDescriptor, WorkingCopyOperationKind, WorkspaceProgressDescriptor,
};
use super::session_commit::{
    CommitMessagePlan, format_commit_message, has_commit_comments, removing_commit_comments,
    split_commit_message,
};
use super::session_connection::{InterruptedWriteRecord, RemoteRecoveryRecord};
use super::session_refresh::{
    BACKGROUND_POLL_INTERVAL, FOREGROUND_POLL_INTERVAL, FinishRefreshOutcome, ManualPollClock,
    PollClock, PollRefreshRequested, RefreshBeginOutcome, RemotePollingState,
    has_working_copy_diff, poll_interval, workspace_progress_for_sync_step,
};
use super::settings::EngineSettingsKey;
use super::staging::{StagingPhase, StatusRowId};
use super::wire::EngineRepositoryLocation;

/// 构造测试用标准仓库引用。
fn make_ref(id: &str, oid: &str) -> RepositoryReference {
    RepositoryReference {
        id: id.to_owned(),
        object_id: oid.to_owned(),
        object_type: "commit".to_owned(),
        upstream: None,
        upstream_remote: None,
        upstream_branch: None,
        symbolic_target: None,
        timestamp: None,
        message: None,
    }
}

/// 构造测试用基础 `StatusEntry`。
fn make_entry(
    kind: StatusEntryKind,
    path: &str,
    staged: Option<FileChange>,
    unstaged: Option<FileChange>,
) -> StatusEntry {
    StatusEntry {
        kind,
        path: path.to_owned(),
        original_path: None,
        staged,
        unstaged,
        conflict: None,
    }
}

/// 构造测试用 `WorkingCopyStatus`。
fn make_status(
    head: Option<&str>,
    oid: Option<&str>,
    entries: Vec<StatusEntry>,
) -> WorkingCopyStatus {
    WorkingCopyStatus {
        branch: BranchStatus {
            head: head.map(str::to_owned),
            oid: oid.map(str::to_owned),
            upstream: None,
            ahead: 0,
            behind: 0,
        },
        entries,
    }
}

/// 构造测试用 `OperationProgress`。
fn make_progress(state: RepositoryOperationState) -> OperationProgress {
    OperationProgress {
        state,
        ours: Some("1111111111111111".to_owned()),
        theirs: Some("2222222222222222".to_owned()),
        branch: None,
        step: None,
        step_count: None,
        step_subject: None,
        step_kind: None,
        edited_commit: None,
        edited_parent: None,
        rebase_head: None,
        is_sequence: false,
        is_pending_interactive: false,
        resolved_paths: Vec::new(),
        is_apply_backend: false,
    }
}

#[test]
fn polling_backoff_pure_function_and_state_machine() {
    // 样本未满 3 次时始终采用基础间隔（前台 2s / 后台 10s）。
    assert_eq!(
        poll_interval(FOREGROUND_POLL_INTERVAL, &[]),
        Duration::from_secs(2)
    );
    assert_eq!(
        poll_interval(
            FOREGROUND_POLL_INTERVAL,
            &[Duration::from_secs(5), Duration::from_secs(6)]
        ),
        Duration::from_secs(2)
    );
    assert_eq!(
        poll_interval(
            BACKGROUND_POLL_INTERVAL,
            &[Duration::from_secs(5), Duration::from_secs(6)]
        ),
        Duration::from_secs(10)
    );

    // 记满 3 次后取 max(base, min(recent_reads) * 5)。
    assert_eq!(
        poll_interval(
            FOREGROUND_POLL_INTERVAL,
            &[
                Duration::from_secs(4),
                Duration::from_secs(3),
                Duration::from_secs(5),
            ]
        ),
        Duration::from_secs(15)
    );
    assert_eq!(
        poll_interval(
            FOREGROUND_POLL_INTERVAL,
            &[
                Duration::from_millis(100),
                Duration::from_millis(200),
                Duration::from_millis(300),
            ]
        ),
        FOREGROUND_POLL_INTERVAL
    );

    let mut state = RemotePollingState::default();
    assert!(state.is_active);
    assert_eq!(state.current_interval(), FOREGROUND_POLL_INTERVAL);

    // 未实际发起刷新时，finish_poll_cycle 不将耗时记入样本窗口。
    for index in 0..3 {
        let now = index * 1_000_000_000;
        let epoch = state.on_poll_due(now, true, true, true).expect("due epoch");
        state.finish_poll_cycle(epoch, false, now + 4_000_000_000);
    }

    assert!(state.recent_reads.is_empty());
    assert_eq!(state.current_interval(), FOREGROUND_POLL_INTERVAL);

    // 仅从后台切回前台才触发完整刷新，切到后台不触发但重置窗口。
    let to_bg = state.set_active(false, true, true);
    assert!(to_bg.restart_polling);
    assert!(!to_bg.trigger_full_refresh);
    assert_eq!(state.current_interval(), BACKGROUND_POLL_INTERVAL);

    // 重复 set_active(false) 不触发全量刷新。
    let still_bg = state.set_active(false, true, true);
    assert!(!still_bg.trigger_full_refresh);

    // 从后台回到前台触发全量刷新并恢复前台 2s 间隔。
    let to_fg = state.set_active(true, true, true);
    assert!(to_fg.restart_polling);
    assert!(to_fg.trigger_full_refresh);
    assert_eq!(state.current_interval(), FOREGROUND_POLL_INTERVAL);

    // 断线或关闭自动重载时跳过轮询。
    assert_eq!(state.on_poll_due(0, true, false, true), None);
    assert_eq!(state.on_poll_due(0, true, true, false), None);
    assert_eq!(state.on_poll_due(0, false, true, true), None);
}

#[tokio::test]
async fn manual_poll_clock_drives_remote_polling_loop_and_backoff() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let remote = EngineRepositoryLocation::remote("demo-host", "/srv/repo.git");
    handle.open(remote);
    handle.update_connection_state(Some(SshConnectionState::Connected));

    let (poll_tx, mut poll_rx) = mpsc::unbounded_channel::<PollRefreshRequested>();
    let sub_id = handle.subscribe_poll_requests(Arc::new(move |event| {
        let _ = poll_tx.send(event);
    }));
    assert_ne!(sub_id, 0);

    let clock = Arc::new(ManualPollClock::new());
    handle.start_remote_polling(Arc::clone(&clock) as Arc<dyn super::session_refresh::PollClock>);

    // 第一拍按前台基础间隔 2s 挂起。
    clock.wait_for_waiter().await;
    assert_eq!(clock.next_deadline_ns(), Some(2_000_000_000));

    // 模拟 3 次较慢读取（耗时 1s / 1.2s / 1.5s），均在 2s 周期内完成，第 4 拍应按 min * 5 退避至 5s。
    let read_durations = [
        Duration::from_millis(1000),
        Duration::from_millis(1200),
        Duration::from_millis(1500),
    ];

    for (index, read_duration) in read_durations.into_iter().enumerate() {
        let target_deadline = (index as u64 + 1) * 2_000_000_000;
        clock.advance_to(target_deadline);
        let event = poll_rx.recv().await.expect("poll event");

        clock.advance_by(read_duration);
        handle.complete_poll_refresh(event.epoch, true);
        clock.wait_for_waiter().await;
    }

    // 第 3 次轮询开始于 6s，退避间隔为 1s * 5 = 5s，因此第 4 拍应在 11s 挂起。
    assert_eq!(clock.next_deadline_ns(), Some(11_000_000_000));

    // 推进至 11s 触发第 4 拍，但不实际发起刷新（did_start_refresh = false），样本窗口仍保留 [1s, 1.2s, 1.5s]。
    clock.advance_to(11_000_000_000);
    let fourth = poll_rx.recv().await.expect("fourth poll event");
    clock.advance_by(Duration::from_millis(500));
    handle.complete_poll_refresh(fourth.epoch, false);
    clock.wait_for_waiter().await;
    assert_eq!(clock.next_deadline_ns(), Some(16_000_000_000));

    // 断线时跳过触发而不报错，也不记录耗时；重新调度下一拍（16s + 5s = 21s）。
    handle.update_connection_state(Some(SshConnectionState::Reconnecting));
    clock.advance_to(16_000_000_000);
    clock.wait_for_waiter().await;
    assert!(poll_rx.try_recv().is_err());
    assert_eq!(clock.next_deadline_ns(), Some(21_000_000_000));

    // 恢复连接但关闭 autoReload 时同样跳过轮询（下一拍 26s）。
    handle.update_connection_state(Some(SshConnectionState::Connected));
    core.settings
        .set_bool(EngineSettingsKey::AUTO_RELOAD_REPOSITORY, false);
    clock.advance_to(21_000_000_000);
    clock.wait_for_waiter().await;
    assert!(poll_rx.try_recv().is_err());
    assert_eq!(clock.next_deadline_ns(), Some(26_000_000_000));

    // 重新打开 autoReload 后恢复轮询。
    core.settings
        .set_bool(EngineSettingsKey::AUTO_RELOAD_REPOSITORY, true);
    clock.advance_to(26_000_000_000);
    let fifth = poll_rx.recv().await.expect("fifth poll event");
    handle.complete_poll_refresh(fifth.epoch, true);
    clock.wait_for_waiter().await;

    // 切到后台重置样本窗口并切为 10s 间隔；再切回前台触发全量刷新提示并切回 2s 间隔。
    let bg_outcome = handle.set_active(false);
    assert!(bg_outcome.restart_polling);
    assert!(!bg_outcome.trigger_full_refresh);
    clock.wait_for_waiter().await;
    assert_eq!(
        clock.next_deadline_ns(),
        Some(clock.now_ns() + 10_000_000_000)
    );

    let fg_outcome = handle.set_active(true);
    assert!(fg_outcome.restart_polling);
    assert!(fg_outcome.trigger_full_refresh);
    clock.wait_for_waiter().await;
    assert_eq!(
        clock.next_deadline_ns(),
        Some(clock.now_ns() + 2_000_000_000)
    );

    handle.unsubscribe_poll_requests(sub_id);
    handle.stop_remote_polling();
    core.close();
}

#[test]
fn refresh_lifecycle_coalescing_generation_isolation_and_failure_retention() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();

    // 未打开仓库前 is_clean 为 false 且拒绝刷新。
    assert!(!handle.working_copy_summary().is_clean);
    assert_eq!(
        handle.begin_refresh(false, true),
        RefreshBeginOutcome::Blocked
    );

    let repo_a = EngineRepositoryLocation::remote("srv", "/repo-a");
    let (gen_a, _, _) = handle.open(repo_a.clone());

    let entry_a = make_entry(
        StatusEntryKind::Tracked,
        "a.rs",
        None,
        Some(FileChange::Modified),
    );
    let entry_b = make_entry(StatusEntryKind::Untracked, "b.rs", None, None);

    // 首次启动非完整刷新，同时并发请求 full: true 应合并并记住待补刷标记。
    let RefreshBeginOutcome::Started(ticket_1) = handle.begin_refresh(false, true) else {
        panic!("expected started ticket");
    };
    assert_eq!(ticket_1.generation, gen_a);
    assert!(!ticket_1.effective_full);
    assert!(!ticket_1.records_activity);

    assert_eq!(
        handle.begin_refresh(true, true),
        RefreshBeginOutcome::Coalesced {
            pending_full_refresh: true
        }
    );

    let status_1 = Arc::new(make_status(
        Some("main"),
        Some("aaaa1111"),
        vec![entry_a.clone(), entry_b.clone()],
    ));
    let porcelain_1 = Arc::new(b"raw-porcelain-1".to_vec());

    // 提交刷新期间设置一笔 Waiting 与一笔 Idle 覆盖，检验刷新成功时 Waiting 保留、非 Waiting 撤回。
    assert!(handle.staging.submit(vec![entry_a.clone()], true, true));
    assert_eq!(handle.staging.phase(), StagingPhase::Waiting);

    let applied_1 = handle
        .apply_refresh_snapshot(
            gen_a,
            ticket_1.refresh_id,
            Arc::clone(&status_1),
            Some(Arc::clone(&porcelain_1)),
            &[],
            None,
            None,
        )
        .expect("apply first snapshot");

    assert_eq!(applied_1.revision, 1);
    assert!(applied_1.status_changed);
    assert_eq!(handle.working_copy_summary().entry_count, 2);
    assert!(!handle.working_copy_summary().is_clean);
    assert_eq!(handle.working_copy_entry(0), Some(entry_a.clone()));
    assert_eq!(
        handle.working_copy_entries_slice(1, 10),
        vec![entry_b.clone()]
    );
    assert_eq!(
        handle
            .working_copy_porcelain()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"raw-porcelain-1".as_slice())
    );

    // Waiting 状态仍保留临时勾选覆盖。
    assert!(
        handle
            .staging
            .is_row_busy(&StatusRowId::from_entry(&entry_a))
    );

    // 结束刷新后消费合并进来的 full: true 请求。
    assert_eq!(
        handle.finish_refresh(gen_a, ticket_1.refresh_id),
        FinishRefreshOutcome::Finished {
            should_run_full_refresh: true
        }
    );

    // 写入开始时使在途刷新失效并阻塞新刷新。
    handle.staging.mark_started();
    assert!(handle.staging.dequeue_next().is_none());
    let RefreshBeginOutcome::Started(ticket_2) = handle.begin_refresh(true, true) else {
        panic!("expected second ticket");
    };
    assert!(handle.begin_writing(gen_a, Some(WorkspaceProgressDescriptor::Merge)));
    assert_eq!(
        handle.begin_refresh(false, true),
        RefreshBeginOutcome::Blocked
    );

    // 被写入挂起的旧刷新迟到返回应全部丢弃且不覆盖快照。
    let clean_status = Arc::new(make_status(Some("main"), Some("bbbb2222"), Vec::new()));
    assert!(
        handle
            .apply_refresh_snapshot(
                gen_a,
                ticket_2.refresh_id,
                Arc::clone(&clean_status),
                None,
                &[],
                None,
                None,
            )
            .is_none()
    );
    assert_eq!(
        handle.finish_refresh(gen_a, ticket_2.refresh_id),
        FinishRefreshOutcome::Ignored
    );
    assert_eq!(handle.working_copy_summary().entry_count, 2);

    // 结束写入并模拟一次刷新失败：旧快照必须完整保留，非等待覆盖应被撤回。
    assert!(handle.end_writing(gen_a));
    let RefreshBeginOutcome::Started(ticket_3) = handle.begin_refresh(false, true) else {
        panic!("expected third ticket");
    };
    assert!(handle.fail_refresh(gen_a, ticket_3.refresh_id));
    assert_eq!(handle.working_copy_summary().entry_count, 2);
    assert!(
        !handle
            .staging
            .is_row_busy(&StatusRowId::from_entry(&entry_a))
    );
    assert_eq!(
        handle.finish_refresh(gen_a, ticket_3.refresh_id),
        FinishRefreshOutcome::Finished {
            should_run_full_refresh: false
        }
    );

    // 切换仓库时递增代次并丢弃来自上一仓库的迟到响应。
    let RefreshBeginOutcome::Started(ticket_4) = handle.begin_refresh(false, true) else {
        panic!("expected fourth ticket");
    };
    let repo_b = EngineRepositoryLocation::local("/repo-b");
    let (gen_b, _, _) = handle.open(repo_b);
    assert!(
        handle
            .apply_refresh_snapshot(
                gen_a,
                ticket_4.refresh_id,
                Arc::clone(&status_1),
                None,
                &[],
                None,
                None,
            )
            .is_none()
    );

    // 空状态刷新后 is_clean 应为 true。
    let RefreshBeginOutcome::Started(ticket_b) = handle.begin_refresh(false, true) else {
        panic!("expected repo b ticket");
    };
    assert!(ticket_b.effective_full);
    handle
        .apply_refresh_snapshot(
            gen_b,
            ticket_b.refresh_id,
            clean_status,
            None,
            &[],
            None,
            None,
        )
        .expect("apply clean status");
    assert!(handle.working_copy_summary().is_clean);
    assert_eq!(
        handle.finish_refresh(gen_b, ticket_b.refresh_id),
        FinishRefreshOutcome::Finished {
            should_run_full_refresh: false
        }
    );

    // detach_repository 后丢弃旧代次响应。
    let RefreshBeginOutcome::Started(ticket_c) = handle.begin_refresh(false, true) else {
        panic!("expected ticket before detach");
    };
    handle.detach_repository();
    assert!(
        handle
            .apply_refresh_snapshot(gen_b, ticket_c.refresh_id, status_1, None, &[], None, None,)
            .is_none()
    );

    core.close();
}

#[test]
fn refresh_selection_retention_diff_side_and_appearance_rules() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (generation, _, _) = handle.open(EngineRepositoryLocation::remote("srv", "/diff-repo"));

    let tracked_only_staged = make_entry(
        StatusEntryKind::Tracked,
        "staged.txt",
        Some(FileChange::Modified),
        None,
    );
    let untracked_file = make_entry(StatusEntryKind::Untracked, "new.txt", None, None);
    let ignored_supp = make_entry(StatusEntryKind::Ignored, "ignored.log", None, None);

    let staged_row = StatusRowId::from_entry(&tracked_only_staged);
    let untracked_row = StatusRowId::from_entry(&untracked_file);
    let ignored_row = StatusRowId::from_entry(&ignored_supp);

    // 选中未跟踪文件，打开大 Diff 放行，并建立行选区。
    handle.select_entry(
        Some(untracked_row.clone()),
        vec![untracked_row.clone(), ignored_row.clone()],
        Some(&untracked_file),
    );
    handle.set_shows_large_diff(true);
    assert_eq!(handle.diff_view_state().diff_side, DiffSide::Unstaged);

    let reconcile = handle.diff_selections.reconcile(&[ReconcileHunkInput {
        address: DiffHunkAddress {
            file_id: 0,
            hunk_id: 0,
        },
        raw: b"@@ -0,0 +1 @@\n+line\n",
        lines: &[DiffHunkLineMeta {
            id: 1,
            prefix: b'+',
            no_newline: false,
        }],
    }]);
    let hunk_model = Arc::clone(&reconcile.active[0].1);
    hunk_model.activate(0, false);
    assert_eq!(hunk_model.selected().len(), 1);

    // 首次观察主题外观仅记基线，不清空行选区；关闭着色切换主题也不清空。
    assert!(
        !handle
            .update_diff_appearance("Light".to_owned(), true)
            .should_reset
    );
    assert_eq!(hunk_model.selected().len(), 1);
    assert!(
        !handle
            .update_diff_appearance("Dark".to_owned(), false)
            .should_reset
    );
    assert_eq!(hunk_model.selected().len(), 1);

    // 真正切换主题且开启语法着色时清空行选区并返回退役模型 ID。
    let appearance_outcome = handle.update_diff_appearance("HighContrast".to_owned(), true);
    assert!(appearance_outcome.should_reset);
    assert_eq!(appearance_outcome.retired_diff_models.len(), 1);
    assert_eq!(hunk_model.selected().len(), 0);

    // 改警告阈值清空新建立的行选区并返回退役模型 ID，同时保留 shows_large_diff。
    let reconcile_2 = handle.diff_selections.reconcile(&[ReconcileHunkInput {
        address: DiffHunkAddress {
            file_id: 0,
            hunk_id: 0,
        },
        raw: b"@@ -0,0 +1 @@\n+line\n",
        lines: &[DiffHunkLineMeta {
            id: 1,
            prefix: b'+',
            no_newline: false,
        }],
    }]);
    let hunk_model_2 = Arc::clone(&reconcile_2.active[0].1);
    hunk_model_2.activate(0, false);
    assert_eq!(handle.notify_diff_warning_threshold_changed().len(), 1);
    assert_eq!(hunk_model_2.selected().len(), 0);
    assert!(handle.diff_view_state().shows_large_diff);

    // 刷新：untracked_file 被暂存成 Tracked（仅有 staged），ignored_supp 仍在补充清单中。
    let RefreshBeginOutcome::Started(ticket_1) = handle.begin_refresh(false, true) else {
        panic!("expected ticket");
    };
    let staged_new_file = make_entry(
        StatusEntryKind::Tracked,
        "new.txt",
        Some(FileChange::Added),
        None,
    );
    let expected_migrated_row = StatusRowId::from_entry(&staged_new_file);
    let status_1 = Arc::new(make_status(
        Some("main"),
        Some("1111aaaa"),
        vec![tracked_only_staged.clone(), staged_new_file.clone()],
    ));

    let outcome_1 = handle
        .apply_refresh_snapshot(
            generation,
            ticket_1.refresh_id,
            status_1,
            None,
            std::slice::from_ref(&ignored_supp),
            None,
            None,
        )
        .expect("apply migrated snapshot");
    handle.finish_refresh(generation, ticket_1.refresh_id);

    // 同路径未跟踪→已跟踪延续选区，并重置 shows_large_diff、切换 diff_side 为 Staged。
    assert!(outcome_1.selection_changed);
    assert_eq!(outcome_1.selected_id, Some(expected_migrated_row.clone()));
    assert_eq!(
        outcome_1.selected_ids,
        vec![expected_migrated_row.clone(), ignored_row.clone()]
    );
    assert_eq!(outcome_1.diff_side, DiffSide::Staged);
    assert!(!handle.diff_view_state().shows_large_diff);
    assert_eq!(
        handle.diff_selections.scope().map(|s| s.row),
        Some(expected_migrated_row.clone())
    );

    // 双记录（同路径同时存在 Tracked 与 Untracked）时优先精确匹配 (path, kind)。
    let RefreshBeginOutcome::Started(ticket_2) = handle.begin_refresh(false, true) else {
        panic!("expected ticket 2");
    };
    let dual_untracked = make_entry(StatusEntryKind::Untracked, "new.txt", None, None);
    let status_2 = Arc::new(make_status(
        Some("main"),
        Some("1111aaaa"),
        vec![dual_untracked, staged_new_file],
    ));
    let outcome_2 = handle
        .apply_refresh_snapshot(
            generation,
            ticket_2.refresh_id,
            status_2,
            None,
            &[],
            None,
            None,
        )
        .expect("apply dual entry snapshot");
    handle.finish_refresh(generation, ticket_2.refresh_id);
    assert_eq!(outcome_2.selected_id, Some(expected_migrated_row.clone()));
    assert!(!outcome_2.selection_changed);

    // 探测哈希对比：仅当 RowId 匹配且哈希改变时 content_changed 为 true。
    handle.set_content_hash(Some((
        expected_migrated_row.clone(),
        Some("old_hash".to_owned()),
    )));
    let RefreshBeginOutcome::Started(ticket_3) = handle.begin_refresh(false, true) else {
        panic!("expected ticket 3");
    };
    assert!(has_working_copy_diff(&tracked_only_staged));
    assert_eq!(
        ticket_3.probe_entry.as_ref().map(StatusRowId::from_entry),
        Some(expected_migrated_row)
    );

    // 文件消失后清空选区。
    let status_3 = Arc::new(make_status(
        Some("main"),
        Some("1111aaaa"),
        vec![tracked_only_staged],
    ));
    let outcome_3 = handle
        .apply_refresh_snapshot(
            generation,
            ticket_3.refresh_id,
            status_3,
            None,
            &[],
            ticket_3.probe_entry.as_ref(),
            Some("new_hash"),
        )
        .expect("apply disappeared snapshot");
    handle.finish_refresh(generation, ticket_3.refresh_id);

    assert!(outcome_3.content_changed);
    assert!(outcome_3.selection_changed);
    assert_eq!(outcome_3.selected_id, None);
    assert!(outcome_3.selected_ids.is_empty());
    assert_ne!(staged_row, untracked_row);

    core.close();
}

#[tokio::test]
async fn execute_refresh_git_read_runs_concurrent_status_and_hash_with_real_repo() {
    let repo = TempGitRepo::new();
    repo.write_file("hello.txt", b"v1\n");
    repo.commit_all("initial commit");
    repo.write_file("hello.txt", b"v2\n");

    let runner = repo.runner();
    let cancel = CancelToken::new();
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (generation, _, _) = handle.open(EngineRepositoryLocation::local(repo.path_str()));

    let RefreshBeginOutcome::Started(ticket_1) = handle.begin_refresh(true, true) else {
        panic!("expected first refresh ticket");
    };
    let read_1 = handle
        .execute_refresh_git_read(&runner, None, &cancel)
        .await
        .expect("first git refresh");
    assert!(!read_1.status_unchanged_from_previous);
    assert_eq!(read_1.status.entries.len(), 1);
    assert_eq!(read_1.status.entries[0].path, "hello.txt");

    let row_id = StatusRowId::from_entry(&read_1.status.entries[0]);
    handle.apply_refresh_snapshot(
        generation,
        ticket_1.refresh_id,
        Arc::clone(&read_1.status),
        Some(Arc::clone(&read_1.raw_porcelain)),
        &[],
        None,
        None,
    );
    handle.finish_refresh(generation, ticket_1.refresh_id);

    // 再次读取未变动的状态应直接判等为未变更，同时并发读取探测哈希。
    let probe = read_1.status.entries[0].clone();
    let RefreshBeginOutcome::Started(ticket_2) = handle.begin_refresh(false, true) else {
        panic!("expected second refresh ticket");
    };
    let read_2 = handle
        .execute_refresh_git_read(&runner, Some(&probe), &cancel)
        .await
        .expect("second git refresh");
    assert!(read_2.status_unchanged_from_previous);
    let hash_v2 = read_2.probed_hash.clone().expect("hash for v2");
    handle.set_content_hash(Some((row_id.clone(), Some(hash_v2.clone()))));
    handle.finish_refresh(generation, ticket_2.refresh_id);

    // 修改工作区文件内容（Git 状态仍为 Modified），探测哈希应能察觉内容变更。
    repo.write_file("hello.txt", b"v3-modified\n");
    let RefreshBeginOutcome::Started(ticket_3) = handle.begin_refresh(false, true) else {
        panic!("expected third refresh ticket");
    };
    let read_3 = handle
        .execute_refresh_git_read(&runner, Some(&probe), &cancel)
        .await
        .expect("third git refresh");
    let hash_v3 = read_3.probed_hash.clone().expect("hash for v3");
    assert_ne!(hash_v2, hash_v3);

    let outcome_3 = handle
        .apply_refresh_snapshot(
            generation,
            ticket_3.refresh_id,
            read_3.status,
            Some(read_3.raw_porcelain),
            &[],
            Some(&probe),
            Some(&hash_v3),
        )
        .expect("apply third snapshot");
    assert!(!outcome_3.status_changed);
    assert!(outcome_3.content_changed);
    handle.finish_refresh(generation, ticket_3.refresh_id);

    core.close();
}

#[tokio::test]
async fn execute_and_apply_refresh_returns_raw_bytes_only_when_status_changes() {
    let repo = TempGitRepo::new();
    repo.write_file("hello.txt", b"v1\n");
    repo.commit_all("initial commit");
    repo.write_file("hello.txt", b"v2\n");

    let runner = repo.runner();
    let cancel = CancelToken::new();
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (generation, _, _) = handle.open(EngineRepositoryLocation::local(repo.path_str()));

    let RefreshBeginOutcome::Started(ticket_1) = handle.begin_refresh(true, true) else {
        panic!("expected first refresh ticket");
    };

    let outcome_1 = handle
        .execute_and_apply_refresh(generation, ticket_1.refresh_id, &runner, None, &[], &cancel)
        .await
        .expect("first execute_and_apply_refresh");

    assert_eq!(outcome_1.entry_count, 1);
    let applied_1 = outcome_1.applied.expect("first snapshot applied");
    assert!(applied_1.status_changed);
    assert!(outcome_1.changed_raw_porcelain.is_some());
    handle.finish_refresh(generation, ticket_1.refresh_id);

    // 选中条目后进行未变更的轻量探测：不回传 raw_porcelain，但能探测出文件哈希。
    let row_id = StatusRowId::new("hello.txt", StatusEntryKind::Tracked);
    handle.select_entry(Some(row_id.clone()), vec![row_id.clone()], None);
    let initial_hash = crate::working_copy::worktree_hash(&runner, "hello.txt", cancel.clone())
        .await
        .expect("worktree_hash")
        .expect("hash exists");
    handle.set_content_hash(Some((row_id.clone(), Some(initial_hash))));

    let RefreshBeginOutcome::Started(ticket_2) = handle.begin_refresh(false, true) else {
        panic!("expected second refresh ticket");
    };

    let outcome_2 = handle
        .execute_and_apply_refresh(
            generation,
            ticket_2.refresh_id,
            &runner,
            Some(&row_id),
            &[],
            &cancel,
        )
        .await
        .expect("second execute_and_apply_refresh");

    assert_eq!(outcome_2.entry_count, 1);
    let applied_2 = outcome_2.applied.expect("second snapshot applied");
    assert!(!applied_2.status_changed);
    assert!(!applied_2.content_changed);
    assert!(outcome_2.changed_raw_porcelain.is_none());
    handle.finish_refresh(generation, ticket_2.refresh_id);

    // 修改文件内容：状态未变但内容哈希变化，仍然不传 raw_porcelain 且 content_changed == true。
    repo.write_file("hello.txt", b"v3-modified\n");
    let RefreshBeginOutcome::Started(ticket_3) = handle.begin_refresh(false, true) else {
        panic!("expected third refresh ticket");
    };

    let outcome_3 = handle
        .execute_and_apply_refresh(
            generation,
            ticket_3.refresh_id,
            &runner,
            Some(&row_id),
            &[],
            &cancel,
        )
        .await
        .expect("third execute_and_apply_refresh");

    let applied_3 = outcome_3.applied.expect("third snapshot applied");
    assert!(!applied_3.status_changed);
    assert!(applied_3.content_changed);
    assert!(outcome_3.changed_raw_porcelain.is_none());
    handle.finish_refresh(generation, ticket_3.refresh_id);

    // 新增未跟踪文件：状态变化，返回新 raw_porcelain。
    repo.write_file("extra.txt", b"extra\n");
    let RefreshBeginOutcome::Started(ticket_4) = handle.begin_refresh(true, true) else {
        panic!("expected fourth refresh ticket");
    };

    let outcome_4 = handle
        .execute_and_apply_refresh(generation, ticket_4.refresh_id, &runner, None, &[], &cancel)
        .await
        .expect("fourth execute_and_apply_refresh");

    assert_eq!(outcome_4.entry_count, 2);
    let applied_4 = outcome_4.applied.expect("fourth snapshot applied");
    assert!(applied_4.status_changed);
    assert!(outcome_4.changed_raw_porcelain.is_some());
    handle.finish_refresh(generation, ticket_4.refresh_id);

    core.close();
}

#[tokio::test]
async fn prepared_refresh_preserves_concurrent_selection_and_large_diff_before_commit() {
    let repo = TempGitRepo::new();
    repo.write_file("hello.txt", b"v1\n");
    repo.commit_all("initial commit");
    repo.write_file("hello.txt", b"v2\n");

    let runner = repo.runner();
    let cancel = CancelToken::new();
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (generation, _, _) = handle.open(EngineRepositoryLocation::local(repo.path_str()));

    // 1. 选区尚为空时发起刷新，并在后台完成 Git 状态读取。
    assert_eq!(handle.diff_view_state().selected_id, None);

    let RefreshBeginOutcome::Started(ticket_1) = handle.begin_refresh(true, true) else {
        panic!("expected first refresh ticket");
    };

    let prepared_1 = handle
        .prepare_refresh_read(generation, ticket_1.refresh_id, &runner, None, &cancel)
        .await
        .expect("prepare first refresh");

    assert_eq!(prepared_1.entry_count(), 1);
    assert_eq!(handle.working_copy_revision(), 0);
    assert!(handle.working_copy_status().is_none());

    // 2. 在主线程提交准备好的快照前并发选中目标文件并打开大 Diff 放行开关。
    let modified_row = StatusRowId::new("hello.txt", StatusEntryKind::Tracked);
    handle.select_entry(Some(modified_row.clone()), vec![modified_row.clone()], None);
    handle.set_shows_large_diff(true);

    // 3. 提交刷新快照后，并发设置的选区与大 Diff 放行状态应完整保留。
    let outcome_1 =
        handle.commit_prepared_refresh(generation, ticket_1.refresh_id, &prepared_1, &[], false);

    assert_eq!(outcome_1.entry_count, 1);
    let applied_1 = outcome_1.applied.expect("first prepared commit applied");
    assert!(applied_1.status_changed);
    assert_eq!(applied_1.selected_id, Some(modified_row.clone()));
    assert!(!applied_1.selection_changed);
    assert!(outcome_1.changed_raw_porcelain.is_some());

    let diff_state = handle.diff_view_state();
    assert_eq!(diff_state.selected_id, Some(modified_row));
    assert!(diff_state.shows_large_diff);

    handle.finish_refresh(generation, ticket_1.refresh_id);

    // 4. 当 status_changed == false 且 include_porcelain_if_unchanged == true 时，仍应返回原始 porcelain 字节。
    let RefreshBeginOutcome::Started(ticket_2) = handle.begin_refresh(true, true) else {
        panic!("expected second refresh ticket");
    };

    let prepared_2 = handle
        .prepare_refresh_read(generation, ticket_2.refresh_id, &runner, None, &cancel)
        .await
        .expect("prepare second refresh");

    let outcome_2 =
        handle.commit_prepared_refresh(generation, ticket_2.refresh_id, &prepared_2, &[], true);

    let applied_2 = outcome_2.applied.expect("second prepared commit applied");
    assert!(!applied_2.status_changed);
    assert_eq!(
        outcome_2.changed_raw_porcelain.as_deref(),
        Some(prepared_2.raw_porcelain.as_slice())
    );

    handle.finish_refresh(generation, ticket_2.refresh_id);
    core.close();
}

#[test]
fn workspace_progress_tracks_writing_lifecycle_and_sync_steps() {
    assert_eq!(workspace_progress_for_sync_step(SyncStep::Fetch), None);
    assert_eq!(
        workspace_progress_for_sync_step(SyncStep::Pull),
        Some(WorkspaceProgressDescriptor::SyncPull)
    );
    assert_eq!(workspace_progress_for_sync_step(SyncStep::Push), None);

    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (generation, _, _) = handle.open(EngineRepositoryLocation::local("/tmp/progress-repo"));

    // 非写入态下调用 show / update_detail 均不写入。
    assert!(
        !handle.show_workspace_progress(Some(WorkspaceProgressDescriptor::SyncPull), generation)
    );
    assert!(!handle.update_workspace_progress_detail(Some("ignored".to_owned()), generation));

    // 以无整页进度开始写入（模拟 Sync 从 Fetch 开始）。
    assert!(handle.begin_writing(generation, None));
    assert!(handle.workspace_progress().is_none());
    assert!(!handle.update_workspace_progress_detail(Some("fetching".to_owned()), generation));

    // 进入 Pull 步骤挂载整页进度并写入实时末端行。
    assert!(
        handle
            .show_workspace_progress(workspace_progress_for_sync_step(SyncStep::Pull), generation)
    );
    assert!(
        handle.update_workspace_progress_detail(Some("Updating files 50%".to_owned()), generation)
    );
    assert_eq!(
        handle.workspace_progress().map(|p| (p.kind, p.detail)),
        Some((
            WorkspaceProgressDescriptor::SyncPull,
            Some("Updating files 50%".to_owned())
        ))
    );

    // 重复设置同一种类跳过写入（返回 false，不抹除 detail）。
    assert!(
        !handle.show_workspace_progress(Some(WorkspaceProgressDescriptor::SyncPull), generation)
    );
    assert!(handle.workspace_progress().is_some());

    // 进入 Push 步骤撤下整页进度。
    assert!(
        handle
            .show_workspace_progress(workspace_progress_for_sync_step(SyncStep::Push), generation)
    );
    assert!(handle.workspace_progress().is_none());

    // 错代次不生效，正确代次结束写入。
    assert!(!handle.end_writing(generation + 1));
    assert!(handle.end_writing(generation));
    assert!(!handle.is_writing());

    core.close();
}

#[test]
fn connection_recovery_gate_locks_can_write_and_verifies_checked_timestamp() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let remote = EngineRepositoryLocation::remote("host-a", "/srv/repo");
    let (gen_1, _, _) = handle.open(remote.clone());

    assert!(!handle.can_write());
    handle.update_connection_state(Some(SshConnectionState::Connected));
    assert!(handle.can_write());

    let interrupted = InterruptedWriteRecord {
        operation: OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit),
        branch: Some(BranchStatus {
            head: Some("main".to_owned()),
            oid: Some("aaaa1111".to_owned()),
            upstream: None,
            ahead: 0,
            behind: 0,
        }),
        interrupted_at_unix_secs: 1_700_000_100.0,
        remote_references: HashMap::from([(
            "refs/remotes/origin/main".to_owned(),
            "aaaa1111".to_owned(),
        )]),
    };

    // 写入中途断线登记中断记录并触发断线态。
    handle.record_interrupted_write(interrupted.clone());
    assert!(handle.is_awaiting_recovery());
    assert!(!handle.can_write());

    handle.update_connection_state(Some(SshConnectionState::Unavailable));
    assert!(!handle.can_write());

    // 底层连接先于核对变回 Connected 时，can_write 必须仍被 awaiting_recovery 锁住。
    handle.update_connection_state(Some(SshConnectionState::Connected));
    assert!(!handle.can_write());
    assert!(handle.is_awaiting_recovery());

    // 错代次的迟到核对必须被丢弃且保持锁住。
    let raw_snapshot = RemoteRecoverySnapshot {
        raw_status_porcelain_v2: b"# branch.oid bbbb2222\0# branch.head main\0".to_vec(),
        index_locked: false,
        merging: false,
        rebasing: false,
        checked_at_unix_secs: 1_700_000_100,
        checked_at_unix_secs_f64: 1_700_000_100.0,
        remote_references: vec![("refs/remotes/origin/main".to_owned(), "bbbb2222".to_owned())],
    };
    let fresh_recovery =
        RemoteRecoveryRecord::from_snapshot(&raw_snapshot).expect("parse recovery snapshot");

    assert!(
        handle
            .complete_reconnection_recovery(gen_1 + 99, Some(fresh_recovery.clone()), true)
            .is_none()
    );
    assert!(!handle.can_write());
    assert!(handle.interrupted_write().is_some());

    // 写入一条非 Waiting 暂存覆盖，验证重连核对完成后自动撤回。
    let file = make_entry(
        StatusEntryKind::Tracked,
        "f.txt",
        None,
        Some(FileChange::Modified),
    );
    assert!(handle.staging.submit(vec![file.clone()], true, true));
    handle.staging.mark_started();
    handle.staging.fail_or_cancel();
    assert!(handle.staging.is_row_busy(&StatusRowId::from_entry(&file)));

    // 核对时间戳 >= 中断时刻（相等边界）：解锁写入，返回 verified_recovery = Some(...)。
    let outcome = handle
        .complete_reconnection_recovery(gen_1, Some(fresh_recovery.clone()), true)
        .expect("complete recovery");
    assert!(handle.can_write());
    assert!(!handle.is_awaiting_recovery());
    assert!(handle.server_has_trash());
    assert_eq!(outcome.interrupted_write, Some(interrupted.clone()));
    assert_eq!(outcome.verified_recovery, Some(fresh_recovery));
    assert!(!handle.staging.is_row_busy(&StatusRowId::from_entry(&file)));

    // 早于中断时刻的陈旧核对或无核对快照应返回 verified_recovery = None。
    handle.record_interrupted_write(interrupted);
    assert!(!handle.can_write());
    let stale_recovery = RemoteRecoveryRecord {
        status: Arc::new(make_status(Some("main"), Some("aaaa1111"), Vec::new())),
        index_locked: false,
        merging: false,
        rebasing: false,
        checked_at_unix_secs: 1_700_000_099.0,
        remote_references: HashMap::new(),
    };
    let stale_outcome = handle
        .complete_reconnection_recovery(gen_1, Some(stale_recovery), false)
        .expect("complete stale recovery");
    assert!(handle.can_write());
    assert!(!handle.server_has_trash());
    assert!(stale_outcome.verified_recovery.is_none());

    // open / detach / close 清空全部连接与恢复状态。
    handle.record_interrupted_write(InterruptedWriteRecord {
        operation: OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit),
        branch: None,
        interrupted_at_unix_secs: 1_700_000_200.0,
        remote_references: HashMap::new(),
    });
    handle.detach_repository();
    assert!(handle.connection_state().is_none());
    assert!(!handle.server_has_trash());
    assert!(handle.interrupted_write().is_none());
    assert!(handle.recovery().is_none());
    assert!(!handle.is_awaiting_recovery());

    core.close();
}

#[test]
fn commit_message_pure_functions_preserve_indentation_and_handle_comments() {
    // 正文仅去首尾换行，绝不破坏首行缩进空格与 Tab。
    let (subject, body) =
        split_commit_message("Fix parser\n\n\r\n  indented line\n\tsecond\u{2028}");
    assert_eq!(subject, "Fix parser");
    assert_eq!(body, "  indented line\n\tsecond");

    // 单行消息无正文。
    assert_eq!(
        split_commit_message("Only subject"),
        ("Only subject".to_owned(), String::new())
    );

    // 拼接遵守 NFC 与换行规则。
    assert_eq!(format_commit_message("Title", ""), "Title\n");
    assert_eq!(
        format_commit_message("Cafe\u{0301}", "Body"),
        "Caf\u{00e9}\n\nBody\n"
    );

    assert!(has_commit_comments("msg\n# comment", Some("#")));
    assert!(!has_commit_comments("msg\n# comment", None));
    assert_eq!(
        removing_commit_comments("msg\n# comment\n  # indented", Some("#")),
        "msg\n  # indented"
    );

    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (generation, _, _) = handle.open(EngineRepositoryLocation::local("/tmp/msg-plan"));

    // 未读到 commit_configuration 时默认注释前缀 "#"，全部为注释且 strips_comments = true 时即使 !warns_comments 仍需询问。
    handle.set_commit_message("# comment only", "");
    let prompt_when_empty = handle.prepare_commit_message_plan(None, false, true);
    assert_eq!(
        prompt_when_empty,
        CommitMessagePlan::NeedsPrompt {
            stripped: String::new(),
            original: "# comment only\n".to_owned(),
            stripped_is_empty: true,
        }
    );

    // warns_comments = false 且 strips_comments = true、剥离后非空时直接删除注释。
    let auto_strip = handle.prepare_commit_message_plan(Some("Title\n# comment"), false, true);
    assert_eq!(auto_strip, CommitMessagePlan::Ready("Title".to_owned()));

    // 读到 comment_prefix = None (auto) 时无注释行。
    handle.apply_commit_configuration(
        generation,
        CommitConfiguration {
            user_name: Some("Alice".to_owned()),
            user_email: Some("alice@example.com".to_owned()),
            signing_key: None,
            signing_format: SigningFormat::OpenPgp,
            signs_commits: false,
            comment_prefix: None,
            has_commit_hooks: false,
        },
    );
    let auto_mode = handle.prepare_commit_message_plan(Some("# treated as body\n"), true, true);
    assert_eq!(
        auto_mode,
        CommitMessagePlan::Ready("# treated as body\n".to_owned())
    );

    core.close();
}

#[test]
fn commit_draft_modes_amend_quick_release_merge_sequence_and_abort() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (generation, _, _) = handle.open(EngineRepositoryLocation::local("/tmp/commit-modes"));

    let entry = make_entry(
        StatusEntryKind::Tracked,
        "a.txt",
        Some(FileChange::Modified),
        None,
    );

    let refresh_head = |oid: &str| {
        let RefreshBeginOutcome::Started(ticket) = handle.begin_refresh(true, true) else {
            panic!("expected refresh ticket");
        };
        let status = Arc::new(make_status(Some("main"), Some(oid), vec![entry.clone()]));
        handle
            .apply_refresh_snapshot(generation, ticket.refresh_id, status, None, &[], None, None)
            .expect("apply status");
        handle.finish_refresh(generation, ticket.refresh_id);
    };

    refresh_head("11111111");

    let normal_context = WorkingCopyContext {
        last_message: "Last commit\n\nOld body".to_owned(),
        operation: None,
        progress: None,
        prepared_message: String::new(),
    };
    let (ctx_gen, covered) = handle.begin_context_read();
    assert!(handle.apply_context(ctx_gen, &covered, normal_context.clone()));

    // 普通 <-> 修补往返。
    handle.set_commit_message("Draft title", "Draft body");
    assert!(handle.set_amend(true));
    let state = handle.commit_state();
    assert!(state.amend);
    assert_eq!(state.commit_subject, "Last commit");
    assert_eq!(state.commit_body, "Old body");
    assert_eq!(
        state.original_draft,
        Some(("Draft title".to_owned(), "Draft body".to_owned()))
    );

    // 取消修补恢复普通草稿。
    assert!(handle.set_amend(false));
    assert_eq!(handle.commit_state().commit_subject, "Draft title");
    assert!(handle.commit_state().original_draft.is_none());

    // 修补失败保留修补草稿与 amend 状态。
    assert!(handle.set_amend(true));
    handle.set_commit_message("Edited amend", "");
    handle.set_skip_hooks(true);
    let attempt_fail = handle.begin_committing();
    assert!(handle.show_commit_progress(attempt_fail));
    assert!(handle.end_committing_if_matches(attempt_fail));
    assert!(handle.commit_state().amend);
    assert_eq!(handle.commit_state().commit_subject, "Edited amend");

    // 修补成功：进入重置窗口并在 reset_committed_message 时恢复进入修补前的普通草稿。
    let draft_to_restore = handle.amend_restoration_draft();
    assert_eq!(
        draft_to_restore,
        Some(("Draft title".to_owned(), "Draft body".to_owned()))
    );
    handle.begin_successful_commit_reset(draft_to_restore);
    assert!(handle.commit_state().is_awaiting_commit_reset);
    assert!(!handle.set_amend(false));
    handle.reset_committed_message();
    let after_amend = handle.commit_state();
    assert!(!after_amend.amend);
    assert!(!after_amend.skip_hooks);
    assert!(!after_amend.is_awaiting_commit_reset);
    assert_eq!(after_amend.commit_subject, "Draft title");
    assert_eq!(after_amend.commit_body, "Draft body");

    // ⌥ 快速修补提交后立即松开按键退出 amend，然后在延迟重置未完成前关仓（finalize_pending_commit_reset）。
    assert!(handle.set_amend(true));
    let quick_draft = handle.amend_restoration_draft();
    assert!(handle.set_amend(false));
    handle.set_commit_message("Committed quick amend", "");
    handle.begin_successful_commit_reset(quick_draft);
    assert!(handle.finalize_pending_commit_reset());
    assert_eq!(handle.commit_state().commit_subject, "Draft title");
    assert_eq!(handle.commit_state().commit_body, "Draft body");

    // 开启修补后进入合并模式：替换草稿并丢弃 original_draft。
    assert!(handle.set_amend(true));
    let merge_context = WorkingCopyContext {
        last_message: "Last commit".to_owned(),
        operation: Some(RepositoryOperationState::Merge),
        progress: Some(make_progress(RepositoryOperationState::Merge)),
        prepared_message: "Merge branch 'feature'".to_owned(),
    };
    let (ctx_gen, covered) = handle.begin_context_read();
    assert!(handle.apply_context(ctx_gen, &covered, merge_context));
    let after_merge = handle.commit_state();
    assert!(!after_merge.amend);
    assert!(after_merge.original_draft.is_none());
    assert_eq!(after_merge.commit_subject, "Merge branch 'feature'");

    // 用户改过合并信息后，外部中止合并（progress -> None）时保留用户修改。
    handle.set_commit_message("Custom merge note", "");
    let (ctx_gen, covered) = handle.begin_context_read();
    assert!(handle.apply_context(ctx_gen, &covered, normal_context.clone()));
    assert_eq!(handle.commit_state().commit_subject, "Custom merge note");

    // 序列步进：第 1 步 -> 第 2 步更换预填，未改过的预填在中止时自动清空。
    let mut seq_step_1 = make_progress(RepositoryOperationState::Rebase);
    seq_step_1.step = Some(1);
    seq_step_1.step_count = Some(2);
    seq_step_1.is_sequence = true;
    let mut seq_step_2 = seq_step_1.clone();
    seq_step_2.step = Some(2);
    seq_step_2.theirs = Some("3333333333333333".to_owned());

    let (ctx_gen, covered) = handle.begin_context_read();
    assert!(handle.apply_context(
        ctx_gen,
        &covered,
        WorkingCopyContext {
            last_message: "Last".to_owned(),
            operation: Some(RepositoryOperationState::Rebase),
            progress: Some(seq_step_1),
            prepared_message: "Step 1 msg".to_owned(),
        },
    ));
    assert_eq!(handle.commit_state().commit_subject, "Step 1 msg");

    let (ctx_gen, covered) = handle.begin_context_read();
    assert!(handle.apply_context(
        ctx_gen,
        &covered,
        WorkingCopyContext {
            last_message: "Last".to_owned(),
            operation: Some(RepositoryOperationState::Rebase),
            progress: Some(seq_step_2),
            prepared_message: "Step 2 msg".to_owned(),
        },
    ));
    assert_eq!(handle.commit_state().commit_subject, "Step 2 msg");

    // 序列外部中止后未改过的预填应自动清空。
    let (ctx_gen, covered) = handle.begin_context_read();
    assert!(handle.apply_context(ctx_gen, &covered, normal_context));
    assert_eq!(handle.commit_state().commit_subject, "");
    assert_eq!(handle.commit_state().commit_body, "");

    // edit 步下 HEAD 退回 edited_parent 时自动退出修补并恢复普通草稿。
    let mut edit_progress = make_progress(RepositoryOperationState::Rebase);
    edit_progress.edited_commit = Some("22222222".to_owned());
    edit_progress.edited_parent = Some("00000000".to_owned());
    edit_progress.step = Some(1);
    edit_progress.step_kind = Some(OperationStepKind::Editing);
    edit_progress.is_sequence = true;

    refresh_head("22222222");
    let edit_context = WorkingCopyContext {
        last_message: "Edited commit msg".to_owned(),
        operation: Some(RepositoryOperationState::Rebase),
        progress: Some(edit_progress),
        prepared_message: "Edit prefill".to_owned(),
    };
    let (ctx_gen, covered) = handle.begin_context_read();
    assert!(handle.apply_context(ctx_gen, &covered, edit_context.clone()));
    assert!(handle.is_head_amendable());
    handle.set_commit_message("My work draft", "");
    assert!(handle.set_amend(true));
    assert_eq!(handle.commit_state().commit_subject, "Edited commit msg");

    // HEAD 退回 edited_parent：刷新并重读 context 后自动退出 amend 并恢复普通草稿。
    refresh_head("00000000");
    assert!(!handle.is_head_amendable());
    let (ctx_gen, covered) = handle.begin_context_read();
    assert!(handle.apply_context(ctx_gen, &covered, edit_context));
    assert!(!handle.commit_state().amend);
    assert_eq!(handle.commit_state().commit_subject, "My work draft");

    // 切回仓库恢复已改的非空合并草稿时（previous == None）不被 context.prepared_message 覆盖。
    let (gen_2, _, _) = handle.open(EngineRepositoryLocation::local("/tmp/commit-restore"));
    handle.set_commit_message("Restored user merge draft", "");
    let (ctx_gen, covered) = handle.begin_context_read();
    assert_eq!(ctx_gen, gen_2);
    assert!(handle.apply_context(
        ctx_gen,
        &covered,
        WorkingCopyContext {
            last_message: "Base".to_owned(),
            operation: Some(RepositoryOperationState::Merge),
            progress: Some(make_progress(RepositoryOperationState::Merge)),
            prepared_message: "Git default merge msg".to_owned(),
        },
    ));
    assert_eq!(
        handle.commit_state().commit_subject,
        "Restored user merge draft"
    );

    core.close();
}

#[test]
fn pending_resolved_paths_and_conflict_banner_derivations() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (generation, _, _) = handle.open(EngineRepositoryLocation::local("/tmp/conflict-banner"));

    let conflict_a = make_entry(StatusEntryKind::Conflicted, "a.txt", None, None);
    let conflict_b = make_entry(StatusEntryKind::Conflicted, "b.txt", None, None);

    // 初始存在两个冲突文件且没有进行中操作。
    let RefreshBeginOutcome::Started(t0) = handle.begin_refresh(true, true) else {
        panic!("expected t0");
    };
    handle
        .apply_refresh_snapshot(
            generation,
            t0.refresh_id,
            Arc::new(make_status(
                Some("main"),
                Some("aaaa1111"),
                vec![conflict_a.clone(), conflict_b.clone()],
            )),
            None,
            &[],
            None,
            None,
        )
        .expect("t0 snapshot");
    handle.finish_refresh(generation, t0.refresh_id);
    assert_eq!(handle.conflict_paths(), None);
    assert_eq!(handle.theirs_label(&[]), ConflictSideLabel::Applied);

    // 进入变基冲突上下文。
    let mut rebase_progress = make_progress(RepositoryOperationState::Rebase);
    rebase_progress.branch = Some("refs/heads/feature/x".to_owned());
    rebase_progress.is_sequence = true;
    rebase_progress.step = Some(1);
    rebase_progress.step_count = Some(2);

    let (ctx_gen, covered) = handle.begin_context_read();
    assert!(handle.apply_context(
        ctx_gen,
        &covered,
        WorkingCopyContext {
            last_message: "base".to_owned(),
            operation: Some(RepositoryOperationState::Rebase),
            progress: Some(rebase_progress.clone()),
            prepared_message: "rebase step".to_owned(),
        },
    ));
    assert!(!handle.shows_commit_area());
    assert!(!handle.offers_skip());
    assert!(handle.continues_sequence());

    let refs = vec![
        make_ref("refs/heads/main", "aaaa1111"),
        make_ref("refs/remotes/origin/onto", "1111111111111111"),
    ];
    assert_eq!(
        handle.ours_label(&refs),
        ConflictSideLabel::Named("origin/onto".to_owned())
    );
    assert_eq!(
        handle.theirs_label(&refs),
        ConflictSideLabel::Named("feature/x".to_owned())
    );

    // 状态先消除 a.txt 冲突，此时 context 尚未重读。
    let RefreshBeginOutcome::Started(t1) = handle.begin_refresh(true, true) else {
        panic!("expected t1");
    };
    handle
        .apply_refresh_snapshot(
            generation,
            t1.refresh_id,
            Arc::new(make_status(
                Some("main"),
                Some("aaaa1111"),
                vec![conflict_b],
            )),
            None,
            &[],
            None,
            None,
        )
        .expect("t1 snapshot");
    handle.finish_refresh(generation, t1.refresh_id);
    assert_eq!(
        handle.resolved_conflict_paths(),
        HashSet::from(["a.txt".to_owned()])
    );
    assert_eq!(handle.resolved_conflict_count(), 1);
    assert_eq!(
        handle.conflict_paths(),
        Some(HashSet::from(["a.txt".to_owned(), "b.txt".to_owned()]))
    );

    // 启动 context 读取捕获 covered = { "a.txt" }；读取期间状态又消除 b.txt 冲突。
    let (ctx_gen_2, covered_2) = handle.begin_context_read();
    assert_eq!(covered_2, HashSet::from(["a.txt".to_owned()]));

    let RefreshBeginOutcome::Started(t2) = handle.begin_refresh(true, true) else {
        panic!("expected t2");
    };
    handle
        .apply_refresh_snapshot(
            generation,
            t2.refresh_id,
            Arc::new(make_status(Some("main"), Some("aaaa1111"), Vec::new())),
            None,
            &[],
            None,
            None,
        )
        .expect("t2 snapshot");
    handle.finish_refresh(generation, t2.refresh_id);

    assert!(handle.is_working_copy_clean());
    assert!(handle.commits_empty());
    assert!(handle.shows_commit_area());
    assert!(handle.offers_skip());
    assert_eq!(handle.resolved_conflict_count(), 2);

    // 晚到上下文只包含 resolve_undo: ["a.txt"]，应消解 a.txt 但保留晚于启动的 b.txt！
    let mut progress_with_a = rebase_progress.clone();
    progress_with_a.resolved_paths = vec!["a.txt".to_owned()];
    assert!(handle.apply_context(
        ctx_gen_2,
        &covered_2,
        WorkingCopyContext {
            last_message: "base".to_owned(),
            operation: Some(RepositoryOperationState::Rebase),
            progress: Some(progress_with_a),
            prepared_message: "rebase step".to_owned(),
        },
    ));
    assert_eq!(
        handle.commit_state().pending_resolved_paths,
        HashSet::from(["b.txt".to_owned()])
    );
    assert_eq!(
        handle.resolved_conflict_paths(),
        HashSet::from(["a.txt".to_owned(), "b.txt".to_owned()])
    );
    assert_eq!(handle.resolved_conflict_count(), 2);

    // 下一次上下文携带全部已解决路径，pending_resolved_paths 完全清空。
    let (ctx_gen_3, covered_3) = handle.begin_context_read();
    let mut progress_all = rebase_progress;
    progress_all.resolved_paths = vec!["a.txt".to_owned(), "b.txt".to_owned()];
    assert!(handle.apply_context(
        ctx_gen_3,
        &covered_3,
        WorkingCopyContext {
            last_message: "base".to_owned(),
            operation: Some(RepositoryOperationState::Rebase),
            progress: Some(progress_all),
            prepared_message: "rebase step".to_owned(),
        },
    ));
    assert!(handle.commit_state().pending_resolved_paths.is_empty());

    // 若 a.txt 被重新恢复冲突，resolved_conflict_count 应立即扣减。
    let RefreshBeginOutcome::Started(t3) = handle.begin_refresh(true, true) else {
        panic!("expected t3");
    };
    handle
        .apply_refresh_snapshot(
            generation,
            t3.refresh_id,
            Arc::new(make_status(
                Some("main"),
                Some("aaaa1111"),
                vec![conflict_a],
            )),
            None,
            &[],
            None,
            None,
        )
        .expect("t3 snapshot");
    handle.finish_refresh(generation, t3.refresh_id);
    assert_eq!(handle.resolved_conflict_count(), 1);

    core.close();
}

#[tokio::test]
async fn commit_configuration_and_svn_remotes_async_load_and_generation_isolation() {
    let repo = TempGitRepo::new();
    repo.write_file("README.md", b"hello\n");
    repo.commit_all("init");
    let runner = repo.runner();
    let cancel = CancelToken::new();

    for args in [
        vec!["config", "--local", "user.name", "Local User"],
        vec!["config", "--local", "user.email", "local@example.com"],
        vec![
            "config",
            "--local",
            "svn-remote.svn.url",
            "https://svn.example.com/repo",
        ],
        vec![
            "config",
            "--local",
            "svn-remote.svn.fetch",
            "trunk:refs/remotes/git-svn",
        ],
    ] {
        let owned: Vec<String> = args.into_iter().map(str::to_owned).collect();
        runner
            .run(&owned, None, cancel.clone())
            .await
            .expect("configure local repo");
    }

    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (generation, _, _) = handle.open(EngineRepositoryLocation::local(repo.path_str()));

    assert!(handle.load_commit_configuration(&runner, &cancel).await);
    assert_eq!(
        handle.committer(),
        ("Local User".to_owned(), "local@example.com".to_owned())
    );

    assert!(handle.load_svn_remotes(&runner, &cancel).await);
    assert_eq!(handle.commit_state().svn_remotes.len(), 1);
    assert_eq!(handle.commit_state().svn_remotes[0].id, "svn");

    // 注入带有 tracked_references 的 SVN 远端，校验 is_svn_tracking_reference。
    handle.apply_svn_remotes(
        generation,
        vec![SvnRemote {
            id: "svn".to_owned(),
            url: "https://svn.example.com/repo".to_owned(),
            mappings: vec![SvnMapping {
                path: "trunk".to_owned(),
                reference: "refs/remotes/git-svn".to_owned(),
            }],
            tracked_references: vec!["refs/remotes/git-svn".to_owned()],
        }],
        Some("svn".to_owned()),
    );
    assert!(handle.is_svn_tracking_reference("refs/remotes/git-svn"));
    assert!(!handle.is_svn_tracking_reference("refs/remotes/origin/main"));

    // 远端 runner 跳过 SVN 读取。
    let wrapper = WrapperBundle {
        filename: "test-wrapper".to_owned(),
        source: Vec::new(),
    };
    let ssh_runtime = Arc::new(SshRuntime::new(wrapper));
    let remote_runner = GitRunner::new_remote(
        GitLocation::Remote {
            host: "demo".to_owned(),
            path: "/srv/repo".to_owned(),
        },
        ssh_runtime.connection("demo", "/srv/repo", SshConfig::default()),
        Arc::new(GitRuntime::new()),
    );
    assert!(!handle.load_svn_remotes(&remote_runner, &cancel).await);

    // 切仓后旧代次配置与 SVN 注入应被忽略，并且已有数据已清空。
    handle.open(EngineRepositoryLocation::local("/tmp/other-repo"));
    assert_eq!(handle.committer(), (String::new(), String::new()));
    assert!(handle.commit_state().svn_remotes.is_empty());
    assert!(!handle.apply_commit_configuration(
        generation,
        CommitConfiguration {
            user_name: Some("Stale".to_owned()),
            user_email: None,
            signing_key: None,
            signing_format: SigningFormat::OpenPgp,
            signs_commits: false,
            comment_prefix: Some("#".to_owned()),
            has_commit_hooks: false,
        },
    ));
    assert!(!handle.apply_svn_remotes(generation, Vec::new(), None));

    core.close();
}

#[test]
fn apply_refresh_porcelain_and_commit_draft_snapshot_fast_paths() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (gen1, _, _) = handle.open(EngineRepositoryLocation::local("/tmp/fast-path"));

    let ticket1 = match handle.begin_refresh(true, true) {
        RefreshBeginOutcome::Started(ticket) => ticket,
        other => panic!("expected Started, got {other:?}"),
    };

    let raw_porcelain =
        b"# branch.oid 1111111111111111111111111111111111111111\0# branch.head main\0? draft.txt\0"
            .to_vec();
    let applied = handle
        .apply_refresh_porcelain(
            gen1,
            ticket1.refresh_id,
            raw_porcelain,
            &[StatusRowId {
                path: "extra.txt".to_owned(),
                kind: StatusEntryKind::Ignored,
            }],
            None,
            None,
        )
        .expect("apply_refresh_porcelain should succeed");

    assert!(applied.status_changed);
    assert_eq!(handle.working_copy_summary().entry_count, 1);

    let _ = handle.finish_refresh(gen1, ticket1.refresh_id);

    // 验证无效代次在解析前直接被拒绝。
    let ticket2 = match handle.begin_refresh(true, true) {
        RefreshBeginOutcome::Started(ticket) => ticket,
        other => panic!("expected Started, got {other:?}"),
    };
    assert!(
        handle
            .apply_refresh_porcelain(gen1 + 99, ticket2.refresh_id, b"".to_vec(), &[], None, None)
            .is_none()
    );
    let _ = handle.finish_refresh(gen1, ticket2.refresh_id);

    // 验证轻量草稿快照与按需读取字段同步一致。
    handle.set_commit_message("feat: fast draft", "body text");
    let attempt_id = handle.begin_committing();
    assert_eq!(handle.commit_attempt_id(), attempt_id);

    let draft = handle.commit_draft_state();
    assert_eq!(draft.commit_subject, "feat: fast draft");
    assert_eq!(draft.commit_body, "body text");
    assert!(draft.is_committing);
    assert!(!draft.shows_commit_progress);

    core.close();
}

#[test]
fn queued_commit_validation_enforces_attempt_isolation_preconditions_and_amend_head() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let (gen1, _, _) = handle.open(EngineRepositoryLocation::local(
        "/tmp/spooky-queued-commit-contract",
    ));

    let head_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let head_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    let apply_porcelain = |raw: Vec<u8>| {
        let ticket = match handle.begin_refresh(true, true) {
            RefreshBeginOutcome::Started(ticket) => ticket,
            other => panic!("expected Started, got {other:?}"),
        };
        let _ = handle
            .apply_refresh_porcelain(gen1, ticket.refresh_id, raw, &[], None, None)
            .expect("apply_refresh_porcelain should succeed");
        let _ = handle.finish_refresh(gen1, ticket.refresh_id);
    };

    // 1. 有暂存改动且标题非空时：入队前 `can_commit` 为真；进入提交中后 `can_commit` 拒绝重复点击，
    //    而 `can_execute_queued_commit` 仅放行当前匹配 `attempt_id` 与暂存索引基准的请求。
    apply_porcelain(
        format!(
            "# branch.oid {head_a}\0# branch.head main\01 M. N... 100644 100644 100644 \
             1111111111111111111111111111111111111111 2222222222222222222222222222222222222222 src/main.rs\0"
        )
        .into_bytes(),
    );

    let baseline_v1 = handle
        .staged_index_baseline()
        .expect("raw porcelain refresh should compute staged index baseline");

    handle.set_commit_message("feat: queued commit", "");
    assert!(handle.can_commit());

    let attempt1 = handle.begin_committing();
    assert!(
        !handle.can_commit(),
        "duplicate commit must be blocked while committing"
    );
    assert!(handle.can_execute_queued_commit(
        attempt1,
        "feat: queued commit",
        false,
        false,
        None,
        Some(&baseline_v1),
        true,
        None,
        None,
    ));
    assert!(!handle.can_execute_queued_commit(
        attempt1,
        "feat: queued commit",
        false,
        false,
        None,
        Some(&baseline_v1),
        true,
        Some(RepositoryOperationState::Merge),
        None,
    ));
    assert!(!handle.can_execute_queued_commit(
        attempt1 + 1,
        "feat: queued commit",
        false,
        false,
        None,
        Some(&baseline_v1),
        false,
        None,
        None,
    ));
    assert!(!handle.can_execute_queued_commit(
        attempt1,
        "   ",
        false,
        false,
        None,
        Some(&baseline_v1),
        false,
        None,
        None,
    ));

    // 同路径暂存对象哈希替换后，尽管 `has_staged_changes` 仍为真，但旧基准必须被拒绝。
    apply_porcelain(
        format!(
            "# branch.oid {head_a}\0# branch.head main\01 M. N... 100644 100644 100644 \
             1111111111111111111111111111111111111111 3333333333333333333333333333333333333333 src/main.rs\0"
        )
        .into_bytes(),
    );

    let baseline_v2 = handle
        .staged_index_baseline()
        .expect("updated porcelain should recompute baseline");
    assert_ne!(baseline_v1, baseline_v2);
    assert!(!handle.can_execute_queued_commit(
        attempt1,
        "feat: queued commit",
        false,
        false,
        None,
        Some(&baseline_v1),
        false,
        None,
        None,
    ));
    assert!(handle.can_execute_queued_commit(
        attempt1,
        "feat: queued commit",
        false,
        false,
        None,
        Some(&baseline_v2),
        false,
        None,
        None,
    ));

    // 2. 排队期间暂存被撤回后，普通提交出队校验必须拒绝执行。
    apply_porcelain(format!("# branch.oid {head_a}\0# branch.head main\0").into_bytes());

    assert!(!handle.can_execute_queued_commit(
        attempt1,
        "feat: queued commit",
        false,
        false,
        None,
        None,
        false,
        None,
        None,
    ));

    // 3. 排队期间出现新冲突后，出队校验必须拒绝执行。
    apply_porcelain(
        format!(
            "# branch.oid {head_a}\0# branch.head main\0u UU N... 100644 100644 100644 100644 \
             1111111111111111111111111111111111111111 2222222222222222222222222222222222222222 \
             3333333333333333333333333333333333333333 conflict.txt\0"
        )
        .into_bytes(),
    );

    assert!(!handle.can_execute_queued_commit(
        attempt1,
        "feat: queued commit",
        true,
        false,
        Some(head_a),
        None,
        false,
        None,
        None,
    ));

    // 4. 修补模式：HEAD 保持冻结的 `head_a` 时放行，移动为 `head_b` 或缺少期望 HEAD 时拒绝。
    apply_porcelain(format!("# branch.oid {head_a}\0# branch.head main\0").into_bytes());

    assert!(handle.can_execute_queued_commit(
        attempt1,
        "fix: amend head a",
        true,
        false,
        Some(head_a),
        None,
        false,
        None,
        None,
    ));
    assert!(!handle.can_execute_queued_commit(
        attempt1,
        "fix: amend without frozen head",
        true,
        false,
        None,
        None,
        false,
        None,
        None,
    ));

    apply_porcelain(format!("# branch.oid {head_b}\0# branch.head main\0").into_bytes());

    assert!(!handle.can_execute_queued_commit(
        attempt1,
        "fix: amend head a",
        true,
        false,
        Some(head_a),
        None,
        false,
        None,
        None,
    ));

    // 5. 取消旧尝试并立即开始新尝试：旧 `attempt1` 回调既无法通过出队校验，也无法清掉 `attempt2` 的状态。
    assert!(handle.end_committing_if_matches(attempt1));
    assert!(!handle.end_committing_if_matches(attempt1));

    let attempt2 = handle.begin_committing();
    assert!(!handle.end_committing_if_matches(attempt1));
    assert!(handle.commit_draft_state().is_committing);
    assert!(!handle.can_execute_queued_commit(
        attempt1,
        "fix: amend head b",
        true,
        false,
        Some(head_b),
        None,
        false,
        None,
        None,
    ));
    assert!(handle.can_execute_queued_commit(
        attempt2,
        "fix: amend head b",
        true,
        false,
        Some(head_b),
        None,
        false,
        None,
        None,
    ));

    // 6. 进入提交成功重置窗口后，任何排队尝试均不得再执行。
    handle.begin_successful_commit_reset(None);
    assert!(!handle.can_execute_queued_commit(
        attempt2,
        "fix: amend head b",
        true,
        false,
        Some(head_b),
        None,
        false,
        None,
        None,
    ));

    core.close();
}
