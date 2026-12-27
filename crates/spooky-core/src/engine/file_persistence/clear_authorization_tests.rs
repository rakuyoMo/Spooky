//! 挂起清理待决策保护、锁阻塞下结构化写入取消恢复与冲刷后原引擎内存同步测试。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::engine::bookmarks::BookmarkEngine;
use crate::engine::ports::{InMemoryPersistence, PersistenceDisposition, PersistencePort};
use crate::engine::profiles::{UserProfile, UserProfilesEngine};
use crate::engine::settings::EngineSettingsKey;
use crate::engine::toolbar::CustomToolbarButtonEngine;
use crate::engine::wire::{EngineRepositoryLocation, generate_uuid_v4_upper};

use super::wire::STORAGE_LOCK_FILE_NAME;
use super::{
    ClearExecutionOutcome, ClearRetryOutcome, FilePersistence, PersistenceFlushOutcome,
    StorageBucket,
};

/// 测试结束后自动清理的隔离临时目录。
struct TempDir {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempDir {
    /// 创建唯一隔离目录。
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", generate_uuid_v4_upper()));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    /// 返回目录路径引用。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o755));
        }

        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 通过创建同名目录阻塞存储文件锁。
fn block_with_dir(path: &Path) {
    let _ = fs::remove_file(path);
    fs::create_dir_all(path).expect("create blocking directory");
}

/// 移除用于阻塞存储文件锁的占位目录。
fn unblock_dir(path: &Path) {
    fs::remove_dir_all(path).expect("remove blocking directory");
}

#[test]
fn clear_pending_decision_ordinary_write_other_or_same_bucket_must_not_delete_data() {
    let dir = TempDir::new("spooky-clear-auth-write");
    let cache = TempDir::new("spooky-clear-auth-write-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bookmarks = BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

    bookmarks
        .add_folder("KeepFolder", None, None)
        .expect("seed bookmark folder");
    persistence.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
    persistence.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

    // 阻塞目录锁使全量清空进入待决策挂起态。
    block_with_dir(&lock_path);
    assert_eq!(
        persistence.clear_all_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );

    // 解除锁以模拟应用停留在确认对话框、等待用户选择重试或取消。
    unblock_dir(&lock_path);

    // 等待用户决策期间发生的普通写入不得顺带执行尚未确认的挂起清空。
    persistence.set_bool(EngineSettingsKey::FETCH_PRUNE, false);
    persistence.cancel_pending_clears();

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

    assert_eq!(
        reopened_bm.items().len(),
        1,
        "original bookmark must remain intact after cancelling pending clear"
    );
    assert_eq!(reopened_bm.items()[0].name, "KeepFolder");
    assert_eq!(
        reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        Some(true),
        "original commitSignOff must remain intact"
    );
    assert_eq!(
        reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(500),
        "original historyPageSize must remain intact"
    );
    assert_eq!(
        reopened.bool(EngineSettingsKey::FETCH_PRUNE),
        Some(false),
        "write issued while awaiting clear decision must be preserved"
    );
}

#[test]
fn clear_pending_decision_flush_pending_writes_must_not_execute_clear() {
    let dir = TempDir::new("spooky-clear-auth-flush");
    let cache = TempDir::new("spooky-clear-auth-flush-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bookmarks = BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

    bookmarks
        .add_folder("KeepFolder", None, None)
        .expect("seed bookmark folder");
    persistence.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
    persistence.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

    block_with_dir(&lock_path);
    assert_eq!(
        persistence.clear_all_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );

    unblock_dir(&lock_path);

    // 在用户尚未确认重试前，后台冲刷不得越权执行挂起清空。
    let flush_outcome = persistence.flush_pending_writes_outcome();
    assert_ne!(
        flush_outcome,
        PersistenceFlushOutcome::Succeeded,
        "flush_pending_writes_outcome must not report Succeeded by executing an unconfirmed clear"
    );

    persistence.cancel_pending_clears();

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

    assert_eq!(
        reopened_bm.items().len(),
        1,
        "bookmarks must remain intact after flush + cancel_pending_clears"
    );
    assert_eq!(
        reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        Some(true),
        "commitSignOff must remain intact after flush + cancel_pending_clears"
    );
    assert_eq!(
        reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(500),
        "historyPageSize must remain intact after flush + cancel_pending_clears"
    );
}

#[test]
fn unmigrated_reset_or_clear_pending_decision_migrate_and_read_must_not_execute_clear() {
    // 场景 1：未迁移实例在锁阻塞下重置设置失败后，调用 `migrate()` 不得提前执行挂起重置。
    {
        let dir = TempDir::new("spooky-clear-auth-migrate");
        let cache = TempDir::new("spooky-clear-auth-migrate-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let seed = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        seed.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
        seed.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy as Arc<dyn PersistencePort>),
            false,
        );

        block_with_dir(&lock_path);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        unblock_dir(&lock_path);

        let _ = persistence.migrate();
        persistence.cancel_pending_clears();

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(true),
            "migrate() must not execute pending reset_settings before user decision"
        );
        assert_eq!(
            reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
            Some(500),
            "migrate() must not erase existing non-user settings before user decision"
        );
    }

    // 场景 2：另一实例完成迁移后，未迁移实例的只读 `bool(...)` 不得顺带执行挂起重置。
    {
        let dir = TempDir::new("spooky-clear-auth-read");
        let cache = TempDir::new("spooky-clear-auth-read-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let seed = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        seed.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
        seed.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

        let legacy_a = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy_a.set_bool(EngineSettingsKey::FETCH_PRUNE, true);

        let p_a = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy_a as Arc<dyn PersistencePort>),
            false,
        );

        block_with_dir(&lock_path);
        assert_eq!(
            p_a.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        unblock_dir(&lock_path);

        let legacy_b = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy_b.set_bool(EngineSettingsKey::FETCH_PRUNE, true);

        let p_b = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy_b as Arc<dyn PersistencePort>),
            false,
        );
        assert!(p_b.migrate(), "peer instance migration should succeed");

        let _ = p_a.bool(EngineSettingsKey::FETCH_PRUNE);
        p_a.cancel_pending_clears();

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(true),
            "read-only bool() must not execute pending reset_settings"
        );
        assert_eq!(
            reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
            Some(500),
            "read-only bool() must not erase persisted settings"
        );
    }
}

#[test]
fn clear_pending_decision_locked_structured_write_preserves_valid_base_on_cancel() {
    let dir = TempDir::new("spooky-clear-auth-structured");
    let cache = TempDir::new("spooky-clear-auth-structured-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles =
        UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

    let p1 = UserProfile::new("Work", "Alice", "alice@example.com", None);
    let created_p1 = profiles.create(p1).expect("seed profile P1");
    assert_eq!(created_p1.disposition, PersistenceDisposition::Persisted);

    // 锁阻塞期间触发全量清空失败，再在锁仍阻塞时新增身份档案 P2。
    block_with_dir(&lock_path);
    assert_eq!(
        persistence.clear_all_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );

    let p2 = UserProfile::new("Personal", "Bob", "bob@example.com", None);
    let created_p2 = profiles
        .create(p2)
        .expect("queue profile P2 while lock is blocked");
    assert_eq!(
        created_p2.disposition,
        PersistenceDisposition::QueuedPending
    );

    // 锁阻塞期间修改存量档案 P1 亦不得因挂起清空提前清空内存分桶而误报冲突。
    let mut edited_p1 = created_p1.profile.clone();
    edited_p1.title = "Work Updated".to_owned();
    let updated_p1 = profiles.update(&created_p1.profile, edited_p1).expect(
        "updating existing P1 while clear is pending decision must not spuriously conflict",
    );
    assert_eq!(
        updated_p1.disposition,
        PersistenceDisposition::QueuedPending
    );

    // 用户取消挂起清空后解锁并冲刷，P1 与 P2 均应无冲突落盘保留，且原引擎内存同步包含两者。
    persistence.cancel_pending_clears();
    unblock_dir(&lock_path);

    assert_eq!(
        persistence.flush_pending_writes_outcome(),
        PersistenceFlushOutcome::Succeeded,
        "flushing P1 update and P2 after cancelling pending clear must succeed without conflict"
    );

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_profiles =
        UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    let disk_titles: BTreeSet<String> = reopened_profiles
        .profiles()
        .into_iter()
        .map(|profile| profile.title)
        .collect();
    let mem_titles: BTreeSet<String> = profiles
        .profiles()
        .into_iter()
        .map(|profile| profile.title)
        .collect();

    let expected = BTreeSet::from(["Personal".to_owned(), "Work Updated".to_owned()]);
    assert_eq!(
        disk_titles, expected,
        "both updated P1 and P2 must be persisted cleanly on disk"
    );
    assert_eq!(
        mem_titles, expected,
        "original UserProfilesEngine must retain both updated P1 and P2"
    );
}

#[test]
fn flush_pending_writes_syncs_in_memory_snapshots_of_original_engines() {
    // 场景 1：锁阻塞期间离线新增书签 B，解锁后另一实例新增 C，冲刷后原引擎内存立即可见 A、B、C。
    {
        let dir = TempDir::new("spooky-flush-sync-folders");
        let cache = TempDir::new("spooky-flush-sync-folders-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        bm_a.add_folder("A", None, None).expect("add folder A");

        block_with_dir(&lock_path);
        let queued = bm_a
            .add_folder("B", None, None)
            .expect("queue folder B while locked");
        assert_eq!(queued.disposition, PersistenceDisposition::QueuedPending);
        unblock_dir(&lock_path);

        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        bm_b.add_folder("C", None, None).expect("add folder C");

        assert_eq!(
            p_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let disk_names: BTreeSet<String> = reopened_bm
            .items()
            .into_iter()
            .map(|item| item.name)
            .collect();
        let mem_names: BTreeSet<String> = bm_a.items().into_iter().map(|item| item.name).collect();

        assert_eq!(
            disk_names,
            BTreeSet::from(["A".to_owned(), "B".to_owned(), "C".to_owned()])
        );
        assert_eq!(
            mem_names, disk_names,
            "original BookmarkEngine must immediately reflect merged A, B, C after flush"
        );
    }

    // 场景 2：锁阻塞期间记录打开时间，另一实例清空并在更新时间戳重开，冲刷后原引擎最近打开列表立即同步。
    {
        let dir = TempDir::new("spooky-flush-sync-recent");
        let cache = TempDir::new("spooky-flush-sync-recent-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let repo = EngineRepositoryLocation::Local {
            path: "/tmp/spooky-flush-sync-repo".to_owned(),
        };

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

        block_with_dir(&lock_path);
        let queued = bm_a
            .record_opened(repo.clone(), Some(1_700_000_010.0))
            .expect("queue record_opened while locked");
        assert_eq!(queued, PersistenceDisposition::QueuedPending);
        unblock_dir(&lock_path);

        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        assert_eq!(
            bm_b.clear_recently_opened(Some(1_700_000_015.0)),
            PersistenceDisposition::Persisted
        );
        assert_eq!(
            bm_b.record_opened(repo, Some(1_700_000_020.0))
                .expect("B record_opened"),
            PersistenceDisposition::Persisted
        );

        assert_eq!(
            p_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let recent = bm_a.recently_opened();
        assert_eq!(
            recent.len(),
            1,
            "original BookmarkEngine recently_opened must have 1 entry after flush"
        );
        assert_eq!(
            recent[0].last_opened,
            Some(1_700_000_020.0),
            "original BookmarkEngine recently_opened timestamp must sync to 1700000020.0"
        );
    }
}

#[test]
fn retry_pending_clear_all_discards_waiting_structured_edits_and_suppresses_legacy_buckets() {
    // 场景 1：常规清空挂起期间编辑存量档案 P1 并在书签文件夹 F1 下新增子书签，重试清空应干净收敛且无残留冲突。
    {
        let dir = TempDir::new("spooky-retry-clear-all-structured");
        let cache = TempDir::new("spooky-retry-clear-all-structured-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let profiles =
            UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);
        let bookmarks =
            BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

        let p1 = profiles
            .create(UserProfile::new("Work", "Alice", "alice@example.com", None))
            .expect("seed profile P1");
        let f1 = bookmarks
            .add_folder("F1", None, None)
            .expect("seed folder F1");

        // 锁阻塞触发全量清空挂起，随后解锁模拟停留在确认弹窗等待用户决策。
        block_with_dir(&lock_path);
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        unblock_dir(&lock_path);

        // 等待决策期间修改 P1 并在 F1 下新增子书签，令结构化待写队列入队。
        let mut edited_p1 = p1.profile.clone();
        edited_p1.title = "Work Edited".to_owned();
        let edit_outcome = profiles
            .update(&p1.profile, edited_p1)
            .expect("edit P1 while clear is pending");
        assert_eq!(
            edit_outcome.disposition,
            PersistenceDisposition::QueuedPending
        );

        let child_repo = EngineRepositoryLocation::Local {
            path: "/tmp/spooky-clear-child-repo".to_owned(),
        };
        let add_child = bookmarks
            .add(child_repo, Some(&f1.id), None)
            .expect("add child bookmark under F1 while clear is pending");
        assert_eq!(add_child.disposition, PersistenceDisposition::QueuedPending);

        // 用户确认重试全量清空：应干净成功、删除磁盘分桶且不残留挂起写入或虚假冲突。
        assert_eq!(
            persistence.retry_pending_clears(false),
            ClearRetryOutcome::Succeeded,
            "retry_pending_clears(false) must succeed even when structured edits were queued while waiting"
        );
        assert!(
            !persistence
                .bucket_path(StorageBucket::UserProfiles)
                .exists(),
            "user-profiles.json must be removed after confirmed clear_all retry"
        );
        assert!(
            !persistence.bucket_path(StorageBucket::Bookmarks).exists(),
            "bookmarks.json must be removed after confirmed clear_all retry"
        );
        assert!(
            !persistence.has_pending_writes(),
            "no pending writes should remain after confirmed clear_all retry"
        );
        assert!(
            !persistence.has_pending_conflict_for_key(UserProfilesEngine::KEY),
            "userProfiles must not retain spurious conflict after confirmed clear_all retry"
        );
        assert!(
            !persistence.has_pending_conflict_for_key(BookmarkEngine::KEY),
            "repositoryBookmarks must not retain spurious conflict after confirmed clear_all retry"
        );
    }

    // 场景 2：未迁移态（completed_migration_version == 0）下等待期编辑 P1 后确认重试清空，
    // 重启后即使挂载原旧源亦不得复活旧数据。
    {
        let dir = TempDir::new("spooky-retry-clear-all-unmigrated");
        let cache = TempDir::new("spooky-retry-clear-all-unmigrated-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        let legacy_profiles =
            UserProfilesEngine::new(Arc::clone(&legacy) as Arc<dyn PersistencePort>, None);
        let _ = legacy_profiles
            .create(UserProfile::new(
                "LegacyWork",
                "Old",
                "old@example.com",
                None,
            ))
            .expect("seed legacy profile");

        let seed = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let seed_profiles =
            UserProfilesEngine::new(Arc::clone(&seed) as Arc<dyn PersistencePort>, None);
        let p1 = seed_profiles
            .create(UserProfile::new("Work", "Alice", "alice@example.com", None))
            .expect("seed disk profile P1");

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        let profiles =
            UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

        block_with_dir(&lock_path);
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        unblock_dir(&lock_path);

        let mut edited_p1 = p1.profile.clone();
        edited_p1.title = "Work Edited".to_owned();
        let _ = profiles
            .update(&p1.profile, edited_p1)
            .expect("edit P1 while unmigrated clear is pending");

        assert_eq!(
            persistence.retry_pending_clears(false),
            ClearRetryOutcome::Succeeded
        );
        assert!(!persistence.has_pending_writes());
        assert!(!persistence.has_pending_conflict_for_key(UserProfilesEngine::KEY));

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy as Arc<dyn PersistencePort>),
            false,
        );
        let reopened_profiles =
            UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        assert!(
            reopened_profiles.profiles().is_empty(),
            "legacy profile must not resurrect after unmigrated clear_all retry succeeds"
        );
    }
}

#[test]
fn retry_pending_reset_settings_clears_waiting_setting_edit_and_preserves_profile_edit() {
    let dir = TempDir::new("spooky-retry-reset-settings-mixed");
    let cache = TempDir::new("spooky-retry-reset-settings-mixed-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles =
        UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

    persistence.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
    persistence.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
    let p1 = profiles
        .create(UserProfile::new("Work", "Alice", "alice@example.com", None))
        .expect("seed profile P1");

    // 锁阻塞令 reset_settings 挂起，等待期间既修改设置项又编辑存量用户数据 P1。
    block_with_dir(&lock_path);
    assert_eq!(
        persistence.reset_settings_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );

    // 锁阻塞期间修改设置项与编辑 P1（模拟确认框等待期同时产生设置与用户数据变更）。
    persistence.set_bool(EngineSettingsKey::FETCH_PRUNE, false);
    let mut edited_p1 = p1.profile.clone();
    edited_p1.title = "Work Kept".to_owned();
    let edit_outcome = profiles
        .update(&p1.profile, edited_p1)
        .expect("edit P1 while reset_settings is pending");
    assert_eq!(
        edit_outcome.disposition,
        PersistenceDisposition::QueuedPending
    );

    unblock_dir(&lock_path);

    assert_eq!(
        persistence.retry_pending_clears(true),
        ClearRetryOutcome::Succeeded,
        "retry_pending_clears(true) must succeed cleanly"
    );
    assert!(
        !persistence.has_pending_writes(),
        "no pending writes should remain after reset_settings retry"
    );
    assert!(
        !persistence.has_pending_conflict_for_key(UserProfilesEngine::KEY),
        "userProfiles must not have conflict after reset_settings retry"
    );

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_profiles =
        UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

    assert_eq!(
        reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "previous setting must be reset to default"
    );
    assert_eq!(
        reopened.bool(EngineSettingsKey::FETCH_PRUNE),
        None,
        "setting modified while awaiting reset decision must also be reset to default"
    );
    assert_eq!(
        reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        None,
        "previous page size must be reset to default"
    );
    assert_eq!(
        reopened_profiles.profiles().len(),
        1,
        "edited user profile P1 must be preserved on disk"
    );
    assert_eq!(reopened_profiles.profiles()[0].title, "Work Kept");
}

#[test]
fn piggyback_flush_and_retry_clear_notify_settlement_observers() {
    // 场景 1：同分桶另一键写入顺带冲刷了 Bookmarks 挂起队列后，原无头 BookmarkEngine 无需手动 reload 即可同步。
    {
        let dir = TempDir::new("spooky-piggyback-flush-notify");
        let cache = TempDir::new("spooky-piggyback-flush-notify-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        bm_a.add_folder("A", None, None).expect("add folder A");

        block_with_dir(&lock_path);
        let queued = bm_a
            .add_folder("B", None, None)
            .expect("queue folder B while locked");
        assert_eq!(queued.disposition, PersistenceDisposition::QueuedPending);
        unblock_dir(&lock_path);

        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        bm_b.add_folder("C", None, None).expect("add folder C");

        // 同分桶另一键 `recentlyOpenedClearedDate` 写入触发顺带冲刷 `Bookmarks` 分桶。
        assert_eq!(
            bm_a.clear_recently_opened(Some(1_700_000_050.0)),
            PersistenceDisposition::Persisted
        );

        let mem_names: BTreeSet<String> = bm_a.items().into_iter().map(|item| item.name).collect();
        assert_eq!(
            mem_names,
            BTreeSet::from(["A".to_owned(), "B".to_owned(), "C".to_owned()]),
            "original BookmarkEngine must sync via SettlementObserver after same-bucket piggyback flush"
        );
    }

    // 场景 2（对称反向路径）：clear_recently_opened 先排队，另一实例以更新时间戳清空最近打开列表，
    // 原实例通过 add_folder 顺带冲刷 Bookmarks 分桶，必须绝不死锁且立即同步最新清空时间戳。
    {
        let dir = TempDir::new("spooky-piggyback-flush-reverse");
        let cache = TempDir::new("spooky-piggyback-flush-reverse-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let repo = EngineRepositoryLocation::Local {
            path: "/tmp/spooky-piggyback-reverse-repo".to_owned(),
        };

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        bm_a.record_opened(repo.clone(), Some(1_700_000_020.0))
            .expect("seed opened repo");
        assert_eq!(bm_a.recently_opened().len(), 1);

        block_with_dir(&lock_path);
        assert_eq!(
            bm_a.clear_recently_opened(Some(1_700_000_010.0)),
            PersistenceDisposition::QueuedPending
        );
        unblock_dir(&lock_path);

        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        assert_eq!(
            bm_b.clear_recently_opened(Some(1_700_000_030.0)),
            PersistenceDisposition::Persisted
        );

        // 原实例新增书签文件夹触发同分桶顺带冲刷：绝不得在 BookmarkEngine.state 上发生同线程重入死锁，
        // 且必须立即可见对端更高的清空时间（1_700_000_030.0 > 1_700_000_020.0 → recently_opened 为空）。
        let added = bm_a
            .add_folder("D", None, None)
            .expect("add folder D triggers reverse piggyback flush");
        assert_eq!(added.disposition, PersistenceDisposition::Persisted);
        assert!(
            bm_a.recently_opened().is_empty(),
            "original BookmarkEngine must immediately reflect newer peer recents_cleared after reverse piggyback flush"
        );
    }

    // 场景 3：retry_pending_clears(false) 成功清空分桶后，原无头 BookmarkEngine 无需手动 reload 即可同步为空。
    {
        let dir = TempDir::new("spooky-retry-clear-notify");
        let cache = TempDir::new("spooky-retry-clear-notify-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bookmarks =
            BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);
        bookmarks
            .add_folder("ToBeCleared", None, None)
            .expect("seed bookmark");

        block_with_dir(&lock_path);
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        unblock_dir(&lock_path);

        assert_eq!(
            persistence.retry_pending_clears(false),
            ClearRetryOutcome::Succeeded
        );
        assert!(
            bookmarks.items().is_empty(),
            "original BookmarkEngine must sync to empty via SettlementObserver after retry_pending_clears"
        );
    }
}

#[cfg(unix)]
#[test]
fn retry_pending_clear_not_found_bucket_failure_then_cancel_preserves_pending_writes() {
    use std::os::unix::fs::PermissionsExt;

    // 场景 1：clear_all 重试阶段 2 中 Bookmarks 为 NotFound，随后 UserProfiles 删盘失败返回 TransientFailure，
    // 取消后 B_pre、B_during 与 P1 必须全部保留并成功落盘，原 BookmarkEngine 内存亦不得丢失。
    {
        let dir = TempDir::new("spooky-retry-notfound-clear-all");
        let cache = TempDir::new("spooky-retry-notfound-clear-all-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bookmarks =
            BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);
        let profiles =
            UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

        // 仅落盘 UserProfiles，确保 bookmarks.json 在磁盘上不存在（NotFound）。
        profiles
            .create(UserProfile::new("Work", "Alice", "alice@example.com", None))
            .expect("seed profile P1");
        assert!(!persistence.bucket_path(StorageBucket::Bookmarks).exists());
        assert!(
            persistence
                .bucket_path(StorageBucket::UserProfiles)
                .exists()
        );

        // 锁阻塞期间入队清理前待写 B_pre，随后发起 clear_all_outcome() 进入待决策挂起态。
        block_with_dir(&lock_path);
        let pre = bookmarks
            .add_folder("B_pre", None, None)
            .expect("queue B_pre while locked");
        assert_eq!(pre.disposition, PersistenceDisposition::QueuedPending);
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        // 解锁后恢复普通锁文件，在等待决策期间继续入队 B_during。
        unblock_dir(&lock_path);
        fs::File::create(&lock_path).expect("recreate storage lock file");

        let during = bookmarks
            .add_folder("B_during", None, None)
            .expect("queue B_during while awaiting decision");
        assert_eq!(during.disposition, PersistenceDisposition::QueuedPending);

        // 将支持目录设为只读（0o555）：.storage.lock 已存在可正常加锁，
        // 阶段 1 只读基准校验全部通过，阶段 2 中 Bookmarks 返回 NotFound，
        // 随后 UserProfiles 删除因父目录只读失败且全程未删除任何磁盘文件。
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
            .expect("mark support dir readonly");
        let retry_outcome = persistence.retry_pending_clears(false);
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
            .expect("restore support dir writable");

        assert_eq!(
            retry_outcome,
            ClearRetryOutcome::TransientFailure,
            "retry_pending_clears must return TransientFailure when UserProfiles removal fails without modifying disk"
        );

        // 解除阻塞并取消挂起清理、冲刷待写，B_pre、B_during 与 P1 必须 100% 完好保留。
        persistence.cancel_pending_clears();
        assert_eq!(
            persistence.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let mem_names: BTreeSet<String> = bookmarks
            .items()
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert_eq!(
            mem_names,
            BTreeSet::from(["B_pre".to_owned(), "B_during".to_owned()]),
            "original BookmarkEngine memory must retain both B_pre and B_during after cancel"
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bookmarks =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let reopened_profiles =
            UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

        let disk_names: BTreeSet<String> = reopened_bookmarks
            .items()
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert_eq!(
            disk_names,
            BTreeSet::from(["B_pre".to_owned(), "B_during".to_owned()]),
            "bookmarks.json on disk must persist both B_pre and B_during after cancel and flush"
        );
        assert_eq!(reopened_profiles.profiles().len(), 1);
        assert_eq!(reopened_profiles.profiles()[0].title, "Work");
    }

    // 场景 2：reset_settings（keeping_data = true）对称路径下 Settings 为 NotFound，
    // 后续 .migration-pending.json 写盘受阻返回 TransientFailure，取消后等待期设置写入必须完好保留。
    {
        let dir = TempDir::new("spooky-retry-notfound-reset-settings");
        let cache = TempDir::new("spooky-retry-notfound-reset-settings-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let pending_migration_path = dir.path().join(".migration-pending.json");
        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        let profiles =
            UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

        profiles
            .create(UserProfile::new("Work", "Alice", "alice@example.com", None))
            .expect("seed profile P1");
        assert!(!persistence.bucket_path(StorageBucket::Settings).exists());

        block_with_dir(&lock_path);
        persistence.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        unblock_dir(&lock_path);
        persistence.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 250);

        block_with_dir(&pending_migration_path);
        assert_eq!(
            persistence.retry_pending_clears(true),
            ClearRetryOutcome::TransientFailure,
            "retry_pending_clears(true) must return TransientFailure when .migration-pending.json is blocked"
        );
        unblock_dir(&pending_migration_path);

        persistence.cancel_pending_clears();
        assert_eq!(
            persistence.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_profiles =
            UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

        assert_eq!(
            reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(true),
            "pre-reset queued setting must survive cancel after TransientFailure"
        );
        assert_eq!(
            reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
            Some(250),
            "during-reset queued setting must survive cancel after TransientFailure"
        );
        assert_eq!(reopened_profiles.profiles().len(), 1);
        assert_eq!(reopened_profiles.profiles()[0].title, "Work");
    }

    // 场景 3：TransientFailure 后不取消，解除阻塞并再次调用 retry_pending_clears(false) 整体成功时，
    // 延迟结算的 NotFound 分桶队列必须被彻底清空并通知原 BookmarkEngine 同步为空。
    {
        let dir = TempDir::new("spooky-retry-notfound-then-succeed");
        let cache = TempDir::new("spooky-retry-notfound-then-succeed-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bookmarks =
            BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);
        let profiles =
            UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

        profiles
            .create(UserProfile::new("Work", "Alice", "alice@example.com", None))
            .expect("seed profile P1");

        block_with_dir(&lock_path);
        bookmarks
            .add_folder("B_pre", None, None)
            .expect("queue B_pre while locked");
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        unblock_dir(&lock_path);
        fs::File::create(&lock_path).expect("recreate storage lock file");
        bookmarks
            .add_folder("B_during", None, None)
            .expect("queue B_during while awaiting decision");

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
            .expect("mark support dir readonly");
        assert_eq!(
            persistence.retry_pending_clears(false),
            ClearRetryOutcome::TransientFailure
        );
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
            .expect("restore support dir writable");

        // 解除阻塞后再次重试，必须全部收敛成功并清空延迟结算的 Bookmarks 队列。
        assert_eq!(
            persistence.retry_pending_clears(false),
            ClearRetryOutcome::Succeeded
        );
        assert!(!persistence.has_pending_writes());
        assert!(
            bookmarks.items().is_empty(),
            "original BookmarkEngine must sync to empty once retry_pending_clears finally succeeds"
        );
        assert!(
            !persistence
                .bucket_path(StorageBucket::UserProfiles)
                .exists()
        );
        assert!(!persistence.bucket_path(StorageBucket::Bookmarks).exists());
    }
}

#[cfg(unix)]
#[test]
fn retry_notfound_transient_failure_keeps_waiting_memory_for_max_date_and_set_removal() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("spooky-retry-notfound-mem-view");
    let cache = TempDir::new("spooky-retry-notfound-mem-view-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles =
        UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

    // 仅落盘 UserProfiles，确保 bookmarks.json 与 repository-state.json 初始均不存在（NotFound）。
    profiles
        .create(UserProfile::new("Work", "Alice", "alice@example.com", None))
        .expect("seed profile P1");
    assert!(!persistence.bucket_path(StorageBucket::Bookmarks).exists());
    assert!(
        !persistence
            .bucket_path(StorageBucket::RepositoryState)
            .exists()
    );
    assert!(
        persistence
            .bucket_path(StorageBucket::UserProfiles)
            .exists()
    );

    // 阻塞目录锁并触发全量清空，使清理进入待决策挂起态且未改动磁盘。
    block_with_dir(&lock_path);
    assert_eq!(
        persistence.clear_all_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );

    // 解锁后在等待决策期间写入单调时间戳 200.0 与集合成员 BM-1。
    unblock_dir(&lock_path);
    fs::File::create(&lock_path).expect("recreate storage lock file");

    assert_eq!(
        persistence.set_monotonic_max_date_with_disposition("recentlyOpenedClearedDate", 200.0),
        PersistenceDisposition::QueuedPending
    );
    persistence.set_string_set_member("repositoryListExpandedWorktrees", "BM-1", true);

    // 将支持目录设为只读：阶段 2 中 Bookmarks 与 RepositoryState 命中 NotFound，
    // 后桶 UserProfiles 删除受阻，整体无磁盘变更返回 TransientFailure。
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
        .expect("mark support dir readonly");
    let retry_outcome = persistence.retry_pending_clears(false);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
        .expect("restore support dir writable");

    assert_eq!(
        retry_outcome,
        ClearRetryOutcome::TransientFailure,
        "retry_pending_clears must return TransientFailure when UserProfiles removal fails"
    );

    // 用户取消前继续写入较旧时间戳 100.0 并撤销 BM-1，内存视图与挂起队列不得倒退或丢失撤销。
    assert_eq!(
        persistence.set_monotonic_max_date_with_disposition("recentlyOpenedClearedDate", 100.0),
        PersistenceDisposition::Unchanged
    );
    persistence.set_string_set_member("repositoryListExpandedWorktrees", "BM-1", false);

    // 取消挂起清理并冲刷，验证单调时间戳保持 200.0 且 BM-1 绝不幽灵复活。
    persistence.cancel_pending_clears();
    assert_eq!(
        persistence.flush_pending_writes_outcome(),
        PersistenceFlushOutcome::Succeeded
    );

    assert_eq!(
        persistence.date("recentlyOpenedClearedDate"),
        Some(200.0),
        "monotonic max date must remain 200.0 and never regress to 100.0"
    );
    assert!(
        !persistence
            .string_array("repositoryListExpandedWorktrees")
            .unwrap_or_default()
            .iter()
            .any(|item| item == "BM-1"),
        "removed member BM-1 must not resurrect after cancel and flush"
    );

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        reopened.date("recentlyOpenedClearedDate"),
        Some(200.0),
        "persisted monotonic max date on disk must remain 200.0"
    );
    assert!(
        !reopened
            .string_array("repositoryListExpandedWorktrees")
            .unwrap_or_default()
            .iter()
            .any(|item| item == "BM-1"),
        "persisted string set on disk must not contain removed member BM-1"
    );
}

#[cfg(unix)]
#[test]
fn clear_or_reset_failure_after_lock_protects_initially_absent_buckets() {
    use std::os::unix::fs::PermissionsExt;

    // 场景 1：`clear_all` 入口锁畅通、故障移位至 `Activity` 归档删盘时，
    // 初始不存在且无前置待写的 `Bookmarks` 仍受跨实例冲突保护，绝不删除对端新建的 `PeerFolder`。
    {
        let dir = TempDir::new("spooky-clear-absent-peer-conflict");
        let cache = TempDir::new("spooky-clear-absent-peer-conflict-cache");
        let activity_dir = dir.path().join("Activity");
        let archive_file = activity_dir.join("2026-01.json");
        fs::create_dir_all(&activity_dir).expect("create Activity dir");
        fs::write(&archive_file, b"{}").expect("seed Activity archive file");

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert!(!persistence.bucket_path(StorageBucket::Bookmarks).exists());

        // 仅将 Activity 目录设为只读，使入口锁与全部空分桶均通过，但归档删除失败进入待决策态。
        fs::set_permissions(&activity_dir, fs::Permissions::from_mode(0o555))
            .expect("mark Activity dir readonly");
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        // 等待决策期间，另一实例新建 PeerFolder 并落盘到 bookmarks.json。
        let peer = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let peer_bookmarks =
            BookmarkEngine::new(Arc::clone(&peer) as Arc<dyn PersistencePort>, None);
        let peer_added = peer_bookmarks
            .add_folder("PeerFolder", None, None)
            .expect("peer should persist PeerFolder");
        assert_eq!(peer_added.disposition, PersistenceDisposition::Persisted);
        assert!(persistence.bucket_path(StorageBucket::Bookmarks).exists());

        // 解除 Activity 阻塞后原实例重试清空，必须检测 Bookmarks 基准冲突且保留 PeerFolder。
        fs::set_permissions(&activity_dir, fs::Permissions::from_mode(0o755))
            .expect("restore Activity dir writable");
        assert_eq!(
            persistence.retry_pending_clears(false),
            ClearRetryOutcome::Conflicted,
            "retry_pending_clears must detect peer creation on initially absent Bookmarks bucket"
        );
        assert!(
            persistence.bucket_path(StorageBucket::Bookmarks).exists(),
            "bookmarks.json created by peer must never be deleted on conflict"
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bookmarks =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let names: Vec<String> = reopened_bookmarks
            .items()
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert_eq!(names, vec!["PeerFolder".to_owned()]);
    }

    // 场景 2：无对端冲突、本实例等待期写入 `LocalWaitingFolder` 必须排队而不偷跑落盘；
    // 取消时保留落盘且不生成无关空文件。
    {
        let dir = TempDir::new("spooky-clear-absent-local-cancel");
        let cache = TempDir::new("spooky-clear-absent-local-cancel-cache");
        let activity_dir = dir.path().join("Activity");
        let archive_file = activity_dir.join("2026-01.json");
        fs::create_dir_all(&activity_dir).expect("create Activity dir");
        fs::write(&archive_file, b"{}").expect("seed Activity archive file");

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bookmarks =
            BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

        fs::set_permissions(&activity_dir, fs::Permissions::from_mode(0o555))
            .expect("mark Activity dir readonly");
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        fs::set_permissions(&activity_dir, fs::Permissions::from_mode(0o755))
            .expect("restore Activity dir writable");

        // 等待期本实例写入必须进入挂起队列，绝不提前落盘到 bookmarks.json。
        let waiting = bookmarks
            .add_folder("LocalWaitingFolder", None, None)
            .expect("queue LocalWaitingFolder while clear is pending");
        assert_eq!(
            waiting.disposition,
            PersistenceDisposition::QueuedPending,
            "write to initially absent bucket during pending clear must be queued"
        );
        assert!(
            !persistence.bucket_path(StorageBucket::Bookmarks).exists(),
            "waiting write must not leak to bookmarks.json before user decides"
        );

        // 取消后应保留并落盘 LocalWaitingFolder，且不生成其他无关分桶的空文件。
        persistence.cancel_pending_clears();
        assert!(!persistence.has_pending_writes());
        assert!(persistence.bucket_path(StorageBucket::Bookmarks).exists());
        assert!(
            !persistence
                .bucket_path(StorageBucket::UserProfiles)
                .exists()
        );
        assert!(!persistence.bucket_path(StorageBucket::Settings).exists());

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bookmarks =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let names: Vec<String> = reopened_bookmarks
            .items()
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert_eq!(names, vec!["LocalWaitingFolder".to_owned()]);
    }

    // 场景 3：无对端冲突、本实例等待期写入 `LocalWaitingFolder` 后确认重试清空，
    // 必须干净清空返回 `Succeeded` 且磁盘不残留 `bookmarks.json`。
    {
        let dir = TempDir::new("spooky-clear-absent-local-retry");
        let cache = TempDir::new("spooky-clear-absent-local-retry-cache");
        let activity_dir = dir.path().join("Activity");
        let archive_file = activity_dir.join("2026-01.json");
        fs::create_dir_all(&activity_dir).expect("create Activity dir");
        fs::write(&archive_file, b"{}").expect("seed Activity archive file");

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bookmarks =
            BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

        fs::set_permissions(&activity_dir, fs::Permissions::from_mode(0o555))
            .expect("mark Activity dir readonly");
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        fs::set_permissions(&activity_dir, fs::Permissions::from_mode(0o755))
            .expect("restore Activity dir writable");

        let waiting = bookmarks
            .add_folder("LocalWaitingFolder", None, None)
            .expect("queue LocalWaitingFolder while clear is pending");
        assert_eq!(waiting.disposition, PersistenceDisposition::QueuedPending);
        assert!(!persistence.bucket_path(StorageBucket::Bookmarks).exists());

        assert_eq!(
            persistence.retry_pending_clears(false),
            ClearRetryOutcome::Succeeded
        );
        assert!(!persistence.has_pending_writes());
        assert!(bookmarks.items().is_empty());
        assert!(!persistence.bucket_path(StorageBucket::Bookmarks).exists());
        assert!(!archive_file.exists());
    }

    // 场景 4：未迁移态 `reset_settings` 故障移位至 `.migration-pending.json` 时，
    // 初始不存在且无前置待写的 `Settings` 仍受跨实例冲突保护。
    {
        let dir = TempDir::new("spooky-reset-absent-peer-conflict");
        let cache = TempDir::new("spooky-reset-absent-peer-conflict-cache");
        let pending_migration_path = dir.path().join(".migration-pending.json");
        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert!(!persistence.bucket_path(StorageBucket::Settings).exists());

        // 用同名目录阻塞 .migration-pending.json，使 reset_settings 在空分桶扫描后失败。
        block_with_dir(&pending_migration_path);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        unblock_dir(&pending_migration_path);

        // 等待期对端实例写入 COMMIT_SIGN_OFF = true 到 settings.json。
        let peer = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        peer.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
        assert!(persistence.bucket_path(StorageBucket::Settings).exists());

        // 原实例重试重置必须返回 Conflicted 并保留对端新写的 COMMIT_SIGN_OFF = true。
        assert_eq!(
            persistence.retry_pending_clears(true),
            ClearRetryOutcome::Conflicted,
            "retry_pending_clears(true) must detect peer write on initially absent Settings bucket"
        );
        assert_eq!(
            persistence.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(true),
            "peer-written setting must be preserved after conflict"
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(true),
            "peer-written setting on disk must remain intact after conflict"
        );
    }

    // 场景 5：未迁移态 `reset_settings` 故障移位至 `.migration-pending.json` 后无对端写入，
    // 直接取消后必须无残留挂起项且不生成空 `settings.json`。
    {
        let dir = TempDir::new("spooky-reset-absent-cancel-clean");
        let cache = TempDir::new("spooky-reset-absent-cancel-clean-cache");
        let pending_migration_path = dir.path().join(".migration-pending.json");
        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );

        block_with_dir(&pending_migration_path);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        unblock_dir(&pending_migration_path);

        persistence.cancel_pending_clears();
        assert!(
            !persistence.has_pending_writes(),
            "cancel after initially absent reset failure must leave no orphan pending writes"
        );
        assert!(
            !persistence.bucket_path(StorageBucket::Settings).exists(),
            "cancel must not materialize an empty settings.json"
        );
    }
}

#[test]
fn reset_settings_partial_delete_then_migration_pending_failure_and_cancel_prevents_legacy_resurrection()
 {
    let dir = TempDir::new("spooky-reset-partial-mig-pending-cancel");
    let cache = TempDir::new("spooky-reset-partial-mig-pending-cancel-cache");
    let pending_migration_path = dir.path().join(".migration-pending.json");

    // 构造未迁移旧源，含 COMMIT_SIGN_OFF = true。
    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    let persistence = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );

    // 在新存储磁盘写入 settings.json（COMMIT_SIGN_OFF = true），并确认 repository-state.json 初始不存在。
    persistence.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
    assert!(persistence.bucket_path(StorageBucket::Settings).exists());
    assert!(
        !persistence
            .bucket_path(StorageBucket::RepositoryState)
            .exists()
    );

    // 入口 .storage.lock 保持畅通，仅用同名目录阻塞 .migration-pending.json。
    block_with_dir(&pending_migration_path);

    // reset_settings_outcome 会先物理删除 settings.json，随后写 .migration-pending.json 失败并返回 FailedPartiallyCompleted。
    assert_eq!(
        persistence.reset_settings_outcome(),
        ClearExecutionOutcome::FailedPartiallyCompleted,
        "reset_settings_outcome must report FailedPartiallyCompleted after deleting settings.json and failing .migration-pending.json"
    );
    assert!(
        !persistence.bucket_path(StorageBucket::Settings).exists(),
        "settings.json must already be removed from disk"
    );

    // 解除 .migration-pending.json 阻塞并取消挂起清理：已物理删除的 Settings 绝不能从 legacy 旧源幽灵复活。
    unblock_dir(&pending_migration_path);
    persistence.cancel_pending_clears();

    assert_eq!(
        persistence.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "physically deleted Settings bucket must not resurrect from legacy fallback after cancel_pending_clears"
    );
    assert!(
        pending_migration_path.exists(),
        "cancel_pending_clears must flush SuppressLegacyBucket(Settings) to .migration-pending.json"
    );

    // 重启新实例并挂载同一 legacy 旧源，迁移前与调用 migrate() 后 COMMIT_SIGN_OFF 均必须保持 None。
    let restarted = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(legacy),
        false,
    );
    assert_eq!(
        restarted.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "restarted unmigrated instance must honor persisted SuppressLegacyBucket(Settings)"
    );
    assert!(restarted.migrate(), "migrate() must succeed");
    assert_eq!(
        restarted.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "COMMIT_SIGN_OFF must remain None even after migrate() completes"
    );
}

#[test]
fn cancel_pending_clears_must_not_flush_unsuppress_key_before_bucket_write_persists() {
    let dir = TempDir::new("spooky-defer-unsuppress-until-bucket-flush");
    let cache = TempDir::new("spooky-defer-unsuppress-until-bucket-flush-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    // 构造未迁移旧源，含 COMMIT_SIGN_OFF = true。
    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    let persistence = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );

    // 先显式删除该键并落盘屏蔽到 `.migration-pending.json`。
    persistence.remove_object(EngineSettingsKey::COMMIT_SIGN_OFF);
    assert_eq!(persistence.bool(EngineSettingsKey::COMMIT_SIGN_OFF), None);

    // 阻塞目录锁后写入新值（排队 Set(false) 与 UnsuppressKey），再发起重置设置挂起。
    block_with_dir(&lock_path);
    persistence.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, false);
    assert_eq!(
        persistence.reset_settings_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );

    // 解锁后取消挂起清理：清理前排队的 Set(false) 仍保留在内存待写队列，尚未落盘到 `settings.json`。
    unblock_dir(&lock_path);
    persistence.cancel_pending_clears();

    assert!(
        !persistence.bucket_path(StorageBucket::Settings).exists(),
        "pre-clear Set(false) must still remain unflushed before explicit flush"
    );
    assert_eq!(
        persistence.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        Some(false),
        "original instance must still observe its queued Set(false) in memory"
    );

    // 此时新开未迁移实例读取该键必须为 None，绝不可在 `settings.json` 未落盘前因提前解除屏蔽复活旧源 true。
    let observer_before_flush = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );
    assert_eq!(
        observer_before_flush.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "another unmigrated instance must not resurrect legacy true before Set(false) is persisted"
    );

    // 随后显式冲刷将 Set(false) 真正落盘到 `settings.json`，新实例必须读到 Some(false)。
    assert_eq!(
        persistence.flush_pending_writes_outcome(),
        PersistenceFlushOutcome::Succeeded
    );
    assert!(persistence.bucket_path(StorageBucket::Settings).exists());

    let observer_after_flush = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(legacy),
        false,
    );
    assert_eq!(
        observer_after_flush.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        Some(false),
        "new instance must read persisted Some(false) once pending bucket write is flushed"
    );
}

#[test]
fn cancel_pending_clears_must_not_revert_persisted_unrelated_bucket_suppression_with_stale_ops() {
    let dir = TempDir::new("spooky-cancel-no-stale-migration-ops-rollback");
    let cache = TempDir::new("spooky-cancel-no-stale-migration-ops-rollback-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    // 构造未迁移旧源，在用户数据分桶 UserProfiles 放入旧数据。
    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    let legacy_profiles = serde_json::to_vec(&vec![UserProfile::new(
        "Legacy",
        "Old User",
        "old@example.com",
        None,
    )])
    .expect("encode legacy user profiles");
    legacy.set_data(UserProfilesEngine::KEY, legacy_profiles);

    let persistence = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );

    // 先删除用户数据分桶中的该键并落盘屏蔽。
    persistence.remove_object(UserProfilesEngine::KEY);
    assert_eq!(persistence.data(UserProfilesEngine::KEY), None);

    // 锁住目录锁并写入临时新值（入队 UnsuppressKey），再发起 reset_settings 挂起。
    let temp_profiles = serde_json::to_vec(&vec![UserProfile::new(
        "Temp",
        "Temp User",
        "temp@example.com",
        None,
    )])
    .expect("encode temp user profiles");

    block_with_dir(&lock_path);
    persistence.set_data(UserProfilesEngine::KEY, temp_profiles);
    assert_eq!(
        persistence.reset_settings_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );

    // 解锁后在等待 reset_settings 决策期间，于无关用户数据分桶再次删除该键并成功落盘屏蔽。
    unblock_dir(&lock_path);
    persistence.remove_object(UserProfilesEngine::KEY);
    assert_eq!(persistence.data(UserProfilesEngine::KEY), None);

    // 取消挂起重置：绝不得用清理前旧快照里的 UnsuppressKey 逆时序复活已落盘的删除屏蔽。
    persistence.cancel_pending_clears();
    assert_eq!(
        persistence.data(UserProfilesEngine::KEY),
        None,
        "in-memory read must remain None after cancelling pending reset"
    );

    let restarted = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(legacy),
        false,
    );
    assert_eq!(
        restarted.data(UserProfilesEngine::KEY),
        None,
        "restarted unmigrated instance must keep UserProfiles deleted"
    );

    assert!(restarted.migrate(), "migrate() must succeed");
    assert_eq!(
        restarted.data(UserProfilesEngine::KEY),
        None,
        "UserProfiles must remain deleted after migrate() completes"
    );
}

#[test]
fn retry_pending_clears_conflict_early_return_persists_pending_suppressed_legacy_bucket() {
    let dir = TempDir::new("spooky-retry-conflict-persists-suppressed-bucket");
    let cache = TempDir::new("spooky-retry-conflict-persists-suppressed-bucket-cache");
    let pending_migration_path = dir.path().join(".migration-pending.json");

    // 构造未迁移旧源，含 COMMIT_SIGN_OFF = true。
    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    let persistence = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );

    // 在新磁盘落盘 `settings.json`，确认 `repository-state.json` 初始不存在。
    persistence.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
    assert!(persistence.bucket_path(StorageBucket::Settings).exists());
    assert!(
        !persistence
            .bucket_path(StorageBucket::RepositoryState)
            .exists()
    );

    // 用同名目录阻塞 `.migration-pending.json`：删除 `settings.json` 成功，但分桶屏蔽落盘受阻仅留在内存队列。
    block_with_dir(&pending_migration_path);
    assert_eq!(
        persistence.reset_settings_outcome(),
        ClearExecutionOutcome::FailedPartiallyCompleted
    );
    assert!(!persistence.bucket_path(StorageBucket::Settings).exists());

    // 解除 `.migration-pending.json` 阻塞，并由另一实例写入 `repository-state.json` 制造阶段 1 冲突。
    unblock_dir(&pending_migration_path);

    let peer = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    peer.set_string_set_member("repositoryListExpandedWorktrees", "BM-peer", true);
    assert!(
        persistence
            .bucket_path(StorageBucket::RepositoryState)
            .exists()
    );

    // 重试重置在阶段 1 命中冲突早退，但持锁返回前必须顺带持久化此前已删盘的 SuppressLegacyBucket(Settings)。
    assert_eq!(
        persistence.retry_pending_clears(true),
        ClearRetryOutcome::PartiallyCompletedConflicted
    );

    // 原实例不调用 cancel 直接销毁模拟退出重启，新建未迁移实例读取必须保持 None。
    drop(persistence);

    let restarted = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(legacy),
        false,
    );
    assert_eq!(
        restarted.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "SuppressLegacyBucket(Settings) must be persisted before retry_pending_clears returns on conflict"
    );
    assert!(restarted.migrate(), "migrate() must succeed");
    assert_eq!(
        restarted.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "COMMIT_SIGN_OFF must remain None after migrate() completes"
    );
}

#[test]
fn unmigrated_offline_remove_flush_refreshes_suppress_disk_base_and_prevents_legacy_resurrection() {
    let dir = TempDir::new("spooky-offline-remove-flush-suppress");
    let cache = TempDir::new("spooky-offline-remove-flush-suppress-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    // 构造未迁移旧源与磁盘 `settings.json`，均包含 `COMMIT_SIGN_OFF = true`。
    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    let persistence = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );
    persistence.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
    assert!(persistence.bucket_path(StorageBucket::Settings).exists());

    // 阻塞目录锁后离线删除该键，再解锁冲刷挂起队列。
    block_with_dir(&lock_path);
    persistence.remove_object(EngineSettingsKey::COMMIT_SIGN_OFF);
    unblock_dir(&lock_path);

    assert_eq!(
        persistence.flush_pending_writes_outcome(),
        PersistenceFlushOutcome::Succeeded,
        "flushing offline remove must succeed"
    );
    assert!(
        !persistence.bucket_path(StorageBucket::Settings).exists(),
        "settings.json must be removed after flushing offline remove"
    );
    assert_eq!(
        persistence.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "original instance must read None after flushing offline remove"
    );

    // 重启新未迁移实例并挂载同一旧源，读取与迁移后均必须保持 `None`。
    let restarted = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(legacy),
        false,
    );
    assert_eq!(
        restarted.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "restarted unmigrated instance must not resurrect legacy true after offline remove flush"
    );
    assert!(restarted.migrate(), "migrate() must succeed");
    assert_eq!(
        restarted.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "COMMIT_SIGN_OFF must remain None after migrate() completes"
    );
}

#[test]
fn unmigrated_stale_unsuppress_key_must_not_erase_peer_persisted_suppression() {
    // 场景 1：实例 A 离线写入 `Set(false)`，实例 B 先删盘并落盘屏蔽；
    // 实例 A 随后冲刷时冲突作废 `Set(false)`，过期的 `UnsuppressKey` 不得抹除对端已落盘屏蔽。
    {
        let dir = TempDir::new("spooky-stale-unsuppress-2a");
        let cache = TempDir::new("spooky-stale-unsuppress-2a-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

        let instance_a = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        instance_a.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
        assert!(instance_a.bucket_path(StorageBucket::Settings).exists());

        block_with_dir(&lock_path);
        instance_a.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, false);
        unblock_dir(&lock_path);

        let instance_b = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        instance_b.remove_object(EngineSettingsKey::COMMIT_SIGN_OFF);
        assert!(!instance_b.bucket_path(StorageBucket::Settings).exists());
        assert_eq!(instance_b.bool(EngineSettingsKey::COMMIT_SIGN_OFF), None);

        assert_eq!(
            instance_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );
        assert_eq!(
            instance_a.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            None,
            "instance A must observe None after its stale Set(false) and UnsuppressKey are discarded"
        );
        assert_eq!(
            instance_b.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            None,
            "instance B must keep observing None"
        );

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            None,
            "reopened unmigrated instance must not resurrect legacy true in scenario 1"
        );
    }

    // 场景 2：`.migration-pending.json` 受阻期间实例 A 写盘成功但 `UnsuppressKey` 挂起；
    // 解除阻塞后实例 B 删盘并重新落盘屏蔽，随后实例 A 写其他分桶或冲刷不得抹除对端屏蔽。
    {
        let dir = TempDir::new("spooky-stale-unsuppress-2b");
        let cache = TempDir::new("spooky-stale-unsuppress-2b-cache");
        let pending_migration_path = dir.path().join(".migration-pending.json");

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

        let instance_a = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        instance_a.remove_object(EngineSettingsKey::COMMIT_SIGN_OFF);
        assert_eq!(instance_a.bool(EngineSettingsKey::COMMIT_SIGN_OFF), None);

        // 仅阻塞 `.migration-pending.json`：`settings.json` 写成功，`UnsuppressKey` 挂起。
        block_with_dir(&pending_migration_path);
        instance_a.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, false);
        assert!(instance_a.bucket_path(StorageBucket::Settings).exists());
        unblock_dir(&pending_migration_path);

        let instance_b = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        instance_b.remove_object(EngineSettingsKey::COMMIT_SIGN_OFF);
        assert!(!instance_b.bucket_path(StorageBucket::Settings).exists());
        assert_eq!(instance_b.bool(EngineSettingsKey::COMMIT_SIGN_OFF), None);

        // 实例 A 写其他分桶并冲刷，触发延迟 `UnsuppressKey` 结算。
        instance_a.set_data(CustomToolbarButtonEngine::KEY, b"[]".to_vec());
        assert_eq!(
            instance_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );
        assert_eq!(
            instance_a.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            None,
            "instance A must observe None after stale UnsuppressKey is discarded in scenario 2"
        );
        assert_eq!(
            instance_b.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            None,
            "instance B must keep observing None in scenario 2"
        );

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            None,
            "reopened unmigrated instance must not resurrect legacy true in scenario 2"
        );
    }
}

#[test]
fn unmigrated_remove_during_pending_clear_then_cancel_rebases_suppress_disk_base() {
    // 场景 1：挂起重置期间删键并取消，解锁后先写另一分桶再冲刷，新未迁移实例读取必须为 `None`。
    {
        let dir = TempDir::new("spooky-cancel-rebase-suppress-alpha");
        let cache = TempDir::new("spooky-cancel-rebase-suppress-alpha-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_string(
            EngineSettingsKey::PUSH_SUBMODULE_MODE,
            "on-demand".to_owned(),
        );

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        persistence.set_string(
            EngineSettingsKey::PUSH_SUBMODULE_MODE,
            "on-demand".to_owned(),
        );

        block_with_dir(&lock_path);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        persistence.remove_object(EngineSettingsKey::PUSH_SUBMODULE_MODE);
        persistence.cancel_pending_clears();
        unblock_dir(&lock_path);

        // 先对另一分桶执行写入，再冲刷全部挂起写入。
        persistence.set_data(CustomToolbarButtonEngine::KEY, b"[]".to_vec());
        assert_eq!(
            persistence.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            reopened.string(EngineSettingsKey::PUSH_SUBMODULE_MODE),
            None,
            "scenario 1: reopened unmigrated instance must read None after cross-bucket write and flush"
        );
    }

    // 场景 2：挂起重置期间删键并取消，解锁后直接调用 `migrate()`，新实例读取必须为 `None`。
    {
        let dir = TempDir::new("spooky-cancel-rebase-suppress-beta");
        let cache = TempDir::new("spooky-cancel-rebase-suppress-beta-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_string(
            EngineSettingsKey::PUSH_SUBMODULE_MODE,
            "on-demand".to_owned(),
        );

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        persistence.set_string(
            EngineSettingsKey::PUSH_SUBMODULE_MODE,
            "on-demand".to_owned(),
        );

        block_with_dir(&lock_path);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        persistence.remove_object(EngineSettingsKey::PUSH_SUBMODULE_MODE);
        persistence.cancel_pending_clears();
        unblock_dir(&lock_path);

        assert!(persistence.migrate(), "scenario 2: migrate() must succeed");

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            reopened.string(EngineSettingsKey::PUSH_SUBMODULE_MODE),
            None,
            "scenario 2: reopened instance must read None after migrate()"
        );
    }

    // 场景 3：解锁后另一实例先将 `PUSH_SUBMODULE_MODE` 改为 “check” 落盘，
    // 原实例冲刷或 `migrate()` 均不得误删或误屏蔽对端新值 “check”。
    for use_migrate in [false, true] {
        let dir = TempDir::new("spooky-cancel-rebase-suppress-gamma");
        let cache = TempDir::new("spooky-cancel-rebase-suppress-gamma-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_string(
            EngineSettingsKey::PUSH_SUBMODULE_MODE,
            "on-demand".to_owned(),
        );

        let persistence = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        persistence.set_string(
            EngineSettingsKey::PUSH_SUBMODULE_MODE,
            "on-demand".to_owned(),
        );

        block_with_dir(&lock_path);
        assert_eq!(
            persistence.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        persistence.remove_object(EngineSettingsKey::PUSH_SUBMODULE_MODE);
        persistence.cancel_pending_clears();
        unblock_dir(&lock_path);

        let peer = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        peer.set_string(EngineSettingsKey::PUSH_SUBMODULE_MODE, "check".to_owned());

        if use_migrate {
            assert!(
                persistence.migrate(),
                "scenario 3 (migrate): migrate() must succeed"
            );
        } else {
            assert_eq!(
                persistence.flush_pending_writes_outcome(),
                PersistenceFlushOutcome::Succeeded,
                "scenario 3 (flush): flush must succeed"
            );
        }

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            reopened.string(EngineSettingsKey::PUSH_SUBMODULE_MODE),
            Some("check".to_owned()),
            "scenario 3 (use_migrate={use_migrate}): peer value \"check\" must not be deleted or suppressed"
        );
    }
}

#[test]
fn unmigrated_clear_all_pending_then_retry_reset_settings_persists_suppress_legacy_settings() {
    let dir = TempDir::new("spooky-cross-scope-clear-to-reset");
    let cache = TempDir::new("spooky-cross-scope-clear-to-reset-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    let legacy_profiles = serde_json::to_vec(&vec![UserProfile::new(
        "LegacyProfile",
        "Alice",
        "alice@example.com",
        None,
    )])
    .expect("encode legacy profile");
    legacy.set_data(UserProfilesEngine::KEY, legacy_profiles);

    let persistence = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );
    persistence.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    // 未迁移态下先挂起 `clear_all`，解锁后按缩小范围调用 `retry_pending_clears(true)`。
    block_with_dir(&lock_path);
    assert_eq!(
        persistence.clear_all_outcome(),
        ClearExecutionOutcome::FailedNotStarted
    );
    unblock_dir(&lock_path);

    assert_eq!(
        persistence.retry_pending_clears(true),
        ClearRetryOutcome::Succeeded,
        "retry_pending_clears(true) after pending clear_all must succeed"
    );

    // 重启新未迁移实例：非用户设置键必须被 `SuppressLegacySettings` 屏蔽，用户数据分桶仍可读。
    let reopened = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(legacy),
        false,
    );
    assert_eq!(
        reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "non-user setting must stay suppressed after cross-scope retry_pending_clears(true)"
    );

    let reopened_profiles =
        UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    assert_eq!(
        reopened_profiles.profiles().len(),
        1,
        "legacy user profile must remain readable when keeping_data = true"
    );
}

#[test]
fn unmigrated_conflicted_remove_discards_orphan_suppress_key_against_peer_aba_write() {
    // 场景 1：挂起清理取消路径中离线删除因对端并发修改而冲突作废后，必须同步清除孤儿 `SuppressKey`，
    // 防止对端 ABA 改回原值后 `flush` 或 `migrate()` 误删对端数据。
    for flush_first in [false, true] {
        let dir = TempDir::new("spooky-aba-conflicted-remove-cancel");
        let cache = TempDir::new("spooky-aba-conflicted-remove-cancel-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

        let instance_a = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        instance_a.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

        // 锁阻塞期间挂起重置设置并在挂起期内删除该键，再解锁由对端改写为 `false`。
        block_with_dir(&lock_path);
        assert_eq!(
            instance_a.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        instance_a.remove_object(EngineSettingsKey::COMMIT_SIGN_OFF);
        unblock_dir(&lock_path);

        let instance_b = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        instance_b.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, false);

        // 再次锁住目录锁后实例 A 取消挂起清理：冲突作废 `Remove` 必须同步剔除孤儿 `SuppressKey`。
        block_with_dir(&lock_path);
        instance_a.cancel_pending_clears();
        unblock_dir(&lock_path);

        // 实例 B 将该键 ABA 改回 `true` 并落盘。
        instance_b.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

        if flush_first {
            assert_eq!(
                instance_a.flush_pending_writes_outcome(),
                PersistenceFlushOutcome::Succeeded
            );
        }

        assert!(
            instance_a.migrate(),
            "migrate() must succeed (flush_first={flush_first})"
        );
        assert_eq!(
            instance_a.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(true),
            "instance A must not delete peer ABA value true (flush_first={flush_first})"
        );

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(true),
            "reopened instance must read peer ABA value true (flush_first={flush_first})"
        );
    }

    // 场景 2：普通锁阻塞下离线删键，解锁后对端改写为 `false`，原实例执行同分桶无变更结算作废 `Remove`，
    // 随后对端 ABA 改回 `true`，冲刷与迁移均不得误删对端数据。
    {
        let dir = TempDir::new("spooky-aba-conflicted-remove-unchanged");
        let cache = TempDir::new("spooky-aba-conflicted-remove-unchanged-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

        let instance_a = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        instance_a.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

        block_with_dir(&lock_path);
        instance_a.remove_object(EngineSettingsKey::COMMIT_SIGN_OFF);
        unblock_dir(&lock_path);

        let instance_b = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        instance_b.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, false);

        // 对 `Settings` 分桶执行无变更操作触发同分桶队列结算，`Remove` 因基线不匹配而冲突作废。
        instance_a.set_string_set_member("nonExistentKey", "x", false);

        // 对端将该键 ABA 改回 `true`。
        instance_b.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

        assert_eq!(
            instance_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );
        assert!(instance_a.migrate(), "migrate() must succeed");
        assert_eq!(
            instance_a.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(true),
            "instance A must preserve peer ABA value true after unchanged settlement"
        );

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
            Some(true),
            "reopened instance must read peer ABA value true after unchanged settlement"
        );
    }
}

#[test]
fn unmigrated_same_bucket_unchanged_settlement_flushes_pending_suppress_key() {
    let dir = TempDir::new("spooky-unchanged-settle-flush-suppress");
    let cache = TempDir::new("spooky-unchanged-settle-flush-suppress-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    let instance_a = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );
    assert!(!instance_a.bucket_path(StorageBucket::Settings).exists());

    // 锁阻塞期间离线删除未落盘的旧源键，解锁后仅执行一次同分桶无变更操作结算挂起队列。
    block_with_dir(&lock_path);
    instance_a.remove_object(EngineSettingsKey::COMMIT_SIGN_OFF);
    unblock_dir(&lock_path);

    instance_a.set_string_set_member("nonExistentKey", "x", false);

    assert!(
        !instance_a.has_pending_writes(),
        "same-bucket unchanged settlement must also flush pending SuppressKey so has_pending_writes() becomes false"
    );

    let observer = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(legacy),
        false,
    );
    assert_eq!(
        observer.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        None,
        "new unmigrated instance must observe None because .migration-pending.json was flushed during unchanged settlement"
    );
}

#[cfg(unix)]
#[test]
fn transactional_write_failure_must_not_advance_bucket_stamp_or_leave_orphan_suppression() {
    use std::os::unix::fs::PermissionsExt;

    use crate::engine::bookmarks::{BookmarkDeleteTarget, BookmarkMutationError};
    use crate::engine::ports::{DataMutationDecision, DataUpdateStatus};

    const RECENTS_KEY: &str = BookmarkEngine::RECENTS_CLEARED_KEY;
    const BOOKMARKS_KEY: &str = "repositoryBookmarks";

    for (migrated, use_structured_delete) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let dir = TempDir::new("spooky-txn-fail-stamp");
        let cache = TempDir::new("spooky-txn-fail-stamp-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_date(RECENTS_KEY, 100.0);

        let instance_a = if migrated {
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf())
        } else {
            FilePersistence::with_legacy_fallback(
                dir.path().to_path_buf(),
                cache.path().to_path_buf(),
                Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
                false,
            )
        };

        let bm_a = BookmarkEngine::new(Arc::clone(&instance_a) as Arc<dyn PersistencePort>, None);
        instance_a.set_date(RECENTS_KEY, 100.0);
        bm_a.add_folder("Initial", None, None)
            .expect("seed initial bookmark folder");

        // 建立 `Stamp_1` 缓存并捕获待删除书签目标。
        assert_eq!(instance_a.date(RECENTS_KEY), Some(100.0));
        let initial_items = bm_a.items();
        assert_eq!(initial_items.len(), 1);
        let initial_target = BookmarkDeleteTarget {
            bookmark: initial_items[0].clone(),
            parent_id: None,
        };

        // 锁阻塞下实例 A 离线删除 `K1`：内存移除 `K1`、置位屏蔽并排队 `Remove(base = 100.0)`。
        block_with_dir(&lock_path);
        instance_a.remove_object(RECENTS_KEY);
        assert_eq!(instance_a.date(RECENTS_KEY), None);
        unblock_dir(&lock_path);

        // 解锁后对端实例 B 更新 `K1 = 200.0` 并新增书签 “PeerBookmark” 落盘（磁盘指纹推进至 `Stamp_2`）。
        let instance_b = if migrated {
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf())
        } else {
            FilePersistence::with_legacy_fallback(
                dir.path().to_path_buf(),
                cache.path().to_path_buf(),
                Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
                false,
            )
        };
        let bm_b = BookmarkEngine::new(Arc::clone(&instance_b) as Arc<dyn PersistencePort>, None);
        instance_b.set_date(RECENTS_KEY, 200.0);
        bm_b.add_folder("PeerBookmark", None, None)
            .expect("peer adds bookmark folder");
        assert!(
            lock_path.exists(),
            "storage lock file must exist before making dir read-only"
        );

        // 临时将目录设为 `0o555`：`.storage.lock` 已存在仍可加锁，但写临时文件落盘必然失败。
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
            .expect("mark support dir readonly");

        let write_failed = if use_structured_delete {
            matches!(
                bm_a.delete_targets(&[initial_target], true),
                Err(BookmarkMutationError::WriteFailed)
            )
        } else {
            instance_a.try_update_data(BOOKMARKS_KEY, true, &mut |_| {
                DataMutationDecision::Write(b"[]".to_vec())
            }) == DataUpdateStatus::WriteFailed
        };

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
            .expect("restore support dir writable");

        assert!(
            write_failed,
            "transactional write must fail on read-only dir (migrated={migrated}, structured={use_structured_delete})"
        );

        // 恢复目录权限后，实例 A 必须立即可见对端落盘的最新值 `200.0` 与书签 “PeerBookmark”，不得永久卡在旧缓存。
        assert_eq!(
            instance_a.date(RECENTS_KEY),
            Some(200.0),
            "instance A must immediately observe peer date 200.0 after failed transactional write (migrated={migrated}, structured={use_structured_delete})"
        );

        let persisted_bm_bytes = instance_a
            .data(BOOKMARKS_KEY)
            .expect("bookmarks data must remain readable");
        let persisted_bm_text = String::from_utf8(persisted_bm_bytes).expect("valid utf-8");
        assert!(
            persisted_bm_text.contains("PeerBookmark"),
            "instance A must immediately observe PeerBookmark in bookmarks bucket (migrated={migrated}, structured={use_structured_delete})"
        );

        if !migrated {
            let still_suppressed = instance_a
                .state
                .lock()
                .expect("state lock")
                .suppressed_legacy_keys
                .contains(RECENTS_KEY);
            assert!(
                !still_suppressed,
                "conflicted remove suppression for K1 must be cleared after failed transactional write (structured={use_structured_delete})"
            );
            assert!(
                instance_a.migrate(),
                "migrate() must succeed after failed transactional write (structured={use_structured_delete})"
            );
            assert_eq!(
                instance_a.date(RECENTS_KEY),
                Some(200.0),
                "migrate() must preserve peer date 200.0 without orphan suppression (structured={use_structured_delete})"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn taking_last_bucket_key_on_unlink_failure_clears_bucket_cache_and_prevents_double_take() {
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    use crate::engine::host_aliases::HostAliasRecordsEngine;

    const FOLDERS_KEY: &str = HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY;
    const LOCATIONS_KEY: &str = HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY;

    // 场景 1：取空分桶中唯一 `StringDictionary` 键时目录 `0o555` 导致 `unlink` 失败并转入 `pending_writes`，
    // 内存分桶缓存必须同步移除，避免回读僵尸旧值或发生二次重复消费。
    {
        let dir = TempDir::new("spooky-take-last-key-unlink-fail");
        let cache = TempDir::new("spooky-take-last-key-unlink-fail-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let bucket = StorageBucket::for_key(FOLDERS_KEY);

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        persistence.set_string_dictionary_entry(FOLDERS_KEY, "a", Some("1".to_owned()));

        // 先落盘并读入缓存，确认目标分桶文件与目录锁文件均已存在。
        assert_eq!(
            persistence.string_dictionary(FOLDERS_KEY),
            Some(HashMap::from([("a".to_owned(), "1".to_owned())]))
        );
        assert!(persistence.bucket_path(bucket).exists());
        assert!(lock_path.exists());

        // 目录设为 `0o555`：已有 `.storage.lock` 可加锁，但删除空分桶文件必然失败。
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
            .expect("mark support dir readonly");

        let first_take = persistence.take_string_dictionary_entry(FOLDERS_KEY, "a");
        let read_after_take = persistence.string_dictionary(FOLDERS_KEY);
        let direct_second_take = persistence.take_string_dictionary_entry(FOLDERS_KEY, "a");

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
            .expect("restore support dir writable");

        // 恢复目录写权限但尚未冲刷前，阻塞目录锁再次取出，确认离线回退路径同样不会重复消费。
        block_with_dir(&lock_path);
        let locked_out_second_take = persistence.take_string_dictionary_entry(FOLDERS_KEY, "a");
        unblock_dir(&lock_path);

        assert_eq!(
            first_take,
            Some("1".to_owned()),
            "first take must return the existing value even when unlink fails"
        );
        assert_eq!(
            read_after_take, None,
            "same instance must read None immediately after taking the last key on unlink failure"
        );
        assert_eq!(
            direct_second_take, None,
            "direct second take must return None without consuming the same entry twice"
        );
        assert_eq!(
            locked_out_second_take, None,
            "second take while storage lock is blocked must return None without consuming the same entry twice"
        );

        assert_eq!(
            persistence.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded,
            "flushing pending remove after restoring permissions must succeed"
        );
        assert!(
            !persistence.bucket_path(bucket).exists(),
            "empty bucket file must be removed from disk after flush"
        );
        assert_eq!(persistence.string_dictionary(FOLDERS_KEY), None);
    }

    // 场景 2：冲刷挂起 `Remove` 使磁盘与队列合并结果变空但目录 `0o555` 导致 `unlink` 失败时，
    // `flush_single_bucket_pending_locked` 同样必须清空内存分桶缓存，不得残留对端已删除的同分桶旧键。
    {
        let dir = TempDir::new("spooky-flush-empty-unlink-fail");
        let cache = TempDir::new("spooky-flush-empty-unlink-fail-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let bucket = StorageBucket::for_key(FOLDERS_KEY);

        let instance_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        instance_a.set_string_dictionary_entry(FOLDERS_KEY, "a", Some("1".to_owned()));
        instance_a.set_string_dictionary_entry(LOCATIONS_KEY, "host", Some("/srv".to_owned()));

        assert_eq!(
            instance_a.string_dictionary(LOCATIONS_KEY),
            Some(HashMap::from([("host".to_owned(), "/srv".to_owned())]))
        );

        // 锁阻塞期间实例 A 离线删除 `FOLDERS_KEY`，此时实例 A 缓存中仍留有 `LOCATIONS_KEY`。
        block_with_dir(&lock_path);
        instance_a.remove_object(FOLDERS_KEY);
        unblock_dir(&lock_path);

        // 对端实例 B 删除 `LOCATIONS_KEY`，磁盘上仅剩 `FOLDERS_KEY`。
        let instance_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        instance_b.remove_object(LOCATIONS_KEY);
        assert!(instance_a.bucket_path(bucket).exists());
        assert!(lock_path.exists());

        // 目录设为 `0o555` 后由实例 A 冲刷：重放 `Remove(FOLDERS_KEY)` 后合并结果为空，删盘失败。
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
            .expect("mark support dir readonly");

        let flush_under_ro = instance_a.flush_pending_writes_outcome();
        let peer_deleted_key_after_fail = instance_a.string_dictionary(LOCATIONS_KEY);

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
            .expect("restore support dir writable");

        assert_eq!(
            flush_under_ro,
            PersistenceFlushOutcome::TransientFailure,
            "flush must report TransientFailure when unlinking empty bucket fails"
        );
        assert_eq!(
            peer_deleted_key_after_fail, None,
            "bucket cache must be cleared after empty unlink failure so peer-deleted sibling key is not returned"
        );

        assert_eq!(
            instance_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded,
            "subsequent flush after restoring permissions must succeed"
        );
        assert!(
            !instance_a.bucket_path(bucket).exists(),
            "empty bucket file must be removed from disk after retry flush"
        );
    }
}

#[cfg(unix)]
#[test]
fn persist_replayed_only_write_failure_syncs_bucket_cache_and_prevents_double_take() {
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    use crate::engine::host_aliases::HostAliasRecordsEngine;

    const FOLDERS_KEY: &str = HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY;
    const LOCATIONS_KEY: &str = HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY;

    // 场景 1：仅重放挂起集合操作使空分桶删盘失败时，内存缓存必须同步清空并阻止再次取出同一子键。
    {
        let dir = TempDir::new("spooky-replayed-only-empty-unlink-fail");
        let cache = TempDir::new("spooky-replayed-only-empty-unlink-fail-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let bucket = StorageBucket::for_key(FOLDERS_KEY);

        let instance_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        instance_a.set_string_dictionary_entry(FOLDERS_KEY, "a", Some("1".to_owned()));
        instance_a.set_string_dictionary_entry(FOLDERS_KEY, "b", Some("2".to_owned()));

        assert!(instance_a.bucket_path(bucket).exists());
        assert!(lock_path.exists());

        // 锁阻塞期间实例 A 取出 “a”，待重放队列保留对 “a” 的删除与空字典删键语义。
        block_with_dir(&lock_path);
        assert_eq!(
            instance_a.take_string_dictionary_entry(FOLDERS_KEY, "a"),
            Some("1".to_owned())
        );
        unblock_dir(&lock_path);

        // 对端实例 B 取出 “b” 落盘后，磁盘上仅剩 “a”。
        let instance_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            instance_b.take_string_dictionary_entry(FOLDERS_KEY, "b"),
            Some("2".to_owned())
        );

        // 目录设为 `0o555` 后由实例 A 取出 “b”：重放合并后字典与分桶均变空，触发 `unlink` 失败。
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
            .expect("mark support dir readonly");

        let take_b_under_ro = instance_a.take_string_dictionary_entry(FOLDERS_KEY, "b");
        let read_after_fail = instance_a.string_dictionary(FOLDERS_KEY);
        let direct_second_take = instance_a.take_string_dictionary_entry(FOLDERS_KEY, "b");

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
            .expect("restore support dir writable");

        // 恢复目录写权限但尚未冲刷前，锁阻塞下再次取出同样必须返回 `None`。
        block_with_dir(&lock_path);
        let locked_second_take = instance_a.take_string_dictionary_entry(FOLDERS_KEY, "b");
        unblock_dir(&lock_path);

        assert_eq!(
            take_b_under_ro, None,
            "taking peer-consumed key during replay unlink failure must return None"
        );
        assert_eq!(
            read_after_fail, None,
            "string_dictionary must immediately return None after empty bucket unlink failure"
        );
        assert_eq!(
            direct_second_take, None,
            "direct second take after empty bucket unlink failure must return None"
        );
        assert_eq!(
            locked_second_take, None,
            "locked-out second take after empty bucket unlink failure must return None"
        );

        assert_eq!(
            instance_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded,
            "flush after restoring permissions must succeed"
        );
        assert!(
            !instance_a.bucket_path(bucket).exists(),
            "empty bucket file must be removed from disk after flush"
        );
        assert_eq!(instance_a.string_dictionary(FOLDERS_KEY), None);
    }

    // 场景 2：同分桶存在另一键 `SERVER_LOCAL_LOCATIONS_KEY` 导致非空写盘失败时，
    // 内存缓存必须同步为重放后的结果（移除已空的 `FOLDERS_KEY`、保留 `LOCATIONS_KEY`）并阻止二次取出。
    {
        let dir = TempDir::new("spooky-replayed-only-nonempty-write-fail");
        let cache = TempDir::new("spooky-replayed-only-nonempty-write-fail-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let bucket = StorageBucket::for_key(FOLDERS_KEY);

        let instance_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        instance_a.set_string_dictionary_entry(FOLDERS_KEY, "a", Some("1".to_owned()));
        instance_a.set_string_dictionary_entry(FOLDERS_KEY, "b", Some("2".to_owned()));
        instance_a.set_string_dictionary_entry(LOCATIONS_KEY, "host", Some("/srv".to_owned()));

        assert!(instance_a.bucket_path(bucket).exists());
        assert!(lock_path.exists());

        block_with_dir(&lock_path);
        assert_eq!(
            instance_a.take_string_dictionary_entry(FOLDERS_KEY, "a"),
            Some("1".to_owned())
        );
        unblock_dir(&lock_path);

        let instance_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            instance_b.take_string_dictionary_entry(FOLDERS_KEY, "b"),
            Some("2".to_owned())
        );

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
            .expect("mark support dir readonly");

        let take_b_under_ro = instance_a.take_string_dictionary_entry(FOLDERS_KEY, "b");
        let folders_after_fail = instance_a.string_dictionary(FOLDERS_KEY);
        let locations_after_fail = instance_a.string_dictionary(LOCATIONS_KEY);
        let direct_second_take = instance_a.take_string_dictionary_entry(FOLDERS_KEY, "b");

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
            .expect("restore support dir writable");

        block_with_dir(&lock_path);
        let locked_second_take = instance_a.take_string_dictionary_entry(FOLDERS_KEY, "b");
        unblock_dir(&lock_path);

        assert_eq!(
            take_b_under_ro, None,
            "taking peer-consumed key during non-empty replay write failure must return None"
        );
        assert_eq!(
            folders_after_fail, None,
            "emptied dictionary key must immediately read None after non-empty write failure"
        );
        assert_eq!(
            locations_after_fail,
            Some(HashMap::from([("host".to_owned(), "/srv".to_owned())])),
            "sibling key in the same bucket must remain intact after non-empty write failure"
        );
        assert_eq!(
            direct_second_take, None,
            "direct second take after non-empty write failure must return None"
        );
        assert_eq!(
            locked_second_take, None,
            "locked-out second take after non-empty write failure must return None"
        );

        assert_eq!(
            instance_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded,
            "flush after restoring permissions must succeed for non-empty bucket"
        );
        assert_eq!(instance_a.string_dictionary(FOLDERS_KEY), None);
        assert_eq!(
            instance_a.string_dictionary(LOCATIONS_KEY),
            Some(HashMap::from([("host".to_owned(), "/srv".to_owned())]))
        );
    }
}

#[cfg(unix)]
#[test]
fn unmigrated_concurrent_take_emptying_string_dictionary_never_resurrects_legacy() {
    use std::os::unix::fs::PermissionsExt;

    use crate::engine::host_aliases::HostAliasRecordsEngine;

    const FOLDERS_KEY: &str = HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY;

    // 构造未迁移态夹具：旧源与磁盘分桶均含 `{"a": "1", "b": "2"}`，实例 A 锁阻塞取走 “a”，
    // 解锁后对端实例 B 取走 “b” 落盘，使得两实例待合并结果恰好把整键取空。
    let setup_concurrent_empty = |prefix: &str| {
        let dir = TempDir::new(prefix);
        let cache = TempDir::new(&format!("{prefix}-cache"));
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_string_dictionary_entry(FOLDERS_KEY, "a", Some("1".to_owned()));
        legacy.set_string_dictionary_entry(FOLDERS_KEY, "b", Some("2".to_owned()));

        let instance_a = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        instance_a.set_string_dictionary_entry(FOLDERS_KEY, "a", Some("1".to_owned()));
        instance_a.set_string_dictionary_entry(FOLDERS_KEY, "b", Some("2".to_owned()));

        block_with_dir(&lock_path);
        assert_eq!(
            instance_a.take_string_dictionary_entry(FOLDERS_KEY, "a"),
            Some("1".to_owned())
        );
        unblock_dir(&lock_path);

        let instance_b = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        assert_eq!(
            instance_b.take_string_dictionary_entry(FOLDERS_KEY, "b"),
            Some("2".to_owned())
        );

        (dir, cache, legacy, instance_a)
    };

    // 场景 1：`0o555` 下实例 A 触发重放合并为空且删盘失败时，立即读取不得回退到 `legacy` 旧源。
    {
        let (dir, cache, legacy, instance_a) =
            setup_concurrent_empty("spooky-unmigrated-take-ro-fail");

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
            .expect("mark support dir readonly");

        let take_under_ro = instance_a.take_string_dictionary_entry(FOLDERS_KEY, "b");
        let read_under_ro = instance_a.string_dictionary(FOLDERS_KEY);
        let second_take_under_ro = instance_a.take_string_dictionary_entry(FOLDERS_KEY, "b");

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
            .expect("restore support dir writable");

        assert_eq!(
            take_under_ro, None,
            "replay merging to empty on read-only dir must return None"
        );
        assert_eq!(
            read_under_ro, None,
            "unmigrated instance must not fall back to legacy after replay emptied key on unlink failure"
        );
        assert_eq!(
            second_take_under_ro, None,
            "second take on read-only dir must not resurrect legacy entry"
        );

        assert_eq!(
            instance_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded,
            "flushing after restoring permissions must succeed"
        );
        assert_eq!(instance_a.string_dictionary(FOLDERS_KEY), None);

        let observer = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            observer.string_dictionary(FOLDERS_KEY),
            None,
            "new unmigrated instance must also read None after flush"
        );
    }

    // 场景 2：正常 `0o755` 下实例 A 冲刷挂起队列合并取空后，原实例与新开未迁移实例读取均为 `None`。
    {
        let (dir, cache, legacy, instance_a) =
            setup_concurrent_empty("spooky-unmigrated-take-flush");

        assert_eq!(
            instance_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded,
            "flush_pending_writes_outcome must succeed on writable dir"
        );
        assert_eq!(
            instance_a.string_dictionary(FOLDERS_KEY),
            None,
            "original unmigrated instance must read None after flushing merged empty dictionary"
        );

        let observer = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            observer.string_dictionary(FOLDERS_KEY),
            None,
            "newly opened unmigrated instance must read None without resurrecting legacy"
        );
    }

    // 场景 3：独立目录解锁后实例 A 直接调用 `migrate()`，迁移后原实例与新开实例读取均为 `None`。
    {
        let (dir, cache, legacy, instance_a) =
            setup_concurrent_empty("spooky-unmigrated-take-migrate");

        assert!(
            instance_a.migrate(),
            "migrate() must succeed when replaying concurrent take that empties dictionary"
        );
        assert_eq!(
            instance_a.string_dictionary(FOLDERS_KEY),
            None,
            "instance A must read None after migrate() without resurrecting legacy"
        );

        let reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );
        assert_eq!(
            reopened.string_dictionary(FOLDERS_KEY),
            None,
            "reopened instance after migrate() must read None"
        );
    }
}
