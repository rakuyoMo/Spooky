//! 三点核对一致性文件快照、分桶与迁移标记加载 / 原子写盘、读快路径、缓存刷新与脱敏诊断。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::engine::bookmarks::json_nesting_depth_within;
use crate::engine::credentials::PullRequestAssociations;
use crate::engine::hosting_accounts::{HostingAccountsEngine, decode_active_account_ids};
use crate::engine::ports::{DataLoadState, DecodedLoad, PersistencePort, RawDataEntry};
use crate::foundation::{DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic};

use super::clear::has_active_pending_clear;
use super::migration::is_legacy_fallback_allowed_for;
use super::structured_replay::{
    StructuredBucketReplayPlan, overlay_unconflicted_associations_on_disk,
    plan_structured_ops_replay_for_bucket,
};
use super::wire::{
    MIGRATION_VERSION, MemoryValue, MigrationPendingState, StorageBucket,
    atomic_write_storage_file, decode_bucket_memory, decode_migration_marker,
    decode_migration_pending, encode_bucket_map, sanitize_io_reason, validate_memory_bucket_values,
};
use super::{
    BucketDiskLoad, BucketFileStamp, CachedBucketStamp, ConsistentFileSnapshot, FilePersistence,
    FilePersistenceState, LoadedBuckets, MAX_CONSISTENT_READ_ATTEMPTS,
    MAX_WRITTEN_BUCKET_JSON_DEPTH, MIGRATOR_DIAGNOSTIC_CATEGORY, MigrationMarkerLoad,
    PERSISTENCE_DIAGNOSTIC_CATEGORY, PendingMigrationOp,
};

/// 锁外预读 `legacy_fallback` 中 `hostingAccounts` 的三态结果，避免持目录锁或内部状态锁期间跨端口回调。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LegacyAccountPreload {
    /// 旧存储中不存在 `hostingAccounts` 键。
    Missing,

    /// 旧存储中存在二进制 / JSON 载荷。
    Bytes(Vec<u8>),

    /// 旧存储不可用或对应键的值类型不是二进制载荷。
    Invalid,
}

impl FilePersistence {
    /// 为非待清理分桶的写操作加载目标分桶的当前磁盘态及其一致性指纹；
    /// 不在此处提前推进缓存指纹，由调用方在确认内存缓存与磁盘态一致后提交，失败或保护早退时置为 `Invalidated`。
    pub(super) fn load_bucket_for_write_locked(
        &self,
        bucket: StorageBucket,
    ) -> (BucketDiskLoad, CachedBucketStamp) {
        let path = self.bucket_path_ref(bucket);
        load_bucket_from_disk_with_stamp(path)
    }

    /// 若指定分桶无未冲突的待执行整桶清理且磁盘文件指纹变化，经三点一致性读取重新加载并按代次与旧指纹原子发布快照；
    /// 桶内个别尚未判定冲突的本地待落盘键保留其内存乐观视图，其余键（含冲突键与同桶无关键）立即刷新为最新磁盘状态。
    pub(super) fn refresh_bucket_cache_if_stale(&self, bucket: StorageBucket) {
        let (has_active_clear, known_stamp, observed_epoch) = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            (
                has_active_pending_clear(&guard, bucket),
                guard.bucket_stamp(bucket),
                guard.bucket_epoch(bucket),
            )
        };

        if has_active_clear {
            return;
        }

        let path = self.bucket_path_ref(bucket);
        let disk_stamp = CachedBucketStamp::from_disk_stamp(read_file_stamp(path));

        if disk_stamp == known_stamp {
            return;
        }

        let (disk_load, verified_stamp) = load_bucket_from_disk_with_stamp(path);
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);

        #[cfg(test)]
        {
            let hook = self
                .after_refresh_read_hook
                .lock()
                .expect("refresh read hook lock poisoned")
                .clone();

            if let Some(hook) = hook {
                hook(bucket);
            }
        }

        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        // 并发读者交错返回保护：若期间发起整桶清理、有本地写或其他快读者已发布新快照并推进代次，直接放弃发布旧快照。
        if has_active_pending_clear(&guard, bucket)
            || guard.bucket_epoch(bucket) != observed_epoch
            || guard.bucket_stamp(bucket) != known_stamp
        {
            return;
        }

        match disk_load {
            BucketDiskLoad::Missing => {
                guard.unreadable_buckets.remove(&bucket);
                let disk_entries = BTreeMap::new();
                let active_accounts = (bucket == StorageBucket::HostingAccounts).then(|| {
                    self.resolve_effective_active_accounts_locked(
                        &mut guard,
                        &disk_entries,
                        false,
                        legacy_accounts.as_ref(),
                    )
                });
                apply_disk_bucket_with_local_overlay(
                    &mut guard,
                    bucket,
                    disk_entries,
                    active_accounts.as_ref(),
                );
            }

            BucketDiskLoad::Loaded(entries) => {
                guard.unreadable_buckets.remove(&bucket);
                let active_accounts = (bucket == StorageBucket::HostingAccounts).then(|| {
                    self.resolve_effective_active_accounts_locked(
                        &mut guard,
                        &entries,
                        false,
                        legacy_accounts.as_ref(),
                    )
                });
                apply_disk_bucket_with_local_overlay(
                    &mut guard,
                    bucket,
                    entries,
                    active_accounts.as_ref(),
                );
            }

            BucketDiskLoad::Unreadable(reason) => {
                guard.unreadable_buckets.insert(bucket);
                emit_read_failure(&reason, path);
            }
        }

        guard.set_bucket_stamp(bucket, verified_stamp);
        guard.bump_bucket_epoch(bucket);
    }

    /// 按键读取值：已完成迁移时走单次 `stat` + 单次锁的零路径分配快路径；未命中且尚未完成初始迁移时回退旧源。
    pub(super) fn read_value<T>(
        &self,
        key: &str,
        from_memory: impl FnOnce(&MemoryValue) -> Option<T>,
        from_legacy: impl FnOnce(&dyn PersistencePort) -> Option<T>,
    ) -> Option<T> {
        let bucket = StorageBucket::for_key(key);

        if self.migration_completed_fast.load(Ordering::Acquire) {
            let disk_stamp =
                CachedBucketStamp::from_disk_stamp(read_file_stamp(self.bucket_path_ref(bucket)));

            {
                let guard = self.state.lock().expect("file persistence lock poisoned");

                if has_active_pending_clear(&guard, bucket)
                    || key_has_unconflicted_local_pending(&guard, bucket, key)
                    || guard.bucket_stamp(bucket) == disk_stamp
                {
                    return guard
                        .buckets
                        .get(&bucket)
                        .and_then(|map| map.get(key))
                        .and_then(from_memory);
                }
            }

            self.refresh_bucket_cache_if_stale(bucket);

            let guard = self.state.lock().expect("file persistence lock poisoned");
            return guard
                .buckets
                .get(&bucket)
                .and_then(|map| map.get(key))
                .and_then(from_memory);
        }

        self.refresh_migration_state_if_completed();
        self.refresh_bucket_cache_if_stale(bucket);

        let legacy = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            if let Some(value) = guard.buckets.get(&bucket).and_then(|map| map.get(key)) {
                return from_memory(value);
            }

            // 本地挂起队列已将该键置空且尚未落盘时，直接返回缺失，不回退读取旧源。
            if key_has_unconflicted_local_pending(&guard, bucket, key)
                || !is_legacy_fallback_allowed_for(&guard, bucket, key)
            {
                return None;
            }

            guard.legacy_fallback.clone()
        };

        legacy.and_then(|port| from_legacy(port.as_ref()))
    }

    /// 锁外按需从旧存储读取集合键的初始兜底值（仅当尚未完成初始迁移且内存不含该键时读取）。
    pub(super) fn load_legacy_collection_value_unlocked(
        &self,
        bucket: StorageBucket,
        key: &str,
        reader: impl FnOnce(&dyn PersistencePort) -> Option<MemoryValue>,
    ) -> Option<MemoryValue> {
        let legacy_port = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            let has_in_memory = guard
                .buckets
                .get(&bucket)
                .is_some_and(|entries| entries.contains_key(key));

            if !has_in_memory && is_legacy_fallback_allowed_for(&guard, bucket, key) {
                guard.legacy_fallback.clone()
            } else {
                None
            }
        };

        legacy_port.and_then(|port| reader(port.as_ref()))
    }

    /// 锁外按需预读旧存储中的原始二进制键字节（防止跨回调引发锁顺序反转）。
    pub(super) fn preload_legacy_data_bytes_unlocked(
        &self,
        bucket: StorageBucket,
        key: &str,
    ) -> Option<Vec<u8>> {
        if self.migration_completed_fast.load(Ordering::Acquire) {
            return None;
        }

        let legacy_port = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            let has_in_memory = guard
                .buckets
                .get(&bucket)
                .is_some_and(|entries| entries.contains_key(key));

            if !has_in_memory && is_legacy_fallback_allowed_for(&guard, bucket, key) {
                guard.legacy_fallback.clone()
            } else {
                None
            }
        };

        legacy_port.and_then(|port| port.data(key))
    }

    /// 锁外轻量预读旧存储中的 `hostingAccounts` 三态载荷；
    /// 仅在目标分桶为 `StorageBucket::HostingAccounts` 且尚未完成迁移并配置了旧存储时访问旧源，
    /// 常规迁移已完成态仅执行一次原子读即返回 `None`。
    pub(super) fn preload_legacy_hosting_accounts_unlocked(
        &self,
        bucket: StorageBucket,
    ) -> Option<LegacyAccountPreload> {
        if bucket != StorageBucket::HostingAccounts
            || self.migration_completed_fast.load(Ordering::Acquire)
        {
            return None;
        }

        let legacy_port = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version != 0 {
                None
            } else {
                guard.legacy_fallback.clone()
            }
        };

        let result =
            legacy_port.map(
                |port| match port.data_load_state(HostingAccountsEngine::KEY) {
                    DataLoadState::Missing => LegacyAccountPreload::Missing,
                    DataLoadState::Bytes(bytes) => LegacyAccountPreload::Bytes(bytes),
                    DataLoadState::Unusable => LegacyAccountPreload::Invalid,
                },
            );

        #[cfg(test)]
        {
            let hook = self
                .after_legacy_account_preload_hook
                .lock()
                .expect("legacy account preload hook lock poisoned")
                .clone();

            if let Some(hook) = hook {
                hook();
            }
        }

        result
    }

    /// 在持有内部状态锁的前提下统一解析 `hostingAccounts` 的原始载荷视图：
    /// 1. 分桶损坏门禁：磁盘或缓存标记不可读时立即返回 `Unusable`，严禁回退旧源；
    /// 2. 挂起清空待决策门禁：处于 `pending_bucket_clears` 期间仅读取 `working_entries`，严禁回退清空前旧源；
    /// 3. 新分桶优先：`working_entries` 含 `hostingAccounts` 时直接按新分桶返回；
    /// 4. 锁内二次核验 `migration.json`、`.migration-pending.json` 与内存屏蔽操作，确认仍未迁移且未被屏蔽后才使用旧源预读结果。
    pub(super) fn resolve_effective_hosting_accounts_entry_locked<'a>(
        &self,
        guard: &mut FilePersistenceState,
        working_entries: &'a BTreeMap<String, MemoryValue>,
        hosting_disk_unreadable: bool,
        preloaded_legacy: Option<&'a LegacyAccountPreload>,
    ) -> RawDataEntry<'a> {
        let bucket = StorageBucket::HostingAccounts;
        let key = HostingAccountsEngine::KEY;

        // 1. 分桶损坏门禁：严禁在分桶损坏时借旧源回退绕过校验。
        if hosting_disk_unreadable || guard.unreadable_buckets.contains(&bucket) {
            return RawDataEntry::Unusable;
        }

        // 2. 新分桶优先：只要工作副本中存在该键（无论有效、为空数组还是损坏），一律不读旧源。
        if let Some(value) = working_entries.get(key) {
            return match value {
                MemoryValue::Data { raw_bytes, .. } => RawDataEntry::Bytes(raw_bytes.as_slice()),
                _ => RawDataEntry::Unusable,
            };
        }

        // 3. 挂起清空待决策门禁：清空待确认期间新存储视图视为空，严禁回退清空前的旧源。
        if guard.pending_bucket_clears.contains_key(&bucket) {
            return RawDataEntry::Missing;
        }

        // 4. 锁内二次核验迁移完成态与删除屏蔽状态，防止锁外预读复活已删或已迁移的旧源账号；
        //    `.migration-pending.json` 不可读时按损坏门禁返回 `Unusable`。
        if guard.completed_migration_version != 0 {
            return RawDataEntry::Missing;
        }

        if guard.legacy_fallback.is_some() && guard.migration_pending_unreadable {
            return RawDataEntry::Unusable;
        }

        if !is_legacy_fallback_allowed_for(guard, bucket, key) {
            return RawDataEntry::Missing;
        }

        let mut suppressed_in_ops: Option<bool> = None;

        for op in &guard.pending_migration_ops {
            match op {
                PendingMigrationOp::SuppressKey { key: op_key, .. } if op_key == key => {
                    suppressed_in_ops = Some(true);
                }

                PendingMigrationOp::UnsuppressKey(op_key) if op_key == key => {
                    suppressed_in_ops = Some(false);
                }

                PendingMigrationOp::SuppressLegacyBucket(op_bucket) if *op_bucket == bucket => {
                    suppressed_in_ops = Some(true);
                }

                _ => {}
            }
        }

        if suppressed_in_ops == Some(true) {
            return RawDataEntry::Missing;
        }

        let (marker_load, marker_stamp) =
            load_migration_marker_with_stamp(self.migration_marker_path_ref());

        match marker_load {
            MigrationMarkerLoad::Completed(version) if version > 0 => {
                if !guard.has_any_pending_clear() && version >= MIGRATION_VERSION {
                    guard.completed_migration_version = version;
                    guard.migration_marker_stamp = marker_stamp;
                    guard.migration_marker_unreadable = false;
                    guard.migration_pending_unreadable = false;
                    guard.pending_migration_marker_write = false;
                    guard.legacy_fallback = None;
                    guard.legacy_all_suppressed = false;
                    guard.suppressed_legacy_keys.clear();
                    guard.suppressed_disk_bases.clear();
                    guard.suppressed_legacy_buckets.clear();
                    guard.pending_migration_ops.clear();
                    guard.saved_migration_pending_for_clear = None;
                    guard.legacy_settings_suppressed = false;
                    guard.bump_migration_epoch();
                    self.mark_migration_completed_fast(version);
                }

                return RawDataEntry::Missing;
            }

            MigrationMarkerLoad::Unreadable(_) => {
                guard.migration_marker_unreadable = true;
                return RawDataEntry::Missing;
            }

            _ => {}
        }

        match load_migration_pending_state_from_disk(self.migration_pending_path_ref()) {
            MigrationPendingDiskLoad::Missing => {
                guard.migration_pending_unreadable = false;
            }

            MigrationPendingDiskLoad::Loaded(disk_pending) => {
                guard.migration_pending_unreadable = false;

                if disk_pending.suppressed_legacy_keys.contains(key)
                    && suppressed_in_ops != Some(false)
                {
                    guard.suppressed_legacy_keys.insert(key.to_owned());
                    return RawDataEntry::Missing;
                }

                if disk_pending.suppressed_legacy_buckets.contains(&bucket) {
                    guard.suppressed_legacy_buckets.insert(bucket);
                    return RawDataEntry::Missing;
                }
            }

            MigrationPendingDiskLoad::Unreadable(_) => {
                // `.migration-pending.json` 损坏或不可读时无法确认旧源账号是否已被删除屏蔽，
                // 置位 `migration_pending_unreadable` 并按损坏门禁返回 `Unusable`，严禁回退旧源复活已删账号。
                guard.migration_pending_unreadable = true;
                return RawDataEntry::Unusable;
            }
        }

        match preloaded_legacy {
            Some(LegacyAccountPreload::Bytes(bytes)) => RawDataEntry::Bytes(bytes.as_slice()),
            Some(LegacyAccountPreload::Invalid) => RawDataEntry::Unusable,
            None | Some(LegacyAccountPreload::Missing) => RawDataEntry::Missing,
        }
    }

    /// 统一解码 `StorageBucket::HostingAccounts` 的有效活跃托管账号 ID 列表。
    pub(super) fn resolve_effective_active_accounts_locked(
        &self,
        guard: &mut FilePersistenceState,
        working_entries: &BTreeMap<String, MemoryValue>,
        hosting_disk_unreadable: bool,
        preloaded_legacy: Option<&LegacyAccountPreload>,
    ) -> DecodedLoad<Vec<String>> {
        let entry = self.resolve_effective_hosting_accounts_entry_locked(
            guard,
            working_entries,
            hosting_disk_unreadable,
            preloaded_legacy,
        );
        decode_active_account_ids(entry)
    }

    /// 在持有内部状态锁的前提下为指定分桶规划结构化待补偿队列重放；
    /// 若涉及 `StorageBucket::HostingAccounts` 的关联队列，先经统一解析器计算有效活跃账号集合。
    pub(super) fn plan_structured_ops_replay_for_bucket_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        working_entries: &mut BTreeMap<String, MemoryValue>,
        preloaded_legacy: Option<&LegacyAccountPreload>,
    ) -> StructuredBucketReplayPlan {
        let has_assoc_queue = bucket == StorageBucket::HostingAccounts
            && guard
                .pending_structured_ops
                .get(&bucket)
                .and_then(|queues| queues.get(PullRequestAssociations::KEY))
                .is_some_and(|queue| !queue.is_empty());

        let active_accounts = has_assoc_queue.then(|| {
            self.resolve_effective_active_accounts_locked(
                guard,
                working_entries,
                false,
                preloaded_legacy,
            )
        });

        plan_structured_ops_replay_for_bucket(
            working_entries,
            guard.pending_structured_ops.get(&bucket),
            active_accounts.as_ref(),
        )
    }
}

/// 判断指定分桶中的单个键当前是否带有尚未判定冲突、需要保留本地内存乐观视图的待落盘写操作。
pub(super) fn key_has_unconflicted_local_pending(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) -> bool {
    guard
        .pending_writes
        .get(&bucket)
        .is_some_and(|map| map.contains_key(key))
        || guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|map| map.contains_key(key))
        || guard
            .pending_structured_ops
            .get(&bucket)
            .and_then(|map| map.get(key))
            .is_some_and(|queue| !queue.is_empty() && !queue.has_conflict)
}

/// 收集指定分桶内所有尚未判定冲突、需在磁盘重读后保留本地内存视图的键集合。
pub(super) fn unconflicted_pending_keys_in_bucket(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
) -> HashSet<String> {
    let mut keys = HashSet::new();

    if let Some(map) = guard.pending_writes.get(&bucket) {
        keys.extend(map.keys().cloned());
    }

    if let Some(map) = guard.pending_collection_ops.get(&bucket) {
        keys.extend(map.keys().cloned());
    }

    if let Some(map) = guard.pending_structured_ops.get(&bucket) {
        for (key, queue) in map {
            if !queue.is_empty() && !queue.has_conflict {
                keys.insert(key.clone());
            }
        }
    }

    keys
}

/// 将从磁盘一致性重读到的分桶条目发布到内存缓存，同时保留桶内个别未冲突待写键的本地乐观视图。
pub(super) fn apply_disk_bucket_with_local_overlay(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    mut disk_entries: BTreeMap<String, MemoryValue>,
    effective_active_accounts: Option<&DecodedLoad<Vec<String>>>,
) {
    let preserved_keys = unconflicted_pending_keys_in_bucket(guard, bucket);

    if !preserved_keys.is_empty() {
        let local_map = guard.buckets.get(&bucket);
        let has_assoc_structured_queue = bucket == StorageBucket::HostingAccounts
            && !guard
                .pending_writes
                .get(&bucket)
                .is_some_and(|map| map.contains_key(PullRequestAssociations::KEY))
            && !guard
                .pending_collection_ops
                .get(&bucket)
                .is_some_and(|map| map.contains_key(PullRequestAssociations::KEY))
            && guard
                .pending_structured_ops
                .get(&bucket)
                .and_then(|map| map.get(PullRequestAssociations::KEY))
                .is_some();

        for key in &preserved_keys {
            if has_assoc_structured_queue && key == PullRequestAssociations::KEY {
                continue;
            }

            match local_map.and_then(|map| map.get(key)).cloned() {
                Some(local_val) => {
                    disk_entries.insert(key.clone(), local_val);
                }

                None => {
                    disk_entries.remove(key);
                }
            }
        }
    }

    // 对 `hostingAssociations` 仅按远端粒度叠加未冲突待写项，确保他例写入的其他远端立即可见。
    if bucket == StorageBucket::HostingAccounts
        && !guard
            .pending_writes
            .get(&bucket)
            .is_some_and(|map| map.contains_key(PullRequestAssociations::KEY))
        && !guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|map| map.contains_key(PullRequestAssociations::KEY))
        && let Some(queue) = guard
            .pending_structured_ops
            .get(&bucket)
            .and_then(|map| map.get(PullRequestAssociations::KEY))
    {
        overlay_unconflicted_associations_on_disk(
            &mut disk_entries,
            queue,
            effective_active_accounts,
        );
    }

    if disk_entries.is_empty() {
        guard.buckets.remove(&bucket);
    } else {
        guard.buckets.insert(bucket, disk_entries);
    }
}

/// 从系统 `fs::Metadata` 提取文件指纹结构。
pub(super) fn file_stamp_from_metadata(meta: &fs::Metadata) -> BucketFileStamp {
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };

    BucketFileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        dev,
        #[cfg(unix)]
        ino,
    }
}

/// 读取文件元数据指纹；文件不存在或元数据不可读时返回 `None`。
pub(super) fn read_file_stamp(path: &Path) -> Option<BucketFileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(file_stamp_from_metadata(&meta))
}

/// 通过读前路径指纹、打开后句柄指纹与读后路径指纹三点核对读取单文件一致性快照，防止旧内容绑定到新指纹。
pub(super) fn read_consistent_file_snapshot(path: &Path) -> ConsistentFileSnapshot {
    let mut last_bytes: Option<Vec<u8>> = None;

    for _ in 0..MAX_CONSISTENT_READ_ATTEMPTS {
        let before_stamp = match fs::metadata(path) {
            Ok(meta) => {
                if meta.is_dir() {
                    return ConsistentFileSnapshot::IoError("io_IsADirectory".to_owned());
                }

                Some(file_stamp_from_metadata(&meta))
            }

            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                None
            }

            Err(err) => return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err)),
        };

        if before_stamp.is_none() {
            // 复核路径仍处于缺失态，防止读前瞬间被其他实例原子重建。
            match fs::metadata(path) {
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    return ConsistentFileSnapshot::Missing;
                }

                Ok(_) => continue,

                Err(err) => return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err)),
            }
        }

        let mut file = match fs::File::open(path) {
            Ok(file) => file,

            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                // 读前存在但打开前已被删除，重试核对最新磁盘状态。
                continue;
            }

            Err(err) => return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err)),
        };

        let fd_meta = match file.metadata() {
            Ok(meta) => meta,
            Err(err) => return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err)),
        };

        if fd_meta.is_dir() {
            return ConsistentFileSnapshot::IoError("io_IsADirectory".to_owned());
        }

        let is_regular_file = fd_meta.is_file();
        let fd_stamp = file_stamp_from_metadata(&fd_meta);
        let mut bytes = Vec::new();

        if let Err(err) = file.read_to_end(&mut bytes) {
            return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err));
        }

        drop(file);

        let after_stamp = read_file_stamp(path);
        let size_matches = !is_regular_file || (bytes.len() as u64 == fd_stamp.len);

        if is_regular_file
            && size_matches
            && before_stamp == Some(fd_stamp)
            && after_stamp == Some(fd_stamp)
        {
            return ConsistentFileSnapshot::Verified {
                stamp: fd_stamp,
                bytes,
            };
        }

        // 读取期间文件被原子替换、删除、重建或非常规文件：保留末次字节并立即重试读取最新路径。
        last_bytes = Some(bytes);
    }

    match last_bytes {
        Some(bytes) => ConsistentFileSnapshot::Unstable { bytes },
        None => ConsistentFileSnapshot::IoError("unstable_missing_race".to_owned()),
    }
}

/// 读取并解码磁盘上的单个分桶文件，同时返回经三点一致性核对的缓存指纹（竞态耗尽时指纹置为 `Invalidated`）。
pub(super) fn load_bucket_from_disk_with_stamp(path: &Path) -> (BucketDiskLoad, CachedBucketStamp) {
    match read_consistent_file_snapshot(path) {
        ConsistentFileSnapshot::Missing => (BucketDiskLoad::Missing, CachedBucketStamp::Missing),

        ConsistentFileSnapshot::Verified { stamp, bytes } => match decode_bucket_memory(&bytes) {
            Ok(entries) => (
                BucketDiskLoad::Loaded(entries),
                CachedBucketStamp::Present(stamp),
            ),

            Err(err) => (
                BucketDiskLoad::Unreadable(err.safe_reason()),
                CachedBucketStamp::Present(stamp),
            ),
        },

        ConsistentFileSnapshot::Unstable { bytes } => match decode_bucket_memory(&bytes) {
            Ok(entries) => (
                BucketDiskLoad::Loaded(entries),
                CachedBucketStamp::Invalidated,
            ),

            Err(err) => (
                BucketDiskLoad::Unreadable(err.safe_reason()),
                CachedBucketStamp::Invalidated,
            ),
        },

        ConsistentFileSnapshot::IoError(reason) => (
            BucketDiskLoad::Unreadable(reason),
            CachedBucketStamp::Invalidated,
        ),
    }
}

/// 启动或全量刷新时按预计算路径加载全部分桶文件及其一致性指纹。
pub(super) fn load_all_buckets_by_paths(bucket_paths: &[PathBuf; 7]) -> LoadedBuckets {
    let mut loaded = HashMap::new();
    let mut unreadable = HashSet::new();
    let mut stamps = [CachedBucketStamp::Missing; 7];

    for bucket in StorageBucket::ALL {
        let idx = bucket.index();
        let path = &bucket_paths[idx];
        let (disk_load, stamp) = load_bucket_from_disk_with_stamp(path);
        stamps[idx] = stamp;

        match disk_load {
            BucketDiskLoad::Missing => {}

            BucketDiskLoad::Loaded(entries) => {
                if !entries.is_empty() {
                    loaded.insert(bucket, entries);
                }
            }

            BucketDiskLoad::Unreadable(reason) => {
                unreadable.insert(bucket);
                emit_read_failure(&reason, path);
            }
        }
    }

    LoadedBuckets {
        loaded,
        unreadable,
        stamps,
    }
}

/// 读取并分类校验 `migration.json` 状态，同时返回经三点一致性核对的缓存指纹。
pub(super) fn load_migration_marker_with_stamp(
    path: &Path,
) -> (MigrationMarkerLoad, CachedBucketStamp) {
    match read_consistent_file_snapshot(path) {
        ConsistentFileSnapshot::Missing => {
            (MigrationMarkerLoad::Missing, CachedBucketStamp::Missing)
        }

        ConsistentFileSnapshot::Verified { stamp, bytes } => {
            match decode_migration_marker(&bytes) {
                Ok(completed) => (
                    MigrationMarkerLoad::Completed(completed),
                    CachedBucketStamp::Present(stamp),
                ),

                Err(err) => (
                    MigrationMarkerLoad::Unreadable(err.safe_reason()),
                    CachedBucketStamp::Present(stamp),
                ),
            }
        }

        ConsistentFileSnapshot::Unstable { bytes } => match decode_migration_marker(&bytes) {
            Ok(completed) => (
                MigrationMarkerLoad::Completed(completed),
                CachedBucketStamp::Invalidated,
            ),

            Err(err) => (
                MigrationMarkerLoad::Unreadable(err.safe_reason()),
                CachedBucketStamp::Invalidated,
            ),
        },

        ConsistentFileSnapshot::IoError(reason) => (
            MigrationMarkerLoad::Unreadable(reason),
            CachedBucketStamp::Invalidated,
        ),
    }
}

/// 读取并分类校验 `migration.json` 状态。
pub(super) fn load_migration_marker_from_disk(path: &Path) -> MigrationMarkerLoad {
    load_migration_marker_with_stamp(path).0
}

/// 读取 `.migration-pending.json` 时的三态磁盘结果，严禁将文件损坏或不可读静默等同于无删除屏蔽。
#[derive(Debug, Clone, PartialEq)]
pub(super) enum MigrationPendingDiskLoad {
    /// 文件不存在，当前无已落盘的旧源删除屏蔽。
    Missing,

    /// 成功读取并解码出合法的屏蔽状态。
    Loaded(MigrationPendingState),

    /// 文件读取失败、无权限或内容损坏，无法确认哪些旧源键已被删除。
    Unreadable(String),
}

/// 以显式三态读取迁移前持久化的待处理删除屏蔽状态文件；损坏或不可读时上报诊断并返回 `Unreadable`。
pub(super) fn load_migration_pending_state_from_disk(path: &Path) -> MigrationPendingDiskLoad {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,

        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return MigrationPendingDiskLoad::Missing;
        }

        Err(err) => {
            let reason = sanitize_io_reason(&err);
            emit_read_failure(&reason, path);
            return MigrationPendingDiskLoad::Unreadable(reason);
        }
    };

    match decode_migration_pending(&bytes) {
        Ok(state) => MigrationPendingDiskLoad::Loaded(state),

        Err(err) => {
            let reason = err.safe_reason();
            emit_read_failure(&reason, path);
            MigrationPendingDiskLoad::Unreadable(reason)
        }
    }
}

/// 将分桶表就地校验有限浮点数、零拷贝序列化并验证嵌套深度后原子写入磁盘，失败时返回安全短原因标识。
pub(super) fn write_bucket_entries(
    path: &Path,
    entries: &BTreeMap<String, MemoryValue>,
) -> Result<(), String> {
    validate_memory_bucket_values(entries).map_err(|err| err.safe_reason())?;

    let bytes = encode_bucket_map(entries).map_err(|err| sanitize_io_reason(&err))?;

    // 替换原文件前验证新写出的 JSON 深度不超默认上限，阻断单向可写不可读导致的数据丢失。
    if !json_nesting_depth_within(&bytes, MAX_WRITTEN_BUCKET_JSON_DEPTH) {
        return Err("bucket_nesting_depth_exceeded".to_owned());
    }

    atomic_write_storage_file(path, &bytes).map_err(|err| sanitize_io_reason(&err))
}

/// 上报单文件读取损坏或解码失败的结构化诊断日志。
pub(super) fn emit_read_failure(reason: &str, path: &Path) {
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
pub(super) fn emit_protected_write_skipped(reason: &str, path: &Path) {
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
pub(super) fn emit_write_failure(reason: &str, path: &Path) {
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
pub(super) fn emit_migration_failure(reason: &str, path: &Path) {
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
