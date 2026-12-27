//! `session_availability`、`auto_fetch`、`mount_state` 及相关 `RepositoryEngineHandle` 集成单元测试（零真实延时）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::git::test_support::TempGitRepo;
use crate::hosting::{HostingAuthentication, HostingInstance, HostingUser};
use crate::references::snapshot::{ReferenceSnapshot, RepositoryReference};
use crate::references::worktrees::Worktree;
use crate::runtime::CancelToken;
use crate::ssh::SshConnectionState;
use crate::svn::{SvnMapping, SvnRemote};
use crate::working_copy::{
    BranchStatus, ConflictStages, ConflictVersion, FileChange, OperationProgress,
    RepositoryOperationState, StatusEntry, StatusEntryKind, WorkingCopyContext, WorkingCopyStatus,
};

use super::CoreEngine;
use super::auto_fetch::{
    AutoFetchCheckPlan, AutoFetchEngine, CHECK_INTERVAL_SECS, INITIAL_DELAY_SECS,
};
use super::credentials::{PullRequestAssociation, PullRequestAssociations};
use super::hosting_accounts::{ClockFn, parse_gitlab_instance};
use super::mount_state::{
    FolderProbeKind, LocalLocationFailureReason, LocalLocationFailureRecord, MountFinishOutcome,
    MountStateEngine, MountStatus, RemoteMountMethod, RevealFinderIssue, ServerLocalLocation,
    ServerLocalLocationMethod, ShowInFinderFlowEngine, ShowInFinderStep, ShowInFinderTransition,
};
use super::operation::{
    OperationDescriptor, SvnOperation, SyncOperationKind, WorkingCopyOperationKind,
};
use super::ports::{InMemoryPersistence, PersistencePort};
use super::repository_handle::RepositoryEngineEvent;
use super::session_availability::{EntryAvailabilityFlags, ReferenceCandidate};
use super::session_connection::RemoteRecoveryRecord;
use super::storage::RemoteFetchTimesEngine;
use super::wire::EngineRepositoryLocation;
use super::write_queue::WriteQueueItemSpec;

/// 构造测试用标准仓库引用。
fn make_ref(
    id: &str,
    oid: &str,
    upstream: Option<&str>,
    symbolic_target: Option<&str>,
) -> RepositoryReference {
    RepositoryReference {
        id: id.to_owned(),
        object_id: oid.to_owned(),
        object_type: "commit".to_owned(),
        upstream: upstream.map(str::to_owned),
        upstream_remote: None,
        upstream_branch: None,
        symbolic_target: symbolic_target.map(str::to_owned),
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
    conflict: Option<ConflictStages>,
) -> StatusEntry {
    StatusEntry {
        kind,
        path: path.to_owned(),
        original_path: None,
        staged,
        unstaged,
        conflict,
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
fn make_progress(
    state: RepositoryOperationState,
    resolved_paths: Vec<String>,
) -> OperationProgress {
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
        resolved_paths,
        is_apply_backend: false,
    }
}

/// 构造测试用 Git 账号用户。
fn make_user(username: &str) -> HostingUser {
    HostingUser {
        username: username.to_owned(),
        name: None,
        avatar_url: None,
    }
}

/// 构造测试用可手动推进的 Unix 秒时钟。
fn make_manual_clock(initial: f64) -> (Arc<Mutex<f64>>, ClockFn) {
    let now = Arc::new(Mutex::new(initial));
    let now_for_fn = Arc::clone(&now);
    let clock: ClockFn = Arc::new(move || *now_for_fn.lock().expect("clock lock poisoned"));
    (now, clock)
}

#[test]
fn availability_matrix_connection_write_queue_and_snapshots() {
    let engine = CoreEngine::in_memory();
    let handle = engine.open_repository_handle();

    // 1. 未开仓：全部可用性均应为假。
    assert!(!handle.can_write());
    assert!(!handle.can_write_files());
    assert!(!handle.can_toggle_staging());
    assert!(!handle.has_user_write());
    assert!(!handle.is_working_copy_locked());
    assert!(!handle.has_remotes());
    assert!(!handle.push_publishes_repository());
    assert!(!handle.has_current_branch());
    assert_eq!(handle.current_branch_id(), "");
    assert!(!handle.can_fetch());
    assert!(!handle.can_pull());
    assert!(!handle.can_push());
    assert!(!handle.can_push_head(Some(true)));
    assert!(!handle.can_publish_repository(Some(true)));
    assert!(!handle.can_publish());
    assert!(!handle.can_merge());
    assert!(!handle.can_sync());
    assert!(!handle.can_rebase());
    assert!(!handle.can_push_revision());
    assert!(!handle.can_create_branch());
    assert!(!handle.can_create_branch_from_reference());
    assert!(!handle.can_use_svn(SvnOperation::Fetch, "git-svn"));

    // 2. 远端仓库：未连接、Connected 但 awaiting_recovery 未解锁、解锁后恢复可写。
    let remote_loc = EngineRepositoryLocation::Remote {
        host: "box".to_owned(),
        path: "/srv/repo".to_owned(),
    };
    let (generation, _, _) = handle.open(remote_loc.clone());
    assert!(!handle.can_write());

    handle.update_connection_state(Some(SshConnectionState::Connected));
    assert!(handle.can_write());

    handle.record_interrupted_write(super::session_connection::InterruptedWriteRecord {
        operation: OperationDescriptor::Sync(SyncOperationKind::Push),
        branch: None,
        interrupted_at_unix_secs: 100.0,
        remote_references: HashMap::new(),
    });
    assert!(handle.is_awaiting_recovery());
    assert!(!handle.can_write());

    let recovery = RemoteRecoveryRecord {
        status: Arc::new(make_status(Some("main"), Some("aaaa1111"), Vec::new())),
        index_locked: false,
        merging: false,
        rebasing: false,
        checked_at_unix_secs: 105.0,
        remote_references: HashMap::new(),
    };
    assert!(
        handle
            .complete_reconnection_recovery(generation, Some(recovery), false)
            .is_some()
    );
    assert!(!handle.is_awaiting_recovery());
    assert!(handle.can_write());

    // 3. 本机仓库 + 写队列忙碌情形（改工作区 vs 不改工作区 vs 本会话暂存）。
    let local_loc = EngineRepositoryLocation::Local {
        path: "/tmp/local-repo".to_owned(),
    };
    let (generation, _, _) = handle.open(local_loc.clone());
    assert!(handle.can_write());

    let unstaged_entry = make_entry(
        StatusEntryKind::Tracked,
        "a.txt",
        None,
        Some(FileChange::Modified),
        None,
    );
    let staged_entry = make_entry(
        StatusEntryKind::Tracked,
        "b.txt",
        Some(FileChange::Modified),
        None,
        None,
    );

    // 其他人执行改工作区操作：文件列表锁定，暂存开关同样不可点。
    assert!(engine.write_queue.begin(WriteQueueItemSpec {
        slot_id: 0,
        id: "other-write-1".to_owned(),
        location: local_loc.clone(),
        owner_id: Some("other-owner".to_owned()),
        owner_generation: Some(1),
        operation: OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Discard),
        is_background: false,
        touches_working_copy: true,
    }));
    assert!(handle.has_user_write());
    assert!(handle.is_working_copy_locked());
    assert!(!handle.can_write_files());
    assert!(!handle.can_toggle_staging());
    assert!(!handle.can_stage_entries(std::slice::from_ref(&unstaged_entry)));
    engine.write_queue.finish(&local_loc, "other-write-1");

    // 不改工作区的操作（AutoFetch）：不锁工作区，且不计为用户写操作。
    assert!(engine.write_queue.begin(WriteQueueItemSpec {
        slot_id: 0,
        id: "auto-fetch-1".to_owned(),
        location: local_loc.clone(),
        owner_id: Some("auto-fetch".to_owned()),
        owner_generation: Some(1),
        operation: OperationDescriptor::Sync(SyncOperationKind::AutoFetch),
        is_background: true,
        touches_working_copy: false,
    }));
    assert!(!handle.has_user_write());
    assert!(!handle.is_working_copy_locked());
    assert!(handle.can_write_files());
    assert!(handle.can_stage_entries(std::slice::from_ref(&unstaged_entry)));
    engine.write_queue.finish(&local_loc, "auto-fetch-1");

    // 本会话正在执行暂存：不锁文件列表（文件名不变灰），can_write_files 为假，但 can_toggle_staging 为真。
    assert!(engine.write_queue.begin(WriteQueueItemSpec {
        slot_id: 0,
        id: "own-stage-1".to_owned(),
        location: local_loc.clone(),
        owner_id: Some(handle.id().to_owned()),
        owner_generation: Some(generation),
        operation: OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Stage),
        is_background: false,
        touches_working_copy: true,
    }));
    assert!(handle.has_user_write());
    assert!(!handle.is_working_copy_locked());
    assert!(!handle.can_write_files());
    assert!(handle.can_toggle_staging());
    assert!(!handle.can_stage_entries(std::slice::from_ref(&unstaged_entry)));
    assert!(!handle.can_unstage_entries(std::slice::from_ref(&staged_entry)));
    engine.write_queue.finish(&local_loc, "own-stage-1");

    // 4. 引用快照未加载 vs 空远端（pushPublishesRepository）vs 有远端。
    let begin_ticket = match handle.begin_refresh(true, false) {
        super::session_refresh::RefreshBeginOutcome::Started(ticket) => ticket,
        other => panic!("unexpected begin_refresh outcome: {other:?}"),
    };
    let status = Arc::new(make_status(
        Some("main"),
        Some("1234567890abcdef"),
        vec![unstaged_entry, staged_entry],
    ));
    assert!(
        handle
            .apply_refresh_snapshot(
                begin_ticket.generation,
                begin_ticket.refresh_id,
                status,
                None,
                &[],
                None,
                None,
            )
            .is_some()
    );
    handle.finish_refresh(begin_ticket.generation, begin_ticket.refresh_id);

    // 未加载引用快照前，pushPublishesRepository 必须为 false，canPushHead 为 false。
    assert!(!handle.is_reference_snapshot_loaded());
    assert!(!handle.has_remotes());
    assert!(!handle.push_publishes_repository());
    assert!(!handle.can_fetch());
    assert!(!handle.can_push());
    assert!(!handle.can_push_head(Some(true)));

    // 加载空远端快照：pushPublishesRepository 为 true，canPushHead 随是否有托管账号切换。
    assert!(handle.sync_reference_summary(
        generation,
        Vec::new(),
        Vec::new(),
        HashSet::from(["refs/heads/main".to_owned()]),
        HashSet::new(),
    ));
    assert!(handle.is_reference_snapshot_loaded());
    assert!(!handle.has_remotes());
    assert!(handle.push_publishes_repository());
    assert!(!handle.can_push());
    assert!(!handle.can_publish_repository(None));
    assert!(!handle.can_push_head(None));
    assert!(handle.can_publish_repository(Some(true)));
    assert!(handle.can_push_head(Some(true)));

    // 注入真实托管账号，验证无需 override 时自动读取 HostingAccountsEngine。
    engine
        .hosting_accounts
        .save_token(
            &make_user("alice"),
            &HostingInstance::github(),
            HostingAuthentication::OAuth,
            "gho_alice",
        )
        .expect("save github account");
    assert!(handle.can_publish_repository(None));
    assert!(handle.can_push_head(None));

    // 切换为有远端快照。
    let snapshot = ReferenceSnapshot {
        references: vec![
            make_ref(
                "refs/heads/main",
                "1111",
                Some("refs/remotes/origin/main"),
                None,
            ),
            make_ref("refs/heads/feature", "2222", None, None),
            make_ref("refs/remotes/origin/main", "1111", None, None),
            make_ref(
                "refs/remotes/origin/HEAD",
                "1111",
                None,
                Some("refs/remotes/origin/main"),
            ),
        ],
        remotes: vec!["origin".to_owned()],
        metadata: HashMap::new(),
        remote_settings_digests: HashMap::new(),
    };
    assert!(handle.sync_from_reference_snapshot(
        generation,
        &snapshot,
        vec!["https://github.com/octocat/hello.git".to_owned()],
    ));
    assert!(handle.has_remotes());
    assert!(!handle.push_publishes_repository());
    assert!(handle.can_fetch());
    assert!(handle.can_pull());
    assert!(handle.can_push());
    assert!(handle.can_push_head(Some(false)));
    assert!(handle.can_publish());
    assert!(handle.can_merge());
    assert!(handle.can_sync());
    assert!(handle.can_rebase());
    assert!(handle.can_push_revision());
    assert!(handle.can_create_branch());
    assert!(handle.can_create_branch_from_reference());

    // 5. PR 创建账号匹配：github.com 命中已登录账号，self-hosted 仅在配置关联后命中。
    assert!(handle.can_create_pull_request(None));
    assert!(!handle.can_create_pull_request(Some(&[
        "https://gitlab.example.com/team/app.git".to_owned(),
    ])));
    assert!(
        !handle
            .can_create_pull_request(Some(&["https://git.corp.invalid/team/app.git".to_owned(),]))
    );

    let corp_instance = parse_gitlab_instance("https://git.corp.invalid").expect("valid instance");
    let corp_account = engine
        .hosting_accounts
        .save_token(
            &make_user("bob"),
            &corp_instance,
            HostingAuthentication::PersonalAccessToken,
            "glpat_bob",
        )
        .expect("save corp account");
    let _ = PullRequestAssociations::set(
        Some(PullRequestAssociation {
            account: corp_account.id,
            project: Some("team/app".to_owned()),
        }),
        "https://git.corp.invalid/team/app.git",
        engine.persistence.as_ref(),
    );
    assert!(
        handle
            .can_create_pull_request(Some(&["https://git.corp.invalid/team/app.git".to_owned(),]))
    );

    // 6. 分离仓库后重置引用摘要。
    handle.detach_repository();
    assert!(!handle.is_reference_snapshot_loaded());
    assert!(!handle.has_remotes());
    assert!(!handle.push_publishes_repository());

    engine.close();
}

#[test]
fn availability_matrix_branches_references_entries_conflicts_and_svn() {
    let engine = CoreEngine::in_memory();
    let handle = engine.open_repository_handle();
    let local_loc = EngineRepositoryLocation::Local {
        path: "/tmp/repo-b".to_owned(),
    };
    let (generation, _, _) = handle.open(local_loc);

    // 辅助函数：快速应用状态快照。
    let apply_status = |status: WorkingCopyStatus| {
        let ticket = match handle.begin_refresh(true, false) {
            super::session_refresh::RefreshBeginOutcome::Started(t) => t,
            other => panic!("unexpected refresh state: {other:?}"),
        };
        assert!(
            handle
                .apply_refresh_snapshot(
                    ticket.generation,
                    ticket.refresh_id,
                    Arc::new(status),
                    None,
                    &[],
                    None,
                    None,
                )
                .is_some()
        );
        handle.finish_refresh(ticket.generation, ticket.refresh_id);
    };

    // 未出生分支（head 存在但 oid 为空）：不可拉取 / 推送 / 合并 / 建分支，但可从引用建分支。
    apply_status(make_status(Some("main"), None, Vec::new()));
    assert!(!handle.has_current_branch());
    assert_eq!(handle.current_branch_id(), "refs/heads/main");
    assert!(!handle.can_pull());
    assert!(!handle.can_push());
    assert!(!handle.can_push_revision());
    assert!(!handle.can_create_branch());
    assert!(handle.can_create_branch_from_reference());

    // 分离 HEAD（oid 存在但 head 为空）：可从 HEAD 建分支与推版本，不可拉取 / 推送 / 合并 / 同步。
    apply_status(make_status(None, Some("abcdef12"), Vec::new()));
    assert!(!handle.has_current_branch());
    assert_eq!(handle.current_branch_id(), "");
    assert!(!handle.can_pull());
    assert!(!handle.can_push());
    assert!(!handle.can_merge());
    assert!(!handle.can_sync());
    assert!(handle.can_push_revision());
    assert!(handle.can_create_branch());

    // 正常附着分支 + 引用快照。
    apply_status(make_status(Some("main"), Some("abcdef12"), Vec::new()));
    assert!(handle.sync_reference_summary(
        generation,
        vec!["origin".to_owned()],
        Vec::new(),
        HashSet::from(["refs/heads/main".to_owned(), "refs/heads/topic".to_owned()]),
        HashSet::from(["refs/remotes/origin/main".to_owned()]),
    ));
    assert!(handle.has_current_branch());

    let current_ref = ReferenceCandidate {
        id: "refs/heads/main".to_owned(),
        is_local: true,
        is_remote: false,
        upstream: Some("refs/remotes/origin/main".to_owned()),
    };
    let topic_ref = ReferenceCandidate {
        id: "refs/heads/topic".to_owned(),
        is_local: true,
        is_remote: false,
        upstream: Some("refs/remotes/origin/deleted".to_owned()),
    };
    let remote_ref = ReferenceCandidate {
        id: "refs/remotes/origin/main".to_owned(),
        is_local: false,
        is_remote: true,
        upstream: None,
    };

    assert!(!handle.can_checkout_reference(&current_ref));
    assert!(handle.can_checkout_reference(&topic_ref));
    assert!(handle.can_checkout_reference(&remote_ref));

    assert!(!handle.can_merge_reference(&current_ref));
    assert!(handle.can_merge_reference(&topic_ref));
    assert!(handle.can_merge_reference(&remote_ref));

    assert!(!handle.can_pull_from_reference(&current_ref));
    assert!(handle.can_pull_from_reference(&remote_ref));

    assert!(handle.can_push_reference(&current_ref));
    assert!(!handle.can_push_reference(&remote_ref));
    assert!(handle.can_force_push_reference(&current_ref));
    assert!(!handle.can_force_push_reference(&topic_ref));

    assert!(handle.can_track_reference(&remote_ref));
    assert!(!handle.can_track_reference(&topic_ref));

    assert!(!handle.can_delete_references(&[]));
    assert!(!handle.can_delete_references(std::slice::from_ref(&current_ref)));
    assert!(!handle.can_delete_references(std::slice::from_ref(&remote_ref)));
    assert!(!handle.can_delete_references(&[topic_ref.clone(), current_ref.clone()]));
    assert!(handle.can_delete_references(std::slice::from_ref(&topic_ref)));

    // 视图草稿恢复接口验证。
    handle.restore_commit_draft(
        "fix: 标题",
        "正文内容",
        true,
        Some(("草稿标题".to_owned(), "草稿正文".to_owned())),
    );
    let snap = handle.commit_state();
    assert_eq!(snap.commit_subject, "fix: 标题");
    assert_eq!(snap.commit_body, "正文内容");
    assert!(snap.amend);
    assert_eq!(
        snap.original_draft,
        Some(("草稿标题".to_owned(), "草稿正文".to_owned()))
    );

    // 冲突 4 版本与进行中操作阻塞验证。
    let (ctx_gen, covered) = handle.begin_context_read();
    let context = WorkingCopyContext {
        last_message: "last\n".to_owned(),
        operation: Some(RepositoryOperationState::Merge),
        progress: Some(make_progress(
            RepositoryOperationState::Merge,
            vec!["resolved.txt".to_owned()],
        )),
        prepared_message: "Merge branch 'topic'\n".to_owned(),
    };
    assert!(handle.apply_context(ctx_gen, &covered, context));

    // 进行中操作阻塞当前分支同步、建分支与检出，但不阻塞 can_push。
    assert!(!handle.has_current_branch());
    assert!(!handle.can_create_branch());
    assert!(!handle.can_create_branch_from_reference());
    assert!(!handle.can_checkout_reference(&topic_ref));
    assert!(!handle.can_track_reference(&remote_ref));
    assert!(handle.can_push());

    let conflicted_only_ours = make_entry(
        StatusEntryKind::Conflicted,
        "conflict.txt",
        None,
        None,
        Some(ConflictStages {
            base: None,
            ours: Some("1111".to_owned()),
            theirs: None,
            exists_in_worktree: true,
            base_mode: None,
            ours_mode: Some("100644".to_owned()),
            theirs_mode: None,
        }),
    );
    let resolved_entry = make_entry(
        StatusEntryKind::Tracked,
        "resolved.txt",
        Some(FileChange::Modified),
        None,
        None,
    );
    let ignored_entry = make_entry(StatusEntryKind::Ignored, "build.log", None, None, None);
    let unchanged_entry = make_entry(StatusEntryKind::Unchanged, "keep.txt", None, None, None);
    let untracked_entry = make_entry(StatusEntryKind::Untracked, "new.txt", None, None, None);

    // 条目级 & O(1) 标志版。
    assert!(handle.can_stage_entries(std::slice::from_ref(&conflicted_only_ours)));
    assert!(handle.can_stage_entries(std::slice::from_ref(&untracked_entry)));
    assert!(!handle.can_stage_entries(std::slice::from_ref(&unchanged_entry)));
    assert!(!handle.can_unstage_entries(std::slice::from_ref(&conflicted_only_ours)));
    assert!(handle.can_unstage_entries(std::slice::from_ref(&resolved_entry)));
    assert!(!handle.can_discard_entries(&[ignored_entry, unchanged_entry]));
    assert!(handle.can_discard_entries(std::slice::from_ref(&untracked_entry)));
    assert!(handle.can_resolve_entries(std::slice::from_ref(&conflicted_only_ours)));
    assert!(!handle.can_resolve_entries(std::slice::from_ref(&resolved_entry)));

    let flags = EntryAvailabilityFlags::from_entries(&[
        conflicted_only_ours.clone(),
        resolved_entry.clone(),
    ]);
    assert!(handle.can_stage_flags(flags));
    assert!(handle.can_unstage_flags(flags));
    assert!(handle.can_discard_flags(flags));
    assert!(handle.can_resolve_flags(flags));
    assert!(!handle.can_resolve_flags(EntryAvailabilityFlags::default()));

    // 冲突恢复 4 版本：resolved.txt 可恢复为 Unmerged，conflict.txt 可恢复 Ours 与 Unmerged 但缺 Theirs/Base。
    assert!(handle.can_restore_conflicts(
        std::slice::from_ref(&resolved_entry),
        ConflictVersion::Unmerged
    ));
    assert!(
        !handle.can_restore_conflicts(std::slice::from_ref(&resolved_entry), ConflictVersion::Ours)
    );
    assert!(handle.can_restore_conflicts(
        std::slice::from_ref(&conflicted_only_ours),
        ConflictVersion::Ours
    ));
    assert!(!handle.can_restore_conflicts(
        std::slice::from_ref(&conflicted_only_ours),
        ConflictVersion::Theirs
    ));
    assert!(!handle.can_restore_conflicts(
        std::slice::from_ref(&conflicted_only_ours),
        ConflictVersion::Base
    ));
    assert!(handle.can_restore_conflict_flags(false, false, false, true, ConflictVersion::Base));
    assert!(!handle.can_restore_conflict_flags(false, false, false, true, ConflictVersion::Theirs));

    // SVN 4 操作矩阵：未 pending 时 Publish 允许、Verify 禁用；pending 后 Publish 禁用、匹配远端 Verify 允许。
    let svn_remote = SvnRemote {
        id: "svn".to_owned(),
        url: "https://svn.example.com/repo".to_owned(),
        mappings: vec![SvnMapping {
            path: "trunk".to_owned(),
            reference: "refs/remotes/git-svn".to_owned(),
        }],
        tracked_references: vec!["refs/remotes/git-svn".to_owned()],
    };
    assert!(handle.apply_svn_remotes(generation, vec![svn_remote.clone()], None));
    assert!(handle.can_use_svn(SvnOperation::Fetch, "svn"));
    assert!(handle.can_use_svn(SvnOperation::Update, "svn"));
    assert!(handle.can_use_svn(SvnOperation::Publish, "svn"));
    assert!(!handle.can_use_svn(SvnOperation::Verify, "svn"));
    assert!(!handle.can_use_svn(SvnOperation::Fetch, "other"));

    assert!(handle.apply_svn_remotes(generation, vec![svn_remote], Some("svn".to_owned())));
    assert!(handle.can_use_svn(SvnOperation::Fetch, "svn"));
    assert!(handle.can_use_svn(SvnOperation::Update, "svn"));
    assert!(!handle.can_use_svn(SvnOperation::Publish, "svn"));
    assert!(handle.can_use_svn(SvnOperation::Verify, "svn"));
    assert!(!handle.can_use_svn(SvnOperation::Verify, "other"));

    // 远端仓库不支持 SVN。
    handle.open(EngineRepositoryLocation::Remote {
        host: "box".to_owned(),
        path: "/srv/repo".to_owned(),
    });
    handle.update_connection_state(Some(SshConnectionState::Connected));
    assert!(!handle.can_use_svn(SvnOperation::Fetch, "svn"));

    engine.close();
}

#[tokio::test]
async fn auto_fetch_condition_matrix_and_real_repo_filtering() {
    let engine = CoreEngine::in_memory();
    let handle = engine.open_repository_handle();
    let (clock_now, clock) = make_manual_clock(1_000.0);
    let scheduler = AutoFetchEngine::new(Arc::clone(&handle), Arc::clone(&engine.settings), clock);

    engine.settings.set_auto_fetch_interval(300);
    scheduler.start();
    assert!(scheduler.is_started());
    assert_eq!(scheduler.next_check(), Some(1_000.0 + INITIAL_DELAY_SECS));

    // 未打开仓库或未显示仓库时返回 Skip，并按 CHECK_INTERVAL_SECS 推进周期。
    assert_eq!(
        scheduler.prepare_check(1_010.0, false, true),
        AutoFetchCheckPlan::Skip
    );
    assert_eq!(scheduler.next_check(), Some(1_010.0 + CHECK_INTERVAL_SECS));

    // 打开远端仓库但尚未连接且未加载引用快照：进入获取保留待执行状态等待就绪。
    let remote_loc = EngineRepositoryLocation::Remote {
        host: "box".to_owned(),
        path: "/srv/app".to_owned(),
    };
    let (generation, _, _) = handle.open(remote_loc.clone());

    *clock_now.lock().expect("clock lock") = 1_200.0;
    engine.settings.set_auto_fetch_interval(0);
    scheduler.entered();
    assert!(scheduler.is_pending_enter_fetch());
    assert_eq!(scheduler.next_check(), Some(1_200.0));

    // 未加载快照且未连接：返回 DeferredUntilReady，且 is_pending_enter_fetch 与 next_check 保持不变。
    assert_eq!(
        scheduler.prepare_check(1_200.0, true, true),
        AutoFetchCheckPlan::DeferredUntilReady
    );
    assert!(scheduler.is_pending_enter_fetch());
    assert_eq!(scheduler.next_check(), Some(1_200.0));

    // 在就绪前关闭 fetches_on_enter：立即取消进入获取，interval 为 0 时 next_check 变 None。
    engine.settings.set_fetches_on_enter(false);
    assert!(!scheduler.is_pending_enter_fetch());
    assert_eq!(scheduler.next_check(), None);
    assert_eq!(
        scheduler.prepare_check(1_200.0, true, true),
        AutoFetchCheckPlan::Skip
    );

    // 重新开启 fetches_on_enter：进入时获取不受 Never(0) 限制，期间修改间隔保留待执行状态。
    engine.settings.set_fetches_on_enter(true);
    scheduler.entered();
    assert!(scheduler.is_pending_enter_fetch());
    engine.settings.set_auto_fetch_interval(600);
    assert!(scheduler.is_pending_enter_fetch());
    assert_eq!(scheduler.next_check(), Some(1_200.0));

    // 就绪后（快照已加载 + Connected）消费进入获取标记并排下一次 160s 检查。
    handle.sync_reference_summary(
        generation,
        vec!["origin".to_owned(), "upstream".to_owned()],
        Vec::new(),
        HashSet::new(),
        HashSet::new(),
    );
    handle.update_connection_state(Some(SshConnectionState::Connected));

    // 先将 origin 记为刚获取过：entered 模式仍应忽略间隔同时返回 origin 与 upstream。
    RemoteFetchTimesEngine::record("origin", &remote_loc, 1_199.0, engine.persistence.as_ref());
    assert_eq!(
        scheduler.prepare_check(1_200.0, true, true),
        AutoFetchCheckPlan::Candidates {
            repository: remote_loc.clone(),
            due_remotes: vec!["origin".to_owned(), "upstream".to_owned()],
            requires_host: false,
            entering: true,
        }
    );
    assert!(!scheduler.is_pending_enter_fetch());
    assert_eq!(scheduler.next_check(), Some(1_200.0 + CHECK_INTERVAL_SECS));

    // 真实 TempGitRepo 验证 filter_targets（skipFetchAll / 本地路径 / file:// 过滤与远端放行）。
    let repo = TempGitRepo::new();
    let local_bare = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    runner
        .run(
            &[
                "remote".to_owned(),
                "add".to_owned(),
                "origin".to_owned(),
                "ssh://example.invalid/srv/repo.git".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("add origin");
    runner
        .run(
            &[
                "remote".to_owned(),
                "add".to_owned(),
                "skipped".to_owned(),
                "ssh://example.invalid/srv/skipped.git".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("add skipped");
    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "remote.skipped.skipFetchAll".to_owned(),
                "true".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("set skipFetchAll");
    runner
        .run(
            &[
                "remote".to_owned(),
                "add".to_owned(),
                "nearby".to_owned(),
                local_bare.path_str().to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("add nearby");
    runner
        .run(
            &[
                "remote".to_owned(),
                "add".to_owned(),
                "file_remote".to_owned(),
                format!("file://{}", local_bare.path_str()),
            ],
            None,
            cancel,
        )
        .await
        .expect("add file_remote");

    let candidates = vec![
        "origin".to_owned(),
        "skipped".to_owned(),
        "nearby".to_owned(),
        "file_remote".to_owned(),
    ];

    // 本机仓库（requires_host = true）：过滤 skipFetchAll、本地路径与 file://。
    assert_eq!(
        scheduler.filter_targets(&runner, &candidates, true).await,
        vec!["origin".to_owned()]
    );
    // 远端仓库（requires_host = false）：仅过滤 skipFetchAll。
    assert_eq!(
        scheduler.filter_targets(&runner, &candidates, false).await,
        vec![
            "origin".to_owned(),
            "nearby".to_owned(),
            "file_remote".to_owned(),
        ]
    );

    // 本机仓库断网跳过，且不改写 RemoteFetchTimes。
    let local_loc = EngineRepositoryLocation::Local {
        path: repo.path_str().to_owned(),
    };
    let (local_gen, _, _) = handle.open(local_loc.clone());
    handle.sync_reference_summary(
        local_gen,
        vec!["origin".to_owned()],
        Vec::new(),
        HashSet::new(),
        HashSet::new(),
    );
    RemoteFetchTimesEngine::record("origin", &local_loc, 500.0, engine.persistence.as_ref());

    assert_eq!(
        scheduler.prepare_check(1_400.0, true, false),
        AutoFetchCheckPlan::Skip
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &local_loc, engine.persistence.as_ref()),
        Some(500.0)
    );

    // 有网且空闲时返回候选；遇用户写操作入队后 prepare_check 跳过且 can_continue_step 立即停步让路。
    assert_eq!(
        scheduler.prepare_check(1_500.0, true, true),
        AutoFetchCheckPlan::Candidates {
            repository: local_loc.clone(),
            due_remotes: vec!["origin".to_owned()],
            requires_host: true,
            entering: false,
        }
    );
    assert!(scheduler.can_continue_step(&local_loc, false, true));

    assert!(engine.write_queue.begin(WriteQueueItemSpec {
        slot_id: 0,
        id: "user-fetch-1".to_owned(),
        location: local_loc.clone(),
        owner_id: Some("user".to_owned()),
        owner_generation: Some(local_gen),
        operation: OperationDescriptor::Sync(SyncOperationKind::QuickFetch),
        is_background: false,
        touches_working_copy: false,
    }));
    assert!(!scheduler.can_continue_step(&local_loc, false, true));
    assert_eq!(
        scheduler.prepare_check(1_700.0, true, true),
        AutoFetchCheckPlan::Skip
    );
    engine.write_queue.finish(&local_loc, "user-fetch-1");

    // pause / restart / is_due / is_checking 与 settings 变 Never。
    scheduler.pause();
    assert_eq!(scheduler.next_check(), None);
    assert!(!scheduler.is_due(9_999.0));

    *clock_now.lock().expect("clock lock") = 2_000.0;
    scheduler.restart();
    assert_eq!(scheduler.next_check(), Some(2_010.0));
    assert!(!scheduler.is_due(2_009.0));
    assert!(scheduler.is_due(2_010.0));

    scheduler.set_checking(true);
    assert!(!scheduler.is_due(2_010.0));
    scheduler.set_checking(false);
    assert!(scheduler.is_due(2_010.0));

    engine.settings.set_auto_fetch_interval(0);
    assert_eq!(scheduler.next_check(), None);

    scheduler.stop();
    assert!(!scheduler.is_started());
    engine.close();
}

#[test]
fn mount_state_persistence_migration_tokens_background_and_show_in_finder() {
    let persistence = InMemoryPersistence::default();
    let repo = EngineRepositoryLocation::Remote {
        host: "spooky-test".to_owned(),
        path: "/Users/wgy/repo".to_owned(),
    };
    let other_repo = EngineRepositoryLocation::Remote {
        host: "spooky-other".to_owned(),
        path: "/Users/wgy/repo".to_owned(),
    };

    // 1. 4 种 ServerLocalLocation 存取与旧键 serverLocalFolders 逐项迁移。
    assert_eq!(
        ServerLocalLocation::stored(&repo, &persistence),
        ServerLocalLocation::Automatic
    );

    let variants = [
        ServerLocalLocation::SmbMount { share: None },
        ServerLocalLocation::SmbMount {
            share: Some("smb://wgy@127.0.0.1/wgy".to_owned()),
        },
        ServerLocalLocation::SshfsMount {
            folder: "/tmp/mnt/sshfs".to_owned(),
        },
        ServerLocalLocation::ChosenFolder {
            folder: "/tmp/chosen".to_owned(),
        },
    ];
    for variant in variants {
        ServerLocalLocation::store(&variant, &repo, &persistence);
        assert_eq!(ServerLocalLocation::stored(&repo, &persistence), variant);
        assert_eq!(
            ServerLocalLocation::stored(&other_repo, &persistence),
            ServerLocalLocation::Automatic
        );
    }

    ServerLocalLocation::store(&ServerLocalLocation::Automatic, &repo, &persistence);
    assert!(
        !persistence
            .nested_string_dictionary(ServerLocalLocation::KEY)
            .unwrap_or_default()
            .contains_key(&repo.display_path())
    );

    let mut legacy = HashMap::new();
    legacy.insert(repo.display_path(), "/Volumes/first".to_owned());
    legacy.insert(other_repo.display_path(), "/Volumes/second".to_owned());
    persistence.set_string_dictionary(ServerLocalLocation::LEGACY_KEY, legacy);

    assert_eq!(
        ServerLocalLocation::stored(&repo, &persistence),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/first".to_owned(),
        }
    );
    // 另一仓库尚未读取的旧记录仍在 legacy 键中。
    let remaining_legacy = persistence
        .string_dictionary(ServerLocalLocation::LEGACY_KEY)
        .expect("remaining legacy");
    assert_eq!(remaining_legacy.len(), 1);
    assert!(remaining_legacy.contains_key(&other_repo.display_path()));

    assert_eq!(
        ServerLocalLocation::stored(&other_repo, &persistence),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/second".to_owned(),
        }
    );
    // 旧键已全部迁出，整个键应被移除。
    assert!(
        persistence
            .string_dictionary(ServerLocalLocation::LEGACY_KEY)
            .is_none()
    );

    // 2. MountStateEngine 查找 token 防串扰、重连重查 NotMounted、卷变化重查与带文件夹跳过仓库根。
    let state = MountStateEngine::new();
    assert_eq!(state.status(), MountStatus::Unknown);

    assert!(
        state
            .load(ServerLocalLocation::Automatic, repo.clone(), false)
            .is_none()
    );

    let plans_1 = state.plan_locate(&["/Users/wgy/repo".to_owned()], false);
    assert_eq!(plans_1.len(), 1);
    assert_eq!(state.status(), MountStatus::Searching);

    // 发起更新的查找，旧 token 回填应被丢弃。
    let plans_2 = state.plan_locate(&["/Users/wgy/repo".to_owned()], true);
    assert_eq!(plans_2.len(), 1);
    assert!(!state.complete_locate(
        "/Users/wgy/repo",
        plans_1[0].token,
        Some("/Volumes/stale".to_owned()),
    ));
    assert_eq!(state.status(), MountStatus::Searching);

    assert!(state.complete_locate("/Users/wgy/repo", plans_2[0].token, None));
    assert_eq!(state.status(), MountStatus::NotMounted);
    assert_eq!(
        state.unavailable_issue(None),
        Some(RevealFinderIssue::NotMounted {
            repository_display_path: repo.display_path(),
        })
    );

    // 重连仅重查 NotMounted 目录。
    let relocate_plans = state.plan_relocate_unmounted();
    assert_eq!(relocate_plans.len(), 1);
    assert!(state.complete_locate(
        "/Users/wgy/repo",
        relocate_plans[0].token,
        Some("/Volumes/srv/repo".to_owned()),
    ));
    assert_eq!(
        state.status(),
        MountStatus::Available {
            local_path: "/Volumes/srv/repo".to_owned(),
        }
    );
    assert_eq!(
        state.resolve_local_path_for_remote("/Users/wgy/repo/src/main.rs"),
        Some("/Volumes/srv/repo/src/main.rs".to_owned())
    );

    // 工作树筛选：排除失效、bare 与仓库内部工作树。
    let worktrees = vec![
        Worktree {
            path: "/Users/wgy/repo".to_owned(),
            head: None,
            branch: None,
            is_main: true,
            is_current: true,
            is_bare: false,
            lock_reason: None,
            prunable_reason: None,
        },
        Worktree {
            path: "/Users/wgy/repo/.worktrees/inside".to_owned(),
            head: None,
            branch: None,
            is_main: false,
            is_current: false,
            is_bare: false,
            lock_reason: None,
            prunable_reason: None,
        },
        Worktree {
            path: "/Users/wgy/wt-missing".to_owned(),
            head: None,
            branch: None,
            is_main: false,
            is_current: false,
            is_bare: false,
            lock_reason: None,
            prunable_reason: Some("gitdir file points to non-existent location".to_owned()),
        },
        Worktree {
            path: "/Users/wgy/wt-bare".to_owned(),
            head: None,
            branch: None,
            is_main: false,
            is_current: false,
            is_bare: true,
            lock_reason: None,
            prunable_reason: None,
        },
        Worktree {
            path: "/Users/wgy/wt-ext".to_owned(),
            head: None,
            branch: None,
            is_main: false,
            is_current: false,
            is_bare: false,
            lock_reason: None,
            prunable_reason: None,
        },
    ];
    assert_eq!(
        state.worktree_paths_to_locate(&worktrees),
        vec!["/Users/wgy/wt-ext".to_owned()]
    );

    // 外部工作树查找与不可显示原因验证。
    let ext_plans = state.plan_locate(&["/Users/wgy/wt-ext".to_owned()], false);
    assert!(state.complete_locate("/Users/wgy/wt-ext", ext_plans[0].token, None));
    assert_eq!(
        state.worktree_unavailable_issue(&worktrees[4], None),
        Some(RevealFinderIssue::NotMounted {
            repository_display_path: "spooky-test:/Users/wgy/wt-ext".to_owned(),
        })
    );

    // 切换到 ChosenFolder：清除仓库根目录查找结果，并跳过仓库根的自动查找（仍查外部工作树）。
    let probe = state
        .apply(ServerLocalLocation::ChosenFolder {
            folder: "/Users/wgy/chosen".to_owned(),
        })
        .expect("folder probe");
    assert_eq!(probe.kind, FolderProbeKind::DirectoryExists);
    assert!(!state.lookups().contains_key("/Users/wgy/repo"));
    assert_eq!(
        state.status(),
        MountStatus::FolderMissing {
            folder: "/Users/wgy/chosen".to_owned(),
        }
    );
    assert_eq!(
        state.unavailable_issue(Some("~/chosen")),
        Some(RevealFinderIssue::FolderMissing {
            abbreviated_path: "~/chosen".to_owned(),
        })
    );

    // 过期探测 token 丢弃，最新 token 生效。
    assert!(!state.complete_folder_probe(probe.token.saturating_sub(1), true));
    assert!(state.complete_folder_probe(probe.token, true));
    assert_eq!(
        state.status(),
        MountStatus::Available {
            local_path: "/Users/wgy/chosen".to_owned(),
        }
    );

    let locate_with_folder = state.plan_locate(
        &["/Users/wgy/repo".to_owned(), "/Users/wgy/wt-ext".to_owned()],
        true,
    );
    assert_eq!(locate_with_folder.len(), 1);
    assert_eq!(locate_with_folder[0].remote_path, "/Users/wgy/wt-ext");

    // 卷变化计划：同时产生文件夹探测指令与已查目录重查计划。
    let vol_plan = state.plan_volumes_changed();
    assert!(vol_plan.folder_probe.is_some());
    assert_eq!(vol_plan.locate_plans.len(), 1);
    assert_eq!(vol_plan.locate_plans[0].remote_path, "/Users/wgy/wt-ext");

    // 3. 开仓仅一次后台重挂条件判定。
    state.load(
        ServerLocalLocation::SmbMount {
            share: Some("smb://wgy@127.0.0.1/wgy".to_owned()),
        },
        repo.clone(),
        true,
    );
    let bg_plan = state.take_background_mount_plan().expect("first take");
    assert_eq!(bg_plan.repository, repo);
    assert!(state.take_background_mount_plan().is_none());

    // SMB 需要仓库查找为 NotMounted 且本机支持 Smb。
    assert!(!state.evaluate_background_mount_eligibility(&[RemoteMountMethod::Smb], false));
    let smb_locate = state.plan_locate(&["/Users/wgy/repo".to_owned()], false);
    assert!(state.complete_locate("/Users/wgy/repo", smb_locate[0].token, None));
    assert!(!state.evaluate_background_mount_eligibility(&[RemoteMountMethod::Sshfs], false));
    assert!(state.evaluate_background_mount_eligibility(&[RemoteMountMethod::Smb], false));

    // sshfs 需要非卷根且本机支持 Sshfs。
    state.load(
        ServerLocalLocation::SshfsMount {
            folder: "/tmp/mnt".to_owned(),
        },
        repo.clone(),
        true,
    );
    assert!(state.take_background_mount_plan().is_some());
    assert!(!state.evaluate_background_mount_eligibility(&[RemoteMountMethod::Sshfs], true));
    assert!(state.evaluate_background_mount_eligibility(&[RemoteMountMethod::Sshfs], false));

    // 4. 挂载生命周期与期间改方式丢弃结果但清除自身 is_mounting。
    let ticket = state.begin_mount().expect("begin sshfs mount");
    assert!(state.is_mounting());
    assert!(state.begin_mount().is_none());

    state.apply(ServerLocalLocation::ChosenFolder {
        folder: "/tmp/switched".to_owned(),
    });
    let outcome = state.finish_mount(
        &ticket,
        Ok(ServerLocalLocation::SshfsMount {
            folder: "/tmp/mnt".to_owned(),
        }),
        &persistence,
    );
    assert_eq!(outcome, MountFinishOutcome::Discarded);
    assert!(!state.is_mounting());
    assert_eq!(
        state.location().method(),
        ServerLocalLocationMethod::ChosenFolder
    );

    // 5. ShowInFinderFlowEngine 4 步流转与挂载中取消不跳表单。
    state.load(ServerLocalLocation::Automatic, repo.clone(), false);
    let flow_failed = ShowInFinderFlowEngine::new(
        Arc::new(MountStateEngine::new()),
        "spooky-test",
        vec!["/Users/wgy/repo".to_owned()],
        false,
    );
    assert_eq!(flow_failed.step(), ShowInFinderStep::Connecting);
    assert!(flow_failed.is_in_progress());
    assert_eq!(
        flow_failed.on_connection_ended(),
        ShowInFinderTransition::Ended
    );
    assert!(flow_failed.is_in_progress());
    assert_eq!(
        flow_failed.on_connection_failed(),
        ShowInFinderTransition::Failed
    );
    assert!(!flow_failed.is_in_progress());

    // 查找未找到且不可挂载 -> 进携带 unavailable_reason 的 Form。
    let state_arc = Arc::new(MountStateEngine::new());
    state_arc.load(ServerLocalLocation::Automatic, repo.clone(), false);
    let loc_plan = state_arc.plan_locate(&["/Users/wgy/repo".to_owned()], false);
    state_arc.complete_locate("/Users/wgy/repo", loc_plan[0].token, None);

    let flow_form = ShowInFinderFlowEngine::new(
        Arc::clone(&state_arc),
        "spooky-test",
        vec!["/Users/wgy/repo".to_owned()],
        false,
    );
    assert_eq!(flow_form.on_connected(), ShowInFinderTransition::Search);
    assert_eq!(flow_form.step(), ShowInFinderStep::Searching);
    assert_eq!(
        flow_form.on_search_finished(None),
        ShowInFinderTransition::ShowForm {
            reason: Some(RevealFinderIssue::NotMounted {
                repository_display_path: repo.display_path(),
            }),
            failure: None,
        }
    );
    assert!(!flow_form.is_in_progress());

    // SMB 模式未找到 -> 进 Mounting；挂载失败进携带 failure（reason 为 None）的 Form。
    state_arc.load(
        ServerLocalLocation::SmbMount { share: None },
        repo.clone(),
        false,
    );
    let smb_plan = state_arc.plan_locate(&["/Users/wgy/repo".to_owned()], true);
    state_arc.complete_locate("/Users/wgy/repo", smb_plan[0].token, None);
    let mount_ticket = state_arc.begin_mount().expect("begin smb mount");
    let err_record = LocalLocationFailureRecord {
        reason_kind: LocalLocationFailureReason::Smb {
            status: 2,
            description: "No such file or directory".to_owned(),
        },
        output: Some("2".to_owned()),
    };
    state_arc.finish_mount(&mount_ticket, Err(err_record.clone()), &persistence);

    let flow_mount_fail = ShowInFinderFlowEngine::new(
        Arc::clone(&state_arc),
        "spooky-test",
        vec!["/Users/wgy/repo".to_owned()],
        true,
    );
    assert_eq!(flow_mount_fail.step(), ShowInFinderStep::Searching);
    assert_eq!(
        flow_mount_fail.on_search_finished(None),
        ShowInFinderTransition::Mount
    );
    assert_eq!(flow_mount_fail.step(), ShowInFinderStep::Mounting);
    assert_eq!(
        flow_mount_fail.on_mount_finished(),
        ShowInFinderTransition::ShowForm {
            reason: None,
            failure: Some(err_record),
        }
    );

    // 挂载期间调用 cancel()：挂载照常结束但绝不切到 Form，step 保持 Mounting。
    let flow_cancel = ShowInFinderFlowEngine::new(
        Arc::clone(&state_arc),
        "spooky-test",
        vec!["/Users/wgy/repo".to_owned()],
        true,
    );
    assert_eq!(
        flow_cancel.on_search_finished(None),
        ShowInFinderTransition::Mount
    );
    flow_cancel.cancel();
    assert_eq!(
        flow_cancel.on_mount_finished(),
        ShowInFinderTransition::Stop
    );
    assert_eq!(flow_cancel.step(), ShowInFinderStep::Mounting);
    assert!(flow_cancel.mark_closed());
    assert!(!flow_cancel.mark_closed());

    // 挂载成功 -> Reveal。
    let success_ticket = state_arc.begin_mount().expect("begin smb success");
    state_arc.record_found("/Users/wgy/repo", "/Volumes/mounted/repo");
    state_arc.finish_mount(
        &success_ticket,
        Ok(ServerLocalLocation::SmbMount {
            share: Some("smb://wgy@127.0.0.1/wgy".to_owned()),
        }),
        &persistence,
    );
    state_arc.record_found("/Users/wgy/repo", "/Volumes/mounted/repo");
    let flow_reveal = ShowInFinderFlowEngine::new(
        Arc::clone(&state_arc),
        "spooky-test",
        vec!["/Users/wgy/repo/README.md".to_owned()],
        true,
    );
    assert_eq!(
        flow_reveal.on_search_finished(None),
        ShowInFinderTransition::Reveal {
            local_paths: vec!["/Volumes/mounted/repo/README.md".to_owned()],
        }
    );
}

#[test]
fn poll_refresh_requested_emits_to_repository_event_bus() {
    let engine = CoreEngine::in_memory();
    let handle = engine.open_repository_handle();
    let received = Arc::new(Mutex::new(Vec::new()));
    let received_sink = Arc::clone(&received);

    let sub_id = handle.subscribe(Arc::new(move |event| {
        received_sink
            .lock()
            .expect("received lock poisoned")
            .push(event);
    }));

    handle.emit_poll_requested(super::session_refresh::PollRefreshRequested {
        generation: 7,
        epoch: 3,
    });

    let events = received.lock().expect("received lock poisoned");
    assert!(
        events.contains(&RepositoryEngineEvent::PollRefreshRequested {
            generation: 7,
            epoch: 3,
        })
    );

    handle.unsubscribe(sub_id);
    engine.close();
}

#[test]
fn auto_fetch_prepare_check_reads_only_targeted_settings_keys() {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::settings::EngineSettingsStore;

    struct CountingPersistence {
        inner: InMemoryPersistence,
        reads: AtomicUsize,
    }

    impl PersistencePort for CountingPersistence {
        fn application_support_directory(&self) -> PathBuf {
            self.inner.application_support_directory()
        }

        fn caches_directory(&self) -> PathBuf {
            self.inner.caches_directory()
        }

        fn bool(&self, key: &str) -> Option<bool> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.bool(key)
        }

        fn integer(&self, key: &str) -> Option<i64> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.integer(key)
        }

        fn double(&self, key: &str) -> Option<f64> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.double(key)
        }

        fn string(&self, key: &str) -> Option<String> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.string(key)
        }

        fn string_array(&self, key: &str) -> Option<Vec<String>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.string_array(key)
        }

        fn data(&self, key: &str) -> Option<Vec<u8>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.data(key)
        }

        fn date(&self, key: &str) -> Option<f64> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.date(key)
        }

        fn string_pairs(&self, key: &str) -> Option<Vec<Vec<String>>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.string_pairs(key)
        }

        fn string_dictionary(&self, key: &str) -> Option<HashMap<String, String>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.string_dictionary(key)
        }

        fn integer_dictionary(&self, key: &str) -> Option<HashMap<String, i64>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.integer_dictionary(key)
        }

        fn double_dictionary(&self, key: &str) -> Option<HashMap<String, f64>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.double_dictionary(key)
        }

        fn nested_double_dictionary(
            &self,
            key: &str,
        ) -> Option<HashMap<String, HashMap<String, f64>>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.nested_double_dictionary(key)
        }

        fn nested_string_dictionary(
            &self,
            key: &str,
        ) -> Option<HashMap<String, HashMap<String, String>>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.nested_string_dictionary(key)
        }

        fn set_bool(&self, key: &str, value: bool) {
            self.inner.set_bool(key, value);
        }

        fn set_integer(&self, key: &str, value: i64) {
            self.inner.set_integer(key, value);
        }

        fn set_double(&self, key: &str, value: f64) {
            self.inner.set_double(key, value);
        }

        fn set_string(&self, key: &str, value: String) {
            self.inner.set_string(key, value);
        }

        fn set_string_array(&self, key: &str, value: Vec<String>) {
            self.inner.set_string_array(key, value);
        }

        fn set_data(&self, key: &str, value: Vec<u8>) {
            self.inner.set_data(key, value);
        }

        fn set_date(&self, key: &str, value: f64) {
            self.inner.set_date(key, value);
        }

        fn set_string_pairs(&self, key: &str, value: Vec<Vec<String>>) {
            self.inner.set_string_pairs(key, value);
        }

        fn set_string_dictionary(&self, key: &str, value: HashMap<String, String>) {
            self.inner.set_string_dictionary(key, value);
        }

        fn set_integer_dictionary(&self, key: &str, value: HashMap<String, i64>) {
            self.inner.set_integer_dictionary(key, value);
        }

        fn set_double_dictionary(&self, key: &str, value: HashMap<String, f64>) {
            self.inner.set_double_dictionary(key, value);
        }

        fn set_nested_double_dictionary(
            &self,
            key: &str,
            value: HashMap<String, HashMap<String, f64>>,
        ) {
            self.inner.set_nested_double_dictionary(key, value);
        }

        fn set_nested_string_dictionary(
            &self,
            key: &str,
            value: HashMap<String, HashMap<String, String>>,
        ) {
            self.inner.set_nested_string_dictionary(key, value);
        }

        fn remove_object(&self, key: &str) {
            self.inner.remove_object(key);
        }
    }

    let persistence = Arc::new(CountingPersistence {
        inner: InMemoryPersistence::default(),
        reads: AtomicUsize::new(0),
    });
    let settings = Arc::new(EngineSettingsStore::new(persistence.clone(), None));
    let engine = CoreEngine::in_memory();
    let handle = engine.open_repository_handle();
    handle.open(EngineRepositoryLocation::Remote {
        host: "srv".to_owned(),
        path: "/srv/repo".to_owned(),
    });

    let scheduler = AutoFetchEngine::new(handle, settings, Arc::new(|| 1_000.0));
    persistence.reads.store(0, Ordering::Relaxed);

    let _ = scheduler.interval();
    assert_eq!(persistence.reads.load(Ordering::Relaxed), 1);

    let _ = scheduler.fetches_on_enter();
    assert_eq!(persistence.reads.load(Ordering::Relaxed), 2);

    persistence.reads.store(0, Ordering::Relaxed);
    let _ = scheduler.prepare_check(1_010.0, false, true);
    assert_eq!(persistence.reads.load(Ordering::Relaxed), 2);

    engine.close();
}
