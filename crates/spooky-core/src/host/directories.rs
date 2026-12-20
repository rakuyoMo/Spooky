//! 主机级目录浏览与路径状态检查：本机使用原生文件系统 API，远端经 SSH 主机连接执行 Perl 脚本。

use std::cmp::Ordering;
use std::path::Path;

use crate::runtime::CancelToken;
use crate::ssh::{SshConnection, SshHostCommand};

use super::{
    HostOperationError, cancelled_host_error, classify_local_io_error,
    classify_remote_script_error, join_host_path, normalize_host_path,
};

/// 列出远端目录中子目录的 Perl 脚本，与既有协议约定完全一致（退出码 `2`/`3`/`4`）。
const LIST_SCRIPT: &str = r#"my ($directory) = @ARGV;
-e $directory or do { print STDERR "No such file or directory\n"; exit 2 };
-d _ or do { print STDERR "Not a directory\n"; exit 4 };
opendir(my $handle, $directory) or do { print STDERR "$!\n"; exit 3 };
while (defined(my $name = readdir $handle)) {
    next if $name eq '.' || $name eq '..';
    my $path = "$directory/$name";
    next unless -d $path;
    my $readable = opendir(my $child, $path) ? 1 : 0;
    my $repository = -e "$path/.git" ? 1 : 0;
    print $readable, $repository, $name, "\0";
}
"#;

/// 检查远端路径存在性与权限的 Perl 脚本，输出一行 6 个 `0`/`1` 标记。
const STATUS_SCRIPT: &str = r#"my ($path) = @ARGV;
my $exists = -e $path ? 1 : 0;
my $directory = -d $path ? 1 : 0;
my $writable = -w $path ? 1 : 0;
my $repository = -e "$path/.git" ? 1 : 0;
my ($readable, $empty) = (0, 0);
if ($directory) {
    if (opendir(my $handle, $path)) {
        ($readable, $empty) = (1, 1);
        while (defined(my $name = readdir $handle)) {
            next if $name eq '.' || $name eq '..';
            $empty = 0;
            last;
        }
    }
} else {
    $readable = -r $path ? 1 : 0;
}
print $exists, $directory, $readable, $writable, $empty, $repository, "\n";
"#;

/// 目录浏览中的单个子目录条目。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HostDirectoryEntry {
    /// 目录名称。
    pub name: String,

    /// 目标机器上的绝对路径。
    pub path: String,

    /// 当前登录用户能否打开并列出该目录。
    pub is_readable: bool,

    /// 目录中是否包含 `.git`（目录、文件或有效符号链接），即已是 Git 工作区。
    pub is_repository: bool,
}

/// 目标路径在所在机器上的存在性与权限快照，新建与克隆前据此判断能否使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostPathStatus {
    /// 路径是否存在；符号链接按指向目标判断。
    pub exists: bool,

    /// 路径是否为目录。
    pub is_directory: bool,

    /// 目录能否打开列出，或文件能否读取。
    pub is_readable: bool,

    /// 当前登录用户能否在该路径下写入。
    pub is_writable: bool,

    /// 是否为空目录（除 `.` 与 `..` 外没有任何条目）。
    pub is_empty: bool,

    /// 目录中是否包含 `.git`，即已是 Git 工作区。
    pub is_repository: bool,
}

impl HostPathStatus {
    /// 构造代表目标路径不存在的全 `false` 状态快照。
    fn missing() -> Self {
        Self {
            exists: false,
            is_directory: false,
            is_readable: false,
            is_writable: false,
            is_empty: false,
            is_repository: false,
        }
    }
}

/// 在本机列出指定目录下的全部子目录（隐藏目录照常列出，符号链接按指向目标判断）。
pub async fn list_local(
    path: &str,
    cancel: CancelToken,
) -> Result<Vec<HostDirectoryEntry>, HostOperationError> {
    let norm = normalize_host_path(path, false)?;

    if cancel.is_cancelled() {
        return Err(cancelled_host_error("list-local"));
    }

    let path_for_err = norm.clone();

    tokio::task::spawn_blocking(move || list_local_blocking(&norm, &cancel))
        .await
        .map_err(|error| HostOperationError::Io {
            message: format!("directory listing task failed: {error}"),
            path: Some(path_for_err),
        })?
}

/// 在远端主机上列出指定目录下的全部子目录。
pub async fn list_remote(
    conn: &SshConnection,
    path: &str,
    cancel: CancelToken,
) -> Result<Vec<HostDirectoryEntry>, HostOperationError> {
    let norm = normalize_host_path(path, true)?;

    let command = SshHostCommand::Program(vec![
        "/usr/bin/perl".to_owned(),
        "-e".to_owned(),
        LIST_SCRIPT.to_owned(),
        "--".to_owned(),
        norm.clone(),
    ]);

    let result = conn
        .execute_host(command, &norm, false, &[0], None, cancel)
        .await
        .map_err(classify_remote_script_error)?;

    Ok(parse_directory_list(&result.stdout, &norm))
}

/// 检查本机路径的存在性与权限；目标不存在时返回全 `false` 而非错误。
pub async fn status_local(
    path: &str,
    cancel: CancelToken,
) -> Result<HostPathStatus, HostOperationError> {
    let norm = normalize_host_path(path, false)?;

    if cancel.is_cancelled() {
        return Err(cancelled_host_error("status-local"));
    }

    let path_for_err = norm.clone();

    tokio::task::spawn_blocking(move || status_local_blocking(&norm, &cancel))
        .await
        .map_err(|error| HostOperationError::Io {
            message: format!("path status task failed: {error}"),
            path: Some(path_for_err),
        })?
}

/// 在远端主机上检查路径的存在性与权限；脚本输出格式不符时返回 `MalformedOutput`。
pub async fn status_remote(
    conn: &SshConnection,
    path: &str,
    cancel: CancelToken,
) -> Result<HostPathStatus, HostOperationError> {
    let norm = normalize_host_path(path, true)?;

    let command = SshHostCommand::Program(vec![
        "/usr/bin/perl".to_owned(),
        "-e".to_owned(),
        STATUS_SCRIPT.to_owned(),
        "--".to_owned(),
        norm.clone(),
    ]);

    let result = conn
        .execute_host(command, &norm, false, &[0], None, cancel)
        .await
        .map_err(classify_remote_script_error)?;

    parse_path_status(&result.stdout)
        .ok_or_else(|| HostOperationError::MalformedOutput("status-script".to_owned()))
}

/// 解析列目录脚本输出的 NUL 分隔记录，并按大小写不敏感字典序排序。
pub fn parse_directory_list(data: &[u8], directory: &str) -> Vec<HostDirectoryEntry> {
    let mut entries: Vec<HostDirectoryEntry> = data
        .split(|&byte| byte == 0)
        .filter_map(|record| {
            if record.len() <= 2 {
                return None;
            }

            let is_readable = record[0] == b'1';
            let is_repository = record[1] == b'1';
            let name = String::from_utf8_lossy(&record[2..]).into_owned();
            let path = join_host_path(directory, &name, true);

            Some(HostDirectoryEntry {
                name,
                path,
                is_readable,
                is_repository,
            })
        })
        .collect();

    entries.sort_by(|left, right| compare_entry_names(&left.name, &right.name));
    entries
}

/// 解析路径检查脚本输出的一行 6 位 `0`/`1` 标记；格式不符时返回 `None`。
pub fn parse_path_status(data: &[u8]) -> Option<HostPathStatus> {
    if data.len() != 7 || data[6] != b'\n' {
        return None;
    }

    if !data[..6].iter().all(|&byte| byte == b'0' || byte == b'1') {
        return None;
    }

    Some(HostPathStatus {
        exists: data[0] == b'1',
        is_directory: data[1] == b'1',
        is_readable: data[2] == b'1',
        is_writable: data[3] == b'1',
        is_empty: data[4] == b'1',
        is_repository: data[5] == b'1',
    })
}

/// 在阻塞线程池中执行本机目录遍历与状态采集。
fn list_local_blocking(
    norm: &str,
    cancel: &CancelToken,
) -> Result<Vec<HostDirectoryEntry>, HostOperationError> {
    if cancel.is_cancelled() {
        return Err(cancelled_host_error("list-local"));
    }

    // 跟随根目录符号链接，以与远端 `-e` / `-d` 检查保持一致。
    let meta = std::fs::metadata(norm).map_err(|error| classify_local_io_error(&error, norm))?;

    if !meta.is_dir() {
        return Err(HostOperationError::NotDirectory(None));
    }

    let read_dir =
        std::fs::read_dir(norm).map_err(|error| classify_local_io_error(&error, norm))?;

    let mut entries = Vec::new();

    for entry_result in read_dir {
        if cancel.is_cancelled() {
            return Err(cancelled_host_error("list-local"));
        }

        let Ok(entry) = entry_result else {
            continue;
        };

        let entry_path = entry.path();

        // 跟随子项符号链接判断是否为目录，悬空符号链接自动跳过。
        let Ok(entry_meta) = std::fs::metadata(&entry_path) else {
            continue;
        };

        if !entry_meta.is_dir() {
            continue;
        }

        let name = entry.file_name().to_string_lossy().into_owned();
        let is_readable = std::fs::read_dir(&entry_path).is_ok();
        let is_repository = std::fs::metadata(entry_path.join(".git")).is_ok();
        let full_path = join_host_path(norm, &name, false);

        entries.push(HostDirectoryEntry {
            name,
            path: full_path,
            is_readable,
            is_repository,
        });
    }

    entries.sort_by(|left, right| compare_entry_names(&left.name, &right.name));
    Ok(entries)
}

/// 在阻塞线程池中采集单个本机路径的存在性、读写权限、空目录及仓库标记。
fn status_local_blocking(
    norm: &str,
    cancel: &CancelToken,
) -> Result<HostPathStatus, HostOperationError> {
    if cancel.is_cancelled() {
        return Err(cancelled_host_error("status-local"));
    }

    let Ok(meta) = std::fs::metadata(norm) else {
        return Ok(HostPathStatus::missing());
    };

    let is_directory = meta.is_dir();
    let is_repository = std::fs::metadata(Path::new(norm).join(".git")).is_ok();
    let is_writable = is_path_writable(norm, &meta);

    let (is_readable, is_empty) = if is_directory {
        match std::fs::read_dir(norm) {
            Ok(mut iter) => (true, iter.next().is_none()),
            Err(_) => (false, false),
        }
    } else {
        (is_path_readable(norm), false)
    };

    Ok(HostPathStatus {
        exists: true,
        is_directory,
        is_readable,
        is_writable,
        is_empty,
        is_repository,
    })
}

/// Unix 平台通过 `libc::access(..., W_OK)` 精确匹配 Perl `-w` 语义。
#[cfg(unix)]
fn is_path_writable(path: &str, _meta: &std::fs::Metadata) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path) else {
        return false;
    };

    // SAFETY: `c_path` 以 NUL 结尾且仅在本调用期间作为只读指针传给 POSIX `access`。
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
}

/// Windows 平台依据只读属性判断路径是否可写。
#[cfg(windows)]
fn is_path_writable(_path: &str, meta: &std::fs::Metadata) -> bool {
    !meta.permissions().readonly()
}

/// Unix 平台通过 `libc::access(..., R_OK)` 精确匹配 Perl `-r` 语义。
#[cfg(unix)]
fn is_path_readable(path: &str) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path) else {
        return false;
    };

    // SAFETY: `c_path` 以 NUL 结尾且仅在本调用期间作为只读指针传给 POSIX `access`。
    unsafe { libc::access(c_path.as_ptr(), libc::R_OK) == 0 }
}

/// Windows 平台通过尝试以只读模式打开文件判断可读性。
#[cfg(windows)]
fn is_path_readable(path: &str) -> bool {
    std::fs::File::open(path).is_ok()
}

/// 确定性的大小写不敏感名称比较（大小写折叠相同时再按原始字节序打破平局）。
fn compare_entry_names(left: &str, right: &str) -> Ordering {
    left.to_ascii_lowercase()
        .cmp(&right.to_ascii_lowercase())
        .then_with(|| left.cmp(right))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_directory_list_and_path_status_outputs() {
        let parsed = parse_directory_list(b"10usr\x0001b\0x\0", "/");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "b");
        assert_eq!(parsed[0].path, "/b");
        assert!(!parsed[0].is_readable);
        assert!(parsed[0].is_repository);

        assert_eq!(parsed[1].name, "usr");
        assert_eq!(parsed[1].path, "/usr");
        assert!(parsed[1].is_readable);
        assert!(!parsed[1].is_repository);

        let status = parse_path_status(b"110110\n").expect("valid status line");
        assert!(status.exists);
        assert!(status.is_directory);
        assert!(!status.is_readable);
        assert!(status.is_writable);
        assert!(status.is_empty);
        assert!(!status.is_repository);

        assert_eq!(parse_path_status(b"11011\n"), None);
        assert_eq!(parse_path_status(b"110112\n"), None);
    }

    #[tokio::test]
    async fn local_listing_and_status_cover_entries_symlinks_and_failures() {
        let dir = std::env::temp_dir().join(format!("spooky-host-dir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        for sub in ["b", "A", ".hidden", "repo/.git", "worktree", "empty"] {
            std::fs::create_dir_all(dir.join(sub)).expect("create sub dir");
        }

        std::fs::write(dir.join("worktree/.git"), b"gitdir: /elsewhere\n").expect("write gitfile");
        std::fs::write(dir.join("f.txt"), b"file").expect("write file");

        let root_str = dir.to_string_lossy().into_owned();
        let entries = list_local(&format!("{root_str}/"), CancelToken::new())
            .await
            .expect("list local");

        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(
            names,
            vec![".hidden", "A", "b", "empty", "repo", "worktree"]
        );

        assert!(
            entries
                .iter()
                .find(|e| e.name == "repo")
                .unwrap()
                .is_repository
        );
        assert!(
            entries
                .iter()
                .find(|e| e.name == "worktree")
                .unwrap()
                .is_repository
        );
        assert!(
            !entries
                .iter()
                .find(|e| e.name == "b")
                .unwrap()
                .is_repository
        );

        let missing = status_local(&format!("{root_str}/missing"), CancelToken::new())
            .await
            .expect("missing status");
        assert_eq!(missing, HostPathStatus::missing());

        let empty = status_local(&format!("{root_str}/empty"), CancelToken::new())
            .await
            .expect("empty status");
        assert!(empty.exists && empty.is_directory && empty.is_readable && empty.is_empty);
        assert!(!empty.is_repository);

        let file = status_local(&format!("{root_str}/f.txt"), CancelToken::new())
            .await
            .expect("file status");
        assert!(file.exists && !file.is_directory && file.is_readable && !file.is_empty);

        let missing_err = list_local(&format!("{root_str}/missing"), CancelToken::new())
            .await
            .expect_err("missing dir must fail");
        assert!(matches!(
            missing_err,
            HostOperationError::MissingDirectory(None)
        ));

        let not_dir_err = list_local(&format!("{root_str}/f.txt"), CancelToken::new())
            .await
            .expect_err("file must fail as not directory");
        assert!(matches!(
            not_dir_err,
            HostOperationError::NotDirectory(None)
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
