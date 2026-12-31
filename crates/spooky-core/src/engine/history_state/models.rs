//! 无头历史状态机的数据模型、票据、结果摘要与常量定义。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::history::{
    CommitDiffRaw, CommitFileChange, DiffOptions, HISTORY_RECORD_STRIDE, HistoryCommit,
    HistoryPageRaw, HistoryQuerySpec, MergeDiffMode,
};
use crate::references::comparison::{BranchComparison, ReferenceDivergence};
use crate::references::snapshot::{BranchCondition, ReferenceSnapshot, RepositoryReference};
use crate::runtime::CancelToken;
use crate::working_copy::BranchStatus;

use super::super::history_suggestions::HistoryFileSearchKind;

/// 窗口副标题提交数统计上限，达到上限后显示 “or more”。
pub const HISTORY_COUNT_LIMIT: usize = 50_000;

/// 回到历史定位提交时触发慢查找确认的排位阈值。
pub const HISTORY_SLOW_LOOKUP_THRESHOLD: usize = 10_000;

/// 提交位标记位 0：仅当前本地分支可达（未推送）。
pub const COMMIT_FLAG_UNPUSHED: u8 = 1 << 0;

/// 提交位标记位 1：仅跟踪上游可达（未拉取）。
pub const COMMIT_FLAG_UNPULLED: u8 = 1 << 1;

/// 提交位标记位 2：基准分支分叉点及其祖先提交。
pub const COMMIT_FLAG_PARENT: u8 = 1 << 2;

/// 变更集自动展开阈值的持久化键名。
pub const HISTORY_AUTO_EXPAND_KEY: &str = "historyAutoExpand";

/// Compare Branches 开关的持久化键名。
pub const HISTORY_COMPARES_BRANCHES_KEY: &str = "historyComparesBranches";

/// 历史状态变更通知回调（参数为状态修订号与当前已加载提交总数）。
pub type HistoryStateEventSink = Arc<dyn Fn(u64, usize) + Send + Sync>;

/// 一个历史引用范围上次的选中提交与列表滚动位置。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HistoryScopeMemory {
    /// 离开该范围时选中的提交哈希集合。
    pub selection: HashSet<String>,

    /// 离开该范围时列表可见区顶边位置；尚未记录时为 `None`。
    pub scroll_offset: Option<f64>,
}

/// 所选本地分支与基准或父分支的比较摘要。
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryBaseComparison {
    /// 所选的本地分支。
    pub branch: RepositoryReference,

    /// 比较的基准分支或父分支。
    pub base: RepositoryReference,

    /// 两者分叉点提交哈希；仍在读取或无共同历史时为 `None`。
    pub fork_point: Option<String>,

    /// 双向提交计数与合并预览；仍在读取或读取失败时为 `None`。
    pub comparison: Option<BranchComparison>,

    /// 该基准是否为快照元数据中记录的所选分支父分支。
    pub is_parent: bool,
}

impl HistoryBaseComparison {
    /// 所选分支没有自己的新提交（顶端即为分叉点）。
    pub fn has_no_new_commits(&self) -> bool {
        self.fork_point.as_deref() == Some(self.branch.object_id.as_str())
    }

    /// 并入基准时存在冲突的文件路径切片。
    pub fn conflicts(&self) -> &[String] {
        match &self.comparison {
            Some(comparison) => match &comparison.merge {
                crate::references::comparison::MergePreview::Conflicts(paths) => paths,
                _ => &[],
            },

            None => &[],
        }
    }

    /// 基准存在新提交且可干净并入所选分支时返回 `true`。
    pub fn integrates_cleanly(&self) -> bool {
        let Some(comparison) = &self.comparison else {
            return false;
        };

        if comparison.divergence.behind <= 0 {
            return false;
        }

        matches!(
            comparison.merge,
            crate::references::comparison::MergePreview::Clean
                | crate::references::comparison::MergePreview::Unchanged
        )
    }
}

/// 引用读取期间合并进来的最近一次刷新请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::engine) struct PendingReferenceRefresh {
    /// 最新工作区 `HEAD` 状态。
    pub branch_status: BranchStatus,

    /// 是否要求即使引用未变也重读第一页。
    pub reload: bool,

    /// 是否记入 Activity 记录。
    pub records: bool,
}

/// 单次引用读取票据。
#[derive(Debug, Clone)]
pub struct HistoryReferenceRefreshTicket {
    /// 发起读取时的引擎代次。
    pub generation: u64,

    /// 与本次引用读取配套的 `HEAD` 状态。
    pub branch_status: BranchStatus,

    /// 是否记入 Activity。
    pub records: bool,

    /// 本次引用读取的取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 完整引用读取返回的结果（供表现层同时同步快照与 Activity 统计）。
#[derive(Debug, Clone)]
pub struct HistoryReferenceReadResult {
    /// 本次引用与分支状态应用结果。
    pub outcome: HistoryApplyReferencesOutcome,

    /// 读取到的最新引用快照。
    pub snapshot: ReferenceSnapshot,

    /// 各本地分支相对上游的双向提交数。
    pub divergence: HashMap<String, crate::references::comparison::ReferenceDivergence>,
}

/// 将引用快照应用到历史状态机后的变动摘要。
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryApplyReferencesOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 引用快照或 `HEAD` 对象哈希是否实质变化。
    pub changed: bool,

    /// 是否应立即以 `refreshing = true` 重载提交列表。
    pub should_reload_commits: bool,

    /// 触发重载时是否记入 Activity。
    pub reload_records: bool,

    /// 切回仓库恢复的引用已不存在，通知会话回退到 Working Copy。
    pub restore_failed: bool,

    /// 选中引用集合是否被恢复校验或消失剔除改写。
    pub selected_references_changed: bool,

    /// 当前生效的选中引用集合。
    pub selected_references: Vec<String>,

    /// 之前等待首个引用快照到达后再核对的提交哈希（若有）。
    pub pending_lookup_id: Option<String>,

    /// 推导出的各本地分支整理状态。
    pub conditions: HashMap<String, BranchCondition>,
}

impl HistoryApplyReferencesOutcome {
    /// 构造被过期代次拦截的空结果。
    pub(super) fn stale() -> Self {
        Self {
            applied: false,
            changed: false,
            should_reload_commits: false,
            reload_records: false,
            restore_failed: false,
            selected_references_changed: false,
            selected_references: Vec::new(),
            pending_lookup_id: None,
            conditions: HashMap::new(),
        }
    }
}

/// 切换历史选中引用范围后的状态变更摘要。
#[derive(Debug, Clone, PartialEq)]
pub struct HistorySelectReferencesOutcome {
    /// 选中引用是否实际发生变化。
    pub changed: bool,

    /// 更新后的选中引用列表。
    pub selected_references: Vec<String>,

    /// 提交选区是否因作用域切换发生变化。
    pub selected_ids_changed: bool,

    /// 切换后生效的提交选区哈希列表。
    pub selected_ids: Vec<String>,

    /// 新范围上次记住的待恢复滚动偏移。
    pub pending_scroll: Option<f64>,
}

/// 准备重载历史列表时的同步结算结果。
#[derive(Debug, Clone)]
pub struct HistoryReloadPrepareOutcome {
    /// 是否因非刷新模式而立即清空了已有提交列表。
    pub cleared_commits: bool,

    /// 当前范围是否没有任何可达提交根。
    pub empty_roots: bool,

    /// 提交选区是否在空根结算时被清空。
    pub selection_changed: bool,

    /// 结算后的提交选区列表。
    pub selected_ids: Vec<String>,

    /// 空根情况下同步更新的提交计数（`Some(0)` 或 `None`）。
    pub commit_count: Option<usize>,

    /// 待执行的第 0 页加载票据（空根时为 `None`）。
    pub page_ticket: Option<HistoryPageTicket>,

    /// 待执行的提交总数计数票据（空根时为 `None`）。
    pub count_ticket: Option<HistoryCountTicket>,

    /// 待执行的基准 / 父分支比较票据（不满足条件时为 `None`）。
    pub comparison_ticket: Option<HistoryComparisonTicket>,

    /// 空根结算后触发的查找后续动作。
    pub continue_lookup_action: HistoryContinueLookupAction,
}

/// 单次历史提交分页加载票据。
#[derive(Debug, Clone)]
pub struct HistoryPageTicket {
    /// 引擎总代次。
    pub generation: u64,

    /// 分页代次。
    pub page_generation: u64,

    /// 读取起点偏移量。
    pub offset: usize,

    /// 单页目标条数上限（刷新时为 `max(page_size, keeping)`）。
    pub limit: usize,

    /// 是否从第 0 页开始整体替换。
    pub replacing: bool,

    /// 刷新时保留的已加载条数；非刷新时为 `0`。
    pub keeping: usize,

    /// 是否记入 Activity。
    pub records: bool,

    /// 固定下来的提交哈希起点列表。
    pub roots: Vec<String>,

    /// 本次分页使用的查询规格。
    pub query: HistoryQuerySpec,

    /// 本次读取专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 单次历史提交分页读取结束并写入状态机后的结果。
#[derive(Debug, Clone)]
pub struct HistoryPageOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 是否整体替换既有提交缓冲。
    pub replacing: bool,

    /// 本次新增提交在缓冲中的起始下标（`replacing == true` 时为 `0`）。
    pub slice_offset: usize,

    /// 本次实际读取到的提交条数。
    pub slice_count: usize,

    /// 写回后缓冲中的提交总数。
    pub total_count: usize,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 替换时提交选区是否发生变化。
    pub selection_changed: bool,

    /// 替换后生效的提交选区列表。
    pub selected_ids: Vec<String>,

    /// 替换后选区未变且仍单选有效提交时为 `true`，指示在后台静默重读变更集。
    pub should_reload_changes: bool,

    /// 分页结束后的查找后续动作。
    pub continue_lookup_action: HistoryContinueLookupAction,
}

impl HistoryPageOutcome {
    /// 构造被过期代次或取消拦截的空分页结果。
    pub(super) fn stale() -> Self {
        Self {
            applied: false,
            replacing: false,
            slice_offset: 0,
            slice_count: 0,
            total_count: 0,
            has_more: false,
            selection_changed: false,
            selected_ids: Vec::new(),
            should_reload_changes: false,
            continue_lookup_action: HistoryContinueLookupAction::None,
        }
    }
}

/// 提交总数异步统计票据。
#[derive(Debug, Clone)]
pub struct HistoryCountTicket {
    /// 引擎总代次。
    pub generation: u64,

    /// 分页与计数代次。
    pub page_generation: u64,

    /// 是否记入 Activity。
    pub records: bool,

    /// 统计起点哈希列表。
    pub roots: Vec<String>,

    /// 统计使用的查询规格。
    pub query: HistoryQuerySpec,

    /// 取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 提交总数异步统计结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryCountOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 统计到的提交总数（最多数到 `HISTORY_COUNT_LIMIT`，失败时为 `None`）。
    pub count: Option<usize>,
}

/// 基准 / 父分支比较异步读取票据。
#[derive(Debug, Clone)]
pub struct HistoryComparisonTicket {
    /// 引擎总代次。
    pub generation: u64,

    /// 比较子代次。
    pub comparison_generation: u64,

    /// 所选本地分支。
    pub branch: RepositoryReference,

    /// 基准分支（未开启 Compare Branches 时为 `None`）。
    pub base: Option<RepositoryReference>,

    /// 所选分支的父分支（无父分支时为 `None`）。
    pub parent: Option<RepositoryReference>,

    /// 取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 基准 / 父分支比较读取结果。
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryComparisonOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 最新的基准比较结果。
    pub base_comparison: Option<HistoryBaseComparison>,

    /// 最新的父分支比较结果。
    pub parent_comparison: Option<HistoryBaseComparison>,
}

impl HistoryComparisonOutcome {
    /// 构造被过期代次拦截的空比较结果。
    pub(super) fn stale() -> Self {
        Self {
            applied: false,
            base_comparison: None,
            parent_comparison: None,
        }
    }
}

/// 提交变更集加载票据。
#[derive(Debug, Clone)]
pub struct HistoryChangesTicket {
    /// 引擎总代次。
    pub generation: u64,

    /// 变更集子代次。
    pub change_generation: u64,

    /// 目标提交完整哈希。
    pub commit_id: String,

    /// 合并提交比较模式。
    pub merge_mode: MergeDiffMode,

    /// 是否为同一提交的后台刷新重读。
    pub refreshing: bool,

    /// 取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 后台刷新变更集后需要静默重读的单文件补丁目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRefreshDiffTarget {
    /// 文件路径。
    pub path: String,

    /// 已放行大 Diff 时保持放行，不退回警告提示。
    pub show_large: bool,
}

/// 提交变更集读取并并入状态后的变动摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryChangesOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 本次是否为同一提交的后台刷新重读。
    pub refreshing: bool,

    /// 变更集内容是否相对现有列表发生实质变化。
    pub changes_modified: bool,

    /// 最新完整变更文件列表。
    pub changes: Vec<CommitFileChange>,

    /// 已展开路径集合是否被裁剪或自动展开修改。
    pub expanded_paths_modified: bool,

    /// 结算后的已展开路径列表。
    pub expanded_paths: Vec<String>,

    /// 整页详情选中路径是否发生变化。
    pub selected_path_changed: bool,

    /// 结算后的整页详情选中路径。
    pub selected_path: Option<String>,

    /// 已缓存补丁映射是否裁剪掉了已移除文件。
    pub diffs_pruned: bool,

    /// 已缓存补丁失败映射是否裁剪掉了已移除文件。
    pub diff_failures_pruned: bool,

    /// 首次加载满足自动展开阈值时需要加载补丁的路径列表。
    pub auto_expand_paths: Vec<String>,

    /// 后台刷新重读时需要静默复查的单文件补丁目标列表。
    pub refresh_diff_targets: Vec<HistoryRefreshDiffTarget>,
}

impl HistoryChangesOutcome {
    /// 构造被过期代次或取消拦截的空变更集结果。
    pub(super) fn stale(refreshing: bool) -> Self {
        Self {
            applied: false,
            refreshing,
            changes_modified: false,
            changes: Vec::new(),
            expanded_paths_modified: false,
            expanded_paths: Vec::new(),
            selected_path_changed: false,
            selected_path: None,
            diffs_pruned: false,
            diff_failures_pruned: false,
            auto_expand_paths: Vec::new(),
            refresh_diff_targets: Vec::new(),
        }
    }
}

/// 单文件提交补丁读取票据。
#[derive(Debug, Clone)]
pub struct HistoryDiffTicket {
    /// 引擎总代次。
    pub generation: u64,

    /// 变更集子代次。
    pub change_generation: u64,

    /// 补丁子代次。
    pub diff_generation: u64,

    /// 单文件补丁请求序号，用于同路径原子替换时隔离迟到的旧票据。
    pub request_id: u64,

    /// 所属提交完整哈希。
    pub commit_id: String,

    /// 目标文件变更条目。
    pub file: CommitFileChange,

    /// 合并提交比较模式。
    pub merge_mode: MergeDiffMode,

    /// Diff 上下文与空白选项。
    pub diff_options: DiffOptions,

    /// 大 Diff 警告阈值（KiB）。
    pub warning_kilobytes: usize,

    /// 是否放行大 Diff。
    pub show_large: bool,

    /// 是否为后台刷新静默重读。
    pub refreshing: bool,

    /// 取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 单文件提交补丁读取结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryDiffOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 是否为后台刷新静默重读。
    pub refreshing: bool,

    /// 读到的补丁内容是否与现有缓存不同。
    pub diff_modified: bool,

    /// 最新补丁数据（`diff_modified == true` 时提供）。
    pub diff: Option<CommitDiffRaw>,

    /// 本次读取是否清除了该路径先前的失败状态。
    pub failure_cleared: bool,

    /// 本次读取结束后是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,
}

impl HistoryDiffOutcome {
    /// 构造被过期代次拦截的空补丁结果。
    pub(super) fn stale(refreshing: bool) -> Self {
        Self {
            applied: false,
            refreshing,
            diff_modified: false,
            diff: None,
            failure_cleared: false,
            loading_removed: false,
        }
    }
}

/// 回到提交前位置核对票据。
#[derive(Debug, Clone)]
pub struct HistoryLookupCheckTicket {
    /// 核对请求序号。
    pub request: u64,

    /// 发起时的引擎代次（用于列表内部位置核对隔离）。
    pub generation: u64,

    /// 要查找的提交完整哈希。
    pub id: String,

    /// 查找起点哈希列表。
    pub roots: Vec<String>,

    /// 查询规格。
    pub query: HistoryQuerySpec,

    /// 取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 调用 `confirm_lookup` 后的同步决策动作。
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum HistoryLookupCheckAction {
    /// 当前正处于放行步骤中，直接执行后续动作。
    ProceedImmediately,

    /// 提交已在全部历史的无过滤列表里，放行并执行后续动作。
    ReleaseAndProceed {
        /// 放行的提交完整哈希。
        id: String,
    },

    /// 仓库刚打开尚未读到引用，已登记待快照到达后继续核对。
    PendingSnapshot,

    /// 需异步查询提交在历史中的排位。
    CheckPosition {
        /// 异步核对票据。
        ticket: HistoryLookupCheckTicket,
    },
}

/// 异步核对提交位置完成后的决策结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryLookupPositionOutcome {
    /// 核对期间已作废或取消。
    Stale,

    /// 提交不在历史里或读取失败，直接切到列表由查找说明原因。
    ProceedDirectly,

    /// 提交排在阈值以内，放行并执行后续动作。
    ReleaseAndProceed {
        /// 放行的提交完整哈希。
        id: String,
    },

    /// 提交可达且排在阈值之后，需向用户确认是否续载。
    AskSlowLookup {
        /// 对应的核对请求序号。
        request: u64,

        /// 提交短哈希。
        short_id: String,
    },
}

/// 推进查找流程 (`continue_lookup`) 产生的后续动作。
#[derive(Debug, Clone)]
pub enum HistoryContinueLookupAction {
    /// 当前无需进一步查找动作。
    None,

    /// 已在已加载分页中找到目标提交。
    Found {
        /// 目标提交完整哈希。
        id: String,

        /// 物化后的目标提交记录（供整页详情记作 `revealed_commit`）。
        commit: Option<HistoryCommit>,

        /// 若选中且尚未加载变更集，指示立即加载变更集。
        should_load_changes: bool,
    },

    /// 已读到历史末尾仍未找到该提交。
    NotFound {
        /// 8 位短哈希。
        short_id: String,
    },

    /// 已确认续载或排位在阈值内，按 `1000` 条扩大加载下一页。
    LoadNextPage {
        /// 下一页加载票据。
        ticket: HistoryPageTicket,
    },

    /// 尚未确认位置，需在当前列表范围内核对提交位置。
    CheckPosition {
        /// 位置核对票据。
        ticket: HistoryLookupCheckTicket,
    },
}

/// 执行 `locate` 后的状态变更与后续调度摘要。
#[derive(Debug, Clone)]
pub struct HistoryLocateOutcome {
    /// 若从特定引用范围切回全部历史，附带引用切换结果。
    pub references_outcome: Option<HistorySelectReferencesOutcome>,

    /// 之前正在搜索或切换了引用，需要重载历史列表。
    pub should_reload_commits: bool,

    /// 选区是否变为 `[id]`；为 `false` 时说明此前已选中 `[id]` 需显式补读变更集。
    pub selected_ids_changed: bool,

    /// 是否需要读取变更集。
    pub should_load_changes: bool,

    /// 紧随其后推进查找产生的动作。
    pub continue_lookup_action: HistoryContinueLookupAction,
}

/// 历史无头状态机的只读标量与轻量集合快照。
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryStateSnapshot {
    /// 引擎总代次。
    pub generation: u64,

    /// 分页代次。
    pub page_generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,

    /// 当前已缓存的提交总数。
    pub commit_count_loaded: usize,

    /// 当前查询下的提交总数统计（达到 `HISTORY_COUNT_LIMIT` 为止）。
    pub total_commit_count: Option<usize>,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 是否正在加载分页或核对查找位置。
    pub is_loading: bool,

    /// 进行中的分页是否为后台刷新重读。
    pub is_refreshing_commits: bool,

    /// 是否正在读取变更集。
    pub is_loading_changes: bool,

    /// 变更集已读出的提交哈希。
    pub loaded_changes_id: Option<String>,

    /// 当前选中的引用集合。
    pub selected_references: Vec<String>,

    /// 当前选中的提交哈希集合。
    pub selected_ids: Vec<String>,

    /// 整页详情当前选中的文件路径。
    pub selected_path: Option<String>,

    /// 当前已展开的文件路径列表。
    pub expanded_paths: Vec<String>,

    /// 当前正在加载补丁的文件路径列表。
    pub loading_paths: Vec<String>,

    /// 正在查找定位的提交哈希。
    pub lookup: Option<String>,

    /// 列表待滚动到的提交哈希。
    pub scroll_target: Option<String>,

    /// 未找到的提交短哈希。
    pub lookup_not_found_short_id: Option<String>,

    /// 切换范围后待恢复的列表滚动偏移。
    pub pending_scroll: Option<f64>,

    /// 从侧边栏之外请求显示选中引用的累计次数。
    pub reveal_requests: u64,

    /// 是否显示文件树分段。
    pub shows_tree: bool,

    /// 是否处于整页提交详情模式。
    pub shows_commit_page: bool,

    /// 变更集内存文件过滤范围。
    pub file_search_kind: Option<HistoryFileSearchKind>,

    /// 变更集内存文件过滤文本。
    pub file_search_text: String,

    /// 手动选择的 Compare to 基准分支。
    pub comparison_base: Option<String>,

    /// 整页详情回到的提交（可能不在当前已加载分页内）。
    pub revealed_commit: Option<HistoryCommit>,

    /// 当前单选的有效提交（多选时为 `None`）。
    pub selected_commit: Option<HistoryCommit>,

    /// 当前已生成的补丁描述符（需要选中单提交且文件在变更集内）。
    pub active_query: HistoryQuerySpec,
}

/// 为当前单选提交和指定文件路径构造补丁描述符时使用的辅助输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryFileDiffDescriptor {
    /// 所属提交完整哈希。
    pub commit_id: String,

    /// 目标文件变更条目。
    pub file: CommitFileChange,

    /// 合并提交比较模式。
    pub merge_mode: MergeDiffMode,
}

/// 在 Tokio 工作线程读取完成的引用快照与上游双向计数准备结果（不持锁修改状态机）。
#[derive(Debug, Clone)]
pub struct PreparedHistoryReferenceRefresh {
    /// 读取到的最新引用快照。
    pub snapshot: ReferenceSnapshot,

    /// 各本地分支相对上游的双向提交数。
    pub divergence: HashMap<String, ReferenceDivergence>,
}

/// 在 Tokio 工作线程读取完成的父分支双向计数准备结果。
#[derive(Debug, Clone)]
pub struct PreparedHistoryParentDivergences {
    /// 各本地分支相对父分支的双向提交数（失败或无快照时为 `None`）。
    pub parents: Option<HashMap<String, ReferenceDivergence>>,
}

/// 在 Tokio 工作线程读取完成的历史分页原始页准备结果（不持锁修改状态机）。
#[derive(Debug, Clone)]
pub struct PreparedHistoryPage {
    /// 分批读取并拼接好的原始提交页列表。
    pub pages: Vec<HistoryPageRaw>,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 读取前或循环中是否已被取消。
    pub cancelled: bool,
}

impl PreparedHistoryPage {
    /// 返回本次读取到的提交条数。
    pub fn slice_count(&self) -> usize {
        self.pages
            .iter()
            .map(|page| page.records.len() / HISTORY_RECORD_STRIDE)
            .sum()
    }
}

/// 在 Tokio 工作线程统计完成的提交总数准备结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedHistoryCount {
    /// 统计到的提交总数（失败或空起点时为 `None`）。
    pub count: Option<usize>,
}

/// 在 Tokio 工作线程读取完成的提交变更集准备结果。
#[derive(Debug, Clone)]
pub struct PreparedHistoryChanges {
    /// 读取到的提交变更文件列表。
    pub files: Vec<CommitFileChange>,
}

/// 在 Tokio 工作线程读取完成的单文件补丁准备结果。
#[derive(Debug, Clone)]
pub struct PreparedHistoryDiff {
    /// 读取到的单文件补丁。
    pub diff: CommitDiffRaw,
}

/// 单文件补丁读取失败提交结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryDiffFailOutcome {
    /// 失败是否仍归属当前代次与选区。
    pub applied: bool,

    /// 是否应向界面报告错误（后台刷新已有缓存时静默保留）。
    pub should_report: bool,

    /// 是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,
}

/// 在 Tokio 工作线程读取完成的分支基准与父分支比较准备结果。
#[derive(Debug, Clone)]
pub struct PreparedHistoryComparison {
    /// 目标分支与基准 / 父分支的比较映射。
    pub results: HashMap<String, HistoryBaseComparison>,

    /// 读取过程中是否已被取消。
    pub cancelled: bool,
}

/// 在 Tokio 工作线程查询完成的提交排位与可达性准备结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedHistoryLookupPosition {
    /// 提交排位是否在慢查找阈值之内。
    pub is_within_threshold: bool,

    /// 提交是否在当前历史起点内可达。
    pub is_reachable: bool,
}
