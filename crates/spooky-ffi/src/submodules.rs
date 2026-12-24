//! 子模块清单、状态、结构变更与撤销操作的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use spooky_core::configuration::ConfigEntry;
use spooky_core::git::{GitErrorKind, GitRunner};
use spooky_core::submodules::{
    self, Submodule, SubmoduleAddition, SubmoduleCheckout, SubmoduleConfigurationScope,
    SubmoduleFetchMode, SubmoduleFileState, SubmoduleHead, SubmoduleIgnoreMode, SubmoduleOption,
    SubmoduleProblem, SubmoduleRemoval, SubmoduleRemovalWorktree, SubmoduleRevision,
    SubmoduleServiceError, SubmoduleSettingChange, SubmoduleSettings, SubmoduleState,
    SubmoduleSummary, SubmoduleUpdateStrategy,
};

use crate::configuration::FfiConfigEntry;
use crate::files::FfiRepositoryFileError;
use crate::git::{
    FfiGitCommandResult, FfiGitExecutionError, FfiGitOperationSink, FfiGitRunner,
    wrap_operation_sink,
};
use crate::runtime::FfiCancelToken;

/// 子模块获取策略的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSubmoduleFetchMode {
    /// 总是连带获取（`true`）。
    Always,

    /// 父仓库获取到改动子模块指针的提交时才获取（`on-demand`）。
    OnDemand,

    /// 从不连带获取（`false`）。
    Never,
}

impl From<SubmoduleFetchMode> for FfiSubmoduleFetchMode {
    fn from(mode: SubmoduleFetchMode) -> Self {
        match mode {
            SubmoduleFetchMode::Always => Self::Always,
            SubmoduleFetchMode::OnDemand => Self::OnDemand,
            SubmoduleFetchMode::Never => Self::Never,
        }
    }
}

impl From<FfiSubmoduleFetchMode> for SubmoduleFetchMode {
    fn from(mode: FfiSubmoduleFetchMode) -> Self {
        match mode {
            FfiSubmoduleFetchMode::Always => Self::Always,
            FfiSubmoduleFetchMode::OnDemand => Self::OnDemand,
            FfiSubmoduleFetchMode::Never => Self::Never,
        }
    }
}

/// 子模块状态忽略模式的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSubmoduleIgnoreMode {
    /// 忽略全部改动（`all`）。
    All,

    /// 忽略工作区改动（`dirty`）。
    Dirty,

    /// 只忽略未跟踪文件（`untracked`）。
    Untracked,

    /// 不忽略任何改动（`none`）。
    Nothing,
}

impl From<SubmoduleIgnoreMode> for FfiSubmoduleIgnoreMode {
    fn from(mode: SubmoduleIgnoreMode) -> Self {
        match mode {
            SubmoduleIgnoreMode::All => Self::All,
            SubmoduleIgnoreMode::Dirty => Self::Dirty,
            SubmoduleIgnoreMode::Untracked => Self::Untracked,
            SubmoduleIgnoreMode::Nothing => Self::Nothing,
        }
    }
}

impl From<FfiSubmoduleIgnoreMode> for SubmoduleIgnoreMode {
    fn from(mode: FfiSubmoduleIgnoreMode) -> Self {
        match mode {
            FfiSubmoduleIgnoreMode::All => Self::All,
            FfiSubmoduleIgnoreMode::Dirty => Self::Dirty,
            FfiSubmoduleIgnoreMode::Untracked => Self::Untracked,
            FfiSubmoduleIgnoreMode::Nothing => Self::Nothing,
        }
    }
}

/// 子模块更新策略的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSubmoduleUpdateStrategy {
    /// 变基到指针所指提交（`rebase`）。
    Rebase,

    /// 合并指针所指提交（`merge`）。
    Merge,

    /// 以分离 HEAD 检出（`checkout`）。
    Checkout,

    /// 不更新（`none`）。
    Skip,
}

impl From<SubmoduleUpdateStrategy> for FfiSubmoduleUpdateStrategy {
    fn from(strategy: SubmoduleUpdateStrategy) -> Self {
        match strategy {
            SubmoduleUpdateStrategy::Rebase => Self::Rebase,
            SubmoduleUpdateStrategy::Merge => Self::Merge,
            SubmoduleUpdateStrategy::Checkout => Self::Checkout,
            SubmoduleUpdateStrategy::Skip => Self::Skip,
        }
    }
}

impl From<FfiSubmoduleUpdateStrategy> for SubmoduleUpdateStrategy {
    fn from(strategy: FfiSubmoduleUpdateStrategy) -> Self {
        match strategy {
            FfiSubmoduleUpdateStrategy::Rebase => Self::Rebase,
            FfiSubmoduleUpdateStrategy::Merge => Self::Merge,
            FfiSubmoduleUpdateStrategy::Checkout => Self::Checkout,
            FfiSubmoduleUpdateStrategy::Skip => Self::Skip,
        }
    }
}

/// 子模块单段配置的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiSubmoduleSettings {
    /// 子模块在父仓库里的相对路径。
    pub path: Option<String>,

    /// 子模块仓库地址。
    pub url: Option<String>,

    /// `fetchRecurseSubmodules` 的原值。
    pub fetch_recurse_submodules: Option<String>,

    /// `ignore` 的原值。
    pub ignore: Option<String>,

    /// `update` 的原值。
    pub update: Option<String>,
}

impl From<SubmoduleSettings> for FfiSubmoduleSettings {
    fn from(settings: SubmoduleSettings) -> Self {
        Self {
            path: settings.path,
            url: settings.url,
            fetch_recurse_submodules: settings.fetch_recurse_submodules,
            ignore: settings.ignore,
            update: settings.update,
        }
    }
}

impl From<FfiSubmoduleSettings> for SubmoduleSettings {
    fn from(settings: FfiSubmoduleSettings) -> Self {
        Self {
            path: settings.path,
            url: settings.url,
            fetch_recurse_submodules: settings.fetch_recurse_submodules,
            ignore: settings.ignore,
            update: settings.update,
        }
    }
}

/// 子模块检出状态的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSubmoduleState {
    /// 状态读取失败。
    Unknown,

    /// 还没有检出。
    Uninitialized,

    /// 检出的提交就是指针所指提交。
    Clean,

    /// 检出的提交与指针所指提交不同。
    Updated,

    /// 子模块指针处于合并冲突中。
    Unmerged,
}

impl From<SubmoduleState> for FfiSubmoduleState {
    fn from(state: SubmoduleState) -> Self {
        match state {
            SubmoduleState::Unknown => Self::Unknown,
            SubmoduleState::Uninitialized => Self::Uninitialized,
            SubmoduleState::Clean => Self::Clean,
            SubmoduleState::Updated => Self::Updated,
            SubmoduleState::Unmerged => Self::Unmerged,
        }
    }
}

impl From<FfiSubmoduleState> for SubmoduleState {
    fn from(state: FfiSubmoduleState) -> Self {
        match state {
            FfiSubmoduleState::Unknown => Self::Unknown,
            FfiSubmoduleState::Uninitialized => Self::Uninitialized,
            FfiSubmoduleState::Clean => Self::Clean,
            FfiSubmoduleState::Updated => Self::Updated,
            FfiSubmoduleState::Unmerged => Self::Unmerged,
        }
    }
}

/// 子模块配置不完整原因的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSubmoduleProblem {
    /// 索引里有子模块指针，`.gitmodules` 里没有对应段。
    MissingConfiguration,

    /// `.gitmodules` 里有这一段，索引里没有子模块指针。
    MissingPointer,
}

impl From<SubmoduleProblem> for FfiSubmoduleProblem {
    fn from(problem: SubmoduleProblem) -> Self {
        match problem {
            SubmoduleProblem::MissingConfiguration => Self::MissingConfiguration,
            SubmoduleProblem::MissingPointer => Self::MissingPointer,
        }
    }
}

impl From<FfiSubmoduleProblem> for SubmoduleProblem {
    fn from(problem: FfiSubmoduleProblem) -> Self {
        match problem {
            FfiSubmoduleProblem::MissingConfiguration => Self::MissingConfiguration,
            FfiSubmoduleProblem::MissingPointer => Self::MissingPointer,
        }
    }
}

/// 子模块记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiSubmodule {
    /// `submodule.<名称>` 段的名称；缺少配置时取路径。
    pub name: String,

    /// 子模块在父仓库里的相对路径。
    pub path: String,

    /// `.gitmodules` 里的设置。
    pub shared: Option<FfiSubmoduleSettings>,

    /// 仓库本地配置里的设置。
    pub local: Option<FfiSubmoduleSettings>,

    /// 索引里子模块指针所指的提交。
    pub pointer: Option<String>,

    /// 子模块里检出的提交。
    pub checked_out: Option<String>,

    /// 检出状态。
    pub state: FfiSubmoduleState,

    /// 配置不完整的原因。
    pub problem: Option<FfiSubmoduleProblem>,

    /// 本地配置地址与 `.gitmodules` 不一致，需要同步。
    pub needs_synchronizing: bool,
}

impl From<Submodule> for FfiSubmodule {
    fn from(submodule: Submodule) -> Self {
        Self {
            name: submodule.name,
            path: submodule.path,
            shared: submodule.shared.map(Into::into),
            local: submodule.local.map(Into::into),
            pointer: submodule.pointer,
            checked_out: submodule.checked_out,
            state: submodule.state.into(),
            problem: submodule.problem.map(Into::into),
            needs_synchronizing: submodule.needs_synchronizing,
        }
    }
}

impl From<FfiSubmodule> for Submodule {
    fn from(submodule: FfiSubmodule) -> Self {
        Self {
            name: submodule.name,
            path: submodule.path,
            shared: submodule.shared.map(Into::into),
            local: submodule.local.map(Into::into),
            pointer: submodule.pointer,
            checked_out: submodule.checked_out,
            state: submodule.state.into(),
            problem: submodule.problem.map(Into::into),
            needs_synchronizing: submodule.needs_synchronizing,
        }
    }
}

/// 子模块工作区概况的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiSubmoduleSummary {
    /// 子模块工作区里有变化的文件数。
    pub changes: u64,

    /// 检出的提交领先指针的提交数。
    pub ahead: u64,

    /// 检出的提交落后指针的提交数。
    pub behind: u64,
}

impl From<SubmoduleSummary> for FfiSubmoduleSummary {
    fn from(summary: SubmoduleSummary) -> Self {
        Self {
            changes: summary.changes,
            ahead: summary.ahead,
            behind: summary.behind,
        }
    }
}

impl From<FfiSubmoduleSummary> for SubmoduleSummary {
    fn from(summary: FfiSubmoduleSummary) -> Self {
        Self {
            changes: summary.changes,
            ahead: summary.ahead,
            behind: summary.behind,
        }
    }
}

/// 子模块可检出分支或标签的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiSubmoduleRevision {
    /// 完整引用名，如 `refs/heads/main`、`refs/tags/v1.0`。
    pub reference: String,

    /// 是否为当前检出的版本。
    pub is_current: bool,
}

impl From<SubmoduleRevision> for FfiSubmoduleRevision {
    fn from(revision: SubmoduleRevision) -> Self {
        Self {
            reference: revision.reference,
            is_current: revision.is_current,
        }
    }
}

impl From<FfiSubmoduleRevision> for SubmoduleRevision {
    fn from(revision: FfiSubmoduleRevision) -> Self {
        Self {
            reference: revision.reference,
            is_current: revision.is_current,
        }
    }
}

/// 子模块配置作用域的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSubmoduleConfigurationScope {
    /// `.gitmodules` 共享配置。
    Shared,

    /// 仓库本地配置。
    Local,
}

impl From<FfiSubmoduleConfigurationScope> for SubmoduleConfigurationScope {
    fn from(scope: FfiSubmoduleConfigurationScope) -> Self {
        match scope {
            FfiSubmoduleConfigurationScope::Shared => Self::Shared,
            FfiSubmoduleConfigurationScope::Local => Self::Local,
        }
    }
}

/// 子模块可修改选项的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSubmoduleOption {
    /// `fetchRecurseSubmodules`。
    FetchRecurseSubmodules,

    /// `ignore`。
    Ignore,

    /// `update`。
    Update,
}

impl From<FfiSubmoduleOption> for SubmoduleOption {
    fn from(option: FfiSubmoduleOption) -> Self {
        match option {
            FfiSubmoduleOption::FetchRecurseSubmodules => Self::FetchRecurseSubmodules,
            FfiSubmoduleOption::Ignore => Self::Ignore,
            FfiSubmoduleOption::Update => Self::Update,
        }
    }
}

/// `.gitmodules` 文件状态快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSubmoduleFileState {
    /// 索引里 stage 0 的 “模式 对象” 记录。
    pub staged: Option<String>,

    /// 工作区文件字节内容。
    pub content: Option<Vec<u8>>,

    /// 工作区中的全部配置项。
    pub entries: Vec<FfiConfigEntry>,
}

impl From<SubmoduleFileState> for FfiSubmoduleFileState {
    fn from(file: SubmoduleFileState) -> Self {
        Self {
            staged: file.staged,
            content: file.content,
            entries: file.entries.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<FfiSubmoduleFileState> for SubmoduleFileState {
    fn from(file: FfiSubmoduleFileState) -> Self {
        Self {
            staged: file.staged,
            content: file.content,
            entries: file
                .entries
                .into_iter()
                .map(config_entry_from_ffi)
                .collect(),
        }
    }
}

/// 添加子模块撤销记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSubmoduleAddition {
    /// 子模块相对路径。
    pub path: String,

    /// 添加之前的 `.gitmodules`。
    pub file: FfiSubmoduleFileState,
}

impl From<SubmoduleAddition> for FfiSubmoduleAddition {
    fn from(addition: SubmoduleAddition) -> Self {
        Self {
            path: addition.path,
            file: addition.file.into(),
        }
    }
}

impl From<FfiSubmoduleAddition> for SubmoduleAddition {
    fn from(addition: FfiSubmoduleAddition) -> Self {
        Self {
            path: addition.path,
            file: addition.file.into(),
        }
    }
}

/// 删除子模块时会一起删掉的工作区类别 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSubmoduleRemovalWorktree {
    /// 检出的子模块仓库。
    Repository {
        /// 子模块 Git 目录的绝对路径。
        git_directory: String,
    },

    /// 未检出子模块留下的空目录。
    Directory,
}

impl From<SubmoduleRemovalWorktree> for FfiSubmoduleRemovalWorktree {
    fn from(worktree: SubmoduleRemovalWorktree) -> Self {
        match worktree {
            SubmoduleRemovalWorktree::Repository { git_directory } => {
                Self::Repository { git_directory }
            }
            SubmoduleRemovalWorktree::Directory => Self::Directory,
        }
    }
}

impl From<FfiSubmoduleRemovalWorktree> for SubmoduleRemovalWorktree {
    fn from(worktree: FfiSubmoduleRemovalWorktree) -> Self {
        match worktree {
            FfiSubmoduleRemovalWorktree::Repository { git_directory } => {
                Self::Repository { git_directory }
            }
            FfiSubmoduleRemovalWorktree::Directory => Self::Directory,
        }
    }
}

/// 删除子模块撤销记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSubmoduleRemoval {
    /// 子模块名称。
    pub name: String,

    /// 子模块相对路径。
    pub path: String,

    /// 索引里的子模块指针。
    pub pointer: Option<String>,

    /// 删除之前的 `.gitmodules`。
    pub file: FfiSubmoduleFileState,

    /// 仓库本地配置里的子模块段。
    pub local_settings: Vec<FfiConfigEntry>,

    /// 会一起删掉的工作区。
    pub worktree: Option<FfiSubmoduleRemovalWorktree>,
}

impl From<SubmoduleRemoval> for FfiSubmoduleRemoval {
    fn from(removal: SubmoduleRemoval) -> Self {
        Self {
            name: removal.name,
            path: removal.path,
            pointer: removal.pointer,
            file: removal.file.into(),
            local_settings: removal.local_settings.into_iter().map(Into::into).collect(),
            worktree: removal.worktree.map(Into::into),
        }
    }
}

impl From<FfiSubmoduleRemoval> for SubmoduleRemoval {
    fn from(removal: FfiSubmoduleRemoval) -> Self {
        Self {
            name: removal.name,
            path: removal.path,
            pointer: removal.pointer,
            file: removal.file.into(),
            local_settings: removal
                .local_settings
                .into_iter()
                .map(config_entry_from_ffi)
                .collect(),
            worktree: removal.worktree.map(Into::into),
        }
    }
}

/// 修改本地配置子模块设置撤销记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSubmoduleSettingChange {
    /// 写入用的键。
    pub key: String,

    /// 修改之前的值。
    pub previous: Option<String>,

    /// 修改之后的值。
    pub current: Option<String>,
}

impl From<SubmoduleSettingChange> for FfiSubmoduleSettingChange {
    fn from(change: SubmoduleSettingChange) -> Self {
        Self {
            key: change.key,
            previous: change.previous,
            current: change.current,
        }
    }
}

impl From<FfiSubmoduleSettingChange> for SubmoduleSettingChange {
    fn from(change: FfiSubmoduleSettingChange) -> Self {
        Self {
            key: change.key,
            previous: change.previous,
            current: change.current,
        }
    }
}

/// 子模块 HEAD 位置的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSubmoduleHead {
    /// 停在分支上。
    Branch {
        /// 分支短名。
        name: String,
    },

    /// 分离 HEAD。
    Detached {
        /// 检出的提交。
        commit: String,
    },
}

impl From<SubmoduleHead> for FfiSubmoduleHead {
    fn from(head: SubmoduleHead) -> Self {
        match head {
            SubmoduleHead::Branch(name) => Self::Branch { name },
            SubmoduleHead::Detached(commit) => Self::Detached { commit },
        }
    }
}

impl From<FfiSubmoduleHead> for SubmoduleHead {
    fn from(head: FfiSubmoduleHead) -> Self {
        match head {
            FfiSubmoduleHead::Branch { name } => Self::Branch(name),
            FfiSubmoduleHead::Detached { commit } => Self::Detached(commit),
        }
    }
}

/// 子模块版本检出撤销记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSubmoduleCheckout {
    /// 子模块相对路径。
    pub path: String,

    /// 检出之前的 HEAD。
    pub previous: FfiSubmoduleHead,

    /// 检出之后应有的 HEAD。
    pub current: FfiSubmoduleHead,
}

impl From<SubmoduleCheckout> for FfiSubmoduleCheckout {
    fn from(checkout: SubmoduleCheckout) -> Self {
        Self {
            path: checkout.path,
            previous: checkout.previous.into(),
            current: checkout.current.into(),
        }
    }
}

impl From<FfiSubmoduleCheckout> for SubmoduleCheckout {
    fn from(checkout: FfiSubmoduleCheckout) -> Self {
        Self {
            path: checkout.path,
            previous: checkout.previous.into(),
            current: checkout.current.into(),
        }
    }
}

/// 子模块服务与撤销操作失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiSubmoduleError {
    /// 父仓库的 Git 目录里已有同名子模块的 Git 目录。
    GitDirectoryExists {
        /// 冲突的子模块名称或路径。
        name: String,
    },

    /// 子模块里有本地改动。
    LocalModifications,

    /// 新名称已被占用。
    NameInUse {
        /// 冲突的名称。
        name: String,
    },

    /// 修复缺少配置的子模块时找不到远端地址。
    MissingRemoteUrl,

    /// 仓库现状已不是记录时的状态。
    RepositoryChanged,

    /// 工作区里有找不回的内容或未跟踪文件阻塞恢复。
    UntrackedFiles,

    /// 索引里有未解决的冲突。
    UnresolvedConflicts,

    /// 结构化 Git 输出格式不符合预期。
    MalformedOutput {
        /// 出错的读取命令上下文。
        command: String,
    },

    /// Git 命令执行或 SSH 传输层错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },

    /// 仓库文件读写或路径检查错误。
    File {
        /// 底层文件操作错误。
        error: FfiRepositoryFileError,
    },
}

impl fmt::Display for FfiSubmoduleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GitDirectoryExists { name } => {
                write!(formatter, "submodule git directory already exists: {name}")
            }

            Self::LocalModifications => formatter.write_str("submodule has local modifications"),

            Self::NameInUse { name } => write!(formatter, "submodule name already in use: {name}"),

            Self::MissingRemoteUrl => formatter.write_str("missing submodule remote URL"),

            Self::RepositoryChanged => formatter.write_str("repository changed since action"),

            Self::UntrackedFiles => formatter.write_str("untracked files block restoration"),

            Self::UnresolvedConflicts => formatter.write_str("unresolved conflicts in index"),

            Self::MalformedOutput { command } => {
                write!(formatter, "malformed output ({command})")
            }

            Self::Execution { error } => error.fmt(formatter),

            Self::File { error } => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FfiSubmoduleError {}

impl From<SubmoduleServiceError> for FfiSubmoduleError {
    fn from(error: SubmoduleServiceError) -> Self {
        match error {
            SubmoduleServiceError::GitDirectoryExists { name } => Self::GitDirectoryExists { name },

            SubmoduleServiceError::LocalModifications => Self::LocalModifications,

            SubmoduleServiceError::NameInUse(name) => Self::NameInUse { name },

            SubmoduleServiceError::MissingRemoteUrl => Self::MissingRemoteUrl,

            SubmoduleServiceError::RepositoryChanged => Self::RepositoryChanged,

            SubmoduleServiceError::UntrackedFiles => Self::UntrackedFiles,

            SubmoduleServiceError::UnresolvedConflicts => Self::UnresolvedConflicts,

            SubmoduleServiceError::MalformedOutput(command) => Self::MalformedOutput { command },

            SubmoduleServiceError::Execution(error) => Self::Execution {
                error: error.into(),
            },

            SubmoduleServiceError::File(error) => Self::File {
                error: error.into(),
            },

            SubmoduleServiceError::Internal(diagnostic) => Self::Execution {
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
        }
    }
}

/// 解析子模块 `fetchRecurseSubmodules` 配置值。
#[uniffi::export]
pub fn ffi_parse_submodule_fetch_mode(config_value: String) -> Option<FfiSubmoduleFetchMode> {
    submodules::parse_fetch_mode(&config_value).map(Into::into)
}

/// 解析子模块 `ignore` 配置值。
#[uniffi::export]
pub fn ffi_parse_submodule_ignore_mode(config_value: String) -> Option<FfiSubmoduleIgnoreMode> {
    submodules::parse_ignore_mode(&config_value).map(Into::into)
}

/// 解析子模块 `update` 配置值。
#[uniffi::export]
pub fn ffi_parse_submodule_update_strategy(
    config_value: String,
) -> Option<FfiSubmoduleUpdateStrategy> {
    submodules::parse_update_strategy(&config_value).map(Into::into)
}

/// 读取父仓库全部子模块，按路径自然顺序排序。
#[uniffi::export]
pub async fn ffi_submodules_list(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiSubmodule>, FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::list(&core, cancel)
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    })
    .await
}

/// 读取已检出子模块的工作区概况。
#[uniffi::export]
pub async fn ffi_submodules_summary(
    runner: Arc<FfiGitRunner>,
    path: String,
    state: FfiSubmoduleState,
    pointer: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiSubmoduleSummary, FfiSubmoduleError> {
    let core_state: SubmoduleState = state.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::summary(&core, &path, core_state, pointer.as_deref(), cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 读取子模块仓库远端地址（优先 `origin`）。
#[uniffi::export]
pub async fn ffi_submodules_remote_url(
    runner: Arc<FfiGitRunner>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::remote_url(&core, &path, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 读取子模块里可检出的本地分支与标签。
#[uniffi::export]
pub async fn ffi_submodules_revisions(
    runner: Arc<FfiGitRunner>,
    path: String,
    checked_out: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiSubmoduleRevision>, FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::revisions(&core, &path, checked_out.as_deref(), cancel)
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    })
    .await
}

/// 读取子模块里称呼指定提交的名字。
#[uniffi::export]
pub async fn ffi_submodules_revision_name(
    runner: Arc<FfiGitRunner>,
    path: String,
    commit: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::revision_name(&core, &path, &commit, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 本仓库作为子模块时读取父仓库工作区绝对路径。
#[uniffi::export]
pub async fn ffi_submodules_superproject(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::superproject(&core, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 添加子模块并透传克隆进度。
#[uniffi::export]
pub async fn ffi_submodules_add(
    runner: Arc<FfiGitRunner>,
    url: String,
    path: String,
    reuses_git_directory: bool,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::add(&core, &url, &path, reuses_git_directory, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 删除父仓库 Git 目录里指定名称的子模块 Git 目录。
#[uniffi::export]
pub async fn ffi_submodules_remove_git_directory(
    runner: Arc<FfiGitRunner>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::remove_git_directory(&core, &name, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 初始化指定路径列表的子模块。
#[uniffi::export]
pub async fn ffi_submodules_initialize(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::initialize(&core, &paths, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 更新子模块并透传克隆与检出进度。
#[uniffi::export]
pub async fn ffi_submodules_update(
    runner: Arc<FfiGitRunner>,
    paths: Option<Vec<String>>,
    recursive: bool,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::update(&core, paths.as_deref(), recursive, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 同步子模块地址。
#[uniffi::export]
pub async fn ffi_submodules_synchronize(
    runner: Arc<FfiGitRunner>,
    paths: Option<Vec<String>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::synchronize(&core, paths.as_deref(), cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 修改子模块地址。
#[uniffi::export]
pub async fn ffi_submodules_set_url(
    runner: Arc<FfiGitRunner>,
    name: String,
    url: String,
    scope: FfiSubmoduleConfigurationScope,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_scope: SubmoduleConfigurationScope = scope.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::set_url(&core, &name, &url, core_scope, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 修改或删除子模块的一个选项。
#[uniffi::export]
pub async fn ffi_submodules_set_option(
    runner: Arc<FfiGitRunner>,
    name: String,
    option: FfiSubmoduleOption,
    value: Option<String>,
    scope: FfiSubmoduleConfigurationScope,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_option: SubmoduleOption = option.into();
    let core_scope: SubmoduleConfigurationScope = scope.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::set_option(
            &core,
            &name,
            core_option,
            value.as_deref(),
            core_scope,
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 在子模块里获取全部远端。
#[uniffi::export]
pub async fn ffi_submodules_fetch(
    runner: Arc<FfiGitRunner>,
    path: String,
    prunes: bool,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::fetch(&core, &path, prunes, core_sink, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在子模块里检出指定分支或标签。
#[uniffi::export]
pub async fn ffi_submodules_checkout(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: FfiSubmoduleRevision,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_revision: SubmoduleRevision = revision.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::checkout(&core, &path, &core_revision, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 移动子模块到新路径，并按需重命名子模块。
#[uniffi::export]
pub async fn ffi_submodules_move(
    runner: Arc<FfiGitRunner>,
    name: String,
    path: String,
    new_path: String,
    renames_submodule: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::move_submodule(&core, &name, &path, &new_path, renames_submodule, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 修改子模块名称。
#[uniffi::export]
pub async fn ffi_submodules_rename(
    runner: Arc<FfiGitRunner>,
    name: String,
    path: String,
    new_name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::rename(&core, &name, &path, &new_name, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 删除子模块。
#[uniffi::export]
pub async fn ffi_submodules_delete(
    runner: Arc<FfiGitRunner>,
    name: String,
    path: String,
    problem: Option<FfiSubmoduleProblem>,
    keeps_working_tree: bool,
    force: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_problem: Option<SubmoduleProblem> = problem.map(Into::into);
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::delete(
            &core,
            &name,
            &path,
            core_problem,
            keeps_working_tree,
            force,
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 修复配置不完整的子模块。
#[uniffi::export]
pub async fn ffi_submodules_repair(
    runner: Arc<FfiGitRunner>,
    name: String,
    path: String,
    problem: Option<FfiSubmoduleProblem>,
    shared_url: Option<String>,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_problem: Option<SubmoduleProblem> = problem.map(Into::into);
    let core_sink = wrap_operation_sink(sink);
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::repair(
            &core,
            &name,
            &path,
            core_problem,
            shared_url.as_deref(),
            core_sink,
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 添加子模块之前记下 `.gitmodules` 快照。
#[uniffi::export]
pub async fn ffi_submodules_addition_record(
    runner: Arc<FfiGitRunner>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiSubmoduleAddition, FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::addition_record(&core, &path, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 撤销添加子模块。
#[uniffi::export]
pub async fn ffi_submodules_undo_add(
    runner: Arc<FfiGitRunner>,
    addition: FfiSubmoduleAddition,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_addition: SubmoduleAddition = addition.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::undo_add(&core, &core_addition, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 删除子模块之前记下撤销所需的快照。
#[uniffi::export]
pub async fn ffi_submodules_removal_record(
    runner: Arc<FfiGitRunner>,
    name: String,
    path: String,
    keeps_working_tree: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiSubmoduleRemoval, FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::removal_record(&core, &name, &path, keeps_working_tree, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 撤销删除子模块。
#[uniffi::export]
pub async fn ffi_submodules_undo_delete(
    runner: Arc<FfiGitRunner>,
    removal: FfiSubmoduleRemoval,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_removal: SubmoduleRemoval = removal.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::undo_delete(&core, &core_removal, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 撤销移动子模块。
#[uniffi::export]
pub async fn ffi_submodules_undo_move(
    runner: Arc<FfiGitRunner>,
    name: String,
    path: String,
    new_path: String,
    renames_submodule: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::undo_move(&core, &name, &path, &new_path, renames_submodule, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 撤销子模块改名。
#[uniffi::export]
pub async fn ffi_submodules_undo_rename(
    runner: Arc<FfiGitRunner>,
    name: String,
    path: String,
    new_name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::undo_rename(&core, &name, &path, &new_name, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 修改本地配置里的子模块地址之前记下原值；未改变时返回 `None`。
#[uniffi::export]
pub async fn ffi_submodules_local_url_change(
    runner: Arc<FfiGitRunner>,
    name: String,
    url: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<FfiSubmoduleSettingChange>, FfiSubmoduleError> {
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::local_url_change(&core, &name, &url, cancel)
            .await
            .map(|change| change.map(Into::into))
            .map_err(Into::into)
    })
    .await
}

/// 修改或删除本地配置里子模块选项之前记下原值；未改变时返回 `None`。
#[uniffi::export]
pub async fn ffi_submodules_local_option_change(
    runner: Arc<FfiGitRunner>,
    name: String,
    option: FfiSubmoduleOption,
    value: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<FfiSubmoduleSettingChange>, FfiSubmoduleError> {
    let core_option: SubmoduleOption = option.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::local_option_change(&core, &name, core_option, value.as_deref(), cancel)
            .await
            .map(|change| change.map(Into::into))
            .map_err(Into::into)
    })
    .await
}

/// 撤销修改本地配置里的子模块设置。
#[uniffi::export]
pub async fn ffi_submodules_undo_setting_change(
    runner: Arc<FfiGitRunner>,
    change: FfiSubmoduleSettingChange,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_change: SubmoduleSettingChange = change.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::undo_setting_change(&core, &core_change, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在子模块里检出版本之前记下撤销记录。
#[uniffi::export]
pub async fn ffi_submodules_checkout_record(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: FfiSubmoduleRevision,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiSubmoduleCheckout, FfiSubmoduleError> {
    let core_revision: SubmoduleRevision = revision.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::checkout_record(&core, &path, &core_revision, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 撤销在子模块里检出版本。
#[uniffi::export]
pub async fn ffi_submodules_undo_checkout(
    runner: Arc<FfiGitRunner>,
    checkout: FfiSubmoduleCheckout,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiSubmoduleError> {
    let core_checkout: SubmoduleCheckout = checkout.into();
    let cancel = cancel_token.inner();

    run_submodule_task(runner.inner().clone(), move |core| async move {
        submodules::undo_checkout(&core, &core_checkout, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度子模块任务并统一映射调度异常。
async fn run_submodule_task<T, F, Fut>(runner: GitRunner, action: F) -> Result<T, FfiSubmoduleError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiSubmoduleError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(SubmoduleServiceError::Internal(format!("submodule task failed: {error}")).into())
        })
}

/// 将 `FfiConfigEntry` 转换为核心配置项结构体。
fn config_entry_from_ffi(entry: FfiConfigEntry) -> ConfigEntry {
    ConfigEntry {
        key: entry.key,
        value: entry.value,
    }
}
