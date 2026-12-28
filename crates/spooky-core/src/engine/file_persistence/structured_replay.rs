//! 结构化 JSON 业务集合（书签、身份档案、自定义工具栏按钮与 PR 关联）的离线增量重放与冲突检测引擎。

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::engine::bookmarks::{
    Bookmark, BookmarkEngine, bookmark_subtree_matches, children_of, collect_bookmark_ids,
    decode_bookmarks_json, find_bookmark, find_bookmark_by_location, find_parent, folder_depth_of,
    remove_bookmarks, subtree_folder_depth, update_bookmark, update_children_of,
};
use crate::engine::credentials::{PullRequestAssociation, PullRequestAssociations};
use crate::engine::hosting_accounts::{HostingAccountsEngine, decode_active_account_ids};
use crate::engine::ports::{
    DecodedLoad, PendingAssociationOp, PendingBookmarkOp, PendingProfileOp, PendingToolbarButtonOp,
    RawDataEntry, StructuredCollectionOp,
};
use crate::engine::profiles::{UserProfile, UserProfilesEngine};
use crate::engine::toolbar::{CustomToolbarButton, CustomToolbarButtonEngine};
use crate::engine::wire::{natural_cmp, uuid_eq_ignore_ascii_case};

use super::wire::MemoryValue;

/// 单个结构化 JSON 键的待重放操作队列及其冲突状态。
#[derive(Debug, Clone, Default)]
pub(crate) struct PendingStructuredQueue {
    /// 按发生顺序排队的待重放结构化操作。
    pub(crate) ops: Vec<StructuredCollectionOp>,

    /// 最近一次重放中是否检测到不可自动合并的冲突操作。
    pub(crate) has_conflict: bool,

    /// 仅用于 `hostingAssociations`：最近一次重放中发生冲突的 `remote_url` 集合。
    pub(crate) conflicted_remotes: HashSet<String>,
}

impl PendingStructuredQueue {
    /// 判断队列是否为空。
    pub(crate) fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// 判断 `hostingAssociations` 队列中指定 `remote_url` 当前是否处于冲突状态。
    pub(crate) fn has_conflict_for_remote(&self, remote_url: &str) -> bool {
        self.conflicted_remotes.contains(remote_url)
    }

    /// 从 `hostingAssociations` 队列中仅移除属于 `remote_url` 的挂起操作与冲突记录，并重算冲突标志。
    pub(crate) fn remove_association_remote(&mut self, remote_url: &str) -> bool {
        let before_ops = self.ops.len();
        self.ops.retain(|op| {
            !matches!(
                op,
                StructuredCollectionOp::PullRequestAssociation(assoc_op)
                    if assoc_op.remote_url == remote_url
            )
        });
        let removed_conflict = self.conflicted_remotes.remove(remote_url);

        if self.ops.is_empty() {
            self.conflicted_remotes.clear();
            self.has_conflict = false;
        } else if removed_conflict {
            self.has_conflict = !self.conflicted_remotes.is_empty();
        }

        self.ops.len() != before_ops || removed_conflict
    }
}

/// 单个分桶在克隆工作副本上推演结构化队列重放后的提交计划。
pub(crate) struct StructuredBucketReplayPlan {
    /// 是否至少有一条挂起操作对工作副本产生了实质写入。
    pub(crate) applied: bool,

    /// 是否至少有一条挂起操作触发了不可自动合并的冲突。
    pub(crate) any_conflict: bool,

    /// 写盘成功后仍需保留在待处理队列中的冲突操作（按业务键分组）。
    pub(crate) remaining_queues: BTreeMap<String, PendingStructuredQueue>,

    /// 本次推演检测到冲突的键集合（即使写盘失败也需将这些键的 `has_conflict` 置为 `true`）。
    pub(crate) conflicted_keys: HashSet<String>,
}

/// 单条结构化操作在工作副本上的推演结果。
enum OpReplayOutcome {
    /// 成功应用到工作副本并产生变更。
    Applied,

    /// 磁盘当前状态已满足目标状态，幂等跳过。
    Idempotent,

    /// 与其他实例并发修改冲突，必须保留在待处理队列并阻止静默丢弃。
    Conflict,
}

/// 在克隆后的分桶工作副本上推演全部结构化待补偿队列，不修改原队列本身以便写盘失败时原样回退；
/// 当调用方已解析当前分桶的有效托管账号集合（含未迁移态允许回退的旧源）时，透传给 `hostingAssociations` 重放。
pub(crate) fn plan_structured_ops_replay_for_bucket(
    working_entries: &mut BTreeMap<String, MemoryValue>,
    queues: Option<&BTreeMap<String, PendingStructuredQueue>>,
    effective_active_accounts: Option<&DecodedLoad<Vec<String>>>,
) -> StructuredBucketReplayPlan {
    let mut plan = StructuredBucketReplayPlan {
        applied: false,
        any_conflict: false,
        remaining_queues: BTreeMap::new(),
        conflicted_keys: HashSet::new(),
    };

    let Some(queues) = queues else {
        return plan;
    };

    for (key, queue) in queues {
        if queue.ops.is_empty() {
            continue;
        }

        let (key_applied, remaining_ops) = match key.as_str() {
            BookmarkEngine::KEY => replay_bookmark_queue(working_entries, key, &queue.ops),
            UserProfilesEngine::KEY => replay_profile_queue(working_entries, key, &queue.ops),
            CustomToolbarButtonEngine::KEY => {
                replay_toolbar_button_queue(working_entries, key, &queue.ops)
            }
            PullRequestAssociations::KEY => replay_association_queue(
                working_entries,
                key,
                &queue.ops,
                effective_active_accounts,
            ),
            _ => (false, queue.ops.clone()),
        };

        if key_applied {
            plan.applied = true;
        }

        if !remaining_ops.is_empty() {
            let conflicted_remotes: HashSet<String> = if key == PullRequestAssociations::KEY {
                remaining_ops
                    .iter()
                    .filter_map(|op| match op {
                        StructuredCollectionOp::PullRequestAssociation(assoc_op) => {
                            Some(assoc_op.remote_url.clone())
                        }
                        _ => None,
                    })
                    .collect()
            } else {
                HashSet::new()
            };

            plan.any_conflict = true;
            plan.conflicted_keys.insert(key.clone());
            plan.remaining_queues.insert(
                key.clone(),
                PendingStructuredQueue {
                    ops: remaining_ops,
                    has_conflict: true,
                    conflicted_remotes,
                },
            );
        }
    }

    plan
}

/// 重放 `repositoryBookmarks` 队列，返回 `(是否修改了工作副本, 冲突保留的操作列表)`。
fn replay_bookmark_queue(
    working_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    ops: &[StructuredCollectionOp],
) -> (bool, Vec<StructuredCollectionOp>) {
    let mut items = match working_entries.get(key) {
        None => Vec::new(),

        Some(MemoryValue::Data { raw_bytes, .. }) => match decode_bookmarks_json(raw_bytes) {
            Some(decoded) => decoded,
            None => return (false, ops.to_vec()),
        },

        Some(_) => return (false, ops.to_vec()),
    };

    let mut applied = false;
    let mut remaining = Vec::new();

    for op in ops {
        let StructuredCollectionOp::Bookmark(bm_op) = op else {
            remaining.push(op.clone());
            continue;
        };

        match apply_pending_bookmark_op(&mut items, bm_op) {
            OpReplayOutcome::Applied => applied = true,
            OpReplayOutcome::Idempotent => {}
            OpReplayOutcome::Conflict => remaining.push(op.clone()),
        }
    }

    if applied {
        if let Ok(encoded) = serde_json::to_vec(&items) {
            working_entries.insert(key.to_owned(), MemoryValue::from_raw_data(encoded));
        } else {
            return (false, ops.to_vec());
        }
    }

    (applied, remaining)
}

/// 在工作书签树上校验并应用单条 `PendingBookmarkOp`。
fn apply_pending_bookmark_op(items: &mut Vec<Bookmark>, op: &PendingBookmarkOp) -> OpReplayOutcome {
    match op {
        PendingBookmarkOp::Add {
            bookmark,
            into_folder,
            at_index,
        } => {
            if let Some(existing) = find_bookmark(items, &bookmark.id) {
                let same_parent = find_parent(items, &bookmark.id, None).flatten() == *into_folder;

                return if existing == bookmark && same_parent {
                    OpReplayOutcome::Idempotent
                } else {
                    OpReplayOutcome::Conflict
                };
            }

            if let Some(location) = bookmark.location.as_ref()
                && find_bookmark_by_location(items, location).is_some()
            {
                return OpReplayOutcome::Conflict;
            }

            if let Some(folder_id) = into_folder.as_deref() {
                let Some(folder) = find_bookmark(items, folder_id) else {
                    return OpReplayOutcome::Conflict;
                };

                if !folder.is_folder() {
                    return OpReplayOutcome::Conflict;
                }

                let Some(depth) = folder_depth_of(items, folder_id) else {
                    return OpReplayOutcome::Conflict;
                };

                if depth.saturating_add(subtree_folder_depth(bookmark))
                    > BookmarkEngine::MAX_FOLDER_DEPTH
                {
                    return OpReplayOutcome::Conflict;
                }
            }

            update_children_of(items, into_folder.as_deref(), |children| {
                let index = at_index.unwrap_or(children.len()).min(children.len());
                children.insert(index, bookmark.clone());
            });

            OpReplayOutcome::Applied
        }

        PendingBookmarkOp::RecordOpened {
            location,
            opened_at,
            target_id,
            fallback_new_bookmark,
        } => {
            if !opened_at.is_finite() {
                return OpReplayOutcome::Idempotent;
            }

            if let Some(expected_id) = target_id.as_deref() {
                // 调用时针对特定既有书签：仅按稳定标识匹配，绝不复活已删书签，也不把旧打开时间污染到同路径新建书签上。
                let Some(existing) = find_bookmark(items, expected_id) else {
                    return OpReplayOutcome::Conflict;
                };

                if existing
                    .last_opened
                    .is_some_and(|current| current >= *opened_at)
                {
                    return OpReplayOutcome::Idempotent;
                }

                update_bookmark(items, expected_id, |bookmark| {
                    bookmark.last_opened = Some(*opened_at);
                });

                return OpReplayOutcome::Applied;
            }

            // 调用时该路径原本无书签：若磁盘现已存在同路径书签则不重复插入，仅按单调语义推进较新打开时间。
            if let Some(existing) = find_bookmark_by_location(items, location) {
                if existing
                    .last_opened
                    .is_some_and(|current| current >= *opened_at)
                {
                    return OpReplayOutcome::Idempotent;
                }

                let existing_id = existing.id.clone();

                update_bookmark(items, &existing_id, |bookmark| {
                    bookmark.last_opened = Some(*opened_at);
                });

                return OpReplayOutcome::Applied;
            }

            if find_bookmark(items, &fallback_new_bookmark.id).is_some() {
                return OpReplayOutcome::Conflict;
            }

            let mut inserted = fallback_new_bookmark.clone();
            inserted.last_opened = Some(*opened_at);
            items.push(inserted);
            OpReplayOutcome::Applied
        }

        PendingBookmarkOp::Relocate {
            id,
            base_location,
            to_canonical,
            base_name,
        } => {
            let Some(existing) = find_bookmark(items, id) else {
                return OpReplayOutcome::Conflict;
            };

            if existing.location.as_ref() == Some(to_canonical) {
                return OpReplayOutcome::Idempotent;
            }

            if existing.location.as_ref() != Some(base_location) {
                return OpReplayOutcome::Conflict;
            }

            if find_bookmark_by_location(items, to_canonical).is_some() {
                return OpReplayOutcome::Conflict;
            }

            let default_name = base_location.leaf_name().to_owned();
            let canonical_name = to_canonical.leaf_name().to_owned();

            update_bookmark(items, id, |bookmark| {
                bookmark.location = Some(to_canonical.clone());

                if bookmark.name == default_name && bookmark.name == *base_name {
                    bookmark.name = canonical_name.clone();
                }
            });

            OpReplayOutcome::Applied
        }

        PendingBookmarkOp::Rename {
            id,
            base_name,
            to_name,
        } => {
            let Some(existing) = find_bookmark(items, id) else {
                return OpReplayOutcome::Conflict;
            };

            if existing.name == *to_name {
                return OpReplayOutcome::Idempotent;
            }

            if existing.name != *base_name {
                return OpReplayOutcome::Conflict;
            }

            update_bookmark(items, id, |bookmark| {
                bookmark.name = to_name.clone();
            });

            OpReplayOutcome::Applied
        }

        PendingBookmarkOp::Move {
            ids,
            base_parents,
            into_folder,
            at_index,
        } => {
            if ids.is_empty() {
                return OpReplayOutcome::Idempotent;
            }

            for (id, expected_parent) in base_parents {
                let Some(actual_parent) = find_parent(items, id, None) else {
                    return OpReplayOutcome::Conflict;
                };

                if actual_parent != *expected_parent {
                    return OpReplayOutcome::Conflict;
                }
            }

            if ids.iter().any(|id| find_bookmark(items, id).is_none()) {
                return OpReplayOutcome::Conflict;
            }

            if !BookmarkEngine::can_move_in(items, ids, into_folder.as_deref()) {
                return OpReplayOutcome::Conflict;
            }

            let moving: HashSet<&str> = ids.iter().map(String::as_str).collect();
            let siblings = children_of(items, into_folder.as_deref());
            let target = at_index.unwrap_or(siblings.len()).min(siblings.len());

            // 扣减插入点前方被移走的同级项计数，防止目标位置错位。
            let shift = siblings[..target]
                .iter()
                .filter(|item| moving.contains(item.id.as_str()))
                .count();

            let removed = remove_bookmarks(items, &moving);

            update_children_of(items, into_folder.as_deref(), |children| {
                let insert_at = target.saturating_sub(shift).min(children.len());
                children.splice(insert_at..insert_at, removed);
            });

            OpReplayOutcome::Applied
        }

        PendingBookmarkOp::Delete { targets } => {
            let mut ids_to_remove = HashSet::new();

            // 先全量核对全部删除目标，确保任一目标已发生并发变动或子项被移出时整批拒绝。
            for target in targets {
                if let Some(current) = find_bookmark(items, &target.bookmark.id) {
                    let current_parent = find_parent(items, &target.bookmark.id, None).flatten();

                    if current_parent != target.parent_id
                        || !bookmark_subtree_matches(current, &target.bookmark)
                    {
                        return OpReplayOutcome::Conflict;
                    }

                    ids_to_remove.insert(target.bookmark.id.as_str());
                } else {
                    // 根目标已不存在时，核对快照内全部后代节点是否仍存在于树的其它位置，避免漏检移出子项。
                    let mut subtree_ids = HashSet::new();
                    collect_bookmark_ids(&target.bookmark, &mut subtree_ids);

                    if subtree_ids
                        .iter()
                        .any(|descendant_id| find_bookmark(items, descendant_id).is_some())
                    {
                        return OpReplayOutcome::Conflict;
                    }
                }
            }

            if ids_to_remove.is_empty() {
                return OpReplayOutcome::Idempotent;
            }

            let removed = remove_bookmarks(items, &ids_to_remove);

            if removed.is_empty() {
                OpReplayOutcome::Idempotent
            } else {
                OpReplayOutcome::Applied
            }
        }

        PendingBookmarkOp::SortChildren { of_folder } => {
            if let Some(folder_id) = of_folder.as_deref()
                && !find_bookmark(items, folder_id).is_some_and(Bookmark::is_folder)
            {
                return OpReplayOutcome::Conflict;
            }

            let mut changed = false;

            update_children_of(items, of_folder.as_deref(), |children| {
                let before: Vec<String> = children.iter().map(|item| item.id.clone()).collect();
                children.sort_by(|left, right| {
                    natural_cmp(&left.display_name(), &right.display_name())
                });
                let after: Vec<String> = children.iter().map(|item| item.id.clone()).collect();
                changed = before != after;
            });

            if changed {
                OpReplayOutcome::Applied
            } else {
                OpReplayOutcome::Idempotent
            }
        }
    }
}

/// 重放 `userProfiles` 队列，返回 `(是否修改了工作副本, 冲突保留的操作列表)`。
fn replay_profile_queue(
    working_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    ops: &[StructuredCollectionOp],
) -> (bool, Vec<StructuredCollectionOp>) {
    let mut items = match working_entries.get(key) {
        None => Vec::new(),

        Some(MemoryValue::Data { raw_bytes, .. }) => {
            match serde_json::from_slice::<Vec<UserProfile>>(raw_bytes) {
                Ok(decoded) => decoded,
                Err(_) => return (false, ops.to_vec()),
            }
        }

        Some(_) => return (false, ops.to_vec()),
    };

    let mut applied = false;
    let mut remaining = Vec::new();

    for op in ops {
        let StructuredCollectionOp::UserProfile(profile_op) = op else {
            remaining.push(op.clone());
            continue;
        };

        match apply_pending_profile_op(&mut items, profile_op) {
            OpReplayOutcome::Applied => applied = true,
            OpReplayOutcome::Idempotent => {}
            OpReplayOutcome::Conflict => remaining.push(op.clone()),
        }
    }

    if applied {
        if let Ok(encoded) = serde_json::to_vec(&items) {
            working_entries.insert(key.to_owned(), MemoryValue::from_raw_data(encoded));
        } else {
            return (false, ops.to_vec());
        }
    }

    (applied, remaining)
}

/// 在工作身份档案列表上校验重复与基线后应用单条 `PendingProfileOp`。
fn apply_pending_profile_op(
    items: &mut Vec<UserProfile>,
    op: &PendingProfileOp,
) -> OpReplayOutcome {
    match op {
        PendingProfileOp::Save { base, next } => {
            if UserProfilesEngine::find_duplicate(next, items).is_some() {
                return OpReplayOutcome::Conflict;
            }

            let existing_pos = items
                .iter()
                .position(|item| item.id.eq_ignore_ascii_case(&next.id));

            match (base, existing_pos) {
                (None, None) => {
                    items.push(next.clone());
                    OpReplayOutcome::Applied
                }

                (None, Some(pos)) => {
                    if items[pos] == *next {
                        OpReplayOutcome::Idempotent
                    } else {
                        OpReplayOutcome::Conflict
                    }
                }

                (Some(_), None) => OpReplayOutcome::Conflict,

                (Some(expected_base), Some(pos)) => {
                    if items[pos] == *next {
                        OpReplayOutcome::Idempotent
                    } else if items[pos] == *expected_base {
                        items[pos] = next.clone();
                        OpReplayOutcome::Applied
                    } else {
                        OpReplayOutcome::Conflict
                    }
                }
            }
        }

        PendingProfileOp::Delete { id, base } => {
            let Some(pos) = items
                .iter()
                .position(|item| item.id.eq_ignore_ascii_case(id))
            else {
                return OpReplayOutcome::Idempotent;
            };

            if items[pos] != *base {
                return OpReplayOutcome::Conflict;
            }

            items.remove(pos);
            OpReplayOutcome::Applied
        }
    }
}

/// 重放 `customToolbarButtons` 队列，返回 `(是否修改了工作副本, 冲突保留的操作列表)`。
fn replay_toolbar_button_queue(
    working_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    ops: &[StructuredCollectionOp],
) -> (bool, Vec<StructuredCollectionOp>) {
    let mut items = match working_entries.get(key) {
        None => Vec::new(),

        Some(MemoryValue::Data { raw_bytes, .. }) => {
            match serde_json::from_slice::<Vec<CustomToolbarButton>>(raw_bytes) {
                Ok(decoded) => decoded,
                Err(_) => return (false, ops.to_vec()),
            }
        }

        Some(_) => return (false, ops.to_vec()),
    };

    let mut applied = false;
    let mut remaining = Vec::new();

    for op in ops {
        let StructuredCollectionOp::ToolbarButton(button_op) = op else {
            remaining.push(op.clone());
            continue;
        };

        match apply_pending_toolbar_button_op(&mut items, button_op) {
            OpReplayOutcome::Applied => applied = true,
            OpReplayOutcome::Idempotent => {}
            OpReplayOutcome::Conflict => remaining.push(op.clone()),
        }
    }

    if applied {
        if let Ok(encoded) = serde_json::to_vec(&items) {
            working_entries.insert(key.to_owned(), MemoryValue::from_raw_data(encoded));
        } else {
            return (false, ops.to_vec());
        }
    }

    (applied, remaining)
}

/// 在工作工具栏按钮列表上校验基线后应用单条 `PendingToolbarButtonOp`。
fn apply_pending_toolbar_button_op(
    items: &mut Vec<CustomToolbarButton>,
    op: &PendingToolbarButtonOp,
) -> OpReplayOutcome {
    match op {
        PendingToolbarButtonOp::Save { base, next } => {
            let existing_pos = items
                .iter()
                .position(|item| item.id.eq_ignore_ascii_case(&next.id));

            match (base, existing_pos) {
                (None, None) => {
                    items.push(next.clone());
                    OpReplayOutcome::Applied
                }

                (None, Some(pos)) => {
                    if items[pos] == *next {
                        OpReplayOutcome::Idempotent
                    } else {
                        OpReplayOutcome::Conflict
                    }
                }

                (Some(_), None) => OpReplayOutcome::Conflict,

                (Some(expected_base), Some(pos)) => {
                    if items[pos] == *next {
                        OpReplayOutcome::Idempotent
                    } else if items[pos] == *expected_base {
                        items[pos] = next.clone();
                        OpReplayOutcome::Applied
                    } else {
                        OpReplayOutcome::Conflict
                    }
                }
            }
        }

        PendingToolbarButtonOp::Delete { id, base } => {
            let Some(pos) = items
                .iter()
                .position(|item| item.id.eq_ignore_ascii_case(id))
            else {
                return OpReplayOutcome::Idempotent;
            };

            if items[pos] != *base {
                return OpReplayOutcome::Conflict;
            }

            items.remove(pos);
            OpReplayOutcome::Applied
        }
    }
}

/// 从同分桶 `working_entries` 解码活跃托管账号 ID 列表，供纯分桶上下文校验账号有效性。
pub(crate) fn active_account_ids_in_entries(
    working_entries: &BTreeMap<String, MemoryValue>,
) -> DecodedLoad<Vec<String>> {
    match working_entries.get(HostingAccountsEngine::KEY) {
        None => DecodedLoad::Missing,
        Some(MemoryValue::Data { raw_bytes, .. }) => {
            decode_active_account_ids(RawDataEntry::Bytes(raw_bytes.as_slice()))
        }
        Some(_) => DecodedLoad::Corrupted,
    }
}

/// 核对单条待重放关联的目标账号在有效托管账号视图中是否仍然有效；解除关联（`target == None`）始终允许。
fn association_target_account_is_valid(
    op: &PendingAssociationOp,
    active_accounts: &DecodedLoad<Vec<String>>,
) -> bool {
    let Some(target) = op.target.as_ref() else {
        return true;
    };

    match active_accounts {
        DecodedLoad::Valid(ids) => ids
            .iter()
            .any(|id| uuid_eq_ignore_ascii_case(id, &target.account)),

        DecodedLoad::Missing => !op.require_active_account,

        DecodedLoad::Corrupted => false,
    }
}

/// 重放 `hostingAssociations` 队列，按 `remote_url` 独立合并非冲突项，并拒绝将指向已删账号的关联落盘。
fn replay_association_queue(
    working_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    ops: &[StructuredCollectionOp],
    effective_active_accounts: Option<&DecodedLoad<Vec<String>>>,
) -> (bool, Vec<StructuredCollectionOp>) {
    let mut map = match working_entries.get(key) {
        None => HashMap::new(),

        Some(MemoryValue::Data { raw_bytes, .. }) => {
            match serde_json::from_slice::<HashMap<String, PullRequestAssociation>>(raw_bytes) {
                Ok(decoded) => decoded,
                Err(_) => return (false, ops.to_vec()),
            }
        }

        Some(_) => return (false, ops.to_vec()),
    };

    let fallback_active_accounts;
    let active_accounts = match effective_active_accounts {
        Some(resolved) => resolved,
        None => {
            fallback_active_accounts = active_account_ids_in_entries(working_entries);
            &fallback_active_accounts
        }
    };
    let mut applied = false;
    let mut remaining = Vec::new();

    for op in ops {
        let StructuredCollectionOp::PullRequestAssociation(assoc_op) = op else {
            remaining.push(op.clone());
            continue;
        };

        match apply_pending_association_op(&mut map, assoc_op, active_accounts) {
            OpReplayOutcome::Applied => applied = true,
            OpReplayOutcome::Idempotent => {}
            OpReplayOutcome::Conflict => remaining.push(op.clone()),
        }
    }

    if applied {
        if let Ok(encoded) = serde_json::to_vec(&map) {
            working_entries.insert(key.to_owned(), MemoryValue::from_raw_data(encoded));
        } else {
            return (false, ops.to_vec());
        }
    }

    (applied, remaining)
}

/// 按磁盘最新分桶状态及有效托管账号视图筛选 `hostingAssociations` 待写队列中仍有效且尚未落盘的无冲突操作，
/// 剔除已冲突（含基线过期与目标账号已删）及已幂等落盘的操作。
pub(crate) fn keep_unconflicted_pending_association_ops(
    disk_entries: &BTreeMap<String, MemoryValue>,
    ops: &[StructuredCollectionOp],
    effective_active_accounts: Option<&DecodedLoad<Vec<String>>>,
) -> Option<Vec<StructuredCollectionOp>> {
    let mut map = match disk_entries.get(PullRequestAssociations::KEY) {
        None => HashMap::new(),

        Some(MemoryValue::Data { raw_bytes, .. }) => {
            serde_json::from_slice::<HashMap<String, PullRequestAssociation>>(raw_bytes).ok()?
        }

        Some(_) => return None,
    };

    let fallback_active_accounts;
    let active_accounts = match effective_active_accounts {
        Some(resolved) => resolved,
        None => {
            fallback_active_accounts = active_account_ids_in_entries(disk_entries);
            &fallback_active_accounts
        }
    };
    let mut kept = Vec::new();

    for op in ops {
        let StructuredCollectionOp::PullRequestAssociation(assoc_op) = op else {
            continue;
        };

        if matches!(
            apply_pending_association_op(&mut map, assoc_op, active_accounts),
            OpReplayOutcome::Applied
        ) {
            kept.push(op.clone());
        }
    }

    Some(kept)
}

/// 在从磁盘重读的 `HostingAccounts` 分桶条目上，仅叠加当前队列里未标记冲突的本地 `hostingAssociations` 待写操作，
/// 使其他实例对无关远端的写入立即反映在内存视图中且不丢失本地待写项。
pub(crate) fn overlay_unconflicted_associations_on_disk(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    queue: &PendingStructuredQueue,
    effective_active_accounts: Option<&DecodedLoad<Vec<String>>>,
) {
    let unconflicted_ops: Vec<StructuredCollectionOp> = queue
        .ops
        .iter()
        .filter(|op| match op {
            StructuredCollectionOp::PullRequestAssociation(assoc_op) => {
                !queue.conflicted_remotes.contains(&assoc_op.remote_url)
            }
            _ => !queue.has_conflict,
        })
        .cloned()
        .collect();

    if unconflicted_ops.is_empty() {
        return;
    }

    let _ = replay_association_queue(
        disk_entries,
        PullRequestAssociations::KEY,
        &unconflicted_ops,
        effective_active_accounts,
    );
}

/// 按单个 `remote_url` 校验活跃账号与基线并应用 `PendingAssociationOp`。
fn apply_pending_association_op(
    map: &mut HashMap<String, PullRequestAssociation>,
    op: &PendingAssociationOp,
    active_accounts: &DecodedLoad<Vec<String>>,
) -> OpReplayOutcome {
    if !association_target_account_is_valid(op, active_accounts) {
        return OpReplayOutcome::Conflict;
    }

    let current = map.get(&op.remote_url);

    if current == op.target.as_ref() {
        return OpReplayOutcome::Idempotent;
    }

    if current != op.base.as_ref() {
        return OpReplayOutcome::Conflict;
    }

    match &op.target {
        Some(value) => {
            map.insert(op.remote_url.clone(), value.clone());
        }

        None => {
            map.remove(&op.remote_url);
        }
    }

    OpReplayOutcome::Applied
}
