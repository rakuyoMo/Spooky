//! 托管账号跨实例一致性、并发 OAuth 续期隔离、缓存失效、取消语义、稳定 ID 与双向事务回滚测试。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use tokio::sync::{Notify, mpsc};

use crate::hosting::{
    HostingAuthentication, HostingError, HostingInstance, HostingRuntime, HostingUser, HttpRequest,
    HttpResponse, HttpTransport, OAuthToken,
};
use crate::runtime::{self, CancelToken};

use super::credentials::{
    AccountGitCredentialsEngine, PullRequestAssociation, PullRequestAssociations, PullRequestTarget,
};
use super::file_persistence::FilePersistence;
use super::file_persistence::wire::{
    STORAGE_LOCK_FILE_NAME, STORAGE_SCHEMA_VERSION, StorageBucket,
};
use super::hosting_accounts::{
    HostingAccountAuthService, HostingAccountSaveError, HostingAccountStoreError,
    HostingAccountsEngine, OAuthRenewer, decode_oauth_token, encode_oauth_token,
    parse_gitlab_instance,
};
use super::ports::{
    CoreEngineEvent, DataLoadState, DataMutationDecision, DataUpdateStatus, EngineEventBus,
    InMemoryPersistence, InMemorySecretStore, PersistencePort, RawDataEntry, SecretStoreError,
    SecretStorePort,
};
use super::wire::generate_uuid_v4_upper;

/// 测试结束后自动清理的隔离临时目录。
struct TempDir {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempDir {
    /// 创建唯一隔离测试目录。
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", generate_uuid_v4_upper()));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    /// 创建尚未在磁盘上落盘的隔离目录路径（不预先建目录）。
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

/// 通过在应用数据目录创建同名 `.storage.lock` 目录阻塞后续文件锁获取。
fn block_storage_lock(support_dir: &Path) {
    let lock_path = support_dir.join(STORAGE_LOCK_FILE_NAME);
    let _ = fs::remove_file(&lock_path);
    fs::create_dir_all(&lock_path).expect("block storage lock with dir");
}

/// 解除 `.storage.lock` 阻塞目录。
fn unblock_storage_lock(support_dir: &Path) {
    let lock_path = support_dir.join(STORAGE_LOCK_FILE_NAME);
    fs::remove_dir_all(&lock_path).expect("unblock storage lock dir");
}

/// 一次性同步门闩：支持在同步桥接回调中无延时暂停直到测试主流程放行。
struct SyncGate {
    /// 门闩状态：`(是否已进入, 是否已放行)`。
    state: Mutex<(bool, bool)>,

    /// 唤醒等待方与通知测试端的条件变量。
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

    /// 被拦截方调用：通知测试端已到达断点，并阻塞直到测试端调用 `release()`。
    fn arrive_and_wait(&self) {
        let mut guard = self.state.lock().expect("sync gate lock");
        guard.0 = true;
        self.cv.notify_all();

        while !guard.1 {
            guard = self.cv.wait(guard).expect("sync gate wait");
        }
    }

    /// 测试端调用：等待被拦截方到达断点。
    fn wait_entered(&self) {
        let mut guard = self.state.lock().expect("sync gate lock");

        while !guard.0 {
            guard = self.cv.wait(guard).expect("sync gate wait entered");
        }
    }

    /// 测试端调用：放行被拦截方继续执行。
    fn release(&self) {
        let mut guard = self.state.lock().expect("sync gate lock");
        guard.1 = true;
        self.cv.notify_all();
    }
}

/// 记录全部读写操作并支持故障注入的共享安全凭据存储桩。
struct TrackedSecretStore {
    /// 底层内存凭据存储。
    inner: InMemorySecretStore,

    /// 当前仍存活的 `(service, account)` 键集合。
    live_keys: Mutex<BTreeSet<(String, String)>>,

    /// 每次调用 `set_password` 记录的 `(service, account, password)` 历史轨迹。
    write_history: Mutex<Vec<(String, String, String)>>,

    /// 非空时 `set_password` 直接返回该错误。
    next_set_error: Mutex<Option<SecretStoreError>>,
}

impl TrackedSecretStore {
    /// 创建空白可控凭据存储桩。
    fn new() -> Self {
        Self {
            inner: InMemorySecretStore::new(),
            live_keys: Mutex::new(BTreeSet::new()),
            write_history: Mutex::new(Vec::new()),
            next_set_error: Mutex::new(None),
        }
    }

    /// 设置下次 `set_password` 的注入错误。
    fn set_failure(&self, error: Option<SecretStoreError>) {
        *self.next_set_error.lock().expect("secret failure lock") = error;
    }

    /// 返回当前仍保存在存储中的所有 `(service, account)` 键。
    fn live_keys(&self) -> BTreeSet<(String, String)> {
        self.live_keys.lock().expect("live keys lock").clone()
    }

    /// 返回所有曾成功写入过的凭据值列表。
    fn written_passwords(&self) -> Vec<String> {
        self.write_history
            .lock()
            .expect("write history lock")
            .iter()
            .map(|(_, _, password)| password.clone())
            .collect()
    }
}

impl SecretStorePort for TrackedSecretStore {
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.inner.password(service, account)
    }

    fn read_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        self.inner.read_password(service, account)
    }

    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        if let Some(error) = *self.next_set_error.lock().expect("secret failure lock") {
            return Err(error);
        }

        self.inner.set_password(password, service, account)?;
        self.live_keys
            .lock()
            .expect("live keys lock")
            .insert((service.to_owned(), account.to_owned()));
        self.write_history
            .lock()
            .expect("write history lock")
            .push((service.to_owned(), account.to_owned(), password.to_owned()));
        Ok(())
    }

    fn remove_password(&self, service: &str, account: &str) {
        let _ = self.try_remove_password(service, account);
    }

    fn try_remove_password(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        self.inner.try_remove_password(service, account)?;
        self.live_keys
            .lock()
            .expect("live keys lock")
            .remove(&(service.to_owned(), account.to_owned()));
        Ok(())
    }

    fn move_items(&self, source_service: &str, destination_service: &str) {
        self.inner.move_items(source_service, destination_service);

        let mut guard = self.live_keys.lock().expect("live keys lock");
        let moved: Vec<String> = guard
            .iter()
            .filter(|(service, _)| service == source_service)
            .map(|(_, account)| account.clone())
            .collect();

        for account in moved {
            guard.remove(&(source_service.to_owned(), account.clone()));
            guard.insert((destination_service.to_owned(), account));
        }
    }
}

/// 模拟带进程内本地读取缓存的 `SecurityKeychain` 代理，多实例共享同一个底层 `TrackedSecretStore`。
struct CachedSecretStoreProxy {
    /// 共享的底层真实钥匙串存储。
    backend: Arc<TrackedSecretStore>,

    /// 进程内本地缓存：`Some(None)` 代表负缓存，`Some(Some(val))` 代表命中旧值。
    cache: Mutex<HashMap<(String, String), Option<String>>>,

    /// 可选一次性读取屏障（用于复现读钥匙串瞬间发生的跨实例竞态）。
    read_gate: Mutex<Option<Arc<SyncGate>>>,
}

impl CachedSecretStoreProxy {
    /// 构造共享底层存储但隔离进程内缓存的代理实例。
    fn new(backend: Arc<TrackedSecretStore>) -> Self {
        Self {
            backend,
            cache: Mutex::new(HashMap::new()),
            read_gate: Mutex::new(None),
        }
    }

    /// 武装一次性读钥匙串屏障。
    fn arm_read_gate(&self) -> Arc<SyncGate> {
        let gate = Arc::new(SyncGate::new());
        *self.read_gate.lock().expect("read gate lock") = Some(Arc::clone(&gate));
        gate
    }
}

impl SecretStorePort for CachedSecretStoreProxy {
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.read_password(service, account).ok().flatten()
    }

    fn read_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        let gate = self.read_gate.lock().expect("read gate lock").take();

        if let Some(gate) = gate {
            gate.arrive_and_wait();
        }

        let key = (service.to_owned(), account.to_owned());

        if let Some(cached) = self.cache.lock().expect("cache lock").get(&key).cloned() {
            return Ok(cached);
        }

        let real = self.backend.read_password(service, account)?;
        self.cache
            .lock()
            .expect("cache lock")
            .insert(key, real.clone());
        Ok(real)
    }

    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        let key = (service.to_owned(), account.to_owned());

        match self.backend.set_password(password, service, account) {
            Ok(()) => {
                self.cache
                    .lock()
                    .expect("cache lock")
                    .insert(key, Some(password.to_owned()));
                Ok(())
            }

            Err(err) => {
                self.cache.lock().expect("cache lock").remove(&key);
                Err(err)
            }
        }
    }

    fn remove_password(&self, service: &str, account: &str) {
        let _ = self.try_remove_password(service, account);
    }

    fn try_remove_password(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        self.backend.try_remove_password(service, account)?;
        self.cache
            .lock()
            .expect("cache lock")
            .insert((service.to_owned(), account.to_owned()), None);
        Ok(())
    }

    fn move_items(&self, source_service: &str, destination_service: &str) {
        self.backend.move_items(source_service, destination_service);
        self.cache.lock().expect("cache lock").clear();
    }

    fn invalidate_cached_password(&self, service: &str, account: &str) {
        self.cache
            .lock()
            .expect("cache lock")
            .remove(&(service.to_owned(), account.to_owned()));
    }
}

/// 包装 `FilePersistence` 并在指定时刻拦截 `try_update_data` 写锁入口或强制返回 `WriteFailed`。
struct InterceptingPersistence {
    /// 底层真实文件持久化。
    inner: Arc<FilePersistence>,

    /// 可选一次性写入屏障。
    write_gate: Mutex<Option<Arc<SyncGate>>>,

    /// 可选一次性写回完成通知（在 `try_update_data` 结束后唤醒）。
    write_done_notify: Mutex<Option<Arc<Notify>>>,

    /// 若为 `true`，直接使 `transactional` 写入返回 `WriteFailed`。
    force_write_failed: AtomicBool,
}

impl InterceptingPersistence {
    /// 包装已有 `FilePersistence`。
    fn new(inner: Arc<FilePersistence>) -> Self {
        Self {
            inner,
            write_gate: Mutex::new(None),
            write_done_notify: Mutex::new(None),
            force_write_failed: AtomicBool::new(false),
        }
    }

    /// 武装一次性 `try_update_data` 入口拦截屏障。
    fn arm_write_gate(&self) -> (Arc<SyncGate>, Arc<Notify>) {
        let gate = Arc::new(SyncGate::new());
        let done = Arc::new(Notify::new());
        *self.write_gate.lock().expect("write gate lock") = Some(Arc::clone(&gate));
        *self.write_done_notify.lock().expect("write done lock") = Some(Arc::clone(&done));
        (gate, done)
    }
}

impl PersistencePort for InterceptingPersistence {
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

    fn data_load_state(&self, key: &str) -> DataLoadState {
        self.inner.data_load_state(key)
    }

    fn try_update_data(
        &self,
        key: &str,
        transactional: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
    ) -> DataUpdateStatus {
        self.try_update_data_with_settle(key, transactional, mutator, &mut |_| {})
    }

    fn try_update_data_with_settle(
        &self,
        key: &str,
        transactional: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
        on_settled: &mut dyn FnMut(DataUpdateStatus),
    ) -> DataUpdateStatus {
        let gate = self.write_gate.lock().expect("write gate lock").take();
        let done = self
            .write_done_notify
            .lock()
            .expect("write done lock")
            .take();

        if let Some(gate) = gate {
            gate.arrive_and_wait();
        }

        let status = if transactional && self.force_write_failed.load(Ordering::SeqCst) {
            let _ = mutator(RawDataEntry::Bytes(
                &self.inner.data(key).unwrap_or_default(),
            ));
            let forced = DataUpdateStatus::WriteFailed;
            on_settled(forced);
            forced
        } else {
            self.inner
                .try_update_data_with_settle(key, transactional, mutator, on_settled)
        };

        if let Some(done) = done {
            done.notify_one();
        }

        status
    }
}

/// 每次续期调用对应的可控屏障句柄。
struct RenewalInvocation {
    /// 传给 `OAuthRenewer::renew` 的取消令牌。
    cancel: CancelToken,

    /// 放行当前续期并返回指定结果。
    release: Arc<Notify>,

    /// 预先注入的结果队列（按出队顺序消费）。
    outcome: Mutex<Option<Result<OAuthToken, HostingError>>>,
}

impl RenewalInvocation {
    /// 设置本次续期返回的结果并唤醒等待。
    fn finish_with(&self, result: Result<OAuthToken, HostingError>) {
        *self.outcome.lock().expect("invocation outcome lock") = Some(result);
        self.release.notify_one();
    }
}

/// 基于 `Notify` 与通道实现的零延时可控 OAuth 续期器，支持逐次暂停与脚本化返回。
struct ScriptedNotifyRenewer {
    /// 调用总数计数。
    calls: AtomicUsize,

    /// 每次进入 `renew()` 时通知测试主流程。
    entered_tx: mpsc::UnboundedSender<Arc<RenewalInvocation>>,

    /// 若预置了脚本化结果且不需要暂停，直接按队列出队返回。
    immediate_outcomes: Mutex<VecDeque<Result<OAuthToken, HostingError>>>,
}

impl ScriptedNotifyRenewer {
    /// 构造默认全部暂停等待 `Notify` 放行的可控续期器。
    fn paused() -> (Self, mpsc::UnboundedReceiver<Arc<RenewalInvocation>>) {
        let (entered_tx, entered_rx) = mpsc::unbounded_channel();

        let renewer = Self {
            calls: AtomicUsize::new(0),
            entered_tx,
            immediate_outcomes: Mutex::new(VecDeque::new()),
        };

        (renewer, entered_rx)
    }

    /// 预先追加后续续期调用的即时返回值（用于重读重试阶段）。
    fn push_immediate_outcome(&self, result: Result<OAuthToken, HostingError>) {
        self.immediate_outcomes
            .lock()
            .expect("immediate outcomes lock")
            .push_back(result);
    }

    /// 返回迄今发起的续期请求次数。
    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl OAuthRenewer for ScriptedNotifyRenewer {
    fn renew(
        &self,
        _instance: HostingInstance,
        _refresh_token: String,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>> {
        self.calls.fetch_add(1, Ordering::SeqCst);

        if let Some(immediate) = self
            .immediate_outcomes
            .lock()
            .expect("immediate outcomes lock")
            .pop_front()
        {
            return Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(HostingError::Cancelled);
                }

                immediate
            });
        }

        let invocation = Arc::new(RenewalInvocation {
            cancel: cancel.clone(),
            release: Arc::new(Notify::new()),
            outcome: Mutex::new(None),
        });
        let _ = self.entered_tx.send(Arc::clone(&invocation));

        Box::pin(async move {
            loop {
                let notified = invocation.release.notified();

                if let Some(result) = invocation
                    .outcome
                    .lock()
                    .expect("invocation outcome lock")
                    .take()
                {
                    return result;
                }

                tokio::select! {
                    biased;

                    () = cancel.cancelled() => return Err(HostingError::Cancelled),
                    () = notified => {}
                }
            }
        })
    }
}

/// 模拟 HTTP 请求处理器类型别名。
type StubHttpHandler =
    Box<dyn Fn(&HttpRequest) -> Result<HttpResponse, HostingError> + Send + Sync>;

/// 模拟托管 API HTTP 传输，用于离线测试 `HostingAccountAuthService` 校验路径。
struct StubAuthTransport {
    /// 按请求动态返回 HTTP 响应。
    handler: StubHttpHandler,
}

impl StubAuthTransport {
    /// 构造可控 HTTP 传输桩。
    fn new(
        handler: impl Fn(&HttpRequest) -> Result<HttpResponse, HostingError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            handler: Box::new(handler),
        }
    }
}

impl HttpTransport for StubAuthTransport {
    fn send(
        &self,
        request: HttpRequest,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send + '_>> {
        let result = (self.handler)(&request);

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            result
        })
    }
}

/// 构造标准测试托管用户。
fn test_user(username: &str) -> HostingUser {
    HostingUser {
        username: username.to_owned(),
        name: Some(format!("Display {username}")),
        avatar_url: None,
    }
}

/// 构造带固定访问令牌与可选刷新令牌、过期时间的 `OAuthToken`。
fn make_oauth_token(
    access_token: &str,
    refresh_token: Option<&str>,
    expires_at_epoch_secs: Option<f64>,
) -> OAuthToken {
    OAuthToken {
        access_token: access_token.to_owned(),
        refresh_token: refresh_token.map(str::to_owned),
        expires_at_epoch_secs,
    }
}

/// 构造指向同一持久化目录与共享凭据存储的独立 `HostingAccountsEngine` 实例。
fn open_shared_account_engine(
    support_dir: &Path,
    caches_dir: &Path,
    secrets: Arc<dyn SecretStorePort>,
    renewer: Arc<dyn OAuthRenewer>,
    now_secs: f64,
) -> (Arc<FilePersistence>, Arc<HostingAccountsEngine>) {
    let persistence = FilePersistence::new(support_dir.to_path_buf(), caches_dir.to_path_buf());
    let runtime = Arc::new(HostingRuntime::new().expect("default hosting runtime"));
    let engine = Arc::new(HostingAccountsEngine::with_dependencies(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        secrets,
        runtime,
        renewer,
        Arc::new(move || now_secs),
        None,
    ));

    (persistence, engine)
}

/// 读取磁盘 `hosting-accounts.json` 中 `hostingAccounts` 字段保存的账号 JSON 数组。
fn read_disk_account_records(support_dir: &Path) -> Option<Vec<serde_json::Value>> {
    let path = support_dir.join(StorageBucket::HostingAccounts.file_name());
    let raw = fs::read(path).ok()?;
    let doc: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let raw_accounts = doc.get("values")?.get("hostingAccounts")?.get("value")?;
    raw_accounts.as_array().cloned()
}

#[test]
fn readonly_account_init_avoids_lock_or_dir_creation() {
    // 1. 纯内存端口上区分 `Missing` / `Bytes` / `Unusable`。
    let mem = InMemoryPersistence::default();
    assert_eq!(mem.data_load_state("missingKey"), DataLoadState::Missing);
    mem.set_data("blobKey", b"[1,2]".to_vec());
    assert_eq!(
        mem.data_load_state("blobKey"),
        DataLoadState::Bytes(b"[1,2]".to_vec())
    );
    mem.set_string("strKey", "not-bytes".to_owned());
    assert_eq!(mem.data_load_state("strKey"), DataLoadState::Unusable);

    // 2. 全新不存在目录初始化 `HostingAccountsEngine` 不创建目录与 `.storage.lock`。
    let uncreated = TempDir::uncreated("spooky-acc-uncreated");
    let caches = TempDir::uncreated("spooky-acc-uncreated-cache");
    let persistence =
        FilePersistence::new(uncreated.path().to_path_buf(), caches.path().to_path_buf());
    let secrets = Arc::new(TrackedSecretStore::new());
    let (renewer, _) = ScriptedNotifyRenewer::paused();
    let engine = HostingAccountsEngine::with_dependencies(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::new(HostingRuntime::new().expect("runtime")),
        Arc::new(renewer),
        Arc::new(|| 1_700_000_000.0),
        None,
    );

    assert!(engine.items().is_empty());
    assert_eq!(
        persistence.data_load_state(HostingAccountsEngine::KEY),
        DataLoadState::Missing
    );
    assert!(
        !uncreated.path().exists(),
        "readonly initialization must not pre-create support directory"
    );
    assert!(
        !uncreated.path().join(STORAGE_LOCK_FILE_NAME).exists(),
        "readonly initialization must not create .storage.lock"
    );
}

#[test]
fn reauth_rejects_different_instance_even_with_matching_username() {
    runtime::runtime().block_on(async {
        let dir = TempDir::new("spooky-reauth-instance-mismatch");
        let cache = TempDir::new("spooky-reauth-instance-mismatch-cache");
        let p = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let s = Arc::new(TrackedSecretStore::new());

        let transport = Arc::new(StubAuthTransport::new(|_req| {
            Ok(HttpResponse::new(
                200,
                Vec::new(),
                br#"{"username":"octocat","name":"Octo"}"#.to_vec(),
            ))
        }));
        let rt = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&transport) as Arc<dyn HttpTransport>
        ));

        let accounts = Arc::new(HostingAccountsEngine::new(
            Arc::clone(&p) as Arc<dyn PersistencePort>,
            Arc::clone(&s) as Arc<dyn SecretStorePort>,
            rt,
            None,
            None,
        ));
        let auth_service = HostingAccountAuthService::new(Arc::clone(&accounts));

        let github_account = accounts
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_original_github_secret",
            )
            .expect("save github account");

        let gitlab = parse_gitlab_instance("https://git.example.com/gitlab").expect("gitlab");
        let err = auth_service
            .verify_and_save_pat(
                "glpat_wrong_instance_secret",
                gitlab,
                Some(&github_account.id),
                CancelToken::new(),
            )
            .await
            .expect_err("reauth on different instance must fail even when username matches");

        assert_eq!(
            err,
            HostingAccountSaveError::Hosting(HostingError::DifferentUser("octocat".to_owned()))
        );
        assert_eq!(
            s.password(&github_account.keychain_service(), &github_account.id)
                .as_deref(),
            Some("ghp_original_github_secret")
        );
        assert_eq!(s.live_keys().len(), 1);
        assert_eq!(accounts.items(), vec![github_account]);
    });
}

#[test]
fn cross_instance_account_removal_isolates_inflight_oauth_renewal() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;

        for outcome in [
            Ok(make_oauth_token("acc_new_late", Some("ref_new_late"), None)),
            Err(HostingError::Unauthorized("revoked".to_owned())),
        ] {
            let dir = TempDir::new("spooky-cross-rm-renewal");
            let cache = TempDir::new("spooky-cross-rm-renewal-cache");
            let secrets = Arc::new(TrackedSecretStore::new());
            let (renewer_a, mut entered_a) = ScriptedNotifyRenewer::paused();
            let renewer_a = Arc::new(renewer_a);
            let (renewer_b, _) = ScriptedNotifyRenewer::paused();
            let renewer_b = Arc::new(renewer_b);

            let (_p_a, engine_a) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::clone(&renewer_a) as Arc<dyn OAuthRenewer>,
                now,
            );
            let (_p_b, engine_b) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::clone(&renewer_b) as Arc<dyn OAuthRenewer>,
                now,
            );

            let account = engine_a
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 10.0)),
                )
                .expect("save expiring account");

            let engine_a_task = Arc::clone(&engine_a);
            let account_id = account.id.clone();
            let task = runtime::spawn(async move {
                engine_a_task
                    .token_for_account(&account_id, CancelToken::new())
                    .await
            });

            // 等实例 A 进入 `OAuthRenewer` 并暂停在屏障处，再由实例 B 删除该账号。
            let invocation = entered_a.recv().await.expect("renewal entered");
            let _ = engine_b.remove(&account.id);
            invocation.finish_with(outcome);

            let result = task.await.expect("join renewal task");
            assert_eq!(result, Ok(None));

            assert_eq!(
                read_disk_account_records(dir.path()).map(|list| list.len()),
                Some(0)
            );
            assert_eq!(
                secrets.password(&account.keychain_service(), &account.id),
                None
            );
            assert!(secrets.live_keys().is_empty());

            // 重启新实例 C 验证磁盘状态与读取均保持清空。
            let (renewer_c, _) = ScriptedNotifyRenewer::paused();
            let (_p_c, engine_c) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(renewer_c),
                now,
            );
            assert!(engine_c.items().is_empty());
        }
    });
}

#[test]
fn cross_instance_removal_and_recreation_isolates_stale_renewal() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;

        for stale_outcome in [
            Ok(make_oauth_token("acc_stale_x", Some("ref_stale_x"), None)),
            Err(HostingError::Unauthorized("old-token-revoked".to_owned())),
        ] {
            let dir = TempDir::new("spooky-cross-recreate");
            let cache = TempDir::new("spooky-cross-recreate-cache");
            let secrets = Arc::new(TrackedSecretStore::new());
            let (renewer_a, mut entered_a) = ScriptedNotifyRenewer::paused();
            let renewer_a = Arc::new(renewer_a);
            let (renewer_b, _) = ScriptedNotifyRenewer::paused();

            let (_p_a, engine_a) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::clone(&renewer_a) as Arc<dyn OAuthRenewer>,
                now,
            );
            let (_p_b, engine_b) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(renewer_b),
                now,
            );

            let account_x = engine_a
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &make_oauth_token("acc_x_v1", Some("ref_x_v1"), Some(now + 30.0)),
                )
                .expect("save account X");

            let engine_a_clone = Arc::clone(&engine_a);
            let id_x = account_x.id.clone();
            let task = runtime::spawn(async move {
                engine_a_clone
                    .token_for_account(&id_x, CancelToken::new())
                    .await
            });

            let invocation = entered_a.recv().await.expect("renewal on X entered");

            // 实例 B 删除旧账号 X 并重登同名同实例账号生成新 ID Y。
            let _ = engine_b.remove(&account_x.id);
            let token_y = make_oauth_token("acc_y_fresh", Some("ref_y_fresh"), None);
            let account_y = engine_b
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &token_y,
                )
                .expect("recreate account Y");
            assert_ne!(account_y.id, account_x.id);

            invocation.finish_with(stale_outcome);
            let result_x = task.await.expect("join renewal X");
            assert_eq!(result_x, Ok(None));

            assert_eq!(
                secrets.password(&account_x.keychain_service(), &account_x.id),
                None
            );
            let stored_y = secrets
                .password(&account_y.keychain_service(), &account_y.id)
                .expect("Y secret intact");
            assert_eq!(
                decode_oauth_token(&stored_y).expect("decode Y token"),
                token_y
            );

            assert_eq!(
                engine_a
                    .token_for_account(&account_x.id, CancelToken::new())
                    .await,
                Ok(None)
            );
            assert_eq!(
                engine_a
                    .token_for_account(&account_y.id, CancelToken::new())
                    .await,
                Ok(Some("acc_y_fresh".to_owned()))
            );

            let (renewer_c, _) = ScriptedNotifyRenewer::paused();
            let (_p_c, engine_c) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(renewer_c),
                now,
            );
            let reloaded_y = engine_c.account(&account_y.id).expect("Y exists on disk");
            assert!(!reloaded_y.needs_reauthentication);
            assert_eq!(engine_c.items().len(), 1);
        }
    });
}

#[test]
fn cross_instance_relogin_oauth_isolates_stale_renewal() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;

        for stale_outcome in [
            Ok(make_oauth_token(
                "acc_stale_a",
                Some("ref_stale_a"),
                Some(now + 10.0),
            )),
            Err(HostingError::Unauthorized("stale".to_owned())),
        ] {
            let dir = TempDir::new("spooky-relogin-oauth");
            let cache = TempDir::new("spooky-relogin-oauth-cache");
            let secrets = Arc::new(TrackedSecretStore::new());
            let (renewer_a, mut entered_a) = ScriptedNotifyRenewer::paused();
            let renewer_a = Arc::new(renewer_a);
            let (renewer_b, _) = ScriptedNotifyRenewer::paused();

            let (_p_a, engine_a) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::clone(&renewer_a) as Arc<dyn OAuthRenewer>,
                now,
            );
            let (_p_b, engine_b) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(renewer_b),
                now,
            );

            let account = engine_a
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 20.0)),
                )
                .expect("save v1");

            let engine_a_clone = Arc::clone(&engine_a);
            let account_id = account.id.clone();
            let task = runtime::spawn(async move {
                engine_a_clone
                    .token_for_account(&account_id, CancelToken::new())
                    .await
            });

            let invocation = entered_a.recv().await.expect("A renewal paused");
            let token_v2 = make_oauth_token("acc_b_v2", Some("ref_b_v2"), None);
            let updated = engine_b
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &token_v2,
                )
                .expect("B saves v2");
            assert_eq!(updated.id, account.id);

            invocation.finish_with(stale_outcome);
            let returned = task.await.expect("join A");
            assert_eq!(returned, Ok(Some("acc_b_v2".to_owned())));

            let stored = secrets
                .password(&account.keychain_service(), &account.id)
                .expect("secret exists");
            assert_eq!(decode_oauth_token(&stored).expect("decode"), token_v2);
            assert!(
                !engine_b
                    .reload()
                    .into_iter()
                    .find(|item| item.id == account.id)
                    .expect("account exists")
                    .needs_reauthentication
            );
        }
    });
}

#[test]
fn cross_instance_auth_upgrade_to_pat_isolates_stale_renewal() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;

        for stale_outcome in [
            Ok(make_oauth_token("acc_stale_oauth", Some("ref_stale"), None)),
            Err(HostingError::Unauthorized("stale".to_owned())),
        ] {
            let dir = TempDir::new("spooky-relogin-pat");
            let cache = TempDir::new("spooky-relogin-pat-cache");
            let secrets = Arc::new(TrackedSecretStore::new());
            let (renewer_a, mut entered_a) = ScriptedNotifyRenewer::paused();
            let renewer_a = Arc::new(renewer_a);
            let (renewer_b, _) = ScriptedNotifyRenewer::paused();

            let (_p_a, engine_a) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::clone(&renewer_a) as Arc<dyn OAuthRenewer>,
                now,
            );
            let (_p_b, engine_b) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(renewer_b),
                now,
            );

            let account = engine_a
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 20.0)),
                )
                .expect("save oauth");

            let engine_a_clone = Arc::clone(&engine_a);
            let account_id = account.id.clone();
            let task = runtime::spawn(async move {
                engine_a_clone
                    .token_for_account(&account_id, CancelToken::new())
                    .await
            });

            let invocation = entered_a.recv().await.expect("A renewal paused");
            let pat_account = engine_b
                .save_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::PersonalAccessToken,
                    "ghp_new_pat_secret",
                )
                .expect("B switches to PAT");
            assert_eq!(pat_account.id, account.id);

            invocation.finish_with(stale_outcome);
            let returned = task.await.expect("join A");
            assert_eq!(returned, Ok(Some("ghp_new_pat_secret".to_owned())));
            assert_eq!(
                secrets
                    .password(&account.keychain_service(), &account.id)
                    .as_deref(),
                Some("ghp_new_pat_secret")
            );

            let reloaded = engine_b.reload();
            assert_eq!(
                reloaded[0].authentication,
                HostingAuthentication::PersonalAccessToken
            );
            assert!(!reloaded[0].needs_reauthentication);
        }
    });
}

#[test]
fn cross_instance_aba_relogin_advances_revision_and_isolates_stale_renewal() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;

        for (stale_outcome, forbidden_secret) in [
            (
                Err(HostingError::Unauthorized("revoked-before-aba".to_owned())),
                None,
            ),
            (
                Ok(make_oauth_token(
                    "acc_stale_aba_should_never_write",
                    Some("ref_x"),
                    None,
                )),
                Some("acc_stale_aba_should_never_write"),
            ),
        ] {
            let dir = TempDir::new("spooky-relogin-aba");
            let cache = TempDir::new("spooky-relogin-aba-cache");
            let secrets = Arc::new(TrackedSecretStore::new());
            let (renewer_a, mut entered_a) = ScriptedNotifyRenewer::paused();
            let renewer_a = Arc::new(renewer_a);
            let (renewer_b, _) = ScriptedNotifyRenewer::paused();

            let (_p_a, engine_a) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::clone(&renewer_a) as Arc<dyn OAuthRenewer>,
                now,
            );
            let (_p_b, engine_b) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(renewer_b),
                now,
            );

            let same_expiring_token =
                make_oauth_token("acc_aba_same_bytes", Some("ref_aba_same"), Some(now + 10.0));
            let account = engine_a
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &same_expiring_token,
                )
                .expect("save initial token");
            let encoded_same = encode_oauth_token(&same_expiring_token).expect("encode");

            let engine_a_clone = Arc::clone(&engine_a);
            let account_id = account.id.clone();
            let task = runtime::spawn(async move {
                engine_a_clone
                    .token_for_account(&account_id, CancelToken::new())
                    .await
            });

            let invocation = entered_a.recv().await.expect("A renewal paused");

            // 实例 B 写入与旧令牌完全一致的字节串，但持久化 `credential_revision` 从 1 推进至 2。
            engine_b
                .save_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &encoded_same,
                )
                .expect("ABA save identical bytes");

            let post_aba_token = make_oauth_token("acc_post_aba_fresh", Some("ref_post_aba"), None);
            renewer_a.push_immediate_outcome(Ok(post_aba_token));

            invocation.finish_with(stale_outcome);
            let returned = task.await.expect("join A after ABA");
            assert_eq!(returned, Ok(Some("acc_post_aba_fresh".to_owned())));
            assert_eq!(renewer_a.call_count(), 2);

            if let Some(forbidden) = forbidden_secret {
                assert!(
                    !secrets
                        .written_passwords()
                        .iter()
                        .any(|written| written.contains(forbidden)),
                    "stale ABA renewal must never overwrite keychain"
                );
            }

            let disk_records = read_disk_account_records(dir.path()).expect("disk records");
            assert_eq!(
                disk_records[0].get("needsReauthentication"),
                Some(&serde_json::Value::Bool(false))
            );
            assert_eq!(
                disk_records[0]
                    .get("credentialRevision")
                    .and_then(|value| value.as_u64()),
                Some(3)
            );
        }
    });
}

#[test]
fn cross_instance_concurrent_oauth_rotation_handles_late_unauthorized_and_late_success() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;
        let token_v2 = make_oauth_token("acc_v2_winner", Some("ref_v2_winner"), None);

        for late_outcome_from_a in [
            Err(HostingError::Unauthorized(
                "single-use-token-already-used".to_owned(),
            )),
            Ok(make_oauth_token("acc_v3_loser", Some("ref_v3_loser"), None)),
        ] {
            let dir = TempDir::new("spooky-concurrent-rotation");
            let cache = TempDir::new("spooky-concurrent-rotation-cache");
            let secrets = Arc::new(TrackedSecretStore::new());
            let (renewer_a, mut entered_a) = ScriptedNotifyRenewer::paused();
            let (renewer_b, mut entered_b) = ScriptedNotifyRenewer::paused();

            let (_p_a, engine_a) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(renewer_a),
                now,
            );
            let (_p_b, engine_b) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(renewer_b),
                now,
            );

            let account = engine_a
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 10.0)),
                )
                .expect("save v1");

            assert_eq!(engine_b.reload().len(), 1);

            let a_task_engine = Arc::clone(&engine_a);
            let b_task_engine = Arc::clone(&engine_b);
            let id_a = account.id.clone();
            let id_b = account.id.clone();

            let task_a = runtime::spawn(async move {
                a_task_engine
                    .token_for_account(&id_a, CancelToken::new())
                    .await
            });
            let task_b = runtime::spawn(async move {
                b_task_engine
                    .token_for_account(&id_b, CancelToken::new())
                    .await
            });

            let inv_a = entered_a.recv().await.expect("A entered renewer");
            let inv_b = entered_b.recv().await.expect("B entered renewer");

            inv_b.finish_with(Ok(token_v2.clone()));
            assert_eq!(
                task_b.await.expect("join B"),
                Ok(Some("acc_v2_winner".to_owned()))
            );

            inv_a.finish_with(late_outcome_from_a);
            assert_eq!(
                task_a.await.expect("join A"),
                Ok(Some("acc_v2_winner".to_owned()))
            );

            let stored = secrets
                .password(&account.keychain_service(), &account.id)
                .expect("secret remains");
            assert_eq!(decode_oauth_token(&stored).expect("decode"), token_v2);

            let (renewer_c, _) = ScriptedNotifyRenewer::paused();
            let (_p_c, engine_c) = open_shared_account_engine(
                dir.path(),
                cache.path(),
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(renewer_c),
                now,
            );
            let reloaded = engine_c.account(&account.id).expect("account exists");
            assert!(!reloaded.needs_reauthentication);
        }
    });
}

#[test]
fn shared_renewal_slot_keeps_running_while_another_waiter_remains() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;
        let dir = TempDir::new("spooky-waiter-keep");
        let cache = TempDir::new("spooky-waiter-keep-cache");
        let secrets = Arc::new(TrackedSecretStore::new());
        let (renewer, mut entered_rx) = ScriptedNotifyRenewer::paused();
        let renewer = Arc::new(renewer);

        let (_p, engine) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&renewer) as Arc<dyn OAuthRenewer>,
            now,
        );

        let account = engine
            .save_oauth_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 10.0)),
            )
            .expect("save account");

        let cancel_1 = CancelToken::new();
        let cancel_2 = CancelToken::new();

        let e1 = Arc::clone(&engine);
        let id1 = account.id.clone();
        let c1 = cancel_1.clone();
        let waiter_1 = runtime::spawn(async move { e1.token_for_account(&id1, c1).await });

        let invocation_1 = entered_rx.recv().await.expect("slot 1 entered");

        let mut fut_2 = engine.token_for_account(&account.id, cancel_2.clone());

        tokio::select! {
            biased;

            res = &mut fut_2 => panic!("waiter 2 should still be waiting: {res:?}"),
            () = std::future::ready(()) => {}
        }

        let waiter_2 = runtime::spawn(fut_2);
        assert_eq!(renewer.call_count(), 1);

        cancel_1.cancel();
        assert_eq!(
            waiter_1.await.expect("join waiter 1"),
            Err(HostingError::Cancelled)
        );
        assert!(
            !invocation_1.cancel.is_cancelled(),
            "underlying renewer must remain active while waiter 2 is still waiting"
        );

        let token_v2 = make_oauth_token("acc_v2", Some("ref_v2"), None);
        invocation_1.finish_with(Ok(token_v2));
        assert_eq!(
            waiter_2.await.expect("join waiter 2"),
            Ok(Some("acc_v2".to_owned()))
        );
    });
}

#[test]
fn shared_renewal_slot_cancels_when_last_waiter_cancels_before_renewal() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;
        let dir = TempDir::new("spooky-waiter-cancel-all");
        let cache = TempDir::new("spooky-waiter-cancel-all-cache");
        let secrets = Arc::new(TrackedSecretStore::new());
        let (renewer, mut entered_rx) = ScriptedNotifyRenewer::paused();
        let renewer = Arc::new(renewer);

        let (_p, engine) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&renewer) as Arc<dyn OAuthRenewer>,
            now,
        );

        let account = engine
            .save_oauth_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 10.0)),
            )
            .expect("save account");

        let cancel_1 = CancelToken::new();
        let cancel_2 = CancelToken::new();

        let e1 = Arc::clone(&engine);
        let id1 = account.id.clone();
        let c1 = cancel_1.clone();
        let waiter_1 = runtime::spawn(async move { e1.token_for_account(&id1, c1).await });

        let invocation = entered_rx.recv().await.expect("slot entered");

        let mut fut_2 = engine.token_for_account(&account.id, cancel_2.clone());

        tokio::select! {
            biased;

            res = &mut fut_2 => panic!("waiter 2 should still be waiting: {res:?}"),
            () = std::future::ready(()) => {}
        }

        let waiter_2 = runtime::spawn(fut_2);

        cancel_1.cancel();
        assert_eq!(
            waiter_1.await.expect("join waiter 1"),
            Err(HostingError::Cancelled)
        );
        assert!(!invocation.cancel.is_cancelled());

        cancel_2.cancel();
        assert_eq!(
            waiter_2.await.expect("join waiter 2"),
            Err(HostingError::Cancelled)
        );
        assert!(
            invocation.cancel.is_cancelled(),
            "cancelling last waiter must cancel underlying renewer and clean slot"
        );

        // 槽位已清理：再次请求可以正常启动新一轮续期并拿到新令牌。
        renewer.push_immediate_outcome(Ok(make_oauth_token("acc_v3", Some("ref_v3"), None)));
        let recovered = engine
            .token_for_account(&account.id, CancelToken::new())
            .await;
        assert_eq!(recovered, Ok(Some("acc_v3".to_owned())));
        assert_eq!(renewer.call_count(), 2);
    });
}

#[test]
fn multi_instance_login_preserves_stable_id_associations_and_credentials() {
    runtime::runtime().block_on(async {
        let dir = TempDir::new("spooky-stable-id-assoc");
        let cache = TempDir::new("spooky-stable-id-assoc-cache");
        let secrets = Arc::new(TrackedSecretStore::new());
        let (renewer_a, _) = ScriptedNotifyRenewer::paused();
        let (renewer_b, _) = ScriptedNotifyRenewer::paused();

        let (p_a, engine_a) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::new(renewer_a),
            1_700_000_000.0,
        );
        let (_p_b, engine_b) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::new(renewer_b),
            1_700_000_000.0,
        );

        let account_x = engine_a
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_initial_a",
            )
            .expect("A saves initial token");

        let remote_url = "https://mirror.example.com/team/spooky.git";
        let _ = PullRequestAssociations::set(
            Some(PullRequestAssociation::new(
                account_x.id.clone(),
                Some("team/spooky".to_owned()),
            )),
            remote_url,
            p_a.as_ref(),
        );
        let creds_a = Arc::new(AccountGitCredentialsEngine::new(
            Arc::clone(&engine_a),
            Arc::clone(&p_a) as Arc<dyn PersistencePort>,
            None,
        ));

        let account_b = engine_b
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_updated_b",
            )
            .expect("B saves updated token");

        assert_eq!(account_b.id, account_x.id);
        assert_eq!(secrets.live_keys().len(), 1);
        assert!(
            secrets
                .live_keys()
                .contains(&(account_x.keychain_service(), account_x.id.clone()))
        );

        assert_eq!(engine_a.reload().len(), 1);
        let (renewer_c, _) = ScriptedNotifyRenewer::paused();
        let (p_c, engine_c) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::new(renewer_c),
            1_700_000_000.0,
        );
        let creds_c = Arc::new(AccountGitCredentialsEngine::new(
            Arc::clone(&engine_c),
            Arc::clone(&p_c) as Arc<dyn PersistencePort>,
            None,
        ));

        let loaded_assoc = PullRequestAssociations::load(p_c.as_ref());
        let resolved_pr = PullRequestTarget::resolve(remote_url, &engine_c.items(), &loaded_assoc);
        assert_eq!(
            resolved_pr,
            PullRequestTarget::Resolved {
                account: account_b,
                project: "team/spooky".to_owned(),
            }
        );

        assert_eq!(
            creds_a.scopes(),
            vec![
                "https://github.com".to_owned(),
                "https://mirror.example.com/team/spooky.git".to_owned(),
            ]
        );
        assert_eq!(creds_c.scopes(), creds_a.scopes());
        assert_eq!(
            creds_c.account_for_address(remote_url).map(|acc| acc.id),
            Some(account_x.id.clone())
        );
        assert_eq!(
            creds_c
                .respond("get", Some(remote_url), "fetch", CancelToken::new())
                .await
                .as_deref(),
            Some("username=octocat\npassword=ghp_updated_b\n")
        );
    });
}

#[test]
fn multi_instance_auth_service_blocks_duplicates_and_different_user_reauth() {
    runtime::runtime().block_on(async {
        let dir = TempDir::new("spooky-auth-service-guards");
        let cache = TempDir::new("spooky-auth-service-guards-cache");
        let secrets = Arc::new(TrackedSecretStore::new());
        let (renewer_a, _) = ScriptedNotifyRenewer::paused();

        let (_p_a, engine_a) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::new(renewer_a),
            1_700_000_000.0,
        );

        let account_x = engine_a
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_initial_a",
            )
            .expect("A saves initial token");

        let auth_transport = Arc::new(StubAuthTransport::new(|req| {
            let body =
                if req.headers.iter().any(|(k, v)| {
                    k.eq_ignore_ascii_case("authorization") && v.contains("diff-user")
                }) {
                    br#"{"login":"mallory","name":"Mallory"}"#.to_vec()
                } else {
                    br#"{"login":"octocat","name":"Octo"}"#.to_vec()
                };

            Ok(HttpResponse::new(200, Vec::new(), body))
        }));
        let auth_runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&auth_transport) as Arc<dyn HttpTransport>
        ));
        let p_b = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let engine_b_auth_accounts = Arc::new(HostingAccountsEngine::new(
            Arc::clone(&p_b) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            auth_runtime,
            None,
            None,
        ));
        let auth_service = HostingAccountAuthService::new(engine_b_auth_accounts);

        let dup_err = auth_service
            .verify_and_save_pat(
                "ghp_should_not_overwrite_dup",
                HostingInstance::github(),
                None,
                CancelToken::new(),
            )
            .await
            .expect_err("non-reauth save of existing disk account must fail");
        assert_eq!(dup_err, HostingAccountSaveError::ExistingAccount);

        let diff_err = auth_service
            .verify_and_save_pat(
                "ghp_diff-user_should_not_overwrite",
                HostingInstance::github(),
                Some(&account_x.id),
                CancelToken::new(),
            )
            .await
            .expect_err("reauth with different username must fail");
        assert_eq!(
            diff_err,
            HostingAccountSaveError::Hosting(HostingError::DifferentUser("mallory".to_owned()))
        );

        assert_eq!(
            secrets
                .password(&account_x.keychain_service(), &account_x.id)
                .as_deref(),
            Some("ghp_initial_a")
        );
        assert_eq!(secrets.live_keys().len(), 1);
    });
}

#[test]
fn secret_store_failure_aborts_save_without_side_effects() {
    let dir = TempDir::new("spooky-secret-fail-abort");
    let cache = TempDir::new("spooky-secret-fail-abort-cache");
    let secrets = Arc::new(TrackedSecretStore::new());
    let (renewer, _) = ScriptedNotifyRenewer::paused();
    let (_p, engine) = open_shared_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::new(renewer),
        1_700_000_000.0,
    );

    secrets.set_failure(Some(SecretStoreError::Exit(25)));
    let secret_err = engine
        .save_token(
            &test_user("alice"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_fail_secret",
        )
        .expect_err("secret store failure must abort save");

    assert_eq!(
        secret_err,
        HostingAccountStoreError::SecretStore(SecretStoreError::Exit(25))
    );
    assert!(engine.items().is_empty());
    assert!(secrets.live_keys().is_empty());
    assert_eq!(read_disk_account_records(dir.path()), None);
}

#[test]
fn persistence_failure_or_corruption_rolls_back_keychain_changes() {
    let dir = TempDir::new("spooky-tx-rollback");
    let cache = TempDir::new("spooky-tx-rollback-cache");
    let secrets = Arc::new(TrackedSecretStore::new());
    let (renewer, _) = ScriptedNotifyRenewer::paused();
    let (_p, engine) = open_shared_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::new(renewer),
        1_700_000_000.0,
    );

    let alice = engine
        .save_token(
            &test_user("alice"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_alice_v1",
        )
        .expect("save alice v1");
    let alice_service = alice.keychain_service();
    let disk_before_failures =
        fs::read(dir.path().join(StorageBucket::HostingAccounts.file_name())).expect("read disk");

    // 1. 锁目录阻塞导致磁盘写失败：新增回滚删条目，更新回滚复原旧密钥，删除不误删原密钥。
    block_storage_lock(dir.path());

    let bob_err = engine
        .save_token(
            &test_user("bob"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_bob_should_rollback",
        )
        .expect_err("blocked lock must fail new save");
    assert_eq!(bob_err, HostingAccountStoreError::StorageWriteFailed);
    assert_eq!(engine.items(), vec![alice.clone()]);
    assert_eq!(
        secrets.live_keys(),
        BTreeSet::from([(alice_service.clone(), alice.id.clone())])
    );

    let update_err = engine
        .save_token(
            &test_user("alice"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_alice_v2_should_rollback",
        )
        .expect_err("blocked lock must fail update");
    assert_eq!(update_err, HostingAccountStoreError::StorageWriteFailed);
    assert_eq!(
        secrets.password(&alice_service, &alice.id).as_deref(),
        Some("ghp_alice_v1")
    );
    assert_eq!(engine.items(), vec![alice.clone()]);

    assert_eq!(
        engine.remove(&alice.id),
        Err(HostingAccountStoreError::StorageWriteFailed)
    );
    assert_eq!(
        secrets.password(&alice_service, &alice.id).as_deref(),
        Some("ghp_alice_v1")
    );
    assert_eq!(engine.items(), vec![alice.clone()]);
    assert_eq!(
        fs::read(dir.path().join(StorageBucket::HostingAccounts.file_name())).expect("read disk"),
        disk_before_failures
    );

    unblock_storage_lock(dir.path());

    // 2. 磁盘含损坏混合记录受保护时，同样执行钥匙串回滚且保护原磁盘字节不覆盖。
    let corrupted_payload = serde_json::json!([
        {
            "id": alice.id,
            "instance": { "service": "github", "webURL": "https://github.com" },
            "username": "alice",
            "authentication": "personalAccessToken",
            "needsReauthentication": false
        },
        {
            "id": 999,
            "instance": { "service": "gerrit", "webURL": "https://gerrit.example.com" },
            "username": "corrupted"
        }
    ]);
    let corrupted_bucket = serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "hostingAccounts": {
                "type": "jsonData",
                "value": corrupted_payload
            }
        }
    });
    let corrupted_bytes =
        serde_json::to_vec_pretty(&corrupted_bucket).expect("serialize corrupted bucket");
    let bucket_path = dir.path().join(StorageBucket::HostingAccounts.file_name());
    fs::write(&bucket_path, &corrupted_bytes).expect("write protected corrupted bucket");

    let new_on_corrupted = engine
        .save_token(
            &test_user("carol"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_carol_should_rollback",
        )
        .expect_err("protected corrupted bucket must abort new save");
    assert_eq!(new_on_corrupted, HostingAccountStoreError::CorruptedStorage);
    assert_eq!(
        secrets.live_keys(),
        BTreeSet::from([(alice_service.clone(), alice.id.clone())])
    );

    let update_on_corrupted = engine
        .save_token(
            &test_user("alice"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "ghp_alice_corrupted_rollback",
        )
        .expect_err("protected corrupted bucket must abort update");
    assert_eq!(
        update_on_corrupted,
        HostingAccountStoreError::CorruptedStorage
    );
    assert_eq!(
        secrets.password(&alice_service, &alice.id).as_deref(),
        Some("ghp_alice_v1")
    );

    assert_eq!(
        engine.remove(&alice.id),
        Err(HostingAccountStoreError::CorruptedStorage)
    );
    assert_eq!(
        secrets.password(&alice_service, &alice.id).as_deref(),
        Some("ghp_alice_v1")
    );
    assert_eq!(
        fs::read(&bucket_path).expect("read bucket after protected ops"),
        corrupted_bytes
    );
}

#[test]
fn cached_keychain_proxy_invalidates_stale_cache_on_cross_instance_rotation_and_rollback() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;
        let dir = TempDir::new("spooky-cached-keychain");
        let cache = TempDir::new("spooky-cached-keychain-cache");
        let backend = Arc::new(TrackedSecretStore::new());
        let proxy_a = Arc::new(CachedSecretStoreProxy::new(Arc::clone(&backend)));
        let proxy_b = Arc::new(CachedSecretStoreProxy::new(Arc::clone(&backend)));

        let (renewer_a, mut entered_a) = ScriptedNotifyRenewer::paused();
        let renewer_a = Arc::new(renewer_a);
        let (renewer_b, _) = ScriptedNotifyRenewer::paused();

        let (_p_a, engine_a) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&proxy_a) as Arc<dyn SecretStorePort>,
            Arc::clone(&renewer_a) as Arc<dyn OAuthRenewer>,
            now,
        );
        let (_p_b, engine_b) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&proxy_b) as Arc<dyn SecretStorePort>,
            Arc::new(renewer_b),
            now,
        );

        let token_v1 = make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 10.0));
        let account = engine_a
            .save_oauth_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &token_v1,
            )
            .expect("A saves expiring v1");

        // 预热实例 A 与实例 B 各自的进程内缓存，使双方本地都持有旧令牌 `token_v1`。
        assert_eq!(
            proxy_a
                .password(&account.keychain_service(), &account.id)
                .as_deref(),
            Some(encode_oauth_token(&token_v1).expect("encode").as_str())
        );
        assert_eq!(
            proxy_b
                .password(&account.keychain_service(), &account.id)
                .as_deref(),
            Some(encode_oauth_token(&token_v1).expect("encode").as_str())
        );

        // 1. 实例 A 在刷新期间实例 B 轮换保存 `token_v2`，实例 A 即使缓存过 `token_v1` 且收到 `Unauthorized`，
        //    在写锁内失效缓存并重读真实钥匙串后也不会误标 `needs_reauthentication`，而是直接返回 `acc_v2`。
        let engine_a_task = Arc::clone(&engine_a);
        let acc_id = account.id.clone();
        let task_a = runtime::spawn(async move {
            engine_a_task
                .token_for_account(&acc_id, CancelToken::new())
                .await
        });

        let invocation_a = entered_a.recv().await.expect("A entered renewer");
        let token_v2 = make_oauth_token("acc_v2_from_b", Some("ref_v2_from_b"), None);
        engine_b
            .save_oauth_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &token_v2,
            )
            .expect("B rotates to v2");

        invocation_a.finish_with(Err(HostingError::Unauthorized("old-ref-used".to_owned())));
        assert_eq!(
            task_a.await.expect("join A"),
            Ok(Some("acc_v2_from_b".to_owned()))
        );
        assert!(
            !engine_b
                .account(&account.id)
                .expect("exists")
                .needs_reauthentication
        );

        // 2. 即使 B 仅改写了钥匙串但 A 随后进入写锁准备保存新 PAT 且遭遇磁盘锁失败触发回滚，
        //    `save_token_internal` 先失效本地缓存直读真实钥匙串 `v2`，绝不用 A 的旧缓存覆盖 B 的 `v2`。
        let token_v3 = make_oauth_token("acc_v3_from_b", Some("ref_v3_from_b"), None);
        let encoded_v3 = encode_oauth_token(&token_v3).expect("encode v3");
        proxy_b
            .set_password(&encoded_v3, &account.keychain_service(), &account.id)
            .expect("B writes v3 directly to shared keychain");

        block_storage_lock(dir.path());
        let rollback_err = engine_a
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_a_failed_write",
            )
            .expect_err("blocked lock must fail and rollback");
        assert_eq!(rollback_err, HostingAccountStoreError::StorageWriteFailed);
        unblock_storage_lock(dir.path());

        assert_eq!(
            backend
                .password(&account.keychain_service(), &account.id)
                .as_deref(),
            Some(encoded_v3.as_str())
        );
    });
}

#[test]
fn last_waiter_cancels_after_renew_returns_ok_preserves_rotated_refresh_token() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;
        let dir = TempDir::new("spooky-last-waiter-ok");
        let cache = TempDir::new("spooky-last-waiter-ok-cache");
        let real_persistence =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let intercepting = Arc::new(InterceptingPersistence::new(Arc::clone(&real_persistence)));
        let secrets = Arc::new(TrackedSecretStore::new());
        let (renewer, mut entered_rx) = ScriptedNotifyRenewer::paused();
        let renewer = Arc::new(renewer);
        let event_bus = Arc::new(EngineEventBus::new());
        let changed_notify = Arc::new(Notify::new());
        let changed_for_sink = Arc::clone(&changed_notify);
        let sub_id = event_bus.subscribe(Arc::new(move |event| {
            if matches!(event, CoreEngineEvent::HostingAccountsChanged) {
                changed_for_sink.notify_one();
            }
        }));

        let engine = Arc::new(HostingAccountsEngine::with_dependencies(
            Arc::clone(&intercepting) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::new(HostingRuntime::new().expect("rt")),
            Arc::clone(&renewer) as Arc<dyn OAuthRenewer>,
            Arc::new(move || now),
            Some(Arc::clone(&event_bus)),
        ));

        let account = engine
            .save_oauth_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 10.0)),
            )
            .expect("save expiring v1");
        changed_notify.notified().await;

        // 先将账号标为需要重认证并消费该次通知，确保随后轮换成功重置回 `false` 时必然触发事件通知。
        engine.mark_needs_reauthentication(&account.id);
        changed_notify.notified().await;

        let cancel_waiter = CancelToken::new();
        let engine_task = Arc::clone(&engine);
        let acc_id = account.id.clone();
        let cancel_clone = cancel_waiter.clone();
        let waiter_task =
            runtime::spawn(
                async move { engine_task.token_for_account(&acc_id, cancel_clone).await },
            );

        let invocation = entered_rx.recv().await.expect("renewer entered");

        // 武装持久化写回门闩：当 `renewer.renew()` 已返回 `Ok(new_token)` 但尚未写回钥匙串与磁盘时暂停。
        let (write_gate, write_done) = intercepting.arm_write_gate();
        let rotated_token = make_oauth_token("acc_rotated_v2", Some("ref_rotated_v2"), None);
        invocation.finish_with(Ok(rotated_token.clone()));
        write_gate.wait_entered();

        // 此时唯一的等待方取消退出，触发 `WaiterGuard::drop` 移除槽位并置位 `renewal_cancel`。
        cancel_waiter.cancel();
        assert_eq!(
            waiter_task.await.expect("join cancelled waiter"),
            Err(HostingError::Cancelled)
        );
        assert!(invocation.cancel.is_cancelled());

        // 放行 `run_renewal` 写回，并等待事件总线通知确认内存与钥匙串写回已全部提交。
        write_gate.release();
        write_done.notified().await;
        changed_notify.notified().await;
        event_bus.unsubscribe(sub_id);

        // 后续请求确认不再重复消费旧 `ref_v1`，直接返回新轮换的 `acc_rotated_v2`。
        let next_token = engine
            .token_for_account(&account.id, CancelToken::new())
            .await;
        assert_eq!(next_token, Ok(Some("acc_rotated_v2".to_owned())));
        assert_eq!(renewer.call_count(), 1);

        let stored = secrets
            .password(&account.keychain_service(), &account.id)
            .expect("rotated secret persisted");
        assert_eq!(
            decode_oauth_token(&stored).expect("decode rotated"),
            rotated_token
        );

        let disk_records = read_disk_account_records(dir.path()).expect("disk records");
        assert_eq!(
            disk_records[0].get("needsReauthentication"),
            Some(&serde_json::Value::Bool(false))
        );
        assert_eq!(
            disk_records[0]
                .get("credentialRevision")
                .and_then(|v| v.as_u64()),
            Some(2)
        );
    });
}

#[test]
fn last_waiter_cancels_after_unauthorized_and_write_failed_do_not_pollute_state() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;

        // 1. 当 `renew()` 返回 `Err(Unauthorized)` 后最后一个等待方取消退出，不得误标 `needs_reauthentication = true`。
        {
            let dir = TempDir::new("spooky-last-waiter-unauth");
            let cache = TempDir::new("spooky-last-waiter-unauth-cache");
            let real_persistence =
                FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
            let intercepting =
                Arc::new(InterceptingPersistence::new(Arc::clone(&real_persistence)));
            let secrets = Arc::new(TrackedSecretStore::new());
            let (renewer, mut entered_rx) = ScriptedNotifyRenewer::paused();
            let renewer = Arc::new(renewer);

            let engine = Arc::new(HostingAccountsEngine::with_dependencies(
                Arc::clone(&intercepting) as Arc<dyn PersistencePort>,
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(HostingRuntime::new().expect("rt")),
                Arc::clone(&renewer) as Arc<dyn OAuthRenewer>,
                Arc::new(move || now),
                None,
            ));

            let account = engine
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 10.0)),
                )
                .expect("save v1");

            let cancel_waiter = CancelToken::new();
            let engine_task = Arc::clone(&engine);
            let acc_id = account.id.clone();
            let cancel_clone = cancel_waiter.clone();
            let waiter_task = runtime::spawn(async move {
                engine_task.token_for_account(&acc_id, cancel_clone).await
            });

            let invocation = entered_rx.recv().await.expect("renewer entered");
            let (write_gate, write_done) = intercepting.arm_write_gate();
            invocation.finish_with(Err(HostingError::Unauthorized("late-unauth".to_owned())));
            write_gate.wait_entered();

            cancel_waiter.cancel();
            assert_eq!(
                waiter_task.await.expect("join cancelled waiter"),
                Err(HostingError::Cancelled)
            );
            write_gate.release();
            write_done.notified().await;

            // 确认磁盘和内存均未误标 `needs_reauthentication = true`（下一轮真实请求可重新尝试续期）。
            renewer.push_immediate_outcome(Ok(make_oauth_token("acc_recovered", None, None)));
            let recovered = engine
                .token_for_account(&account.id, CancelToken::new())
                .await;
            assert_eq!(recovered, Ok(Some("acc_recovered".to_owned())));
        }

        // 2. 当持久化返回 `DataUpdateStatus::WriteFailed` 时，不得将未落盘的 `needs_reauthentication = true`
        //    或未落盘的 `credential_revision` 同步污染进内存状态。
        {
            let dir = TempDir::new("spooky-write-failed-memory-clean");
            let cache = TempDir::new("spooky-write-failed-memory-clean-cache");
            let real_persistence =
                FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
            let intercepting =
                Arc::new(InterceptingPersistence::new(Arc::clone(&real_persistence)));
            let secrets = Arc::new(TrackedSecretStore::new());
            let (renewer, mut entered_rx) = ScriptedNotifyRenewer::paused();
            let renewer = Arc::new(renewer);

            let engine = Arc::new(HostingAccountsEngine::with_dependencies(
                Arc::clone(&intercepting) as Arc<dyn PersistencePort>,
                Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
                Arc::new(HostingRuntime::new().expect("rt")),
                Arc::clone(&renewer) as Arc<dyn OAuthRenewer>,
                Arc::new(move || now),
                None,
            ));

            let account = engine
                .save_oauth_token(
                    &test_user("octocat"),
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &make_oauth_token("acc_v1", Some("ref_v1"), Some(now + 10.0)),
                )
                .expect("save v1");

            intercepting
                .force_write_failed
                .store(true, Ordering::SeqCst);

            let engine_task = Arc::clone(&engine);
            let acc_id = account.id.clone();
            let task = runtime::spawn(async move {
                engine_task
                    .token_for_account(&acc_id, CancelToken::new())
                    .await
            });

            let invocation = entered_rx.recv().await.expect("renewer entered");
            invocation.finish_with(Err(HostingError::Unauthorized("revoked".to_owned())));
            assert_eq!(
                task.await.expect("join"),
                Err(HostingError::Unauthorized("revoked".to_owned()))
            );

            assert!(
                !engine
                    .account(&account.id)
                    .expect("exists")
                    .needs_reauthentication,
                "WriteFailed must not pollute in-memory needs_reauthentication"
            );
        }
    });
}

#[test]
fn pat_to_oauth_switch_mid_read_does_not_leak_raw_json_and_credentials_sync_across_instances() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;
        let dir = TempDir::new("spooky-pat-to-oauth-creds-sync");
        let cache = TempDir::new("spooky-pat-to-oauth-creds-sync-cache");
        let backend = Arc::new(TrackedSecretStore::new());
        let proxy_a = Arc::new(CachedSecretStoreProxy::new(Arc::clone(&backend)));
        let proxy_b = Arc::new(CachedSecretStoreProxy::new(Arc::clone(&backend)));

        let (renewer_a, _) = ScriptedNotifyRenewer::paused();
        let (renewer_b, _) = ScriptedNotifyRenewer::paused();

        let (p_a, engine_a) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&proxy_a) as Arc<dyn SecretStorePort>,
            Arc::new(renewer_a),
            now,
        );
        let (_p_b, engine_b) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&proxy_b) as Arc<dyn SecretStorePort>,
            Arc::new(renewer_b),
            now,
        );

        let account = engine_a
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_initial_pat",
            )
            .expect("save PAT");

        // 1. 实例 A 在读钥匙串的瞬间停下，实例 B 将账号从 PAT 切换为 OAuth 并写入含 `refreshToken` 的 JSON；
        //    放行 A 后，`read_and_validate_secret` 读后复核持久化发现代次变化，绝不泄露原始 JSON 字符串！
        proxy_a.invalidate_cached_password(&account.keychain_service(), &account.id);
        let read_gate = proxy_a.arm_read_gate();

        let engine_a_task = Arc::clone(&engine_a);
        let acc_id = account.id.clone();
        let task_a = runtime::spawn(async move {
            engine_a_task
                .token_for_account(&acc_id, CancelToken::new())
                .await
        });

        read_gate.wait_entered();
        let oauth_token = make_oauth_token("acc_real_access_only", Some("ref_secret_json"), None);
        engine_b
            .save_oauth_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &oauth_token,
            )
            .expect("B switches PAT -> OAuth");
        read_gate.release();

        let returned = task_a.await.expect("join A");
        assert_eq!(returned, Ok(Some("acc_real_access_only".to_owned())));

        // 2. 实例 A 标记账号被 Git 拒签，随后实例 B 跨实例重登新 PAT，实例 A 的 `AccountGitCredentialsEngine`
        //    自动同步清理 `git_rejected_accounts` 并应答新令牌。
        let creds_a = Arc::new(AccountGitCredentialsEngine::new(
            Arc::clone(&engine_a),
            Arc::clone(&p_a) as Arc<dyn PersistencePort>,
            None,
        ));
        let remote_url = "https://github.com/octocat/spooky.git";

        engine_a.mark_git_token_rejected(&account.id);
        assert!(engine_a.is_git_token_rejected(&account.id));
        assert_eq!(
            creds_a
                .respond("get", Some(remote_url), "fetch", CancelToken::new())
                .await,
            None
        );

        engine_b
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_relogged_by_b",
            )
            .expect("B relogs account");

        assert!(!engine_a.is_git_token_rejected(&account.id));
        assert_eq!(
            creds_a
                .respond("get", Some(remote_url), "fetch", CancelToken::new())
                .await
                .as_deref(),
            Some("username=octocat\npassword=ghp_relogged_by_b\n")
        );

        // 3. 实例 B 在磁盘将账号标为 `needs_reauthentication = true` 后，即使未手动调 `engine_a.reload()`，
        //    `creds_a.respond("get", ...)` 也必须立即拦截并返回 `None`。
        engine_b.mark_needs_reauthentication(&account.id);
        assert_eq!(
            creds_a
                .respond("get", Some(remote_url), "fetch", CancelToken::new())
                .await,
            None
        );
    });
}

/// 构造带共享文件持久化、`StubAuthTransport` 抓包传输与独立 `CachedSecretStoreProxy` 的测试引擎。
fn open_capturing_account_engine(
    support_dir: &Path,
    caches_dir: &Path,
    secrets: Arc<dyn SecretStorePort>,
    captured_auth_headers: Arc<Mutex<Vec<String>>>,
) -> (Arc<FilePersistence>, Arc<HostingAccountsEngine>) {
    let persistence = FilePersistence::new(support_dir.to_path_buf(), caches_dir.to_path_buf());

    let transport = Arc::new(StubAuthTransport::new(move |req| {
        if let Some((_, value)) = req
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        {
            captured_auth_headers
                .lock()
                .expect("headers lock")
                .push(value.clone());
        }

        Ok(HttpResponse::new(
            200,
            Vec::new(),
            br#"{"login":"octocat","name":"Octo"}"#.to_vec(),
        ))
    }));

    let (renewer, _) = ScriptedNotifyRenewer::paused();
    let runtime = Arc::new(HostingRuntime::with_transport(transport));
    let engine = Arc::new(HostingAccountsEngine::with_dependencies(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        secrets,
        runtime,
        Arc::new(renewer),
        Arc::new(|| 1_700_000_000.0),
        None,
    ));

    (persistence, engine)
}

#[test]
fn client_for_account_tracks_pat_rotation_and_switch_without_leaking_oauth_json() {
    runtime::runtime().block_on(async {
        let dir = TempDir::new("spooky-client-pat-dynamic");
        let cache = TempDir::new("spooky-client-pat-dynamic-cache");
        let shared_backing = Arc::new(TrackedSecretStore::new());
        let proxy_a = Arc::new(CachedSecretStoreProxy::new(Arc::clone(&shared_backing)));
        let proxy_b = Arc::new(CachedSecretStoreProxy::new(Arc::clone(&shared_backing)));
        let captured_headers = Arc::new(Mutex::new(Vec::new()));

        let (_p_a, engine_a) = open_capturing_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&proxy_a) as Arc<dyn SecretStorePort>,
            Arc::clone(&captured_headers),
        );
        let (_p_b, engine_b) = open_capturing_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&proxy_b) as Arc<dyn SecretStorePort>,
            Arc::clone(&captured_headers),
        );

        let account = engine_a
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_initial_v1",
            )
            .expect("save initial PAT");

        // 1. 获取一次 `HostingClient` 后，跨实例轮换 PAT 时复用同一 client 仍能动态拿到最新令牌。
        let client = engine_a
            .client_for_account(&account.id)
            .expect("create dynamic PAT client");
        client
            .current_user(CancelToken::new())
            .await
            .expect("initial user request");

        engine_b
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_rotated_v2",
            )
            .expect("B rotates PAT");
        client
            .current_user(CancelToken::new())
            .await
            .expect("rotated PAT request");

        // 2. B 将账号切换为 OAuth 后，A 复用的同一 client 绝不能把含 `refreshToken` 的原始 JSON 发到请求头。
        let oauth_token =
            make_oauth_token("acc_switched_access", Some("ref_never_leak_header"), None);
        engine_b
            .save_oauth_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &oauth_token,
            )
            .expect("B switches PAT -> OAuth");
        client
            .current_user(CancelToken::new())
            .await
            .expect("switched OAuth request");

        let headers = captured_headers.lock().expect("headers lock").clone();
        assert_eq!(
            headers,
            vec![
                "Bearer ghp_initial_v1".to_owned(),
                "Bearer ghp_rotated_v2".to_owned(),
                "Bearer acc_switched_access".to_owned(),
            ]
        );
        assert!(headers.iter().all(|h| !h.contains("ref_never_leak_header")));
    });
}

#[test]
fn stale_pat_disk_metadata_with_oauth_json_in_keychain_never_leaks_raw_json() {
    runtime::runtime().block_on(async {
        let dir = TempDir::new("spooky-pat-oauth-json-guard");
        let cache = TempDir::new("spooky-pat-oauth-json-guard-cache");
        let shared_backing = Arc::new(TrackedSecretStore::new());
        let proxy = Arc::new(CachedSecretStoreProxy::new(Arc::clone(&shared_backing)));
        let (renewer, _) = ScriptedNotifyRenewer::paused();

        let (p_a, engine_a) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&proxy) as Arc<dyn SecretStorePort>,
            Arc::new(renewer),
            1_700_000_000.0,
        );

        let account = engine_a
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "ghp_before_oauth",
            )
            .expect("save PAT");

        // 模拟另一实例已先写入 OAuth JSON 到钥匙串、但尚未完成 `hosting-accounts.json` 原子重命名的微秒窗口。
        let encoded_oauth = encode_oauth_token(&make_oauth_token(
            "acc_window",
            Some("ref_must_not_leak"),
            Some(1_800_000_000.0),
        ))
        .expect("encode oauth");
        shared_backing
            .set_password(&encoded_oauth, &account.keychain_service(), &account.id)
            .expect("overwrite backing secret with OAuth JSON");
        proxy.invalidate_cached_password(&account.keychain_service(), &account.id);

        assert_eq!(
            engine_a
                .token_for_account(&account.id, CancelToken::new())
                .await,
            Ok(None)
        );
        assert!(engine_a.client_for_account(&account.id).is_none());

        let creds = AccountGitCredentialsEngine::new(
            Arc::clone(&engine_a),
            Arc::clone(&p_a) as Arc<dyn PersistencePort>,
            None,
        );
        assert_eq!(
            creds
                .respond(
                    "get",
                    Some("https://github.com/octocat/spooky.git"),
                    "fetch",
                    CancelToken::new(),
                )
                .await,
            None
        );
    });
}

#[test]
fn save_token_replacing_account_immediately_cancels_inflight_renewal_token() {
    runtime::runtime().block_on(async {
        let now = 1_700_000_000.0;
        let dir = TempDir::new("spooky-save-cancels-renewal");
        let cache = TempDir::new("spooky-save-cancels-renewal-cache");
        let secrets = Arc::new(TrackedSecretStore::new());
        let (renewer, mut entered_rx) = ScriptedNotifyRenewer::paused();
        let renewer = Arc::new(renewer);

        let (_p, engine) = open_shared_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::clone(&renewer) as Arc<dyn OAuthRenewer>,
            now,
        );

        let account = engine
            .save_oauth_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &make_oauth_token("acc_expiring_v1", Some("ref_v1"), Some(now + 10.0)),
            )
            .expect("save expiring v1");

        let engine_task = Arc::clone(&engine);
        let acc_id = account.id.clone();
        let waiter_task = runtime::spawn(async move {
            engine_task
                .token_for_account(&acc_id, CancelToken::new())
                .await
        });

        let invocation = entered_rx.recv().await.expect("renewal entered");
        assert!(
            !invocation.cancel.is_cancelled(),
            "in-flight renewal must start uncancelled"
        );

        // 保存新令牌替换同一账号时，在途续期槽的 `CancelToken` 必须被立即取消。
        engine
            .save_oauth_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &make_oauth_token("acc_fresh_v2", Some("ref_v2"), None),
            )
            .expect("save fresh v2");

        assert!(
            invocation.cancel.is_cancelled(),
            "saving a replacement token must immediately cancel the in-flight renewal token"
        );

        // 放行被取消的旧续期：未取消的调用方仍应平滑拿到新保存的 `acc_fresh_v2`。
        invocation.finish_with(Err(HostingError::Cancelled));
        assert_eq!(
            waiter_task.await.expect("join waiter"),
            Ok(Some("acc_fresh_v2".to_owned()))
        );
    });
}
