//! 仓库工作树清单过滤、分支工作树映射与单飞刷新无头状态机。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::git::GitRunner;
use crate::references::ReferenceError;
use crate::references::worktrees::{self, Worktree};
use crate::runtime::CancelToken;

use super::super::bookmarks::BookmarkWorktreesEngine;
use super::super::history_suggestions::await_with_outer_cancel;
use super::ExtensionStateEventSink;

/// 工作树清单刷新票据。
#[derive(Debug, Clone)]
pub struct WorktreeRefreshTicket {
    /// 发起请求时的引擎代次。
    pub generation: u64,

    /// 本次读取专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 工作树清单刷新结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeRefreshOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 最新读取到的全部工作树列表（首项通常为主工作树）。
    pub items: Vec<Worktree>,
}

impl WorktreeRefreshOutcome {
    /// 构造被过期代次或取消拦截的空结果。
    fn stale() -> Self {
        Self {
            applied: false,
            items: Vec::new(),
        }
    }
}

/// 在 Tokio 后台读取完成的工作树清单准备结果。
#[derive(Debug, Clone)]
pub struct PreparedWorktreeRefresh {
    /// 读取到的工作树列表。
    pub items: Vec<Worktree>,
}

/// 工作树状态只读标量快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeStateSnapshot {
    /// 第一次清单读取是否已完成。
    pub is_loaded: bool,

    /// 工作树详情中选中的工作树路径。
    pub selected_path: Option<String>,

    /// 当前全部工作树条数。
    pub item_count: usize,

    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,
}

/// `WorktreeStateEngine` 受互斥锁保护的内部状态。
struct WorktreeStateInner {
    /// 最近一次读取的全部工作树列表。
    items: Vec<Worktree>,

    /// 第一次读取是否已完成。
    is_loaded: bool,

    /// 详情里显示的工作树路径。
    selected_path: Option<String>,

    /// 请求代数，写入或关闭后递增。
    generation: u64,

    /// 当前在途刷新取消令牌（兼作单飞守卫）。
    active_cancel: Option<Arc<CancelToken>>,

    /// 单调递增的状态修订号。
    revision: u64,
}

impl WorktreeStateInner {
    /// 创建空初始状态。
    fn new() -> Self {
        Self {
            items: Vec::new(),
            is_loaded: false,
            selected_path: None,
            generation: 0,
            active_cancel: None,
            revision: 0,
        }
    }
}

/// 一个仓库窗口的工作树清单无头状态机引擎。
pub struct WorktreeStateEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<WorktreeStateInner>,

    /// 可选轻量标量事件回调。
    event_sink: Option<ExtensionStateEventSink>,
}

impl Default for WorktreeStateEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WorktreeStateEngine {
    /// 创建独立的工作树无头状态机。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(WorktreeStateInner::new()),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件回调的工作树无头状态机。
    pub fn with_event_sink(event_sink: ExtensionStateEventSink) -> Self {
        Self {
            inner: Mutex::new(WorktreeStateInner::new()),
            event_sink: Some(event_sink),
        }
    }

    /// 过滤当前仓库之外的非裸工作树并按末段目录名自然升序排列（复用书签工作树引擎单一事实源）。
    pub fn others_of(items: &[Worktree]) -> Vec<Worktree> {
        BookmarkWorktreesEngine::others_of(items)
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner
            .lock()
            .expect("worktree engine lock poisoned")
            .generation
            == generation
    }

    /// 返回当前全部工作树拷贝。
    pub fn items(&self) -> Vec<Worktree> {
        self.inner
            .lock()
            .expect("worktree engine lock poisoned")
            .items
            .clone()
    }

    /// 返回除本窗口仓库之外的非裸工作树（按名称自然升序）。
    pub fn others(&self) -> Vec<Worktree> {
        let guard = self.inner.lock().expect("worktree engine lock poisoned");
        Self::others_of(&guard.items)
    }

    /// 返回当前详情里选中的工作树（不存在时为 `None`）。
    pub fn selected(&self) -> Option<Worktree> {
        let guard = self.inner.lock().expect("worktree engine lock poisoned");
        let target = guard.selected_path.as_deref()?;

        guard.items.iter().find(|item| item.path == target).cloned()
    }

    /// 返回在别的工作树里检出的分支映射（完整分支引用名 -> 对应工作树，重复分支名保留首个）。
    pub fn branch_worktrees(&self) -> HashMap<String, Worktree> {
        let others = self.others();
        let mut map = HashMap::new();

        for worktree in others {
            if let Some(branch) = &worktree.branch {
                map.entry(branch.clone()).or_insert(worktree);
            }
        }

        map
    }

    /// 更新当前选中的工作树路径，返回是否发生变化。
    pub fn set_selected_path(&self, path: Option<String>) -> bool {
        let mut guard = self.inner.lock().expect("worktree engine lock poisoned");

        if guard.selected_path == path {
            return false;
        }

        guard.selected_path = path;
        true
    }

    /// 返回工作树状态只读标量快照。
    pub fn snapshot(&self) -> WorktreeStateSnapshot {
        let guard = self.inner.lock().expect("worktree engine lock poisoned");

        WorktreeStateSnapshot {
            is_loaded: guard.is_loaded,
            selected_path: guard.selected_path.clone(),
            item_count: guard.items.len(),
            generation: guard.generation,
            revision: guard.revision,
        }
    }

    /// 发起一次工作树清单刷新；具备单飞守卫，若已有读取在进行中则返回 `None`。
    pub fn begin_refresh(&self) -> Option<WorktreeRefreshTicket> {
        let mut guard = self.inner.lock().expect("worktree engine lock poisoned");

        if guard.active_cancel.is_some() {
            return None;
        }

        let cancel = Arc::new(CancelToken::new());
        guard.active_cancel = Some(Arc::clone(&cancel));

        Some(WorktreeRefreshTicket {
            generation: guard.generation,
            cancel,
        })
    }

    /// 在 Tokio 后台读取工作树清单，不持锁修改状态机。
    pub async fn prepare_refresh_read(
        &self,
        runner: &GitRunner,
        ticket: &WorktreeRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedWorktreeRefresh, ReferenceError> {
        let items = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            worktrees::list(runner, (*ticket.cancel).clone()),
        )
        .await?;

        Ok(PreparedWorktreeRefresh { items })
    }

    /// 在主线程同步提交工作树清单刷新结果。
    pub fn commit_refresh_read(
        &self,
        ticket: &WorktreeRefreshTicket,
        prepared: &PreparedWorktreeRefresh,
        cancelled: bool,
    ) -> WorktreeRefreshOutcome {
        let (revision, count, outcome) = {
            let mut guard = self.inner.lock().expect("worktree engine lock poisoned");

            if guard
                .active_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.active_cancel = None;
            }

            if guard.generation != ticket.generation || ticket.cancel.is_cancelled() || cancelled {
                return WorktreeRefreshOutcome::stale();
            }

            guard.is_loaded = true;
            guard.items = prepared.items.clone();
            guard.revision = guard.revision.saturating_add(1);

            let outcome = WorktreeRefreshOutcome {
                applied: true,
                items: prepared.items.clone(),
            };

            (guard.revision, guard.items.len(), outcome)
        };

        self.emit(revision, count);
        outcome
    }

    /// 在主线程同步处理工作树刷新失败或取消；返回是否仍归属当前代次。
    pub fn fail_refresh_read(&self, ticket: &WorktreeRefreshTicket, cancelled: bool) -> bool {
        let (revision, count) = {
            let mut guard = self.inner.lock().expect("worktree engine lock poisoned");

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

    /// 异步执行工作树清单读取，校验代次后原子提交状态。
    pub async fn execute_refresh(
        &self,
        runner: &GitRunner,
        ticket: &WorktreeRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<WorktreeRefreshOutcome, ReferenceError> {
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
                    return Ok(WorktreeRefreshOutcome::stale());
                }

                Err(err)
            }
        }
    }

    /// 写入前取消在途读取并递增代次，避免旧清单覆盖新快照。
    pub fn suspend(&self) {
        let cancel = {
            let mut guard = self.inner.lock().expect("worktree engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.active_cancel.take()
        };

        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    /// 关闭仓库时清除全部工作树快照与选区。
    pub fn close(&self) {
        let (cancel, revision) = {
            let mut guard = self.inner.lock().expect("worktree engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            let cancel = guard.active_cancel.take();

            guard.items.clear();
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

/// 过滤当前仓库之外的非裸工作树并按名称自然升序排列。
pub fn worktrees_others_of(items: &[Worktree]) -> Vec<Worktree> {
    WorktreeStateEngine::others_of(items)
}
