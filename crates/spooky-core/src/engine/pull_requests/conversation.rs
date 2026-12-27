//! 请求讨论状态机、时间线事件聚合、提交按日分组、代码评审锚定、Diff 片段解析与 `@` 提及补全。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::file_views::FileContributor;
use crate::git::GitRunner;
use crate::history::{HistoryCommit, HistoryQuerySpec, RevisionComparison};
use crate::hosting::{
    HostingUser, PullRequest, PullRequestCodeLocation, PullRequestComment, PullRequestDiffSide,
    PullRequestEvent, PullRequestEventKind, PullRequestId, PullRequestLabel,
    PullRequestReviewThread,
};
use crate::runtime::CancelToken;

use super::combine_cancel_tokens;

/// 讨论状态变更回调（参数为单调递增修订号）。
pub type PullRequestConversationEventSink = Arc<dyn Fn(u64) + Send + Sync>;

/// 连续标签变更聚合的时间窗口上限（秒）。
pub const LABEL_MERGE_WINDOW_SECS: f64 = 5.0;

/// Diff 片段过长时最多保留的可见行数。
pub const DIFF_SNIPPET_MAX_VISIBLE_LINES: usize = 14;

/// Diff 片段围绕目标行上下保留的上下文行数。
pub const DIFF_SNIPPET_CONTEXT_PADDING: usize = 4;

/// 讨论时间线上的一条事件或连续聚合的标签变更事件组。
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestTimelineEventGroup {
    /// 事件组唯一标识（取组内首条事件编号）。
    pub id: String,

    /// 触发操作的用户。
    pub actor: Option<HostingUser>,

    /// 组内首条事件发生的 Unix 纪元秒数。
    pub created_at_epoch_secs: f64,

    /// 组内包含的原始事件（按发生先后排列）。
    pub events: Vec<PullRequestEvent>,

    /// 组内新增的标签列表（按名称去重并保持首次出现顺序）。
    pub added_labels: Vec<PullRequestLabel>,

    /// 组内移除的标签列表（按名称去重并保持首次出现顺序）。
    pub removed_labels: Vec<PullRequestLabel>,
}

impl PullRequestTimelineEventGroup {
    /// 是否为标签增删事件组。
    pub fn is_label_group(&self) -> bool {
        !self.added_labels.is_empty() || !self.removed_labels.is_empty()
    }
}

/// 讨论时间线上同一日历日加入的一组提交。
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestCommitGroup {
    /// 该组所在日历日零点的 Unix 纪元秒数，同时作为组身份标识。
    pub day_epoch_secs: f64,

    /// 组在时间线上的排序时间：最早提交的 `commit_timestamp - 2.0`。
    pub date_epoch_secs: f64,

    /// 组内的提交列表，按提交者时间升序排列（同秒逆原拓扑序，父提交在前）。
    pub commits: Vec<HistoryCommit>,
}

/// 讨论区描述之后的时间线条目。
#[derive(Debug, Clone, PartialEq)]
pub enum PullRequestTimelineEntry {
    /// 一条普通评论。
    Comment(PullRequestComment),

    /// 一条或聚合后的时间线事件组。
    Event(PullRequestTimelineEventGroup),

    /// 一组围绕代码位置的评审线程。
    ReviewThread(PullRequestReviewThread),

    /// 同一日历日加入的提交组。
    CommitGroup(PullRequestCommitGroup),
}

/// 讨论列表每一行的身份键（用于跨刷新保持选中与折叠状态）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConversationItemKey {
    /// 头部。
    Header,

    /// 标签行。
    Labels,

    /// 描述。
    Description,

    /// 评论（携带评论编号）。
    Comment(i64),

    /// 时间线事件组（携带首条事件 ID）。
    Event(String),

    /// 代码评审线程（携带线程 ID）。
    ReviewThread(String),

    /// 提交组（携带日历日零点整秒数）。
    Group(i64),

    /// 组内提交（携带完整哈希）。
    Commit(String),

    /// 组末空白（携带日历日零点整秒数）。
    Spacer(i64),

    /// 发表评论入口。
    AddComment,
}

/// 评审线程批量计数或文件匹配时的轻量文件描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewFileRef {
    /// 文件当前路径。
    pub path: String,

    /// 重命名前的旧路径（若有）。
    pub original_path: Option<String>,
}

/// Hunk 锚定计算所需的单行双侧行号对。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffHunkLineNumber {
    /// 旧版本行号（新增行为 `None`）。
    pub old_number: Option<i64>,

    /// 新版本行号（删除行为 `None`）。
    pub new_number: Option<i64>,
}

/// Hunk 锚定计算所需的单个差异块输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunkAnchorInput {
    /// 差异块唯一标识（可取块序号或业务 ID）。
    pub hunk_id: i64,

    /// 差异块包含的各行双侧行号。
    pub lines: Vec<DiffHunkLineNumber>,
}

/// 锚定到单个差异块上的评审线程列表。
#[derive(Debug, Clone, PartialEq)]
pub struct HunkAnchoredThreads {
    /// 对应的差异块标识。
    pub hunk_id: i64,

    /// 锚定到该差异块上的评审线程。
    pub threads: Vec<PullRequestReviewThread>,
}

/// 代码评审线程锚定到差异块后的分类结果。
#[derive(Debug, Clone, PartialEq)]
pub struct AnchoredReviewThreads {
    /// 归属文件顶部汇总区展示的线程（双栏模式为全部线程；单栏模式为未命中任何差异块的线程）。
    pub header_threads: Vec<PullRequestReviewThread>,

    /// 单栏模式下内联锚定到各差异块上的线程映射（保持输入差异块顺序）。
    pub hunk_threads: Vec<HunkAnchoredThreads>,
}

/// Diff 代码片段单行类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffSnippetRowKind {
    /// 新增行（`+`）。
    Added,

    /// 删除行（`-`）。
    Deleted,

    /// 上下文行（` `）。
    Context,
}

/// 解析出的单行 Diff 代码片段记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSnippetRow {
    /// 片段内稳定行序号（裁剪前自 0 起递增）。
    pub id: i64,

    /// 行类型。
    pub kind: DiffSnippetRowKind,

    /// 旧版本行号；新增行为 `None`。
    pub old_number: Option<i64>,

    /// 新版本行号；删除行为 `None`。
    pub new_number: Option<i64>,

    /// 去掉 `+` / `-` / ` ` 前缀后的代码文本。
    pub code: String,

    /// 是否命中评论指定的目标行范围。
    pub is_target: bool,
}

/// `@` 提及补全的光标触发信息（位置与长度以 UTF-16 码元计，直接对应 AppKit / `NSRange`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionTrigger {
    /// `@` 之后、光标之前的查询文本。
    pub query: String,

    /// `@` 所在位置的 UTF-16 偏移。
    pub utf16_location: usize,

    /// 从 `@` 到光标的 UTF-16 长度。
    pub utf16_length: usize,
}

/// 将同一操作者在 5 秒窗口内连续产生的标签增删事件聚合为单条事件组，其余事件单条成组。
pub fn group_timeline_events(events: &[PullRequestEvent]) -> Vec<PullRequestTimelineEventGroup> {
    let mut indexed: Vec<(usize, &PullRequestEvent)> = events.iter().enumerate().collect();

    indexed.sort_by(|(left_idx, left), (right_idx, right)| {
        left.created_at_epoch_secs
            .total_cmp(&right.created_at_epoch_secs)
            .then_with(|| left_idx.cmp(right_idx))
    });

    let mut groups: Vec<PullRequestTimelineEventGroup> = Vec::new();

    for (_, event) in indexed {
        if let Some(last) = groups.last_mut()
            && can_merge_label_event(event, last)
        {
            merge_label_event(event, last);
        } else {
            groups.push(make_event_group(event));
        }
    }

    groups
}

/// 按日历日分桶聚合的中间容器类型。
type DayCommitBucket<'a> = (f64, Vec<(usize, &'a HistoryCommit)>);

/// 按调用方提供的每日零点时间戳（与 `commits` 等长）将提交分组并按时间升序排列。
///
/// 同日提交按 `commit_timestamp` 升序排列，同秒逆原拓扑序（父提交在前）；
/// 组时间戳为 `first.commit_timestamp - 2.0`。
pub fn group_commits_by_day(
    commits: &[HistoryCommit],
    day_starts_epoch_secs: &[f64],
) -> Vec<PullRequestCommitGroup> {
    if commits.is_empty() {
        return Vec::new();
    }

    let mut buckets: HashMap<i64, DayCommitBucket<'_>> = HashMap::new();

    for (offset, commit) in commits.iter().enumerate() {
        let day_secs = day_starts_epoch_secs
            .get(offset)
            .copied()
            .unwrap_or_else(|| day_start_with_tz_offset(commit.commit_timestamp, 0));
        let key = day_secs.round() as i64;

        buckets
            .entry(key)
            .or_insert_with(|| (day_secs, Vec::new()))
            .1
            .push((offset, commit));
    }

    let mut groups: Vec<PullRequestCommitGroup> = buckets
        .into_values()
        .filter_map(|(day_secs, mut entries)| {
            // 同秒按原拓扑序逆序（输入从新到旧，索引大的父提交排在前面）。
            entries.sort_by(|(left_idx, left), (right_idx, right)| {
                left.commit_timestamp
                    .cmp(&right.commit_timestamp)
                    .then_with(|| right_idx.cmp(left_idx))
            });

            let first = entries.first()?.1;
            let date_epoch_secs = first.commit_timestamp as f64 - 2.0;
            let ordered: Vec<HistoryCommit> = entries
                .into_iter()
                .map(|(_, commit)| commit.clone())
                .collect();

            Some(PullRequestCommitGroup {
                day_epoch_secs: day_secs,
                date_epoch_secs,
                commits: ordered,
            })
        })
        .collect();

    groups.sort_by(|left, right| {
        left.date_epoch_secs
            .total_cmp(&right.date_epoch_secs)
            .then_with(|| left.day_epoch_secs.total_cmp(&right.day_epoch_secs))
    });

    groups
}

/// 按固定时区偏移（秒，如东八区 `+28800`、UTC `0`）计算每日零点并将提交按日分组。
pub fn group_commits_by_day_with_tz_offset(
    commits: &[HistoryCommit],
    tz_offset_secs: i64,
) -> Vec<PullRequestCommitGroup> {
    let day_starts: Vec<f64> = commits
        .iter()
        .map(|commit| day_start_with_tz_offset(commit.commit_timestamp, tz_offset_secs))
        .collect();

    group_commits_by_day(commits, &day_starts)
}

/// 构建完整讨论时间线：普通评论、聚合事件组、代码评审线程与按日提交组按时间升序稳定归并。
///
/// `day_starts_epoch_secs` 若长度与 `commits` 相同则逐条使用，否则回退为 UTC 零点。
pub fn build_timeline(
    comments: &[PullRequestComment],
    events: &[PullRequestEvent],
    review_threads: &[PullRequestReviewThread],
    commits: &[HistoryCommit],
    day_starts_epoch_secs: &[f64],
) -> Vec<PullRequestTimelineEntry> {
    let event_groups = group_timeline_events(events);
    let commit_groups = if day_starts_epoch_secs.len() == commits.len() {
        group_commits_by_day(commits, day_starts_epoch_secs)
    } else {
        group_commits_by_day_with_tz_offset(commits, 0)
    };

    let mut entries: Vec<(f64, usize, PullRequestTimelineEntry)> = Vec::with_capacity(
        comments.len() + event_groups.len() + review_threads.len() + commit_groups.len(),
    );
    let mut seq = 0_usize;

    for comment in comments {
        entries.push((
            comment.created_at_epoch_secs,
            seq,
            PullRequestTimelineEntry::Comment(comment.clone()),
        ));
        seq += 1;
    }

    for group in event_groups {
        entries.push((
            group.created_at_epoch_secs,
            seq,
            PullRequestTimelineEntry::Event(group),
        ));
        seq += 1;
    }

    for thread in review_threads {
        let created_at = thread
            .comments
            .first()
            .map_or(f64::NEG_INFINITY, |comment| comment.created_at_epoch_secs);

        entries.push((
            created_at,
            seq,
            PullRequestTimelineEntry::ReviewThread(thread.clone()),
        ));
        seq += 1;
    }

    for group in commit_groups {
        entries.push((
            group.date_epoch_secs,
            seq,
            PullRequestTimelineEntry::CommitGroup(group),
        ));
        seq += 1;
    }

    entries.sort_by(|left, right| {
        left.0
            .total_cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
    });

    entries.into_iter().map(|(_, _, entry)| entry).collect()
}

/// 按当前路径或重命名前路径筛选归属指定文件的代码评审线程。
pub fn matching_threads_for_file(
    path: &str,
    original_path: Option<&str>,
    review_threads: &[PullRequestReviewThread],
) -> Vec<PullRequestReviewThread> {
    if review_threads.is_empty() {
        return Vec::new();
    }

    review_threads
        .iter()
        .filter(|thread| thread_matches_file(thread, path, original_path))
        .cloned()
        .collect()
}

/// 返回落在指定差异块行号范围内的代码评审线程（排除文件级、过时与无 `end_line` 的线程）。
pub fn threads_matching_hunk(
    hunk_lines: &[DiffHunkLineNumber],
    threads: &[PullRequestReviewThread],
) -> Vec<PullRequestReviewThread> {
    threads
        .iter()
        .filter(|thread| thread_matches_hunk(thread, hunk_lines))
        .cloned()
        .collect()
}

/// 按单栏 / 双栏视图模式将文件评审线程锚定到各差异块或文件顶部汇总区。
///
/// - 双栏模式（`is_unified == false`）：全部线程归入 `header_threads`，`hunk_threads` 为空；
/// - 单栏模式（`is_unified == true`）：能命中任意差异块的线程内联到对应差异块，其余（含文件级、过时、无行号或超出范围）归入 `header_threads`。
pub fn anchor_threads_to_hunks(
    hunks: &[DiffHunkAnchorInput],
    threads: &[PullRequestReviewThread],
    is_unified: bool,
) -> AnchoredReviewThreads {
    if !is_unified || hunks.is_empty() {
        return AnchoredReviewThreads {
            header_threads: threads.to_vec(),
            hunk_threads: Vec::new(),
        };
    }

    let mut matched_ids: HashSet<String> = HashSet::new();
    let mut hunk_threads = Vec::with_capacity(hunks.len());

    for hunk in hunks {
        let matched = threads_matching_hunk(&hunk.lines, threads);

        for thread in &matched {
            matched_ids.insert(thread.id.clone());
        }

        hunk_threads.push(HunkAnchoredThreads {
            hunk_id: hunk.hunk_id,
            threads: matched,
        });
    }

    let header_threads: Vec<PullRequestReviewThread> = threads
        .iter()
        .filter(|thread| !matched_ids.contains(&thread.id))
        .cloned()
        .collect();

    AnchoredReviewThreads {
        header_threads,
        hunk_threads,
    }
}

/// 以 `O(T + F)` 复杂度批量统计变更集中每个文件关联的代码评审评论总数。
///
/// 键为 `file.path`，仅包含评论数大于 0 的文件；同时匹配 `location.path` 与 `original_path` 且自动去重单条线程。
pub fn file_review_comment_counts(
    files: &[ReviewFileRef],
    review_threads: &[PullRequestReviewThread],
) -> HashMap<String, usize> {
    if files.is_empty() || review_threads.is_empty() {
        return HashMap::new();
    }

    // 按新路径与旧路径分别建立到线程下标的倒排索引。
    let mut by_path: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_original_path: HashMap<&str, Vec<usize>> = HashMap::new();

    for (index, thread) in review_threads.iter().enumerate() {
        by_path
            .entry(thread.location.path.as_str())
            .or_default()
            .push(index);

        if let Some(orig) = thread.location.original_path.as_deref() {
            by_original_path.entry(orig).or_default().push(index);
        }
    }

    let mut counts = HashMap::new();

    for file in files {
        let mut seen: HashSet<usize> = HashSet::new();
        let mut total = 0_usize;

        if let Some(indices) = by_path.get(file.path.as_str()) {
            for &idx in indices {
                if seen.insert(idx) {
                    total += review_threads[idx].comments.len();
                }
            }
        }

        if let Some(orig) = file.original_path.as_deref() {
            if let Some(indices) = by_path.get(orig) {
                for &idx in indices {
                    if seen.insert(idx) {
                        total += review_threads[idx].comments.len();
                    }
                }
            }

            if let Some(indices) = by_original_path.get(orig) {
                for &idx in indices {
                    if seen.insert(idx) {
                        total += review_threads[idx].comments.len();
                    }
                }
            }
        }

        if total > 0 {
            counts.insert(file.path.clone(), total);
        }
    }

    counts
}

/// 解析统一格式 `diff_hunk` 中的行号与增删标记，超过 14 行时围绕被评论目标行上下留 4 行上下文裁剪。
pub fn parse_diff_snippet(location: &PullRequestCodeLocation) -> Vec<DiffSnippetRow> {
    let trimmed = location.diff_hunk.trim_matches(['\n', '\r']);

    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut old_line = 1_i64;
    let mut new_line = 1_i64;
    let mut parsed: Vec<DiffSnippetRow> = Vec::new();

    for raw_line in trimmed.split('\n') {
        let raw = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if let Some((old_start, new_start)) = parse_hunk_header(raw) {
            old_line = old_start;
            new_line = new_start;
            continue;
        }

        if raw.starts_with('\\') {
            continue;
        }

        let (kind, code, old_number, new_number) = if let Some(rest) = raw.strip_prefix('+') {
            let current = new_line;
            new_line += 1;
            (
                DiffSnippetRowKind::Added,
                rest.to_owned(),
                None,
                Some(current),
            )
        } else if let Some(rest) = raw.strip_prefix('-') {
            let current = old_line;
            old_line += 1;
            (
                DiffSnippetRowKind::Deleted,
                rest.to_owned(),
                Some(current),
                None,
            )
        } else {
            let code_text = raw.strip_prefix(' ').unwrap_or(raw).to_owned();
            let current_old = old_line;
            let current_new = new_line;
            old_line += 1;
            new_line += 1;
            (
                DiffSnippetRowKind::Context,
                code_text,
                Some(current_old),
                Some(current_new),
            )
        };

        let is_target = is_snippet_target_row(old_number, new_number, location);

        parsed.push(DiffSnippetRow {
            id: parsed.len() as i64,
            kind,
            old_number,
            new_number,
            code,
            is_target,
        });
    }

    trim_snippet_around_targets(parsed)
}

/// 检测评论光标处是否正在输入 `@` 提及，返回查询词与 UTF-16 替换范围（排除邮箱地址）。
pub fn detect_mention(text: &str, utf16_caret: usize) -> Option<MentionTrigger> {
    let end = utf16_offset_to_utf8_index(text, utf16_caret)?;
    let prefix = &text[..end];

    let start = prefix
        .char_indices()
        .rfind(|&(_, ch)| ch.is_whitespace())
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());

    let word = &prefix[start..];
    let relative_mark = word.rfind('@')?;
    let mark = start + relative_mark;

    if mark > start {
        let previous = prefix[..mark].chars().next_back()?;

        if previous.is_alphabetic() || previous.is_numeric() || previous == '_' {
            return None;
        }
    }

    let query = prefix[mark + 1..].to_owned();
    let utf16_location = text[..mark].encode_utf16().count();
    let utf16_length = utf16_caret.saturating_sub(utf16_location);

    Some(MentionTrigger {
        query,
        utf16_location,
        utf16_length,
    })
}

/// 构建 `@` 提及候选列表：作者 → 评论作者 → 指派人 → 项目成员，过滤空用户名与 `[bot]` 后按小写去重保序。
pub fn mention_candidates(
    request: &PullRequest,
    comments: &[PullRequestComment],
    members: &[HostingUser],
) -> Vec<HostingUser> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    let all = std::iter::once(&request.author)
        .chain(comments.iter().map(|comment| &comment.author))
        .chain(request.assignees.iter())
        .chain(members.iter());

    for user in all {
        if user.username.is_empty() || user.username.ends_with("[bot]") {
            continue;
        }

        if seen.insert(user.username.to_lowercase()) {
            out.push(user.clone());
        }
    }

    out
}

/// 按关键字筛选 `@` 提及候选：空串返回全部，否则按用户名或显示名不区分大小写包含筛选保序。
pub fn match_mentions(query: &str, candidates: &[HostingUser]) -> Vec<HostingUser> {
    if query.is_empty() {
        return candidates.to_vec();
    }

    let needle = query.to_lowercase();

    candidates
        .iter()
        .filter(|user| {
            user.username.to_lowercase().contains(&needle)
                || user
                    .name
                    .as_deref()
                    .is_some_and(|name| name.to_lowercase().contains(&needle))
        })
        .cloned()
        .collect()
}

/// 讨论状态机的只读快照。
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestConversationSnapshot {
    /// 单调递增修订号。
    pub revision: u64,

    /// 比较范围里的全部提交（按拓扑序从新到旧）；未加载时为 `None`。
    pub commits: Option<Vec<HistoryCommit>>,

    /// 比较范围里的提交作者（按提交数从多到少）；未加载时为 `None`。
    pub contributors: Option<Vec<FileContributor>>,
}

/// `PullRequestConversationStateEngine` 受互斥锁保护的内部状态。
#[derive(Default)]
struct ConversationInner {
    /// 比较范围里的全部提交（按拓扑序从新到旧）。
    commits: Option<Vec<HistoryCommit>>,

    /// 比较范围里提交的作者（按提交数从多到少）。
    contributors: Option<Vec<FileContributor>>,

    /// 各请求在讨论里选中的行键集合（`close()` 时保留）。
    selections: HashMap<PullRequestId, HashSet<ConversationItemKey>>,

    /// 各请求折叠着的提交组集合（按日历日零点整秒数，`close()` 时保留）。
    collapsed_groups: HashMap<PullRequestId, HashSet<i64>>,

    /// 加载代次，每次重新加载或关闭递增。
    generation: u64,

    /// 当前在途加载任务的取消令牌。
    cancel: Option<Arc<CancelToken>>,

    /// 单调递增状态修订号。
    revision: u64,
}

/// 讨论与参与者无头状态机：加载比较范围提交与参与者，并按请求记忆选中行与提交组折叠状态。
pub struct PullRequestConversationStateEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<ConversationInner>,

    /// 可选状态变更通知回调（绝不在持锁期间调用）。
    event_sink: Option<PullRequestConversationEventSink>,

    /// 额外动态注册的状态变更监听器（绝不在持锁期间调用）。
    listeners: Mutex<(u64, HashMap<u64, PullRequestConversationEventSink>)>,
}

impl PullRequestConversationStateEngine {
    /// 单次分页拉取比较提交的页大小。
    pub const COMMIT_PAGE_SIZE: usize = 1000;

    /// 创建独立的讨论状态机。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ConversationInner::default()),
            event_sink: None,
            listeners: Mutex::new((0, HashMap::new())),
        }
    }

    /// 创建附带事件通知回调的讨论状态机。
    pub fn with_event_sink(event_sink: PullRequestConversationEventSink) -> Self {
        Self {
            inner: Mutex::new(ConversationInner::default()),
            event_sink: Some(event_sink),
            listeners: Mutex::new((0, HashMap::new())),
        }
    }

    /// 注册状态变更监听器，返回用于注销的订阅编号。
    pub fn subscribe_changes(&self, sink: PullRequestConversationEventSink) -> u64 {
        let mut guard = self
            .listeners
            .lock()
            .expect("conversation listeners lock poisoned");
        guard.0 = guard.0.saturating_add(1);
        let id = guard.0;
        guard.1.insert(id, sink);
        id
    }

    /// 注销指定编号的状态变更监听器。
    pub fn unsubscribe_changes(&self, id: u64) {
        self.listeners
            .lock()
            .expect("conversation listeners lock poisoned")
            .1
            .remove(&id);
    }

    /// 读取只读快照。
    pub fn snapshot(&self) -> PullRequestConversationSnapshot {
        let guard = self
            .inner
            .lock()
            .expect("conversation engine lock poisoned");

        PullRequestConversationSnapshot {
            revision: guard.revision,
            commits: guard.commits.clone(),
            contributors: guard.contributors.clone(),
        }
    }

    /// 返回当前已加载的全部比较提交。
    pub fn commits(&self) -> Option<Vec<HistoryCommit>> {
        self.inner
            .lock()
            .expect("conversation engine lock poisoned")
            .commits
            .clone()
    }

    /// 返回当前已加载的参与者列表。
    pub fn contributors(&self) -> Option<Vec<FileContributor>> {
        self.inner
            .lock()
            .expect("conversation engine lock poisoned")
            .contributors
            .clone()
    }

    /// 读取指定请求的讨论选中行集合。
    pub fn selection(&self, id: &PullRequestId) -> HashSet<ConversationItemKey> {
        self.inner
            .lock()
            .expect("conversation engine lock poisoned")
            .selections
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    /// 保存指定请求的讨论选中行集合。
    pub fn set_selection(&self, id: PullRequestId, keys: HashSet<ConversationItemKey>) {
        let mut guard = self
            .inner
            .lock()
            .expect("conversation engine lock poisoned");

        if keys.is_empty() {
            guard.selections.remove(&id);
        } else {
            guard.selections.insert(id, keys);
        }
    }

    /// 读取指定请求的已折叠提交组（日历日零点整秒数集合）。
    pub fn collapsed_groups(&self, id: &PullRequestId) -> HashSet<i64> {
        self.inner
            .lock()
            .expect("conversation engine lock poisoned")
            .collapsed_groups
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    /// 切换指定请求某个提交组的折叠状态，返回切换后是否处于折叠状态。
    pub fn toggle_collapsed_group(&self, id: &PullRequestId, day_epoch_secs: i64) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("conversation engine lock poisoned");
        let set = guard.collapsed_groups.entry(id.clone()).or_default();

        if set.contains(&day_epoch_secs) {
            set.remove(&day_epoch_secs);
            false
        } else {
            set.insert(day_epoch_secs);
            true
        }
    }

    /// 设置指定请求的已折叠提交组集合。
    pub fn set_collapsed_groups(&self, id: PullRequestId, days: HashSet<i64>) {
        let mut guard = self
            .inner
            .lock()
            .expect("conversation engine lock poisoned");

        if days.is_empty() {
            guard.collapsed_groups.remove(&id);
        } else {
            guard.collapsed_groups.insert(id, days);
        }
    }

    /// 异步读取比较范围 `base..target` 的全部提交与参与者，读完前保留上一次结果防止闪烁。
    pub async fn execute_load(
        &self,
        base: String,
        target: String,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) {
        let (generation, task_cancel, old_cancel) = {
            let mut guard = self
                .inner
                .lock()
                .expect("conversation engine lock poisoned");

            if outer_cancel.is_cancelled() {
                return;
            }

            guard.generation = guard.generation.saturating_add(1);
            let next_cancel = Arc::new(CancelToken::new());
            let old = guard.cancel.replace(Arc::clone(&next_cancel));
            (guard.generation, next_cancel, old)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &task_cancel);
        let comparison = RevisionComparison::new(runner.clone(), base, target);
        let query = HistoryQuerySpec::default();

        let result: Result<(Vec<HistoryCommit>, Vec<FileContributor>), ()> = async {
            let mut commits = Vec::new();
            let mut has_more = true;

            while has_more {
                if combined_cancel.is_cancelled() {
                    return Err(());
                }

                let page = comparison
                    .commits(
                        commits.len(),
                        Self::COMMIT_PAGE_SIZE,
                        &query,
                        combined_cancel.clone(),
                    )
                    .await
                    .map_err(|_| ())?;

                commits.extend(page.commits);
                has_more = page.has_more;
            }

            if combined_cancel.is_cancelled() {
                return Err(());
            }

            let contributors = comparison
                .contributors(combined_cancel.clone())
                .await
                .map_err(|_| ())?;

            Ok((commits, contributors))
        }
        .await;

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        let revision_to_emit = {
            let mut guard = self
                .inner
                .lock()
                .expect("conversation engine lock poisoned");

            if guard.generation != generation || combined_cancel.is_cancelled() {
                None
            } else {
                match result {
                    Ok((commits, contributors)) => {
                        guard.commits = Some(commits);
                        guard.contributors = Some(contributors);
                    }

                    Err(()) => {
                        guard.commits = None;
                        guard.contributors = None;
                    }
                }

                guard.revision = guard.revision.saturating_add(1);
                Some(guard.revision)
            }
        };

        if let Some(revision) = revision_to_emit {
            self.emit(revision);
        }
    }

    /// 取消读取并清空 `commits` 与 `contributors`，保留 `selections` 与 `collapsed_groups`。
    pub fn close(&self) {
        let (old_cancel, revision) = {
            let mut guard = self
                .inner
                .lock()
                .expect("conversation engine lock poisoned");
            guard.generation = guard.generation.saturating_add(1);
            let old = guard.cancel.take();
            guard.commits = None;
            guard.contributors = None;
            guard.revision = guard.revision.saturating_add(1);
            (old, guard.revision)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(revision);
    }

    /// 锁外触发事件通知回调与全部已注册变更监听器。
    fn emit(&self, revision: u64) {
        if let Some(sink) = &self.event_sink {
            sink(revision);
        }

        let listeners: Vec<PullRequestConversationEventSink> = self
            .listeners
            .lock()
            .expect("conversation listeners lock poisoned")
            .1
            .values()
            .cloned()
            .collect();

        for listener in listeners {
            listener(revision);
        }
    }
}

impl Default for PullRequestConversationStateEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// 按固定时区偏移计算给定时间戳所在日历日的零点时间戳（秒）。
fn day_start_with_tz_offset(timestamp_secs: i64, tz_offset_secs: i64) -> f64 {
    let shifted = timestamp_secs.saturating_add(tz_offset_secs);
    let day_index = shifted.div_euclid(86_400);
    let day_start = day_index.saturating_mul(86_400) - tz_offset_secs;
    day_start as f64
}

/// 判断事件是否为标签增删类型。
fn is_label_change(kind: &PullRequestEventKind) -> bool {
    matches!(
        kind,
        PullRequestEventKind::Labeled(_) | PullRequestEventKind::Unlabeled(_)
    )
}

/// 判断两个事件操作者是否相同（用户名不区分大小写）。
fn same_actor(left: Option<&HostingUser>, right: Option<&HostingUser>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(lhs), Some(rhs)) => lhs.username.eq_ignore_ascii_case(&rhs.username),
        _ => false,
    }
}

/// 判断事件能否并入上一条标签变更事件组。
fn can_merge_label_event(event: &PullRequestEvent, group: &PullRequestTimelineEventGroup) -> bool {
    if !group.is_label_group() || !is_label_change(&event.kind) {
        return false;
    }

    if !same_actor(event.actor.as_ref(), group.actor.as_ref()) {
        return false;
    }

    (event.created_at_epoch_secs - group.created_at_epoch_secs).abs() <= LABEL_MERGE_WINDOW_SECS
}

/// 将单条标签事件合并到已有事件组中。
fn merge_label_event(event: &PullRequestEvent, group: &mut PullRequestTimelineEventGroup) {
    match &event.kind {
        PullRequestEventKind::Labeled(label) => append_unique_label(label, &mut group.added_labels),

        PullRequestEventKind::Unlabeled(label) => {
            append_unique_label(label, &mut group.removed_labels);
        }

        _ => {}
    }

    group.events.push(event.clone());
}

/// 从单条事件构建事件组。
fn make_event_group(event: &PullRequestEvent) -> PullRequestTimelineEventGroup {
    let mut added_labels = Vec::new();
    let mut removed_labels = Vec::new();

    match &event.kind {
        PullRequestEventKind::Labeled(label) => added_labels.push(label.clone()),
        PullRequestEventKind::Unlabeled(label) => removed_labels.push(label.clone()),
        _ => {}
    }

    PullRequestTimelineEventGroup {
        id: event.id.clone(),
        actor: event.actor.clone(),
        created_at_epoch_secs: event.created_at_epoch_secs,
        events: vec![event.clone()],
        added_labels,
        removed_labels,
    }
}

/// 按标签名去重保序追加标签。
fn append_unique_label(label: &PullRequestLabel, list: &mut Vec<PullRequestLabel>) {
    if !list.iter().any(|existing| existing.name == label.name) {
        list.push(label.clone());
    }
}

/// 判断单条评审线程是否归属目标文件。
fn thread_matches_file(
    thread: &PullRequestReviewThread,
    path: &str,
    original_path: Option<&str>,
) -> bool {
    if thread.location.path == path {
        return true;
    }

    if let Some(orig) = original_path
        && (thread.location.original_path.as_deref() == Some(orig) || thread.location.path == orig)
    {
        return true;
    }

    false
}

/// 判断单条评审线程是否命中差异块的某一行。
fn thread_matches_hunk(
    thread: &PullRequestReviewThread,
    hunk_lines: &[DiffHunkLineNumber],
) -> bool {
    let location = &thread.location;

    if location.is_file_level || location.is_outdated {
        return false;
    }

    let Some(end) = location.end_line else {
        return false;
    };

    let start = location.start_line.unwrap_or(end);
    let low = start.min(end);
    let high = start.max(end);

    hunk_lines.iter().any(|line| {
        let number = match location.side {
            PullRequestDiffSide::Left => line.old_number,
            PullRequestDiffSide::Right => line.new_number,
        };

        number.is_some_and(|n| (low..=high).contains(&n))
    })
}

/// 解析 `@@ -oldStart[,oldCount] +newStart[,newCount] @@` 中的双侧起始行号。
fn parse_hunk_header(line: &str) -> Option<(i64, i64)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old_part, after_old) = rest.split_once(" +")?;
    let (new_part, _) = after_old.split_once(" @@")?;

    let old_start_str = old_part.split(',').next()?;
    let new_start_str = new_part.split(',').next()?;

    let old_start = old_start_str.parse::<i64>().ok()?;
    let new_start = new_start_str.parse::<i64>().ok()?;

    Some((old_start, new_start))
}

/// 判断 Diff 片段中的某一行是否落在评论指定的目标行范围内。
fn is_snippet_target_row(
    old_number: Option<i64>,
    new_number: Option<i64>,
    location: &PullRequestCodeLocation,
) -> bool {
    if location.is_file_level {
        return false;
    }

    let Some(end) = location.end_line else {
        return false;
    };

    let start = location.start_line.unwrap_or(end);
    let start_side = location.start_side.unwrap_or(location.side);

    if start_side == location.side {
        let number = match location.side {
            PullRequestDiffSide::Left => old_number,
            PullRequestDiffSide::Right => new_number,
        };

        let low = start.min(end);
        let high = start.max(end);

        return number.is_some_and(|n| (low..=high).contains(&n));
    }

    // 跨侧多行评论按各自侧别的起止边界判断命中。
    if let Some(old_num) = old_number
        && start_side == PullRequestDiffSide::Left
        && old_num >= start
    {
        return new_number.is_none_or(|new_num| new_num <= end);
    }

    if let Some(new_num) = new_number
        && location.side == PullRequestDiffSide::Right
        && new_num <= end
    {
        return old_number.is_none_or(|old_num| old_num >= start);
    }

    false
}

/// 超过 14 行时围绕目标行上下保留 4 行上下文；无目标行时截取末尾 14 行。
fn trim_snippet_around_targets(rows: Vec<DiffSnippetRow>) -> Vec<DiffSnippetRow> {
    if rows.len() <= DIFF_SNIPPET_MAX_VISIBLE_LINES {
        return rows;
    }

    let first = rows.iter().position(|row| row.is_target);
    let last = rows.iter().rposition(|row| row.is_target);

    match (first, last) {
        (Some(first_idx), Some(last_idx)) => {
            let lower = first_idx.saturating_sub(DIFF_SNIPPET_CONTEXT_PADDING);
            let upper = (last_idx + DIFF_SNIPPET_CONTEXT_PADDING).min(rows.len() - 1);
            rows[lower..=upper].to_vec()
        }

        _ => {
            let start = rows.len() - DIFF_SNIPPET_MAX_VISIBLE_LINES;
            rows[start..].to_vec()
        }
    }
}

/// 将 UTF-16 码元偏移量安全转换为 UTF-8 字节边界索引；越界或落在代理对中间时返回 `None`。
fn utf16_offset_to_utf8_index(text: &str, utf16_offset: usize) -> Option<usize> {
    if utf16_offset == 0 {
        return Some(0);
    }

    let mut units = 0_usize;

    for (byte_idx, ch) in text.char_indices() {
        if units == utf16_offset {
            return Some(byte_idx);
        }

        units += ch.len_utf16();

        if units > utf16_offset {
            return None;
        }
    }

    (units == utf16_offset).then_some(text.len())
}

// ============================================================================
// 紧凑小端二进制索引规划协议（零大对象跨 FFI 拷贝热路径）
// ============================================================================

/// 紧凑小端二进制输入游标，越界时安全返回 `None` 而绝不 panic。
struct BinaryCursor<'a> {
    /// 原始小端二进制切片。
    bytes: &'a [u8],

    /// 当前读取偏移。
    offset: usize,
}

impl<'a> BinaryCursor<'a> {
    /// 从字节切片构造读取游标。
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    /// 返回尚未读取的剩余字节数。
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    /// 读取 1 字节无符号整数。
    fn read_u8(&mut self) -> Option<u8> {
        let value = *self.bytes.get(self.offset)?;
        self.offset += 1;
        Some(value)
    }

    /// 读取 4 字节小端无符号整数。
    fn read_u32(&mut self) -> Option<u32> {
        let slice = self.read_bytes(4)?;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    /// 读取 4 字节小端有符号整数。
    fn read_i32(&mut self) -> Option<i32> {
        let slice = self.read_bytes(4)?;
        Some(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    /// 读取 8 字节小端双精度浮点数。
    fn read_f64(&mut self) -> Option<f64> {
        let slice = self.read_bytes(8)?;
        Some(f64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    /// 零拷贝读取定长字节切片。
    fn read_bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(len)?;

        if end > self.bytes.len() {
            return None;
        }

        let slice = &self.bytes[self.offset..end];
        self.offset = end;
        Some(slice)
    }

    /// 零拷贝读取 `u32` 长度前缀的 UTF-8 原始字节切片。
    fn read_len_prefixed(&mut self) -> Option<&'a [u8]> {
        let len = self.read_u32()? as usize;
        self.read_bytes(len)
    }

    /// 零拷贝读取可选长度前缀切片：`u32::MAX` 表示 `None`，其余值表示 `Some(len 字节)`。
    fn read_optional_len_prefixed(&mut self) -> Option<Option<&'a [u8]>> {
        let raw_len = self.read_u32()?;

        if raw_len == u32::MAX {
            return Some(None);
        }

        self.read_bytes(raw_len as usize).map(Some)
    }
}

/// 紧凑二进制解码后的单条时间线事件轻量元数据。
struct PackedTimelineEvent<'a> {
    /// 输入事件数组中的原始下标。
    index: u32,

    /// 事件发生时间（Unix 纪元秒数）。
    created_at_secs: f64,

    /// 事件类别标记：`0 = other`、`1 = labeled`、`2 = unlabeled`。
    kind_tag: u8,

    /// 操作者用户名原始字节（`None` 表示无操作者）。
    actor: Option<&'a [u8]>,

    /// 标签名原始字节（仅标签事件使用）。
    label_name: &'a [u8],
}

/// 紧凑二进制聚合产出的单个事件组下标计划。
struct PackedEventGroup<'a> {
    /// 首条事件的原始下标。
    first_event_index: u32,

    /// 首条事件时间戳（用于 5 秒聚合窗口与时间线排序）。
    created_at_secs: f64,

    /// 是否为标签增删事件组。
    is_label_group: bool,

    /// 首条事件操作者用户名原始字节。
    actor: Option<&'a [u8]>,

    /// 组内全部事件下标（按时间升序排列）。
    event_indices: Vec<u32>,

    /// 组内去重保序的新增标签对应事件下标。
    added_indices: Vec<u32>,

    /// 已收录的新增标签名（用于保序去重）。
    added_names: Vec<&'a [u8]>,

    /// 组内去重保序的移除标签对应事件下标。
    removed_indices: Vec<u32>,

    /// 已收录的移除标签名（用于保序去重）。
    removed_names: Vec<&'a [u8]>,
}

/// 紧凑二进制聚合产出的按日提交组下标计划。
struct PackedCommitGroup {
    /// 所在日历日零点的 Unix 纪元秒数。
    day_secs: f64,

    /// 组在时间线上的排序时间（最早提交时间减 2 秒）。
    date_secs: f64,

    /// 组内按时间升序（同秒逆原拓扑序）排列的提交下标列表。
    commit_indices: Vec<u32>,
}

/// 判断紧凑二进制标签事件能否并入上一条标签事件组。
fn can_merge_packed_label_event(
    event: &PackedTimelineEvent<'_>,
    group: &PackedEventGroup<'_>,
) -> bool {
    if !group.is_label_group || (event.kind_tag != 1 && event.kind_tag != 2) {
        return false;
    }

    let same_actor = match (event.actor, group.actor) {
        (None, None) => true,
        (Some(lhs), Some(rhs)) => lhs.eq_ignore_ascii_case(rhs),
        _ => false,
    };

    if !same_actor {
        return false;
    }

    (event.created_at_secs - group.created_at_secs).abs() <= LABEL_MERGE_WINDOW_SECS
}

/// 从游标读取事件段并按 5 秒窗口与同操作者规则聚合为事件组下标计划。
fn parse_and_group_packed_events<'a>(
    cursor: &mut BinaryCursor<'a>,
) -> Option<Vec<PackedEventGroup<'a>>> {
    let event_count = cursor.read_u32()? as usize;

    // 每条事件至少占 9 字节（8 字节时间戳 + 1 字节类别标记），提前拦截畸形计数。
    if event_count > cursor.remaining() / 9 {
        return None;
    }

    let mut events = Vec::with_capacity(event_count);

    for idx in 0..event_count {
        let created_at_secs = cursor.read_f64()?;
        let kind_tag = cursor.read_u8()?;

        let (actor, label_name) = if kind_tag != 0 {
            let actor = cursor.read_optional_len_prefixed()?;
            let label_name = cursor.read_len_prefixed()?;
            (actor, label_name)
        } else {
            (None, &[][..])
        };

        events.push(PackedTimelineEvent {
            index: idx as u32,
            created_at_secs,
            kind_tag,
            actor,
            label_name,
        });
    }

    events.sort_by(|left, right| {
        left.created_at_secs
            .total_cmp(&right.created_at_secs)
            .then_with(|| left.index.cmp(&right.index))
    });

    let mut groups: Vec<PackedEventGroup<'a>> = Vec::with_capacity(event_count);

    for event in events {
        if let Some(last) = groups.last_mut()
            && can_merge_packed_label_event(&event, last)
        {
            match event.kind_tag {
                1 if !last.added_names.contains(&event.label_name) => {
                    last.added_names.push(event.label_name);
                    last.added_indices.push(event.index);
                }

                2 if !last.removed_names.contains(&event.label_name) => {
                    last.removed_names.push(event.label_name);
                    last.removed_indices.push(event.index);
                }

                _ => {}
            }

            last.event_indices.push(event.index);
        } else {
            let is_label_group = event.kind_tag == 1 || event.kind_tag == 2;
            let mut added_indices = Vec::new();
            let mut added_names = Vec::new();
            let mut removed_indices = Vec::new();
            let mut removed_names = Vec::new();

            match event.kind_tag {
                1 => {
                    added_indices.push(event.index);
                    added_names.push(event.label_name);
                }

                2 => {
                    removed_indices.push(event.index);
                    removed_names.push(event.label_name);
                }

                _ => {}
            }

            groups.push(PackedEventGroup {
                first_event_index: event.index,
                created_at_secs: event.created_at_secs,
                is_label_group,
                actor: event.actor,
                event_indices: vec![event.index],
                added_indices,
                added_names,
                removed_indices,
                removed_names,
            });
        }
    }

    Some(groups)
}

/// 将单个聚合事件组下标计划写入输出小端二进制缓冲区。
fn write_packed_event_group(out: &mut Vec<u8>, group: &PackedEventGroup<'_>) {
    out.extend_from_slice(&group.first_event_index.to_le_bytes());
    out.extend_from_slice(&(group.event_indices.len() as u32).to_le_bytes());

    for &idx in &group.event_indices {
        out.extend_from_slice(&idx.to_le_bytes());
    }

    out.extend_from_slice(&(group.added_indices.len() as u32).to_le_bytes());

    for &idx in &group.added_indices {
        out.extend_from_slice(&idx.to_le_bytes());
    }

    out.extend_from_slice(&(group.removed_indices.len() as u32).to_le_bytes());

    for &idx in &group.removed_indices {
        out.extend_from_slice(&idx.to_le_bytes());
    }
}

/// 紧凑小端二进制版时间线事件聚合器：与 `group_timeline_events` 语义逐字段等价，输出纯事件下标计划。
///
/// 输入布局：`event_count: u32` + 每条 `(created_at_secs: f64, kind_tag: u8)`，
/// 仅 `kind_tag != 0` 时紧跟 `actor_len: u32`（`u32::MAX` 表示无操作者）+ UTF-8 + `label_name_len: u32` + UTF-8。
/// 输出布局：`group_count: u32` + 每组 `(first_idx, event_indices, added_indices, removed_indices)`。
pub fn group_timeline_events_packed(bytes: &[u8]) -> Vec<u8> {
    let mut cursor = BinaryCursor::new(bytes);

    let Some(groups) = parse_and_group_packed_events(&mut cursor) else {
        return Vec::new();
    };

    let estimated = 4 + groups
        .iter()
        .map(|g| 16 + (g.event_indices.len() + g.added_indices.len() + g.removed_indices.len()) * 4)
        .sum::<usize>();
    let mut out = Vec::with_capacity(estimated);

    out.extend_from_slice(&(groups.len() as u32).to_le_bytes());

    for group in &groups {
        write_packed_event_group(&mut out, group);
    }

    out
}

/// 紧凑小端二进制版完整时间线构建器：单次调用完成事件 5 秒聚合、提交按日分组与四路稳定归并。
///
/// 输入布局：评论时间戳段 + 事件段 + 评审线程首评时间戳段 + 提交 `(commit_date, day_start)` 段。
/// 输出布局：`item_count: u32` + 每项 1 字节类别标记（`0 = comment`、`1 = eventGroup`、`2 = reviewThread`、`3 = commitGroup`）及纯下标载荷。
pub fn build_timeline_packed(bytes: &[u8]) -> Vec<u8> {
    let mut cursor = BinaryCursor::new(bytes);

    let Some(comment_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if comment_count > cursor.remaining() / 8 {
        return Vec::new();
    }

    let mut comment_times = Vec::with_capacity(comment_count);

    for _ in 0..comment_count {
        let Some(ts) = cursor.read_f64() else {
            return Vec::new();
        };

        comment_times.push(ts);
    }

    let Some(event_groups) = parse_and_group_packed_events(&mut cursor) else {
        return Vec::new();
    };

    let Some(thread_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if thread_count > cursor.remaining() / 8 {
        return Vec::new();
    }

    let mut thread_times = Vec::with_capacity(thread_count);

    for _ in 0..thread_count {
        let Some(ts) = cursor.read_f64() else {
            return Vec::new();
        };

        thread_times.push(ts);
    }

    let Some(commit_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if commit_count > cursor.remaining() / 16 {
        return Vec::new();
    }

    // 按日历日零点分桶并排序提交下标（同日按时间升序，同秒逆原拓扑序）。
    let mut buckets: HashMap<i64, (f64, Vec<(u32, f64)>)> = HashMap::new();

    for idx in 0..commit_count {
        let Some(commit_date) = cursor.read_f64() else {
            return Vec::new();
        };
        let Some(day_start) = cursor.read_f64() else {
            return Vec::new();
        };
        let key = day_start.round() as i64;

        buckets
            .entry(key)
            .or_insert_with(|| (day_start, Vec::new()))
            .1
            .push((idx as u32, commit_date));
    }

    let mut commit_groups: Vec<PackedCommitGroup> = buckets
        .into_values()
        .filter_map(|(day_secs, mut items)| {
            items.sort_by(|(left_idx, left_date), (right_idx, right_date)| {
                left_date
                    .total_cmp(right_date)
                    .then_with(|| right_idx.cmp(left_idx))
            });

            let first_date = items.first()?.1;
            let commit_indices = items.into_iter().map(|(idx, _)| idx).collect();

            Some(PackedCommitGroup {
                day_secs,
                date_secs: first_date - 2.0,
                commit_indices,
            })
        })
        .collect();

    commit_groups.sort_by(|left, right| {
        left.date_secs
            .total_cmp(&right.date_secs)
            .then_with(|| left.day_secs.total_cmp(&right.day_secs))
    });

    // 四路按与 `build_timeline` 完全一致的先后序号稳定归并排序。
    let total_items = comment_count + event_groups.len() + thread_count + commit_groups.len();
    let mut merged: Vec<(f64, usize, u8, u32)> = Vec::with_capacity(total_items);
    let mut seq = 0_usize;

    for (idx, ts) in comment_times.into_iter().enumerate() {
        merged.push((ts, seq, 0, idx as u32));
        seq += 1;
    }

    for (idx, group) in event_groups.iter().enumerate() {
        merged.push((group.created_at_secs, seq, 1, idx as u32));
        seq += 1;
    }

    for (idx, ts) in thread_times.into_iter().enumerate() {
        merged.push((ts, seq, 2, idx as u32));
        seq += 1;
    }

    for (idx, group) in commit_groups.iter().enumerate() {
        merged.push((group.date_secs, seq, 3, idx as u32));
        seq += 1;
    }

    merged.sort_by(|left, right| {
        left.0
            .total_cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
    });

    let mut out = Vec::with_capacity(4 + total_items * 16);
    out.extend_from_slice(&(merged.len() as u32).to_le_bytes());

    for (_, _, tag, payload_idx) in merged {
        out.push(tag);

        match tag {
            0 | 2 => {
                out.extend_from_slice(&payload_idx.to_le_bytes());
            }

            1 => {
                write_packed_event_group(&mut out, &event_groups[payload_idx as usize]);
            }

            3 => {
                let group = &commit_groups[payload_idx as usize];
                out.extend_from_slice(&group.day_secs.to_le_bytes());
                out.extend_from_slice(&group.date_secs.to_le_bytes());
                out.extend_from_slice(&(group.commit_indices.len() as u32).to_le_bytes());

                for &commit_idx in &group.commit_indices {
                    out.extend_from_slice(&commit_idx.to_le_bytes());
                }
            }

            _ => {}
        }
    }

    out
}

/// 紧凑小端二进制版批量文件评审评论计数：O(T + F) 且零大对象拷贝，返回与输入文件一一对应的计数数组。
///
/// 输入布局：`file_count: u32` + 每文件 `(path, optional original_path)` +
/// `thread_count: u32` + 每线程 `(path, optional original_path, comment_count: u32)`。
pub fn file_review_comment_counts_packed(bytes: &[u8]) -> Vec<u32> {
    let mut cursor = BinaryCursor::new(bytes);

    let Some(file_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if file_count > cursor.remaining() / 8 {
        return Vec::new();
    }

    let mut files: Vec<(&[u8], Option<&[u8]>)> = Vec::with_capacity(file_count);

    for _ in 0..file_count {
        let Some(path) = cursor.read_len_prefixed() else {
            return Vec::new();
        };
        let Some(original_path) = cursor.read_optional_len_prefixed() else {
            return Vec::new();
        };

        files.push((path, original_path));
    }

    let Some(thread_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if thread_count > cursor.remaining() / 12 {
        return Vec::new();
    }

    if file_count == 0 || thread_count == 0 {
        return vec![0; file_count];
    }

    let mut by_path: HashMap<&[u8], Vec<usize>> = HashMap::with_capacity(thread_count);
    let mut by_original_path: HashMap<&[u8], Vec<usize>> = HashMap::new();
    let mut thread_counts = Vec::with_capacity(thread_count);

    for idx in 0..thread_count {
        let Some(path) = cursor.read_len_prefixed() else {
            return Vec::new();
        };
        let Some(original_path) = cursor.read_optional_len_prefixed() else {
            return Vec::new();
        };
        let Some(comment_count) = cursor.read_u32() else {
            return Vec::new();
        };

        by_path.entry(path).or_default().push(idx);

        if let Some(orig) = original_path {
            by_original_path.entry(orig).or_default().push(idx);
        }

        thread_counts.push(comment_count);
    }

    // 用时间戳数组复用去重标记，避免每个文件重复分配 HashSet。
    let mut seen_stamp = vec![0_usize; thread_count];
    let mut out = Vec::with_capacity(file_count);

    for (file_idx, (path, original_path)) in files.into_iter().enumerate() {
        let stamp = file_idx + 1;
        let mut total = 0_u32;

        if let Some(indices) = by_path.get(path) {
            for &idx in indices {
                if seen_stamp[idx] != stamp {
                    seen_stamp[idx] = stamp;
                    total = total.saturating_add(thread_counts[idx]);
                }
            }
        }

        if let Some(orig) = original_path {
            if let Some(indices) = by_path.get(orig) {
                for &idx in indices {
                    if seen_stamp[idx] != stamp {
                        seen_stamp[idx] = stamp;
                        total = total.saturating_add(thread_counts[idx]);
                    }
                }
            }

            if let Some(indices) = by_original_path.get(orig) {
                for &idx in indices {
                    if seen_stamp[idx] != stamp {
                        seen_stamp[idx] = stamp;
                        total = total.saturating_add(thread_counts[idx]);
                    }
                }
            }
        }

        out.push(total);
    }

    out
}

/// 紧凑小端二进制版单文件评审线程匹配：零大对象拷贝，仅返回命中目标文件的线程下标。
///
/// 输入布局：目标文件 `(path, optional original_path)` + `thread_count: u32` +
/// 每线程 `(path, optional original_path)`。
pub fn matching_thread_indices_packed(bytes: &[u8]) -> Vec<u32> {
    let mut cursor = BinaryCursor::new(bytes);

    let Some(file_path) = cursor.read_len_prefixed() else {
        return Vec::new();
    };
    let Some(file_original_path) = cursor.read_optional_len_prefixed() else {
        return Vec::new();
    };
    let Some(thread_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if thread_count > cursor.remaining() / 8 {
        return Vec::new();
    }

    let mut out = Vec::new();

    for idx in 0..thread_count {
        let Some(path) = cursor.read_len_prefixed() else {
            return Vec::new();
        };
        let Some(original_path) = cursor.read_optional_len_prefixed() else {
            return Vec::new();
        };

        let matched = path == file_path
            || file_original_path.is_some_and(|orig| original_path == Some(orig) || path == orig);

        if matched {
            out.push(idx as u32);
        }
    }

    out
}

/// 紧凑小端二进制版单文件评审线程补丁块锚定：零字符串拷贝，仅用行号范围与标志位规划线程归属下标。
///
/// 输入布局：`is_unified: u8` + `thread_count: u32` + 每线程 `(start_line: i32, end_line: i32, flags: u8)` +
/// `hunk_count: u32` + 每块 `(old_count: u32, [i32], new_count: u32, [i32])`。
/// 输出布局：`header_count: u32` + `[u32]` + `hunk_count: u32` + 每块 `(matched_count: u32, [u32])`。
pub fn anchor_thread_indices_packed(bytes: &[u8]) -> Vec<u8> {
    const FLAG_HAS_START: u8 = 1 << 0;
    const FLAG_HAS_END: u8 = 1 << 1;
    const FLAG_SIDE_RIGHT: u8 = 1 << 2;
    const FLAG_IS_FILE_LEVEL: u8 = 1 << 3;
    const FLAG_IS_OUTDATED: u8 = 1 << 4;

    let mut cursor = BinaryCursor::new(bytes);

    let Some(is_unified) = cursor.read_u8().map(|v| v != 0) else {
        return Vec::new();
    };
    let Some(thread_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if thread_count > cursor.remaining() / 9 {
        return Vec::new();
    }

    // 预解析每条线程可锚定的 `(low, high, is_right)`；不可锚定线程直接记为 `None`。
    let mut thread_ranges: Vec<Option<(i32, i32, bool)>> = Vec::with_capacity(thread_count);

    for _ in 0..thread_count {
        let Some(start_line) = cursor.read_i32() else {
            return Vec::new();
        };
        let Some(end_line) = cursor.read_i32() else {
            return Vec::new();
        };
        let Some(flags) = cursor.read_u8() else {
            return Vec::new();
        };

        let is_file_level = (flags & FLAG_IS_FILE_LEVEL) != 0;
        let is_outdated = (flags & FLAG_IS_OUTDATED) != 0;
        let has_end = (flags & FLAG_HAS_END) != 0;

        if is_file_level || is_outdated || !has_end {
            thread_ranges.push(None);
        } else {
            let has_start = (flags & FLAG_HAS_START) != 0;
            let start = if has_start { start_line } else { end_line };
            let is_right = (flags & FLAG_SIDE_RIGHT) != 0;
            thread_ranges.push(Some((start.min(end_line), start.max(end_line), is_right)));
        }
    }

    let Some(hunk_count) = cursor.read_u32().map(|v| v as usize) else {
        return Vec::new();
    };

    if !is_unified || hunk_count == 0 {
        let mut out = Vec::with_capacity(8 + thread_count * 4);
        out.extend_from_slice(&(thread_count as u32).to_le_bytes());

        for idx in 0..thread_count {
            out.extend_from_slice(&(idx as u32).to_le_bytes());
        }

        out.extend_from_slice(&0_u32.to_le_bytes());
        return out;
    }

    if hunk_count > cursor.remaining() / 8 {
        return Vec::new();
    }

    let mut matched_flags = vec![false; thread_count];
    let mut per_hunk: Vec<Vec<u32>> = Vec::with_capacity(hunk_count);
    let mut old_nums: Vec<i32> = Vec::new();
    let mut new_nums: Vec<i32> = Vec::new();

    for _ in 0..hunk_count {
        let Some(old_count) = cursor.read_u32().map(|v| v as usize) else {
            return Vec::new();
        };

        if old_count > cursor.remaining() / 4 {
            return Vec::new();
        }

        let Some(old_bytes) = cursor.read_bytes(old_count * 4) else {
            return Vec::new();
        };

        let Some(new_count) = cursor.read_u32().map(|v| v as usize) else {
            return Vec::new();
        };

        if new_count > cursor.remaining() / 4 {
            return Vec::new();
        }

        let Some(new_bytes) = cursor.read_bytes(new_count * 4) else {
            return Vec::new();
        };

        // 复用双侧行号缓冲区并同步求出最小 / 最大行号以做 O(1) 区间快筛。
        old_nums.clear();
        old_nums.reserve(old_count);
        let mut old_min = i32::MAX;
        let mut old_max = i32::MIN;

        for &chunk in old_bytes.as_chunks::<4>().0 {
            let n = i32::from_le_bytes(chunk);
            old_min = old_min.min(n);
            old_max = old_max.max(n);
            old_nums.push(n);
        }

        new_nums.clear();
        new_nums.reserve(new_count);
        let mut new_min = i32::MAX;
        let mut new_max = i32::MIN;

        for &chunk in new_bytes.as_chunks::<4>().0 {
            let n = i32::from_le_bytes(chunk);
            new_min = new_min.min(n);
            new_max = new_max.max(n);
            new_nums.push(n);
        }

        let mut hunk_matches = Vec::new();

        for (idx, range) in thread_ranges.iter().enumerate() {
            let Some((low, high, is_right)) = *range else {
                continue;
            };

            let (nums, min_val, max_val) = if is_right {
                (&new_nums, new_min, new_max)
            } else {
                (&old_nums, old_min, old_max)
            };

            if nums.is_empty() || high < min_val || low > max_val {
                continue;
            }

            if nums.iter().any(|&n| n >= low && n <= high) {
                hunk_matches.push(idx as u32);
                matched_flags[idx] = true;
            }
        }

        per_hunk.push(hunk_matches);
    }

    let header_indices: Vec<u32> = matched_flags
        .iter()
        .enumerate()
        .filter_map(|(idx, &matched)| (!matched).then_some(idx as u32))
        .collect();

    let total_hunk_matches: usize = per_hunk.iter().map(Vec::len).sum();
    let mut out =
        Vec::with_capacity(8 + (header_indices.len() + hunk_count + total_hunk_matches) * 4);

    out.extend_from_slice(&(header_indices.len() as u32).to_le_bytes());

    for idx in header_indices {
        out.extend_from_slice(&idx.to_le_bytes());
    }

    out.extend_from_slice(&(per_hunk.len() as u32).to_le_bytes());

    for hunk_matches in per_hunk {
        out.extend_from_slice(&(hunk_matches.len() as u32).to_le_bytes());

        for idx in hunk_matches {
            out.extend_from_slice(&idx.to_le_bytes());
        }
    }

    out
}
