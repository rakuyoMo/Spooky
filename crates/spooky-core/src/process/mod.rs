//! 跨平台本机进程执行器与平台路径、环境、标准输入抽象。

use std::fmt;
use std::path::PathBuf;

use crate::foundation::SecretBytes;

pub mod platform;

mod executor;
mod stdin;

#[cfg(unix)]
pub(crate) mod unix;

#[cfg(windows)]
pub(crate) mod windows;

#[cfg(test)]
mod tests;

pub use executor::execute_local_process;

/// 默认标准输出内存缓冲上限（256 MiB）。
pub const DEFAULT_STDOUT_LIMIT: usize = 256 * 1024 * 1024;

/// 默认标准错误内存缓冲上限（1 MiB）。
pub const DEFAULT_STDERR_LIMIT: usize = 1024 * 1024;

/// 取消进程树时发送终止信号后的默认宽限期（毫秒）。
pub const DEFAULT_CANCELLATION_GRACE_MS: u64 = 2_000;

/// 本机进程标准输出与标准错误收集模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    /// 将标准输出与标准错误均缓冲至内存上限内，同时按需转发给实时接收端。
    Buffered,

    /// 标准输出不入内存缓冲且不受上限限制，仅原样流式转发给接收端；标准错误仍受 `stderr_limit` 缓冲保护。
    Streamed,

    /// 标准输出与标准错误均不入内存缓冲且均不受上限限制，全部原样流式转发给接收端。
    StreamedAll,
}

/// 本机进程标准输入来源。
#[derive(Clone, PartialEq, Eq)]
pub enum ProcessStdin {
    /// 绑定至平台空设备，立即返回 EOF。
    None,

    /// 将字节切片写入仅当前用户可读写的隔离临时文件后作为标准输入。
    Bytes(Vec<u8>),

    /// 以只读方式打开指定路径文件并重定向为标准输入。
    FilePath(PathBuf),

    /// 经纯内存匿名管道异步写入敏感字节，绝不落盘并在写入或中止后自动擦零。
    PipedSecret(SecretBytes),
}

impl fmt::Debug for ProcessStdin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => formatter.write_str("None"),

            Self::Bytes(bytes) => formatter.debug_tuple("Bytes").field(bytes).finish(),

            Self::FilePath(path) => formatter.debug_tuple("FilePath").field(path).finish(),

            Self::PipedSecret(_) => formatter.write_str("PipedSecret([REDACTED])"),
        }
    }
}

/// 单条环境变量覆盖项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvOverride {
    /// 环境变量名。
    pub key: String,

    /// 变量值；`None` 表示从继承环境中移除该变量。
    pub value: Option<String>,
}

/// 子进程环境变量配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessEnvironment {
    /// 是否继承当前父进程的环境变量。
    pub inherit_current: bool,

    /// 在继承结果之上按顺序叠加或移除的环境变量。
    pub overrides: Vec<EnvOverride>,
}

impl Default for ProcessEnvironment {
    fn default() -> Self {
        Self {
            inherit_current: true,
            overrides: Vec::new(),
        }
    }
}

/// 执行单个本机进程的完整请求参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalProcessRequest {
    /// 可执行文件名或路径。
    pub executable: String,

    /// 原生传递给可执行文件的参数列表，不经过任何 shell 解析。
    pub arguments: Vec<String>,

    /// 可选的工作目录。
    pub working_directory: Option<PathBuf>,

    /// 子进程环境变量配置。
    pub environment: ProcessEnvironment,

    /// 标准输入来源配置。
    pub stdin: ProcessStdin,

    /// 标准输出收集模式。
    pub output_mode: OutputMode,

    /// 缓冲模式下标准输出允许保留的最大字节数。
    pub stdout_limit: usize,

    /// 标准错误允许保留的最大字节数（`Buffered` 与 `Streamed` 模式受此限制，`StreamedAll` 模式不限流）。
    pub stderr_limit: usize,

    /// 取消时在发送强杀信号前等待进程树优雅退出的毫秒数。
    pub cancellation_grace_ms: u64,
}

/// 子进程终止状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessTerminationStatus {
    /// 进程通过退出码正常或异常退出。
    Exited(i32),

    /// 进程因收到操作系统信号而终止。
    Signaled(i32),
}

/// 本机进程执行失败类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessFailureKind {
    /// 未发生执行器或 I/O 层面故障。
    None,

    /// 可执行文件查找或进程启动失败。
    LaunchFailed,

    /// 标准输出或标准错误超出配置上限。
    OutputLimitExceeded,

    /// 准备输入或读取管道过程中发生 I/O 错误。
    IoFailed,
}

/// 本机进程执行的最终结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalProcessResult {
    /// 收集到的标准输出字节；`Streamed` 与 `StreamedAll` 模式下为空。
    pub stdout: Vec<u8>,

    /// 收集到的标准错误字节；`StreamedAll` 模式下为空。
    pub stderr: Vec<u8>,

    /// 进程终止状态；取消或执行器故障提前中止时为 `None`。
    pub termination: Option<ProcessTerminationStatus>,

    /// 是否因收到取消信号而中止执行。
    pub is_cancelled: bool,

    /// 执行器层面的失败类别。
    pub failure_kind: ProcessFailureKind,

    /// 不含用户路径与参数信息的内部诊断描述。
    pub diagnostic: Option<String>,
}

/// 本机进程实时输出回调接收端。
pub trait ProcessOutputSink: Send + Sync {
    /// 接收一段来自子进程的标准输出或标准错误数据分片。
    fn on_output(&self, data: &[u8], is_error: bool);
}
