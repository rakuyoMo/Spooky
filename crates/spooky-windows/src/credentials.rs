//! Windows Credential Manager 安全凭据存储适配器（`SecretStorePort`）。

mod encoding;

#[cfg(windows)]
mod win32;

#[cfg(test)]
mod tests;

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use spooky_core::platform::{SecretStoreError, SecretStorePort};

pub use encoding::{
    DEFAULT_NAMESPACE_PREFIX, MAX_CREDENTIAL_BLOB_BYTES, MAX_GENERIC_TARGET_NAME_UTF16_LEN,
    MAX_TOTAL_CREDENTIAL_BYTES,
};

use encoding::{
    ChunkManifest, SecretString, ZeroizingBytes, chunk_belongs_to_generation, decode_target_name,
    encode_chunk_cleanup_filter, encode_chunk_target_name, encode_service_filter,
    encode_target_name, generate_chunk_generation, is_chunk_manifest_blob, is_chunk_target_name,
    normalize_namespace_prefix, validate_password_blob,
};

/// 进程内凭据缓存表类型别名。
type CredentialCacheMap = HashMap<CacheKey, Option<SecretString>>;

/// 可跨同进程实例共享的凭据缓存句柄类型别名。
type SharedCredentialCache = Arc<Mutex<CredentialCacheMap>>;

/// 进程级凭据存储操作互斥锁，串行化读、写、条件写入、条件删除、枚举、迁移与缓存失效，消除同进程并发 TOCTOU。
static PROCESS_OPERATION_LOCK: LazyLock<Arc<Mutex<()>>> =
    LazyLock::new(|| Arc::new(Mutex::new(())));

/// 按大小写不敏感命名空间前缀索引的进程级共享缓存表，避免同进程多实例之间的缓存脑裂。
static SHARED_NAMESPACE_CACHES: LazyLock<Mutex<HashMap<String, SharedCredentialCache>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 跨进程命名内核互斥锁 RAII 守卫封装（`!Send` 以严格遵守 Win32 Mutex 同线程释放约束）。
pub(super) struct CrossProcessLockGuard {
    /// 底层平台或测试注入的锁守卫实例。
    _inner: Option<Box<dyn Any>>,
}

impl CrossProcessLockGuard {
    /// 构造不持有内核锁的空守卫。
    pub(super) fn noop() -> Self {
        Self { _inner: None }
    }

    /// 封装底层后端返回的跨进程互斥锁守卫。
    #[cfg(any(windows, test))]
    pub(super) fn from_guard<T: 'static>(guard: T) -> Self {
        Self {
            _inner: Some(Box::new(guard)),
        }
    }
}

/// 底层凭据后端抽象：在 Windows 上对接 Win32 CredMan，在测试中注入可控的内存故障后端。
trait CredentialBackend: Send + Sync + 'static {
    /// 获取指定命名空间的跨进程互斥锁守卫，防止多进程并发读写删导致 TOCTOU 覆盖或误删。
    fn acquire_cross_process_lock(
        &self,
        _namespace_prefix: &str,
    ) -> Result<CrossProcessLockGuard, SecretStoreError> {
        Ok(CrossProcessLockGuard::noop())
    }

    /// 读取指定 `target_name` 的原始字节内容；条目不存在返回 `Ok(None)`，底层系统错误返回 `Err`。
    fn read_blob(&self, target_name: &str) -> Result<Option<ZeroizingBytes>, SecretStoreError>;

    /// 写入或覆盖指定 `target_name` 的原始字节内容；`user_name` 为可选的展示用户名元数据。
    fn write_blob(
        &self,
        target_name: &str,
        user_name: Option<&str>,
        blob: &[u8],
    ) -> Result<(), SecretStoreError>;

    /// 删除指定 `target_name` 的条目；返回 `Ok(true)` 表示已删除，`Ok(false)` 表示原本不存在。
    fn delete(&self, target_name: &str) -> Result<bool, SecretStoreError>;

    /// 按前缀通配符（如 `Spooky/svc/*`）枚举匹配的 `TargetName` 列表；无匹配时返回空列表。
    fn enumerate_targets(&self, filter: &str) -> Result<Vec<String>, SecretStoreError>;
}

/// 非 Windows 宿主上的占位后端，确保跨平台编译一致且调用时明确返回 `UnsupportedItem`。
#[cfg(not(windows))]
struct UnsupportedPlatformBackend;

#[cfg(not(windows))]
impl CredentialBackend for UnsupportedPlatformBackend {
    fn read_blob(&self, _target_name: &str) -> Result<Option<ZeroizingBytes>, SecretStoreError> {
        Err(SecretStoreError::UnsupportedItem)
    }

    fn write_blob(
        &self,
        _target_name: &str,
        _user_name: Option<&str>,
        _blob: &[u8],
    ) -> Result<(), SecretStoreError> {
        Err(SecretStoreError::UnsupportedItem)
    }

    fn delete(&self, _target_name: &str) -> Result<bool, SecretStoreError> {
        Err(SecretStoreError::UnsupportedItem)
    }

    fn enumerate_targets(&self, _filter: &str) -> Result<Vec<String>, SecretStoreError> {
        Err(SecretStoreError::UnsupportedItem)
    }
}

/// 进程内凭据缓存键。
#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    /// 服务名。
    service: String,

    /// 账户名。
    account: String,
}

impl CacheKey {
    /// 构造 `(service, account)` 缓存键。
    fn new(service: &str, account: &str) -> Self {
        Self {
            service: service.to_owned(),
            account: account.to_owned(),
        }
    }
}

/// 底层主条目经解析与分片重组后的受保护明文结果。
struct StoredSecret {
    /// 受擦零保护的完整明文凭据。
    secret: SecretString,

    /// 分片存储对应的清单头；单条内联存储时为 `None`。
    manifest: Option<ChunkManifest>,
}

/// 写删前探测到的既有主条目存储形态分类。
enum ExistingEntryShape {
    /// 底层尚无主条目。
    Absent,

    /// 普通单条内联 UTF-8 凭据。
    Inline,

    /// 合法的分片清单主条目。
    Chunked(ChunkManifest),

    /// 损坏、外部非 UTF-8 / UTF-16LE 编码或暂不可读取的条目，需要通配符清扫潜在残留分片。
    CorruptedOrUnknown,
}

/// 基于 Windows Credential Manager 的安全凭据存储适配器，实现无头核心引擎的 `SecretStorePort`。
///
/// - 使用可逆、无碰撞且大小写不敏感安全的 `<prefix><encoded_service>/<encoded_account>` 编码隔离命名空间；
/// - 超过单条 2560 字节上限（最高 64 KiB）的明文通过世代号隔离分片原子落盘，并在覆写、删除与迁移时对称清理；
/// - 真实系统后端按命名空间共享进程级正 / 负缓存，并叠加进程互斥锁与跨进程命名内核互斥锁消除 TOCTOU；
/// - 读取报错或识别到控制面板写入的内嵌 `\0` / 非 UTF-8 脏条目时绝不污染负缓存，且覆写与删除可安全恢复。
pub struct WindowsCredentialStore {
    /// 规范化后的 `TargetName` 命名空间前缀（默认 `"Spooky/"`）。
    namespace_prefix: String,

    /// 底层凭据读写后端（Windows 为 Win32 CredMan）。
    backend: Arc<dyn CredentialBackend>,

    /// 串行化同进程全部凭据操作的互斥锁。
    operation_lock: Arc<Mutex<()>>,

    /// 进程内缓存：`Some(secret)` 为正缓存，`None` 为已确认不存在的负缓存。
    cache: SharedCredentialCache,
}

impl Default for WindowsCredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsCredentialStore {
    /// 创建使用默认命名空间前缀（`"Spooky/"`）的 Windows Credential Manager 凭据存储。
    pub fn new() -> Self {
        Self::with_namespace_prefix(DEFAULT_NAMESPACE_PREFIX)
    }

    /// 创建绑定自定义命名空间前缀的凭据存储，同进程内相同命名空间共享同一份缓存。
    pub fn with_namespace_prefix(prefix: impl Into<String>) -> Self {
        let raw_prefix = prefix.into();
        let normalized = normalize_namespace_prefix(&raw_prefix);
        let cache = shared_cache_for_namespace(&normalized);

        Self {
            namespace_prefix: normalized,
            backend: default_backend(),
            operation_lock: Arc::clone(&PROCESS_OPERATION_LOCK),
            cache,
        }
    }

    /// 返回当前生效的规范化命名空间前缀。
    pub fn namespace_prefix(&self) -> &str {
        &self.namespace_prefix
    }

    /// 使用指定后端与独立缓存构造实例，供单元测试隔离后端与缓存状态。
    #[cfg(test)]
    fn with_backend(prefix: impl Into<String>, backend: Arc<dyn CredentialBackend>) -> Self {
        let raw_prefix = prefix.into();

        Self {
            namespace_prefix: normalize_namespace_prefix(&raw_prefix),
            backend,
            operation_lock: Arc::clone(&PROCESS_OPERATION_LOCK),
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 使用指定后端并挂载按命名空间索引的进程级共享缓存，供跨平台测试共享缓存一致性。
    #[cfg(test)]
    fn with_shared_cache_and_backend(
        prefix: impl Into<String>,
        backend: Arc<dyn CredentialBackend>,
    ) -> Self {
        let raw_prefix = prefix.into();
        let normalized = normalize_namespace_prefix(&raw_prefix);
        let cache = shared_cache_for_namespace(&normalized);

        Self {
            namespace_prefix: normalized,
            backend,
            operation_lock: Arc::clone(&PROCESS_OPERATION_LOCK),
            cache,
        }
    }

    /// 在持有进程级操作互斥锁的前提下执行凭据操作。
    fn with_operation_lock<T>(&self, body: impl FnOnce() -> T) -> T {
        let _guard = self
            .operation_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        body()
    }

    /// 在缓存互斥锁内读写缓存；若锁曾中毒则先清空缓存，防止残留过期状态。
    fn with_cache<T>(&self, body: impl FnOnce(&mut CredentialCacheMap) -> T) -> T {
        let mut guard = match self.cache.lock() {
            Ok(guard) => guard,

            Err(poisoned) => {
                let mut inner = poisoned.into_inner();
                inner.clear();
                inner
            }
        };

        body(&mut guard)
    }

    /// 在持有进程级操作锁的前提下获取跨进程命名互斥锁。
    fn acquire_cross_process_lock(&self) -> Result<CrossProcessLockGuard, SecretStoreError> {
        self.backend
            .acquire_cross_process_lock(&self.namespace_prefix)
    }

    /// 在持有操作锁的前提下读取凭据，优先命中进程内正 / 负缓存，未命中时加跨进程锁回源查询。
    fn read_password_locked(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        let target_name = encode_target_name(&self.namespace_prefix, service, account)?;
        let key = CacheKey::new(service, account);

        // 先检查进程内缓存：正缓存直接返回明文副本，负缓存直接返回 `Ok(None)`。
        let cached = self.with_cache(|cache| {
            cache
                .get(&key)
                .map(|entry| entry.as_ref().map(|secret| secret.expose().to_owned()))
        });

        if let Some(hit) = cached {
            return Ok(hit);
        }

        // 缓存未命中时获取跨进程互斥锁再读取底层，避免与其它进程的分片写入或清理交错。
        let _cross_lock = self.acquire_cross_process_lock()?;

        // 未命中缓存时查询底层后端；底层报错、内嵌 `\0`、非 UTF-8 或分片残缺均绝不写入负缓存。
        match self.read_stored_secret(&target_name)? {
            None => {
                self.with_cache(|cache| {
                    cache.insert(key, None);
                });

                Ok(None)
            }

            Some(stored) => {
                let output = stored.secret.expose().to_owned();

                self.with_cache(|cache| {
                    cache.insert(key, Some(stored.secret));
                });

                Ok(Some(output))
            }
        }
    }

    /// 在持有操作锁的前提下写入或替换凭据（支持自动分片与损坏旧条目自愈），失败时清除缓存。
    fn set_password_locked(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        let target_name = encode_target_name(&self.namespace_prefix, service, account)?;
        validate_password_blob(password)?;
        validate_chunk_target_capacity(&target_name, password.len())?;

        let _cross_lock = self.acquire_cross_process_lock()?;
        let old_shape = self.inspect_existing_shape(&target_name);
        let key = CacheKey::new(service, account);

        match self.write_secret_to_backend(&target_name, account, password, old_shape) {
            Ok(()) => {
                self.with_cache(|cache| {
                    cache.insert(key, Some(SecretString::new(password.to_owned())));
                });

                Ok(())
            }

            Err(error) => {
                self.with_cache(|cache| {
                    cache.remove(&key);
                });

                Err(error)
            }
        }
    }

    /// 在持有操作锁与跨进程锁的前提下穿透缓存核对底层状态，仅当目标不存在时写入。
    fn set_password_if_absent_locked(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        let target_name = encode_target_name(&self.namespace_prefix, service, account)?;
        validate_password_blob(password)?;
        validate_chunk_target_capacity(&target_name, password.len())?;

        let _cross_lock = self.acquire_cross_process_lock()?;
        let key = CacheKey::new(service, account);

        // 先清除旧缓存再直查底层后端，避免过期负缓存掩盖外部或其它进程的写入。
        self.with_cache(|cache| {
            cache.remove(&key);
        });

        // 目标存在任意条目（即使载荷损坏或分片残缺）时绝不覆盖，并返回 `Ok(false)`。
        if let Some(existing_blob) = self.backend.read_blob(&target_name)? {
            if let Ok(stored) = self.decode_stored_secret(&target_name, existing_blob) {
                self.with_cache(|cache| {
                    cache.insert(key, Some(stored.secret));
                });
            }

            return Ok(false);
        }

        match self.write_secret_to_backend(
            &target_name,
            account,
            password,
            ExistingEntryShape::Absent,
        ) {
            Ok(()) => {
                self.with_cache(|cache| {
                    cache.insert(key, Some(SecretString::new(password.to_owned())));
                });

                Ok(true)
            }

            Err(error) => {
                self.with_cache(|cache| {
                    cache.remove(&key);
                });

                Err(error)
            }
        }
    }

    /// 在持有操作锁与跨进程锁的前提下删除主条目及全部分片（含损坏条目的残留分片）。
    fn try_remove_password_locked(
        &self,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        let target_name = encode_target_name(&self.namespace_prefix, service, account)?;
        let _cross_lock = self.acquire_cross_process_lock()?;
        let old_shape = self.inspect_existing_shape(&target_name);
        let key = CacheKey::new(service, account);

        // 先删除主条目使凭据立即对读方失效，再清理关联分片，防止删分片失败后留下悬空清单。
        match self.backend.delete(&target_name) {
            Ok(_) => {
                self.with_cache(|cache| {
                    cache.insert(key, None);
                });

                self.cleanup_chunks_after_delete(&target_name, &old_shape);
                Ok(())
            }

            Err(error) => {
                self.with_cache(|cache| {
                    cache.remove(&key);
                });

                Err(error)
            }
        }
    }

    /// 在持有操作锁与跨进程锁的前提下穿透缓存比对明文并执行条件删除（含分片清理）。
    fn remove_password_if_matching_locked(
        &self,
        expected_password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        let target_name = encode_target_name(&self.namespace_prefix, service, account)?;
        let _cross_lock = self.acquire_cross_process_lock()?;
        let key = CacheKey::new(service, account);

        // 先清除进程内缓存再直读底层，防止旧缓存掩盖外部轮换后的新凭据。
        self.with_cache(|cache| {
            cache.remove(&key);
        });

        let Some(stored) = self.read_stored_secret(&target_name)? else {
            self.with_cache(|cache| {
                cache.insert(key, None);
            });

            return Ok(false);
        };

        if stored.secret.expose() != expected_password {
            self.with_cache(|cache| {
                cache.insert(key, Some(stored.secret));
            });

            return Ok(false);
        }

        match self.backend.delete(&target_name) {
            Ok(removed) => {
                self.with_cache(|cache| {
                    cache.insert(key, None);
                });

                if let Some(manifest) = stored.manifest {
                    self.delete_manifest_chunks_best_effort(&target_name, &manifest);
                }

                Ok(removed)
            }

            Err(error) => {
                self.with_cache(|cache| {
                    cache.remove(&key);
                });

                Err(error)
            }
        }
    }

    /// 在持有操作锁的前提下加跨进程锁枚举指定服务名下的全部账户，自动过滤辅助分片条目。
    fn list_accounts_locked(&self, service: &str) -> Result<Vec<String>, SecretStoreError> {
        let filter = encode_service_filter(&self.namespace_prefix, service)?;
        let _cross_lock = self.acquire_cross_process_lock()?;

        self.list_accounts_with_filter(&filter, service)
    }

    /// 使用已构造的过滤器枚举账户名列表（由已持跨进程锁的调用方复用）。
    fn list_accounts_with_filter(
        &self,
        filter: &str,
        service: &str,
    ) -> Result<Vec<String>, SecretStoreError> {
        let targets = self.backend.enumerate_targets(filter)?;
        let mut accounts = Vec::new();

        for target in targets {
            if is_chunk_target_name(&target) {
                continue;
            }

            let Some((decoded_service, decoded_account)) =
                decode_target_name(&self.namespace_prefix, &target)
            else {
                continue;
            };

            // 再次按字节精确比对服务名，彻底隔离任何大小写折叠或通配符前缀误匹配。
            if decoded_service == service {
                accounts.push(decoded_account);
            }
        }

        accounts.sort();
        accounts.dedup();

        Ok(accounts)
    }

    /// 在持有操作锁与跨进程锁的前提下将源服务下全部条目防覆盖迁移至目标服务。
    fn move_items_locked(&self, source_service: &str, destination_service: &str) {
        if source_service == destination_service {
            return;
        }

        let Ok(source_filter) = encode_service_filter(&self.namespace_prefix, source_service)
        else {
            return;
        };

        // 先校验目标服务名合法性，避免枚举源服务后再逐项失败。
        if encode_service_filter(&self.namespace_prefix, destination_service).is_err() {
            return;
        }

        let Ok(_cross_lock) = self.acquire_cross_process_lock() else {
            return;
        };

        let Ok(accounts) = self.list_accounts_with_filter(&source_filter, source_service) else {
            return;
        };

        for account in accounts {
            self.move_single_account_locked(source_service, destination_service, &account);
        }
    }

    /// 在持有操作锁与跨进程锁的前提下迁移单个账户：全程保持 `SecretString` 擦零保护、支持分片迁移并安全清理损坏源条目。
    fn move_single_account_locked(
        &self,
        source_service: &str,
        destination_service: &str,
        account: &str,
    ) {
        if source_service == destination_service {
            return;
        }

        let Ok(source_target) = encode_target_name(&self.namespace_prefix, source_service, account)
        else {
            return;
        };

        let Ok(dest_target) =
            encode_target_name(&self.namespace_prefix, destination_service, account)
        else {
            return;
        };

        let source_key = CacheKey::new(source_service, account);
        let dest_key = CacheKey::new(destination_service, account);

        // 先穿透缓存核对目标是否已有条目：目标已存在或读取报错时均跳过，绝不覆盖并完整保留源条目。
        self.with_cache(|cache| {
            cache.remove(&dest_key);
        });

        match self.backend.read_blob(&dest_target) {
            Ok(Some(existing_dest_blob)) => {
                if let Ok(stored) = self.decode_stored_secret(&dest_target, existing_dest_blob) {
                    self.with_cache(|cache| {
                        cache.insert(dest_key, Some(stored.secret));
                    });
                }

                return;
            }

            Err(_) => {
                return;
            }

            Ok(None) => {}
        }

        // 穿透源条目缓存，避免先前负缓存掩盖外部新写入的源条目。
        self.with_cache(|cache| {
            cache.remove(&source_key);
        });

        let stored_source = match self.read_stored_secret(&source_target) {
            Ok(Some(stored)) => stored,

            Ok(None) => {
                self.with_cache(|cache| {
                    cache.insert(source_key, None);
                });

                return;
            }

            // 源条目本身已损坏（非 UTF-8、控制面板 UTF-16LE 或分片残缺）时，绝不向目标写入脏数据，
            // 并主动清除损坏源条目及其残留分片，避免旧脏数据导致后续重新登录永久受阻。
            Err(SecretStoreError::UnsupportedItem) => {
                let _ = self.backend.delete(&source_target);
                self.sweep_orphan_chunks_best_effort(&source_target, None);

                self.with_cache(|cache| {
                    cache.insert(source_key, None);
                });

                return;
            }

            // 底层系统瞬时报错时保留源条目不动，等待后续重试。
            Err(SecretStoreError::Exit(_)) => {
                return;
            }
        };

        if validate_password_blob(stored_source.secret.expose()).is_err()
            || validate_chunk_target_capacity(&dest_target, stored_source.secret.expose().len())
                .is_err()
        {
            return;
        }

        // 仅在目标服务确认写入成功后才删除源条目与源分片；写入失败时保留源条目并清除目标缓存。
        if self
            .write_secret_to_backend(
                &dest_target,
                account,
                stored_source.secret.expose(),
                ExistingEntryShape::Absent,
            )
            .is_err()
        {
            self.with_cache(|cache| {
                cache.remove(&dest_key);
                cache.insert(source_key, Some(stored_source.secret));
            });

            return;
        }

        self.with_cache(|cache| {
            cache.insert(dest_key, Some(stored_source.secret));
        });

        match self.backend.delete(&source_target) {
            Ok(_) => {
                self.with_cache(|cache| {
                    cache.insert(source_key, None);
                });

                if let Some(manifest) = stored_source.manifest {
                    self.delete_manifest_chunks_best_effort(&source_target, &manifest);
                }
            }

            Err(_) => {
                self.with_cache(|cache| {
                    cache.remove(&source_key);
                });
            }
        }
    }

    /// 从底层后端读取并解码单条凭据（透明处理内联与分片重组，拒绝内嵌 `\0` 与非 UTF-8 脏载荷）。
    fn read_stored_secret(
        &self,
        base_target: &str,
    ) -> Result<Option<StoredSecret>, SecretStoreError> {
        let Some(main_blob) = self.backend.read_blob(base_target)? else {
            return Ok(None);
        };

        self.decode_stored_secret(base_target, main_blob).map(Some)
    }

    /// 解析已读取的主条目字节：命中分片清单魔数时按世代号重组全部分片，否则校验为无 NUL 的合法 UTF-8。
    fn decode_stored_secret(
        &self,
        base_target: &str,
        main_blob: ZeroizingBytes,
    ) -> Result<StoredSecret, SecretStoreError> {
        if !is_chunk_manifest_blob(main_blob.as_slice()) {
            let secret = main_blob.into_secret_string()?;

            return Ok(StoredSecret {
                secret,
                manifest: None,
            });
        }

        let manifest =
            ChunkManifest::parse(main_blob.as_slice()).ok_or(SecretStoreError::UnsupportedItem)?;
        drop(main_blob);

        let mut assembled = ZeroizingBytes::with_capacity(manifest.total_len);

        for index in 0..manifest.count {
            let chunk_target = encode_chunk_target_name(base_target, &manifest.generation, index)?;

            let Some(chunk_blob) = self.backend.read_blob(&chunk_target)? else {
                return Err(SecretStoreError::UnsupportedItem);
            };

            let next_len = assembled
                .len()
                .checked_add(chunk_blob.len())
                .ok_or(SecretStoreError::UnsupportedItem)?;

            if chunk_blob.len() > MAX_CREDENTIAL_BLOB_BYTES || next_len > manifest.total_len {
                return Err(SecretStoreError::UnsupportedItem);
            }

            assembled.extend_from_slice(chunk_blob.as_slice());
        }

        if assembled.len() != manifest.total_len {
            return Err(SecretStoreError::UnsupportedItem);
        }

        let secret = assembled.into_secret_string()?;

        Ok(StoredSecret {
            secret,
            manifest: Some(manifest),
        })
    }

    /// 将合法 UTF-8 明文写入底层后端：不超 2560 字节直接单条落盘，超限时按新世代先写全部分片再切换主条目。
    fn write_secret_to_backend(
        &self,
        base_target: &str,
        account: &str,
        password: &str,
        old_shape: ExistingEntryShape,
    ) -> Result<(), SecretStoreError> {
        if password.len() <= MAX_CREDENTIAL_BLOB_BYTES {
            self.backend
                .write_blob(base_target, Some(account), password.as_bytes())?;

            self.cleanup_chunks_after_overwrite(base_target, &old_shape, None);
            return Ok(());
        }

        let previous_generation = match &old_shape {
            ExistingEntryShape::Chunked(manifest) => Some(manifest.generation.as_str()),
            _ => None,
        };

        let generation = generate_chunk_generation(previous_generation);
        let chunks: Vec<&[u8]> = password
            .as_bytes()
            .chunks(MAX_CREDENTIAL_BLOB_BYTES)
            .collect();

        let mut chunk_targets = Vec::with_capacity(chunks.len());

        for index in 0..chunks.len() {
            chunk_targets.push(encode_chunk_target_name(base_target, &generation, index)?);
        }

        // 先落盘全部新世代分片，中途任意分片失败时立即回滚本次已写分片，不触碰原主条目与旧世代分片。
        for (index, (chunk_target, chunk_bytes)) in
            chunk_targets.iter().zip(chunks.iter()).enumerate()
        {
            if let Err(error) = self
                .backend
                .write_blob(chunk_target, Some(account), chunk_bytes)
            {
                self.delete_targets_best_effort(&chunk_targets[..index]);
                return Err(error);
            }
        }

        let manifest = ChunkManifest {
            generation: generation.clone(),
            count: chunks.len(),
            total_len: password.len(),
        };

        let manifest_bytes = manifest.encode();

        // 所有新分片写妥后再原子切换主条目清单头；主条目写入失败时回滚新分片并保留原主条目完好。
        if let Err(error) = self
            .backend
            .write_blob(base_target, Some(account), &manifest_bytes)
        {
            self.delete_targets_best_effort(&chunk_targets);
            return Err(error);
        }

        self.cleanup_chunks_after_overwrite(base_target, &old_shape, Some(&generation));
        Ok(())
    }

    /// 读取并分类既有主条目的存储形态（出错时降级为 `CorruptedOrUnknown`，绝不阻断覆写或删除恢复）。
    fn inspect_existing_shape(&self, base_target: &str) -> ExistingEntryShape {
        match self.backend.read_blob(base_target) {
            Ok(None) => ExistingEntryShape::Absent,
            Ok(Some(blob)) => classify_raw_entry_shape(blob.as_slice()),
            Err(_) => ExistingEntryShape::CorruptedOrUnknown,
        }
    }

    /// 主条目覆写成功后尽力清理旧世代分片或损坏条目残留的辅助分片。
    fn cleanup_chunks_after_overwrite(
        &self,
        base_target: &str,
        old_shape: &ExistingEntryShape,
        keep_generation: Option<&str>,
    ) {
        match old_shape {
            ExistingEntryShape::Chunked(manifest) => {
                if keep_generation != Some(manifest.generation.as_str()) {
                    self.delete_manifest_chunks_best_effort(base_target, manifest);
                }
            }

            ExistingEntryShape::CorruptedOrUnknown => {
                self.sweep_orphan_chunks_best_effort(base_target, keep_generation);
            }

            ExistingEntryShape::Absent | ExistingEntryShape::Inline => {}
        }
    }

    /// 主条目删除成功后尽力清理其关联分片，以及可能由手工删除主条目遗留的孤立分片。
    fn cleanup_chunks_after_delete(&self, base_target: &str, old_shape: &ExistingEntryShape) {
        match old_shape {
            ExistingEntryShape::Chunked(manifest) => {
                self.delete_manifest_chunks_best_effort(base_target, manifest);
            }

            ExistingEntryShape::Absent | ExistingEntryShape::CorruptedOrUnknown => {
                self.sweep_orphan_chunks_best_effort(base_target, None);
            }

            ExistingEntryShape::Inline => {}
        }
    }

    /// 按清单头逐片幂等删除指定世代的全部分片。
    fn delete_manifest_chunks_best_effort(&self, base_target: &str, manifest: &ChunkManifest) {
        for index in 0..manifest.count {
            if let Ok(chunk_target) =
                encode_chunk_target_name(base_target, &manifest.generation, index)
            {
                let _ = self.backend.delete(&chunk_target);
            }
        }
    }

    /// 通过 `<base_target>#part.*` 枚举并尽力删除不属于 `keep_generation` 的全部残留分片。
    fn sweep_orphan_chunks_best_effort(&self, base_target: &str, keep_generation: Option<&str>) {
        let Some(filter) = encode_chunk_cleanup_filter(base_target) else {
            return;
        };

        let Ok(targets) = self.backend.enumerate_targets(&filter) else {
            return;
        };

        for target in targets {
            if let Some(generation) = keep_generation
                && chunk_belongs_to_generation(&target, base_target, generation)
            {
                continue;
            }

            let _ = self.backend.delete(&target);
        }
    }

    /// 尽力逐个删除一批目标名，忽略单项错误以尽可能减少回滚残留。
    fn delete_targets_best_effort(&self, targets: &[String]) {
        for target in targets {
            let _ = self.backend.delete(target);
        }
    }
}

impl fmt::Debug for WindowsCredentialStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cached_entries = self.cache.lock().map(|cache| cache.len()).unwrap_or(0);

        formatter
            .debug_struct("WindowsCredentialStore")
            .field("namespace_prefix", &self.namespace_prefix)
            .field("cached_entries", &cached_entries)
            .finish()
    }
}

impl SecretStorePort for WindowsCredentialStore {
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.read_password(service, account).ok().flatten()
    }

    fn read_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        self.with_operation_lock(|| self.read_password_locked(service, account))
    }

    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        self.with_operation_lock(|| self.set_password_locked(password, service, account))
    }

    fn set_password_if_absent(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        self.with_operation_lock(|| self.set_password_if_absent_locked(password, service, account))
    }

    fn remove_password(&self, service: &str, account: &str) {
        let _ = self.try_remove_password(service, account);
    }

    fn try_remove_password(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        self.with_operation_lock(|| self.try_remove_password_locked(service, account))
    }

    fn remove_password_if_matching(
        &self,
        expected_password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        self.with_operation_lock(|| {
            self.remove_password_if_matching_locked(expected_password, service, account)
        })
    }

    fn list_accounts(&self, service: &str) -> Result<Vec<String>, SecretStoreError> {
        self.with_operation_lock(|| self.list_accounts_locked(service))
    }

    fn move_items(&self, source_service: &str, destination_service: &str) {
        self.with_operation_lock(|| self.move_items_locked(source_service, destination_service));
    }

    fn invalidate_cached_password(&self, service: &str, account: &str) {
        self.with_operation_lock(|| {
            let key = CacheKey::new(service, account);

            self.with_cache(|cache| {
                cache.remove(&key);
            });
        });
    }
}

/// 按大小写不敏感的规范化命名空间前缀返回进程级共享缓存句柄。
fn shared_cache_for_namespace(normalized_prefix: &str) -> SharedCredentialCache {
    let key = normalized_prefix.to_lowercase();

    let mut table = SHARED_NAMESPACE_CACHES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);

    Arc::clone(
        table
            .entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(HashMap::new()))),
    )
}

/// 预先核验超长明文分片后的最大分片 `TargetName` 是否仍在 Win32 UTF-16 长度上限内。
fn validate_chunk_target_capacity(
    base_target: &str,
    password_len: usize,
) -> Result<(), SecretStoreError> {
    if password_len <= MAX_CREDENTIAL_BLOB_BYTES {
        return Ok(());
    }

    let chunk_count = password_len.div_ceil(MAX_CREDENTIAL_BLOB_BYTES);
    let sample_generation = "0000000000000000";
    let _ = encode_chunk_target_name(base_target, sample_generation, chunk_count - 1)?;

    Ok(())
}

/// 依据原始字节载荷判断既有主条目的存储形态。
fn classify_raw_entry_shape(bytes: &[u8]) -> ExistingEntryShape {
    if is_chunk_manifest_blob(bytes) {
        return match ChunkManifest::parse(bytes) {
            Some(manifest) => ExistingEntryShape::Chunked(manifest),
            None => ExistingEntryShape::CorruptedOrUnknown,
        };
    }

    if bytes.contains(&0) || std::str::from_utf8(bytes).is_err() {
        return ExistingEntryShape::CorruptedOrUnknown;
    }

    ExistingEntryShape::Inline
}

/// 按目标平台返回默认底层凭据后端。
#[cfg(windows)]
fn default_backend() -> Arc<dyn CredentialBackend> {
    Arc::new(win32::Win32CredentialBackend::default())
}

/// 非 Windows 平台返回占位后端，保持跨平台编译一致。
#[cfg(not(windows))]
fn default_backend() -> Arc<dyn CredentialBackend> {
    Arc::new(UnsupportedPlatformBackend)
}
