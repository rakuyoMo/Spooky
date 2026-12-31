//! 目录文件历史详情的无头状态机，管理逐文件可见性、并发取消、独立失败与重写隔离。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::git::{GitError, GitRunner};
use crate::history::{
    CommitDiffRaw, CommitFileChange, DiffOptions, HistoryCommit, HistoryError, MergeDiffMode,
    RepositoryHistory,
};
use crate::runtime::CancelToken;

use super::super::ports::PersistencePort;
use super::super::settings::EngineSettings;
use super::super::wire::generate_uuid_v4_upper;
use super::models::{
    DirectoryFileLoadOutcome, DirectoryFileLoadTicket, FileHistoryDirectorySnapshot,
    FileHistoryTarget, PreparedDirectoryFileLoad, run_with_cancel,
};

/// 目录文件历史受互斥锁保护的内部状态。
struct DirectoryInner {
    /// 换提交或关闭时重新生成的大写 UUID v4，隔离旧视图迟到的可见性回调。
    identity: String,

    /// 当前正在查看的提交；关闭时为 `None`。
    commit: Option<HistoryCommit>,

    /// 按 Git 输出顺序保留的新旧路径与状态。
    files: Vec<CommitFileChange>,

    /// 延后可见读取是否记入 Activity。
    records: bool,

    /// 展开的文件路径集合；打开新提交时默认全展开。
    expanded_paths: HashSet<String>,

    /// 按文件真实路径缓存的补丁结果。
    diffs: HashMap<String, CommitDiffRaw>,

    /// 按文件真实路径缓存的对象能力。
    targets: HashMap<String, FileHistoryTarget>,

    /// 当前处于失败状态的文件路径集合。
    failed_paths: HashSet<String>,

    /// 每文件当前生效的独立请求 UUID 身份。
    requests: HashMap<String, String>,

    /// 当前正在读取补丁的文件路径集合。
    loading_paths: HashSet<String>,

    /// 当前处于视口内的文件路径集合，偏好变化时重读。
    visible_paths: HashSet<String>,

    /// 按文件路径记录的在途读取取消令牌与是否放行大 Diff 标记。
    in_flight_cancels: HashMap<String, (Arc<CancelToken>, bool)>,

    /// 读取 Diff 选项与大 Diff 阈值的持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 测试或外部注入的大 Diff 阈值覆盖值（KiB）。
    warning_kilobytes_override: Option<i32>,
}

impl DirectoryInner {
    /// 构造空目录状态。
    fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            identity: generate_uuid_v4_upper(),
            commit: None,
            files: Vec::new(),
            records: true,
            expanded_paths: HashSet::new(),
            diffs: HashMap::new(),
            targets: HashMap::new(),
            failed_paths: HashSet::new(),
            requests: HashMap::new(),
            loading_paths: HashSet::new(),
            visible_paths: HashSet::new(),
            in_flight_cancels: HashMap::new(),
            persistence,
            warning_kilobytes_override: None,
        }
    }
}

/// 目录文件历史无头状态机：为目录变更集提供逐文件独立读取、失败重试与代次隔离。
pub struct FileHistoryDirectoryEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<DirectoryInner>,
}

impl FileHistoryDirectoryEngine {
    /// 创建目录文件历史无头状态机。
    pub fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            inner: Mutex::new(DirectoryInner::new(persistence)),
        }
    }

    /// 更新持久化端口。
    pub fn set_persistence(&self, persistence: Arc<dyn PersistencePort>) {
        let mut guard = self.inner.lock().expect("directory engine lock poisoned");
        guard.persistence = persistence;
    }

    /// 设置或清除大 Diff 警告阈值覆盖值（KiB）。
    pub fn set_warning_kilobytes_override(&self, threshold: Option<i32>) {
        let mut guard = self.inner.lock().expect("directory engine lock poisoned");
        guard.warning_kilobytes_override = threshold;
    }

    /// 返回当前目录会话身份 UUID。
    pub fn identity(&self) -> String {
        self.inner
            .lock()
            .expect("directory engine lock poisoned")
            .identity
            .clone()
    }

    /// 判断当前是否已打开某个提交的目录详情。
    pub fn has_commit(&self) -> bool {
        self.inner
            .lock()
            .expect("directory engine lock poisoned")
            .commit
            .is_some()
    }

    /// 返回当前提交记录（若有）。
    pub fn commit(&self) -> Option<HistoryCommit> {
        self.inner
            .lock()
            .expect("directory engine lock poisoned")
            .commit
            .clone()
    }

    /// 返回当前提交完整哈希（若有）。
    pub fn commit_id(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("directory engine lock poisoned")
            .commit
            .as_ref()
            .map(|commit| commit.id.clone())
    }

    /// 返回当前文件变更列表拷贝。
    pub fn files(&self) -> Vec<CommitFileChange> {
        self.inner
            .lock()
            .expect("directory engine lock poisoned")
            .files
            .clone()
    }

    /// 更新展开的文件路径集合。
    pub fn set_expanded_paths(&self, paths: HashSet<String>) {
        let mut guard = self.inner.lock().expect("directory engine lock poisoned");
        guard.expanded_paths = paths;
    }

    /// 查询指定路径已缓存的对象能力（若有）。
    pub fn target(&self, path: &str) -> Option<FileHistoryTarget> {
        self.inner
            .lock()
            .expect("directory engine lock poisoned")
            .targets
            .get(path)
            .cloned()
    }

    /// 返回全部已缓存的文件对象能力映射。
    pub fn targets(&self) -> HashMap<String, FileHistoryTarget> {
        self.inner
            .lock()
            .expect("directory engine lock poisoned")
            .targets
            .clone()
    }

    /// 查询指定路径已缓存的单文件补丁（若有）。
    pub fn diff(&self, path: &str) -> Option<CommitDiffRaw> {
        self.inner
            .lock()
            .expect("directory engine lock poisoned")
            .diffs
            .get(path)
            .cloned()
    }

    /// 返回当前目录状态的只读快照。
    pub fn snapshot(&self) -> FileHistoryDirectorySnapshot {
        let guard = self.inner.lock().expect("directory engine lock poisoned");

        let mut expanded_paths: Vec<String> = guard.expanded_paths.iter().cloned().collect();
        expanded_paths.sort();

        let mut loading_paths: Vec<String> = guard.loading_paths.iter().cloned().collect();
        loading_paths.sort();

        let mut failed_paths: Vec<String> = guard.failed_paths.iter().cloned().collect();
        failed_paths.sort();

        let mut requests: Vec<(String, String)> = guard
            .requests
            .iter()
            .map(|(path, id)| (path.clone(), id.clone()))
            .collect();
        requests.sort_by(|left, right| left.0.cmp(&right.0));

        FileHistoryDirectorySnapshot {
            identity: guard.identity.clone(),
            commit: guard.commit.clone(),
            files: guard.files.clone(),
            expanded_paths,
            loading_paths,
            failed_paths,
            requests,
            records: guard.records,
        }
    }

    /// 打开一个提交的目录变更集，重置旧状态并默认展开全部文件；返回新生成的身份 UUID。
    pub fn open(
        &self,
        commit: HistoryCommit,
        files: Vec<CommitFileChange>,
        records: bool,
    ) -> String {
        let (cancels, identity) = {
            let mut guard = self.inner.lock().expect("directory engine lock poisoned");
            let cancels = reset_locked(&mut guard);

            guard.expanded_paths = files.iter().map(|file| file.path.clone()).collect();
            guard.commit = Some(commit);
            guard.files = files;
            guard.records = records;

            (cancels, guard.identity.clone())
        };

        cancel_all(cancels);
        identity
    }

    /// 记录文件行的视口可见状态；仅当 `identity` 与当前一致时才更新并在可见时尝试加载。
    pub fn set_visible(
        &self,
        path: &str,
        visible: bool,
        identity: &str,
        warning_kb_override: Option<i32>,
    ) -> Option<DirectoryFileLoadTicket> {
        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("directory engine lock poisoned");

            if guard.identity != identity {
                return None;
            }

            if !visible {
                guard.visible_paths.remove(path);
                return None;
            }

            guard.visible_paths.insert(path.to_owned());
            let records = guard.records;

            begin_load_locked(&mut guard, path, false, records, false, warning_kb_override)
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        ticket
    }

    /// 为指定路径申请单文件补丁加载票据；满足守卫条件时立即替换并取消同路径旧请求。
    pub fn begin_load(
        &self,
        path: &str,
        show_large: bool,
        records: bool,
        retry: bool,
        warning_kb_override: Option<i32>,
    ) -> Option<DirectoryFileLoadTicket> {
        let (old_cancel, ticket) = {
            let mut guard = self.inner.lock().expect("directory engine lock poisoned");
            begin_load_locked(
                &mut guard,
                path,
                show_large,
                records,
                retry,
                warning_kb_override,
            )
        };

        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }

        ticket
    }

    /// 在 Tokio 后台读取单文件对象能力与补丁，不持锁修改状态机。
    pub async fn prepare_load_read(
        &self,
        ticket: &DirectoryFileLoadTicket,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) -> Result<PreparedDirectoryFileLoad, HistoryError> {
        let scoped_runner = runner.allowing_interaction(ticket.records);

        run_with_cancel(outer_cancel, &ticket.cancel, async {
            let target = FileHistoryTarget::load(
                &ticket.file.path,
                ticket.file.original_path.as_deref(),
                &ticket.commit.id,
                ticket.commit.parents.first().map(String::as_str),
                &scoped_runner,
                &ticket.cancel,
            )
            .await?;

            let diff = RepositoryHistory::new(scoped_runner)
                .diff(
                    &ticket.commit.id,
                    &ticket.file,
                    MergeDiffMode::FirstParent,
                    &ticket.diff_options,
                    ticket.warning_kilobytes,
                    ticket.show_large,
                    (*ticket.cancel).clone(),
                )
                .await?;

            Ok(PreparedDirectoryFileLoad { target, diff })
        })
        .await
    }

    /// 在主线程同步提交单文件对象能力与补丁读取结果，按请求身份与取消状态原子结算。
    pub fn commit_load_read(
        &self,
        ticket: &DirectoryFileLoadTicket,
        prepared: &PreparedDirectoryFileLoad,
        cancelled: bool,
    ) -> DirectoryFileLoadOutcome {
        let mut guard = self.inner.lock().expect("directory engine lock poisoned");

        if guard
            .in_flight_cancels
            .get(&ticket.file.path)
            .is_some_and(|(active, _)| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.in_flight_cancels.remove(&ticket.file.path);
        }

        let is_current_request = guard.identity == ticket.identity
            && guard.requests.get(&ticket.file.path) == Some(&ticket.request_id);

        if ticket.cancel.is_cancelled() || cancelled {
            let loading_removed = if is_current_request {
                guard.loading_paths.remove(&ticket.file.path)
            } else {
                false
            };

            return DirectoryFileLoadOutcome::stale(
                ticket.file.path.clone(),
                ticket.request_id.clone(),
                loading_removed,
            );
        }

        if !is_current_request {
            return DirectoryFileLoadOutcome::stale(
                ticket.file.path.clone(),
                ticket.request_id.clone(),
                false,
            );
        }

        guard
            .targets
            .insert(ticket.file.path.clone(), prepared.target.clone());
        guard
            .diffs
            .insert(ticket.file.path.clone(), prepared.diff.clone());
        let loading_removed = guard.loading_paths.remove(&ticket.file.path);

        DirectoryFileLoadOutcome {
            applied: true,
            path: ticket.file.path.clone(),
            request_id: ticket.request_id.clone(),
            target: Some(prepared.target.clone()),
            diff: Some(prepared.diff.clone()),
            loading_removed,
        }
    }

    /// 在主线程同步处理单文件读取失败或取消；返回是否仍归属当前请求。
    pub fn fail_load_read(&self, ticket: &DirectoryFileLoadTicket, cancelled: bool) -> bool {
        let mut guard = self.inner.lock().expect("directory engine lock poisoned");

        if guard
            .in_flight_cancels
            .get(&ticket.file.path)
            .is_some_and(|(active, _)| Arc::ptr_eq(active, &ticket.cancel))
        {
            guard.in_flight_cancels.remove(&ticket.file.path);
        }

        let is_current_request = guard.identity == ticket.identity
            && guard.requests.get(&ticket.file.path) == Some(&ticket.request_id);

        if !is_current_request {
            return false;
        }

        guard.loading_paths.remove(&ticket.file.path);

        if !cancelled && !ticket.cancel.is_cancelled() {
            guard.failed_paths.insert(ticket.file.path.clone());
        }

        true
    }

    /// 异步执行单文件对象能力与补丁读取，并在锁内按请求身份与取消状态原子结算结果。
    pub async fn execute_load(
        &self,
        ticket: &DirectoryFileLoadTicket,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) -> Result<DirectoryFileLoadOutcome, HistoryError> {
        match self.prepare_load_read(ticket, runner, outer_cancel).await {
            Ok(prepared) => {
                if ticket.cancel.is_cancelled() || outer_cancel.is_cancelled() {
                    self.fail_load_read(ticket, true);
                    return Err(HistoryError::Git(GitError::cancelled(&[])));
                }

                Ok(self.commit_load_read(ticket, &prepared, false))
            }

            Err(err) => {
                let is_cancelled = ticket.cancel.is_cancelled()
                    || outer_cancel.is_cancelled()
                    || matches!(&err, HistoryError::Git(git) if git.is_cancelled());

                self.fail_load_read(ticket, is_cancelled);

                if is_cancelled && !matches!(&err, HistoryError::Git(git) if git.is_cancelled()) {
                    return Err(HistoryError::Git(GitError::cancelled(&[])));
                }

                Err(err)
            }
        }
    }

    /// 偏好变化后取消全部在途补丁读取并清空补丁与失败缓存，为当前可见文件签发新票据。
    pub fn reload_diffs(&self, warning_kb_override: Option<i32>) -> Vec<DirectoryFileLoadTicket> {
        let (cancels, tickets) = {
            let mut guard = self.inner.lock().expect("directory engine lock poisoned");
            let cancels: Vec<Arc<CancelToken>> = guard
                .in_flight_cancels
                .drain()
                .map(|(_, (cancel, _))| cancel)
                .collect();

            guard.requests.clear();
            guard.loading_paths.clear();
            guard.diffs.clear();
            guard.failed_paths.clear();

            let mut visible: Vec<String> = guard.visible_paths.iter().cloned().collect();
            visible.sort();
            let records = guard.records;
            let mut tickets = Vec::with_capacity(visible.len());

            for path in visible {
                let (_old, maybe_ticket) = begin_load_locked(
                    &mut guard,
                    &path,
                    false,
                    records,
                    false,
                    warning_kb_override,
                );

                if let Some(ticket) = maybe_ticket {
                    tickets.push(ticket);
                }
            }

            (cancels, tickets)
        };

        cancel_all(cancels);
        tickets
    }

    /// 关闭目录详情：更换身份 UUID，取消全部在途读取并清空全部集合。
    pub fn close(&self) -> String {
        let (cancels, identity) = {
            let mut guard = self.inner.lock().expect("directory engine lock poisoned");
            let cancels = reset_locked(&mut guard);
            (cancels, guard.identity.clone())
        };

        cancel_all(cancels);
        identity
    }
}

/// 在持锁状态下准备单文件加载票据，返回需取消的同路径旧令牌与新票据。
fn begin_load_locked(
    guard: &mut DirectoryInner,
    path: &str,
    show_large: bool,
    records: bool,
    retry: bool,
    warning_kb_override: Option<i32>,
) -> (Option<Arc<CancelToken>>, Option<DirectoryFileLoadTicket>) {
    let Some(commit) = guard.commit.clone() else {
        return (None, None);
    };

    let Some(file) = guard.files.iter().find(|file| file.path == path).cloned() else {
        return (None, None);
    };

    // 同路径已处于大 Diff 放行读取在途且非显式重试时直接去重，避免双击取消有效读取。
    if show_large
        && !retry
        && guard
            .in_flight_cancels
            .get(path)
            .is_some_and(|(_, in_flight_large)| *in_flight_large)
    {
        return (None, None);
    }

    let idle_and_unloaded = !guard.diffs.contains_key(path)
        && !guard.in_flight_cancels.contains_key(path)
        && !guard.failed_paths.contains(path);

    if !(retry || show_large || idle_and_unloaded) {
        return (None, None);
    }

    let old_cancel = guard
        .in_flight_cancels
        .remove(path)
        .map(|(cancel, _)| cancel);
    let request_id = generate_uuid_v4_upper();
    guard.requests.insert(path.to_owned(), request_id.clone());
    guard.loading_paths.insert(path.to_owned());
    guard.failed_paths.remove(path);

    let settings = EngineSettings::load(guard.persistence.as_ref());

    let diff_options = DiffOptions {
        context_lines: i32::try_from(settings.diff_options.context_lines).unwrap_or(i32::MAX),
        shows_entire_file: settings.diff_options.shows_entire_file,
        ignores_whitespace: settings.diff_options.ignores_whitespace,
    };

    let warning_kilobytes = warning_kb_override
        .or(guard.warning_kilobytes_override)
        .map(i64::from)
        .unwrap_or(settings.diff_warning_kilobytes)
        .max(0) as usize;

    let cancel = Arc::new(CancelToken::new());
    guard
        .in_flight_cancels
        .insert(path.to_owned(), (Arc::clone(&cancel), show_large));

    let ticket = DirectoryFileLoadTicket {
        identity: guard.identity.clone(),
        request_id,
        commit,
        file,
        diff_options,
        warning_kilobytes,
        show_large,
        records,
        cancel,
    };

    (old_cancel, Some(ticket))
}

/// 在持锁状态下重置目录全部状态、更换身份并取出全部待取消令牌。
fn reset_locked(guard: &mut DirectoryInner) -> Vec<Arc<CancelToken>> {
    guard.identity = generate_uuid_v4_upper();
    let cancels: Vec<Arc<CancelToken>> = guard
        .in_flight_cancels
        .drain()
        .map(|(_, (cancel, _))| cancel)
        .collect();

    guard.commit = None;
    guard.files.clear();
    guard.expanded_paths.clear();
    guard.diffs.clear();
    guard.targets.clear();
    guard.failed_paths.clear();
    guard.requests.clear();
    guard.loading_paths.clear();
    guard.visible_paths.clear();
    cancels
}

/// 批量触发取消令牌。
fn cancel_all(cancels: Vec<Arc<CancelToken>>) {
    for cancel in cancels {
        cancel.cancel();
    }
}
