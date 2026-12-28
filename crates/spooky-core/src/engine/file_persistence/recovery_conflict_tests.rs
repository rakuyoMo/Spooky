//! 延迟清理时间线基准、整集合离线变更合并冲突、读取期原子替换指纹错配与损坏载荷反馈测试。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::engine::bookmarks::{BookmarkEngine, BookmarkMutationError};
use crate::engine::credentials::{
    AccountGitCredentialsEngine, PullRequestAssociation, PullRequestAssociationError,
    PullRequestAssociations,
};
use crate::engine::hosting_accounts::HostingAccountsEngine;
use crate::engine::mount_state::ServerLocalLocation;
use crate::engine::ports::{
    CoreEngineEvent, EngineEventBus, InMemoryPersistence, InMemorySecretStore,
    PersistenceDisposition, PersistencePort, SecretStorePort, StorageCollectionError,
};
use crate::engine::profiles::{UserProfile, UserProfileError, UserProfilesEngine};
use crate::engine::settings::EngineSettingsKey;
use crate::engine::toolbar::{CustomToolbarButton, CustomToolbarButtonEngine};
use crate::engine::wire::{EngineRepositoryLocation, generate_uuid_v4_upper};
use crate::hosting::{HostingAuthentication, HostingInstance, HostingRuntime, HostingUser};

use super::wire::{STORAGE_LOCK_FILE_NAME, STORAGE_SCHEMA_VERSION, StorageBucket};
use super::{ClearRetryOutcome, FilePersistence};

/// 测试结束后自动清理的隔离临时目录，并在析构前恢复可写权限。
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

/// 通过在目标路径创建同名目录阻塞后续文件锁或单文件写入。
fn block_with_dir(path: &Path) {
    let _ = fs::remove_file(path);
    fs::create_dir_all(path).expect("create blocking directory");
}

/// 移除用于故障注入的占位目录。
fn unblock_dir(path: &Path) {
    fs::remove_dir_all(path).expect("remove blocking directory");
}

/// 预置初始设置、书签与 `Activity/`、`Baselines/` 归档，供延迟清理测试复用。
fn seed_initial_workspace(support_dir: &Path, caches_dir: &Path) {
    let seed = FilePersistence::new(support_dir.to_path_buf(), caches_dir.to_path_buf());
    seed.set_bool(EngineSettingsKey::FETCH_PRUNE, true);

    let bookmarks = BookmarkEngine::new(Arc::clone(&seed) as Arc<dyn PersistencePort>, None);
    let _ = bookmarks.add_folder("InitialFolder", None, None);

    let activity_dir = support_dir.join("Activity");
    let baselines_dir = support_dir.join("Baselines");
    fs::create_dir_all(&activity_dir).expect("create activity dir");
    fs::create_dir_all(&baselines_dir).expect("create baselines dir");
    fs::write(activity_dir.join("initial.json"), br#"{"id":"init"}"#).expect("seed activity");
    fs::write(baselines_dir.join("initial.json"), br#"{"id":"init"}"#).expect("seed baseline");
}

/// 通过独立实例 B 写入并发新设置、新书签与新归档，并重开校验已落盘。
fn write_concurrent_b_data(support_dir: &Path, caches_dir: &Path) {
    let p_b = FilePersistence::new(support_dir.to_path_buf(), caches_dir.to_path_buf());
    p_b.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
    let _ = bm_b.add_folder("ConcurrentFolderB", None, None);

    let activity_dir = support_dir.join("Activity");
    let baselines_dir = support_dir.join("Baselines");
    fs::create_dir_all(&activity_dir).expect("create activity dir for B");
    fs::create_dir_all(&baselines_dir).expect("create baselines dir for B");
    fs::write(activity_dir.join("from-b.json"), br#"{"id":"b"}"#).expect("write B activity");
    fs::write(baselines_dir.join("from-b.json"), br#"{"id":"b"}"#).expect("write B baseline");

    // 重开校验 B 的数据已真实落盘。
    let verify = FilePersistence::new(support_dir.to_path_buf(), caches_dir.to_path_buf());
    assert_eq!(verify.bool(EngineSettingsKey::COMMIT_SIGN_OFF), Some(true));

    let verify_bm = BookmarkEngine::new(Arc::clone(&verify) as Arc<dyn PersistencePort>, None);
    assert!(
        verify_bm
            .items()
            .iter()
            .any(|item| item.name == "ConcurrentFolderB")
    );
}

/// 核对重开全新实例 C 后，B 并发写入的新设置、新书签与新归档均完整保留。
fn assert_concurrent_b_data_preserved(support_dir: &Path, caches_dir: &Path, context: &str) {
    let reopened = FilePersistence::new(support_dir.to_path_buf(), caches_dir.to_path_buf());
    assert_eq!(
        reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        Some(true),
        "{context}: B's commitSignOff setting must be preserved"
    );

    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    assert!(
        reopened_bm
            .items()
            .iter()
            .any(|item| item.name == "ConcurrentFolderB"),
        "{context}: B's bookmark folder must be preserved"
    );

    assert!(
        support_dir.join("Activity").join("from-b.json").is_file(),
        "{context}: B's activity archive must be preserved"
    );
    assert!(
        support_dir.join("Baselines").join("from-b.json").is_file(),
        "{context}: B's baseline archive must be preserved"
    );
}

/// 清理失败后恢复触发路径分类。
#[derive(Clone, Copy)]
enum RecoveryTrigger {
    /// 普通单键写入 `fetchAllRemotes = true`。
    SingleKeyWrite,

    /// 显式调用 `flush_pending_writes()`。
    ExplicitFlush,

    /// 触发未迁移实例的 `migrate()` 路径。
    Migrate,
}

/// 清理操作类型。
#[derive(Clone, Copy)]
enum ClearOperation {
    /// `reset_settings()`。
    ResetSettings,

    /// `clear_all()`。
    ClearAll,
}

/// 运行 “A 清理失败 → B 写入并发新数据 → A 触发指定恢复路径 → 重开核对 B 数据完好” 的统一场景。
fn run_pending_clear_concurrency_case(op: ClearOperation, trigger: RecoveryTrigger) {
    let dir = TempDir::new("spooky-pending-clear-base");
    let cache = TempDir::new("spooky-pending-clear-base-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    seed_initial_workspace(dir.path(), cache.path());

    let p_a = match trigger {
        RecoveryTrigger::Migrate => {
            let legacy = Arc::new(InMemoryPersistence::new(
                dir.path().to_path_buf(),
                cache.path().to_path_buf(),
            ));
            legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
            FilePersistence::with_legacy_fallback(
                dir.path().to_path_buf(),
                cache.path().to_path_buf(),
                Some(legacy as Arc<dyn PersistencePort>),
                false,
            )
        }

        RecoveryTrigger::SingleKeyWrite | RecoveryTrigger::ExplicitFlush => {
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf())
        }
    };

    // 阻塞目录锁令 A 的清理返回失败。
    block_with_dir(&lock_path);

    let cleared = match op {
        ClearOperation::ResetSettings => p_a.reset_settings(),
        ClearOperation::ClearAll => p_a.clear_all(),
    };
    assert!(!cleared, "clear must return false while lock is blocked");

    unblock_dir(&lock_path);

    // 锁恢复后，独立实例 B 写入全新的设置、书签与归档。
    write_concurrent_b_data(dir.path(), cache.path());

    let label = match (op, trigger) {
        (ClearOperation::ResetSettings, RecoveryTrigger::SingleKeyWrite) => {
            "reset_settings + single_key_write"
        }

        (ClearOperation::ResetSettings, RecoveryTrigger::ExplicitFlush) => {
            "reset_settings + flush_pending_writes"
        }

        (ClearOperation::ResetSettings, RecoveryTrigger::Migrate) => "reset_settings + migrate",

        (ClearOperation::ClearAll, RecoveryTrigger::SingleKeyWrite) => {
            "clear_all + single_key_write"
        }

        (ClearOperation::ClearAll, RecoveryTrigger::ExplicitFlush) => {
            "clear_all + flush_pending_writes"
        }

        (ClearOperation::ClearAll, RecoveryTrigger::Migrate) => "clear_all + migrate",
    };

    match trigger {
        RecoveryTrigger::SingleKeyWrite => {
            p_a.set_bool(EngineSettingsKey::FETCH_ALL_REMOTES, true);
        }

        RecoveryTrigger::ExplicitFlush => {
            assert!(
                !p_a.flush_pending_writes(),
                "{label}: flush_pending_writes must return false when concurrent new data blocks stale clear"
            );
        }

        RecoveryTrigger::Migrate => {
            let _ = p_a.migrate();
        }
    }

    assert_concurrent_b_data_preserved(dir.path(), cache.path(), label);
}

#[test]
fn failed_reset_settings_does_not_delete_concurrent_writes_on_recovery() {
    run_pending_clear_concurrency_case(
        ClearOperation::ResetSettings,
        RecoveryTrigger::SingleKeyWrite,
    );
    run_pending_clear_concurrency_case(
        ClearOperation::ResetSettings,
        RecoveryTrigger::ExplicitFlush,
    );
    run_pending_clear_concurrency_case(ClearOperation::ResetSettings, RecoveryTrigger::Migrate);
}

#[test]
fn failed_clear_all_does_not_delete_concurrent_writes_on_recovery() {
    run_pending_clear_concurrency_case(ClearOperation::ClearAll, RecoveryTrigger::SingleKeyWrite);
    run_pending_clear_concurrency_case(ClearOperation::ClearAll, RecoveryTrigger::ExplicitFlush);
    run_pending_clear_concurrency_case(ClearOperation::ClearAll, RecoveryTrigger::Migrate);
}

#[test]
fn offline_bookmark_additions_merge_with_concurrent_instance_additions() {
    let dir = TempDir::new("spooky-bm-merge");
    let cache = TempDir::new("spooky-bm-merge-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    let _folder_a = bm1.add_folder("A", None, None);

    // 锁阻塞期间实例 1 离线新增 B。
    block_with_dir(&lock_path);
    let _folder_b = bm1.add_folder("B", None, None);
    unblock_dir(&lock_path);

    // 锁恢复后实例 2 正常新增 C。
    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    let _folder_c = bm2.add_folder("C", None, None);

    // 实例 1 再新增 D，触发挂起状态重放。
    let _folder_d = bm1.add_folder("D", None, None);

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    let names: BTreeSet<String> = reopened_bm
        .items()
        .into_iter()
        .map(|item| item.name)
        .collect();

    assert_eq!(
        names,
        BTreeSet::from([
            "A".to_owned(),
            "B".to_owned(),
            "C".to_owned(),
            "D".to_owned(),
        ]),
        "all four independent bookmark additions A, B, C, D must be preserved"
    );
}

#[test]
fn offline_bookmark_child_addition_under_concurrently_deleted_folder_reports_conflict() {
    let dir = TempDir::new("spooky-bm-deleted-parent");
    let cache = TempDir::new("spooky-bm-deleted-parent-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    let folder_a_id = bm1.add_folder("A", None, None).expect("seed folder A").id;

    // 锁阻塞期间实例 1 在文件夹 A 下新增子仓库书签 B。
    block_with_dir(&lock_path);
    let child_b = bm1
        .add(
            EngineRepositoryLocation::local("/tmp/repo-b"),
            Some(&folder_a_id),
            None,
        )
        .expect("queue child B under folder A");
    assert_eq!(child_b.disposition, PersistenceDisposition::QueuedPending);
    unblock_dir(&lock_path);

    // 锁恢复后实例 2 删除父文件夹 A。
    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    bm2.delete(&[folder_a_id]).expect("delete folder A");

    // 实例 1 尝试冲刷：不得复活 A，也不得静默丢弃冲突。
    let flushed = p1.flush_pending_writes();
    assert!(
        !flushed,
        "flush_pending_writes must return false when parent folder was concurrently deleted"
    );
    assert!(
        p1.has_pending_writes(),
        "has_pending_writes must remain true to signal unresolved conflict"
    );

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    assert!(
        reopened_bm.items().is_empty(),
        "deleted folder A must not be resurrected"
    );
}

#[test]
fn offline_user_profiles_addition_merges_with_concurrent_instance() {
    let dir = TempDir::new("spooky-profiles-merge");
    let cache = TempDir::new("spooky-profiles-merge-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles1 = UserProfilesEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    profiles1
        .save(UserProfile::new("Init", "Init", "init@example.com", None))
        .expect("seed init profile");

    block_with_dir(&lock_path);
    profiles1
        .save(UserProfile::new("P1", "User One", "p1@example.com", None))
        .expect("offline save P1");
    unblock_dir(&lock_path);

    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles2 = UserProfilesEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    profiles2
        .save(UserProfile::new("P2", "User Two", "p2@example.com", None))
        .expect("online save P2");

    assert!(p1.flush_pending_writes());

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_profiles =
        UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    let titles: BTreeSet<String> = reopened_profiles
        .profiles()
        .into_iter()
        .map(|item| item.title)
        .collect();

    assert_eq!(
        titles,
        BTreeSet::from(["Init".to_owned(), "P1".to_owned(), "P2".to_owned()]),
        "offline profile P1 and online profile P2 must both be preserved"
    );
}

#[test]
fn offline_toolbar_buttons_addition_merges_with_concurrent_instance() {
    let dir = TempDir::new("spooky-toolbar-merge");
    let cache = TempDir::new("spooky-toolbar-merge-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let tb1 = CustomToolbarButtonEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    tb1.save(CustomToolbarButton::default_new("Init", "echo init"))
        .expect("seed init button");

    block_with_dir(&lock_path);
    tb1.save(CustomToolbarButton::default_new("T1", "echo t1"))
        .expect("queue T1");
    unblock_dir(&lock_path);

    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let tb2 = CustomToolbarButtonEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    tb2.save(CustomToolbarButton::default_new("T2", "echo t2"))
        .expect("save T2");

    assert!(p1.flush_pending_writes());

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_tb =
        CustomToolbarButtonEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    let names: BTreeSet<String> = reopened_tb
        .buttons()
        .into_iter()
        .map(|item| item.name)
        .collect();

    assert_eq!(
        names,
        BTreeSet::from(["Init".to_owned(), "T1".to_owned(), "T2".to_owned()]),
        "offline button T1 and online button T2 must both be preserved"
    );
}

#[test]
fn offline_pull_request_associations_addition_merges_with_concurrent_instance() {
    let dir = TempDir::new("spooky-pr-assoc-merge");
    let cache = TempDir::new("spooky-pr-assoc-merge-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let init_url = "https://github.com/org/init.git";
    let url_1 = "https://github.com/org/repo-1.git";
    let url_2 = "https://github.com/org/repo-2.git";

    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-INIT", None)),
        init_url,
        p1.as_ref(),
    )
    .expect("seed init assoc");

    block_with_dir(&lock_path);
    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-1", None)),
        url_1,
        p1.as_ref(),
    )
    .expect("queue assoc 1");
    unblock_dir(&lock_path);

    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-2", None)),
        url_2,
        p2.as_ref(),
    )
    .expect("save assoc 2");

    assert!(p1.flush_pending_writes());

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let all = PullRequestAssociations::load(reopened.as_ref());

    assert_eq!(
        all.get(init_url).map(|v| v.account.as_str()),
        Some("ACC-INIT")
    );
    assert_eq!(
        all.get(url_1).map(|v| v.account.as_str()),
        Some("ACC-1"),
        "offline pull request association for repo-1 must be preserved"
    );
    assert_eq!(
        all.get(url_2).map(|v| v.account.as_str()),
        Some("ACC-2"),
        "online pull request association for repo-2 must be preserved"
    );
}

/// 构造包含单个 `fetchPrune` 布尔键的合法 `settings.json` 分桶字节。
#[cfg(unix)]
fn settings_bucket_bytes(fetch_prune: bool) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "fetchPrune": {
                "type": "bool",
                "value": fetch_prune
            }
        }
    }))
    .expect("serialize settings bucket")
}

/// 在指定路径创建 POSIX FIFO 命名管道。
#[cfg(unix)]
fn create_fifo(path: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).expect("fifo path cstring");
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());
}

/// 读取期间文件发生外部变更的演进类型。
#[cfg(unix)]
enum MidReadMutation {
    /// 原子重命名替换为包含 `fetchPrune = true` 的新常规文件。
    AtomicReplaceWithTrue,

    /// 读取期间删除该分桶文件。
    DeleteFile,

    /// 读取期间删除后重建为包含 `fetchPrune = true` 的新常规文件。
    DeleteAndRecreateWithTrue,
}

/// 使用真实 FIFO 控制读取先后顺序，验证读取期间文件替换 / 删除 / 重建后下一次读取与新实例一致。
#[cfg(unix)]
fn run_mid_read_stamp_race_case(mutation: MidReadMutation, expected_after: Option<bool>) {
    use std::fs::OpenOptions;
    use std::io::Write;

    let dir = TempDir::new("spooky-fifo-stamp-race");
    let cache = TempDir::new("spooky-fifo-stamp-race-cache");
    let settings_path = dir.path().join(StorageBucket::Settings.file_name());

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    p1.set_bool(EngineSettingsKey::FETCH_PRUNE, false);
    assert_eq!(p1.bool(EngineSettingsKey::FETCH_PRUNE), Some(false));

    // 将 `settings.json` 替换为 FIFO，确保线程 1 检测到指纹变更并阻塞在打开/读取 FIFO 上。
    fs::remove_file(&settings_path).expect("remove initial settings file");
    create_fifo(&settings_path);

    let p1_reader = Arc::clone(&p1);
    let reader_thread = thread::spawn(move || p1_reader.bool(EngineSettingsKey::FETCH_PRUNE));

    // 内核保证写端 `open(O_WRONLY)` 返回时，读端线程 1 已完成读前指纹采集并打开了 FIFO 读端。
    let mut fifo_writer = OpenOptions::new()
        .write(true)
        .open(&settings_path)
        .expect("open fifo for write");

    let old_bytes = settings_bucket_bytes(false);
    fifo_writer
        .write_all(&old_bytes)
        .expect("write old settings bytes into fifo");
    fifo_writer.flush().expect("flush fifo writer");

    // 趁读端尚未收到 EOF、尚未调用读后 `read_file_stamp`，在文件系统路径上执行外部变更。
    match mutation {
        MidReadMutation::AtomicReplaceWithTrue => {
            let replacement = dir.path().join(".replacement-settings.tmp");
            fs::write(&replacement, settings_bucket_bytes(true)).expect("write replacement file");
            fs::rename(&replacement, &settings_path).expect("atomic rename over settings.json");
        }

        MidReadMutation::DeleteFile => {
            fs::remove_file(&settings_path).expect("delete settings.json during read");
        }

        MidReadMutation::DeleteAndRecreateWithTrue => {
            fs::remove_file(&settings_path).expect("delete settings.json during read");
            let replacement = dir.path().join(".recreated-settings.tmp");
            fs::write(&replacement, settings_bucket_bytes(true)).expect("write recreated file");
            fs::rename(&replacement, &settings_path).expect("place recreated settings.json");
        }
    }

    // 关闭 FIFO 写端，放行读端线程 1 读到 EOF 并执行读后指纹采集与缓存发布。
    drop(fifo_writer);

    let _first_read = reader_thread.join().expect("join reader thread");

    // 外部变更已彻底完成：核对全新实例 `p2` 与既有实例 `p1` 的下一次读取结果完全一致。
    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(p2.bool(EngineSettingsKey::FETCH_PRUNE), expected_after);
    assert_eq!(
        p1.bool(EngineSettingsKey::FETCH_PRUNE),
        expected_after,
        "subsequent read on p1 must match fresh instance p2 after mid-read filesystem mutation"
    );
}

#[cfg(unix)]
#[test]
fn atomic_replace_during_bucket_read_does_not_bind_stale_content_to_new_stamp() {
    run_mid_read_stamp_race_case(MidReadMutation::AtomicReplaceWithTrue, Some(true));
}

#[cfg(unix)]
#[test]
fn file_deleted_during_bucket_read_does_not_serve_stale_value() {
    run_mid_read_stamp_race_case(MidReadMutation::DeleteFile, None);
}

#[cfg(unix)]
#[test]
fn file_deleted_and_recreated_during_bucket_read_does_not_serve_stale_value() {
    run_mid_read_stamp_race_case(MidReadMutation::DeleteAndRecreateWithTrue, Some(true));
}

/// 核对向损坏的 `bookmarks.json` 执行新增时，原文件未改、内存无虚假项、无事件广播且重启一致。
fn assert_corrupted_bookmarks_rejected(corrupted_json: serde_json::Value, case_label: &str) {
    let dir = TempDir::new("spooky-corrupt-bm");
    let cache = TempDir::new("spooky-corrupt-bm-cache");
    let bm_path = dir.path().join(StorageBucket::Bookmarks.file_name());

    let doc = serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "repositoryBookmarks": {
                "type": "jsonData",
                "value": corrupted_json
            }
        }
    });
    let original_bytes = serde_json::to_vec_pretty(&doc).expect("serialize corrupted bookmarks");
    fs::write(&bm_path, &original_bytes).expect("write corrupted bookmarks file");

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let event_bus = Arc::new(EngineEventBus::new());
    let received_events = Arc::new(Mutex::new(Vec::<CoreEngineEvent>::new()));
    let received_clone = Arc::clone(&received_events);
    let sub_id = event_bus.subscribe(Arc::new(move |event| {
        received_clone
            .lock()
            .expect("events lock poisoned")
            .push(event);
    }));

    let bookmarks = BookmarkEngine::new(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        Some(Arc::clone(&event_bus)),
    );

    let folder_err = bookmarks
        .add_folder("ShouldNotSucceed", None, None)
        .expect_err("corrupted bookmarks must reject add_folder");
    assert_eq!(folder_err, BookmarkMutationError::CorruptedData);

    let repo_err = bookmarks
        .add(
            EngineRepositoryLocation::local("/tmp/should-not-succeed"),
            None,
            None,
        )
        .expect_err("corrupted bookmarks must reject add");
    assert_eq!(repo_err, BookmarkMutationError::CorruptedData);

    event_bus.unsubscribe(sub_id);

    // 1. 磁盘原文件字节完全未被改动。
    assert_eq!(
        fs::read(&bm_path).expect("read bookmarks file"),
        original_bytes,
        "{case_label}: corrupted disk file must remain byte-for-byte unchanged"
    );

    // 2. 内存中绝不出现未持久化的虚假书签项。
    assert!(
        bookmarks.items().is_empty(),
        "{case_label}: in-memory bookmarks must not contain unpersisted bogus items"
    );

    // 3. 绝不广播 `BookmarksUpdated` 事件。
    let events = received_events.lock().expect("events lock poisoned");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, CoreEngineEvent::BookmarksUpdated { .. })),
        "{case_label}: must not emit BookmarksUpdated when payload is corrupted"
    );

    // 4. 重启后状态与当前内存状态一致。
    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    assert_eq!(reopened_bm.items(), bookmarks.items());
}

#[test]
fn corrupted_bookmarks_payload_preserves_disk_and_rejects_false_success() {
    // 1. 混合有效与损坏记录。
    assert_corrupted_bookmarks_rejected(
        serde_json::json!([
            {"id": "ok", "name": "OK", "children": []},
            {}
        ]),
        "mixed valid and corrupted bookmark entries",
    );

    // 2. 缺失必填字段的空对象数组。
    assert_corrupted_bookmarks_rejected(serde_json::json!([{}]), "empty object array");
}

#[test]
fn corrupted_user_profiles_payload_preserves_disk_and_does_not_report_duplicate_title() {
    let dir = TempDir::new("spooky-corrupt-profiles");
    let cache = TempDir::new("spooky-corrupt-profiles-cache");
    let profiles_path = dir.path().join(StorageBucket::UserProfiles.file_name());

    let doc = serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "userProfiles": {
                "type": "jsonData",
                "value": [{}]
            }
        }
    });
    let original_bytes = serde_json::to_vec_pretty(&doc).expect("serialize corrupted profiles");
    fs::write(&profiles_path, &original_bytes).expect("write corrupted profiles file");

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles =
        UserProfilesEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

    let result = profiles.save(UserProfile::new(
        "UniqueTitle",
        "Alice",
        "alice@example.com",
        None,
    ));

    // 原文件字节必须完全不变。
    assert_eq!(
        fs::read(&profiles_path).expect("read profiles file"),
        original_bytes
    );
    assert!(profiles.profiles().is_empty());

    // 损坏文件必须明确报告 `CorruptedData`，绝不能误报为标题重复。
    let err = result.expect_err("saving against corrupted user-profiles.json must fail");
    assert_eq!(
        err,
        UserProfileError::CorruptedData,
        "corrupted user-profiles.json must report CorruptedData"
    );
}

/// 进程内同步门闩：支持无延时拦截读取线程直至协调线程放行。
struct SyncGate {
    /// 门闩状态：`(是否已抵达断点, 是否已放行)`。
    state: Mutex<(bool, bool)>,

    /// 唤醒协调方与被拦截方的条件变量。
    cv: Condvar,
}

impl SyncGate {
    /// 创建未触发的同步门闩。
    fn new() -> Self {
        Self {
            state: Mutex::new((false, false)),
            cv: Condvar::new(),
        }
    }

    /// 被拦截方调用：通知协调方已抵达断点并阻塞等待放行。
    fn arrive_and_wait(&self) {
        let mut guard = self.state.lock().expect("sync gate lock poisoned");
        guard.0 = true;
        self.cv.notify_all();

        while !guard.1 {
            guard = self.cv.wait(guard).expect("sync gate wait failed");
        }
    }

    /// 协调方调用：阻塞等待被拦截方抵达断点。
    fn wait_entered(&self) {
        let mut guard = self.state.lock().expect("sync gate lock poisoned");

        while !guard.0 {
            guard = self.cv.wait(guard).expect("sync gate wait entered failed");
        }
    }

    /// 协调方调用：放行被拦截方继续执行。
    fn release(&self) {
        let mut guard = self.state.lock().expect("sync gate lock poisoned");
        guard.1 = true;
        self.cv.notify_all();
    }
}

#[test]
fn pending_clear_without_concurrency_flushes_cleanly_and_explicit_retry_clears_conflict() {
    // 1. 无并发竞争时，`reset_settings` 锁恢复后未授权的 `flush_pending_writes()` 绝不提前删除设置，
    //    经显式 `retry_pending_clears(true)` 授权重试才完成清理并保留 5 个用户数据分桶。
    {
        let dir = TempDir::new("spooky-pending-reset-clean");
        let cache = TempDir::new("spooky-pending-reset-clean-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        p.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
        p.set_string("workingCopyExpandedWorktrees", "dummy".to_owned());

        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        bm.add_folder("KeepFolder", None, None)
            .expect("seed bookmark");
        let profiles = UserProfilesEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        profiles
            .save(UserProfile::new("KeepProf", "Alice", "a@example.com", None))
            .expect("seed profile");
        let buttons =
            CustomToolbarButtonEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        buttons
            .save(CustomToolbarButton::default_new("KeepBtn", "true"))
            .expect("seed button");
        let secrets = Arc::new(InMemorySecretStore::new());
        let accounts = HostingAccountsEngine::new(
            Arc::clone(&p) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::new(HostingRuntime::new().expect("rt")),
            None,
            None,
        );
        accounts
            .save_token(
                &HostingUser {
                    username: "keepuser".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_keep_user",
            )
            .expect("seed account");
        ServerLocalLocation::store(
            &ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/KeepSrv".to_owned(),
            },
            &EngineRepositoryLocation::remote("srv", "/repo"),
            p.as_ref(),
        );

        block_with_dir(&lock_path);
        assert!(!p.reset_settings());
        assert!(p.has_pending_writes());
        assert!(p.has_pending_clear_decision());
        unblock_dir(&lock_path);

        // 用户未显式授权重试前，后台冲刷不得越权执行挂起重置。
        assert!(!p.flush_pending_writes());
        assert!(p.bucket_path(StorageBucket::Settings).exists());
        assert!(p.has_pending_clear_decision());

        assert_eq!(p.retry_pending_clears(true), ClearRetryOutcome::Succeeded);
        assert!(!p.has_pending_writes());
        assert!(!p.has_pending_clear_decision());

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(reopened.bool(EngineSettingsKey::FETCH_PRUNE), None);
        assert_eq!(
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None)
                .items()
                .len(),
            1
        );
        assert_eq!(
            UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None)
                .profiles()
                .len(),
            1
        );
        assert_eq!(
            CustomToolbarButtonEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None)
                .buttons()
                .len(),
            1
        );
        assert_eq!(
            HostingAccountsEngine::new(
                Arc::clone(&reopened) as Arc<dyn PersistencePort>,
                secrets,
                Arc::new(HostingRuntime::new().expect("rt")),
                None,
                None,
            )
            .items()
            .len(),
            1
        );
        assert_eq!(
            ServerLocalLocation::stored(
                &EngineRepositoryLocation::remote("srv", "/repo"),
                reopened.as_ref()
            ),
            ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/KeepSrv".to_owned(),
            }
        );
    }

    // 2. 部分分桶删除中途受阻后，基准保护不删他例并发新写，再次显式调用 `clear_all()` 覆盖旧冲突并完成清理。
    {
        let dir = TempDir::new("spooky-partial-clear-retry");
        let cache = TempDir::new("spooky-partial-clear-retry-cache");
        seed_initial_workspace(dir.path(), cache.path());

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let repo_state_path = dir.path().join(StorageBucket::RepositoryState.file_name());

        // 用同名目录阻塞 `repository-state.json` 的删除，制造部分分桶清理失败。
        block_with_dir(&repo_state_path);
        assert!(!p_a.clear_all());
        assert!(p_a.has_pending_writes());
        unblock_dir(&repo_state_path);

        // 另一实例 B 随后在 `repository-state.json` 写入新数据。
        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        p_b.set_string("workingCopyExpandedWorktrees", "from-b".to_owned());

        // 旧清理冲刷必须判定冲突返回 `false` 并保留 B 的新数据。
        assert!(!p_a.flush_pending_writes());
        assert!(p_a.has_pending_writes());

        let check_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            check_b.string("workingCopyExpandedWorktrees").as_deref(),
            Some("from-b")
        );

        // 用户再次显式调用 `clear_all()` 后，覆盖旧冲突并彻底清空。
        assert!(p_a.clear_all());
        assert!(!p_a.has_pending_writes());

        let after_retry =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(after_retry.string("workingCopyExpandedWorktrees"), None);
    }
}

#[test]
fn concurrent_bookmark_moves_and_conflicts_preserve_invariants_and_report_conflicts() {
    // 1. 独立移动无损合并。
    {
        let dir = TempDir::new("spooky-bm-indep-move");
        let cache = TempDir::new("spooky-bm-indep-move-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
        let folder_x = bm1.add_folder("X", None, None).expect("add X").id;
        let folder_y = bm1.add_folder("Y", None, None).expect("add Y").id;
        let repo_1 = bm1
            .add(EngineRepositoryLocation::local("/tmp/move-1"), None, None)
            .expect("add repo 1")
            .id;
        let repo_2 = bm1
            .add(EngineRepositoryLocation::local("/tmp/move-2"), None, None)
            .expect("add repo 2")
            .id;

        block_with_dir(&lock_path);
        bm1.move_bookmarks(std::slice::from_ref(&repo_1), Some(&folder_x), None)
            .expect("queue move repo_1 -> X");
        unblock_dir(&lock_path);

        let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
        bm2.move_bookmarks(std::slice::from_ref(&repo_2), Some(&folder_y), None)
            .expect("commit move repo_2 -> Y");

        assert!(p1.flush_pending_writes());

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm = BookmarkEngine::new(reopened, None);
        assert_eq!(reopened_bm.parent_of(&repo_1), Some(folder_x));
        assert_eq!(reopened_bm.parent_of(&repo_2), Some(folder_y));
    }

    // 2. 循环移动（A -> B 与 B -> A 并发）必须报冲突并保持树无环。
    {
        let dir = TempDir::new("spooky-bm-cycle-move");
        let cache = TempDir::new("spooky-bm-cycle-move-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
        let folder_a = bm1.add_folder("A", None, None).expect("add A").id;
        let folder_b = bm1.add_folder("B", None, None).expect("add B").id;

        block_with_dir(&lock_path);
        bm1.move_bookmarks(std::slice::from_ref(&folder_a), Some(&folder_b), None)
            .expect("queue A under B");
        unblock_dir(&lock_path);

        let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
        bm2.move_bookmarks(std::slice::from_ref(&folder_b), Some(&folder_a), None)
            .expect("commit B under A");

        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_conflict(BookmarkEngine::KEY));

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm = BookmarkEngine::new(reopened, None);
        assert_eq!(reopened_bm.parent_of(&folder_b), Some(folder_a));
    }

    // 3. 移入并发删除的目标文件夹必须报冲突且不复活已删文件夹。
    {
        let dir = TempDir::new("spooky-bm-move-deleted-target");
        let cache = TempDir::new("spooky-bm-move-deleted-target-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
        let folder_target = bm1.add_folder("Target", None, None).expect("add Target").id;
        let repo_id = bm1
            .add(EngineRepositoryLocation::local("/tmp/mv-del"), None, None)
            .expect("add repo")
            .id;

        block_with_dir(&lock_path);
        bm1.move_bookmarks(std::slice::from_ref(&repo_id), Some(&folder_target), None)
            .expect("queue move into Target");
        unblock_dir(&lock_path);

        let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
        bm2.delete(std::slice::from_ref(&folder_target))
            .expect("delete Target");

        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_conflict(BookmarkEngine::KEY));

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm = BookmarkEngine::new(reopened, None);
        assert_eq!(reopened_bm.items().len(), 1);
        assert_eq!(reopened_bm.items()[0].id, repo_id);
    }

    // 4. 并发拼接后超过 `MAX_FOLDER_DEPTH` 的移动必须报冲突。
    {
        let dir = TempDir::new("spooky-bm-move-max-depth");
        let cache = TempDir::new("spooky-bm-move-max-depth-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);

        // 构造两条各 101 层深的文件夹链（单链均合法，拼接后总深 202 > MAX_FOLDER_DEPTH = 200）。
        let chain_len = (BookmarkEngine::MAX_FOLDER_DEPTH / 2) + 1;
        let mut parent_a: Option<String> = None;

        for idx in 0..chain_len {
            let id = bm1
                .add_folder(&format!("A-{idx}"), parent_a.as_deref(), None)
                .expect("add chain A")
                .id;
            parent_a = Some(id);
        }

        let leaf_a = parent_a.expect("leaf A");
        let root_b = bm1.add_folder("B-0", None, None).expect("add B root").id;
        let mut parent_b = root_b.clone();

        for idx in 1..chain_len {
            parent_b = bm1
                .add_folder(&format!("B-{idx}"), Some(&parent_b), None)
                .expect("add chain B")
                .id;
        }

        // 先构造短链 C（单层），阻塞锁期间将 C 移至 `leaf_a`（本地深度 102 合法），同时另一实例把 `root_b` 挂到 C 下（深度 102 合法）；
        // 两者重放叠加后 `A-0..A-100 -> C -> B-0..B-100` 总深度达到 203 > 200，必须触发冲突拦截。
        let folder_c = bm1.add_folder("C", None, None).expect("add C").id;

        block_with_dir(&lock_path);
        bm1.move_bookmarks(std::slice::from_ref(&folder_c), Some(&leaf_a), None)
            .expect("queue move C under leaf_a");
        unblock_dir(&lock_path);

        let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
        bm2.move_bookmarks(std::slice::from_ref(&root_b), Some(&folder_c), None)
            .expect("commit move root_b under C");

        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_conflict(BookmarkEngine::KEY));
    }
}

#[test]
fn bookmark_rename_delete_conflicts_and_repeated_flush_idempotency() {
    // 1. 同一书签离线重命名 vs 在线删除：绝不复活已删项，重复 `flush_pending_writes()` 稳定返回 `false`。
    {
        let dir = TempDir::new("spooky-bm-rename-vs-delete");
        let cache = TempDir::new("spooky-bm-rename-vs-delete-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
        let target_id = bm1.add_folder("Orig", None, None).expect("add Orig").id;

        block_with_dir(&lock_path);
        bm1.rename(&target_id, "RenamedOffline")
            .expect("queue offline rename");
        unblock_dir(&lock_path);

        let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
        bm2.delete(std::slice::from_ref(&target_id))
            .expect("delete online");

        // 连续多次冲刷均不得静默丢弃冲突。
        assert!(!p1.flush_pending_writes());
        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_writes());
        assert!(p1.has_pending_conflict(BookmarkEngine::KEY));

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm = BookmarkEngine::new(reopened, None);
        assert!(reopened_bm.items().is_empty());

        // 显式放弃挂起冲突并重载后恢复正常状态。
        p1.clear_pending_for_key(BookmarkEngine::KEY);
        bm1.reload();
        assert!(!p1.has_pending_writes());
        assert!(bm1.items().is_empty());
    }

    // 2. 离线删除文件夹 vs 在线向该文件夹新增子项：不得抹除并发新增的子项。
    {
        let dir = TempDir::new("spooky-bm-delete-vs-child");
        let cache = TempDir::new("spooky-bm-delete-vs-child-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
        let folder_id = bm1.add_folder("Shared", None, None).expect("add Shared").id;

        block_with_dir(&lock_path);
        bm1.delete(std::slice::from_ref(&folder_id))
            .expect("queue offline delete");
        unblock_dir(&lock_path);

        let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
        let child_repo = EngineRepositoryLocation::local("/tmp/child-in-shared");
        bm2.add(child_repo.clone(), Some(&folder_id), None)
            .expect("online add child");

        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_conflict(BookmarkEngine::KEY));

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm = BookmarkEngine::new(reopened, None);
        assert!(reopened_bm.bookmark_for_location(&child_repo).is_some());
    }

    // 3. 持续写盘失败（只读目录）下多次重复 `flush_pending_writes()`，恢复可写后精确落盘一次、绝不重复插入。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("spooky-bm-repeated-flush");
        let cache = TempDir::new("spooky-bm-repeated-flush-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
        bm1.add_folder("Base", None, None).expect("add Base");

        block_with_dir(&lock_path);
        let queued = bm1
            .add(
                EngineRepositoryLocation::local("/tmp/retry-once"),
                None,
                None,
            )
            .expect("queue retry-once");
        assert_eq!(queued.disposition, PersistenceDisposition::QueuedPending);
        unblock_dir(&lock_path);

        // 将目录设为只读，使 `.storage.lock` 可获取但原子写盘失败，连续重试 3 次。
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
            .expect("mark support dir readonly");
        assert!(!p1.flush_pending_writes());
        assert!(!p1.flush_pending_writes());
        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_writes());

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
            .expect("restore support dir writable");
        assert!(p1.flush_pending_writes());
        assert!(!p1.has_pending_writes());

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm = BookmarkEngine::new(reopened, None);
        assert_eq!(reopened_bm.items().len(), 2);
        assert_eq!(
            reopened_bm
                .items()
                .iter()
                .filter(|item| item.id == queued.id)
                .count(),
            1
        );
    }
}

#[test]
fn profiles_toolbar_and_associations_preserve_same_item_conflicts() {
    // 1. UserProfilesEngine：同档案并发编辑/删除冲突 + 离线新增与在线同标题冲突。
    {
        let dir = TempDir::new("spooky-profiles-conflict");
        let cache = TempDir::new("spooky-profiles-conflict-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let prof1 = UserProfilesEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
        let seed = prof1
            .save(UserProfile::new("Work", "Alice", "alice@example.com", None))
            .expect("seed work")
            .profile;

        // 1a. 离线修改已被在线删除的档案：报冲突且不复活。
        block_with_dir(&lock_path);
        let mut edited = seed.clone();
        edited.name = "Alice Offline".to_owned();
        prof1.save(edited).expect("queue edit");
        unblock_dir(&lock_path);

        let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let prof2 = UserProfilesEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
        prof2.delete(&seed.id).expect("online delete");

        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_conflict(UserProfilesEngine::KEY));

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert!(
            UserProfilesEngine::new(reopened, None)
                .profiles()
                .is_empty()
        );

        // 1b. 清理旧冲突后验证离线新增与在线同标题冲突同样被保留。
        p1.clear_pending_for_key(UserProfilesEngine::KEY);
        prof1.reload();

        block_with_dir(&lock_path);
        prof1
            .save(UserProfile::new(
                "SameTitle",
                "Bob",
                "bob@example.com",
                None,
            ))
            .expect("queue SameTitle");
        unblock_dir(&lock_path);

        prof2
            .save(UserProfile::new(
                "SameTitle",
                "Carol",
                "carol@example.com",
                None,
            ))
            .expect("online SameTitle");

        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_conflict(UserProfilesEngine::KEY));
    }

    // 2. CustomToolbarButtonEngine：同按钮并发编辑 vs 删除报冲突且不复活。
    {
        let dir = TempDir::new("spooky-toolbar-conflict");
        let cache = TempDir::new("spooky-toolbar-conflict-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let tb1 = CustomToolbarButtonEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
        let mut btn = CustomToolbarButton::default_new("Build", "cargo build");
        tb1.save(btn.clone()).expect("seed btn");

        block_with_dir(&lock_path);
        btn.name = "Build Offline".to_owned();
        tb1.save(btn.clone()).expect("queue btn edit");
        unblock_dir(&lock_path);

        let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let tb2 = CustomToolbarButtonEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
        tb2.remove(&btn.id).expect("online remove btn");

        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_conflict(CustomToolbarButtonEngine::KEY));

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert!(
            CustomToolbarButtonEngine::new(reopened, None)
                .buttons()
                .is_empty()
        );
    }

    // 3. PullRequestAssociations：同 `remote_url` 并发编辑冲突保留，不覆盖在线写入。
    {
        let dir = TempDir::new("spooky-assoc-conflict");
        let cache = TempDir::new("spooky-assoc-conflict-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let url = "https://github.com/org/conflict.git";

        let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        PullRequestAssociations::set(
            Some(PullRequestAssociation::new("ACC-BASE", None)),
            url,
            p1.as_ref(),
        )
        .expect("seed base assoc");

        block_with_dir(&lock_path);
        PullRequestAssociations::set(
            Some(PullRequestAssociation::new("ACC-OFFLINE", None)),
            url,
            p1.as_ref(),
        )
        .expect("queue offline assoc");
        unblock_dir(&lock_path);

        let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        PullRequestAssociations::set(
            Some(PullRequestAssociation::new("ACC-ONLINE", None)),
            url,
            p2.as_ref(),
        )
        .expect("commit online assoc");

        assert!(!p1.flush_pending_writes());
        assert!(p1.has_pending_conflict(PullRequestAssociations::KEY));

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let loaded = PullRequestAssociations::load(reopened.as_ref());
        assert_eq!(
            loaded.get(url).map(|item| item.account.as_str()),
            Some("ACC-ONLINE")
        );
    }
}

#[test]
fn interleaved_concurrent_readers_never_regress_cache_to_older_snapshot() {
    let dir = TempDir::new("spooky-interleaved-readers");
    let cache = TempDir::new("spooky-interleaved-readers-cache");
    let settings_path = dir.path().join(StorageBucket::Settings.file_name());

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    p1.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 100);
    assert_eq!(p1.integer(EngineSettingsKey::HISTORY_PAGE_SIZE), Some(100));

    // 外部先将磁盘替换为 V1（200），令后续读取触发刷新。
    let write_version = |page_size: i64| {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": STORAGE_SCHEMA_VERSION,
            "values": {
                "historyPageSize": {
                    "type": "integer",
                    "value": page_size
                }
            }
        }))
        .expect("serialize settings version");
        let tmp = dir.path().join(format!(".settings-v-{page_size}.tmp"));
        fs::write(&tmp, bytes).expect("write tmp version");
        fs::rename(&tmp, &settings_path).expect("atomic replace settings");
    };
    write_version(200);

    // 武装一次读后发布前屏障：仅拦截慢读者 R1（读完 V1 后、持锁发布缓存前）。
    let slow_reader_gate = Arc::new(SyncGate::new());
    let slow_gate_for_hook = Arc::clone(&slow_reader_gate);
    let intercepted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let intercepted_for_hook = Arc::clone(&intercepted);

    p1.set_after_refresh_read_hook(Some(Arc::new(move |bucket| {
        if bucket == StorageBucket::Settings
            && !intercepted_for_hook.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            slow_gate_for_hook.arrive_and_wait();
        }
    })));

    let p1_slow = Arc::clone(&p1);
    let slow_thread = thread::spawn(move || p1_slow.integer(EngineSettingsKey::HISTORY_PAGE_SIZE));

    // 等慢读者 R1 读完 V1 并停在发布前，然后原子替换磁盘为 V2（300）并由快读者 R2 完成读取与发布。
    slow_reader_gate.wait_entered();
    write_version(300);

    let fast_value = p1.integer(EngineSettingsKey::HISTORY_PAGE_SIZE);
    assert_eq!(fast_value, Some(300), "fast reader R2 must observe V2");

    // 放行慢读者 R1：其迟到发布必须因 epoch / stamp 变化被丢弃，绝不能把缓存倒退回 V1。
    slow_reader_gate.release();
    let _slow_return = slow_thread.join().expect("join slow reader R1");

    p1.set_after_refresh_read_hook(None);

    assert_eq!(
        p1.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(300),
        "cache must stay on V2 and never regress to V1 after slow reader resumes"
    );
}

#[test]
fn corrupted_collection_engines_reject_writes_and_recover_immediately_after_disk_repair() {
    let dir = TempDir::new("spooky-corrupt-repair-all");
    let cache = TempDir::new("spooky-corrupt-repair-all-cache");
    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let event_bus = Arc::new(EngineEventBus::new());
    let received_events = Arc::new(Mutex::new(Vec::<CoreEngineEvent>::new()));
    let received_clone = Arc::clone(&received_events);
    let sub_id = event_bus.subscribe(Arc::new(move |event| {
        received_clone
            .lock()
            .expect("events lock poisoned")
            .push(event);
    }));

    // 预置 4 个损坏分桶（Bookmarks、UserProfiles、ToolbarButtons、HostingAccounts 含 PR 关联）。
    let corrupt_bucket = |bucket: StorageBucket, key: &str, bad_val: serde_json::Value| {
        let doc = serde_json::json!({
            "schemaVersion": STORAGE_SCHEMA_VERSION,
            "values": {
                key: {
                    "type": "jsonData",
                    "value": bad_val
                }
            }
        });
        fs::write(
            p.bucket_path(bucket),
            serde_json::to_vec_pretty(&doc).expect("serialize bad bucket"),
        )
        .expect("write bad bucket");
    };

    corrupt_bucket(
        StorageBucket::Bookmarks,
        BookmarkEngine::KEY,
        serde_json::json!([{}]),
    );
    corrupt_bucket(
        StorageBucket::UserProfiles,
        UserProfilesEngine::KEY,
        serde_json::json!([{}]),
    );
    corrupt_bucket(
        StorageBucket::ToolbarButtons,
        CustomToolbarButtonEngine::KEY,
        serde_json::json!([{}]),
    );
    corrupt_bucket(
        StorageBucket::HostingAccounts,
        PullRequestAssociations::KEY,
        serde_json::json!({"https://github.com/org/r.git": {"account": 123}}),
    );

    let bookmarks = BookmarkEngine::new(
        Arc::clone(&p) as Arc<dyn PersistencePort>,
        Some(Arc::clone(&event_bus)),
    );
    let profiles = UserProfilesEngine::new(
        Arc::clone(&p) as Arc<dyn PersistencePort>,
        Some(Arc::clone(&event_bus)),
    );
    let buttons = CustomToolbarButtonEngine::new(
        Arc::clone(&p) as Arc<dyn PersistencePort>,
        Some(Arc::clone(&event_bus)),
    );
    let accounts = Arc::new(HostingAccountsEngine::new(
        Arc::clone(&p) as Arc<dyn PersistencePort>,
        Arc::new(InMemorySecretStore::new()),
        Arc::new(HostingRuntime::new().expect("rt")),
        None,
        None,
    ));
    let credentials = AccountGitCredentialsEngine::new(
        Arc::clone(&accounts),
        Arc::clone(&p) as Arc<dyn PersistencePort>,
        Some(Arc::clone(&event_bus)),
    );

    // 1. 损坏态下全部拒绝写入并返回明确 `CorruptedData`，内存零假数据且零事件广播。
    assert_eq!(
        bookmarks.add_folder("Blocked", None, None),
        Err(BookmarkMutationError::CorruptedData)
    );
    assert_eq!(
        profiles.save(UserProfile::new("Blocked", "A", "a@example.com", None)),
        Err(UserProfileError::CorruptedData)
    );
    assert_eq!(
        buttons.save(CustomToolbarButton::default_new("Blocked", "true")),
        Err(StorageCollectionError::CorruptedData)
    );
    assert_eq!(
        credentials.set_association(
            Some(PullRequestAssociation::new("ACC-1", None)),
            "https://github.com/org/ok.git",
        ),
        Err(PullRequestAssociationError::CorruptedData)
    );

    assert!(bookmarks.items().is_empty());
    assert!(profiles.profiles().is_empty());
    assert!(buttons.buttons().is_empty());
    assert!(
        received_events
            .lock()
            .expect("events lock poisoned")
            .is_empty(),
        "corrupted writes must not emit any engine events"
    );

    // 2. 外部修复全部 4 个损坏分桶为合法空集合后，同一批引擎实例重试立即成功并落盘。
    corrupt_bucket(
        StorageBucket::Bookmarks,
        BookmarkEngine::KEY,
        serde_json::json!([]),
    );
    corrupt_bucket(
        StorageBucket::UserProfiles,
        UserProfilesEngine::KEY,
        serde_json::json!([]),
    );
    corrupt_bucket(
        StorageBucket::ToolbarButtons,
        CustomToolbarButtonEngine::KEY,
        serde_json::json!([]),
    );
    corrupt_bucket(
        StorageBucket::HostingAccounts,
        PullRequestAssociations::KEY,
        serde_json::json!({}),
    );

    let ok_folder = bookmarks
        .add_folder("Recovered", None, None)
        .expect("bookmark add succeeds after repair");
    assert_eq!(ok_folder.disposition, PersistenceDisposition::Persisted);

    let ok_prof = profiles
        .save(UserProfile::new("Recovered", "A", "a@example.com", None))
        .expect("profile save succeeds after repair");
    assert_eq!(ok_prof.disposition, PersistenceDisposition::Persisted);

    let ok_btn = buttons
        .save(CustomToolbarButton::default_new("Recovered", "true"))
        .expect("button save succeeds after repair");
    assert_eq!(ok_btn, PersistenceDisposition::Persisted);

    let ok_assoc = credentials
        .set_association(
            Some(PullRequestAssociation::new("ACC-1", None)),
            "https://github.com/org/ok.git",
        )
        .expect("association set succeeds after repair");
    assert_eq!(ok_assoc, PersistenceDisposition::Persisted);

    event_bus.unsubscribe(sub_id);

    // 重启新实例验证全部修复后写入均真实落盘。
    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None)
            .items()
            .len(),
        1
    );
    assert_eq!(
        UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None)
            .profiles()
            .len(),
        1
    );
    assert_eq!(
        CustomToolbarButtonEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None)
            .buttons()
            .len(),
        1
    );
    assert_eq!(
        PullRequestAssociations::load(reopened.as_ref())
            .get("https://github.com/org/ok.git")
            .map(|a| a.account.as_str()),
        Some("ACC-1")
    );
}

#[test]
fn cancel_pending_clears_reloads_disk_and_prevents_deferred_wipe() {
    let dir = TempDir::new("spooky-cancel-pending-clears");
    let cache = TempDir::new("spooky-cancel-pending-clears-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    p.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
    p.set_bool(EngineSettingsKey::FETCH_PRUNE, true);

    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let keep_folder = bm.add_folder("Keep", None, None).expect("seed bookmark").id;

    // 锁阻塞导致 `clear_all()` 失败并登记挂起清理。
    block_with_dir(&lock_path);
    assert!(!p.clear_all());
    assert!(p.has_pending_writes());
    unblock_dir(&lock_path);

    // 显式取消挂起清理后，受影响分桶立即从磁盘重加载，且不再留存挂起清理状态。
    p.cancel_pending_clears();
    assert!(!p.has_pending_writes());
    assert_eq!(p.integer(EngineSettingsKey::HISTORY_PAGE_SIZE), Some(500));
    assert_eq!(p.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));

    bm.reload();
    assert_eq!(
        bm.bookmark(&keep_folder).map(|b| b.name),
        Some("Keep".to_owned())
    );

    // 后续常规设置写入不得延迟触发已被取消的 `clear_all()`。
    p.set_bool(EngineSettingsKey::AUTO_RELOAD_REPOSITORY, false);

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(500)
    );
    assert_eq!(reopened.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
    assert_eq!(
        reopened.bool(EngineSettingsKey::AUTO_RELOAD_REPOSITORY),
        Some(false)
    );
    assert_eq!(
        BookmarkEngine::new(reopened, None)
            .bookmark(&keep_folder)
            .map(|b| b.name),
        Some("Keep".to_owned())
    );
}

#[test]
fn conflicted_hosting_association_does_not_freeze_cross_instance_hosting_accounts_reads() {
    let dir = TempDir::new("spooky-key-granular-hosting");
    let cache = TempDir::new("spooky-key-granular-hosting-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
    let remote_url = "https://github.com/org/shared.git";

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let secrets = Arc::new(InMemorySecretStore::new());
    let accounts1 = HostingAccountsEngine::new(
        Arc::clone(&p1) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::new(HostingRuntime::new().expect("rt")),
        None,
        None,
    );

    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-INIT", None)),
        remote_url,
        p1.as_ref(),
    )
    .expect("seed initial association");

    // 锁阻塞期间实例 1 离线修改 `hostingAssociations` 中同一远端地址。
    block_with_dir(&lock_path);
    let queued = PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-FROM-1", None)),
        remote_url,
        p1.as_ref(),
    )
    .expect("queue offline association");
    assert_eq!(queued, PersistenceDisposition::QueuedPending);
    unblock_dir(&lock_path);

    // 实例 2 并发修改同一远端地址并触发实例 1 冲刷冲突。
    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let accounts2 = HostingAccountsEngine::new(
        Arc::clone(&p2) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::new(HostingRuntime::new().expect("rt")),
        None,
        None,
    );

    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-FROM-2", None)),
        remote_url,
        p2.as_ref(),
    )
    .expect("concurrent association write from instance 2");

    assert!(!p1.flush_pending_writes());
    assert!(p1.has_pending_writes());
    assert!(p1.has_pending_conflict(PullRequestAssociations::KEY));

    // 同处 `HostingAccounts` 分桶的 `hostingAccounts` 被实例 2 新增、轮换并移除，实例 1 必须立即读到全部变化。
    let added = accounts2
        .save_token(
            &HostingUser {
                username: "octocat".to_owned(),
                name: Some("Octo Cat".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_initial",
        )
        .expect("instance 2 saves account");

    assert_eq!(
        accounts1
            .items()
            .into_iter()
            .map(|item| item.username)
            .collect::<Vec<_>>(),
        vec!["octocat".to_owned()],
        "conflicted hostingAssociations must not freeze hostingAccounts reads"
    );

    // 实例 2 更新账号显示名，实例 1 同样立即读到。
    accounts2
        .save_token(
            &HostingUser {
                username: "octocat".to_owned(),
                name: Some("Octo Updated".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_rotated",
        )
        .expect("instance 2 rotates account");

    assert_eq!(
        accounts1
            .account(&added.id)
            .and_then(|item| item.name)
            .as_deref(),
        Some("Octo Updated")
    );

    // 实例 2 删除该账号，实例 1 同样立即同步为空列表。
    assert_eq!(accounts2.remove(&added.id), Ok(true));
    assert!(accounts1.items().is_empty());
}

#[test]
fn structured_replay_conflict_returns_explicit_conflict_error_and_syncs_engines() {
    let dir = TempDir::new("spooky-structured-conflict-err");
    let cache = TempDir::new("spooky-structured-conflict-err-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let event_bus = Arc::new(EngineEventBus::new());
    let received_events = Arc::new(Mutex::new(Vec::<CoreEngineEvent>::new()));
    let received_clone = Arc::clone(&received_events);
    let sub_id = event_bus.subscribe(Arc::new(move |event| {
        received_clone
            .lock()
            .expect("events lock poisoned")
            .push(event);
    }));

    // 1. BookmarkEngine：离线往文件夹 A 添加子书签，实例 2 删除文件夹 A 后，实例 1 再次变更返回 `Conflict` 并同步为空。
    let bm1 = BookmarkEngine::new(
        Arc::clone(&p1) as Arc<dyn PersistencePort>,
        Some(Arc::clone(&event_bus)),
    );
    let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    let folder_a = bm1.add_folder("FolderA", None, None).expect("seed A").id;

    block_with_dir(&lock_path);
    bm1.add(
        EngineRepositoryLocation::local("/tmp/child-conflict"),
        Some(&folder_a),
        None,
    )
    .expect("queue child");
    unblock_dir(&lock_path);

    bm2.reload();
    bm2.delete(&[folder_a]).expect("instance 2 deletes A");
    received_events
        .lock()
        .expect("events lock poisoned")
        .clear();

    assert_eq!(
        bm1.add_folder("AfterConflict", None, None),
        Err(BookmarkMutationError::Conflict)
    );
    assert!(
        bm1.items().is_empty(),
        "BookmarkEngine must sync disk state on Conflict"
    );
    assert!(p1.has_pending_writes());
    assert!(p1.has_pending_conflict(BookmarkEngine::KEY));
    assert!(!p1.flush_pending_writes());
    assert!(
        received_events
            .lock()
            .expect("events lock poisoned")
            .iter()
            .any(|event| matches!(event, CoreEngineEvent::BookmarksUpdated { .. }))
    );

    // 显式放弃冲突后，后续操作基于最新磁盘成功落盘。
    p1.clear_pending_for_key(BookmarkEngine::KEY);
    assert!(bm1.add_folder("CleanAfterClear", None, None).is_ok());

    // 2. UserProfilesEngine：实例 1 离线编辑档案 P，实例 2 并发修改 P 后，实例 1 再次保存返回 `Conflict` 并同步 B 的版本。
    let profiles1 = UserProfilesEngine::new(
        Arc::clone(&p1) as Arc<dyn PersistencePort>,
        Some(Arc::clone(&event_bus)),
    );
    let profiles2 = UserProfilesEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    let mut prof = profiles1
        .save(UserProfile::new("Main", "Alice", "alice@example.com", None))
        .expect("seed profile")
        .profile;

    block_with_dir(&lock_path);
    let mut prof_1 = prof.clone();
    prof_1.name = "Alice Offline".to_owned();
    profiles1.save(prof_1).expect("queue offline profile edit");
    unblock_dir(&lock_path);

    profiles2.reload();
    prof.name = "Alice Online B".to_owned();
    profiles2
        .save(prof.clone())
        .expect("instance 2 edits profile");
    received_events
        .lock()
        .expect("events lock poisoned")
        .clear();

    assert_eq!(
        profiles1.save(UserProfile::new("Other", "Bob", "bob@example.com", None)),
        Err(UserProfileError::Conflict)
    );
    assert_eq!(
        profiles1.profiles().first().map(|p| p.name.as_str()),
        Some("Alice Online B")
    );
    assert!(p1.has_pending_conflict(UserProfilesEngine::KEY));
    assert!(
        received_events
            .lock()
            .expect("events lock poisoned")
            .iter()
            .any(|event| matches!(event, CoreEngineEvent::UserProfilesChanged))
    );
    p1.clear_pending_for_key(UserProfilesEngine::KEY);

    // 3. CustomToolbarButtonEngine：实例 1 离线编辑按钮 B，实例 2 并发修改 B 后返回 `Conflict` 并同步。
    let tb1 = CustomToolbarButtonEngine::new(
        Arc::clone(&p1) as Arc<dyn PersistencePort>,
        Some(Arc::clone(&event_bus)),
    );
    let tb2 = CustomToolbarButtonEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    let mut btn = CustomToolbarButton::default_new("Build", "echo v1");
    tb1.save(btn.clone()).expect("seed button");

    block_with_dir(&lock_path);
    let mut btn_1 = btn.clone();
    btn_1.script = "echo offline".to_owned();
    tb1.save(btn_1).expect("queue offline button edit");
    unblock_dir(&lock_path);

    tb2.reload();
    btn.script = "echo online-b".to_owned();
    tb2.save(btn.clone()).expect("instance 2 edits button");
    received_events
        .lock()
        .expect("events lock poisoned")
        .clear();

    assert_eq!(
        tb1.save(CustomToolbarButton::default_new("Other", "echo other")),
        Err(StorageCollectionError::Conflict)
    );
    assert_eq!(
        tb1.button(&btn.id).map(|b| b.script),
        Some("echo online-b".to_owned())
    );
    assert!(p1.has_pending_conflict(CustomToolbarButtonEngine::KEY));
    assert!(
        received_events
            .lock()
            .expect("events lock poisoned")
            .iter()
            .any(|event| matches!(event, CoreEngineEvent::ToolbarButtonsChanged))
    );
    p1.clear_pending_for_key(CustomToolbarButtonEngine::KEY);

    // 4. PullRequestAssociations：实例 1 离线改关联，实例 2 并发改同 URL 后，实例 1 写入返回 `Conflict`。
    let url = "https://github.com/org/conflict.git";
    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-0", None)),
        url,
        p1.as_ref(),
    )
    .expect("seed assoc");

    block_with_dir(&lock_path);
    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-1", None)),
        url,
        p1.as_ref(),
    )
    .expect("queue offline assoc");
    unblock_dir(&lock_path);

    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-2", None)),
        url,
        p2.as_ref(),
    )
    .expect("online assoc B");

    assert_eq!(
        PullRequestAssociations::set(
            Some(PullRequestAssociation::new("ACC-3", None)),
            url,
            p1.as_ref(),
        ),
        Err(PullRequestAssociationError::ReplayConflict)
    );
    assert_eq!(
        PullRequestAssociations::load(p1.as_ref())
            .get(url)
            .map(|a| a.account.as_str()),
        Some("ACC-2")
    );
    assert!(p1.has_pending_conflict(PullRequestAssociations::KEY));

    // 无关远端的写入不受该冲突远端阻断，且写入后原远端冲突仍保留。
    assert_eq!(
        PullRequestAssociations::set(
            Some(PullRequestAssociation::new("ACC-3", None)),
            "https://github.com/org/other.git",
            p1.as_ref(),
        ),
        Ok(PersistenceDisposition::Persisted)
    );
    assert!(p1.has_pending_conflict(PullRequestAssociations::KEY));

    event_bus.unsubscribe(sub_id);
}

#[test]
fn retry_pending_clears_reset_settings_isolates_unrelated_user_data_conflict() {
    let dir = TempDir::new("spooky-scoped-clear-retry");
    let cache = TempDir::new("spooky-scoped-clear-retry-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);

    p1.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
    let folder_a = bm1.add_folder("FolderA", None, None).expect("seed A").id;

    // 在 `Bookmarks` 制造持久挂起冲突。
    block_with_dir(&lock_path);
    bm1.add(
        EngineRepositoryLocation::local("/tmp/child-scoped"),
        Some(&folder_a),
        None,
    )
    .expect("queue child");
    unblock_dir(&lock_path);
    bm2.reload();
    bm2.delete(&[folder_a]).expect("delete A on instance 2");
    assert!(!p1.flush_pending_writes());
    assert!(p1.has_pending_conflict(BookmarkEngine::KEY));

    // `reset_settings()` 遇目录锁失败后解锁，范围化重试 `retry_pending_clears(true)` 必须忽略书签冲突返回 `Succeeded`。
    block_with_dir(&lock_path);
    assert!(!p1.reset_settings());
    unblock_dir(&lock_path);

    assert_eq!(p1.retry_pending_clears(true), ClearRetryOutcome::Succeeded);
    assert_eq!(p1.integer(EngineSettingsKey::HISTORY_PAGE_SIZE), None);
    assert!(p1.has_pending_conflict(BookmarkEngine::KEY));
}

#[test]
fn cancel_pending_clears_preserves_existing_disk_keys_with_offline_writes_and_rebases() {
    let dir = TempDir::new("spooky-cancel-clear-rebase");
    let cache = TempDir::new("spooky-cancel-clear-rebase-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    p.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
    p.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

    // 锁阻塞导致 `reset_settings()` 失败清空内存 `Settings`，随后离线写入新键并修改存量键。
    block_with_dir(&lock_path);
    assert!(!p.reset_settings());
    p.set_bool(EngineSettingsKey::FETCH_ALL_REMOTES, true);
    p.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 999);

    // 取消挂起清理：磁盘原有 `commitSignOff` 必须回到内存且新旧改动完整叠加。
    p.cancel_pending_clears();
    assert_eq!(p.bool(EngineSettingsKey::COMMIT_SIGN_OFF), Some(true));
    assert_eq!(p.bool(EngineSettingsKey::FETCH_ALL_REMOTES), Some(true));
    assert_eq!(p.integer(EngineSettingsKey::HISTORY_PAGE_SIZE), Some(999));

    // 解锁冲刷后，重开核对全部 3 项设置均正确落盘（基线修正保证 `historyPageSize = 999` 正常重放）。
    unblock_dir(&lock_path);
    assert!(p.flush_pending_writes());

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        Some(true)
    );
    assert_eq!(
        reopened.bool(EngineSettingsKey::FETCH_ALL_REMOTES),
        Some(true)
    );
    assert_eq!(
        reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(999)
    );
}

#[test]
fn unmigrated_clear_all_failure_then_cancel_restores_legacy_fallback_and_allows_migrate() {
    let dir = TempDir::new("spooky-unmigrated-clear-cancel");
    let cache = TempDir::new("spooky-unmigrated-clear-cancel-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let legacy = Arc::new(InMemoryPersistence::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
    legacy.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 750);

    let p = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );
    assert_eq!(p.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
    assert!(!p.is_migrated());

    // 锁阻塞令 `clear_all()` 失败：挂起期间屏蔽旧源回退且阻止静默迁移，但不得丢弃 `legacy_fallback`。
    block_with_dir(&lock_path);
    assert!(!p.clear_all());
    assert_eq!(p.bool(EngineSettingsKey::FETCH_PRUNE), None);
    assert!(!p.migrate());
    unblock_dir(&lock_path);

    // 取消挂起清理后，未迁移旧源回退必须完整恢复可读，且后续可正常完成 `migrate()`。
    p.cancel_pending_clears();
    assert_eq!(p.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
    assert_eq!(p.integer(EngineSettingsKey::HISTORY_PAGE_SIZE), Some(750));
    assert!(p.migrate());
    assert!(p.is_migrated());

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(reopened.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
    assert_eq!(
        reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(750)
    );
}

#[test]
fn conflicted_structured_key_blocks_unlocked_fallback_writes_symmetrically() {
    let dir = TempDir::new("spooky-unlocked-conflict-sym");
    let cache = TempDir::new("spooky-unlocked-conflict-sym-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    // 1. BookmarkEngine：先制造冲突使 `has_conflict == true`，再阻塞目录锁走锁外回退分支。
    let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    let folder_a = bm1.add_folder("FolderA", None, None).expect("seed A").id;

    block_with_dir(&lock_path);
    bm1.add(
        EngineRepositoryLocation::local("/tmp/child-locked"),
        Some(&folder_a),
        None,
    )
    .expect("queue child");
    unblock_dir(&lock_path);

    bm2.reload();
    bm2.delete(&[folder_a]).expect("instance 2 deletes A");
    assert!(!p1.flush_pending_writes());
    assert!(p1.has_pending_conflict(BookmarkEngine::KEY));
    bm1.reload();

    // 重新制造冲突但不调用 `reload()`，随后在锁阻塞状态下发起新写入验证锁外回退对称拦停。
    let folder_b = bm2.add_folder("FolderB", None, None).expect("seed B").id;
    bm1.reload();
    block_with_dir(&lock_path);
    bm1.add(
        EngineRepositoryLocation::local("/tmp/child-locked-2"),
        Some(&folder_b),
        None,
    )
    .expect("queue child under B");
    unblock_dir(&lock_path);

    bm2.delete(&[folder_b]).expect("instance 2 deletes B");
    assert!(!p1.flush_pending_writes());
    assert!(p1.has_pending_conflict(BookmarkEngine::KEY));

    // 目录锁再次阻塞：锁外回退必须对称返回 `Err(Conflict)` 且不得把 `"ShouldNotPollute"` 写入内存缓存。
    block_with_dir(&lock_path);
    assert_eq!(
        bm1.add_folder("ShouldNotPollute", None, None),
        Err(BookmarkMutationError::Conflict)
    );
    assert!(
        bm1.items().is_empty(),
        "unlocked fallback conflict must not pollute BookmarkEngine memory"
    );
    assert_eq!(
        p1.data(BookmarkEngine::KEY).as_deref(),
        Some(b"[]".as_slice()),
        "unlocked fallback conflict must not pollute FilePersistence bucket cache"
    );
    assert!(p1.has_pending_conflict(BookmarkEngine::KEY));
    unblock_dir(&lock_path);

    // 2. UserProfilesEngine：同样在 `has_conflict == true` 且目录锁阻塞下对称返回 `Err(Conflict)` 且不污染内存。
    let prof1 = UserProfilesEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    let prof2 = UserProfilesEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    let mut base_prof = prof1
        .save(UserProfile::new("Main", "Alice", "alice@example.com", None))
        .expect("seed profile")
        .profile;

    block_with_dir(&lock_path);
    let mut offline_prof = base_prof.clone();
    offline_prof.name = "Offline".to_owned();
    prof1.save(offline_prof).expect("queue offline profile");
    unblock_dir(&lock_path);

    prof2.reload();
    base_prof.name = "OnlineB".to_owned();
    prof2.save(base_prof).expect("online edit profile");
    assert!(!p1.flush_pending_writes());
    assert!(p1.has_pending_conflict(UserProfilesEngine::KEY));

    block_with_dir(&lock_path);
    assert_eq!(
        prof1.save(UserProfile::new(
            "ShouldNotPollute",
            "Eve",
            "eve@example.com",
            None
        )),
        Err(UserProfileError::Conflict)
    );
    assert_eq!(
        prof1
            .profiles()
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        vec!["OnlineB"]
    );
    unblock_dir(&lock_path);
}

#[test]
fn structured_engine_reload_clears_reported_conflict_and_restores_writes() {
    let dir = TempDir::new("spooky-reload-clears-conflict");
    let cache = TempDir::new("spooky-reload-clears-conflict-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p1 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let p2 = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    // 1. BookmarkEngine：触发 `Conflict` 后 `reload()` 解除冲突，下一次新建成功落盘。
    let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    let folder_a = bm1.add_folder("FolderA", None, None).expect("seed A").id;

    block_with_dir(&lock_path);
    bm1.add(
        EngineRepositoryLocation::local("/tmp/reload-child"),
        Some(&folder_a),
        None,
    )
    .expect("queue child");
    unblock_dir(&lock_path);

    bm2.reload();
    bm2.delete(&[folder_a]).expect("instance 2 deletes A");
    assert_eq!(
        bm1.add_folder("RetryFolder", None, None),
        Err(BookmarkMutationError::Conflict)
    );
    assert!(p1.has_pending_conflict(BookmarkEngine::KEY));

    bm1.reload();
    assert!(!p1.has_pending_conflict(BookmarkEngine::KEY));

    let created = bm1
        .add_folder("RetryFolder", None, None)
        .expect("bookmark write must succeed after reload");
    assert_eq!(created.disposition, PersistenceDisposition::Persisted);

    // 2. UserProfilesEngine：触发 `Conflict` 后 `reload()` 解除冲突，下一次保存成功落盘。
    let prof1 = UserProfilesEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    let prof2 = UserProfilesEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    let mut prof = prof1
        .save(UserProfile::new("Work", "Alice", "alice@example.com", None))
        .expect("seed profile")
        .profile;

    block_with_dir(&lock_path);
    let mut p_off = prof.clone();
    p_off.name = "Alice Offline".to_owned();
    prof1.save(p_off).expect("queue offline profile");
    unblock_dir(&lock_path);

    prof2.reload();
    prof.name = "Alice B".to_owned();
    prof2.save(prof).expect("instance 2 edits profile");
    assert_eq!(
        prof1.save(UserProfile::new("Personal", "Bob", "bob@example.com", None)),
        Err(UserProfileError::Conflict)
    );
    assert!(p1.has_pending_conflict(UserProfilesEngine::KEY));

    prof1.reload();
    assert!(!p1.has_pending_conflict(UserProfilesEngine::KEY));

    let saved_prof = prof1
        .save(UserProfile::new("Personal", "Bob", "bob@example.com", None))
        .expect("profile save must succeed after reload");
    assert_eq!(saved_prof.disposition, PersistenceDisposition::Persisted);

    // 3. CustomToolbarButtonEngine：触发 `Conflict` 后 `reload()` 解除冲突，下一次保存成功落盘。
    let tb1 = CustomToolbarButtonEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
    let tb2 = CustomToolbarButtonEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);
    let mut btn = CustomToolbarButton::default_new("Build", "echo 1");
    tb1.save(btn.clone()).expect("seed button");

    block_with_dir(&lock_path);
    let mut btn_off = btn.clone();
    btn_off.script = "echo off".to_owned();
    tb1.save(btn_off).expect("queue offline button");
    unblock_dir(&lock_path);

    tb2.reload();
    btn.script = "echo b".to_owned();
    tb2.save(btn).expect("instance 2 edits button");
    assert_eq!(
        tb1.save(CustomToolbarButton::default_new("Test", "echo test")),
        Err(StorageCollectionError::Conflict)
    );
    assert!(p1.has_pending_conflict(CustomToolbarButtonEngine::KEY));

    tb1.reload();
    assert!(!p1.has_pending_conflict(CustomToolbarButtonEngine::KEY));

    assert_eq!(
        tb1.save(CustomToolbarButton::default_new("Test", "echo test")),
        Ok(PersistenceDisposition::Persisted)
    );

    // 4. AccountGitCredentialsEngine / PullRequestAssociations：触发 `Conflict` 后 `reload()` 解除冲突。
    let accounts1 = Arc::new(HostingAccountsEngine::new(
        Arc::clone(&p1) as Arc<dyn PersistencePort>,
        Arc::new(InMemorySecretStore::new()),
        Arc::new(HostingRuntime::new().expect("rt")),
        None,
        None,
    ));
    let creds1 = AccountGitCredentialsEngine::new(
        accounts1,
        Arc::clone(&p1) as Arc<dyn PersistencePort>,
        None,
    );
    let url = "https://github.com/org/reload-assoc.git";

    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-0", None)),
        url,
        p1.as_ref(),
    )
    .expect("seed assoc");

    block_with_dir(&lock_path);
    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-1", None)),
        url,
        p1.as_ref(),
    )
    .expect("queue offline assoc");
    unblock_dir(&lock_path);

    PullRequestAssociations::set(
        Some(PullRequestAssociation::new("ACC-2", None)),
        url,
        p2.as_ref(),
    )
    .expect("instance 2 edits assoc");

    assert_eq!(
        creds1.set_association(Some(PullRequestAssociation::new("ACC-3", None)), url,),
        Err(PullRequestAssociationError::ReplayConflict)
    );
    assert!(p1.has_pending_conflict(PullRequestAssociations::KEY));

    let _ = creds1.reload();
    assert!(!p1.has_pending_conflict(PullRequestAssociations::KEY));

    assert_eq!(
        creds1.set_association(
            Some(PullRequestAssociation::new("ACC-3", None)),
            "https://github.com/org/new.git",
        ),
        Ok(PersistenceDisposition::Persisted)
    );
    assert!(!p1.has_pending_writes());
}
