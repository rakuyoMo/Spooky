//! 本机工作区识别、Git 最低版本要求解析与并发打开校验。

use std::fmt;

#[cfg(windows)]
use std::path::Path;

use crate::git::{
    GitCommandResult, GitError, GitErrorKind, GitExecutionError, GitExecutionOptions, GitRunner,
};
use crate::process::{
    DEFAULT_CANCELLATION_GRACE_MS, DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, EnvOverride,
    LocalProcessRequest, OutputMode, ProcessEnvironment, ProcessFailureKind, ProcessStdin,
    ProcessTerminationStatus, execute_local_process,
};
use crate::runtime::CancelToken;

/// 探测到的本机 Git 程序版本及去前缀的原文输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbedGitProgram {
    /// 解析出的数值版本。
    pub version: GitVersion,

    /// 去掉 `git version ` 前缀并裁剪空白后的原文。
    pub version_text: String,
}

/// Git 版本的数值部分，兼容 Apple Git 与 Git for Windows 的附加版本说明。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GitVersion {
    /// 主版本号。
    pub major: u32,

    /// 次版本号。
    pub minor: u32,

    /// 修订号。
    pub patch: u32,
}

impl GitVersion {
    /// Spooky 1.0.0 所需的最低 Git 版本（2.41.0）。
    pub const MINIMUM: Self = Self {
        major: 2,
        minor: 41,
        patch: 0,
    };

    /// 从 `git --version` 输出中手写解析 `^git version ([0-9]+)\.([0-9]+)\.([0-9]+)(?:[ .-]|$)`。
    pub fn parse(output: &[u8]) -> Option<Self> {
        let text = String::from_utf8_lossy(output);
        let trimmed = text.trim();
        let rest = trimmed.strip_prefix("git version ")?;

        let (major, after_major) = parse_decimal_component(rest)?;
        let after_first_dot = after_major.strip_prefix('.')?;

        let (minor, after_minor) = parse_decimal_component(after_first_dot)?;
        let after_second_dot = after_minor.strip_prefix('.')?;

        let (patch, tail) = parse_decimal_component(after_second_dot)?;

        // 修订号之后只能结束，或紧跟空格、点号或连字符，拒绝 `2.41.0bad` 这类非法后缀。
        let valid_tail = tail.is_empty() || tail.starts_with([' ', '.', '-']);

        if !valid_tail {
            return None;
        }

        Some(Self {
            major,
            minor,
            patch,
        })
    }

    /// 解析 `git --version` 输出并附带去掉 `git version ` 前缀的版本原文。
    pub fn parse_with_text(output: &[u8]) -> Option<ProbedGitProgram> {
        let version = Self::parse(output)?;
        let text = String::from_utf8_lossy(output)
            .trim()
            .replacen("git version ", "", 1);

        Some(ProbedGitProgram {
            version,
            version_text: text,
        })
    }
}

/// 已验证的本机工作区，使用 Git 返回的工作区根路径作为窗口复用标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalRepository {
    /// 工作区根目录的绝对路径。
    pub path: String,
}

/// 打开本机工作区时的校验与执行错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryOpenError {
    /// 本机工作区必须由本机绝对路径标识，远端执行器或相对路径均不接受。
    RequiresLocalAbsolutePath,

    /// 显式指定的本机 Git 程序不存在或不可执行。
    GitUnavailable {
        /// 被拒绝的 Git 可执行文件路径。
        path: String,
    },

    /// Git 的 `--version` 输出无法按规范解析。
    InvalidGitVersion(GitCommandResult),

    /// 当前 Git 低于产品最低版本 `2.41.0`，保留版本命令的原始输出。
    UnsupportedGitVersion(GitCommandResult),

    /// Git 没有返回合法的工作区根目录响应。
    InvalidWorktreeResponse(GitCommandResult),

    /// 底层 Git 命令执行或取消错误。
    Execution(GitExecutionError),
}

impl fmt::Display for RepositoryOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequiresLocalAbsolutePath => {
                formatter.write_str("local repository requires a local absolute path")
            }

            Self::GitUnavailable { path } => {
                write!(formatter, "git executable is unavailable: {path}")
            }

            Self::InvalidGitVersion(_) => formatter.write_str("invalid git version output"),

            Self::UnsupportedGitVersion(_) => formatter.write_str("unsupported git version"),

            Self::InvalidWorktreeResponse(_) => {
                formatter.write_str("invalid worktree response from git")
            }

            Self::Execution(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for RepositoryOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Execution(error) => Some(error),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for RepositoryOpenError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

/// 并发检查本机 Git 版本与工作区根目录，优先报告程序不可用与版本错误。
pub async fn open_local_repository(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<LocalRepository, RepositoryOpenError> {
    if runner.is_remote() {
        return Err(RepositoryOpenError::RequiresLocalAbsolutePath);
    }

    let settings = runner.effective_local_settings();

    // 若调用方显式指定了路径，先确认程序存在且可执行，避免被无效仓库路径或笼统启动错误掩盖。
    if !settings.git_executable.is_empty()
        && is_explicit_executable_path(&settings.git_executable)
        && !is_executable_file(&settings.git_executable)
    {
        return Err(RepositoryOpenError::GitUnavailable {
            path: settings.git_executable,
        });
    }

    let version_cancel = CancelToken::new();
    let resolve_cancel = CancelToken::new();
    let mut parent_cancelled = cancel.is_cancelled();

    if parent_cancelled {
        version_cancel.cancel();
        resolve_cancel.cancel();
    }

    // 分别派生到独立 Tokio 任务，使两个子进程的 `fork + execve` 能在多线程运行时上真正并行。
    let version_runner = runner.clone();
    let version_task_cancel = version_cancel.clone();
    let mut version_handle =
        tokio::spawn(async move { version_result(&version_runner, version_task_cancel).await });

    let resolve_runner = runner.clone();
    let resolve_task_cancel = resolve_cancel.clone();
    let mut resolve_handle = tokio::spawn(async move {
        resolve_local_repository(&resolve_runner, resolve_task_cancel).await
    });

    let mut version_outcome: Option<Result<GitCommandResult, RepositoryOpenError>> = None;

    // 先等待版本检查结束；期间将外部取消信号同步透传给两个并发任务。
    while version_outcome.is_none() {
        tokio::select! {
            joined = &mut version_handle => {
                version_outcome = Some(unwrap_open_join(joined));
            }

            _ = cancel.cancelled(), if !parent_cancelled => {
                parent_cancelled = true;
                version_cancel.cancel();
                resolve_cancel.cancel();
            }
        }
    }

    let version_check = validate_git_version(version_outcome.expect("version task completed"));

    // 版本检查失败时立即取消并等待根目录解析彻底退出，防止遗留后台任务或孤儿子进程。
    if let Err(version_error) = version_check {
        resolve_cancel.cancel();
        let _ = resolve_handle.await;
        return Err(version_error);
    }

    let mut resolve_outcome: Option<Result<LocalRepository, RepositoryOpenError>> = None;

    while resolve_outcome.is_none() {
        tokio::select! {
            joined = &mut resolve_handle => {
                resolve_outcome = Some(unwrap_open_join(joined));
            }

            _ = cancel.cancelled(), if !parent_cancelled => {
                parent_cancelled = true;
                resolve_cancel.cancel();
            }
        }
    }

    resolve_outcome.expect("resolve task completed")
}

/// 运行指定路径的 `<path> --version` 探测本机 Git 程序；不可执行或输出无效时返回 `None`。
pub async fn probe_git_program(path: &str, cancel: CancelToken) -> Option<ProbedGitProgram> {
    if !is_executable_file(path) {
        return None;
    }

    let request = LocalProcessRequest {
        executable: path.to_owned(),
        arguments: vec!["--version".to_owned()],
        working_directory: None,
        environment: ProcessEnvironment {
            inherit_current: true,
            overrides: vec![
                EnvOverride {
                    key: "LANG".to_owned(),
                    value: Some("en_US.UTF-8".to_owned()),
                },
                EnvOverride {
                    key: "LC_ALL".to_owned(),
                    value: Some("en_US.UTF-8".to_owned()),
                },
            ],
        },
        stdin: ProcessStdin::None,
        output_mode: OutputMode::Buffered,
        stdout_limit: DEFAULT_STDOUT_LIMIT,
        stderr_limit: DEFAULT_STDERR_LIMIT,
        cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
    };

    let result = execute_local_process(request, cancel, None).await;

    if result.is_cancelled
        || result.failure_kind != ProcessFailureKind::None
        || result.termination != Some(ProcessTerminationStatus::Exited(0))
    {
        return None;
    }

    GitVersion::parse_with_text(&result.stdout)
}

/// 读取当前 `GitRunner` 对应的 `git --version` 裁剪文本。
pub async fn local_git_version(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<String, GitExecutionError> {
    let args = vec!["--version".to_owned()];
    let output = runner.run(&args, None, cancel).await?;

    Ok(String::from_utf8_lossy(&output).trim().to_owned())
}

/// 查询指定目录对应的 `--absolute-git-dir`；输出为空时返回 `None`。
pub async fn absolute_git_dir(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<Option<String>, GitExecutionError> {
    let args = vec![
        "-C".to_owned(),
        path.to_owned(),
        "rev-parse".to_owned(),
        "--absolute-git-dir".to_owned(),
    ];

    let output = runner.run(&args, None, cancel).await?;
    let text = String::from_utf8_lossy(&output);
    let trimmed = text.trim_matches(['\r', '\n']);

    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

/// 校验路径是否为本机绝对路径（Unix 以 `'/'` 开头，Windows 为盘符根或 UNC 根）。
pub fn is_local_absolute_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }

    #[cfg(windows)]
    {
        Path::new(path).is_absolute()
    }

    #[cfg(not(windows))]
    {
        path.starts_with('/')
    }
}

/// 在必然存在的根目录上执行 `git --version`，避免失效仓库路径掩盖版本问题。
async fn version_result(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<GitCommandResult, RepositoryOpenError> {
    let root_runner = runner.for_local_path(version_check_directory());
    let args = vec!["--version".to_owned()];

    let result = root_runner
        .execute(&args, None, &GitExecutionOptions::default(), None, cancel)
        .await?;

    Ok(result)
}

/// 查询并严格校验本机工作区根目录，统一子目录与符号链接对应的仓库路径。
async fn resolve_local_repository(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<LocalRepository, RepositoryOpenError> {
    if runner.is_remote() || !is_local_absolute_path(runner.location().path()) {
        return Err(RepositoryOpenError::RequiresLocalAbsolutePath);
    }

    let args = vec![
        "rev-parse".to_owned(),
        "--is-inside-work-tree".to_owned(),
        "--show-toplevel".to_owned(),
    ];

    let result = runner
        .execute(&args, None, &GitExecutionOptions::default(), None, cancel)
        .await?;

    let Some(root) = parse_worktree_toplevel(&result.stdout) else {
        return Err(RepositoryOpenError::InvalidWorktreeResponse(result));
    };

    Ok(LocalRepository { path: root })
}

/// 校验 `--version` 返回结果是否成功且不低于 `GitVersion::MINIMUM`。
fn validate_git_version(
    outcome: Result<GitCommandResult, RepositoryOpenError>,
) -> Result<(), RepositoryOpenError> {
    let version = outcome?;

    let Some(parsed) = GitVersion::parse(&version.stdout) else {
        return Err(RepositoryOpenError::InvalidGitVersion(version));
    };

    if parsed < GitVersion::MINIMUM {
        return Err(RepositoryOpenError::UnsupportedGitVersion(version));
    }

    Ok(())
}

/// 解析 `rev-parse --is-inside-work-tree --show-toplevel` 输出，保留目录名中的空格、引号与内嵌换行。
fn parse_worktree_toplevel(stdout: &[u8]) -> Option<String> {
    let response = std::str::from_utf8(stdout).ok()?;
    let after_header = strip_worktree_header(response)?;
    let root = strip_trailing_protocol_newline(after_header)?;

    if !is_local_absolute_path(root) {
        return None;
    }

    Some(root.to_owned())
}

/// 剥离 `true\n` 协议头（Windows 兼容 `true\r\n`）。
fn strip_worktree_header(response: &str) -> Option<&str> {
    #[cfg(windows)]
    {
        response
            .strip_prefix("true\r\n")
            .or_else(|| response.strip_prefix("true\n"))
    }

    #[cfg(not(windows))]
    {
        response.strip_prefix("true\n")
    }
}

/// 剥离末尾单个协议换行（Windows 若末尾为 `\r\n` 则整体剥离），保留路径内嵌换行。
fn strip_trailing_protocol_newline(text: &str) -> Option<&str> {
    if !text.ends_with('\n') {
        return None;
    }

    #[cfg(windows)]
    {
        Some(
            text.strip_suffix("\r\n")
                .or_else(|| text.strip_suffix('\n'))
                .expect("checked trailing newline"),
        )
    }

    #[cfg(not(windows))]
    {
        text.strip_suffix('\n')
    }
}

/// 解析无符号十进制整数前缀并返回剩余字符串切片。
fn parse_decimal_component(input: &str) -> Option<(u32, &str)> {
    let digit_len = input.bytes().take_while(u8::is_ascii_digit).count();

    if digit_len == 0 {
        return None;
    }

    let value = input[..digit_len].parse::<u32>().ok()?;
    Some((value, &input[digit_len..]))
}

/// 返回本机必然存在的版本检查工作目录。
fn version_check_directory() -> String {
    #[cfg(windows)]
    {
        std::env::temp_dir().to_string_lossy().into_owned()
    }

    #[cfg(not(windows))]
    {
        "/".to_owned()
    }
}

/// 判断配置的程序名是否包含显式路径，而非交由 `PATH` 解析的裸命令名。
fn is_explicit_executable_path(program: &str) -> bool {
    #[cfg(windows)]
    {
        let bytes = program.as_bytes();
        let has_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        program.contains('/') || program.contains('\\') || has_drive
    }

    #[cfg(not(windows))]
    {
        program.contains('/')
    }
}

/// Unix 下校验普通文件且具备当前用户可执行权限。
#[cfg(unix)]
fn is_executable_file(path: &str) -> bool {
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }

    let Ok(c_path) = std::ffi::CString::new(path) else {
        return false;
    };

    // SAFETY: `c_path` 以 NUL 结尾且仅在本调用期间以只读指针传给 POSIX `access`。
    unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

/// Windows 下显式路径校验普通文件是否存在。
#[cfg(windows)]
fn is_executable_file(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// 解包并发打开子任务的 `JoinHandle` 结果，将任务异常退出映射为进程 I/O 错误。
fn unwrap_open_join<T>(
    joined: Result<Result<T, RepositoryOpenError>, tokio::task::JoinError>,
) -> Result<T, RepositoryOpenError> {
    match joined {
        Ok(result) => result,

        Err(error) => Err(RepositoryOpenError::Execution(GitExecutionError::Git(
            GitError {
                result: GitCommandResult::new(Vec::new(), Vec::new(), Vec::new(), None, false),
                kind: GitErrorKind::ProcessIoFailed,
                diagnostic: Some(format!("repository open task failed: {error}")),
            },
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_git_version_accepts_vendor_suffixes_and_rejects_malformed() {
        assert_eq!(
            GitVersion::parse(b"git version 2.41.0\n"),
            Some(GitVersion {
                major: 2,
                minor: 41,
                patch: 0,
            })
        );
        assert_eq!(
            GitVersion::parse(b"  git version 2.41.0 (Apple Git-200)\n"),
            Some(GitVersion {
                major: 2,
                minor: 41,
                patch: 0,
            })
        );
        assert_eq!(
            GitVersion::parse(b"git version 2.47.1.windows.1\r\n"),
            Some(GitVersion {
                major: 2,
                minor: 47,
                patch: 1,
            })
        );
        assert_eq!(
            GitVersion::parse(b"git version 2.41.0-rc1"),
            Some(GitVersion {
                major: 2,
                minor: 41,
                patch: 0,
            })
        );

        assert_eq!(GitVersion::parse(b"git version 2.41.0bad"), None);
        assert_eq!(GitVersion::parse(b"2.99.0"), None);
        assert_eq!(GitVersion::parse(b"git version 2.41"), None);

        assert!(
            GitVersion {
                major: 2,
                minor: 9,
                patch: 0,
            } < GitVersion::MINIMUM
        );
        assert!(
            GitVersion {
                major: 2,
                minor: 41,
                patch: 0,
            } >= GitVersion::MINIMUM
        );
    }

    #[test]
    fn parse_worktree_toplevel_preserves_embedded_characters_and_rejects_invalid() {
        #[cfg(unix)]
        assert_eq!(
            parse_worktree_toplevel(b"true\n/tmp/my \"repo\"\nwith\nnewline\n"),
            Some("/tmp/my \"repo\"\nwith\nnewline".to_owned())
        );

        #[cfg(windows)]
        assert_eq!(
            parse_worktree_toplevel(b"true\r\nC:\\tmp\\my \"repo\"\nwith\nnewline\r\n"),
            Some("C:\\tmp\\my \"repo\"\nwith\nnewline".to_owned())
        );

        assert_eq!(parse_worktree_toplevel(b"false\n/tmp/repo\n"), None);
        assert_eq!(parse_worktree_toplevel(b"true\nrelative/path\n"), None);
        assert_eq!(parse_worktree_toplevel(b"true\n/tmp/repo"), None);
        assert_eq!(parse_worktree_toplevel(b"true\n/tmp/\xff\n"), None);
    }

    #[test]
    fn parse_with_text_strips_single_prefix_and_trims() {
        let probed = GitVersion::parse_with_text(b"  git version 2.50.1 (Apple Git-155)\n")
            .expect("valid version");

        assert_eq!(
            probed,
            ProbedGitProgram {
                version: GitVersion {
                    major: 2,
                    minor: 50,
                    patch: 1,
                },
                version_text: "2.50.1 (Apple Git-155)".to_owned(),
            }
        );

        assert_eq!(GitVersion::parse_with_text(b"not git"), None);
    }

    #[test]
    fn probe_git_program_local_git_version_and_absolute_git_dir_work() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current_thread runtime");

        runtime.block_on(async {
            let repo = crate::git::test_support::TempGitRepo::new();
            let missing = repo.path().join("missing-git");

            assert_eq!(
                probe_git_program(&missing.to_string_lossy(), CancelToken::new()).await,
                None
            );

            let probed = probe_git_program(repo.git_executable(), CancelToken::new())
                .await
                .expect("probe real git");
            assert!(probed.version >= GitVersion::MINIMUM);
            assert!(!probed.version_text.is_empty());

            let runner = repo.runner();
            let version_str = local_git_version(&runner, CancelToken::new())
                .await
                .expect("local git version");
            assert!(version_str.starts_with("git version "));

            let sub = repo.path().join("sub");
            std::fs::create_dir_all(&sub).expect("create sub");

            let git_dir = absolute_git_dir(&runner, &sub.to_string_lossy(), CancelToken::new())
                .await
                .expect("absolute git dir")
                .expect("non-empty git dir");

            assert_eq!(
                std::path::Path::new(&git_dir),
                repo.path().join(".git").as_path()
            );
        });
    }
}
