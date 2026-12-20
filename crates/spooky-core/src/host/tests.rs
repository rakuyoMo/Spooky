//! `host` 模块跨平台单元测试：目录浏览、仓库扫描、初始化、克隆与进度解析。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::files::strip_windows_verbatim_prefix;
use crate::git::test_support::TempGitRepo;
use crate::git::{GitError, GitExecutionError, GitOperationEvent};
use crate::process::ProcessTerminationStatus;
use crate::runtime::CancelToken;
use crate::ssh::{RemoteCommandResult, SshError, SshErrorKind, SshOperationError};

#[cfg(unix)]
use crate::git::GitErrorKind;

use super::progress::{CloneProgress, CloneProgressParser, CloneProgressPhase};
use super::{
    CloneOperationSink, CloneOptions, HostOperationError, HostScanSink, ScanCollector,
    check_connection_local, classify_remote_script_error, clone_arguments, clone_local,
    directory_name_for_url, initialize_local, join_host_path, list_local, normalize_host_path,
    parent_path, parse_directory_list, parse_path_status, scan_local, status_local,
};

#[cfg(any(windows, test))]
use super::{join_windows_path, normalize_windows_path};

/// 生成唯一临时目录的全局自增计数器。
static TEMP_HOST_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 自动清理的独立临时目录测试夹具。
struct TempHostDir {
    /// 规范化后的根目录绝对路径。
    root: PathBuf,
}

impl TempHostDir {
    /// 创建带唯一后缀的空临时目录。
    fn new(prefix: &str) -> Self {
        let seq = TEMP_HOST_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw =
            std::env::temp_dir().join(format!("spooky-{prefix}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&raw);
        std::fs::create_dir_all(&raw).expect("create temp host dir");

        let canonical = std::fs::canonicalize(&raw).unwrap_or(raw);
        let root = strip_windows_verbatim_prefix(&canonical);

        Self { root }
    }

    /// 返回根目录路径引用。
    fn path(&self) -> &Path {
        &self.root
    }

    /// 返回根目录的字符串表示。
    fn path_str(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }
}

impl Drop for TempHostDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        restore_directory_permissions(&self.root);

        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 递归恢复 Unix 目录的可读写权限，避免测试中设成只读或无权限导致清理失败。
#[cfg(unix)]
fn restore_directory_permissions(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));

    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();

            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                restore_directory_permissions(&path);
            }
        }
    }
}

/// 收集流式仓库扫描结果的测试接收端。
struct RecordingScanSink {
    /// 已发现的仓库根路径列表。
    paths: Mutex<Vec<String>>,

    /// 收到首个结果时可选触发的取消令牌。
    cancel_on_first: Option<CancelToken>,
}

impl RecordingScanSink {
    /// 创建不触发自动取消的扫描接收端。
    fn new() -> Self {
        Self {
            paths: Mutex::new(Vec::new()),
            cancel_on_first: None,
        }
    }

    /// 创建收到首个仓库路径即取消扫描的接收端。
    fn cancelling_on_first(cancel: CancelToken) -> Self {
        Self {
            paths: Mutex::new(Vec::new()),
            cancel_on_first: Some(cancel),
        }
    }

    /// 读取已收集到的路径快照。
    fn snapshot(&self) -> Vec<String> {
        self.paths.lock().expect("scan sink lock").clone()
    }
}

impl HostScanSink for RecordingScanSink {
    fn on_repository(&self, path: String) {
        self.paths.lock().expect("scan sink lock").push(path);

        if let Some(cancel) = &self.cancel_on_first {
            cancel.cancel();
        }
    }
}

/// 记录克隆生命周期事件与进度快照的测试接收端。
struct RecordingCloneSink {
    /// 收到的事件名称序列（仅记录 `started`）。
    started_count: Mutex<usize>,

    /// 收到的实时克隆进度列表。
    progress: Mutex<Vec<CloneProgress>>,

    /// 首次收到 `10%` 进度时触发的异步通知器（用于确定性取消测试）。
    #[cfg(unix)]
    notify_on_percent_10: Option<Arc<tokio::sync::Notify>>,
}

impl RecordingCloneSink {
    /// 创建仅记录事件与进度的克隆接收端。
    fn new() -> Self {
        Self {
            started_count: Mutex::new(0),
            progress: Mutex::new(Vec::new()),
            #[cfg(unix)]
            notify_on_percent_10: None,
        }
    }

    /// 创建在收到 `10%` 进度后立即唤醒指定通知器的接收端。
    #[cfg(unix)]
    fn notifying_on_10(notify: Arc<tokio::sync::Notify>) -> Self {
        Self {
            started_count: Mutex::new(0),
            progress: Mutex::new(Vec::new()),
            notify_on_percent_10: Some(notify),
        }
    }

    /// 读取收到 `Started` 事件的总次数。
    fn started_count(&self) -> usize {
        *self.started_count.lock().expect("started count lock")
    }

    /// 读取已记录的克隆进度快照列表。
    fn progress_list(&self) -> Vec<CloneProgress> {
        self.progress.lock().expect("progress lock").clone()
    }
}

impl CloneOperationSink for RecordingCloneSink {
    fn on_event(&self, event: GitOperationEvent) {
        if matches!(event, GitOperationEvent::Started) {
            *self.started_count.lock().expect("started count lock") += 1;
        }
    }

    fn on_progress(&self, progress: CloneProgress) {
        #[cfg(unix)]
        let reached_ten = progress.percent == Some(10);

        self.progress.lock().expect("progress lock").push(progress);

        #[cfg(unix)]
        if reached_ten && let Some(notify) = &self.notify_on_percent_10 {
            notify.notify_one();
        }
    }
}

/// 将本机路径格式化为跨平台 `file://` URL（兼容 Windows 盘符前缀）。
fn local_file_url(path: &Path) -> String {
    #[cfg(windows)]
    {
        format!("file:///{}", path.to_string_lossy().replace('\\', "/"))
    }

    #[cfg(not(windows))]
    {
        format!("file://{}", path.display())
    }
}

/// 按指定字节块大小流式喂入 `CloneProgressParser` 并收集全部返回进度。
fn parse_progress_chunks(data: &[u8], chunk_size: usize) -> Vec<CloneProgress> {
    let mut parser = CloneProgressParser::new();
    let mut progress = Vec::new();

    for chunk in data.chunks(chunk_size) {
        if let Some(latest) = parser.receive(chunk) {
            progress.push(latest);
        }
    }

    progress
}

#[tokio::test]
async fn directory_listing_covers_entries_permissions_symlinks_and_failures() {
    let temp = TempHostDir::new("host-list");
    let root = temp.path();

    // Windows NTFS 禁止文件名包含 `"` 等保留字符，分别使用各平台合法的极端字符。
    #[cfg(unix)]
    let special_name = "仓 库'\"";

    #[cfg(windows)]
    let special_name = "仓 库'[1]";

    for name in [
        "b",
        "A",
        special_name,
        ".hidden",
        "repo/.git",
        "worktree",
        "locked",
    ] {
        std::fs::create_dir_all(root.join(name)).expect("create subdirectory");
    }

    std::fs::write(root.join("worktree/.git"), b"gitdir: /elsewhere\n").expect("write gitfile");
    std::fs::write(root.join("f.txt"), b"file").expect("write regular file");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        std::os::unix::fs::symlink(root.join("b"), root.join("link")).expect("create symlink");
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000))
            .expect("lock subdirectory");
    }

    let root_with_slash = format!("{}/", temp.path_str());
    let entries = list_local(&root_with_slash, CancelToken::new())
        .await
        .expect("list local root");

    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();

    #[cfg(unix)]
    assert_eq!(
        names,
        vec![
            ".hidden",
            "A",
            "b",
            "link",
            "locked",
            "repo",
            "worktree",
            special_name
        ]
    );

    #[cfg(windows)]
    assert_eq!(
        names,
        vec![
            ".hidden",
            "A",
            "b",
            "locked",
            "repo",
            "worktree",
            special_name
        ]
    );

    // 确认仅列出目录，文件不出现，且含特殊字符的子目录路径拼接正确。
    assert!(!names.contains(&"f.txt"));
    let special = entries
        .iter()
        .find(|entry| entry.name == special_name)
        .expect("special entry");
    assert_eq!(Path::new(&special.path), root.join(special_name));

    let repo_entry = entries.iter().find(|entry| entry.name == "repo").unwrap();
    let worktree_entry = entries
        .iter()
        .find(|entry| entry.name == "worktree")
        .unwrap();
    let plain_entry = entries.iter().find(|entry| entry.name == "b").unwrap();

    assert!(repo_entry.is_repository);
    assert!(worktree_entry.is_repository);
    assert!(!plain_entry.is_repository);
    assert!(
        entries
            .iter()
            .find(|entry| entry.name == "A")
            .unwrap()
            .is_readable
    );

    #[cfg(unix)]
    {
        assert!(
            entries
                .iter()
                .find(|entry| entry.name == "link")
                .unwrap()
                .is_readable
        );
        assert!(
            !entries
                .iter()
                .find(|entry| entry.name == "locked")
                .unwrap()
                .is_readable
        );

        let locked_err = list_local(&root.join("locked").to_string_lossy(), CancelToken::new())
            .await
            .expect_err("unreadable root must fail");
        assert_eq!(locked_err, HostOperationError::PermissionDenied(None));
    }

    let missing_err = list_local(&root.join("missing").to_string_lossy(), CancelToken::new())
        .await
        .expect_err("missing root must fail");
    assert_eq!(missing_err, HostOperationError::MissingDirectory(None));

    let file_err = list_local(&root.join("f.txt").to_string_lossy(), CancelToken::new())
        .await
        .expect_err("file path must fail");
    assert_eq!(file_err, HostOperationError::NotDirectory(None));

    let rel_err = list_local("relative/path", CancelToken::new())
        .await
        .expect_err("relative path must fail");
    assert_eq!(rel_err, HostOperationError::AbsolutePathRequired);

    let nul_err = list_local("/tmp/bad\0path", CancelToken::new())
        .await
        .expect_err("NUL byte path must fail");
    assert_eq!(nul_err, HostOperationError::AbsolutePathRequired);
}

#[tokio::test]
async fn path_status_and_output_parsers_cover_all_states_and_windows_paths() {
    let temp = TempHostDir::new("host-status");
    let root = temp.path();

    std::fs::create_dir_all(root.join("empty")).expect("create empty");
    std::fs::create_dir_all(root.join("repo/.git")).expect("create repo");
    std::fs::write(root.join("f.txt"), b"file").expect("create file");

    let missing = status_local(&root.join("missing").to_string_lossy(), CancelToken::new())
        .await
        .expect("missing status");
    assert!(
        !missing.exists && !missing.is_directory && !missing.is_readable && !missing.is_writable
    );
    assert!(!missing.is_empty && !missing.is_repository);

    let empty = status_local(&root.join("empty").to_string_lossy(), CancelToken::new())
        .await
        .expect("empty status");
    assert!(empty.exists && empty.is_directory && empty.is_readable && empty.is_writable);
    assert!(empty.is_empty && !empty.is_repository);

    let repo = status_local(&root.join("repo").to_string_lossy(), CancelToken::new())
        .await
        .expect("repo status");
    assert!(repo.is_repository && !repo.is_empty);

    let file = status_local(&root.join("f.txt").to_string_lossy(), CancelToken::new())
        .await
        .expect("file status");
    assert!(file.exists && !file.is_directory && file.is_readable && !file.is_empty);

    // 根目录 `"/"` 下拼接不得产生双斜杠。
    assert_eq!(normalize_host_path("/", true).unwrap(), "/");
    assert_eq!(
        normalize_host_path("/srv/repos///", true).unwrap(),
        "/srv/repos"
    );
    assert_eq!(parent_path("/srv/repos", true), "/srv");
    assert_eq!(parent_path("/srv", true), "/");
    assert_eq!(parent_path("/", true), "/");
    assert_eq!(join_host_path("/", "app", true), "/app");
    assert_eq!(join_host_path("/srv", "app", true), "/srv/app");

    let parsed_list = parse_directory_list(b"10usr\x0001b\0x\0", "/");
    let parsed_paths: Vec<&str> = parsed_list
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(parsed_paths, vec!["/b", "/usr"]);
    assert!(parsed_list[0].is_repository);
    assert!(!parsed_list[0].is_readable);

    // 6 位标记输出解析与非法输入拦截。
    let valid_status = parse_path_status(b"110110\n").expect("valid status");
    assert!(valid_status.is_writable);
    assert_eq!(parse_path_status(b"11011\n"), None);
    assert_eq!(parse_path_status(b"110112\n"), None);
    assert_eq!(parse_path_status(b"110110"), None);

    // Windows 盘符与 UNC 路径规范化规则。
    assert_eq!(normalize_windows_path(r"C:\").unwrap(), r"C:\");
    assert_eq!(normalize_windows_path(r"C:\\\\").unwrap(), r"C:\");
    assert_eq!(
        normalize_windows_path(r"C:\Users\me\").unwrap(),
        r"C:\Users\me"
    );
    assert_eq!(
        normalize_windows_path(r"\\server\share\dir\").unwrap(),
        r"\\server\share\dir"
    );
    assert_eq!(
        normalize_windows_path("//server/share/").unwrap(),
        "//server/share"
    );
    assert_eq!(
        normalize_windows_path(r"\\server\").unwrap_err(),
        HostOperationError::AbsolutePathRequired
    );
    assert_eq!(join_windows_path(r"C:\", "repo"), r"C:\repo");
    assert_eq!(join_windows_path(r"C:\src", "repo"), r"C:\src\repo");
    assert_eq!(
        normalize_host_path("relative", true),
        Err(HostOperationError::AbsolutePathRequired)
    );
}

#[test]
fn classify_remote_script_error_maps_exit_codes_and_cancellation() {
    let missing =
        classify_remote_script_error(SshOperationError::CommandFailed(RemoteCommandResult::new(
            vec!["perl".to_owned()],
            Vec::new(),
            b"No such file or directory\n".to_vec(),
            Some(ProcessTerminationStatus::Exited(2)),
            false,
        )));
    assert!(matches!(
        missing,
        HostOperationError::MissingDirectory(Some(_))
    ));

    let perm =
        classify_remote_script_error(SshOperationError::CommandFailed(RemoteCommandResult::new(
            vec!["perl".to_owned()],
            Vec::new(),
            b"Permission denied\n".to_vec(),
            Some(ProcessTerminationStatus::Exited(3)),
            false,
        )));
    assert!(matches!(
        perm,
        HostOperationError::PermissionDenied(Some(_))
    ));

    let disk =
        classify_remote_script_error(SshOperationError::CommandFailed(RemoteCommandResult::new(
            vec!["perl".to_owned()],
            Vec::new(),
            b"Operation not permitted\n".to_vec(),
            Some(ProcessTerminationStatus::Exited(3)),
            false,
        )));
    assert!(matches!(
        disk,
        HostOperationError::DiskAccessDenied(Some(_))
    ));

    let not_dir =
        classify_remote_script_error(SshOperationError::CommandFailed(RemoteCommandResult::new(
            vec!["perl".to_owned()],
            Vec::new(),
            b"Not a directory\n".to_vec(),
            Some(ProcessTerminationStatus::Exited(4)),
            false,
        )));
    assert!(matches!(not_dir, HostOperationError::NotDirectory(Some(_))));

    let cancelled = classify_remote_script_error(SshOperationError::Cancelled(
        RemoteCommandResult::new(Vec::new(), Vec::new(), Vec::new(), None, true),
    ));
    assert!(matches!(
        cancelled,
        HostOperationError::Execution(GitExecutionError::Git(err)) if err.is_cancelled()
    ));

    let conn = classify_remote_script_error(SshOperationError::Connection(SshError::new(
        SshErrorKind::Unavailable,
    )));
    assert!(matches!(
        conn,
        HostOperationError::Execution(GitExecutionError::Ssh(_))
    ));
}

#[tokio::test]
async fn local_scan_and_collector_cover_pruning_symlinks_root_cases_and_cancel() {
    let fixture = TempHostDir::new("host-scan-root");
    let outside = TempHostDir::new("host-scan-outside");

    // Windows NTFS 禁止路径包含 `"` 等保留字符，分别使用各平台合法的极端字符。
    #[cfg(unix)]
    let (scan_root_name, special_repo, special_sub) =
        ("扫描 根'\"", "b c/仓'库\"", "b c/仓'库\"/sub");

    #[cfg(windows)]
    let (scan_root_name, special_repo, special_sub) =
        ("扫描 根'[1]", "b c/仓'库[1]", "b c/仓'库[1]/sub");

    let root = fixture.path().join(scan_root_name);

    #[cfg(unix)]
    let locked = root.join("locked");

    let repos = ["a", special_repo, "deep/er/repo"];
    let skipped = ["a/nested", ".hidden/repo", "locked/repo", special_sub];

    for rel in repos.iter().chain(skipped.iter()) {
        std::fs::create_dir_all(root.join(rel).join(".git")).expect("create repo dir");
    }

    std::fs::create_dir_all(root.join("worktree")).expect("create worktree");
    std::fs::write(root.join("worktree/.git"), b"gitdir: /elsewhere\n").expect("write gitfile");
    std::fs::create_dir_all(outside.path().join("external/.git")).expect("create outside repo");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        std::os::unix::fs::symlink(outside.path(), root.join("link"))
            .expect("create child symlink");
        std::os::unix::fs::symlink(&root, fixture.path().join("root-link"))
            .expect("create root symlink");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("lock subdir");
    }

    let sink = Arc::new(RecordingScanSink::new());
    let root_str = root.to_string_lossy().into_owned();

    scan_local(
        &root_str,
        Arc::clone(&sink) as Arc<dyn HostScanSink>,
        CancelToken::new(),
    )
    .await
    .expect("scan local");

    let mut expected: Vec<String> = repos
        .iter()
        .chain(std::iter::once(&"worktree"))
        .map(|rel| {
            let mut path = root.clone();

            for part in rel.split('/') {
                path.push(part);
            }

            path.to_string_lossy().into_owned()
        })
        .collect();

    #[cfg(windows)]
    {
        // Windows 下 `locked` 无法通过 POSIX 0o000 禁止读取，因此跳过列表不含 `locked/repo` 外仍会扫到 `locked/repo`。
        expected.push(
            root.join("locked")
                .join("repo")
                .to_string_lossy()
                .into_owned(),
        );
    }

    expected.sort();

    let mut found = sink.snapshot();
    found.sort();
    assert_eq!(found, expected);

    // 根目录本身为符号链接时应跟随起点进入扫描。
    #[cfg(unix)]
    {
        let link_sink = Arc::new(RecordingScanSink::new());
        let link_str = fixture
            .path()
            .join("root-link")
            .to_string_lossy()
            .into_owned();

        scan_local(
            &link_str,
            Arc::clone(&link_sink) as Arc<dyn HostScanSink>,
            CancelToken::new(),
        )
        .await
        .expect("scan symlinked root");

        assert_eq!(link_sink.snapshot().len(), expected.len());
    }

    // `ScanCollector` 跨 5 字节分块拼接与同前缀不误丢验证。
    let mut collector = ScanCollector::new();
    let raw = b"/s/a/.git\0/s/a/n/.git\0/s/ab/.git\0";
    assert!(collector.receive(&raw[..5]).is_empty());
    assert_eq!(
        collector.receive(&raw[5..]),
        vec!["/s/a".to_owned(), "/s/ab".to_owned()]
    );

    // 根目录本身即是仓库时只报告根目录自身，不继续向下扫描。
    let repo_root_sink = Arc::new(RecordingScanSink::new());
    let repo_root = root.join("a").to_string_lossy().into_owned();

    scan_local(
        &repo_root,
        Arc::clone(&repo_root_sink) as Arc<dyn HostScanSink>,
        CancelToken::new(),
    )
    .await
    .expect("scan repo root");
    assert_eq!(repo_root_sink.snapshot(), vec![repo_root]);

    // 根目录不存在与不可读应立即报错。
    let missing_err = scan_local(
        &root.join("missing").to_string_lossy(),
        Arc::new(RecordingScanSink::new()),
        CancelToken::new(),
    )
    .await
    .expect_err("missing root must fail");
    assert_eq!(missing_err, HostOperationError::MissingDirectory(None));

    #[cfg(unix)]
    {
        let denied_err = scan_local(
            &locked.to_string_lossy(),
            Arc::new(RecordingScanSink::new()),
            CancelToken::new(),
        )
        .await
        .expect_err("unreadable root must fail");
        assert_eq!(denied_err, HostOperationError::PermissionDenied(None));
    }

    // 收到首个结果后经 `CancelToken` 立即取消，不依赖固定延时。
    let many_dir = fixture.path().join("many");

    for index in 0..50 {
        std::fs::create_dir_all(many_dir.join(format!("r{index}/.git"))).expect("create many repo");
    }

    let cancel = CancelToken::new();
    let cancel_sink = Arc::new(RecordingScanSink::cancelling_on_first(cancel.clone()));
    let many_str = many_dir.to_string_lossy().into_owned();

    scan_local(
        &many_str,
        Arc::clone(&cancel_sink) as Arc<dyn HostScanSink>,
        cancel,
    )
    .await
    .expect("cancelled scan returns Ok");

    assert_eq!(cancel_sink.snapshot().len(), 1);
    assert!(
        status_local(&many_str, CancelToken::new())
            .await
            .expect("status after cancel")
            .is_directory
    );
}

#[tokio::test]
async fn initialize_local_creates_nested_repos_and_rejects_invalid_paths() {
    let repo = TempGitRepo::new();
    let base = repo.path().parent().expect("temp root");
    let runner = repo.runner();

    #[cfg(unix)]
    let repo_leaf = "仓'库\"";

    #[cfg(windows)]
    let repo_leaf = "仓'库[1]";

    let target = base.join("新 建").join(repo_leaf);
    let target_with_slash = format!("{}/", target.to_string_lossy());
    let initialized = initialize_local(&runner, &target_with_slash, CancelToken::new())
        .await
        .expect("initialize nested repo");

    assert_eq!(initialized, target.to_string_lossy());
    assert!(target.join(".git").join("HEAD").exists());

    let existing = base.join("existing");
    std::fs::create_dir_all(&existing).expect("create existing dir");
    let existing_str = existing.to_string_lossy().into_owned();

    initialize_local(&runner, &existing_str, CancelToken::new())
        .await
        .expect("initialize existing dir");
    assert!(existing.join(".git").join("HEAD").exists());

    let plain_file = base.join("plain-file");
    std::fs::write(&plain_file, b"x").expect("write file");

    let not_dir = initialize_local(&runner, &plain_file.to_string_lossy(), CancelToken::new())
        .await
        .expect_err("file path must fail");
    assert_eq!(not_dir, HostOperationError::NotDirectory(None));

    let rel = initialize_local(&runner, "relative", CancelToken::new())
        .await
        .expect_err("relative path must fail");
    assert_eq!(rel, HostOperationError::AbsolutePathRequired);
}

#[test]
fn clone_progress_fixture_chunks_single_lines_and_url_helpers_match_contracts() {
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../Tests/SpookyKitTests/Fixtures/clone-progress.txt");
    let data = std::fs::read(&fixture_path).expect("read clone-progress.txt fixture");

    let one_byte = parse_progress_chunks(&data, 1);
    let seven_byte = parse_progress_chunks(&data, 7);
    let whole_chunk = parse_progress_chunks(&data, usize::MAX);

    // 1 字节与 7 字节切法得到的进度序列完全一致；整块喂入最后一条也与之一致。
    assert_eq!(seven_byte, one_byte);
    assert!(!one_byte.is_empty());
    assert_eq!(whole_chunk.last(), one_byte.last());

    let phases: Vec<CloneProgressPhase> = one_byte.iter().map(|item| item.phase).collect();
    assert_eq!(
        phases.first().copied(),
        Some(CloneProgressPhase::Enumerating)
    );
    assert!(phases.contains(&CloneProgressPhase::Counting));
    assert!(phases.contains(&CloneProgressPhase::Compressing));
    assert!(phases.contains(&CloneProgressPhase::Receiving));
    assert!(phases.contains(&CloneProgressPhase::Resolving));
    assert_eq!(
        phases
            .iter()
            .filter(|&&phase| phase == CloneProgressPhase::Enumerating)
            .count(),
        2
    );

    let last_receiving = one_byte
        .iter()
        .rfind(|item| item.phase == CloneProgressPhase::Receiving)
        .expect("receiving progress exists");
    assert_eq!(last_receiving.percent, Some(100));
    assert_eq!(Some(last_receiving.completed), last_receiving.total);
    assert_eq!(last_receiving.fraction(), Some(1.0));

    // 单行解析、SVN 修订行、跨块 UTF-8 与行尾等待。
    assert_eq!(
        CloneProgressParser::parse_line("r123 = deadbeef (refs/remotes/git-svn)"),
        Some(CloneProgress {
            phase: CloneProgressPhase::SvnRevision,
            percent: None,
            completed: 123,
            total: None,
        })
    );
    assert_eq!(
        CloneProgressParser::parse_line("Cloning into '/tmp/clone'..."),
        None
    );
    assert_eq!(
        CloneProgressParser::parse_line("Checking connectivity: 12, done."),
        None
    );

    let mut parser = CloneProgressParser::new();
    let utf8_line = "Cloning into '/tmp/仓库'...\nReceiving objects:  10% (1/10)\r".as_bytes();
    let split = utf8_line.iter().position(|&b| b == 0xE4).unwrap() + 1;
    assert_eq!(parser.receive(&utf8_line[..split]), None);
    assert_eq!(parser.receive(&utf8_line[split..utf8_line.len() - 3]), None);
    assert_eq!(
        parser
            .receive(&utf8_line[utf8_line.len() - 3..])
            .and_then(|item| item.percent),
        Some(10)
    );

    assert_eq!(parser.receive(b"Receiving objects:  20% (2/10)"), None);
    assert_eq!(
        parser.receive(b"\n").and_then(|item| item.percent),
        Some(20)
    );

    // URL 默认目录名与防选项注入参数构造。
    assert_eq!(
        directory_name_for_url("git@github.com:rakuyoMo/Spooky.git").as_deref(),
        Some("Spooky")
    );
    assert_eq!(
        directory_name_for_url("https://example.com/team/app/").as_deref(),
        Some("app")
    );
    assert_eq!(
        directory_name_for_url("ssh://host/srv/仓库 名/.git").as_deref(),
        Some("仓库 名")
    );
    assert_eq!(
        directory_name_for_url("/Users/me/source 源").as_deref(),
        Some("source 源")
    );
    assert_eq!(directory_name_for_url("host:repo").as_deref(), Some("repo"));
    assert_eq!(directory_name_for_url("https://"), None);
    assert_eq!(directory_name_for_url(".."), None);

    assert_eq!(
        clone_arguments(
            "--upload-pack=touch /tmp/x",
            "/srv/x",
            &CloneOptions {
                recurse_submodules: true,
                lfs: false,
            },
        ),
        vec![
            "clone",
            "--progress",
            "--recurse-submodules",
            "--",
            "--upload-pack=touch /tmp/x",
            "/srv/x",
        ]
    );
}

#[tokio::test]
async fn local_clone_and_connection_check_cover_progress_events_and_cleanup() {
    let source = TempGitRepo::new();
    source.write_file("file.txt", b"content 0\n");
    source.commit_all("commit 0");
    source.write_file("file.txt", b"content 1\n");
    source.commit_all("commit 1");

    let base = TempHostDir::new("host-clone-dest");

    #[cfg(unix)]
    let target_name = "克 隆'\"";

    #[cfg(windows)]
    let target_name = "克 隆'[1]";

    let target = base.path().join(target_name);
    let target_str = target.to_string_lossy().into_owned();
    let url = local_file_url(source.path());
    let sink = Arc::new(RecordingCloneSink::new());

    check_connection_local(&source.runner(), &url, &target_str, CancelToken::new())
        .await
        .expect("check connection succeeds");
    assert!(!target.exists());

    let result = clone_local(
        &source.runner(),
        &url,
        &target_str,
        &CloneOptions::default(),
        None,
        Some(Arc::clone(&sink) as Arc<dyn CloneOperationSink>),
        CancelToken::new(),
    )
    .await
    .expect("clone local succeeds");

    assert_eq!(&result.arguments[..3], &["clone", "--progress", "--"]);
    assert_eq!(sink.started_count(), 1);
    assert_eq!(
        sink.progress_list().last().and_then(|item| item.percent),
        Some(100)
    );

    let cloned_head = source
        .runner_at(&target)
        .run(
            &["rev-parse".to_owned(), "HEAD".to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("cloned HEAD");
    let source_head = source
        .runner()
        .run(
            &["rev-parse".to_owned(), "HEAD".to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("source HEAD");
    assert_eq!(cloned_head, source_head);

    // 源仓库缺失：连接检查与克隆均失败（退出码 128）且新建目标目录被清理。
    let missing_url = base
        .path()
        .join("missing.git")
        .to_string_lossy()
        .into_owned();
    let created = base.path().join("target").to_string_lossy().into_owned();

    let check_err =
        check_connection_local(&source.runner(), &missing_url, &created, CancelToken::new())
            .await
            .expect_err("missing connection check fails");
    assert!(matches!(
        check_err,
        HostOperationError::Execution(GitExecutionError::Git(GitError { result, .. }))
            if result.exit_code() == Some(128)
                && String::from_utf8_lossy(&result.stderr).contains("missing.git")
    ));
    assert!(!Path::new(&created).exists());

    let clone_err = clone_local(
        &source.runner(),
        &missing_url,
        &created,
        &CloneOptions::default(),
        None,
        None,
        CancelToken::new(),
    )
    .await
    .expect_err("missing clone fails");
    assert!(matches!(
        clone_err,
        HostOperationError::Execution(GitExecutionError::Git(GitError { result, .. }))
            if result.exit_code() == Some(128)
                && String::from_utf8_lossy(&result.stderr).contains("missing.git")
    ));
    assert!(!Path::new(&created).exists());

    // 已有非空目录克隆失败时，原目录内容必须完整保留。
    let occupied = base.path().join("occupied");
    std::fs::create_dir_all(&occupied).expect("create occupied dir");
    std::fs::write(occupied.join("keep.txt"), b"keep").expect("write keep.txt");

    let occupied_err = clone_local(
        &source.runner(),
        source.path_str(),
        &occupied.to_string_lossy(),
        &CloneOptions::default(),
        None,
        None,
        CancelToken::new(),
    )
    .await
    .expect_err("occupied directory must fail");
    assert!(matches!(
        occupied_err,
        HostOperationError::Execution(GitExecutionError::Git(GitError { result, .. }))
            if String::from_utf8_lossy(&result.stderr).contains("already exists")
    ));
    assert!(occupied.join("keep.txt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn local_clone_handles_deterministic_cancellation_and_missing_lfs() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    let repo = TempGitRepo::new();
    let temp = TempHostDir::new("host-clone-interrupt");

    // 构造 FIFO 实现零延时、零轮询的确定性挂起与取消同步。
    let fifo_path = temp.path().join("hold.fifo");
    let fifo_c = CString::new(fifo_path.as_os_str().as_bytes()).expect("fifo cstr");

    // SAFETY: `fifo_c` 为有效 NUL 结尾路径，权限 `0o600` 仅创建测试 FIFO。
    assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);

    let _fifo_keepalive = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo_path)
        .expect("keep fifo open");

    let waiting_git = temp.path().join("git-waiting");
    let waiting_body = format!(
        "#!/bin/sh\nprintf 'Receiving objects:  10%% (1/10)\\r' >&2\nexec /bin/cat < '{}'\n",
        fifo_path.display()
    );
    std::fs::write(&waiting_git, waiting_body).expect("write waiting git");
    std::fs::set_permissions(&waiting_git, std::fs::Permissions::from_mode(0o700))
        .expect("chmod waiting git");

    let mut waiting_runner = repo.runner();
    waiting_runner = waiting_runner.with_fixed_settings(crate::git::LocalGitSettings {
        git_executable: waiting_git.to_string_lossy().into_owned(),
        ..crate::git::LocalGitSettings::default()
    });

    let cancelled_dest = temp.path().join("cancelled");
    let notify = Arc::new(tokio::sync::Notify::new());
    let sink = Arc::new(RecordingCloneSink::notifying_on_10(Arc::clone(&notify)));
    let cancel = CancelToken::new();

    let clone_cancel = cancel.clone();
    let clone_dest_str = cancelled_dest.to_string_lossy().into_owned();
    let clone_task = tokio::spawn(async move {
        clone_local(
            &waiting_runner,
            "file:///unused",
            &clone_dest_str,
            &CloneOptions::default(),
            None,
            Some(sink),
            clone_cancel,
        )
        .await
    });

    notify.notified().await;
    cancel.cancel();

    let outcome = clone_task.await.expect("join clone task");
    let err = outcome.expect_err("cancelled clone returns error");
    assert!(matches!(
        err,
        HostOperationError::Execution(GitExecutionError::Git(git_err))
            if git_err.is_cancelled() && git_err.kind == GitErrorKind::Cancelled
    ));
    assert!(!cancelled_dest.exists());

    // 无 `git-lfs` 时在克隆前报 `LfsUnavailable` 并清理新建目录。
    let without_lfs_git = temp.path().join("git-without-lfs");
    std::fs::write(
        &without_lfs_git,
        "#!/bin/sh\necho \"git: 'lfs' is not a git command.\" >&2\nexit 1\n",
    )
    .expect("write no-lfs git");
    std::fs::set_permissions(&without_lfs_git, std::fs::Permissions::from_mode(0o700))
        .expect("chmod no-lfs git");

    let no_lfs_runner = repo
        .runner()
        .with_fixed_settings(crate::git::LocalGitSettings {
            git_executable: without_lfs_git.to_string_lossy().into_owned(),
            ..crate::git::LocalGitSettings::default()
        });

    let lfs_dest = temp.path().join("lfs-dest");
    let lfs_err = clone_local(
        &no_lfs_runner,
        "file:///unused",
        &lfs_dest.to_string_lossy(),
        &CloneOptions {
            recurse_submodules: false,
            lfs: true,
        },
        None,
        None,
        CancelToken::new(),
    )
    .await
    .expect_err("missing lfs must fail");

    match lfs_err {
        HostOperationError::LfsUnavailable(result) => {
            assert_eq!(result.arguments, vec!["lfs", "version"]);
        }

        other => panic!("expected LfsUnavailable, got {other:?}"),
    }

    assert!(!lfs_dest.exists());
}
