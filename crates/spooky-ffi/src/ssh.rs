//! 跨平台 SSH 连接状态机、运行时注册表与远端操作接口的 UniFFI 导出层。

use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use spooky_core::callback::CallbackHandler;
use spooky_core::files::RepositoryFileError;
use spooky_core::ssh::{
    RemoteCommandResult, RemoteFileRecord, RemoteHostEnvironment, RemoteRecoverySnapshot,
    RemoteRepositoryInfo, RemoteTrashProgram, SshConfig, SshConnection, SshConnectionState,
    SshError, SshErrorKind, SshHostCommand, SshOperationError, SshOperationEvent, SshOperationSink,
    SshOutputCompression, SshRuntime, SshStateObserver, SshStdin, WrapperBundle,
    build_callback_options, build_ssh_options, default_ssh_executable, is_connectable_host_alias,
    parse_file_records, parse_git_executable, parse_host_environment, posix_shell_quote,
};

use crate::callback::{FfiCallbackHandler, FfiCallbackHandlerAdapter};
use crate::files::{FfiRepositoryFileError, FfiRepositoryTrashResult};
use crate::git::{FfiTrashedItem, core_termination_status};
use crate::process::{FfiOutputMode, FfiProcessStdin, FfiTerminationStatus};
use crate::runtime::FfiCancelToken;

/// 用于替代 FFI 元组的通用字符串键值对结构。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiKeyValue {
    /// 键名（例如环境变量名或引用名）。
    pub key: String,

    /// 键对应的字符串值。
    pub value: String,
}

impl From<(String, String)> for FfiKeyValue {
    fn from((key, value): (String, String)) -> Self {
        Self { key, value }
    }
}

impl From<FfiKeyValue> for (String, String) {
    fn from(pair: FfiKeyValue) -> Self {
        (pair.key, pair.value)
    }
}

/// 常驻通道中命令标准输出压缩策略的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSshOutputCompression {
    /// 根据通道实测往返时延与远端压缩能力自动决定。
    Automatic,

    /// 远端支持压缩时始终要求压缩标准输出。
    Always,

    /// 始终禁用标准输出压缩。
    Never,
}

impl From<SshOutputCompression> for FfiSshOutputCompression {
    fn from(mode: SshOutputCompression) -> Self {
        match mode {
            SshOutputCompression::Automatic => Self::Automatic,
            SshOutputCompression::Always => Self::Always,
            SshOutputCompression::Never => Self::Never,
        }
    }
}

impl From<FfiSshOutputCompression> for SshOutputCompression {
    fn from(mode: FfiSshOutputCompression) -> Self {
        match mode {
            FfiSshOutputCompression::Automatic => Self::Automatic,
            FfiSshOutputCompression::Always => Self::Always,
            FfiSshOutputCompression::Never => Self::Never,
        }
    }
}

/// 远端仓库或主机的 SSH 连接生命周期状态的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSshConnectionState {
    /// 正在建立主连接并执行首次体检与包装器部署。
    Connecting,

    /// 主连接与远端会话就绪，可执行命令与回调中继。
    Connected,

    /// 主连接断开后正在尝试重新建立连接。
    Reconnecting,

    /// 连接当前不可用，等待重连或用户排查。
    Unavailable,
}

impl From<SshConnectionState> for FfiSshConnectionState {
    fn from(state: SshConnectionState) -> Self {
        match state {
            SshConnectionState::Connecting => Self::Connecting,
            SshConnectionState::Connected => Self::Connected,
            SshConnectionState::Reconnecting => Self::Reconnecting,
            SshConnectionState::Unavailable => Self::Unavailable,
        }
    }
}

impl From<FfiSshConnectionState> for SshConnectionState {
    fn from(state: FfiSshConnectionState) -> Self {
        match state {
            FfiSshConnectionState::Connecting => Self::Connecting,
            FfiSshConnectionState::Connected => Self::Connected,
            FfiSshConnectionState::Reconnecting => Self::Reconnecting,
            FfiSshConnectionState::Unavailable => Self::Unavailable,
        }
    }
}

/// 远端连接体检、协议解析与基础设施故障细粒度分类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSshErrorKind {
    /// 输入的主机名称不是合法的单个 SSH 配置别名。
    InvalidHost,

    /// 远端工作区路径不是以 `/` 开头的合法绝对路径。
    AbsolutePathRequired,

    /// 尚未在受信任终端确认远端主机指纹。
    UnknownHostKey,

    /// 远端主机指纹与 `known_hosts` 记录不一致。
    ChangedHostKey,

    /// SSH 密钥或代理未能通过远端认证。
    Authentication,

    /// SSH 主连接不可达、被拒绝或已断开。
    Unavailable,

    /// 远端非交互环境中未找到可用的 `git` 可执行文件。
    GitUnavailable,

    /// 远端 Git 版本低于最低要求（`2.41.0`）。
    GitVersion,

    /// 指定的远端路径不存在或不是目录。
    PathUnavailable,

    /// 当前远端用户缺少读取或搜索该目录的权限。
    PathPermission,

    /// 远端系统隐私保护拒绝 SSH 会话访问目录（`Operation not permitted`）。
    DiskAccess,

    /// Git 未将目标目录识别为有效工作区。
    NotWorkingTree,

    /// 状态命令或其输出格式不符合预期。
    StatusFormat,

    /// 远端包装器或回调中继会话部署失败。
    Deployment,

    /// 包装器未返回完整的协议帧或输出格式无效。
    ProtocolFailure,

    /// 已取消本机请求通道，但无法确认远端进程组已终止。
    CancellationUnconfirmed,

    /// 写操作期间断线，需先核对远端仓库状态后再继续写入。
    InterruptedWrite,
}

impl FfiSshErrorKind {
    /// 返回与 `SshErrorKind::as_str` 一致的错误分类标识字符串。
    fn as_str(self) -> &'static str {
        match self {
            Self::InvalidHost => "invalidHost",
            Self::AbsolutePathRequired => "absolutePathRequired",
            Self::UnknownHostKey => "unknownHostKey",
            Self::ChangedHostKey => "changedHostKey",
            Self::Authentication => "authentication",
            Self::Unavailable => "unavailable",
            Self::GitUnavailable => "gitUnavailable",
            Self::GitVersion => "gitVersion",
            Self::PathUnavailable => "pathUnavailable",
            Self::PathPermission => "pathPermission",
            Self::DiskAccess => "diskAccess",
            Self::NotWorkingTree => "notWorkingTree",
            Self::StatusFormat => "statusFormat",
            Self::Deployment => "deployment",
            Self::ProtocolFailure => "protocolFailure",
            Self::CancellationUnconfirmed => "cancellationUnconfirmed",
            Self::InterruptedWrite => "interruptedWrite",
        }
    }
}

impl From<SshErrorKind> for FfiSshErrorKind {
    fn from(kind: SshErrorKind) -> Self {
        match kind {
            SshErrorKind::InvalidHost => Self::InvalidHost,
            SshErrorKind::AbsolutePathRequired => Self::AbsolutePathRequired,
            SshErrorKind::UnknownHostKey => Self::UnknownHostKey,
            SshErrorKind::ChangedHostKey => Self::ChangedHostKey,
            SshErrorKind::Authentication => Self::Authentication,
            SshErrorKind::Unavailable => Self::Unavailable,
            SshErrorKind::GitUnavailable => Self::GitUnavailable,
            SshErrorKind::GitVersion => Self::GitVersion,
            SshErrorKind::PathUnavailable => Self::PathUnavailable,
            SshErrorKind::PathPermission => Self::PathPermission,
            SshErrorKind::DiskAccess => Self::DiskAccess,
            SshErrorKind::NotWorkingTree => Self::NotWorkingTree,
            SshErrorKind::StatusFormat => Self::StatusFormat,
            SshErrorKind::Deployment => Self::Deployment,
            SshErrorKind::ProtocolFailure => Self::ProtocolFailure,
            SshErrorKind::CancellationUnconfirmed => Self::CancellationUnconfirmed,
            SshErrorKind::InterruptedWrite => Self::InterruptedWrite,
        }
    }
}

impl From<FfiSshErrorKind> for SshErrorKind {
    fn from(kind: FfiSshErrorKind) -> Self {
        match kind {
            FfiSshErrorKind::InvalidHost => Self::InvalidHost,
            FfiSshErrorKind::AbsolutePathRequired => Self::AbsolutePathRequired,
            FfiSshErrorKind::UnknownHostKey => Self::UnknownHostKey,
            FfiSshErrorKind::ChangedHostKey => Self::ChangedHostKey,
            FfiSshErrorKind::Authentication => Self::Authentication,
            FfiSshErrorKind::Unavailable => Self::Unavailable,
            FfiSshErrorKind::GitUnavailable => Self::GitUnavailable,
            FfiSshErrorKind::GitVersion => Self::GitVersion,
            FfiSshErrorKind::PathUnavailable => Self::PathUnavailable,
            FfiSshErrorKind::PathPermission => Self::PathPermission,
            FfiSshErrorKind::DiskAccess => Self::DiskAccess,
            FfiSshErrorKind::NotWorkingTree => Self::NotWorkingTree,
            FfiSshErrorKind::StatusFormat => Self::StatusFormat,
            FfiSshErrorKind::Deployment => Self::Deployment,
            FfiSshErrorKind::ProtocolFailure => Self::ProtocolFailure,
            FfiSshErrorKind::CancellationUnconfirmed => Self::CancellationUnconfirmed,
            FfiSshErrorKind::InterruptedWrite => Self::InterruptedWrite,
        }
    }
}

/// 远端命令或体检步骤执行结果的 FFI 表示（参数中携带的 URL 密码已脱敏）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRemoteCommandResult {
    /// 命令参数列表，其中 URL 密码片段已替换为 `[REDACTED]`。
    pub arguments: Vec<String>,

    /// 收集到的标准输出原始字节。
    pub stdout: Vec<u8>,

    /// 收集到的标准错误原始字节。
    pub stderr: Vec<u8>,

    /// 远端或通道进程的结束状态。
    pub termination: Option<FfiTerminationStatus>,

    /// 本次执行是否因取消而中止。
    pub is_cancelled: bool,
}

impl From<RemoteCommandResult> for FfiRemoteCommandResult {
    fn from(result: RemoteCommandResult) -> Self {
        Self {
            arguments: result.arguments,
            stdout: result.stdout,
            stderr: result.stderr,
            termination: result.termination.map(Into::into),
            is_cancelled: result.is_cancelled,
        }
    }
}

impl From<FfiRemoteCommandResult> for RemoteCommandResult {
    fn from(result: FfiRemoteCommandResult) -> Self {
        Self::new(
            result.arguments,
            result.stdout,
            result.stderr,
            result.termination.map(core_termination_status),
            result.is_cancelled,
        )
    }
}

/// 连接记录的最近一次故障快照，用于 `FfiSshConnection::failure()` 返回。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSshErrorInfo {
    /// 错误分类。
    pub kind: FfiSshErrorKind,

    /// 关联的命令执行结果（若有）。
    pub result: Option<FfiRemoteCommandResult>,

    /// 不含用户路径、令牌与命令输出的基础设施诊断信息。
    pub diagnostic: Option<String>,
}

impl From<SshError> for FfiSshErrorInfo {
    fn from(error: SshError) -> Self {
        Self {
            kind: error.kind.into(),
            result: error.result.map(Into::into),
            diagnostic: error.diagnostic,
        }
    }
}

/// 远端连接与传输层错误的 FFI 异常类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiSshError {
    /// SSH 连接建立、体检、部署或传输失败。
    Failed {
        /// 错误分类。
        kind: FfiSshErrorKind,

        /// 关联的命令执行结果（若有）。
        result: Option<FfiRemoteCommandResult>,

        /// 不含用户路径、令牌与命令输出的基础设施诊断信息。
        diagnostic: Option<String>,
    },
}

impl fmt::Display for FfiSshError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed {
                kind, diagnostic, ..
            } => format_ssh_error(formatter, *kind, diagnostic.as_deref()),
        }
    }
}

impl std::error::Error for FfiSshError {}

impl From<SshError> for FfiSshError {
    fn from(error: SshError) -> Self {
        Self::Failed {
            kind: error.kind.into(),
            result: error.result.map(Into::into),
            diagnostic: error.diagnostic,
        }
    }
}

/// 执行远端操作时返回的上层错误，区分 SSH 连接级故障与单条命令失败语义。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiSshOperationError {
    /// SSH 连接、体检、部署或传输协议层面错误。
    Connection {
        /// 错误分类。
        kind: FfiSshErrorKind,

        /// 关联的命令执行结果（若有）。
        result: Option<FfiRemoteCommandResult>,

        /// 不含用户路径、令牌与命令输出的基础设施诊断信息。
        diagnostic: Option<String>,
    },

    /// 命令因协作取消或超时被中止。
    Cancelled {
        /// 中止前已收集到的部分结果。
        result: FfiRemoteCommandResult,
    },

    /// 命令输出超出配置的内存缓冲上限。
    OutputLimitExceeded {
        /// 达到上限前已收集到的部分结果。
        result: FfiRemoteCommandResult,
    },

    /// 进程启动、管道读写或底层 I/O 发生故障。
    IoFailed {
        /// 发生故障前已收集的部分结果。
        result: FfiRemoteCommandResult,

        /// 不含敏感参数的内部 I/O 诊断。
        diagnostic: Option<String>,
    },

    /// 命令已完整运行结束，但返回了未被接受的非零或信号状态。
    CommandFailed {
        /// 包含退出状态与输出的完整结果。
        result: FfiRemoteCommandResult,
    },
}

impl fmt::Display for FfiSshOperationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection {
                kind, diagnostic, ..
            } => format_ssh_error(formatter, *kind, diagnostic.as_deref()),

            Self::Cancelled { .. } => formatter.write_str("remote command cancelled"),

            Self::OutputLimitExceeded { .. } => {
                formatter.write_str("remote command output limit exceeded")
            }

            Self::IoFailed {
                diagnostic: Some(diagnostic),
                ..
            } => write!(formatter, "remote command I/O failed: {diagnostic}"),

            Self::IoFailed {
                diagnostic: None, ..
            } => formatter.write_str("remote command I/O failed"),

            Self::CommandFailed { result } => match result.termination {
                Some(FfiTerminationStatus::Exited(code)) => {
                    write!(formatter, "remote command failed with exit code {code}")
                }

                _ => formatter.write_str("remote command failed"),
            },
        }
    }
}

impl std::error::Error for FfiSshOperationError {}

impl From<SshOperationError> for FfiSshOperationError {
    fn from(error: SshOperationError) -> Self {
        match error {
            SshOperationError::Connection(err) => Self::Connection {
                kind: err.kind.into(),
                result: err.result.map(Into::into),
                diagnostic: err.diagnostic,
            },

            SshOperationError::Cancelled(result) => Self::Cancelled {
                result: result.into(),
            },

            SshOperationError::OutputLimitExceeded(result) => Self::OutputLimitExceeded {
                result: result.into(),
            },

            SshOperationError::IoFailed { result, diagnostic } => Self::IoFailed {
                result: result.into(),
                diagnostic,
            },

            SshOperationError::CommandFailed(result) => Self::CommandFailed {
                result: result.into(),
            },
        }
    }
}

/// 经过远端体检确认的服务器工作区身份的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRemoteRepository {
    /// 用户 SSH 配置中的主机别名。
    pub host: String,

    /// Git 返回的工作区规范根路径。
    pub path: String,
}

impl From<RemoteRepositoryInfo> for FfiRemoteRepository {
    fn from(info: RemoteRepositoryInfo) -> Self {
        Self {
            host: info.host,
            path: info.path,
        }
    }
}

/// 远端主机废纸篓程序及其调用方式的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiRemoteTrashProgram {
    /// macOS 系统自带的 `/usr/bin/trash`。
    MacOs,

    /// GLib 的 `gio` 可执行文件绝对路径。
    Gio {
        /// `gio` 可执行文件路径。
        program: String,
    },

    /// `trash-cli` 的 `trash-put` 可执行文件绝对路径。
    TrashPut {
        /// `trash-put` 可执行文件路径。
        program: String,
    },
}

impl From<RemoteTrashProgram> for FfiRemoteTrashProgram {
    fn from(program: RemoteTrashProgram) -> Self {
        match program {
            RemoteTrashProgram::MacOs => Self::MacOs,
            RemoteTrashProgram::Gio(program) => Self::Gio { program },
            RemoteTrashProgram::TrashPut(program) => Self::TrashPut { program },
        }
    }
}

/// 连接体检采集到的远端非交互 shell 环境信息的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRemoteHostEnvironment {
    /// 登录用户的远端主目录绝对路径。
    pub home_directory: String,

    /// 非交互 shell 的 `PATH` 切分结果（保持原有顺序）。
    pub search_path: Vec<String>,

    /// `command -v git` 查找到的 Git 路径。
    pub git_path: Option<String>,

    /// `git --version` 原始输出文本（裁剪首尾空白后）。
    pub git_version: Option<String>,

    /// 检测到的废纸篓程序。
    pub trash: Option<FfiRemoteTrashProgram>,

    /// 非交互环境中已设置但未被 Spooky 清除的 `GIT_*` 变量名列表。
    pub git_variables: Vec<String>,
}

impl From<RemoteHostEnvironment> for FfiRemoteHostEnvironment {
    fn from(environment: RemoteHostEnvironment) -> Self {
        Self {
            home_directory: environment.home_directory,
            search_path: environment.search_path,
            git_path: environment.git_path,
            git_version: environment.git_version,
            trash: environment.trash.map(Into::into),
            git_variables: environment.git_variables,
        }
    }
}

/// 写操作期间断线重连后采集到的远端仓库恢复快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiRemoteRecoverySnapshot {
    /// `git status --porcelain=v2 -z --branch` 原始输出字节。
    pub raw_status_porcelain_v2: Vec<u8>,

    /// `.git/index.lock` 是否存在。
    pub index_locked: bool,

    /// 仓库是否正处于合并状态。
    pub merging: bool,

    /// 仓库是否正处于变基状态。
    pub rebasing: bool,

    /// 核对完成时的 Unix 时间戳（整数秒）。
    pub checked_at_unix_secs: i64,

    /// 核对完成时的 Unix 时间戳（含亚秒小数精度）。
    pub checked_at_unix_secs_f64: f64,

    /// 远端跟踪引用列表，每项以 `FfiKeyValue { key: refname, value: object_id }` 表示。
    pub remote_references: Vec<FfiKeyValue>,
}

impl From<RemoteRecoverySnapshot> for FfiRemoteRecoverySnapshot {
    fn from(snapshot: RemoteRecoverySnapshot) -> Self {
        Self {
            raw_status_porcelain_v2: snapshot.raw_status_porcelain_v2,
            index_locked: snapshot.index_locked,
            merging: snapshot.merging,
            rebasing: snapshot.rebasing,
            checked_at_unix_secs: snapshot.checked_at_unix_secs,
            checked_at_unix_secs_f64: snapshot.checked_at_unix_secs_f64,
            remote_references: snapshot
                .remote_references
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

impl From<FfiRemoteRecoverySnapshot> for RemoteRecoverySnapshot {
    fn from(snapshot: FfiRemoteRecoverySnapshot) -> Self {
        Self {
            raw_status_porcelain_v2: snapshot.raw_status_porcelain_v2,
            index_locked: snapshot.index_locked,
            merging: snapshot.merging,
            rebasing: snapshot.rebasing,
            checked_at_unix_secs: snapshot.checked_at_unix_secs,
            checked_at_unix_secs_f64: snapshot.checked_at_unix_secs_f64,
            remote_references: snapshot
                .remote_references
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// 远端包装器 `read` 子命令为单个路径返回的二进制记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiRemoteFileRecord {
    /// 目标路径不存在。
    Missing,

    /// 文件内容在预算内已随记录一并取回。
    Content {
        /// 文件原始字节内容。
        data: Vec<u8>,

        /// 修改时间（Unix 秒）。
        modified_unix_secs: u64,
    },

    /// 文件大小超出剩余内联预算，仅返回修改时间。
    Oversized {
        /// 修改时间（Unix 秒）。
        modified_unix_secs: u64,
    },
}

impl From<RemoteFileRecord> for FfiRemoteFileRecord {
    fn from(record: RemoteFileRecord) -> Self {
        match record {
            RemoteFileRecord::Missing => Self::Missing,
            RemoteFileRecord::Content {
                data,
                modified_unix_secs,
            } => Self::Content {
                data,
                modified_unix_secs,
            },
            RemoteFileRecord::Oversized { modified_unix_secs } => {
                Self::Oversized { modified_unix_secs }
            }
        }
    }
}

/// 待部署或复用的远端包装器脚本资源包的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWrapperBundle {
    /// 按脚本内容摘要生成的版本化文件名。
    pub filename: String,

    /// 包装器脚本文本字节。
    pub source: Vec<u8>,
}

impl From<FfiWrapperBundle> for WrapperBundle {
    fn from(bundle: FfiWrapperBundle) -> Self {
        Self {
            filename: bundle.filename,
            source: bundle.source,
        }
    }
}

/// 系统 SSH 客户端与远端会话运行配置的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiSshConfig {
    /// 可选覆盖的本机 `ssh` 可执行文件路径，未指定时按平台自动解析。
    pub ssh_executable: Option<String>,

    /// 可选的独立 SSH 配置文件路径（`-F`）。
    pub config_file: Option<String>,

    /// 可选的独立 `known_hosts` 文件路径。
    pub known_hosts_file: Option<String>,

    /// 可选的显式私钥路径（测试隔离密钥）。
    pub identity_file: Option<String>,

    /// 注入到远端执行环境的隔离测试环境变量列表。
    pub remote_environment: Vec<FfiKeyValue>,

    /// 取消远端进程组时 `TERM` 与 `KILL` 之间的宽限毫秒数。
    pub cancellation_grace_ms: u64,

    /// 远端会话看守容忍心跳连续失联的秒数。
    pub heartbeat_tolerance_secs: f64,

    /// 操作结束后看守保留结束标记的秒数。
    pub operation_retention_secs: f64,

    /// 常驻通道中标准输出的压缩策略。
    pub output_compression: FfiSshOutputCompression,

    /// 空闲会话超时秒数。
    pub idle_timeout_secs: u64,

    /// 等待常驻通道就绪帧的超时毫秒数。
    pub readiness_timeout_ms: u64,
}

impl From<FfiSshConfig> for SshConfig {
    fn from(config: FfiSshConfig) -> Self {
        Self {
            ssh_executable: config.ssh_executable,
            config_file: config.config_file,
            known_hosts_file: config.known_hosts_file,
            identity_file: config.identity_file,
            remote_environment: config
                .remote_environment
                .into_iter()
                .map(Into::into)
                .collect(),
            cancellation_grace_ms: config.cancellation_grace_ms,
            heartbeat_tolerance_secs: config.heartbeat_tolerance_secs,
            operation_retention_secs: config.operation_retention_secs,
            output_compression: config.output_compression.into(),
            idle_timeout_secs: config.idle_timeout_secs,
            readiness_timeout_ms: config.readiness_timeout_ms,
        }
    }
}

/// 在主机作用域下执行的远端命令形式的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSshHostCommand {
    /// Git 子命令及其参数，自动附加全局选项与通道回调配置。
    Git {
        /// 传递给 Git 的子命令与参数。
        arguments: Vec<String>,
    },

    /// 其它远端程序，首元素为可执行文件路径或名称。
    Program {
        /// 完整程序路径与参数列表。
        arguments: Vec<String>,
    },
}

impl From<FfiSshHostCommand> for SshHostCommand {
    fn from(command: FfiSshHostCommand) -> Self {
        match command {
            FfiSshHostCommand::Git { arguments } => Self::Git(arguments),
            FfiSshHostCommand::Program { arguments } => Self::Program(arguments),
        }
    }
}

/// 远端操作执行期间产生的实时流式事件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSshOperationEvent {
    /// 命令已取得执行槽并开始在通道上执行。
    Started,

    /// 已脱敏的标准输出分片。
    Stdout {
        /// 输出字节分片。
        data: Vec<u8>,
    },

    /// 已剥离完成帧并脱敏的标准错误分片。
    Stderr {
        /// 错误输出字节分片。
        data: Vec<u8>,
    },
}

impl From<SshOperationEvent> for FfiSshOperationEvent {
    fn from(event: SshOperationEvent) -> Self {
        match event {
            SshOperationEvent::Started => Self::Started,
            SshOperationEvent::Stdout(data) => Self::Stdout { data },
            SshOperationEvent::Stderr(data) => Self::Stderr { data },
        }
    }
}

impl From<FfiProcessStdin> for SshStdin {
    fn from(stdin: FfiProcessStdin) -> Self {
        match stdin {
            FfiProcessStdin::None => Self::None,
            FfiProcessStdin::Bytes(data) => Self::Bytes(data),
            FfiProcessStdin::FilePath(path) => Self::FilePath(PathBuf::from(path)),
        }
    }
}

/// 宿主侧实现的连接状态变更观察者接口。
#[uniffi::export(callback_interface)]
pub trait FfiSshStateObserver: Send + Sync {
    /// 当连接生命周期状态发生变化或初次订阅时接收最新状态。
    fn on_state_changed(&self, state: FfiSshConnectionState);
}

/// 宿主侧实现的远端操作实时事件接收端接口。
#[uniffi::export(callback_interface)]
pub trait FfiSshOperationSink: Send + Sync {
    /// 接收一条实时操作状态或输出事件。
    fn on_event(&self, event: FfiSshOperationEvent);
}

/// 跨连接共享配置、配额池与规范工作区注册表的 SSH 运行时管理器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiSshRuntime {
    /// 底层跨平台 SSH 运行时实例。
    inner: Arc<SshRuntime>,
}

#[uniffi::export]
impl FfiSshRuntime {
    /// 使用指定的包装器资源包与默认并发配额池创建 SSH 运行时管理器。
    #[uniffi::constructor]
    pub fn new(wrapper: FfiWrapperBundle) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(SshRuntime::new(wrapper.into())),
        })
    }

    /// 更新本机 `ssh` 子进程环境变量覆盖列表。
    pub fn set_local_ssh_overrides(&self, overrides: Vec<FfiKeyValue>) {
        let pairs: Vec<(String, String)> = overrides.into_iter().map(Into::into).collect();
        self.inner.set_local_ssh_overrides(pairs);
    }

    /// 更新托管服务凭据作用域前缀列表。
    pub fn set_credential_scopes(&self, scopes: Vec<String>) {
        self.inner.set_credential_scopes(scopes);
    }

    /// 获取或创建指定远端工作区路径的 `FfiSshConnection`。
    pub fn connection(
        &self,
        host: String,
        path: String,
        config: FfiSshConfig,
    ) -> Arc<FfiSshConnection> {
        let conn = self.inner.connection(host, path, config.into());

        Arc::new(FfiSshConnection { inner: conn })
    }

    /// 获取或创建指定远端主机别名的高阶主机作用域 `FfiSshConnection`。
    pub fn host_connection(&self, host: String, config: FfiSshConfig) -> Arc<FfiSshConnection> {
        let conn = self.inner.host_connection(host, config.into());

        Arc::new(FfiSshConnection { inner: conn })
    }

    /// 关闭当前运行时仍存活的全部工作区与主机连接。
    pub async fn close_all(&self) {
        let runtime = Arc::clone(&self.inner);

        let _ = spooky_core::runtime::spawn(async move {
            runtime.close_all().await;
        })
        .await;
    }
}

impl FfiSshRuntime {
    /// 取出底层 `SshRuntime` 句柄，供同 crate 内凭据作用域联动模块复用。
    pub(crate) fn inner(&self) -> Arc<SshRuntime> {
        Arc::clone(&self.inner)
    }
}

/// 单个远端仓库或远端主机 SSH 连接状态机的 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiSshConnection {
    /// 底层跨平台 SSH 连接实例。
    inner: Arc<SshConnection>,
}

#[uniffi::export]
impl FfiSshConnection {
    /// 返回用户配置的 SSH 主机别名。
    pub fn host(&self) -> String {
        self.inner.host().to_owned()
    }

    /// 返回连接请求时指定的远端路径。
    pub fn requested_path(&self) -> String {
        self.inner.requested_path().to_owned()
    }

    /// 返回该连接是否为主机级连接。
    pub fn is_host_scoped(&self) -> bool {
        self.inner.is_host_scoped()
    }

    /// 返回当前连接生命周期状态。
    pub fn state(&self) -> FfiSshConnectionState {
        self.inner.state().into()
    }

    /// 返回最近一次连接或断线故障信息。
    pub fn failure(&self) -> Option<FfiSshErrorInfo> {
        self.inner.failure().map(Into::into)
    }

    /// 返回体检确认后的仓库规范身份。
    pub fn repository(&self) -> Option<FfiRemoteRepository> {
        self.inner.repository().map(Into::into)
    }

    /// 返回断线重连核对后取得的远端仓库恢复快照。
    pub fn recovery(&self) -> Option<FfiRemoteRecoverySnapshot> {
        self.inner.recovery().map(Into::into)
    }

    /// 返回最近一次体检采集到的远端非交互环境信息。
    pub fn environment(&self) -> Option<FfiRemoteHostEnvironment> {
        self.inner.environment().map(Into::into)
    }

    /// 返回当前部署或复用的远端包装器路径。
    pub fn wrapper_path(&self) -> Option<String> {
        self.inner.wrapper_path()
    }

    /// 返回当前会话在远端使用的 0700 临时目录路径。
    pub fn remote_directory(&self) -> Option<String> {
        self.inner.remote_directory()
    }

    /// 返回体检解析到的远端 Git 绝对路径。
    pub fn git_executable(&self) -> Option<String> {
        self.inner.git_executable()
    }

    /// 返回经通道累计完成的命令次数。
    pub fn channel_commands(&self) -> u64 {
        self.inner.channel_commands()
    }

    /// 返回当前是否因写操作中断而要求先核对仓库状态。
    pub fn requires_reconciliation(&self) -> bool {
        self.inner.requires_reconciliation()
    }

    /// 返回底层常驻通道当前是否已就绪且未关闭。
    pub fn is_channel_ready(&self) -> bool {
        self.inner.is_channel_ready()
    }

    /// 安装或替换交互回调处理器，连接建立前后调用均立即生效并转发给规范连接。
    pub fn set_callback_handler(&self, handler: Box<dyn FfiCallbackHandler>) {
        let adapter: Arc<dyn CallbackHandler> = Arc::new(FfiCallbackHandlerAdapter::new(handler));
        self.inner.set_callback_handler(adapter);
    }

    /// 注册连接状态变更观察者并在返回前立即推送一次当前状态。
    pub fn add_state_observer(&self, observer: Box<dyn FfiSshStateObserver>) -> u64 {
        let adapter: Arc<dyn SshStateObserver> =
            Arc::new(FfiSshStateObserverAdapter { inner: observer });

        self.inner.add_state_observer(adapter)
    }

    /// 注销先前注册的状态观察者。
    pub fn remove_state_observer(&self, id: u64) {
        self.inner.remove_state_observer(id);
    }

    /// 显式结束指定写事务并释放仓库写锁。
    pub fn end_write_transaction(&self, tx_id: u64) {
        self.inner.end_write_transaction(tx_id);
    }

    /// 打开工作区连接并返回体检确认后的仓库规范身份，支持传入协作取消令牌。
    pub async fn open(
        &self,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRemoteRepository, FfiSshError> {
        run_cancellable_lifecycle(Arc::clone(&self.inner), cancel_token, |conn| async move {
            conn.open().await.map(Into::into)
        })
        .await
    }

    /// 建立或复用工作区或主机连接，支持传入协作取消令牌。
    pub async fn connect(&self, cancel_token: Arc<FfiCancelToken>) -> Result<(), FfiSshError> {
        run_cancellable_lifecycle(Arc::clone(&self.inner), cancel_token, |conn| async move {
            conn.connect().await
        })
        .await
    }

    /// 建立主机级连接并返回体检探测到的远端非交互环境信息，支持传入协作取消令牌。
    pub async fn connect_host(
        &self,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRemoteHostEnvironment, FfiSshError> {
        run_cancellable_lifecycle(Arc::clone(&self.inner), cancel_token, |conn| async move {
            conn.connect_host().await.map(Into::into)
        })
        .await
    }

    /// 主动关闭旧会话并以重连状态重新建立连接，支持传入协作取消令牌。
    pub async fn reconnect(
        &self,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRemoteRepository, FfiSshError> {
        run_cancellable_lifecycle(Arc::clone(&self.inner), cancel_token, |conn| async move {
            conn.reconnect().await.map(Into::into)
        })
        .await
    }

    /// 优雅关闭连接、尽力关闭远端会话并回收全部本地资源。
    pub async fn close(&self) {
        let conn = Arc::clone(&self.inner);

        let _ = spooky_core::runtime::spawn(async move {
            conn.close().await;
        })
        .await;
    }

    /// 检查当前常驻通道是否仍然活跃可用。
    pub async fn check(&self) -> Result<(), FfiSshError> {
        let conn = Arc::clone(&self.inner);

        spooky_core::runtime::spawn(async move { conn.check().await.map_err(Into::into) })
            .await
            .unwrap_or_else(|error| Err(map_ssh_join_error(error)))
    }

    /// 模拟通道突然断线：强杀本地 `ssh` 进程树、记录未关闭会话并转入 `Unavailable` 状态。
    pub async fn interrupt_transport(&self) {
        let conn = Arc::clone(&self.inner);

        let _ = spooky_core::runtime::spawn(async move {
            conn.interrupt_transport().await;
        })
        .await;
    }

    /// 开启跨多条写命令的仓库写事务并持有串行写锁，返回唯一非零事务 ID。
    pub async fn begin_write_transaction(
        &self,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<u64, FfiSshOperationError> {
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.begin_write_transaction(cancel).await
        })
        .await
    }

    /// 在已连接的工作区仓库上执行 Git 命令，自动附加全局选项、回调配置与脱敏处理。
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_git(
        &self,
        arguments: Vec<String>,
        stdin: FfiProcessStdin,
        accepted_exit_codes: Vec<i32>,
        output_mode: FfiOutputMode,
        allows_interaction: bool,
        writing: bool,
        transaction_id: Option<u64>,
        sink: Option<Box<dyn FfiSshOperationSink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRemoteCommandResult, FfiSshOperationError> {
        let core_sink = wrap_operation_sink(sink);
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.execute_git(
                &arguments,
                stdin.into(),
                &accepted_exit_codes,
                output_mode.into(),
                allows_interaction,
                writing,
                transaction_id,
                core_sink,
                cancel,
            )
            .await
            .map(Into::into)
        })
        .await
    }

    /// 在主机作用域上针对指定远端路径执行 Git 或任意程序。
    pub async fn execute_host(
        &self,
        command: FfiSshHostCommand,
        at_path: String,
        writing: bool,
        accepted_exit_codes: Vec<i32>,
        sink: Option<Box<dyn FfiSshOperationSink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRemoteCommandResult, FfiSshOperationError> {
        let core_sink = wrap_operation_sink(sink);
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.execute_host(
                command.into(),
                &at_path,
                writing,
                &accepted_exit_codes,
                core_sink,
                cancel,
            )
            .await
            .map(Into::into)
        })
        .await
    }

    /// 直接通过包装器 `run` 执行原始命令，供废纸篓、移除目录及测试调用。
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_raw_operation(
        &self,
        command: Vec<String>,
        arguments: Vec<String>,
        stdin: FfiProcessStdin,
        accepted_exit_codes: Vec<i32>,
        output_mode: FfiOutputMode,
        allows_interaction: bool,
        writing: bool,
        transaction_id: Option<u64>,
        acquire_quota: bool,
        sink: Option<Box<dyn FfiSshOperationSink>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRemoteCommandResult, FfiSshOperationError> {
        let core_sink = wrap_operation_sink(sink);
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.execute_raw_operation(
                &command,
                &arguments,
                stdin.into(),
                &accepted_exit_codes,
                output_mode.into(),
                allows_interaction,
                writing,
                transaction_id,
                acquire_quota,
                core_sink,
                cancel,
            )
            .await
            .map(Into::into)
        })
        .await
    }

    /// 一次往返批量读取多个远端文件记录，超出 `inline_budget` 的文件仅返回修改时间。
    pub async fn read_files(
        &self,
        paths: Vec<String>,
        inline_budget: u64,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiRemoteFileRecord>, FfiSshOperationError> {
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.read_files(&paths, inline_budget, cancel)
                .await
                .map(|records| records.into_iter().map(Into::into).collect())
        })
        .await
    }

    /// 经 `read-file` 读取单个文件到内存，超出 `max_bytes` 返回 `OutputLimitExceeded`，文件缺失返回 `Ok(None)`。
    pub async fn read_large_file(
        &self,
        path: String,
        max_bytes: u64,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Option<Vec<u8>>, FfiSshOperationError> {
        let cancel = cancel_token.inner();
        let max_len = usize::try_from(max_bytes).unwrap_or(usize::MAX);

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.read_large_file(&path, max_len, cancel).await
        })
        .await
    }

    /// 流式下载远端文件并直接落盘到本机 `destination_path`，文件缺失返回 `Ok(false)`。
    pub async fn download_file(
        &self,
        path: String,
        destination_path: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<bool, FfiSshOperationError> {
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.download_file(&path, Path::new(&destination_path), cancel)
                .await
        })
        .await
    }

    /// 原子替换远端文件：大文件或文件流式传输走滑动窗口写入，中断时原文件不变。
    pub async fn replace_file(
        &self,
        path: String,
        size: u64,
        stdin: FfiProcessStdin,
        transaction_id: Option<u64>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiSshOperationError> {
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.replace_file(&path, size, stdin.into(), transaction_id, cancel)
                .await
        })
        .await
    }

    /// 按顺序永久删除多个远端普通文件（遇到首个失败立即停止）。
    pub async fn remove_files(
        &self,
        paths: Vec<String>,
        transaction_id: Option<u64>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiSshOperationError> {
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.remove_files(&paths, transaction_id, cancel).await
        })
        .await
    }

    /// 移动或重命名远端文件或目录；若目标已存在返回 `Ok(false)` 且不覆盖。
    pub async fn move_file(
        &self,
        path: String,
        destination: String,
        transaction_id: Option<u64>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<bool, FfiSshOperationError> {
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.move_file(&path, &destination, transaction_id, cancel)
                .await
        })
        .await
    }

    /// 递归创建远端目录，已存在时不报错。
    pub async fn create_directory(
        &self,
        path: String,
        transaction_id: Option<u64>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiSshOperationError> {
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.create_directory(&path, transaction_id, cancel).await
        })
        .await
    }

    /// 递归删除远端目录树（如服务层已核对的 Git 元数据目录）。
    pub async fn remove_tree(
        &self,
        path: String,
        transaction_id: Option<u64>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiSshOperationError> {
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.remove_tree(&path, transaction_id, cancel).await
        })
        .await
    }

    /// 一次往返检查多个远端路径是否存在。
    pub async fn inspect_paths(
        &self,
        paths: Vec<String>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<bool>, FfiSshOperationError> {
        let cancel = cancel_token.inner();

        run_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.inspect_paths(&paths, cancel).await
        })
        .await
    }

    /// 把远端主机上的文件或目录移进废纸篓，使用连接体检找到的程序。
    pub async fn move_to_trash(
        &self,
        paths: Vec<String>,
        transaction_id: Option<u64>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Vec<FfiTrashedItem>, FfiRepositoryFileError> {
        let cancel = cancel_token.inner();

        run_file_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.move_to_trash(&paths, transaction_id, &cancel)
                .await
                .map(|items| items.into_iter().map(Into::into).collect())
        })
        .await
    }

    /// 删除书签时把远端仓库目录整个移进废纸篓；家目录、其上级目录与挂载点顶层不移，目录不存在时返回 `Missing`。
    pub async fn move_repository_to_trash(
        &self,
        path: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiRepositoryTrashResult, FfiRepositoryFileError> {
        let cancel = cancel_token.inner();

        run_file_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.move_repository_to_trash(&path, &cancel)
                .await
                .map(Into::into)
        })
        .await
    }

    /// 把远端废纸篓里的项移回原处，缺少的上级目录一并建出；任何一项不满足时一项也不移动。
    pub async fn put_back(
        &self,
        moves: Vec<FfiKeyValue>,
        transaction_id: Option<u64>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<(), FfiRepositoryFileError> {
        let cancel = cancel_token.inner();
        let pairs: Vec<(String, String)> = moves.into_iter().map(Into::into).collect();

        run_file_operation_task(Arc::clone(&self.inner), move |conn| async move {
            conn.put_back(&pairs, transaction_id, &cancel).await
        })
        .await
    }
}

impl FfiSshConnection {
    /// 取出底层 `Arc<SshConnection>` 句柄，供同 crate 内 Git 执行器复用共享连接。
    pub(crate) fn inner(&self) -> Arc<SshConnection> {
        Arc::clone(&self.inner)
    }
}

/// 判断名称能否作为单个 SSH 配置别名安全交给系统 `ssh`。
#[uniffi::export]
pub fn ssh_is_connectable_host_alias(name: String) -> bool {
    is_connectable_host_alias(&name)
}

/// 按目标平台解析默认的系统 `ssh` 可执行文件路径。
#[uniffi::export]
pub fn ssh_default_executable() -> String {
    default_ssh_executable()
}

/// 构造系统 `ssh` 非交互连接参数，显式禁止代理转发、端口转发与连接复用控制套接字。
#[uniffi::export]
pub fn ssh_build_options(config: FfiSshConfig) -> Vec<String> {
    build_ssh_options(&config.into())
}

/// 为远端 Git 命令生成凭据助手、askpass、编辑器与签名回调的 `-c` 配置项列表。
#[uniffi::export]
pub fn ssh_build_callback_options(wrapper: String, scopes: Vec<String>) -> Vec<String> {
    build_callback_options(&wrapper, &scopes)
}

/// 将单个参数按 POSIX shell 单引号安全转义。
#[uniffi::export]
pub fn ssh_posix_shell_quote(arg: String) -> String {
    posix_shell_quote(&arg)
}

/// 解析远端包装器 `read` 子命令输出的多条二进制文件记录。
#[uniffi::export]
pub fn ssh_parse_file_records(output: Vec<u8>, count: u64) -> Option<Vec<FfiRemoteFileRecord>> {
    let expected = usize::try_from(count).ok()?;

    parse_file_records(&output, expected)
        .map(|records| records.into_iter().map(Into::into).collect())
}

/// 解析远端非交互环境探针输出（默认不额外排除变量名）。
#[uniffi::export]
pub fn ssh_parse_host_environment(output: Vec<u8>) -> Option<FfiRemoteHostEnvironment> {
    parse_host_environment(&output, &HashSet::new()).map(Into::into)
}

/// 解析 `git` 路径探针输出的 Git 绝对路径，非单行绝对路径返回 `None`。
#[uniffi::export]
pub fn ssh_parse_git_executable(output: Vec<u8>) -> Option<String> {
    parse_git_executable(&output)
}

/// 将 `FfiSshStateObserver` 回调接口适配为 `spooky_core::ssh::SshStateObserver`。
struct FfiSshStateObserverAdapter {
    /// 宿主侧提供的连接状态观察者实现。
    inner: Box<dyn FfiSshStateObserver>,
}

impl SshStateObserver for FfiSshStateObserverAdapter {
    fn on_state_changed(&self, state: SshConnectionState) {
        self.inner.on_state_changed(state.into());
    }
}

/// 将 `FfiSshOperationSink` 回调接口适配为 `spooky_core::ssh::SshOperationSink`。
struct FfiSshOperationSinkAdapter {
    /// 宿主侧提供的操作实时事件接收端实现。
    inner: Box<dyn FfiSshOperationSink>,
}

impl SshOperationSink for FfiSshOperationSinkAdapter {
    fn on_event(&self, event: SshOperationEvent) {
        self.inner.on_event(event.into());
    }
}

/// 在共享 Tokio 运行时上执行可取消的连接生命周期操作，并在等待期间取消且尚未连通时关闭连接避免泄漏。
async fn run_cancellable_lifecycle<T, F, Fut>(
    connection: Arc<SshConnection>,
    cancel_token: Arc<FfiCancelToken>,
    action: F,
) -> Result<T, FfiSshError>
where
    T: Send + 'static,
    F: FnOnce(Arc<SshConnection>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, SshError>> + Send + 'static,
{
    let cancel = cancel_token.inner();

    if cancel.is_cancelled() {
        return Err(cancelled_ssh_error());
    }

    spooky_core::runtime::spawn(async move {
        if cancel.is_cancelled() {
            return Err(cancelled_ssh_error());
        }

        tokio::select! {
            biased;

            () = cancel.cancelled() => {
                if connection.state() != SshConnectionState::Connected {
                    connection.close().await;
                }

                Err(cancelled_ssh_error())
            }

            outcome = action(Arc::clone(&connection)) => {
                outcome.map_err(Into::into)
            }
        }
    })
    .await
    .unwrap_or_else(|error| Err(map_ssh_join_error(error)))
}

/// 在共享 Tokio 运行时上执行远端操作并统一处理任务调度错误。
async fn run_operation_task<T, F, Fut>(
    connection: Arc<SshConnection>,
    action: F,
) -> Result<T, FfiSshOperationError>
where
    T: Send + 'static,
    F: FnOnce(Arc<SshConnection>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, SshOperationError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(connection).await.map_err(Into::into) })
        .await
        .unwrap_or_else(|error| Err(map_operation_join_error(error)))
}

/// 在共享 Tokio 运行时上执行远端废纸篓操作并映射为 `FfiRepositoryFileError`。
async fn run_file_operation_task<T, F, Fut>(
    connection: Arc<SshConnection>,
    action: F,
) -> Result<T, FfiRepositoryFileError>
where
    T: Send + 'static,
    F: FnOnce(Arc<SshConnection>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, RepositoryFileError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(connection).await.map_err(Into::into) })
        .await
        .unwrap_or_else(|error| {
            Err(FfiRepositoryFileError::Io {
                message: format!("ssh trash task failed: {error}"),
                path: None,
            })
        })
}

/// 将可选的 FFI 操作事件接收端包装为跨线程核心 trait 对象。
fn wrap_operation_sink(
    sink: Option<Box<dyn FfiSshOperationSink>>,
) -> Option<Arc<dyn SshOperationSink>> {
    sink.map(|inner| Arc::new(FfiSshOperationSinkAdapter { inner }) as Arc<dyn SshOperationSink>)
}

/// 构造统一的连接取消 `Unavailable` 错误。
fn cancelled_ssh_error() -> FfiSshError {
    FfiSshError::Failed {
        kind: FfiSshErrorKind::Unavailable,
        result: None,
        diagnostic: Some("connection cancelled".to_owned()),
    }
}

/// 将 Tokio 任务 join 故障映射为 `FfiSshError`。
fn map_ssh_join_error(error: tokio::task::JoinError) -> FfiSshError {
    FfiSshError::Failed {
        kind: FfiSshErrorKind::Unavailable,
        result: None,
        diagnostic: Some(format!("ssh task failed: {error}")),
    }
}

/// 将 Tokio 任务 join 故障映射为 `FfiSshOperationError`。
fn map_operation_join_error(error: tokio::task::JoinError) -> FfiSshOperationError {
    FfiSshOperationError::Connection {
        kind: FfiSshErrorKind::Unavailable,
        result: None,
        diagnostic: Some(format!("ssh task failed: {error}")),
    }
}

/// 格式化 `FfiSshErrorKind` 与可选内部诊断说明。
pub(crate) fn format_ssh_error(
    formatter: &mut fmt::Formatter<'_>,
    kind: FfiSshErrorKind,
    diagnostic: Option<&str>,
) -> fmt::Result {
    match diagnostic {
        Some(text) => write!(formatter, "ssh error ({}): {text}", kind.as_str()),
        None => write!(formatter, "ssh error ({})", kind.as_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spooky_core::process::ProcessTerminationStatus;

    #[test]
    fn error_kind_and_error_conversions_preserve_all_variants() {
        let kinds = [
            (SshErrorKind::InvalidHost, FfiSshErrorKind::InvalidHost),
            (
                SshErrorKind::AbsolutePathRequired,
                FfiSshErrorKind::AbsolutePathRequired,
            ),
            (
                SshErrorKind::UnknownHostKey,
                FfiSshErrorKind::UnknownHostKey,
            ),
            (
                SshErrorKind::ChangedHostKey,
                FfiSshErrorKind::ChangedHostKey,
            ),
            (
                SshErrorKind::Authentication,
                FfiSshErrorKind::Authentication,
            ),
            (SshErrorKind::Unavailable, FfiSshErrorKind::Unavailable),
            (
                SshErrorKind::GitUnavailable,
                FfiSshErrorKind::GitUnavailable,
            ),
            (SshErrorKind::GitVersion, FfiSshErrorKind::GitVersion),
            (
                SshErrorKind::PathUnavailable,
                FfiSshErrorKind::PathUnavailable,
            ),
            (
                SshErrorKind::PathPermission,
                FfiSshErrorKind::PathPermission,
            ),
            (SshErrorKind::DiskAccess, FfiSshErrorKind::DiskAccess),
            (
                SshErrorKind::NotWorkingTree,
                FfiSshErrorKind::NotWorkingTree,
            ),
            (SshErrorKind::StatusFormat, FfiSshErrorKind::StatusFormat),
            (SshErrorKind::Deployment, FfiSshErrorKind::Deployment),
            (
                SshErrorKind::ProtocolFailure,
                FfiSshErrorKind::ProtocolFailure,
            ),
            (
                SshErrorKind::CancellationUnconfirmed,
                FfiSshErrorKind::CancellationUnconfirmed,
            ),
            (
                SshErrorKind::InterruptedWrite,
                FfiSshErrorKind::InterruptedWrite,
            ),
        ];

        assert_eq!(kinds.len(), 17);

        for (core_kind, expected_ffi) in kinds {
            assert_eq!(FfiSshErrorKind::from(core_kind), expected_ffi);
            assert_eq!(expected_ffi.as_str(), core_kind.as_str());
        }

        let cmd_result = RemoteCommandResult::new(
            vec!["fetch".to_owned()],
            b"ok".to_vec(),
            Vec::new(),
            Some(ProcessTerminationStatus::Exited(128)),
            false,
        );

        let ssh_err = SshError::from_parts(
            SshErrorKind::Deployment,
            Some(cmd_result.clone()),
            Some("wrapper missing".to_owned()),
        );
        let ffi_ssh_err = FfiSshError::from(ssh_err.clone());
        assert_eq!(
            ffi_ssh_err.to_string(),
            "ssh error (deployment): wrapper missing"
        );

        let info = FfiSshErrorInfo::from(ssh_err.clone());
        assert_eq!(info.kind, FfiSshErrorKind::Deployment);
        assert_eq!(info.diagnostic.as_deref(), Some("wrapper missing"));

        let op_errors = [
            (
                SshOperationError::Connection(ssh_err),
                "ssh error (deployment): wrapper missing",
            ),
            (
                SshOperationError::Cancelled(cmd_result.clone()),
                "remote command cancelled",
            ),
            (
                SshOperationError::OutputLimitExceeded(cmd_result.clone()),
                "remote command output limit exceeded",
            ),
            (
                SshOperationError::IoFailed {
                    result: cmd_result.clone(),
                    diagnostic: Some("broken pipe".to_owned()),
                },
                "remote command I/O failed: broken pipe",
            ),
            (
                SshOperationError::CommandFailed(cmd_result),
                "remote command failed with exit code 128",
            ),
        ];

        for (core_op, expected_display) in op_errors {
            let ffi_op = FfiSshOperationError::from(core_op);
            assert_eq!(ffi_op.to_string(), expected_display);
        }
    }

    #[test]
    fn config_and_snapshot_conversions_map_key_values() {
        let config = FfiSshConfig {
            ssh_executable: Some("/usr/bin/ssh".to_owned()),
            config_file: Some("/tmp/config".to_owned()),
            known_hosts_file: Some("/tmp/known_hosts".to_owned()),
            identity_file: Some("/tmp/id_ed25519".to_owned()),
            remote_environment: vec![FfiKeyValue {
                key: "TEST_FLAG".to_owned(),
                value: "1".to_owned(),
            }],
            cancellation_grace_ms: 1_500,
            heartbeat_tolerance_secs: 15.0,
            operation_retention_secs: 120.0,
            output_compression: FfiSshOutputCompression::Always,
            idle_timeout_secs: 300,
            readiness_timeout_ms: 5_000,
        };

        let core_config = SshConfig::from(config.clone());
        assert_eq!(
            core_config.remote_environment,
            vec![("TEST_FLAG".to_owned(), "1".to_owned())]
        );
        assert_eq!(core_config.output_compression, SshOutputCompression::Always);

        let options = ssh_build_options(config);
        assert!(options.contains(&"BatchMode=yes".to_owned()));
        assert!(options.contains(&"/tmp/config".to_owned()));

        let snapshot = RemoteRecoverySnapshot {
            raw_status_porcelain_v2: b"# branch.head main\0".to_vec(),
            index_locked: true,
            merging: false,
            rebasing: true,
            checked_at_unix_secs: 1_700_000_000,
            checked_at_unix_secs_f64: 1_700_000_000.5,
            remote_references: vec![("refs/remotes/origin/main".to_owned(), "abc123".to_owned())],
        };
        let ffi_snapshot = FfiRemoteRecoverySnapshot::from(snapshot);
        assert!(ffi_snapshot.index_locked);
        assert!(ffi_snapshot.rebasing);
        assert_eq!(
            ffi_snapshot.remote_references,
            vec![FfiKeyValue {
                key: "refs/remotes/origin/main".to_owned(),
                value: "abc123".to_owned(),
            }]
        );
    }

    #[test]
    fn exported_ssh_helpers_parse_and_validate_inputs() {
        assert!(ssh_is_connectable_host_alias("prod-server".to_owned()));
        assert!(!ssh_is_connectable_host_alias("user@prod".to_owned()));
        assert!(!ssh_default_executable().is_empty());
        assert_eq!(ssh_posix_shell_quote("a'b".to_owned()), "'a'\\''b'");

        let callback_opts = ssh_build_callback_options(
            "/home/u/.spooky/bin/w".to_owned(),
            vec!["https://github.com".to_owned()],
        );
        assert!(
            callback_opts.contains(&"credential.https://github.com.useHttpPath=true".to_owned())
        );

        assert_eq!(
            ssh_parse_git_executable(b"/usr/local/bin/git\n".to_vec()),
            Some("/usr/local/bin/git".to_owned())
        );
        assert_eq!(ssh_parse_git_executable(b"relative/git\n".to_vec()), None);

        let mut records_payload = Vec::new();
        records_payload.push(0);
        records_payload.push(1);
        records_payload.extend_from_slice(&42u64.to_be_bytes());
        records_payload.extend_from_slice(&3u64.to_be_bytes());
        records_payload.extend_from_slice(b"abc");
        records_payload.push(2);
        records_payload.extend_from_slice(&99u64.to_be_bytes());
        records_payload.extend_from_slice(&1024u64.to_be_bytes());

        assert_eq!(
            ssh_parse_file_records(records_payload, 3),
            Some(vec![
                FfiRemoteFileRecord::Missing,
                FfiRemoteFileRecord::Content {
                    data: b"abc".to_vec(),
                    modified_unix_secs: 42,
                },
                FfiRemoteFileRecord::Oversized {
                    modified_unix_secs: 99,
                },
            ])
        );

        let env_payload =
            b"/home/alice\0/usr/local/bin:/usr/bin\0/usr/bin/git\0trash:/usr/bin/trash\0GIT_DIR\0";
        let env = ssh_parse_host_environment(env_payload.to_vec()).expect("valid host env");
        assert_eq!(env.home_directory, "/home/alice");
        assert_eq!(env.search_path, vec!["/usr/local/bin", "/usr/bin"]);
        assert_eq!(env.git_path.as_deref(), Some("/usr/bin/git"));
        assert_eq!(env.trash, Some(FfiRemoteTrashProgram::MacOs));
        assert_eq!(env.git_variables, vec!["GIT_DIR"]);
    }

    #[test]
    fn pre_cancelled_lifecycle_returns_unavailable_without_closing_runtime() {
        let runtime = FfiSshRuntime::new(FfiWrapperBundle {
            filename: "spooky-test.sh".to_owned(),
            source: b"#!/bin/sh\n".to_vec(),
        });
        let conn = runtime.connection(
            "prod".to_owned(),
            "/srv/repo".to_owned(),
            SshConfig::default().into_ffi_for_test(),
        );
        let cancel = FfiCancelToken::new();
        cancel.cancel();

        let err = spooky_core::runtime::runtime()
            .block_on(conn.open(cancel))
            .unwrap_err();

        assert_eq!(
            err,
            FfiSshError::Failed {
                kind: FfiSshErrorKind::Unavailable,
                result: None,
                diagnostic: Some("connection cancelled".to_owned()),
            }
        );
    }

    trait IntoFfiForTest {
        fn into_ffi_for_test(self) -> FfiSshConfig;
    }

    impl IntoFfiForTest for SshConfig {
        fn into_ffi_for_test(self) -> FfiSshConfig {
            FfiSshConfig {
                ssh_executable: self.ssh_executable,
                config_file: self.config_file,
                known_hosts_file: self.known_hosts_file,
                identity_file: self.identity_file,
                remote_environment: self
                    .remote_environment
                    .into_iter()
                    .map(Into::into)
                    .collect(),
                cancellation_grace_ms: self.cancellation_grace_ms,
                heartbeat_tolerance_secs: self.heartbeat_tolerance_secs,
                operation_retention_secs: self.operation_retention_secs,
                output_compression: self.output_compression.into(),
                idle_timeout_secs: self.idle_timeout_secs,
                readiness_timeout_ms: self.readiness_timeout_ms,
            }
        }
    }
}
