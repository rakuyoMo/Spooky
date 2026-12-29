//! Windows 自定义工具栏脚本运行器（PowerShell / `cmd` / Git Bash 路由与 `spooky` 命令回调）。

mod interpreter;
mod output;
mod relay;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use spooky_core::callback::SessionInfo;
use spooky_core::engine::wire::{EngineRepositoryLocation, generate_uuid_v4_upper};
use spooky_core::files::strip_windows_verbatim_prefix;
#[cfg(any(windows, test))]
use spooky_core::files::{WINDOWS_IO_RETRY_BACKOFF_MS, is_file_in_use_error};
use spooky_core::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic,
};
use spooky_core::platform::script_runner::ScriptCommandSink;
use spooky_core::platform::{
    PlatformFuture, ScriptExecutionRequest, ScriptExecutionResult, ScriptRunnerError,
    ScriptRunnerPort,
};
use spooky_core::process::platform::{TargetPlatform, current_platform, prepend_to_path_for};
use spooky_core::process::{
    DEFAULT_CANCELLATION_GRACE_MS, EnvOverride, LocalProcessRequest, LocalProcessResult,
    OutputMode, ProcessEnvironment, ProcessFailureKind, ProcessStdin, ProcessTerminationStatus,
    execute_local_process,
};
use spooky_core::runtime::CancelToken;

use self::interpreter::{
    CMD_INTERNAL_QUOTE_ENV, CMD_INTERNAL_SCRIPT_ENV, InterpreterSearchContext,
    POWERSHELL_INTERNAL_SCRIPT_ENV, format_launch_diagnostic, lookup_non_empty_env_ci,
    merge_windows_path_entries, plan_script_invocation, validate_invocation_working_directory,
};
use self::output::TailOutputBuffer;
use self::relay::ToolbarCallbackServer;

/// 工具栏脚本回调诊断日志类别名称。
const DIAGNOSTIC_CATEGORY: &str = "WindowsScriptRunner";

/// 注入给脚本及 `spooky(.exe)` 的私有会话目录环境变量名。
pub const TOOLBAR_SESSION_DIR_ENV: &str = "SPOOKY_TOOLBAR_SESSION_DIR";

/// Windows 临时 `bin/spooky` 的 MSYS2 POSIX 包装脚本，禁用路径参数自动转换并直接移交 `spooky.exe`。
const MSYS_SPOOKY_WRAPPER_SCRIPT: &str = "#!/bin/sh\nMSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' exec \"$(dirname \"$0\")/spooky.exe\" \"$@\"\n";

/// 跨平台可测的 Windows 自定义工具栏脚本运行器，实现 `ScriptRunnerPort`。
#[derive(Debug, Clone)]
pub struct WindowsScriptRunner {
    /// 随包分发的 `spooky-callback` / `spooky-callback.exe` 绝对路径。
    spooky_callback_executable: PathBuf,

    /// 可选配置或测试注入的 Git Bash 可执行文件 / 安装目录候选。
    git_bash_search_paths: Vec<PathBuf>,

    /// 可选配置或测试注入的 PowerShell 可执行文件 / 安装目录候选。
    powershell_search_paths: Vec<PathBuf>,

    /// 可选临时会话根目录覆盖（为空时默认使用 `std::env::temp_dir()`）。
    temp_root: Option<PathBuf>,
}

impl WindowsScriptRunner {
    /// 使用随包 `spooky-callback` / `spooky-callback.exe` 路径创建脚本运行器。
    pub fn new(spooky_callback_executable: impl Into<PathBuf>) -> Self {
        Self {
            spooky_callback_executable: spooky_callback_executable.into(),
            git_bash_search_paths: Vec::new(),
            powershell_search_paths: Vec::new(),
            temp_root: None,
        }
    }

    /// 配置可选的 Git Bash 搜索路径（可执行文件路径或 Git 安装根目录），优先于系统默认探测。
    pub fn with_git_bash_search_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.git_bash_search_paths = paths;
        self
    }

    /// 配置可选的 PowerShell 搜索路径（`pwsh.exe` / `powershell.exe` 或所在目录），优先于系统默认探测。
    pub fn with_powershell_search_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.powershell_search_paths = paths;
        self
    }

    /// 覆盖私有临时会话目录的父目录（便于隔离集成测试与目录清理断言）。
    pub fn with_temp_root(mut self, temp_root: impl Into<PathBuf>) -> Self {
        self.temp_root = Some(temp_root.into());
        self
    }

    /// 返回当前配置的 `spooky-callback` 可执行文件路径。
    pub fn spooky_callback_executable(&self) -> &Path {
        &self.spooky_callback_executable
    }

    /// 执行单次自定义工具栏脚本：准备私有会话目录与回环回调服务、启动子进程、排空回调并彻底清理临时目录。
    async fn execute_script(
        &self,
        request: ScriptExecutionRequest,
        on_command: ScriptCommandSink,
        cancel: CancelToken,
    ) -> Result<ScriptExecutionResult, ScriptRunnerError> {
        if cancel.is_cancelled() {
            return Err(ScriptRunnerError::Cancelled);
        }

        let working_directory = resolve_working_directory(
            &request.repository,
            &request.environment,
            current_platform(),
        )?;

        // 创建唯一私有会话目录并由 RAII 守卫托底清理，确保任何错误或取消路径均不残留文件。
        let temp_base = self.temp_root.clone().unwrap_or_else(std::env::temp_dir);
        let session_guard = TempSessionDirGuard::create(&temp_base).map_err(|diagnostic| {
            emit_runner_error("创建脚本临时会话目录失败", "PreparationFailed");
            ScriptRunnerError::PreparationFailed { diagnostic }
        })?;

        #[cfg(windows)]
        let git_registry_install_paths = crate::environment::read_git_for_windows_install_paths();

        #[cfg(not(windows))]
        let git_registry_install_paths: Vec<String> = Vec::new();

        let context = InterpreterSearchContext {
            platform: current_platform(),
            environment: &request.environment,
            git_bash_search_paths: &self.git_bash_search_paths,
            powershell_search_paths: &self.powershell_search_paths,
            git_registry_install_paths: &git_registry_install_paths,
        };

        let invocation = plan_script_invocation(&request.script, session_guard.path(), &context)?;
        validate_invocation_working_directory(&invocation, &working_directory, current_platform())?;

        // 启动回环 TCP 工具栏回调服务端并写入受保护的 `session.json`。
        let server = ToolbarCallbackServer::start(on_command).map_err(|diagnostic| {
            emit_runner_error("启动工具栏回调监听失败", "PreparationFailed");
            ScriptRunnerError::PreparationFailed { diagnostic }
        })?;

        let prepared = prepare_session_files(
            session_guard.path(),
            &self.spooky_callback_executable,
            &invocation.file,
            server.port(),
            server.token(),
        );

        let commands_dir = match prepared {
            Ok(dir) => dir,

            Err(diagnostic) => {
                server.abort_and_join().await;
                emit_runner_error("准备脚本运行文件失败", "PreparationFailed");
                return Err(ScriptRunnerError::PreparationFailed { diagnostic });
            }
        };

        let env_overrides = prepare_script_environment(
            &request.environment,
            &commands_dir,
            session_guard.path(),
            &invocation.extra_environment,
            current_platform(),
        );

        let tail_buffer = Arc::new(TailOutputBuffer::with_default_limit());

        let process_request = LocalProcessRequest {
            executable: invocation.executable,
            arguments: invocation.arguments,
            working_directory: Some(working_directory),
            environment: ProcessEnvironment {
                inherit_current: false,
                overrides: env_overrides,
            },
            stdin: ProcessStdin::None,
            output_mode: OutputMode::StreamedAll,
            stdout_limit: 0,
            stderr_limit: 0,
            cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
        };

        let process_result = execute_local_process(
            process_request,
            cancel,
            Some(Arc::clone(&tail_buffer) as Arc<dyn spooky_core::process::ProcessOutputSink>),
        )
        .await;

        finalize_process_result(
            process_result,
            server,
            session_guard,
            &tail_buffer,
            invocation.shebang_line.as_deref(),
        )
        .await
    }
}

impl ScriptRunnerPort for WindowsScriptRunner {
    fn run<'a>(
        &'a self,
        request: ScriptExecutionRequest,
        on_command: ScriptCommandSink,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<ScriptExecutionResult, ScriptRunnerError>> {
        Box::pin(async move { self.execute_script(request, on_command, cancel).await })
    }
}

/// 根据仓库位置解析脚本工作目录：本机仓库校验路径存在，远端仓库使用当前用户主目录。
pub(crate) fn resolve_working_directory(
    location: &EngineRepositoryLocation,
    environment: &HashMap<String, String>,
    platform: TargetPlatform,
) -> Result<PathBuf, ScriptRunnerError> {
    match location {
        EngineRepositoryLocation::Local { path } => {
            let dir = PathBuf::from(path);

            if !dir.is_dir() {
                return Err(ScriptRunnerError::LaunchFailed {
                    diagnostic: format!("repository working directory does not exist: {path}"),
                });
            }

            Ok(dir)
        }

        EngineRepositoryLocation::Remote { .. } => {
            let home = resolve_user_home_directory(environment, platform)
                .filter(|dir| dir.is_dir())
                .unwrap_or_else(std::env::temp_dir);

            Ok(home)
        }
    }
}

/// 构造传给子进程的环境变量覆盖列表：将 `<session>/bin` 前置进 `PATH` / `Path`（Windows 下无双键冲突）、
/// 注入 `SPOOKY_TOOLBAR_SESSION_DIR` 与本次启动附加内部变量，并清理残留的 `SPOOKY_CALLBACK_MODE` 及陈旧内部键。
pub(crate) fn prepare_script_environment(
    base_env: &HashMap<String, String>,
    commands_dir: &Path,
    session_dir: &Path,
    extra_environment: &[(String, String)],
    platform: TargetPlatform,
) -> Vec<EnvOverride> {
    let commands_str = commands_dir.to_string_lossy();
    let session_str = session_dir.to_string_lossy();

    match platform {
        TargetPlatform::Windows => {
            prepare_windows_environment(base_env, &commands_str, &session_str, extra_environment)
        }

        TargetPlatform::Unix => {
            prepare_unix_environment(base_env, &commands_str, &session_str, extra_environment)
        }
    }
}

/// 根据子进程最终状态排空或中止回调服务、清理临时目录，并映射为 `ScriptExecutionResult` 或精确错误。
async fn finalize_process_result(
    process_result: LocalProcessResult,
    server: ToolbarCallbackServer,
    session_guard: TempSessionDirGuard,
    tail_buffer: &TailOutputBuffer,
    shebang_line: Option<&str>,
) -> Result<ScriptExecutionResult, ScriptRunnerError> {
    if process_result.is_cancelled {
        server.abort_and_join().await;
        drop(session_guard);

        emit_runner_info("自定义工具栏脚本执行已取消", "Cancelled");
        return Err(ScriptRunnerError::Cancelled);
    }

    match process_result.failure_kind {
        ProcessFailureKind::None => {
            // 先优雅关闭回调服务端并排空所有已接受连接的回调交付，最后再移除临时会话目录。
            server.finish_gracefully().await;
            drop(session_guard);

            let (exit_code, termination_signal) = match process_result.termination {
                Some(ProcessTerminationStatus::Exited(code)) => (Some(code), None),
                Some(ProcessTerminationStatus::Signaled(signal)) => (None, Some(signal)),
                None => (None, None),
            };

            Ok(ScriptExecutionResult {
                exit_code,
                termination_signal,
                output: tail_buffer.to_utf8_string(),
            })
        }

        ProcessFailureKind::LaunchFailed => {
            server.abort_and_join().await;
            drop(session_guard);

            let detail = process_result
                .diagnostic
                .unwrap_or_else(|| "failed to launch script process".to_owned());

            let diagnostic = format_launch_diagnostic(shebang_line, &detail);

            emit_runner_error("启动自定义工具栏脚本失败", "LaunchFailed");
            Err(ScriptRunnerError::LaunchFailed { diagnostic })
        }

        ProcessFailureKind::OutputLimitExceeded => {
            server.abort_and_join().await;
            drop(session_guard);

            emit_runner_error("自定义工具栏脚本输出超过安全上限", "OutputLimitExceeded");
            Err(ScriptRunnerError::LaunchFailed {
                diagnostic: "script output exceeded safety buffer limit".to_owned(),
            })
        }

        ProcessFailureKind::IoFailed => {
            server.abort_and_join().await;
            drop(session_guard);

            let diagnostic = process_result
                .diagnostic
                .unwrap_or_else(|| "script execution I/O failed".to_owned());

            emit_runner_error("执行自定义工具栏脚本时发生管道故障", "IoFailed");
            Err(ScriptRunnerError::LaunchFailed { diagnostic })
        }
    }
}

/// 私有临时会话目录守卫，离开作用域时彻底清理整个目录树。
struct TempSessionDirGuard {
    /// 已规范化（剥离 Windows `\\?\` 前缀）的会话根目录路径。
    path: PathBuf,
}

impl TempSessionDirGuard {
    /// 在指定父目录下创建唯一的私有 `Spooky-Script-<UUID>` 目录并校验安全属性。
    fn create(base_dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(base_dir)
            .map_err(|err| format!("failed to ensure temp root directory: {err}"))?;

        let clean_base = strip_windows_verbatim_prefix(base_dir);
        let folder_name = format!("Spooky-Script-{}", generate_uuid_v4_upper());
        let session_dir = clean_base.join(folder_name);

        // 创建目录后立刻交由守卫接管，避免后续权限或重解析点校验失败时残留空目录。
        create_raw_private_directory(&session_dir, "script session directory")?;
        let guard = Self { path: session_dir };

        verify_private_directory_security(guard.path(), "script session directory")?;

        Ok(guard)
    }

    /// 返回当前私有临时会话目录路径。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempSessionDirGuard {
    fn drop(&mut self) {
        remove_session_dir_with_retry(&self.path);
    }
}

/// 在私有临时会话目录下写入 `session.json`、`bin/spooky(.exe)` 与脚本文本文件。
fn prepare_session_files(
    session_dir: &Path,
    spooky_callback_executable: &Path,
    script_file: &interpreter::ScriptFileSpec,
    port: u16,
    token: &str,
) -> Result<PathBuf, String> {
    // 1. 写入 `session.json`（Unix 下原子以 `0600` 创建并显式固化权限，Windows 下核验非重解析点）。
    let session_info = SessionInfo {
        port,
        token: token.to_owned(),
    };

    let session_json = serde_json::to_vec(&session_info)
        .map_err(|err| format!("failed to encode session.json: {err}"))?;

    write_private_file(&session_dir.join("session.json"), &session_json, false)?;

    // 2. 创建 `<session>/bin` 并注入回调可执行入口；Windows 或 `.exe` 源二进制布局同步写入 `bin/spooky` MSYS2 包装脚本。
    let commands_dir = session_dir.join("bin");
    create_raw_private_directory(&commands_dir, "script bin directory")?;
    verify_private_directory_security(&commands_dir, "script bin directory")?;

    let use_windows_bin_layout = cfg!(windows) || has_exe_extension(spooky_callback_executable);

    if use_windows_bin_layout {
        let exe_target = commands_dir.join("spooky.exe");
        install_spooky_command_binary(spooky_callback_executable, &exe_target)?;

        let wrapper_target = commands_dir.join("spooky");
        write_wrapper_script(&wrapper_target, MSYS_SPOOKY_WRAPPER_SCRIPT.as_bytes())?;
    } else {
        let spooky_target = commands_dir.join("spooky");
        install_spooky_command_binary(spooky_callback_executable, &spooky_target)?;
    }

    // 3. 写入脚本文本文件（Unix 下直接赋予 `0700` 可执行权限）。
    let script_path = session_dir.join(script_file.file_name);
    write_private_file(&script_path, &script_file.contents, true)?;

    Ok(commands_dir)
}

/// 将 `spooky-callback` 安装到 `<session>/bin/spooky(.exe)`：先校验真实可执行文件，再优先硬链接、失败回退复制。
fn install_spooky_command_binary(source: &Path, target: &Path) -> Result<(), String> {
    // 严格要求源路径可规范化为存在的普通可执行文件，杜绝硬链接悬空符号链接或不可执行文件。
    let canonical = fs::canonicalize(source)
        .map_err(|err| format!("failed to resolve spooky command binary: {err}"))?;

    let resolved_source = strip_windows_verbatim_prefix(&canonical);
    let metadata = fs::metadata(&resolved_source)
        .map_err(|err| format!("failed to inspect spooky command binary: {err}"))?;

    if !metadata.is_file() {
        return Err("spooky command path is not a regular file".to_owned());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        if (metadata.permissions().mode() & 0o111) == 0 {
            return Err("spooky command binary is not executable".to_owned());
        }
    }

    if fs::hard_link(&resolved_source, target).is_ok() {
        return Ok(());
    }

    // 仅在回退复制的新独立文件上设置 `0700`，绝不修改硬链接指向的原始二进制权限。
    fs::copy(&resolved_source, target)
        .map_err(|err| format!("failed to provision spooky command binary: {err}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(target, fs::Permissions::from_mode(0o700))
            .map_err(|err| format!("failed to mark copied spooky binary executable: {err}"))?;
    }

    Ok(())
}

/// 在临时会话目录中以排他创建模式写入私有文件，并在 Unix 上显式固化权限以规避 `umask` 屏蔽执行位。
fn write_private_file(path: &Path, contents: &[u8], executable: bool) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::OpenOptionsExt;

        let mode = if executable { 0o700 } else { 0o600 };
        options.mode(mode);
        mode
    };

    #[cfg(not(unix))]
    let _ = executable;

    let mut file = options
        .open(path)
        .map_err(|err| format!("failed to create session file: {err}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        file.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|err| format!("failed to set session file permissions: {err}"))?;
    }

    file.write_all(contents)
        .and_then(|()| file.flush())
        .map_err(|err| format!("failed to write session file: {err}"))?;

    #[cfg(windows)]
    verify_windows_non_reparse_file(path)?;

    Ok(())
}

/// 排他创建私有目录（Unix 使用 `0700` 建目录，Windows 调用 `create_dir`）。
fn create_raw_private_directory(path: &Path, label: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(path)
            .map_err(|err| format!("failed to create {label}: {err}"))
    }

    #[cfg(not(unix))]
    {
        fs::create_dir(path).map_err(|err| format!("failed to create {label}: {err}"))
    }
}

/// 校验并加固已创建的私有目录安全属性（Unix 强制 `0700`，Windows 核验非重解析点目录）。
fn verify_private_directory_security(path: &Path, label: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // 显式重设 `0700`，确保不受进程 `umask` 影响。
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|err| format!("failed to set 0700 permissions on {label}: {err}"))?;
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

        let meta = fs::symlink_metadata(path)
            .map_err(|err| format!("failed to inspect {label} metadata: {err}"))?;

        if meta.file_type().is_symlink()
            || !meta.is_dir()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err(format!("{label} is an unsafe reparse point"));
        }
    }

    #[cfg(not(any(unix, windows)))]
    let _ = (path, label);

    Ok(())
}

/// Windows 平台核验新建的会话文件不是重解析点或符号链接，与 `spooky-callback` 校验口径一致。
#[cfg(windows)]
fn verify_windows_non_reparse_file(path: &Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    let meta = fs::symlink_metadata(path)
        .map_err(|err| format!("failed to inspect session file metadata: {err}"))?;

    if meta.file_type().is_symlink()
        || !meta.is_file()
        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Err("script session file is an unsafe reparse point".to_owned());
    }

    Ok(())
}

/// 解析当前用户主目录（Windows 优先 `USERPROFILE` / `HOMEDRIVE` + `HOMEPATH`，Unix 优先 `HOME`）。
fn resolve_user_home_directory(
    environment: &HashMap<String, String>,
    platform: TargetPlatform,
) -> Option<PathBuf> {
    match platform {
        TargetPlatform::Windows => {
            if let Some(profile) = lookup_non_empty_env_ci(environment, "USERPROFILE") {
                return Some(PathBuf::from(profile));
            }

            if let (Some(drive), Some(path)) = (
                lookup_non_empty_env_ci(environment, "HOMEDRIVE"),
                lookup_non_empty_env_ci(environment, "HOMEPATH"),
            ) {
                return Some(PathBuf::from(format!("{drive}{path}")));
            }

            if let Some(home) = lookup_non_empty_env_ci(environment, "HOME") {
                return Some(PathBuf::from(home));
            }

            std::env::var_os("USERPROFILE")
                .filter(|value| !value.is_empty())
                .or_else(|| std::env::var_os("HOME").filter(|value| !value.is_empty()))
                .map(PathBuf::from)
        }

        TargetPlatform::Unix => environment
            .get("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
            }),
    }
}

/// 按 Windows Unicode 大小写不敏感键语义合并 `Path` / `PATH`、消除 `Temp` / `TEMP` 等重复变体并注入受控变量。
fn prepare_windows_environment(
    base_env: &HashMap<String, String>,
    commands_dir: &str,
    session_dir: &str,
    extra_environment: &[(String, String)],
) -> Vec<EnvOverride> {
    let extra_lowered: Vec<String> = extra_environment
        .iter()
        .map(|(key, _)| key.to_lowercase())
        .collect();

    // 确定性排序（先小写后大写），避免 `HashMap` 遍历次序导致旧大小写变体覆盖新值。
    let mut sorted_entries: Vec<(&str, &str)> = base_env
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();

    sorted_entries.sort_by(|left, right| {
        left.0
            .to_lowercase()
            .cmp(&right.0.to_lowercase())
            .then_with(|| right.0.cmp(left.0))
    });

    let mut deduped: HashMap<String, (String, String)> = HashMap::with_capacity(base_env.len());

    for (key, value) in sorted_entries {
        let lowered = key.to_lowercase();

        if lowered == "path"
            || lowered == TOOLBAR_SESSION_DIR_ENV.to_lowercase()
            || lowered == "spooky_callback_mode"
            || lowered == CMD_INTERNAL_QUOTE_ENV.to_lowercase()
            || lowered == CMD_INTERNAL_SCRIPT_ENV.to_lowercase()
            || lowered == POWERSHELL_INTERNAL_SCRIPT_ENV.to_lowercase()
            || extra_lowered.iter().any(|extra| extra == &lowered)
        {
            continue;
        }

        deduped.insert(lowered, (key.to_owned(), value.to_owned()));
    }

    let mut overrides = Vec::with_capacity(deduped.len() + extra_environment.len() + 2);
    let mut remaining: Vec<(String, String)> = deduped.into_values().collect();
    remaining.sort_by(|left, right| left.0.cmp(&right.0));

    for (key, value) in remaining {
        overrides.push(EnvOverride {
            key,
            value: Some(value),
        });
    }

    // 与解释器查找共用同一套 Windows `Path` / `PATH` 合并口径，确保探测与子进程环境完全一致。
    let (canonical_path_key, merged_existing_path) = merge_windows_path_entries(base_env);

    let updated_path = prepend_to_path_for(
        merged_existing_path.as_deref(),
        commands_dir,
        TargetPlatform::Windows,
    );

    overrides.push(EnvOverride {
        key: canonical_path_key,
        value: Some(updated_path),
    });

    overrides.push(EnvOverride {
        key: TOOLBAR_SESSION_DIR_ENV.to_owned(),
        value: Some(session_dir.to_owned()),
    });

    for (key, value) in extra_environment {
        overrides.push(EnvOverride {
            key: key.clone(),
            value: Some(value.clone()),
        });
    }

    overrides
}

/// 按 Unix 大小写敏感语义前置 `PATH`、注入 `SPOOKY_TOOLBAR_SESSION_DIR` 与附加变量并清理 `SPOOKY_CALLBACK_MODE`。
fn prepare_unix_environment(
    base_env: &HashMap<String, String>,
    commands_dir: &str,
    session_dir: &str,
    extra_environment: &[(String, String)],
) -> Vec<EnvOverride> {
    let mut existing_path: Option<&str> = None;
    let mut overrides = Vec::with_capacity(base_env.len() + extra_environment.len() + 2);

    for (key, value) in base_env {
        if key == "PATH" {
            existing_path = Some(value.as_str());
            continue;
        }

        if key == TOOLBAR_SESSION_DIR_ENV
            || key == "SPOOKY_CALLBACK_MODE"
            || key == CMD_INTERNAL_QUOTE_ENV
            || key == CMD_INTERNAL_SCRIPT_ENV
            || key == POWERSHELL_INTERNAL_SCRIPT_ENV
            || extra_environment
                .iter()
                .any(|(extra_key, _)| key == extra_key)
        {
            continue;
        }

        overrides.push(EnvOverride {
            key: key.clone(),
            value: Some(value.clone()),
        });
    }

    let updated_path = prepend_to_path_for(existing_path, commands_dir, TargetPlatform::Unix);

    overrides.push(EnvOverride {
        key: "PATH".to_owned(),
        value: Some(updated_path),
    });

    overrides.push(EnvOverride {
        key: TOOLBAR_SESSION_DIR_ENV.to_owned(),
        value: Some(session_dir.to_owned()),
    });

    for (key, value) in extra_environment {
        overrides.push(EnvOverride {
            key: key.clone(),
            value: Some(value.clone()),
        });
    }

    overrides
}

/// 写入无扩展名的 MSYS2 POSIX 包装脚本 `bin/spooky`（Unix 下赋予 `0o755` 执行位，Windows 下核验非重解析点）。
fn write_wrapper_script(path: &Path, contents: &[u8]) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.mode(0o755);
    }

    let mut file = options
        .open(path)
        .map_err(|err| format!("failed to create spooky wrapper script: {err}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        file.set_permissions(fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("failed to set spooky wrapper script permissions: {err}"))?;
    }

    file.write_all(contents)
        .and_then(|()| file.flush())
        .map_err(|err| format!("failed to write spooky wrapper script: {err}"))?;

    #[cfg(windows)]
    verify_windows_non_reparse_file(path)?;

    Ok(())
}

/// 判断路径文件名是否以 `.exe` 结尾（ASCII 大小写不敏感）。
fn has_exe_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

/// 清理私有临时会话目录：在 Windows 上对杀毒软件或刚退出子进程引发的瞬时占用（`32` / `33` / `5`）做短暂退避重试。
fn remove_session_dir_with_retry(path: &Path) {
    #[cfg(windows)]
    {
        let _ = remove_dir_retrying_windows_in_use_with(
            || spooky_core::files::retry_transient_windows_io(|| fs::remove_dir_all(path)),
            |delay_ms| std::thread::sleep(std::time::Duration::from_millis(delay_ms)),
        );
    }

    #[cfg(not(windows))]
    {
        let _ = fs::remove_dir_all(path);
    }
}

/// 使用可注入退避回调重试 Windows 瞬时文件占用（`32` / `33` / `5`）导致的目录删除失败。
#[cfg(any(windows, test))]
fn remove_dir_retrying_windows_in_use_with<F, S>(
    mut op: F,
    mut on_backoff: S,
) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
    S: FnMut(u64),
{
    let mut attempt = 0usize;

    loop {
        match op() {
            Ok(()) => return Ok(()),

            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),

            Err(error)
                if is_file_in_use_error(&error) && attempt < WINDOWS_IO_RETRY_BACKOFF_MS.len() =>
            {
                on_backoff(WINDOWS_IO_RETRY_BACKOFF_MS[attempt]);
                attempt += 1;
            }

            Err(error) => return Err(error),
        }
    }
}

/// 发射隐私安全的脚本执行器错误日志，不含任何脚本内容、输出或路径。
fn emit_runner_error(message: &str, kind: &str) {
    let fields = [DiagnosticEntry {
        label: "类别".to_owned(),
        value: DiagnosticField::Public(kind.to_owned()),
    }];

    emit_diagnostic(
        DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        message,
        &fields,
    );
}

/// 发射隐私安全的脚本执行器信息日志。
fn emit_runner_info(message: &str, status: &str) {
    let fields = [DiagnosticEntry {
        label: "状态".to_owned(),
        value: DiagnosticField::Public(status.to_owned()),
    }];

    emit_diagnostic(DIAGNOSTIC_CATEGORY, DiagnosticLevel::Info, message, &fields);
}
