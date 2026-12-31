//! 提交变更集加载、后台静默对比合并、单文件补丁读取与内存文件搜索过滤。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::git::GitRunner;
use crate::history::{
    CommitDiffRaw, CommitFileChange, DiffOptions, HistoryCommit, HistoryError, RepositoryHistory,
};
use crate::runtime::CancelToken;

use super::super::history_suggestions::{
    HistoryFileSearchKind, await_with_outer_cancel, filter_commit_file_changes,
};
use super::super::settings::EngineSettings;
use super::{
    ActiveHistoryDiff, HISTORY_AUTO_EXPAND_KEY, HistoryChangesOutcome, HistoryChangesTicket,
    HistoryDiffFailOutcome, HistoryDiffOutcome, HistoryDiffTicket, HistoryFileDiffDescriptor,
    HistoryRefreshDiffTarget, HistoryStateEngine, HistoryStateInner, PreparedHistoryChanges,
    PreparedHistoryDiff, cancel_tokens, selected_commit_id_locked,
};

impl HistoryStateEngine {
    /// 更新已选提交完整哈希集合；集合实际变化时清除旧变更集并返回 `true`。
    pub fn set_selected_ids(&self, ids: HashSet<String>) -> bool {
        let (changed, cancels) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");

            if guard.selected_ids == ids {
                return false;
            }

            guard.selected_ids = ids;
            let cancels = clear_commit_details_locked(&mut guard);
            (true, cancels)
        };

        cancel_tokens(cancels);
        changed
    }

    /// 只显示一个给定的提交（用于 Reflog 右栏复用），不读引用也不分页。
    pub fn show_commit(&self, commit: Option<HistoryCommit>) -> bool {
        let next_ids: HashSet<String> = commit
            .as_ref()
            .map(|item| item.id.clone())
            .into_iter()
            .collect();

        let (changed, cancels) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            guard.revealed_commit = commit;

            if guard.selected_ids == next_ids {
                return false;
            }

            guard.selected_ids = next_ids;
            let cancels = clear_commit_details_locked(&mut guard);
            (true, cancels)
        };

        cancel_tokens(cancels);
        changed
    }

    /// 设置是否显示提交文件树分段。
    pub fn set_shows_tree(&self, shows: bool) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.shows_tree = shows;
    }

    /// 设置是否显示整页提交详情；从隐藏切换为显示时自动选中首个可见文件。
    pub fn set_shows_commit_page(&self, shows: bool) -> Option<String> {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        let was_shown = guard.shows_commit_page;
        guard.shows_commit_page = shows;

        if shows && !was_shown {
            select_first_page_file_locked(&mut guard);
        }

        guard.selected_path.clone()
    }

    /// 更新已展开文件路径集合。
    pub fn set_expanded_paths(&self, paths: HashSet<String>) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.expanded_paths = paths;
    }

    /// 更新整页详情当前选中的文件路径。
    pub fn set_selected_path(&self, path: Option<String>) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.selected_path = path;
    }

    /// 直接写入当前变更集文件列表（供测试与外部同步使用）。
    pub fn set_changes(&self, changes: Vec<CommitFileChange>) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.changes = changes;
    }

    /// 更新变更集内存文件搜索范围与关键词（绝不修改 `HistoryQuery` 或发起 Git 请求）。
    pub fn set_file_search(&self, kind: Option<HistoryFileSearchKind>, text: String) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.file_search_kind = kind;
        guard.file_search_text = text;
    }

    /// 清空变更集内存文件搜索范围与关键词。
    pub fn clear_file_search(&self) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.file_search_kind = None;
        guard.file_search_text.clear();
    }

    /// 按当前变更集内存搜索范围与文本返回可见文件列表。
    pub fn filtered_changes(&self) -> Vec<CommitFileChange> {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        filtered_changes_locked(&guard)
    }

    /// 按路径不区分大小写排序（相同时按 UTF-8 字节序）返回右侧详情可见变更文件列表。
    pub fn path_ordered_changes(&self) -> Vec<CommitFileChange> {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        let mut visible = filtered_changes_locked(&guard);

        visible.sort_by(|left, right| {
            left.path
                .to_lowercase()
                .cmp(&right.path.to_lowercase())
                .then_with(|| left.path.cmp(&right.path))
        });

        visible
    }

    /// 仅当前可见变更集的每个文件均处于展开状态时返回 `true`，忽略残留路径。
    pub fn all_items_expanded(&self) -> bool {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        let visible = filtered_changes_locked(&guard);

        !visible.is_empty()
            && visible
                .iter()
                .all(|file| guard.expanded_paths.contains(&file.path))
    }

    /// 整页详情打开或变更集读完时选中首个可见文件；已有选择被搜索隐藏时清空。
    pub fn select_first_page_file(&self) -> Option<String> {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        select_first_page_file_locked(&mut guard);
        guard.selected_path.clone()
    }

    /// 搜索隐藏当前整页详情选中的文件时清除选择，不为筛选结果读取新补丁。
    pub fn reconcile_selected_path_with_file_search(&self) -> (bool, Option<String>) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        let changed = reconcile_selected_path_locked(&mut guard);
        (changed, guard.selected_path.clone())
    }

    /// 全部展开或收起当前可见变更集，返回最新已展开路径列表与需要读取补丁的路径列表。
    pub fn expand_all(&self, expanded: bool) -> (Vec<String>, Vec<String>) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        let to_load = expand_all_locked(&mut guard, expanded);
        let expanded_paths = guard.expanded_paths.iter().cloned().collect();
        (expanded_paths, to_load)
    }

    /// 为当前单选提交里的指定文件构造纯值补丁描述符。
    pub fn diff_descriptor(&self, path: &str) -> Option<HistoryFileDiffDescriptor> {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        let commit_id = selected_commit_id_locked(&guard)?;
        let file = guard.changes.iter().find(|item| item.path == path)?.clone();
        let merge_mode = EngineSettings::load(guard.persistence.as_ref()).default_merge_diff_mode;

        Some(HistoryFileDiffDescriptor {
            commit_id,
            file,
            merge_mode,
        })
    }

    /// 返回指定路径已缓存的提交补丁（若有）。
    pub fn cached_diff(&self, path: &str) -> Option<CommitDiffRaw> {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .diffs
            .get(path)
            .cloned()
    }

    /// 单选变化后丢弃上一提交的变更集与补丁，并为当前单选提交准备从头读取票据。
    pub fn prepare_load_changes(&self) -> Option<HistoryChangesTicket> {
        let (cancels, ticket) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            let cancels = clear_commit_details_locked(&mut guard);

            let ticket = if let Some(commit_id) = selected_commit_id_locked(&guard) {
                let merge_mode =
                    EngineSettings::load(guard.persistence.as_ref()).default_merge_diff_mode;
                guard.is_loading_changes = true;
                let cancel = Arc::new(CancelToken::new());
                guard.change_cancel = Some(Arc::clone(&cancel));

                Some(HistoryChangesTicket {
                    generation: guard.generation,
                    change_generation: guard.change_generation,
                    commit_id,
                    merge_mode,
                    refreshing: false,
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

    /// 刷新后准备重读同一提交的变更集：不置 `is_loading_changes` 也不清空现有内容；尚未读出时退回从头读取。
    pub fn prepare_reload_changes(&self) -> Option<HistoryChangesTicket> {
        let is_same_loaded = {
            let guard = self.inner.lock().expect("history engine lock poisoned");
            selected_commit_id_locked(&guard)
                .is_some_and(|id| guard.loaded_changes_id.as_deref() == Some(id.as_str()))
        };

        if !is_same_loaded {
            return self.prepare_load_changes();
        }

        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            let old_cancel = guard.change_cancel.take();

            let commit_id = selected_commit_id_locked(&guard)?;

            let merge_mode =
                EngineSettings::load(guard.persistence.as_ref()).default_merge_diff_mode;
            let cancel = Arc::new(CancelToken::new());
            guard.change_cancel = Some(Arc::clone(&cancel));

            let ticket = HistoryChangesTicket {
                generation: guard.generation,
                change_generation: guard.change_generation,
                commit_id,
                merge_mode,
                refreshing: true,
                cancel,
            };

            (old_cancel, Some(ticket))
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        ticket
    }

    /// 在 Tokio 后台读取提交变更文件清单，不持锁修改状态机。
    pub async fn prepare_changes_read(
        &self,
        runner: &GitRunner,
        ticket: &HistoryChangesTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedHistoryChanges, HistoryError> {
        let service = RepositoryHistory::new(runner.clone());

        let files = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            service.changes(
                &ticket.commit_id,
                ticket.merge_mode,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(PreparedHistoryChanges { files })
    }

    /// 在主线程同步提交变更集读取结果：首次加载结算自动展开阈值，后台刷新仅在差异存在时汇报修改标记。
    pub fn commit_changes_read(
        &self,
        ticket: &HistoryChangesTicket,
        prepared: &PreparedHistoryChanges,
        cancelled: bool,
    ) -> HistoryChangesOutcome {
        let (cancels, outcome) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");

            if guard
                .change_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.change_cancel = None;
            }

            let still_valid = guard.generation == ticket.generation
                && guard.change_generation == ticket.change_generation
                && selected_commit_id_locked(&guard).as_deref() == Some(ticket.commit_id.as_str())
                && !ticket.cancel.is_cancelled()
                && !cancelled;

            if !still_valid {
                return HistoryChangesOutcome::stale(ticket.refreshing);
            }

            let files = prepared.files.clone();

            if ticket.refreshing {
                merge_changes_locked(&mut guard, files)
            } else {
                guard.changes = files.clone();
                guard.loaded_changes_id = Some(ticket.commit_id.clone());
                guard.is_loading_changes = false;
                guard.has_changes_failure = false;

                let old_selected_path = guard.selected_path.clone();
                select_first_page_file_locked(&mut guard);
                let selected_path_changed = guard.selected_path != old_selected_path;

                let threshold = guard
                    .persistence
                    .integer(HISTORY_AUTO_EXPAND_KEY)
                    .unwrap_or(0);

                let mut auto_expand_paths = Vec::new();
                let mut expanded_paths_modified = false;

                if threshold > 0 && (files.len() as i64) <= threshold {
                    auto_expand_paths = expand_all_locked(&mut guard, true);
                    expanded_paths_modified = !auto_expand_paths.is_empty();
                }

                (
                    Vec::new(),
                    HistoryChangesOutcome {
                        applied: true,
                        refreshing: false,
                        changes_modified: true,
                        changes: files,
                        expanded_paths_modified,
                        expanded_paths: guard.expanded_paths.iter().cloned().collect(),
                        selected_path_changed,
                        selected_path: guard.selected_path.clone(),
                        diffs_pruned: false,
                        diff_failures_pruned: false,
                        auto_expand_paths,
                        refresh_diff_targets: Vec::new(),
                    },
                )
            }
        };

        cancel_tokens(cancels);
        outcome
    }

    /// 在主线程同步处理变更集读取失败或取消；返回是否应向界面报告错误。
    pub fn fail_changes_read(&self, ticket: &HistoryChangesTicket, cancelled: bool) -> bool {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard
            .change_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.change_cancel = None;
        }

        let same_selection = guard.generation == ticket.generation
            && guard.change_generation == ticket.change_generation
            && selected_commit_id_locked(&guard).as_deref() == Some(ticket.commit_id.as_str());

        if !same_selection {
            return false;
        }

        if ticket.refreshing {
            // 后台刷新重读变更集失败时静默保留现有内容。
            return false;
        }

        guard.is_loading_changes = false;

        if cancelled || ticket.cancel.is_cancelled() {
            return false;
        }

        guard.has_changes_failure = true;
        true
    }

    /// 异步执行提交变更集读取：首次加载结算自动展开阈值，后台刷新仅在差异存在时汇报修改标记。
    pub async fn execute_load_changes(
        &self,
        runner: &GitRunner,
        ticket: HistoryChangesTicket,
        outer_cancel: &CancelToken,
    ) -> Result<HistoryChangesOutcome, HistoryError> {
        match self
            .prepare_changes_read(runner, &ticket, outer_cancel)
            .await
        {
            Ok(prepared) => {
                Ok(self.commit_changes_read(&ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let cancelled = outer_cancel.is_cancelled() || ticket.cancel.is_cancelled();

                if self.fail_changes_read(&ticket, cancelled)
                    || !cancelled && !ticket.refreshing && {
                        let guard = self.inner.lock().expect("history engine lock poisoned");
                        guard.generation == ticket.generation
                            && guard.change_generation == ticket.change_generation
                            && selected_commit_id_locked(&guard).as_deref()
                                == Some(ticket.commit_id.as_str())
                    }
                {
                    return Err(err);
                }

                if ticket.refreshing {
                    Ok(HistoryChangesOutcome::stale(true))
                } else {
                    Err(err)
                }
            }
        }
    }

    /// Diff 上下文行数或忽略空白设置变更后递增 `diff_generation`、取消在途补丁读取并清空已读补丁。
    pub fn reload_diffs(&self) -> Vec<String> {
        let (cancels, reload_paths) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            guard.diff_generation = guard.diff_generation.saturating_add(1);
            let cancels: Vec<Arc<CancelToken>> = guard
                .diff_cancels
                .drain()
                .map(|(_, entry)| entry.cancel)
                .collect();
            guard.loading_paths.clear();
            guard.diffs.clear();
            guard.diff_failure_paths.clear();

            let mut paths: Vec<String> = guard.expanded_paths.iter().cloned().collect();

            if let Some(selected) = &guard.selected_path
                && !guard.expanded_paths.contains(selected)
            {
                paths.push(selected.clone());
            }

            (cancels, paths)
        };

        cancel_tokens(cancels);
        reload_paths
    }

    /// 同步申请单文件补丁加载票据；普通首次读取已有缓存或已在加载时返回 `None`，
    /// 大 Diff 放行或后台刷新支持通过 `request_id` 原子替换在途旧票据。
    pub fn prepare_load_diff(
        &self,
        path: &str,
        show_large: bool,
        refreshing: bool,
    ) -> Option<HistoryDiffTicket> {
        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");

            if !show_large && !refreshing && guard.diffs.contains_key(path) {
                return None;
            }

            if !show_large && !refreshing && guard.loading_paths.contains(path) {
                return None;
            }

            let commit_id = selected_commit_id_locked(&guard)?;
            let file = guard.changes.iter().find(|item| item.path == path)?.clone();

            if !refreshing {
                guard.loading_paths.insert(path.to_owned());
                guard.diff_failure_paths.remove(path);
            }

            let settings = EngineSettings::load(guard.persistence.as_ref());
            guard.diff_request_seq = guard.diff_request_seq.saturating_add(1);
            let request_id = guard.diff_request_seq;
            let cancel = Arc::new(CancelToken::new());
            let old_cancel = guard
                .diff_cancels
                .insert(
                    path.to_owned(),
                    ActiveHistoryDiff {
                        request_id,
                        cancel: Arc::clone(&cancel),
                        file: file.clone(),
                        show_large,
                        refreshing,
                    },
                )
                .map(|prev| prev.cancel);

            let diff_options = DiffOptions {
                context_lines: i32::try_from(settings.diff_options.context_lines)
                    .unwrap_or(i32::MAX),
                shows_entire_file: settings.diff_options.shows_entire_file,
                ignores_whitespace: settings.diff_options.ignores_whitespace,
            };

            let ticket = HistoryDiffTicket {
                generation: guard.generation,
                change_generation: guard.change_generation,
                diff_generation: guard.diff_generation,
                request_id,
                commit_id,
                file,
                merge_mode: settings.default_merge_diff_mode,
                diff_options,
                warning_kilobytes: settings.diff_warning_kilobytes.max(0) as usize,
                show_large,
                refreshing,
                cancel,
            };

            (old_cancel, Some(ticket))
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        ticket
    }

    /// 在 Tokio 后台读取单文件补丁，不持锁修改状态机。
    pub async fn prepare_diff_read(
        &self,
        runner: &GitRunner,
        ticket: &HistoryDiffTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedHistoryDiff, HistoryError> {
        let service = RepositoryHistory::new(runner.clone());

        let diff = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            service.diff(
                &ticket.commit_id,
                &ticket.file,
                ticket.merge_mode,
                &ticket.diff_options,
                ticket.warning_kilobytes,
                ticket.show_large,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(PreparedHistoryDiff { diff })
    }

    /// 在主线程同步提交单文件补丁读取结果：受代次与 `request_id` 保护，逐字节比对既有补丁，无变化时不触发改写。
    pub fn commit_diff_read(
        &self,
        ticket: &HistoryDiffTicket,
        prepared: &PreparedHistoryDiff,
        cancelled: bool,
    ) -> HistoryDiffOutcome {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        let is_current_request = guard
            .diff_cancels
            .get(&ticket.file.path)
            .is_some_and(|active| {
                active.request_id == ticket.request_id
                    && Arc::ptr_eq(&active.cancel, &ticket.cancel)
            });

        if !is_current_request {
            return HistoryDiffOutcome::stale(ticket.refreshing);
        }

        guard.diff_cancels.remove(&ticket.file.path);

        let same_target = guard.generation == ticket.generation
            && guard.change_generation == ticket.change_generation
            && guard.diff_generation == ticket.diff_generation
            && selected_commit_id_locked(&guard).as_deref() == Some(ticket.commit_id.as_str());

        if !same_target {
            return HistoryDiffOutcome::stale(ticket.refreshing);
        }

        let loading_removed = guard.loading_paths.remove(&ticket.file.path);

        if ticket.cancel.is_cancelled() || cancelled {
            return HistoryDiffOutcome {
                applied: false,
                refreshing: ticket.refreshing,
                diff_modified: false,
                diff: None,
                failure_cleared: false,
                loading_removed,
            };
        }

        let diff = prepared.diff.clone();
        let diff_modified = guard.diffs.get(&ticket.file.path) != Some(&diff);

        if diff_modified {
            guard.diffs.insert(ticket.file.path.clone(), diff.clone());
        }

        let failure_cleared = guard.diff_failure_paths.remove(&ticket.file.path);

        HistoryDiffOutcome {
            applied: true,
            refreshing: ticket.refreshing,
            diff_modified,
            diff: diff_modified.then_some(diff),
            failure_cleared,
            loading_removed,
        }
    }

    /// 在主线程同步处理单文件补丁失败或取消；刷新已有缓存时静默保留旧补丁，且已失效或已被取代的票据不得误删新请求的 `loading_paths`。
    pub fn fail_diff_read(
        &self,
        ticket: &HistoryDiffTicket,
        cancelled: bool,
    ) -> HistoryDiffFailOutcome {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        let is_current_request = guard
            .diff_cancels
            .get(&ticket.file.path)
            .is_some_and(|active| {
                active.request_id == ticket.request_id
                    && Arc::ptr_eq(&active.cancel, &ticket.cancel)
            });

        if is_current_request {
            guard.diff_cancels.remove(&ticket.file.path);
        }

        let same_target = guard.generation == ticket.generation
            && guard.change_generation == ticket.change_generation
            && guard.diff_generation == ticket.diff_generation
            && selected_commit_id_locked(&guard).as_deref() == Some(ticket.commit_id.as_str());

        if !same_target || !is_current_request {
            return HistoryDiffFailOutcome {
                applied: false,
                should_report: false,
                loading_removed: false,
            };
        }

        let loading_removed = guard.loading_paths.remove(&ticket.file.path);

        if cancelled || ticket.cancel.is_cancelled() {
            return HistoryDiffFailOutcome {
                applied: false,
                should_report: false,
                loading_removed,
            };
        }

        if ticket.refreshing && guard.diffs.contains_key(&ticket.file.path) {
            return HistoryDiffFailOutcome {
                applied: true,
                should_report: false,
                loading_removed,
            };
        }

        guard.diff_failure_paths.insert(ticket.file.path.clone());

        HistoryDiffFailOutcome {
            applied: true,
            should_report: true,
            loading_removed,
        }
    }

    /// 异步执行单文件补丁读取：逐字节比对既有补丁，无变化时不触发改写。
    pub async fn execute_load_diff(
        &self,
        runner: &GitRunner,
        ticket: HistoryDiffTicket,
        outer_cancel: &CancelToken,
    ) -> Result<HistoryDiffOutcome, HistoryError> {
        match self.prepare_diff_read(runner, &ticket, outer_cancel).await {
            Ok(prepared) => {
                Ok(self.commit_diff_read(&ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let fail = self.fail_diff_read(&ticket, outer_cancel.is_cancelled());

                if fail.applied && !fail.should_report {
                    return Ok(HistoryDiffOutcome {
                        applied: true,
                        refreshing: true,
                        diff_modified: false,
                        diff: None,
                        failure_cleared: false,
                        loading_removed: fail.loading_removed,
                    });
                }

                Err(err)
            }
        }
    }
}

/// 在持锁状态下清空当前提交的变更集、补丁、展开与选区状态，并递增变更与补丁子代次。
pub(super) fn clear_commit_details_locked(guard: &mut HistoryStateInner) -> Vec<Arc<CancelToken>> {
    guard.change_generation = guard.change_generation.saturating_add(1);
    guard.diff_generation = guard.diff_generation.saturating_add(1);

    let mut cancels: Vec<Arc<CancelToken>> = guard
        .diff_cancels
        .drain()
        .map(|(_, entry)| entry.cancel)
        .collect();

    if let Some(cancel) = guard.change_cancel.take() {
        cancels.push(cancel);
    }

    guard.changes.clear();
    guard.loaded_changes_id = None;
    guard.has_changes_failure = false;
    guard.diffs.clear();
    guard.diff_failure_paths.clear();
    guard.loading_paths.clear();
    guard.expanded_paths.clear();
    guard.selected_path = None;
    guard.is_loading_changes = false;

    cancels
}

/// 将后台重读的变更集并入已有状态：仅当实际存在差异时才标记对应字段变更，
/// 并保留文件元信息未变的前景在途补丁读取，仅对已缓存、空闲或元信息变更的目标发射后台重刷。
fn merge_changes_locked(
    guard: &mut HistoryStateInner,
    files: Vec<CommitFileChange>,
) -> (Vec<Arc<CancelToken>>, HistoryChangesOutcome) {
    let changes_modified = files != guard.changes;

    if changes_modified {
        guard.changes = files;
    }

    let file_by_path: HashMap<String, CommitFileChange> = guard
        .changes
        .iter()
        .map(|file| (file.path.clone(), file.clone()))
        .collect();

    let expanded_paths_modified = guard
        .expanded_paths
        .iter()
        .any(|path| !file_by_path.contains_key(path));

    if expanded_paths_modified {
        guard
            .expanded_paths
            .retain(|path| file_by_path.contains_key(path));
    }

    let mut selected_path_changed = false;

    if let Some(selected) = &guard.selected_path
        && !file_by_path.contains_key(selected)
    {
        guard.selected_path = None;
        selected_path_changed = true;
    }

    let old_diffs_len = guard.diffs.len();
    guard
        .diffs
        .retain(|path, _| file_by_path.contains_key(path));
    let diffs_pruned = guard.diffs.len() != old_diffs_len;

    let old_failures_len = guard.diff_failure_paths.len();
    guard
        .diff_failure_paths
        .retain(|path| file_by_path.contains_key(path));
    let diff_failures_pruned = guard.diff_failure_paths.len() != old_failures_len;

    let mut pruned_cancels = Vec::new();
    guard.diff_cancels.retain(|path, entry| {
        if file_by_path.contains_key(path) {
            true
        } else {
            pruned_cancels.push(Arc::clone(&entry.cancel));
            false
        }
    });
    guard
        .loading_paths
        .retain(|path| file_by_path.contains_key(path));

    let mut refresh_targets: Vec<HistoryRefreshDiffTarget> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut consider_path = |path: &String| {
        if !seen.insert(path.clone()) {
            return;
        }

        let current_file = file_by_path.get(path);
        let active = guard.diff_cancels.get(path);

        // 前景读取（首次加载或主动放行大 Diff）仍在途且文件元信息未变时保留原任务不打断。
        if let Some(active) = active
            && !active.refreshing
            && current_file == Some(&active.file)
        {
            return;
        }

        let show_large = guard
            .diffs
            .get(path)
            .is_some_and(|diff| diff.parsed_diff.is_some())
            || active.is_some_and(|entry| entry.show_large);

        refresh_targets.push(HistoryRefreshDiffTarget {
            path: path.clone(),
            show_large,
        });
    };

    for path in &guard.expanded_paths {
        consider_path(path);
    }

    if let Some(selected) = &guard.selected_path {
        consider_path(selected);
    }

    (
        pruned_cancels,
        HistoryChangesOutcome {
            applied: true,
            refreshing: true,
            changes_modified,
            changes: if changes_modified {
                guard.changes.clone()
            } else {
                Vec::new()
            },
            expanded_paths_modified,
            expanded_paths: guard.expanded_paths.iter().cloned().collect(),
            selected_path_changed,
            selected_path: guard.selected_path.clone(),
            diffs_pruned,
            diff_failures_pruned,
            auto_expand_paths: Vec::new(),
            refresh_diff_targets: refresh_targets,
        },
    )
}

/// 按变更集内存筛选规则返回可见文件列表。
fn filtered_changes_locked(guard: &HistoryStateInner) -> Vec<CommitFileChange> {
    let indices = filter_commit_file_changes(
        &guard.changes,
        guard.file_search_kind,
        &guard.file_search_text,
    );

    indices
        .into_iter()
        .filter_map(|index| guard.changes.get(index).cloned())
        .collect()
}

/// 整页详情选中首个可见文件，或校验已有选择在筛选后是否仍可见。
fn select_first_page_file_locked(guard: &mut HistoryStateInner) {
    if !guard.shows_commit_page {
        return;
    }

    if guard.selected_path.is_some() {
        let _ = reconcile_selected_path_locked(guard);
        return;
    }

    let visible = filtered_changes_locked(guard);
    guard.selected_path = visible.first().map(|file| file.path.clone());
}

/// 若整页详情选中的文件被当前文件搜索隐藏，则清空选中路径。
fn reconcile_selected_path_locked(guard: &mut HistoryStateInner) -> bool {
    if !guard.shows_commit_page {
        return false;
    }

    let Some(selected) = guard.selected_path.as_deref() else {
        return false;
    };

    let visible = filtered_changes_locked(guard);

    if visible.iter().any(|file| file.path == selected) {
        return false;
    }

    guard.selected_path = None;
    true
}

/// 在持锁状态下全部展开或收起当前可见变更文件，并返回新展开时需要读取补丁的路径。
fn expand_all_locked(guard: &mut HistoryStateInner, expanded: bool) -> Vec<String> {
    let visible = filtered_changes_locked(guard);
    let paths: HashSet<String> = visible.iter().map(|file| file.path.clone()).collect();

    if expanded {
        guard.expanded_paths.extend(paths);
        visible.into_iter().map(|file| file.path).collect()
    } else {
        guard.expanded_paths.retain(|path| !paths.contains(path));
        Vec::new()
    }
}
