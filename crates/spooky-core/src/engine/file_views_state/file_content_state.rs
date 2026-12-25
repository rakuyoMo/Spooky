//! 文件原文、逐行 Blame 追溯与贡献者统计加载的无头状态机。

use std::sync::{Arc, Mutex};

use crate::file_views::{BlameGroup, FileBlame, FileContributor, RepositoryFileViews};
use crate::git::GitRunner;
use crate::history::HistoryError;
use crate::runtime::CancelToken;

use super::models::{
    CompactDisplayLines, FileContentEventSink, FileContentLoadDecision, FileContentLoadTicket,
    FileContentLoadedOutcome, FileContentMode, FileContentStateSnapshot, FileRevisionContent,
    run_with_cancel,
};

/// `FileContentStateEngine` 受互斥锁保护的内部状态。
struct FileContentInner {
    /// 当前查看的文件路径（树中存储的形式）；未打开时为 `None`。
    path: Option<String>,

    /// 用户显式选定的版本完整哈希；`None` 表示跟随 `HEAD`。
    revision: Option<String>,

    /// 当前仓库 `HEAD` 完整哈希；空仓库时为 `None`。
    head: Option<String>,

    /// 显示原文还是逐行追溯。
    mode: FileContentMode,

    /// 已加载的文件原文与紧凑行缓冲。
    content: Option<FileRevisionContent>,

    /// 已加载的逐行追溯结果（仅 `Blame` 模式）。
    blame: Option<FileBlame>,

    /// 经显示换行规则处理后的逐行追溯紧凑行缓冲。
    blame_lines: CompactDisplayLines,

    /// 修改过该文件的作者列表，读取完成前为 `None`。
    contributors: Option<Vec<FileContributor>>,

    /// 是否正在读取。
    is_loading: bool,

    /// 最近一次读取是否失败。
    has_failure: bool,

    /// 单击 Blame 注释后一起高亮的提交哈希。
    highlighted_commit: Option<String>,

    /// 换文件、换版本或关闭时递增的代数。
    generation: u64,

    /// 当前进行中读取的取消令牌。
    active_cancel: Option<Arc<CancelToken>>,

    /// 单调递增的状态修订号。
    revision_counter: u64,
}

impl FileContentInner {
    /// 创建空初始状态。
    fn new() -> Self {
        Self {
            path: None,
            revision: None,
            head: None,
            mode: FileContentMode::Raw,
            content: None,
            blame: None,
            blame_lines: CompactDisplayLines::default(),
            contributors: None,
            is_loading: false,
            has_failure: false,
            highlighted_commit: None,
            generation: 0,
            active_cancel: None,
            revision_counter: 0,
        }
    }

    /// 实际读取的提交哈希：显式选定版本优先，否则跟随 `HEAD`。
    fn resolved_revision(&self) -> Option<&str> {
        self.revision.as_deref().or(self.head.as_deref())
    }
}

/// 文件原文与 Blame 加载协调无头状态机。
pub struct FileContentStateEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<FileContentInner>,

    /// 可选轻量标量状态变更回调。
    event_sink: Option<FileContentEventSink>,
}

impl Default for FileContentStateEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl FileContentStateEngine {
    /// 创建独立的文件内容无头状态机。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(FileContentInner::new()),
            event_sink: None,
        }
    }

    /// 创建附带轻量标量事件回调的文件内容无头状态机。
    pub fn with_event_sink(event_sink: FileContentEventSink) -> Self {
        Self {
            inner: Mutex::new(FileContentInner::new()),
            event_sink: Some(event_sink),
        }
    }

    /// 返回当前实际解析出的提交哈希（`revision.or(head)`）。
    pub fn resolved_revision(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("file content engine lock poisoned")
            .resolved_revision()
            .map(str::to_owned)
    }

    /// 返回已加载的文件原文拷贝（若有）。
    pub fn content(&self) -> Option<FileRevisionContent> {
        self.inner
            .lock()
            .expect("file content engine lock poisoned")
            .content
            .clone()
    }

    /// 返回已加载的 Blame 结果拷贝（若有）。
    pub fn blame(&self) -> Option<FileBlame> {
        self.inner
            .lock()
            .expect("file content engine lock poisoned")
            .blame
            .clone()
    }

    /// 按需分页切片读取原文紧凑显示行缓冲区。
    pub fn content_lines_slice(&self, offset: usize, limit: usize) -> CompactDisplayLines {
        let guard = self
            .inner
            .lock()
            .expect("file content engine lock poisoned");

        guard
            .content
            .as_ref()
            .map(|content| content.lines.slice(offset, limit))
            .unwrap_or_default()
    }

    /// 按需分页切片读取 Blame 紧凑显示行缓冲区。
    pub fn blame_lines_slice(&self, offset: usize, limit: usize) -> CompactDisplayLines {
        let guard = self
            .inner
            .lock()
            .expect("file content engine lock poisoned");
        guard.blame_lines.slice(offset, limit)
    }

    /// 按需分页切片读取 Blame 分组列表。
    pub fn blame_groups_slice(&self, offset: usize, limit: usize) -> Vec<BlameGroup> {
        let guard = self
            .inner
            .lock()
            .expect("file content engine lock poisoned");

        let Some(blame) = &guard.blame else {
            return Vec::new();
        };

        let total = blame.groups.len();

        if offset >= total || limit == 0 {
            return Vec::new();
        }

        let end = offset.saturating_add(limit).min(total);
        blame.groups[offset..end].to_vec()
    }

    /// 返回文件内容状态的只读标量与轻量集合快照。
    pub fn snapshot(&self) -> FileContentStateSnapshot {
        let guard = self
            .inner
            .lock()
            .expect("file content engine lock poisoned");

        FileContentStateSnapshot {
            generation: guard.generation,
            revision_counter: guard.revision_counter,
            path: guard.path.clone(),
            revision: guard.revision.clone(),
            head: guard.head.clone(),
            resolved_revision: guard.resolved_revision().map(str::to_owned),
            mode: guard.mode,
            is_loading: guard.is_loading,
            has_failure: guard.has_failure,
            highlighted_commit: guard.highlighted_commit.clone(),
            contributors: guard.contributors.clone(),
            has_content: guard.content.is_some(),
            blame_group_count: guard.blame.as_ref().map_or(0, |b| b.groups.len()),
            blame_line_count: guard.blame_lines.len(),
        }
    }

    /// 打开一个文件的某个版本，重置旧状态并触发一次加载决策。
    pub fn open(
        &self,
        path: &str,
        revision: Option<&str>,
        mode: FileContentMode,
        head: Option<&str>,
    ) -> FileContentLoadDecision {
        let (old_cancel, decision, revision_counter) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file content engine lock poisoned");
            let mut cancels = Vec::new();

            if let Some(cancel) = close_locked(&mut guard) {
                cancels.push(cancel);
            }

            guard.head = head.map(str::to_owned);
            guard.revision = revision.map(str::to_owned);
            guard.mode = mode;
            guard.path = Some(path.to_owned());

            let (load_cancel, decision, revision_counter) = begin_load_locked(&mut guard, true);

            if let Some(cancel) = load_cancel {
                cancels.push(cancel);
            }

            (cancels, decision, revision_counter)
        };

        for cancel in old_cancel {
            cancel.cancel();
        }

        self.emit(revision_counter);
        decision
    }

    /// 切换显式选定版本；`None` 表示回到跟随 `HEAD`。
    pub fn select_revision(
        &self,
        revision: Option<&str>,
        records: bool,
    ) -> Option<FileContentLoadDecision> {
        let (old_cancel, decision, revision_counter) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file content engine lock poisoned");

            if guard.revision.as_deref() == revision {
                return None;
            }

            guard.revision = revision.map(str::to_owned);
            begin_load_locked(&mut guard, records)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(revision_counter);
        Some(decision)
    }

    /// 切换到同一版本下的另一个文件。
    pub fn select_path(&self, path: &str, records: bool) -> Option<FileContentLoadDecision> {
        let (old_cancel, decision, revision_counter) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file content engine lock poisoned");

            if guard.path.as_deref() == Some(path) {
                return None;
            }

            guard.path = Some(path.to_owned());
            begin_load_locked(&mut guard, records)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(revision_counter);
        Some(decision)
    }

    /// 切换 `Raw` / `Blame` 显示模式。
    pub fn set_mode(
        &self,
        mode: FileContentMode,
        records: bool,
    ) -> Option<FileContentLoadDecision> {
        let (old_cancel, decision, revision_counter) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file content engine lock poisoned");

            if guard.mode == mode {
                return None;
            }

            guard.mode = mode;
            begin_load_locked(&mut guard, records)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(revision_counter);
        Some(decision)
    }

    /// 设置或清除高亮的提交哈希。
    pub fn set_highlighted_commit(&self, commit: Option<String>) {
        let mut guard = self
            .inner
            .lock()
            .expect("file content engine lock poisoned");
        guard.highlighted_commit = commit;
    }

    /// 刷新后的 `HEAD` 变化时更新 `head`，仅在跟随 `HEAD`（`revision.is_none()`）时触发重读。
    pub fn update_head(
        &self,
        head: Option<&str>,
        records: bool,
    ) -> Option<FileContentLoadDecision> {
        let (old_cancel, decision, revision_counter) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file content engine lock poisoned");

            if guard.path.is_none() || guard.head.as_deref() == head {
                return None;
            }

            guard.head = head.map(str::to_owned);

            if guard.revision.is_some() {
                guard.revision_counter = guard.revision_counter.saturating_add(1);
                return finish_without_reload(guard.revision_counter, self);
            }

            begin_load_locked(&mut guard, records)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(revision_counter);
        Some(decision)
    }

    /// 开始一次新的内容、贡献者与 Blame 加载（保留现有 `contributors` 直至新结果到达）。
    pub fn begin_load(&self, records: bool) -> FileContentLoadDecision {
        let (old_cancel, decision, revision_counter) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file content engine lock poisoned");
            begin_load_locked(&mut guard, records)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(revision_counter);
        decision
    }

    /// 异步读取文件原文与规范化路径。
    pub async fn execute_load_content(
        &self,
        runner: &GitRunner,
        ticket: &FileContentLoadTicket,
        outer_cancel: &CancelToken,
    ) -> Result<FileRevisionContent, HistoryError> {
        let views = RepositoryFileViews::new(runner.clone());

        run_with_cancel(
            outer_cancel,
            &ticket.cancel,
            FileRevisionContent::load(&ticket.path, &ticket.revision, &views, &ticket.cancel),
        )
        .await
        .map_err(Into::into)
    }

    /// 异步读取修改过指定规范化路径的贡献者列表。
    pub async fn execute_load_contributors(
        &self,
        runner: &GitRunner,
        ticket: &FileContentLoadTicket,
        resolved_path: &str,
        outer_cancel: &CancelToken,
    ) -> Result<Vec<FileContributor>, HistoryError> {
        let views = RepositoryFileViews::new(runner.clone());

        run_with_cancel(
            outer_cancel,
            &ticket.cancel,
            views.contributors_of_path(resolved_path, &ticket.revision, (*ticket.cancel).clone()),
        )
        .await
        .map_err(Into::into)
    }

    /// 异步读取指定规范化路径的逐行 Blame 追溯。
    pub async fn execute_load_blame(
        &self,
        runner: &GitRunner,
        ticket: &FileContentLoadTicket,
        resolved_path: &str,
        outer_cancel: &CancelToken,
    ) -> Result<FileBlame, HistoryError> {
        let views = RepositoryFileViews::new(runner.clone());

        run_with_cancel(
            outer_cancel,
            &ticket.cancel,
            views.blame(resolved_path, &ticket.revision, (*ticket.cancel).clone()),
        )
        .await
        .map_err(Into::into)
    }

    /// 在代次有效时写入读取到的原文、Blame 与贡献者结果，并将 Blame 行打包为紧凑缓冲。
    pub fn apply_loaded(
        &self,
        ticket: &FileContentLoadTicket,
        content: FileRevisionContent,
        blame: Option<FileBlame>,
        contributors: Vec<FileContributor>,
    ) -> Option<FileContentLoadedOutcome> {
        let (outcome, revision_counter) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file content engine lock poisoned");

            if guard
                .active_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.active_cancel = None;
            }

            if guard.generation != ticket.generation || ticket.cancel.is_cancelled() {
                return None;
            }

            let blame_lines = blame
                .as_ref()
                .map(|value| CompactDisplayLines::from_strings(&value.lines))
                .unwrap_or_default();

            let normalized_path = content.path.clone();
            guard.path = Some(normalized_path.clone());
            guard.content = Some(content.clone());
            guard.blame = blame.clone();
            guard.blame_lines = blame_lines.clone();
            guard.contributors = Some(contributors.clone());
            guard.is_loading = false;
            guard.has_failure = false;
            guard.revision_counter = guard.revision_counter.saturating_add(1);

            let outcome = FileContentLoadedOutcome {
                path: normalized_path,
                content,
                blame,
                blame_lines,
                contributors,
            };

            (outcome, guard.revision_counter)
        };

        self.emit(revision_counter);
        Some(outcome)
    }

    /// 读取失败时在代次有效的前提下清除加载标记并记录失败状态；若已取消仅复位 `is_loading` 并返回 `false`。
    pub fn fail_load(&self, ticket: &FileContentLoadTicket) -> bool {
        let revision_counter = {
            let mut guard = self
                .inner
                .lock()
                .expect("file content engine lock poisoned");

            if guard
                .active_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &ticket.cancel))
            {
                guard.active_cancel = None;
            }

            if guard.generation != ticket.generation {
                return false;
            }

            guard.is_loading = false;

            if ticket.cancel.is_cancelled() {
                return false;
            }

            guard.has_failure = true;
            guard.revision_counter = guard.revision_counter.saturating_add(1);
            guard.revision_counter
        };

        self.emit(revision_counter);
        true
    }

    /// 无头一站式执行文件内容、贡献者与可选 Blame 读取（供 Rust 单元测试与无头调用方使用）。
    pub async fn execute_load(
        &self,
        runner: &GitRunner,
        ticket: &FileContentLoadTicket,
        outer_cancel: &CancelToken,
    ) -> Result<Option<FileContentLoadedOutcome>, HistoryError> {
        let content = match self
            .execute_load_content(runner, ticket, outer_cancel)
            .await
        {
            Ok(content) => content,

            Err(err) => {
                self.fail_load(ticket);
                return Err(err);
            }
        };

        let resolved_path = content.path.clone();

        let (contributors_res, blame_res) =
            if ticket.mode == FileContentMode::Blame && content.unavailable.is_none() {
                let (c, b) = tokio::join!(
                    self.execute_load_contributors(runner, ticket, &resolved_path, outer_cancel),
                    self.execute_load_blame(runner, ticket, &resolved_path, outer_cancel),
                );
                (c, Some(b))
            } else {
                let c = self
                    .execute_load_contributors(runner, ticket, &resolved_path, outer_cancel)
                    .await;
                (c, None)
            };

        let contributors = match contributors_res {
            Ok(contributors) => contributors,

            Err(err) => {
                self.fail_load(ticket);
                return Err(err);
            }
        };

        let blame = match blame_res {
            Some(Ok(blame)) => Some(blame),

            Some(Err(err)) => {
                self.fail_load(ticket);
                return Err(err);
            }

            None => None,
        };

        Ok(self.apply_loaded(ticket, content, blame, contributors))
    }

    /// 关闭视图，取消进行中的读取并清除全部状态。
    pub fn close(&self) {
        let (old_cancel, revision_counter) = {
            let mut guard = self
                .inner
                .lock()
                .expect("file content engine lock poisoned");
            let old_cancel = close_locked(&mut guard);
            guard.revision_counter = guard.revision_counter.saturating_add(1);
            (old_cancel, guard.revision_counter)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        self.emit(revision_counter);
    }

    /// 触发轻量标量事件通知。
    fn emit(&self, revision: u64) {
        if let Some(sink) = &self.event_sink {
            sink(revision);
        }
    }
}

/// 在持锁状态下重置文件内容状态并取出待取消令牌。
fn close_locked(guard: &mut FileContentInner) -> Option<Arc<CancelToken>> {
    let old_cancel = guard.active_cancel.take();
    guard.generation = guard.generation.saturating_add(1);
    guard.path = None;
    guard.revision = None;
    guard.head = None;
    guard.content = None;
    guard.blame = None;
    guard.blame_lines = CompactDisplayLines::default();
    guard.contributors = None;
    guard.is_loading = false;
    guard.has_failure = false;
    guard.highlighted_commit = None;
    old_cancel
}

/// 在持锁状态下启动一次新加载（保留既有贡献者列表直到新结果到达）。
fn begin_load_locked(
    guard: &mut FileContentInner,
    records: bool,
) -> (Option<Arc<CancelToken>>, FileContentLoadDecision, u64) {
    let old_cancel = guard.active_cancel.take();
    guard.generation = guard.generation.saturating_add(1);
    guard.has_failure = false;
    guard.blame = None;
    guard.blame_lines = CompactDisplayLines::default();
    guard.content = None;
    guard.highlighted_commit = None;
    guard.is_loading = false;

    let Some(path) = guard.path.clone() else {
        guard.revision_counter = guard.revision_counter.saturating_add(1);
        return (
            old_cancel,
            FileContentLoadDecision::NoTarget,
            guard.revision_counter,
        );
    };

    let Some(revision) = guard.resolved_revision().map(str::to_owned) else {
        let missing = FileRevisionContent::missing(path);
        guard.content = Some(missing.clone());
        guard.contributors = Some(Vec::new());
        guard.revision_counter = guard.revision_counter.saturating_add(1);

        return (
            old_cancel,
            FileContentLoadDecision::Missing { content: missing },
            guard.revision_counter,
        );
    };

    let cancel = Arc::new(CancelToken::new());
    guard.active_cancel = Some(Arc::clone(&cancel));
    guard.is_loading = true;
    guard.revision_counter = guard.revision_counter.saturating_add(1);

    let ticket = FileContentLoadTicket {
        generation: guard.generation,
        path,
        revision,
        mode: guard.mode,
        records,
        cancel,
    };

    (
        old_cancel,
        FileContentLoadDecision::Ticket(ticket),
        guard.revision_counter,
    )
}

/// 非跟随 `HEAD` 的内容视图在 `HEAD` 变更时只发送修订通知，不重新加载。
fn finish_without_reload(
    revision_counter: u64,
    engine: &FileContentStateEngine,
) -> Option<FileContentLoadDecision> {
    engine.emit(revision_counter);
    None
}
