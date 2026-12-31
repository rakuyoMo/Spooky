//! 文件视图无头状态机的 UniFFI 数据模型、票据与结果类型转换。

use std::sync::Arc;

use spooky_core::engine::file_views_state::{
    CompactDisplayLines, DirectoryFileLoadOutcome, DirectoryFileLoadTicket,
    FileContentLoadDecision, FileContentLoadTicket, FileContentLoadedOutcome, FileContentMode,
    FileContentStateSnapshot, FileHistoryDetailMode, FileHistoryDetailOutcome,
    FileHistoryDetailPrepareOutcome, FileHistoryDetailTicket, FileHistoryDirectorySnapshot,
    FileHistoryFirstPageOutcome, FileHistoryFirstPageTicket, FileHistoryNextPageOutcome,
    FileHistoryNextPageTicket, FileHistoryReloadPrepareOutcome, FileHistoryResolvedRootOutcome,
    FileHistoryStateSnapshot, FileHistoryTarget, FileHistoryTargetTicket, FileRevisionContent,
    FileUnavailableReason, PreparedDirectoryFileLoad, PreparedFileHistoryDetail,
    PreparedFileHistoryNextPage, PreparedFileHistoryTarget,
};
use spooky_core::history::CommitFileChange;

use crate::file_views::{
    FfiFileBlame, FfiFileContributor, FfiFileHistoryFilterScope, FfiTreeEntry,
};
use crate::history::{FfiCommitDiff, FfiCommitFileChange, FfiHistoryError, FfiHistoryPage};
use crate::rewrite::FfiHistoryCommit;

/// 文件不能以文本显示或追溯的原因 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiFileUnavailableReason {
    /// 版本中没有这个文件。
    Missing,

    /// 内容含有 NUL 字节，按二进制文件处理。
    Binary,

    /// 条目是子模块，没有文件内容。
    Submodule,
}

impl From<FileUnavailableReason> for FfiFileUnavailableReason {
    fn from(reason: FileUnavailableReason) -> Self {
        match reason {
            FileUnavailableReason::Missing => Self::Missing,
            FileUnavailableReason::Binary => Self::Binary,
            FileUnavailableReason::Submodule => Self::Submodule,
        }
    }
}

impl From<FfiFileUnavailableReason> for FileUnavailableReason {
    fn from(reason: FfiFileUnavailableReason) -> Self {
        match reason {
            FfiFileUnavailableReason::Missing => Self::Missing,
            FfiFileUnavailableReason::Binary => Self::Binary,
            FfiFileUnavailableReason::Submodule => Self::Submodule,
        }
    }
}

/// 文件历史详情显示模式 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiFileHistoryDetailMode {
    /// 与第一父提交比较的只读补丁。
    Diff,

    /// 该版本的文件原文。
    Raw,
}

impl From<FileHistoryDetailMode> for FfiFileHistoryDetailMode {
    fn from(mode: FileHistoryDetailMode) -> Self {
        match mode {
            FileHistoryDetailMode::Diff => Self::Diff,
            FileHistoryDetailMode::Raw => Self::Raw,
        }
    }
}

impl From<FfiFileHistoryDetailMode> for FileHistoryDetailMode {
    fn from(mode: FfiFileHistoryDetailMode) -> Self {
        match mode {
            FfiFileHistoryDetailMode::Diff => Self::Diff,
            FfiFileHistoryDetailMode::Raw => Self::Raw,
        }
    }
}

/// 文件原文与 Blame 视图模式 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiFileContentMode {
    /// 带行号的原文。
    Raw,

    /// 逐行追溯到引入它的提交。
    Blame,
}

impl From<FileContentMode> for FfiFileContentMode {
    fn from(mode: FileContentMode) -> Self {
        match mode {
            FileContentMode::Raw => Self::Raw,
            FileContentMode::Blame => Self::Blame,
        }
    }
}

impl From<FfiFileContentMode> for FileContentMode {
    fn from(mode: FfiFileContentMode) -> Self {
        match mode {
            FfiFileContentMode::Raw => Self::Raw,
            FfiFileContentMode::Blame => Self::Blame,
        }
    }
}

/// 紧凑平面行缓冲区的 FFI 表示（单遍切片解码，消除跨 FFI 逐行字符串分配）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFlatTextLines {
    /// 全部显示行的连续 UTF-8 字节缓冲区。
    pub bytes: Vec<u8>,

    /// 与每一行对应的 UTF-8 字节长度表。
    pub line_lengths: Vec<u32>,
}

impl From<CompactDisplayLines> for FfiFlatTextLines {
    fn from(lines: CompactDisplayLines) -> Self {
        Self {
            bytes: lines.bytes,
            line_lengths: lines.line_lengths,
        }
    }
}

impl From<FfiFlatTextLines> for CompactDisplayLines {
    fn from(lines: FfiFlatTextLines) -> Self {
        Self {
            bytes: lines.bytes,
            line_lengths: lines.line_lengths,
        }
    }
}

/// 历史目标在所选提交与第一父提交中对象身份的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileHistoryTarget {
    /// 所选提交中的树条目（若有）。
    pub current: Option<FfiTreeEntry>,

    /// 第一父提交中的树条目（若有）。
    pub parent: Option<FfiTreeEntry>,
}

impl From<FileHistoryTarget> for FfiFileHistoryTarget {
    fn from(target: FileHistoryTarget) -> Self {
        Self {
            current: target.current.map(Into::into),
            parent: target.parent.map(Into::into),
        }
    }
}

impl From<FfiFileHistoryTarget> for FileHistoryTarget {
    fn from(target: FfiFileHistoryTarget) -> Self {
        Self {
            current: target.current.map(Into::into),
            parent: target.parent.map(Into::into),
        }
    }
}

/// 某个版本的文件原文及紧凑行缓冲区的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileRevisionContent {
    /// 树中存储的路径。
    pub path: String,

    /// 原始字节数据。
    pub data: Option<Vec<u8>>,

    /// 不能以文本显示的原因。
    pub unavailable: Option<FfiFileUnavailableReason>,

    /// 紧凑平面行缓冲区。
    pub lines: FfiFlatTextLines,
}

impl From<FileRevisionContent> for FfiFileRevisionContent {
    fn from(content: FileRevisionContent) -> Self {
        Self {
            path: content.path,
            data: content.data,
            unavailable: content.unavailable.map(Into::into),
            lines: content.lines.into(),
        }
    }
}

/// 目录单文件加载票据的不透明 FFI 句柄。
#[derive(Debug, uniffi::Object)]
pub struct FfiDirectoryFileLoadTicket {
    /// 底层目录加载票据。
    pub(super) inner: DirectoryFileLoadTicket,
}

#[uniffi::export]
impl FfiDirectoryFileLoadTicket {
    /// 返回所属目录会话身份 UUID。
    pub fn identity(&self) -> String {
        self.inner.identity.clone()
    }

    /// 返回本次请求的唯一身份 UUID。
    pub fn request_id(&self) -> String {
        self.inner.request_id.clone()
    }

    /// 返回目标文件路径。
    pub fn path(&self) -> String {
        self.inner.file.path.clone()
    }

    /// 返回本次读取是否记入 Activity。
    pub fn records(&self) -> bool {
        self.inner.records
    }

    /// 主动触发本次加载票据对应的取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 目录单文件加载结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDirectoryFileLoadOutcome {
    /// 结果是否已应用到状态机。
    pub applied: bool,

    /// 目标文件路径。
    pub path: String,

    /// 发起读取时的请求身份 UUID。
    pub request_id: String,

    /// 已解析的对象能力。
    pub target: Option<FfiFileHistoryTarget>,

    /// 已解析的单文件补丁。
    pub diff: Option<FfiCommitDiff>,

    /// 本次提交结束后是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,
}

impl TryFrom<DirectoryFileLoadOutcome> for FfiDirectoryFileLoadOutcome {
    type Error = FfiHistoryError;

    fn try_from(outcome: DirectoryFileLoadOutcome) -> Result<Self, Self::Error> {
        Ok(Self {
            applied: outcome.applied,
            path: outcome.path,
            request_id: outcome.request_id,
            target: outcome.target.map(Into::into),
            diff: outcome.diff.map(FfiCommitDiff::try_from).transpose()?,
            loading_removed: outcome.loading_removed,
        })
    }
}

/// 目录文件历史每文件请求身份条目。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDirectoryFileRequestEntry {
    /// 文件路径。
    pub path: String,

    /// 请求身份 UUID。
    pub request_id: String,
}

/// 目录文件历史只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileHistoryDirectorySnapshot {
    /// 当前会话身份 UUID。
    pub identity: String,

    /// 当前正在查看的提交（若有）。
    pub commit: Option<FfiHistoryCommit>,

    /// 按 Git 输出顺序保留的全部文件变更。
    pub files: Vec<FfiCommitFileChange>,

    /// 当前展开的文件路径列表。
    pub expanded_paths: Vec<String>,

    /// 正在加载中的文件路径列表。
    pub loading_paths: Vec<String>,

    /// 当前处于失败状态的文件路径列表。
    pub failed_paths: Vec<String>,

    /// 每文件当前的请求身份映射。
    pub requests: Vec<FfiDirectoryFileRequestEntry>,

    /// 延后可见读取是否记入 Activity。
    pub records: bool,
}

impl From<FileHistoryDirectorySnapshot> for FfiFileHistoryDirectorySnapshot {
    fn from(snapshot: FileHistoryDirectorySnapshot) -> Self {
        Self {
            identity: snapshot.identity,
            commit: snapshot.commit.map(Into::into),
            files: snapshot.files.into_iter().map(Into::into).collect(),
            expanded_paths: snapshot.expanded_paths,
            loading_paths: snapshot.loading_paths,
            failed_paths: snapshot.failed_paths,
            requests: snapshot
                .requests
                .into_iter()
                .map(|(path, request_id)| FfiDirectoryFileRequestEntry { path, request_id })
                .collect(),
            records: snapshot.records,
        }
    }
}

/// 文件历史首屏加载票据的不透明 FFI 句柄。
#[derive(Debug, uniffi::Object)]
pub struct FfiFileHistoryFirstPageTicket {
    /// 底层首屏读取票据。
    pub(super) inner: FileHistoryFirstPageTicket,
}

#[uniffi::export]
impl FfiFileHistoryFirstPageTicket {
    /// 返回发起时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 返回请求路径。
    pub fn path(&self) -> String {
        self.inner.path.clone()
    }

    /// 返回固定起点 `HEAD` 哈希。
    pub fn head(&self) -> String {
        self.inner.head.clone()
    }

    /// 返回是否记入 Activity。
    pub fn records(&self) -> bool {
        self.inner.records
    }

    /// 返回是否为后台刷新重读。
    pub fn refreshing(&self) -> bool {
        self.inner.refreshing
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 准备重载文件历史时间线的同步结算结果 FFI 表示。
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiFileHistoryReloadPrepareOutcome {
    /// 是否为后台刷新重读。
    pub refreshing: bool,

    /// 非刷新模式下是否同步清空了旧列表。
    pub cleared: bool,

    /// 路径为空导致无需读取。
    pub no_target: bool,

    /// 仓库还没有 `HEAD` 提交。
    pub head_missing: bool,

    /// 空仓库结算时选中提交是否变化。
    pub selected_id_changed: bool,

    /// 首屏加载票据。
    pub ticket: Option<Arc<FfiFileHistoryFirstPageTicket>>,
}

impl From<FileHistoryReloadPrepareOutcome> for FfiFileHistoryReloadPrepareOutcome {
    fn from(outcome: FileHistoryReloadPrepareOutcome) -> Self {
        Self {
            refreshing: outcome.refreshing,
            cleared: outcome.cleared,
            no_target: outcome.no_target,
            head_missing: outcome.head_missing,
            selected_id_changed: outcome.selected_id_changed,
            ticket: outcome
                .ticket
                .map(|inner| Arc::new(FfiFileHistoryFirstPageTicket { inner })),
        }
    }
}

/// 解析路径与筛选起点后的中间结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileHistoryResolvedRootOutcome {
    /// 规范化后的树中路径。
    pub resolved_path: String,

    /// 在 `HEAD` 中查到的树条目（若有）。
    pub entry: Option<FfiTreeEntry>,

    /// 有效起点哈希。
    pub root: Option<String>,

    /// 是否为按提交哈希筛选的单条查询模式。
    pub is_hash_lookup: bool,
}

impl From<FileHistoryResolvedRootOutcome> for FfiFileHistoryResolvedRootOutcome {
    fn from(outcome: FileHistoryResolvedRootOutcome) -> Self {
        Self {
            resolved_path: outcome.resolved_path,
            entry: outcome.entry.map(Into::into),
            root: outcome.root,
            is_hash_lookup: outcome.is_hash_lookup,
        }
    }
}

/// 文件历史首屏应用完成后的结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileHistoryFirstPageOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 规范化后的当前路径。
    pub path: String,

    /// 是否为子模块条目。
    pub is_submodule: bool,

    /// 提交列表是否相对既有内容发生实质变化。
    pub commits_modified: bool,

    /// 若列表发生实质变化，携带新分页原始字节与描述符表。
    pub page: Option<FfiHistoryPage>,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 符合筛选条件的总提交数。
    pub total_count: u64,

    /// 选中提交是否发生变化。
    pub selected_id_changed: bool,

    /// 结算后的选中提交完整哈希。
    pub selected_id: Option<String>,

    /// 是否需要在后台静默刷新当前选中提交的详情。
    pub detail_refreshing: bool,

    /// 是否应立即加载选中提交的详情。
    pub should_load_detail: bool,

    /// 本次详情重读是否记入 Activity。
    pub detail_records: bool,
}

impl From<FileHistoryFirstPageOutcome> for FfiFileHistoryFirstPageOutcome {
    fn from(outcome: FileHistoryFirstPageOutcome) -> Self {
        Self {
            applied: outcome.applied,
            path: outcome.path,
            is_submodule: outcome.is_submodule,
            commits_modified: outcome.commits_modified,
            page: outcome.page.map(Into::into),
            has_more: outcome.has_more,
            total_count: outcome.total_count as u64,
            selected_id_changed: outcome.selected_id_changed,
            selected_id: outcome.selected_id,
            detail_refreshing: outcome.detail_refreshing,
            should_load_detail: outcome.should_load_detail,
            detail_records: outcome.detail_records,
        }
    }
}

/// 文件历史下一页加载票据的不透明 FFI 句柄。
#[derive(Debug, uniffi::Object)]
pub struct FfiFileHistoryNextPageTicket {
    /// 底层下一页加载票据。
    pub(super) inner: FileHistoryNextPageTicket,
}

#[uniffi::export]
impl FfiFileHistoryNextPageTicket {
    /// 返回发起时的引擎代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 文件历史下一页应用结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileHistoryNextPageOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 新增提交在缓存中的起始下标。
    pub slice_offset: u64,

    /// 新增提交条数。
    pub slice_count: u64,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 追加的原始分页数据。
    pub page: Option<FfiHistoryPage>,
}

impl From<FileHistoryNextPageOutcome> for FfiFileHistoryNextPageOutcome {
    fn from(outcome: FileHistoryNextPageOutcome) -> Self {
        Self {
            applied: outcome.applied,
            slice_offset: outcome.slice_offset as u64,
            slice_count: outcome.slice_count as u64,
            has_more: outcome.has_more,
            page: outcome.page.map(Into::into),
        }
    }
}

/// 文件历史详情读取票据的不透明 FFI 句柄。
#[derive(Debug, uniffi::Object)]
pub struct FfiFileHistoryDetailTicket {
    /// 底层详情读取票据。
    pub(super) inner: FileHistoryDetailTicket,
}

#[uniffi::export]
impl FfiFileHistoryDetailTicket {
    /// 返回所选提交哈希。
    pub fn commit_id(&self) -> String {
        self.inner.commit.id.clone()
    }

    /// 返回本次读取的详情显示模式。
    pub fn mode(&self) -> FfiFileHistoryDetailMode {
        self.inner.mode.into()
    }

    /// 返回是否记入 Activity。
    pub fn records(&self) -> bool {
        self.inner.records
    }

    /// 返回是否为后台刷新重读。
    pub fn refreshing(&self) -> bool {
        self.inner.refreshing
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 准备加载文件历史详情的同步结算结果 FFI 表示。
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiFileHistoryDetailPrepareOutcome {
    /// 非刷新模式下是否清空了旧详情。
    pub cleared: bool,

    /// 详情读取票据。
    pub ticket: Option<Arc<FfiFileHistoryDetailTicket>>,
}

impl From<FileHistoryDetailPrepareOutcome> for FfiFileHistoryDetailPrepareOutcome {
    fn from(outcome: FileHistoryDetailPrepareOutcome) -> Self {
        Self {
            cleared: outcome.cleared,
            ticket: outcome
                .ticket
                .map(|inner| Arc::new(FfiFileHistoryDetailTicket { inner })),
        }
    }
}

/// 文件历史详情加载结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileHistoryDetailOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 所属提交完整哈希。
    pub commit_id: String,

    /// 所选提交的对象能力。
    pub target: Option<FfiFileHistoryTarget>,

    /// 是否从 `Raw` 自动切回 `Diff`。
    pub switched_to_diff: bool,

    /// 单文件补丁是否变化。
    pub diff_modified: bool,

    /// 更新后的单文件补丁。
    pub diff: Option<FfiCommitDiff>,

    /// 文件原文是否变化。
    pub content_modified: bool,

    /// 更新后的文件原文。
    pub content: Option<FfiFileRevisionContent>,

    /// 是否清除了先前的详情失败状态。
    pub failure_cleared: bool,

    /// 目录详情是否打开了新的提交或新变更集。
    pub directory_opened: bool,
}

impl TryFrom<FileHistoryDetailOutcome> for FfiFileHistoryDetailOutcome {
    type Error = FfiHistoryError;

    fn try_from(outcome: FileHistoryDetailOutcome) -> Result<Self, Self::Error> {
        Ok(Self {
            applied: outcome.applied,
            commit_id: outcome.commit_id,
            target: outcome.target.map(Into::into),
            switched_to_diff: outcome.switched_to_diff,
            diff_modified: outcome.diff_modified,
            diff: outcome.diff.map(FfiCommitDiff::try_from).transpose()?,
            content_modified: outcome.content_modified,
            content: outcome.content.map(Into::into),
            failure_cleared: outcome.failure_cleared,
            directory_opened: outcome.directory_opened,
        })
    }
}

/// 时间线行准备对象能力票据的不透明 FFI 句柄。
#[derive(Debug, uniffi::Object)]
pub struct FfiFileHistoryTargetTicket {
    /// 底层对象能力准备票据。
    pub(super) inner: FileHistoryTargetTicket,
}

#[uniffi::export]
impl FfiFileHistoryTargetTicket {
    /// 返回所属提交完整哈希。
    pub fn commit_id(&self) -> String {
        self.inner.commit.id.clone()
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 文件历史单文件补丁描述符字段的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileHistoryDiffDescriptor {
    /// 所属提交完整哈希。
    pub commit_id: String,

    /// 目标合成文件变更条目。
    pub file: FfiCommitFileChange,
}

impl From<(String, CommitFileChange)> for FfiFileHistoryDiffDescriptor {
    fn from((commit_id, file): (String, CommitFileChange)) -> Self {
        Self {
            commit_id,
            file: file.into(),
        }
    }
}

/// 文件历史无头状态机只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileHistoryStateSnapshot {
    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,

    /// 当前打开的规范化路径。
    pub path: Option<String>,

    /// 时间线固定的 `HEAD` 提交哈希。
    pub head: Option<String>,

    /// 是否为子模块条目。
    pub is_submodule: bool,

    /// 已加载的提交数量。
    pub loaded_commit_count: u64,

    /// 符合条件的提交总数。
    pub total_count: Option<u64>,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 时间线是否正在读取。
    pub is_loading: bool,

    /// 进行中的读取是否为后台刷新。
    pub is_refreshing_commits: bool,

    /// 搜索匹配范围。
    pub scope: FfiFileHistoryFilterScope,

    /// 搜索关键词。
    pub search_text: String,

    /// 当前选中的提交完整哈希。
    pub selected_id: Option<String>,

    /// 当前选中的提交记录。
    pub selected_commit: Option<FfiHistoryCommit>,

    /// 详情显示模式。
    pub detail_mode: FfiFileHistoryDetailMode,

    /// 详情是否正在读取。
    pub is_loading_detail: bool,

    /// 详情是否处于失败状态。
    pub has_detail_failure: bool,

    /// 是否存在已加载的详情补丁。
    pub has_diff: bool,

    /// 是否存在已加载的详情原文。
    pub has_content: bool,

    /// 是否记入读取 Activity。
    pub records_reads: bool,
}

impl From<FileHistoryStateSnapshot> for FfiFileHistoryStateSnapshot {
    fn from(snapshot: FileHistoryStateSnapshot) -> Self {
        Self {
            generation: snapshot.generation,
            revision: snapshot.revision,
            path: snapshot.path,
            head: snapshot.head,
            is_submodule: snapshot.is_submodule,
            loaded_commit_count: snapshot.loaded_commit_count as u64,
            total_count: snapshot.total_count.map(|count| count as u64),
            has_more: snapshot.has_more,
            is_loading: snapshot.is_loading,
            is_refreshing_commits: snapshot.is_refreshing_commits,
            scope: snapshot.scope.into(),
            search_text: snapshot.search_text,
            selected_id: snapshot.selected_id,
            selected_commit: snapshot.selected_commit.map(Into::into),
            detail_mode: snapshot.detail_mode.into(),
            is_loading_detail: snapshot.is_loading_detail,
            has_detail_failure: snapshot.has_detail_failure,
            has_diff: snapshot.has_diff,
            has_content: snapshot.has_content,
            records_reads: snapshot.records_reads,
        }
    }
}

/// 文件内容加载票据的不透明 FFI 句柄。
#[derive(Debug, uniffi::Object)]
pub struct FfiFileContentLoadTicket {
    /// 底层文件内容加载票据。
    pub(super) inner: FileContentLoadTicket,
}

#[uniffi::export]
impl FfiFileContentLoadTicket {
    /// 返回请求文件路径。
    pub fn path(&self) -> String {
        self.inner.path.clone()
    }

    /// 返回实际读取提交哈希。
    pub fn revision(&self) -> String {
        self.inner.revision.clone()
    }

    /// 返回显示模式。
    pub fn mode(&self) -> FfiFileContentMode {
        self.inner.mode.into()
    }

    /// 返回是否记入 Activity。
    pub fn records(&self) -> bool {
        self.inner.records
    }

    /// 主动触发取消令牌。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }
}

/// 发起文件内容加载决策的 FFI 枚举。
#[derive(uniffi::Enum)]
pub enum FfiFileContentLoadDecision {
    /// 未打开任何文件。
    NoTarget,

    /// 空仓库缺少提交，直接提供 `Missing` 占位内容。
    Missing {
        /// 缺失占位内容。
        content: FfiFileRevisionContent,
    },

    /// 需要异步执行的加载票据。
    Ticket {
        /// 加载票据句柄。
        ticket: Arc<FfiFileContentLoadTicket>,
    },
}

impl From<FileContentLoadDecision> for FfiFileContentLoadDecision {
    fn from(decision: FileContentLoadDecision) -> Self {
        match decision {
            FileContentLoadDecision::NoTarget => Self::NoTarget,
            FileContentLoadDecision::Missing { content } => Self::Missing {
                content: content.into(),
            },
            FileContentLoadDecision::Ticket(inner) => Self::Ticket {
                ticket: Arc::new(FfiFileContentLoadTicket { inner }),
            },
        }
    }
}

/// 文件内容、Blame 与贡献者加载结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileContentLoadedOutcome {
    /// 规范化后的树路径。
    pub path: String,

    /// 文件原文与紧凑行缓冲区。
    pub content: FfiFileRevisionContent,

    /// 逐行追溯结果。
    pub blame: Option<FfiFileBlame>,

    /// 经显示换行规则处理后的 Blame 紧凑行缓冲区。
    pub blame_lines: FfiFlatTextLines,

    /// 修改过该文件的作者列表。
    pub contributors: Vec<FfiFileContributor>,
}

impl TryFrom<FileContentLoadedOutcome> for FfiFileContentLoadedOutcome {
    type Error = FfiHistoryError;

    fn try_from(outcome: FileContentLoadedOutcome) -> Result<Self, Self::Error> {
        Ok(Self {
            path: outcome.path,
            content: outcome.content.into(),
            blame: outcome.blame.map(FfiFileBlame::try_from).transpose()?,
            blame_lines: outcome.blame_lines.into(),
            contributors: outcome.contributors.into_iter().map(Into::into).collect(),
        })
    }
}

/// 文件内容状态机只读快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileContentStateSnapshot {
    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision_counter: u64,

    /// 当前打开的规范化路径。
    pub path: Option<String>,

    /// 用户显式选定版本。
    pub revision: Option<String>,

    /// 当前 `HEAD` 提交哈希。
    pub head: Option<String>,

    /// 实际解析出的读取提交哈希。
    pub resolved_revision: Option<String>,

    /// 显示模式。
    pub mode: FfiFileContentMode,

    /// 是否正在读取。
    pub is_loading: bool,

    /// 最近一次读取是否失败。
    pub has_failure: bool,

    /// 单击 Blame 注释后高亮的提交哈希。
    pub highlighted_commit: Option<String>,

    /// 贡献者列表。
    pub contributors: Option<Vec<FfiFileContributor>>,

    /// 是否已加载原文内容。
    pub has_content: bool,

    /// 已加载的 Blame 分组数量。
    pub blame_group_count: u64,

    /// 已加载的 Blame 行数。
    pub blame_line_count: u64,
}

impl From<FileContentStateSnapshot> for FfiFileContentStateSnapshot {
    fn from(snapshot: FileContentStateSnapshot) -> Self {
        Self {
            generation: snapshot.generation,
            revision_counter: snapshot.revision_counter,
            path: snapshot.path,
            revision: snapshot.revision,
            head: snapshot.head,
            resolved_revision: snapshot.resolved_revision,
            mode: snapshot.mode.into(),
            is_loading: snapshot.is_loading,
            has_failure: snapshot.has_failure,
            highlighted_commit: snapshot.highlighted_commit,
            contributors: snapshot
                .contributors
                .map(|items| items.into_iter().map(Into::into).collect()),
            has_content: snapshot.has_content,
            blame_group_count: snapshot.blame_group_count as u64,
            blame_line_count: snapshot.blame_line_count as u64,
        }
    }
}

/// 在 Tokio 读取完成的目录单文件加载准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedDirectoryFileLoad {
    /// 底层核心目录文件加载准备结果。
    pub(super) inner: PreparedDirectoryFileLoad,
}

/// 在 Tokio 读取完成的文件历史下一页准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedFileHistoryNextPage {
    /// 底层核心分页准备结果。
    pub(super) inner: PreparedFileHistoryNextPage,
}

#[uniffi::export]
impl FfiPreparedFileHistoryNextPage {
    /// 返回本次读取到的提交条数。
    pub fn slice_count(&self) -> u64 {
        (self.inner.page.records.len() / spooky_core::history::HISTORY_RECORD_STRIDE) as u64
    }
}

/// 在 Tokio 读取完成的文件历史详情准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedFileHistoryDetail {
    /// 底层核心详情准备结果。
    pub(super) inner: PreparedFileHistoryDetail,
}

/// 在 Tokio 读取完成的时间线行对象能力准备句柄（不透明 UniFFI 对象）。
#[derive(uniffi::Object)]
pub struct FfiPreparedFileHistoryTarget {
    /// 底层核心对象能力准备结果。
    pub(super) inner: PreparedFileHistoryTarget,
}
