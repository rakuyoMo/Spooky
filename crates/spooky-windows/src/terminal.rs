//! Windows 终端应用发现与仓库启动器（Windows Terminal、PowerShell、Git Bash、WezTerm 与自定义终端）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use spooky_core::callback::quote_git_shell_path;
use spooky_core::engine::wire::{EngineRepositoryLocation, base64_encode};
use spooky_core::files::strip_windows_verbatim_prefix;
use spooky_core::platform::{
    COMMAND_PLACEHOLDER, CustomTerminalConfig, CustomTerminalMethod, DIRECTORY_PLACEHOLDER,
    PlatformError, expand_custom_terminal_arguments,
};
use spooky_core::process::platform::TargetPlatform;
use spooky_core::ssh::config::{default_ssh_executable, posix_shell_quote, validate_location};

use crate::environment::{
    WindowsEnvironmentSnapshot, is_absolute_host_path, join_windows_path,
    normalize_windows_dedup_key, read_process_env_case_insensitive, resolve_in_path_list,
    strip_wrapping_quotes,
};

/// Git Bash 远端启动用于安全传递 SSH 命令的临时环境变量名。
const GIT_BASH_REMOTE_COMMAND_ENV: &str = "__SPOOKY_GIT_BASH_COMMAND__";

/// Git Bash 远端启动静态引导脚本：零用户输入且不含任何 `cmd.exe` 元字符，读取后立即清空环境变量。
const GIT_BASH_REMOTE_BOOTSTRAP: &str =
    r#"Command=$__SPOOKY_GIT_BASH_COMMAND__; unset __SPOOKY_GIT_BASH_COMMAND__; eval "$Command""#;

/// Windows 系统默认 PowerShell 5.1 相对 `%SystemRoot%` 的子路径。
const WINDOWS_POWERSHELL_SYSTEM_RELATIVE: &str = r"System32\WindowsPowerShell\v1.0\powershell.exe";

/// Windows 极端环境缺失 `SystemRoot` 时的安全绝对路径兜底，避免退化为 CWD 相对可执行名。
#[cfg(windows)]
const WINDOWS_POWERSHELL_FALLBACK_ABSOLUTE: &str =
    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";

/// 自定义终端纯程序名查找在未设置 `PATHEXT` 时的默认可执行后缀列表。
const DEFAULT_WINDOWS_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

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
    let snapshot = WindowsEnvironmentSnapshot::from_current_host();
    build_terminal_launch_with_snapshot(app, executable, location, ssh_executable, &snapshot)
}

/// 使用显式宿主机环境快照组装内置 Windows 终端的原生进程启动参数，便于全平台确定性单测注入 `%SystemRoot%`。
pub fn build_terminal_launch_with_snapshot(
    app: WindowsTerminalApp,
    executable: &Path,
    location: &EngineRepositoryLocation,
    ssh_executable: &str,
    snapshot: &WindowsEnvironmentSnapshot,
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
                snapshot,
            ))
        }
    }
}

/// 为自定义终端的 `OpenDirectory` 方式按可执行文件名组装安全目录启动描述。
pub fn build_open_directory_launch_spec(
    application: &Path,
    directory: &Path,
) -> Result<TerminalLaunchSpec, PlatformError> {
    let app_text = application.to_string_lossy();

    if app_text.is_empty() || app_text.as_bytes().contains(&0) {
        return Err(PlatformError::Unsupported {
            detail: "custom terminal application path is empty or invalid".to_owned(),
        });
    }

    let clean_dir = clean_validated_local_path(&directory.to_string_lossy())?;
    let clean_str = clean_dir.to_string_lossy().into_owned();
    let leaf = executable_file_name(application);

    let (arguments, create_new_console) = if leaf.eq_ignore_ascii_case("wt.exe") {
        // Windows Terminal 固定传 `-d .` 并配合 `working_directory`，彻底阻止目录路径进入命令解析器与 `;` 拆分。
        (vec!["-d".to_owned(), ".".to_owned()], false)
    } else if leaf.eq_ignore_ascii_case("wezterm-gui.exe")
        || leaf.eq_ignore_ascii_case("wezterm.exe")
    {
        (
            vec!["start".to_owned(), format!("--cwd={clean_str}")],
            false,
        )
    } else if leaf.eq_ignore_ascii_case("git-bash.exe") {
        (vec![format!("--cd={clean_str}")], false)
    } else if leaf.eq_ignore_ascii_case("pwsh.exe") || leaf.eq_ignore_ascii_case("powershell.exe") {
        (vec!["-NoExit".to_owned()], true)
    } else if leaf.eq_ignore_ascii_case("cmd.exe") {
        if is_cmd_unsupported_working_directory(&clean_str) {
            return Err(PlatformError::Unsupported {
                detail: "cmd.exe does not support UNC or volume GUID working directories"
                    .to_owned(),
            });
        }

        (Vec::new(), true)
    } else {
        (vec![clean_str], false)
    };

    Ok(TerminalLaunchSpec {
        executable: application.to_path_buf(),
        arguments,
        working_directory: Some(clean_dir),
        environment_overrides: Vec::new(),
        create_new_console,
    })
}

/// 纯函数解析 `CustomTerminalConfig` 并展开 `{directory}` / `{command}` 占位符生成可执行动作。
pub fn build_custom_terminal_launch(
    config: &CustomTerminalConfig,
    location: &EngineRepositoryLocation,
    ssh_executable: &str,
) -> Result<CustomTerminalAction, PlatformError> {
    let snapshot = WindowsEnvironmentSnapshot::from_current_host();
    let pathext = read_process_env_case_insensitive("PATHEXT");

    build_custom_terminal_launch_with_probes(
        config,
        location,
        ssh_executable,
        &snapshot,
        pathext.as_deref(),
        |candidate| Path::new(candidate).is_file(),
    )
}

/// 使用显式环境快照与文件存在探针解析 `CustomTerminalConfig`，在设置工作目录前预解析纯程序名并加固 `wt.exe`。
pub fn build_custom_terminal_launch_with_probes<E>(
    config: &CustomTerminalConfig,
    location: &EngineRepositoryLocation,
    ssh_executable: &str,
    snapshot: &WindowsEnvironmentSnapshot,
    pathext: Option<&str>,
    mut file_exists: E,
) -> Result<CustomTerminalAction, PlatformError>
where
    E: FnMut(&str) -> bool,
{
    match location {
        EngineRepositoryLocation::Local { path } => {
            let clean_dir = clean_validated_local_path(path)?;
            let clean_path = clean_dir.to_string_lossy().into_owned();
            let launch = &config.local;

            match launch.method {
                CustomTerminalMethod::OpenDirectory => {
                    let application = resolve_custom_executable(
                        &config.application,
                        "custom terminal application",
                        snapshot,
                        pathext,
                        &mut file_exists,
                    )?;

                    if is_cmd_executable(&application)
                        && is_cmd_unsupported_working_directory(&clean_path)
                    {
                        return Err(PlatformError::Unsupported {
                            detail:
                                "cmd.exe does not support UNC or volume GUID working directories"
                                    .to_owned(),
                        });
                    }

                    Ok(CustomTerminalAction::OpenDirectory {
                        application,
                        directory: clean_dir,
                    })
                }

                CustomTerminalMethod::LaunchOnly => {
                    let application = resolve_custom_executable(
                        &config.application,
                        "custom terminal application",
                        snapshot,
                        pathext,
                        &mut file_exists,
                    )?;

                    Ok(CustomTerminalAction::LaunchOnly { application })
                }

                CustomTerminalMethod::RunProgram => {
                    let program = resolve_custom_executable(
                        &config.program,
                        "custom terminal program",
                        snapshot,
                        pathext,
                        &mut file_exists,
                    )?;

                    if is_cmd_executable(&program)
                        && is_cmd_unsupported_working_directory(&clean_path)
                    {
                        return Err(PlatformError::Unsupported {
                            detail:
                                "cmd.exe does not support UNC or volume GUID working directories"
                                    .to_owned(),
                        });
                    }

                    let replacement = if is_windows_terminal_executable(&program) {
                        escape_windows_terminal_semicolons(&clean_path)
                    } else {
                        clean_path
                    };

                    let arguments = expand_custom_terminal_arguments(
                        &launch.arguments,
                        DIRECTORY_PLACEHOLDER,
                        &replacement,
                    );

                    Ok(CustomTerminalAction::Spawn(TerminalLaunchSpec {
                        executable: program,
                        arguments,
                        working_directory: Some(clean_dir),
                        environment_overrides: Vec::new(),
                        create_new_console: false,
                    }))
                }
            }
        }

        EngineRepositoryLocation::Remote { host, path } => {
            validate_remote_target(host, path)?;
            let launch = &config.remote;

            match launch.method {
                // 服务器仓库没有本机目录可交，按 `CustomTerminal.swift` 约定退化为仅启动应用程序。
                CustomTerminalMethod::OpenDirectory | CustomTerminalMethod::LaunchOnly => {
                    let application = resolve_custom_executable(
                        &config.application,
                        "custom terminal application",
                        snapshot,
                        pathext,
                        &mut file_exists,
                    )?;

                    Ok(CustomTerminalAction::LaunchOnly { application })
                }

                CustomTerminalMethod::RunProgram => {
                    let program = resolve_custom_executable(
                        &config.program,
                        "custom terminal program",
                        snapshot,
                        pathext,
                        &mut file_exists,
                    )?;

                    let command = remote_posix_ssh_command(ssh_executable, host, path, false);
                    let replacement = if is_windows_terminal_executable(&program) {
                        escape_windows_terminal_semicolons(&command)
                    } else {
                        command
                    };

                    let arguments = expand_custom_terminal_arguments(
                        &launch.arguments,
                        COMMAND_PLACEHOLDER,
                        &replacement,
                    );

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

            let spec = build_open_directory_launch_spec(&application, &directory)?;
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
    let clean_dir = clean_validated_local_path(path)?;
    let clean_path = clean_dir.to_string_lossy().into_owned();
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
                (vec![format!("--cd={clean_path}")], false)
            } else {
                environment_overrides.push(("CHERE_INVOKING".to_owned(), "1".to_owned()));
                (vec!["--login".to_owned(), "-i".to_owned()], true)
            }
        }

        // `cmd.exe` 不支持 UNC 或无盘符卷 GUID 作为工作目录，遇到时显式拒绝，避免静默回退到 `C:\Windows`；
        // 合法盘符路径则无参数启动并继承 `current_dir`，杜绝 `/K cd ...` 解析路径元字符。
        WindowsTerminalApp::CommandPrompt => {
            if is_cmd_unsupported_working_directory(&clean_path) {
                return Err(PlatformError::Unsupported {
                    detail: "cmd.exe does not support UNC or volume GUID working directories"
                        .to_owned(),
                });
            }

            (Vec::new(), true)
        }

        // WezTerm 使用单参数等号形式 `--cwd=<path>`，避免路径被误解析为后续选项。
        WindowsTerminalApp::WezTerm => (
            vec!["start".to_owned(), format!("--cwd={clean_path}")],
            false,
        ),
    };

    Ok(TerminalLaunchSpec {
        executable: executable.to_path_buf(),
        arguments,
        working_directory: Some(clean_dir),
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
    snapshot: &WindowsEnvironmentSnapshot,
) -> TerminalLaunchSpec {
    match app {
        // Windows Terminal 委派系统绝对路径 PowerShell 与纯 Base64 `-EncodedCommand`，
        // 既消除 CWD 劫持与 `;` / `"` 重拼，又保留 `255` 回退。
        WindowsTerminalApp::WindowsTerminal => {
            let encoded = encode_remote_powershell_ssh(ssh_executable, host, remote_path);
            let powershell_exe = resolve_windows_powershell_executable(snapshot);

            TerminalLaunchSpec {
                executable: executable.to_path_buf(),
                arguments: vec![
                    "--".to_owned(),
                    powershell_exe,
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

        // Git Bash 经环境变量传递逐参数 POSIX 单引号转义的 SSH 命令，命令行仅传入零用户输入的静态引导串，
        // 彻底免疫 ConHost 模式下 `git-bash.exe` 拼入 `cmd.exe /S /C` 引发的本机命令注入。
        WindowsTerminalApp::GitBash => {
            let command = remote_posix_ssh_command(ssh_executable, host, remote_path, true);
            let is_gui = is_git_bash_gui_executable(executable);
            let flag = if is_gui { "-c" } else { "-lc" };

            TerminalLaunchSpec {
                executable: executable.to_path_buf(),
                arguments: vec![flag.to_owned(), GIT_BASH_REMOTE_BOOTSTRAP.to_owned()],
                working_directory: None,
                environment_overrides: vec![(GIT_BASH_REMOTE_COMMAND_ENV.to_owned(), command)],
                create_new_console: !is_gui,
            }
        }

        // `cmd.exe` 经系统绝对路径 PowerShell 与纯 Base64 `-EncodedCommand` 委派执行，
        // 彻底杜绝 CWD 二进制劫持及 `%VAR%` / `&` / `|` 注入并保留 255 回退。
        WindowsTerminalApp::CommandPrompt => {
            let encoded = encode_remote_powershell_ssh(ssh_executable, host, remote_path);
            let powershell_exe = resolve_windows_powershell_executable(snapshot);

            TerminalLaunchSpec {
                executable: executable.to_path_buf(),
                arguments: vec![
                    "/D".to_owned(),
                    "/C".to_owned(),
                    powershell_exe,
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

        // WezTerm 统一经系统绝对路径 PowerShell 与纯 Base64 `-EncodedCommand` 执行远端 SSH，
        // 消除 CWD 劫持并自动具备 `255` 回退且零元字符暴露。
        WindowsTerminalApp::WezTerm => {
            let encoded = encode_remote_powershell_ssh(ssh_executable, host, remote_path);
            let powershell_exe = resolve_windows_powershell_executable(snapshot);

            TerminalLaunchSpec {
                executable: executable.to_path_buf(),
                arguments: vec![
                    "start".to_owned(),
                    "--".to_owned(),
                    powershell_exe,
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
            if let Some(dir) = absolute_host_path_opt(snapshot.local_app_data.as_deref()) {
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
            if let Some(root) = absolute_host_path_opt(snapshot.system_root.as_deref()) {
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
            if let Some(root) = absolute_host_path_opt(snapshot.system_root.as_deref()) {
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
    if let Some(dir) = absolute_host_path_opt(snapshot.program_files.as_deref()) {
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

    if let Some(dir) = absolute_host_path_opt(snapshot.local_app_data.as_deref()) {
        push_unique(
            candidates,
            seen,
            join_windows_path(dir, r"Microsoft\WindowsApps\pwsh.exe"),
        );
    }

    if let Some(dir) = absolute_host_path_opt(snapshot.user_profile.as_deref()) {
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
        if let Some(dir) = absolute_host_path_opt(Some(reg_root.as_str())) {
            git_roots.push(dir.to_owned());
        }
    }

    if let Some(dir) = absolute_host_path_opt(snapshot.program_files.as_deref()) {
        git_roots.push(join_windows_path(dir, "Git"));
    }

    if let Some(dir) = absolute_host_path_opt(snapshot.program_files_x86.as_deref()) {
        git_roots.push(join_windows_path(dir, "Git"));
    }

    if let Some(dir) = absolute_host_path_opt(snapshot.local_app_data.as_deref()) {
        git_roots.push(join_windows_path(dir, r"Programs\Git"));
    }

    if let Some(dir) = absolute_host_path_opt(snapshot.user_profile.as_deref()) {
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
        if let Some(raw) = read_app_path(reg_name)
            && let Some(path) = absolute_host_path_opt(Some(raw.as_str()))
        {
            push_unique(candidates, seen, path.to_owned());
        }
    }

    let program_files = absolute_host_path_opt(snapshot.program_files.as_deref());
    let local_app_data = absolute_host_path_opt(snapshot.local_app_data.as_deref());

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

    if let Some(dir) = absolute_host_path_opt(snapshot.user_profile.as_deref()) {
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

/// 剥离首尾空白与包裹双引号，并仅保留合法的宿主机绝对路径。
fn absolute_host_path_opt(value: Option<&str>) -> Option<&str> {
    value
        .map(|raw| strip_wrapping_quotes(raw.trim()))
        .filter(|trimmed| is_absolute_host_path(trimmed))
}

/// 将任意 UTF-8 字符串编码为纯 ASCII Base64 还原的 PowerShell 表达式，杜绝任何字符级词法逃逸。
fn powershell_base64_utf8_expr(value: &str) -> String {
    let encoded = base64_encode(value.as_bytes());
    format!(
        "[System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{encoded}'))"
    )
}

/// 解析 Windows 内置 `powershell.exe` 的绝对路径，防止远端启动经 `cmd.exe` 触发 CWD 二进制劫持。
fn resolve_windows_powershell_executable(snapshot: &WindowsEnvironmentSnapshot) -> String {
    if let Some(root) = absolute_host_path_opt(snapshot.system_root.as_deref()) {
        return join_windows_path(root, WINDOWS_POWERSHELL_SYSTEM_RELATIVE);
    }

    #[cfg(windows)]
    {
        WINDOWS_POWERSHELL_FALLBACK_ABSOLUTE.to_owned()
    }

    #[cfg(not(windows))]
    {
        "powershell.exe".to_owned()
    }
}

/// 提取可执行文件路径末段文件名（兼容 `/` 与 `\`）。
fn executable_file_name(executable: &Path) -> &str {
    executable
        .to_str()
        .and_then(|raw| raw.split(['/', '\\']).rfind(|segment| !segment.is_empty()))
        .unwrap_or("")
}

/// 判断 Git Bash 可执行文件是否为 GUI 入口 `git-bash.exe`。
fn is_git_bash_gui_executable(executable: &Path) -> bool {
    executable_file_name(executable).eq_ignore_ascii_case("git-bash.exe")
}

/// 判断可执行文件是否为 Windows Terminal（`wt.exe`）。
fn is_windows_terminal_executable(executable: &Path) -> bool {
    executable_file_name(executable).eq_ignore_ascii_case("wt.exe")
}

/// 判断可执行文件是否为 Windows 命令提示符（`cmd.exe`）。
fn is_cmd_executable(executable: &Path) -> bool {
    executable_file_name(executable).eq_ignore_ascii_case("cmd.exe")
}

/// 判断可执行文件路径是否包含显式目录或盘符分隔符。
fn is_explicit_executable_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let bytes = text.as_bytes();
    let has_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';

    text.contains('/') || text.contains('\\') || has_drive
}

/// 校验本机仓库路径必须是合法绝对路径且不含 NUL、首尾双引号或前导空白。
fn validate_local_path(path: &str) -> Result<(), PlatformError> {
    if path.is_empty()
        || path.as_bytes().contains(&0)
        || path.starts_with('"')
        || path.ends_with('"')
        || path.starts_with(char::is_whitespace)
        || !is_absolute_host_path(path)
    {
        return Err(PlatformError::Unsupported {
            detail: "local repository path must be an absolute path without NUL".to_owned(),
        });
    }

    Ok(())
}

/// 校验本机仓库路径并剥离常规 `\\?\` 逐字长路径前缀（保留无盘符 `\\?\Volume{GUID}\`）。
fn clean_validated_local_path(path: &str) -> Result<PathBuf, PlatformError> {
    validate_local_path(path)?;
    Ok(strip_windows_verbatim_prefix(Path::new(path)))
}

/// 判断经剥离常规 `\\?\` 后的路径是否仍为 `cmd.exe` 拒绝作为工作目录的 UNC 或卷 GUID 路径。
fn is_cmd_unsupported_working_directory(clean_path: &str) -> bool {
    clean_path.starts_with(r"\\") || clean_path.starts_with("//")
}

/// 转义 Windows Terminal 参数替换值中的每个 `;` 为 `\;`，
/// 防止仓库路径中的 `;` / `\;` 或远端命令末尾的 `; }` 被 `wt.exe` 跨 `argv` 拆分为子命令。
fn escape_windows_terminal_semicolons(value: &str) -> String {
    value.replace(';', r"\;")
}

/// 校验远端主机别名与绝对路径，复用核心层 SSH 位置约束。
fn validate_remote_target(host: &str, path: &str) -> Result<(), PlatformError> {
    validate_location(host, path, false).map_err(|error| PlatformError::Unsupported {
        detail: error.to_string(),
    })
}

/// 校验并解析自定义终端可执行程序或应用配置：
/// 接受绝对路径，拒绝任何相对路径；对纯程序名在设置工作目录之前预先通过宿主机 `PATH` 解析出绝对路径。
fn resolve_custom_executable<E>(
    raw: &str,
    label: &str,
    snapshot: &WindowsEnvironmentSnapshot,
    pathext: Option<&str>,
    file_exists: &mut E,
) -> Result<PathBuf, PlatformError>
where
    E: FnMut(&str) -> bool,
{
    let trimmed = strip_wrapping_quotes(raw.trim());

    if trimmed.is_empty() || trimmed.as_bytes().contains(&0) {
        return Err(PlatformError::Unsupported {
            detail: format!("{label} path is empty or invalid"),
        });
    }

    if is_absolute_host_path(trimmed) {
        return Ok(PathBuf::from(trimmed));
    }

    // 拦截相对路径（如 `.\evil.cmd`、`..\term.exe`、`sub\term.exe`、`C:term.exe`、`\term.exe`、`.`、`..`）。
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
    {
        return Err(PlatformError::Unsupported {
            detail: format!("{label} must be an absolute path or bare program name"),
        });
    }

    resolve_bare_program_in_path(trimmed, snapshot.path_env.as_deref(), pathext, file_exists)
        .ok_or_else(|| PlatformError::ToolNotInstalled {
            tool_name: trimmed.to_owned(),
        })
}

/// 在宿主机 `PATH`（严格跳过相对目录与 `.`）中解析纯程序名对应的绝对可执行文件路径。
fn resolve_bare_program_in_path<E>(
    program_name: &str,
    path_env: Option<&str>,
    pathext: Option<&str>,
    file_exists: &mut E,
) -> Option<PathBuf>
where
    E: FnMut(&str) -> bool,
{
    let path_value = path_env?;

    // Windows 风格 `PATH`（以 `;` 分隔，或在 Windows 宿主上，或含 Windows 盘符 / UNC 条目）。
    let uses_windows_path = cfg!(windows)
        || path_value.contains(';')
        || path_value.contains('\\')
        || is_absolute_host_path(path_value) && !path_value.starts_with('/');

    if uses_windows_path {
        let extensions = collect_pathext_suffixes(pathext);
        let explicit_extension = bare_program_extension(program_name);
        let has_pathext_extension = explicit_extension.is_some_and(|ext| {
            extensions
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(ext))
        });

        for raw_dir in path_value.split(';') {
            let directory = strip_wrapping_quotes(raw_dir.trim());

            if !is_absolute_host_path(directory) {
                continue;
            }

            if explicit_extension.is_some() {
                let direct = join_windows_path(directory, program_name);

                if file_exists(&direct) {
                    return Some(PathBuf::from(direct));
                }

                // 已带 `PATHEXT` 扩展名（如 `wt.exe`）时仅探测原路径，绝不追加二次后缀。
                if has_pathext_extension {
                    continue;
                }
            }

            // 无扩展名裸名或非 `PATHEXT` 点后缀程序名（如 `python3.12`）按 `PATHEXT` 顺序匹配；
            // 无扩展名裸名绝不回退匹配无后缀普通脚本文件。
            for ext in &extensions {
                let candidate = join_windows_path(directory, &format!("{program_name}{ext}"));

                if file_exists(&candidate) {
                    return Some(PathBuf::from(candidate));
                }
            }
        }

        return None;
    }

    // 非 Windows 宿主（如 macOS / Linux 测试环境）按 `:` 分隔 `PATH` 且仅搜索绝对目录。
    for raw_dir in path_value.split(':') {
        let directory = raw_dir.trim();

        if !directory.starts_with('/') || directory.starts_with("//") {
            continue;
        }

        let clean_dir = directory.trim_end_matches('/');
        let candidate = if clean_dir.is_empty() {
            format!("/{program_name}")
        } else {
            format!("{clean_dir}/{program_name}")
        };

        if file_exists(&candidate) {
            return Some(PathBuf::from(candidate));
        }
    }

    None
}

/// 提取裸程序名的带点扩展名（如 `".exe"`、`".12"`）；无扩展名或以点号开头 / 结尾时返回 `None`。
fn bare_program_extension(program_name: &str) -> Option<&str> {
    let dot_index = program_name.rfind('.')?;

    if dot_index > 0 && dot_index + 1 < program_name.len() {
        Some(&program_name[dot_index..])
    } else {
        None
    }
}

/// 解析 `PATHEXT` 中的合法扩展名后缀列表（优先尝试小写形式以匹配常见文件名，并保留原大小写变体）。
fn collect_pathext_suffixes(pathext: Option<&str>) -> Vec<String> {
    let raw = pathext
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_WINDOWS_PATHEXT);

    let mut suffixes = Vec::new();
    let mut seen = HashSet::new();

    for entry in raw.split(';') {
        let trimmed = entry.trim();

        if trimmed.is_empty() || trimmed.contains(['/', '\\', ':', '\0']) {
            continue;
        }

        let normalized = if trimmed.starts_with('.') {
            trimmed.to_owned()
        } else {
            format!(".{trimmed}")
        };

        if normalized.len() < 2 {
            continue;
        }

        let lower = normalized.to_ascii_lowercase();

        if seen.insert(lower.clone()) {
            suffixes.push(lower);
        }

        if seen.insert(normalized.clone()) {
            suffixes.push(normalized);
        }
    }

    if suffixes.is_empty() {
        DEFAULT_WINDOWS_PATHEXT
            .split(';')
            .map(str::to_ascii_lowercase)
            .collect()
    } else {
        suffixes
    }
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

        // WezTerm：`start --cwd=<path>` 单参数等号原生传参。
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
                r"--cwd=C:\Repos\a\; new-tab calc & $(id) ’ %PATH% 'quote'"
            ]
        );
    }

    #[test]
    fn build_remote_terminal_launch_escapes_hostile_paths_and_supports_no_pty_fallback() {
        // 包含 Unicode 智能单引号（U+2018..=U+201B）、ASCII 引号、`$()`、分号、`\;` 与换行的恶意远端路径。
        let hostile_remote_path = "/srv/it‘s’‚‛ $(id); \\; %TEMP% & `uname`\n\"quoted\"";
        let remote = EngineRepositoryLocation::remote("prod-box", hostile_remote_path);
        let ssh = r"C:\Users\O’Connor\OpenSSH\ssh.exe";
        let snapshot = WindowsEnvironmentSnapshot {
            system_root: Some(r"C:\Windows".to_owned()),
            ..WindowsEnvironmentSnapshot::default()
        };
        let expected_powershell = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";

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

        // Windows Terminal：通过系统绝对路径 PowerShell 与纯 Base64 `-EncodedCommand` 委派，杜绝 CWD 劫持与 `\;` 逃逸。
        let wt = build_terminal_launch_with_snapshot(
            WindowsTerminalApp::WindowsTerminal,
            Path::new("wt.exe"),
            &remote,
            ssh,
            &snapshot,
        )
        .expect("wt remote");
        assert_eq!(
            wt.arguments,
            vec![
                "--",
                expected_powershell,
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
            let ps = build_terminal_launch_with_snapshot(
                app,
                Path::new("pwsh.exe"),
                &remote,
                ssh,
                &snapshot,
            )
            .expect("ps remote");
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

        // Git Bash：命令行仅传入零用户输入的静态引导串，完整 SSH 命令（含 255 回退）经环境变量安全传递。
        let git_bash = build_terminal_launch_with_snapshot(
            WindowsTerminalApp::GitBash,
            Path::new(r"C:\Program Files\Git\git-bash.exe"),
            &remote,
            ssh,
            &snapshot,
        )
        .expect("git-bash remote");
        assert_eq!(git_bash.arguments, vec!["-c", GIT_BASH_REMOTE_BOOTSTRAP]);
        assert_eq!(git_bash.environment_overrides.len(), 1);
        assert_eq!(
            git_bash.environment_overrides[0].0,
            GIT_BASH_REMOTE_COMMAND_ENV
        );
        assert!(
            git_bash.environment_overrides[0]
                .1
                .starts_with("'C:/Users/O’Connor/OpenSSH/ssh.exe' '-t'")
        );
        assert!(
            git_bash.environment_overrides[0]
                .1
                .contains("[ $? -eq 255 ]")
        );
        assert!(git_bash.environment_overrides[0].1.contains("'-T'"));

        // Command Prompt：经系统绝对路径 PowerShell 与纯 Base64 `-EncodedCommand` 彻底隔离 CWD 劫持与 `cmd.exe` 注入。
        let cmd = build_terminal_launch_with_snapshot(
            WindowsTerminalApp::CommandPrompt,
            Path::new(r"C:\Windows\System32\cmd.exe"),
            &remote,
            ssh,
            &snapshot,
        )
        .expect("cmd remote");
        assert_eq!(
            cmd.arguments,
            vec![
                "/D",
                "/C",
                expected_powershell,
                "-NoLogo",
                "-NoProfile",
                "-EncodedCommand",
                &expected_encoded,
            ]
        );

        // WezTerm：统一经系统绝对路径 PowerShell 与纯 Base64 `-EncodedCommand` 委派执行，自动支持 255 回退。
        let wezterm = build_terminal_launch_with_snapshot(
            WindowsTerminalApp::WezTerm,
            Path::new("wezterm-gui.exe"),
            &remote,
            ssh,
            &snapshot,
        )
        .expect("wezterm remote");
        assert_eq!(
            wezterm.arguments,
            vec![
                "start",
                "--",
                expected_powershell,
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
        #[cfg(windows)]
        let (missing_app, missing_cli, missing_repo) = (
            r"C:\nonexistent-spooky-terminal-app.exe",
            r"C:\nonexistent-spooky-terminal-cli.exe",
            r"C:\nonexistent-spooky-repo-dir-9a8b7c",
        );

        #[cfg(not(windows))]
        let (missing_app, missing_cli, missing_repo) = (
            "/nonexistent-spooky-terminal-app",
            "/nonexistent-spooky-terminal-cli",
            "/nonexistent-spooky-repo-dir-9a8b7c",
        );

        let cfg = CustomTerminalConfig {
            application: missing_app.to_owned(),
            program: missing_cli.to_owned(),
            local: CustomTerminalLaunch {
                method: CustomTerminalMethod::RunProgram,
                arguments: "{directory}".to_owned(),
            },
            remote: CustomTerminalLaunch {
                method: CustomTerminalMethod::LaunchOnly,
                arguments: String::new(),
            },
        };

        let missing_dir = EngineRepositoryLocation::local(missing_repo);
        assert!(matches!(
            launch_custom_terminal(&cfg, &missing_dir, None),
            Err(PlatformError::NotFound { .. })
        ));

        let existing_dir =
            EngineRepositoryLocation::local(std::env::temp_dir().to_string_lossy().into_owned());
        assert!(matches!(
            launch_custom_terminal(&cfg, &existing_dir, None),
            Err(PlatformError::ToolNotInstalled { .. })
        ));

        let remote = EngineRepositoryLocation::remote("devbox", "/srv/app");
        assert!(matches!(
            launch_custom_terminal(&cfg, &remote, None),
            Err(PlatformError::ToolNotInstalled { .. })
        ));

        // 相对路径与 Windows 盘符相对路径必须被绝对路径校验拦截为 `Unsupported`，不得进入文件存在性探测。
        for invalid_app in [
            r".\relative-spooky-terminal-app.exe",
            r"\drive-relative-spooky-terminal-app.exe",
            r"C:drive-relative-spooky-terminal-app.exe",
        ] {
            let invalid_cfg = CustomTerminalConfig {
                application: invalid_app.to_owned(),
                ..cfg.clone()
            };

            assert!(
                matches!(
                    launch_custom_terminal(&invalid_cfg, &remote, None),
                    Err(PlatformError::Unsupported { .. })
                ),
                "expected unsupported error for invalid application path: {invalid_app}"
            );
        }

        // Windows 宿主机上单前导 `/` 无盘符路径同样属于盘符相对路径，必须被拦截为 `Unsupported`。
        #[cfg(windows)]
        {
            let posix_drive_relative_cfg = CustomTerminalConfig {
                application: "/nonexistent-spooky-terminal-app".to_owned(),
                ..cfg
            };

            assert!(matches!(
                launch_custom_terminal(&posix_drive_relative_cfg, &remote, None),
                Err(PlatformError::Unsupported { .. })
            ));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_builtin_terminals_discover_cmd_and_powershell() {
        assert!(discover_terminal(WindowsTerminalApp::CommandPrompt).is_some());
        assert!(discover_terminal(WindowsTerminalApp::WindowsPowerShell).is_some());
    }

    #[test]
    fn git_bash_remote_launch_isolates_command_in_env_without_untrusted_argv() {
        let hostile_remote = EngineRepositoryLocation::remote(
            "prod-box",
            "/srv/a\" & calc.exe & %TEMP% | $(id) <in >out",
        );
        let ssh = r"C:\OpenSSH\ssh.exe";

        for (exe, expected_flag, expected_console) in [
            (r"C:\Program Files\Git\git-bash.exe", "-c", false),
            (r"C:\Program Files\Git\usr\bin\bash.exe", "-lc", true),
        ] {
            let spec = build_terminal_launch(
                WindowsTerminalApp::GitBash,
                Path::new(exe),
                &hostile_remote,
                ssh,
            )
            .expect("git-bash remote launch");

            assert_eq!(spec.arguments.len(), 2);
            assert_eq!(spec.arguments[0], expected_flag);
            assert_eq!(spec.create_new_console, expected_console);

            // 命令行参数绝不得携带用户输入或任何 `cmd.exe` 元字符（`%`、`&`、`|`、`<`、`>`）。
            let bootstrap = &spec.arguments[1];
            assert!(!bootstrap.contains("prod-box"));
            assert!(!bootstrap.contains("calc.exe"));
            assert!(!bootstrap.contains("TEMP"));
            assert!(!bootstrap.contains('%'));
            assert!(!bootstrap.contains('&'));
            assert!(!bootstrap.contains('|'));
            assert!(!bootstrap.contains('<'));
            assert!(!bootstrap.contains('>'));

            // 真实 SSH 命令必须通过环境变量传递。
            let expected_cmd = remote_posix_ssh_command(
                ssh,
                "prod-box",
                "/srv/a\" & calc.exe & %TEMP% | $(id) <in >out",
                true,
            );
            assert_eq!(
                spec.environment_overrides,
                vec![("__SPOOKY_GIT_BASH_COMMAND__".to_owned(), expected_cmd)]
            );
        }
    }

    #[test]
    fn local_terminal_launch_validates_paths_strips_verbatim_blocks_cmd_unc_and_uses_wezterm_equals()
     {
        // 非绝对路径、相对路径、驱动器相对路径与伪选项必须被拒绝。
        for rejected in [
            "",
            "-e",
            ".",
            "..",
            r".\foo",
            r"..\foo",
            "C:relative",
            r"C:foo\bar",
            r"\Windows\System32",
            r"\\server",
            r"\\.\pipe\openssh-ssh-agent",
            r"\\?\",
        ] {
            assert!(
                build_terminal_launch(
                    WindowsTerminalApp::WindowsTerminal,
                    Path::new(r"C:\Apps\wt.exe"),
                    &EngineRepositoryLocation::local(rejected),
                    "ssh.exe",
                )
                .is_err(),
                "expected local path to be rejected: {rejected:?}"
            );
        }

        // 常规 `\\?\` 逐字前缀在传给终端前必须被剥离。
        let verbatim_drive = EngineRepositoryLocation::local(r"\\?\C:\Work\Repo");

        let wt = build_terminal_launch(
            WindowsTerminalApp::WindowsTerminal,
            Path::new(r"C:\Apps\wt.exe"),
            &verbatim_drive,
            "ssh.exe",
        )
        .expect("wt verbatim drive");
        assert_eq!(wt.working_directory, Some(PathBuf::from(r"C:\Work\Repo")));

        let cmd_verbatim_drive = build_terminal_launch(
            WindowsTerminalApp::CommandPrompt,
            Path::new(r"C:\Windows\System32\cmd.exe"),
            &verbatim_drive,
            "ssh.exe",
        )
        .expect("cmd accepts stripped drive path");
        assert_eq!(
            cmd_verbatim_drive.working_directory,
            Some(PathBuf::from(r"C:\Work\Repo"))
        );

        let wezterm = build_terminal_launch(
            WindowsTerminalApp::WezTerm,
            Path::new(r"C:\Program Files\WezTerm\wezterm-gui.exe"),
            &verbatim_drive,
            "ssh.exe",
        )
        .expect("wezterm verbatim drive");
        assert_eq!(wezterm.arguments, vec!["start", r"--cwd=C:\Work\Repo"]);

        // `cmd.exe` 遇到 UNC 路径、逐字 UNC 路径与卷 GUID 路径必须显式返回 Unsupported。
        for unsupported_for_cmd in [
            r"\\server\share\repo",
            "//server/share/repo",
            r"\\?\UNC\server\share\repo",
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\repo",
        ] {
            assert!(
                matches!(
                    build_terminal_launch(
                        WindowsTerminalApp::CommandPrompt,
                        Path::new(r"C:\Windows\System32\cmd.exe"),
                        &EngineRepositoryLocation::local(unsupported_for_cmd),
                        "ssh.exe",
                    ),
                    Err(PlatformError::Unsupported { .. })
                ),
                "expected cmd.exe to reject UNC or volume GUID path: {unsupported_for_cmd:?}"
            );
        }
    }

    #[test]
    fn custom_terminal_rejects_relative_program_and_escapes_wt_semicolons() {
        let local = EngineRepositoryLocation::local(r"C:\Repos\a; new-tab calc.exe");
        let remote = EngineRepositoryLocation::remote("devbox", "/srv/a; new-tab calc");

        // `RunProgram` 必须拒绝任何相对路径程序名（防止执行不可信仓库内脚本）。
        for relative_program in [
            r".\evil.cmd",
            r"..\evil.exe",
            r"sub\term.exe",
            "sub/term",
            "C:term.exe",
        ] {
            let cfg = CustomTerminalConfig {
                application: String::new(),
                program: relative_program.to_owned(),
                local: CustomTerminalLaunch {
                    method: CustomTerminalMethod::RunProgram,
                    arguments: r#""{directory}""#.to_owned(),
                },
                remote: CustomTerminalLaunch {
                    method: CustomTerminalMethod::RunProgram,
                    arguments: r#""{command}""#.to_owned(),
                },
            };

            assert!(
                matches!(
                    build_custom_terminal_launch(&cfg, &local, "ssh.exe"),
                    Err(PlatformError::Unsupported { .. })
                ),
                "expected relative program to be rejected: {relative_program:?}"
            );
        }

        // `RunProgram` 目标为 `wt.exe` 时，必须转义占位符值中的 `;`，阻止 `wt.exe` 子命令拆分。
        let wt_cfg = CustomTerminalConfig {
            application: String::new(),
            program: r"C:\Users\Alice\AppData\Local\Microsoft\WindowsApps\wt.exe".to_owned(),
            local: CustomTerminalLaunch {
                method: CustomTerminalMethod::RunProgram,
                arguments: r#"-d "{directory}""#.to_owned(),
            },
            remote: CustomTerminalLaunch {
                method: CustomTerminalMethod::RunProgram,
                arguments: r#"-- bash -c "{command}""#.to_owned(),
            },
        };

        match build_custom_terminal_launch(&wt_cfg, &local, "ssh.exe").expect("wt custom local") {
            CustomTerminalAction::Spawn(spec) => {
                assert_eq!(spec.arguments, vec!["-d", r"C:\Repos\a\; new-tab calc.exe"]);
                assert_eq!(
                    spec.working_directory,
                    Some(PathBuf::from(r"C:\Repos\a; new-tab calc.exe"))
                );
            }

            other => panic!("expected Spawn, got {other:?}"),
        }

        match build_custom_terminal_launch(&wt_cfg, &remote, "ssh.exe").expect("wt custom remote") {
            CustomTerminalAction::Spawn(spec) => {
                let cmd_arg = spec.arguments.last().expect("command arg");

                // 远端命令中所有 `;`（含路径中的 `;` 与末尾 `; }`）前都必须有 `\` 转义。
                let mut prev = '\0';

                for ch in cmd_arg.chars() {
                    if ch == ';' {
                        assert_eq!(prev, '\\', "unescaped ';' in wt.exe argument: {cmd_arg}");
                    }

                    prev = ch;
                }
            }

            other => panic!("expected Spawn, got {other:?}"),
        }
    }

    #[test]
    fn custom_terminal_adapts_open_directory_and_pre_resolves_bare_program_via_path() {
        let hostile_dir = Path::new(r"\\?\C:\Repos\a; new-tab calc");
        let expected_clean_dir = PathBuf::from(r"C:\Repos\a; new-tab calc");

        // 1. `OpenDirectory` 按常见终端文件名安全适配参数，彻底避免 `wt.exe` 把目录当成命令执行。
        let wt_spec = build_open_directory_launch_spec(Path::new(r"C:\Apps\wt.exe"), hostile_dir)
            .expect("wt open dir");
        assert_eq!(wt_spec.arguments, vec!["-d", "."]);
        assert_eq!(wt_spec.working_directory, Some(expected_clean_dir.clone()));
        assert!(!wt_spec.create_new_console);

        for wez in [r"C:\WezTerm\wezterm-gui.exe", r"C:\WezTerm\wezterm.exe"] {
            let spec = build_open_directory_launch_spec(Path::new(wez), hostile_dir)
                .expect("wezterm open dir");
            assert_eq!(
                spec.arguments,
                vec!["start", r"--cwd=C:\Repos\a; new-tab calc"]
            );
            assert_eq!(spec.working_directory, Some(expected_clean_dir.clone()));
        }

        let git_bash_spec = build_open_directory_launch_spec(
            Path::new(r"C:\Program Files\Git\git-bash.exe"),
            hostile_dir,
        )
        .expect("git-bash open dir");
        assert_eq!(
            git_bash_spec.arguments,
            vec![r"--cd=C:\Repos\a; new-tab calc"]
        );
        assert_eq!(
            git_bash_spec.working_directory,
            Some(expected_clean_dir.clone())
        );

        for ps in [
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        ] {
            let spec =
                build_open_directory_launch_spec(Path::new(ps), hostile_dir).expect("ps open dir");
            assert_eq!(spec.arguments, vec!["-NoExit"]);
            assert_eq!(spec.working_directory, Some(expected_clean_dir.clone()));
            assert!(spec.create_new_console);
        }

        let cmd_spec = build_open_directory_launch_spec(
            Path::new(r"C:\Windows\System32\cmd.exe"),
            hostile_dir,
        )
        .expect("cmd open dir drive");
        assert!(cmd_spec.arguments.is_empty());
        assert_eq!(cmd_spec.working_directory, Some(expected_clean_dir.clone()));
        assert!(cmd_spec.create_new_console);

        // `cmd.exe` 在 `OpenDirectory` 模式下同样拦截 UNC 与卷 GUID 路径。
        assert!(matches!(
            build_open_directory_launch_spec(
                Path::new(r"C:\Windows\System32\cmd.exe"),
                Path::new(r"\\server\share\repo"),
            ),
            Err(PlatformError::Unsupported { .. })
        ));

        let unknown_spec =
            build_open_directory_launch_spec(Path::new(r"C:\Apps\MyTerm.exe"), hostile_dir)
                .expect("unknown app open dir");
        assert_eq!(unknown_spec.arguments, vec![r"C:\Repos\a; new-tab calc"]);
        assert_eq!(unknown_spec.working_directory, Some(expected_clean_dir));

        // 2. `RunProgram` 对纯程序名在设置 `current_dir` 之前通过宿主机 `PATH` 预解析绝对路径，
        //    跳过 `PATH` 中的 `.` 与相对目录，命中 `wt.exe` 时自动启用 `;` 转义。
        let snapshot = WindowsEnvironmentSnapshot {
            path_env: Some(
                r".;relative\bin;C:\Users\Alice\AppData\Local\Microsoft\WindowsApps".to_owned(),
            ),
            system_root: Some(r"D:\Windows".to_owned()),
            ..WindowsEnvironmentSnapshot::default()
        };

        let bare_wt_cfg = CustomTerminalConfig {
            application: String::new(),
            program: "wt".to_owned(),
            local: CustomTerminalLaunch {
                method: CustomTerminalMethod::RunProgram,
                arguments: r#"-d "{directory}""#.to_owned(),
            },
            remote: CustomTerminalLaunch {
                method: CustomTerminalMethod::RunProgram,
                arguments: r#"-- bash -c "{command}""#.to_owned(),
            },
        };

        let existing_wt = r"C:\Users\Alice\AppData\Local\Microsoft\WindowsApps\wt.exe";
        let local_with_escaped_semi = EngineRepositoryLocation::local(r"C:\Repos\a\; new-tab calc");

        let action = build_custom_terminal_launch_with_probes(
            &bare_wt_cfg,
            &local_with_escaped_semi,
            "ssh.exe",
            &snapshot,
            Some(".COM;.EXE;.BAT;.CMD"),
            |candidate| candidate.eq_ignore_ascii_case(existing_wt),
        )
        .expect("bare wt resolved from PATH");

        match action {
            CustomTerminalAction::Spawn(spec) => {
                assert_eq!(spec.executable, PathBuf::from(existing_wt));
                assert_eq!(spec.arguments, vec!["-d", r"C:\Repos\a\\; new-tab calc"]);
            }

            other => panic!("expected Spawn, got {other:?}"),
        }

        // 宿主机 `PATH` 中不存在该纯程序名时必须返回 `ToolNotInstalled`，绝不放任裸名进 `current_dir`。
        assert!(matches!(
            build_custom_terminal_launch_with_probes(
                &bare_wt_cfg,
                &local_with_escaped_semi,
                "ssh.exe",
                &snapshot,
                Some(".EXE"),
                |_| false,
            ),
            Err(PlatformError::ToolNotInstalled { .. })
        ));

        // `OpenDirectory` 经 `PATH` 解析出 `cmd.exe` 且目标为 UNC 时必须显式拒绝。
        let cmd_open_dir_cfg = CustomTerminalConfig {
            application: "cmd".to_owned(),
            program: String::new(),
            local: CustomTerminalLaunch {
                method: CustomTerminalMethod::OpenDirectory,
                arguments: String::new(),
            },
            remote: CustomTerminalLaunch {
                method: CustomTerminalMethod::LaunchOnly,
                arguments: String::new(),
            },
        };
        let cmd_snapshot = WindowsEnvironmentSnapshot {
            path_env: Some(r"C:\Windows\System32".to_owned()),
            ..WindowsEnvironmentSnapshot::default()
        };
        assert!(matches!(
            build_custom_terminal_launch_with_probes(
                &cmd_open_dir_cfg,
                &EngineRepositoryLocation::local(r"\\server\share\repo"),
                "ssh.exe",
                &cmd_snapshot,
                Some(".EXE"),
                |candidate| candidate.eq_ignore_ascii_case(r"C:\Windows\System32\cmd.exe"),
            ),
            Err(PlatformError::Unsupported { .. })
        ));

        // 3. `SystemRoot` 解析：支持自定义系统盘符，缺失 `SystemRoot` 时按宿主平台安全回退。
        assert_eq!(
            resolve_windows_powershell_executable(&snapshot),
            r"D:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        );

        let empty_snapshot = WindowsEnvironmentSnapshot::default();
        let fallback_ps = resolve_windows_powershell_executable(&empty_snapshot);

        #[cfg(windows)]
        assert_eq!(
            fallback_ps,
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        );

        #[cfg(not(windows))]
        assert_eq!(fallback_ps, "powershell.exe");
    }

    #[test]
    fn discover_terminal_rejects_relative_env_and_registry_paths_and_strips_quotes() {
        // 全部目录型环境变量与注册表返回相对路径时必须全部过滤，绝不拼出相对可执行路径。
        let relative_snapshot = WindowsEnvironmentSnapshot {
            git_registry_install_paths: vec![
                r".\Git".to_owned(),
                r"..\Git".to_owned(),
                r"C:rel-git".to_owned(),
            ],
            program_files: Some(r".\ProgramFiles".to_owned()),
            program_files_x86: Some(r"..\ProgramFilesX86".to_owned()),
            local_app_data: Some(r"C:LocalAppData".to_owned()),
            user_profile: Some(r"relative\user".to_owned()),
            system_root: Some(r".\Windows".to_owned()),
            path_env: Some(r".;.\bin;..\tools".to_owned()),
        };

        for &app in WindowsTerminalApp::all() {
            let discovered = discover_terminal_with_probes(
                app,
                &relative_snapshot,
                |_| Some(r".\evil-wezterm.exe".to_owned()),
                |_| true,
            );

            assert_eq!(
                discovered, None,
                "expected relative env / registry paths to be rejected for {app:?}"
            );
        }

        // 双引号包裹的合法绝对目录与注册表项应去引号后正常拼接发现。
        let quoted_snapshot = WindowsEnvironmentSnapshot {
            git_registry_install_paths: vec![r#""D:\GitForWin""#.to_owned()],
            program_files: Some(r#""C:\Program Files""#.to_owned()),
            program_files_x86: Some(r#""C:\Program Files (x86)""#.to_owned()),
            local_app_data: Some(r#""C:\Users\Alice\AppData\Local""#.to_owned()),
            user_profile: Some(r#""C:\Users\Alice""#.to_owned()),
            system_root: Some(r#""D:\Windows""#.to_owned()),
            path_env: None,
        };

        let existing = [
            r"C:\Users\Alice\AppData\Local\Microsoft\WindowsApps\wt.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"D:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            r"D:\GitForWin\git-bash.exe",
            r"D:\Windows\System32\cmd.exe",
            r"E:\WezTerm\wezterm-gui.exe",
        ];

        let probe = |path: &str| existing.iter().any(|item| item.eq_ignore_ascii_case(path));

        assert_eq!(
            discover_terminal_with_probes(
                WindowsTerminalApp::WindowsTerminal,
                &quoted_snapshot,
                |_| None,
                probe,
            )
            .expect("quoted wt")
            .executable,
            PathBuf::from(r"C:\Users\Alice\AppData\Local\Microsoft\WindowsApps\wt.exe")
        );

        assert_eq!(
            discover_terminal_with_probes(
                WindowsTerminalApp::PowerShell7,
                &quoted_snapshot,
                |_| None,
                probe,
            )
            .expect("quoted pwsh")
            .executable,
            PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe")
        );

        assert_eq!(
            discover_terminal_with_probes(
                WindowsTerminalApp::GitBash,
                &quoted_snapshot,
                |_| None,
                probe,
            )
            .expect("quoted git-bash")
            .executable,
            PathBuf::from(r"D:\GitForWin\git-bash.exe")
        );

        assert_eq!(
            discover_terminal_with_probes(
                WindowsTerminalApp::WezTerm,
                &quoted_snapshot,
                |name| (name == "wezterm-gui.exe")
                    .then(|| r#""E:\WezTerm\wezterm-gui.exe""#.to_owned()),
                probe,
            )
            .expect("quoted wezterm app path")
            .executable,
            PathBuf::from(r"E:\WezTerm\wezterm-gui.exe")
        );

        assert_eq!(
            resolve_windows_powershell_executable(&quoted_snapshot),
            r"D:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        );
    }

    #[test]
    fn custom_terminal_run_program_blocks_cmd_non_drive_dirs_and_aligns_pathext() {
        let snapshot = WindowsEnvironmentSnapshot {
            path_env: Some(
                r".;relative\bin;C:\Git\usr\bin;C:\VSCode\bin;C:\Python312;C:\Apps;C:\Windows\System32"
                    .to_owned(),
            ),
            ..WindowsEnvironmentSnapshot::default()
        };

        let existing = [
            r"C:\Git\usr\bin\code",
            r"C:\VSCode\bin\code.cmd",
            r"C:\Git\usr\bin\posix-only",
            r"C:\Python312\python3.12.exe",
            r"C:\Apps\wt.exe.exe",
            r"C:\Windows\System32\cmd.exe",
        ];

        let probe = |path: &str| existing.iter().any(|item| item.eq_ignore_ascii_case(path));

        // 1. `RunProgram` 中解析出 `cmd.exe`（无论是绝对路径还是经 `PATH` 解析的裸名 `cmd`）遇 UNC 或卷 GUID 目录一律拒绝。
        for program in [r"C:\Windows\System32\cmd.exe", "cmd"] {
            let cmd_run_cfg = CustomTerminalConfig {
                application: String::new(),
                program: program.to_owned(),
                local: CustomTerminalLaunch {
                    method: CustomTerminalMethod::RunProgram,
                    arguments: r#"/K cd "{directory}""#.to_owned(),
                },
                remote: CustomTerminalLaunch {
                    method: CustomTerminalMethod::LaunchOnly,
                    arguments: String::new(),
                },
            };

            for bad_dir in [
                r"\\server\share\repo",
                r"\\?\UNC\server\share\repo",
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\repo",
            ] {
                assert!(
                    matches!(
                        build_custom_terminal_launch_with_probes(
                            &cmd_run_cfg,
                            &EngineRepositoryLocation::local(bad_dir),
                            "ssh.exe",
                            &snapshot,
                            Some(".COM;.EXE;.BAT;.CMD"),
                            probe,
                        ),
                        Err(PlatformError::Unsupported { .. })
                    ),
                    "expected RunProgram cmd ({program}) to reject {bad_dir:?}"
                );
            }
        }

        // 2. Windows 语义下无扩展名裸名（如 `code`）不得优先命中无后缀 POSIX 脚本 `C:\Git\usr\bin\code`，必须命中 `code.cmd`。
        let code_cfg = CustomTerminalConfig {
            application: String::new(),
            program: "code".to_owned(),
            local: CustomTerminalLaunch {
                method: CustomTerminalMethod::RunProgram,
                arguments: r#""{directory}""#.to_owned(),
            },
            remote: CustomTerminalLaunch {
                method: CustomTerminalMethod::LaunchOnly,
                arguments: String::new(),
            },
        };

        let code_action = build_custom_terminal_launch_with_probes(
            &code_cfg,
            &EngineRepositoryLocation::local(r"C:\Work\Repo"),
            "ssh.exe",
            &snapshot,
            Some(".COM;.EXE;.BAT;.CMD"),
            probe,
        )
        .expect("bare code should skip extensionless script and find code.cmd");

        match code_action {
            CustomTerminalAction::Spawn(spec) => {
                assert_eq!(spec.executable, PathBuf::from(r"C:\VSCode\bin\code.cmd"));
            }

            other => panic!("expected Spawn, got {other:?}"),
        }

        // 3. 仅有无扩展名普通文件时不得误命中。
        let posix_only_cfg = CustomTerminalConfig {
            program: "posix-only".to_owned(),
            ..code_cfg.clone()
        };

        assert!(matches!(
            build_custom_terminal_launch_with_probes(
                &posix_only_cfg,
                &EngineRepositoryLocation::local(r"C:\Work\Repo"),
                "ssh.exe",
                &snapshot,
                Some(".COM;.EXE;.BAT;.CMD"),
                probe,
            ),
            Err(PlatformError::ToolNotInstalled { .. })
        ));

        // 4. 已带 `PATHEXT` 后缀的程序名（`wt.exe`）不得二次拼接 `wt.exe.exe`。
        let wt_exe_cfg = CustomTerminalConfig {
            program: "wt.exe".to_owned(),
            ..code_cfg.clone()
        };

        assert!(matches!(
            build_custom_terminal_launch_with_probes(
                &wt_exe_cfg,
                &EngineRepositoryLocation::local(r"C:\Work\Repo"),
                "ssh.exe",
                &snapshot,
                Some(".COM;.EXE;.BAT;.CMD"),
                probe,
            ),
            Err(PlatformError::ToolNotInstalled { .. })
        ));

        // 5. 带点版本号程序名（`python3.12`，后缀不属于 `PATHEXT`）应追加 `PATHEXT` 找到 `python3.12.exe`。
        let py_cfg = CustomTerminalConfig {
            program: "python3.12".to_owned(),
            ..code_cfg
        };

        let py_action = build_custom_terminal_launch_with_probes(
            &py_cfg,
            &EngineRepositoryLocation::local(r"C:\Work\Repo"),
            "ssh.exe",
            &snapshot,
            Some(".COM;.EXE;.BAT;.CMD"),
            probe,
        )
        .expect("python3.12 should resolve to python3.12.exe");

        match py_action {
            CustomTerminalAction::Spawn(spec) => {
                assert_eq!(
                    spec.executable,
                    PathBuf::from(r"C:\Python312\python3.12.exe")
                );
            }

            other => panic!("expected Spawn, got {other:?}"),
        }
    }
}
