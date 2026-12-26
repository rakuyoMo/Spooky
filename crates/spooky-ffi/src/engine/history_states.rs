//! 历史补全、提交签名、版本选择器、提交文件树与双版本比较无头引擎的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use spooky_core::engine::history_aux::{
    CommitSelectorEngine, CommitSelectorPageOutcome, CommitSelectorSnapshot, CommitSelectorTicket,
    CommitSignatureEngine, CommitTreeEngine, CommitTreeRow, PreparedCommitSelectorPage,
    SignatureBatch, TreeLoadTicket,
};
use spooky_core::engine::history_suggestions::{
    ContributorSuggestionItem, HistoryFileSearchKind, HistorySearchConditionKind,
    HistorySearchSuggestionsEngine, filter_commit_file_changes, match_contributors, match_files,
};
use spooky_core::engine::ports::PersistencePort;
use spooky_core::engine::revision_comparison::{
    ComparisonChangesOutcome, ComparisonChangesTicket, ComparisonCommitsPageOutcome,
    ComparisonCommitsTicket, ComparisonDiffTicket, ComparisonSide, PreparedComparisonChanges,
    PreparedComparisonCommits, PreparedComparisonDiff, RevisionComparisonEngine,
    RevisionComparisonSnapshot,
};
use spooky_core::file_views::{FileContributor, TreeEntry};
use spooky_core::history::{CommitFileChange, HistoryQuerySpec};

use crate::file_views::{FfiFileContributor, FfiRepositoryContributors, FfiTreeEntry};
use crate::git::FfiGitRunner;
use crate::history::{
    FfiCommitDiff, FfiCommitFileChange, FfiCommitSignature, FfiHistoryError, FfiHistoryPage,
    FfiHistoryQuery, run_history_task, to_usize,
};
use crate::runtime::FfiCancelToken;

use super::{FfiFilePersistence, FfiPersistenceAdapter, FfiPersistencePort};

/// 历史搜索条件种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHistorySearchConditionKind {
    /// 提交说明。
    Message,

    /// 作者姓名或邮箱。
    Author,

    /// 提交人姓名或邮箱。
    Committer,

    /// 文件路径。
    File,

    /// 提交哈希前缀。
    Hash,

    /// 日历日期条件。
    Date,

    /// 起始日期文本条件。
    SinceDate,

    /// 截止日期文本条件。
    UntilDate,
}

impl From<FfiHistorySearchConditionKind> for HistorySearchConditionKind {
    fn from(kind: FfiHistorySearchConditionKind) -> Self {
        match kind {
            FfiHistorySearchConditionKind::Message => Self::Message,
            FfiHistorySearchConditionKind::Author => Self::Author,
            FfiHistorySearchConditionKind::Committer => Self::Committer,
            FfiHistorySearchConditionKind::File => Self::File,
            FfiHistorySearchConditionKind::Hash => Self::Hash,
            FfiHistorySearchConditionKind::Date => Self::Date,
            FfiHistorySearchConditionKind::SinceDate => Self::SinceDate,
            FfiHistorySearchConditionKind::UntilDate => Self::UntilDate,
        }
    }
}

impl From<HistorySearchConditionKind> for FfiHistorySearchConditionKind {
    fn from(kind: HistorySearchConditionKind) -> Self {
        match kind {
            HistorySearchConditionKind::Message => Self::Message,
            HistorySearchConditionKind::Author => Self::Author,
            HistorySearchConditionKind::Committer => Self::Committer,
            HistorySearchConditionKind::File => Self::File,
            HistorySearchConditionKind::Hash => Self::Hash,
            HistorySearchConditionKind::Date => Self::Date,
            HistorySearchConditionKind::SinceDate => Self::SinceDate,
            HistorySearchConditionKind::UntilDate => Self::UntilDate,
        }
    }
}

/// 提交变更集内存文件搜索范围的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHistoryFileSearchKind {
    /// 末段文件名（含扩展名）。
    FileName,

    /// 父目录前缀（含末尾 `/`）。
    Path,
}

impl From<HistoryFileSearchKind> for FfiHistoryFileSearchKind {
    fn from(kind: HistoryFileSearchKind) -> Self {
        match kind {
            HistoryFileSearchKind::FileName => Self::FileName,
            HistoryFileSearchKind::Path => Self::Path,
        }
    }
}

impl From<FfiHistoryFileSearchKind> for HistoryFileSearchKind {
    fn from(kind: FfiHistoryFileSearchKind) -> Self {
        match kind {
            FfiHistoryFileSearchKind::FileName => Self::FileName,
            FfiHistoryFileSearchKind::Path => Self::Path,
        }
    }
}

/// 搜索框单条补全建议的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiContributorSuggestion {
    /// 写进搜索框的文本。
    pub text: String,

    /// 显示名称。
    pub name: String,

    /// 可选邮箱。
    pub email: Option<String>,

    /// 是否显示头像。
    pub shows_avatar: bool,
}

impl From<ContributorSuggestionItem> for FfiContributorSuggestion {
    fn from(item: ContributorSuggestionItem) -> Self {
        Self {
            text: item.text,
            name: item.name,
            email: item.email,
            shows_avatar: item.shows_avatar,
        }
    }
}

/// 按 “姓名 <邮箱>” 匹配贡献者补全建议，同名多邮箱自动插入姓名汇总项。
#[uniffi::export]
pub fn ffi_match_contributors(
    query: String,
    contributors: Vec<FfiFileContributor>,
) -> Vec<FfiContributorSuggestion> {
    let core_contributors: Vec<FileContributor> =
        contributors.into_iter().map(Into::into).collect();

    match_contributors(&query, &core_contributors)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 按 4 档命中规则与自然排序匹配文件路径补全建议。
#[uniffi::export]
pub fn ffi_match_files(query: String, paths: Vec<String>, limit: u64) -> Vec<String> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    match_files(&query, &paths, limit)
}

/// 检查新旧路径是否满足提交变更集内存文件搜索条件。
#[uniffi::export]
pub fn ffi_history_file_search_matches(
    kind: FfiHistoryFileSearchKind,
    path: String,
    original_path: Option<String>,
    query: String,
) -> bool {
    HistoryFileSearchKind::from(kind).matches(&path, original_path.as_deref(), &query)
}

/// 返回符合变更集内存搜索条件的条目下标列表。
#[uniffi::export]
pub fn ffi_filter_commit_file_changes(
    changes: Vec<FfiCommitFileChange>,
    kind: Option<FfiHistoryFileSearchKind>,
    text: String,
) -> Vec<u64> {
    let core_changes: Vec<CommitFileChange> = changes.into_iter().map(Into::into).collect();

    filter_commit_file_changes(&core_changes, kind.map(Into::into), &text)
        .into_iter()
        .map(|idx| idx as u64)
        .collect()
}

/// 历史与文件历史搜索补全缓存引擎的 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiHistorySearchSuggestionsEngine {
    /// 底层 Rust 补全缓存引擎。
    inner: Arc<HistorySearchSuggestionsEngine>,
}

impl FfiHistorySearchSuggestionsEngine {
    /// 从已有的 Rust 补全引擎构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<HistorySearchSuggestionsEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiHistorySearchSuggestionsEngine {
    /// 创建独立的历史搜索补全缓存引擎。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(HistorySearchSuggestionsEngine::new()),
        })
    }

    /// 预读取指定仓库与 `HEAD` 的作者及提交人列表。
    pub fn prepare_contributors(&self, runner: Arc<FfiGitRunner>, head: String) {
        self.inner.prepare_contributors(runner.inner(), &head);
    }

    /// 随刷新更新 `HEAD`：`head` 为 `None` 时立即取消并清空缓存。
    pub fn update_head(&self, runner: Option<Arc<FfiGitRunner>>, head: Option<String>) {
        let runner_ref = runner.as_ref().map(|item| item.inner());
        self.inner.update_head(runner_ref, head.as_deref());
    }

    /// 读取或等待当前仓库与 `HEAD` 下的贡献者列表。
    pub async fn contributors(
        &self,
        runner: Arc<FfiGitRunner>,
        head: String,
    ) -> FfiRepositoryContributors {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();

        run_infallible(async move { engine.contributors(&core_runner, &head).await })
            .await
            .into()
    }

    /// 按搜索条件种类与关键词给出补全建议。
    pub async fn suggestions(
        &self,
        kind: FfiHistorySearchConditionKind,
        query: String,
        runner: Arc<FfiGitRunner>,
        head: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Vec<FfiContributorSuggestion> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        run_infallible(async move {
            engine
                .suggestions(kind.into(), &query, &core_runner, &head, &cancel)
                .await
                .into_iter()
                .map(Into::into)
                .collect()
        })
        .await
    }

    /// 关闭并取消全部在途补全读取任务。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 一轮待执行的提交签名校验批次 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSignatureBatch {
    /// 取出批次时的状态机代次。
    pub generation: u64,

    /// 待校验的提交哈希列表。
    pub commits: Vec<String>,
}

impl From<SignatureBatch> for FfiSignatureBatch {
    fn from(batch: SignatureBatch) -> Self {
        Self {
            generation: batch.generation,
            commits: batch.commits,
        }
    }
}

/// 提交与标签签名校验引擎的 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiCommitSignatureEngine {
    /// 底层 Rust 签名引擎。
    inner: Arc<CommitSignatureEngine>,
}

impl FfiCommitSignatureEngine {
    /// 从已有的 Rust 签名引擎构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<CommitSignatureEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiCommitSignatureEngine {
    /// 创建独立的提交签名校验状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(CommitSignatureEngine::new()),
        })
    }

    /// 设置当前是否已绑定可执行签名校验的仓库。
    pub fn set_can_verify(&self, can_verify: bool) {
        self.inner.set_can_verify(can_verify);
    }

    /// 返回当前是否可执行签名校验。
    pub fn can_verify(&self) -> bool {
        self.inner.can_verify()
    }

    /// 返回当前已缓存的提交签名映射。
    pub fn signatures(&self) -> HashMap<String, FfiCommitSignature> {
        self.inner
            .signatures()
            .into_iter()
            .map(|(commit_id, sig)| (commit_id, sig.into()))
            .collect()
    }

    /// 登记提交签名校验请求；仅当需要新启动一轮同帧合并刷新时返回 `true`。
    pub fn request(&self, commit_id: String) -> bool {
        self.inner.request(&commit_id)
    }

    /// 原子取出待校验队列，供自定义闭包委托执行。
    pub fn take_pending_batch(&self) -> Option<FfiSignatureBatch> {
        self.inner.take_pending_batch().map(Into::into)
    }

    /// 回填自定义闭包批量校验结果。
    pub fn apply_batch_result(
        &self,
        generation: u64,
        commits: Vec<String>,
        signatures: Option<HashMap<String, FfiCommitSignature>>,
    ) -> bool {
        let mapped = signatures.map(|items| {
            items
                .into_iter()
                .map(|(id, sig)| (id, sig.into()))
                .collect()
        });

        self.inner.apply_batch_result(generation, &commits, mapped)
    }

    /// 在 Tokio 后台批量校验指定提交列表签名，不持锁修改状态机。
    pub async fn prepare_batch_verify(
        &self,
        runner: Arc<FfiGitRunner>,
        commits: Vec<String>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Option<HashMap<String, FfiCommitSignature>> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        run_infallible(async move {
            engine
                .prepare_batch_verify(&core_runner, &commits, &cancel)
                .await
                .map(|items| {
                    items
                        .into_iter()
                        .map(|(id, sig)| (id, sig.into()))
                        .collect()
                })
        })
        .await
    }

    /// 经 Rust `GitRunner` 刷新待校验队列并返回本批次新得到的签名映射。
    pub async fn flush_pending(
        &self,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Option<HashMap<String, FfiCommitSignature>> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        run_infallible(async move {
            engine
                .flush_pending_with_cancel(&core_runner, &cancel)
                .await
                .map(|items| {
                    items
                        .into_iter()
                        .map(|(id, sig)| (id, sig.into()))
                        .collect()
                })
        })
        .await
    }

    /// 校验单个附注标签签名。
    pub async fn verify_tag(
        &self,
        runner: Arc<FfiGitRunner>,
        reference: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Option<FfiCommitSignature> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        run_infallible(async move {
            engine
                .verify_tag(&core_runner, &reference, &cancel)
                .await
                .map(Into::into)
        })
        .await
    }

    /// 递增代次并清空全部签名与待校验队列。
    pub fn reset(&self) {
        self.inner.reset();
    }
}

/// 版本选择器单次分页结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitSelectorPageOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 本次读取到的增量页原始字节与 80 字节描述符表。
    pub page: FfiHistoryPage,

    /// 是否覆盖现有第 0 页。
    pub replaces_existing: bool,

    /// 更新后的高亮提交完整哈希。
    pub highlighted_id: Option<String>,

    /// 是否仍有下一页提交。
    pub has_more: bool,
}

impl From<CommitSelectorPageOutcome> for FfiCommitSelectorPageOutcome {
    fn from(outcome: CommitSelectorPageOutcome) -> Self {
        Self {
            applied: outcome.applied,
            page: outcome.page.into(),
            replaces_existing: outcome.replaces_existing,
            highlighted_id: outcome.highlighted_id,
            has_more: outcome.has_more,
        }
    }
}

/// 版本选择器只读标量快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitSelectorSnapshot {
    /// 当前已缓存的提交总数。
    pub commit_count: u64,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 是否正在加载。
    pub is_loading: bool,

    /// 当前高亮提交哈希。
    pub highlighted_id: Option<String>,
}

impl From<CommitSelectorSnapshot> for FfiCommitSelectorSnapshot {
    fn from(snapshot: CommitSelectorSnapshot) -> Self {
        Self {
            commit_count: snapshot.commit_count as u64,
            has_more: snapshot.has_more,
            is_loading: snapshot.is_loading,
            highlighted_id: snapshot.highlighted_id,
        }
    }
}

/// 版本选择器分页票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiCommitSelectorTicket {
    /// 底层分页票据。
    inner: CommitSelectorTicket,
}

/// 在 Tokio 读取完成的版本选择器分页准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedCommitSelectorPage {
    /// 底层核心分页准备结果。
    inner: PreparedCommitSelectorPage,
}

/// 版本选择器无头状态机的 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiCommitSelectorEngine {
    /// 底层 Rust 选择器状态机。
    inner: Arc<CommitSelectorEngine>,
}

#[uniffi::export]
impl FfiCommitSelectorEngine {
    /// 创建版本选择器状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(CommitSelectorEngine::new()),
        })
    }

    /// 打开版本选择器并绑定起点 `HEAD`。
    pub fn open(&self, head: Option<String>) {
        self.inner.open(head);
    }

    /// 更新修剪后的搜索文本；实际变化时返回 `true`。
    pub fn set_search_text(&self, text: String) -> bool {
        self.inner.set_search_text(&text)
    }

    /// 设置当前高亮提交哈希。
    pub fn set_highlighted_id(&self, id: Option<String>) {
        self.inner.set_highlighted_id(id);
    }

    /// 在已加载列表中夹紧移动高亮并返回更新后的提交哈希。
    pub fn move_highlight(&self, offset: i32) -> Option<String> {
        self.inner.move_highlight(offset)
    }

    /// 同步取消在途分页并清空已加载提交。
    pub fn prepare_reload(&self) {
        self.inner.prepare_reload();
    }

    /// 同步申请第 0 页加载票据。
    pub fn begin_first_page(&self) -> Arc<FfiCommitSelectorTicket> {
        Arc::new(FfiCommitSelectorTicket {
            inner: self.inner.begin_first_page(),
        })
    }

    /// 同步申请下一页加载票据；正在加载、无更多页或无 `HEAD` 时返回 `None`。
    pub fn begin_next_page(&self) -> Option<Arc<FfiCommitSelectorTicket>> {
        self.inner
            .begin_next_page()
            .map(|inner| Arc::new(FfiCommitSelectorTicket { inner }))
    }

    /// 在 Tokio 后台读取版本选择器分页，不持锁修改状态机。
    pub async fn prepare_page_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiCommitSelectorTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedCommitSelectorPage>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let core_ticket = ticket.inner.clone();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_page_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedCommitSelectorPage { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交版本选择器分页加载结果。
    pub fn commit_page_read(
        &self,
        ticket: Arc<FfiCommitSelectorTicket>,
        prepared: Arc<FfiPreparedCommitSelectorPage>,
        cancelled: bool,
    ) -> FfiCommitSelectorPageOutcome {
        self.inner
            .commit_page_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理版本选择器分页失败或取消。
    pub fn fail_page_read(&self, ticket: Arc<FfiCommitSelectorTicket>) -> bool {
        self.inner.fail_page_read(&ticket.inner)
    }

    /// 按既定票据执行分页读取。
    pub async fn execute_page(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiCommitSelectorTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiCommitSelectorPageOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let core_ticket = ticket.inner.clone();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_page(&core_runner, core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 从第 0 页重新加载提交列表。
    pub async fn reload(
        &self,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiCommitSelectorPageOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .reload(&core_runner, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 在已执行 `prepare_reload` 的前提下加载第 0 页。
    pub async fn load_first_page(
        &self,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiCommitSelectorPageOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .load_first_page(&core_runner, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 若当前空闲且仍有下一页，则续载下一页。
    pub async fn load_next_page(
        &self,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiCommitSelectorPageOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .load_next_page(&core_runner, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 按偏移与数量切片读取已缓存提交。
    pub fn commits_slice(&self, offset: u64, limit: u64) -> FfiHistoryPage {
        let offset = usize::try_from(offset).unwrap_or(usize::MAX);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        self.inner.commits_slice(offset, limit).into()
    }

    /// 返回当前选择器只读标量快照。
    pub fn snapshot(&self) -> FfiCommitSelectorSnapshot {
        self.inner.snapshot().into()
    }

    /// 关闭选择器并释放全部状态。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 提交文件树单行可见条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommitTreeRow {
    /// 树条目。
    pub entry: FfiTreeEntry,

    /// 目录层级深度。
    pub depth: u32,
}

impl From<CommitTreeRow> for FfiCommitTreeRow {
    fn from(row: CommitTreeRow) -> Self {
        Self {
            entry: row.entry.into(),
            depth: row.depth,
        }
    }
}

/// 单层树读取代次票据的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiTreeLoadTicket {
    /// 所属提交完整哈希。
    pub commit_id: String,

    /// 目标树对象哈希。
    pub tree_id: String,

    /// 目录相对路径。
    pub directory: String,

    /// 状态机代次。
    pub generation: u64,
}

impl From<TreeLoadTicket> for FfiTreeLoadTicket {
    fn from(ticket: TreeLoadTicket) -> Self {
        Self {
            commit_id: ticket.commit_id,
            tree_id: ticket.tree_id,
            directory: ticket.directory,
            generation: ticket.generation,
        }
    }
}

impl From<FfiTreeLoadTicket> for TreeLoadTicket {
    fn from(ticket: FfiTreeLoadTicket) -> Self {
        Self {
            commit_id: ticket.commit_id,
            tree_id: ticket.tree_id,
            directory: ticket.directory,
            generation: ticket.generation,
        }
    }
}

/// 提交文件树无头状态机的 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiCommitTreeEngine {
    /// 底层 Rust 文件树状态机。
    inner: Arc<CommitTreeEngine>,
}

#[uniffi::export]
impl FfiCommitTreeEngine {
    /// 创建提交文件树状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(CommitTreeEngine::new()),
        })
    }

    /// 返回当前显示的提交完整哈希。
    pub fn commit(&self) -> Option<String> {
        self.inner.commit()
    }

    /// 返回按展开状态拍平的可见行。
    pub fn rows(&self) -> Vec<FfiCommitTreeRow> {
        self.inner.rows().into_iter().map(Into::into).collect()
    }

    /// 判断目录路径是否处于展开状态。
    pub fn is_expanded(&self, path: String) -> bool {
        self.inner.is_expanded(&path)
    }

    /// 返回当前选中的条目路径列表。
    pub fn selection(&self) -> Vec<String> {
        self.inner.selection().into_iter().collect()
    }

    /// 更新当前选中的条目路径集合。
    pub fn set_selection(&self, selection: Vec<String>) {
        self.inner.set_selection(selection.into_iter().collect());
    }

    /// 准备切换到指定提交；同一提交幂等返回 `None`。
    pub fn begin_open(&self, commit_id: String, tree_id: String) -> Option<FfiTreeLoadTicket> {
        self.inner.begin_open(&commit_id, &tree_id).map(Into::into)
    }

    /// 失败重试：清除记录后再发放根目录读取票据。
    pub fn begin_reopen(&self, commit_id: String, tree_id: String) -> Option<FfiTreeLoadTicket> {
        self.inner
            .begin_reopen(&commit_id, &tree_id)
            .map(Into::into)
    }

    /// 切换目录展开状态；首次展开需读取时返回票据。
    pub fn begin_toggle(&self, entry: FfiTreeEntry) -> Option<FfiTreeLoadTicket> {
        let core_entry: TreeEntry = entry.into();
        self.inner.begin_toggle(&core_entry).map(Into::into)
    }

    /// 按票据写回自定义读取器得到的子条目列表。
    pub fn apply_entries(&self, ticket: FfiTreeLoadTicket, entries: Vec<FfiTreeEntry>) -> bool {
        let core_ticket: TreeLoadTicket = ticket.into();
        let core_entries: Vec<TreeEntry> = entries.into_iter().map(Into::into).collect();
        self.inner.apply_entries(&core_ticket, core_entries)
    }

    /// 判断失败读取是否仍归属当前活跃提交与代次。
    pub fn fail_entries(&self, ticket: FfiTreeLoadTicket) -> bool {
        let core_ticket: TreeLoadTicket = ticket.into();
        self.inner.fail_entries(&core_ticket)
    }

    /// 直接经 `GitRunner` 打开提交并加载根目录。
    pub async fn open(
        &self,
        runner: Arc<FfiGitRunner>,
        commit_id: String,
        tree_id: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<bool, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .open(&core_runner, &commit_id, &tree_id, &cancel)
                .await
                .map_err(Into::into)
        })
        .await
    }

    /// 直接经 `GitRunner` 重试打开提交并加载根目录。
    pub async fn reopen(
        &self,
        runner: Arc<FfiGitRunner>,
        commit_id: String,
        tree_id: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<bool, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .reopen(&core_runner, &commit_id, &tree_id, &cancel)
                .await
                .map_err(Into::into)
        })
        .await
    }

    /// 直接经 `GitRunner` 切换目录展开并在需要时加载子条目。
    pub async fn toggle(
        &self,
        runner: Arc<FfiGitRunner>,
        entry: FfiTreeEntry,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<bool, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let core_entry: TreeEntry = entry.into();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .toggle(&core_runner, &core_entry, &cancel)
                .await
                .map_err(Into::into)
        })
        .await
    }

    /// 重置整棵树状态并取消在途请求。
    pub fn reset(&self) {
        self.inner.reset();
    }
}

/// 版本比较一侧的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiComparisonSide {
    /// 提交完整哈希。
    pub id: String,

    /// 显示名称。
    pub title: String,
}

impl From<ComparisonSide> for FfiComparisonSide {
    fn from(side: ComparisonSide) -> Self {
        Self {
            id: side.id,
            title: side.title,
        }
    }
}

impl From<FfiComparisonSide> for ComparisonSide {
    fn from(side: FfiComparisonSide) -> Self {
        Self {
            id: side.id,
            title: side.title,
        }
    }
}

/// 比较提交分页读取结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiComparisonCommitsPageOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 增量页原始字节与 80 字节描述符表。
    pub page: FfiHistoryPage,

    /// 是否仍有下一页提交。
    pub has_more_commits: bool,

    /// 是否同步更新了未过滤提交缓存。
    pub updates_unfiltered: bool,

    /// 是否替换已有第 0 页。
    pub replaces_existing: bool,
}

impl From<ComparisonCommitsPageOutcome> for FfiComparisonCommitsPageOutcome {
    fn from(outcome: ComparisonCommitsPageOutcome) -> Self {
        Self {
            applied: outcome.applied,
            page: outcome.page.into(),
            has_more_commits: outcome.has_more_commits,
            updates_unfiltered: outcome.updates_unfiltered,
            replaces_existing: outcome.replaces_existing,
        }
    }
}

/// 比较变更集读取结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiComparisonChangesOutcome {
    /// 结果是否被当前代数采纳。
    pub applied: bool,

    /// 改动文件清单。
    pub changes: Vec<FfiCommitFileChange>,

    /// 结算自动展开后的已展开路径列表。
    pub expanded_paths: Vec<String>,

    /// 需要立即触发单文件补丁加载的路径列表。
    pub auto_expand_paths: Vec<String>,
}

impl From<ComparisonChangesOutcome> for FfiComparisonChangesOutcome {
    fn from(outcome: ComparisonChangesOutcome) -> Self {
        Self {
            applied: outcome.applied,
            changes: outcome.changes.into_iter().map(Into::into).collect(),
            expanded_paths: outcome.expanded_paths,
            auto_expand_paths: outcome.auto_expand_paths,
        }
    }
}

/// 双版本比较只读标量快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRevisionComparisonSnapshot {
    /// 基准侧。
    pub base: Option<FfiComparisonSide>,

    /// 目标侧。
    pub target: Option<FfiComparisonSide>,

    /// 是否正在比较两侧版本。
    pub is_active: bool,

    /// 是否显示变更集分段。
    pub shows_changeset: bool,

    /// 已加载提交总数。
    pub commit_count: u64,

    /// 未过滤提交缓存总数。
    pub unfiltered_commit_count: u64,

    /// 是否仍有下一页提交。
    pub has_more_commits: bool,

    /// 是否正在加载提交分页。
    pub is_loading_commits: bool,

    /// 是否正在加载变更集。
    pub is_loading_changes: bool,

    /// 改动文件总数。
    pub change_count: u64,

    /// 变更集过滤范围。
    pub file_search_kind: Option<FfiHistoryFileSearchKind>,

    /// 变更集过滤文本。
    pub file_search_text: String,

    /// 是否有生效的变更集过滤。
    pub has_active_file_search: bool,

    /// 可见变更集文件是否全部展开。
    pub all_items_expanded: bool,
}

impl From<RevisionComparisonSnapshot> for FfiRevisionComparisonSnapshot {
    fn from(snapshot: RevisionComparisonSnapshot) -> Self {
        Self {
            base: snapshot.base.map(Into::into),
            target: snapshot.target.map(Into::into),
            is_active: snapshot.is_active,
            shows_changeset: snapshot.shows_changeset,
            commit_count: snapshot.commit_count as u64,
            unfiltered_commit_count: snapshot.unfiltered_commit_count as u64,
            has_more_commits: snapshot.has_more_commits,
            is_loading_commits: snapshot.is_loading_commits,
            is_loading_changes: snapshot.is_loading_changes,
            change_count: snapshot.change_count as u64,
            file_search_kind: snapshot.file_search_kind.map(Into::into),
            file_search_text: snapshot.file_search_text,
            has_active_file_search: snapshot.has_active_file_search,
            all_items_expanded: snapshot.all_items_expanded,
        }
    }
}

/// 比较提交分页票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiComparisonCommitsTicket {
    /// 底层提交分页票据。
    inner: ComparisonCommitsTicket,
}

/// 比较变更集加载票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiComparisonChangesTicket {
    /// 底层变更集加载票据。
    inner: ComparisonChangesTicket,
}

/// 比较单文件补丁加载票据的不透明 FFI 句柄。
#[derive(uniffi::Object)]
pub struct FfiComparisonDiffTicket {
    /// 底层补丁加载票据。
    inner: ComparisonDiffTicket,
}

/// 在 Tokio 读取完成的比较提交分页准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedComparisonCommits {
    /// 底层核心分页准备结果。
    inner: PreparedComparisonCommits,
}

/// 在 Tokio 读取完成的比较变更集准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedComparisonChanges {
    /// 底层核心变更集准备结果。
    inner: PreparedComparisonChanges,
}

/// 在 Tokio 读取完成的比较单文件补丁准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedComparisonDiff {
    /// 底层核心单文件补丁准备结果。
    inner: PreparedComparisonDiff,
}

/// 双版本比较无头状态机的 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiRevisionComparisonEngine {
    /// 底层 Rust 比较引擎。
    inner: Arc<RevisionComparisonEngine>,
}

impl FfiRevisionComparisonEngine {
    /// 从已有的 Rust 比较引擎构造 FFI 对象。
    pub(crate) fn from_core(inner: Arc<RevisionComparisonEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiRevisionComparisonEngine {
    /// 创建独立的双版本比较状态机。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(RevisionComparisonEngine::new(port)),
        })
    }

    /// 更新持久化端口。
    pub fn set_persistence(&self, persistence: Box<dyn FfiPersistencePort>) {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));
        self.inner.set_persistence(port);
    }

    /// 替换为 Rust 原生 `FfiFilePersistence`，消除跨 FFI 回调开销。
    pub fn set_file_persistence(&self, persistence: Arc<FfiFilePersistence>) {
        self.inner.set_persistence(persistence.inner());
    }

    /// 返回比较基准侧。
    pub fn base(&self) -> Option<FfiComparisonSide> {
        self.inner.base().map(Into::into)
    }

    /// 返回比较目标侧。
    pub fn target(&self) -> Option<FfiComparisonSide> {
        self.inner.target().map(Into::into)
    }

    /// 返回是否正在比较两个版本。
    pub fn is_active(&self) -> bool {
        self.inner.is_active()
    }

    /// 返回是否显示变更集分段。
    pub fn shows_changeset(&self) -> bool {
        self.inner.shows_changeset()
    }

    /// 设置是否显示变更集分段。
    pub fn set_shows_changeset(&self, shows: bool) {
        self.inner.set_shows_changeset(shows);
    }

    /// 返回当前已展开路径列表。
    pub fn expanded_paths(&self) -> Vec<String> {
        self.inner.expanded_paths()
    }

    /// 更新已展开路径集合。
    pub fn set_expanded_paths(&self, paths: Vec<String>) {
        self.inner.set_expanded_paths(paths.into_iter().collect());
    }

    /// 返回当前选中的提交哈希列表。
    pub fn selected_commit_ids(&self) -> Vec<String> {
        self.inner.selected_commit_ids().into_iter().collect()
    }

    /// 更新提交选区。
    pub fn set_selected_commit_ids(&self, ids: Vec<String>) {
        self.inner
            .set_selected_commit_ids(ids.into_iter().collect());
    }

    /// 更新变更集内存搜索范围与文本。
    pub fn set_file_search(&self, kind: Option<FfiHistoryFileSearchKind>, text: String) {
        self.inner.set_file_search(kind.map(Into::into), text);
    }

    /// 返回工具栏主提交搜索范围。
    pub fn search_scope(&self) -> FfiHistorySearchConditionKind {
        self.inner.search_scope().into()
    }

    /// 返回工具栏主提交搜索文本。
    pub fn search_text(&self) -> String {
        self.inner.search_text()
    }

    /// 更新工具栏主提交搜索范围。
    pub fn set_search_scope(&self, kind: FfiHistorySearchConditionKind) {
        self.inner.set_search_scope(kind.into());
    }

    /// 更新工具栏主提交搜索文本。
    pub fn set_search_text(&self, text: String) {
        self.inner.set_search_text(&text);
    }

    /// 同步外部提交过滤面板是否存在条件。
    pub fn set_has_commit_search_conditions(&self, has: bool) {
        self.inner.set_has_commit_search_conditions(has);
    }

    /// 清空全部提交与变更集搜索状态。
    pub fn clear_all_search(&self) {
        self.inner.clear_all_search();
    }

    /// 判断是否存在生效的变更集搜索。
    pub fn has_active_file_search(&self) -> bool {
        self.inner.has_active_file_search()
    }

    /// 返回过滤后的可见改动文件列表。
    pub fn filtered_changes(&self) -> Vec<FfiCommitFileChange> {
        self.inner
            .filtered_changes()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 判断可见变更集中的所有文件是否均已展开。
    pub fn all_items_expanded(&self) -> bool {
        self.inner.all_items_expanded()
    }

    /// 展开或收起可见变更集；展开时返回需要加载补丁的路径列表。
    pub fn expand_all(&self, expanded: bool) -> Vec<String> {
        self.inner.expand_all(expanded)
    }

    /// 打开新的双版本比较。
    pub fn open(&self, base: FfiComparisonSide, target: FfiComparisonSide) {
        self.inner.open(base.into(), target.into());
    }

    /// 结束当前比较并重置所有搜索状态与未过滤提交缓存。
    pub fn close(&self) {
        self.inner.close();
    }

    /// 仅重置提交分页状态，保留 `unfiltered_commits` 与变更集 / 补丁 / 文件搜索状态。
    pub fn reset_commits_for_reload(&self) {
        self.inner.reset_commits_for_reload();
    }

    /// 更新激活的提交查询条件。
    pub fn set_active_query(&self, query: FfiHistoryQuery) {
        self.inner.set_active_query(query.into());
    }

    /// 同步申请比较提交分页票据；正在加载或未激活比较时返回 `None`。
    pub fn prepare_load_commits(
        &self,
        query: Option<FfiHistoryQuery>,
    ) -> Option<Arc<FfiComparisonCommitsTicket>> {
        self.inner
            .prepare_load_commits(query.map(Into::into))
            .map(|inner| Arc::new(FfiComparisonCommitsTicket { inner }))
    }

    /// 在 Tokio 后台读取比较提交分页，不持锁修改状态机。
    pub async fn prepare_commits_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiComparisonCommitsTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedComparisonCommits>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let core_ticket = ticket.inner.clone();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_commits_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedComparisonCommits { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交比较提交分页读取结果。
    pub fn commit_commits_read(
        &self,
        ticket: Arc<FfiComparisonCommitsTicket>,
        prepared: Arc<FfiPreparedComparisonCommits>,
        cancelled: bool,
    ) -> FfiComparisonCommitsPageOutcome {
        self.inner
            .commit_commits_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理比较提交分页失败或取消。
    pub fn fail_commits_read(&self, ticket: Arc<FfiComparisonCommitsTicket>) -> bool {
        self.inner.fail_commits_read(&ticket.inner)
    }

    /// 按既定票据异步加载比较提交分页。
    pub async fn execute_load_commits(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiComparisonCommitsTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiComparisonCommitsPageOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let core_ticket = ticket.inner.clone();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_load_commits(&core_runner, core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 同步申请变更集读取票据；未激活比较时返回 `None`。
    pub fn prepare_load_changes(&self) -> Option<Arc<FfiComparisonChangesTicket>> {
        self.inner
            .prepare_load_changes()
            .map(|inner| Arc::new(FfiComparisonChangesTicket { inner }))
    }

    /// 在 Tokio 后台读取比较变更集，不持锁修改状态机。
    pub async fn prepare_changes_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiComparisonChangesTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedComparisonChanges>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let core_ticket = ticket.inner.clone();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_changes_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedComparisonChanges { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交比较变更集读取结果并结算自动展开。
    pub fn commit_changes_read(
        &self,
        ticket: Arc<FfiComparisonChangesTicket>,
        prepared: Arc<FfiPreparedComparisonChanges>,
        cancelled: bool,
    ) -> FfiComparisonChangesOutcome {
        self.inner
            .commit_changes_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理比较变更集失败或取消。
    pub fn fail_changes_read(&self, ticket: Arc<FfiComparisonChangesTicket>) -> bool {
        self.inner.fail_changes_read(&ticket.inner)
    }

    /// 按既定票据异步加载比较变更集并结算自动展开。
    pub async fn execute_load_changes(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiComparisonChangesTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiComparisonChangesOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let core_ticket = ticket.inner.clone();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_load_changes(&core_runner, core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 异步加载下一页比较提交。
    pub async fn load_commits(
        &self,
        runner: Arc<FfiGitRunner>,
        query: Option<FfiHistoryQuery>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiComparisonCommitsPageOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let core_query: Option<HistoryQuerySpec> = query.map(Into::into);

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .load_commits(&core_runner, core_query, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 异步加载改动文件清单并结算自动展开阈值。
    pub async fn load_changes(
        &self,
        runner: Arc<FfiGitRunner>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiComparisonChangesOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .load_changes(&core_runner, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 递增 `diff_generation`、取消在途单文件 Diff 任务、清空缓存并返回已展开路径。
    pub fn reload_diffs(&self) -> Vec<String> {
        self.inner.reload_diffs()
    }

    /// 同步申请单文件比较补丁加载票据。
    pub fn prepare_load_diff(
        &self,
        path: String,
        show_large: bool,
    ) -> Option<Arc<FfiComparisonDiffTicket>> {
        self.inner
            .prepare_load_diff(&path, show_large)
            .map(|inner| Arc::new(FfiComparisonDiffTicket { inner }))
    }

    /// 在 Tokio 后台读取单文件比较补丁，不持锁修改状态机。
    pub async fn prepare_diff_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiComparisonDiffTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedComparisonDiff>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let core_ticket = ticket.inner.clone();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_diff_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedComparisonDiff { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交单文件比较补丁。
    pub fn commit_diff_read(
        &self,
        ticket: Arc<FfiComparisonDiffTicket>,
        prepared: Arc<FfiPreparedComparisonDiff>,
        cancelled: bool,
    ) -> Result<Option<FfiCommitDiff>, FfiHistoryError> {
        self.inner
            .commit_diff_read(&ticket.inner, &prepared.inner, cancelled)
            .map(FfiCommitDiff::try_from)
            .transpose()
    }

    /// 在主线程同步处理单文件比较补丁失败或取消。
    pub fn fail_diff_read(&self, ticket: Arc<FfiComparisonDiffTicket>) -> bool {
        self.inner.fail_diff_read(&ticket.inner)
    }

    /// 按需加载单个文件的补丁。
    pub async fn load_diff(
        &self,
        runner: Arc<FfiGitRunner>,
        path: String,
        show_large: bool,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Option<FfiCommitDiff>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            let diff = engine
                .load_diff(&core_runner, &path, show_large, &cancel)
                .await?;

            diff.map(FfiCommitDiff::try_from).transpose()
        })
        .await
    }

    /// 给出当前比较范围内的补全建议。
    pub async fn search_suggestions(
        &self,
        runner: Arc<FfiGitRunner>,
        kind: FfiHistorySearchConditionKind,
        query: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Vec<FfiContributorSuggestion> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let cancel = cancel_token.inner();

        run_infallible(async move {
            engine
                .search_suggestions(&core_runner, kind.into(), &query, &cancel)
                .await
                .into_iter()
                .map(Into::into)
                .collect()
        })
        .await
    }

    /// 按需切片读取已加载提交。
    pub fn commits_slice(&self, offset: u64, limit: u64) -> FfiHistoryPage {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner.commits_slice(offset, limit).into()
    }

    /// 按需切片读取未过滤提交缓存。
    pub fn unfiltered_commits_slice(&self, offset: u64, limit: u64) -> FfiHistoryPage {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner.unfiltered_commits_slice(offset, limit).into()
    }

    /// 返回当前比较引擎只读标量快照。
    pub fn snapshot(&self) -> FfiRevisionComparisonSnapshot {
        self.inner.snapshot().into()
    }
}

/// 在共享 Tokio 运行时上执行无错误返回的异步任务。
async fn run_infallible<T, Fut>(future: Fut) -> T
where
    T: Default + Send + 'static,
    Fut: Future<Output = T> + Send + 'static,
{
    spooky_core::runtime::spawn(future)
        .await
        .unwrap_or_default()
}
