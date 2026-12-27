//! 托管账号凭据回滚竞态、跨进程存储锁边界、读取故障保护与损坏载荷反馈测试。

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::hosting::{
    HostingAuthentication, HostingError, HostingInstance, HostingRuntime, HostingUser, OAuthToken,
};
use crate::runtime::{self, CancelToken};

use super::file_persistence::FilePersistence;
use super::file_persistence::wire::{
    STORAGE_LOCK_FILE_NAME, STORAGE_SCHEMA_VERSION, StorageBucket,
};
use super::hosting_accounts::{
    HostingAccountStoreError, HostingAccountsEngine, OAuthRenewer, decode_oauth_token,
    encode_oauth_token,
};
use super::ports::{InMemorySecretStore, PersistencePort, SecretStoreError, SecretStorePort};
use super::wire::generate_uuid_v4_upper;

/// 跨进程账号锁探针子进程的模式环境变量名。
const ACCOUNT_LOCK_WORKER_ENV: &str = "SPOOKY_ACCOUNT_LOCK_WORKER_MODE";

/// 跨进程账号锁探针子进程使用的应用数据目录环境变量名。
const ACCOUNT_LOCK_DIR_ENV: &str = "SPOOKY_ACCOUNT_LOCK_WORKER_DIR";

/// 跨进程账号锁探针子进程使用的缓存目录环境变量名。
const ACCOUNT_LOCK_CACHE_ENV: &str = "SPOOKY_ACCOUNT_LOCK_WORKER_CACHE";

/// 测试结束后自动清理的隔离临时目录，并在析构前恢复可写权限。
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

/// 进程内同步门闩：支持无延时拦截后台线程直至测试协调线程放行。
struct SyncGate {
    /// 门闩状态：`(是否已抵达断点, 是否已放行)`。
    state: Mutex<(bool, bool)>,

    /// 唤醒协调方与被拦截方的条件变量。
    cv: Condvar,
}

impl SyncGate {
    /// 创建尚未触发的同步门闩。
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

/// 多实例共享的模拟真实钥匙串后端，记录存活键与完整写入轨迹。
struct SharedKeychainBackend {
    /// 底层内存凭据存储。
    inner: InMemorySecretStore,

    /// 当前仍存活的 `(service, account)` 键集合。
    live_keys: Mutex<BTreeSet<(String, String)>>,

    /// 历史成功写入过的凭据值顺序记录。
    written_passwords: Mutex<Vec<String>>,
}

impl SharedKeychainBackend {
    /// 创建空白共享钥匙串后端。
    fn new() -> Self {
        Self {
            inner: InMemorySecretStore::new(),
            live_keys: Mutex::new(BTreeSet::new()),
            written_passwords: Mutex::new(Vec::new()),
        }
    }

    /// 读取后端真实保存的凭据值。
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.inner.password(service, account)
    }

    /// 写入后端真实凭据并记录存活键与写入历史。
    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        self.inner.set_password(password, service, account)?;
        self.live_keys
            .lock()
            .expect("live keys lock poisoned")
            .insert((service.to_owned(), account.to_owned()));
        self.written_passwords
            .lock()
            .expect("written passwords lock poisoned")
            .push(password.to_owned());
        Ok(())
    }

    /// 从后端移除指定凭据。
    fn remove_password(&self, service: &str, account: &str) {
        self.inner.remove_password(service, account);
        self.live_keys
            .lock()
            .expect("live keys lock poisoned")
            .remove(&(service.to_owned(), account.to_owned()));
    }

    /// 返回当前仍保存在后端的存活键集合。
    fn live_keys(&self) -> BTreeSet<(String, String)> {
        self.live_keys
            .lock()
            .expect("live keys lock poisoned")
            .clone()
    }

    /// 返回所有成功写入过的凭据值列表。
    fn written_passwords(&self) -> Vec<String> {
        self.written_passwords
            .lock()
            .expect("written passwords lock poisoned")
            .clone()
    }
}

/// 跨平台落盘失败故障注入时保存的原分桶文件备份，供协调方在恢复阶段无损还原。
struct BlockedBucketBackup {
    /// 被占位目录替换的目标分桶文件路径。
    path: PathBuf,

    /// 替换前目标分桶文件的原始字节；原本不存在时为 `None`。
    original_bytes: Option<Vec<u8>>,
}

/// 模拟每实例独立缓存的可控钥匙串代理：支持按调用次序触发跨平台文件级阻断、拦截回滚与注入瞬时读取故障。
struct GatedCachedSecretStore {
    /// 共享的底层真实钥匙串后端。
    backend: Arc<SharedKeychainBackend>,

    /// 实例私有读取缓存。
    cache: Mutex<HashMap<(String, String), Option<String>>>,

    /// 在第 1 次 `set_password` 成功后用非空占位目录替换以制造落盘失败的分桶文件路径。
    block_bucket_after_first_set: Mutex<Option<PathBuf>>,

    /// 占位目录注入前保存的原分桶文件备份，用于测试恢复阶段无损写回。
    blocked_bucket_backup: Mutex<Option<BlockedBucketBackup>>,

    /// 第 1 次之后触发回滚 `set_password` 时暂停等待的同步门闩。
    rollback_set_gate: Mutex<Option<Arc<SyncGate>>>,

    /// 已触发 `set_password` 的累计次数（受控启用后开始计数）。
    armed_set_calls: AtomicUsize,

    /// 是否已武装 “首次写入制造落盘失败 + 二次回滚拦截”。
    armed_rollback_trap: AtomicBool,

    /// 下一次 `password()` 调用是否模拟瞬时读取故障。
    fail_next_read: AtomicBool,

    /// 非空时，第 1 次之后触发回滚 `set_password` 将返回该错误。
    fail_rollback_set_error: Mutex<Option<SecretStoreError>>,

    /// 非空时，下一次 `try_remove_password` 将返回该错误。
    fail_next_remove_error: Mutex<Option<SecretStoreError>>,

    /// 可选一次性 `try_remove_password` 回调钩子（用于断言调用时 `.storage.lock` 持有状态）。
    on_remove_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl GatedCachedSecretStore {
    /// 构造共享后端但隔离进程内缓存的钥匙串代理。
    fn new(backend: Arc<SharedKeychainBackend>) -> Self {
        Self {
            backend,
            cache: Mutex::new(HashMap::new()),
            block_bucket_after_first_set: Mutex::new(None),
            blocked_bucket_backup: Mutex::new(None),
            rollback_set_gate: Mutex::new(None),
            armed_set_calls: AtomicUsize::new(0),
            armed_rollback_trap: AtomicBool::new(false),
            fail_next_read: AtomicBool::new(false),
            fail_rollback_set_error: Mutex::new(None),
            fail_next_remove_error: Mutex::new(None),
            on_remove_hook: Mutex::new(None),
        }
    }

    /// 武装故障陷阱：下一次 `set_password` 写入成功后将 `hosting-accounts.json` 替换为非空占位目录以制造跨平台落盘失败，
    /// 随后回滚 `set_password` 在返回前暂停于返回的门闩。
    fn arm_disk_failure_and_rollback_gate(&self, support_dir: &Path) -> Arc<SyncGate> {
        let gate = Arc::new(SyncGate::new());
        *self
            .block_bucket_after_first_set
            .lock()
            .expect("block bucket path lock poisoned") =
            Some(support_dir.join(StorageBucket::HostingAccounts.file_name()));
        *self
            .blocked_bucket_backup
            .lock()
            .expect("blocked bucket backup lock poisoned") = None;
        *self
            .rollback_set_gate
            .lock()
            .expect("rollback gate lock poisoned") = Some(Arc::clone(&gate));
        *self
            .fail_rollback_set_error
            .lock()
            .expect("fail rollback set lock poisoned") = None;
        self.armed_set_calls.store(0, Ordering::SeqCst);
        self.armed_rollback_trap.store(true, Ordering::SeqCst);
        gate
    }

    /// 武装下一次 `set_password` 写入成功后用非空占位目录替换 `hosting-accounts.json`（不暂停回滚）。
    fn arm_disk_failure_only(&self, support_dir: &Path) {
        *self
            .block_bucket_after_first_set
            .lock()
            .expect("block bucket path lock poisoned") =
            Some(support_dir.join(StorageBucket::HostingAccounts.file_name()));
        *self
            .blocked_bucket_backup
            .lock()
            .expect("blocked bucket backup lock poisoned") = None;
        *self
            .rollback_set_gate
            .lock()
            .expect("rollback gate lock poisoned") = None;
        *self
            .fail_rollback_set_error
            .lock()
            .expect("fail rollback set lock poisoned") = None;
        self.armed_set_calls.store(0, Ordering::SeqCst);
        self.armed_rollback_trap.store(true, Ordering::SeqCst);
    }

    /// 移除故障注入创建的非空占位目录，并将原分桶文件字节无损写回磁盘（未触发注入时为空操作）。
    fn restore_blocked_bucket_file(&self) {
        let Some(backup) = self
            .blocked_bucket_backup
            .lock()
            .expect("blocked bucket backup lock poisoned")
            .take()
        else {
            return;
        };

        if backup.path.is_dir() {
            fs::remove_dir_all(&backup.path)
                .expect("remove blocker directory at accounts bucket path");
        }

        if let Some(bytes) = backup.original_bytes {
            fs::write(&backup.path, bytes).expect("restore original accounts bucket bytes");
        }
    }

    /// 武装下一次回滚 `set_password` 失败并返回指定错误。
    fn arm_rollback_set_failure(&self, error: SecretStoreError) {
        *self
            .fail_rollback_set_error
            .lock()
            .expect("fail rollback set lock poisoned") = Some(error);
    }

    /// 武装下一次 `try_remove_password` 失败并返回指定错误。
    fn arm_next_remove_failure(&self, error: SecretStoreError) {
        *self
            .fail_next_remove_error
            .lock()
            .expect("fail next remove lock poisoned") = Some(error);
    }

    /// 安装一次性 `try_remove_password` 钩子。
    fn set_on_remove_hook(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self
            .on_remove_hook
            .lock()
            .expect("on remove hook lock poisoned") = Some(Box::new(hook));
    }

    /// 查询进程内本地缓存是否仍缓存了指定键。
    fn has_cached_entry(&self, service: &str, account: &str) -> bool {
        self.cache
            .lock()
            .expect("secret cache lock poisoned")
            .contains_key(&(service.to_owned(), account.to_owned()))
    }

    /// 武装下一次 `password()` 读取模拟钥匙串瞬时错误。
    fn arm_transient_read_failure(&self) {
        self.fail_next_read.store(true, Ordering::SeqCst);
    }
}

impl SecretStorePort for GatedCachedSecretStore {
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.read_password(service, account).ok().flatten()
    }

    fn read_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        if self.fail_next_read.swap(false, Ordering::SeqCst) {
            return Err(SecretStoreError::Exit(1));
        }

        let key = (service.to_owned(), account.to_owned());

        if let Some(cached) = self
            .cache
            .lock()
            .expect("secret cache lock poisoned")
            .get(&key)
            .cloned()
        {
            return Ok(cached);
        }

        let real = self.backend.password(service, account);
        self.cache
            .lock()
            .expect("secret cache lock poisoned")
            .insert(key, real.clone());
        Ok(real)
    }

    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        let mut trap_call_index = None;

        if self.armed_rollback_trap.load(Ordering::SeqCst) {
            let idx = self.armed_set_calls.fetch_add(1, Ordering::SeqCst);
            trap_call_index = Some(idx);

            if idx == 1 {
                if let Some(gate) = self
                    .rollback_set_gate
                    .lock()
                    .expect("rollback gate lock poisoned")
                    .take()
                {
                    gate.arrive_and_wait();
                }

                if let Some(err) = self
                    .fail_rollback_set_error
                    .lock()
                    .expect("fail rollback set lock poisoned")
                    .take()
                {
                    return Err(err);
                }
            }
        }

        self.backend.set_password(password, service, account)?;

        self.cache
            .lock()
            .expect("secret cache lock poisoned")
            .insert(
                (service.to_owned(), account.to_owned()),
                Some(password.to_owned()),
            );

        if trap_call_index == Some(0)
            && let Some(bucket_path) = self
                .block_bucket_after_first_set
                .lock()
                .expect("block bucket path lock poisoned")
                .take()
        {
            let original_bytes = match fs::read(&bucket_path) {
                Ok(bytes) => Some(bytes),

                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,

                Err(err) => panic!("read original accounts bucket before blocking: {err:?}"),
            };

            if original_bytes.is_some() {
                fs::remove_file(&bucket_path)
                    .expect("remove accounts bucket file before creating blocker dir");
            }

            // 用非空目录占住目标路径，使随后的原子重命名在 Unix 与 Windows 上都确定性失败。
            fs::create_dir_all(&bucket_path).expect("create blocker dir at accounts bucket path");
            fs::write(bucket_path.join("blocker"), b"blocked")
                .expect("write marker file inside accounts blocker dir");

            *self
                .blocked_bucket_backup
                .lock()
                .expect("blocked bucket backup lock poisoned") = Some(BlockedBucketBackup {
                path: bucket_path,
                original_bytes,
            });
        }

        Ok(())
    }

    fn remove_password(&self, service: &str, account: &str) {
        let _ = self.try_remove_password(service, account);
    }

    fn try_remove_password(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        if let Some(hook) = self
            .on_remove_hook
            .lock()
            .expect("on remove hook lock poisoned")
            .take()
        {
            hook();
        }

        if let Some(err) = self
            .fail_next_remove_error
            .lock()
            .expect("fail next remove lock poisoned")
            .take()
        {
            return Err(err);
        }

        self.backend.remove_password(service, account);
        self.cache
            .lock()
            .expect("secret cache lock poisoned")
            .insert((service.to_owned(), account.to_owned()), None);
        Ok(())
    }

    fn move_items(&self, _source_service: &str, _destination_service: &str) {
        self.cache
            .lock()
            .expect("secret cache lock poisoned")
            .clear();
    }

    fn invalidate_cached_password(&self, service: &str, account: &str) {
        self.cache
            .lock()
            .expect("secret cache lock poisoned")
            .remove(&(service.to_owned(), account.to_owned()));
    }
}

/// 固定返回指定轮换 OAuth 令牌的模拟续期器。
struct FixedOAuthRenewer {
    /// 续期成功时返回的新令牌。
    next_token: OAuthToken,
}

impl OAuthRenewer for FixedOAuthRenewer {
    fn renew(
        &self,
        _instance: HostingInstance,
        _refresh_token: String,
        _cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>> {
        let token = self.next_token.clone();
        Box::pin(async move { Ok(token) })
    }
}

/// 构造测试用托管用户信息。
fn test_user(username: &str) -> HostingUser {
    HostingUser {
        username: username.to_owned(),
        name: Some(format!("Display {username}")),
        avatar_url: None,
    }
}

/// 构造共享同一持久化目录与模拟钥匙串的独立 `HostingAccountsEngine` 实例。
fn open_account_engine(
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

/// 构造不会主动触发的空 OAuth 续期器。
fn noop_renewer() -> Arc<dyn OAuthRenewer> {
    Arc::new(FixedOAuthRenewer {
        next_token: OAuthToken {
            access_token: "unused-access".to_owned(),
            refresh_token: None,
            expires_at_epoch_secs: None,
        },
    })
}

/// 非阻塞探测 `.storage.lock` 当前是否处于被其他锁持有者占用状态。
fn is_storage_lock_held(support_dir: &Path) -> bool {
    let lock_path = support_dir.join(STORAGE_LOCK_FILE_NAME);
    let file: File = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open storage lock file for probe");

    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }

        Err(TryLockError::WouldBlock) => true,

        Err(err) => panic!("unexpected try_lock error: {err:?}"),
    }
}

/// 执行 “A 落盘失败暂停于回滚入口 → B 并发重登写入 `b_token` → A 放行回滚” 的交错场景。
fn run_concurrent_relogin_rollback_case(b_token: &str) {
    let dir = TempDir::new("spooky-acc-rollback-relogin");
    let cache = TempDir::new("spooky-acc-rollback-relogin-cache");
    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets_a = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
    let secrets_b = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

    let (_, engine_a) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_a) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );
    let (_, engine_b) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_b) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let user = test_user("octocat");
    let instance = HostingInstance::github();

    // 预置初始账号与初始令牌。
    let initial = engine_a
        .save_token(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            "tok-initial",
        )
        .expect("seed initial account");
    let service = initial.keychain_service();

    // 武装实例 A：写入 `tok-a-failed` 后用非空占位目录阻塞落盘，并在回滚写入旧值前暂停。
    let rollback_gate = secrets_a.arm_disk_failure_and_rollback_gate(dir.path());

    let engine_a_thread = Arc::clone(&engine_a);
    let user_a = user.clone();
    let instance_a = instance.clone();
    let thread_a = thread::spawn(move || {
        engine_a_thread.save_token(
            &user_a,
            &instance_a,
            HostingAuthentication::PersonalAccessToken,
            "tok-a-failed",
        )
    });

    rollback_gate.wait_entered();
    secrets_a.restore_blocked_bucket_file();

    // 若 A 在回滚前已释放目录锁，则 B 在 A 放行前完成重登；若 A 仍持有目录锁，则并发启动 B 并放行 A 避免死锁。
    let b_result = if is_storage_lock_held(dir.path()) {
        let engine_b_thread = Arc::clone(&engine_b);
        let user_b = user.clone();
        let instance_b = instance.clone();
        let b_token_owned = b_token.to_owned();
        let thread_b = thread::spawn(move || {
            engine_b_thread.save_token(
                &user_b,
                &instance_b,
                HostingAuthentication::PersonalAccessToken,
                &b_token_owned,
            )
        });

        rollback_gate.release();
        let result_a = thread_a.join().expect("join thread A");
        assert!(
            result_a.is_err(),
            "A save must fail when metadata write fails"
        );
        thread_b.join().expect("join thread B")
    } else {
        let result_b = engine_b.save_token(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            b_token,
        );

        rollback_gate.release();
        let result_a = thread_a.join().expect("join thread A");
        assert!(
            result_a.is_err(),
            "A save must fail when metadata write fails"
        );
        result_b
    };

    let saved_b = b_result.expect("B concurrent relogin must succeed");
    assert_eq!(saved_b.id, initial.id);

    // 核对真实钥匙串后端、实例 B 与全新重启实例 C 均一致保留 B 写入的令牌，绝不被 A 的旧令牌覆盖。
    assert_eq!(
        backend.password(&service, &saved_b.id).as_deref(),
        Some(b_token),
        "shared keychain must retain B's valid token after A's rollback (b_token={b_token})"
    );
    assert_eq!(
        secrets_b.password(&service, &saved_b.id).as_deref(),
        Some(b_token)
    );

    let secrets_c = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
    let (_, engine_c) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_c) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );
    let items_c = engine_c.items();
    assert_eq!(items_c.len(), 1);
    assert_eq!(items_c[0].id, saved_b.id);
    assert_eq!(items_c[0].username, "octocat");
    assert_eq!(
        secrets_c.password(&service, &saved_b.id).as_deref(),
        Some(b_token)
    );
}

#[test]
fn rollback_after_metadata_write_failure_does_not_overwrite_concurrent_relogin() {
    // 1. 常规重登覆盖场景：B 写入与 A 不同的新令牌。
    run_concurrent_relogin_rollback_case("tok-b-valid");

    // 2. 同令牌文本 ABA 场景：B 写入的新令牌与 A 此前尝试写入但落盘失败的令牌文本完全相同。
    run_concurrent_relogin_rollback_case("tok-a-failed");
}

#[test]
fn rollback_after_metadata_write_failure_does_not_resurrect_concurrently_removed_account() {
    let dir = TempDir::new("spooky-acc-rollback-remove");
    let cache = TempDir::new("spooky-acc-rollback-remove-cache");
    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets_a = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
    let secrets_b = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

    let (_, engine_a) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_a) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );
    let (_, engine_b) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_b) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let user = test_user("octocat");
    let instance = HostingInstance::github();
    let initial = engine_a
        .save_token(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            "tok-initial",
        )
        .expect("seed initial account");
    let service = initial.keychain_service();

    let rollback_gate = secrets_a.arm_disk_failure_and_rollback_gate(dir.path());

    let engine_a_thread = Arc::clone(&engine_a);
    let user_a = user.clone();
    let instance_a = instance.clone();
    let thread_a = thread::spawn(move || {
        engine_a_thread.save_token(
            &user_a,
            &instance_a,
            HostingAuthentication::PersonalAccessToken,
            "tok-a-failed",
        )
    });

    rollback_gate.wait_entered();
    secrets_a.restore_blocked_bucket_file();

    if is_storage_lock_held(dir.path()) {
        let engine_b_thread = Arc::clone(&engine_b);
        let id_to_remove = initial.id.clone();
        let thread_b = thread::spawn(move || {
            let _ = engine_b_thread.remove(&id_to_remove);
        });

        rollback_gate.release();
        let result_a = thread_a.join().expect("join thread A");
        assert!(result_a.is_err());
        thread_b.join().expect("join thread B");
    } else {
        let _ = engine_b.remove(&initial.id);
        rollback_gate.release();
        let result_a = thread_a.join().expect("join thread A");
        assert!(result_a.is_err());
    }

    assert_eq!(
        backend.password(&service, &initial.id),
        None,
        "rollback must not resurrect credential of concurrently removed account"
    );
    assert!(backend.live_keys().is_empty());

    let secrets_c = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
    let (_, engine_c) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_c) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );
    assert!(engine_c.items().is_empty());
}

#[test]
fn rollback_after_metadata_write_failure_does_not_overwrite_concurrent_oauth_renewal() {
    let dir = TempDir::new("spooky-acc-rollback-oauth");
    let cache = TempDir::new("spooky-acc-rollback-oauth-cache");
    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets_a = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
    let secrets_b = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

    let rotated_token = OAuthToken {
        access_token: "b-rotated-access".to_owned(),
        refresh_token: Some("b-rotated-refresh".to_owned()),
        expires_at_epoch_secs: Some(9_000.0),
    };

    let (_, engine_a) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_a) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        2_000.0,
    );
    let (_, engine_b) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_b) as Arc<dyn SecretStorePort>,
        Arc::new(FixedOAuthRenewer {
            next_token: rotated_token.clone(),
        }),
        2_000.0,
    );

    let user = test_user("octocat");
    let instance = HostingInstance::github();
    let initial_oauth = OAuthToken {
        access_token: "initial-expired-access".to_owned(),
        refresh_token: Some("initial-refresh".to_owned()),
        expires_at_epoch_secs: Some(1_000.0),
    };

    let initial = engine_a
        .save_oauth_token(
            &user,
            &instance,
            HostingAuthentication::OAuth,
            &initial_oauth,
        )
        .expect("seed initial oauth account");
    let service = initial.keychain_service();

    let failed_oauth = OAuthToken {
        access_token: "a-failed-access".to_owned(),
        refresh_token: Some("initial-refresh".to_owned()),
        expires_at_epoch_secs: Some(1_000.0),
    };
    let failed_encoded = encode_oauth_token(&failed_oauth).expect("encode failed oauth token");

    let rollback_gate = secrets_a.arm_disk_failure_and_rollback_gate(dir.path());

    let engine_a_thread = Arc::clone(&engine_a);
    let user_a = user.clone();
    let instance_a = instance.clone();
    let thread_a = thread::spawn(move || {
        engine_a_thread.save_token(
            &user_a,
            &instance_a,
            HostingAuthentication::OAuth,
            &failed_encoded,
        )
    });

    rollback_gate.wait_entered();
    secrets_a.restore_blocked_bucket_file();

    let renewed = if is_storage_lock_held(dir.path()) {
        let engine_b_thread = Arc::clone(&engine_b);
        let account_id = initial.id.clone();
        let thread_b = thread::spawn(move || {
            runtime::runtime().block_on(async move {
                engine_b_thread
                    .token_for_account(&account_id, CancelToken::new())
                    .await
            })
        });

        rollback_gate.release();
        let result_a = thread_a.join().expect("join thread A");
        assert!(result_a.is_err());
        thread_b.join().expect("join thread B")
    } else {
        let renewed = runtime::runtime().block_on(async {
            engine_b
                .token_for_account(&initial.id, CancelToken::new())
                .await
        });

        rollback_gate.release();
        let result_a = thread_a.join().expect("join thread A");
        assert!(result_a.is_err());
        renewed
    };

    assert_eq!(
        renewed.expect("B oauth renewal must succeed").as_deref(),
        Some("b-rotated-access")
    );

    let final_raw = backend
        .password(&service, &initial.id)
        .expect("keychain must contain rotated oauth token");
    let final_oauth = decode_oauth_token(&final_raw).expect("decode final oauth token");
    assert_eq!(
        final_oauth, rotated_token,
        "rollback must not overwrite rotated OAuth credential from B"
    );
}

/// 跨进程账号锁探针子进程入口：仅在指定环境变量存在时执行，默认常规单测直接跳过。
#[test]
fn cross_process_account_lock_worker() {
    let Ok(mode) = std::env::var(ACCOUNT_LOCK_WORKER_ENV) else {
        return;
    };

    let support_dir = PathBuf::from(std::env::var(ACCOUNT_LOCK_DIR_ENV).expect("worker dir env"));
    let _cache_dir =
        PathBuf::from(std::env::var(ACCOUNT_LOCK_CACHE_ENV).expect("worker cache env"));

    match mode.as_str() {
        "probe_and_acquire" => {
            let lock_path = support_dir.join(STORAGE_LOCK_FILE_NAME);
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
                .expect("worker open storage lock");

            match file.try_lock() {
                Ok(()) => {
                    let _ = file.unlock();
                    println!("SPOOKY_ACCOUNT_PROBE:UNLOCKED");
                    let _ = std::io::stdout().flush();
                }

                Err(TryLockError::WouldBlock) => {
                    println!("SPOOKY_ACCOUNT_PROBE:LOCKED");
                    let _ = std::io::stdout().flush();

                    // 等待父进程放行并释放目录锁后再成功加锁。
                    file.lock()
                        .expect("worker acquire lock after parent release");
                    let _ = file.unlock();
                    println!("SPOOKY_ACCOUNT_PROBE:ACQUIRED_AFTER_RELEASE");
                    let _ = std::io::stdout().flush();
                }

                Err(err) => panic!("worker unexpected try_lock error: {err:?}"),
            }
        }

        other => panic!("unexpected worker mode: {other}"),
    }
}

/// 从子进程标准输出逐行读取指定前缀的握手信号。
fn read_worker_signal(reader: &mut BufReader<std::process::ChildStdout>, prefix: &str) -> String {
    let mut seen = Vec::new();

    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read worker stdout");

        if read == 0 {
            panic!("worker exited before emitting prefix {prefix}; lines: {seen:?}");
        }

        let trimmed = line.trim();

        if let Some(payload) = trimmed.strip_prefix(prefix) {
            return payload.to_owned();
        }

        seen.push(trimmed.to_owned());
    }
}

#[test]
fn cross_process_storage_lock_covers_credential_rollback_boundary() {
    let exe = std::env::current_exe().expect("locate current test executable");
    let dir = TempDir::new("spooky-acc-xproc-lock");
    let cache = TempDir::new("spooky-acc-xproc-lock-cache");
    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets_a = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

    let (_, engine_a) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_a) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let user = test_user("octocat");
    let instance = HostingInstance::github();
    let _initial = engine_a
        .save_token(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            "tok-initial",
        )
        .expect("seed initial account");

    let rollback_gate = secrets_a.arm_disk_failure_and_rollback_gate(dir.path());

    let engine_a_thread = Arc::clone(&engine_a);
    let user_a = user.clone();
    let instance_a = instance.clone();
    let thread_a = thread::spawn(move || {
        engine_a_thread.save_token(
            &user_a,
            &instance_a,
            HostingAuthentication::PersonalAccessToken,
            "tok-a-failed",
        )
    });

    rollback_gate.wait_entered();
    secrets_a.restore_blocked_bucket_file();

    // 启动独立 OS 子进程探测 `.storage.lock`：回滚期间必须仍受跨进程文件锁保护。
    let mut child = Command::new(&exe)
        .arg("--exact")
        .arg("engine::hosting_accounts_rollback_tests::cross_process_account_lock_worker")
        .arg("--nocapture")
        .env(ACCOUNT_LOCK_WORKER_ENV, "probe_and_acquire")
        .env(ACCOUNT_LOCK_DIR_ENV, dir.path())
        .env(ACCOUNT_LOCK_CACHE_ENV, cache.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn account lock worker");

    let mut stdout = BufReader::new(child.stdout.take().expect("worker stdout"));
    let observed = read_worker_signal(&mut stdout, "SPOOKY_ACCOUNT_PROBE:");

    rollback_gate.release();
    let result_a = thread_a.join().expect("join thread A");
    assert!(result_a.is_err());

    if observed == "LOCKED" {
        let acquired = read_worker_signal(&mut stdout, "SPOOKY_ACCOUNT_PROBE:");
        assert_eq!(acquired, "ACQUIRED_AFTER_RELEASE");
    }

    let status = child.wait().expect("wait worker exit");
    assert!(status.success());

    assert_eq!(
        observed, "LOCKED",
        "rollback must remain inside the cross-process .storage.lock boundary"
    );
}

#[test]
fn transient_secret_read_failure_during_rollback_must_not_delete_existing_credential() {
    let dir = TempDir::new("spooky-acc-read-fault");
    let cache = TempDir::new("spooky-acc-read-fault-cache");
    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

    let (_, engine) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let user = test_user("octocat");
    let instance = HostingInstance::github();
    let initial = engine
        .save_token(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            "tok-existing",
        )
        .expect("seed existing credential");
    let service = initial.keychain_service();

    // 模拟读取旧凭据发生瞬时故障，同时元数据写盘失败触发回滚路径。
    secrets.arm_transient_read_failure();
    secrets.arm_disk_failure_only(dir.path());

    let result = engine.save_token(
        &user,
        &instance,
        HostingAuthentication::PersonalAccessToken,
        "tok-new-failed",
    );
    secrets.restore_blocked_bucket_file();

    assert!(result.is_err());
    assert_eq!(
        backend.password(&service, &initial.id).as_deref(),
        Some("tok-existing"),
        "transient failure while reading previous secret must never delete the existing credential"
    );
}

#[test]
fn corrupted_accounts_storage_does_not_report_keychain_error_or_leave_orphan_secret() {
    let dir = TempDir::new("spooky-acc-corrupted-payload");
    let cache = TempDir::new("spooky-acc-corrupted-payload-cache");
    let accounts_path = dir.path().join(StorageBucket::HostingAccounts.file_name());

    let corrupted_doc = serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "hostingAccounts": {
                "type": "jsonData",
                "value": [{}]
            }
        }
    });
    let original_bytes =
        serde_json::to_vec_pretty(&corrupted_doc).expect("serialize corrupted doc");
    fs::write(&accounts_path, &original_bytes).expect("write corrupted accounts file");

    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
    let (_, engine) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let result = engine.save_token(
        &test_user("octocat"),
        &HostingInstance::github(),
        HostingAuthentication::PersonalAccessToken,
        "tok-orphan",
    );

    // 磁盘损坏文件字节保持原样，且钥匙串绝不残留孤立令牌。
    assert_eq!(
        fs::read(&accounts_path).expect("read accounts file"),
        original_bytes
    );
    assert!(backend.live_keys().is_empty());
    assert!(backend.written_passwords().is_empty());

    // 损坏存储必须返回明确的 `CorruptedStorage`，绝不伪装成钥匙串进程错误。
    let err = result.expect_err("saving against corrupted hosting-accounts.json must fail");
    assert_eq!(
        err,
        HostingAccountStoreError::CorruptedStorage,
        "corrupted storage file must report CorruptedStorage"
    );

    // 外部修复损坏的 `hosting-accounts.json` 后，同一引擎实例再次保存必须立即成功并落盘。
    let repaired_doc = serde_json::json!({
        "schemaVersion": STORAGE_SCHEMA_VERSION,
        "values": {
            "hostingAccounts": {
                "type": "jsonData",
                "value": []
            }
        }
    });
    fs::write(
        &accounts_path,
        serde_json::to_vec_pretty(&repaired_doc).expect("serialize repaired accounts"),
    )
    .expect("write repaired accounts file");

    let saved = engine
        .save_token(
            &test_user("octocat"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "tok-after-repair",
        )
        .expect("saving on same engine instance must succeed after disk repair");
    assert_eq!(engine.items().len(), 1);
    assert_eq!(
        backend
            .password(&saved.keychain_service(), &saved.id)
            .as_deref(),
        Some("tok-after-repair")
    );
}

#[test]
fn rollback_secret_write_and_remove_failures_report_error_invalidate_cache_and_cancel_renewal() {
    use tokio::sync::Notify;

    /// 通过 `Notify` 暂停并检测取消令牌是否被回滚失败主动触发的模拟 OAuth 续期器。
    struct CancellableGateRenewer {
        /// 通知测试端已进入 `renew`。
        entered: Arc<Notify>,

        /// 通知测试端收到了取消信号。
        cancelled_seen: Arc<AtomicBool>,
    }

    impl OAuthRenewer for CancellableGateRenewer {
        fn renew(
            &self,
            _instance: HostingInstance,
            _refresh_token: String,
            cancel: CancelToken,
        ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>> {
            let entered = Arc::clone(&self.entered);
            let cancelled_seen = Arc::clone(&self.cancelled_seen);

            Box::pin(async move {
                entered.notify_one();
                cancel.cancelled().await;
                cancelled_seen.store(true, Ordering::SeqCst);
                Err(HostingError::Cancelled)
            })
        }
    }

    // 1. 更新已有账号时元数据落盘失败且回滚 `set_password` 本身也失败：
    //    返回 `SecretRollbackFailed`，失效本地缓存并取消该账号在途续期任务。
    runtime::runtime().block_on(async {
        let dir = TempDir::new("spooky-acc-rb-write-fail");
        let cache = TempDir::new("spooky-acc-rb-write-fail-cache");
        let backend = Arc::new(SharedKeychainBackend::new());
        let secrets = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
        let entered = Arc::new(Notify::new());
        let cancelled_seen = Arc::new(AtomicBool::new(false));
        let renewer = Arc::new(CancellableGateRenewer {
            entered: Arc::clone(&entered),
            cancelled_seen: Arc::clone(&cancelled_seen),
        });

        let (_, engine) = open_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            renewer,
            2_000.0,
        );

        let user = test_user("octocat");
        let instance = HostingInstance::github();
        let initial_oauth = OAuthToken {
            access_token: "expiring-access".to_owned(),
            refresh_token: Some("expiring-refresh".to_owned()),
            expires_at_epoch_secs: Some(1_000.0),
        };
        let saved = engine
            .save_oauth_token(
                &user,
                &instance,
                HostingAuthentication::OAuth,
                &initial_oauth,
            )
            .expect("seed expiring oauth account");
        let service = saved.keychain_service();

        // 启动在途 OAuth 续期并等待其进入网络续期屏障。
        let engine_for_renew = Arc::clone(&engine);
        let account_id = saved.id.clone();
        let renew_task = runtime::spawn(async move {
            engine_for_renew
                .token_for_account(&account_id, CancelToken::new())
                .await
        });
        entered.notified().await;

        // 注入落盘失败 + 回滚写入失败。
        secrets.arm_disk_failure_only(dir.path());
        secrets.arm_rollback_set_failure(SecretStoreError::Exit(77));

        let err = engine
            .save_token(
                &user,
                &instance,
                HostingAuthentication::PersonalAccessToken,
                "tok-new-fail-rollback",
            )
            .expect_err("rollback write failure must return error");
        secrets.restore_blocked_bucket_file();

        assert_eq!(
            err,
            HostingAccountStoreError::SecretRollbackFailed(SecretStoreError::Exit(77))
        );
        assert!(
            !secrets.has_cached_entry(&service, &saved.id),
            "rollback failure must invalidate local secret cache"
        );

        let _ = renew_task.await.expect("join cancelled renewal task");
        assert!(
            cancelled_seen.load(Ordering::SeqCst),
            "rollback failure must cancel active renewal slot for the account"
        );
    });

    // 2. 新建账号时元数据落盘失败且回滚 `try_remove_password` 本身失败：
    //    返回 `SecretRollbackFailed` 并失效本地缓存。
    {
        let dir = TempDir::new("spooky-acc-rb-remove-fail");
        let cache = TempDir::new("spooky-acc-rb-remove-fail-cache");
        let backend = Arc::new(SharedKeychainBackend::new());
        let secrets = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

        let (_, engine) = open_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            noop_renewer(),
            1_700_000_000.0,
        );

        secrets.arm_disk_failure_only(dir.path());
        secrets.arm_next_remove_failure(SecretStoreError::Exit(88));

        let err = engine
            .save_token(
                &test_user("newcomer"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "tok-newcomer",
            )
            .expect_err("rollback remove failure must return error");
        secrets.restore_blocked_bucket_file();

        assert_eq!(
            err,
            HostingAccountStoreError::SecretRollbackFailed(SecretStoreError::Exit(88))
        );
        assert!(engine.items().is_empty());

        let leaked_key = backend
            .live_keys()
            .into_iter()
            .next()
            .expect("failed remove left key in backend");
        assert!(
            !secrets.has_cached_entry(&leaked_key.0, &leaked_key.1),
            "rollback remove failure must invalidate local secret cache"
        );
    }
}

#[test]
fn remove_deletes_credential_inside_storage_lock_and_protects_corrupted_storage() {
    let dir = TempDir::new("spooky-acc-remove-lock");
    let cache = TempDir::new("spooky-acc-remove-lock-cache");
    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

    let (_, engine) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let saved = engine
        .save_token(
            &test_user("octocat"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "tok-to-remove",
        )
        .expect("seed account");
    let service = saved.keychain_service();

    // 1. 损坏 `hosting-accounts.json` 时 `remove` 返回 `CorruptedStorage`，绝不删除钥匙串或内存账号。
    let accounts_path = dir.path().join(StorageBucket::HostingAccounts.file_name());
    let original_valid_bytes = fs::read(&accounts_path).expect("read valid accounts bytes");
    fs::write(&accounts_path, b"{corrupted").expect("corrupt accounts file");

    let corrupt_err = engine
        .remove(&saved.id)
        .expect_err("remove on corrupted storage must fail");
    assert_eq!(corrupt_err, HostingAccountStoreError::CorruptedStorage);
    assert_eq!(
        backend.password(&service, &saved.id).as_deref(),
        Some("tok-to-remove")
    );
    assert_eq!(engine.items(), vec![saved.clone()]);

    // 2. 修复磁盘文件后执行 `remove`，断言调用 `try_remove_password` 期间 `.storage.lock` 处于持有状态。
    fs::write(&accounts_path, &original_valid_bytes).expect("restore valid accounts file");

    let lock_observed_held = Arc::new(AtomicBool::new(false));
    let lock_observed_clone = Arc::clone(&lock_observed_held);
    let support_dir_clone = dir.path().to_path_buf();
    secrets.set_on_remove_hook(move || {
        lock_observed_clone.store(is_storage_lock_held(&support_dir_clone), Ordering::SeqCst);
    });

    assert_eq!(engine.remove(&saved.id), Ok(true));
    assert!(
        lock_observed_held.load(Ordering::SeqCst),
        "remove must delete keychain credential while holding .storage.lock"
    );
    assert!(backend.live_keys().is_empty());
    assert!(engine.items().is_empty());
}

#[test]
fn remove_secret_failure_retries_credential_cleanup_across_restart() {
    let dir = TempDir::new("spooky-acc-remove-retry-restart");
    let cache = TempDir::new("spooky-acc-remove-retry-restart-cache");
    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets_1 = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

    let (_, engine_1) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_1) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let saved = engine_1
        .save_token(
            &test_user("octocat"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "tok-first",
        )
        .expect("seed account");
    let id_1 = saved.id.clone();
    let service = saved.keychain_service();

    // 首次删除凭据返回失败，元数据已移除但模拟钥匙串中旧凭据仍残留。
    secrets_1.arm_next_remove_failure(SecretStoreError::Exit(55));

    let first_err = engine_1
        .remove(&id_1)
        .expect_err("first remove must surface keychain deletion error");
    assert_eq!(
        first_err,
        HostingAccountStoreError::CredentialCleanupFailed(SecretStoreError::Exit(55))
    );
    assert_eq!(engine_1.pending_credential_removals().len(), 1);
    assert_eq!(engine_1.pending_credential_removals()[0].id, id_1);
    assert_eq!(
        backend.password(&service, &id_1).as_deref(),
        Some("tok-first")
    );

    // 重启打开全新实例，重试删除原 ID，必须能够清除残留钥匙串凭据。
    let secrets_2 = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
    let (_, engine_2) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_2) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let retried = engine_2.remove(&id_1);
    assert_eq!(
        retried,
        Ok(true),
        "retrying remove after restart must clean up pending orphan credential and report true"
    );
    assert_eq!(
        backend.password(&service, &id_1),
        None,
        "orphan credential must be removed from keychain backend after retry"
    );
    assert!(backend.live_keys().is_empty());
}

#[test]
fn remove_secret_failure_cleans_orphan_credential_on_same_username_relogin_across_restart() {
    let dir = TempDir::new("spooky-acc-remove-relogin-restart");
    let cache = TempDir::new("spooky-acc-remove-relogin-restart-cache");
    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets_1 = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

    let (_, engine_1) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_1) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let user = test_user("octocat");
    let instance = HostingInstance::github();
    let saved_1 = engine_1
        .save_token(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            "tok-old",
        )
        .expect("seed initial account");
    let id_1 = saved_1.id.clone();
    let service = saved_1.keychain_service();

    // 首次删除时钥匙串删除失败，留下元数据已删但凭据未清的孤立条目。
    secrets_1.arm_next_remove_failure(SecretStoreError::Exit(55));
    assert!(engine_1.remove(&id_1).is_err());

    // 重启打开全新实例，用同一实例同名账号重新登录，旧孤立凭据必须被清理且新账号凭据完好。
    let secrets_2 = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
    let (_, engine_2) = open_account_engine(
        dir.path(),
        cache.path(),
        Arc::clone(&secrets_2) as Arc<dyn SecretStorePort>,
        noop_renewer(),
        1_700_000_000.0,
    );

    let saved_2 = engine_2
        .save_token(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            "tok-new",
        )
        .expect("relogin same username must succeed");

    assert_eq!(
        backend.password(&service, &saved_2.id).as_deref(),
        Some("tok-new"),
        "new account credential must remain intact"
    );
    assert_eq!(
        backend.live_keys(),
        BTreeSet::from([(service, saved_2.id)]),
        "orphan credential from previous failed removal must be cleaned on relogin"
    );
}

#[test]
fn pending_credential_removal_blocks_auth_and_renewal_survives_repeated_failures_and_isolates_relogin()
 {
    use tokio::sync::Notify;

    /// 通过 `Notify` 暂停 OAuth 续期直至测试端主动放行，用于无时序验证 “删除中账号阻断在途续期写回”。
    struct GatedOAuthRenewer {
        /// 通知测试端续期已进入网络调用阶段。
        entered: Arc<Notify>,

        /// 等待测试端放行返回新令牌。
        release: Arc<Notify>,

        /// 放行后返回的新 OAuth 令牌。
        next_token: OAuthToken,
    }

    impl OAuthRenewer for GatedOAuthRenewer {
        fn renew(
            &self,
            _instance: HostingInstance,
            _refresh_token: String,
            _cancel: CancelToken,
        ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>> {
            let entered = Arc::clone(&self.entered);
            let release = Arc::clone(&self.release);
            let next_token = self.next_token.clone();

            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                Ok(next_token)
            })
        }
    }

    // 1. 删除账号时钥匙串清理失败：磁盘墓碑不含令牌明文、账号立即失去认证与在途续期写回资格、连续失败保留墓碑。
    runtime::runtime().block_on(async {
        let dir = TempDir::new("spooky-acc-tombstone-auth-block");
        let cache = TempDir::new("spooky-acc-tombstone-auth-block-cache");
        let backend = Arc::new(SharedKeychainBackend::new());
        let secrets = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let renewer = Arc::new(GatedOAuthRenewer {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            next_token: OAuthToken {
                access_token: "late-renewed-secret-never-write".to_owned(),
                refresh_token: Some("late-refresh".to_owned()),
                expires_at_epoch_secs: Some(9_000.0),
            },
        });

        let (_, engine) = open_account_engine(
            dir.path(),
            cache.path(),
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            renewer,
            2_000.0,
        );

        let user = test_user("octocat");
        let instance = HostingInstance::github();
        let expiring = OAuthToken {
            access_token: "expiring-secret-token-xyz".to_owned(),
            refresh_token: Some("expiring-refresh-xyz".to_owned()),
            expires_at_epoch_secs: Some(1_000.0),
        };
        let saved = engine
            .save_oauth_token(&user, &instance, HostingAuthentication::OAuth, &expiring)
            .expect("seed expiring oauth account");
        let service = saved.keychain_service();

        // 启动在途 OAuth 续期并等待其抵达网络屏障。
        let engine_for_renew = Arc::clone(&engine);
        let account_id = saved.id.clone();
        let renew_task = runtime::spawn(async move {
            engine_for_renew
                .token_for_account(&account_id, CancelToken::new())
                .await
        });
        entered.notified().await;

        // 注入钥匙串删除失败并执行 remove。
        secrets.arm_next_remove_failure(SecretStoreError::Exit(61));
        let err = engine
            .remove(&saved.id)
            .expect_err("remove must report CredentialCleanupFailed");
        assert_eq!(
            err,
            HostingAccountStoreError::CredentialCleanupFailed(SecretStoreError::Exit(61))
        );

        // 放行在途续期，核对既不复活账号元数据、也不把新令牌写回钥匙串。
        release.notify_one();
        let _ = renew_task.await.expect("join renewal task");

        assert!(engine.items().is_empty());
        assert_eq!(engine.pending_credential_removals().len(), 1);
        assert!(engine.client_for_account(&saved.id).is_none());
        assert_eq!(
            engine
                .token_for_account(&saved.id, CancelToken::new())
                .await
                .expect("token lookup on removed account"),
            None
        );

        // 核对磁盘 `hosting-accounts.json` 仅存轻量墓碑元数据，绝不含令牌原文。
        let raw_json =
            fs::read_to_string(dir.path().join(StorageBucket::HostingAccounts.file_name()))
                .expect("read hosting-accounts.json");
        assert!(!raw_json.contains("expiring-secret-token-xyz"));
        assert!(!raw_json.contains("expiring-refresh-xyz"));
        assert!(!raw_json.contains("late-renewed-secret-never-write"));

        let stored_raw = backend
            .password(&service, &saved.id)
            .expect("old credential still waiting cleanup");
        assert!(
            !stored_raw.contains("late-renewed-secret-never-write"),
            "late OAuth renewal must never write back to removed account credential"
        );

        // 连续二次失败仍保留墓碑不丢失。
        secrets.arm_next_remove_failure(SecretStoreError::Exit(62));
        assert_eq!(
            engine.retry_pending_credential_removals(),
            Err(HostingAccountStoreError::CredentialCleanupFailed(
                SecretStoreError::Exit(62)
            ))
        );
        assert_eq!(engine.pending_credential_removals().len(), 1);

        // 即使重登同名账号时旧凭据仍清理失败：新账号获得全新隔离 UUID 且登录成功，旧墓碑仍保留供后续重试。
        secrets.arm_next_remove_failure(SecretStoreError::Exit(63));
        let relogged = engine
            .save_token(
                &user,
                &instance,
                HostingAuthentication::PersonalAccessToken,
                "tok-fresh-isolated",
            )
            .expect("same-username relogin must succeed even if old orphan cleanup still fails");
        assert_ne!(relogged.id, saved.id);
        assert_eq!(
            backend.password(&service, &relogged.id).as_deref(),
            Some("tok-fresh-isolated")
        );
        assert_eq!(engine.pending_credential_removals().len(), 1);
        assert_eq!(engine.pending_credential_removals()[0].id, saved.id);

        // 故障恢复后批量重试清理：只删旧孤立凭据，新账号凭据完好无损。
        assert_eq!(engine.retry_pending_credential_removals(), Ok(1));
        assert!(engine.pending_credential_removals().is_empty());
        assert_eq!(backend.password(&service, &saved.id), None);
        assert_eq!(
            backend.password(&service, &relogged.id).as_deref(),
            Some("tok-fresh-isolated")
        );
    });
}

#[test]
fn explicit_reauthentication_does_not_resurrect_concurrently_deleted_account() {
    use crate::engine::hosting_accounts::{HostingAccountAuthService, HostingAccountSaveError};
    use crate::hosting::{HttpRequest, HttpResponse, HttpTransport};

    /// 固定返回 `octocat` 用户信息的模拟 HTTP 传输层。
    struct StaticUserTransport;

    impl HttpTransport for StaticUserTransport {
        fn send(
            &self,
            _request: HttpRequest,
            _cancel: CancelToken,
        ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send + '_>> {
            Box::pin(async move {
                Ok(HttpResponse {
                    status_code: 200,
                    headers: Vec::new(),
                    body: br#"{"login":"octocat","name":"Octo Cat"}"#.to_vec(),
                })
            })
        }
    }

    runtime::runtime().block_on(async {
        let dir = TempDir::new("spooky-acc-reauth-deleted");
        let cache = TempDir::new("spooky-acc-reauth-deleted-cache");
        let backend = Arc::new(SharedKeychainBackend::new());
        let secrets_a = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
        let secrets_b = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));

        let persistence_a =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
        let persistence_b =
            FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());

        let http_runtime = Arc::new(HostingRuntime::with_transport(Arc::new(
            StaticUserTransport,
        )));
        let engine_a = Arc::new(HostingAccountsEngine::new(
            Arc::clone(&persistence_a) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets_a) as Arc<dyn SecretStorePort>,
            Arc::clone(&http_runtime),
            None,
            None,
        ));
        let engine_b = Arc::new(HostingAccountsEngine::new(
            Arc::clone(&persistence_b) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets_b) as Arc<dyn SecretStorePort>,
            http_runtime,
            None,
            None,
        ));

        let saved = engine_a
            .save_token(
                &test_user("octocat"),
                &HostingInstance::github(),
                HostingAuthentication::PersonalAccessToken,
                "tok-initial",
            )
            .expect("seed account");

        // 实例 B 并发删除原账号。
        assert_eq!(engine_b.remove(&saved.id), Ok(true));

        // 实例 A 以原 ID 执行显式重新认证，必须返回 `AccountRemoved` 且绝不复活账号或写入钥匙串。
        let auth_a = HostingAccountAuthService::new(Arc::clone(&engine_a));
        let result = auth_a
            .verify_and_save_pat(
                "tok-reauth-should-reject",
                HostingInstance::github(),
                Some(&saved.id),
                CancelToken::new(),
            )
            .await;

        assert_eq!(result, Err(HostingAccountSaveError::AccountRemoved));
        assert!(engine_a.items().is_empty());
        assert!(backend.live_keys().is_empty());
    });
}

#[test]
fn save_token_and_retry_skip_tombstone_matching_active_account_id() {
    let dir = TempDir::new("spooky-l3-active-tombstone-guard");
    let cache = TempDir::new("spooky-l3-active-tombstone-guard-cache");
    let backend = Arc::new(SharedKeychainBackend::new());
    let secrets = Arc::new(GatedCachedSecretStore::new(Arc::clone(&backend)));
    let persistence = FilePersistence::new(dir.path().to_path_buf(), cache.path().to_path_buf());
    let engine = HostingAccountsEngine::new(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
        Arc::new(HostingRuntime::new().expect("create hosting runtime")),
        None,
        None,
    );

    let active = engine
        .save_token(
            &test_user("active-user"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "tok-active",
        )
        .expect("seed active account");

    let service = active.keychain_service();
    let orphan_id = "ORPHAN-ACCOUNT-001".to_owned();
    backend
        .set_password("tok-orphan", &service, &orphan_id)
        .expect("seed orphan credential");

    // 模拟手工篡改 JSON，把活跃账号 ID 与真实孤立 ID 同时写入 `hostingPendingCredentialRemovals`。
    let tampered_tombstones = vec![
        super::hosting_accounts::PendingCredentialRemoval {
            id: active.id.clone(),
            instance: HostingInstance::github(),
            username: "active-user".to_owned(),
        },
        super::hosting_accounts::PendingCredentialRemoval {
            id: orphan_id.clone(),
            instance: HostingInstance::github(),
            username: "orphan-user".to_owned(),
        },
    ];
    persistence.set_data(
        HostingAccountsEngine::PENDING_REMOVALS_KEY,
        serde_json::to_vec(&tampered_tombstones).expect("encode tombstones"),
    );

    // 1. 新登录另一账号时，只清理真实孤立凭据，绝不误删活跃账号令牌。
    let another = engine
        .save_token(
            &test_user("second-user"),
            &HostingInstance::github(),
            HostingAuthentication::PersonalAccessToken,
            "tok-second",
        )
        .expect("save second account");

    assert_eq!(
        backend.password(&service, &active.id).as_deref(),
        Some("tok-active"),
        "active account token must never be removed by tampered tombstone during login"
    );
    assert_eq!(
        backend.password(&service, &orphan_id),
        None,
        "genuine orphan credential must still be cleaned"
    );
    assert_eq!(
        backend.password(&service, &another.id).as_deref(),
        Some("tok-second")
    );

    // 2. 显式执行墓碑重试同样必须保护活跃账号令牌。
    assert_eq!(engine.retry_pending_credential_removals(), Ok(0));
    assert_eq!(
        backend.password(&service, &active.id).as_deref(),
        Some("tok-active"),
        "active account token must remain intact after retry_pending_credential_removals"
    );
}
