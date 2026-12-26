//! 跨平台结构化文件持久化端口与存量 `UserDefaults` 一次性平滑迁移引擎。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::foundation::{DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic};

use super::ports::PersistencePort;

pub mod migrator;
pub mod paths;
pub mod wire;

#[cfg(test)]
mod tests;

pub use paths::{
    StorageDirectories, StoragePlatform, current_storage_platform, default_storage_directories,
    resolve_storage_directories_for,
};
pub use wire::{
    MIGRATION_FILE_NAME, MIGRATION_VERSION, PersistedValue, STORAGE_SCHEMA_VERSION, StorageBucket,
};

use migrator::{
    extract_legacy_snapshot, filter_finite_double_map, filter_finite_nested_double_map,
};
use wire::{
    MemoryValue, atomic_write_storage_file, decode_bucket_memory, decode_bucket_persisted,
    decode_migration_marker, encode_bucket_map, encode_migration_marker, memory_map_to_persisted,
    sanitize_io_reason,
};

/// 跨平台文件持久化层的结构化诊断类别名。
const PERSISTENCE_DIAGNOSTIC_CATEGORY: &str = "FilePersistence";

/// 存量偏好迁移器的结构化诊断类别名。
const MIGRATOR_DIAGNOSTIC_CATEGORY: &str = "LegacyDefaultsMigrator";

/// 受互斥锁保护的分桶内存表、落盘顺序与旧源兜底状态。
struct FilePersistenceState {
    /// 按 7 个分桶维护的内存键值表。
    buckets: HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,

    /// 未完成迁移前在本轮会话中显式删除的键，防止读路径回退到旧源复活。
    suppressed_legacy_keys: HashSet<String>,

    /// 调用 `reset_settings()` 后屏蔽非用户数据键的旧源回退。
    legacy_settings_suppressed: bool,

    /// 是否已完成存量迁移（对应磁盘 `migration.json` 校验通过）。
    migrated: bool,

    /// 迁移完成前的只读旧存储兜底源；迁移完成或全量清空后立即解绑。
    legacy_fallback: Option<Arc<dyn PersistencePort>>,
}

/// 基于分域带 `schemaVersion` JSON 文件与同目录原子替换的跨平台持久化端口实现。
pub struct FilePersistence {
    /// 应用数据与分桶文件根目录。
    application_support_dir: PathBuf,

    /// 应用缓存根目录。
    caches_dir: PathBuf,

    /// 串行化并发 `migrate()` 调用，避免在读取旧源期间持主状态锁引发死锁。
    migration_lock: Mutex<()>,

    /// 统一保护内存键值表与分桶落盘顺序，消除多线程旧快照反超覆盖竞态。
    state: Mutex<FilePersistenceState>,
}

impl FilePersistence {
    /// 在指定目录上构造无旧源的跨平台文件持久化实例。
    pub fn new(application_support_dir: PathBuf, caches_dir: PathBuf) -> Arc<Self> {
        Self::with_legacy_fallback(application_support_dir, caches_dir, None, false)
    }

    /// 在指定目录上构造文件持久化实例，可附加只读旧存储兜底并选择是否立即执行一次性迁移。
    pub fn with_legacy_fallback(
        application_support_dir: PathBuf,
        caches_dir: PathBuf,
        legacy: Option<Arc<dyn PersistencePort>>,
        migrate_immediately: bool,
    ) -> Arc<Self> {
        let migrated = read_migration_status(&application_support_dir);
        let buckets = load_all_buckets(&application_support_dir);
        let effective_legacy = if migrated { None } else { legacy };

        let instance = Arc::new(Self {
            application_support_dir,
            caches_dir,
            migration_lock: Mutex::new(()),
            state: Mutex::new(FilePersistenceState {
                buckets,
                suppressed_legacy_keys: HashSet::new(),
                legacy_settings_suppressed: false,
                migrated,
                legacy_fallback: effective_legacy,
            }),
        });

        if migrate_immediately && !migrated {
            let _ = instance.migrate();
        }

        instance
    }

    /// 使用当前宿主系统的标准应用数据目录与缓存目录构造文件持久化实例。
    pub fn system(
        legacy: Option<Arc<dyn PersistencePort>>,
        migrate_immediately: bool,
    ) -> Arc<Self> {
        let dirs = default_storage_directories();

        Self::with_legacy_fallback(
            dirs.application_support,
            dirs.caches,
            legacy,
            migrate_immediately,
        )
    }

    /// 返回当前是否已完成存量数据迁移。
    pub fn is_migrated(&self) -> bool {
        self.state
            .lock()
            .expect("file persistence lock poisoned")
            .migrated
    }

    /// 返回指定分桶对应的磁盘文件路径。
    pub fn bucket_path(&self, bucket: StorageBucket) -> PathBuf {
        self.application_support_dir.join(bucket.file_name())
    }

    /// 返回迁移完成标记文件的磁盘路径。
    pub fn migration_marker_path(&self) -> PathBuf {
        self.application_support_dir.join(MIGRATION_FILE_NAME)
    }

    /// 执行幂等且带回读校验的存量偏好设置一次性迁移；成功或已迁移返回 `true`，失败时保留旧源只读兜底并返回 `false`。
    pub fn migrate(&self) -> bool {
        let _migration_guard = self
            .migration_lock
            .lock()
            .expect("file persistence migration lock poisoned");

        let legacy = {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.migrated {
                guard.legacy_fallback = None;
                return true;
            }

            if read_migration_status(&self.application_support_dir) {
                guard.migrated = true;
                guard.legacy_fallback = None;
                return true;
            }

            let Some(port) = guard.legacy_fallback.clone() else {
                return true;
            };

            port
        };

        // 在不持有主状态锁的情况下只读提取旧存储快照，避免跨 FFI 回调时产生锁顺序反转。
        let extracted = extract_legacy_snapshot(legacy.as_ref());

        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        if guard.migrated {
            guard.legacy_fallback = None;
            return true;
        }

        let previous_buckets = guard.buckets.clone();
        let legacy_settings_suppressed = guard.legacy_settings_suppressed;

        for (bucket, entries) in extracted {
            if legacy_settings_suppressed && !bucket.is_user_data() {
                continue;
            }

            let state = &mut *guard;
            let target_bucket = state.buckets.entry(bucket).or_default();

            for (key, value) in entries {
                if state.suppressed_legacy_keys.contains(&key) {
                    continue;
                }

                // 保留磁盘或当前会话已有的有效键，用旧存储快照补齐缺失项以支持崩溃恢复幂等。
                target_bucket.entry(key).or_insert(value);
            }
        }

        let buckets_to_write: Vec<StorageBucket> = StorageBucket::ALL
            .into_iter()
            .filter(|bucket| {
                guard
                    .buckets
                    .get(bucket)
                    .is_some_and(|entries| !entries.is_empty())
            })
            .collect();

        // 1. 逐分桶原子落盘。
        for &bucket in &buckets_to_write {
            let path = self.bucket_path(bucket);
            let entries = guard
                .buckets
                .get(&bucket)
                .expect("non-empty bucket must exist");

            if let Err(reason) = write_bucket_entries(&path, entries) {
                guard.buckets = previous_buckets;
                emit_migration_failure(&reason, &path);
                return false;
            }
        }

        // 2. 逐分桶从磁盘重新读取并核对内容与预期快照完全一致。
        for &bucket in &buckets_to_write {
            let path = self.bucket_path(bucket);
            let entries = guard
                .buckets
                .get(&bucket)
                .expect("non-empty bucket must exist");

            if let Err(reason) = verify_bucket_readback(&path, entries) {
                guard.buckets = previous_buckets;
                emit_migration_failure(&reason, &path);
                return false;
            }
        }

        // 3. 仅在全部分桶落盘与回读校验全部通过后，原子写出并回读校验 `migration.json`。
        let marker_path = self.migration_marker_path();

        if let Err(reason) = write_and_verify_migration_marker(&marker_path) {
            guard.buckets = previous_buckets;
            emit_migration_failure(&reason, &marker_path);
            return false;
        }

        guard.migrated = true;
        guard.legacy_fallback = None;
        guard.suppressed_legacy_keys.clear();
        true
    }

    /// 清空全部非用户数据分桶（`settings.json` 与 `repository-state.json`），完整保留 5 个用户数据分桶与 `migration.json`。
    pub fn reset_settings(&self) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        for bucket in StorageBucket::ALL {
            if bucket.is_user_data() {
                continue;
            }

            guard.buckets.remove(&bucket);
            remove_file_if_exists(&self.bucket_path(bucket));
        }

        guard.legacy_settings_suppressed = true;
    }

    /// 清空全部 7 个分桶、移除对应磁盘文件与 `Activity/` / `Baselines/` 下的 `.json` 归档，保留 `Themes/` 与 `migration.json`，并解绑旧源回退。
    pub fn clear_all(&self) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        for bucket in StorageBucket::ALL {
            guard.buckets.remove(&bucket);
            remove_file_if_exists(&self.bucket_path(bucket));
        }

        remove_json_files_in_dir(&self.application_support_dir.join("Activity"));
        remove_json_files_in_dir(&self.application_support_dir.join("Baselines"));

        guard.legacy_fallback = None;
        guard.suppressed_legacy_keys.clear();
        guard.legacy_settings_suppressed = true;
    }

    /// 按键读取值：优先查内存表，未命中且尚未完成迁移时在锁外只读回退到旧源。
    fn read_value<T>(
        &self,
        key: &str,
        from_memory: impl FnOnce(&MemoryValue) -> Option<T>,
        from_legacy: impl FnOnce(&dyn PersistencePort) -> Option<T>,
    ) -> Option<T> {
        let bucket = StorageBucket::for_key(key);

        let legacy = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            if let Some(value) = guard.buckets.get(&bucket).and_then(|map| map.get(key)) {
                return from_memory(value);
            }

            if guard.migrated
                || guard.suppressed_legacy_keys.contains(key)
                || (guard.legacy_settings_suppressed && !bucket.is_user_data())
            {
                return None;
            }

            guard.legacy_fallback.clone()
        };

        legacy.and_then(|port| from_legacy(port.as_ref()))
    }

    /// 写入单条键值并同步原子落盘对应分桶；落盘失败时保留内存态并上报脱敏诊断。
    fn write_value(&self, key: &str, value: MemoryValue) {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path(bucket);

        let mut guard = self.state.lock().expect("file persistence lock poisoned");
        guard.suppressed_legacy_keys.remove(key);

        let entries = guard.buckets.entry(bucket).or_default();
        entries.insert(key.to_owned(), value);

        if let Err(reason) = write_bucket_entries(&path, entries) {
            emit_write_failure(&reason, &path);
        }
    }
}

impl PersistencePort for FilePersistence {
    fn application_support_directory(&self) -> PathBuf {
        self.application_support_dir.clone()
    }

    fn caches_directory(&self) -> PathBuf {
        self.caches_dir.clone()
    }

    fn bool(&self, key: &str) -> Option<bool> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Bool(v) => Some(*v),
                _ => None,
            },
            |legacy| legacy.bool(key),
        )
    }

    fn integer(&self, key: &str) -> Option<i64> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Integer(v) => Some(*v),
                _ => None,
            },
            |legacy| legacy.integer(key),
        )
    }

    fn double(&self, key: &str) -> Option<f64> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Double(v) => Some(*v),
                MemoryValue::Integer(v) => Some(*v as f64),
                _ => None,
            },
            |legacy| legacy.double(key),
        )
    }

    fn string(&self, key: &str) -> Option<String> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::String(v) => Some(v.clone()),
                _ => None,
            },
            |legacy| legacy.string(key),
        )
    }

    fn string_array(&self, key: &str) -> Option<Vec<String>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::StringArray(v) => Some(v.clone()),
                _ => None,
            },
            |legacy| legacy.string_array(key),
        )
    }

    fn data(&self, key: &str) -> Option<Vec<u8>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Data { raw_bytes, .. } => Some(raw_bytes.clone()),
                _ => None,
            },
            |legacy| legacy.data(key),
        )
    }

    fn date(&self, key: &str) -> Option<f64> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Date(v) => Some(*v),
                _ => None,
            },
            |legacy| legacy.date(key),
        )
    }

    fn string_pairs(&self, key: &str) -> Option<Vec<Vec<String>>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::StringPairs(v) => Some(v.clone()),
                _ => None,
            },
            |legacy| legacy.string_pairs(key),
        )
    }

    fn string_dictionary(&self, key: &str) -> Option<HashMap<String, String>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::StringDictionary(v) => {
                    Some(v.iter().map(|(k, val)| (k.clone(), val.clone())).collect())
                }
                _ => None,
            },
            |legacy| legacy.string_dictionary(key),
        )
    }

    fn integer_dictionary(&self, key: &str) -> Option<HashMap<String, i64>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::IntegerDictionary(v) => {
                    Some(v.iter().map(|(k, val)| (k.clone(), *val)).collect())
                }
                _ => None,
            },
            |legacy| legacy.integer_dictionary(key),
        )
    }

    fn double_dictionary(&self, key: &str) -> Option<HashMap<String, f64>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::DoubleDictionary(v) => {
                    Some(v.iter().map(|(k, val)| (k.clone(), *val)).collect())
                }
                _ => None,
            },
            |legacy| legacy.double_dictionary(key),
        )
    }

    fn nested_double_dictionary(&self, key: &str) -> Option<HashMap<String, HashMap<String, f64>>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::NestedDoubleDictionary(v) => Some(
                    v.iter()
                        .map(|(outer_k, inner)| {
                            (
                                outer_k.clone(),
                                inner.iter().map(|(k, val)| (k.clone(), *val)).collect(),
                            )
                        })
                        .collect(),
                ),
                _ => None,
            },
            |legacy| legacy.nested_double_dictionary(key),
        )
    }

    fn nested_string_dictionary(
        &self,
        key: &str,
    ) -> Option<HashMap<String, HashMap<String, String>>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::NestedStringDictionary(v) => Some(
                    v.iter()
                        .map(|(outer_k, inner)| {
                            (
                                outer_k.clone(),
                                inner
                                    .iter()
                                    .map(|(k, val)| (k.clone(), val.clone()))
                                    .collect(),
                            )
                        })
                        .collect(),
                ),
                _ => None,
            },
            |legacy| legacy.nested_string_dictionary(key),
        )
    }

    fn set_bool(&self, key: &str, value: bool) {
        self.write_value(key, MemoryValue::Bool(value));
    }

    fn set_integer(&self, key: &str, value: i64) {
        self.write_value(key, MemoryValue::Integer(value));
    }

    fn set_double(&self, key: &str, value: f64) {
        if !value.is_finite() {
            return;
        }

        self.write_value(key, MemoryValue::Double(value));
    }

    fn set_string(&self, key: &str, value: String) {
        self.write_value(key, MemoryValue::String(value));
    }

    fn set_string_array(&self, key: &str, value: Vec<String>) {
        self.write_value(key, MemoryValue::StringArray(value));
    }

    fn set_data(&self, key: &str, value: Vec<u8>) {
        self.write_value(key, MemoryValue::from_raw_data(value));
    }

    fn set_date(&self, key: &str, value: f64) {
        if !value.is_finite() {
            return;
        }

        self.write_value(key, MemoryValue::Date(value));
    }

    fn set_string_pairs(&self, key: &str, value: Vec<Vec<String>>) {
        self.write_value(key, MemoryValue::StringPairs(value));
    }

    fn set_string_dictionary(&self, key: &str, value: HashMap<String, String>) {
        self.write_value(
            key,
            MemoryValue::StringDictionary(value.into_iter().collect()),
        );
    }

    fn set_integer_dictionary(&self, key: &str, value: HashMap<String, i64>) {
        self.write_value(
            key,
            MemoryValue::IntegerDictionary(value.into_iter().collect()),
        );
    }

    fn set_double_dictionary(&self, key: &str, value: HashMap<String, f64>) {
        self.write_value(
            key,
            MemoryValue::DoubleDictionary(filter_finite_double_map(value)),
        );
    }

    fn set_nested_double_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, f64>>,
    ) {
        self.write_value(
            key,
            MemoryValue::NestedDoubleDictionary(filter_finite_nested_double_map(value)),
        );
    }

    fn set_nested_string_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, String>>,
    ) {
        let sorted = value
            .into_iter()
            .map(|(outer_k, inner)| (outer_k, inner.into_iter().collect()))
            .collect();

        self.write_value(key, MemoryValue::NestedStringDictionary(sorted));
    }

    fn remove_object(&self, key: &str) {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path(bucket);

        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        if !guard.migrated {
            guard.suppressed_legacy_keys.insert(key.to_owned());
        }

        let removed = guard
            .buckets
            .get_mut(&bucket)
            .and_then(|entries| entries.remove(key))
            .is_some();

        if !removed {
            return;
        }

        let is_empty = guard
            .buckets
            .get(&bucket)
            .is_none_or(|entries| entries.is_empty());

        if is_empty {
            guard.buckets.remove(&bucket);

            if let Err(err) = fs::remove_file(&path)
                && err.kind() != io::ErrorKind::NotFound
            {
                emit_write_failure(&sanitize_io_reason(&err), &path);
            }
        } else if let Some(entries) = guard.buckets.get(&bucket)
            && let Err(reason) = write_bucket_entries(&path, entries)
        {
            emit_write_failure(&reason, &path);
        }
    }
}

/// 启动时加载全部分桶文件；单个缺失文件静默视为空，单个损坏文件仅隔离该分桶并上报脱敏诊断。
fn load_all_buckets(support_dir: &Path) -> HashMap<StorageBucket, BTreeMap<String, MemoryValue>> {
    let mut loaded = HashMap::new();

    for bucket in StorageBucket::ALL {
        let path = support_dir.join(bucket.file_name());

        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,

            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,

            Err(err) => {
                emit_read_failure(&sanitize_io_reason(&err), &path);
                continue;
            }
        };

        match decode_bucket_memory(&bytes) {
            Ok(entries) => {
                if !entries.is_empty() {
                    loaded.insert(bucket, entries);
                }
            }

            Err(err) => {
                emit_read_failure(&err.safe_reason(), &path);
            }
        }
    }

    loaded
}

/// 读取并校验 `migration.json` 是否达到当前迁移版本；文件缺失不报错，损坏时上报脱敏诊断。
fn read_migration_status(support_dir: &Path) -> bool {
    let path = support_dir.join(MIGRATION_FILE_NAME);

    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,

        Err(err) if err.kind() == io::ErrorKind::NotFound => return false,

        Err(err) => {
            emit_read_failure(&sanitize_io_reason(&err), &path);
            return false;
        }
    };

    match decode_migration_marker(&bytes) {
        Ok(completed) => completed >= MIGRATION_VERSION,

        Err(err) => {
            emit_read_failure(&err.safe_reason(), &path);
            false
        }
    }
}

/// 将分桶表序列化并原子写入磁盘，失败时返回安全短原因标识。
fn write_bucket_entries(
    path: &Path,
    entries: &BTreeMap<String, MemoryValue>,
) -> Result<(), String> {
    let bytes = encode_bucket_map(entries).map_err(|err| sanitize_io_reason(&err))?;

    atomic_write_storage_file(path, &bytes).map_err(|err| sanitize_io_reason(&err))
}

/// 从磁盘重新读取分桶文件并逐键核对与内存预期快照完全一致。
fn verify_bucket_readback(
    path: &Path,
    expected_entries: &BTreeMap<String, MemoryValue>,
) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|err| sanitize_io_reason(&err))?;
    let decoded = decode_bucket_persisted(&bytes).map_err(|err| err.safe_reason())?;
    let expected = memory_map_to_persisted(expected_entries);

    if decoded != expected {
        return Err("readback_mismatch".to_owned());
    }

    Ok(())
}

/// 原子写出 `migration.json` 并立即从磁盘回读校验其版本号。
fn write_and_verify_migration_marker(path: &Path) -> Result<(), String> {
    let bytes = encode_migration_marker().map_err(|err| sanitize_io_reason(&err))?;
    atomic_write_storage_file(path, &bytes).map_err(|err| sanitize_io_reason(&err))?;

    let read_back = fs::read(path).map_err(|err| sanitize_io_reason(&err))?;
    let completed = decode_migration_marker(&read_back).map_err(|err| err.safe_reason())?;

    if completed < MIGRATION_VERSION {
        return Err("migration_marker_mismatch".to_owned());
    }

    Ok(())
}

/// 若目标文件存在则删除，不存在时静默忽略。
fn remove_file_if_exists(path: &Path) {
    if let Err(err) = fs::remove_file(path)
        && err.kind() != io::ErrorKind::NotFound
    {
        emit_write_failure(&sanitize_io_reason(&err), path);
    }
}

/// 安全清理指定目录内的 `.json` 归档文件，不影响其他子目录或非 JSON 文件。
fn remove_json_files_in_dir(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();

        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            remove_file_if_exists(&path);
        }
    }
}

/// 上报单文件读取损坏或解码失败的结构化诊断日志。
fn emit_read_failure(reason: &str, path: &Path) {
    emit_diagnostic(
        PERSISTENCE_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "读取持久化存储文件失败，已回退默认状态",
        &[
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason.to_owned()),
            },
            DiagnosticEntry {
                label: "path".to_owned(),
                value: DiagnosticField::Private(path.to_string_lossy().into_owned()),
            },
        ],
    );
}

/// 上报单文件原子写盘或删除失败的结构化诊断日志。
fn emit_write_failure(reason: &str, path: &Path) {
    emit_diagnostic(
        PERSISTENCE_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "写入持久化存储文件失败",
        &[
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason.to_owned()),
            },
            DiagnosticEntry {
                label: "path".to_owned(),
                value: DiagnosticField::Private(path.to_string_lossy().into_owned()),
            },
        ],
    );
}

/// 上报存量偏好迁移失败并保留旧存储只读兜底的结构化诊断日志。
fn emit_migration_failure(reason: &str, path: &Path) {
    emit_diagnostic(
        MIGRATOR_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "迁移存量偏好设置失败，保留旧存储只读兜底",
        &[
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason.to_owned()),
            },
            DiagnosticEntry {
                label: "path".to_owned(),
                value: DiagnosticField::Private(path.to_string_lossy().into_owned()),
            },
        ],
    );
}
