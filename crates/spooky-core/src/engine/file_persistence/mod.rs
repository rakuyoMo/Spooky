//! 跨平台结构化文件持久化端口与存量 `UserDefaults` 一次性平滑迁移引擎。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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
    WORKING_COPY_DOUBLE_CLICK_ACTION_KEY, extract_legacy_snapshot, extract_v2_double_click_action,
    filter_finite_double_map, filter_finite_nested_double_map, is_valid_double_click_action,
};
use wire::{
    MIGRATION_PENDING_FILE_NAME, MemoryValue, MigrationPendingState, atomic_write_storage_file,
    decode_bucket_memory, decode_bucket_persisted, decode_migration_marker,
    decode_migration_pending, encode_bucket_map, encode_migration_marker, encode_migration_pending,
    memory_map_to_persisted, sanitize_io_reason, with_storage_dir_lock,
};

/// 跨平台文件持久化层的结构化诊断类别名。
const PERSISTENCE_DIAGNOSTIC_CATEGORY: &str = "FilePersistence";

/// 存量偏好迁移器的结构化诊断类别名。
const MIGRATOR_DIAGNOSTIC_CATEGORY: &str = "LegacyDefaultsMigrator";

/// 单个分桶文件在磁盘上的读取结果分类，严格区分缺失、完好与读取 / 版本异常。
enum BucketDiskLoad {
    /// 磁盘文件不存在（属于正常空分桶，可安全写入）。
    Missing,

    /// 磁盘文件存在且通过当前结构版本与内容校验。
    Loaded(BTreeMap<String, MemoryValue>),

    /// 磁盘文件存在但发生读取 I/O 失败、损坏或 `schemaVersion` 不兼容，未恢复前禁止自动覆盖。
    Unreadable(String),
}

/// 迁移标记文件 `migration.json` 的磁盘读取结果分类。
enum MigrationMarkerLoad {
    /// 尚未生成迁移标记文件。
    Missing,

    /// 已通过校验并读出完成的迁移版本号。
    Completed(u32),

    /// 文件存在但读取失败、损坏或 `schemaVersion` 不兼容，禁止自动覆盖。
    Unreadable(String),
}

/// 受互斥锁保护的分桶内存表、异常隔离集合与旧源兜底状态。
struct FilePersistenceState {
    /// 按 7 个分桶维护的内存键值表。
    buckets: HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,

    /// 读取失败、损坏或 `schemaVersion` 不兼容的分桶集合，未恢复或显式重置前禁止自动覆盖磁盘文件。
    unreadable_buckets: HashSet<StorageBucket>,

    /// 初始迁移完成前显式删除的键集合，防止读路径或重启重试时回退到旧源复活。
    suppressed_legacy_keys: BTreeSet<String>,

    /// 初始迁移完成前调用 `reset_settings()` 后屏蔽非用户数据键的旧源回退。
    legacy_settings_suppressed: bool,

    /// 已校验通过的磁盘迁移版本号（`0` 表示尚未完成初始迁移，`1` 表示待 v2 补偿迁移，`>= 2` 表示最新）。
    completed_migration_version: u32,

    /// `migration.json` 读取失败或结构版本不兼容时置为 `true`，禁止自动覆盖。
    migration_marker_unreadable: bool,

    /// 迁移完成前的只读旧存储兜底源；迁移升至最新版本或全量清空后立即解绑。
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

    /// 统一保护内存键值表与分桶状态更新，跨实例落盘顺序由目录文件锁进一步串行化。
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
        let marker_path = application_support_dir.join(MIGRATION_FILE_NAME);

        let (completed_migration_version, migration_marker_unreadable) =
            match load_migration_marker_from_disk(&marker_path) {
                MigrationMarkerLoad::Missing => (0, false),

                MigrationMarkerLoad::Completed(version) => (version, false),

                MigrationMarkerLoad::Unreadable(reason) => {
                    emit_read_failure(&reason, &marker_path);
                    (0, true)
                }
            };

        let (buckets, unreadable_buckets) = load_all_buckets(&application_support_dir);

        let (suppressed_legacy_keys, legacy_settings_suppressed) =
            if completed_migration_version == 0 && !migration_marker_unreadable {
                load_migration_pending_from_disk(
                    &application_support_dir.join(MIGRATION_PENDING_FILE_NAME),
                )
            } else {
                (BTreeSet::new(), false)
            };

        let effective_legacy = if completed_migration_version >= MIGRATION_VERSION {
            None
        } else {
            legacy
        };

        let should_migrate = migrate_immediately
            && completed_migration_version < MIGRATION_VERSION
            && !migration_marker_unreadable
            && effective_legacy.is_some();

        let instance = Arc::new(Self {
            application_support_dir,
            caches_dir,
            migration_lock: Mutex::new(()),
            state: Mutex::new(FilePersistenceState {
                buckets,
                unreadable_buckets,
                suppressed_legacy_keys,
                legacy_settings_suppressed,
                completed_migration_version,
                migration_marker_unreadable,
                legacy_fallback: effective_legacy,
            }),
        });

        if should_migrate {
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
        let guard = self.state.lock().expect("file persistence lock poisoned");

        guard.completed_migration_version >= MIGRATION_VERSION
            || (guard.legacy_fallback.is_none() && guard.completed_migration_version >= 1)
    }

    /// 返回指定分桶对应的磁盘文件路径。
    pub fn bucket_path(&self, bucket: StorageBucket) -> PathBuf {
        self.application_support_dir.join(bucket.file_name())
    }

    /// 返回迁移完成标记文件的磁盘路径。
    pub fn migration_marker_path(&self) -> PathBuf {
        self.application_support_dir.join(MIGRATION_FILE_NAME)
    }

    /// 返回迁移前待处理删除屏蔽状态文件的磁盘路径。
    fn migration_pending_path(&self) -> PathBuf {
        self.application_support_dir
            .join(MIGRATION_PENDING_FILE_NAME)
    }

    /// 执行幂等且带回读校验的存量偏好设置一次性迁移（含 v1 到 v2 补偿迁移）；成功或已迁移返回 `true`，失败时保留旧源只读兜底并返回 `false`。
    pub fn migrate(&self) -> bool {
        let _migration_guard = self
            .migration_lock
            .lock()
            .expect("file persistence migration lock poisoned");

        let marker_path = self.migration_marker_path();

        let (legacy, disk_version) = {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version >= MIGRATION_VERSION {
                guard.legacy_fallback = None;
                return true;
            }

            match load_migration_marker_from_disk(&marker_path) {
                MigrationMarkerLoad::Completed(version) if version >= MIGRATION_VERSION => {
                    guard.completed_migration_version = version;
                    guard.migration_marker_unreadable = false;
                    guard.legacy_fallback = None;
                    guard.suppressed_legacy_keys.clear();
                    return true;
                }

                MigrationMarkerLoad::Unreadable(reason) => {
                    guard.migration_marker_unreadable = true;
                    emit_migration_failure(&reason, &marker_path);
                    return false;
                }

                MigrationMarkerLoad::Completed(version) => {
                    let Some(port) = guard.legacy_fallback.clone() else {
                        return true;
                    };

                    (port, version)
                }

                MigrationMarkerLoad::Missing => {
                    let Some(port) = guard.legacy_fallback.clone() else {
                        return true;
                    };

                    (port, 0)
                }
            }
        };

        // 在不持有主状态锁与目录文件锁的情况下只读提取旧存储快照，避免跨 FFI 回调引发锁顺序反转。
        let prepared_full = if disk_version == 0 {
            match extract_legacy_snapshot(legacy.as_ref()) {
                Ok(snapshot) => Some(snapshot),

                Err(reason) => {
                    emit_migration_failure(&reason, &self.bucket_path(StorageBucket::Bookmarks));
                    return false;
                }
            }
        } else {
            None
        };

        let prepared_v2_action = extract_v2_double_click_action(legacy.as_ref());

        let locked_result = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            let current_version = match load_migration_marker_from_disk(&marker_path) {
                MigrationMarkerLoad::Completed(version) if version >= MIGRATION_VERSION => {
                    guard.completed_migration_version = version;
                    guard.migration_marker_unreadable = false;
                    guard.legacy_fallback = None;
                    guard.suppressed_legacy_keys.clear();
                    remove_file_if_exists(&self.migration_pending_path());
                    return true;
                }

                MigrationMarkerLoad::Unreadable(reason) => {
                    guard.migration_marker_unreadable = true;
                    emit_migration_failure(&reason, &marker_path);
                    return false;
                }

                MigrationMarkerLoad::Completed(version) => version,

                MigrationMarkerLoad::Missing => 0,
            };

            if current_version == 1 {
                return self.apply_v1_to_v2_migration_locked(
                    &mut guard,
                    prepared_v2_action,
                    &marker_path,
                );
            }

            let Some(extracted) = prepared_full else {
                // 极少见的并发切换：锁外观察为 v1 而锁内标记消失，安全返回 false 留待下次重试。
                emit_migration_failure("migration_state_changed", &marker_path);
                return false;
            };

            self.apply_initial_migration_locked(&mut guard, extracted, &marker_path)
        });

        match locked_result {
            Ok(succeeded) => succeeded,

            Err(err) => {
                emit_migration_failure(&sanitize_io_reason(&err), &self.application_support_dir);
                false
            }
        }
    }

    /// 在持有目录锁与状态锁的前提下执行 v1 到 v2 补偿迁移：仅在 `settings.json` 缺少有效双击动作且旧值有效时补写。
    fn apply_v1_to_v2_migration_locked(
        &self,
        guard: &mut FilePersistenceState,
        legacy_action: Option<String>,
        marker_path: &Path,
    ) -> bool {
        let settings_path = self.bucket_path(StorageBucket::Settings);

        let mut settings_entries = match load_bucket_from_disk(&settings_path) {
            BucketDiskLoad::Missing => BTreeMap::new(),

            BucketDiskLoad::Loaded(entries) => {
                guard.unreadable_buckets.remove(&StorageBucket::Settings);
                entries
            }

            BucketDiskLoad::Unreadable(reason) => {
                guard.unreadable_buckets.insert(StorageBucket::Settings);
                emit_migration_failure(&reason, &settings_path);
                return false;
            }
        };

        let has_valid_setting = matches!(
            settings_entries.get(WORKING_COPY_DOUBLE_CLICK_ACTION_KEY),
            Some(MemoryValue::String(value)) if is_valid_double_click_action(value)
        );

        if !has_valid_setting && let Some(action) = legacy_action {
            settings_entries.insert(
                WORKING_COPY_DOUBLE_CLICK_ACTION_KEY.to_owned(),
                MemoryValue::String(action),
            );

            if let Err(reason) = write_bucket_entries(&settings_path, &settings_entries) {
                emit_migration_failure(&reason, &settings_path);
                return false;
            }

            if let Err(reason) = verify_bucket_readback(&settings_path, &settings_entries) {
                emit_migration_failure(&reason, &settings_path);
                return false;
            }

            guard
                .buckets
                .insert(StorageBucket::Settings, settings_entries);
        }

        if let Err(reason) = write_and_verify_migration_marker(marker_path) {
            emit_migration_failure(&reason, marker_path);
            return false;
        }

        guard.completed_migration_version = MIGRATION_VERSION;
        guard.migration_marker_unreadable = false;
        guard.legacy_fallback = None;
        guard.suppressed_legacy_keys.clear();
        remove_file_if_exists(&self.migration_pending_path());
        true
    }

    /// 在持有目录锁与状态锁的前提下执行完整初始迁移：核对异常分桶、合并磁盘与旧源并排除持久化删除键。
    fn apply_initial_migration_locked(
        &self,
        guard: &mut FilePersistenceState,
        extracted: BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
        marker_path: &Path,
    ) -> bool {
        let pending_path = self.migration_pending_path();
        let (disk_suppressed_keys, disk_settings_suppressed) =
            load_migration_pending_from_disk(&pending_path);

        let mut effective_suppressed = guard.suppressed_legacy_keys.clone();
        effective_suppressed.extend(disk_suppressed_keys);
        let effective_settings_suppressed =
            guard.legacy_settings_suppressed || disk_settings_suppressed;

        // 1. 从磁盘重新加载全部既有分桶；任一分桶读取异常或版本不兼容时中止迁移，禁止自动覆盖。
        let mut merged_buckets: HashMap<StorageBucket, BTreeMap<String, MemoryValue>> =
            HashMap::new();
        let mut existed_on_disk: HashSet<StorageBucket> = HashSet::new();

        for bucket in StorageBucket::ALL {
            let path = self.bucket_path(bucket);

            match load_bucket_from_disk(&path) {
                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);
                }

                BucketDiskLoad::Loaded(mut entries) => {
                    guard.unreadable_buckets.remove(&bucket);
                    existed_on_disk.insert(bucket);

                    // 移除已登记删除的键，防止前一次失败迁移残留的部分分桶文件复活已删记录。
                    entries.retain(|key, _| !effective_suppressed.contains(key));

                    if !entries.is_empty() {
                        merged_buckets.insert(bucket, entries);
                    }
                }

                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    emit_migration_failure(&reason, &path);
                    return false;
                }
            }
        }

        // 保留当前会话中因磁盘曾短暂不可写而仅留在内存的有效写入（不覆盖磁盘已有的更新值）。
        for (&bucket, entries) in &guard.buckets {
            let target_bucket = merged_buckets.entry(bucket).or_default();

            for (key, value) in entries {
                if effective_suppressed.contains(key) {
                    continue;
                }

                target_bucket
                    .entry(key.clone())
                    .or_insert_with(|| value.clone());
            }

            if target_bucket.is_empty() {
                merged_buckets.remove(&bucket);
            }
        }

        // 2. 合并旧存储快照，保留磁盘已有键值并跳过显式删除与已重置的设置类键。
        for (bucket, entries) in extracted {
            if effective_settings_suppressed && !bucket.is_user_data() {
                continue;
            }

            let target_bucket = merged_buckets.entry(bucket).or_default();

            for (key, value) in entries {
                if effective_suppressed.contains(&key) {
                    continue;
                }

                target_bucket.entry(key).or_insert(value);
            }

            if target_bucket.is_empty() {
                merged_buckets.remove(&bucket);
            }
        }

        let buckets_to_write: Vec<StorageBucket> = StorageBucket::ALL
            .into_iter()
            .filter(|bucket| {
                merged_buckets
                    .get(bucket)
                    .is_some_and(|entries| !entries.is_empty())
            })
            .collect();

        // 3. 逐分桶原子落盘；若某分桶因删除过滤而变空且原磁盘存在文件，则移除空分桶文件。
        for bucket in StorageBucket::ALL {
            let path = self.bucket_path(bucket);

            if let Some(entries) = merged_buckets.get(&bucket)
                && !entries.is_empty()
            {
                if let Err(reason) = write_bucket_entries(&path, entries) {
                    emit_migration_failure(&reason, &path);
                    return false;
                }
            } else if existed_on_disk.contains(&bucket)
                && let Err(err) = fs::remove_file(&path)
                && err.kind() != io::ErrorKind::NotFound
            {
                emit_migration_failure(&sanitize_io_reason(&err), &path);
                return false;
            }
        }

        // 4. 逐分桶从磁盘重新读取并核对内容与预期快照完全一致。
        for &bucket in &buckets_to_write {
            let path = self.bucket_path(bucket);
            let entries = merged_buckets
                .get(&bucket)
                .expect("non-empty bucket must exist");

            if let Err(reason) = verify_bucket_readback(&path, entries) {
                emit_migration_failure(&reason, &path);
                return false;
            }
        }

        // 5. 仅在全部分桶落盘与回读校验全部通过后，原子写出并回读校验 `migration.json`。
        if let Err(reason) = write_and_verify_migration_marker(marker_path) {
            emit_migration_failure(&reason, marker_path);
            return false;
        }

        guard.buckets = merged_buckets;
        guard.completed_migration_version = MIGRATION_VERSION;
        guard.migration_marker_unreadable = false;
        guard.legacy_fallback = None;
        guard.suppressed_legacy_keys.clear();
        guard.legacy_settings_suppressed = false;
        remove_file_if_exists(&pending_path);
        true
    }

    /// 清空全部非用户数据分桶（`settings.json` 与 `repository-state.json`），完整保留 5 个用户数据分桶与 `migration.json`。
    pub fn reset_settings(&self) {
        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            for bucket in StorageBucket::ALL {
                if bucket.is_user_data() {
                    continue;
                }

                guard.buckets.remove(&bucket);
                guard.unreadable_buckets.remove(&bucket);
                remove_file_if_exists(&self.bucket_path(bucket));
            }

            guard.legacy_settings_suppressed = true;

            if guard.completed_migration_version == 0 {
                self.persist_migration_pending_locked(&guard);
            }
        });

        if locked.is_err() {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            for bucket in StorageBucket::ALL {
                if bucket.is_user_data() {
                    continue;
                }

                guard.buckets.remove(&bucket);
                guard.unreadable_buckets.remove(&bucket);
            }

            guard.legacy_settings_suppressed = true;
        }
    }

    /// 清空全部 7 个分桶、移除对应磁盘文件与 `Activity/` / `Baselines/` 下的 `.json` 归档，保留 `Themes/` 与 `migration.json`，并解绑旧源回退。
    pub fn clear_all(&self) {
        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            for bucket in StorageBucket::ALL {
                guard.buckets.remove(&bucket);
                guard.unreadable_buckets.remove(&bucket);
                remove_file_if_exists(&self.bucket_path(bucket));
            }

            remove_file_if_exists(&self.migration_pending_path());
            remove_json_files_in_dir(&self.application_support_dir.join("Activity"));
            remove_json_files_in_dir(&self.application_support_dir.join("Baselines"));

            guard.legacy_fallback = None;
            guard.suppressed_legacy_keys.clear();
            guard.legacy_settings_suppressed = true;
        });

        if locked.is_err() {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            for bucket in StorageBucket::ALL {
                guard.buckets.remove(&bucket);
                guard.unreadable_buckets.remove(&bucket);
            }

            guard.legacy_fallback = None;
            guard.suppressed_legacy_keys.clear();
            guard.legacy_settings_suppressed = true;
        }
    }

    /// 在持锁状态下将迁移前删除与重置状态原子落盘至 `.migration-pending.json`，为空时清理该文件。
    fn persist_migration_pending_locked(&self, guard: &FilePersistenceState) {
        let pending_path = self.migration_pending_path();
        let pending = MigrationPendingState::new(
            guard.suppressed_legacy_keys.clone(),
            guard.legacy_settings_suppressed,
        );

        if pending.is_empty() {
            remove_file_if_exists(&pending_path);
            return;
        }

        let bytes = match encode_migration_pending(&pending) {
            Ok(bytes) => bytes,

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), &pending_path);
                return;
            }
        };

        if let Err(err) = atomic_write_storage_file(&pending_path, &bytes) {
            emit_write_failure(&sanitize_io_reason(&err), &pending_path);
        }
    }

    /// 按键读取值：优先查内存表，未命中且尚未完成初始迁移时在锁外只读回退到旧源。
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

            if guard.completed_migration_version >= 1
                || guard.migration_marker_unreadable
                || guard.unreadable_buckets.contains(&bucket)
                || guard.suppressed_legacy_keys.contains(key)
                || (guard.legacy_settings_suppressed && !bucket.is_user_data())
            {
                return None;
            }

            guard.legacy_fallback.clone()
        };

        legacy.and_then(|port| from_legacy(port.as_ref()))
    }

    /// 写入单条键值：在跨实例目录锁内重读磁盘分桶合并后原子落盘；若磁盘原分桶不可读或版本不兼容则保护原文件不覆盖。
    fn write_value(&self, key: &str, value: MemoryValue) {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path(bucket);
        let mut pending_value = Some(value);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let value = pending_value.take().expect("pending value must be present");
            let mut guard = self.state.lock().expect("file persistence lock poisoned");
            let was_suppressed = guard.suppressed_legacy_keys.remove(key);

            match load_bucket_from_disk(&path) {
                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    guard
                        .buckets
                        .entry(bucket)
                        .or_default()
                        .insert(key.to_owned(), value);
                    emit_protected_write_skipped(&reason, &path);
                }

                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);
                    let mut merged = BTreeMap::new();
                    merged.insert(key.to_owned(), value);

                    if let Err(reason) = write_bucket_entries(&path, &merged) {
                        emit_write_failure(&reason, &path);
                    }

                    guard.buckets.insert(bucket, merged);
                }

                BucketDiskLoad::Loaded(mut disk_entries) => {
                    guard.unreadable_buckets.remove(&bucket);
                    disk_entries.insert(key.to_owned(), value.clone());

                    if let Err(reason) = write_bucket_entries(&path, &disk_entries) {
                        emit_write_failure(&reason, &path);
                        guard
                            .buckets
                            .entry(bucket)
                            .or_default()
                            .insert(key.to_owned(), value);
                    } else {
                        guard.buckets.insert(bucket, disk_entries);
                    }
                }
            }

            if was_suppressed && guard.completed_migration_version == 0 {
                self.persist_migration_pending_locked(&guard);
            }
        });

        if let Err(err) = locked {
            let value = pending_value
                .take()
                .expect("pending value unused when dir lock fails");
            let mut guard = self.state.lock().expect("file persistence lock poisoned");
            guard.suppressed_legacy_keys.remove(key);
            guard
                .buckets
                .entry(bucket)
                .or_default()
                .insert(key.to_owned(), value);
            emit_write_failure(&sanitize_io_reason(&err), &path);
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

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version == 0 {
                guard.suppressed_legacy_keys.insert(key.to_owned());
                self.persist_migration_pending_locked(&guard);
            }

            match load_bucket_from_disk(&path) {
                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);

                    if let Some(entries) = guard.buckets.get_mut(&bucket) {
                        entries.remove(key);

                        if entries.is_empty() {
                            guard.buckets.remove(&bucket);
                        }
                    }

                    emit_protected_write_skipped(&reason, &path);
                }

                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);

                    if let Some(entries) = guard.buckets.get_mut(&bucket) {
                        entries.remove(key);

                        if entries.is_empty() {
                            guard.buckets.remove(&bucket);
                        }
                    }
                }

                BucketDiskLoad::Loaded(mut disk_entries) => {
                    guard.unreadable_buckets.remove(&bucket);
                    let removed_from_disk = disk_entries.remove(key).is_some();

                    if disk_entries.is_empty() {
                        guard.buckets.remove(&bucket);

                        if removed_from_disk
                            && let Err(err) = fs::remove_file(&path)
                            && err.kind() != io::ErrorKind::NotFound
                        {
                            emit_write_failure(&sanitize_io_reason(&err), &path);
                        }
                    } else {
                        if removed_from_disk
                            && let Err(reason) = write_bucket_entries(&path, &disk_entries)
                        {
                            emit_write_failure(&reason, &path);
                        }

                        guard.buckets.insert(bucket, disk_entries);
                    }
                }
            }
        });

        if locked.is_err() {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version == 0 {
                guard.suppressed_legacy_keys.insert(key.to_owned());
            }

            if let Some(entries) = guard.buckets.get_mut(&bucket) {
                entries.remove(key);

                if entries.is_empty() {
                    guard.buckets.remove(&bucket);
                }
            }
        }
    }
}

/// 读取并解码磁盘上的单个分桶文件，明确区分缺失、完好与异常状态。
fn load_bucket_from_disk(path: &Path) -> BucketDiskLoad {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,

        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return BucketDiskLoad::Missing;
        }

        Err(err) => return BucketDiskLoad::Unreadable(sanitize_io_reason(&err)),
    };

    match decode_bucket_memory(&bytes) {
        Ok(entries) => BucketDiskLoad::Loaded(entries),
        Err(err) => BucketDiskLoad::Unreadable(err.safe_reason()),
    }
}

/// 启动时加载全部分桶文件；单个缺失文件静默视为空，单个损坏或版本不兼容文件隔离保护并上报脱敏诊断。
fn load_all_buckets(
    support_dir: &Path,
) -> (
    HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    HashSet<StorageBucket>,
) {
    let mut loaded = HashMap::new();
    let mut unreadable = HashSet::new();

    for bucket in StorageBucket::ALL {
        let path = support_dir.join(bucket.file_name());

        match load_bucket_from_disk(&path) {
            BucketDiskLoad::Missing => {}

            BucketDiskLoad::Loaded(entries) => {
                if !entries.is_empty() {
                    loaded.insert(bucket, entries);
                }
            }

            BucketDiskLoad::Unreadable(reason) => {
                unreadable.insert(bucket);
                emit_read_failure(&reason, &path);
            }
        }
    }

    (loaded, unreadable)
}

/// 读取并分类校验 `migration.json` 状态。
fn load_migration_marker_from_disk(path: &Path) -> MigrationMarkerLoad {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,

        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return MigrationMarkerLoad::Missing;
        }

        Err(err) => return MigrationMarkerLoad::Unreadable(sanitize_io_reason(&err)),
    };

    match decode_migration_marker(&bytes) {
        Ok(completed) => MigrationMarkerLoad::Completed(completed),
        Err(err) => MigrationMarkerLoad::Unreadable(err.safe_reason()),
    }
}

/// 读取迁移前持久化的待处理删除屏蔽状态文件；缺失时返回空状态，损坏时上报诊断并回退空状态。
fn load_migration_pending_from_disk(path: &Path) -> (BTreeSet<String>, bool) {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,

        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return (BTreeSet::new(), false);
        }

        Err(err) => {
            emit_read_failure(&sanitize_io_reason(&err), path);
            return (BTreeSet::new(), false);
        }
    };

    match decode_migration_pending(&bytes) {
        Ok(state) => (
            state.suppressed_legacy_keys,
            state.legacy_settings_suppressed,
        ),

        Err(err) => {
            emit_read_failure(&err.safe_reason(), path);
            (BTreeSet::new(), false)
        }
    }
}

/// 将分桶表序列化、验证可无损回读后原子写入磁盘，失败时返回安全短原因标识。
fn write_bucket_entries(
    path: &Path,
    entries: &BTreeMap<String, MemoryValue>,
) -> Result<(), String> {
    let bytes = encode_bucket_map(entries).map_err(|err| sanitize_io_reason(&err))?;

    // 替换原文件前先验证编码结果可完整解码，阻断单向可写不可读导致的数据丢失。
    decode_bucket_persisted(&bytes).map_err(|err| err.safe_reason())?;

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

/// 上报异常分桶文件受保护而跳过自动覆盖或删除的结构化诊断日志。
fn emit_protected_write_skipped(reason: &str, path: &Path) {
    emit_diagnostic(
        PERSISTENCE_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "持久化存储文件读取异常或版本不兼容，已跳过覆盖以保护原数据",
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
