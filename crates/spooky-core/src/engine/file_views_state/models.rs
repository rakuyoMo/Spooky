//! 文件视图无头状态机的数据模型、核心领域逻辑（`FileHistoryTarget` / `FileRevisionContent`）与票据定义。

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use unicode_normalization::UnicodeNormalization;

use crate::file_views::{
    FileBlame, FileContributor, FileHistoryFilter, FileHistoryFilterScope, FileViewsError,
    RepositoryFileViews, TreeEntry, directory_contains_path,
};
use crate::git::GitRunner;
use crate::history::{
    CommitDiffRaw, CommitFileChange, DiffOptions, HistoryCommit, HistoryError, HistoryPageRaw,
    MergeDiffMode, RepositoryHistory,
};
use crate::runtime::CancelToken;

use super::super::history_suggestions::await_with_outer_cancel;

/// 文件历史状态变更通知回调（参数为状态修订号与当前已加载提交数）。
pub type FileHistoryEventSink = Arc<dyn Fn(u64, usize) + Send + Sync>;

/// 文件内容状态变更通知回调（参数为状态修订号）。
pub type FileContentEventSink = Arc<dyn Fn(u64) + Send + Sync>;

/// 文件不能以文本显示或追溯的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileUnavailableReason {
    /// 版本中没有这个文件：新增、未跟踪，或仓库还没有提交。
    Missing,

    /// 内容含有 NUL 字节，按二进制文件处理。
    Binary,

    /// 条目是子模块，没有文件内容。
    Submodule,
}

/// 文件历史详情显示所选提交里这个文件的补丁，还是该版本的原文。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FileHistoryDetailMode {
    /// 与第一父提交比较的只读补丁。
    #[default]
    Diff,

    /// 该版本的文件原文。
    Raw,
}

/// 文件原文与 Blame 共用视图的显示模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FileContentMode {
    /// 带行号的原文。
    #[default]
    Raw,

    /// 逐行追溯到引入它的提交。
    Blame,
}

/// 紧凑平面行缓冲：将全部显示行 UTF-8 字节连续拼接并记录每行长度，避免跨 FFI 逐行分配字符串。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactDisplayLines {
    /// 全部显示行的连续 UTF-8 字节缓冲区（不含行尾换行符）。
    pub bytes: Vec<u8>,

    /// 每行对应的 UTF-8 字节长度表。
    pub line_lengths: Vec<u32>,
}

impl CompactDisplayLines {
    /// Git 判断二进制文件时探查开头字节数的上限。
    const BINARY_PROBE_LENGTH: usize = 8000;

    /// 返回总行数。
    pub fn len(&self) -> usize {
        self.line_lengths.len()
    }

    /// 判断是否没有任何行。
    pub fn is_empty(&self) -> bool {
        self.line_lengths.is_empty()
    }

    /// 按换行字节切分文件内容并构造紧凑平面行缓冲；末尾换行符不产生空行。
    pub fn from_data(data: &[u8]) -> Self {
        if data.is_empty() {
            return Self::default();
        }

        let mut records: Vec<&[u8]> = data.split(|&byte| byte == b'\n').collect();

        if data.last() == Some(&b'\n') {
            records.pop();
        }

        let mut bytes = Vec::with_capacity(data.len());
        let mut line_lengths = Vec::with_capacity(records.len());

        for record in records {
            let decoded = String::from_utf8_lossy(record);
            let line = Self::display_line(&decoded);
            let len = u32::try_from(line.len()).unwrap_or(u32::MAX);
            bytes.extend_from_slice(line.as_bytes());
            line_lengths.push(len);
        }

        Self {
            bytes,
            line_lengths,
        }
    }

    /// 将已有字符串切片经显示换行规则打包为紧凑平面行缓冲。
    pub fn from_strings(lines: &[String]) -> Self {
        if lines.is_empty() {
            return Self::default();
        }

        let total_bytes: usize = lines.iter().map(String::len).sum();
        let mut bytes = Vec::with_capacity(total_bytes);
        let mut line_lengths = Vec::with_capacity(lines.len());

        for line in lines {
            let formatted = Self::display_line(line);
            let len = u32::try_from(formatted.len()).unwrap_or(u32::MAX);
            bytes.extend_from_slice(formatted.as_bytes());
            line_lengths.push(len);
        }

        Self {
            bytes,
            line_lengths,
        }
    }

    /// 按行偏移与上限切片返回子范围紧凑行缓冲。
    pub fn slice(&self, offset: usize, limit: usize) -> Self {
        let total = self.line_lengths.len();

        if offset >= total || limit == 0 {
            return Self::default();
        }

        let end = offset.saturating_add(limit).min(total);

        let start_byte: usize = self.line_lengths[..offset]
            .iter()
            .map(|&len| len as usize)
            .sum();

        let slice_bytes_len: usize = self.line_lengths[offset..end]
            .iter()
            .map(|&len| len as usize)
            .sum();

        let end_byte = start_byte
            .saturating_add(slice_bytes_len)
            .min(self.bytes.len());

        Self {
            bytes: self.bytes[start_byte..end_byte].to_vec(),
            line_lengths: self.line_lengths[offset..end].to_vec(),
        }
    }

    /// 解码为逐行字符串列表（供单元测试核对）。
    pub fn materialize(&self) -> Vec<String> {
        let mut result = Vec::with_capacity(self.line_lengths.len());
        let mut cursor = 0usize;

        for &raw_len in &self.line_lengths {
            let len = raw_len as usize;
            let end = cursor.saturating_add(len).min(self.bytes.len());
            result.push(String::from_utf8_lossy(&self.bytes[cursor..end]).into_owned());
            cursor = end;
        }

        result
    }

    /// 单行显示规则：保留 `\r`，将文本排版视作换行而 Git 不视为换行的字符替换为 `\u{FFFD}`。
    pub fn display_line(line: &str) -> Cow<'_, str> {
        let has_line_break = line
            .chars()
            .any(|ch| matches!(ch, '\u{85}' | '\u{2028}' | '\u{2029}'));

        if !has_line_break {
            return Cow::Borrowed(line);
        }

        let replaced: String = line
            .chars()
            .map(|ch| {
                if matches!(ch, '\u{85}' | '\u{2028}' | '\u{2029}') {
                    '\u{FFFD}'
                } else {
                    ch
                }
            })
            .collect();

        Cow::Owned(replaced)
    }

    /// 将原始文件字节按显示规则拆分为字符串行列表。
    pub fn display_lines(data: &[u8]) -> Vec<String> {
        Self::from_data(data).materialize()
    }
}

/// 历史目标在所选提交与第一父提交中的对象身份，内容能力不由 `HEAD` 推断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHistoryTarget {
    /// 所选提交中的目标，删除后为空。
    pub current: Option<TreeEntry>,

    /// 第一父提交中的目标，根提交为空。
    pub parent: Option<TreeEntry>,
}

impl FileHistoryTarget {
    /// 任一侧为目录时，Diff 必须展示目录内全部变更。
    pub fn needs_directory_diff(&self) -> bool {
        self.current.as_ref().is_some_and(TreeEntry::is_directory)
            || self.parent.as_ref().is_some_and(TreeEntry::is_directory)
    }

    /// 缺失文件保留缺失说明；目录对象不能读取为文件内容。
    pub fn allows_content(&self) -> bool {
        self.current
            .as_ref()
            .or(self.parent.as_ref())
            .is_none_or(|entry| !entry.is_directory())
    }

    /// 解析两侧对象，不把查询失败当成对象缺失。
    pub async fn load(
        path: &str,
        original_path: Option<&str>,
        commit_id: &str,
        first_parent_id: Option<&str>,
        runner: &GitRunner,
        cancel: &CancelToken,
    ) -> Result<Self, FileViewsError> {
        let views = RepositoryFileViews::new(runner.clone());
        let current = views.stored_entry(path, commit_id, cancel.clone()).await?;

        let parent = match first_parent_id {
            Some(revision) => {
                views
                    .stored_entry(original_path.unwrap_or(path), revision, cancel.clone())
                    .await?
            }

            None => None,
        };

        Ok(Self { current, parent })
    }

    /// 完整变更集先保留重命名配对（默认与第一父提交比较），再按目标目录的组件边界筛选。
    pub async fn directory_changes(
        dir_path: &str,
        commit_id: &str,
        runner: &GitRunner,
        cancel: &CancelToken,
    ) -> Result<Vec<CommitFileChange>, HistoryError> {
        let changes = RepositoryHistory::new(runner.clone())
            .changes(commit_id, MergeDiffMode::FirstParent, cancel.clone())
            .await?;

        Ok(changes
            .into_iter()
            .filter(|file| {
                directory_contains_path(&file.path, dir_path)
                    || file
                        .original_path
                        .as_deref()
                        .is_some_and(|orig| directory_contains_path(orig, dir_path))
            })
            .collect())
    }

    /// `HEAD` 变化时重新解析类型与真实路径，筛选不改变目标身份。
    pub async fn resolve_path(
        path: &str,
        head: &str,
        views: &RepositoryFileViews,
        resolve: bool,
        cancel: &CancelToken,
    ) -> Result<(String, Option<TreeEntry>), HistoryError> {
        if !resolve {
            return Ok((path.to_owned(), None));
        }

        if let Some(entry) = views.stored_entry(path, head, cancel.clone()).await? {
            return Ok((entry.path.clone(), Some(entry)));
        }

        let resolved = Self::historical_path(path, head, views, cancel).await?;
        Ok((resolved, None))
    }

    /// `HEAD` 已删除目标时，从最近相关提交及其第一父提交找回实际 Unicode 路径。
    pub async fn historical_path(
        path: &str,
        head: &str,
        views: &RepositoryFileViews,
        cancel: &CancelToken,
    ) -> Result<String, HistoryError> {
        let candidates = [
            path.to_owned(),
            path.nfc().collect::<String>(),
            path.nfd().collect::<String>(),
        ];

        let mut seen: HashSet<Vec<u8>> = HashSet::new();

        for candidate in candidates {
            if !seen.insert(candidate.as_bytes().to_vec()) {
                continue;
            }

            let page = views
                .page(
                    &candidate,
                    head,
                    &FileHistoryFilter::default(),
                    0,
                    1,
                    cancel.clone(),
                )
                .await?;

            let Some(commit) = page.commits.into_iter().next() else {
                continue;
            };

            let target = Self::load(
                &candidate,
                None,
                &commit.id,
                commit.parents.first().map(String::as_str),
                views.runner(),
                cancel,
            )
            .await?;

            let resolved = target
                .current
                .map(|entry| entry.path)
                .or_else(|| target.parent.map(|entry| entry.path))
                .unwrap_or(candidate);

            return Ok(resolved);
        }

        Ok(path.to_owned())
    }
}

/// 某个版本中一个文件的原文与紧凑显示行缓冲区。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRevisionContent {
    /// 树中存储的路径；版本中没有这个文件时是请求的路径。
    pub path: String,

    /// 文件的原始字节；版本中没有这个文件或是子模块时为 `None`。
    pub data: Option<Vec<u8>>,

    /// 不能以文本显示的原因，`None` 表示可以显示。
    pub unavailable: Option<FileUnavailableReason>,

    /// 紧凑平面行缓冲区，按换行符切分并替换特殊 Unicode 换行符。
    pub lines: CompactDisplayLines,
}

impl FileRevisionContent {
    /// 构造缺失文件的内容占位模型。
    pub fn missing(path: String) -> Self {
        Self {
            path,
            data: None,
            unavailable: Some(FileUnavailableReason::Missing),
            lines: CompactDisplayLines::default(),
        }
    }

    /// 按 Unicode 规范等价找到版本中的条目后读取内容，并判断能否以文本显示。
    pub async fn load(
        path: &str,
        revision: &str,
        views: &RepositoryFileViews,
        cancel: &CancelToken,
    ) -> Result<Self, FileViewsError> {
        let Some(entry) = views.stored_entry(path, revision, cancel.clone()).await? else {
            return Ok(Self::missing(path.to_owned()));
        };

        if entry.is_submodule() {
            return Ok(Self {
                path: entry.path,
                data: None,
                unavailable: Some(FileUnavailableReason::Submodule),
                lines: CompactDisplayLines::default(),
            });
        }

        let data = views.contents(&entry, cancel.clone()).await?;
        let probe_len = data.len().min(CompactDisplayLines::BINARY_PROBE_LENGTH);

        // 二进制文件仍保留原始字节，供导出或交给默认程序打开。
        if data[..probe_len].contains(&0) {
            return Ok(Self {
                path: entry.path,
                data: Some(data),
                unavailable: Some(FileUnavailableReason::Binary),
                lines: CompactDisplayLines::default(),
            });
        }

        let lines = CompactDisplayLines::from_data(&data);

        Ok(Self {
            path: entry.path,
            data: Some(data),
            unavailable: None,
            lines,
        })
    }
}

/// 目录文件历史单文件补丁加载票据。
#[derive(Debug, Clone)]
pub struct DirectoryFileLoadTicket {
    /// 所属目录会话身份（大写 UUID v4）。
    pub identity: String,

    /// 本次读取的独立请求身份（大写 UUID v4）。
    pub request_id: String,

    /// 所属提交记录。
    pub commit: HistoryCommit,

    /// 目标文件变更条目。
    pub file: CommitFileChange,

    /// Diff 上下文与空白选项。
    pub diff_options: DiffOptions,

    /// 大 Diff 警告阈值（KiB）。
    pub warning_kilobytes: usize,

    /// 是否放行超过阈值的大 Diff。
    pub show_large: bool,

    /// 本次读取是否记入 Activity。
    pub records: bool,

    /// 专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 目录文件历史单文件补丁加载结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryFileLoadOutcome {
    /// 结果是否仍匹配当前身份与请求编号并写入状态机。
    pub applied: bool,

    /// 目标文件路径。
    pub path: String,

    /// 发起读取时的请求编号。
    pub request_id: String,

    /// 写入状态机的目标对象能力。
    pub target: Option<FileHistoryTarget>,

    /// 写入状态机的单文件补丁。
    pub diff: Option<CommitDiffRaw>,

    /// 本次提交结束后是否从 `loading_paths` 移除了该路径。
    pub loading_removed: bool,
}

impl DirectoryFileLoadOutcome {
    /// 构造被过期请求拦截的空结果。
    pub(super) fn stale(path: String, request_id: String, loading_removed: bool) -> Self {
        Self {
            applied: false,
            path,
            request_id,
            target: None,
            diff: None,
            loading_removed,
        }
    }
}

/// 目录文件历史无头状态机的只读快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHistoryDirectorySnapshot {
    /// 当前会话身份 UUID。
    pub identity: String,

    /// 当前正在查看的提交（若有）。
    pub commit: Option<HistoryCommit>,

    /// 按 Git 输出顺序保留的全部文件变更。
    pub files: Vec<CommitFileChange>,

    /// 当前已展开的文件路径列表。
    pub expanded_paths: Vec<String>,

    /// 正在加载中的文件路径列表。
    pub loading_paths: Vec<String>,

    /// 当前处于失败状态的文件路径列表。
    pub failed_paths: Vec<String>,

    /// 每文件当前的请求身份映射。
    pub requests: Vec<(String, String)>,

    /// 延后可见读取是否记入 Activity。
    pub records: bool,
}

/// 准备重载文件历史时间线时的同步结算结果。
#[derive(Debug, Clone)]
pub struct FileHistoryReloadPrepareOutcome {
    /// 本次是否为后台刷新重读。
    pub refreshing: bool,

    /// 非刷新模式下是否同步清空了旧列表与详情。
    pub cleared: bool,

    /// 路径为空导致无需读取。
    pub no_target: bool,

    /// 仓库尚未有 `HEAD` 提交，已直接置为空结果与 `total_count = Some(0)`。
    pub head_missing: bool,

    /// 空仓库结算时选中提交是否发生变化。
    pub selected_id_changed: bool,

    /// 待异步执行的首屏读取票据（需要读取时提供）。
    pub ticket: Option<FileHistoryFirstPageTicket>,
}

/// 文件历史首屏加载与刷新重读票据。
#[derive(Debug, Clone)]
pub struct FileHistoryFirstPageTicket {
    /// 发起时的引擎代次。
    pub generation: u64,

    /// 查询的当前路径。
    pub path: String,

    /// 固定的 `HEAD` 提交哈希。
    pub head: String,

    /// 生效的搜索范围与关键词。
    pub filter: FileHistoryFilter,

    /// 是否需要按 `HEAD` 重新解析树中存储的真实路径。
    pub resolve: bool,

    /// 目标读取条数上限（刷新时至少读回已加载条数）。
    pub limit: usize,

    /// 是否记入 Activity。
    pub records: bool,

    /// 是否为 `HEAD` 移动引起的后台刷新重读。
    pub refreshing: bool,

    /// 专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 解析目标路径与筛选起点后的中间结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHistoryResolvedRootOutcome {
    /// 规范化后的树中路径。
    pub resolved_path: String,

    /// 若 `resolve == true` 且在 `HEAD` 中存在，返回对应的树条目。
    pub entry: Option<TreeEntry>,

    /// 有效查询起点提交哈希；`Hash` 筛选输入非提交表达式时为 `None`。
    pub root: Option<String>,

    /// 是否为按提交哈希筛选的单条查询模式。
    pub is_hash_lookup: bool,
}

/// 文件历史首屏应用完成后的变动摘要。
#[derive(Debug, Clone)]
pub struct FileHistoryFirstPageOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 规范化后的当前路径。
    pub path: String,

    /// 是否为子模块条目。
    pub is_submodule: bool,

    /// 提交列表是否相对既有内容发生实质变化。
    pub commits_modified: bool,

    /// 若列表发生实质变化，携带新分页原始缓冲与描述符表。
    pub page: Option<HistoryPageRaw>,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 符合筛选条件的总提交数。
    pub total_count: usize,

    /// 选中提交是否发生变化。
    pub selected_id_changed: bool,

    /// 结算后的选中提交完整哈希。
    pub selected_id: Option<String>,

    /// 是否需要在后台静默刷新当前选中提交的详情。
    pub detail_refreshing: bool,

    /// 是否应立即加载选中提交的详情（含选中变更或背景刷新重读）。
    pub should_load_detail: bool,

    /// 本次详情重读是否记入 Activity。
    pub detail_records: bool,
}

impl FileHistoryFirstPageOutcome {
    /// 构造被过期代次拦截的空结果。
    pub(super) fn stale(path: String) -> Self {
        Self {
            applied: false,
            path,
            is_submodule: false,
            commits_modified: false,
            page: None,
            has_more: false,
            total_count: 0,
            selected_id_changed: false,
            selected_id: None,
            detail_refreshing: false,
            should_load_detail: false,
            detail_records: false,
        }
    }
}

/// 文件历史下一页加载票据。
#[derive(Debug, Clone)]
pub struct FileHistoryNextPageTicket {
    /// 发起时的引擎代次。
    pub generation: u64,

    /// 当前文件路径。
    pub path: String,

    /// 固定的 `HEAD` 提交哈希。
    pub head: String,

    /// 搜索筛选条件。
    pub filter: FileHistoryFilter,

    /// 读取起点偏移量。
    pub offset: usize,

    /// 本页目标条数上限。
    pub limit: usize,

    /// 专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 文件历史下一页应用结果。
#[derive(Debug, Clone)]
pub struct FileHistoryNextPageOutcome {
    /// 结果是否被当前代次采纳。
    pub applied: bool,

    /// 新增提交在缓存中的起始下标。
    pub slice_offset: usize,

    /// 新增提交条数。
    pub slice_count: usize,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 追加的原始分页数据（用于增量同步）。
    pub page: Option<HistoryPageRaw>,
}

impl FileHistoryNextPageOutcome {
    /// 构造被过期代次拦截的空结果。
    pub(super) fn stale() -> Self {
        Self {
            applied: false,
            slice_offset: 0,
            slice_count: 0,
            has_more: false,
            page: None,
        }
    }
}

/// 准备加载文件历史详情时的同步结算结果。
#[derive(Debug, Clone)]
pub struct FileHistoryDetailPrepareOutcome {
    /// 是否因非后台刷新而立即清空了旧详情与目录状态。
    pub cleared: bool,

    /// 待异步执行的详情读取票据（没有选中提交或路径时为 `None`）。
    pub ticket: Option<FileHistoryDetailTicket>,
}

/// 文件历史单次详情读取票据。
#[derive(Debug, Clone)]
pub struct FileHistoryDetailTicket {
    /// 引擎总代次。
    pub generation: u64,

    /// 本次详情请求的独立 UUID 身份。
    pub detail_request: String,

    /// 当前查看的文件或目录路径。
    pub path: String,

    /// 所选提交记录。
    pub commit: HistoryCommit,

    /// 详情显示模式（Diff 或 Raw）。
    pub mode: FileHistoryDetailMode,

    /// Diff 上下文与空白选项。
    pub diff_options: DiffOptions,

    /// 大 Diff 警告阈值（KiB）。
    pub warning_kilobytes: usize,

    /// 是否放行大 Diff（后台刷新已放行补丁时保持为 `true`）。
    pub show_large: bool,

    /// 是否记入 Activity。
    pub records: bool,

    /// 是否为 `HEAD` 移动引起的后台详情重读。
    pub refreshing: bool,

    /// 专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 文件历史详情加载完成后的变动摘要。
#[derive(Debug, Clone)]
pub struct FileHistoryDetailOutcome {
    /// 结果是否被当前代次与请求身份采纳。
    pub applied: bool,

    /// 所属提交完整哈希。
    pub commit_id: String,

    /// 所选提交的对象能力。
    pub target: Option<FileHistoryTarget>,

    /// 若目标不允许显示原文且原模式为 `Raw`，已自动切回 `Diff` 并需重新加载。
    pub switched_to_diff: bool,

    /// 单文件补丁是否相对既有内容发生实质变化。
    pub diff_modified: bool,

    /// 更新后的单文件补丁（若有）。
    pub diff: Option<CommitDiffRaw>,

    /// 原文是否相对既有内容发生实质变化。
    pub content_modified: bool,

    /// 更新后的原文内容（若有）。
    pub content: Option<FileRevisionContent>,

    /// 是否清除了先前的详情失败状态。
    pub failure_cleared: bool,

    /// 目录详情是否打开了新的提交或新变更集。
    pub directory_opened: bool,
}

impl FileHistoryDetailOutcome {
    /// 构造被过期请求拦截的空结果。
    pub(super) fn stale(commit_id: String) -> Self {
        Self {
            applied: false,
            commit_id,
            target: None,
            switched_to_diff: false,
            diff_modified: false,
            diff: None,
            content_modified: false,
            content: None,
            failure_cleared: false,
            directory_opened: false,
        }
    }
}

/// 时间线可见行准备对象能力的票据。
#[derive(Debug, Clone)]
pub struct FileHistoryTargetTicket {
    /// 发起时的引擎代次。
    pub generation: u64,

    /// 当前目标路径。
    pub path: String,

    /// 目标提交记录。
    pub commit: HistoryCommit,

    /// 是否记入 Activity 交互权限配置。
    pub records: bool,

    /// 专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 文件历史无头状态机的只读标量与轻量集合快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHistoryStateSnapshot {
    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision: u64,

    /// 当前打开的规范化路径（若有）。
    pub path: Option<String>,

    /// 时间线固定的 `HEAD` 提交哈希。
    pub head: Option<String>,

    /// 是否为子模块条目。
    pub is_submodule: bool,

    /// 已加载的提交数量。
    pub loaded_commit_count: usize,

    /// 符合条件的提交总数（读取完成前为 `None`）。
    pub total_count: Option<usize>,

    /// 是否仍有下一页提交。
    pub has_more: bool,

    /// 时间线是否正在读取。
    pub is_loading: bool,

    /// 进行中的读取是否为后台刷新。
    pub is_refreshing_commits: bool,

    /// 搜索匹配范围。
    pub scope: FileHistoryFilterScope,

    /// 搜索关键词。
    pub search_text: String,

    /// 当前选中的提交完整哈希。
    pub selected_id: Option<String>,

    /// 当前选中的提交记录。
    pub selected_commit: Option<HistoryCommit>,

    /// 详情显示模式。
    pub detail_mode: FileHistoryDetailMode,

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

/// 文件原文与 Blame 加载票据。
#[derive(Debug, Clone)]
pub struct FileContentLoadTicket {
    /// 发起时的引擎代次。
    pub generation: u64,

    /// 请求的路径。
    pub path: String,

    /// 解析后的读取提交完整哈希。
    pub revision: String,

    /// 显示模式（Raw 或 Blame）。
    pub mode: FileContentMode,

    /// 是否记入 Activity。
    pub records: bool,

    /// 专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 发起文件内容加载时的同步决策。
#[derive(Debug, Clone)]
pub enum FileContentLoadDecision {
    /// 当前未打开任何文件或没有执行器前置条件。
    NoTarget,

    /// 仓库还没有提交，直接写入 `Missing` 内容占位与空贡献者列表。
    Missing {
        /// 缺失占位内容。
        content: FileRevisionContent,
    },

    /// 需要异步执行 Git 读取的票据。
    Ticket(FileContentLoadTicket),
}

/// 文件原文、Blame 与贡献者加载成功后的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileContentLoadedOutcome {
    /// 规范化后的树路径。
    pub path: String,

    /// 已加载的文件原文与紧凑行缓冲。
    pub content: FileRevisionContent,

    /// 逐行追溯结果（仅 Blame 模式且可显示文本时存在）。
    pub blame: Option<FileBlame>,

    /// 经显示换行规则处理后的 Blame 紧凑行缓冲。
    pub blame_lines: CompactDisplayLines,

    /// 修改过该文件的作者统计列表。
    pub contributors: Vec<FileContributor>,
}

/// 文件原文与 Blame 状态机的只读标量与轻量集合快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileContentStateSnapshot {
    /// 引擎总代次。
    pub generation: u64,

    /// 单调递增的状态修订号。
    pub revision_counter: u64,

    /// 当前打开的规范化路径（若有）。
    pub path: Option<String>,

    /// 用户显式选定的提交哈希（`None` 表示跟随 `HEAD`）。
    pub revision: Option<String>,

    /// 当前 `HEAD` 提交哈希。
    pub head: Option<String>,

    /// 实际解析出的读取提交哈希（`revision.or(head)`）。
    pub resolved_revision: Option<String>,

    /// 当前显示模式（Raw 或 Blame）。
    pub mode: FileContentMode,

    /// 是否正在读取。
    pub is_loading: bool,

    /// 最近一次读取是否失败。
    pub has_failure: bool,

    /// 单击 Blame 注释后高亮的提交哈希。
    pub highlighted_commit: Option<String>,

    /// 修改过该文件的作者统计列表（读取完成前为 `None`）。
    pub contributors: Option<Vec<FileContributor>>,

    /// 是否已加载原文内容。
    pub has_content: bool,

    /// 已加载的 Blame 分组数量（未加载时为 `0`）。
    pub blame_group_count: usize,

    /// 已加载的 Blame 行数（未加载时为 `0`）。
    pub blame_line_count: usize,
}

/// 在 Tokio 后台读取完成的目录单文件对象能力与补丁准备结果。
#[derive(Debug, Clone)]
pub struct PreparedDirectoryFileLoad {
    /// 目标提交中该路径的对象能力。
    pub target: FileHistoryTarget,

    /// 读取到的单文件补丁。
    pub diff: CommitDiffRaw,
}

/// 在 Tokio 后台读取完成的文件历史下一页原始数据准备结果。
#[derive(Debug, Clone)]
pub struct PreparedFileHistoryNextPage {
    /// 读出的增量原始分页数据。
    pub page: HistoryPageRaw,
}

/// 在 Tokio 后台读取完成的文件历史单条提交详情准备结果。
#[derive(Debug, Clone)]
pub struct PreparedFileHistoryDetail {
    /// 所选提交的对象能力。
    pub target: FileHistoryTarget,

    /// 单文件补丁结果（单文件 `Diff` 模式）。
    pub diff: Option<CommitDiffRaw>,

    /// 版本原文内容（单文件 `Raw` 模式）。
    pub content: Option<FileRevisionContent>,

    /// 目录变更集（目录 `Diff` 模式）。
    pub files: Option<Vec<CommitFileChange>>,
}

/// 在 Tokio 后台读取完成的时间线可见行对象能力准备结果。
#[derive(Debug, Clone)]
pub struct PreparedFileHistoryTarget {
    /// 读取到的对象能力。
    pub target: FileHistoryTarget,
}

/// 并发协同等待未来完成并将未取消结果交给取消检查。
pub(super) async fn run_with_cancel<T, Fut>(
    outer_cancel: &CancelToken,
    inner_cancel: &CancelToken,
    fut: Fut,
) -> T
where
    Fut: std::future::Future<Output = T>,
{
    await_with_outer_cancel(outer_cancel, inner_cancel, fut).await
}
