//! 跨平台宿主机能力端口契约，供各桌面平台适配层（如 `spooky-windows` 与 macOS 适配层）统一对接无头核心引擎。

use std::fmt;
use std::future::Future;
use std::pin::Pin;

pub mod environment;
pub mod interaction;
pub mod mount;
pub mod network;
pub mod script_runner;

#[cfg(test)]
mod tests;

pub use crate::engine::ports::{PersistencePort, SecretStoreError, SecretStorePort};
pub use crate::files::trash::{LocalTrashPort, RepositoryTrashResult};

pub use environment::{DiscoveredGitProgram, HostEnvironmentPort};
pub use interaction::{
    COMMAND_PLACEHOLDER, CustomTerminalConfig, CustomTerminalLaunch, CustomTerminalMethod,
    DIRECTORY_PLACEHOLDER, ExternalToolInvocation, ExternalToolKind, ExternalToolRequest,
    HostInteractionPort, NoopHostInteraction, SavePanelKind, expand_custom_terminal_arguments,
};
pub use mount::{MountPort, NoopVolumeObserver, VolumeObserverPort, VolumeObserverToken};
pub use network::{AlwaysSatisfiedNetworkMonitor, NetworkMonitorPort};
pub use script_runner::{
    CustomToolbarScriptVariable, CustomToolbarScriptVariables, RemoteUrlEntry,
    SCRIPT_COMMAND_USAGE, ScriptCallbackCommand, ScriptDiffViewAction, ScriptExecutionRequest,
    ScriptExecutionResult, ScriptRunnerError, ScriptRunnerPort, ScriptSidebarAction,
    build_script_environment,
};

/// 对象安全的跨平台端口异步返回类型别名。
pub type PlatformFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 宿主机平台适配层统一错误分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformError {
    /// 目标外部程序或工具未安装。
    ToolNotInstalled {
        /// 面向用户展示的工具产品名称。
        tool_name: String,
    },

    /// 目标文件或目录不存在。
    NotFound {
        /// 缺失的路径文本。
        path: String,
    },

    /// 请求的操作或参数不受当前宿主平台支持。
    Unsupported {
        /// 不受支持的原因说明。
        detail: String,
    },

    /// 外部程序或系统外壳启动失败。
    LaunchFailed {
        /// 原始系统诊断信息。
        diagnostic: String,
    },

    /// 底层操作系统 API 调用失败。
    System {
        /// 可选的操作系统错误码（如 Win32 `GetLastError` 或 `HRESULT`）。
        code: Option<i32>,

        /// 错误描述信息（不含敏感凭据）。
        message: String,
    },
}

impl fmt::Display for PlatformError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToolNotInstalled { tool_name } => {
                write!(formatter, "external tool is not installed: {tool_name}")
            }

            Self::NotFound { path } => write!(formatter, "path not found: {path}"),

            Self::Unsupported { detail } => write!(formatter, "unsupported operation: {detail}"),

            Self::LaunchFailed { diagnostic } => {
                write!(formatter, "failed to launch external program: {diagnostic}")
            }

            Self::System {
                code: Some(code),
                message,
            } => write!(formatter, "platform error ({code}): {message}"),

            Self::System {
                code: None,
                message,
            } => write!(formatter, "platform error: {message}"),
        }
    }
}

impl std::error::Error for PlatformError {}
