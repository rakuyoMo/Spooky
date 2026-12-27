//! 远端 SSH 废纸篓脚本、输出解析与 `SshConnection` 废纸篓移入 / 移回接口。

#![allow(clippy::result_large_err)]

use crate::files::{RepositoryFileError, RepositoryTrashResult};
use crate::git::{GitError, GitExecutionError, TrashedItem};
use crate::process::OutputMode;
use crate::runtime::CancelToken;

use super::channel::SshStdin;
use super::connection::SshConnection;
use super::{RemoteTrashProgram, SshOperationError};

/// 逐项执行 macOS 的 `/usr/bin/trash -v`，每一项的输出后补一个 NUL，输出与传入的路径一一对应；任何一项失败时以它的退出码结束。
pub const TRASH_SCRIPT: &str = r#"for path do
    /usr/bin/trash -v "$path" || exit
    printf '\0'
done"#;

/// 移走仓库目录前在远端主机上的核对：参数是目录，不存在时以 4 退出；
/// 是家目录、它的上级目录（含 `/`），或是卷、挂载点的顶层时以 5 退出。路径都先解析成实际位置再比较。
pub const REPOSITORY_TRASH_CHECK_SCRIPT: &str = r#"{ [ -e "$1" ] || [ -L "$1" ]; } || exit 4
target=$(cd -P -- "$1" 2>/dev/null && pwd -P) || target=$1
home=$(cd -P -- "$HOME" 2>/dev/null && pwd -P) || home=$HOME

case "$home/" in "${target%/}/"*) exit 5 ;; esac

mount=$(/bin/df -P -- "$target" 2>/dev/null | tail -n 1)

case "$mount" in *" $target") exit 5 ;; esac"#;

/// 把废纸篓里的项移回原处：参数两两一组，依次是废纸篓里的位置与原来的路径。
///
/// 先核对全部：任何一项不在废纸篓里、或原位置已被占用时以 3 退出，一项也不移动。
pub const PUT_BACK_SCRIPT: &str = r#"check() {
    while [ "$#" -gt 1 ]; do
        { [ -e "$1" ] || [ -L "$1" ]; } || exit 3
        if [ -e "$2" ] || [ -L "$2" ]; then exit 3; fi
        shift 2
    done
}

move() {
    while [ "$#" -gt 1 ]; do
        parent=${2%/*}
        /bin/mkdir -p -- "${parent:-/}" && /bin/mv -- "$1" "$2" || exit
        shift 2
    done
}

check "$@"
move "$@""#;

/// 从 `TRASH_SCRIPT` 的标准输出里取出各项在废纸篓里的位置；某一项输出格式不符或非绝对路径时其位置为 `None`。
pub fn parse_trashed_items(paths: &[String], output: &[u8]) -> Vec<TrashedItem> {
    let records: Vec<String> = output
        .split(|&byte| byte == 0)
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect();

    paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let location = records
                .get(index)
                .and_then(|record| parse_trash_location(path, record));

            TrashedItem {
                path: path.clone(),
                location,
            }
        })
        .collect()
}

impl SshConnection {
    /// 把远端主机上的文件或目录移进废纸篓，使用连接体检找到的程序；无可用程序时返回 `TrashUnavailable`。
    pub async fn move_to_trash(
        &self,
        paths: &[String],
        transaction_id: Option<u64>,
        cancel: &CancelToken,
    ) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        if cancel.is_cancelled() {
            return Err(trash_cancelled_error());
        }

        if self.is_host_scoped() {
            self.connect_host()
                .await
                .map_err(|err| RepositoryFileError::Execution(GitExecutionError::Ssh(err)))?;
        } else if self.repository().is_none() {
            self.open()
                .await
                .map_err(|err| RepositoryFileError::Execution(GitExecutionError::Ssh(err)))?;
        }

        let trash = self
            .environment()
            .and_then(|env| env.trash)
            .ok_or(RepositoryFileError::TrashUnavailable)?;

        let command = match &trash {
            RemoteTrashProgram::MacOs => {
                let mut cmd = Vec::with_capacity(4 + paths.len());
                cmd.push("/bin/sh".to_owned());
                cmd.push("-c".to_owned());
                cmd.push(TRASH_SCRIPT.to_owned());
                cmd.push("spooky-trash".to_owned());
                cmd.extend(paths.iter().cloned());
                cmd
            }

            RemoteTrashProgram::Gio(program) => {
                let mut cmd = Vec::with_capacity(2 + paths.len());
                cmd.push(program.clone());
                cmd.push("trash".to_owned());
                cmd.extend(paths.iter().cloned());
                cmd
            }

            RemoteTrashProgram::TrashPut(program) => {
                let mut cmd = Vec::with_capacity(1 + paths.len());
                cmd.push(program.clone());
                cmd.extend(paths.iter().cloned());
                cmd
            }
        };

        // 命令参数日志统一记为 `["trash"]`，与原 Swift `performWrite(arguments: ["trash"])` 保持一致。
        let log_args = vec!["trash".to_owned()];

        let result = self
            .execute_raw_operation(
                &command,
                &log_args,
                SshStdin::None,
                &[0],
                OutputMode::Buffered,
                true,
                true,
                transaction_id,
                true,
                None,
                cancel.clone(),
            )
            .await
            .map_err(map_ssh_operation_error)?;

        let items = match trash {
            RemoteTrashProgram::MacOs => parse_trashed_items(paths, &result.stdout),

            RemoteTrashProgram::Gio(_) | RemoteTrashProgram::TrashPut(_) => paths
                .iter()
                .map(|path| TrashedItem {
                    path: path.clone(),
                    location: None,
                })
                .collect(),
        };

        Ok(items)
    }

    /// 删除书签时把远端仓库目录整个移进废纸篓；家目录、其上级目录与挂载点顶层不移，目录不存在时返回 `Missing`。
    pub async fn move_repository_to_trash(
        &self,
        path: &str,
        cancel: &CancelToken,
    ) -> Result<RepositoryTrashResult, RepositoryFileError> {
        if cancel.is_cancelled() {
            return Err(trash_cancelled_error());
        }

        if self.is_host_scoped() {
            self.connect_host()
                .await
                .map_err(|err| RepositoryFileError::Execution(GitExecutionError::Ssh(err)))?;
        } else if self.repository().is_none() {
            self.open()
                .await
                .map_err(|err| RepositoryFileError::Execution(GitExecutionError::Ssh(err)))?;
        }

        let command = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            REPOSITORY_TRASH_CHECK_SCRIPT.to_owned(),
            "spooky-trash-check".to_owned(),
            path.to_owned(),
        ];

        let log_args = vec!["trash".to_owned()];

        let check = self
            .execute_raw_operation(
                &command,
                &log_args,
                SshStdin::None,
                &[0, 4, 5],
                OutputMode::Buffered,
                true,
                true,
                None,
                true,
                None,
                cancel.clone(),
            )
            .await
            .map_err(map_ssh_operation_error)?;

        match check.exit_code() {
            Some(4) => Ok(RepositoryTrashResult::Missing),
            Some(5) => Ok(RepositoryTrashResult::Protected),

            _ => {
                self.move_to_trash(&[path.to_owned()], None, cancel).await?;
                Ok(RepositoryTrashResult::Moved)
            }
        }
    }

    /// 把远端废纸篓里的项移回原处，缺少的上级目录一并建出；任何一项不满足时一项也不移动。
    pub async fn put_back(
        &self,
        moves: &[(String, String)],
        transaction_id: Option<u64>,
        cancel: &CancelToken,
    ) -> Result<(), RepositoryFileError> {
        if cancel.is_cancelled() {
            return Err(trash_cancelled_error());
        }

        if self.is_host_scoped() {
            self.connect_host()
                .await
                .map_err(|err| RepositoryFileError::Execution(GitExecutionError::Ssh(err)))?;
        } else if self.repository().is_none() {
            self.open()
                .await
                .map_err(|err| RepositoryFileError::Execution(GitExecutionError::Ssh(err)))?;
        }

        let mut command = Vec::with_capacity(4 + moves.len() * 2);
        command.push("/bin/sh".to_owned());
        command.push("-c".to_owned());
        command.push(PUT_BACK_SCRIPT.to_owned());
        command.push("spooky-put-back".to_owned());

        for (from, to) in moves {
            command.push(from.clone());
            command.push(to.clone());
        }

        let log_args = vec!["trash".to_owned()];

        let result = self
            .execute_raw_operation(
                &command,
                &log_args,
                SshStdin::None,
                &[0, 3],
                OutputMode::Buffered,
                true,
                true,
                transaction_id,
                true,
                None,
                cancel.clone(),
            )
            .await
            .map_err(map_ssh_operation_error)?;

        if result.exit_code() == Some(0) {
            Ok(())
        } else {
            Err(RepositoryFileError::TrashedItemsUnavailable)
        }
    }
}

/// 从单条记录提取 `# Moved "<原路径>" to "<废纸篓绝对路径>"` 中的废纸篓绝对路径。
fn parse_trash_location(path: &str, record: &str) -> Option<String> {
    let prefix = format!("# Moved \"{path}\" to \"");
    let mut rest = record.strip_prefix(&prefix)?;
    rest = rest.strip_suffix('\n').unwrap_or(rest);

    let location = rest.strip_suffix('"')?;

    if !location.starts_with('/') {
        return None;
    }

    Some(location.to_owned())
}

/// 将 `SshOperationError` 映射为统一的 `RepositoryFileError::Execution`。
fn map_ssh_operation_error(error: SshOperationError) -> RepositoryFileError {
    RepositoryFileError::Execution(GitExecutionError::from_ssh_operation_error(error))
}

/// 构造废纸篓操作被协作取消时的统一错误。
fn trash_cancelled_error() -> RepositoryFileError {
    RepositoryFileError::Execution(GitExecutionError::Git(GitError::cancelled(&[
        "trash".to_owned()
    ])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_trashed_items_handles_quotes_nested_to_relative_malformed_and_missing() {
        let paths = vec![
            "/r/a \"b\" \" to \" c.txt".to_owned(),
            "/r/x".to_owned(),
            "/r/y".to_owned(),
            "/r/z".to_owned(),
            "/r/w".to_owned(),
        ];

        let output = concat!(
            "# Moved \"/r/a \"b\" \" to \" c.txt\" to \"/Users/u/.Trash/a \"b\" \" to \" c.txt 10-20.txt\"\n\0",
            "unexpected\n\0",
            "# Moved \"/r/y\" to \"relative\"\n\0",
            "# Moved \"/r/z\" to \"\"\n\0",
        );

        let items = parse_trashed_items(&paths, output.as_bytes());

        assert_eq!(items.len(), 5);
        assert_eq!(items[0].path, paths[0]);
        assert_eq!(
            items[0].location.as_deref(),
            Some("/Users/u/.Trash/a \"b\" \" to \" c.txt 10-20.txt")
        );
        assert_eq!(items[1].location, None);
        assert_eq!(items[2].location, None);
        assert_eq!(items[3].location, None);
        assert_eq!(items[4].location, None);
    }

    #[cfg(unix)]
    mod unix_script_tests {
        use std::path::PathBuf;
        use std::process::Command;
        use std::sync::atomic::{AtomicU64, Ordering};

        use super::*;

        /// 隔离废纸篓脚本临时目录的原子计数器。
        static SCRIPT_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

        /// 退出作用域时自动清理临时目录的测试守卫。
        struct TempDirGuard {
            /// 临时目录根路径。
            root: PathBuf,
        }

        impl TempDirGuard {
            /// 创建唯一临时目录并规范化其路径。
            fn new(prefix: &str) -> Self {
                let seq = SCRIPT_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
                let raw =
                    std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
                std::fs::create_dir_all(&raw).expect("create temp dir");
                let root = std::fs::canonicalize(&raw).unwrap_or(raw);
                Self { root }
            }
        }

        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        #[test]
        fn repository_trash_check_script_classifies_safe_missing_and_protected_paths() {
            let dir = TempDirGuard::new("spooky-trash-check");
            let home = dir.root.join("home 目录");
            let repository = home.join("repo");
            let link = dir.root.join("link");
            let missing = dir.root.join("missing");

            std::fs::create_dir_all(&repository).expect("create repo dir");
            std::os::unix::fs::symlink(&home, &link).expect("create home symlink");

            let cases: Vec<(String, i32)> = vec![
                (repository.to_string_lossy().into_owned(), 0),
                (missing.to_string_lossy().into_owned(), 4),
                (home.to_string_lossy().into_owned(), 5),
                (dir.root.to_string_lossy().into_owned(), 5),
                (link.to_string_lossy().into_owned(), 5),
                ("/".to_owned(), 5),
            ];

            #[cfg(target_os = "macos")]
            let cases = {
                let mut cases = cases;

                if std::path::Path::new("/System/Volumes/Data").exists() {
                    cases.push(("/System/Volumes/Data".to_owned(), 5));
                }

                cases
            };

            for (path, expected_code) in cases {
                let status = Command::new("/bin/sh")
                    .env("HOME", &home)
                    .args([
                        "-c",
                        REPOSITORY_TRASH_CHECK_SCRIPT,
                        "spooky-trash-check",
                        &path,
                    ])
                    .status()
                    .expect("run repository trash check script");

                assert_eq!(status.code(), Some(expected_code), "path: {path}");
            }
        }

        #[test]
        fn put_back_script_is_atomic_on_conflict_and_creates_missing_parents() {
            let dir = TempDirGuard::new("spooky-put-back");
            let trash_dir = dir.root.join("trash");
            let work_dir = dir.root.join("work");

            std::fs::create_dir_all(&trash_dir).expect("create trash dir");
            std::fs::create_dir_all(&work_dir).expect("create work dir");

            let trash_a = trash_dir.join("item-a");
            let trash_b = trash_dir.join("item-b");
            let dest_a = work_dir.join("nested/sub/a \"q\".txt");
            let dest_b = work_dir.join("中文 名.txt");

            std::fs::write(&trash_a, b"alpha").expect("write trash_a");
            std::fs::write(&trash_b, b"beta").expect("write trash_b");

            // 原位置之一已被占用：必须以 3 退出，且废纸篓里两项均保持不动。
            std::fs::write(&dest_b, b"occupied").expect("write occupied");

            let args = vec![
                "-c".to_owned(),
                PUT_BACK_SCRIPT.to_owned(),
                "spooky-put-back".to_owned(),
                trash_a.to_string_lossy().into_owned(),
                dest_a.to_string_lossy().into_owned(),
                trash_b.to_string_lossy().into_owned(),
                dest_b.to_string_lossy().into_owned(),
            ];

            let blocked = Command::new("/bin/sh")
                .args(&args)
                .status()
                .expect("run blocked put_back");

            assert_eq!(blocked.code(), Some(3));
            assert!(trash_a.exists());
            assert!(trash_b.exists());
            assert!(!dest_a.exists());
            assert_eq!(std::fs::read(&dest_b).expect("read occupied"), b"occupied");

            // 腾出原位置后，缺失的 nested/sub 父目录会被一并建出，全部移回原处。
            std::fs::remove_file(&dest_b).expect("remove occupied");

            let restored = Command::new("/bin/sh")
                .args(&args)
                .status()
                .expect("run restored put_back");

            assert_eq!(restored.code(), Some(0));
            assert!(!trash_a.exists());
            assert!(!trash_b.exists());
            assert_eq!(std::fs::read(&dest_a).expect("read dest_a"), b"alpha");
            assert_eq!(std::fs::read(&dest_b).expect("read dest_b"), b"beta");

            // 废纸篓中条目本身已不存在时同样以 3 退出且不动其余项。
            std::fs::write(&trash_a, b"alpha-2").expect("write trash_a again");
            std::fs::remove_file(&dest_a).expect("remove dest_a");
            std::fs::remove_file(&dest_b).expect("remove dest_b");

            let missing_source = Command::new("/bin/sh")
                .args(&args)
                .status()
                .expect("run missing-source put_back");

            assert_eq!(missing_source.code(), Some(3));
            assert!(trash_a.exists());
            assert!(!dest_a.exists());
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn macos_trash_and_put_back_scripts_round_trip_without_leaving_residue() {
            use std::os::unix::fs::PermissionsExt;

            let trash_bin = std::path::Path::new("/usr/bin/trash");
            let Ok(meta) = std::fs::metadata(trash_bin) else {
                return;
            };

            if !meta.is_file() || (meta.permissions().mode() & 0o111) == 0 {
                return;
            }

            /// 确保测试异常退出时仍清理废纸篓中测试生成的条目。
            struct TrashCleanupGuard {
                /// 记录已移入废纸篓的绝对路径。
                locations: Vec<String>,
            }

            impl Drop for TrashCleanupGuard {
                fn drop(&mut self) {
                    for location in &self.locations {
                        let path = std::path::Path::new(location);

                        if let Ok(item_meta) = std::fs::symlink_metadata(path) {
                            if item_meta.is_dir() {
                                let _ = std::fs::remove_dir_all(path);
                            } else {
                                let _ = std::fs::remove_file(path);
                            }
                        }
                    }
                }
            }

            let dir = TempDirGuard::new("spooky-macos-trash");
            let sub_dir = dir.root.join("目录 x");
            std::fs::create_dir_all(&sub_dir).expect("create subdir");

            let names = [
                "a \"q\" \" to \".txt",
                "line\nbreak.txt",
                "中文 名.txt",
                "目录 x",
            ];
            let paths: Vec<String> = names
                .iter()
                .map(|name| dir.root.join(name).to_string_lossy().into_owned())
                .collect();

            for path in &paths[..paths.len() - 1] {
                std::fs::write(path, path.as_bytes()).expect("write test file");
            }

            let mut trash_args = vec![
                "-c".to_owned(),
                TRASH_SCRIPT.to_owned(),
                "spooky-trash".to_owned(),
            ];
            trash_args.extend(paths.iter().cloned());

            let output = Command::new("/bin/sh")
                .args(&trash_args)
                .output()
                .expect("run TRASH_SCRIPT");
            assert_eq!(output.status.code(), Some(0));

            let items = parse_trashed_items(&paths, &output.stdout);
            let mut cleanup = TrashCleanupGuard {
                locations: items
                    .iter()
                    .filter_map(|item| item.location.clone())
                    .collect(),
            };

            assert_eq!(items.len(), paths.len());

            for item in &items {
                let loc = item.location.as_deref().expect("expected trash location");
                assert!(std::path::Path::new(loc).exists());
                assert!(!std::path::Path::new(&item.path).exists());
            }

            // 经 PUT_BACK_SCRIPT 全部移回原处，并验证废纸篓不再残留。
            let mut put_back_args = vec![
                "-c".to_owned(),
                PUT_BACK_SCRIPT.to_owned(),
                "spooky-put-back".to_owned(),
            ];

            for item in &items {
                put_back_args.push(item.location.clone().unwrap_or_default());
                put_back_args.push(item.path.clone());
            }

            let restored = Command::new("/bin/sh")
                .args(&put_back_args)
                .status()
                .expect("run PUT_BACK_SCRIPT");
            assert_eq!(restored.code(), Some(0));

            for item in &items {
                assert!(std::path::Path::new(&item.path).exists());

                if let Some(loc) = &item.location {
                    assert!(!std::path::Path::new(loc).exists());
                }
            }

            cleanup.locations.clear();
        }
    }
}
