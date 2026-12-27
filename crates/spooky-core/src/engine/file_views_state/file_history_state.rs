//! 单文件与目录文件历史时间线、分页、筛选与详情加载的无头状态机。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::file_views::{FileHistoryFilter, FileHistoryFilterScope, RepositoryFileViews};
use crate::git::{GitError, GitRunner};
use crate::history::commit::HISTORY_RECORD_STRIDE;
use crate::history::{CommitDiffRaw, CommitFileChange, DiffOptions, HistoryError, HistoryPageRaw};
use crate::references::ReferenceError;
use crate::references::branches;
use crate::runtime::CancelToken;

use super::super::history_suggestions::CompactHistoryStore;
use super::super::ports::PersistencePort;
use super::super::settings::EngineSettings;
use super::super::wire::generate_uuid_v4_upper;
use super::directory_state::FileHistoryDirectoryEngine;
use super::models::{
    FileHistoryDetailMode, FileHistoryDetailOutcome, FileHistoryDetailPrepareOutcome,
    FileHistoryDetailTicket, FileHistoryEventSink, FileHistoryFirstPageOutcome,
    FileHistoryFirstPageTicket, FileHistoryNextPageOutcome, FileHistoryNextPageTicket,
    FileHistoryReloadPrepareOutcome, FileHistoryResolvedRootOutcome, FileHistoryStateSnapshot,
    FileHistoryTarget, FileHistoryTargetTicket, FileRevisionContent, PreparedFileHistoryDetail,
    PreparedFileHistoryNextPage, PreparedFileHistoryTarget, run_with_cancel,
};

/// `FileHistoryStateEngine` 受互斥锁保护的内部状态。
struct FileHistoryInner {
    /// 读取分页大小与 Diff 选项的持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 当前查看的路径（树中存储的形式）；未打开时为 `None`。
    path: Option<String>,

    /// 时间线固定的 `HEAD` 提交哈希；`None` 表示空仓库或未打开。
    head: Option<String>,

    /// 已成功加载并反映到 `commits` 的 `HEAD` 提交哈希，用于重载失败后回退 `head` 以允许重试。
    loaded_head: Option<String>,

    /// 打开路径后是否已按 `HEAD` 确定树中存储路径。
    resolved_path: bool,

    /// 目标在 `HEAD` 中是否为子模块。
    is_submodule: bool,

    /// 紧凑字节缓冲中的已加载提交列表。
    commits: CompactHistoryStore,

    /// 符合条件的提交总数，读取完成前为 `None`。
    total_count: Option<usize>,

    /// 是否仍有下一页提交。
    has_more: bool,

    /// 时间线是否正在读取。
    is_loading: bool,

    /// 进行中的读取是否为 `HEAD` 移动引起的后台刷新。
    is_refreshing_commits: bool,

    /// 搜索框的匹配范围。
    scope: FileHistoryFilterScope,

    /// 停顿后生效的搜索关键词。
    search_text: String,

    /// 当前选中的提交完整哈希。
    selected_id: Option<String>,

    /// 详情显示补丁还是原文。
    detail_mode: FileHistoryDetailMode,

    /// 当前选中提交的单文件补丁。
    diff: Option<CommitDiffRaw>,

    /// 当前选中提交的文件原文。
    content: Option<FileRevisionContent>,

    /// 详情是否正在读取。
    is_loading_detail: bool,

    /// 详情最近一次是否失败。
    has_detail_failure: bool,

    /// 当前路径下按提交哈希缓存的对象能力。
    targets: HashMap<String, FileHistoryTarget>,

    /// 时间线可见行的对象能力读取取消令牌表。
    target_cancels: HashMap<String, Arc<CancelToken>>,

    /// 进行中的时间线分页取消令牌。
    page_cancel: Option<Arc<CancelToken>>,

    /// 进行中的详情读取取消令牌。
    detail_cancel: Option<Arc<CancelToken>>,

    /// 关闭、重读或换目标时递增的总代次。
    generation: u64,

    /// 当前详情请求身份 UUID，隔离同一提交的重试。
    detail_request: String,

    /// 自动刷新衍生的读取不触发交互提示。
    records_reads: bool,

    /// 单调递增的状态修订号。
    revision: u64,
}

impl FileHistoryInner {
    /// 创建空初始状态。
    fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            persistence,
            path: None,
            head: None,
            loaded_head: None,
            resolved_path: false,
            is_submodule: false,
            commits: CompactHistoryStore::new(),
            total_count: None,
            has_more: false,
            is_loading: false,
            is_refreshing_commits: false,
            scope: FileHistoryFilterScope::Message,
            search_text: String::new(),
            selected_id: None,
            detail_mode: FileHistoryDetailMode::Diff,
            diff: None,
            content: None,
            is_loading_detail: false,
            has_detail_failure: false,
            targets: HashMap::new(),
            target_cancels: HashMap::new(),
            page_cancel: None,
            detail_cancel: None,
            generation: 0,
            detail_request: generate_uuid_v4_upper(),
            records_reads: true,
            revision: 0,
        }
    }

    /// 构造当前生效的文件历史筛选条件。
    fn filter(&self) -> FileHistoryFilter {
        FileHistoryFilter::new(self.scope, self.search_text.clone())
    }
}

/// 单文件与目录文件历史无头状态机引擎。
pub struct FileHistoryStateEngine {
    /// 组合目录文件历史子状态机，与单文件详情互斥使用。
    pub directory: Arc<FileHistoryDirectoryEngine>,

    /// 受互斥锁保护的内部状态。
    inner: Mutex<FileHistoryInner>,

    /// 可选轻量标量状态变更回调。
    event_sink: Option<FileHistoryEventSink>,
}

impl FileHistoryStateEngine {
    /// 创建独立的文件历史无头状态机。
    pub fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            directory: Arc::new(FileHistoryDirectoryEngine::new(Arc::clone(&persistence))),
            inner: Mutex::new(FileHistoryInner::new(persistence)),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件回调的文件历史无头状态机。
    pub fn with_event_sink(
        persistence: Arc<dyn PersistencePort>,
        event_sink: FileHistoryEventSink,
    ) -> Self {
        Self {
            directory: Arc::new(FileHistoryDirectoryEngine::new(Arc::clone(&persistence))),
            inner: Mutex::new(FileHistoryInner::new(persistence)),
            event_sink: Some(event_sink),
        }
    }

    /// 更新读取分页大小与 Diff 选项的持久化端口。
    pub fn set_persistence(&self, persistence: Arc<dyn PersistencePort>) {
        self.directory.set_persistence(Arc::clone(&persistence));
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");
        guard.persistence = persistence;
    }

    /// 按需切片读取已加载提交的原始字节与 80 字节小端序描述符表。
    pub fn commits_slice(&self, offset: usize, limit: usize) -> HistoryPageRaw {
        let guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");
        guard.commits.slice_raw(offset, limit, guard.has_more)
    }

    /// 返回指定提交已缓存的对象能力（若有）。
    pub fn target(&self, commit_id: &str) -> Option<FileHistoryTarget> {
        self.inner
            .lock()
            .expect("file history engine lock poisoned")
            .targets
            .get(commit_id)
            .cloned()
    }

    /// 返回当前已缓存的全部提交对象能力映射。
    pub fn targets(&self) -> HashMap<String, FileHistoryTarget> {
        self.inner
            .lock()
            .expect("file history engine lock poisoned")
            .targets
            .clone()
    }

    /// 返回当前选中提交的单文件补丁（若有）。
    pub fn diff(&self) -> Option<CommitDiffRaw> {
        self.inner
            .lock()
            .expect("file history engine lock poisoned")
            .diff
            .clone()
    }

    /// 返回当前选中提交的文件原文（若有）。
    pub fn content(&self) -> Option<FileRevisionContent> {
        self.inner
            .lock()
            .expect("file history engine lock poisoned")
            .content
            .clone()
    }

    /// 返回当前选中提交对应的纯值单文件补丁描述符字段 `(commit_id, file)`。
    pub fn detail_descriptor(&self) -> Option<(String, CommitFileChange)> {
        let guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");
        let commit_id = guard.selected_id.as_ref()?;

        if !guard.commits.contains_id(commit_id) {
            return None;
        }

        let path = guard.path.as_ref()?;
        Some((
            commit_id.clone(),
            RepositoryFileViews::synthetic_change(path),
        ))
    }

    /// 返回文件历史状态只读标量与轻量集合快照。
    pub fn snapshot(&self) -> FileHistoryStateSnapshot {
        let guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        let selected_commit = guard
            .selected_id
            .as_deref()
            .and_then(|id| guard.commits.index_of(id))
            .and_then(|index| guard.commits.commit_at(index));

        FileHistoryStateSnapshot {
            generation: guard.generation,
            revision: guard.revision,
            path: guard.path.clone(),
            head: guard.head.clone(),
            is_submodule: guard.is_submodule,
            loaded_commit_count: guard.commits.len(),
            total_count: guard.total_count,
            has_more: guard.has_more,
            is_loading: guard.is_loading,
            is_refreshing_commits: guard.is_refreshing_commits,
            scope: guard.scope,
            search_text: guard.search_text.clone(),
            selected_id: guard.selected_id.clone(),
            selected_commit,
            detail_mode: guard.detail_mode,
            is_loading_detail: guard.is_loading_detail,
            has_detail_failure: guard.has_detail_failure,
            has_diff: guard.diff.is_some(),
            has_content: guard.content.is_some(),
            records_reads: guard.records_reads,
        }
    }

    /// 打开一个文件或目录的历史，先重置旧状态再签发首屏加载票据。
    pub fn open(&self, path: &str, head: Option<&str>) -> FileHistoryReloadPrepareOutcome {
        self.close();

        let (outcome, event_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");
            guard.path = Some(path.to_owned());
            guard.head = head.map(str::to_owned);

            let (cancels, outcome, payload) = prepare_reload_locked(&mut guard, true, false);
            debug_assert!(cancels.is_empty());
            (outcome, payload)
        };

        self.emit(event_payload);
        outcome
    }

    /// 刷新后 `HEAD` 与时间线起点不同时触发后台重读；路径为空或 `HEAD` 未变时返回 `None`。
    pub fn update_head(
        &self,
        head: Option<&str>,
        records: bool,
    ) -> Option<FileHistoryReloadPrepareOutcome> {
        let (cancels, outcome, event_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");

            if guard.path.is_none() || guard.head.as_deref() == head {
                return None;
            }

            guard.head = head.map(str::to_owned);
            guard.resolved_path = false;
            guard.is_submodule = false;

            prepare_reload_locked(&mut guard, records, true)
        };

        cancel_tokens(cancels);

        if outcome.head_missing {
            self.directory.close();
        }

        self.emit(event_payload);
        Some(outcome)
    }

    /// 更新搜索范围，返回是否发生实际变化。
    pub fn set_scope(&self, scope: FileHistoryFilterScope) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard.scope == scope {
            return false;
        }

        guard.scope = scope;
        true
    }

    /// 更新生效的搜索关键词，返回是否发生实际变化。
    pub fn set_search_text(&self, text: String) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard.search_text == text {
            return false;
        }

        guard.search_text = text;
        true
    }

    /// 更新选中的提交哈希，返回是否发生实际变化。
    pub fn set_selected_id(&self, id: Option<String>) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard.selected_id == id {
            return false;
        }

        guard.selected_id = id;
        true
    }

    /// 更新详情显示模式，返回是否发生实际变化。
    pub fn set_detail_mode(&self, mode: FileHistoryDetailMode) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard.detail_mode == mode {
            return false;
        }

        guard.detail_mode = mode;
        true
    }

    /// 同步准备按当前条件重载时间线第一页与提交总数。
    pub fn prepare_reload(
        &self,
        records: bool,
        refreshing: bool,
    ) -> FileHistoryReloadPrepareOutcome {
        if !refreshing {
            self.directory.close();
        }

        let (cancels, outcome, event_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");
            prepare_reload_locked(&mut guard, records, refreshing)
        };

        cancel_tokens(cancels);

        if outcome.head_missing {
            self.directory.close();
        }

        self.emit(event_payload);
        outcome
    }

    /// 异步解析树中真实存储路径与筛选起点哈希。
    pub async fn execute_resolve_root(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryFirstPageTicket,
        outer_cancel: &CancelToken,
    ) -> Result<FileHistoryResolvedRootOutcome, HistoryError> {
        let views = RepositoryFileViews::new(runner.clone());

        run_with_cancel(outer_cancel, &ticket.cancel, async {
            let (resolved_path, entry) = FileHistoryTarget::resolve_path(
                &ticket.path,
                &ticket.head,
                &views,
                ticket.resolve,
                &ticket.cancel,
            )
            .await?;

            let trimmed = ticket.filter.trimmed_text();
            let is_hash_lookup =
                ticket.filter.scope == FileHistoryFilterScope::Hash && !trimmed.is_empty();

            let root = if is_hash_lookup {
                match branches::resolve(runner, trimmed, (*ticket.cancel).clone()).await {
                    Ok(oid) => Some(oid),

                    // 输入的不是有效提交时视为没有匹配结果，不按失败报错。
                    Err(ReferenceError::Git(git)) if !git.is_cancelled() => None,
                    Err(ReferenceError::Git(git)) => return Err(HistoryError::Git(git)),
                    Err(ReferenceError::Ssh(ssh)) => return Err(HistoryError::Ssh(ssh)),
                    Err(ReferenceError::MalformedOutput(ctx)) => {
                        return Err(HistoryError::MalformedOutput(ctx));
                    }
                    Err(_) => return Err(HistoryError::InvalidQuery),
                }
            } else {
                Some(ticket.head.clone())
            };

            Ok(FileHistoryResolvedRootOutcome {
                resolved_path,
                entry,
                root,
                is_hash_lookup,
            })
        })
        .await
    }

    /// 异步按 `1000` 条上限分批读取并拼满首屏 `limit` 条提交。
    pub async fn execute_first_page(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryFirstPageTicket,
        resolved_path: &str,
        root: &str,
        is_hash_lookup: bool,
        outer_cancel: &CancelToken,
    ) -> Result<HistoryPageRaw, HistoryError> {
        let views = RepositoryFileViews::new(runner.clone());

        run_with_cancel(outer_cancel, &ticket.cancel, async {
            if is_hash_lookup {
                let mut page = views
                    .page_raw(
                        resolved_path,
                        root,
                        &ticket.filter,
                        0,
                        1,
                        (*ticket.cancel).clone(),
                    )
                    .await?;
                page.has_more = false;
                return Ok(page);
            }

            let mut store = CompactHistoryStore::new();
            let mut has_more = true;

            while has_more && store.len() < ticket.limit {
                let chunk_limit = (ticket.limit - store.len()).min(1000);
                let page = views
                    .page_raw(
                        resolved_path,
                        root,
                        &ticket.filter,
                        store.len(),
                        chunk_limit,
                        (*ticket.cancel).clone(),
                    )
                    .await?;

                has_more = page.has_more;
                let added = page.records.len() / HISTORY_RECORD_STRIDE;
                store.append_raw(page);

                if added == 0 {
                    break;
                }
            }

            Ok(store.slice_raw(0, store.len(), has_more))
        })
        .await
    }

    /// 异步统计指定起点下符合筛选条件的文件历史总提交数。
    pub async fn execute_count(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryFirstPageTicket,
        resolved_path: &str,
        root: &str,
        outer_cancel: &CancelToken,
    ) -> Result<u64, HistoryError> {
        let views = RepositoryFileViews::new(runner.clone());

        run_with_cancel(outer_cancel, &ticket.cancel, async {
            views
                .count(
                    resolved_path,
                    root,
                    &ticket.filter,
                    (*ticket.cancel).clone(),
                )
                .await
                .map_err(Into::into)
        })
        .await
    }

    /// 校验代次与取消状态后写入第一页与总数结果，保留仍在结果中的选中提交。
    pub fn apply_first_page(
        &self,
        ticket: &FileHistoryFirstPageTicket,
        resolved_path: String,
        submodule: Option<bool>,
        page: HistoryPageRaw,
        total_count: usize,
    ) -> FileHistoryFirstPageOutcome {
        let (cancels, outcome, event_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");

            if guard
                .page_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.page_cancel = None;
            }

            if guard.generation != ticket.generation || ticket.cancel.is_cancelled() {
                return FileHistoryFirstPageOutcome::stale(resolved_path);
            }

            guard.is_loading = false;
            guard.is_refreshing_commits = false;

            let same_path = guard
                .path
                .as_deref()
                .is_some_and(|current| current.as_bytes() == resolved_path.as_bytes());

            let cancels: Vec<Arc<CancelToken>> = if same_path {
                Vec::new()
            } else {
                guard.targets.clear();
                guard
                    .target_cancels
                    .drain()
                    .map(|(_, cancel)| cancel)
                    .collect()
            };

            guard.path = Some(resolved_path.clone());
            guard.loaded_head = Some(ticket.head.clone());
            guard.resolved_path = true;

            if let Some(is_sub) = submodule {
                guard.is_submodule = is_sub;
            }

            let incoming_count = page.records.len() / HISTORY_RECORD_STRIDE;
            let commits_modified = guard.commits.raw_bytes() != page.raw_bytes.as_slice()
                || guard.commits.len() != incoming_count;

            let emitted_page = if commits_modified {
                guard.commits.replace_raw(page.clone());
                Some(page)
            } else {
                None
            };

            guard.has_more = emitted_page
                .as_ref()
                .map_or(guard.has_more, |item| item.has_more);

            if !commits_modified {
                guard.has_more = page_has_more_fallback(guard.has_more, &emitted_page);
            }

            guard.total_count = Some(total_count);

            let kept = guard
                .selected_id
                .as_ref()
                .filter(|id| guard.commits.contains_id(id))
                .cloned();
            let target = kept.or_else(|| guard.commits.id_at(0).map(str::to_owned));
            let selected_id_changed = target != guard.selected_id;

            if selected_id_changed {
                guard.selected_id = target.clone();
            }

            let detail_refreshing = !selected_id_changed && ticket.refreshing && same_path;
            let detail_records = if selected_id_changed {
                true
            } else {
                ticket.records
            };

            guard.revision = guard.revision.saturating_add(1);

            let outcome = FileHistoryFirstPageOutcome {
                applied: true,
                path: resolved_path,
                is_submodule: guard.is_submodule,
                commits_modified,
                page: emitted_page,
                has_more: guard.has_more,
                total_count,
                selected_id_changed,
                selected_id: target,
                detail_refreshing,
                should_load_detail: true,
                detail_records,
            };

            (
                cancels,
                outcome,
                Some((guard.revision, guard.commits.len())),
            )
        };

        cancel_tokens(cancels);

        if let Some(payload) = event_payload {
            self.emit(payload);
        }

        outcome
    }

    /// 兼容无 `emitted_page` 时直接记录 `page.has_more` 的应用入口。
    pub fn apply_first_page_with_has_more(
        &self,
        ticket: &FileHistoryFirstPageTicket,
        resolved_path: String,
        submodule: Option<bool>,
        page: HistoryPageRaw,
        total_count: usize,
    ) -> FileHistoryFirstPageOutcome {
        let next_has_more = page.has_more;
        let mut outcome =
            self.apply_first_page(ticket, resolved_path, submodule, page, total_count);

        if outcome.applied && !outcome.commits_modified {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");
            guard.has_more = next_has_more;
            outcome.has_more = next_has_more;
        }

        outcome
    }

    /// 在首屏加载失败时清除进行中标记并保留代次隔离。
    pub fn finish_reload_failed(&self, ticket: &FileHistoryFirstPageTicket) -> bool {
        let event_payload = {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");

            if guard
                .page_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.page_cancel = None;
            }

            if guard.generation != ticket.generation || ticket.cancel.is_cancelled() {
                return false;
            }

            guard.is_loading = false;
            guard.is_refreshing_commits = false;

            // 首屏重载失败时若当前 `head` 尚未加载成功，则回退到已加载的 `loaded_head` 以允许相同 `HEAD` 再次重试。
            if guard.head.as_deref() == Some(ticket.head.as_str())
                && guard.loaded_head.as_deref() != Some(ticket.head.as_str())
            {
                guard.head = guard.loaded_head.clone();
            }

            guard.revision = guard.revision.saturating_add(1);
            (guard.revision, guard.commits.len())
        };

        self.emit(event_payload);
        true
    }

    /// 无头一站式执行时间线首屏重载（供 Rust 单元测试与无头调用方使用）。
    pub async fn execute_reload(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryFirstPageTicket,
        outer_cancel: &CancelToken,
    ) -> Result<FileHistoryFirstPageOutcome, HistoryError> {
        let resolved = match self
            .execute_resolve_root(runner, ticket, outer_cancel)
            .await
        {
            Ok(resolved) => resolved,

            Err(err) => {
                self.finish_reload_failed(ticket);
                return Err(err);
            }
        };

        let Some(root) = resolved.root else {
            let empty = HistoryPageRaw {
                raw_bytes: Vec::new(),
                records: Vec::new(),
                has_more: false,
            };

            return Ok(self.apply_first_page_with_has_more(
                ticket,
                resolved.resolved_path,
                resolved.entry.map(|item| item.is_submodule()),
                empty,
                0,
            ));
        };

        let (page_res, count_res) = if resolved.is_hash_lookup {
            let page_res = self
                .execute_first_page(
                    runner,
                    ticket,
                    &resolved.resolved_path,
                    &root,
                    true,
                    outer_cancel,
                )
                .await;

            let count_res = page_res
                .as_ref()
                .map(|page| (page.records.len() / HISTORY_RECORD_STRIDE) as u64)
                .map_err(|err| err.clone());

            (page_res, count_res)
        } else {
            tokio::join!(
                self.execute_first_page(
                    runner,
                    ticket,
                    &resolved.resolved_path,
                    &root,
                    false,
                    outer_cancel,
                ),
                self.execute_count(runner, ticket, &resolved.resolved_path, &root, outer_cancel),
            )
        };

        match (page_res, count_res) {
            (Ok(page), Ok(total)) => Ok(self.apply_first_page_with_has_more(
                ticket,
                resolved.resolved_path,
                resolved.entry.map(|item| item.is_submodule()),
                page,
                total as usize,
            )),

            (Err(err), _) | (_, Err(err)) => {
                self.finish_reload_failed(ticket);
                Err(err)
            }
        }
    }

    /// 同步申请下一页加载票据；正在加载、无下一页或处于非空 `Hash` 筛选时返回 `None`。
    pub fn prepare_next_page(&self) -> Option<FileHistoryNextPageTicket> {
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard.is_loading || !guard.has_more {
            return None;
        }

        let filter = guard.filter();

        if guard.scope == FileHistoryFilterScope::Hash && !filter.trimmed_text().is_empty() {
            return None;
        }

        let path = guard.path.clone()?;
        let head = guard.head.clone()?;
        let offset = guard.commits.len();
        let limit = configured_page_size(guard.persistence.as_ref());
        let cancel = Arc::new(CancelToken::new());
        guard.page_cancel = Some(Arc::clone(&cancel));
        guard.is_loading = true;

        Some(FileHistoryNextPageTicket {
            generation: guard.generation,
            path,
            head,
            filter,
            offset,
            limit,
            cancel,
        })
    }

    /// 在 Tokio 后台读取文件历史下一页原始页，不持锁修改状态机。
    pub async fn prepare_next_page_read(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryNextPageTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedFileHistoryNextPage, HistoryError> {
        let views = RepositoryFileViews::new(runner.clone());

        let page = run_with_cancel(
            outer_cancel,
            &ticket.cancel,
            views.page_raw(
                &ticket.path,
                &ticket.head,
                &ticket.filter,
                ticket.offset,
                ticket.limit,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(PreparedFileHistoryNextPage { page })
    }

    /// 在主线程同步提交文件历史下一页并追加到紧凑提交存储。
    pub fn commit_next_page_read(
        &self,
        ticket: &FileHistoryNextPageTicket,
        prepared: &PreparedFileHistoryNextPage,
        cancelled: bool,
    ) -> FileHistoryNextPageOutcome {
        let (outcome, event_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");

            if guard
                .page_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.page_cancel = None;
            }

            if guard.generation != ticket.generation {
                return FileHistoryNextPageOutcome::stale();
            }

            guard.is_loading = false;

            if ticket.cancel.is_cancelled() || cancelled {
                return FileHistoryNextPageOutcome::stale();
            }

            let page = prepared.page.clone();
            let slice_offset = guard.commits.len();
            let has_more = page.has_more;
            guard.commits.append_raw(page.clone());
            let slice_count = guard.commits.len().saturating_sub(slice_offset);
            guard.has_more = has_more;
            guard.revision = guard.revision.saturating_add(1);

            let outcome = FileHistoryNextPageOutcome {
                applied: true,
                slice_offset,
                slice_count,
                has_more,
                page: Some(page),
            };

            (outcome, (guard.revision, guard.commits.len()))
        };

        self.emit(event_payload);
        outcome
    }

    /// 在主线程同步处理文件历史下一页失败或取消；返回是否仍归属当前代次。
    pub fn fail_next_page_read(&self, ticket: &FileHistoryNextPageTicket) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard
            .page_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.page_cancel = None;
        }

        if guard.generation != ticket.generation {
            return false;
        }

        guard.is_loading = false;
        true
    }

    /// 异步加载下一页并追加到紧凑提交存储。
    pub async fn execute_next_page(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryNextPageTicket,
        outer_cancel: &CancelToken,
    ) -> Result<FileHistoryNextPageOutcome, HistoryError> {
        match self
            .prepare_next_page_read(runner, ticket, outer_cancel)
            .await
        {
            Ok(prepared) => {
                Ok(self.commit_next_page_read(ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let still_current = self.fail_next_page_read(ticket);

                if !still_current || ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
                    return Ok(FileHistoryNextPageOutcome::stale());
                }

                Err(err)
            }
        }
    }

    /// 同步准备加载当前选中提交的详情。
    pub fn prepare_load_detail(
        &self,
        show_large: bool,
        records: bool,
        refreshing: bool,
    ) -> FileHistoryDetailPrepareOutcome {
        if !refreshing {
            self.directory.close();
        }

        let (old_cancel, outcome, event_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");
            let old_cancel = guard.detail_cancel.take();
            guard.detail_request = generate_uuid_v4_upper();

            if !refreshing {
                guard.diff = None;
                guard.content = None;
                guard.has_detail_failure = false;
                guard.is_loading_detail = false;
            }

            let selected_commit = guard
                .selected_id
                .as_deref()
                .and_then(|id| guard.commits.index_of(id))
                .and_then(|index| guard.commits.commit_at(index));

            let Some(commit) = selected_commit else {
                guard.revision = guard.revision.saturating_add(1);

                let payload = (guard.revision, guard.commits.len());
                let outcome = FileHistoryDetailPrepareOutcome {
                    cleared: !refreshing,
                    ticket: None,
                };

                return finish_prepare_detail(old_cancel, outcome, payload, self);
            };

            let Some(path) = guard.path.clone() else {
                guard.revision = guard.revision.saturating_add(1);

                let payload = (guard.revision, guard.commits.len());
                let outcome = FileHistoryDetailPrepareOutcome {
                    cleared: !refreshing,
                    ticket: None,
                };

                return finish_prepare_detail(old_cancel, outcome, payload, self);
            };

            let effective_show_large = show_large
                || (refreshing && guard.diff.as_ref().is_some_and(|d| d.parsed_diff.is_some()));

            if !refreshing {
                guard.is_loading_detail = true;
            }

            let settings = EngineSettings::load(guard.persistence.as_ref());

            let diff_options = DiffOptions {
                context_lines: i32::try_from(settings.diff_options.context_lines)
                    .unwrap_or(i32::MAX),
                shows_entire_file: settings.diff_options.shows_entire_file,
                ignores_whitespace: settings.diff_options.ignores_whitespace,
            };

            let cancel = Arc::new(CancelToken::new());
            guard.detail_cancel = Some(Arc::clone(&cancel));
            guard.revision = guard.revision.saturating_add(1);

            let ticket = FileHistoryDetailTicket {
                generation: guard.generation,
                detail_request: guard.detail_request.clone(),
                path,
                commit,
                mode: guard.detail_mode,
                diff_options,
                warning_kilobytes: settings.diff_warning_kilobytes.max(0) as usize,
                show_large: effective_show_large,
                records,
                refreshing,
                cancel,
            };

            let outcome = FileHistoryDetailPrepareOutcome {
                cleared: !refreshing,
                ticket: Some(ticket),
            };

            (old_cancel, outcome, (guard.revision, guard.commits.len()))
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(event_payload);
        outcome
    }

    /// 在 Tokio 后台读取所选提交的对象能力与详情数据，不持锁修改状态机。
    pub async fn prepare_detail_read(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryDetailTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedFileHistoryDetail, HistoryError> {
        let scoped_runner = runner.allowing_interaction(ticket.records);

        run_with_cancel(outer_cancel, &ticket.cancel, async {
            let target = FileHistoryTarget::load(
                &ticket.path,
                None,
                &ticket.commit.id,
                ticket.commit.parents.first().map(String::as_str),
                &scoped_runner,
                &ticket.cancel,
            )
            .await?;

            let mut payload = PreparedFileHistoryDetail {
                target,
                diff: None,
                content: None,
                files: None,
            };

            if payload.target.needs_directory_diff()
                && (ticket.mode == FileHistoryDetailMode::Diff || !payload.target.allows_content())
            {
                payload.files = Some(
                    FileHistoryTarget::directory_changes(
                        &ticket.path,
                        &ticket.commit.id,
                        &scoped_runner,
                        &ticket.cancel,
                    )
                    .await?,
                );
            } else if ticket.mode == FileHistoryDetailMode::Raw {
                let views = RepositoryFileViews::new(scoped_runner);
                payload.content = Some(
                    FileRevisionContent::load(
                        &ticket.path,
                        &ticket.commit.id,
                        &views,
                        &ticket.cancel,
                    )
                    .await?,
                );
            } else {
                let views = RepositoryFileViews::new(scoped_runner);
                payload.diff = Some(
                    views
                        .diff(
                            &ticket.path,
                            &ticket.commit.id,
                            &ticket.diff_options,
                            ticket.warning_kilobytes,
                            ticket.show_large,
                            (*ticket.cancel).clone(),
                        )
                        .await?,
                );
            }

            Ok(payload)
        })
        .await
    }

    /// 在主线程同步提交所选提交详情读取结果并在同请求身份下写入差异字段。
    pub fn commit_detail_read(
        &self,
        ticket: &FileHistoryDetailTicket,
        prepared: &PreparedFileHistoryDetail,
        cancelled: bool,
    ) -> FileHistoryDetailOutcome {
        let (outcome, open_directory, event_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");

            if guard
                .detail_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.detail_cancel = None;
            }

            let still_valid = guard.generation == ticket.generation
                && guard.detail_request == ticket.detail_request
                && !ticket.cancel.is_cancelled()
                && !cancelled;

            if !still_valid {
                return FileHistoryDetailOutcome::stale(ticket.commit.id.clone());
            }

            guard.is_loading_detail = false;
            guard
                .targets
                .insert(ticket.commit.id.clone(), prepared.target.clone());

            if !prepared.target.allows_content() && guard.detail_mode == FileHistoryDetailMode::Raw
            {
                guard.detail_mode = FileHistoryDetailMode::Diff;
                guard.revision = guard.revision.saturating_add(1);

                let outcome = FileHistoryDetailOutcome {
                    applied: true,
                    commit_id: ticket.commit.id.clone(),
                    target: Some(prepared.target.clone()),
                    switched_to_diff: true,
                    diff_modified: false,
                    diff: None,
                    content_modified: false,
                    content: None,
                    failure_cleared: false,
                    directory_opened: false,
                };

                (outcome, None, (guard.revision, guard.commits.len()))
            } else {
                let diff_modified = guard.diff != prepared.diff;

                if diff_modified {
                    guard.diff = prepared.diff.clone();
                }

                let content_modified = guard.content != prepared.content;

                if content_modified {
                    guard.content = prepared.content.clone();
                }

                let failure_cleared = guard.has_detail_failure;
                guard.has_detail_failure = false;
                guard.revision = guard.revision.saturating_add(1);

                let outcome = FileHistoryDetailOutcome {
                    applied: true,
                    commit_id: ticket.commit.id.clone(),
                    target: Some(prepared.target.clone()),
                    switched_to_diff: false,
                    diff_modified,
                    diff: if diff_modified {
                        prepared.diff.clone()
                    } else {
                        None
                    },
                    content_modified,
                    content: if content_modified {
                        prepared.content.clone()
                    } else {
                        None
                    },
                    failure_cleared,
                    directory_opened: false,
                };

                (
                    outcome,
                    prepared.files.clone(),
                    (guard.revision, guard.commits.len()),
                )
            }
        };

        let mut final_outcome = outcome;

        if let Some(files) = open_directory {
            let needs_open = self.directory.commit_id().as_deref()
                != Some(ticket.commit.id.as_str())
                || self.directory.files() != files;

            if needs_open {
                self.directory
                    .open(ticket.commit.clone(), files, ticket.records);
                final_outcome.directory_opened = true;
            }
        }

        self.emit(event_payload);
        final_outcome
    }

    /// 在主线程同步处理所选提交详情读取失败或取消；返回是否应向界面报告错误。
    pub fn fail_detail_read(&self, ticket: &FileHistoryDetailTicket, cancelled: bool) -> bool {
        let dir_has_commit = self.directory.has_commit();

        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard
            .detail_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.detail_cancel = None;
        }

        let still_valid =
            guard.generation == ticket.generation && guard.detail_request == ticket.detail_request;

        if !still_valid {
            return false;
        }

        guard.is_loading_detail = false;

        if cancelled || ticket.cancel.is_cancelled() {
            return false;
        }

        if !ticket.refreshing
            || (guard.diff.is_none() && guard.content.is_none() && !dir_has_commit)
        {
            guard.has_detail_failure = true;
        }

        true
    }

    /// 异步执行所选提交的详情读取并在同请求身份下写入差异字段。
    pub async fn execute_load_detail(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryDetailTicket,
        outer_cancel: &CancelToken,
    ) -> Result<FileHistoryDetailOutcome, HistoryError> {
        match self.prepare_detail_read(runner, ticket, outer_cancel).await {
            Ok(prepared) => {
                if ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
                    self.fail_detail_read(ticket, true);
                    return Err(HistoryError::Git(GitError::cancelled(&[])));
                }

                Ok(self.commit_detail_read(ticket, &prepared, false))
            }

            Err(err) => {
                let is_cancelled = ticket.cancel.is_cancelled()
                    || outer_cancel.is_cancelled()
                    || matches!(&err, HistoryError::Git(git) if git.is_cancelled());

                let still_valid = self.fail_detail_read(ticket, is_cancelled);

                if is_cancelled {
                    return Err(HistoryError::Git(GitError::cancelled(&[])));
                }

                if !still_valid {
                    return Ok(FileHistoryDetailOutcome::stale(ticket.commit.id.clone()));
                }

                Err(err)
            }
        }
    }

    /// 为时间线可见行申请对象能力准备票据（已缓存或正在读取时返回 `None`）。
    pub fn prepare_target(&self, commit_id: &str) -> Option<FileHistoryTargetTicket> {
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard.targets.contains_key(commit_id) || guard.target_cancels.contains_key(commit_id) {
            return None;
        }

        let path = guard.path.clone()?;
        let index = guard.commits.index_of(commit_id)?;
        let commit = guard.commits.commit_at(index)?;
        let cancel = Arc::new(CancelToken::new());
        guard
            .target_cancels
            .insert(commit_id.to_owned(), Arc::clone(&cancel));

        Some(FileHistoryTargetTicket {
            generation: guard.generation,
            path,
            commit,
            records: guard.records_reads,
            cancel,
        })
    }

    /// 在 Tokio 后台读取时间线行的对象能力，不持锁修改状态机。
    pub async fn prepare_target_read(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryTargetTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedFileHistoryTarget, HistoryError> {
        let scoped_runner = runner.allowing_interaction(ticket.records);

        let target = run_with_cancel(
            outer_cancel,
            &ticket.cancel,
            FileHistoryTarget::load(
                &ticket.path,
                None,
                &ticket.commit.id,
                ticket.commit.parents.first().map(String::as_str),
                &scoped_runner,
                &ticket.cancel,
            ),
        )
        .await?;

        Ok(PreparedFileHistoryTarget { target })
    }

    /// 在主线程同步提交时间线行的对象能力并写入缓存。
    pub fn commit_target_read(
        &self,
        ticket: &FileHistoryTargetTicket,
        prepared: &PreparedFileHistoryTarget,
        cancelled: bool,
    ) -> Option<FileHistoryTarget> {
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard
            .target_cancels
            .get(&ticket.commit.id)
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.target_cancels.remove(&ticket.commit.id);
        }

        if guard.generation != ticket.generation || ticket.cancel.is_cancelled() || cancelled {
            return None;
        }

        guard
            .targets
            .insert(ticket.commit.id.clone(), prepared.target.clone());
        Some(prepared.target.clone())
    }

    /// 在主线程清理时间线行对象能力读取的取消令牌。
    pub fn fail_target_read(&self, ticket: &FileHistoryTargetTicket) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("file history engine lock poisoned");

        if guard
            .target_cancels
            .get(&ticket.commit.id)
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.target_cancels.remove(&ticket.commit.id);
        }

        guard.generation == ticket.generation
    }

    /// 异步读取时间线行的对象能力并按代次写入缓存。
    pub async fn execute_prepare_target(
        &self,
        runner: &GitRunner,
        ticket: &FileHistoryTargetTicket,
        outer_cancel: &CancelToken,
    ) -> Result<Option<FileHistoryTarget>, HistoryError> {
        match self.prepare_target_read(runner, ticket, outer_cancel).await {
            Ok(prepared) => {
                Ok(self.commit_target_read(ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let still_current = self.fail_target_read(ticket);

                if !still_current || ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
                    return Ok(None);
                }

                Err(err)
            }
        }
    }

    /// 关闭文件历史：取消全部读取任务、关闭目录状态机并清空全部结果与条件。
    pub fn close(&self) {
        self.directory.close();

        let (cancels, event_payload) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file history engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.detail_request = generate_uuid_v4_upper();

            let mut cancels = Vec::new();

            if let Some(cancel) = guard.page_cancel.take() {
                cancels.push(cancel);
            }

            if let Some(cancel) = guard.detail_cancel.take() {
                cancels.push(cancel);
            }

            cancels.extend(guard.target_cancels.drain().map(|(_, cancel)| cancel));

            guard.targets.clear();
            guard.path = None;
            guard.head = None;
            guard.loaded_head = None;
            guard.resolved_path = false;
            guard.is_submodule = false;
            guard.commits.clear();
            guard.total_count = None;
            guard.has_more = false;
            guard.is_loading = false;
            guard.is_refreshing_commits = false;
            guard.search_text.clear();
            guard.scope = FileHistoryFilterScope::Message;
            guard.selected_id = None;
            guard.detail_mode = FileHistoryDetailMode::Diff;
            guard.diff = None;
            guard.content = None;
            guard.is_loading_detail = false;
            guard.has_detail_failure = false;
            guard.revision = guard.revision.saturating_add(1);

            (cancels, (guard.revision, 0))
        };

        cancel_tokens(cancels);
        self.emit(event_payload);
    }

    /// 触发轻量标量事件通知。
    fn emit(&self, payload: (u64, usize)) {
        if let Some(sink) = &self.event_sink {
            sink(payload.0, payload.1);
        }
    }
}

/// 在持锁状态下准备时间线首屏重载，返回需取消的令牌列表、同步结算结果与事件负载。
fn prepare_reload_locked(
    guard: &mut FileHistoryInner,
    records: bool,
    refreshing: bool,
) -> (
    Vec<Arc<CancelToken>>,
    FileHistoryReloadPrepareOutcome,
    (u64, usize),
) {
    let mut cancels = Vec::new();

    if let Some(cancel) = guard.page_cancel.take() {
        cancels.push(cancel);
    }

    if !refreshing {
        guard.generation = guard.generation.saturating_add(1);
        guard.detail_request = generate_uuid_v4_upper();

        if let Some(cancel) = guard.detail_cancel.take() {
            cancels.push(cancel);
        }

        cancels.extend(guard.target_cancels.drain().map(|(_, cancel)| cancel));
        guard.commits.clear();
        guard.total_count = None;
        guard.has_more = false;
        guard.diff = None;
        guard.content = None;
        guard.is_loading_detail = false;
        guard.has_detail_failure = false;
    }

    guard.records_reads = records;
    guard.is_loading = false;
    guard.is_refreshing_commits = false;

    let Some(path) = guard.path.clone() else {
        guard.revision = guard.revision.saturating_add(1);

        let outcome = FileHistoryReloadPrepareOutcome {
            refreshing,
            cleared: !refreshing,
            no_target: true,
            head_missing: false,
            selected_id_changed: false,
            ticket: None,
        };

        return (cancels, outcome, (guard.revision, guard.commits.len()));
    };

    let Some(head) = guard.head.clone() else {
        guard.generation = guard.generation.saturating_add(1);
        guard.detail_request = generate_uuid_v4_upper();

        if let Some(cancel) = guard.detail_cancel.take() {
            cancels.push(cancel);
        }

        cancels.extend(guard.target_cancels.drain().map(|(_, cancel)| cancel));
        guard.targets.clear();
        guard.loaded_head = None;
        guard.commits.clear();
        guard.total_count = Some(0);
        guard.has_more = false;
        guard.diff = None;
        guard.content = None;
        guard.is_loading_detail = false;
        guard.has_detail_failure = false;
        let selected_id_changed = guard.selected_id.take().is_some();
        guard.revision = guard.revision.saturating_add(1);

        let outcome = FileHistoryReloadPrepareOutcome {
            refreshing,
            cleared: true,
            no_target: false,
            head_missing: true,
            selected_id_changed,
            ticket: None,
        };

        return (cancels, outcome, (guard.revision, 0));
    };

    let page_size = configured_page_size(guard.persistence.as_ref());
    let limit = page_size.max(if refreshing { guard.commits.len() } else { 0 });
    let cancel = Arc::new(CancelToken::new());
    guard.page_cancel = Some(Arc::clone(&cancel));
    guard.is_loading = true;
    guard.is_refreshing_commits = refreshing;
    guard.revision = guard.revision.saturating_add(1);

    let ticket = FileHistoryFirstPageTicket {
        generation: guard.generation,
        path,
        head,
        filter: guard.filter(),
        resolve: !guard.resolved_path,
        limit,
        records,
        refreshing,
        cancel,
    };

    let outcome = FileHistoryReloadPrepareOutcome {
        refreshing,
        cleared: !refreshing,
        no_target: false,
        head_missing: false,
        selected_id_changed: false,
        ticket: Some(ticket),
    };

    (cancels, outcome, (guard.revision, guard.commits.len()))
}

/// 从持久化配置读取并校验历史每页条数。
fn configured_page_size(persistence: &dyn PersistencePort) -> usize {
    let configured = EngineSettings::load(persistence).history_page_size;

    if [100, 200, 500, 1000].contains(&configured) {
        configured as usize
    } else {
        100
    }
}

/// 取消旧详情令牌并发布轻量事件后返回详情准备结果。
fn finish_prepare_detail(
    old_cancel: Option<Arc<CancelToken>>,
    outcome: FileHistoryDetailPrepareOutcome,
    event_payload: (u64, usize),
    engine: &FileHistoryStateEngine,
) -> FileHistoryDetailPrepareOutcome {
    if let Some(cancel) = old_cancel {
        cancel.cancel();
    }

    engine.emit(event_payload);
    outcome
}

/// 当列表未替换时回退读取分页标记的辅助函数。
fn page_has_more_fallback(current: bool, emitted: &Option<HistoryPageRaw>) -> bool {
    emitted.as_ref().map_or(current, |item| item.has_more)
}

/// 批量触发取消令牌。
fn cancel_tokens(tokens: Vec<Arc<CancelToken>>) {
    for token in tokens {
        token.cancel();
    }
}
