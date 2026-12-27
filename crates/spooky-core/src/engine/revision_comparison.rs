//! 双版本比较无头状态机：三层代次隔离、紧凑提交缓冲、变更集内存过滤、自动展开与范围补全。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

use crate::file_views::RepositoryContributors;
use crate::git::GitRunner;
use crate::history::{
    CommitDiffRaw, CommitFileChange, DiffOptions, HistoryError, HistoryPageRaw, HistoryQuerySpec,
    RevisionComparison,
};
use crate::runtime::CancelToken;

use super::history_aux::remove_cancel;
use super::history_suggestions::{
    CompactHistoryStore, ContributorSuggestionItem, HistoryFileSearchKind,
    HistorySearchConditionKind, await_with_outer_cancel, filter_commit_file_changes,
    match_contributors, match_files,
};
use super::ports::PersistencePort;
use super::settings::EngineSettings;

/// 版本比较的一侧：完整对象哈希与界面展示名称。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonSide {
    /// 提交完整哈希。
    pub id: String,

    /// 引用名或短哈希。
    pub title: String,
}

/// 版本比较状态变更通知回调（参数为修订号与当前已加载提交数）。
pub type RevisionComparisonEventSink = Arc<dyn Fn(u64, usize) + Send + Sync>;

/// 单次比较提交分页加载的票据。
#[derive(Debug, Clone)]
pub struct ComparisonCommitsTicket {
    /// 比较全局代次。
    pub generation: u64,

    /// 提交分页独立代次。
    pub commits_generation: u64,

    /// 本次读取偏移量。
    pub offset: usize,

    /// 基准提交完整哈希。
    pub base_id: String,

    /// 目标提交完整哈希。
    pub target_id: String,

    /// 本次使用的查询条件。
    pub query: HistoryQuerySpec,

    /// 本次请求专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 单次比较变更集加载的票据。
#[derive(Debug, Clone)]
pub struct ComparisonChangesTicket {
    /// 比较全局代次。
    pub generation: u64,

    /// 基准提交完整哈希。
    pub base_id: String,

    /// 目标提交完整哈希。
    pub target_id: String,

    /// 本次请求专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 单次比较单文件补丁加载的票据。
#[derive(Debug, Clone)]
pub struct ComparisonDiffTicket {
    /// 比较全局代次。
    pub generation: u64,

    /// 补丁子代次。
    pub diff_generation: u64,

    /// 同路径单调递增补丁请求号，隔离同路径并发重载（如 `show_large` 覆盖普通截断请求）。
    pub request_id: u64,

    /// 基准提交完整哈希。
    pub base_id: String,

    /// 目标提交完整哈希。
    pub target_id: String,

    /// 目标文件变更条目。
    pub file: CommitFileChange,

    /// Diff 上下文与空白选项。
    pub diff_options: DiffOptions,

    /// 大 Diff 警告阈值（KiB）。
    pub warning_kilobytes: usize,

    /// 是否放行大 Diff。
    pub show_large: bool,

    /// 本次请求专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 在 Tokio 后台读取完成的比较提交分页准备结果。
#[derive(Debug, Clone)]
pub struct PreparedComparisonCommits {
    /// 读出的原始分页数据。
    pub page: HistoryPageRaw,
}

/// 在 Tokio 后台读取完成的比较变更集准备结果。
#[derive(Debug, Clone)]
pub struct PreparedComparisonChanges {
    /// 读出的文件变更清单。
    pub files: Vec<CommitFileChange>,
}

/// 在 Tokio 后台读取完成的比较单文件补丁准备结果。
#[derive(Debug, Clone)]
pub struct PreparedComparisonDiff {
    /// 读出的单文件补丁。
    pub diff: CommitDiffRaw,
}

/// 单次比较提交分页读取的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonCommitsPageOutcome {
    /// 结果是否被当前代数采纳；为 `false` 表示已过期或被取消。
    pub applied: bool,

    /// 本次加载到的增量提交页原始字节与 80 字节描述符表。
    pub page: HistoryPageRaw,

    /// 是否仍有下一页提交。
    pub has_more_commits: bool,

    /// 本次查询是否处于无过滤状态（为 `true` 时已同步更新 `unfiltered_commits`）。
    pub updates_unfiltered: bool,

    /// 是否替换已有第 0 页而非续载追加。
    pub replaces_existing: bool,
}

impl ComparisonCommitsPageOutcome {
    /// 构造被过期代次或取消拦截的空结果。
    fn stale() -> Self {
        Self {
            applied: false,
            page: HistoryPageRaw {
                raw_bytes: Vec::new(),
                records: Vec::new(),
                has_more: false,
            },
            has_more_commits: false,
            updates_unfiltered: false,
            replaces_existing: false,
        }
    }
}

/// 单次比较变更集读取的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonChangesOutcome {
    /// 结果是否被当前代数采纳；为 `false` 表示已过期或被取消。
    pub applied: bool,

    /// 读出的完整文件变更列表。
    pub changes: Vec<CommitFileChange>,

    /// 结算自动展开阈值后的最新已展开路径集合。
    pub expanded_paths: Vec<String>,

    /// 因满足自动展开阈值而需要按需加载补丁的路径列表。
    pub auto_expand_paths: Vec<String>,
}

impl ComparisonChangesOutcome {
    /// 构造被过期代次或取消拦截的空结果。
    fn stale() -> Self {
        Self {
            applied: false,
            changes: Vec::new(),
            expanded_paths: Vec::new(),
            auto_expand_paths: Vec::new(),
        }
    }
}

/// 版本比较只读标量快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionComparisonSnapshot {
    /// 基准侧。
    pub base: Option<ComparisonSide>,

    /// 目标侧。
    pub target: Option<ComparisonSide>,

    /// 当前是否正在比较两侧版本。
    pub is_active: bool,

    /// 是否显示变更集分段（否则显示提交列表）。
    pub shows_changeset: bool,

    /// 已加载提交条数。
    pub commit_count: usize,

    /// 未过滤提交缓存条数。
    pub unfiltered_commit_count: usize,

    /// 是否仍有下一页提交。
    pub has_more_commits: bool,

    /// 是否正在读取提交分页。
    pub is_loading_commits: bool,

    /// 是否正在读取变更集。
    pub is_loading_changes: bool,

    /// 全部改动文件条数。
    pub change_count: usize,

    /// 变更集过滤范围。
    pub file_search_kind: Option<HistoryFileSearchKind>,

    /// 变更集过滤文本。
    pub file_search_text: String,

    /// 是否有生效的变更集过滤文本。
    pub has_active_file_search: bool,

    /// 可见变更集中所有文件是否均已展开。
    pub all_items_expanded: bool,
}

/// 比较范围贡献者补全共享槽位。
struct ComparisonContributorsSlot {
    /// 槽位所属比较全局代次。
    generation: u64,

    /// 后台读取取消令牌。
    cancel: Arc<CancelToken>,

    /// 结果发布端。
    tx: watch::Sender<Option<Option<RepositoryContributors>>>,

    /// 结果等待端。
    rx: watch::Receiver<Option<Option<RepositoryContributors>>>,
}

impl ComparisonContributorsSlot {
    /// 立即取消并唤醒等待者返回空结果。
    fn abort(&self) {
        self.cancel.cancel();
        let _ = self.tx.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }

            *current = Some(None);
            true
        });
    }
}

/// `RevisionComparisonEngine` 受互斥锁保护的内部状态。
struct RevisionComparisonInner {
    /// 读取 `diff_options`、`diff_warning_kilobytes` 与 `historyAutoExpand` 的持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 基准侧。
    base: Option<ComparisonSide>,

    /// 目标侧。
    target: Option<ComparisonSide>,

    /// 是否显示变更集分段（关闭或切换目标时不重置）。
    shows_changeset: bool,

    /// 已加载的目标独有提交紧凑缓冲。
    commits: CompactHistoryStore,

    /// 最近一次未过滤时加载的目标独有提交紧凑缓冲。
    unfiltered_commits: CompactHistoryStore,

    /// 是否仍有下一页提交。
    has_more_commits: bool,

    /// 是否正在加载提交分页。
    is_loading_commits: bool,

    /// 从基准到目标改动的文件清单。
    changes: Vec<CommitFileChange>,

    /// 是否正在加载变更集。
    is_loading_changes: bool,

    /// 当前已展开的文件路径集合。
    expanded_paths: HashSet<String>,

    /// 提交列表选中的提交哈希集合。
    selected_commit_ids: HashSet<String>,

    /// 当前提交列表查询条件。
    active_query: HistoryQuerySpec,

    /// 工具栏主提交搜索范围（默认为提交说明）。
    search_scope: HistorySearchConditionKind,

    /// 工具栏主提交搜索文本。
    search_text: String,

    /// 当前是否存在非空的提交过滤条件（含过滤面板中的日期或多条件）。
    has_commit_search_conditions: bool,

    /// 变更集过滤范围。
    file_search_kind: Option<HistoryFileSearchKind>,

    /// 变更集过滤文本。
    file_search_text: String,

    /// 已缓存的单文件补丁映射。
    diffs: HashMap<String, CommitDiffRaw>,

    /// 第一层代次：打开或关闭比较时递增，取消全部在途任务。
    generation: u64,

    /// 第二层代次：仅提交搜索重载时递增，不影响已读变更集与补丁。
    commits_generation: u64,

    /// 第三层代次：补丁显示选项变化时递增，仅丢弃旧补丁缓存与请求。
    diff_generation: u64,

    /// 供外层事件订阅方去重的单调递增状态修订号。
    revision: u64,

    /// 变更集等通用任务取消令牌列表。
    general_cancels: Vec<Arc<CancelToken>>,

    /// 提交分页任务取消令牌列表。
    commit_cancels: Vec<Arc<CancelToken>>,

    /// 单文件补丁按路径追踪的活跃请求号与取消令牌表。
    diff_cancels: HashMap<String, (u64, Arc<CancelToken>)>,

    /// 单文件补丁单调递增请求序号。
    diff_request_seq: u64,

    /// 范围贡献者补全共享异步缓存槽。
    contributors_slot: Option<ComparisonContributorsSlot>,
}

impl RevisionComparisonInner {
    /// 构建初始内部状态。
    fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            persistence,
            base: None,
            target: None,
            shows_changeset: false,
            commits: CompactHistoryStore::new(),
            unfiltered_commits: CompactHistoryStore::new(),
            has_more_commits: false,
            is_loading_commits: false,
            changes: Vec::new(),
            is_loading_changes: false,
            expanded_paths: HashSet::new(),
            selected_commit_ids: HashSet::new(),
            active_query: HistoryQuerySpec::default(),
            search_scope: HistorySearchConditionKind::Message,
            search_text: String::new(),
            has_commit_search_conditions: false,
            file_search_kind: None,
            file_search_text: String::new(),
            diffs: HashMap::new(),
            generation: 0,
            commits_generation: 0,
            diff_generation: 0,
            revision: 0,
            general_cancels: Vec::new(),
            commit_cancels: Vec::new(),
            diff_cancels: HashMap::new(),
            diff_request_seq: 0,
            contributors_slot: None,
        }
    }
}

/// 双版本比较无头引擎：维护三层代次隔离、紧凑分页缓冲、内存文件过滤、自动展开与范围补全。
pub struct RevisionComparisonEngine {
    /// 受互斥锁保护的比较状态。
    inner: Mutex<RevisionComparisonInner>,

    /// 可选轻量标量状态变更回调（挂载至 `RepositoryEngineHandle` 时使用）。
    event_sink: Option<RevisionComparisonEventSink>,
}

impl RevisionComparisonEngine {
    /// 比较提交分页每页固定条数（与原 Swift `RevisionComparison.commits` 默认一致）。
    pub const COMMIT_PAGE_SIZE: usize = 100;

    /// 文件建议最大返回条数。
    pub const FILE_SUGGESTION_LIMIT: usize = 100;

    /// 自动展开阈值偏好键。
    pub const AUTO_EXPAND_KEY: &'static str = "historyAutoExpand";

    /// 创建独立的双版本比较无头引擎。
    pub fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            inner: Mutex::new(RevisionComparisonInner::new(persistence)),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件通知回调的双版本比较引擎。
    pub fn with_event_sink(
        persistence: Arc<dyn PersistencePort>,
        event_sink: RevisionComparisonEventSink,
    ) -> Self {
        Self {
            inner: Mutex::new(RevisionComparisonInner::new(persistence)),
            event_sink: Some(event_sink),
        }
    }

    /// 替换读取 Diff 配置与自动展开阈值使用的持久化端口。
    pub fn set_persistence(&self, persistence: Arc<dyn PersistencePort>) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.persistence = persistence;
    }

    /// 返回比较基准侧。
    pub fn base(&self) -> Option<ComparisonSide> {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .base
            .clone()
    }

    /// 返回比较目标侧。
    pub fn target(&self) -> Option<ComparisonSide> {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .target
            .clone()
    }

    /// 返回是否正在比较两个版本。
    pub fn is_active(&self) -> bool {
        let guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.base.is_some() && guard.target.is_some()
    }

    /// 返回是否显示变更集分段。
    pub fn shows_changeset(&self) -> bool {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .shows_changeset
    }

    /// 设置是否显示变更集分段。
    pub fn set_shows_changeset(&self, shows: bool) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.shows_changeset = shows;
    }

    /// 返回当前已展开的文件路径列表拷贝。
    pub fn expanded_paths(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .expanded_paths
            .iter()
            .cloned()
            .collect()
    }

    /// 同步设置当前已展开的文件路径集合。
    pub fn set_expanded_paths(&self, paths: HashSet<String>) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.expanded_paths = paths;
    }

    /// 返回当前选中的提交哈希集合拷贝。
    pub fn selected_commit_ids(&self) -> HashSet<String> {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .selected_commit_ids
            .clone()
    }

    /// 更新提交列表选区。
    pub fn set_selected_commit_ids(&self, ids: HashSet<String>) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.selected_commit_ids = ids;
    }

    /// 更新变更集内存搜索范围与关键词。
    pub fn set_file_search(&self, kind: Option<HistoryFileSearchKind>, text: String) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.file_search_kind = kind;
        guard.file_search_text = text;
    }

    /// 返回当前变更集搜索范围；为 `None` 时表示工具栏正在搜索提交。
    pub fn file_search_kind(&self) -> Option<HistoryFileSearchKind> {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .file_search_kind
    }

    /// 返回当前变更集搜索文本。
    pub fn file_search_text(&self) -> String {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .file_search_text
            .clone()
    }

    /// 单独更新变更集搜索范围。
    pub fn set_file_search_kind(&self, kind: Option<HistoryFileSearchKind>) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.file_search_kind = kind;
    }

    /// 单独更新变更集搜索文本。
    pub fn set_file_search_text(&self, text: &str) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.file_search_text = text.to_owned();
    }

    /// 返回工具栏主提交搜索范围。
    pub fn search_scope(&self) -> HistorySearchConditionKind {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .search_scope
    }

    /// 返回工具栏主提交搜索文本。
    pub fn search_text(&self) -> String {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .search_text
            .clone()
    }

    /// 更新工具栏主提交搜索范围。
    pub fn set_search_scope(&self, kind: HistorySearchConditionKind) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.search_scope = kind;
    }

    /// 更新工具栏主提交搜索文本，并同步维护提交过滤条件存在标记。
    pub fn set_search_text(&self, text: &str) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.search_text = text.to_owned();

        if !text.is_empty() {
            guard.has_commit_search_conditions = true;
        } else if !guard.active_query.is_searching() {
            guard.has_commit_search_conditions = false;
        }
    }

    /// 返回当前是否存在提交过滤条件。
    pub fn has_commit_search_conditions(&self) -> bool {
        let guard = self.inner.lock().expect("comparison engine lock poisoned");

        guard.has_commit_search_conditions
            || !guard.search_text.is_empty()
            || guard.active_query.is_searching()
    }

    /// 同步外部提交过滤面板是否存在条件（如日期条件或多条复合条件）。
    pub fn set_has_commit_search_conditions(&self, has: bool) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.has_commit_search_conditions = has;
    }

    /// 切换工具栏到指定提交搜索范围：清空变更集文件搜索并保留原有提交搜索文本。
    pub fn select_commit_search_scope(&self, kind: HistorySearchConditionKind) -> String {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.file_search_kind = None;
        guard.file_search_text.clear();
        guard.search_scope = kind;
        guard.search_text.clone()
    }

    /// 切换工具栏到指定变更集搜索范围：原非文件搜索时文本归空，原已是文件搜索时沿用文本。
    pub fn select_changeset_search_scope(&self, kind: HistoryFileSearchKind) -> String {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");

        if guard.file_search_kind.is_none() {
            guard.file_search_text.clear();
        }

        guard.file_search_kind = Some(kind);
        guard.file_search_text.clone()
    }

    /// 按目标 Tab 在空搜索状态下同步默认范围：变更集默认按文件名，提交默认回到提交范围。
    pub fn sync_default_scope_for_tab(&self, shows_changeset: bool) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");

        let has_commit_conditions = guard.has_commit_search_conditions
            || !guard.search_text.is_empty()
            || guard.active_query.is_searching();

        if shows_changeset && !has_commit_conditions && guard.file_search_text.is_empty() {
            guard.file_search_kind = Some(HistoryFileSearchKind::FileName);
        } else if !shows_changeset && guard.file_search_text.is_empty() {
            guard.file_search_kind = None;
        }
    }

    /// 清空全部提交与变更集搜索状态并恢复默认提交搜索范围。
    pub fn clear_all_search(&self) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.search_scope = HistorySearchConditionKind::Message;
        guard.search_text.clear();
        guard.has_commit_search_conditions = false;
        guard.file_search_kind = None;
        guard.file_search_text.clear();
        guard.active_query = HistoryQuerySpec::default();
    }

    /// 更新当前激活的提交查询条件（用于状态对齐）。
    pub fn set_active_query(&self, query: HistoryQuerySpec) {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.active_query = query;
    }

    /// 判断变更集当前是否正按非空文本筛选。
    pub fn has_active_file_search(&self) -> bool {
        let guard = self.inner.lock().expect("comparison engine lock poisoned");
        has_active_file_search_locked(&guard)
    }

    /// 按当前变更集内存搜索条件返回可见的改动文件列表。
    pub fn filtered_changes(&self) -> Vec<CommitFileChange> {
        let guard = self.inner.lock().expect("comparison engine lock poisoned");
        filtered_changes_locked(&guard)
    }

    /// 返回当前全部已读出的改动文件列表拷贝。
    pub fn changes(&self) -> Vec<CommitFileChange> {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .changes
            .clone()
    }

    /// 判断当前可见变更集中的所有文件是否均处于展开状态。
    pub fn all_items_expanded(&self) -> bool {
        let guard = self.inner.lock().expect("comparison engine lock poisoned");
        all_items_expanded_locked(&guard)
    }

    /// 展开或收起当前可见变更集；仅操作可见文件，并在展开时返回需要读取补丁的文件路径列表。
    pub fn expand_all(&self, expanded: bool) -> Vec<String> {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        expand_all_locked(&mut guard, expanded)
    }

    /// 返回指定路径已缓存的提交补丁（若有）。
    pub fn diff(&self, path: &str) -> Option<CommitDiffRaw> {
        self.inner
            .lock()
            .expect("comparison engine lock poisoned")
            .diffs
            .get(path)
            .cloned()
    }

    /// 打开或切换比较的两侧版本：先彻底重置旧比较状态与全部在途任务，再绑定新 `base` / `target`。
    pub fn open(&self, base: ComparisonSide, target: ComparisonSide) {
        let (cancels, slot, event_payload) = {
            let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
            let (cancels, slot) = reset_all_locked(&mut guard);
            guard.base = Some(base);
            guard.target = Some(target);
            guard.revision = guard.revision.saturating_add(1);
            (cancels, slot, (guard.revision, guard.commits.len()))
        };

        cancel_all(cancels, slot);
        self.emit(event_payload);
    }

    /// 结束比较、取消全部读取任务并清空搜索状态、选区与未过滤提交缓存。
    pub fn close(&self) {
        let (cancels, slot, event_payload) = {
            let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
            let (cancels, slot) = reset_all_locked(&mut guard);
            guard.revision = guard.revision.saturating_add(1);
            (cancels, slot, (guard.revision, guard.commits.len()))
        };

        cancel_all(cancels, slot);
        self.emit(event_payload);
    }

    /// 仅重置提交分页状态并递增 `commits_generation`，保留 `unfiltered_commits`、变更集、补丁与文件搜索状态。
    pub fn reset_commits_for_reload(&self) {
        let (cancels, event_payload) = {
            let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
            guard.commits_generation = guard.commits_generation.saturating_add(1);
            let cancels = std::mem::take(&mut guard.commit_cancels);
            guard.commits.clear();
            guard.has_more_commits = false;
            guard.is_loading_commits = false;
            guard.revision = guard.revision.saturating_add(1);
            (cancels, (guard.revision, guard.commits.len()))
        };

        for cancel in cancels {
            cancel.cancel();
        }

        self.emit(event_payload);
    }

    /// 同步申请一次提交分页加载票据；若当前正在加载或两侧未就绪则返回 `None`。
    pub fn prepare_load_commits(
        &self,
        query: Option<HistoryQuerySpec>,
    ) -> Option<ComparisonCommitsTicket> {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");

        if guard.is_loading_commits {
            return None;
        }

        let (Some(base), Some(target)) = (guard.base.as_ref(), guard.target.as_ref()) else {
            return None;
        };

        let base_id = base.id.clone();
        let target_id = target.id.clone();

        if let Some(next_query) = query {
            guard.active_query = next_query;
        }

        guard.is_loading_commits = true;
        let cancel = Arc::new(CancelToken::new());
        guard.commit_cancels.push(Arc::clone(&cancel));

        Some(ComparisonCommitsTicket {
            generation: guard.generation,
            commits_generation: guard.commits_generation,
            offset: guard.commits.len(),
            base_id,
            target_id,
            query: guard.active_query.clone(),
            cancel,
        })
    }

    /// 在 Tokio 后台读取比较提交分页，不持锁修改状态机。
    pub async fn prepare_commits_read(
        &self,
        runner: &GitRunner,
        ticket: &ComparisonCommitsTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedComparisonCommits, HistoryError> {
        let page = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            RevisionComparison::new(
                runner.clone(),
                ticket.base_id.clone(),
                ticket.target_id.clone(),
            )
            .commits_raw(
                ticket.offset,
                Self::COMMIT_PAGE_SIZE,
                &ticket.query,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(PreparedComparisonCommits { page })
    }

    /// 在主线程同步提交比较提交分页读取结果。
    pub fn commit_commits_read(
        &self,
        ticket: &ComparisonCommitsTicket,
        prepared: &PreparedComparisonCommits,
        cancelled: bool,
    ) -> ComparisonCommitsPageOutcome {
        let (outcome, event_payload) = {
            let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
            remove_cancel(&mut guard.commit_cancels, &ticket.cancel);

            if guard.generation != ticket.generation
                || guard.commits_generation != ticket.commits_generation
            {
                return ComparisonCommitsPageOutcome::stale();
            }

            guard.is_loading_commits = false;

            if ticket.cancel.is_cancelled() || cancelled {
                return ComparisonCommitsPageOutcome::stale();
            }

            let page = prepared.page.clone();
            let has_more_commits = page.has_more;
            let updates_unfiltered = !ticket.query.is_searching();
            let replaces_existing = ticket.offset == 0;

            if replaces_existing {
                guard.commits.replace_raw(page.clone());
            } else {
                guard.commits.append_raw(page.clone());
            }

            guard.has_more_commits = has_more_commits;

            if updates_unfiltered {
                if replaces_existing {
                    guard.unfiltered_commits.replace_raw(page.clone());
                } else {
                    guard.unfiltered_commits.append_raw(page.clone());
                }
            }

            guard.revision = guard.revision.saturating_add(1);

            let payload = (guard.revision, guard.commits.len());

            let outcome = ComparisonCommitsPageOutcome {
                applied: true,
                page,
                has_more_commits,
                updates_unfiltered,
                replaces_existing,
            };

            (outcome, payload)
        };

        self.emit(event_payload);
        outcome
    }

    /// 在主线程同步处理比较提交分页失败或取消；返回是否仍归属当前代次。
    pub fn fail_commits_read(&self, ticket: &ComparisonCommitsTicket) -> bool {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        remove_cancel(&mut guard.commit_cancels, &ticket.cancel);

        if guard.generation != ticket.generation
            || guard.commits_generation != ticket.commits_generation
        {
            return false;
        }

        guard.is_loading_commits = false;
        true
    }

    /// 执行给定票据的提交分页读取并在代次仍匹配时写回结果。
    pub async fn execute_load_commits(
        &self,
        runner: &GitRunner,
        ticket: ComparisonCommitsTicket,
        outer_cancel: &CancelToken,
    ) -> Result<ComparisonCommitsPageOutcome, HistoryError> {
        match self
            .prepare_commits_read(runner, &ticket, outer_cancel)
            .await
        {
            Ok(prepared) => {
                Ok(self.commit_commits_read(&ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let is_cancelled = self.fail_commits_read(&ticket)
                    && (ticket.cancel.is_cancelled() || outer_cancel.is_cancelled());

                if is_cancelled {
                    return Ok(ComparisonCommitsPageOutcome::stale());
                }

                let still_current = {
                    let guard = self.inner.lock().expect("comparison engine lock poisoned");
                    guard.generation == ticket.generation
                        && guard.commits_generation == ticket.commits_generation
                };

                if !still_current {
                    return Ok(ComparisonCommitsPageOutcome::stale());
                }

                Err(err)
            }
        }
    }

    /// 便捷入口：申请票据并读取下一页比较提交。
    pub async fn load_commits(
        &self,
        runner: &GitRunner,
        query: Option<HistoryQuerySpec>,
        outer_cancel: &CancelToken,
    ) -> Result<ComparisonCommitsPageOutcome, HistoryError> {
        let Some(ticket) = self.prepare_load_commits(query) else {
            return Ok(ComparisonCommitsPageOutcome::stale());
        };

        self.execute_load_commits(runner, ticket, outer_cancel)
            .await
    }

    /// 同步申请一次变更集读取票据；两侧未就绪时返回 `None`。
    pub fn prepare_load_changes(&self) -> Option<ComparisonChangesTicket> {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        let (Some(base), Some(target)) = (guard.base.as_ref(), guard.target.as_ref()) else {
            return None;
        };

        let base_id = base.id.clone();
        let target_id = target.id.clone();

        guard.is_loading_changes = true;
        let cancel = Arc::new(CancelToken::new());
        guard.general_cancels.push(Arc::clone(&cancel));

        Some(ComparisonChangesTicket {
            generation: guard.generation,
            base_id,
            target_id,
            cancel,
        })
    }

    /// 在 Tokio 后台读取比较变更集，不持锁修改状态机。
    pub async fn prepare_changes_read(
        &self,
        runner: &GitRunner,
        ticket: &ComparisonChangesTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedComparisonChanges, HistoryError> {
        let files = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            RevisionComparison::new(
                runner.clone(),
                ticket.base_id.clone(),
                ticket.target_id.clone(),
            )
            .changes((*ticket.cancel).clone()),
        )
        .await?;

        Ok(PreparedComparisonChanges { files })
    }

    /// 在主线程同步提交比较变更集读取结果并结算自动展开阈值。
    pub fn commit_changes_read(
        &self,
        ticket: &ComparisonChangesTicket,
        prepared: &PreparedComparisonChanges,
        cancelled: bool,
    ) -> ComparisonChangesOutcome {
        let (outcome, event_payload) = {
            let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
            remove_cancel(&mut guard.general_cancels, &ticket.cancel);

            if guard.generation != ticket.generation {
                return ComparisonChangesOutcome::stale();
            }

            guard.is_loading_changes = false;

            if ticket.cancel.is_cancelled() || cancelled {
                return ComparisonChangesOutcome::stale();
            }

            let files = prepared.files.clone();
            guard.changes = files.clone();

            let threshold = guard
                .persistence
                .integer(Self::AUTO_EXPAND_KEY)
                .unwrap_or(0);

            let auto_expand_paths = if threshold > 0 && (files.len() as i64) <= threshold {
                expand_all_locked(&mut guard, true)
            } else {
                Vec::new()
            };

            let expanded_paths: Vec<String> = guard.expanded_paths.iter().cloned().collect();
            guard.revision = guard.revision.saturating_add(1);
            let payload = (guard.revision, guard.commits.len());

            let outcome = ComparisonChangesOutcome {
                applied: true,
                changes: files,
                expanded_paths,
                auto_expand_paths,
            };

            (outcome, payload)
        };

        self.emit(event_payload);
        outcome
    }

    /// 在主线程同步处理比较变更集读取失败或取消；返回是否仍归属当前代次。
    pub fn fail_changes_read(&self, ticket: &ComparisonChangesTicket) -> bool {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
        remove_cancel(&mut guard.general_cancels, &ticket.cancel);

        if guard.generation != ticket.generation {
            return false;
        }

        guard.is_loading_changes = false;
        true
    }

    /// 执行给定票据的变更集读取，并在满足 `historyAutoExpand` 阈值时自动展开可见文件。
    pub async fn execute_load_changes(
        &self,
        runner: &GitRunner,
        ticket: ComparisonChangesTicket,
        outer_cancel: &CancelToken,
    ) -> Result<ComparisonChangesOutcome, HistoryError> {
        match self
            .prepare_changes_read(runner, &ticket, outer_cancel)
            .await
        {
            Ok(prepared) => {
                Ok(self.commit_changes_read(&ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let still_current = self.fail_changes_read(&ticket);

                if !still_current || ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
                    return Ok(ComparisonChangesOutcome::stale());
                }

                Err(err)
            }
        }
    }

    /// 便捷入口：申请票据并读取基准到目标的文件变更集。
    pub async fn load_changes(
        &self,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) -> Result<ComparisonChangesOutcome, HistoryError> {
        let Some(ticket) = self.prepare_load_changes() else {
            return Ok(ComparisonChangesOutcome::stale());
        };

        self.execute_load_changes(runner, ticket, outer_cancel)
            .await
    }

    /// 递增 `diff_generation`、取消在途单文件 Diff 任务、清空缓存并返回当前已展开路径供重载。
    pub fn reload_diffs(&self) -> Vec<String> {
        let (cancels, expanded) = {
            let mut guard = self.inner.lock().expect("comparison engine lock poisoned");
            guard.diff_generation = guard.diff_generation.saturating_add(1);
            let cancels: Vec<Arc<CancelToken>> = guard
                .diff_cancels
                .drain()
                .map(|(_, (_, cancel))| cancel)
                .collect();
            guard.diffs.clear();
            let expanded: Vec<String> = guard.expanded_paths.iter().cloned().collect();
            (cancels, expanded)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        expanded
    }

    /// 同步申请单文件比较补丁加载票据；未激活、路径不存在或已有缓存时返回 `None`。
    pub fn prepare_load_diff(&self, path: &str, show_large: bool) -> Option<ComparisonDiffTicket> {
        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("comparison engine lock poisoned");

            if !show_large && guard.diffs.contains_key(path) {
                return None;
            }

            let (Some(base), Some(target)) = (guard.base.as_ref(), guard.target.as_ref()) else {
                return None;
            };

            let file = guard.changes.iter().find(|item| item.path == path)?.clone();
            let base_id = base.id.clone();
            let target_id = target.id.clone();
            let generation = guard.generation;
            let diff_generation = guard.diff_generation;

            let settings = EngineSettings::load(guard.persistence.as_ref());
            let warning_kilobytes =
                usize::try_from(settings.diff_warning_kilobytes.max(0)).unwrap_or(0);

            let diff_options = DiffOptions {
                context_lines: i32::try_from(settings.diff_options.context_lines)
                    .unwrap_or(i32::MAX),
                shows_entire_file: settings.diff_options.shows_entire_file,
                ignores_whitespace: settings.diff_options.ignores_whitespace,
            };

            guard.diff_request_seq = guard.diff_request_seq.saturating_add(1);
            let request_id = guard.diff_request_seq;
            let cancel = Arc::new(CancelToken::new());
            let old_cancel = guard
                .diff_cancels
                .insert(path.to_owned(), (request_id, Arc::clone(&cancel)))
                .map(|(_, prev)| prev);

            let ticket = ComparisonDiffTicket {
                generation,
                diff_generation,
                request_id,
                base_id,
                target_id,
                file,
                diff_options,
                warning_kilobytes,
                show_large,
                cancel,
            };

            (old_cancel, Some(ticket))
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        ticket
    }

    /// 在 Tokio 后台读取单文件比较补丁，不持锁修改状态机。
    pub async fn prepare_diff_read(
        &self,
        runner: &GitRunner,
        ticket: &ComparisonDiffTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedComparisonDiff, HistoryError> {
        let diff = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            RevisionComparison::new(
                runner.clone(),
                ticket.base_id.clone(),
                ticket.target_id.clone(),
            )
            .diff(
                &ticket.file,
                &ticket.diff_options,
                ticket.warning_kilobytes,
                ticket.show_large,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(PreparedComparisonDiff { diff })
    }

    /// 在主线程同步提交单文件比较补丁，受 `(generation, diff_generation, request_id)` 三重代次隔离保护。
    pub fn commit_diff_read(
        &self,
        ticket: &ComparisonDiffTicket,
        prepared: &PreparedComparisonDiff,
        cancelled: bool,
    ) -> Option<CommitDiffRaw> {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");

        let is_current_request =
            guard
                .diff_cancels
                .get(&ticket.file.path)
                .is_some_and(|(id, active)| {
                    *id == ticket.request_id && Arc::ptr_eq(active, &ticket.cancel)
                });

        if !is_current_request {
            return None;
        }

        guard.diff_cancels.remove(&ticket.file.path);

        if guard.generation != ticket.generation
            || guard.diff_generation != ticket.diff_generation
            || ticket.cancel.is_cancelled()
            || cancelled
        {
            return None;
        }

        let diff = prepared.diff.clone();
        guard.diffs.insert(ticket.file.path.clone(), diff.clone());
        Some(diff)
    }

    /// 在主线程同步处理单文件比较补丁失败或取消；返回是否仍归属当前代次与活跃请求号。
    pub fn fail_diff_read(&self, ticket: &ComparisonDiffTicket) -> bool {
        let mut guard = self.inner.lock().expect("comparison engine lock poisoned");

        let is_current_request =
            guard
                .diff_cancels
                .get(&ticket.file.path)
                .is_some_and(|(id, active)| {
                    *id == ticket.request_id && Arc::ptr_eq(active, &ticket.cancel)
                });

        if is_current_request {
            guard.diff_cancels.remove(&ticket.file.path);
        }

        is_current_request
            && guard.generation == ticket.generation
            && guard.diff_generation == ticket.diff_generation
    }

    /// 按需读取单个文件的比较补丁，受 `(generation, diff_generation)` 双代次隔离保护。
    pub async fn load_diff(
        &self,
        runner: &GitRunner,
        path: &str,
        show_large: bool,
        outer_cancel: &CancelToken,
    ) -> Result<Option<CommitDiffRaw>, HistoryError> {
        let Some(ticket) = self.prepare_load_diff(path, show_large) else {
            return Ok(None);
        };

        match self.prepare_diff_read(runner, &ticket, outer_cancel).await {
            Ok(prepared) => {
                Ok(self.commit_diff_read(&ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let still_current = self.fail_diff_read(&ticket);

                if !still_current || ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
                    return Ok(None);
                }

                Err(err)
            }
        }
    }

    /// 给出当前比较范围内的补全建议：作者 / 提交人共享单次范围读取（失败不缓存），文件取已加载变更集新旧路径。
    pub async fn search_suggestions(
        self: &Arc<Self>,
        runner: &GitRunner,
        kind: HistorySearchConditionKind,
        query: &str,
        outer_cancel: &CancelToken,
    ) -> Vec<ContributorSuggestionItem> {
        let trimmed = query.trim();

        if trimmed.is_empty() {
            return Vec::new();
        }

        match kind {
            HistorySearchConditionKind::Author => {
                let people = self.contributors(runner, outer_cancel).await;
                match_contributors(trimmed, &people.authors)
            }

            HistorySearchConditionKind::Committer => {
                let people = self.contributors(runner, outer_cancel).await;
                match_contributors(trimmed, &people.committers)
            }

            HistorySearchConditionKind::File => {
                let paths = self.collect_change_paths();

                match_files(trimmed, &paths, Self::FILE_SUGGESTION_LIMIT)
                    .into_iter()
                    .map(|path| ContributorSuggestionItem {
                        text: path.clone(),
                        name: path,
                        email: None,
                        shows_avatar: false,
                    })
                    .collect()
            }

            HistorySearchConditionKind::Message
            | HistorySearchConditionKind::Hash
            | HistorySearchConditionKind::Date
            | HistorySearchConditionKind::SinceDate
            | HistorySearchConditionKind::UntilDate => Vec::new(),
        }
    }

    /// 按需切片读取已加载提交的紧凑原始字节与 80 字节描述符表。
    pub fn commits_slice(&self, offset: usize, limit: usize) -> HistoryPageRaw {
        let guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard
            .commits
            .slice_raw(offset, limit, guard.has_more_commits)
    }

    /// 按需切片读取未过滤提交缓存的紧凑原始字节与 80 字节描述符表。
    pub fn unfiltered_commits_slice(&self, offset: usize, limit: usize) -> HistoryPageRaw {
        let guard = self.inner.lock().expect("comparison engine lock poisoned");
        guard.unfiltered_commits.slice_raw(offset, limit, false)
    }

    /// 返回当前比较引擎只读标量快照。
    pub fn snapshot(&self) -> RevisionComparisonSnapshot {
        let guard = self.inner.lock().expect("comparison engine lock poisoned");

        RevisionComparisonSnapshot {
            base: guard.base.clone(),
            target: guard.target.clone(),
            is_active: guard.base.is_some() && guard.target.is_some(),
            shows_changeset: guard.shows_changeset,
            commit_count: guard.commits.len(),
            unfiltered_commit_count: guard.unfiltered_commits.len(),
            has_more_commits: guard.has_more_commits,
            is_loading_commits: guard.is_loading_commits,
            is_loading_changes: guard.is_loading_changes,
            change_count: guard.changes.len(),
            file_search_kind: guard.file_search_kind,
            file_search_text: guard.file_search_text.clone(),
            has_active_file_search: has_active_file_search_locked(&guard),
            all_items_expanded: all_items_expanded_locked(&guard),
        }
    }

    /// 收集当前变更集的新旧路径列表，保序去重。
    fn collect_change_paths(&self) -> Vec<String> {
        let guard = self.inner.lock().expect("comparison engine lock poisoned");
        let mut seen = HashSet::new();
        let mut paths = Vec::new();

        for file in &guard.changes {
            if seen.insert(file.path.clone()) {
                paths.push(file.path.clone());
            }

            if let Some(original) = &file.original_path
                && seen.insert(original.clone())
            {
                paths.push(original.clone());
            }
        }

        paths
    }

    /// 读取或复用当前比较范围内的作者与提交人列表；失败时不保留缓存。
    async fn contributors(
        self: &Arc<Self>,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) -> RepositoryContributors {
        let Some(mut rx) = self.ensure_contributors_slot(runner) else {
            return RepositoryContributors::default();
        };

        tokio::select! {
            _ = outer_cancel.cancelled() => RepositoryContributors::default(),
            ready = rx.wait_for(|value| value.is_some()) => {
                match ready {
                    Ok(guard) => guard.as_ref().and_then(|inner| inner.clone()).unwrap_or_default(),
                    Err(_) => RepositoryContributors::default(),
                }
            }
        }
    }

    /// 确保当前 `generation` 下存在唯一的范围贡献者异步读取槽位。
    fn ensure_contributors_slot(
        self: &Arc<Self>,
        runner: &GitRunner,
    ) -> Option<watch::Receiver<Option<Option<RepositoryContributors>>>> {
        let (rx, generation, base_id, target_id, cancel) = {
            let mut guard = self.inner.lock().expect("comparison engine lock poisoned");

            let (Some(base), Some(target)) = (guard.base.as_ref(), guard.target.as_ref()) else {
                return None;
            };

            if let Some(existing) = &guard.contributors_slot
                && existing.generation == guard.generation
            {
                return Some(existing.rx.clone());
            }

            let base_id = base.id.clone();
            let target_id = target.id.clone();
            let generation = guard.generation;
            let cancel = Arc::new(CancelToken::new());
            let (tx, rx) = watch::channel(None);

            guard.contributors_slot = Some(ComparisonContributorsSlot {
                generation,
                cancel: Arc::clone(&cancel),
                tx,
                rx: rx.clone(),
            });

            (rx, generation, base_id, target_id, cancel)
        };

        let engine = Arc::clone(self);
        let bg_runner = runner.allowing_interaction(false);

        crate::runtime::spawn(async move {
            let result = RevisionComparison::new(bg_runner, base_id, target_id)
                .search_contributors((*cancel).clone())
                .await;

            let mut guard = engine
                .inner
                .lock()
                .expect("comparison engine lock poisoned");

            let matches_slot = guard
                .contributors_slot
                .as_ref()
                .is_some_and(|slot| slot.generation == generation);

            if !matches_slot {
                return;
            }

            match result {
                Ok(people) if !cancel.is_cancelled() => {
                    if let Some(slot) = &guard.contributors_slot {
                        let _ = slot.tx.send(Some(Some(people)));
                    }
                }

                _ => {
                    if let Some(slot) = guard.contributors_slot.take() {
                        let _ = slot.tx.send(Some(None));
                    }
                }
            }
        });

        Some(rx)
    }

    /// 在锁外发布轻量标量变更通知。
    fn emit(&self, payload: (u64, usize)) {
        if let Some(sink) = &self.event_sink {
            sink(payload.0, payload.1);
        }
    }
}

/// 在持锁状态下彻底重置比较会话（保留 `shows_changeset`）并返回需在锁外取消的令牌集合。
fn reset_all_locked(
    guard: &mut RevisionComparisonInner,
) -> (Vec<Arc<CancelToken>>, Option<ComparisonContributorsSlot>) {
    guard.generation = guard.generation.saturating_add(1);
    guard.commits_generation = guard.commits_generation.saturating_add(1);
    guard.diff_generation = guard.diff_generation.saturating_add(1);

    let mut cancels = std::mem::take(&mut guard.general_cancels);
    cancels.extend(std::mem::take(&mut guard.commit_cancels));
    cancels.extend(guard.diff_cancels.drain().map(|(_, (_, cancel))| cancel));
    let slot = guard.contributors_slot.take();

    guard.base = None;
    guard.target = None;
    guard.commits.clear();
    guard.unfiltered_commits.clear();
    guard.has_more_commits = false;
    guard.is_loading_commits = false;
    guard.changes.clear();
    guard.is_loading_changes = false;
    guard.expanded_paths.clear();
    guard.selected_commit_ids.clear();
    guard.active_query = HistoryQuerySpec::default();
    guard.search_scope = HistorySearchConditionKind::Message;
    guard.search_text.clear();
    guard.has_commit_search_conditions = false;
    guard.file_search_kind = None;
    guard.file_search_text.clear();
    guard.diffs.clear();

    (cancels, slot)
}

/// 在锁外触发所有收集到的取消令牌及贡献者槽位。
fn cancel_all(cancels: Vec<Arc<CancelToken>>, slot: Option<ComparisonContributorsSlot>) {
    for cancel in cancels {
        cancel.cancel();
    }

    if let Some(slot) = slot {
        slot.abort();
    }
}

/// 判断是否存在生效的变更集搜索条件。
fn has_active_file_search_locked(guard: &RevisionComparisonInner) -> bool {
    guard.file_search_kind.is_some() && !guard.file_search_text.is_empty()
}

/// 计算当前过滤后的变更集条目列表。
fn filtered_changes_locked(guard: &RevisionComparisonInner) -> Vec<CommitFileChange> {
    let indices = filter_commit_file_changes(
        &guard.changes,
        guard.file_search_kind,
        &guard.file_search_text,
    );

    indices
        .into_iter()
        .map(|idx| guard.changes[idx].clone())
        .collect()
}

/// 判断可见变更集的每个文件是否都已展开。
fn all_items_expanded_locked(guard: &RevisionComparisonInner) -> bool {
    let indices = filter_commit_file_changes(
        &guard.changes,
        guard.file_search_kind,
        &guard.file_search_text,
    );

    !indices.is_empty()
        && indices
            .into_iter()
            .all(|idx| guard.expanded_paths.contains(&guard.changes[idx].path))
}

/// 展开或收起当前可见变更集文件，在展开时返回可见文件路径列表。
fn expand_all_locked(guard: &mut RevisionComparisonInner, expanded: bool) -> Vec<String> {
    let indices = filter_commit_file_changes(
        &guard.changes,
        guard.file_search_kind,
        &guard.file_search_text,
    );

    let ordered_paths: Vec<String> = indices
        .into_iter()
        .map(|idx| guard.changes[idx].path.clone())
        .collect();

    let path_set: HashSet<String> = ordered_paths.iter().cloned().collect();

    if has_active_file_search_locked(guard) {
        if expanded {
            guard.expanded_paths.extend(path_set);
        } else {
            guard.expanded_paths.retain(|path| !path_set.contains(path));
        }
    } else if expanded {
        guard.expanded_paths = path_set;
    } else {
        guard.expanded_paths.clear();
    }

    if expanded { ordered_paths } else { Vec::new() }
}
