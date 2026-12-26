//! 仓库历史列表、引用刷新合并、范围记忆与提交详情无头引擎的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

use spooky_core::engine::history_state::{
    HISTORY_COUNT_LIMIT, HISTORY_SLOW_LOOKUP_THRESHOLD, HistoryStateEngine,
};
use spooky_core::engine::ports::PersistencePort;
use spooky_core::history::CommitFileChange;
use spooky_core::references::comparison::ReferenceDivergence;
use spooky_core::references::metadata::BranchMetadata;
use spooky_core::references::snapshot::{ReferenceSnapshot, RepositoryReference};

use crate::git::FfiGitRunner;
use crate::history::{
    FfiCommitFileChange, FfiHistoryError, FfiHistoryPage, FfiHistoryQuery, run_history_task,
    to_usize,
};
use crate::references::{
    FfiBranchCondition, FfiBranchMetadata, FfiReferenceDivergence, FfiReferenceError,
    FfiReferenceSnapshot, FfiRepositoryReference, run_reference_task,
};
use crate::rewrite::FfiHistoryCommit;
use crate::runtime::FfiCancelToken;
use crate::working_copy::FfiBranchStatus;

use super::history_state_models::{
    FfiHistoryApplyReferencesOutcome, FfiHistoryBaseComparison, FfiHistoryChangesOutcome,
    FfiHistoryChangesTicket, FfiHistoryComparisonOutcome, FfiHistoryComparisonTicket,
    FfiHistoryContinueLookupAction, FfiHistoryCountOutcome, FfiHistoryCountTicket,
    FfiHistoryDiffFailOutcome, FfiHistoryDiffOutcome, FfiHistoryDiffTicket,
    FfiHistoryExpandAllOutcome, FfiHistoryFileDiffDescriptor, FfiHistoryLocateOutcome,
    FfiHistoryLookupCheckAction, FfiHistoryLookupCheckTicket, FfiHistoryLookupPositionOutcome,
    FfiHistoryPageLookupOutcome, FfiHistoryPageOutcome, FfiHistoryPageTicket,
    FfiHistoryReconcileSelectedPathOutcome, FfiHistoryReferenceReadResult,
    FfiHistoryReferenceRefreshTicket, FfiHistoryReloadPrepareOutcome,
    FfiHistoryRevealReferencesOutcome, FfiHistorySelectReferencesOutcome, FfiHistoryStateSnapshot,
    FfiPreparedHistoryChanges, FfiPreparedHistoryComparison, FfiPreparedHistoryCount,
    FfiPreparedHistoryDiff, FfiPreparedHistoryLookupPosition, FfiPreparedHistoryPage,
    FfiPreparedHistoryParentDivergences, FfiPreparedHistoryReferenceRefresh,
};
use super::history_states::FfiHistoryFileSearchKind;
use super::{FfiFilePersistence, FfiPersistenceAdapter, FfiPersistencePort};

/// 返回窗口副标题提交数统计上限（50,000）。
#[uniffi::export]
pub fn ffi_history_count_limit() -> u64 {
    HISTORY_COUNT_LIMIT as u64
}

/// 返回回到历史定位触发慢查找确认的阈值（10,000）。
#[uniffi::export]
pub fn ffi_history_slow_lookup_threshold() -> u64 {
    HISTORY_SLOW_LOOKUP_THRESHOLD as u64
}

/// 仓库历史列表与只读提交详情无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiHistoryStateEngine {
    /// 底层 Rust 历史状态机引擎。
    inner: Arc<HistoryStateEngine>,
}

impl FfiHistoryStateEngine {
    /// 从已有的 Rust 历史状态机引擎构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<HistoryStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiHistoryStateEngine {
    /// 创建独立的历史状态无头引擎（供 Reflog 详情与独立测试复用同一状态机）。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(HistoryStateEngine::new(port)),
        })
    }

    /// 替换读取视图设置与自动展开阈值使用的持久化端口。
    pub fn set_persistence(&self, persistence: Box<dyn FfiPersistencePort>) {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));
        self.inner.set_persistence(port);
    }

    /// 替换为 Rust 原生 `FfiFilePersistence`，消除跨 FFI 回调开销。
    pub fn set_file_persistence(&self, persistence: Arc<FfiFilePersistence>) {
        self.inner.set_persistence(persistence.inner());
    }

    /// 写入开始前挂起所有在途读取并作废合并队列。
    pub fn suspend(&self) {
        self.inner.suspend();
    }

    /// 关闭或切换仓库时清空全部历史快照、选区、记忆与在途读取。
    pub fn close(&self) {
        self.inner.close();
    }

    /// 按需切片读取已加载提交的原始字节与 80 字节小端序描述符表。
    pub fn commits_slice(&self, offset: u64, limit: u64) -> FfiHistoryPage {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner.commits_slice(offset, limit).into()
    }

    /// 按需切片读取紧凑小端序平面编码的提交图行字节缓冲；搜索态为空。
    pub fn graph_rows_slice_packed(&self, offset: u64, limit: u64) -> Vec<u8> {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner.graph_rows_slice_packed(offset, limit)
    }

    /// 按需切片读取每条提交的位标记字节（bit 0 = unpushed, bit 1 = unpulled, bit 2 = parent_commit）。
    pub fn commit_flags_slice(&self, offset: u64, limit: u64) -> Vec<u8> {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner.commit_flags_slice(offset, limit)
    }

    /// 返回全部已加载提交的位标记数组。
    pub fn commit_flags(&self) -> Vec<u8> {
        self.inner.commit_flags()
    }

    /// 返回当前已缓存的提交条数。
    pub fn loaded_commit_count(&self) -> u64 {
        self.inner.loaded_commit_count() as u64
    }

    /// 返回当前引用快照（若有）。
    pub fn reference_snapshot(&self) -> Option<FfiReferenceSnapshot> {
        self.inner.reference_snapshot().map(Into::into)
    }

    /// 返回当前分支状态（若有）。
    pub fn branch_status(&self) -> Option<FfiBranchStatus> {
        self.inner.branch_status().map(Into::into)
    }

    /// 返回各本地分支相对上游的双向提交数。
    pub fn divergence(&self) -> HashMap<String, FfiReferenceDivergence> {
        self.inner
            .divergence()
            .into_iter()
            .map(|(k, v)| (k, v.into()))
            .collect()
    }

    /// 返回各本地分支相对父分支的双向提交数。
    pub fn parent_divergence(&self) -> HashMap<String, FfiReferenceDivergence> {
        self.inner
            .parent_divergence()
            .into_iter()
            .map(|(k, v)| (k, v.into()))
            .collect()
    }

    /// 返回本地分支整理状态列表。
    pub fn conditions(&self) -> Vec<FfiBranchCondition> {
        self.inner
            .conditions()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回当前所选分支与基准分支的比较结果。
    pub fn base_comparison(&self) -> Option<FfiHistoryBaseComparison> {
        self.inner.base_comparison().map(Into::into)
    }

    /// 返回当前所选分支与父分支的比较结果。
    pub fn parent_comparison(&self) -> Option<FfiHistoryBaseComparison> {
        self.inner.parent_comparison().map(Into::into)
    }

    /// 返回历史状态只读标量与轻量集合快照。
    pub fn snapshot(&self) -> FfiHistoryStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 发起引用刷新；已有读取在途时合并到 `pending_refresh` 并返回 `None`。
    pub fn begin_reference_refresh(
        &self,
        branch_status: FfiBranchStatus,
        reload: bool,
        records: bool,
    ) -> Option<Arc<FfiHistoryReferenceRefreshTicket>> {
        self.inner
            .begin_reference_refresh(branch_status.into(), reload, records)
            .map(|inner| Arc::new(FfiHistoryReferenceRefreshTicket { inner }))
    }

    /// 在 Tokio 后台读取引用快照与上游双向计数，不持锁修改状态机。
    pub async fn prepare_reference_refresh(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryReferenceRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedHistoryReferenceRefresh>, FfiReferenceError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_reference_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_reference_refresh(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedHistoryReferenceRefresh { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交引用快照与上游双向计数读取结果。
    pub fn commit_reference_refresh(
        &self,
        ticket: Arc<FfiHistoryReferenceRefreshTicket>,
        prepared: Arc<FfiPreparedHistoryReferenceRefresh>,
        cancelled: bool,
    ) -> FfiHistoryReferenceReadResult {
        self.inner
            .commit_reference_refresh(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程清理失败的引用刷新令牌。
    pub fn fail_reference_refresh(&self, ticket: Arc<FfiHistoryReferenceRefreshTicket>) {
        self.inner.fail_reference_refresh(&ticket.inner);
    }

    /// 异步执行引用快照与上游双向计数读取，并在代次有效时写入状态机。
    pub async fn execute_reference_refresh(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryReferenceRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHistoryReferenceReadResult, FfiReferenceError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_reference_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_reference_refresh(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 将外部已读到的引用快照与上游计数应用到历史状态机。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_references(
        &self,
        generation: u64,
        references: Vec<FfiRepositoryReference>,
        remotes: Vec<String>,
        metadata: HashMap<String, FfiBranchMetadata>,
        remote_settings_digests: HashMap<String, String>,
        divergence: HashMap<String, FfiReferenceDivergence>,
        branch_status: FfiBranchStatus,
        records: bool,
    ) -> FfiHistoryApplyReferencesOutcome {
        let core_refs: Vec<RepositoryReference> = references.into_iter().map(Into::into).collect();
        let core_meta: HashMap<String, BranchMetadata> =
            metadata.into_iter().map(|(k, v)| (k, v.into())).collect();
        let core_div: HashMap<String, ReferenceDivergence> =
            divergence.into_iter().map(|(k, v)| (k, v.into())).collect();

        let snapshot = ReferenceSnapshot {
            references: core_refs,
            remotes,
            metadata: core_meta,
            remote_settings_digests,
        };

        self.inner
            .apply_references(
                generation,
                snapshot,
                core_div,
                branch_status.into(),
                records,
            )
            .into()
    }

    /// 在 Tokio 后台读取各本地分支相对父分支的双向计数，不持锁修改状态机。
    pub async fn prepare_parent_divergences(
        &self,
        runner: Arc<FfiGitRunner>,
        generation: u64,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Arc<FfiPreparedHistoryParentDivergences> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        let inner = spooky_core::runtime::spawn(async move {
            engine
                .prepare_parent_divergences(&core_runner, generation, &cancel)
                .await
        })
        .await
        .unwrap_or(
            spooky_core::engine::history_state::PreparedHistoryParentDivergences { parents: None },
        );

        Arc::new(FfiPreparedHistoryParentDivergences { inner })
    }

    /// 在主线程同步提交各本地分支相对父分支的双向计数。
    pub fn commit_parent_divergences(
        &self,
        generation: u64,
        prepared: Arc<FfiPreparedHistoryParentDivergences>,
        cancelled: bool,
    ) -> Option<HashMap<String, FfiReferenceDivergence>> {
        self.inner
            .commit_parent_divergences(generation, &prepared.inner, cancelled)
            .map(|map| map.into_iter().map(|(k, v)| (k, v.into())).collect())
    }

    /// 异步读取各本地分支相对父分支的双向计数。
    pub async fn load_parent_divergences(
        &self,
        runner: Arc<FfiGitRunner>,
        generation: u64,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Option<HashMap<String, FfiReferenceDivergence>> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        run_infallible(async move {
            engine
                .load_parent_divergences(&core_runner, generation, &cancel)
                .await
                .map(|map| map.into_iter().map(|(k, v)| (k, v.into())).collect())
        })
        .await
    }

    /// 结束本次引用读取并在同一代次下原子取出待补刷请求。
    pub fn finish_reference_refresh(
        &self,
        generation: u64,
    ) -> Option<Arc<FfiHistoryReferenceRefreshTicket>> {
        self.inner
            .finish_reference_refresh(generation)
            .map(|inner| Arc::new(FfiHistoryReferenceRefreshTicket { inner }))
    }

    /// 过滤仍在当前快照内的引用集合。
    pub fn existing_references(&self, references: Vec<String>) -> Vec<String> {
        let set: HashSet<String> = references.into_iter().collect();
        self.inner.existing_references(&set).into_iter().collect()
    }

    /// 切换选中的引用范围并维护范围记忆。
    pub fn select_references(&self, references: Vec<String>) -> FfiHistorySelectReferencesOutcome {
        let set: HashSet<String> = references.into_iter().collect();
        self.inner.select_references(set).into()
    }

    /// 从侧边栏之外的入口选中引用并递增揭示计数。
    pub fn reveal_references(&self, references: Vec<String>) -> FfiHistoryRevealReferencesOutcome {
        let set: HashSet<String> = references.into_iter().collect();
        let (reveal_requests, select_outcome) = self.inner.reveal_references(set);

        FfiHistoryRevealReferencesOutcome {
            reveal_requests,
            select_outcome: select_outcome.into(),
        }
    }

    /// 切回仓库时恢复分支与提交选区，清空 `pending_scroll` 并登记首个快照校验。
    pub fn restore(
        &self,
        references: Vec<String>,
        commits: Vec<String>,
    ) -> FfiHistorySelectReferencesOutcome {
        let ref_set: HashSet<String> = references.into_iter().collect();
        let commit_set: HashSet<String> = commits.into_iter().collect();
        self.inner.restore(ref_set, commit_set).into()
    }

    /// 记录指定引用范围的列表滚动位置。
    pub fn remember_scroll(&self, offset: f64, scope: Vec<String>) {
        let scope_set: HashSet<String> = scope.into_iter().collect();
        self.inner.remember_scroll(offset, &scope_set);
    }

    /// 滚回完成后清空待恢复滚动偏移。
    pub fn clear_pending_scroll(&self) {
        self.inner.clear_pending_scroll();
    }

    /// 返回全部历史起点哈希列表。
    pub fn all_history_roots(&self) -> Vec<String> {
        self.inner.all_history_roots()
    }

    /// 取消当前正在进行的分页或位置核对读取。
    pub fn cancel_page(&self) {
        self.inner.cancel_page();
    }

    /// 同步准备重载历史列表，返回首屏分页、计数及比较票据。
    pub fn prepare_reload_commits(
        &self,
        query: FfiHistoryQuery,
        refreshing: bool,
        records: bool,
    ) -> FfiHistoryReloadPrepareOutcome {
        self.inner
            .prepare_reload_commits(query.into(), refreshing, records)
            .into()
    }

    /// 同步申请下一页提交加载票据。
    pub fn prepare_next_page(
        &self,
        page_size: Option<u64>,
        replacing: bool,
        keeping: u64,
        records: bool,
    ) -> Option<Arc<FfiHistoryPageTicket>> {
        let size = page_size.and_then(|v| usize::try_from(v).ok());
        let keeping = usize::try_from(keeping).unwrap_or(usize::MAX);

        self.inner
            .prepare_next_page(size, replacing, keeping, records)
            .map(|inner| Arc::new(FfiHistoryPageTicket { inner }))
    }

    /// 在 Tokio 后台分页读取提交原始页，不持锁修改状态机。
    pub async fn prepare_load_page(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryPageTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedHistoryPage>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_load_page(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedHistoryPage { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交历史分页结果。
    pub fn commit_load_page(
        &self,
        ticket: Arc<FfiHistoryPageTicket>,
        prepared: Arc<FfiPreparedHistoryPage>,
        cancelled: bool,
    ) -> FfiHistoryPageOutcome {
        self.inner
            .commit_load_page(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理历史分页失败或取消。
    pub fn fail_load_page(&self, ticket: Arc<FfiHistoryPageTicket>, cancelled: bool) -> bool {
        self.inner.fail_load_page(&ticket.inner, cancelled)
    }

    /// 异步执行分页读取并写入紧凑缓冲、提交图与位标记。
    pub async fn execute_load_page(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryPageTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHistoryPageOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_load_page(&core_runner, core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 在 Tokio 后台统计当前查询下的提交总数，不持锁修改状态机。
    pub async fn prepare_load_count(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryCountTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Arc<FfiPreparedHistoryCount> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        let inner = spooky_core::runtime::spawn(async move {
            engine
                .prepare_load_count(&core_runner, &core_ticket, &cancel)
                .await
        })
        .await
        .unwrap_or(spooky_core::engine::history_state::PreparedHistoryCount { count: None });

        Arc::new(FfiPreparedHistoryCount { inner })
    }

    /// 在主线程同步提交总数统计结果。
    pub fn commit_load_count(
        &self,
        ticket: Arc<FfiHistoryCountTicket>,
        prepared: Arc<FfiPreparedHistoryCount>,
        cancelled: bool,
    ) -> FfiHistoryCountOutcome {
        self.inner
            .commit_load_count(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程清理提交总数统计取消令牌。
    pub fn fail_load_count(&self, ticket: Arc<FfiHistoryCountTicket>) {
        self.inner.fail_load_count(&ticket.inner);
    }

    /// 异步统计当前查询下的提交总数（上限 50,000）。
    pub async fn execute_load_count(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryCountTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> FfiHistoryCountOutcome {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_infallible(async move {
            engine
                .execute_load_count(&core_runner, core_ticket, &cancel)
                .await
                .into()
        })
        .await
    }

    /// 更新已选提交完整哈希集合。
    pub fn set_selected_ids(&self, ids: Vec<String>) -> bool {
        self.inner.set_selected_ids(ids.into_iter().collect())
    }

    /// 只显示一个给定的提交（用于 Reflog 详情复用）。
    pub fn show_commit(&self, commit: Option<FfiHistoryCommit>) -> bool {
        self.inner.show_commit(commit.map(Into::into))
    }

    /// 设置是否显示提交文件树分段。
    pub fn set_shows_tree(&self, shows: bool) {
        self.inner.set_shows_tree(shows);
    }

    /// 设置是否显示整页提交详情。
    pub fn set_shows_commit_page(&self, shows: bool) -> Option<String> {
        self.inner.set_shows_commit_page(shows)
    }

    /// 更新已展开文件路径集合。
    pub fn set_expanded_paths(&self, paths: Vec<String>) {
        self.inner.set_expanded_paths(paths.into_iter().collect());
    }

    /// 更新整页详情当前选中的文件路径。
    pub fn set_selected_path(&self, path: Option<String>) {
        self.inner.set_selected_path(path);
    }

    /// 直接写入当前变更集文件列表（供测试与外部同步使用）。
    pub fn set_changes(&self, changes: Vec<FfiCommitFileChange>) {
        let core_changes: Vec<CommitFileChange> = changes.into_iter().map(Into::into).collect();
        self.inner.set_changes(core_changes);
    }

    /// 更新变更集内存文件搜索范围与关键词。
    pub fn set_file_search(&self, kind: Option<FfiHistoryFileSearchKind>, text: String) {
        self.inner.set_file_search(kind.map(Into::into), text);
    }

    /// 清空变更集内存文件搜索范围与关键词。
    pub fn clear_file_search(&self) {
        self.inner.clear_file_search();
    }

    /// 返回按变更集内存过滤后的可见文件列表。
    pub fn filtered_changes(&self) -> Vec<FfiCommitFileChange> {
        self.inner
            .filtered_changes()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回按路径不区分大小写排序的可见文件列表。
    pub fn path_ordered_changes(&self) -> Vec<FfiCommitFileChange> {
        self.inner
            .path_ordered_changes()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 判断当前可见变更集中的所有文件是否均已展开。
    pub fn all_items_expanded(&self) -> bool {
        self.inner.all_items_expanded()
    }

    /// 整页详情打开或变更集读完时选中首个可见文件。
    pub fn select_first_page_file(&self) -> Option<String> {
        self.inner.select_first_page_file()
    }

    /// 搜索隐藏当前整页详情选中的文件时清除选择。
    pub fn reconcile_selected_path_with_file_search(
        &self,
    ) -> FfiHistoryReconcileSelectedPathOutcome {
        let (changed, selected_path) = self.inner.reconcile_selected_path_with_file_search();

        FfiHistoryReconcileSelectedPathOutcome {
            changed,
            selected_path,
        }
    }

    /// 全部展开或收起当前可见变更集。
    pub fn expand_all(&self, expanded: bool) -> FfiHistoryExpandAllOutcome {
        let (expanded_paths, paths_to_load) = self.inner.expand_all(expanded);

        FfiHistoryExpandAllOutcome {
            expanded_paths,
            paths_to_load,
        }
    }

    /// 为当前单选提交里的指定文件构造纯值补丁描述符。
    pub fn diff_descriptor(&self, path: String) -> Option<FfiHistoryFileDiffDescriptor> {
        self.inner.diff_descriptor(&path).map(Into::into)
    }

    /// 同步准备从头读取当前单选提交的变更集。
    pub fn prepare_load_changes(&self) -> Option<Arc<FfiHistoryChangesTicket>> {
        self.inner
            .prepare_load_changes()
            .map(|inner| Arc::new(FfiHistoryChangesTicket { inner }))
    }

    /// 同步准备在后台静默重读同一提交的变更集。
    pub fn prepare_reload_changes(&self) -> Option<Arc<FfiHistoryChangesTicket>> {
        self.inner
            .prepare_reload_changes()
            .map(|inner| Arc::new(FfiHistoryChangesTicket { inner }))
    }

    /// 在 Tokio 后台读取提交变更文件清单，不持锁修改状态机。
    pub async fn prepare_changes_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryChangesTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedHistoryChanges>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_changes_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedHistoryChanges { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交变更集读取结果。
    pub fn commit_changes_read(
        &self,
        ticket: Arc<FfiHistoryChangesTicket>,
        prepared: Arc<FfiPreparedHistoryChanges>,
        cancelled: bool,
    ) -> FfiHistoryChangesOutcome {
        self.inner
            .commit_changes_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理变更集读取失败或取消。
    pub fn fail_changes_read(&self, ticket: Arc<FfiHistoryChangesTicket>, cancelled: bool) -> bool {
        self.inner.fail_changes_read(&ticket.inner, cancelled)
    }

    /// 异步执行提交变更集读取。
    pub async fn execute_load_changes(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryChangesTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHistoryChangesOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_load_changes(&core_runner, core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 递增 `diff_generation`、取消在途单文件 Diff 任务并清空已读补丁。
    pub fn reload_diffs(&self) -> Vec<String> {
        self.inner.reload_diffs()
    }

    /// 同步申请单文件补丁加载票据。
    pub fn prepare_load_diff(
        &self,
        path: String,
        show_large: bool,
        refreshing: bool,
    ) -> Option<Arc<FfiHistoryDiffTicket>> {
        self.inner
            .prepare_load_diff(&path, show_large, refreshing)
            .map(|inner| Arc::new(FfiHistoryDiffTicket { inner }))
    }

    /// 在 Tokio 后台读取单文件补丁，不持锁修改状态机。
    pub async fn prepare_diff_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryDiffTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedHistoryDiff>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_diff_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedHistoryDiff { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交单文件补丁读取结果。
    pub fn commit_diff_read(
        &self,
        ticket: Arc<FfiHistoryDiffTicket>,
        prepared: Arc<FfiPreparedHistoryDiff>,
        cancelled: bool,
    ) -> Result<FfiHistoryDiffOutcome, FfiHistoryError> {
        FfiHistoryDiffOutcome::try_from(self.inner.commit_diff_read(
            &ticket.inner,
            &prepared.inner,
            cancelled,
        ))
    }

    /// 在主线程同步处理单文件补丁读取失败或取消。
    pub fn fail_diff_read(
        &self,
        ticket: Arc<FfiHistoryDiffTicket>,
        cancelled: bool,
    ) -> FfiHistoryDiffFailOutcome {
        self.inner.fail_diff_read(&ticket.inner, cancelled).into()
    }

    /// 异步执行单文件补丁读取。
    pub async fn execute_load_diff(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryDiffTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHistoryDiffOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            let outcome = engine
                .execute_load_diff(&core_runner, core_ticket, &cancel)
                .await?;

            FfiHistoryDiffOutcome::try_from(outcome)
        })
        .await
    }

    /// 返回是否启用了 Compare Branches 偏好开关。
    pub fn compares_branches(&self) -> bool {
        self.inner.compares_branches()
    }

    /// 返回当前单选且指向提交的本地分支。
    pub fn selected_local_branch(&self) -> Option<FfiRepositoryReference> {
        self.inner.selected_local_branch().map(Into::into)
    }

    /// 返回所选本地分支的默认基准分支。
    pub fn default_base(&self, branch: FfiRepositoryReference) -> Option<FfiRepositoryReference> {
        let core_branch: RepositoryReference = branch.into();
        self.inner.default_base(&core_branch).map(Into::into)
    }

    /// 选择 Compare to 基准分支并准备重新比较。
    pub fn select_comparison_base(
        &self,
        base_id: String,
    ) -> Option<Arc<FfiHistoryComparisonTicket>> {
        self.inner
            .select_comparison_base(base_id)
            .map(|inner| Arc::new(FfiHistoryComparisonTicket { inner }))
    }

    /// 根据当前选择与开关准备基准 / 父分支比较票据。
    pub fn prepare_base_comparison(&self) -> Option<Arc<FfiHistoryComparisonTicket>> {
        self.inner
            .prepare_base_comparison()
            .map(|inner| Arc::new(FfiHistoryComparisonTicket { inner }))
    }

    /// 在 Tokio 后台读取分支基准 / 父分支比较，不持锁修改状态机。
    pub async fn prepare_comparison_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryComparisonTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Arc<FfiPreparedHistoryComparison> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        let inner = spooky_core::runtime::spawn(async move {
            engine
                .prepare_comparison_read(&core_runner, &core_ticket, &cancel)
                .await
        })
        .await
        .unwrap_or(
            spooky_core::engine::history_state::PreparedHistoryComparison {
                results: HashMap::new(),
                cancelled: true,
            },
        );

        Arc::new(FfiPreparedHistoryComparison { inner })
    }

    /// 在主线程同步提交分支基准 / 父分支比较结果。
    pub fn commit_comparison_read(
        &self,
        ticket: Arc<FfiHistoryComparisonTicket>,
        prepared: Arc<FfiPreparedHistoryComparison>,
        cancelled: bool,
    ) -> FfiHistoryComparisonOutcome {
        self.inner
            .commit_comparison_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程清理分支比较取消令牌。
    pub fn fail_comparison_read(&self, ticket: Arc<FfiHistoryComparisonTicket>) {
        self.inner.fail_comparison_read(&ticket.inner);
    }

    /// 异步执行基准 / 父分支比较并更新 `parent_commit` 位标记。
    pub async fn execute_load_comparison(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryComparisonTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> FfiHistoryComparisonOutcome {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_infallible(async move {
            engine
                .execute_load_comparison(&core_runner, core_ticket, &cancel)
                .await
                .into()
        })
        .await
    }

    /// 回到历史提交前同步核对是否需要读取排位。
    pub fn confirm_lookup(
        &self,
        id: String,
        default_query: FfiHistoryQuery,
        has_search_conditions: bool,
    ) -> FfiHistoryLookupCheckAction {
        self.inner
            .confirm_lookup(&id, &default_query.into(), has_search_conditions)
            .into()
    }

    /// 在 Tokio 后台查询提交排位与可达性，不持锁修改状态机。
    pub async fn prepare_lookup_position(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryLookupCheckTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedHistoryLookupPosition>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_lookup_position(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedHistoryLookupPosition { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交 `confirm_lookup` 位置核对结果。
    pub fn commit_lookup_check(
        &self,
        ticket: Arc<FfiHistoryLookupCheckTicket>,
        prepared: Option<Arc<FfiPreparedHistoryLookupPosition>>,
        cancelled: bool,
    ) -> FfiHistoryLookupPositionOutcome {
        self.inner
            .commit_lookup_check(
                &ticket.inner,
                prepared.as_ref().map(|item| &item.inner),
                cancelled,
            )
            .into()
    }

    /// 在主线程清理位置核对取消令牌。
    pub fn fail_lookup_check(&self, ticket: Arc<FfiHistoryLookupCheckTicket>) {
        self.inner.fail_lookup_check(&ticket.inner);
    }

    /// 异步执行 `confirm_lookup` 发放的位置核对票据。
    pub async fn execute_lookup_check(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryLookupCheckTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> FfiHistoryLookupPositionOutcome {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_infallible(async move {
            engine
                .execute_lookup_check(&core_runner, core_ticket, &cancel)
                .await
                .into()
        })
        .await
    }

    /// 检查给定位置核对序号是否仍为最新。
    pub fn is_lookup_check_current(&self, request: u64) -> bool {
        self.inner.is_lookup_check_current(request)
    }

    /// 在主线程同步提交列表内部查找位置核对结果。
    pub fn commit_page_lookup_position(
        &self,
        ticket: Arc<FfiHistoryLookupCheckTicket>,
        prepared: Arc<FfiPreparedHistoryLookupPosition>,
        cancelled: bool,
    ) -> FfiHistoryPageLookupOutcome {
        self.inner
            .commit_page_lookup_position(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理列表内部查找位置核对失败或取消。
    pub fn fail_page_lookup_position(
        &self,
        ticket: Arc<FfiHistoryLookupCheckTicket>,
        cancelled: bool,
    ) -> bool {
        self.inner
            .fail_page_lookup_position(&ticket.inner, cancelled)
    }

    /// 异步执行列表内部查找位置核对。
    pub async fn execute_page_lookup_position(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiHistoryLookupCheckTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHistoryPageLookupOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_page_lookup_position(&core_runner, core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 用户在列表慢查找弹窗同意后恢复查找并续载 1000 条。
    pub fn confirm_slow_lookup_in_list(
        &self,
        id: String,
        expected_generation: u64,
    ) -> FfiHistoryContinueLookupAction {
        self.inner
            .confirm_slow_lookup_in_list(&id, expected_generation)
            .into()
    }

    /// 标记或清除正在放行的提交哈希。
    pub fn set_released_lookup(&self, id: Option<String>) {
        self.inner.set_released_lookup(id);
    }

    /// 作废进行中的位置核对。
    pub fn cancel_lookup_check(&self) {
        self.inner.cancel_lookup_check();
    }

    /// 推进查找流程并返回下一步动作。
    pub fn continue_lookup(&self) -> FfiHistoryContinueLookupAction {
        self.inner.continue_lookup().into()
    }

    /// 在历史中定位指定提交。
    pub fn locate(&self, id: String, has_search_conditions: bool) -> FfiHistoryLocateOutcome {
        self.inner.locate(&id, has_search_conditions).into()
    }

    /// 从文件视图回到指定提交并打开整页详情。
    pub fn reveal_commit(
        &self,
        commit: FfiHistoryCommit,
        has_search_conditions: bool,
    ) -> FfiHistoryLocateOutcome {
        self.inner
            .reveal_commit(commit.into(), has_search_conditions)
            .into()
    }

    /// 清空未找到提交短哈希提示。
    pub fn clear_lookup_not_found(&self) {
        self.inner.clear_lookup_not_found();
    }

    /// 列表滚动到目标提交后清空 `scroll_target`。
    pub fn clear_scroll_target(&self) {
        self.inner.clear_scroll_target();
    }
}

/// 在共享 Tokio 运行时上执行无错误返回的异步任务。
async fn run_infallible<T, Fut>(future: Fut) -> T
where
    T: Default + Send + 'static,
    Fut: Future<Output = T> + Send + 'static,
{
    spooky_core::runtime::spawn(future)
        .await
        .unwrap_or_default()
}
