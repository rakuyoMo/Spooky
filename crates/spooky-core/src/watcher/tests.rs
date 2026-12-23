//! 本机工作区文件监听器的跨平台集成测试，覆盖路径折叠、防抖合并、同步停止与诊断隐私。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;

use super::{FileWatcher, FileWatcherSink, resolve_watch_paths};
use crate::files::strip_windows_verbatim_prefix;
use crate::foundation::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink, SpookyTracingSubscriber,
};
use crate::git::test_support::TempGitRepo;
use crate::runtime::{CancelToken, runtime};

/// 生成唯一临时测试目录的自增序号计数器。
static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 自动清理的独立临时目录，避免测试残留文件。
struct TempDir {
    /// 经过规范化与去除 Windows 逐字前缀后的临时目录路径。
    path: PathBuf,
}

impl TempDir {
    /// 创建带唯一下标的全新临时目录。
    fn new(prefix: &str) -> Self {
        let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));

        std::fs::create_dir_all(&raw).expect("failed to create temp watcher dir");

        let canonical = std::fs::canonicalize(&raw).unwrap_or(raw);
        let path = strip_windows_verbatim_prefix(&canonical);

        Self { path }
    }

    /// 返回临时目录路径引用。
    fn path(&self) -> &Path {
        &self.path
    }

    /// 返回临时目录路径的字符串形式。
    fn path_str(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 通过无界通道转发信号并统计总回调次数的测试接收端。
struct ChannelSink {
    /// 通知测试协程的异步事件发送端。
    sender: mpsc::UnboundedSender<()>,

    /// 累计收到的回调触发次数。
    count: Arc<AtomicUsize>,
}

impl ChannelSink {
    /// 构造带计数器的通道接收端，返回接收端句柄、事件接收通道与计数原子引用。
    fn channel() -> (
        Arc<dyn FileWatcherSink>,
        mpsc::UnboundedReceiver<()>,
        Arc<AtomicUsize>,
    ) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let count = Arc::new(AtomicUsize::new(0));

        let sink = Arc::new(Self {
            sender,
            count: Arc::clone(&count),
        });

        (sink, receiver, count)
    }
}

impl FileWatcherSink for ChannelSink {
    fn on_change(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
        let _ = self.sender.send(());
    }
}

/// 平行哨兵监听器，用于在不使用 sleep 的前提下提供跨 OS 文件事件栅栏。
struct FenceWatcher {
    /// 哨兵监听的独立临时目录。
    dir: TempDir,

    /// 哨兵目录上的文件监听器。
    watcher: FileWatcher,

    /// 哨兵事件接收通道。
    receiver: mpsc::UnboundedReceiver<()>,

    /// 每次写入哨兵文件的递增序号，确保每次写入都产生真实变更。
    step: u64,
}

impl FenceWatcher {
    /// 在独立临时目录启动指定防抖窗口的哨兵监听器。
    fn new(debounce_window: Duration) -> Self {
        let dir = TempDir::new("spooky-watcher-fence");
        let (sink, receiver, _) = ChannelSink::channel();
        let watcher = FileWatcher::start_with_debounce(&dir.path_str(), debounce_window, sink);

        Self {
            dir,
            watcher,
            receiver,
            step: 0,
        }
    }

    /// 向哨兵目录写入新版本文件并等待对应的防抖事件返回，作为事件栅栏。
    async fn wait_barrier(&mut self) {
        self.step += 1;
        let marker = self.dir.path().join("fence.txt");

        std::fs::write(&marker, format!("fence-{}", self.step))
            .expect("failed to write fence marker");

        self.receiver
            .recv()
            .await
            .expect("fence watcher should emit barrier signal");

        drain_channel(&mut self.receiver);
    }

    /// 停止哨兵监听器。
    fn stop(&self) {
        self.watcher.stop();
    }
}

/// 在内存里记录结构化诊断日志的测试接收端。
#[derive(Default)]
struct MemoryDiagnosticsSink {
    /// 已捕获的诊断条目列表。
    records: Mutex<Vec<RecordedDiagnostic>>,
}

/// 单条被测试捕获的结构化诊断日志。
#[derive(Clone, Debug)]
struct RecordedDiagnostic {
    /// 诊断类别名称。
    category: String,

    /// 诊断日志级别。
    level: DiagnosticLevel,

    /// 日志正文消息。
    message: String,

    /// 带隐私边界标记的字段集合。
    fields: Vec<DiagnosticEntry>,
}

impl MemoryDiagnosticsSink {
    /// 获取当前已捕获诊断日志的快照。
    fn snapshot(&self) -> Vec<RecordedDiagnostic> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl DiagnosticsSink for MemoryDiagnosticsSink {
    fn log(
        &self,
        category: &str,
        level: DiagnosticLevel,
        message: &str,
        fields: &[DiagnosticEntry],
    ) {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(RecordedDiagnostic {
                category: category.to_owned(),
                level,
                message: message.to_owned(),
                fields: fields.to_vec(),
            });
    }
}

#[test]
fn working_copy_file_changes_emit_signals() {
    let repo = TempGitRepo::new();
    repo.write_file("tracked.txt", b"initial");
    repo.commit_all("initial commit");

    let (sink, mut rx, _) = ChannelSink::channel();

    let watcher =
        FileWatcher::start_with_debounce(repo.path_str(), Duration::from_millis(40), sink);

    runtime().block_on(async {
        let mut fence = FenceWatcher::new(Duration::from_millis(120));

        // 1. 修改已跟踪文件应触发刷新信号。
        repo.write_file("tracked.txt", b"modified");
        assert!(rx.recv().await.is_some());

        fence.wait_barrier().await;
        drain_channel(&mut rx);

        // 2. 创建未跟踪文件应触发刷新信号。
        repo.write_file("untracked.txt", b"new file");
        assert!(rx.recv().await.is_some());

        fence.wait_barrier().await;
        drain_channel(&mut rx);

        // 3. 删除工作区文件应触发刷新信号。
        std::fs::remove_file(repo.path().join("untracked.txt")).expect("remove untracked");
        assert!(rx.recv().await.is_some());

        fence.stop();
    });

    watcher.stop();
}

#[test]
fn nested_subdirectory_created_at_runtime_is_watched() {
    let dir = TempDir::new("spooky-watcher-nested");
    let (sink, mut rx, _) = ChannelSink::channel();

    let watcher =
        FileWatcher::start_with_debounce(&dir.path_str(), Duration::from_millis(40), sink);

    runtime().block_on(async {
        let mut fence = FenceWatcher::new(Duration::from_millis(120));
        let nested_dir = dir.path().join("a/b/c");

        std::fs::create_dir_all(&nested_dir).expect("create nested dir");
        std::fs::write(nested_dir.join("first.txt"), b"one").expect("write first");

        assert!(rx.recv().await.is_some());

        fence.wait_barrier().await;
        drain_channel(&mut rx);

        // 在已创建完成的新子目录内写入第二个文件，验证递归监听已覆盖新子目录内部。
        std::fs::write(nested_dir.join("second.txt"), b"two").expect("write second");

        assert!(rx.recv().await.is_some());

        fence.stop();
    });

    watcher.stop();
}

#[test]
fn git_refs_and_linked_worktree_git_dir_changes_emit_signals() {
    // 场景 A：普通仓库内执行仅改动 “.git” 引用而不触碰工作区的 Git 命令。
    let repo = TempGitRepo::new();
    repo.write_file("init.txt", b"hello");
    repo.commit_all("initial commit");

    let (sink, mut rx, _) = ChannelSink::channel();

    let watcher =
        FileWatcher::start_with_debounce(repo.path_str(), Duration::from_millis(40), sink);

    runtime().block_on(async {
        let mut fence = FenceWatcher::new(Duration::from_millis(120));

        // 排空建仓与首次提交可能残留在内核队列中的前置历史事件。
        fence.wait_barrier().await;
        drain_channel(&mut rx);

        let args = vec!["branch".to_owned(), "feature-x".to_owned()];

        repo.runner()
            .run(&args, None, CancelToken::new())
            .await
            .expect("create branch in normal repo");

        assert!(rx.recv().await.is_some());

        fence.stop();
    });

    watcher.stop();

    // 场景 B：在独立兄弟目录创建链接工作树，并仅监听该工作树目录。
    let wt_parent = TempDir::new("spooky-watcher-worktree");
    let wt_path = wt_parent.path().join("linked-wt");
    let wt_path_str = wt_path.to_string_lossy().into_owned();

    runtime().block_on(async {
        let add_args = vec![
            "worktree".to_owned(),
            "add".to_owned(),
            "-b".to_owned(),
            "wt-branch".to_owned(),
            wt_path_str.clone(),
        ];

        repo.runner()
            .run(&add_args, None, CancelToken::new())
            .await
            .expect("add linked worktree");

        let resolved = resolve_watch_paths(&wt_path);
        let main_git_canon = strip_windows_verbatim_prefix(
            &std::fs::canonicalize(repo.path().join(".git")).unwrap(),
        );

        // common_dir 会覆盖并折叠主仓库下的 worktrees/<name>，故最终监听列表为 [wt_path, main_git]。
        assert_eq!(resolved, vec![wt_path.clone(), main_git_canon]);

        let (wt_sink, mut wt_rx, _) = ChannelSink::channel();

        let wt_watcher =
            FileWatcher::start_with_debounce(&wt_path_str, Duration::from_millis(40), wt_sink);

        let mut fence = FenceWatcher::new(Duration::from_millis(120));

        // 排空 worktree add 可能残留在内核队列中的前置历史事件。
        fence.wait_barrier().await;
        drain_channel(&mut wt_rx);

        // 1. 在主仓库创建新分支（只写 commondir 下的 refs/heads/...），工作树监听器应收到信号。
        let branch_args = vec!["branch".to_owned(), "main-only-branch".to_owned()];

        repo.runner()
            .run(&branch_args, None, CancelToken::new())
            .await
            .expect("create branch in main repo");

        assert!(wt_rx.recv().await.is_some());

        fence.wait_barrier().await;
        drain_channel(&mut wt_rx);

        // 2. 在链接工作树分离头指针（只写 worktrees/<name>/HEAD），工作树监听器应收到信号。
        let detach_args = vec!["checkout".to_owned(), "--detach".to_owned()];

        repo.runner_at(&wt_path)
            .run(&detach_args, None, CancelToken::new())
            .await
            .expect("detach head in linked worktree");

        assert!(wt_rx.recv().await.is_some());

        fence.stop();
        wt_watcher.stop();
    });
}

#[test]
fn rapid_burst_writes_are_coalesced_by_debounce() {
    let dir = TempDir::new("spooky-watcher-debounce");
    let target_file = dir.path().join("burst.txt");
    let (sink, mut rx, call_count) = ChannelSink::channel();

    let watcher = FileWatcher::start(&dir.path_str(), sink);

    runtime().block_on(async {
        let mut fence = FenceWatcher::new(Duration::from_millis(400));

        for index in 0..30 {
            std::fs::write(&target_file, format!("burst-{index}"))
                .expect("write burst file iteration");
        }

        assert!(rx.recv().await.is_some());

        fence.wait_barrier().await;
        drain_channel(&mut rx);

        let total_calls = call_count.load(Ordering::SeqCst);

        assert!(
            (1..10).contains(&total_calls),
            "expected 30 rapid writes to coalesce, got {total_calls} callbacks"
        );

        fence.stop();
    });

    watcher.stop();
}

#[test]
fn stop_and_drop_enforce_silence_and_release_handles() {
    runtime().block_on(async {
        let mut fence = FenceWatcher::new(Duration::from_millis(140));

        // 1. 验证显式调用 stop() 后绝对静默且同步释放目录句柄。
        let stop_dir = TempDir::new("spooky-watcher-stop");
        let stop_dir_path = stop_dir.path().to_path_buf();
        let (stop_sink, mut stop_rx, stop_count) = ChannelSink::channel();

        let stop_watcher = FileWatcher::start_with_debounce(
            &stop_dir.path_str(),
            Duration::from_millis(40),
            stop_sink,
        );

        let active_file = stop_dir_path.join("active.txt");
        std::fs::write(&active_file, b"active").expect("write active file");
        assert!(stop_rx.recv().await.is_some());

        // 制造一次在途文件系统变更后立即同步停止。
        std::fs::write(stop_dir_path.join("inflight.txt"), b"inflight")
            .expect("write inflight file");
        stop_watcher.stop();

        let post_stop_baseline = stop_count.load(Ordering::SeqCst);
        drain_channel(&mut stop_rx);

        std::fs::write(stop_dir_path.join("after-stop-1.txt"), b"1").expect("write after stop 1");
        std::fs::write(stop_dir_path.join("after-stop-2.txt"), b"2").expect("write after stop 2");
        std::fs::remove_file(&active_file).expect("remove active file");

        fence.wait_barrier().await;

        assert_eq!(stop_count.load(Ordering::SeqCst), post_stop_baseline);
        assert!(stop_rx.try_recv().is_err());
        assert!(std::fs::remove_dir_all(&stop_dir_path).is_ok());

        // 2. 验证不显式调用 stop() 而直接 drop(watcher) 时同样绝对静默并释放目录句柄。
        let drop_dir = TempDir::new("spooky-watcher-drop");
        let drop_dir_path = drop_dir.path().to_path_buf();
        let (drop_sink, mut drop_rx, drop_count) = ChannelSink::channel();

        let drop_watcher = FileWatcher::start_with_debounce(
            &drop_dir.path_str(),
            Duration::from_millis(40),
            drop_sink,
        );

        let drop_active = drop_dir_path.join("active.txt");
        std::fs::write(&drop_active, b"active").expect("write drop active file");
        assert!(drop_rx.recv().await.is_some());

        std::fs::write(drop_dir_path.join("inflight.txt"), b"inflight")
            .expect("write drop inflight file");
        drop(drop_watcher);

        let post_drop_baseline = drop_count.load(Ordering::SeqCst);
        drain_channel(&mut drop_rx);

        std::fs::write(drop_dir_path.join("after-drop.txt"), b"after").expect("write after drop");
        std::fs::remove_file(&drop_active).expect("remove drop active file");

        fence.wait_barrier().await;

        assert_eq!(drop_count.load(Ordering::SeqCst), post_drop_baseline);
        assert!(drop_rx.try_recv().is_err());
        assert!(std::fs::remove_dir_all(&drop_dir_path).is_ok());

        fence.stop();
    });
}

#[test]
fn diagnostics_are_silent_on_success_and_redact_failed_paths() {
    let diag_sink = Arc::new(MemoryDiagnosticsSink::default());
    let subscriber =
        SpookyTracingSubscriber::with_sink(Arc::clone(&diag_sink) as Arc<dyn DiagnosticsSink>);

    let dir = TempDir::new("spooky-watcher-diag");
    let missing_path = dir.path().join("secret-repo-path-42");
    let missing_path_str = missing_path.to_string_lossy().into_owned();

    tracing::subscriber::with_default(subscriber, || {
        // a) 正常启动、变更与停止全程不应产生任何诊断日志。
        let (sink, mut rx, _) = ChannelSink::channel();

        let watcher =
            FileWatcher::start_with_debounce(&dir.path_str(), Duration::from_millis(40), sink);

        runtime().block_on(async {
            std::fs::write(dir.path().join("ok.txt"), b"ok").expect("write ok file");
            assert!(rx.recv().await.is_some());
        });

        watcher.stop();

        assert!(
            diag_sink.snapshot().is_empty(),
            "normal watcher lifecycle should emit zero diagnostics"
        );

        // b) 监听不存在的路径应产生恰好 1 条隐私隔离的错误诊断日志。
        let (fail_sink, _, _) = ChannelSink::channel();
        let failed_watcher = FileWatcher::start_with_debounce(
            &missing_path_str,
            Duration::from_millis(40),
            fail_sink,
        );

        failed_watcher.stop();
    });

    let logs = diag_sink.snapshot();
    assert_eq!(logs.len(), 1);

    let entry = &logs[0];
    assert_eq!(entry.category, "FileWatcher");
    assert_eq!(entry.level, DiagnosticLevel::Error);
    assert_eq!(entry.message, "文件事件监听启动失败");
    assert!(!entry.message.contains("secret-repo-path-42"));

    let has_private_path = entry.fields.iter().any(|field| {
        field.label == "path"
            && matches!(
                &field.value,
                DiagnosticField::Private(value) if value.contains("secret-repo-path-42")
            )
    });

    assert!(
        has_private_path,
        "expected Private path field containing secret-repo-path-42, got {:?}",
        entry.fields
    );

    let public_leaks_path = entry.fields.iter().any(|field| {
        matches!(
            &field.value,
            DiagnosticField::Public(value) if value.contains("secret-repo-path-42")
        )
    });

    assert!(
        !public_leaks_path,
        "public diagnostic fields must never contain private path: {:?}",
        entry.fields
    );
}

#[test]
fn broken_git_pointer_does_not_break_watch_path_resolution() {
    let dir = TempDir::new("spooky-watcher-broken-git");
    std::fs::write(dir.path().join(".git"), "gitdir: /nonexistent/path/42\n")
        .expect("write broken .git pointer");

    let resolved = resolve_watch_paths(dir.path());
    assert_eq!(resolved, vec![dir.path().to_path_buf()]);
}

/// 排空通道内当前已经到达的所有待处理信号。
fn drain_channel(receiver: &mut mpsc::UnboundedReceiver<()>) {
    while receiver.try_recv().is_ok() {}
}
