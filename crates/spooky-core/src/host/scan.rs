//! 主机级 Git 仓库扫描：本机采用不跟随子目录符号链接的迭代式 DFS，远端流式执行 `find` 脚本。

use std::sync::{Arc, Mutex};

use crate::process::OutputMode;
use crate::runtime::CancelToken;
use crate::ssh::{SshConnection, SshHostCommand, SshOperationEvent, SshOperationSink};

use super::{
    HostOperationError, classify_local_io_error, classify_remote_script_error, join_host_path,
    normalize_host_path,
};

/// 远端扫描脚本：校验根目录后调用 `find -H`，以 NUL 分隔输出各 `.git` 路径并剪枝。
const SCAN_SCRIPT: &str = r#"if ! test -d "$1"; then printf '%s\n' 'Directory does not exist' >&2; exit 2; fi
/usr/bin/perl -e 'opendir(my $directory, $ARGV[0]) or do { print STDERR "$!\n"; exit 3 }' -- "$1" || exit
if /usr/bin/find -s / -maxdepth 0 > /dev/null 2>&1; then
    exec /usr/bin/find -H -s "$1" -mindepth 1 \( -name .git -print0 -prune \) -o \( -name '.*' -prune \)
fi
exec /usr/bin/find -H "$1" -mindepth 1 \( -name .git -print0 -prune \) -o \( -name '.*' -prune \)
"#;

/// 仓库扫描结果的流式接收端接口。
pub trait HostScanSink: Send + Sync {
    /// 每发现一个 Git 仓库根路径时立即回调一次。
    fn on_repository(&self, path: String);
}

/// 将远端 `find` 的流式 NUL 分隔输出块还原为去重后的仓库根路径列表。
#[derive(Debug, Default)]
pub struct ScanCollector {
    /// 尚未遇到 NUL 终止符的跨块残片字节。
    pending: Vec<u8>,

    /// 已报告的仓库根路径列表，用于过滤嵌套在已报告仓库内部的路径。
    found: Vec<String>,
}

impl ScanCollector {
    /// 创建空的扫描结果收集器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一块标准输出字节，返回其中新发现且非嵌套的仓库根路径。
    pub fn receive(&mut self, data: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(data);

        let mut repositories = Vec::new();

        while let Some(end) = self.pending.iter().position(|&byte| byte == 0) {
            let record = String::from_utf8_lossy(&self.pending[..end]).into_owned();
            self.pending.drain(..=end);

            let Some(repo) = record.strip_suffix("/.git") else {
                continue;
            };

            if is_nested_under_any(repo, &self.found) {
                continue;
            }

            let repo_owned = repo.to_owned();
            self.found.push(repo_owned.clone());
            repositories.push(repo_owned);
        }

        repositories
    }
}

/// 在本机迭代式深度优先扫描指定目录，发现仓库后立即剪枝并流式回调。
pub async fn scan_local(
    path: &str,
    sink: Arc<dyn HostScanSink>,
    cancel: CancelToken,
) -> Result<(), HostOperationError> {
    let norm = normalize_host_path(path, false)?;

    if cancel.is_cancelled() {
        return Ok(());
    }

    let path_for_err = norm.clone();

    tokio::task::spawn_blocking(move || scan_local_blocking(&norm, &sink, &cancel))
        .await
        .map_err(|error| HostOperationError::Io {
            message: format!("local repository scan task failed: {error}"),
            path: Some(path_for_err),
        })?
}

/// 在远端主机上流式扫描指定目录中的 Git 仓库；被取消时正常返回 `Ok(())`。
pub async fn scan_remote(
    conn: &SshConnection,
    path: &str,
    sink: Arc<dyn HostScanSink>,
    cancel: CancelToken,
) -> Result<(), HostOperationError> {
    let norm = normalize_host_path(path, true)?;

    if cancel.is_cancelled() {
        return Ok(());
    }

    let command = SshHostCommand::Program(vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        SCAN_SCRIPT.to_owned(),
        "spooky-scan".to_owned(),
        norm.clone(),
    ]);

    let adapter = Arc::new(RemoteScanSink {
        collector: Mutex::new(ScanCollector::new()),
        sink,
    });

    let outcome = conn
        .execute_host_with_output_mode(
            command,
            &norm,
            false,
            &[0, 1],
            OutputMode::Streamed,
            Some(adapter),
            cancel.clone(),
        )
        .await;

    match outcome {
        Ok(_) => Ok(()),
        Err(_) if cancel.is_cancelled() => Ok(()),
        Err(error) => Err(classify_remote_script_error(error)),
    }
}

/// 判断候选仓库路径是否嵌套在任何已报告仓库路径内部（按路径边界 `/` 匹配）。
fn is_nested_under_any(candidate: &str, reported: &[String]) -> bool {
    reported.iter().any(|existing| {
        candidate
            .strip_prefix(existing.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// 在阻塞线程池中执行本机迭代式 DFS 扫描。
fn scan_local_blocking(
    norm: &str,
    sink: &Arc<dyn HostScanSink>,
    cancel: &CancelToken,
) -> Result<(), HostOperationError> {
    if cancel.is_cancelled() {
        return Ok(());
    }

    // 仅对起点目录跟随符号链接，子目录遍历严格不跟随符号链接。
    let root_meta =
        std::fs::metadata(norm).map_err(|error| classify_local_io_error(&error, norm))?;

    if !root_meta.is_dir() {
        return Err(HostOperationError::NotDirectory(None));
    }

    // 起点目录不可读时必须报错并区分 `DiskAccessDenied` 与 `PermissionDenied`。
    let root_read =
        std::fs::read_dir(norm).map_err(|error| classify_local_io_error(&error, norm))?;

    let mut stack: Vec<(String, Option<std::fs::ReadDir>)> =
        vec![(norm.to_owned(), Some(root_read))];

    while let Some((dir_path, preopened)) = stack.pop() {
        if cancel.is_cancelled() {
            return Ok(());
        }

        let read_dir = match preopened {
            Some(reader) => reader,

            None => match std::fs::read_dir(&dir_path) {
                Ok(reader) => reader,
                Err(_) => continue,
            },
        };

        let mut has_git = false;
        let mut subdirs = Vec::new();

        for entry_result in read_dir {
            if cancel.is_cancelled() {
                return Ok(());
            }

            let Ok(entry) = entry_result else {
                continue;
            };

            let name = entry.file_name().to_string_lossy().into_owned();

            if name == ".git" {
                has_git = true;
                break;
            }

            if name.starts_with('.') {
                continue;
            }

            // 使用 `file_type()` 而非 `metadata()`，确保绝不跟随子目录符号链接。
            let Ok(file_type) = entry.file_type() else {
                continue;
            };

            if file_type.is_dir() {
                subdirs.push(name);
            }
        }

        if has_git {
            sink.on_repository(dir_path);
            continue;
        }

        subdirs.sort();

        // 逆序压栈以保证后续按升序弹出遍历。
        for name in subdirs.into_iter().rev() {
            stack.push((join_host_path(&dir_path, &name, false), None));
        }
    }

    Ok(())
}

/// 将远端 `SshOperationEvent::Stdout` 分片送入 `ScanCollector` 并转发给 `HostScanSink`。
struct RemoteScanSink {
    /// 受互斥锁保护的跨块收集器。
    collector: Mutex<ScanCollector>,

    /// 上层仓库发现回调接收端。
    sink: Arc<dyn HostScanSink>,
}

impl SshOperationSink for RemoteScanSink {
    fn on_event(&self, event: SshOperationEvent) {
        let SshOperationEvent::Stdout(data) = event else {
            return;
        };

        let discovered = {
            let mut guard = self
                .collector
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            guard.receive(&data)
        };

        for path in discovered {
            self.sink.on_repository(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct VecScanSink {
        paths: Mutex<Vec<String>>,
    }

    impl VecScanSink {
        fn new() -> Self {
            Self {
                paths: Mutex::new(Vec::new()),
            }
        }

        fn snapshot(&self) -> Vec<String> {
            self.paths.lock().unwrap().clone()
        }
    }

    impl HostScanSink for VecScanSink {
        fn on_repository(&self, path: String) {
            self.paths.lock().unwrap().push(path);
        }
    }

    #[test]
    fn collector_handles_split_chunks_and_filters_nested_repositories() {
        let mut collector = ScanCollector::new();
        let output = b"/s/a/.git\0/s/a/n/.git\0/s/ab/.git\0";

        let first = collector.receive(&output[..5]);
        let rest = collector.receive(&output[5..]);

        assert!(first.is_empty());
        assert_eq!(rest, vec!["/s/a".to_owned(), "/s/ab".to_owned()]);
    }

    #[tokio::test]
    async fn local_scan_prunes_nested_skips_hidden_and_checks_root_errors() {
        let base = std::env::temp_dir().join(format!("spooky-host-scan-{}", std::process::id()));
        let root = base.join("root");
        let outside = base.join("outside");
        let _ = std::fs::remove_dir_all(&base);

        for rel in [
            "a/.git",
            "a/nested/.git",
            ".hidden/repo/.git",
            "deep/er/repo/.git",
        ] {
            std::fs::create_dir_all(root.join(rel)).expect("create repo");
        }

        std::fs::create_dir_all(root.join("worktree")).expect("create worktree");
        std::fs::write(root.join("worktree/.git"), b"gitdir: /elsewhere\n").expect("write gitfile");
        std::fs::create_dir_all(outside.join("external/.git")).expect("create outside repo");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("create symlink");

        let sink = Arc::new(VecScanSink::new());
        let root_str = root.to_string_lossy().into_owned();

        scan_local(
            &root_str,
            Arc::clone(&sink) as Arc<dyn HostScanSink>,
            CancelToken::new(),
        )
        .await
        .expect("scan local");

        let found = sink.snapshot();

        let deep_er = join_host_path(&join_host_path(&root_str, "deep", false), "er", false);

        assert_eq!(
            found,
            vec![
                join_host_path(&root_str, "a", false),
                join_host_path(&deep_er, "repo", false),
                join_host_path(&root_str, "worktree", false),
            ]
        );

        let missing = scan_local(
            &format!("{root_str}/missing"),
            Arc::new(VecScanSink::new()),
            CancelToken::new(),
        )
        .await
        .expect_err("missing root must fail");
        assert!(matches!(
            missing,
            HostOperationError::MissingDirectory(None)
        ));

        let _ = std::fs::remove_dir_all(&base);
    }
}
