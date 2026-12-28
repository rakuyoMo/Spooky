//! 跨实例一致性、JSON 字段顺序重排重放、三态损坏保护、迁移冲突判定、重置清理隔离与独立进程文件锁测试。

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use tokio::sync::Notify;

use crate::engine::activity::{
    ActivityEngine, ActivityEntry, ActivityInventory, ActivityKind, ActivityStatus,
};
use crate::engine::bookmarks::{Bookmark, BookmarkEngine, BookmarkWorktreesEngine, WorktreeReader};
use crate::engine::credentials::{
    PullRequestAssociation, PullRequestAssociations, PullRequestServices,
};
use crate::engine::host_aliases::HostAliasRecordsEngine;
use crate::engine::hosting_accounts::HostingAccountsEngine;
use crate::engine::mount_state::ServerLocalLocation;
use crate::engine::ports::{
    DataLoadState, InMemoryPersistence, InMemorySecretStore, PersistencePort, SecretStorePort,
};
use crate::engine::profiles::{UserProfile, UserProfilesEngine};
use crate::engine::settings::EngineSettingsKey;
use crate::engine::storage::{BranchArchivingEngine, RemoteFetchTimesEngine};
use crate::engine::toolbar::{CustomToolbarButton, CustomToolbarButtonEngine};
use crate::engine::wire::{EngineRepositoryLocation, generate_uuid_v4_upper};
use crate::hosting::{
    HostingAuthentication, HostingInstance, HostingRuntime, HostingService, HostingUser,
};
use crate::references::worktrees::Worktree;
use crate::runtime::{self, CancelToken};

use super::wire::{
    STORAGE_LOCK_FILE_NAME, STORAGE_SCHEMA_VERSION, StorageBucket, atomic_write_storage_file,
    decode_bucket_persisted, encode_persisted_bucket,
};
use super::{ClearRetryOutcome, FilePersistence, MIGRATION_FILE_NAME, PersistedValue};

/// 子进程实测入口的环境变量名（未设置时常规单测直接跳过）。
const SUBPROCESS_MODE_ENV: &str = "SPOOKY_PERSISTENCE_SUBPROCESS_MODE";

/// 子进程使用的应用支持目录路径环境变量。
const SUBPROCESS_DIR_ENV: &str = "SPOOKY_PERSISTENCE_SUBPROCESS_DIR";

/// 子进程使用的缓存目录路径环境变量。
const SUBPROCESS_CACHE_ENV: &str = "SPOOKY_PERSISTENCE_SUBPROCESS_CACHE";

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

    /// 创建尚未在磁盘上建目录的隔离路径。
    fn uncreated(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", generate_uuid_v4_upper()));
        Self { path }
    }

    /// 返回目录路径引用。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 包装内存端口并统计任何写入或删除调用的存量只读替身。
struct LegacySourceMock {
    /// 底层内存存储。
    inner: InMemoryPersistence,

    /// 记录写操作或删键调用次数。
    mutation_count: AtomicUsize,
}

impl LegacySourceMock {
    /// 创建旧存储只读模拟源。
    fn new(support_dir: PathBuf, caches_dir: PathBuf) -> Self {
        Self {
            inner: InMemoryPersistence::new(support_dir, caches_dir),
            mutation_count: AtomicUsize::new(0),
        }
    }

    /// 预置完成测试数据后清零计数。
    fn reset_mutation_counter(&self) {
        self.mutation_count.store(0, Ordering::SeqCst);
    }

    /// 读取写操作与删键调用总数。
    fn mutation_count(&self) -> usize {
        self.mutation_count.load(Ordering::SeqCst)
    }
}

impl PersistencePort for LegacySourceMock {
    fn application_support_directory(&self) -> PathBuf {
        self.inner.application_support_directory()
    }

    fn caches_directory(&self) -> PathBuf {
        self.inner.caches_directory()
    }

    fn bool(&self, key: &str) -> Option<bool> {
        self.inner.bool(key)
    }

    fn integer(&self, key: &str) -> Option<i64> {
        self.inner.integer(key)
    }

    fn double(&self, key: &str) -> Option<f64> {
        self.inner.double(key)
    }

    fn string(&self, key: &str) -> Option<String> {
        self.inner.string(key)
    }

    fn string_array(&self, key: &str) -> Option<Vec<String>> {
        self.inner.string_array(key)
    }

    fn data(&self, key: &str) -> Option<Vec<u8>> {
        self.inner.data(key)
    }

    fn date(&self, key: &str) -> Option<f64> {
        self.inner.date(key)
    }

    fn string_pairs(&self, key: &str) -> Option<Vec<Vec<String>>> {
        self.inner.string_pairs(key)
    }

    fn string_dictionary(&self, key: &str) -> Option<HashMap<String, String>> {
        self.inner.string_dictionary(key)
    }

    fn integer_dictionary(&self, key: &str) -> Option<HashMap<String, i64>> {
        self.inner.integer_dictionary(key)
    }

    fn double_dictionary(&self, key: &str) -> Option<HashMap<String, f64>> {
        self.inner.double_dictionary(key)
    }

    fn nested_double_dictionary(&self, key: &str) -> Option<HashMap<String, HashMap<String, f64>>> {
        self.inner.nested_double_dictionary(key)
    }

    fn nested_string_dictionary(
        &self,
        key: &str,
    ) -> Option<HashMap<String, HashMap<String, String>>> {
        self.inner.nested_string_dictionary(key)
    }

    fn set_bool(&self, key: &str, value: bool) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_bool(key, value);
    }

    fn set_integer(&self, key: &str, value: i64) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_integer(key, value);
    }

    fn set_double(&self, key: &str, value: f64) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_double(key, value);
    }

    fn set_string(&self, key: &str, value: String) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_string(key, value);
    }

    fn set_string_array(&self, key: &str, value: Vec<String>) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_string_array(key, value);
    }

    fn set_data(&self, key: &str, value: Vec<u8>) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_data(key, value);
    }

    fn set_date(&self, key: &str, value: f64) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_date(key, value);
    }

    fn set_string_pairs(&self, key: &str, value: Vec<Vec<String>>) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_string_pairs(key, value);
    }

    fn set_string_dictionary(&self, key: &str, value: HashMap<String, String>) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_string_dictionary(key, value);
    }

    fn set_integer_dictionary(&self, key: &str, value: HashMap<String, i64>) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_integer_dictionary(key, value);
    }

    fn set_double_dictionary(&self, key: &str, value: HashMap<String, f64>) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_double_dictionary(key, value);
    }

    fn set_nested_double_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, f64>>,
    ) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_nested_double_dictionary(key, value);
    }

    fn set_nested_string_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, String>>,
    ) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.set_nested_string_dictionary(key, value);
    }

    fn remove_object(&self, key: &str) {
        self.mutation_count.fetch_add(1, Ordering::SeqCst);
        self.inner.remove_object(key);
    }
}

/// 通过在应用数据目录创建同名目录阻塞指定锁文件或标记文件。
fn block_with_dir(path: &Path) {
    let _ = fs::remove_file(path);
    fs::create_dir_all(path).expect("block path with directory");
}

/// 移除阻塞用的同名目录。
fn unblock_dir(path: &Path) {
    fs::remove_dir_all(path).expect("unblock directory");
}

/// 递归构建嵌套指定层数的文件夹书签链并把仓库放入最深层，用于边界深度回归测试。
fn populate_nested_bookmark_chain(
    engine: &BookmarkEngine,
    depth: usize,
    repo: EngineRepositoryLocation,
) -> Vec<String> {
    let mut folder_ids = Vec::with_capacity(depth);
    let mut parent: Option<String> = None;

    for level in 0..depth {
        let folder_id = engine
            .add_folder(&format!("L{level}"), parent.as_deref(), None)
            .expect("add nested folder")
            .id;
        parent = Some(folder_id.clone());
        folder_ids.push(folder_id);
    }

    engine
        .add(repo, parent.as_deref(), None)
        .expect("add leaf repo");
    folder_ids
}

/// 沿文件夹 ID 链向下提取最深层文件夹内保存的仓库位置列表。
fn deepest_repositories(
    items: &[Bookmark],
    folder_ids: &[String],
) -> Vec<EngineRepositoryLocation> {
    let mut cursor = items;

    for folder_id in folder_ids {
        let folder = cursor
            .iter()
            .find(|item| &item.id == folder_id)
            .expect("nested folder must exist");
        cursor = &folder.children;
    }

    cursor
        .iter()
        .filter_map(|item| item.location.clone())
        .collect()
}

/// 可通过 `Notify` 精确暂停在途 `list_worktrees` 调用的模拟工作树读取器。
struct NotifyWorktreeReader {
    /// 每次进入 `list_worktrees` 时通知测试端。
    entered: Arc<Notify>,

    /// 测试端放行在途读取。
    release: Arc<Notify>,

    /// 放行后返回的工作树列表。
    result: Mutex<Vec<Worktree>>,
}

impl NotifyWorktreeReader {
    /// 构造默认返回单棵额外工作树的可控读取器。
    fn new(entered: Arc<Notify>, release: Arc<Notify>, worktrees: Vec<Worktree>) -> Self {
        Self {
            entered,
            release,
            result: Mutex::new(worktrees),
        }
    }
}

impl WorktreeReader for NotifyWorktreeReader {
    fn list_worktrees(
        &self,
        _location: EngineRepositoryLocation,
        _allows_interaction: bool,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Worktree>, String>> + Send>> {
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        let worktrees = self.result.lock().expect("worktrees lock").clone();

        Box::pin(async move {
            entered.notify_one();

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err("cancelled".to_owned()),
                () = release.notified() => Ok(worktrees),
            }
        })
    }
}

/// 创建无操作工作树读取器，避免各测试重复样板构造。
fn noop_worktree_reader() -> Arc<dyn WorktreeReader> {
    Arc::new(NotifyWorktreeReader::new(
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
        Vec::new(),
    ))
}

#[test]
fn json_key_reordering_lossless_replay_for_bookmarks_and_deep_trees() {
    for depth in [0usize, 100usize, BookmarkEngine::MAX_FOLDER_DEPTH] {
        let dir = TempDir::new("spooky-json-replay-bm");
        let cache = TempDir::new("spooky-json-replay-bm-cache");
        let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);

        let repo_a = EngineRepositoryLocation::local("/tmp/repo-a");
        let repo_b = EngineRepositoryLocation::local("/tmp/repo-b");
        let repo_c = EngineRepositoryLocation::local("/tmp/repo-c");

        let folder_ids = if depth == 0 {
            let _ = bm.add(repo_a.clone(), None, None);
            Vec::new()
        } else {
            populate_nested_bookmark_chain(&bm, depth, repo_a.clone())
        };

        // 常规深度走 `jsonData`（字段重排为字母序），100 与 200 层深树走 `base64Data`。
        let persisted_bm = decode_bucket_persisted(
            &fs::read(p.bucket_path(StorageBucket::Bookmarks)).expect("read bookmarks bucket"),
        )
        .expect("decode bookmarks bucket");

        if depth == 0 {
            assert!(matches!(
                persisted_bm.get(BookmarkEngine::KEY),
                Some(PersistedValue::JsonData(_))
            ));
        } else {
            assert!(matches!(
                persisted_bm.get(BookmarkEngine::KEY),
                Some(PersistedValue::Base64Data(_))
            ));
        }

        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        block_with_dir(&lock_path);
        let _ = bm.add(repo_b.clone(), None, None);
        assert!(p.has_pending_writes());
        unblock_dir(&lock_path);

        let _ = bm.add(repo_c.clone(), None, None);
        assert!(!p.has_pending_writes());

        let p_reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_reloaded = BookmarkEngine::new(p_reloaded, None);
        let items = bm_reloaded.items();

        if depth == 0 {
            let locs: Vec<_> = items.iter().filter_map(|b| b.location.clone()).collect();
            assert_eq!(locs, vec![repo_a, repo_b, repo_c]);
        } else {
            assert_eq!(deepest_repositories(&items, &folder_ids), vec![repo_a]);
            let root_locs: Vec<_> = items.iter().filter_map(|b| b.location.clone()).collect();
            assert_eq!(root_locs, vec![repo_b, repo_c]);
        }
    }
}

#[test]
fn json_key_reordering_lossless_replay_for_profiles_buttons_and_associations() {
    let dir = TempDir::new("spooky-json-replay-collections");
    let cache = TempDir::new("spooky-json-replay-collections-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    let profiles = UserProfilesEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let buttons = CustomToolbarButtonEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);

    let prof_a = UserProfile::new("Work", "Alice", "alice@example.com", None);
    let prof_b = UserProfile::new("OSS", "Alice", "alice@oss.org", None);
    let prof_c = UserProfile::new("Home", "Bob", "bob@example.com", None);
    profiles.save(prof_a.clone()).expect("save prof A");

    let btn_a = CustomToolbarButton::default_new("Lint", "echo lint");
    let btn_b = CustomToolbarButton::default_new("Test", "echo test");
    let btn_c = CustomToolbarButton::default_new("Build", "echo build");
    buttons.save(btn_a.clone()).expect("save btn A");

    let url_a = "https://example.com/org/a.git";
    let url_b = "https://example.com/org/b.git";
    let url_c = "https://example.com/org/c.git";
    let assoc_a = PullRequestAssociation::new(generate_uuid_v4_upper(), None);
    let assoc_b = PullRequestAssociation::new(generate_uuid_v4_upper(), Some("org/b".into()));
    let assoc_c = PullRequestAssociation::new(generate_uuid_v4_upper(), None);
    PullRequestAssociations::set(Some(assoc_a.clone()), url_a, p.as_ref()).expect("save assoc A");

    block_with_dir(&lock_path);
    profiles.save(prof_b.clone()).expect("queue prof B");
    buttons.save(btn_b.clone()).expect("queue btn B");
    PullRequestAssociations::set(Some(assoc_b.clone()), url_b, p.as_ref()).expect("queue assoc B");
    assert!(p.has_pending_writes());
    unblock_dir(&lock_path);

    profiles.save(prof_c.clone()).expect("save prof C");
    buttons.save(btn_c.clone()).expect("save btn C");
    PullRequestAssociations::set(Some(assoc_c.clone()), url_c, p.as_ref()).expect("save assoc C");
    assert!(!p.has_pending_writes());

    let p_reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles_reloaded =
        UserProfilesEngine::new(Arc::clone(&p_reloaded) as Arc<dyn PersistencePort>, None);
    let buttons_reloaded =
        CustomToolbarButtonEngine::new(Arc::clone(&p_reloaded) as Arc<dyn PersistencePort>, None);
    let assoc_reloaded = PullRequestAssociations::load(p_reloaded.as_ref());

    assert_eq!(profiles_reloaded.profiles(), vec![prof_a, prof_b, prof_c]);
    assert_eq!(buttons_reloaded.buttons(), vec![btn_a, btn_b, btn_c]);
    assert_eq!(assoc_reloaded.get(url_a), Some(&assoc_a));
    assert_eq!(assoc_reloaded.get(url_b), Some(&assoc_b));
    assert_eq!(assoc_reloaded.get(url_c), Some(&assoc_c));
}

#[test]
fn stale_snapshot_and_binary_diff_do_not_overwrite_concurrent_changes() {
    let dir = TempDir::new("spooky-stale-vs-binary");
    let cache = TempDir::new("spooky-stale-vs-binary-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
    let repo_a = EngineRepositoryLocation::local("/tmp/shared-a");
    let repo_b_from_a = EngineRepositoryLocation::local("/tmp/from-a");
    let repo_x_from_b = EngineRepositoryLocation::local("/tmp/from-b");

    let repo_a_id = bm_a
        .add(repo_a.clone(), None, None)
        .expect("seed shared-a")
        .id;
    p_a.set_data("rawBinaryBlob", b"\x00\x01\x02".to_vec());
    p_a.set_data("rawJsonSnapshot", br#"{"version":1}"#.to_vec());

    // 锁阻塞期间实例 A 发起独立新增书签，同时写入原始整键快照与相差 1 字节的二进制载荷。
    block_with_dir(&lock_path);
    bm_a.add(repo_b_from_a.clone(), None, None)
        .expect("queue add from A");
    p_a.set_data("rawBinaryBlob", b"\x00\x01\x09".to_vec());
    p_a.set_data("rawJsonSnapshot", br#"{"version":2}"#.to_vec());
    unblock_dir(&lock_path);

    // 另一实例 B 抢先新增独立书签，并更新原始整键快照与相差 1 字节的二进制载荷。
    let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
    bm_b.add(repo_x_from_b.clone(), None, None)
        .expect("add from B");
    p_b.set_data("rawBinaryBlob", b"\x00\x01\x03".to_vec());
    p_b.set_data("rawJsonSnapshot", br#"{"version":3}"#.to_vec());

    assert!(p_a.flush_pending_writes());

    let p_reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_reloaded =
        BookmarkEngine::new(Arc::clone(&p_reloaded) as Arc<dyn PersistencePort>, None);
    let reloaded_locs: Vec<_> = bm_reloaded
        .items()
        .into_iter()
        .filter_map(|b| b.location)
        .collect();

    // 独立新增的书签按结构化操作合并保留全部三项，原始整键快照与二进制载荷基线不等时不覆盖 B。
    assert_eq!(reloaded_locs, vec![repo_a, repo_x_from_b, repo_b_from_a]);
    assert_eq!(
        p_reloaded.data("rawBinaryBlob"),
        Some(b"\x00\x01\x03".to_vec())
    );
    assert_eq!(
        p_reloaded.data("rawJsonSnapshot"),
        Some(br#"{"version":3}"#.to_vec())
    );

    // 同一书签的并发过期重命名不得覆盖实例 B 的新名称，且必须保留冲突供显式处理。
    bm_a.reload();
    bm_b.reload();

    block_with_dir(&lock_path);
    bm_a.rename(&repo_a_id, "RenamedByA")
        .expect("queue rename from A");
    unblock_dir(&lock_path);

    bm_b.rename(&repo_a_id, "RenamedByB")
        .expect("commit rename from B");

    assert!(!p_a.flush_pending_writes());
    assert!(p_a.has_pending_conflict(BookmarkEngine::KEY));

    let after_conflict = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let bm_after_conflict = BookmarkEngine::new(after_conflict, None);
    let shared_after = bm_after_conflict
        .items()
        .into_iter()
        .find(|item| item.id == repo_a_id)
        .expect("shared-a must remain");
    assert_eq!(shared_after.name, "RenamedByB");
}

#[test]
fn corrupted_mixed_bookmarks_and_profiles_are_protected() {
    let dir = TempDir::new("spooky-corrupted-bm-prof");
    let cache = TempDir::new("spooky-corrupted-bm-prof-cache");
    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    // 1. 书签：1 条合法 + 1 条 201 层超限嵌套书签。
    let mut deep_corrupted = serde_json::json!({
        "id": generate_uuid_v4_upper(),
        "name": "leaf",
        "location": { "kind": "local", "path": "/tmp/too-deep" },
        "children": []
    });

    for level in 0..=BookmarkEngine::MAX_FOLDER_DEPTH {
        deep_corrupted = serde_json::json!({
            "id": generate_uuid_v4_upper(),
            "name": format!("F{level}"),
            "children": [deep_corrupted]
        });
    }

    let valid_bm = serde_json::json!({
        "id": generate_uuid_v4_upper(),
        "name": "valid",
        "location": { "kind": "local", "path": "/tmp/valid" },
        "children": []
    });

    let bm_bucket_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "repositoryBookmarks": {
                "type": "jsonData",
                "value": [valid_bm, deep_corrupted]
            }
        }
    }))
    .expect("serialize over-depth bookmarks");
    fs::write(p.bucket_path(StorageBucket::Bookmarks), &bm_bucket_bytes).expect("write bm");

    let bm_engine = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let _ = bm_engine.add(EngineRepositoryLocation::local("/tmp/new"), None, None);
    assert_eq!(
        fs::read(p.bucket_path(StorageBucket::Bookmarks)).expect("read bm"),
        bm_bucket_bytes
    );

    // 2. 书签：字段类型错误（`id` 为整数）。
    let bm_bad_field_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "repositoryBookmarks": {
                "type": "jsonData",
                "value": [
                    { "id": generate_uuid_v4_upper(), "name": "ok", "children": [] },
                    { "id": 123, "name": "bad", "children": [] }
                ]
            }
        }
    }))
    .expect("serialize bad bm");
    fs::write(p.bucket_path(StorageBucket::Bookmarks), &bm_bad_field_bytes).expect("write bad bm");

    let bm_engine_2 = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let _ = bm_engine_2.add(EngineRepositoryLocation::local("/tmp/new2"), None, None);
    assert_eq!(
        fs::read(p.bucket_path(StorageBucket::Bookmarks)).expect("read bad bm"),
        bm_bad_field_bytes
    );

    // 3. 用户档案：1 条合法 + 1 条缺失 `email` 必填字段。
    let prof_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "userProfiles": {
                "type": "jsonData",
                "value": [
                    { "id": generate_uuid_v4_upper(), "title": "Work", "name": "Alice", "email": "a@example.com" },
                    { "id": generate_uuid_v4_upper(), "title": "Broken", "name": "Bob" }
                ]
            }
        }
    }))
    .expect("serialize mixed profiles");
    fs::write(p.bucket_path(StorageBucket::UserProfiles), &prof_bytes).expect("write profiles");

    let profiles = UserProfilesEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let _ = profiles.save(UserProfile::new("New", "Carol", "c@example.com", None));
    assert_eq!(
        fs::read(p.bucket_path(StorageBucket::UserProfiles)).expect("read profiles"),
        prof_bytes
    );
}

#[test]
fn corrupted_mixed_buttons_and_hosting_records_are_protected() {
    let dir = TempDir::new("spooky-corrupted-btn-host");
    let cache = TempDir::new("spooky-corrupted-btn-host-cache");
    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    // 1. 工具栏按钮：1 条合法 + 1 条 `id` 类型错误。
    let btn_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "customToolbarButtons": {
                "type": "jsonData",
                "value": [
                    { "id": generate_uuid_v4_upper(), "symbol": "play", "name": "Run", "script": "echo hi" },
                    { "id": false, "name": "Bad" }
                ]
            }
        }
    }))
    .expect("serialize mixed buttons");
    fs::write(p.bucket_path(StorageBucket::ToolbarButtons), &btn_bytes).expect("write buttons");

    let buttons = CustomToolbarButtonEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let _ = buttons.save(CustomToolbarButton::default_new("Check", "echo check"));
    assert_eq!(
        fs::read(p.bucket_path(StorageBucket::ToolbarButtons)).expect("read buttons"),
        btn_bytes
    );

    // 2. 托管账号（未知枚举 `gerrit` / `sshKey`）与 PR 关联（错误字段类型）混合记录保护。
    let existing_acc_id = generate_uuid_v4_upper();
    let acc_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "hostingAccounts": {
                "type": "jsonData",
                "value": [
                    {
                        "id": existing_acc_id,
                        "instance": { "service": "github", "webURL": "https://github.com" },
                        "username": "octocat",
                        "authentication": "personalAccessToken",
                        "needsReauthentication": false
                    },
                    {
                        "id": generate_uuid_v4_upper(),
                        "instance": { "service": "gerrit", "webURL": "https://gerrit.example.com" },
                        "username": "future-user",
                        "authentication": "sshKey",
                        "needsReauthentication": false
                    }
                ]
            },
            "hostingAssociations": {
                "type": "jsonData",
                "value": {
                    "https://github.com/octocat/spooky.git": { "account": existing_acc_id },
                    "https://bad.example.com/repo.git": { "account": 404 }
                }
            }
        }
    }))
    .expect("serialize mixed hosting bucket");
    fs::write(p.bucket_path(StorageBucket::HostingAccounts), &acc_bytes).expect("write hosting");

    let secrets = Arc::new(InMemorySecretStore::new());
    let hosting_rt = Arc::new(HostingRuntime::new().expect("hosting runtime"));
    let accounts = HostingAccountsEngine::new(
        Arc::clone(&p) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        hosting_rt,
        None,
        None,
    );

    let _ = accounts.save_token(
        &HostingUser {
            username: "newcomer".to_owned(),
            name: None,
            avatar_url: None,
        },
        &HostingInstance::github(),
        HostingAuthentication::PersonalAccessToken,
        "ghp_blocked",
    );
    let _ = accounts.remove(&existing_acc_id);
    let _ = PullRequestAssociations::set(
        Some(PullRequestAssociation::new(generate_uuid_v4_upper(), None)),
        "https://github.com/new/repo.git",
        p.as_ref(),
    );

    assert_eq!(
        fs::read(p.bucket_path(StorageBucket::HostingAccounts)).expect("read hosting"),
        acc_bytes
    );
}

#[test]
fn type_conflicts_across_buckets_are_protected_while_empty_collections_succeed() {
    let dir = TempDir::new("spooky-type-conflicts");
    let cache = TempDir::new("spooky-type-conflicts-cache");
    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    // 1. 值变体类型冲突保护（`string` 冒充 `jsonData`，`integer` 冒充 `nestedStringDictionary`）。
    for (bucket, key, bad_type_value) in [
        (
            StorageBucket::Bookmarks,
            BookmarkEngine::KEY,
            serde_json::json!({ "type": "string", "value": "not-json-data" }),
        ),
        (
            StorageBucket::UserProfiles,
            UserProfilesEngine::KEY,
            serde_json::json!({ "type": "string", "value": "not-json-data" }),
        ),
        (
            StorageBucket::ToolbarButtons,
            CustomToolbarButtonEngine::KEY,
            serde_json::json!({ "type": "string", "value": "not-json-data" }),
        ),
        (
            StorageBucket::HostingAccounts,
            HostingAccountsEngine::KEY,
            serde_json::json!({ "type": "string", "value": "not-json-data" }),
        ),
        (
            StorageBucket::HostingAccounts,
            PullRequestAssociations::KEY,
            serde_json::json!({ "type": "string", "value": "not-json-data" }),
        ),
        (
            StorageBucket::ServerLocations,
            ServerLocalLocation::KEY,
            serde_json::json!({ "type": "integer", "value": 42 }),
        ),
    ] {
        let bucket_bytes = serde_json::to_vec_pretty(&serde_json::json!({
            "schemaVersion": STORAGE_SCHEMA_VERSION,
            "values": {
                key: bad_type_value
            }
        }))
        .expect("serialize type conflict bucket");
        let path = p.bucket_path(bucket);
        fs::write(&path, &bucket_bytes).expect("write type conflict bucket");

        trigger_mutation_for_key(&p, key);

        assert_eq!(
            fs::read(&path).expect("read bucket after type conflict"),
            bucket_bytes
        );
    }

    // 2. 对照组：合法空集合 `[]` / `{}` 均可正常写入。
    let clean_dir = TempDir::new("spooky-clean-empty-collections");
    let clean_cache = TempDir::new("spooky-clean-empty-collections-cache");
    let p_clean = FilePersistence::new(
        clean_dir.path().to_path_buf(),
        clean_cache.path().to_path_buf(),
    );

    let empty_bm_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "repositoryBookmarks": { "type": "jsonData", "value": [] }
        }
    }))
    .expect("empty array");
    fs::write(
        p_clean.bucket_path(StorageBucket::Bookmarks),
        &empty_bm_bytes,
    )
    .expect("write empty bookmarks");
    let clean_bm = BookmarkEngine::new(Arc::clone(&p_clean) as Arc<dyn PersistencePort>, None);
    let _ = clean_bm.add(EngineRepositoryLocation::local("/tmp/ok-repo"), None, None);
    assert_eq!(clean_bm.items().len(), 1);

    let empty_assoc_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "hostingAssociations": { "type": "jsonData", "value": {} }
        }
    }))
    .expect("empty object");
    fs::write(
        p_clean.bucket_path(StorageBucket::HostingAccounts),
        &empty_assoc_bytes,
    )
    .expect("write empty assoc");
    let _ = PullRequestAssociations::set(
        Some(PullRequestAssociation::new(generate_uuid_v4_upper(), None)),
        "https://github.com/ok/repo.git",
        p_clean.as_ref(),
    );
    assert_eq!(PullRequestAssociations::load(p_clean.as_ref()).len(), 1);
}

/// 按键名触发一次对应业务引擎的写操作，用于验证损坏或类型冲突保护。
fn trigger_mutation_for_key(p: &Arc<FilePersistence>, key: &str) {
    match key {
        BookmarkEngine::KEY => {
            let engine = BookmarkEngine::new(Arc::clone(p) as Arc<dyn PersistencePort>, None);
            let _ = engine.add(EngineRepositoryLocation::local("/tmp/conflict"), None, None);
        }

        UserProfilesEngine::KEY => {
            let engine = UserProfilesEngine::new(Arc::clone(p) as Arc<dyn PersistencePort>, None);
            let _ = engine.save(UserProfile::new("T", "N", "e@x.com", None));
        }

        CustomToolbarButtonEngine::KEY => {
            let engine =
                CustomToolbarButtonEngine::new(Arc::clone(p) as Arc<dyn PersistencePort>, None);
            let _ = engine.save(CustomToolbarButton::default_new("Btn", "true"));
        }

        HostingAccountsEngine::KEY => {
            let engine = HostingAccountsEngine::new(
                Arc::clone(p) as Arc<dyn PersistencePort>,
                Arc::new(InMemorySecretStore::new()),
                Arc::new(HostingRuntime::new().expect("rt")),
                None,
                None,
            );
            let _ = engine.save_token(
                &HostingUser {
                    username: "u".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "tok",
            );
        }

        PullRequestAssociations::KEY => {
            let _ = PullRequestAssociations::set(
                Some(PullRequestAssociation::new(generate_uuid_v4_upper(), None)),
                "https://github.com/a/b.git",
                p.as_ref(),
            );
        }

        ServerLocalLocation::KEY => {
            ServerLocalLocation::store(
                &ServerLocalLocation::ChosenFolder {
                    folder: "/Volumes/Work".to_owned(),
                },
                &EngineRepositoryLocation::remote("srv", "/repo"),
                p.as_ref(),
            );
        }

        _ => unreachable!(),
    }
}

#[test]
fn migration_failed_deletion_vs_concurrent_write_conflict() {
    let dir = TempDir::new("spooky-mig-delete-conflict");
    let cache = TempDir::new("spooky-mig-delete-conflict-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let legacy = Arc::new(LegacySourceMock::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([("/repo".to_owned(), 1234.0)]),
    );
    legacy.reset_mutation_counter();

    let p_a = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );
    let p_b = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );

    block_with_dir(&lock_path);
    p_a.remove_object(BranchArchivingEngine::LAST_CHECK_KEY);
    assert!(p_a.has_pending_writes());
    unblock_dir(&lock_path);

    p_b.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([("/repo".to_owned(), 5678.0)]),
    );

    assert!(p_a.migrate());

    let expected = Some(HashMap::from([("/repo".to_owned(), 5678.0)]));
    assert_eq!(
        p_a.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
        expected
    );
    assert_eq!(
        p_b.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
        expected
    );

    let p_c = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        p_c.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
        expected
    );
    assert_eq!(legacy.mutation_count(), 0);
}

#[test]
fn migration_failed_deletion_survives_multi_fault_retries_and_reassignment() {
    // 1. 经锁失败、`.migration-pending.json` 阻塞与 `migration.json` 连续阻塞重试及重启，已删旧值绝不复活。
    {
        let dir = TempDir::new("spooky-mig-delete-multifault");
        let cache = TempDir::new("spooky-mig-delete-multifault-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let pending_path = dir.path().join(".migration-pending.json");
        let marker_path = dir.path().join(MIGRATION_FILE_NAME);

        let legacy = Arc::new(LegacySourceMock::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_double_dictionary(
            BranchArchivingEngine::LAST_CHECK_KEY,
            HashMap::from([("/repo".to_owned(), 1234.0)]),
        );
        legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
        legacy.reset_mutation_counter();

        let p_a = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        // 故障 1：目录锁阻塞期间删除。
        block_with_dir(&lock_path);
        p_a.remove_object(BranchArchivingEngine::LAST_CHECK_KEY);
        assert_eq!(
            p_a.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            None
        );
        unblock_dir(&lock_path);

        // 故障 2：`.migration-pending.json` 被同名目录阻塞导致补偿写失败，仍不得复活。
        block_with_dir(&pending_path);
        assert!(!p_a.flush_pending_writes());
        assert_eq!(
            p_a.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            None
        );
        unblock_dir(&pending_path);

        assert!(p_a.flush_pending_writes());

        // 重启后继续：旧值仍保持屏蔽。
        let p_restarted = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        assert_eq!(
            p_restarted.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            None
        );
        assert_eq!(p_restarted.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));

        // 故障 3：`migration.json` 被同名目录阻塞时 `migrate()` 失败；解除阻塞后成功完成且旧值不复活。
        block_with_dir(&marker_path);
        assert!(!p_restarted.migrate());
        assert_eq!(
            p_restarted.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            None
        );
        unblock_dir(&marker_path);

        assert!(p_restarted.migrate());
        assert_eq!(
            p_restarted.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            None
        );
        assert_eq!(p_restarted.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
        assert_eq!(legacy.mutation_count(), 0);
    }

    // 2. 删除后重新赋值可完整保留，且旧源始终零改动。
    {
        let dir = TempDir::new("spooky-mig-delete-reassign");
        let cache = TempDir::new("spooky-mig-delete-reassign-cache");
        let legacy = Arc::new(LegacySourceMock::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_double_dictionary(
            BranchArchivingEngine::LAST_CHECK_KEY,
            HashMap::from([("/repo".to_owned(), 1234.0)]),
        );
        legacy.reset_mutation_counter();

        let p_a = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        p_a.remove_object(BranchArchivingEngine::LAST_CHECK_KEY);
        assert_eq!(
            p_a.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            None
        );

        p_a.set_double_dictionary(
            BranchArchivingEngine::LAST_CHECK_KEY,
            HashMap::from([("/repo".to_owned(), 9999.0)]),
        );
        assert!(p_a.migrate());

        let p_c = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            p_c.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            Some(HashMap::from([("/repo".to_owned(), 9999.0)]))
        );
        assert_eq!(legacy.mutation_count(), 0);
    }
}

#[test]
fn reset_settings_failure_recovery_preserves_user_data() {
    let dir = TempDir::new("spooky-reset-recovery");
    let cache = TempDir::new("spooky-reset-recovery-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    p.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let _ = bm.add(EngineRepositoryLocation::local("/tmp/keep-bm"), None, None);

    let profiles = UserProfilesEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    profiles
        .save(UserProfile::new("Work", "Alice", "a@example.com", None))
        .expect("save profile");

    let buttons = CustomToolbarButtonEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let _ = buttons.save(CustomToolbarButton::default_new("Keep", "echo keep"));

    let secrets = Arc::new(InMemorySecretStore::new());
    let accounts = HostingAccountsEngine::new(
        Arc::clone(&p) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::new(HostingRuntime::new().expect("rt")),
        None,
        None,
    );
    let kept_acc = accounts
        .save_token(
            &HostingUser {
                username: "keep".to_owned(),
                name: None,
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_keep",
        )
        .expect("save kept account");

    ServerLocalLocation::store(
        &ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/Keep".to_owned(),
        },
        &EngineRepositoryLocation::remote("srv", "/keep"),
        p.as_ref(),
    );

    block_with_dir(&lock_path);
    assert!(!p.reset_settings());
    assert!(p.has_pending_writes());
    assert_eq!(p.bool(EngineSettingsKey::FETCH_PRUNE), None);
    unblock_dir(&lock_path);

    p.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
    assert!(p.has_pending_clear_decision());
    assert_eq!(p.retry_pending_clears(true), ClearRetryOutcome::Succeeded);
    assert!(!p.has_pending_writes());
    assert_eq!(p.bool(EngineSettingsKey::FETCH_PRUNE), None);
    assert_eq!(p.bool(EngineSettingsKey::COMMIT_SIGN_OFF), None);

    let p_restarted = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(p_restarted.bool(EngineSettingsKey::FETCH_PRUNE), None);
    assert_eq!(p_restarted.bool(EngineSettingsKey::COMMIT_SIGN_OFF), None);
    assert_eq!(
        BookmarkEngine::new(Arc::clone(&p_restarted) as Arc<dyn PersistencePort>, None)
            .items()
            .len(),
        1
    );
    assert_eq!(
        UserProfilesEngine::new(Arc::clone(&p_restarted) as Arc<dyn PersistencePort>, None)
            .profiles()
            .len(),
        1
    );
    assert_eq!(
        CustomToolbarButtonEngine::new(Arc::clone(&p_restarted) as Arc<dyn PersistencePort>, None)
            .buttons()
            .len(),
        1
    );
    assert_eq!(
        HostingAccountsEngine::new(
            Arc::clone(&p_restarted) as Arc<dyn PersistencePort>,
            secrets,
            Arc::new(HostingRuntime::new().expect("rt")),
            None,
            None,
        )
        .items(),
        vec![kept_acc]
    );
    assert_eq!(
        ServerLocalLocation::stored(
            &EngineRepositoryLocation::remote("srv", "/keep"),
            p_restarted.as_ref()
        ),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/Keep".to_owned(),
        }
    );
}

#[test]
fn clear_all_failure_recovery_cleans_all_buckets_and_archives() {
    for use_explicit_flush in [true, false] {
        let dir = TempDir::new("spooky-clear-all-recovery");
        let cache = TempDir::new("spooky-clear-all-recovery-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let legacy = Arc::new(LegacySourceMock::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
        let p = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            true,
        );
        assert!(p.is_migrated());

        // 写齐全部 7 个分桶与 `Activity/`、`Baselines/`、`Themes/`。
        p.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
        let _ = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None).add(
            EngineRepositoryLocation::local("/tmp/clear-bm"),
            None,
            None,
        );
        UserProfilesEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None)
            .save(UserProfile::new("T", "N", "n@x.com", None))
            .expect("save prof");
        let _ = CustomToolbarButtonEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None)
            .save(CustomToolbarButton::default_new("B", "true"));
        let _ = HostingAccountsEngine::new(
            Arc::clone(&p) as Arc<dyn PersistencePort>,
            Arc::new(InMemorySecretStore::new()),
            Arc::new(HostingRuntime::new().expect("rt")),
            None,
            None,
        )
        .save_token(
            &HostingUser {
                username: "u".to_owned(),
                name: None,
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "tok",
        );
        ServerLocalLocation::store(
            &ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/C".to_owned(),
            },
            &EngineRepositoryLocation::remote("srv", "/c"),
            p.as_ref(),
        );
        PullRequestServices::store(
            Some(HostingService::GitHub),
            &EngineRepositoryLocation::local("/tmp/clear-bm"),
            p.as_ref(),
        );

        let activity_dir = dir.path().join("Activity");
        let baselines_dir = dir.path().join("Baselines");
        let themes_dir = dir.path().join("Themes");
        fs::create_dir_all(&activity_dir).expect("create Activity");
        fs::create_dir_all(&baselines_dir).expect("create Baselines");
        fs::create_dir_all(&themes_dir).expect("create Themes");
        fs::write(activity_dir.join("ACT-1.json"), b"{}").expect("write activity json");
        fs::write(baselines_dir.join("BASE-1.json"), b"{}").expect("write baseline json");
        fs::write(themes_dir.join("Custom.spookytheme"), b"{}").expect("write theme");

        block_with_dir(&lock_path);
        assert!(!p.clear_all());
        assert!(p.has_pending_writes());
        unblock_dir(&lock_path);

        if use_explicit_flush {
            assert!(!p.flush_pending_writes());
            assert!(p.has_pending_clear_decision());
            assert_eq!(p.retry_pending_clears(false), ClearRetryOutcome::Succeeded);
        } else {
            p.set_bool(EngineSettingsKey::FETCH_PRUNE, false);
            assert!(p.has_pending_clear_decision());
            assert_eq!(p.retry_pending_clears(false), ClearRetryOutcome::Succeeded);
        }

        assert!(!p.has_pending_writes());
        assert_eq!(
            fs::read_dir(&activity_dir).expect("read Activity").count(),
            0
        );
        assert_eq!(
            fs::read_dir(&baselines_dir)
                .expect("read Baselines")
                .count(),
            0
        );
        assert!(themes_dir.join("Custom.spookytheme").exists());
        assert!(p.migration_marker_path().exists());

        for bucket in StorageBucket::ALL {
            assert!(!p.bucket_path(bucket).exists());
        }

        assert_eq!(p.bool(EngineSettingsKey::FETCH_PRUNE), None);
        assert_eq!(p.bool(EngineSettingsKey::COMMIT_SIGN_OFF), None);
    }
}

#[test]
fn clear_all_with_clear_persisted_and_worktrees_reset_isolates_late_tasks() {
    runtime::runtime().block_on(async {
        let dir = TempDir::new("spooky-late-bg-isolation");
        let cache = TempDir::new("spooky-late-bg-isolation-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let activity_dir = dir.path().join("Activity");
        let baselines_dir = dir.path().join("Baselines");
        let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

        let repo = EngineRepositoryLocation::local("/tmp/late-task-repo");
        let activities = Arc::new(ActivityEngine::new(
            Some(activity_dir.clone()),
            Some(baselines_dir.clone()),
            None,
        ));

        let mut remote_entry = ActivityEntry::new(
            ActivityKind::Remote,
            Some(repo.clone()),
            None,
            None,
            1_700_000_000.0,
        );
        remote_entry.id = generate_uuid_v4_upper();
        let entry_id = remote_entry.id.clone();
        activities.insert(remote_entry);
        activities.finish(&entry_id, ActivityStatus::Finished, Some(1_700_000_001.0));
        let _ = activities.changes(
            &repo,
            ActivityInventory::Branches,
            HashMap::from([("refs/heads/main".to_owned(), "deadbeef".to_owned())]),
        );
        assert!(fs::read_dir(&baselines_dir).expect("baselines dir").count() > 0);

        let reader_entered = Arc::new(Notify::new());
        let reader_release = Arc::new(Notify::new());
        let finished_notify = Arc::new(Notify::new());
        let finished_clone = Arc::clone(&finished_notify);

        let reader = Arc::new(NotifyWorktreeReader::new(
            Arc::clone(&reader_entered),
            Arc::clone(&reader_release),
            vec![Worktree {
                path: "/tmp/late-task-repo-wt".to_owned(),
                head: Some("deadbeef".to_owned()),
                branch: Some("refs/heads/feat".to_owned()),
                is_main: false,
                is_current: false,
                is_bare: false,
                lock_reason: None,
                prunable_reason: None,
            }],
        ));
        let worktrees = Arc::new(BookmarkWorktreesEngine::new(
            Arc::clone(&p) as Arc<dyn PersistencePort>,
            reader,
            None,
            Some(Arc::new(move |_| finished_clone.notify_one())),
        ));

        worktrees.load(vec![repo.clone()]);
        reader_entered.notified().await;

        // 即便 `clear_all()` 因锁阻塞暂时未能删掉磁盘归档，`clear_persisted()` 也必须立即清空内存并拦截迟到快照。
        block_with_dir(&lock_path);
        assert!(!p.clear_all());
        activities.clear_persisted();
        worktrees.reset();

        assert!(
            !activities
                .items()
                .iter()
                .any(|item| item.kind == ActivityKind::Remote)
        );
        assert!(activities.baselines_for(&repo).is_empty());

        unblock_dir(&lock_path);
        assert!(!p.flush_pending_writes());
        assert_eq!(p.retry_pending_clears(false), ClearRetryOutcome::Succeeded);

        reader_release.notify_one();
        finished_notify.notified().await;

        assert_eq!(worktrees.list_for(&repo), None);
        assert!(worktrees.lists().is_empty());
        assert_eq!(
            fs::read_dir(&baselines_dir)
                .expect("read baselines after clear")
                .count(),
            0
        );
        assert_eq!(
            fs::read_dir(&activity_dir)
                .expect("read activity after clear")
                .count(),
            0
        );
    });
}

#[test]
fn lazy_legacy_server_local_folders_migration_and_concurrent_store() {
    let dir = TempDir::new("spooky-legacy-folders-merge");
    let cache = TempDir::new("spooky-legacy-folders-merge-cache");

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    let legacy_a = EngineRepositoryLocation::remote("srv", "/legacy-a");
    let legacy_b = EngineRepositoryLocation::remote("srv", "/legacy-b");

    p_a.set_string_dictionary(
        ServerLocalLocation::LEGACY_KEY,
        HashMap::from([
            (legacy_a.display_path(), "/Volumes/LegacyA".to_owned()),
            (legacy_b.display_path(), "/Volumes/LegacyB".to_owned()),
        ]),
    );

    assert_eq!(
        ServerLocalLocation::stored(&legacy_a, p_a.as_ref()),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/LegacyA".to_owned(),
        }
    );

    ServerLocalLocation::store(
        &ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/NewB".to_owned(),
        },
        &legacy_b,
        p_b.as_ref(),
    );

    assert_eq!(
        ServerLocalLocation::stored(&legacy_b, p_a.as_ref()),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/NewB".to_owned(),
        }
    );
}

#[test]
fn fine_grained_dictionaries_and_collections_preserve_concurrent_entries() {
    let dir = TempDir::new("spooky-collections-merge");
    let cache = TempDir::new("spooky-collections-merge-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    let srv_p = EngineRepositoryLocation::remote("srv", "/p");
    let srv_q = EngineRepositoryLocation::remote("srv", "/q");
    let repo_1 = EngineRepositoryLocation::local("/tmp/repo-1");
    let repo_2 = EngineRepositoryLocation::local("/tmp/repo-2");

    let wt_a = BookmarkWorktreesEngine::new(
        Arc::clone(&p_a) as Arc<dyn PersistencePort>,
        noop_worktree_reader(),
        None,
        None,
    );
    let wt_b = BookmarkWorktreesEngine::new(
        Arc::clone(&p_b) as Arc<dyn PersistencePort>,
        noop_worktree_reader(),
        None,
        None,
    );

    block_with_dir(&lock_path);

    ServerLocalLocation::store(
        &ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/P".to_owned(),
        },
        &srv_p,
        p_a.as_ref(),
    );
    RemoteFetchTimesEngine::record("origin", &repo_1, 100.0, p_a.as_ref());
    RemoteFetchTimesEngine::record("origin", &repo_2, 200.0, p_a.as_ref());
    BranchArchivingEngine::record_check(&repo_1, p_a.as_ref(), 300.0);
    PullRequestServices::store(Some(HostingService::GitHub), &repo_1, p_a.as_ref());
    wt_a.set_expanded("BM-1", true);

    unblock_dir(&lock_path);

    ServerLocalLocation::store(
        &ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/Q".to_owned(),
        },
        &srv_q,
        p_b.as_ref(),
    );
    RemoteFetchTimesEngine::record("upstream", &repo_1, 150.0, p_b.as_ref());
    BranchArchivingEngine::record_check(&repo_2, p_b.as_ref(), 400.0);
    PullRequestServices::store(Some(HostingService::GitLab), &repo_2, p_b.as_ref());
    wt_b.set_expanded("BM-2", true);

    assert!(p_a.flush_pending_writes());

    let p_reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let wt_reloaded = BookmarkWorktreesEngine::new(
        Arc::clone(&p_reloaded) as Arc<dyn PersistencePort>,
        noop_worktree_reader(),
        None,
        None,
    );

    assert_eq!(
        ServerLocalLocation::stored(&srv_p, p_reloaded.as_ref()),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/P".to_owned(),
        }
    );
    assert_eq!(
        ServerLocalLocation::stored(&srv_q, p_reloaded.as_ref()),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/Q".to_owned(),
        }
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &repo_1, p_reloaded.as_ref()),
        Some(100.0)
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("upstream", &repo_1, p_reloaded.as_ref()),
        Some(150.0)
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &repo_2, p_reloaded.as_ref()),
        Some(200.0)
    );
    assert_eq!(
        p_reloaded.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
        Some(HashMap::from([
            (repo_1.display_path(), 300.0),
            (repo_2.display_path(), 400.0),
        ]))
    );
    assert_eq!(
        PullRequestServices::stored(&repo_1, p_reloaded.as_ref()),
        Some(HostingService::GitHub)
    );
    assert_eq!(
        PullRequestServices::stored(&repo_2, p_reloaded.as_ref()),
        Some(HostingService::GitLab)
    );
    assert!(wt_reloaded.is_expanded("BM-1"));
    assert!(wt_reloaded.is_expanded("BM-2"));
}

#[test]
fn host_alias_rename_and_concurrent_dictionary_writes_preserve_both_entries() {
    let dir = TempDir::new("spooky-rename-concurrent");
    let cache = TempDir::new("spooky-rename-concurrent-cache");
    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    let old_repo = EngineRepositoryLocation::remote("old-srv", "/app");
    let new_repo = EngineRepositoryLocation::remote("new-srv", "/app");
    let other_repo = EngineRepositoryLocation::remote("other-srv", "/lib");

    let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
    let _ = bm_a.add(old_repo.clone(), None, None);

    let secrets = Arc::new(InMemorySecretStore::new());
    secrets
        .set_password(
            "secret-pw",
            &format!("{}old-srv", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX),
            "git",
        )
        .expect("set remote secret");

    // 预置 `old-srv` 的全部 6 类字典条目。
    ServerLocalLocation::store(
        &ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/Old".to_owned(),
        },
        &old_repo,
        p_a.as_ref(),
    );
    p_a.set_string_dictionary_entry(
        HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
        &old_repo.display_path(),
        Some("/Volumes/LegacyOld".to_owned()),
    );
    p_a.set_integer_dictionary_entry(
        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        &old_repo.display_path(),
        Some(1),
    );
    RemoteFetchTimesEngine::record("origin", &old_repo, 500.0, p_a.as_ref());
    PullRequestServices::store(Some(HostingService::GitHub), &old_repo, p_a.as_ref());
    BranchArchivingEngine::record_check(&old_repo, p_a.as_ref(), 600.0);

    let start_barrier = Arc::new(std::sync::Barrier::new(2));
    let b_barrier = Arc::clone(&start_barrier);
    let p_b_clone = Arc::clone(&p_b);
    let other_for_b = other_repo.clone();

    let writer_b = thread::spawn(move || {
        b_barrier.wait();
        ServerLocalLocation::store(
            &ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/Other".to_owned(),
            },
            &other_for_b,
            p_b_clone.as_ref(),
        );
        p_b_clone.set_string_dictionary_entry(
            HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
            &other_for_b.display_path(),
            Some("/Volumes/LegacyOther".to_owned()),
        );
        p_b_clone.set_integer_dictionary_entry(
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            &other_for_b.display_path(),
            Some(2),
        );
        RemoteFetchTimesEngine::record("origin", &other_for_b, 700.0, p_b_clone.as_ref());
        PullRequestServices::store(
            Some(HostingService::GitLab),
            &other_for_b,
            p_b_clone.as_ref(),
        );
        BranchArchivingEngine::record_check(&other_for_b, p_b_clone.as_ref(), 800.0);
    });

    start_barrier.wait();
    HostAliasRecordsEngine::rename("old-srv", "new-srv", &bm_a, p_a.as_ref(), secrets.as_ref());
    writer_b.join().expect("join B writer");

    let p_final = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        ServerLocalLocation::stored(&new_repo, p_final.as_ref()),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/Old".to_owned(),
        }
    );
    assert_eq!(
        ServerLocalLocation::stored(&other_repo, p_final.as_ref()),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/Other".to_owned(),
        }
    );
    assert_eq!(
        p_final
            .string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY)
            .as_ref()
            .and_then(|map| map.get(&new_repo.display_path()))
            .map(String::as_str),
        Some("/Volumes/LegacyOld")
    );
    assert_eq!(
        p_final
            .string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY)
            .as_ref()
            .and_then(|map| map.get(&other_repo.display_path()))
            .map(String::as_str),
        Some("/Volumes/LegacyOther")
    );
    assert_eq!(
        p_final
            .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
            .as_ref()
            .and_then(|map| map.get(&new_repo.display_path()))
            .copied(),
        Some(1)
    );
    assert_eq!(
        p_final
            .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
            .as_ref()
            .and_then(|map| map.get(&other_repo.display_path()))
            .copied(),
        Some(2)
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &new_repo, p_final.as_ref()),
        Some(500.0)
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &other_repo, p_final.as_ref()),
        Some(700.0)
    );
    assert_eq!(
        PullRequestServices::stored(&new_repo, p_final.as_ref()),
        Some(HostingService::GitHub)
    );
    assert_eq!(
        PullRequestServices::stored(&other_repo, p_final.as_ref()),
        Some(HostingService::GitLab)
    );
    assert_eq!(
        p_final
            .double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY)
            .as_ref()
            .and_then(|map| map.get(&new_repo.display_path()))
            .copied(),
        Some(600.0)
    );
    assert_eq!(
        p_final
            .double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY)
            .as_ref()
            .and_then(|map| map.get(&other_repo.display_path()))
            .copied(),
        Some(800.0)
    );
    assert_eq!(
        secrets
            .password(
                &format!("{}new-srv", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX),
                "git"
            )
            .as_deref(),
        Some("secret-pw")
    );
}

#[test]
fn pending_collection_op_followed_by_overwrite_remove_and_rename_preserves_disk_base() {
    // 1. 锁阻塞期间先执行 `PendingCollectionOps` 再整键覆写，解锁后重放验证新状态生效且旧磁盘值不复活。
    {
        let dir = TempDir::new("spooky-pending-base-overwrite");
        let cache = TempDir::new("spooky-pending-base-overwrite-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

        let dict_key = "testOverwriteDict";
        p.set_string_dictionary(
            dict_key,
            HashMap::from([
                ("keep".to_owned(), "1".to_owned()),
                ("drop".to_owned(), "2".to_owned()),
            ]),
        );

        block_with_dir(&lock_path);
        p.set_string_dictionary_entry(dict_key, "added", Some("3".to_owned()));
        p.set_string_dictionary(
            dict_key,
            HashMap::from([("final".to_owned(), "9".to_owned())]),
        );
        assert!(p.has_pending_writes());
        unblock_dir(&lock_path);

        assert!(p.flush_pending_writes());
        assert!(!p.has_pending_writes());

        let reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            reloaded.string_dictionary(dict_key),
            Some(HashMap::from([("final".to_owned(), "9".to_owned())]))
        );
    }

    // 2. 锁阻塞期间先执行 `PendingCollectionOps` 再 `remove_object`，解锁后整键删除成功且旧磁盘值不复活。
    {
        let dir = TempDir::new("spooky-pending-base-remove");
        let cache = TempDir::new("spooky-pending-base-remove-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

        let repo = EngineRepositoryLocation::local("/tmp/remove-after-op");
        PullRequestServices::store(Some(HostingService::GitHub), &repo, p.as_ref());

        block_with_dir(&lock_path);
        p.set_string_dictionary_entry(PullRequestServices::KEY, "extra", Some("gitlab".to_owned()));
        p.remove_object(PullRequestServices::KEY);
        assert!(p.has_pending_writes());
        unblock_dir(&lock_path);

        assert!(p.flush_pending_writes());
        let reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(reloaded.string_dictionary(PullRequestServices::KEY), None);
    }

    // 3. 锁阻塞期间先单项更新 `ServerLocalLocation`，再执行 `HostAliasRecordsEngine::rename`，
    //    以及并发冲突时准确检测不覆盖他例新写。
    {
        let dir = TempDir::new("spooky-pending-base-rename");
        let cache = TempDir::new("spooky-pending-base-rename-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

        let old_repo = EngineRepositoryLocation::remote("old-srv", "/app");
        let new_repo = EngineRepositoryLocation::remote("new-srv", "/app");
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        let _ = bm_a.add(old_repo.clone(), None, None);

        ServerLocalLocation::store(
            &ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/DiskInitial".to_owned(),
            },
            &old_repo,
            p_a.as_ref(),
        );

        let secrets = Arc::new(InMemorySecretStore::new());

        block_with_dir(&lock_path);
        ServerLocalLocation::store(
            &ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/QueuedLocal".to_owned(),
            },
            &old_repo,
            p_a.as_ref(),
        );
        let outcome = HostAliasRecordsEngine::rename(
            "old-srv",
            "new-srv",
            &bm_a,
            p_a.as_ref(),
            secrets.as_ref(),
        );
        assert_eq!(
            outcome,
            crate::engine::host_aliases::HostAliasMigrationOutcome::QueuedPending
        );
        unblock_dir(&lock_path);

        // 普通冲刷只落盘已排队写入（书签与原位置本地配置），不越权推进主机别名迁移剩余步骤。
        assert!(p_a.flush_pending_writes());
        let pending = HostAliasRecordsEngine::pending_migrations(p_a.as_ref());
        assert_eq!(pending.len(), 1);
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm_a, p_a.as_ref(), secrets.as_ref()),
            crate::engine::host_aliases::HostAliasMigrationOutcome::Persisted
        );

        let reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            ServerLocalLocation::stored(&new_repo, reloaded.as_ref()),
            ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/QueuedLocal".to_owned(),
            }
        );
        assert_eq!(
            ServerLocalLocation::stored(&old_repo, reloaded.as_ref()),
            ServerLocalLocation::Automatic
        );

        // 对照验证：若阻塞期间实例 B 已改动该键，冲刷时仍能识别真实基线冲突而不覆盖 B。
        block_with_dir(&lock_path);
        ServerLocalLocation::store(
            &ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/StaleAfterOp".to_owned(),
            },
            &new_repo,
            p_a.as_ref(),
        );
        p_a.remove_object(ServerLocalLocation::KEY);
        unblock_dir(&lock_path);

        ServerLocalLocation::store(
            &ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/WinnerB".to_owned(),
            },
            &new_repo,
            p_b.as_ref(),
        );

        assert!(p_a.flush_pending_writes());
        assert_eq!(
            ServerLocalLocation::stored(&new_repo, p_b.as_ref()),
            ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/WinnerB".to_owned(),
            }
        );
    }
}

#[test]
fn unmigrated_lock_blocked_write_then_remove_and_take_empty_prevent_legacy_resurrection() {
    // 1. 未迁移锁阻塞期间先写后删，解锁并迁移后旧源记录绝不复活。
    {
        let dir = TempDir::new("spooky-unmig-write-remove");
        let cache = TempDir::new("spooky-unmig-write-remove-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(LegacySourceMock::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_string(
            EngineSettingsKey::PUSH_SUBMODULE_MODE,
            "on-demand".to_owned(),
        );
        legacy.reset_mutation_counter();

        let p = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        block_with_dir(&lock_path);
        p.set_string(EngineSettingsKey::PUSH_SUBMODULE_MODE, "check".to_owned());
        p.remove_object(EngineSettingsKey::PUSH_SUBMODULE_MODE);
        assert_eq!(p.string(EngineSettingsKey::PUSH_SUBMODULE_MODE), None);
        unblock_dir(&lock_path);

        assert!(p.flush_pending_writes());
        assert!(p.migrate());

        let reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            reloaded.string(EngineSettingsKey::PUSH_SUBMODULE_MODE),
            None
        );
        assert_eq!(legacy.mutation_count(), 0);
    }

    // 2. 未迁移锁阻塞期间对旧源唯一字典项先更新再 `take_string_dictionary_entry` 取空最后一项，
    //    解锁迁移后旧源条目绝不复活。
    {
        let dir = TempDir::new("spooky-unmig-take-empty");
        let cache = TempDir::new("spooky-unmig-take-empty-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(LegacySourceMock::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_string_dictionary(
            HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
            HashMap::from([("srv:/repo".to_owned(), "/Volumes/OldFolder".to_owned())]),
        );
        legacy.reset_mutation_counter();

        let p = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        block_with_dir(&lock_path);
        p.set_string_dictionary_entry(
            HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
            "srv:/repo",
            Some("/Volumes/QueuedFolder".to_owned()),
        );
        let taken = p.take_string_dictionary_entry(
            HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
            "srv:/repo",
        );
        assert_eq!(taken.as_deref(), Some("/Volumes/QueuedFolder"));
        assert_eq!(
            p.string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY),
            None
        );
        unblock_dir(&lock_path);

        assert!(p.flush_pending_writes());
        assert!(p.migrate());

        let reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        assert_eq!(
            reloaded.string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY),
            None
        );
        assert_eq!(legacy.mutation_count(), 0);
    }
}

#[test]
fn corrupted_migration_marker_allows_intact_buckets_and_clear_all_blocks_legacy_reimport() {
    // 1. `migration.json` 损坏不可读但 `hosting-accounts.json` 完好时，`HostingAccountsEngine` 仍可读出已有账号。
    {
        let dir = TempDir::new("spooky-corrupted-marker-intact-bucket");
        let cache = TempDir::new("spooky-corrupted-marker-intact-bucket-cache");

        let p_seed = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let secrets = Arc::new(InMemorySecretStore::new());
        let rt = Arc::new(HostingRuntime::new().expect("hosting runtime"));
        let accounts_seed = HostingAccountsEngine::new(
            Arc::clone(&p_seed) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&rt),
            None,
            None,
        );
        let saved = accounts_seed
            .save_token(
                &HostingUser {
                    username: "octocat".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_intact",
            )
            .expect("save account");

        // 破坏 `migration.json` 并在带旧源兜底的实例上重开。
        fs::write(dir.path().join(MIGRATION_FILE_NAME), b"{corrupted").expect("corrupt marker");
        let legacy = Arc::new(LegacySourceMock::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_data("otherMissingKey", b"legacy_bytes".to_vec());

        let p_reopened = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(legacy),
            false,
        );

        assert!(matches!(
            p_reopened.data_load_state(HostingAccountsEngine::KEY),
            DataLoadState::Bytes(_)
        ));
        assert_eq!(
            p_reopened.data_load_state("otherMissingKey"),
            DataLoadState::Unusable
        );

        let accounts_reopened = HostingAccountsEngine::new(
            Arc::clone(&p_reopened) as Arc<dyn PersistencePort>,
            secrets,
            rt,
            None,
            None,
        );
        assert_eq!(accounts_reopened.items(), vec![saved]);
    }

    // 2. 未迁移态执行 `clear_all()` 成功清理后应写出 `migration.json`，重启后旧源不会重新迁入。
    {
        let dir = TempDir::new("spooky-unmigrated-clear-all");
        let cache = TempDir::new("spooky-unmigrated-clear-all-cache");

        let legacy = Arc::new(LegacySourceMock::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
        legacy.set_data(
            UserProfilesEngine::KEY,
            serde_json::to_vec(&vec![UserProfile::new(
                "Legacy",
                "Alice",
                "alice@example.com",
                None,
            )])
            .expect("serialize profile"),
        );
        legacy.reset_mutation_counter();

        let p = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        assert!(!p.is_migrated());
        assert!(p.clear_all());
        assert!(p.is_migrated());
        assert!(p.migration_marker_path().exists());

        // 重启后宿主机旧源依旧存在，但不得再迁入新存储。
        let p_restarted = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            true,
        );
        assert_eq!(p_restarted.bool(EngineSettingsKey::FETCH_PRUNE), None);
        assert_eq!(
            UserProfilesEngine::new(p_restarted, None).profiles(),
            Vec::new()
        );
        assert_eq!(legacy.mutation_count(), 0);
    }
}

#[test]
fn collection_engines_empty_startup_and_reload_corruption_protection() {
    // 1. 全新不存在目录上启动集合引擎，绝不预建目录或 `.storage.lock`。
    let uncreated = TempDir::uncreated("spooky-collection-uncreated");
    let caches = TempDir::uncreated("spooky-collection-uncreated-cache");
    let p_empty = FilePersistence::new(uncreated.path().to_path_buf(), caches.path().to_path_buf());

    let bm_empty = BookmarkEngine::new(Arc::clone(&p_empty) as Arc<dyn PersistencePort>, None);
    let profiles_empty =
        UserProfilesEngine::new(Arc::clone(&p_empty) as Arc<dyn PersistencePort>, None);
    let buttons_empty =
        CustomToolbarButtonEngine::new(Arc::clone(&p_empty) as Arc<dyn PersistencePort>, None);

    assert!(bm_empty.items().is_empty());
    assert!(profiles_empty.profiles().is_empty());
    assert!(buttons_empty.buttons().is_empty());
    assert!(!uncreated.path().exists());
    assert!(!uncreated.path().join(STORAGE_LOCK_FILE_NAME).exists());

    // 2. 分桶损坏时 `reload()` 保留内存列表；正常 `clear_all()` 变为 `Missing` 后 `reload()` 清空。
    let dir = TempDir::new("spooky-collection-reload-protect");
    let cache = TempDir::new("spooky-collection-reload-protect-cache");
    let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let profiles = UserProfilesEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let buttons = CustomToolbarButtonEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);

    let _ = bm.add(EngineRepositoryLocation::local("/tmp/keep-bm"), None, None);
    let saved_profile = profiles
        .save(UserProfile::new("Work", "Alice", "a@example.com", None))
        .expect("save profile")
        .profile;
    let saved_button = CustomToolbarButton::default_new("Run", "echo run");
    let _ = buttons.save(saved_button.clone());

    fs::write(p.bucket_path(StorageBucket::Bookmarks), b"{broken").expect("corrupt bm");
    fs::write(p.bucket_path(StorageBucket::UserProfiles), b"{broken").expect("corrupt prof");
    fs::write(p.bucket_path(StorageBucket::ToolbarButtons), b"{broken").expect("corrupt btn");

    bm.reload();
    assert_eq!(bm.items().len(), 1);
    assert_eq!(profiles.reload(), vec![saved_profile]);
    assert_eq!(buttons.reload(), vec![saved_button]);

    assert!(p.clear_all());
    bm.reload();
    assert!(bm.items().is_empty());
    assert!(profiles.reload().is_empty());
    assert!(buttons.reload().is_empty());
}

#[test]
fn cross_process_storage_lock_worker() {
    let Some(mode) = std::env::var_os(SUBPROCESS_MODE_ENV) else {
        return;
    };

    let support_dir = PathBuf::from(
        std::env::var_os(SUBPROCESS_DIR_ENV).expect("subprocess support dir env must be set"),
    );
    let caches_dir = PathBuf::from(
        std::env::var_os(SUBPROCESS_CACHE_ENV).expect("subprocess cache dir env must be set"),
    );

    match mode.to_string_lossy().as_ref() {
        "hold_lock" => {
            fs::create_dir_all(&support_dir).expect("create support dir");
            let lock_path = support_dir.join(STORAGE_LOCK_FILE_NAME);
            let lock_file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)
                .expect("open lock file");
            lock_file.lock().expect("acquire OS file lock in child");

            let mut values = BTreeMap::new();
            values.insert(
                EngineSettingsKey::COMMIT_SIGN_OFF.to_owned(),
                PersistedValue::Bool(true),
            );
            let bytes = encode_persisted_bucket(&values).expect("encode settings bucket");
            atomic_write_storage_file(
                &support_dir.join(StorageBucket::Settings.file_name()),
                &bytes,
            )
            .expect("write child settings");

            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "SPOOKY_SIGNAL:LOCKED").expect("signal LOCKED");
            stdout.flush().expect("flush LOCKED");

            let mut line = String::new();
            let mut stdin = BufReader::new(std::io::stdin());
            stdin.read_line(&mut line).expect("wait for RELEASE");
            assert_eq!(line.trim(), "RELEASE");

            lock_file.unlock().expect("unlock OS file lock in child");
        }

        "concurrent_writes" => {
            let persistence = FilePersistence::new(support_dir, caches_dir);
            let bookmarks =
                BookmarkEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>, None);

            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "SPOOKY_SIGNAL:READY").expect("signal READY");
            stdout.flush().expect("flush READY");

            let mut line = String::new();
            let mut stdin = BufReader::new(std::io::stdin());
            stdin.read_line(&mut line).expect("wait for GO");
            assert_eq!(line.trim(), "GO");

            for idx in 0..6 {
                persistence.set_bool(&format!("childBool{idx}"), idx % 2 == 0);
                persistence.set_integer(&format!("childInt{idx}"), idx * 10 + 1);
            }

            for idx in 0..4 {
                let _ = bookmarks.add(
                    EngineRepositoryLocation::local(format!("/tmp/child-repo-{idx}")),
                    None,
                    None,
                );
                ServerLocalLocation::store(
                    &ServerLocalLocation::ChosenFolder {
                        folder: format!("/Volumes/Child{idx}"),
                    },
                    &EngineRepositoryLocation::remote("child-srv", format!("/r{idx}")),
                    persistence.as_ref(),
                );
            }
        }

        other => panic!("unexpected subprocess mode: {other}"),
    }
}

/// 从子进程标准输出逐行读取直到收到指定握手信号，跳过测试框架前缀输出。
fn wait_for_child_signal(reader: &mut BufReader<std::process::ChildStdout>, expected: &str) {
    let mut seen = Vec::new();

    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read child stdout line");

        if read == 0 {
            panic!("child exited before emitting {expected}; stdout lines: {seen:?}");
        }

        let trimmed = line.trim();

        if trimmed == expected {
            return;
        }

        seen.push(trimmed.to_owned());
    }
}

#[test]
fn cross_process_os_file_lock_mutual_exclusion() {
    let exe = std::env::current_exe().expect("locate current test executable");
    let dir = TempDir::new("spooky-os-lock-excl");
    let cache = TempDir::new("spooky-os-lock-excl-cache");
    let parent_persistence =
        FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    let mut child = Command::new(&exe)
        .arg("--exact")
        .arg("engine::file_persistence::consistency_tests::cross_process_storage_lock_worker")
        .arg("--nocapture")
        .env(SUBPROCESS_MODE_ENV, "hold_lock")
        .env(SUBPROCESS_DIR_ENV, dir.path())
        .env(SUBPROCESS_CACHE_ENV, cache.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn hold_lock child");

    let mut child_stdout = BufReader::new(child.stdout.take().expect("child stdout"));
    let mut child_stdin = child.stdin.take().expect("child stdin");

    wait_for_child_signal(&mut child_stdout, "SPOOKY_SIGNAL:LOCKED");

    // 直接使用非阻塞 OS 文件锁探测确认锁确由子进程持有。
    let probe_file: File = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.path().join(STORAGE_LOCK_FILE_NAME))
        .expect("open probe lock file");
    assert!(matches!(
        probe_file.try_lock(),
        Err(TryLockError::WouldBlock)
    ));
    drop(probe_file);

    // 父进程写入线程在子进程释放锁前阻塞于 OS 文件锁。
    let (done_tx, done_rx) = mpsc::channel();
    let parent_clone = Arc::clone(&parent_persistence);
    let writer = thread::spawn(move || {
        parent_clone.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
        done_tx.send(()).expect("notify parent write done");
    });

    assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

    writeln!(child_stdin, "RELEASE").expect("send RELEASE");
    child_stdin.flush().expect("flush RELEASE");
    drop(child_stdin);

    let status = child.wait().expect("wait child exit");
    assert!(status.success());
    done_rx
        .recv()
        .expect("parent write must complete after release");
    writer.join().expect("join parent writer");

    let reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        reloaded.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        Some(true)
    );
    assert_eq!(reloaded.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
}

#[test]
fn cross_process_concurrent_writes_leave_no_tmp_or_corruption() {
    let exe = std::env::current_exe().expect("locate current test executable");
    let dir = TempDir::new("spooky-os-lock-concurrent");
    let cache = TempDir::new("spooky-os-lock-concurrent-cache");
    let parent_persistence =
        FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let parent_bookmarks = BookmarkEngine::new(
        Arc::clone(&parent_persistence) as Arc<dyn PersistencePort>,
        None,
    );

    let mut child = Command::new(&exe)
        .arg("--exact")
        .arg("engine::file_persistence::consistency_tests::cross_process_storage_lock_worker")
        .arg("--nocapture")
        .env(SUBPROCESS_MODE_ENV, "concurrent_writes")
        .env(SUBPROCESS_DIR_ENV, dir.path())
        .env(SUBPROCESS_CACHE_ENV, cache.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn concurrent_writes child");

    let mut child_stdout = BufReader::new(child.stdout.take().expect("child stdout"));
    let mut child_stdin = child.stdin.take().expect("child stdin");

    wait_for_child_signal(&mut child_stdout, "SPOOKY_SIGNAL:READY");

    writeln!(child_stdin, "GO").expect("send GO");
    child_stdin.flush().expect("flush GO");
    drop(child_stdin);

    for idx in 0..6 {
        parent_persistence.set_bool(&format!("parentBool{idx}"), idx % 2 == 1);
        parent_persistence.set_integer(&format!("parentInt{idx}"), idx * 100 + 7);
    }

    for idx in 0..4 {
        let _ = parent_bookmarks.add(
            EngineRepositoryLocation::local(format!("/tmp/parent-repo-{idx}")),
            None,
            None,
        );
        ServerLocalLocation::store(
            &ServerLocalLocation::ChosenFolder {
                folder: format!("/Volumes/Parent{idx}"),
            },
            &EngineRepositoryLocation::remote("parent-srv", format!("/r{idx}")),
            parent_persistence.as_ref(),
        );
    }

    let status = child.wait().expect("wait concurrent child");
    assert!(status.success());

    let reloaded = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reloaded_bm = BookmarkEngine::new(Arc::clone(&reloaded) as Arc<dyn PersistencePort>, None);

    for idx in 0..6 {
        assert_eq!(
            reloaded.bool(&format!("parentBool{idx}")),
            Some(idx % 2 == 1)
        );
        assert_eq!(
            reloaded.integer(&format!("parentInt{idx}")),
            Some(idx * 100 + 7)
        );
        assert_eq!(
            reloaded.bool(&format!("childBool{idx}")),
            Some(idx % 2 == 0)
        );
        assert_eq!(
            reloaded.integer(&format!("childInt{idx}")),
            Some(idx * 10 + 1)
        );
    }

    let bm_locations: Vec<_> = reloaded_bm
        .items()
        .into_iter()
        .filter_map(|item| item.location)
        .collect();
    assert_eq!(bm_locations.len(), 8);

    for idx in 0..4 {
        assert!(
            bm_locations.contains(&EngineRepositoryLocation::local(format!(
                "/tmp/parent-repo-{idx}"
            )))
        );
        assert!(
            bm_locations.contains(&EngineRepositoryLocation::local(format!(
                "/tmp/child-repo-{idx}"
            )))
        );
        assert_eq!(
            ServerLocalLocation::stored(
                &EngineRepositoryLocation::remote("parent-srv", format!("/r{idx}")),
                reloaded.as_ref(),
            ),
            ServerLocalLocation::ChosenFolder {
                folder: format!("/Volumes/Parent{idx}"),
            }
        );
        assert_eq!(
            ServerLocalLocation::stored(
                &EngineRepositoryLocation::remote("child-srv", format!("/r{idx}")),
                reloaded.as_ref(),
            ),
            ServerLocalLocation::ChosenFolder {
                folder: format!("/Volumes/Child{idx}"),
            }
        );
    }

    for entry in fs::read_dir(dir.path()).expect("read support dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        assert!(
            !name_str.ends_with(".tmp"),
            "unexpected leftover temp file: {name_str}"
        );

        if name_str.ends_with(".json") {
            let bytes = fs::read(entry.path()).expect("read json file");
            decode_bucket_persisted(&bytes).expect("every json bucket must decode cleanly");
        }
    }
}

#[test]
fn unmigrated_clear_all_under_lock_and_marker_fault_blocks_legacy_resurrection_after_flush() {
    // 1. 目录锁阻塞期间调用 `clear_all()`，恢复后执行 `flush_pending_writes()` 并携带旧源重启，旧源绝不复活。
    {
        let dir = TempDir::new("spooky-clear-unmigrated-lock");
        let cache = TempDir::new("spooky-clear-unmigrated-lock-cache");
        let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(LegacySourceMock::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
        legacy.set_string(
            crate::engine::ThemeEngine::DARK_KEY,
            "legacy-theme".to_owned(),
        );
        legacy.reset_mutation_counter();

        let p_a = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        block_with_dir(&lock_path);
        assert!(!p_a.clear_all());
        assert!(p_a.has_pending_writes());
        unblock_dir(&lock_path);

        assert!(!p_a.flush_pending_writes());
        assert_eq!(
            p_a.retry_pending_clears(false),
            ClearRetryOutcome::Succeeded
        );
        assert!(!p_a.has_pending_writes());
        assert!(p_a.is_migrated());
        assert!(dir.path().join(MIGRATION_FILE_NAME).is_file());

        let restarted = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            true,
        );
        assert_eq!(restarted.bool(EngineSettingsKey::FETCH_PRUNE), None);
        assert_eq!(restarted.string(crate::engine::ThemeEngine::DARK_KEY), None);
        assert_eq!(legacy.mutation_count(), 0);
    }

    // 2. 持锁阶段仅 `migration.json` 写出失败时也保留 `pending_migration_marker_write`，冲刷后同样阻断旧源复活。
    {
        let dir = TempDir::new("spooky-clear-unmigrated-marker-fault");
        let cache = TempDir::new("spooky-clear-unmigrated-marker-fault-cache");
        let marker_path = dir.path().join(MIGRATION_FILE_NAME);

        let legacy = Arc::new(LegacySourceMock::new(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
        ));
        legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
        legacy.reset_mutation_counter();

        let p_b = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        block_with_dir(&marker_path);
        assert!(!p_b.clear_all());
        assert!(p_b.has_pending_writes());
        unblock_dir(&marker_path);

        assert!(!p_b.flush_pending_writes());
        assert_eq!(
            p_b.retry_pending_clears(false),
            ClearRetryOutcome::Succeeded
        );
        assert!(!p_b.has_pending_writes());

        let restarted = FilePersistence::with_legacy_fallback(
            dir.path().to_path_buf(),
            cache.path().to_path_buf(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            true,
        );
        assert_eq!(restarted.bool(EngineSettingsKey::FETCH_PRUNE), None);
    }
}

#[test]
fn v1_to_v2_migration_flushes_pending_settings_write_and_aborts_if_settings_remain_pending() {
    let dir = TempDir::new("spooky-v1-v2-pending-settings");
    let cache = TempDir::new("spooky-v1-v2-pending-settings-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
    let settings_path = dir.path().join(StorageBucket::Settings.file_name());

    fs::write(
        dir.path().join(MIGRATION_FILE_NAME),
        br#"{"schemaVersion": 1, "completedVersion": 1}"#,
    )
    .expect("write v1 marker");

    let legacy = Arc::new(LegacySourceMock::new(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
    ));
    legacy.set_string("workingCopyDoubleClickAction", "openDiff".to_owned());
    legacy.reset_mutation_counter();

    let p_v1 = FilePersistence::with_legacy_fallback(
        dir.path().to_path_buf(),
        cache.path().to_path_buf(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );

    // 锁阻塞期间在 `v1` 实例写入设置键，产生 `Settings` 分桶本地挂起队列。
    block_with_dir(&lock_path);
    p_v1.set_bool(EngineSettingsKey::FETCH_PRUNE, true);
    assert_eq!(p_v1.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
    unblock_dir(&lock_path);

    // 若 `settings.json` 本身写盘受阻，升级必须在入口安全中止，既不丢弃挂起写入也不误推进到 v2。
    block_with_dir(&settings_path);
    assert!(!p_v1.migrate());
    assert!(!p_v1.is_migrated());
    assert_eq!(p_v1.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
    unblock_dir(&settings_path);

    // 故障解除后 `migrate()` 先把 `fetchPrune` 冲刷落盘，再完成 `workingCopyDoubleClickAction` v2 回填与标记升级。
    assert!(p_v1.migrate());
    assert!(p_v1.is_migrated());
    assert_eq!(p_v1.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
    assert_eq!(
        p_v1.string("workingCopyDoubleClickAction").as_deref(),
        Some("openDiff")
    );

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(reopened.bool(EngineSettingsKey::FETCH_PRUNE), Some(true));
    assert_eq!(
        reopened.string("workingCopyDoubleClickAction").as_deref(),
        Some("openDiff")
    );
    assert_eq!(legacy.mutation_count(), 0);
}
