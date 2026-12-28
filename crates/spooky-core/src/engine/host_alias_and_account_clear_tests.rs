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
use crate::engine::credentials::{
    AccountGitCredentialsEngine, PullRequestAssociation, PullRequestAssociationError,
    PullRequestAssociations, PullRequestServices, PullRequestTarget,
};
use crate::engine::file_persistence::wire::STORAGE_LOCK_FILE_NAME;
use crate::engine::file_persistence::{
    ClearExecutionOutcome, ClearRetryOutcome, FilePersistence, PersistenceFlushOutcome,
    StorageBucket,
};
use crate::engine::host_aliases::{
    HostAliasCancelOutcome, HostAliasMigrationOutcome, HostAliasRecordsEngine,
    HostAliasSshConfigBaseline, SidebarMigrationClaim,
};
use crate::engine::hosting_accounts::{
    HostingAccountStoreError, HostingAccountsEngine, OAuthRenewer,
};
use crate::engine::mount_state::ServerLocalLocation;
use crate::engine::ports::{
    DataLoadState, DictionaryUpdateStatus, InMemoryPersistence, InMemorySecretStore,
    PersistenceDisposition, PersistencePort, SecretStoreError, SecretStorePort,
};
use crate::engine::storage::{BranchArchivingEngine, RemoteFetchTimesEngine};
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

    /// 可选回调：在 `set_password_if_absent` 执行前立即触发（用于注入并发同值抢占写入）。
    on_before_set_if_absent: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,

    /// 可选回调：在 `set_password` 真正写入成功后立即触发（用于复现跨实例取消或源凭据并发轮换窗口）。
    on_set_succeeded: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,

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
            on_before_set_if_absent: Mutex::new(None),
            on_set_succeeded: Mutex::new(None),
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

    /// 安装在 `set_password_if_absent` 执行前立即触发的回调（一次性）。
    fn set_on_before_set_if_absent(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self
            .on_before_set_if_absent
            .lock()
            .expect("before set hook lock") = Some(Box::new(hook));
    }

    /// 安装在目标凭据写入成功后立即执行的回调（一次性）。
    fn set_on_set_succeeded(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.on_set_succeeded.lock().expect("set hook lock") = Some(Box::new(hook));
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

        let res = self.inner.set_password(password, service, account);

        if res.is_ok() {
            let hook = self.on_set_succeeded.lock().expect("set hook lock").take();

            if let Some(hook) = hook {
                hook();
            }
        }

        res
    }

    fn set_password_if_absent(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        self.set_calls.fetch_add(1, Ordering::SeqCst);

        if self.fail_next_set.swap(false, Ordering::SeqCst) {
            return Err(SecretStoreError::Exit(51));
        }

        if let Some(hook) = self
            .on_before_set_if_absent
            .lock()
            .expect("before set hook lock")
            .take()
        {
            hook();
        }

        let res = self
            .inner
            .set_password_if_absent(password, service, account);

        if matches!(res, Ok(true)) {
            let hook = self.on_set_succeeded.lock().expect("set hook lock").take();

            if let Some(hook) = hook {
                hook();
            }
        }

        res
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

    fn remove_password_if_matching(
        &self,
        expected_password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        self.remove_calls.fetch_add(1, Ordering::SeqCst);

        if self.fail_next_remove.swap(false, Ordering::SeqCst) {
            return Err(SecretStoreError::Exit(52));
        }

        let res = self
            .inner
            .remove_password_if_matching(expected_password, service, account);

        if matches!(res, Ok(true))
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
            HostAliasMigrationOutcome::Conflict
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
            "source credential blocked due to occupied destination must remain intact"
        );
        assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref())[0].has_conflict);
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
            assert_eq!(
                HostAliasRecordsEngine::cancel(&pending[0].id, &bm, p.as_ref(), &secrets),
                HostAliasCancelOutcome::Cancelled
            );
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

    // 故障点 (4)：源凭据已删除但持久化 `Completed` 写盘失败（磁盘真实停在 `RemovingSource`），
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

        // 在 `remove_password_if_matching` 真正删除旧源凭据成功的一瞬间阻塞 `.host-alias-migrations.lock`，
        // 使磁盘锚点真实停留在 `RemovingSource` 而无法更新为 `Completed`。
        let lock_for_hook = mig_lock.clone();
        secrets.set_on_remove_succeeded(move || {
            block_lock_with_dir(&lock_for_hook);
        });

        let outcome = HostAliasRecordsEngine::rename("old-p", "new-p", &bm, p.as_ref(), &secrets);
        assert_eq!(outcome, HostAliasMigrationOutcome::PartiallyCompleted);

        // 确认源凭据已删除且目标凭据已写入，磁盘锚点仍停留在 `removingSource`。
        assert_eq!(secrets.password(&old_svc, "git"), None);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("secret-v1")
        );

        let progress_path = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);
        let raw_anchor = fs::read_to_string(&progress_path).expect("read anchor");
        assert!(
            raw_anchor.contains("removingSource"),
            "anchor must authentically remain at removingSource after progress lock failure"
        );

        if recreate_source_secret {
            // 用户随后在源别名下新建了全新的凭据 `secret-v2`。
            secrets
                .set_password("secret-v2", &old_svc, "git")
                .expect("recreate source secret v2");
        }

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);

        // 解锁前再次重试：若源已删则因进度锁阻塞返回 `PartiallyCompleted`；若源重建为 `v2` 则命中冲突返回 `Conflict`，均 0 次写删凭据。
        secrets.reset_counts();
        let locked_retry = HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets);

        if recreate_source_secret {
            assert_eq!(locked_retry, HostAliasMigrationOutcome::Conflict);
        } else {
            assert_eq!(locked_retry, HostAliasMigrationOutcome::PartiallyCompleted);
        }

        assert_eq!(secrets.set_count(), 0);
        assert_eq!(
            secrets.remove_count(),
            0,
            "retry after source removal must never delete when source is absent or recreated"
        );

        // 解锁 `.host-alias-migrations.lock` 后重试：0 次写删凭据；源已删直接收敛，源重建为 `v2` 则保留冲突与两端凭据。
        unblock_lock_dir(&mig_lock);
        let unlocked_retry =
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets);
        assert_eq!(secrets.set_count(), 0);
        assert_eq!(
            secrets.remove_count(),
            0,
            "retry after source removal must perform 0 secret deletes"
        );
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("secret-v1")
        );

        if recreate_source_secret {
            assert_eq!(unlocked_retry, HostAliasMigrationOutcome::Conflict);
            assert_eq!(
                secrets.password(&old_svc, "git").as_deref(),
                Some("secret-v2"),
                "recreated new secret on old alias must be preserved intact"
            );
            assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref())[0].has_conflict);
        } else {
            assert_eq!(unlocked_retry, HostAliasMigrationOutcome::Persisted);
            assert_eq!(secrets.password(&old_svc, "git"), None);
            assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref()).is_empty());
            assert!(!progress_path.exists());
        }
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
        assert_eq!(
            HostAliasRecordsEngine::cancel(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasCancelOutcome::Cancelled
        );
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

    // 3. 目标凭据写入失败：已持久化 `CopyStarted` 与摘要，返回 `PartiallyCompleted` 并保留可恢复锚点。
    secrets.arm_fail_next_set();
    assert_eq!(
        HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::PartiallyCompleted
    );
    assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref())[0].partially_completed);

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
        assert_eq!(anchor_doc[0]["dictionaryPlans"], serde_json::json!([]));
        assert_eq!(
            anchor_doc[0]["authorizationCleared"],
            serde_json::json!(true)
        );
        assert_eq!(anchor_doc[0]["hasConflict"], serde_json::json!(true));

        // 重开后因全量清空已撤销推进授权，`retry` 必须报 `Conflict` 且绝不删除源凭据；
        // 随后显式 `cancel` 安全清理目标副本、保留源凭据并删除锚点文件。
        let reopened = FilePersistence::new(support, cache);
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let pending = HostAliasRecordsEngine::pending_migrations(reopened.as_ref());
        assert_eq!(pending.len(), 1);
        assert!(pending[0].has_conflict);
        assert_eq!(
            HostAliasRecordsEngine::retry(
                &pending[0].id,
                &reopened_bm,
                reopened.as_ref(),
                &secrets
            ),
            HostAliasMigrationOutcome::Conflict
        );
        assert_eq!(
            secrets.password(&old_svc, "git").as_deref(),
            Some("inflight-secret")
        );

        assert_eq!(
            HostAliasRecordsEngine::cancel(
                &pending[0].id,
                &reopened_bm,
                reopened.as_ref(),
                &secrets
            ),
            HostAliasCancelOutcome::Cancelled
        );
        assert_eq!(
            secrets.password(&old_svc, "git").as_deref(),
            Some("inflight-secret")
        );
        assert_eq!(secrets.password(&new_svc, "git"), None);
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

/// 并发取消主机别名迁移时，若实例 A 已写入目标凭据副本但尚未落盘 `CopiedToDestination`（磁盘锚点仍停在 `CopyStarted`），
/// 实例 B 调用 `cancel` 清理目标副本与锚点后，实例 A 绝不得重新写入锚点并删除最后一份源凭据。
#[test]
fn host_alias_concurrent_cancel_during_copy_started_preserves_source_credential() {
    let dir = TempDir::new("spooky-host-alias-cancel-race");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");

    let p_a = FilePersistence::new(support.clone(), cache.clone());
    let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);

    let p_b = FilePersistence::new(support, cache);
    let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);

    let secrets = Arc::new(CountingFaultSecretStore::new());
    let old_svc = format!("{}old-race", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    let new_svc = format!("{}new-race", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);

    bm_a.add(
        EngineRepositoryLocation::remote("old-race", "/srv/app"),
        None,
        None,
    )
    .expect("add remote bookmark");

    secrets
        .set_password("only-secret", &old_svc, "git")
        .expect("seed source secret");

    // 在实例 A 刚把副本写入目标服务名、尚未记录 `CopiedToDestination` 时，由实例 B 并发执行取消。
    let p_b_for_hook = Arc::clone(&p_b);
    let secrets_for_hook = Arc::clone(&secrets);

    secrets.set_on_set_succeeded(move || {
        let pending = HostAliasRecordsEngine::pending_migrations(p_b_for_hook.as_ref());
        assert_eq!(pending.len(), 1);

        let cancelled = HostAliasRecordsEngine::cancel(
            &pending[0].id,
            &bm_b,
            p_b_for_hook.as_ref(),
            secrets_for_hook.as_ref(),
        );
        assert_eq!(cancelled, HostAliasCancelOutcome::Cancelled);
    });

    let outcome = HostAliasRecordsEngine::rename(
        "old-race",
        "new-race",
        &bm_a,
        p_a.as_ref(),
        secrets.as_ref(),
    );

    assert_ne!(
        outcome,
        HostAliasMigrationOutcome::Persisted,
        "concurrently cancelled migration must not finish as Persisted"
    );
    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("only-secret"),
        "source credential must remain intact after concurrent cancel removed the destination copy"
    );
    assert_eq!(
        secrets.password(&new_svc, "git"),
        None,
        "cancelled destination copy must remain absent"
    );
}

/// 首次执行主机别名迁移时，若在目标凭据写入完成后、删除源凭据前，源服务名下的同一账户被并发更新为新凭据，
/// 迁移必须检测到源值漂移并保留新凭据，绝不得返回 `Persisted` 或删除新写入的源凭据。
#[test]
fn host_alias_source_credential_rotated_during_first_migration_is_not_deleted() {
    let dir = TempDir::new("spooky-host-alias-source-rotate");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");

    let p = FilePersistence::new(support, cache);
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = Arc::new(CountingFaultSecretStore::new());

    let old_svc = format!("{}old-rot", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    let new_svc = format!("{}new-rot", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);

    bm.add(
        EngineRepositoryLocation::remote("old-rot", "/srv/app"),
        None,
        None,
    )
    .expect("add remote bookmark");

    secrets
        .set_password("secret-v1", &old_svc, "git")
        .expect("seed v1 secret");

    // 写入目标凭据成功后、删除源凭据之前，并发把源凭据更新为 `"secret-v2"`。
    let secrets_for_hook = Arc::clone(&secrets);
    let old_svc_for_hook = old_svc.clone();

    secrets.set_on_set_succeeded(move || {
        secrets_for_hook
            .set_password("secret-v2", &old_svc_for_hook, "git")
            .expect("rotate source secret to v2");
    });

    let outcome =
        HostAliasRecordsEngine::rename("old-rot", "new-rot", &bm, p.as_ref(), secrets.as_ref());

    assert_ne!(
        outcome,
        HostAliasMigrationOutcome::Persisted,
        "first migration must not report Persisted when source credential rotated mid-copy"
    );
    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("secret-v2"),
        "newly rotated source credential secret-v2 must be preserved"
    );
    assert_eq!(
        secrets.password(&new_svc, "git").as_deref(),
        Some("secret-v1"),
        "copied destination credential should keep the copied v1 snapshot"
    );
}

/// 当带 SSH 配置基准的迁移因源凭据删除失败进入 `PartiallyCompleted`，且 `~/.ssh/config` 已被恢复回旧别名触发冲突后，
/// 执行 `clear_all_outcome()` 再重开实例继续重试时，仍必须保留 SSH 校验与冲突拦截，绝不得删掉源别名凭据。
#[test]
fn host_alias_clear_all_preserves_ssh_config_and_conflict_on_reopened_retry() {
    let dir = TempDir::new("spooky-host-alias-clear-keeps-ssh");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let ssh_config_path = dir.path().join("ssh_config");

    let old_ssh_text = "Host old-clr\n  HostName 10.0.2.1\n  User deploy\n";
    let new_ssh_text = "Host new-clr\n  HostName 10.0.2.1\n  User deploy\n";
    fs::write(&ssh_config_path, old_ssh_text).expect("write initial ssh config");

    let p = FilePersistence::new(support.clone(), cache.clone());
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = CountingFaultSecretStore::new();

    bm.add(
        EngineRepositoryLocation::remote("old-clr", "/srv/app"),
        None,
        None,
    )
    .expect("add bookmark");

    let old_svc = format!("{}old-clr", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    secrets
        .set_password("clr-secret", &old_svc, "deploy")
        .expect("seed source secret");

    let baseline = HostAliasSshConfigBaseline {
        config_path: ssh_config_path.to_string_lossy().into_owned(),
        host_name: "10.0.2.1".to_owned(),
        user: "deploy".to_owned(),
        port: String::new(),
        identity_file: String::new(),
    };

    let migration_id = HostAliasRecordsEngine::begin_with_ssh_config(
        "old-clr",
        "new-clr",
        baseline,
        &bm,
        p.as_ref(),
        &secrets,
    )
    .expect("begin migration with ssh config");

    fs::write(&ssh_config_path, new_ssh_text).expect("persist renamed ssh config");

    // 令目标复制成功、源凭据删除首次失败，使迁移停在 `PartiallyCompleted`。
    secrets.arm_fail_next_remove();
    assert_eq!(
        HostAliasRecordsEngine::continue_after_ssh_config_persisted(
            &migration_id,
            &bm,
            p.as_ref(),
            &secrets,
        ),
        HostAliasMigrationOutcome::PartiallyCompleted
    );

    // 恢复 `~/.ssh/config` 回旧别名，确认普通重试返回 `Conflict`。
    fs::write(&ssh_config_path, old_ssh_text).expect("restore old ssh config");
    assert_eq!(
        HostAliasRecordsEngine::retry(&migration_id, &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::Conflict
    );

    // 执行全量清空并重开全新实例后再次重试，仍必须阻止删除并保留源凭据。
    assert_eq!(p.clear_all_outcome(), ClearExecutionOutcome::Succeeded);

    let reopened = FilePersistence::new(support, cache);
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    let pending = HostAliasRecordsEngine::pending_migrations(reopened.as_ref());
    assert_eq!(pending.len(), 1);

    let retry_after_clear =
        HostAliasRecordsEngine::retry(&pending[0].id, &reopened_bm, reopened.as_ref(), &secrets);

    assert_eq!(
        retry_after_clear,
        HostAliasMigrationOutcome::Conflict,
        "clear_all must preserve ssh_config baseline so retry after clear still detects conflict"
    );
    assert_eq!(
        secrets.password(&old_svc, "deploy").as_deref(),
        Some("clr-secret"),
        "source credential must remain intact when ssh_config was restored to old alias"
    );
}

/// 在 `begin_with_ssh_config` 之后、`continue_after_ssh_config_persisted` 之前，
/// 若临时 `ssh_config` 中新别名的 `HostName` 被篡改为另一台主机，
/// 首次继续执行必须在改写书签、六类字典与凭据之前即拦截返回 `Conflict`。
#[test]
fn host_alias_continue_after_ssh_config_persisted_verifies_ssh_before_mutating_bookmarks() {
    let dir = TempDir::new("spooky-host-alias-ssh-before-bookmarks");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let ssh_config_path = dir.path().join("ssh_config");

    let old_ssh_text = "Host old-ssh\n  HostName 10.0.3.1\n  User git\n";
    let mutated_ssh_text = "Host new-ssh\n  HostName 10.0.3.99\n  User git\n";
    fs::write(&ssh_config_path, old_ssh_text).expect("write initial ssh config");

    let p = FilePersistence::new(support.clone(), cache.clone());
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = CountingFaultSecretStore::new();

    let old_loc = EngineRepositoryLocation::remote("old-ssh", "/app");
    bm.add(old_loc.clone(), None, None).expect("add bookmark");

    p.set_integer_dictionary(
        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        HashMap::from([("old-ssh:/app".to_owned(), 2)]),
    );

    let old_svc = format!("{}old-ssh", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    let new_svc = format!("{}new-ssh", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    secrets
        .set_password("ssh-secret", &old_svc, "git")
        .expect("seed source secret");

    let baseline = HostAliasSshConfigBaseline {
        config_path: ssh_config_path.to_string_lossy().into_owned(),
        host_name: "10.0.3.1".to_owned(),
        user: "git".to_owned(),
        port: String::new(),
        identity_file: String::new(),
    };

    let migration_id = HostAliasRecordsEngine::begin_with_ssh_config(
        "old-ssh",
        "new-ssh",
        baseline,
        &bm,
        p.as_ref(),
        &secrets,
    )
    .expect("begin with ssh config");

    // 改名落盘后且继续推进前，将新别名的 `HostName` 改为另一台主机。
    fs::write(&ssh_config_path, mutated_ssh_text).expect("write mutated ssh config");

    assert_eq!(
        HostAliasRecordsEngine::continue_after_ssh_config_persisted(
            &migration_id,
            &bm,
            p.as_ref(),
            &secrets,
        ),
        HostAliasMigrationOutcome::Conflict
    );

    // 重开持久化与书签引擎，确认书签、字典与凭据全部未发生迁移。
    let reopened = FilePersistence::new(support, cache);
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);

    let locations: Vec<EngineRepositoryLocation> = reopened_bm
        .repositories()
        .into_iter()
        .filter_map(|item| item.location)
        .collect();

    assert_eq!(
        locations,
        vec![old_loc],
        "bookmarks must not be mutated when ssh_config baseline verification fails"
    );

    let modes = reopened
        .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
        .unwrap_or_default();

    assert_eq!(
        modes.get("old-ssh:/app"),
        Some(&2),
        "dictionary entries must remain under old alias"
    );
    assert!(
        !modes.contains_key("new-ssh:/app"),
        "dictionary entries must not be remapped to new alias on SSH conflict"
    );
    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("ssh-secret")
    );
    assert_eq!(secrets.password(&new_svc, "git"), None);
}

/// 当源凭据删除失败使迁移进入 `PartiallyCompleted` 后调用 `cancel`，
/// 若清理目标凭据副本（`try_remove_password`）也失败，取消绝不得报告彻底完成或删掉恢复锚点。
#[test]
fn host_alias_cancel_preserves_anchor_when_removing_destination_copy_fails() {
    let dir = TempDir::new("spooky-host-alias-cancel-remove-fail");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");

    let p = FilePersistence::new(support.clone(), cache.clone());
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = CountingFaultSecretStore::new();

    bm.add(
        EngineRepositoryLocation::remote("old-c7", "/app"),
        None,
        None,
    )
    .expect("add bookmark");

    let old_svc = format!("{}old-c7", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    let new_svc = format!("{}new-c7", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    secrets
        .set_password("c7-secret", &old_svc, "git")
        .expect("seed source secret");

    // 首次迁移中令源凭据删除失败，停在 `PartiallyCompleted`。
    secrets.arm_fail_next_remove();
    assert_eq!(
        HostAliasRecordsEngine::rename("old-c7", "new-c7", &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::PartiallyCompleted
    );

    let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
    assert_eq!(pending.len(), 1);

    // 取消时令删除目标凭据副本失败，断言取消返回 `CleanupIncomplete` 且重开后仍保留待清理锚点。
    secrets.arm_fail_next_remove();
    let cancelled = HostAliasRecordsEngine::cancel(&pending[0].id, &bm, p.as_ref(), &secrets);

    assert_eq!(
        cancelled,
        HostAliasCancelOutcome::CleanupIncomplete,
        "cancel must report CleanupIncomplete when removing the destination credential copy fails"
    );

    let reopened = FilePersistence::new(support, cache);
    assert_eq!(
        HostAliasRecordsEngine::pending_migrations(reopened.as_ref()).len(),
        1,
        "pending migration anchor must be preserved after failed destination credential cleanup"
    );
    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("c7-secret")
    );
    assert_eq!(
        secrets.password(&new_svc, "git").as_deref(),
        Some("c7-secret")
    );
}

/// 当源凭据删除首次失败（锚点停在 `CopiedToDestination`）后目标凭据副本被外部移除时，
/// 再次 `retry` 不得误判为 `Persisted` 并清空恢复锚点。
#[test]
fn host_alias_retry_does_not_mark_persisted_when_destination_copy_is_missing() {
    let dir = TempDir::new("spooky-host-alias-retry-missing-dest");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");

    let p = FilePersistence::new(support.clone(), cache.clone());
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = CountingFaultSecretStore::new();

    bm.add(
        EngineRepositoryLocation::remote("old-c8", "/app"),
        None,
        None,
    )
    .expect("add bookmark");

    let old_svc = format!("{}old-c8", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    let new_svc = format!("{}new-c8", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    secrets
        .set_password("c8-secret", &old_svc, "git")
        .expect("seed source secret");

    // 令源凭据删除首次失败，使条目停留在 `CopiedToDestination`。
    secrets.arm_fail_next_remove();
    assert_eq!(
        HostAliasRecordsEngine::rename("old-c8", "new-c8", &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::PartiallyCompleted
    );

    let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
    assert_eq!(pending.len(), 1);

    // 移除目标服务名下的凭据副本后执行重试。
    secrets.remove_password(&new_svc, "git");
    assert_eq!(secrets.password(&new_svc, "git"), None);

    let retry_outcome = HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets);

    assert_ne!(
        retry_outcome,
        HostAliasMigrationOutcome::Persisted,
        "retry must not report Persisted when the destination credential copy disappeared"
    );

    let reopened = FilePersistence::new(support, cache);
    assert_eq!(
        HostAliasRecordsEngine::pending_migrations(reopened.as_ref()).len(),
        1,
        "recovery anchor must remain when destination copy disappeared before completion"
    );
    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("c8-secret")
    );
}

/// 主机别名迁移在发起时刻捕获字典源键快照后因锁阻塞暂停，
/// 挂起期间另一实例在 `workingCopyViewModes` 新增同旧别名下的新键 `old:/other`；
/// 解锁重试收敛后，必须仅重映射发起时存在的键，绝不得搬动后新增的 `old:/other`。
#[test]
fn host_alias_retry_only_remaps_dictionary_keys_captured_at_start() {
    let dir = TempDir::new("spooky-host-alias-dict-key-scope");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

    let p = FilePersistence::new(support.clone(), cache.clone());
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = CountingFaultSecretStore::new();

    bm.add(
        EngineRepositoryLocation::remote("old-d9", "/app"),
        None,
        None,
    )
    .expect("add bookmark");

    p.set_integer_dictionary(
        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        HashMap::from([("old-d9:/app".to_owned(), 2)]),
    );

    // 阻塞 `.storage.lock` 使书签落盘暂停，锚点仅冻结发起时刻的 `old-d9:/app`。
    block_lock_with_dir(&lock_path);
    assert_eq!(
        HostAliasRecordsEngine::rename("old-d9", "new-d9", &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::QueuedPending
    );
    unblock_lock_dir(&lock_path);

    // 解除锁后，由另一实例向 `workingCopyViewModes` 新增发起时尚不存在的 `old-d9:/other = 1`。
    let peer = FilePersistence::new(support.clone(), cache.clone());
    peer.update_integer_dictionary(
        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        &mut |mut records| {
            records.insert("old-d9:/other".to_owned(), 1);
            Some(records)
        },
    );

    let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
    assert_eq!(pending.len(), 1);

    assert_eq!(
        HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::Persisted
    );

    let reopened = FilePersistence::new(support, cache);
    let modes = reopened
        .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
        .unwrap_or_default();

    assert_eq!(modes.get("new-d9:/app"), Some(&2));
    assert_eq!(
        modes.get("old-d9:/other"),
        Some(&1),
        "key added after migration started must stay under old alias"
    );
    assert!(
        !modes.contains_key("new-d9:/other"),
        "retry must not remap dictionary keys that did not exist when migration began"
    );
}

/// 补齐双顺序并发取消（A 先完成复制与删源后 B 取消，以及 A 写完目标后 B 取消且孤儿回滚失败）下的凭据保护与锚点清理验证。
#[test]
fn host_alias_concurrent_cancel_both_orders_and_orphan_rollback_preserve_credentials() {
    // 顺序 2：A 在删源完成、尚未移除锚点时由 B 调用 `cancel`；随后再验证全部完成后 B 调用 `cancel` 返回 `NotFound`。
    {
        let dir = TempDir::new("spooky-host-alias-cancel-after-remove");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");

        let p_a = FilePersistence::new(support.clone(), cache.clone());
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        let p_b = FilePersistence::new(support.clone(), cache.clone());
        let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);

        let secrets = Arc::new(CountingFaultSecretStore::new());
        let old_svc = format!("{}old-ord2", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-ord2", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);

        bm_a.add(
            EngineRepositoryLocation::remote("old-ord2", "/srv/app"),
            None,
            None,
        )
        .expect("add bookmark");
        secrets
            .set_password("ord2-secret", &old_svc, "git")
            .expect("seed secret");

        let p_b_hook = Arc::clone(&p_b);
        let secrets_hook = Arc::clone(&secrets);
        let cancel_outcome_slot = Arc::new(Mutex::new(None));
        let cancel_slot_hook = Arc::clone(&cancel_outcome_slot);

        // 在 A 刚删完源凭据（磁盘仍处于 `RemovingSource`）时由 B 发起取消：B 绝不得删除唯一目标副本。
        secrets.set_on_remove_succeeded(move || {
            let pending = HostAliasRecordsEngine::pending_migrations(p_b_hook.as_ref());
            assert_eq!(pending.len(), 1);
            let outcome = HostAliasRecordsEngine::cancel(
                &pending[0].id,
                &bm_b,
                p_b_hook.as_ref(),
                secrets_hook.as_ref(),
            );
            *cancel_slot_hook.lock().expect("cancel slot") = Some(outcome);
        });

        let a_outcome = HostAliasRecordsEngine::rename(
            "old-ord2",
            "new-ord2",
            &bm_a,
            p_a.as_ref(),
            secrets.as_ref(),
        );
        let b_outcome = cancel_outcome_slot
            .lock()
            .expect("cancel slot")
            .expect("b cancel executed");

        // B 遇到 `RemovingSource` 返回 `CleanupIncomplete` 绝不删目标；A 将其推进为 `Completed` 并返回 `Conflict`。
        assert_eq!(b_outcome, HostAliasCancelOutcome::CleanupIncomplete);
        assert_eq!(a_outcome, HostAliasMigrationOutcome::Conflict);
        assert_eq!(secrets.password(&old_svc, "git"), None);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("ord2-secret"),
            "destination credential must survive when cancel races after source removal"
        );

        // 随后 B 再次取消：源已空、目标为唯一有效副本，安全保留目标并移除取消锚点；再次取消返回 `NotFound`。
        let pending = HostAliasRecordsEngine::pending_migrations(p_b.as_ref());
        assert_eq!(pending.len(), 1);
        assert!(pending[0].is_cancelling);

        let bm_b2 = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        assert_eq!(
            HostAliasRecordsEngine::cancel(&pending[0].id, &bm_b2, p_b.as_ref(), secrets.as_ref()),
            HostAliasCancelOutcome::Cancelled
        );
        assert_eq!(
            HostAliasRecordsEngine::cancel(&pending[0].id, &bm_b2, p_b.as_ref(), secrets.as_ref()),
            HostAliasCancelOutcome::NotFound
        );
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("ord2-secret")
        );
        assert!(HostAliasRecordsEngine::pending_migrations(p_b.as_ref()).is_empty());
        assert!(
            !support
                .join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME)
                .exists()
        );
    }

    // 正常完成后再调用 `cancel` 必须返回 `NotFound` 且保留目标凭据。
    {
        let dir = TempDir::new("spooky-host-alias-cancel-after-finish");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");

        let p = FilePersistence::new(support, cache);
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();
        let old_svc = format!("{}old-fin", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-fin", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);

        secrets
            .set_password("fin-secret", &old_svc, "git")
            .expect("seed secret");
        assert_eq!(
            HostAliasRecordsEngine::rename("old-fin", "new-fin", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Persisted
        );
        assert_eq!(
            HostAliasRecordsEngine::cancel("NON-EXISTENT-ID", &bm, p.as_ref(), &secrets),
            HostAliasCancelOutcome::NotFound
        );
        assert_eq!(secrets.password(&old_svc, "git"), None);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("fin-secret")
        );
    }
}

/// 全面覆盖凭据基线核验边界：目标预存凭据冲突、源删除后以新值重建、端口读取失败与正常迁移无明文落盘。
#[test]
fn host_alias_credential_baseline_conflict_recreation_read_failure_and_normal_migration() {
    // (a) 目标已预存凭据：绝不覆盖目标、绝不删除源、返回 `Conflict` 且保留进度。
    {
        let dir = TempDir::new("spooky-host-alias-dest-preexisting");
        let p = FilePersistence::new(dir.path().join("support"), dir.path().join("cache"));
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let old_svc = format!("{}old-pre", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-pre", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("src-val", &old_svc, "git")
            .expect("seed src");
        secrets
            .set_password("existing-dest-val", &new_svc, "git")
            .expect("seed dest");

        assert_eq!(
            HostAliasRecordsEngine::rename("old-pre", "new-pre", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Conflict
        );
        assert_eq!(
            secrets.password(&old_svc, "git").as_deref(),
            Some("src-val")
        );
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("existing-dest-val")
        );

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);
        assert!(pending[0].has_conflict);
    }

    // (b) 复制完成后源被删除并以新值重建：重试返回 `Conflict`，两端均保留，进度保留。
    {
        let dir = TempDir::new("spooky-host-alias-source-deleted-recreated");
        let p = FilePersistence::new(dir.path().join("support"), dir.path().join("cache"));
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let old_svc = format!("{}old-rec", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-rec", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("rec-v1", &old_svc, "git")
            .expect("seed v1");

        secrets.arm_fail_next_remove();
        assert_eq!(
            HostAliasRecordsEngine::rename("old-rec", "new-rec", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        secrets.remove_password(&old_svc, "git");
        secrets
            .set_password("rec-v2", &old_svc, "git")
            .expect("recreate v2");

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Conflict
        );
        assert_eq!(secrets.password(&old_svc, "git").as_deref(), Some("rec-v2"));
        assert_eq!(secrets.password(&new_svc, "git").as_deref(), Some("rec-v1"));
        assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref())[0].has_conflict);
    }

    // (c) 端口读取失败（复制后恢复时源读失败与目标读失败）：保留进度并返回 `PartiallyCompleted`，恢复后正常收敛。
    {
        let dir = TempDir::new("spooky-host-alias-cred-read-error");
        let p = FilePersistence::new(dir.path().join("support"), dir.path().join("cache"));
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let old_svc = format!("{}old-rd", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-rd", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("rd-secret", &old_svc, "git")
            .expect("seed secret");

        secrets.arm_fail_next_remove();
        assert_eq!(
            HostAliasRecordsEngine::rename("old-rd", "new-rd", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        secrets.arm_fail_next_read_for(&old_svc);
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        secrets.arm_fail_next_read_for(&new_svc);
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Persisted
        );
        assert_eq!(secrets.password(&old_svc, "git"), None);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("rd-secret")
        );
        assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref()).is_empty());
    }
}

/// 覆盖 Clear 中途锁阻塞后经 `retry_pending_clears` 恢复、冲突后取消清理以及重复 Clear 幂等不复活已清数据。
#[test]
fn host_alias_clear_mid_failure_recovery_cancel_and_idempotent_repeat() {
    let dir = TempDir::new("spooky-host-alias-clear-recovery-matrix");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let mig_lock = support.join(HostAliasRecordsEngine::MIGRATIONS_LOCK_FILE_NAME);
    let mig_file = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

    let p = FilePersistence::new(support.clone(), cache.clone());
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = CountingFaultSecretStore::new();

    bm.add(
        EngineRepositoryLocation::remote("old-cm", "/srv/app"),
        None,
        None,
    )
    .expect("add bookmark");
    p.set_integer_dictionary(
        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        HashMap::from([("old-cm:/srv/app".to_owned(), 2)]),
    );

    let old_svc = format!("{}old-cm", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    let new_svc = format!("{}new-cm", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    secrets
        .set_password("cm-secret", &old_svc, "git")
        .expect("seed secret");

    secrets.arm_fail_next_remove();
    assert_eq!(
        HostAliasRecordsEngine::rename("old-cm", "new-cm", &bm, p.as_ref(), &secrets),
        HostAliasMigrationOutcome::PartiallyCompleted
    );

    // 阻塞 `.host-alias-migrations.lock` 使 `clear_all_outcome` 中途部分失败。
    block_lock_with_dir(&mig_lock);
    assert_eq!(
        p.clear_all_outcome(),
        ClearExecutionOutcome::FailedPartiallyCompleted
    );

    // 解锁后重试清空：剥离书签与字典字段并撤销推进授权，保留冲突锚点。
    unblock_lock_dir(&mig_lock);
    assert_eq!(p.retry_pending_clears(false), ClearRetryOutcome::Succeeded);
    assert!(mig_file.exists());

    // 重复执行 Clear 保持幂等且已清书签与字典绝不复活。
    assert_eq!(p.clear_all_outcome(), ClearExecutionOutcome::Succeeded);

    let reopened = FilePersistence::new(support, cache);
    let reopened_bm = BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
    assert!(reopened_bm.repositories().is_empty());
    assert!(
        reopened
            .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
            .is_none()
    );

    // 重开后 `retry` 必须报 `Conflict` 且绝不删除源凭据；随后 `cancel` 安全清掉目标副本并删掉锚点。
    let pending = HostAliasRecordsEngine::pending_migrations(reopened.as_ref());
    assert_eq!(pending.len(), 1);
    assert!(pending[0].has_conflict);
    assert_eq!(
        HostAliasRecordsEngine::retry(&pending[0].id, &reopened_bm, reopened.as_ref(), &secrets),
        HostAliasMigrationOutcome::Conflict
    );
    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("cm-secret")
    );

    assert_eq!(
        HostAliasRecordsEngine::cancel(&pending[0].id, &reopened_bm, reopened.as_ref(), &secrets),
        HostAliasCancelOutcome::Cancelled
    );
    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("cm-secret")
    );
    assert_eq!(secrets.password(&new_svc, "git"), None);
    assert!(!mig_file.exists());
}

/// 覆盖 SSH 配置删块拦截（零书签 / 字典 / 凭据改动）以及书签落盘后再发生 SSH 冲突时摘要精确暴露已完成范围。
#[test]
fn host_alias_ssh_config_removed_block_and_conflict_after_partial_bookmarks() {
    // (a) 首次继续前新别名块被外部删除：零改动返回 `Conflict` 且摘要 `bookmarks_completed == false`。
    {
        let dir = TempDir::new("spooky-host-alias-ssh-removed-block");
        let ssh_config_path = dir.path().join("ssh_config");
        fs::write(&ssh_config_path, "Host old-rm\n  HostName 10.0.4.1\n").expect("write ssh");

        let p = FilePersistence::new(dir.path().join("support"), dir.path().join("cache"));
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-rm", "/app"),
            None,
            None,
        )
        .expect("add bookmark");

        let baseline = HostAliasSshConfigBaseline {
            config_path: ssh_config_path.to_string_lossy().into_owned(),
            host_name: "10.0.4.1".to_owned(),
            user: String::new(),
            port: String::new(),
            identity_file: String::new(),
        };
        let migration_id = HostAliasRecordsEngine::begin_with_ssh_config(
            "old-rm",
            "new-rm",
            baseline,
            &bm,
            p.as_ref(),
            &secrets,
        )
        .expect("begin");

        fs::write(&ssh_config_path, "# empty\n").expect("delete block");

        assert_eq!(
            HostAliasRecordsEngine::continue_after_ssh_config_persisted(
                &migration_id,
                &bm,
                p.as_ref(),
                &secrets,
            ),
            HostAliasMigrationOutcome::Conflict
        );

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);
        assert!(pending[0].has_conflict);
        assert!(!pending[0].bookmarks_completed);
        assert_eq!(
            bm.repositories()
                .first()
                .and_then(|item| item.location.as_ref())
                .and_then(EngineRepositoryLocation::host),
            Some("old-rm")
        );
    }

    // (b) 书签已落盘、字典失败后 SSH 配置被篡改再重试：摘要包含 `bookmarks_completed == true` 与 `has_conflict == true`。
    {
        let dir = TempDir::new("spooky-host-alias-partial-bookmarks-then-ssh-conflict");
        let ssh_config_path = dir.path().join("ssh_config");
        fs::write(&ssh_config_path, "Host old-pb\n  HostName 10.0.4.2\n").expect("write ssh");

        let p = FilePersistence::new(dir.path().join("support"), dir.path().join("cache"));
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-pb", "/app"),
            None,
            None,
        )
        .expect("add bookmark");
        p.set_integer_dictionary(
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            HashMap::from([("old-pb:/app".to_owned(), 1)]),
        );

        let baseline = HostAliasSshConfigBaseline {
            config_path: ssh_config_path.to_string_lossy().into_owned(),
            host_name: "10.0.4.2".to_owned(),
            user: String::new(),
            port: String::new(),
            identity_file: String::new(),
        };
        let migration_id = HostAliasRecordsEngine::begin_with_ssh_config(
            "old-pb",
            "new-pb",
            baseline,
            &bm,
            p.as_ref(),
            &secrets,
        )
        .expect("begin");

        fs::write(&ssh_config_path, "Host new-pb\n  HostName 10.0.4.2\n").expect("rename ssh");

        let faulty_p = FailOnceDictPersistence::new(
            Arc::clone(&p),
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        );
        assert_eq!(
            HostAliasRecordsEngine::continue_after_ssh_config_persisted(
                &migration_id,
                &bm,
                &faulty_p,
                &secrets,
            ),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        // 书签已落盘到 `new-pb` 后篡改 SSH 配置并重试。
        fs::write(&ssh_config_path, "Host new-pb\n  HostName 10.0.4.99\n").expect("tamper ssh");
        assert_eq!(
            HostAliasRecordsEngine::retry(&migration_id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Conflict
        );

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);
        assert!(pending[0].has_conflict);
        assert!(pending[0].bookmarks_completed);
        assert!(!pending[0].dictionaries_completed);
    }
}

/// 覆盖取消清理失败后的重启恢复、重复取消返回 `NotFound`，以及目标已被用户替换为新凭据时取消绝不误删。
#[test]
fn host_alias_cancel_recovery_repeat_not_found_and_replaced_destination_protection() {
    // (a) 取消失败 → 重开可见 `is_cancelling == true` → 恢复后再次取消返回 `Cancelled` → 再次取消返回 `NotFound`。
    {
        let dir = TempDir::new("spooky-host-alias-cancel-full-cycle");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let old_svc = format!("{}old-cc", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-cc", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("cc-secret", &old_svc, "git")
            .expect("seed secret");

        secrets.arm_fail_next_remove();
        assert_eq!(
            HostAliasRecordsEngine::rename("old-cc", "new-cc", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        let id = pending[0].id.clone();

        secrets.arm_fail_next_remove();
        assert_eq!(
            HostAliasRecordsEngine::cancel(&id, &bm, p.as_ref(), &secrets),
            HostAliasCancelOutcome::CleanupIncomplete
        );

        let reopened = FilePersistence::new(support, cache);
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let after_reopen = HostAliasRecordsEngine::pending_migrations(reopened.as_ref());
        assert_eq!(after_reopen.len(), 1);
        assert!(after_reopen[0].is_cancelling);

        // 取消中记录不允许再经 `retry` 推进。
        assert_eq!(
            HostAliasRecordsEngine::retry(&id, &reopened_bm, reopened.as_ref(), &secrets),
            HostAliasMigrationOutcome::Conflict
        );

        // 恢复端口后再次取消成功收敛，随后重复取消返回 `NotFound`。
        assert_eq!(
            HostAliasRecordsEngine::cancel(&id, &reopened_bm, reopened.as_ref(), &secrets),
            HostAliasCancelOutcome::Cancelled
        );
        assert_eq!(
            HostAliasRecordsEngine::cancel(&id, &reopened_bm, reopened.as_ref(), &secrets),
            HostAliasCancelOutcome::NotFound
        );
        assert_eq!(
            secrets.password(&old_svc, "git").as_deref(),
            Some("cc-secret")
        );
        assert_eq!(secrets.password(&new_svc, "git"), None);
        assert!(HostAliasRecordsEngine::pending_migrations(reopened.as_ref()).is_empty());
    }

    // (b) 目标副本已被用户替换为其他凭据时，取消绝不得误删用户新凭据。
    {
        let dir = TempDir::new("spooky-host-alias-cancel-replaced-dest");
        let p = FilePersistence::new(dir.path().join("support"), dir.path().join("cache"));
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let old_svc = format!("{}old-rp", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-rp", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("rp-original", &old_svc, "git")
            .expect("seed src");

        secrets.arm_fail_next_remove();
        assert_eq!(
            HostAliasRecordsEngine::rename("old-rp", "new-rp", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        // 用户手动覆盖了目标凭据为全新密码。
        secrets
            .set_password("rp-user-new-secret", &new_svc, "git")
            .expect("replace dest");

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(
            HostAliasRecordsEngine::cancel(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasCancelOutcome::Cancelled
        );
        assert_eq!(
            secrets.password(&old_svc, "git").as_deref(),
            Some("rp-original")
        );
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("rp-user-new-secret"),
            "cancel must never delete a destination credential replaced by the user"
        );
        assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref()).is_empty());
    }
}

/// 覆盖复制后恢复的全部异常与收敛矩阵：两端均缺失、目标被替换、源已删且目标完整、以及写目标后进度中断重开恢复。
#[test]
fn host_alias_post_copy_recovery_matrix_missing_both_replaced_dest_and_mid_interrupt() {
    // (a) 源与目标两端均缺失 → `Conflict` 且保留进度记录。
    {
        let dir = TempDir::new("spooky-host-alias-both-missing");
        let p = FilePersistence::new(dir.path().join("support"), dir.path().join("cache"));
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let old_svc = format!("{}old-bm", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-bm", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("bm-secret", &old_svc, "git")
            .expect("seed");

        secrets.arm_fail_next_remove();
        assert_eq!(
            HostAliasRecordsEngine::rename("old-bm", "new-bm", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        secrets.remove_password(&old_svc, "git");
        secrets.remove_password(&new_svc, "git");

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Conflict
        );
        assert_eq!(
            HostAliasRecordsEngine::pending_migrations(p.as_ref()).len(),
            1
        );
    }

    // (b) 目标被替换为其他新值 → `Conflict`，两端均保留，进度保留。
    {
        let dir = TempDir::new("spooky-host-alias-dest-replaced");
        let p = FilePersistence::new(dir.path().join("support"), dir.path().join("cache"));
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let old_svc = format!("{}old-dr", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-dr", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("dr-v1", &old_svc, "git")
            .expect("seed");

        secrets.arm_fail_next_remove();
        assert_eq!(
            HostAliasRecordsEngine::rename("old-dr", "new-dr", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        secrets
            .set_password("dr-other", &new_svc, "git")
            .expect("replace dest");

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Conflict
        );
        assert_eq!(secrets.password(&old_svc, "git").as_deref(), Some("dr-v1"));
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("dr-other")
        );
        assert_eq!(
            HostAliasRecordsEngine::pending_migrations(p.as_ref()).len(),
            1
        );
    }

    // (c) 写目标成功后、进度落盘 `CopiedToDestination` 前锁阻塞中断 → 重开解锁后幂等收敛（不重写目标、只删源 1 次）。
    {
        let dir = TempDir::new("spooky-host-alias-copy-progress-interrupt");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let mig_lock = support.join(HostAliasRecordsEngine::MIGRATIONS_LOCK_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        let old_svc = format!("{}old-ci", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-ci", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("ci-secret", &old_svc, "git")
            .expect("seed");

        let lock_for_hook = mig_lock.clone();
        secrets.set_on_set_succeeded(move || {
            block_lock_with_dir(&lock_for_hook);
        });

        assert_eq!(
            HostAliasRecordsEngine::rename("old-ci", "new-ci", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );

        unblock_lock_dir(&mig_lock);
        secrets.reset_counts();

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
        assert_eq!(secrets.set_count(), 0);
        assert_eq!(secrets.remove_count(), 1);
        assert_eq!(secrets.password(&old_svc, "git"), None);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("ci-secret")
        );
        assert!(HostAliasRecordsEngine::pending_migrations(reopened.as_ref()).is_empty());
    }
}

/// 全面覆盖六类 `DICTIONARY_KEYS` 冻结快照校验：原值被修改、源键删除重建、目标在发起后被占用均整批拒绝；
/// 发起时已占用目标保持跳过且无关条目不变；写盘后进度锁中断再重试幂等收敛。
#[test]
fn host_alias_all_six_dictionaries_frozen_snapshot_validation_and_idempotent_retry() {
    // 辅助函数：向持久化存储写入全部六类字典的初始测试数据（含正常待迁键、同字典伴随键、目标已占用键与无关别名键）。
    let seed_all_six_dicts = |p: &FilePersistence, old_a: &str, new_a: &str| {
        p.set_nested_string_dictionary(
            HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY,
            HashMap::from([
                (
                    format!("{old_a}:/app"),
                    HashMap::from([("folder".to_owned(), "/Local/App".to_owned())]),
                ),
                (
                    format!("{old_a}:/occ"),
                    HashMap::from([("folder".to_owned(), "/Local/OldOcc".to_owned())]),
                ),
                (
                    format!("{new_a}:/occ"),
                    HashMap::from([("folder".to_owned(), "/Local/KeepNew".to_owned())]),
                ),
                (
                    "other:/app".to_owned(),
                    HashMap::from([("folder".to_owned(), "/Local/Other".to_owned())]),
                ),
            ]),
        );
        p.set_string_dictionary(
            HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
            HashMap::from([
                (format!("{old_a}:/app"), "/Legacy/App".to_owned()),
                (format!("{old_a}:/occ"), "/Legacy/OldOcc".to_owned()),
                (format!("{new_a}:/occ"), "/Legacy/KeepNew".to_owned()),
                ("other:/app".to_owned(), "/Legacy/Other".to_owned()),
            ]),
        );
        p.set_integer_dictionary(
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            HashMap::from([
                (format!("{old_a}:/app"), 1),
                (format!("{old_a}:/occ"), 2),
                (format!("{new_a}:/occ"), 9),
                ("other:/app".to_owned(), 3),
            ]),
        );
        p.set_nested_double_dictionary(
            RemoteFetchTimesEngine::KEY,
            HashMap::from([
                (
                    format!("{old_a}:/app"),
                    HashMap::from([("origin".to_owned(), 100.5)]),
                ),
                (
                    format!("{old_a}:/occ"),
                    HashMap::from([("origin".to_owned(), 200.5)]),
                ),
                (
                    format!("{new_a}:/occ"),
                    HashMap::from([("origin".to_owned(), 900.5)]),
                ),
                (
                    "other:/app".to_owned(),
                    HashMap::from([("origin".to_owned(), 300.5)]),
                ),
            ]),
        );
        p.set_string_dictionary(
            PullRequestServices::KEY,
            HashMap::from([
                (format!("{old_a}:/app"), "github".to_owned()),
                (format!("{old_a}:/occ"), "gitlab".to_owned()),
                (format!("{new_a}:/occ"), "keep-pr".to_owned()),
                ("other:/app".to_owned(), "other-pr".to_owned()),
            ]),
        );
        p.set_double_dictionary(
            BranchArchivingEngine::LAST_CHECK_KEY,
            HashMap::from([
                (format!("{old_a}:/app"), 1000.0),
                (format!("{old_a}:/occ"), 2000.0),
                (format!("{new_a}:/occ"), 9000.0),
                ("other:/app".to_owned(), 3000.0),
            ]),
        );
    };

    // (1) 正常覆盖全部 6 类字典：待迁键成功迁移、发起时已占用目标跳过不覆盖、无关条目完全不变、重开后幂等。
    {
        let dir = TempDir::new("spooky-host-alias-six-dicts-normal");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        seed_all_six_dicts(&p, "old6", "new6");
        assert_eq!(
            HostAliasRecordsEngine::rename("old6", "new6", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Persisted
        );

        let reopened = FilePersistence::new(support, cache);
        assert_eq!(
            reopened
                .nested_string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY)
                .unwrap()["new6:/app"]["folder"],
            "/Local/App"
        );
        assert_eq!(
            reopened
                .nested_string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY)
                .unwrap()["new6:/occ"]["folder"],
            "/Local/KeepNew"
        );
        assert_eq!(
            reopened
                .nested_string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY)
                .unwrap()["other:/app"]["folder"],
            "/Local/Other"
        );
        assert_eq!(
            reopened
                .string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY)
                .unwrap()
                .get("new6:/app")
                .map(String::as_str),
            Some("/Legacy/App")
        );
        assert_eq!(
            reopened
                .string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY)
                .unwrap()
                .get("new6:/occ")
                .map(String::as_str),
            Some("/Legacy/KeepNew")
        );
        assert_eq!(
            reopened
                .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
                .unwrap()
                .get("new6:/app"),
            Some(&1)
        );
        assert_eq!(
            reopened
                .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
                .unwrap()
                .get("new6:/occ"),
            Some(&9)
        );
        assert_eq!(
            reopened
                .nested_double_dictionary(RemoteFetchTimesEngine::KEY)
                .unwrap()["new6:/app"]["origin"],
            100.5
        );
        assert_eq!(
            reopened
                .string_dictionary(PullRequestServices::KEY)
                .unwrap()
                .get("new6:/app")
                .map(String::as_str),
            Some("github")
        );
        assert_eq!(
            reopened
                .double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY)
                .unwrap()
                .get("new6:/app"),
            Some(&1000.0)
        );
        assert_eq!(
            reopened
                .double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY)
                .unwrap()
                .get("other:/app"),
            Some(&3000.0)
        );
    }

    // (2) 对全部 6 类字典逐一验证三种漂移冲突：原值被修改、源键删除重建不同值、原本空闲目标键在发起后被占用。
    let drift_modes = ["modified", "deleted_recreated", "dest_occupied_after_start"];

    for dict_idx in 0..6 {
        for mode in drift_modes {
            let dir = TempDir::new("spooky-host-alias-six-dicts-drift");
            let support = dir.path().join("support");
            let cache = dir.path().join("cache");
            let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

            let p = FilePersistence::new(support.clone(), cache.clone());
            let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
            let secrets = CountingFaultSecretStore::new();

            bm.add(
                EngineRepositoryLocation::remote("old-dr", "/app"),
                None,
                None,
            )
            .expect("add bookmark");
            seed_all_six_dicts(&p, "old-dr", "new-dr");

            block_lock_with_dir(&lock_path);
            assert_eq!(
                HostAliasRecordsEngine::rename("old-dr", "new-dr", &bm, p.as_ref(), &secrets),
                HostAliasMigrationOutcome::QueuedPending
            );
            unblock_lock_dir(&lock_path);

            // 挂起期间由另一实例对第 `dict_idx` 类字典注入漂移。
            let peer = FilePersistence::new(support.clone(), cache.clone());

            match dict_idx {
                0 => peer.update_nested_string_dictionary(
                    HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY,
                    &mut |mut m| {
                        match mode {
                            "modified" => {
                                m.insert(
                                    "old-dr:/app".to_owned(),
                                    HashMap::from([("folder".to_owned(), "/Modified".to_owned())]),
                                );
                            }
                            "deleted_recreated" => {
                                m.remove("old-dr:/app");
                                m.insert(
                                    "old-dr:/app".to_owned(),
                                    HashMap::from([("folder".to_owned(), "/Rebuilt".to_owned())]),
                                );
                            }
                            _ => {
                                m.insert(
                                    "new-dr:/app".to_owned(),
                                    HashMap::from([("folder".to_owned(), "/Occupied".to_owned())]),
                                );
                            }
                        }
                        Some(m)
                    },
                ),

                1 => peer.update_string_dictionary(
                    HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
                    &mut |mut m| {
                        match mode {
                            "modified" => {
                                m.insert("old-dr:/app".to_owned(), "/Modified".to_owned());
                            }
                            "deleted_recreated" => {
                                m.remove("old-dr:/app");
                                m.insert("old-dr:/app".to_owned(), "/Rebuilt".to_owned());
                            }
                            _ => {
                                m.insert("new-dr:/app".to_owned(), "/Occupied".to_owned());
                            }
                        }
                        Some(m)
                    },
                ),

                2 => peer.update_integer_dictionary(
                    HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
                    &mut |mut m| {
                        match mode {
                            "modified" => {
                                m.insert("old-dr:/app".to_owned(), 77);
                            }
                            "deleted_recreated" => {
                                m.remove("old-dr:/app");
                                m.insert("old-dr:/app".to_owned(), 88);
                            }
                            _ => {
                                m.insert("new-dr:/app".to_owned(), 99);
                            }
                        }
                        Some(m)
                    },
                ),

                3 => peer.update_nested_double_dictionary(
                    RemoteFetchTimesEngine::KEY,
                    &mut |mut m| {
                        match mode {
                            "modified" => {
                                m.insert(
                                    "old-dr:/app".to_owned(),
                                    HashMap::from([("origin".to_owned(), 777.0)]),
                                );
                            }
                            "deleted_recreated" => {
                                m.remove("old-dr:/app");
                                m.insert(
                                    "old-dr:/app".to_owned(),
                                    HashMap::from([("origin".to_owned(), 888.0)]),
                                );
                            }
                            _ => {
                                m.insert(
                                    "new-dr:/app".to_owned(),
                                    HashMap::from([("origin".to_owned(), 999.0)]),
                                );
                            }
                        }
                        Some(m)
                    },
                ),

                4 => peer.update_string_dictionary(PullRequestServices::KEY, &mut |mut m| {
                    match mode {
                        "modified" => {
                            m.insert("old-dr:/app".to_owned(), "modified-svc".to_owned());
                        }
                        "deleted_recreated" => {
                            m.remove("old-dr:/app");
                            m.insert("old-dr:/app".to_owned(), "rebuilt-svc".to_owned());
                        }
                        _ => {
                            m.insert("new-dr:/app".to_owned(), "occupied-svc".to_owned());
                        }
                    }
                    Some(m)
                }),

                _ => peer.update_double_dictionary(
                    BranchArchivingEngine::LAST_CHECK_KEY,
                    &mut |mut m| {
                        match mode {
                            "modified" => {
                                m.insert("old-dr:/app".to_owned(), 7777.0);
                            }
                            "deleted_recreated" => {
                                m.remove("old-dr:/app");
                                m.insert("old-dr:/app".to_owned(), 8888.0);
                            }
                            _ => {
                                m.insert("new-dr:/app".to_owned(), 9999.0);
                            }
                        }
                        Some(m)
                    },
                ),
            }

            let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
            assert_eq!(pending.len(), 1);
            assert_eq!(
                HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
                HostAliasMigrationOutcome::Conflict,
                "dict index {dict_idx} drift mode {mode} must be rejected with Conflict"
            );
            assert!(HostAliasRecordsEngine::pending_migrations(p.as_ref())[0].has_conflict);
        }
    }
}

/// 当 `migrate_immediately = false` 且有效托管账号仅存在于 `legacy_fallback`（尚未落盘至 `hosting-accounts.json`）时，
/// 锁阻塞期间经 `PullRequestAssociations::set_based_on` 入队的远端 X 关联，在解锁冲刷时必须按同一活跃账号来源校验成功，
/// 且与后续在线写入的远端 Y 关联一并持久保留。
#[test]
fn legacy_fallback_account_allows_queued_association_flush_without_false_conflict() {
    let dir = TempDir::new("spooky-legacy-account-assoc-flush");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

    let legacy = Arc::new(InMemoryPersistence::new(support.clone(), cache.clone()));
    let secrets = Arc::new(InMemorySecretStore::new());
    let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

    // 将有效托管账号仅写入 `legacy_fallback`，新分桶文件 `hosting-accounts.json` 尚未创建。
    let legacy_accounts = HostingAccountsEngine::new(
        Arc::clone(&legacy) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::clone(&runtime_http),
        None,
        None,
    );

    let account = legacy_accounts
        .save_token(
            &HostingUser {
                username: "legacy-alice".to_owned(),
                name: Some("Legacy Alice".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_legacy_fallback_flush_token",
        )
        .expect("seed legacy account");

    assert!(
        !support.join("hosting-accounts.json").exists(),
        "hosting-accounts.json must not exist on disk before migration"
    );

    let p = FilePersistence::with_legacy_fallback(
        support.clone(),
        cache.clone(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );

    let remote_x = "git@corp:team/legacy-x.git";
    let remote_y = "git@corp:team/legacy-y.git";
    let assoc_x = PullRequestAssociation::new(&account.id, Some("team/legacy-x".to_owned()));
    let assoc_y = PullRequestAssociation::new(&account.id, Some("team/legacy-y".to_owned()));

    // 阻塞目录锁并排队写入远端 X 的关联。
    block_lock_with_dir(&lock_path);
    assert_eq!(
        PullRequestAssociations::set_based_on(None, Some(assoc_x.clone()), remote_x, p.as_ref()),
        Ok(PersistenceDisposition::QueuedPending)
    );
    unblock_lock_dir(&lock_path);

    // 解锁后冲刷队列，再直接写入远端 Y 的关联。
    let flush_outcome = p.flush_pending_writes_outcome();

    assert_eq!(
        flush_outcome,
        PersistenceFlushOutcome::Succeeded,
        "flush must recognize active accounts in legacy_fallback instead of falsely conflicting"
    );
    assert_eq!(
        PullRequestAssociations::set_based_on(None, Some(assoc_y.clone()), remote_y, p.as_ref()),
        Ok(PersistenceDisposition::Persisted)
    );

    // 重开持久化实例，确认 X 与 Y 两条关联均已落盘保留。
    let reopened = FilePersistence::with_legacy_fallback(
        support,
        cache,
        Some(legacy as Arc<dyn PersistencePort>),
        false,
    );
    let persisted = PullRequestAssociations::load(reopened.as_ref());

    assert_eq!(
        persisted.get(remote_x),
        Some(&assoc_x),
        "queued association for remote X must persist after flush"
    );
    assert_eq!(
        persisted.get(remote_y),
        Some(&assoc_y),
        "online association for remote Y must persist"
    );
}

/// 当有效账号仅存在于允许回退的旧源时，通过同分桶其他普通写入触发顺带重放、
/// 经 `migrate()` 迁移合并，以及在重开实例后验证 `PullRequestTarget::resolve` 与 `AccountGitCredentialsEngine::scopes()`
/// 均与显式冲刷和在线写入保持一致。
#[test]
fn legacy_fallback_account_supports_piggyback_replay_migration_and_reopened_resolution() {
    let dir = TempDir::new("spooky-legacy-account-piggyback-migrate");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

    let legacy = Arc::new(InMemoryPersistence::new(support.clone(), cache.clone()));
    let secrets = Arc::new(InMemorySecretStore::new());
    let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

    let legacy_accounts = HostingAccountsEngine::new(
        Arc::clone(&legacy) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::clone(&runtime_http),
        None,
        None,
    );

    let account = legacy_accounts
        .save_token(
            &HostingUser {
                username: "legacy-bob".to_owned(),
                name: Some("Legacy Bob".to_owned()),
                avatar_url: None,
            },
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_legacy_piggyback_token",
        )
        .expect("seed legacy account");

    let remote_x = "https://git.corp.example/team/piggyback-x.git";
    let remote_y = "https://git.corp.example/team/online-y.git";
    let remote_z = "https://git.corp.example/team/migrate-z.git";
    let assoc_x = PullRequestAssociation::new(&account.id, Some("team/piggyback-x".to_owned()));
    let assoc_y = PullRequestAssociation::new(&account.id, Some("team/online-y".to_owned()));
    let assoc_z = PullRequestAssociation::new(&account.id, Some("team/migrate-z".to_owned()));

    let p = FilePersistence::with_legacy_fallback(
        support.clone(),
        cache.clone(),
        Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
        false,
    );

    // 1. 阻塞锁入队远端 X 后，解锁并写入同分桶另一键 `hostingPendingCredentialRemovals` 触发顺带重放。
    block_lock_with_dir(&lock_path);
    assert_eq!(
        PullRequestAssociations::set_based_on(None, Some(assoc_x.clone()), remote_x, p.as_ref()),
        Ok(PersistenceDisposition::QueuedPending)
    );
    unblock_lock_dir(&lock_path);

    p.set_data("hostingPendingCredentialRemovals", b"[]".to_vec());
    assert!(
        !p.has_pending_writes(),
        "piggyback write in HostingAccounts bucket must flush valid legacy-account association X"
    );

    // 2. 直接在线写入远端 Y，随后阻塞锁入队远端 Z 并执行全量迁移合并。
    assert_eq!(
        PullRequestAssociations::set_based_on(None, Some(assoc_y.clone()), remote_y, p.as_ref()),
        Ok(PersistenceDisposition::Persisted)
    );

    block_lock_with_dir(&lock_path);
    assert_eq!(
        PullRequestAssociations::set_based_on(None, Some(assoc_z.clone()), remote_z, p.as_ref()),
        Ok(PersistenceDisposition::QueuedPending)
    );
    unblock_lock_dir(&lock_path);

    assert!(
        p.migrate(),
        "migrate() must merge queued association Z against legacy account without false conflict"
    );
    assert!(!p.has_pending_writes());

    // 3. 重开全新实例，核对 X、Y、Z 关联、目标解析与 HTTPS 凭据作用域完全一致。
    let reopened = FilePersistence::new(support, cache);
    let reopened_accounts = Arc::new(HostingAccountsEngine::new(
        Arc::clone(&reopened) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        runtime_http,
        None,
        None,
    ));
    let reopened_creds = AccountGitCredentialsEngine::new(
        Arc::clone(&reopened_accounts),
        Arc::clone(&reopened) as Arc<dyn PersistencePort>,
        None,
    );

    let persisted = PullRequestAssociations::load(reopened.as_ref());
    let loaded_accounts = reopened_accounts.items();

    assert_eq!(persisted.get(remote_x), Some(&assoc_x));
    assert_eq!(persisted.get(remote_y), Some(&assoc_y));
    assert_eq!(persisted.get(remote_z), Some(&assoc_z));

    for (remote, expected_project) in [
        (remote_x, "team/piggyback-x"),
        (remote_y, "team/online-y"),
        (remote_z, "team/migrate-z"),
    ] {
        assert_eq!(
            PullRequestTarget::resolve(remote, &loaded_accounts, &persisted),
            PullRequestTarget::Resolved {
                account: account.clone(),
                project: expected_project.to_owned(),
            }
        );
    }

    let scopes = reopened_creds.scopes();
    assert!(scopes.contains(&remote_x.to_owned()));
    assert!(scopes.contains(&remote_y.to_owned()));
    assert!(scopes.contains(&remote_z.to_owned()));
}

/// 验证锁内二次核验门禁：
/// 1. 锁外预读后进锁前，另一实例删除账号并写入 `.migration-pending.json` 屏蔽 `hostingAccounts` 时，冲刷与直接写入均拒绝；
/// 2. 锁外预读后进锁前，另一实例完成迁移并删除新分桶账号时，冲刷与直接写入均按新桶判定拒绝；
/// 3. `hosting-accounts.json` 损坏时，直接写入与冲刷均拒绝，严禁回退旧源绕过损坏；
/// 4. `Clear` 落盘失败挂起待决策期间禁止借旧源回退写入，取消 `Clear` 后操作前合法关联完整恢复。
#[test]
fn legacy_fallback_account_security_gates_prevent_resurrection_corruption_and_clear_bypass() {
    // 场景 A：锁外预读后进锁前，另一实例删除账号并落盘 `.migration-pending.json` 屏蔽 `hostingAccounts`。
    {
        let dir = TempDir::new("spooky-legacy-gate-suppressed");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(support.clone(), cache.clone()));
        let secrets = Arc::new(InMemorySecretStore::new());
        let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

        let legacy_accounts = HostingAccountsEngine::new(
            Arc::clone(&legacy) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );
        let account = legacy_accounts
            .save_token(
                &HostingUser {
                    username: "suppressed-alice".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_suppressed_token",
            )
            .expect("seed legacy account");

        let p_a = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        let p_b = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        let remote_x = "git@corp:team/suppressed-x.git";
        let remote_y = "git@corp:team/suppressed-y.git";
        let assoc_x =
            PullRequestAssociation::new(&account.id, Some("team/suppressed-x".to_owned()));
        let assoc_y =
            PullRequestAssociation::new(&account.id, Some("team/suppressed-y".to_owned()));

        block_lock_with_dir(&lock_path);
        assert_eq!(
            PullRequestAssociations::set_based_on(None, Some(assoc_x), remote_x, p_a.as_ref()),
            Ok(PersistenceDisposition::QueuedPending)
        );
        unblock_lock_dir(&lock_path);

        // 在锁外预读返回后、获取目录锁前，实例 B 删除 `hostingAccounts` 并落盘 `.migration-pending.json` 屏蔽。
        let fired = Arc::new(AtomicBool::new(false));
        let fired_clone = Arc::clone(&fired);
        let p_b_for_hook = Arc::clone(&p_b);

        p_a.set_after_legacy_account_preload_hook(Some(Arc::new(move || {
            if !fired_clone.swap(true, Ordering::SeqCst) {
                p_b_for_hook.remove_object(HostingAccountsEngine::KEY);
            }
        })));

        assert_eq!(
            p_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Conflicted,
            "flush must reject queued association when peer suppressed hostingAccounts after preload"
        );
        p_a.set_after_legacy_account_preload_hook(None);

        assert!(p_a.has_pending_association_conflict_for_remote(remote_x));
        assert_eq!(
            PullRequestAssociations::set_based_on(None, Some(assoc_y), remote_y, p_a.as_ref()),
            Err(PullRequestAssociationError::InvalidAccount),
            "direct write must also reject once hostingAccounts is suppressed on disk"
        );
    }

    // 场景 B：锁外预读时尚未迁移，进锁前另一实例完成迁移并删除新分桶账号。
    {
        let dir = TempDir::new("spooky-legacy-gate-migrated");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(support.clone(), cache.clone()));
        let secrets = Arc::new(InMemorySecretStore::new());
        let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

        let legacy_accounts = HostingAccountsEngine::new(
            Arc::clone(&legacy) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );
        let account = legacy_accounts
            .save_token(
                &HostingUser {
                    username: "migrated-alice".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_migrated_token",
            )
            .expect("seed legacy account");

        let p_a = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        let p_b = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        let accounts_b = HostingAccountsEngine::new(
            Arc::clone(&p_b) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );

        let remote_x = "git@corp:team/migrated-x.git";
        let remote_y = "git@corp:team/migrated-y.git";
        let assoc_x = PullRequestAssociation::new(&account.id, Some("team/migrated-x".to_owned()));
        let assoc_y = PullRequestAssociation::new(&account.id, Some("team/migrated-y".to_owned()));

        block_lock_with_dir(&lock_path);
        assert_eq!(
            PullRequestAssociations::set_based_on(None, Some(assoc_x), remote_x, p_a.as_ref()),
            Ok(PersistenceDisposition::QueuedPending)
        );
        unblock_lock_dir(&lock_path);

        // 锁外预读返回后、进锁前，实例 B 完成全量迁移并从新分桶移除账号。
        let fired = Arc::new(AtomicBool::new(false));
        let fired_clone = Arc::clone(&fired);
        let p_b_for_hook = Arc::clone(&p_b);
        let account_id = account.id.clone();

        p_a.set_after_legacy_account_preload_hook(Some(Arc::new(move || {
            if !fired_clone.swap(true, Ordering::SeqCst) {
                assert!(p_b_for_hook.migrate());
                assert!(
                    accounts_b
                        .remove(&account_id)
                        .expect("remove migrated account")
                );
            }
        })));

        assert_eq!(
            p_a.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Conflicted,
            "flush must reject when peer finished migration and deleted account before lock acquisition"
        );
        p_a.set_after_legacy_account_preload_hook(None);

        assert!(p_a.has_pending_association_conflict_for_remote(remote_x));
        assert_eq!(
            PullRequestAssociations::set_based_on(None, Some(assoc_y), remote_y, p_a.as_ref()),
            Err(PullRequestAssociationError::InvalidAccount)
        );
    }

    // 场景 C：`hosting-accounts.json` 损坏时，绝不得回退旧源绕过损坏门禁。
    {
        let dir = TempDir::new("spooky-legacy-gate-corrupted");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(support.clone(), cache.clone()));
        let secrets = Arc::new(InMemorySecretStore::new());
        let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

        let legacy_accounts = HostingAccountsEngine::new(
            Arc::clone(&legacy) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );
        let account = legacy_accounts
            .save_token(
                &HostingUser {
                    username: "corrupted-alice".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_corrupted_token",
            )
            .expect("seed legacy account");

        let p = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        let remote_x = "git@corp:team/corrupted-x.git";
        let remote_y = "git@corp:team/corrupted-y.git";
        let assoc_x = PullRequestAssociation::new(&account.id, Some("team/corrupted-x".to_owned()));
        let assoc_y = PullRequestAssociation::new(&account.id, Some("team/corrupted-y".to_owned()));

        block_lock_with_dir(&lock_path);
        assert_eq!(
            PullRequestAssociations::set_based_on(None, Some(assoc_x), remote_x, p.as_ref()),
            Ok(PersistenceDisposition::QueuedPending)
        );
        unblock_lock_dir(&lock_path);

        // 将磁盘 `hosting-accounts.json` 破坏为非法 JSON。
        fs::create_dir_all(&support).expect("create support dir");
        let bucket_path = support.join(StorageBucket::HostingAccounts.file_name());
        let corrupted_bytes = b"{not valid json".to_vec();
        fs::write(&bucket_path, &corrupted_bytes).expect("write corrupted hosting bucket");

        assert_eq!(
            p.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::TransientFailure,
            "flush must refuse to overwrite corrupted hosting-accounts.json"
        );
        assert_eq!(
            PullRequestAssociations::set_based_on(None, Some(assoc_y), remote_y, p.as_ref()),
            Err(PullRequestAssociationError::CorruptedData),
            "direct write must return CorruptedData instead of falling back to legacy account"
        );
        assert_eq!(
            fs::read(&bucket_path).expect("read corrupted file"),
            corrupted_bytes,
            "corrupted hosting-accounts.json must remain untouched on disk"
        );
    }

    // 场景 D：`Clear` 落盘失败挂起等待用户决定期间，绝不得借旧源绕过挂起清空门禁；取消 `Clear` 后原合法关联恢复并成功落盘。
    {
        let dir = TempDir::new("spooky-legacy-gate-pending-clear");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(STORAGE_LOCK_FILE_NAME);

        let legacy = Arc::new(InMemoryPersistence::new(support.clone(), cache.clone()));
        let secrets = Arc::new(InMemorySecretStore::new());
        let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

        let legacy_accounts = HostingAccountsEngine::new(
            Arc::clone(&legacy) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );
        let account = legacy_accounts
            .save_token(
                &HostingUser {
                    username: "clear-alice".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_clear_token",
            )
            .expect("seed legacy account");

        let p = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        let remote_pre = "git@corp:team/pre-clear.git";
        let remote_during = "git@corp:team/during-clear.git";
        let assoc_pre = PullRequestAssociation::new(&account.id, Some("team/pre-clear".to_owned()));
        let assoc_during =
            PullRequestAssociation::new(&account.id, Some("team/during-clear".to_owned()));

        // 先在阻塞锁期间排队 `Clear` 前的合法旧源关联，再发起 `clear_all_outcome` 进入挂起等待决策态。
        block_lock_with_dir(&lock_path);
        assert_eq!(
            PullRequestAssociations::set_based_on(
                None,
                Some(assoc_pre.clone()),
                remote_pre,
                p.as_ref()
            ),
            Ok(PersistenceDisposition::QueuedPending)
        );
        assert_eq!(
            p.clear_all_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        assert!(p.has_pending_clear_decision());
        unblock_lock_dir(&lock_path);

        // 挂起等待决策期间，严禁借 `legacy` 旧源绕过挂起清空门禁保存关联。
        assert_eq!(
            PullRequestAssociations::set_based_on(
                None,
                Some(assoc_during),
                remote_during,
                p.as_ref()
            ),
            Err(PullRequestAssociationError::InvalidAccount),
            "association write during pending clear must not fall back to pre-clear legacy account"
        );

        // 取消 `Clear` 后，操作前排队的合法关联 `remote_pre` 必须无冲突恢复并可正常冲刷落盘。
        p.cancel_pending_clears();
        assert!(!p.has_pending_association_conflict_for_remote(remote_pre));
        assert_eq!(
            p.flush_pending_writes_outcome(),
            PersistenceFlushOutcome::Succeeded
        );

        let reopened = FilePersistence::with_legacy_fallback(
            support,
            cache,
            Some(legacy as Arc<dyn PersistencePort>),
            false,
        );
        let persisted = PullRequestAssociations::load(reopened.as_ref());
        assert_eq!(persisted.get(remote_pre), Some(&assoc_pre));
        assert_eq!(persisted.get(remote_during), None);
    }
}

/// 覆盖 `RemovingSource` 死锁消除的三条路径：
/// (a) 停在 `RemovingSource` 后重启直接 `cancel()`（含源已删与源未删两子况）一次收敛为 `Cancelled`；
/// (b) 停在 `RemovingSource` 后外部改源触发 `retry()` 返回 `Conflict` 且回退为 `CopiedToDestination`，再 `cancel()` 清理目标副本；
/// (c) 并发 `cancel()` 期间删源回写进度失败留下 `Cancelling + RemovingSource`，解锁后再次 `cancel()` 收敛为 `Cancelled`。
#[test]
fn host_alias_removing_source_cancel_after_crash_conflict_and_concurrent_write_failure() {
    // (a) 停在 `RemovingSource` 后重启直接 `cancel()`：源已删时保留唯一目标，源仍在时安全删掉目标副本。
    for source_still_present in [false, true] {
        let dir = TempDir::new("spooky-host-alias-removing-source-restart-cancel");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let mig_lock = support.join(HostAliasRecordsEngine::MIGRATIONS_LOCK_FILE_NAME);
        let mig_file = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-rs", "/srv/app"),
            None,
            None,
        )
        .expect("add bookmark");

        let old_svc = format!("{}old-rs", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-rs", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("rs-secret", &old_svc, "git")
            .expect("seed secret");

        let lock_for_hook = mig_lock.clone();
        secrets.set_on_remove_succeeded(move || {
            block_lock_with_dir(&lock_for_hook);
        });

        assert_eq!(
            HostAliasRecordsEngine::rename("old-rs", "new-rs", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );
        unblock_lock_dir(&mig_lock);

        let raw_anchor = fs::read_to_string(&mig_file).expect("read anchor");
        assert!(raw_anchor.contains("removingSource"));

        if source_still_present {
            // 模拟进程在落盘 `RemovingSource` 后、实际删源生效前崩溃重启。
            secrets
                .set_password("rs-secret", &old_svc, "git")
                .expect("restore source secret");
        }

        let reopened = FilePersistence::new(support.clone(), cache.clone());
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        let pending = HostAliasRecordsEngine::pending_migrations(reopened.as_ref());
        assert_eq!(pending.len(), 1);

        assert_eq!(
            HostAliasRecordsEngine::cancel(
                &pending[0].id,
                &reopened_bm,
                reopened.as_ref(),
                &secrets
            ),
            HostAliasCancelOutcome::Cancelled
        );
        assert!(!mig_file.exists());

        if source_still_present {
            assert_eq!(
                secrets.password(&old_svc, "git").as_deref(),
                Some("rs-secret")
            );
            assert_eq!(secrets.password(&new_svc, "git"), None);
        } else {
            assert_eq!(secrets.password(&old_svc, "git"), None);
            assert_eq!(
                secrets.password(&new_svc, "git").as_deref(),
                Some("rs-secret")
            );
        }
    }

    // (b) 停在 `RemovingSource` 后外部将源改写为 `v2`，`retry()` 命中冲突并将 `RemovingSource` 回退为 `CopiedToDestination`，再 `cancel()` 清理目标副本。
    {
        let dir = TempDir::new("spooky-host-alias-removing-source-conflict-then-cancel");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let mig_lock = support.join(HostAliasRecordsEngine::MIGRATIONS_LOCK_FILE_NAME);
        let mig_file = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

        let p = FilePersistence::new(support.clone(), cache.clone());
        let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
        let secrets = CountingFaultSecretStore::new();

        bm.add(
            EngineRepositoryLocation::remote("old-rc", "/srv/app"),
            None,
            None,
        )
        .expect("add bookmark");

        let old_svc = format!("{}old-rc", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-rc", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("rc-v1", &old_svc, "git")
            .expect("seed v1");

        let lock_for_hook = mig_lock.clone();
        secrets.set_on_remove_succeeded(move || {
            block_lock_with_dir(&lock_for_hook);
        });

        assert_eq!(
            HostAliasRecordsEngine::rename("old-rc", "new-rc", &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::PartiallyCompleted
        );
        unblock_lock_dir(&mig_lock);

        // 源别名被外部写入全新凭据 `rc-v2`。
        secrets
            .set_password("rc-v2", &old_svc, "git")
            .expect("rotate source to v2");

        let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
        assert_eq!(pending.len(), 1);

        assert_eq!(
            HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasMigrationOutcome::Conflict
        );

        let anchor_after_conflict = fs::read_to_string(&mig_file).expect("read anchor");
        assert!(
            anchor_after_conflict.contains("copiedToDestination")
                && !anchor_after_conflict.contains("removingSource"),
            "conflict during verify_and_remove_source_credential must revert removingSource to copiedToDestination"
        );

        assert_eq!(
            HostAliasRecordsEngine::cancel(&pending[0].id, &bm, p.as_ref(), &secrets),
            HostAliasCancelOutcome::Cancelled
        );
        assert_eq!(secrets.password(&old_svc, "git").as_deref(), Some("rc-v2"));
        assert_eq!(secrets.password(&new_svc, "git"), None);
        assert!(!mig_file.exists());
    }

    // (c) 并发 `cancel()` 期间删源回写进度失败（磁盘停留在 `Cancelling + RemovingSource`），解锁后再次 `cancel()` 成功收敛。
    {
        let dir = TempDir::new("spooky-host-alias-removing-source-concurrent-cancel-write-fail");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let mig_lock = support.join(HostAliasRecordsEngine::MIGRATIONS_LOCK_FILE_NAME);
        let mig_file = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

        let p_a = FilePersistence::new(support.clone(), cache.clone());
        let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
        let p_b = FilePersistence::new(support.clone(), cache.clone());
        let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        let secrets = Arc::new(CountingFaultSecretStore::new());

        bm_a.add(
            EngineRepositoryLocation::remote("old-cc", "/srv/app"),
            None,
            None,
        )
        .expect("add bookmark");

        let old_svc = format!("{}old-cc", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        let new_svc = format!("{}new-cc", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
        secrets
            .set_password("cc-secret", &old_svc, "git")
            .expect("seed secret");

        let p_b_hook = Arc::clone(&p_b);
        let secrets_hook = Arc::clone(&secrets);
        let mig_lock_hook = mig_lock.clone();
        let cancel_slot = Arc::new(Mutex::new(None));
        let cancel_slot_hook = Arc::clone(&cancel_slot);

        secrets.set_on_remove_succeeded(move || {
            let pending = HostAliasRecordsEngine::pending_migrations(p_b_hook.as_ref());
            assert_eq!(pending.len(), 1);
            let outcome = HostAliasRecordsEngine::cancel(
                &pending[0].id,
                &bm_b,
                p_b_hook.as_ref(),
                secrets_hook.as_ref(),
            );
            *cancel_slot_hook.lock().expect("cancel slot") = Some(outcome);

            // B 刚把锚点切为 `Cancelling` 后阻塞进度锁，使 A 删源后的进度写回失败，磁盘留在 `Cancelling + RemovingSource`。
            block_lock_with_dir(&mig_lock_hook);
        });

        assert_eq!(
            HostAliasRecordsEngine::rename(
                "old-cc",
                "new-cc",
                &bm_a,
                p_a.as_ref(),
                secrets.as_ref()
            ),
            HostAliasMigrationOutcome::PartiallyCompleted
        );
        assert_eq!(
            *cancel_slot.lock().expect("cancel slot"),
            Some(HostAliasCancelOutcome::CleanupIncomplete)
        );
        unblock_lock_dir(&mig_lock);

        let raw_anchor = fs::read_to_string(&mig_file).expect("read anchor");
        assert!(raw_anchor.contains("cancelling") && raw_anchor.contains("removingSource"));

        let pending = HostAliasRecordsEngine::pending_migrations(p_b.as_ref());
        assert_eq!(pending.len(), 1);
        assert!(pending[0].is_cancelling);

        let bm_b2 = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
        assert_eq!(
            HostAliasRecordsEngine::cancel(&pending[0].id, &bm_b2, p_b.as_ref(), secrets.as_ref()),
            HostAliasCancelOutcome::Cancelled
        );
        assert_eq!(secrets.password(&old_svc, "git"), None);
        assert_eq!(
            secrets.password(&new_svc, "git").as_deref(),
            Some("cc-secret")
        );
        assert!(!mig_file.exists());
    }
}

/// 并发抢占写入同值凭据使 `set_password_if_absent` 返回 `Ok(false)` 时，
/// 必须回退 `CopyStarted` 并清空 `copied_digest`，后续 `retry()` 报 `Conflict` 且 `cancel()` 绝不误删对方写入的目标凭据。
#[test]
fn host_alias_same_value_destination_race_reverts_copy_started_and_cancel_preserves_destination() {
    let dir = TempDir::new("spooky-host-alias-same-value-race");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let mig_file = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

    let p = FilePersistence::new(support, cache);
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = Arc::new(CountingFaultSecretStore::new());

    bm.add(
        EngineRepositoryLocation::remote("old-race", "/srv/app"),
        None,
        None,
    )
    .expect("add bookmark");

    let old_svc = format!("{}old-race", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    let new_svc = format!("{}new-race", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    secrets
        .set_password("shared-secret", &old_svc, "git")
        .expect("seed source");

    // 在 `set_password_if_absent` 执行前抢先向目标写入同值凭据，模拟另一进程独立写入导致 `Ok(false)`。
    let secrets_hook = Arc::clone(&secrets);
    let new_svc_hook = new_svc.clone();
    secrets.set_on_before_set_if_absent(move || {
        secrets_hook
            .inner
            .set_password("shared-secret", &new_svc_hook, "git")
            .expect("concurrent destination insert");
    });

    assert_eq!(
        HostAliasRecordsEngine::rename("old-race", "new-race", &bm, p.as_ref(), secrets.as_ref()),
        HostAliasMigrationOutcome::Conflict
    );

    let raw_anchor = fs::read_to_string(&mig_file).expect("read anchor");
    assert!(
        raw_anchor.contains("\"pending\"") && !raw_anchor.contains("copiedDigest"),
        "set_password_if_absent returning false must revert CopyStarted to Pending and clear copiedDigest"
    );

    let pending = HostAliasRecordsEngine::pending_migrations(p.as_ref());
    assert_eq!(pending.len(), 1);
    assert!(pending[0].has_conflict);

    // 再次重试必须继续报冲突，绝不能误当成已复制而删源。
    assert_eq!(
        HostAliasRecordsEngine::retry(&pending[0].id, &bm, p.as_ref(), secrets.as_ref()),
        HostAliasMigrationOutcome::Conflict
    );
    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("shared-secret")
    );
    assert_eq!(
        secrets.password(&new_svc, "git").as_deref(),
        Some("shared-secret")
    );

    // 取消迁移必须移除锚点并完整保留对方独立写入的目标凭据与源凭据。
    assert_eq!(
        HostAliasRecordsEngine::cancel(&pending[0].id, &bm, p.as_ref(), secrets.as_ref()),
        HostAliasCancelOutcome::Cancelled
    );
    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("shared-secret")
    );
    assert_eq!(
        secrets.password(&new_svc, "git").as_deref(),
        Some("shared-secret")
    );
    assert!(!mig_file.exists());
}

/// 并发取消打断 `CopyStarted -> CopiedToDestination` 且期间用户将源轮换为 `v2` 时，
/// `rollback_orphan_destination_copy` 仍应安全清理刚插入的 `v1` 孤儿目标副本，保留轮换后的源 `v2`。
#[test]
fn host_alias_concurrent_cancel_and_source_rotation_cleans_up_orphan_v1_destination() {
    let dir = TempDir::new("spooky-host-alias-orphan-v1-source-rotated");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let mig_file = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

    let p_a = FilePersistence::new(support.clone(), cache.clone());
    let bm_a = BookmarkEngine::new(Arc::clone(&p_a) as Arc<dyn PersistencePort>, None);
    let p_b = FilePersistence::new(support, cache);
    let bm_b = BookmarkEngine::new(Arc::clone(&p_b) as Arc<dyn PersistencePort>, None);
    let secrets = Arc::new(CountingFaultSecretStore::new());

    bm_a.add(
        EngineRepositoryLocation::remote("old-rot", "/srv/app"),
        None,
        None,
    )
    .expect("add bookmark");

    let old_svc = format!("{}old-rot", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    let new_svc = format!("{}new-rot", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX);
    secrets
        .set_password("secret-v1", &old_svc, "git")
        .expect("seed v1");

    let p_b_hook = Arc::clone(&p_b);
    let secrets_hook = Arc::clone(&secrets);
    let old_svc_hook = old_svc.clone();
    let new_svc_hook = new_svc.clone();

    // 在 A 刚刚把 `secret-v1` 写入目标后：先模拟 B 取消记录（此时目标尚未对 B 可见或被跳过），
    // 同时用户把源轮换为 `secret-v2` 并恢复目标 `secret-v1`（等效于 B 取消先于 A 落盘目标，随后源轮换为 `v2`）。
    secrets.set_on_set_succeeded(move || {
        let pending = HostAliasRecordsEngine::pending_migrations(p_b_hook.as_ref());
        assert_eq!(pending.len(), 1);
        assert_eq!(
            HostAliasRecordsEngine::cancel(
                &pending[0].id,
                &bm_b,
                p_b_hook.as_ref(),
                secrets_hook.as_ref()
            ),
            HostAliasCancelOutcome::Cancelled
        );

        // 模拟取消发生在 A 写入目标前一瞬间的最终状态：源已轮换为 `v2`，而 A 刚插入的 `v1` 留在目标。
        secrets_hook
            .inner
            .set_password("secret-v2", &old_svc_hook, "git")
            .expect("rotate source to v2");
        secrets_hook
            .inner
            .set_password("secret-v1", &new_svc_hook, "git")
            .expect("simulate A inserted orphan v1 after cancel");
    });

    assert_eq!(
        HostAliasRecordsEngine::rename("old-rot", "new-rot", &bm_a, p_a.as_ref(), secrets.as_ref()),
        HostAliasMigrationOutcome::Conflict
    );

    assert_eq!(
        secrets.password(&old_svc, "git").as_deref(),
        Some("secret-v2"),
        "rotated source secret must be preserved"
    );
    assert_eq!(
        secrets.password(&new_svc, "git"),
        None,
        "orphan v1 copy inserted by A must be cleaned up even after source rotated to v2"
    );
    assert!(!mig_file.exists());
}

/// 仅侧边栏迁移在领取计划写入 `sidebar_started = true` 后，若 `complete_sidebar_migration` 因锁阻塞失败，
/// 重开后待恢复摘要必须准确报告 `partially_completed == true`，解锁后可正常收尾。
#[test]
fn host_alias_sidebar_only_migration_reports_partially_completed_after_plan_claimed() {
    let dir = TempDir::new("spooky-host-alias-sidebar-only-partial");
    let support = dir.path().join("support");
    let cache = dir.path().join("cache");
    let mig_lock = support.join(HostAliasRecordsEngine::MIGRATIONS_LOCK_FILE_NAME);
    let mig_file = support.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

    let p = FilePersistence::new(support.clone(), cache.clone());
    let bm = BookmarkEngine::new(Arc::clone(&p) as Arc<dyn PersistencePort>, None);
    let secrets = CountingFaultSecretStore::new();

    let result = HostAliasRecordsEngine::rename_with_sidebar_keys(
        "old-sb",
        "new-sb",
        &["old-sb:/srv/ui".to_owned()],
        &bm,
        p.as_ref(),
        &secrets,
    );
    assert_eq!(result.outcome, HostAliasMigrationOutcome::Persisted);
    let migration_id = result.migration_id.expect("migration id");

    // 推进流程进入侧边栏收尾前已原子落盘 `sidebar_started = true`，摘要立即准确报告 `partially_completed` 与 `sidebar_pending`。
    let before_claim = HostAliasRecordsEngine::pending_migrations(p.as_ref());
    assert_eq!(before_claim.len(), 1);
    assert!(before_claim[0].partially_completed);
    assert!(before_claim[0].sidebar_pending);

    // 进度锁阻塞时，`pending_sidebar_migration` 必须透传 `TransientFailure { partially_completed: true }`，绝不折叠为 `NotNeeded`。
    block_lock_with_dir(&mig_lock);
    assert_eq!(
        HostAliasRecordsEngine::pending_sidebar_migration(&migration_id, true, p.as_ref()),
        SidebarMigrationClaim::TransientFailure {
            partially_completed: true,
        }
    );
    unblock_lock_dir(&mig_lock);

    // 解锁后宿主领取计划成功；随后完成锚点删除被进度锁阻塞。
    let claim = HostAliasRecordsEngine::pending_sidebar_migration(&migration_id, true, p.as_ref());

    let SidebarMigrationClaim::Ready(plan) = claim else {
        panic!("sidebar plan should be ready, got {claim:?}");
    };
    assert_eq!(plan.source_keys, vec!["old-sb:/srv/ui".to_owned()]);

    block_lock_with_dir(&mig_lock);
    assert_eq!(
        HostAliasRecordsEngine::complete_sidebar_migration(&migration_id, p.as_ref()),
        HostAliasMigrationOutcome::PartiallyCompleted
    );
    unblock_lock_dir(&mig_lock);

    // 重开后摘要必须准确报告 `partially_completed == true`。
    let reopened = FilePersistence::new(support, cache);
    let after_reopen = HostAliasRecordsEngine::pending_migrations(reopened.as_ref());
    assert_eq!(after_reopen.len(), 1);
    assert!(
        after_reopen[0].partially_completed,
        "sidebar-only migration interrupted after claiming plan must report partially_completed"
    );

    assert_eq!(
        HostAliasRecordsEngine::complete_sidebar_migration(&migration_id, reopened.as_ref()),
        HostAliasMigrationOutcome::Persisted
    );
    assert!(!mig_file.exists());

    // 锚点移除后，若调用方仍预期存在待完成侧边栏步骤（如并发取消后移除锚点），必须返回 `Conflict` 而非 `NotNeeded`。
    assert_eq!(
        HostAliasRecordsEngine::pending_sidebar_migration(&migration_id, true, reopened.as_ref()),
        SidebarMigrationClaim::Conflict
    );
    assert_eq!(
        HostAliasRecordsEngine::pending_sidebar_migration(&migration_id, false, reopened.as_ref()),
        SidebarMigrationClaim::NotNeeded
    );
}

/// 屏蔽旧源 `hostingAccounts` 与旧源书签落盘后若 `.migration-pending.json` 被损坏，
/// 重开后 `data`、`data_load_state`、书签读取、关联直写、排队冲刷与初始迁移均必须拒绝回退旧源，
/// 且挂起清理取消前 `.migration-pending.json` 损坏时必须保留内存既有屏蔽集合。
#[test]
fn corrupted_migration_pending_blocks_legacy_hosting_accounts_resurrection() {
    // (a) 屏蔽落盘后损坏 `.migration-pending.json` 并重启：全部旧源读取、书签、关联直写、冲刷与迁移均拒绝复活旧源。
    {
        let dir = TempDir::new("spooky-corrupted-migration-pending-hosting");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(".storage.lock");
        let pending_path = support.join(".migration-pending.json");

        let legacy = Arc::new(InMemoryPersistence::new(support.clone(), cache.clone()));
        let secrets = Arc::new(InMemorySecretStore::new());
        let runtime_http = Arc::new(HostingRuntime::new().expect("create hosting runtime"));

        let legacy_accounts = HostingAccountsEngine::new(
            Arc::clone(&legacy) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&runtime_http),
            None,
            None,
        );
        let deleted_account = legacy_accounts
            .save_token(
                &HostingUser {
                    username: "deleted-legacy".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_deleted_token",
            )
            .expect("seed legacy account");

        let legacy_bookmarks =
            BookmarkEngine::new(Arc::clone(&legacy) as Arc<dyn PersistencePort>, None);
        legacy_bookmarks
            .add(
                EngineRepositoryLocation::local("/tmp/deleted-legacy-repo"),
                None,
                None,
            )
            .expect("seed legacy bookmark");

        // 首次未迁移实例移除 `hostingAccounts` 与书签键以落盘 `.migration-pending.json` 屏蔽记录。
        let p_initial = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        p_initial.remove_object(HostingAccountsEngine::KEY);
        p_initial.remove_object("bookmarks");
        assert!(pending_path.exists());

        // 破坏磁盘上的 `.migration-pending.json`。
        fs::write(&pending_path, b"{not valid json").expect("corrupt migration pending file");

        let reopened = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        // 0. 直接读 `data`、`data_load_state` 与书签均不得回退复活旧源数据。
        assert_eq!(reopened.data(HostingAccountsEngine::KEY), None);
        assert_eq!(
            reopened.data_load_state(HostingAccountsEngine::KEY),
            DataLoadState::Unusable
        );
        let reopened_bm =
            BookmarkEngine::new(Arc::clone(&reopened) as Arc<dyn PersistencePort>, None);
        assert!(reopened_bm.repositories().is_empty());

        let remote_direct = "git@corp:team/corrupt-direct.git";
        let remote_queued = "git@corp:team/corrupt-queued.git";
        let assoc_direct = PullRequestAssociation::new(
            &deleted_account.id,
            Some("team/corrupt-direct".to_owned()),
        );
        let assoc_queued = PullRequestAssociation::new(
            &deleted_account.id,
            Some("team/corrupt-queued".to_owned()),
        );

        // 1. 直接写入关联必须命中损坏门禁，严禁回退旧源复活已删账号。
        assert_eq!(
            PullRequestAssociations::set_based_on(
                None,
                Some(assoc_direct),
                remote_direct,
                reopened.as_ref()
            ),
            Err(PullRequestAssociationError::CorruptedData)
        );

        // 2. 先阻塞锁排队关联，解锁后冲刷同样必须拒绝复活旧源账号。
        block_lock_with_dir(&lock_path);
        let _ = PullRequestAssociations::set_based_on(
            None,
            Some(assoc_queued),
            remote_queued,
            reopened.as_ref(),
        );
        unblock_lock_dir(&lock_path);

        let _ = reopened.flush_pending_writes_outcome();

        let verify_disk = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );
        assert!(PullRequestAssociations::load(verify_disk.as_ref()).is_empty());

        // 3. 初始迁移同样必须拒绝在 `.migration-pending.json` 损坏时回退合并旧源，且原损坏文件保持不被覆盖。
        assert!(!verify_disk.migrate());
        assert_eq!(
            fs::read(&pending_path).expect("read corrupted pending file"),
            b"{not valid json"
        );
    }

    // (b) 已有内存屏蔽键 `K` 时进入挂起清理、期间 `.migration-pending.json` 损坏后调用 `cancel_pending_clears()`，
    //     必须完整保留内存屏蔽与 `migration_pending_unreadable`，绝不复活旧源键 `K`。
    {
        let dir = TempDir::new("spooky-corrupted-migration-pending-cancel-clear");
        let support = dir.path().join("support");
        let cache = dir.path().join("cache");
        let lock_path = support.join(".storage.lock");
        let pending_path = support.join(".migration-pending.json");

        let legacy = Arc::new(InMemoryPersistence::new(support.clone(), cache.clone()));
        let suppressed_key = "historyPageSize";
        legacy.set_string(suppressed_key, "250".to_owned());

        let p = FilePersistence::with_legacy_fallback(
            support.clone(),
            cache.clone(),
            Some(Arc::clone(&legacy) as Arc<dyn PersistencePort>),
            false,
        );

        // 移除键 `K` 形成内存与磁盘屏蔽。
        p.remove_object(suppressed_key);
        assert_eq!(p.string(suppressed_key), None);
        assert!(pending_path.exists());

        // 阻塞锁发起 `reset_settings_outcome` 进入挂起等待决策态，并在取消前破坏磁盘 `.migration-pending.json`。
        block_lock_with_dir(&lock_path);
        assert_eq!(
            p.reset_settings_outcome(),
            ClearExecutionOutcome::FailedNotStarted
        );
        assert!(p.has_pending_clear_decision());
        unblock_lock_dir(&lock_path);

        fs::write(&pending_path, b"{corrupt cancel pending").expect("corrupt pending file");

        // 取消挂起清理：严禁用空默认覆盖清空内存既有屏蔽，键 `K` 绝不从旧源复活。
        p.cancel_pending_clears();
        assert_eq!(
            p.string(suppressed_key),
            None,
            "cancel_pending_clears with corrupted .migration-pending.json must not resurrect suppressed legacy key"
        );
        assert_eq!(p.data_load_state(suppressed_key), DataLoadState::Unusable);
        assert_eq!(
            fs::read(&pending_path).expect("corrupted pending file preserved"),
            b"{corrupt cancel pending"
        );
    }
}
