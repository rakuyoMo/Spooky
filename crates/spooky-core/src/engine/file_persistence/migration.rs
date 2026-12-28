//! 存量偏好一次性迁移、`v1 -> v2` 补偿迁移、他例完成态接纳与 `.migration-pending.json` 屏蔽管理。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;

use crate::engine::hosting_accounts::{HostingAccountsEngine, decode_active_account_ids};
use crate::engine::ports::{DecodedLoad, RawDataEntry};

use super::clear::{
    bucket_has_local_pending, clear_resolved_pending_bucket_clear, has_active_pending_clear,
    remove_file_with_status,
};
use super::migrator::{
    WORKING_COPY_DOUBLE_CLICK_ACTION_KEY, extract_legacy_snapshot, extract_v2_double_click_action,
    is_valid_double_click_action,
};
use super::pending_replay::{
    commit_bucket_replay_success, commit_structured_replay_plan,
    mark_structured_conflicts_on_write_failure, record_pending_disk_base_if_absent,
    replay_pending_collection_ops_for_bucket, replay_pending_writes_for_bucket,
};
use super::snapshot::{
    MigrationPendingDiskLoad, apply_disk_bucket_with_local_overlay, emit_migration_failure,
    emit_read_failure, emit_write_failure, key_has_unconflicted_local_pending,
    load_all_buckets_by_paths, load_bucket_from_disk_with_stamp, load_migration_marker_from_disk,
    load_migration_marker_with_stamp, load_migration_pending_state_from_disk, read_file_stamp,
    write_bucket_entries,
};
use super::structured_replay::{
    StructuredBucketReplayPlan, active_account_ids_in_entries,
    plan_structured_ops_replay_for_bucket,
};
use super::wire::{
    MIGRATION_VERSION, MemoryValue, MigrationPendingState, PersistedValue, STORAGE_SCHEMA_VERSION,
    StorageBucket, atomic_write_storage_file, decode_bucket_persisted, decode_migration_marker,
    encode_migration_marker, encode_migration_pending, memory_map_to_persisted,
    persisted_values_semantically_equal, sanitize_io_reason, with_storage_dir_lock,
};
use super::{
    BucketDiskLoad, CachedBucketStamp, FilePersistence, FilePersistenceState, LoadedBuckets,
    MigrationDiskLoad, MigrationMarkerLoad, PendingClearBaseline, PendingMigrationOp,
    PendingWriteOp,
};

impl FilePersistence {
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
                guard.legacy_all_suppressed = false;
                return true;
            }

            // 存在未决的挂起重置或清空时，绝不得在用户决策前执行迁移或删除挂起分桶。
            if guard.has_any_pending_clear() || guard.legacy_all_suppressed {
                return false;
            }

            match load_migration_marker_from_disk(&marker_path) {
                MigrationMarkerLoad::Completed(version) if version >= MIGRATION_VERSION => {
                    // 其他实例已完成迁移：不提前返回，进入目录锁重新加载全部分桶后再解绑旧源。
                    (None, version)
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

                    (Some(port), version)
                }

                MigrationMarkerLoad::Missing => {
                    let Some(port) = guard.legacy_fallback.clone() else {
                        return true;
                    };

                    (Some(port), 0)
                }
            }
        };

        // 在不持有主状态锁与目录文件锁的情况下只读提取旧存储快照，避免跨 FFI 回调引发锁顺序反转。
        let prepared_full = if disk_version == 0 {
            let Some(port) = legacy.as_ref() else {
                return true;
            };

            match extract_legacy_snapshot(port.as_ref()) {
                Ok(snapshot) => Some(snapshot),

                Err(reason) => {
                    emit_migration_failure(&reason, &self.bucket_path(StorageBucket::Bookmarks));
                    return false;
                }
            }
        } else {
            None
        };

        let prepared_v2_action = legacy
            .as_ref()
            .and_then(|port| extract_v2_double_click_action(port.as_ref()));

        let locked_result = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            // 持锁后再次复核待决策挂起清理，杜绝并发切换窗口内越权迁移。
            if guard.has_any_pending_clear() || guard.legacy_all_suppressed {
                return false;
            }

            let current_version = match load_migration_marker_from_disk(&marker_path) {
                MigrationMarkerLoad::Completed(version) if version >= MIGRATION_VERSION => {
                    self.adopt_completed_migration_locked(&mut guard, version);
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
                // 极少见的并发切换：锁外观察已迁移而锁内标记消失，安全返回 false 留待下次重试。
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

    /// 在持有目录锁与状态锁时接纳其他实例已完成的迁移：先重新加载磁盘分桶与异常状态，再解除旧源回退。
    pub(super) fn adopt_completed_migration_locked(
        &self,
        guard: &mut FilePersistenceState,
        version: u32,
    ) {
        // 挂起清理尚未经用户决策前，严禁接纳他例迁移并提前清除 `saved_migration_pending_for_clear` 或执行清理。
        if guard.has_any_pending_clear() {
            return;
        }

        self.reload_all_buckets_and_flush_pending_locked(guard);

        guard.completed_migration_version = version;
        guard.migration_marker_stamp =
            CachedBucketStamp::from_disk_stamp(read_file_stamp(self.migration_marker_path_ref()));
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
        let _ = remove_file_with_status(self.migration_pending_path_ref());
    }

    /// 在目录锁与状态锁内重新加载磁盘全部分桶与异常集合，并按结构化队列补偿提交非待清理分桶中尚未落盘的变更。
    pub(super) fn reload_all_buckets_and_flush_pending_locked(
        &self,
        guard: &mut FilePersistenceState,
    ) {
        let LoadedBuckets {
            loaded: mut reloaded,
            unreadable,
            mut stamps,
        } = load_all_buckets_by_paths(&self.bucket_paths);

        for bucket in StorageBucket::ALL {
            if guard.pending_bucket_clears.contains_key(&bucket) {
                if let Some(in_memory) = guard.buckets.remove(&bucket) {
                    reloaded.insert(bucket, in_memory);
                }

                continue;
            }

            if unreadable.contains(&bucket) {
                if let Some(in_memory) = guard.buckets.remove(&bucket) {
                    reloaded.insert(bucket, in_memory);
                }

                continue;
            }

            let has_pending_writes = guard
                .pending_writes
                .get(&bucket)
                .is_some_and(|pending| !pending.is_empty());
            let has_pending_collections = guard
                .pending_collection_ops
                .get(&bucket)
                .is_some_and(|pending| !pending.is_empty());
            let has_pending_structured = guard
                .pending_structured_ops
                .get(&bucket)
                .is_some_and(|pending| pending.values().any(|queue| !queue.is_empty()));

            if !has_pending_writes && !has_pending_collections && !has_pending_structured {
                continue;
            }

            let path = self.bucket_path_ref(bucket);
            let mut entries = reloaded.remove(&bucket).unwrap_or_default();

            let write_replay = replay_pending_writes_for_bucket(
                &mut entries,
                guard.pending_writes.get_mut(&bucket),
            );
            discard_conflicted_remove_pending_ops_locked(
                guard,
                &write_replay.conflicted_remove_keys,
            );
            let (applied_collections, _) = replay_pending_collection_ops_for_bucket(
                &mut entries,
                guard.pending_collection_ops.get_mut(&bucket),
            );
            let structured_plan = plan_structured_ops_replay_for_bucket(
                &mut entries,
                guard.pending_structured_ops.get(&bucket),
                None,
            );
            let applied = write_replay.applied || applied_collections || structured_plan.applied;

            if applied {
                if entries.is_empty() {
                    if let Err(err) = fs::remove_file(path)
                        && err.kind() != io::ErrorKind::NotFound
                    {
                        emit_write_failure(&sanitize_io_reason(&err), path);
                        mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                        stamps[bucket.index()] = CachedBucketStamp::Invalidated;
                        continue;
                    }

                    commit_bucket_replay_success(guard, bucket, false, structured_plan);
                    stamps[bucket.index()] = CachedBucketStamp::Missing;
                } else if let Err(reason) = write_bucket_entries(path, &entries) {
                    emit_write_failure(&reason, path);
                    mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                    stamps[bucket.index()] = CachedBucketStamp::Invalidated;
                    reloaded.insert(bucket, entries);
                } else {
                    commit_bucket_replay_success(guard, bucket, false, structured_plan);
                    stamps[bucket.index()] =
                        CachedBucketStamp::from_disk_stamp(read_file_stamp(path));
                    reloaded.insert(bucket, entries);
                }
            } else {
                commit_bucket_replay_success(guard, bucket, false, structured_plan);

                if !entries.is_empty() {
                    reloaded.insert(bucket, entries);
                }
            }
        }

        guard.buckets = reloaded;
        guard.bucket_stamps = stamps;
        guard.unreadable_buckets = unreadable;

        for bucket in StorageBucket::ALL {
            guard.bump_bucket_epoch(bucket);
        }
    }

    /// 在持有目录锁与状态锁的前提下执行 v1 到 v2 补偿迁移：仅在 `settings.json` 缺少有效双击动作且旧值有效时补写。
    pub(super) fn apply_v1_to_v2_migration_locked(
        &self,
        guard: &mut FilePersistenceState,
        legacy_action: Option<String>,
        marker_path: &Path,
    ) -> bool {
        if guard.has_any_pending_clear() {
            return false;
        }

        // 升级前先冲刷全部包含本地挂起变更的分桶，确保 `v1` 内存里的待写入值先合并落盘。
        for bucket in StorageBucket::ALL {
            if bucket_has_local_pending(guard, bucket) {
                let _ = self.flush_single_bucket_pending_locked(guard, bucket, false, None);
            }
        }

        if bucket_has_local_pending(guard, StorageBucket::Settings) {
            emit_migration_failure(
                "pending_settings_write",
                self.bucket_path_ref(StorageBucket::Settings),
            );
            return false;
        }

        // 若本实例在启动时尚未加载 v1 迁移分桶，先重载全部分桶，避免切到 v2 后其他分桶在内存中为空。
        if guard.completed_migration_version == 0 {
            self.reload_all_buckets_and_flush_pending_locked(guard);
        }

        let settings_path = self.bucket_path_ref(StorageBucket::Settings);

        let (settings_load, settings_stamp) =
            self.load_bucket_for_write_locked(StorageBucket::Settings);

        let mut settings_entries = match settings_load {
            BucketDiskLoad::Missing => BTreeMap::new(),

            BucketDiskLoad::Loaded(entries) => {
                guard.unreadable_buckets.remove(&StorageBucket::Settings);
                entries
            }

            BucketDiskLoad::Unreadable(reason) => {
                guard.unreadable_buckets.insert(StorageBucket::Settings);
                guard.set_bucket_stamp(StorageBucket::Settings, CachedBucketStamp::Invalidated);
                emit_migration_failure(&reason, settings_path);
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

            if let Err(reason) = write_bucket_entries(settings_path, &settings_entries) {
                guard.set_bucket_stamp(StorageBucket::Settings, CachedBucketStamp::Invalidated);
                emit_migration_failure(&reason, settings_path);
                return false;
            }

            if let Err(reason) = verify_bucket_readback(settings_path, &settings_entries) {
                guard.set_bucket_stamp(StorageBucket::Settings, CachedBucketStamp::Invalidated);
                emit_migration_failure(&reason, settings_path);
                return false;
            }

            guard
                .buckets
                .insert(StorageBucket::Settings, settings_entries);
            guard.set_bucket_stamp(
                StorageBucket::Settings,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(settings_path)),
            );
            clear_resolved_pending_bucket_clear(guard, StorageBucket::Settings);
            guard.bump_bucket_epoch(StorageBucket::Settings);
        } else {
            if settings_entries.is_empty() {
                guard.buckets.remove(&StorageBucket::Settings);
            } else {
                guard
                    .buckets
                    .insert(StorageBucket::Settings, settings_entries);
            }

            guard.set_bucket_stamp(StorageBucket::Settings, settings_stamp);
            guard.bump_bucket_epoch(StorageBucket::Settings);
        }

        if let Err(reason) = write_and_verify_migration_marker(marker_path) {
            emit_migration_failure(&reason, marker_path);
            return false;
        }

        guard.completed_migration_version = MIGRATION_VERSION;
        guard.migration_marker_stamp =
            CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));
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
        self.mark_migration_completed_fast(MIGRATION_VERSION);
        let _ = remove_file_with_status(self.migration_pending_path_ref());
        true
    }

    /// 在持有目录锁与状态锁的前提下执行完整初始迁移：核对异常分桶、合并磁盘与旧源并排除持久化删除键。
    pub(super) fn apply_initial_migration_locked(
        &self,
        guard: &mut FilePersistenceState,
        extracted: BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
        marker_path: &Path,
    ) -> bool {
        if guard.has_any_pending_clear() {
            return false;
        }

        let pending_path = self.migration_pending_path_ref();

        let disk_pending = match load_migration_pending_state_from_disk(pending_path) {
            MigrationPendingDiskLoad::Missing => {
                guard.migration_pending_unreadable = false;
                MigrationPendingState::default()
            }

            MigrationPendingDiskLoad::Loaded(state) => {
                guard.migration_pending_unreadable = false;
                state
            }

            MigrationPendingDiskLoad::Unreadable(reason) => {
                // `.migration-pending.json` 损坏或不可读时严禁按空屏蔽继续迁移，避免复活已删旧源数据。
                guard.migration_pending_unreadable = true;
                emit_migration_failure(&reason, pending_path);
                return false;
            }
        };
        let mut effective_suppressed = disk_pending.suppressed_legacy_keys;
        let mut effective_disk_bases = disk_pending.suppressed_disk_bases;
        let mut effective_settings_suppressed = disk_pending.legacy_settings_suppressed;
        let mut effective_suppressed_buckets = disk_pending.suppressed_legacy_buckets;
        effective_suppressed_buckets.extend(guard.suppressed_legacy_buckets.iter().copied());

        let Some(MigrationDiskLoad {
            mut merged_buckets,
            existed_on_disk,
        }) = self.load_disk_buckets_for_migration_locked(guard)
        else {
            return false;
        };

        let structured_plans = apply_pending_onto_migration_buckets(
            guard,
            &mut merged_buckets,
            &extracted,
            &mut effective_suppressed,
            &mut effective_disk_bases,
            &mut effective_settings_suppressed,
            &mut effective_suppressed_buckets,
        );

        merge_legacy_snapshot_into_buckets(
            &mut merged_buckets,
            extracted,
            &effective_suppressed,
            effective_settings_suppressed,
            &effective_suppressed_buckets,
        );

        if !self.persist_and_verify_migration_buckets(&merged_buckets, &existed_on_disk) {
            for (bucket, plan) in &structured_plans {
                mark_structured_conflicts_on_write_failure(guard, *bucket, plan);
            }

            return false;
        }

        // 仅在全部分桶落盘与回读校验全部通过后，原子写出并回读校验 `migration.json`。
        if let Err(reason) = write_and_verify_migration_marker(marker_path) {
            emit_migration_failure(&reason, marker_path);
            return false;
        }

        self.finalize_initial_migration_state(
            guard,
            merged_buckets,
            structured_plans,
            marker_path,
            pending_path,
        );
        true
    }

    /// 在迁移锁内加载全部既有磁盘分桶，严禁越权执行任何挂起清理。
    pub(super) fn load_disk_buckets_for_migration_locked(
        &self,
        guard: &mut FilePersistenceState,
    ) -> Option<MigrationDiskLoad> {
        let mut merged_buckets = HashMap::new();
        let mut existed_on_disk = HashSet::new();

        for bucket in StorageBucket::ALL {
            let path = self.bucket_path_ref(bucket);
            let (disk_load, _) = load_bucket_from_disk_with_stamp(path);

            match disk_load {
                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);
                }

                BucketDiskLoad::Loaded(entries) => {
                    guard.unreadable_buckets.remove(&bucket);
                    existed_on_disk.insert(bucket);

                    if !entries.is_empty() {
                        merged_buckets.insert(bucket, entries);
                    }
                }

                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    emit_migration_failure(&reason, path);
                    return None;
                }
            }
        }

        Some(MigrationDiskLoad {
            merged_buckets,
            existed_on_disk,
        })
    }

    /// 原子写出非空迁移分桶、清理空分桶文件并对所有非空分桶执行回读校验。
    pub(super) fn persist_and_verify_migration_buckets(
        &self,
        merged_buckets: &HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
        existed_on_disk: &HashSet<StorageBucket>,
    ) -> bool {
        let buckets_to_write: Vec<StorageBucket> = StorageBucket::ALL
            .into_iter()
            .filter(|bucket| {
                merged_buckets
                    .get(bucket)
                    .is_some_and(|entries| !entries.is_empty())
            })
            .collect();

        for bucket in StorageBucket::ALL {
            let path = self.bucket_path_ref(bucket);

            if let Some(entries) = merged_buckets.get(&bucket)
                && !entries.is_empty()
            {
                if let Err(reason) = write_bucket_entries(path, entries) {
                    emit_migration_failure(&reason, path);
                    return false;
                }
            } else if existed_on_disk.contains(&bucket)
                && let Err(err) = fs::remove_file(path)
                && err.kind() != io::ErrorKind::NotFound
            {
                emit_migration_failure(&sanitize_io_reason(&err), path);
                return false;
            }
        }

        for &bucket in &buckets_to_write {
            let path = self.bucket_path_ref(bucket);
            let entries = merged_buckets
                .get(&bucket)
                .expect("non-empty bucket must exist");

            if let Err(reason) = verify_bucket_readback(path, entries) {
                emit_migration_failure(&reason, path);
                return false;
            }
        }

        true
    }

    /// 初始迁移全部校验落盘后，刷新内存状态、清理已解决待补偿项（保留冲突记录）并删除 `.migration-pending.json`。
    pub(super) fn finalize_initial_migration_state(
        &self,
        guard: &mut FilePersistenceState,
        merged_buckets: HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
        structured_plans: HashMap<StorageBucket, StructuredBucketReplayPlan>,
        marker_path: &Path,
        pending_path: &Path,
    ) {
        guard.buckets = merged_buckets;

        for bucket in StorageBucket::ALL {
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(self.bucket_path_ref(bucket))),
            );
            guard.bump_bucket_epoch(bucket);
        }

        guard.pending_writes.clear();
        guard.pending_collection_ops.clear();
        guard.pending_disk_bases.clear();
        guard
            .pending_bucket_clears
            .retain(|_, clear| matches!(clear.baseline, PendingClearBaseline::Conflicted));

        for (bucket, plan) in structured_plans {
            commit_structured_replay_plan(guard, bucket, plan);
        }

        guard.completed_migration_version = MIGRATION_VERSION;
        guard.migration_marker_stamp =
            CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));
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
        self.mark_migration_completed_fast(MIGRATION_VERSION);
        let _ = remove_file_with_status(pending_path);
    }

    /// 若当前无待决策挂起清理且本地尚未达到最新迁移版本，检查 `migration.json` 是否已由其他实例完成迁移；
    /// 若已完成则接纳迁移态并返回 `true`。
    pub(super) fn adopt_completed_migration_if_ready_locked(
        &self,
        guard: &mut FilePersistenceState,
    ) -> bool {
        if !guard.has_any_pending_clear() && guard.completed_migration_version < MIGRATION_VERSION {
            let marker_path = self.migration_marker_path_ref();
            let (marker_load, _) = load_migration_marker_with_stamp(marker_path);

            if let MigrationMarkerLoad::Completed(version) = marker_load
                && version >= MIGRATION_VERSION
            {
                self.adopt_completed_migration_locked(guard, version);
                return true;
            }
        }

        false
    }

    /// 在进入目录锁的常规写路径前，若不存在未决挂起清理则同步他例迁移完成态，并冲刷不受待决策清理影响的迁移屏蔽操作；
    /// 严禁在此路径执行任何分桶删除、归档删除、迁移标记写出或全量清空收尾。
    pub(super) fn flush_pending_clears_and_migration_ops_locked(
        &self,
        guard: &mut FilePersistenceState,
        _skip_bucket: Option<StorageBucket>,
    ) {
        if self.adopt_completed_migration_if_ready_locked(guard) {
            return;
        }

        if guard.completed_migration_version == 0 && !guard.pending_migration_ops.is_empty() {
            self.flush_pending_migration_ops_locked(guard);
        }
    }

    /// 冲刷不受待决策清理影响的挂起 `.migration-pending.json` 增量操作（绝不越权提交 `SuppressLegacySettings`）。
    pub(super) fn flush_pending_migration_ops_locked(&self, guard: &mut FilePersistenceState) {
        let _ = self.mutate_migration_pending_locked(guard, None, None, false);
    }

    /// 剔除因磁盘基线偏离而冲突作废的 `Remove` 对应的孤儿 `SuppressKey`，
    /// 并立即对照本次实际读取到的磁盘分桶快照校准内存与磁盘 `.migration-pending.json` 屏蔽状态。
    pub(super) fn discard_and_reconcile_conflicted_removes_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        conflicted_remove_keys: &[String],
        disk_entries: Option<&BTreeMap<String, MemoryValue>>,
    ) {
        if guard.completed_migration_version != 0 || conflicted_remove_keys.is_empty() {
            return;
        }

        discard_conflicted_remove_pending_ops_locked(guard, conflicted_remove_keys);

        let conflicted_set: BTreeSet<String> = conflicted_remove_keys.iter().cloned().collect();
        self.reconcile_conflicted_remove_suppressions_locked(
            guard,
            bucket,
            &conflicted_set,
            disk_entries,
        );
    }

    /// 在分桶重放成功落盘或无变更 / 冲突结算清空队列后，统一收口未迁移态的键级迁移屏蔽状态：
    /// 1. 将已确认离盘被删键（含由集合增量重放合并后首次删空的整键）登记屏蔽并将屏蔽基线刷新为 `None`；
    /// 2. 顺带将当前已就绪的 `.migration-pending.json` 增量操作冲刷落盘。
    pub(super) fn settle_bucket_migration_ops_after_replay_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        removed_keys: impl IntoIterator<Item = String>,
    ) {
        if guard.completed_migration_version != 0 {
            return;
        }

        let mut removed_set = BTreeSet::new();

        for removed_key in removed_keys {
            let still_present = guard
                .buckets
                .get(&bucket)
                .is_some_and(|entries| entries.contains_key(&removed_key));

            if !still_present {
                removed_set.insert(removed_key);
            }
        }

        if !removed_set.is_empty() {
            for op in &mut guard.pending_migration_ops {
                if let PendingMigrationOp::SuppressKey { key, disk_base } = op
                    && removed_set.contains(key)
                {
                    *disk_base = None;
                }
            }

            let mut cleared_any = false;
            let mut added_any = false;

            for removed_key in &removed_set {
                if guard.suppressed_legacy_keys.contains(removed_key) {
                    if guard.suppressed_disk_bases.get(removed_key) != Some(&None) {
                        guard
                            .suppressed_disk_bases
                            .insert(removed_key.clone(), None);
                        cleared_any = true;
                    }
                } else {
                    let has_effective_queued_suppress = guard
                        .pending_migration_ops
                        .iter()
                        .rev()
                        .find_map(|op| match op {
                            PendingMigrationOp::SuppressKey { key, .. } if key == removed_key => {
                                Some(true)
                            }
                            PendingMigrationOp::UnsuppressKey(key) if key == removed_key => {
                                Some(false)
                            }
                            _ => None,
                        })
                        .unwrap_or(false);

                    guard.suppressed_legacy_keys.insert(removed_key.clone());
                    guard
                        .suppressed_disk_bases
                        .insert(removed_key.clone(), None);

                    if !has_effective_queued_suppress {
                        guard
                            .pending_migration_ops
                            .push(PendingMigrationOp::SuppressKey {
                                key: removed_key.clone(),
                                disk_base: None,
                            });
                    }

                    added_any = true;
                }
            }

            if cleared_any || added_any {
                guard.bump_migration_epoch();
            }

            if cleared_any {
                self.rewrite_migration_pending_from_disk_sync_locked(guard);
            }
        }

        if !guard.pending_migration_ops.is_empty() {
            self.flush_pending_migration_ops_locked(guard);
        }
    }

    /// 当分桶重放因磁盘基线偏离而作废 `Remove` 时，对照 `.migration-pending.json` 与最新磁盘分桶快照，
    /// 清理已被对端新值推翻的过期屏蔽，同时完整保留对端合法删除产生的有效屏蔽。
    pub(super) fn reconcile_conflicted_remove_suppressions_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        conflicted_keys: &BTreeSet<String>,
        disk_entries: Option<&BTreeMap<String, MemoryValue>>,
    ) {
        let pending_path = self.migration_pending_path_ref();

        let mut disk_state = match load_migration_pending_state_from_disk(pending_path) {
            MigrationPendingDiskLoad::Missing => {
                guard.migration_pending_unreadable = false;
                MigrationPendingState::default()
            }

            MigrationPendingDiskLoad::Loaded(state) => {
                guard.migration_pending_unreadable = false;
                state
            }

            MigrationPendingDiskLoad::Unreadable(_) => {
                guard.migration_pending_unreadable = true;
                return;
            }
        };

        let mut restore_ops = Vec::new();
        let snapshot = disk_entries.or_else(|| guard.buckets.get(&bucket));

        for key in conflicted_keys {
            let current_val = snapshot
                .and_then(|entries| entries.get(key))
                .map(MemoryValue::to_persisted);

            if !disk_state.suppressed_legacy_keys.contains(key) {
                continue;
            }

            let disk_base = disk_state.suppressed_disk_bases.get(key).cloned().flatten();

            if current_val.is_some()
                && !persisted_values_semantically_equal(current_val.as_ref(), disk_base.as_ref())
            {
                // 当前磁盘存在与旧删除基线不匹配的对端新值，磁盘上的旧屏蔽已失效，立即移除。
                disk_state.suppressed_legacy_keys.remove(key);
                disk_state.suppressed_disk_bases.remove(key);
                restore_ops.push(PendingMigrationOp::UnsuppressKey(key.clone()));
            } else if current_val.is_none() && disk_base.is_some() {
                // 磁盘该键已由对端移除，保留屏蔽并将基线刷新为 `None`。
                disk_state.suppressed_disk_bases.insert(key.clone(), None);
                restore_ops.push(PendingMigrationOp::SuppressKey {
                    key: key.clone(),
                    disk_base: None,
                });
            }
        }

        if !restore_ops.is_empty() {
            let _ = self.write_migration_pending_state_locked(
                guard,
                pending_path,
                &mut disk_state,
                Some((restore_ops, None)),
            );
        } else {
            for key in conflicted_keys {
                if disk_state.suppressed_legacy_keys.contains(key) {
                    let disk_base = disk_state.suppressed_disk_bases.get(key).cloned().flatten();
                    guard.suppressed_legacy_keys.insert(key.clone());
                    guard.suppressed_disk_bases.insert(key.clone(), disk_base);
                } else {
                    guard.suppressed_legacy_keys.remove(key);
                    guard.suppressed_disk_bases.remove(key);
                }
            }

            guard.bump_migration_epoch();
        }

        if !guard.pending_migration_ops.is_empty() {
            let deferred = guard.pending_migration_ops.clone();
            apply_deferred_migration_ops_to_memory_locked(guard, &deferred);
        }
    }

    /// 将当前已验证的 `suppressed_disk_bases` 空值更新同步写回 `.migration-pending.json`，
    /// 写盘失败时保留待修正项以便后续重试，并把尚未落盘的 `pending_migration_ops` 重新叠加回内存视图。
    pub(super) fn rewrite_migration_pending_from_disk_sync_locked(
        &self,
        guard: &mut FilePersistenceState,
    ) {
        let pending_path = self.migration_pending_path_ref();

        let mut disk_state = match load_migration_pending_state_from_disk(pending_path) {
            MigrationPendingDiskLoad::Missing => {
                guard.migration_pending_unreadable = false;
                MigrationPendingState::default()
            }

            MigrationPendingDiskLoad::Loaded(state) => {
                guard.migration_pending_unreadable = false;
                state
            }

            MigrationPendingDiskLoad::Unreadable(_) => {
                guard.migration_pending_unreadable = true;
                return;
            }
        };

        let mut restore_ops = Vec::new();

        for (key, base) in &guard.suppressed_disk_bases {
            if disk_state.suppressed_legacy_keys.contains(key)
                && base.is_none()
                && disk_state.suppressed_disk_bases.get(key) != Some(&None)
            {
                disk_state.suppressed_disk_bases.insert(key.clone(), None);
                restore_ops.push(PendingMigrationOp::SuppressKey {
                    key: key.clone(),
                    disk_base: None,
                });
            }
        }

        if restore_ops.is_empty() {
            return;
        }

        let _ = self.write_migration_pending_state_locked(
            guard,
            pending_path,
            &mut disk_state,
            Some((restore_ops, None)),
        );

        if !guard.pending_migration_ops.is_empty() {
            let deferred = guard.pending_migration_ops.clone();
            apply_deferred_migration_ops_to_memory_locked(guard, &deferred);
        }
    }

    /// 仅将本次已在磁盘实际删除的分桶集合持久化写入 `.migration-pending.json`，
    /// 绝不顺带提交尚未完成的 `SuppressLegacySettings` 等挂起操作。
    pub(super) fn persist_suppressed_legacy_buckets_locked(
        &self,
        guard: &mut FilePersistenceState,
        removed_buckets: &BTreeSet<StorageBucket>,
    ) {
        if removed_buckets.is_empty() {
            return;
        }

        guard
            .suppressed_legacy_buckets
            .extend(removed_buckets.iter().copied());
        guard.bump_migration_epoch();

        let pending_path = self.migration_pending_path_ref();

        let mut disk_state = match load_migration_pending_state_from_disk(pending_path) {
            MigrationPendingDiskLoad::Missing => {
                guard.migration_pending_unreadable = false;
                MigrationPendingState::default()
            }

            MigrationPendingDiskLoad::Loaded(state) => {
                guard.migration_pending_unreadable = false;
                state
            }

            MigrationPendingDiskLoad::Unreadable(reason) => {
                guard.migration_pending_unreadable = true;

                for &bucket in removed_buckets {
                    let already_queued = guard.pending_migration_ops.iter().any(|op| {
                        matches!(
                            op,
                            PendingMigrationOp::SuppressLegacyBucket(existing) if *existing == bucket
                        )
                    });

                    if !already_queued {
                        guard
                            .pending_migration_ops
                            .push(PendingMigrationOp::SuppressLegacyBucket(bucket));
                    }
                }

                emit_write_failure(&reason, pending_path);
                return;
            }
        };

        disk_state
            .suppressed_legacy_buckets
            .extend(removed_buckets.iter().copied());
        disk_state.schema_version = STORAGE_SCHEMA_VERSION;

        let write_result = encode_migration_pending(&disk_state)
            .and_then(|bytes| atomic_write_storage_file(pending_path, &bytes))
            .map_err(|err| sanitize_io_reason(&err));

        if let Err(reason) = write_result {
            for &bucket in removed_buckets {
                let already_queued = guard.pending_migration_ops.iter().any(|op| {
                    matches!(
                        op,
                        PendingMigrationOp::SuppressLegacyBucket(existing) if *existing == bucket
                    )
                });

                if !already_queued {
                    guard
                        .pending_migration_ops
                        .push(PendingMigrationOp::SuppressLegacyBucket(bucket));
                }
            }

            emit_write_failure(&reason, pending_path);
        } else {
            guard.pending_migration_ops.retain(|op| {
                !matches!(
                    op,
                    PendingMigrationOp::SuppressLegacyBucket(bucket)
                        if removed_buckets.contains(bucket)
                )
            });
        }
    }

    /// 在目录锁与状态锁内重读磁盘 `.migration-pending.json`，校验并合并挂起增量与本次操作后原子写回；
    /// 仅当 `allow_clear_migration_ops = true` 时才允许落盘 `SuppressLegacySettings`，
    /// 并且对仍处于待决策挂起清理态分桶的键级屏蔽操作一律延后至清理决策完毕后再处理。
    pub(super) fn mutate_migration_pending_locked(
        &self,
        guard: &mut FilePersistenceState,
        new_op: Option<PendingMigrationOp>,
        preloaded_disk: Option<&HashMap<StorageBucket, BTreeMap<String, MemoryValue>>>,
        allow_clear_migration_ops: bool,
    ) -> bool {
        self.mutate_migration_pending_with_deferred_locked(
            guard,
            new_op,
            preloaded_disk,
            allow_clear_migration_ops,
            None,
        )
    }

    /// 在目录锁与状态锁内重读磁盘 `.migration-pending.json`，允许显式排除已确认磁盘未变、
    /// 待本次重试全部目标收敛后再统一结算的延迟清理分桶，不将其视为阻塞 `SuppressLegacySettings` 的未删盘分桶。
    pub(super) fn mutate_migration_pending_with_deferred_locked(
        &self,
        guard: &mut FilePersistenceState,
        new_op: Option<PendingMigrationOp>,
        preloaded_disk: Option<&HashMap<StorageBucket, BTreeMap<String, MemoryValue>>>,
        allow_clear_migration_ops: bool,
        deferred_unchanged_buckets: Option<&BTreeSet<StorageBucket>>,
    ) -> bool {
        let pending_path = self.migration_pending_path_ref();

        let mut disk_state = match load_migration_pending_state_from_disk(pending_path) {
            MigrationPendingDiskLoad::Missing => {
                guard.migration_pending_unreadable = false;
                MigrationPendingState::default()
            }

            MigrationPendingDiskLoad::Loaded(state) => {
                guard.migration_pending_unreadable = false;
                state
            }

            MigrationPendingDiskLoad::Unreadable(reason) => {
                // `.migration-pending.json` 损坏或不可读时绝不覆盖或删除原文件，保留待补偿增量。
                guard.migration_pending_unreadable = true;

                if let Some(op) = new_op {
                    apply_deferred_migration_ops_to_memory_locked(guard, std::slice::from_ref(&op));
                    guard.pending_migration_ops.push(op);
                    guard.bump_migration_epoch();
                }

                emit_write_failure(&reason, pending_path);
                return false;
            }
        };

        let has_pending_non_user_clear = guard.pending_bucket_clears.keys().any(|bucket| {
            !bucket.is_user_data()
                && !deferred_unchanged_buckets.is_some_and(|deferred| deferred.contains(bucket))
        });

        let pending_ops = std::mem::take(&mut guard.pending_migration_ops);
        let mut applied_ops = Vec::new();
        let mut deferred_ops = Vec::new();
        let mut disk_cache: HashMap<StorageBucket, Option<BTreeMap<String, MemoryValue>>> =
            HashMap::new();

        for op in pending_ops.into_iter().chain(new_op) {
            if (!allow_clear_migration_ops || has_pending_non_user_clear)
                && matches!(op, PendingMigrationOp::SuppressLegacySettings)
            {
                deferred_ops.push(op);
                continue;
            }

            // 目标分桶处于待决策挂起清理态，或该键仍存在任意未落盘的分桶待写项（含 `Remove`）时，
            // 保序延后该键的屏蔽增量，确保分桶文件先重放落盘再结算 `.migration-pending.json`。
            let defer_key_op = match &op {
                PendingMigrationOp::SuppressKey { key, .. }
                | PendingMigrationOp::UnsuppressKey(key) => {
                    let target_bucket = StorageBucket::for_key(key);

                    guard.pending_bucket_clears.contains_key(&target_bucket)
                        || key_has_any_pending_bucket_mutation(guard, target_bucket, key)
                }

                _ => false,
            };

            if defer_key_op {
                deferred_ops.push(op);
                continue;
            }

            match &op {
                PendingMigrationOp::SuppressKey { key, disk_base } => {
                    let target_bucket = StorageBucket::for_key(key);
                    let Some(actual) = self.read_key_from_disk_cache(
                        preloaded_disk,
                        &mut disk_cache,
                        target_bucket,
                        key,
                    ) else {
                        // 目标分桶处于瞬时不可读状态，保序延后待分桶恢复可读后再判定基线。
                        deferred_ops.push(op);
                        continue;
                    };

                    // 当前磁盘值与失败时记录的基准语义一致时才登记屏蔽；否则说明他例已写新值，废弃过期屏蔽。
                    if persisted_values_semantically_equal(actual.as_ref(), disk_base.as_ref()) {
                        disk_state.suppressed_legacy_keys.insert(key.clone());
                        disk_state.suppressed_disk_bases.insert(key.clone(), actual);
                    }
                }

                PendingMigrationOp::UnsuppressKey(key) => {
                    let target_bucket = StorageBucket::for_key(key);
                    let Some(actual) = self.read_key_from_disk_cache(
                        preloaded_disk,
                        &mut disk_cache,
                        target_bucket,
                        key,
                    ) else {
                        // 目标分桶处于瞬时不可读状态，保序延后待分桶恢复可读后再判定该键是否仍在磁盘。
                        deferred_ops.push(op);
                        continue;
                    };

                    // 仅当目标分桶磁盘可读且当前确实包含该键时才解除屏蔽；
                    // 若磁盘该键已不存在（已被对端删除或本实例挂起写冲突作废），直接废弃该过期操作。
                    if actual.is_some() {
                        disk_state.suppressed_legacy_keys.remove(key);
                        disk_state.suppressed_disk_bases.remove(key);
                    }
                }

                PendingMigrationOp::SuppressLegacySettings => {
                    disk_state.legacy_settings_suppressed = true;
                }

                PendingMigrationOp::SuppressLegacyBucket(bucket) => {
                    disk_state.suppressed_legacy_buckets.insert(*bucket);
                }
            }

            applied_ops.push(op);
        }

        // 若本次所有操作均因待决策挂起清理或未落盘写入而延后落盘，直接跳过写盘并同步恢复内存与延后队列。
        if applied_ops.is_empty() && !deferred_ops.is_empty() {
            apply_deferred_migration_ops_to_memory_locked(guard, &deferred_ops);
            guard.pending_migration_ops.extend(deferred_ops);
            guard.bump_migration_epoch();
            return true;
        }

        let wrote_ok = self.write_migration_pending_state_locked(
            guard,
            pending_path,
            &mut disk_state,
            if applied_ops.is_empty() {
                None
            } else {
                Some((applied_ops, None))
            },
        );

        if !deferred_ops.is_empty() {
            apply_deferred_migration_ops_to_memory_locked(guard, &deferred_ops);
            guard.pending_migration_ops.extend(deferred_ops);
        }

        wrote_ok
    }

    /// 按需经缓存读取目标分桶当前磁盘上的单键线格式值；分桶不可读时返回 `None`，可读但缺失键时返回 `Some(None)`。
    fn read_key_from_disk_cache(
        &self,
        preloaded_disk: Option<&HashMap<StorageBucket, BTreeMap<String, MemoryValue>>>,
        disk_cache: &mut HashMap<StorageBucket, Option<BTreeMap<String, MemoryValue>>>,
        target_bucket: StorageBucket,
        key: &str,
    ) -> Option<Option<PersistedValue>> {
        if let Some(snapshot) = preloaded_disk {
            return Some(
                snapshot
                    .get(&target_bucket)
                    .and_then(|map| map.get(key))
                    .map(MemoryValue::to_persisted),
            );
        }

        let cached = disk_cache.entry(target_bucket).or_insert_with(|| {
            match load_bucket_from_disk_with_stamp(self.bucket_path_ref(target_bucket)).0 {
                BucketDiskLoad::Missing => Some(BTreeMap::new()),
                BucketDiskLoad::Loaded(entries) => Some(entries),
                BucketDiskLoad::Unreadable(_) => None,
            }
        });

        cached
            .as_ref()
            .map(|map| map.get(key).map(MemoryValue::to_persisted))
    }

    /// 原子落盘或移除 `.migration-pending.json`，并在失败时保留待补偿增量队列。
    pub(super) fn write_migration_pending_state_locked(
        &self,
        guard: &mut FilePersistenceState,
        pending_path: &Path,
        disk_state: &mut MigrationPendingState,
        restore_on_error: Option<(Vec<PendingMigrationOp>, Option<PendingMigrationOp>)>,
    ) -> bool {
        let pending = MigrationPendingState::new(
            disk_state.suppressed_legacy_keys.clone(),
            disk_state.suppressed_disk_bases.clone(),
            disk_state.legacy_settings_suppressed,
            disk_state.suppressed_legacy_buckets.clone(),
        );

        let write_result = if pending.is_empty() {
            match fs::remove_file(pending_path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(sanitize_io_reason(&err)),
            }
        } else {
            encode_migration_pending(&pending)
                .and_then(|bytes| atomic_write_storage_file(pending_path, &bytes))
                .map_err(|err| sanitize_io_reason(&err))
        };

        match write_result {
            Ok(()) => {
                guard.suppressed_legacy_keys =
                    std::mem::take(&mut disk_state.suppressed_legacy_keys);
                guard.suppressed_disk_bases = std::mem::take(&mut disk_state.suppressed_disk_bases);
                guard.suppressed_legacy_buckets =
                    std::mem::take(&mut disk_state.suppressed_legacy_buckets);
                guard.legacy_settings_suppressed = disk_state.legacy_settings_suppressed;
                guard.bump_migration_epoch();
                true
            }

            Err(reason) => {
                if let Some((mut prev_ops, new_op)) = restore_on_error {
                    guard.pending_migration_ops.append(&mut prev_ops);

                    if let Some(op) = new_op {
                        guard.pending_migration_ops.push(op);
                    }
                }

                guard.suppressed_legacy_keys =
                    std::mem::take(&mut disk_state.suppressed_legacy_keys);
                guard.suppressed_disk_bases = std::mem::take(&mut disk_state.suppressed_disk_bases);
                guard.suppressed_legacy_buckets =
                    std::mem::take(&mut disk_state.suppressed_legacy_buckets);
                guard.legacy_settings_suppressed = disk_state.legacy_settings_suppressed;
                guard.bump_migration_epoch();
                emit_write_failure(&reason, pending_path);
                false
            }
        }
    }

    /// 在未完成初始迁移时，若内存或磁盘 `.migration-pending.json` 存在待处理屏蔽状态，同步解除当前写入键的屏蔽。
    pub(super) fn maybe_unsuppress_key_locked(&self, guard: &mut FilePersistenceState, key: &str) {
        if guard.completed_migration_version != 0 {
            return;
        }

        let was_suppressed = guard.suppressed_legacy_keys.remove(key);
        let had_base = guard.suppressed_disk_bases.remove(key).is_some();

        if was_suppressed || had_base {
            guard.bump_migration_epoch();
        }

        if was_suppressed
            || had_base
            || !guard.pending_migration_ops.is_empty()
            || self.migration_pending_path_ref().exists()
        {
            let _ = self.mutate_migration_pending_locked(
                guard,
                Some(PendingMigrationOp::UnsuppressKey(key.to_owned())),
                None,
                false,
            );
        }
    }

    /// 在读路径上检测 `migration.json` 是否被其他实例升至最新版本；若是，同步刷新迁移态与全部分桶。
    pub(super) fn refresh_migration_state_if_completed(&self) {
        self.refresh_migration_state_inner(true);
    }

    /// 供纯只读路径使用的迁移状态同步：绝不获取目录排他写锁、绝不创建目录。
    pub(super) fn refresh_migration_state_readonly(&self) {
        self.refresh_migration_state_inner(false);
    }

    /// 按需从 `migration.json` 同步已完成迁移态；`allow_dir_lock = false` 时仅执行只读文件扫描。
    pub(super) fn refresh_migration_state_inner(&self, allow_dir_lock: bool) {
        if self.migration_completed_fast.load(Ordering::Acquire) {
            return;
        }

        let (needs_check, known_marker_stamp) = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            // 存在未决挂起清理时，读路径绝不得接纳他例迁移或执行挂起清理删除。
            if guard.completed_migration_version >= MIGRATION_VERSION
                || guard.has_any_pending_clear()
            {
                return;
            }

            (true, guard.migration_marker_stamp)
        };

        if !needs_check {
            return;
        }

        let marker_path = self.migration_marker_path_ref();
        let current_disk_stamp = CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));

        if current_disk_stamp == known_marker_stamp {
            return;
        }

        let (marker_load, verified_marker_stamp) = load_migration_marker_with_stamp(marker_path);

        match marker_load {
            MigrationMarkerLoad::Completed(version) if version >= MIGRATION_VERSION => {
                let synced = if allow_dir_lock {
                    with_storage_dir_lock(&self.application_support_dir, || {
                        let mut guard = self.state.lock().expect("file persistence lock poisoned");

                        if guard.has_any_pending_clear() {
                            return;
                        }

                        if guard.completed_migration_version < MIGRATION_VERSION {
                            self.adopt_completed_migration_locked(&mut guard, version);
                        }
                    })
                } else {
                    Err(io::Error::other("readonly refresh skips directory lock"))
                };

                if synced.is_err() {
                    let LoadedBuckets {
                        loaded: mut reloaded,
                        unreadable,
                        stamps,
                    } = load_all_buckets_by_paths(&self.bucket_paths);
                    let mut guard = self.state.lock().expect("file persistence lock poisoned");

                    if guard.has_any_pending_clear() {
                        return;
                    }

                    if guard.completed_migration_version < MIGRATION_VERSION {
                        for bucket in StorageBucket::ALL {
                            if has_active_pending_clear(&guard, bucket) {
                                continue;
                            }

                            if unreadable.contains(&bucket) {
                                guard.unreadable_buckets.insert(bucket);
                            } else {
                                guard.unreadable_buckets.remove(&bucket);
                                let disk_entries = reloaded.remove(&bucket).unwrap_or_default();
                                apply_disk_bucket_with_local_overlay(
                                    &mut guard,
                                    bucket,
                                    disk_entries,
                                    None,
                                );
                            }

                            guard.set_bucket_stamp(bucket, stamps[bucket.index()]);
                            guard.bump_bucket_epoch(bucket);
                        }

                        guard.completed_migration_version = version;
                        guard.migration_marker_stamp = verified_marker_stamp;
                        guard.migration_marker_unreadable = false;
                        guard.migration_pending_unreadable = false;
                        guard.legacy_fallback = None;
                        guard.legacy_all_suppressed = false;
                        guard.suppressed_legacy_keys.clear();
                        guard.suppressed_disk_bases.clear();
                        guard.suppressed_legacy_buckets.clear();
                        guard.pending_migration_ops.clear();
                        guard.legacy_settings_suppressed = false;
                        guard.bump_migration_epoch();
                        self.mark_migration_completed_fast(version);
                    }
                }
            }

            MigrationMarkerLoad::Completed(version) => {
                let mut guard = self.state.lock().expect("file persistence lock poisoned");
                guard.migration_marker_stamp = verified_marker_stamp;
                guard.migration_marker_unreadable = false;

                if version > guard.completed_migration_version {
                    guard.completed_migration_version = version;
                    guard.bump_migration_epoch();
                }
            }

            MigrationMarkerLoad::Missing => {
                let mut guard = self.state.lock().expect("file persistence lock poisoned");
                guard.migration_marker_stamp = verified_marker_stamp;
                guard.migration_marker_unreadable = false;
            }

            MigrationMarkerLoad::Unreadable(reason) => {
                let mut guard = self.state.lock().expect("file persistence lock poisoned");
                guard.migration_marker_stamp = verified_marker_stamp;
                guard.migration_marker_unreadable = true;
                emit_read_failure(&reason, marker_path);
            }
        }
    }
}

/// 判断指定键在所属分桶中是否仍存在任意尚未落盘的待写项（含整键 `Set` / `MaxDate` / `Remove`、集合增量或结构化队列）。
fn key_has_any_pending_bucket_mutation(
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
            .is_some_and(|queue| !queue.is_empty())
}

/// 判断指定键在所属分桶中是否仍存在尚未落盘的非删除待写项（整键写、单调时间、集合增量或结构化队列）。
pub(super) fn key_has_pending_non_remove_write(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) -> bool {
    guard
        .pending_writes
        .get(&bucket)
        .and_then(|map| map.get(key))
        .is_some_and(|pending| {
            matches!(
                pending.op,
                PendingWriteOp::Set(_) | PendingWriteOp::MaxDate(_)
            )
        })
        || guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|map| map.contains_key(key))
        || guard
            .pending_structured_ops
            .get(&bucket)
            .and_then(|map| map.get(key))
            .is_some_and(|queue| !queue.is_empty())
}

/// 将延后落盘的 `.migration-pending.json` 增量操作同步回内存屏蔽视图，
/// 确保未落盘屏蔽与解除屏蔽在当前实例内存中与挂起队列保持一致。
fn apply_deferred_migration_ops_to_memory_locked(
    guard: &mut FilePersistenceState,
    deferred_ops: &[PendingMigrationOp],
) {
    for op in deferred_ops {
        match op {
            PendingMigrationOp::SuppressKey { key, disk_base } => {
                guard.suppressed_legacy_keys.insert(key.clone());
                guard
                    .suppressed_disk_bases
                    .insert(key.clone(), disk_base.clone());
            }

            PendingMigrationOp::UnsuppressKey(key) => {
                guard.suppressed_legacy_keys.remove(key);
                guard.suppressed_disk_bases.remove(key);
            }

            PendingMigrationOp::SuppressLegacySettings => {
                guard.legacy_settings_suppressed = true;
            }

            PendingMigrationOp::SuppressLegacyBucket(bucket) => {
                guard.suppressed_legacy_buckets.insert(*bucket);
            }
        }
    }
}

/// 判断给定分桶当前是否允许在缺失键时回退读取只读旧存储。
pub(super) fn is_legacy_fallback_allowed_for(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) -> bool {
    guard.completed_migration_version == 0
        && !guard.migration_marker_unreadable
        && !guard.migration_pending_unreadable
        && !guard.unreadable_buckets.contains(&bucket)
        && !guard.suppressed_legacy_keys.contains(key)
        && !guard.suppressed_legacy_buckets.contains(&bucket)
        && !guard.legacy_all_suppressed
        && !(guard.legacy_settings_suppressed && !bucket.is_user_data())
        && !guard.pending_bucket_clears.contains_key(&bucket)
        && !key_has_unconflicted_local_pending(guard, bucket, key)
}

/// 在全量初始迁移时把挂起删除屏蔽、整键写、集合增量与结构化队列重放到磁盘快照，并剔除仍匹配的被删键。
pub(super) fn apply_pending_onto_migration_buckets(
    guard: &mut FilePersistenceState,
    merged_buckets: &mut HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    extracted: &BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    effective_suppressed: &mut BTreeSet<String>,
    effective_disk_bases: &mut BTreeMap<String, Option<PersistedValue>>,
    effective_settings_suppressed: &mut bool,
    effective_suppressed_buckets: &mut BTreeSet<StorageBucket>,
) -> HashMap<StorageBucket, StructuredBucketReplayPlan> {
    // 保留重放前的真实磁盘快照用于校验 `SuppressKey` 基线，重放后再以合并结果校验 `UnsuppressKey`。
    let disk_before_replay = merged_buckets.clone();
    let mut structured_plans = HashMap::new();
    let mut all_removed_keys = Vec::new();
    let mut all_conflicted_remove_keys = Vec::new();

    for bucket in StorageBucket::ALL {
        let has_pending_writes = guard
            .pending_writes
            .get(&bucket)
            .is_some_and(|pending| !pending.is_empty());
        let has_pending_collections = guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|pending| !pending.is_empty());
        let has_pending_structured = guard
            .pending_structured_ops
            .get(&bucket)
            .is_some_and(|pending| pending.values().any(|queue| !queue.is_empty()));

        if has_pending_writes || has_pending_collections || has_pending_structured {
            let target_bucket = merged_buckets.entry(bucket).or_default();
            let write_replay = replay_pending_writes_for_bucket(
                target_bucket,
                guard.pending_writes.get_mut(&bucket),
            );
            let (_, removed_by_collections) = replay_pending_collection_ops_for_bucket(
                target_bucket,
                guard.pending_collection_ops.get_mut(&bucket),
            );

            let migration_active_accounts = (bucket == StorageBucket::HostingAccounts).then(|| {
                resolve_migration_active_accounts(
                    guard,
                    target_bucket,
                    extracted,
                    effective_suppressed,
                    effective_suppressed_buckets,
                )
            });

            let plan = plan_structured_ops_replay_for_bucket(
                target_bucket,
                guard.pending_structured_ops.get(&bucket),
                migration_active_accounts.as_ref(),
            );
            structured_plans.insert(bucket, plan);
            all_removed_keys.extend(write_replay.removed_keys);
            all_removed_keys.extend(removed_by_collections);
            all_conflicted_remove_keys.extend(write_replay.conflicted_remove_keys);
        }
    }

    discard_conflicted_remove_pending_ops_locked(guard, &all_conflicted_remove_keys);

    apply_pending_migration_ops_with_disk(
        effective_suppressed,
        effective_disk_bases,
        effective_settings_suppressed,
        effective_suppressed_buckets,
        &guard.pending_migration_ops,
        &disk_before_replay,
        merged_buckets,
    );

    for removed_key in all_removed_keys {
        let bucket = StorageBucket::for_key(&removed_key);
        let still_present = merged_buckets
            .get(&bucket)
            .is_some_and(|entries| entries.contains_key(&removed_key));

        if !still_present {
            effective_suppressed.insert(removed_key.clone());
            effective_disk_bases.insert(removed_key, None);
        }
    }

    for bucket in StorageBucket::ALL {
        if let Some(entries) = merged_buckets.get_mut(&bucket) {
            entries.retain(|key, value| {
                if !effective_suppressed.contains(key) {
                    return true;
                }

                // 仅当当前磁盘值与删除时的基准语义相等时才移除，防止误删并发实例写入的新值。
                if let Some(expected_base) = effective_disk_bases.get(key) {
                    let current_persisted = value.to_persisted();

                    !persisted_values_semantically_equal(
                        Some(&current_persisted),
                        expected_base.as_ref(),
                    )
                } else {
                    false
                }
            });

            if entries.is_empty() {
                merged_buckets.remove(&bucket);
            }
        }
    }

    structured_plans
}

/// 计算全量初始迁移合并期间 `StorageBucket::HostingAccounts` 的有效活跃托管账号 ID 列表：
/// 新分桶已存在 `hostingAccounts` 时以新分桶为准；缺键且未被删除屏蔽时回退采用待并入的旧源快照。
fn resolve_migration_active_accounts(
    guard: &FilePersistenceState,
    target_bucket: &BTreeMap<String, MemoryValue>,
    extracted: &BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    effective_suppressed: &BTreeSet<String>,
    effective_suppressed_buckets: &BTreeSet<StorageBucket>,
) -> DecodedLoad<Vec<String>> {
    let bucket = StorageBucket::HostingAccounts;
    let key = HostingAccountsEngine::KEY;

    // 1. 新分桶优先：磁盘或已重放的整键写入含 `hostingAccounts` 时直接按新分桶判定。
    if target_bucket.contains_key(key) {
        return active_account_ids_in_entries(target_bucket);
    }

    // 2. 检查磁盘 `.migration-pending.json` 与内存挂起屏蔽操作，防止复活已删除或已清空的旧源账号。
    if guard.legacy_all_suppressed
        || guard.suppressed_legacy_buckets.contains(&bucket)
        || effective_suppressed_buckets.contains(&bucket)
    {
        return DecodedLoad::Missing;
    }

    let mut suppressed =
        effective_suppressed.contains(key) || guard.suppressed_legacy_keys.contains(key);

    for op in &guard.pending_migration_ops {
        match op {
            PendingMigrationOp::SuppressKey { key: op_key, .. } if op_key == key => {
                suppressed = true;
            }

            PendingMigrationOp::UnsuppressKey(op_key) if op_key == key => {
                suppressed = false;
            }

            PendingMigrationOp::SuppressLegacyBucket(op_bucket) if *op_bucket == bucket => {
                suppressed = true;
            }

            _ => {}
        }
    }

    if suppressed {
        return DecodedLoad::Missing;
    }

    // 3. 未被屏蔽时，读取待合并的旧源快照中的 `hostingAccounts`。
    match extracted.get(&bucket).and_then(|entries| entries.get(key)) {
        Some(MemoryValue::Data { raw_bytes, .. }) => {
            decode_active_account_ids(RawDataEntry::Bytes(raw_bytes.as_slice()))
        }

        Some(_) => DecodedLoad::Corrupted,

        None => DecodedLoad::Missing,
    }
}

/// 将旧存储快照并入初始迁移结果，保留磁盘与待补偿写入中的新值并跳过已屏蔽或已重置的设置键与已删分桶。
pub(super) fn merge_legacy_snapshot_into_buckets(
    merged_buckets: &mut HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    extracted: BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    effective_suppressed: &BTreeSet<String>,
    effective_settings_suppressed: bool,
    effective_suppressed_buckets: &BTreeSet<StorageBucket>,
) {
    for (bucket, entries) in extracted {
        if (effective_settings_suppressed && !bucket.is_user_data())
            || effective_suppressed_buckets.contains(&bucket)
        {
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
}

/// 从未迁移挂起队列中剔除因磁盘基线偏离而冲突作废的 `Remove` 对应的孤儿 `SuppressKey`。
pub(super) fn discard_conflicted_remove_pending_ops_locked(
    guard: &mut FilePersistenceState,
    conflicted_remove_keys: &[String],
) {
    if guard.completed_migration_version != 0 || conflicted_remove_keys.is_empty() {
        return;
    }

    let conflicted_set: BTreeSet<&str> =
        conflicted_remove_keys.iter().map(String::as_str).collect();
    let before_len = guard.pending_migration_ops.len();

    guard.pending_migration_ops.retain(|op| {
        !matches!(
            op,
            PendingMigrationOp::SuppressKey { key, .. } if conflicted_set.contains(key.as_str())
        )
    });

    if guard.pending_migration_ops.len() != before_len {
        guard.bump_migration_epoch();
    }
}

/// 登记未迁移完成时锁失败路径下的旧源取消屏蔽操作。
pub(super) fn record_pending_unsuppress_key(guard: &mut FilePersistenceState, key: &str) {
    if guard.completed_migration_version != 0 {
        return;
    }

    guard.suppressed_legacy_keys.remove(key);
    guard.suppressed_disk_bases.remove(key);
    guard
        .pending_migration_ops
        .push(PendingMigrationOp::UnsuppressKey(key.to_owned()));
    guard.bump_migration_epoch();
}

/// 登记未迁移完成时锁失败路径下的旧源屏蔽操作，优先读取未污染的 `pending_disk_bases` 原始磁盘基线；
/// 若目标分桶正处于待决策挂起清理态且未记录前置基线，回退采用清理发起时刻的磁盘快照基线。
pub(super) fn record_pending_suppress_key(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) {
    if guard.completed_migration_version != 0 {
        return;
    }

    let mut disk_base = if let Some(tracked) = guard
        .pending_disk_bases
        .get(&bucket)
        .and_then(|entries| entries.get(key))
    {
        tracked.as_ref().map(MemoryValue::to_persisted)
    } else {
        let mem_base = guard
            .buckets
            .get(&bucket)
            .and_then(|entries| entries.get(key))
            .cloned();

        record_pending_disk_base_if_absent(
            &mut guard.pending_disk_bases,
            bucket,
            key,
            mem_base.clone(),
        );
        mem_base.as_ref().map(MemoryValue::to_persisted)
    };

    if disk_base.is_none()
        && let Some(pending_clear) = guard.pending_bucket_clears.get(&bucket)
    {
        let resolved_mem = if let Some(pre_base) =
            pending_clear.pre_clear_pending.pending_disk_bases.get(key)
        {
            pre_base.clone()
        } else if let Some(pre_write) = pending_clear.pre_clear_pending.pending_writes.get(key) {
            pre_write.base.clone()
        } else {
            pending_clear
                .clear_time_disk_entries
                .as_ref()
                .and_then(|entries| entries.get(key))
                .cloned()
        };

        disk_base = resolved_mem.as_ref().map(MemoryValue::to_persisted);
    }

    guard.suppressed_legacy_keys.insert(key.to_owned());
    guard
        .suppressed_disk_bases
        .insert(key.to_owned(), disk_base.clone());
    guard
        .pending_migration_ops
        .push(PendingMigrationOp::SuppressKey {
            key: key.to_owned(),
            disk_base,
        });
    guard.bump_migration_epoch();
}

/// 在初始迁移阶段按重放前后的磁盘分桶快照核对挂起迁移屏蔽操作：
/// - `SuppressKey` 对照重放前磁盘基准校验，废弃已被他例新写入推翻的过期屏蔽；
/// - `UnsuppressKey` 仅当重放后的目标分桶中确实存在该键时才解除屏蔽，避免过期解除操作误抹对端删除屏蔽。
pub(super) fn apply_pending_migration_ops_with_disk(
    suppressed_keys: &mut BTreeSet<String>,
    suppressed_disk_bases: &mut BTreeMap<String, Option<PersistedValue>>,
    settings_suppressed: &mut bool,
    suppressed_buckets: &mut BTreeSet<StorageBucket>,
    ops: &[PendingMigrationOp],
    disk_buckets: &HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    post_replay_buckets: &HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
) {
    for op in ops {
        match op {
            PendingMigrationOp::SuppressKey { key, disk_base } => {
                let bucket = StorageBucket::for_key(key);
                let current_disk = disk_buckets
                    .get(&bucket)
                    .and_then(|map| map.get(key))
                    .map(MemoryValue::to_persisted);

                if persisted_values_semantically_equal(current_disk.as_ref(), disk_base.as_ref()) {
                    suppressed_keys.insert(key.clone());
                    suppressed_disk_bases.insert(key.clone(), current_disk);
                }
            }

            PendingMigrationOp::UnsuppressKey(key) => {
                let bucket = StorageBucket::for_key(key);

                if post_replay_buckets
                    .get(&bucket)
                    .is_some_and(|map| map.contains_key(key))
                {
                    suppressed_keys.remove(key);
                    suppressed_disk_bases.remove(key);
                }
            }

            PendingMigrationOp::SuppressLegacySettings => {
                *settings_suppressed = true;
            }

            PendingMigrationOp::SuppressLegacyBucket(bucket) => {
                suppressed_buckets.insert(*bucket);
            }
        }
    }
}

/// 从磁盘重新读取分桶文件并逐键核对与内存预期快照完全一致。
pub(super) fn verify_bucket_readback(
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
pub(super) fn write_and_verify_migration_marker(path: &Path) -> Result<(), String> {
    let bytes = encode_migration_marker().map_err(|err| sanitize_io_reason(&err))?;
    atomic_write_storage_file(path, &bytes).map_err(|err| sanitize_io_reason(&err))?;

    let read_back = fs::read(path).map_err(|err| sanitize_io_reason(&err))?;
    let completed = decode_migration_marker(&read_back).map_err(|err| err.safe_reason())?;

    if completed < MIGRATION_VERSION {
        return Err("migration_marker_mismatch".to_owned());
    }

    Ok(())
}
