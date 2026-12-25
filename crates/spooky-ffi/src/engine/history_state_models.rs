//! 历史列表无头引擎的 UniFFI 数据模型、票据与结果类型转换。

use std::collections::HashMap;
use std::sync::Arc;

use spooky_core::engine::history_state::compare_lookup::HistoryPageLookupOutcome;
use spooky_core::engine::history_state::{
    HistoryApplyReferencesOutcome, HistoryBaseComparison, HistoryChangesOutcome,
    HistoryChangesTicket, HistoryComparisonOutcome, HistoryComparisonTicket,
    HistoryContinueLookupAction, HistoryCountOutcome, HistoryCountTicket, HistoryDiffFailOutcome,
    HistoryDiffOutcome, HistoryDiffTicket, HistoryFileDiffDescriptor, HistoryLocateOutcome,
    HistoryLookupCheckAction, HistoryLookupCheckTicket, HistoryLookupPositionOutcome,
    HistoryPageOutcome, HistoryPageTicket, HistoryReferenceReadResult,
    HistoryReferenceRefreshTicket, HistoryRefreshDiffTarget, HistoryReloadPrepareOutcome,
    HistorySelectReferencesOutcome, HistoryStateSnapshot, PreparedHistoryChanges,
    PreparedHistoryComparison, PreparedHistoryCount, PreparedHistoryDiff,
    PreparedHistoryLookupPosition, PreparedHistoryPage, PreparedHistoryParentDivergences,
    PreparedHistoryReferenceRefresh,
};

use crate::history::{FfiCommitDiff, FfiCommitFileChange, FfiHistoryQuery, FfiMergeDiffMode};
use crate::references::{
    FfiBranchComparison, FfiBranchCondition, FfiReferenceDivergence, FfiReferenceSnapshot,
    FfiRepositoryReference,
};
use crate::rewrite::FfiHistoryCommit;

use super::history_states::FfiHistoryFileSearchKind;

/// 所选本地分支与基准 / 父分支比较摘要的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiHistoryBaseComparison {
    /// 所选本地分支。
    pub branch: FfiRepositoryReference,

    /// 基准分支或父分支。
    pub base: FfiRepositoryReference,

    /// 分叉点提交哈希。
    pub fork_point: Option<String>,

    /// 双向提交数与合并预览。
    pub comparison: Option<FfiBranchComparison>,

    /// 该基准是否为所选分支的父分支。
    pub is_parent: bool,
}

impl From<HistoryBaseComparison> for FfiHistoryBaseComparison {
    fn from(value: HistoryBaseComparison) -> Self {
        Self {
            branch: value.branch.into(),
            base: value.base.into(),
            fork_point: value.fork_point,
            comparison: value.comparison.map(Into::into),
            is_parent: value.is_parent,
        }
    }
}

/// 单次引用读取票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiHistoryReferenceRefreshTicket {
    /// 底层核心引用读取票据。
    pub(super) inner: HistoryReferenceRefreshTicket,
}

#[uniffi::export]
impl FfiHistoryReferenceRefreshTicket {
    /// 返回发起本次读取时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回本次引用读取是否记入 Activity。
    pub fn records(&self) -> bool {
        self.inner.records
    }
}

/// 引用快照应用结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiHistoryApplyReferencesOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 引用快照或 `HEAD` 哈希是否变化。
    pub changed: bool,

    /// 是否应立即以后台刷新模式重读提交列表。
    pub should_reload_commits: bool,

    /// 重载提交是否记入 Activity。
    pub reload_records: bool,

    /// 切回仓库恢复的引用已不存在。
    pub restore_failed: bool,

    /// 选中引用集合是否发生变更。
    pub selected_references_changed: bool,

    /// 最新生效的选中引用列表。
    pub selected_references: Vec<String>,

    /// 等待首个快照到达后再核对的提交哈希。
    pub pending_lookup_id: Option<String>,

    /// 各本地分支整理状态列表。
    pub conditions: Vec<FfiBranchCondition>,
}

impl From<HistoryApplyReferencesOutcome> for FfiHistoryApplyReferencesOutcome {
    fn from(outcome: HistoryApplyReferencesOutcome) -> Self {
        Self {
            applied: outcome.applied,
            changed: outcome.changed,
            should_reload_commits: outcome.should_reload_commits,
            reload_records: outcome.reload_records,
            restore_failed: outcome.restore_failed,
            selected_references_changed: outcome.selected_references_changed,
            selected_references: outcome.selected_references,
            pending_lookup_id: outcome.pending_lookup_id,
            conditions: outcome.conditions.into_iter().map(Into::into).collect(),
        }
    }
}

/// 完整引用读取结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiHistoryReferenceReadResult {
    /// 应用结果摘要。
    pub outcome: FfiHistoryApplyReferencesOutcome,

    /// 读取到的最新引用快照。
    pub snapshot: FfiReferenceSnapshot,

    /// 各本地分支相对上游的双向提交数。
    pub divergence: HashMap<String, FfiReferenceDivergence>,
}

impl From<HistoryReferenceReadResult> for FfiHistoryReferenceReadResult {
    fn from(result: HistoryReferenceReadResult) -> Self {
        Self {
            outcome: result.outcome.into(),
            snapshot: result.snapshot.into(),
            divergence: result
                .divergence
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
        }
    }
}

/// 切换选中引用范围结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiHistorySelectReferencesOutcome {
    /// 选中引用是否变化。
    pub changed: bool,

    /// 最新选中引用列表。
    pub selected_references: Vec<String>,

    /// 提交选区是否因切换作用域变化。
    pub selected_ids_changed: bool,

    /// 最新提交选区哈希列表。
    pub selected_ids: Vec<String>,

    /// 新范围上次记住的待恢复滚动偏移。
    pub pending_scroll: Option<f64>,
}

impl From<HistorySelectReferencesOutcome> for FfiHistorySelectReferencesOutcome {
    fn from(outcome: HistorySelectReferencesOutcome) -> Self {
        Self {
            changed: outcome.changed,
            selected_references: outcome.selected_references,
            selected_ids_changed: outcome.selected_ids_changed,
            selected_ids: outcome.selected_ids,
            pending_scroll: outcome.pending_scroll,
        }
    }
}

/// 从外部入口揭示引用并递增揭示计数的结果。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiHistoryRevealReferencesOutcome {
    /// 累计揭示请求次数。
    pub reveal_requests: u64,

    /// 引用切换结果。
    pub select_outcome: FfiHistorySelectReferencesOutcome,
}

/// 分页加载票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiHistoryPageTicket {
    /// 底层核心分页票据。
    pub(super) inner: HistoryPageTicket,
}

#[uniffi::export]
impl FfiHistoryPageTicket {
    /// 返回所属引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回分页子代次。
    pub fn page_generation(&self) -> u64 {
        self.inner.page_generation
    }

    /// 返回是否替换第 0 页。
    pub fn replacing(&self) -> bool {
        self.inner.replacing
    }

    /// 返回刷新时保留的已加载条数。
    pub fn keeping(&self) -> u64 {
        self.inner.keeping as u64
    }

    /// 返回本次分页是否记入 Activity。
    pub fn records(&self) -> bool {
        self.inner.records
    }
}

/// 提交总数统计票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiHistoryCountTicket {
    /// 底层核心计数票据。
    pub(super) inner: HistoryCountTicket,
}

#[uniffi::export]
impl FfiHistoryCountTicket {
    /// 返回所属引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回分页子代次。
    pub fn page_generation(&self) -> u64 {
        self.inner.page_generation
    }

    /// 返回是否记入 Activity。
    pub fn records(&self) -> bool {
        self.inner.records
    }
}

/// 分支基准 / 父分支比较票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiHistoryComparisonTicket {
    /// 底层核心比较票据。
    pub(super) inner: HistoryComparisonTicket,
}

/// 提交变更集加载票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiHistoryChangesTicket {
    /// 底层核心变更集票据。
    pub(super) inner: HistoryChangesTicket,
}

#[uniffi::export]
impl FfiHistoryChangesTicket {
    /// 返回所属引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回变更集子代次。
    pub fn change_generation(&self) -> u64 {
        self.inner.change_generation
    }

    /// 返回目标提交完整哈希。
    pub fn commit_id(&self) -> String {
        self.inner.commit_id.clone()
    }

    /// 返回是否为后台刷新重读。
    pub fn refreshing(&self) -> bool {
        self.inner.refreshing
    }
}

/// 单文件提交补丁加载票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiHistoryDiffTicket {
    /// 底层核心补丁票据。
    pub(super) inner: HistoryDiffTicket,
}

#[uniffi::export]
impl FfiHistoryDiffTicket {
    /// 返回所属引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回变更集子代次。
    pub fn change_generation(&self) -> u64 {
        self.inner.change_generation
    }

    /// 返回补丁子代次。
    pub fn diff_generation(&self) -> u64 {
        self.inner.diff_generation
    }

    /// 返回目标文件路径。
    pub fn path(&self) -> String {
        self.inner.file.path.clone()
    }

    /// 返回目标提交完整哈希。
    pub fn commit_id(&self) -> String {
        self.inner.commit_id.clone()
    }

    /// 返回是否为后台刷新重读。
    pub fn refreshing(&self) -> bool {
        self.inner.refreshing
    }
}

/// 定位核对票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiHistoryLookupCheckTicket {
    /// 底层核心核对票据。
    pub(super) inner: HistoryLookupCheckTicket,
}

#[uniffi::export]
impl FfiHistoryLookupCheckTicket {
    /// 返回核对请求序号。
    pub fn request(&self) -> u64 {
        self.inner.request
    }

    /// 返回目标提交完整哈希。
    pub fn id(&self) -> String {
        self.inner.id.clone()
    }
}

/// 推进查找流程后续动作的 FFI 枚举。
#[derive(uniffi::Enum)]
#[allow(clippy::large_enum_variant)]
pub enum FfiHistoryContinueLookupAction {
    /// 无需进一步操作。
    None,

    /// 已在已加载分页中找到提交。
    Found {
        /// 目标提交完整哈希。
        id: String,

        /// 提交记录。
        commit: Option<FfiHistoryCommit>,

        /// 是否需补读变更集。
        should_load_changes: bool,
    },

    /// 到达历史末尾仍未找到。
    NotFound {
        /// 8 位短哈希。
        short_id: String,
    },

    /// 已确认续载，按 1000 条扩大加载下一页。
    LoadNextPage {
        /// 下一页加载票据。
        ticket: Arc<FfiHistoryPageTicket>,
    },

    /// 尚未确认位置，需在当前列表范围内核对排位。
    CheckPosition {
        /// 位置核对票据。
        ticket: Arc<FfiHistoryLookupCheckTicket>,
    },
}

impl From<HistoryContinueLookupAction> for FfiHistoryContinueLookupAction {
    fn from(action: HistoryContinueLookupAction) -> Self {
        match action {
            HistoryContinueLookupAction::None => Self::None,

            HistoryContinueLookupAction::Found {
                id,
                commit,
                should_load_changes,
            } => Self::Found {
                id,
                commit: commit.map(Into::into),
                should_load_changes,
            },

            HistoryContinueLookupAction::NotFound { short_id } => Self::NotFound { short_id },

            HistoryContinueLookupAction::LoadNextPage { ticket } => Self::LoadNextPage {
                ticket: Arc::new(FfiHistoryPageTicket { inner: ticket }),
            },

            HistoryContinueLookupAction::CheckPosition { ticket } => Self::CheckPosition {
                ticket: Arc::new(FfiHistoryLookupCheckTicket { inner: ticket }),
            },
        }
    }
}

/// 准备重载历史列表同步结果的 FFI 表示。
#[derive(uniffi::Record)]
pub struct FfiHistoryReloadPrepareOutcome {
    /// 是否立即清空了已有提交列表。
    pub cleared_commits: bool,

    /// 当前范围是否为空根集合。
    pub empty_roots: bool,

    /// 提交选区是否在空根结算时被清空。
    pub selection_changed: bool,

    /// 结算后的提交选区列表。
    pub selected_ids: Vec<String>,

    /// 空根情况下更新的提交总数。
    pub commit_count: Option<u64>,

    /// 首屏分页加载票据。
    pub page_ticket: Option<Arc<FfiHistoryPageTicket>>,

    /// 提交总数计数票据。
    pub count_ticket: Option<Arc<FfiHistoryCountTicket>>,

    /// 基准 / 父分支比较票据。
    pub comparison_ticket: Option<Arc<FfiHistoryComparisonTicket>>,

    /// 空根结算后的查找后续动作。
    pub continue_lookup_action: FfiHistoryContinueLookupAction,
}

impl From<HistoryReloadPrepareOutcome> for FfiHistoryReloadPrepareOutcome {
    fn from(outcome: HistoryReloadPrepareOutcome) -> Self {
        Self {
            cleared_commits: outcome.cleared_commits,
            empty_roots: outcome.empty_roots,
            selection_changed: outcome.selection_changed,
            selected_ids: outcome.selected_ids,
            commit_count: outcome.commit_count.map(|count| count as u64),
            page_ticket: outcome
                .page_ticket
                .map(|inner| Arc::new(FfiHistoryPageTicket { inner })),
            count_ticket: outcome
                .count_ticket
                .map(|inner| Arc::new(FfiHistoryCountTicket { inner })),
            comparison_ticket: outcome
                .comparison_ticket
                .map(|inner| Arc::new(FfiHistoryComparisonTicket { inner })),
            continue_lookup_action: outcome.continue_lookup_action.into(),
        }
    }
}

/// 单次历史提交分页读取结果的 FFI 表示。
#[derive(uniffi::Record)]
pub struct FfiHistoryPageOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 是否整体替换第 0 页。
    pub replacing: bool,

    /// 新增提交起始下标。
    pub slice_offset: u64,

    /// 本次读取到的提交条数。
    pub slice_count: u64,

    /// 缓冲总提交条数。
    pub total_count: u64,

    /// 是否仍有下一页。
    pub has_more: bool,

    /// 提交选区是否变化。
    pub selection_changed: bool,

    /// 最新提交选区列表。
    pub selected_ids: Vec<String>,

    /// 选区未变且需后台重读变更集。
    pub should_reload_changes: bool,

    /// 分页结束后的查找后续动作。
    pub continue_lookup_action: FfiHistoryContinueLookupAction,
}

impl From<HistoryPageOutcome> for FfiHistoryPageOutcome {
    fn from(outcome: HistoryPageOutcome) -> Self {
        Self {
            applied: outcome.applied,
            replacing: outcome.replacing,
            slice_offset: outcome.slice_offset as u64,
            slice_count: outcome.slice_count as u64,
            total_count: outcome.total_count as u64,
            has_more: outcome.has_more,
            selection_changed: outcome.selection_changed,
            selected_ids: outcome.selected_ids,
            should_reload_changes: outcome.should_reload_changes,
            continue_lookup_action: outcome.continue_lookup_action.into(),
        }
    }
}

/// 提交总数异步统计结果的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, uniffi::Record)]
pub struct FfiHistoryCountOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 提交总数（上限 50,000）。
    pub count: Option<u64>,
}

impl From<HistoryCountOutcome> for FfiHistoryCountOutcome {
    fn from(outcome: HistoryCountOutcome) -> Self {
        Self {
            applied: outcome.applied,
            count: outcome.count.map(|count| count as u64),
        }
    }
}

/// 基准 / 父分支比较结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Default, uniffi::Record)]
pub struct FfiHistoryComparisonOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 最新基准比较结果。
    pub base_comparison: Option<FfiHistoryBaseComparison>,

    /// 最新父分支比较结果。
    pub parent_comparison: Option<FfiHistoryBaseComparison>,
}

impl From<HistoryComparisonOutcome> for FfiHistoryComparisonOutcome {
    fn from(outcome: HistoryComparisonOutcome) -> Self {
        Self {
            applied: outcome.applied,
            base_comparison: outcome.base_comparison.map(Into::into),
            parent_comparison: outcome.parent_comparison.map(Into::into),
        }
    }
}

/// 后台刷新变更集后需重读的补丁目标 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryRefreshDiffTarget {
    /// 文件路径。
    pub path: String,

    /// 是否放行大 Diff。
    pub show_large: bool,
}

impl From<HistoryRefreshDiffTarget> for FfiHistoryRefreshDiffTarget {
    fn from(target: HistoryRefreshDiffTarget) -> Self {
        Self {
            path: target.path,
            show_large: target.show_large,
        }
    }
}

/// 提交变更集加载与合并结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryChangesOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 是否为后台刷新重读。
    pub refreshing: bool,

    /// 变更集内容是否变化。
    pub changes_modified: bool,

    /// 变更文件列表。
    pub changes: Vec<FfiCommitFileChange>,

    /// 已展开路径集合是否变化。
    pub expanded_paths_modified: bool,

    /// 最新已展开路径列表。
    pub expanded_paths: Vec<String>,

    /// 整页详情选中路径是否变化。
    pub selected_path_changed: bool,

    /// 最新整页详情选中路径。
    pub selected_path: Option<String>,

    /// 是否裁剪了多余已读补丁。
    pub diffs_pruned: bool,

    /// 是否裁剪了多余补丁失败记录。
    pub diff_failures_pruned: bool,

    /// 首次加载满足自动展开阈值的路径列表。
    pub auto_expand_paths: Vec<String>,

    /// 后台刷新重读需复查的单文件补丁目标列表。
    pub refresh_diff_targets: Vec<FfiHistoryRefreshDiffTarget>,
}

impl From<HistoryChangesOutcome> for FfiHistoryChangesOutcome {
    fn from(outcome: HistoryChangesOutcome) -> Self {
        Self {
            applied: outcome.applied,
            refreshing: outcome.refreshing,
            changes_modified: outcome.changes_modified,
            changes: outcome.changes.into_iter().map(Into::into).collect(),
            expanded_paths_modified: outcome.expanded_paths_modified,
            expanded_paths: outcome.expanded_paths,
            selected_path_changed: outcome.selected_path_changed,
            selected_path: outcome.selected_path,
            diffs_pruned: outcome.diffs_pruned,
            diff_failures_pruned: outcome.diff_failures_pruned,
            auto_expand_paths: outcome.auto_expand_paths,
            refresh_diff_targets: outcome
                .refresh_diff_targets
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// 单文件提交补丁读取结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryDiffOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 是否为后台刷新静默重读。
    pub refreshing: bool,

    /// 补丁内容是否与现有缓存不同。
    pub diff_modified: bool,

    /// 最新补丁数据（`diff_modified == true` 时提供）。
    pub diff: Option<FfiCommitDiff>,

    /// 是否清除了该路径先前的失败状态。
    pub failure_cleared: bool,

    /// 是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,
}

impl TryFrom<HistoryDiffOutcome> for FfiHistoryDiffOutcome {
    type Error = crate::history::FfiHistoryError;

    fn try_from(outcome: HistoryDiffOutcome) -> Result<Self, Self::Error> {
        let diff = outcome.diff.map(FfiCommitDiff::try_from).transpose()?;

        Ok(Self {
            applied: outcome.applied,
            refreshing: outcome.refreshing,
            diff_modified: outcome.diff_modified,
            diff,
            failure_cleared: outcome.failure_cleared,
            loading_removed: outcome.loading_removed,
        })
    }
}

/// 文件搜索后对账选中路径的结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryReconcileSelectedPathOutcome {
    /// 是否发生了清除动作。
    pub changed: bool,

    /// 更新后的选中路径。
    pub selected_path: Option<String>,
}

/// 全部展开或收起变更集的结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryExpandAllOutcome {
    /// 最新已展开路径列表。
    pub expanded_paths: Vec<String>,

    /// 展开时需要加载补丁的路径列表。
    pub paths_to_load: Vec<String>,
}

/// 提交补丁纯值描述符的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryFileDiffDescriptor {
    /// 所属提交完整哈希。
    pub commit_id: String,

    /// 目标文件变更条目。
    pub file: FfiCommitFileChange,

    /// 合并提交比较模式。
    pub merge_mode: FfiMergeDiffMode,
}

impl From<HistoryFileDiffDescriptor> for FfiHistoryFileDiffDescriptor {
    fn from(descriptor: HistoryFileDiffDescriptor) -> Self {
        Self {
            commit_id: descriptor.commit_id,
            file: descriptor.file.into(),
            merge_mode: descriptor.merge_mode.into(),
        }
    }
}

/// 调用 `confirm_lookup` 同步决策结果的 FFI 枚举。
#[derive(uniffi::Enum)]
pub enum FfiHistoryLookupCheckAction {
    /// 正在放行，立即执行。
    ProceedImmediately,

    /// 已在当前无过滤全部历史里，放行后执行。
    ReleaseAndProceed {
        /// 目标提交完整哈希。
        id: String,
    },

    /// 尚未读到引用快照，已登记等待快照到达。
    PendingSnapshot,

    /// 需要异步核对位置。
    CheckPosition {
        /// 位置核对票据。
        ticket: Arc<FfiHistoryLookupCheckTicket>,
    },
}

impl From<HistoryLookupCheckAction> for FfiHistoryLookupCheckAction {
    fn from(action: HistoryLookupCheckAction) -> Self {
        match action {
            HistoryLookupCheckAction::ProceedImmediately => Self::ProceedImmediately,
            HistoryLookupCheckAction::ReleaseAndProceed { id } => Self::ReleaseAndProceed { id },
            HistoryLookupCheckAction::PendingSnapshot => Self::PendingSnapshot,
            HistoryLookupCheckAction::CheckPosition { ticket } => Self::CheckPosition {
                ticket: Arc::new(FfiHistoryLookupCheckTicket { inner: ticket }),
            },
        }
    }
}

/// 异步核对提交位置结果 FFI 枚举。
#[derive(Debug, Clone, PartialEq, Eq, Default, uniffi::Enum)]
pub enum FfiHistoryLookupPositionOutcome {
    /// 核对已过期。
    #[default]
    Stale,

    /// 不可达或读取失败，直接切到列表处理。
    ProceedDirectly,

    /// 排在阈值内，放行并执行。
    ReleaseAndProceed {
        /// 目标提交完整哈希。
        id: String,
    },

    /// 排在阈值之后，需弹窗询问用户。
    AskSlowLookup {
        /// 请求序号。
        request: u64,

        /// 8 位短哈希。
        short_id: String,
    },
}

impl From<HistoryLookupPositionOutcome> for FfiHistoryLookupPositionOutcome {
    fn from(outcome: HistoryLookupPositionOutcome) -> Self {
        match outcome {
            HistoryLookupPositionOutcome::Stale => Self::Stale,
            HistoryLookupPositionOutcome::ProceedDirectly => Self::ProceedDirectly,
            HistoryLookupPositionOutcome::ReleaseAndProceed { id } => {
                Self::ReleaseAndProceed { id }
            }
            HistoryLookupPositionOutcome::AskSlowLookup { request, short_id } => {
                Self::AskSlowLookup { request, short_id }
            }
        }
    }
}

/// 列表内部定位核对位置结果的 FFI 枚举。
#[derive(uniffi::Enum)]
pub enum FfiHistoryPageLookupOutcome {
    /// 已过期或取消。
    Stale,

    /// 不在历史里。
    NotFound {
        /// 8 位短哈希。
        short_id: String,
    },

    /// 排在阈值内，已发放 1000 条续载票据。
    LoadNextPage {
        /// 下一页加载票据。
        ticket: Arc<FfiHistoryPageTicket>,
    },

    /// 排在阈值之后，需询问用户是否继续加载。
    AskSlowLookup {
        /// 完整哈希。
        id: String,

        /// 8 位短哈希。
        short_id: String,

        /// 发起询问时的代次。
        generation: u64,
    },
}

impl From<HistoryPageLookupOutcome> for FfiHistoryPageLookupOutcome {
    fn from(outcome: HistoryPageLookupOutcome) -> Self {
        match outcome {
            HistoryPageLookupOutcome::Stale => Self::Stale,
            HistoryPageLookupOutcome::NotFound { short_id } => Self::NotFound { short_id },
            HistoryPageLookupOutcome::LoadNextPage { ticket } => Self::LoadNextPage {
                ticket: Arc::new(FfiHistoryPageTicket { inner: ticket }),
            },
            HistoryPageLookupOutcome::AskSlowLookup {
                id,
                short_id,
                generation,
            } => Self::AskSlowLookup {
                id,
                short_id,
                generation,
            },
        }
    }
}

/// 执行 `locate` / `reveal_commit` 后的调度摘要 FFI 表示。
#[derive(uniffi::Record)]
pub struct FfiHistoryLocateOutcome {
    /// 从分支筛选切回全部历史时的引用切换结果。
    pub references_outcome: Option<FfiHistorySelectReferencesOutcome>,

    /// 是否需要重载历史提交。
    pub should_reload_commits: bool,

    /// 选区是否变化。
    pub selected_ids_changed: bool,

    /// 是否需触发变更集读取。
    pub should_load_changes: bool,

    /// 紧随其后的查找动作。
    pub continue_lookup_action: FfiHistoryContinueLookupAction,
}

impl From<HistoryLocateOutcome> for FfiHistoryLocateOutcome {
    fn from(outcome: HistoryLocateOutcome) -> Self {
        Self {
            references_outcome: outcome.references_outcome.map(Into::into),
            should_reload_commits: outcome.should_reload_commits,
            selected_ids_changed: outcome.selected_ids_changed,
            should_load_changes: outcome.should_load_changes,
            continue_lookup_action: outcome.continue_lookup_action.into(),
        }
    }
}

/// 历史无头状态机只读标量快照 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiHistoryStateSnapshot {
    /// 引擎总代次。
    pub generation: u64,

    /// 分页代次。
    pub page_generation: u64,

    /// 单调递增修订号。
    pub revision: u64,

    /// 已加载提交总条数。
    pub commit_count_loaded: u64,

    /// 提交总数统计。
    pub total_commit_count: Option<u64>,

    /// 是否仍有下一页。
    pub has_more: bool,

    /// 是否正在加载分页或核对查找。
    pub is_loading: bool,

    /// 进行中的分页是否为后台刷新重载。
    pub is_refreshing_commits: bool,

    /// 是否正在读取变更集。
    pub is_loading_changes: bool,

    /// 变更集已读出的提交哈希。
    pub loaded_changes_id: Option<String>,

    /// 当前选中的引用集合。
    pub selected_references: Vec<String>,

    /// 当前选中的提交哈希集合。
    pub selected_ids: Vec<String>,

    /// 整页详情选中的文件路径。
    pub selected_path: Option<String>,

    /// 已展开的文件路径列表。
    pub expanded_paths: Vec<String>,

    /// 正在加载补丁的文件路径列表。
    pub loading_paths: Vec<String>,

    /// 正在查找定位的提交哈希。
    pub lookup: Option<String>,

    /// 列表待滚动到的提交哈希。
    pub scroll_target: Option<String>,

    /// 未找到的提交短哈希。
    pub lookup_not_found_short_id: Option<String>,

    /// 切换范围后待恢复的滚动偏移。
    pub pending_scroll: Option<f64>,

    /// 从侧边栏之外揭示选中引用的累计次数。
    pub reveal_requests: u64,

    /// 是否显示文件树分段。
    pub shows_tree: bool,

    /// 是否处于整页提交详情。
    pub shows_commit_page: bool,

    /// 变更集内存过滤范围。
    pub file_search_kind: Option<FfiHistoryFileSearchKind>,

    /// 变更集内存过滤文本。
    pub file_search_text: String,

    /// 手动选择的 Compare to 基准分支。
    pub comparison_base: Option<String>,

    /// 整页详情回到的提交。
    pub revealed_commit: Option<FfiHistoryCommit>,

    /// 当前单选的有效提交。
    pub selected_commit: Option<FfiHistoryCommit>,

    /// 当前已激活的查询规格。
    pub active_query: FfiHistoryQuery,
}

impl From<HistoryStateSnapshot> for FfiHistoryStateSnapshot {
    fn from(snapshot: HistoryStateSnapshot) -> Self {
        Self {
            generation: snapshot.generation,
            page_generation: snapshot.page_generation,
            revision: snapshot.revision,
            commit_count_loaded: snapshot.commit_count_loaded as u64,
            total_commit_count: snapshot.total_commit_count.map(|count| count as u64),
            has_more: snapshot.has_more,
            is_loading: snapshot.is_loading,
            is_refreshing_commits: snapshot.is_refreshing_commits,
            is_loading_changes: snapshot.is_loading_changes,
            loaded_changes_id: snapshot.loaded_changes_id,
            selected_references: snapshot.selected_references,
            selected_ids: snapshot.selected_ids,
            selected_path: snapshot.selected_path,
            expanded_paths: snapshot.expanded_paths,
            loading_paths: snapshot.loading_paths,
            lookup: snapshot.lookup,
            scroll_target: snapshot.scroll_target,
            lookup_not_found_short_id: snapshot.lookup_not_found_short_id,
            pending_scroll: snapshot.pending_scroll,
            reveal_requests: snapshot.reveal_requests,
            shows_tree: snapshot.shows_tree,
            shows_commit_page: snapshot.shows_commit_page,
            file_search_kind: snapshot.file_search_kind.map(Into::into),
            file_search_text: snapshot.file_search_text,
            comparison_base: snapshot.comparison_base,
            revealed_commit: snapshot.revealed_commit.map(Into::into),
            selected_commit: snapshot.selected_commit.map(Into::into),
            active_query: snapshot.active_query.into(),
        }
    }
}

/// 在 Tokio 读取完成的引用刷新准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedHistoryReferenceRefresh {
    /// 底层核心引用刷新准备结果。
    pub(super) inner: PreparedHistoryReferenceRefresh,
}

#[uniffi::export]
impl FfiPreparedHistoryReferenceRefresh {
    /// 返回本次读取到的引用快照（供表现层记录 Activity 变更）。
    pub fn snapshot(&self) -> FfiReferenceSnapshot {
        self.inner.snapshot.clone().into()
    }

    /// 返回本次读取到的上游双向计数映射。
    pub fn divergence(&self) -> HashMap<String, FfiReferenceDivergence> {
        self.inner
            .divergence
            .iter()
            .map(|(k, v)| (k.clone(), (*v).into()))
            .collect()
    }
}

/// 在 Tokio 读取完成的父分支双向计数准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedHistoryParentDivergences {
    /// 底层核心父分支计数准备结果。
    pub(super) inner: PreparedHistoryParentDivergences,
}

/// 在 Tokio 读取完成的历史分页准备句柄（不透明 UniFFI 对象，零数组序列化开销）。
#[derive(uniffi::Object)]
pub struct FfiPreparedHistoryPage {
    /// 底层核心分页准备结果。
    pub(super) inner: PreparedHistoryPage,
}

#[uniffi::export]
impl FfiPreparedHistoryPage {
    /// 返回本次读取到的提交条数。
    pub fn slice_count(&self) -> u64 {
        self.inner.slice_count() as u64
    }
}

/// 在 Tokio 统计完成的提交总数准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedHistoryCount {
    /// 底层核心计数准备结果。
    pub(super) inner: PreparedHistoryCount,
}

/// 在 Tokio 读取完成的提交变更集准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedHistoryChanges {
    /// 底层核心变更集准备结果。
    pub(super) inner: PreparedHistoryChanges,
}

/// 在 Tokio 读取完成的单文件补丁准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedHistoryDiff {
    /// 底层核心补丁准备结果。
    pub(super) inner: PreparedHistoryDiff,
}

/// 单文件补丁失败处理结果的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiHistoryDiffFailOutcome {
    /// 失败是否仍归属当前代次与选区。
    pub applied: bool,

    /// 是否应向界面报告错误。
    pub should_report: bool,

    /// 是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,
}

impl From<HistoryDiffFailOutcome> for FfiHistoryDiffFailOutcome {
    fn from(value: HistoryDiffFailOutcome) -> Self {
        Self {
            applied: value.applied,
            should_report: value.should_report,
            loading_removed: value.loading_removed,
        }
    }
}

/// 在 Tokio 读取完成的分支比较准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedHistoryComparison {
    /// 底层核心分支比较准备结果。
    pub(super) inner: PreparedHistoryComparison,
}

/// 在 Tokio 查询完成的提交排位与可达性准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedHistoryLookupPosition {
    /// 底层核心查找排位准备结果。
    pub(super) inner: PreparedHistoryLookupPosition,
}
