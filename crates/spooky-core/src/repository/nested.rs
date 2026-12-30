//! 当前仓库工作区内的嵌套 Git 仓库发现、排除去重与元数据并发只读服务。

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, DirEntry, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::task::JoinSet;
use unicode_normalization::UnicodeNormalization;

use crate::engine::wire::{
    is_windows_repository_path, natural_cmp, normalize_windows_path, windows_path_equivalence_key,
};
use crate::files::strip_windows_verbatim_prefix;
use crate::git::{
    GitError, GitErrorKind, GitExecutionError, GitExecutionOptions, GitRunner, is_valid_object_id,
};
use crate::process::OutputMode;
use crate::references::ReferenceError;
use crate::references::worktrees::{self, Worktree};
use crate::runtime::CancelToken;
use crate::ssh::{SshConnection, SshError, SshErrorKind, SshStdin};
use crate::submodules::SubmoduleServiceError;
use crate::submodules::parsing::{SETTINGS_PATTERN, parse_gitlinks, parse_settings};

use super::local::is_local_absolute_path;

/// 并发读取嵌套仓库 `HEAD` 与分支元数据的最大在途任务数。
const MAX_METADATA_CONCURRENCY: usize = 8;

/// 远端原始操作与本机取消错误的隐私安全日志标识。
const NESTED_REPOSITORIES_LOG_ARG: &str = "nested-repositories";

/// 校验 `.git` 普通文件 `gitdir: ` 声明时最多读取的头部字节数，防止超大伪文件消耗内存。
const MAX_GITFILE_PROBE_BYTES: usize = 4096;

/// 校验 `.git/HEAD` 普通文件内容时最多读取的头部字节数，对齐 Git `validate_headref` 的 256 字节窗口。
const MAX_HEAD_PROBE_BYTES: usize = 256;

/// 远端只读发现脚本：仅使用 Perl 核心内建函数迭代 DFS，不跟随符号链接、跳过 `.*`、命中有效 `.git` 后输出 NUL 分隔相对路径并立即剪枝。
const REMOTE_DISCOVER_SCRIPT: &str = r#"use strict;
use warnings;
binmode(STDOUT);

my $root = shift(@ARGV);
exit 1 unless defined $root && length $root;

sub is_valid_head_ref_target {
    my ($target) = @_;
    return 0 unless defined $target && index($target, 'refs/') == 0;
    return 0 if $target =~ /[\x00-\x1f\x7f]/;
    return 0 if index($target, '..') >= 0;
    return 1;
}

sub is_valid_head_reference {
    my ($head) = @_;
    return 0 unless defined lstat($head);
    if (-l _) {
        my $target = readlink($head);
        return is_valid_head_ref_target($target);
    }
    return 0 unless -f _;
    open(my $hfh, '<:raw', $head) or return 0;
    my $hbuf = '';
    my $n = read($hfh, $hbuf, 256);
    close($hfh);
    return 0 unless defined $n;
    my $nl = index($hbuf, "\n");
    my $line = $nl >= 0 ? substr($hbuf, 0, $nl) : $hbuf;
    $line =~ s/[ \t\r]+\z//;
    if (index($line, 'ref:') == 0) {
        my $target = substr($line, 4);
        $target =~ s/\A[ \t]+//;
        return is_valid_head_ref_target($target);
    }
    return (length($line) == 40 || length($line) == 64)
        && $line =~ /\A[0-9a-fA-F]+\z/
        ? 1 : 0;
}

my $base = $root;
$base =~ s{/+$}{} if $base ne '/';
$base = '' if $base eq '/';

my @stack;
opendir(my $root_dh, $root) or do { print STDERR "$!\n"; exit 1 };
my @root_entries = readdir($root_dh);
closedir($root_dh);

for my $name (reverse sort @root_entries) {
    next if substr($name, 0, 1) eq '.';
    my $full = "$base/$name";
    next unless defined lstat($full);
    next if -l _;
    next unless -d _;
    push @stack, [$full, $name];
}

while (@stack) {
    my $item = pop @stack;
    my ($dir, $rel) = @$item;

    my $git = "$dir/.git";
    if (defined lstat($git) && ! -l _) {
        if (-d _) {
            if (
                is_valid_head_reference("$git/HEAD")
                && ((-d "$git/objects" && -d "$git/refs") || -f "$git/commondir")
            ) {
                print "$rel\0";
                next;
            }
        } elsif (-f _) {
            if (open(my $fh, '<:raw', $git)) {
                my $buf = '';
                read($fh, $buf, 4096);
                close($fh);
                my $nl = index($buf, "\n");
                my $line = $nl >= 0 ? substr($buf, 0, $nl) : $buf;
                if (index($line, 'gitdir: ') == 0 && substr($line, 8) =~ /[^ \t\r\n]/) {
                    print "$rel\0";
                    next;
                }
            }
        }
    }

    opendir(my $dh, $dir) or next;
    my @entries = readdir($dh);
    closedir($dh);

    for my $name (reverse sort @entries) {
        next if substr($name, 0, 1) eq '.';
        my $full = "$dir/$name";
        next unless defined lstat($full);
        next if -l _;
        next unless -d _;
        push @stack, [$full, "$rel/$name"];
    }
}
"#;

/// 工作区内发现的一个嵌套 Git 仓库。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NestedRepository {
    /// 相对于当前仓库工作区根目录的 POSIX 风格路径（以 `/` 分隔，无前导与尾部 `/`）。
    pub relative_path: String,

    /// 嵌套仓库在仓库所在机器上的绝对路径。
    pub path: String,

    /// 当前检出的完整对象 ID；未出生分支或不可读时为 `None`。
    pub head: Option<String>,

    /// 当前检出的完整分支引用名（如 `refs/heads/main`）；分离 HEAD 或不可读时为 `None`。
    pub branch: Option<String>,
}

/// 发现或读取嵌套 Git 仓库时返回的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NestedRepositoryError {
    /// Git 或远端发现脚本输出不符合预期格式，附带出错上下文。
    MalformedOutput(String),

    /// 底层 Git 命令执行或 SSH 传输错误。
    Execution(GitExecutionError),

    /// 工作树清单读取错误。
    Reference(ReferenceError),

    /// 本机扫描任务或根目录文件系统错误。
    Io(String),
}

impl fmt::Display for NestedRepositoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output while reading {context}")
            }

            Self::Execution(error) => error.fmt(formatter),
            Self::Reference(error) => error.fmt(formatter),
            Self::Io(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for NestedRepositoryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::MalformedOutput(_) | Self::Io(_) => None,
            Self::Execution(error) => Some(error),
            Self::Reference(error) => Some(error),
        }
    }
}

impl From<GitExecutionError> for NestedRepositoryError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<GitError> for NestedRepositoryError {
    fn from(error: GitError) -> Self {
        Self::Execution(GitExecutionError::Git(error))
    }
}

impl From<SshError> for NestedRepositoryError {
    fn from(error: SshError) -> Self {
        Self::Execution(GitExecutionError::Ssh(error))
    }
}

impl From<ReferenceError> for NestedRepositoryError {
    fn from(error: ReferenceError) -> Self {
        Self::Reference(error)
    }
}

impl From<SubmoduleServiceError> for NestedRepositoryError {
    fn from(error: SubmoduleServiceError) -> Self {
        match error {
            SubmoduleServiceError::MalformedOutput(context) => Self::MalformedOutput(context),
            SubmoduleServiceError::Execution(exec) => Self::Execution(exec),
            other => Self::MalformedOutput(other.to_string()),
        }
    }
}

/// 扫描当前仓库工作区内的全部嵌套 Git 仓库，排除已登记子模块与当前仓库工作树，并并发读取 `HEAD` 与当前分支。
pub async fn list_nested_repositories(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<NestedRepository>, NestedRepositoryError> {
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }

    // 阶段 1：并发收集规范工作区根目录、已登记子模块路径与工作树清单。
    let (toplevel, submodule_paths, worktrees) = tokio::try_join!(
        read_toplevel(runner, cancel.clone()),
        read_submodule_paths(runner, cancel.clone()),
        async {
            worktrees::list(runner, cancel.clone())
                .await
                .map_err(NestedRepositoryError::from)
        },
    )?;

    let is_remote = runner.is_remote();
    let windows_mode = !is_remote && is_windows_repository_path(&toplevel);
    let canonical_unicode = !is_remote && !windows_mode && cfg!(target_os = "macos");

    let excluded_keys = build_exclusion_keys(
        &toplevel,
        is_remote,
        windows_mode,
        canonical_unicode,
        &submodule_paths,
        &worktrees,
    );

    // 阶段 2：按本机或远端通道执行只读目录发现，绝不将远端路径交给本机文件 API。
    let discovered = if let Some(remote) = runner.remote() {
        discover_remote_nested_paths(
            remote,
            &toplevel,
            runner.allows_interaction(),
            cancel.clone(),
        )
        .await?
    } else if is_remote {
        return Err(NestedRepositoryError::Execution(GitExecutionError::Ssh(
            SshError::new(SshErrorKind::Unavailable),
        )));
    } else {
        discover_local_nested_paths(&toplevel, cancel.clone()).await?
    };

    // 阶段 3：剔除排除集合与重复路径，按自然序排序并有界并发读取各嵌套仓库元数据。
    let filtered =
        filter_and_sort_candidates(discovered, &excluded_keys, windows_mode, canonical_unicode);

    if filtered.is_empty() {
        return Ok(Vec::new());
    }

    let targets: Vec<(String, String)> = filtered
        .into_iter()
        .map(|relative_path| {
            let abs_path = join_nested_absolute_path(&toplevel, &relative_path, is_remote);
            (relative_path, abs_path)
        })
        .collect();

    let metadata_context = Arc::new(NestedMetadataContext {
        host_toplevel: toplevel,
        is_remote,
        windows_mode,
        canonical_unicode,
    });

    read_nested_metadata(runner, targets, metadata_context, cancel).await
}

/// 读取当前仓库规范工作区根目录绝对路径。
async fn read_toplevel(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<String, NestedRepositoryError> {
    let args = vec![
        "rev-parse".to_owned(),
        "--path-format=absolute".to_owned(),
        "--show-toplevel".to_owned(),
    ];

    let output = runner.run(&args, None, cancel).await?;
    parse_toplevel_output(&output, runner.is_remote(), cfg!(windows))
}

/// 严格按 UTF-8 解码 `rev-parse --path-format=absolute --show-toplevel` 输出，并校验绝对路径与剥离本机 Windows 逐字前缀。
fn parse_toplevel_output(
    output: &[u8],
    is_remote: bool,
    strip_cr: bool,
) -> Result<String, NestedRepositoryError> {
    let raw_line = output.strip_suffix(b"\n").unwrap_or(output);
    let line = std::str::from_utf8(raw_line)
        .map_err(|_| NestedRepositoryError::MalformedOutput("show-toplevel".to_owned()))?;

    let trimmed = if !is_remote && strip_cr {
        line.strip_suffix('\r').unwrap_or(line)
    } else {
        line
    };

    let is_valid = if is_remote {
        trimmed.starts_with('/')
    } else {
        is_local_absolute_path(trimmed)
    };

    if !is_valid {
        return Err(NestedRepositoryError::MalformedOutput(
            "show-toplevel".to_owned(),
        ));
    }

    if is_remote {
        Ok(trimmed.to_owned())
    } else {
        Ok(strip_windows_verbatim_prefix(Path::new(trimmed))
            .to_string_lossy()
            .into_owned())
    }
}

/// 并发读取 `.gitmodules` 登记路径与索引中的 `160000` gitlink 路径。
async fn read_submodule_paths(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<String>, NestedRepositoryError> {
    let shared_args = vec![
        "config".to_owned(),
        "-z".to_owned(),
        "--file".to_owned(),
        ".gitmodules".to_owned(),
        "--get-regexp".to_owned(),
        SETTINGS_PATTERN.to_owned(),
    ];
    let ls_args = vec!["ls-files".to_owned(), "-s".to_owned(), "-z".to_owned()];

    let config_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let (shared_result, ls_output) = tokio::try_join!(
        runner.execute(&shared_args, None, &config_options, None, cancel.clone()),
        runner.run(&ls_args, None, cancel),
    )?;

    let shared_entries = parse_settings(&shared_result.stdout)?;
    let gitlinks = parse_gitlinks(&ls_output)?;

    let mut paths = Vec::with_capacity(shared_entries.len() + gitlinks.len());

    for (_, settings) in shared_entries {
        if let Some(path) = settings.path {
            paths.push(path);
        }
    }

    paths.extend(gitlinks.into_keys());
    Ok(paths)
}

/// 在阻塞线程池中执行本机迭代式 DFS，发现所有非隐藏子目录内的有效嵌套仓库并在命中后立即剪枝。
async fn discover_local_nested_paths(
    toplevel: &str,
    cancel: CancelToken,
) -> Result<Vec<String>, NestedRepositoryError> {
    let root = toplevel.to_owned();

    tokio::task::spawn_blocking(move || discover_local_blocking(Path::new(&root), &cancel))
        .await
        .map_err(|error| {
            NestedRepositoryError::Io(format!("local nested repository scan failed: {error}"))
        })?
}

/// 在本机文件系统上执行迭代式 DFS：不将根目录自身纳入结果、跳过 `.*`、绝不跟随符号链接或目录重解析点、命中 `.git` 立即剪枝。
fn discover_local_blocking(
    root: &Path,
    cancel: &CancelToken,
) -> Result<Vec<String>, NestedRepositoryError> {
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }

    let root_entries = fs::read_dir(root)
        .map_err(|error| NestedRepositoryError::Io(format!("failed to read worktree: {error}")))?;

    let mut stack: Vec<(PathBuf, String)> = Vec::new();
    push_child_directories(root_entries, None, &mut stack, cancel)?;

    let mut discovered = Vec::new();

    while let Some((dir_path, rel_path)) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }

        // 进入深度 ≥ 1 的目录后优先检查 `.git` 标记，命中即记录并在此剪枝，跳过其内部目录树。
        if is_git_repository_marker(&dir_path) {
            discovered.push(rel_path);
            continue;
        }

        let Ok(read_dir) = fs::read_dir(&dir_path) else {
            continue;
        };

        push_child_directories(read_dir, Some(&rel_path), &mut stack, cancel)?;
    }

    Ok(discovered)
}

/// 读取当前目录中的非隐藏真实子目录并压入 DFS 栈。
fn push_child_directories(
    read_dir: fs::ReadDir,
    parent_rel: Option<&str>,
    stack: &mut Vec<(PathBuf, String)>,
    cancel: &CancelToken,
) -> Result<(), NestedRepositoryError> {
    for entry_result in read_dir {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }

        let Ok(entry) = entry_result else {
            continue;
        };

        let raw_name = entry.file_name();

        let Some(name) = raw_name.to_str() else {
            continue;
        };

        if name.starts_with('.') || name.is_empty() {
            continue;
        }

        if !is_real_directory(&entry) {
            continue;
        }

        let rel_path = match parent_rel {
            Some(parent) => format!("{parent}/{name}"),
            None => name.to_owned(),
        };

        stack.push((entry.path(), rel_path));
    }

    Ok(())
}

/// 判断目录项是否为真实目录，严格拒绝符号链接与 Windows NTFS 目录重解析点（Junction）。
fn is_real_directory(entry: &DirEntry) -> bool {
    let Ok(file_type) = entry.file_type() else {
        return false;
    };

    if !file_type.is_dir() || file_type.is_symlink() {
        return false;
    }

    !is_directory_reparse_point(entry)
}

/// 判断目录项是否为 Windows NTFS 目录重解析点（非 Windows 平台恒为 `false`）。
#[cfg(windows)]
fn is_directory_reparse_point(entry: &DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;

    use crate::files::WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT;

    fs::symlink_metadata(entry.path())
        .is_ok_and(|meta| (meta.file_attributes() & WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT) != 0)
}

/// 判断目录项是否为 Windows NTFS 目录重解析点（非 Windows 平台恒为 `false`）。
#[cfg(not(windows))]
fn is_directory_reparse_point(_entry: &DirEntry) -> bool {
    false
}

/// 判断目录内是否包含有效的 `.git` 标记：存在满足 Git 骨架（有效 `HEAD` 引用，且含 `objects` 与 `refs` 目录或 `commondir` 文件）的 `.git` 目录，或首行以 `gitdir: ` 开头且目标路径非空的 `.git` 普通文件。
fn is_git_repository_marker(dir: &Path) -> bool {
    let dot_git = dir.join(".git");

    let Ok(meta) = fs::symlink_metadata(&dot_git) else {
        return false;
    };

    if meta.file_type().is_symlink() {
        return false;
    }

    if meta.is_dir() {
        return is_git_directory(&dot_git);
    }

    if meta.is_file() {
        return has_valid_gitdir_declaration(&dot_git);
    }

    false
}

/// 按 Git `is_git_directory` 与 `validate_headref` 骨架校验 `.git` 目录：
/// `HEAD` 必须为有效引用或分离对象 ID，且同时具备 `objects` 与 `refs` 目录或存在 `commondir` 文件。
fn is_git_directory(dot_git: &Path) -> bool {
    if !is_valid_head_reference(&dot_git.join("HEAD")) {
        return false;
    }

    let has_objects_and_refs = fs::metadata(dot_git.join("objects"))
        .is_ok_and(|meta| meta.is_dir())
        && fs::metadata(dot_git.join("refs")).is_ok_and(|meta| meta.is_dir());

    if has_objects_and_refs {
        return true;
    }

    fs::metadata(dot_git.join("commondir")).is_ok_and(|meta| meta.is_file())
}

/// 按 Git `setup.c:validate_headref` 规则校验 `.git/HEAD`：
/// 支持指向 `refs/` 的符号链接、`ref: refs/...` 符号引用，以及 40 位 SHA-1 / 64 位 SHA-256 分离对象 ID。
fn is_valid_head_reference(head_path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(head_path) else {
        return false;
    };

    if meta.file_type().is_symlink() {
        let Ok(target) = fs::read_link(head_path) else {
            return false;
        };

        return is_valid_head_ref_target(target.as_os_str().as_encoded_bytes());
    }

    if !meta.is_file() {
        return false;
    }

    let Ok(file) = File::open(head_path) else {
        return false;
    };

    let mut buffer = Vec::new();

    if file
        .take(MAX_HEAD_PROBE_BYTES as u64)
        .read_to_end(&mut buffer)
        .is_err()
    {
        return false;
    }

    let first_line = buffer.split(|&byte| byte == b'\n').next().unwrap_or(&[]);
    let mut end = first_line.len();

    while end > 0 && matches!(first_line[end - 1], b' ' | b'\t' | b'\r') {
        end -= 1;
    }

    let trimmed = &first_line[..end];

    if let Some(after_prefix) = trimmed.strip_prefix(b"ref:") {
        let start = after_prefix
            .iter()
            .position(|&byte| !matches!(byte, b' ' | b'\t'))
            .unwrap_or(after_prefix.len());
        let target = &after_prefix[start..];

        return is_valid_head_ref_target(target);
    }

    // 分离 HEAD 须为完整 40 位 SHA-1 或 64 位 SHA-256 十六进制对象 ID（兼容大小写，与 Git `get_oid_hex_any` 对齐）。
    matches!(trimmed.len(), 40 | 64) && trimmed.iter().all(u8::is_ascii_hexdigit)
}

/// 校验 `HEAD` 引用目标字节：必须以 `refs/` 开头，且不得包含 ASCII 控制字符或 `..`。
fn is_valid_head_ref_target(target: &[u8]) -> bool {
    target.starts_with(b"refs/")
        && !target.iter().any(|&byte| byte < 0x20 || byte == 0x7F)
        && !target.windows(2).any(|window| window == b"..")
}

/// 最多读取 `.git` 普通文件前 4096 字节，判断首行是否以 `gitdir: ` 开头且去除首尾空白后的目标路径非空。
fn has_valid_gitdir_declaration(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };

    let mut buffer = Vec::new();

    if file
        .take(MAX_GITFILE_PROBE_BYTES as u64)
        .read_to_end(&mut buffer)
        .is_err()
    {
        return false;
    }

    let first_line = buffer.split(|&byte| byte == b'\n').next().unwrap_or(&[]);

    let Some(target) = first_line.strip_prefix(b"gitdir: ") else {
        return false;
    };

    target
        .iter()
        .any(|byte| !matches!(*byte, b' ' | b'\t' | b'\r' | b'\n'))
}

/// 经仓库级常驻复用 SSH 通道在远端主机执行 Perl 发现脚本并解析返回的相对路径列表。
async fn discover_remote_nested_paths(
    remote: &SshConnection,
    toplevel: &str,
    allows_interaction: bool,
    cancel: CancelToken,
) -> Result<Vec<String>, NestedRepositoryError> {
    let command = vec![
        "/usr/bin/perl".to_owned(),
        "-e".to_owned(),
        REMOTE_DISCOVER_SCRIPT.to_owned(),
        "--".to_owned(),
        toplevel.to_owned(),
    ];

    // 原始操作日志固定写入常量标识，不泄露远端路径与脚本正文。
    let log_args = vec![NESTED_REPOSITORIES_LOG_ARG.to_owned()];

    let result = remote
        .execute_raw_operation(
            &command,
            &log_args,
            SshStdin::None,
            &[0],
            OutputMode::Buffered,
            allows_interaction,
            false,
            None,
            true,
            None,
            cancel,
        )
        .await
        .map_err(GitExecutionError::from_ssh_operation_error)?;

    Ok(parse_remote_discovered_paths(&result.stdout))
}

/// 解析远端 Perl 脚本输出的 NUL 分隔相对路径：剔除空项、非法 UTF-8、非法控制字符或越界 `..` 的异常记录，保留合法的空格 / 换行 / Unicode 路径。
pub(crate) fn parse_remote_discovered_paths(output: &[u8]) -> Vec<String> {
    let mut paths = Vec::new();

    for record in output.split(|&byte| byte == 0) {
        if record.is_empty() {
            continue;
        }

        let Ok(text) = std::str::from_utf8(record) else {
            continue;
        };

        if has_forbidden_control_bytes(text) {
            continue;
        }

        if let Some(normalized) = normalize_relative_posix_path(text, false) {
            paths.push(normalized);
        }
    }

    paths
}

/// 元数据并发读取核验工作区根边界时共享的宿主路径上下文。
#[derive(Debug, Clone)]
struct NestedMetadataContext {
    /// 宿主仓库规范工作区根目录绝对路径。
    host_toplevel: String,

    /// 是否经远端 SSH 通道执行。
    is_remote: bool,

    /// 是否按 Windows 路径大小写与分隔符语义比较。
    windows_mode: bool,

    /// 是否按 macOS Unicode 规范等价（NFC）比较。
    canonical_unicode: bool,
}

/// 单个候选嵌套仓库的 `rev-parse --show-toplevel` 根边界核验结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NestedToplevelCheck {
    /// 实际工作区根与预期嵌套仓库精确一致，采纳读取到的 `HEAD` 与分支。
    Matched,

    /// 未回退到宿主仓库但候选仓库自身不可读，保留条目并将 `HEAD` 与分支置空。
    Unreadable,

    /// 实际工作区根偏离预期路径（回退宿主或指向外部仓库），从清单中剔除。
    Mismatched,
}

/// 以有界并发（上限 8）核验工作区根边界并读取每个嵌套仓库的 `HEAD` 与当前分支引用；遇到取消或 SSH 断线立即中止其余任务并向上传播。
async fn read_nested_metadata(
    runner: &GitRunner,
    targets: Vec<(String, String)>,
    context: Arc<NestedMetadataContext>,
    cancel: CancelToken,
) -> Result<Vec<NestedRepository>, NestedRepositoryError> {
    let total = targets.len();
    let child_cancel = CancelToken::new();
    let mut parent_cancelled = cancel.is_cancelled();

    if parent_cancelled {
        child_cancel.cancel();
        return Err(cancelled_error());
    }

    let mut pending = targets.into_iter().enumerate();
    let mut join_set: JoinSet<Result<(usize, Option<NestedRepository>), NestedRepositoryError>> =
        JoinSet::new();

    for _ in 0..MAX_METADATA_CONCURRENCY {
        let Some((index, (relative_path, abs_path))) = pending.next() else {
            break;
        };

        spawn_metadata_task(
            &mut join_set,
            runner.clone(),
            Arc::clone(&context),
            child_cancel.clone(),
            index,
            relative_path,
            abs_path,
        );
    }

    let mut slots: Vec<Option<NestedRepository>> = vec![None; total];
    let mut fatal_error: Option<NestedRepositoryError> = None;

    while !join_set.is_empty() {
        tokio::select! {
            joined = join_set.join_next() => {
                let Some(joined) = joined else {
                    break;
                };

                match joined {
                    Ok(Ok((index, repository))) => {
                        if fatal_error.is_none() {
                            slots[index] = repository;
                        }
                    }

                    Ok(Err(error)) => {
                        if fatal_error.is_none() {
                            fatal_error = Some(error);
                        }

                        child_cancel.cancel();
                    }

                    Err(join_error) => {
                        if fatal_error.is_none() {
                            fatal_error = Some(NestedRepositoryError::Io(format!(
                                "nested repository metadata task failed: {join_error}"
                            )));
                        }

                        child_cancel.cancel();
                    }
                }

                if fatal_error.is_none()
                    && !parent_cancelled
                    && let Some((index, (relative_path, abs_path))) = pending.next()
                {
                    spawn_metadata_task(
                        &mut join_set,
                        runner.clone(),
                        Arc::clone(&context),
                        child_cancel.clone(),
                        index,
                        relative_path,
                        abs_path,
                    );
                }
            }

            _ = cancel.cancelled(), if !parent_cancelled => {
                parent_cancelled = true;

                if fatal_error.is_none() {
                    fatal_error = Some(cancelled_error());
                }

                child_cancel.cancel();
            }
        }
    }

    if let Some(error) = fatal_error {
        return Err(error);
    }

    Ok(slots.into_iter().flatten().collect())
}

/// 在 `JoinSet` 中派生单个嵌套仓库的根边界核验、`HEAD` 与分支只读查询任务。
fn spawn_metadata_task(
    join_set: &mut JoinSet<Result<(usize, Option<NestedRepository>), NestedRepositoryError>>,
    runner: GitRunner,
    context: Arc<NestedMetadataContext>,
    cancel: CancelToken,
    index: usize,
    relative_path: String,
    abs_path: String,
) {
    join_set.spawn(async move {
        let Some((head, branch)) = read_single_repository_head_and_branch(
            &runner,
            &context,
            &relative_path,
            &abs_path,
            cancel,
        )
        .await?
        else {
            return Ok((index, None));
        };

        Ok((
            index,
            Some(NestedRepository {
                relative_path,
                path: abs_path,
                head,
                branch,
            }),
        ))
    });
}

/// 并发核验单个嵌套仓库的工作区根边界并读取 `HEAD` 与分支引用名；使用 `-C <abs_path>` 规避前导 `-` 路径歧义。
async fn read_single_repository_head_and_branch(
    runner: &GitRunner,
    context: &NestedMetadataContext,
    expected_relative_path: &str,
    abs_path: &str,
    cancel: CancelToken,
) -> Result<Option<(Option<String>, Option<String>)>, NestedRepositoryError> {
    let toplevel_args = vec![
        "-C".to_owned(),
        abs_path.to_owned(),
        "rev-parse".to_owned(),
        "--path-format=absolute".to_owned(),
        "--show-toplevel".to_owned(),
    ];
    let head_args = vec![
        "-C".to_owned(),
        abs_path.to_owned(),
        "rev-parse".to_owned(),
        "--verify".to_owned(),
        "--quiet".to_owned(),
        "HEAD".to_owned(),
    ];
    let branch_args = vec![
        "-C".to_owned(),
        abs_path.to_owned(),
        "symbolic-ref".to_owned(),
        "--quiet".to_owned(),
        "HEAD".to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1, 128],
        ..GitExecutionOptions::default()
    };

    let (toplevel_res, head_res, branch_res) = tokio::join!(
        runner.execute(&toplevel_args, None, &options, None, cancel.clone()),
        runner.execute(&head_args, None, &options, None, cancel.clone()),
        runner.execute(&branch_args, None, &options, None, cancel),
    );

    let toplevel_check = evaluate_nested_toplevel(toplevel_res, context, expected_relative_path)?;
    let head = parse_optional_head(head_res)?;
    let branch = parse_optional_branch(branch_res)?;

    match toplevel_check {
        NestedToplevelCheck::Matched => Ok(Some((head, branch))),
        NestedToplevelCheck::Unreadable => Ok(Some((None, None))),
        NestedToplevelCheck::Mismatched => Ok(None),
    }
}

/// 核验单仓 `rev-parse --path-format=absolute --show-toplevel` 输出是否精确归属预期嵌套仓库。
fn evaluate_nested_toplevel(
    result: Result<crate::git::GitCommandResult, GitExecutionError>,
    context: &NestedMetadataContext,
    expected_relative_path: &str,
) -> Result<NestedToplevelCheck, NestedRepositoryError> {
    match result {
        Ok(output) if output.exit_code() == Some(0) => {
            let raw_line = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);

            let Ok(line) = std::str::from_utf8(raw_line) else {
                return Ok(NestedToplevelCheck::Mismatched);
            };

            let trimmed = if !context.is_remote && (cfg!(windows) || context.windows_mode) {
                line.strip_suffix('\r').unwrap_or(line)
            } else {
                line
            };

            let actual_toplevel = if context.is_remote {
                trimmed.to_owned()
            } else {
                strip_windows_verbatim_prefix(Path::new(trimmed))
                    .to_string_lossy()
                    .into_owned()
            };

            let Some(actual_relative) = relative_path_under_root(
                &context.host_toplevel,
                &actual_toplevel,
                context.is_remote,
            ) else {
                return Ok(NestedToplevelCheck::Mismatched);
            };

            let actual_key = exclusion_key(
                &actual_relative,
                context.windows_mode,
                context.canonical_unicode,
            );
            let expected_key = exclusion_key(
                expected_relative_path,
                context.windows_mode,
                context.canonical_unicode,
            );

            if actual_key == expected_key {
                Ok(NestedToplevelCheck::Matched)
            } else {
                Ok(NestedToplevelCheck::Mismatched)
            }
        }

        Ok(_) => Ok(NestedToplevelCheck::Unreadable),

        Err(error @ GitExecutionError::Ssh(_)) => Err(NestedRepositoryError::Execution(error)),

        Err(GitExecutionError::Git(git)) if git.kind == GitErrorKind::Cancelled => Err(
            NestedRepositoryError::Execution(GitExecutionError::Git(git)),
        ),

        Err(_) => Ok(NestedToplevelCheck::Unreadable),
    }
}

/// 解析单仓 `rev-parse --verify --quiet HEAD` 结果；取消与 SSH 故障向上传播，退出码 `1`/`128` 或非法输出降级为 `None`。
fn parse_optional_head(
    result: Result<crate::git::GitCommandResult, GitExecutionError>,
) -> Result<Option<String>, NestedRepositoryError> {
    match result {
        Ok(output) if output.exit_code() == Some(0) => {
            let Ok(text) = std::str::from_utf8(&output.stdout) else {
                return Ok(None);
            };

            let oid = text.trim_end_matches(['\r', '\n']);

            if is_valid_object_id(oid) {
                Ok(Some(oid.to_owned()))
            } else {
                Ok(None)
            }
        }

        Ok(_) => Ok(None),

        Err(error @ GitExecutionError::Ssh(_)) => Err(NestedRepositoryError::Execution(error)),

        Err(GitExecutionError::Git(git)) if git.kind == GitErrorKind::Cancelled => Err(
            NestedRepositoryError::Execution(GitExecutionError::Git(git)),
        ),

        Err(_) => Ok(None),
    }
}

/// 解析单仓 `symbolic-ref --quiet HEAD` 结果；取消与 SSH 故障向上传播，分离 HEAD 或不可读降级为 `None`。
fn parse_optional_branch(
    result: Result<crate::git::GitCommandResult, GitExecutionError>,
) -> Result<Option<String>, NestedRepositoryError> {
    match result {
        Ok(output) if output.exit_code() == Some(0) => {
            let Ok(text) = std::str::from_utf8(&output.stdout) else {
                return Ok(None);
            };

            let branch = text.trim_end_matches(['\r', '\n']);

            if branch.is_empty() {
                Ok(None)
            } else {
                Ok(Some(branch.to_owned()))
            }
        }

        Ok(_) => Ok(None),

        Err(error @ GitExecutionError::Ssh(_)) => Err(NestedRepositoryError::Execution(error)),

        Err(GitExecutionError::Git(git)) if git.kind == GitErrorKind::Cancelled => Err(
            NestedRepositoryError::Execution(GitExecutionError::Git(git)),
        ),

        Err(_) => Ok(None),
    }
}

/// 汇总已登记子模块路径与位于工作区内部的链接工作树路径，生成与平台路径等价语义匹配的排除键集合。
fn build_exclusion_keys(
    toplevel: &str,
    is_remote: bool,
    windows_mode: bool,
    canonical_unicode: bool,
    submodule_paths: &[String],
    worktrees: &[Worktree],
) -> HashSet<String> {
    let mut keys = HashSet::with_capacity(submodule_paths.len() + worktrees.len());

    for raw_sub in submodule_paths {
        if let Some(normalized) = normalize_relative_posix_path(raw_sub, windows_mode) {
            keys.insert(exclusion_key(&normalized, windows_mode, canonical_unicode));
        }
    }

    for worktree in worktrees {
        if worktree.is_current || worktree.is_bare {
            continue;
        }

        if let Some(relative) = relative_path_under_root(toplevel, &worktree.path, is_remote) {
            keys.insert(exclusion_key(&relative, windows_mode, canonical_unicode));
        }
    }

    keys
}

/// 按排除键集合过滤并去重候选项，最终按 `natural_cmp` 自然升序返回。
fn filter_and_sort_candidates(
    candidates: Vec<String>,
    excluded_keys: &HashSet<String>,
    windows_mode: bool,
    canonical_unicode: bool,
) -> Vec<String> {
    let mut seen = HashSet::with_capacity(candidates.len());
    let mut kept = Vec::with_capacity(candidates.len());

    for raw in candidates {
        let Some(normalized) = normalize_relative_posix_path(&raw, windows_mode) else {
            continue;
        };

        let key = exclusion_key(&normalized, windows_mode, canonical_unicode);

        if excluded_keys.contains(&key) || !seen.insert(key) {
            continue;
        }

        kept.push(normalized);
    }

    kept.sort_by(|left, right| natural_cmp(left, right));
    kept
}

/// 将相对路径规范化为无前导与尾部 `/` 的 POSIX 路径；拒绝空路径、绝对路径或含 `..` 的越界路径。
pub(crate) fn normalize_relative_posix_path(raw: &str, split_backslash: bool) -> Option<String> {
    if raw.is_empty() || raw.as_bytes().contains(&0) {
        return None;
    }

    if raw.starts_with('/') || (split_backslash && raw.starts_with('\\')) {
        return None;
    }

    let mut segments = Vec::new();

    if split_backslash {
        for segment in raw.split(['/', '\\']) {
            if segment.is_empty() || segment == "." {
                continue;
            }

            if segment == ".." {
                return None;
            }

            segments.push(segment);
        }
    } else {
        for segment in raw.split('/') {
            if segment.is_empty() || segment == "." {
                continue;
            }

            if segment == ".." {
                return None;
            }

            segments.push(segment);
        }
    }

    if segments.is_empty() {
        None
    } else {
        Some(segments.join("/"))
    }
}

/// 当 `candidate` 严格位于 `root` 目录内部时，返回无首尾 `/` 的 POSIX 相对路径；相等或位于外部时返回 `None`。
pub(crate) fn relative_path_under_root(
    root: &str,
    candidate: &str,
    is_remote: bool,
) -> Option<String> {
    if !is_remote && (is_windows_repository_path(root) || is_windows_repository_path(candidate)) {
        return relative_windows_path_under_root(root, candidate);
    }

    let trimmed_root = if root == "/" {
        "/"
    } else {
        root.trim_end_matches('/')
    };

    let tail = if trimmed_root == "/" {
        candidate.strip_prefix('/')?
    } else {
        candidate.strip_prefix(trimmed_root)?.strip_prefix('/')?
    };

    normalize_relative_posix_path(tail, false)
}

/// 按 Windows 路径规范化与大小写不敏感逐段比对，剥离 `root` 前缀并输出 POSIX `/` 相对路径。
fn relative_windows_path_under_root(root: &str, candidate: &str) -> Option<String> {
    let norm_root = normalize_windows_path(root);
    let norm_cand = normalize_windows_path(candidate);

    let (root_prefix, root_segments) = split_normalized_windows_path(&norm_root)?;
    let (cand_prefix, cand_segments) = split_normalized_windows_path(&norm_cand)?;

    if windows_path_equivalence_key(root_prefix) != windows_path_equivalence_key(cand_prefix) {
        return None;
    }

    if cand_segments.len() <= root_segments.len() {
        return None;
    }

    for (root_seg, cand_seg) in root_segments.iter().zip(cand_segments.iter()) {
        if windows_path_equivalence_key(root_seg) != windows_path_equivalence_key(cand_seg) {
            return None;
        }
    }

    let relative = cand_segments[root_segments.len()..].join("/");
    normalize_relative_posix_path(&relative, true)
}

/// 将 `normalize_windows_path` 的结果拆分为 “根命名空间前缀” 与 “目录段列表”。
fn split_normalized_windows_path(normalized: &str) -> Option<(&str, Vec<&str>)> {
    if let Some(rest) = normalized.strip_prefix(r"\\?\Volume{") {
        let close = rest.find('}')?;
        let prefix_len = r"\\?\Volume{".len() + close + 1;
        let prefix = &normalized[..prefix_len];
        let tail = normalized[prefix_len..].trim_start_matches('\\');
        let segments = tail.split('\\').filter(|seg| !seg.is_empty()).collect();
        return Some((prefix, segments));
    }

    if let Some(rest) = normalized.strip_prefix(r"\\") {
        let mut iter = rest.split('\\').filter(|seg| !seg.is_empty());
        let server = iter.next()?;
        let share = iter.next()?;
        let prefix_len = 2 + server.len() + 1 + share.len();
        let prefix = normalized.get(..prefix_len)?;
        let segments: Vec<&str> = iter.collect();
        return Some((prefix, segments));
    }

    let bytes = normalized.as_bytes();

    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        let prefix = &normalized[..2];
        let segments = normalized[3..]
            .split('\\')
            .filter(|seg| !seg.is_empty())
            .collect();
        return Some((prefix, segments));
    }

    None
}

/// 根据目标机器路径语义生成用于排除与去重比较的规范键。
fn exclusion_key(relative_path: &str, windows_mode: bool, canonical_unicode: bool) -> String {
    if windows_mode {
        relative_path
            .split('/')
            .map(windows_path_equivalence_key)
            .collect::<Vec<_>>()
            .join("/")
    } else if canonical_unicode {
        relative_path.nfc().collect()
    } else {
        relative_path.to_owned()
    }
}

/// 将相对路径拼接为仓库所在机器上的绝对路径；本机路径经 `strip_windows_verbatim_prefix` 清理扩展前缀。
pub(crate) fn join_nested_absolute_path(
    toplevel: &str,
    relative_path: &str,
    is_remote: bool,
) -> String {
    if is_remote {
        let trimmed_base = toplevel.trim_end_matches('/');
        let trimmed_rel = relative_path.trim_start_matches('/');

        if trimmed_rel.is_empty() {
            return if trimmed_base.is_empty() {
                "/".to_owned()
            } else {
                trimmed_base.to_owned()
            };
        }

        return format!("{trimmed_base}/{trimmed_rel}");
    }

    if is_windows_repository_path(toplevel) {
        let clean_base = normalize_windows_path(toplevel);
        let rel_win = relative_path.replace('/', r"\");

        if clean_base.ends_with('\\') {
            return format!("{clean_base}{rel_win}");
        }

        return format!(r"{clean_base}\{rel_win}");
    }

    let mut joined = PathBuf::from(toplevel);

    for segment in relative_path.split('/').filter(|part| !part.is_empty()) {
        joined.push(segment);
    }

    strip_windows_verbatim_prefix(&joined)
        .to_string_lossy()
        .into_owned()
}

/// 判断字符串是否包含除 `\n` 以外的 NUL 或 ASCII 控制字符（允许 POSIX 目录名中的 `\n`）。
fn has_forbidden_control_bytes(text: &str) -> bool {
    text.bytes()
        .any(|byte| byte == 0 || (byte < 0x20 && byte != b'\n') || byte == 0x7F)
}

/// 构造协作取消对应的统一 `NestedRepositoryError`。
fn cancelled_error() -> NestedRepositoryError {
    NestedRepositoryError::Execution(GitExecutionError::Git(GitError::cancelled(&[
        NESTED_REPOSITORIES_LOG_ARG.to_owned(),
    ])))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use crate::git::test_support::{TempGitRepo, find_git_executable};
    use crate::runtime::runtime;

    use super::*;

    /// 在指定目录执行隔离配置与身份的本机 Git 命令。
    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new(find_git_executable())
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                crate::process::platform::null_device_path(),
            )
            .env("GIT_AUTHOR_NAME", "Spooky Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@spooky.local")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_NAME", "Spooky Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@spooky.local")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .args(args)
            .output()
            .expect("spawn git");

        assert!(
            output.status.success(),
            "git {:?} in {} failed: {}",
            args,
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );

        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// 在指定目录初始化一个普通 Git 仓库并按需创建提交。
    fn init_repo(dir: &Path, with_commit: bool) -> Option<String> {
        fs::create_dir_all(dir).expect("create repo dir");
        run_git(dir, &["init", "-q", "-b", "main"]);

        if with_commit {
            fs::write(dir.join("file.txt"), "hello\n").expect("write file");
            run_git(dir, &["add", "file.txt"]);
            run_git(dir, &["commit", "-qm", "init"]);
            Some(run_git(dir, &["rev-parse", "HEAD"]))
        } else {
            None
        }
    }

    #[test]
    fn list_nested_repositories_discovers_valid_cases_and_sorts_naturally() {
        runtime().block_on(async {
            let root = TempGitRepo::new();
            let runner = root.runner();

            fs::write(root.path().join("README.md"), "root\n").expect("write readme");
            fs::write(root.path().join(".gitignore"), "vendor/\n").expect("write gitignore");
            run_git(root.path(), &["add", "README.md", ".gitignore"]);
            run_git(root.path(), &["commit", "-qm", "root init"]);

            // 顶层已提交仓库。
            let subrepo_head = init_repo(&root.path().join("subrepo"), true).expect("subrepo head");

            // 多级目录下未出生分支仓库。
            init_repo(&root.path().join("packages/unborn"), false);

            // 分离 HEAD 仓库。
            let detached_dir = root.path().join("packages/detached");
            let detached_head = init_repo(&detached_dir, true).expect("detached head");
            run_git(&detached_dir, &["checkout", "-q", "--detach", "HEAD"]);

            // 被 `.gitignore` 忽略的非隐藏目录下的嵌套仓库必须被发现。
            let ignored_head =
                init_repo(&root.path().join("vendor/ignored-repo"), true).expect("ignored head");

            // 含空格、Unicode 与前导 `-` 的特殊路径嵌套仓库。
            let space_head =
                init_repo(&root.path().join("dir space/中文 仓"), true).expect("space head");
            let dash_head = init_repo(&root.path().join("-dash-repo"), true).expect("dash head");

            // 独立 `.git` 文件（`--separate-git-dir`）组成的嵌套仓库。
            let sep_holder = TempGitRepo::new();
            let sep_git_dir = sep_holder.path().join("separate.git");
            let sep_worktree = root.path().join("separate-wt");
            fs::create_dir_all(&sep_worktree).expect("create separate dir");
            let sep_git_str = strip_windows_verbatim_prefix(&sep_git_dir)
                .to_string_lossy()
                .replace('\\', "/");
            run_git(
                &sep_worktree,
                &[
                    "init",
                    "-q",
                    "-b",
                    "main",
                    "--separate-git-dir",
                    &sep_git_str,
                ],
            );
            fs::write(sep_worktree.join("s.txt"), "sep\n").expect("write sep");
            run_git(&sep_worktree, &["add", "s.txt"]);
            run_git(&sep_worktree, &["commit", "-qm", "sep"]);
            let sep_head = run_git(&sep_worktree, &["rev-parse", "HEAD"]);

            // 自然序排序验证：`repo2` 必须排在 `repo10` 之前。
            let repo10_head = init_repo(&root.path().join("repo10"), true).expect("repo10 head");
            let repo2_head = init_repo(&root.path().join("repo2"), true).expect("repo2 head");

            // 指向不存在目录的 `.git` 文件触发单仓读取退出码 128，应降级为 `head: None, branch: None` 且不阻断其余仓库。
            let broken_dir = root.path().join("unreadable-gitdir");
            fs::create_dir_all(&broken_dir).expect("create broken dir");
            fs::write(
                broken_dir.join(".git"),
                "gitdir: /nonexistent/spooky-missing-gitdir\n",
            )
            .expect("write broken gitdir");

            let items = list_nested_repositories(&runner, CancelToken::new())
                .await
                .expect("list nested repositories");

            let rels: Vec<&str> = items
                .iter()
                .map(|item| item.relative_path.as_str())
                .collect();
            assert_eq!(
                rels,
                vec![
                    "-dash-repo",
                    "dir space/中文 仓",
                    "packages/detached",
                    "packages/unborn",
                    "repo2",
                    "repo10",
                    "separate-wt",
                    "subrepo",
                    "unreadable-gitdir",
                    "vendor/ignored-repo",
                ]
            );

            let by_rel = |rel: &str| {
                items
                    .iter()
                    .find(|item| item.relative_path == rel)
                    .expect("expected nested repo")
            };

            assert_eq!(
                by_rel("subrepo").head.as_deref(),
                Some(subrepo_head.as_str())
            );
            assert_eq!(by_rel("subrepo").branch.as_deref(), Some("refs/heads/main"));

            assert_eq!(by_rel("packages/unborn").head, None);
            assert_eq!(
                by_rel("packages/unborn").branch.as_deref(),
                Some("refs/heads/main")
            );

            assert_eq!(
                by_rel("packages/detached").head.as_deref(),
                Some(detached_head.as_str())
            );
            assert_eq!(by_rel("packages/detached").branch, None);

            assert_eq!(
                by_rel("vendor/ignored-repo").head.as_deref(),
                Some(ignored_head.as_str())
            );
            assert_eq!(
                by_rel("dir space/中文 仓").head.as_deref(),
                Some(space_head.as_str())
            );
            assert_eq!(
                by_rel("-dash-repo").head.as_deref(),
                Some(dash_head.as_str())
            );
            assert_eq!(
                by_rel("separate-wt").head.as_deref(),
                Some(sep_head.as_str())
            );
            assert_eq!(by_rel("repo2").head.as_deref(), Some(repo2_head.as_str()));
            assert_eq!(by_rel("repo10").head.as_deref(), Some(repo10_head.as_str()));
            assert_eq!(by_rel("unreadable-gitdir").head, None);
            assert_eq!(by_rel("unreadable-gitdir").branch, None);
        });
    }

    #[test]
    fn list_nested_repositories_enforces_exclusions_pruning_fake_markers_and_symlink_safety() {
        runtime().block_on(async {
            let root = TempGitRepo::new();
            let runner = root.runner();

            fs::write(root.path().join("root.txt"), "root\n").expect("write root");
            run_git(root.path(), &["add", "root.txt"]);
            run_git(root.path(), &["commit", "-qm", "root init"]);

            // 有效嵌套仓库及其内部的次级嵌套仓库：次级必须被剪枝。
            init_repo(&root.path().join("outer"), true);
            init_repo(&root.path().join("outer/inner"), true);

            // 隐藏目录中的仓库必须跳过。
            init_repo(&root.path().join(".build/checkouts/dep"), true);
            init_repo(&root.path().join(".claude/worktrees/wt"), true);

            // 假 `.git` 普通文件与空 `.git` 目录不得误报。
            let fake_file_dir = root.path().join("fake-file");
            fs::create_dir_all(&fake_file_dir).expect("create fake-file");
            fs::write(fake_file_dir.join(".git"), "not a gitdir pointer\n")
                .expect("write fake .git");

            let empty_git_dir = root.path().join("fake-dir");
            fs::create_dir_all(empty_git_dir.join(".git")).expect("create empty .git dir");

            // 已登记子模块（`.gitmodules` + 索引 gitlink）及其内部嵌套仓库不得出现。
            let upstream = TempGitRepo::new();
            init_repo(upstream.path(), true);
            let upstream_str = strip_windows_verbatim_prefix(upstream.path())
                .to_string_lossy()
                .replace('\\', "/");

            run_git(
                root.path(),
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "submodule",
                    "add",
                    "-q",
                    &upstream_str,
                    "deps/submod",
                ],
            );
            run_git(root.path(), &["commit", "-qm", "add submodule"]);
            init_repo(&root.path().join("deps/submod/deep-nested"), true);

            // 仅存在于索引中的 `160000` gitlink（无 `.gitmodules` 条目）同样必须排除。
            let gitlink_dir = root.path().join("deps/index-only-gitlink");
            let gitlink_head = init_repo(&gitlink_dir, true).expect("gitlink head");
            run_git(
                root.path(),
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("160000,{gitlink_head},deps/index-only-gitlink"),
                ],
            );

            // 位于工作区内部的 linked worktree 及其内部嵌套仓库不得出现。
            let wt_dir = root.path().join("worktrees/linked-wt");
            let wt_str = strip_windows_verbatim_prefix(&wt_dir)
                .to_string_lossy()
                .replace('\\', "/");
            run_git(
                root.path(),
                &["worktree", "add", "-q", "-b", "linked", &wt_str],
            );
            init_repo(&wt_dir.join("inside-wt"), true);

            // 指向外部仓库与指向父目录成环的符号链接绝不跟随、绝不死循环。
            let external = TempGitRepo::new();
            init_repo(&external.path().join("ext-repo"), true);

            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(external.path(), root.path().join("link-outside"))
                    .expect("symlink outside");
                std::os::unix::fs::symlink(root.path(), root.path().join("link-cycle"))
                    .expect("symlink cycle");
                let sym_git_holder = root.path().join("symlink-dotgit-holder");
                fs::create_dir_all(&sym_git_holder).expect("create symlink dotgit holder");
                std::os::unix::fs::symlink(
                    root.path().join("outer/.git"),
                    sym_git_holder.join(".git"),
                )
                .expect("symlink git");
            }

            let items = list_nested_repositories(&runner, CancelToken::new())
                .await
                .expect("list nested repositories");

            let rels: Vec<&str> = items
                .iter()
                .map(|item| item.relative_path.as_str())
                .collect();
            assert_eq!(rels, vec!["outer"]);
        });
    }

    #[test]
    fn list_nested_repositories_returns_cancelled_immediately_when_pre_cancelled() {
        runtime().block_on(async {
            let root = TempGitRepo::new();
            let runner = root.runner();
            let cancel = CancelToken::new();
            cancel.cancel();

            let err = list_nested_repositories(&runner, cancel)
                .await
                .expect_err("cancelled token should fail");

            assert!(matches!(
                err,
                NestedRepositoryError::Execution(GitExecutionError::Git(git))
                    if git.kind == GitErrorKind::Cancelled
            ));
        });
    }

    #[test]
    fn parse_remote_discovered_paths_handles_special_chars_empty_and_malformed_records() {
        let raw = concat!(
            "subrepo\0",
            "packages/with space\0",
            "dir/line\nbreak\0",
            "中文/仓库\0",
            "\0",
            "///\0",
            "../escape\0",
            "/absolute\0",
            "bad\x01ctrl\0",
            "bad\rcr\0",
            "bad\x7fdel\0",
            "tail/valid\0",
        );

        let parsed = parse_remote_discovered_paths(raw.as_bytes());
        assert_eq!(
            parsed,
            vec![
                "subrepo".to_owned(),
                "packages/with space".to_owned(),
                "dir/line\nbreak".to_owned(),
                "中文/仓库".to_owned(),
                "tail/valid".to_owned(),
            ]
        );
    }

    #[test]
    fn windows_path_symmetry_normalizes_separators_verbatim_and_exclusions() {
        // Windows 反斜杠、`\\?\` 扩展前缀、大小写差异与 UNC 路径均能准确剥离前缀并归一化为 POSIX `/` 相对路径。
        assert_eq!(
            relative_path_under_root(
                r"\\?\C:\Work\Repo",
                r"c:/work/repo/Worktrees/Linked-WT/",
                false,
            ),
            Some("Worktrees/Linked-WT".to_owned())
        );

        assert_eq!(
            relative_path_under_root(
                r"\\?\UNC\Server\Share\Repo",
                r"//server/share/repo/sub/wt",
                false,
            ),
            Some("sub/wt".to_owned())
        );

        assert_eq!(
            relative_path_under_root(r"C:\Work\Repo", r"C:\Work\Repo", false),
            None
        );

        assert_eq!(
            relative_path_under_root(r"C:\Work\Repo", r"C:\Work\Repo2\wt", false),
            None
        );

        // 绝对路径拼接自动清理 `\\?\` 并使用 Windows 反斜杠分隔。
        assert_eq!(
            join_nested_absolute_path(r"\\?\C:\Work\Repo", "packages/tool", false),
            r"C:\Work\Repo\packages\tool"
        );

        assert_eq!(
            join_nested_absolute_path("/srv/app/", "packages/tool", true),
            "/srv/app/packages/tool"
        );

        // Windows 模式下子模块与工作树排除对大小写和斜杠不敏感。
        let worktrees = vec![Worktree {
            path: r"\\?\C:\Work\Repo\Worktrees\Wt1".to_owned(),
            head: None,
            branch: None,
            is_main: false,
            is_current: false,
            is_bare: false,
            lock_reason: None,
            prunable_reason: None,
        }];

        let excluded = build_exclusion_keys(
            r"c:/work/repo",
            false,
            true,
            false,
            &[r"Deps\SubMod\".to_owned()],
            &worktrees,
        );

        let kept = filter_and_sort_candidates(
            vec![
                "deps/submod".to_owned(),
                "worktrees/wt1".to_owned(),
                "Repo10".to_owned(),
                "repo2".to_owned(),
            ],
            &excluded,
            true,
            false,
        );

        assert_eq!(kept, vec!["repo2".to_owned(), "Repo10".to_owned()]);
    }

    #[cfg(unix)]
    #[test]
    fn remote_perl_discover_script_matches_local_semantics() {
        let perl_bin = Path::new("/usr/bin/perl");

        if !perl_bin.exists() {
            return;
        }

        let root = TempGitRepo::new();
        let external = TempGitRepo::new();

        init_repo(&root.path().join("alpha"), true);
        init_repo(&root.path().join("alpha/pruned-child"), true);
        init_repo(&root.path().join("dir space/中文"), true);
        init_repo(&root.path().join("dir/line\nbreak"), true);
        init_repo(&root.path().join(".hidden/ignored"), true);
        init_repo(&external.path().join("outside-repo"), true);

        // 有效 `.git` 文件（含剪枝子仓）与有效 `HEAD + commondir` 目录。
        let gitfile_dir = root.path().join("gitfile-repo");
        fs::create_dir_all(&gitfile_dir).expect("create gitfile dir");
        fs::write(gitfile_dir.join(".git"), "gitdir: /elsewhere\n").expect("write gitfile");
        init_repo(&gitfile_dir.join("pruned-child"), true);

        let commondir_dir = root.path().join("commondir-repo");
        fs::create_dir_all(commondir_dir.join(".git")).expect("create commondir .git");
        fs::write(commondir_dir.join(".git/HEAD"), "ref: refs/heads/main\n")
            .expect("write commondir HEAD");
        fs::write(commondir_dir.join(".git/commondir"), "../shared.git\n")
            .expect("write commondir file");
        init_repo(&commondir_dir.join("pruned-child"), true);

        // 残缺 `.git` 目录与无效 `.git` 文件不得误报，也不得剪枝遮蔽下层真实嵌套仓库。
        let incomplete_dir = root.path().join("incomplete-dotgit");
        fs::create_dir_all(incomplete_dir.join(".git")).expect("create incomplete .git");
        fs::write(incomplete_dir.join(".git/HEAD"), "ref: refs/heads/main\n")
            .expect("write incomplete HEAD");
        init_repo(&incomplete_dir.join("inner-valid"), true);

        let partial_objects_dir = root.path().join("partial-objects-only");
        fs::create_dir_all(partial_objects_dir.join(".git/objects"))
            .expect("create partial .git/objects");
        fs::write(
            partial_objects_dir.join(".git/HEAD"),
            "ref: refs/heads/main\n",
        )
        .expect("write partial HEAD");
        init_repo(&partial_objects_dir.join("inner-valid"), true);

        let empty_gitdir_dir = root.path().join("empty-gitdir-file");
        fs::create_dir_all(&empty_gitdir_dir).expect("create empty-gitdir dir");
        fs::write(empty_gitdir_dir.join(".git"), "gitdir:   \t\r\n")
            .expect("write empty target gitdir");
        init_repo(&empty_gitdir_dir.join("inner-valid"), true);

        let no_space_gitdir_dir = root.path().join("no-space-gitdir-file");
        fs::create_dir_all(&no_space_gitdir_dir).expect("create no-space-gitdir dir");
        fs::write(no_space_gitdir_dir.join(".git"), "gitdir:/elsewhere\n")
            .expect("write no-space gitdir");
        init_repo(&no_space_gitdir_dir.join("inner-valid"), true);

        let multiline_empty_dir = root.path().join("multiline-empty-gitdir");
        fs::create_dir_all(&multiline_empty_dir).expect("create multiline-empty-gitdir dir");
        fs::write(
            multiline_empty_dir.join(".git"),
            "gitdir:   \n/second-line\n",
        )
        .expect("write multiline empty gitdir");
        init_repo(&multiline_empty_dir.join("inner-valid"), true);

        let fake_file = root.path().join("fake-file");
        fs::create_dir_all(&fake_file).expect("create fake file dir");
        fs::write(fake_file.join(".git"), "invalid content\n").expect("write fake");

        let fake_dir = root.path().join("fake-dir");
        fs::create_dir_all(fake_dir.join(".git")).expect("create empty .git");

        // 完整 `objects/` + `refs/` 骨架但 `HEAD` 内容非法（空文件、乱码、非 `refs/` 前缀、含 `..` 或无效符号链接）不得剪枝下层有效仓库。
        let invalid_head_cases: &[(&str, &str)] = &[
            ("invalid-head-empty", ""),
            ("invalid-head-corrupt", "corrupt\n"),
            ("invalid-head-nonref", "ref: invalid\n"),
            ("invalid-head-dotdot", "ref: refs/heads/../main\n"),
        ];

        for &(dir_name, head_content) in invalid_head_cases {
            let dir = root.path().join(dir_name);
            fs::create_dir_all(dir.join(".git/objects")).expect("create invalid head objects");
            fs::create_dir_all(dir.join(".git/refs")).expect("create invalid head refs");
            fs::write(dir.join(".git/HEAD"), head_content).expect("write invalid HEAD");
            init_repo(&dir.join("inner-valid"), true);
        }

        let invalid_symlink_head = root.path().join("invalid-head-symlink");
        fs::create_dir_all(invalid_symlink_head.join(".git/objects"))
            .expect("create invalid symlink head objects");
        fs::create_dir_all(invalid_symlink_head.join(".git/refs"))
            .expect("create invalid symlink head refs");
        std::os::unix::fs::symlink("heads/main", invalid_symlink_head.join(".git/HEAD"))
            .expect("symlink invalid HEAD");
        init_repo(&invalid_symlink_head.join("inner-valid"), true);

        // 合法 `HEAD` 变体（多空白与 CRLF 符号引用、40 位 SHA-1、64 位 SHA-256、符号链接 `HEAD -> refs/heads/main`）必须识别并剪枝子目录。
        let valid_head_cases: &[(&str, &str)] = &[
            ("valid-head-ref-crlf", "ref:  \t refs/heads/main  \r\n"),
            (
                "valid-head-sha1",
                "0123456789abcdef0123456789ABCDEF01234567\r\n",
            ),
            (
                "valid-head-sha256",
                "0123456789abcdef0123456789abcdef0123456789ABCDEF0123456789ABCDEF\n",
            ),
        ];

        for &(dir_name, head_content) in valid_head_cases {
            let dir = root.path().join(dir_name);
            fs::create_dir_all(dir.join(".git/objects")).expect("create valid head objects");
            fs::create_dir_all(dir.join(".git/refs")).expect("create valid head refs");
            fs::write(dir.join(".git/HEAD"), head_content).expect("write valid HEAD");
            init_repo(&dir.join("pruned-child"), true);
        }

        let valid_symlink_head = root.path().join("valid-head-symlink");
        fs::create_dir_all(valid_symlink_head.join(".git/objects"))
            .expect("create valid symlink head objects");
        fs::create_dir_all(valid_symlink_head.join(".git/refs"))
            .expect("create valid symlink head refs");
        std::os::unix::fs::symlink("refs/heads/main", valid_symlink_head.join(".git/HEAD"))
            .expect("symlink valid HEAD");
        init_repo(&valid_symlink_head.join("pruned-child"), true);

        // 符号链接与成环符号链接必须被忽略。
        std::os::unix::fs::symlink(external.path(), root.path().join("sym-outside"))
            .expect("symlink outside");
        std::os::unix::fs::symlink(root.path(), root.path().join("sym-cycle"))
            .expect("symlink cycle");

        let output = Command::new(perl_bin)
            .args([
                "-e",
                REMOTE_DISCOVER_SCRIPT,
                "--",
                &root.path().to_string_lossy(),
            ])
            .output()
            .expect("run perl discovery script");

        assert!(
            output.status.success(),
            "perl script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let mut parsed = parse_remote_discovered_paths(&output.stdout);
        parsed.sort_by(|left, right| natural_cmp(left, right));

        assert_eq!(
            parsed,
            vec![
                "alpha".to_owned(),
                "commondir-repo".to_owned(),
                "dir space/中文".to_owned(),
                "dir/line\nbreak".to_owned(),
                "empty-gitdir-file/inner-valid".to_owned(),
                "gitfile-repo".to_owned(),
                "incomplete-dotgit/inner-valid".to_owned(),
                "invalid-head-corrupt/inner-valid".to_owned(),
                "invalid-head-dotdot/inner-valid".to_owned(),
                "invalid-head-empty/inner-valid".to_owned(),
                "invalid-head-nonref/inner-valid".to_owned(),
                "invalid-head-symlink/inner-valid".to_owned(),
                "multiline-empty-gitdir/inner-valid".to_owned(),
                "no-space-gitdir-file/inner-valid".to_owned(),
                "partial-objects-only/inner-valid".to_owned(),
                "valid-head-ref-crlf".to_owned(),
                "valid-head-sha1".to_owned(),
                "valid-head-sha256".to_owned(),
                "valid-head-symlink".to_owned(),
            ]
        );
    }

    #[test]
    fn list_nested_repositories_filters_incomplete_dot_git_fallback_to_host() {
        runtime().block_on(async {
            let root = TempGitRepo::new();
            let runner = root.runner();

            fs::write(root.path().join("README.md"), "host\n").expect("write host readme");
            run_git(root.path(), &["add", "README.md"]);
            run_git(root.path(), &["commit", "-qm", "host init"]);

            // 仅含 `.git/HEAD` 缺少 `objects` / `refs` 的残缺目录：不得剪枝，须发现其下真实仓库。
            let incomplete_dir = root.path().join("incomplete-dotgit");
            fs::create_dir_all(incomplete_dir.join(".git")).expect("create incomplete .git");
            fs::write(incomplete_dir.join(".git/HEAD"), "ref: refs/heads/main\n")
                .expect("write incomplete HEAD");
            let incomplete_inner_head =
                init_repo(&incomplete_dir.join("inner-valid"), true).expect("inner valid head");

            // 仅含 `.git/HEAD` 与 `.git/objects` 缺 `refs` 的残缺目录：同样不得剪枝，须发现其下真实仓库。
            let partial_objects_dir = root.path().join("partial-objects-only");
            fs::create_dir_all(partial_objects_dir.join(".git/objects"))
                .expect("create partial .git/objects");
            fs::write(
                partial_objects_dir.join(".git/HEAD"),
                "ref: refs/heads/main\n",
            )
            .expect("write partial HEAD");
            let partial_inner_head = init_repo(&partial_objects_dir.join("inner-valid"), true)
                .expect("partial inner head");

            // 完整 `objects/` + `refs/` 目录但 `.git/HEAD` 内容非法：不得剪枝，须发现下层真实仓库。
            let invalid_empty_dir = root.path().join("invalid-head-empty");
            fs::create_dir_all(invalid_empty_dir.join(".git/objects"))
                .expect("create empty head objects");
            fs::create_dir_all(invalid_empty_dir.join(".git/refs"))
                .expect("create empty head refs");
            fs::write(invalid_empty_dir.join(".git/HEAD"), "").expect("write empty HEAD");
            let invalid_empty_inner_head = init_repo(&invalid_empty_dir.join("inner-valid"), true)
                .expect("empty head inner valid");

            let invalid_corrupt_dir = root.path().join("invalid-head-corrupt");
            fs::create_dir_all(invalid_corrupt_dir.join(".git/objects"))
                .expect("create corrupt head objects");
            fs::create_dir_all(invalid_corrupt_dir.join(".git/refs"))
                .expect("create corrupt head refs");
            fs::write(invalid_corrupt_dir.join(".git/HEAD"), "corrupt\n")
                .expect("write corrupt HEAD");
            let invalid_corrupt_inner_head =
                init_repo(&invalid_corrupt_dir.join("inner-valid"), true)
                    .expect("corrupt head inner valid");

            let invalid_nonref_dir = root.path().join("invalid-head-nonref");
            fs::create_dir_all(invalid_nonref_dir.join(".git/objects"))
                .expect("create nonref head objects");
            fs::create_dir_all(invalid_nonref_dir.join(".git/refs"))
                .expect("create nonref head refs");
            fs::write(invalid_nonref_dir.join(".git/HEAD"), "ref: invalid\n")
                .expect("write nonref HEAD");
            let invalid_nonref_inner_head =
                init_repo(&invalid_nonref_dir.join("inner-valid"), true)
                    .expect("nonref head inner valid");

            // 首行仅含 `gitdir:   \n`（目标路径为空）的无效 `.git` 文件：不得误报，也不得遮蔽下层仓库。
            let empty_gitdir_dir = root.path().join("empty-gitdir-file");
            fs::create_dir_all(&empty_gitdir_dir).expect("create empty-gitdir dir");
            fs::write(empty_gitdir_dir.join(".git"), "gitdir:   \t\r\n")
                .expect("write empty target gitdir");
            let empty_gitdir_inner_head = init_repo(&empty_gitdir_dir.join("inner-valid"), true)
                .expect("empty gitdir inner head");

            // 缺少空格的 `gitdir:/elsewhere` 与首行为空的跨行 `.git` 文件：同样不得误报或剪枝。
            let no_space_gitdir_dir = root.path().join("no-space-gitdir-file");
            fs::create_dir_all(&no_space_gitdir_dir).expect("create no-space-gitdir dir");
            fs::write(no_space_gitdir_dir.join(".git"), "gitdir:/elsewhere\n")
                .expect("write no-space gitdir");
            let no_space_inner_head = init_repo(&no_space_gitdir_dir.join("inner-valid"), true)
                .expect("no-space inner head");

            let multiline_empty_dir = root.path().join("multiline-empty-gitdir");
            fs::create_dir_all(&multiline_empty_dir).expect("create multiline-empty-gitdir dir");
            fs::write(
                multiline_empty_dir.join(".git"),
                "gitdir:   \n/second-line\n",
            )
            .expect("write multiline empty gitdir");
            let multiline_inner_head = init_repo(&multiline_empty_dir.join("inner-valid"), true)
                .expect("multiline inner head");

            // 合法的 `HEAD + commondir` `.git` 目录形态应被识别、读出元数据并剪枝其下子目录。
            let shared_common = TempGitRepo::new();
            let shared_head = init_repo(shared_common.path(), true).expect("shared common head");
            let shared_git_dir = strip_windows_verbatim_prefix(&shared_common.path().join(".git"))
                .to_string_lossy()
                .replace('\\', "/");

            let commondir_dir = root.path().join("commondir-repo");
            fs::create_dir_all(commondir_dir.join(".git")).expect("create commondir .git");
            fs::write(commondir_dir.join(".git/HEAD"), "ref: refs/heads/main\n")
                .expect("write commondir HEAD");
            fs::write(
                commondir_dir.join(".git/commondir"),
                format!("{shared_git_dir}\n"),
            )
            .expect("write commondir file");
            init_repo(&commondir_dir.join("pruned-child"), true);

            // 合法的 40 位 SHA-1 分离 HEAD、64 位 SHA-256 分离 HEAD 与符号链接 `HEAD -> refs/heads/main` 均须识别并剪枝子目录。
            let detached_sha1_dir = root.path().join("valid-detached-sha1");
            let detached_sha1_head =
                init_repo(&detached_sha1_dir, true).expect("detached sha1 head");
            run_git(&detached_sha1_dir, &["checkout", "-q", "--detach", "HEAD"]);
            init_repo(&detached_sha1_dir.join("pruned-child"), true);

            let detached_sha256_dir = root.path().join("valid-detached-sha256");
            fs::create_dir_all(&detached_sha256_dir).expect("create sha256 repo dir");
            run_git(
                &detached_sha256_dir,
                &["init", "-q", "-b", "main", "--object-format=sha256"],
            );
            fs::write(detached_sha256_dir.join("file.txt"), "sha256\n").expect("write sha256 file");
            run_git(&detached_sha256_dir, &["add", "file.txt"]);
            run_git(&detached_sha256_dir, &["commit", "-qm", "sha256 init"]);
            let detached_sha256_head = run_git(&detached_sha256_dir, &["rev-parse", "HEAD"]);
            assert_eq!(detached_sha256_head.len(), 64);
            run_git(
                &detached_sha256_dir,
                &["checkout", "-q", "--detach", "HEAD"],
            );
            init_repo(&detached_sha256_dir.join("pruned-child"), true);

            #[cfg(unix)]
            let symlink_head_expected_head = {
                let symlink_head_dir = root.path().join("valid-symlink-head");
                let head = init_repo(&symlink_head_dir, true).expect("symlink repo head");
                fs::remove_file(symlink_head_dir.join(".git/HEAD")).expect("remove regular HEAD");
                std::os::unix::fs::symlink("refs/heads/main", symlink_head_dir.join(".git/HEAD"))
                    .expect("symlink HEAD");
                init_repo(&symlink_head_dir.join("pruned-child"), true);
                head
            };

            // 正常嵌套仓库与损坏 `gitdir:` 仓库（保持识别、降级元数据与剪枝语义）用于对照校验。
            let valid_head = init_repo(&root.path().join("valid-sub"), true).expect("valid head");

            let broken_dir = root.path().join("unreadable-gitdir");
            fs::create_dir_all(&broken_dir).expect("create broken dir");
            fs::write(
                broken_dir.join(".git"),
                "gitdir: /nonexistent/spooky-missing-gitdir\n",
            )
            .expect("write broken gitdir");
            init_repo(&broken_dir.join("pruned-child"), true);

            let items = list_nested_repositories(&runner, CancelToken::new())
                .await
                .expect("list nested repositories");

            let rels: Vec<&str> = items
                .iter()
                .map(|item| item.relative_path.as_str())
                .collect();

            let mut expected_rels = vec![
                "commondir-repo",
                "empty-gitdir-file/inner-valid",
                "incomplete-dotgit/inner-valid",
                "invalid-head-corrupt/inner-valid",
                "invalid-head-empty/inner-valid",
                "invalid-head-nonref/inner-valid",
                "multiline-empty-gitdir/inner-valid",
                "no-space-gitdir-file/inner-valid",
                "partial-objects-only/inner-valid",
                "unreadable-gitdir",
                "valid-detached-sha1",
                "valid-detached-sha256",
                "valid-sub",
            ];

            #[cfg(unix)]
            {
                expected_rels.push("valid-symlink-head");
                expected_rels.sort_by(|left, right| natural_cmp(left, right));
            }

            assert_eq!(rels, expected_rels);

            let by_rel = |rel: &str| {
                items
                    .iter()
                    .find(|item| item.relative_path == rel)
                    .expect("expected nested repo")
            };

            assert_eq!(
                by_rel("commondir-repo").head.as_deref(),
                Some(shared_head.as_str())
            );
            assert_eq!(
                by_rel("commondir-repo").branch.as_deref(),
                Some("refs/heads/main")
            );
            assert_eq!(
                by_rel("empty-gitdir-file/inner-valid").head.as_deref(),
                Some(empty_gitdir_inner_head.as_str())
            );
            assert_eq!(
                by_rel("incomplete-dotgit/inner-valid").head.as_deref(),
                Some(incomplete_inner_head.as_str())
            );
            assert_eq!(
                by_rel("invalid-head-empty/inner-valid").head.as_deref(),
                Some(invalid_empty_inner_head.as_str())
            );
            assert_eq!(
                by_rel("invalid-head-corrupt/inner-valid").head.as_deref(),
                Some(invalid_corrupt_inner_head.as_str())
            );
            assert_eq!(
                by_rel("invalid-head-nonref/inner-valid").head.as_deref(),
                Some(invalid_nonref_inner_head.as_str())
            );
            assert_eq!(
                by_rel("multiline-empty-gitdir/inner-valid").head.as_deref(),
                Some(multiline_inner_head.as_str())
            );
            assert_eq!(
                by_rel("no-space-gitdir-file/inner-valid").head.as_deref(),
                Some(no_space_inner_head.as_str())
            );
            assert_eq!(
                by_rel("partial-objects-only/inner-valid").head.as_deref(),
                Some(partial_inner_head.as_str())
            );
            assert_eq!(by_rel("unreadable-gitdir").head, None);
            assert_eq!(by_rel("unreadable-gitdir").branch, None);
            assert_eq!(
                by_rel("valid-detached-sha1").head.as_deref(),
                Some(detached_sha1_head.as_str())
            );
            assert_eq!(by_rel("valid-detached-sha1").branch, None);
            assert_eq!(
                by_rel("valid-detached-sha256").head.as_deref(),
                Some(detached_sha256_head.as_str())
            );
            assert_eq!(by_rel("valid-detached-sha256").branch, None);

            #[cfg(unix)]
            {
                assert_eq!(
                    by_rel("valid-symlink-head").head.as_deref(),
                    Some(symlink_head_expected_head.as_str())
                );
                assert_eq!(
                    by_rel("valid-symlink-head").branch.as_deref(),
                    Some("refs/heads/main")
                );
            }

            assert_eq!(
                by_rel("valid-sub").head.as_deref(),
                Some(valid_head.as_str())
            );
            assert_eq!(
                by_rel("valid-sub").branch.as_deref(),
                Some("refs/heads/main")
            );
        });
    }

    #[test]
    fn posix_exclusion_keys_preserve_backslash_in_submodule_paths() {
        let excluded = build_exclusion_keys(
            "/srv/repo",
            true,
            false,
            false,
            &[r"deps\tool".to_owned()],
            &[],
        );

        let kept = filter_and_sort_candidates(
            vec![r"deps\tool".to_owned(), "deps/tool".to_owned()],
            &excluded,
            false,
            false,
        );

        assert_eq!(kept, vec!["deps/tool".to_owned()]);
    }

    #[test]
    fn strict_utf8_decoding_skips_invalid_remote_paths_and_metadata_bytes() {
        // 远端发现路径跳过非法 UTF-8 字节记录，同时保留合法 UTF-8 编码的真实 `U+FFFD` 路径。
        let raw_paths = b"bad\xffdir\0real\xef\xbf\xbddir\0valid/repo\0";
        let parsed = parse_remote_discovered_paths(raw_paths);

        assert_eq!(
            parsed,
            vec!["real\u{FFFD}dir".to_owned(), "valid/repo".to_owned()]
        );

        // 单仓分支输出含非法 UTF-8 字节时降级为 `None`，避免生成带替换字符的伪分支名。
        let invalid_branch_output = crate::git::GitCommandResult::new(
            vec!["symbolic-ref".to_owned()],
            b"refs/heads/bad\xffbranch\n".to_vec(),
            Vec::new(),
            Some(crate::process::ProcessTerminationStatus::Exited(0)),
            false,
        );
        assert_eq!(
            parse_optional_branch(Ok(invalid_branch_output)).expect("invalid utf8 branch degrades"),
            None
        );

        // 单仓 HEAD 输出含非法 UTF-8 字节时同样降级为 `None`。
        let invalid_head_output = crate::git::GitCommandResult::new(
            vec!["rev-parse".to_owned()],
            b"deadbeef\xff\n".to_vec(),
            Vec::new(),
            Some(crate::process::ProcessTerminationStatus::Exited(0)),
            false,
        );
        assert_eq!(
            parse_optional_head(Ok(invalid_head_output)).expect("invalid utf8 head degrades"),
            None
        );

        // `show-toplevel` 输出含非法 UTF-8 字节时明确报错。
        assert_eq!(
            parse_toplevel_output(b"/srv/bad\xffrepo\n", true, false),
            Err(NestedRepositoryError::MalformedOutput(
                "show-toplevel".to_owned()
            ))
        );

        // 核对单仓根边界校验在 Windows 逐字前缀 / 大小写、远端 POSIX、回退宿主与退出码 `128` 下的对称行为。
        let win_context = NestedMetadataContext {
            host_toplevel: r"c:/work/repo".to_owned(),
            is_remote: false,
            windows_mode: true,
            canonical_unicode: false,
        };
        let win_ok = crate::git::GitCommandResult::new(
            vec!["rev-parse".to_owned()],
            br"\\?\C:\Work\Repo\Deps\Tool".to_vec(),
            Vec::new(),
            Some(crate::process::ProcessTerminationStatus::Exited(0)),
            false,
        );
        assert_eq!(
            evaluate_nested_toplevel(Ok(win_ok), &win_context, "deps/tool")
                .expect("windows toplevel matches"),
            NestedToplevelCheck::Matched
        );

        let win_host_fallback = crate::git::GitCommandResult::new(
            vec!["rev-parse".to_owned()],
            b"C:\\Work\\Repo\r\n".to_vec(),
            Vec::new(),
            Some(crate::process::ProcessTerminationStatus::Exited(0)),
            false,
        );
        assert_eq!(
            evaluate_nested_toplevel(Ok(win_host_fallback), &win_context, "deps/tool")
                .expect("windows host fallback mismatches"),
            NestedToplevelCheck::Mismatched
        );

        let remote_context = NestedMetadataContext {
            host_toplevel: "/srv/app".to_owned(),
            is_remote: true,
            windows_mode: false,
            canonical_unicode: false,
        };
        let remote_ok = crate::git::GitCommandResult::new(
            vec!["rev-parse".to_owned()],
            b"/srv/app/deps\\tool\n".to_vec(),
            Vec::new(),
            Some(crate::process::ProcessTerminationStatus::Exited(0)),
            false,
        );
        assert_eq!(
            evaluate_nested_toplevel(Ok(remote_ok), &remote_context, r"deps\tool")
                .expect("remote posix backslash path matches"),
            NestedToplevelCheck::Matched
        );

        let remote_invalid_utf8 = crate::git::GitCommandResult::new(
            vec!["rev-parse".to_owned()],
            b"/srv/app/bad\xffdir\n".to_vec(),
            Vec::new(),
            Some(crate::process::ProcessTerminationStatus::Exited(0)),
            false,
        );
        assert_eq!(
            evaluate_nested_toplevel(Ok(remote_invalid_utf8), &remote_context, "bad\u{FFFD}dir")
                .expect("invalid utf8 toplevel mismatches"),
            NestedToplevelCheck::Mismatched
        );

        let unreadable_128 = crate::git::GitCommandResult::new(
            vec!["rev-parse".to_owned()],
            Vec::new(),
            b"fatal: not a git repository\n".to_vec(),
            Some(crate::process::ProcessTerminationStatus::Exited(128)),
            false,
        );
        assert_eq!(
            evaluate_nested_toplevel(Ok(unreadable_128), &remote_context, "unreadable-gitdir")
                .expect("exit 128 stays unreadable"),
            NestedToplevelCheck::Unreadable
        );
    }

    #[test]
    fn is_valid_head_reference_matches_git_validate_headref_boundaries() {
        let root = TempGitRepo::new();
        let head = root.path().join("probe-head");

        let valid_cases: &[&[u8]] = &[
            b"ref: refs/heads/main\n",
            b"ref:  \t refs/heads/main  \t\r\n",
            b"ref:refs/heads/main\n",
            b"0123456789abcdef0123456789abcdef01234567\n",
            b"0123456789ABCDEF0123456789abcdef01234567  \r\n",
            b"0123456789abcdef0123456789abcdef0123456789ABCDEF0123456789ABCDEF\n",
        ];

        for content in valid_cases {
            fs::write(&head, content).expect("write valid head probe");
            assert!(
                is_valid_head_reference(&head),
                "expected valid HEAD: {:?}",
                String::from_utf8_lossy(content)
            );
        }

        let invalid_cases: &[&[u8]] = &[
            b"",
            b"   \r\n",
            b"corrupt\n",
            b"ref:\n",
            b"ref:   \r\n",
            b"ref: invalid\n",
            b"ref: heads/main\n",
            b"ref: refs/heads/../main\n",
            b"ref: refs/heads/bad\x01name\n",
            b"ref: refs/heads/bad\x7fname\n",
            b"0123456789abcdef0123456789abcdef0123456\n",
            b"0123456789abcdef0123456789abcdef012345678\n",
            b"0123456789abcdef0123456789abcdef0123456g\n",
            b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n",
            b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0\n",
        ];

        for content in invalid_cases {
            fs::write(&head, content).expect("write invalid head probe");
            assert!(
                !is_valid_head_reference(&head),
                "expected invalid HEAD: {:?}",
                String::from_utf8_lossy(content)
            );
        }

        // 目录型 HEAD 必须被拒绝。
        let dir_head = root.path().join("dir-head");
        fs::create_dir(&dir_head).expect("create dir head");
        assert!(!is_valid_head_reference(&dir_head));

        // Unix 符号链接型 HEAD：未出生悬空 `refs/` 目标有效，非法前缀或含 `..` 目标无效。
        #[cfg(unix)]
        {
            let valid_sym = root.path().join("valid-sym-head");
            std::os::unix::fs::symlink("refs/heads/unborn", &valid_sym)
                .expect("symlink valid head");
            assert!(is_valid_head_reference(&valid_sym));

            let bad_prefix_sym = root.path().join("bad-prefix-sym-head");
            std::os::unix::fs::symlink("heads/main", &bad_prefix_sym)
                .expect("symlink bad prefix head");
            assert!(!is_valid_head_reference(&bad_prefix_sym));

            let dotdot_sym = root.path().join("dotdot-sym-head");
            std::os::unix::fs::symlink("refs/heads/../main", &dotdot_sym)
                .expect("symlink dotdot head");
            assert!(!is_valid_head_reference(&dotdot_sym));
        }
    }
}
