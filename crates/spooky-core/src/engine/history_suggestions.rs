//! 历史与比较搜索补全缓存引擎、变更集内存过滤规则与紧凑提交字节缓冲。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

use crate::file_views::{FileContributor, RepositoryContributors, RepositoryFileViews};
use crate::git::{GitLocation, GitRunner};
use crate::history::commit::{
    HISTORY_RECORD_STRIDE, HistoryCommit, HistoryCommitIndex, encode_history_records,
    materialize_commit, materialize_history_commits, slice_span,
};
use crate::history::{CommitFileChange, HistoryPageRaw};
use crate::runtime::CancelToken;

use super::wire::{EngineRepositoryLocation, natural_cmp};

/// 历史搜索条件种类（对应 Swift `HistorySearchCondition.Kind`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistorySearchConditionKind {
    /// 按提交说明匹配。
    Message,

    /// 按作者姓名或邮箱匹配。
    Author,

    /// 按提交人姓名或邮箱匹配。
    Committer,

    /// 按仓库路径字面匹配。
    File,

    /// 按提交哈希前缀匹配。
    Hash,

    /// 按日历日期条件匹配。
    Date,

    /// 按输入起始日期匹配。
    SinceDate,

    /// 按输入截止日期匹配。
    UntilDate,
}

/// 提交变更文件搜索的范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryFileSearchKind {
    /// 完整末段文件名，含扩展名。
    FileName,

    /// 文件的父目录路径（含末尾 `'/'`）。
    Path,
}

impl HistoryFileSearchKind {
    /// 检查新旧路径是否满足当前变更集搜索范围。
    pub fn matches(&self, path: &str, original_path: Option<&str>, query: &str) -> bool {
        if query.is_empty() {
            return false;
        }

        let mut candidates = [Some(path), original_path].into_iter().flatten();

        match self {
            Self::FileName => candidates.any(|candidate| {
                let name = candidate.rsplit('/').next().unwrap_or(candidate);
                contains_case_and_diacritic_insensitive(name, query)
            }),

            Self::Path => candidates.any(|candidate| {
                let Some(separator) = candidate.rfind('/') else {
                    return false;
                };

                let parent = &candidate[..=separator];
                contains_case_insensitive(parent, query)
            }),
        }
    }
}

/// 按变更集内存搜索范围与文本筛选可见文件下标列表。
pub fn filter_commit_file_changes(
    changes: &[CommitFileChange],
    kind: Option<HistoryFileSearchKind>,
    text: &str,
) -> Vec<usize> {
    let Some(kind) = kind else {
        return (0..changes.len()).collect();
    };

    if text.is_empty() {
        return (0..changes.len()).collect();
    }

    changes
        .iter()
        .enumerate()
        .filter_map(|(index, change)| {
            kind.matches(&change.path, change.original_path.as_deref(), text)
                .then_some(index)
        })
        .collect()
}

/// 搜索框单条纯值补全建议。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributorSuggestionItem {
    /// 写进搜索框的文字，如 “姓名 <邮箱>”、汇总姓名或文件路径。
    pub text: String,

    /// 显示名称（姓名或文件路径）。
    pub name: String,

    /// 邮箱；汇总姓名的条目与文件路径条目为 `None`。
    pub email: Option<String>,

    /// 是否在行首显示头像。
    pub shows_avatar: bool,
}

/// 按 “姓名 <邮箱>” 做大小写与变音符号不敏感的子序列匹配，同名多邮箱时在该姓名首条命中前插入姓名汇总项。
pub fn match_contributors(
    query: &str,
    contributors: &[FileContributor],
) -> Vec<ContributorSuggestionItem> {
    let needle = fold_case_and_diacritics(query.trim());

    if needle.is_empty() {
        return Vec::new();
    }

    let mut email_counts: HashMap<&str, usize> = HashMap::new();

    for contributor in contributors {
        *email_counts.entry(contributor.name.as_str()).or_insert(0) += 1;
    }

    let mut named: HashSet<&str> = HashSet::new();
    let mut suggestions: Vec<ContributorSuggestionItem> = Vec::new();

    for contributor in contributors {
        let text = format!("{} <{}>", contributor.name, contributor.email);
        let folded = fold_case_and_diacritics(&text);

        if !is_subsequence(&needle, &folded) {
            continue;
        }

        // 同名存在多条邮箱时，在其首条命中项之前插入仅写姓名的汇总项。
        if email_counts
            .get(contributor.name.as_str())
            .copied()
            .unwrap_or(0)
            > 1
            && named.insert(contributor.name.as_str())
        {
            suggestions.push(ContributorSuggestionItem {
                text: contributor.name.clone(),
                name: contributor.name.clone(),
                email: None,
                shows_avatar: true,
            });
        }

        suggestions.push(ContributorSuggestionItem {
            text,
            name: contributor.name.clone(),
            email: Some(contributor.email.clone()),
            shows_avatar: true,
        });
    }

    suggestions
}

/// 文件路径补全匹配：按 4 档命中优先级排序、同档按字符数与自然序升序，并截断至 `limit` 条。
pub fn match_files(query: &str, paths: &[String], limit: usize) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }

    let needle = query.to_lowercase();
    let mut ranked: Vec<(u8, usize, &str)> = Vec::new();

    for path in paths {
        let lowered = path.to_lowercase();
        let name = lowered
            .rsplit('/')
            .find(|segment| !segment.is_empty())
            .unwrap_or(&lowered);

        let rank = if !needle.is_empty() && name.contains(&needle) {
            0
        } else if is_subsequence(&needle, name) {
            1
        } else if !needle.is_empty() && lowered.contains(&needle) {
            2
        } else if is_subsequence(&needle, &lowered) {
            3
        } else {
            continue;
        };

        ranked.push((rank, path.chars().count(), path.as_str()));
    }

    ranked.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| natural_cmp(left.2, right.2))
    });

    ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, path)| path.to_owned())
        .collect()
}

/// 连续字节缓冲区中的紧凑已加载提交存储，避免跨模块与跨 FFI 逐字段分配大数组。
#[derive(Debug, Clone, Default)]
pub struct CompactHistoryStore {
    /// 经 NUL 分隔的连续原始提交字节。
    raw_bytes: Vec<u8>,

    /// 每条提交在 `raw_bytes` 中的偏移与结束位置索引。
    indices: Vec<HistoryCommitIndex>,

    /// 提交完整哈希到首次出现下标的 O(1) 查找表。
    id_to_index: HashMap<String, usize>,
}

impl CompactHistoryStore {
    /// 创建空的紧凑提交存储。
    pub fn new() -> Self {
        Self::default()
    }

    /// 清空全部已缓存的提交字节与索引。
    pub fn clear(&mut self) {
        self.raw_bytes.clear();
        self.indices.clear();
        self.id_to_index.clear();
    }

    /// 返回当前已缓存的提交总条数。
    pub fn len(&self) -> usize {
        self.indices.len()
    }

    /// 返回缓存是否为空。
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// 返回连续原始提交字节缓冲区切片。
    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_bytes
    }

    /// 判断缓存中是否包含指定完整哈希的提交。
    pub fn contains_id(&self, id: &str) -> bool {
        self.id_to_index.contains_key(id)
    }

    /// 返回指定下标处提交的完整哈希切片。
    pub fn id_at(&self, index: usize) -> Option<&str> {
        let entry = self.indices.get(index)?;
        std::str::from_utf8(slice_span(&self.raw_bytes, entry.id)).ok()
    }

    /// 直接从连续原始字节切片解析指定下标提交的父提交哈希迭代器，避免多余分配。
    pub fn parents_at(&self, index: usize) -> impl Iterator<Item = &str> {
        let slice = self
            .indices
            .get(index)
            .and_then(|entry| std::str::from_utf8(slice_span(&self.raw_bytes, entry.parents)).ok())
            .unwrap_or("");

        slice.split(' ').filter(|part| !part.is_empty())
    }

    /// 物化指定下标处的单条提交记录。
    pub fn commit_at(&self, index: usize) -> Option<HistoryCommit> {
        self.indices
            .get(index)
            .map(|entry| materialize_commit(&self.raw_bytes, entry))
    }

    /// 查找指定完整哈希在当前缓存中的首次出现下标。
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.id_to_index.get(id).copied()
    }

    /// 用单页原始数据整体替换现有缓存。
    pub fn replace_raw(&mut self, page: HistoryPageRaw) {
        self.clear();
        self.append_raw(page);
    }

    /// 将一页原始字节与 80 字节定长描述符表追加到缓冲区末尾。
    pub fn append_raw(&mut self, page: HistoryPageRaw) {
        if page.records.is_empty() || !page.records.len().is_multiple_of(HISTORY_RECORD_STRIDE) {
            return;
        }

        let count = page.records.len() / HISTORY_RECORD_STRIDE;
        let base_byte = self.raw_bytes.len();
        let Ok(base_offset) = u32::try_from(base_byte) else {
            return;
        };

        if base_byte.saturating_add(page.raw_bytes.len()) > u32::MAX as usize {
            return;
        }

        self.indices.reserve(count);

        for i in 0..count {
            let mut index = decode_record_le(&page.records[i * HISTORY_RECORD_STRIDE..], 0);

            let next_start = if i + 1 < count {
                let next = decode_record_le(&page.records[(i + 1) * HISTORY_RECORD_STRIDE..], 0);
                next.id.0 as usize
            } else {
                page.raw_bytes.len()
            };

            let id_start = index.id.0 as usize;
            let id_end = id_start.saturating_add(index.id.1 as usize);

            if id_end <= page.raw_bytes.len() {
                let id = String::from_utf8_lossy(&page.raw_bytes[id_start..id_end]).into_owned();
                let target_idx = self.indices.len();
                self.id_to_index.entry(id).or_insert(target_idx);
            }

            index.id.0 += base_offset;
            index.tree.0 += base_offset;
            index.parents.0 += base_offset;
            index.author.0 += base_offset;
            index.author_email.0 += base_offset;
            index.committer.0 += base_offset;
            index.committer_email.0 += base_offset;
            index.message.0 += base_offset;
            index.record_end = base_byte + next_start;

            self.indices.push(index);
        }

        self.raw_bytes.extend_from_slice(&page.raw_bytes);
    }

    /// 按需切片 `[offset..min(offset + limit, len)]`，重定位字节偏移并输出紧凑 `HistoryPageRaw`。
    pub fn slice_raw(&self, offset: usize, limit: usize, has_more: bool) -> HistoryPageRaw {
        let total = self.indices.len();

        if offset >= total || limit == 0 {
            return HistoryPageRaw {
                raw_bytes: Vec::new(),
                records: Vec::new(),
                has_more,
            };
        }

        let end_idx = offset.saturating_add(limit).min(total);

        let start_byte = if offset == 0 {
            0
        } else {
            self.indices[offset - 1].record_end
        };

        let end_byte = self.indices[end_idx - 1].record_end;
        let raw_bytes = self.raw_bytes[start_byte..end_byte].to_vec();
        let delta = start_byte as u32;

        let rebased: Vec<HistoryCommitIndex> = self.indices[offset..end_idx]
            .iter()
            .map(|entry| HistoryCommitIndex {
                id: (entry.id.0 - delta, entry.id.1),
                tree: (entry.tree.0 - delta, entry.tree.1),
                parents: (entry.parents.0 - delta, entry.parents.1),
                author: (entry.author.0 - delta, entry.author.1),
                author_email: (entry.author_email.0 - delta, entry.author_email.1),
                author_timestamp: entry.author_timestamp,
                committer: (entry.committer.0 - delta, entry.committer.1),
                committer_email: (entry.committer_email.0 - delta, entry.committer_email.1),
                commit_timestamp: entry.commit_timestamp,
                message: (entry.message.0 - delta, entry.message.1),
                record_end: entry.record_end - start_byte,
            })
            .collect();

        HistoryPageRaw {
            raw_bytes,
            records: encode_history_records(&rebased),
            has_more,
        }
    }

    /// 物化当前全部已缓存提交，仅供无头核心单元测试验证内容。
    pub fn materialize_all(&self) -> Vec<HistoryCommit> {
        materialize_history_commits(&self.raw_bytes, &self.indices)
    }
}

/// 单个异步补全缓存槽：使用 `watch` 通道让并发请求零丢失地等待同一次后台读取完成。
struct SuggestionSlot<T> {
    /// 槽位递增代次，防止旧请求覆盖新作用域结果。
    generation: u64,

    /// 本次读取的取消令牌。
    cancel: Arc<CancelToken>,

    /// 结果通知发送端（`None` 表示读取中，`Some(Some(v))` 表示成功，`Some(None)` 表示失败或已取消）。
    tx: watch::Sender<Option<Option<T>>>,

    /// 结果等待接收端。
    rx: watch::Receiver<Option<Option<T>>>,
}

impl<T> SuggestionSlot<T> {
    /// 触发取消并通知所有等待者以空结果唤醒退出。
    fn abort(&self) {
        self.cancel.cancel();
        let _ = self.tx.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }

            *current = Some(None);
            true
        });
    }
}

/// `HistorySearchSuggestionsEngine` 受互斥锁保护的内部缓存状态。
#[derive(Default)]
struct SuggestionsInner {
    /// 当前绑定的仓库位置与 `HEAD` 哈希作用域。
    scope: Option<(EngineRepositoryLocation, String)>,

    /// 全局递增槽位代次。
    next_generation: u64,

    /// 作者与提交人缓存槽。
    contributors: Option<SuggestionSlot<RepositoryContributors>>,

    /// `HEAD` 树中非子模块文件路径缓存槽。
    files: Option<SuggestionSlot<Vec<String>>>,
}

/// 历史与文件历史搜索的补全数据引擎：同一仓库与 `HEAD` 下贡献者与文件清单各只读一次，失败结果不保留缓存。
pub struct HistorySearchSuggestionsEngine {
    /// 受互斥锁保护的作用域与双异步缓存槽。
    inner: Mutex<SuggestionsInner>,
}

impl Default for HistorySearchSuggestionsEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl HistorySearchSuggestionsEngine {
    /// 文件建议列表的最大保留条数。
    pub const FILE_SUGGESTION_LIMIT: usize = 100;

    /// 创建历史搜索补全引擎。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SuggestionsInner::default()),
        }
    }

    /// 预读取当前仓库与 `HEAD` 的作者及提交人列表；作用域相同时沿用既有读取或缓存。
    pub fn prepare_contributors(self: &Arc<Self>, runner: &GitRunner, head: &str) {
        let _ = self.ensure_contributors_slot(runner, head);
    }

    /// 会话刷新或切仓更新 `HEAD`：`head` 为 `None` 时立即取消读取并清空缓存，否则预读取贡献者。
    pub fn update_head(self: &Arc<Self>, runner: Option<&GitRunner>, head: Option<&str>) {
        let (Some(runner), Some(head)) = (runner, head) else {
            self.close();
            return;
        };

        self.prepare_contributors(runner, head);
    }

    /// 读取或等待当前 `(runner, head)` 下的贡献者；失败时返回空列表且不缓存失败结果。
    pub async fn contributors(
        self: &Arc<Self>,
        runner: &GitRunner,
        head: &str,
    ) -> RepositoryContributors {
        self.contributors_with_cancel(runner, head, &CancelToken::new())
            .await
    }

    /// 仅在首次请求文件建议时按 `(runner, head)` 读取非子模块路径列表；失败时返回空列表且不缓存失败结果。
    pub async fn files(self: &Arc<Self>, runner: &GitRunner, head: &str) -> Vec<String> {
        self.files_with_cancel(runner, head, &CancelToken::new())
            .await
    }

    /// 按搜索条件种类与输入给出补全建议；当外层调用令牌取消时立即结束等待而不中止共享后台缓存读取。
    pub async fn suggestions(
        self: &Arc<Self>,
        kind: HistorySearchConditionKind,
        query: &str,
        runner: &GitRunner,
        head: &str,
        outer_cancel: &CancelToken,
    ) -> Vec<ContributorSuggestionItem> {
        let trimmed = query.trim();

        if trimmed.is_empty() {
            return Vec::new();
        }

        match kind {
            HistorySearchConditionKind::Author => {
                let people = self
                    .contributors_with_cancel(runner, head, outer_cancel)
                    .await;
                match_contributors(trimmed, &people.authors)
            }

            HistorySearchConditionKind::Committer => {
                let people = self
                    .contributors_with_cancel(runner, head, outer_cancel)
                    .await;
                match_contributors(trimmed, &people.committers)
            }

            HistorySearchConditionKind::File => {
                let paths = self.files_with_cancel(runner, head, outer_cancel).await;
                match_files(trimmed, &paths, Self::FILE_SUGGESTION_LIMIT)
                    .into_iter()
                    .map(|path| ContributorSuggestionItem {
                        text: path.clone(),
                        name: path,
                        email: None,
                        shows_avatar: false,
                    })
                    .collect()
            }

            HistorySearchConditionKind::Message
            | HistorySearchConditionKind::Hash
            | HistorySearchConditionKind::Date
            | HistorySearchConditionKind::SinceDate
            | HistorySearchConditionKind::UntilDate => Vec::new(),
        }
    }

    /// 取消全部正在进行的后台补全读取并清空缓存与作用域。
    pub fn close(&self) {
        let mut guard = self.inner.lock().expect("suggestions engine lock poisoned");
        guard.scope = None;

        if let Some(slot) = guard.contributors.take() {
            slot.abort();
        }

        if let Some(slot) = guard.files.take() {
            slot.abort();
        }
    }

    /// 仅用于测试：检查当前是否已创建文件列表缓存槽位。
    #[cfg(test)]
    pub(super) fn has_files_slot(&self) -> bool {
        self.inner
            .lock()
            .expect("suggestions engine lock poisoned")
            .files
            .is_some()
    }

    /// 仅用于测试：取出当前贡献者与文件清单缓存槽位的取消令牌。
    #[cfg(test)]
    pub(super) fn slot_cancel_tokens(
        &self,
    ) -> (Option<Arc<CancelToken>>, Option<Arc<CancelToken>>) {
        let guard = self.inner.lock().expect("suggestions engine lock poisoned");
        (
            guard
                .contributors
                .as_ref()
                .map(|slot| Arc::clone(&slot.cancel)),
            guard.files.as_ref().map(|slot| Arc::clone(&slot.cancel)),
        )
    }

    /// 带外层取消的贡献者读取。
    async fn contributors_with_cancel(
        self: &Arc<Self>,
        runner: &GitRunner,
        head: &str,
        outer_cancel: &CancelToken,
    ) -> RepositoryContributors {
        let mut rx = self.ensure_contributors_slot(runner, head);

        tokio::select! {
            _ = outer_cancel.cancelled() => RepositoryContributors::default(),
            ready = rx.wait_for(|value| value.is_some()) => {
                match ready {
                    Ok(guard) => guard.as_ref().and_then(|inner| inner.clone()).unwrap_or_default(),
                    Err(_) => RepositoryContributors::default(),
                }
            }
        }
    }

    /// 带外层取消的文件列表读取。
    async fn files_with_cancel(
        self: &Arc<Self>,
        runner: &GitRunner,
        head: &str,
        outer_cancel: &CancelToken,
    ) -> Vec<String> {
        let mut rx = self.ensure_files_slot(runner, head);

        tokio::select! {
            _ = outer_cancel.cancelled() => Vec::new(),
            ready = rx.wait_for(|value| value.is_some()) => {
                match ready {
                    Ok(guard) => guard.as_ref().and_then(|inner| inner.clone()).unwrap_or_default(),
                    Err(_) => Vec::new(),
                }
            }
        }
    }

    /// 确保当前作用域下的贡献者槽位已存在；若作用域变更则先取消旧槽位与文件槽位，再后台非交互启动一次读取。
    fn ensure_contributors_slot(
        self: &Arc<Self>,
        runner: &GitRunner,
        head: &str,
    ) -> watch::Receiver<Option<Option<RepositoryContributors>>> {
        let scope = (location_from_git(runner.location()), head.to_owned());

        let (rx, generation, cancel) = {
            let mut guard = self.inner.lock().expect("suggestions engine lock poisoned");

            if guard.scope.as_ref() != Some(&scope) {
                if let Some(old) = guard.contributors.take() {
                    old.abort();
                }

                if let Some(old) = guard.files.take() {
                    old.abort();
                }

                guard.scope = Some(scope.clone());
            } else if let Some(existing) = &guard.contributors {
                return existing.rx.clone();
            }

            guard.next_generation = guard.next_generation.saturating_add(1);
            let generation = guard.next_generation;
            let cancel = Arc::new(CancelToken::new());
            let (tx, rx) = watch::channel(None);

            guard.contributors = Some(SuggestionSlot {
                generation,
                cancel: Arc::clone(&cancel),
                tx,
                rx: rx.clone(),
            });

            (rx, generation, cancel)
        };

        let engine = Arc::clone(self);
        let bg_runner = runner.allowing_interaction(false);
        let target_head = head.to_owned();

        crate::runtime::spawn(async move {
            let result = RepositoryFileViews::new(bg_runner)
                .contributors_at(&target_head, (*cancel).clone())
                .await;

            let mut guard = engine
                .inner
                .lock()
                .expect("suggestions engine lock poisoned");

            let matches_slot = guard.scope.as_ref() == Some(&scope)
                && guard
                    .contributors
                    .as_ref()
                    .is_some_and(|slot| slot.generation == generation);

            if !matches_slot {
                return;
            }

            match result {
                Ok(people) if !cancel.is_cancelled() => {
                    if let Some(slot) = &guard.contributors {
                        let _ = slot.tx.send(Some(Some(people)));
                    }
                }

                _ => {
                    if let Some(slot) = guard.contributors.take() {
                        let _ = slot.tx.send(Some(None));
                    }
                }
            }
        });

        rx
    }

    /// 确保当前作用域下的文件清单槽位已存在；作用域变更时先取消旧槽位与贡献者槽位。
    fn ensure_files_slot(
        self: &Arc<Self>,
        runner: &GitRunner,
        head: &str,
    ) -> watch::Receiver<Option<Option<Vec<String>>>> {
        let scope = (location_from_git(runner.location()), head.to_owned());

        let (rx, generation, cancel) = {
            let mut guard = self.inner.lock().expect("suggestions engine lock poisoned");

            if guard.scope.as_ref() != Some(&scope) {
                if let Some(old) = guard.contributors.take() {
                    old.abort();
                }

                if let Some(old) = guard.files.take() {
                    old.abort();
                }

                guard.scope = Some(scope.clone());
            } else if let Some(existing) = &guard.files {
                return existing.rx.clone();
            }

            guard.next_generation = guard.next_generation.saturating_add(1);
            let generation = guard.next_generation;
            let cancel = Arc::new(CancelToken::new());
            let (tx, rx) = watch::channel(None);

            guard.files = Some(SuggestionSlot {
                generation,
                cancel: Arc::clone(&cancel),
                tx,
                rx: rx.clone(),
            });

            (rx, generation, cancel)
        };

        let engine = Arc::clone(self);
        let bg_runner = runner.allowing_interaction(false);
        let target_head = head.to_owned();

        crate::runtime::spawn(async move {
            let result = RepositoryFileViews::new(bg_runner)
                .files(&target_head, (*cancel).clone())
                .await;

            let mut guard = engine
                .inner
                .lock()
                .expect("suggestions engine lock poisoned");

            let matches_slot = guard.scope.as_ref() == Some(&scope)
                && guard
                    .files
                    .as_ref()
                    .is_some_and(|slot| slot.generation == generation);

            if !matches_slot {
                return;
            }

            match result {
                Ok(entries) if !cancel.is_cancelled() => {
                    let paths: Vec<String> = entries
                        .into_iter()
                        .filter(|entry| !entry.is_submodule())
                        .map(|entry| entry.path)
                        .collect();

                    if let Some(slot) = &guard.files {
                        let _ = slot.tx.send(Some(Some(paths)));
                    }
                }

                _ => {
                    if let Some(slot) = guard.files.take() {
                        let _ = slot.tx.send(Some(None));
                    }
                }
            }
        });

        rx
    }
}

/// 将 `GitLocation` 转为引擎层的 `EngineRepositoryLocation`。
pub(crate) fn location_from_git(location: &GitLocation) -> EngineRepositoryLocation {
    match location {
        GitLocation::Local { path } => EngineRepositoryLocation::Local { path: path.clone() },
        GitLocation::Remote { host, path } => EngineRepositoryLocation::Remote {
            host: host.clone(),
            path: path.clone(),
        },
    }
}

/// 并发协同等待未来完成：外层令牌取消时同步触发内层令牌取消，并等待内层 Future 清理完子进程后再返回。
pub(crate) async fn await_with_outer_cancel<T, Fut>(
    outer: &CancelToken,
    inner: &CancelToken,
    fut: Fut,
) -> T
where
    Fut: std::future::Future<Output = T>,
{
    tokio::pin!(fut);

    tokio::select! {
        result = &mut fut => result,
        _ = outer.cancelled() => {
            inner.cancel();
            fut.await
        }
    }
}

/// 从 80 字节小端序平面记录解码单个 `HistoryCommitIndex`。
fn decode_record_le(bytes: &[u8], record_end: usize) -> HistoryCommitIndex {
    HistoryCommitIndex {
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
        record_end,
    }
}

/// 从 8 字节小端序切片解码 `(u32, u32)` 偏移与长度。
fn read_span_le(bytes: &[u8]) -> (u32, u32) {
    let offset = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    (offset, len)
}

/// 从 8 字节小端序切片解码 `i64` 时间戳。
fn read_i64_le(bytes: &[u8]) -> i64 {
    i64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

/// 大小写与变音符号不敏感包含判断（纯 ASCII 走零分配快路径）。
pub(crate) fn contains_case_and_diacritic_insensitive(haystack: &str, needle: &str) -> bool {
    if haystack.is_ascii() && needle.is_ascii() {
        return contains_ascii_case_insensitive(haystack.as_bytes(), needle.as_bytes());
    }

    let folded_needle = fold_case_and_diacritics(needle);

    if folded_needle.is_empty() {
        return false;
    }

    fold_case_and_diacritics(haystack).contains(&folded_needle)
}

/// 仅忽略大小写的包含判断（纯 ASCII 走零分配快路径）。
fn contains_case_insensitive(haystack: &str, needle: &str) -> bool {
    if haystack.is_ascii() && needle.is_ascii() {
        return contains_ascii_case_insensitive(haystack.as_bytes(), needle.as_bytes());
    }

    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// 零分配 ASCII 大小写不敏感子串匹配。
fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return false;
    }

    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// 折叠大小写与组合变音符号：纯 ASCII 直接转小写，含非 ASCII 时按 NFD 剥离非间距组合标记后转小写。
fn fold_case_and_diacritics(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }

    let mut folded = String::with_capacity(text.len());

    for ch in text.nfd() {
        if get_general_category(ch) == GeneralCategory::NonspacingMark {
            continue;
        }

        for lower in ch.to_lowercase() {
            folded.push(lower);
        }
    }

    folded
}

/// 判断 `needle` 的全部字符是否按顺序出现在 `haystack` 中。
fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut remaining = needle.chars();
    let Some(mut expected) = remaining.next() else {
        return true;
    };

    for ch in haystack.chars() {
        if ch == expected {
            match remaining.next() {
                Some(next) => expected = next,
                None => return true,
            }
        }
    }

    false
}
