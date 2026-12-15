//! 本机跨平台进程执行器与平台路径辅助的 UniFFI 导出层。

use std::path::PathBuf;
use std::sync::Arc;

use spooky_core::process::{
    self, EnvOverride, LocalProcessRequest, LocalProcessResult, OutputMode, ProcessEnvironment,
    ProcessFailureKind, ProcessOutputSink, ProcessStdin, ProcessTerminationStatus,
};

use crate::runtime::FfiCancelToken;

/// 本机进程标准输出收集模式的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiOutputMode {
    /// 将标准输出缓冲至内存上限内，同时按需转发给实时接收端。
    Buffered,

    /// 标准输出不入内存缓冲且不受上限限制，仅原样流式转发给接收端。
    Streamed,
}

impl From<FfiOutputMode> for OutputMode {
    fn from(mode: FfiOutputMode) -> Self {
        match mode {
            FfiOutputMode::Buffered => Self::Buffered,
            FfiOutputMode::Streamed => Self::Streamed,
        }
    }
}

/// 本机进程标准输入来源的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiProcessStdin {
    /// 绑定至平台空设备，立即返回 EOF。
    None,

    /// 将字节数据写入仅当前用户可读写的隔离临时文件后作为标准输入。
    Bytes(Vec<u8>),

    /// 以只读方式打开指定路径文件并重定向为标准输入。
    FilePath(String),
}

impl From<FfiProcessStdin> for ProcessStdin {
    fn from(stdin: FfiProcessStdin) -> Self {
        match stdin {
            FfiProcessStdin::None => Self::None,
            FfiProcessStdin::Bytes(data) => Self::Bytes(data),
            FfiProcessStdin::FilePath(path) => Self::FilePath(PathBuf::from(path)),
        }
    }
}

/// 单条环境变量覆盖项的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiEnvOverride {
    /// 环境变量名。
    pub key: String,

    /// 变量值；`None` 表示从继承环境中移除该变量。
    pub value: Option<String>,
}

impl From<FfiEnvOverride> for EnvOverride {
    fn from(entry: FfiEnvOverride) -> Self {
        Self {
            key: entry.key,
            value: entry.value,
        }
    }
}

/// 子进程环境变量配置的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiProcessEnvironment {
    /// 是否继承当前父进程的环境变量。
    pub inherit_current: bool,

    /// 在继承结果之上按顺序叠加或移除的环境变量。
    pub overrides: Vec<FfiEnvOverride>,
}

impl From<FfiProcessEnvironment> for ProcessEnvironment {
    fn from(env: FfiProcessEnvironment) -> Self {
        Self {
            inherit_current: env.inherit_current,
            overrides: env.overrides.into_iter().map(Into::into).collect(),
        }
    }
}

/// 执行单个本机进程请求的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiLocalProcessRequest {
    /// 可执行文件名或路径。
    pub executable: String,

    /// 原生传递给可执行文件的参数列表，不经过任何 shell 解析。
    pub arguments: Vec<String>,

    /// 可选的工作目录。
    pub working_directory: Option<String>,

    /// 子进程环境变量配置。
    pub environment: FfiProcessEnvironment,

    /// 标准输入来源配置。
    pub stdin: FfiProcessStdin,

    /// 标准输出收集模式。
    pub output_mode: FfiOutputMode,

    /// 缓冲模式下标准输出允许保留的最大字节数。
    pub stdout_limit: u64,

    /// 标准错误允许保留的最大字节数。
    pub stderr_limit: u64,

    /// 取消时在发送强杀信号前等待进程树优雅退出的毫秒数。
    pub cancellation_grace_ms: u64,
}

impl From<FfiLocalProcessRequest> for LocalProcessRequest {
    fn from(request: FfiLocalProcessRequest) -> Self {
        Self {
            executable: request.executable,
            arguments: request.arguments,
            working_directory: request.working_directory.map(PathBuf::from),
            environment: request.environment.into(),
            stdin: request.stdin.into(),
            output_mode: request.output_mode.into(),
            stdout_limit: usize::try_from(request.stdout_limit).unwrap_or(usize::MAX),
            stderr_limit: usize::try_from(request.stderr_limit).unwrap_or(usize::MAX),
            cancellation_grace_ms: request.cancellation_grace_ms,
        }
    }
}

/// 子进程终止状态的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiTerminationStatus {
    /// 进程通过退出码正常或异常退出。
    Exited(i32),

    /// 进程因收到操作系统信号而终止。
    Signaled(i32),
}

impl From<ProcessTerminationStatus> for FfiTerminationStatus {
    fn from(status: ProcessTerminationStatus) -> Self {
        match status {
            ProcessTerminationStatus::Exited(code) => Self::Exited(code),
            ProcessTerminationStatus::Signaled(signal) => Self::Signaled(signal),
        }
    }
}

/// 本机进程执行失败类别的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiProcessFailureKind {
    /// 未发生执行器或 I/O 层面故障。
    None,

    /// 可执行文件查找或进程启动失败。
    LaunchFailed,

    /// 标准输出或标准错误超出配置上限。
    OutputLimitExceeded,

    /// 准备输入或读取管道过程中发生 I/O 错误。
    IoFailed,
}

impl From<ProcessFailureKind> for FfiProcessFailureKind {
    fn from(kind: ProcessFailureKind) -> Self {
        match kind {
            ProcessFailureKind::None => Self::None,
            ProcessFailureKind::LaunchFailed => Self::LaunchFailed,
            ProcessFailureKind::OutputLimitExceeded => Self::OutputLimitExceeded,
            ProcessFailureKind::IoFailed => Self::IoFailed,
        }
    }
}

/// 本机进程执行结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiLocalProcessResult {
    /// 收集到的标准输出字节；`Streamed` 模式下为空。
    pub stdout: Vec<u8>,

    /// 收集到的标准错误字节。
    pub stderr: Vec<u8>,

    /// 进程终止状态；取消或执行器故障提前中止时为 `None`。
    pub termination: Option<FfiTerminationStatus>,

    /// 是否因收到取消信号而中止执行。
    pub is_cancelled: bool,

    /// 执行器层面的失败类别。
    pub failure_kind: FfiProcessFailureKind,

    /// 不含用户路径与参数信息的内部诊断描述。
    pub diagnostic: Option<String>,
}

impl From<LocalProcessResult> for FfiLocalProcessResult {
    fn from(result: LocalProcessResult) -> Self {
        Self {
            stdout: result.stdout,
            stderr: result.stderr,
            termination: result.termination.map(Into::into),
            is_cancelled: result.is_cancelled,
            failure_kind: result.failure_kind.into(),
            diagnostic: result.diagnostic,
        }
    }
}

/// 宿主实现的本机进程实时输出接收端回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiProcessOutputSink: Send + Sync {
    /// 接收一段来自子进程的标准输出或标准错误数据分片。
    fn on_output(&self, data: Vec<u8>, is_error: bool);
}

/// 在共享 Tokio 运行时上异步执行本机进程。
#[uniffi::export]
pub async fn execute_local_process(
    request: FfiLocalProcessRequest,
    cancel_token: Arc<FfiCancelToken>,
    output_sink: Option<Box<dyn FfiProcessOutputSink>>,
) -> FfiLocalProcessResult {
    let core_request = LocalProcessRequest::from(request);
    let core_token = cancel_token.inner();

    let core_sink = output_sink
        .map(|inner| Arc::new(FfiProcessOutputSinkAdapter { inner }) as Arc<dyn ProcessOutputSink>);

    match spooky_core::runtime::spawn(async move {
        process::execute_local_process(core_request, core_token, core_sink).await
    })
    .await
    {
        Ok(result) => result.into(),

        Err(error) => FfiLocalProcessResult {
            stdout: Vec::new(),
            stderr: Vec::new(),
            termination: None,
            is_cancelled: false,
            failure_kind: FfiProcessFailureKind::IoFailed,
            diagnostic: Some(format!("local process task failed: {error}")),
        },
    }
}

/// 返回当前操作系统的空设备路径（Unix 为 `"/dev/null"`，Windows 为 `"NUL"`）。
#[uniffi::export]
pub fn local_null_device_path() -> String {
    process::platform::null_device_path().to_owned()
}

/// 在当前平台的 `PATH` 字符串前去重前置目录。
#[uniffi::export]
pub fn local_prepend_to_path(current_path: Option<String>, directory: String) -> String {
    process::platform::prepend_to_path(current_path.as_deref(), &directory)
}

/// 将 `FfiProcessOutputSink` 回调接口适配为 `spooky_core::process::ProcessOutputSink`。
struct FfiProcessOutputSinkAdapter {
    /// 宿主侧提供的回调实现对象。
    inner: Box<dyn FfiProcessOutputSink>,
}

impl ProcessOutputSink for FfiProcessOutputSinkAdapter {
    fn on_output(&self, data: &[u8], is_error: bool) {
        self.inner.on_output(data.to_vec(), is_error);
    }
}
