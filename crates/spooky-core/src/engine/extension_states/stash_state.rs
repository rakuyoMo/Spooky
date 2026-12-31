//! 储藏列表、多序号选择迁移与储藏详情 / 补丁无头状态机。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::git::{GitError, GitExecutionError, GitRunner};
use crate::history::{
    CommitDiffRaw, DiffOptions, HistoryCommit, HistoryError, MergeDiffMode, RepositoryHistory,
};
use crate::rewrite::{self, RewriteError};
use crate::runtime::CancelToken;
use crate::stash::{self, StashEntry, StashError, StashFileChange};

use super::super::history_state::HISTORY_AUTO_EXPAND_KEY;
use super::super::history_suggestions::{
    await_with_outer_cancel, contains_case_and_diacritic_insensitive,
};
use super::super::ports::PersistencePort;
use super::super::settings::EngineSettings;
use super::ExtensionStateEventSink;

/// 储藏列表中的唯一选择标识：同时包含当前列表序号与提交哈希，支持同一哈希重复出现。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StashSelectionId {
    /// `stash@{N}` 中的 N，从 0 开始。
    pub index: usize,

    /// 储藏提交的完整哈希。
    pub id: String,
}

impl StashSelectionId {
    /// 创建储藏选择标识。
    pub fn new(index: usize, id: impl Into<String>) -> Self {
        Self {
            index,
            id: id.into(),
        }
    }

    /// 从储藏条目构造对应的选择标识。
    pub fn from_entry(entry: &StashEntry) -> Self {
        Self {
            index: entry.index,
            id: entry.id.clone(),
        }
    }
}

/// 储藏列表刷新票据。
#[derive(Debug, Clone)]
pub struct StashRefreshTicket {
    /// 发起请求时的引擎代次。
    pub generation: u64,

    /// 本次读取专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 储藏列表刷新结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashRefreshOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 最新储藏条目列表。
    pub entries: Vec<StashEntry>,

    /// 迁移后的选中项列表。
    pub selected_ids: Vec<StashSelectionId>,

    /// 选中项集合是否相对刷新前发生实质变化。
    pub selection_changed: bool,
}

impl StashRefreshOutcome {
    /// 构造被过期代次或取消拦截的空结果。
    fn stale() -> Self {
        Self {
            applied: false,
            entries: Vec::new(),
            selected_ids: Vec::new(),
            selection_changed: false,
        }
    }
}

/// 储藏详情变更文件读取票据。
#[derive(Debug, Clone)]
pub struct StashChangesTicket {
    /// 发起请求时的引擎代次。
    pub generation: u64,

    /// 发起请求时的变更集子代次。
    pub change_generation: u64,

    /// 目标储藏的选择标识。
    pub selection_id: StashSelectionId,

    /// 目标储藏条目快照。
    pub stash: StashEntry,

    /// 本次读取专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 储藏详情变更文件读取结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashChangesOutcome {
    /// 结果是否被当前代次与选区采纳。
    pub applied: bool,

    /// 储藏提交的完整元信息。
    pub commit: Option<HistoryCommit>,

    /// 储藏包含的已跟踪与未跟踪文件变更列表。
    pub changes: Vec<StashFileChange>,

    /// 结算自动展开阈值后的已展开路径集合。
    pub expanded_paths: Vec<String>,

    /// 因满足自动展开阈值而需按需加载补丁的路径列表。
    pub auto_expand_paths: Vec<String>,
}

impl StashChangesOutcome {
    /// 构造被过期代次、选区切换或取消拦截的空结果。
    fn stale() -> Self {
        Self {
            applied: false,
            commit: None,
            changes: Vec::new(),
            expanded_paths: Vec::new(),
            auto_expand_paths: Vec::new(),
        }
    }
}

/// 储藏单文件补丁读取票据。
#[derive(Debug, Clone)]
pub struct StashDiffTicket {
    /// 发起请求时的引擎代次。
    pub generation: u64,

    /// 发起请求时的变更集子代次。
    pub change_generation: u64,

    /// 发起请求时的补丁子代次。
    pub diff_generation: u64,

    /// 单文件补丁请求序号，用于同路径升级替换时隔离迟到的旧票据。
    pub request_id: u64,

    /// 目标储藏的选择标识。
    pub selection_id: StashSelectionId,

    /// 目标文件的储藏变更记录。
    pub change: StashFileChange,

    /// 补丁显示选项。
    pub options: DiffOptions,

    /// 大 Diff 警告阈值（KiB）。
    pub warning_kilobytes: usize,

    /// 是否放行大 Diff。
    pub show_large: bool,

    /// 本次读取专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 储藏单文件补丁读取结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashDiffOutcome {
    /// 结果是否被当前代次与选区采纳。
    pub applied: bool,

    /// 目标文件路径。
    pub path: String,

    /// 读取到的补丁内容。
    pub diff: Option<CommitDiffRaw>,

    /// 本次读取结束后是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,
}

impl StashDiffOutcome {
    /// 构造被过期代次、选区切换或取消拦截的空结果。
    fn stale(path: String) -> Self {
        Self {
            applied: false,
            path,
            diff: None,
            loading_removed: false,
        }
    }
}

/// 储藏单文件补丁读取失败或取消的提交结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StashDiffFailOutcome {
    /// 是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,

    /// 是否应向界面报告错误（取消、过期或已被新请求取代时为 `false`）。
    pub should_report: bool,
}

/// 在 Tokio 后台读取完成的储藏列表准备结果。
#[derive(Debug, Clone)]
pub struct PreparedStashRefresh {
    /// 读取到的储藏条目列表。
    pub entries: Vec<StashEntry>,
}

/// 在 Tokio 后台读取完成的储藏详情变更集准备结果。
#[derive(Debug, Clone)]
pub struct PreparedStashChanges {
    /// 储藏提交元信息。
    pub commit: Option<HistoryCommit>,

    /// 储藏变更文件清单。
    pub files: Vec<StashFileChange>,
}

/// 在 Tokio 后台读取完成的储藏单文件补丁准备结果。
#[derive(Debug, Clone)]
pub struct PreparedStashDiff {
    /// 读取到的补丁内容。
    pub diff: CommitDiffRaw,
}

/// 储藏状态只读标量与轻量集合快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashStateSnapshot {
    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,

    /// 储藏条目数量。
    pub entry_count: usize,

    /// 首次列表读取是否已完成。
    pub is_loaded: bool,

    /// 是否正在读取储藏列表。
    pub is_loading: bool,

    /// 当前选中的储藏标识列表。
    pub selected_ids: Vec<StashSelectionId>,

    /// 当前单选储藏的提交元信息。
    pub commit: Option<HistoryCommit>,

    /// 当前单选储藏的变更文件列表。
    pub changes: Vec<StashFileChange>,

    /// 是否正在读取储藏变更文件。
    pub is_loading_changes: bool,

    /// 当前已展开的文件路径列表。
    pub expanded_paths: Vec<String>,

    /// 当前正在读取补丁的文件路径列表。
    pub loading_paths: Vec<String>,

    /// 当前变更集是否全部展开。
    pub all_items_expanded: bool,
}

/// `StashStateEngine` 受互斥锁保护的内部状态。
struct StashStateInner {
    /// 自动展开阈值与运行配置的持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 最近一次读取的储藏条目，最新的在前。
    entries: Vec<StashEntry>,

    /// 第一次列表读取是否已完成。
    is_loaded: bool,

    /// 列表是否正在读取。
    is_loading: bool,

    /// 当前选中的储藏标识列表（按集合语义去重）。
    selected_ids: Vec<StashSelectionId>,

    /// 单选储藏提交元信息。
    commit: Option<HistoryCommit>,

    /// 单选储藏的变更文件列表。
    changes: Vec<StashFileChange>,

    /// 是否正在读取变更文件。
    is_loading_changes: bool,

    /// 已展开的文件路径集合。
    expanded_paths: HashSet<String>,

    /// 已读取的单文件补丁映射。
    diffs: HashMap<String, CommitDiffRaw>,

    /// 正在读取补丁的文件路径集合。
    loading_paths: HashSet<String>,

    /// 总代次，写入或关闭后递增。
    generation: u64,

    /// 变更集子代次，切换选中或清空详情时递增。
    change_generation: u64,

    /// 补丁子代次，切换选中、清空详情或 `reload_diffs` 时递增。
    diff_generation: u64,

    /// 正在进行中的列表读取取消令牌。
    list_cancel: Option<Arc<CancelToken>>,

    /// 正在进行中的变更文件读取取消令牌。
    change_cancel: Option<Arc<CancelToken>>,

    /// 各文件正在进行中的补丁读取请求序号与取消令牌。
    diff_cancels: HashMap<String, (u64, Arc<CancelToken>)>,

    /// 单文件补丁请求单调递增序号，用于同路径升级替换时隔离迟到结果。
    diff_request_seq: u64,

    /// 单调递增的状态修订号。
    revision: u64,
}

impl StashStateInner {
    /// 创建空初始状态。
    fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            persistence,
            entries: Vec::new(),
            is_loaded: false,
            is_loading: false,
            selected_ids: Vec::new(),
            commit: None,
            changes: Vec::new(),
            is_loading_changes: false,
            expanded_paths: HashSet::new(),
            diffs: HashMap::new(),
            loading_paths: HashSet::new(),
            generation: 0,
            change_generation: 0,
            diff_generation: 0,
            list_cancel: None,
            change_cancel: None,
            diff_cancels: HashMap::new(),
            diff_request_seq: 0,
            revision: 0,
        }
    }
}

/// 储藏列表、选择迁移、变更集与补丁读取的无头状态机引擎。
pub struct StashStateEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<StashStateInner>,

    /// 可选轻量标量事件回调。
    event_sink: Option<ExtensionStateEventSink>,
}

impl StashStateEngine {
    /// 创建独立的储藏无头状态机。
    pub fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            inner: Mutex::new(StashStateInner::new(persistence)),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件回调的储藏无头状态机。
    pub fn with_event_sink(
        persistence: Arc<dyn PersistencePort>,
        event_sink: ExtensionStateEventSink,
    ) -> Self {
        Self {
            inner: Mutex::new(StashStateInner::new(persistence)),
            event_sink: Some(event_sink),
        }
    }

    /// 列表重读后的选择迁移：按提交哈希做保序 LCS 对齐并映射序号；全被删除时回退原位置，原无选中时选首条。
    pub fn selection_after_refresh(
        selected: &[StashSelectionId],
        previous: &[StashEntry],
        current: &[StashEntry],
    ) -> Vec<StashSelectionId> {
        stash_selection_after_refresh(selected, previous, current)
    }

    /// 更新自动展开阈值与运行配置的持久化端口。
    pub fn set_persistence(&self, persistence: Arc<dyn PersistencePort>) {
        let mut guard = self.inner.lock().expect("stash engine lock poisoned");
        guard.persistence = persistence;
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner
            .lock()
            .expect("stash engine lock poisoned")
            .generation
            == generation
    }

    /// 返回当前储藏条目列表拷贝。
    pub fn entries(&self) -> Vec<StashEntry> {
        self.inner
            .lock()
            .expect("stash engine lock poisoned")
            .entries
            .clone()
    }

    /// 按说明过滤储藏列表，大小写与变音符号不敏感；空白查询返回全部条目。
    pub fn filtered(&self, text: &str) -> Vec<StashEntry> {
        let guard = self.inner.lock().expect("stash engine lock poisoned");
        let query = text.trim();

        if query.is_empty() {
            return guard.entries.clone();
        }

        guard
            .entries
            .iter()
            .filter(|entry| {
                let message = entry.message();
                let title = message.as_deref().unwrap_or(&entry.subject);
                contains_case_and_diacritic_insensitive(title, query)
            })
            .cloned()
            .collect()
    }

    /// 返回当前单选的储藏条目（多选或未选时返回 `None`）。
    pub fn selected_stash(&self) -> Option<StashEntry> {
        let guard = self.inner.lock().expect("stash engine lock poisoned");
        selected_stash_locked(&guard).cloned()
    }

    /// 返回当前选中的全部储藏条目（按列表顺序）。
    pub fn selected_stashes(&self) -> Vec<StashEntry> {
        let guard = self.inner.lock().expect("stash engine lock poisoned");
        let selected: HashSet<&StashSelectionId> = guard.selected_ids.iter().collect();

        guard
            .entries
            .iter()
            .filter(|entry| selected.contains(&StashSelectionId::from_entry(entry)))
            .cloned()
            .collect()
    }

    /// 判断当前变更集的所有文件是否均处于展开状态。
    pub fn all_items_expanded(&self) -> bool {
        let guard = self.inner.lock().expect("stash engine lock poisoned");

        !guard.changes.is_empty()
            && guard
                .changes
                .iter()
                .all(|change| guard.expanded_paths.contains(&change.file.path))
    }

    /// 返回指定路径已缓存的补丁（若有）。
    pub fn cached_diff(&self, path: &str) -> Option<CommitDiffRaw> {
        self.inner
            .lock()
            .expect("stash engine lock poisoned")
            .diffs
            .get(path)
            .cloned()
    }

    /// 返回指定路径对应的储藏变更记录，供构造只读补丁来源使用。
    pub fn diff_descriptor(&self, path: &str) -> Option<StashFileChange> {
        self.inner
            .lock()
            .expect("stash engine lock poisoned")
            .changes
            .iter()
            .find(|change| change.file.path == path)
            .cloned()
    }

    /// 返回储藏状态只读标量与轻量集合快照。
    pub fn snapshot(&self) -> StashStateSnapshot {
        let guard = self.inner.lock().expect("stash engine lock poisoned");

        let all_items_expanded = !guard.changes.is_empty()
            && guard
                .changes
                .iter()
                .all(|change| guard.expanded_paths.contains(&change.file.path));

        StashStateSnapshot {
            generation: guard.generation,
            revision: guard.revision,
            entry_count: guard.entries.len(),
            is_loaded: guard.is_loaded,
            is_loading: guard.is_loading,
            selected_ids: guard.selected_ids.clone(),
            commit: guard.commit.clone(),
            changes: guard.changes.clone(),
            is_loading_changes: guard.is_loading_changes,
            expanded_paths: guard.expanded_paths.iter().cloned().collect(),
            loading_paths: guard.loading_paths.iter().cloned().collect(),
            all_items_expanded,
        }
    }

    /// 更新当前选中的储藏标识集合；集合发生变化时清理旧详情与在途读取并返回 `true`。
    pub fn set_selected_ids(&self, ids: Vec<StashSelectionId>) -> bool {
        let deduped = dedup_selection_ids(ids);

        let (changed, cancels) = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");
            let current_set: HashSet<&StashSelectionId> = guard.selected_ids.iter().collect();
            let next_set: HashSet<&StashSelectionId> = deduped.iter().collect();

            if current_set == next_set {
                return false;
            }

            guard.selected_ids = deduped;
            let cancels = clear_stash_details_locked(&mut guard);
            (true, cancels)
        };

        cancel_tokens(cancels);
        changed
    }

    /// 更新已展开的文件路径集合。
    pub fn set_expanded_paths(&self, paths: HashSet<String>) {
        let mut guard = self.inner.lock().expect("stash engine lock poisoned");
        guard.expanded_paths = paths;
    }

    /// 全部展开或收起当前储藏变更集，返回最新已展开路径与需加载补丁的路径列表。
    pub fn expand_all(&self, expanded: bool) -> (Vec<String>, Vec<String>) {
        let mut guard = self.inner.lock().expect("stash engine lock poisoned");

        if expanded {
            let paths: Vec<String> = guard
                .changes
                .iter()
                .map(|change| change.file.path.clone())
                .collect();
            guard.expanded_paths = paths.iter().cloned().collect();
            let expanded_paths = guard.expanded_paths.iter().cloned().collect();
            (expanded_paths, paths)
        } else {
            guard.expanded_paths.clear();
            (Vec::new(), Vec::new())
        }
    }

    /// 发起一次储藏列表刷新；具备单飞守卫，若已有读取在进行中则返回 `None`。
    pub fn begin_refresh(&self) -> Option<StashRefreshTicket> {
        let mut guard = self.inner.lock().expect("stash engine lock poisoned");

        if guard.list_cancel.is_some() {
            return None;
        }

        let cancel = Arc::new(CancelToken::new());
        guard.list_cancel = Some(Arc::clone(&cancel));
        guard.is_loading = true;

        Some(StashRefreshTicket {
            generation: guard.generation,
            cancel,
        })
    }

    /// 在 Tokio 后台读取储藏列表，不持锁修改状态机。
    pub async fn prepare_refresh_read(
        &self,
        runner: &GitRunner,
        ticket: &StashRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedStashRefresh, HistoryError> {
        let entries = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            stash::list(runner, (*ticket.cancel).clone()),
        )
        .await
        .map_err(map_stash_error)?;

        Ok(PreparedStashRefresh { entries })
    }

    /// 在主线程同步提交储藏列表读取结果，校验代次后更新列表并迁移选择。
    pub fn commit_refresh_read(
        &self,
        ticket: &StashRefreshTicket,
        prepared: &PreparedStashRefresh,
        cancelled: bool,
    ) -> StashRefreshOutcome {
        let (cancels, event_payload, outcome) = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");

            if guard
                .list_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.list_cancel = None;
            }

            if guard.generation != ticket.generation {
                return StashRefreshOutcome::stale();
            }

            guard.is_loading = false;

            if ticket.cancel.is_cancelled() || cancelled {
                return StashRefreshOutcome::stale();
            }

            guard.is_loaded = true;

            let entries = prepared.entries.clone();
            let previous = std::mem::replace(&mut guard.entries, entries.clone());
            let next_selection =
                stash_selection_after_refresh(&guard.selected_ids, &previous, &entries);

            let prev_set: HashSet<&StashSelectionId> = guard.selected_ids.iter().collect();
            let next_set: HashSet<&StashSelectionId> = next_selection.iter().collect();
            let selection_changed = prev_set != next_set;

            let cancels = if selection_changed {
                guard.selected_ids = next_selection.clone();
                clear_stash_details_locked(&mut guard)
            } else {
                Vec::new()
            };

            guard.revision = guard.revision.saturating_add(1);
            let payload = (guard.revision, guard.entries.len());

            let outcome = StashRefreshOutcome {
                applied: true,
                entries,
                selected_ids: next_selection,
                selection_changed,
            };

            (cancels, payload, outcome)
        };

        cancel_tokens(cancels);
        self.emit(event_payload.0, event_payload.1);
        outcome
    }

    /// 在主线程同步处理储藏列表刷新失败或取消；返回是否仍归属当前代次。
    pub fn fail_refresh_read(&self, ticket: &StashRefreshTicket, cancelled: bool) -> bool {
        let event_payload = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");

            if guard
                .list_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.list_cancel = None;
            }

            if guard.generation != ticket.generation {
                return false;
            }

            guard.is_loading = false;

            if cancelled || ticket.cancel.is_cancelled() {
                return false;
            }

            guard.is_loaded = true;
            guard.revision = guard.revision.saturating_add(1);
            (guard.revision, guard.entries.len())
        };

        self.emit(event_payload.0, event_payload.1);
        true
    }

    /// 异步执行储藏列表读取，校验代次后更新列表并迁移选择。
    pub async fn execute_refresh(
        &self,
        runner: &GitRunner,
        ticket: &StashRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<StashRefreshOutcome, HistoryError> {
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
                    return Ok(StashRefreshOutcome::stale());
                }

                Err(err)
            }
        }
    }

    /// 单选变化后清理旧详情与在途任务，并为当前单选储藏准备详情加载票据。
    pub fn begin_load_changes(&self) -> Option<StashChangesTicket> {
        let (cancels, ticket) = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");
            let mut cancels = clear_stash_details_locked(&mut guard);

            if let Some(cancel) = guard.change_cancel.take() {
                cancels.push(cancel);
            }

            let ticket = if let Some(stash) = selected_stash_locked(&guard).cloned() {
                let selection_id = StashSelectionId::from_entry(&stash);
                let cancel = Arc::new(CancelToken::new());
                guard.change_cancel = Some(Arc::clone(&cancel));
                guard.is_loading_changes = true;

                Some(StashChangesTicket {
                    generation: guard.generation,
                    change_generation: guard.change_generation,
                    selection_id,
                    stash,
                    cancel,
                })
            } else {
                None
            };

            (cancels, ticket)
        };

        cancel_tokens(cancels);
        ticket
    }

    /// 在 Tokio 后台并发读取储藏提交元信息与变更文件清单，不持锁修改状态机。
    pub async fn prepare_changes_read(
        &self,
        runner: &GitRunner,
        ticket: &StashChangesTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedStashChanges, HistoryError> {
        let ids = [ticket.stash.id.clone()];
        let commit_fut = rewrite::commits(runner, &ids, (*ticket.cancel).clone());
        let changes_fut = stash::changes(runner, &ticket.stash, (*ticket.cancel).clone());

        let (commits, files) = await_with_outer_cancel(outer_cancel, &ticket.cancel, async {
            let (commits_res, files_res) = tokio::join!(commit_fut, changes_fut);
            let commits = commits_res.map_err(map_rewrite_error)?;
            let files = files_res.map_err(map_stash_error)?;
            Ok::<_, HistoryError>((commits, files))
        })
        .await?;

        Ok(PreparedStashChanges {
            commit: commits.into_iter().next(),
            files,
        })
    }

    /// 在主线程同步提交储藏变更集读取结果并结算自动展开阈值。
    pub fn commit_changes_read(
        &self,
        ticket: &StashChangesTicket,
        prepared: &PreparedStashChanges,
        cancelled: bool,
    ) -> StashChangesOutcome {
        let (event_payload, outcome) = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");

            let was_active = guard
                .change_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel));

            if was_active {
                guard.change_cancel = None;
            }

            let current_selection = selected_stash_locked(&guard).map(StashSelectionId::from_entry);
            let same_selection = guard.generation == ticket.generation
                && guard.change_generation == ticket.change_generation
                && current_selection.as_ref() == Some(&ticket.selection_id);

            if !same_selection || !was_active {
                return StashChangesOutcome::stale();
            }

            guard.is_loading_changes = false;

            if ticket.cancel.is_cancelled() || cancelled {
                return StashChangesOutcome::stale();
            }

            let commit = prepared.commit.clone();
            let files = prepared.files.clone();
            guard.commit = commit.clone();
            guard.changes = files.clone();

            let threshold = guard
                .persistence
                .integer(HISTORY_AUTO_EXPAND_KEY)
                .unwrap_or(0);

            let mut auto_expand_paths = Vec::new();

            if threshold > 0 && (files.len() as i64) <= threshold {
                for change in &files {
                    guard.expanded_paths.insert(change.file.path.clone());
                    auto_expand_paths.push(change.file.path.clone());
                }
            }

            guard.revision = guard.revision.saturating_add(1);
            let payload = (guard.revision, guard.entries.len());

            let outcome = StashChangesOutcome {
                applied: true,
                commit,
                changes: files,
                expanded_paths: guard.expanded_paths.iter().cloned().collect(),
                auto_expand_paths,
            };

            (payload, outcome)
        };

        self.emit(event_payload.0, event_payload.1);
        outcome
    }

    /// 在主线程同步处理储藏变更集失败或取消；返回是否仍归属当前代次与选区。
    pub fn fail_changes_read(&self, ticket: &StashChangesTicket, cancelled: bool) -> bool {
        let event_payload = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");

            let was_active = guard
                .change_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel));

            if was_active {
                guard.change_cancel = None;
            }

            let current_selection = selected_stash_locked(&guard).map(StashSelectionId::from_entry);
            let same_selection = guard.generation == ticket.generation
                && guard.change_generation == ticket.change_generation
                && current_selection.as_ref() == Some(&ticket.selection_id);

            if !same_selection || !was_active {
                return false;
            }

            guard.is_loading_changes = false;

            if cancelled || ticket.cancel.is_cancelled() {
                return false;
            }

            guard.revision = guard.revision.saturating_add(1);
            (guard.revision, guard.entries.len())
        };

        self.emit(event_payload.0, event_payload.1);
        true
    }

    /// 异步并发读取储藏提交元信息与变更文件清单，校验代次与选区后结算自动展开阈值。
    pub async fn execute_load_changes(
        &self,
        runner: &GitRunner,
        ticket: &StashChangesTicket,
        outer_cancel: &CancelToken,
    ) -> Result<StashChangesOutcome, HistoryError> {
        match self
            .prepare_changes_read(runner, ticket, outer_cancel)
            .await
        {
            Ok(prepared) => {
                Ok(self.commit_changes_read(ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let is_cancelled = ticket.cancel.is_cancelled() || outer_cancel.is_cancelled();
                let still_valid = self.fail_changes_read(ticket, is_cancelled);

                if !still_valid || is_cancelled {
                    return Ok(StashChangesOutcome::stale());
                }

                Err(err)
            }
        }
    }

    /// 申请单文件补丁加载票据；普通首次读取已有缓存或已在加载时返回 `None`，
    /// 放行大 Diff 时通过 `request_id` 原子替换在途旧票据并取消旧令牌。
    pub fn begin_load_diff(&self, path: &str, show_large: bool) -> Option<StashDiffTicket> {
        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");

            if !show_large && guard.diffs.contains_key(path) {
                return None;
            }

            if !show_large && guard.loading_paths.contains(path) {
                return None;
            }

            let stash = selected_stash_locked(&guard)?;
            let selection_id = StashSelectionId::from_entry(stash);
            let change = guard
                .changes
                .iter()
                .find(|item| item.file.path == path)?
                .clone();

            guard.loading_paths.insert(path.to_owned());

            let settings = EngineSettings::load(guard.persistence.as_ref());
            guard.diff_request_seq = guard.diff_request_seq.saturating_add(1);
            let request_id = guard.diff_request_seq;
            let cancel = Arc::new(CancelToken::new());
            let old_cancel = guard
                .diff_cancels
                .insert(path.to_owned(), (request_id, Arc::clone(&cancel)))
                .map(|(_, prev)| prev);

            let options = DiffOptions {
                context_lines: i32::try_from(settings.diff_options.context_lines)
                    .unwrap_or(i32::MAX),
                shows_entire_file: settings.diff_options.shows_entire_file,
                ignores_whitespace: settings.diff_options.ignores_whitespace,
            };

            let ticket = StashDiffTicket {
                generation: guard.generation,
                change_generation: guard.change_generation,
                diff_generation: guard.diff_generation,
                request_id,
                selection_id,
                change,
                options,
                warning_kilobytes: settings.diff_warning_kilobytes.max(0) as usize,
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

    /// 在 Tokio 后台读取储藏单文件补丁，不持锁修改状态机。
    pub async fn prepare_diff_read(
        &self,
        runner: &GitRunner,
        ticket: &StashDiffTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedStashDiff, HistoryError> {
        let history = RepositoryHistory::new(runner.clone());

        let diff = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            history.diff(
                &ticket.change.commit,
                &ticket.change.file,
                MergeDiffMode::FirstParent,
                &ticket.options,
                ticket.warning_kilobytes,
                ticket.show_large,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(PreparedStashDiff { diff })
    }

    /// 在主线程同步提交储藏单文件补丁，受代次、`request_id` 与选中储藏保护。
    pub fn commit_diff_read(
        &self,
        ticket: &StashDiffTicket,
        prepared: &PreparedStashDiff,
        cancelled: bool,
    ) -> StashDiffOutcome {
        let path = ticket.change.file.path.clone();
        let mut guard = self.inner.lock().expect("stash engine lock poisoned");

        let is_current_request = guard.diff_cancels.get(&path).is_some_and(|(id, active)| {
            *id == ticket.request_id && Arc::ptr_eq(active, &ticket.cancel)
        });

        if !is_current_request {
            return StashDiffOutcome::stale(path);
        }

        guard.diff_cancels.remove(&path);

        let current_selection = selected_stash_locked(&guard).map(StashSelectionId::from_entry);
        let same_selection = guard.generation == ticket.generation
            && guard.change_generation == ticket.change_generation
            && guard.diff_generation == ticket.diff_generation
            && current_selection.as_ref() == Some(&ticket.selection_id);

        if !same_selection {
            return StashDiffOutcome::stale(path);
        }

        let loading_removed = guard.loading_paths.remove(&path);

        if ticket.cancel.is_cancelled() || cancelled {
            return StashDiffOutcome {
                applied: false,
                path,
                diff: None,
                loading_removed,
            };
        }

        let diff = prepared.diff.clone();
        guard.diffs.insert(path.clone(), diff.clone());

        StashDiffOutcome {
            applied: true,
            path,
            diff: Some(diff),
            loading_removed,
        }
    }

    /// 在主线程同步处理储藏单文件补丁读取失败或取消，分别反馈加载态清理结果与是否应上报错误。
    pub fn fail_diff_read(
        &self,
        ticket: &StashDiffTicket,
        cancelled: bool,
    ) -> StashDiffFailOutcome {
        let path = &ticket.change.file.path;
        let mut guard = self.inner.lock().expect("stash engine lock poisoned");

        let is_current_request = guard.diff_cancels.get(path).is_some_and(|(id, active)| {
            *id == ticket.request_id && Arc::ptr_eq(active, &ticket.cancel)
        });

        if is_current_request {
            guard.diff_cancels.remove(path);
        }

        let current_selection = selected_stash_locked(&guard).map(StashSelectionId::from_entry);
        let same_selection = guard.generation == ticket.generation
            && guard.change_generation == ticket.change_generation
            && guard.diff_generation == ticket.diff_generation
            && current_selection.as_ref() == Some(&ticket.selection_id);

        if !same_selection || !is_current_request {
            return StashDiffFailOutcome {
                loading_removed: false,
                should_report: false,
            };
        }

        let loading_removed = guard.loading_paths.remove(path);
        let should_report = !cancelled && !ticket.cancel.is_cancelled();

        StashDiffFailOutcome {
            loading_removed,
            should_report,
        }
    }

    /// 异步执行单文件补丁读取（区分已跟踪提交与第三个父提交未跟踪文件），校验代次与选中储藏后写入缓存。
    pub async fn execute_load_diff(
        &self,
        runner: &GitRunner,
        ticket: &StashDiffTicket,
        outer_cancel: &CancelToken,
    ) -> Result<StashDiffOutcome, HistoryError> {
        match self.prepare_diff_read(runner, ticket, outer_cancel).await {
            Ok(prepared) => {
                Ok(self.commit_diff_read(ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let fail = self.fail_diff_read(ticket, outer_cancel.is_cancelled());

                if !fail.should_report {
                    return Ok(StashDiffOutcome {
                        applied: false,
                        path: ticket.change.file.path.clone(),
                        diff: None,
                        loading_removed: fail.loading_removed,
                    });
                }

                Err(err)
            }
        }
    }

    /// Diff 显示选项变更后递增 `diff_generation`、取消全部在途补丁读取、清空已读补丁并返回需重读的展开路径列表。
    pub fn reload_diffs(&self) -> Vec<String> {
        let (cancels, reload_paths) = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");
            guard.diff_generation = guard.diff_generation.saturating_add(1);
            let cancels: Vec<Arc<CancelToken>> = guard
                .diff_cancels
                .drain()
                .map(|(_, (_, cancel))| cancel)
                .collect();

            guard.loading_paths.clear();
            guard.diffs.clear();

            let paths: Vec<String> = guard.expanded_paths.iter().cloned().collect();
            (cancels, paths)
        };

        cancel_tokens(cancels);
        reload_paths
    }

    /// 写入前取消全部进行中读取并递增代次，防止旧列表或补丁覆盖新快照。
    pub fn suspend(&self) {
        let cancels = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.change_generation = guard.change_generation.saturating_add(1);
            guard.diff_generation = guard.diff_generation.saturating_add(1);
            guard.is_loading = false;
            guard.is_loading_changes = false;
            guard.loading_paths.clear();
            collect_all_cancels(&mut guard)
        };

        cancel_tokens(cancels);
    }

    /// 关闭仓库时清除全部储藏快照、选区与在途读取。
    pub fn close(&self) {
        let (cancels, revision) = {
            let mut guard = self.inner.lock().expect("stash engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.change_generation = guard.change_generation.saturating_add(1);
            guard.diff_generation = guard.diff_generation.saturating_add(1);
            let cancels = collect_all_cancels(&mut guard);

            guard.entries.clear();
            guard.is_loaded = false;
            guard.is_loading = false;
            guard.selected_ids.clear();
            guard.commit = None;
            guard.changes.clear();
            guard.is_loading_changes = false;
            guard.expanded_paths.clear();
            guard.diffs.clear();
            guard.loading_paths.clear();
            guard.revision = guard.revision.saturating_add(1);

            (cancels, guard.revision)
        };

        cancel_tokens(cancels);
        self.emit(revision, 0);
    }

    /// 发布轻量标量更新事件。
    fn emit(&self, revision: u64, count: usize) {
        if let Some(sink) = &self.event_sink {
            sink(revision, count);
        }
    }
}

/// 列表重读后的选择迁移：按提交哈希做保序 LCS 对齐并映射序号；全被删除时回退原位置，原无选中时选首条。
pub fn stash_selection_after_refresh(
    selected: &[StashSelectionId],
    previous: &[StashEntry],
    current: &[StashEntry],
) -> Vec<StashSelectionId> {
    if current.is_empty() {
        return Vec::new();
    }

    let selected_set: HashSet<&StashSelectionId> = selected.iter().collect();

    // 首次载入前已有预设选择时直接按现有选择交集匹配。
    if previous.is_empty() && !selected.is_empty() {
        let direct: Vec<StashSelectionId> = current
            .iter()
            .map(StashSelectionId::from_entry)
            .filter(|selection_id| selected_set.contains(selection_id))
            .collect();

        if !direct.is_empty() {
            return direct;
        }
    }

    // 用后缀 LCS 动态规划对齐前后未被删除的条目，相同哈希重复出现时从前到后稳定配对。
    let prev_len = previous.len();
    let curr_len = current.len();
    let cols = curr_len + 1;
    let mut dp = vec![0usize; (prev_len + 1) * cols];

    for i in (0..prev_len).rev() {
        for j in (0..curr_len).rev() {
            let value = if previous[i].id == current[j].id {
                1 + dp[(i + 1) * cols + (j + 1)]
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };

            dp[i * cols + j] = value;
        }
    }

    let mut mapped = Vec::new();
    let mut i = 0;
    let mut j = 0;

    while i < prev_len && j < curr_len {
        if previous[i].id == current[j].id && dp[i * cols + j] == 1 + dp[(i + 1) * cols + (j + 1)] {
            let prev_sel = StashSelectionId::from_entry(&previous[i]);

            if selected_set.contains(&prev_sel) {
                mapped.push(StashSelectionId::from_entry(&current[j]));
            }

            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }

    if !mapped.is_empty() {
        return mapped;
    }

    // 取原来最靠前选中项所在的位置，超出列表时取最后一项。
    let position = previous
        .iter()
        .position(|entry| selected_set.contains(&StashSelectionId::from_entry(entry)))
        .unwrap_or(0);

    let clamped = position.min(current.len() - 1);
    vec![StashSelectionId::from_entry(&current[clamped])]
}

/// 保持原顺序去除重复的储藏选择标识。
fn dedup_selection_ids(ids: Vec<StashSelectionId>) -> Vec<StashSelectionId> {
    let mut seen = HashSet::with_capacity(ids.len());
    let mut deduped = Vec::with_capacity(ids.len());

    for id in ids {
        if seen.insert(id.clone()) {
            deduped.push(id);
        }
    }

    deduped
}

/// 返回唯一单选的储藏条目引用。
fn selected_stash_locked(guard: &StashStateInner) -> Option<&StashEntry> {
    if guard.selected_ids.len() != 1 {
        return None;
    }

    let target = guard.selected_ids.first()?;

    guard
        .entries
        .iter()
        .find(|entry| entry.index == target.index && entry.id == target.id)
}

/// 清理单选储藏详情与补丁缓存并递增变更 / 补丁子代次，返回需取消的在途详情 / 补丁令牌。
fn clear_stash_details_locked(guard: &mut StashStateInner) -> Vec<Arc<CancelToken>> {
    guard.change_generation = guard.change_generation.saturating_add(1);
    guard.diff_generation = guard.diff_generation.saturating_add(1);

    let mut cancels: Vec<Arc<CancelToken>> = guard
        .diff_cancels
        .drain()
        .map(|(_, (_, cancel))| cancel)
        .collect();

    if let Some(cancel) = guard.change_cancel.take() {
        cancels.push(cancel);
    }

    guard.commit = None;
    guard.changes.clear();
    guard.is_loading_changes = false;
    guard.expanded_paths.clear();
    guard.diffs.clear();
    guard.loading_paths.clear();

    cancels
}

/// 收集并取出储藏状态机全部在途取消令牌。
fn collect_all_cancels(guard: &mut StashStateInner) -> Vec<Arc<CancelToken>> {
    let mut cancels = Vec::new();

    if let Some(cancel) = guard.list_cancel.take() {
        cancels.push(cancel);
    }

    if let Some(cancel) = guard.change_cancel.take() {
        cancels.push(cancel);
    }

    cancels.extend(guard.diff_cancels.drain().map(|(_, (_, cancel))| cancel));
    cancels
}

/// 批量触发取消令牌。
fn cancel_tokens(tokens: Vec<Arc<CancelToken>>) {
    for token in tokens {
        token.cancel();
    }
}

/// 将 `StashError` 统一映射为供状态机与 FFI 传输的 `HistoryError`。
fn map_stash_error(error: StashError) -> HistoryError {
    match error {
        StashError::InvalidSelection => HistoryError::InvalidQuery,

        StashError::MalformedOutput(context) => HistoryError::MalformedOutput(context),

        StashError::Execution(GitExecutionError::Git(git)) => HistoryError::Git(git),

        StashError::Execution(GitExecutionError::Ssh(ssh)) => HistoryError::Ssh(ssh),

        StashError::Cancelled => HistoryError::Git(GitError::cancelled(&[])),

        other => HistoryError::MalformedOutput(other.to_string()),
    }
}

/// 将 `RewriteError` 统一映射为供状态机与 FFI 传输的 `HistoryError`。
fn map_rewrite_error(error: RewriteError) -> HistoryError {
    match error {
        RewriteError::InvalidQuery | RewriteError::InvalidSelection => HistoryError::InvalidQuery,

        RewriteError::MalformedOutput(context) => HistoryError::MalformedOutput(context),

        RewriteError::Execution(GitExecutionError::Git(git)) => HistoryError::Git(git),

        RewriteError::Execution(GitExecutionError::Ssh(ssh)) | RewriteError::Ssh(ssh) => {
            HistoryError::Ssh(ssh)
        }

        other => HistoryError::MalformedOutput(other.to_string()),
    }
}
