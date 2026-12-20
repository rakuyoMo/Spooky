//! 历史改写、交互式变基计划、跨平台编辑器会话与提交重放核心模块。

#![allow(clippy::result_large_err)]

use std::collections::HashSet;
use std::fmt;

use crate::git::{GitCommandResult, GitError, GitExecutionError};
use crate::history::HistoryCommit;
use crate::history::HistoryError;
use crate::references::ReferenceError;
use crate::ssh::{SshError, SshOperationError};
use crate::working_copy::{WorkingCopyError, WorkingCopyServiceError};

pub mod editor;
pub mod operations;
pub mod plan;

#[cfg(test)]
mod tests;

pub use editor::{
    LocalRewriteEditorSession, RemoteRewriteEditorSession, RewriteEditorSpec,
    build_rebase_arguments,
};
pub use operations::{
    checkout, checkout_target, cherry_pick, cherry_pick_file, commits, commits_leaving, perform,
    plan, rebase, rebase_preview, reset, resolve, revert, rewritten_commit, validate_commits,
};
pub use plan::{
    AutosquashCommit, autosquash_commit_count, autosquash_reference, autosquash_targets,
    build_instructions, check_preconditions, normalize_action, oldest_autosquash_target,
    parse_containing_references, selection_of,
};

/// 交互式变基中止时，序列编辑器写到标准错误的固定标记。
pub const SEQUENCE_CHANGED_MARKER: &str = "spooky-rewrite: commit sequence changed";

/// 改写操作在执行前或执行中发现、Git 自身不会单独分类报告的错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewriteError {
    /// Git 给出的提交序列与计划时读到的不一致：分支在此期间被其它操作改变，变基未开始。
    SequenceChanged(Option<GitCommandResult>),

    /// 要改写的范围里包含合并提交；交互式变基重放时会把它们拍平。
    MergeCommitsInRange,

    /// 所选提交不在当前 HEAD 的历史里，或不在同一条线上。
    NotInHead,

    /// 根提交没有父提交，不能撤回到工作区编辑。
    RootCommit,

    /// 没有带 `fixup!`、`squash!` 或 `amend!` 标记并能找到目标的提交。
    NothingToAutosquash,

    /// 所选动作缺少必要的提交，或目标与所选提交重合。
    InvalidSelection,

    /// 单文件摘取选中的路径没有产生任何补丁内容。
    WorkingCopyInvalidSelection,

    /// 查询参数或提交标识不符合操作要求。
    InvalidQuery,

    /// Git 结构化输出损坏或错位，附带出错的子命令上下文。
    MalformedOutput(String),

    /// Git 命令执行失败、启动失败、I/O 故障或被协作取消。
    Execution(GitExecutionError),

    /// 远端 SSH 连接、部署、认证或传输层错误。
    Ssh(SshError),

    /// 内部或运行时基础设施错误。
    Internal(String),
}

impl fmt::Display for RewriteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SequenceChanged(_) => {
                formatter.write_str("commit sequence changed before interactive rebase")
            }

            Self::MergeCommitsInRange => formatter.write_str("merge commits in rewrite range"),

            Self::NotInHead => formatter.write_str("selected commits are not in current HEAD"),

            Self::RootCommit => formatter.write_str("cannot edit root commit"),

            Self::NothingToAutosquash => formatter.write_str("nothing to autosquash"),

            Self::InvalidSelection => formatter.write_str("invalid rewrite selection"),

            Self::WorkingCopyInvalidSelection => {
                formatter.write_str("invalid working copy file selection")
            }

            Self::InvalidQuery => formatter.write_str("invalid query"),

            Self::MalformedOutput(command) => {
                write!(formatter, "malformed output ({command})")
            }

            Self::Execution(error) => error.fmt(formatter),

            Self::Ssh(error) => error.fmt(formatter),

            Self::Internal(message) => write!(formatter, "internal error: {message}"),
        }
    }
}

impl std::error::Error for RewriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Execution(error) => Some(error),
            Self::Ssh(error) => Some(error),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for RewriteError {
    fn from(error: GitExecutionError) -> Self {
        match error {
            GitExecutionError::Git(git) => Self::Execution(GitExecutionError::Git(git)),
            GitExecutionError::Ssh(ssh) => Self::Ssh(ssh),
        }
    }
}

impl From<GitError> for RewriteError {
    fn from(error: GitError) -> Self {
        Self::Execution(GitExecutionError::Git(error))
    }
}

impl From<SshError> for RewriteError {
    fn from(error: SshError) -> Self {
        Self::Ssh(error)
    }
}

impl From<SshOperationError> for RewriteError {
    fn from(error: SshOperationError) -> Self {
        Self::from(GitExecutionError::from_ssh_operation_error(error))
    }
}

impl From<HistoryError> for RewriteError {
    fn from(error: HistoryError) -> Self {
        match error {
            HistoryError::InvalidQuery => Self::InvalidQuery,

            HistoryError::MalformedOutput(context) => Self::MalformedOutput(context),

            HistoryError::WorkingCopy(WorkingCopyError::InvalidSelection) => {
                Self::WorkingCopyInvalidSelection
            }

            HistoryError::WorkingCopy(other) => Self::Internal(other.to_string()),

            HistoryError::Git(git) => Self::Execution(GitExecutionError::Git(git)),

            HistoryError::Ssh(ssh) => Self::Ssh(ssh),
        }
    }
}

impl From<ReferenceError> for RewriteError {
    fn from(error: ReferenceError) -> Self {
        match error {
            ReferenceError::InvalidQuery => Self::InvalidQuery,

            ReferenceError::MalformedOutput(context) => Self::MalformedOutput(context),

            ReferenceError::Git(git) => Self::Execution(GitExecutionError::Git(git)),

            ReferenceError::Ssh(ssh) => Self::Ssh(ssh),

            ReferenceError::Internal(message) => Self::Internal(message),

            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<WorkingCopyServiceError> for RewriteError {
    fn from(error: WorkingCopyServiceError) -> Self {
        match error {
            WorkingCopyServiceError::Execution(exec) => Self::from(exec),

            WorkingCopyServiceError::MalformedOutput(context) => Self::MalformedOutput(context),

            WorkingCopyServiceError::InvalidQuery => Self::InvalidQuery,

            WorkingCopyServiceError::WorkingCopy(WorkingCopyError::InvalidSelection) => {
                Self::WorkingCopyInvalidSelection
            }

            WorkingCopyServiceError::Internal(message) => Self::Internal(message),

            other => Self::Internal(other.to_string()),
        }
    }
}

/// 反转与摘取操作的显式选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickOptions {
    /// 直接提交；关闭时只把改动写进工作区与暂存区（`--no-commit`）。
    pub commit: bool,

    /// 合并提交的主线父提交序号（从 1 开始）；不涉及合并提交时为 `None`。
    pub mainline: Option<u32>,

    /// 能快进时直接快进（`--ff`），仅对直接提交的摘取有效。
    pub fast_forward: bool,
}

impl Default for PickOptions {
    fn default() -> Self {
        Self {
            commit: true,
            mainline: None,
            fast_forward: false,
        }
    }
}

/// 重置 HEAD 的三档模式：决定暂存区与工作区是否跟着回到目标版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResetMode {
    /// 只移动 HEAD，被撤下提交的改动留在暂存区。
    Soft,

    /// 移动 HEAD 并重置暂存区，改动留在工作区。
    Mixed,

    /// 移动 HEAD 并让暂存区、工作区都回到目标版本，未提交的改动会被丢弃。
    Hard,
}

impl ResetMode {
    /// 返回与 `git reset --<mode>` 对应的 CLI 参数字符串。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Mixed => "mixed",
            Self::Hard => "hard",
        }
    }
}

/// 检出版本的去向：切换到本地分支，或让 HEAD 分离在某个提交上。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutTarget {
    /// 本地分支的完整引用名。
    Branch(String),

    /// 分离 HEAD 所在的提交哈希。
    Detached(String),
}

/// 改写前的影响范围：会被改写的提交，以及其中已推送到上游或已并入其它分支的提交。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteImpact {
    /// 会被改写的提交，从新到旧排列。
    pub commits: Vec<HistoryCommit>,

    /// 已在上游分支中的提交哈希集合。
    pub pushed: HashSet<String>,

    /// 已并入其它分支的提交哈希集合。
    pub merged: HashSet<String>,
}

/// 移动提交时落在目标的哪一侧。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MovePosition {
    /// 历史列表中目标的上方，即比目标更新。
    Above,

    /// 历史列表中目标的下方，即比目标更旧。
    Below,
}

/// 交互式变基的动作描述；计划阶段会校验并规范化为完整对象哈希。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewriteAction {
    /// 把若干提交压进目标；目标为 `None` 时压进所选提交里最旧的一个，至少选两个，信息合并保留。
    Squash {
        /// 待压缩的提交集合。
        selected: Vec<String>,

        /// 指定压入的目标提交；`None` 时取最旧选中提交。
        into: Option<String>,
    },

    /// 同压缩，但只保留目标的提交信息。
    Fixup {
        /// 待并入的提交集合。
        selected: Vec<String>,

        /// 指定并入的目标提交；`None` 时取最旧选中提交。
        into: Option<String>,
    },

    /// 停在这个提交上，把它的改动撤回到工作区，提交后再继续。
    Edit(String),

    /// 改写指定提交的信息；信息已按提交区规则整理好。
    Reword {
        /// 待改写信息的提交。
        commit: String,

        /// 整理后的新提交信息。
        message: String,
    },

    /// 删除若干提交。
    Drop(Vec<String>),

    /// 把若干提交移到目标旁边，保持它们之间的先后顺序。
    Move {
        /// 待移动的提交集合。
        selected: Vec<String>,

        /// 作为参照的目标提交。
        target: String,

        /// 落在目标上方或下方。
        position: MovePosition,
    },

    /// 停在这个提交的 edit 步供修补：HEAD 分离到它，索引与工作区保持原样，修补后再继续。
    Amend(String),

    /// 按 `fixup!`、`squash!`、`amend!` 标记把提交并进各自的目标。
    Autosquash,

    /// 只把所选提交重放到新基点之上，同一段里没选中的提交从当前分支上去掉。
    Rebase {
        /// 需要重放的提交集合。
        selected: Vec<String>,

        /// 新的目标基点版本表达式。
        onto: String,
    },
}

/// 交互式变基 todo 指令的命令字。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RebaseInstructionCommand {
    /// 原样重放。
    Pick,

    /// 并进上一条，合并两者的信息。
    Squash,

    /// 并进上一条，只保留上一条的信息。
    Fixup,

    /// 重放后停下等待修改。
    Edit,

    /// 重放后改写信息。
    Reword,

    /// 不再重放。
    Drop,
}

impl RebaseInstructionCommand {
    /// 返回与 Git interactive rebase todo 对应的命令字符串。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Squash => "squash",
            Self::Fixup => "fixup",
            Self::Edit => "edit",
            Self::Reword => "reword",
            Self::Drop => "drop",
        }
    }
}

/// 交互式变基 todo 里的一条指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseInstruction {
    /// 指令命令字。
    pub command: RebaseInstructionCommand,

    /// 处理的提交哈希。
    pub commit: String,

    /// 提交标题，写在 todo 行尾供进行中横幅回读显示。
    pub subject: String,
}

impl RebaseInstruction {
    /// 生成写入 Git todo 文件的单行文本。
    pub fn line(&self) -> String {
        format!(
            "{} {} # {}",
            self.command.as_str(),
            self.commit,
            self.subject
        )
    }
}

/// 包含某个提交的分支引用信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainingReference {
    /// 完整引用名。
    pub name: String,

    /// 上游的完整引用名；没有上游时为空。
    pub upstream: String,

    /// 是否是指向别的引用的符号引用（如远端 HEAD）。
    pub is_symbolic: bool,

    /// 是否是当前检出的分支。
    pub is_head: bool,
}

/// 交互式变基执行前的完整计划：被改写范围、预计算 todo 与风险提示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewritePlan {
    /// 计划的改写动作。
    pub action: RewriteAction,

    /// 计划时 HEAD 所在的提交哈希。
    pub head: String,

    /// 变基的上游（范围里最旧提交的父提交）；从根提交开始时为 `None`。
    pub base: Option<String>,

    /// 只重放所选提交时的新基点提交哈希。
    pub onto: Option<String>,

    /// 会被改写的提交，从旧到新排列；Git 生成的 todo 必须与之匹配。
    pub commits: Vec<HistoryCommit>,

    /// 替换 Git 生成 todo 的指令列表；Autosquash 由 Git 自行排列，为空。
    pub instructions: Vec<RebaseInstruction>,

    /// 范围里已经在上游分支中的提交哈希集合。
    pub pushed: HashSet<String>,

    /// 范围里已经并入其它分支的提交哈希集合。
    pub merged: HashSet<String>,
}

impl RewritePlan {
    /// 判断 Git 命令结果是否属于序列编辑器发现提交序列被改变而中止的失败。
    pub fn is_sequence_change(result: &GitCommandResult) -> bool {
        String::from_utf8_lossy(&result.stderr).contains(SEQUENCE_CHANGED_MARKER)
    }

    /// 为改写信息动作替换编辑后的新信息；其余动作原样克隆返回。
    pub fn rewording(&self, message: String) -> Self {
        let RewriteAction::Reword { commit, .. } = &self.action else {
            return self.clone();
        };

        Self {
            action: RewriteAction::Reword {
                commit: commit.clone(),
                message,
            },
            head: self.head.clone(),
            base: self.base.clone(),
            onto: self.onto.clone(),
            commits: self.commits.clone(),
            instructions: self.instructions.clone(),
            pushed: self.pushed.clone(),
            merged: self.merged.clone(),
        }
    }
}
