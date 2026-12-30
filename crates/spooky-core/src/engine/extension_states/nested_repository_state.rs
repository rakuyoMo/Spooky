//! 工作区内嵌套 Git 仓库清单、详情选区与单飞刷新无头状态机。

#![allow(clippy::result_large_err)]

use std::sync::{Arc, Mutex};

use crate::files::RepositoryFileError;
use crate::git::{GitCommandResult, GitError, GitErrorKind, GitExecutionError, GitRunner};
use crate::history::HistoryError;
use crate::references::ReferenceError;
use crate::repository::{NestedRepository, NestedRepositoryError, list_nested_repositories};
use crate::runtime::CancelToken;

use super::super::history_suggestions::await_with_outer_cancel;
use super::ExtensionStateEventSink;

/// 嵌套 Git 仓库清单刷新票据。
#[derive(Debug, Clone)]
pub struct NestedRepositoryRefreshTicket {
    /// 发起请求时的引擎代次。
    pub generation: u64,

    /// 本次读取专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 嵌套 Git 仓库清单刷新结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedRepositoryRefreshOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 按相对路径自然升序排列的最新嵌套仓库列表。
    pub items: Vec<NestedRepository>,
}

impl NestedRepositoryRefreshOutcome {
    /// 构造被过期代次或取消拦截的空结果。
    fn stale() -> Self {
        Self {
            applied: false,
            items: Vec::new(),
        }
    }
}

/// 在 Tokio 后台读取完成的嵌套仓库清单准备结果。
#[derive(Debug, Clone)]
pub struct PreparedNestedRepositoryRefresh {
    /// 读取到的嵌套仓库列表。
    pub items: Vec<NestedRepository>,

    /// 本次准备结果绑定的刷新票据取消令牌。
    cancel: Arc<CancelToken>,
}

/// 嵌套仓库状态只读标量快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedRepositoryStateSnapshot {
    /// 第一次清单读取是否已完成。
    pub is_loaded: bool,

    /// 详情里选中的嵌套仓库相对路径。
    pub selected_path: Option<String>,

    /// 当前嵌套仓库条数。
    pub item_count: usize,

    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,
}

/// `NestedRepositoryStateEngine` 受互斥锁保护的内部状态。
struct NestedRepositoryStateInner {
    /// 最近一次读取的全部嵌套仓库列表（按相对路径自然升序）。
    items: Vec<NestedRepository>,

    /// 第一次读取是否已完成。
    is_loaded: bool,

    /// 详情中选中的嵌套仓库相对路径。
    selected_path: Option<String>,

    /// 请求代数，写入或关闭后递增。
    generation: u64,

    /// 当前在途刷新取消令牌（兼作单飞守卫）。
    active_cancel: Option<Arc<CancelToken>>,

    /// 单调递增的状态修订号。
    revision: u64,
}

impl NestedRepositoryStateInner {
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

    /// 核验票据与可选准备结果是否归属当前在途单飞刷新并释放占位；仅在代次有效且未取消时返回 `true`。
    fn try_consume_active_refresh(
        &mut self,
        ticket: &NestedRepositoryRefreshTicket,
        prepared: Option<&PreparedNestedRepositoryRefresh>,
        cancelled: bool,
    ) -> bool {
        if let Some(prepared) = prepared
            && !Arc::ptr_eq(&prepared.cancel, &ticket.cancel)
        {
            return false;
        }

        let is_active = self
            .active_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel));

        if !is_active {
            return false;
        }

        // 票据归属当前在途刷新时先释放单飞占位，避免因取消或过期拦截导致引擎锁死。
        self.active_cancel = None;

        self.generation == ticket.generation && !cancelled && !ticket.cancel.is_cancelled()
    }
}

/// 一个仓库窗口的嵌套 Git 仓库清单无头状态机引擎。
pub struct NestedRepositoryStateEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<NestedRepositoryStateInner>,

    /// 可选轻量标量事件回调。
    event_sink: Option<ExtensionStateEventSink>,
}

impl Default for NestedRepositoryStateEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl NestedRepositoryStateEngine {
    /// 创建独立的嵌套仓库无头状态机。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(NestedRepositoryStateInner::new()),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件回调的嵌套仓库无头状态机。
    pub fn with_event_sink(event_sink: ExtensionStateEventSink) -> Self {
        Self {
            inner: Mutex::new(NestedRepositoryStateInner::new()),
            event_sink: Some(event_sink),
        }
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner
            .lock()
            .expect("nested repository engine lock poisoned")
            .generation
            == generation
    }

    /// 返回当前全部嵌套仓库拷贝。
    pub fn items(&self) -> Vec<NestedRepository> {
        self.inner
            .lock()
            .expect("nested repository engine lock poisoned")
            .items
            .clone()
    }

    /// 返回当前详情里选中的嵌套仓库（不存在时为 `None`）。
    pub fn selected(&self) -> Option<NestedRepository> {
        let guard = self
            .inner
            .lock()
            .expect("nested repository engine lock poisoned");
        let target = guard.selected_path.as_deref()?;

        guard
            .items
            .iter()
            .find(|item| item.relative_path == target)
            .cloned()
    }

    /// 更新当前选中的嵌套仓库相对路径，返回是否发生变化。
    pub fn set_selected_path(&self, path: Option<String>) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("nested repository engine lock poisoned");

        if guard.selected_path == path {
            return false;
        }

        guard.selected_path = path;
        true
    }

    /// 返回嵌套仓库状态只读标量快照。
    pub fn snapshot(&self) -> NestedRepositoryStateSnapshot {
        let guard = self
            .inner
            .lock()
            .expect("nested repository engine lock poisoned");

        NestedRepositoryStateSnapshot {
            is_loaded: guard.is_loaded,
            selected_path: guard.selected_path.clone(),
            item_count: guard.items.len(),
            generation: guard.generation,
            revision: guard.revision,
        }
    }

    /// 发起一次嵌套仓库清单刷新；具备单飞守卫，若已有读取在进行中则返回 `None`。
    pub fn begin_refresh(&self) -> Option<NestedRepositoryRefreshTicket> {
        let mut guard = self
            .inner
            .lock()
            .expect("nested repository engine lock poisoned");

        if guard.active_cancel.is_some() {
            return None;
        }

        let cancel = Arc::new(CancelToken::new());
        guard.active_cancel = Some(Arc::clone(&cancel));

        Some(NestedRepositoryRefreshTicket {
            generation: guard.generation,
            cancel,
        })
    }

    /// 在 Tokio 后台读取嵌套仓库清单，不持锁修改状态机。
    pub async fn prepare_refresh_read(
        &self,
        runner: &GitRunner,
        ticket: &NestedRepositoryRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedNestedRepositoryRefresh, HistoryError> {
        let items = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            list_nested_repositories(runner, (*ticket.cancel).clone()),
        )
        .await
        .map_err(map_nested_repository_error)?;

        Ok(PreparedNestedRepositoryRefresh {
            items,
            cancel: Arc::clone(&ticket.cancel),
        })
    }

    /// 在主线程同步提交嵌套仓库清单刷新结果。
    pub fn commit_refresh_read(
        &self,
        ticket: &NestedRepositoryRefreshTicket,
        prepared: &PreparedNestedRepositoryRefresh,
        cancelled: bool,
    ) -> NestedRepositoryRefreshOutcome {
        let (revision, count, outcome) = {
            let mut guard = self
                .inner
                .lock()
                .expect("nested repository engine lock poisoned");

            if !guard.try_consume_active_refresh(ticket, Some(prepared), cancelled) {
                return NestedRepositoryRefreshOutcome::stale();
            }

            guard.is_loaded = true;
            guard.items = prepared.items.clone();
            guard.revision = guard.revision.saturating_add(1);

            let outcome = NestedRepositoryRefreshOutcome {
                applied: true,
                items: prepared.items.clone(),
            };

            (guard.revision, guard.items.len(), outcome)
        };

        self.emit(revision, count);
        outcome
    }

    /// 在主线程同步处理嵌套仓库刷新失败或取消；返回是否仍归属当前代次。
    pub fn fail_refresh_read(
        &self,
        ticket: &NestedRepositoryRefreshTicket,
        cancelled: bool,
    ) -> bool {
        let (revision, count) = {
            let mut guard = self
                .inner
                .lock()
                .expect("nested repository engine lock poisoned");

            if !guard.try_consume_active_refresh(ticket, None, cancelled) {
                return false;
            }

            guard.is_loaded = true;
            guard.revision = guard.revision.saturating_add(1);
            (guard.revision, guard.items.len())
        };

        self.emit(revision, count);
        true
    }

    /// 异步执行嵌套仓库清单读取，校验代次后原子提交状态。
    pub async fn execute_refresh(
        &self,
        runner: &GitRunner,
        ticket: &NestedRepositoryRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<NestedRepositoryRefreshOutcome, HistoryError> {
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
                    return Ok(NestedRepositoryRefreshOutcome::stale());
                }

                Err(err)
            }
        }
    }

    /// 写入前取消在途读取并递增代次，避免旧清单覆盖新快照。
    pub fn suspend(&self) {
        let cancel = {
            let mut guard = self
                .inner
                .lock()
                .expect("nested repository engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.active_cancel.take()
        };

        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    /// 关闭仓库时清除全部嵌套仓库快照与选区。
    pub fn close(&self) {
        let (cancel, revision) = {
            let mut guard = self
                .inner
                .lock()
                .expect("nested repository engine lock poisoned");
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

/// 将 `NestedRepositoryError` 映射为供状态机与 FFI 传输的 `HistoryError`。
fn map_nested_repository_error(error: NestedRepositoryError) -> HistoryError {
    match error {
        NestedRepositoryError::MalformedOutput(context) => HistoryError::MalformedOutput(context),

        NestedRepositoryError::Execution(GitExecutionError::Git(git)) => HistoryError::Git(git),

        NestedRepositoryError::Execution(GitExecutionError::Ssh(ssh)) => HistoryError::Ssh(ssh),

        NestedRepositoryError::Reference(ReferenceError::Git(git)) => HistoryError::Git(git),

        NestedRepositoryError::Reference(ReferenceError::Ssh(ssh)) => HistoryError::Ssh(ssh),

        NestedRepositoryError::Reference(ReferenceError::File(RepositoryFileError::Execution(
            GitExecutionError::Git(git),
        ))) => HistoryError::Git(git),

        NestedRepositoryError::Reference(ReferenceError::File(RepositoryFileError::Execution(
            GitExecutionError::Ssh(ssh),
        ))) => HistoryError::Ssh(ssh),

        NestedRepositoryError::Reference(ReferenceError::MalformedOutput(context)) => {
            HistoryError::MalformedOutput(context)
        }

        NestedRepositoryError::Reference(other) => HistoryError::MalformedOutput(other.to_string()),

        NestedRepositoryError::Io(message) => HistoryError::Git(GitError {
            result: GitCommandResult::new(
                vec!["nested-repositories".to_owned()],
                Vec::new(),
                Vec::new(),
                None,
                false,
            ),
            kind: GitErrorKind::ProcessIoFailed,
            diagnostic: Some(message),
        }),
    }
}
