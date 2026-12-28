//! 跨平台文件持久化、原子落盘、单文件损坏恢复、存量迁移与重置清空的全套单元测试。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::engine::bookmarks::{Bookmark, BookmarkEngine};
use crate::engine::credentials::{
    PullRequestAssociation, PullRequestAssociations, PullRequestServices,
};
use crate::engine::host_aliases::HostAliasRecordsEngine;
use crate::engine::hosting_accounts::{HostingAccount, HostingAccountsEngine};
use crate::engine::mount_state::ServerLocalLocation;
use crate::engine::ports::{
    CoreEngineEvent, InMemoryPersistence, InMemorySecretStore, PersistencePort,
};
use crate::engine::profiles::{UserProfile, UserProfilesEngine};
use crate::engine::settings::{EngineSettings, EngineSettingsKey, ServerConfirmationKind};
use crate::engine::storage::{BranchArchivingEngine, RemoteFetchTimesEngine};
use crate::engine::themes::ThemeEngine;
use crate::engine::toolbar::{CustomToolbarButton, CustomToolbarButtonEngine};
use crate::engine::wire::{EngineRepositoryLocation, generate_uuid_v4_upper};
use crate::engine::{CoreEngine, CoreEngineOptions};
use crate::foundation::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink, SpookyTracingSubscriber,
};
use crate::history::MergeDiffMode;
use crate::hosting::{HostingAuthentication, HostingInstance, HostingService, HostingUser};
use crate::sync::SubmodulePushMode;

use super::paths::{StoragePlatform, resolve_storage_directories_for};
use super::wire::{
    STORAGE_LOCK_FILE_NAME, STORAGE_SCHEMA_VERSION, StorageBucket, decode_bucket_persisted,
};
use super::{FilePersistence, MIGRATION_FILE_NAME};

/// 测试结束后自动清理的隔离临时目录。
struct TempDir {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempDir {
    /// 在系统临时目录下创建唯一隔离目录。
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
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 单条捕获到的结构化诊断记录。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CapturedDiagnostic {
    /// 诊断类别。
    category: String,

    /// 诊断级别。
    level: DiagnosticLevel,

    /// 消息文本。
    message: String,

    /// 附带字段列表。
    fields: Vec<DiagnosticEntry>,
}

/// 测试专用内存诊断捕获器。
#[derive(Default)]
struct MemoryDiagnosticsSink {
    /// 已记录的诊断列表。
    records: Mutex<Vec<CapturedDiagnostic>>,
}

impl MemoryDiagnosticsSink {
    /// 拷贝当前全部诊断记录。
    fn snapshot(&self) -> Vec<CapturedDiagnostic> {
        self.records
            .lock()
            .expect("diagnostics lock poisoned")
            .clone()
    }
}

impl DiagnosticsSink for MemoryDiagnosticsSink {
    fn log(
        &self,
        category: &str,
        level: DiagnosticLevel,
        message: &str,
        fields: &[DiagnosticEntry],
    ) {
        self.records
            .lock()
            .expect("diagnostics lock poisoned")
            .push(CapturedDiagnostic {
                category: category.to_owned(),
                level,
                message: message.to_owned(),
                fields: fields.to_vec(),
            });
    }
}

/// 包装内存持久化端口并统计任何写入或删除调用的存量测试替身。
struct LegacyMockPersistence {
    /// 底层内存存储。
    inner: InMemoryPersistence,

    /// 记录测试启动计数后发生的写入或删除次数。
    mutation_count: AtomicUsize,
}

impl LegacyMockPersistence {
    /// 创建空白存量模拟存储。
    fn new(support_dir: PathBuf, caches_dir: PathBuf) -> Self {
        Self {
            inner: InMemoryPersistence::new(support_dir, caches_dir),
            mutation_count: AtomicUsize::new(0),
        }
    }

    /// 复位写入计数器，用于准备完测试夹具后验证迁移期间零写入。
    fn reset_mutation_counter(&self) {
        self.mutation_count.store(0, Ordering::SeqCst);
    }

    /// 返回自上次复位以来发生的写入或删除次数。
    fn mutation_count(&self) -> usize {
        self.mutation_count.load(Ordering::SeqCst)
    }
}

impl PersistencePort for LegacyMockPersistence {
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

/// 空工作树读取器，供测试装配 `CoreEngine`。
struct TestWorktreeReader;

impl crate::engine::bookmarks::WorktreeReader for TestWorktreeReader {
    fn list_worktrees(
        &self,
        _location: EngineRepositoryLocation,
        _allows_interaction: bool,
        _cancel: crate::runtime::CancelToken,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<Vec<crate::references::worktrees::Worktree>, String>,
                > + Send,
        >,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// 统计目录下残余 `.tmp` 隐藏文件数量。
fn count_temp_files(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };

    entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".tmp"))
        })
        .count()
}

#[test]
fn resolves_storage_directories_across_macos_windows_and_linux() {
    // 1. macOS 常规 HOME 与 fallback_home。
    let mac = resolve_storage_directories_for(
        StoragePlatform::MacOs,
        |key| (key == "HOME").then(|| "/Users/alice".to_owned()),
        None,
    );
    assert_eq!(
        mac.application_support,
        PathBuf::from("/Users/alice")
            .join("Library")
            .join("Application Support")
            .join("Spooky")
    );
    assert_eq!(
        mac.caches,
        PathBuf::from("/Users/alice")
            .join("Library")
            .join("Caches")
            .join("Spooky")
    );

    let mac_fallback = resolve_storage_directories_for(
        StoragePlatform::MacOs,
        |_| None,
        Some(Path::new("/Users/fallback")),
    );
    assert_eq!(
        mac_fallback.application_support,
        PathBuf::from("/Users/fallback")
            .join("Library")
            .join("Application Support")
            .join("Spooky")
    );

    // 2. Windows 显式 APPDATA / LOCALAPPDATA 与大小写变体。
    let win = resolve_storage_directories_for(
        StoragePlatform::Windows,
        |key| match key {
            "AppData" => Some(r"C:\Users\bob\AppData\Roaming".to_owned()),
            "LocalAppData" => Some(r"C:\Users\bob\AppData\Local".to_owned()),
            _ => None,
        },
        None,
    );
    assert_eq!(
        win.application_support,
        PathBuf::from(r"C:\Users\bob\AppData\Roaming").join("Spooky")
    );
    assert_eq!(
        win.caches,
        PathBuf::from(r"C:\Users\bob\AppData\Local")
            .join("Spooky")
            .join("Cache")
    );

    // 3. Windows 缺少 APPDATA / LOCALAPPDATA 时回退 USERPROFILE，全部缺失时回退 TEMP。
    let win_profile = resolve_storage_directories_for(
        StoragePlatform::Windows,
        |key| match key {
            "APPDATA" => Some(String::new()),
            "USERPROFILE" => Some(r"C:\Users\carol".to_owned()),
            _ => None,
        },
        None,
    );
    assert_eq!(
        win_profile.application_support,
        PathBuf::from(r"C:\Users\carol")
            .join("AppData")
            .join("Roaming")
            .join("Spooky")
    );
    assert_eq!(
        win_profile.caches,
        PathBuf::from(r"C:\Users\carol")
            .join("AppData")
            .join("Local")
            .join("Spooky")
            .join("Cache")
    );

    let win_temp = resolve_storage_directories_for(
        StoragePlatform::Windows,
        |key| (key == "TEMP").then(|| r"C:\Temp".to_owned()),
        None,
    );
    assert_eq!(win_temp.caches, PathBuf::from(r"C:\Temp").join("Spooky"));

    // 4. Linux 合法绝对路径 XDG 变量与非法相对路径回退 HOME。
    let linux_xdg = resolve_storage_directories_for(
        StoragePlatform::Linux,
        |key| match key {
            "HOME" => Some("/home/dave".to_owned()),
            "XDG_CONFIG_HOME" => Some("/srv/xdg/config".to_owned()),
            "XDG_CACHE_HOME" => Some("/srv/xdg/cache".to_owned()),
            _ => None,
        },
        None,
    );
    assert_eq!(
        linux_xdg.application_support,
        PathBuf::from("/srv/xdg/config").join("spooky")
    );
    assert_eq!(
        linux_xdg.caches,
        PathBuf::from("/srv/xdg/cache").join("spooky")
    );

    let linux_relative = resolve_storage_directories_for(
        StoragePlatform::Linux,
        |key| match key {
            "HOME" => Some("/home/dave".to_owned()),
            "XDG_CONFIG_HOME" => Some("relative/config".to_owned()),
            "XDG_CACHE_HOME" => Some(String::new()),
            _ => None,
        },
        None,
    );
    assert_eq!(
        linux_relative.application_support,
        PathBuf::from("/home/dave").join(".config").join("spooky")
    );
    assert_eq!(
        linux_relative.caches,
        PathBuf::from("/home/dave").join(".cache").join("spooky")
    );
}

#[test]
fn fresh_empty_directory_initializes_silently_and_roundtrips_all_value_types() {
    let temp = TempDir::new("spooky-storage-fresh");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");

    let sink = Arc::new(MemoryDiagnosticsSink::default());
    let subscriber =
        SpookyTracingSubscriber::with_sink(Arc::clone(&sink) as Arc<dyn DiagnosticsSink>);

    tracing::subscriber::with_default(subscriber, || {
        let store = FilePersistence::new(support.clone(), caches.clone());

        // 空目录初始化不产生任何诊断错误，也不预建无用文件。
        assert!(sink.snapshot().is_empty());
        assert!(!store.is_migrated());
        assert_eq!(store.bool("autoReloadRepository"), None);
        assert!(!support.exists());

        // 覆盖全部 13 种值类型及非 JSON 二进制与非有限浮点数防护。
        store.set_bool(EngineSettingsKey::AUTO_RELOAD_REPOSITORY, false);
        store.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
        store.set_double("customDouble", 3.5);
        store.set_double("ignoredNan", f64::NAN);
        store.set_double("ignoredInf", f64::INFINITY);
        store.set_string(ThemeEngine::LIGHT_KEY, "theme-light-1".to_owned());
        store.set_string_array(
            "repositoryListExpandedWorktrees",
            vec!["id-1".to_owned(), "id-2".to_owned()],
        );

        let json_blob = br#"[{"id":"A","name":"demo"}]"#.to_vec();
        store.set_data(BookmarkEngine::KEY, json_blob.clone());

        let binary_blob = vec![0x00, 0xFF, 0x10, 0xFE, 0x80, 0x7F];
        store.set_data("rawBinaryPayload", binary_blob.clone());

        store.set_date(BookmarkEngine::RECENTS_CLEARED_KEY, 1_700_000_000.25);
        store.set_date("ignoredDateNan", f64::NAN);

        store.set_string_pairs(
            "customEnvironmentVariables",
            vec![vec!["EDITOR".to_owned(), "hx".to_owned()]],
        );

        store.set_string_dictionary(
            PullRequestServices::KEY,
            HashMap::from([("/tmp/repo".to_owned(), "github".to_owned())]),
        );

        store.set_integer_dictionary(
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            HashMap::from([("/tmp/repo".to_owned(), 2)]),
        );

        store.set_double_dictionary(
            BranchArchivingEngine::LAST_CHECK_KEY,
            HashMap::from([
                ("/tmp/repo".to_owned(), 1_700_123_456.0),
                ("/tmp/bad".to_owned(), f64::NAN),
            ]),
        );

        store.set_nested_double_dictionary(
            RemoteFetchTimesEngine::KEY,
            HashMap::from([(
                "/tmp/repo".to_owned(),
                HashMap::from([
                    ("origin".to_owned(), 1_700_000_100.5),
                    ("bad".to_owned(), f64::NEG_INFINITY),
                ]),
            )]),
        );

        store.set_nested_string_dictionary(
            ServerLocalLocation::KEY,
            HashMap::from([(
                "srv:/repo".to_owned(),
                HashMap::from([
                    ("method".to_owned(), "chosenFolder".to_owned()),
                    ("folder".to_owned(), "/Volumes/srv".to_owned()),
                ]),
            )]),
        );

        // 验证非有限数已被安全丢弃、double 兼容 integer、且磁盘无残余 .tmp 文件。
        assert_eq!(store.double("ignoredNan"), None);
        assert_eq!(store.double("ignoredInf"), None);
        assert_eq!(store.date("ignoredDateNan"), None);
        assert_eq!(
            store.double(EngineSettingsKey::HISTORY_PAGE_SIZE),
            Some(500.0)
        );
        assert_eq!(count_temp_files(&support), 0);

        // 验证磁盘 JSON 含 schemaVersion = 1 且书签以可读 jsonData 存放。
        let bookmarks_text = fs::read_to_string(support.join(StorageBucket::Bookmarks.file_name()))
            .expect("bookmarks.json should exist");
        let bookmarks_json: serde_json::Value =
            serde_json::from_str(&bookmarks_text).expect("valid bookmarks json");
        assert_eq!(
            bookmarks_json["schemaVersion"].as_u64(),
            Some(u64::from(STORAGE_SCHEMA_VERSION))
        );
        assert_eq!(
            bookmarks_json["values"]["repositoryBookmarks"]["type"].as_str(),
            Some("jsonData")
        );

        // 重新打开全新实例核对所有类型无损回读与 data() 字节稳定。
        let reopened = FilePersistence::new(support.clone(), caches.clone());
        assert!(sink.snapshot().is_empty());

        assert_eq!(
            reopened.bool(EngineSettingsKey::AUTO_RELOAD_REPOSITORY),
            Some(false)
        );
        assert_eq!(
            reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
            Some(500)
        );
        assert_eq!(reopened.double("customDouble"), Some(3.5));
        assert_eq!(
            reopened.string(ThemeEngine::LIGHT_KEY).as_deref(),
            Some("theme-light-1")
        );
        assert_eq!(
            reopened.string_array("repositoryListExpandedWorktrees"),
            Some(vec!["id-1".to_owned(), "id-2".to_owned()])
        );

        let first_data = reopened.data(BookmarkEngine::KEY).expect("bookmarks data");
        let second_data = reopened.data(BookmarkEngine::KEY).expect("bookmarks data");
        assert_eq!(first_data, second_data);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&first_data).unwrap(),
            serde_json::from_slice::<serde_json::Value>(&json_blob).unwrap()
        );
        assert_eq!(reopened.data("rawBinaryPayload"), Some(binary_blob));
        assert_eq!(
            reopened.date(BookmarkEngine::RECENTS_CLEARED_KEY),
            Some(1_700_000_000.25)
        );
        assert_eq!(
            reopened.string_pairs("customEnvironmentVariables"),
            Some(vec![vec!["EDITOR".to_owned(), "hx".to_owned()]])
        );
        assert_eq!(
            reopened.string_dictionary(PullRequestServices::KEY),
            Some(HashMap::from([(
                "/tmp/repo".to_owned(),
                "github".to_owned()
            )]))
        );
        assert_eq!(
            reopened.integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY),
            Some(HashMap::from([("/tmp/repo".to_owned(), 2)]))
        );
        assert_eq!(
            reopened.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
            Some(HashMap::from([("/tmp/repo".to_owned(), 1_700_123_456.0)]))
        );
        assert_eq!(
            reopened.nested_double_dictionary(RemoteFetchTimesEngine::KEY),
            Some(HashMap::from([(
                "/tmp/repo".to_owned(),
                HashMap::from([("origin".to_owned(), 1_700_000_100.5)]),
            )]))
        );
        assert_eq!(
            reopened.nested_string_dictionary(ServerLocalLocation::KEY),
            Some(HashMap::from([(
                "srv:/repo".to_owned(),
                HashMap::from([
                    ("method".to_owned(), "chosenFolder".to_owned()),
                    ("folder".to_owned(), "/Volumes/srv".to_owned()),
                ]),
            )]))
        );

        // 删除分桶内最后一个键后对应磁盘文件应被清理。
        reopened.remove_object(ServerLocalLocation::KEY);
        assert!(
            !support
                .join(StorageBucket::ServerLocations.file_name())
                .exists()
        );
    });
}

#[test]
fn concurrent_reads_and_writes_stay_atomic_without_temp_residue() {
    let temp = TempDir::new("spooky-storage-concurrent");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");
    let store = FilePersistence::new(support.clone(), caches.clone());

    let mut handles = Vec::new();

    for writer_id in 0..8usize {
        let store = Arc::clone(&store);

        handles.push(thread::spawn(move || {
            for round in 0..25i64 {
                let key = format!("concurrentKey{writer_id}");
                store.set_integer(&key, round);
                store.set_integer("sharedCounter", writer_id as i64 * 100 + round);

                if round % 5 == 0 {
                    store.set_string_dictionary(
                        PullRequestServices::KEY,
                        HashMap::from([(format!("/repo/{writer_id}"), "github".to_owned())]),
                    );
                }
            }
        }));
    }

    for reader_id in 0..8usize {
        let store = Arc::clone(&store);

        handles.push(thread::spawn(move || {
            for _ in 0..50 {
                let _ = store.integer("sharedCounter");
                let _ = store.integer(&format!("concurrentKey{}", reader_id % 8));
                let _ = store.string_dictionary(PullRequestServices::KEY);
            }
        }));
    }

    for handle in handles {
        handle.join().expect("worker thread should not panic");
    }

    // 全部并发线程结束后，目录内不得残留任何 .tmp 文件，且每个磁盘文件都可完整解析并与内存一致。
    assert_eq!(count_temp_files(&support), 0);

    for bucket in [StorageBucket::Settings, StorageBucket::RepositoryState] {
        let bytes = fs::read(support.join(bucket.file_name())).expect("bucket file exists");
        decode_bucket_persisted(&bytes).expect("bucket json must remain valid");
    }

    let reopened = FilePersistence::new(support, caches);

    for writer_id in 0..8usize {
        let key = format!("concurrentKey{writer_id}");
        assert_eq!(reopened.integer(&key), Some(24));
    }

    assert_eq!(
        reopened.integer("sharedCounter"),
        store.integer("sharedCounter")
    );
}

#[test]
fn corrupted_single_bucket_and_unsupported_schema_recover_with_private_diagnostics() {
    let temp = TempDir::new("spooky-storage-corrupt");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");

    // 先写入两个完好分桶作为对照组。
    let seed = FilePersistence::new(support.clone(), caches.clone());
    seed.set_string(UserProfilesEngine::KEY, "unrelated".to_owned());
    seed.set_data(
        UserProfilesEngine::KEY,
        serde_json::to_vec(&vec![UserProfile::new(
            "Work",
            "Alice",
            "alice@example.com",
            None,
        )])
        .unwrap(),
    );
    seed.set_date(BookmarkEngine::RECENTS_CLEARED_KEY, 1_700_000_555.0);

    let secret_marker = "SUPER_SECRET_TOKEN_DO_NOT_LEAK_98765";
    let settings_path = support.join(StorageBucket::Settings.file_name());
    let repo_state_path = support.join(StorageBucket::RepositoryState.file_name());

    let cases: [(&str, Vec<u8>, &str); 5] = [
        (
            "truncated json with secret",
            format!(r#"{{"schemaVersion": 1, "values": {{"secret": "{secret_marker}"#).into_bytes(),
            "corrupted_json@",
        ),
        (
            "unsupported schemaVersion",
            format!(
                r#"{{"schemaVersion": 999, "values": {{"k": {{"type": "string", "value": "{secret_marker}"}}}}}}"#
            )
            .into_bytes(),
            "unsupported_schema_version",
        ),
        (
            "missing schemaVersion",
            format!(r#"{{"values": {{"k": "{secret_marker}"}}}}"#).into_bytes(),
            "missing_schema_version",
        ),
        (
            "invalid utf8",
            vec![0xFF, 0xFE, 0x00, 0x80],
            "invalid_utf8",
        ),
        (
            "corrupted base64",
            br#"{"schemaVersion": 1, "values": {"blob": {"type": "base64Data", "value": "not!valid!base64"}}}"#
                .to_vec(),
            "corrupted_base64",
        ),
    ];

    for (label, payload, expected_reason_prefix) in cases {
        fs::write(&settings_path, &payload).expect("write corrupted settings");
        fs::write(&repo_state_path, b"[]").expect("write invalid root type repo state");

        let sink = Arc::new(MemoryDiagnosticsSink::default());
        let subscriber =
            SpookyTracingSubscriber::with_sink(Arc::clone(&sink) as Arc<dyn DiagnosticsSink>);

        tracing::subscriber::with_default(subscriber, || {
            let loaded = FilePersistence::new(support.clone(), caches.clone());

            // 完好分桶零丢失。
            assert_eq!(
                loaded.date(BookmarkEngine::RECENTS_CLEARED_KEY),
                Some(1_700_000_555.0),
                "case {label}: bookmarks bucket must survive"
            );
            assert!(
                loaded.data(UserProfilesEngine::KEY).is_some(),
                "case {label}: profiles bucket must survive"
            );

            // 损坏分桶安全回退为空默认值。
            assert_eq!(loaded.integer(EngineSettingsKey::HISTORY_PAGE_SIZE), None);
            assert_eq!(loaded.string_dictionary(PullRequestServices::KEY), None);
        });

        let logs = sink.snapshot();
        assert_eq!(logs.len(), 2, "case {label}: expected 2 error diagnostics");

        let settings_log = logs
            .iter()
            .find(|entry| {
                entry.fields.iter().any(|field| {
                    field.label == "path"
                        && matches!(
                            &field.value,
                            DiagnosticField::Private(p) if p.ends_with("settings.json")
                        )
                })
            })
            .expect("settings diagnostic present");

        assert_eq!(settings_log.category, "FilePersistence");
        assert_eq!(settings_log.level, DiagnosticLevel::Error);

        for field in &settings_log.fields {
            if let DiagnosticField::Public(value) = &field.value {
                assert!(
                    !value.contains(secret_marker),
                    "case {label}: public field leaked file content: {value}"
                );
                assert!(
                    !value.contains(&support.to_string_lossy().to_string()),
                    "case {label}: public field leaked path: {value}"
                );
            }
        }

        let reason = settings_log
            .fields
            .iter()
            .find_map(|field| match (&field.label[..], &field.value) {
                ("reason", DiagnosticField::Public(val)) => Some(val.as_str()),
                _ => None,
            })
            .expect("public reason field");

        assert!(
            reason.starts_with(expected_reason_prefix),
            "case {label}: unexpected reason {reason}"
        );
    }
}

#[test]
fn migrates_all_legacy_user_defaults_losslessly_and_preserves_source() {
    let temp = TempDir::new("spooky-storage-migrate-full");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");
    let legacy = Arc::new(LegacyMockPersistence::new(support.clone(), caches.clone()));

    // 1. 预置复杂书签树（含嵌套文件夹、历史字符串、Windows 盘符、单字母 SSH 别名、旧 Swift enum 与特殊字符路径）。
    let legacy_bookmarks_json = serde_json::json!([
        {
            "id": "11111111-1111-4111-8111-111111111111",
            "name": "Projects",
            "children": [
                {
                    "id": "22222222-2222-4222-8222-222222222222",
                    "name": "Prod App",
                    "location": "prod-box:/srv/app",
                    "children": [],
                    "lastOpened": 700_000_000.0
                },
                {
                    "id": "33333333-3333-4333-8333-333333333333",
                    "name": "Single Letter Remote",
                    "location": "b:/srv/repo",
                    "children": []
                },
                {
                    "id": "44444444-4444-4444-8444-444444444444",
                    "name": "Win Local",
                    "location": r"C:\Users\dev\Repo",
                    "children": []
                }
            ]
        },
        {
            "id": "55555555-5555-4555-8555-555555555555",
            "name": "Special Local",
            "location": {
                "local": {
                    "path": "/Users/dev/My Repo 中文 \"quote\" 'single'"
                }
            },
            "children": []
        },
        {
            "id": "66666666-6666-4666-8666-666666666666",
            "name": "Legacy Enum Remote",
            "location": {
                "remote": {
                    "host": "staging",
                    "path": "/opt/git/服务"
                }
            },
            "children": []
        }
    ]);
    let raw_bookmarks = serde_json::to_vec(&legacy_bookmarks_json).unwrap();
    legacy.set_data(BookmarkEngine::KEY, raw_bookmarks.clone());
    legacy.set_date(BookmarkEngine::RECENTS_CLEARED_KEY, 1_700_555_000.0);

    // 2. 预置工作树展开状态、身份档案、托管账号、PR 关联与服务缓存、自动归档、远端获取时刻。
    legacy.set_string_array(
        "repositoryListExpandedWorktrees",
        vec!["22222222-2222-4222-8222-222222222222".to_owned()],
    );

    let profile = UserProfile {
        id: "AAAA1111-1111-4111-8111-111111111111".to_owned(),
        title: "Work".to_owned(),
        name: "Dev Name".to_owned(),
        email: "dev@example.com".to_owned(),
        signing_key: Some("ssh-ed25519 AAAAC3Nza".to_owned()),
    };
    legacy.set_data(
        UserProfilesEngine::KEY,
        serde_json::to_vec(&vec![profile.clone()]).unwrap(),
    );

    let account = HostingAccount {
        id: "BBBB2222-2222-4222-8222-222222222222".to_owned(),
        instance: HostingInstance::github(),
        username: "octocat".to_owned(),
        name: Some("Octo Cat".to_owned()),
        authentication: HostingAuthentication::OAuth,
        needs_reauthentication: false,
        credential_revision: 0,
    };
    legacy.set_data(
        HostingAccountsEngine::KEY,
        serde_json::to_vec(&vec![account.clone()]).unwrap(),
    );

    let associations = HashMap::from([(
        "https://github.com/org/repo.git".to_owned(),
        PullRequestAssociation::new(account.id.clone(), Some("org/repo".to_owned())),
    )]);
    legacy.set_data(
        PullRequestAssociations::KEY,
        serde_json::to_vec(&associations).unwrap(),
    );

    legacy.set_string_dictionary(
        PullRequestServices::KEY,
        HashMap::from([("prod-box:/srv/app".to_owned(), "gitlab".to_owned())]),
    );
    legacy.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([("prod-box:/srv/app".to_owned(), 1_700_000_000.0)]),
    );
    legacy.set_nested_double_dictionary(
        RemoteFetchTimesEngine::KEY,
        HashMap::from([(
            "prod-box:/srv/app".to_owned(),
            HashMap::from([("origin".to_owned(), 1_700_111_222.0)]),
        )]),
    );

    // 3. 预置服务器本机位置及旧键 serverLocalFolders（包含新增与冲突两条）。
    legacy.set_nested_string_dictionary(
        ServerLocalLocation::KEY,
        HashMap::from([(
            "prod-box:/srv/app".to_owned(),
            HashMap::from([
                ("method".to_owned(), "sshfsMount".to_owned()),
                ("folder".to_owned(), "/Volumes/prod".to_owned()),
            ]),
        )]),
    );
    legacy.set_string_dictionary(
        ServerLocalLocation::LEGACY_KEY,
        HashMap::from([
            ("prod-box:/srv/app".to_owned(), "/ignored/old".to_owned()),
            ("b:/srv/repo".to_owned(), "/Volumes/legacy-b".to_owned()),
        ]),
    );

    // 4. 预置自定义工具栏按钮、主题选择与全部核心 / 本机执行 / 视图设置键。
    let button = CustomToolbarButton::new(
        "CCCC3333-3333-4333-8333-333333333333",
        "terminal",
        "Build",
        "cargo build",
    );
    legacy.set_data(
        CustomToolbarButtonEngine::KEY,
        serde_json::to_vec(&vec![button.clone()]).unwrap(),
    );

    legacy.set_string(ThemeEngine::LIGHT_KEY, "custom-light".to_owned());
    legacy.set_string(ThemeEngine::DARK_KEY, "custom-dark".to_owned());

    legacy.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
    legacy.set_integer(EngineSettingsKey::DIFF_WARNING_KILOBYTES, 40_000);
    legacy.set_integer(EngineSettingsKey::DIFF_CONTEXT_LINES, 10);
    legacy.set_integer(EngineSettingsKey::AUTO_FETCH_INTERVAL, 600);
    legacy.set_integer(EngineSettingsKey::DEFAULT_MERGE_DIFF_MODE, 2);
    legacy.set_integer(EngineSettingsKey::STALE_BRANCH_INTERVAL, 12);
    legacy.set_integer("historyAutoExpand", 30);
    legacy.set_integer("historyGrouping", 1);
    legacy.set_integer("workingCopyViewMode", 2);
    legacy.set_string("workingCopyDoubleClickAction", "openDiff".to_owned());

    legacy.set_bool(EngineSettingsKey::DIFF_IGNORES_WHITESPACE, true);
    legacy.set_bool(EngineSettingsKey::FETCH_ON_ENTER_REPOSITORY, false);
    legacy.set_bool(EngineSettingsKey::SUBMODULE_ALWAYS_UPDATE, true);
    legacy.set_bool(EngineSettingsKey::AUTO_RELOAD_REPOSITORY, false);
    legacy.set_bool(EngineSettingsKey::OFFER_AUTO_STASH, false);
    legacy.set_bool(EngineSettingsKey::STASH_INCLUDE_UNTRACKED, true);
    legacy.set_bool(EngineSettingsKey::WARNS_DISCARDING_CHUNKS, false);
    legacy.set_bool(EngineSettingsKey::SERVER_WARNS_DISCARDING_CHANGES, false);
    legacy.set_bool(EngineSettingsKey::SERVER_WARNS_DELETING_PERMANENTLY, false);
    legacy.set_bool(EngineSettingsKey::SERVER_WARNS_RESTORING_FILES, false);
    legacy.set_bool(EngineSettingsKey::WARNS_EMPTY_COMMIT, false);
    legacy.set_bool(EngineSettingsKey::OMITS_PATCH_PREFIXES, true);
    legacy.set_bool(EngineSettingsKey::WORKING_COPY_SHOW_IGNORED, true);
    legacy.set_bool(EngineSettingsKey::WORKING_COPY_SHOW_ASSUME_UNCHANGED, true);
    legacy.set_bool(EngineSettingsKey::WORKING_COPY_SHOW_ONLY_CONFLICTS, true);
    legacy.set_bool(EngineSettingsKey::FETCH_ALL_REMOTES, true);
    legacy.set_bool(EngineSettingsKey::FETCH_PRUNE, false);
    legacy.set_bool(EngineSettingsKey::FETCH_SUBMODULES, true);
    legacy.set_bool(EngineSettingsKey::PULL_USE_REBASE, true);
    legacy.set_bool(EngineSettingsKey::PULL_VERIFY_SIGNATURES, true);
    legacy.set_bool(EngineSettingsKey::PUSH_ALL_TAGS, true);
    legacy.set_bool(EngineSettingsKey::PUSH_RECURSE_SUBMODULES, true);
    legacy.set_bool(EngineSettingsKey::MERGE_ALWAYS_CREATE_COMMIT, true);
    legacy.set_bool(EngineSettingsKey::MERGE_AUTO_COMMIT, false);
    legacy.set_bool(EngineSettingsKey::MERGE_VERIFY_SIGNATURES, true);
    legacy.set_bool(EngineSettingsKey::COMMIT_WARNS_COMMENTS, false);
    legacy.set_bool(EngineSettingsKey::COMMIT_STRIPS_COMMENTS, true);
    legacy.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);
    legacy.set_bool("loginShellEnvironment", false);
    legacy.set_bool("historyComparesBranches", true);
    legacy.set_bool("historyShowGraph", false);
    legacy.set_bool("historySmallRows", true);
    legacy.set_bool("historyShowFirstParentOnly", true);
    legacy.set_bool("historySortByTopoOrder", true);
    legacy.set_bool("historySortByDate", false);
    legacy.set_bool("workingCopyDoubleClickOpensSubmodules", false);
    legacy.set_bool("diffToolCompareDirectory", true);
    legacy.set_bool("keepMergeBackups", true);
    legacy.set_bool("showWorktreesInRepositoryList", false);
    legacy.set_bool("showHostAliasesInRepositoryList", false);

    legacy.set_string(EngineSettingsKey::PUSH_SUBMODULE_MODE, "check".to_owned());
    legacy.set_string("sshAgent", "/tmp/agent.sock".to_owned());
    legacy.set_string("gitExecutable", "/opt/homebrew/bin/git".to_owned());
    legacy.set_string_pairs(
        "customEnvironmentVariables",
        vec![vec!["PATH_EXTRA".to_owned(), "/opt/bin".to_owned()]],
    );
    legacy.set_integer_dictionary(
        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        HashMap::from([("prod-box:/srv/app".to_owned(), 1)]),
    );

    // 清零计数器，开始迁移并断言旧源零写入、零删除。
    legacy.reset_mutation_counter();

    let migrated_store = FilePersistence::with_legacy_fallback(
        support.clone(),
        caches.clone(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        true,
    );

    assert!(migrated_store.is_migrated());
    assert!(support.join(MIGRATION_FILE_NAME).exists());
    assert_eq!(legacy.mutation_count(), 0);
    assert_eq!(legacy.data(BookmarkEngine::KEY), Some(raw_bookmarks));
    assert_eq!(
        legacy.string_dictionary(ServerLocalLocation::LEGACY_KEY),
        Some(HashMap::from([
            ("prod-box:/srv/app".to_owned(), "/ignored/old".to_owned()),
            ("b:/srv/repo".to_owned(), "/Volumes/legacy-b".to_owned()),
        ]))
    );

    // 5. 不传入任何旧源，仅从磁盘重新加载并装配全新 CoreEngine 逐项核对 100% 零丢失。
    let fresh_disk = FilePersistence::new(support.clone(), caches.clone());
    assert!(fresh_disk.is_migrated());

    let core = CoreEngine::with_options(
        Arc::clone(&fresh_disk) as Arc<dyn PersistencePort>,
        Arc::new(InMemorySecretStore::new()),
        Arc::new(TestWorktreeReader),
        CoreEngineOptions::default(),
    );

    let items = core.bookmarks.items();
    assert_eq!(items.len(), 3);
    assert!(items[0].is_folder());
    assert_eq!(items[0].name, "Projects");
    assert_eq!(items[0].children.len(), 3);
    assert_eq!(
        items[0].children[0].location,
        Some(EngineRepositoryLocation::remote("prod-box", "/srv/app"))
    );
    assert_eq!(
        items[0].children[1].location,
        Some(EngineRepositoryLocation::remote("b", "/srv/repo"))
    );
    assert_eq!(
        items[0].children[2].location,
        Some(EngineRepositoryLocation::local(r"C:\Users\dev\Repo"))
    );
    assert_eq!(
        items[1].location,
        Some(EngineRepositoryLocation::local(
            "/Users/dev/My Repo 中文 \"quote\" 'single'"
        ))
    );
    assert_eq!(
        items[2].location,
        Some(EngineRepositoryLocation::remote("staging", "/opt/git/服务"))
    );
    assert_eq!(core.bookmarks.recents_cleared(), Some(1_700_555_000.0));

    assert!(
        core.worktrees
            .is_expanded("22222222-2222-4222-8222-222222222222")
    );
    assert_eq!(core.profiles.profiles(), vec![profile]);
    assert_eq!(core.hosting_accounts.items(), vec![account]);
    assert_eq!(
        PullRequestAssociations::load(fresh_disk.as_ref()),
        associations
    );

    let prod_repo = EngineRepositoryLocation::remote("prod-box", "/srv/app");
    let b_repo = EngineRepositoryLocation::remote("b", "/srv/repo");

    assert_eq!(
        PullRequestServices::stored(&prod_repo, fresh_disk.as_ref()),
        Some(HostingService::GitLab)
    );
    assert!(!BranchArchivingEngine::is_due(
        &prod_repo,
        fresh_disk.as_ref(),
        1_700_000_100.0
    ));
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &prod_repo, fresh_disk.as_ref()),
        Some(1_700_111_222.0)
    );

    assert_eq!(
        ServerLocalLocation::stored(&prod_repo, fresh_disk.as_ref()),
        ServerLocalLocation::SshfsMount {
            folder: "/Volumes/prod".to_owned(),
        }
    );
    assert_eq!(
        ServerLocalLocation::stored(&b_repo, fresh_disk.as_ref()),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/legacy-b".to_owned(),
        }
    );

    assert_eq!(core.toolbar_buttons.buttons(), vec![button]);
    assert_eq!(
        core.themes.light_theme_id().as_deref(),
        Some("custom-light")
    );
    assert_eq!(core.themes.dark_theme_id().as_deref(), Some("custom-dark"));

    let settings = core.settings.current();
    assert_eq!(settings.history_page_size, 500);
    assert_eq!(settings.diff_warning_kilobytes, 40_000);
    assert_eq!(settings.diff_options.context_lines, 10);
    assert!(settings.diff_options.ignores_whitespace);
    assert_eq!(settings.auto_fetch_interval, 600);
    assert!(!settings.fetches_on_enter);
    assert!(settings.auto_updates_submodules);
    assert_eq!(
        settings.default_merge_diff_mode,
        MergeDiffMode::MergedFilePaths
    );
    assert!(!settings.auto_reloads_repository);
    assert!(!settings.offers_auto_stash);
    assert!(settings.stash_includes_untracked);
    assert!(!settings.warns_empty_commit);
    assert!(settings.omits_patch_prefixes);
    assert!(settings.shows_ignored_files);
    assert!(settings.shows_assume_unchanged_files);
    assert!(settings.shows_only_conflict_files);
    assert!(settings.fetch_all_remotes);
    assert!(!settings.fetch_prune);
    assert!(settings.fetch_submodules);
    assert!(settings.pull_use_rebase);
    assert!(settings.pull_verify_signatures);
    assert!(settings.push_options.all_tags);
    assert_eq!(
        settings.push_options.submodules,
        Some(SubmodulePushMode::Check)
    );
    assert!(settings.merge_options.always_create_commit);
    assert!(!settings.merge_options.commit);
    assert!(settings.merge_options.verify_signatures);
    assert_eq!(settings.stale_branch_months, 12);
    assert!(!settings.warns_commit_comments);
    assert!(settings.strips_commit_comments);
    assert!(settings.adds_commit_sign_off);

    for kind in ServerConfirmationKind::ALL {
        assert!(!settings.is_confirmation_enabled(kind));
    }

    assert_eq!(fresh_disk.bool("loginShellEnvironment"), Some(false));
    assert_eq!(
        fresh_disk.string("sshAgent").as_deref(),
        Some("/tmp/agent.sock")
    );
    assert_eq!(
        fresh_disk.string("gitExecutable").as_deref(),
        Some("/opt/homebrew/bin/git")
    );
    assert_eq!(
        fresh_disk.string_pairs("customEnvironmentVariables"),
        Some(vec![vec!["PATH_EXTRA".to_owned(), "/opt/bin".to_owned()]])
    );
    assert_eq!(
        fresh_disk.integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY),
        Some(HashMap::from([("prod-box:/srv/app".to_owned(), 1)]))
    );
    assert_eq!(fresh_disk.integer("historyAutoExpand"), Some(30));
    assert_eq!(
        fresh_disk.string("workingCopyDoubleClickAction").as_deref(),
        Some("openDiff")
    );
    assert_eq!(
        fresh_disk.bool("showHostAliasesInRepositoryList"),
        Some(false)
    );

    core.close();
}

#[test]
fn migrates_older_recent_repositories_and_recent_paths_without_modifying_legacy() {
    // 1. 仅存在 `recentRepositories` 时的只读迁移。
    let temp_a = TempDir::new("spooky-storage-legacy-recent-repos");
    let legacy_a = Arc::new(LegacyMockPersistence::new(
        temp_a.path().join("support"),
        temp_a.path().join("caches"),
    ));
    let recent_json = serde_json::to_vec(&serde_json::json!([
        "b:/srv/repo",
        r"C:\Dev\App",
        "/Users/dev/local"
    ]))
    .unwrap();
    legacy_a.set_data("recentRepositories", recent_json.clone());
    legacy_a.reset_mutation_counter();

    let store_a = FilePersistence::with_legacy_fallback(
        temp_a.path().join("support"),
        temp_a.path().join("caches"),
        Some(Arc::clone(&legacy_a) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(store_a.is_migrated());
    assert_eq!(legacy_a.mutation_count(), 0);
    assert_eq!(legacy_a.data("recentRepositories"), Some(recent_json));

    let bookmarks_a = BookmarkEngine::new(store_a, None);
    let locations_a: Vec<EngineRepositoryLocation> = bookmarks_a
        .repositories()
        .into_iter()
        .filter_map(|item| item.location)
        .collect();
    assert_eq!(
        locations_a,
        vec![
            EngineRepositoryLocation::remote("b", "/srv/repo"),
            EngineRepositoryLocation::local(r"C:\Dev\App"),
            EngineRepositoryLocation::local("/Users/dev/local"),
        ]
    );

    // 2. 仅存在 `recentRepositoryPaths` 时的只读迁移（过滤空路径）。
    let temp_b = TempDir::new("spooky-storage-legacy-recent-paths");
    let legacy_b = Arc::new(LegacyMockPersistence::new(
        temp_b.path().join("support"),
        temp_b.path().join("caches"),
    ));
    legacy_b.set_string_array(
        "recentRepositoryPaths",
        vec![
            String::new(),
            "/Users/dev/one".to_owned(),
            "/Users/dev/two".to_owned(),
        ],
    );
    legacy_b.reset_mutation_counter();

    let store_b = FilePersistence::with_legacy_fallback(
        temp_b.path().join("support"),
        temp_b.path().join("caches"),
        Some(Arc::clone(&legacy_b) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(store_b.is_migrated());
    assert_eq!(legacy_b.mutation_count(), 0);
    assert!(legacy_b.string_array("recentRepositoryPaths").is_some());

    let bookmarks_b = BookmarkEngine::new(store_b, None);
    let locations_b: Vec<EngineRepositoryLocation> = bookmarks_b
        .repositories()
        .into_iter()
        .filter_map(|item| item.location)
        .collect();
    assert_eq!(
        locations_b,
        vec![
            EngineRepositoryLocation::local("/Users/dev/one"),
            EngineRepositoryLocation::local("/Users/dev/two"),
        ]
    );
}

#[test]
fn migration_is_idempotent_and_preserves_post_migration_changes() {
    let temp = TempDir::new("spooky-storage-idempotent");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");
    let legacy = Arc::new(LegacyMockPersistence::new(support.clone(), caches.clone()));

    let first_bookmark = Bookmark::repository(EngineRepositoryLocation::local("/tmp/first"));
    let second_bookmark = Bookmark::repository(EngineRepositoryLocation::local("/tmp/second"));
    legacy.set_data(
        BookmarkEngine::KEY,
        serde_json::to_vec(&vec![first_bookmark.clone(), second_bookmark.clone()]).unwrap(),
    );
    legacy.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 200);
    legacy.reset_mutation_counter();

    let store = FilePersistence::with_legacy_fallback(
        support.clone(),
        caches.clone(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(store.is_migrated());

    // 迁移后修改设置并删除第一条书签。
    store.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 1000);
    let engine = BookmarkEngine::new(Arc::clone(&store) as Arc<dyn PersistencePort>, None);
    let _ = engine.delete(std::slice::from_ref(&first_bookmark.id));
    assert_eq!(engine.items().len(), 1);

    // 携带原旧源重新打开并再次调用 migrate()，不得把旧配置或已删书签覆盖回来。
    let reopened = FilePersistence::with_legacy_fallback(
        support,
        caches,
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );
    assert!(reopened.is_migrated());
    assert!(reopened.migrate());
    assert_eq!(legacy.mutation_count(), 0);

    assert_eq!(
        reopened.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(1000)
    );
    let reopened_bookmarks = BookmarkEngine::new(reopened, None);
    assert_eq!(reopened_bookmarks.items().len(), 1);
    assert_eq!(reopened_bookmarks.items()[0].id, second_bookmark.id);
}

#[test]
fn migration_write_failure_keeps_legacy_fallback_and_emits_private_diagnostic() {
    let temp = TempDir::new("spooky-storage-fail-fallback");
    let blocked_support = temp.path().join("blocked-support-file");
    let caches = temp.path().join("caches");

    // 预先在目标目录路径上放置同名普通文件，跨 macOS 与 Windows 稳定阻断落盘。
    fs::write(&blocked_support, b"blocker").expect("create blocker file");

    let legacy = Arc::new(LegacyMockPersistence::new(
        blocked_support.clone(),
        caches.clone(),
    ));
    legacy.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
    legacy.set_string(ThemeEngine::DARK_KEY, "legacy-dark".to_owned());
    let bm = Bookmark::repository(EngineRepositoryLocation::remote("srv", "/repo"));
    legacy.set_data(BookmarkEngine::KEY, serde_json::to_vec(&vec![bm]).unwrap());
    legacy.reset_mutation_counter();

    let sink = Arc::new(MemoryDiagnosticsSink::default());
    let subscriber =
        SpookyTracingSubscriber::with_sink(Arc::clone(&sink) as Arc<dyn DiagnosticsSink>);

    tracing::subscriber::with_default(subscriber, || {
        let store = FilePersistence::with_legacy_fallback(
            blocked_support.clone(),
            caches.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            true,
        );

        assert!(!store.is_migrated());
        assert_eq!(legacy.mutation_count(), 0);

        // 读取操作全部无缝回退到旧源。
        assert_eq!(
            store.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
            Some(500)
        );
        assert_eq!(
            store.string(ThemeEngine::DARK_KEY).as_deref(),
            Some("legacy-dark")
        );
        assert!(store.data(BookmarkEngine::KEY).is_some());

        // 未完成迁移前对新存储执行删除或写入仅作用于内存，绝不修改旧源。
        store.remove_object(ThemeEngine::DARK_KEY);
        assert_eq!(store.string(ThemeEngine::DARK_KEY), None);
        assert_eq!(
            legacy.string(ThemeEngine::DARK_KEY).as_deref(),
            Some("legacy-dark")
        );
        assert_eq!(legacy.mutation_count(), 0);
    });

    let logs = sink.snapshot();
    let migration_log = logs
        .iter()
        .find(|entry| entry.category == "LegacyDefaultsMigrator")
        .expect("migration failure diagnostic");

    assert_eq!(migration_log.level, DiagnosticLevel::Error);
    assert!(migration_log.fields.iter().any(|field| {
        field.label == "path" && matches!(field.value, DiagnosticField::Private(_))
    }));
    assert!(migration_log.fields.iter().any(|field| {
        field.label == "reason"
            && matches!(&field.value, DiagnosticField::Public(val) if !val.contains("blocked-support-file"))
    }));
}

#[test]
fn reset_settings_and_clear_all_coordinate_with_core_engine_reloads() {
    let temp = TempDir::new("spooky-storage-reset-clear");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");

    let legacy = Arc::new(LegacyMockPersistence::new(support.clone(), caches.clone()));
    legacy.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
    let store = FilePersistence::with_legacy_fallback(
        support.clone(),
        caches.clone(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(store.is_migrated());

    let core = CoreEngine::with_options(
        Arc::clone(&store) as Arc<dyn PersistencePort>,
        Arc::new(InMemorySecretStore::new()),
        Arc::new(TestWorktreeReader),
        CoreEngineOptions::default(),
    );

    let captured_events = Arc::new(Mutex::new(Vec::<CoreEngineEvent>::new()));
    let events_for_sink = Arc::clone(&captured_events);
    let sub_id = core.event_bus.subscribe(Arc::new(move |event| {
        events_for_sink
            .lock()
            .expect("events lock poisoned")
            .push(event);
    }));

    // 填充用户数据与非用户数据，并准备 Activity / Baselines / Themes 磁盘文件。
    let repo_loc = EngineRepositoryLocation::remote("srv", "/repo");
    let bookmark_id = core
        .bookmarks
        .add(repo_loc.clone(), None, None)
        .expect("add bookmark")
        .id;
    core.worktrees.set_expanded(&bookmark_id, true);
    core.profiles
        .save(UserProfile::new("Work", "Alice", "a@example.com", None))
        .expect("save profile");
    let _ = core
        .toolbar_buttons
        .save(CustomToolbarButton::default_new("Run", "echo hi"));
    ServerLocalLocation::store(
        &ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/srv".to_owned(),
        },
        &repo_loc,
        store.as_ref(),
    );
    let _ = PullRequestAssociations::set(
        Some(PullRequestAssociation::new(
            "ACC-1",
            Some("org/repo".to_owned()),
        )),
        "https://github.com/org/repo.git",
        store.as_ref(),
    );
    RemoteFetchTimesEngine::record("origin", &repo_loc, 1_700_000_000.0, store.as_ref());
    BranchArchivingEngine::record_check(&repo_loc, store.as_ref(), 1_700_000_000.0);
    core.settings
        .set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 1000);
    core.themes.select("custom-light", false);
    core.themes.select("custom-dark", true);

    let activity_dir = support.join("Activity");
    let baselines_dir = support.join("Baselines");
    let themes_dir = support.join("Themes");
    fs::create_dir_all(&activity_dir).unwrap();
    fs::create_dir_all(&baselines_dir).unwrap();
    fs::create_dir_all(&themes_dir).unwrap();

    let activity_file = activity_dir.join("2026-01-01.json");
    let baseline_file = baselines_dir.join("repo.json");
    let theme_file = themes_dir.join("Custom.spookytheme");
    fs::write(&activity_file, b"{}").unwrap();
    fs::write(&baseline_file, b"{}").unwrap();
    fs::write(&theme_file, b"{}").unwrap();

    captured_events.lock().unwrap().clear();

    // 1. reset_settings(): 清空 settings / repository-state，完整保留 5 个用户数据分桶与 migration.json。
    store.reset_settings();
    core.settings.reload();
    core.themes.reload();
    core.worktrees.reload();
    core.bookmarks.reload();

    assert_eq!(
        core.settings.current().history_page_size,
        EngineSettings::DEFAULT_HISTORY_PAGE_SIZE
    );
    assert_eq!(core.themes.light_theme_id(), None);
    assert_eq!(core.themes.dark_theme_id(), None);
    assert!(!core.worktrees.is_expanded(&bookmark_id));
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &repo_loc, store.as_ref()),
        None
    );
    assert!(BranchArchivingEngine::is_due(
        &repo_loc,
        store.as_ref(),
        1_700_000_100.0
    ));

    // 用户数据与主题文件、迁移标记保持完好。
    assert_eq!(core.bookmarks.items().len(), 1);
    assert_eq!(core.profiles.profiles().len(), 1);
    assert_eq!(core.toolbar_buttons.buttons().len(), 1);
    assert_eq!(
        ServerLocalLocation::stored(&repo_loc, store.as_ref()),
        ServerLocalLocation::ChosenFolder {
            folder: "/Volumes/srv".to_owned(),
        }
    );
    assert_eq!(PullRequestAssociations::load(store.as_ref()).len(), 1);
    assert!(support.join(MIGRATION_FILE_NAME).exists());
    assert!(theme_file.exists());

    {
        let events = captured_events.lock().unwrap();
        assert!(events.contains(&CoreEngineEvent::ThemesChanged));
        assert!(events.contains(&CoreEngineEvent::WorktreeExpansionChanged));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, CoreEngineEvent::SettingsChanged(_)))
        );
    }

    captured_events.lock().unwrap().clear();

    // 2. clear_all(): 清空全部 7 个分桶及 Activity / Baselines JSON，保留 Themes 与 migration.json。
    store.clear_all();
    core.bookmarks.reload();
    core.profiles.reload();
    core.toolbar_buttons.reload();
    core.hosting_accounts.reload();
    core.worktrees.reload();
    core.settings.reload();
    core.themes.reload();

    assert!(core.bookmarks.items().is_empty());
    assert!(core.profiles.profiles().is_empty());
    assert!(core.toolbar_buttons.buttons().is_empty());
    assert_eq!(
        ServerLocalLocation::stored(&repo_loc, store.as_ref()),
        ServerLocalLocation::Automatic
    );
    assert!(PullRequestAssociations::load(store.as_ref()).is_empty());

    for bucket in StorageBucket::ALL {
        assert!(!support.join(bucket.file_name()).exists());
    }

    assert!(!activity_file.exists());
    assert!(!baseline_file.exists());
    assert!(theme_file.exists());
    assert!(support.join(MIGRATION_FILE_NAME).exists());

    {
        let events = captured_events.lock().unwrap();
        assert!(events.contains(&CoreEngineEvent::BookmarksUpdated {
            count: 0,
            missing_count: 0,
        }));
    }

    core.event_bus.unsubscribe(sub_id);
    core.close();

    // 3. 验证未完成迁移前调用 reset_settings() 会屏蔽设置类旧源回退，同时保留用户数据旧源回退。
    let temp_pre = TempDir::new("spooky-storage-pre-migration-reset");
    let pre_support = temp_pre.path().join("support");
    let pre_caches = temp_pre.path().join("caches");
    let pre_legacy = Arc::new(LegacyMockPersistence::new(
        pre_support.clone(),
        pre_caches.clone(),
    ));
    pre_legacy.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
    pre_legacy.set_date(BookmarkEngine::RECENTS_CLEARED_KEY, 1_700_999_000.0);

    let pre_store = FilePersistence::with_legacy_fallback(
        pre_support,
        pre_caches,
        Some(Arc::clone(&pre_legacy) as Arc<dyn PersistencePort>),
        false,
    );
    assert!(!pre_store.is_migrated());
    assert_eq!(
        pre_store.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(500)
    );

    pre_store.reset_settings();
    assert_eq!(
        pre_store.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        None
    );
    assert_eq!(
        pre_store.date(BookmarkEngine::RECENTS_CLEARED_KEY),
        Some(1_700_999_000.0)
    );
}

#[test]
fn unreadable_or_incompatible_bucket_is_protected_from_overwrite_and_delete() {
    let temp = TempDir::new("spooky-storage-protect-bucket");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");
    fs::create_dir_all(&support).expect("create support dir");

    // 1. 模拟更高版本的 hosting-accounts.json（schemaVersion = 2）。
    let future_payload = br#"{
  "schemaVersion": 2,
  "values": {
    "hostingAccounts": {
      "type": "jsonData",
      "value": [{"id": "FUTURE-ACC", "username": "octocat"}]
    }
  }
}"#
    .to_vec();
    let hosting_path = support.join(StorageBucket::HostingAccounts.file_name());
    fs::write(&hosting_path, &future_payload).expect("write future bucket");

    let sink = Arc::new(MemoryDiagnosticsSink::default());
    let subscriber =
        SpookyTracingSubscriber::with_sink(Arc::clone(&sink) as Arc<dyn DiagnosticsSink>);

    tracing::subscriber::with_default(subscriber, || {
        let store = FilePersistence::new(support.clone(), caches.clone());

        // 写入同分桶的另一个键（hostingAssociations）及随后删除它，均不得覆盖或删除原 v2 文件。
        let associations = HashMap::from([(
            "https://github.com/org/repo.git".to_owned(),
            PullRequestAssociation::new("ACC-1".to_owned(), Some("org/repo".to_owned())),
        )]);
        store.set_data(
            PullRequestAssociations::KEY,
            serde_json::to_vec(&associations).unwrap(),
        );
        assert_eq!(fs::read(&hosting_path).unwrap(), future_payload);

        store.remove_object(PullRequestAssociations::KEY);
        assert_eq!(fs::read(&hosting_path).unwrap(), future_payload);

        // 其他完好分桶照常可写。
        store.set_bool(EngineSettingsKey::FETCH_PRUNE, false);
        assert_eq!(store.bool(EngineSettingsKey::FETCH_PRUNE), Some(false));

        // 2. 存量迁移遇到高版本分桶文件时也必须中止，不得覆盖原文件或写出 migration.json。
        let legacy = Arc::new(LegacyMockPersistence::new(support.clone(), caches.clone()));
        legacy.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
        let migrating = FilePersistence::with_legacy_fallback(
            support.clone(),
            caches.clone(),
            Some(legacy),
            true,
        );
        assert!(!migrating.is_migrated());
        assert!(!support.join(MIGRATION_FILE_NAME).exists());
        assert_eq!(fs::read(&hosting_path).unwrap(), future_payload);

        // 3. `hosting-accounts.json` 含不可解码版本时无法核实是否存在待清理凭据墓碑，
        //    `clear_all()` 必须保护原文件不被盲删，同时其他完好分桶或无墓碑分桶仍可被清空恢复。
        let bookmarks_path = support.join(StorageBucket::Bookmarks.file_name());
        fs::write(&bookmarks_path, &future_payload).expect("write future bookmarks bucket");

        assert!(!store.clear_all());
        assert_eq!(
            fs::read(&hosting_path).unwrap(),
            future_payload,
            "unverifiable hosting-accounts.json must be preserved by clear_all()"
        );
        assert!(
            !bookmarks_path.exists(),
            "non-hosting unreadable bucket can still be cleared during clear_all()"
        );

        store.cancel_pending_clears();
        fs::remove_file(&hosting_path).expect("manually remove unverifiable hosting bucket");
        assert!(store.clear_all());
        store.set_data(
            PullRequestAssociations::KEY,
            serde_json::to_vec(&associations).unwrap(),
        );
        assert!(hosting_path.exists());
    });

    assert!(sink.snapshot().iter().any(|entry| {
        entry.category == "FilePersistence"
            && entry.level == DiagnosticLevel::Error
            && entry.fields.iter().any(|field| {
                field.label == "reason"
                    && matches!(&field.value, DiagnosticField::Public(r) if r == "unsupported_schema_version")
            })
    }));
}

#[test]
fn multiple_instances_coordinate_writes_without_clobbering_distinct_keys() {
    let temp = TempDir::new("spooky-storage-multi-instance");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");

    // 1. 同时初始化实例 A 与 B，分别修改同分桶不同键。
    let instance_a = FilePersistence::new(support.clone(), caches.clone());
    let instance_b = FilePersistence::new(support.clone(), caches.clone());

    instance_a.set_bool(EngineSettingsKey::FETCH_PRUNE, false);
    instance_b.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    let reopened = FilePersistence::new(support.clone(), caches.clone());
    assert_eq!(reopened.bool(EngineSettingsKey::FETCH_PRUNE), Some(false));
    assert_eq!(
        reopened.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        Some(true)
    );

    // 2. 多线程跨独立实例并发写同分桶不同键，验证无丢失、无损坏且无残余临时文件。
    let mut handles = Vec::new();

    for worker in 0..4usize {
        let support = support.clone();
        let caches = caches.clone();

        handles.push(thread::spawn(move || {
            let store = FilePersistence::new(support, caches);

            for round in 0..15i64 {
                store.set_integer(&format!("instanceKey{worker}"), round);
            }
        }));
    }

    for handle in handles {
        handle.join().expect("instance worker finished");
    }

    assert_eq!(count_temp_files(&support), 0);

    let final_store = FilePersistence::new(support, caches);
    assert_eq!(
        final_store.bool(EngineSettingsKey::FETCH_PRUNE),
        Some(false)
    );
    assert_eq!(
        final_store.bool(EngineSettingsKey::COMMIT_SIGN_OFF),
        Some(true)
    );

    for worker in 0..4usize {
        assert_eq!(
            final_store.integer(&format!("instanceKey{worker}")),
            Some(14)
        );
    }
}

#[test]
fn deep_bookmark_trees_survive_restart_and_legacy_migration() {
    // 1. 逐层创建 61、62、63、64 与 100 层嵌套文件夹，重启后全部完整保留。
    for depth in [61usize, 62, 63, 64, 100] {
        let temp = TempDir::new(&format!("spooky-storage-deep-bm-{depth}"));
        let support = temp.path().join("support");
        let caches = temp.path().join("caches");

        let store = FilePersistence::new(support.clone(), caches.clone());
        let engine = BookmarkEngine::new(Arc::clone(&store) as Arc<dyn PersistencePort>, None);

        let mut parent: Option<String> = None;

        for level in 0..depth {
            let id = engine
                .add_folder(&format!("Folder-{level}"), parent.as_deref(), None)
                .expect("add nested folder")
                .id;
            parent = Some(id);
        }

        let repo = EngineRepositoryLocation::local(format!("/tmp/deep-repo-{depth}"));
        let _ = engine.add(repo.clone(), parent.as_deref(), None);
        assert_eq!(engine.items().len(), 1);

        let reopened_store = FilePersistence::new(support, caches);
        let reopened_engine = BookmarkEngine::new(reopened_store, None);
        assert_eq!(
            reopened_engine.items().len(),
            1,
            "depth {depth}: root bookmark folder must survive restart"
        );
        assert!(
            reopened_engine.bookmark_for_location(&repo).is_some(),
            "depth {depth}: leaf repository must survive restart"
        );
    }

    // 2. 64 层旧书签树存量迁移成功且无损保留，而损坏的旧书签数据必须阻止迁移标记成功。
    let temp_deep = TempDir::new("spooky-storage-deep-legacy-migrate");
    let support_deep = temp_deep.path().join("support");
    let caches_deep = temp_deep.path().join("caches");
    let legacy_deep = Arc::new(LegacyMockPersistence::new(
        support_deep.clone(),
        caches_deep.clone(),
    ));

    let mut nested = Bookmark::repository(EngineRepositoryLocation::remote("srv", "/srv/deep"));

    for level in (0..64).rev() {
        let mut folder = Bookmark::folder(format!("Legacy-{level}"));
        folder.children.push(nested);
        nested = folder;
    }

    legacy_deep.set_data(
        BookmarkEngine::KEY,
        serde_json::to_vec(&vec![nested]).unwrap(),
    );
    legacy_deep.reset_mutation_counter();

    let migrated_deep = FilePersistence::with_legacy_fallback(
        support_deep.clone(),
        caches_deep.clone(),
        Some(Arc::clone(&legacy_deep) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(migrated_deep.is_migrated());
    assert_eq!(legacy_deep.mutation_count(), 0);

    let reopened_deep = FilePersistence::new(support_deep, caches_deep);
    let reopened_bm = BookmarkEngine::new(reopened_deep, None);
    assert_eq!(reopened_bm.items().len(), 1);
    assert_eq!(reopened_bm.repositories().len(), 1);

    // 3. 旧源存在无法解码的书签数据时，迁移必须失败且不生成 migration.json。
    let temp_bad = TempDir::new("spooky-storage-corrupt-legacy-bm");
    let support_bad = temp_bad.path().join("support");
    let caches_bad = temp_bad.path().join("caches");
    let legacy_bad = Arc::new(LegacyMockPersistence::new(
        support_bad.clone(),
        caches_bad.clone(),
    ));
    legacy_bad.set_data(BookmarkEngine::KEY, b"{ not valid bookmark json".to_vec());

    let bad_store = FilePersistence::with_legacy_fallback(
        support_bad.clone(),
        caches_bad,
        Some(legacy_bad),
        true,
    );
    assert!(!bad_store.is_migrated());
    assert!(!support_bad.join(MIGRATION_FILE_NAME).exists());
}

#[test]
fn deletions_during_failed_migration_persist_across_restart() {
    let temp = TempDir::new("spooky-storage-failed-migrate-delete");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");
    fs::create_dir_all(&support).expect("create support dir");

    let legacy = Arc::new(LegacyMockPersistence::new(support.clone(), caches.clone()));
    legacy.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([("/tmp/repo".to_owned(), 1_700_000_000.0)]),
    );
    legacy.set_string(ThemeEngine::DARK_KEY, "legacy-dark".to_owned());
    legacy.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);
    legacy.reset_mutation_counter();

    // 模拟上次迁移已将 repository-state.json 写入磁盘，但在写出 migration.json 前失败或崩溃。
    let partial_seed = FilePersistence::new(support.clone(), caches.clone());
    partial_seed.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([("/tmp/repo".to_owned(), 1_700_000_000.0)]),
    );
    assert!(
        support
            .join(StorageBucket::RepositoryState.file_name())
            .exists()
    );

    // 阻塞 migration.json 写入，模拟迁移重试再次失败。
    let marker_blocker = support.join(MIGRATION_FILE_NAME);
    fs::create_dir_all(&marker_blocker).expect("create marker dir blocker");

    let first_store = FilePersistence::with_legacy_fallback(
        support.clone(),
        caches.clone(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(!first_store.is_migrated());

    // 迁移失败期间删除自动归档检查记录：应同步从已落盘的部分分桶移除并持久化删除状态。
    first_store.remove_object(BranchArchivingEngine::LAST_CHECK_KEY);
    assert_eq!(
        first_store.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
        None
    );
    assert!(
        !support
            .join(StorageBucket::RepositoryState.file_name())
            .exists()
    );

    // 解除 migration.json 写入阻塞并重启重试迁移：已删除记录不得复活，其他旧配置完整迁入。
    fs::remove_dir(&marker_blocker).expect("remove marker blocker");

    let restarted = FilePersistence::with_legacy_fallback(
        support.clone(),
        caches.clone(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(restarted.is_migrated());
    assert_eq!(legacy.mutation_count(), 0);
    assert_eq!(
        restarted.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
        None
    );
    assert_eq!(
        restarted.string(ThemeEngine::DARK_KEY).as_deref(),
        Some("legacy-dark")
    );
    assert_eq!(
        restarted.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(500)
    );
}

#[test]
fn v1_to_v2_migration_backfills_double_click_action_without_overwriting_user_choice() {
    // 1. 已完成 v1 迁移且 settings.json 缺少 workingCopyDoubleClickAction 时，补写有效的旧值 openDiff，且不复活其他已删键。
    let temp_backfill = TempDir::new("spooky-storage-v1-v2-backfill");
    let support_a = temp_backfill.path().join("support");
    let caches_a = temp_backfill.path().join("caches");
    fs::create_dir_all(&support_a).expect("create support_a");

    fs::write(
        support_a.join(MIGRATION_FILE_NAME),
        br#"{"schemaVersion": 1, "completedVersion": 1}"#,
    )
    .expect("write v1 marker");

    let legacy_a = Arc::new(LegacyMockPersistence::new(
        support_a.clone(),
        caches_a.clone(),
    ));
    legacy_a.set_string("workingCopyDoubleClickAction", "openDiff".to_owned());
    legacy_a.set_string(ThemeEngine::DARK_KEY, "deleted-after-v1".to_owned());
    legacy_a.reset_mutation_counter();

    let upgraded_a = FilePersistence::with_legacy_fallback(
        support_a.clone(),
        caches_a.clone(),
        Some(Arc::clone(&legacy_a) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(upgraded_a.is_migrated());
    assert_eq!(legacy_a.mutation_count(), 0);
    assert_eq!(
        upgraded_a.string("workingCopyDoubleClickAction").as_deref(),
        Some("openDiff")
    );

    // 不得重新迁回 v1 之后已被删除的其他设置键。
    assert_eq!(upgraded_a.string(ThemeEngine::DARK_KEY), None);

    // 2. 升级后用户已主动设置 openFile 时，v1 -> v2 补偿迁移不得覆盖用户新选择。
    let temp_keep = TempDir::new("spooky-storage-v1-v2-preserve");
    let support_b = temp_keep.path().join("support");
    let caches_b = temp_keep.path().join("caches");

    let seed_b = FilePersistence::new(support_b.clone(), caches_b.clone());
    seed_b.set_string("workingCopyDoubleClickAction", "openFile".to_owned());
    fs::write(
        support_b.join(MIGRATION_FILE_NAME),
        br#"{"schemaVersion": 1, "completedVersion": 1}"#,
    )
    .expect("write v1 marker b");

    let legacy_b = Arc::new(LegacyMockPersistence::new(
        support_b.clone(),
        caches_b.clone(),
    ));
    legacy_b.set_string("workingCopyDoubleClickAction", "openDiff".to_owned());

    let upgraded_b =
        FilePersistence::with_legacy_fallback(support_b, caches_b, Some(legacy_b), true);
    assert!(upgraded_b.is_migrated());
    assert_eq!(
        upgraded_b.string("workingCopyDoubleClickAction").as_deref(),
        Some("openFile")
    );
}

#[test]
fn multiple_instances_merge_collection_engines_without_resurrecting_deletions() {
    let temp = TempDir::new("spooky-storage-collection-merge");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");

    let store_a = FilePersistence::new(support.clone(), caches.clone());
    let store_b = FilePersistence::new(support.clone(), caches.clone());
    let secrets = Arc::new(InMemorySecretStore::new());

    let core_a = CoreEngine::with_options(
        Arc::clone(&store_a) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn crate::engine::ports::SecretStorePort>,
        Arc::new(TestWorktreeReader),
        CoreEngineOptions::default(),
    );
    let core_b = CoreEngine::with_options(
        Arc::clone(&store_b) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn crate::engine::ports::SecretStorePort>,
        Arc::new(TestWorktreeReader),
        CoreEngineOptions::default(),
    );

    // 1. BookmarkEngine：双实例并发新增保留全部书签；实例 A 删除后过期实例 B 改名/新增不得复活已删书签。
    let folder_a = core_a
        .bookmarks
        .add_folder("FolderA", None, None)
        .expect("add folder A")
        .id;
    let folder_b = core_b
        .bookmarks
        .add_folder("FolderB", None, None)
        .expect("add folder B")
        .id;

    let after_add =
        BookmarkEngine::new(FilePersistence::new(support.clone(), caches.clone()), None);
    let names_after_add: Vec<String> = after_add.items().into_iter().map(|b| b.name).collect();
    assert_eq!(names_after_add, vec!["FolderA", "FolderB"]);

    let _ = core_a.bookmarks.delete(std::slice::from_ref(&folder_a));
    let _ = core_b.bookmarks.rename(&folder_a, "ShouldNotResurrect");
    let _folder_c = core_b.bookmarks.add_folder("FolderC", None, None);

    let after_delete =
        BookmarkEngine::new(FilePersistence::new(support.clone(), caches.clone()), None);
    let ids_after_delete: Vec<String> = after_delete.items().iter().map(|b| b.id.clone()).collect();
    let names_after_delete: Vec<String> =
        after_delete.items().into_iter().map(|b| b.name).collect();
    assert_eq!(names_after_delete, vec!["FolderB", "FolderC"]);
    assert!(ids_after_delete.contains(&folder_b));
    assert!(!ids_after_delete.contains(&folder_a));

    // 2. UserProfilesEngine：并发新增保留全部档案；过期实例写入不得复活另一实例已删档案。
    let profile_a = UserProfile {
        id: "11111111-1111-4111-8111-111111111111".to_owned(),
        title: "Work".to_owned(),
        name: "Alice".to_owned(),
        email: "alice@example.com".to_owned(),
        signing_key: None,
    };
    let profile_b = UserProfile {
        id: "22222222-2222-4222-8222-222222222222".to_owned(),
        title: "Personal".to_owned(),
        name: "Bob".to_owned(),
        email: "bob@example.com".to_owned(),
        signing_key: None,
    };
    let profile_c = UserProfile {
        id: "33333333-3333-4333-8333-333333333333".to_owned(),
        title: "OSS".to_owned(),
        name: "Carol".to_owned(),
        email: "carol@example.com".to_owned(),
        signing_key: None,
    };

    assert!(core_a.profiles.save(profile_a.clone()).is_ok());
    assert!(core_b.profiles.save(profile_b.clone()).is_ok());
    let _ = core_a.profiles.delete(&profile_a.id);
    assert!(core_b.profiles.save(profile_c.clone()).is_ok());

    let reopened_profiles =
        UserProfilesEngine::new(FilePersistence::new(support.clone(), caches.clone()), None);
    let profile_ids: Vec<String> = reopened_profiles
        .profiles()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(profile_ids, vec![profile_b.id, profile_c.id]);

    // 3. CustomToolbarButtonEngine：并发新增与删除不互相覆盖。
    let btn_a = CustomToolbarButton::new("BTN-A", "terminal", "Build", "cargo build");
    let btn_b = CustomToolbarButton::new("BTN-B", "hammer", "Test", "cargo test");
    let btn_c = CustomToolbarButton::new("BTN-C", "wrench", "Lint", "cargo clippy");

    let _ = core_a.toolbar_buttons.save(btn_a.clone());
    let _ = core_b.toolbar_buttons.save(btn_b.clone());
    let _ = core_a.toolbar_buttons.remove(&btn_a.id);
    let _ = core_b.toolbar_buttons.save(btn_c.clone());

    let reopened_buttons =
        CustomToolbarButtonEngine::new(FilePersistence::new(support.clone(), caches.clone()), None);
    let button_ids: Vec<String> = reopened_buttons
        .buttons()
        .into_iter()
        .map(|b| b.id)
        .collect();
    assert_eq!(button_ids, vec!["BTN-B", "BTN-C"]);

    // 4. HostingAccountsEngine：双实例并发新增保留双方账号；过期实例标记重认证不得复活已删账号。
    let acc_a = core_a
        .hosting_accounts
        .save_token(
            &HostingUser {
                username: "alice".to_owned(),
                name: Some("Alice".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "tok-a",
        )
        .expect("save acc_a");
    let acc_b = core_b
        .hosting_accounts
        .save_token(
            &HostingUser {
                username: "bob".to_owned(),
                name: Some("Bob".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "tok-b",
        )
        .expect("save acc_b");

    // 让 core_b 内存先缓存包含 acc_a 与 acc_b 的旧视图，随后 core_a 删除 acc_a。
    assert_eq!(core_b.hosting_accounts.items().len(), 2);
    let _ = core_a.hosting_accounts.remove(&acc_a.id);
    core_b
        .hosting_accounts
        .mark_needs_reauthentication(&acc_a.id);

    let acc_c = core_b
        .hosting_accounts
        .save_token(
            &HostingUser {
                username: "carol".to_owned(),
                name: Some("Carol".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "tok-c",
        )
        .expect("save acc_c");

    let reopened_accounts_core = CoreEngine::with_options(
        FilePersistence::new(support.clone(), caches.clone()) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn crate::engine::ports::SecretStorePort>,
        Arc::new(TestWorktreeReader),
        CoreEngineOptions::default(),
    );
    let usernames: Vec<String> = reopened_accounts_core
        .hosting_accounts
        .items()
        .into_iter()
        .map(|a| a.username)
        .collect();
    assert_eq!(usernames, vec![acc_b.username, acc_c.username]);

    // 5. PullRequestAssociations：双实例写入不同远端 URL 的关联记录全部保留。
    let _ = PullRequestAssociations::set(
        Some(PullRequestAssociation::new(
            acc_b.id.clone(),
            Some("org/repo-a".to_owned()),
        )),
        "https://github.com/org/repo-a.git",
        store_a.as_ref(),
    );
    let _ = PullRequestAssociations::set(
        Some(PullRequestAssociation::new(
            acc_c.id.clone(),
            Some("org/repo-b".to_owned()),
        )),
        "https://github.com/org/repo-b.git",
        store_b.as_ref(),
    );

    let reopened_store = FilePersistence::new(support, caches);
    let loaded_assoc = PullRequestAssociations::load(reopened_store.as_ref());
    assert_eq!(loaded_assoc.len(), 2);
    assert!(loaded_assoc.contains_key("https://github.com/org/repo-a.git"));
    assert!(loaded_assoc.contains_key("https://github.com/org/repo-b.git"));

    reopened_accounts_core.close();
    core_b.close();
    core_a.close();
}

#[test]
fn pending_migration_deletions_merge_across_instances_restarts_and_resets() {
    // 1. 两个并发未迁移实例分别删除不同键，最终迁移时两条删除都保留且未删键照常迁入。
    let temp_multi = TempDir::new("spooky-storage-pending-multi-instance");
    let support_a = temp_multi.path().join("support");
    let caches_a = temp_multi.path().join("caches");
    let legacy_a = Arc::new(LegacyMockPersistence::new(
        support_a.clone(),
        caches_a.clone(),
    ));
    legacy_a.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([("/tmp/repo".to_owned(), 1_700_000_000.0)]),
    );
    legacy_a.set_string(ThemeEngine::LIGHT_KEY, "legacy-light".to_owned());
    legacy_a.set_string(ThemeEngine::DARK_KEY, "legacy-dark".to_owned());
    legacy_a.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

    let inst_a = FilePersistence::with_legacy_fallback(
        support_a.clone(),
        caches_a.clone(),
        Some(Arc::clone(&legacy_a) as Arc<dyn PersistencePort>),
        false,
    );
    let inst_b = FilePersistence::with_legacy_fallback(
        support_a.clone(),
        caches_a.clone(),
        Some(Arc::clone(&legacy_a) as Arc<dyn PersistencePort>),
        false,
    );

    inst_a.remove_object(BranchArchivingEngine::LAST_CHECK_KEY);
    inst_b.remove_object(ThemeEngine::LIGHT_KEY);

    assert!(inst_a.migrate());
    let reopened_a = FilePersistence::new(support_a, caches_a);
    assert_eq!(
        reopened_a.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
        None
    );
    assert_eq!(reopened_a.string(ThemeEngine::LIGHT_KEY), None);
    assert_eq!(
        reopened_a.string(ThemeEngine::DARK_KEY).as_deref(),
        Some("legacy-dark")
    );
    assert_eq!(
        reopened_a.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(500)
    );

    // 2. 连续两次启动均遇到 migration.json 不可读/被阻塞并各自删除不同键，解除阻塞后两条删除均不丢失。
    let temp_restarts = TempDir::new("spooky-storage-pending-multi-restart");
    let support_b = temp_restarts.path().join("support");
    let caches_b = temp_restarts.path().join("caches");
    fs::create_dir_all(&support_b).expect("create support_b");
    let blocker_b = support_b.join(MIGRATION_FILE_NAME);
    fs::create_dir_all(&blocker_b).expect("create marker dir blocker b");

    let legacy_b = Arc::new(LegacyMockPersistence::new(
        support_b.clone(),
        caches_b.clone(),
    ));
    legacy_b.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([("/tmp/repo".to_owned(), 1_700_000_000.0)]),
    );
    legacy_b.set_string(ThemeEngine::LIGHT_KEY, "legacy-light".to_owned());
    legacy_b.set_string(ThemeEngine::DARK_KEY, "legacy-dark".to_owned());

    let run_1 = FilePersistence::with_legacy_fallback(
        support_b.clone(),
        caches_b.clone(),
        Some(Arc::clone(&legacy_b) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(!run_1.is_migrated());
    run_1.remove_object(BranchArchivingEngine::LAST_CHECK_KEY);

    // 第二次启动时 migration.json 仍被阻塞（migration_marker_unreadable = true），再删另一个键不得冲掉第一次的删除记录。
    let run_2 = FilePersistence::with_legacy_fallback(
        support_b.clone(),
        caches_b.clone(),
        Some(Arc::clone(&legacy_b) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(!run_2.is_migrated());
    run_2.remove_object(ThemeEngine::LIGHT_KEY);

    fs::remove_dir(&blocker_b).expect("remove marker blocker b");

    let run_3 = FilePersistence::with_legacy_fallback(
        support_b,
        caches_b,
        Some(Arc::clone(&legacy_b) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(run_3.is_migrated());
    assert_eq!(
        run_3.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY),
        None
    );
    assert_eq!(run_3.string(ThemeEngine::LIGHT_KEY), None);
    assert_eq!(
        run_3.string(ThemeEngine::DARK_KEY).as_deref(),
        Some("legacy-dark")
    );

    // 3. 实例 A 删除键后，实例 B 重新写入该键，随后由实例 A 完成迁移：重新写入的新值必须保留。
    let temp_reset = TempDir::new("spooky-storage-pending-unset-by-peer");
    let support_c = temp_reset.path().join("support");
    let caches_c = temp_reset.path().join("caches");
    let legacy_c = Arc::new(LegacyMockPersistence::new(
        support_c.clone(),
        caches_c.clone(),
    ));
    legacy_c.set_string(ThemeEngine::DARK_KEY, "legacy-dark".to_owned());

    let peer_a = FilePersistence::with_legacy_fallback(
        support_c.clone(),
        caches_c.clone(),
        Some(Arc::clone(&legacy_c) as Arc<dyn PersistencePort>),
        false,
    );
    let peer_b = FilePersistence::with_legacy_fallback(
        support_c.clone(),
        caches_c.clone(),
        Some(Arc::clone(&legacy_c) as Arc<dyn PersistencePort>),
        false,
    );

    peer_a.remove_object(ThemeEngine::DARK_KEY);
    peer_b.set_string(ThemeEngine::DARK_KEY, "fresh-dark".to_owned());

    assert!(peer_a.migrate());
    assert_eq!(
        peer_a.string(ThemeEngine::DARK_KEY).as_deref(),
        Some("fresh-dark")
    );
    let reopened_c = FilePersistence::new(support_c, caches_c);
    assert_eq!(
        reopened_c.string(ThemeEngine::DARK_KEY).as_deref(),
        Some("fresh-dark")
    );
}

#[test]
fn peer_completed_migration_reloads_disk_buckets_before_detaching_legacy() {
    // 1. 另一实例完成 v2 迁移后，后迁移实例调用 migrate() 必须先重载磁盘分桶再解绑旧源。
    let temp_v2 = TempDir::new("spooky-storage-peer-completed-v2");
    let support_a = temp_v2.path().join("support");
    let caches_a = temp_v2.path().join("caches");
    let legacy_a = Arc::new(LegacyMockPersistence::new(
        support_a.clone(),
        caches_a.clone(),
    ));
    legacy_a.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 750);
    legacy_a.set_string(ThemeEngine::DARK_KEY, "peer-dark".to_owned());
    let repo_a = EngineRepositoryLocation::local("/tmp/peer-migrated-repo");
    legacy_a.set_data(
        BookmarkEngine::KEY,
        serde_json::to_vec(&vec![Bookmark::repository(repo_a.clone())]).unwrap(),
    );

    let inst_a = FilePersistence::with_legacy_fallback(
        support_a.clone(),
        caches_a.clone(),
        Some(Arc::clone(&legacy_a) as Arc<dyn PersistencePort>),
        false,
    );
    assert!(!inst_a.is_migrated());

    let inst_b = FilePersistence::with_legacy_fallback(
        support_a,
        caches_a,
        Some(Arc::clone(&legacy_a) as Arc<dyn PersistencePort>),
        true,
    );
    assert!(inst_b.is_migrated());

    // inst_a 此前内存为空；发现其他实例已完成迁移后，应立刻能从内存读出全部已迁分桶而非丢失为 None。
    assert!(inst_a.migrate());
    assert!(inst_a.is_migrated());
    assert_eq!(
        inst_a.integer(EngineSettingsKey::HISTORY_PAGE_SIZE),
        Some(750)
    );
    assert_eq!(
        inst_a.string(ThemeEngine::DARK_KEY).as_deref(),
        Some("peer-dark")
    );
    let bm_a = BookmarkEngine::new(Arc::clone(&inst_a) as Arc<dyn PersistencePort>, None);
    assert!(bm_a.bookmark_for_location(&repo_a).is_some());

    // 2. 启动时未见迁移标记、之后另一实例刚完成 v1 迁移时，本实例执行 v1 -> v2 也必须重载其余分桶。
    let temp_v1 = TempDir::new("spooky-storage-peer-v1-to-v2");
    let support_b = temp_v1.path().join("support");
    let caches_b = temp_v1.path().join("caches");
    let legacy_b = Arc::new(LegacyMockPersistence::new(
        support_b.clone(),
        caches_b.clone(),
    ));
    legacy_b.set_string("workingCopyDoubleClickAction", "openDiff".to_owned());

    let inst_c = FilePersistence::with_legacy_fallback(
        support_b.clone(),
        caches_b.clone(),
        Some(Arc::clone(&legacy_b) as Arc<dyn PersistencePort>),
        false,
    );

    // 模拟另一进程刚刚写出 v1 分桶与 v1 迁移标记。
    let v1_seed = FilePersistence::new(support_b.clone(), caches_b);
    let repo_b = EngineRepositoryLocation::local("/tmp/v1-peer-repo");
    v1_seed.set_string(ThemeEngine::DARK_KEY, "v1-dark".to_owned());
    v1_seed.set_data(
        BookmarkEngine::KEY,
        serde_json::to_vec(&vec![Bookmark::repository(repo_b.clone())]).unwrap(),
    );
    fs::write(
        support_b.join(MIGRATION_FILE_NAME),
        br#"{"schemaVersion": 1, "completedVersion": 1}"#,
    )
    .expect("write v1 marker");

    assert!(inst_c.migrate());
    assert!(inst_c.is_migrated());
    assert_eq!(
        inst_c.string("workingCopyDoubleClickAction").as_deref(),
        Some("openDiff")
    );
    assert_eq!(
        inst_c.string(ThemeEngine::DARK_KEY).as_deref(),
        Some("v1-dark")
    );
    let bm_c = BookmarkEngine::new(Arc::clone(&inst_c) as Arc<dyn PersistencePort>, None);
    assert!(bm_c.bookmark_for_location(&repo_b).is_some());
}

#[test]
fn legacy_deep_json_data_bookmarks_decode_and_upgrade_cleanly() {
    for depth in [61usize, 62, 63, 64, 100] {
        let temp = TempDir::new(&format!("spooky-storage-legacy-jsondata-{depth}"));
        let support = temp.path().join("support");
        let caches = temp.path().join("caches");
        fs::create_dir_all(&support).expect("create support dir");

        let repo = EngineRepositoryLocation::remote("srv", format!("/srv/legacy-depth-{depth}"));
        let mut node = serde_json::json!({
            "id": generate_uuid_v4_upper(),
            "name": format!("Repo-{depth}"),
            "location": {
                "remote": {
                    "host": "srv",
                    "path": format!("/srv/legacy-depth-{depth}")
                }
            },
            "children": []
        });

        for level in (0..depth).rev() {
            node = serde_json::json!({
                "id": generate_uuid_v4_upper(),
                "name": format!("LegacyFolder-{level}"),
                "children": [node]
            });
        }

        // 手工构造历史版本直接以 jsonData 内嵌深层书签数组的 bookmarks.json 与 v1 迁移标记。
        let legacy_bucket = serde_json::json!({
            "schemaVersion": STORAGE_SCHEMA_VERSION,
            "values": {
                BookmarkEngine::KEY: {
                    "type": "jsonData",
                    "value": [node]
                }
            }
        });
        let bookmarks_path = support.join(StorageBucket::Bookmarks.file_name());
        fs::write(
            &bookmarks_path,
            serde_json::to_vec_pretty(&legacy_bucket).unwrap(),
        )
        .expect("write legacy jsonData bookmarks.json");
        fs::write(
            support.join(MIGRATION_FILE_NAME),
            br#"{"schemaVersion": 1, "completedVersion": 1}"#,
        )
        .expect("write v1 marker");

        // 历史文件可直接无损读取，不因标准 128 层递归上限被判定损坏。
        let store = FilePersistence::new(support.clone(), caches.clone());
        let engine = BookmarkEngine::new(Arc::clone(&store) as Arc<dyn PersistencePort>, None);
        assert_eq!(
            engine.items().len(),
            1,
            "depth {depth}: legacy jsonData root folder must load"
        );
        assert!(
            engine.bookmark_for_location(&repo).is_some(),
            "depth {depth}: legacy jsonData leaf repo must load"
        );

        // 修改保存后重新落盘为标准深度安全格式（base64Data），重启后仍完整可读。
        let _ = engine.add_folder("SiblingAfterUpgrade", None, None);

        let rewritten = fs::read(&bookmarks_path).expect("read rewritten bookmarks.json");
        assert!(
            serde_json::from_slice::<serde_json::Value>(&rewritten).is_ok(),
            "depth {depth}: rewritten bookmarks.json must decode within standard JSON depth"
        );

        let reopened = BookmarkEngine::new(FilePersistence::new(support, caches), None);
        assert_eq!(reopened.items().len(), 2);
        assert!(reopened.bookmark_for_location(&repo).is_some());
    }
}

#[test]
fn failed_writes_flush_on_recovery_without_clobbering_other_instances() {
    let temp = TempDir::new("spooky-storage-pending-write-recovery");
    let support = temp.path().join("support");
    let caches = temp.path().join("caches");

    let store_a = FilePersistence::new(support.clone(), caches.clone());
    let store_b = FilePersistence::new(support.clone(), caches.clone());

    store_a.set_string("sharedKey", "initial".to_owned());
    store_a.set_string("conflictKey", "initial".to_owned());

    // 用同名目录阻塞 .storage.lock，模拟锁获取短暂失败。
    let lock_path = support.join(STORAGE_LOCK_FILE_NAME);
    let _ = fs::remove_file(&lock_path);
    fs::create_dir_all(&lock_path).expect("create lock blocker dir");

    store_a.set_bool(EngineSettingsKey::FETCH_PRUNE, false);
    store_a.set_string("conflictKey", "fromA".to_owned());
    assert_eq!(store_a.bool(EngineSettingsKey::FETCH_PRUNE), Some(false));
    assert_eq!(store_a.string("conflictKey").as_deref(), Some("fromA"));

    // 解除锁阻塞后，另一实例先成功写入新键与同名冲突键。
    fs::remove_dir(&lock_path).expect("remove lock blocker dir");
    store_b.set_string("peerKey", "fromB".to_owned());
    store_b.set_string("conflictKey", "fromB".to_owned());

    // 实例 A 随后执行新的成功写入：非冲突缓冲键必须补写落盘，且不得覆盖实例 B 已落盘的新冲突值。
    store_a.set_bool(EngineSettingsKey::COMMIT_SIGN_OFF, true);

    let reopened = FilePersistence::new(support.clone(), caches.clone());
    for target in [&store_a, &reopened] {
        assert_eq!(target.bool(EngineSettingsKey::FETCH_PRUNE), Some(false));
        assert_eq!(target.bool(EngineSettingsKey::COMMIT_SIGN_OFF), Some(true));
        assert_eq!(target.string("peerKey").as_deref(), Some("fromB"));
        assert_eq!(target.string("conflictKey").as_deref(), Some("fromB"));
    }

    // 同步验证失败期间的 remove_object 在后续写入恢复时也会补删落盘。
    let _ = fs::remove_file(&lock_path);
    fs::create_dir_all(&lock_path).expect("create lock blocker dir for remove");
    store_a.remove_object("sharedKey");
    assert_eq!(store_a.string("sharedKey"), None);

    fs::remove_dir(&lock_path).expect("remove lock blocker dir for remove");
    store_a.set_bool(EngineSettingsKey::FETCH_ALL_REMOTES, true);

    let reopened_after_remove = FilePersistence::new(support, caches);
    assert_eq!(reopened_after_remove.string("sharedKey"), None);
    assert_eq!(
        reopened_after_remove.bool(EngineSettingsKey::FETCH_ALL_REMOTES),
        Some(true)
    );
}
