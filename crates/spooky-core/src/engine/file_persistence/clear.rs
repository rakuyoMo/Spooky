//! 清理执行权限唯一门禁、设置重置、全量清空、凭据墓碑保留与三阶段挂起队列隔离恢复。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use crate::engine::credentials::{PullRequestAssociations, is_valid_associations_bytes};
use crate::engine::host_aliases::{
    HostAliasMigrationsClearOutcome, HostAliasRecordsEngine, clear_host_alias_migrations_on_disk,
};
use crate::engine::hosting_accounts::{
    HostingAccountsEngine, PendingCredentialRemoval, is_valid_persisted_accounts_bytes,
};

use super::bucket_writes::{
    bucket_has_pending_queues, clear_bucket_pending_after_authorized_clear,
};
use super::migration::{
    discard_conflicted_remove_pending_ops_locked, key_has_pending_non_remove_write,
    write_and_verify_migration_marker,
};
use super::pending_replay::{
    mark_structured_conflicts_on_write_failure, prune_pending_disk_bases,
    record_pending_double_entry, record_sub_entry, replay_pending_collection_ops_for_bucket,
    replay_pending_writes_for_bucket,
};
use super::snapshot::{
    LegacyAccountPreload, MigrationPendingDiskLoad, emit_read_failure, emit_write_failure,
    load_bucket_from_disk_with_stamp, load_migration_pending_state_from_disk,
    read_consistent_file_snapshot, read_file_stamp, write_bucket_entries,
};
use super::structured_replay::plan_structured_ops_replay_for_bucket;
use super::wire::{
    MIGRATION_VERSION, MemoryValue, MigrationPendingState, StorageBucket, decode_bucket_memory,
    sanitize_io_reason, with_storage_dir_lock,
};
use super::{
    BucketDiskLoad, CachedBucketStamp, CapturedBucketClearBaseline, ClearBucketOutcome,
    ClearExecutionOutcome, ClearRetryOutcome, ConsistentFileSnapshot, DeferredUnchangedSettlement,
    FilePersistence, FilePersistenceState, MAX_CONSISTENT_READ_ATTEMPTS, PendingArchiveClear,
    PendingBucketClear, PendingClearBaseline, PendingClearEvaluation, PendingCollectionOps,
    PendingMigrationOp, PendingWrite, PendingWriteOp, RemoveFileOutcome, SavedBucketPendingState,
    SavedMigrationPendingState,
};

impl FilePersistence {
    /// 按重置（`keeping_data = true`）或清空（`keeping_data = false`）范围重试挂起清理，
    /// 先预检范围内全部待清理分桶与归档时间线基准（发现任意冲突时绝不部分删除其他分桶），
    /// 并精确区分完全未执行、部分完成与并发基准偏离冲突。
    pub fn retry_pending_clears(&self, keeping_data: bool) -> ClearRetryOutcome {
        let legacy_accounts =
            self.preload_legacy_hosting_accounts_unlocked(StorageBucket::HostingAccounts);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");
            let mut any_conflicted = false;
            let mut matched_buckets = Vec::new();
            let mut settled_buckets = BTreeSet::new();

            // 阶段 1：先只读核对目标范围内全部待清理分桶与归档的磁盘时间线基准，发现任意冲突时不删除任何分桶。
            for bucket in StorageBucket::ALL {
                if keeping_data && bucket.is_user_data() {
                    continue;
                }

                if !guard.pending_bucket_clears.contains_key(&bucket) {
                    continue;
                }

                match self.evaluate_pending_bucket_clear_locked(&mut guard, bucket) {
                    PendingClearEvaluation::NoPendingClear => {}

                    PendingClearEvaluation::Conflicted => {
                        self.sync_bucket_after_clear_conflict_locked(&mut guard, bucket);
                        settled_buckets.insert(bucket);
                        any_conflicted = true;
                    }

                    PendingClearEvaluation::BaselineMatched => {
                        matched_buckets.push(bucket);
                    }
                }
            }

            if !keeping_data && self.is_pending_archive_clear_conflicted_locked(&mut guard) {
                any_conflicted = true;
            }

            if !keeping_data
                && self.is_pending_host_alias_migrations_clear_conflicted_locked(&mut guard)
            {
                any_conflicted = true;
            }

            let partially_completed_before = if keeping_data {
                guard.pending_reset_partially_completed
            } else {
                guard.pending_clear_all_partially_completed
                    || guard.pending_reset_partially_completed
            };

            if any_conflicted {
                if guard.completed_migration_version == 0 {
                    let buckets_to_suppress =
                        collect_pending_suppressed_legacy_buckets(&guard, None);

                    if !buckets_to_suppress.is_empty() {
                        self.persist_suppressed_legacy_buckets_locked(
                            &mut guard,
                            &buckets_to_suppress,
                        );
                    }
                }

                let outcome = if partially_completed_before {
                    ClearRetryOutcome::PartiallyCompletedConflicted
                } else {
                    ClearRetryOutcome::Conflicted
                };
                return (outcome, settled_buckets);
            }

            // 阶段 2：范围内全部基准严格匹配后再逐项执行经用户授权的清理。
            let mut any_transient_failure = false;
            let mut removed_buckets = BTreeSet::new();
            let mut deferred_unchanged_buckets = BTreeMap::new();

            for bucket in matched_buckets {
                let flush_res = self.flush_single_bucket_pending_locked(
                    &mut guard,
                    bucket,
                    true,
                    legacy_accounts.as_ref(),
                );

                if flush_res.modified_disk {
                    mark_clear_partially_completed_locked(&mut guard, keeping_data, bucket);
                    removed_buckets.insert(bucket);
                }

                if let Some(settlement) = flush_res.deferred_unchanged {
                    deferred_unchanged_buckets.insert(bucket, settlement);
                }

                if flush_res.settled {
                    settled_buckets.insert(bucket);
                }

                if !flush_res.ok {
                    if has_conflicted_pending_clear(&guard, bucket) {
                        any_conflicted = true;
                    } else {
                        any_transient_failure = true;
                    }
                }
            }

            let deferred_unchanged_set: BTreeSet<StorageBucket> =
                deferred_unchanged_buckets.keys().copied().collect();

            if keeping_data {
                if !any_conflicted
                    && !any_transient_failure
                    && guard.completed_migration_version == 0
                {
                    let has_pending_suppress_settings = guard
                        .pending_migration_ops
                        .iter()
                        .any(|op| matches!(op, PendingMigrationOp::SuppressLegacySettings));
                    let needs_suppress_settings = has_pending_suppress_settings
                        || !removed_buckets.is_empty()
                        || !deferred_unchanged_set.is_empty()
                        || guard.pending_reset_partially_completed;

                    if needs_suppress_settings {
                        let new_op = if has_pending_suppress_settings {
                            None
                        } else {
                            Some(PendingMigrationOp::SuppressLegacySettings)
                        };

                        let wrote_ok = self.mutate_migration_pending_with_deferred_locked(
                            &mut guard,
                            new_op,
                            None,
                            true,
                            Some(&deferred_unchanged_set),
                        );

                        if !wrote_ok
                            || guard
                                .pending_migration_ops
                                .iter()
                                .any(|op| matches!(op, PendingMigrationOp::SuppressLegacySettings))
                        {
                            any_transient_failure = true;
                        }
                    }
                }

                // 重置设置全部目标收敛成功后，再统一提交未改动磁盘分桶的内存视图并清除挂起队列，
                // 并将保留范围内（用户数据分桶）在等待期排队的挂起写入顺带重放落盘。
                if !any_conflicted && !any_transient_failure {
                    for (bucket, settlement) in deferred_unchanged_buckets {
                        apply_deferred_unchanged_settlement_locked(&mut guard, bucket, settlement);
                        clear_bucket_pending_after_authorized_clear(&mut guard, bucket);
                        settled_buckets.insert(bucket);
                    }

                    for bucket in StorageBucket::ALL {
                        if !bucket.is_user_data()
                            || guard.pending_bucket_clears.contains_key(&bucket)
                            || !bucket_has_pending_queues(&guard, bucket)
                        {
                            continue;
                        }

                        let flush_res = self.flush_single_bucket_pending_locked(
                            &mut guard,
                            bucket,
                            false,
                            legacy_accounts.as_ref(),
                        );

                        if flush_res.settled {
                            settled_buckets.insert(bucket);
                        }
                    }

                    if guard.completed_migration_version == 0
                        && !guard.pending_migration_ops.is_empty()
                    {
                        self.flush_pending_migration_ops_locked(&mut guard);
                    }
                }
            } else {
                let only_deferred_pending_clears = guard
                    .pending_bucket_clears
                    .keys()
                    .all(|bucket| deferred_unchanged_set.contains(bucket));

                if !any_conflicted && !any_transient_failure && only_deferred_pending_clears {
                    self.flush_pending_archive_clear_locked(&mut guard);

                    match guard.pending_archive_clear {
                        None => {}

                        Some(
                            PendingArchiveClear::Conflicted | PendingArchiveClear::Unverifiable,
                        ) => {
                            guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                            any_conflicted = true;
                        }

                        Some(PendingArchiveClear::MatchingFiles { .. }) => {
                            any_transient_failure = true;
                        }
                    }
                }

                if !any_conflicted
                    && !any_transient_failure
                    && only_deferred_pending_clears
                    && guard.pending_archive_clear.is_none()
                {
                    self.flush_pending_host_alias_migrations_clear_locked(&mut guard);

                    match guard.pending_host_alias_migrations_clear {
                        None => {}

                        Some(
                            PendingClearBaseline::Conflicted | PendingClearBaseline::Unverifiable,
                        ) => {
                            guard.pending_host_alias_migrations_clear =
                                Some(PendingClearBaseline::Conflicted);
                            any_conflicted = true;
                        }

                        Some(
                            PendingClearBaseline::ConfirmedAbsent
                            | PendingClearBaseline::MatchingBaseline { .. },
                        ) => {
                            any_transient_failure = true;
                        }
                    }
                }

                if !any_conflicted
                    && !any_transient_failure
                    && only_deferred_pending_clears
                    && guard.pending_archive_clear.is_none()
                    && guard.pending_host_alias_migrations_clear.is_none()
                {
                    self.flush_pending_migration_marker_locked(&mut guard, &deferred_unchanged_set);

                    if guard.pending_migration_marker_write {
                        any_transient_failure = true;
                    } else {
                        for (bucket, settlement) in deferred_unchanged_buckets {
                            apply_deferred_unchanged_settlement_locked(
                                &mut guard, bucket, settlement,
                            );
                            clear_bucket_pending_after_authorized_clear(&mut guard, bucket);
                            settled_buckets.insert(bucket);
                        }

                        self.finalize_completed_clear_all_locked(&mut guard);
                    }
                }
            }

            if (any_conflicted || any_transient_failure) && guard.completed_migration_version == 0 {
                let buckets_to_suppress =
                    collect_pending_suppressed_legacy_buckets(&guard, Some(&removed_buckets));

                if !buckets_to_suppress.is_empty() {
                    self.persist_suppressed_legacy_buckets_locked(&mut guard, &buckets_to_suppress);
                }
            }

            let partially_completed = if keeping_data {
                guard.pending_reset_partially_completed
            } else {
                guard.pending_clear_all_partially_completed
                    || guard.pending_reset_partially_completed
            };

            let outcome = if any_conflicted {
                if partially_completed {
                    ClearRetryOutcome::PartiallyCompletedConflicted
                } else {
                    ClearRetryOutcome::Conflicted
                }
            } else if any_transient_failure {
                if partially_completed {
                    ClearRetryOutcome::PartiallyCompletedFailure
                } else {
                    ClearRetryOutcome::TransientFailure
                }
            } else {
                if keeping_data {
                    guard.pending_reset_partially_completed = false;
                } else {
                    guard.pending_reset_partially_completed = false;
                    guard.pending_clear_all_partially_completed = false;
                }

                if !guard.has_any_pending_clear() {
                    guard.saved_migration_pending_for_clear = None;
                }

                ClearRetryOutcome::Succeeded
            };

            (outcome, settled_buckets)
        });

        match locked {
            Ok((outcome, settled_buckets)) => {
                self.notify_settlement_observers(&settled_buckets);
                outcome
            }

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), &self.application_support_dir);

                if self.has_partially_completed_pending_clear(keeping_data) {
                    ClearRetryOutcome::PartiallyCompletedFailure
                } else {
                    ClearRetryOutcome::TransientFailure
                }
            }
        }
    }

    /// 只读预检挂起的归档清理基准是否已偏离磁盘现况（出现并发新增归档或内容变更时标记为 `Conflicted` 并返回 `true`）。
    pub(super) fn is_pending_archive_clear_conflicted_locked(
        &self,
        guard: &mut FilePersistenceState,
    ) -> bool {
        let Some(pending) = guard.pending_archive_clear.clone() else {
            return false;
        };

        let expected_files = match pending {
            PendingArchiveClear::Conflicted => return true,

            PendingArchiveClear::Unverifiable => {
                guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                return true;
            }

            PendingArchiveClear::MatchingFiles { files } => files,
        };

        let current_snapshot = capture_archive_clear_baseline(&self.application_support_dir);

        let current_files = match current_snapshot {
            PendingArchiveClear::MatchingFiles { files } => files,

            PendingArchiveClear::Unverifiable | PendingArchiveClear::Conflicted => {
                guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                return true;
            }
        };

        for (path, (cur_stamp, cur_bytes)) in &current_files {
            match expected_files.get(path) {
                Some((exp_stamp, exp_bytes))
                    if exp_stamp == cur_stamp && exp_bytes == cur_bytes => {}

                _ => {
                    guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                    return true;
                }
            }
        }

        false
    }

    /// 只读预检挂起的主机别名迁移锚点清理基准是否已偏离磁盘现况（出现并发改写或不可核实时转 `Conflicted` 并返回 `true`）。
    pub(super) fn is_pending_host_alias_migrations_clear_conflicted_locked(
        &self,
        guard: &mut FilePersistenceState,
    ) -> bool {
        let Some(pending) = guard.pending_host_alias_migrations_clear.clone() else {
            return false;
        };

        let path = self
            .application_support_dir
            .join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);

        let conflicted = match pending {
            PendingClearBaseline::Conflicted => true,

            PendingClearBaseline::Unverifiable => true,

            PendingClearBaseline::ConfirmedAbsent => !matches!(
                read_consistent_file_snapshot(&path),
                ConsistentFileSnapshot::Missing
            ),

            PendingClearBaseline::MatchingBaseline { stamp, raw_bytes } => {
                match read_consistent_file_snapshot(&path) {
                    ConsistentFileSnapshot::Missing => false,

                    ConsistentFileSnapshot::Verified {
                        stamp: cur_stamp,
                        bytes: cur_bytes,
                    } if cur_stamp == stamp && cur_bytes == raw_bytes => false,

                    ConsistentFileSnapshot::Verified { .. }
                    | ConsistentFileSnapshot::Unstable { .. }
                    | ConsistentFileSnapshot::IoError(_) => true,
                }
            }
        };

        if conflicted {
            guard.pending_host_alias_migrations_clear = Some(PendingClearBaseline::Conflicted);
        }

        conflicted
    }

    /// 放弃因锁占用、文件阻塞或并发冲突而挂起的重置 / 清空操作，并从当前实际磁盘重新加载受影响分桶到内存，
    /// 按三阶段时间线隔离合并恢复清理前已排队的操作（严格保留原基准）与清理挂起期间的新写入（基于清理发起时刻磁盘快照修正基准），
    /// 对照当前真实磁盘状态精确检验冲突，尝试非强制落盘等待期产生的新写入，并同步通知存活的分桶结算观察者。
    pub fn cancel_pending_clears(&self) {
        let legacy_accounts =
            self.preload_legacy_hosting_accounts_unlocked(StorageBucket::HostingAccounts);

        let (
            affected_buckets,
            buckets_with_during_clear_writes,
            needs_pending_reload,
            preserved_suppressed_buckets,
        ) = {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            let cancelled_clears: Vec<(StorageBucket, PendingBucketClear)> =
                guard.pending_bucket_clears.drain().collect();
            let mut buckets = Vec::with_capacity(cancelled_clears.len());
            let mut during_clear_buckets = BTreeSet::new();

            for (bucket, cancelled) in cancelled_clears {
                buckets.push(bucket);

                // 取出清理挂起期间新产生的待写操作，仅使用清理发起时刻的磁盘快照修正其空白基线。
                let mut during_clear = take_bucket_pending_state(&mut guard, bucket);

                if !during_clear.is_empty() {
                    during_clear_buckets.insert(bucket);
                }

                let during_clear_keys: BTreeSet<String> = during_clear
                    .pending_writes
                    .keys()
                    .chain(during_clear.pending_collection_ops.keys())
                    .cloned()
                    .collect();

                if let Some(clear_disk) = cancelled.clear_time_disk_entries.as_ref() {
                    rebase_pending_state_against_snapshot(&mut during_clear, clear_disk);
                }

                // 将清理前已排队操作与清理挂起期间的新操作按时间顺序合并后写回待补偿队列。
                let mut combined = cancelled.pre_clear_pending;
                combined.merge_later(during_clear);

                // 同步用合并后的真实磁盘基线修正清理挂起期间产生的空基线 `SuppressKey`，
                // 确保跨分桶写入或直接调用 `migrate()` 时基线与真实磁盘严格对齐。
                if guard.completed_migration_version == 0
                    && !during_clear_keys.is_empty()
                    && let Some(clear_disk) = cancelled.clear_time_disk_entries.as_ref()
                {
                    for op in &mut guard.pending_migration_ops {
                        if let PendingMigrationOp::SuppressKey { key, disk_base } = op
                            && disk_base.is_none()
                            && during_clear_keys.contains(key)
                        {
                            let resolved_base = combined
                                .pending_disk_bases
                                .get(key)
                                .cloned()
                                .or_else(|| {
                                    combined.pending_writes.get(key).map(|w| w.base.clone())
                                })
                                .unwrap_or_else(|| clear_disk.get(key).cloned());

                            if let Some(mem_val) = resolved_base {
                                *disk_base = Some(mem_val.to_persisted());
                            }
                        }
                    }
                }

                restore_bucket_pending_state(&mut guard, bucket, combined);
            }

            guard.pending_archive_clear = None;
            guard.pending_host_alias_migrations_clear = None;
            guard.pending_migration_marker_write = false;
            guard.pending_reset_partially_completed = false;
            guard.pending_clear_all_partially_completed = false;

            guard
                .pending_migration_ops
                .retain(|op| !matches!(op, PendingMigrationOp::SuppressLegacySettings));
            guard.legacy_all_suppressed = false;

            if let Some(saved_migration) = guard.saved_migration_pending_for_clear.take() {
                guard.legacy_settings_suppressed = saved_migration.legacy_settings_suppressed;
            }

            let needs_disk_check = guard.completed_migration_version == 0;
            let preserved_buckets = if needs_disk_check {
                guard.suppressed_legacy_buckets.clone()
            } else {
                guard.legacy_settings_suppressed = false;
                guard.legacy_all_suppressed = false;
                guard.suppressed_legacy_buckets.clear();
                BTreeSet::new()
            };

            guard.bump_migration_epoch();

            (
                buckets,
                during_clear_buckets,
                needs_disk_check,
                preserved_buckets,
            )
        };

        let mut settled_buckets = BTreeSet::new();

        // 逐个受影响分桶从磁盘一致性重读，再对照真实磁盘校验并叠加已恢复的待写操作，严禁篡改原基线覆盖并发新写入。
        for bucket in affected_buckets {
            let path = self.bucket_path_ref(bucket);

            for _ in 0..MAX_CONSISTENT_READ_ATTEMPTS {
                let observed_epoch = {
                    let guard = self.state.lock().expect("file persistence lock poisoned");
                    guard.bucket_epoch(bucket)
                };

                let (disk_load, stamp) = load_bucket_from_disk_with_stamp(path);
                let mut guard = self.state.lock().expect("file persistence lock poisoned");

                if guard.bucket_epoch(bucket) != observed_epoch {
                    continue;
                }

                guard.set_bucket_stamp(bucket, stamp);
                guard.bump_bucket_epoch(bucket);

                match disk_load {
                    BucketDiskLoad::Unreadable(reason) => {
                        guard.unreadable_buckets.insert(bucket);
                        emit_read_failure(&reason, path);
                    }

                    BucketDiskLoad::Missing | BucketDiskLoad::Loaded(_) => {
                        guard.unreadable_buckets.remove(&bucket);

                        let mut merged = match disk_load {
                            BucketDiskLoad::Loaded(entries) => entries,
                            _ => BTreeMap::new(),
                        };

                        validate_and_overlay_bucket_pending_on_cancel(
                            self,
                            &mut guard,
                            bucket,
                            &mut merged,
                            legacy_accounts.as_ref(),
                        );

                        if merged.is_empty() {
                            guard.buckets.remove(&bucket);
                        } else {
                            guard.buckets.insert(bucket, merged);
                        }

                        settled_buckets.insert(bucket);
                    }
                }

                break;
            }
        }

        // 受影响分桶全部重读与队列校验完毕后，再按 `migration_epoch` 乐观重试重读 `.migration-pending.json`
        // 校准内存屏蔽表；高频并发导致尝试耗尽时在持锁状态读取一次兜底，保证 100% 线性化。
        if needs_pending_reload {
            let pending_path = self.migration_pending_path_ref();
            let mut calibrated = false;

            for _ in 0..MAX_CONSISTENT_READ_ATTEMPTS {
                let observed_migration_epoch = {
                    let guard = self.state.lock().expect("file persistence lock poisoned");

                    if guard.completed_migration_version != 0 {
                        calibrated = true;
                        break;
                    }

                    guard.migration_epoch
                };

                let disk_load = load_migration_pending_state_from_disk(pending_path);
                let mut guard = self.state.lock().expect("file persistence lock poisoned");

                if guard.completed_migration_version != 0 {
                    calibrated = true;
                    break;
                }

                if guard.migration_epoch != observed_migration_epoch {
                    continue;
                }

                apply_migration_pending_load_on_cancel_locked(
                    &mut guard,
                    disk_load,
                    &preserved_suppressed_buckets,
                );
                calibrated = true;
                break;
            }

            if !calibrated {
                let mut guard = self.state.lock().expect("file persistence lock poisoned");

                if guard.completed_migration_version == 0 {
                    let disk_load = load_migration_pending_state_from_disk(pending_path);
                    apply_migration_pending_load_on_cancel_locked(
                        &mut guard,
                        disk_load,
                        &preserved_suppressed_buckets,
                    );
                }
            }
        }

        // 若清理待决策期间产生了新写入，或未迁移态仍有挂起的 `.migration-pending.json` 增量操作
        // （如已删分桶的分桶级屏蔽），尝试在目录锁内非强制落盘，锁仍阻塞时原样保留待后续冲刷。
        let has_pending_migration_ops = {
            let guard = self.state.lock().expect("file persistence lock poisoned");
            guard.completed_migration_version == 0 && !guard.pending_migration_ops.is_empty()
        };

        if !buckets_with_during_clear_writes.is_empty() || has_pending_migration_ops {
            let flushed = self.flush_specific_buckets_non_forced(&buckets_with_during_clear_writes);
            settled_buckets.extend(flushed);
        }

        self.notify_settlement_observers(&settled_buckets);
    }

    /// 非强制冲刷指定分桶集合中的无冲突待写队列；目录锁不可用时静默保留队列原样不变。
    pub(super) fn flush_specific_buckets_non_forced(
        &self,
        target_buckets: &BTreeSet<StorageBucket>,
    ) -> BTreeSet<StorageBucket> {
        let legacy_accounts = if target_buckets.contains(&StorageBucket::HostingAccounts) {
            self.preload_legacy_hosting_accounts_unlocked(StorageBucket::HostingAccounts)
        } else {
            None
        };

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");
            let mut settled = BTreeSet::new();

            for &bucket in target_buckets {
                if guard.pending_bucket_clears.contains_key(&bucket) {
                    continue;
                }

                let has_pending = guard
                    .pending_writes
                    .get(&bucket)
                    .is_some_and(|map| !map.is_empty())
                    || guard
                        .pending_collection_ops
                        .get(&bucket)
                        .is_some_and(|map| !map.is_empty())
                    || guard
                        .pending_structured_ops
                        .get(&bucket)
                        .is_some_and(|map| map.values().any(|queue| !queue.is_empty()));

                if has_pending {
                    let result = self.flush_single_bucket_pending_locked(
                        &mut guard,
                        bucket,
                        false,
                        legacy_accounts.as_ref(),
                    );

                    if result.settled {
                        settled.insert(bucket);
                    }
                }
            }

            if guard.completed_migration_version == 0 && !guard.pending_migration_ops.is_empty() {
                self.flush_pending_migration_ops_locked(&mut guard);
            }

            settled
        });

        locked.unwrap_or_default()
    }

    /// 清空全部非用户数据分桶（`settings.json` 与 `repository-state.json`），完整保留 5 个用户数据分桶与 `migration.json`，
    /// 并返回精确区分全部成功、完全未执行与部分完成的结构化结果。
    pub fn reset_settings_outcome(&self) -> ClearExecutionOutcome {
        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version < MIGRATION_VERSION
                && guard.saved_migration_pending_for_clear.is_none()
            {
                guard.saved_migration_pending_for_clear = Some(SavedMigrationPendingState {
                    legacy_settings_suppressed: guard.legacy_settings_suppressed,
                });
            }

            let mut all_ok = true;
            let mut did_modify_disk = guard.pending_reset_partially_completed;
            let mut removed_buckets = BTreeSet::new();
            let mut deferred_not_found_clears = Vec::new();

            for bucket in StorageBucket::ALL {
                if bucket.is_user_data() {
                    continue;
                }

                let current_pending = take_bucket_pending_state(&mut guard, bucket);
                let previous_clear = guard.pending_bucket_clears.remove(&bucket);

                guard.buckets.remove(&bucket);
                guard.unreadable_buckets.remove(&bucket);
                guard.bump_bucket_epoch(bucket);

                let path = self.bucket_path_ref(bucket);

                match remove_file_with_outcome(path) {
                    RemoveFileOutcome::Removed => {
                        did_modify_disk = true;
                        removed_buckets.insert(bucket);
                        guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                    }

                    RemoveFileOutcome::NotFound => {
                        guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);

                        // 无论是否存在清理前待写，一律暂存确认缺失基准；后续步骤失败时写入挂起清理集合，
                        // 确保跨实例新写入与等待期本实例写入均受挂起隔离与基准冲突保护。
                        let pending_clear = build_pending_bucket_clear(
                            PendingClearBaseline::ConfirmedAbsent,
                            None,
                            previous_clear,
                            current_pending,
                        );
                        deferred_not_found_clears.push((bucket, pending_clear));
                    }

                    RemoveFileOutcome::Failed => {
                        let (baseline, clear_time_disk_entries) =
                            capture_bucket_clear_baseline(path);
                        let pending_clear = build_pending_bucket_clear(
                            baseline,
                            clear_time_disk_entries,
                            previous_clear,
                            current_pending,
                        );
                        guard.pending_bucket_clears.insert(bucket, pending_clear);
                        all_ok = false;
                    }
                }
            }

            guard.legacy_settings_suppressed = true;

            if guard.completed_migration_version == 0 {
                if all_ok {
                    if self.mutate_migration_pending_locked(
                        &mut guard,
                        Some(PendingMigrationOp::SuppressLegacySettings),
                        None,
                        true,
                    ) {
                        did_modify_disk = true;
                    } else {
                        all_ok = false;
                    }
                } else if !guard
                    .pending_migration_ops
                    .iter()
                    .any(|op| matches!(op, PendingMigrationOp::SuppressLegacySettings))
                {
                    // 目标分桶尚未全部删净时，绝不提前把 `legacy_settings_suppressed = true` 写入磁盘 `.migration-pending.json`；
                    // 仅在内存排队 `SuppressLegacySettings` 供后续重试提交或取消恢复。
                    guard
                        .pending_migration_ops
                        .push(PendingMigrationOp::SuppressLegacySettings);
                    guard.bump_migration_epoch();
                }
            }

            if all_ok {
                if !guard.has_any_pending_clear() {
                    guard.saved_migration_pending_for_clear = None;
                }

                guard.pending_reset_partially_completed = false;
                ClearExecutionOutcome::Succeeded
            } else {
                for (bucket, pending_clear) in deferred_not_found_clears {
                    guard.pending_bucket_clears.insert(bucket, pending_clear);
                }

                // 重置尚未彻底落盘：对已在磁盘实际删除及队列中待落盘的分桶持久化分桶级屏蔽，
                // 防止取消或重启后已删分桶从旧源复活。
                if guard.completed_migration_version == 0 {
                    let buckets_to_suppress =
                        collect_pending_suppressed_legacy_buckets(&guard, Some(&removed_buckets));

                    if !buckets_to_suppress.is_empty() {
                        self.persist_suppressed_legacy_buckets_locked(
                            &mut guard,
                            &buckets_to_suppress,
                        );
                    }
                }

                if did_modify_disk {
                    guard.pending_reset_partially_completed = true;
                    ClearExecutionOutcome::FailedPartiallyCompleted
                } else {
                    ClearExecutionOutcome::FailedNotStarted
                }
            }
        });

        match locked {
            Ok(outcome) => outcome,

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), &self.application_support_dir);

                // 在获取主状态锁前为全部目标非用户数据分桶捕获此刻的磁盘时间线基准与可读磁盘快照。
                let baselines: Vec<CapturedBucketClearBaseline> = StorageBucket::ALL
                    .into_iter()
                    .filter(|bucket| !bucket.is_user_data())
                    .map(|bucket| {
                        let (baseline, snapshot) =
                            capture_bucket_clear_baseline(self.bucket_path_ref(bucket));
                        (bucket, baseline, snapshot)
                    })
                    .collect();

                let mut guard = self.state.lock().expect("file persistence lock poisoned");

                if guard.completed_migration_version < MIGRATION_VERSION
                    && guard.saved_migration_pending_for_clear.is_none()
                {
                    guard.saved_migration_pending_for_clear = Some(SavedMigrationPendingState {
                        legacy_settings_suppressed: guard.legacy_settings_suppressed,
                    });
                }

                for (bucket, baseline, clear_time_disk_entries) in baselines {
                    let current_pending = take_bucket_pending_state(&mut guard, bucket);
                    let previous_clear = guard.pending_bucket_clears.remove(&bucket);
                    let pending_clear = build_pending_bucket_clear(
                        baseline,
                        clear_time_disk_entries,
                        previous_clear,
                        current_pending,
                    );

                    guard.buckets.remove(&bucket);
                    guard.unreadable_buckets.remove(&bucket);
                    guard.pending_bucket_clears.insert(bucket, pending_clear);
                    guard.bump_bucket_epoch(bucket);
                }

                guard.legacy_settings_suppressed = true;

                if guard.completed_migration_version == 0 {
                    guard
                        .pending_migration_ops
                        .push(PendingMigrationOp::SuppressLegacySettings);
                }

                guard.bump_migration_epoch();

                if guard.pending_reset_partially_completed {
                    ClearExecutionOutcome::FailedPartiallyCompleted
                } else {
                    ClearExecutionOutcome::FailedNotStarted
                }
            }
        }
    }

    /// 清空全部非用户数据分桶（`settings.json` 与 `repository-state.json`），完整保留 5 个用户数据分桶与 `migration.json`；全部清理成功返回 `true`。
    pub fn reset_settings(&self) -> bool {
        self.reset_settings_outcome() == ClearExecutionOutcome::Succeeded
    }

    /// 清空全部 7 个分桶、移除对应磁盘文件与 `Activity/` / `Baselines/` 下的 `.json` 归档，保留 `Themes/` 与 `migration.json`，
    /// 解绑旧源回退，并返回精确区分全部成功、完全未执行与部分完成的结构化结果。
    pub fn clear_all_outcome(&self) -> ClearExecutionOutcome {
        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version < MIGRATION_VERSION
                && guard.saved_migration_pending_for_clear.is_none()
            {
                guard.saved_migration_pending_for_clear = Some(SavedMigrationPendingState {
                    legacy_settings_suppressed: guard.legacy_settings_suppressed,
                });
            }

            let mut all_ok = true;
            let mut did_modify_disk = guard.pending_clear_all_partially_completed
                || guard.pending_reset_partially_completed;
            let mut did_modify_settings = guard.pending_reset_partially_completed;
            let mut removed_buckets = BTreeSet::new();
            let mut deferred_unchanged_clears = Vec::new();

            for bucket in StorageBucket::ALL {
                let current_pending = take_bucket_pending_state(&mut guard, bucket);
                let previous_clear = guard.pending_bucket_clears.remove(&bucket);

                guard.buckets.remove(&bucket);
                guard.unreadable_buckets.remove(&bucket);
                guard.bump_bucket_epoch(bucket);

                let path = self.bucket_path_ref(bucket);

                match self.clear_bucket_on_disk_for_clear_all_locked(&mut guard, bucket) {
                    ClearBucketOutcome::Removed | ClearBucketOutcome::PreservedModified => {
                        did_modify_disk = true;
                        removed_buckets.insert(bucket);

                        if !bucket.is_user_data() {
                            did_modify_settings = true;
                        }
                    }

                    ClearBucketOutcome::NotFound => {
                        // 无论是否存在清理前待写，一律暂存确认缺失基准与延迟内存结算项；
                        // 若整次清空成功则统一提交缺失指纹，若后续步骤失败则转入挂起清理集合以保护并发新写入。
                        let pending_clear = build_pending_bucket_clear(
                            PendingClearBaseline::ConfirmedAbsent,
                            None,
                            previous_clear,
                            current_pending,
                        );
                        deferred_unchanged_clears.push((
                            bucket,
                            pending_clear,
                            DeferredUnchangedSettlement::NotFound,
                        ));
                    }

                    ClearBucketOutcome::PreservedUnchanged { entries, stamp } => {
                        // 磁盘已仅含完全相同的凭据墓碑：一律暂存当前墓碑快照基准与延迟内存结算项，
                        // 整体成功时同步墓碑到内存，后续步骤失败时转入挂起清理集合受冲突与取消恢复保护。
                        let (baseline, snapshot) = capture_bucket_clear_baseline(path);
                        let pending_clear = build_pending_bucket_clear(
                            baseline,
                            snapshot,
                            previous_clear,
                            current_pending,
                        );
                        deferred_unchanged_clears.push((
                            bucket,
                            pending_clear,
                            DeferredUnchangedSettlement::Preserved { entries, stamp },
                        ));
                    }

                    ClearBucketOutcome::Failed => {
                        let (baseline, clear_time_disk_entries) =
                            capture_bucket_clear_baseline(path);
                        let pending_clear = build_pending_bucket_clear(
                            baseline,
                            clear_time_disk_entries,
                            previous_clear,
                            current_pending,
                        );
                        guard.pending_bucket_clears.insert(bucket, pending_clear);
                        all_ok = false;
                    }
                }
            }

            let (archive_ok, archive_modified) = self.clear_archives_on_disk_outcome();

            if archive_modified {
                did_modify_disk = true;
            }

            if archive_ok {
                guard.pending_archive_clear = None;
            } else {
                guard.pending_archive_clear = Some(capture_archive_clear_baseline(
                    &self.application_support_dir,
                ));
                all_ok = false;
            }

            let mut deferred_host_alias_clear: Option<PendingClearBaseline> = None;

            match clear_host_alias_migrations_on_disk(&self.application_support_dir) {
                HostAliasMigrationsClearOutcome::Removed
                | HostAliasMigrationsClearOutcome::PreservedModified => {
                    did_modify_disk = true;
                    guard.pending_host_alias_migrations_clear = None;
                }

                HostAliasMigrationsClearOutcome::NotFound => {
                    guard.pending_host_alias_migrations_clear = None;
                    deferred_host_alias_clear = Some(PendingClearBaseline::ConfirmedAbsent);
                }

                HostAliasMigrationsClearOutcome::PreservedUnchanged => {
                    guard.pending_host_alias_migrations_clear = None;
                    deferred_host_alias_clear = Some(capture_host_alias_migrations_clear_baseline(
                        &self.application_support_dir,
                    ));
                }

                HostAliasMigrationsClearOutcome::Failed => {
                    guard.pending_host_alias_migrations_clear = Some(
                        capture_host_alias_migrations_clear_baseline(&self.application_support_dir),
                    );
                    all_ok = false;
                }
            }

            // 全部清理完毕后若尚未落盘迁移标记，同步写出 `migration.json`；否则记录待补偿写出标志，阻断重启后旧源复活。
            let needs_marker_write = guard.completed_migration_version < MIGRATION_VERSION
                && !guard.migration_marker_unreadable;

            if needs_marker_write {
                if all_ok {
                    let marker_path = self.migration_marker_path_ref();

                    if let Err(reason) = write_and_verify_migration_marker(marker_path) {
                        emit_write_failure(&reason, marker_path);
                        guard.pending_migration_marker_write = true;
                        all_ok = false;
                    } else {
                        guard.completed_migration_version = MIGRATION_VERSION;
                        guard.migration_marker_stamp =
                            CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));
                        guard.pending_migration_marker_write = false;
                        self.mark_migration_completed_fast(MIGRATION_VERSION);
                    }
                } else {
                    guard.pending_migration_marker_write = true;
                }
            } else {
                guard.pending_migration_marker_write = false;
            }

            if all_ok {
                for (bucket, _, settlement) in deferred_unchanged_clears {
                    apply_deferred_unchanged_settlement_locked(&mut guard, bucket, settlement);
                }

                guard.legacy_fallback = None;
                guard.legacy_all_suppressed = false;
                guard.migration_pending_unreadable = false;
                guard.suppressed_legacy_keys.clear();
                guard.suppressed_disk_bases.clear();
                guard.suppressed_legacy_buckets.clear();
                guard.pending_migration_ops.clear();

                if !guard.has_any_pending_clear() {
                    guard.saved_migration_pending_for_clear = None;
                }

                guard.legacy_settings_suppressed = true;
                guard.pending_reset_partially_completed = false;
                guard.pending_clear_all_partially_completed = false;
                guard.bump_migration_epoch();
                let _ = remove_file_with_status(self.migration_pending_path_ref());
                ClearExecutionOutcome::Succeeded
            } else {
                for (bucket, pending_clear, _) in deferred_unchanged_clears {
                    guard.pending_bucket_clears.insert(bucket, pending_clear);
                }

                if guard.pending_host_alias_migrations_clear.is_none()
                    && let Some(deferred_baseline) = deferred_host_alias_clear
                {
                    guard.pending_host_alias_migrations_clear = Some(deferred_baseline);
                }

                // 清理尚未彻底落盘：保留 `.migration-pending.json` 原有屏蔽记录与 `legacy_fallback`，
                // 并把本次已在磁盘实际删除及队列中待落盘的分桶写入分桶级屏蔽，防止取消或重启后已删分桶从旧源复活。
                if guard.completed_migration_version == 0 {
                    let buckets_to_suppress =
                        collect_pending_suppressed_legacy_buckets(&guard, Some(&removed_buckets));

                    if !buckets_to_suppress.is_empty() {
                        self.persist_suppressed_legacy_buckets_locked(
                            &mut guard,
                            &buckets_to_suppress,
                        );
                    }
                }

                guard.legacy_all_suppressed = true;
                guard.legacy_settings_suppressed = true;
                guard.bump_migration_epoch();

                if did_modify_settings {
                    guard.pending_reset_partially_completed = true;
                }

                if did_modify_disk {
                    guard.pending_clear_all_partially_completed = true;
                    ClearExecutionOutcome::FailedPartiallyCompleted
                } else {
                    ClearExecutionOutcome::FailedNotStarted
                }
            }
        });

        match locked {
            Ok(outcome) => outcome,

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), &self.application_support_dir);

                // 在获取主状态锁前为全部 7 个分桶与归档目录捕获此刻的磁盘时间线基准与可读磁盘快照。
                let baselines: Vec<CapturedBucketClearBaseline> = StorageBucket::ALL
                    .into_iter()
                    .map(|bucket| {
                        let (baseline, snapshot) =
                            capture_bucket_clear_baseline(self.bucket_path_ref(bucket));
                        (bucket, baseline, snapshot)
                    })
                    .collect();
                let archive_baseline =
                    capture_archive_clear_baseline(&self.application_support_dir);
                let host_alias_baseline =
                    capture_host_alias_migrations_clear_baseline(&self.application_support_dir);

                let mut guard = self.state.lock().expect("file persistence lock poisoned");

                if guard.completed_migration_version < MIGRATION_VERSION
                    && guard.saved_migration_pending_for_clear.is_none()
                {
                    guard.saved_migration_pending_for_clear = Some(SavedMigrationPendingState {
                        legacy_settings_suppressed: guard.legacy_settings_suppressed,
                    });
                }

                for (bucket, baseline, clear_time_disk_entries) in baselines {
                    let current_pending = take_bucket_pending_state(&mut guard, bucket);
                    let previous_clear = guard.pending_bucket_clears.remove(&bucket);
                    let pending_clear = build_pending_bucket_clear(
                        baseline,
                        clear_time_disk_entries,
                        previous_clear,
                        current_pending,
                    );

                    guard.buckets.remove(&bucket);
                    guard.unreadable_buckets.remove(&bucket);
                    guard.pending_bucket_clears.insert(bucket, pending_clear);
                    guard.bump_bucket_epoch(bucket);
                }

                guard.pending_archive_clear = Some(archive_baseline);
                guard.pending_host_alias_migrations_clear = Some(host_alias_baseline);

                if guard.completed_migration_version < MIGRATION_VERSION
                    && !guard.migration_marker_unreadable
                {
                    guard.pending_migration_marker_write = true;
                }

                // 锁阻塞导致清空失败：保留 `legacy_fallback` 与既有屏蔽基线，通过 `legacy_all_suppressed` 临时阻断回退。
                guard.legacy_all_suppressed = true;
                guard.legacy_settings_suppressed = true;
                guard.bump_migration_epoch();

                if guard.pending_clear_all_partially_completed
                    || guard.pending_reset_partially_completed
                {
                    ClearExecutionOutcome::FailedPartiallyCompleted
                } else {
                    ClearExecutionOutcome::FailedNotStarted
                }
            }
        }
    }

    /// 清空全部 7 个分桶、移除对应磁盘文件与 `Activity/` / `Baselines/` 下的 `.json` 归档，保留 `Themes/` 与 `migration.json`，并解绑旧源回退；全部清理成功返回 `true`。
    pub fn clear_all(&self) -> bool {
        self.clear_all_outcome() == ClearExecutionOutcome::Succeeded
    }

    /// 核对并尝试清理挂起的 `.migration-pending.json` 与 `Activity/` / `Baselines/` 归档；若发现未知新增或变化则转 `Conflicted` 绝不误删。
    pub(super) fn flush_pending_archive_clear_locked(&self, guard: &mut FilePersistenceState) {
        let Some(pending) = guard.pending_archive_clear.clone() else {
            return;
        };

        let expected_files = match pending {
            PendingArchiveClear::Conflicted => return,

            PendingArchiveClear::Unverifiable => {
                guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                return;
            }

            PendingArchiveClear::MatchingFiles { files } => files,
        };

        let current_snapshot = capture_archive_clear_baseline(&self.application_support_dir);

        let current_files = match current_snapshot {
            PendingArchiveClear::MatchingFiles { files } => files,

            PendingArchiveClear::Unverifiable | PendingArchiveClear::Conflicted => {
                guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                return;
            }
        };

        // 只要磁盘出现任何基准中不存在的新归档文件，或既有归档的指纹 / 字节偏离基准，立即转冲突并拒绝删除。
        for (path, (cur_stamp, cur_bytes)) in &current_files {
            match expected_files.get(path) {
                Some((exp_stamp, exp_bytes))
                    if exp_stamp == cur_stamp && exp_bytes == cur_bytes => {}

                _ => {
                    guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                    return;
                }
            }
        }

        let mut remaining_files = BTreeMap::new();
        let mut did_remove_any = false;

        for (path, entry) in current_files {
            match remove_file_with_outcome(&path) {
                RemoveFileOutcome::Removed => {
                    did_remove_any = true;
                }

                RemoveFileOutcome::NotFound => {}

                RemoveFileOutcome::Failed => {
                    remaining_files.insert(path, entry);
                }
            }
        }

        if did_remove_any {
            guard.pending_clear_all_partially_completed = true;
        }

        if remaining_files.is_empty() {
            guard.pending_archive_clear = None;
        } else {
            guard.pending_archive_clear = Some(PendingArchiveClear::MatchingFiles {
                files: remaining_files,
            });
        }
    }

    /// 核对并尝试协同清理挂起的 `host-alias-migrations.json` 进度锚点；若发现并发偏离或不可核实则转 `Conflicted` 绝不误删。
    pub(super) fn flush_pending_host_alias_migrations_clear_locked(
        &self,
        guard: &mut FilePersistenceState,
    ) {
        if guard.pending_host_alias_migrations_clear.is_none() {
            return;
        }

        if self.is_pending_host_alias_migrations_clear_conflicted_locked(guard) {
            return;
        }

        match clear_host_alias_migrations_on_disk(&self.application_support_dir) {
            HostAliasMigrationsClearOutcome::Removed
            | HostAliasMigrationsClearOutcome::PreservedModified => {
                guard.pending_clear_all_partially_completed = true;
                guard.pending_host_alias_migrations_clear = None;
            }

            HostAliasMigrationsClearOutcome::NotFound
            | HostAliasMigrationsClearOutcome::PreservedUnchanged => {
                guard.pending_host_alias_migrations_clear = None;
            }

            HostAliasMigrationsClearOutcome::Failed => {}
        }
    }

    /// 在全部挂起分桶清空（允许仅剩尚未最终结算的未改动磁盘分桶）、归档与迁移锚点清空完成后，补偿写出尚未落盘的 `migration.json`。
    pub(super) fn flush_pending_migration_marker_locked(
        &self,
        guard: &mut FilePersistenceState,
        deferred_unchanged_buckets: &BTreeSet<StorageBucket>,
    ) {
        let has_blocking_bucket_clear = guard
            .pending_bucket_clears
            .keys()
            .any(|bucket| !deferred_unchanged_buckets.contains(bucket));

        if !guard.pending_migration_marker_write
            || has_blocking_bucket_clear
            || guard.pending_archive_clear.is_some()
            || guard.pending_host_alias_migrations_clear.is_some()
        {
            return;
        }

        if guard.migration_marker_unreadable
            || guard.completed_migration_version >= MIGRATION_VERSION
        {
            guard.pending_migration_marker_write = false;
            return;
        }

        let marker_path = self.migration_marker_path_ref();

        if let Err(reason) = write_and_verify_migration_marker(marker_path) {
            emit_write_failure(&reason, marker_path);
        } else {
            guard.completed_migration_version = MIGRATION_VERSION;
            guard.migration_marker_stamp =
                CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));
            guard.pending_migration_marker_write = false;
            guard.bump_migration_epoch();
            self.mark_migration_completed_fast(MIGRATION_VERSION);
        }
    }

    /// 删除 `Activity/` 与 `Baselines/` 下所有 `.json` 归档文件（不提前删除 `.migration-pending.json`）；
    /// 返回 `(是否全部删净, 是否至少实际删除了 1 个已存在文件)`。
    pub(super) fn clear_archives_on_disk_outcome(&self) -> (bool, bool) {
        let (activity_ok, activity_removed) =
            remove_json_files_in_dir_with_outcome(&self.application_support_dir.join("Activity"));
        let (baselines_ok, baselines_removed) =
            remove_json_files_in_dir_with_outcome(&self.application_support_dir.join("Baselines"));

        (
            activity_ok && baselines_ok,
            activity_removed || baselines_removed,
        )
    }

    /// 在全量清空或经授权重试清空时清理单个分桶磁盘文件：
    /// 对 `StorageBucket::HostingAccounts` 执行无盲删回退的四态显式核查（文件缺失 / 无法核实 / 确认无待清理墓碑 / 存在有效墓碑）；
    /// 其他分桶照常物理删除磁盘文件。
    pub(super) fn clear_bucket_on_disk_for_clear_all_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
    ) -> ClearBucketOutcome {
        let path = self.bucket_path_ref(bucket);

        if bucket == StorageBucket::HostingAccounts {
            return self.clear_hosting_accounts_on_disk_locked(guard, path);
        }

        match remove_file_with_outcome(path) {
            RemoveFileOutcome::Removed => {
                guard.buckets.remove(&bucket);
                guard.unreadable_buckets.remove(&bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                guard.bump_bucket_epoch(bucket);
                ClearBucketOutcome::Removed
            }

            // 磁盘原本缺失时绝不提前修改内存缓存、指纹与代次，交由调用方确认整次操作无失败后再统一结算。
            RemoveFileOutcome::NotFound => ClearBucketOutcome::NotFound,

            RemoveFileOutcome::Failed => ClearBucketOutcome::Failed,
        }
    }

    /// 对 `hosting-accounts.json` 执行无盲删回退的四态核查与清理：
    /// - 文件缺失 → `NotFound`；
    /// - 不可读、快照不稳定、外层解码失败或任一业务键内层载荷损坏 → 保护原文件绝不删除并上报诊断，返回 `Failed`；
    /// - 已确认全部键合法且无待清理墓碑 → 安全物理删除整文件；
    /// - 存在有效非空墓碑 → 仅保留规范化 `{ id, instance, username }` 单键（不含任何秘密）。
    pub(super) fn clear_hosting_accounts_on_disk_locked(
        &self,
        guard: &mut FilePersistenceState,
        path: &Path,
    ) -> ClearBucketOutcome {
        let (bytes, snapshot_stamp) = match read_consistent_file_snapshot(path) {
            ConsistentFileSnapshot::Missing => return ClearBucketOutcome::NotFound,

            ConsistentFileSnapshot::Verified { bytes, stamp } => {
                (bytes, CachedBucketStamp::Present(stamp))
            }

            ConsistentFileSnapshot::Unstable { .. } => {
                emit_read_failure("unstable_snapshot", path);
                guard
                    .unreadable_buckets
                    .insert(StorageBucket::HostingAccounts);
                guard.set_bucket_stamp(
                    StorageBucket::HostingAccounts,
                    CachedBucketStamp::Invalidated,
                );
                return ClearBucketOutcome::Failed;
            }

            ConsistentFileSnapshot::IoError(reason) => {
                emit_read_failure(&reason, path);
                guard
                    .unreadable_buckets
                    .insert(StorageBucket::HostingAccounts);
                guard.set_bucket_stamp(
                    StorageBucket::HostingAccounts,
                    CachedBucketStamp::Invalidated,
                );
                return ClearBucketOutcome::Failed;
            }
        };

        let entries = match decode_bucket_memory(&bytes) {
            Ok(entries) => entries,

            Err(err) => {
                emit_read_failure(&err.safe_reason(), path);
                guard
                    .unreadable_buckets
                    .insert(StorageBucket::HostingAccounts);
                guard.set_bucket_stamp(
                    StorageBucket::HostingAccounts,
                    CachedBucketStamp::Invalidated,
                );
                return ClearBucketOutcome::Failed;
            }
        };

        match inspect_hosting_accounts_bucket_for_clear(&entries) {
            HostingAccountsClearInspection::Unverifiable(reason) => {
                emit_read_failure(reason, path);
                guard
                    .unreadable_buckets
                    .insert(StorageBucket::HostingAccounts);
                guard.set_bucket_stamp(
                    StorageBucket::HostingAccounts,
                    CachedBucketStamp::Invalidated,
                );
                ClearBucketOutcome::Failed
            }

            HostingAccountsClearInspection::ConfirmedNoTombstones => {
                match remove_file_with_outcome(path) {
                    RemoveFileOutcome::Removed => {
                        guard.buckets.remove(&StorageBucket::HostingAccounts);
                        guard
                            .unreadable_buckets
                            .remove(&StorageBucket::HostingAccounts);
                        guard.set_bucket_stamp(
                            StorageBucket::HostingAccounts,
                            CachedBucketStamp::Missing,
                        );
                        guard.bump_bucket_epoch(StorageBucket::HostingAccounts);
                        ClearBucketOutcome::Removed
                    }

                    RemoveFileOutcome::NotFound => ClearBucketOutcome::NotFound,

                    RemoveFileOutcome::Failed => ClearBucketOutcome::Failed,
                }
            }

            HostingAccountsClearInspection::PreserveTombstones {
                canonical_value,
                already_exact,
            } => {
                let mut preserved = BTreeMap::new();
                preserved.insert(
                    HostingAccountsEngine::PENDING_REMOVALS_KEY.to_owned(),
                    canonical_value,
                );

                if already_exact {
                    // 磁盘墓碑已完全一致时绝不提前覆写内存视图、指纹与代次，直接复用本次快照指纹留待整次操作收敛成功后再统一提交。
                    return ClearBucketOutcome::PreservedUnchanged {
                        entries: preserved,
                        stamp: snapshot_stamp,
                    };
                }

                if let Err(reason) = write_bucket_entries(path, &preserved) {
                    emit_write_failure(&reason, path);
                    return ClearBucketOutcome::Failed;
                }

                guard
                    .buckets
                    .insert(StorageBucket::HostingAccounts, preserved);
                guard
                    .unreadable_buckets
                    .remove(&StorageBucket::HostingAccounts);
                guard.set_bucket_stamp(
                    StorageBucket::HostingAccounts,
                    CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                );
                guard.bump_bucket_epoch(StorageBucket::HostingAccounts);
                ClearBucketOutcome::PreservedModified
            }
        }
    }

    /// 当挂起的 `clear_all()` 全部目标分桶、归档、主机别名迁移锚点与迁移标记彻底清理完毕时，永久解绑 `legacy_fallback` 并移除 `.migration-pending.json`。
    pub(super) fn finalize_completed_clear_all_locked(&self, guard: &mut FilePersistenceState) {
        if guard.legacy_all_suppressed
            && guard.pending_bucket_clears.is_empty()
            && guard.pending_archive_clear.is_none()
            && guard.pending_host_alias_migrations_clear.is_none()
            && !guard.pending_migration_marker_write
        {
            guard.legacy_fallback = None;
            guard.legacy_all_suppressed = false;
            guard.suppressed_legacy_keys.clear();
            guard.suppressed_disk_bases.clear();
            guard.suppressed_legacy_buckets.clear();
            guard.pending_migration_ops.clear();
            guard.saved_migration_pending_for_clear = None;
            guard.legacy_settings_suppressed = true;
            guard.pending_reset_partially_completed = false;
            guard.pending_clear_all_partially_completed = false;
            guard.bump_migration_epoch();
            let _ = remove_file_with_status(self.migration_pending_path_ref());
        }
    }

    /// 在目录锁内核对指定分桶的延迟清理基准是否与磁盘当前状态完全一致。
    pub(super) fn evaluate_pending_bucket_clear_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
    ) -> PendingClearEvaluation {
        let Some(baseline) = guard
            .pending_bucket_clears
            .get(&bucket)
            .map(|pending| pending.baseline.clone())
        else {
            return PendingClearEvaluation::NoPendingClear;
        };

        let path = self.bucket_path_ref(bucket);

        match baseline {
            PendingClearBaseline::Conflicted => PendingClearEvaluation::Conflicted,

            PendingClearBaseline::Unverifiable => {
                if let Some(entry) = guard.pending_bucket_clears.get_mut(&bucket) {
                    entry.baseline = PendingClearBaseline::Conflicted;
                }

                PendingClearEvaluation::Conflicted
            }

            PendingClearBaseline::ConfirmedAbsent => match read_consistent_file_snapshot(path) {
                ConsistentFileSnapshot::Missing => PendingClearEvaluation::BaselineMatched,

                ConsistentFileSnapshot::Verified { .. }
                | ConsistentFileSnapshot::Unstable { .. }
                | ConsistentFileSnapshot::IoError(_) => {
                    if let Some(entry) = guard.pending_bucket_clears.get_mut(&bucket) {
                        entry.baseline = PendingClearBaseline::Conflicted;
                    }

                    PendingClearEvaluation::Conflicted
                }
            },

            PendingClearBaseline::MatchingBaseline { stamp, raw_bytes } => {
                match read_consistent_file_snapshot(path) {
                    ConsistentFileSnapshot::Missing => PendingClearEvaluation::BaselineMatched,

                    ConsistentFileSnapshot::Verified {
                        stamp: cur_stamp,
                        bytes: cur_bytes,
                    } if cur_stamp == stamp && cur_bytes == raw_bytes => {
                        PendingClearEvaluation::BaselineMatched
                    }

                    ConsistentFileSnapshot::Verified { .. }
                    | ConsistentFileSnapshot::Unstable { .. }
                    | ConsistentFileSnapshot::IoError(_) => {
                        if let Some(entry) = guard.pending_bucket_clears.get_mut(&bucket) {
                            entry.baseline = PendingClearBaseline::Conflicted;
                        }

                        PendingClearEvaluation::Conflicted
                    }
                }
            }
        }
    }

    /// 延迟清理因并发新数据进入冲突态时，保留磁盘数据并将该分桶最新磁盘视图同步到内存。
    pub(super) fn sync_bucket_after_clear_conflict_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
    ) {
        let path = self.bucket_path_ref(bucket);
        let (disk_load, verified_stamp) = load_bucket_from_disk_with_stamp(path);

        if let BucketDiskLoad::Loaded(entries) = disk_load {
            guard.unreadable_buckets.remove(&bucket);

            if entries.is_empty() {
                guard.buckets.remove(&bucket);
            } else {
                guard.buckets.insert(bucket, entries);
            }

            guard.set_bucket_stamp(bucket, verified_stamp);
            guard.bump_bucket_epoch(bucket);
        }
    }
}

/// 对 `StorageBucket::HostingAccounts` 分桶内容进行清理前逐键校验的结果分类。
enum HostingAccountsClearInspection {
    /// 任一已知业务键缺失有效字节载荷、内层模型解码失败或墓碑字段非法，拒绝删除或改写原文件。
    Unverifiable(&'static str),

    /// 分桶全部业务键合法，且已确切核实不存在待清理凭据墓碑，允许物理删除整文件。
    ConfirmedNoTombstones,

    /// 分桶全部业务键合法，且存在非空有效待清理凭据墓碑，仅保留规范化单键。
    PreserveTombstones {
        /// 规范化后的墓碑单键内存值。
        canonical_value: MemoryValue,

        /// 磁盘原文件是否已仅包含完全相同的规范化单键。
        already_exact: bool,
    },
}

/// 逐键核验 `StorageBucket::HostingAccounts` 的内层业务载荷，严禁因外层 `"jsonData"` 合法而漏判内层结构损坏。
fn inspect_hosting_accounts_bucket_for_clear(
    entries: &BTreeMap<String, MemoryValue>,
) -> HostingAccountsClearInspection {
    if let Some(accounts_val) = entries.get(HostingAccountsEngine::KEY) {
        let MemoryValue::Data { raw_bytes, .. } = accounts_val else {
            return HostingAccountsClearInspection::Unverifiable("invalid_hosting_accounts_type");
        };

        if !is_valid_persisted_accounts_bytes(raw_bytes) {
            return HostingAccountsClearInspection::Unverifiable(
                "corrupted_hosting_accounts_payload",
            );
        }
    }

    if let Some(assoc_val) = entries.get(PullRequestAssociations::KEY) {
        let MemoryValue::Data { raw_bytes, .. } = assoc_val else {
            return HostingAccountsClearInspection::Unverifiable(
                "invalid_hosting_associations_type",
            );
        };

        if !is_valid_associations_bytes(raw_bytes) {
            return HostingAccountsClearInspection::Unverifiable(
                "corrupted_hosting_associations_payload",
            );
        }
    }

    let key = HostingAccountsEngine::PENDING_REMOVALS_KEY;

    let Some(tombstones_val) = entries.get(key) else {
        return HostingAccountsClearInspection::ConfirmedNoTombstones;
    };

    let MemoryValue::Data { raw_bytes, .. } = tombstones_val else {
        return HostingAccountsClearInspection::Unverifiable("invalid_pending_removals_type");
    };

    let Ok(records) = serde_json::from_slice::<Vec<PendingCredentialRemoval>>(raw_bytes) else {
        return HostingAccountsClearInspection::Unverifiable("corrupted_pending_removals_payload");
    };

    if records
        .iter()
        .any(|item| item.id.trim().is_empty() || item.instance.web_url.trim().is_empty())
    {
        return HostingAccountsClearInspection::Unverifiable("invalid_pending_removal_entry");
    }

    if records.is_empty() {
        return HostingAccountsClearInspection::ConfirmedNoTombstones;
    }

    let Ok(canonical_bytes) = serde_json::to_vec(&records) else {
        return HostingAccountsClearInspection::Unverifiable("encode_pending_removals_failed");
    };

    let canonical_value = MemoryValue::from_raw_data(canonical_bytes);
    let already_exact = entries.len() == 1 && entries.get(key) == Some(&canonical_value);

    HostingAccountsClearInspection::PreserveTombstones {
        canonical_value,
        already_exact,
    }
}

/// 当分桶正处于待决策挂起清理态时，构造供结构化 / 二进制变更回调使用的有效基线视图：
/// 以清理发起时刻的可读磁盘快照为底，按时间顺序叠加清理前已排队操作与等待期间产生的新挂起项。
pub(super) fn effective_entries_during_pending_clear(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
) -> BTreeMap<String, MemoryValue> {
    let Some(pending_clear) = guard.pending_bucket_clears.get(&bucket) else {
        return guard.buckets.get(&bucket).cloned().unwrap_or_default();
    };

    let mut entries = pending_clear
        .clear_time_disk_entries
        .clone()
        .unwrap_or_default();

    let mut combined = pending_clear.pre_clear_pending.clone();
    let mut during = SavedBucketPendingState {
        pending_writes: guard
            .pending_writes
            .get(&bucket)
            .cloned()
            .unwrap_or_default(),
        pending_collection_ops: guard
            .pending_collection_ops
            .get(&bucket)
            .cloned()
            .unwrap_or_default(),
        pending_structured_ops: guard
            .pending_structured_ops
            .get(&bucket)
            .cloned()
            .unwrap_or_default(),
        pending_disk_bases: guard
            .pending_disk_bases
            .get(&bucket)
            .cloned()
            .unwrap_or_default(),
    };

    if let Some(clear_disk) = pending_clear.clear_time_disk_entries.as_ref() {
        rebase_pending_state_against_snapshot(&mut during, clear_disk);
    }

    combined.merge_later(during);

    let _ = replay_pending_writes_for_bucket(&mut entries, Some(&mut combined.pending_writes));
    let _ = replay_pending_collection_ops_for_bucket(
        &mut entries,
        Some(&mut combined.pending_collection_ops),
    );

    // 挂起清理待决策期间严禁回退清空前的旧源账号，仅以新存储视图重放结构化队列。
    let _ = plan_structured_ops_replay_for_bucket(
        &mut entries,
        Some(&combined.pending_structured_ops),
        None,
    );

    entries
}

/// 在重置或全量清空全部目标均收敛成功后，统一提交未改动磁盘分桶的内存视图、指纹与修订代次。
pub(super) fn apply_deferred_unchanged_settlement_locked(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    settlement: DeferredUnchangedSettlement,
) {
    match settlement {
        DeferredUnchangedSettlement::NotFound => {
            guard.buckets.remove(&bucket);
            guard.unreadable_buckets.remove(&bucket);
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
            guard.bump_bucket_epoch(bucket);
        }

        DeferredUnchangedSettlement::Preserved { entries, stamp } => {
            guard.buckets.insert(bucket, entries);
            guard.unreadable_buckets.remove(&bucket);
            guard.set_bucket_stamp(bucket, stamp);
            guard.bump_bucket_epoch(bucket);
        }
    }
}

/// 合并本次实际删盘分桶与挂起迁移队列中已有的 `SuppressLegacyBucket` 分桶集合。
fn collect_pending_suppressed_legacy_buckets(
    guard: &FilePersistenceState,
    removed_buckets: Option<&BTreeSet<StorageBucket>>,
) -> BTreeSet<StorageBucket> {
    let mut buckets = removed_buckets.cloned().unwrap_or_default();

    for op in &guard.pending_migration_ops {
        if let PendingMigrationOp::SuppressLegacyBucket(bucket) = op {
            buckets.insert(*bucket);
        }
    }

    buckets
}

/// 当目标分桶在重试中被实际从磁盘删除时，按范围更新单调粘性部分完成标记。
pub(super) fn mark_clear_partially_completed_locked(
    guard: &mut FilePersistenceState,
    keeping_data: bool,
    bucket: StorageBucket,
) {
    if keeping_data {
        guard.pending_reset_partially_completed = true;
    } else {
        guard.pending_clear_all_partially_completed = true;

        if !bucket.is_user_data() {
            guard.pending_reset_partially_completed = true;
        }
    }
}

impl SavedBucketPendingState {
    /// 判断该待写状态快照是否完全为空。
    pub(super) fn is_empty(&self) -> bool {
        self.pending_writes.is_empty()
            && self.pending_collection_ops.is_empty()
            && self.pending_structured_ops.is_empty()
            && self.pending_disk_bases.is_empty()
    }

    /// 按时间顺序把后续阶段累积的待写状态 `later` 合并到本状态之上，严禁覆盖既有键更早记录的原始磁盘基线。
    pub(super) fn merge_later(&mut self, later: Self) {
        for (key, base) in later.pending_disk_bases {
            self.pending_disk_bases.entry(key).or_insert(base);
        }

        for (key, later_write) in later.pending_writes {
            if let Some(existing) = self.pending_writes.get_mut(&key) {
                existing.op = match (&existing.op, later_write.op) {
                    (PendingWriteOp::MaxDate(a), PendingWriteOp::MaxDate(b)) => {
                        PendingWriteOp::MaxDate(a.max(b))
                    }

                    (_, next_op) => next_op,
                };
                continue;
            }

            let had_earlier_col_or_struct = self.pending_collection_ops.remove(&key).is_some()
                || self.pending_structured_ops.remove(&key).is_some();

            let base = if had_earlier_col_or_struct {
                self.pending_disk_bases
                    .get(&key)
                    .cloned()
                    .unwrap_or(later_write.base)
            } else {
                later_write.base
            };

            self.pending_writes.insert(
                key,
                PendingWrite {
                    base,
                    op: later_write.op,
                },
            );
        }

        for (key, later_col) in later.pending_collection_ops {
            if self.pending_writes.contains_key(&key) {
                // 该键此前已有整键待写；将集合增量合入整键目标值并保留最早的整键基线。
                if let Some(existing_write) = self.pending_writes.get_mut(&key) {
                    let mut temp_map = BTreeMap::new();

                    if let PendingWriteOp::Set(val) = &existing_write.op {
                        temp_map.insert(key.clone(), val.clone());
                    }

                    let mut later_col_clone = later_col;
                    let mut dummy_applied = false;
                    let mut dummy_removed = Vec::new();
                    let _ = apply_collection_ops_force_for_merge(
                        &mut temp_map,
                        &key,
                        &mut later_col_clone,
                        &mut dummy_applied,
                        &mut dummy_removed,
                    );

                    existing_write.op = match temp_map.remove(&key) {
                        Some(updated) => PendingWriteOp::Set(updated),
                        None => PendingWriteOp::Remove,
                    };
                }

                continue;
            }

            match (self.pending_collection_ops.get_mut(&key), later_col) {
                (
                    Some(PendingCollectionOps::StringSet(existing)),
                    PendingCollectionOps::StringSet(later_map),
                ) => {
                    for (sub_k, (base, target)) in later_map {
                        record_sub_entry(existing, sub_k, base, target, false);
                    }
                }

                (
                    Some(PendingCollectionOps::StringDict {
                        entries: existing,
                        remove_if_empty,
                    }),
                    PendingCollectionOps::StringDict {
                        entries: later_map,
                        remove_if_empty: later_remove,
                    },
                ) => {
                    *remove_if_empty |= later_remove;

                    for (sub_k, (base, target)) in later_map {
                        record_sub_entry(existing, sub_k, base, target, false);
                    }
                }

                (
                    Some(PendingCollectionOps::IntegerDict(existing)),
                    PendingCollectionOps::IntegerDict(later_map),
                ) => {
                    for (sub_k, (base, target)) in later_map {
                        record_sub_entry(existing, sub_k, base, target, false);
                    }
                }

                (
                    Some(PendingCollectionOps::DoubleDict(existing)),
                    PendingCollectionOps::DoubleDict(later_map),
                ) => {
                    for (sub_k, later_entry) in later_map {
                        record_pending_double_entry(
                            existing,
                            sub_k,
                            later_entry.base,
                            later_entry.target,
                            later_entry.monotonic_max,
                            false,
                        );
                    }
                }

                (
                    Some(PendingCollectionOps::NestedDoubleDict {
                        entries: existing,
                        remove_empty_outers: existing_remove_empty,
                    }),
                    PendingCollectionOps::NestedDoubleDict {
                        entries: later_map,
                        remove_empty_outers: later_remove_empty,
                    },
                ) => {
                    for (sub_k, later_entry) in later_map {
                        if later_entry.target.is_some() {
                            existing_remove_empty.remove(&sub_k.0);
                        }

                        record_pending_double_entry(
                            existing,
                            sub_k,
                            later_entry.base,
                            later_entry.target,
                            later_entry.monotonic_max,
                            false,
                        );
                    }

                    existing_remove_empty.extend(later_remove_empty);
                }

                (
                    Some(PendingCollectionOps::NestedStringDict(existing)),
                    PendingCollectionOps::NestedStringDict(later_map),
                ) => {
                    for (sub_k, (base, target)) in later_map {
                        record_sub_entry(existing, sub_k, base, target, false);
                    }
                }

                (_, other) => {
                    self.pending_collection_ops.insert(key, other);
                }
            }
        }

        for (key, mut later_queue) in later.pending_structured_ops {
            if later_queue.is_empty() {
                continue;
            }

            let entry = self.pending_structured_ops.entry(key).or_default();
            entry.ops.append(&mut later_queue.ops);
            entry.has_conflict |= later_queue.has_conflict;
            entry
                .conflicted_remotes
                .extend(later_queue.conflicted_remotes);
        }
    }
}

/// 在合并两段挂起集合操作时直接按目标值叠加到临时分桶表。
pub(super) fn apply_collection_ops_force_for_merge(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    ops: &mut PendingCollectionOps,
    applied: &mut bool,
    removed_keys: &mut Vec<String>,
) -> bool {
    match ops {
        PendingCollectionOps::StringSet(member_ops) => {
            let mut items = match entries.get(key) {
                Some(MemoryValue::StringArray(arr)) => arr.clone(),
                None => Vec::new(),
                Some(_) => return false,
            };

            for (member, (_, target_present)) in member_ops.iter() {
                if *target_present {
                    if !items.iter().any(|existing| existing == member) {
                        items.push(member.clone());
                    }
                } else {
                    items.retain(|existing| existing != member);
                }
            }

            items.sort();
            items.dedup();
            entries.insert(key.to_owned(), MemoryValue::StringArray(items));
            *applied = true;
            true
        }

        PendingCollectionOps::StringDict {
            entries: entry_ops,
            remove_if_empty,
        } => {
            let mut map = match entries.get(key) {
                Some(MemoryValue::StringDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return false,
            };

            for (sub_k, (_, target)) in entry_ops.iter() {
                match target {
                    Some(val) => {
                        map.insert(sub_k.clone(), val.clone());
                    }
                    None => {
                        map.remove(sub_k);
                    }
                }
            }

            if *remove_if_empty && map.is_empty() {
                entries.remove(key);
                removed_keys.push(key.to_owned());
            } else {
                entries.insert(key.to_owned(), MemoryValue::StringDictionary(map));
            }

            *applied = true;
            true
        }

        PendingCollectionOps::IntegerDict(entry_ops) => {
            let mut map = match entries.get(key) {
                Some(MemoryValue::IntegerDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return false,
            };

            for (sub_k, (_, target)) in entry_ops.iter() {
                match target {
                    Some(val) => {
                        map.insert(sub_k.clone(), *val);
                    }
                    None => {
                        map.remove(sub_k);
                    }
                }
            }

            entries.insert(key.to_owned(), MemoryValue::IntegerDictionary(map));
            *applied = true;
            true
        }

        PendingCollectionOps::DoubleDict(entry_ops) => {
            let mut map = match entries.get(key) {
                Some(MemoryValue::DoubleDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return false,
            };

            for (sub_k, pending) in entry_ops.iter() {
                match pending.target {
                    Some(val) if val.is_finite() => {
                        let next_val = if pending.monotonic_max {
                            map.get(sub_k).map_or(val, |cur| cur.max(val))
                        } else {
                            val
                        };
                        map.insert(sub_k.clone(), next_val);
                    }
                    Some(_) => {}
                    None => {
                        map.remove(sub_k);
                    }
                }
            }

            entries.insert(key.to_owned(), MemoryValue::DoubleDictionary(map));
            *applied = true;
            true
        }

        PendingCollectionOps::NestedDoubleDict {
            entries: entry_ops,
            remove_empty_outers,
        } => {
            let mut map = match entries.get(key) {
                Some(MemoryValue::NestedDoubleDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return false,
            };

            for ((outer_k, inner_k), pending) in entry_ops.iter() {
                match pending.target {
                    Some(val) if val.is_finite() => {
                        let inner = map.entry(outer_k.clone()).or_default();
                        let next_val = if pending.monotonic_max {
                            inner.get(inner_k).map_or(val, |cur| cur.max(val))
                        } else {
                            val
                        };
                        inner.insert(inner_k.clone(), next_val);
                    }
                    Some(_) => {}
                    None => {
                        if let Some(inner) = map.get_mut(outer_k) {
                            inner.remove(inner_k);

                            if inner.is_empty() {
                                map.remove(outer_k);
                            }
                        }
                    }
                }
            }

            for outer_k in remove_empty_outers.iter() {
                if map.get(outer_k).is_some_and(BTreeMap::is_empty) {
                    map.remove(outer_k);
                }
            }

            entries.insert(key.to_owned(), MemoryValue::NestedDoubleDictionary(map));
            *applied = true;
            true
        }

        PendingCollectionOps::NestedStringDict(entry_ops) => {
            let mut map = match entries.get(key) {
                Some(MemoryValue::NestedStringDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return false,
            };

            for (sub_k, (_, target)) in entry_ops.iter() {
                match target {
                    Some(val) => {
                        map.insert(sub_k.clone(), val.clone());
                    }
                    None => {
                        map.remove(sub_k);
                    }
                }
            }

            entries.insert(key.to_owned(), MemoryValue::NestedStringDictionary(map));
            *applied = true;
            true
        }
    }
}

/// 从 `FilePersistenceState` 取出指定分桶当前的全部待写队列与磁盘基线映射。
pub(super) fn take_bucket_pending_state(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
) -> SavedBucketPendingState {
    SavedBucketPendingState {
        pending_writes: guard.pending_writes.remove(&bucket).unwrap_or_default(),
        pending_collection_ops: guard
            .pending_collection_ops
            .remove(&bucket)
            .unwrap_or_default(),
        pending_structured_ops: guard
            .pending_structured_ops
            .remove(&bucket)
            .unwrap_or_default(),
        pending_disk_bases: guard.pending_disk_bases.remove(&bucket).unwrap_or_default(),
    }
}

/// 将合并恢复后的单分桶待写状态写回 `FilePersistenceState`。
pub(super) fn restore_bucket_pending_state(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    state: SavedBucketPendingState,
) {
    if state.is_empty() {
        return;
    }

    if !state.pending_writes.is_empty() {
        guard.pending_writes.insert(bucket, state.pending_writes);
    }

    if !state.pending_collection_ops.is_empty() {
        guard
            .pending_collection_ops
            .insert(bucket, state.pending_collection_ops);
    }

    if !state.pending_structured_ops.is_empty() {
        guard
            .pending_structured_ops
            .insert(bucket, state.pending_structured_ops);
    }

    if !state.pending_disk_bases.is_empty() {
        guard
            .pending_disk_bases
            .insert(bucket, state.pending_disk_bases);
    }
}

/// 构造单个分桶的 `PendingBucketClear`；若该分桶此前已处于挂起清理状态（连续清理失败），
/// 按时间顺序保留原先保存的 `pre_clear_pending` 并合并挂起期间产生的新待写操作，绝不以空队列覆盖。
pub(super) fn build_pending_bucket_clear(
    baseline: PendingClearBaseline,
    clear_time_disk_entries: Option<BTreeMap<String, MemoryValue>>,
    previous_clear: Option<PendingBucketClear>,
    mut current_pending: SavedBucketPendingState,
) -> PendingBucketClear {
    if let Some(prev) = previous_clear {
        if let Some(prev_disk) = prev.clear_time_disk_entries.as_ref() {
            rebase_pending_state_against_snapshot(&mut current_pending, prev_disk);
        }

        let mut combined = prev.pre_clear_pending;
        combined.merge_later(current_pending);

        PendingBucketClear {
            baseline,
            clear_time_disk_entries: clear_time_disk_entries.or(prev.clear_time_disk_entries),
            pre_clear_pending: combined,
        }
    } else {
        PendingBucketClear {
            baseline,
            clear_time_disk_entries,
            pre_clear_pending: current_pending,
        }
    }
}

/// 仅对 “清理挂起期间写入的新待写操作” 使用清理发起时刻的磁盘快照修正其因清空内存而被记录为 `None` 的基线，
/// 严禁使用并发实例随后写入的最新磁盘值篡改基线。
pub(super) fn rebase_pending_state_against_snapshot(
    pending: &mut SavedBucketPendingState,
    clear_time_disk: &BTreeMap<String, MemoryValue>,
) {
    for (key, write) in pending.pending_writes.iter_mut() {
        if write.base.is_none()
            && let Some(disk_val) = clear_time_disk.get(key).cloned()
        {
            write.base = Some(disk_val.clone());
            pending
                .pending_disk_bases
                .insert(key.clone(), Some(disk_val));
        }
    }

    for (key, col_ops) in pending.pending_collection_ops.iter_mut() {
        let Some(disk_val) = clear_time_disk.get(key) else {
            continue;
        };

        if pending
            .pending_disk_bases
            .get(key)
            .is_some_and(Option::is_none)
        {
            pending
                .pending_disk_bases
                .insert(key.clone(), Some(disk_val.clone()));
        }

        rebase_collection_ops_against_snapshot(col_ops, disk_val);
    }
}

/// 使用清理发起时刻的磁盘集合值修正清理挂起期间记录为空的子项基线。
pub(super) fn rebase_collection_ops_against_snapshot(
    ops: &mut PendingCollectionOps,
    disk_val: &MemoryValue,
) {
    match (ops, disk_val) {
        (PendingCollectionOps::StringSet(member_ops), MemoryValue::StringArray(arr)) => {
            for (member, (base_present, _)) in member_ops.iter_mut() {
                if !*base_present && arr.iter().any(|existing| existing == member) {
                    *base_present = true;
                }
            }
        }

        (
            PendingCollectionOps::StringDict { entries, .. },
            MemoryValue::StringDictionary(disk_map),
        ) => {
            for (sub_k, (base_val, _)) in entries.iter_mut() {
                if base_val.is_none()
                    && let Some(disk_sub) = disk_map.get(sub_k).cloned()
                {
                    *base_val = Some(disk_sub);
                }
            }
        }

        (PendingCollectionOps::IntegerDict(entries), MemoryValue::IntegerDictionary(disk_map)) => {
            for (sub_k, (base_val, _)) in entries.iter_mut() {
                if base_val.is_none()
                    && let Some(disk_sub) = disk_map.get(sub_k).copied()
                {
                    *base_val = Some(disk_sub);
                }
            }
        }

        (PendingCollectionOps::DoubleDict(entries), MemoryValue::DoubleDictionary(disk_map)) => {
            for (sub_k, pending) in entries.iter_mut() {
                if pending.base.is_none()
                    && let Some(disk_sub) = disk_map.get(sub_k).copied()
                {
                    pending.base = Some(disk_sub);
                }
            }
        }

        (
            PendingCollectionOps::NestedDoubleDict { entries, .. },
            MemoryValue::NestedDoubleDictionary(disk_map),
        ) => {
            for ((outer_k, inner_k), pending) in entries.iter_mut() {
                if pending.base.is_none()
                    && let Some(disk_sub) = disk_map
                        .get(outer_k)
                        .and_then(|inner| inner.get(inner_k))
                        .copied()
                {
                    pending.base = Some(disk_sub);
                }
            }
        }

        (
            PendingCollectionOps::NestedStringDict(entries),
            MemoryValue::NestedStringDictionary(disk_map),
        ) => {
            for (sub_k, (base_val, _)) in entries.iter_mut() {
                if base_val.is_none()
                    && let Some(disk_sub) = disk_map.get(sub_k).cloned()
                {
                    *base_val = Some(disk_sub);
                }
            }
        }

        _ => {}
    }
}

/// 取消挂起清理时，严格按原基线对照当前真实磁盘状态校验已恢复的待写操作：
/// - 标量 / 集合项若磁盘未偏离原基线，保留待写并叠加到内存视图；若已被并发实例修改，丢弃过期旧覆盖以保护新数据；
/// - 结构化业务队列在真实磁盘上试重放，非冲突项叠加到内存视图，检测到冲突时立即标记冲突态且绝不复活已删除父项。
pub(super) fn validate_and_overlay_bucket_pending_on_cancel(
    persistence: &FilePersistence,
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    merged: &mut BTreeMap<String, MemoryValue>,
    legacy_accounts: Option<&LegacyAccountPreload>,
) {
    let mut candidate_keys = BTreeSet::new();

    if let Some(pending_writes) = guard.pending_writes.get(&bucket) {
        candidate_keys.extend(pending_writes.keys().cloned());
    }

    if let Some(pending_collections) = guard.pending_collection_ops.get(&bucket) {
        candidate_keys.extend(pending_collections.keys().cloned());
    }

    let mut conflicted_remove_keys = Vec::new();

    if let Some(pending_writes) = guard.pending_writes.get_mut(&bucket) {
        let write_replay = replay_pending_writes_for_bucket(merged, Some(pending_writes));
        conflicted_remove_keys = write_replay.conflicted_remove_keys;

        if pending_writes.is_empty() {
            guard.pending_writes.remove(&bucket);
        }
    }

    discard_conflicted_remove_pending_ops_locked(guard, &conflicted_remove_keys);

    if let Some(pending_collections) = guard.pending_collection_ops.get_mut(&bucket) {
        let _ = replay_pending_collection_ops_for_bucket(merged, Some(pending_collections));

        if pending_collections.is_empty() {
            guard.pending_collection_ops.remove(&bucket);
        }
    }

    prune_pending_disk_bases(guard, bucket);

    if guard.pending_structured_ops.contains_key(&bucket) {
        let plan = persistence.plan_structured_ops_replay_for_bucket_locked(
            guard,
            bucket,
            merged,
            legacy_accounts,
        );

        if !plan.conflicted_keys.is_empty() {
            mark_structured_conflicts_on_write_failure(guard, bucket, &plan);
        }
    }

    // 若某键的挂起写入因与磁盘冲突被丢弃且重放视图与有效队列中均无该键，同步清理其孤儿 `UnsuppressKey`。
    if guard.completed_migration_version == 0 && !candidate_keys.is_empty() {
        let dropped_missing_keys: BTreeSet<String> = candidate_keys
            .into_iter()
            .filter(|key| {
                !merged.contains_key(key)
                    && !guard
                        .pending_writes
                        .get(&bucket)
                        .is_some_and(|map| map.contains_key(key))
                    && !guard
                        .pending_collection_ops
                        .get(&bucket)
                        .is_some_and(|map| map.contains_key(key))
                    && !guard
                        .pending_structured_ops
                        .get(&bucket)
                        .and_then(|map| map.get(key))
                        .is_some_and(|queue| !queue.is_empty())
            })
            .collect();

        if !dropped_missing_keys.is_empty() {
            let before_len = guard.pending_migration_ops.len();

            guard.pending_migration_ops.retain(|op| {
                !matches!(
                    op,
                    PendingMigrationOp::UnsuppressKey(key) if dropped_missing_keys.contains(key)
                )
            });

            if guard.pending_migration_ops.len() != before_len {
                guard.bump_migration_epoch();
            }
        }
    }
}

/// 判断分桶是否存在尚未判定冲突、仍待核对执行的延迟清理意图。
pub(super) fn has_active_pending_clear(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
) -> bool {
    guard
        .pending_bucket_clears
        .get(&bucket)
        .is_some_and(|clear| !matches!(clear.baseline, PendingClearBaseline::Conflicted))
}

/// 判断分桶的延迟清理意图是否已因并发磁盘偏离而进入冲突态。
pub(super) fn has_conflicted_pending_clear(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
) -> bool {
    matches!(
        guard.pending_bucket_clears.get(&bucket),
        Some(PendingBucketClear {
            baseline: PendingClearBaseline::Conflicted,
            ..
        })
    )
}

/// 仅当分桶的延迟清理尚未进入冲突态时将其移除；冲突态保留直至用户显式重试重置或清空。
pub(super) fn clear_resolved_pending_bucket_clear(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
) {
    if !has_conflicted_pending_clear(guard, bucket) {
        guard.pending_bucket_clears.remove(&bucket);
    }
}

/// 判断分桶是否存在尚未落盘或尚未核对完的本地挂起状态（已转冲突的延迟清理不阻断正常读刷新）。
pub(super) fn bucket_has_local_pending(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
) -> bool {
    has_active_pending_clear(guard, bucket)
        || guard
            .pending_writes
            .get(&bucket)
            .is_some_and(|map| !map.is_empty())
        || guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|map| !map.is_empty())
        || guard
            .pending_structured_ops
            .get(&bucket)
            .is_some_and(|map| map.values().any(|queue| !queue.is_empty()))
}

/// 为单个分桶的延迟清理操作捕获此刻的磁盘时间线基准与可读键值快照。
pub(super) fn capture_bucket_clear_baseline(
    path: &Path,
) -> (PendingClearBaseline, Option<BTreeMap<String, MemoryValue>>) {
    match read_consistent_file_snapshot(path) {
        ConsistentFileSnapshot::Missing => (PendingClearBaseline::ConfirmedAbsent, None),

        ConsistentFileSnapshot::Verified { stamp, bytes } => {
            let snapshot = decode_bucket_memory(&bytes).ok();

            (
                PendingClearBaseline::MatchingBaseline {
                    stamp,
                    raw_bytes: bytes,
                },
                snapshot,
            )
        }

        ConsistentFileSnapshot::Unstable { .. } | ConsistentFileSnapshot::IoError(_) => {
            (PendingClearBaseline::Unverifiable, None)
        }
    }
}

/// 为 `clear_all()` 延迟清理捕获 `Activity/` 与 `Baselines/` 下所有 `.json` 归档的时间线基准。
pub(super) fn capture_archive_clear_baseline(support_dir: &Path) -> PendingArchiveClear {
    let mut files = BTreeMap::new();

    for dir_name in ["Activity", "Baselines"] {
        let dir = support_dir.join(dir_name);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return PendingArchiveClear::Unverifiable,
        };

        for entry in entries {
            let Ok(entry) = entry else {
                return PendingArchiveClear::Unverifiable;
            };

            let path = entry.path();

            if !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            {
                continue;
            }

            match read_consistent_file_snapshot(&path) {
                ConsistentFileSnapshot::Verified { stamp, bytes } => {
                    files.insert(path, (stamp, bytes));
                }

                ConsistentFileSnapshot::Missing
                | ConsistentFileSnapshot::Unstable { .. }
                | ConsistentFileSnapshot::IoError(_) => {
                    return PendingArchiveClear::Unverifiable;
                }
            }
        }
    }

    PendingArchiveClear::MatchingFiles { files }
}

/// 为 `clear_all()` 延迟清理捕获 `host-alias-migrations.json` 的磁盘时间线基准。
pub(super) fn capture_host_alias_migrations_clear_baseline(
    support_dir: &Path,
) -> PendingClearBaseline {
    let path = support_dir.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME);
    capture_bucket_clear_baseline(&path).0
}

/// 删除目标文件并精确区分实际删除、原本不存在与删除失败。
pub(super) fn remove_file_with_outcome(path: &Path) -> RemoveFileOutcome {
    match fs::remove_file(path) {
        Ok(()) => RemoveFileOutcome::Removed,
        Err(err) if err.kind() == io::ErrorKind::NotFound => RemoveFileOutcome::NotFound,

        Err(err) => {
            emit_write_failure(&sanitize_io_reason(&err), path);
            RemoveFileOutcome::Failed
        }
    }
}

/// 若目标文件存在则删除，不存在视作成功；其他 I/O 失败发射诊断并返回 `false`。
pub(super) fn remove_file_with_status(path: &Path) -> bool {
    remove_file_with_outcome(path) != RemoveFileOutcome::Failed
}

/// 安全清理指定目录内的 `.json` 归档文件；返回 `(是否全部删净, 是否至少实际删除了 1 个已存在文件)`。
pub(super) fn remove_json_files_in_dir_with_outcome(dir: &Path) -> (bool, bool) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return (true, false),

        Err(err) => {
            emit_write_failure(&sanitize_io_reason(&err), dir);
            return (false, false);
        }
    };

    let mut all_ok = true;
    let mut did_remove_any = false;

    for entry in entries {
        let Ok(entry) = entry else {
            all_ok = false;
            continue;
        };

        let path = entry.path();

        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            match remove_file_with_outcome(&path) {
                RemoveFileOutcome::Removed => {
                    did_remove_any = true;
                }

                RemoveFileOutcome::NotFound => {}

                RemoveFileOutcome::Failed => {
                    all_ok = false;
                }
            }
        }
    }

    (all_ok, did_remove_any)
}

/// 在取消挂起清理时按 `.migration-pending.json` 的三态读取结果校准内存旧源屏蔽状态：
/// 读到 `Missing` / `Loaded` 时清零 `migration_pending_unreadable` 并按磁盘覆盖校准；
/// 读到 `Unreadable` 时置位 `migration_pending_unreadable = true`，完整保留内存既有屏蔽集合与挂起增量。
fn apply_migration_pending_load_on_cancel_locked(
    guard: &mut FilePersistenceState,
    disk_load: MigrationPendingDiskLoad,
    preserved_suppressed_buckets: &BTreeSet<StorageBucket>,
) {
    match disk_load {
        MigrationPendingDiskLoad::Missing => {
            guard.migration_pending_unreadable = false;
            apply_migration_pending_calibration_on_cancel_locked(
                guard,
                MigrationPendingState::default(),
                preserved_suppressed_buckets,
            );
        }

        MigrationPendingDiskLoad::Loaded(disk_state) => {
            guard.migration_pending_unreadable = false;
            apply_migration_pending_calibration_on_cancel_locked(
                guard,
                disk_state,
                preserved_suppressed_buckets,
            );
        }

        MigrationPendingDiskLoad::Unreadable(_) => {
            guard.migration_pending_unreadable = true;
            guard
                .suppressed_legacy_buckets
                .extend(preserved_suppressed_buckets.iter().copied());
            apply_pending_migration_ops_on_cancel_locked(guard);
        }
    }
}

/// 在已持有状态锁的前提下，将从磁盘重读的 `.migration-pending.json` 与保留的已删分桶及挂起增量合并回内存。
fn apply_migration_pending_calibration_on_cancel_locked(
    guard: &mut FilePersistenceState,
    disk_state: MigrationPendingState,
    preserved_suppressed_buckets: &BTreeSet<StorageBucket>,
) {
    guard.suppressed_legacy_keys = disk_state.suppressed_legacy_keys;
    guard.suppressed_disk_bases = disk_state.suppressed_disk_bases;
    guard.legacy_settings_suppressed = disk_state.legacy_settings_suppressed;
    guard.suppressed_legacy_buckets = disk_state.suppressed_legacy_buckets;
    guard
        .suppressed_legacy_buckets
        .extend(preserved_suppressed_buckets.iter().copied());

    apply_pending_migration_ops_on_cancel_locked(guard);
}

/// 在取消挂起清理后，将内存挂起的 `.migration-pending.json` 增量叠加到既有内存屏蔽视图上。
fn apply_pending_migration_ops_on_cancel_locked(guard: &mut FilePersistenceState) {
    for op in guard.pending_migration_ops.clone() {
        match op {
            PendingMigrationOp::SuppressKey { key, disk_base } => {
                guard.suppressed_legacy_keys.insert(key.clone());
                guard.suppressed_disk_bases.insert(key, disk_base);
            }

            PendingMigrationOp::UnsuppressKey(key) => {
                let target_bucket = StorageBucket::for_key(&key);
                let has_value_or_write = guard
                    .buckets
                    .get(&target_bucket)
                    .is_some_and(|entries| entries.contains_key(&key))
                    || key_has_pending_non_remove_write(guard, target_bucket, &key);

                if has_value_or_write {
                    guard.suppressed_legacy_keys.remove(&key);
                    guard.suppressed_disk_bases.remove(&key);
                }
            }

            PendingMigrationOp::SuppressLegacySettings => {
                guard.legacy_settings_suppressed = true;
            }

            PendingMigrationOp::SuppressLegacyBucket(bucket) => {
                guard.suppressed_legacy_buckets.insert(bucket);
            }
        }
    }

    guard.bump_migration_epoch();
}
