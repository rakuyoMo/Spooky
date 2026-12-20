//! 跨平台 `git-svn` 同步、URL 规范化与发布核对核心模块。

#![allow(clippy::result_large_err)]

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::files::RepositoryFileError;
use crate::git::{GitErrorKind, GitExecutionError};
use crate::working_copy::WorkingCopyServiceError;

pub mod command;
pub mod publish;
pub mod service;

#[cfg(test)]
mod tests;

pub use command::{normalize_url, require_available, run};
pub use publish::{
    parse_git_svn_id_trailer, parse_publish_preview, plan_publish, publish, verify_publish,
};
pub use service::{config_entries, fetch, pending_remote, remotes, update};

/// 共用 Git 目录里的引用，为同一仓库的工作树提供原子发布登记。
pub const REF: &str = "refs/spooky/svn-publish";

/// SVN 失败的可本地化原因；原始输出可能含认证信息，由执行层丢弃。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SvnFailure {
    /// 所选 Git 没有 `git-svn` 或其运行依赖。
    Unavailable,

    /// 缓存认证不可用、被拒绝，或账户没有访问权限。
    Authentication,

    /// SVN 服务器证书未通过校验。
    Certificate,

    /// URL、分支或跟踪引用无法确定，或确认后发生变化。
    Target,

    /// 克隆目标目录已经有内容。
    Destination,

    /// 工作区有改动或正在进行其它 Git 操作。
    Dirty,

    /// 待发布提交含合并或空提交，无法逐笔核对。
    History,

    /// 当前分支没有待发布的提交。
    Empty,

    /// SVN 跟踪引用已有更新，需要先更新当前分支。
    Behind,

    /// 上一次发布仍须核对。
    Pending,

    /// Git 或 SVN 命令失败。
    Command,

    /// 操作因协作取消而中止。
    Cancelled,
}

impl fmt::Display for SvnFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Unavailable => "git-svn is unavailable",
            Self::Authentication => "SVN authentication failed",
            Self::Certificate => "SVN server certificate verification failed",
            Self::Target => "invalid or changed SVN target",
            Self::Destination => "destination directory is not empty",
            Self::Dirty => "working tree has uncommitted changes or an active operation",
            Self::History => "publish history contains merge or empty commits",
            Self::Empty => "no commits to publish",
            Self::Behind => "SVN tracking reference is ahead of local branch",
            Self::Pending => "pending SVN publish requires verification",
            Self::Command => "Git or SVN command failed",
            Self::Cancelled => "SVN operation was cancelled",
        };

        formatter.write_str(message)
    }
}

impl std::error::Error for SvnFailure {}

impl From<GitExecutionError> for SvnFailure {
    fn from(error: GitExecutionError) -> Self {
        match error {
            GitExecutionError::Git(git_err)
                if git_err.is_cancelled() || git_err.kind == GitErrorKind::Cancelled =>
            {
                Self::Cancelled
            }

            _ => Self::Command,
        }
    }
}

impl From<WorkingCopyServiceError> for SvnFailure {
    fn from(error: WorkingCopyServiceError) -> Self {
        match error {
            WorkingCopyServiceError::Execution(exec_err)
            | WorkingCopyServiceError::File(RepositoryFileError::Execution(exec_err)) => {
                Self::from(exec_err)
            }

            _ => Self::Command,
        }
    }
}

/// SVN 目录到 Git 引用的映射，分支和标签可有通配符。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SvnMapping {
    /// SVN URL 下的相对路径或模式。
    pub path: String,

    /// 完整 Git 引用或模式。
    pub reference: String,
}

impl SvnMapping {
    /// 判断 `git-svn` 给出的完整跟踪引用是否归属当前映射（精确匹配或单 `*` 通配且通配段长度 > 0）。
    pub fn contains(&self, reference: &str) -> bool {
        let Some((prefix, suffix)) = self.reference.split_once('*') else {
            return self.reference == reference;
        };

        reference.len() > prefix.len() + suffix.len()
            && reference.starts_with(prefix)
            && reference.ends_with(suffix)
    }
}

/// 仓库配置中的 SVN 远端及其引用映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvnRemote {
    /// `svn-remote` 小节名称，与 Git 远端名称属于不同配置。
    pub id: String,

    /// 用于展示的 SVN 根 URL，已经去除认证信息。
    pub url: String,

    /// 主线、分支与标签的路径映射。
    pub mappings: Vec<SvnMapping>,

    /// 已由 `git-svn` 建立修订映射的本地引用，供侧边栏区分同名的 Git 引用。
    pub tracked_references: Vec<String>,
}

/// 确认框看到的目标与提交范围，轮到发布时按整个快照比对。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvnPublishPlan {
    /// 实际发布的 SVN URL，已经去除用户名。
    pub url: String,

    /// `git-svn` 配置的远端名称。
    pub remote: String,

    /// 发布前选中远端的根地址，用于确认事后仍在查询同一个仓库。
    #[serde(rename = "remoteURL")]
    pub remote_url: String,

    /// 当前分支的完整引用。
    pub branch: String,

    /// 对应的 SVN 跟踪引用。
    pub reference: String,

    /// 发布路径使用的配置映射，用于确认回读仍从同一路径获取修订。
    pub mappings: Vec<SvnMapping>,

    /// 本地待发布范围的 SVN 起点。
    pub base: String,

    /// 按发布顺序排列的本地提交。
    pub commits: Vec<String>,
}

impl SvnPublishPlan {
    /// 返回确认框展示的待发布提交数。
    pub fn count(&self) -> usize {
        self.commits.len()
    }
}

/// 发布后从 SVN 跟踪历史中核对的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvnPublishResult {
    /// 与本次发布内容一致、由 SVN 回读确认的修订号。
    pub revisions: Vec<i64>,

    /// 核实仍待发布的提交数；无法确认时为 `None`。
    pub remaining: Option<usize>,
}

/// 发布中断后用于核对的 Git 引用及其内容标识。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSvnPublish {
    /// 引用指向的计划对象。
    pub object: String,

    /// 写入 SVN 前保存的范围。
    pub plan: SvnPublishPlan,
}
