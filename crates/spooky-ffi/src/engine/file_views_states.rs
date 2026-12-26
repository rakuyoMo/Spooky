//! 文件历史、目录文件历史与文件内容无头状态机的 UniFFI 对象与导出接口。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;

use spooky_core::engine::file_views_state::{
    CompactDisplayLines, FileContentStateEngine, FileHistoryDirectoryEngine,
    FileHistoryStateEngine, FileHistoryTarget, FileRevisionContent,
};
use spooky_core::engine::ports::PersistencePort;
use spooky_core::file_views::RepositoryFileViews;
use spooky_core::history::CommitFileChange;

use crate::file_views::{
    FfiBlameGroup, FfiFileBlame, FfiFileContributor, FfiFileHistoryFilterScope,
};
use crate::git::FfiGitRunner;
use crate::history::{
    FfiCommitDiff, FfiCommitFileChange, FfiHistoryError, FfiHistoryPage, run_history_task, to_usize,
};
use crate::rewrite::FfiHistoryCommit;
use crate::runtime::FfiCancelToken;

use super::file_views_state_models::{
    FfiDirectoryFileLoadOutcome, FfiDirectoryFileLoadTicket, FfiFileContentLoadDecision,
    FfiFileContentLoadTicket, FfiFileContentLoadedOutcome, FfiFileContentMode,
    FfiFileContentStateSnapshot, FfiFileHistoryDetailMode, FfiFileHistoryDetailOutcome,
    FfiFileHistoryDetailPrepareOutcome, FfiFileHistoryDetailTicket, FfiFileHistoryDiffDescriptor,
    FfiFileHistoryDirectorySnapshot, FfiFileHistoryFirstPageOutcome, FfiFileHistoryFirstPageTicket,
    FfiFileHistoryNextPageOutcome, FfiFileHistoryNextPageTicket,
    FfiFileHistoryReloadPrepareOutcome, FfiFileHistoryResolvedRootOutcome,
    FfiFileHistoryStateSnapshot, FfiFileHistoryTarget, FfiFileHistoryTargetTicket,
    FfiFileRevisionContent, FfiFlatTextLines, FfiPreparedDirectoryFileLoad,
    FfiPreparedFileHistoryDetail, FfiPreparedFileHistoryNextPage, FfiPreparedFileHistoryTarget,
};
use super::{FfiFilePersistence, FfiPersistenceAdapter, FfiPersistencePort};

/// 按换行字节切分文件内容并返回紧凑平面行缓冲区。
#[uniffi::export]
pub fn file_views_display_lines(data: Vec<u8>) -> FfiFlatTextLines {
    CompactDisplayLines::from_data(&data).into()
}

/// 将单行文本按显示规则替换排版换行符并保留 `\r`。
#[uniffi::export]
pub fn file_views_display_line(line: String) -> String {
    CompactDisplayLines::display_line(&line).into_owned()
}

/// 判断历史目标任一侧是否为目录。
#[uniffi::export]
pub fn file_views_target_needs_directory_diff(target: FfiFileHistoryTarget) -> bool {
    FileHistoryTarget::from(target).needs_directory_diff()
}

/// 判断历史目标是否允许读取文件内容（非目录）。
#[uniffi::export]
pub fn file_views_target_allows_content(target: FfiFileHistoryTarget) -> bool {
    FileHistoryTarget::from(target).allows_content()
}

/// 异步解析指定提交及其第一父提交中的目标对象身份。
#[uniffi::export]
pub async fn file_views_load_target(
    runner: Arc<FfiGitRunner>,
    path: String,
    original_path: Option<String>,
    commit_id: String,
    first_parent_id: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiFileHistoryTarget, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let target = FileHistoryTarget::load(
            &path,
            original_path.as_deref(),
            &commit_id,
            first_parent_id.as_deref(),
            &core_runner,
            &cancel,
        )
        .await?;

        Ok(target.into())
    })
    .await
}

/// 异步读取并按目录边界过滤指定提交的完整文件变更集（保留跨目录重命名配对）。
#[uniffi::export]
pub async fn file_views_directory_changes(
    runner: Arc<FfiGitRunner>,
    dir_path: String,
    commit_id: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiCommitFileChange>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let changes =
            FileHistoryTarget::directory_changes(&dir_path, &commit_id, &core_runner, &cancel)
                .await?;

        Ok(changes.into_iter().map(Into::into).collect())
    })
    .await
}

/// 异步读取指定版本中某个文件条目的原文与紧凑显示行缓冲区。
#[uniffi::export]
pub async fn file_views_load_revision_content(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiFileRevisionContent, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let views = RepositoryFileViews::new(core_runner);
        let content = FileRevisionContent::load(&path, &revision, &views, &cancel).await?;
        Ok(content.into())
    })
    .await
}

/// 目录文件历史无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiFileHistoryDirectoryEngine {
    /// 底层目录文件历史状态机。
    inner: Arc<FileHistoryDirectoryEngine>,
}

impl FfiFileHistoryDirectoryEngine {
    /// 包装已有目录状态机实例。
    pub(crate) fn from_core(inner: Arc<FileHistoryDirectoryEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiFileHistoryDirectoryEngine {
    /// 创建独立的目录文件历史状态机。
    #[uniffi::constructor]
    pub fn new(
        persistence: Box<dyn FfiPersistencePort>,
        warning_kilobytes_override: Option<i32>,
    ) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));
        let engine = FileHistoryDirectoryEngine::new(port);
        engine.set_warning_kilobytes_override(warning_kilobytes_override);

        Arc::new(Self {
            inner: Arc::new(engine),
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

    /// 设置或清除大 Diff 警告阈值覆盖值（KiB）。
    pub fn set_warning_kilobytes_override(&self, threshold: Option<i32>) {
        self.inner.set_warning_kilobytes_override(threshold);
    }

    /// 更新展开的文件路径列表。
    pub fn set_expanded_paths(&self, paths: Vec<String>) {
        self.inner.set_expanded_paths(paths.into_iter().collect());
    }

    /// 返回当前目录会话身份 UUID。
    pub fn identity(&self) -> String {
        self.inner.identity()
    }

    /// 返回指定路径已缓存的对象能力。
    pub fn target(&self, path: String) -> Option<FfiFileHistoryTarget> {
        self.inner.target(&path).map(Into::into)
    }

    /// 返回全部已缓存的文件对象能力映射。
    pub fn targets(&self) -> HashMap<String, FfiFileHistoryTarget> {
        self.inner
            .targets()
            .into_iter()
            .map(|(path, target)| (path, target.into()))
            .collect()
    }

    /// 返回指定路径已缓存的补丁。
    pub fn diff(&self, path: String) -> Result<Option<FfiCommitDiff>, FfiHistoryError> {
        self.inner
            .diff(&path)
            .map(FfiCommitDiff::try_from)
            .transpose()
    }

    /// 返回目录状态只读快照。
    pub fn snapshot(&self) -> FfiFileHistoryDirectorySnapshot {
        self.inner.snapshot().into()
    }

    /// 打开一个提交的目录变更集并返回新身份 UUID。
    pub fn open(
        &self,
        commit: FfiHistoryCommit,
        files: Vec<FfiCommitFileChange>,
        records: bool,
    ) -> String {
        let core_files: Vec<CommitFileChange> = files.into_iter().map(Into::into).collect();
        self.inner.open(commit.into(), core_files, records)
    }

    /// 登记文件行可见性变化，仅在身份匹配且可见时签发加载票据。
    pub fn set_visible(
        &self,
        path: String,
        visible: bool,
        identity: String,
        warning_kb_override: Option<i32>,
    ) -> Option<Arc<FfiDirectoryFileLoadTicket>> {
        self.inner
            .set_visible(&path, visible, &identity, warning_kb_override)
            .map(|inner| Arc::new(FfiDirectoryFileLoadTicket { inner }))
    }

    /// 申请单文件补丁加载票据。
    pub fn begin_load(
        &self,
        path: String,
        show_large: bool,
        records: bool,
        retry: bool,
        warning_kb_override: Option<i32>,
    ) -> Option<Arc<FfiDirectoryFileLoadTicket>> {
        self.inner
            .begin_load(&path, show_large, records, retry, warning_kb_override)
            .map(|inner| Arc::new(FfiDirectoryFileLoadTicket { inner }))
    }

    /// 在 Tokio 后台读取单文件对象能力与补丁，不持锁修改状态机。
    pub async fn prepare_load_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiDirectoryFileLoadTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedDirectoryFileLoad>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_load_read(&core_ticket, &core_runner, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedDirectoryFileLoad { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交单文件对象能力与补丁读取结果。
    pub fn commit_load_read(
        &self,
        ticket: Arc<FfiDirectoryFileLoadTicket>,
        prepared: Arc<FfiPreparedDirectoryFileLoad>,
        cancelled: bool,
    ) -> Result<FfiDirectoryFileLoadOutcome, FfiHistoryError> {
        FfiDirectoryFileLoadOutcome::try_from(self.inner.commit_load_read(
            &ticket.inner,
            &prepared.inner,
            cancelled,
        ))
    }

    /// 在主线程同步处理单文件读取失败或取消。
    pub fn fail_load_read(&self, ticket: Arc<FfiDirectoryFileLoadTicket>, cancelled: bool) -> bool {
        self.inner.fail_load_read(&ticket.inner, cancelled)
    }

    /// 异步执行单文件对象能力与补丁加载。
    pub async fn execute_load(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiDirectoryFileLoadTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiDirectoryFileLoadOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            let outcome = engine
                .execute_load(&core_ticket, &core_runner, &cancel)
                .await?;

            FfiDirectoryFileLoadOutcome::try_from(outcome)
        })
        .await
    }

    /// 偏好变化后取消在途读取并为当前可见路径签发新票据。
    pub fn reload_diffs(
        &self,
        warning_kb_override: Option<i32>,
    ) -> Vec<Arc<FfiDirectoryFileLoadTicket>> {
        self.inner
            .reload_diffs(warning_kb_override)
            .into_iter()
            .map(|inner| Arc::new(FfiDirectoryFileLoadTicket { inner }))
            .collect()
    }

    /// 关闭目录详情并更换身份 UUID。
    pub fn close(&self) -> String {
        self.inner.close()
    }
}

/// 单文件与目录文件历史主状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiFileHistoryStateEngine {
    /// 底层文件历史状态机。
    inner: Arc<FileHistoryStateEngine>,
}

impl FfiFileHistoryStateEngine {
    /// 包装已有文件历史状态机。
    pub(crate) fn from_core(inner: Arc<FileHistoryStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiFileHistoryStateEngine {
    /// 创建独立的文件历史无头状态机。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(FileHistoryStateEngine::new(port)),
        })
    }

    /// 返回组合的目录文件历史子状态机句柄。
    pub fn directory(&self) -> Arc<FfiFileHistoryDirectoryEngine> {
        FfiFileHistoryDirectoryEngine::from_core(Arc::clone(&self.inner.directory))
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

    /// 按需切片读取已加载提交的原始字节与 80 字节小端序描述符表。
    pub fn commits_slice(&self, offset: u64, limit: u64) -> FfiHistoryPage {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner.commits_slice(offset, limit).into()
    }

    /// 返回指定提交已缓存的对象能力。
    pub fn target(&self, commit_id: String) -> Option<FfiFileHistoryTarget> {
        self.inner.target(&commit_id).map(Into::into)
    }

    /// 返回全部已缓存的提交对象能力映射。
    pub fn targets(&self) -> HashMap<String, FfiFileHistoryTarget> {
        self.inner
            .targets()
            .into_iter()
            .map(|(commit_id, target)| (commit_id, target.into()))
            .collect()
    }

    /// 返回当前选中提交的单文件补丁。
    pub fn diff(&self) -> Result<Option<FfiCommitDiff>, FfiHistoryError> {
        self.inner.diff().map(FfiCommitDiff::try_from).transpose()
    }

    /// 返回当前选中提交的文件原文。
    pub fn content(&self) -> Option<FfiFileRevisionContent> {
        self.inner.content().map(Into::into)
    }

    /// 返回当前选中提交对应的单文件补丁描述符字段。
    pub fn detail_descriptor(&self) -> Option<FfiFileHistoryDiffDescriptor> {
        self.inner.detail_descriptor().map(Into::into)
    }

    /// 返回文件历史状态只读快照。
    pub fn snapshot(&self) -> FfiFileHistoryStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 打开文件或目录历史并签发首屏加载票据。
    pub fn open(&self, path: String, head: Option<String>) -> FfiFileHistoryReloadPrepareOutcome {
        self.inner.open(&path, head.as_deref()).into()
    }

    /// `HEAD` 变化时触发后台刷新重读。
    pub fn update_head(
        &self,
        head: Option<String>,
        records: bool,
    ) -> Option<FfiFileHistoryReloadPrepareOutcome> {
        self.inner
            .update_head(head.as_deref(), records)
            .map(Into::into)
    }

    /// 更新搜索范围。
    pub fn set_scope(&self, scope: FfiFileHistoryFilterScope) -> bool {
        self.inner.set_scope(scope.into())
    }

    /// 更新生效搜索关键词。
    pub fn set_search_text(&self, text: String) -> bool {
        self.inner.set_search_text(text)
    }

    /// 更新选中提交完整哈希。
    pub fn set_selected_id(&self, id: Option<String>) -> bool {
        self.inner.set_selected_id(id)
    }

    /// 更新详情显示模式。
    pub fn set_detail_mode(&self, mode: FfiFileHistoryDetailMode) -> bool {
        self.inner.set_detail_mode(mode.into())
    }

    /// 同步准备重载时间线第一页与提交总数。
    pub fn prepare_reload(
        &self,
        records: bool,
        refreshing: bool,
    ) -> FfiFileHistoryReloadPrepareOutcome {
        self.inner.prepare_reload(records, refreshing).into()
    }

    /// 异步解析树中真实存储路径与筛选起点哈希。
    pub async fn execute_resolve_root(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileHistoryFirstPageTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiFileHistoryResolvedRootOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_resolve_root(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 异步读取首屏分页提交。
    pub async fn execute_first_page(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileHistoryFirstPageTicket>,
        resolved_path: String,
        root: String,
        is_hash_lookup: bool,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHistoryPage, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_first_page(
                    &core_runner,
                    &core_ticket,
                    &resolved_path,
                    &root,
                    is_hash_lookup,
                    &cancel,
                )
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 异步统计符合条件的提交总数。
    pub async fn execute_count(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileHistoryFirstPageTicket>,
        resolved_path: String,
        root: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<u64, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_count(&core_runner, &core_ticket, &resolved_path, &root, &cancel)
                .await
                .map_err(Into::into)
        })
        .await
    }

    /// 校验代次后应用首屏与总数结果。
    pub fn apply_first_page(
        &self,
        ticket: Arc<FfiFileHistoryFirstPageTicket>,
        resolved_path: String,
        submodule: Option<bool>,
        page: FfiHistoryPage,
        total_count: u64,
    ) -> FfiFileHistoryFirstPageOutcome {
        let core_page = spooky_core::history::HistoryPageRaw {
            raw_bytes: page.raw_bytes,
            records: page.records,
            has_more: page.has_more,
        };

        self.inner
            .apply_first_page_with_has_more(
                &ticket.inner,
                resolved_path,
                submodule,
                core_page,
                total_count as usize,
            )
            .into()
    }

    /// 在首屏加载失败时清除加载中标记。
    pub fn finish_reload_failed(&self, ticket: Arc<FfiFileHistoryFirstPageTicket>) -> bool {
        self.inner.finish_reload_failed(&ticket.inner)
    }

    /// 同步申请下一页加载票据。
    pub fn prepare_next_page(&self) -> Option<Arc<FfiFileHistoryNextPageTicket>> {
        self.inner
            .prepare_next_page()
            .map(|inner| Arc::new(FfiFileHistoryNextPageTicket { inner }))
    }

    /// 在 Tokio 后台读取文件历史下一页，不持锁修改状态机。
    pub async fn prepare_next_page_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileHistoryNextPageTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedFileHistoryNextPage>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_next_page_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedFileHistoryNextPage { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交文件历史下一页并追加到提交存储。
    pub fn commit_next_page_read(
        &self,
        ticket: Arc<FfiFileHistoryNextPageTicket>,
        prepared: Arc<FfiPreparedFileHistoryNextPage>,
        cancelled: bool,
    ) -> FfiFileHistoryNextPageOutcome {
        self.inner
            .commit_next_page_read(&ticket.inner, &prepared.inner, cancelled)
            .into()
    }

    /// 在主线程同步处理文件历史下一页失败或取消。
    pub fn fail_next_page_read(&self, ticket: Arc<FfiFileHistoryNextPageTicket>) -> bool {
        self.inner.fail_next_page_read(&ticket.inner)
    }

    /// 异步执行下一页加载并追加到提交存储。
    pub async fn execute_next_page(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileHistoryNextPageTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiFileHistoryNextPageOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_next_page(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 同步准备加载当前选中提交详情。
    pub fn prepare_load_detail(
        &self,
        show_large: bool,
        records: bool,
        refreshing: bool,
    ) -> FfiFileHistoryDetailPrepareOutcome {
        self.inner
            .prepare_load_detail(show_large, records, refreshing)
            .into()
    }

    /// 在 Tokio 后台读取所选提交详情，不持锁修改状态机。
    pub async fn prepare_detail_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileHistoryDetailTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedFileHistoryDetail>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_detail_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedFileHistoryDetail { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交所选提交详情读取结果。
    pub fn commit_detail_read(
        &self,
        ticket: Arc<FfiFileHistoryDetailTicket>,
        prepared: Arc<FfiPreparedFileHistoryDetail>,
        cancelled: bool,
    ) -> Result<FfiFileHistoryDetailOutcome, FfiHistoryError> {
        FfiFileHistoryDetailOutcome::try_from(self.inner.commit_detail_read(
            &ticket.inner,
            &prepared.inner,
            cancelled,
        ))
    }

    /// 在主线程同步处理所选提交详情失败或取消。
    pub fn fail_detail_read(
        &self,
        ticket: Arc<FfiFileHistoryDetailTicket>,
        cancelled: bool,
    ) -> bool {
        self.inner.fail_detail_read(&ticket.inner, cancelled)
    }

    /// 异步执行所选提交详情读取。
    pub async fn execute_load_detail(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileHistoryDetailTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiFileHistoryDetailOutcome, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            let outcome = engine
                .execute_load_detail(&core_runner, &core_ticket, &cancel)
                .await?;

            FfiFileHistoryDetailOutcome::try_from(outcome)
        })
        .await
    }

    /// 为时间线可见行申请对象能力准备票据。
    pub fn prepare_target(&self, commit_id: String) -> Option<Arc<FfiFileHistoryTargetTicket>> {
        self.inner
            .prepare_target(&commit_id)
            .map(|inner| Arc::new(FfiFileHistoryTargetTicket { inner }))
    }

    /// 在 Tokio 后台读取时间线行对象能力，不持锁修改状态机。
    pub async fn prepare_target_read(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileHistoryTargetTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Arc<FfiPreparedFileHistoryTarget>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .prepare_target_read(&core_runner, &core_ticket, &cancel)
                .await
                .map(|inner| Arc::new(FfiPreparedFileHistoryTarget { inner }))
                .map_err(Into::into)
        })
        .await
    }

    /// 在主线程同步提交时间线行对象能力。
    pub fn commit_target_read(
        &self,
        ticket: Arc<FfiFileHistoryTargetTicket>,
        prepared: Arc<FfiPreparedFileHistoryTarget>,
        cancelled: bool,
    ) -> Option<FfiFileHistoryTarget> {
        self.inner
            .commit_target_read(&ticket.inner, &prepared.inner, cancelled)
            .map(Into::into)
    }

    /// 在主线程清理时间线行对象能力取消令牌。
    pub fn fail_target_read(&self, ticket: Arc<FfiFileHistoryTargetTicket>) -> bool {
        self.inner.fail_target_read(&ticket.inner)
    }

    /// 异步执行时间线行对象能力读取。
    pub async fn execute_prepare_target(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileHistoryTargetTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Option<FfiFileHistoryTarget>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            let target = engine
                .execute_prepare_target(&core_runner, &core_ticket, &cancel)
                .await?;

            Ok(target.map(Into::into))
        })
        .await
    }

    /// 关闭文件历史并清空状态。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 文件原文与 Blame 加载协调无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiFileContentStateEngine {
    /// 底层文件内容状态机。
    inner: Arc<FileContentStateEngine>,
}

impl FfiFileContentStateEngine {
    /// 包装已有文件内容状态机。
    pub(crate) fn from_core(inner: Arc<FileContentStateEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiFileContentStateEngine {
    /// 创建独立的文件内容无头状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(FileContentStateEngine::new()),
        })
    }

    /// 返回当前实际解析出的提交哈希。
    pub fn resolved_revision(&self) -> Option<String> {
        self.inner.resolved_revision()
    }

    /// 返回已加载的文件原文。
    pub fn content(&self) -> Option<FfiFileRevisionContent> {
        self.inner.content().map(Into::into)
    }

    /// 返回已加载的 Blame 结果。
    pub fn blame(&self) -> Result<Option<FfiFileBlame>, FfiHistoryError> {
        self.inner.blame().map(FfiFileBlame::try_from).transpose()
    }

    /// 按需分页切片读取原文紧凑显示行缓冲区。
    pub fn content_lines_slice(&self, offset: u64, limit: u64) -> FfiFlatTextLines {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner.content_lines_slice(offset, limit).into()
    }

    /// 按需分页切片读取 Blame 紧凑显示行缓冲区。
    pub fn blame_lines_slice(&self, offset: u64, limit: u64) -> FfiFlatTextLines {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner.blame_lines_slice(offset, limit).into()
    }

    /// 按需分页切片读取 Blame 分组列表。
    pub fn blame_groups_slice(&self, offset: u64, limit: u64) -> Vec<FfiBlameGroup> {
        let offset = to_usize(offset).unwrap_or(usize::MAX);
        let limit = to_usize(limit).unwrap_or(usize::MAX);
        self.inner
            .blame_groups_slice(offset, limit)
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回文件内容状态只读快照。
    pub fn snapshot(&self) -> FfiFileContentStateSnapshot {
        self.inner.snapshot().into()
    }

    /// 打开指定文件与版本并触发一次加载决策。
    pub fn open(
        &self,
        path: String,
        revision: Option<String>,
        mode: FfiFileContentMode,
        head: Option<String>,
    ) -> FfiFileContentLoadDecision {
        self.inner
            .open(&path, revision.as_deref(), mode.into(), head.as_deref())
            .into()
    }

    /// 切换显式选定版本。
    pub fn select_revision(
        &self,
        revision: Option<String>,
        records: bool,
    ) -> Option<FfiFileContentLoadDecision> {
        self.inner
            .select_revision(revision.as_deref(), records)
            .map(Into::into)
    }

    /// 切换到同一版本下的另一个文件。
    pub fn select_path(&self, path: String, records: bool) -> Option<FfiFileContentLoadDecision> {
        self.inner.select_path(&path, records).map(Into::into)
    }

    /// 切换显示模式。
    pub fn set_mode(
        &self,
        mode: FfiFileContentMode,
        records: bool,
    ) -> Option<FfiFileContentLoadDecision> {
        self.inner.set_mode(mode.into(), records).map(Into::into)
    }

    /// 更新高亮提交哈希。
    pub fn set_highlighted_commit(&self, commit: Option<String>) {
        self.inner.set_highlighted_commit(commit);
    }

    /// `HEAD` 变化时按需重读跟随 `HEAD` 的内容。
    pub fn update_head(
        &self,
        head: Option<String>,
        records: bool,
    ) -> Option<FfiFileContentLoadDecision> {
        self.inner
            .update_head(head.as_deref(), records)
            .map(Into::into)
    }

    /// 发起一次新加载。
    pub fn begin_load(&self, records: bool) -> FfiFileContentLoadDecision {
        self.inner.begin_load(records).into()
    }

    /// 异步读取文件原文。
    pub async fn execute_load_content(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileContentLoadTicket>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiFileRevisionContent, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            engine
                .execute_load_content(&core_runner, &core_ticket, &cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
    }

    /// 异步读取贡献者列表。
    pub async fn execute_load_contributors(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileContentLoadTicket>,
        resolved_path: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiFileContributor>, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            let list = engine
                .execute_load_contributors(&core_runner, &core_ticket, &resolved_path, &cancel)
                .await?;

            Ok(list.into_iter().map(Into::into).collect())
        })
        .await
    }

    /// 异步读取逐行 Blame 追溯。
    pub async fn execute_load_blame(
        &self,
        runner: Arc<FfiGitRunner>,
        ticket: Arc<FfiFileContentLoadTicket>,
        resolved_path: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiFileBlame, FfiHistoryError> {
        let engine = Arc::clone(&self.inner);
        let core_ticket = ticket.inner.clone();
        let cancel = cancel_token.inner();

        run_history_task(runner.inner().clone(), move |core_runner| async move {
            let blame = engine
                .execute_load_blame(&core_runner, &core_ticket, &resolved_path, &cancel)
                .await?;

            FfiFileBlame::try_from(blame)
        })
        .await
    }

    /// 在代次有效时写入读取到的原文、Blame 与贡献者结果。
    pub fn apply_loaded(
        &self,
        ticket: Arc<FfiFileContentLoadTicket>,
        content: FfiFileRevisionContent,
        blame: Option<FfiFileBlame>,
        contributors: Vec<FfiFileContributor>,
    ) -> Result<Option<FfiFileContentLoadedOutcome>, FfiHistoryError> {
        let core_content = FileRevisionContent {
            path: content.path,
            data: content.data,
            unavailable: content.unavailable.map(Into::into),
            lines: content.lines.into(),
        };

        let core_blame = blame.map(|ffi_blame| {
            let commits = ffi_blame
                .commits
                .into_iter()
                .map(|c| {
                    let id = c.id.clone();

                    (
                        id,
                        spooky_core::file_views::BlameCommit {
                            id: c.id,
                            author: c.author,
                            author_email: c.author_email,
                            author_timestamp: c.author_timestamp,
                            committer: c.committer,
                            committer_email: c.committer_email,
                            commit_timestamp: c.commit_timestamp,
                            summary: c.summary,
                        },
                    )
                })
                .collect();

            let groups = ffi_blame
                .groups
                .into_iter()
                .map(|g| spooky_core::file_views::BlameGroup {
                    commit_id: g.commit_id,
                    first_line: g.first_line,
                    line_count: g.line_count,
                    original_line: g.original_line,
                })
                .collect();

            let packed = CompactDisplayLines {
                bytes: ffi_blame.lines_bytes,
                line_lengths: ffi_blame.line_lengths,
            };

            spooky_core::file_views::FileBlame {
                commits,
                groups,
                lines: packed.materialize(),
            }
        });

        let core_contributors: Vec<spooky_core::file_views::FileContributor> =
            contributors.into_iter().map(Into::into).collect();

        self.inner
            .apply_loaded(&ticket.inner, core_content, core_blame, core_contributors)
            .map(FfiFileContentLoadedOutcome::try_from)
            .transpose()
    }

    /// 读取失败时记录失败状态。
    pub fn fail_load(&self, ticket: Arc<FfiFileContentLoadTicket>) -> bool {
        self.inner.fail_load(&ticket.inner)
    }

    /// 关闭视图并清空全部状态。
    pub fn close(&self) {
        self.inner.close();
    }
}
