use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::git::{GitLocation, GitRunner, GitRuntime};
use crate::runtime::CancelToken;
use crate::ssh::{SshConfig, SshRuntime, WrapperBundle};

use super::*;

/// 生成唯一临时测试目录的自增计数器。
static TEMP_FILES_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 自动清理的本机测试工作区临时目录。
struct TempDir {
    /// 经过规范化并剥离 Windows 逐字前缀的根目录路径。
    root: PathBuf,
}

impl TempDir {
    /// 创建带进程号与序号隔离的临时目录。
    fn new() -> Self {
        let seq = TEMP_FILES_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw =
            std::env::temp_dir().join(format!("spooky-files-test-{}-{seq}", std::process::id()));

        std::fs::create_dir_all(&raw).expect("failed to create temp dir");

        let canonical = std::fs::canonicalize(&raw).unwrap_or(raw);
        let root = strip_windows_verbatim_prefix(&canonical);

        Self { root }
    }

    /// 拼接子路径并返回绝对路径字符串。
    fn child_str(&self, rel: &str) -> String {
        self.root.join(rel).to_string_lossy().into_owned()
    }

    /// 构造指向本目录的本机 `GitRunner` 与 `RepositoryFiles`。
    fn files_service(&self) -> RepositoryFiles {
        let runtime = Arc::new(GitRuntime::new());
        let runner = GitRunner::new_local(self.root.to_string_lossy().into_owned(), runtime);
        RepositoryFiles::new(runner)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 构造用于纯路径规则验证的未连接远端 `RepositoryFiles`（不发起网络请求）。
fn remote_files_stub() -> RepositoryFiles {
    let wrapper = WrapperBundle {
        filename: "spooky-test-wrapper".to_owned(),
        source: Vec::new(),
    };
    let ssh_runtime = Arc::new(SshRuntime::new(wrapper));
    let conn = ssh_runtime.connection("test-host", "/srv/repo", SshConfig::default());
    let git_runtime = Arc::new(GitRuntime::new());
    let runner = GitRunner::new_remote(
        GitLocation::Remote {
            host: "test-host".to_owned(),
            path: "/srv/repo".to_owned(),
        },
        conn,
        git_runtime,
    );

    RepositoryFiles::new(runner)
}

#[tokio::test]
async fn read_batch_skips_missing_and_preserves_modification_dates() {
    let dir = TempDir::new();
    let files = dir.files_service();
    let cancel = CancelToken::new();

    // 空切片短路不执行任何 I/O。
    let empty = files.read(&[], cancel.clone()).await.expect("empty read");
    assert!(empty.is_empty());

    let path_a = dir.child_str("alpha.txt");
    let path_missing = dir.child_str("missing.txt");
    let path_b = dir.child_str("beta.bin");

    std::fs::write(&path_a, b"hello").expect("write alpha");
    std::fs::write(&path_b, [0u8, 1, 2, 255]).expect("write beta");

    let query = vec![path_a.clone(), path_missing, path_b.clone()];
    let plain = files
        .read(&query, cancel.clone())
        .await
        .expect("batch read");

    assert_eq!(
        plain,
        vec![
            (path_a.clone(), b"hello".to_vec()),
            (path_b.clone(), vec![0u8, 1, 2, 255]),
        ]
    );

    let dated = files
        .read_with_modification_dates(&query, cancel)
        .await
        .expect("read with modification dates");

    assert_eq!(dated.len(), 2);
    assert_eq!(dated[0].path, path_a);
    assert_eq!(dated[0].data, b"hello");
    assert!(dated[0].modified_unix_secs.is_some());
    assert_eq!(dated[1].path, path_b);
    assert_eq!(dated[1].data, vec![0u8, 1, 2, 255]);
    assert!(dated[1].modified_unix_secs.is_some());
}

#[test]
fn system_time_conversion_supports_pre_epoch_negative_timestamps() {
    let pre_epoch = UNIX_EPOCH - Duration::from_secs(42);
    let secs = system_time_to_unix_secs(pre_epoch).expect("pre-epoch timestamp");
    assert!((secs + 42.0).abs() < 1e-6);

    let post_epoch = UNIX_EPOCH + Duration::from_secs(1234);
    let post_secs = system_time_to_unix_secs(post_epoch).expect("post-epoch timestamp");
    assert!((post_secs - 1234.0).abs() < 1e-6);
}

#[tokio::test]
async fn read_rejects_files_exceeding_max_read_bytes() {
    let dir = TempDir::new();
    let files = dir.files_service();
    let huge_path = dir.child_str("huge.bin");

    // 通过稀疏文件设置逻辑长度超过 256 MiB，避免在测试中分配真实内存或磁盘块。
    let handle = File::create(&huge_path).expect("create huge file");
    handle
        .set_len((MAX_READ_BYTES + 1) as u64)
        .expect("set sparse length");
    drop(handle);

    let err = files
        .read(&[huge_path], CancelToken::new())
        .await
        .expect_err("oversized file should fail");

    assert_eq!(err, RepositoryFileError::TooLarge);
}

#[tokio::test]
async fn write_creates_and_overwrites_preserving_unix_permissions() {
    let dir = TempDir::new();
    let files = dir.files_service();
    let target = dir.child_str("config.txt");
    let cancel = CancelToken::new();

    files
        .write(&target, b"first", cancel.clone())
        .await
        .expect("initial write");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let perms = std::fs::Permissions::from_mode(0o750);
        std::fs::set_permissions(&target, perms).expect("set permissions");
    }

    files
        .write(&target, b"second-content", cancel)
        .await
        .expect("overwrite");

    let content = std::fs::read(&target).expect("read back");
    assert_eq!(content, b"second-content");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = std::fs::metadata(&target)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o750);
    }
}

#[tokio::test]
async fn download_copies_file_and_reports_conflicts_or_missing_source() {
    let dir = TempDir::new();
    let files = dir.files_service();
    let cancel = CancelToken::new();

    let source = dir.child_str("src.dat");
    let dest = dir.root.join("copied.dat");
    std::fs::write(&source, b"payload-123").expect("write source");

    files
        .download(&source, &dest, cancel.clone())
        .await
        .expect("download should succeed");
    assert_eq!(std::fs::read(&dest).expect("read dest"), b"payload-123");

    // 目标文件已存在时不得覆盖。
    let exists_err = files
        .download(&source, &dest, cancel.clone())
        .await
        .expect_err("existing destination should fail");
    assert!(matches!(exists_err, RepositoryFileError::Io { .. }));

    // 源文件缺失时返回 NotFound。
    let missing_src = dir.child_str("no-such-file");
    let fresh_dest = dir.root.join("fresh.dat");
    let missing_err = files
        .download(&missing_src, &fresh_dest, cancel)
        .await
        .expect_err("missing source should fail");
    assert_eq!(
        missing_err,
        RepositoryFileError::NotFound { path: missing_src }
    );
    assert!(!fresh_dest.exists());
}

#[tokio::test]
async fn remove_move_create_directory_and_remove_tree_behave_consistently() {
    let dir = TempDir::new();
    let files = dir.files_service();
    let cancel = CancelToken::new();

    // 空列表删除直接成功。
    files
        .remove(&[], cancel.clone())
        .await
        .expect("empty remove");

    let nested = dir.root.join("a/b/c");
    let nested_str = nested.to_string_lossy().into_owned();

    files
        .create_directory(&nested_str, cancel.clone())
        .await
        .expect("create nested dir");

    // 目录已存在时再次创建仍成功。
    files
        .create_directory(&nested_str, cancel.clone())
        .await
        .expect("idempotent create dir");
    assert!(nested.is_dir());

    let src_file = dir.child_str("a/b/c/item.txt");
    let moved_file = dir.child_str("a/b/moved.txt");
    let occupied_file = dir.child_str("a/b/occupied.txt");

    std::fs::write(&src_file, b"move-me").expect("write source");
    std::fs::write(&occupied_file, b"keep-me").expect("write occupied");

    // 目标已存在时拒绝移动并保留双方原内容。
    let conflict = files
        .move_file(&src_file, &occupied_file, cancel.clone())
        .await
        .expect_err("move to existing destination should fail");
    assert_eq!(conflict, RepositoryFileError::DestinationExists);
    assert_eq!(std::fs::read(&occupied_file).expect("occupied"), b"keep-me");

    files
        .move_file(&src_file, &moved_file, cancel.clone())
        .await
        .expect("move should succeed");
    assert!(!Path::new(&src_file).exists());
    assert_eq!(std::fs::read(&moved_file).expect("moved"), b"move-me");

    files
        .remove(&[moved_file.clone(), occupied_file.clone()], cancel.clone())
        .await
        .expect("remove files");
    assert!(!Path::new(&moved_file).exists());
    assert!(!Path::new(&occupied_file).exists());

    // 删除目录树与不存在路径的幂等行为。
    let tree_root = dir.child_str("a");
    files
        .remove_tree(&tree_root, cancel.clone())
        .await
        .expect("remove tree");
    assert!(!Path::new(&tree_root).exists());

    files
        .remove_tree(&tree_root, cancel)
        .await
        .expect("remove missing tree is no-op");
}

#[tokio::test]
async fn inspect_checks_exists_directory_entry_and_hooks() {
    let dir = TempDir::new();
    let files = dir.files_service();
    let cancel = CancelToken::new();

    // 空列表短路返回空结果。
    assert!(
        files
            .inspect(&[], PathInspection::Exists, cancel.clone())
            .await
            .expect("empty inspect")
            .is_empty()
    );

    let plain_file = dir.child_str("plain.txt");
    let hook_file = dir.child_str("pre-commit");
    let subdir = dir.child_str("subdir");
    let missing = dir.child_str("absent");

    std::fs::write(&plain_file, b"text").expect("write plain");
    std::fs::write(&hook_file, b"#!/bin/sh\n").expect("write hook");
    std::fs::create_dir(&subdir).expect("create subdir");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        std::fs::set_permissions(&plain_file, std::fs::Permissions::from_mode(0o644))
            .expect("chmod plain");
        std::fs::set_permissions(&hook_file, std::fs::Permissions::from_mode(0o755))
            .expect("chmod hook");
    }

    let targets = vec![
        plain_file.clone(),
        hook_file.clone(),
        subdir.clone(),
        missing.clone(),
    ];

    let exists = files
        .inspect(&targets, PathInspection::Exists, cancel.clone())
        .await
        .expect("inspect exists");
    assert_eq!(exists, vec![true, true, true, false]);

    let entries = files
        .inspect(&targets, PathInspection::DirectoryEntry, cancel.clone())
        .await
        .expect("inspect entries");
    assert_eq!(entries, vec![true, true, true, false]);

    let hooks = files
        .inspect(&targets, PathInspection::Hook, cancel.clone())
        .await
        .expect("inspect hooks");

    #[cfg(unix)]
    assert_eq!(hooks, vec![false, true, false, false]);

    #[cfg(windows)]
    assert_eq!(hooks, vec![true, true, false, false]);

    #[cfg(unix)]
    {
        let dangling = dir.child_str("dangling-link");
        std::os::unix::fs::symlink(dir.child_str("nowhere"), &dangling)
            .expect("create dangling symlink");

        let link_exists = files
            .inspect(
                std::slice::from_ref(&dangling),
                PathInspection::Exists,
                cancel.clone(),
            )
            .await
            .expect("dangling exists");
        let link_entry = files
            .inspect(&[dangling], PathInspection::DirectoryEntry, cancel)
            .await
            .expect("dangling entry");

        assert_eq!(link_exists, vec![false]);
        assert_eq!(link_entry, vec![true]);
    }
}

#[test]
fn normalized_handles_remote_posix_and_local_symlinks() {
    let remote = remote_files_stub();

    assert_eq!(remote.normalized("/"), "/");
    assert_eq!(remote.normalized("/.."), "/");
    assert_eq!(remote.normalized("/a//b/./c/.."), "/a/b");
    assert_eq!(remote.normalized("/../../x/y/"), "/x/y");
    assert_eq!(remote.normalized("a/b/../c"), "a/c");
    assert_eq!(remote.normalized("../a/.."), "..");
    assert_eq!(remote.normalized("."), "");
    assert_eq!(remote.normalized(""), "");

    let dir = TempDir::new();
    let local = dir.files_service();
    let real_dir = dir.root.join("real-target");
    std::fs::create_dir(&real_dir).expect("create real target");

    // 剥离 Windows 逐字前缀辅助校验。
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\C:\repo\sub")),
        PathBuf::from(r"C:\repo\sub")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\server\share\repo")),
        PathBuf::from(r"\\server\share\repo")
    );

    let missing_leaf = real_dir
        .join("missing")
        .join(".")
        .join("sub")
        .join("..")
        .join("leaf.txt");

    assert_eq!(
        local.normalized(&missing_leaf.to_string_lossy()),
        real_dir.join("missing").join("leaf.txt").to_string_lossy()
    );

    #[cfg(unix)]
    {
        let link_dir = dir.root.join("link-dir");
        std::os::unix::fs::symlink(&real_dir, &link_dir).expect("create symlink");

        let through_link = link_dir.join("future").join("..").join("file.txt");

        assert_eq!(
            local.normalized(&through_link.to_string_lossy()),
            real_dir.join("file.txt").to_string_lossy()
        );
    }
}

#[test]
fn strip_windows_verbatim_prefix_preserves_volume_guid_and_handles_nested_and_mixed_unc() {
    // 大小写不敏感地处理正反斜杠 UNC 逐字前缀，还原为标准双反斜杠 UNC 路径。
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"//?/unc/Server/Share/Repo")),
        PathBuf::from(r"\\Server\Share\Repo")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\unc\Server\Share\Repo")),
        PathBuf::from(r"\\Server\Share\Repo")
    );

    // 保留无盘符挂载卷 GUID 路径前缀，严禁剥成相对路径。
    let volume_guid = r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\repo\sub";
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(volume_guid)),
        PathBuf::from(volume_guid)
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(
            r"//?/volume{12345678-1234-1234-1234-123456789abc}/repo/sub"
        )),
        PathBuf::from(volume_guid)
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"
        )),
        PathBuf::from(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\")
    );

    // 循环剥离嵌套与混合逐字前缀，并对全部样本保持严格幂等。
    let nested_cases = [
        (r"\\?\//?/C:\repo", r"C:\repo"),
        (r"\\?\//?/UNC/server/share/repo", r"\\server\share\repo"),
        (
            r"\\?\//?/volume{12345678-1234-1234-1234-123456789abc}/repo",
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\repo",
        ),
    ];

    for (raw, expected) in nested_cases {
        let once = strip_windows_verbatim_prefix(Path::new(raw));
        assert_eq!(once, PathBuf::from(expected), "input: {raw}");

        let twice = strip_windows_verbatim_prefix(&once);
        assert_eq!(twice, once, "must be idempotent for: {raw}");
    }
}

#[test]
fn windows_verbatim_unc_malformed_prefixes_are_strictly_idempotent() {
    use crate::engine::wire::{normalize_windows_path, windows_path_equivalence_key};

    // 多余前导斜杠不得拼出非法三斜杠 `\\\server\share`。
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\\server\share")),
        PathBuf::from(r"\\server\share")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\UNC///server/share/sub")),
        PathBuf::from(r"\\server\share\sub")
    );

    // 非法服务器名 `?` 不得拼成二次会被当逐字前缀剥离的 `\\?\C:\foo`。
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\?\C:\foo")),
        PathBuf::from(r"C:\foo")
    );
    assert_eq!(normalize_windows_path(r"\\?\UNC\?\C:\foo"), r"C:\foo");

    // 全部畸形 UNC / 逐字 / 设备前缀样本在三个规范化函数下均须 100% 满足 `f(f(x)) == f(x)`。
    let malformed_samples = [
        r"\\?\UNC\\server\share",
        r"\\?\UNC///server/share/",
        r"\\?\UNC\?\C:\foo",
        r"\\?\UNC\?\\C:\foo",
        r"\\?\UNC\?\UNC\server\share",
        r"\\?\UNC\?\Volume{12345678-1234-1234-1234-123456789abc}\repo",
        r"\\?\UNC\?\//?/C:\foo",
        r"\\?\UNC\?\",
        r"\\?\UNC\?",
        r"\\?\UNC\.\c:/foo",
        r"\\?\UNC\.\\c:/foo",
        r"\\?\UNC\.\..\b",
        r"\\?\UNC\.\pipe/test",
        r"\\?\UNC\.\",
        r"\\?\UNC\.",
        r"\\?\UNC\",
        r"\\?\UNC\\\",
        r"//?/unc///server/share",
        r"//?/unc/?/c:/foo",
        r"//?/unc/./c:/foo",
        r"\\.\//c:/foo",
        r"\\.\.\c:\foo",
    ];

    for sample in malformed_samples {
        let stripped_once = strip_windows_verbatim_prefix(Path::new(sample));
        let stripped_twice = strip_windows_verbatim_prefix(&stripped_once);
        assert_eq!(
            stripped_twice, stripped_once,
            "strip_windows_verbatim_prefix must be idempotent for: {sample}"
        );

        let normalized_once = normalize_windows_path(sample);
        let normalized_twice = normalize_windows_path(&normalized_once);
        assert_eq!(
            normalized_twice, normalized_once,
            "normalize_windows_path must be idempotent for: {sample}"
        );

        let key_once = windows_path_equivalence_key(sample);
        let key_twice = windows_path_equivalence_key(&key_once);
        assert_eq!(
            key_twice, key_once,
            "windows_path_equivalence_key must be idempotent for: {sample}"
        );
    }
}

#[test]
fn windows_remove_kind_and_transient_io_retry_handle_links_junctions_and_locks() {
    // 1. Windows 目录型符号链接与 NTFS Junction 必须分类为 `DirectoryLink`（调用 `remove_dir`）。
    let dir_reparse = WINDOWS_FILE_ATTRIBUTE_DIRECTORY | WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT;
    assert_eq!(
        classify_windows_remove_kind(true, dir_reparse, false),
        LocalRemoveKind::DirectoryLink
    );
    assert_eq!(
        classify_windows_remove_kind(true, 0, false),
        LocalRemoveKind::DirectoryLink
    );
    assert_eq!(
        classify_windows_remove_kind(false, dir_reparse, true),
        LocalRemoveKind::DirectoryLink
    );

    // 普通目录走 `DirectoryTree`，普通文件与文件符号链接走 `File`。
    assert_eq!(
        classify_windows_remove_kind(false, WINDOWS_FILE_ATTRIBUTE_DIRECTORY, true),
        LocalRemoveKind::DirectoryTree
    );
    assert_eq!(
        classify_windows_remove_kind(false, WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT, false),
        LocalRemoveKind::File
    );
    assert_eq!(
        classify_windows_remove_kind(false, 0, false),
        LocalRemoveKind::File
    );

    // 2. 瞬时共享 / 区域锁冲突（32 / 33）按有界退避重试恢复，非瞬时错误立即返错。
    let mut attempts = 0usize;
    let mut delays = Vec::new();
    let value = retry_transient_windows_io_with(
        || {
            attempts += 1;

            match attempts {
                1 => Err(io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION)),
                2 => Err(io::Error::from_raw_os_error(ERROR_LOCK_VIOLATION)),
                _ => Ok(42usize),
            }
        },
        |ms| delays.push(ms),
    )
    .expect("transient lock should recover");
    assert_eq!(value, 42);
    assert_eq!(attempts, 3);
    assert_eq!(delays, vec![5, 8]);

    let mut non_retryable_attempts = 0usize;
    let mut non_retryable_delays = Vec::new();
    let denied = retry_transient_windows_io_with(
        || -> io::Result<()> {
            non_retryable_attempts += 1;
            Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED))
        },
        |ms| non_retryable_delays.push(ms),
    )
    .expect_err("access denied must not retry");
    assert_eq!(non_retryable_attempts, 1);
    assert!(non_retryable_delays.is_empty());
    assert_eq!(denied.raw_os_error(), Some(ERROR_ACCESS_DENIED));
}

#[tokio::test]
async fn remove_directory_symlink_deletes_only_link_and_preserves_target_contents() {
    let dir = TempDir::new();
    let files = dir.files_service();
    let cancel = CancelToken::new();

    let real_dir = dir.root.join("target-dir");
    let secret = real_dir.join("keep.txt");
    std::fs::create_dir(&real_dir).expect("create target dir");
    std::fs::write(&secret, b"precious").expect("write target file");

    let link_dir = dir.root.join("dir-link");

    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_dir, &link_dir).expect("create dir symlink");

    #[cfg(windows)]
    if let Err(err) = std::os::windows::fs::symlink_dir(&real_dir, &link_dir) {
        if is_symlink_privilege_error(&err) {
            return;
        }

        panic!("create dir symlink failed: {err}");
    }

    let link_str = link_dir.to_string_lossy().into_owned();
    files
        .remove(std::slice::from_ref(&link_str), cancel)
        .await
        .expect("removing directory symlink should succeed");

    assert!(std::fs::symlink_metadata(&link_dir).is_err());
    assert_eq!(
        std::fs::read(&secret).expect("target file intact"),
        b"precious"
    );
}
