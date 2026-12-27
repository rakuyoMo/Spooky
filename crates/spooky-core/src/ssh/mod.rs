//! 跨平台 SSH 传输层核心基础模块：配置校验、线缆协议编解码、远端脚本与异步并发配额池。

use std::fmt;
use std::time::Duration;

use crate::process::ProcessTerminationStatus;

pub mod channel;
pub mod config;
pub mod config_file;
pub mod connection;
pub mod protocol;
pub mod quota;
pub mod scripts;
pub mod trash;

#[cfg(test)]
mod tests;

pub use channel::{
    ChannelError, ChannelExecution, ChannelOutputSink, SshChannel, SshChannelSpawn, SshStdin,
};
pub use config::{
    COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, build_callback_options,
    build_credential_scope_options, build_remote_environment_prefix, build_remote_shell_command,
    build_ssh_options, default_ssh_executable, global_git_options, is_connectable_host_alias,
    posix_shell_quote, validate_location,
};
pub use config_file::*;
pub use connection::{
    SshConnection, SshHostCommand, SshOperationEvent, SshOperationSink, SshRuntime,
    SshStateObserver, is_git_read_only,
};
pub use protocol::{
    COMPRESSION_CAPABILITY, FLAG_COMPRESS_STDOUT, FLAG_FLOW_CONTROL_STDOUT, FLAG_STREAM_STDIN,
    FRAME_CALLBACK_LIMIT, FRAME_CHUNK_LIMIT, FRAME_COMPRESSED_CHUNK_LIMIT,
    FRAME_INLINE_REQUEST_LIMIT, FrameDecoder, FrameEvent, HealthSplitter, HealthSplitterFrame,
    HealthSplitterScan, InvalidFrame, OutputFilter, OutputRedactor, SERVE_VERSION,
    STDIN_WINDOW_BYTES, STDOUT_ACK_THRESHOLD, STDOUT_FLOW_CONTROL_CAPABILITY, STDOUT_WINDOW_BYTES,
    encode_abort, encode_callback_response, encode_cancel, encode_exec_start, encode_probe,
    encode_stdin_data, encode_stdin_eof, encode_stdout_ack, exec_start_size, extract_url_passwords,
    parse_file_records, parse_remote_references, redact_url_passwords_in_arg,
};
pub use quota::{QuotaCancelled, QuotaPermit, SshQuotaPool, WriteTransaction};
pub use scripts::{
    CALLBACK_LINKS, HOST_STEPS, HealthCheck, HealthStep, MINIMUM_GIT_VERSION,
    REMOTE_HOST_ENVIRONMENT_SCRIPT, REPOSITORY_STEPS, build_deploy_script,
    build_health_check_script, is_supported_git_version, parse_git_executable, parse_git_version,
    parse_host_environment,
};
pub use trash::{
    PUT_BACK_SCRIPT, REPOSITORY_TRASH_CHECK_SCRIPT, TRASH_SCRIPT, parse_trashed_items,
};

/// 单台远端主机默认允许的最大并发命令槽位数。
pub const DEFAULT_MAX_HOST_COMMANDS: usize = 16;

/// 空闲 SSH 会话与常驻通道在无活跃命令后的默认超时回收时长。
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(600);

/// 取消远端操作时发送 `TERM` 与强杀 `KILL` 之间的默认宽限时长。
pub const DEFAULT_CANCELLATION_GRACE: Duration = Duration::from_secs(2);

/// 远端会话看守容忍心跳连续失联的默认秒数。
pub const DEFAULT_HEARTBEAT_TOLERANCE_SECS: f64 = 20.0;

/// 远端操作结束后看守保留其结束标记的默认秒数。
pub const DEFAULT_OPERATION_RETENTION_SECS: f64 = 300.0;

/// 等待常驻通道就绪帧的默认超时时长。
pub const DEFAULT_READINESS_TIMEOUT: Duration = Duration::from_secs(10);

/// 部署新版本远端包装器时，清理旧版本所依据的未访问保留天数。
pub const WRAPPER_RETENTION_DAYS: u32 = 30;

/// 远端批量读取文件时默认的内联内容总字节预算（16 MiB）。
pub const DEFAULT_INLINE_READ_BUDGET: u64 = 16 * 1024 * 1024;

/// 远端文件移动遇到目标路径已存在时包装器约定的退出码。
pub const DESTINATION_EXISTS_EXIT_CODE: i32 = 3;

/// 远端路径不存在时检查脚本与包装器约定的退出码。
pub const FILE_MISSING_EXIT_CODE: i32 = 2;

/// 常驻通道中命令标准输出的压缩策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SshOutputCompression {
    /// 根据通道实测往返时延与远端压缩能力自动决定。
    #[default]
    Automatic,

    /// 远端支持压缩时始终要求压缩标准输出。
    Always,

    /// 始终禁用标准输出压缩。
    Never,
}

/// 远端仓库或主机的 SSH 连接生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SshConnectionState {
    /// 正在建立主连接并执行首次体检与包装器部署。
    Connecting,

    /// 主连接与远端会话就绪，可执行命令与回调中继。
    Connected,

    /// 主连接断开后正在尝试重新建立连接。
    Reconnecting,

    /// 连接当前不可用，等待重连或用户排查。
    Unavailable,
}

impl SshConnectionState {
    /// 返回与 Swift 领域模型 `RemoteConnectionState` 一致的小写状态标识。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Reconnecting => "reconnecting",
            Self::Unavailable => "unavailable",
        }
    }
}

/// 远端连接体检、协议解析与基础设施故障的细粒度分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SshErrorKind {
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

impl SshErrorKind {
    /// 返回与 Swift `RemoteConnectionError.Kind.rawValue` 严格一致的标识字符串。
    pub fn as_str(&self) -> &'static str {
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

/// 一次远端命令或体检步骤的执行结果，参数中携带的 URL 密码会在构造时自动脱敏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCommandResult {
    /// 命令参数列表，其中 URL 密码片段已替换为 `[REDACTED]`。
    pub arguments: Vec<String>,

    /// 收集到的标准输出原始字节。
    pub stdout: Vec<u8>,

    /// 收集到的标准错误原始字节。
    pub stderr: Vec<u8>,

    /// 远端或通道进程的结束状态。
    pub termination: Option<ProcessTerminationStatus>,

    /// 本次执行是否因取消而中止。
    pub is_cancelled: bool,
}

impl RemoteCommandResult {
    /// 构造远端命令结果，并对全部参数中的 URL 口令执行不可逆脱敏。
    pub fn new(
        arguments: Vec<String>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        termination: Option<ProcessTerminationStatus>,
        is_cancelled: bool,
    ) -> Self {
        let redacted_arguments = arguments
            .iter()
            .map(|arg| protocol::redact_url_passwords_in_arg(arg))
            .collect();

        Self {
            arguments: redacted_arguments,
            stdout,
            stderr,
            termination,
            is_cancelled,
        }
    }

    /// 返回进程正常或异常退出时的退出码；信号终止或状态缺失时返回 `None`。
    pub fn exit_code(&self) -> Option<i32> {
        match self.termination {
            Some(ProcessTerminationStatus::Exited(code)) => Some(code),
            _ => None,
        }
    }
}

/// 远端连接与传输层错误，包含可分类的错误种类、可选原始结果及无敏感信息的内部诊断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshError {
    /// 错误分类。
    pub kind: SshErrorKind,

    /// 关联的命令执行结果（若有）。
    pub result: Option<RemoteCommandResult>,

    /// 不含用户路径、令牌与命令输出的基础设施诊断信息。
    pub diagnostic: Option<String>,
}

impl SshError {
    /// 仅以错误分类创建 `SshError`。
    pub fn new(kind: SshErrorKind) -> Self {
        Self {
            kind,
            result: None,
            diagnostic: None,
        }
    }

    /// 以错误分类与关联的命令结果创建 `SshError`。
    pub fn with_result(kind: SshErrorKind, result: RemoteCommandResult) -> Self {
        Self {
            kind,
            result: Some(result),
            diagnostic: None,
        }
    }

    /// 以错误分类与内部诊断文本创建 `SshError`。
    pub fn with_diagnostic(kind: SshErrorKind, diagnostic: impl Into<String>) -> Self {
        Self {
            kind,
            result: None,
            diagnostic: Some(diagnostic.into()),
        }
    }

    /// 使用完整的分类、命令结果与诊断文本构建 `SshError`。
    pub fn from_parts(
        kind: SshErrorKind,
        result: Option<RemoteCommandResult>,
        diagnostic: Option<String>,
    ) -> Self {
        Self {
            kind,
            result,
            diagnostic,
        }
    }

    /// 在缺少包装器完成帧时，依据 SSH 标准错误文本稳定分类连接失败原因。
    pub fn from_ssh_result(result: RemoteCommandResult) -> Self {
        let message = String::from_utf8_lossy(&result.stderr).to_lowercase();

        let kind = if message.contains("remote host identification has changed") {
            SshErrorKind::ChangedHostKey
        } else if message.contains("host key verification failed")
            || message.contains("no matching host key")
        {
            SshErrorKind::UnknownHostKey
        } else if message.contains("permission denied (")
            || message.contains("too many authentication failures")
            || message.contains("no supported authentication methods")
        {
            SshErrorKind::Authentication
        } else {
            SshErrorKind::Unavailable
        };

        Self::with_result(kind, result)
    }
}

impl fmt::Display for SshError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.diagnostic {
            Some(diagnostic) => {
                write!(
                    formatter,
                    "ssh error ({}): {diagnostic}",
                    self.kind.as_str()
                )
            }

            None => write!(formatter, "ssh error ({})", self.kind.as_str()),
        }
    }
}

impl std::error::Error for SshError {}

/// 执行远端操作时可能返回的上层错误，区分 SSH 连接级故障与单条命令失败语义。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshOperationError {
    /// SSH 连接、体检、部署或传输协议层面错误。
    Connection(SshError),

    /// 命令因协作取消或超时被中止。
    Cancelled(RemoteCommandResult),

    /// 命令输出超出配置的内存缓冲上限。
    OutputLimitExceeded(RemoteCommandResult),

    /// 进程启动、管道读写或底层 I/O 发生故障。
    IoFailed {
        /// 发生故障前已收集的部分结果。
        result: RemoteCommandResult,

        /// 不含敏感参数的内部 I/O 诊断。
        diagnostic: Option<String>,
    },

    /// 命令已完整运行结束，但返回了未被接受的非零或信号状态。
    CommandFailed(RemoteCommandResult),
}

impl From<SshError> for SshOperationError {
    fn from(error: SshError) -> Self {
        Self::Connection(error)
    }
}

impl fmt::Display for SshOperationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection(error) => error.fmt(formatter),

            Self::Cancelled(_) => formatter.write_str("remote command cancelled"),

            Self::OutputLimitExceeded(_) => {
                formatter.write_str("remote command output limit exceeded")
            }

            Self::IoFailed {
                diagnostic: Some(diagnostic),
                ..
            } => write!(formatter, "remote command I/O failed: {diagnostic}"),

            Self::IoFailed {
                diagnostic: None, ..
            } => formatter.write_str("remote command I/O failed"),

            Self::CommandFailed(result) => match result.exit_code() {
                Some(code) => {
                    write!(formatter, "remote command failed with exit code {code}")
                }

                None => formatter.write_str("remote command failed"),
            },
        }
    }
}

impl std::error::Error for SshOperationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connection(error) => Some(error),
            _ => None,
        }
    }
}

/// 经过远端体检确认的服务器工作区身份。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteRepositoryInfo {
    /// 用户 SSH 配置中的主机别名。
    pub host: String,

    /// Git 返回的工作区规范根路径。
    pub path: String,
}

/// 远端主机上可用的废纸篓程序及其调用方式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteTrashProgram {
    /// macOS 系统自带的 `/usr/bin/trash`。
    MacOs,

    /// GLib 的 `gio` 可执行文件绝对路径。
    Gio(String),

    /// `trash-cli` 的 `trash-put` 可执行文件绝对路径。
    TrashPut(String),
}

/// 连接体检采集到的远端非交互 shell 环境信息，仅用于诊断展示而不持久化或写入日志。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHostEnvironment {
    /// 登录用户的远端主目录绝对路径。
    pub home_directory: String,

    /// 非交互 shell 的 `PATH` 切分结果（保持原有顺序）。
    pub search_path: Vec<String>,

    /// `command -v git` 查找到的 Git 路径。
    pub git_path: Option<String>,

    /// `git --version` 原始输出文本（裁剪首尾空白后）。
    pub git_version: Option<String>,

    /// 检测到的废纸篓程序。
    pub trash: Option<RemoteTrashProgram>,

    /// 非交互环境中已设置但未被 Spooky 清除的 `GIT_*` 变量名列表。
    pub git_variables: Vec<String>,
}

/// 写操作期间断线重连后采集到的远端仓库恢复快照。
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRecoverySnapshot {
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

    /// 远端跟踪引用列表，每项为 `(refname, object_id)`。
    pub remote_references: Vec<(String, String)>,
}

/// 远端包装器 `read` 子命令为单个路径返回的二进制记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteFileRecord {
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

/// 待部署或复用的远端包装器脚本资源包。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrapperBundle {
    /// 按脚本内容摘要生成的版本化文件名。
    pub filename: String,

    /// 包装器脚本文本字节。
    pub source: Vec<u8>,
}

/// 系统 SSH 客户端与远端会话的运行配置。
#[derive(Debug, Clone, PartialEq)]
pub struct SshConfig {
    /// 可选覆盖的本机 `ssh` 可执行文件路径，未指定时按平台自动解析。
    pub ssh_executable: Option<String>,

    /// 可选的独立 SSH 配置文件路径（`-F`）。
    pub config_file: Option<String>,

    /// 可选的独立 `known_hosts` 文件路径。
    pub known_hosts_file: Option<String>,

    /// 可选的显式私钥路径（测试隔离密钥）。
    pub identity_file: Option<String>,

    /// 注入到远端执行环境的隔离测试环境变量列表。
    pub remote_environment: Vec<(String, String)>,

    /// 取消远端进程组时 `TERM` 与 `KILL` 之间的宽限毫秒数。
    pub cancellation_grace_ms: u64,

    /// 远端会话看守容忍心跳连续失联的秒数。
    pub heartbeat_tolerance_secs: f64,

    /// 操作结束后看守保留结束标记的秒数。
    pub operation_retention_secs: f64,

    /// 常驻通道中标准输出的压缩策略。
    pub output_compression: SshOutputCompression,

    /// 空闲会话超时秒数。
    pub idle_timeout_secs: u64,

    /// 等待常驻通道就绪帧的超时毫秒数。
    pub readiness_timeout_ms: u64,
}

impl Default for SshConfig {
    fn default() -> Self {
        Self {
            ssh_executable: None,
            config_file: None,
            known_hosts_file: None,
            identity_file: None,
            remote_environment: Vec::new(),
            cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE.as_millis() as u64,
            heartbeat_tolerance_secs: DEFAULT_HEARTBEAT_TOLERANCE_SECS,
            operation_retention_secs: DEFAULT_OPERATION_RETENTION_SECS,
            output_compression: SshOutputCompression::Automatic,
            idle_timeout_secs: DEFAULT_IDLE_TIMEOUT.as_secs(),
            readiness_timeout_ms: DEFAULT_READINESS_TIMEOUT.as_millis() as u64,
        }
    }
}

#[cfg(test)]
mod model_tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn connection_state_strings_match_swift_raw_values() {
        assert_eq!(SshConnectionState::Connecting.as_str(), "connecting");
        assert_eq!(SshConnectionState::Connected.as_str(), "connected");
        assert_eq!(SshConnectionState::Reconnecting.as_str(), "reconnecting");
        assert_eq!(SshConnectionState::Unavailable.as_str(), "unavailable");
    }

    #[test]
    fn error_kind_strings_cover_all_17_swift_cases() {
        let pairs = [
            (SshErrorKind::InvalidHost, "invalidHost"),
            (SshErrorKind::AbsolutePathRequired, "absolutePathRequired"),
            (SshErrorKind::UnknownHostKey, "unknownHostKey"),
            (SshErrorKind::ChangedHostKey, "changedHostKey"),
            (SshErrorKind::Authentication, "authentication"),
            (SshErrorKind::Unavailable, "unavailable"),
            (SshErrorKind::GitUnavailable, "gitUnavailable"),
            (SshErrorKind::GitVersion, "gitVersion"),
            (SshErrorKind::PathUnavailable, "pathUnavailable"),
            (SshErrorKind::PathPermission, "pathPermission"),
            (SshErrorKind::DiskAccess, "diskAccess"),
            (SshErrorKind::NotWorkingTree, "notWorkingTree"),
            (SshErrorKind::StatusFormat, "statusFormat"),
            (SshErrorKind::Deployment, "deployment"),
            (SshErrorKind::ProtocolFailure, "protocolFailure"),
            (
                SshErrorKind::CancellationUnconfirmed,
                "cancellationUnconfirmed",
            ),
            (SshErrorKind::InterruptedWrite, "interruptedWrite"),
        ];

        assert_eq!(pairs.len(), 17);

        let unique: HashSet<&'static str> = pairs.iter().map(|(_, raw)| *raw).collect();
        assert_eq!(unique.len(), 17);

        for (kind, expected) in pairs {
            assert_eq!(kind.as_str(), expected);
        }
    }

    #[test]
    fn remote_command_result_redacts_url_passwords_on_construction() {
        let result = RemoteCommandResult::new(
            vec![
                "clone".to_owned(),
                "https://alice:s3cr3t@example.com/repo.git".to_owned(),
            ],
            Vec::new(),
            Vec::new(),
            Some(ProcessTerminationStatus::Exited(0)),
            false,
        );

        assert_eq!(
            result.arguments,
            vec![
                "clone".to_owned(),
                "https://alice:[REDACTED]@example.com/repo.git".to_owned(),
            ]
        );
        assert_eq!(result.exit_code(), Some(0));
    }

    #[test]
    fn ssh_error_classifies_stderr_in_strict_priority_order() {
        let cases = [
            (
                "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
                 @    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
                 Host key verification failed.\n",
                SshErrorKind::ChangedHostKey,
            ),
            (
                "No ECDSA host key is known for example.com.\nHost key verification failed.\n",
                SshErrorKind::UnknownHostKey,
            ),
            (
                "Unable to negotiate with 10.0.0.1 port 22: no matching host key type found.",
                SshErrorKind::UnknownHostKey,
            ),
            (
                "git@example.com: Permission denied (publickey,keyboard-interactive).",
                SshErrorKind::Authentication,
            ),
            (
                "Received disconnect from 10.0.0.1: Too many authentication failures",
                SshErrorKind::Authentication,
            ),
            (
                "Permission denied (publickey). No supported authentication methods available.",
                SshErrorKind::Authentication,
            ),
            (
                "ssh: connect to host example.com port 22: Connection refused",
                SshErrorKind::Unavailable,
            ),
        ];

        for (stderr_text, expected_kind) in cases {
            let result = RemoteCommandResult::new(
                vec!["health-check".to_owned()],
                Vec::new(),
                stderr_text.as_bytes().to_vec(),
                Some(ProcessTerminationStatus::Exited(255)),
                false,
            );

            let error = SshError::from_ssh_result(result);
            assert_eq!(error.kind, expected_kind);
        }
    }

    #[test]
    fn ssh_config_defaults_match_specification() {
        let config = SshConfig::default();

        assert_eq!(config.ssh_executable, None);
        assert_eq!(config.cancellation_grace_ms, 2_000);
        assert_eq!(config.heartbeat_tolerance_secs, 20.0);
        assert_eq!(config.operation_retention_secs, 300.0);
        assert_eq!(config.output_compression, SshOutputCompression::Automatic);
        assert_eq!(config.idle_timeout_secs, 600);
        assert_eq!(config.readiness_timeout_ms, 10_000);
    }
}
