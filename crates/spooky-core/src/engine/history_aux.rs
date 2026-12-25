//! 提交与标签签名批量校验、版本选择器分页与提交文件树状态机。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::file_views::{RepositoryFileViews, TreeEntry};
use crate::git::GitRunner;
use crate::history::{
    CommitSignature, HistoryError, HistoryOrder, HistoryPageRaw, HistoryQuerySpec,
    RepositoryHistory, SignatureStatus, verify_commit_signatures, verify_tag_signature,
};
use crate::runtime::CancelToken;

use super::history_suggestions::{CompactHistoryStore, await_with_outer_cancel};

/// `CommitSignatureEngine` 受互斥锁保护的内部状态。
#[derive(Default)]
struct CommitSignatureInner {
    /// 递增代次，清空后丢弃全部迟到批量校验结果。
    generation: u64,

    /// 是否已绑定可执行签名校验的仓库。
    can_verify: bool,

    /// 已完成的提交签名映射。
    signatures: HashMap<String, CommitSignature>,

    /// 已请求过的提交哈希集合，避免列表重绘时重复请求。
    requested: HashSet<String>,

    /// 等待下一次批量刷新取出的提交哈希队列。
    pending: Vec<String>,

    /// 当前是否已调度一轮同帧合并刷新。
    batch_scheduled: bool,

    /// 飞行中的验签取消令牌表。
    active_cancels: Vec<Arc<CancelToken>>,
}

/// 一轮待执行的提交签名校验批次。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureBatch {
    /// 取出本批次时的状态机代次。
    pub generation: u64,

    /// 需要批量校验的提交完整哈希列表。
    pub commits: Vec<String>,
}

/// 提交与标签签名缓存及合并批量验签无头引擎。
pub struct CommitSignatureEngine {
    /// 受互斥锁保护的签名缓存与请求状态。
    inner: Mutex<CommitSignatureInner>,
}

impl Default for CommitSignatureEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl CommitSignatureEngine {
    /// 创建提交签名校验状态机。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(CommitSignatureInner::default()),
        }
    }

    /// 设置当前是否已绑定可执行签名校验的仓库。
    pub fn set_can_verify(&self, can_verify: bool) {
        let mut guard = self.inner.lock().expect("signature engine lock poisoned");
        guard.can_verify = can_verify;
    }

    /// 返回当前是否允许发起签名校验。
    pub fn can_verify(&self) -> bool {
        self.inner
            .lock()
            .expect("signature engine lock poisoned")
            .can_verify
    }

    /// 返回当前已校验的提交签名映射拷贝。
    pub fn signatures(&self) -> HashMap<String, CommitSignature> {
        self.inner
            .lock()
            .expect("signature engine lock poisoned")
            .signatures
            .clone()
    }

    /// 按提交完整哈希读取已校验的签名。
    pub fn signature(&self, commit_id: &str) -> Option<CommitSignature> {
        self.inner
            .lock()
            .expect("signature engine lock poisoned")
            .signatures
            .get(commit_id)
            .cloned()
    }

    /// 登记一个提交的签名校验请求；仅当需要新起一轮合并刷新时返回 `true`。
    pub fn request(&self, commit_id: &str) -> bool {
        if commit_id.is_empty() {
            return false;
        }

        let mut guard = self.inner.lock().expect("signature engine lock poisoned");

        if !guard.can_verify || guard.requested.contains(commit_id) {
            return false;
        }

        guard.requested.insert(commit_id.to_owned());
        guard.pending.push(commit_id.to_owned());

        if guard.batch_scheduled {
            return false;
        }

        guard.batch_scheduled = true;
        true
    }

    /// 原子取出当前待批量校验的提交列表并复位调度标志，供外部自定义校验委托复用同一状态机。
    pub fn take_pending_batch(&self) -> Option<SignatureBatch> {
        let mut guard = self.inner.lock().expect("signature engine lock poisoned");
        guard.batch_scheduled = false;

        if guard.pending.is_empty() {
            return None;
        }

        Some(SignatureBatch {
            generation: guard.generation,
            commits: std::mem::take(&mut guard.pending),
        })
    }

    /// 回填外部自定义批量校验结果；代次失效时忽略，失败时撤销 `requested` 记录以允许后续重试。
    pub fn apply_batch_result(
        &self,
        generation: u64,
        commits: &[String],
        result: Option<HashMap<String, CommitSignature>>,
    ) -> bool {
        let mut guard = self.inner.lock().expect("signature engine lock poisoned");

        if guard.generation != generation {
            return false;
        }

        match result {
            Some(map) => {
                guard.signatures.extend(map);
                true
            }

            None => {
                for commit in commits {
                    guard.requested.remove(commit);
                }

                false
            }
        }
    }

    /// 在 Tokio 后台批量校验指定提交列表的签名，不持锁修改状态机。
    pub async fn prepare_batch_verify(
        &self,
        runner: &GitRunner,
        commits: &[String],
        outer_cancel: &CancelToken,
    ) -> Option<HashMap<String, CommitSignature>> {
        if commits.is_empty() || outer_cancel.is_cancelled() {
            return None;
        }

        let cancel = CancelToken::new();

        let result = await_with_outer_cancel(
            outer_cancel,
            &cancel,
            verify_commit_signatures(runner, commits, cancel.clone()),
        )
        .await;

        match result {
            Ok(map) if !cancel.is_cancelled() && !outer_cancel.is_cancelled() => Some(map),
            _ => None,
        }
    }

    /// 原子取出当前待校验队列并调用 `verify_commit_signatures`；失败或取消时允许后续重试。
    pub async fn flush_pending(
        &self,
        runner: &GitRunner,
    ) -> Option<HashMap<String, CommitSignature>> {
        self.flush_pending_with_cancel(runner, &CancelToken::new())
            .await
    }

    /// 带外层取消令牌的批量提交签名校验刷新。
    pub async fn flush_pending_with_cancel(
        &self,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) -> Option<HashMap<String, CommitSignature>> {
        let (generation, commits, cancel) = {
            let mut guard = self.inner.lock().expect("signature engine lock poisoned");
            guard.batch_scheduled = false;

            if guard.pending.is_empty() {
                return None;
            }

            let cancel = Arc::new(CancelToken::new());
            guard.active_cancels.push(Arc::clone(&cancel));

            (guard.generation, std::mem::take(&mut guard.pending), cancel)
        };

        let result = await_with_outer_cancel(
            outer_cancel,
            &cancel,
            verify_commit_signatures(runner, &commits, (*cancel).clone()),
        )
        .await;

        let mut guard = self.inner.lock().expect("signature engine lock poisoned");
        remove_cancel(&mut guard.active_cancels, &cancel);

        if guard.generation != generation {
            return None;
        }

        match result {
            Ok(map) if !cancel.is_cancelled() && !outer_cancel.is_cancelled() => {
                guard.signatures.extend(map.clone());
                Some(map)
            }

            _ => {
                for commit in &commits {
                    guard.requested.remove(commit);
                }

                None
            }
        }
    }

    /// 校验单个附注标签签名；未绑定或被外层取消时返回 `None`，其余失败回退 `CannotCheck`。
    pub async fn verify_tag(
        &self,
        runner: &GitRunner,
        reference: &str,
        outer_cancel: &CancelToken,
    ) -> Option<CommitSignature> {
        let cancel = {
            let mut guard = self.inner.lock().expect("signature engine lock poisoned");

            if !guard.can_verify {
                return None;
            }

            let cancel = Arc::new(CancelToken::new());
            guard.active_cancels.push(Arc::clone(&cancel));
            cancel
        };

        let result = await_with_outer_cancel(
            outer_cancel,
            &cancel,
            verify_tag_signature(runner, reference, (*cancel).clone()),
        )
        .await;

        {
            let mut guard = self.inner.lock().expect("signature engine lock poisoned");
            remove_cancel(&mut guard.active_cancels, &cancel);
        }

        if outer_cancel.is_cancelled() {
            return None;
        }

        match result {
            Ok(signature) => Some(signature),
            Err(_) => Some(CommitSignature::with_status(SignatureStatus::CannotCheck)),
        }
    }

    /// 递增代次、取消全部进行中校验并清空所有签名缓存。
    pub fn reset(&self) {
        let cancels = {
            let mut guard = self.inner.lock().expect("signature engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.signatures.clear();
            guard.requested.clear();
            guard.pending.clear();
            guard.batch_scheduled = false;
            std::mem::take(&mut guard.active_cancels)
        };

        for cancel in cancels {
            cancel.cancel();
        }
    }
}

/// 版本选择器分页加载票据。
#[derive(Debug, Clone)]
pub struct CommitSelectorTicket {
    /// 发起请求时的状态机代次。
    pub generation: u64,

    /// 本次读取偏移量。
    pub offset: usize,

    /// 起点 `HEAD` 完整哈希。
    pub head: Option<String>,

    /// 生效的提交说明搜索关键词。
    pub search_text: String,

    /// 本次请求专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 在 Tokio 后台读取完成的版本选择器分页准备结果。
#[derive(Debug, Clone)]
pub struct PreparedCommitSelectorPage {
    /// 读出的分页数据（无 `HEAD` 时为空页）。
    pub page: HistoryPageRaw,
}

/// 版本选择器单次分页加载结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSelectorPageOutcome {
    /// 结果是否被当前代数采纳；为 `false` 表示已过期或取消，调用方不应覆盖界面。
    pub applied: bool,

    /// 本次读取到的增量页原始字节与 80 字节描述符表。
    pub page: HistoryPageRaw,

    /// 本页是否替换第 0 页现有提交列表（为 `false` 时表示续载追加）。
    pub replaces_existing: bool,

    /// 更新后的高亮提交完整哈希。
    pub highlighted_id: Option<String>,

    /// 是否仍有下一页提交。
    pub has_more: bool,
}

impl CommitSelectorPageOutcome {
    /// 构造被过期代次或取消拦截的空结果。
    fn stale() -> Self {
        Self {
            applied: false,
            page: HistoryPageRaw {
                raw_bytes: Vec::new(),
                records: Vec::new(),
                has_more: false,
            },
            replaces_existing: false,
            highlighted_id: None,
            has_more: false,
        }
    }
}

/// 版本选择器只读标量快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSelectorSnapshot {
    /// 当前已缓存的提交总数。
    pub commit_count: usize,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 是否正在读取分页。
    pub is_loading: bool,

    /// 当前高亮提交的完整哈希。
    pub highlighted_id: Option<String>,
}

/// `CommitSelectorEngine` 受互斥锁保护的内部状态。
#[derive(Default)]
struct CommitSelectorInner {
    /// 列表起点（`HEAD` 指向的提交哈希）。
    head: Option<String>,

    /// 生效的提交说明搜索文本（已修剪首尾空白）。
    search_text: String,

    /// 紧凑缓冲中已加载的提交。
    store: CompactHistoryStore,

    /// 上一页是否为满页。
    has_more: bool,

    /// 是否正在执行异步读取。
    is_loading: bool,

    /// 当前高亮提交完整哈希。
    highlighted_id: Option<String>,

    /// 重读或关闭时递增的代次。
    generation: u64,

    /// 当前在途分页请求的取消令牌。
    active_cancel: Option<Arc<CancelToken>>,
}

/// 整页提交详情版本选择器的无头分页与高亮状态机。
pub struct CommitSelectorEngine {
    /// 受互斥锁保护的选择器内部状态。
    inner: Mutex<CommitSelectorInner>,
}

impl Default for CommitSelectorEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl CommitSelectorEngine {
    /// 第一页与每次续载的固定条数。
    pub const PAGE_SIZE: usize = 50;

    /// 创建版本选择器无头状态机。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(CommitSelectorInner::default()),
        }
    }

    /// 打开版本选择器：先重置全部旧状态，再绑定目标 `HEAD`。
    pub fn open(&self, head: Option<String>) {
        self.close();
        let mut guard = self.inner.lock().expect("commit selector lock poisoned");
        guard.head = head;
    }

    /// 更新修剪后的搜索文本；内容实际变化时返回 `true`。
    pub fn set_search_text(&self, text: &str) -> bool {
        let trimmed = text.trim();
        let mut guard = self.inner.lock().expect("commit selector lock poisoned");

        if guard.search_text == trimmed {
            return false;
        }

        guard.search_text = trimmed.to_owned();
        true
    }

    /// 设置当前高亮提交哈希。
    pub fn set_highlighted_id(&self, id: Option<String>) {
        let mut guard = self.inner.lock().expect("commit selector lock poisoned");
        guard.highlighted_id = id;
    }

    /// 按方向键偏移在 `[0..len)` 范围内夹紧移动高亮并返回更新后的提交哈希。
    pub fn move_highlight(&self, offset: i32) -> Option<String> {
        let mut guard = self.inner.lock().expect("commit selector lock poisoned");
        let len = guard.store.len();

        if len == 0 {
            return None;
        }

        let current_id = guard.highlighted_id.as_deref()?;
        let index = guard.store.index_of(current_id)?;
        let target = (index as isize + offset as isize).clamp(0, (len as isize) - 1) as usize;
        let next_id = guard.store.id_at(target).map(str::to_owned);
        guard.highlighted_id = next_id.clone();
        next_id
    }

    /// 同步取消在途请求、递增代次并清空已加载提交，供主线程发起异步第一页重读前立即复位。
    pub fn prepare_reload(&self) {
        let cancel = {
            let mut guard = self.inner.lock().expect("commit selector lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.store.clear();
            guard.has_more = false;
            guard.is_loading = false;
            guard.active_cancel.take()
        };

        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    /// 同步申请第 0 页加载票据。
    pub fn begin_first_page(&self) -> CommitSelectorTicket {
        self.begin_page(0)
    }

    /// 同步申请下一页加载票据；当前正在加载、无下一页或无 `HEAD` 时返回 `None`。
    pub fn begin_next_page(&self) -> Option<CommitSelectorTicket> {
        let mut guard = self.inner.lock().expect("commit selector lock poisoned");

        if guard.is_loading || !guard.has_more {
            return None;
        }

        let head = guard.head.clone()?;
        let cancel = Arc::new(CancelToken::new());
        guard.is_loading = true;
        guard.active_cancel = Some(Arc::clone(&cancel));

        Some(CommitSelectorTicket {
            generation: guard.generation,
            offset: guard.store.len(),
            head: Some(head),
            search_text: guard.search_text.clone(),
            cancel,
        })
    }

    /// 在 Tokio 后台读取版本选择器分页，不持锁修改状态机。
    pub async fn prepare_page_read(
        &self,
        runner: &GitRunner,
        ticket: &CommitSelectorTicket,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedCommitSelectorPage, HistoryError> {
        let Some(head) = ticket.head.as_ref() else {
            return Ok(PreparedCommitSelectorPage {
                page: HistoryPageRaw {
                    raw_bytes: Vec::new(),
                    records: Vec::new(),
                    has_more: false,
                },
            });
        };

        let query = HistoryQuerySpec {
            order: HistoryOrder::Date,
            messages: if ticket.search_text.is_empty() {
                Vec::new()
            } else {
                vec![ticket.search_text.clone()]
            },
            ..HistoryQuerySpec::default()
        };

        let roots = [head.clone()];

        let page = await_with_outer_cancel(
            outer_cancel,
            &ticket.cancel,
            RepositoryHistory::new(runner.clone()).page_raw(
                &roots,
                &query,
                ticket.offset,
                Self::PAGE_SIZE,
                (*ticket.cancel).clone(),
            ),
        )
        .await?;

        Ok(PreparedCommitSelectorPage { page })
    }

    /// 在主线程同步提交版本选择器分页加载结果并更新高亮提交。
    pub fn commit_page_read(
        &self,
        ticket: &CommitSelectorTicket,
        prepared: &PreparedCommitSelectorPage,
        cancelled: bool,
    ) -> CommitSelectorPageOutcome {
        let mut guard = self.inner.lock().expect("commit selector lock poisoned");

        if guard.generation != ticket.generation {
            return CommitSelectorPageOutcome::stale();
        }

        if guard
            .active_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.active_cancel = None;
        }

        guard.is_loading = false;

        if ticket.cancel.is_cancelled() || cancelled {
            return CommitSelectorPageOutcome::stale();
        }

        if ticket.head.is_none() {
            return CommitSelectorPageOutcome {
                applied: true,
                page: prepared.page.clone(),
                replaces_existing: ticket.offset == 0,
                highlighted_id: guard.highlighted_id.clone(),
                has_more: false,
            };
        }

        let page = prepared.page.clone();
        let has_more = page.has_more;

        if ticket.offset == 0 {
            guard.store.replace_raw(page.clone());

            let keeps_highlight = guard
                .highlighted_id
                .as_deref()
                .is_some_and(|id| guard.store.contains_id(id));

            if !keeps_highlight {
                guard.highlighted_id = guard.store.id_at(0).map(str::to_owned);
            }
        } else {
            guard.store.append_raw(page.clone());
        }

        guard.has_more = has_more;

        CommitSelectorPageOutcome {
            applied: true,
            page,
            replaces_existing: ticket.offset == 0,
            highlighted_id: guard.highlighted_id.clone(),
            has_more,
        }
    }

    /// 在主线程同步处理版本选择器分页失败或取消；返回是否仍归属当前代次。
    pub fn fail_page_read(&self, ticket: &CommitSelectorTicket) -> bool {
        let mut guard = self.inner.lock().expect("commit selector lock poisoned");

        if guard.generation != ticket.generation {
            return false;
        }

        if guard
            .active_cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.active_cancel = None;
        }

        guard.is_loading = false;
        true
    }

    /// 执行给定票据的分页加载并按代次校验写回。
    pub async fn execute_page(
        &self,
        runner: &GitRunner,
        ticket: CommitSelectorTicket,
        outer_cancel: &CancelToken,
    ) -> Result<CommitSelectorPageOutcome, HistoryError> {
        match self.prepare_page_read(runner, &ticket, outer_cancel).await {
            Ok(prepared) => {
                Ok(self.commit_page_read(&ticket, &prepared, outer_cancel.is_cancelled()))
            }

            Err(err) => {
                let still_current = self.fail_page_read(&ticket);

                if !still_current || ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
                    return Ok(CommitSelectorPageOutcome::stale());
                }

                Err(err)
            }
        }
    }

    /// 重置并从第 0 页重新加载当前 `HEAD` 的提交列表。
    pub async fn reload(
        &self,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) -> Result<CommitSelectorPageOutcome, HistoryError> {
        self.prepare_reload();
        let ticket = self.begin_first_page();
        self.execute_page(runner, ticket, outer_cancel).await
    }

    /// 加载已重置状态下的第 0 页提交列表。
    pub async fn load_first_page(
        &self,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) -> Result<CommitSelectorPageOutcome, HistoryError> {
        let ticket = self.begin_first_page();
        self.execute_page(runner, ticket, outer_cancel).await
    }

    /// 若当前空闲且仍有下一页，则续载下一页提交。
    pub async fn load_next_page(
        &self,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) -> Result<CommitSelectorPageOutcome, HistoryError> {
        let Some(ticket) = self.begin_next_page() else {
            return Ok(CommitSelectorPageOutcome::stale());
        };

        self.execute_page(runner, ticket, outer_cancel).await
    }

    /// 按偏移与条数切片读取已缓存提交的原始字节与 80 字节描述符表。
    pub fn commits_slice(&self, offset: usize, limit: usize) -> HistoryPageRaw {
        let guard = self.inner.lock().expect("commit selector lock poisoned");
        guard.store.slice_raw(offset, limit, guard.has_more)
    }

    /// 返回当前选择器只读标量快照。
    pub fn snapshot(&self) -> CommitSelectorSnapshot {
        let guard = self.inner.lock().expect("commit selector lock poisoned");

        CommitSelectorSnapshot {
            commit_count: guard.store.len(),
            has_more: guard.has_more,
            is_loading: guard.is_loading,
            highlighted_id: guard.highlighted_id.clone(),
        }
    }

    /// 关闭选择器并取消全部进行中读取、清空所有状态。
    pub fn close(&self) {
        let cancel = {
            let mut guard = self.inner.lock().expect("commit selector lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.head = None;
            guard.search_text.clear();
            guard.store.clear();
            guard.has_more = false;
            guard.is_loading = false;
            guard.highlighted_id = None;
            guard.active_cancel.take()
        };

        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    /// 在指定偏移处构造分页加载票据。
    fn begin_page(&self, offset: usize) -> CommitSelectorTicket {
        let mut guard = self.inner.lock().expect("commit selector lock poisoned");

        let Some(head) = guard.head.clone() else {
            return CommitSelectorTicket {
                generation: guard.generation,
                offset,
                head: None,
                search_text: guard.search_text.clone(),
                cancel: Arc::new(CancelToken::new()),
            };
        };

        let cancel = Arc::new(CancelToken::new());
        guard.is_loading = true;
        guard.active_cancel = Some(Arc::clone(&cancel));

        CommitSelectorTicket {
            generation: guard.generation,
            offset,
            head: Some(head),
            search_text: guard.search_text.clone(),
            cancel,
        }
    }
}

/// 提交文件树列表里可见的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitTreeRow {
    /// 树中的条目。
    pub entry: TreeEntry,

    /// 目录层级，根目录下为 `0`。
    pub depth: u32,
}

/// 异步读取单层树条目的代次与目标票据，供自定义读取回调与核心引擎共享状态校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeLoadTicket {
    /// 发起读取时对应的提交完整哈希。
    pub commit_id: String,

    /// 目标树对象哈希。
    pub tree_id: String,

    /// 目录相对路径，根目录为空字符串。
    pub directory: String,

    /// 发起读取时的状态机代次。
    pub generation: u64,
}

/// `CommitTreeEngine` 受互斥锁保护的内部状态。
#[derive(Default)]
struct CommitTreeInner {
    /// 当前正在显示的提交完整哈希。
    commit: Option<String>,

    /// 已读取的各层条目，键为目录路径，根目录为 `""`。
    children: HashMap<String, Vec<TreeEntry>>,

    /// 已展开的目录路径集合。
    expanded: HashSet<String>,

    /// 当前选中的条目路径集合。
    selection: HashSet<String>,

    /// 切提交或重置时递增的代次。
    generation: u64,

    /// 进行中树读取任务的取消令牌集合。
    active_cancels: Vec<Arc<CancelToken>>,
}

/// 提交详情文件树无头状态机：管理逐层展开、行顺序拍平与代次隔离。
pub struct CommitTreeEngine {
    /// 受互斥锁保护的树状态。
    inner: Mutex<CommitTreeInner>,
}

impl Default for CommitTreeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl CommitTreeEngine {
    /// 创建提交文件树无头状态机。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(CommitTreeInner::default()),
        }
    }

    /// 返回当前正在显示的提交哈希。
    pub fn commit(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("commit tree lock poisoned")
            .commit
            .clone()
    }

    /// 返回按当前展开状态拍平的可见行列表。
    pub fn rows(&self) -> Vec<CommitTreeRow> {
        let guard = self.inner.lock().expect("commit tree lock poisoned");
        let mut out = Vec::new();
        append_tree_rows(&guard.children, &guard.expanded, "", 0, &mut out);
        out
    }

    /// 判断指定目录路径当前是否处于展开状态。
    pub fn is_expanded(&self, path: &str) -> bool {
        self.inner
            .lock()
            .expect("commit tree lock poisoned")
            .expanded
            .contains(path)
    }

    /// 返回当前选中的条目路径集合拷贝。
    pub fn selection(&self) -> HashSet<String> {
        self.inner
            .lock()
            .expect("commit tree lock poisoned")
            .selection
            .clone()
    }

    /// 更新当前选中的条目路径集合。
    pub fn set_selection(&self, selection: HashSet<String>) {
        let mut guard = self.inner.lock().expect("commit tree lock poisoned");
        guard.selection = selection;
    }

    /// 准备切换到指定提交；若已显示同一提交则返回 `None`。
    pub fn begin_open(&self, commit_id: &str, tree_id: &str) -> Option<TreeLoadTicket> {
        let (ticket, cancels) = {
            let mut guard = self.inner.lock().expect("commit tree lock poisoned");

            if guard.commit.as_deref() == Some(commit_id) {
                return None;
            }

            guard.generation = guard.generation.saturating_add(1);
            guard.commit = Some(commit_id.to_owned());
            guard.children.clear();
            guard.expanded.clear();
            guard.selection.clear();

            let cancels = std::mem::take(&mut guard.active_cancels);

            let ticket = TreeLoadTicket {
                commit_id: commit_id.to_owned(),
                tree_id: tree_id.to_owned(),
                directory: String::new(),
                generation: guard.generation,
            };

            (ticket, cancels)
        };

        for cancel in cancels {
            cancel.cancel();
        }

        Some(ticket)
    }

    /// 读取失败后重试：先清除当前提交记录，再重新发放根目录读取票据。
    pub fn begin_reopen(&self, commit_id: &str, tree_id: &str) -> Option<TreeLoadTicket> {
        {
            let mut guard = self.inner.lock().expect("commit tree lock poisoned");
            guard.commit = None;
        }

        self.begin_open(commit_id, tree_id)
    }

    /// 切换目录展开或收起状态；仅当首次展开需要读取子条目时返回加载票据。
    pub fn begin_toggle(&self, entry: &TreeEntry) -> Option<TreeLoadTicket> {
        if !entry.is_directory() {
            return None;
        }

        let mut guard = self.inner.lock().expect("commit tree lock poisoned");

        if guard.expanded.contains(&entry.path) {
            guard.expanded.remove(&entry.path);
            return None;
        }

        guard.expanded.insert(entry.path.clone());

        if guard.children.contains_key(&entry.path) {
            return None;
        }

        let commit_id = guard.commit.clone()?;

        Some(TreeLoadTicket {
            commit_id,
            tree_id: entry.object_id.clone(),
            directory: entry.path.clone(),
            generation: guard.generation,
        })
    }

    /// 校验提交与代次仍匹配后写回单层子条目；过期时丢弃并返回 `false`。
    pub fn apply_entries(&self, ticket: &TreeLoadTicket, entries: Vec<TreeEntry>) -> bool {
        let mut guard = self.inner.lock().expect("commit tree lock poisoned");

        if guard.commit.as_deref() != Some(ticket.commit_id.as_str())
            || guard.generation != ticket.generation
        {
            return false;
        }

        guard.children.insert(ticket.directory.clone(), entries);
        true
    }

    /// 判断一次失败读取是否仍归属当前活跃提交与代次。
    pub fn fail_entries(&self, ticket: &TreeLoadTicket) -> bool {
        let guard = self.inner.lock().expect("commit tree lock poisoned");

        guard.commit.as_deref() == Some(ticket.commit_id.as_str())
            && guard.generation == ticket.generation
    }

    /// 直接经 `GitRunner` 打开提交并异步加载根目录。
    pub async fn open(
        &self,
        runner: &GitRunner,
        commit_id: &str,
        tree_id: &str,
        outer_cancel: &CancelToken,
    ) -> Result<bool, HistoryError> {
        let Some(ticket) = self.begin_open(commit_id, tree_id) else {
            return Ok(false);
        };

        self.load_ticket(runner, ticket, outer_cancel).await
    }

    /// 直接经 `GitRunner` 重新打开提交并加载根目录。
    pub async fn reopen(
        &self,
        runner: &GitRunner,
        commit_id: &str,
        tree_id: &str,
        outer_cancel: &CancelToken,
    ) -> Result<bool, HistoryError> {
        let Some(ticket) = self.begin_reopen(commit_id, tree_id) else {
            return Ok(false);
        };

        self.load_ticket(runner, ticket, outer_cancel).await
    }

    /// 直接经 `GitRunner` 切换目录展开并在首次展开时异步加载子条目。
    pub async fn toggle(
        &self,
        runner: &GitRunner,
        entry: &TreeEntry,
        outer_cancel: &CancelToken,
    ) -> Result<bool, HistoryError> {
        let Some(ticket) = self.begin_toggle(entry) else {
            return Ok(false);
        };

        self.load_ticket(runner, ticket, outer_cancel).await
    }

    /// 递增代次、取消全部进行中读取并清空整棵树状态。
    pub fn reset(&self) {
        let cancels = {
            let mut guard = self.inner.lock().expect("commit tree lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            guard.commit = None;
            guard.children.clear();
            guard.expanded.clear();
            guard.selection.clear();
            std::mem::take(&mut guard.active_cancels)
        };

        for cancel in cancels {
            cancel.cancel();
        }
    }

    /// 按加载票据执行 `RepositoryFileViews::entries` 并校验代次写回。
    async fn load_ticket(
        &self,
        runner: &GitRunner,
        ticket: TreeLoadTicket,
        outer_cancel: &CancelToken,
    ) -> Result<bool, HistoryError> {
        let cancel = {
            let mut guard = self.inner.lock().expect("commit tree lock poisoned");

            if guard.commit.as_deref() != Some(ticket.commit_id.as_str())
                || guard.generation != ticket.generation
            {
                return Ok(false);
            }

            let cancel = Arc::new(CancelToken::new());
            guard.active_cancels.push(Arc::clone(&cancel));
            cancel
        };

        let result = await_with_outer_cancel(
            outer_cancel,
            &cancel,
            RepositoryFileViews::new(runner.clone()).entries(
                &ticket.tree_id,
                &ticket.directory,
                (*cancel).clone(),
            ),
        )
        .await;

        {
            let mut guard = self.inner.lock().expect("commit tree lock poisoned");
            remove_cancel(&mut guard.active_cancels, &cancel);
        }

        if outer_cancel.is_cancelled() || cancel.is_cancelled() {
            return Ok(false);
        }

        match result {
            Ok(entries) => Ok(self.apply_entries(&ticket, entries)),
            Err(err) => {
                if self.fail_entries(&ticket) {
                    Err(err.into())
                } else {
                    Ok(false)
                }
            }
        }
    }
}

/// 递归拍平当前已展开目录的树行。
fn append_tree_rows(
    children: &HashMap<String, Vec<TreeEntry>>,
    expanded: &HashSet<String>,
    directory: &str,
    depth: u32,
    out: &mut Vec<CommitTreeRow>,
) {
    let Some(entries) = children.get(directory) else {
        return;
    };

    for entry in entries {
        out.push(CommitTreeRow {
            entry: entry.clone(),
            depth,
        });

        if entry.is_directory() && expanded.contains(&entry.path) {
            append_tree_rows(children, expanded, &entry.path, depth + 1, out);
        }
    }
}

/// 从活跃取消令牌数组中按指针身份移除已结束令牌。
pub(crate) fn remove_cancel(cancels: &mut Vec<Arc<CancelToken>>, target: &Arc<CancelToken>) {
    if let Some(pos) = cancels.iter().position(|item| Arc::ptr_eq(item, target)) {
        cancels.swap_remove(pos);
    }
}
