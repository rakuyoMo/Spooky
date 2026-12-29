//! 宿主机桌面交互、外部 Diff / Merge 工具模型与自定义终端参数展开契约。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{PlatformError, PlatformFuture};

/// 本机仓库终端参数模板中的目标目录占位符。
pub const DIRECTORY_PLACEHOLDER: &str = "{directory}";

/// 服务器仓库终端参数模板中的交互式 SSH 命令占位符。
pub const COMMAND_PLACEHOLDER: &str = "{command}";

/// 导出与保存面板的场景类型，供宿主平台表现层决定默认扩展名与对话框模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavePanelKind {
    /// 导出单个历史文件版本。
    ExportSingleFile {
        /// 建议默认文件名。
        suggested_name: String,
    },

    /// 将提交版本导出为归档或新目录。
    ExportRevision {
        /// 建议默认名称（不含 `.zip` 后缀）。
        suggested_name: String,

        /// `true` 表示保存为 `.zip` 归档，`false` 表示导出为文件夹。
        archive: bool,
    },

    /// 选择保存补丁文件的目标目录。
    SavePatchDirectory,

    /// 选择批量导出条目的目标目录。
    ExportEntriesDirectory,
}

/// 跨平台外部对比或三方合并工具的分类标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExternalToolKind {
    /// Visual Studio Code。
    #[serde(rename = "vscode")]
    VisualStudioCode,

    /// Beyond Compare。
    #[serde(rename = "beyondcompare")]
    BeyondCompare,

    /// WinMerge（Windows 常用开源对比合并工具）。
    #[serde(rename = "winmerge")]
    WinMerge,

    /// KDiff3。
    #[serde(rename = "kdiff3")]
    KDiff3,

    /// Perforce P4Merge。
    #[serde(rename = "p4merge")]
    P4Merge,

    /// Araxis Merge。
    #[serde(rename = "araxismerge")]
    AraxisMerge,
}

impl ExternalToolKind {
    /// 返回与偏好存储兼容的稳定标识符字符串。
    pub const fn identifier(&self) -> &'static str {
        match self {
            Self::VisualStudioCode => "vscode",
            Self::BeyondCompare => "beyondcompare",
            Self::WinMerge => "winmerge",
            Self::KDiff3 => "kdiff3",
            Self::P4Merge => "p4merge",
            Self::AraxisMerge => "araxismerge",
        }
    }

    /// 从持久化标识符解析外部工具种类。
    pub fn from_identifier(raw: &str) -> Option<Self> {
        match raw {
            "vscode" => Some(Self::VisualStudioCode),
            "beyondcompare" => Some(Self::BeyondCompare),
            "winmerge" => Some(Self::WinMerge),
            "kdiff3" => Some(Self::KDiff3),
            "p4merge" => Some(Self::P4Merge),
            "araxismerge" => Some(Self::AraxisMerge),
            _ => None,
        }
    }

    /// 返回不随界面语言翻译的产品显示名称。
    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::VisualStudioCode => "Visual Studio Code",
            Self::BeyondCompare => "Beyond Compare",
            Self::WinMerge => "WinMerge",
            Self::KDiff3 => "KDiff3",
            Self::P4Merge => "P4Merge",
            Self::AraxisMerge => "Araxis Merge",
        }
    }

    /// 返回该工具是否支持三方冲突合并。
    pub const fn supports_merge(&self) -> bool {
        true
    }

    /// 返回该工具是否支持直接对比两个目录。
    pub const fn supports_directory_diff(self) -> bool {
        matches!(
            self,
            Self::BeyondCompare | Self::WinMerge | Self::KDiff3 | Self::AraxisMerge
        )
    }
}

/// 交给本机外部工具执行的一次比较或三方合并请求（所有路径均已落盘至本机）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalToolRequest {
    /// 比较左右两个本机文件或目录。
    Diff {
        /// 左侧（旧版）路径。
        left: PathBuf,

        /// 右侧（新版）路径。
        right: PathBuf,
    },

    /// 三方冲突合并请求。
    Merge {
        /// 我方（LOCAL）临时文件路径。
        local: PathBuf,

        /// 对方（REMOTE）临时文件路径。
        remote: PathBuf,

        /// 共同祖先（BASE）临时文件路径；无共同祖先时为空文件路径。
        base: PathBuf,

        /// 合并结果写回的目标路径。
        merged: PathBuf,

        /// 是否存在真实的共同祖先版本。
        has_base: bool,
    },
}

/// 不经 shell 展开的外部工具原生进程启动描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalToolInvocation {
    /// 外部工具可执行文件绝对路径。
    pub executable: PathBuf,

    /// 逐项直接传递给子进程的参数列表。
    pub arguments: Vec<String>,
}

/// 自定义终端的打开方式，与 `customTerminal` JSON 持久化格式对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CustomTerminalMethod {
    /// 将本机目标目录直接交给终端应用程序打开（仅适用于本机仓库）。
    OpenDirectory,

    /// 启动指定可执行程序并传入展开占位符后的参数数组。
    RunProgram,

    /// 仅启动终端应用程序，由用户自行粘贴目录路径或 SSH 命令。
    LaunchOnly,
}

/// 单类仓库（本机或远端）的自定义终端启动配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomTerminalLaunch {
    /// 启动方式。
    pub method: CustomTerminalMethod,

    /// `RunProgram` 模式下的参数模板文本。
    pub arguments: String,
}

/// 用户配置的自定义外部终端持久化模型（对应偏好键 `customTerminal`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomTerminalConfig {
    /// 终端应用程序路径。
    pub application: String,

    /// `RunProgram` 模式下执行的可执行程序路径。
    pub program: String,

    /// 本机仓库启动方式。
    pub local: CustomTerminalLaunch,

    /// 服务器仓库启动方式。
    pub remote: CustomTerminalLaunch,
}

/// 按空白与单双引号切分自定义终端参数模板，并在每个独立参数内替换占位符（替换值不再二次分词）。
///
/// 语义与 Swift `CustomTerminal.arguments(_:replacing:with:)` 逐字符一致：
/// 单引号与双引号地位相同、无反斜杠转义；空引号产生空字符串参数；未闭合引号延续至末尾。
pub fn expand_custom_terminal_arguments(
    template: &str,
    placeholder: &str,
    value: &str,
) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut has_current = false;
    let mut active_quote: Option<char> = None;

    for ch in template.chars() {
        // 处于引号内部时原样收集字符，直到遇到匹配的闭合引号。
        if let Some(opening) = active_quote {
            if ch == opening {
                active_quote = None;
            } else {
                current.push(ch);
            }

            continue;
        }

        // 引号只界定参数内容本身不进入结果，相邻引号或文字仍归属同一参数。
        if ch == '\'' || ch == '"' {
            active_quote = Some(ch);
            has_current = true;
            continue;
        }

        // 引号外的空白字符结束当前参数。
        if ch.is_whitespace() {
            if has_current {
                arguments.push(std::mem::take(&mut current));
                has_current = false;
            }

            continue;
        }

        current.push(ch);
        has_current = true;
    }

    if has_current {
        arguments.push(current);
    }

    if placeholder.is_empty() {
        return arguments;
    }

    arguments
        .into_iter()
        .map(|arg| arg.replace(placeholder, value))
        .collect()
}

/// 宿主桌面交互端口：封装系统提示音、剪贴板、打开网址 / 文件、文件管理器定位、系统通知与文件面板。
pub trait HostInteractionPort: Send + Sync + 'static {
    /// 播放系统提示音。
    fn beep(&self);

    /// 将纯文本写入系统通用剪贴板。
    fn copy_text(&self, text: &str) -> Result<(), PlatformError>;

    /// 调用系统默认浏览器或协议处理程序打开 URL。
    fn open_url(&self, url: &str) -> Result<(), PlatformError>;

    /// 使用指定应用程序打开本机文件列表；`application` 为 `None` 时交由各文件默认程序打开。
    fn open_files(
        &self,
        paths: &[PathBuf],
        application: Option<&Path>,
    ) -> Result<(), PlatformError>;

    /// 在系统文件管理器（如 Windows Explorer 或 macOS Finder）中选中并高亮指定路径列表。
    fn reveal_in_file_manager(&self, paths: &[PathBuf]) -> Result<(), PlatformError>;

    /// 弹出保存文件或选择目录面板；无界面层（Stage 6）默认返回 `None`，由桌面表现层（Stage 7 Tauri）覆盖。
    fn choose_destination(&self, _kind: SavePanelKind) -> PlatformFuture<'_, Option<PathBuf>> {
        Box::pin(async { None })
    }

    /// 弹出应用程序选择面板；无界面层默认返回 `None`，由桌面表现层覆盖。
    fn choose_application(&self) -> PlatformFuture<'_, Option<PathBuf>> {
        Box::pin(async { None })
    }

    /// 按文件名（扩展名）查询本机关联的默认打开程序路径。
    fn default_application_for_file_name(&self, file_name: &str) -> Option<PathBuf>;

    /// 读取本机应用程序的跨平台规范标识符（如将 `Code.exe` 映射为 `"com.microsoft.VSCode"` 以支持 Remote SSH）。
    fn application_identifier(&self, application: &Path) -> Option<String>;

    /// 发送桌面系统通知（如 Windows Toast 通知或 macOS 通知中心横幅）。
    fn post_notification(
        &self,
        title: &str,
        subtitle: &str,
        body: Option<&str>,
    ) -> Result<(), PlatformError>;
}

/// 不触发任何宿主桌面副作用的空实现，供无头核心引擎与单元测试使用。
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopHostInteraction;

impl NoopHostInteraction {
    /// 创建空桌面交互端口实例。
    pub const fn new() -> Self {
        Self
    }
}

impl HostInteractionPort for NoopHostInteraction {
    fn beep(&self) {}

    fn copy_text(&self, _text: &str) -> Result<(), PlatformError> {
        Ok(())
    }

    fn open_url(&self, _url: &str) -> Result<(), PlatformError> {
        Ok(())
    }

    fn open_files(
        &self,
        _paths: &[PathBuf],
        _application: Option<&Path>,
    ) -> Result<(), PlatformError> {
        Ok(())
    }

    fn reveal_in_file_manager(&self, _paths: &[PathBuf]) -> Result<(), PlatformError> {
        Ok(())
    }

    fn default_application_for_file_name(&self, _file_name: &str) -> Option<PathBuf> {
        None
    }

    fn application_identifier(&self, _application: &Path) -> Option<String> {
        None
    }

    fn post_notification(
        &self,
        _title: &str,
        _subtitle: &str,
        _body: Option<&str>,
    ) -> Result<(), PlatformError> {
        Ok(())
    }
}
