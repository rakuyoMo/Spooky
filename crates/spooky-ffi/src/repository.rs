//! 本机仓库识别、Git 版本校验与仓库概况服务的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use spooky_core::git::{GitErrorKind, GitRunner};
use spooky_core::repository::{
    self, GitVersion, LocalRepository, NestedRepository, ProbedGitProgram, RepositoryOpenError,
    RepositorySummary, RepositorySummaryCommit, RepositorySummaryError, RepositorySummaryIdentity,
};

use crate::files::FfiRepositoryFileError;
use crate::git::{FfiGitCommandResult, FfiGitExecutionError, FfiGitRunner, run_git_task};
use crate::references::{FfiReferenceError, FfiRemoteConfiguration};
use crate::runtime::FfiCancelToken;

/// Git 版本数值部分的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, uniffi::Record)]
pub struct FfiGitVersion {
    /// 主版本号。
    pub major: u32,

    /// 次版本号。
    pub minor: u32,

    /// 修订号。
    pub patch: u32,
}

impl From<GitVersion> for FfiGitVersion {
    fn from(version: GitVersion) -> Self {
        Self {
            major: version.major,
            minor: version.minor,
            patch: version.patch,
        }
    }
}

/// 探测到的本机 Git 程序版本及去前缀原文的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiProbedGitProgram {
    /// 解析出的数值版本。
    pub version: FfiGitVersion,

    /// 去掉 `git version ` 前缀并裁剪空白后的原文。
    pub version_text: String,
}

impl From<ProbedGitProgram> for FfiProbedGitProgram {
    fn from(program: ProbedGitProgram) -> Self {
        Self {
            version: program.version.into(),
            version_text: program.version_text,
        }
    }
}

/// 已验证本机工作区的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiLocalRepository {
    /// 工作区根目录的绝对路径。
    pub path: String,
}

impl From<LocalRepository> for FfiLocalRepository {
    fn from(repository: LocalRepository) -> Self {
        Self {
            path: repository.path,
        }
    }
}

/// 工作区内发现的嵌套 Git 仓库的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiNestedRepository {
    /// 相对于当前仓库工作区根目录的 POSIX 风格路径（以 `/` 分隔，无前导与尾部 `/`）。
    pub relative_path: String,

    /// 嵌套仓库在仓库所在机器上的绝对路径。
    pub path: String,

    /// 当前检出的完整对象 ID；未出生分支或不可读时为 `None`。
    pub head: Option<String>,

    /// 当前检出的完整分支引用名；分离 HEAD 或不可读时为 `None`。
    pub branch: Option<String>,
}

impl From<NestedRepository> for FfiNestedRepository {
    fn from(repository: NestedRepository) -> Self {
        Self {
            relative_path: repository.relative_path,
            path: repository.path,
            head: repository.head,
            branch: repository.branch,
        }
    }
}

impl From<FfiNestedRepository> for NestedRepository {
    fn from(repository: FfiNestedRepository) -> Self {
        Self {
            relative_path: repository.relative_path,
            path: repository.path,
            head: repository.head,
            branch: repository.branch,
        }
    }
}

/// 打开本机工作区失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiRepositoryOpenError {
    /// 本机工作区必须由本机绝对路径标识。
    RequiresLocalAbsolutePath,

    /// 显式指定的本机 Git 程序不存在或不可执行。
    GitUnavailable {
        /// 被拒绝的 Git 可执行文件路径。
        path: String,
    },

    /// Git 的版本输出无法解析。
    InvalidGitVersion {
        /// `--version` 命令的原始输出。
        result: FfiGitCommandResult,
    },

    /// 当前 Git 低于产品最低版本。
    UnsupportedGitVersion {
        /// `--version` 命令的原始输出。
        result: FfiGitCommandResult,
    },

    /// Git 没有返回合法的工作区根目录响应。
    InvalidWorktreeResponse {
        /// `rev-parse` 命令的原始输出。
        result: FfiGitCommandResult,
    },

    /// 底层 Git 命令执行或取消错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },
}

impl fmt::Display for FfiRepositoryOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequiresLocalAbsolutePath => {
                formatter.write_str("local repository requires a local absolute path")
            }

            Self::GitUnavailable { path } => {
                write!(formatter, "git executable is unavailable: {path}")
            }

            Self::InvalidGitVersion { .. } => formatter.write_str("invalid git version output"),

            Self::UnsupportedGitVersion { .. } => formatter.write_str("unsupported git version"),

            Self::InvalidWorktreeResponse { .. } => {
                formatter.write_str("invalid worktree response from git")
            }

            Self::Execution { error } => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FfiRepositoryOpenError {}

impl From<RepositoryOpenError> for FfiRepositoryOpenError {
    fn from(error: RepositoryOpenError) -> Self {
        match error {
            RepositoryOpenError::RequiresLocalAbsolutePath => Self::RequiresLocalAbsolutePath,

            RepositoryOpenError::GitUnavailable { path } => Self::GitUnavailable { path },

            RepositoryOpenError::InvalidGitVersion(result) => Self::InvalidGitVersion {
                result: result.into(),
            },

            RepositoryOpenError::UnsupportedGitVersion(result) => Self::UnsupportedGitVersion {
                result: result.into(),
            },

            RepositoryOpenError::InvalidWorktreeResponse(result) => Self::InvalidWorktreeResponse {
                result: result.into(),
            },

            RepositoryOpenError::Execution(error) => Self::Execution {
                error: error.into(),
            },
        }
    }
}

/// 仓库概况中提交人身份的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRepositorySummaryIdentity {
    /// 姓名。
    pub name: String,

    /// 邮箱。
    pub email: String,
}

impl From<RepositorySummaryIdentity> for FfiRepositorySummaryIdentity {
    fn from(identity: RepositorySummaryIdentity) -> Self {
        Self {
            name: identity.name,
            email: identity.email,
        }
    }
}

/// 仓库概况中最近一次提交摘要的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRepositorySummaryCommit {
    /// 提交标题。
    pub subject: String,

    /// 提交时间（自 `UNIX_EPOCH` 起的秒数）。
    pub timestamp_secs: i64,
}

impl From<RepositorySummaryCommit> for FfiRepositorySummaryCommit {
    fn from(commit: RepositorySummaryCommit) -> Self {
        Self {
            subject: commit.subject,
            timestamp_secs: commit.timestamp_secs,
        }
    }
}

/// 仓库管理详情区仓库概况的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRepositorySummary {
    /// 当前分支短名；分离 HEAD 时为 `None`。
    pub branch: Option<String>,

    /// HEAD 指向的最近一次提交；空仓库时为 `None`。
    pub last_commit: Option<FfiRepositorySummaryCommit>,

    /// Git 提交时实际使用的提交人；未设置时为 `None`。
    pub committer: Option<FfiRepositorySummaryIdentity>,

    /// 仓库本地配置中是否设置了 `user.name` 或 `user.email`。
    pub has_repository_identity: bool,

    /// 当前生效的 `user.signingkey`；未配置时为 `None`。
    pub signing_key: Option<String>,

    /// 仓库 `description` 文件内容；文件不存在时为 `None`。
    pub description: Option<String>,

    /// 仓库配置的远端列表，按远端名排序。
    pub remotes: Vec<FfiRemoteConfiguration>,
}

impl From<RepositorySummary> for FfiRepositorySummary {
    fn from(summary: RepositorySummary) -> Self {
        Self {
            branch: summary.branch,
            last_commit: summary.last_commit.map(Into::into),
            committer: summary.committer.map(Into::into),
            has_repository_identity: summary.has_repository_identity,
            signing_key: summary.signing_key,
            description: summary.description,
            remotes: summary.remotes.into_iter().map(Into::into).collect(),
        }
    }
}

/// 读取或改写仓库概况与描述文件失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiRepositorySummaryError {
    /// Git 输出格式不符合预期。
    MalformedOutput {
        /// 出错的读取上下文名称。
        context: String,
    },

    /// 仓库文件访问错误。
    File {
        /// 底层文件操作错误。
        error: FfiRepositoryFileError,
    },

    /// 底层 Git 命令执行或 SSH 传输错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },

    /// 远端配置读取错误。
    Reference {
        /// 底层引用操作错误。
        error: FfiReferenceError,
    },
}

impl fmt::Display for FfiRepositorySummaryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedOutput { context } => {
                write!(formatter, "malformed output while reading {context}")
            }

            Self::File { error } => error.fmt(formatter),
            Self::Execution { error } => error.fmt(formatter),
            Self::Reference { error } => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FfiRepositorySummaryError {}

impl From<RepositorySummaryError> for FfiRepositorySummaryError {
    fn from(error: RepositorySummaryError) -> Self {
        match error {
            RepositorySummaryError::MalformedOutput(context) => Self::MalformedOutput { context },

            RepositorySummaryError::File(error) => Self::File {
                error: error.into(),
            },

            RepositorySummaryError::Execution(error) => Self::Execution {
                error: error.into(),
            },

            RepositorySummaryError::Reference(error) => Self::Reference {
                error: error.into(),
            },
        }
    }
}

/// 解析 `git --version` 原始输出字节为版本数值结构；不合法时返回 `None`。
#[uniffi::export]
pub fn ffi_parse_git_version(output: Vec<u8>) -> Option<FfiGitVersion> {
    GitVersion::parse(&output).map(Into::into)
}

/// 探测指定路径的本机 Git 程序版本；不可执行或输出无效时返回 `None`。
#[uniffi::export]
pub async fn ffi_probe_git_program(
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Option<FfiProbedGitProgram> {
    let cancel = cancel_token.inner();

    spooky_core::runtime::spawn(async move {
        repository::probe_git_program(&path, cancel)
            .await
            .map(Into::into)
    })
    .await
    .unwrap_or(None)
}

/// 读取当前执行器对应的 `git --version` 裁剪文本。
#[uniffi::export]
pub async fn ffi_local_git_version(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<String, FfiGitExecutionError> {
    let cancel = cancel_token.inner();

    run_git_task(runner.inner().clone(), move |core| async move {
        repository::local_git_version(&core, cancel).await
    })
    .await
}

/// 查询指定目录对应的 `--absolute-git-dir`；输出为空时返回 `None`。
#[uniffi::export]
pub async fn ffi_absolute_git_dir(
    runner: Arc<FfiGitRunner>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiGitExecutionError> {
    let cancel = cancel_token.inner();

    run_git_task(runner.inner().clone(), move |core| async move {
        repository::absolute_git_dir(&core, &path, cancel).await
    })
    .await
}

/// 并发检查本机 Git 版本与工作区根目录，优先报告程序不可用与版本错误。
#[uniffi::export]
pub async fn ffi_open_local_repository(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiLocalRepository, FfiRepositoryOpenError> {
    let cancel = cancel_token.inner();
    let core_runner = runner.inner().clone();

    spooky_core::runtime::spawn(async move {
        repository::open_local_repository(&core_runner, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
    .unwrap_or_else(|error| {
        Err(FfiRepositoryOpenError::Execution {
            error: FfiGitExecutionError::Git {
                result: FfiGitCommandResult {
                    arguments: Vec::new(),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    termination: None,
                    is_cancelled: false,
                },
                kind: GitErrorKind::ProcessIoFailed.into(),
                diagnostic: Some(format!("repository open task failed: {error}")),
            },
        })
    })
}

/// 并发读取当前分支、最近提交、提交人身份、签名密钥、描述与远端列表。
#[uniffi::export]
pub async fn ffi_repository_summary(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiRepositorySummary, FfiRepositorySummaryError> {
    let cancel = cancel_token.inner();

    run_summary_task(runner.inner().clone(), move |core| async move {
        repository::repository_summary(&core, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 读取仓库 `description` 文件文本；文件不存在时返回 `None`。
#[uniffi::export]
pub async fn ffi_repository_description(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiRepositorySummaryError> {
    let cancel = cancel_token.inner();

    run_summary_task(runner.inner().clone(), move |core| async move {
        repository::repository_description(&core, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 改写仓库 `description` 文件内容；文件不存在时新建。
#[uniffi::export]
pub async fn ffi_set_repository_description(
    runner: Arc<FfiGitRunner>,
    text: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiRepositorySummaryError> {
    let cancel = cancel_token.inner();

    run_summary_task(runner.inner().clone(), move |core| async move {
        repository::set_repository_description(&core, &text, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度仓库概况任务并统一映射调度异常。
async fn run_summary_task<T, F, Fut>(
    runner: GitRunner,
    action: F,
) -> Result<T, FfiRepositorySummaryError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiRepositorySummaryError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(FfiRepositorySummaryError::Execution {
                error: FfiGitExecutionError::Git {
                    result: FfiGitCommandResult {
                        arguments: Vec::new(),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                        termination: None,
                        is_cancelled: false,
                    },
                    kind: GitErrorKind::ProcessIoFailed.into(),
                    diagnostic: Some(format!("repository summary task failed: {error}")),
                },
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_version_parser_and_error_conversions_work() {
        let parsed = ffi_parse_git_version(b"git version 2.41.0 (Apple Git-200)\n".to_vec())
            .expect("valid version");
        assert_eq!(
            parsed,
            FfiGitVersion {
                major: 2,
                minor: 41,
                patch: 0,
            }
        );
        assert_eq!(
            ffi_parse_git_version(b"git version 2.41.0bad".to_vec()),
            None
        );

        let unavailable = FfiRepositoryOpenError::from(RepositoryOpenError::GitUnavailable {
            path: "/missing/git".to_owned(),
        });
        assert_eq!(
            unavailable,
            FfiRepositoryOpenError::GitUnavailable {
                path: "/missing/git".to_owned(),
            }
        );

        let probed = FfiProbedGitProgram::from(ProbedGitProgram {
            version: GitVersion {
                major: 2,
                minor: 41,
                patch: 0,
            },
            version_text: "2.41.0 (Apple Git-200)".to_owned(),
        });
        assert_eq!(probed.version, parsed);
        assert_eq!(probed.version_text, "2.41.0 (Apple Git-200)");
    }
}
