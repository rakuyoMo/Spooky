//! `WindowsCredentialStore` 跨平台确定性单元测试与 Windows 真机 CredMan 集成测试。

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use spooky_core::platform::{SecretStoreError, SecretStorePort};

use super::encoding::{
    ChunkManifest, ZeroizingBytes, ZeroizingWideString, cross_process_mutex_name, decode_component,
    decode_target_name, encode_component, encode_service_filter, encode_target_name, zeroize_bytes,
    zeroize_raw_bytes, zeroize_u16,
};
use super::{
    CredentialBackend, CrossProcessLockGuard, DEFAULT_NAMESPACE_PREFIX, MAX_CREDENTIAL_BLOB_BYTES,
    MAX_GENERIC_TARGET_NAME_UTF16_LEN, MAX_TOTAL_CREDENTIAL_BYTES, WindowsCredentialStore,
};

/// 内存凭据存储表类型别名：小写 `TargetName` → `(原始 TargetName, 原始凭据字节)`。
type EntryMap = HashMap<String, (String, Vec<u8>)>;

/// 删除前一次性钩子回调类型，用于模拟外部进程并发修改。
type BeforeDeleteHook = Box<dyn FnOnce(&mut EntryMap) + Send>;

/// 内存态故障注入后端：模拟 Windows CredMan 的大小写不敏感 `TargetName` 查找与前缀通配符枚举。
#[derive(Default)]
struct MemoryFaultBackend {
    /// 模拟存储表：键为小写的 `TargetName`，值为 `(原始 TargetName, 原始凭据字节)`。
    entries: Mutex<EntryMap>,

    /// 故障注入配置。
    faults: Mutex<FaultConfig>,

    /// 底层读取次数统计。
    read_calls: AtomicUsize,

    /// 底层写入次数统计。
    write_calls: AtomicUsize,

    /// 底层删除次数统计。
    delete_calls: AtomicUsize,

    /// 底层枚举次数统计。
    enumerate_calls: AtomicUsize,

    /// 跨进程互斥锁获取次数统计。
    lock_calls: AtomicUsize,

    /// 当前仍处于持有状态的跨进程互斥锁计数（验证 RAII 释放无泄漏）。
    active_locks: Arc<AtomicUsize>,
}

/// 测试用跨进程锁 RAII 守卫，析构时递减活跃锁计数。
struct TrackingLockGuard {
    /// 指向后端活跃锁计数器的共享原子计数。
    active_locks: Arc<AtomicUsize>,
}

impl Drop for TrackingLockGuard {
    fn drop(&mut self) {
        self.active_locks.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 单步与定向故障注入配置。
#[derive(Default)]
struct FaultConfig {
    /// 获取跨进程互斥锁时注入的错误。
    lock_error: Option<SecretStoreError>,

    /// 下一次读取返回的错误（覆盖全局读取错误）。
    read_error: Option<SecretStoreError>,

    /// 针对特定小写 `TargetName` 的读取错误。
    read_error_for_target: HashMap<String, SecretStoreError>,

    /// 全局写入错误。
    write_error: Option<SecretStoreError>,

    /// 针对特定小写 `TargetName` 的写入错误。
    write_error_for_target: HashMap<String, SecretStoreError>,

    /// 在第 N 次写入（1-based 倒计数归零）时触发一次写入错误，用于分片中途故障移位测试。
    fail_on_nth_write: Option<(usize, SecretStoreError)>,

    /// 全局删除错误。
    delete_error: Option<SecretStoreError>,

    /// 针对特定小写 `TargetName` 的删除错误。
    delete_error_for_target: HashMap<String, SecretStoreError>,

    /// 全局枚举错误。
    enumerate_error: Option<SecretStoreError>,

    /// 删除前一次性钩子（用于模拟另一进程在读与删之间并发移除条目）。
    before_delete_once: Option<BeforeDeleteHook>,
}

impl MemoryFaultBackend {
    /// 创建空的内存故障注入后端。
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 直接绕过 `WindowsCredentialStore` 写入原始字节，用于模拟外部进程或损坏数据。
    fn insert_raw(&self, target_name: &str, blob: Vec<u8>) {
        let mut entries = self.entries.lock().expect("entries lock poisoned");
        entries.insert(target_name.to_lowercase(), (target_name.to_owned(), blob));
    }

    /// 直接绕过 `WindowsCredentialStore` 移除条目，用于模拟外部进程删除。
    fn remove_raw(&self, target_name: &str) {
        let mut entries = self.entries.lock().expect("entries lock poisoned");
        entries.remove(&target_name.to_lowercase());
    }

    /// 直接读取底层原始字节，用于验证真实落盘状态。
    fn read_raw(&self, target_name: &str) -> Option<Vec<u8>> {
        let entries = self.entries.lock().expect("entries lock poisoned");

        entries
            .get(&target_name.to_lowercase())
            .map(|(_, blob)| blob.clone())
    }

    /// 注入或清除全局读取错误。
    fn set_read_error(&self, error: Option<SecretStoreError>) {
        self.faults.lock().expect("faults lock poisoned").read_error = error;
    }

    /// 为指定 `TargetName` 注入读取错误。
    fn set_read_error_for(&self, target_name: &str, error: Option<SecretStoreError>) {
        let mut faults = self.faults.lock().expect("faults lock poisoned");

        match error {
            Some(err) => {
                faults
                    .read_error_for_target
                    .insert(target_name.to_lowercase(), err);
            }

            None => {
                faults
                    .read_error_for_target
                    .remove(&target_name.to_lowercase());
            }
        }
    }

    /// 注入或清除全局写入错误。
    fn set_write_error(&self, error: Option<SecretStoreError>) {
        self.faults
            .lock()
            .expect("faults lock poisoned")
            .write_error = error;
    }

    /// 为指定 `TargetName` 注入写入错误。
    fn set_write_error_for(&self, target_name: &str, error: Option<SecretStoreError>) {
        let mut faults = self.faults.lock().expect("faults lock poisoned");

        match error {
            Some(err) => {
                faults
                    .write_error_for_target
                    .insert(target_name.to_lowercase(), err);
            }

            None => {
                faults
                    .write_error_for_target
                    .remove(&target_name.to_lowercase());
            }
        }
    }

    /// 注入或清除全局删除错误。
    fn set_delete_error(&self, error: Option<SecretStoreError>) {
        self.faults
            .lock()
            .expect("faults lock poisoned")
            .delete_error = error;
    }

    /// 为指定 `TargetName` 注入删除错误。
    fn set_delete_error_for(&self, target_name: &str, error: Option<SecretStoreError>) {
        let mut faults = self.faults.lock().expect("faults lock poisoned");

        match error {
            Some(err) => {
                faults
                    .delete_error_for_target
                    .insert(target_name.to_lowercase(), err);
            }

            None => {
                faults
                    .delete_error_for_target
                    .remove(&target_name.to_lowercase());
            }
        }
    }

    /// 注入或清除全局枚举错误。
    fn set_enumerate_error(&self, error: Option<SecretStoreError>) {
        self.faults
            .lock()
            .expect("faults lock poisoned")
            .enumerate_error = error;
    }

    /// 注册删除前一次性钩子，模拟外部并发变更。
    fn set_before_delete_once(&self, hook: impl FnOnce(&mut EntryMap) + Send + 'static) {
        self.faults
            .lock()
            .expect("faults lock poisoned")
            .before_delete_once = Some(Box::new(hook));
    }

    /// 返回当前已发生的底层读取调用次数。
    fn read_count(&self) -> usize {
        self.read_calls.load(Ordering::SeqCst)
    }

    /// 返回当前已发生的底层写入调用次数。
    fn write_count(&self) -> usize {
        self.write_calls.load(Ordering::SeqCst)
    }

    /// 返回当前已发生的底层删除调用次数。
    fn delete_count(&self) -> usize {
        self.delete_calls.load(Ordering::SeqCst)
    }

    /// 返回当前已发生的底层枚举调用次数。
    fn enumerate_count(&self) -> usize {
        self.enumerate_calls.load(Ordering::SeqCst)
    }

    /// 注入或清除跨进程互斥锁获取错误。
    fn set_lock_error(&self, error: Option<SecretStoreError>) {
        self.faults.lock().expect("faults lock poisoned").lock_error = error;
    }

    /// 注入第 N 次写入时触发的一次性错误（`nth = 1` 表示下一次写入立刻失败）。
    fn fail_on_nth_write(&self, nth: usize, error: SecretStoreError) {
        self.faults
            .lock()
            .expect("faults lock poisoned")
            .fail_on_nth_write = Some((nth, error));
    }

    /// 返回累计获取跨进程互斥锁的次数。
    fn lock_count(&self) -> usize {
        self.lock_calls.load(Ordering::SeqCst)
    }

    /// 返回当前尚未释放的跨进程互斥锁数量。
    fn active_lock_count(&self) -> usize {
        self.active_locks.load(Ordering::SeqCst)
    }
}

impl CredentialBackend for MemoryFaultBackend {
    fn acquire_cross_process_lock(
        &self,
        _namespace_prefix: &str,
    ) -> Result<CrossProcessLockGuard, SecretStoreError> {
        self.lock_calls.fetch_add(1, Ordering::SeqCst);

        {
            let faults = self.faults.lock().expect("faults lock poisoned");

            if let Some(error) = faults.lock_error {
                return Err(error);
            }
        }

        self.active_locks.fetch_add(1, Ordering::SeqCst);

        Ok(CrossProcessLockGuard::from_guard(TrackingLockGuard {
            active_locks: Arc::clone(&self.active_locks),
        }))
    }

    fn read_blob(&self, target_name: &str) -> Result<Option<ZeroizingBytes>, SecretStoreError> {
        self.read_calls.fetch_add(1, Ordering::SeqCst);

        let key = target_name.to_lowercase();

        {
            let faults = self.faults.lock().expect("faults lock poisoned");

            if let Some(error) = faults.read_error_for_target.get(&key).copied() {
                return Err(error);
            }

            if let Some(error) = faults.read_error {
                return Err(error);
            }
        }

        let entries = self.entries.lock().expect("entries lock poisoned");

        Ok(entries
            .get(&key)
            .map(|(_, blob)| ZeroizingBytes::new(blob.clone())))
    }

    fn write_blob(
        &self,
        target_name: &str,
        _user_name: Option<&str>,
        blob: &[u8],
    ) -> Result<(), SecretStoreError> {
        self.write_calls.fetch_add(1, Ordering::SeqCst);

        let key = target_name.to_lowercase();

        {
            let mut faults = self.faults.lock().expect("faults lock poisoned");

            if let Some((remaining, error)) = faults.fail_on_nth_write {
                if remaining <= 1 {
                    faults.fail_on_nth_write = None;
                    return Err(error);
                }

                faults.fail_on_nth_write = Some((remaining - 1, error));
            }

            if let Some(error) = faults.write_error_for_target.get(&key).copied() {
                return Err(error);
            }

            if let Some(error) = faults.write_error {
                return Err(error);
            }
        }

        let mut entries = self.entries.lock().expect("entries lock poisoned");
        entries.insert(key, (target_name.to_owned(), blob.to_vec()));

        Ok(())
    }

    fn delete(&self, target_name: &str) -> Result<bool, SecretStoreError> {
        self.delete_calls.fetch_add(1, Ordering::SeqCst);

        let key = target_name.to_lowercase();
        let hook = {
            let mut faults = self.faults.lock().expect("faults lock poisoned");

            if let Some(error) = faults.delete_error_for_target.get(&key).copied() {
                return Err(error);
            }

            if let Some(error) = faults.delete_error {
                return Err(error);
            }

            faults.before_delete_once.take()
        };

        let mut entries = self.entries.lock().expect("entries lock poisoned");

        if let Some(hook) = hook {
            hook(&mut entries);
        }

        Ok(entries.remove(&key).is_some())
    }

    fn enumerate_targets(&self, filter: &str) -> Result<Vec<String>, SecretStoreError> {
        self.enumerate_calls.fetch_add(1, Ordering::SeqCst);

        {
            let faults = self.faults.lock().expect("faults lock poisoned");

            if let Some(error) = faults.enumerate_error {
                return Err(error);
            }
        }

        // 模拟 Win32 `CredEnumerateW`：过滤器以 `*` 结尾时执行大小写不敏感前缀匹配。
        let prefix = filter
            .strip_suffix('*')
            .ok_or(SecretStoreError::Exit(87))?
            .to_lowercase();

        let entries = self.entries.lock().expect("entries lock poisoned");
        let matched = entries
            .iter()
            .filter(|(lower_key, _)| lower_key.starts_with(&prefix))
            .map(|(_, (original_target, _))| original_target.clone())
            .collect();

        Ok(matched)
    }
}

/// 构造挂载内存故障注入后端的测试凭据存储。
fn test_store(prefix: &str, backend: Arc<MemoryFaultBackend>) -> WindowsCredentialStore {
    WindowsCredentialStore::with_backend(prefix, backend)
}

#[test]
fn target_name_encoding_is_reversible_wildcard_safe_and_case_collision_free() {
    let cases = [
        ("com.rakuyo.spooky.remote.dev", "alice"),
        ("https://git.example.com/a b/", "账号 “a” \\ \"b\" it's"),
        (
            "svc*with?wildcards/and%percent:colon\\slash",
            "acct*?/%\u{1F47B}",
        ),
        ("CaseService", "CaseAccount"),
        ("caseservice", "caseaccount"),
        ("svc-empty-account", ""),
        ("服务/名称:带*号?与%2F", "用户/名:带*号?与%25"),
    ];

    let mut lower_targets = std::collections::HashSet::new();

    for (service, account) in cases {
        let target = encode_target_name(DEFAULT_NAMESPACE_PREFIX, service, account)
            .expect("valid service and account must encode");
        let filter = encode_service_filter(DEFAULT_NAMESPACE_PREFIX, service)
            .expect("valid service must build filter");

        // 编码后的 `TargetName` 除前缀与唯一分隔符 `/` 外不含 `*`、`?`、`\`、`:` 或额外 `/`。
        let remainder = target
            .strip_prefix(DEFAULT_NAMESPACE_PREFIX)
            .expect("target must begin with namespace prefix");
        let (encoded_svc, encoded_acct) = remainder
            .split_once('/')
            .expect("target must contain service/account separator");

        assert!(!encoded_acct.contains('/'));
        assert!(!encoded_svc.contains(['*', '?', '\\', ':']));
        assert!(!encoded_acct.contains(['*', '?', '\\', ':']));

        // 枚举过滤器精确以前缀 `<prefix><encoded_service>/*` 匹配本条目。
        let filter_prefix = filter
            .strip_suffix('*')
            .expect("filter must end with trailing wildcard");
        assert!(target.starts_with(filter_prefix));

        // 解码必须逐字符可逆。
        let decoded = decode_target_name(DEFAULT_NAMESPACE_PREFIX, &target)
            .expect("encoded target must decode");
        assert_eq!(decoded, (service.to_owned(), account.to_owned()));

        // 在 Windows CredMan 大小写不敏感键空间下，所有不同 `(service, account)` 绝不碰撞。
        assert!(
            lower_targets.insert(target.to_lowercase()),
            "case-insensitive TargetName collision detected for ({service:?}, {account:?})"
        );
    }

    // 拒绝非规范编码、非法转义、多余斜杠或前缀不匹配的条目。
    assert_eq!(decode_component("%61"), None);
    assert_eq!(decode_component("Upper"), None);
    assert_eq!(decode_component("%2"), None);
    assert_eq!(decode_component("%ZZ"), None);
    assert_eq!(decode_component("%FF"), None);
    assert_eq!(decode_target_name("Spooky/", "Other/svc/acct"), None);
    assert_eq!(decode_target_name("Spooky/", "Spooky/svc/a/b"), None);
    assert_eq!(decode_target_name("Spooky/", "Spooky//acct"), None);
    assert_eq!(decode_target_name("Spooky/", "Spooky/svc%00/acct"), None);
    assert_eq!(decode_target_name("Spooky/", "Spooky/svc/acct%0A"), None);

    // 大小写变体编码在 CredMan 下严格区分。
    assert_ne!(
        encode_component("Abc").to_lowercase(),
        encode_component("abc").to_lowercase()
    );
}

#[test]
fn rejects_control_chars_empty_service_invalid_prefix_and_size_limits() {
    let backend = MemoryFaultBackend::new();
    let store = test_store(DEFAULT_NAMESPACE_PREFIX, Arc::clone(&backend));

    // 空服务名与控制字符立即返回 `UnsupportedItem`，且不触达底层后端。
    for (service, account) in [
        ("", "acct"),
        ("svc\nline", "acct"),
        ("svc\0nul", "acct"),
        ("svc\tTab", "acct"),
        ("svc", "acct\r"),
        ("svc", "acct\u{007F}"),
        ("svc", "acct\u{0085}"),
    ] {
        assert_eq!(
            store.set_password("pw", service, account),
            Err(SecretStoreError::UnsupportedItem)
        );
        assert_eq!(
            store.read_password(service, account),
            Err(SecretStoreError::UnsupportedItem)
        );
        assert_eq!(
            store.set_password_if_absent("pw", service, account),
            Err(SecretStoreError::UnsupportedItem)
        );
        assert_eq!(
            store.try_remove_password(service, account),
            Err(SecretStoreError::UnsupportedItem)
        );
        assert_eq!(
            store.remove_password_if_matching("pw", service, account),
            Err(SecretStoreError::UnsupportedItem)
        );
    }

    assert_eq!(
        store.list_accounts(""),
        Err(SecretStoreError::UnsupportedItem)
    );
    assert_eq!(
        store.list_accounts("svc\nbad"),
        Err(SecretStoreError::UnsupportedItem)
    );
    assert_eq!(backend.read_count(), 0);
    assert_eq!(backend.write_count(), 0);
    assert_eq!(backend.delete_count(), 0);
    assert_eq!(backend.enumerate_count(), 0);

    // 密码 UTF-8 字节上限：精确 2560 字节直接单条落盘，精确 64 KiB 自动分片落盘，超 64 KiB 拒绝且保留原值。
    let exact_2560 = "a".repeat(MAX_CREDENTIAL_BLOB_BYTES);
    let exact_64k = "a".repeat(MAX_TOTAL_CREDENTIAL_BYTES);
    let over_64k = "a".repeat(MAX_TOTAL_CREDENTIAL_BYTES + 1);
    let exact_multibyte_2560 = format!("{}a", "中".repeat(853));
    let over_multibyte_64k = "中".repeat((MAX_TOTAL_CREDENTIAL_BYTES / 3) + 1);

    assert_eq!(exact_multibyte_2560.len(), MAX_CREDENTIAL_BLOB_BYTES);
    assert!(over_multibyte_64k.len() > MAX_TOTAL_CREDENTIAL_BYTES);

    store
        .set_password(&exact_2560, "svc", "acct")
        .expect("2560-byte password must succeed");
    assert_eq!(
        store.read_password("svc", "acct").unwrap(),
        Some(exact_2560.clone())
    );

    assert_eq!(
        store.set_password(&over_64k, "svc", "acct"),
        Err(SecretStoreError::UnsupportedItem)
    );
    assert_eq!(
        store.set_password(&over_multibyte_64k, "svc", "acct"),
        Err(SecretStoreError::UnsupportedItem)
    );
    assert_eq!(
        store.set_password_if_absent(&over_64k, "svc", "absent"),
        Err(SecretStoreError::UnsupportedItem)
    );

    // 被拒绝的超限写入不得覆盖原值或破坏缓存。
    assert_eq!(
        store.read_password("svc", "acct").unwrap(),
        Some(exact_2560)
    );

    store
        .set_password(&exact_64k, "svc", "acct-max-chunked")
        .expect("64 KiB chunked password must succeed");
    store.invalidate_cached_password("svc", "acct-max-chunked");
    assert_eq!(
        store.read_password("svc", "acct-max-chunked").unwrap(),
        Some(exact_64k)
    );

    store
        .set_password(&exact_multibyte_2560, "svc", "acct-cn")
        .expect("2560-byte multibyte UTF-8 password must succeed");
    assert_eq!(
        store.read_password("svc", "acct-cn").unwrap(),
        Some(exact_multibyte_2560)
    );

    // `TargetName` UTF-16 码元上限（含结尾 NUL 不超过 32767）：精确边界允许，多 1 码元拒绝。
    let prefix = "Spooky/";
    let service = "svc";
    let fixed_overhead = prefix.len() + service.len() + 1 + 1;
    let max_account = "a".repeat(MAX_GENERIC_TARGET_NAME_UTF16_LEN - fixed_overhead);
    let over_account = "a".repeat(MAX_GENERIC_TARGET_NAME_UTF16_LEN - fixed_overhead + 1);

    let max_target = encode_target_name(prefix, service, &max_account)
        .expect("exact 32767 UTF-16 TargetName including NUL must succeed");
    assert_eq!(
        max_target.encode_utf16().count() + 1,
        MAX_GENERIC_TARGET_NAME_UTF16_LEN
    );
    assert_eq!(
        encode_target_name(prefix, service, &over_account),
        Err(SecretStoreError::UnsupportedItem)
    );

    // 空账户名时需同时确保对应枚举过滤器 `<prefix><svc>/*` 不超 32767（含 NUL）。
    let max_service_for_empty_acct =
        "s".repeat(MAX_GENERIC_TARGET_NAME_UTF16_LEN - prefix.len() - 3);
    let over_service_for_empty_acct =
        "s".repeat(MAX_GENERIC_TARGET_NAME_UTF16_LEN - prefix.len() - 2);

    assert!(encode_target_name(prefix, &max_service_for_empty_acct, "").is_ok());
    assert!(encode_service_filter(prefix, &max_service_for_empty_acct).is_ok());
    assert_eq!(
        encode_target_name(prefix, &over_service_for_empty_acct, ""),
        Err(SecretStoreError::UnsupportedItem)
    );
    assert_eq!(
        encode_service_filter(prefix, &over_service_for_empty_acct),
        Err(SecretStoreError::UnsupportedItem)
    );

    // 非法自定义命名空间前缀（空、含通配符或控制字符）被安全拒绝。
    for bad_prefix in ["", "Spooky*Bad/", "Spooky?Bad/", "Spooky\nBad/"] {
        let bad_store = test_store(bad_prefix, Arc::clone(&backend));

        assert_eq!(
            bad_store.set_password("pw", "svc", "acct"),
            Err(SecretStoreError::UnsupportedItem)
        );
        assert_eq!(
            bad_store.list_accounts("svc"),
            Err(SecretStoreError::UnsupportedItem)
        );
    }

    // 自定义前缀未带末尾 `/` 时自动补齐 `/`，避免相近前缀串匹配。
    let normalized = test_store("SpookyTest/run-1", Arc::clone(&backend));
    assert_eq!(normalized.namespace_prefix(), "SpookyTest/run-1/");
}

#[test]
fn cache_hits_invalidation_and_transient_errors_never_pollute_negative_cache() {
    let backend = MemoryFaultBackend::new();
    let store = test_store("SpookyTest/cache/", Arc::clone(&backend));

    // 1. 首次读取不存在条目 → 写入负缓存；二次读取零底层调用。
    assert_eq!(store.read_password("svc", "missing").unwrap(), None);
    assert_eq!(backend.read_count(), 1);
    assert_eq!(store.read_password("svc", "missing").unwrap(), None);
    assert_eq!(backend.read_count(), 1);

    // 2. 外部写入后，调用 `invalidate_cached_password` 必须穿透并读到最新值，随后命中正缓存。
    let target = encode_target_name("SpookyTest/cache/", "svc", "missing").unwrap();
    backend.insert_raw(&target, b"external-pw".to_vec());

    assert_eq!(store.read_password("svc", "missing").unwrap(), None);
    assert_eq!(backend.read_count(), 1);

    store.invalidate_cached_password("svc", "missing");
    assert_eq!(
        store.read_password("svc", "missing").unwrap(),
        Some("external-pw".to_owned())
    );
    assert_eq!(backend.read_count(), 2);

    // 再次读取命中正缓存，不再触发底层调用。
    assert_eq!(
        store.password("svc", "missing"),
        Some("external-pw".to_owned())
    );
    assert_eq!(backend.read_count(), 2);

    // 3. 瞬时读取报错绝不写入负缓存：故障恢复后同一实例立即读出正确凭据。
    let target2 = encode_target_name("SpookyTest/cache/", "svc", "transient").unwrap();
    backend.insert_raw(&target2, b"secret-ok".to_vec());
    backend.set_read_error(Some(SecretStoreError::Exit(5)));

    assert_eq!(
        store.read_password("svc", "transient"),
        Err(SecretStoreError::Exit(5))
    );
    assert_eq!(store.password("svc", "transient"), None);

    backend.set_read_error(None);
    assert_eq!(
        store.read_password("svc", "transient").unwrap(),
        Some("secret-ok".to_owned())
    );

    // 4. 读取非 UTF-8 载荷返回 `UnsupportedItem` 且不写入负缓存；覆盖为合法值后立刻可读。
    let target3 = encode_target_name("SpookyTest/cache/", "svc", "corrupt").unwrap();
    backend.insert_raw(&target3, vec![0xFF, 0xFE, 0x80]);

    assert_eq!(
        store.read_password("svc", "corrupt"),
        Err(SecretStoreError::UnsupportedItem)
    );
    let reads_after_corrupt = backend.read_count();

    backend.insert_raw(&target3, b"repaired-utf8".to_vec());
    assert_eq!(
        store.read_password("svc", "corrupt").unwrap(),
        Some("repaired-utf8".to_owned())
    );
    assert_eq!(backend.read_count(), reads_after_corrupt + 1);

    // 5. 写入报错与删除报错均必须清除旧缓存，不得残留过期正缓存或伪造负缓存。
    store.set_password("v1", "svc", "flaky").unwrap();
    assert_eq!(
        store.read_password("svc", "flaky").unwrap(),
        Some("v1".to_owned())
    );

    backend.set_write_error(Some(SecretStoreError::Exit(1312)));
    assert_eq!(
        store.set_password("v2", "svc", "flaky"),
        Err(SecretStoreError::Exit(1312))
    );
    backend.set_write_error(None);

    let reads_before = backend.read_count();
    assert_eq!(
        store.read_password("svc", "flaky").unwrap(),
        Some("v1".to_owned())
    );
    assert_eq!(backend.read_count(), reads_before + 1);

    backend.set_delete_error(Some(SecretStoreError::Exit(5)));
    assert_eq!(
        store.try_remove_password("svc", "flaky"),
        Err(SecretStoreError::Exit(5))
    );
    backend.set_delete_error(None);

    let reads_before_after_del_err = backend.read_count();
    assert_eq!(
        store.read_password("svc", "flaky").unwrap(),
        Some("v1".to_owned())
    );
    assert_eq!(backend.read_count(), reads_before_after_del_err + 1);

    // 删除不存在条目返回 `Ok(())` 并建立负缓存。
    store.try_remove_password("svc", "never-existed").unwrap();
    let reads_before_neg = backend.read_count();
    assert_eq!(store.read_password("svc", "never-existed").unwrap(), None);
    assert_eq!(backend.read_count(), reads_before_neg);
}

#[test]
fn conditional_write_and_delete_bypass_stale_cache_and_handle_external_races() {
    let backend = MemoryFaultBackend::new();
    let store = test_store("SpookyTest/cond/", Arc::clone(&backend));
    let target = encode_target_name("SpookyTest/cond/", "svc", "acct").unwrap();

    // 1. 先建立负缓存，再由外部写入条目：`set_password_if_absent` 必须穿透缓存并拒绝覆盖。
    assert_eq!(store.read_password("svc", "acct").unwrap(), None);
    backend.insert_raw(&target, b"external-secret".to_vec());

    assert!(
        !store
            .set_password_if_absent("should-not-overwrite", "svc", "acct")
            .unwrap()
    );
    assert_eq!(backend.read_raw(&target), Some(b"external-secret".to_vec()));
    assert_eq!(
        store.read_password("svc", "acct").unwrap(),
        Some("external-secret".to_owned())
    );

    // 2. 外部删除后虽然本地残留正缓存，`set_password_if_absent` 穿透发现缺失并成功写入。
    backend.remove_raw(&target);
    assert!(
        store
            .set_password_if_absent("fresh-secret", "svc", "acct")
            .unwrap()
    );
    assert_eq!(backend.read_raw(&target), Some(b"fresh-secret".to_vec()));
    assert_eq!(
        store.read_password("svc", "acct").unwrap(),
        Some("fresh-secret".to_owned())
    );

    // 3. 外部将条目替换为非 UTF-8 载荷时，`set_password_if_absent` 视作已存在绝不覆盖，且不污染缓存。
    backend.insert_raw(&target, vec![0xFF, 0x00, 0xFE]);
    assert!(
        !store
            .set_password_if_absent("must-not-clobber-corrupt", "svc", "acct")
            .unwrap()
    );
    assert_eq!(backend.read_raw(&target), Some(vec![0xFF, 0x00, 0xFE]));
    assert_eq!(
        store.read_password("svc", "acct"),
        Err(SecretStoreError::UnsupportedItem)
    );

    // 4. `remove_password_if_matching` 面对非 UTF-8 载荷报错且保留条目。
    assert_eq!(
        store.remove_password_if_matching("anything", "svc", "acct"),
        Err(SecretStoreError::UnsupportedItem)
    );
    assert_eq!(backend.read_raw(&target), Some(vec![0xFF, 0x00, 0xFE]));

    // 5. 缓存值为 `v1` 但外部已轮换为 `v2` 时，`remove_password_if_matching("v1")` 穿透发现不匹配且刷新缓存为 `v2`。
    store.set_password("v1", "svc", "acct").unwrap();
    backend.insert_raw(&target, b"v2".to_vec());

    assert!(
        !store
            .remove_password_if_matching("v1", "svc", "acct")
            .unwrap()
    );
    assert_eq!(backend.read_raw(&target), Some(b"v2".to_vec()));
    assert_eq!(
        store.read_password("svc", "acct").unwrap(),
        Some("v2".to_owned())
    );

    // 6. 读与删之间被外部进程抢先删除时，返回 `Ok(false)` 并写入负缓存。
    let target_for_hook = target.clone();
    backend.set_before_delete_once(move |entries| {
        entries.remove(&target_for_hook.to_lowercase());
    });

    assert!(
        !store
            .remove_password_if_matching("v2", "svc", "acct")
            .unwrap()
    );
    assert_eq!(store.read_password("svc", "acct").unwrap(), None);

    // 7. 值匹配且删除成功返回 `Ok(true)`；删除失败报错并清除缓存、保留原条目。
    store.set_password("v3", "svc", "acct").unwrap();
    backend.set_delete_error(Some(SecretStoreError::Exit(19)));

    assert_eq!(
        store.remove_password_if_matching("v3", "svc", "acct"),
        Err(SecretStoreError::Exit(19))
    );
    backend.set_delete_error(None);
    assert_eq!(backend.read_raw(&target), Some(b"v3".to_vec()));

    assert!(
        store
            .remove_password_if_matching("v3", "svc", "acct")
            .unwrap()
    );
    assert_eq!(backend.read_raw(&target), None);
    assert_eq!(store.read_password("svc", "acct").unwrap(), None);

    // 8. 故障点移位：`set_password_if_absent` 在读阶段或写阶段报错、`remove_password_if_matching` 在读阶段报错时均不留脏缓存。
    let writes_before = backend.write_count();
    backend.set_read_error(Some(SecretStoreError::Exit(5)));
    assert_eq!(
        store.set_password_if_absent("candidate", "svc", "acct"),
        Err(SecretStoreError::Exit(5))
    );
    assert_eq!(backend.write_count(), writes_before);

    let deletes_before = backend.delete_count();
    assert_eq!(
        store.remove_password_if_matching("candidate", "svc", "acct"),
        Err(SecretStoreError::Exit(5))
    );
    assert_eq!(backend.delete_count(), deletes_before);
    backend.set_read_error(None);

    backend.set_write_error(Some(SecretStoreError::Exit(14)));
    assert_eq!(
        store.set_password_if_absent("candidate", "svc", "acct"),
        Err(SecretStoreError::Exit(14))
    );
    backend.set_write_error(None);

    // 写入报错后缓存已清除，外部随后写入条目时可立即穿透读出。
    backend.insert_raw(&target, b"after-write-fail".to_vec());
    assert_eq!(
        store.read_password("svc", "acct").unwrap(),
        Some("after-write-fail".to_owned())
    );
}

#[test]
fn list_accounts_and_move_items_isolate_wildcards_prevent_overwrite_and_handle_faults() {
    let backend = MemoryFaultBackend::new();
    let store = test_store("SpookyTest/move/", Arc::clone(&backend));

    // 构造容易触发通配符逃逸、斜杠越界与大小写碰撞的服务名集合。
    store.set_password("p-a", "svc*a", "zeta").unwrap();
    store.set_password("p-b", "svc*a", "alpha").unwrap();
    store.set_password("p-empty", "svc*a", "").unwrap();
    store.set_password("p-other", "svcXa", "intruder").unwrap();
    store.set_password("p-sub", "svc*a/sub", "nested").unwrap();
    store.set_password("p-case", "SVC*A", "upper").unwrap();

    // 注入外来伪造条目，确认枚举解码时被严格过滤。
    backend.insert_raw("SpookyTest/move/svc%2Aa/extra/slash", b"noise".to_vec());
    backend.insert_raw("SpookyTest/move/svc%2Aa/%61", b"non-canonical".to_vec());

    assert_eq!(
        store.list_accounts("svc*a").unwrap(),
        vec!["".to_owned(), "alpha".to_owned(), "zeta".to_owned()]
    );
    assert_eq!(
        store.list_accounts("SVC*A").unwrap(),
        vec!["upper".to_owned()]
    );
    assert_eq!(
        store.list_accounts("absent-svc").unwrap(),
        Vec::<String>::new()
    );

    // 枚举底层报错透传 `SecretStoreError`。
    backend.set_enumerate_error(Some(SecretStoreError::Exit(1312)));
    assert_eq!(
        store.list_accounts("svc*a"),
        Err(SecretStoreError::Exit(1312))
    );
    backend.set_enumerate_error(None);

    // 源与目标相同时直接短路，不触达底层后端。
    let enum_before = backend.enumerate_count();
    store.move_items("svc*a", "svc*a");
    assert_eq!(backend.enumerate_count(), enum_before);

    // 构造跨服务迁移对抗场景：
    // - `normal`：正常迁移；
    // - `after_neg`：源条目先前被负缓存，后由外部写入，仍须穿透迁移；
    // - `occupied`：目标已有外部写入的条目（即使本地曾负缓存目标），绝不覆盖且保留源；
    // - `dest_read_fail`：目标读取报错，必须跳过并保留源；
    // - `dest_write_fail`：目标写入报错，必须保留源且清除目标缓存；
    // - `src_delete_fail`：目标写入成功但源删除报错，目标保留新值且源缓存被清除。
    let src = "com.rakuyo.spooky.remote.old";
    let dst = "com.rakuyo.spooky.remote.new";

    store.set_password("pw-normal", src, "normal").unwrap();

    assert_eq!(store.read_password(src, "after_neg").unwrap(), None);
    let src_after_neg = encode_target_name("SpookyTest/move/", src, "after_neg").unwrap();
    backend.insert_raw(&src_after_neg, b"pw-after-neg".to_vec());

    store.set_password("pw-src-occ", src, "occupied").unwrap();
    assert_eq!(store.read_password(dst, "occupied").unwrap(), None);
    let dst_occupied = encode_target_name("SpookyTest/move/", dst, "occupied").unwrap();
    backend.insert_raw(&dst_occupied, b"pw-dst-existing".to_vec());

    store
        .set_password("pw-read-fail", src, "dest_read_fail")
        .unwrap();
    let dst_read_fail = encode_target_name("SpookyTest/move/", dst, "dest_read_fail").unwrap();
    backend.set_read_error_for(&dst_read_fail, Some(SecretStoreError::Exit(5)));

    store
        .set_password("pw-write-fail", src, "dest_write_fail")
        .unwrap();
    let dst_write_fail = encode_target_name("SpookyTest/move/", dst, "dest_write_fail").unwrap();
    backend.set_write_error_for(&dst_write_fail, Some(SecretStoreError::Exit(14)));

    store
        .set_password("pw-del-fail", src, "src_delete_fail")
        .unwrap();
    let src_del_fail = encode_target_name("SpookyTest/move/", src, "src_delete_fail").unwrap();
    backend.set_delete_error_for(&src_del_fail, Some(SecretStoreError::Exit(32)));

    store.move_items(src, dst);

    // 清除定向故障后逐项核对最终真实存储与缓存一致性。
    backend.set_read_error_for(&dst_read_fail, None);
    backend.set_write_error_for(&dst_write_fail, None);
    backend.set_delete_error_for(&src_del_fail, None);

    // `normal` 与 `after_neg` 迁移完成且源已删。
    assert_eq!(
        store.read_password(dst, "normal").unwrap(),
        Some("pw-normal".to_owned())
    );
    assert_eq!(store.read_password(src, "normal").unwrap(), None);

    assert_eq!(
        store.read_password(dst, "after_neg").unwrap(),
        Some("pw-after-neg".to_owned())
    );
    assert_eq!(store.read_password(src, "after_neg").unwrap(), None);

    // `occupied` 目标不被覆盖且源完整保留。
    assert_eq!(
        store.read_password(dst, "occupied").unwrap(),
        Some("pw-dst-existing".to_owned())
    );
    assert_eq!(
        store.read_password(src, "occupied").unwrap(),
        Some("pw-src-occ".to_owned())
    );

    // `dest_read_fail` 与 `dest_write_fail` 均跳过并保留源，且目标未被写入负缓存或脏值。
    assert_eq!(
        store.read_password(src, "dest_read_fail").unwrap(),
        Some("pw-read-fail".to_owned())
    );
    assert_eq!(store.read_password(dst, "dest_read_fail").unwrap(), None);

    assert_eq!(
        store.read_password(src, "dest_write_fail").unwrap(),
        Some("pw-write-fail".to_owned())
    );
    assert_eq!(store.read_password(dst, "dest_write_fail").unwrap(), None);

    // `src_delete_fail` 目标已成功写入，源条目仍存在且能再次穿透读回。
    assert_eq!(
        store.read_password(dst, "src_delete_fail").unwrap(),
        Some("pw-del-fail".to_owned())
    );
    assert_eq!(
        store.read_password(src, "src_delete_fail").unwrap(),
        Some("pw-del-fail".to_owned())
    );

    // 其他无关服务完全不受影响。
    assert_eq!(
        store.read_password("svc*a", "alpha").unwrap(),
        Some("p-b".to_owned())
    );
    assert_eq!(
        store.read_password("svcXa", "intruder").unwrap(),
        Some("p-other".to_owned())
    );
}

#[test]
fn concurrent_conditional_operations_are_serialized_without_toctou() {
    let backend = MemoryFaultBackend::new();
    let store_a = Arc::new(test_store("SpookyTest/conc/", Arc::clone(&backend)));
    let store_b = Arc::new(test_store("SpookyTest/conc/", Arc::clone(&backend)));

    // 8 个线程经两个不同实例同时抢占 `set_password_if_absent`，进程级操作锁确保仅 1 个线程胜出。
    let worker_count = 8usize;
    let barrier = Arc::new(Barrier::new(worker_count));
    let mut handles = Vec::with_capacity(worker_count);

    for idx in 0..worker_count {
        let store = if idx % 2 == 0 {
            Arc::clone(&store_a)
        } else {
            Arc::clone(&store_b)
        };
        let barrier = Arc::clone(&barrier);

        handles.push(thread::spawn(move || {
            let candidate = format!("secret-{idx}");
            barrier.wait();

            let inserted = store
                .set_password_if_absent(&candidate, "svc-race", "acct-race")
                .expect("concurrent set_password_if_absent must not fail");

            (inserted, candidate)
        }));
    }

    let mut winners = Vec::new();

    for handle in handles {
        let (inserted, candidate) = handle.join().expect("worker thread must not panic");

        if inserted {
            winners.push(candidate);
        }
    }

    assert_eq!(winners.len(), 1);

    let winner_secret = winners.pop().unwrap();
    assert_eq!(
        store_a.read_password("svc-race", "acct-race").unwrap(),
        Some(winner_secret.clone())
    );

    // 8 个线程同时以胜出密码调用 `remove_password_if_matching`，仅 1 个线程返回 `Ok(true)`。
    let barrier = Arc::new(Barrier::new(worker_count));
    let mut remove_handles = Vec::with_capacity(worker_count);

    for idx in 0..worker_count {
        let store = if idx % 2 == 0 {
            Arc::clone(&store_a)
        } else {
            Arc::clone(&store_b)
        };
        let barrier = Arc::clone(&barrier);
        let expected = winner_secret.clone();

        remove_handles.push(thread::spawn(move || {
            barrier.wait();

            store
                .remove_password_if_matching(&expected, "svc-race", "acct-race")
                .expect("concurrent remove_password_if_matching must not fail")
        }));
    }

    let removed_count = remove_handles
        .into_iter()
        .map(|handle| usize::from(handle.join().expect("worker thread must not panic")))
        .sum::<usize>();

    assert_eq!(removed_count, 1);
    assert_eq!(
        store_b.read_password("svc-race", "acct-race").unwrap(),
        None
    );
}

#[test]
fn debug_output_redacts_secrets_and_zeroize_helpers_clear_buffers() {
    let backend = MemoryFaultBackend::new();
    let store = test_store("SpookyTest/redact/", Arc::clone(&backend));
    let secret = "ghp_super_sensitive_token_987654321";

    store
        .set_password(secret, "com.rakuyo.spooky.hosting", "acct-secret")
        .unwrap();

    let store_debug = format!("{store:?}");
    assert!(!store_debug.contains(secret));
    assert!(!store_debug.contains("acct-secret"));
    assert!(store_debug.contains("SpookyTest/redact/"));

    let mut raw_bytes = secret.as_bytes().to_vec();
    zeroize_bytes(&mut raw_bytes);
    assert!(raw_bytes.iter().all(|&byte| byte == 0));

    let mut raw_wide: Vec<u16> = secret.encode_utf16().collect();
    zeroize_u16(&mut raw_wide);
    assert!(raw_wide.iter().all(|&unit| unit == 0));

    let bytes_guard = ZeroizingBytes::new(b"secret-blob".to_vec());
    assert_eq!(bytes_guard.len(), 11);
    assert!(!format!("{bytes_guard:?}").contains("secret-blob"));

    let wide_guard = ZeroizingWideString::from_str_nul("secret-wide");
    assert_eq!(wide_guard.len(), "secret-wide".len() + 1);
    assert!(!format!("{wide_guard:?}").contains("secret-wide"));

    let surrogate_wide = ZeroizingWideString::from_str_nul("secret-🚀");
    assert_eq!(surrogate_wide.len(), "secret-".len() + 2 + 1);
}

#[test]
fn case_insensitive_namespace_prefix_aligns_read_list_and_move() {
    let backend = MemoryFaultBackend::new();
    let default_store = test_store(DEFAULT_NAMESPACE_PREFIX, Arc::clone(&backend));

    // 1. 默认 `"Spooky/"` 前缀下，底层存在 `"spooky/..."` 与 `"SPOOKY/..."` 条目时，点查、枚举与迁移完全一致。
    let src = "com.rakuyo.spooky.remote/dev";
    let dst = "com.rakuyo.spooky.remote/prod";
    let enc_src = encode_component(src);

    backend.insert_raw(
        &format!("spooky/{enc_src}/{}", encode_component("acct-lower")),
        b"pw-lower".to_vec(),
    );
    backend.insert_raw(
        &format!("SPOOKY/{enc_src}/{}", encode_component("acct*upper")),
        b"pw-upper".to_vec(),
    );

    // 非规范服务名 / 账户名编码即便前缀大小写匹配，仍必须被严格过滤。
    backend.insert_raw(
        &format!("SPOOKY/UPPER/{}", encode_component("bad")),
        b"x".to_vec(),
    );
    backend.insert_raw(&format!("spooky/{enc_src}/%61"), b"non-canonical".to_vec());

    assert_eq!(
        default_store.read_password(src, "acct-lower").unwrap(),
        Some("pw-lower".to_owned())
    );
    assert_eq!(
        default_store.read_password(src, "acct*upper").unwrap(),
        Some("pw-upper".to_owned())
    );
    assert_eq!(
        default_store.list_accounts(src).unwrap(),
        vec!["acct*upper".to_owned(), "acct-lower".to_owned()]
    );

    default_store.move_items(src, dst);

    assert_eq!(
        default_store.list_accounts(src).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        default_store.list_accounts(dst).unwrap(),
        vec!["acct*upper".to_owned(), "acct-lower".to_owned()]
    );
    assert_eq!(
        default_store.read_password(dst, "acct-lower").unwrap(),
        Some("pw-lower".to_owned())
    );
    assert_eq!(
        default_store.read_password(dst, "acct*upper").unwrap(),
        Some("pw-upper".to_owned())
    );

    // 2. 混合大小写与非 ASCII 自定义前缀：不同大小写与不同 UTF-8 字节长度（如 Kelvin `\u{212A}` vs `k`）均安全剥离。
    let custom_prefix = "SpookyTest/Alpha-Ä/";
    let custom_backend = MemoryFaultBackend::new();
    let custom_store = test_store(custom_prefix, Arc::clone(&custom_backend));

    custom_backend.insert_raw("spookytest/alpha-ä/svc/acct1", b"p1".to_vec());
    custom_backend.insert_raw("SPOOKYTEST/ALPHA-Ä/svc/acct2", b"p2".to_vec());

    assert_eq!(
        custom_store.read_password("svc", "acct1").unwrap(),
        Some("p1".to_owned())
    );
    assert_eq!(
        custom_store.read_password("svc", "acct2").unwrap(),
        Some("p2".to_owned())
    );
    assert_eq!(
        custom_store.list_accounts("svc").unwrap(),
        vec!["acct1".to_owned(), "acct2".to_owned()]
    );

    custom_store.move_items("svc", "svc-moved");
    assert_eq!(
        custom_store.list_accounts("svc").unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        custom_store.list_accounts("svc-moved").unwrap(),
        vec!["acct1".to_owned(), "acct2".to_owned()]
    );

    // UTF-8 字节数不同的大小写对应字符（`\u{212A}` 为 3 字节、`k` 为 1 字节）绝不触发切片边界 panic。
    assert_eq!(
        decode_target_name("Spooky/\u{212A}/", "spooky/k/svc/acct"),
        Some(("svc".to_owned(), "acct".to_owned()))
    );
    assert_eq!(
        decode_target_name("Spooky/k/", "spooky/\u{212A}/svc/acct"),
        Some(("svc".to_owned(), "acct".to_owned()))
    );
    assert_eq!(decode_target_name("Spooky/", "SPOOKY/SVC/acct"), None);
    assert_eq!(decode_target_name("Spooky/", "spoo"), None);
}

#[test]
fn chunked_credentials_roundtrip_and_cleanup_across_full_lifecycle() {
    let backend = MemoryFaultBackend::new();
    let store = test_store("SpookyTest/chunked/", Arc::clone(&backend));

    // 1. 多字节 UTF-8 跨越 2560 字节分片边界，确保重组后完整无损。
    let large_utf8_v1 = format!("v1-{}-tail", "中".repeat(2_500));
    assert!(large_utf8_v1.len() > MAX_CREDENTIAL_BLOB_BYTES * 2);

    store
        .set_password(&large_utf8_v1, "svc-oauth", "alice")
        .expect("password above 2560 bytes must be stored via chunking");

    // 穿透缓存读取与 `list_accounts` 均应表现透明，且不将辅助分片暴露为假账号。
    store.invalidate_cached_password("svc-oauth", "alice");
    assert_eq!(
        store.read_password("svc-oauth", "alice").unwrap(),
        Some(large_utf8_v1.clone())
    );
    assert_eq!(
        store.list_accounts("svc-oauth").unwrap(),
        vec!["alice".to_owned()]
    );

    let base_target = encode_target_name("SpookyTest/chunked/", "svc-oauth", "alice").unwrap();
    let v1_chunks = backend
        .enumerate_targets(&format!("{base_target}#part.*"))
        .unwrap();
    assert_eq!(
        v1_chunks.len(),
        large_utf8_v1.len().div_ceil(MAX_CREDENTIAL_BLOB_BYTES)
    );

    // 2. 分片覆写中途故障移位：第 2 片写入失败时回滚第 1 片，旧分片 v1 与主条目完整无损。
    let large_utf8_v2 = format!("v2-{}-end", "👻".repeat(1_000));
    assert!(large_utf8_v2.len() > MAX_CREDENTIAL_BLOB_BYTES);

    backend.fail_on_nth_write(2, SecretStoreError::Exit(14));
    assert_eq!(
        store.set_password(&large_utf8_v2, "svc-oauth", "alice"),
        Err(SecretStoreError::Exit(14))
    );

    assert_eq!(
        store.read_password("svc-oauth", "alice").unwrap(),
        Some(large_utf8_v1.clone())
    );
    assert_eq!(
        backend
            .enumerate_targets(&format!("{base_target}#part.*"))
            .unwrap()
            .len(),
        v1_chunks.len(),
        "failed mid-chunk overwrite must roll back new chunks without touching old chunks"
    );

    // 3. 主条目清单写入失败时回滚全部新分片，旧分片 v1 仍完整可读。
    let v2_chunk_count = large_utf8_v2.len().div_ceil(MAX_CREDENTIAL_BLOB_BYTES);
    backend.fail_on_nth_write(v2_chunk_count + 1, SecretStoreError::Exit(19));
    assert_eq!(
        store.set_password(&large_utf8_v2, "svc-oauth", "alice"),
        Err(SecretStoreError::Exit(19))
    );

    assert_eq!(
        store.read_password("svc-oauth", "alice").unwrap(),
        Some(large_utf8_v1.clone())
    );
    assert_eq!(
        backend
            .enumerate_targets(&format!("{base_target}#part.*"))
            .unwrap()
            .len(),
        v1_chunks.len(),
        "failed manifest write must roll back all new chunks"
    );

    // 4. 分片覆写成功（旧分片数 > 新分片数）：新值可读且旧世代全部分片被清理。
    store
        .set_password(&large_utf8_v2, "svc-oauth", "alice")
        .unwrap();
    store.invalidate_cached_password("svc-oauth", "alice");
    assert_eq!(
        store.read_password("svc-oauth", "alice").unwrap(),
        Some(large_utf8_v2.clone())
    );
    assert_eq!(
        backend
            .enumerate_targets(&format!("{base_target}#part.*"))
            .unwrap()
            .len(),
        v2_chunk_count
    );

    // 5. `remove_password_if_matching` 与 `set_password_if_absent` 对分片条目对称生效。
    assert!(
        !store
            .set_password_if_absent("nope", "svc-oauth", "alice")
            .unwrap()
    );
    assert!(
        !store
            .remove_password_if_matching("wrong-token", "svc-oauth", "alice")
            .unwrap()
    );
    assert!(
        store
            .remove_password_if_matching(&large_utf8_v2, "svc-oauth", "alice")
            .unwrap()
    );
    assert_eq!(store.read_password("svc-oauth", "alice").unwrap(), None);
    assert!(
        backend
            .enumerate_targets(&format!("{base_target}#part.*"))
            .unwrap()
            .is_empty(),
        "conditional delete must remove all chunks"
    );

    // 6. `set_password_if_absent` 支持写入分片密码，随后写入小密码覆写时同步清理旧分片。
    assert!(
        store
            .set_password_if_absent(&large_utf8_v2, "svc-oauth", "alice")
            .unwrap()
    );
    store
        .set_password("small-token", "svc-oauth", "alice")
        .unwrap();
    store.invalidate_cached_password("svc-oauth", "alice");
    assert_eq!(
        store.read_password("svc-oauth", "alice").unwrap(),
        Some("small-token".to_owned())
    );
    assert!(
        backend
            .enumerate_targets(&format!("{base_target}#part.*"))
            .unwrap()
            .is_empty(),
        "expected no leftover chunks after shrinking overwrite"
    );

    // 7. 跨服务迁移分片密码：目标完整落盘且源主条目与源分片全部删除。
    let migrated_secret = format!("move-{}", "x".repeat(MAX_CREDENTIAL_BLOB_BYTES * 2 + 17));
    store
        .set_password(&migrated_secret, "svc-src", "bob")
        .unwrap();
    store.move_items("svc-src", "svc-dst");

    store.invalidate_cached_password("svc-dst", "bob");
    assert_eq!(
        store.read_password("svc-dst", "bob").unwrap(),
        Some(migrated_secret)
    );
    assert_eq!(store.read_password("svc-src", "bob").unwrap(), None);

    let src_target = encode_target_name("SpookyTest/chunked/", "svc-src", "bob").unwrap();
    assert!(
        backend
            .enumerate_targets(&format!("{src_target}#part.*"))
            .unwrap()
            .is_empty(),
        "move_items must delete source chunks after migration"
    );
    assert_eq!(backend.active_lock_count(), 0);
}

#[test]
fn rejects_embedded_nul_utf16le_entries_and_recovers_corrupted_items_with_orphan_chunks() {
    let backend = MemoryFaultBackend::new();
    let store = test_store("SpookyTest/dirty/", Arc::clone(&backend));

    // 1. 正常明文禁止包含内嵌 NUL 字节。
    assert_eq!(
        store.set_password("bad\0token", "svc", "nul-pw"),
        Err(SecretStoreError::UnsupportedItem)
    );

    // 2. 模拟控制面板写入 ASCII UTF-16LE（`"g\0h\0p\0..."`），不得作为合法密码透出。
    let target = encode_target_name("SpookyTest/dirty/", "svc", "cp-edited").unwrap();
    backend.insert_raw(&target, b"g\0h\0p\0_\0t\0o\0k\0e\0n\0".to_vec());
    backend.insert_raw(&format!("{target}#part.stale.0"), b"orphan-chunk".to_vec());

    assert_eq!(
        store.read_password("svc", "cp-edited"),
        Err(SecretStoreError::UnsupportedItem)
    );
    assert_eq!(
        store.remove_password_if_matching("ghp_token", "svc", "cp-edited"),
        Err(SecretStoreError::UnsupportedItem)
    );

    // 3. 损坏条目必须可被 `set_password` 覆写并清理残留分片。
    store
        .set_password("fresh-valid-token", "svc", "cp-edited")
        .expect("set_password must recover corrupted entry");
    assert_eq!(
        store.read_password("svc", "cp-edited").unwrap(),
        Some("fresh-valid-token".to_owned())
    );
    assert!(
        backend
            .enumerate_targets(&format!("{target}#part.*"))
            .unwrap()
            .is_empty(),
        "set_password must clean orphan chunks from corrupted entry"
    );

    // 4. 分片残缺（丢失中间分片）时读取报错，且 `try_remove_password` 彻底清除主条目与残余分片。
    let partial_target = encode_target_name("SpookyTest/dirty/", "svc", "partial").unwrap();
    let manifest = ChunkManifest {
        generation: "deadbeef01234567".to_owned(),
        count: 2,
        total_len: MAX_CREDENTIAL_BLOB_BYTES + 10,
    };
    backend.insert_raw(&partial_target, manifest.encode());
    backend.insert_raw(
        &format!("{partial_target}#part.deadbeef01234567.0"),
        vec![b'a'; MAX_CREDENTIAL_BLOB_BYTES],
    );

    assert_eq!(
        store.read_password("svc", "partial"),
        Err(SecretStoreError::UnsupportedItem)
    );
    store
        .try_remove_password("svc", "partial")
        .expect("try_remove_password must clear broken chunked entry");
    assert_eq!(backend.read_raw(&partial_target), None);
    assert!(
        backend
            .enumerate_targets(&format!("{partial_target}#part.*"))
            .unwrap()
            .is_empty()
    );

    // 5. 遇 `UnsupportedItem` 源条目（如 UTF-16LE 控制面板条目或残缺分片）时，`move_items` 必须跳过迁移，
    // 完整保留源条目与分片原状，且严禁写入负缓存导致后续 `read_password` 静默返回 `Ok(None)`。
    let src_corrupt = encode_target_name("SpookyTest/dirty/", "svc-old", "broken").unwrap();
    let corrupt_bytes = b"g\0h\0p\0_\0d\0i\0r\0t\0y\0".to_vec();
    let corrupt_chunk = format!("{src_corrupt}#part.old.0");
    backend.insert_raw(&src_corrupt, corrupt_bytes.clone());
    backend.insert_raw(&corrupt_chunk, b"stale".to_vec());

    store.move_items("svc-old", "svc-new");

    assert_eq!(store.read_password("svc-new", "broken").unwrap(), None);
    assert_eq!(backend.read_raw(&src_corrupt), Some(corrupt_bytes));
    assert_eq!(backend.read_raw(&corrupt_chunk), Some(b"stale".to_vec()));
    assert_eq!(
        store.read_password("svc-old", "broken"),
        Err(SecretStoreError::UnsupportedItem)
    );

    // 显式调用 `try_remove_password` 后，才清除该不可读源条目及其残留分片。
    store.try_remove_password("svc-old", "broken").unwrap();
    assert_eq!(backend.read_raw(&src_corrupt), None);
    assert!(
        backend
            .enumerate_targets(&format!("{src_corrupt}#part.*"))
            .unwrap()
            .is_empty()
    );

    // 6. 残缺分片源条目在 `move_items` 时同样必须保留原状且不写入负缓存。
    let src_partial = encode_target_name("SpookyTest/dirty/", "svc-old", "partial-move").unwrap();
    let partial_manifest = ChunkManifest {
        generation: "0123456789abcdef".to_owned(),
        count: 2,
        total_len: MAX_CREDENTIAL_BLOB_BYTES + 8,
    };
    let partial_chunk0 = format!("{src_partial}#part.0123456789abcdef.0");
    backend.insert_raw(&src_partial, partial_manifest.encode());
    backend.insert_raw(&partial_chunk0, vec![b'z'; MAX_CREDENTIAL_BLOB_BYTES]);

    store.move_items("svc-old", "svc-new");

    assert_eq!(
        store.read_password("svc-new", "partial-move").unwrap(),
        None
    );
    assert_eq!(
        backend.read_raw(&src_partial),
        Some(partial_manifest.encode())
    );
    assert_eq!(
        backend.read_raw(&partial_chunk0),
        Some(vec![b'z'; MAX_CREDENTIAL_BLOB_BYTES])
    );
    assert_eq!(
        store.read_password("svc-old", "partial-move"),
        Err(SecretStoreError::UnsupportedItem)
    );
}

#[test]
fn orphan_chunks_from_transient_delete_failure_converge_on_overwrite_delete_and_move() {
    let backend = MemoryFaultBackend::new();
    let store = test_store("SpookyTest/orphan/", Arc::clone(&backend));

    let large_v1 = format!("v1-{}", "a".repeat(MAX_CREDENTIAL_BLOB_BYTES + 128));
    let large_v2 = format!("v2-{}", "b".repeat(MAX_CREDENTIAL_BLOB_BYTES + 256));

    // 1. 分片覆写为 `Inline` 时遭遇删片瞬时失败，遗留历史明文孤儿分片；后续再次覆写为 `Inline` 必须收敛清扫。
    let target_inline = encode_target_name("SpookyTest/orphan/", "svc", "re-inline").unwrap();
    store.set_password(&large_v1, "svc", "re-inline").unwrap();
    let v1_chunks = backend
        .enumerate_targets(&format!("{target_inline}#part.*"))
        .unwrap();
    assert_eq!(v1_chunks.len(), 2);

    backend.set_delete_error(Some(SecretStoreError::Exit(5)));
    store.set_password("inline-1", "svc", "re-inline").unwrap();
    backend.set_delete_error(None);
    assert_eq!(
        backend
            .enumerate_targets(&format!("{target_inline}#part.*"))
            .unwrap()
            .len(),
        2
    );

    store.set_password("inline-2", "svc", "re-inline").unwrap();
    assert!(
        backend
            .enumerate_targets(&format!("{target_inline}#part.*"))
            .unwrap()
            .is_empty(),
        "overwriting inline entry must sweep orphan chunks from earlier transient delete failure"
    );

    // 2. `Inline` 伴随孤儿分片后，再覆写为新世代 `Chunked`：必须清扫旧孤儿分片并完整保留新世代分片。
    let target_rechunk = encode_target_name("SpookyTest/orphan/", "svc", "re-chunk").unwrap();
    store.set_password(&large_v1, "svc", "re-chunk").unwrap();
    backend.set_delete_error(Some(SecretStoreError::Exit(5)));
    store.set_password("inline-mid", "svc", "re-chunk").unwrap();
    backend.set_delete_error(None);
    assert_eq!(
        backend
            .enumerate_targets(&format!("{target_rechunk}#part.*"))
            .unwrap()
            .len(),
        2
    );

    store.set_password(&large_v2, "svc", "re-chunk").unwrap();
    let remaining_rechunk = backend
        .enumerate_targets(&format!("{target_rechunk}#part.*"))
        .unwrap();
    assert_eq!(
        remaining_rechunk.len(),
        large_v2.len().div_ceil(MAX_CREDENTIAL_BLOB_BYTES),
        "overwriting into new chunked generation must sweep older orphan chunks"
    );
    store.invalidate_cached_password("svc", "re-chunk");
    assert_eq!(
        store.read_password("svc", "re-chunk").unwrap(),
        Some(large_v2.clone())
    );

    // 3. `try_remove_password` 删除 `Inline` 主条目时，必须一并清扫历史遗留孤儿分片。
    let target_del = encode_target_name("SpookyTest/orphan/", "svc", "del-inline").unwrap();
    store.set_password(&large_v1, "svc", "del-inline").unwrap();
    backend.set_delete_error(Some(SecretStoreError::Exit(5)));
    store
        .set_password("inline-del", "svc", "del-inline")
        .unwrap();
    backend.set_delete_error(None);
    assert!(
        !backend
            .enumerate_targets(&format!("{target_del}#part.*"))
            .unwrap()
            .is_empty()
    );

    store.try_remove_password("svc", "del-inline").unwrap();
    assert!(
        backend
            .enumerate_targets(&format!("{target_del}#part.*"))
            .unwrap()
            .is_empty(),
        "try_remove_password on inline entry must sweep orphan chunks"
    );

    // 4. `remove_password_if_matching` 删除成功（`Ok(true)`）时必须清扫历史孤儿分片；
    // 若在删前已被抢先移除返回 `Ok(false)`，则不误触其它分片。
    let target_cond = encode_target_name("SpookyTest/orphan/", "svc", "cond-inline").unwrap();
    store.set_password(&large_v1, "svc", "cond-inline").unwrap();
    backend.set_delete_error(Some(SecretStoreError::Exit(5)));
    store
        .set_password("inline-cond", "svc", "cond-inline")
        .unwrap();
    backend.set_delete_error(None);
    assert!(
        !backend
            .enumerate_targets(&format!("{target_cond}#part.*"))
            .unwrap()
            .is_empty()
    );

    assert!(
        store
            .remove_password_if_matching("inline-cond", "svc", "cond-inline")
            .unwrap()
    );
    assert!(
        backend
            .enumerate_targets(&format!("{target_cond}#part.*"))
            .unwrap()
            .is_empty(),
        "remove_password_if_matching must sweep orphan chunks when deletion succeeds"
    );

    let target_race = encode_target_name("SpookyTest/orphan/", "svc", "cond-race").unwrap();
    store
        .set_password("inline-race", "svc", "cond-race")
        .unwrap();
    let external_chunk = format!("{target_race}#part.external999.0");
    let target_race_clone = target_race.clone();
    let external_chunk_clone = external_chunk.clone();
    backend.set_before_delete_once(move |entries| {
        entries.remove(&target_race_clone.to_lowercase());
        entries.insert(
            external_chunk_clone.to_lowercase(),
            (external_chunk_clone, b"concurrent-chunk".to_vec()),
        );
    });

    assert!(
        !store
            .remove_password_if_matching("inline-race", "svc", "cond-race")
            .unwrap()
    );
    assert_eq!(
        backend.read_raw(&external_chunk),
        Some(b"concurrent-chunk".to_vec())
    );

    // 5. `move_items` 迁移 `Inline` 条目并删除源主条目后，必须清扫源条目下的历史孤儿分片。
    let target_move = encode_target_name("SpookyTest/orphan/", "svc-src", "move-inline").unwrap();
    store
        .set_password(&large_v1, "svc-src", "move-inline")
        .unwrap();
    backend.set_delete_error(Some(SecretStoreError::Exit(5)));
    store
        .set_password("inline-move", "svc-src", "move-inline")
        .unwrap();
    backend.set_delete_error(None);
    assert!(
        !backend
            .enumerate_targets(&format!("{target_move}#part.*"))
            .unwrap()
            .is_empty()
    );

    store.move_items("svc-src", "svc-dst");
    assert_eq!(
        store.read_password("svc-dst", "move-inline").unwrap(),
        Some("inline-move".to_owned())
    );
    assert!(
        backend
            .enumerate_targets(&format!("{target_move}#part.*"))
            .unwrap()
            .is_empty(),
        "move_items must sweep orphan chunks under source target after source deletion"
    );
}

#[test]
fn same_namespace_default_stores_share_process_cache_and_cross_process_lock_guards_ops() {
    // 1. 真实默认构造路径下，同命名空间（不区分大小写）共享进程级缓存，不同命名空间相互独立。
    let store_a = WindowsCredentialStore::with_namespace_prefix("SpookyTest/SharedCache/");
    let store_b = WindowsCredentialStore::with_namespace_prefix("spookytest/sharedcache/");
    let store_other = WindowsCredentialStore::with_namespace_prefix("SpookyTest/OtherNamespace/");

    assert!(Arc::ptr_eq(&store_a.cache, &store_b.cache));
    assert!(!Arc::ptr_eq(&store_a.cache, &store_other.cache));

    // 2. 共享缓存下实例 A 的负缓存会在实例 B 写入后立即更新，彻底消除同进程缓存脑裂。
    let backend = MemoryFaultBackend::new();
    let shared_a = WindowsCredentialStore::with_shared_cache_and_backend(
        "SpookyTest/SharedBehavior/",
        Arc::clone(&backend) as Arc<dyn CredentialBackend>,
    );
    let shared_b = WindowsCredentialStore::with_shared_cache_and_backend(
        "spookytest/sharedbehavior/",
        Arc::clone(&backend) as Arc<dyn CredentialBackend>,
    );

    assert_eq!(shared_a.read_password("svc", "acct").unwrap(), None);
    let locks_after_miss = backend.lock_count();
    assert_eq!(locks_after_miss, 1);

    // 缓存命中不触发跨进程锁系统调用。
    assert_eq!(shared_a.read_password("svc", "acct").unwrap(), None);
    assert_eq!(backend.lock_count(), locks_after_miss);

    // 实例 B 写入后，实例 A 立即看到最新值且无需手动失效缓存。
    shared_b
        .set_password("fresh-secret", "svc", "acct")
        .unwrap();
    assert_eq!(
        shared_a.read_password("svc", "acct").unwrap(),
        Some("fresh-secret".to_owned())
    );

    // 实例 B 删除后，实例 A 立即看到 `None`。
    shared_b.try_remove_password("svc", "acct").unwrap();
    assert_eq!(shared_a.read_password("svc", "acct").unwrap(), None);

    // 3. 跨进程锁获取失败时立即中止写删并不修改后端或污染缓存。
    backend.set_lock_error(Some(SecretStoreError::Exit(5)));
    assert_eq!(
        shared_b.set_password("blocked", "svc", "acct"),
        Err(SecretStoreError::Exit(5))
    );
    assert_eq!(
        shared_b.set_password_if_absent("blocked", "svc", "acct"),
        Err(SecretStoreError::Exit(5))
    );
    assert_eq!(
        shared_b.try_remove_password("svc", "acct"),
        Err(SecretStoreError::Exit(5))
    );
    assert_eq!(
        shared_b.remove_password_if_matching("blocked", "svc", "acct"),
        Err(SecretStoreError::Exit(5))
    );
    assert_eq!(
        shared_b.list_accounts("svc"),
        Err(SecretStoreError::Exit(5))
    );
    backend.set_lock_error(None);
    assert_eq!(backend.active_lock_count(), 0);

    // 4. 跨进程互斥锁命名大小写不敏感归一且格式安全。
    let name_a = cross_process_mutex_name("Spooky/");
    let name_b = cross_process_mutex_name("spooky/");
    let name_c = cross_process_mutex_name("SpookyOther/");

    assert_eq!(name_a, name_b);
    assert_ne!(name_a, name_c);
    assert!(name_a.starts_with(r"Local\Spooky.CredentialStore."));
    assert_eq!(name_a.len(), r"Local\Spooky.CredentialStore.".len() + 16);

    // 5. 原始指针擦零辅助函数对任意非空字节区间逐字节清零。
    let mut heap_secret = b"win32-cred-blob-secret".to_vec();

    // SAFETY: `heap_secret` 有效且长度匹配。
    unsafe {
        zeroize_raw_bytes(heap_secret.as_mut_ptr(), heap_secret.len());
    }

    assert!(heap_secret.iter().all(|&byte| byte == 0));
}

#[cfg(windows)]
mod windows_integration {
    use spooky_core::foundation::random_bytes;
    use spooky_core::platform::{SecretStoreError, SecretStorePort};

    use crate::credentials::win32::Win32CredentialBackend;
    use crate::credentials::{
        MAX_CREDENTIAL_BLOB_BYTES, MAX_TOTAL_CREDENTIAL_BYTES, WindowsCredentialStore,
    };

    /// 真机 Windows Credential Manager 测试清理守卫：无论通过或 panic 均清扫独立命名空间下的全部凭据。
    struct CredManNamespaceGuard {
        /// 本次测试独占的随机命名空间前缀。
        prefix: String,
    }

    impl CredManNamespaceGuard {
        /// 生成带 128 位随机十六进制标识的隔离命名空间前缀。
        fn new() -> Self {
            let bytes = random_bytes(16).expect("random_bytes must succeed for test namespace");
            let mut hex = String::with_capacity(bytes.len() * 2);

            for byte in bytes {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{byte:02x}");
            }

            Self {
                prefix: format!("SpookyTest/{hex}/"),
            }
        }

        /// 返回测试隔离前缀。
        fn prefix(&self) -> &str {
            &self.prefix
        }
    }

    impl Drop for CredManNamespaceGuard {
        fn drop(&mut self) {
            Win32CredentialBackend::default().delete_all_with_prefix(&self.prefix);
        }
    }

    #[test]
    fn real_credman_roundtrip_unicode_conditional_ops_enumeration_and_move() {
        let guard = CredManNamespaceGuard::new();
        let store = WindowsCredentialStore::with_namespace_prefix(guard.prefix());
        let peer = WindowsCredentialStore::with_namespace_prefix(guard.prefix());

        let service = "com.rakuyo.spooky.tests.https://git.example.com/a b/";
        let account = "账号 “a” \\ \"b\" *?%/it's";
        let secret = "{\"token\":\"口令 \\\\ \\\"x\\\" 🚀\"}\n第二行";

        // 1. 缺失条目读取返回 `Ok(None)`，删除不存在条目返回 `Ok(())`。
        assert_eq!(store.read_password(service, account).unwrap(), None);
        store.try_remove_password(service, account).unwrap();

        // 2. 写入、经另一独立实例穿透读回含中文与 Emoji 的 UTF-8 密文，以及空密码与 2560 字节边界。
        store.set_password(secret, service, account).unwrap();
        assert_eq!(
            store.read_password(service, account).unwrap(),
            Some(secret.to_owned())
        );
        assert_eq!(
            peer.read_password(service, account).unwrap(),
            Some(secret.to_owned())
        );

        store.set_password("", service, "empty-pw").unwrap();
        assert_eq!(
            peer.read_password(service, "empty-pw").unwrap(),
            Some(String::new())
        );

        let max_pw = "x".repeat(MAX_CREDENTIAL_BLOB_BYTES);
        store.set_password(&max_pw, service, "max-pw").unwrap();
        assert_eq!(peer.read_password(service, "max-pw").unwrap(), Some(max_pw));

        let chunked_pw = format!("oauth-{}", "中".repeat(1_000));
        store
            .set_password(&chunked_pw, service, "chunked-pw")
            .unwrap();
        assert_eq!(
            peer.read_password(service, "chunked-pw").unwrap(),
            Some(chunked_pw.clone())
        );

        let over_pw = "x".repeat(MAX_TOTAL_CREDENTIAL_BYTES + 1);
        assert_eq!(
            store.set_password(&over_pw, service, "max-pw"),
            Err(SecretStoreError::UnsupportedItem)
        );

        // 3. 更新替换与 `set_password_if_absent` 防覆盖。
        store.set_password("renewed", service, account).unwrap();
        peer.invalidate_cached_password(service, account);
        assert_eq!(
            peer.read_password(service, account).unwrap(),
            Some("renewed".to_owned())
        );

        assert!(
            !store
                .set_password_if_absent("should-not-replace", service, account)
                .unwrap()
        );
        assert!(
            store
                .set_password_if_absent("brand-new", service, "fresh-acct")
                .unwrap()
        );
        assert_eq!(
            peer.read_password(service, "fresh-acct").unwrap(),
            Some("brand-new".to_owned())
        );

        // 4. `remove_password_if_matching` 不匹配时保留、匹配时删除。
        assert!(
            !store
                .remove_password_if_matching("wrong", service, "fresh-acct")
                .unwrap()
        );
        assert!(
            store
                .remove_password_if_matching("brand-new", service, "fresh-acct")
                .unwrap()
        );
        peer.invalidate_cached_password(service, "fresh-acct");
        assert_eq!(peer.read_password(service, "fresh-acct").unwrap(), None);

        // 5. `list_accounts` 排序去重、通配符隔离与大小写区分。
        store.set_password("w1", "svc*wild", "b-acct").unwrap();
        store.set_password("w2", "svc*wild", "a-acct").unwrap();
        store.set_password("w3", "svc*wild", "").unwrap();
        store.set_password("other", "svcXwild", "alien").unwrap();
        store
            .set_password("upper", "SVC*WILD", "upper-acct")
            .unwrap();

        assert_eq!(
            peer.list_accounts("svc*wild").unwrap(),
            vec!["".to_owned(), "a-acct".to_owned(), "b-acct".to_owned()]
        );
        assert_eq!(
            peer.list_accounts("SVC*WILD").unwrap(),
            vec!["upper-acct".to_owned()]
        );

        // 6. `move_items` 迁移整个服务且跳过目标已占用的同名账户，同时绕过过期的源负缓存。
        let renamed = "com.rakuyo.spooky.tests.服务器 “b”";
        peer.set_password("keep-dest", renamed, "max-pw").unwrap();

        // 在 `store` 建立对 `source` 某新账户的负缓存，随后由 `peer` 写入，验证 `move_items` 仍可迁移。
        assert_eq!(store.read_password(service, "late-written").unwrap(), None);
        peer.set_password("late-secret", service, "late-written")
            .unwrap();

        store.move_items(service, renamed);

        let verifier = WindowsCredentialStore::with_namespace_prefix(guard.prefix());
        assert_eq!(
            verifier.read_password(renamed, account).unwrap(),
            Some("renewed".to_owned())
        );
        assert_eq!(
            verifier.read_password(renamed, "empty-pw").unwrap(),
            Some(String::new())
        );
        assert_eq!(
            verifier.read_password(renamed, "late-written").unwrap(),
            Some("late-secret".to_owned())
        );
        assert_eq!(
            verifier.read_password(renamed, "max-pw").unwrap(),
            Some("keep-dest".to_owned())
        );
        assert_eq!(
            verifier.read_password(renamed, "chunked-pw").unwrap(),
            Some(chunked_pw)
        );

        // 迁移成功的源条目应已删除，目标已占用的 `max-pw` 源条目必须保留。
        assert_eq!(verifier.read_password(service, account).unwrap(), None);
        assert_eq!(verifier.read_password(service, "empty-pw").unwrap(), None);
        assert_eq!(verifier.read_password(service, "chunked-pw").unwrap(), None);
        assert_eq!(
            verifier.read_password(service, "late-written").unwrap(),
            None
        );
        assert!(verifier.read_password(service, "max-pw").unwrap().is_some());

        // 7. 删除并验证清空。
        store.try_remove_password(renamed, account).unwrap();
        verifier.invalidate_cached_password(renamed, account);
        assert_eq!(verifier.read_password(renamed, account).unwrap(), None);
    }

    #[test]
    fn real_credman_case_insensitive_prefix_consistency() {
        let guard = CredManNamespaceGuard::new();
        let mixed_prefix = format!("{}MixedCase/", guard.prefix());
        let lower_prefix = mixed_prefix.to_lowercase();
        let upper_prefix = mixed_prefix.to_uppercase();

        let lower_writer = WindowsCredentialStore::with_namespace_prefix(lower_prefix);
        let upper_writer = WindowsCredentialStore::with_namespace_prefix(upper_prefix);
        let mixed_store = WindowsCredentialStore::with_namespace_prefix(mixed_prefix);

        let src = "com.rakuyo.spooky.tests.prefix-case/src";
        let dst = "com.rakuyo.spooky.tests.prefix-case/dst";

        // 分别用全小写与全大写前缀变体写入同服务的不同账户。
        lower_writer
            .set_password("pw-from-lower", src, "acct-lower")
            .unwrap();
        upper_writer
            .set_password("pw-from-upper", src, "acct-upper")
            .unwrap();

        // 混合大小写前缀实例的点查与枚举必须全部可见，不因前缀大小写差异漏项。
        assert_eq!(
            mixed_store.read_password(src, "acct-lower").unwrap(),
            Some("pw-from-lower".to_owned())
        );
        assert_eq!(
            mixed_store.read_password(src, "acct-upper").unwrap(),
            Some("pw-from-upper".to_owned())
        );
        assert_eq!(
            mixed_store.list_accounts(src).unwrap(),
            vec!["acct-lower".to_owned(), "acct-upper".to_owned()]
        );

        // 跨服务迁移必须将不同前缀大小写写入的全部条目一并迁移并清理源条目。
        mixed_store.move_items(src, dst);

        let verifier =
            WindowsCredentialStore::with_namespace_prefix(format!("{}MixedCase/", guard.prefix()));
        assert_eq!(verifier.list_accounts(src).unwrap(), Vec::<String>::new());
        assert_eq!(
            verifier.list_accounts(dst).unwrap(),
            vec!["acct-lower".to_owned(), "acct-upper".to_owned()]
        );
        assert_eq!(
            verifier.read_password(dst, "acct-lower").unwrap(),
            Some("pw-from-lower".to_owned())
        );
        assert_eq!(
            verifier.read_password(dst, "acct-upper").unwrap(),
            Some("pw-from-upper".to_owned())
        );
    }
}
