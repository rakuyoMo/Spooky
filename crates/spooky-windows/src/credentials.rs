//! Windows Credential Manager 安全凭据存储适配器（`SecretStorePort`）。

mod encoding;

#[cfg(windows)]
mod win32;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use spooky_core::platform::{SecretStoreError, SecretStorePort};

pub use encoding::{
    DEFAULT_NAMESPACE_PREFIX, MAX_CREDENTIAL_BLOB_BYTES, MAX_GENERIC_TARGET_NAME_UTF16_LEN,
};

use encoding::{
    SecretString, ZeroizingBytes, decode_target_name, encode_service_filter, encode_target_name,
    normalize_namespace_prefix, validate_password_blob,
};

/// 进程级凭据存储操作互斥锁，串行化读、写、条件写入、条件删除、枚举、迁移与缓存失效，消除同进程并发 TOCTOU。
static PROCESS_OPERATION_LOCK: LazyLock<Arc<Mutex<()>>> =
    LazyLock::new(|| Arc::new(Mutex::new(())));

/// 底层凭据后端抽象：在 Windows 上对接 Win32 CredMan，在测试中注入可控的内存故障后端。
trait CredentialBackend: Send + Sync + 'static {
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

/// 基于 Windows Credential Manager 的安全凭据存储适配器，实现无头核心引擎的 `SecretStorePort`。
///
/// - 使用可逆、无碰撞且大小写不敏感安全的 `<prefix><encoded_service>/<encoded_account>` 编码隔离命名空间；
/// - 维护进程内正 / 负缓存与进程级操作互斥锁：读取报错绝不写负缓存，写删报错主动清除缓存；
/// - 条件写入、条件删除与跨服务迁移在决策前强制穿透缓存核对底层真实状态，避免旧缓存掩盖外部修改。
pub struct WindowsCredentialStore {
    /// 规范化后的 `TargetName` 命名空间前缀（默认 `"Spooky/"`）。
    namespace_prefix: String,

    /// 底层凭据读写后端（Windows 为 Win32 CredMan）。
    backend: Arc<dyn CredentialBackend>,

    /// 串行化同进程全部凭据操作的互斥锁。
    operation_lock: Arc<Mutex<()>>,

    /// 进程内缓存：`Some(secret)` 为正缓存，`None` 为已确认不存在的负缓存。
    cache: Mutex<HashMap<CacheKey, Option<SecretString>>>,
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

    /// 创建绑定自定义命名空间前缀的凭据存储，供测试隔离或定制部署使用。
    pub fn with_namespace_prefix(prefix: impl Into<String>) -> Self {
        let prefix = prefix.into();
        let backend: Arc<dyn CredentialBackend> = default_backend();

        Self::with_backend(prefix, backend)
    }

    /// 返回当前生效的规范化命名空间前缀。
    pub fn namespace_prefix(&self) -> &str {
        &self.namespace_prefix
    }

    /// 使用指定后端与进程级操作锁构造实例，供默认构造与单元测试复用。
    fn with_backend(prefix: impl Into<String>, backend: Arc<dyn CredentialBackend>) -> Self {
        let raw_prefix = prefix.into();

        Self {
            namespace_prefix: normalize_namespace_prefix(&raw_prefix),
            backend,
            operation_lock: Arc::clone(&PROCESS_OPERATION_LOCK),
            cache: Mutex::new(HashMap::new()),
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
    fn with_cache<T>(
        &self,
        body: impl FnOnce(&mut HashMap<CacheKey, Option<SecretString>>) -> T,
    ) -> T {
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

    /// 在持有操作锁的前提下读取凭据，优先命中进程内正 / 负缓存，未命中时回源查询。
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

        // 未命中缓存时查询底层后端；底层报错或非 UTF-8 载荷均绝不写入负缓存。
        match self.backend.read_blob(&target_name)? {
            None => {
                self.with_cache(|cache| {
                    cache.insert(key, None);
                });

                Ok(None)
            }

            Some(blob) => {
                let text = std::str::from_utf8(blob.as_slice())
                    .map_err(|_| SecretStoreError::UnsupportedItem)?;
                let owned = text.to_owned();

                self.with_cache(|cache| {
                    cache.insert(key, Some(SecretString::new(owned.clone())));
                });

                Ok(Some(owned))
            }
        }
    }

    /// 在持有操作锁的前提下写入或替换凭据，失败时主动清除对应键的缓存。
    fn set_password_locked(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        let target_name = encode_target_name(&self.namespace_prefix, service, account)?;
        validate_password_blob(password)?;

        let key = CacheKey::new(service, account);

        match self
            .backend
            .write_blob(&target_name, Some(account), password.as_bytes())
        {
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

    /// 在持有操作锁的前提下先穿透缓存核对底层状态，仅当目标不存在时写入。
    fn set_password_if_absent_locked(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        let target_name = encode_target_name(&self.namespace_prefix, service, account)?;
        validate_password_blob(password)?;

        let key = CacheKey::new(service, account);

        // 先清除旧缓存再直查底层后端，避免过期负缓存掩盖外部或其他实例的写入。
        self.with_cache(|cache| {
            cache.remove(&key);
        });

        // 目标存在任意条目（即使载荷非 UTF-8）时绝不覆盖，并返回 `Ok(false)`。
        if let Some(existing_blob) = self.backend.read_blob(&target_name)? {
            if let Ok(existing_text) = std::str::from_utf8(existing_blob.as_slice()) {
                let owned = existing_text.to_owned();

                self.with_cache(|cache| {
                    cache.insert(key, Some(SecretString::new(owned)));
                });
            }

            return Ok(false);
        }

        match self
            .backend
            .write_blob(&target_name, Some(account), password.as_bytes())
        {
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

    /// 在持有操作锁的前提下删除凭据：确认不存在或删除成功记入负缓存，失败则清除缓存。
    fn try_remove_password_locked(
        &self,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        let target_name = encode_target_name(&self.namespace_prefix, service, account)?;
        let key = CacheKey::new(service, account);

        match self.backend.delete(&target_name) {
            Ok(_) => {
                self.with_cache(|cache| {
                    cache.insert(key, None);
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

    /// 在持有操作锁的前提下穿透缓存比对明文并执行条件删除。
    fn remove_password_if_matching_locked(
        &self,
        expected_password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        let target_name = encode_target_name(&self.namespace_prefix, service, account)?;
        let key = CacheKey::new(service, account);

        // 先清除进程内缓存再直读底层，防止旧缓存掩盖外部轮换后的新凭据。
        self.with_cache(|cache| {
            cache.remove(&key);
        });

        let Some(blob) = self.backend.read_blob(&target_name)? else {
            self.with_cache(|cache| {
                cache.insert(key, None);
            });

            return Ok(false);
        };

        let actual =
            std::str::from_utf8(blob.as_slice()).map_err(|_| SecretStoreError::UnsupportedItem)?;

        if actual != expected_password {
            let owned = actual.to_owned();

            self.with_cache(|cache| {
                cache.insert(key, Some(SecretString::new(owned)));
            });

            return Ok(false);
        }

        match self.backend.delete(&target_name) {
            Ok(removed) => {
                self.with_cache(|cache| {
                    cache.insert(key, None);
                });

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

    /// 在持有操作锁的前提下枚举指定服务名下的全部账户并精确复核解码后的服务名。
    fn list_accounts_locked(&self, service: &str) -> Result<Vec<String>, SecretStoreError> {
        let filter = encode_service_filter(&self.namespace_prefix, service)?;
        let targets = self.backend.enumerate_targets(&filter)?;
        let mut accounts = Vec::new();

        for target in targets {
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

    /// 在持有操作锁的前提下将源服务下全部条目防覆盖迁移至目标服务。
    fn move_items_locked(&self, source_service: &str, destination_service: &str) {
        if source_service == destination_service {
            return;
        }

        // 先校验目标服务名合法性，避免枚举源服务后再逐项失败。
        if encode_service_filter(&self.namespace_prefix, destination_service).is_err() {
            return;
        }

        let Ok(accounts) = self.list_accounts_locked(source_service) else {
            return;
        };

        for account in accounts {
            self.move_single_account_locked(source_service, destination_service, &account);
        }
    }

    /// 在持有操作锁的前提下迁移单个账户：先穿透检查目标，再穿透读取源并写入目标，确认成功后再删源。
    fn move_single_account_locked(
        &self,
        source_service: &str,
        destination_service: &str,
        account: &str,
    ) {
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
                if let Ok(existing_text) = std::str::from_utf8(existing_dest_blob.as_slice()) {
                    let owned = existing_text.to_owned();

                    self.with_cache(|cache| {
                        cache.insert(dest_key, Some(SecretString::new(owned)));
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

        let source_blob = match self.backend.read_blob(&source_target) {
            Ok(Some(blob)) => blob,

            Ok(None) => {
                self.with_cache(|cache| {
                    cache.insert(source_key, None);
                });

                return;
            }

            Err(_) => {
                return;
            }
        };

        let Ok(source_text) = std::str::from_utf8(source_blob.as_slice()) else {
            return;
        };

        if validate_password_blob(source_text).is_err() {
            return;
        }

        let source_password = source_text.to_owned();

        // 仅在目标服务确认写入成功后才删除源条目；写入失败时保留源条目并清除目标缓存。
        if self
            .backend
            .write_blob(&dest_target, Some(account), source_password.as_bytes())
            .is_err()
        {
            self.with_cache(|cache| {
                cache.remove(&dest_key);
                cache.insert(source_key, Some(SecretString::new(source_password)));
            });

            return;
        }

        self.with_cache(|cache| {
            cache.insert(dest_key, Some(SecretString::new(source_password)));
        });

        match self.backend.delete(&source_target) {
            Ok(_) => {
                self.with_cache(|cache| {
                    cache.insert(source_key, None);
                });
            }

            Err(_) => {
                self.with_cache(|cache| {
                    cache.remove(&source_key);
                });
            }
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
