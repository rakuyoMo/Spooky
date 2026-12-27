//! 核心运行配置存储、仓库书签树与工作树协调引擎的 UniFFI 导出层。

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use spooky_core::engine::bookmarks::{
    Bookmark, BookmarkDeleteTarget, BookmarkEngine, BookmarkMutationError, BookmarkWorktreesEngine,
    BookmarkWriteOutcome, WorktreeReader,
};
use spooky_core::engine::ports::{EngineEventBus, EngineEventSink, PersistencePort};
use spooky_core::engine::settings::{EngineSettings, EngineSettingsStore, ServerConfirmationKind};

use crate::history::{FfiDiffOptions, FfiMergeDiffMode};
use crate::references::FfiWorktree;
use crate::sync::{FfiMergeOptions, FfiPushOptions};

use super::file_persistence::FfiFilePersistence;
use super::{
    FfiEngineEventSink, FfiEngineEventSinkAdapter, FfiEngineRepositoryLocation,
    FfiPersistenceAdapter, FfiPersistenceDisposition, FfiPersistencePort,
    FfiWorktreeFinishListener, FfiWorktreeReader, FfiWorktreeReaderAdapter, adapt_worktree_finish,
};

/// 服务器仓库高风险操作确认弹窗种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiServerConfirmationKind {
    /// 丢弃块或行。
    DiscardChunks,

    /// 丢弃所选文件或全部改动。
    DiscardChanges,

    /// 永久删除文件。
    DeletePermanently,

    /// 恢复文件到指定版本。
    RestoreFiles,
}

impl From<ServerConfirmationKind> for FfiServerConfirmationKind {
    fn from(kind: ServerConfirmationKind) -> Self {
        match kind {
            ServerConfirmationKind::DiscardChunks => Self::DiscardChunks,
            ServerConfirmationKind::DiscardChanges => Self::DiscardChanges,
            ServerConfirmationKind::DeletePermanently => Self::DeletePermanently,
            ServerConfirmationKind::RestoreFiles => Self::RestoreFiles,
        }
    }
}

impl From<FfiServerConfirmationKind> for ServerConfirmationKind {
    fn from(kind: FfiServerConfirmationKind) -> Self {
        match kind {
            FfiServerConfirmationKind::DiscardChunks => Self::DiscardChunks,
            FfiServerConfirmationKind::DiscardChanges => Self::DiscardChanges,
            FfiServerConfirmationKind::DeletePermanently => Self::DeletePermanently,
            FfiServerConfirmationKind::RestoreFiles => Self::RestoreFiles,
        }
    }
}

/// 核心运行配置快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiEngineSettings {
    /// 历史分页大小。
    pub history_page_size: i64,

    /// 大 Diff 警告阈值（KiB）。
    pub diff_warning_kilobytes: i64,

    /// 全局 Diff 选项。
    pub diff_options: FfiDiffOptions,

    /// 自动获取周期（秒），`0` 表示仅手动获取。
    pub auto_fetch_interval: i64,

    /// 进入仓库视图时是否立即获取。
    pub fetches_on_enter: bool,

    /// 检出 / 拉取 / 合并后是否自动更新子模块。
    pub auto_updates_submodules: bool,

    /// 默认合并提交 Diff 模式。
    pub default_merge_diff_mode: FfiMergeDiffMode,

    /// 本机文件监听与服务器轮询是否自动刷新仓库。
    pub auto_reloads_repository: bool,

    /// 被本地改动挡住时是否询问自动储藏。
    pub offers_auto_stash: bool,

    /// 储藏时是否包含未跟踪文件。
    pub stash_includes_untracked: bool,

    /// 提交空变更前是否警告。
    pub warns_empty_commit: bool,

    /// 导出补丁时是否省略路径前缀。
    pub omits_patch_prefixes: bool,

    /// 工作区列表是否显示忽略文件。
    pub shows_ignored_files: bool,

    /// 工作区列表是否显示 assume-unchanged 文件。
    pub shows_assume_unchanged_files: bool,

    /// 工作区列表是否仅显示冲突文件。
    pub shows_only_conflict_files: bool,

    /// 获取是否覆盖全部远端。
    pub fetch_all_remotes: bool,

    /// 获取是否清理远端已删除引用。
    pub fetch_prune: bool,

    /// 获取是否递归子模块。
    pub fetch_submodules: bool,

    /// 拉取是否使用变基。
    pub pull_use_rebase: bool,

    /// 拉取是否校验提交签名。
    pub pull_verify_signatures: bool,

    /// 推送的附带选项。
    pub push_options: FfiPushOptions,

    /// 合并的显式选项。
    pub merge_options: FfiMergeOptions,

    /// 各项确认对话框的启用状态。
    pub confirmations: HashMap<FfiServerConfirmationKind, bool>,

    /// 判定陈旧分支的月数阈值。
    pub stale_branch_months: i64,

    /// 提交信息含注释行时是否先弹窗提示。
    pub warns_commit_comments: bool,

    /// 提交信息含注释行时是否自动去除注释行。
    pub strips_commit_comments: bool,

    /// 提交时是否自动追加 Signed-off-by 尾注。
    pub adds_commit_sign_off: bool,
}

impl From<EngineSettings> for FfiEngineSettings {
    fn from(settings: EngineSettings) -> Self {
        Self {
            history_page_size: settings.history_page_size,
            diff_warning_kilobytes: settings.diff_warning_kilobytes,
            diff_options: settings.diff_options.into(),
            auto_fetch_interval: settings.auto_fetch_interval,
            fetches_on_enter: settings.fetches_on_enter,
            auto_updates_submodules: settings.auto_updates_submodules,
            default_merge_diff_mode: settings.default_merge_diff_mode.into(),
            auto_reloads_repository: settings.auto_reloads_repository,
            offers_auto_stash: settings.offers_auto_stash,
            stash_includes_untracked: settings.stash_includes_untracked,
            warns_empty_commit: settings.warns_empty_commit,
            omits_patch_prefixes: settings.omits_patch_prefixes,
            shows_ignored_files: settings.shows_ignored_files,
            shows_assume_unchanged_files: settings.shows_assume_unchanged_files,
            shows_only_conflict_files: settings.shows_only_conflict_files,
            fetch_all_remotes: settings.fetch_all_remotes,
            fetch_prune: settings.fetch_prune,
            fetch_submodules: settings.fetch_submodules,
            pull_use_rebase: settings.pull_use_rebase,
            pull_verify_signatures: settings.pull_verify_signatures,
            push_options: settings.push_options.into(),
            merge_options: settings.merge_options.into(),
            confirmations: settings
                .confirmations
                .into_iter()
                .map(|(kind, enabled)| (kind.into(), enabled))
                .collect(),
            stale_branch_months: settings.stale_branch_months,
            warns_commit_comments: settings.warns_commit_comments,
            strips_commit_comments: settings.strips_commit_comments,
            adds_commit_sign_off: settings.adds_commit_sign_off,
        }
    }
}

impl From<FfiEngineSettings> for EngineSettings {
    fn from(settings: FfiEngineSettings) -> Self {
        Self {
            history_page_size: settings.history_page_size,
            diff_warning_kilobytes: settings.diff_warning_kilobytes,
            diff_options: settings.diff_options.into(),
            auto_fetch_interval: settings.auto_fetch_interval,
            fetches_on_enter: settings.fetches_on_enter,
            auto_updates_submodules: settings.auto_updates_submodules,
            default_merge_diff_mode: settings.default_merge_diff_mode.into(),
            auto_reloads_repository: settings.auto_reloads_repository,
            offers_auto_stash: settings.offers_auto_stash,
            stash_includes_untracked: settings.stash_includes_untracked,
            warns_empty_commit: settings.warns_empty_commit,
            omits_patch_prefixes: settings.omits_patch_prefixes,
            shows_ignored_files: settings.shows_ignored_files,
            shows_assume_unchanged_files: settings.shows_assume_unchanged_files,
            shows_only_conflict_files: settings.shows_only_conflict_files,
            fetch_all_remotes: settings.fetch_all_remotes,
            fetch_prune: settings.fetch_prune,
            fetch_submodules: settings.fetch_submodules,
            pull_use_rebase: settings.pull_use_rebase,
            pull_verify_signatures: settings.pull_verify_signatures,
            push_options: settings.push_options.into(),
            merge_options: settings.merge_options.into(),
            confirmations: settings
                .confirmations
                .into_iter()
                .map(|(kind, enabled)| (kind.into(), enabled))
                .collect(),
            stale_branch_months: settings.stale_branch_months,
            warns_commit_comments: settings.warns_commit_comments,
            strips_commit_comments: settings.strips_commit_comments,
            adds_commit_sign_off: settings.adds_commit_sign_off,
        }
    }
}

/// 核心运行配置存储的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiEngineSettingsStore {
    /// 底层核心运行配置存储。
    inner: Arc<EngineSettingsStore>,
}

impl FfiEngineSettingsStore {
    /// 包装已有存储句柄。
    pub(crate) fn from_inner(inner: Arc<EngineSettingsStore>) -> Arc<Self> {
        Arc::new(Self { inner })
    }

    /// 取出底层配置存储共享句柄。
    pub(crate) fn inner(&self) -> &Arc<EngineSettingsStore> {
        &self.inner
    }
}

#[uniffi::export]
impl FfiEngineSettingsStore {
    /// 独立构造运行配置存储实例。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(EngineSettingsStore::new(port, None)),
        })
    }

    /// 使用 Rust 原生 `FfiFilePersistence` 构造运行配置存储实例，消除跨 FFI 回调开销。
    #[uniffi::constructor]
    pub fn with_file_persistence(persistence: Arc<FfiFilePersistence>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = persistence.inner();

        Arc::new(Self {
            inner: Arc::new(EngineSettingsStore::new(port, None)),
        })
    }

    /// 返回当前缓存的配置快照。
    pub fn current(&self) -> FfiEngineSettings {
        self.inner.current().into()
    }

    /// 从持久化端口重新加载配置并在变化时通知订阅者。
    pub fn reload(&self) -> FfiEngineSettings {
        self.inner.reload().into()
    }

    /// 更新自动获取间隔并刷新快照。
    pub fn set_auto_fetch_interval(&self, interval: i64) -> FfiEngineSettings {
        self.inner.set_auto_fetch_interval(interval).into()
    }

    /// 更新进入仓库视图时是否立即获取并刷新快照。
    pub fn set_fetches_on_enter(&self, enabled: bool) -> FfiEngineSettings {
        self.inner.set_fetches_on_enter(enabled).into()
    }

    /// 更新指定服务器高风险操作确认开关并刷新快照。
    pub fn set_confirmation(
        &self,
        kind: FfiServerConfirmationKind,
        enabled: bool,
    ) -> FfiEngineSettings {
        self.inner.set_confirmation(kind.into(), enabled).into()
    }

    /// 写入布尔配置项并按变更情况刷新快照。
    pub fn set_bool(&self, key: String, value: bool) -> FfiEngineSettings {
        self.inner.set_bool(&key, value).into()
    }

    /// 写入整数配置项并按变更情况刷新快照。
    pub fn set_integer(&self, key: String, value: i64) -> FfiEngineSettings {
        self.inner.set_integer(&key, value).into()
    }

    /// 写入字符串配置项并按变更情况刷新快照。
    pub fn set_string(&self, key: String, value: String) -> FfiEngineSettings {
        self.inner.set_string(&key, &value).into()
    }
}

/// 仓库管理书签项的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBookmark {
    /// 书签稳定标识。
    pub id: String,

    /// 用户可修改的名称。
    pub name: String,

    /// 仓库位置；文件夹为 `None`。
    pub location: Option<FfiEngineRepositoryLocation>,

    /// 子书签列表。
    pub children: Vec<FfiBookmark>,

    /// 最近一次在窗口中打开的 Unix 秒时间戳。
    pub last_opened_unix_secs: Option<f64>,
}

impl From<Bookmark> for FfiBookmark {
    fn from(bookmark: Bookmark) -> Self {
        Self {
            id: bookmark.id,
            name: bookmark.name,
            location: bookmark.location.map(Into::into),
            children: bookmark.children.into_iter().map(Into::into).collect(),
            last_opened_unix_secs: bookmark.last_opened,
        }
    }
}

impl From<FfiBookmark> for Bookmark {
    fn from(bookmark: FfiBookmark) -> Self {
        Self {
            id: bookmark.id,
            name: bookmark.name,
            location: bookmark.location.map(Into::into),
            children: bookmark.children.into_iter().map(Into::into).collect(),
            last_opened: bookmark.last_opened_unix_secs,
        }
    }
}

/// 书签删除目标快照及其所在父文件夹标识的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBookmarkDeleteTarget {
    /// 用户确认删除时的书签子树快照。
    pub bookmark: FfiBookmark,

    /// 用户确认删除时该书签所在的父文件夹标识（顶层为 `None`）。
    pub parent_id: Option<String>,
}

impl From<FfiBookmarkDeleteTarget> for BookmarkDeleteTarget {
    fn from(target: FfiBookmarkDeleteTarget) -> Self {
        Self {
            bookmark: target.bookmark.into(),
            parent_id: target.parent_id,
        }
    }
}

/// 书签变更操作失败原因的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Error)]
pub enum FfiBookmarkMutationError {
    /// 书签分桶或 JSON 载荷损坏，已保护原文件且未修改内存状态。
    CorruptedData,

    /// 目标文件夹不存在、不是文件夹、形成环或超出最大嵌套深度。
    InvalidTarget,

    /// 检测到不可自动合并的并发冲突。
    Conflict,

    /// 持久化写入或序列化失败。
    WriteFailed,
}

impl fmt::Display for FfiBookmarkMutationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        BookmarkMutationError::from(*self).fmt(formatter)
    }
}

impl std::error::Error for FfiBookmarkMutationError {}

impl From<BookmarkMutationError> for FfiBookmarkMutationError {
    fn from(error: BookmarkMutationError) -> Self {
        match error {
            BookmarkMutationError::CorruptedData => Self::CorruptedData,
            BookmarkMutationError::InvalidTarget => Self::InvalidTarget,
            BookmarkMutationError::Conflict => Self::Conflict,
            BookmarkMutationError::WriteFailed => Self::WriteFailed,
        }
    }
}

impl From<FfiBookmarkMutationError> for BookmarkMutationError {
    fn from(error: FfiBookmarkMutationError) -> Self {
        match error {
            FfiBookmarkMutationError::CorruptedData => Self::CorruptedData,
            FfiBookmarkMutationError::InvalidTarget => Self::InvalidTarget,
            FfiBookmarkMutationError::Conflict => Self::Conflict,
            FfiBookmarkMutationError::WriteFailed => Self::WriteFailed,
        }
    }
}

/// 书签新增操作成功结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBookmarkWriteOutcome {
    /// 新建或复用已有书签的稳定标识。
    pub id: String,

    /// 本次变更的持久化处置结果。
    pub disposition: FfiPersistenceDisposition,
}

impl From<BookmarkWriteOutcome> for FfiBookmarkWriteOutcome {
    fn from(outcome: BookmarkWriteOutcome) -> Self {
        Self {
            id: outcome.id,
            disposition: outcome.disposition.into(),
        }
    }
}

/// 书签引擎全量状态的单次 FFI 快照。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiBookmarkSnapshot {
    /// 顶层书签列表。
    pub items: Vec<FfiBookmark>,

    /// 最近一次清空最近打开列表的时间（Unix 秒）。
    pub recents_cleared: Option<f64>,

    /// 当前被标记为失效的仓库位置列表。
    pub missing: Vec<FfiEngineRepositoryLocation>,

    /// 当前被标记为目录不存在的仓库位置列表。
    pub directory_gone: Vec<FfiEngineRepositoryLocation>,
}

/// 仓库书签引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiBookmarkEngine {
    /// 底层跨窗口书签引擎。
    inner: Arc<BookmarkEngine>,
}

impl FfiBookmarkEngine {
    /// 包装已有书签引擎句柄。
    pub(crate) fn from_inner(inner: Arc<BookmarkEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }

    /// 取出底层 `BookmarkEngine` 引用。
    pub(crate) fn inner(&self) -> &BookmarkEngine {
        self.inner.as_ref()
    }
}

#[uniffi::export]
impl FfiBookmarkEngine {
    /// 独立构造仓库书签引擎。
    #[uniffi::constructor]
    pub fn new(persistence: Box<dyn FfiPersistencePort>) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(BookmarkEngine::new(port, None)),
        })
    }

    /// 返回当前顶层书签列表拷贝。
    pub fn items(&self) -> Vec<FfiBookmark> {
        self.inner.items().into_iter().map(Into::into).collect()
    }

    /// 单次读取书签树、最近清空时间与失效标记集合快照。
    pub fn snapshot(&self) -> FfiBookmarkSnapshot {
        let snapshot = self.inner.snapshot();

        FfiBookmarkSnapshot {
            items: snapshot.items.into_iter().map(Into::into).collect(),
            recents_cleared: snapshot.recents_cleared,
            missing: snapshot.missing.into_iter().map(Into::into).collect(),
            directory_gone: snapshot
                .directory_gone
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }

    /// 按先序排列返回全部仓库书签。
    pub fn repositories(&self) -> Vec<FfiBookmark> {
        self.inner
            .repositories()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回上次清空最近打开列表之后打开过的仓库书签。
    pub fn recently_opened(&self) -> Vec<FfiBookmark> {
        self.inner
            .recently_opened()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回最近一次清空最近打开列表的时间（Unix 秒）。
    pub fn recents_cleared(&self) -> Option<f64> {
        self.inner.recents_cleared()
    }

    /// 返回当前状态的单调修订号。
    pub fn revision(&self) -> u64 {
        self.inner.revision()
    }

    /// 从持久化端口重新加载书签树与最近打开清空时刻，返回可见状态是否发生变化。
    pub fn reload(&self) -> bool {
        self.inner.reload()
    }

    /// 按标识查找书签。
    pub fn bookmark(&self, id: String) -> Option<FfiBookmark> {
        self.inner.bookmark(&id).map(Into::into)
    }

    /// 按仓库位置查找书签。
    pub fn bookmark_for_location(
        &self,
        location: FfiEngineRepositoryLocation,
    ) -> Option<FfiBookmark> {
        self.inner
            .bookmark_for_location(&location.into())
            .map(Into::into)
    }

    /// 返回书签所在的文件夹标识。
    pub fn parent_of(&self, id: String) -> Option<String> {
        self.inner.parent_of(&id)
    }

    /// 判断仓库是否已被标记为失效。
    pub fn is_missing(&self, location: FfiEngineRepositoryLocation) -> bool {
        self.inner.is_missing(&location.into())
    }

    /// 判断仓库是否已被标记为目录不存在。
    pub fn is_directory_gone(&self, location: FfiEngineRepositoryLocation) -> bool {
        self.inner.is_directory_gone(&location.into())
    }

    /// 清空最近打开列表并返回本次持久化处置结果。
    pub fn clear_recently_opened(&self, at_unix_secs: Option<f64>) -> FfiPersistenceDisposition {
        self.inner.clear_recently_opened(at_unix_secs).into()
    }

    /// 标记仓库失效状态。
    pub fn mark_missing(&self, location: FfiEngineRepositoryLocation, directory_gone: bool) {
        self.inner.mark_missing(&location.into(), directory_gone);
    }

    /// 清除仓库失效标记。
    pub fn mark_available(&self, location: FfiEngineRepositoryLocation) {
        self.inner.mark_available(&location.into());
    }

    /// 加入仓库书签，返回书签标识与持久化处置结果。
    pub fn add(
        &self,
        location: FfiEngineRepositoryLocation,
        into_folder: Option<String>,
        at_index: Option<u64>,
    ) -> Result<FfiBookmarkWriteOutcome, FfiBookmarkMutationError> {
        self.inner
            .add(
                location.into(),
                into_folder.as_deref(),
                at_index.and_then(|idx| usize::try_from(idx).ok()),
            )
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 新建文件夹，返回文件夹标识与持久化处置结果。
    pub fn add_folder(
        &self,
        name: String,
        into_folder: Option<String>,
        at_index: Option<u64>,
    ) -> Result<FfiBookmarkWriteOutcome, FfiBookmarkMutationError> {
        self.inner
            .add_folder(
                &name,
                into_folder.as_deref(),
                at_index.and_then(|idx| usize::try_from(idx).ok()),
            )
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 记下仓库在窗口中打开的时间并移除失效标记。
    pub fn record_opened(
        &self,
        location: FfiEngineRepositoryLocation,
        at_unix_secs: Option<f64>,
    ) -> Result<FfiPersistenceDisposition, FfiBookmarkMutationError> {
        self.inner
            .record_opened(location.into(), at_unix_secs)
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 将已有书签位置重定向到新规范位置。
    pub fn relocate(
        &self,
        location: FfiEngineRepositoryLocation,
        to_canonical: FfiEngineRepositoryLocation,
    ) -> Result<FfiPersistenceDisposition, FfiBookmarkMutationError> {
        self.inner
            .relocate(&location.into(), &to_canonical.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 重命名指定标识的书签或文件夹。
    pub fn rename(
        &self,
        id: String,
        to_name: String,
    ) -> Result<FfiPersistenceDisposition, FfiBookmarkMutationError> {
        self.inner
            .rename(&id, &to_name)
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 基于显式冻结的原名称基准重命名指定书签或文件夹。
    pub fn rename_from(
        &self,
        id: String,
        expected_name: String,
        to_name: String,
    ) -> Result<FfiPersistenceDisposition, FfiBookmarkMutationError> {
        self.inner
            .rename_from(&id, &expected_name, &to_name)
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 判断能否把指定书签移入目标文件夹。
    pub fn can_move(&self, ids: Vec<String>, into_folder: Option<String>) -> bool {
        self.inner.can_move(&ids, into_folder.as_deref())
    }

    /// 移动书签到指定文件夹与索引位置。
    pub fn move_bookmarks(
        &self,
        ids: Vec<String>,
        into_folder: Option<String>,
        at_index: Option<u64>,
    ) -> Result<FfiPersistenceDisposition, FfiBookmarkMutationError> {
        self.inner
            .move_bookmarks(
                &ids,
                into_folder.as_deref(),
                at_index.and_then(|idx| usize::try_from(idx).ok()),
            )
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 删除指定标识集合的书签。
    pub fn delete(
        &self,
        ids: Vec<String>,
    ) -> Result<FfiPersistenceDisposition, FfiBookmarkMutationError> {
        self.inner.delete(&ids).map(Into::into).map_err(Into::into)
    }

    /// 按确认删除时捕获的书签子树与父文件夹快照原子删除目标书签。
    pub fn delete_targets(
        &self,
        targets: Vec<FfiBookmarkDeleteTarget>,
        require_persisted: bool,
    ) -> Result<FfiPersistenceDisposition, FfiBookmarkMutationError> {
        let converted: Vec<BookmarkDeleteTarget> = targets.into_iter().map(Into::into).collect();

        self.inner
            .delete_targets(&converted, require_persisted)
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 按显示名自然排序指定文件夹的直接子项。
    pub fn sort_children(
        &self,
        of_folder: Option<String>,
    ) -> Result<FfiPersistenceDisposition, FfiBookmarkMutationError> {
        self.inner
            .sort_children(of_folder.as_deref())
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 判定打开仓库时是否应自动加入书签。
    pub fn should_add_on_open(
        &self,
        opening: FfiEngineRepositoryLocation,
        verified: FfiEngineRepositoryLocation,
        shows_worktrees: bool,
        worktrees: Option<Vec<FfiWorktree>>,
    ) -> bool {
        let converted: Option<Vec<_>> =
            worktrees.map(|list| list.into_iter().map(Into::into).collect());

        self.inner.should_add_on_open(
            &opening.into(),
            &verified.into(),
            shows_worktrees,
            converted.as_deref(),
        )
    }
}

/// 单个仓库工作树缓存条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorktreeListEntry {
    /// 所属仓库位置。
    pub location: FfiEngineRepositoryLocation,

    /// 其它非裸工作树列表。
    pub worktrees: Vec<FfiWorktree>,
}

/// 仓库管理列表工作树协调引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiBookmarkWorktreesEngine {
    /// 底层工作树协调引擎。
    inner: Arc<BookmarkWorktreesEngine>,
}

impl FfiBookmarkWorktreesEngine {
    /// 包装已有工作树协调引擎句柄。
    pub(crate) fn from_inner(inner: Arc<BookmarkWorktreesEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiBookmarkWorktreesEngine {
    /// 独立构造工作树协调引擎。
    #[uniffi::constructor]
    pub fn new(
        persistence: Box<dyn FfiPersistencePort>,
        reader: Box<dyn FfiWorktreeReader>,
        on_finish: Option<Box<dyn FfiWorktreeFinishListener>>,
        event_sink: Option<Box<dyn FfiEngineEventSink>>,
    ) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));
        let core_reader: Arc<dyn WorktreeReader> = Arc::new(FfiWorktreeReaderAdapter::new(reader));

        let event_bus = event_sink.map(|sink| {
            let bus = Arc::new(EngineEventBus::new());
            let adapter: Arc<dyn EngineEventSink> = Arc::new(FfiEngineEventSinkAdapter::new(sink));
            bus.subscribe(adapter);
            bus
        });

        Arc::new(Self {
            inner: Arc::new(BookmarkWorktreesEngine::new(
                port,
                core_reader,
                event_bus,
                on_finish.map(adapt_worktree_finish),
            )),
        })
    }

    /// 过滤当前仓库之外的非裸工作树，并按目录名自然排序升序排列。
    pub fn others_of(&self, items: Vec<FfiWorktree>) -> Vec<FfiWorktree> {
        let converted: Vec<_> = items.into_iter().map(Into::into).collect();

        BookmarkWorktreesEngine::others_of(&converted)
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回当前已缓存的工作树结果条目列表。
    pub fn lists(&self) -> Vec<FfiWorktreeListEntry> {
        self.inner
            .lists()
            .into_iter()
            .map(|(location, worktrees)| FfiWorktreeListEntry {
                location: location.into(),
                worktrees: worktrees.into_iter().map(Into::into).collect(),
            })
            .collect()
    }

    /// 返回指定仓库已读取到的其它工作树列表。
    pub fn list_for(&self, location: FfiEngineRepositoryLocation) -> Option<Vec<FfiWorktree>> {
        self.inner
            .list_for(&location.into())
            .map(|list| list.into_iter().map(Into::into).collect())
    }

    /// 返回当前正在进行中的工作树读取数量。
    pub fn in_flight_count(&self) -> u64 {
        self.inner.in_flight_count() as u64
    }

    /// 书签上次是否展开着工作树。
    pub fn is_expanded(&self, id: String) -> bool {
        self.inner.is_expanded(&id)
    }

    /// 记录书签展开或收起状态。
    pub fn set_expanded(&self, id: String, expanded: bool) {
        self.inner.set_expanded(&id, expanded);
    }

    /// 从持久化端口重新加载工作树展开状态集合。
    pub fn reload(&self) {
        self.inner.reload();
    }

    /// 触发指定仓库列表的异步非交互工作树读取。
    pub fn load(&self, locations: Vec<FfiEngineRepositoryLocation>) {
        let converted: Vec<_> = locations.into_iter().map(Into::into).collect();
        self.inner.load(converted);
    }

    /// 停止全部进行中读取并清空已读结果。
    pub fn reset(&self) {
        self.inner.reset();
    }
}
