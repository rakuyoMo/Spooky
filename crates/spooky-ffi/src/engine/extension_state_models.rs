//! 扩展视图无头状态机（储藏、引用日志、子模块、工作树与嵌套仓库）的 UniFFI 传输模型与票据对象。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;

use spooky_core::engine::extension_states::{
    NestedRepositoryRefreshOutcome, NestedRepositoryRefreshTicket, NestedRepositoryStateSnapshot,
    PreparedNestedRepositoryRefresh, PreparedReflogPage, PreparedStashChanges, PreparedStashDiff,
    PreparedStashRefresh, PreparedSubmoduleRefresh, PreparedWorktreeRefresh, ReflogPageOutcome,
    ReflogPageTicket, ReflogStateSnapshot, StashChangesOutcome, StashChangesTicket,
    StashDiffFailOutcome, StashDiffOutcome, StashDiffTicket, StashRefreshOutcome,
    StashRefreshTicket, StashSelectionId, StashStateSnapshot, SubmoduleRefreshOutcome,
    SubmoduleRefreshTicket, SubmoduleStateSnapshot, WorktreeRefreshOutcome, WorktreeRefreshTicket,
    WorktreeStateSnapshot,
};

use crate::history::{FfiCommitDiff, FfiHistoryError, FfiReflogPage};
use crate::references::FfiWorktree;
use crate::repository::FfiNestedRepository;
use crate::rewrite::FfiHistoryCommit;
use crate::stash::{FfiStashEntry, FfiStashFileChange};
use crate::submodules::{FfiSubmodule, FfiSubmoduleRevision, FfiSubmoduleSummary};

use super::FfiEngineRepositoryLocation;

/// 储藏列表唯一选择标识的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiStashSelectionId {
    /// `stash@{N}` 中的 N，从 0 开始。
    pub index: u64,

    /// 储藏提交的完整哈希。
    pub id: String,
}

impl From<StashSelectionId> for FfiStashSelectionId {
    fn from(value: StashSelectionId) -> Self {
        Self {
            index: value.index as u64,
            id: value.id,
        }
    }
}

impl From<FfiStashSelectionId> for StashSelectionId {
    fn from(value: FfiStashSelectionId) -> Self {
        Self {
            index: usize::try_from(value.index).unwrap_or(usize::MAX),
            id: value.id,
        }
    }
}

/// 储藏列表刷新票据的 UniFFI 不透明句柄。
#[derive(uniffi::Object)]
pub struct FfiStashRefreshTicket {
    /// 底层核心刷新票据。
    pub(crate) inner: StashRefreshTicket,
}

#[uniffi::export]
impl FfiStashRefreshTicket {
    /// 返回发起请求时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 储藏列表刷新结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStashRefreshOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 最新储藏条目列表。
    pub entries: Vec<FfiStashEntry>,

    /// 迁移后的选中项列表。
    pub selected_ids: Vec<FfiStashSelectionId>,

    /// 选中项集合是否发生实质变化。
    pub selection_changed: bool,
}

impl From<StashRefreshOutcome> for FfiStashRefreshOutcome {
    fn from(value: StashRefreshOutcome) -> Self {
        Self {
            applied: value.applied,
            entries: value.entries.into_iter().map(Into::into).collect(),
            selected_ids: value.selected_ids.into_iter().map(Into::into).collect(),
            selection_changed: value.selection_changed,
        }
    }
}

/// 储藏详情变更文件读取票据的 UniFFI 不透明句柄。
#[derive(uniffi::Object)]
pub struct FfiStashChangesTicket {
    /// 底层核心变更文件读取票据。
    pub(crate) inner: StashChangesTicket,
}

#[uniffi::export]
impl FfiStashChangesTicket {
    /// 返回发起请求时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回目标储藏的选择标识。
    pub fn selection_id(&self) -> FfiStashSelectionId {
        self.inner.selection_id.clone().into()
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 储藏详情变更文件读取结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStashChangesOutcome {
    /// 结果是否被当前代次与选区采纳。
    pub applied: bool,

    /// 储藏提交元信息。
    pub commit: Option<FfiHistoryCommit>,

    /// 储藏变更文件列表。
    pub changes: Vec<FfiStashFileChange>,

    /// 结算自动展开阈值后的已展开路径列表。
    pub expanded_paths: Vec<String>,

    /// 满足自动展开阈值而需加载补丁的路径列表。
    pub auto_expand_paths: Vec<String>,
}

impl From<StashChangesOutcome> for FfiStashChangesOutcome {
    fn from(value: StashChangesOutcome) -> Self {
        Self {
            applied: value.applied,
            commit: value.commit.map(Into::into),
            changes: value.changes.into_iter().map(Into::into).collect(),
            expanded_paths: value.expanded_paths,
            auto_expand_paths: value.auto_expand_paths,
        }
    }
}

/// 储藏单文件补丁读取票据的 UniFFI 不透明句柄。
#[derive(uniffi::Object)]
pub struct FfiStashDiffTicket {
    /// 底层核心补丁读取票据。
    pub(crate) inner: StashDiffTicket,
}

#[uniffi::export]
impl FfiStashDiffTicket {
    /// 返回发起请求时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回目标储藏的选择标识。
    pub fn selection_id(&self) -> FfiStashSelectionId {
        self.inner.selection_id.clone().into()
    }

    /// 返回目标文件路径。
    pub fn path(&self) -> String {
        self.inner.change.file.path.clone()
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 储藏单文件补丁读取结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStashDiffOutcome {
    /// 结果是否被当前代次与选区采纳。
    pub applied: bool,

    /// 目标文件路径。
    pub path: String,

    /// 读取到的补丁内容。
    pub diff: Option<FfiCommitDiff>,

    /// 本次读取结束后是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,
}

impl TryFrom<StashDiffOutcome> for FfiStashDiffOutcome {
    type Error = FfiHistoryError;

    fn try_from(value: StashDiffOutcome) -> Result<Self, Self::Error> {
        Ok(Self {
            applied: value.applied,
            path: value.path,
            diff: value.diff.map(FfiCommitDiff::try_from).transpose()?,
            loading_removed: value.loading_removed,
        })
    }
}

/// 储藏单文件补丁读取失败或取消提交结果的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiStashDiffFailOutcome {
    /// 是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,

    /// 是否应向界面报告错误。
    pub should_report: bool,
}

impl From<StashDiffFailOutcome> for FfiStashDiffFailOutcome {
    fn from(value: StashDiffFailOutcome) -> Self {
        Self {
            loading_removed: value.loading_removed,
            should_report: value.should_report,
        }
    }
}

/// 储藏变更集全部展开或收起结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStashExpandAllOutcome {
    /// 最新已展开路径列表。
    pub expanded_paths: Vec<String>,

    /// 新展开且需按需加载补丁的路径列表。
    pub paths_to_load: Vec<String>,
}

/// 储藏状态只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStashStateSnapshot {
    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,

    /// 储藏条目数量。
    pub entry_count: u64,

    /// 首次列表读取是否已完成。
    pub is_loaded: bool,

    /// 是否正在读取储藏列表。
    pub is_loading: bool,

    /// 当前选中的储藏标识列表。
    pub selected_ids: Vec<FfiStashSelectionId>,

    /// 当前单选储藏提交元信息。
    pub commit: Option<FfiHistoryCommit>,

    /// 当前单选储藏变更文件列表。
    pub changes: Vec<FfiStashFileChange>,

    /// 是否正在读取储藏变更文件。
    pub is_loading_changes: bool,

    /// 当前已展开路径列表。
    pub expanded_paths: Vec<String>,

    /// 当前正在读取补丁的路径列表。
    pub loading_paths: Vec<String>,

    /// 当前变更集是否全部展开。
    pub all_items_expanded: bool,
}

impl From<StashStateSnapshot> for FfiStashStateSnapshot {
    fn from(value: StashStateSnapshot) -> Self {
        Self {
            generation: value.generation,
            revision: value.revision,
            entry_count: value.entry_count as u64,
            is_loaded: value.is_loaded,
            is_loading: value.is_loading,
            selected_ids: value.selected_ids.into_iter().map(Into::into).collect(),
            commit: value.commit.map(Into::into),
            changes: value.changes.into_iter().map(Into::into).collect(),
            is_loading_changes: value.is_loading_changes,
            expanded_paths: value.expanded_paths,
            loading_paths: value.loading_paths,
            all_items_expanded: value.all_items_expanded,
        }
    }
}

/// 引用日志分页读取票据的 UniFFI 不透明句柄。
#[derive(uniffi::Object)]
pub struct FfiReflogPageTicket {
    /// 底层核心分页票据。
    pub(crate) inner: ReflogPageTicket,
}

#[uniffi::export]
impl FfiReflogPageTicket {
    /// 返回发起请求时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回目标引用名。
    pub fn reference(&self) -> String {
        self.inner.reference.clone()
    }

    /// 返回生效的搜索关键词。
    pub fn query(&self) -> String {
        self.inner.query.clone()
    }

    /// 返回跳过的记录数。
    pub fn offset(&self) -> u64 {
        self.inner.offset
    }

    /// 返回本页最多读取的记录数。
    pub fn limit(&self) -> u64 {
        self.inner.limit as u64
    }

    /// 返回是否为从头重读。
    pub fn is_reload(&self) -> bool {
        self.inner.is_reload
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 引用日志分页读取结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiReflogPageOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 是否为从头重读（`false` 表示续载下一页增量切片）。
    pub is_reload: bool,

    /// 紧凑 104 字节分页数据。
    pub page: FfiReflogPage,

    /// 是否仍有下一页。
    pub has_more: bool,

    /// 重读后选中的记录 `id`。
    pub selected_id: Option<u64>,

    /// 重读后选中记录对应的提交。
    pub selected_commit: Option<FfiHistoryCommit>,

    /// `selected_id` 是否发生变化。
    pub selected_id_changed: bool,

    /// 是否应刷新右栏 `detail`。
    pub should_refresh_detail: bool,
}

impl From<ReflogPageOutcome> for FfiReflogPageOutcome {
    fn from(value: ReflogPageOutcome) -> Self {
        Self {
            applied: value.applied,
            is_reload: value.is_reload,
            page: value.page.into(),
            has_more: value.has_more,
            selected_id: value.selected_id,
            selected_commit: value.selected_commit.map(Into::into),
            selected_id_changed: value.selected_id_changed,
            should_refresh_detail: value.should_refresh_detail,
        }
    }
}

/// 引用日志更新选区结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiReflogSelectionResult {
    /// 选中记录标识是否变化。
    pub changed: bool,

    /// 选中记录对应的提交。
    pub commit: Option<FfiHistoryCommit>,
}

/// 引用日志状态只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiReflogStateSnapshot {
    /// 当前绑定的仓库位置。
    pub location: Option<FfiEngineRepositoryLocation>,

    /// 当前所看引用。
    pub reference: String,

    /// 当前生效的搜索文字。
    pub query: String,

    /// 已加载记录条数。
    pub entry_count: u64,

    /// 是否仍有下一页。
    pub has_more: bool,

    /// 是否正在读取一页。
    pub is_loading: bool,

    /// 第一页是否已读到。
    pub is_loaded: bool,

    /// 当前选中记录的 `id`。
    pub selected_id: Option<u64>,

    /// 当前选中记录对应的提交。
    pub selected_commit: Option<FfiHistoryCommit>,

    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,
}

impl From<ReflogStateSnapshot> for FfiReflogStateSnapshot {
    fn from(value: ReflogStateSnapshot) -> Self {
        Self {
            location: value.location.map(Into::into),
            reference: value.reference,
            query: value.query,
            entry_count: value.entry_count as u64,
            has_more: value.has_more,
            is_loading: value.is_loading,
            is_loaded: value.is_loaded,
            selected_id: value.selected_id,
            selected_commit: value.selected_commit.map(Into::into),
            generation: value.generation,
            revision: value.revision,
        }
    }
}

/// 子模块清单刷新票据的 UniFFI 不透明句柄。
#[derive(uniffi::Object)]
pub struct FfiSubmoduleRefreshTicket {
    /// 底层核心刷新票据。
    pub(crate) inner: SubmoduleRefreshTicket,
}

#[uniffi::export]
impl FfiSubmoduleRefreshTicket {
    /// 返回发起请求时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 子模块清单与概况刷新结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSubmoduleRefreshOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 最新子模块列表。
    pub items: Vec<FfiSubmodule>,

    /// 已检出子模块工作区概况映射。
    pub summaries: HashMap<String, FfiSubmoduleSummary>,

    /// 已检出子模块可检出版本映射。
    pub revisions: HashMap<String, Vec<FfiSubmoduleRevision>>,

    /// 父仓库工作区绝对路径。
    pub superproject: Option<String>,
}

impl From<SubmoduleRefreshOutcome> for FfiSubmoduleRefreshOutcome {
    fn from(value: SubmoduleRefreshOutcome) -> Self {
        Self {
            applied: value.applied,
            items: value.items.into_iter().map(Into::into).collect(),
            summaries: value
                .summaries
                .into_iter()
                .map(|(path, summary)| (path, summary.into()))
                .collect(),
            revisions: value
                .revisions
                .into_iter()
                .map(|(path, revs)| (path, revs.into_iter().map(Into::into).collect()))
                .collect(),
            superproject: value.superproject,
        }
    }
}

/// 子模块状态只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSubmoduleStateSnapshot {
    /// 第一次清单读取是否已完成。
    pub is_loaded: bool,

    /// 详情里选中的子模块路径。
    pub selected_path: Option<String>,

    /// 父仓库工作区绝对路径。
    pub superproject: Option<String>,

    /// 当前子模块数量。
    pub item_count: u64,

    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,
}

impl From<SubmoduleStateSnapshot> for FfiSubmoduleStateSnapshot {
    fn from(value: SubmoduleStateSnapshot) -> Self {
        Self {
            is_loaded: value.is_loaded,
            selected_path: value.selected_path,
            superproject: value.superproject,
            item_count: value.item_count as u64,
            generation: value.generation,
            revision: value.revision,
        }
    }
}

/// 工作树清单刷新票据的 UniFFI 不透明句柄。
#[derive(uniffi::Object)]
pub struct FfiWorktreeRefreshTicket {
    /// 底层核心刷新票据。
    pub(crate) inner: WorktreeRefreshTicket,
}

#[uniffi::export]
impl FfiWorktreeRefreshTicket {
    /// 返回发起请求时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 工作树清单刷新结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorktreeRefreshOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 最新全部工作树列表。
    pub items: Vec<FfiWorktree>,
}

impl From<WorktreeRefreshOutcome> for FfiWorktreeRefreshOutcome {
    fn from(value: WorktreeRefreshOutcome) -> Self {
        Self {
            applied: value.applied,
            items: value.items.into_iter().map(Into::into).collect(),
        }
    }
}

/// 工作树状态只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorktreeStateSnapshot {
    /// 第一次清单读取是否已完成。
    pub is_loaded: bool,

    /// 详情中选中的工作树路径。
    pub selected_path: Option<String>,

    /// 当前全部工作树条数。
    pub item_count: u64,

    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,
}

impl From<WorktreeStateSnapshot> for FfiWorktreeStateSnapshot {
    fn from(value: WorktreeStateSnapshot) -> Self {
        Self {
            is_loaded: value.is_loaded,
            selected_path: value.selected_path,
            item_count: value.item_count as u64,
            generation: value.generation,
            revision: value.revision,
        }
    }
}

/// 在 Tokio 读取完成的储藏列表准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedStashRefresh {
    /// 底层核心储藏列表准备结果。
    pub(super) inner: PreparedStashRefresh,
}

#[uniffi::export]
impl FfiPreparedStashRefresh {
    /// 返回本次读取到的储藏条目列表（供表现层记录 Activity 变更）。
    pub fn entries(&self) -> Vec<FfiStashEntry> {
        self.inner.entries.iter().cloned().map(Into::into).collect()
    }
}

/// 在 Tokio 读取完成的储藏详情变更集准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedStashChanges {
    /// 底层核心储藏变更集准备结果。
    pub(super) inner: PreparedStashChanges,
}

/// 在 Tokio 读取完成的储藏单文件补丁准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedStashDiff {
    /// 底层核心补丁准备结果。
    pub(super) inner: PreparedStashDiff,
}

/// 在 Tokio 读取完成的引用日志分页准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedReflogPage {
    /// 底层核心引用日志分页准备结果。
    pub(super) inner: PreparedReflogPage,
}

/// 在 Tokio 读取完成的子模块清单与概况准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedSubmoduleRefresh {
    /// 底层核心子模块准备结果。
    pub(super) inner: PreparedSubmoduleRefresh,
}

#[uniffi::export]
impl FfiPreparedSubmoduleRefresh {
    /// 返回本次读取到的子模块列表（供表现层记录 Activity 变更）。
    pub fn items(&self) -> Vec<FfiSubmodule> {
        self.inner.items.iter().cloned().map(Into::into).collect()
    }

    /// 返回本次读取到的已检出子模块概况映射（供表现层记录 Activity 变更）。
    pub fn summaries(&self) -> HashMap<String, FfiSubmoduleSummary> {
        self.inner
            .summaries
            .iter()
            .map(|(path, summary)| (path.clone(), (*summary).into()))
            .collect()
    }
}

/// 在 Tokio 读取完成的工作树清单准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedWorktreeRefresh {
    /// 底层核心工作树准备结果。
    pub(super) inner: PreparedWorktreeRefresh,
}

/// 嵌套仓库清单刷新票据的 UniFFI 不透明句柄。
#[derive(uniffi::Object)]
pub struct FfiNestedRepositoryRefreshTicket {
    /// 底层核心刷新票据。
    pub(crate) inner: NestedRepositoryRefreshTicket,
}

#[uniffi::export]
impl FfiNestedRepositoryRefreshTicket {
    /// 返回发起请求时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 嵌套仓库清单刷新结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiNestedRepositoryRefreshOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 按相对路径自然升序排列的最新嵌套仓库列表。
    pub items: Vec<FfiNestedRepository>,
}

impl From<NestedRepositoryRefreshOutcome> for FfiNestedRepositoryRefreshOutcome {
    fn from(value: NestedRepositoryRefreshOutcome) -> Self {
        Self {
            applied: value.applied,
            items: value.items.into_iter().map(Into::into).collect(),
        }
    }
}

/// 嵌套仓库状态只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiNestedRepositoryStateSnapshot {
    /// 第一次清单读取是否已完成。
    pub is_loaded: bool,

    /// 详情中选中的嵌套仓库相对路径。
    pub selected_path: Option<String>,

    /// 当前嵌套仓库条数。
    pub item_count: u64,

    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,
}

impl From<NestedRepositoryStateSnapshot> for FfiNestedRepositoryStateSnapshot {
    fn from(value: NestedRepositoryStateSnapshot) -> Self {
        Self {
            is_loaded: value.is_loaded,
            selected_path: value.selected_path,
            item_count: value.item_count as u64,
            generation: value.generation,
            revision: value.revision,
        }
    }
}

/// 在 Tokio 读取完成的嵌套仓库清单准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedNestedRepositoryRefresh {
    /// 底层核心嵌套仓库准备结果。
    pub(super) inner: PreparedNestedRepositoryRefresh,
}
