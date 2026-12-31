//! 跨平台 Git 执行层：命令分类、错误分类、本机队列、不可变读取缓存、本机认证会话与统一执行器。

use std::sync::{Arc, Mutex, MutexGuard};

use crate::process::OutputMode;
use crate::ssh::config::default_ssh_executable;

pub mod auth;
pub mod cache;
pub mod cat_file;
pub mod command;
pub mod error;
pub mod queue;
pub mod runner;

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;

pub use auth::LocalAuthSession;
pub use cache::{
    DEFAULT_IMMUTABLE_CACHE_BYTES, DEFAULT_IMMUTABLE_CACHE_COUNT, ImmutableReadCache,
    ImmutableReadKey,
};
pub use cat_file::{
    CachedBlobLookup, CatFileBatchError, MalformedCatFileBatch, blob_cache_key,
    lookup_blobs_cached, parse_cat_file_batch_objects, read_blobs_cached,
};
pub use command::{
    COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, LOG_OPTIONS, build_credential_scope_options,
    git_command_index, git_command_name, global_git_options, is_full_object_id, is_git_read_only,
    is_valid_object_id, requires_local_authentication,
};
pub use error::{GitCommandResult, GitError, GitErrorKind, GitExecutionError, classify_git_error};
pub use queue::{
    DEFAULT_MAX_LOCAL_COMMANDS, LocalOperationQueue, LocalQuotaPermit, local_repo_lock_key,
    local_repo_lock_key_with,
};
pub use runner::{GitRunner, GitRuntime, GitWriteTransaction, WriteTransactionHandle};

/// Git 仓库所在位置，严格区分本机工作区与远端 SSH 主机上的工作区。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GitLocation {
    /// 本机文件系统上的仓库目录。
    Local {
        /// 工作区路径。
        path: String,
    },

    /// 远端 SSH 主机上的仓库目录。
    Remote {
        /// 用户 SSH 配置中的主机别名。
        host: String,

        /// 远端工作区绝对路径。
        path: String,
    },
}

impl GitLocation {
    /// 返回工作区路径切片。
    pub fn path(&self) -> &str {
        match self {
            Self::Local { path } | Self::Remote { path, .. } => path,
        }
    }

    /// 若为远端位置则返回主机别名；本机位置返回 `None`。
    pub fn host(&self) -> Option<&str> {
        match self {
            Self::Local { .. } => None,
            Self::Remote { host, .. } => Some(host.as_str()),
        }
    }

    /// 返回用于展示与询问界面的位置表示（远端带 `<host>:` 前缀）。
    pub fn display_path(&self) -> String {
        match self {
            Self::Local { path } => path.clone(),
            Self::Remote { host, path } => format!("{host}:{path}"),
        }
    }
}

/// 流式输出的数据块事件；块边界不代表文本行或 UTF-8 字符边界。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitOutputEvent {
    /// 来自标准输出的数据分片。
    Stdout(Vec<u8>),

    /// 来自标准错误的数据分片。
    Stderr(Vec<u8>),
}

/// 一次 Git 命令执行期间向外部发射的可观察事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitOperationEvent {
    /// 命令已取得并发槽位并开始执行。
    Started,

    /// 标准输出或标准错误增量分片。
    Output(GitOutputEvent),
}

/// Git 命令执行事件实时接收端接口。
pub trait GitOperationSink: Send + Sync {
    /// 接收一条命令状态或输出事件。
    fn on_event(&self, event: GitOperationEvent);
}

/// 单次 Git 执行的可选控制选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitExecutionOptions {
    /// 视为调用成功的退出码列表。
    pub accepted_exit_codes: Vec<i32>,

    /// 标准输出收集模式（内存缓冲或纯流式）。
    pub output_mode: OutputMode,

    /// 是否允许本次执行在认证或签名回调时向用户弹出交互界面。
    pub allows_interaction: bool,
}

impl Default for GitExecutionOptions {
    fn default() -> Self {
        Self {
            accepted_exit_codes: vec![0],
            output_mode: OutputMode::Buffered,
            allows_interaction: true,
        }
    }
}

/// 本机 Git 执行所需的程序路径与环境变量配置；不内置平台写死路径。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LocalGitSettings {
    /// 本机 `git` 可执行文件路径；为空时回退按 `PATH` 解析 `"git"`。
    pub git_executable: String,

    /// 可选覆盖的本机 `ssh` 可执行文件路径；缺失时回退平台默认 `ssh`。
    pub ssh_executable: Option<String>,

    /// 可选的本机 `spooky-callback` 可执行文件路径；缺失时仅无回调命令可执行。
    pub callback_executable: Option<String>,

    /// 注入本机 Git 子进程的环境变量列表（如登录 shell 与自定义配置）。
    pub environment_variables: Vec<(String, String)>,
}

impl LocalGitSettings {
    /// 返回生效的本机 `git` 可执行文件字符串，空配置时回退 `"git"`。
    pub fn effective_git_executable(&self) -> &str {
        if self.git_executable.is_empty() {
            "git"
        } else {
            &self.git_executable
        }
    }

    /// 返回生效的本机 `ssh` 可执行文件路径，未指定或为空时回退平台默认实现。
    pub fn effective_ssh_executable(&self) -> String {
        self.ssh_executable
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(default_ssh_executable)
    }
}

/// 移进废纸篓的一项文件或目录，撤销时据此移回原处。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashedItem {
    /// 原来的工作区绝对路径。
    pub path: String,

    /// 在废纸篓中的绝对路径；未知时为 `None`。
    pub location: Option<String>,
}

/// 写操作期间收集的废纸篓记录，跨派生执行器共享。
#[derive(Clone, Debug, Default)]
pub struct TrashLog {
    /// 按移入顺序排列的废纸篓记录列表。
    items: Arc<Mutex<Vec<TrashedItem>>>,
}

impl TrashLog {
    /// 创建空的废纸篓记录。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一批移入废纸篓的条目。
    pub fn append(&self, items: impl IntoIterator<Item = TrashedItem>) {
        lock_mutex(&self.items).extend(items);
    }

    /// 返回当前已记录的全部条目快照。
    pub fn items(&self) -> Vec<TrashedItem> {
        lock_mutex(&self.items).clone()
    }
}

/// 推送单个远端引用的结果分类，由 `push --porcelain` 行的状态标志得出。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PushResult {
    /// 远端原本不存在该引用，推送新建了它（标志 `*`）。
    Created,

    /// 远端原本存在该引用，推送将其更新为新对象（标志为空格或 `+`）。
    Updated,

    /// 远端引用已经指向目标对象，推送未产生改动（标志 `=`）。
    UpToDate,
}

impl PushResult {
    /// 根据 Git `push --porcelain` 输出行首标志字符解析推送结果。
    pub fn from_flag(flag: &str) -> Option<Self> {
        match flag {
            "*" => Some(Self::Created),
            " " | "+" => Some(Self::Updated),
            "=" => Some(Self::UpToDate),
            _ => None,
        }
    }
}

/// 写操作期间收集的一条远端引用推送记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushLogEntry {
    /// 远端名称。
    pub remote: String,

    /// Git 协议中的状态标志字符串。
    pub flag: String,

    /// 目标完整引用名称，如 `refs/heads/main`。
    pub reference: String,

    /// 推送或更新前的旧对象标识。
    pub old_object: Option<String>,

    /// 推送或更新后的新对象标识。
    pub new_object: Option<String>,

    /// 推送源引用名称。
    pub source: Option<String>,

    /// 推送结果摘要说明原文。
    pub summary: Option<String>,
}

/// 写操作期间收集的远端推送结果日志，供撤销发布时查询是否新建了远端引用。
#[derive(Clone, Debug, Default)]
pub struct PushLog {
    /// 按推送先后排列的记录列表。
    entries: Arc<Mutex<Vec<PushLogEntry>>>,
}

impl PushLog {
    /// 创建空的推送日志。
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一批远端引用推送条目。
    pub fn record(&self, entries: impl IntoIterator<Item = PushLogEntry>) {
        lock_mutex(&self.entries).extend(entries);
    }

    /// 查询最近一次推送到指定 `remote` 时 `reference` 的结果；未推送过时返回 `None`。
    pub fn result_of(&self, reference: &str, remote: &str) -> Option<PushResult> {
        let guard = lock_mutex(&self.entries);

        guard
            .iter()
            .rev()
            .find(|entry| entry.remote == remote && entry.reference == reference)
            .and_then(|entry| PushResult::from_flag(&entry.flag))
    }

    /// 返回当前已记录的全部推送条目快照。
    pub fn entries(&self) -> Vec<PushLogEntry> {
        lock_mutex(&self.entries).clone()
    }
}

/// 统一恢复中毒互斥锁，保证日志记录读写不会二次崩溃。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
