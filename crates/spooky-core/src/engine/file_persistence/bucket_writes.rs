//! 目录锁内分桶写事务、单分桶挂起队列冲刷与 `flush_pending_writes_outcome` 实现。

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use crate::engine::credentials::PullRequestAssociations;
use crate::engine::hosting_accounts::HostingAccountsEngine;
use crate::engine::ports::{
    DataMutationDecision, DataPairMutationDecision, DataUpdateStatus, DictionaryUpdateStatus,
    PersistenceDisposition, RawDataEntry, StructuredMutationDecision,
};

use super::clear::{
    has_conflicted_pending_clear, mark_clear_partially_completed_locked, remove_file_with_status,
};
use super::migration::{is_legacy_fallback_allowed_for, record_pending_suppress_key};
use super::pending_replay::{
    CollectionOp, CollectionOpResult, DictUpdateKind, append_pending_structured_ops,
    apply_collection_op_to_map, commit_bucket_replay_success, evaluate_association_mutator_for_map,
    evaluate_data_mutator_for_map, evaluate_data_pair_mutator_for_map,
    evaluate_structured_mutator_for_map, execute_collection_op_pending_locked,
    execute_dictionary_update_pending_locked, mark_structured_conflicts_on_write_failure,
    prune_pending_disk_bases, queue_monotonic_max_date_pending_locked,
    queue_write_value_pending_locked, read_legacy_collection_value,
    record_dictionary_diff_pending_ops, record_locked_remove_failure, record_pending_collection_op,
    record_pending_write_with_disk_base, remove_object_pending_locked,
    remove_pending_collection_ops_for_key, remove_pending_structured_ops_for_key,
    replay_pending_collection_ops_for_bucket, replay_pending_writes_for_bucket,
    set_pending_disk_base, try_update_data_pair_pending_locked, try_update_data_pending_locked,
    try_update_pull_request_association_pending_locked, try_update_structured_data_pending_locked,
};
use super::snapshot::{
    LegacyAccountPreload, emit_protected_write_skipped, emit_write_failure,
    load_bucket_from_disk_with_stamp, read_file_stamp, write_bucket_entries,
};
use super::structured_replay::{PendingStructuredQueue, StructuredBucketReplayPlan};
use super::wire::{MemoryValue, StorageBucket, sanitize_io_reason, with_storage_dir_lock};
use super::{
    BucketDiskLoad, BucketFlushResult, BucketReplayStaging, CachedBucketStamp, ClearBucketOutcome,
    DeferredUnchangedSettlement, FilePersistence, FilePersistenceState, PendingArchiveClear,
    PendingClearBaseline, PendingClearEvaluation, PendingMigrationOp, PendingWriteOp,
    PersistenceFlushOutcome,
};

impl FilePersistence {
    /// 主动在目录锁内补偿冲刷不在待决策清理集合中的普通键值、集合与结构化队列待写项，
    /// 严禁越权执行未经用户确认的挂起分桶清理、归档清理、迁移标记写出或全量清空收尾，
    /// 并在释放全部锁之后通知存活的分桶结算观察者同步内存快照。
    pub fn flush_pending_writes_outcome(&self) -> PersistenceFlushOutcome {
        let legacy_accounts =
            self.preload_legacy_hosting_accounts_unlocked(StorageBucket::HostingAccounts);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");
            let mut settled_buckets = BTreeSet::new();

            // 仅在分桶冲刷前同步他例迁移完成态；`.migration-pending.json` 增量待分桶全部冲刷后再统一落盘。
            let _ = self.adopt_completed_migration_if_ready_locked(&mut guard);

            let mut all_ok = true;

            for bucket in StorageBucket::ALL {
                // 处于待决策挂起清理态的分桶只能经 `retry_pending_clears` 或 `cancel_pending_clears` 处置。
                if guard.pending_bucket_clears.contains_key(&bucket) {
                    continue;
                }

                let needs_flush = guard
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

                if needs_flush {
                    let flush_res = self.flush_single_bucket_pending_locked(
                        &mut guard,
                        bucket,
                        false,
                        legacy_accounts.as_ref(),
                    );

                    if flush_res.settled {
                        settled_buckets.insert(bucket);
                    }

                    if !flush_res.ok {
                        all_ok = false;
                    }
                }
            }

            if guard.completed_migration_version == 0 && !guard.pending_migration_ops.is_empty() {
                self.flush_pending_migration_ops_locked(&mut guard);

                if !guard.pending_migration_ops.is_empty() {
                    all_ok = false;
                }
            }

            let any_conflicted = guard.pending_bucket_clears.values().any(|clear| {
                matches!(
                    clear.baseline,
                    PendingClearBaseline::Conflicted | PendingClearBaseline::Unverifiable
                ) || clear
                    .pre_clear_pending
                    .pending_structured_ops
                    .values()
                    .any(|queue| queue.has_conflict)
            }) || matches!(
                guard.pending_archive_clear,
                Some(PendingArchiveClear::Conflicted | PendingArchiveClear::Unverifiable)
            ) || matches!(
                guard.pending_host_alias_migrations_clear,
                Some(PendingClearBaseline::Conflicted | PendingClearBaseline::Unverifiable)
            ) || guard
                .pending_structured_ops
                .values()
                .any(|map| map.values().any(|queue| queue.has_conflict));

            if any_conflicted {
                return (PersistenceFlushOutcome::Conflicted, settled_buckets);
            }

            // 只要仍存在待决策挂起清理，绝不得返回 `Succeeded`。
            if guard.has_any_pending_clear() {
                return (PersistenceFlushOutcome::TransientFailure, settled_buckets);
            }

            let fully_clean = all_ok
                && guard.pending_writes.values().all(BTreeMap::is_empty)
                && guard
                    .pending_collection_ops
                    .values()
                    .all(BTreeMap::is_empty)
                && guard
                    .pending_structured_ops
                    .values()
                    .all(|map| map.values().all(PendingStructuredQueue::is_empty))
                && guard.pending_migration_ops.is_empty();

            if fully_clean {
                guard.pending_reset_partially_completed = false;
                guard.pending_clear_all_partially_completed = false;
                (PersistenceFlushOutcome::Succeeded, settled_buckets)
            } else {
                (PersistenceFlushOutcome::TransientFailure, settled_buckets)
            }
        });

        match locked {
            Ok((outcome, settled_buckets)) => {
                self.notify_settlement_observers(&settled_buckets);
                outcome
            }

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), &self.application_support_dir);
                PersistenceFlushOutcome::TransientFailure
            }
        }
    }

    /// 主动在目录锁内补偿冲刷全部挂起分桶清空、归档清空、键值、集合与结构化队列写入以及迁移屏蔽状态；全部清净返回 `true`。
    pub fn flush_pending_writes(&self) -> bool {
        self.flush_pending_writes_outcome() == PersistenceFlushOutcome::Succeeded
    }

    /// 尝试补偿冲刷单个分桶的整键挂起写操作、细粒度集合增量与结构化队列；
    /// 仅当 `allow_clear = true`（唯有 `retry_pending_clears` 授权传入）时才允许核对并执行分桶延迟清理。
    pub(super) fn flush_single_bucket_pending_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        allow_clear: bool,
        legacy_accounts: Option<&LegacyAccountPreload>,
    ) -> BucketFlushResult {
        if !allow_clear && guard.pending_bucket_clears.contains_key(&bucket) {
            return BucketFlushResult {
                ok: false,
                modified_disk: false,
                settled: false,
                deferred_unchanged: None,
            };
        }

        let path = self.bucket_path_ref(bucket);
        let clear_eval = if allow_clear {
            self.evaluate_pending_bucket_clear_locked(guard, bucket)
        } else {
            PendingClearEvaluation::NoPendingClear
        };

        // 经用户确认授权的清理（且阶段 1 已核对磁盘未偏离基准）：直接清空该分桶并丢弃等待决策期间针对旧对象排队的待写项，
        // 绝不把等待期操作重放到清空后的空表上制造虚假冲突；若磁盘删除失败则完整保留队列以便取消恢复。
        match clear_eval {
            PendingClearEvaluation::BaselineMatched => {
                let clear_outcome = self.clear_bucket_on_disk_for_clear_all_locked(guard, bucket);

                return match clear_outcome {
                    ClearBucketOutcome::Removed | ClearBucketOutcome::PreservedModified => {
                        mark_clear_partially_completed_locked(
                            guard,
                            !bucket.is_user_data() && !guard.legacy_all_suppressed,
                            bucket,
                        );

                        if guard.completed_migration_version == 0 {
                            guard.suppressed_legacy_buckets.insert(bucket);
                        }

                        clear_bucket_pending_after_authorized_clear(guard, bucket);

                        BucketFlushResult {
                            ok: true,
                            modified_disk: true,
                            settled: true,
                            deferred_unchanged: None,
                        }
                    }

                    ClearBucketOutcome::NotFound => {
                        // 磁盘未发生实际改动时保留内存视图与挂起队列，交由调用方在全部目标均收敛成功后再统一结算，
                        // 确保后续步骤失败后继续操作或取消时内存视图与队列保持完全一致。
                        BucketFlushResult {
                            ok: true,
                            modified_disk: false,
                            settled: false,
                            deferred_unchanged: Some(DeferredUnchangedSettlement::NotFound),
                        }
                    }

                    ClearBucketOutcome::PreservedUnchanged { entries, stamp } => {
                        // 磁盘墓碑未发生实际改动时保留内存视图与挂起队列，交由调用方在全部目标收敛成功后再统一结算。
                        BucketFlushResult {
                            ok: true,
                            modified_disk: false,
                            settled: false,
                            deferred_unchanged: Some(DeferredUnchangedSettlement::Preserved {
                                entries,
                                stamp,
                            }),
                        }
                    }

                    ClearBucketOutcome::Failed => BucketFlushResult {
                        ok: false,
                        modified_disk: false,
                        settled: false,
                        deferred_unchanged: None,
                    },
                };
            }

            PendingClearEvaluation::Conflicted => {
                self.sync_bucket_after_clear_conflict_locked(guard, bucket);

                return BucketFlushResult {
                    ok: false,
                    modified_disk: false,
                    settled: true,
                    deferred_unchanged: None,
                };
            }

            PendingClearEvaluation::NoPendingClear => {}
        }

        if !bucket_has_pending_queues(guard, bucket) {
            return BucketFlushResult {
                ok: true,
                modified_disk: false,
                settled: false,
                deferred_unchanged: None,
            };
        }

        let (disk_load, verified_stamp) = load_bucket_from_disk_with_stamp(path);

        let mut entries = match disk_load {
            BucketDiskLoad::Missing => {
                guard.unreadable_buckets.remove(&bucket);
                BTreeMap::new()
            }

            BucketDiskLoad::Loaded(loaded) => {
                guard.unreadable_buckets.remove(&bucket);
                loaded
            }

            BucketDiskLoad::Unreadable(reason) => {
                guard.unreadable_buckets.insert(bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                emit_protected_write_skipped(&reason, path);

                return BucketFlushResult {
                    ok: false,
                    modified_disk: false,
                    settled: false,
                    deferred_unchanged: None,
                };
            }
        };

        let write_replay =
            replay_pending_writes_for_bucket(&mut entries, guard.pending_writes.get_mut(&bucket));
        self.discard_and_reconcile_conflicted_removes_locked(
            guard,
            bucket,
            &write_replay.conflicted_remove_keys,
            Some(&entries),
        );
        let (applied_collections, removed_by_collections) =
            replay_pending_collection_ops_for_bucket(
                &mut entries,
                guard.pending_collection_ops.get_mut(&bucket),
            );
        let structured_plan = self.plan_structured_ops_replay_for_bucket_locked(
            guard,
            bucket,
            &mut entries,
            legacy_accounts,
        );
        let needs_sync = write_replay.applied || applied_collections || structured_plan.applied;

        if !needs_sync {
            let any_structured_conflict = structured_plan.any_conflict;
            commit_bucket_replay_success(guard, bucket, false, structured_plan);

            if entries.is_empty() {
                guard.buckets.remove(&bucket);
            } else {
                guard.buckets.insert(bucket, entries);
            }

            guard.set_bucket_stamp(bucket, verified_stamp);
            guard.bump_bucket_epoch(bucket);
            self.settle_bucket_migration_ops_after_replay_locked(
                guard,
                bucket,
                write_replay
                    .removed_keys
                    .into_iter()
                    .chain(removed_by_collections),
            );

            return BucketFlushResult {
                ok: !any_structured_conflict && !has_conflicted_pending_clear(guard, bucket),
                modified_disk: false,
                settled: true,
                deferred_unchanged: None,
            };
        }

        let write_ok = if entries.is_empty() {
            if remove_file_with_status(path) {
                guard.buckets.remove(&bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                true
            } else {
                guard.buckets.remove(&bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                false
            }
        } else if let Err(reason) = write_bucket_entries(path, &entries) {
            emit_write_failure(&reason, path);
            guard.buckets.insert(bucket, entries);
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
            false
        } else {
            guard.buckets.insert(bucket, entries);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            true
        };

        if write_ok {
            let any_structured_conflict = structured_plan.any_conflict;
            commit_bucket_replay_success(guard, bucket, false, structured_plan);
            guard.bump_bucket_epoch(bucket);
            self.settle_bucket_migration_ops_after_replay_locked(
                guard,
                bucket,
                write_replay
                    .removed_keys
                    .into_iter()
                    .chain(removed_by_collections),
            );

            BucketFlushResult {
                ok: !any_structured_conflict && !has_conflicted_pending_clear(guard, bucket),
                modified_disk: true,
                settled: true,
                deferred_unchanged: None,
            }
        } else {
            mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
            prune_pending_disk_bases(guard, bucket);
            guard.bump_bucket_epoch(bucket);

            BucketFlushResult {
                ok: false,
                modified_disk: false,
                settled: false,
                deferred_unchanged: None,
            }
        }
    }

    /// 写入单条键值：在跨实例目录锁内重读磁盘分桶并合并后原子落盘；
    /// 若目标分桶正处于待决策挂起清理态，绝不改写磁盘，改为入队等待清理决策结束。
    pub(super) fn write_value(&self, key: &str, value: MemoryValue) -> PersistenceDisposition {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path_ref(bucket);
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);
        let mut pending_value = Some(value);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let value = pending_value.take().expect("pending value must be present");
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

            if guard.pending_bucket_clears.contains_key(&bucket) {
                queue_write_value_pending_locked(&mut guard, bucket, key, value);
                return (PersistenceDisposition::QueuedPending, false);
            }

            let had_pending = bucket_has_pending_queues(&guard, bucket);

            match self.load_bucket_for_write_locked(bucket).0 {
                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    guard
                        .buckets
                        .entry(bucket)
                        .or_default()
                        .insert(key.to_owned(), value);
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                    guard.bump_bucket_epoch(bucket);
                    emit_protected_write_skipped(&reason, path);
                    (PersistenceDisposition::Unchanged, false)
                }

                BucketDiskLoad::Missing => {
                    let disposition = self.write_value_loaded_locked(
                        &mut guard,
                        bucket,
                        path,
                        key,
                        value,
                        None,
                        legacy_accounts.as_ref(),
                    );
                    let settled = had_pending && disposition == PersistenceDisposition::Persisted;
                    (disposition, settled)
                }

                BucketDiskLoad::Loaded(disk_entries) => {
                    let disposition = self.write_value_loaded_locked(
                        &mut guard,
                        bucket,
                        path,
                        key,
                        value,
                        Some(disk_entries),
                        legacy_accounts.as_ref(),
                    );
                    let settled = had_pending && disposition == PersistenceDisposition::Persisted;
                    (disposition, settled)
                }
            }
        });

        match locked {
            Ok((disposition, settled_pending)) => {
                if settled_pending {
                    self.notify_settlement_observers(&BTreeSet::from([bucket]));
                }

                disposition
            }

            Err(err) => {
                let value = pending_value
                    .take()
                    .expect("pending value unused when dir lock fails");
                let mut guard = self.state.lock().expect("file persistence lock poisoned");
                queue_write_value_pending_locked(&mut guard, bucket, key, value);
                emit_write_failure(&sanitize_io_reason(&err), path);
                PersistenceDisposition::QueuedPending
            }
        }
    }

    /// 在持锁且读取到目标分桶快照后合并挂起写入并原子落盘 `write_value`。
    #[expect(
        clippy::too_many_arguments,
        reason = "持锁写入需传递分桶上下文、键值、磁盘快照与可选旧源托管账号预读"
    )]
    pub(super) fn write_value_loaded_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        value: MemoryValue,
        disk_entries: Option<BTreeMap<String, MemoryValue>>,
        legacy_accounts: Option<&LegacyAccountPreload>,
    ) -> PersistenceDisposition {
        guard.unreadable_buckets.remove(&bucket);

        let disk_base = disk_entries
            .as_ref()
            .and_then(|entries| entries.get(key))
            .cloned();
        let mut merged = disk_entries.unwrap_or_default();

        let write_replay =
            replay_pending_writes_for_bucket(&mut merged, guard.pending_writes.get_mut(&bucket));
        self.discard_and_reconcile_conflicted_removes_locked(
            guard,
            bucket,
            &write_replay.conflicted_remove_keys,
            Some(&merged),
        );
        let (_, removed_by_collections) = replay_pending_collection_ops_for_bucket(
            &mut merged,
            guard.pending_collection_ops.get_mut(&bucket),
        );
        let structured_plan = self.plan_structured_ops_replay_for_bucket_locked(
            guard,
            bucket,
            &mut merged,
            legacy_accounts,
        );
        merged.insert(key.to_owned(), value.clone());

        let disposition = if let Err(reason) = write_bucket_entries(path, &merged) {
            emit_write_failure(&reason, path);
            mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
            set_pending_disk_base(
                &mut guard.pending_disk_bases,
                bucket,
                key,
                disk_base.clone(),
            );
            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
            remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
            record_pending_write_with_disk_base(
                &mut guard.pending_writes,
                bucket,
                key,
                disk_base,
                PendingWriteOp::Set(value),
            );
            prune_pending_disk_bases(guard, bucket);
            guard.buckets.insert(bucket, merged);
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
            PersistenceDisposition::QueuedPending
        } else {
            commit_bucket_replay_success(guard, bucket, true, structured_plan);
            remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            guard.buckets.insert(bucket, merged);
            self.settle_bucket_migration_ops_after_replay_locked(
                guard,
                bucket,
                write_replay
                    .removed_keys
                    .into_iter()
                    .chain(removed_by_collections),
            );
            PersistenceDisposition::Persisted
        };

        guard.bump_bucket_epoch(bucket);
        self.maybe_unsuppress_key_locked(guard, key);
        disposition
    }

    /// 执行细粒度集合 / 字典单项原子更新：在目录锁内合并重放并原地更新，异常或类型冲突时受保护不覆盖，失败时记录子项级补偿增量。
    pub(super) fn execute_collection_op(&self, key: &str, op: CollectionOp) -> CollectionOpResult {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path(bucket);
        let legacy_value = self.load_legacy_collection_value_unlocked(bucket, key, |port| {
            read_legacy_collection_value(port, key, &op)
        });
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);
        let mut pending_op = Some(op);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let op = pending_op.take().expect("collection op must be present");

            self.execute_collection_op_locked(
                bucket,
                &path,
                key,
                op,
                legacy_value.as_ref(),
                legacy_accounts.as_ref(),
            )
        });

        match locked {
            Ok((result, settled_pending)) => {
                if settled_pending {
                    self.notify_settlement_observers(&BTreeSet::from([bucket]));
                }

                result
            }

            Err(err) => {
                let op = pending_op
                    .take()
                    .expect("collection op unused when dir lock fails");

                self.execute_collection_op_unlocked_fallback(
                    bucket,
                    &path,
                    key,
                    op,
                    legacy_value,
                    &err,
                )
            }
        }
    }

    /// 在目录锁内加载并重放分桶后应用单个集合增量操作；目标分桶处于待决策挂起清理态时直接入队不改盘。
    pub(super) fn execute_collection_op_locked(
        &self,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        op: CollectionOp,
        legacy_value: Option<&MemoryValue>,
        legacy_accounts: Option<&LegacyAccountPreload>,
    ) -> (CollectionOpResult, bool) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        if guard.pending_bucket_clears.contains_key(&bucket) {
            return (
                execute_collection_op_pending_locked(
                    &mut guard,
                    bucket,
                    path,
                    key,
                    op,
                    legacy_value.cloned(),
                    None,
                ),
                false,
            );
        }

        let had_pending = bucket_has_pending_queues(&guard, bucket);
        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);

        let Some(BucketReplayStaging {
            mut entries,
            verified_stamp,
            raw_disk_entry,
            replayed,
            removed_keys,
            structured_plan,
        }) = self.load_bucket_and_replay_for_data_locked(
            &mut guard,
            bucket,
            key,
            path,
            legacy_accounts,
        )
        else {
            return (CollectionOpResult::default(), false);
        };

        let injected_legacy_fallback = if !entries.contains_key(key)
            && fallback_allowed
            && let Some(fallback_val) = legacy_value
        {
            entries.insert(key.to_owned(), fallback_val.clone());
            true
        } else {
            false
        };

        if let Some(existing) = entries.get(key)
            && !op.is_compatible_with(existing)
        {
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
            emit_protected_write_skipped("incompatible_value_type", path);
            return (CollectionOpResult::default(), false);
        }

        let outcome = apply_collection_op_to_map(&mut entries, key, &op);

        if !outcome.changed {
            if injected_legacy_fallback {
                entries.remove(key);
            }

            let settled = if replayed {
                self.persist_replayed_only_locked(
                    &mut guard,
                    bucket,
                    path,
                    entries,
                    removed_keys,
                    structured_plan,
                )
            } else if had_pending {
                commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                if entries.is_empty() {
                    guard.buckets.remove(&bucket);
                } else {
                    guard.buckets.insert(bucket, entries);
                }

                guard.set_bucket_stamp(bucket, verified_stamp);
                guard.bump_bucket_epoch(bucket);
                self.settle_bucket_migration_ops_after_replay_locked(
                    &mut guard,
                    bucket,
                    removed_keys,
                );
                true
            } else {
                false
            };

            return (outcome.result, had_pending && settled);
        }

        let write_ok = self.commit_collection_outcome_locked(
            &mut guard,
            bucket,
            path,
            key,
            &op,
            entries,
            raw_disk_entry,
            outcome.whole_key_removed,
            removed_keys,
            structured_plan,
        );

        (outcome.result, had_pending && write_ok)
    }

    /// 将锁内计算完毕的集合变更落盘，并在落盘失败时以真实磁盘基线登记整键或子项挂起缓冲；落盘成功返回 `true`。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_collection_outcome_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        op: &CollectionOp,
        entries: BTreeMap<String, MemoryValue>,
        raw_disk_entry: Option<MemoryValue>,
        whole_key_removed: bool,
        removed_keys: Vec<String>,
        structured_plan: StructuredBucketReplayPlan,
    ) -> bool {
        let write_ok = if entries.is_empty() {
            if remove_file_with_status(path) {
                guard.buckets.remove(&bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                true
            } else {
                guard.buckets.remove(&bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                false
            }
        } else if let Err(reason) = write_bucket_entries(path, &entries) {
            emit_write_failure(&reason, path);
            guard.buckets.insert(bucket, entries);
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
            false
        } else {
            guard.buckets.insert(bucket, entries);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            true
        };

        guard.bump_bucket_epoch(bucket);

        if write_ok {
            commit_bucket_replay_success(guard, bucket, true, structured_plan);
            self.settle_bucket_migration_ops_after_replay_locked(guard, bucket, removed_keys);

            if guard.completed_migration_version == 0 {
                if whole_key_removed {
                    let _ = self.mutate_migration_pending_locked(
                        guard,
                        Some(PendingMigrationOp::SuppressKey {
                            key: key.to_owned(),
                            disk_base: None,
                        }),
                        None,
                        false,
                    );
                } else {
                    self.maybe_unsuppress_key_locked(guard, key);
                }
            }

            return true;
        }

        // 写盘失败：先用真实读取到的 `raw_disk_entry` 刷新未落盘基线，再登记补偿操作。
        mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
        set_pending_disk_base(
            &mut guard.pending_disk_bases,
            bucket,
            key,
            raw_disk_entry.clone(),
        );

        if whole_key_removed {
            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
            record_pending_write_with_disk_base(
                &mut guard.pending_writes,
                bucket,
                key,
                raw_disk_entry.clone(),
                PendingWriteOp::Remove,
            );
            prune_pending_disk_bases(guard, bucket);

            if guard.completed_migration_version == 0 {
                let _ = self.mutate_migration_pending_locked(
                    guard,
                    Some(PendingMigrationOp::SuppressKey {
                        key: key.to_owned(),
                        disk_base: raw_disk_entry.as_ref().map(MemoryValue::to_persisted),
                    }),
                    None,
                    false,
                );
            }
        } else {
            record_pending_collection_op(
                &mut guard.pending_collection_ops,
                bucket,
                key,
                raw_disk_entry.as_ref(),
                op,
                true,
            );
            prune_pending_disk_bases(guard, bucket);

            if guard.completed_migration_version == 0 {
                self.maybe_unsuppress_key_locked(guard, key);
            }
        }

        false
    }

    /// 目录锁获取失败时在内存中更新集合状态，并基于未污染的原始磁盘基线登记挂起补偿操作。
    pub(super) fn execute_collection_op_unlocked_fallback(
        &self,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        op: CollectionOp,
        legacy_value: Option<MemoryValue>,
        lock_err: &io::Error,
    ) -> CollectionOpResult {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        execute_collection_op_pending_locked(
            &mut guard,
            bucket,
            path,
            key,
            op,
            legacy_value,
            Some(lock_err),
        )
    }

    /// 在目录锁内原子重映射整张强类型字典并返回精确处置状态（供主机别名改名等跨键事务使用）。
    /// 当 `allow_pending_queue` 为 `false` 时，锁阻塞、分桶处于待决策清理态或写盘失败绝不改写内存也不入普通待写队列。
    pub(super) fn execute_dictionary_update_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mut updater: DictUpdateKind<'_>,
    ) -> DictionaryUpdateStatus {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path(bucket);
        let legacy_value = self.load_legacy_collection_value_unlocked(bucket, key, |port| {
            updater.read_legacy(port, key)
        });
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            self.execute_dictionary_update_locked(
                bucket,
                &path,
                key,
                allow_pending_queue,
                &mut updater,
                legacy_value.as_ref(),
                legacy_accounts.as_ref(),
            )
        });

        match locked {
            Ok((status, settled_pending)) => {
                if settled_pending {
                    self.notify_settlement_observers(&BTreeSet::from([bucket]));
                }

                status
            }

            Err(err) => {
                if !allow_pending_queue {
                    emit_write_failure(&sanitize_io_reason(&err), &path);
                    return DictionaryUpdateStatus::QueuedPending;
                }

                self.execute_dictionary_update_unlocked_fallback(
                    bucket,
                    &path,
                    key,
                    &mut updater,
                    legacy_value.as_ref(),
                    &err,
                )
            }
        }
    }

    /// 在目录锁内重放分桶后执行整张字典重映射并写回磁盘；目标分桶处于待决策挂起清理态时绝不改盘。
    /// 当 `allow_pending_queue` 为 `false` 时，遇挂起清理态或写盘失败直接返回 `QueuedPending`，不改内存也不写入普通待写队列。
    /// 返回 `(字典更新处置状态, 是否顺带结算了既有挂起队列)`。
    #[expect(
        clippy::too_many_arguments,
        reason = "字典重映射需同时传递分桶上下文、队列许可、旧源值与可选旧源托管账号预读"
    )]
    pub(super) fn execute_dictionary_update_locked(
        &self,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        allow_pending_queue: bool,
        updater: &mut DictUpdateKind<'_>,
        legacy_value: Option<&MemoryValue>,
        legacy_accounts: Option<&LegacyAccountPreload>,
    ) -> (DictionaryUpdateStatus, bool) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        if guard.pending_bucket_clears.contains_key(&bucket) {
            if !allow_pending_queue {
                return (DictionaryUpdateStatus::QueuedPending, false);
            }

            let status = execute_dictionary_update_pending_locked(
                &mut guard,
                bucket,
                path,
                key,
                updater,
                legacy_value,
                None,
            );
            return (status, false);
        }

        let had_pending = bucket_has_pending_queues(&guard, bucket);
        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);

        let Some(BucketReplayStaging {
            mut entries,
            verified_stamp,
            raw_disk_entry,
            replayed,
            removed_keys,
            structured_plan,
        }) = self.load_bucket_and_replay_for_data_locked(
            &mut guard,
            bucket,
            key,
            path,
            legacy_accounts,
        )
        else {
            return (DictionaryUpdateStatus::Protected, false);
        };

        let current_val = entries
            .get(key)
            .or(if fallback_allowed { legacy_value } else { None });

        let Some(val_ref) = current_val else {
            let settled = if replayed {
                self.persist_replayed_only_locked(
                    &mut guard,
                    bucket,
                    path,
                    entries,
                    removed_keys,
                    structured_plan,
                )
            } else if had_pending {
                commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                if entries.is_empty() {
                    guard.buckets.remove(&bucket);
                } else {
                    guard.buckets.insert(bucket, entries);
                }

                guard.set_bucket_stamp(bucket, verified_stamp);
                guard.bump_bucket_epoch(bucket);
                self.settle_bucket_migration_ops_after_replay_locked(
                    &mut guard,
                    bucket,
                    removed_keys,
                );
                true
            } else {
                false
            };

            return (DictionaryUpdateStatus::Unchanged, had_pending && settled);
        };

        if !updater.is_compatible(val_ref) {
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
            emit_protected_write_skipped("incompatible_value_type", path);
            return (DictionaryUpdateStatus::Protected, false);
        }

        let Some(next_val) = updater.apply(val_ref) else {
            let (status, settled) = if replayed {
                let wrote = self.persist_replayed_only_locked(
                    &mut guard,
                    bucket,
                    path,
                    entries,
                    removed_keys,
                    structured_plan,
                );
                let status = if wrote {
                    DictionaryUpdateStatus::Persisted
                } else {
                    DictionaryUpdateStatus::QueuedPending
                };
                (status, wrote)
            } else if had_pending {
                commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                if entries.is_empty() {
                    guard.buckets.remove(&bucket);
                } else {
                    guard.buckets.insert(bucket, entries);
                }

                guard.set_bucket_stamp(bucket, verified_stamp);
                guard.bump_bucket_epoch(bucket);
                self.settle_bucket_migration_ops_after_replay_locked(
                    &mut guard,
                    bucket,
                    removed_keys,
                );
                (DictionaryUpdateStatus::Unchanged, true)
            } else {
                (DictionaryUpdateStatus::Unchanged, false)
            };

            return (status, had_pending && settled);
        };

        let before_val = val_ref.clone();
        entries.insert(key.to_owned(), next_val.clone());

        let write_ok = if let Err(reason) = write_bucket_entries(path, &entries) {
            emit_write_failure(&reason, path);
            mark_structured_conflicts_on_write_failure(&mut guard, bucket, &structured_plan);
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);

            if allow_pending_queue {
                set_pending_disk_base(
                    &mut guard.pending_disk_bases,
                    bucket,
                    key,
                    raw_disk_entry.clone(),
                );

                let has_whole_key_pending = guard
                    .pending_writes
                    .get(&bucket)
                    .is_some_and(|map| map.contains_key(key));

                if has_whole_key_pending {
                    remove_pending_collection_ops_for_key(
                        &mut guard.pending_collection_ops,
                        bucket,
                        key,
                    );
                    record_pending_write_with_disk_base(
                        &mut guard.pending_writes,
                        bucket,
                        key,
                        raw_disk_entry,
                        PendingWriteOp::Set(next_val),
                    );
                } else {
                    // 按条目差分记录挂起集合增量，避免后续重放用整张旧字典覆盖并发新增的无关仓库记录。
                    let base_for_diff = raw_disk_entry.as_ref().unwrap_or(&before_val);
                    record_dictionary_diff_pending_ops(
                        &mut guard.pending_collection_ops,
                        bucket,
                        key,
                        base_for_diff,
                        &next_val,
                        true,
                    );
                }

                prune_pending_disk_bases(&mut guard, bucket);
                guard.buckets.insert(bucket, entries);
            }

            false
        } else {
            commit_bucket_replay_success(&mut guard, bucket, true, structured_plan);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            guard.buckets.insert(bucket, entries);
            self.settle_bucket_migration_ops_after_replay_locked(&mut guard, bucket, removed_keys);
            true
        };

        if write_ok || allow_pending_queue {
            guard.bump_bucket_epoch(bucket);
            self.maybe_unsuppress_key_locked(&mut guard, key);
        }

        let status = if write_ok {
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::QueuedPending
        };

        (status, had_pending && write_ok)
    }

    /// 目录锁获取失败时在内存执行整张字典重映射，并复用未污染的原始磁盘基线登记待补偿增量。
    pub(super) fn execute_dictionary_update_unlocked_fallback(
        &self,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        updater: &mut DictUpdateKind<'_>,
        legacy_value: Option<&MemoryValue>,
        lock_err: &io::Error,
    ) -> DictionaryUpdateStatus {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        execute_dictionary_update_pending_locked(
            &mut guard,
            bucket,
            path,
            key,
            updater,
            legacy_value,
            Some(lock_err),
        )
    }

    /// 仅在重放了旧挂起操作后顺便落盘当前分桶状态（忽略写失败留待下次重试，绝不丢弃冲突项）；落盘成功返回 `true`。
    pub(super) fn persist_replayed_only_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        path: &Path,
        entries: BTreeMap<String, MemoryValue>,
        removed_keys: Vec<String>,
        structured_plan: StructuredBucketReplayPlan,
    ) -> bool {
        let persisted = if entries.is_empty() {
            if remove_file_with_status(path) {
                commit_bucket_replay_success(guard, bucket, true, structured_plan);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                guard.buckets.remove(&bucket);
                guard.bump_bucket_epoch(bucket);
                true
            } else {
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                guard.buckets.remove(&bucket);
                prune_pending_disk_bases(guard, bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                guard.bump_bucket_epoch(bucket);
                false
            }
        } else if write_bucket_entries(path, &entries).is_ok() {
            commit_bucket_replay_success(guard, bucket, true, structured_plan);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            guard.buckets.insert(bucket, entries);
            guard.bump_bucket_epoch(bucket);
            true
        } else {
            mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
            guard.buckets.insert(bucket, entries);
            prune_pending_disk_bases(guard, bucket);
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
            guard.bump_bucket_epoch(bucket);
            false
        };

        if persisted {
            self.settle_bucket_migration_ops_after_replay_locked(guard, bucket, removed_keys);
        }

        persisted
    }

    /// 持锁遇到分桶不可读时，仅在内存删除并保留迁移屏蔽记录，保护磁盘原文件不被覆盖。
    pub(super) fn remove_object_unreadable_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
        reason: &str,
    ) {
        guard.unreadable_buckets.insert(bucket);
        guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);

        if guard.completed_migration_version == 0 {
            record_pending_suppress_key(guard, bucket, key);
        }

        if let Some(entries) = guard.buckets.get_mut(&bucket) {
            entries.remove(key);

            if entries.is_empty() {
                guard.buckets.remove(&bucket);
            }
        }

        guard.bump_bucket_epoch(bucket);
        emit_protected_write_skipped(reason, path);
    }

    /// 持锁确认磁盘分桶缺失时，重放挂起变更并删除目标键，必要时落盘或登记失败补偿；落盘或同步成功返回 `true`。
    pub(super) fn remove_object_missing_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
        clear_matched: bool,
        legacy_accounts: Option<&LegacyAccountPreload>,
    ) -> bool {
        guard.unreadable_buckets.remove(&bucket);

        let mut merged = BTreeMap::new();
        let write_replay =
            replay_pending_writes_for_bucket(&mut merged, guard.pending_writes.get_mut(&bucket));
        self.discard_and_reconcile_conflicted_removes_locked(
            guard,
            bucket,
            &write_replay.conflicted_remove_keys,
            Some(&merged),
        );
        let (rc, removed_by_collections) = replay_pending_collection_ops_for_bucket(
            &mut merged,
            guard.pending_collection_ops.get_mut(&bucket),
        );
        let structured_plan = self.plan_structured_ops_replay_for_bucket_locked(
            guard,
            bucket,
            &mut merged,
            legacy_accounts,
        );
        let removed = merged.remove(key).is_some();
        let needs_sync =
            write_replay.applied || rc || structured_plan.applied || removed || clear_matched;

        let settled = if merged.is_empty() {
            let ok = if !needs_sync || remove_file_with_status(path) {
                commit_bucket_replay_success(guard, bucket, needs_sync, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                true
            } else {
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                record_locked_remove_failure(guard, bucket, key, None);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                false
            };

            guard.buckets.remove(&bucket);
            ok
        } else {
            let ok = if let Err(reason) = write_bucket_entries(path, &merged) {
                emit_write_failure(&reason, path);
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                record_locked_remove_failure(guard, bucket, key, None);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                false
            } else {
                commit_bucket_replay_success(guard, bucket, true, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                guard.set_bucket_stamp(
                    bucket,
                    CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                );
                true
            };

            guard.buckets.insert(bucket, merged);
            ok
        };

        guard.bump_bucket_epoch(bucket);

        if settled {
            self.settle_bucket_migration_ops_after_replay_locked(
                guard,
                bucket,
                write_replay
                    .removed_keys
                    .into_iter()
                    .chain(removed_by_collections),
            );
        }

        if guard.completed_migration_version == 0 {
            let _ = self.mutate_migration_pending_locked(
                guard,
                Some(PendingMigrationOp::SuppressKey {
                    key: key.to_owned(),
                    disk_base: None,
                }),
                None,
                false,
            );
        }

        settled
    }

    /// 持锁加载既有磁盘分桶后，重放挂起变更并删除目标键，随后按需写盘、删空文件或登记补偿；成功返回 `true`。
    #[expect(
        clippy::too_many_arguments,
        reason = "持锁删除键需传递分桶上下文、磁盘条目、文件指纹与可选旧源托管账号预读"
    )]
    pub(super) fn remove_object_loaded_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
        mut disk_entries: BTreeMap<String, MemoryValue>,
        verified_stamp: CachedBucketStamp,
        legacy_accounts: Option<&LegacyAccountPreload>,
    ) -> bool {
        guard.unreadable_buckets.remove(&bucket);

        let disk_base = disk_entries.get(key).cloned();
        let write_replay = replay_pending_writes_for_bucket(
            &mut disk_entries,
            guard.pending_writes.get_mut(&bucket),
        );
        self.discard_and_reconcile_conflicted_removes_locked(
            guard,
            bucket,
            &write_replay.conflicted_remove_keys,
            Some(&disk_entries),
        );
        let (rc, removed_by_collections) = replay_pending_collection_ops_for_bucket(
            &mut disk_entries,
            guard.pending_collection_ops.get_mut(&bucket),
        );
        let structured_plan = self.plan_structured_ops_replay_for_bucket_locked(
            guard,
            bucket,
            &mut disk_entries,
            legacy_accounts,
        );
        let removed_value = disk_entries.remove(key);
        let needs_disk_sync =
            write_replay.applied || rc || structured_plan.applied || removed_value.is_some();

        let disk_cleared = if disk_entries.is_empty() {
            guard.buckets.remove(&bucket);

            if !needs_disk_sync || remove_file_with_status(path) {
                commit_bucket_replay_success(guard, bucket, needs_disk_sync, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );

                if needs_disk_sync {
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                } else {
                    guard.set_bucket_stamp(bucket, verified_stamp);
                }

                true
            } else {
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                record_locked_remove_failure(guard, bucket, key, disk_base.clone());
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                false
            }
        } else {
            let ok = if !needs_disk_sync {
                commit_bucket_replay_success(guard, bucket, false, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                guard.set_bucket_stamp(bucket, verified_stamp);
                true
            } else if let Err(reason) = write_bucket_entries(path, &disk_entries) {
                emit_write_failure(&reason, path);
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                record_locked_remove_failure(guard, bucket, key, disk_base.clone());
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                false
            } else {
                commit_bucket_replay_success(guard, bucket, true, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                guard.set_bucket_stamp(
                    bucket,
                    CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                );
                true
            };

            guard.buckets.insert(bucket, disk_entries);
            ok
        };

        guard.bump_bucket_epoch(bucket);

        if disk_cleared {
            self.settle_bucket_migration_ops_after_replay_locked(
                guard,
                bucket,
                write_replay
                    .removed_keys
                    .into_iter()
                    .chain(removed_by_collections),
            );
        }

        if guard.completed_migration_version == 0 {
            let recorded_base = if disk_cleared {
                None
            } else {
                disk_base.as_ref().map(MemoryValue::to_persisted)
            };

            let _ = self.mutate_migration_pending_locked(
                guard,
                Some(PendingMigrationOp::SuppressKey {
                    key: key.to_owned(),
                    disk_base: recorded_base,
                }),
                None,
                false,
            );
        }

        disk_cleared
    }

    /// 目录锁获取失败时，先锁定原始磁盘基线，再把删除意图与旧源屏蔽记录入本地挂起队列。
    pub(super) fn remove_object_unlocked_fallback(&self, bucket: StorageBucket, key: &str) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");
        remove_object_pending_locked(&mut guard, bucket, key);
    }

    /// 持有目录锁后读取并重放分桶，调用双键 `mutator` 并在单次原子落盘内同时提交两项同分桶键变更；
    /// 目标分桶处于待决策挂起清理态时绝不改盘。
    #[expect(
        clippy::too_many_arguments,
        reason = "同分桶双键原子更新需同时传递主键、辅助键、分桶上下文、旧源回退与事务标志"
    )]
    pub(super) fn try_update_data_pair_locked(
        &self,
        primary_key: &str,
        secondary_key: &str,
        bucket: StorageBucket,
        path: &Path,
        transactional: bool,
        primary_legacy: Option<&[u8]>,
        secondary_legacy: Option<&[u8]>,
        legacy_accounts: Option<&LegacyAccountPreload>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> DataPairMutationDecision,
    ) -> (DataUpdateStatus, bool) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        if guard.pending_bucket_clears.contains_key(&bucket) {
            let status = try_update_data_pair_pending_locked(
                &guard,
                primary_key,
                secondary_key,
                bucket,
                path,
                transactional,
                primary_legacy,
                secondary_legacy,
                mutator,
            );
            return (status, false);
        }

        let had_pending = bucket_has_pending_queues(&guard, bucket);
        let primary_fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, primary_key);
        let secondary_fallback_allowed =
            is_legacy_fallback_allowed_for(&guard, bucket, secondary_key);

        let Some(BucketReplayStaging {
            mut entries,
            verified_stamp,
            raw_disk_entry: _,
            replayed,
            removed_keys,
            structured_plan,
        }) = self.load_bucket_and_replay_for_data_locked(
            &mut guard,
            bucket,
            primary_key,
            path,
            legacy_accounts,
        )
        else {
            let _ = mutator(RawDataEntry::Unusable, RawDataEntry::Unusable);
            return (DataUpdateStatus::Protected, false);
        };

        let decision = evaluate_data_pair_mutator_for_map(
            &entries,
            primary_key,
            secondary_key,
            primary_fallback_allowed,
            secondary_fallback_allowed,
            primary_legacy,
            secondary_legacy,
            mutator,
        );

        match decision {
            DataPairMutationDecision::ProtectCorrupted => {
                let settled = if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        removed_keys,
                        structured_plan,
                    )
                } else {
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                    false
                };

                (DataUpdateStatus::Protected, had_pending && settled)
            }

            DataPairMutationDecision::Unchanged => {
                let settled = if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        removed_keys,
                        structured_plan,
                    )
                } else {
                    commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                    if entries.is_empty() {
                        guard.buckets.remove(&bucket);
                    } else {
                        guard.buckets.insert(bucket, entries);
                    }

                    guard.set_bucket_stamp(bucket, verified_stamp);
                    guard.bump_bucket_epoch(bucket);
                    self.settle_bucket_migration_ops_after_replay_locked(
                        &mut guard,
                        bucket,
                        removed_keys,
                    );
                    had_pending
                };

                (DataUpdateStatus::Unchanged, had_pending && settled)
            }

            DataPairMutationDecision::Write { primary, secondary } => {
                let primary_written = primary.is_some();
                let secondary_written = secondary.is_some();

                match primary {
                    Some(bytes) => {
                        entries.insert(primary_key.to_owned(), MemoryValue::from_raw_data(bytes));
                    }

                    None => {
                        entries.remove(primary_key);
                    }
                }

                match secondary {
                    Some(bytes) => {
                        entries.insert(secondary_key.to_owned(), MemoryValue::from_raw_data(bytes));
                    }

                    None => {
                        entries.remove(secondary_key);
                    }
                }

                let write_ok = if entries.is_empty() {
                    remove_file_with_status(path)
                } else if let Err(reason) = write_bucket_entries(path, &entries) {
                    emit_write_failure(&reason, path);
                    false
                } else {
                    true
                };

                if !write_ok {
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);

                    if !transactional {
                        if entries.is_empty() {
                            guard.buckets.remove(&bucket);
                        } else {
                            guard.buckets.insert(bucket, entries);
                        }

                        guard.bump_bucket_epoch(bucket);
                    }

                    return (DataUpdateStatus::WriteFailed, false);
                }

                commit_bucket_replay_success(&mut guard, bucket, true, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    primary_key,
                );
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    secondary_key,
                );

                if entries.is_empty() {
                    guard.buckets.remove(&bucket);
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                } else {
                    guard.set_bucket_stamp(
                        bucket,
                        CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                    );
                    guard.buckets.insert(bucket, entries);
                }

                guard.bump_bucket_epoch(bucket);
                self.settle_bucket_migration_ops_after_replay_locked(
                    &mut guard,
                    bucket,
                    removed_keys,
                );

                if primary_written {
                    self.maybe_unsuppress_key_locked(&mut guard, primary_key);
                }

                if secondary_written {
                    self.maybe_unsuppress_key_locked(&mut guard, secondary_key);
                }

                (DataUpdateStatus::Persisted, had_pending)
            }
        }
    }

    /// 目录锁失败时处理 `try_update_data_pair_with_settle`：事务型直接失败，防止部分提交。
    #[expect(
        clippy::too_many_arguments,
        reason = "目录锁失败回退路径需与持锁路径保持对称参数"
    )]
    pub(super) fn try_update_data_pair_unlocked_fallback(
        &self,
        primary_key: &str,
        secondary_key: &str,
        bucket: StorageBucket,
        path: &Path,
        transactional: bool,
        primary_legacy: Option<&[u8]>,
        secondary_legacy: Option<&[u8]>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> DataPairMutationDecision,
    ) -> DataUpdateStatus {
        let guard = self.state.lock().expect("file persistence lock poisoned");

        try_update_data_pair_pending_locked(
            &guard,
            primary_key,
            secondary_key,
            bucket,
            path,
            transactional,
            primary_legacy,
            secondary_legacy,
            mutator,
        )
    }

    /// 在目录锁内按单调不倒退语义写入日期值；磁盘已有更新时间戳时保持原值并返回 `Unchanged`，
    /// 目标分桶处于待决策挂起清理态或目录锁不可用时按 `PendingWriteOp::MaxDate` 入队以保证恢复重放绝不倒退。
    pub(super) fn write_monotonic_max_date(&self, key: &str, value: f64) -> PersistenceDisposition {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path_ref(bucket);
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

            if guard.pending_bucket_clears.contains_key(&bucket) {
                let disposition =
                    queue_monotonic_max_date_pending_locked(&mut guard, bucket, path, key, value);
                return (disposition, false);
            }

            let had_pending = bucket_has_pending_queues(&guard, bucket);

            let (disk_load, verified_stamp) = self.load_bucket_for_write_locked(bucket);

            let mut entries = match disk_load {
                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                    emit_protected_write_skipped(&reason, path);
                    return (PersistenceDisposition::Unchanged, false);
                }

                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);
                    BTreeMap::new()
                }

                BucketDiskLoad::Loaded(loaded) => {
                    guard.unreadable_buckets.remove(&bucket);
                    loaded
                }
            };

            let raw_disk_entry = entries.get(key).cloned();
            let write_replay = replay_pending_writes_for_bucket(
                &mut entries,
                guard.pending_writes.get_mut(&bucket),
            );
            self.discard_and_reconcile_conflicted_removes_locked(
                &mut guard,
                bucket,
                &write_replay.conflicted_remove_keys,
                Some(&entries),
            );
            let mut removed_keys = write_replay.removed_keys;
            let (rc, removed_by_collections) = replay_pending_collection_ops_for_bucket(
                &mut entries,
                guard.pending_collection_ops.get_mut(&bucket),
            );
            let structured_plan = self.plan_structured_ops_replay_for_bucket_locked(
                &mut guard,
                bucket,
                &mut entries,
                legacy_accounts.as_ref(),
            );
            removed_keys.extend(removed_by_collections);
            let replayed = write_replay.applied || rc || structured_plan.applied;

            if matches!(entries.get(key), Some(MemoryValue::Date(existing)) if *existing >= value) {
                let settled = if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        removed_keys,
                        structured_plan,
                    )
                } else {
                    commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                    if entries.is_empty() {
                        guard.buckets.remove(&bucket);
                    } else {
                        guard.buckets.insert(bucket, entries);
                    }

                    guard.set_bucket_stamp(bucket, verified_stamp);
                    guard.bump_bucket_epoch(bucket);
                    self.settle_bucket_migration_ops_after_replay_locked(
                        &mut guard,
                        bucket,
                        removed_keys,
                    );
                    had_pending
                };

                return (PersistenceDisposition::Unchanged, had_pending && settled);
            }

            entries.insert(key.to_owned(), MemoryValue::Date(value));

            if let Err(reason) = write_bucket_entries(path, &entries) {
                emit_write_failure(&reason, path);
                mark_structured_conflicts_on_write_failure(&mut guard, bucket, &structured_plan);
                set_pending_disk_base(
                    &mut guard.pending_disk_bases,
                    bucket,
                    key,
                    raw_disk_entry.clone(),
                );
                record_pending_write_with_disk_base(
                    &mut guard.pending_writes,
                    bucket,
                    key,
                    raw_disk_entry,
                    PendingWriteOp::MaxDate(value),
                );
                guard.buckets.insert(bucket, entries);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                guard.bump_bucket_epoch(bucket);
                self.maybe_unsuppress_key_locked(&mut guard, key);
                (PersistenceDisposition::QueuedPending, false)
            } else {
                commit_bucket_replay_success(&mut guard, bucket, true, structured_plan);
                guard.set_bucket_stamp(
                    bucket,
                    CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                );
                guard.buckets.insert(bucket, entries);
                guard.bump_bucket_epoch(bucket);
                self.settle_bucket_migration_ops_after_replay_locked(
                    &mut guard,
                    bucket,
                    removed_keys,
                );
                self.maybe_unsuppress_key_locked(&mut guard, key);
                (PersistenceDisposition::Persisted, had_pending)
            }
        });

        match locked {
            Ok((disposition, settled_pending)) => {
                if settled_pending {
                    self.notify_settlement_observers(&BTreeSet::from([bucket]));
                }

                disposition
            }

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), path);

                let mut guard = self.state.lock().expect("file persistence lock poisoned");
                queue_monotonic_max_date_pending_locked(&mut guard, bucket, path, key, value)
            }
        }
    }

    /// 持有目录锁后读取并重放分桶，调用 `mutator` 并把决策结果写回磁盘或非事务挂起队列；
    /// 目标分桶处于待决策挂起清理态时绝不改盘，按有效基线视图入队。
    #[expect(
        clippy::too_many_arguments,
        reason = "持锁数据更新需传递分桶上下文、事务标志、旧源字节与可选旧源托管账号预读"
    )]
    pub(super) fn try_update_data_locked(
        &self,
        key: &str,
        bucket: StorageBucket,
        path: &Path,
        transactional: bool,
        legacy_bytes: Option<&[u8]>,
        legacy_accounts: Option<&LegacyAccountPreload>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
    ) -> (DataUpdateStatus, bool) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        if guard.pending_bucket_clears.contains_key(&bucket) {
            let status = try_update_data_pending_locked(
                &mut guard,
                key,
                bucket,
                path,
                transactional,
                legacy_bytes,
                mutator,
            );
            return (status, false);
        }

        let had_pending = bucket_has_pending_queues(&guard, bucket);
        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let Some(BucketReplayStaging {
            entries,
            verified_stamp,
            raw_disk_entry,
            replayed,
            removed_keys,
            structured_plan,
        }) = self.load_bucket_and_replay_for_data_locked(
            &mut guard,
            bucket,
            key,
            path,
            legacy_accounts,
        )
        else {
            let _ = mutator(RawDataEntry::Unusable);
            return (DataUpdateStatus::Protected, false);
        };

        let decision =
            evaluate_data_mutator_for_map(&entries, key, fallback_allowed, legacy_bytes, mutator);

        match decision {
            DataMutationDecision::ProtectCorrupted => {
                if matches!(
                    entries.get(key),
                    Some(value) if !matches!(value, MemoryValue::Data { .. })
                ) {
                    emit_protected_write_skipped("incompatible_value_type", path);
                }

                let settled = if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        removed_keys,
                        structured_plan,
                    )
                } else {
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                    false
                };

                (DataUpdateStatus::Protected, had_pending && settled)
            }

            DataMutationDecision::Unchanged => {
                let settled = if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        removed_keys,
                        structured_plan,
                    )
                } else {
                    commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                    if entries.is_empty() {
                        guard.buckets.remove(&bucket);
                    } else {
                        guard.buckets.insert(bucket, entries);
                    }

                    guard.set_bucket_stamp(bucket, verified_stamp);
                    guard.bump_bucket_epoch(bucket);
                    self.settle_bucket_migration_ops_after_replay_locked(
                        &mut guard,
                        bucket,
                        removed_keys,
                    );
                    had_pending
                };

                (DataUpdateStatus::Unchanged, had_pending && settled)
            }

            DataMutationDecision::Write(next_bytes) => {
                let status = self.commit_data_update_write_locked(
                    &mut guard,
                    bucket,
                    key,
                    path,
                    transactional,
                    entries,
                    raw_disk_entry,
                    next_bytes,
                    removed_keys,
                    structured_plan,
                );
                let settled = had_pending && status == DataUpdateStatus::Persisted;
                (status, settled)
            }
        }
    }

    /// 持有目录锁后读取并重放分桶，执行结构化业务集合更新并在写盘失败时按 `allow_pending_queue` 决定是否入队；
    /// 目标分桶处于待决策挂起清理态时绝不改盘，基于清理前有效视图排队等待清理决策。
    #[expect(
        clippy::too_many_arguments,
        reason = "持锁结构化更新需传递分桶上下文、队列许可、旧源字节与可选旧源托管账号预读"
    )]
    pub(super) fn try_update_structured_data_locked(
        &self,
        key: &str,
        bucket: StorageBucket,
        path: &Path,
        allow_pending_queue: bool,
        legacy_bytes: Option<&[u8]>,
        legacy_accounts: Option<&LegacyAccountPreload>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> (DataUpdateStatus, bool) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        if guard.pending_bucket_clears.contains_key(&bucket) {
            let status = try_update_structured_data_pending_locked(
                &mut guard,
                key,
                bucket,
                path,
                allow_pending_queue,
                legacy_bytes,
                mutator,
            );
            return (status, false);
        }

        let had_pending = bucket_has_pending_queues(&guard, bucket);
        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let Some(BucketReplayStaging {
            mut entries,
            verified_stamp,
            raw_disk_entry: _,
            replayed,
            removed_keys,
            structured_plan,
        }) = self.load_bucket_and_replay_for_data_locked(
            &mut guard,
            bucket,
            key,
            path,
            legacy_accounts,
        )
        else {
            let _ = mutator(RawDataEntry::Unusable);
            return (DataUpdateStatus::Protected, false);
        };

        // 目标键存在未能自动合并的离线重放冲突：先将非冲突重放项与最新磁盘快照同步到内存，再返回 `Conflict`。
        if structured_plan.conflicted_keys.contains(key) {
            let settled = if replayed {
                self.persist_replayed_only_locked(
                    &mut guard,
                    bucket,
                    path,
                    entries,
                    removed_keys,
                    structured_plan,
                )
            } else {
                commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                if entries.is_empty() {
                    guard.buckets.remove(&bucket);
                } else {
                    guard.buckets.insert(bucket, entries);
                }

                guard.set_bucket_stamp(bucket, verified_stamp);
                guard.bump_bucket_epoch(bucket);
                self.settle_bucket_migration_ops_after_replay_locked(
                    &mut guard,
                    bucket,
                    removed_keys,
                );
                had_pending
            };

            return (DataUpdateStatus::Conflict, had_pending && settled);
        }

        let decision = evaluate_structured_mutator_for_map(
            &entries,
            key,
            fallback_allowed,
            legacy_bytes,
            mutator,
        );

        match decision {
            StructuredMutationDecision::ProtectCorrupted => {
                if matches!(
                    entries.get(key),
                    Some(value) if !matches!(value, MemoryValue::Data { .. })
                ) {
                    emit_protected_write_skipped("incompatible_value_type", path);
                }

                let settled = if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        removed_keys,
                        structured_plan,
                    )
                } else {
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                    false
                };

                (DataUpdateStatus::Protected, had_pending && settled)
            }

            StructuredMutationDecision::Unchanged => {
                let settled = if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        removed_keys,
                        structured_plan,
                    )
                } else {
                    commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                    if entries.is_empty() {
                        guard.buckets.remove(&bucket);
                    } else {
                        guard.buckets.insert(bucket, entries);
                    }

                    guard.set_bucket_stamp(bucket, verified_stamp);
                    guard.bump_bucket_epoch(bucket);
                    self.settle_bucket_migration_ops_after_replay_locked(
                        &mut guard,
                        bucket,
                        removed_keys,
                    );
                    had_pending
                };

                if replayed && !settled {
                    (DataUpdateStatus::WriteFailed, false)
                } else {
                    (DataUpdateStatus::Unchanged, had_pending && settled)
                }
            }

            StructuredMutationDecision::Write { bytes, ops } => {
                let next_val = MemoryValue::from_raw_data(bytes);
                entries.insert(key.to_owned(), next_val);

                if let Err(reason) = write_bucket_entries(path, &entries) {
                    emit_write_failure(&reason, path);
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);

                    if allow_pending_queue {
                        remove_pending_collection_ops_for_key(
                            &mut guard.pending_collection_ops,
                            bucket,
                            key,
                        );

                        if let Some(pending_writes) = guard.pending_writes.get_mut(&bucket) {
                            pending_writes.remove(key);

                            if pending_writes.is_empty() {
                                guard.pending_writes.remove(&bucket);
                            }
                        }

                        append_pending_structured_ops(
                            &mut guard.pending_structured_ops,
                            bucket,
                            key,
                            ops,
                        );
                        prune_pending_disk_bases(&mut guard, bucket);
                        guard.buckets.insert(bucket, entries);
                        guard.bump_bucket_epoch(bucket);
                        self.maybe_unsuppress_key_locked(&mut guard, key);
                    }

                    (DataUpdateStatus::WriteFailed, false)
                } else {
                    commit_bucket_replay_success(&mut guard, bucket, true, structured_plan);
                    guard.set_bucket_stamp(
                        bucket,
                        CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                    );
                    guard.buckets.insert(bucket, entries);
                    guard.bump_bucket_epoch(bucket);
                    self.settle_bucket_migration_ops_after_replay_locked(
                        &mut guard,
                        bucket,
                        removed_keys,
                    );
                    self.maybe_unsuppress_key_locked(&mut guard, key);
                    (DataUpdateStatus::Persisted, had_pending)
                }
            }
        }
    }

    /// 持锁加载非待清理目标分桶并重放本桶挂起写操作、细粒度集合增量与结构化队列；分桶不可读时标记保护状态并返回 `None`。
    pub(super) fn load_bucket_and_replay_for_data_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
        legacy_accounts: Option<&LegacyAccountPreload>,
    ) -> Option<BucketReplayStaging> {
        let (disk_load, verified_stamp) = self.load_bucket_for_write_locked(bucket);

        match disk_load {
            BucketDiskLoad::Unreadable(reason) => {
                guard.unreadable_buckets.insert(bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                emit_protected_write_skipped(&reason, path);
                None
            }

            BucketDiskLoad::Missing => {
                guard.unreadable_buckets.remove(&bucket);

                let mut merged = BTreeMap::new();
                let write_replay = replay_pending_writes_for_bucket(
                    &mut merged,
                    guard.pending_writes.get_mut(&bucket),
                );
                self.discard_and_reconcile_conflicted_removes_locked(
                    guard,
                    bucket,
                    &write_replay.conflicted_remove_keys,
                    Some(&merged),
                );
                let mut removed_keys = write_replay.removed_keys;
                let (rc, removed_by_collections) = replay_pending_collection_ops_for_bucket(
                    &mut merged,
                    guard.pending_collection_ops.get_mut(&bucket),
                );
                let plan = self.plan_structured_ops_replay_for_bucket_locked(
                    guard,
                    bucket,
                    &mut merged,
                    legacy_accounts,
                );
                removed_keys.extend(removed_by_collections);
                let did_replay = write_replay.applied || rc || plan.applied;

                Some(BucketReplayStaging {
                    entries: merged,
                    verified_stamp,
                    raw_disk_entry: None,
                    replayed: did_replay,
                    removed_keys,
                    structured_plan: plan,
                })
            }

            BucketDiskLoad::Loaded(mut loaded) => {
                guard.unreadable_buckets.remove(&bucket);

                let raw_entry = loaded.get(key).cloned();
                let write_replay = replay_pending_writes_for_bucket(
                    &mut loaded,
                    guard.pending_writes.get_mut(&bucket),
                );
                self.discard_and_reconcile_conflicted_removes_locked(
                    guard,
                    bucket,
                    &write_replay.conflicted_remove_keys,
                    Some(&loaded),
                );
                let mut removed_keys = write_replay.removed_keys;
                let (rc, removed_by_collections) = replay_pending_collection_ops_for_bucket(
                    &mut loaded,
                    guard.pending_collection_ops.get_mut(&bucket),
                );
                let plan = self.plan_structured_ops_replay_for_bucket_locked(
                    guard,
                    bucket,
                    &mut loaded,
                    legacy_accounts,
                );
                removed_keys.extend(removed_by_collections);
                let did_replay = write_replay.applied || rc || plan.applied;

                Some(BucketReplayStaging {
                    entries: loaded,
                    verified_stamp,
                    raw_disk_entry: raw_entry,
                    replayed: did_replay,
                    removed_keys,
                    structured_plan: plan,
                })
            }
        }
    }

    /// 将 `try_update_data` 产出的字节更新原子写入分桶文件；写盘失败时视事务标记记录挂起写操作。
    #[expect(
        clippy::too_many_arguments,
        reason = "持锁写入阶段需同时传递分桶上下文、事务标志、原始磁盘基线与结构化重放计划"
    )]
    pub(super) fn commit_data_update_write_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
        transactional: bool,
        mut entries: BTreeMap<String, MemoryValue>,
        raw_disk_entry: Option<MemoryValue>,
        next_bytes: Vec<u8>,
        removed_keys: Vec<String>,
        structured_plan: StructuredBucketReplayPlan,
    ) -> DataUpdateStatus {
        let next_val = MemoryValue::from_raw_data(next_bytes);

        entries.insert(key.to_owned(), next_val.clone());

        if let Err(reason) = write_bucket_entries(path, &entries) {
            emit_write_failure(&reason, path);
            mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);

            if !transactional {
                set_pending_disk_base(
                    &mut guard.pending_disk_bases,
                    bucket,
                    key,
                    raw_disk_entry.clone(),
                );
                remove_pending_collection_ops_for_key(
                    &mut guard.pending_collection_ops,
                    bucket,
                    key,
                );
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                record_pending_write_with_disk_base(
                    &mut guard.pending_writes,
                    bucket,
                    key,
                    raw_disk_entry,
                    PendingWriteOp::Set(next_val),
                );
                prune_pending_disk_bases(guard, bucket);
                guard.buckets.insert(bucket, entries);
                guard.bump_bucket_epoch(bucket);
                self.maybe_unsuppress_key_locked(guard, key);
            }

            DataUpdateStatus::WriteFailed
        } else {
            commit_bucket_replay_success(guard, bucket, true, structured_plan);
            remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            guard.buckets.insert(bucket, entries);
            guard.bump_bucket_epoch(bucket);
            self.settle_bucket_migration_ops_after_replay_locked(guard, bucket, removed_keys);
            self.maybe_unsuppress_key_locked(guard, key);
            DataUpdateStatus::Persisted
        }
    }

    /// 目录锁失败时处理 `try_update_data`：事务型直接失败，非事务型在内存分支记录挂起写操作。
    pub(super) fn try_update_data_unlocked_fallback(
        &self,
        key: &str,
        bucket: StorageBucket,
        path: &Path,
        transactional: bool,
        legacy_bytes: Option<&[u8]>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
    ) -> DataUpdateStatus {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        try_update_data_pending_locked(
            &mut guard,
            key,
            bucket,
            path,
            transactional,
            legacy_bytes,
            mutator,
        )
    }

    /// 目录锁失败时处理 `try_update_structured_data`：`allow_pending_queue = false` 时直接失败不改内存不入队，
    /// 否则保护损坏数据并将有效变更按结构化操作入队等待重放。
    pub(super) fn try_update_structured_data_unlocked_fallback(
        &self,
        key: &str,
        bucket: StorageBucket,
        path: &Path,
        allow_pending_queue: bool,
        legacy_bytes: Option<&[u8]>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        try_update_structured_data_pending_locked(
            &mut guard,
            key,
            bucket,
            path,
            allow_pending_queue,
            legacy_bytes,
            mutator,
        )
    }

    /// 持有目录锁后按 `remote_url` 粒度更新 `hostingAssociations`，同时传入同分桶已重放的 `hostingAccounts` 视图，
    /// 隔离其他远端的离线重放冲突，并在携带最新基准确认提交时取代当前 `remote_url` 的旧冲突待写项。
    #[expect(
        clippy::too_many_arguments,
        reason = "持锁更新远端关联需传递目标远端、取代标志、分桶路径与同分桶双键旧源兜底"
    )]
    pub(super) fn try_update_pull_request_association_locked(
        &self,
        remote_url: &str,
        supersede_remote_conflict: bool,
        bucket: StorageBucket,
        path: &Path,
        legacy_assoc: Option<&[u8]>,
        legacy_accounts: Option<&LegacyAccountPreload>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> (DataUpdateStatus, bool) {
        let key = PullRequestAssociations::KEY;
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        if guard.pending_bucket_clears.contains_key(&bucket) {
            let status = try_update_pull_request_association_pending_locked(
                self,
                &mut guard,
                remote_url,
                supersede_remote_conflict,
                bucket,
                path,
                legacy_assoc,
                legacy_accounts,
                mutator,
            );
            return (status, false);
        }

        let had_pending = bucket_has_pending_queues(&guard, bucket);
        let assoc_fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);

        let Some(BucketReplayStaging {
            mut entries,
            verified_stamp,
            raw_disk_entry: _,
            replayed,
            removed_keys,
            mut structured_plan,
        }) = self.load_bucket_and_replay_for_data_locked(
            &mut guard,
            bucket,
            key,
            path,
            legacy_accounts,
        )
        else {
            let _ = mutator(RawDataEntry::Unusable, RawDataEntry::Unusable);
            return (DataUpdateStatus::Protected, false);
        };

        let remote_is_conflicted = structured_plan
            .remaining_queues
            .get(key)
            .is_some_and(|queue| queue.has_conflict_for_remote(remote_url));

        // 当前远端存在未确认的离线重放冲突且调用方未携带基准取代：同步非冲突重放项与最新磁盘快照并返回 `Conflict`。
        if remote_is_conflicted && !supersede_remote_conflict {
            let settled = if replayed {
                self.persist_replayed_only_locked(
                    &mut guard,
                    bucket,
                    path,
                    entries,
                    removed_keys,
                    structured_plan,
                )
            } else {
                commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                if entries.is_empty() {
                    guard.buckets.remove(&bucket);
                } else {
                    guard.buckets.insert(bucket, entries);
                }

                guard.set_bucket_stamp(bucket, verified_stamp);
                guard.bump_bucket_epoch(bucket);
                self.settle_bucket_migration_ops_after_replay_locked(
                    &mut guard,
                    bucket,
                    removed_keys,
                );
                had_pending
            };

            return (DataUpdateStatus::Conflict, had_pending && settled);
        }

        let accounts_entry = self.resolve_effective_hosting_accounts_entry_locked(
            &mut guard,
            &entries,
            false,
            legacy_accounts,
        );

        let decision = evaluate_association_mutator_for_map(
            &entries,
            assoc_fallback_allowed,
            legacy_assoc,
            accounts_entry,
            mutator,
        );

        match decision {
            StructuredMutationDecision::ProtectCorrupted => {
                if matches!(
                    entries.get(key),
                    Some(value) if !matches!(value, MemoryValue::Data { .. })
                ) || matches!(
                    entries.get(HostingAccountsEngine::KEY),
                    Some(value) if !matches!(value, MemoryValue::Data { .. })
                ) {
                    emit_protected_write_skipped("incompatible_value_type", path);
                }

                let settled = if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        removed_keys,
                        structured_plan,
                    )
                } else {
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                    false
                };

                (DataUpdateStatus::Protected, had_pending && settled)
            }

            StructuredMutationDecision::Unchanged => {
                let settled = if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        removed_keys,
                        structured_plan,
                    )
                } else {
                    commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                    if entries.is_empty() {
                        guard.buckets.remove(&bucket);
                    } else {
                        guard.buckets.insert(bucket, entries);
                    }

                    guard.set_bucket_stamp(bucket, verified_stamp);
                    guard.bump_bucket_epoch(bucket);
                    self.settle_bucket_migration_ops_after_replay_locked(
                        &mut guard,
                        bucket,
                        removed_keys,
                    );
                    had_pending
                };

                let status = if remote_is_conflicted {
                    DataUpdateStatus::Conflict
                } else {
                    DataUpdateStatus::Unchanged
                };

                (status, had_pending && settled)
            }

            StructuredMutationDecision::Write { bytes, ops } => {
                let next_val = MemoryValue::from_raw_data(bytes);
                entries.insert(key.to_owned(), next_val);

                if let Err(reason) = write_bucket_entries(path, &entries) {
                    emit_write_failure(&reason, path);
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);

                    remove_pending_collection_ops_for_key(
                        &mut guard.pending_collection_ops,
                        bucket,
                        key,
                    );

                    if let Some(pending_writes) = guard.pending_writes.get_mut(&bucket) {
                        pending_writes.remove(key);

                        if pending_writes.is_empty() {
                            guard.pending_writes.remove(&bucket);
                        }
                    }

                    if remote_is_conflicted
                        && let Some(bucket_queues) = guard.pending_structured_ops.get_mut(&bucket)
                        && let Some(queue) = bucket_queues.get_mut(key)
                    {
                        let _ = queue.remove_association_remote(remote_url);

                        if queue.is_empty() {
                            bucket_queues.remove(key);
                        }
                    }

                    append_pending_structured_ops(
                        &mut guard.pending_structured_ops,
                        bucket,
                        key,
                        ops,
                    );
                    prune_pending_disk_bases(&mut guard, bucket);
                    guard.buckets.insert(bucket, entries);
                    guard.bump_bucket_epoch(bucket);
                    self.maybe_unsuppress_key_locked(&mut guard, key);
                    (DataUpdateStatus::WriteFailed, false)
                } else {
                    // 新提交已按最新基准落盘，移除该 `remote_url` 的旧冲突待写项并保留其他远端队列。
                    if remote_is_conflicted
                        && let Some(queue) = structured_plan.remaining_queues.get_mut(key)
                    {
                        let _ = queue.remove_association_remote(remote_url);

                        if queue.is_empty() {
                            structured_plan.remaining_queues.remove(key);
                            structured_plan.conflicted_keys.remove(key);
                        } else if !queue.has_conflict {
                            structured_plan.conflicted_keys.remove(key);
                        }
                    }

                    commit_bucket_replay_success(&mut guard, bucket, true, structured_plan);
                    guard.set_bucket_stamp(
                        bucket,
                        CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                    );
                    guard.buckets.insert(bucket, entries);
                    guard.bump_bucket_epoch(bucket);
                    self.settle_bucket_migration_ops_after_replay_locked(
                        &mut guard,
                        bucket,
                        removed_keys,
                    );
                    self.maybe_unsuppress_key_locked(&mut guard, key);
                    (DataUpdateStatus::Persisted, had_pending)
                }
            }
        }
    }

    /// 目录锁失败时按 `remote_url` 粒度排队更新 `hostingAssociations`。
    #[expect(
        clippy::too_many_arguments,
        reason = "目录锁失败兜底需传递目标远端、取代标志、分桶路径与同分桶双键旧源兜底"
    )]
    pub(super) fn try_update_pull_request_association_unlocked_fallback(
        &self,
        remote_url: &str,
        supersede_remote_conflict: bool,
        bucket: StorageBucket,
        path: &Path,
        legacy_assoc: Option<&[u8]>,
        legacy_accounts: Option<&LegacyAccountPreload>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        try_update_pull_request_association_pending_locked(
            self,
            &mut guard,
            remote_url,
            supersede_remote_conflict,
            bucket,
            path,
            legacy_assoc,
            legacy_accounts,
            mutator,
        )
    }
}

/// 判断指定分桶是否存在尚未落盘的整键、细粒度集合或结构化业务待写队列。
pub(super) fn bucket_has_pending_queues(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
) -> bool {
    guard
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

/// 经用户授权且磁盘已成功完成清理后，清空该分桶的挂起清理意图、等待期累积的全部待写队列及同分桶键级迁移操作。
pub(super) fn clear_bucket_pending_after_authorized_clear(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
) {
    guard.pending_bucket_clears.remove(&bucket);
    guard.pending_writes.remove(&bucket);
    guard.pending_collection_ops.remove(&bucket);
    guard.pending_structured_ops.remove(&bucket);
    guard.pending_disk_bases.remove(&bucket);

    guard.pending_migration_ops.retain(|op| match op {
        PendingMigrationOp::SuppressKey { key, .. } | PendingMigrationOp::UnsuppressKey(key) => {
            StorageBucket::for_key(key) != bucket
        }

        PendingMigrationOp::SuppressLegacySettings
        | PendingMigrationOp::SuppressLegacyBucket(_) => true,
    });

    guard.bump_migration_epoch();
}
