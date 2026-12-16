//! Git 命令执行结果、URL 口令脱敏、错误分类（20 类）与统一执行错误类型。

use std::fmt;

use crate::process::ProcessTerminationStatus;
use crate::ssh::{RemoteCommandResult, SshError, SshOperationError, redact_url_passwords_in_arg};

use super::command::git_command_name;

/// 一次 Git 调用的输出与结束状态，参数中携带的 URL 密码会在构造时自动替换为 `[REDACTED]`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommandResult {
    /// 调用方传入的子命令及参数；地址里的口令已替换为 `[REDACTED]`。
    pub arguments: Vec<String>,

    /// 标准输出的原始字节。
    pub stdout: Vec<u8>,

    /// 标准错误的原始字节。
    pub stderr: Vec<u8>,

    /// 已取得的进程结束状态；启动或管道失败时可能缺失。
    pub termination: Option<ProcessTerminationStatus>,

    /// 调用是否因协作取消而结束。
    pub is_cancelled: bool,
}

impl GitCommandResult {
    /// 构造 Git 命令结果，并对参数中携带的 URL 口令执行不可逆脱敏。
    pub fn new(
        arguments: Vec<String>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        termination: Option<ProcessTerminationStatus>,
        is_cancelled: bool,
    ) -> Self {
        let redacted_arguments = arguments
            .iter()
            .map(|arg| redact_url_passwords_in_arg(arg))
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

impl From<RemoteCommandResult> for GitCommandResult {
    fn from(remote: RemoteCommandResult) -> Self {
        Self::new(
            remote.arguments,
            remote.stdout,
            remote.stderr,
            remote.termination,
            remote.is_cancelled,
        )
    }
}

/// 可供上层界面映射本地化恢复说明的 Git 错误分类（共 20 类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GitErrorKind {
    /// 可执行文件无法启动。
    LaunchFailed,

    /// 目录不是 Git 仓库。
    NotRepository,

    /// 仓库没有可供操作的工作区。
    NotWorkingTree,

    /// Git 无法进入所选目录。
    PathUnavailable,

    /// Git 拒绝访问所有权不可信的仓库。
    UnsafeRepository,

    /// 另一个 Git 进程持有暂存区锁，不能自动删除锁文件。
    IndexLocked,

    /// 推送被远端拒绝，包括非快进与服务端钩子拒绝。
    PushRejected,

    /// Git 远端认证失败。
    AuthenticationFailed,

    /// Git 远端仓库或已配置的远端不存在。
    RemoteNotFound,

    /// 网络连接超时。
    ConnectionTimedOut,

    /// Git 访问远端时连接中断或不可达。
    ConnectionUnavailable,

    /// 当前分支未设置上游。
    NoUpstream,

    /// 普通删除因分支尚未合并而被拒绝。
    BranchNotMerged,

    /// 检出或合并会覆盖未提交改动。
    LocalChanges,

    /// gpg 或 ssh-keygen 没能为提交签名。
    SigningFailed,

    /// Git 执行 LFS 过滤器时找不到 git-lfs。
    LfsUnavailable,

    /// 命令因协作取消而结束。
    Cancelled,

    /// 输出超过内存收集上限。
    OutputLimitExceeded,

    /// 进程管道读写或退出状态监测失败。
    ProcessIoFailed,

    /// Git 或 SSH 返回了调用方未接受的状态。
    CommandFailed,
}

impl GitErrorKind {
    /// 返回与 Swift `GitError.Category` 枚举名一致的静态字符串标识。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LaunchFailed => "launchFailed",
            Self::NotRepository => "notRepository",
            Self::NotWorkingTree => "notWorkingTree",
            Self::PathUnavailable => "pathUnavailable",
            Self::UnsafeRepository => "unsafeRepository",
            Self::IndexLocked => "indexLocked",
            Self::PushRejected => "pushRejected",
            Self::AuthenticationFailed => "authenticationFailed",
            Self::RemoteNotFound => "remoteNotFound",
            Self::ConnectionTimedOut => "connectionTimedOut",
            Self::ConnectionUnavailable => "connectionUnavailable",
            Self::NoUpstream => "noUpstream",
            Self::BranchNotMerged => "branchNotMerged",
            Self::LocalChanges => "localChanges",
            Self::SigningFailed => "signingFailed",
            Self::LfsUnavailable => "lfsUnavailable",
            Self::Cancelled => "cancelled",
            Self::OutputLimitExceeded => "outputLimitExceeded",
            Self::ProcessIoFailed => "processIOFailed",
            Self::CommandFailed => "commandFailed",
        }
    }
}

/// 在固定英文 locale 下按优先级顺序区分仓库、分支、认证与网络失败，原始输出保留在结果中。
pub fn classify_git_error(result: &GitCommandResult) -> GitErrorKind {
    let stderr = String::from_utf8_lossy(&result.stderr).to_lowercase();
    let stdout = String::from_utf8_lossy(&result.stdout).to_lowercase();
    let command = git_command_name(&result.arguments);

    // 优先匹配分支上游与合并状态，避免被更宽泛的失败分支遮蔽。
    if stderr.contains("has no upstream branch")
        || stderr.contains("no upstream configured")
        || stderr.contains("no tracking information")
    {
        return GitErrorKind::NoUpstream;
    }

    if stderr.contains("is not fully merged") {
        return GitErrorKind::BranchNotMerged;
    }

    // 变基开始前检查已跟踪的文件，有改动时以 “cannot rebase: You have …” 或 “… Your index …” 拒绝。
    if stderr.contains("would be overwritten by") || stderr.contains("cannot rebase: you") {
        return GitErrorKind::LocalChanges;
    }

    if command == Some("push")
        && (stderr.contains("[rejected]")
            || stderr.contains("[remote rejected]")
            || stdout.split('\n').any(|line| line.starts_with("!\t")))
    {
        return GitErrorKind::PushRejected;
    }

    if stderr.contains("connection timed out") || stderr.contains("operation timed out") {
        return GitErrorKind::ConnectionTimedOut;
    }

    if stderr.contains("authentication failed")
        || stderr.contains("permission denied (publickey")
        || stderr.contains("too many authentication failures")
        || stderr.contains("could not read username")
        || stderr.contains("could not read password")
    {
        return GitErrorKind::AuthenticationFailed;
    }

    if stderr.contains("does not appear to be a git repository")
        || stderr.contains("repository not found")
        || (stderr.contains("repository '") && stderr.contains("' not found"))
    {
        return GitErrorKind::RemoteNotFound;
    }

    if [
        "connection refused",
        "could not resolve hostname",
        "could not resolve host:",
        "connection reset",
        "connection closed",
        "network is unreachable",
        "broken pipe",
    ]
    .iter()
    .any(|needle| stderr.contains(needle))
    {
        return GitErrorKind::ConnectionUnavailable;
    }

    if stderr.contains("index.lock") && stderr.contains("file exists") {
        return GitErrorKind::IndexLocked;
    }

    // OpenPGP 签名失败有固定文案；SSH 签名转述 ssh-keygen 输出并以无法写入提交对象结束。
    if stderr.contains("gpg failed to sign the data")
        || stderr.contains("unable to sign the tag")
        || (stderr.contains("failed to write commit object")
            && [
                "ssh-keygen",
                "load key",
                "public key",
                "private key",
                "signingkey",
                "signing key",
                "sign message",
                "fingerprint",
            ]
            .iter()
            .any(|needle| stderr.contains(needle)))
    {
        return GitErrorKind::SigningFailed;
    }

    // Git 经 `/bin/sh` 启动 LFS 过滤器，找不到时 bash 报 “git-lfs: command not found”，dash 报 “git-lfs: not found”。
    if stderr.contains("git-lfs: not found") || stderr.contains("git-lfs: command not found") {
        return GitErrorKind::LfsUnavailable;
    }

    if result.exit_code() != Some(128) {
        return GitErrorKind::CommandFailed;
    }

    if stderr.starts_with("fatal: not a git repository") {
        return GitErrorKind::NotRepository;
    }

    if stderr.starts_with("fatal: this operation must be run in a work tree") {
        return GitErrorKind::NotWorkingTree;
    }

    if stderr.starts_with("fatal: cannot change to") {
        return GitErrorKind::PathUnavailable;
    }

    if stderr.starts_with("fatal: detected dubious ownership") {
        return GitErrorKind::UnsafeRepository;
    }

    GitErrorKind::CommandFailed
}

/// Git 调用失败；保留原始输出，并将启动、取消、I/O 与命令失败区分开。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitError {
    /// 本次调用已取得的结果，包括失败前收到的输出。
    pub result: GitCommandResult,

    /// 分类后的错误类别。
    pub kind: GitErrorKind,

    /// 进程基础设施的内部诊断文本；Git 自身错误仍从结果中的 stderr 读取。
    pub diagnostic: Option<String>,
}

impl GitError {
    /// 判断本次失败是否源自协作取消。
    pub fn is_cancelled(&self) -> bool {
        self.result.is_cancelled
    }

    /// 跳过 `-c`、`-C` 等全局参数，返回出错的子命令名称。
    pub fn command(&self) -> Option<&str> {
        git_command_name(&self.result.arguments)
    }

    /// 返回正常退出时的退出码；信号终止或状态不可得时返回 `None`。
    pub fn exit_code(&self) -> Option<i32> {
        self.result.exit_code()
    }

    /// 构造代表命令被协作取消的 `GitError`，保留脱敏后的业务参数列表。
    pub fn cancelled(arguments: &[String]) -> Self {
        Self {
            result: GitCommandResult::new(arguments.to_vec(), Vec::new(), Vec::new(), None, true),
            kind: GitErrorKind::Cancelled,
            diagnostic: None,
        }
    }
}

impl fmt::Display for GitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.diagnostic, self.exit_code()) {
            (Some(diagnostic), _) => {
                write!(
                    formatter,
                    "git error ({}): {diagnostic}",
                    self.kind.as_str()
                )
            }

            (None, Some(code)) => {
                write!(
                    formatter,
                    "git error ({}) with exit code {code}",
                    self.kind.as_str()
                )
            }

            (None, None) => write!(formatter, "git error ({})", self.kind.as_str()),
        }
    }
}

impl std::error::Error for GitError {}

/// 统一涵盖本机与远端 Git 执行的错误类型：区分 Git 命令语义错误与 SSH 传输层连接错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitExecutionError {
    /// Git 命令启动失败、被取消、I/O 故障或返回非可接受退出码。
    Git(GitError),

    /// 远端 SSH 连接、部署、认证或协议层面错误。
    Ssh(SshError),
}

impl GitExecutionError {
    /// 将远端操作错误 `SshOperationError` 统一映射为 `GitExecutionError`。
    pub fn from_ssh_operation_error(error: SshOperationError) -> Self {
        match error {
            SshOperationError::Cancelled(mut remote) => {
                remote.is_cancelled = true;

                Self::Git(GitError {
                    result: remote.into(),
                    kind: GitErrorKind::Cancelled,
                    diagnostic: None,
                })
            }

            SshOperationError::OutputLimitExceeded(remote) => Self::Git(GitError {
                result: remote.into(),
                kind: GitErrorKind::OutputLimitExceeded,
                diagnostic: None,
            }),

            SshOperationError::IoFailed { result, diagnostic } => Self::Git(GitError {
                result: result.into(),
                kind: GitErrorKind::ProcessIoFailed,
                diagnostic,
            }),

            SshOperationError::CommandFailed(remote) => {
                let result: GitCommandResult = remote.into();
                let kind = classify_git_error(&result);

                Self::Git(GitError {
                    result,
                    kind,
                    diagnostic: None,
                })
            }

            SshOperationError::Connection(err) => Self::Ssh(err),
        }
    }
}

impl From<GitError> for GitExecutionError {
    fn from(error: GitError) -> Self {
        Self::Git(error)
    }
}

impl From<SshError> for GitExecutionError {
    fn from(error: SshError) -> Self {
        Self::Ssh(error)
    }
}

impl fmt::Display for GitExecutionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git(error) => error.fmt(formatter),
            Self::Ssh(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for GitExecutionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Git(error) => Some(error),
            Self::Ssh(error) => Some(error),
        }
    }
}
