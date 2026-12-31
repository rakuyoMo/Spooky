//! 仓库历史列表、引用刷新合并、范围记忆、提交详情与比较状态无头引擎。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::history::{
    CommitDiffRaw, CommitFileChange, CommitGraph, CommitGraphRow, HistoryCommit, HistoryPageRaw,
    HistoryQuerySpec, encode_graph_rows_packed,
};
use crate::references::comparison::ReferenceDivergence;
use crate::references::snapshot::{BranchCondition, ReferenceSnapshot};
use crate::runtime::CancelToken;
use crate::working_copy::BranchStatus;

use super::history_suggestions::{CompactHistoryStore, HistoryFileSearchKind};
use super::ports::PersistencePort;

pub mod compare_lookup;
pub mod details;
pub mod models;
pub mod references_paging;

pub use models::*;

/// 按路径跟踪的在途单文件补丁读取上下文，支持请求号原子替换与后台刷新元信息比对。
pub(super) struct ActiveHistoryDiff {
    /// 单调递增的请求序号。
    pub request_id: u64,

    /// 本次读取专属取消令牌。
    pub cancel: Arc<CancelToken>,

    /// 发起读取时对应的文件元信息快照。
    pub file: CommitFileChange,

    /// 本次读取是否已放行大 Diff。
    pub show_large: bool,

    /// 本次读取是否为后台静默刷新。
    pub refreshing: bool,
}

/// `HistoryStateEngine` 受互斥锁保护的内部状态。
pub(super) struct HistoryStateInner {
    /// 读取页大小、合并模式、Diff 选项与自动展开阈值的持久化端口。
    pub persistence: Arc<dyn PersistencePort>,

    /// 最新成功的引用快照，读取失败时保留。
    pub snapshot: Option<ReferenceSnapshot>,

    /// 与当前引用快照配套的 `HEAD` 状态。
    pub branch: Option<BranchStatus>,

    /// 各本地分支相对跟踪上游的双向提交数。
    pub divergence: HashMap<String, ReferenceDivergence>,

    /// 各本地分支相对父分支的双向提交数。
    pub parent_divergence: HashMap<String, ReferenceDivergence>,

    /// 本地分支整理状态，以完整引用名为键。
    pub conditions: HashMap<String, BranchCondition>,

    /// 当前在侧边栏选中的引用集合（空集合表示全部历史）。
    pub selected_references: HashSet<String>,

    /// 紧凑字节缓冲中的已加载提交列表（支持 6 万条级别）。
    pub commits: CompactHistoryStore,

    /// 与 `commits` 逐行对齐的提交图几何模型；搜索态为空。
    pub graph_rows: Vec<CommitGraphRow>,

    /// 每条已加载提交的位标记（bit 0 = unpushed, bit 1 = unpulled, bit 2 = parent_commit）。
    pub commit_flags: Vec<u8>,

    /// 当前查询条件下的提交总数（上限 `HISTORY_COUNT_LIMIT`）。
    pub commit_count: Option<usize>,

    /// 当前列表使用的查询规格。
    pub query: HistoryQuerySpec,

    /// 变更集内存搜索范围。
    pub file_search_kind: Option<HistoryFileSearchKind>,

    /// 变更集内存搜索关键词。
    pub file_search_text: String,

    /// 回到历史时正在定位的提交哈希。
    pub lookup: Option<String>,

    /// 列表待滚动到的提交哈希。
    pub scroll_target: Option<String>,

    /// 在当前历史中未找到的提交短哈希。
    pub lookup_not_found_short_id: Option<String>,

    /// 本次查找是否已确认可续载（排位在阈值内或用户已同意）。
    pub lookup_confirmed: bool,

    /// 位置核对请求序号，重新发起或关闭时递增。
    pub lookup_check_request: u64,

    /// 正在进行的定位核对取消令牌。
    pub lookup_check_cancel: Option<Arc<CancelToken>>,

    /// 刚打开仓库时等待首个引用快照到达后再核对的提交哈希。
    pub pending_lookup_id: Option<String>,

    /// 正在放行回到历史的提交哈希，仅在执行放行步骤期间有效。
    pub released_lookup: Option<String>,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 是否正在读取提交分页或核对定位位置。
    pub is_loading: bool,

    /// 当前分页是否为后台刷新重载。
    pub is_refreshing_commits: bool,

    /// 按引用范围记住的上次选区与滚动偏移（键为排序后的规范引用列表）。
    pub scope_memories: HashMap<Vec<String>, HistoryScopeMemory>,

    /// 切换范围后待恢复的滚动偏移。
    pub pending_scroll: Option<f64>,

    /// 当前选中的提交完整哈希集合。
    pub selected_ids: HashSet<String>,

    /// 提交详情是否显示文件树分段。
    pub shows_tree: bool,

    /// 是否处于整页提交详情模式。
    pub shows_commit_page: bool,

    /// 整页详情回到的提交（可能不在当前已加载分页里）。
    pub revealed_commit: Option<HistoryCommit>,

    /// 当前单选提交的变更文件列表。
    pub changes: Vec<CommitFileChange>,

    /// 变更集是否正在加载。
    pub is_loading_changes: bool,

    /// 变更集已经读出的提交完整哈希。
    pub loaded_changes_id: Option<String>,

    /// 最近一次变更集读取是否处于失败状态。
    pub has_changes_failure: bool,

    /// 当前已展开的文件路径集合。
    pub expanded_paths: HashSet<String>,

    /// 整页详情当前选中的文件路径。
    pub selected_path: Option<String>,

    /// 已加载的单文件补丁映射。
    pub diffs: HashMap<String, CommitDiffRaw>,

    /// 当前处于读取失败状态的文件路径集合。
    pub diff_failure_paths: HashSet<String>,

    /// 正在加载补丁的文件路径集合。
    pub loading_paths: HashSet<String>,

    /// 当前是否已有引用读取正在执行。
    pub reference_in_flight: bool,

    /// 当前在途引用读取的取消令牌。
    pub reference_cancel: Option<Arc<CancelToken>>,

    /// 引用读取期间收到的最近一次刷新请求（用于读完后原子补刷）。
    pub pending_refresh: Option<PendingReferenceRefresh>,

    /// 当前在途分页读取取消令牌。
    pub page_cancel: Option<Arc<CancelToken>>,

    /// 当前在途提交总数统计取消令牌。
    pub count_cancel: Option<Arc<CancelToken>>,

    /// 当前在途变更集读取取消令牌。
    pub change_cancel: Option<Arc<CancelToken>>,

    /// 按路径记录的在途补丁读取上下文（请求号、取消令牌、文件快照与读取意图）。
    pub diff_cancels: HashMap<String, ActiveHistoryDiff>,

    /// 单文件补丁请求单调递增序号，用于在途升级替换时隔离迟到结果。
    pub diff_request_seq: u64,

    /// 当前在途分支基准比较取消令牌。
    pub comparison_cancel: Option<Arc<CancelToken>>,

    /// 引擎总代次（`suspend` / `close` 时递增）。
    pub generation: u64,

    /// 分页与计数子代次（`reload_commits` / `cancel_page` 时递增）。
    pub page_generation: u64,

    /// 变更集子代次（`load_changes` 时递增）。
    pub change_generation: u64,

    /// 单文件补丁子代次（`reload_diffs` / `load_changes` 时递增）。
    pub diff_generation: u64,

    /// 分支基准比较子代次（`load_base_comparison` 时递增）。
    pub comparison_generation: u64,

    /// 单调递增的状态修订号，供轻量事件去重。
    pub revision: u64,

    /// 本轮分页固定的提交哈希起点列表。
    pub roots: Vec<String>,

    /// 增量推进中的提交图状态机。
    pub graph: CommitGraph,

    /// 用于计算 `unpushed` / `unpulled` 的本地与上游不可变哈希对。
    pub tracking_roots: Option<(String, String)>,

    /// 写入挂起打断读取后，即使引用快照未变也需重载列表。
    pub needs_reload: bool,

    /// 切回仓库恢复的引用选择，首个引用快照到达后校验一次。
    pub restored_references: Option<HashSet<String>>,

    /// 所选本地分支与基准分支的比较结果。
    pub base_comparison: Option<HistoryBaseComparison>,

    /// 所选本地分支与父分支的比较结果。
    pub parent_comparison: Option<HistoryBaseComparison>,

    /// 用户手动选择的 Compare to 基准分支完整引用名。
    pub comparison_base: Option<String>,

    /// 从侧边栏之外请求显式揭示选中引用的累计次数。
    pub reveal_requests: u64,
}

impl HistoryStateInner {
    /// 构建空初始状态。
    fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            persistence,
            snapshot: None,
            branch: None,
            divergence: HashMap::new(),
            parent_divergence: HashMap::new(),
            conditions: HashMap::new(),
            selected_references: HashSet::new(),
            commits: CompactHistoryStore::new(),
            graph_rows: Vec::new(),
            commit_flags: Vec::new(),
            commit_count: None,
            query: HistoryQuerySpec::default(),
            file_search_kind: None,
            file_search_text: String::new(),
            lookup: None,
            scroll_target: None,
            lookup_not_found_short_id: None,
            lookup_confirmed: false,
            lookup_check_request: 0,
            lookup_check_cancel: None,
            pending_lookup_id: None,
            released_lookup: None,
            has_more: false,
            is_loading: false,
            is_refreshing_commits: false,
            scope_memories: HashMap::new(),
            pending_scroll: None,
            selected_ids: HashSet::new(),
            shows_tree: false,
            shows_commit_page: false,
            revealed_commit: None,
            changes: Vec::new(),
            is_loading_changes: false,
            loaded_changes_id: None,
            has_changes_failure: false,
            expanded_paths: HashSet::new(),
            selected_path: None,
            diffs: HashMap::new(),
            diff_failure_paths: HashSet::new(),
            loading_paths: HashSet::new(),
            reference_in_flight: false,
            reference_cancel: None,
            pending_refresh: None,
            page_cancel: None,
            count_cancel: None,
            change_cancel: None,
            diff_cancels: HashMap::new(),
            diff_request_seq: 0,
            comparison_cancel: None,
            generation: 0,
            page_generation: 0,
            change_generation: 0,
            diff_generation: 0,
            comparison_generation: 0,
            revision: 0,
            roots: Vec::new(),
            graph: CommitGraph::new(),
            tracking_roots: None,
            needs_reload: false,
            restored_references: None,
            base_comparison: None,
            parent_comparison: None,
            comparison_base: None,
            reveal_requests: 0,
        }
    }
}

/// 仓库历史列表与只读提交详情的无头状态机引擎。
pub struct HistoryStateEngine {
    /// 受互斥锁保护的历史状态。
    pub(super) inner: Mutex<HistoryStateInner>,

    /// 可选轻量标量状态变更回调（挂载至 `RepositoryEngineHandle` 时发布 `HistoryUpdated`）。
    event_sink: Option<HistoryStateEventSink>,
}

impl HistoryStateEngine {
    /// 创建独立的历史状态无头引擎。
    pub fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            inner: Mutex::new(HistoryStateInner::new(persistence)),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件回调的历史状态无头引擎。
    pub fn with_event_sink(
        persistence: Arc<dyn PersistencePort>,
        event_sink: HistoryStateEventSink,
    ) -> Self {
        Self {
            inner: Mutex::new(HistoryStateInner::new(persistence)),
            event_sink: Some(event_sink),
        }
    }

    /// 更新读取视图设置、合并模式与自动展开阈值使用的持久化端口。
    pub fn set_persistence(&self, persistence: Arc<dyn PersistencePort>) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.persistence = persistence;
    }

    /// 写入操作开始前挂起所有在途读取并清空合并等待队列，防止旧结果倒灌。
    pub fn suspend(&self) {
        let cancels = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.page_generation = guard.page_generation.saturating_add(1);
            guard.change_generation = guard.change_generation.saturating_add(1);
            guard.diff_generation = guard.diff_generation.saturating_add(1);
            guard.comparison_generation = guard.comparison_generation.saturating_add(1);
            guard.needs_reload = true;
            guard.reference_in_flight = false;
            guard.pending_refresh = None;
            guard.is_loading = false;
            guard.is_refreshing_commits = false;
            guard.is_loading_changes = false;
            guard.loading_paths.clear();

            collect_all_cancels(&mut guard)
        };

        cancel_tokens(cancels);
    }

    /// 关闭或切换仓库时清空全部历史快照、选区、记忆与在途读取。
    pub fn close(&self) {
        let (cancels, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            let mut cancels = collect_all_cancels(&mut guard);

            if let Some(cancel) = guard.lookup_check_cancel.take() {
                cancels.push(cancel);
            }

            guard.generation = guard.generation.saturating_add(1);
            guard.page_generation = guard.page_generation.saturating_add(1);
            guard.change_generation = guard.change_generation.saturating_add(1);
            guard.diff_generation = guard.diff_generation.saturating_add(1);
            guard.comparison_generation = guard.comparison_generation.saturating_add(1);
            guard.lookup_check_request = guard.lookup_check_request.saturating_add(1);
            guard.pending_lookup_id = None;
            guard.released_lookup = None;
            guard.snapshot = None;
            guard.branch = None;
            guard.divergence.clear();
            guard.parent_divergence.clear();
            guard.conditions.clear();
            guard.selected_references.clear();
            guard.commits.clear();
            guard.graph_rows.clear();
            guard.commit_flags.clear();
            guard.scope_memories.clear();
            guard.pending_scroll = None;
            guard.commit_count = None;
            guard.query = HistoryQuerySpec::default();
            guard.file_search_kind = None;
            guard.file_search_text.clear();
            guard.lookup = None;
            guard.scroll_target = None;
            guard.lookup_not_found_short_id = None;
            guard.lookup_confirmed = false;
            guard.base_comparison = None;
            guard.parent_comparison = None;
            guard.comparison_base = None;
            guard.selected_ids.clear();
            guard.changes.clear();
            guard.loaded_changes_id = None;
            guard.is_loading_changes = false;
            guard.has_changes_failure = false;
            guard.diffs.clear();
            guard.diff_failure_paths.clear();
            guard.expanded_paths.clear();
            guard.loading_paths.clear();
            guard.selected_path = None;
            guard.shows_commit_page = false;
            guard.revealed_commit = None;
            guard.roots.clear();
            guard.graph = CommitGraph::new();
            guard.tracking_roots = None;
            guard.has_more = false;
            guard.is_loading = false;
            guard.is_refreshing_commits = false;
            guard.needs_reload = false;
            guard.reference_in_flight = false;
            guard.pending_refresh = None;
            guard.restored_references = None;
            guard.revision = guard.revision.saturating_add(1);

            (cancels, (guard.revision, 0))
        };

        cancel_tokens(cancels);
        self.emit(event_payload);
    }

    /// 按需切片读取已加载提交的原始字节与 80 字节小端序描述符表。
    pub fn commits_slice(&self, offset: usize, limit: usize) -> HistoryPageRaw {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        guard.commits.slice_raw(offset, limit, guard.has_more)
    }

    /// 按需切片读取提交图行并编码为小端序平面字节缓冲；搜索态返回空缓冲。
    pub fn graph_rows_slice_packed(&self, offset: usize, limit: usize) -> Vec<u8> {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        let total = guard.graph_rows.len();

        if offset >= total || limit == 0 {
            return Vec::new();
        }

        let end = offset.saturating_add(limit).min(total);
        encode_graph_rows_packed(&guard.graph_rows[offset..end])
    }

    /// 按需切片读取每条提交的位标记字节切片（bit 0 = unpushed, bit 1 = unpulled, bit 2 = parent_commit）。
    pub fn commit_flags_slice(&self, offset: usize, limit: usize) -> Vec<u8> {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        let total = guard.commit_flags.len();

        if offset >= total || limit == 0 {
            return Vec::new();
        }

        let end = offset.saturating_add(limit).min(total);
        guard.commit_flags[offset..end].to_vec()
    }

    /// 返回当前全部已加载提交的完整位标记数组拷贝（6 万条仅约 60 KB）。
    pub fn commit_flags(&self) -> Vec<u8> {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .commit_flags
            .clone()
    }

    /// 返回当前已缓存的全部提交数量。
    pub fn loaded_commit_count(&self) -> usize {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .commits
            .len()
    }

    /// 返回当前引用快照拷贝。
    pub fn reference_snapshot(&self) -> Option<ReferenceSnapshot> {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .snapshot
            .clone()
    }

    /// 返回当前分支状态拷贝。
    pub fn branch_status(&self) -> Option<BranchStatus> {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .branch
            .clone()
    }

    /// 返回当前各本地分支相对上游的双向提交数拷贝。
    pub fn divergence(&self) -> HashMap<String, ReferenceDivergence> {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .divergence
            .clone()
    }

    /// 返回当前各本地分支相对父分支的双向提交数拷贝。
    pub fn parent_divergence(&self) -> HashMap<String, ReferenceDivergence> {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .parent_divergence
            .clone()
    }

    /// 返回当前本地分支整理状态拷贝。
    pub fn conditions(&self) -> HashMap<String, BranchCondition> {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .conditions
            .clone()
    }

    /// 返回当前所选分支与基准分支的比较结果。
    pub fn base_comparison(&self) -> Option<HistoryBaseComparison> {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .base_comparison
            .clone()
    }

    /// 返回当前所选分支与父分支的比较结果。
    pub fn parent_comparison(&self) -> Option<HistoryBaseComparison> {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .parent_comparison
            .clone()
    }

    /// 返回历史状态只读标量与轻量集合快照。
    pub fn snapshot(&self) -> HistoryStateSnapshot {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        let selected_commit = selected_commit_locked(&guard);

        HistoryStateSnapshot {
            generation: guard.generation,
            page_generation: guard.page_generation,
            revision: guard.revision,
            commit_count_loaded: guard.commits.len(),
            total_commit_count: guard.commit_count,
            has_more: guard.has_more,
            is_loading: guard.is_loading,
            is_refreshing_commits: guard.is_refreshing_commits,
            is_loading_changes: guard.is_loading_changes,
            loaded_changes_id: guard.loaded_changes_id.clone(),
            selected_references: sorted_vec(&guard.selected_references),
            selected_ids: guard.selected_ids.iter().cloned().collect(),
            selected_path: guard.selected_path.clone(),
            expanded_paths: guard.expanded_paths.iter().cloned().collect(),
            loading_paths: guard.loading_paths.iter().cloned().collect(),
            lookup: guard.lookup.clone(),
            scroll_target: guard.scroll_target.clone(),
            lookup_not_found_short_id: guard.lookup_not_found_short_id.clone(),
            pending_scroll: guard.pending_scroll,
            reveal_requests: guard.reveal_requests,
            shows_tree: guard.shows_tree,
            shows_commit_page: guard.shows_commit_page,
            file_search_kind: guard.file_search_kind,
            file_search_text: guard.file_search_text.clone(),
            comparison_base: guard.comparison_base.clone(),
            revealed_commit: guard.revealed_commit.clone(),
            selected_commit,
            active_query: guard.query.clone(),
        }
    }

    /// 发布轻量标量状态更新事件。
    pub(super) fn emit(&self, payload: (u64, usize)) {
        if let Some(sink) = &self.event_sink {
            sink(payload.0, payload.1);
        }
    }
}

/// 将引用集合排序为规范键，供范围记忆与快照对比使用。
pub(super) fn canonical_scope_key(references: &HashSet<String>) -> Vec<String> {
    sorted_vec(references)
}

/// 将字符串集合排序输出为有序向量。
pub(super) fn sorted_vec(set: &HashSet<String>) -> Vec<String> {
    let mut list: Vec<String> = set.iter().cloned().collect();
    list.sort();
    list
}

/// 批量触发取消令牌。
pub(super) fn cancel_tokens(tokens: Vec<Arc<CancelToken>>) {
    for token in tokens {
        token.cancel();
    }
}

/// 取出除查找核对以外的全部在途取消令牌。
fn collect_all_cancels(guard: &mut HistoryStateInner) -> Vec<Arc<CancelToken>> {
    let mut cancels = Vec::new();

    if let Some(cancel) = guard.reference_cancel.take() {
        cancels.push(cancel);
    }

    if let Some(cancel) = guard.page_cancel.take() {
        cancels.push(cancel);
    }

    if let Some(cancel) = guard.count_cancel.take() {
        cancels.push(cancel);
    }

    if let Some(cancel) = guard.change_cancel.take() {
        cancels.push(cancel);
    }

    if let Some(cancel) = guard.comparison_cancel.take() {
        cancels.push(cancel);
    }

    cancels.extend(guard.diff_cancels.drain().map(|(_, entry)| entry.cancel));
    cancels
}

/// 按当前选区与 `revealed_commit` 确定唯一选中的提交。
pub(super) fn selected_commit_locked(guard: &HistoryStateInner) -> Option<HistoryCommit> {
    if guard.selected_ids.len() != 1 {
        return None;
    }

    let target = guard.selected_ids.iter().next()?;

    if let Some(index) = guard.commits.index_of(target) {
        return guard.commits.commit_at(index);
    }

    guard
        .revealed_commit
        .as_ref()
        .filter(|commit| &commit.id == target)
        .cloned()
}

/// 返回唯一选中的提交完整哈希。
pub(super) fn selected_commit_id_locked(guard: &HistoryStateInner) -> Option<String> {
    if guard.selected_ids.len() != 1 {
        return None;
    }

    let target = guard.selected_ids.iter().next()?;

    if guard.commits.contains_id(target)
        || guard
            .revealed_commit
            .as_ref()
            .is_some_and(|commit| &commit.id == target)
    {
        return Some(target.clone());
    }

    None
}

/// 单遍按拓扑父链重算每条已加载提交的位标记（`unpushed` / `unpulled` / `parent_commit`）。
pub(super) fn recompute_commit_flags_locked(guard: &mut HistoryStateInner) {
    let count = guard.commits.len();
    guard.commit_flags.clear();

    if count == 0 {
        return;
    }

    guard.commit_flags.resize(count, 0);

    let mut local_mark = guard.tracking_roots.as_ref().map(|_| vec![false; count]);
    let mut upstream_mark = guard.tracking_roots.as_ref().map(|_| vec![false; count]);

    if let Some((local_root, upstream_root)) = &guard.tracking_roots {
        if let Some(marks) = local_mark.as_mut()
            && let Some(idx) = guard.commits.index_of(local_root)
        {
            marks[idx] = true;
        }

        if let Some(marks) = upstream_mark.as_mut()
            && let Some(idx) = guard.commits.index_of(upstream_root)
        {
            marks[idx] = true;
        }
    }

    let fork_point = guard
        .base_comparison
        .as_ref()
        .and_then(|comp| comp.fork_point.as_deref());

    let mut parent_mark = fork_point.map(|_| vec![false; count]);

    if let Some(fork_id) = fork_point
        && let Some(marks) = parent_mark.as_mut()
        && let Some(idx) = guard.commits.index_of(fork_id)
    {
        marks[idx] = true;
    }

    for i in 0..count {
        let from_local = local_mark.as_ref().is_some_and(|marks| marks[i]);
        let from_upstream = upstream_mark.as_ref().is_some_and(|marks| marks[i]);
        let from_parent = parent_mark.as_ref().is_some_and(|marks| marks[i]);

        if !from_local && !from_upstream && !from_parent {
            continue;
        }

        for parent_id in guard.commits.parents_at(i) {
            let Some(parent_idx) = guard.commits.index_of(parent_id) else {
                continue;
            };

            if from_local && let Some(marks) = local_mark.as_mut() {
                marks[parent_idx] = true;
            }

            if from_upstream && let Some(marks) = upstream_mark.as_mut() {
                marks[parent_idx] = true;
            }

            if from_parent && let Some(marks) = parent_mark.as_mut() {
                marks[parent_idx] = true;
            }
        }

        let mut flags = 0u8;

        if from_local && !from_upstream {
            flags |= COMMIT_FLAG_UNPUSHED;
        }

        if from_upstream && !from_local {
            flags |= COMMIT_FLAG_UNPULLED;
        }

        if from_parent {
            flags |= COMMIT_FLAG_PARENT;
        }

        guard.commit_flags[i] = flags;
    }
}
