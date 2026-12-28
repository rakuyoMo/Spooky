//! 托管账号凭据修订号删除冲突、全量清空凭据墓碑与主机别名锚点保护，
//! 以及 SSH 主机别名跨存储分步迁移、故障注入与跨重启恢复测试。

use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::Notify;

use crate::engine::bookmarks::BookmarkEngine;
use crate::engine::credentials::{PullRequestAssociation, PullRequestAssociations};
use crate::engine::file_persistence::wire::STORAGE_LOCK_FILE_NAME;
use crate::engine::file_persistence::{
    ClearExecutionOutcome, ClearRetryOutcome, FilePersistence, PersistenceFlushOutcome,
    StorageBucket,
};
use crate::engine::host_aliases::{
    HostAliasMigrationOutcome, HostAliasRecordsEngine, HostAliasSshConfigBaseline,
};
use crate::engine::hosting_accounts::{
    HostingAccountStoreError, HostingAccountsEngine, OAuthRenewer,
};
use crate::engine::mount_state::ServerLocalLocation;
use crate::engine::ports::{
    DictionaryUpdateStatus, InMemoryPersistence, InMemorySecretStore, PersistenceDisposition,
    PersistencePort, SecretStoreError, SecretStorePort,
};
use crate::engine::wire::EngineRepositoryLocation;
use crate::hosting::{
    HostingAuthentication, HostingError, HostingInstance, HostingRuntime, HostingUser, OAuthToken,
};
use crate::runtime::CancelToken;

/// 临时目录夹具，析构时恢复权限并递归清理。
struct TempDir {
    /// 隔离临时目录路径。
    path: PathBuf,
}

impl TempDir {
    /// 创建带进程号与递增计数的唯一临时目录。
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    /// 返回临时目录路径引用。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            if let Ok(entries) = fs::read_dir(&self.path) {
                for entry in entries.flatten() {
                    let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o700));
                }
            }
        }

        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 用同名非空目录阻塞锁路径（确定性模拟锁获取失败）。
fn block_lock_with_dir(lock_path: &Path) {
    let _ = fs::remove_file(lock_path);
    fs::create_dir_all(lock_path).expect("create blocking lock dir");
    fs::write(lock_path.join("blocker"), b"blocked").expect("write lock blocker");
}

/// 解除目录占位阻塞。
fn unblock_lock_dir(lock_path: &Path) {
    let _ = fs::remove_dir_all(lock_path);
}

/// 确定性单次异步门闩（严禁依赖延时或墙钟等待）。
struct Latch {
    /// 是否已放行。
    tripped: AtomicBool,

    /// 唤醒全部等待方。
    notify: Notify,
}

impl Latch {
    /// 构造未触发的门闩。
    fn new() -> Self {
        Self {
            tripped: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    /// 触发门闩并唤醒所有等待任务。
    fn trip(&self) {
        self.tripped.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// 等待直至门闩被触发。
    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();

            if self.tripped.load(Ordering::SeqCst) {
                return;
            }

            notified.await;
        }
    }
}

/// 可统计读写删调用次数与按次注入确定性故障的安全凭据存储桩。
struct CountingFaultSecretStore {
    /// 底层内存凭据存储。
    inner: InMemorySecretStore,

    /// `set_password` 总调用次数。
    set_calls: AtomicUsize,

    /// `try_remove_password` / `remove_password` 总调用次数。
    remove_calls: AtomicUsize,

    /// 是否令下一次 `set_password` 失败。
    fail_next_set: AtomicBool,

    /// 是否令下一次 `try_remove_password` 失败。
    fail_next_remove: AtomicBool,

    /// 若设置，命中指定 `service` 的下一次 `read_password` 返回错误。
    fail_next_read_service: Mutex<Option<String>>,

    /// 可选回调：在 `try_remove_password` 真正删除成功后立即触发（用于在进度更新前阻塞锁）。
    on_remove_succeeded: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl CountingFaultSecretStore {
    /// 构造计数与故障注入凭据桩。
    fn new() -> Self {
        Self {
            inner: InMemorySecretStore::new(),
            set_calls: AtomicUsize::new(0),
            remove_calls: AtomicUsize::new(0),
            fail_next_set: AtomicBool::new(false),
            fail_next_remove: AtomicBool::new(false),
            fail_next_read_service: Mutex::new(None),
            on_remove_succeeded: Mutex::new(None),
        }
    }

    /// 重置读写删计数器。
    fn reset_counts(&self) {
        self.set_calls.store(0, Ordering::SeqCst);
        self.remove_calls.store(0, Ordering::SeqCst);
    }

    /// 返回 `set_password` 调用次数。
    fn set_count(&self) -> usize {
        self.set_calls.load(Ordering::SeqCst)
    }

    /// 返回 `try_remove_password` 调用次数。
    fn remove_count(&self) -> usize {
        self.remove_calls.load(Ordering::SeqCst)
    }

    /// 设置下一次 `set_password` 返回错误。
    fn arm_fail_next_set(&self) {
        self.fail_next_set.store(true, Ordering::SeqCst);
    }

    /// 设置下一次 `try_remove_password` 返回错误。
    fn arm_fail_next_remove(&self) {
        self.fail_next_remove.store(true, Ordering::SeqCst);
    }

    /// 设置下一次针对指定 `service` 的 `read_password` 返回错误。
    fn arm_fail_next_read_for(&self, service: &str) {
        *self
            .fail_next_read_service
            .lock()
            .expect("fail read service lock") = Some(service.to_owned());
    }

    /// 安装在源凭据删除成功后立即执行的回调（一次性）。
    fn set_on_remove_succeeded(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.on_remove_succeeded.lock().expect("hook lock") = Some(Box::new(hook));
    }
}

impl SecretStorePort for CountingFaultSecretStore {
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.inner.password(service, account)
    }

    fn read_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        let should_fail = {
            let mut guard = self
                .fail_next_read_service
                .lock()
                .expect("fail read service lock");

            if guard.as_deref() == Some(service) {
                guard.take();
                true
            } else {
                false
            }
        };

        if should_fail {
            return Err(SecretStoreError::Exit(53));
        }

        self.inner.read_password(service, account)
    }

    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        self.set_calls.fetch_add(1, Ordering::SeqCst);

        if self.fail_next_set.swap(false, Ordering::SeqCst) {
            return Err(SecretStoreError::Exit(51));
        }

        self.inner.set_password(password, service, account)
    }

    fn remove_password(&self, service: &str, account: &str) {
        let _ = self.try_remove_password(service, account);
    }

    fn try_remove_password(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        self.remove_calls.fetch_add(1, Ordering::SeqCst);

        if self.fail_next_remove.swap(false, Ordering::SeqCst) {
            return Err(SecretStoreError::Exit(52));
        }

        let res = self.inner.try_remove_password(service, account);

        if res.is_ok()
            && let Some(hook) = self.on_remove_succeeded.lock().expect("hook lock").take()
        {
            hook();
        }

        res
    }

    fn list_accounts(&self, service: &str) -> Result<Vec<String>, SecretStoreError> {
        self.inner.list_accounts(service)
    }

    fn move_items(&self, source_service: &str, destination_service: &str) {
        self.inner.move_items(source_service, destination_service);
    }
}

/// 包装 `FilePersistence` 并在指定字典键上注入一次确定性 `QueuedPending` 失败的持久化测试桩。
struct FailOnceDictPersistence {
    /// 底层文件持久化实例。
    inner: Arc<FilePersistence>,

    /// 目标故障字典键名。
    fail_key: String,

    /// 是否尚未触发单次故障。
    armed: AtomicBool,
}

impl FailOnceDictPersistence {
    /// 构造在指定字典键上单次返回 `QueuedPending` 的持久化包装。
    fn new(inner: Arc<FilePersistence>, fail_key: &str) -> Self {
        Self {
            inner,
            fail_key: fail_key.to_owned(),
            armed: AtomicBool::new(true),
        }
    }
}

impl PersistencePort for FailOnceDictPersistence {
    fn application_support_directory(&self) -> PathBuf {
        self.inner.application_support_directory()
    }

    fn caches_directory(&self) -> PathBuf {
        self.inner.caches_directory()
    }

    fn uses_file_storage(&self) -> bool {
        self.inner.uses_file_storage()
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

    fn update_string_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>,
    ) -> DictionaryUpdateStatus {
        if key == self.fail_key && self.armed.swap(false, Ordering::SeqCst) {
            return DictionaryUpdateStatus::QueuedPending;
        }

        self.inner
            .update_string_dictionary_with_status(key, allow_pending_queue, mutator)
    }

    fn update_integer_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>,
    ) -> DictionaryUpdateStatus {
        if key == self.fail_key && self.armed.swap(false, Ordering::SeqCst) {
            return DictionaryUpdateStatus::QueuedPending;
        }

        self.inner
            .update_integer_dictionary_with_status(key, allow_pending_queue, mutator)
    }

    fn update_double_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>,
    ) -> DictionaryUpdateStatus {
        if key == self.fail_key && self.armed.swap(false, Ordering::SeqCst) {
            return DictionaryUpdateStatus::QueuedPending;
        }

        self.inner
            .update_double_dictionary_with_status(key, allow_pending_queue, mutator)
    }

    fn update_nested_double_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: crate::engine::ports::NestedDoubleMapMutator<'_>,
    ) -> DictionaryUpdateStatus {
        if key == self.fail_key && self.armed.swap(false, Ordering::SeqCst) {
            return DictionaryUpdateStatus::QueuedPending;
        }

        self.inner
            .update_nested_double_dictionary_with_status(key, allow_pending_queue, mutator)
    }

    fn update_nested_string_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: crate::engine::ports::NestedStringMapMutator<'_>,
    ) -> DictionaryUpdateStatus {
        if key == self.fail_key && self.armed.swap(false, Ordering::SeqCst) {
            return DictionaryUpdateStatus::QueuedPending;
        }

        self.inner
            .update_nested_string_dictionary_with_status(key, allow_pending_queue, mutator)
    }
}

/// 通过门闩确定性挂起 OAuth 续期的测试续期器。
struct GatedOAuthRenewer {
    /// 进入续期时触发。
    entered: Arc<Latch>,

    /// 测试放行续期时触发。
    release: Arc<Latch>,

    /// 返回的新令牌。
    next_token: OAuthToken,
}

impl OAuthRenewer for GatedOAuthRenewer {
    fn renew(
        &self,
        _instance: HostingInstance,
        _refresh_token: String,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>> {
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        let next_token = self.next_token.clone();

        Box::pin(async move {
            entered.trip();
            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(HostingError::Cancelled),
                () = release.wait() => Ok(next_token),
            }
        })
    }
}

/// 绑定凭据修订号的账号删除：覆盖只换令牌、同时换显示名、正常删除、
/// 在途 OAuth 续期阻断、元数据写入失败不删凭据、同名删除后重建新 ID 隔离与跨重启墓碑重试。
#[test]
fn hosting_account_remove_bound_to_credential_revision() {
    let dir = TempDir::new("spooky-account-remove-revision");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

    let secrets = Arc::new(CountingFaultSecretStore::new());
    let p_a = FilePersistence::new(support.clone(), cache.clone());
    let p_b = FilePersistence::new(support.clone(), cache.clone());
    let http_rt = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

    let engine_a = Arc::new(HostingAccountsEngine::new(
        Arc::clone(&p_a) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::clone(&http_rt),
        None,
        None,
    ));
    let engine_b = Arc::new(HostingAccountsEngine::new(
        Arc::clone(&p_b) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::clone(&http_rt),
        None,
        None,
    ));

    // 1. A 保留删除确认快照，B 同 ID 只换令牌（不改显示名）→ A 删除返回 Conflict 且删除凭据调用次数为 0。
    let snap_1 = engine_a
        .save_token(
            &HostingUser {
                username: "octocat".to_owned(),
                name: Some("Octo".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_token_v1",
        )
        .expect("A save v1");
    assert_eq!(snap_1.credential_revision, 1);

    engine_b.reload();
    let snap_2 = engine_b
        .save_token(
            &HostingUser {
                username: "octocat".to_owned(),
                name: Some("Octo".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_token_v2",
        )
        .expect("B rotate token only");
    assert_eq!(snap_2.id, snap_1.id);
    assert_eq!(snap_2.credential_revision, 2);

    secrets.reset_counts();
    assert_eq!(
        engine_a.remove_account(&snap_1.id, snap_1.credential_revision),
        Err(HostingAccountStoreError::Conflict)
    );
    assert_eq!(
        secrets.remove_count(),
        0,
        "stale remove on token-only re-login must make 0 secret delete calls"
    );
    assert_eq!(
        secrets
            .password(&snap_2.keychain_service(), &snap_2.id)
            .as_deref(),
        Some("ghp_token_v2")
    );
    assert!(engine_a.pending_credential_removals().is_empty());

    // 2. B 同 ID 同时改显示名与新令牌 → A 持 snap_2 过期快照删除同样返回 Conflict 且 0 次删凭据。
    let snap_3 = engine_b
        .save_token(
            &HostingUser {
                username: "octocat".to_owned(),
                name: Some("Octo Renamed".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_token_v3",
        )
        .expect("B rotate display name and token");
    assert_eq!(snap_3.id, snap_1.id);
    assert_eq!(snap_3.credential_revision, 3);

    secrets.reset_counts();
    assert_eq!(
        engine_a.remove_account(&snap_2.id, snap_2.credential_revision),
        Err(HostingAccountStoreError::Conflict)
    );
    assert_eq!(secrets.remove_count(), 0);
    assert_eq!(
        engine_a.account(&snap_3.id).and_then(|acc| acc.name),
        Some("Octo Renamed".to_owned())
    );
    assert_eq!(
        secrets
            .password(&snap_3.keychain_service(), &snap_3.id)
            .as_deref(),
        Some("ghp_token_v3")
    );

    // 3. 元数据写入失败（锁阻塞）时返回 StorageWriteFailed 且绝不删凭据。
    secrets.reset_counts();
    block_lock_with_dir(&lock_path);
    assert_eq!(
        engine_a.remove_account(&snap_3.id, snap_3.credential_revision),
        Err(HostingAccountStoreError::StorageWriteFailed)
    );
    unblock_lock_dir(&lock_path);
    assert_eq!(secrets.remove_count(), 0);
    assert_eq!(
        secrets
            .password(&snap_3.keychain_service(), &snap_3.id)
            .as_deref(),
        Some("ghp_token_v3")
    );

    // 4. B 正常删除 snap_3 后同名重建新 ID → A 按旧 snap_3 删除返回 Conflict，新 ID 与新凭据不受影响。
    assert_eq!(
        engine_b.remove_account(&snap_3.id, snap_3.credential_revision),
        Ok(true)
    );
    assert_eq!(
        secrets.password(&snap_3.keychain_service(), &snap_3.id),
        None
    );

    let recreated = engine_b
        .save_token(
            &HostingUser {
                username: "octocat".to_owned(),
                name: Some("Octo Fresh".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_token_fresh",
        )
        .expect("B recreate same username with new ID");
    assert_ne!(recreated.id, snap_3.id);

    secrets.reset_counts();
    assert_eq!(
        engine_a.remove_account(&snap_3.id, snap_3.credential_revision),
        Err(HostingAccountStoreError::Conflict)
    );
    assert_eq!(secrets.remove_count(), 0);
    assert_eq!(
        secrets
            .password(&recreated.keychain_service(), &recreated.id)
            .as_deref(),
        Some("ghp_token_fresh")
    );

    // 5. 凭据删除失败留存墓碑：账号立即丧失认证资格，跨重启后 `retry_pending_credential_removal` 仅清理墓碑且绝不触碰活跃账号。
    let doomed = engine_a
        .save_token(
            &HostingUser {
                username: "doomed".to_owned(),
                name: None,
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_doomed_secret",
        )
        .expect("save doomed");

    secrets.arm_fail_next_remove();
    assert!(matches!(
        engine_a.remove_account(&doomed.id, doomed.credential_revision),
        Err(HostingAccountStoreError::CredentialCleanupFailed(_))
    ));
    assert!(
        engine_a.client_for_account(&doomed.id).is_none(),
        "removed account awaiting keychain cleanup must immediately lose authentication eligibility"
    );

    let reopened_p = FilePersistence::new(support.clone(), cache.clone());
    let reopened_engine = Arc::new(HostingAccountsEngine::new(
        Arc::clone(&reopened_p) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::clone(&http_rt),
        None,
        None,
    ));

    // 对活跃账号调用单条墓碑重试必须返回 Ok(false) 且 0 次删凭据。
    secrets.reset_counts();
    assert_eq!(
        reopened_engine.retry_pending_credential_removal(&recreated.id),
        Ok(false)
    );
    assert_eq!(secrets.remove_count(), 0);
    assert_eq!(
        secrets
            .password(&recreated.keychain_service(), &recreated.id)
            .as_deref(),
        Some("ghp_token_fresh")
    );

    // 对已授权墓碑调用单条重试恰好清理 1 次，再次重试返回 Ok(false) 且 0 次删凭据。
    assert_eq!(
        reopened_engine.retry_pending_credential_removal(&doomed.id),
        Ok(true)
    );
    assert_eq!(secrets.remove_count(), 1);
    assert_eq!(
        secrets.password(&doomed.keychain_service(), &doomed.id),
        None
    );

    secrets.reset_counts();
    assert_eq!(
        reopened_engine.retry_pending_credential_removal(&doomed.id),
        Ok(false)
    );
    assert_eq!(secrets.remove_count(), 0);

    // 6. 在途 OAuth 续期被 `remove_account` 确定性阻断，不会复活账号或写回新令牌。
    let entered = Arc::new(Latch::new());
    let release = Arc::new(Latch::new());
    let renewer = Arc::new(GatedOAuthRenewer {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        next_token: OAuthToken {
            access_token: "oauth_rotated_should_not_persist".to_owned(),
            refresh_token: Some("refresh_v2".to_owned()),
            expires_at_epoch_secs: Some(2_000_000_000.0),
        },
    });
    let oauth_engine = Arc::new(HostingAccountsEngine::with_dependencies(
        Arc::clone(&reopened_p) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::clone(&http_rt),
        renewer,
        Arc::new(|| 1_700_000_000.0),
        None,
    ));

    let oauth_acc = oauth_engine
        .save_oauth_token(
            &HostingUser {
                username: "oauth-user".to_owned(),
                name: None,
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::OAuth,
            &OAuthToken {
                access_token: "oauth_expired".to_owned(),
                refresh_token: Some("refresh_v1".to_owned()),
                expires_at_epoch_secs: Some(1_700_000_010.0),
            },
        )
        .expect("save expiring oauth account");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build runtime");

    rt.block_on(async {
        let engine_for_task = Arc::clone(&oauth_engine);
        let acc_id = oauth_acc.id.clone();
        let token_task = tokio::spawn(async move {
            engine_for_task
                .token_for_account(&acc_id, CancelToken::new())
                .await
        });

        entered.wait().await;

        assert_eq!(
            oauth_engine.remove_account(&oauth_acc.id, oauth_acc.credential_revision),
            Ok(true)
        );
        release.trip();

        let renew_res = token_task.await.expect("token task join");
        assert!(
            matches!(renew_res, Ok(None) | Err(HostingError::Cancelled)),
            "in-flight renewal must not succeed after remove_account, got: {renew_res:?}"
        );
        assert!(oauth_engine.account(&oauth_acc.id).is_none());
        assert_eq!(
            secrets.password(&oauth_acc.keychain_service(), &oauth_acc.id),
            None,
            "removed oauth account must not have rotated token written back"
        );
    });
}

/// 全量清空在无法核实清理记录时严格保留 `hosting-accounts.json`（覆盖 `0o000`、
/// `hostingAssociations` 内外层损坏、`hostingPendingCredentialRemovals` 损坏、
/// 无其他分桶 `FailedNotStarted` 与有其他分桶 `FailedPartiallyCompleted`、连续重试、取消、重登不扩围及修复后精准清理 1 次）。
#[test]
fn clear_all_hosting_accounts_unverifiable_matrix_and_relogin_scope() {
    let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

    // 辅助函数：构造带 1 条待清理墓碑的场景。
    let seed_tombstone_env = |name: &str, with_other_bucket: bool| {
        let dir = TempDir::new(name);
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let persistence = FilePersistence::new(support.clone(), cache.clone());
        let secrets = Arc::new(CountingFaultSecretStore::new());
        let accounts = HostingAccountsEngine::new(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );

        let saved = accounts
            .save_token(
                &HostingUser {
                    username: "tomb-user".to_owned(),
                    name: Some("Tomb".to_owned()),
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_tombstone_secret_value",
            )
            .expect("save account");

        secrets.arm_fail_next_remove();
        assert!(matches!(
            accounts.remove_account(&saved.id, saved.credential_revision),
            Err(HostingAccountStoreError::CredentialCleanupFailed(_))
        ));

        if with_other_bucket {
            persistence.set_integer("historyPageSize", 250);
            assert!(persistence.bucket_path(StorageBucket::Settings).exists());
        }

        (dir, support, cache, persistence, secrets, saved)
    };

    // (a) `0o000` 不可读：覆盖无其他分桶 → `FailedNotStarted` 与有其他分桶 → `FailedPartiallyCompleted`。
    #[cfg(unix)]
    for with_other_bucket in [false, true] {
        use std::os::unix::fs::PermissionsExt;

        let (dir, support, cache, persistence, secrets, saved) =
            seed_tombstone_env("spooky-clear-accounts-unreadable", with_other_bucket);
        let bucket_path = persistence.bucket_path(StorageBucket::HostingAccounts);

        fs::set_permissions(&bucket_path, fs::Permissions::from_mode(0o000)).expect("chmod 0o000");

        if fs::read(&bucket_path).is_err() {
            let outcome = persistence.clear_all_outcome();
            let expected = if with_other_bucket {
                ClearExecutionOutcome::FailedPartiallyCompleted
            } else {
                ClearExecutionOutcome::FailedNotStarted
            };
            assert_eq!(outcome, expected);
            assert!(bucket_path.exists());

            // 取消清理并恢复权限，重开后重试清理旧凭据恰好 1 次，再次重试返回 0。
            persistence.cancel_pending_clears();
            fs::set_permissions(&bucket_path, fs::Permissions::from_mode(0o600))
                .expect("chmod 0o600");

            secrets.reset_counts();
            let reopened = FilePersistence::new(support, cache);
            let reopened_accounts = HostingAccountsEngine::new(
                Arc::clone(&reopened) as Arc<dyn PersistencePort>,
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::clone(&runtime_http),
                None,
                None,
            );
            assert_eq!(reopened_accounts.retry_pending_credential_removals(), Ok(1));
            assert_eq!(secrets.remove_count(), 1);
            assert_eq!(reopened_accounts.retry_pending_credential_removals(), Ok(0));
            assert_eq!(secrets.remove_count(), 1);
            assert_eq!(secrets.password(&saved.keychain_service(), &saved.id), None);
        } else {
            let _ = fs::set_permissions(&bucket_path, fs::Permissions::from_mode(0o600));
        }

        drop(dir);
    }

    // (b) 仅损坏 `hostingAssociations`（内层 `jsonData` 结构损坏，能通过外层 `decode_bucket_memory`）
    //     分别覆盖无其他分桶与有其他分桶、连续重试、取消及修复后精准清理 1 次。
    for with_other_bucket in [false, true] {
        let (_dir, support, cache, persistence, secrets, saved) =
            seed_tombstone_env("spooky-clear-accounts-inner-assoc", with_other_bucket);
        let bucket_path = persistence.bucket_path(StorageBucket::HostingAccounts);

        let mut doc: serde_json::Value =
            serde_json::from_slice(&fs::read(&bucket_path).expect("read bucket"))
                .expect("parse bucket");
        doc["values"]["hostingAssociations"] = serde_json::json!({
            "type": "jsonData",
            "value": [1, 2, 3]
        });
        fs::write(
            &bucket_path,
            serde_json::to_vec_pretty(&doc).expect("encode corrupted inner assoc"),
        )
        .expect("write corrupted inner assoc");

        let outcome = persistence.clear_all_outcome();
        let expected_initial = if with_other_bucket {
            ClearExecutionOutcome::FailedPartiallyCompleted
        } else {
            ClearExecutionOutcome::FailedNotStarted
        };
        assert_eq!(outcome, expected_initial);
        assert!(
            bucket_path.exists(),
            "hosting-accounts.json must be preserved on inner hostingAssociations jsonData corruption"
        );

        // 修复前连续重试仍失败且绝不删文件。
        let retry_before_fix = persistence.retry_pending_clears(false);
        let expected_retry = if with_other_bucket {
            ClearRetryOutcome::PartiallyCompletedFailure
        } else {
            ClearRetryOutcome::TransientFailure
        };
        assert_eq!(retry_before_fix, expected_retry);
        assert!(bucket_path.exists());

        persistence.cancel_pending_clears();

        // 修复损坏的 `hostingAssociations` 后重开重试，旧凭据恰好清理 1 次、再次返回 0。
        let mut repaired: serde_json::Value =
            serde_json::from_slice(&fs::read(&bucket_path).expect("read preserved bucket"))
                .expect("parse preserved bucket");
        repaired["values"]
            .as_object_mut()
            .expect("values object")
            .remove("hostingAssociations");
        fs::write(
            &bucket_path,
            serde_json::to_vec_pretty(&repaired).expect("encode repaired bucket"),
        )
        .expect("write repaired bucket");

        secrets.reset_counts();
        let reopened = FilePersistence::new(support, cache);
        let reopened_accounts = HostingAccountsEngine::new(
            Arc::clone(&reopened) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );
        assert_eq!(reopened_accounts.retry_pending_credential_removals(), Ok(1));
        assert_eq!(secrets.remove_count(), 1);
        assert_eq!(reopened_accounts.retry_pending_credential_removals(), Ok(0));
        assert_eq!(secrets.remove_count(), 1);
        assert_eq!(secrets.password(&saved.keychain_service(), &saved.id), None);
    }

    // (c) 损坏 `hostingPendingCredentialRemovals`（含空 `id` 的非法墓碑项与非 `Data` 类型）均拒绝删文件。
    for bad_tombstone in [
        serde_json::json!({ "type": "string", "value": "not-data" }),
        serde_json::json!({
            "type": "jsonData",
            "value": [{
                "id": "",
                "instance": { "service": "github", "webURL": "https://github.com" },
                "username": "ghost"
            }]
        }),
    ] {
        let (_dir, _support, _cache, persistence, _secrets, _saved) =
            seed_tombstone_env("spooky-clear-accounts-bad-tombstone", false);
        let bucket_path = persistence.bucket_path(StorageBucket::HostingAccounts);

        let mut doc: serde_json::Value =
            serde_json::from_slice(&fs::read(&bucket_path).expect("read bucket"))
                .expect("parse bucket");
        doc["values"]["hostingPendingCredentialRemovals"] = bad_tombstone;
        fs::write(
            &bucket_path,
            serde_json::to_vec_pretty(&doc).expect("encode bad tombstone"),
        )
        .expect("write bad tombstone");

        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        assert!(
            bucket_path.exists(),
            "corrupted hostingPendingCredentialRemovals must prevent Clear from deleting file"
        );
    }

    // (d) 留存墓碑期间用户重新登录获得新 ID：Clear 保留旧墓碑单键且绝不把新账号扩大进清理范围。
    {
        let (_dir, support, cache, persistence, secrets, old_account) =
            seed_tombstone_env("spooky-clear-accounts-relogin-scope", false);
        let accounts = HostingAccountsEngine::new(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );

        let relogged = accounts
            .save_token(
                &HostingUser {
                    username: "tomb-user".to_owned(),
                    name: Some("Relogged".to_owned()),
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_relogged_new_token",
            )
            .expect("relogin creates fresh account ID");
        assert_ne!(relogged.id, old_account.id);

        // 登录时顺带清理可能已经清掉旧墓碑；为测试留存墓碑 + 新账号并存，再造一条旧墓碑。
        let another = accounts
            .save_token(
                &HostingUser {
                    username: "old-second".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_old_second",
            )
            .expect("save second account");
        secrets.arm_fail_next_remove();
        assert!(matches!(
            accounts.remove_account(&another.id, another.credential_revision),
            Err(HostingAccountStoreError::CredentialCleanupFailed(_))
        ));

        // 关联一条有效 PR 关联后执行 Clear：仅保留 `another` 墓碑单键，绝不将 `relogged` 加入待清理墓碑。
        let _ = PullRequestAssociations::set(
            Some(PullRequestAssociation::new(
                &relogged.id,
                Some("org/repo".to_owned()),
            )),
            "https://github.com/org/repo.git",
            persistence.as_ref(),
        );
        assert_eq!(
            persistence.clear_all_outcome(),
            ClearExecutionOutcome::Succeeded
        );

        let reopened = FilePersistence::new(support, cache);
        let reopened_accounts = HostingAccountsEngine::new(
            Arc::clone(&reopened) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );

        secrets.reset_counts();
        assert_eq!(reopened_accounts.retry_pending_credential_removals(), Ok(1));
        assert_eq!(secrets.remove_count(), 1);
        assert_eq!(
            secrets.password(&another.keychain_service(), &another.id),
            None
        );
        assert_eq!(
            secrets
                .password(&relogged.keychain_service(), &relogged.id)
                .as_deref(),
            Some("ghp_relogged_new_token"),
            "Clear must never expand pending credential cleanup scope to active re-logged account"
        );
    }
}

/// 主机别名跨存储迁移四类故障注入与幂等恢复：阻塞书签时凭据不变且普通冲刷绝不越权刷盘挂起迁移，
/// 分别在 (1) 字典写入、(2) 目标凭据保存、(3) 源条目删除、(4) 进度更新 四处注入确定性故障并验证重试幂等收敛与取消行为。
#[test]
fn host_alias_migration_four_fault_points_idempotent_retry_and_cancel() {
    // 场景 A：书签被锁阻塞 → 仅由迁移锚点挂起、不混入普通待写队列也不碰凭据 → 解锁后普通冲刷不越权提交迁移 → 显式重试收敛。
    {
        let dir = TempDir::new("spooky-host-alias-flush-isolation");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-a", "/srv/app"),
            None,
            None,
        )
        .expect("add bookmark");
        let old_svc = format!("{}old-a", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-a", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("super-secret-pass-a", &old_svc, "git")
            .expect("seed secret");

        secrets.reset_counts();
        block_lock_with_dir(&lock_path);
        let outcome = HostAliasRecordsEngine::rename("old-a", "new-a", &bm, p.as_ref(), &secrets);
        assert_eq!(outcome, HostAliasMigrationOutcome::QueuedPending);
        assert!(
            !p.has_pending_writes(),
            "host alias migration must not mix into FilePersistence normal pending write queue"
        );
        assert_eq!(secrets.set_count(), 0);
        assert_eq!(secrets.remove_count(), 0);

        // 核对持久化锚点 JSON 绝不包含任何凭据原文。
        let progress_path = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);
        let progress_raw = fs::read_to_string(&progress_path).expect("read progress anchor");
        assert!(!progress_raw.contains("super-secret-pass-a"));

        unblock_lock_dir(&lock_path);

        // 恢复锁后普通冲刷绝不越权刷盘书签迁移，也绝不移动凭据。
        assert_eq!(
            p.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );
        assert_eq!(secrets.set_count(), 0);
        assert_eq!(secrets.remove_count(), 0);
        assert_eq!(
            secrets.password(&old_svc, "git").as_deref(),
            Some("super-secret-pass-a")
        );
        assert_eq!(secrets.password(&new_svc, "git"), None);

        let after_flush_p = FilePersistence::new(support.clone(), cache.clone());
        let after_flush_bm =
            BookmarkEngine::new(Arc::clone(&after_flush_p) as Arc<dyn PersistencePort>, None);
        assert_eq!(
            after_flush_bm
                .repositories()
                .first()
                .and_then(|item| item.location.as_ref())
                .and_then(EngineRepositoryLocation::host),
            Some("old-a"),
            "normal flush must not commit pending host alias bookmark relocation"
        );

        // 显式重试后完整迁移书签与凭据并清理进度锚点。
        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Persisted
        );
        assert_eq!(
            bm.repositories()
                .first()
                .and_then(|item| item.location.as_ref())
                .and_then(EngineRepositoryLocation::host),
            Some("new-a")
        );
        assert_eq!(secrets.password(&old_svc, "git"), None);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("super-secret-pass-a")
        );
        assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref()).is_empty());
        assert!(!progress_path.exists());
    }

    // 故障点 (1)：字典写入失败（书签已落盘，第 2 张字典失败）→ `PartiallyCompleted`、绝不触碰凭据；
    // 验证重试幂等收敛且不覆盖目标已有字典项。
    {
        let dir = TempDir::new("spooky-host-alias-fault-dict");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let old_repo = EngineRepositoryLocation::remote("old-d", "/srv/app");
        let new_repo = EngineRepositoryLocation::remote("new-d", "/srv/app");
        bm.add(old_repo.clone(), None, None).expect("add bm");

        ServerLocalLocation::store(
            &ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/OldLocal".to_owned(),
            },
            &old_repo,
            p.as_ref(),
        );
        p.set_integer_dictionary_entry(
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            "old-d:/srv/app",
            Some(1),
        );

        // 目标已有字典键，迁移后绝不得覆盖。
        p.set_integer_dictionary_entry(
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            "new-d:/srv/existing",
            Some(9),
        );
        p.set_integer_dictionary_entry(
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            "old-d:/srv/existing",
            Some(2),
        );

        let old_svc = format!("{}old-d", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-d", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("dict-fault-secret", &old_svc, "git")
            .expect("seed secret");
        secrets.reset_counts();

        let faulty_p = FailOnceDictPersistence::new(
            Arc::clone(&p),
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        );
        let outcome = HostAliasRecordsEngine::rename("old-d", "new-d", &bm, &faulty_p, &secrets);
        assert_eq!(outcome, HostAliasMigrationOutcome::PartiallyCompleted);
        assert_eq!(
            secrets.set_count(),
            0,
            "dictionary failure must stop before touching any credential"
        );
        assert_eq!(secrets.remove_count(), 0);
        assert_eq!(
            secrets.password(&old_svc, "git").as_deref(),
            Some("dict-fault-secret")
        );

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);
        assert!(pending[0].partially_completed);

        // 重试推进剩余字典与凭据，目标已有 `new-d:/srv/existing` 保留原值 9 不被覆盖。
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Persisted
        );
        assert_eq!(
            ServerLocalLocation::stored(&new_repo, p.as_ref()),
            ServerLocalLocation::ChosenFolder {
                folder: "/Volumes/OldLocal".to_owned(),
            }
        );
        let modes = p
            .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
            .expect("modes");
        assert_eq!(modes.get("new-d:/srv/app"), Some(&1));
        assert_eq!(modes.get("new-d:/srv/existing"), Some(&9));
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("dict-fault-secret")
        );
        assert_eq!(secrets.password(&old_svc, "git"), None);
    }

    // 故障点 (2)：目标凭据保存失败 (`set_password` 报错) + 目标已有凭据绝不覆盖。
    {
        let dir = TempDir::new("spooky-host-alias-fault-dest-secret");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");

        let p = FilePersistence::new(support, cache);
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-s", "/srv/app"),
            None,
            None,
        )
        .expect("add bm");

        let old_svc = format!("{}old-s", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-s", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("src-alice-pass", &old_svc, "alice")
            .expect("seed alice");
        secrets
            .set_password("src-bob-pass", &old_svc, "bob")
            .expect("seed bob");

        // 目标已有 bob 的凭据：迁移绝不得覆盖目标 bob，也不得删除源 bob。
        secrets
            .set_password("existing-dest-bob", &new_svc, "bob")
            .expect("seed dest bob");

        secrets.reset_counts();
        secrets.arm_fail_next_set();

        let outcome = HostAliasRecordsEngine::rename("old-s", "new-s", &bm, p.as_ref(), &secrets);
        assert_eq!(outcome, HostAliasMigrationOutcome::PartiallyCompleted);
        assert_eq!(
            secrets.password(&old_svc, "alice").as_deref(),
            Some("src-alice-pass")
        );
        assert_eq!(secrets.password(&new_svc, "alice"), None);
        assert_eq!(
            secrets.password(&new_svc, "bob").as_deref(),
            Some("existing-dest-bob")
        );

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Persisted
        );

        assert_eq!(
            secrets.password(&new_svc, "alice").as_deref(),
            Some("src-alice-pass")
        );
        assert_eq!(secrets.password(&old_svc, "alice"), None);
        assert_eq!(
            secrets.password(&new_svc, "bob").as_deref(),
            Some("existing-dest-bob"),
            "destination existing credential must never be overwritten"
        );
        assert_eq!(
            secrets.password(&old_svc, "bob").as_deref(),
            Some("src-bob-pass"),
            "source credential skipped due to occupied destination must remain intact"
        );
    }

    // 故障点 (3)：源凭据删除失败 (`try_remove_password` 报错) → 覆盖 (3a) 幂等重试与 (3b) 取消清理半途目标副本。
    for do_cancel in [false, true] {
        let dir = TempDir::new("spooky-host-alias-fault-src-remove");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");

        let p = FilePersistence::new(support, cache);
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-r", "/srv/app"),
            None,
            None,
        )
        .expect("add bm");

        let old_svc = format!("{}old-r", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-r", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("move-me-secret", &old_svc, "git")
            .expect("seed source");
        secrets
            .set_password("keep-dest-secret", &new_svc, "other")
            .expect("seed unrelated dest");

        secrets.reset_counts();
        secrets.arm_fail_next_remove();

        let outcome = HostAliasRecordsEngine::rename("old-r", "new-r", &bm, p.as_ref(), &secrets);
        assert_eq!(outcome, HostAliasMigrationOutcome::PartiallyCompleted);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("move-me-secret")
        );
        assert_eq!(
            secrets.password(&old_svc, "git").as_deref(),
            Some("move-me-secret")
        );

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);

        if do_cancel {
            assert!(HostAliasRecordsEngine::cancel(
                &pending[0].id,
                &bm,
                p.as_ref(),
                &secrets
            ));
            assert_eq!(
                secrets.password(&old_svc, "git").as_deref(),
                Some("move-me-secret"),
                "cancel must preserve source credential"
            );
            assert_eq!(
                secrets.password(&new_svc, "git"),
                None,
                "cancel must safely remove half-copied identical destination copy"
            );
            assert_eq!(
                secrets.password(&new_svc, "other").as_deref(),
                Some("keep-dest-secret"),
                "cancel must never touch pre-existing unrelated destination credentials"
            );
            assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref()).is_empty());
        } else {
            secrets.reset_counts();
            assert_eq!(
                HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
                HostAliasMigrationOutcome::Persisted
            );
            assert_eq!(
                secrets.set_count(),
                0,
                "retry from CopiedToDestination must not rewrite destination credential"
            );
            assert_eq!(secrets.remove_count(), 1);
            assert_eq!(secrets.password(&old_svc, "git"), None);
            assert_eq!(
                secrets.password(&new_svc, "git").as_deref(),
                Some("move-me-secret")
            );
        }
    }

    // 故障点 (4)：源凭据已删除但持久化 `Completed` 写盘失败（磁盘真实停在 `CopiedToDestination`），
    // 分别验证 (4a) 未重建源凭据时重试 0 次重复删除，与 (4b) 源别名重建新凭据 `secret-v2` 后重试 0 次误删。
    for recreate_source_secret in [false, true] {
        let dir = TempDir::new("spooky-host-alias-fault-progress");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let mig_lock = support.join(HostAliasRecordsEngine::MIGRATIONS_LOCK_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-p", "/srv/app"),
            None,
            None,
        )
        .expect("add bm");

        let old_svc = format!("{}old-p", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-p", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("secret-v1", &old_svc, "git")
            .expect("seed v1");

        // 在 `try_remove_password` 真正删除旧源凭据成功的一瞬间阻塞 `.host-alias-migrations.lock`，
        // 使磁盘锚点真实停留在 `CopiedToDestination` 而无法更新为 `Completed`。
        let lock_for_hook = mig_lock.clone();
        secrets.set_on_remove_succeeded(move || {
            block_lock_with_dir(&lock_for_hook);
        });

        let outcome = HostAliasRecordsEngine::rename("old-p", "new-p", &bm, p.as_ref(), &secrets);
        assert_eq!(outcome, HostAliasMigrationOutcome::PartiallyCompleted);

        // 确认源凭据已删除且目标凭据已写入，磁盘锚点仍停留在 `copiedToDestination`。
        assert_eq!(secrets.password(&old_svc, "git"), None);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("secret-v1")
        );

        let progress_path = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);
        let raw_anchor = fs::read_to_string(&progress_path).expect("read anchor");
        assert!(
            raw_anchor.contains("copiedToDestination"),
            "anchor must authentically remain at copiedToDestination after progress lock failure"
        );

        if recreate_source_secret {
            // 用户随后在源别名下新建了全新的凭据 `secret-v2`。
            secrets
                .set_password("secret-v2", &old_svc, "git")
                .expect("recreate source secret v2");
        }

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);

        // 解锁前再次重试：进度文件依然被锁阻塞，0 次写删凭据，返回 `PartiallyCompleted`。
        secrets.reset_counts();
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );
        assert_eq!(secrets.set_count(), 0);
        assert_eq!(
            secrets.remove_count(),
            0,
            "retry from CopiedToDestination must never call try_remove_password when source is absent or recreated"
        );

        // 解锁 `.host-alias-migrations.lock` 后重试：0 次写删凭据直接推进完成并移除锚点。
        unblock_lock_dir(&mig_lock);
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Persisted
        );
        assert_eq!(secrets.set_count(), 0);
        assert_eq!(
            secrets.remove_count(),
            0,
            "completed retry from CopiedToDestination must perform 0 secret deletes"
        );
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("secret-v1")
        );

        if recreate_source_secret {
            assert_eq!(
                secrets.password(&old_svc, "git").as_deref(),
                Some("secret-v2"),
                "recreated new secret on old alias must be preserved intact"
            );
        } else {
            assert_eq!(secrets.password(&old_svc, "git"), None);
        }

        assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref()).is_empty());
        assert!(!progress_path.exists());
    }
}

/// 主机别名跨存储迁移冲突与恢复：同名重建书签新 ID 冲突拦截、SSH 配置变化冲突拦截、
/// “SSH 配置已写、书签尚未落盘” 跨重启中断窗口恢复，以及取消时完整保留迁移前普通待写队列（含同键字典与带冲突书签队列）。
#[test]
fn host_alias_migration_conflict_recreation_and_ssh_config_restart_recovery() {
    // 1. 删除原书签并以同路径重建新 ID → 重试必须返回 `Conflict`，绝不替代原目标或移动凭据。
    {
        let dir = TempDir::new("spooky-host-alias-recreated-bm-conflict");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let repo = EngineRepositoryLocation::remote("old-c", "/srv/app");
        let original = bm.add(repo.clone(), None, None).expect("add original");
        let old_svc = format!("{}old-c", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("do-not-move", &old_svc, "git")
            .expect("seed secret");

        block_lock_with_dir(&lock_path);
        assert_eq!(
            HostAliasRecordsEngine::rename("old-c", "new-c", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::QueuedPending
        );
        unblock_lock_dir(&lock_path);

        // 另一实例删除原书签并以同路径新建一个不同 ID 的同名书签。
        let peer_p = FilePersistence::new(support.clone(), cache.clone());
        let peer_bm = BookmarkEngine::new(Arc::clone(&peer_p) as Arc<dyn PersistencePort>, None);
        peer_bm
            .delete(std::slice::from_ref(&original.id))
            .expect("peer delete original");
        let recreated = peer_bm
            .add(repo, None, None)
            .expect("peer recreate same path");
        assert_ne!(recreated.id, original.id);

        // 重开引擎尝试重试原迁移锚点：必须明确报 `Conflict` 且不动凭据与新书签。
        let reopened_p = FilePersistence::new(support, cache);
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened_p) as Arc<dyn PersistencePort>, None);
        let pending = HostAliasRecordsEngine::pending_migrations(reopened_p.as_ref());
        assert_eq!(pending.len(), 1);

        secrets.reset_counts();
        assert_eq!(
            HostAliasRecordsEngine::retry(
                &pending[0].id,
                &reopened_bm,
                reopened_p.as_ref(),
                &secrets
            ),
            HostAliasMigrationOutcome::Conflict
        );
        assert_eq!(secrets.set_count(), 0);
        assert_eq!(secrets.remove_count(), 0);
        assert_eq!(
            reopened_bm
                .items()
                .first()
                .and_then(|item| item.location.as_ref())
                .and_then(EngineRepositoryLocation::host),
            Some("old-c"),
            "recreated bookmark with new ID must not be hijacked by stale alias migration"
        );
        assert!(HostAliasRecordsEngine::pending_migrations(reopened_p.as_ref())[0].has_conflict);
    }

    // 2. “SSH 配置已写、书签尚未落盘” 跨重启中断窗口恢复 + SSH 配置被改后冲突拦截。
    {
        let dir = TempDir::new("spooky-host-alias-ssh-config-restart");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let ssh_config_path = dir.path().join("ssh_config");

        fs::write(
            &ssh_config_path,
            "Host old-box\n  HostName 10.0.0.5\n  User deploy\n  Port 2222\n",
        )
        .expect("write initial ssh config");

        let p1 = FilePersistence::new(support.clone(), cache.clone());
        let bm1 = BookmarkEngine::new(Arc::clone(&p1) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm1.add(
            EngineRepositoryLocation::remote("old-box", "/srv/site"),
            None,
            None,
        )
        .expect("add remote bm");
        let old_svc = format!("{}old-box", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-box", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("ssh-box-pass", &old_svc, "deploy")
            .expect("seed secret");

        let baseline = HostAliasSshConfigBaseline {
            config_path: ssh_config_path.to_string_lossy().into_owned(),
            host_name: "10.0.0.5".to_owned(),
            user: "deploy".to_owned(),
            port: "2222".to_owned(),
            identity_file: String::new(),
        };

        // 改写 `~/.ssh/config` 之前先保存进度锚点。
        let migration_id = HostAliasRecordsEngine::begin_with_ssh_config(
            "old-box",
            "new-box",
            baseline,
            &bm1,
            p1.as_ref(),
            &secrets,
        )
        .expect("persist initial anchor");

        // 模拟 `~/.ssh/config` 已改写为 `new-box` 后进程中断，未及调用 `continue_after_ssh_config_persisted`。
        fs::write(
            &ssh_config_path,
            "Host new-box\n  HostName 10.0.0.5\n  User deploy\n  Port 2222\n",
        )
        .expect("write renamed ssh config");

        // 跨重启重建引擎，先验证若 SSH 配置被改写成不匹配的主机地址则报 Conflict。
        let p2 = FilePersistence::new(support.clone(), cache.clone());
        let bm2 = BookmarkEngine::new(Arc::clone(&p2) as Arc<dyn PersistencePort>, None);

        fs::write(
            &ssh_config_path,
            "Host new-box\n  HostName 192.168.9.9\n  User deploy\n  Port 2222\n",
        )
        .expect("tamper ssh config");
        assert_eq!(
            HostAliasRecordsEngine::retry(&migration_id, &bm2, p2.as_ref(), &secrets),
            HostAliasMigrationOutcome::Conflict
        );
        assert_eq!(
            secrets.password(&old_svc, "deploy").as_deref(),
            Some("ssh-box-pass")
        );

        // 恢复匹配的 SSH 配置后再次重试：跨重启完整迁移书签与凭据并清理锚点。
        fs::write(
            &ssh_config_path,
            "Host new-box\n  HostName 10.0.0.5\n  User deploy\n  Port 2222\n",
        )
        .expect("restore matching ssh config");
        assert_eq!(
            HostAliasRecordsEngine::retry(&migration_id, &bm2, p2.as_ref(), &secrets),
            HostAliasMigrationOutcome::Persisted
        );

        assert_eq!(
            bm2.items()
                .first()
                .and_then(|item| item.location.as_ref())
                .and_then(EngineRepositoryLocation::host),
            Some("new-box")
        );
        assert_eq!(secrets.password(&old_svc, "deploy"), None);
        assert_eq!(
            secrets.password(&new_svc, "deploy").as_deref(),
            Some("ssh-box-pass")
        );
        assert!(HostAliasRecordsEngine::pending_migrations(p2.as_ref()).is_empty());
    }

    // 3. 取消挂起迁移时完整保留迁移前已排队的无关书签、同键字典更新以及书签队列既有冲突隔离语义。
    {
        let dir = TempDir::new("spooky-host-alias-cancel-preserves-queued");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-u", "/srv/app"),
            None,
            None,
        )
        .expect("add remote bm");
        let victim = bm
            .add_folder("VictimFolder", None, None)
            .expect("add victim folder");

        block_lock_with_dir(&lock_path);

        // 锁阻塞期间先在普通队列排入同键字典更新、无关文件夹新增与一条待改名文件夹。
        p.set_integer_dictionary_entry(
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            "old-u:/srv/app",
            Some(2),
        );
        bm.add_folder("KeepFolder", None, None)
            .expect("queue KeepFolder");
        bm.rename(&victim.id, "LocalRename")
            .expect("queue victim rename");

        // 发起主机别名迁移：直落盘受锁阻塞，仅写入 `host-alias-migrations.json`，不触碰普通队列。
        assert_eq!(
            HostAliasRecordsEngine::rename("old-u", "new-u", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::QueuedPending
        );

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);
        assert!(HostAliasRecordsEngine::cancel(
            &pending[0].id,
            &bm,
            p.as_ref(),
            &secrets
        ));
        unblock_lock_dir(&lock_path);

        // 另一实例并发改名 `VictimFolder` 使书签队列出现 1 条冲突，验证 `KeepFolder` 与同键字典更新仍完整落盘。
        let peer_p = FilePersistence::new(support.clone(), cache.clone());
        let peer_bm = BookmarkEngine::new(Arc::clone(&peer_p) as Arc<dyn PersistencePort>, None);
        peer_bm
            .rename(&victim.id, "PeerRename")
            .expect("peer rename victim");

        assert_eq!(
            p.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Conflicted
        );

        let reopened = FilePersistence::new(support, cache);
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let names: Vec<String> = reopened_bm
            .items()
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert!(
            names.contains(&"KeepFolder".to_owned()),
            "cancelling host alias migration must preserve pre-existing queued KeepFolder"
        );
        assert_eq!(
            reopened_bm
                .repositories()
                .first()
                .and_then(|item| item.location.as_ref())
                .and_then(EngineRepositoryLocation::host),
            Some("old-u"),
            "cancelled host alias bookmark relocation must not be applied on subsequent flush"
        );
        assert_eq!(
            reopened
                .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
                .and_then(|map| map.get("old-u:/srv/app").copied()),
            Some(2),
            "cancelling host alias migration must preserve pre-existing queued same-key dictionary entry"
        );
    }
}

/// 仅涉及凭据迁移且尚未产生任何跨介质物理变更时，各类读取 / 写入 / 进度锁失败必须精确返回
/// `HostAliasMigrationOutcome::QueuedPending`，与 `pending_migrations()[0].partially_completed == false` 严格一致。
#[test]
fn host_alias_migration_zero_committed_change_returns_queued_pending() {
    let dir = TempDir::new("spooky-host-alias-zero-change-outcome");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");

    let p = FilePersistence::new(support, cache);
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = CountingFaultSecretStore::new();

    let old_svc = format!("{}old-z", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    let new_svc = format!("{}new-z", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    secrets
        .set_password("zero-change-secret", &old_svc, "git")
        .expect("seed secret");

    // 1. 目标凭据读取失败：无任何物理变更，必须返回 `QueuedPending`。
    secrets.arm_fail_next_read_for(&new_svc);
    assert_eq!(
        HostAliasRecordsEngine::rename("old-z", "new-z", &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::QueuedPending
    );

    let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
    assert_eq!(pending.len(), 1);
    assert!(!pending[0].partially_completed);

    // 2. 源凭据读取失败：仍无任何物理变更，必须返回 `QueuedPending`。
    secrets.arm_fail_next_read_for(&old_svc);
    assert_eq!(
        HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::QueuedPending
    );
    assert!(!HostAliasRecordsEngine::pending_migrations(p.as_ref())[0].partially_completed);

    // 3. 目标凭据写入失败：无任何物理变更，必须返回 `QueuedPending`。
    secrets.arm_fail_next_set();
    assert_eq!(
        HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::QueuedPending
    );
    assert!(!HostAliasRecordsEngine::pending_migrations(p.as_ref())[0].partially_completed);

    // 4. 故障清除后重试，成功落盘返回 `Persisted`。
    assert_eq!(
        HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::Persisted
    );
    assert_eq!(secrets.password(&old_svc, "git"), None);
    assert_eq!(
        secrets.password(&new_svc, "git").as_deref(),
        Some("zero-change-secret")
    );
    assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref()).is_empty());
}

/// 全量清空（`clear_all_outcome` 与 `retry_pending_clears(false)`）四态协同处置 `host-alias-migrations.json`：
/// 无半途凭据的挂起锚点随清空一并移除；含半途凭据迁移的锚点剥离已失效书签 / 字典字段并保留可收敛恢复；
/// 损坏或不可读锚点严格保护原文件不删；挂起清空重试时校验锚点基准，并发新增时拒绝误删。
#[test]
fn clear_all_and_retry_coordinate_host_alias_migrations_four_state_safety() {
    // (a) 仅涉及书签 / 未开始复制凭据的挂起记录：全量清空后直接移除 `host-alias-migrations.json`，重启无幽灵横幅。
    {
        let dir = TempDir::new("spooky-clear-all-removes-unstarted-alias");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);
        let migrations_path = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-clear", "/srv/repo"),
            None,
            None,
        )
        .expect("add bookmark");

        block_lock_with_dir(&lock_path);
        assert_eq!(
            HostAliasRecordsEngine::rename("old-clear", "new-clear", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::QueuedPending
        );
        unblock_lock_dir(&lock_path);
        assert!(migrations_path.exists());

        assert_eq!(p.clear_all_outcome(), ClearExecutionOutcome::Succeeded);
        assert!(
            !migrations_path.exists(),
            "clear_all must remove host-alias-migrations.json when no in-flight credential migration exists"
        );

        let reopened = FilePersistence::new(support, cache);
        assert!(HostAliasRecordsEngine::pending_migrations(reopened.as_ref()).is_empty());
    }

    // (b) 存在半途 `CopiedToDestination` 凭据迁移记录：全量清空保留凭据恢复项、剥离书签 / 字典字段，重开后重试可收敛。
    {
        let dir = TempDir::new("spooky-clear-all-preserves-inflight-cred");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let migrations_path = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-inflight", "/srv/repo"),
            None,
            None,
        )
        .expect("add bookmark");

        let old_svc = format!(
            "{}old-inflight",
            HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX
        );
        let new_svc = format!(
            "{}new-inflight",
            HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX
        );
        secrets
            .set_password("inflight-secret", &old_svc, "git")
            .expect("seed secret");

        secrets.arm_fail_next_remove();
        assert_eq!(
            HostAliasRecordsEngine::rename(
                "old-inflight",
                "new-inflight",
                &bm,
                p.as_ref(),
                &secrets
            ),
            HostAliasMigrationOutcome::PartiallyCompleted
        );
        assert!(migrations_path.exists());

        assert_eq!(p.clear_all_outcome(), ClearExecutionOutcome::Succeeded);
        assert!(
            migrations_path.exists(),
            "clear_all must preserve in-flight credential migration anchor"
        );

        let anchor_doc: serde_json::Value =
            serde_json::from_slice(&fs::read(&migrations_path).expect("read preserved anchor"))
                .expect("parse preserved anchor");
        assert_eq!(anchor_doc[0]["bookmarkTargets"], serde_json::json!([]));
        assert_eq!(anchor_doc[0]["dictionarySourceKeys"], serde_json::json!({}));

        // 重开后虽然书签文件已被清空，仍可安全重试收敛半途凭据并清理锚点。
        let reopened = FilePersistence::new(support, cache);
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let pending = HostAliasRecordsEngine::pending_migrations(reopened.as_ref());
        assert_eq!(pending.len(), 1);
        assert_eq!(
            HostAliasRecordsEngine::retry(
                &pending[0].id,
                &reopened_bm,
                reopened.as_ref(),
                &secrets
            ),
            HostAliasMigrationOutcome::Persisted
        );
        assert_eq!(secrets.password(&old_svc, "git"), None);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("inflight-secret")
        );
        assert!(!migrations_path.exists());
    }

    // (c) 损坏的 `host-alias-migrations.json`：保护原文件绝不删除，分别覆盖无其他分桶与有其他分桶结果，修复前重试仍失败。
    for with_other_bucket in [false, true] {
        let dir = TempDir::new("spooky-clear-all-corrupted-alias-anchor");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        fs::create_dir_all(&support).expect("create support dir");

        let p = FilePersistence::new(support.clone(), cache.clone());

        if with_other_bucket {
            p.set_integer("historyPageSize", 300);
        }

        let migrations_path = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);
        fs::write(&migrations_path, b"{corrupted-host-alias-migrations")
            .expect("write corrupted migrations anchor");

        let expected_initial = if with_other_bucket {
            ClearExecutionOutcome::FailedPartiallyCompleted
        } else {
            ClearExecutionOutcome::FailedNotStarted
        };
        assert_eq!(p.clear_all_outcome(), expected_initial);
        assert!(
            migrations_path.exists(),
            "corrupted host-alias-migrations.json must never be deleted by clear_all"
        );

        let expected_retry = if with_other_bucket {
            ClearRetryOutcome::PartiallyCompletedFailure
        } else {
            ClearRetryOutcome::TransientFailure
        };
        assert_eq!(p.retry_pending_clears(false), expected_retry);
        assert!(migrations_path.exists());

        p.cancel_pending_clears();
        assert!(migrations_path.exists());
    }

    // (d) `.storage.lock` 阻塞挂起全量清空期间，他例新增 `host-alias-migrations.json` →
    //     解锁后 `retry_pending_clears(false)` 检测到基准偏离返回 `Conflicted`，绝不误删新锚点。
    {
        let dir = TempDir::new("spooky-clear-all-retry-alias-conflict");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);
        let migrations_path = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        p.set_integer("historyPageSize", 100);

        block_lock_with_dir(&lock_path);
        assert_eq!(
            p.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );

        // 挂起期间另一实例写入了新的合法迁移锚点文件。
        let peer_p = FilePersistence::new(support.clone(), cache.clone());
        let peer_bm = BookmarkEngine::new(Arc::clone(&peer_p) as Arc<dyn PersistencePort>, None);
        let peer_secrets = CountingFaultSecretStore::new();
        let peer_old_svc = format!("{}peer-old", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        peer_secrets
            .set_password("peer-secret", &peer_old_svc, "git")
            .expect("seed peer secret");

        let baseline = HostAliasSshConfigBaseline {
            config_path: dir.path().join("ssh_cfg").to_string_lossy().into_owned(),
            host_name: "10.0.0.9".to_owned(),
            user: "git".to_owned(),
            port: String::new(),
            identity_file: String::new(),
        };
        let _ = HostAliasRecordsEngine::begin_with_ssh_config(
            "peer-old",
            "peer-new",
            baseline,
            &peer_bm,
            peer_p.as_ref(),
            &peer_secrets,
        )
        .expect("peer writes new anchor while clear_all is pending");
        assert!(migrations_path.exists());

        unblock_lock_dir(&lock_path);

        assert_eq!(p.retry_pending_clears(false), ClearRetryOutcome::Conflicted);
        assert!(p.has_conflicted_pending_clear(false));
        assert_eq!(
            p.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Conflicted,
            "flush_pending_writes_outcome must report Conflicted when pending_host_alias_migrations_clear is Conflicted"
        );
        assert!(
            migrations_path.exists(),
            "retry_pending_clears must not delete host-alias-migrations.json created after clear_all started"
        );
    }

    // (e) 锚点路径在清空发起时刻不可验证（目录占位导致 `Unverifiable`）时，
    //     `flush_pending_writes_outcome` 必须报告 `Conflicted` 而非 `TransientFailure` 或 `Succeeded`。
    {
        let dir = TempDir::new("spooky-clear-all-alias-unverifiable-flush");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let migrations_path = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);
        fs::create_dir_all(&migrations_path).expect("create blocking dir at migrations path");

        let p = FilePersistence::new(support, cache);
        assert_eq!(
            p.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        assert_eq!(
            p.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Conflicted,
            "flush_pending_writes_outcome must report Conflicted when pending_host_alias_migrations_clear is Unverifiable"
        );
    }
}

/// 未迁移态下已删除的旧源 `hostingAssociations` 经 `.migration-pending.json` 屏蔽后，
/// 若锁阻塞入队的远端关联被 `clear_pending_association_for_remote` 或 `clear_conflicted_associations`
/// （含持锁路径与锁阻塞回退路径）清空，必须从磁盘重新校准屏蔽表且绝不复活旧源数据。
#[test]
fn clearing_pending_association_recalibrates_legacy_suppression_without_resurrection() {
    let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));
    let legacy_remote = "git@legacy-host:org/legacy.git";
    let fresh_remote = "git@fresh-host:org/fresh.git";

    // 辅助函数：构造未迁移持久化环境，旧源存在 `hostingAssociations` 且用户已显式删除该键落盘屏蔽。
    let setup_suppressed_env = |prefix: &str| {
        let dir = TempDir::new(prefix);
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(support.clone(), cache.clone()));
        let legacy_assoc = PullRequestAssociation::new(
            "11111111-1111-1111-1111-111111111111",
            Some("org/legacy".to_owned()),
        );
        let legacy_map = HashMap::from([(legacy_remote.to_owned(), legacy_assoc)]);
        let legacy_bytes = serde_json::to_vec(&legacy_map).expect("encode legacy associations");
        legacy.set_data(PullRequestAssociations::KEY, legacy_bytes);

        let p = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        let secrets = Arc::new(InMemorySecretStore::new());
        let accounts = HostingAccountsEngine::new(
            Arc::clone(&p) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );

        let saved_account = accounts
            .save_token(
                &HostingUser {
                    username: "alice".to_owned(),
                    name: Some("Alice".to_owned()),
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_suppression_calibration_token",
            )
            .expect("save active account");

        // 删除旧源关联，使 `.migration-pending.json` 持久化 `SuppressKey("hostingAssociations")`。
        assert!(PullRequestAssociations::load(p.as_ref()).contains_key(legacy_remote));
        p.remove_object(PullRequestAssociations::KEY);
        assert!(PullRequestAssociations::load(p.as_ref()).is_empty());

        (dir, support, cache, lock_path, p, secrets, saved_account)
    };

    // 路径 A：`clear_pending_association_for_remote` 清空最后一条队列项后必须重新校准屏蔽表。
    {
        let (_dir, _support, _cache, lock_path, p, _secrets, account) =
            setup_suppressed_env("spooky-assoc-clear-remote-recalibrate");

        block_lock_with_dir(&lock_path);
        assert_eq!(
            PullRequestAssociations::set_based_on(
                None,
                Some(PullRequestAssociation::new(
                    &account.id,
                    Some("org/fresh".to_owned())
                )),
                fresh_remote,
                p.as_ref(),
            ),
            Ok(PersistenceDisposition::QueuedPending)
        );
        unblock_lock_dir(&lock_path);

        p.clear_pending_association_for_remote(fresh_remote);
        assert!(!p.has_pending_writes());
        assert!(
            PullRequestAssociations::load(p.as_ref()).is_empty(),
            "legacy deleted hostingAssociations must not resurrect after clear_pending_association_for_remote"
        );
    }

    // 路径 B：`clear_conflicted_associations`（分别验证持锁路径与锁阻塞回退路径）均不得复活已删旧源数据。
    for block_during_clear in [false, true] {
        let (_dir, support, cache, lock_path, p, secrets, account) =
            setup_suppressed_env("spooky-assoc-clear-conflicted-recalibrate");

        block_lock_with_dir(&lock_path);
        assert_eq!(
            PullRequestAssociations::set_based_on(
                None,
                Some(PullRequestAssociation::new(
                    &account.id,
                    Some("org/fresh".to_owned())
                )),
                fresh_remote,
                p.as_ref(),
            ),
            Ok(PersistenceDisposition::QueuedPending)
        );
        unblock_lock_dir(&lock_path);

        // 另一实例并发删除目标账号，使冲刷命中重放冲突。
        let peer_p = FilePersistence::new(support, cache);
        let peer_accounts = HostingAccountsEngine::new(
            Arc::clone(&peer_p) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );
        assert!(peer_accounts.remove(&account.id).expect("peer remove"));

        assert_eq!(
            p.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Conflicted
        );
        assert!(p.has_pending_association_conflict_for_remote(fresh_remote));

        if block_during_clear {
            block_lock_with_dir(&lock_path);
            p.clear_conflicted_associations();
            unblock_lock_dir(&lock_path);
        } else {
            p.clear_conflicted_associations();
        }

        assert!(!p.has_pending_writes());
        assert!(
            PullRequestAssociations::load(p.as_ref()).is_empty(),
            "legacy deleted hostingAssociations must not resurrect after clear_conflicted_associations"
        );
    }
}
