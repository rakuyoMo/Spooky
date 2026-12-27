//! 跨模块存储一致性、并发冲突、乐观暂存、重连核对与会话异步状态机确定性测试。

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

use crate::engine::CoreEngine;
use crate::engine::bookmarks::{BookmarkEngine, BookmarkMutationError};
use crate::engine::extension_states::{
    PreparedStashChanges, PreparedStashRefresh, StashSelectionId, StashStateEngine,
};
use crate::engine::file_persistence::wire::STORAGE_LOCK_FILE_NAME;
use crate::engine::file_persistence::{
    ClearExecutionOutcome, FilePersistence, PersistenceFlushOutcome, StorageBucket,
};
use crate::engine::file_views_state::{
    FileHistoryStateEngine, FileHistoryTarget, PreparedFileHistoryDetail,
};
use crate::engine::history_state::HistoryStateEngine;
use crate::engine::hosting_accounts::{HostingAccountStoreError, HostingAccountsEngine};
use crate::engine::operation::{OperationDescriptor, WorkingCopyOperationKind};
use crate::engine::ports::{
    InMemoryPersistence, InMemorySecretStore, PersistencePort, SecretStoreError, SecretStorePort,
    StorageCollectionError,
};
use crate::engine::profiles::{UserProfile, UserProfileError, UserProfilesEngine};
use crate::engine::pull_requests::{PrClock, RepositoryPullRequestStateEngine, TokioPrPollSleeper};
use crate::engine::revision_comparison::{
    ComparisonSide, PreparedComparisonChanges, PreparedComparisonDiff, RevisionComparisonEngine,
};
use crate::engine::session_connection::{InterruptedWriteRecord, RemoteRecoveryRecord};
use crate::engine::staging::{StatusRowId, WorkingCopyStagingEngine};
use crate::engine::storage::{BranchArchivingEngine, RemoteFetchTimesEngine};
use crate::engine::themes::{ThemeEngine, ThemeStoreError};
use crate::engine::toolbar::{CustomToolbarButton, CustomToolbarButtonEngine};
use crate::engine::wire::{EngineRepositoryLocation, generate_uuid_v4_upper};
use crate::history::{
    CommitDiffRaw, CommitFileChange, HistoryCommit, HistoryPageRaw, encode_history_records,
    parse_history_commits_indexed,
};
use crate::hosting::{
    HostingAuthentication, HostingClient, HostingError, HostingInstance, HostingRuntime,
    HostingUser, HttpRequest, HttpResponse, HttpTransport, PullRequestId,
};
use crate::references::remotes::RemoteConfiguration;
use crate::runtime::{CancelToken, runtime};
use crate::ssh::{RemoteRecoverySnapshot, SshConnectionState};
use crate::stash::{StashEntry, StashFileChange};
use crate::working_copy::{FileChange, StatusEntry, StatusEntryKind};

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
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 首次删除失败、后续删除成功的可控模拟钥匙串。
struct FailFirstRemoveSecretStore {
    /// 底层内存凭据存储。
    inner: InMemorySecretStore,

    /// 剩余需要强制返回失败的删除次数。
    fail_remove_once: AtomicBool,
}

impl FailFirstRemoveSecretStore {
    /// 创建首次删除失败的模拟钥匙串。
    fn new() -> Self {
        Self {
            inner: InMemorySecretStore::new(),
            fail_remove_once: AtomicBool::new(true),
        }
    }
}

impl SecretStorePort for FailFirstRemoveSecretStore {
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.inner.password(service, account)
    }

    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        self.inner.set_password(password, service, account)
    }

    fn remove_password(&self, service: &str, account: &str) {
        self.inner.remove_password(service, account);
    }

    fn try_remove_password(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        if self.fail_remove_once.swap(false, Ordering::SeqCst) {
            return Err(SecretStoreError::Exit(-25308));
        }

        self.inner.try_remove_password(service, account)
    }

    fn move_items(&self, source_service: &str, destination_service: &str) {
        self.inner.move_items(source_service, destination_service);
    }
}

/// 确定性手动推进时钟，供 PR 状态机缓存节流测试使用。
struct ManualClock {
    /// 当前 Unix 秒时间戳。
    now: Mutex<f64>,
}

impl ManualClock {
    /// 以指定初始时刻创建时钟。
    fn new(initial: f64) -> Self {
        Self {
            now: Mutex::new(initial),
        }
    }
}

impl PrClock for ManualClock {
    fn now_unix_secs(&self) -> f64 {
        *self.now.lock().expect("clock lock poisoned")
    }
}

/// 基于 `watch` 的一次性锁存门禁。
struct Latch {
    /// 门禁状态发送端。
    tx: watch::Sender<bool>,
}

impl Latch {
    /// 创建初始未触发的门禁。
    fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx }
    }

    /// 触发门禁并唤醒所有等待者。
    fn trip(&self) {
        self.tx.send_replace(true);
    }

    /// 等待门禁触发。
    async fn wait(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|&tripped| tripped).await;
    }
}

/// 异步 HTTP 桩处理闭包类型。
type AsyncHttpHandler = Arc<
    dyn Fn(
            HttpRequest,
            CancelToken,
        ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send>>
        + Send
        + Sync,
>;

/// 零 TCP 内存 HTTP 传输桩。
struct MockTransport {
    /// 异步请求处理闭包。
    handler: AsyncHttpHandler,

    /// 已收到的请求 URL 列表。
    urls: Mutex<Vec<String>>,
}

impl MockTransport {
    /// 以异步闭包构造传输桩。
    fn new<F>(handler: F) -> Arc<Self>
    where
        F: Fn(
                HttpRequest,
                CancelToken,
            )
                -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send>>
            + Send
            + Sync
            + 'static,
    {
        Arc::new(Self {
            handler: Arc::new(handler),
            urls: Mutex::new(Vec::new()),
        })
    }

    /// 返回累计发出的请求数量。
    fn call_count(&self) -> usize {
        self.urls.lock().expect("urls lock poisoned").len()
    }
}

impl HttpTransport for MockTransport {
    fn send(
        &self,
        request: HttpRequest,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send>> {
        self.urls
            .lock()
            .expect("urls lock poisoned")
            .push(request.url.clone());

        (self.handler)(request, cancel)
    }
}

/// 构造 `200 OK` JSON HTTP 响应。
fn ok_json(body: &str) -> HttpResponse {
    HttpResponse {
        status_code: 200,
        headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
        body: body.as_bytes().to_vec(),
    }
}

/// 构造单条 40 字符十六进制提交哈希。
fn fake_sha(seed: char) -> String {
    std::iter::repeat_n(seed, 40).collect()
}

/// 构造单条测试用 `HistoryCommit`。
fn sample_commit(id: &str, subject: &str) -> HistoryCommit {
    HistoryCommit {
        id: id.to_owned(),
        tree: fake_sha('9'),
        parents: vec![fake_sha('8')],
        author: "Alice".to_owned(),
        author_email: "alice@example.com".to_owned(),
        author_timestamp: 1_700_000_000,
        committer: "Alice".to_owned(),
        committer_email: "alice@example.com".to_owned(),
        commit_timestamp: 1_700_000_000,
        message: subject.to_owned(),
    }
}

/// 构造单条提交的 `HistoryPageRaw` 原始分页载荷。
fn single_commit_page_raw(id: &str, subject: &str) -> HistoryPageRaw {
    let raw = format!(
        "{id}\0{tree}\0{parent}\0Alice\0alice@example.com\01700000000\0Alice\0alice@example.com\01700000000\0{subject}\0",
        tree = fake_sha('9'),
        parent = fake_sha('8'),
    )
    .into_bytes();
    let indices = parse_history_commits_indexed(&raw).expect("parse synthetic commit page");
    let records = encode_history_records(&indices);

    HistoryPageRaw {
        raw_bytes: raw,
        records,
        has_more: false,
    }
}

/// 构造单条测试用 `CommitFileChange`。
fn sample_change(path: &str) -> CommitFileChange {
    CommitFileChange {
        path: path.to_owned(),
        original_path: None,
        status: "M".to_owned(),
        additions: Some(1),
        deletions: Some(0),
    }
}

/// 构造测试用 `CommitDiffRaw`。
fn sample_diff(patch_bytes: &[u8]) -> CommitDiffRaw {
    CommitDiffRaw {
        byte_count: patch_bytes.len(),
        patch: patch_bytes.to_vec(),
        parsed_diff: None,
        only_whitespace_changes: false,
    }
}

/// 构造测试用工作区已跟踪状态条目。
fn sample_tracked_entry(path: &str) -> StatusEntry {
    StatusEntry {
        kind: StatusEntryKind::Tracked,
        path: path.to_owned(),
        original_path: None,
        staged: None,
        unstaged: Some(FileChange::Modified),
        conflict: None,
    }
}

/// 构造共享主题目录的 `ThemeEngine` 实例。
fn make_theme_engine(themes_dir: &Path, support_dir: &Path, caches_dir: &Path) -> ThemeEngine {
    let persistence = FilePersistence::new(support_dir.to_path_buf(), caches_dir.to_path_buf());
    ThemeEngine::new(
        themes_dir.to_path_buf(),
        persistence as Arc<dyn PersistencePort>,
        Vec::new(),
        None,
        None,
    )
}

#[test]
fn theme_deleted_and_recreated_same_name_rejects_stale_update_rename_and_delete() {
    // 1. 同名重建后，旧实例执行 update 必须拒绝并刷新内存，且磁盘保留新主题内容。
    {
        let dir = TempDir::new("spooky-theme-recreate-update");
        let themes_dir = dir.path().join("Themes");
        let support_a = dir.path().join("support-a");
        let support_b = dir.path().join("support-b");
        let cache = dir.path().join("cache");

        let engine_a = make_theme_engine(&themes_dir, &support_a, &cache);
        let engine_b = make_theme_engine(&themes_dir, &support_b, &cache);

        let old_theme = engine_a.create("Solar", false).expect("A create Solar");
        engine_b.reload();
        engine_b.delete(&old_theme.id).expect("B delete Solar");

        let new_theme = engine_b.create("Solar", true).expect("B recreate Solar");
        assert_ne!(old_theme.id, new_theme.id);

        let update_res = engine_a.update(&old_theme.id, |theme| {
            theme.font_size = 24.0;
        });
        assert!(
            update_res.is_err(),
            "stale update against deleted-and-recreated same-name theme must return Err"
        );
        assert!(
            engine_a.themes().iter().any(|item| item.id == new_theme.id),
            "engine A must reload and observe new_id after rejecting stale update"
        );

        let reopened = make_theme_engine(&themes_dir, &support_b, &cache);
        let on_disk = reopened
            .themes()
            .into_iter()
            .find(|item| item.name == "Solar")
            .expect("recreated Solar must remain on disk");
        assert_eq!(on_disk.id, new_theme.id);
        assert_eq!(on_disk.font_size, new_theme.font_size);
    }

    // 2. 同名重建后，旧实例执行 rename 必须拒绝并刷新内存，且磁盘保留新主题文件。
    {
        let dir = TempDir::new("spooky-theme-recreate-rename");
        let themes_dir = dir.path().join("Themes");
        let support_a = dir.path().join("support-a");
        let support_b = dir.path().join("support-b");
        let cache = dir.path().join("cache");

        let engine_a = make_theme_engine(&themes_dir, &support_a, &cache);
        let engine_b = make_theme_engine(&themes_dir, &support_b, &cache);

        let old_theme = engine_a.create("Solar", false).expect("A create Solar");
        engine_b.reload();
        engine_b.delete(&old_theme.id).expect("B delete Solar");

        let new_theme = engine_b.create("Solar", true).expect("B recreate Solar");
        assert_ne!(old_theme.id, new_theme.id);

        let rename_res = engine_a.rename(&old_theme.id, "Lunar");
        assert!(
            rename_res.is_err(),
            "stale rename against deleted-and-recreated same-name theme must return Err"
        );
        assert!(
            engine_a.themes().iter().any(|item| item.id == new_theme.id),
            "engine A must reload and observe new_id after rejecting stale rename"
        );

        let reopened = make_theme_engine(&themes_dir, &support_b, &cache);
        let on_disk = reopened
            .themes()
            .into_iter()
            .find(|item| item.name == "Solar")
            .expect("recreated Solar must remain intact on disk");
        assert_eq!(on_disk.id, new_theme.id);
    }

    // 3. 同名重建后，旧实例执行 delete 必须拒绝并刷新内存，且不得误删新主题文件。
    {
        let dir = TempDir::new("spooky-theme-recreate-delete");
        let themes_dir = dir.path().join("Themes");
        let support_a = dir.path().join("support-a");
        let support_b = dir.path().join("support-b");
        let cache = dir.path().join("cache");

        let engine_a = make_theme_engine(&themes_dir, &support_a, &cache);
        let engine_b = make_theme_engine(&themes_dir, &support_b, &cache);

        let old_theme = engine_a.create("Solar", false).expect("A create Solar");
        engine_b.reload();
        engine_b.delete(&old_theme.id).expect("B delete Solar");

        let new_theme = engine_b.create("Solar", true).expect("B recreate Solar");
        assert_ne!(old_theme.id, new_theme.id);

        let delete_res = engine_a.delete(&old_theme.id);
        assert!(
            delete_res.is_err(),
            "stale delete against deleted-and-recreated same-name theme must return Err"
        );
        assert!(
            engine_a.themes().iter().any(|item| item.id == new_theme.id),
            "engine A must reload and observe new_id after rejecting stale delete"
        );

        let reopened = make_theme_engine(&themes_dir, &support_b, &cache);
        let on_disk = reopened
            .themes()
            .into_iter()
            .find(|item| item.name == "Solar")
            .expect("recreated Solar must NOT be deleted by stale engine A");
        assert_eq!(on_disk.id, new_theme.id);
    }
}

#[test]
fn theme_create_and_rename_do_not_clobber_concurrent_disk_file() {
    let dir = TempDir::new("spooky-theme-concurrent");
    let themes_dir = dir.path().join("Themes");
    let support_a = dir.path().join("support-a");
    let support_b = dir.path().join("support-b");
    let cache = dir.path().join("cache");

    let engine_a = make_theme_engine(&themes_dir, &support_a, &cache);
    let engine_b = make_theme_engine(&themes_dir, &support_b, &cache);

    let b_created = engine_b
        .create("New Theme", true)
        .expect("B create New Theme");
    let b_target = engine_b.create("Target", true).expect("B create Target");

    // A 未手动 reload，直接 `create("New Theme")` 不得覆盖 B 的文件，应自动避让唯一名。
    let a_created = engine_a
        .create("New Theme", false)
        .expect("A create New Theme");
    assert_eq!(
        a_created.name, "New Theme 2",
        "concurrent create must avoid clobbering B's New Theme file"
    );

    // A 将自身主题 rename 到 B 已占用的 Target，必须返回 NameInUse 且保留 B 的文件。
    let rename_res = engine_a.rename(&a_created.id, "Target");
    assert_eq!(
        rename_res,
        Err(ThemeStoreError::NameInUse("Target".to_owned())),
        "rename into concurrently created Target must fail with NameInUse"
    );

    let reopened = make_theme_engine(&themes_dir, &support_b, &cache);
    let ids_by_name: std::collections::HashMap<String, String> = reopened
        .themes()
        .into_iter()
        .map(|item| (item.name, item.id))
        .collect();

    assert_eq!(ids_by_name.get("New Theme"), Some(&b_created.id));
    assert_eq!(ids_by_name.get("Target"), Some(&b_target.id));
    assert_eq!(ids_by_name.get("New Theme 2"), Some(&a_created.id));
}

#[test]
fn direct_delete_profile_or_toolbar_button_rejects_unseen_concurrent_update() {
    let dir = TempDir::new("spooky-direct-delete-conflict");
    let cache = TempDir::new("spooky-direct-delete-conflict-cache");

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles_a = UserProfilesEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
    let toolbar_a =
        CustomToolbarButtonEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

    let initial_profile = UserProfile::new("A", "Alice", "alice@example.com", None);
    let profile_id = profiles_a
        .create(initial_profile)
        .expect("create initial profile")
        .profile
        .id;

    let initial_button = CustomToolbarButton::default_new("old", "echo old");
    let button_id = initial_button.id.clone();
    toolbar_a
        .save(initial_button)
        .expect("create initial toolbar button");

    // 独立实例 B 将档案标题 A 改为 B、工具栏按钮名称 old 改为 new 并落盘。
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let profiles_b = UserProfilesEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
    let toolbar_b =
        CustomToolbarButtonEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);

    let mut updated_profile = profiles_b.profiles()[0].clone();
    updated_profile.title = "B".to_owned();
    profiles_b.save(updated_profile).expect("B update profile");

    let mut updated_button = toolbar_b.buttons()[0].clone();
    updated_button.name = "new".to_owned();
    toolbar_b.save(updated_button).expect("B update button");

    // 持有旧快照的 A 直接删除，必须拒绝并发变更并返回 Conflict 且刷新内存列表。
    assert_eq!(
        profiles_a.delete(&profile_id),
        Err(UserProfileError::Conflict),
        "direct profile delete with stale snapshot must reject unseen concurrent update"
    );
    assert_eq!(profiles_a.profiles().len(), 1);
    assert_eq!(profiles_a.profiles()[0].title, "B");

    assert_eq!(
        toolbar_a.remove(&button_id),
        Err(StorageCollectionError::Conflict),
        "direct toolbar remove with stale snapshot must reject unseen concurrent update"
    );
    assert_eq!(toolbar_a.buttons().len(), 1);
    assert_eq!(toolbar_a.buttons()[0].name, "new");

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_profiles =
        UserProfilesEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    let reopened_toolbar =
        CustomToolbarButtonEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

    assert_eq!(reopened_profiles.profiles()[0].title, "B");
    assert_eq!(reopened_toolbar.buttons()[0].name, "new");
}

#[test]
fn direct_bookmark_rename_move_and_relocate_reject_unseen_concurrent_mutations() {
    // 1. 书签改名：B 已把文件夹名 A 改为 B，旧快照 A 改名为 C 必须返回 Conflict 且磁盘保留 B。
    {
        let dir = TempDir::new("spooky-bookmark-rename-conflict");
        let cache = TempDir::new("spooky-bookmark-rename-conflict-cache");

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        let folder_id = bm_a.add_folder("A", None, None).expect("add folder A").id;

        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        bm_b.rename(&folder_id, "B").expect("B rename A -> B");

        assert_eq!(
            bm_a.rename(&folder_id, "C"),
            Err(BookmarkMutationError::Conflict),
            "stale bookmark rename must return Conflict when folder was renamed concurrently"
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        assert_eq!(reopened_bm.items()[0].name, "B");
    }

    // 2. 书签移动：B 已将书签 X 移入文件夹 F1，旧快照 A 仍试图移入 F2 必须返回 Conflict 且磁盘保留 X 在 F1 下。
    {
        let dir = TempDir::new("spooky-bookmark-move-conflict");
        let cache = TempDir::new("spooky-bookmark-move-conflict-cache");

        let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        let f1_id = bm_a.add_folder("F1", None, None).expect("add F1").id;
        let f2_id = bm_a.add_folder("F2", None, None).expect("add F2").id;
        let x_id = bm_a
            .add(
                EngineRepositoryLocation::Local {
                    path: "/tmp/repo-x".to_owned(),
                },
                None,
                None,
            )
            .expect("add repo X")
            .id;

        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        bm_b.move_bookmarks(std::slice::from_ref(&x_id), Some(&f1_id), None)
            .expect("B move X into F1");

        assert_eq!(
            bm_a.move_bookmarks(std::slice::from_ref(&x_id), Some(&f2_id), None),
            Err(BookmarkMutationError::Conflict),
            "stale bookmark move must return Conflict when bookmark was moved concurrently"
        );

        let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let f1 = reopened_bm
            .items()
            .into_iter()
            .find(|item| item.id == f1_id)
            .expect("F1 exists");
        assert!(
            f1.children.iter().any(|child| child.id == x_id),
            "X must remain inside F1 on disk"
        );
    }
}

#[test]
fn clear_all_preserves_pending_credential_removal_tombstone_for_post_restart_retry() {
    let dir = TempDir::new("spooky-clear-credential-tombstone");
    let cache = TempDir::new("spooky-clear-credential-tombstone-cache");

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let secrets = Arc::new(FailFirstRemoveSecretStore::new());
    let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

    let accounts = HostingAccountsEngine::new(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::clone(&runtime_http),
        None,
        None,
    );

    let instance = HostingInstance::github();
    let user = HostingUser {
        username: "alice".to_owned(),
        name: Some("Alice".to_owned()),
        avatar_url: None,
    };
    let secret_token = "ghp_0123456789abcdefghijSUPERSECRET";

    let saved = accounts
        .save_token(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            secret_token,
        )
        .expect("save hosting account");

    // 首次删除凭据失败：活跃账号已移除，墓碑记录已持久化且不含令牌原文，旧凭据仍在钥匙串中。
    let remove_err = accounts
        .remove(&saved.id)
        .expect_err("first remove must fail credential cleanup");
    assert!(matches!(
        remove_err,
        HostingAccountStoreError::CredentialCleanupFailed(_)
    ));
    assert!(accounts.items().is_empty());

    // 确认磁盘存储文件绝不包含敏感令牌原文。
    for entry in fs::read_dir(dir.path()).expect("read support dir") {
        let path = entry.expect("dir entry").path();

        if path.is_file() {
            let text = fs::read_to_string(&path).unwrap_or_default();
            assert!(
                !text.contains(secret_token),
                "persisted storage file must never contain raw secret token"
            );
        }
    }

    // 执行全量清空后，待清理凭据墓碑必须仍然保留，以便重启后幂等重试清除钥匙串残留。
    assert_eq!(
        persistence.clear_all_outcome(),
        ClearExecutionOutcome::Succeeded
    );

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let reopened_accounts = HostingAccountsEngine::new(
        Arc::clone(&reopened) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        runtime_http,
        None,
        None,
    );

    let cleaned = reopened_accounts
        .retry_pending_credential_removals()
        .expect("post-restart retry should succeed");
    assert_eq!(
        cleaned, 1,
        "clear_all must preserve pending credential removal tombstone across restart"
    );

    // 确认模拟钥匙串中的旧凭据已被彻底移除。
    assert_eq!(
        secrets.password(&saved.keychain_service(), &saved.id),
        None,
        "stale secret must be removed from keychain after retry"
    );
}

#[test]
fn stage_fail_then_new_submit_before_refresh_drops_failed_override() {
    let engine = WorkingCopyStagingEngine::new();
    let entry_a = sample_tracked_entry("a.txt");
    let entry_b = sample_tracked_entry("b.txt");
    let row_a = StatusRowId::from_entry(&entry_a);
    let row_b = StatusRowId::from_entry(&entry_b);

    assert!(engine.submit(vec![entry_a], true, true));
    engine.mark_started();
    engine.fail_or_cancel();

    // 在前一批失败后的刷新尚未结算前，立即提交另一行 B 的暂存请求。
    assert!(engine.submit(vec![entry_b], true, true));
    engine.drop_overrides_if_not_waiting();

    let overrides = engine.overrides();
    assert!(
        !overrides.contains_key(&row_a),
        "failed row A override must not survive into a brand-new staging batch for row B"
    );
    assert_eq!(overrides.get(&row_b), Some(&true));
}

#[test]
fn same_second_reconnection_recovery_preserves_subsecond_timestamp_or_settles_verified() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();

    let location = EngineRepositoryLocation::Remote {
        host: "prod".to_owned(),
        path: "/srv/repo".to_owned(),
    };
    let (generation, _, _) = handle.open(location);
    handle.update_connection_state(Some(SshConnectionState::Unavailable));

    handle.record_interrupted_write(InterruptedWriteRecord {
        operation: OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit),
        branch: None,
        interrupted_at_unix_secs: 1_766_838_000.456,
        remote_references: std::collections::HashMap::new(),
    });

    let snapshot = RemoteRecoverySnapshot {
        raw_status_porcelain_v2: b"# branch.oid (initial)\0# branch.head main\0".to_vec(),
        index_locked: false,
        merging: false,
        rebasing: false,
        checked_at_unix_secs: 1_766_838_000,
        checked_at_unix_secs_f64: 1_766_838_000.890,
        remote_references: Vec::new(),
    };
    let recovery = RemoteRecoveryRecord::from_snapshot(&snapshot).expect("parse recovery snapshot");

    let outcome = handle
        .complete_reconnection_recovery(generation, Some(recovery), true)
        .expect("reconnection recovery outcome");

    assert!(
        outcome.verified_recovery.is_some(),
        "same-second recovery must settle as verified instead of failing subsecond truncation comparison"
    );
}

#[test]
fn cancelled_outer_load_list_and_detail_must_not_clobber_state_or_stick_loading() {
    let persistence = Arc::new(InMemoryPersistence::new(
        PathBuf::from("/tmp/spooky-pr-cancel-isolation"),
        PathBuf::from("/tmp/spooky-pr-cancel-isolation-cache"),
    ));
    let engine = Arc::new(RepositoryPullRequestStateEngine::new(
        persistence as Arc<dyn PersistencePort>,
    ));

    let gate = Arc::new(Latch::new());
    let entered = Arc::new(Latch::new());
    let gate_clone = Arc::clone(&gate);
    let entered_clone = Arc::clone(&entered);

    let transport = MockTransport::new(move |request, cancel| {
        let gate = Arc::clone(&gate_clone);
        let entered = Arc::clone(&entered_clone);

        Box::pin(async move {
            if request.url.contains("/pulls?") {
                entered.trip();
                tokio::select! {
                    () = cancel.cancelled() => return Err(HostingError::Cancelled),
                    () = gate.wait() => {}
                }

                return Ok(ok_json("[]"));
            }

            if request.url.contains("/pulls/2") {
                entered.trip();
                tokio::select! {
                    () = cancel.cancelled() => return Err(HostingError::Cancelled),
                    () = gate.wait() => {}
                }

                return Err(HostingError::Cancelled);
            }

            Ok(ok_json("[]"))
        })
    });

    let http_runtime = Arc::new(HostingRuntime::with_transport(transport));
    let client = Arc::new(HostingClient::with_static_token(
        HostingInstance::github(),
        "token",
        http_runtime,
    ));

    runtime().block_on(async {
        let existing_id = PullRequestId {
            instance: HostingInstance::github(),
            project: "org/repo".to_owned(),
            number: 1,
        };
        engine.select_item(Some(existing_id.clone()));

        // 先启动一个正在进行的正常列表加载，随后用一个已取消的 outer_cancel 调用 execute_load_list。
        let active_cancel = CancelToken::new();
        let engine_for_active = Arc::clone(&engine);
        let client_for_active = Arc::clone(&client);
        let active_task = tokio::spawn(async move {
            engine_for_active
                .execute_load_list("org/repo", client_for_active, None, &active_cancel)
                .await
        });

        entered.wait().await;

        let pre_cancelled = CancelToken::new();
        pre_cancelled.cancel();
        let cancelled_list_res = engine
            .execute_load_list("org/repo", Arc::clone(&client), None, &pre_cancelled)
            .await;
        assert!(matches!(cancelled_list_res, Err(HostingError::Cancelled)));

        // 放行原活跃列表请求：已取消调用绝不得取消原任务。
        gate.trip();
        let active_res = active_task.await.expect("active list task join");
        assert!(
            active_res.is_ok(),
            "already-cancelled execute_load_list must not cancel an in-flight active load"
        );

        // 对详情加载传入已取消令牌：既不得覆盖现有 selected_id，也不得让 is_loading_detail 卡在 true。
        engine.select_item(Some(existing_id.clone()));
        let cancelled_detail_res = engine
            .execute_load_detail(
                PullRequestId {
                    instance: HostingInstance::github(),
                    project: "org/repo".to_owned(),
                    number: 99,
                },
                Arc::clone(&client),
                None,
                None,
                &pre_cancelled,
            )
            .await;
        assert!(matches!(cancelled_detail_res, Err(HostingError::Cancelled)));

        let snap = engine.snapshot();
        assert_eq!(
            snap.selected_id,
            Some(existing_id),
            "already-cancelled execute_load_detail must not overwrite selected_id"
        );
        assert!(
            !snap.is_loading_detail,
            "cancelled execute_load_detail must not leave is_loading_detail stuck at true"
        );
    });
}

#[test]
fn load_members_first_caller_cancel_must_not_starve_second_waiter() {
    let persistence = Arc::new(InMemoryPersistence::new(
        PathBuf::from("/tmp/spooky-pr-members-singleflight"),
        PathBuf::from("/tmp/spooky-pr-members-singleflight-cache"),
    ));
    let engine = Arc::new(RepositoryPullRequestStateEngine::new(
        persistence as Arc<dyn PersistencePort>,
    ));

    let entered = Arc::new(Latch::new());
    let release = Arc::new(Latch::new());
    let entered_clone = Arc::clone(&entered);
    let release_clone = Arc::clone(&release);

    let transport = MockTransport::new(move |_request, cancel| {
        let entered = Arc::clone(&entered_clone);
        let release = Arc::clone(&release_clone);

        Box::pin(async move {
            entered.trip();
            tokio::select! {
                biased;

                () = cancel.cancelled() => return Err(HostingError::Cancelled),
                () = release.wait() => {}
            }

            Ok(ok_json(r#"[{"login":"alice","name":"Alice"}]"#))
        })
    });

    let http_runtime = Arc::new(HostingRuntime::with_transport(transport));
    let client = Arc::new(HostingClient::with_static_token(
        HostingInstance::github(),
        "token",
        http_runtime,
    ));

    runtime().block_on(async {
        let first_cancel = CancelToken::new();
        let first_engine = Arc::clone(&engine);
        let first_client = Arc::clone(&client);
        let first_cancel_clone = first_cancel.clone();

        let first_task = tokio::spawn(async move {
            first_engine
                .execute_load_members("org/repo", first_client, None, &first_cancel_clone)
                .await
        });

        entered.wait().await;

        let second_cancel = CancelToken::new();
        let second_engine = Arc::clone(&engine);
        let second_client = Arc::clone(&client);

        let second_task = tokio::spawn(async move {
            second_engine
                .execute_load_members("org/repo", second_client, None, &second_cancel)
                .await
        });

        // 确定性等待第二个调用方进入单飞复等通道。
        engine.wait_for_member_waiters(1).await;

        // 先取消首个调用方并等其退出，再放行后端，确保第二个活跃等待者仍拿到完整成员列表。
        first_cancel.cancel();
        let _ = first_task.await.expect("first task join");
        release.trip();

        let second_members = second_task.await.expect("second task join");

        assert_eq!(
            second_members.len(),
            1,
            "second waiter must still receive full member list when first caller cancels"
        );
        assert_eq!(second_members[0].username, "alice");
    });
}

#[test]
fn branch_requests_failure_cancel_not_throttled_and_select_remote_clears_caches() {
    let persistence = Arc::new(InMemoryPersistence::new(
        PathBuf::from("/tmp/spooky-pr-branch-cache"),
        PathBuf::from("/tmp/spooky-pr-branch-cache-dir"),
    ));
    let clock = Arc::new(ManualClock::new(1_700_000_000.0));
    let engine = RepositoryPullRequestStateEngine::with_dependencies(
        persistence as Arc<dyn PersistencePort>,
        clock,
        Arc::new(TokioPrPollSleeper),
        None,
        None,
        None,
    );

    let attempt = Arc::new(AtomicUsize::new(0));
    let attempt_clone = Arc::clone(&attempt);

    let transport = MockTransport::new(move |request, _cancel| {
        let attempt = Arc::clone(&attempt_clone);

        Box::pin(async move {
            if request.url.contains("/pulls?") {
                let n = attempt.fetch_add(1, Ordering::SeqCst);

                if n == 0 {
                    return Err(HostingError::Server {
                        status: 503,
                        message: "transient failure".to_owned(),
                    });
                }

                return Ok(ok_json("[]"));
            }

            if request.url.contains("/issues?") {
                return Ok(ok_json(r#"[{"number":7,"title":"Issue 7"}]"#));
            }

            if request.url.contains("/collaborators") || request.url.contains("/contributors") {
                return Ok(ok_json(r#"[{"login":"alice","name":"Alice"}]"#));
            }

            Ok(ok_json("[]"))
        })
    });

    let http_runtime = Arc::new(HostingRuntime::with_transport(
        Arc::clone(&transport) as Arc<dyn HttpTransport>
    ));
    let client = Arc::new(HostingClient::with_static_token(
        HostingInstance::github(),
        "token",
        http_runtime,
    ));

    runtime().block_on(async {
        // 1. 首次 execute_load_branch_requests 失败后，立即重试不得被 60 秒节流跳过。
        engine
            .execute_load_branch_requests(
                "org/repo",
                Arc::clone(&client),
                None,
                None,
                &CancelToken::new(),
            )
            .await;
        assert!(engine.snapshot().branch_requests_failure.is_some());

        engine
            .execute_load_branch_requests(
                "org/repo",
                Arc::clone(&client),
                None,
                None,
                &CancelToken::new(),
            )
            .await;

        assert_eq!(
            attempt.load(Ordering::SeqCst),
            2,
            "immediate retry after branch_requests failure must not be throttled for 60s"
        );
        assert!(engine.snapshot().branch_requests.is_some());
        assert!(engine.snapshot().branch_requests_failure.is_none());

        // 2. 写入 issue_cache 与 member_cache 后切换远端，必须清空旧远端三类缓存。
        let _ = engine
            .execute_load_open_issues(
                "org/repo",
                Arc::clone(&client),
                None,
                None,
                &CancelToken::new(),
            )
            .await;
        let _ = engine
            .execute_load_members("org/repo", Arc::clone(&client), None, &CancelToken::new())
            .await;

        engine.set_remotes(vec![
            RemoteConfiguration {
                name: "origin".to_owned(),
                urls: vec!["https://github.com/org/repo.git".to_owned()],
                push_urls: Vec::new(),
                fetch_refspecs: Vec::new(),
                push_refspecs: Vec::new(),
                skips_fetch_all: false,
            },
            RemoteConfiguration {
                name: "upstream".to_owned(),
                urls: vec!["https://github.com/org/upstream.git".to_owned()],
                push_urls: Vec::new(),
                fetch_refspecs: Vec::new(),
                push_refspecs: Vec::new(),
                skips_fetch_all: false,
            },
        ]);

        assert!(engine.select_remote("upstream"));
        assert!(
            engine.snapshot().branch_requests.is_none(),
            "select_remote must clear stale branch_requests cache"
        );

        let calls_before = transport.call_count();
        let _ = engine
            .execute_load_open_issues(
                "org/repo",
                Arc::clone(&client),
                None,
                None,
                &CancelToken::new(),
            )
            .await;
        let _ = engine
            .execute_load_members("org/repo", Arc::clone(&client), None, &CancelToken::new())
            .await;

        assert!(
            transport.call_count() >= calls_before + 2,
            "select_remote must clear issue_cache and member_cache so subsequent loads hit network"
        );
    });
}

#[test]
fn stash_fail_diff_read_after_reload_diffs_must_not_clear_new_loading_path() {
    let persistence = Arc::new(InMemoryPersistence::new(
        PathBuf::from("/tmp/spooky-stash-diff-ticket"),
        PathBuf::from("/tmp/spooky-stash-diff-ticket-cache"),
    ));
    let engine = StashStateEngine::new(persistence as Arc<dyn PersistencePort>);

    let stash_id = fake_sha('1');
    let entry = StashEntry {
        index: 0,
        id: stash_id.clone(),
        parents: vec![fake_sha('2')],
        date_unix: 1_700_000_000,
        subject: "WIP on main: stash 0".to_owned(),
    };

    let refresh_ticket = engine.begin_refresh().expect("begin refresh");
    engine.commit_refresh_read(
        &refresh_ticket,
        &PreparedStashRefresh {
            entries: vec![entry],
        },
        false,
    );

    engine.set_selected_ids(vec![StashSelectionId::new(0, stash_id.clone())]);

    let changes_ticket = engine.begin_load_changes().expect("begin load changes");
    engine.commit_changes_read(
        &changes_ticket,
        &PreparedStashChanges {
            commit: Some(sample_commit(&stash_id, "WIP")),
            files: vec![StashFileChange {
                commit: stash_id,
                file: sample_change("src/lib.rs"),
                is_untracked: false,
            }],
        },
        false,
    );

    let ticket_1 = engine
        .begin_load_diff("src/lib.rs", false)
        .expect("begin ticket 1");
    let _ = engine.reload_diffs();
    let _ticket_2 = engine
        .begin_load_diff("src/lib.rs", false)
        .expect("begin ticket 2");

    // 已被 reload_diffs 取消的旧 ticket_1 收尾失败，不得清除新 ticket_2 的 loading_paths。
    let still_valid = engine.fail_diff_read(&ticket_1);
    assert!(
        !still_valid,
        "stale cancelled ticket_1 must not be treated as active"
    );
    assert!(
        engine
            .snapshot()
            .loading_paths
            .contains(&"src/lib.rs".to_owned()),
        "stale ticket_1 fail_diff_read must not clear ticket_2 loading_paths"
    );
}

#[test]
fn history_fail_diff_read_after_large_diff_replaces_refresh_must_not_clear_loading_path() {
    let persistence = Arc::new(InMemoryPersistence::new(
        PathBuf::from("/tmp/spooky-history-diff-ticket"),
        PathBuf::from("/tmp/spooky-history-diff-ticket-cache"),
    ));
    let engine = HistoryStateEngine::new(persistence as Arc<dyn PersistencePort>);

    let commit_id = fake_sha('3');
    engine.show_commit(Some(sample_commit(&commit_id, "Commit 3")));
    engine.set_changes(vec![sample_change("large.bin")]);

    // 先发起静默刷新 ticket_1（不加入 loading_paths），随后发起 show_large ticket_2（取消 ticket_1 并加入 loading_paths）。
    let ticket_1 = engine
        .prepare_load_diff("large.bin", false, true)
        .expect("silent refresh ticket_1");
    let _ticket_2 = engine
        .prepare_load_diff("large.bin", true, false)
        .expect("show_large ticket_2");

    let fail_outcome = engine.fail_diff_read(&ticket_1, true);
    assert!(
        !fail_outcome.loading_removed,
        "stale silent refresh ticket_1 must not remove ticket_2 from loading_paths"
    );
    assert!(
        engine
            .snapshot()
            .loading_paths
            .contains(&"large.bin".to_owned()),
        "ticket_2 must remain in loading_paths after stale ticket_1 fails"
    );
}

#[test]
fn file_history_update_head_none_invalidates_detail_and_failed_reload_allows_retry() {
    let persistence = Arc::new(InMemoryPersistence::new(
        PathBuf::from("/tmp/spooky-file-history-head"),
        PathBuf::from("/tmp/spooky-file-history-head-cache"),
    ));
    let engine = FileHistoryStateEngine::new(persistence as Arc<dyn PersistencePort>);

    let h1 = fake_sha('a');
    let h2 = fake_sha('b');
    let open_outcome = engine.open("README.md", Some(&h1));
    let open_ticket = open_outcome.ticket.expect("open ticket");

    engine.apply_first_page_with_has_more(
        &open_ticket,
        "README.md".to_owned(),
        Some(false),
        single_commit_page_raw(&h1, "Initial"),
        1,
    );
    engine.set_selected_id(Some(h1.clone()));

    let detail_ticket = engine
        .prepare_load_detail(false, true, false)
        .ticket
        .expect("detail ticket");

    // 1. update_head(None, ...) 必须作废在途详情票据，使其 commit_detail_read 被拒绝。
    let none_outcome = engine
        .update_head(None, true)
        .expect("update_head(None) triggers reload outcome");
    assert!(none_outcome.head_missing);

    let commit_res = engine.commit_detail_read(
        &detail_ticket,
        &PreparedFileHistoryDetail {
            target: FileHistoryTarget {
                current: None,
                parent: None,
            },
            diff: Some(sample_diff(b"diff --git a/README.md b/README.md\n")),
            content: None,
            files: None,
        },
        false,
    );
    assert!(
        !commit_res.applied,
        "update_head(None) must invalidate in-flight detail ticket so commit_detail_read is rejected"
    );

    // 2. update_head(Some(h2)) 重载失败后，再次 update_head(Some(h2)) 必须允许重新触发加载而非早退。
    let first_h2 = engine
        .update_head(Some(&h2), true)
        .expect("first update_head(h2)");
    let h2_ticket = first_h2.ticket.expect("h2 ticket");
    assert!(engine.finish_reload_failed(&h2_ticket));

    let retry_h2 = engine.update_head(Some(&h2), true);
    assert!(
        retry_h2.is_some(),
        "failed update_head(h2) must allow retrying update_head(h2) instead of early-returning None"
    );
}

#[test]
fn revision_comparison_late_non_large_diff_must_not_overwrite_show_large_diff() {
    let persistence = Arc::new(InMemoryPersistence::new(
        PathBuf::from("/tmp/spooky-revision-comparison-diff"),
        PathBuf::from("/tmp/spooky-revision-comparison-diff-cache"),
    ));
    let engine = RevisionComparisonEngine::new(persistence as Arc<dyn PersistencePort>);

    engine.open(
        ComparisonSide {
            id: fake_sha('1'),
            title: "base".to_owned(),
        },
        ComparisonSide {
            id: fake_sha('2'),
            title: "target".to_owned(),
        },
    );

    let changes_ticket = engine
        .prepare_load_changes()
        .expect("prepare comparison changes");
    engine.commit_changes_read(
        &changes_ticket,
        &PreparedComparisonChanges {
            files: vec![sample_change("huge.txt")],
        },
        false,
    );

    let ticket_1 = engine
        .prepare_load_diff("huge.txt", false)
        .expect("non-large diff ticket_1");
    let ticket_2 = engine
        .prepare_load_diff("huge.txt", true)
        .expect("show_large diff ticket_2");

    let full_diff = sample_diff(b"FULL_LARGE_DIFF_PAYLOAD");
    let truncated_diff = sample_diff(b"");

    assert_eq!(
        engine.commit_diff_read(
            &ticket_2,
            &PreparedComparisonDiff {
                diff: full_diff.clone(),
            },
            false,
        ),
        Some(full_diff.clone())
    );

    // 迟到的旧 ticket_1 不得覆盖新 ticket_2 已提交的大 Diff 内容。
    let late_commit = engine.commit_diff_read(
        &ticket_1,
        &PreparedComparisonDiff {
            diff: truncated_diff,
        },
        false,
    );
    assert!(
        late_commit.is_none(),
        "late non-large diff ticket_1 must be rejected after show_large ticket_2"
    );
    assert_eq!(
        engine.diff("huge.txt"),
        Some(full_diff),
        "diffs[path] must preserve show_large diff from ticket_2"
    );
}

#[cfg(unix)]
#[test]
fn theme_engine_reload_tracks_dangling_symlink_add_and_remove() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("spooky-theme-dangling-symlink");
    let cache = TempDir::new("spooky-theme-dangling-symlink-cache");
    let themes_dir = dir.path().join("Themes");
    fs::create_dir_all(&themes_dir).expect("create Themes dir");

    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let engine = ThemeEngine::new(
        themes_dir.clone(),
        persistence as Arc<dyn PersistencePort>,
        Vec::new(),
        None,
        None,
    );
    assert!(engine.invalid_files().is_empty());

    // 在初次扫描后创建指向不存在目标的悬空符号链接，reload 必须检测到变更并将其纳入 invalid_files。
    let broken_path = themes_dir.join("Broken.spookytheme");
    symlink(themes_dir.join("DoesNotExist.spookytheme"), &broken_path)
        .expect("create dangling theme symlink");

    assert!(
        engine.reload(),
        "reload must return true when a dangling .spookytheme symlink is added"
    );
    assert!(
        engine.invalid_files().contains(&broken_path),
        "dangling symlink must appear in invalid_files after reload"
    );

    // 移除悬空符号链接后再次 reload，invalid_files 必须清空。
    fs::remove_file(&broken_path).expect("remove dangling theme symlink");

    assert!(
        engine.reload(),
        "reload must return true when a dangling .spookytheme symlink is removed"
    );
    assert!(
        engine.invalid_files().is_empty(),
        "invalid_files must clear after dangling symlink is removed"
    );
}

#[test]
fn monotonic_max_timestamp_dictionaries_merge_on_pending_replay() {
    let dir = TempDir::new("spooky-monotonic-dict-replay");
    let cache = TempDir::new("spooky-monotonic-dict-replay-cache");
    let lock_path = dir.path().join(STORAGE_LOCK_FILE_NAME);
    let repo = EngineRepositoryLocation::Local {
        path: "/tmp/spooky-monotonic-repo".to_owned(),
    };

    let p_a = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

    // 1. 写入初始时间戳 100.0。
    RemoteFetchTimesEngine::record("origin", &repo, 100.0, p_a.as_ref());
    BranchArchivingEngine::record_check(&repo, p_a.as_ref(), 100.0);

    // 2. 锁阻塞期间原实例排队写入更新时间戳 200.0。
    let _ = fs::remove_file(&lock_path);
    fs::create_dir_all(&lock_path).expect("block storage lock");
    RemoteFetchTimesEngine::record("origin", &repo, 200.0, p_a.as_ref());
    BranchArchivingEngine::record_check(&repo, p_a.as_ref(), 200.0);
    fs::remove_dir_all(&lock_path).expect("unblock storage lock");

    // 3. 解锁后另一实例写入中间时间戳 150.0。
    let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    RemoteFetchTimesEngine::record("origin", &repo, 150.0, p_b.as_ref());
    BranchArchivingEngine::record_check(&repo, p_b.as_ref(), 150.0);

    // 4. 原实例冲刷重放后，磁盘与内存均应收敛为单调最大值 200.0，而非被当作冲突丢弃回退为 150.0。
    assert_eq!(
        p_a.flush_pending_writes_outcome(),
        PersistenceFlushOutcome::Succeeded
    );

    let reopened = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &repo, p_a.as_ref()),
        Some(200.0),
        "in-memory remote fetch time must converge to monotonic max 200.0"
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &repo, reopened.as_ref()),
        Some(200.0),
        "on-disk remote fetch time must converge to monotonic max 200.0"
    );

    let mem_checks = p_a
        .double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY)
        .expect("in-memory autoArchiveLastCheck");
    let disk_checks = reopened
        .double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY)
        .expect("on-disk autoArchiveLastCheck");
    assert_eq!(
        mem_checks.get(&repo.display_path()).copied(),
        Some(200.0),
        "in-memory autoArchiveLastCheck must converge to monotonic max 200.0"
    );
    assert_eq!(
        disk_checks.get(&repo.display_path()).copied(),
        Some(200.0),
        "on-disk autoArchiveLastCheck must converge to monotonic max 200.0"
    );
}

#[test]
fn retry_pending_credential_removals_after_clear_all_removes_empty_bucket_file() {
    // 场景 1：经 retry_pending_credential_removals() 清理最后一条墓碑后移除空的 hosting-accounts.json。
    {
        let dir = TempDir::new("spooky-tombstone-empty-file");
        let cache = TempDir::new("spooky-tombstone-empty-file-cache");

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let secrets = Arc::new(FailFirstRemoveSecretStore::new());
        let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));
        let accounts = HostingAccountsEngine::new(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            runtime_http,
            None,
            None,
        );

        let instance = HostingInstance::github();
        let user = HostingUser {
            username: "octocat".to_owned(),
            name: Some("Octocat".to_owned()),
            avatar_url: None,
        };
        let added = accounts
            .save_token(
                &user,
                &instance,
                HostingAuthentication::PersonalAccessToken,
                "ghp_secret_token",
            )
            .expect("add hosting account");

        // 首次删除因钥匙串失败留下墓碑。
        let remove_err = accounts
            .remove(&added.id)
            .expect_err("first remove should fail keychain cleanup and leave tombstone");
        assert!(matches!(
            remove_err,
            HostingAccountStoreError::CredentialCleanupFailed(_)
        ));

        // 全量清空保留墓碑单键，不留账号键。
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::Succeeded
        );
        let bucket_path = persistence.bucket_path(StorageBucket::HostingAccounts);
        assert!(
            bucket_path.exists(),
            "hosting-accounts.json must remain while tombstone is pending"
        );

        // 钥匙串恢复后重试清理最后一条墓碑，空的 hosting-accounts.json 必须被干净删除。
        let cleaned = accounts
            .retry_pending_credential_removals()
            .expect("retry credential cleanup should succeed");
        assert_eq!(cleaned, 1);
        assert!(
            !bucket_path.exists(),
            "hosting-accounts.json must be removed once accounts are missing and last tombstone is cleared"
        );
    }

    // 场景 2：经单账号 remove(&account_id)（情况 B）清理最后一条墓碑后同样移除空的 hosting-accounts.json，
    // 不写回空的 `{"hostingAccounts": []}`。
    {
        let dir = TempDir::new("spooky-tombstone-empty-file-remove");
        let cache = TempDir::new("spooky-tombstone-empty-file-remove-cache");

        let persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let secrets = Arc::new(FailFirstRemoveSecretStore::new());
        let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));
        let accounts = HostingAccountsEngine::new(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            runtime_http,
            None,
            None,
        );

        let instance = HostingInstance::github();
        let user = HostingUser {
            username: "octocat".to_owned(),
            name: Some("Octocat".to_owned()),
            avatar_url: None,
        };
        let added = accounts
            .save_token(
                &user,
                &instance,
                HostingAuthentication::PersonalAccessToken,
                "ghp_secret_token",
            )
            .expect("add hosting account");

        // 首次删除因钥匙串失败留下墓碑。
        let remove_err = accounts
            .remove(&added.id)
            .expect_err("first remove should fail keychain cleanup and leave tombstone");
        assert!(matches!(
            remove_err,
            HostingAccountStoreError::CredentialCleanupFailed(_)
        ));

        // 全量清空保留墓碑单键，移除 hostingAccounts 键。
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::Succeeded
        );
        let bucket_path = persistence.bucket_path(StorageBucket::HostingAccounts);
        assert!(
            bucket_path.exists(),
            "hosting-accounts.json must remain while tombstone is pending"
        );

        // 钥匙串恢复后直接调用 remove(&added.id) 清理最后一条墓碑，空的 hosting-accounts.json 必须被干净删除。
        let removed = accounts
            .remove(&added.id)
            .expect("single-account remove retry should succeed");
        assert!(removed);
        assert!(
            !bucket_path.exists(),
            "hosting-accounts.json must be removed after remove() clears last tombstone when hostingAccounts is missing"
        );
    }
}
