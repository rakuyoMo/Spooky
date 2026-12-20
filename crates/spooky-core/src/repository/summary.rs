//! 仓库管理详情区的仓库概况并发读取、描述文件读写与解析服务。

use std::fmt;

use crate::files::{RepositoryFileError, RepositoryFiles};
use crate::git::{
    GitCommandResult, GitError, GitErrorKind, GitExecutionError, GitExecutionOptions, GitRunner,
};
use crate::references::ReferenceError;
use crate::references::remotes::{self, RemoteConfiguration};
use crate::runtime::CancelToken;
use crate::ssh::SshError;

use super::local::is_local_absolute_path;

/// 仓库概况里的提交人身份：姓名与邮箱。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositorySummaryIdentity {
    /// 姓名。
    pub name: String,

    /// 邮箱，不含尖括号。
    pub email: String,
}

/// 仓库概况里的最近一次提交摘要：标题与 Unix 提交时间戳（秒）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositorySummaryCommit {
    /// 提交标题。
    pub subject: String,

    /// 提交时间（自 `UNIX_EPOCH` 起的秒数）。
    pub timestamp_secs: i64,
}

/// 仓库管理详情区展示的仓库概况信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositorySummary {
    /// 当前分支短名；分离 HEAD 时为 `None`，未出生分支同样保留名字。
    pub branch: Option<String>,

    /// HEAD 指向的提交摘要；仓库尚无提交时为 `None`。
    pub last_commit: Option<RepositorySummaryCommit>,

    /// Git 提交时实际使用的提交人；身份无法确定时为 `None`。
    pub committer: Option<RepositorySummaryIdentity>,

    /// 仓库本地配置里是否显式写了 `user.name` 或 `user.email`。
    pub has_repository_identity: bool,

    /// 当前生效的 `user.signingkey`；未配置时为 `None`。
    pub signing_key: Option<String>,

    /// 仓库 `description` 文件内容；文件不存在时为 `None`。
    pub description: Option<String>,

    /// 仓库的远端配置列表，按远端名排序。
    pub remotes: Vec<RemoteConfiguration>,
}

/// 读取或改写仓库概况与描述文件时返回的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositorySummaryError {
    /// Git 输出不符合预期格式，附带出错的读取上下文。
    MalformedOutput(String),

    /// 仓库 `description` 文件读写错误。
    File(RepositoryFileError),

    /// 底层 Git 命令执行或 SSH 传输错误。
    Execution(GitExecutionError),

    /// 远端配置读取错误。
    Reference(ReferenceError),
}

impl fmt::Display for RepositorySummaryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedOutput(context) => {
                write!(formatter, "malformed output while reading {context}")
            }

            Self::File(error) => error.fmt(formatter),
            Self::Execution(error) => error.fmt(formatter),
            Self::Reference(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for RepositorySummaryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::MalformedOutput(_) => None,
            Self::File(error) => Some(error),
            Self::Execution(error) => Some(error),
            Self::Reference(error) => Some(error),
        }
    }
}

impl From<RepositoryFileError> for RepositorySummaryError {
    fn from(error: RepositoryFileError) -> Self {
        Self::File(error)
    }
}

impl From<GitExecutionError> for RepositorySummaryError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<GitError> for RepositorySummaryError {
    fn from(error: GitError) -> Self {
        Self::Execution(GitExecutionError::Git(error))
    }
}

impl From<SshError> for RepositorySummaryError {
    fn from(error: SshError) -> Self {
        Self::Execution(GitExecutionError::Ssh(error))
    }
}

impl From<ReferenceError> for RepositorySummaryError {
    fn from(error: ReferenceError) -> Self {
        Self::Reference(error)
    }
}

/// 并发执行 7 项相互独立的读取，汇总生成仓库概况。
pub async fn repository_summary(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<RepositorySummary, RepositorySummaryError> {
    let child_cancel = CancelToken::new();
    let mut parent_cancelled = cancel.is_cancelled();

    if parent_cancelled {
        child_cancel.cancel();
    }

    // 分别派生 7 个独立读取任务到 Tokio 运行时，让多进程 `spawn` 真正并行。
    let branch_runner = runner.clone();
    let branch_cancel = child_cancel.clone();
    let mut branch_handle = tokio::spawn(async move {
        let args = vec!["branch".to_owned(), "--show-current".to_owned()];

        branch_runner
            .run(&args, None, branch_cancel)
            .await
            .map_err(RepositorySummaryError::from)
    });

    let commit_runner = runner.clone();
    let commit_cancel = child_cancel.clone();
    let mut commit_handle = tokio::spawn(async move {
        // 未出生分支上 HEAD 无法解析，`--ignore-missing` 使 log 输出为空而非报错。
        let args = vec![
            "log".to_owned(),
            "-1".to_owned(),
            "-z".to_owned(),
            "--format=%s%x00%ct".to_owned(),
            "--ignore-missing".to_owned(),
            "HEAD".to_owned(),
            "--".to_owned(),
        ];

        commit_runner
            .run(&args, None, commit_cancel)
            .await
            .map_err(RepositorySummaryError::from)
    });

    let committer_runner = runner.clone();
    let committer_cancel = child_cancel.clone();
    let mut committer_handle = tokio::spawn(async move {
        let args = vec!["var".to_owned(), "GIT_COMMITTER_IDENT".to_owned()];
        let options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 128],
            ..GitExecutionOptions::default()
        };

        committer_runner
            .execute(&args, None, &options, None, committer_cancel)
            .await
            .map_err(RepositorySummaryError::from)
    });

    let local_runner = runner.clone();
    let local_cancel = child_cancel.clone();
    let mut local_handle = tokio::spawn(async move {
        let args = vec![
            "config".to_owned(),
            "-z".to_owned(),
            "--local".to_owned(),
            "--get-regexp".to_owned(),
            r"^user\.(name|email)$".to_owned(),
        ];
        let options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 1],
            ..GitExecutionOptions::default()
        };

        local_runner
            .execute(&args, None, &options, None, local_cancel)
            .await
            .map_err(RepositorySummaryError::from)
    });

    let signing_key_runner = runner.clone();
    let signing_key_cancel = child_cancel.clone();
    let mut signing_key_handle = tokio::spawn(async move {
        let args = vec![
            "config".to_owned(),
            "-z".to_owned(),
            "--get".to_owned(),
            "user.signingkey".to_owned(),
        ];
        let options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 1],
            ..GitExecutionOptions::default()
        };

        signing_key_runner
            .execute(&args, None, &options, None, signing_key_cancel)
            .await
            .map_err(RepositorySummaryError::from)
    });

    let description_runner = runner.clone();
    let description_cancel = child_cancel.clone();
    let mut description_handle = tokio::spawn(async move {
        repository_description(&description_runner, description_cancel).await
    });

    let remotes_runner = runner.clone();
    let remotes_cancel = child_cancel.clone();
    let mut remotes_handle = tokio::spawn(async move {
        remotes::configurations(&remotes_runner, remotes_cancel)
            .await
            .map_err(RepositorySummaryError::from)
    });

    let mut branch_outcome = None;
    let mut commit_outcome = None;
    let mut committer_outcome = None;
    let mut local_outcome = None;
    let mut signing_key_outcome = None;
    let mut description_outcome = None;
    let mut remotes_outcome = None;
    let mut first_error: Option<RepositorySummaryError> = None;

    // 任一子任务失败或父取消触发时立即取消其余子任务，并等待全部 `JoinHandle` 彻底结束。
    while branch_outcome.is_none()
        || commit_outcome.is_none()
        || committer_outcome.is_none()
        || local_outcome.is_none()
        || signing_key_outcome.is_none()
        || description_outcome.is_none()
        || remotes_outcome.is_none()
    {
        tokio::select! {
            joined = &mut branch_handle, if branch_outcome.is_none() => {
                branch_outcome = Some(record_summary_outcome(joined, &mut first_error, &child_cancel));
            }

            joined = &mut commit_handle, if commit_outcome.is_none() => {
                commit_outcome = Some(record_summary_outcome(joined, &mut first_error, &child_cancel));
            }

            joined = &mut committer_handle, if committer_outcome.is_none() => {
                committer_outcome = Some(record_summary_outcome(joined, &mut first_error, &child_cancel));
            }

            joined = &mut local_handle, if local_outcome.is_none() => {
                local_outcome = Some(record_summary_outcome(joined, &mut first_error, &child_cancel));
            }

            joined = &mut signing_key_handle, if signing_key_outcome.is_none() => {
                signing_key_outcome = Some(record_summary_outcome(joined, &mut first_error, &child_cancel));
            }

            joined = &mut description_handle, if description_outcome.is_none() => {
                description_outcome = Some(record_summary_outcome(joined, &mut first_error, &child_cancel));
            }

            joined = &mut remotes_handle, if remotes_outcome.is_none() => {
                remotes_outcome = Some(record_summary_outcome(joined, &mut first_error, &child_cancel));
            }

            _ = cancel.cancelled(), if !parent_cancelled => {
                parent_cancelled = true;
                child_cancel.cancel();
            }
        }
    }

    if let Some(error) = first_error {
        return Err(error);
    }

    let branch_bytes = branch_outcome.expect("branch task completed")?;
    let commit_bytes = commit_outcome.expect("commit task completed")?;
    let committer_result = committer_outcome.expect("committer task completed")?;
    let local_result = local_outcome.expect("local task completed")?;
    let signing_key_result = signing_key_outcome.expect("signing key task completed")?;
    let description = description_outcome.expect("description task completed")?;
    let remotes = remotes_outcome.expect("remotes task completed")?;

    let branch_text = String::from_utf8_lossy(&branch_bytes);
    let trimmed_branch = branch_text.trim_matches(['\r', '\n']);

    let branch = if trimmed_branch.is_empty() {
        None
    } else {
        Some(trimmed_branch.to_owned())
    };

    let last_commit = parse_summary_commit(&commit_bytes)?;

    let committer = if committer_result.exit_code() == Some(0) {
        parse_summary_identity(&committer_result.stdout)
    } else {
        None
    };

    let signing_key = signing_key_result
        .stdout
        .split(|&byte| byte == 0)
        .find(|segment| !segment.is_empty())
        .map(|segment| String::from_utf8_lossy(segment).into_owned());

    Ok(RepositorySummary {
        branch,
        last_commit,
        committer,
        has_repository_identity: !local_result.stdout.is_empty(),
        signing_key,
        description,
        remotes,
    })
}

/// 读取仓库的 `description` 文件文本；文件不存在时返回 `None`。
pub async fn repository_description(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Option<String>, RepositorySummaryError> {
    let path = description_path(runner, cancel.clone()).await?;

    let contents = RepositoryFiles::new(runner.clone())
        .read(std::slice::from_ref(&path), cancel)
        .await?;

    Ok(contents
        .into_iter()
        .find(|(item_path, _)| item_path == &path)
        .map(|(_, data)| String::from_utf8_lossy(&data).into_owned()))
}

/// 改写仓库的 `description` 文件内容；文件不存在时新建。
pub async fn set_repository_description(
    runner: &GitRunner,
    text: &str,
    cancel: CancelToken,
) -> Result<(), RepositorySummaryError> {
    let path = description_path(runner, cancel.clone()).await?;

    RepositoryFiles::new(runner.clone())
        .write(&path, text.as_bytes(), cancel)
        .await?;

    Ok(())
}

/// 解析 `log -1 -z --format=%s%x00%ct` 输出；空输出表示仓库尚无提交。
pub fn parse_summary_commit(
    data: &[u8],
) -> Result<Option<RepositorySummaryCommit>, RepositorySummaryError> {
    if data.is_empty() {
        return Ok(None);
    }

    let fields: Vec<&[u8]> = data.split(|&byte| byte == 0).collect();

    if fields.len() < 2 {
        return Err(RepositorySummaryError::MalformedOutput(
            "last commit".to_owned(),
        ));
    }

    let timestamp_secs = String::from_utf8_lossy(fields[1])
        .parse::<i64>()
        .map_err(|_| RepositorySummaryError::MalformedOutput("last commit".to_owned()))?;

    Ok(Some(RepositorySummaryCommit {
        subject: String::from_utf8_lossy(fields[0]).into_owned(),
        timestamp_secs,
    }))
}

/// 解析 `git var GIT_COMMITTER_IDENT` 的 “姓名 <邮箱> 时间 时区” 字符串。
pub fn parse_summary_identity(data: &[u8]) -> Option<RepositorySummaryIdentity> {
    let text = String::from_utf8_lossy(data);
    let close = text.rfind('>')?;
    let open = text[..close].rfind('<')?;

    let name = text[..open]
        .trim_matches(|ch: char| ch.is_whitespace() && !matches!(ch, '\n' | '\r'))
        .to_owned();
    let email = text[open + 1..close].to_owned();

    Some(RepositorySummaryIdentity { name, email })
}

/// 通过 Git 解析 `description` 文件的绝对路径，兼容普通工作树与分离 gitdir。
async fn description_path(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<String, RepositorySummaryError> {
    let args = vec![
        "rev-parse".to_owned(),
        "--path-format=absolute".to_owned(),
        "--git-path".to_owned(),
        "description".to_owned(),
    ];

    let output = runner.run(&args, None, cancel).await?;

    let path = String::from_utf8_lossy(&output)
        .trim_matches(['\r', '\n'])
        .to_owned();

    let is_valid = !path.contains(['\r', '\n'])
        && if runner.is_remote() {
            path.starts_with('/')
        } else {
            is_local_absolute_path(&path)
        };

    if !is_valid {
        return Err(RepositorySummaryError::MalformedOutput(
            "description path".to_owned(),
        ));
    }

    Ok(path)
}

/// 记录概况子任务结果；首次出现错误时保存该错误并立即广播取消信号。
fn record_summary_outcome<T>(
    joined: Result<Result<T, RepositorySummaryError>, tokio::task::JoinError>,
    first_error: &mut Option<RepositorySummaryError>,
    child_cancel: &CancelToken,
) -> Result<T, RepositorySummaryError> {
    let result = match joined {
        Ok(result) => result,

        Err(error) => Err(RepositorySummaryError::Execution(GitExecutionError::Git(
            GitError {
                result: GitCommandResult::new(Vec::new(), Vec::new(), Vec::new(), None, false),
                kind: GitErrorKind::ProcessIoFailed,
                diagnostic: Some(format!("repository summary task failed: {error}")),
            },
        ))),
    };

    if let Err(ref error) = result {
        if first_error.is_none() {
            *first_error = Some(error.clone());
        }

        child_cancel.cancel();
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_summary_commit_handles_empty_valid_and_malformed() {
        assert_eq!(
            parse_summary_commit(b"").expect("empty should be none"),
            None
        );

        let parsed = parse_summary_commit(b"Initial commit\x001700000000\0")
            .expect("valid commit")
            .expect("should have commit");

        assert_eq!(
            parsed,
            RepositorySummaryCommit {
                subject: "Initial commit".to_owned(),
                timestamp_secs: 1_700_000_000,
            }
        );

        assert!(matches!(
            parse_summary_commit(b"Only subject"),
            Err(RepositorySummaryError::MalformedOutput(ctx)) if ctx == "last commit"
        ));
        assert!(matches!(
            parse_summary_commit(b"Subject\0not-a-timestamp\0"),
            Err(RepositorySummaryError::MalformedOutput(ctx)) if ctx == "last commit"
        ));
    }

    #[test]
    fn parse_summary_identity_handles_names_with_spaces_and_missing_brackets() {
        assert_eq!(
            parse_summary_identity(b"Ada Lovelace <ada@example.com> 1700000000 +0000\n"),
            Some(RepositorySummaryIdentity {
                name: "Ada Lovelace".to_owned(),
                email: "ada@example.com".to_owned(),
            })
        );
        assert_eq!(
            parse_summary_identity(b"  Name With > Inside <user@example.org> 123 +0800"),
            Some(RepositorySummaryIdentity {
                name: "Name With > Inside".to_owned(),
                email: "user@example.org".to_owned(),
            })
        );
        assert_eq!(parse_summary_identity(b"no email brackets"), None);
    }
}
