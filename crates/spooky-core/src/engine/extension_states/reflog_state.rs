//! 引用日志紧凑 104 字节缓冲、分页加载、筛选搜索与三元组选区找回无头状态机。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::git::GitRunner;
use crate::history::HistoryError;
use crate::history::commit::{
    HistoryCommit, HistoryCommitIndex, decode_span, materialize_commit, slice_span,
};
use crate::history::reflog::{
    REFLOG_RECORD_STRIDE, ReflogEntry, ReflogEntryIndex, ReflogPageRaw, RepositoryReflog,
    encode_reflog_records,
};
use crate::runtime::CancelToken;

use super::super::history_state::HistoryStateEngine;
use super::super::history_suggestions::await_with_outer_cancel;
use super::super::ports::PersistencePort;
use super::super::wire::EngineRepositoryLocation;
use super::ExtensionStateEventSink;

/// 引用日志每页默认读取的记录数。
pub const REFLOG_PAGE_SIZE: usize = 30;

/// 连续字节缓冲区中的紧凑引用日志存储（每条 104 字节索引），避免跨 FFI 全量序列化大数组。
#[derive(Debug, Clone, Default)]
pub struct CompactReflogStore {
    /// 经 NUL 分隔的连续原始引用日志字节。
    raw_bytes: Vec<u8>,

    /// 每条引用日志在 `raw_bytes` 中的偏移与结束位置索引。
    indices: Vec<ReflogEntryIndex>,

    /// 记录位置 `id` 到缓冲下标的 O(1) 查找表。
    id_to_index: HashMap<u64, usize>,
}

impl CompactReflogStore {
    /// 创建空的紧凑引用日志存储。
    pub fn new() -> Self {
        Self::default()
    }

    /// 清空全部已缓存的引用日志字节与索引。
    pub fn clear(&mut self) {
        self.raw_bytes.clear();
        self.indices.clear();
        self.id_to_index.clear();
    }

    /// 返回当前已缓存的记录总条数。
    pub fn len(&self) -> usize {
        self.indices.len()
    }

    /// 返回缓存是否为空。
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// 用单页原始数据整体替换现有缓存。
    pub fn replace_raw(&mut self, page: ReflogPageRaw) {
        self.clear();
        self.append_raw(page);
    }

    /// 将一页原始字节与 104 字节定长描述符表追加到缓冲区末尾。
    pub fn append_raw(&mut self, page: ReflogPageRaw) {
        if page.records.is_empty() || !page.records.len().is_multiple_of(REFLOG_RECORD_STRIDE) {
            return;
        }

        let count = page.records.len() / REFLOG_RECORD_STRIDE;
        let base_byte = self.raw_bytes.len();

        let Ok(base_offset) = u32::try_from(base_byte) else {
            return;
        };

        if base_byte.saturating_add(page.raw_bytes.len()) > u32::MAX as usize {
            return;
        }

        self.indices.reserve(count);

        for i in 0..count {
            let mut index = decode_reflog_record_le(&page.records[i * REFLOG_RECORD_STRIDE..]);

            // 每条 `REFLOG_FORMAT` 记录均以提交正文 `%B` 后接的单个 NUL 结尾。
            let local_end = if i + 1 == count {
                page.raw_bytes.len()
            } else {
                (index.commit.message.0 as usize)
                    .saturating_add(index.commit.message.1 as usize)
                    .saturating_add(1)
                    .min(page.raw_bytes.len())
            };

            index.message.0 += base_offset;
            index.commit.id.0 += base_offset;
            index.commit.tree.0 += base_offset;
            index.commit.parents.0 += base_offset;
            index.commit.author.0 += base_offset;
            index.commit.author_email.0 += base_offset;
            index.commit.committer.0 += base_offset;
            index.commit.committer_email.0 += base_offset;
            index.commit.message.0 += base_offset;
            index.commit.record_end = base_byte + local_end;

            let target_idx = self.indices.len();
            self.id_to_index.entry(index.id).or_insert(target_idx);
            self.indices.push(index);
        }

        self.raw_bytes.extend_from_slice(&page.raw_bytes);
    }

    /// 按需切片 `[offset..min(offset + limit, len)]`，重定位字节偏移并输出紧凑 `ReflogPageRaw`。
    pub fn slice_raw(&self, offset: usize, limit: usize, has_more: bool) -> ReflogPageRaw {
        let total = self.indices.len();

        if offset >= total || limit == 0 {
            return ReflogPageRaw {
                raw_bytes: Vec::new(),
                records: Vec::new(),
                has_more,
            };
        }

        let end_idx = offset.saturating_add(limit).min(total);

        let start_byte = if offset == 0 {
            0
        } else {
            self.indices[offset - 1].commit.record_end
        };

        let end_byte = self.indices[end_idx - 1].commit.record_end;
        let raw_bytes = self.raw_bytes[start_byte..end_byte].to_vec();
        let delta = start_byte as u32;

        let rebased: Vec<ReflogEntryIndex> = self.indices[offset..end_idx]
            .iter()
            .map(|entry| ReflogEntryIndex {
                id: entry.id,
                date: entry.date,
                message: (entry.message.0 - delta, entry.message.1),
                commit: HistoryCommitIndex {
                    id: (entry.commit.id.0 - delta, entry.commit.id.1),
                    tree: (entry.commit.tree.0 - delta, entry.commit.tree.1),
                    parents: (entry.commit.parents.0 - delta, entry.commit.parents.1),
                    author: (entry.commit.author.0 - delta, entry.commit.author.1),
                    author_email: (
                        entry.commit.author_email.0 - delta,
                        entry.commit.author_email.1,
                    ),
                    author_timestamp: entry.commit.author_timestamp,
                    committer: (entry.commit.committer.0 - delta, entry.commit.committer.1),
                    committer_email: (
                        entry.commit.committer_email.0 - delta,
                        entry.commit.committer_email.1,
                    ),
                    commit_timestamp: entry.commit.commit_timestamp,
                    message: (entry.commit.message.0 - delta, entry.commit.message.1),
                    record_end: entry.commit.record_end - start_byte,
                },
            })
            .collect();

        ReflogPageRaw {
            raw_bytes,
            records: encode_reflog_records(&rebased),
            has_more,
        }
    }

    /// 按下标物化单条引用日志记录。
    pub fn entry_at(&self, index: usize) -> Option<ReflogEntry> {
        let idx = self.indices.get(index)?;

        Some(ReflogEntry {
            id: idx.id,
            date: idx.date,
            message: decode_span(&self.raw_bytes, idx.message),
            commit: materialize_commit(&self.raw_bytes, &idx.commit),
        })
    }

    /// 按记录标识 `id` 物化单条引用日志记录。
    pub fn entry_by_id(&self, id: u64) -> Option<ReflogEntry> {
        let row = self.id_to_index.get(&id).copied()?;
        self.entry_at(row)
    }

    /// 按记录标识查找当前缓冲中的行号与匹配三元组 `(commit_id, date, message)`。
    pub fn selection_anchor(&self, id: u64) -> Option<(String, i64, String, usize)> {
        let row = self.id_to_index.get(&id).copied()?;
        let idx = self.indices.get(row)?;
        let commit_id = decode_span(&self.raw_bytes, idx.commit.id);
        let message = decode_span(&self.raw_bytes, idx.message);

        Some((commit_id, idx.date, message, row))
    }

    /// 在紧凑字节缓冲上按 `(commit_id, date, message)` 三元组零分配找回同一条记录的行号。
    pub fn find_matching_triple(&self, commit_id: &str, date: i64, message: &str) -> Option<usize> {
        let commit_bytes = commit_id.as_bytes();
        let message_bytes = message.as_bytes();

        self.indices.iter().position(|idx| {
            idx.date == date
                && slice_span(&self.raw_bytes, idx.commit.id) == commit_bytes
                && slice_span(&self.raw_bytes, idx.message) == message_bytes
        })
    }
}

/// 重读前记录的原选中记录锚点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogSelectionAnchor {
    /// 选中记录对应的提交完整哈希。
    pub commit_id: String,

    /// 选中记录的写入时间（Unix 秒）。
    pub date: i64,

    /// 选中记录的说明文本。
    pub message: String,

    /// 选中记录在重读前列表中的行号。
    pub row: usize,
}

/// 引用日志分页读取票据。
#[derive(Debug, Clone)]
pub struct ReflogPageTicket {
    /// 发起请求时的引擎代次。
    pub generation: u64,

    /// 目标引用名（`HEAD` 或 `refs/heads/...`）。
    pub reference: String,

    /// 生效的搜索关键词。
    pub query: String,

    /// 跳过的记录数。
    pub offset: u64,

    /// 本次最多读取的记录数。
    pub limit: usize,

    /// 是否为从头重读（`false` 表示续载下一页）。
    pub is_reload: bool,

    /// 重读前的选区锚点，供重读完成后按三元组找回记录。
    pub previous: Option<ReflogSelectionAnchor>,

    /// 本次请求专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 引用日志分页读取结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogPageOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 是否为从头重读（`false` 表示续载下一页增量切片）。
    pub is_reload: bool,

    /// 紧凑 104 字节分页数据（续载时仅包含新追加的增量切片）。
    pub page: ReflogPageRaw,

    /// 是否仍有下一页。
    pub has_more: bool,

    /// 重读后选中的记录 `id`。
    pub selected_id: Option<u64>,

    /// 重读后选中记录对应的提交（供右栏 `detail` 展示）。
    pub selected_commit: Option<HistoryCommit>,

    /// `selected_id` 是否相对重读前发生变化。
    pub selected_id_changed: bool,

    /// 是否应刷新右栏 `detail`（即使 `selected_id` 不变也需在重读后刷新）。
    pub should_refresh_detail: bool,
}

impl ReflogPageOutcome {
    /// 构造被过期代次或取消拦截的空结果。
    fn stale(is_reload: bool) -> Self {
        Self {
            applied: false,
            is_reload,
            page: ReflogPageRaw {
                raw_bytes: Vec::new(),
                records: Vec::new(),
                has_more: false,
            },
            has_more: false,
            selected_id: None,
            selected_commit: None,
            selected_id_changed: false,
            should_refresh_detail: false,
        }
    }
}

/// 续载下一页结果别名，便于表达增量语义。
pub type ReflogNextPageOutcome = ReflogPageOutcome;

/// 在 Tokio 后台读取完成的引用日志分页准备结果。
#[derive(Debug, Clone)]
pub struct PreparedReflogPage {
    /// 读取到的 104 字节平面分页数据。
    pub page: ReflogPageRaw,
}

/// 引用日志状态只读标量快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogStateSnapshot {
    /// 当前绑定的仓库位置。
    pub location: Option<EngineRepositoryLocation>,

    /// 当前所看的引用（`HEAD` 或本地分支完整引用名）。
    pub reference: String,

    /// 当前生效的搜索文字。
    pub query: String,

    /// 当前已加载记录总条数。
    pub entry_count: usize,

    /// 是否仍有下一页。
    pub has_more: bool,

    /// 是否正在读取一页。
    pub is_loading: bool,

    /// 第一页是否已读到。
    pub is_loaded: bool,

    /// 当前选中记录的 `id`。
    pub selected_id: Option<u64>,

    /// 当前选中记录对应的提交。
    pub selected_commit: Option<HistoryCommit>,

    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,
}

/// `ReflogStateEngine` 受互斥锁保护的内部状态。
struct ReflogStateInner {
    /// 当前绑定的仓库位置；换仓库时清空状态。
    location: Option<EngineRepositoryLocation>,

    /// 所看的引用，初始为 `"HEAD"`。
    reference: String,

    /// 正在生效的搜索文字。
    query: String,

    /// 紧凑 104 字节引用日志缓冲。
    entries: CompactReflogStore,

    /// 是否仍有下一页。
    has_more: bool,

    /// 是否正在读取一页。
    is_loading: bool,

    /// 第一页是否已经读到。
    is_loaded: bool,

    /// 选中记录在当前查询结果中的位置标识。
    selected_id: Option<u64>,

    /// 请求代数，换引用、搜索、重读或关闭后递增。
    generation: u64,

    /// 当前进行中的分页读取取消令牌。
    page_cancel: Option<Arc<CancelToken>>,

    /// 单调递增的状态修订号。
    revision: u64,
}

impl ReflogStateInner {
    /// 创建空初始状态。
    fn new() -> Self {
        Self {
            location: None,
            reference: "HEAD".to_owned(),
            query: String::new(),
            entries: CompactReflogStore::new(),
            has_more: false,
            is_loading: false,
            is_loaded: false,
            selected_id: None,
            generation: 0,
            page_cancel: None,
            revision: 0,
        }
    }
}

/// 引用日志列表、分页缓冲、搜索与右栏详情组合的无头状态机引擎。
pub struct ReflogStateEngine {
    /// 组合持有的右栏提交详情子引擎。
    pub detail: Arc<HistoryStateEngine>,

    /// 受互斥锁保护的引用日志状态。
    inner: Mutex<ReflogStateInner>,

    /// 可选轻量标量事件回调。
    event_sink: Option<ExtensionStateEventSink>,
}

impl ReflogStateEngine {
    /// 创建独立的引用日志无头状态机。
    pub fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            detail: Arc::new(HistoryStateEngine::new(persistence)),
            inner: Mutex::new(ReflogStateInner::new()),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件回调的引用日志无头状态机。
    pub fn with_event_sink(
        persistence: Arc<dyn PersistencePort>,
        event_sink: ExtensionStateEventSink,
    ) -> Self {
        Self {
            detail: Arc::new(HistoryStateEngine::new(persistence)),
            inner: Mutex::new(ReflogStateInner::new()),
            event_sink: Some(event_sink),
        }
    }

    /// 更新右栏详情子引擎的持久化端口。
    pub fn set_persistence(&self, persistence: Arc<dyn PersistencePort>) {
        self.detail.set_persistence(persistence);
    }

    /// 检查给定代次是否仍与当前代次一致。
    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.inner
            .lock()
            .expect("reflog engine lock poisoned")
            .generation
            == generation
    }

    /// 按需分页切片读取已加载记录的紧凑 104 字节缓冲。
    pub fn entries_slice(&self, offset: usize, limit: usize) -> ReflogPageRaw {
        let guard = self.inner.lock().expect("reflog engine lock poisoned");
        guard.entries.slice_raw(offset, limit, guard.has_more)
    }

    /// 返回当前选中的引用日志记录（若有）。
    pub fn selected_entry(&self) -> Option<ReflogEntry> {
        let guard = self.inner.lock().expect("reflog engine lock poisoned");
        guard
            .selected_id
            .and_then(|id| guard.entries.entry_by_id(id))
    }

    /// 更新当前选中的记录 `id`，返回 `(是否变化, 对应的提交)`。
    pub fn set_selected_id(&self, id: Option<u64>) -> (bool, Option<HistoryCommit>) {
        let mut guard = self.inner.lock().expect("reflog engine lock poisoned");
        let changed = guard.selected_id != id;
        guard.selected_id = id;
        let commit = id.and_then(|target| guard.entries.entry_by_id(target).map(|e| e.commit));
        (changed, commit)
    }

    /// 返回引用日志状态只读标量快照。
    pub fn snapshot(&self) -> ReflogStateSnapshot {
        let guard = self.inner.lock().expect("reflog engine lock poisoned");

        let selected_commit = guard
            .selected_id
            .and_then(|id| guard.entries.entry_by_id(id))
            .map(|entry| entry.commit);

        ReflogStateSnapshot {
            location: guard.location.clone(),
            reference: guard.reference.clone(),
            query: guard.query.clone(),
            entry_count: guard.entries.len(),
            has_more: guard.has_more,
            is_loading: guard.is_loading,
            is_loaded: guard.is_loaded,
            selected_id: guard.selected_id,
            selected_commit,
            generation: guard.generation,
            revision: guard.revision,
        }
    }

    /// 打开或重载仓库的 Reflog：位置变化时先关闭清空再绑定新位置，然后准备从头重读。
    pub fn open_or_reload(&self, location: EngineRepositoryLocation) -> ReflogPageTicket {
        let location_changed = {
            let guard = self.inner.lock().expect("reflog engine lock poisoned");
            guard.location.as_ref() != Some(&location)
        };

        if location_changed {
            self.close();
        }

        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("reflog engine lock poisoned");
            guard.location = Some(location);
            let count = guard.entries.len().max(REFLOG_PAGE_SIZE);
            prepare_reload_locked(&mut guard, count)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        ticket
    }

    /// 切换所看引用；与当前引用相同时返回 `None`，否则清空记录并从头读取 30 条。
    pub fn show_reference(&self, reference: String) -> Option<ReflogPageTicket> {
        let (old_cancel, ticket, event_payload) = {
            let mut guard = self.inner.lock().expect("reflog engine lock poisoned");

            if guard.reference == reference {
                return None;
            }

            guard.reference = reference;
            guard.selected_id = None;
            guard.entries.clear();
            guard.has_more = false;
            guard.is_loaded = false;
            guard.revision = guard.revision.saturating_add(1);

            let (old_cancel, ticket) = prepare_reload_locked(&mut guard, REFLOG_PAGE_SIZE);
            (old_cancel, ticket, (guard.revision, 0))
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(event_payload.0, event_payload.1);
        Some(ticket)
    }

    /// 更新搜索关键字（先去首尾空白）；未变化时返回 `None`，否则从头读取 30 条。
    pub fn search(&self, text: &str) -> Option<ReflogPageTicket> {
        let trimmed = text.trim();

        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("reflog engine lock poisoned");

            if guard.query == trimmed {
                return None;
            }

            guard.query = trimmed.to_owned();
            prepare_reload_locked(&mut guard, REFLOG_PAGE_SIZE)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        Some(ticket)
    }

    /// 按当前引用与搜索条件重读：至少读回已加载的条数，读到后按三元组找回原选中记录。
    pub fn reload(&self) -> ReflogPageTicket {
        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("reflog engine lock poisoned");
            let count = guard.entries.len().max(REFLOG_PAGE_SIZE);
            prepare_reload_locked(&mut guard, count)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        ticket
    }

    /// 滚到列表底部时续载下一页（30 条）；正在读取或没有更多时返回 `None`。
    pub fn load_next_page(&self) -> Option<ReflogPageTicket> {
        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("reflog engine lock poisoned");

            if !guard.has_more || guard.is_loading {
                return None;
            }

            guard.generation = guard.generation.saturating_add(1);
            let old_cancel = guard.page_cancel.take();
            let cancel = Arc::new(CancelToken::new());
            guard.page_cancel = Some(Arc::clone(&cancel));
            guard.is_loading = true;

            let ticket = ReflogPageTicket {
                generation: guard.generation,
                reference: guard.reference.clone(),
                query: guard.query.clone(),
                offset: guard.entries.len() as u64,
                limit: REFLOG_PAGE_SIZE,
                is_reload: false,
                previous: None,
                cancel,
            };

            (old_cancel, ticket)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        Some(ticket)
    }

    /// 在 Tokio 后台读取引用日志分页，不持锁修改状态机。
    pub async fn prepare_page_read(
        &self,
        runner: &GitRunner,
        ticket: &ReflogPageTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedReflogPage, HistoryError> {
        let service = RepositoryReflog::new(runner.clone());

        let page = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            service.page_raw(
                &ticket.reference,
                &ticket.query,
                ticket.offset,
                ticket.limit,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(PreparedReflogPage { page })
    }

    /// 在主线程同步提交引用日志分页读取结果并结算三元组选区找回。
    pub fn commit_page_read(
        &self,
        ticket: &ReflogPageTicket,
        prepared: &PreparedReflogPage,
        cancelled: bool,
    ) -> ReflogPageOutcome {
        let (revision, count, outcome) = {
            let mut guard = self.inner.lock().expect("reflog engine lock poisoned");

            if guard
                .page_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.page_cancel = None;
            }

            if guard.generation != ticket.generation {
                return ReflogPageOutcome::stale(ticket.is_reload);
            }

            guard.is_loading = false;

            if ticket.cancel.is_cancelled() || cancelled {
                return ReflogPageOutcome::stale(ticket.is_reload);
            }

            let page = prepared.page.clone();
            let has_more = page.has_more;

            let outcome = if ticket.is_reload {
                guard.entries.replace_raw(page.clone());
                guard.has_more = has_more;
                guard.is_loaded = true;

                let next_row = match &ticket.previous {
                    Some(prev) => guard
                        .entries
                        .find_matching_triple(&prev.commit_id, prev.date, &prev.message)
                        .or_else(|| {
                            if guard.entries.is_empty() {
                                None
                            } else {
                                Some(prev.row.min(guard.entries.len() - 1))
                            }
                        }),

                    None => {
                        if guard.entries.is_empty() {
                            None
                        } else {
                            Some(0)
                        }
                    }
                };

                let next_entry = next_row.and_then(|row| guard.entries.entry_at(row));
                let next_id = next_entry.as_ref().map(|entry| entry.id);
                let selected_id_changed = guard.selected_id != next_id;
                guard.selected_id = next_id;

                ReflogPageOutcome {
                    applied: true,
                    is_reload: true,
                    page,
                    has_more,
                    selected_id: next_id,
                    selected_commit: next_entry.map(|entry| entry.commit),
                    selected_id_changed,
                    should_refresh_detail: true,
                }
            } else {
                guard.entries.append_raw(page.clone());
                guard.has_more = has_more;

                ReflogPageOutcome {
                    applied: true,
                    is_reload: false,
                    page,
                    has_more,
                    selected_id: guard.selected_id,
                    selected_commit: None,
                    selected_id_changed: false,
                    should_refresh_detail: false,
                }
            };

            guard.revision = guard.revision.saturating_add(1);
            (guard.revision, guard.entries.len(), outcome)
        };

        self.emit(revision, count);
        outcome
    }

    /// 在主线程同步处理引用日志分页失败或取消；返回是否仍归属当前代次。
    pub fn fail_page_read(&self, ticket: &ReflogPageTicket, cancelled: bool) -> bool {
        let (revision, count) = {
            let mut guard = self.inner.lock().expect("reflog engine lock poisoned");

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

            if cancelled || ticket.cancel.is_cancelled() {
                return false;
            }

            guard.is_loaded = true;
            guard.revision = guard.revision.saturating_add(1);
            (guard.revision, guard.entries.len())
        };

        self.emit(revision, count);
        true
    }

    /// 异步执行引用日志分页读取，校验代次后应用结果并结算三元组选区找回。
    pub async fn execute_page(
        &self,
        runner: &GitRunner,
        ticket: &ReflogPageTicket,
        outer_cancel: &CancelToken,
    ) -> Result<ReflogPageOutcome, HistoryError> {
        match self.prepare_page_read(runner, ticket, outer_cancel).await {
            Ok(prepared) => {
                Ok(self.commit_page_read(ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let is_cancelled = ticket.cancel.is_cancelled() || outer_cancel.is_cancelled();
                let still_valid = self.fail_page_read(ticket, is_cancelled);

                if !still_valid || is_cancelled {
                    return Ok(ReflogPageOutcome::stale(ticket.is_reload));
                }

                Err(err)
            }
        }
    }

    /// 写入前取消在途分页读取并挂起右栏详情。
    pub fn suspend(&self) {
        let cancel = {
            let mut guard = self.inner.lock().expect("reflog engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.is_loading = false;
            guard.page_cancel.take()
        };

        if let Some(cancel) = cancel {
            cancel.cancel();
        }

        self.detail.suspend();
    }

    /// 关闭仓库时清空全部引用日志快照、选择与右栏详情，回到 `HEAD`。
    pub fn close(&self) {
        let (cancel, revision) = {
            let mut guard = self.inner.lock().expect("reflog engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            let cancel = guard.page_cancel.take();

            guard.location = None;
            guard.entries.clear();
            guard.has_more = false;
            guard.is_loading = false;
            guard.is_loaded = false;
            guard.query.clear();
            guard.selected_id = None;
            guard.reference = "HEAD".to_owned();
            guard.revision = guard.revision.saturating_add(1);

            (cancel, guard.revision)
        };

        if let Some(cancel) = cancel {
            cancel.cancel();
        }

        self.detail.close();
        self.emit(revision, 0);
    }

    /// 发布轻量标量更新事件。
    fn emit(&self, revision: u64, entry_count: usize) {
        if let Some(sink) = &self.event_sink {
            sink(revision, entry_count);
        }
    }
}

/// 在持锁状态下准备一次从头读取的票据，记下原选中的三元组与行号。
fn prepare_reload_locked(
    guard: &mut ReflogStateInner,
    count: usize,
) -> (Option<Arc<CancelToken>>, ReflogPageTicket) {
    let previous = guard
        .selected_id
        .and_then(|id| guard.entries.selection_anchor(id))
        .map(|(commit_id, date, message, row)| ReflogSelectionAnchor {
            commit_id,
            date,
            message,
            row,
        });

    guard.generation = guard.generation.saturating_add(1);
    let old_cancel = guard.page_cancel.take();
    let cancel = Arc::new(CancelToken::new());
    guard.page_cancel = Some(Arc::clone(&cancel));
    guard.is_loading = true;

    let ticket = ReflogPageTicket {
        generation: guard.generation,
        reference: guard.reference.clone(),
        query: guard.query.clone(),
        offset: 0,
        limit: count.max(1),
        is_reload: true,
        previous,
        cancel,
    };

    (old_cancel, ticket)
}

/// 从 104 字节小端序平面记录解码单个 `ReflogEntryIndex`。
fn decode_reflog_record_le(bytes: &[u8]) -> ReflogEntryIndex {
    let commit = HistoryCommitIndex {
        id: read_span_le(&bytes[0..8]),
        tree: read_span_le(&bytes[8..16]),
        parents: read_span_le(&bytes[16..24]),
        author: read_span_le(&bytes[24..32]),
        author_email: read_span_le(&bytes[32..40]),
        author_timestamp: read_i64_le(&bytes[40..48]),
        committer: read_span_le(&bytes[48..56]),
        committer_email: read_span_le(&bytes[56..64]),
        commit_timestamp: read_i64_le(&bytes[64..72]),
        message: read_span_le(&bytes[72..80]),
        record_end: 0,
    };

    let id = read_u64_le(&bytes[80..88]);
    let date = read_i64_le(&bytes[88..96]);
    let message = read_span_le(&bytes[96..104]);

    ReflogEntryIndex {
        id,
        date,
        message,
        commit,
    }
}

/// 从 8 字节小端序切片解码 `(u32, u32)` 偏移与长度。
fn read_span_le(bytes: &[u8]) -> (u32, u32) {
    let offset = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    (offset, len)
}

/// 从 8 字节小端序切片解码 `u64`。
fn read_u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

/// 从 8 字节小端序切片解码 `i64`。
fn read_i64_le(bytes: &[u8]) -> i64 {
    i64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}
