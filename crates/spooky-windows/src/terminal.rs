//! Windows 终端应用发现与仓库启动器（Windows Terminal、PowerShell、Git Bash、WezTerm 与自定义终端）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use spooky_core::callback::quote_git_shell_path;
use spooky_core::engine::wire::{EngineRepositoryLocation, base64_encode};
use spooky_core::platform::{
    COMMAND_PLACEHOLDER, CustomTerminalConfig, CustomTerminalMethod, DIRECTORY_PLACEHOLDER,
    PlatformError, expand_custom_terminal_arguments,
};
use spooky_core::process::platform::TargetPlatform;
use spooky_core::ssh::config::{default_ssh_executable, posix_shell_quote, validate_location};

use crate::environment::{
    WindowsEnvironmentSnapshot, join_windows_path, normalize_windows_dedup_key,
    resolve_in_path_list, strip_wrapping_quotes,
};

/// Windows 平台内置支持的终端应用程序枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WindowsTerminalApp {
    /// Windows Terminal（`wt.exe`）。
    #[serde(rename = "windows-terminal")]
    WindowsTerminal,

    /// PowerShell 7+（`pwsh.exe`）。
    #[serde(rename = "pwsh")]
    PowerShell7,

    /// Windows 内置 PowerShell 5.1（`powershell.exe`）。
    #[serde(rename = "windows-powershell")]
    WindowsPowerShell,

    /// Git for Windows 附带的 Git Bash（`git-bash.exe` / `usr\bin\bash.exe`）。
    #[serde(rename = "git-bash")]
    GitBash,

    /// Windows 命令提示符（`cmd.exe`）。
    #[serde(rename = "cmd")]
    CommandPrompt,

    /// WezTerm（`wezterm-gui.exe` / `wezterm.exe`）。
    #[serde(rename = "wezterm")]
    WezTerm,
}

impl WindowsTerminalApp {
    /// 按默认展示与推荐优先顺序返回全部内置 Windows 终端列表。
    pub const fn all() -> &'static [Self] {
        &[
            Self::WindowsTerminal,
            Self::PowerShell7,
            Self::WindowsPowerShell,
            Self::GitBash,
            Self::CommandPrompt,
            Self::WezTerm,
        ]
    }

    /// 返回持久化到设置存储中的稳定标识符字符串。
    pub const fn identifier(&self) -> &'static str {
        match self {
            Self::WindowsTerminal => "windows-terminal",
            Self::PowerShell7 => "pwsh",
            Self::WindowsPowerShell => "windows-powershell",
            Self::GitBash => "git-bash",
            Self::CommandPrompt => "cmd",
            Self::WezTerm => "wezterm",
        }
    }

    /// 从持久化标识符解析内置终端枚举。
    pub fn from_identifier(raw: &str) -> Option<Self> {
        match raw {
            "windows-terminal" => Some(Self::WindowsTerminal),
            "pwsh" => Some(Self::PowerShell7),
            "windows-powershell" => Some(Self::WindowsPowerShell),
            "git-bash" => Some(Self::GitBash),
            "cmd" => Some(Self::CommandPrompt),
            "wezterm" => Some(Self::WezTerm),
            _ => None,
        }
    }

    /// 返回不随界面语言翻译的终端产品显示名称。
    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::WindowsTerminal => "Windows Terminal",
            Self::PowerShell7 => "PowerShell 7",
            Self::WindowsPowerShell => "Windows PowerShell",
            Self::GitBash => "Git Bash",
            Self::CommandPrompt => "Command Prompt",
            Self::WezTerm => "WezTerm",
        }
    }
}

/// 本机已安装且可直接启动的单个 Windows 终端程序。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredTerminal {
    /// 终端类型枚举。
    pub app: WindowsTerminalApp,

    /// 可执行文件绝对路径。
    pub executable: PathBuf,
}

/// 启动终端进程的完整原生描述（所有本机路径与远端参数均安全传递，零命令注入）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLaunchSpec {
    /// 终端可执行文件绝对路径或程序名。
    pub executable: PathBuf,

    /// 直接传递给操作系统的原生参数数组。
    pub arguments: Vec<String>,

    /// 可选子进程工作目录（用于安全进入本机工作区目录）。
    pub working_directory: Option<PathBuf>,

    /// 启动子进程时附加注入的环境变量键值对（如 MSYS2 `CHERE_INVOKING=1`）。
    pub environment_overrides: Vec<(String, String)>,

    /// 控制台子系统程序启动时是否显式创建独立可见控制台窗口（`CREATE_NEW_CONSOLE`）。
    pub create_new_console: bool,
}

/// 自定义终端配置解析后的最终执行动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomTerminalAction {
    /// 启动指定可执行程序并传入占位符展开后的参数数组（对应 `RunProgram`）。
    Spawn(TerminalLaunchSpec),

    /// 将本机目录直接交给终端应用程序打开（对应本机仓库的 `OpenDirectory`）。
    OpenDirectory {
        /// 终端应用程序可执行文件路径。
        application: PathBuf,

        /// 本机仓库工作区目录。
        directory: PathBuf,
    },

    /// 仅启动终端应用程序，由用户手动粘贴目录路径或 SSH 命令（对应 `LaunchOnly` 及远端 `OpenDirectory`）。
    LaunchOnly {
        /// 终端应用程序可执行文件路径。
        application: PathBuf,
    },
}

/// 在当前 Windows 宿主机上探测指定内置终端的安装路径。
pub fn discover_terminal(app: WindowsTerminalApp) -> Option<DiscoveredTerminal> {
    let snapshot = WindowsEnvironmentSnapshot::from_current_host();

    #[cfg(windows)]
    let app_path_lookup = crate::environment::read_app_path_registry;

    #[cfg(not(windows))]
    let app_path_lookup = |_: &str| -> Option<String> { None };

    discover_terminal_with_probes(app, &snapshot, app_path_lookup, |candidate| {
        Path::new(candidate).is_file()
    })
}

/// 扫描全部内置 Windows 终端，返回本机已安装的列表（保持默认顺序）。
pub fn discover_installed_terminals() -> Vec<DiscoveredTerminal> {
    WindowsTerminalApp::all()
        .iter()
        .copied()
        .filter_map(discover_terminal)
        .collect()
}

/// 纯函数探测指定 Windows 终端安装位置，支持跨平台单元测试注入环境、注册表与文件存在探针。
pub fn discover_terminal_with_probes<R, E>(
    app: WindowsTerminalApp,
    snapshot: &WindowsEnvironmentSnapshot,
    mut read_app_path: R,
    mut file_exists: E,
) -> Option<DiscoveredTerminal>
where
    R: FnMut(&str) -> Option<String>,
    E: FnMut(&str) -> bool,
{
    let candidates =
        collect_terminal_candidates(app, snapshot, &mut read_app_path, &mut file_exists);

    candidates
        .into_iter()
        .find(|candidate| file_exists(candidate))
        .map(|executable| DiscoveredTerminal {
            app,
            executable: PathBuf::from(executable),
        })
}

/// 构造在远端服务器执行的安全 POSIX 进入命令：`cd -- '<escaped>' && exec "$SHELL" -l`（无 PTY 时附加 `-i`）。
pub fn remote_posix_enter_command(remote_path: &str, interactive_fallback: bool) -> String {
    let quoted_path = posix_shell_quote(remote_path);

    if interactive_fallback {
        format!(r#"cd -- {quoted_path} && exec "$SHELL" -l -i"#)
    } else {
        format!(r#"cd -- {quoted_path} && exec "$SHELL" -l"#)
    }
}

/// 构造包含 `-t` 被服务器 `no-pty` 拒绝退出 255 时回退 `-T ... -i` 逻辑的 POSIX shell SSH 命令串。
///
/// 用于 Git Bash 以及自定义终端的 `{command}` 占位符，与 macOS `TerminalApplication.swift` 语义保持一致。
pub fn remote_posix_ssh_command(
    ssh_executable: &str,
    host: &str,
    remote_path: &str,
    windows_msys_ssh_path: bool,
) -> String {
    let ssh_token = if windows_msys_ssh_path {
        quote_git_shell_path(ssh_executable, TargetPlatform::Windows)
    } else {
        posix_shell_quote(ssh_executable)
    };

    let primary = build_ssh_arguments(host, remote_path, true)
        .into_iter()
        .map(|arg| posix_shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ");

    let fallback = build_ssh_arguments(host, remote_path, false)
        .into_iter()
        .map(|arg| posix_shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ");

    format!("{ssh_token} {primary} || {{ [ $? -eq 255 ] && {ssh_token} {fallback}; }}")
}

/// 构造零词法注入的纯 ASCII PowerShell SSH 启动脚本，包含与 macOS 一致的退出码 `255` 回退 `-T ... -i` 逻辑。
///
/// 所有动态参数（`ssh` 可执行路径、主机别名与远端 POSIX 命令）统一经 UTF-8 Base64 还原后再以数组展开调用，
/// 彻底免疫 PowerShell 单引号、Unicode 智能单引号（`U+2018..=U+201B`）、`$`、反引号及换行词法逃逸。
pub fn remote_powershell_ssh_command(
    ssh_executable: &str,
    host: &str,
    remote_path: &str,
) -> String {
    let ssh_expr = powershell_base64_utf8_expr(ssh_executable);
    let host_expr = powershell_base64_utf8_expr(host);
    let enter_pty_expr =
        powershell_base64_utf8_expr(&remote_posix_enter_command(remote_path, false));
    let enter_no_pty_expr =
        powershell_base64_utf8_expr(&remote_posix_enter_command(remote_path, true));

    format!(
        "$sshExe = {ssh_expr}; \
         $primaryArgs = @('-t', '-a', '-o', 'ForwardAgent=no', '-o', 'StrictHostKeyChecking=yes', '--', {host_expr}, {enter_pty_expr}); \
         & $sshExe @primaryArgs; \
         if ($LASTEXITCODE -eq 255) {{ \
             $fallbackArgs = @('-T', '-a', '-o', 'ForwardAgent=no', '-o', 'StrictHostKeyChecking=yes', '--', {host_expr}, {enter_no_pty_expr}); \
             & $sshExe @fallbackArgs \
         }}"
    )
}

/// 将 PowerShell 脚本按 UTF-16LE Base64 编码，供 `-EncodedCommand` 参数安全传递，彻底隔绝 `cmd.exe` 元字符解析。
pub fn encode_powershell_command_utf16le_base64(script: &str) -> String {
    let mut utf16le_bytes = Vec::with_capacity(script.len() * 2);

    for unit in script.encode_utf16() {
        utf16le_bytes.extend_from_slice(&unit.to_le_bytes());
    }

    base64_encode(&utf16le_bytes)
}

/// 纯函数组装内置 Windows 终端打开本机或远端仓库的原生进程启动参数（零命令注入）。
pub fn build_terminal_launch(
    app: WindowsTerminalApp,
    executable: &Path,
    location: &EngineRepositoryLocation,
    ssh_executable: &str,
) -> Result<TerminalLaunchSpec, PlatformError> {
    match location {
        EngineRepositoryLocation::Local { path } => {
            build_local_terminal_launch(app, executable, path)
        }

        EngineRepositoryLocation::Remote { host, path } => {
            validate_remote_target(host, path)?;
            Ok(build_remote_terminal_launch(
                app,
                executable,
                ssh_executable,
                host,
                path,
            ))
        }
    }
}

/// 纯函数解析 `CustomTerminalConfig` 并展开 `{directory}` / `{command}` 占位符生成可执行动作。
pub fn build_custom_terminal_launch(
    config: &CustomTerminalConfig,
    location: &EngineRepositoryLocation,
    ssh_executable: &str,
) -> Result<CustomTerminalAction, PlatformError> {
    let launch = match location {
        EngineRepositoryLocation::Local { path } => {
            validate_local_path(path)?;
            &config.local
        }

        EngineRepositoryLocation::Remote { host, path } => {
            validate_remote_target(host, path)?;
            &config.remote
        }
    };

    match (launch.method, location) {
        (CustomTerminalMethod::OpenDirectory, EngineRepositoryLocation::Local { path }) => {
            let application =
                non_empty_config_path(&config.application, "custom terminal application")?;

            Ok(CustomTerminalAction::OpenDirectory {
                application,
                directory: PathBuf::from(path),
            })
        }

        // 服务器仓库没有本机目录可交，按 `CustomTerminal.swift` 约定退化为仅启动应用程序。
        (CustomTerminalMethod::OpenDirectory, EngineRepositoryLocation::Remote { .. })
        | (CustomTerminalMethod::LaunchOnly, _) => {
            let application =
                non_empty_config_path(&config.application, "custom terminal application")?;
            Ok(CustomTerminalAction::LaunchOnly { application })
        }

        (CustomTerminalMethod::RunProgram, EngineRepositoryLocation::Local { path }) => {
            let program = non_empty_config_path(&config.program, "custom terminal program")?;
            let arguments =
                expand_custom_terminal_arguments(&launch.arguments, DIRECTORY_PLACEHOLDER, path);

            Ok(CustomTerminalAction::Spawn(TerminalLaunchSpec {
                executable: program,
                arguments,
                working_directory: Some(PathBuf::from(path)),
                environment_overrides: Vec::new(),
                create_new_console: false,
            }))
        }

        (CustomTerminalMethod::RunProgram, EngineRepositoryLocation::Remote { host, path }) => {
            let program = non_empty_config_path(&config.program, "custom terminal program")?;
            let command = remote_posix_ssh_command(ssh_executable, host, path, false);
            let arguments =
                expand_custom_terminal_arguments(&launch.arguments, COMMAND_PLACEHOLDER, &command);

            Ok(CustomTerminalAction::Spawn(TerminalLaunchSpec {
                executable: program,
                arguments,
                working_directory: None,
                environment_overrides: Vec::new(),
                create_new_console: false,
            }))
        }
    }
}

/// 按已组装好的 `TerminalLaunchSpec` 异步不阻塞地派生终端进程。
pub fn launch_terminal_spec(spec: &TerminalLaunchSpec) -> Result<(), PlatformError> {
    let mut command = std::process::Command::new(&spec.executable);
    command.args(&spec.arguments);

    if let Some(dir) = &spec.working_directory {
        command.current_dir(dir);
    }

    for (key, value) in &spec.environment_overrides {
        command.env(key, value);
    }

    #[cfg(windows)]
    if spec.create_new_console {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE;

        command.creation_flags(CREATE_NEW_CONSOLE);
    }

    command
        .spawn()
        .map_err(|error| PlatformError::LaunchFailed {
            diagnostic: error.to_string(),
        })?;

    Ok(())
}

/// 自动发现指定内置 Windows 终端并在本机或远端仓库位置启动它。
pub fn launch_terminal(
    app: WindowsTerminalApp,
    location: &EngineRepositoryLocation,
    ssh_executable: Option<&str>,
) -> Result<(), PlatformError> {
    let discovered = discover_terminal(app).ok_or_else(|| PlatformError::ToolNotInstalled {
        tool_name: app.display_name().to_owned(),
    })?;

    if let EngineRepositoryLocation::Local { path } = location
        && !Path::new(path).is_dir()
    {
        return Err(PlatformError::NotFound { path: path.clone() });
    }

    let resolved_ssh = ssh_executable
        .filter(|value| !value.is_empty())
        .map_or_else(default_ssh_executable, str::to_owned);

    let spec = build_terminal_launch(app, &discovered.executable, location, &resolved_ssh)?;
    launch_terminal_spec(&spec)
}

/// 按用户配置的自定义终端启动本机或远端仓库。
pub fn launch_custom_terminal(
    config: &CustomTerminalConfig,
    location: &EngineRepositoryLocation,
    ssh_executable: Option<&str>,
) -> Result<(), PlatformError> {
    if let EngineRepositoryLocation::Local { path } = location
        && !Path::new(path).is_dir()
    {
        return Err(PlatformError::NotFound { path: path.clone() });
    }

    let resolved_ssh = ssh_executable
        .filter(|value| !value.is_empty())
        .map_or_else(default_ssh_executable, str::to_owned);

    let action = build_custom_terminal_launch(config, location, &resolved_ssh)?;

    match action {
        CustomTerminalAction::Spawn(spec) => {
            if is_explicit_executable_path(&spec.executable) && !spec.executable.is_file() {
                return Err(PlatformError::ToolNotInstalled {
                    tool_name: spec.executable.to_string_lossy().into_owned(),
                });
            }

            launch_terminal_spec(&spec)
        }

        CustomTerminalAction::OpenDirectory {
            application,
            directory,
        } => {
            if !application.is_file() {
                return Err(PlatformError::ToolNotInstalled {
                    tool_name: application.to_string_lossy().into_owned(),
                });
            }

            let spec = TerminalLaunchSpec {
                executable: application,
                arguments: vec![directory.to_string_lossy().into_owned()],
                working_directory: Some(directory),
                environment_overrides: Vec::new(),
                create_new_console: false,
            };

            launch_terminal_spec(&spec)
        }

        CustomTerminalAction::LaunchOnly { application } => {
            if !application.is_file() {
                return Err(PlatformError::ToolNotInstalled {
                    tool_name: application.to_string_lossy().into_owned(),
                });
            }

            let spec = TerminalLaunchSpec {
                executable: application,
                arguments: Vec::new(),
                working_directory: None,
                environment_overrides: Vec::new(),
                create_new_console: false,
            };

            launch_terminal_spec(&spec)
        }
    }
}

/// 组装内置终端打开本机仓库目录的启动描述：完全依靠 `current_dir` 或终端原生目录参数，不拼接脚本源码。
fn build_local_terminal_launch(
    app: WindowsTerminalApp,
    executable: &Path,
    path: &str,
) -> Result<TerminalLaunchSpec, PlatformError> {
    validate_local_path(path)?;

    let working_directory = Some(PathBuf::from(path));
    let mut environment_overrides = Vec::new();

    let (arguments, create_new_console) = match app {
        // Windows Terminal 固定传 `-d .` 并配合 `working_directory`，彻底阻止任意路径字符进入 `wt.exe` 命令解析器。
        WindowsTerminalApp::WindowsTerminal => (vec!["-d".to_owned(), ".".to_owned()], false),

        // PowerShell 直接通过 `current_dir` 继承工作区目录，严禁将本机路径拼进 `-Command`。
        WindowsTerminalApp::PowerShell7 | WindowsTerminalApp::WindowsPowerShell => {
            (vec!["-NoExit".to_owned()], true)
        }

        // `git-bash.exe` 为 mintty GUI 入口并支持 `--cd=<path>`；回退 `bash.exe` 时注入 `CHERE_INVOKING=1` 阻止 `/etc/profile` 切回 `$HOME`。
        WindowsTerminalApp::GitBash => {
            if is_git_bash_gui_executable(executable) {
                (vec![format!("--cd={path}")], false)
            } else {
                environment_overrides.push(("CHERE_INVOKING".to_owned(), "1".to_owned()));
                (vec!["--login".to_owned(), "-i".to_owned()], true)
            }
        }

        // `cmd.exe` 无参数启动并继承 `current_dir`，避免 `/K cd ...` 解析路径中的 `&`、`|` 或 `%VAR%`。
        WindowsTerminalApp::CommandPrompt => (Vec::new(), true),

        WindowsTerminalApp::WezTerm => (
            vec!["start".to_owned(), "--cwd".to_owned(), path.to_owned()],
            false,
        ),
    };

    Ok(TerminalLaunchSpec {
        executable: executable.to_path_buf(),
        arguments,
        working_directory,
        environment_overrides,
        create_new_console,
    })
}

/// 组装内置终端连接远端 SSH 仓库的启动描述。
fn build_remote_terminal_launch(
    app: WindowsTerminalApp,
    executable: &Path,
    ssh_executable: &str,
    host: &str,
    remote_path: &str,
) -> TerminalLaunchSpec {
    match app {
        // Windows Terminal 委派纯 Base64 的 PowerShell `-EncodedCommand`，天然免疫 `;` / `"` 重拼并保留 `255` 回退。
        WindowsTerminalApp::WindowsTerminal => {
            let encoded = encode_remote_powershell_ssh(ssh_executable, host, remote_path);

            TerminalLaunchSpec {
                executable: executable.to_path_buf(),
                arguments: vec![
                    "--".to_owned(),
                    "powershell.exe".to_owned(),
                    "-NoLogo".to_owned(),
                    "-NoProfile".to_owned(),
                    "-EncodedCommand".to_owned(),
                    encoded,
                ],
                working_directory: None,
                environment_overrides: Vec::new(),
                create_new_console: false,
            }
        }

        // PowerShell 7 / Windows PowerShell 统一走 `-NoLogo -NoProfile -EncodedCommand`，彻底隔绝 `-Command` 剥离双引号与智能单引号逃逸。
        WindowsTerminalApp::PowerShell7 | WindowsTerminalApp::WindowsPowerShell => {
            let encoded = encode_remote_powershell_ssh(ssh_executable, host, remote_path);

            TerminalLaunchSpec {
                executable: executable.to_path_buf(),
                arguments: vec![
                    "-NoLogo".to_owned(),
                    "-NoProfile".to_owned(),
                    "-EncodedCommand".to_owned(),
                    encoded,
                ],
                working_directory: None,
                environment_overrides: Vec::new(),
                create_new_console: true,
            }
        }

        // Git Bash 内部执行逐参数 POSIX 单引号转义的 SSH 命令与 255 回退逻辑。
        WindowsTerminalApp::GitBash => {
            let command = remote_posix_ssh_command(ssh_executable, host, remote_path, true);
            let is_gui = is_git_bash_gui_executable(executable);
            let flag = if is_gui { "-c" } else { "-lc" };

            TerminalLaunchSpec {
                executable: executable.to_path_buf(),
                arguments: vec![flag.to_owned(), command],
                working_directory: None,
                environment_overrides: Vec::new(),
                create_new_console: !is_gui,
            }
        }

        // `cmd.exe` 经由纯 Base64 的 `-EncodedCommand` 委派 PowerShell 执行，彻底杜绝 `%VAR%` / `&` / `|` 注入并保留 255 回退。
        WindowsTerminalApp::CommandPrompt => {
            let encoded = encode_remote_powershell_ssh(ssh_executable, host, remote_path);

            TerminalLaunchSpec {
                executable: executable.to_path_buf(),
                arguments: vec![
                    "/D".to_owned(),
                    "/C".to_owned(),
                    "powershell.exe".to_owned(),
                    "-NoLogo".to_owned(),
                    "-NoProfile".to_owned(),
                    "-EncodedCommand".to_owned(),
                    encoded,
                ],
                working_directory: None,
                environment_overrides: Vec::new(),
                create_new_console: true,
            }
        }

        // WezTerm 统一经由纯 Base64 PowerShell `-EncodedCommand` 执行远端 SSH，自动具备 `255` 回退且零元字符暴露。
        WindowsTerminalApp::WezTerm => {
            let encoded = encode_remote_powershell_ssh(ssh_executable, host, remote_path);

            TerminalLaunchSpec {
                executable: executable.to_path_buf(),
                arguments: vec![
                    "start".to_owned(),
                    "--".to_owned(),
                    "powershell.exe".to_owned(),
                    "-NoLogo".to_owned(),
                    "-NoProfile".to_owned(),
                    "-EncodedCommand".to_owned(),
                    encoded,
                ],
                working_directory: None,
                environment_overrides: Vec::new(),
                create_new_console: false,
            }
        }
    }
}

/// 生成远端 SSH 的 UTF-16LE Base64 编码 PowerShell 启动载荷。
fn encode_remote_powershell_ssh(ssh_executable: &str, host: &str, remote_path: &str) -> String {
    let script = remote_powershell_ssh_command(ssh_executable, host, remote_path);
    encode_powershell_command_utf16le_base64(&script)
}

/// 构造系统 `ssh` 连接远端仓库的参数数组（显式禁用 agent 转发并开启严格主机密钥校验）。
fn build_ssh_arguments(host: &str, remote_path: &str, allocate_pty: bool) -> Vec<String> {
    let pty_flag = if allocate_pty { "-t" } else { "-T" };
    let enter_command = remote_posix_enter_command(remote_path, !allocate_pty);

    vec![
        pty_flag.to_owned(),
        "-a".to_owned(),
        "-o".to_owned(),
        "ForwardAgent=no".to_owned(),
        "-o".to_owned(),
        "StrictHostKeyChecking=yes".to_owned(),
        "--".to_owned(),
        host.to_owned(),
        enter_command,
    ]
}

/// 按终端类型收集有序且去重的候选可执行文件路径。
fn collect_terminal_candidates<R, E>(
    app: WindowsTerminalApp,
    snapshot: &WindowsEnvironmentSnapshot,
    read_app_path: &mut R,
    file_exists: &mut E,
) -> Vec<String>
where
    R: FnMut(&str) -> Option<String>,
    E: FnMut(&str) -> bool,
{
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();

    match app {
        WindowsTerminalApp::WindowsTerminal => {
            if let Some(dir) = non_empty_opt(snapshot.local_app_data.as_deref()) {
                push_unique(
                    &mut candidates,
                    &mut seen,
                    join_windows_path(dir, r"Microsoft\WindowsApps\wt.exe"),
                );
            }

            extend_from_path(&mut candidates, &mut seen, "wt.exe", snapshot, file_exists);
        }

        WindowsTerminalApp::PowerShell7 => {
            collect_pwsh_candidates(&mut candidates, &mut seen, snapshot, file_exists);
        }

        WindowsTerminalApp::WindowsPowerShell => {
            if let Some(root) = non_empty_opt(snapshot.system_root.as_deref()) {
                push_unique(
                    &mut candidates,
                    &mut seen,
                    join_windows_path(root, r"System32\WindowsPowerShell\v1.0\powershell.exe"),
                );
            }

            extend_from_path(
                &mut candidates,
                &mut seen,
                "powershell.exe",
                snapshot,
                file_exists,
            );
        }

        WindowsTerminalApp::GitBash => {
            collect_git_bash_candidates(&mut candidates, &mut seen, snapshot, file_exists);
        }

        WindowsTerminalApp::CommandPrompt => {
            if let Some(root) = non_empty_opt(snapshot.system_root.as_deref()) {
                push_unique(
                    &mut candidates,
                    &mut seen,
                    join_windows_path(root, r"System32\cmd.exe"),
                );
            }

            extend_from_path(&mut candidates, &mut seen, "cmd.exe", snapshot, file_exists);
        }

        WindowsTerminalApp::WezTerm => {
            collect_wezterm_candidates(
                &mut candidates,
                &mut seen,
                snapshot,
                read_app_path,
                file_exists,
            );
        }
    }

    candidates
}

/// 收集 PowerShell 7（`pwsh.exe`）候选安装路径。
fn collect_pwsh_candidates<E>(
    candidates: &mut Vec<String>,
    seen: &mut HashSet<String>,
    snapshot: &WindowsEnvironmentSnapshot,
    file_exists: &mut E,
) where
    E: FnMut(&str) -> bool,
{
    if let Some(dir) = non_empty_opt(snapshot.program_files.as_deref()) {
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"PowerShell\7\pwsh.exe"),
        );
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"PowerShell\7-preview\pwsh.exe"),
        );
    }

    if let Some(dir) = non_empty_opt(snapshot.local_app_data.as_deref()) {
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"Microsoft\WindowsApps\pwsh.exe"),
        );
    }

    if let Some(dir) = non_empty_opt(snapshot.user_profile.as_deref()) {
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"scoop\apps\pwsh\current\pwsh.exe"),
        );
    }

    extend_from_path(candidates, seen, "pwsh.exe", snapshot, file_exists);
}

/// 收集 Git Bash（优先 GUI `git-bash.exe`，再回退 `usr\bin\bash.exe`）候选路径。
fn collect_git_bash_candidates<E>(
    candidates: &mut Vec<String>,
    seen: &mut HashSet<String>,
    snapshot: &WindowsEnvironmentSnapshot,
    file_exists: &mut E,
) where
    E: FnMut(&str) -> bool,
{
    let mut git_roots = Vec::new();

    for reg_root in &snapshot.git_registry_install_paths {
        let trimmed = strip_wrapping_quotes(reg_root.trim());

        if !trimmed.is_empty() {
            git_roots.push(trimmed.to_owned());
        }
    }

    if let Some(dir) = non_empty_opt(snapshot.program_files.as_deref()) {
        git_roots.push(join_windows_path(dir, "Git"));
    }

    if let Some(dir) = non_empty_opt(snapshot.program_files_x86.as_deref()) {
        git_roots.push(join_windows_path(dir, "Git"));
    }

    if let Some(dir) = non_empty_opt(snapshot.local_app_data.as_deref()) {
        git_roots.push(join_windows_path(dir, r"Programs\Git"));
    }

    if let Some(dir) = non_empty_opt(snapshot.user_profile.as_deref()) {
        git_roots.push(join_windows_path(dir, r"scoop\apps\git\current"));
    }

    // 优先匹配所有 Git 根目录下的 GUI `git-bash.exe`，再回退 `usr\bin\bash.exe`。
    for root in &git_roots {
        push_unique(candidates, seen, join_windows_path(root, "git-bash.exe"));
    }

    extend_from_path(candidates, seen, "git-bash.exe", snapshot, file_exists);

    for root in &git_roots {
        push_unique(
            candidates,
            seen,
            join_windows_path(root, r"usr\bin\bash.exe"),
        );
    }
}

/// 收集 WezTerm（优先 `wezterm-gui.exe`，次选 `wezterm.exe`）候选安装路径。
fn collect_wezterm_candidates<R, E>(
    candidates: &mut Vec<String>,
    seen: &mut HashSet<String>,
    snapshot: &WindowsEnvironmentSnapshot,
    read_app_path: &mut R,
    file_exists: &mut E,
) where
    R: FnMut(&str) -> Option<String>,
    E: FnMut(&str) -> bool,
{
    for reg_name in ["wezterm-gui.exe", "wezterm.exe"] {
        if let Some(raw) = read_app_path(reg_name) {
            let trimmed = strip_wrapping_quotes(raw.trim());

            if !trimmed.is_empty() {
                push_unique(candidates, seen, trimmed.to_owned());
            }
        }
    }

    let program_files = non_empty_opt(snapshot.program_files.as_deref());
    let local_app_data = non_empty_opt(snapshot.local_app_data.as_deref());

    if let Some(dir) = program_files {
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"WezTerm\wezterm-gui.exe"),
        );
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"WezTerm\wezterm.exe"),
        );
    }

    if let Some(dir) = local_app_data {
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"Programs\WezTerm\wezterm-gui.exe"),
        );
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"Programs\WezTerm\wezterm.exe"),
        );
    }

    if let Some(dir) = non_empty_opt(snapshot.user_profile.as_deref()) {
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"scoop\apps\wezterm\current\wezterm-gui.exe"),
        );
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"scoop\apps\wezterm\current\wezterm.exe"),
        );
    }

    extend_from_path(candidates, seen, "wezterm-gui.exe", snapshot, file_exists);
    extend_from_path(candidates, seen, "wezterm.exe", snapshot, file_exists);
}

/// 过滤空字符串目录项。
fn non_empty_opt(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

/// 将任意 UTF-8 字符串编码为纯 ASCII Base64 还原的 PowerShell 表达式，杜绝任何字符级词法逃逸。
fn powershell_base64_utf8_expr(value: &str) -> String {
    let encoded = base64_encode(value.as_bytes());
    format!(
        "[System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{encoded}'))"
    )
}

/// 判断 Git Bash 可执行文件是否为 GUI 入口 `git-bash.exe`。
fn is_git_bash_gui_executable(executable: &Path) -> bool {
    let raw = executable.to_string_lossy();
    let leaf = raw
        .split(['/', '\\'])
        .rfind(|segment| !segment.is_empty())
        .unwrap_or("");

    leaf.eq_ignore_ascii_case("git-bash.exe")
}

/// 判断可执行文件路径是否包含显式目录或盘符分隔符。
fn is_explicit_executable_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let bytes = text.as_bytes();
    let has_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';

    text.contains('/') || text.contains('\\') || has_drive
}

/// 校验本机仓库路径非空且不含 NUL 字节。
fn validate_local_path(path: &str) -> Result<(), PlatformError> {
    if path.is_empty() || path.as_bytes().contains(&0) {
        return Err(PlatformError::Unsupported {
            detail: "local repository path is empty or contains NUL".to_owned(),
        });
    }

    Ok(())
}

/// 校验远端主机别名与绝对路径，复用核心层 SSH 位置约束。
fn validate_remote_target(host: &str, path: &str) -> Result<(), PlatformError> {
    validate_location(host, path, false).map_err(|error| PlatformError::Unsupported {
        detail: error.to_string(),
    })
}

/// 校验自定义终端配置中的程序或应用路径字段非空且无 NUL 字节。
fn non_empty_config_path(raw: &str, label: &str) -> Result<PathBuf, PlatformError> {
    let trimmed = strip_wrapping_quotes(raw.trim());

    if trimmed.is_empty() || trimmed.as_bytes().contains(&0) {
        return Err(PlatformError::Unsupported {
            detail: format!("{label} path is empty or invalid"),
        });
    }

    Ok(PathBuf::from(trimmed))
}

/// 从 `PATH` 中查找指定终端可执行文件并按大小写不敏感键去重追加。
fn extend_from_path<E>(
    candidates: &mut Vec<String>,
    seen: &mut HashSet<String>,
    executable: &str,
    snapshot: &WindowsEnvironmentSnapshot,
    file_exists: &mut E,
) where
    E: FnMut(&str) -> bool,
{
    for hit in resolve_in_path_list(executable, snapshot.path_env.as_deref(), file_exists) {
        push_unique(candidates, seen, hit);
    }
}

/// 按 Windows 大小写不敏感键去重后追加候选路径。
fn push_unique(list: &mut Vec<String>, seen: &mut HashSet<String>, candidate: String) {
    let key = normalize_windows_dedup_key(&candidate);

    if seen.insert(key) {
        list.push(candidate);
    }
}

#[cfg(test)]
mod tests {
    use spooky_core::platform::CustomTerminalLaunch;

    use super::*;

    #[test]
    fn windows_terminal_app_identifiers_roundtrip() {
        for &app in WindowsTerminalApp::all() {
            assert_eq!(
                WindowsTerminalApp::from_identifier(app.identifier()),
                Some(app)
            );
            assert!(!app.display_name().is_empty());
        }

        assert_eq!(WindowsTerminalApp::from_identifier("unknown"), None);
    }

    #[test]
    fn discover_terminal_locates_all_six_terminals_with_expected_priority() {
        let snapshot = WindowsEnvironmentSnapshot {
            git_registry_install_paths: vec![r"D:\GitForWin".to_owned()],
            program_files: Some(r"C:\Program Files".to_owned()),
            program_files_x86: Some(r"C:\Program Files (x86)".to_owned()),
            local_app_data: Some(r"C:\Users\Alice\AppData\Local".to_owned()),
            user_profile: Some(r"C:\Users\Alice".to_owned()),
            system_root: Some(r"C:\Windows".to_owned()),
            path_env: Some(r"E:\Tools".to_owned()),
        };

        let existing = [
            r"C:\Users\Alice\AppData\Local\Microsoft\WindowsApps\wt.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            r"D:\GitForWin\git-bash.exe",
            r"D:\GitForWin\usr\bin\bash.exe",
            r"C:\Windows\System32\cmd.exe",
            r"C:\Program Files\WezTerm\wezterm-gui.exe",
        ];

        let probe = |path: &str| existing.iter().any(|item| item.eq_ignore_ascii_case(path));

        assert_eq!(
            discover_terminal_with_probes(
                WindowsTerminalApp::WindowsTerminal,
                &snapshot,
                |_| None,
                probe,
            )
            .expect("wt")
            .executable,
            PathBuf::from(r"C:\Users\Alice\AppData\Local\Microsoft\WindowsApps\wt.exe")
        );
        assert_eq!(
            discover_terminal_with_probes(
                WindowsTerminalApp::PowerShell7,
                &snapshot,
                |_| None,
                probe,
            )
            .expect("pwsh")
            .executable,
            PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe")
        );
        assert_eq!(
            discover_terminal_with_probes(
                WindowsTerminalApp::WindowsPowerShell,
                &snapshot,
                |_| None,
                probe,
            )
            .expect("powershell")
            .executable,
            PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        );
        assert_eq!(
            discover_terminal_with_probes(WindowsTerminalApp::GitBash, &snapshot, |_| None, probe,)
                .expect("git-bash")
                .executable,
            PathBuf::from(r"D:\GitForWin\git-bash.exe")
        );
        assert_eq!(
            discover_terminal_with_probes(
                WindowsTerminalApp::CommandPrompt,
                &snapshot,
                |_| None,
                probe,
            )
            .expect("cmd")
            .executable,
            PathBuf::from(r"C:\Windows\System32\cmd.exe")
        );
        assert_eq!(
            discover_terminal_with_probes(WindowsTerminalApp::WezTerm, &snapshot, |_| None, probe,)
                .expect("wezterm")
                .executable,
            PathBuf::from(r"C:\Program Files\WezTerm\wezterm-gui.exe")
        );

        // `git-bash.exe` 缺失时安全回退至 `usr\bin\bash.exe`。
        let bash_fallback = discover_terminal_with_probes(
            WindowsTerminalApp::GitBash,
            &snapshot,
            |_| None,
            |path| path.eq_ignore_ascii_case(r"D:\GitForWin\usr\bin\bash.exe"),
        )
        .expect("git-bash fallback");
        assert_eq!(
            bash_fallback.executable,
            PathBuf::from(r"D:\GitForWin\usr\bin\bash.exe")
        );
    }

    #[test]
    fn build_local_terminal_launch_never_interpolates_paths_into_shell_scripts() {
        // 故意包含 PowerShell、`cmd` 与 Windows Terminal 全部高危元字符（含 `\;` 与智能单引号）的本机路径。
        let hostile_local =
            EngineRepositoryLocation::local(r"C:\Repos\a\; new-tab calc & $(id) ’ %PATH% 'quote'");

        // Windows Terminal：固定 `-d .` + `working_directory`，路径完全不进入 `wt.exe` 命令行解析器。
        let wt = build_terminal_launch(
            WindowsTerminalApp::WindowsTerminal,
            Path::new(r"C:\Apps\wt.exe"),
            &hostile_local,
            "ssh.exe",
        )
        .expect("wt local");
        assert_eq!(wt.arguments, vec!["-d", "."]);
        assert_eq!(
            wt.working_directory,
            Some(PathBuf::from(
                r"C:\Repos\a\; new-tab calc & $(id) ’ %PATH% 'quote'"
            ))
        );
        assert!(wt.environment_overrides.is_empty());
        assert!(!wt.create_new_console);

        // PowerShell 7 / Windows PowerShell：仅传 `-NoExit` + `working_directory`，参数中不含路径源码。
        for app in [
            WindowsTerminalApp::PowerShell7,
            WindowsTerminalApp::WindowsPowerShell,
        ] {
            let ps = build_terminal_launch(
                app,
                Path::new(r"C:\Tools\pwsh.exe"),
                &hostile_local,
                "ssh.exe",
            )
            .expect("ps local");
            assert_eq!(ps.arguments, vec!["-NoExit"]);
            assert_eq!(
                ps.working_directory,
                Some(PathBuf::from(
                    r"C:\Repos\a\; new-tab calc & $(id) ’ %PATH% 'quote'"
                ))
            );
            assert!(ps.create_new_console);
        }

        // Git Bash（GUI）：使用 `--cd=<path>`；回退 `bash.exe` 时走 `--login -i` + `CHERE_INVOKING=1`。
        let git_bash = build_terminal_launch(
            WindowsTerminalApp::GitBash,
            Path::new(r"C:\Program Files\Git\git-bash.exe"),
            &hostile_local,
            "ssh.exe",
        )
        .expect("git-bash local");
        assert_eq!(
            git_bash.arguments,
            vec![r"--cd=C:\Repos\a\; new-tab calc & $(id) ’ %PATH% 'quote'"]
        );
        assert!(git_bash.environment_overrides.is_empty());
        assert!(!git_bash.create_new_console);

        let raw_bash = build_terminal_launch(
            WindowsTerminalApp::GitBash,
            Path::new(r"C:\Program Files\Git\usr\bin\bash.exe"),
            &hostile_local,
            "ssh.exe",
        )
        .expect("bash local");
        assert_eq!(raw_bash.arguments, vec!["--login", "-i"]);
        assert_eq!(
            raw_bash.environment_overrides,
            vec![("CHERE_INVOKING".to_owned(), "1".to_owned())]
        );
        assert!(raw_bash.create_new_console);

        // Command Prompt：不传 `/K cd ...`，仅依赖 `working_directory` 杜绝 `cmd` 注入。
        let cmd = build_terminal_launch(
            WindowsTerminalApp::CommandPrompt,
            Path::new(r"C:\Windows\System32\cmd.exe"),
            &hostile_local,
            "ssh.exe",
        )
        .expect("cmd local");
        assert!(cmd.arguments.is_empty());
        assert_eq!(
            cmd.working_directory,
            Some(PathBuf::from(
                r"C:\Repos\a\; new-tab calc & $(id) ’ %PATH% 'quote'"
            ))
        );
        assert!(cmd.create_new_console);

        // WezTerm：`start --cwd <path>` 原生传参。
        let wezterm = build_terminal_launch(
            WindowsTerminalApp::WezTerm,
            Path::new(r"C:\Program Files\WezTerm\wezterm-gui.exe"),
            &hostile_local,
            "ssh.exe",
        )
        .expect("wezterm local");
        assert_eq!(
            wezterm.arguments,
            vec![
                "start",
                "--cwd",
                r"C:\Repos\a\; new-tab calc & $(id) ’ %PATH% 'quote'"
            ]
        );
    }

    #[test]
    fn build_remote_terminal_launch_escapes_hostile_paths_and_supports_no_pty_fallback() {
        // 包含 Unicode 智能单引号（U+2018..=U+201B）、ASCII 引号、`$()`、分号、`\;` 与换行的恶意远端路径。
        let hostile_remote_path = "/srv/it‘s’‚‛ $(id); \\; %TEMP% & `uname`\n\"quoted\"";
        let remote = EngineRepositoryLocation::remote("prod-box", hostile_remote_path);
        let ssh = r"C:\Users\O’Connor\OpenSSH\ssh.exe";

        // 校验远端 POSIX 进入命令：单引号严格转义且保留 `$SHELL`。
        assert_eq!(
            remote_posix_enter_command("/srv/it's $(id)", false),
            r#"cd -- '/srv/it'\''s $(id)' && exec "$SHELL" -l"#
        );
        assert_eq!(
            remote_posix_enter_command("/srv/it's $(id)", true),
            r#"cd -- '/srv/it'\''s $(id)' && exec "$SHELL" -l -i"#
        );

        // PowerShell 脚本必须是纯 ASCII，且不包含任何原始恶意片段或智能单引号，经 Base64 还原并含 255 回退。
        let ps_script = remote_powershell_ssh_command(ssh, "prod-box", hostile_remote_path);
        assert!(ps_script.is_ascii());
        assert!(!ps_script.contains("$(id)"));
        assert!(!ps_script.contains("uname"));
        assert!(!ps_script.contains('’'));
        assert!(ps_script.contains("& $sshExe @primaryArgs"));
        assert!(ps_script.contains("$LASTEXITCODE -eq 255"));
        assert!(ps_script.contains("& $sshExe @fallbackArgs"));
        assert!(ps_script.contains(&base64_encode(ssh.as_bytes())));
        assert!(ps_script.contains(&base64_encode(
            remote_posix_enter_command(hostile_remote_path, false).as_bytes()
        )));
        assert!(ps_script.contains(&base64_encode(
            remote_posix_enter_command(hostile_remote_path, true).as_bytes()
        )));

        let expected_encoded = encode_powershell_command_utf16le_base64(&ps_script);
        assert!(
            expected_encoded
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        );

        // Windows Terminal：通过纯 Base64 `-EncodedCommand` 委派，杜绝 `\;` 逃逸并具备 255 回退。
        let wt = build_terminal_launch(
            WindowsTerminalApp::WindowsTerminal,
            Path::new("wt.exe"),
            &remote,
            ssh,
        )
        .expect("wt remote");
        assert_eq!(
            wt.arguments,
            vec![
                "--",
                "powershell.exe",
                "-NoLogo",
                "-NoProfile",
                "-EncodedCommand",
                &expected_encoded,
            ]
        );

        // PowerShell 7 & Windows PowerShell：均走 `-NoLogo -NoProfile -EncodedCommand`。
        for app in [
            WindowsTerminalApp::PowerShell7,
            WindowsTerminalApp::WindowsPowerShell,
        ] {
            let ps =
                build_terminal_launch(app, Path::new("pwsh.exe"), &remote, ssh).expect("ps remote");
            assert_eq!(
                ps.arguments,
                vec![
                    "-NoLogo",
                    "-NoProfile",
                    "-EncodedCommand",
                    &expected_encoded
                ]
            );
            assert!(ps.create_new_console);
        }

        // Git Bash：POSIX `|| { [ $? -eq 255 ] && ...; }` 回退逻辑，Windows 路径转为正斜杠。
        let git_bash = build_terminal_launch(
            WindowsTerminalApp::GitBash,
            Path::new(r"C:\Program Files\Git\git-bash.exe"),
            &remote,
            ssh,
        )
        .expect("git-bash remote");
        assert_eq!(git_bash.arguments[0], "-c");
        assert!(git_bash.arguments[1].starts_with("'C:/Users/O’Connor/OpenSSH/ssh.exe' '-t'"));
        assert!(git_bash.arguments[1].contains("[ $? -eq 255 ]"));
        assert!(git_bash.arguments[1].contains("'-T'"));

        // Command Prompt：通过纯 Base64 `-EncodedCommand` 彻底隔离 `cmd.exe` 注入。
        let cmd = build_terminal_launch(
            WindowsTerminalApp::CommandPrompt,
            Path::new(r"C:\Windows\System32\cmd.exe"),
            &remote,
            ssh,
        )
        .expect("cmd remote");
        assert_eq!(
            cmd.arguments,
            vec![
                "/D",
                "/C",
                "powershell.exe",
                "-NoLogo",
                "-NoProfile",
                "-EncodedCommand",
                &expected_encoded,
            ]
        );

        // WezTerm：统一经纯 Base64 `-EncodedCommand` 委派执行，自动支持 255 回退。
        let wezterm = build_terminal_launch(
            WindowsTerminalApp::WezTerm,
            Path::new("wezterm-gui.exe"),
            &remote,
            ssh,
        )
        .expect("wezterm remote");
        assert_eq!(
            wezterm.arguments,
            vec![
                "start",
                "--",
                "powershell.exe",
                "-NoLogo",
                "-NoProfile",
                "-EncodedCommand",
                &expected_encoded,
            ]
        );

        // 非法 SSH 主机别名或相对远端路径必须被拒绝。
        assert!(
            build_terminal_launch(
                WindowsTerminalApp::WezTerm,
                Path::new("wezterm-gui.exe"),
                &EngineRepositoryLocation::remote("-oProxyCommand=evil", "/srv/repo"),
                ssh,
            )
            .is_err()
        );
        assert!(
            build_terminal_launch(
                WindowsTerminalApp::WezTerm,
                Path::new("wezterm-gui.exe"),
                &EngineRepositoryLocation::remote("prod", "relative/repo"),
                ssh,
            )
            .is_err()
        );
    }

    #[test]
    fn build_custom_terminal_launch_supports_all_three_methods() {
        let local = EngineRepositoryLocation::local(r"C:\Work\My Repo");
        let remote = EngineRepositoryLocation::remote("devbox", "/srv/my repo");

        // 1. `OpenDirectory`：本机传递目录，远端退化为 `LaunchOnly`。
        let open_dir_cfg = CustomTerminalConfig {
            application: r"C:\Apps\MyTerm.exe".to_owned(),
            program: String::new(),
            local: CustomTerminalLaunch {
                method: CustomTerminalMethod::OpenDirectory,
                arguments: String::new(),
            },
            remote: CustomTerminalLaunch {
                method: CustomTerminalMethod::OpenDirectory,
                arguments: String::new(),
            },
        };

        assert_eq!(
            build_custom_terminal_launch(&open_dir_cfg, &local, "ssh.exe").expect("open dir"),
            CustomTerminalAction::OpenDirectory {
                application: PathBuf::from(r"C:\Apps\MyTerm.exe"),
                directory: PathBuf::from(r"C:\Work\My Repo"),
            }
        );
        assert_eq!(
            build_custom_terminal_launch(&open_dir_cfg, &remote, "ssh.exe")
                .expect("remote fallback"),
            CustomTerminalAction::LaunchOnly {
                application: PathBuf::from(r"C:\Apps\MyTerm.exe"),
            }
        );

        // 2. `RunProgram`：展开 `{directory}` 与 `{command}` 占位符，替换值不再二次分词。
        let run_program_cfg = CustomTerminalConfig {
            application: r"C:\Apps\MyTerm.exe".to_owned(),
            program: r"C:\Apps\myterm-cli.exe".to_owned(),
            local: CustomTerminalLaunch {
                method: CustomTerminalMethod::RunProgram,
                arguments: r#"--dir "{directory}" --tab"#.to_owned(),
            },
            remote: CustomTerminalLaunch {
                method: CustomTerminalMethod::RunProgram,
                arguments: r#"--exec bash -c "{command}""#.to_owned(),
            },
        };

        let local_action =
            build_custom_terminal_launch(&run_program_cfg, &local, "ssh.exe").expect("run local");
        assert_eq!(
            local_action,
            CustomTerminalAction::Spawn(TerminalLaunchSpec {
                executable: PathBuf::from(r"C:\Apps\myterm-cli.exe"),
                arguments: vec![
                    "--dir".to_owned(),
                    r"C:\Work\My Repo".to_owned(),
                    "--tab".to_owned(),
                ],
                working_directory: Some(PathBuf::from(r"C:\Work\My Repo")),
                environment_overrides: Vec::new(),
                create_new_console: false,
            })
        );

        let remote_action =
            build_custom_terminal_launch(&run_program_cfg, &remote, "ssh.exe").expect("run remote");

        match remote_action {
            CustomTerminalAction::Spawn(spec) => {
                assert_eq!(spec.executable, PathBuf::from(r"C:\Apps\myterm-cli.exe"));
                assert_eq!(&spec.arguments[..3], &["--exec", "bash", "-c"]);
                assert!(spec.arguments[3].contains("'-t'"));
                assert!(spec.arguments[3].contains("[ $? -eq 255 ]"));
                assert!(spec.arguments[3].contains("'/srv/my repo'"));
            }

            other => panic!("expected Spawn, got {other:?}"),
        }

        // 3. `LaunchOnly`。
        let launch_only_cfg = CustomTerminalConfig {
            application: r"C:\Apps\MyTerm.exe".to_owned(),
            program: String::new(),
            local: CustomTerminalLaunch {
                method: CustomTerminalMethod::LaunchOnly,
                arguments: String::new(),
            },
            remote: CustomTerminalLaunch {
                method: CustomTerminalMethod::LaunchOnly,
                arguments: String::new(),
            },
        };

        assert_eq!(
            build_custom_terminal_launch(&launch_only_cfg, &local, "ssh.exe").expect("launch only"),
            CustomTerminalAction::LaunchOnly {
                application: PathBuf::from(r"C:\Apps\MyTerm.exe"),
            }
        );
    }

    #[test]
    fn powershell_base64_utf8_expr_isolates_smart_quotes_and_newlines() {
        let expr = powershell_base64_utf8_expr("it‘s’‚‛ $(calc)\n\"quoted\"");
        assert!(expr.is_ascii());
        assert!(!expr.contains("calc"));
        assert!(expr.starts_with(
            "[System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('"
        ));
        assert!(expr.ends_with("'))"));
    }

    #[test]
    fn launch_custom_terminal_reports_missing_directory_and_missing_binary() {
        let cfg = CustomTerminalConfig {
            application: "/nonexistent-spooky-terminal-app".to_owned(),
            program: "/nonexistent-spooky-terminal-cli".to_owned(),
            local: CustomTerminalLaunch {
                method: CustomTerminalMethod::RunProgram,
                arguments: "{directory}".to_owned(),
            },
            remote: CustomTerminalLaunch {
                method: CustomTerminalMethod::LaunchOnly,
                arguments: String::new(),
            },
        };

        let missing_dir = EngineRepositoryLocation::local("/nonexistent-spooky-repo-dir-9a8b7c");
        assert!(matches!(
            launch_custom_terminal(&cfg, &missing_dir, None),
            Err(PlatformError::NotFound { .. })
        ));

        let remote = EngineRepositoryLocation::remote("devbox", "/srv/app");
        assert!(matches!(
            launch_custom_terminal(&cfg, &remote, None),
            Err(PlatformError::ToolNotInstalled { .. })
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_builtin_terminals_discover_cmd_and_powershell() {
        assert!(discover_terminal(WindowsTerminalApp::CommandPrompt).is_some());
        assert!(discover_terminal(WindowsTerminalApp::WindowsPowerShell).is_some());
    }
}
