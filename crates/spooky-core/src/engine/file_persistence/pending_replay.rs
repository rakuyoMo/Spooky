//! 待补偿整键写入、细粒度集合 / 字典增量差分、挂起期排队求值与离线重放提交。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::Path;

use crate::engine::credentials::PullRequestAssociations;
use crate::engine::hosting_accounts::HostingAccountsEngine;
use crate::engine::ports::{
    DataMutationDecision, DataPairMutationDecision, DataUpdateStatus, NestedDoubleMapMutator,
    NestedStringMapMutator, PersistenceDisposition, PersistencePort, RawDataEntry,
    StructuredCollectionOp, StructuredMutationDecision,
};

use super::clear::{clear_resolved_pending_bucket_clear, effective_entries_during_pending_clear};
use super::migration::{
    is_legacy_fallback_allowed_for, record_pending_suppress_key, record_pending_unsuppress_key,
};
use super::migrator::{filter_finite_double_map, filter_finite_nested_double_map};
use super::snapshot::{LegacyAccountPreload, emit_protected_write_skipped, emit_write_failure};
use super::structured_replay::{PendingStructuredQueue, StructuredBucketReplayPlan};
use super::wire::{MemoryValue, StorageBucket, sanitize_io_reason};
use super::{
    FilePersistence, FilePersistenceState, NestedDoublePendingEntries, NestedStringPendingEntries,
    PendingCollectionOps, PendingDoubleEntry, PendingWrite, PendingWriteOp,
};

/// 细粒度集合 / 字典单项原子操作请求描述。
pub(super) enum CollectionOp {
    /// 插入或移除 `StringArray` 成员。
    StringSetMember {
        /// 成员字符串。
        member: String,

        /// `true` 表示插入，`false` 表示移除。
        present: bool,
    },

    /// 更新或移除字符串字典中的单条记录。
    StringDictEntry {
        /// 子键名。
        entry_key: String,

        /// 新值；`None` 表示移除。
        value: Option<String>,
    },

    /// 原子取出字符串字典中的单条记录，字典取空时删除外层键。
    TakeStringDictEntry {
        /// 子键名。
        entry_key: String,
    },

    /// 更新或移除整数字典中的单条记录。
    IntegerDictEntry {
        /// 子键名。
        entry_key: String,

        /// 新值；`None` 表示移除。
        value: Option<i64>,
    },

    /// 更新或移除浮点数字典中的单条记录。
    DoubleDictEntry {
        /// 子键名。
        entry_key: String,

        /// 新值；`None` 表示移除。
        value: Option<f64>,

        /// `true` 时按单调不倒退语义仅在新值大于已有值时更新。
        monotonic_max: bool,
    },

    /// 更新或移除嵌套浮点数字典中的单条内层记录。
    NestedDoubleDictEntry {
        /// 外层键名。
        outer_key: String,

        /// 内层键名。
        inner_key: String,

        /// 新值；`None` 表示移除。
        value: Option<f64>,

        /// `true` 时按单调不倒退语义仅在新值大于已有值时更新。
        monotonic_max: bool,
    },

    /// 更新、移除或仅不存在时插入嵌套字符串字典中的单条记录。
    NestedStringDictEntry {
        /// 子键名。
        entry_key: String,

        /// 新值；`None` 表示移除。
        value: Option<BTreeMap<String, String>>,

        /// `true` 时仅在 `entry_key` 尚未存在时插入。
        only_if_absent: bool,
    },
}

impl CollectionOp {
    /// 检查目标 `MemoryValue` 变体是否与本次细粒度集合操作兼容。
    pub(super) fn is_compatible_with(&self, value: &MemoryValue) -> bool {
        match self {
            Self::StringSetMember { .. } => matches!(value, MemoryValue::StringArray(_)),
            Self::StringDictEntry { .. } | Self::TakeStringDictEntry { .. } => {
                matches!(value, MemoryValue::StringDictionary(_))
            }
            Self::IntegerDictEntry { .. } => matches!(value, MemoryValue::IntegerDictionary(_)),
            Self::DoubleDictEntry { .. } => matches!(value, MemoryValue::DoubleDictionary(_)),
            Self::NestedDoubleDictEntry { .. } => {
                matches!(value, MemoryValue::NestedDoubleDictionary(_))
            }
            Self::NestedStringDictEntry { .. } => {
                matches!(value, MemoryValue::NestedStringDictionary(_))
            }
        }
    }
}

/// 细粒度集合操作的返回值载荷。
#[derive(Default)]
pub(super) struct CollectionOpResult {
    /// `take_string_dictionary_entry` 取出的旧值。
    pub(super) taken_string: Option<String>,

    /// `insert_nested_string_dictionary_entry_if_absent` 是否实际完成插入。
    pub(super) inserted: bool,
}

/// 细粒度集合操作对分桶表的变更结果摘要。
pub(super) struct CollectionApplyOutcome {
    /// 返回给调用方的结果载荷。
    pub(super) result: CollectionOpResult,

    /// 分桶是否发生了实际持久化变更。
    pub(super) changed: bool,

    /// 本次操作是否导致整个外层 `key` 被移除。
    pub(super) whole_key_removed: bool,
}

/// 锁内整字典原子重映射的强类型分发包装。
pub(super) enum DictUpdateKind<'a> {
    /// 字符串字典重映射。
    String(&'a mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>),

    /// 整数字典重映射。
    Integer(&'a mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>),

    /// 浮点数字典重映射。
    Double(&'a mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>),

    /// 嵌套浮点数字典重映射。
    NestedDouble(NestedDoubleMapMutator<'a>),

    /// 嵌套字符串字典重映射。
    NestedString(NestedStringMapMutator<'a>),
}

impl DictUpdateKind<'_> {
    /// 在锁外从旧存储读取对应强类型字典。
    pub(super) fn read_legacy(
        &self,
        legacy: &dyn PersistencePort,
        key: &str,
    ) -> Option<MemoryValue> {
        match self {
            Self::String(_) => legacy
                .string_dictionary(key)
                .map(|map| MemoryValue::StringDictionary(map.into_iter().collect())),

            Self::Integer(_) => legacy
                .integer_dictionary(key)
                .map(|map| MemoryValue::IntegerDictionary(map.into_iter().collect())),

            Self::Double(_) => legacy
                .double_dictionary(key)
                .map(|map| MemoryValue::DoubleDictionary(filter_finite_double_map(map))),

            Self::NestedDouble(_) => legacy.nested_double_dictionary(key).map(|map| {
                MemoryValue::NestedDoubleDictionary(filter_finite_nested_double_map(map))
            }),

            Self::NestedString(_) => legacy.nested_string_dictionary(key).map(|map| {
                MemoryValue::NestedStringDictionary(
                    map.into_iter()
                        .map(|(outer, inner)| (outer, inner.into_iter().collect()))
                        .collect(),
                )
            }),
        }
    }

    /// 检查当前内存或磁盘值是否与目标字典类型一致。
    pub(super) fn is_compatible(&self, value: &MemoryValue) -> bool {
        match self {
            Self::String(_) => matches!(value, MemoryValue::StringDictionary(_)),
            Self::Integer(_) => matches!(value, MemoryValue::IntegerDictionary(_)),
            Self::Double(_) => matches!(value, MemoryValue::DoubleDictionary(_)),
            Self::NestedDouble(_) => matches!(value, MemoryValue::NestedDoubleDictionary(_)),
            Self::NestedString(_) => matches!(value, MemoryValue::NestedStringDictionary(_)),
        }
    }

    /// 对兼容值执行重映射回调，返回新生成的 `MemoryValue`；未请求修改时返回 `None`。
    pub(super) fn apply(&mut self, value: &MemoryValue) -> Option<MemoryValue> {
        match (self, value) {
            (Self::String(mutator), MemoryValue::StringDictionary(map)) => {
                let input: HashMap<String, String> =
                    map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                mutator(input).map(|next| MemoryValue::StringDictionary(next.into_iter().collect()))
            }

            (Self::Integer(mutator), MemoryValue::IntegerDictionary(map)) => {
                let input: HashMap<String, i64> =
                    map.iter().map(|(k, v)| (k.clone(), *v)).collect();
                mutator(input)
                    .map(|next| MemoryValue::IntegerDictionary(next.into_iter().collect()))
            }

            (Self::Double(mutator), MemoryValue::DoubleDictionary(map)) => {
                let input: HashMap<String, f64> =
                    map.iter().map(|(k, v)| (k.clone(), *v)).collect();
                mutator(input)
                    .map(|next| MemoryValue::DoubleDictionary(filter_finite_double_map(next)))
            }

            (Self::NestedDouble(mutator), MemoryValue::NestedDoubleDictionary(map)) => {
                let input: HashMap<String, HashMap<String, f64>> = map
                    .iter()
                    .map(|(outer, inner)| {
                        (
                            outer.clone(),
                            inner.iter().map(|(k, v)| (k.clone(), *v)).collect(),
                        )
                    })
                    .collect();
                mutator(input).map(|next| {
                    MemoryValue::NestedDoubleDictionary(filter_finite_nested_double_map(next))
                })
            }

            (Self::NestedString(mutator), MemoryValue::NestedStringDictionary(map)) => {
                let input: HashMap<String, HashMap<String, String>> = map
                    .iter()
                    .map(|(outer, inner)| {
                        (
                            outer.clone(),
                            inner.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                        )
                    })
                    .collect();
                mutator(input).map(|next| {
                    MemoryValue::NestedStringDictionary(
                        next.into_iter()
                            .map(|(outer, inner)| (outer, inner.into_iter().collect()))
                            .collect(),
                    )
                })
            }

            _ => None,
        }
    }
}

/// 在不修改磁盘的情况下将单键写入登记到内存与挂起队列（用于目录锁阻塞或分桶待决策挂起清理期间）。
pub(super) fn queue_write_value_pending_locked(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
    value: MemoryValue,
) {
    let base_for_pending = resolve_pending_base(guard, bucket, key);
    remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
    remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
    record_pending_write_with_disk_base(
        &mut guard.pending_writes,
        bucket,
        key,
        base_for_pending,
        PendingWriteOp::Set(value.clone()),
    );

    guard
        .buckets
        .entry(bucket)
        .or_default()
        .insert(key.to_owned(), value);
    guard.bump_bucket_epoch(bucket);
    record_pending_unsuppress_key(guard, key);
}

/// 在不修改磁盘的情况下按单调递增语义将日期写入登记到内存与挂起队列。
pub(super) fn queue_monotonic_max_date_pending_locked(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    path: &Path,
    key: &str,
    value: f64,
) -> PersistenceDisposition {
    if guard.unreadable_buckets.contains(&bucket) {
        emit_protected_write_skipped("unreadable_bucket", path);
        return PersistenceDisposition::Unchanged;
    }

    let existing_mem = guard
        .buckets
        .get(&bucket)
        .and_then(|map| map.get(key))
        .and_then(|val| match val {
            MemoryValue::Date(ts) => Some(*ts),
            _ => None,
        });

    if existing_mem.is_some_and(|cur| cur >= value) {
        return PersistenceDisposition::Unchanged;
    }

    let base_for_pending = resolve_pending_base(guard, bucket, key);
    record_pending_write_with_disk_base(
        &mut guard.pending_writes,
        bucket,
        key,
        base_for_pending,
        PendingWriteOp::MaxDate(value),
    );
    guard
        .buckets
        .entry(bucket)
        .or_default()
        .insert(key.to_owned(), MemoryValue::Date(value));
    guard.bump_bucket_epoch(bucket);
    record_pending_unsuppress_key(guard, key);
    PersistenceDisposition::QueuedPending
}

/// 在不修改磁盘的情况下将删键意图与旧源屏蔽记录到内存与挂起队列。
pub(super) fn remove_object_pending_locked(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) {
    // 必须先锁定未污染的原始磁盘基线，再记录待屏蔽与删除挂起项。
    let base_for_pending = resolve_pending_base(guard, bucket, key);

    if guard.completed_migration_version == 0 {
        record_pending_suppress_key(guard, bucket, key);
    }

    remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
    remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
    record_pending_write_with_disk_base(
        &mut guard.pending_writes,
        bucket,
        key,
        base_for_pending,
        PendingWriteOp::Remove,
    );

    if let Some(entries) = guard.buckets.get_mut(&bucket) {
        entries.remove(key);

        if entries.is_empty() {
            guard.buckets.remove(&bucket);
        }
    }

    guard.bump_bucket_epoch(bucket);
}

/// 在不修改磁盘的情况下将细粒度集合操作更新到内存并登记子项级挂起增量。
pub(super) fn execute_collection_op_pending_locked(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    path: &Path,
    key: &str,
    op: CollectionOp,
    legacy_value: Option<MemoryValue>,
    lock_err: Option<&io::Error>,
) -> CollectionOpResult {
    if guard.unreadable_buckets.contains(&bucket) {
        emit_protected_write_skipped("unreadable_bucket", path);
        return CollectionOpResult::default();
    }

    // 在插入旧源兜底或变更内存表之前，先捕获当时内存所知的原始基线。
    let pre_mutation_base = guard
        .buckets
        .get(&bucket)
        .and_then(|entries| entries.get(key))
        .cloned();

    let fallback_allowed = is_legacy_fallback_allowed_for(guard, bucket, key);
    let bucket_map = guard.buckets.entry(bucket).or_default();
    let mut inserted_legacy = false;

    if !bucket_map.contains_key(key)
        && fallback_allowed
        && let Some(fallback_val) = legacy_value
    {
        bucket_map.insert(key.to_owned(), fallback_val);
        inserted_legacy = true;
    }

    if let Some(existing) = bucket_map.get(key)
        && !op.is_compatible_with(existing)
    {
        if inserted_legacy {
            bucket_map.remove(key);
        }

        if bucket_map.is_empty() {
            guard.buckets.remove(&bucket);
        }

        emit_protected_write_skipped("incompatible_value_type", path);
        return CollectionOpResult::default();
    }

    let base_snapshot = bucket_map.get(key).cloned();
    let outcome = apply_collection_op_to_map(bucket_map, key, &op);

    if !outcome.changed && inserted_legacy {
        bucket_map.remove(key);
    }

    if bucket_map.is_empty() {
        guard.buckets.remove(&bucket);
    }

    if outcome.changed {
        // 仅首次进入未落盘状态时锁定修改前的原始基线，确保后续整键覆写或删键不取到被污染的值。
        record_pending_disk_base_if_absent(
            &mut guard.pending_disk_bases,
            bucket,
            key,
            pre_mutation_base,
        );

        if outcome.whole_key_removed {
            let disk_base = resolve_pending_base(guard, bucket, key);
            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
            record_pending_write_with_disk_base(
                &mut guard.pending_writes,
                bucket,
                key,
                disk_base,
                PendingWriteOp::Remove,
            );
            record_pending_suppress_key(guard, bucket, key);
        } else {
            record_pending_collection_op(
                &mut guard.pending_collection_ops,
                bucket,
                key,
                base_snapshot.as_ref(),
                &op,
                false,
            );
            record_pending_unsuppress_key(guard, key);
        }

        guard.bump_bucket_epoch(bucket);

        if let Some(err) = lock_err {
            emit_write_failure(&sanitize_io_reason(err), path);
        }
    }

    outcome.result
}

/// 在不修改磁盘的情况下执行整张字典重映射并登记条目差分或整键待补偿增量，返回精确处置状态。
pub(super) fn execute_dictionary_update_pending_locked(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    path: &Path,
    key: &str,
    updater: &mut DictUpdateKind<'_>,
    legacy_value: Option<&MemoryValue>,
    lock_err: Option<&io::Error>,
) -> crate::engine::ports::DictionaryUpdateStatus {
    use crate::engine::ports::DictionaryUpdateStatus;

    if guard.unreadable_buckets.contains(&bucket) {
        emit_protected_write_skipped("unreadable_bucket", path);
        return DictionaryUpdateStatus::Protected;
    }

    let fallback_allowed = is_legacy_fallback_allowed_for(guard, bucket, key);
    let existing_in_memory = guard.buckets.get(&bucket).and_then(|map| map.get(key));
    let target_val = existing_in_memory.or(if fallback_allowed { legacy_value } else { None });

    let key_already_pending = guard
        .pending_writes
        .get(&bucket)
        .is_some_and(|map| map.contains_key(key))
        || guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|map| map.contains_key(key));

    let Some(val_ref) = target_val else {
        if key_already_pending {
            return DictionaryUpdateStatus::QueuedPending;
        }

        return DictionaryUpdateStatus::Unchanged;
    };

    if !updater.is_compatible(val_ref) {
        emit_protected_write_skipped("incompatible_value_type", path);
        return DictionaryUpdateStatus::Protected;
    }

    let before_val = val_ref.clone();
    let Some(next_val) = updater.apply(&before_val) else {
        if key_already_pending {
            return DictionaryUpdateStatus::QueuedPending;
        }

        return DictionaryUpdateStatus::Unchanged;
    };

    let has_whole_key_pending = guard
        .pending_writes
        .get(&bucket)
        .is_some_and(|map| map.contains_key(key));

    if has_whole_key_pending {
        let base_for_pending = resolve_pending_base(guard, bucket, key);
        remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
        record_pending_write_with_disk_base(
            &mut guard.pending_writes,
            bucket,
            key,
            base_for_pending,
            PendingWriteOp::Set(next_val.clone()),
        );
    } else {
        let _ = resolve_pending_base(guard, bucket, key);
        record_dictionary_diff_pending_ops(
            &mut guard.pending_collection_ops,
            bucket,
            key,
            &before_val,
            &next_val,
            false,
        );
    }

    guard
        .buckets
        .entry(bucket)
        .or_default()
        .insert(key.to_owned(), next_val);
    guard.bump_bucket_epoch(bucket);
    record_pending_unsuppress_key(guard, key);

    if let Some(err) = lock_err {
        emit_write_failure(&sanitize_io_reason(err), path);
    }

    DictionaryUpdateStatus::QueuedPending
}

/// 在不修改磁盘的情况下求值并排队 `try_update_data`；分桶处于待决策挂起清理态时使用清理前有效基线视图。
pub(super) fn try_update_data_pending_locked(
    guard: &mut FilePersistenceState,
    key: &str,
    bucket: StorageBucket,
    path: &Path,
    transactional: bool,
    legacy_bytes: Option<&[u8]>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
) -> DataUpdateStatus {
    if transactional {
        return DataUpdateStatus::WriteFailed;
    }

    if guard.unreadable_buckets.contains(&bucket) {
        let _ = mutator(RawDataEntry::Unusable);
        emit_protected_write_skipped("unreadable_bucket", path);
        return DataUpdateStatus::Protected;
    }

    let fallback_allowed = is_legacy_fallback_allowed_for(guard, bucket, key);
    let effective_view = if guard.pending_bucket_clears.contains_key(&bucket) {
        Some(effective_entries_during_pending_clear(guard, bucket))
    } else {
        None
    };
    let empty_entries = BTreeMap::new();
    let entries = effective_view
        .as_ref()
        .or_else(|| guard.buckets.get(&bucket))
        .unwrap_or(&empty_entries);
    let decision =
        evaluate_data_mutator_for_map(entries, key, fallback_allowed, legacy_bytes, mutator);

    match decision {
        DataMutationDecision::ProtectCorrupted => {
            if matches!(
                entries.get(key),
                Some(value) if !matches!(value, MemoryValue::Data { .. })
            ) {
                emit_protected_write_skipped("incompatible_value_type", path);
            }

            DataUpdateStatus::Protected
        }

        DataMutationDecision::Unchanged => DataUpdateStatus::Unchanged,

        DataMutationDecision::Write(next_bytes) => {
            let next_val = MemoryValue::from_raw_data(next_bytes);
            let base_for_pending = resolve_pending_base(guard, bucket, key);

            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
            remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
            record_pending_write_with_disk_base(
                &mut guard.pending_writes,
                bucket,
                key,
                base_for_pending,
                PendingWriteOp::Set(next_val.clone()),
            );
            guard
                .buckets
                .entry(bucket)
                .or_default()
                .insert(key.to_owned(), next_val);
            guard.bump_bucket_epoch(bucket);
            record_pending_unsuppress_key(guard, key);
            DataUpdateStatus::WriteFailed
        }
    }
}

/// 在不修改磁盘的情况下求值 `try_update_data_pair_with_settle`；事务型直接失败以防止部分提交。
#[expect(
    clippy::too_many_arguments,
    reason = "同分桶双键挂起求值需与持锁路径保持对称参数"
)]
pub(super) fn try_update_data_pair_pending_locked(
    guard: &FilePersistenceState,
    primary_key: &str,
    secondary_key: &str,
    bucket: StorageBucket,
    path: &Path,
    transactional: bool,
    primary_legacy: Option<&[u8]>,
    secondary_legacy: Option<&[u8]>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> DataPairMutationDecision,
) -> DataUpdateStatus {
    if transactional {
        return DataUpdateStatus::WriteFailed;
    }

    if guard.unreadable_buckets.contains(&bucket) {
        let _ = mutator(RawDataEntry::Unusable, RawDataEntry::Unusable);
        emit_protected_write_skipped("unreadable_bucket", path);
        return DataUpdateStatus::Protected;
    }

    let primary_fallback_allowed = is_legacy_fallback_allowed_for(guard, bucket, primary_key);
    let secondary_fallback_allowed = is_legacy_fallback_allowed_for(guard, bucket, secondary_key);
    let effective_view = if guard.pending_bucket_clears.contains_key(&bucket) {
        Some(effective_entries_during_pending_clear(guard, bucket))
    } else {
        None
    };
    let empty_entries = BTreeMap::new();
    let entries = effective_view
        .as_ref()
        .or_else(|| guard.buckets.get(&bucket))
        .unwrap_or(&empty_entries);

    let decision = evaluate_data_pair_mutator_for_map(
        entries,
        primary_key,
        secondary_key,
        primary_fallback_allowed,
        secondary_fallback_allowed,
        primary_legacy,
        secondary_legacy,
        mutator,
    );

    match decision {
        DataPairMutationDecision::ProtectCorrupted => DataUpdateStatus::Protected,
        DataPairMutationDecision::Unchanged => DataUpdateStatus::Unchanged,
        DataPairMutationDecision::Write { .. } => DataUpdateStatus::WriteFailed,
    }
}

/// 在不修改磁盘的情况下求值并排队 `try_update_structured_data`；
/// 当分桶正处于待决策挂起清理态时，以清理前磁盘快照叠加清理前待写与等待期新挂起项构造有效基线视图，
/// 避免存量对象更新因内存表临时清空而误报冲突。
pub(super) fn try_update_structured_data_pending_locked(
    guard: &mut FilePersistenceState,
    key: &str,
    bucket: StorageBucket,
    path: &Path,
    allow_pending_queue: bool,
    legacy_bytes: Option<&[u8]>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
) -> DataUpdateStatus {
    if !allow_pending_queue {
        return DataUpdateStatus::WriteFailed;
    }

    if guard.unreadable_buckets.contains(&bucket) {
        let _ = mutator(RawDataEntry::Unusable);
        emit_protected_write_skipped("unreadable_bucket", path);
        return DataUpdateStatus::Protected;
    }

    let has_current_conflict = guard
        .pending_structured_ops
        .get(&bucket)
        .and_then(|map| map.get(key))
        .is_some_and(|queue| queue.has_conflict);
    let has_pre_clear_conflict = guard
        .pending_bucket_clears
        .get(&bucket)
        .and_then(|clear| clear.pre_clear_pending.pending_structured_ops.get(key))
        .is_some_and(|queue| queue.has_conflict);

    if has_current_conflict || has_pre_clear_conflict {
        return DataUpdateStatus::Conflict;
    }

    let fallback_allowed = is_legacy_fallback_allowed_for(guard, bucket, key);
    let effective_view = if guard.pending_bucket_clears.contains_key(&bucket) {
        Some(effective_entries_during_pending_clear(guard, bucket))
    } else {
        None
    };
    let empty_entries = BTreeMap::new();
    let entries = effective_view
        .as_ref()
        .or_else(|| guard.buckets.get(&bucket))
        .unwrap_or(&empty_entries);
    let decision =
        evaluate_structured_mutator_for_map(entries, key, fallback_allowed, legacy_bytes, mutator);

    match decision {
        StructuredMutationDecision::ProtectCorrupted => {
            if matches!(
                entries.get(key),
                Some(value) if !matches!(value, MemoryValue::Data { .. })
            ) {
                emit_protected_write_skipped("incompatible_value_type", path);
            }

            DataUpdateStatus::Protected
        }

        StructuredMutationDecision::Unchanged => DataUpdateStatus::Unchanged,

        StructuredMutationDecision::Write { bytes, ops } => {
            let next_val = MemoryValue::from_raw_data(bytes);

            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);

            if let Some(pending_writes) = guard.pending_writes.get_mut(&bucket) {
                pending_writes.remove(key);

                if pending_writes.is_empty() {
                    guard.pending_writes.remove(&bucket);
                }
            }

            append_pending_structured_ops(&mut guard.pending_structured_ops, bucket, key, ops);
            guard
                .buckets
                .entry(bucket)
                .or_default()
                .insert(key.to_owned(), next_val);
            guard.bump_bucket_epoch(bucket);
            record_pending_unsuppress_key(guard, key);
            DataUpdateStatus::WriteFailed
        }
    }
}

/// 在不修改磁盘的情况下按 `remote_url` 粒度求值并排队 `hostingAssociations` 更新；
/// 同分桶的 `hostingAccounts` 视图经统一有效账号解析器计算，严禁在挂起清空或损坏态下绕过门禁。
#[expect(
    clippy::too_many_arguments,
    reason = "挂起期远端关联更新需同时传递持久化实例、目标远端、取代标志、分桶路径与同分桶双键旧源兜底"
)]
pub(super) fn try_update_pull_request_association_pending_locked(
    persistence: &FilePersistence,
    guard: &mut FilePersistenceState,
    remote_url: &str,
    supersede_remote_conflict: bool,
    bucket: StorageBucket,
    path: &Path,
    legacy_assoc: Option<&[u8]>,
    legacy_accounts: Option<&LegacyAccountPreload>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> StructuredMutationDecision,
) -> DataUpdateStatus {
    let key = PullRequestAssociations::KEY;

    if guard.unreadable_buckets.contains(&bucket) {
        let _ = mutator(RawDataEntry::Unusable, RawDataEntry::Unusable);
        emit_protected_write_skipped("unreadable_bucket", path);
        return DataUpdateStatus::Protected;
    }

    let has_pre_clear_conflict = guard
        .pending_bucket_clears
        .get(&bucket)
        .and_then(|clear| clear.pre_clear_pending.pending_structured_ops.get(key))
        .is_some_and(|queue| queue.has_conflict_for_remote(remote_url));

    if has_pre_clear_conflict {
        return DataUpdateStatus::Conflict;
    }

    let remote_is_conflicted = guard
        .pending_structured_ops
        .get(&bucket)
        .and_then(|map| map.get(key))
        .is_some_and(|queue| queue.has_conflict_for_remote(remote_url));

    if remote_is_conflicted && !supersede_remote_conflict {
        return DataUpdateStatus::Conflict;
    }

    let assoc_fallback_allowed = is_legacy_fallback_allowed_for(guard, bucket, key);
    let entries = if guard.pending_bucket_clears.contains_key(&bucket) {
        effective_entries_during_pending_clear(guard, bucket)
    } else {
        guard.buckets.get(&bucket).cloned().unwrap_or_default()
    };

    let accounts_entry = persistence.resolve_effective_hosting_accounts_entry_locked(
        guard,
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

            DataUpdateStatus::Protected
        }

        StructuredMutationDecision::Unchanged => {
            if remote_is_conflicted {
                DataUpdateStatus::Conflict
            } else {
                DataUpdateStatus::Unchanged
            }
        }

        StructuredMutationDecision::Write { bytes, ops } => {
            let next_val = MemoryValue::from_raw_data(bytes);

            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);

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

            append_pending_structured_ops(&mut guard.pending_structured_ops, bucket, key, ops);
            guard
                .buckets
                .entry(bucket)
                .or_default()
                .insert(key.to_owned(), next_val);
            guard.bump_bucket_epoch(bucket);
            record_pending_unsuppress_key(guard, key);
            DataUpdateStatus::WriteFailed
        }
    }
}

/// 将整张字典重映射（如主机别名改名）前后差异转换为子项级 `PendingCollectionOps`，
/// 使离线重放按条目独立合并而不覆盖并发实例新增的无关仓库条目。
pub(super) fn record_dictionary_diff_pending_ops(
    pending_ops: &mut HashMap<StorageBucket, BTreeMap<String, PendingCollectionOps>>,
    bucket: StorageBucket,
    key: &str,
    base_value: &MemoryValue,
    next_value: &MemoryValue,
    from_disk: bool,
) {
    let bucket_map = pending_ops.entry(bucket).or_default();

    match (base_value, next_value) {
        (MemoryValue::StringDictionary(old_map), MemoryValue::StringDictionary(new_map)) => {
            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::StringDict { entries, .. }) => entries,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::StringDict {
                            entries: BTreeMap::new(),
                            remove_if_empty: false,
                        },
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::StringDict { entries, .. }) => entries,
                        _ => unreachable!(),
                    }
                }
            };

            let all_keys: BTreeSet<&String> = old_map.keys().chain(new_map.keys()).collect();

            for sub_key in all_keys {
                let old_val = old_map.get(sub_key).cloned();
                let new_val = new_map.get(sub_key).cloned();

                if old_val != new_val {
                    record_sub_entry(target, sub_key.clone(), old_val, new_val, from_disk);
                }
            }
        }

        (MemoryValue::IntegerDictionary(old_map), MemoryValue::IntegerDictionary(new_map)) => {
            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::IntegerDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::IntegerDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::IntegerDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            let all_keys: BTreeSet<&String> = old_map.keys().chain(new_map.keys()).collect();

            for sub_key in all_keys {
                let old_val = old_map.get(sub_key).copied();
                let new_val = new_map.get(sub_key).copied();

                if old_val != new_val {
                    record_sub_entry(target, sub_key.clone(), old_val, new_val, from_disk);
                }
            }
        }

        (MemoryValue::DoubleDictionary(old_map), MemoryValue::DoubleDictionary(new_map)) => {
            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::DoubleDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::DoubleDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::DoubleDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            let all_keys: BTreeSet<&String> = old_map.keys().chain(new_map.keys()).collect();

            for sub_key in all_keys {
                let old_val = old_map.get(sub_key).copied();
                let new_val = new_map.get(sub_key).copied();

                if old_val != new_val {
                    record_pending_double_entry(
                        target,
                        sub_key.clone(),
                        old_val,
                        new_val,
                        false,
                        from_disk,
                    );
                }
            }
        }

        (
            MemoryValue::NestedDoubleDictionary(old_map),
            MemoryValue::NestedDoubleDictionary(new_map),
        ) => {
            let (entries, remove_empty_outers) = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::NestedDoubleDict {
                    entries,
                    remove_empty_outers,
                }) => (entries, remove_empty_outers),
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::NestedDoubleDict {
                            entries: BTreeMap::new(),
                            remove_empty_outers: BTreeSet::new(),
                        },
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::NestedDoubleDict {
                            entries,
                            remove_empty_outers,
                        }) => (entries, remove_empty_outers),
                        _ => unreachable!(),
                    }
                }
            };

            let mut all_pairs: BTreeSet<(String, String)> = BTreeSet::new();

            for (outer, inner) in old_map {
                for inner_k in inner.keys() {
                    all_pairs.insert((outer.clone(), inner_k.clone()));
                }
            }

            for (outer, inner) in new_map {
                for inner_k in inner.keys() {
                    all_pairs.insert((outer.clone(), inner_k.clone()));
                }
            }

            for (outer_k, inner_k) in all_pairs {
                let old_val = old_map
                    .get(&outer_k)
                    .and_then(|inner| inner.get(&inner_k))
                    .copied();
                let new_val = new_map
                    .get(&outer_k)
                    .and_then(|inner| inner.get(&inner_k))
                    .copied();

                if old_val != new_val {
                    if new_val.is_some() {
                        remove_empty_outers.remove(&outer_k);
                    }

                    record_pending_double_entry(
                        entries,
                        (outer_k, inner_k),
                        old_val,
                        new_val,
                        false,
                        from_disk,
                    );
                }
            }

            // 记录从字典中整体移除的外层键（尤其是内层本为空 `{}` 的旧异形键），确保离线重放能确切清理。
            for outer_k in old_map.keys() {
                if !new_map.contains_key(outer_k) {
                    remove_empty_outers.insert(outer_k.clone());
                }
            }

            for (outer_k, inner) in new_map {
                if !inner.is_empty() {
                    remove_empty_outers.remove(outer_k);
                }
            }
        }

        (
            MemoryValue::NestedStringDictionary(old_map),
            MemoryValue::NestedStringDictionary(new_map),
        ) => {
            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::NestedStringDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::NestedStringDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::NestedStringDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            let all_keys: BTreeSet<&String> = old_map.keys().chain(new_map.keys()).collect();

            for sub_key in all_keys {
                let old_val = old_map.get(sub_key).cloned();
                let new_val = new_map.get(sub_key).cloned();

                if old_val != new_val {
                    record_sub_entry(target, sub_key.clone(), old_val, new_val, from_disk);
                }
            }
        }

        _ => {}
    }
}

/// 将成功写盘后的结构化队列剩余冲突项写回状态表，空队列及时清理。
pub(super) fn commit_structured_replay_plan(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    plan: StructuredBucketReplayPlan,
) {
    if plan.remaining_queues.is_empty() {
        guard.pending_structured_ops.remove(&bucket);
    } else {
        guard
            .pending_structured_ops
            .insert(bucket, plan.remaining_queues);
    }
}

/// 分桶重放并落盘成功后，清理已提交的挂起缓冲并保留冲突态的延迟清理与结构化冲突项。
pub(super) fn commit_bucket_replay_success(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    clear_pending_bucket_flag: bool,
    structured_plan: StructuredBucketReplayPlan,
) {
    guard.pending_writes.remove(&bucket);
    guard.pending_collection_ops.remove(&bucket);
    guard.pending_disk_bases.remove(&bucket);
    commit_structured_replay_plan(guard, bucket, structured_plan);

    if clear_pending_bucket_flag {
        clear_resolved_pending_bucket_clear(guard, bucket);
    }
}

/// 写盘失败时保持全部结构化待补偿操作原样不丢弃，仅将本次推演发现冲突的键及其冲突远端标记为冲突态。
pub(super) fn mark_structured_conflicts_on_write_failure(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    plan: &StructuredBucketReplayPlan,
) {
    if plan.conflicted_keys.is_empty() {
        return;
    }

    if let Some(bucket_queues) = guard.pending_structured_ops.get_mut(&bucket) {
        for key in &plan.conflicted_keys {
            if let Some(queue) = bucket_queues.get_mut(key) {
                queue.has_conflict = true;

                if let Some(planned) = plan.remaining_queues.get(key) {
                    queue
                        .conflicted_remotes
                        .extend(planned.conflicted_remotes.iter().cloned());
                }
            }
        }
    }
}

/// 清理指定键名之前累积的结构化业务集合待补偿队列（整键覆写、删除或显式放弃冲突时调用）。
pub(super) fn remove_pending_structured_ops_for_key(
    pending_ops: &mut HashMap<StorageBucket, BTreeMap<String, PendingStructuredQueue>>,
    bucket: StorageBucket,
    key: &str,
) {
    if let Some(bucket_map) = pending_ops.get_mut(&bucket) {
        bucket_map.remove(key);

        if bucket_map.is_empty() {
            pending_ops.remove(&bucket);
        }
    }
}

/// 向指定键的结构化待补偿队列末尾按顺序追加操作。
pub(super) fn append_pending_structured_ops(
    pending_ops: &mut HashMap<StorageBucket, BTreeMap<String, PendingStructuredQueue>>,
    bucket: StorageBucket,
    key: &str,
    mut ops: Vec<StructuredCollectionOp>,
) {
    if ops.is_empty() {
        return;
    }

    let queue = pending_ops
        .entry(bucket)
        .or_default()
        .entry(key.to_owned())
        .or_default();
    queue.ops.append(&mut ops);
}

/// 持锁执行 `remove_object` 写盘或删文件失败时，统一登记真实磁盘基线与 `Remove` 挂起操作。
pub(super) fn record_locked_remove_failure(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
    disk_base: Option<MemoryValue>,
) {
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
        PendingWriteOp::Remove,
    );
    prune_pending_disk_bases(guard, bucket);
}

/// 根据分桶当前键值或旧源字节调用同分桶双键 `mutator` 回调。
#[expect(
    clippy::too_many_arguments,
    reason = "同分桶双键求值需同时传入两项键名、旧源回退许可与预读旧源字节"
)]
pub(super) fn evaluate_data_pair_mutator_for_map(
    entries: &BTreeMap<String, MemoryValue>,
    primary_key: &str,
    secondary_key: &str,
    primary_fallback_allowed: bool,
    secondary_fallback_allowed: bool,
    primary_legacy: Option<&[u8]>,
    secondary_legacy: Option<&[u8]>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> DataPairMutationDecision,
) -> DataPairMutationDecision {
    let primary_entry = match entries.get(primary_key) {
        Some(MemoryValue::Data { raw_bytes, .. }) => RawDataEntry::Bytes(raw_bytes.as_slice()),
        Some(_) => RawDataEntry::Unusable,
        None => {
            if primary_fallback_allowed && let Some(bytes) = primary_legacy {
                RawDataEntry::Bytes(bytes)
            } else {
                RawDataEntry::Missing
            }
        }
    };

    let secondary_entry = match entries.get(secondary_key) {
        Some(MemoryValue::Data { raw_bytes, .. }) => RawDataEntry::Bytes(raw_bytes.as_slice()),
        Some(_) => RawDataEntry::Unusable,
        None => {
            if secondary_fallback_allowed && let Some(bytes) = secondary_legacy {
                RawDataEntry::Bytes(bytes)
            } else {
                RawDataEntry::Missing
            }
        }
    };

    mutator(primary_entry, secondary_entry)
}

/// 根据分桶当前键值或旧源字节调用 `try_update_data` 回调。
pub(super) fn evaluate_data_mutator_for_map(
    entries: &BTreeMap<String, MemoryValue>,
    key: &str,
    fallback_allowed: bool,
    legacy_bytes: Option<&[u8]>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
) -> DataMutationDecision {
    match entries.get(key) {
        Some(MemoryValue::Data { raw_bytes, .. }) => {
            mutator(RawDataEntry::Bytes(raw_bytes.as_slice()))
        }

        Some(_) => {
            let _ = mutator(RawDataEntry::Unusable);
            DataMutationDecision::ProtectCorrupted
        }

        None => {
            if fallback_allowed && let Some(bytes) = legacy_bytes {
                mutator(RawDataEntry::Bytes(bytes))
            } else {
                mutator(RawDataEntry::Missing)
            }
        }
    }
}

/// 根据分桶当前键值或旧源字节调用 `try_update_structured_data` 回调。
pub(super) fn evaluate_structured_mutator_for_map(
    entries: &BTreeMap<String, MemoryValue>,
    key: &str,
    fallback_allowed: bool,
    legacy_bytes: Option<&[u8]>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
) -> StructuredMutationDecision {
    match entries.get(key) {
        Some(MemoryValue::Data { raw_bytes, .. }) => {
            mutator(RawDataEntry::Bytes(raw_bytes.as_slice()))
        }

        Some(_) => {
            let _ = mutator(RawDataEntry::Unusable);
            StructuredMutationDecision::ProtectCorrupted
        }

        None => {
            if fallback_allowed && let Some(bytes) = legacy_bytes {
                mutator(RawDataEntry::Bytes(bytes))
            } else {
                mutator(RawDataEntry::Missing)
            }
        }
    }
}

/// 根据同分桶中 `hostingAssociations` 与经统一解析器计算出的 `hostingAccounts` 视图调用关联更新回调。
pub(super) fn evaluate_association_mutator_for_map(
    entries: &BTreeMap<String, MemoryValue>,
    assoc_fallback_allowed: bool,
    legacy_assoc: Option<&[u8]>,
    accounts_entry: RawDataEntry<'_>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> StructuredMutationDecision,
) -> StructuredMutationDecision {
    let assoc_entry = raw_entry_from_map(
        entries,
        PullRequestAssociations::KEY,
        assoc_fallback_allowed,
        legacy_assoc,
    );

    mutator(assoc_entry, accounts_entry)
}

/// 从分桶条目或允许的旧源字节提取指定键的 `RawDataEntry` 视图。
fn raw_entry_from_map<'a>(
    entries: &'a BTreeMap<String, MemoryValue>,
    key: &str,
    fallback_allowed: bool,
    legacy_bytes: Option<&'a [u8]>,
) -> RawDataEntry<'a> {
    match entries.get(key) {
        Some(MemoryValue::Data { raw_bytes, .. }) => RawDataEntry::Bytes(raw_bytes.as_slice()),
        Some(_) => RawDataEntry::Unusable,
        None => {
            if fallback_allowed && let Some(bytes) = legacy_bytes {
                RawDataEntry::Bytes(bytes)
            } else {
                RawDataEntry::Missing
            }
        }
    }
}

/// 在锁外从旧存储预读与细粒度集合操作对应的初始 `MemoryValue`。
pub(super) fn read_legacy_collection_value(
    legacy: &dyn PersistencePort,
    key: &str,
    op: &CollectionOp,
) -> Option<MemoryValue> {
    match op {
        CollectionOp::StringSetMember { .. } => {
            legacy.string_array(key).map(MemoryValue::StringArray)
        }

        CollectionOp::StringDictEntry { .. } | CollectionOp::TakeStringDictEntry { .. } => legacy
            .string_dictionary(key)
            .map(|map| MemoryValue::StringDictionary(map.into_iter().collect())),

        CollectionOp::IntegerDictEntry { .. } => legacy
            .integer_dictionary(key)
            .map(|map| MemoryValue::IntegerDictionary(map.into_iter().collect())),

        CollectionOp::DoubleDictEntry { .. } => legacy
            .double_dictionary(key)
            .map(|map| MemoryValue::DoubleDictionary(filter_finite_double_map(map))),

        CollectionOp::NestedDoubleDictEntry { .. } => legacy
            .nested_double_dictionary(key)
            .map(|map| MemoryValue::NestedDoubleDictionary(filter_finite_nested_double_map(map))),

        CollectionOp::NestedStringDictEntry { .. } => {
            legacy.nested_string_dictionary(key).map(|map| {
                MemoryValue::NestedStringDictionary(
                    map.into_iter()
                        .map(|(outer, inner)| (outer, inner.into_iter().collect()))
                        .collect(),
                )
            })
        }
    }
}

/// 将细粒度集合操作直接应用到已校验兼容性的分桶键值表上。
pub(super) fn apply_collection_op_to_map(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    op: &CollectionOp,
) -> CollectionApplyOutcome {
    match op {
        CollectionOp::StringSetMember { member, present } => {
            apply_string_set_op(entries, key, member, *present)
        }

        CollectionOp::StringDictEntry { entry_key, value } => {
            apply_string_dict_op(entries, key, entry_key, value.as_deref())
        }

        CollectionOp::TakeStringDictEntry { entry_key } => {
            apply_take_string_dict_op(entries, key, entry_key)
        }

        CollectionOp::IntegerDictEntry { entry_key, value } => {
            apply_integer_dict_op(entries, key, entry_key, *value)
        }

        CollectionOp::DoubleDictEntry {
            entry_key,
            value,
            monotonic_max,
        } => apply_double_dict_op(entries, key, entry_key, *value, *monotonic_max),

        CollectionOp::NestedDoubleDictEntry {
            outer_key,
            inner_key,
            value,
            monotonic_max,
        } => {
            apply_nested_double_dict_op(entries, key, outer_key, inner_key, *value, *monotonic_max)
        }

        CollectionOp::NestedStringDictEntry {
            entry_key,
            value,
            only_if_absent,
        } => apply_nested_string_dict_op(entries, key, entry_key, value.as_ref(), *only_if_absent),
    }
}

/// 构造无变更的集合操作结果。
pub(super) fn unchanged_collection_outcome() -> CollectionApplyOutcome {
    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed: false,
        whole_key_removed: false,
    }
}

/// 应用 `StringArray` 集合成员增删。
pub(super) fn apply_string_set_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    member: &str,
    present: bool,
) -> CollectionApplyOutcome {
    let mut items = match entries.get(key) {
        Some(MemoryValue::StringArray(existing)) => existing.clone(),

        None if present => Vec::new(),

        None | Some(_) => return unchanged_collection_outcome(),
    };

    let before = items.clone();

    if present {
        if !items.iter().any(|existing| existing == member) {
            items.push(member.to_owned());
        }
    } else {
        items.retain(|existing| existing != member);
    }

    items.sort();
    items.dedup();

    if items == before && entries.contains_key(key) {
        return unchanged_collection_outcome();
    }

    entries.insert(key.to_owned(), MemoryValue::StringArray(items));
    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed: true,
        whole_key_removed: false,
    }
}

/// 应用 `StringDictionary` 单项更新或删除。
pub(super) fn apply_string_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
    value: Option<&str>,
) -> CollectionApplyOutcome {
    let Some(map) = ensure_string_dict_entry_target(entries, key, value.is_some()) else {
        return unchanged_collection_outcome();
    };

    let changed = match value {
        Some(val) => {
            map.get(entry_key).map(String::as_str) != Some(val) && {
                map.insert(entry_key.to_owned(), val.to_owned());
                true
            }
        }

        None => map.remove(entry_key).is_some(),
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 应用 `StringDictionary` 单项原子取出；字典取空时移除整键。
pub(super) fn apply_take_string_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
) -> CollectionApplyOutcome {
    let Some(MemoryValue::StringDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    let Some(taken) = map.remove(entry_key) else {
        return unchanged_collection_outcome();
    };

    let whole_key_removed = if map.is_empty() {
        entries.remove(key);
        true
    } else {
        false
    };

    CollectionApplyOutcome {
        result: CollectionOpResult {
            taken_string: Some(taken),
            inserted: false,
        },
        changed: true,
        whole_key_removed,
    }
}

/// 应用 `IntegerDictionary` 单项更新或删除。
pub(super) fn apply_integer_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
    value: Option<i64>,
) -> CollectionApplyOutcome {
    if !entries.contains_key(key) {
        let Some(val) = value else {
            return unchanged_collection_outcome();
        };

        let mut map = BTreeMap::new();
        map.insert(entry_key.to_owned(), val);
        entries.insert(key.to_owned(), MemoryValue::IntegerDictionary(map));

        return CollectionApplyOutcome {
            result: CollectionOpResult::default(),
            changed: true,
            whole_key_removed: false,
        };
    }

    let Some(MemoryValue::IntegerDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    let changed = match value {
        Some(val) => map.insert(entry_key.to_owned(), val) != Some(val),
        None => map.remove(entry_key).is_some(),
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 应用 `DoubleDictionary` 单项更新或删除（支持单调最大值保护）。
pub(super) fn apply_double_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
    value: Option<f64>,
    monotonic_max: bool,
) -> CollectionApplyOutcome {
    if !entries.contains_key(key) {
        let Some(val) = value else {
            return unchanged_collection_outcome();
        };

        let mut map = BTreeMap::new();
        map.insert(entry_key.to_owned(), val);
        entries.insert(key.to_owned(), MemoryValue::DoubleDictionary(map));

        return CollectionApplyOutcome {
            result: CollectionOpResult::default(),
            changed: true,
            whole_key_removed: false,
        };
    }

    let Some(MemoryValue::DoubleDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    let changed = match value {
        Some(val) => {
            if monotonic_max && map.get(entry_key).is_some_and(|existing| *existing >= val) {
                false
            } else {
                map.insert(entry_key.to_owned(), val) != Some(val)
            }
        }

        None => map.remove(entry_key).is_some(),
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 应用 `NestedDoubleDictionary` 内层单项更新或删除，内层变空时移除空外层键（支持单调最大值保护）。
pub(super) fn apply_nested_double_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    outer_key: &str,
    inner_key: &str,
    value: Option<f64>,
    monotonic_max: bool,
) -> CollectionApplyOutcome {
    if !entries.contains_key(key) {
        let Some(val) = value else {
            return unchanged_collection_outcome();
        };

        let mut inner = BTreeMap::new();
        inner.insert(inner_key.to_owned(), val);
        let mut map = BTreeMap::new();
        map.insert(outer_key.to_owned(), inner);
        entries.insert(key.to_owned(), MemoryValue::NestedDoubleDictionary(map));

        return CollectionApplyOutcome {
            result: CollectionOpResult::default(),
            changed: true,
            whole_key_removed: false,
        };
    }

    let Some(MemoryValue::NestedDoubleDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    let changed = match value {
        Some(val) => {
            let inner = map.entry(outer_key.to_owned()).or_default();

            if monotonic_max
                && inner
                    .get(inner_key)
                    .is_some_and(|existing| *existing >= val)
            {
                false
            } else {
                inner.insert(inner_key.to_owned(), val) != Some(val)
            }
        }

        None => {
            let Some(inner) = map.get_mut(outer_key) else {
                return unchanged_collection_outcome();
            };

            let removed = inner.remove(inner_key).is_some();

            if inner.is_empty() {
                map.remove(outer_key);
            }

            removed
        }
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 应用 `NestedStringDictionary` 单项更新、删除或仅不存在时插入。
pub(super) fn apply_nested_string_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
    value: Option<&BTreeMap<String, String>>,
    only_if_absent: bool,
) -> CollectionApplyOutcome {
    if !entries.contains_key(key) {
        let Some(val) = value else {
            return unchanged_collection_outcome();
        };

        let mut map = BTreeMap::new();
        map.insert(entry_key.to_owned(), val.clone());
        entries.insert(key.to_owned(), MemoryValue::NestedStringDictionary(map));

        return CollectionApplyOutcome {
            result: CollectionOpResult {
                taken_string: None,
                inserted: only_if_absent,
            },
            changed: true,
            whole_key_removed: false,
        };
    }

    let Some(MemoryValue::NestedStringDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    if only_if_absent {
        if map.contains_key(entry_key) {
            return unchanged_collection_outcome();
        }

        if let Some(val) = value {
            map.insert(entry_key.to_owned(), val.clone());
            return CollectionApplyOutcome {
                result: CollectionOpResult {
                    taken_string: None,
                    inserted: true,
                },
                changed: true,
                whole_key_removed: false,
            };
        }

        return unchanged_collection_outcome();
    }

    let changed = match value {
        Some(val) => {
            if map.get(entry_key) == Some(val) {
                false
            } else {
                map.insert(entry_key.to_owned(), val.clone());
                true
            }
        }

        None => map.remove(entry_key).is_some(),
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 获取或按需创建字符串字典的可变引用。
pub(super) fn ensure_string_dict_entry_target<'a>(
    entries: &'a mut BTreeMap<String, MemoryValue>,
    key: &str,
    create_if_missing: bool,
) -> Option<&'a mut BTreeMap<String, String>> {
    if !entries.contains_key(key) {
        if !create_if_missing {
            return None;
        }

        entries.insert(
            key.to_owned(),
            MemoryValue::StringDictionary(BTreeMap::new()),
        );
    }

    match entries.get_mut(key) {
        Some(MemoryValue::StringDictionary(map)) => Some(map),
        _ => None,
    }
}

/// 清理指定键名之前累积的细粒度待补偿集合增量（在整键覆写或删除时调用）。
pub(super) fn remove_pending_collection_ops_for_key(
    pending_ops: &mut HashMap<StorageBucket, BTreeMap<String, PendingCollectionOps>>,
    bucket: StorageBucket,
    key: &str,
) {
    if let Some(bucket_map) = pending_ops.get_mut(&bucket) {
        bucket_map.remove(key);

        if bucket_map.is_empty() {
            pending_ops.remove(&bucket);
        }
    }
}

/// 登记细粒度集合 / 字典单项的待补偿增量：保留首次失败前基准（或在锁内刚重读磁盘失败时刷新为磁盘真实基准）。
pub(super) fn record_pending_collection_op(
    pending_ops: &mut HashMap<StorageBucket, BTreeMap<String, PendingCollectionOps>>,
    bucket: StorageBucket,
    key: &str,
    base_value: Option<&MemoryValue>,
    op: &CollectionOp,
    from_disk: bool,
) {
    let bucket_map = pending_ops.entry(bucket).or_default();

    match op {
        CollectionOp::StringSetMember { member, present } => {
            let base_present = match base_value {
                Some(MemoryValue::StringArray(arr)) => arr.iter().any(|item| item == member),
                _ => false,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::StringSet(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::StringSet(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::StringSet(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(target, member.clone(), base_present, *present, from_disk);
        }

        CollectionOp::StringDictEntry { entry_key, value } => {
            let base_entry = match base_value {
                Some(MemoryValue::StringDictionary(map)) => map.get(entry_key).cloned(),
                _ => None,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::StringDict { entries, .. }) => entries,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::StringDict {
                            entries: BTreeMap::new(),
                            remove_if_empty: false,
                        },
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::StringDict { entries, .. }) => entries,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(
                target,
                entry_key.clone(),
                base_entry,
                value.clone(),
                from_disk,
            );
        }

        CollectionOp::TakeStringDictEntry { entry_key } => {
            let base_entry = match base_value {
                Some(MemoryValue::StringDictionary(map)) => map.get(entry_key).cloned(),
                _ => None,
            };

            let (entries, remove_if_empty) = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::StringDict {
                    entries,
                    remove_if_empty,
                }) => (entries, remove_if_empty),
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::StringDict {
                            entries: BTreeMap::new(),
                            remove_if_empty: true,
                        },
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::StringDict {
                            entries,
                            remove_if_empty,
                        }) => (entries, remove_if_empty),
                        _ => unreachable!(),
                    }
                }
            };

            *remove_if_empty = true;
            record_sub_entry(entries, entry_key.clone(), base_entry, None, from_disk);
        }

        CollectionOp::IntegerDictEntry { entry_key, value } => {
            let base_entry = match base_value {
                Some(MemoryValue::IntegerDictionary(map)) => map.get(entry_key).copied(),
                _ => None,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::IntegerDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::IntegerDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::IntegerDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(target, entry_key.clone(), base_entry, *value, from_disk);
        }

        CollectionOp::DoubleDictEntry {
            entry_key,
            value,
            monotonic_max,
        } => {
            let base_entry = match base_value {
                Some(MemoryValue::DoubleDictionary(map)) => map.get(entry_key).copied(),
                _ => None,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::DoubleDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::DoubleDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::DoubleDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            record_pending_double_entry(
                target,
                entry_key.clone(),
                base_entry,
                *value,
                *monotonic_max,
                from_disk,
            );
        }

        CollectionOp::NestedDoubleDictEntry {
            outer_key,
            inner_key,
            value,
            monotonic_max,
        } => {
            let base_entry = match base_value {
                Some(MemoryValue::NestedDoubleDictionary(map)) => map
                    .get(outer_key)
                    .and_then(|inner| inner.get(inner_key))
                    .copied(),
                _ => None,
            };

            let (entries, remove_empty_outers) = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::NestedDoubleDict {
                    entries,
                    remove_empty_outers,
                }) => (entries, remove_empty_outers),
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::NestedDoubleDict {
                            entries: BTreeMap::new(),
                            remove_empty_outers: BTreeSet::new(),
                        },
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::NestedDoubleDict {
                            entries,
                            remove_empty_outers,
                        }) => (entries, remove_empty_outers),
                        _ => unreachable!(),
                    }
                }
            };

            if value.is_some() {
                remove_empty_outers.remove(outer_key);
            }

            record_pending_double_entry(
                entries,
                (outer_key.clone(), inner_key.clone()),
                base_entry,
                *value,
                *monotonic_max,
                from_disk,
            );
        }

        CollectionOp::NestedStringDictEntry {
            entry_key, value, ..
        } => {
            let base_entry = match base_value {
                Some(MemoryValue::NestedStringDictionary(map)) => map.get(entry_key).cloned(),
                _ => None,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::NestedStringDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::NestedStringDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::NestedStringDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(
                target,
                entry_key.clone(),
                base_entry,
                value.clone(),
                from_disk,
            );
        }
    }
}

/// 写入单子项挂起记录：`from_disk = true` 时刷新为真实磁盘基准，否则仅在首次失败时记录基准。
pub(super) fn record_sub_entry<K: Ord, V>(
    target: &mut BTreeMap<K, (V, V)>,
    sub_key: K,
    base: V,
    next: V,
    from_disk: bool,
) {
    if let Some(existing) = target.get_mut(&sub_key) {
        if from_disk {
            existing.0 = base;
        }

        existing.1 = next;
    } else {
        target.insert(sub_key, (base, next));
    }
}

/// 写入浮点数字典单子项挂起记录：保留单调最大值语义并在连续单调写入间取较大值。
pub(super) fn record_pending_double_entry<K: Ord>(
    target: &mut BTreeMap<K, PendingDoubleEntry>,
    sub_key: K,
    base: Option<f64>,
    next: Option<f64>,
    monotonic_max: bool,
    from_disk: bool,
) {
    if let Some(existing) = target.get_mut(&sub_key) {
        if from_disk {
            existing.base = base;
        }

        if monotonic_max && existing.monotonic_max {
            existing.target = match (existing.target, next) {
                (Some(cur), Some(val)) => Some(cur.max(val)),
                (_, other) => other,
            };
        } else {
            existing.target = next;
            existing.monotonic_max = monotonic_max;
        }
    } else {
        target.insert(
            sub_key,
            PendingDoubleEntry {
                base,
                target: next,
                monotonic_max,
            },
        );
    }
}

/// 仅当 `(bucket, key)` 尚未记录未落盘原始磁盘基线时写入当前观察值。
pub(super) fn record_pending_disk_base_if_absent(
    pending_disk_bases: &mut HashMap<StorageBucket, BTreeMap<String, Option<MemoryValue>>>,
    bucket: StorageBucket,
    key: &str,
    base: Option<MemoryValue>,
) {
    pending_disk_bases
        .entry(bucket)
        .or_default()
        .entry(key.to_owned())
        .or_insert(base);
}

/// 在锁内真实读取到磁盘快照但写盘失败时，覆盖刷新 `(bucket, key)` 的原始磁盘基线。
pub(super) fn set_pending_disk_base(
    pending_disk_bases: &mut HashMap<StorageBucket, BTreeMap<String, Option<MemoryValue>>>,
    bucket: StorageBucket,
    key: &str,
    disk_base: Option<MemoryValue>,
) {
    pending_disk_bases
        .entry(bucket)
        .or_default()
        .insert(key.to_owned(), disk_base);
}

/// 获取 `(bucket, key)` 在未落盘期间应使用的真实磁盘基线；若尚未登记，则先锁定当前内存基线。
pub(super) fn resolve_pending_base(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) -> Option<MemoryValue> {
    if let Some(tracked) = guard
        .pending_disk_bases
        .get(&bucket)
        .and_then(|entries| entries.get(key))
    {
        return tracked.clone();
    }

    let current_mem = guard
        .buckets
        .get(&bucket)
        .and_then(|entries| entries.get(key))
        .cloned();

    record_pending_disk_base_if_absent(
        &mut guard.pending_disk_bases,
        bucket,
        key,
        current_mem.clone(),
    );

    current_mem
}

/// 移除分桶内已不再有任何挂起写或集合增量的键对应的磁盘基线缓存。
pub(super) fn prune_pending_disk_bases(guard: &mut FilePersistenceState, bucket: StorageBucket) {
    let Some(bases) = guard.pending_disk_bases.get_mut(&bucket) else {
        return;
    };

    let writes = guard.pending_writes.get(&bucket);
    let collections = guard.pending_collection_ops.get(&bucket);

    bases.retain(|key, _| {
        writes.is_some_and(|map| map.contains_key(key))
            || collections.is_some_and(|map| map.contains_key(key))
    });

    if bases.is_empty() {
        guard.pending_disk_bases.remove(&bucket);
    }
}

/// 在已读取真实磁盘值或锁定未污染原始基线后登记键级操作；连续单调时间戳写入保留较大值。
pub(super) fn record_pending_write_with_disk_base(
    pending_writes: &mut HashMap<StorageBucket, BTreeMap<String, PendingWrite>>,
    bucket: StorageBucket,
    key: &str,
    disk_base: Option<MemoryValue>,
    op: PendingWriteOp,
) {
    let bucket_map = pending_writes.entry(bucket).or_default();

    if let Some(existing) = bucket_map.get_mut(key) {
        existing.base = disk_base;
        existing.op = match (&existing.op, op) {
            (PendingWriteOp::MaxDate(old), PendingWriteOp::MaxDate(new)) => {
                PendingWriteOp::MaxDate(old.max(new))
            }

            (_, next_op) => next_op,
        };
    } else {
        bucket_map.insert(
            key.to_owned(),
            PendingWrite {
                base: disk_base,
                op,
            },
        );
    }
}

/// 单分桶整键挂起写重放的结果摘要。
#[derive(Default)]
pub(super) struct PendingWritesReplayResult {
    /// 是否对目标分桶表产生了实质改动（需回写或删除分桶文件）。
    pub(super) applied: bool,

    /// 成功应用移除语义的键列表（需将对应未迁移屏蔽基线刷新为 `None`）。
    pub(super) removed_keys: Vec<String>,

    /// 因磁盘基线已被对端修改而冲突作废的 `PendingWriteOp::Remove` 键列表（需剔除对应孤儿 `SuppressKey`）。
    pub(super) conflicted_remove_keys: Vec<String>,
}

/// 将本实例未落盘的整键操作按语义冲突检测规则重放到最新磁盘分桶，返回重放结果摘要。
pub(super) fn replay_pending_writes_for_bucket(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    pending_for_bucket: Option<&mut BTreeMap<String, PendingWrite>>,
) -> PendingWritesReplayResult {
    let Some(pending_map) = pending_for_bucket else {
        return PendingWritesReplayResult::default();
    };

    let mut result = PendingWritesReplayResult::default();

    pending_map.retain(|key, pending| {
        if let PendingWriteOp::MaxDate(target_ts) = pending.op {
            if !target_ts.is_finite() {
                return false;
            }

            match disk_entries.get(key) {
                Some(MemoryValue::Date(existing)) if *existing >= target_ts => {
                    return false;
                }

                Some(MemoryValue::Date(_)) | None => {
                    disk_entries.insert(key.clone(), MemoryValue::Date(target_ts));
                    result.applied = true;
                    return true;
                }

                Some(_) => {
                    return false;
                }
            }
        }

        // 仅当磁盘该键仍与失败前基准语义相等时才补偿提交；已被其他实例修改的键直接作废。
        if disk_entries.get(key) != pending.base.as_ref() {
            if matches!(pending.op, PendingWriteOp::Remove) {
                result.conflicted_remove_keys.push(key.clone());
            }

            return false;
        }

        match &pending.op {
            PendingWriteOp::Set(value) => {
                disk_entries.insert(key.clone(), value.clone());
                result.applied = true;
            }

            PendingWriteOp::MaxDate(_) => unreachable!("MaxDate handled above"),

            PendingWriteOp::Remove => {
                if disk_entries.remove(key).is_some() {
                    result.applied = true;
                }

                result.removed_keys.push(key.clone());
            }
        }

        true
    });

    result
}

/// 将本实例未落盘的细粒度集合 / 字典子项增量按子项基准重放到最新磁盘分桶，返回 `(是否产生实质改动, 因取空而被移除的外层键列表)`。
pub(super) fn replay_pending_collection_ops_for_bucket(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    pending_for_bucket: Option<&mut BTreeMap<String, PendingCollectionOps>>,
) -> (bool, Vec<String>) {
    let Some(pending_map) = pending_for_bucket else {
        return (false, Vec::new());
    };

    let mut applied = false;
    let mut removed_keys = Vec::new();

    pending_map.retain(|key, ops| match ops {
        PendingCollectionOps::StringSet(member_ops) => {
            replay_pending_string_set(disk_entries, key, member_ops, &mut applied)
        }

        PendingCollectionOps::StringDict {
            entries: entry_ops,
            remove_if_empty,
        } => replay_pending_string_dict(
            disk_entries,
            key,
            entry_ops,
            *remove_if_empty,
            &mut applied,
            &mut removed_keys,
        ),

        PendingCollectionOps::IntegerDict(entry_ops) => {
            replay_pending_integer_dict(disk_entries, key, entry_ops, &mut applied)
        }

        PendingCollectionOps::DoubleDict(entry_ops) => {
            replay_pending_double_dict(disk_entries, key, entry_ops, &mut applied)
        }

        PendingCollectionOps::NestedDoubleDict {
            entries: entry_ops,
            remove_empty_outers,
        } => replay_pending_nested_double_dict(
            disk_entries,
            key,
            entry_ops,
            remove_empty_outers,
            &mut applied,
        ),

        PendingCollectionOps::NestedStringDict(entry_ops) => {
            replay_pending_nested_string_dict(disk_entries, key, entry_ops, &mut applied)
        }
    });

    (applied, removed_keys)
}

/// 重放单个 `StringArray` 集合键的成员增删增量，若仍有未冲突保留项则返回 `true`。
pub(super) fn replay_pending_string_set(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    member_ops: &mut BTreeMap<String, (bool, bool)>,
    applied: &mut bool,
) -> bool {
    let mut items = match disk_entries.get(key) {
        Some(MemoryValue::StringArray(arr)) => arr.clone(),
        None => Vec::new(),
        Some(_) => return false,
    };

    let mut key_changed = false;

    member_ops.retain(|member, (base_present, target_present)| {
        let current_present = items.iter().any(|existing| existing == member);

        if current_present != *base_present {
            return false;
        }

        if *target_present {
            if !current_present {
                items.push(member.clone());
                key_changed = true;
            }
        } else if current_present {
            items.retain(|existing| existing != member);
            key_changed = true;
        }

        true
    });

    if key_changed {
        items.sort();
        items.dedup();
        disk_entries.insert(key.to_owned(), MemoryValue::StringArray(items));
        *applied = true;
    }

    !member_ops.is_empty()
}

/// 重放单个 `StringDictionary` 键的子项增量；若启用 `remove_if_empty` 且取空则移除整键。
pub(super) fn replay_pending_string_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut BTreeMap<String, (Option<String>, Option<String>)>,
    remove_if_empty: bool,
    applied: &mut bool,
    removed_keys: &mut Vec<String>,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::StringDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|entry_key, (base_val, target_val)| {
        if map.get(entry_key) != base_val.as_ref() {
            return false;
        }

        match target_val {
            Some(val) => {
                if map.get(entry_key) != Some(val) {
                    map.insert(entry_key.clone(), val.clone());
                    key_changed = true;
                }
            }

            None => {
                if map.remove(entry_key).is_some() {
                    key_changed = true;
                }
            }
        }

        true
    });

    if key_changed {
        *applied = true;

        if remove_if_empty && map.is_empty() {
            disk_entries.remove(key);
            removed_keys.push(key.to_owned());
        } else if had_key || !map.is_empty() {
            disk_entries.insert(key.to_owned(), MemoryValue::StringDictionary(map));
        }
    }

    !entry_ops.is_empty()
}

/// 重放单个 `IntegerDictionary` 键的子项增量。
pub(super) fn replay_pending_integer_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut BTreeMap<String, (Option<i64>, Option<i64>)>,
    applied: &mut bool,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::IntegerDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|entry_key, (base_val, target_val)| {
        if map.get(entry_key).copied() != *base_val {
            return false;
        }

        match target_val {
            Some(val) => {
                if map.insert(entry_key.clone(), *val) != Some(*val) {
                    key_changed = true;
                }
            }

            None => {
                if map.remove(entry_key).is_some() {
                    key_changed = true;
                }
            }
        }

        true
    });

    if key_changed && (had_key || !map.is_empty()) {
        disk_entries.insert(key.to_owned(), MemoryValue::IntegerDictionary(map));
        *applied = true;
    }

    !entry_ops.is_empty()
}

/// 重放单个 `DoubleDictionary` 键的子项增量（支持单调最大值语义合并）。
pub(super) fn replay_pending_double_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut BTreeMap<String, PendingDoubleEntry>,
    applied: &mut bool,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::DoubleDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|entry_key, pending| {
        if pending.monotonic_max
            && let Some(val) = pending.target
        {
            if !val.is_finite() {
                return false;
            }

            if map.get(entry_key).is_some_and(|existing| *existing >= val) {
                return false;
            }

            map.insert(entry_key.clone(), val);
            key_changed = true;
            return true;
        }

        if map.get(entry_key).copied() != pending.base {
            return false;
        }

        match pending.target {
            Some(val) => {
                if !val.is_finite() {
                    return false;
                }

                if map.insert(entry_key.clone(), val) != Some(val) {
                    key_changed = true;
                }
            }

            None => {
                if map.remove(entry_key).is_some() {
                    key_changed = true;
                }
            }
        }

        true
    });

    if key_changed && (had_key || !map.is_empty()) {
        disk_entries.insert(key.to_owned(), MemoryValue::DoubleDictionary(map));
        *applied = true;
    }

    !entry_ops.is_empty()
}

/// 重放单个 `NestedDoubleDictionary` 键的内层子项增量与空外层键清理（支持单调最大值语义合并）。
pub(super) fn replay_pending_nested_double_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut NestedDoublePendingEntries,
    remove_empty_outers: &mut BTreeSet<String>,
    applied: &mut bool,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::NestedDoubleDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|(outer_key, inner_key), pending| {
        let current = map
            .get(outer_key)
            .and_then(|inner| inner.get(inner_key))
            .copied();

        if pending.monotonic_max
            && let Some(val) = pending.target
        {
            if !val.is_finite() {
                return false;
            }

            if current.is_some_and(|existing| existing >= val) {
                return false;
            }

            map.entry(outer_key.clone())
                .or_default()
                .insert(inner_key.clone(), val);
            key_changed = true;
            return true;
        }

        if current != pending.base {
            return false;
        }

        match pending.target {
            Some(val) => {
                if !val.is_finite() {
                    return false;
                }

                if map
                    .entry(outer_key.clone())
                    .or_default()
                    .insert(inner_key.clone(), val)
                    != Some(val)
                {
                    key_changed = true;
                }
            }

            None => {
                if let Some(inner) = map.get_mut(outer_key) {
                    if inner.remove(inner_key).is_some() {
                        key_changed = true;
                    }

                    if inner.is_empty() {
                        map.remove(outer_key);
                    }
                }
            }
        }

        true
    });

    // 仅当目标外层键在磁盘中确为空映射时执行移除，防止误删并发实例新写入的内层项。
    remove_empty_outers.retain(|outer_key| {
        if map.get(outer_key).is_some_and(BTreeMap::is_empty) {
            map.remove(outer_key);
            key_changed = true;
            true
        } else {
            false
        }
    });

    if key_changed && (had_key || !map.is_empty()) {
        disk_entries.insert(key.to_owned(), MemoryValue::NestedDoubleDictionary(map));
        *applied = true;
    }

    !entry_ops.is_empty() || !remove_empty_outers.is_empty()
}

/// 重放单个 `NestedStringDictionary` 键的子项增量。
pub(super) fn replay_pending_nested_string_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut NestedStringPendingEntries,
    applied: &mut bool,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::NestedStringDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|entry_key, (base_val, target_val)| {
        if map.get(entry_key) != base_val.as_ref() {
            return false;
        }

        match target_val {
            Some(val) => {
                if map.get(entry_key) != Some(val) {
                    map.insert(entry_key.clone(), val.clone());
                    key_changed = true;
                }
            }

            None => {
                if map.remove(entry_key).is_some() {
                    key_changed = true;
                }
            }
        }

        true
    });

    if key_changed && (had_key || !map.is_empty()) {
        disk_entries.insert(key.to_owned(), MemoryValue::NestedStringDictionary(map));
        *applied = true;
    }

    !entry_ops.is_empty()
}
