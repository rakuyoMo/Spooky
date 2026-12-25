//! 分支基准 / 父分支比较、慢查找确认与定位推进无头状态机逻辑。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::git::GitRunner;
use crate::history::{HistoryCommit, HistoryError, HistoryQuerySpec, RepositoryHistory};
use crate::references::comparison;
use crate::references::snapshot::{RepositoryReference, STANDARD_BASE_NAMES};
use crate::runtime::CancelToken;

use super::super::history_suggestions::await_with_outer_cancel;
use super::details::clear_commit_details_locked;
use super::references_paging::{
    all_history_roots_locked, prepare_next_page_locked, switch_selected_references_locked,
};
use super::{
    HISTORY_COMPARES_BRANCHES_KEY, HISTORY_SLOW_LOOKUP_THRESHOLD, HistoryBaseComparison,
    HistoryComparisonOutcome, HistoryComparisonTicket, HistoryContinueLookupAction,
    HistoryLocateOutcome, HistoryLookupCheckAction, HistoryLookupCheckTicket,
    HistoryLookupPositionOutcome, HistoryPageTicket, HistoryStateEngine, HistoryStateInner,
    PreparedHistoryComparison, PreparedHistoryLookupPosition, cancel_tokens,
    recompute_commit_flags_locked, selected_commit_id_locked,
};

/// 列表内部定位核对位置完成后的决策结果。
#[derive(Debug, Clone)]
pub enum HistoryPageLookupOutcome {
    /// 核对期间代次已变更或被取消。
    Stale,

    /// 目标提交不在当前历史范围内。
    NotFound {
        /// 8 位短哈希。
        short_id: String,
    },

    /// 目标提交在阈值内，已自动发放 1000 条扩大续载票据。
    LoadNextPage {
        /// 下一页加载票据。
        ticket: HistoryPageTicket,
    },

    /// 目标提交可达且排位超过阈值，需询问用户是否续载。
    AskSlowLookup {
        /// 目标提交完整哈希。
        id: String,

        /// 8 位短哈希。
        short_id: String,

        /// 发起询问时的引擎代次（用于确认时检验是否切换了仓库）。
        generation: u64,
    },
}

impl HistoryStateEngine {
    /// 返回是否启用了 Compare Branches 偏好开关。
    pub fn compares_branches(&self) -> bool {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        compares_branches_locked(&guard)
    }

    /// 返回当前单选的本地分支引用（多选、全部历史或分离 `HEAD` 返回 `None`）。
    pub fn selected_local_branch(&self) -> Option<RepositoryReference> {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        selected_local_branch_locked(&guard)
    }

    /// 计算所选分支的默认基准分支：优先仍存在的父分支，其次按标准基准名顺序，再回退首个其它本地分支。
    pub fn default_base(&self, branch: &RepositoryReference) -> Option<RepositoryReference> {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        default_base_locked(&guard, branch)
    }

    /// 选择 Compare to 基准分支并准备异步重新比较。
    pub fn select_comparison_base(&self, base_id: String) -> Option<HistoryComparisonTicket> {
        let (old_cancel, ticket, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            guard.comparison_base = Some(base_id);
            let old_cancel = guard.comparison_cancel.take();
            guard.comparison_generation = guard.comparison_generation.saturating_add(1);
            let ticket = prepare_base_comparison_locked(&mut guard);
            guard.revision = guard.revision.saturating_add(1);
            (old_cancel, ticket, (guard.revision, guard.commits.len()))
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(event_payload);
        ticket
    }

    /// 根据当前选中的本地分支与 Compare Branches 开关准备异步比较票据。
    pub fn prepare_base_comparison(&self) -> Option<HistoryComparisonTicket> {
        let (old_cancel, ticket, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            let old_cancel = guard.comparison_cancel.take();
            guard.comparison_generation = guard.comparison_generation.saturating_add(1);
            let ticket = prepare_base_comparison_locked(&mut guard);
            guard.revision = guard.revision.saturating_add(1);
            (old_cancel, ticket, (guard.revision, guard.commits.len()))
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(event_payload);
        ticket
    }

    /// 在 Tokio 后台读取分叉点与双向分支比较结果，不持锁修改状态机。
    pub async fn prepare_comparison_read(
        &self,
        runner: &GitRunner,
        ticket: &HistoryComparisonTicket,
        outer_cancel: &CancelToken,
    ) -> PreparedHistoryComparison {
        let mut unique_targets: Vec<RepositoryReference> = Vec::new();

        if let Some(base) = &ticket.base {
            unique_targets.push(base.clone());
        }

        if let Some(parent) = &ticket.parent
            && !unique_targets.iter().any(|item| item.id == parent.id)
        {
            unique_targets.push(parent.clone());
        }

        let mut results: HashMap<String, HistoryBaseComparison> = HashMap::new();

        for other in unique_targets {
            if ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
                return PreparedHistoryComparison {
                    results,
                    cancelled: true,
                };
            }

            if let Some(compared) = await_with_outer_cancel(
                outer_cancel,
                &ticket.cancel,
                compare_branch_with_other(runner, &ticket.branch, &other, (*ticket.cancel).clone()),
            )
            .await
            {
                results.insert(other.id.clone(), compared);
            }
        }

        PreparedHistoryComparison {
            results,
            cancelled: false,
        }
    }

    /// 在主线程同步提交分叉点与双向分支比较结果，更新 `parent_commit` 位标记并发布事件。
    pub fn commit_comparison_read(
        &self,
        ticket: &HistoryComparisonTicket,
        prepared: &PreparedHistoryComparison,
        cancelled: bool,
    ) -> HistoryComparisonOutcome {
        let (outcome, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");

            if guard
                .comparison_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.comparison_cancel = None;
            }

            let expected_branch = Some(ticket.branch.id.as_str());
            let expected_base = ticket.base.as_ref().map(|item| item.id.as_str());
            let expected_parent = ticket.parent.as_ref().map(|item| item.id.as_str());

            let current_branch = selected_local_branch_locked(&guard);
            let current_base = guard
                .base_comparison
                .as_ref()
                .map(|comp| comp.base.id.as_str());
            let current_parent = guard
                .parent_comparison
                .as_ref()
                .map(|comp| comp.base.id.as_str());

            let still_matches = guard.generation == ticket.generation
                && guard.comparison_generation == ticket.comparison_generation
                && !prepared.cancelled
                && !cancelled
                && !ticket.cancel.is_cancelled()
                && current_branch.as_ref().map(|item| item.id.as_str()) == expected_branch
                && current_base == expected_base
                && current_parent == expected_parent;

            if !still_matches {
                return HistoryComparisonOutcome::stale();
            }

            guard.base_comparison = ticket.base.as_ref().and_then(|item| {
                let mut compared = prepared.results.get(&item.id)?.clone();
                compared.is_parent = expected_parent == Some(item.id.as_str());
                Some(compared)
            });

            guard.parent_comparison = ticket.parent.as_ref().and_then(|item| {
                let mut compared = prepared.results.get(&item.id)?.clone();
                compared.is_parent = true;
                Some(compared)
            });

            recompute_commit_flags_locked(&mut guard);
            guard.revision = guard.revision.saturating_add(1);
            let payload = (guard.revision, guard.commits.len());

            let outcome = HistoryComparisonOutcome {
                applied: true,
                base_comparison: guard.base_comparison.clone(),
                parent_comparison: guard.parent_comparison.clone(),
            };

            (outcome, payload)
        };

        self.emit(event_payload);
        outcome
    }

    /// 在主线程清理已取消或中断的分支比较取消令牌。
    pub fn fail_comparison_read(&self, ticket: &HistoryComparisonTicket) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard.generation == ticket.generation
            && guard.comparison_generation == ticket.comparison_generation
            && guard
                .comparison_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.comparison_cancel = None;
        }
    }

    /// 异步读取分叉点与双向分支比较结果，并在选择仍匹配时写入状态机与更新 `parent_commit` 位标记。
    pub async fn execute_load_comparison(
        &self,
        runner: &GitRunner,
        ticket: HistoryComparisonTicket,
        outer_cancel: &CancelToken,
    ) -> HistoryComparisonOutcome {
        let prepared = self
            .prepare_comparison_read(runner, &ticket, outer_cancel)
            .await;

        self.commit_comparison_read(&ticket, &prepared, outer_cancel.is_cancelled())
    }

    /// 读出提交在给定历史范围里的排位是否在慢查找阈值之内，以及是否可达。
    pub async fn lookup_position(
        id: &str,
        roots: &[String],
        query: &HistoryQuerySpec,
        runner: &GitRunner,
        cancel: CancelToken,
    ) -> Result<(bool, bool), HistoryError> {
        let history = RepositoryHistory::new(runner.clone());

        let position = history
            .position(
                id,
                roots,
                query,
                HISTORY_SLOW_LOOKUP_THRESHOLD,
                cancel.clone(),
            )
            .await?;

        if position.is_some() {
            return Ok((true, true));
        }

        let reachable = history.contains(id, roots, cancel).await?;
        Ok((false, reachable))
    }

    /// 回到历史中的提交前先核对它在全部历史里的位置；核对期间不修改列表与选择。
    pub fn confirm_lookup(
        &self,
        id: &str,
        default_query: &HistoryQuerySpec,
        has_search_conditions: bool,
    ) -> HistoryLookupCheckAction {
        let (old_cancel, action) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");

            if guard.released_lookup.as_deref() == Some(id) {
                return HistoryLookupCheckAction::ProceedImmediately;
            }

            let old_cancel = cancel_lookup_check_locked(&mut guard);

            if guard.selected_references.is_empty()
                && !has_search_conditions
                && !guard.query.is_searching()
                && guard.commits.contains_id(id)
            {
                return_lookup_action(
                    old_cancel,
                    HistoryLookupCheckAction::ReleaseAndProceed { id: id.to_owned() },
                )
            } else if guard.snapshot.is_none() {
                guard.pending_lookup_id = Some(id.to_owned());
                return_lookup_action(old_cancel, HistoryLookupCheckAction::PendingSnapshot)
            } else {
                let cancel = Arc::new(CancelToken::new());
                guard.lookup_check_cancel = Some(Arc::clone(&cancel));

                let ticket = HistoryLookupCheckTicket {
                    request: guard.lookup_check_request,
                    generation: guard.generation,
                    id: id.to_owned(),
                    roots: all_history_roots_locked(&guard),
                    query: default_query.clone(),
                    cancel,
                };

                return_lookup_action(
                    old_cancel,
                    HistoryLookupCheckAction::CheckPosition { ticket },
                )
            }
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        action
    }

    /// 在 Tokio 后台查询提交排位与可达性，不持锁修改状态机。
    pub async fn prepare_lookup_position(
        &self,
        runner: &GitRunner,
        ticket: &HistoryLookupCheckTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedHistoryLookupPosition, HistoryError> {
        let (is_within_threshold, is_reachable) = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            Self::lookup_position(
                &ticket.id,
                &ticket.roots,
                &ticket.query,
                runner,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(PreparedHistoryLookupPosition {
            is_within_threshold,
            is_reachable,
        })
    }

    /// 在主线程同步提交 `confirm_lookup` 位置核对结果。
    pub fn commit_lookup_check(
        &self,
        ticket: &HistoryLookupCheckTicket,
        prepared: Option<&PreparedHistoryLookupPosition>,
        cancelled: bool,
    ) -> HistoryLookupPositionOutcome {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard
            .lookup_check_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.lookup_check_cancel = None;
        }

        if guard.lookup_check_request != ticket.request || ticket.cancel.is_cancelled() || cancelled
        {
            return HistoryLookupPositionOutcome::Stale;
        }

        let Some(prepared) = prepared else {
            return HistoryLookupPositionOutcome::ProceedDirectly;
        };

        if !prepared.is_reachable {
            return HistoryLookupPositionOutcome::ProceedDirectly;
        }

        if prepared.is_within_threshold {
            return HistoryLookupPositionOutcome::ReleaseAndProceed {
                id: ticket.id.clone(),
            };
        }

        HistoryLookupPositionOutcome::AskSlowLookup {
            request: ticket.request,
            short_id: short_hash(&ticket.id),
        }
    }

    /// 在主线程清理已取消的位置核对取消令牌。
    pub fn fail_lookup_check(&self, ticket: &HistoryLookupCheckTicket) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard.lookup_check_request == ticket.request
            && guard
                .lookup_check_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.lookup_check_cancel = None;
        }
    }

    /// 异步执行 `confirm_lookup` 发放的位置核对票据并返回放行或确认决策。
    pub async fn execute_lookup_check(
        &self,
        runner: &GitRunner,
        ticket: HistoryLookupCheckTicket,
        outer_cancel: &CancelToken,
    ) -> HistoryLookupPositionOutcome {
        let prepared = self
            .prepare_lookup_position(runner, &ticket, outer_cancel)
            .await
            .ok();

        self.commit_lookup_check(&ticket, prepared.as_ref(), outer_cancel.is_cancelled())
    }

    /// 检查给定核对请求序号是否仍有效（用于用户点击慢查找同意按钮后校验）。
    pub fn is_lookup_check_current(&self, request: u64) -> bool {
        self.inner
            .lock()
            .expect("history engine lock poisoned")
            .lookup_check_request
            == request
    }

    /// 在主线程同步提交列表内部查找位置核对结果。
    pub fn commit_page_lookup_position(
        &self,
        ticket: &HistoryLookupCheckTicket,
        prepared: &PreparedHistoryLookupPosition,
        cancelled: bool,
    ) -> HistoryPageLookupOutcome {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard
            .page_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.page_cancel = None;
        }

        let still_valid = guard.generation == ticket.generation
            && guard.page_generation == ticket.request
            && !ticket.cancel.is_cancelled()
            && !cancelled;

        if !still_valid {
            return HistoryPageLookupOutcome::Stale;
        }

        guard.is_loading = false;

        if !prepared.is_reachable {
            let short_id = short_hash(&ticket.id);
            guard.lookup = None;
            guard.lookup_not_found_short_id = Some(short_id.clone());
            return HistoryPageLookupOutcome::NotFound { short_id };
        }

        if prepared.is_within_threshold {
            guard.lookup_confirmed = true;

            if let Some(page_ticket) =
                prepare_next_page_locked(&mut guard, Some(1000), false, 0, true)
            {
                return HistoryPageLookupOutcome::LoadNextPage {
                    ticket: page_ticket,
                };
            }

            return HistoryPageLookupOutcome::Stale;
        }

        guard.lookup = None;

        HistoryPageLookupOutcome::AskSlowLookup {
            id: ticket.id.clone(),
            short_id: short_hash(&ticket.id),
            generation: guard.generation,
        }
    }

    /// 在主线程同步处理列表内部查找位置核对失败或取消；返回是否仍归属当前代次。
    pub fn fail_page_lookup_position(
        &self,
        ticket: &HistoryLookupCheckTicket,
        cancelled: bool,
    ) -> bool {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard
            .page_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.page_cancel = None;
        }

        let still_valid =
            guard.generation == ticket.generation && guard.page_generation == ticket.request;

        if !still_valid {
            return false;
        }

        guard.is_loading = false;

        if !cancelled && !ticket.cancel.is_cancelled() {
            guard.lookup = None;
        }

        true
    }

    /// 异步执行列表内部查找位置核对，并在代次匹配时结算后续动作。
    pub async fn execute_page_lookup_position(
        &self,
        runner: &GitRunner,
        ticket: HistoryLookupCheckTicket,
        outer_cancel: &CancelToken,
    ) -> Result<HistoryPageLookupOutcome, HistoryError> {
        match self
            .prepare_lookup_position(runner, &ticket, outer_cancel)
            .await
        {
            Ok(prepared) => Ok(self.commit_page_lookup_position(
                &ticket,
                &prepared,
                outer_cancel.is_cancelled(),
            )),

            Err(err) => {
                self.fail_page_lookup_position(&ticket, outer_cancel.is_cancelled());
                Err(err)
            }
        }
    }

    /// 用户在列表慢查找弹窗中同意续载后恢复查找状态并发放 1000 条扩大加载票据。
    pub fn confirm_slow_lookup_in_list(
        &self,
        id: &str,
        expected_generation: u64,
    ) -> HistoryContinueLookupAction {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard.lookup.is_some() || guard.generation != expected_generation {
            return HistoryContinueLookupAction::None;
        }

        guard.lookup = Some(id.to_owned());
        guard.lookup_confirmed = true;
        continue_lookup_locked(&mut guard)
    }

    /// 标记当前正在执行放行步骤的提交哈希，使步骤内的 `locate` 免去重复核对与询问。
    pub fn set_released_lookup(&self, id: Option<String>) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.released_lookup = id;
    }

    /// 作废进行中的位置核对，取消在途命令并递增请求序号。
    pub fn cancel_lookup_check(&self) {
        let old_cancel = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            cancel_lookup_check_locked(&mut guard)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }
    }

    /// 推进查找流程：已加载则定位滚动、到达末尾则报未找到、已确认则按 1000 条续载、否则核对排位。
    pub fn continue_lookup(&self) -> HistoryContinueLookupAction {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        continue_lookup_locked(&mut guard)
    }

    /// 在历史中定位指定提交：退回全部历史并选中该提交，决定是否需重载或补读变更集。
    pub fn locate(&self, id: &str, has_search_conditions: bool) -> HistoryLocateOutcome {
        let (outcome, cancels, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            guard.lookup = Some(id.to_owned());
            guard.lookup_not_found_short_id = None;
            guard.lookup_confirmed = guard.released_lookup.as_deref() == Some(id);

            let mut references_outcome = None;
            let mut should_reload_commits = has_search_conditions;
            let mut cancels = Vec::new();

            if !guard.selected_references.is_empty() {
                let old_selected_ids = guard.selected_ids.clone();
                switch_selected_references_locked(&mut guard, HashSet::new());
                let ids_changed = guard.selected_ids != old_selected_ids;

                if ids_changed {
                    cancels.extend(clear_commit_details_locked(&mut guard));
                }

                references_outcome = Some(super::HistorySelectReferencesOutcome {
                    changed: true,
                    selected_references: Vec::new(),
                    selected_ids_changed: ids_changed,
                    selected_ids: guard.selected_ids.iter().cloned().collect(),
                    pending_scroll: guard.pending_scroll,
                });
                should_reload_commits = true;
            }

            let target_ids: HashSet<String> = [id.to_owned()].into_iter().collect();
            let selected_ids_changed = guard.selected_ids != target_ids;

            if selected_ids_changed {
                guard.selected_ids = target_ids;
                cancels.extend(clear_commit_details_locked(&mut guard));
            }

            let should_load_changes = selected_commit_id_locked(&guard).is_some();

            let continue_lookup_action = if should_reload_commits {
                HistoryContinueLookupAction::None
            } else {
                continue_lookup_locked(&mut guard)
            };

            guard.revision = guard.revision.saturating_add(1);
            let payload = (guard.revision, guard.commits.len());

            let outcome = HistoryLocateOutcome {
                references_outcome,
                should_reload_commits,
                selected_ids_changed,
                should_load_changes,
                continue_lookup_action,
            };

            (outcome, cancels, payload)
        };

        cancel_tokens(cancels);
        self.emit(event_payload);
        outcome
    }

    /// 从文件视图回到某个提交：记录 `revealed_commit`、打开整页详情并定位。
    pub fn reveal_commit(
        &self,
        commit: HistoryCommit,
        has_search_conditions: bool,
    ) -> HistoryLocateOutcome {
        let commit_id = commit.id.clone();

        {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            guard.revealed_commit = Some(commit);
            guard.shows_commit_page = true;
        }

        self.locate(&commit_id, has_search_conditions)
    }

    /// 清空未找到提交短哈希提示。
    pub fn clear_lookup_not_found(&self) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.lookup_not_found_short_id = None;
    }

    /// 列表滚动到目标提交后清空 `scroll_target`。
    pub fn clear_scroll_target(&self) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.scroll_target = None;
    }
}

/// 在持锁状态下准备基准 / 父分支比较票据，更新 `base_comparison` / `parent_comparison` 并重算位标记。
pub(super) fn prepare_base_comparison_locked(
    guard: &mut HistoryStateInner,
) -> Option<HistoryComparisonTicket> {
    let branch = selected_local_branch_locked(guard);

    let Some(branch) = branch.filter(|_| !guard.query.is_searching()) else {
        guard.base_comparison = None;
        guard.parent_comparison = None;
        recompute_commit_flags_locked(guard);
        return None;
    };

    let snapshot = guard.snapshot.as_ref();

    let parent = snapshot.and_then(|snap| {
        let parent_id = snap.metadata.get(&branch.id)?.parent.as_deref()?;
        snap.references
            .iter()
            .find(|r| r.id == parent_id && r.object_type == "commit")
            .cloned()
    });

    let base = if compares_branches_locked(guard) {
        guard
            .comparison_base
            .as_deref()
            .and_then(|id| {
                snapshot.and_then(|snap| {
                    snap.references
                        .iter()
                        .find(|r| r.id == id && r.is_local())
                        .cloned()
                })
            })
            .or_else(|| default_base_locked(guard, &branch))
    } else {
        None
    };

    let parent_id = parent.as_ref().map(|item| item.id.as_str());

    guard.base_comparison = base.as_ref().map(|target_base| {
        let is_parent = parent_id == Some(target_base.id.as_str());
        keep_comparison(
            guard.base_comparison.take(),
            &branch,
            target_base,
            is_parent,
        )
    });

    guard.parent_comparison = parent.as_ref().map(|target_parent| {
        keep_comparison(guard.parent_comparison.take(), &branch, target_parent, true)
    });

    recompute_commit_flags_locked(guard);

    if base.is_none() && parent.is_none() {
        return None;
    }

    let cancel = Arc::new(CancelToken::new());
    guard.comparison_cancel = Some(Arc::clone(&cancel));

    Some(HistoryComparisonTicket {
        generation: guard.generation,
        comparison_generation: guard.comparison_generation,
        branch,
        base,
        parent,
        cancel,
    })
}

/// 在持锁状态下推进当前查找流程。
pub(super) fn continue_lookup_locked(guard: &mut HistoryStateInner) -> HistoryContinueLookupAction {
    if guard.is_loading || guard.snapshot.is_none() {
        return HistoryContinueLookupAction::None;
    }

    let Some(lookup_id) = guard.lookup.clone() else {
        return HistoryContinueLookupAction::None;
    };

    if let Some(index) = guard.commits.index_of(&lookup_id) {
        guard.lookup = None;
        guard.scroll_target = Some(lookup_id.clone());
        let commit = guard.commits.commit_at(index);

        if guard.shows_commit_page
            && guard.selected_ids.len() == 1
            && guard.selected_ids.contains(&lookup_id)
            && let Some(found) = commit.clone()
        {
            guard.revealed_commit = Some(found);
        }

        let should_load_changes = guard.selected_ids.len() == 1
            && guard.selected_ids.contains(&lookup_id)
            && guard.changes.is_empty()
            && !guard.is_loading_changes
            && !guard.has_changes_failure;

        return HistoryContinueLookupAction::Found {
            id: lookup_id,
            commit,
            should_load_changes,
        };
    }

    if !guard.has_more {
        let short_id = short_hash(&lookup_id);
        guard.lookup = None;
        guard.lookup_not_found_short_id = Some(short_id.clone());
        return HistoryContinueLookupAction::NotFound { short_id };
    }

    if guard.lookup_confirmed
        && let Some(ticket) = prepare_next_page_locked(guard, Some(1000), false, 0, true)
    {
        return HistoryContinueLookupAction::LoadNextPage { ticket };
    }

    let cancel = Arc::new(CancelToken::new());
    guard.is_loading = true;
    guard.page_cancel = Some(Arc::clone(&cancel));

    HistoryContinueLookupAction::CheckPosition {
        ticket: HistoryLookupCheckTicket {
            request: guard.page_generation,
            generation: guard.generation,
            id: lookup_id,
            roots: guard.roots.clone(),
            query: guard.query.clone(),
            cancel,
        },
    }
}

/// 读取持久化端口里的 Compare Branches 开关状态。
fn compares_branches_locked(guard: &HistoryStateInner) -> bool {
    guard
        .persistence
        .bool(HISTORY_COMPARES_BRANCHES_KEY)
        .unwrap_or(false)
}

/// 取当前单选且指向提交的本地分支。
fn selected_local_branch_locked(guard: &HistoryStateInner) -> Option<RepositoryReference> {
    if guard.selected_references.len() != 1 {
        return None;
    }

    let id = guard.selected_references.iter().next()?;
    let snapshot = guard.snapshot.as_ref()?;

    snapshot
        .references
        .iter()
        .find(|r| &r.id == id && r.is_local() && r.object_type == "commit")
        .cloned()
}

/// 按父分支、标准基准分支名顺序及引用字母序挑选默认基准分支。
fn default_base_locked(
    guard: &HistoryStateInner,
    branch: &RepositoryReference,
) -> Option<RepositoryReference> {
    let snapshot = guard.snapshot.as_ref()?;

    let locals: Vec<&RepositoryReference> = snapshot
        .references
        .iter()
        .filter(|r| r.is_local() && r.id != branch.id)
        .collect();

    if let Some(parent_id) = snapshot
        .metadata
        .get(&branch.id)
        .and_then(|meta| meta.parent.as_deref())
        && let Some(found) = locals.iter().find(|r| r.id == parent_id)
    {
        return Some((*found).clone());
    }

    for name in STANDARD_BASE_NAMES {
        let full = format!("refs/heads/{name}");

        if let Some(found) = locals.iter().find(|r| r.id == full) {
            return Some((*found).clone());
        }
    }

    locals.first().map(|item| (*item).clone())
}

/// 同一对分支与基准顶端均未变化时保留上一次分叉点，避免刷新时列表行闪烁。
fn keep_comparison(
    previous: Option<HistoryBaseComparison>,
    branch: &RepositoryReference,
    base: &RepositoryReference,
    is_parent: bool,
) -> HistoryBaseComparison {
    if let Some(mut prev) = previous
        && &prev.branch == branch
        && &prev.base == base
    {
        prev.is_parent = is_parent;
        return prev;
    }

    HistoryBaseComparison {
        branch: branch.clone(),
        base: base.clone(),
        fork_point: None,
        comparison: None,
        is_parent,
    }
}

/// 并发读取一对分支的分叉点与双向比较预览；失败时返回 `None`。
async fn compare_branch_with_other(
    runner: &GitRunner,
    branch: &RepositoryReference,
    base: &RepositoryReference,
    cancel: CancelToken,
) -> Option<HistoryBaseComparison> {
    let mut branches = HashMap::new();
    branches.insert(branch.id.clone(), branch.object_id.clone());

    let (fork_res, compare_res) = tokio::join!(
        comparison::fork_point(runner, &branch.object_id, &base.object_id, cancel.clone()),
        comparison::compare(runner, &branches, &base.object_id, cancel),
    );

    let fork_point = fork_res.ok()?;
    let mut compared = compare_res.ok()?;

    Some(HistoryBaseComparison {
        branch: branch.clone(),
        base: base.clone(),
        fork_point,
        comparison: compared.remove(&branch.id),
        is_parent: false,
    })
}

/// 作废正在进行的查找位置核对，返回需要取消的旧令牌。
fn cancel_lookup_check_locked(guard: &mut HistoryStateInner) -> Option<Arc<CancelToken>> {
    guard.pending_lookup_id = None;
    guard.lookup_check_request = guard.lookup_check_request.saturating_add(1);
    guard.lookup_check_cancel.take()
}

/// 打包取消令牌与核对决策结果。
fn return_lookup_action(
    old_cancel: Option<Arc<CancelToken>>,
    action: HistoryLookupCheckAction,
) -> (Option<Arc<CancelToken>>, HistoryLookupCheckAction) {
    (old_cancel, action)
}

/// 取 8 位短哈希。
fn short_hash(id: &str) -> String {
    id.chars().take(8).collect()
}
