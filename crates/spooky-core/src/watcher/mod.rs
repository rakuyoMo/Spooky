//! 跨平台本机工作区文件监听器：支持外部 “.git” 与 “commondir” 折叠、防抖合并与同步停止门禁。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::files::strip_windows_verbatim_prefix;
use crate::foundation::{DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic};

#[cfg(test)]
mod tests;

/// 默认防抖静默窗口时长（250 ms）。
pub const DEFAULT_DEBOUNCE_WINDOW: Duration = Duration::from_millis(250);

/// 诊断日志中标识文件监听器的固定类别名称。
const DIAGNOSTIC_CATEGORY: &str = "FileWatcher";

/// 解析 “.git” 文件或 “commondir” 指针时允许读取的最大字节数。
const MAX_GIT_POINTER_BYTES: u64 = 4096;

/// 接收防抖后工作区文件系统变更通知的回调接口。
pub trait FileWatcherSink: Send + Sync + 'static {
    /// 当防抖窗口结束且存在待处理文件系统变更时触发。
    fn on_change(&self);
}

impl<F> FileWatcherSink for F
where
    F: Fn() + Send + Sync + 'static,
{
    fn on_change(&self) {
        self();
    }
}

/// 跨平台本机工作区文件监听器，负责监听工作区及其关联 Git 元数据目录并按滑动窗口防抖。
pub struct FileWatcher {
    /// 跨平台事件回调与防抖协程共享的生命周期内核。
    inner: Arc<Inner>,
}

impl FileWatcher {
    /// 使用默认防抖窗口（250 ms）启动指定工作区目录的文件监听。
    pub fn start(path: &str, sink: Arc<dyn FileWatcherSink>) -> Self {
        Self::start_with_debounce(path, DEFAULT_DEBOUNCE_WINDOW, sink)
    }

    /// 使用指定防抖窗口启动工作区目录及关联外部 Git 目录的文件监听。
    pub fn start_with_debounce(
        path: &str,
        debounce_window: Duration,
        sink: Arc<dyn FileWatcherSink>,
    ) -> Self {
        let inner = Arc::new(Inner {
            stopped_flag: AtomicBool::new(false),
            epoch: Instant::now(),
            latest_nanos: AtomicU64::new(0),
            signal: Notify::new(),
            state: Mutex::new(LifecycleState {
                watcher: None,
                debounce_task: None,
                sink: Some(sink),
                stopped: false,
                active_callback_thread: None,
            }),
            condvar: Condvar::new(),
        });

        let callback_inner = Arc::clone(&inner);

        let watcher_result = RecommendedWatcher::new(
            move |event_result: notify::Result<notify::Event>| {
                // 停止门禁开启后立即丢弃后续内核事件，避免唤醒防抖协程。
                if callback_inner.stopped_flag.load(Ordering::Acquire) {
                    return;
                }

                let Ok(event) = event_result else {
                    return;
                };

                // 过滤纯读取访问事件，避免在 Linux inotify 等平台因 Git 扫描触发无限刷新循环。
                if matches!(event.kind, notify::EventKind::Access(_)) {
                    return;
                }

                let elapsed_nanos = u64::try_from(callback_inner.epoch.elapsed().as_nanos())
                    .unwrap_or(u64::MAX)
                    .saturating_add(1);

                callback_inner
                    .latest_nanos
                    .fetch_max(elapsed_nanos, Ordering::AcqRel);
                callback_inner.signal.notify_one();
            },
            notify::Config::default(),
        );

        let mut watcher = match watcher_result {
            Ok(watcher) => watcher,

            Err(err) => {
                mark_stopped_on_init_failure(&inner);

                emit_diagnostic(
                    DIAGNOSTIC_CATEGORY,
                    DiagnosticLevel::Error,
                    "无法创建文件事件监听",
                    &[
                        DiagnosticEntry {
                            label: "kind".to_owned(),
                            value: DiagnosticField::Public(
                                classify_notify_error(&err.kind).to_owned(),
                            ),
                        },
                        DiagnosticEntry {
                            label: "path".to_owned(),
                            value: DiagnosticField::Private(path.to_owned()),
                        },
                    ],
                );

                return Self { inner };
            }
        };

        let watch_paths = resolve_watch_paths(Path::new(path));
        let primary_target = strip_windows_verbatim_prefix(&watch_paths[0]);

        if let Err(err) = watcher.watch(&primary_target, RecursiveMode::Recursive) {
            mark_stopped_on_init_failure(&inner);
            drop(watcher);

            emit_diagnostic(
                DIAGNOSTIC_CATEGORY,
                DiagnosticLevel::Error,
                "文件事件监听启动失败",
                &[
                    DiagnosticEntry {
                        label: "kind".to_owned(),
                        value: DiagnosticField::Public(classify_notify_error(&err.kind).to_owned()),
                    },
                    DiagnosticEntry {
                        label: "path".to_owned(),
                        value: DiagnosticField::Private(path.to_owned()),
                    },
                ],
            );

            return Self { inner };
        }

        let mut watched_paths = vec![primary_target];

        // 依次注册外部 Git 目录与共享 commondir；单个附加目录失败时保留主工作区监听。
        for extra_path in &watch_paths[1..] {
            if let Err(err) = watcher.watch(extra_path, RecursiveMode::Recursive) {
                emit_diagnostic(
                    DIAGNOSTIC_CATEGORY,
                    DiagnosticLevel::Error,
                    "文件事件监听启动失败",
                    &[
                        DiagnosticEntry {
                            label: "kind".to_owned(),
                            value: DiagnosticField::Public(
                                classify_notify_error(&err.kind).to_owned(),
                            ),
                        },
                        DiagnosticEntry {
                            label: "path".to_owned(),
                            value: DiagnosticField::Private(
                                extra_path.to_string_lossy().into_owned(),
                            ),
                        },
                    ],
                );

                continue;
            }

            watched_paths.push(extra_path.clone());
        }

        let task_inner = Arc::clone(&inner);

        let debounce_task = crate::runtime::spawn(async move {
            run_debounce_loop(task_inner, debounce_window).await;
        });

        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        state.watcher = Some((watcher, watched_paths));
        state.debounce_task = Some(debounce_task);

        drop(state);

        Self { inner }
    }

    /// 同步停止底层文件系统监听、中止防抖任务并等待其他线程上的在途回调退出。
    pub fn stop(&self) {
        self.inner.stopped_flag.store(true, Ordering::Release);

        let (watcher, debounce_task) = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            state.stopped = true;
            state.sink = None;

            (state.watcher.take(), state.debounce_task.take())
        };

        if let Some(task) = debounce_task {
            task.abort();
        }

        if let Some((mut watcher, paths)) = watcher {
            // 非 macOS 平台先显式取消目录监听，确保后台线程同步关闭系统句柄。
            #[cfg(not(target_os = "macos"))]
            for path in &paths {
                let _ = watcher.unwatch(path);
            }

            // Windows 下 unwatch 仅向后台通道异步投递请求；借同通道的同步 configure 栅栏确保目录句柄已关闭。
            #[cfg(windows)]
            let _ = watcher.configure(notify::Config::default());

            #[cfg(target_os = "macos")]
            let _ = (&mut watcher, &paths);

            drop(watcher);
        }

        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // 若其他线程正在执行回调，阻塞等待其退出以保证 stop() 返回后绝对静默。
        while state
            .active_callback_thread
            .is_some_and(|id| id != std::thread::current().id())
        {
            state = self
                .inner
                .condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

impl Drop for FileWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

impl fmt::Debug for FileWatcher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileWatcher")
            .field("stopped", &self.inner.stopped_flag.load(Ordering::Acquire))
            .finish()
    }
}

/// 跨回调线程与防抖协程共享的监听器内核状态。
struct Inner {
    /// 原子停止标记，用于快速短路尚未进入防抖状态机的文件系统事件。
    stopped_flag: AtomicBool,

    /// 监听器创建时的单调时钟基点，配合相对纳秒时间戳实现无锁滑动防抖。
    epoch: Instant,

    /// 最近一次待处理事件相对 `epoch` 的纳秒偏移加 1；`0` 表示当前处于空闲状态。
    latest_nanos: AtomicU64,

    /// 用于在空闲时唤醒防抖协程的单事件通知器。
    signal: Notify,

    /// 受互斥锁保护的生命周期句柄与在途回调状态。
    state: Mutex<LifecycleState>,

    /// 供 `stop()` 等待其他线程上在途回调退出完成的条件变量。
    condvar: Condvar,
}

/// 监听器运行期持有的底层监听句柄、协程句柄与回调状态。
struct LifecycleState {
    /// 已激活的底层平台监听器及其注册路径列表。
    watcher: Option<(RecommendedWatcher, Vec<PathBuf>)>,

    /// 负责滑动防抖与分发回调的异步任务句柄。
    debounce_task: Option<JoinHandle<()>>,

    /// 宿主提供的刷新通知接收端；停止后置为 `None` 以释放引用并阻断后续调用。
    sink: Option<Arc<dyn FileWatcherSink>>,

    /// 标记监听器是否已进入停止状态。
    stopped: bool,

    /// 记录当前正在锁外执行 `on_change()` 的线程标识。
    active_callback_thread: Option<ThreadId>,
}

/// 守卫在途回调作用域的 RAII 清理器，确保回调正常返回或 panic 时均清理线程登记。
struct ActiveCallbackGuard<'a> {
    /// 指向监听器共享内核的借用引用。
    inner: &'a Inner,
}

impl Drop for ActiveCallbackGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        state.active_callback_thread = None;
        self.inner.condvar.notify_all();
    }
}

/// 解析工作区根目录及去重折叠后的外部 “.git” 与 “commondir” 监听路径列表。
pub(crate) fn resolve_watch_paths(root: &Path) -> Vec<PathBuf> {
    let root_canon = std::fs::canonicalize(root).ok();

    let mut accepted: Vec<(PathBuf, Option<PathBuf>)> = vec![(root.to_path_buf(), root_canon)];

    let git_dir = resolve_git_dir(root);

    let common_dir = git_dir.as_deref().and_then(resolve_common_dir);

    // 先处理 common_dir 再处理 git_dir，使主仓库 “.git” 自动折叠其下 “worktrees/<name>”。
    for candidate in [common_dir, git_dir].into_iter().flatten() {
        let Ok(candidate_canon) = std::fs::canonicalize(&candidate) else {
            continue;
        };

        if !candidate_canon.is_dir() {
            continue;
        }

        let already_covered = accepted.iter().any(|(_, canon_base)| {
            canon_base
                .as_ref()
                .is_some_and(|base| candidate_canon.starts_with(base))
        });

        if already_covered {
            continue;
        }

        let watch_target = strip_windows_verbatim_prefix(&candidate_canon);
        accepted.push((watch_target, Some(candidate_canon)));
    }

    accepted.into_iter().map(|(path, _)| path).collect()
}

/// 从工作区根目录的 “.git” 条目解析 Git 元数据目录路径。
fn resolve_git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let metadata = std::fs::symlink_metadata(&dot_git).ok()?;

    if metadata.is_file() {
        if metadata.len() > MAX_GIT_POINTER_BYTES {
            return None;
        }

        let bytes = std::fs::read(&dot_git).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let trimmed = text.trim();
        let raw_dir = trimmed.strip_prefix("gitdir:")?.trim_start();

        if raw_dir.is_empty() || raw_dir.contains(['\r', '\n']) {
            return None;
        }

        let candidate = Path::new(raw_dir);

        return Some(if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            root.join(candidate)
        });
    }

    if metadata.file_type().is_symlink() {
        return dot_git.is_dir().then_some(dot_git);
    }

    if metadata.is_dir() {
        return Some(dot_git);
    }

    None
}

/// 从 Git 元数据目录的 “commondir” 指针文件解析共享仓库目录路径。
fn resolve_common_dir(git_dir: &Path) -> Option<PathBuf> {
    let commondir_file = git_dir.join("commondir");
    let metadata = std::fs::symlink_metadata(&commondir_file).ok()?;

    if !metadata.is_file() || metadata.len() > MAX_GIT_POINTER_BYTES {
        return None;
    }

    let bytes = std::fs::read(&commondir_file).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let first_line = text.split('\n').next()?;
    let raw_dir = first_line.trim_matches(['\r', '\n']);

    if raw_dir.trim().is_empty() {
        return None;
    }

    let candidate = Path::new(raw_dir);

    Some(if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        git_dir.join(candidate)
    })
}

/// 运行基于相对纳秒时间戳的无分配滑动防抖循环，安静期满后投递变更回调。
async fn run_debounce_loop(inner: Arc<Inner>, debounce_window: Duration) {
    loop {
        if inner.stopped_flag.load(Ordering::Acquire) {
            return;
        }

        let mut seen = inner.latest_nanos.load(Ordering::Acquire);

        if seen == 0 {
            let notified = inner.signal.notified();
            tokio::pin!(notified);

            // 在二次检查前完成 Notify 等待节点注册，避免空闲与到达边界丢唤醒。
            notified.as_mut().enable();

            seen = inner.latest_nanos.load(Ordering::Acquire);

            if seen == 0 {
                notified.await;
                continue;
            }
        }

        // 内层滑动窗口循环：若有新事件推进时间戳则顺延截止时刻并继续等待。
        loop {
            if inner.stopped_flag.load(Ordering::Acquire) {
                return;
            }

            let deadline = tokio::time::Instant::from_std(
                inner.epoch + Duration::from_nanos(seen - 1) + debounce_window,
            );

            tokio::time::sleep_until(deadline).await;

            if inner.stopped_flag.load(Ordering::Acquire) {
                return;
            }

            match inner
                .latest_nanos
                .compare_exchange(seen, 0, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,

                Err(newer) if newer != 0 => {
                    seen = newer;
                }

                Err(_) => break,
            }
        }

        deliver_change(&inner);
    }
}

/// 在检查停止门禁与登记在途线程后，于锁外安全调用宿主变更回调。
fn deliver_change(inner: &Inner) {
    let sink = {
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if state.stopped {
            return;
        }

        let Some(sink) = state.sink.clone() else {
            return;
        };

        state.active_callback_thread = Some(std::thread::current().id());
        sink
    };

    let _guard = ActiveCallbackGuard { inner };

    sink.on_change();
}

/// 启动失败时将内核直接置为已停止的惰性状态并释放回调引用。
fn mark_stopped_on_init_failure(inner: &Inner) {
    inner.stopped_flag.store(true, Ordering::Release);

    let mut state = inner
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    state.stopped = true;
    state.sink = None;
}

/// 将 `notify::ErrorKind` 映射为不含任何路径细节的静态分类标识。
fn classify_notify_error(kind: &notify::ErrorKind) -> &'static str {
    match kind {
        notify::ErrorKind::PathNotFound => "path_not_found",
        notify::ErrorKind::WatchNotFound => "watch_not_found",
        notify::ErrorKind::Io(_) => "io",
        notify::ErrorKind::MaxFilesWatch => "max_files_watch",
        notify::ErrorKind::InvalidConfig(_) => "invalid_config",
        notify::ErrorKind::Generic(_) => "generic",
    }
}
