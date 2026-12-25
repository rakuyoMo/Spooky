//! 分支整理的分支提取、基准回退、筛选、子序列搜索、自然排序与归档建议纯函数。

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::hosting::{PullRequest, PullRequestState};
use crate::references::comparison::{BranchComparison, MergePreview};
use crate::references::snapshot::{BranchCondition, ReferenceSnapshot, RepositoryReference};

use super::super::storage::BranchArchivingEngine;
use super::super::wire::natural_cmp;
use super::{BranchesReviewFilter, BranchesReviewList, BranchesReviewListItem, BranchesReviewSort};

/// 用户未显式指定基准时默认回退的分支短名，按优先顺序排列。
pub const DEFAULT_BASE_NAMES: [&str; 5] = ["next", "develop", "dev", "main", "master"];

/// 远端分支完整引用名前缀。
const REMOTES_PREFIX: &str = "refs/remotes/";

/// `origin` 远端分支完整引用名前缀。
const ORIGIN_REMOTES_PREFIX: &str = "refs/remotes/origin/";

/// 提取可供分支整理对照的全部本地分支，保持快照原有顺序。
pub fn local_branches(snapshot: Option<&ReferenceSnapshot>) -> Vec<RepositoryReference> {
    let Some(snapshot) = snapshot else {
        return Vec::new();
    };

    snapshot
        .references
        .iter()
        .filter(|reference| reference.is_local())
        .cloned()
        .collect()
}

/// 提取可供分支整理对照的 `origin` 远端分支，排除符号引用（如 `origin/HEAD`）与非 `origin` 远端。
pub fn origin_remote_branches(snapshot: Option<&ReferenceSnapshot>) -> Vec<RepositoryReference> {
    let Some(snapshot) = snapshot else {
        return Vec::new();
    };

    snapshot
        .references
        .iter()
        .filter(|reference| {
            reference.is_remote()
                && reference.symbolic_target.is_none()
                && reference.id.starts_with(ORIGIN_REMOTES_PREFIX)
        })
        .cloned()
        .collect()
}

/// 解析分支在远端上的短名：
/// - 远端分支按 `snapshot.remotes` 最长名称剥去 `refs/remotes/<remote>/`（兜底剥去 `refs/remotes/<first_segment>/`）；
/// - 本地分支若有 `refs/remotes/` 上游则按同样规则剥去前缀，否则返回 `reference.name()`。
pub fn remote_branch_name(
    reference: &RepositoryReference,
    snapshot: Option<&ReferenceSnapshot>,
) -> String {
    let remotes = snapshot.map_or(&[][..], |snap| snap.remotes.as_slice());

    if reference.is_remote() {
        return strip_remote_prefix(&reference.id, remotes)
            .unwrap_or_else(|| reference.name())
            .to_owned();
    }

    if let Some(upstream) = reference.upstream.as_deref()
        && upstream.starts_with(REMOTES_PREFIX)
        && let Some(stripped) = strip_remote_prefix(upstream, remotes)
    {
        return stripped.to_owned();
    }

    reference.name().to_owned()
}

/// 解析当前生效的基准分支：
/// 1. 用户显式指定的 `selected_base` 仍在候选池（本地 + `origin` 远端，本地优先）时直接返回；
/// 2. 有本地分支时依次查找默认基准名 → 当前 `head` → 首个本地分支；
/// 3. 无本地分支时依次查找 `origin` 下的默认基准名 → 首个 `origin` 远端分支。
pub fn resolve_base(
    snapshot: Option<&ReferenceSnapshot>,
    selected_base: Option<&str>,
    head: Option<&str>,
) -> Option<RepositoryReference> {
    let locals = local_branches(snapshot);
    let remotes = origin_remote_branches(snapshot);

    if let Some(selected) = selected_base
        && let Some(found) = locals
            .iter()
            .chain(remotes.iter())
            .find(|reference| reference.id == selected)
    {
        return Some(found.clone());
    }

    if !locals.is_empty() {
        for name in DEFAULT_BASE_NAMES {
            if let Some(found) = locals.iter().find(|reference| {
                reference
                    .id
                    .strip_prefix("refs/heads/")
                    .is_some_and(|short| short == name)
            }) {
                return Some(found.clone());
            }
        }

        if let Some(head_name) = head
            && let Some(found) = locals
                .iter()
                .find(|reference| reference.name() == head_name)
        {
            return Some(found.clone());
        }

        return locals.into_iter().next();
    }

    for name in DEFAULT_BASE_NAMES {
        if let Some(found) = remotes.iter().find(|reference| {
            reference
                .id
                .strip_prefix(ORIGIN_REMOTES_PREFIX)
                .is_some_and(|short| short == name)
        }) {
            return Some(found.clone());
        }
    }

    remotes.into_iter().next()
}

/// 统计当前快照中剔除基准分支后的候选分支总数。
pub fn candidate_item_count(
    snapshot: Option<&ReferenceSnapshot>,
    selected_base: Option<&str>,
    head: Option<&str>,
) -> usize {
    let locals = local_branches(snapshot);
    let remotes = origin_remote_branches(snapshot);
    let total = locals.len() + remotes.len();
    let has_base = resolve_base(snapshot, selected_base, head).is_some();

    total.saturating_sub(usize::from(has_base))
}

/// 不区分大小写的子序列匹配：纯 ASCII 走零分配字节快路径，非 ASCII 走 Unicode 小写通用路径。
pub fn is_case_insensitive_subsequence(needle: &str, haystack: &str) -> bool {
    if needle.is_empty() {
        return true;
    }

    if needle.is_ascii() && haystack.is_ascii() {
        return is_ascii_case_insensitive_subsequence(needle.as_bytes(), haystack.as_bytes());
    }

    let lowered_needle = needle.to_lowercase();
    let lowered_haystack = haystack.to_lowercase();
    is_char_subsequence(&lowered_needle, &lowered_haystack)
}

/// 判断单条分支整理项是否满足指定表头筛选项。
pub fn matches_filter(
    item: &BranchesReviewListItem,
    filter: BranchesReviewFilter,
    stale_months: i64,
    knows_pull_requests: bool,
    now_unix_secs: f64,
) -> bool {
    // 远端分支缺少预建整理状态时，按顶端提交时间构造临时条件计算陈旧状态。
    let fallback_condition;
    let condition = match item.condition.as_ref() {
        Some(existing) => existing,

        None => {
            fallback_condition = BranchCondition {
                last_updated: item.reference.timestamp,
                missing_upstream: None,
                is_base: false,
            };

            &fallback_condition
        }
    };

    let is_stale = BranchArchivingEngine::is_branch_stale(condition, stale_months, now_unix_secs);

    match filter {
        BranchesReviewFilter::All => true,
        BranchesReviewFilter::Active => !is_stale,
        BranchesReviewFilter::Stale => is_stale,

        BranchesReviewFilter::TrackingError => {
            item.is_local
                && item
                    .condition
                    .as_ref()
                    .is_some_and(BranchCondition::has_tracking_error)
        }

        BranchesReviewFilter::Mergeable => matches!(
            item.comparison.as_ref().map(|comp| &comp.merge),
            Some(MergePreview::Clean)
        ),

        BranchesReviewFilter::MergeConflicts => matches!(
            item.comparison.as_ref().map(|comp| &comp.merge),
            Some(MergePreview::Conflicts(_))
        ),

        BranchesReviewFilter::WithPullRequest => {
            knows_pull_requests
                && item
                    .pull_request
                    .as_ref()
                    .is_some_and(|pr| pr.state == PullRequestState::Open)
        }

        BranchesReviewFilter::WithoutPullRequest => {
            knows_pull_requests
                && item
                    .pull_request
                    .as_ref()
                    .is_none_or(|pr| pr.state != PullRequestState::Open)
        }
    }
}

/// 按当前快照、比较结果、表头筛选、分支名子序列搜索与排序规则构造列表及本地 / 远端分组计数。
#[allow(clippy::too_many_arguments)]
pub fn build_list(
    snapshot: Option<&ReferenceSnapshot>,
    base_id: Option<&str>,
    comparisons: &HashMap<String, BranchComparison>,
    branch_search_text: &str,
    conditions: &HashMap<String, BranchCondition>,
    filter: BranchesReviewFilter,
    sort: BranchesReviewSort,
    ascending: bool,
    stale_months: i64,
    pull_requests: Option<&HashMap<String, PullRequest>>,
    now_unix_secs: f64,
) -> BranchesReviewList {
    let knows_pull_requests = pull_requests.is_some();
    let needle_is_empty = branch_search_text.is_empty();
    let needle_is_ascii = branch_search_text.is_ascii();

    // 仅在非空且非纯 ASCII 时预转一次小写，避免对候选列表逐条重复分配。
    let lowered_needle = if !needle_is_empty && !needle_is_ascii {
        Some(branch_search_text.to_lowercase())
    } else {
        None
    };

    let candidates = local_branches(snapshot)
        .into_iter()
        .chain(origin_remote_branches(snapshot));

    let mut items: Vec<BranchesReviewListItem> = candidates
        .filter(|reference| base_id != Some(reference.id.as_str()))
        .map(|reference| {
            let is_local = reference.is_local();
            let remote_name = remote_branch_name(&reference, snapshot);
            let comparison = comparisons.get(&reference.id).cloned();
            let condition = conditions.get(&reference.id).cloned();
            let pull_request = pull_requests.and_then(|map| map.get(&remote_name).cloned());

            BranchesReviewListItem {
                reference,
                is_local,
                remote_branch_name: remote_name,
                comparison,
                condition,
                pull_request,
            }
        })
        .filter(|item| {
            matches_filter(
                item,
                filter,
                stale_months,
                knows_pull_requests,
                now_unix_secs,
            )
        })
        .filter(|item| {
            if needle_is_empty {
                return true;
            }

            let name = item.reference.name();

            if needle_is_ascii && name.is_ascii() {
                is_ascii_case_insensitive_subsequence(
                    branch_search_text.as_bytes(),
                    name.as_bytes(),
                )
            } else {
                let target_needle = lowered_needle
                    .as_deref()
                    .map(str::to_owned)
                    .unwrap_or_else(|| branch_search_text.to_lowercase());
                let lowered_name = name.to_lowercase();
                is_char_subsequence(&target_needle, &lowered_name)
            }
        })
        .collect();

    sort_items(&mut items, sort, ascending);

    let local_count = items.iter().filter(|item| item.is_local).count();
    let remote_count = items.len().saturating_sub(local_count);

    BranchesReviewList {
        items,
        local_count,
        remote_count,
    }
}

/// 筛选建议归档的本地分支：已在托管服务合并且无后续新提交，或满足陈旧阈值；远端分支永不入选。
pub fn archive_candidates(
    snapshot: Option<&ReferenceSnapshot>,
    automatic: bool,
    conditions: &HashMap<String, BranchCondition>,
    stale_months: i64,
    pull_requests: Option<&HashMap<String, PullRequest>>,
    now_unix_secs: f64,
) -> Vec<RepositoryReference> {
    let Some(snapshot) = snapshot else {
        return Vec::new();
    };

    let mut merged_on_server = HashSet::new();

    if let Some(pr_map) = pull_requests {
        for reference in &snapshot.references {
            if !reference.is_local() {
                continue;
            }

            let remote_name = remote_branch_name(reference, Some(snapshot));

            if let Some(pr) = pr_map.get(&remote_name)
                && pr.state == PullRequestState::Merged
                && pr.source.sha == reference.object_id
            {
                merged_on_server.insert(reference.id.clone());
            }
        }
    }

    BranchArchivingEngine::candidates(
        snapshot,
        conditions,
        stale_months,
        automatic,
        &merged_on_server,
        now_unix_secs,
    )
}

/// 从 `refs/remotes/...` 完整引用名中按最长远端名剥去 `refs/remotes/<remote>/`，缺失配置时兜底剥去首段。
fn strip_remote_prefix<'a>(full_ref: &'a str, remotes: &[String]) -> Option<&'a str> {
    let after_remotes = full_ref.strip_prefix(REMOTES_PREFIX)?;

    // 按最长远端名称优先匹配，正确处理包含斜杠的远端名（如 `team/origin`）。
    let longest_remote = remotes
        .iter()
        .filter(|remote| {
            after_remotes
                .strip_prefix(remote.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|remote| remote.len());

    if let Some(remote) = longest_remote {
        return after_remotes
            .strip_prefix(remote.as_str())
            .and_then(|rest| rest.strip_prefix('/'));
    }

    // 远端列表未包含该名称时，兜底剥去首个斜杠前的主机段。
    let (_, branch_part) = after_remotes.split_once('/')?;

    if branch_part.is_empty() {
        return None;
    }

    Some(branch_part)
}

/// 按排序属性与升降序排列列表；同值时始终按 `reference.id` 升序决胜，确保排序稳定。
fn sort_items(items: &mut [BranchesReviewListItem], sort: BranchesReviewSort, ascending: bool) {
    items.sort_by(|lhs, rhs| {
        let primary = match sort {
            BranchesReviewSort::Name => natural_cmp(lhs.reference.name(), rhs.reference.name()),
            BranchesReviewSort::Date => {
                compare_timestamps(lhs.reference.timestamp, rhs.reference.timestamp)
            }
        };

        if primary == Ordering::Equal {
            return lhs.reference.id.cmp(&rhs.reference.id);
        }

        if ascending {
            primary
        } else {
            primary.reverse()
        }
    });
}

/// 比较可选 Unix 秒时间戳，`None` 或非有限值排在最前（等价于 `.distantPast`）。
fn compare_timestamps(left: Option<f64>, right: Option<f64>) -> Ordering {
    let left_valid = left.filter(|value| value.is_finite());
    let right_valid = right.filter(|value| value.is_finite());

    match (left_valid, right_valid) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(lhs), Some(rhs)) => lhs.total_cmp(&rhs),
    }
}

/// 纯 ASCII 零分配不区分大小写子序列匹配。
fn is_ascii_case_insensitive_subsequence(needle: &[u8], haystack: &[u8]) -> bool {
    let mut needle_index = 0;

    for &byte in haystack {
        if byte.eq_ignore_ascii_case(&needle[needle_index]) {
            needle_index += 1;

            if needle_index == needle.len() {
                return true;
            }
        }
    }

    needle_index == needle.len()
}

/// 判断已转小写的 `needle` 是否为 `haystack` 的字符子序列。
fn is_char_subsequence(needle: &str, haystack: &str) -> bool {
    let mut remaining = needle.chars();

    let Some(mut expected) = remaining.next() else {
        return true;
    };

    for ch in haystack.chars() {
        if ch == expected {
            match remaining.next() {
                Some(next) => expected = next,
                None => return true,
            }
        }
    }

    false
}

// ============================================================================
// 紧凑小端二进制索引规划（零大对象跨 FFI 拷贝热路径）
// ============================================================================

/// 紧凑二进制解码后的单条条件轻量化记录。
struct PackedConditionMeta {
    /// 最后更新时间（Unix 纪元秒数）。
    last_updated: Option<f64>,

    /// 是否存在缺失上游的跟踪错误。
    has_missing_upstream: bool,

    /// 是否为基准分支。
    is_base: bool,
}

/// 紧凑小端二进制读取游标。
struct PackedReadCursor<'a> {
    /// 原始字节切片。
    bytes: &'a [u8],

    /// 当前读取偏移。
    offset: usize,
}

impl<'a> PackedReadCursor<'a> {
    /// 从字节切片构造游标。
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    /// 返回剩余可读字节数。
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    /// 读取 1 字节。
    fn read_u8(&mut self) -> Option<u8> {
        let value = *self.bytes.get(self.offset)?;
        self.offset += 1;
        Some(value)
    }

    /// 读取小端 `u32`。
    fn read_u32(&mut self) -> Option<u32> {
        let slice = self.read_bytes(4)?;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    /// 读取小端 `i64`。
    fn read_i64(&mut self) -> Option<i64> {
        let slice = self.read_bytes(8)?;
        Some(i64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    /// 读取小端 `f64`。
    fn read_f64(&mut self) -> Option<f64> {
        let slice = self.read_bytes(8)?;
        Some(f64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    /// 零拷贝读取定长字节切片。
    fn read_bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(len)?;

        if end > self.bytes.len() {
            return None;
        }

        let slice = &self.bytes[self.offset..end];
        self.offset = end;
        Some(slice)
    }

    /// 读取 `u32` 长度前缀 UTF-8 字节切片。
    fn read_len_prefixed(&mut self) -> Option<&'a [u8]> {
        let len = self.read_u32()? as usize;
        self.read_bytes(len)
    }
}

/// 紧凑小端二进制版列表筛选、搜索与排序：零大对象跨 FFI 拷贝，仅返回 `snapshot.references` 下标与按需远端短名。
///
/// 输入布局：
/// - `filter: u8`（0..=7）、`sort: u8`（0 = Name, 1 = Date）、`ascending: u8`
/// - `stale_months: i64`、`now_unix_secs: f64`、`flags: u8`（bit 0 = knows_pull_requests，bit 1 = needs_remote_names）
/// - `condition_count: u32` + 每条 `(ref_id_len + bytes, has_last_updated: u8, last_updated: f64, cond_flags: u8)`
/// - `open_pr_count: u32` + 每条 `(branch_name_len + bytes)`
///
/// 输出布局：
/// - `item_count: u32`
/// - 每项：`ref_index: u32`；当 `needs_remote_names` 置位时紧跟 `remote_name_len: u32`（`u32::MAX` 表示等于 `reference.name()`）+ UTF-8 字节。
pub fn build_list_indices_packed<'a>(
    snapshot: Option<&'a ReferenceSnapshot>,
    base_id: Option<&str>,
    comparisons: &HashMap<String, BranchComparison>,
    branch_search_text: &str,
    input: &[u8],
) -> Vec<u8> {
    let Some(snapshot) = snapshot else {
        return 0_u32.to_le_bytes().to_vec();
    };

    let mut cursor = PackedReadCursor::new(input);

    let Some(filter_tag) = cursor.read_u8() else {
        return Vec::new();
    };
    let Some(sort_tag) = cursor.read_u8() else {
        return Vec::new();
    };
    let Some(ascending) = cursor.read_u8().map(|v| v != 0) else {
        return Vec::new();
    };
    let Some(stale_months) = cursor.read_i64() else {
        return Vec::new();
    };
    let Some(now_unix_secs) = cursor.read_f64() else {
        return Vec::new();
    };
    let Some(flags) = cursor.read_u8() else {
        return Vec::new();
    };

    let filter = match filter_tag {
        0 => BranchesReviewFilter::All,
        1 => BranchesReviewFilter::Stale,
        2 => BranchesReviewFilter::Active,
        3 => BranchesReviewFilter::TrackingError,
        4 => BranchesReviewFilter::Mergeable,
        5 => BranchesReviewFilter::MergeConflicts,
        6 => BranchesReviewFilter::WithPullRequest,
        7 => BranchesReviewFilter::WithoutPullRequest,
        _ => return Vec::new(),
    };
    let sort = match sort_tag {
        0 => BranchesReviewSort::Name,
        1 => BranchesReviewSort::Date,
        _ => return Vec::new(),
    };
    let knows_pull_requests = (flags & (1 << 0)) != 0;
    let needs_remote_names = (flags & (1 << 1)) != 0;

    let Some(cond_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if cond_count > cursor.remaining() / 14 {
        return Vec::new();
    }

    let mut conditions: HashMap<&[u8], PackedConditionMeta> = HashMap::with_capacity(cond_count);

    for _ in 0..cond_count {
        let Some(ref_id) = cursor.read_len_prefixed() else {
            return Vec::new();
        };
        let Some(has_last_updated) = cursor.read_u8() else {
            return Vec::new();
        };
        let Some(last_updated_val) = cursor.read_f64() else {
            return Vec::new();
        };
        let Some(cond_flags) = cursor.read_u8() else {
            return Vec::new();
        };

        conditions.insert(
            ref_id,
            PackedConditionMeta {
                last_updated: (has_last_updated != 0).then_some(last_updated_val),
                has_missing_upstream: (cond_flags & (1 << 0)) != 0,
                is_base: (cond_flags & (1 << 1)) != 0,
            },
        );
    }

    let Some(open_pr_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if open_pr_count > cursor.remaining() / 4 {
        return Vec::new();
    }

    let mut open_pr_branches: HashSet<&[u8]> = HashSet::with_capacity(open_pr_count);

    for _ in 0..open_pr_count {
        let Some(name) = cursor.read_len_prefixed() else {
            return Vec::new();
        };

        open_pr_branches.insert(name);
    }

    let needle_is_empty = branch_search_text.is_empty();
    let needle_is_ascii = branch_search_text.is_ascii();
    let lowered_needle = if !needle_is_empty && !needle_is_ascii {
        Some(branch_search_text.to_lowercase())
    } else {
        None
    };

    // 与 `build_list` 保持完全一致的候选顺序：先本地分支，再 `origin` 远端分支。
    let mut matched: Vec<(u32, &RepositoryReference)> = Vec::new();

    let push_candidate =
        |ref_index: usize,
         reference: &'a RepositoryReference,
         matched: &mut Vec<(u32, &'a RepositoryReference)>| {
            if base_id == Some(reference.id.as_str()) {
                return;
            }

            // 1. 表头筛选
            let passes_filter = match filter {
                BranchesReviewFilter::All => true,

                BranchesReviewFilter::Active | BranchesReviewFilter::Stale => {
                    let cond = conditions.get(reference.id.as_bytes());
                    let temp = BranchCondition {
                        last_updated: cond.map_or(reference.timestamp, |c| c.last_updated),
                        missing_upstream: None,
                        is_base: cond.is_some_and(|c| c.is_base),
                    };
                    let is_stale =
                        BranchArchivingEngine::is_branch_stale(&temp, stale_months, now_unix_secs);

                    if filter == BranchesReviewFilter::Stale {
                        is_stale
                    } else {
                        !is_stale
                    }
                }

                BranchesReviewFilter::TrackingError => {
                    reference.is_local()
                        && conditions
                            .get(reference.id.as_bytes())
                            .is_some_and(|c| c.has_missing_upstream)
                }

                BranchesReviewFilter::Mergeable => matches!(
                    comparisons.get(&reference.id).map(|comp| &comp.merge),
                    Some(MergePreview::Clean)
                ),

                BranchesReviewFilter::MergeConflicts => matches!(
                    comparisons.get(&reference.id).map(|comp| &comp.merge),
                    Some(MergePreview::Conflicts(_))
                ),

                BranchesReviewFilter::WithPullRequest => {
                    if !knows_pull_requests {
                        false
                    } else {
                        let remote_name = remote_branch_name(reference, Some(snapshot));
                        open_pr_branches.contains(remote_name.as_bytes())
                    }
                }

                BranchesReviewFilter::WithoutPullRequest => {
                    if !knows_pull_requests {
                        false
                    } else {
                        let remote_name = remote_branch_name(reference, Some(snapshot));
                        !open_pr_branches.contains(remote_name.as_bytes())
                    }
                }
            };

            if !passes_filter {
                return;
            }

            // 2. 分支名子序列搜索
            if !needle_is_empty {
                let name = reference.name();
                let passes_search = if needle_is_ascii && name.is_ascii() {
                    is_ascii_case_insensitive_subsequence(
                        branch_search_text.as_bytes(),
                        name.as_bytes(),
                    )
                } else {
                    let target_needle = lowered_needle
                        .as_deref()
                        .map(str::to_owned)
                        .unwrap_or_else(|| branch_search_text.to_lowercase());
                    let lowered_name = name.to_lowercase();
                    is_char_subsequence(&target_needle, &lowered_name)
                };

                if !passes_search {
                    return;
                }
            }

            matched.push((ref_index as u32, reference));
        };

    for (idx, reference) in snapshot.references.iter().enumerate() {
        if reference.is_local() {
            push_candidate(idx, reference, &mut matched);
        }
    }

    for (idx, reference) in snapshot.references.iter().enumerate() {
        if reference.is_remote()
            && reference.symbolic_target.is_none()
            && reference.id.starts_with(ORIGIN_REMOTES_PREFIX)
        {
            push_candidate(idx, reference, &mut matched);
        }
    }

    matched.sort_by(|(_, lhs), (_, rhs)| {
        let primary = match sort {
            BranchesReviewSort::Name => natural_cmp(lhs.name(), rhs.name()),
            BranchesReviewSort::Date => compare_timestamps(lhs.timestamp, rhs.timestamp),
        };

        if primary == Ordering::Equal {
            return lhs.id.cmp(&rhs.id);
        }

        if ascending {
            primary
        } else {
            primary.reverse()
        }
    });

    let mut out = Vec::with_capacity(4 + matched.len() * if needs_remote_names { 16 } else { 4 });
    out.extend_from_slice(&(matched.len() as u32).to_le_bytes());

    for (ref_index, reference) in matched {
        out.extend_from_slice(&ref_index.to_le_bytes());

        if needs_remote_names {
            let remote_name = remote_branch_name(reference, Some(snapshot));

            if remote_name == reference.name() {
                out.extend_from_slice(&u32::MAX.to_le_bytes());
            } else {
                let bytes = remote_name.as_bytes();
                out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                out.extend_from_slice(bytes);
            }
        }
    }

    out
}
