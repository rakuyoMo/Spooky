//! 分支整理无头状态机：基准选择、两阶段批量比较、分叉点详情、筛选排序、归档建议与工具栏搜索联动。

#![allow(clippy::result_large_err)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::git::{GitError, GitRunner};
use crate::hosting::PullRequest;
use crate::references::ReferenceError;
use crate::references::comparison::{self, BranchComparison};
use crate::references::snapshot::{BranchCondition, ReferenceSnapshot, RepositoryReference};
use crate::runtime::CancelToken;

use super::history_suggestions::{
    HistoryFileSearchKind, HistorySearchConditionKind, await_with_outer_cancel,
};
use super::ports::PersistencePort;
use super::revision_comparison::{ComparisonSide, RevisionComparisonEngine};

pub mod filtering;

pub use filtering::{
    DEFAULT_BASE_NAMES, archive_candidates, is_case_insensitive_subsequence, local_branches,
    origin_remote_branches, remote_branch_name, resolve_base,
};

/// 分支整理提交搜索条件种类别名（与历史搜索条件对齐）。
pub type HistorySearchKind = HistorySearchConditionKind;

/// 分支整理变更集搜索种类别名（与变更集文件搜索对齐）。
pub type ChangesetSearchKind = HistoryFileSearchKind;

/// 分支整理状态变更通知回调（参数为单调递增修订号与当前候选列表条数）。
pub type BranchesReviewEventSink = Arc<dyn Fn(u64, usize) + Send + Sync>;

/// 分支整理列表表头筛选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BranchesReviewFilter {
    /// 不筛选，显示全部候选分支。
    All,

    /// 非陈旧（活跃）分支。
    Active,

    /// 超过陈旧阈值的分支。
    Stale,

    /// 可干净并入或快进至基准的分支。
    Mergeable,

    /// 并入基准存在冲突的分支。
    MergeConflicts,

    /// 在托管服务存在打开状态 PR / MR 的分支。
    WithPullRequest,

    /// 在托管服务不存在打开状态 PR / MR 的分支。
    WithoutPullRequest,

    /// 上游已消失的本地分支。
    TrackingError,
}

impl BranchesReviewFilter {
    /// 是否为按托管服务 PR / MR 状态筛选的选项。
    pub fn is_pull_request_filter(self) -> bool {
        matches!(self, Self::WithPullRequest | Self::WithoutPullRequest)
    }
}

/// 分支整理列表表头排序属性。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BranchesReviewSort {
    /// 按分支显示名称自然排序。
    Name,

    /// 按分支顶端提交时间戳排序。
    Date,
}

/// 分支整理单选详情中的内容标签页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BranchesReviewDetailTab {
    /// 独有提交列表页。
    Commits,

    /// 文件变更集页。
    Changeset,
}

/// 分支整理工具栏搜索范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BranchesReviewSearchScope {
    /// 按分支名子序列过滤左侧列表。
    BranchName,

    /// 按提交条件过滤右侧详情提交列表。
    Commit(HistorySearchKind),

    /// 按文件名或父目录过滤右侧详情变更集。
    Changeset(ChangesetSearchKind),
}

/// 分支整理搜索范围切换或输入更新的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchesReviewSearchOutcome {
    /// 操作是否被状态机接受（例如非单选时切到提交 / 变更集范围将被拒绝）。
    pub accepted: bool,

    /// 操作结束后的当前生效搜索范围。
    pub scope: BranchesReviewSearchScope,

    /// 操作结束后工具栏搜索框应展示的文本。
    pub active_text: String,

    /// 若本次输入触发了详情标签页自动切换，则携带目标标签页；否则为 `None`。
    pub switched_tab: Option<BranchesReviewDetailTab>,
}

/// 一次批量比较请求的不可变票据。
#[derive(Debug, Clone)]
pub struct BranchesReviewCompareTicket {
    /// 批量比较单调代次。
    pub generation: u64,

    /// 基准分支完整引用名。
    pub base_id: String,

    /// 基准分支提交对象完整哈希。
    pub base_oid: String,

    /// 待比较候选分支映射（完整引用名 → 提交对象完整哈希）。
    pub tips: HashMap<String, String>,

    /// 本次批量比较专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 快照或基准更新后的批量比较规划结果。
#[derive(Debug, Clone)]
pub enum BranchesReviewComparePlan {
    /// 基准与待比较分支顶端均未改变且当前无失败状态，无需重算。
    Unchanged,

    /// 缺少执行器或有效提交基准，已取消在途比较并清空比较缓存。
    Cleared,

    /// 需要按票据在后台执行新一轮批量比较。
    Run(BranchesReviewCompareTicket),
}

/// 一次单选详情分叉点读取的不可变票据。
#[derive(Debug, Clone)]
pub struct BranchesReviewDetailTicket {
    /// 详情读取单调代次。
    pub generation: u64,

    /// 选中分支完整引用名。
    pub branch_id: String,

    /// 选中分支显示名。
    pub branch_name: String,

    /// 选中分支顶端提交完整哈希。
    pub branch_oid: String,

    /// 基准分支完整引用名。
    pub base_id: String,

    /// 基准分支显示名。
    pub base_name: String,

    /// 基准分支顶端提交完整哈希。
    pub base_oid: String,

    /// 本次分叉点读取专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 分叉点结算后用于打开右侧详情比较的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchesReviewOpenComparison {
    /// 比较基准提交完整哈希（优先使用分叉点，无共同历史时回退至基准顶端）。
    pub base_oid: String,

    /// 基准侧标题（基准分支显示名）。
    pub base_title: String,

    /// 目标分支顶端提交完整哈希。
    pub target_oid: String,

    /// 目标侧标题（选中分支显示名）。
    pub target_title: String,
}

/// 切换基准分支后的同步规划结果。
#[derive(Debug, Clone)]
pub struct BranchesReviewSelectBaseOutcome {
    /// 针对新基准生成的批量比较规划。
    pub compare_plan: BranchesReviewComparePlan,

    /// 若当前单选分支仍有效且非新基准，则返回重算分叉点的详情票据。
    pub detail_ticket: Option<BranchesReviewDetailTicket>,
}

/// 分支整理列表的单行条目。
#[derive(Debug, Clone, PartialEq)]
pub struct BranchesReviewListItem {
    /// 分支引用本体。
    pub reference: RepositoryReference,

    /// 是否为本地分支（`false` 表示 `origin` 远端分支）。
    pub is_local: bool,

    /// 解析后的远端短分支名（供匹配 PR / MR）。
    pub remote_branch_name: String,

    /// 与当前基准的比较结果；尚在计算时为 `None`。
    pub comparison: Option<BranchComparison>,

    /// 本地分支的整理状态；远端分支或无记录时为 `None`。
    pub condition: Option<BranchCondition>,

    /// 匹配到的托管服务最近一条请求；未知或无请求时为 `None`。
    pub pull_request: Option<PullRequest>,
}

/// 分支整理列表查询结果：包含全局排序后的条目以及本地 / 远端分组计数。
#[derive(Debug, Clone, PartialEq)]
pub struct BranchesReviewList {
    /// 经筛选、分支名子序列过滤与排序后的全部可见条目。
    pub items: Vec<BranchesReviewListItem>,

    /// 可见条目中的本地分支数量。
    pub local_count: usize,

    /// 可见条目中的 `origin` 远端分支数量。
    pub remote_count: usize,
}

impl BranchesReviewList {
    /// 返回按界面分组展示顺序排列的分支 ID 列表（本地分组在前、`origin` 远端分组在后，组内保持排序）。
    pub fn display_ordered_ids(&self) -> Vec<String> {
        let mut ids = Vec::with_capacity(self.items.len());

        for item in &self.items {
            if item.is_local {
                ids.push(item.reference.id.clone());
            }
        }

        for item in &self.items {
            if !item.is_local {
                ids.push(item.reference.id.clone());
            }
        }

        ids
    }
}

/// 分支整理状态机的只读标量与摘要快照。
#[derive(Debug, Clone, PartialEq)]
pub struct BranchesReviewStateSnapshot {
    /// 状态单调修订号。
    pub revision: u64,

    /// 用户显式选择的基准分支完整引用名。
    pub selected_base: Option<String>,

    /// 按默认回退规则解析出的当前基准分支。
    pub resolved_base: Option<RepositoryReference>,

    /// 当前选中的分支 ID 列表（按字典序稳定排列）。
    pub selected_ids: Vec<String>,

    /// 是否正在进行批量比较。
    pub is_comparing: bool,

    /// 最近一次批量比较失败说明；成功或清空后为 `None`。
    pub failure: Option<String>,

    /// 工具栏当前是否处于分支名搜索范围。
    pub searches_branch_names: bool,

    /// 保留的分支名搜索文本。
    pub branch_search_text: String,

    /// 当前工具栏生效的搜索范围。
    pub active_search_scope: BranchesReviewSearchScope,

    /// 当前工具栏搜索框应展示的文本。
    pub active_search_text: String,

    /// 工具栏搜索框当前是否可用。
    pub is_search_enabled: bool,

    /// 最近一次归档的分支 ID 列表（供撤销横幅使用）。
    pub archived_branches: Option<Vec<String>>,

    /// 已缓存的批量比较结果条数。
    pub comparison_count: usize,
}

/// 最近一次已完成批量比较的输入指纹，用于跳过重复比较。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ComparedFingerprint {
    /// 基准分支提交完整哈希。
    base_oid: String,

    /// 各候选分支的提交完整哈希映射。
    tips: HashMap<String, String>,
}

/// `BranchesReviewStateEngine` 受互斥锁保护的内部状态。
struct BranchesReviewInner {
    /// 最近一次传入的仓库引用快照。
    snapshot: Option<ReferenceSnapshot>,

    /// 当前检出的分支短名（用于本地基准回退）。
    head: Option<String>,

    /// 用户显式选择的基准分支完整引用名。
    selected_base: Option<String>,

    /// 当前列表选中的分支完整引用名集合。
    selected_ids: HashSet<String>,

    /// 以分支完整引用名为键的批量比较结果。
    comparisons: HashMap<String, BranchComparison>,

    /// 最近一次已完成批量比较的输入指纹。
    compared: Option<ComparedFingerprint>,

    /// 是否正在执行批量比较。
    is_comparing: bool,

    /// 最近一次批量比较失败说明。
    failure: Option<String>,

    /// 工具栏搜索范围是否为分支名。
    searches_branch_names: bool,

    /// 按分支名过滤列表的搜索文本（切走范围或切换选区时保持不变）。
    branch_search_text: String,

    /// 最近一次归档的分支完整引用名列表（供撤销横幅使用）。
    archived_branches: Option<Vec<String>>,

    /// 批量比较单调代次。
    compare_generation: u64,

    /// 当前在途批量比较取消令牌。
    compare_cancel: Option<Arc<CancelToken>>,

    /// 单选详情分叉点单调代次。
    detail_generation: u64,

    /// 当前在途单选分叉点取消令牌。
    detail_cancel: Option<Arc<CancelToken>>,

    /// 对外发布的单调递增状态修订号。
    revision: u64,
}

impl Default for BranchesReviewInner {
    fn default() -> Self {
        Self {
            snapshot: None,
            head: None,
            selected_base: None,
            selected_ids: HashSet::new(),
            comparisons: HashMap::new(),
            compared: None,
            is_comparing: false,
            failure: None,
            searches_branch_names: true,
            branch_search_text: String::new(),
            archived_branches: None,
            compare_generation: 0,
            compare_cancel: None,
            detail_generation: 0,
            detail_cancel: None,
            revision: 0,
        }
    }
}

/// 分支整理无头状态机：管理基准选择、批量比较、单选分叉点详情、筛选排序、归档建议与搜索联动。
pub struct BranchesReviewStateEngine {
    /// 单选详情使用的双版本比较引擎（初始化时默认显示变更集）。
    pub comparison: Arc<RevisionComparisonEngine>,

    /// 受互斥锁保护的内部状态。
    inner: Mutex<BranchesReviewInner>,

    /// 可选轻量标量状态变更回调（绝不在持锁期间调用）。
    event_sink: Option<BranchesReviewEventSink>,
}

impl BranchesReviewStateEngine {
    /// 创建独立的分支整理无头状态机。
    pub fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        let comparison = Arc::new(RevisionComparisonEngine::new(persistence));
        comparison.set_shows_changeset(true);

        Self {
            comparison,
            inner: Mutex::new(BranchesReviewInner::default()),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件通知回调的分支整理无头状态机。
    pub fn with_event_sink(
        persistence: Arc<dyn PersistencePort>,
        event_sink: BranchesReviewEventSink,
    ) -> Self {
        let comparison = Arc::new(RevisionComparisonEngine::new(persistence));
        comparison.set_shows_changeset(true);

        Self {
            comparison,
            inner: Mutex::new(BranchesReviewInner::default()),
            event_sink: Some(event_sink),
        }
    }

    /// 替换右侧详情比较使用的持久化端口。
    pub fn set_persistence(&self, persistence: Arc<dyn PersistencePort>) {
        self.comparison.set_persistence(persistence);
    }

    /// 返回按规则解析出的当前基准分支。
    pub fn resolved_base(&self) -> Option<RepositoryReference> {
        let guard = self
            .inner
            .lock()
            .expect("branches review engine lock poisoned");

        resolve_base(
            guard.snapshot.as_ref(),
            guard.selected_base.as_deref(),
            guard.head.as_deref(),
        )
    }

    /// 返回用户显式选择的基准分支完整引用名。
    pub fn selected_base(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("branches review engine lock poisoned")
            .selected_base
            .clone()
    }

    /// 返回当前列表选中的分支完整引用名集合拷贝。
    pub fn selected_ids(&self) -> HashSet<String> {
        self.inner
            .lock()
            .expect("branches review engine lock poisoned")
            .selected_ids
            .clone()
    }

    /// 返回已缓存的各分支比较结果拷贝。
    pub fn comparisons(&self) -> HashMap<String, BranchComparison> {
        self.inner
            .lock()
            .expect("branches review engine lock poisoned")
            .comparisons
            .clone()
    }

    /// 返回是否正在执行批量比较。
    pub fn is_comparing(&self) -> bool {
        self.inner
            .lock()
            .expect("branches review engine lock poisoned")
            .is_comparing
    }

    /// 返回最近一次批量比较失败说明（若有）。
    pub fn failure(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("branches review engine lock poisoned")
            .failure
            .clone()
    }

    /// 返回最近一次归档的分支 ID 列表（供撤销横幅使用）。
    pub fn archived_branches(&self) -> Option<Vec<String>> {
        self.inner
            .lock()
            .expect("branches review engine lock poisoned")
            .archived_branches
            .clone()
    }

    /// 设置或清空最近一次归档的分支 ID 列表。
    pub fn set_archived_branches(&self, ids: Option<Vec<String>>) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            if guard.archived_branches == ids {
                return;
            }

            guard.archived_branches = ids;
            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 返回工具栏是否处于分支名搜索范围。
    pub fn searches_branch_names(&self) -> bool {
        self.inner
            .lock()
            .expect("branches review engine lock poisoned")
            .searches_branch_names
    }

    /// 返回当前保留的分支名搜索文本。
    pub fn branch_search_text(&self) -> String {
        self.inner
            .lock()
            .expect("branches review engine lock poisoned")
            .branch_search_text
            .clone()
    }

    /// 返回工具栏搜索框当前是否可用：分支名范围始终可用，否则要求单选且详情比较已激活。
    pub fn is_search_enabled(&self) -> bool {
        let (searches_branch_names, is_single) = {
            let guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            (guard.searches_branch_names, guard.selected_ids.len() == 1)
        };

        searches_branch_names || (is_single && self.comparison.is_active())
    }

    /// 返回当前工具栏搜索框应展示的文本。
    pub fn active_search_text(&self) -> String {
        let (searches_branch_names, branch_text) = {
            let guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            (
                guard.searches_branch_names,
                guard.branch_search_text.clone(),
            )
        };

        if searches_branch_names {
            return branch_text;
        }

        if self.comparison.file_search_kind().is_some() {
            self.comparison.file_search_text()
        } else {
            self.comparison.search_text()
        }
    }

    /// 返回当前工具栏生效的搜索范围。
    pub fn active_search_scope(&self) -> BranchesReviewSearchScope {
        let searches_branch_names = self.searches_branch_names();

        if searches_branch_names {
            return BranchesReviewSearchScope::BranchName;
        }

        match self.comparison.file_search_kind() {
            Some(kind) => BranchesReviewSearchScope::Changeset(kind),
            None => BranchesReviewSearchScope::Commit(self.comparison.search_scope()),
        }
    }

    /// 读取状态机完整标量与摘要快照（不在持锁期间访问子引擎）。
    pub fn snapshot(&self) -> BranchesReviewStateSnapshot {
        let (
            revision,
            selected_base,
            resolved_base,
            selected_ids,
            is_comparing,
            failure,
            searches_branch_names,
            branch_search_text,
            archived_branches,
            comparison_count,
        ) = {
            let guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            let resolved = resolve_base(
                guard.snapshot.as_ref(),
                guard.selected_base.as_deref(),
                guard.head.as_deref(),
            );

            let mut ids: Vec<String> = guard.selected_ids.iter().cloned().collect();
            ids.sort();

            (
                guard.revision,
                guard.selected_base.clone(),
                resolved,
                ids,
                guard.is_comparing,
                guard.failure.clone(),
                guard.searches_branch_names,
                guard.branch_search_text.clone(),
                guard.archived_branches.clone(),
                guard.comparisons.len(),
            )
        };

        let is_single = selected_ids.len() == 1;
        let is_search_enabled = searches_branch_names || (is_single && self.comparison.is_active());

        let (active_search_scope, active_search_text) = if searches_branch_names {
            (
                BranchesReviewSearchScope::BranchName,
                branch_search_text.clone(),
            )
        } else if let Some(kind) = self.comparison.file_search_kind() {
            (
                BranchesReviewSearchScope::Changeset(kind),
                self.comparison.file_search_text(),
            )
        } else {
            (
                BranchesReviewSearchScope::Commit(self.comparison.search_scope()),
                self.comparison.search_text(),
            )
        };

        BranchesReviewStateSnapshot {
            revision,
            selected_base,
            resolved_base,
            selected_ids,
            is_comparing,
            failure,
            searches_branch_names,
            branch_search_text,
            active_search_scope,
            active_search_text,
            is_search_enabled,
            archived_branches,
            comparison_count,
        }
    }

    /// 更新引用快照与当前分支名，并规划是否需要执行新一轮批量比较。
    pub fn update_snapshot(
        &self,
        snapshot: Option<ReferenceSnapshot>,
        head: Option<String>,
        has_runner: bool,
    ) -> BranchesReviewComparePlan {
        let (plan, old_cancel, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            guard.snapshot = snapshot;
            guard.head = head;

            let (plan, old_cancel) = plan_compare_locked(&mut guard, has_runner);
            let payload = bump_revision_locked(&mut guard);

            (plan, old_cancel, payload)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(payload);
        plan
    }

    /// 显式切换基准分支：立即清空旧比较、规划新比较，并同步判断是否需按新基准重算单选详情。
    pub fn select_base(&self, id: String, has_runner: bool) -> BranchesReviewSelectBaseOutcome {
        let (compare_plan, old_compare_cancel, old_detail_cancel, expected_detail_gen) = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            guard.selected_base = Some(id);
            guard.compared = None;
            guard.comparisons.clear();
            guard.failure = None;

            let (compare_plan, old_compare_cancel) = plan_compare_locked(&mut guard, has_runner);

            guard.detail_generation = guard.detail_generation.saturating_add(1);
            let old_detail_cancel = guard.detail_cancel.take();
            let expected_detail_gen = guard.detail_generation;

            (
                compare_plan,
                old_compare_cancel,
                old_detail_cancel,
                expected_detail_gen,
            )
        };

        if let Some(cancel) = old_compare_cancel {
            cancel.cancel();
        }

        if let Some(cancel) = old_detail_cancel {
            cancel.cancel();
        }

        self.comparison.close();

        let (detail_ticket, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            let detail_ticket = if guard.detail_generation == expected_detail_gen {
                make_detail_ticket_locked(&mut guard, has_runner)
            } else {
                None
            };

            let payload = bump_revision_locked(&mut guard);
            (detail_ticket, payload)
        };

        self.emit(payload);

        BranchesReviewSelectBaseOutcome {
            compare_plan,
            detail_ticket,
        }
    }

    /// 在 Tokio 后台异步执行批量比较（不持锁）：支持可取消的去抖等待并调用 `references::comparison::compare`。
    pub async fn prepare_compare(
        &self,
        runner: &GitRunner,
        ticket: &BranchesReviewCompareTicket,
        outer_cancel: &CancelToken,
        debounce_ms: u64,
    ) -> Result<HashMap<String, BranchComparison>, ReferenceError> {
        if ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
            ticket.cancel.cancel();
            return Err(ReferenceError::Git(GitError::cancelled(&[])));
        }

        // 远端仓库连续切换基准时去抖；任一取消令牌触发即刻中断，不等待定时器到期。
        if debounce_ms > 0 {
            let interrupted = tokio::select! {
                biased;

                () = ticket.cancel.cancelled() => true,

                () = outer_cancel.cancelled() => {
                    ticket.cancel.cancel();
                    true
                }

                () = tokio::time::sleep(Duration::from_millis(debounce_ms)) => false,
            };

            if interrupted {
                return Err(ReferenceError::Git(GitError::cancelled(&[])));
            }
        }

        if ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
            ticket.cancel.cancel();
            return Err(ReferenceError::Git(GitError::cancelled(&[])));
        }

        await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            comparison::compare(
                runner,
                &ticket.tips,
                &ticket.base_oid,
                (*ticket.cancel).clone(),
            ),
        )
        .await
    }

    /// 在主线程同步提交批量比较结果：校验代次与取消状态后写回缓存并在锁外发射事件。
    pub fn commit_compare(
        &self,
        ticket: &BranchesReviewCompareTicket,
        comparisons: HashMap<String, BranchComparison>,
    ) -> bool {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            if guard.compare_generation != ticket.generation || ticket.cancel.is_cancelled() {
                return false;
            }

            guard.comparisons = comparisons;
            guard.compared = Some(ComparedFingerprint {
                base_oid: ticket.base_oid.clone(),
                tips: ticket.tips.clone(),
            });
            guard.failure = None;
            guard.is_comparing = false;
            guard.compare_cancel = None;

            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
        true
    }

    /// 在主线程同步结算批量比较失败或取消：过期代次返回 `false`；取消不记录错误。
    pub fn fail_compare(
        &self,
        ticket: &BranchesReviewCompareTicket,
        failure: Option<String>,
        cancelled: bool,
    ) -> bool {
        let (applied_failure, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            if guard.compare_generation != ticket.generation {
                return false;
            }

            guard.is_comparing = false;
            guard.compare_cancel = None;

            let is_cancelled = cancelled || ticket.cancel.is_cancelled();

            if !is_cancelled {
                guard.failure = failure;
            }

            let payload = bump_revision_locked(&mut guard);
            (!is_cancelled, payload)
        };

        self.emit(payload);
        applied_failure
    }

    /// 更新列表选区：选区未变直接返回 `None`；否则取消旧分叉点、关闭详情比较并保留分支名搜索文本。
    /// 非单选时自动退回分支名搜索范围；单选且具备有效分支与基准时返回分叉点读取票据。
    pub fn set_selected_ids(
        &self,
        ids: HashSet<String>,
        has_runner: bool,
    ) -> Option<BranchesReviewDetailTicket> {
        let (old_detail_cancel, expected_detail_gen) = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            if guard.selected_ids == ids {
                return None;
            }

            guard.selected_ids = ids;

            if guard.selected_ids.len() != 1 {
                guard.searches_branch_names = true;
            }

            guard.detail_generation = guard.detail_generation.saturating_add(1);
            let old_detail_cancel = guard.detail_cancel.take();
            (old_detail_cancel, guard.detail_generation)
        };

        if let Some(cancel) = old_detail_cancel {
            cancel.cancel();
        }

        self.comparison.close();

        let (ticket, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            let ticket = if guard.detail_generation == expected_detail_gen {
                make_detail_ticket_locked(&mut guard, has_runner)
            } else {
                None
            };

            let payload = bump_revision_locked(&mut guard);
            (ticket, payload)
        };

        self.emit(payload);
        ticket
    }

    /// 列表行变化后自动选中首项：当当前选区为空或所有已选项均不在 `visible_ids` 中时选中首项。
    pub fn select_first_if_needed(
        &self,
        visible_ids: &[String],
        has_runner: bool,
    ) -> Option<BranchesReviewDetailTicket> {
        let first = visible_ids.first()?;

        let needs_select = {
            let guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            guard.selected_ids.is_empty()
                || visible_ids
                    .iter()
                    .all(|id| !guard.selected_ids.contains(id))
        };

        if !needs_select {
            return None;
        }

        let mut next = HashSet::with_capacity(1);
        next.insert(first.clone());
        self.set_selected_ids(next, has_runner)
    }

    /// 在 Tokio 后台读取单选分支与基准的分叉点；没有共同历史时回退至 `ticket.base_oid`。
    pub async fn prepare_detail(
        &self,
        runner: &GitRunner,
        ticket: &BranchesReviewDetailTicket,
        outer_cancel: &CancelToken,
    ) -> Result<String, ReferenceError> {
        if ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
            ticket.cancel.cancel();
            return Err(ReferenceError::Git(GitError::cancelled(&[])));
        }

        let fork = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            comparison::fork_point(
                runner,
                &ticket.branch_oid,
                &ticket.base_oid,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(fork.unwrap_or_else(|| ticket.base_oid.clone()))
    }

    /// 在主线程同步提交分叉点结果：校验代次、取消状态、当前单选与当前基准，打开详情比较并返回打开参数。
    pub fn commit_detail(
        &self,
        ticket: &BranchesReviewDetailTicket,
        fork_point: Option<String>,
    ) -> Option<BranchesReviewOpenComparison> {
        let (open_params, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            if guard.detail_generation != ticket.generation || ticket.cancel.is_cancelled() {
                return None;
            }

            guard.detail_cancel = None;

            let still_single_target =
                guard.selected_ids.len() == 1 && guard.selected_ids.contains(&ticket.branch_id);

            let still_same_base = resolve_base(
                guard.snapshot.as_ref(),
                guard.selected_base.as_deref(),
                guard.head.as_deref(),
            )
            .is_some_and(|base| base.id == ticket.base_id);

            if !still_single_target || !still_same_base {
                return None;
            }

            let base_oid = fork_point.unwrap_or_else(|| ticket.base_oid.clone());

            let open_params = BranchesReviewOpenComparison {
                base_oid,
                base_title: ticket.base_name.clone(),
                target_oid: ticket.branch_oid.clone(),
                target_title: ticket.branch_name.clone(),
            };

            let payload = bump_revision_locked(&mut guard);
            (open_params, payload)
        };

        self.comparison.open(
            ComparisonSide {
                id: open_params.base_oid.clone(),
                title: open_params.base_title.clone(),
            },
            ComparisonSide {
                id: open_params.target_oid.clone(),
                title: open_params.target_title.clone(),
            },
        );

        self.emit(payload);
        Some(open_params)
    }

    /// 在主线程同步清理失败或取消的分叉点请求令牌；仍归属当前代次时返回 `true`。
    pub fn fail_detail(&self, ticket: &BranchesReviewDetailTicket) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("branches review engine lock poisoned");

        if guard.detail_generation != ticket.generation {
            return false;
        }

        guard.detail_cancel = None;
        true
    }

    /// 按筛选、分支名子序列搜索与自然 / 时间排序构造列表及本地 / 远端分组计数。
    #[allow(clippy::too_many_arguments)]
    pub fn list_items(
        &self,
        conditions: &HashMap<String, BranchCondition>,
        filter: BranchesReviewFilter,
        sort: BranchesReviewSort,
        ascending: bool,
        stale_months: i64,
        pull_requests: Option<&HashMap<String, PullRequest>>,
        now_unix_secs: f64,
    ) -> BranchesReviewList {
        let guard = self
            .inner
            .lock()
            .expect("branches review engine lock poisoned");

        let base_id = resolve_base(
            guard.snapshot.as_ref(),
            guard.selected_base.as_deref(),
            guard.head.as_deref(),
        )
        .map(|base| base.id);

        filtering::build_list(
            guard.snapshot.as_ref(),
            base_id.as_deref(),
            &guard.comparisons,
            &guard.branch_search_text,
            conditions,
            filter,
            sort,
            ascending,
            stale_months,
            pull_requests,
            now_unix_secs,
        )
    }

    /// 紧凑小端二进制版列表筛选、分支名搜索与排序：仅返回 `snapshot.references` 下标与按需远端短名。
    pub fn list_item_indices_packed(&self, input: &[u8]) -> Vec<u8> {
        let guard = self
            .inner
            .lock()
            .expect("branches review engine lock poisoned");

        let base_id = resolve_base(
            guard.snapshot.as_ref(),
            guard.selected_base.as_deref(),
            guard.head.as_deref(),
        )
        .map(|base| base.id);

        filtering::build_list_indices_packed(
            guard.snapshot.as_ref(),
            base_id.as_deref(),
            &guard.comparisons,
            &guard.branch_search_text,
            input,
        )
    }

    /// 筛选建议归档的本地分支（远端分支永不入选）。
    pub fn archive_candidates(
        &self,
        automatic: bool,
        conditions: &HashMap<String, BranchCondition>,
        stale_months: i64,
        pull_requests: Option<&HashMap<String, PullRequest>>,
        now_unix_secs: f64,
    ) -> Vec<RepositoryReference> {
        let guard = self
            .inner
            .lock()
            .expect("branches review engine lock poisoned");

        filtering::archive_candidates(
            guard.snapshot.as_ref(),
            automatic,
            conditions,
            stale_months,
            pull_requests,
            now_unix_secs,
        )
    }

    /// 清空全部搜索状态：回到分支名范围、清空分支名搜索文本，并清空右侧详情比较的全部搜索条件。
    pub fn clear_search(&self) {
        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            guard.searches_branch_names = true;
            guard.branch_search_text.clear();
            bump_revision_locked(&mut guard)
        };

        self.comparison.clear_all_search();
        self.emit(payload);
    }

    /// 主动切换工具栏搜索范围：不自动切换详情标签页，并始终保留既有分支名搜索文本。
    /// 切换到提交或变更集范围仅在恰好单选一个分支时接受，非单选时直接拒绝并保持分支名范围。
    pub fn select_search_scope(
        &self,
        scope: BranchesReviewSearchScope,
    ) -> BranchesReviewSearchOutcome {
        match scope {
            BranchesReviewSearchScope::BranchName => {
                let (branch_text, payload) = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("branches review engine lock poisoned");

                    guard.searches_branch_names = true;
                    let text = guard.branch_search_text.clone();
                    let payload = bump_revision_locked(&mut guard);
                    (text, payload)
                };

                self.emit(payload);

                BranchesReviewSearchOutcome {
                    accepted: true,
                    scope: BranchesReviewSearchScope::BranchName,
                    active_text: branch_text,
                    switched_tab: None,
                }
            }

            BranchesReviewSearchScope::Commit(kind) => {
                let payload = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("branches review engine lock poisoned");

                    if guard.selected_ids.len() != 1 {
                        guard.searches_branch_names = true;

                        return BranchesReviewSearchOutcome {
                            accepted: false,
                            scope: BranchesReviewSearchScope::BranchName,
                            active_text: guard.branch_search_text.clone(),
                            switched_tab: None,
                        };
                    }

                    guard.searches_branch_names = false;
                    bump_revision_locked(&mut guard)
                };

                let active_text = self.comparison.select_commit_search_scope(kind);
                self.emit(payload);

                BranchesReviewSearchOutcome {
                    accepted: true,
                    scope: BranchesReviewSearchScope::Commit(kind),
                    active_text,
                    switched_tab: None,
                }
            }

            BranchesReviewSearchScope::Changeset(kind) => {
                let payload = {
                    let mut guard = self
                        .inner
                        .lock()
                        .expect("branches review engine lock poisoned");

                    if guard.selected_ids.len() != 1 {
                        guard.searches_branch_names = true;

                        return BranchesReviewSearchOutcome {
                            accepted: false,
                            scope: BranchesReviewSearchScope::BranchName,
                            active_text: guard.branch_search_text.clone(),
                            switched_tab: None,
                        };
                    }

                    guard.searches_branch_names = false;
                    bump_revision_locked(&mut guard)
                };

                let active_text = self.comparison.select_changeset_search_scope(kind);
                self.emit(payload);

                BranchesReviewSearchOutcome {
                    accepted: true,
                    scope: BranchesReviewSearchScope::Changeset(kind),
                    active_text,
                    switched_tab: None,
                }
            }
        }
    }

    /// 更新当前生效搜索范围的输入文本：
    /// - 分支名范围仅更新 `branch_search_text`，不切页；
    /// - 变更集 / 提交范围在文本非空时自动切换到对应详情标签页。
    pub fn update_search_text(&self, text: &str) -> BranchesReviewSearchOutcome {
        let branch_mode = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            if guard.searches_branch_names {
                guard.branch_search_text = text.to_owned();
                let payload = bump_revision_locked(&mut guard);
                Some(payload)
            } else {
                None
            }
        };

        if let Some(payload) = branch_mode {
            self.emit(payload);

            return BranchesReviewSearchOutcome {
                accepted: true,
                scope: BranchesReviewSearchScope::BranchName,
                active_text: text.to_owned(),
                switched_tab: None,
            };
        }

        let (scope, switched_tab) = if let Some(file_kind) = self.comparison.file_search_kind() {
            self.comparison.set_file_search_text(text);

            let switched = if !text.is_empty() {
                self.comparison.set_shows_changeset(true);
                Some(BranchesReviewDetailTab::Changeset)
            } else {
                None
            };

            (BranchesReviewSearchScope::Changeset(file_kind), switched)
        } else {
            self.comparison.set_search_text(text);

            let switched = if !text.is_empty() {
                self.comparison.set_shows_changeset(false);
                Some(BranchesReviewDetailTab::Commits)
            } else {
                None
            };

            (
                BranchesReviewSearchScope::Commit(self.comparison.search_scope()),
                switched,
            )
        };

        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            bump_revision_locked(&mut guard)
        };

        self.emit(payload);

        BranchesReviewSearchOutcome {
            accepted: true,
            scope,
            active_text: text.to_owned(),
            switched_tab,
        }
    }

    /// 详情标签页切换时按空搜索规则同步默认范围：仅在非分支名范围且恰好单选一个分支时生效。
    pub fn sync_default_scope_for_tab(&self, shows_changeset: bool) {
        let should_sync = {
            let guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            !guard.searches_branch_names && guard.selected_ids.len() == 1
        };

        if !should_sync {
            return;
        }

        self.comparison.sync_default_scope_for_tab(shows_changeset);

        let payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            bump_revision_locked(&mut guard)
        };

        self.emit(payload);
    }

    /// 取消当前在途的批量比较（例如写操作执行前）。
    pub fn cancel(&self) {
        let (old_cancel, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            guard.compare_generation = guard.compare_generation.saturating_add(1);
            let old_cancel = guard.compare_cancel.take();
            guard.is_comparing = false;
            let payload = bump_revision_locked(&mut guard);

            (old_cancel, payload)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(payload);
    }

    /// 关闭仓库时取消全部在途任务、清空全部状态并复位搜索与右侧详情比较。
    pub fn close(&self) {
        let (old_compare_cancel, old_detail_cancel, payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("branches review engine lock poisoned");

            guard.compare_generation = guard.compare_generation.saturating_add(1);
            guard.detail_generation = guard.detail_generation.saturating_add(1);

            let old_compare_cancel = guard.compare_cancel.take();
            let old_detail_cancel = guard.detail_cancel.take();

            guard.snapshot = None;
            guard.head = None;
            guard.selected_base = None;
            guard.selected_ids.clear();
            guard.comparisons.clear();
            guard.compared = None;
            guard.is_comparing = false;
            guard.failure = None;
            guard.archived_branches = None;
            guard.searches_branch_names = true;
            guard.branch_search_text.clear();

            guard.revision = guard.revision.saturating_add(1);
            (old_compare_cancel, old_detail_cancel, (guard.revision, 0))
        };

        if let Some(cancel) = old_compare_cancel {
            cancel.cancel();
        }

        if let Some(cancel) = old_detail_cancel {
            cancel.cancel();
        }

        self.comparison.close();
        self.emit(payload);
    }

    /// 在锁外发布轻量标量状态变更事件。
    fn emit(&self, payload: (u64, usize)) {
        if let Some(sink) = &self.event_sink {
            sink(payload.0, payload.1);
        }
    }
}

/// 在持锁状态下递增修订号并计算当前候选列表条数。
fn bump_revision_locked(guard: &mut BranchesReviewInner) -> (u64, usize) {
    guard.revision = guard.revision.saturating_add(1);

    let item_count = filtering::candidate_item_count(
        guard.snapshot.as_ref(),
        guard.selected_base.as_deref(),
        guard.head.as_deref(),
    );

    (guard.revision, item_count)
}

/// 在持锁状态下根据当前快照与基准重新规划批量比较，并返回需在锁外取消的旧令牌。
fn plan_compare_locked(
    guard: &mut BranchesReviewInner,
    has_runner: bool,
) -> (BranchesReviewComparePlan, Option<Arc<CancelToken>>) {
    let resolved = resolve_base(
        guard.snapshot.as_ref(),
        guard.selected_base.as_deref(),
        guard.head.as_deref(),
    );

    let Some(base) = resolved.filter(|reference| has_runner && reference.object_type == "commit")
    else {
        guard.compare_generation = guard.compare_generation.saturating_add(1);
        let old_cancel = guard.compare_cancel.take();
        guard.is_comparing = false;
        guard.comparisons.clear();
        guard.compared = None;

        return (BranchesReviewComparePlan::Cleared, old_cancel);
    };

    let mut tips = HashMap::new();

    for reference in local_branches(guard.snapshot.as_ref())
        .into_iter()
        .chain(origin_remote_branches(guard.snapshot.as_ref()))
    {
        if reference.id != base.id && reference.object_type == "commit" {
            tips.entry(reference.id).or_insert(reference.object_id);
        }
    }

    if guard.failure.is_none()
        && let Some(compared) = &guard.compared
        && compared.base_oid == base.object_id
        && compared.tips == tips
    {
        return (BranchesReviewComparePlan::Unchanged, None);
    }

    guard.compare_generation = guard.compare_generation.saturating_add(1);
    let old_cancel = guard.compare_cancel.take();
    let cancel = Arc::new(CancelToken::new());
    guard.compare_cancel = Some(Arc::clone(&cancel));
    guard.is_comparing = true;

    let ticket = BranchesReviewCompareTicket {
        generation: guard.compare_generation,
        base_id: base.id,
        base_oid: base.object_id,
        tips,
        cancel,
    };

    (BranchesReviewComparePlan::Run(ticket), old_cancel)
}

/// 在持锁状态下为当前唯一选中分支构建分叉点读取票据；非单选、无执行器、缺基准或选中了基准时返回 `None`。
fn make_detail_ticket_locked(
    guard: &mut BranchesReviewInner,
    has_runner: bool,
) -> Option<BranchesReviewDetailTicket> {
    if !has_runner || guard.selected_ids.len() != 1 {
        return None;
    }

    let selected_id = guard.selected_ids.iter().next()?;

    let base = resolve_base(
        guard.snapshot.as_ref(),
        guard.selected_base.as_deref(),
        guard.head.as_deref(),
    )?;

    if selected_id == &base.id {
        return None;
    }

    let branch = guard
        .snapshot
        .as_ref()?
        .references
        .iter()
        .find(|reference| &reference.id == selected_id)?;

    let cancel = Arc::new(CancelToken::new());
    guard.detail_cancel = Some(Arc::clone(&cancel));

    Some(BranchesReviewDetailTicket {
        generation: guard.detail_generation,
        branch_id: branch.id.clone(),
        branch_name: branch.name().to_owned(),
        branch_oid: branch.object_id.clone(),
        base_id: base.id.clone(),
        base_name: base.name().to_owned(),
        base_oid: base.object_id,
        cancel,
    })
}
