//! 子模块清单、状态、结构操作与撤销核心模块。

#![allow(clippy::result_large_err)]

use std::fmt;

use crate::configuration::{ConfigEntry, ConfigurationError};
use crate::files::RepositoryFileError;
use crate::git::{GitError, GitExecutionError};
use crate::working_copy::StatusParseError;

pub mod operations;
pub mod parsing;
pub mod queries;
pub mod undo;

#[cfg(test)]
mod tests;

pub use operations::{
    add, checkout, delete, fetch, initialize, move_submodule, remove_git_directory, rename, repair,
    set_option, set_url, synchronize, update,
};
pub use parsing::{
    GITLINK_MODE, SETTINGS_PATTERN, STATUS_COMMAND, is_setting_of, natural_cmp, parse_fetch_mode,
    parse_gitlinks, parse_ignore_mode, parse_revisions, parse_settings, parse_status,
    parse_update_strategy, relative_path, resolved_url, staged_record,
};
pub use queries::{list, remote_url, revision_name, revisions, summary, superproject};
pub use undo::{
    addition_record, checkout_record, local_option_change, local_url_change, removal_record,
    undo_add, undo_checkout, undo_delete, undo_move, undo_rename, undo_setting_change,
};

/// 子模块的 `fetchRecurseSubmodules`：父仓库获取时是否连带获取这个子模块。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmoduleFetchMode {
    /// 总是连带获取（`true`）。
    Always,

    /// 父仓库获取到改动了子模块指针的提交时才获取（`on-demand`）；没有配置时 Git 按它处理。
    OnDemand,

    /// 从不连带获取（`false`）。
    Never,
}

impl SubmoduleFetchMode {
    /// 返回写回 Git 配置时使用的标准字符串。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Always => "true",
            Self::OnDemand => "on-demand",
            Self::Never => "false",
        }
    }
}

/// 子模块的 `ignore`：父仓库的状态里忽略子模块的哪些改动。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmoduleIgnoreMode {
    /// 子模块的任何改动都不算改动，包括检出了别的提交。
    All,

    /// 忽略子模块工作区里的全部改动，只看检出的提交。
    Dirty,

    /// 只忽略子模块里的未跟踪文件。
    Untracked,

    /// 不忽略任何改动，配置值为 `none`；没有配置时 Git 按它处理。
    Nothing,
}

impl SubmoduleIgnoreMode {
    /// 返回写回 Git 配置时使用的标准字符串。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Dirty => "dirty",
            Self::Untracked => "untracked",
            Self::Nothing => "none",
        }
    }
}

/// 子模块的 `update`：更新子模块时怎样把它带到指针所指的提交。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmoduleUpdateStrategy {
    /// 把子模块当前分支变基到指针所指的提交上。
    Rebase,

    /// 把指针所指的提交合并进子模块当前分支。
    Merge,

    /// 以分离 HEAD 检出指针所指的提交；没有配置时 Git 按它处理。
    Checkout,

    /// 不更新，配置值为 `none`。
    Skip,
}

impl SubmoduleUpdateStrategy {
    /// 返回写回 Git 配置时使用的标准字符串。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rebase => "rebase",
            Self::Merge => "merge",
            Self::Checkout => "checkout",
            Self::Skip => "none",
        }
    }
}

/// 子模块在 `.gitmodules` 或仓库本地配置里的一段设置，值保持配置里的原样。
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct SubmoduleSettings {
    /// 子模块在父仓库里的相对路径。
    pub path: Option<String>,

    /// 子模块仓库的地址；`.gitmodules` 里可以是相对父仓库远端的写法。
    pub url: Option<String>,

    /// `fetchRecurseSubmodules` 的原值。
    pub fetch_recurse_submodules: Option<String>,

    /// `ignore` 的原值。
    pub ignore: Option<String>,

    /// `update` 的原值。
    pub update: Option<String>,
}

/// `git submodule status` 给出的子模块状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmoduleState {
    /// 状态读取失败。
    Unknown,

    /// 还没有检出：没有初始化，或初始化了还没有更新。
    Uninitialized,

    /// 检出的提交就是指针所指的提交。
    Clean,

    /// 检出的提交与指针所指的提交不同。
    Updated,

    /// 子模块指针处于合并冲突中。
    Unmerged,
}

/// 子模块配置不完整的原因；有问题的子模块只能修复或删除。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmoduleProblem {
    /// 索引里有子模块指针，`.gitmodules` 里却没有对应的段。
    MissingConfiguration,

    /// `.gitmodules` 里有这一段，索引里却没有子模块指针。
    MissingPointer,
}

/// 父仓库的一个子模块：`.gitmodules` 与本地配置里的两段设置、索引里的指针与检出状态。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Submodule {
    /// `submodule.<名称>` 段的名称；缺少配置时取路径。
    pub name: String,

    /// 子模块在父仓库里的相对路径。
    pub path: String,

    /// `.gitmodules` 里的设置；缺少配置时为 `None`。
    pub shared: Option<SubmoduleSettings>,

    /// 仓库本地配置里的设置；没有初始化时为 `None`。
    pub local: Option<SubmoduleSettings>,

    /// 索引里子模块指针所指的提交；缺少指针或指针处于冲突中时为 `None`。
    pub pointer: Option<String>,

    /// 子模块里检出的提交；没有检出时为 `None`。
    pub checked_out: Option<String>,

    /// 检出状态。
    pub state: SubmoduleState,

    /// 配置不完整的原因；完整时为 `None`。
    pub problem: Option<SubmoduleProblem>,

    /// 本地配置里的地址与 `.gitmodules` 里的不一致，需要同步。
    pub needs_synchronizing: bool,
}

impl Submodule {
    /// 配置是否完整，可以执行子模块操作。
    pub fn is_valid(&self) -> bool {
        self.problem.is_none()
    }

    /// 是否已初始化：本地配置里登记了地址。
    pub fn is_initialized(&self) -> bool {
        self.local
            .as_ref()
            .and_then(|settings| settings.url.as_ref())
            .is_some()
    }

    /// 子模块是否已检出，可以在里面执行 Git。
    pub fn is_populated(&self) -> bool {
        matches!(self.state, SubmoduleState::Clean | SubmoduleState::Updated)
    }

    /// 生效的地址：初始化后以本地配置为准，否则取 `.gitmodules` 里的写法。
    pub fn url(&self) -> Option<&str> {
        self.local
            .as_ref()
            .and_then(|settings| settings.url.as_deref())
            .or_else(|| {
                self.shared
                    .as_ref()
                    .and_then(|settings| settings.url.as_deref())
            })
    }

    /// 生效的获取方式；两处都没有配置时为 `None`，按 Git 的默认值处理。
    pub fn fetch_mode(&self) -> Option<SubmoduleFetchMode> {
        self.local
            .as_ref()
            .and_then(|settings| settings.fetch_recurse_submodules.as_deref())
            .or_else(|| {
                self.shared
                    .as_ref()
                    .and_then(|settings| settings.fetch_recurse_submodules.as_deref())
            })
            .and_then(parse_fetch_mode)
    }

    /// 生效的忽略方式；两处都没有配置时为 `None`，按 Git 的默认值处理。
    pub fn ignore_mode(&self) -> Option<SubmoduleIgnoreMode> {
        self.local
            .as_ref()
            .and_then(|settings| settings.ignore.as_deref())
            .or_else(|| {
                self.shared
                    .as_ref()
                    .and_then(|settings| settings.ignore.as_deref())
            })
            .and_then(parse_ignore_mode)
    }

    /// 生效的更新方式；两处都没有配置时为 `None`，按 Git 的默认值处理。
    pub fn update_strategy(&self) -> Option<SubmoduleUpdateStrategy> {
        self.local
            .as_ref()
            .and_then(|settings| settings.update.as_deref())
            .or_else(|| {
                self.shared
                    .as_ref()
                    .and_then(|settings| settings.update.as_deref())
            })
            .and_then(parse_update_strategy)
    }
}

/// 已检出子模块的工作区概况。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SubmoduleSummary {
    /// 子模块工作区里有变化的文件数，未跟踪的文件逐个计入。
    pub changes: u64,

    /// 检出的提交领先指针的提交数；检出的就是指针或读不到时为 0。
    pub ahead: u64,

    /// 检出的提交落后指针的提交数；检出的就是指针或读不到时为 0。
    pub behind: u64,
}

/// 子模块里可以检出的一个分支或标签。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SubmoduleRevision {
    /// 完整引用名，如 `refs/heads/main`、`refs/tags/v1.0`。
    pub reference: String,

    /// 是否是子模块当前检出的版本：HEAD 停在的分支，或分离 HEAD 所在的标签。
    pub is_current: bool,
}

impl SubmoduleRevision {
    /// 是否是标签：检出标签会分离 HEAD。
    pub fn is_tag(&self) -> bool {
        self.reference.starts_with("refs/tags/")
    }

    /// 去掉 `refs/heads/`、`refs/tags/` 前缀的名称。
    pub fn name(&self) -> &str {
        self.reference
            .strip_prefix("refs/heads/")
            .or_else(|| self.reference.strip_prefix("refs/tags/"))
            .unwrap_or(&self.reference)
    }
}

/// 子模块设置写在哪里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmoduleConfigurationScope {
    /// `.gitmodules`，随仓库提交、与他人共享。
    Shared,

    /// 仓库本地配置，只影响这一份工作区，优先于 `.gitmodules`。
    Local,
}

/// 子模块详情里可以修改的三个选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmoduleOption {
    /// 父仓库获取时是否连带获取，见 `SubmoduleFetchMode`。
    FetchRecurseSubmodules,

    /// 父仓库状态里忽略哪些改动，见 `SubmoduleIgnoreMode`。
    Ignore,

    /// 更新的方式，见 `SubmoduleUpdateStrategy`。
    Update,
}

impl SubmoduleOption {
    /// 返回与 Swift `SubmoduleOption.rawValue` 一致的配置变量名。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FetchRecurseSubmodules => "fetchRecurseSubmodules",
            Self::Ignore => "ignore",
            Self::Update => "update",
        }
    }
}

/// `submodule status` 一行给出的状态与提交。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StatusRecord {
    /// 检出状态。
    pub state: SubmoduleState,

    /// 状态行里的提交：已检出时是检出的提交，未检出时是指针。
    pub commit: String,
}

/// `.gitmodules` 在索引与工作区里的样子；增删子模块之前记下，撤销时整份换回，各段在文件里的顺序随之复原。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmoduleFileState {
    /// 索引里 stage 0 的一条记录去掉路径后的 “模式 对象”；不在索引里时为 `None`。
    pub staged: Option<String>,

    /// 工作区里的内容；没有这个文件时为 `None`。
    pub content: Option<Vec<u8>>,

    /// 工作区里的全部配置项，按文件中的顺序。
    pub entries: Vec<ConfigEntry>,
}

impl SubmoduleFileState {
    /// 去掉一个子模块的段之后的配置项；撤销前据此核对别的段没有变。
    pub fn entries_excluding(&self, name: &str) -> Vec<ConfigEntry> {
        self.entries
            .iter()
            .filter(|entry| !is_setting_of(entry, name))
            .cloned()
            .collect()
    }
}

/// 添加子模块之前记下的内容，撤销添加时据此恢复。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmoduleAddition {
    /// 子模块在工作区里的相对路径。
    pub path: String,

    /// 添加之前的 `.gitmodules`。
    pub file: SubmoduleFileState,
}

/// 删除子模块时会一起删掉的工作区类别。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmoduleRemovalWorktree {
    /// 检出的子模块仓库：Git 目录不在工作区里，删掉工作区后仍在，HEAD 也记在其中，撤销时据此重新检出。
    Repository {
        /// 子模块 Git 目录的绝对路径。
        git_directory: String,
    },

    /// 没有检出的子模块留下的空目录。
    Directory,
}

/// 删除子模块之前记下的内容，撤销删除时据此恢复。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmoduleRemoval {
    /// 子模块名称。
    pub name: String,

    /// 子模块在工作区里的相对路径。
    pub path: String,

    /// 索引里的子模块指针；缺少指针的子模块为 `None`。
    pub pointer: Option<String>,

    /// 删除之前的 `.gitmodules`。
    pub file: SubmoduleFileState,

    /// 仓库本地配置里这个子模块的段，按配置文件中的顺序。
    pub local_settings: Vec<ConfigEntry>,

    /// 删除会一起删掉的工作区；保留工作区、或路径上本来就没有东西时为 `None`。
    pub worktree: Option<SubmoduleRemovalWorktree>,
}

/// 修改仓库本地配置里子模块的一项设置之前记下的内容，撤销时写回。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmoduleSettingChange {
    /// 写入用的键，如 `submodule.<名称>.url`。
    pub key: String,

    /// 修改之前的值；原来没有设置时为 `None`。
    pub previous: Option<String>,

    /// 修改之后的值；删除这一项时为 `None`。
    pub current: Option<String>,
}

/// 子模块 HEAD 的位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmoduleHead {
    /// 停在分支上，值是分支的短名。
    Branch(String),

    /// 分离 HEAD，值是检出的提交。
    Detached(String),
}

/// 在子模块里检出别的版本之前记下的内容，撤销时据此检出回去。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmoduleCheckout {
    /// 子模块在工作区里的相对路径。
    pub path: String,

    /// 检出之前的 HEAD。
    pub previous: SubmoduleHead,

    /// 检出之后应有的 HEAD；撤销前据此核对子模块没有在别处换过版本。
    pub current: SubmoduleHead,
}

/// 子模块查询、结构变更与撤销操作的统一错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmoduleServiceError {
    /// 父仓库的 Git 目录里已有同名子模块的 Git 目录，可以复用或覆盖。
    GitDirectoryExists {
        /// 冲突的子模块名称或路径。
        name: String,
    },

    /// 子模块里有本地改动，删除需要再次确认或阻止无损撤销。
    LocalModifications,

    /// 新名称已被另一个子模块使用，或它的 Git 目录已存在。
    NameInUse(String),

    /// 修复缺少配置的子模块时找不到它的远端地址。
    MissingRemoteUrl,

    /// 仓库现状已不是记录撤销时的状态。
    RepositoryChanged,

    /// 工作区里有找不回的内容（如 Git 目录内嵌在工作区里）或未跟踪文件阻塞恢复。
    UntrackedFiles,

    /// 索引里有未解决的冲突，不能记录或写回。
    UnresolvedConflicts,

    /// 结构化 Git 输出格式不符合预期，附带命令上下文。
    MalformedOutput(String),

    /// Git 命令执行或 SSH 传输层错误。
    Execution(GitExecutionError),

    /// 仓库文件读写或路径检查错误。
    File(RepositoryFileError),

    /// 内部或运行时基础设施错误。
    Internal(String),
}

impl fmt::Display for SubmoduleServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GitDirectoryExists { name } => {
                write!(formatter, "submodule git directory already exists: {name}")
            }

            Self::LocalModifications => formatter.write_str("submodule has local modifications"),

            Self::NameInUse(name) => write!(formatter, "submodule name already in use: {name}"),

            Self::MissingRemoteUrl => formatter.write_str("missing submodule remote URL"),

            Self::RepositoryChanged => formatter.write_str("repository changed since action"),

            Self::UntrackedFiles => formatter.write_str("untracked files block restoration"),

            Self::UnresolvedConflicts => formatter.write_str("unresolved conflicts in index"),

            Self::MalformedOutput(command) => {
                write!(formatter, "malformed output ({command})")
            }

            Self::Execution(error) => error.fmt(formatter),

            Self::File(error) => error.fmt(formatter),

            Self::Internal(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for SubmoduleServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Execution(error) => Some(error),
            Self::File(error) => Some(error),
            _ => None,
        }
    }
}

impl From<GitExecutionError> for SubmoduleServiceError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<GitError> for SubmoduleServiceError {
    fn from(error: GitError) -> Self {
        Self::Execution(GitExecutionError::Git(error))
    }
}

impl From<RepositoryFileError> for SubmoduleServiceError {
    fn from(error: RepositoryFileError) -> Self {
        Self::File(error)
    }
}

impl From<ConfigurationError> for SubmoduleServiceError {
    fn from(error: ConfigurationError) -> Self {
        match error {
            ConfigurationError::MalformedOutput { context } => Self::MalformedOutput(context),
            ConfigurationError::Execution(err) => Self::Execution(err),
            ConfigurationError::File(err) => Self::File(err),
        }
    }
}

impl From<StatusParseError> for SubmoduleServiceError {
    fn from(_error: StatusParseError) -> Self {
        Self::MalformedOutput("status".to_owned())
    }
}
