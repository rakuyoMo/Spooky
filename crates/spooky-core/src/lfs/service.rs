//! 跨平台 Git LFS 可用性检测、启用、跟踪规则与对象传输服务。

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use crate::configuration::records::{config_non_empty, parse_config_records_matching};
use crate::configuration::{ConfigurationError, parse_lfs_patterns};
use crate::files::{RepositoryFileError, RepositoryFiles};
use crate::git::{
    GitCommandResult, GitExecutionError, GitExecutionOptions, GitOperationSink, GitRunner,
};
use crate::runtime::CancelToken;

/// 支持的最低 Git LFS 版本：逐字跟踪文件名的 `track --filename` 从 `2.9.0` 开始提供。
pub const MINIMUM_VERSION: [u64; 3] = [2, 9, 0];

/// 读取 LFS 过滤器配置时传入 `git config -z --get-regexp` 的键名正则。
pub const FILTER_PATTERN: &str = r"^filter\.lfs\.";

/// 仓库所在机器上 Git LFS 的可用性与启用状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LfsStatus {
    /// `git lfs version` 输出的第一行；找不到 Git LFS 时为 `None`。
    pub version: Option<String>,

    /// 仓库是否已启用 Git LFS。
    pub is_enabled: bool,
}

impl LfsStatus {
    /// Git LFS 可以执行，且版本不低于 `MINIMUM_VERSION`。
    pub fn is_supported(&self) -> bool {
        self.version.as_deref().is_some_and(is_supported_version)
    }
}

/// Git LFS 服务操作失败时的结构化错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LfsServiceError {
    /// 仓库所在机器上找不到 Git LFS、无法执行或版本低于 `MINIMUM_VERSION`。
    Unavailable(GitCommandResult),

    /// 停止跟踪之后 `.gitattributes` 里仍留着这些规则。
    PatternsRemain(Vec<String>),

    /// 仓库现状已不是执行撤销时预期的状态。
    RepositoryChanged,

    /// 结构化 Git 输出格式不符合预期，附带命令上下文。
    MalformedOutput(String),

    /// 底层 Git 命令执行或 SSH 传输层错误。
    Execution(GitExecutionError),

    /// 仓库文件访问错误。
    File(RepositoryFileError),

    /// 内部或运行时基础设施错误。
    Internal(String),
}

impl fmt::Display for LfsServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(_) => formatter.write_str("Git LFS is unavailable or unsupported"),

            Self::PatternsRemain(patterns) => {
                write!(formatter, "LFS patterns remain: {}", patterns.join(", "))
            }

            Self::RepositoryChanged => formatter.write_str("repository changed since action"),

            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output ({context})")
            }

            Self::Execution(err) => err.fmt(formatter),

            Self::File(err) => err.fmt(formatter),

            Self::Internal(diagnostic) => formatter.write_str(diagnostic),
        }
    }
}

impl std::error::Error for LfsServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Execution(err) => Some(err),
            Self::File(err) => Some(err),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for LfsServiceError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<RepositoryFileError> for LfsServiceError {
    fn from(error: RepositoryFileError) -> Self {
        Self::File(error)
    }
}

impl From<ConfigurationError> for LfsServiceError {
    fn from(error: ConfigurationError) -> Self {
        match error {
            ConfigurationError::MalformedOutput { context } => Self::MalformedOutput(context),
            ConfigurationError::Execution(err) => Self::Execution(err),
            ConfigurationError::File(err) => Self::File(err),
        }
    }
}

/// 判断 `git lfs version` 输出的第一行是否为不低于 `MINIMUM_VERSION` 的受支持版本。
pub fn is_supported_version(version: &str) -> bool {
    let Some(after_prefix) = version.strip_prefix("git-lfs/") else {
        return false;
    };

    let version_token = after_prefix.split(char::is_whitespace).next().unwrap_or("");

    // 每段只取开头的 ASCII 数字，`3.5.0-rc1` 这类预发布版本按 `3.5.0` 比较。
    let mut components = Vec::new();

    for segment in version_token.split('.') {
        let digit_end = segment
            .bytes()
            .position(|byte| !byte.is_ascii_digit())
            .unwrap_or(segment.len());

        let Ok(number) = segment[..digit_end].parse::<u64>() else {
            return false;
        };

        components.push(number);
    }

    if components.len() < 3 {
        return false;
    }

    components.as_slice() >= MINIMUM_VERSION.as_slice()
}

/// 按 `['\r', '\n']` 提取第一条非空行并裁去首尾空白；无有效内容时返回 `None`。
pub fn first_line(data: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(data);

    text.split(['\r', '\n'])
        .find(|line| !line.is_empty())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
}

/// 并发读取 Git LFS 版本与仓库启用状态；找不到 Git LFS 不算失败。
pub async fn status(runner: &GitRunner, cancel: CancelToken) -> Result<LfsStatus, LfsServiceError> {
    let (version_result, enabled) =
        tokio::try_join!(version(runner, cancel.clone()), is_enabled(runner, cancel))?;

    let version_line = if version_result.exit_code() == Some(0) {
        first_line(&version_result.stdout)
    } else {
        None
    };

    Ok(LfsStatus {
        version: version_line,
        is_enabled: enabled,
    })
}

/// 判断仓库是否启用了 Git LFS：生效配置包含非空 clean / smudge 过滤器，且 `pre-push` 钩子调用 `git lfs pre-push`。
pub async fn is_enabled(runner: &GitRunner, cancel: CancelToken) -> Result<bool, LfsServiceError> {
    let config_args = vec![
        "config".to_owned(),
        "-z".to_owned(),
        "--get-regexp".to_owned(),
        FILTER_PATTERN.to_owned(),
    ];

    let config_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let hook_args = vec![
        "rev-parse".to_owned(),
        "--path-format=absolute".to_owned(),
        "--git-path".to_owned(),
        "hooks/pre-push".to_owned(),
    ];

    let (filter_result, located) = tokio::try_join!(
        runner.execute(&config_args, None, &config_options, None, cancel.clone()),
        runner.run(&hook_args, None, cancel.clone())
    )?;

    let filters = parse_config_records_matching(
        &filter_result.stdout,
        |key| key.starts_with("filter.lfs."),
        "lfs filters",
    )?;

    if config_non_empty(filters.get("filter.lfs.clean")).is_none()
        || config_non_empty(filters.get("filter.lfs.smudge")).is_none()
    {
        return Ok(false);
    }

    let path = String::from_utf8_lossy(&located)
        .trim_end_matches(['\r', '\n'])
        .to_owned();

    if path.is_empty() {
        return Ok(false);
    }

    let entries = RepositoryFiles::new(runner.clone())
        .read(std::slice::from_ref(&path), cancel)
        .await?;

    let has_hook = entries
        .into_iter()
        .find(|(entry_path, _)| entry_path == &path)
        .is_some_and(|(_, data)| String::from_utf8_lossy(&data).contains("git lfs pre-push"));

    Ok(has_hook)
}

/// 在仓库本地启用 Git LFS：登记过滤器并安装本地钩子，不修改全局配置。
pub async fn install(runner: &GitRunner, cancel: CancelToken) -> Result<(), LfsServiceError> {
    let args = vec!["lfs".to_owned(), "install".to_owned(), "--local".to_owned()];

    run_lfs(runner, &args, None, cancel).await
}

/// 判断仓库本地配置文件中是否已登记 LFS 过滤器；全局配置中的不算。
pub async fn is_installed_locally(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<bool, LfsServiceError> {
    let args = vec![
        "config".to_owned(),
        "-z".to_owned(),
        "--local".to_owned(),
        "--get-regexp".to_owned(),
        FILTER_PATTERN.to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner.execute(&args, None, &options, None, cancel).await?;
    Ok(result.exit_code() == Some(0) && !result.stdout.is_empty())
}

/// 在写事务内撤销本地 Git LFS 安装；若本地未登记过滤器则报 `RepositoryChanged`。
pub async fn undo_install(runner: &GitRunner, cancel: CancelToken) -> Result<(), LfsServiceError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let installed = match is_installed_locally(&scoped, cancel.clone()).await {
                Ok(flag) => flag,
                Err(err) => return Ok(Err(err)),
            };

            if !installed {
                return Ok(Err(LfsServiceError::RepositoryChanged));
            }

            let args = vec![
                "lfs".to_owned(),
                "uninstall".to_owned(),
                "--local".to_owned(),
            ];

            Ok(run_lfs(&scoped, &args, None, cancel).await)
        })
        .await?
}

/// 按当前版本的 Git LFS 更新仓库中的 LFS 钩子。
pub async fn update(runner: &GitRunner, cancel: CancelToken) -> Result<(), LfsServiceError> {
    let args = vec!["lfs".to_owned(), "update".to_owned()];

    run_lfs(runner, &args, None, cancel).await
}

/// 把路径模式写进仓库根目录的 `.gitattributes`，不自动暂存修改。
pub async fn track(
    runner: &GitRunner,
    patterns: &[String],
    cancel: CancelToken,
) -> Result<(), LfsServiceError> {
    let mut args = vec!["lfs".to_owned(), "track".to_owned(), "--".to_owned()];
    args.extend(patterns.iter().cloned());

    run_lfs(runner, &args, None, cancel).await
}

/// 按字面文件名把指定文件加入 LFS 跟踪，路径中的通配符会按字面值写入 `.gitattributes`。
pub async fn track_files(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<(), LfsServiceError> {
    let mut args = vec![
        "lfs".to_owned(),
        "track".to_owned(),
        "--filename".to_owned(),
        "--".to_owned(),
    ];
    args.extend(paths.iter().cloned());

    run_lfs(runner, &args, None, cancel).await
}

/// 从 `.gitattributes` 移除指定路径模式，并在执行后回读核对是否有模式残留。
pub async fn untrack(
    runner: &GitRunner,
    patterns: &[String],
    cancel: CancelToken,
) -> Result<(), LfsServiceError> {
    let mut args = vec!["lfs".to_owned(), "untrack".to_owned(), "--".to_owned()];
    args.extend(patterns.iter().cloned());

    run_lfs(runner, &args, None, cancel.clone()).await?;

    let is_remote = runner.location().host().is_some();
    let path = join_repository_root_file(runner.location().path(), ".gitattributes", is_remote);

    let files = RepositoryFiles::new(runner.clone())
        .read(std::slice::from_ref(&path), cancel)
        .await?;

    let content = files
        .into_iter()
        .find(|(entry_path, _)| entry_path == &path)
        .map(|(_, data)| data);

    let tracked = parse_lfs_patterns(content.as_deref());

    let remaining: Vec<String> = patterns
        .iter()
        .filter(|pattern| tracked.contains(pattern))
        .cloned()
        .collect();

    if !remaining.is_empty() {
        return Err(LfsServiceError::PatternsRemain(remaining));
    }

    Ok(())
}

/// 从指定远端下载当前检出需要的 LFS 对象，不改动工作区。
pub async fn fetch(
    runner: &GitRunner,
    remote: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), LfsServiceError> {
    let args = vec![
        "lfs".to_owned(),
        "fetch".to_owned(),
        "--".to_owned(),
        remote.to_owned(),
    ];

    run_lfs(runner, &args, sink, cancel).await
}

/// 从指定远端下载当前检出需要的 LFS 对象，并把工作区里的指针文件替换为实际内容。
pub async fn pull(
    runner: &GitRunner,
    remote: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), LfsServiceError> {
    let args = vec![
        "lfs".to_owned(),
        "pull".to_owned(),
        "--".to_owned(),
        remote.to_owned(),
    ];

    run_lfs(runner, &args, sink, cancel).await
}

/// 把全部本地分支与标签引用的、远端尚未拥有的 LFS 对象推送到远端。
pub async fn push(
    runner: &GitRunner,
    remote: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), LfsServiceError> {
    let args = vec![
        "lfs".to_owned(),
        "push".to_owned(),
        "--all".to_owned(),
        "--".to_owned(),
        remote.to_owned(),
    ];

    run_lfs(runner, &args, sink, cancel).await
}

/// 先校验 Git LFS 可执行且满足最低版本要求，再执行具体 LFS 命令。
async fn run_lfs(
    runner: &GitRunner,
    arguments: &[String],
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), LfsServiceError> {
    let version_result = version(runner, cancel.clone()).await?;

    let supported = version_result.exit_code() == Some(0)
        && first_line(&version_result.stdout)
            .as_deref()
            .is_some_and(is_supported_version);

    if !supported {
        return Err(LfsServiceError::Unavailable(version_result));
    }

    runner
        .execute(
            arguments,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    Ok(())
}

/// 读取 `git lfs version` 原始输出；找不到 Git LFS 时 Git 以退出码 1 返回。
async fn version(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<GitCommandResult, LfsServiceError> {
    let args = vec!["lfs".to_owned(), "version".to_owned()];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    Ok(runner.execute(&args, None, &options, None, cancel).await?)
}

/// 拼接仓库工作区根目录下的单层文件名（远端固定用 `/` 分隔，本机走平台路径拼接）。
fn join_repository_root_file(base: &str, filename: &str, is_remote: bool) -> String {
    if is_remote {
        if base.ends_with('/') || base.is_empty() {
            format!("{base}{filename}")
        } else {
            format!("{base}/{filename}")
        }
    } else {
        Path::new(base)
            .join(filename)
            .to_string_lossy()
            .into_owned()
    }
}
