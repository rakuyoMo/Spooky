//! 引用刷新合并、范围记忆与分页加载 / 提交总数统计无头逻辑。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::git::GitRunner;
use crate::history::{
    CommitGraph, HistoryError, HistoryPageRaw, HistoryQuerySpec, RepositoryHistory,
};
use crate::references::ReferenceError;
use crate::references::comparison::{self, ReferenceDivergence};
use crate::references::snapshot::{self, ReferenceSnapshot};
use crate::runtime::CancelToken;
use crate::working_copy::BranchStatus;

use super::super::history_suggestions::await_with_outer_cancel;
use super::super::settings::EngineSettings;
use super::compare_lookup::{continue_lookup_locked, prepare_base_comparison_locked};
use super::details::clear_commit_details_locked;
use super::{
    HISTORY_COUNT_LIMIT, HistoryApplyReferencesOutcome, HistoryCountOutcome, HistoryCountTicket,
    HistoryPageOutcome, HistoryPageTicket, HistoryReferenceReadResult,
    HistoryReferenceRefreshTicket, HistoryReloadPrepareOutcome, HistorySelectReferencesOutcome,
    HistoryStateEngine, HistoryStateInner, PendingReferenceRefresh, PreparedHistoryCount,
    PreparedHistoryPage, PreparedHistoryParentDivergences, PreparedHistoryReferenceRefresh,
    cancel_tokens, canonical_scope_key, recompute_commit_flags_locked, selected_commit_id_locked,
    sorted_vec,
};

impl HistoryStateEngine {
    /// 发起一次引用刷新；若当前已有引用读取在途，则合并保留最新请求并在读完后补刷。
    pub fn begin_reference_refresh(
        &self,
        branch_status: BranchStatus,
        reload: bool,
        records: bool,
    ) -> Option<HistoryReferenceRefreshTicket> {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard.reference_in_flight {
            let prev_reload = guard
                .pending_refresh
                .as_ref()
                .is_some_and(|pending| pending.reload);
            let prev_records = guard
                .pending_refresh
                .as_ref()
                .is_some_and(|pending| pending.records);

            guard.pending_refresh = Some(PendingReferenceRefresh {
                branch_status,
                reload: reload || prev_reload,
                records: records || prev_records,
            });
            return None;
        }

        guard.reference_in_flight = true;
        guard.needs_reload = guard.needs_reload || reload;

        let cancel = Arc::new(CancelToken::new());
        guard.reference_cancel = Some(Arc::clone(&cancel));

        Some(HistoryReferenceRefreshTicket {
            generation: guard.generation,
            branch_status,
            records,
            cancel,
        })
    }

    /// 在 Tokio 后台读取引用快照与上游双向计数，不持锁修改状态机。
    #[allow(clippy::result_large_err)]
    pub async fn prepare_reference_refresh(
        &self,
        runner: &GitRunner,
        ticket: &HistoryReferenceRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedHistoryReferenceRefresh, ReferenceError> {
        let snapshot = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            snapshot::snapshot(runner, (*ticket.cancel).clone()),
        )
        .await?;

        let divergence = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            comparison::divergences(runner, &snapshot.references, None, (*ticket.cancel).clone()),
        )
        .await?;

        Ok(PreparedHistoryReferenceRefresh {
            snapshot,
            divergence,
        })
    }

    /// 在主线程同步提交引用快照与上游双向计数读取结果。
    pub fn commit_reference_refresh(
        &self,
        ticket: &HistoryReferenceRefreshTicket,
        prepared: &PreparedHistoryReferenceRefresh,
        cancelled: bool,
    ) -> HistoryReferenceReadResult {
        let outcome = if cancelled || ticket.cancel.is_cancelled() {
            HistoryApplyReferencesOutcome::stale()
        } else {
            self.apply_references(
                ticket.generation,
                prepared.snapshot.clone(),
                prepared.divergence.clone(),
                ticket.branch_status.clone(),
                ticket.records,
            )
        };

        HistoryReferenceReadResult {
            outcome,
            snapshot: prepared.snapshot.clone(),
            divergence: prepared.divergence.clone(),
        }
    }

    /// 清理在途引用读取失败时的引用取消令牌（代次匹配且指针相等时生效）。
    pub fn fail_reference_refresh(&self, ticket: &HistoryReferenceRefreshTicket) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard.generation == ticket.generation
            && guard
                .reference_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.reference_cancel = None;
        }
    }

    /// 执行一次引用快照与上游双向计数读取，并在代次有效时写入状态机。
    #[allow(clippy::result_large_err)]
    pub async fn execute_reference_refresh(
        &self,
        runner: &GitRunner,
        ticket: &HistoryReferenceRefreshTicket,
        outer_cancel: &CancelToken,
    ) -> Result<HistoryReferenceReadResult, ReferenceError> {
        let prepared = self
            .prepare_reference_refresh(runner, ticket, outer_cancel)
            .await?;

        Ok(self.commit_reference_refresh(ticket, &prepared, outer_cancel.is_cancelled()))
    }

    /// 校验代次后应用读到的引用快照、上游计数与 `HEAD` 状态，校验恢复引用并剔除消失引用。
    pub fn apply_references(
        &self,
        generation: u64,
        snapshot: ReferenceSnapshot,
        divergence: HashMap<String, ReferenceDivergence>,
        branch_status: BranchStatus,
        records: bool,
    ) -> HistoryApplyReferencesOutcome {
        let (outcome, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");

            if guard.generation != generation {
                return HistoryApplyReferencesOutcome::stale();
            }

            let changed = guard.snapshot.as_ref() != Some(&snapshot)
                || guard.branch.as_ref().and_then(|b| b.oid.as_ref()) != branch_status.oid.as_ref();

            let conditions = snapshot::conditions(&snapshot.references, &snapshot.metadata, None);

            guard.snapshot = Some(snapshot);
            guard.branch = Some(branch_status);
            guard.divergence = divergence;
            guard.conditions = conditions.clone();

            let mut selected_references_changed = false;
            let mut restore_failed = false;

            // 恢复的引用在首个快照里已不存在时回到全部历史，并通知会话回退视图。
            if let Some(restored) = guard.restored_references.take() {
                let known = known_reference_set(guard.snapshot.as_ref());

                if !restored.is_subset(&known) {
                    restore_failed = true;
                    selected_references_changed |=
                        switch_selected_references_locked(&mut guard, HashSet::new());
                }
            }

            // 筛选中的引用被删除或修剪后仅保留仍在的引用。
            let remaining = existing_references_locked(&guard, &guard.selected_references);

            if remaining != guard.selected_references {
                selected_references_changed |=
                    switch_selected_references_locked(&mut guard, remaining);
            }

            let should_reload_commits = changed || guard.needs_reload;

            if should_reload_commits {
                guard.needs_reload = false;
            }

            let pending_lookup_id = guard.pending_lookup_id.take();
            guard.revision = guard.revision.saturating_add(1);
            let payload = (guard.revision, guard.commits.len());

            let outcome = HistoryApplyReferencesOutcome {
                applied: true,
                changed,
                should_reload_commits,
                reload_records: records,
                restore_failed,
                selected_references_changed,
                selected_references: sorted_vec(&guard.selected_references),
                pending_lookup_id,
                conditions,
            };

            (outcome, payload)
        };

        self.emit(event_payload);
        outcome
    }

    /// 在 Tokio 后台读取本地分支相对父分支的双向计数，不持锁修改状态机。
    pub async fn prepare_parent_divergences(
        &self,
        runner: &GitRunner,
        generation: u64,
        outer_cancel: &CancelToken,
    ) -> PreparedHistoryParentDivergences {
        let snapshot = {
            let guard = self.inner.lock().expect("history engine lock poisoned");

            if guard.generation != generation {
                return PreparedHistoryParentDivergences { parents: None };
            }

            guard.snapshot.clone()
        };

        let Some(snapshot) = snapshot else {
            return PreparedHistoryParentDivergences { parents: None };
        };

        let parents = comparison::divergences(
            runner,
            &snapshot.references,
            Some(snapshot.metadata),
            outer_cancel.clone(),
        )
        .await
        .ok();

        PreparedHistoryParentDivergences { parents }
    }

    /// 在主线程同步提交父分支双向计数；读取失败时清空并返回 `None`。
    pub fn commit_parent_divergences(
        &self,
        generation: u64,
        prepared: &PreparedHistoryParentDivergences,
        cancelled: bool,
    ) -> Option<HashMap<String, ReferenceDivergence>> {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard.generation != generation || cancelled {
            return None;
        }

        let parents = prepared.parents.clone().unwrap_or_default();
        guard.parent_divergence = parents.clone();
        Some(parents)
    }

    /// 异步读取本地分支相对父分支的双向计数；读取失败时清空并返回 `None`。
    pub async fn load_parent_divergences(
        &self,
        runner: &GitRunner,
        generation: u64,
        outer_cancel: &CancelToken,
    ) -> Option<HashMap<String, ReferenceDivergence>> {
        let prepared = self
            .prepare_parent_divergences(runner, generation, outer_cancel)
            .await;

        self.commit_parent_divergences(generation, &prepared, outer_cancel.is_cancelled())
    }

    /// 结束本次引用读取并在同一代次下原子取出待补刷请求（被 `suspend` / `close` 清空后返回 `None`）。
    pub fn finish_reference_refresh(
        &self,
        generation: u64,
    ) -> Option<HistoryReferenceRefreshTicket> {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard.generation != generation {
            return None;
        }

        guard.reference_in_flight = false;
        guard.reference_cancel = None;

        let pending = guard.pending_refresh.take()?;

        guard.reference_in_flight = true;
        guard.needs_reload = guard.needs_reload || pending.reload;

        let cancel = Arc::new(CancelToken::new());
        guard.reference_cancel = Some(Arc::clone(&cancel));

        Some(HistoryReferenceRefreshTicket {
            generation: guard.generation,
            branch_status: pending.branch_status,
            records: pending.records,
            cancel,
        })
    }

    /// 返回给定引用集合中仍在当前快照内的部分；还没有快照时原样返回。
    pub fn existing_references(&self, references: &HashSet<String>) -> HashSet<String> {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        existing_references_locked(&guard, references)
    }

    /// 切换选中的引用范围：保存离开范围的选区、加载目标范围上次记住的选区与待恢复滚动位置。
    pub fn select_references(&self, references: HashSet<String>) -> HistorySelectReferencesOutcome {
        let (outcome, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");

            if references == guard.selected_references {
                return HistorySelectReferencesOutcome {
                    changed: false,
                    selected_references: sorted_vec(&guard.selected_references),
                    selected_ids_changed: false,
                    selected_ids: guard.selected_ids.iter().cloned().collect(),
                    pending_scroll: guard.pending_scroll,
                };
            }

            let old_selected_ids = guard.selected_ids.clone();
            switch_selected_references_locked(&mut guard, references);
            let selected_ids_changed = guard.selected_ids != old_selected_ids;

            if selected_ids_changed {
                clear_commit_details_locked(&mut guard);
            }

            guard.revision = guard.revision.saturating_add(1);
            let payload = (guard.revision, guard.commits.len());

            let outcome = HistorySelectReferencesOutcome {
                changed: true,
                selected_references: sorted_vec(&guard.selected_references),
                selected_ids_changed,
                selected_ids: guard.selected_ids.iter().cloned().collect(),
                pending_scroll: guard.pending_scroll,
            };

            (outcome, payload)
        };

        self.emit(event_payload);
        outcome
    }

    /// 从侧边栏之外的入口选中引用并递增揭示计数。
    pub fn reveal_references(
        &self,
        references: HashSet<String>,
    ) -> (u64, HistorySelectReferencesOutcome) {
        let outcome = self.select_references(references);

        let requests = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            guard.reveal_requests = guard.reveal_requests.saturating_add(1);
            guard.reveal_requests
        };

        (requests, outcome)
    }

    /// 切回仓库时恢复分支与提交选区，并将 `pending_scroll` 置空、登记首个快照校验清单。
    pub fn restore(
        &self,
        references: HashSet<String>,
        commits: HashSet<String>,
    ) -> HistorySelectReferencesOutcome {
        let outcome = self.select_references(references.clone());

        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        let ids_changed = guard.selected_ids != commits;

        if ids_changed {
            guard.selected_ids = commits.clone();
            clear_commit_details_locked(&mut guard);
        }

        guard.pending_scroll = None;
        guard.restored_references = (!references.is_empty()).then_some(references);

        HistorySelectReferencesOutcome {
            changed: outcome.changed,
            selected_references: outcome.selected_references,
            selected_ids_changed: outcome.selected_ids_changed || ids_changed,
            selected_ids: commits.into_iter().collect(),
            pending_scroll: None,
        }
    }

    /// 记录指定引用范围的列表滚动位置。
    pub fn remember_scroll(&self, offset: f64, scope: &HashSet<String>) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        let key = canonical_scope_key(scope);
        guard.scope_memories.entry(key).or_default().scroll_offset = Some(offset);
    }

    /// 列表完成滚回后清空待恢复滚动偏移。
    pub fn clear_pending_scroll(&self) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        guard.pending_scroll = None;
    }

    /// 返回全部历史起点：指向提交的引用与 `HEAD` 指向的提交去重后排序。
    pub fn all_history_roots(&self) -> Vec<String> {
        let guard = self.inner.lock().expect("history engine lock poisoned");
        all_history_roots_locked(&guard)
    }

    /// 取消当前正在进行的分页或位置核对读取，保留已加载提交供继续滚动重试。
    pub fn cancel_page(&self) {
        let cancels = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            guard.page_generation = guard.page_generation.saturating_add(1);
            guard.is_loading = false;
            guard.is_refreshing_commits = false;

            let mut list = Vec::new();

            if let Some(cancel) = guard.page_cancel.take() {
                list.push(cancel);
            }

            if let Some(cancel) = guard.count_cancel.take() {
                list.push(cancel);
            }

            list
        };

        cancel_tokens(cancels);
    }

    /// 准备重载历史提交：取消旧分页与计数、计算固定起点与跟踪起点、同步准备首屏分页与计数票据。
    ///
    /// `refreshing == true` 时保留现有提交、提交图与计数直到后台新结果整体替换；
    /// `refreshing == false` 时立即清空现有列表与计数。
    pub fn prepare_reload_commits(
        &self,
        query: HistoryQuerySpec,
        refreshing: bool,
        records: bool,
    ) -> HistoryReloadPrepareOutcome {
        let (cancels, outcome, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");
            let mut cancels = Vec::new();

            if let Some(cancel) = guard.page_cancel.take() {
                cancels.push(cancel);
            }

            if let Some(cancel) = guard.count_cancel.take() {
                cancels.push(cancel);
            }

            if let Some(cancel) = guard.comparison_cancel.take() {
                cancels.push(cancel);
            }

            guard.page_generation = guard.page_generation.saturating_add(1);
            guard.comparison_generation = guard.comparison_generation.saturating_add(1);
            guard.is_loading = false;
            guard.is_refreshing_commits = false;
            guard.lookup_not_found_short_id = None;

            let mut cleared_commits = false;

            if !refreshing {
                guard.commit_count = None;
                guard.commits.clear();
                guard.graph_rows.clear();
                guard.commit_flags.clear();
                cleared_commits = true;
            }

            guard.query = query.clone();

            let comparison_ticket = prepare_base_comparison_locked(&mut guard);
            let (roots, tracking_roots) = compute_roots_locked(&guard);
            guard.roots = roots;
            guard.tracking_roots = if query.is_searching() {
                None
            } else {
                tracking_roots
            };

            guard.graph = CommitGraph::new();
            guard.has_more = !guard.roots.is_empty();

            if guard.roots.is_empty() {
                guard.commits.clear();
                guard.graph_rows.clear();
                guard.commit_flags.clear();
                cleared_commits = true;

                let selection_changed = !guard.selected_ids.is_empty();

                if selection_changed {
                    guard.selected_ids.clear();
                    clear_commit_details_locked(&mut guard);
                }

                guard.commit_count = guard.snapshot.as_ref().map(|_| 0);
                let continue_lookup_action = continue_lookup_locked(&mut guard);
                guard.revision = guard.revision.saturating_add(1);
                let payload = (guard.revision, 0);

                let outcome = HistoryReloadPrepareOutcome {
                    cleared_commits,
                    empty_roots: true,
                    selection_changed,
                    selected_ids: Vec::new(),
                    commit_count: guard.commit_count,
                    page_ticket: None,
                    count_ticket: None,
                    comparison_ticket,
                    continue_lookup_action,
                };

                return_with_cancels(cancels, outcome, payload)
            } else {
                let keeping = if refreshing { guard.commits.len() } else { 0 };
                let page_ticket =
                    prepare_next_page_locked(&mut guard, None, true, keeping, records);

                let count_cancel = Arc::new(CancelToken::new());
                guard.count_cancel = Some(Arc::clone(&count_cancel));

                let count_ticket = Some(HistoryCountTicket {
                    generation: guard.generation,
                    page_generation: guard.page_generation,
                    records,
                    roots: guard.roots.clone(),
                    query: guard.query.clone(),
                    cancel: count_cancel,
                });

                guard.revision = guard.revision.saturating_add(1);
                let payload = (guard.revision, guard.commits.len());

                let outcome = HistoryReloadPrepareOutcome {
                    cleared_commits,
                    empty_roots: false,
                    selection_changed: false,
                    selected_ids: guard.selected_ids.iter().cloned().collect(),
                    commit_count: guard.commit_count,
                    page_ticket,
                    count_ticket,
                    comparison_ticket,
                    continue_lookup_action: super::HistoryContinueLookupAction::None,
                };

                return_with_cancels(cancels, outcome, payload)
            }
        };

        cancel_tokens(cancels);
        self.emit(event_payload);
        outcome
    }

    /// 同步申请下一页提交加载票据；正在加载或无下一页时返回 `None`。
    pub fn prepare_next_page(
        &self,
        page_size: Option<usize>,
        replacing: bool,
        keeping: usize,
        records: bool,
    ) -> Option<HistoryPageTicket> {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");
        prepare_next_page_locked(&mut guard, page_size, replacing, keeping, records)
    }

    /// 在 Tokio 后台按每次最多 `1000` 条循环分页读取原始页，不持锁修改状态机。
    pub async fn prepare_load_page(
        &self,
        runner: &GitRunner,
        ticket: &HistoryPageTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedHistoryPage, HistoryError> {
        let service = RepositoryHistory::new(runner.clone());
        let mut pages: Vec<HistoryPageRaw> = Vec::new();
        let mut collected = 0usize;
        let mut has_more = true;

        while has_more && collected < ticket.limit {
            if ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
                return Ok(PreparedHistoryPage {
                    pages: Vec::new(),
                    has_more: false,
                    cancelled: true,
                });
            }

            let batch_limit = (ticket.limit - collected).min(1000);
            let batch_offset = ticket.offset + collected;

            let page = await_with_outer_cancel(
                outer_cancel,
                &ticket.cancel,
                service.page_raw(
                    &ticket.roots,
                    &ticket.query,
                    batch_offset,
                    batch_limit,
                    (*ticket.cancel).clone(),
                ),
            )
            .await?;

            let batch_count = page.records.len() / crate::history::HISTORY_RECORD_STRIDE;
            has_more = page.has_more;
            collected += batch_count;
            pages.push(page);
        }

        Ok(PreparedHistoryPage {
            pages,
            has_more,
            cancelled: false,
        })
    }

    /// 在主线程同步提交已读完的历史分页，原子更新提交缓冲、提交图、位标记与选区。
    pub fn commit_load_page(
        &self,
        ticket: &HistoryPageTicket,
        prepared: &PreparedHistoryPage,
        cancelled: bool,
    ) -> HistoryPageOutcome {
        let (outcome, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");

            if guard.generation != ticket.generation
                || guard.page_generation != ticket.page_generation
            {
                return HistoryPageOutcome::stale();
            }

            if guard
                .page_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.page_cancel = None;
            }

            let was_refreshing = guard.is_refreshing_commits;
            guard.is_loading = false;
            guard.is_refreshing_commits = false;

            if cancelled || prepared.cancelled || ticket.cancel.is_cancelled() {
                return HistoryPageOutcome::stale();
            }

            if ticket.replacing {
                guard.commits.clear();
                guard.graph_rows.clear();
                guard.graph = CommitGraph::new();
            }

            let slice_offset = guard.commits.len();

            for page in &prepared.pages {
                guard.commits.append_raw(page.clone());
            }

            let total_count = guard.commits.len();
            let slice_count = total_count.saturating_sub(slice_offset);

            // 非搜索态一次性增量推进整页提交图，消除逐提交跨 FFI 调用。
            if !guard.query.is_searching() {
                let first_parent_only = guard.query.first_parent_only;
                let inner = &mut *guard;
                let mut parents_buf: Vec<&str> = Vec::with_capacity(4);
                let mut new_rows = Vec::with_capacity(slice_count);

                for idx in slice_offset..total_count {
                    let Some(commit_id) = inner.commits.id_at(idx) else {
                        continue;
                    };

                    parents_buf.clear();
                    parents_buf.extend(inner.commits.parents_at(idx));

                    let row = inner
                        .graph
                        .append_slices(commit_id, &parents_buf, first_parent_only);
                    new_rows.push(row);
                }

                inner.graph_rows.extend(new_rows);
            }

            recompute_commit_flags_locked(&mut guard);
            guard.has_more = prepared.has_more;

            let (selection_changed, should_reload_changes) = if ticket.replacing {
                settle_selection_after_replace_locked(&mut guard, was_refreshing)
            } else {
                (false, false)
            };

            guard.revision = guard.revision.saturating_add(1);
            let payload = (guard.revision, total_count);

            let outcome = HistoryPageOutcome {
                applied: true,
                replacing: ticket.replacing,
                slice_offset,
                slice_count,
                total_count,
                has_more: prepared.has_more,
                selection_changed,
                selected_ids: guard.selected_ids.iter().cloned().collect(),
                should_reload_changes,
                continue_lookup_action: super::HistoryContinueLookupAction::None,
            };

            (outcome, payload)
        };

        self.emit(event_payload);
        outcome
    }

    /// 在主线程同步处理历史分页失败或被取消后的状态复位。
    pub fn fail_load_page(&self, ticket: &HistoryPageTicket, cancelled: bool) -> bool {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard.generation != ticket.generation || guard.page_generation != ticket.page_generation
        {
            return false;
        }

        if guard
            .page_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.page_cancel = None;
        }

        guard.is_loading = false;
        guard.is_refreshing_commits = false;

        if !cancelled && !ticket.cancel.is_cancelled() {
            guard.lookup = None;
        }

        true
    }

    /// 异步执行一轮分页读取（内部按每次最多 `1000` 条循环拼接满 `limit` 条或直到 `!has_more`），
    /// 读完后在锁内一次性写入并结算提交图、位标记与选区。
    pub async fn execute_load_page(
        &self,
        runner: &GitRunner,
        ticket: HistoryPageTicket,
        outer_cancel: &CancelToken,
    ) -> Result<HistoryPageOutcome, HistoryError> {
        match self.prepare_load_page(runner, &ticket, outer_cancel).await {
            Ok(prepared) => {
                Ok(self.commit_load_page(&ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                self.fail_load_page(&ticket, outer_cancel.is_cancelled());
                Err(err)
            }
        }
    }

    /// 在 Tokio 后台统计当前查询下的提交总数，不持锁修改状态机。
    pub async fn prepare_load_count(
        &self,
        runner: &GitRunner,
        ticket: &HistoryCountTicket,
        outer_cancel: &CancelToken,
    ) -> PreparedHistoryCount {
        if ticket.roots.is_empty() {
            return PreparedHistoryCount { count: None };
        }

        let service = RepositoryHistory::new(runner.clone());

        let count_result = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            service.count(
                &ticket.roots,
                &ticket.query,
                HISTORY_COUNT_LIMIT,
                (*ticket.cancel).clone(),
            ),
        )
        .await;

        PreparedHistoryCount {
            count: count_result.ok(),
        }
    }

    /// 在主线程同步提交总数统计结果并在代次仍匹配时写回。
    pub fn commit_load_count(
        &self,
        ticket: &HistoryCountTicket,
        prepared: &PreparedHistoryCount,
        cancelled: bool,
    ) -> HistoryCountOutcome {
        if ticket.roots.is_empty() {
            return HistoryCountOutcome {
                applied: false,
                count: None,
            };
        }

        let (outcome, event_payload) = {
            let mut guard = self.inner.lock().expect("history engine lock poisoned");

            if guard.generation != ticket.generation
                || guard.page_generation != ticket.page_generation
            {
                return HistoryCountOutcome {
                    applied: false,
                    count: None,
                };
            }

            if guard
                .count_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.count_cancel = None;
            }

            if cancelled || ticket.cancel.is_cancelled() {
                return HistoryCountOutcome {
                    applied: false,
                    count: None,
                };
            }

            guard.commit_count = prepared.count;
            guard.revision = guard.revision.saturating_add(1);

            let payload = (guard.revision, guard.commits.len());
            (
                HistoryCountOutcome {
                    applied: true,
                    count: prepared.count,
                },
                payload,
            )
        };

        self.emit(event_payload);
        outcome
    }

    /// 在主线程清理已取消或中断的提交总数统计取消令牌。
    pub fn fail_load_count(&self, ticket: &HistoryCountTicket) {
        let mut guard = self.inner.lock().expect("history engine lock poisoned");

        if guard.generation == ticket.generation
            && guard.page_generation == ticket.page_generation
            && guard
                .count_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.count_cancel = None;
        }
    }

    /// 异步执行提交总数统计并在代次仍匹配时写回。
    pub async fn execute_load_count(
        &self,
        runner: &GitRunner,
        ticket: HistoryCountTicket,
        outer_cancel: &CancelToken,
    ) -> HistoryCountOutcome {
        let prepared = self.prepare_load_count(runner, &ticket, outer_cancel).await;
        self.commit_load_count(&ticket, &prepared, outer_cancel.is_cancelled())
    }
}

/// 打包取消列表与返回结果，减少 `prepare_reload_commits` 重复返回代码。
fn return_with_cancels(
    cancels: Vec<Arc<CancelToken>>,
    outcome: HistoryReloadPrepareOutcome,
    payload: (u64, usize),
) -> (
    Vec<Arc<CancelToken>>,
    HistoryReloadPrepareOutcome,
    (u64, usize),
) {
    (cancels, outcome, payload)
}

/// 在已持锁状态切换选中引用并维护作用域记忆；选中集合实际变化时返回 `true`。
pub(super) fn switch_selected_references_locked(
    guard: &mut HistoryStateInner,
    new_references: HashSet<String>,
) -> bool {
    if new_references == guard.selected_references {
        return false;
    }

    let old_key = canonical_scope_key(&guard.selected_references);
    let new_key = canonical_scope_key(&new_references);

    guard.comparison_base = None;
    guard.scope_memories.entry(old_key).or_default().selection = guard.selected_ids.clone();

    guard.selected_references = new_references;

    let memory = guard.scope_memories.get(&new_key);
    guard.selected_ids = memory
        .map(|item| item.selection.clone())
        .unwrap_or_default();
    guard.pending_scroll = Some(memory.and_then(|item| item.scroll_offset).unwrap_or(0.0));

    true
}

/// 计算全部历史去重并排序后的提交起点列表。
pub(super) fn all_history_roots_locked(guard: &HistoryStateInner) -> Vec<String> {
    let mut roots = BTreeSet::new();

    if let Some(snapshot) = &guard.snapshot {
        for reference in &snapshot.references {
            if reference.object_type == "commit" {
                roots.insert(reference.object_id.clone());
            }
        }
    }

    if let Some(oid) = guard.branch.as_ref().and_then(|branch| branch.oid.as_ref()) {
        roots.insert(oid.clone());
    }

    roots.into_iter().collect()
}

/// 过滤在当前引用快照中仍然存在的引用集合。
fn existing_references_locked(
    guard: &HistoryStateInner,
    references: &HashSet<String>,
) -> HashSet<String> {
    if guard.snapshot.is_none() {
        return references.clone();
    }

    let known = known_reference_set(guard.snapshot.as_ref());
    references.intersection(&known).cloned().collect()
}

/// 构建当前快照中的已知引用名集合（含 `"HEAD"`）。
fn known_reference_set(snapshot: Option<&ReferenceSnapshot>) -> HashSet<String> {
    let mut known: HashSet<String> = snapshot
        .map(|snap| snap.references.iter().map(|r| r.id.clone()).collect())
        .unwrap_or_default();
    known.insert("HEAD".to_owned());
    known
}

/// 计算当前引用范围对应的起点列表与本地-上游跟踪哈希对。
fn compute_roots_locked(guard: &HistoryStateInner) -> (Vec<String>, Option<(String, String)>) {
    let references = guard
        .snapshot
        .as_ref()
        .map(|snap| snap.references.as_slice())
        .unwrap_or(&[]);

    if guard.selected_references.len() > 1 {
        let roots = references
            .iter()
            .filter(|r| guard.selected_references.contains(&r.id) && r.object_type == "commit")
            .map(|r| r.object_id.clone())
            .collect();

        return (roots, None);
    }

    if guard.selected_references.len() == 1
        && let Some(selected) = guard.selected_references.iter().next()
    {
        if selected != "HEAD" {
            let mut roots: Vec<String> = references
                .iter()
                .filter(|r| r.id == *selected && r.object_type == "commit")
                .map(|r| r.object_id.clone())
                .collect();

            let tracking = references
                .iter()
                .find(|r| r.id == *selected && r.is_local())
                .and_then(|local| {
                    local.upstream.as_ref().and_then(|upstream_id| {
                        references
                            .iter()
                            .find(|r| r.id == *upstream_id && r.object_type == "commit")
                            .map(|upstream| (local.object_id.clone(), upstream.object_id.clone()))
                    })
                });

            if let Some((_, upstream_oid)) = &tracking {
                roots.push(upstream_oid.clone());
            }

            return (roots, tracking);
        }

        let roots = guard
            .branch
            .as_ref()
            .and_then(|b| b.oid.as_ref())
            .map(|oid| vec![oid.clone()])
            .unwrap_or_default();

        return (roots, None);
    }

    (all_history_roots_locked(guard), None)
}

/// 在已持锁状态下准备下一页加载票据。
pub(super) fn prepare_next_page_locked(
    guard: &mut HistoryStateInner,
    page_size: Option<usize>,
    replacing: bool,
    keeping: usize,
    records: bool,
) -> Option<HistoryPageTicket> {
    if guard.is_loading || !guard.has_more {
        return None;
    }

    let offset = if replacing { 0 } else { guard.commits.len() };
    let default_size = EngineSettings::load(guard.persistence.as_ref()).history_page_size as usize;
    let limit = page_size.unwrap_or(default_size).max(keeping).max(1);

    guard.is_loading = true;
    guard.is_refreshing_commits = keeping > 0;

    let cancel = Arc::new(CancelToken::new());
    guard.page_cancel = Some(Arc::clone(&cancel));

    Some(HistoryPageTicket {
        generation: guard.generation,
        page_generation: guard.page_generation,
        offset,
        limit,
        replacing,
        keeping,
        records,
        roots: guard.roots.clone(),
        query: guard.query.clone(),
        cancel,
    })
}

/// 替换第 0 页后的提交选区结算：保持仍在列表里的选区，仅非刷新加载且选区为空时自动选中第一条。
fn settle_selection_after_replace_locked(
    guard: &mut HistoryStateInner,
    was_refreshing: bool,
) -> (bool, bool) {
    let mut retained: HashSet<String> = guard
        .selected_ids
        .iter()
        .filter(|id| {
            guard.commits.contains_id(id)
                || guard
                    .revealed_commit
                    .as_ref()
                    .is_some_and(|commit| &commit.id == *id)
                || guard.lookup.as_deref() == Some(id.as_str())
        })
        .cloned()
        .collect();

    if retained.is_empty()
        && !was_refreshing
        && guard.lookup.is_none()
        && let Some(first_id) = guard.commits.id_at(0)
    {
        retained.insert(first_id.to_owned());
    }

    if retained == guard.selected_ids {
        let should_reload_changes = selected_commit_id_locked(guard).is_some();
        return (false, should_reload_changes);
    }

    guard.selected_ids = retained;
    clear_commit_details_locked(guard);
    (true, false)
}
