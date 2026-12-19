//! 仓库引用、分支、标签、远端与工作树的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::{fmt, future::Future};

use spooky_core::git::{GitError, GitErrorKind, GitExecutionError, GitRunner};
use spooky_core::references::ReferenceError;
use spooky_core::references::names::ReferenceNameProblem;

use crate::files::FfiRepositoryFileError;
use crate::git::{FfiGitCommandResult, FfiGitErrorKind, FfiGitExecutionError};

mod branches;
mod remotes;
mod tags;
mod values;
mod worktrees;

pub use branches::*;
pub use remotes::*;
pub use tags::*;
pub use values::*;
pub use worktrees::*;

/// 分支名的细分类别，供界面生成对应的提示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiReferenceNameProblem {
    /// 以 “-” 开头。
    LeadingHyphen,

    /// 含保留字符。
    Character,

    /// 含保留序列。
    Sequence,

    /// 首尾字符不合法。
    Boundary,

    /// 路径段不合法。
    Component,

    /// 与对象表达式混淆。
    Ambiguous,

    /// Git 拒绝了其它情形。
    Other,
}

impl From<ReferenceNameProblem> for FfiReferenceNameProblem {
    fn from(problem: ReferenceNameProblem) -> Self {
        match problem {
            ReferenceNameProblem::LeadingHyphen => Self::LeadingHyphen,
            ReferenceNameProblem::Character => Self::Character,
            ReferenceNameProblem::Sequence => Self::Sequence,
            ReferenceNameProblem::Boundary => Self::Boundary,
            ReferenceNameProblem::Component => Self::Component,
            ReferenceNameProblem::Ambiguous => Self::Ambiguous,
            ReferenceNameProblem::Other => Self::Other,
        }
    }
}

/// 带部分成功信息的错误中附带的 Git 失败。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiReferenceGitFailure {
    /// 原始命令结果。
    pub result: FfiGitCommandResult,

    /// Git 错误类别。
    pub kind: FfiGitErrorKind,

    /// 进程诊断信息。
    pub diagnostic: Option<String>,
}

impl From<GitError> for FfiReferenceGitFailure {
    fn from(error: GitError) -> Self {
        Self {
            result: error.result.into(),
            kind: error.kind.into(),
            diagnostic: error.diagnostic,
        }
    }
}

/// 引用服务跨 FFI 传递的结构化错误。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiReferenceError {
    /// 引用或查询参数无效。
    InvalidQuery,

    /// Git 输出不符合预期。
    MalformedOutput {
        /// 读取错误的上下文。
        context: String,
    },

    /// Git 或 SSH 执行失败。
    Execution {
        /// 既有执行错误。
        error: FfiGitExecutionError,
    },

    /// 读取或检查仓库文件失败。
    File {
        /// 既有文件操作错误。
        error: FfiRepositoryFileError,
    },

    /// 名称校验失败。
    InvalidName {
        /// 被拒绝的名称。
        name: String,

        /// 说明分支名称不合法的类别。
        problem: Option<FfiReferenceNameProblem>,

        /// Git 拒绝分支名称时的结果。
        output: Option<FfiGitCommandResult>,
    },

    /// refspec 不符合 Git 规则。
    InvalidRefspec {
        /// 输入的 refspec。
        refspec: String,
    },

    /// 远端地址不适合作为 Git 参数。
    InvalidUrl {
        /// 输入的地址。
        url: String,
    },

    /// 分支有上游尚未包含的提交。
    Diverged {
        /// 本地分支短名。
        branch: String,

        /// 上游完整引用名。
        upstream: String,
    },

    /// 当前分支需要随工作区更新。
    CurrentBranch {
        /// 当前分支短名。
        name: String,
    },

    /// 远端已有同名分支。
    RemoteBranchExists {
        /// 分支短名。
        name: String,

        /// 已有该分支的远端。
        remote: String,
    },

    /// 普通删除时部分分支未合并。
    UnmergedBranches {
        /// 未合并分支的完整引用名。
        branches: Vec<String>,

        /// Git 拒绝删除时的错误。
        failure: FfiReferenceGitFailure,
    },

    /// 在其它工作树检出的分支无法预先设置上游。
    CheckedOutInWorktree {
        /// 分支短名。
        name: String,

        /// 占用它的工作树的路径。
        path: String,
    },

    /// 上游已写入，检出失败。
    TrackingCheckoutFailed {
        /// 分支短名。
        name: String,

        /// 已设好的上游完整引用名。
        upstream: String,

        /// Git 的检出错误。
        failure: FfiReferenceGitFailure,
    },

    /// 选中的目录不能用于修复工作树。
    WorktreeRepair {
        /// 修复失败的具体原因。
        problem: FfiWorktreeRepairProblem,
    },
}

impl fmt::Display for FfiReferenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Execution { error } => error.fmt(formatter),
            Self::File { error } => error.fmt(formatter),
            _ => formatter.write_str("reference operation failed"),
        }
    }
}

impl std::error::Error for FfiReferenceError {}

impl From<ReferenceError> for FfiReferenceError {
    fn from(error: ReferenceError) -> Self {
        match error {
            ReferenceError::InvalidQuery => Self::InvalidQuery,
            ReferenceError::MalformedOutput(context) => Self::MalformedOutput { context },
            ReferenceError::Git(error) => Self::Execution {
                error: GitExecutionError::Git(error).into(),
            },
            ReferenceError::Ssh(error) => Self::Execution {
                error: GitExecutionError::Ssh(error).into(),
            },
            ReferenceError::File(error) => Self::File {
                error: error.into(),
            },
            ReferenceError::Internal(diagnostic) => Self::Execution {
                error: FfiGitExecutionError::Git {
                    result: FfiGitCommandResult {
                        arguments: Vec::new(),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                        termination: None,
                        is_cancelled: false,
                    },
                    kind: GitErrorKind::ProcessIoFailed.into(),
                    diagnostic: Some(diagnostic),
                },
            },
            ReferenceError::InvalidName {
                name,
                problem,
                output,
            } => Self::InvalidName {
                name,
                problem: problem.map(Into::into),
                output: output.map(Into::into),
            },
            ReferenceError::InvalidRefspec(refspec) => Self::InvalidRefspec { refspec },
            ReferenceError::InvalidUrl(url) => Self::InvalidUrl { url },
            ReferenceError::Diverged { branch, upstream } => Self::Diverged { branch, upstream },
            ReferenceError::CurrentBranch(name) => Self::CurrentBranch { name },
            ReferenceError::RemoteBranchExists { name, remote } => {
                Self::RemoteBranchExists { name, remote }
            }
            ReferenceError::UnmergedBranches(branches, error) => Self::UnmergedBranches {
                branches,
                failure: error.into(),
            },
            ReferenceError::CheckedOutInWorktree { name, path } => {
                Self::CheckedOutInWorktree { name, path }
            }
            ReferenceError::TrackingCheckoutFailed {
                name,
                upstream,
                error,
            } => Self::TrackingCheckoutFailed {
                name,
                upstream,
                failure: error.into(),
            },
            ReferenceError::WorktreeRepair(problem) => Self::WorktreeRepair {
                problem: problem.into(),
            },
        }
    }
}

/// 在共享 Tokio 运行时调度引用操作，并统一映射任务调度异常。
pub(crate) async fn run_reference_task<T, F, Fut>(
    runner: GitRunner,
    action: F,
) -> Result<T, FfiReferenceError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiReferenceError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(ReferenceError::Internal(format!("reference task failed: {error}")).into())
        })
}
