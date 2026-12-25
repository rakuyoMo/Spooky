//! 子模块清单、父仓库位置与已检出子模块工作区概况 / 可检出版本并发加载无头状态机。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::task::JoinSet;

use crate::files::RepositoryFileError;
use crate::git::{GitExecutionError, GitRunner};
use crate::history::HistoryError;
use crate::runtime::CancelToken;
use crate::submodules::{
    self, Submodule, SubmoduleRevision, SubmoduleServiceError, SubmoduleSummary,
};

use super::super::history_suggestions::await_with_outer_cancel;
use super::ExtensionStateEventSink;

/// 子模块清单与概况刷新票据。
#[derive(Debug, Clone)]
pub struct SubmoduleRefreshTicket {
    /// 发起请求时的引擎代次。
    pub generation: u64,

    /// 本次读取专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 子模块清单与概况刷新结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmoduleRefreshOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 按路径排序的最新子模块列表。
    pub items: Vec<Submodule>,

    /// 已检出子模块的工作区概况映射。
    pub summaries: HashMap<String, SubmoduleSummary>,

    /// 已检出子模块的可检出分支与标签映射。
    pub revisions: HashMap<String, Vec<SubmoduleRevision>>,

    /// 父仓库工作区绝对路径（非子模块时为 `None`）。
    pub superproject: Option<String>,
}

impl SubmoduleRefreshOutcome {
    /// 构造被过期代次或取消拦截的空结果。
    fn stale() -> Self {
        Self {
            applied: false,
            items: Vec::new(),
            summaries: HashMap::new(),
            revisions: HashMap::new(),
            superproject: None,
        }
    }
}

/// 在 Tokio 后台并发读取完成的子模块清单与概况准备结果。
#[derive(Debug, Clone)]
pub struct PreparedSubmoduleRefresh {
    /// 按路径排序的最新子模块列表。
    pub items: Vec<Submodule>,

    /// 父仓库工作区绝对路径。
    pub superproject: Option<String>,

    /// 已检出子模块的工作区概况映射。
    pub summaries: HashMap<String, SubmoduleSummary>,

    /// 已检出子模块的可检出版本映射。
    pub revisions: HashMap<String, Vec<SubmoduleRevision>>,
}

/// 子模块状态只读标量快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmoduleStateSnapshot {
    /// 第一次清单读取是否已完成。
    pub is_loaded: bool,

    /// 详情里选中的子模块路径。
    pub selected_path: Option<String>,

    /// 父仓库工作区绝对路径。
    pub superproject: Option<String>,

    /// 当前子模块数量。
    pub item_count: usize,

    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,
}

/// `SubmoduleStateEngine` 受互斥锁保护的内部状态。
struct SubmoduleStateInner {
    /// 最近一次读取的子模块列表，按路径排序。
    items: Vec<Submodule>,

    /// 已检出子模块的工作区概况。
    summaries: HashMap<String, SubmoduleSummary>,

    /// 已检出子模块的可检出分支与标签。
    revisions: HashMap<String, Vec<SubmoduleRevision>>,

    /// 父仓库工作区绝对路径。
    superproject: Option<String>,

    /// 首次读取是否已完成。
    is_loaded: bool,

    /// 子模块详情中选中的子模块路径。
    selected_path: Option<String>,

    /// 请求代数，写入或关闭后递增。
    generation: u64,

    /// 当前在途刷新取消令牌（兼作单飞守卫）。
    active_cancel: Option<Arc<CancelToken>>,

    /// 单调递增的状态修订号。
    revision: u64,
}

impl SubmoduleStateInner {
    /// 创建空初始状态。
    fn new() -> Self {
        Self {
            items: Vec::new(),
            summaries: HashMap::new(),
            revisions: HashMap::new(),
            superproject: None,
            is_loaded: false,
            selected_path: None,
            generation: 0,
            active_cancel: None,
            revision: 0,
        }
    }
}

/// 子模块清单、详情概况与父仓库位置无头状态机引擎。
pub struct SubmoduleStateEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<SubmoduleStateInner>,

    /// 可选轻量标量事件回调。
    event_sink: Option<ExtensionStateEventSink>,
}

impl Default for SubmoduleStateEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SubmoduleStateEngine {
    /// 创建独立的子模块无头状态机。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SubmoduleStateInner::new()),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件回调的子模块无头状态机。
    pub fn with_event_sink(event_sink: ExtensionStateEventSink) -> Self {
        Self {
            inner: Mutex::new(SubmoduleStateInner::new()),
            event_sink: Some(event_sink),
        }
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner
            .lock()
            .expect("submodule engine lock poisoned")
            .generation
            == generation
    }

    /// 返回当前全部子模块拷贝。
    pub fn items(&self) -> Vec<Submodule> {
        self.inner
            .lock()
            .expect("submodule engine lock poisoned")
            .items
            .clone()
    }

    /// 返回当前已检出子模块工作区概况映射拷贝。
    pub fn summaries(&self) -> HashMap<String, SubmoduleSummary> {
        self.inner
            .lock()
            .expect("submodule engine lock poisoned")
            .summaries
            .clone()
    }

    /// 返回当前已检出子模块可检出版本映射拷贝。
    pub fn revisions(&self) -> HashMap<String, Vec<SubmoduleRevision>> {
        self.inner
            .lock()
            .expect("submodule engine lock poisoned")
            .revisions
            .clone()
    }

    /// 返回当前详情里选中的子模块（不存在时为 `None`）。
    pub fn selected(&self) -> Option<Submodule> {
        let guard = self.inner.lock().expect("submodule engine lock poisoned");
        let target = guard.selected_path.as_deref()?;

        guard.items.iter().find(|item| item.path == target).cloned()
    }

    /// 返回已初始化、写入前后用于比对指针的子模块列表。
    pub fn initialized(&self) -> Vec<Submodule> {
        self.inner
            .lock()
            .expect("submodule engine lock poisoned")
            .items
            .iter()
            .filter(|item| item.is_initialized())
            .cloned()
            .collect()
    }

    /// 更新当前选中的子模块路径，返回是否发生变化。
    pub fn set_selected_path(&self, path: Option<String>) -> bool {
        let mut guard = self.inner.lock().expect("submodule engine lock poisoned");

        if guard.selected_path == path {
            return false;
        }

        guard.selected_path = path;
        true
    }

    /// 返回子模块状态只读标量快照。
    pub fn snapshot(&self) -> SubmoduleStateSnapshot {
        let guard = self.inner.lock().expect("submodule engine lock poisoned");

        SubmoduleStateSnapshot {
            is_loaded: guard.is_loaded,
            selected_path: guard.selected_path.clone(),
            superproject: guard.superproject.clone(),
            item_count: guard.items.len(),
            generation: guard.generation,
            revision: guard.revision,
        }
    }

    /// 发起一次子模块清单与概况刷新；具备单飞守卫，若已有读取在进行中则返回 `None`。
    pub fn begin_refresh(&self) -> Option<SubmoduleRefreshTicket> {
        let mut guard = self.inner.lock().expect("submodule engine lock poisoned");

        if guard.active_cancel.is_some() {
            return None;
        }

        let cancel = Arc::new(CancelToken::new());
        guard.active_cancel = Some(Arc::clone(&cancel));

        Some(SubmoduleRefreshTicket {
            generation: guard.generation,
            cancel,
        })
    }

    /// 在 Tokio 后台并发读取子模块清单、父仓库与全部已检出子模块概况，不持锁修改状态机。
    pub async fn prepare_refresh_read(
        &self,
        runner: &GitRunner,
        ticket: &SubmoduleRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedSubmoduleRefresh, HistoryError> {
        let (items, superproject, summaries, revisions) = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            load_all_submodules(runner, &ticket.cancel),
        )
        .await
        .map_err(map_submodule_error)?;

        Ok(PreparedSubmoduleRefresh {
            items,
            superproject,
            summaries,
            revisions,
        })
    }

    /// 在主线程同步提交子模块清单与概况刷新结果。
    pub fn commit_refresh_read(
        &self,
        ticket: &SubmoduleRefreshTicket,
        prepared: &PreparedSubmoduleRefresh,
        cancelled: bool,
    ) -> SubmoduleRefreshOutcome {
        let (revision, count, outcome) = {
            let mut guard = self.inner.lock().expect("submodule engine lock poisoned");

            if guard
                .active_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.active_cancel = None;
            }

            if guard.generation != ticket.generation || ticket.cancel.is_cancelled() || cancelled {
                return SubmoduleRefreshOutcome::stale();
            }

            guard.is_loaded = true;
            guard.items = prepared.items.clone();
            guard.summaries = prepared.summaries.clone();
            guard.revisions = prepared.revisions.clone();
            guard.superproject = prepared.superproject.clone();
            guard.revision = guard.revision.saturating_add(1);

            let outcome = SubmoduleRefreshOutcome {
                applied: true,
                items: prepared.items.clone(),
                summaries: prepared.summaries.clone(),
                revisions: prepared.revisions.clone(),
                superproject: prepared.superproject.clone(),
            };

            (guard.revision, guard.items.len(), outcome)
        };

        self.emit(revision, count);
        outcome
    }

    /// 在主线程同步处理子模块刷新失败或取消；返回是否仍归属当前代次。
    pub fn fail_refresh_read(&self, ticket: &SubmoduleRefreshTicket, cancelled: bool) -> bool {
        let (revision, count) = {
            let mut guard = self.inner.lock().expect("submodule engine lock poisoned");

            if guard
                .active_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.active_cancel = None;
            }

            if guard.generation != ticket.generation || cancelled || ticket.cancel.is_cancelled() {
                return false;
            }

            guard.is_loaded = true;
            guard.revision = guard.revision.saturating_add(1);
            (guard.revision, guard.items.len())
        };

        self.emit(revision, count);
        true
    }

    /// 异步并发读取清单、父仓库位置与全部已检出子模块的概况及版本，校验代次后原子提交状态。
    pub async fn execute_refresh(
        &self,
        runner: &GitRunner,
        ticket: &SubmoduleRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<SubmoduleRefreshOutcome, HistoryError> {
        match self
            .prepare_refresh_read(runner, ticket, outer_cancel)
            .await
        {
            Ok(prepared) => {
                Ok(self.commit_refresh_read(ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let is_cancelled = ticket.cancel.is_cancelled() || outer_cancel.is_cancelled();
                let still_valid = self.fail_refresh_read(ticket, is_cancelled);

                if !still_valid || is_cancelled {
                    return Ok(SubmoduleRefreshOutcome::stale());
                }

                Err(err)
            }
        }
    }

    /// 写入前取消在途读取并递增代次，避免旧清单覆盖新快照。
    pub fn suspend(&self) {
        let cancel = {
            let mut guard = self.inner.lock().expect("submodule engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.active_cancel.take()
        };

        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    /// 关闭仓库时清除全部子模块快照与选区。
    pub fn close(&self) {
        let (cancel, revision) = {
            let mut guard = self.inner.lock().expect("submodule engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            let cancel = guard.active_cancel.take();

            guard.items.clear();
            guard.summaries.clear();
            guard.revisions.clear();
            guard.superproject = None;
            guard.is_loaded = false;
            guard.selected_path = None;
            guard.revision = guard.revision.saturating_add(1);

            (cancel, guard.revision)
        };

        if let Some(cancel) = cancel {
            cancel.cancel();
        }

        self.emit(revision, 0);
    }

    /// 发布轻量标量更新事件。
    fn emit(&self, revision: u64, count: usize) {
        if let Some(sink) = &self.event_sink {
            sink(revision, count);
        }
    }
}

/// 并发读取子模块清单与父仓库位置，随后为所有已检出子模块并发查询概况与可检出版本。
async fn load_all_submodules(
    runner: &GitRunner,
    cancel: &Arc<CancelToken>,
) -> Result<
    (
        Vec<Submodule>,
        Option<String>,
        HashMap<String, SubmoduleSummary>,
        HashMap<String, Vec<SubmoduleRevision>>,
    ),
    SubmoduleServiceError,
> {
    let (listed_res, parent_res) = tokio::join!(
        submodules::list(runner, (**cancel).clone()),
        submodules::superproject(runner, (**cancel).clone()),
    );

    let items = listed_res?;
    let superproject = parent_res.ok().flatten();

    let mut join_set = JoinSet::new();

    for sub in items
        .iter()
        .filter(|sub| sub.is_valid() && sub.is_populated())
    {
        let sub_runner = runner.clone();
        let sub_cancel = Arc::clone(cancel);
        let path = sub.path.clone();
        let state = sub.state;
        let pointer = sub.pointer.clone();
        let checked_out = sub.checked_out.clone();

        join_set.spawn(async move {
            let (summary_res, revisions_res) = tokio::join!(
                submodules::summary(
                    &sub_runner,
                    &path,
                    state,
                    pointer.as_deref(),
                    (*sub_cancel).clone(),
                ),
                submodules::revisions(
                    &sub_runner,
                    &path,
                    checked_out.as_deref(),
                    (*sub_cancel).clone(),
                ),
            );

            (path, summary_res.ok(), revisions_res.ok())
        });
    }

    let mut summaries = HashMap::new();
    let mut revisions = HashMap::new();

    while let Some(joined) = join_set.join_next().await {
        let Ok((path, summary, revs)) = joined else {
            continue;
        };

        if let Some(summary) = summary {
            summaries.insert(path.clone(), summary);
        }

        if let Some(revs) = revs {
            revisions.insert(path, revs);
        }
    }

    Ok((items, superproject, summaries, revisions))
}

/// 将 `SubmoduleServiceError` 映射为供状态机与 FFI 传输的 `HistoryError`。
fn map_submodule_error(error: SubmoduleServiceError) -> HistoryError {
    match error {
        SubmoduleServiceError::MalformedOutput(command) => HistoryError::MalformedOutput(command),

        SubmoduleServiceError::Execution(GitExecutionError::Git(git)) => HistoryError::Git(git),

        SubmoduleServiceError::Execution(GitExecutionError::Ssh(ssh)) => HistoryError::Ssh(ssh),

        SubmoduleServiceError::File(RepositoryFileError::Execution(GitExecutionError::Git(
            git,
        ))) => HistoryError::Git(git),

        SubmoduleServiceError::File(RepositoryFileError::Execution(GitExecutionError::Ssh(
            ssh,
        ))) => HistoryError::Ssh(ssh),

        other => HistoryError::MalformedOutput(other.to_string()),
    }
}
