//! 分支整理无头状态机及其配套票据、列表条目与搜索范围的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;

use spooky_core::engine::branches_review::{
    BranchesReviewComparePlan, BranchesReviewCompareTicket, BranchesReviewDetailTab,
    BranchesReviewDetailTicket, BranchesReviewFilter, BranchesReviewList, BranchesReviewListItem,
    BranchesReviewOpenComparison, BranchesReviewSearchOutcome, BranchesReviewSearchScope,
    BranchesReviewSelectBaseOutcome, BranchesReviewSort, BranchesReviewStateEngine,
    BranchesReviewStateSnapshot, archive_candidates, local_branches, origin_remote_branches,
    remote_branch_name,
};
use spooky_core::engine::ports::PersistencePort;
use spooky_core::hosting::PullRequest;
use spooky_core::references::comparison::BranchComparison;
use spooky_core::references::snapshot::{BranchCondition, ReferenceSnapshot, RepositoryReference};

use crate::git::FfiGitRunner;
use crate::hosting::FfiPullRequest;
use crate::references::{
    FfiBranchComparison, FfiBranchCondition, FfiBranchMetadata, FfiReferenceError,
    FfiRepositoryReference, run_reference_task,
};
use crate::runtime::FfiCancelToken;

use super::history_states::{
    FfiHistoryFileSearchKind, FfiHistorySearchConditionKind, FfiRevisionComparisonEngine,
};
use super::{FfiFilePersistence, FfiPersistenceAdapter, FfiPersistencePort};

/// 分支整理列表表头筛选项的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiBranchesReviewFilter {
    /// 不筛选。
    All,

    /// 非陈旧（活跃）分支。
    Active,

    /// 陈旧分支。
    Stale,

    /// 可干净合并或快进至基准的分支。
    Mergeable,

    /// 并入基准存在冲突的分支。
    MergeConflicts,

    /// 存在打开状态 PR / MR 的分支。
    WithPullRequest,

    /// 不存在打开状态 PR / MR 的分支。
    WithoutPullRequest,

    /// 上游已消失的本地分支。
    TrackingError,
}

impl From<FfiBranchesReviewFilter> for BranchesReviewFilter {
    fn from(value: FfiBranchesReviewFilter) -> Self {
        match value {
            FfiBranchesReviewFilter::All => Self::All,
            FfiBranchesReviewFilter::Active => Self::Active,
            FfiBranchesReviewFilter::Stale => Self::Stale,
            FfiBranchesReviewFilter::Mergeable => Self::Mergeable,
            FfiBranchesReviewFilter::MergeConflicts => Self::MergeConflicts,
            FfiBranchesReviewFilter::WithPullRequest => Self::WithPullRequest,
            FfiBranchesReviewFilter::WithoutPullRequest => Self::WithoutPullRequest,
            FfiBranchesReviewFilter::TrackingError => Self::TrackingError,
        }
    }
}

/// 分支整理列表表头排序属性的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiBranchesReviewSort {
    /// 按分支名自然排序。
    Name,

    /// 按提交时间戳排序。
    Date,
}

impl From<FfiBranchesReviewSort> for BranchesReviewSort {
    fn from(value: FfiBranchesReviewSort) -> Self {
        match value {
            FfiBranchesReviewSort::Name => Self::Name,
            FfiBranchesReviewSort::Date => Self::Date,
        }
    }
}

/// 分支整理单选详情标签页的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiBranchesReviewDetailTab {
    /// 提交列表页。
    Commits,

    /// 变更集页。
    Changeset,
}

impl From<BranchesReviewDetailTab> for FfiBranchesReviewDetailTab {
    fn from(value: BranchesReviewDetailTab) -> Self {
        match value {
            BranchesReviewDetailTab::Commits => Self::Commits,
            BranchesReviewDetailTab::Changeset => Self::Changeset,
        }
    }
}

/// 分支整理工具栏搜索范围的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiBranchesReviewSearchScope {
    /// 按分支名子序列过滤左侧列表。
    BranchName,

    /// 按提交条件过滤右侧详情提交列表。
    Commit {
        /// 提交搜索条件种类。
        kind: FfiHistorySearchConditionKind,
    },

    /// 按文件名或路径过滤右侧详情变更集。
    Changeset {
        /// 变更集搜索种类。
        kind: FfiHistoryFileSearchKind,
    },
}

impl From<BranchesReviewSearchScope> for FfiBranchesReviewSearchScope {
    fn from(value: BranchesReviewSearchScope) -> Self {
        match value {
            BranchesReviewSearchScope::BranchName => Self::BranchName,
            BranchesReviewSearchScope::Commit(kind) => Self::Commit { kind: kind.into() },
            BranchesReviewSearchScope::Changeset(kind) => Self::Changeset { kind: kind.into() },
        }
    }
}

impl From<FfiBranchesReviewSearchScope> for BranchesReviewSearchScope {
    fn from(value: FfiBranchesReviewSearchScope) -> Self {
        match value {
            FfiBranchesReviewSearchScope::BranchName => Self::BranchName,
            FfiBranchesReviewSearchScope::Commit { kind } => Self::Commit(kind.into()),
            FfiBranchesReviewSearchScope::Changeset { kind } => Self::Changeset(kind.into()),
        }
    }
}

/// 分支整理搜索范围切换或文本更新结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBranchesReviewSearchOutcome {
    /// 操作是否被接受。
    pub accepted: bool,

    /// 操作结束后的当前搜索范围。
    pub scope: FfiBranchesReviewSearchScope,

    /// 操作结束后工具栏搜索框应展示的文本。
    pub active_text: String,

    /// 触发了详情标签页自动切换时的目标标签页；未切页时为 `None`。
    pub switched_tab: Option<FfiBranchesReviewDetailTab>,
}

impl From<BranchesReviewSearchOutcome> for FfiBranchesReviewSearchOutcome {
    fn from(value: BranchesReviewSearchOutcome) -> Self {
        Self {
            accepted: value.accepted,
            scope: value.scope.into(),
            active_text: value.active_text,
            switched_tab: value.switched_tab.map(Into::into),
        }
    }
}

/// 传入分支整理状态机的引用快照输入 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBranchesReviewSnapshotInput {
    /// 仓库全部引用列表。
    pub references: Vec<FfiRepositoryReference>,

    /// 配置的远端名称列表。
    pub remotes: Vec<String>,

    /// 本地分支附加信息映射。
    pub metadata: HashMap<String, FfiBranchMetadata>,
}

impl From<FfiBranchesReviewSnapshotInput> for ReferenceSnapshot {
    fn from(value: FfiBranchesReviewSnapshotInput) -> Self {
        Self {
            references: value.references.into_iter().map(Into::into).collect(),
            remotes: value.remotes,
            metadata: value
                .metadata
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
            remote_settings_digests: HashMap::new(),
        }
    }
}

/// 分支整理批量比较票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiBranchesReviewCompareTicket {
    /// 底层批量比较票据。
    inner: BranchesReviewCompareTicket,
}

#[uniffi::export]
impl FfiBranchesReviewCompareTicket {
    /// 返回本次比较代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回基准分支完整引用名。
    pub fn base_id(&self) -> String {
        self.inner.base_id.clone()
    }

    /// 返回基准分支提交对象完整哈希。
    pub fn base_oid(&self) -> String {
        self.inner.base_oid.clone()
    }

    /// 返回待比较的候选分支条数。
    pub fn tip_count(&self) -> u64 {
        self.inner.tips.len() as u64
    }
}

/// 在 Tokio 后台读取完成的批量比较结果不透明句柄。
#[derive(uniffi::Object)]
pub struct FfiPreparedBranchesReviewCompare {
    /// 后台读出的批量比较映射。
    comparisons: HashMap<String, BranchComparison>,
}

/// 快照或基准更新后的批量比较规划结果 FFI 表示。
#[derive(uniffi::Enum)]
pub enum FfiBranchesReviewComparePlan {
    /// 基准与候选分支均未变化，跳过重算。
    Unchanged,

    /// 缺少执行器或有效提交基准，已清空比较缓存。
    Cleared,

    /// 需要按票据在后台执行新一轮批量比较。
    Run {
        /// 本轮批量比较票据。
        ticket: Arc<FfiBranchesReviewCompareTicket>,
    },
}

impl From<BranchesReviewComparePlan> for FfiBranchesReviewComparePlan {
    fn from(value: BranchesReviewComparePlan) -> Self {
        match value {
            BranchesReviewComparePlan::Unchanged => Self::Unchanged,
            BranchesReviewComparePlan::Cleared => Self::Cleared,
            BranchesReviewComparePlan::Run(inner) => Self::Run {
                ticket: Arc::new(FfiBranchesReviewCompareTicket { inner }),
            },
        }
    }
}

/// 单选详情分叉点读取票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiBranchesReviewDetailTicket {
    /// 底层分叉点读取票据。
    inner: BranchesReviewDetailTicket,
}

#[uniffi::export]
impl FfiBranchesReviewDetailTicket {
    /// 返回详情读取代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回选中分支完整引用名。
    pub fn branch_id(&self) -> String {
        self.inner.branch_id.clone()
    }

    /// 返回基准分支完整引用名。
    pub fn base_id(&self) -> String {
        self.inner.base_id.clone()
    }
}

/// 分叉点结算后打开详情比较所需参数的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBranchesReviewOpenComparison {
    /// 比较基准提交完整哈希。
    pub base_oid: String,

    /// 基准侧标题。
    pub base_title: String,

    /// 目标分支顶端提交完整哈希。
    pub target_oid: String,

    /// 目标侧标题。
    pub target_title: String,
}

impl From<BranchesReviewOpenComparison> for FfiBranchesReviewOpenComparison {
    fn from(value: BranchesReviewOpenComparison) -> Self {
        Self {
            base_oid: value.base_oid,
            base_title: value.base_title,
            target_oid: value.target_oid,
            target_title: value.target_title,
        }
    }
}

/// 切换基准分支后的同步规划结果 FFI 表示。
#[derive(uniffi::Record)]
pub struct FfiBranchesReviewSelectBaseOutcome {
    /// 重新规划的批量比较计划。
    pub compare_plan: FfiBranchesReviewComparePlan,

    /// 当前单选分支需要按新基准重算分叉点时的详情票据。
    pub detail_ticket: Option<Arc<FfiBranchesReviewDetailTicket>>,
}

impl From<BranchesReviewSelectBaseOutcome> for FfiBranchesReviewSelectBaseOutcome {
    fn from(value: BranchesReviewSelectBaseOutcome) -> Self {
        Self {
            compare_plan: value.compare_plan.into(),
            detail_ticket: value
                .detail_ticket
                .map(|inner| Arc::new(FfiBranchesReviewDetailTicket { inner })),
        }
    }
}

/// 分支整理列表单行条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBranchesReviewListItem {
    /// 分支引用本体。
    pub reference: FfiRepositoryReference,

    /// 是否为本地分支。
    pub is_local: bool,

    /// 已解析的远端短分支名。
    pub remote_branch_name: String,

    /// 与当前基准的比较结果。
    pub comparison: Option<FfiBranchComparison>,

    /// 本地分支的整理状态。
    pub condition: Option<FfiBranchCondition>,

    /// 匹配到的托管服务最近一条请求。
    pub pull_request: Option<FfiPullRequest>,
}

impl From<BranchesReviewListItem> for FfiBranchesReviewListItem {
    fn from(value: BranchesReviewListItem) -> Self {
        let ref_id = value.reference.id.clone();

        Self {
            reference: value.reference.into(),
            is_local: value.is_local,
            remote_branch_name: value.remote_branch_name,
            comparison: value.comparison.map(Into::into),
            condition: value.condition.map(|cond| (ref_id, cond).into()),
            pull_request: value.pull_request.map(Into::into),
        }
    }
}

/// 分支整理列表查询结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBranchesReviewList {
    /// 经筛选、搜索与排序后的全部可见条目。
    pub items: Vec<FfiBranchesReviewListItem>,

    /// 本地分支数量。
    pub local_count: u64,

    /// `origin` 远端分支数量。
    pub remote_count: u64,

    /// 按界面分组展示顺序排列的分支 ID 列表（本地在前、远端在后）。
    pub display_ordered_ids: Vec<String>,
}

impl From<BranchesReviewList> for FfiBranchesReviewList {
    fn from(value: BranchesReviewList) -> Self {
        let display_ordered_ids = value.display_ordered_ids();

        Self {
            items: value.items.into_iter().map(Into::into).collect(),
            local_count: value.local_count as u64,
            remote_count: value.remote_count as u64,
            display_ordered_ids,
        }
    }
}

/// 分支整理无头状态机只读标量快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBranchesReviewStateSnapshot {
    /// 单调递增状态修订号。
    pub revision: u64,

    /// 用户显式选择的基准分支完整引用名。
    pub selected_base: Option<String>,

    /// 按回退规则解析出的当前基准分支。
    pub resolved_base: Option<FfiRepositoryReference>,

    /// 当前选中的分支 ID 列表（字典序稳定）。
    pub selected_ids: Vec<String>,

    /// 是否正在执行批量比较。
    pub is_comparing: bool,

    /// 最近一次批量比较失败说明。
    pub failure: Option<String>,

    /// 工具栏当前是否处于分支名搜索范围。
    pub searches_branch_names: bool,

    /// 当前保留的分支名搜索文本。
    pub branch_search_text: String,

    /// 当前工具栏生效的搜索范围。
    pub active_search_scope: FfiBranchesReviewSearchScope,

    /// 当前工具栏搜索框应展示的文本。
    pub active_search_text: String,

    /// 工具栏搜索框当前是否可用。
    pub is_search_enabled: bool,

    /// 最近一次归档的分支 ID 列表。
    pub archived_branches: Option<Vec<String>>,

    /// 已缓存的批量比较结果条数。
    pub comparison_count: u64,
}

impl From<BranchesReviewStateSnapshot> for FfiBranchesReviewStateSnapshot {
    fn from(value: BranchesReviewStateSnapshot) -> Self {
        Self {
            revision: value.revision,
            selected_base: value.selected_base,
            resolved_base: value.resolved_base.map(Into::into),
            selected_ids: value.selected_ids,
            is_comparing: value.is_comparing,
            failure: value.failure,
            searches_branch_names: value.searches_branch_names,
            branch_search_text: value.branch_search_text,
            active_search_scope: value.active_search_scope.into(),
            active_search_text: value.active_search_text,
            is_search_enabled: value.is_search_enabled,
            archived_branches: value.archived_branches,
            comparison_count: value.comparison_count as u64,
        }
    }
}

/// 从引用快照输入中提取全部本地分支。
#[uniffi::export]
pub fn ffi_branches_review_local_branches(
    snapshot: Option<FfiBranchesReviewSnapshotInput>,
) -> Vec<FfiRepositoryReference> {
    let core_snapshot: Option<ReferenceSnapshot> = snapshot.map(Into::into);

    local_branches(core_snapshot.as_ref())
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 从引用快照输入中提取全部 `origin` 远端分支（排除符号引用与其它远端）。
#[uniffi::export]
pub fn ffi_branches_review_origin_remote_branches(
    snapshot: Option<FfiBranchesReviewSnapshotInput>,
) -> Vec<FfiRepositoryReference> {
    let core_snapshot: Option<ReferenceSnapshot> = snapshot.map(Into::into);

    origin_remote_branches(core_snapshot.as_ref())
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 解析单个分支在远端上的短名称（供 PR / MR 匹配）。
#[uniffi::export]
pub fn ffi_branches_review_remote_branch_name(
    reference: FfiRepositoryReference,
    snapshot: Option<FfiBranchesReviewSnapshotInput>,
) -> String {
    let core_ref: RepositoryReference = reference.into();
    let core_snapshot: Option<ReferenceSnapshot> = snapshot.map(Into::into);
    remote_branch_name(&core_ref, core_snapshot.as_ref())
}

/// 基于外部传入的最新快照筛选建议归档的本地分支列表（不改动状态机内部快照）。
#[uniffi::export]
pub fn ffi_branches_review_archive_candidates(
    snapshot: Option<FfiBranchesReviewSnapshotInput>,
    automatic: bool,
    conditions: Vec<FfiBranchCondition>,
    stale_months: i64,
    pull_requests: Option<HashMap<String, FfiPullRequest>>,
    now_unix_secs: f64,
) -> Vec<FfiRepositoryReference> {
    let core_snapshot: Option<ReferenceSnapshot> = snapshot.map(Into::into);
    let condition_map = conditions_to_map(conditions);
    let pr_map = pull_requests.map(pull_requests_to_map);

    archive_candidates(
        core_snapshot.as_ref(),
        automatic,
        &condition_map,
        stale_months,
        pr_map.as_ref(),
        now_unix_secs,
    )
    .into_iter()
    .map(Into::into)
    .collect()
}

/// 分支整理无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiBranchesReviewStateEngine {
    /// 底层核心分支整理状态机。
    inner: Arc<BranchesReviewStateEngine>,
}

impl FfiBranchesReviewStateEngine {
    /// 从已有的 Rust 分支整理状态机构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<BranchesReviewStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiBranchesReviewStateEngine {
    /// 创建独立的分支整理无头状态机。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(BranchesReviewStateEngine::new(port)),
        })
    }

    /// 替换右侧详情比较使用的持久化端口。
    pub fn set_persistence(&self, persistence: Box<dyn FfiPersistencePort>) {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));
        self.inner.set_persistence(port);
    }

    /// 替换为 Rust 原生 `FfiFilePersistence`，消除跨 FFI 回调开销。
    pub fn set_file_persistence(&self, persistence: Arc<FfiFilePersistence>) {
        self.inner.set_persistence(persistence.inner());
    }

    /// 返回组合持有的单选详情双版本比较状态机句柄。
    pub fn comparison(&self) -> Arc<FfiRevisionComparisonEngine> {
        FfiRevisionComparisonEngine::from_core(Arc::clone(&self.inner.comparison))
    }

    /// 返回按规则解析出的当前基准分支。
    pub fn resolved_base(&self) -> Option<FfiRepositoryReference> {
        self.inner.resolved_base().map(Into::into)
    }

    /// 返回用户显式选择的基准分支完整引用名。
    pub fn selected_base(&self) -> Option<String> {
        self.inner.selected_base()
    }

    /// 返回当前选中的分支 ID 列表。
    pub fn selected_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.inner.selected_ids().into_iter().collect();
        ids.sort();
        ids
    }

    /// 返回已缓存的各分支比较结果映射。
    pub fn comparisons(&self) -> HashMap<String, FfiBranchComparison> {
        self.inner
            .comparisons()
            .into_iter()
            .map(|(k, v)| (k, v.into()))
            .collect()
    }

    /// 返回是否正在执行批量比较。
    pub fn is_comparing(&self) -> bool {
        self.inner.is_comparing()
    }

    /// 返回最近一次批量比较失败说明。
    pub fn failure(&self) -> Option<String> {
        self.inner.failure()
    }

    /// 返回最近一次归档的分支 ID 列表。
    pub fn archived_branches(&self) -> Option<Vec<String>> {
        self.inner.archived_branches()
    }

    /// 设置或清空最近一次归档的分支 ID 列表。
    pub fn set_archived_branches(&self, ids: Option<Vec<String>>) {
        self.inner.set_archived_branches(ids);
    }

    /// 读取状态机完整标量与摘要快照。
    pub fn snapshot(&self) -> FfiBranchesReviewStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 更新引用快照与当前分支名，返回批量比较规划。
    pub fn update_snapshot(
        &self,
        snapshot: Option<FfiBranchesReviewSnapshotInput>,
        head: Option<String>,
        has_runner: bool,
    ) -> FfiBranchesReviewComparePlan {
        self.inner
            .update_snapshot(snapshot.map(Into::into), head, has_runner)
            .into()
    }

    /// 切换基准分支并同步返回批量比较规划与单选详情刷新票据。
    pub fn select_base(&self, id: String, has_runner: bool) -> FfiBranchesReviewSelectBaseOutcome {
        self.inner.select_base(id, has_runner).into()
    }

    /// 在 Tokio 后台异步执行批量比较（不持锁），支持可取消去抖。
    pub async fn prepare_compare(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiBranchesReviewCompareTicket>,
        cancel_token: Arc<FfiCancelToken>,
        debounce_ms: u64,
    ) -> Result<Arc<FfiPreparedBranchesReviewCompare>, FfiReferenceError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_reference_task(runner.inner().clone(), move |core_runner| async move {
            let comparisons = engine
                .prepare_compare(&core_runner, &core_ticket, &cancel, debounce_ms)
                .await?;

            Ok(Arc::new(FfiPreparedBranchesReviewCompare { comparisons }))
        })
        .await
    }

    /// 在主线程同步提交后台准备完成的批量比较结果。
    pub fn commit_compare(
        &self,
        ticket: Arc<FfiBranchesReviewCompareTicket>,
        prepared: Arc<FfiPreparedBranchesReviewCompare>,
    ) -> bool {
        self.inner
            .commit_compare(&ticket.inner, prepared.comparisons.clone())
    }

    /// 在主线程同步提交自定义映射形式的批量比较结果。
    pub fn commit_compare_map(
        &self,
        ticket: Arc<FfiBranchesReviewCompareTicket>,
        comparisons: HashMap<String, FfiBranchComparison>,
    ) -> bool {
        let core_map: HashMap<String, BranchComparison> = comparisons
            .into_iter()
            .map(|(k, v)| (k, v.into()))
            .collect();

        self.inner.commit_compare(&ticket.inner, core_map)
    }

    /// 在主线程同步结算批量比较失败或取消。
    pub fn fail_compare(
        &self,
        ticket: Arc<FfiBranchesReviewCompareTicket>,
        failure: Option<String>,
        cancelled: bool,
    ) -> bool {
        self.inner.fail_compare(&ticket.inner, failure, cancelled)
    }

    /// 更新列表选区并在需要时返回单选详情分叉点票据。
    pub fn set_selected_ids(
        &self,
        ids: Vec<String>,
        has_runner: bool,
    ) -> Option<Arc<FfiBranchesReviewDetailTicket>> {
        self.inner
            .set_selected_ids(ids.into_iter().collect(), has_runner)
            .map(|inner| Arc::new(FfiBranchesReviewDetailTicket { inner }))
    }

    /// 当当前选区为空或不在可见列表时自动选中首项。
    pub fn select_first_if_needed(
        &self,
        visible_ids: Vec<String>,
        has_runner: bool,
    ) -> Option<Arc<FfiBranchesReviewDetailTicket>> {
        self.inner
            .select_first_if_needed(&visible_ids, has_runner)
            .map(|inner| Arc::new(FfiBranchesReviewDetailTicket { inner }))
    }

    /// 在 Tokio 后台读取单选分支与基准的分叉点（无共同历史时回退至基准顶端）。
    pub async fn prepare_detail(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiBranchesReviewDetailTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<String, FfiReferenceError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_reference_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_detail(&core_runner, &core_ticket, &cancel)
                .await
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交分叉点结果并打开详情比较。
    pub fn commit_detail(
        &self,
        ticket: Arc<FfiBranchesReviewDetailTicket>,
        fork_point: Option<String>,
    ) -> Option<FfiBranchesReviewOpenComparison> {
        self.inner
            .commit_detail(&ticket.inner, fork_point)
            .map(Into::into)
    }

    /// 在主线程同步清理失败或取消的分叉点请求。
    pub fn fail_detail(&self, ticket: Arc<FfiBranchesReviewDetailTicket>) -> bool {
        self.inner.fail_detail(&ticket.inner)
    }

    /// 按筛选、分支名搜索与排序规则构造列表及本地 / 远端分组计数。
    #[allow(clippy::too_many_arguments)]
    pub fn list_items(
        &self,
        conditions: Vec<FfiBranchCondition>,
        filter: FfiBranchesReviewFilter,
        sort: FfiBranchesReviewSort,
        ascending: bool,
        stale_months: i64,
        pull_requests: Option<HashMap<String, FfiPullRequest>>,
        now_unix_secs: f64,
    ) -> FfiBranchesReviewList {
        let condition_map = conditions_to_map(conditions);
        let pr_map = pull_requests.map(pull_requests_to_map);

        self.inner
            .list_items(
                &condition_map,
                filter.into(),
                sort.into(),
                ascending,
                stale_months,
                pr_map.as_ref(),
                now_unix_secs,
            )
            .into()
    }

    /// 紧凑小端二进制版列表筛选、分支名搜索与排序：返回 `snapshot.references` 下标与按需远端短名。
    pub fn list_item_indices_packed(&self, input: Vec<u8>) -> Vec<u8> {
        self.inner.list_item_indices_packed(&input)
    }

    /// 筛选建议归档的本地分支列表。
    pub fn archive_candidates(
        &self,
        automatic: bool,
        conditions: Vec<FfiBranchCondition>,
        stale_months: i64,
        pull_requests: Option<HashMap<String, FfiPullRequest>>,
        now_unix_secs: f64,
    ) -> Vec<FfiRepositoryReference> {
        let condition_map = conditions_to_map(conditions);
        let pr_map = pull_requests.map(pull_requests_to_map);

        self.inner
            .archive_candidates(
                automatic,
                &condition_map,
                stale_months,
                pr_map.as_ref(),
                now_unix_secs,
            )
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 清空全部搜索状态并复位至分支名搜索范围。
    pub fn clear_search(&self) {
        self.inner.clear_search();
    }

    /// 切换工具栏搜索范围。
    pub fn select_search_scope(
        &self,
        scope: FfiBranchesReviewSearchScope,
    ) -> FfiBranchesReviewSearchOutcome {
        self.inner.select_search_scope(scope.into()).into()
    }

    /// 更新当前生效搜索范围的输入文本。
    pub fn update_search_text(&self, text: String) -> FfiBranchesReviewSearchOutcome {
        self.inner.update_search_text(&text).into()
    }

    /// 按目标标签页在空搜索状态下同步默认搜索范围。
    pub fn sync_default_scope_for_tab(&self, shows_changeset: bool) {
        self.inner.sync_default_scope_for_tab(shows_changeset);
    }

    /// 返回工具栏搜索框当前是否可用。
    pub fn is_search_enabled(&self) -> bool {
        self.inner.is_search_enabled()
    }

    /// 返回当前工具栏搜索框应展示的文本。
    pub fn active_search_text(&self) -> String {
        self.inner.active_search_text()
    }

    /// 返回当前工具栏生效的搜索范围。
    pub fn active_search_scope(&self) -> FfiBranchesReviewSearchScope {
        self.inner.active_search_scope().into()
    }

    /// 返回工具栏是否处于分支名搜索范围。
    pub fn searches_branch_names(&self) -> bool {
        self.inner.searches_branch_names()
    }

    /// 返回当前保留的分支名搜索文本。
    pub fn branch_search_text(&self) -> String {
        self.inner.branch_search_text()
    }

    /// 取消当前在途批量比较。
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    /// 关闭仓库时取消全部任务并清空全部状态。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 将 FFI 分支整理状态列表转为按完整引用名索引的映射。
fn conditions_to_map(conditions: Vec<FfiBranchCondition>) -> HashMap<String, BranchCondition> {
    conditions
        .into_iter()
        .map(|item| {
            let key = item.reference.clone();
            (key, item.into())
        })
        .collect()
}

/// 将 FFI 托管请求映射转为核心 `PullRequest` 映射。
fn pull_requests_to_map(
    pull_requests: HashMap<String, FfiPullRequest>,
) -> HashMap<String, PullRequest> {
    pull_requests
        .into_iter()
        .map(|(k, v)| (k, v.into()))
        .collect()
}
