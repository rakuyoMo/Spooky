//! 储藏、引用日志、子模块、工作树与嵌套仓库无头状态机的 UniFFI 对象与纯函数导出层。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;

use spooky_core::engine::extension_states::{
    NestedRepositoryStateEngine, REFLOG_PAGE_SIZE, ReflogStateEngine, StashSelectionId,
    StashStateEngine, SubmoduleStateEngine, WorktreeStateEngine, stash_selection_after_refresh,
    worktrees_others_of,
};
use spooky_core::engine::ports::PersistencePort;
use spooky_core::references::worktrees::Worktree;
use spooky_core::stash::StashEntry;

use crate::git::FfiGitRunner;
use crate::history::{FfiHistoryError, FfiReflogPage, run_history_task, to_usize};
use crate::references::{FfiReferenceError, FfiWorktree, run_reference_task};
use crate::repository::FfiNestedRepository;
use crate::runtime::FfiCancelToken;
use crate::stash::{FfiStashEntry, FfiStashError, FfiStashFileChange};
use crate::submodules::{FfiSubmodule, FfiSubmoduleRevision, FfiSubmoduleSummary};

use super::extension_state_models::{
    FfiNestedRepositoryRefreshOutcome, FfiNestedRepositoryRefreshTicket,
    FfiNestedRepositoryStateSnapshot, FfiPreparedNestedRepositoryRefresh, FfiPreparedReflogPage,
    FfiPreparedStashChanges, FfiPreparedStashDiff, FfiPreparedStashRefresh,
    FfiPreparedSubmoduleRefresh, FfiPreparedWorktreeRefresh, FfiReflogPageOutcome,
    FfiReflogPageTicket, FfiReflogSelectionResult, FfiReflogStateSnapshot, FfiStashChangesOutcome,
    FfiStashChangesTicket, FfiStashDiffFailOutcome, FfiStashDiffOutcome, FfiStashDiffTicket,
    FfiStashExpandAllOutcome, FfiStashRefreshOutcome, FfiStashRefreshTicket, FfiStashSelectionId,
    FfiStashStateSnapshot, FfiSubmoduleRefreshOutcome, FfiSubmoduleRefreshTicket,
    FfiSubmoduleStateSnapshot, FfiWorktreeRefreshOutcome, FfiWorktreeRefreshTicket,
    FfiWorktreeStateSnapshot,
};
use super::history_state_engine::FfiHistoryStateEngine;
use super::{
    FfiEngineRepositoryLocation, FfiFilePersistence, FfiPersistenceAdapter, FfiPersistencePort,
};

/// 返回引用日志每页默认条数（30）。
#[uniffi::export]
pub fn ffi_reflog_page_size() -> u64 {
    REFLOG_PAGE_SIZE as u64
}

/// 储藏列表重读后的选择迁移：按提交哈希做保序 LCS 对齐并映射序号；全被删除时回退原位置，原无选中时选首条。
#[uniffi::export]
pub fn ffi_stash_selection_after_refresh(
    selected: Vec<FfiStashSelectionId>,
    previous: Vec<FfiStashEntry>,
    current: Vec<FfiStashEntry>,
) -> Result<Vec<FfiStashSelectionId>, FfiStashError> {
    let core_selected: Vec<StashSelectionId> = selected.into_iter().map(Into::into).collect();
    let core_previous: Vec<StashEntry> = previous
        .into_iter()
        .map(TryInto::try_into)
        .collect::<Result<Vec<_>, _>>()?;
    let core_current: Vec<StashEntry> = current
        .into_iter()
        .map(TryInto::try_into)
        .collect::<Result<Vec<_>, _>>()?;

    Ok(
        stash_selection_after_refresh(&core_selected, &core_previous, &core_current)
            .into_iter()
            .map(Into::into)
            .collect(),
    )
}

/// 过滤当前仓库之外的非裸工作树并按末段目录名自然升序排列。
#[uniffi::export]
pub fn ffi_worktrees_others_of(items: Vec<FfiWorktree>) -> Vec<FfiWorktree> {
    let core_items: Vec<Worktree> = items.into_iter().map(Into::into).collect();

    worktrees_others_of(&core_items)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 储藏列表、选择迁移与储藏详情无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiStashStateEngine {
    /// 底层核心储藏状态机。
    inner: Arc<StashStateEngine>,
}

impl FfiStashStateEngine {
    /// 从已有的 Rust 储藏状态机构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<StashStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiStashStateEngine {
    /// 创建独立的储藏无头状态机。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(StashStateEngine::new(port)),
        })
    }

    /// 更新持久化端口。
    pub fn set_persistence(&self, persistence: Box<dyn FfiPersistencePort>) {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));
        self.inner.set_persistence(port);
    }

    /// 替换为 Rust 原生 `FfiFilePersistence`，消除跨 FFI 回调开销。
    pub fn set_file_persistence(&self, persistence: Arc<FfiFilePersistence>) {
        self.inner.set_persistence(persistence.inner());
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner.is_generation_current(generation)
    }

    /// 返回当前储藏条目列表。
    pub fn entries(&self) -> Vec<FfiStashEntry> {
        self.inner.entries().into_iter().map(Into::into).collect()
    }

    /// 按说明过滤储藏列表，大小写与变音符号不敏感。
    pub fn filtered(&self, text: String) -> Vec<FfiStashEntry> {
        self.inner
            .filtered(&text)
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回当前单选储藏条目。
    pub fn selected_stash(&self) -> Option<FfiStashEntry> {
        self.inner.selected_stash().map(Into::into)
    }

    /// 返回当前选中的全部储藏条目。
    pub fn selected_stashes(&self) -> Vec<FfiStashEntry> {
        self.inner
            .selected_stashes()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 判断当前变更集的所有文件是否均已展开。
    pub fn all_items_expanded(&self) -> bool {
        self.inner.all_items_expanded()
    }

    /// 返回指定路径已缓存的补丁。
    pub fn cached_diff(
        &self,
        path: String,
    ) -> Result<Option<crate::history::FfiCommitDiff>, FfiHistoryError> {
        self.inner
            .cached_diff(&path)
            .map(crate::history::FfiCommitDiff::try_from)
            .transpose()
    }

    /// 返回指定路径对应的储藏变更记录。
    pub fn diff_descriptor(&self, path: String) -> Option<FfiStashFileChange> {
        self.inner.diff_descriptor(&path).map(Into::into)
    }

    /// 返回储藏状态只读快照。
    pub fn snapshot(&self) -> FfiStashStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 更新当前选中的储藏标识集合。
    pub fn set_selected_ids(&self, ids: Vec<FfiStashSelectionId>) -> bool {
        let core_ids: Vec<StashSelectionId> = ids.into_iter().map(Into::into).collect();
        self.inner.set_selected_ids(core_ids)
    }

    /// 更新已展开文件路径集合。
    pub fn set_expanded_paths(&self, paths: Vec<String>) {
        self.inner.set_expanded_paths(paths.into_iter().collect());
    }

    /// 全部展开或收起当前储藏变更集。
    pub fn expand_all(&self, expanded: bool) -> FfiStashExpandAllOutcome {
        let (expanded_paths, paths_to_load) = self.inner.expand_all(expanded);

        FfiStashExpandAllOutcome {
            expanded_paths,
            paths_to_load,
        }
    }

    /// 发起一次储藏列表刷新（具备单飞守卫）。
    pub fn begin_refresh(&self) -> Option<Arc<FfiStashRefreshTicket>> {
        self.inner
            .begin_refresh()
            .map(|inner| Arc::new(FfiStashRefreshTicket { inner }))
    }

    /// 在 Tokio 后台读取储藏列表，不持锁修改状态机。
    pub async fn prepare_refresh_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiStashRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedStashRefresh>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_refresh_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedStashRefresh { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交储藏列表读取结果。
    pub fn commit_refresh_read(
        &self,
        ticket: Arc<FfiStashRefreshTicket>,
        prepared: Arc<FfiPreparedStashRefresh>,
        cancelled: bool,
    ) -> FfiStashRefreshOutcome {
        self.inner
            .commit_refresh_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理储藏列表刷新失败或取消。
    pub fn fail_refresh_read(&self, ticket: Arc<FfiStashRefreshTicket>, cancelled: bool) -> bool {
        self.inner.fail_refresh_read(&ticket.inner, cancelled)
    }

    /// 异步执行储藏列表读取。
    pub async fn execute_refresh(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiStashRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiStashRefreshOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_refresh(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 为当前单选储藏准备详情加载票据。
    pub fn begin_load_changes(&self) -> Option<Arc<FfiStashChangesTicket>> {
        self.inner
            .begin_load_changes()
            .map(|inner| Arc::new(FfiStashChangesTicket { inner }))
    }

    /// 在 Tokio 后台读取储藏变更集，不持锁修改状态机。
    pub async fn prepare_changes_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiStashChangesTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedStashChanges>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_changes_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedStashChanges { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交储藏变更集读取结果。
    pub fn commit_changes_read(
        &self,
        ticket: Arc<FfiStashChangesTicket>,
        prepared: Arc<FfiPreparedStashChanges>,
        cancelled: bool,
    ) -> FfiStashChangesOutcome {
        self.inner
            .commit_changes_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理储藏变更集失败或取消。
    pub fn fail_changes_read(&self, ticket: Arc<FfiStashChangesTicket>, cancelled: bool) -> bool {
        self.inner.fail_changes_read(&ticket.inner, cancelled)
    }

    /// 异步并发读取储藏提交元信息与变更文件清单。
    pub async fn execute_load_changes(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiStashChangesTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiStashChangesOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_load_changes(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 申请单文件补丁加载票据。
    pub fn begin_load_diff(
        &self,
        path: String,
        show_large: bool,
    ) -> Option<Arc<FfiStashDiffTicket>> {
        self.inner
            .begin_load_diff(&path, show_large)
            .map(|inner| Arc::new(FfiStashDiffTicket { inner }))
    }

    /// 在 Tokio 后台读取储藏单文件补丁，不持锁修改状态机。
    pub async fn prepare_diff_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiStashDiffTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedStashDiff>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_diff_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedStashDiff { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交储藏单文件补丁。
    pub fn commit_diff_read(
        &self,
        ticket: Arc<FfiStashDiffTicket>,
        prepared: Arc<FfiPreparedStashDiff>,
        cancelled: bool,
    ) -> Result<FfiStashDiffOutcome, FfiHistoryError> {
        FfiStashDiffOutcome::try_from(self.inner.commit_diff_read(
            &ticket.inner,
            &prepared.inner,
            cancelled,
        ))
    }

    /// 在主线程同步处理储藏单文件补丁失败或取消。
    pub fn fail_diff_read(
        &self,
        ticket: Arc<FfiStashDiffTicket>,
        cancelled: bool,
    ) -> FfiStashDiffFailOutcome {
        self.inner.fail_diff_read(&ticket.inner, cancelled).into()
    }

    /// 异步执行单文件补丁读取。
    pub async fn execute_load_diff(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiStashDiffTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiStashDiffOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            let outcome = engine
                .execute_load_diff(&core_runner, &core_ticket, &cancel)
                .await?;

            FfiStashDiffOutcome::try_from(outcome)
        })
        .await
    }

    /// Diff 显示选项变更后取消在途补丁读取并返回需重读的展开路径列表。
    pub fn reload_diffs(&self) -> Vec<String> {
        self.inner.reload_diffs()
    }

    /// 写入前挂起在途读取。
    pub fn suspend(&self) {
        self.inner.suspend();
    }

    /// 关闭仓库时清空全部储藏状态。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 引用日志与右栏详情无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiReflogStateEngine {
    /// 底层核心引用日志状态机。
    inner: Arc<ReflogStateEngine>,
}

impl FfiReflogStateEngine {
    /// 从已有的 Rust 引用日志状态机构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<ReflogStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiReflogStateEngine {
    /// 创建独立的引用日志无头状态机。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(ReflogStateEngine::new(port)),
        })
    }

    /// 返回组合持有的右栏提交详情无头状态机句柄。
    pub fn detail(&self) -> Arc<FfiHistoryStateEngine> {
        FfiHistoryStateEngine::from_core(Arc::clone(&self.inner.detail))
    }

    /// 更新持久化端口。
    pub fn set_persistence(&self, persistence: Box<dyn FfiPersistencePort>) {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));
        self.inner.set_persistence(port);
    }

    /// 替换为 Rust 原生 `FfiFilePersistence`，消除跨 FFI 回调开销。
    pub fn set_file_persistence(&self, persistence: Arc<FfiFilePersistence>) {
        self.inner.set_persistence(persistence.inner());
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner.is_generation_current(generation)
    }

    /// 按需分页切片读取紧凑 104 字节引用日志缓冲。
    pub fn entries_slice(&self, offset: u64, limit: u64) -> FfiReflogPage {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner.entries_slice(offset, limit).into()
    }

    /// 更新当前选中的记录 `id`。
    pub fn set_selected_id(&self, id: Option<u64>) -> FfiReflogSelectionResult {
        let (changed, commit) = self.inner.set_selected_id(id);

        FfiReflogSelectionResult {
            changed,
            commit: commit.map(Into::into),
        }
    }

    /// 返回引用日志状态只读快照。
    pub fn snapshot(&self) -> FfiReflogStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 打开或重载仓库的 Reflog。
    pub fn open_or_reload(
        &self,
        location: FfiEngineRepositoryLocation,
    ) -> Arc<FfiReflogPageTicket> {
        let ticket = self.inner.open_or_reload(location.into());
        Arc::new(FfiReflogPageTicket { inner: ticket })
    }

    /// 切换所看引用并准备从头读取第一页。
    pub fn show_reference(&self, reference: String) -> Option<Arc<FfiReflogPageTicket>> {
        self.inner
            .show_reference(reference)
            .map(|inner| Arc::new(FfiReflogPageTicket { inner }))
    }

    /// 更新搜索文字并准备从头读取第一页。
    pub fn search(&self, text: String) -> Option<Arc<FfiReflogPageTicket>> {
        self.inner
            .search(&text)
            .map(|inner| Arc::new(FfiReflogPageTicket { inner }))
    }

    /// 按当前条件准备重读。
    pub fn reload(&self) -> Arc<FfiReflogPageTicket> {
        let ticket = self.inner.reload();
        Arc::new(FfiReflogPageTicket { inner: ticket })
    }

    /// 准备续载下一页（30 条）。
    pub fn load_next_page(&self) -> Option<Arc<FfiReflogPageTicket>> {
        self.inner
            .load_next_page()
            .map(|inner| Arc::new(FfiReflogPageTicket { inner }))
    }

    /// 在 Tokio 后台读取引用日志分页，不持锁修改状态机。
    pub async fn prepare_page_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiReflogPageTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedReflogPage>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_page_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedReflogPage { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交引用日志分页读取结果。
    pub fn commit_page_read(
        &self,
        ticket: Arc<FfiReflogPageTicket>,
        prepared: Arc<FfiPreparedReflogPage>,
        cancelled: bool,
    ) -> FfiReflogPageOutcome {
        self.inner
            .commit_page_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理引用日志分页失败或取消。
    pub fn fail_page_read(&self, ticket: Arc<FfiReflogPageTicket>, cancelled: bool) -> bool {
        self.inner.fail_page_read(&ticket.inner, cancelled)
    }

    /// 异步执行引用日志分页读取。
    pub async fn execute_page(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiReflogPageTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiReflogPageOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_page(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 写入前取消在途读取并挂起右栏详情。
    pub fn suspend(&self) {
        self.inner.suspend();
    }

    /// 关闭仓库时清空引用日志状态与右栏详情。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 子模块清单与概况无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiSubmoduleStateEngine {
    /// 底层核心子模块状态机。
    inner: Arc<SubmoduleStateEngine>,
}

impl FfiSubmoduleStateEngine {
    /// 从已有的 Rust 子模块状态机构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<SubmoduleStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiSubmoduleStateEngine {
    /// 创建独立的子模块无头状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(SubmoduleStateEngine::new()),
        })
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner.is_generation_current(generation)
    }

    /// 返回当前全部子模块列表。
    pub fn items(&self) -> Vec<FfiSubmodule> {
        self.inner.items().into_iter().map(Into::into).collect()
    }

    /// 返回当前已检出子模块的工作区概况映射。
    pub fn summaries(&self) -> HashMap<String, FfiSubmoduleSummary> {
        self.inner
            .summaries()
            .into_iter()
            .map(|(path, summary)| (path, summary.into()))
            .collect()
    }

    /// 返回当前已检出子模块的可检出版本映射。
    pub fn revisions(&self) -> HashMap<String, Vec<FfiSubmoduleRevision>> {
        self.inner
            .revisions()
            .into_iter()
            .map(|(path, revs)| (path, revs.into_iter().map(Into::into).collect()))
            .collect()
    }

    /// 返回当前选中的子模块。
    pub fn selected(&self) -> Option<FfiSubmodule> {
        self.inner.selected().map(Into::into)
    }

    /// 返回已初始化子模块列表。
    pub fn initialized(&self) -> Vec<FfiSubmodule> {
        self.inner
            .initialized()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 更新当前选中的子模块路径。
    pub fn set_selected_path(&self, path: Option<String>) -> bool {
        self.inner.set_selected_path(path)
    }

    /// 返回子模块状态只读快照。
    pub fn snapshot(&self) -> FfiSubmoduleStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 发起一次子模块清单与概况刷新（具备单飞守卫）。
    pub fn begin_refresh(&self) -> Option<Arc<FfiSubmoduleRefreshTicket>> {
        self.inner
            .begin_refresh()
            .map(|inner| Arc::new(FfiSubmoduleRefreshTicket { inner }))
    }

    /// 在 Tokio 后台并发读取子模块清单与概况，不持锁修改状态机。
    pub async fn prepare_refresh_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiSubmoduleRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedSubmoduleRefresh>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_refresh_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedSubmoduleRefresh { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交子模块清单与概况刷新结果。
    pub fn commit_refresh_read(
        &self,
        ticket: Arc<FfiSubmoduleRefreshTicket>,
        prepared: Arc<FfiPreparedSubmoduleRefresh>,
        cancelled: bool,
    ) -> FfiSubmoduleRefreshOutcome {
        self.inner
            .commit_refresh_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理子模块刷新失败或取消。
    pub fn fail_refresh_read(
        &self,
        ticket: Arc<FfiSubmoduleRefreshTicket>,
        cancelled: bool,
    ) -> bool {
        self.inner.fail_refresh_read(&ticket.inner, cancelled)
    }

    /// 异步并发读取子模块清单、父仓库与详情概况。
    pub async fn execute_refresh(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiSubmoduleRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiSubmoduleRefreshOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_refresh(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 写入前取消在途读取。
    pub fn suspend(&self) {
        self.inner.suspend();
    }

    /// 关闭仓库时清除全部子模块状态。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 工作树清单无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiWorktreeStateEngine {
    /// 底层核心工作树状态机。
    inner: Arc<WorktreeStateEngine>,
}

impl FfiWorktreeStateEngine {
    /// 从已有的 Rust 工作树状态机构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<WorktreeStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiWorktreeStateEngine {
    /// 创建独立的工作树无头状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(WorktreeStateEngine::new()),
        })
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner.is_generation_current(generation)
    }

    /// 返回当前全部工作树列表。
    pub fn items(&self) -> Vec<FfiWorktree> {
        self.inner.items().into_iter().map(Into::into).collect()
    }

    /// 返回除当前仓库之外的非裸工作树列表（按自然序升序）。
    pub fn others(&self) -> Vec<FfiWorktree> {
        self.inner.others().into_iter().map(Into::into).collect()
    }

    /// 返回当前详情里选中的工作树。
    pub fn selected(&self) -> Option<FfiWorktree> {
        self.inner.selected().map(Into::into)
    }

    /// 返回分支引用名到工作树的映射。
    pub fn branch_worktrees(&self) -> HashMap<String, FfiWorktree> {
        self.inner
            .branch_worktrees()
            .into_iter()
            .map(|(branch, tree)| (branch, tree.into()))
            .collect()
    }

    /// 更新当前选中的工作树路径。
    pub fn set_selected_path(&self, path: Option<String>) -> bool {
        self.inner.set_selected_path(path)
    }

    /// 返回工作树状态只读快照。
    pub fn snapshot(&self) -> FfiWorktreeStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 发起一次工作树清单刷新（具备单飞守卫）。
    pub fn begin_refresh(&self) -> Option<Arc<FfiWorktreeRefreshTicket>> {
        self.inner
            .begin_refresh()
            .map(|inner| Arc::new(FfiWorktreeRefreshTicket { inner }))
    }

    /// 在 Tokio 后台读取工作树清单，不持锁修改状态机。
    pub async fn prepare_refresh_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiWorktreeRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedWorktreeRefresh>, FfiReferenceError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_reference_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_refresh_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedWorktreeRefresh { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交工作树清单刷新结果。
    pub fn commit_refresh_read(
        &self,
        ticket: Arc<FfiWorktreeRefreshTicket>,
        prepared: Arc<FfiPreparedWorktreeRefresh>,
        cancelled: bool,
    ) -> FfiWorktreeRefreshOutcome {
        self.inner
            .commit_refresh_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理工作树刷新失败或取消。
    pub fn fail_refresh_read(
        &self,
        ticket: Arc<FfiWorktreeRefreshTicket>,
        cancelled: bool,
    ) -> bool {
        self.inner.fail_refresh_read(&ticket.inner, cancelled)
    }

    /// 异步执行工作树清单读取。
    pub async fn execute_refresh(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiWorktreeRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiWorktreeRefreshOutcome, FfiReferenceError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_reference_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_refresh(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 写入前取消在途读取。
    pub fn suspend(&self) {
        self.inner.suspend();
    }

    /// 关闭仓库时清除全部工作树状态。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 嵌套仓库清单无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiNestedRepositoryStateEngine {
    /// 底层核心嵌套仓库状态机。
    inner: Arc<NestedRepositoryStateEngine>,
}

impl FfiNestedRepositoryStateEngine {
    /// 从已有的 Rust 嵌套仓库状态机构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<NestedRepositoryStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiNestedRepositoryStateEngine {
    /// 创建独立的嵌套仓库无头状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(NestedRepositoryStateEngine::new()),
        })
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner.is_generation_current(generation)
    }

    /// 返回当前全部嵌套仓库列表。
    pub fn items(&self) -> Vec<FfiNestedRepository> {
        self.inner.items().into_iter().map(Into::into).collect()
    }

    /// 返回当前详情里选中的嵌套仓库。
    pub fn selected(&self) -> Option<FfiNestedRepository> {
        self.inner.selected().map(Into::into)
    }

    /// 更新当前选中的嵌套仓库相对路径。
    pub fn set_selected_path(&self, path: Option<String>) -> bool {
        self.inner.set_selected_path(path)
    }

    /// 返回嵌套仓库状态只读快照。
    pub fn snapshot(&self) -> FfiNestedRepositoryStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 发起一次嵌套仓库清单刷新（具备单飞守卫）。
    pub fn begin_refresh(&self) -> Option<Arc<FfiNestedRepositoryRefreshTicket>> {
        self.inner
            .begin_refresh()
            .map(|inner| Arc::new(FfiNestedRepositoryRefreshTicket { inner }))
    }

    /// 在 Tokio 后台读取嵌套仓库清单，不持锁修改状态机。
    pub async fn prepare_refresh_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiNestedRepositoryRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedNestedRepositoryRefresh>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_refresh_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedNestedRepositoryRefresh { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交嵌套仓库清单刷新结果。
    pub fn commit_refresh_read(
        &self,
        ticket: Arc<FfiNestedRepositoryRefreshTicket>,
        prepared: Arc<FfiPreparedNestedRepositoryRefresh>,
        cancelled: bool,
    ) -> FfiNestedRepositoryRefreshOutcome {
        self.inner
            .commit_refresh_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理嵌套仓库刷新失败或取消。
    pub fn fail_refresh_read(
        &self,
        ticket: Arc<FfiNestedRepositoryRefreshTicket>,
        cancelled: bool,
    ) -> bool {
        self.inner.fail_refresh_read(&ticket.inner, cancelled)
    }

    /// 异步执行嵌套仓库清单读取。
    pub async fn execute_refresh(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiNestedRepositoryRefreshTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiNestedRepositoryRefreshOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_refresh(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 写入前取消在途读取并递增代次。
    pub fn suspend(&self) {
        self.inner.suspend();
    }

    /// 关闭仓库时清除全部嵌套仓库状态。
    pub fn close(&self) {
        self.inner.close();
    }
}
