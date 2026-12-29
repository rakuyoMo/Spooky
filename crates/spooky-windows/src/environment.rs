//! Windows 宿主机 Git 程序、OpenSSH Agent 命名管道、Gpg4win 与网络可达性探测适配器。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use spooky_core::engine::wire::windows_path_equivalence_key;
use spooky_core::platform::{
    DiscoveredGitProgram, HostEnvironmentPort, NetworkMonitorPort, PlatformFuture,
};
use spooky_core::process::{
    DEFAULT_CANCELLATION_GRACE_MS, DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, EnvOverride,
    LocalProcessRequest, OutputMode, ProcessEnvironment, ProcessFailureKind, ProcessStdin,
    ProcessTerminationStatus, execute_local_process,
};
use spooky_core::repository::{ProbedGitProgram, probe_git_program};
use spooky_core::runtime::CancelToken;

/// Windows 系统内置 OpenSSH Agent 默认命名管道路径。
pub const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// Windows `INetworkListManager::GetConnectivity` 中表示存在可用网络连接的位标志掩码。
///
/// 包含 IPv4 / IPv6 公网、局域网与子网连通位，避免仅在企业内网或 VPN 环境下误判为离线。
const NLM_CONNECTED_MASK: i32 = 0x0010 | 0x0020 | 0x0040 | 0x0100 | 0x0200 | 0x0400;

/// 后台网络连通性轮询的默认刷新间隔。
const NETWORK_MONITOR_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// 用于无文件系统与无环境变量依赖测试的 Windows 宿主机环境目录快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowsEnvironmentSnapshot {
    /// 注册表 `Software\GitForWindows` 读出的 `InstallPath` 列表（按优先序排列）。
    pub git_registry_install_paths: Vec<String>,

    /// `%ProgramFiles%` 目录。
    pub program_files: Option<String>,

    /// `%ProgramFiles(x86)%` 目录。
    pub program_files_x86: Option<String>,

    /// `%LOCALAPPDATA%` 目录。
    pub local_app_data: Option<String>,

    /// `%USERPROFILE%` 目录。
    pub user_profile: Option<String>,

    /// `%SystemRoot%` 目录。
    pub system_root: Option<String>,

    /// 进程 `PATH` 环境变量原文。
    pub path_env: Option<String>,
}

impl WindowsEnvironmentSnapshot {
    /// 从当前宿主机进程环境与 Windows 注册表采集环境快照。
    pub fn from_current_host() -> Self {
        #[cfg(windows)]
        let git_registry_install_paths = read_git_for_windows_install_paths();

        #[cfg(not(windows))]
        let git_registry_install_paths = Vec::new();

        Self {
            git_registry_install_paths,
            program_files: read_process_env_case_insensitive("ProgramFiles"),
            program_files_x86: read_process_env_case_insensitive("ProgramFiles(x86)"),
            local_app_data: read_process_env_case_insensitive("LOCALAPPDATA"),
            user_profile: read_process_env_case_insensitive("USERPROFILE"),
            system_root: read_process_env_case_insensitive("SystemRoot"),
            path_env: read_process_env_case_insensitive("PATH"),
        }
    }
}

/// 候选 Git 程序收集结果，包含去重后的优先序路径列表、系统候选集合及默认系统 Git 的规范化键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedGitCandidates {
    /// 按优先级排列且已大小写不敏感、斜杠归一去重的候选 `git.exe` 路径。
    pub paths: Vec<String>,

    /// 归属系统安装来源（注册表、标准安装目录与 `PATH`，不含 `additional_paths`）的规范化路径键集合。
    pub system_keys: HashSet<String>,

    /// 用于标识默认系统 Git 的规范化路径键（优先首个 `PATH` 解析项，否则回退首个实际存在的标准安装项）。
    pub default_system_key: Option<String>,
}

/// Windows 宿主机命令行工具、OpenSSH Agent 与签名密钥查找适配器。
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsHostEnvironment;

impl WindowsHostEnvironment {
    /// 创建 Windows 宿主机环境探测适配器实例。
    pub const fn new() -> Self {
        Self
    }
}

impl HostEnvironmentPort for WindowsHostEnvironment {
    fn discover_git_programs<'a>(
        &'a self,
        additional_paths: &'a [String],
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Vec<DiscoveredGitProgram>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Vec::new();
            }

            let snapshot = WindowsEnvironmentSnapshot::from_current_host();
            let collected = collect_git_candidates(&snapshot, additional_paths, |candidate| {
                Path::new(candidate).is_file()
            });

            if collected.paths.is_empty() {
                return Vec::new();
            }

            let mut join_set = tokio::task::JoinSet::new();

            // 并发探测所有候选路径的版本号，避免逐个启动 `git.exe --version` 累加耗时。
            for (index, path) in collected.paths.iter().cloned().enumerate() {
                let probe_cancel = cancel.clone();

                join_set.spawn(async move {
                    let probed = probe_git_program(&path, probe_cancel).await;
                    (index, path, probed)
                });
            }

            let mut probed_entries: Vec<(usize, String, ProbedGitProgram)> = Vec::new();

            while let Some(joined) = join_set.join_next().await {
                let Ok((index, path, Some(probed))) = joined else {
                    continue;
                };

                probed_entries.push((index, path, probed));
            }

            finalize_discovered_git_programs(probed_entries, &collected)
        })
    }

    fn resolve_ssh_agent_endpoint(
        &self,
        custom_variables: &HashMap<String, String>,
        inherited_environment: &HashMap<String, String>,
    ) -> Option<String> {
        resolve_ssh_agent_endpoint_with_probe(
            custom_variables,
            inherited_environment,
            default_openssh_agent_pipe_exists,
        )
    }

    fn is_ssh_agent_running<'a>(
        &'a self,
        endpoint: Option<&'a str>,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, bool> {
        Box::pin(async move {
            let Some(socket) = endpoint.filter(|value| !value.is_empty()) else {
                return false;
            };

            if cancel.is_cancelled() || !ssh_agent_endpoint_exists(socket) {
                return false;
            }

            let request = LocalProcessRequest {
                executable: self.ssh_add_executable(),
                arguments: vec!["-l".to_owned()],
                working_directory: None,
                environment: ProcessEnvironment {
                    inherit_current: true,
                    overrides: vec![EnvOverride {
                        key: "SSH_AUTH_SOCK".to_owned(),
                        value: Some(socket.to_owned()),
                    }],
                },
                stdin: ProcessStdin::None,
                output_mode: OutputMode::Buffered,
                stdout_limit: DEFAULT_STDOUT_LIMIT,
                stderr_limit: DEFAULT_STDERR_LIMIT,
                cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
            };

            let result = execute_local_process(request, cancel, None).await;

            // `ssh-add -l` 返回 0 表示存在已加载密钥，返回 1 表示 agent 在线但当前无密钥；2 或启动失败视为未运行。
            !result.is_cancelled
                && result.failure_kind == ProcessFailureKind::None
                && matches!(
                    result.termination,
                    Some(ProcessTerminationStatus::Exited(0 | 1))
                )
        })
    }

    fn gpg_search_paths(&self, inherited_path: Option<&str>) -> Vec<String> {
        let snapshot = WindowsEnvironmentSnapshot::from_current_host();
        let effective_path = inherited_path
            .map(str::to_owned)
            .or(snapshot.path_env.clone());

        collect_gpg_search_paths(
            effective_path.as_deref(),
            snapshot.program_files.as_deref(),
            snapshot.program_files_x86.as_deref(),
            snapshot.local_app_data.as_deref(),
            snapshot.user_profile.as_deref(),
        )
    }

    fn ssh_add_executable(&self) -> String {
        let system_root = read_process_env_case_insensitive("SystemRoot");

        resolve_ssh_add_executable(system_root.as_deref(), |candidate| {
            Path::new(candidate).is_file()
        })
    }
}

/// 后台网络连通性监视线程的控制句柄与停止同步信号。
struct NetworkMonitorWorker {
    /// 停止状态与条件变量；置为 `true` 后唤醒后台线程立即退出。
    stop_signal: Arc<(Mutex<bool>, Condvar)>,

    /// 后台轮询线程句柄，用于 `stop()` 与 `Drop` 时干净回收。
    join_handle: Option<std::thread::JoinHandle<()>>,
}

/// Windows 网络连通性监视器，由受控后台线程定期刷新缓存状态，确保 `is_satisfied` 始终无阻塞返回。
pub struct WindowsNetworkMonitor {
    /// 记录监视器是否处于已启动状态（幂等控制位）。
    started: AtomicBool,

    /// 缓存的网络可达性结果（初始为 `true`，由后台轮询线程异步更新）。
    satisfied: Arc<AtomicBool>,

    /// 受互斥锁保护的后台刷新线程状态。
    worker: Mutex<Option<NetworkMonitorWorker>>,

    /// 后台轮询探针；Windows 宿主机使用 COM `INetworkListManager` 查询。
    probe: Option<Arc<dyn Fn() -> bool + Send + Sync>>,

    /// 后台轮询周期。
    poll_interval: Duration,
}

impl WindowsNetworkMonitor {
    /// 创建 Windows 网络连通性监视器实例。
    pub fn new() -> Self {
        #[cfg(windows)]
        let probe: Option<Arc<dyn Fn() -> bool + Send + Sync>> =
            Some(Arc::new(query_windows_network_connectivity));

        #[cfg(not(windows))]
        let probe: Option<Arc<dyn Fn() -> bool + Send + Sync>> = None;

        Self {
            started: AtomicBool::new(false),
            satisfied: Arc::new(AtomicBool::new(true)),
            worker: Mutex::new(None),
            probe,
            poll_interval: NETWORK_MONITOR_POLL_INTERVAL,
        }
    }

    /// 返回监视器当前是否处于已启动状态。
    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    /// 使用注入探针与轮询周期创建监视器实例，供跨平台确定性单元测试使用。
    #[cfg(test)]
    fn with_probe(probe: Arc<dyn Fn() -> bool + Send + Sync>, poll_interval: Duration) -> Self {
        Self {
            started: AtomicBool::new(false),
            satisfied: Arc::new(AtomicBool::new(true)),
            worker: Mutex::new(None),
            probe: Some(probe),
            poll_interval,
        }
    }
}

impl Default for WindowsNetworkMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WindowsNetworkMonitor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WindowsNetworkMonitor")
            .field("started", &self.started.load(Ordering::Acquire))
            .field("satisfied", &self.satisfied.load(Ordering::Acquire))
            .field("poll_interval", &self.poll_interval)
            .finish()
    }
}

impl Drop for WindowsNetworkMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

impl NetworkMonitorPort for WindowsNetworkMonitor {
    fn start(&self) {
        let mut guard = self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if self.started.load(Ordering::Acquire) {
            return;
        }

        if let Some(probe) = self.probe.as_ref().map(Arc::clone) {
            let stop_signal = Arc::new((Mutex::new(false), Condvar::new()));
            let worker_signal = Arc::clone(&stop_signal);
            let satisfied = Arc::clone(&self.satisfied);
            let poll_interval = self.poll_interval;

            let spawn_result = std::thread::Builder::new()
                .name("spooky-win-netmon".to_owned())
                .spawn(move || {
                    run_network_monitor_loop(probe, satisfied, worker_signal, poll_interval);
                });

            match spawn_result {
                Ok(join_handle) => {
                    *guard = Some(NetworkMonitorWorker {
                        stop_signal,
                        join_handle: Some(join_handle),
                    });
                }

                Err(error) => {
                    tracing::warn!(
                        target: "spooky.windows.environment",
                        %error,
                        "启动后台网络监视线程失败，保持默认放行缓存值"
                    );
                }
            }
        }

        self.started.store(true, Ordering::Release);
    }

    fn stop(&self) {
        let mut guard = self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        self.started.store(false, Ordering::Release);

        if let Some(mut worker) = guard.take() {
            let (lock, condvar) = &*worker.stop_signal;

            {
                let mut stopped = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                *stopped = true;
                condvar.notify_all();
            }

            if let Some(handle) = worker.join_handle.take()
                && handle.thread().id() != std::thread::current().id()
            {
                let _ = handle.join();
            }
        }
    }

    fn is_satisfied(&self) -> bool {
        self.satisfied.load(Ordering::Acquire)
    }
}

/// 汇总并去重 Windows 下全部候选 `git.exe` 路径，保持注册表 → 常见安装目录 → `PATH` → 附加路径的优先顺序。
pub fn collect_git_candidates<F>(
    snapshot: &WindowsEnvironmentSnapshot,
    additional_paths: &[String],
    mut path_exists: F,
) -> CollectedGitCandidates
where
    F: FnMut(&str) -> bool,
{
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut system_keys = HashSet::new();
    let mut first_standard_key: Option<String> = None;

    // 1. 注册表 `HKLM` / `HKCU` 下 `Software\GitForWindows\InstallPath` 对应入口。
    for install_path in &snapshot.git_registry_install_paths {
        let trimmed = strip_wrapping_quotes(install_path.trim());

        if !is_absolute_host_path(trimmed) {
            continue;
        }

        for suffix in [r"cmd\git.exe", r"bin\git.exe"] {
            let candidate = join_windows_path(trimmed, suffix);
            push_unique_candidate(
                &mut paths,
                &mut seen,
                &mut system_keys,
                &mut first_standard_key,
                candidate,
                &mut path_exists,
            );
        }
    }

    // 2. `%ProgramFiles%\Git\cmd\git.exe`。
    if let Some(dir) = absolute_dir_entry(snapshot.program_files.as_deref()) {
        let candidate = join_windows_path(dir, r"Git\cmd\git.exe");
        push_unique_candidate(
            &mut paths,
            &mut seen,
            &mut system_keys,
            &mut first_standard_key,
            candidate,
            &mut path_exists,
        );
    }

    // 3. `%ProgramFiles(x86)%\Git\cmd\git.exe`。
    if let Some(dir) = absolute_dir_entry(snapshot.program_files_x86.as_deref()) {
        let candidate = join_windows_path(dir, r"Git\cmd\git.exe");
        push_unique_candidate(
            &mut paths,
            &mut seen,
            &mut system_keys,
            &mut first_standard_key,
            candidate,
            &mut path_exists,
        );
    }

    // 4. `%LOCALAPPDATA%\Programs\Git\cmd\git.exe`。
    if let Some(dir) = absolute_dir_entry(snapshot.local_app_data.as_deref()) {
        let candidate = join_windows_path(dir, r"Programs\Git\cmd\git.exe");
        push_unique_candidate(
            &mut paths,
            &mut seen,
            &mut system_keys,
            &mut first_standard_key,
            candidate,
            &mut path_exists,
        );
    }

    // 5. `%USERPROFILE%\scoop\apps\git\current\cmd\git.exe`。
    if let Some(dir) = absolute_dir_entry(snapshot.user_profile.as_deref()) {
        let candidate = join_windows_path(dir, r"scoop\apps\git\current\cmd\git.exe");
        push_unique_candidate(
            &mut paths,
            &mut seen,
            &mut system_keys,
            &mut first_standard_key,
            candidate,
            &mut path_exists,
        );
    }

    // 6. 系统 `PATH` 中实际存在的 `git.exe`。
    let path_hits = resolve_in_path_list("git.exe", snapshot.path_env.as_deref(), &mut path_exists);
    let mut first_path_key: Option<String> = None;

    for candidate in path_hits {
        let key = normalize_windows_dedup_key(&candidate);
        system_keys.insert(key.clone());

        if first_path_key.is_none() {
            first_path_key = Some(key.clone());
        }

        if seen.insert(key) {
            paths.push(candidate);
        }
    }

    // 7. 用户或上层额外传入的候选路径（仅接受绝对路径，不归入系统默认候选集）。
    for raw in additional_paths {
        let trimmed = strip_wrapping_quotes(raw.trim());

        if !is_absolute_host_path(trimmed) {
            continue;
        }

        let key = normalize_windows_dedup_key(trimmed);

        if seen.insert(key) {
            paths.push(trimmed.to_owned());
        }
    }

    let default_system_key = first_path_key.or(first_standard_key);

    CollectedGitCandidates {
        paths,
        system_keys,
        default_system_key,
    }
}

/// 按版本门槛过滤探测结果、恢复候选优先序，并在无默认系统 Git 命中时将首个有效系统候选回退标为默认。
pub fn finalize_discovered_git_programs(
    probed_entries: Vec<(usize, String, ProbedGitProgram)>,
    collected: &CollectedGitCandidates,
) -> Vec<DiscoveredGitProgram> {
    let mut discovered: Vec<(usize, DiscoveredGitProgram)> = Vec::new();

    for (index, path, probed) in probed_entries {
        let normalized_key = normalize_windows_dedup_key(&path);
        let is_default_system = collected
            .default_system_key
            .as_deref()
            .is_some_and(|key| key == normalized_key);

        let program = DiscoveredGitProgram {
            path,
            version_text: Some(probed.version_text),
            version: Some(probed.version),
            is_default_system,
        };

        if program.is_supported() {
            discovered.push((index, program));
        }
    }

    discovered.sort_by_key(|(index, _)| *index);

    let mut programs: Vec<DiscoveredGitProgram> =
        discovered.into_iter().map(|(_, program)| program).collect();

    // 若原先锁定的默认系统候选因版本过旧或探测失败被过滤，则回退将首个通过校验的系统候选标为默认。
    if !programs.iter().any(|program| program.is_default_system)
        && let Some(fallback) = programs.iter_mut().find(|program| {
            let key = normalize_windows_dedup_key(&program.path);
            collected.system_keys.contains(&key)
        })
    {
        fallback.is_default_system = true;
    }

    programs
}

/// 纯函数解析本机 SSH Agent 端点：优先自定义变量、其次继承环境（大小写不敏感），最后回退 OpenSSH 命名管道。
pub fn resolve_ssh_agent_endpoint_with_probe<F>(
    custom_variables: &HashMap<String, String>,
    inherited_environment: &HashMap<String, String>,
    mut pipe_exists: F,
) -> Option<String>
where
    F: FnMut(&str) -> bool,
{
    if let Some(value) = lookup_non_empty_env_case_insensitive(custom_variables, "SSH_AUTH_SOCK") {
        return Some(value);
    }

    if let Some(value) =
        lookup_non_empty_env_case_insensitive(inherited_environment, "SSH_AUTH_SOCK")
    {
        return Some(value);
    }

    if pipe_exists(OPENSSH_AGENT_PIPE) {
        return Some(OPENSSH_AGENT_PIPE.to_owned());
    }

    None
}

/// 组装 Windows 下查找 `gpg.exe` 的候选目录列表（进程 `PATH` 在前，Gpg4win / Git for Windows / Scoop 在后）。
pub fn collect_gpg_search_paths(
    inherited_path: Option<&str>,
    program_files: Option<&str>,
    program_files_x86: Option<&str>,
    local_app_data: Option<&str>,
    user_profile: Option<&str>,
) -> Vec<String> {
    let mut directories = Vec::new();
    let mut seen = HashSet::new();

    if let Some(path_value) = inherited_path {
        for raw_entry in path_value.split(';') {
            let entry = strip_wrapping_quotes(raw_entry.trim());

            if !is_absolute_host_path(entry) {
                continue;
            }

            push_unique_path(&mut directories, &mut seen, entry.to_owned());
        }
    }

    // Gpg4win 默认优先安装在 32 位 Program Files 目录，同时兼容 64 位目录。
    if let Some(dir) = absolute_dir_entry(program_files_x86) {
        push_unique_path(
            &mut directories,
            &mut seen,
            join_windows_path(dir, r"GnuPG\bin"),
        );
    }

    if let Some(dir) = absolute_dir_entry(program_files) {
        push_unique_path(
            &mut directories,
            &mut seen,
            join_windows_path(dir, r"GnuPG\bin"),
        );
    }

    // Git for Windows 内置的 MSYS2 GnuPG 目录。
    if let Some(dir) = absolute_dir_entry(program_files) {
        push_unique_path(
            &mut directories,
            &mut seen,
            join_windows_path(dir, r"Git\usr\bin"),
        );
    }

    if let Some(dir) = absolute_dir_entry(program_files_x86) {
        push_unique_path(
            &mut directories,
            &mut seen,
            join_windows_path(dir, r"Git\usr\bin"),
        );
    }

    if let Some(dir) = absolute_dir_entry(local_app_data) {
        push_unique_path(
            &mut directories,
            &mut seen,
            join_windows_path(dir, r"Programs\Git\usr\bin"),
        );
    }

    // Scoop 管理的 GnuPG / Gpg4win / Git 目录及 shims。
    if let Some(dir) = absolute_dir_entry(user_profile) {
        for relative in [
            r"scoop\apps\gpg\current\bin",
            r"scoop\apps\gpg4win\current\GnuPG\bin",
            r"scoop\apps\git\current\usr\bin",
            r"scoop\shims",
        ] {
            push_unique_path(
                &mut directories,
                &mut seen,
                join_windows_path(dir, relative),
            );
        }
    }

    directories
}

/// 纯函数解析 `ssh-add.exe` 路径：优先 `%SystemRoot%\System32\OpenSSH\ssh-add.exe`，缺失时回退 `"ssh-add.exe"`。
pub fn resolve_ssh_add_executable<F>(system_root: Option<&str>, mut exists: F) -> String
where
    F: FnMut(&str) -> bool,
{
    if let Some(root) = absolute_dir_entry(system_root) {
        let candidate = join_windows_path(root, r"System32\OpenSSH\ssh-add.exe");

        if exists(&candidate) {
            return candidate;
        }
    }

    "ssh-add.exe".to_owned()
}

/// 纯函数根据 `INetworkListManager::GetConnectivity` 位掩码与 `IsConnected` 结果判定网络是否可达。
pub fn is_network_connectivity_satisfied(
    connectivity_bits: Option<i32>,
    is_connected: Option<bool>,
) -> bool {
    if let Some(bits) = connectivity_bits {
        if (bits & NLM_CONNECTED_MASK) != 0 {
            return true;
        }

        // 明确返回非空位标志或断开且 `IsConnected` 也非真时，判定为离线。
        return is_connected.unwrap_or(false);
    }

    // 无法取得位标志时回退 `IsConnected`；两者均不可用时安全放行（返回 `true`），避免误阻塞自动获取。
    is_connected.unwrap_or(true)
}

/// 判断给定路径或目录条目是否为合法的宿主机绝对路径，拦截相对路径以防止工作区目录二进制劫持。
///
/// 接受 Windows 盘符根路径（`C:\...` / `C:/...`）、UNC 路径（`\\server\share...` / `//server/share...`）
/// 与逐字长路径（`\\?\...`）；在非 Windows 宿主机测试环境下兼容单斜杠开头的 POSIX 绝对路径。
/// 拒绝 `.`、`.\...`、`..\...` 以及无根斜杠的盘符相对路径（如 `C:foo`）。
pub(crate) fn is_absolute_host_path(raw: &str) -> bool {
    let path = strip_wrapping_quotes(raw.trim());

    if path.is_empty() || path.contains('\0') {
        return false;
    }

    if is_windows_verbatim_absolute_path(path)
        || is_windows_drive_root_path(path)
        || is_windows_unc_path(path)
    {
        return true;
    }

    #[cfg(not(windows))]
    {
        if path.starts_with('/') && !path.starts_with("//") {
            return true;
        }
    }

    false
}

/// 将 Windows 路径标准化为大小写不敏感、统一反斜杠且去重末尾分隔符的比较键。
pub(crate) fn normalize_windows_dedup_key(path: &str) -> String {
    let trimmed = strip_wrapping_quotes(path.trim()).trim();

    if trimmed.is_empty() {
        return String::new();
    }

    windows_path_equivalence_key(trimmed)
}

/// 使用 Windows 反斜杠拼接基础目录与相对子路径，避免产生重复分隔符。
pub(crate) fn join_windows_path(base: &str, relative: &str) -> String {
    let clean_base = base.trim_end_matches(['\\', '/']);
    let clean_relative = relative.trim_start_matches(['\\', '/']);

    if clean_base.is_empty() {
        return clean_relative.to_owned();
    }

    if clean_relative.is_empty() {
        return clean_base.to_owned();
    }

    format!(r"{clean_base}\{clean_relative}")
}

/// 剥离 Windows `PATH` 条目或注册表命令行首尾多余的双引号。
pub(crate) fn strip_wrapping_quotes(value: &str) -> &str {
    value.trim_matches('"')
}

/// 在以 `;` 分隔的 Windows `PATH` 列表中查找所有实际存在的指定可执行文件。
pub(crate) fn resolve_in_path_list<F>(
    executable: &str,
    path_env: Option<&str>,
    mut exists: F,
) -> Vec<String>
where
    F: FnMut(&str) -> bool,
{
    let Some(path_value) = path_env else {
        return Vec::new();
    };

    let mut matches = Vec::new();
    let mut seen = HashSet::new();

    for raw_dir in path_value.split(';') {
        let directory = strip_wrapping_quotes(raw_dir.trim());

        if !is_absolute_host_path(directory) {
            continue;
        }

        let candidate = join_windows_path(directory, executable);

        if exists(&candidate) {
            let key = normalize_windows_dedup_key(&candidate);

            if seen.insert(key) {
                matches.push(candidate);
            }
        }
    }

    matches
}

/// 展开字符串中形如 `%VAR%` 的 Windows 环境变量引用（未定义的变量保持原样）。
pub fn expand_windows_env_vars_with<F>(input: &str, mut lookup: F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    if !input.contains('%') {
        return input.to_owned();
    }

    let mut output = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(open_index) = rest.find('%') {
        output.push_str(&rest[..open_index]);
        let after_open = &rest[open_index + 1..];

        let Some(close_index) = after_open.find('%') else {
            output.push('%');
            output.push_str(after_open);
            return output;
        };

        let var_name = &after_open[..close_index];

        if !var_name.is_empty()
            && let Some(value) = lookup(var_name)
        {
            output.push_str(&value);
        } else {
            output.push('%');
            output.push_str(var_name);
            output.push('%');
        }

        rest = &after_open[close_index + 1..];
    }

    output.push_str(rest);
    output
}

/// 从当前进程环境变量中大小写不敏感地读取指定变量值。
pub(crate) fn read_process_env_case_insensitive(name: &str) -> Option<String> {
    if let Ok(exact) = std::env::var(name) {
        return Some(exact);
    }

    std::env::vars()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

/// 从哈希表中大小写不敏感地读取非空环境变量值（优先精确匹配键名，其次按字典序稳定选取）。
fn lookup_non_empty_env_case_insensitive(
    map: &HashMap<String, String>,
    target: &str,
) -> Option<String> {
    if let Some(exact) = map.get(target)
        && !exact.is_empty()
    {
        return Some(exact.clone());
    }

    let mut matched: Vec<(&str, &str)> = map
        .iter()
        .filter(|(key, value)| key.eq_ignore_ascii_case(target) && !value.is_empty())
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();

    matched.sort_by_key(|(key, _)| *key);
    matched.first().map(|(_, value)| (*value).to_owned())
}

/// 裁剪首尾空白与双引号，仅在路径为合法绝对路径时返回切片。
fn absolute_dir_entry(raw: Option<&str>) -> Option<&str> {
    raw.map(|value| strip_wrapping_quotes(value.trim()))
        .filter(|value| is_absolute_host_path(value))
}

/// 在后台守护线程中运行网络连通性轮询，首次立即刷新并随后按周期等待或响应停止信号。
fn run_network_monitor_loop(
    probe: Arc<dyn Fn() -> bool + Send + Sync>,
    satisfied: Arc<AtomicBool>,
    stop_signal: Arc<(Mutex<bool>, Condvar)>,
    poll_interval: Duration,
) {
    // Windows 后台线程一次性保持 MTA 初始化，避免轮询周期内反复建拆 COM 套间。
    #[cfg(windows)]
    let _com_guard = ComGuard::initialize(windows::Win32::System::Com::COINIT_MULTITHREADED).ok();

    let (lock, condvar) = &*stop_signal;

    loop {
        {
            let stopped = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

            if *stopped {
                break;
            }
        }

        let online = probe();
        satisfied.store(online, Ordering::Release);

        let stopped = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        if *stopped {
            break;
        }

        let (after_wait, _) = condvar
            .wait_timeout_while(stopped, poll_interval, |is_stopped| !*is_stopped)
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if *after_wait {
            break;
        }
    }
}

/// 判断字符串是否以 Windows 盘符根（如 `C:\` 或 `C:/`）开头。
fn is_windows_drive_root_path(path: &str) -> bool {
    let bytes = path.as_bytes();

    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// 判断 UNC 主体（不含前导双斜杠）是否包含合法的非空服务器名与共享名。
fn is_windows_unc_body(body: &str) -> bool {
    let mut parts = body
        .split(['\\', '/'])
        .filter(|segment| !segment.is_empty());

    let (Some(server), Some(share)) = (parts.next(), parts.next()) else {
        return false;
    };

    !matches!(server, "." | ".." | "?") && !matches!(share, "." | ".." | "?")
}

/// 判断字符串是否为合法的 Windows UNC 路径（`\\server\share...` 或 `//server/share...`）。
fn is_windows_unc_path(path: &str) -> bool {
    let bytes = path.as_bytes();

    if bytes.len() < 5
        || !matches!(bytes[0], b'\\' | b'/')
        || !matches!(bytes[1], b'\\' | b'/')
        || matches!(bytes[2], b'\\' | b'/')
    {
        return false;
    }

    is_windows_unc_body(&path[2..])
}

/// 判断字符串是否为合法的 Windows 逐字长路径（`\\?\C:\...`、`\\?\UNC\server\share...` 或 `\\?\Volume{...}`）。
fn is_windows_verbatim_absolute_path(path: &str) -> bool {
    let bytes = path.as_bytes();

    if bytes.len() < 5
        || !matches!(bytes[0], b'\\' | b'/')
        || !matches!(bytes[1], b'\\' | b'/')
        || bytes[2] != b'?'
        || !matches!(bytes[3], b'\\' | b'/')
    {
        return false;
    }

    let rest = &path[4..];

    if is_windows_drive_root_path(rest) {
        return true;
    }

    if rest.len() >= 4
        && rest[..3].eq_ignore_ascii_case("unc")
        && matches!(rest.as_bytes()[3], b'\\' | b'/')
    {
        return is_windows_unc_body(&rest[4..]);
    }

    if rest.len() >= 9
        && rest[..7].eq_ignore_ascii_case("volume{")
        && let Some(close) = rest[7..].find('}')
    {
        let guid = &rest[7..7 + close];
        let tail = &rest[7 + close + 1..];

        return !guid.is_empty()
            && !guid
                .bytes()
                .any(|byte| matches!(byte, b'/' | b'\\' | b'{' | b'}' | 0))
            && (tail.is_empty() || matches!(tail.as_bytes()[0], b'\\' | b'/'));
    }

    false
}

/// 向候选列表追加唯一路径，且仅对实际存在的标准路径锁定 `first_standard_key`。
fn push_unique_candidate<F>(
    paths: &mut Vec<String>,
    seen: &mut HashSet<String>,
    system_keys: &mut HashSet<String>,
    first_standard_key: &mut Option<String>,
    candidate: String,
    path_exists: &mut F,
) where
    F: FnMut(&str) -> bool,
{
    let key = normalize_windows_dedup_key(&candidate);
    system_keys.insert(key.clone());

    if first_standard_key.is_none() && path_exists(&candidate) {
        *first_standard_key = Some(key.clone());
    }

    if seen.insert(key) {
        paths.push(candidate);
    }
}

/// 向列表追加大小写不敏感去重后的唯一路径。
fn push_unique_path(paths: &mut Vec<String>, seen: &mut HashSet<String>, candidate: String) {
    let key = normalize_windows_dedup_key(&candidate);

    if seen.insert(key) {
        paths.push(candidate);
    }
}

/// 检查 Windows OpenSSH Agent 默认命名管道是否存在。
fn default_openssh_agent_pipe_exists(pipe_path: &str) -> bool {
    ssh_agent_endpoint_exists(pipe_path)
}

/// 校验 SSH Agent 端点（命名管道或 Unix 域套接字文件）当前是否存在。
fn ssh_agent_endpoint_exists(endpoint: &str) -> bool {
    #[cfg(windows)]
    {
        let lowered = endpoint.to_ascii_lowercase();

        if lowered.starts_with(r"\\.\pipe\") || lowered.starts_with("//./pipe/") {
            return named_pipe_exists(endpoint);
        }

        Path::new(endpoint).exists()
    }

    #[cfg(not(windows))]
    {
        Path::new(endpoint).exists()
    }
}

/// 判断 Windows 命名管道是否存在且已有服务端监听，不阻塞等待。
#[cfg(windows)]
fn named_pipe_exists(pipe_path: &str) -> bool {
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT, GetLastError,
    };
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

    // Win32 `NMPWAIT_NOWAIT = 1` 表示立即返回不等待；注意传入 `0` 是 `NMPWAIT_USE_DEFAULT_WAIT`，会阻塞！
    const NMPWAIT_NOWAIT: u32 = 1;

    let Some(wide) = to_wide_null(pipe_path) else {
        return false;
    };

    // 非阻塞探测命名管道实例；返回非零表示已有空闲实例就绪。
    let available = unsafe { WaitNamedPipeW(wide.as_ptr(), NMPWAIT_NOWAIT) };

    if available != 0 {
        return true;
    }

    let last_error = unsafe { GetLastError() };

    // 管道全部实例正忙、等待超时或权限受限时，均说明服务端管道对象确实存在。
    if matches!(
        last_error,
        ERROR_SEM_TIMEOUT | ERROR_PIPE_BUSY | ERROR_ACCESS_DENIED
    ) {
        return true;
    }

    if last_error == ERROR_FILE_NOT_FOUND {
        return false;
    }

    Path::new(pipe_path).exists()
}

/// 将 UTF-8 字符串编码为以 NUL 结尾的 UTF-16LE 缓冲区；若原串含内嵌 NUL 则拒绝返回 `None`。
#[cfg(windows)]
pub(crate) fn to_wide_null(text: &str) -> Option<Vec<u16>> {
    if text.contains('\0') {
        return None;
    }

    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    Some(wide)
}

/// 进程级固定一次 MTA 引用计数（`CoIncrementMTAUsage`），防止短生命周期线程执行 `CoUninitialize`
/// 将进程级 MTA 计数归零并提前卸载 `npmproxy.dll` / `wpnapps.dll`，避免后台线程池回调触发访问违例。
#[cfg(windows)]
pub(crate) fn ensure_process_mta_pinned() {
    use std::sync::OnceLock;

    use windows::Win32::System::Com::CoIncrementMTAUsage;

    static PINNED_MTA_COOKIE: OnceLock<isize> = OnceLock::new();

    let _ = PINNED_MTA_COOKIE.get_or_init(|| {
        // SAFETY: `CoIncrementMTAUsage` 线程安全，返回的 cookie 保留至进程结束而不调用 `CoDecrementMTAUsage`。
        unsafe { CoIncrementMTAUsage() }
            .map(|cookie| cookie.0 as isize)
            .unwrap_or(0)
    });
}

/// 线程局部 COM 初始化 RAII 守卫，妥善处理 `RPC_E_CHANGED_MODE` 并防止跨线程移动。
#[cfg(windows)]
pub(crate) struct ComGuard {
    /// 仅当本次调用实际递增了线程 COM 引用计数时才在析构时调用 `CoUninitialize`。
    should_uninitialize: bool,

    /// 阻止守卫跨线程移动，保证 `CoUninitialize` 与 `CoInitializeEx` 位于同一线程。
    _not_send: std::marker::PhantomData<*mut ()>,
}

#[cfg(windows)]
impl ComGuard {
    /// 以指定线程模型初始化 COM；若当前线程已用其他模型初始化（`RPC_E_CHANGED_MODE`），继续复用且不反初始化。
    pub(crate) fn initialize(
        coinit: windows::Win32::System::Com::COINIT,
    ) -> Result<Self, windows_core::HRESULT> {
        use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
        use windows::Win32::System::Com::CoInitializeEx;

        ensure_process_mta_pinned();

        let hr = unsafe { CoInitializeEx(None, coinit) };

        if hr.is_ok() {
            return Ok(Self {
                should_uninitialize: true,
                _not_send: std::marker::PhantomData,
            });
        }

        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self {
                should_uninitialize: false,
                _not_send: std::marker::PhantomData,
            });
        }

        Err(hr)
    }
}

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninitialize {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

/// RAII 封装 Windows 注册表键句柄，离开作用域时自动调用 `RegCloseKey`。
#[cfg(windows)]
struct RegistryKeyGuard {
    /// 已打开的注册表键句柄。
    handle: windows_sys::Win32::System::Registry::HKEY,
}

#[cfg(windows)]
impl Drop for RegistryKeyGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Registry::RegCloseKey(self.handle);
        }
    }
}

/// 读取指定 Windows 注册表项中的字符串值（支持 `REG_SZ` 与自动环境变量展开的 `REG_EXPAND_SZ`）。
#[cfg(windows)]
pub(crate) fn read_registry_string(
    root: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value_name: Option<&str>,
    extra_flags: u32,
) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegOpenKeyExW, RegQueryValueExW,
    };

    let wide_subkey = to_wide_null(subkey)?;
    let wide_value = match value_name {
        Some(name) => Some(to_wide_null(name)?),
        None => None,
    };

    let mut raw_key: HKEY = std::ptr::null_mut();

    let open_status = unsafe {
        RegOpenKeyExW(
            root,
            wide_subkey.as_ptr(),
            0,
            KEY_READ | extra_flags,
            &raw mut raw_key,
        )
    };

    if open_status != ERROR_SUCCESS || raw_key.is_null() {
        return None;
    }

    let key_guard = RegistryKeyGuard { handle: raw_key };
    let value_ptr = wide_value
        .as_ref()
        .map_or(std::ptr::null(), |buf| buf.as_ptr());

    let mut value_type: u32 = 0;
    let mut byte_len: u32 = 0;

    // 首次查询获取类型与所需字节长度。
    let size_status = unsafe {
        RegQueryValueExW(
            key_guard.handle,
            value_ptr,
            std::ptr::null(),
            &raw mut value_type,
            std::ptr::null_mut(),
            &raw mut byte_len,
        )
    };

    if size_status != ERROR_SUCCESS
        || byte_len == 0
        || (value_type != REG_SZ && value_type != REG_EXPAND_SZ)
    {
        return None;
    }

    let word_len = (byte_len as usize).div_ceil(std::mem::size_of::<u16>());
    let mut buffer = vec![0u16; word_len];
    let mut actual_bytes = u32::try_from(buffer.len() * std::mem::size_of::<u16>()).ok()?;

    let read_status = unsafe {
        RegQueryValueExW(
            key_guard.handle,
            value_ptr,
            std::ptr::null(),
            &raw mut value_type,
            buffer.as_mut_ptr().cast::<u8>(),
            &raw mut actual_bytes,
        )
    };

    if read_status != ERROR_SUCCESS || (value_type != REG_SZ && value_type != REG_EXPAND_SZ) {
        return None;
    }

    let valid_words = (actual_bytes as usize) / std::mem::size_of::<u16>();
    let slice = &buffer[..valid_words.min(buffer.len())];
    let nul_pos = slice
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(slice.len());
    let decoded = String::from_utf16_lossy(&slice[..nul_pos]);

    if decoded.is_empty() {
        return None;
    }

    if value_type == REG_EXPAND_SZ {
        return Some(expand_windows_env_vars_with(
            &decoded,
            read_process_env_case_insensitive,
        ));
    }

    Some(decoded)
}

/// 从 `HKLM`（64 位与 32 位视图）和 `HKCU` 的 `Software\GitForWindows` 读取全部 `InstallPath`。
#[cfg(windows)]
pub(crate) fn read_git_for_windows_install_paths() -> Vec<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };

    let probes = [
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, 0),
    ];

    let mut results = Vec::new();
    let mut seen = HashSet::new();

    for (root, view_flag) in probes {
        if let Some(path) = read_registry_string(
            root,
            r"Software\GitForWindows",
            Some("InstallPath"),
            view_flag,
        ) && is_absolute_host_path(&path)
        {
            push_unique_path(&mut results, &mut seen, path);
        }
    }

    results
}

/// 从 Windows 注册表 `App Paths` 查询指定可执行文件名的已登记绝对路径（优先当前用户，再查本机 64 / 32 位视图）。
#[cfg(windows)]
pub(crate) fn read_app_path_registry(executable_name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };

    let subkey = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{executable_name}");

    let probes = [
        (HKEY_CURRENT_USER, 0),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
    ];

    for (root, view_flag) in probes {
        if let Some(raw) = read_registry_string(root, &subkey, None, view_flag) {
            let trimmed = strip_wrapping_quotes(raw.trim());

            if is_absolute_host_path(trimmed) {
                return Some(trimmed.to_owned());
            }
        }
    }

    None
}

/// 通过 COM `INetworkListManager` 查询当前 Windows 宿主机是否具备可用网络连接；COM 不可用时安全返回 `true`。
#[cfg(windows)]
fn query_windows_network_connectivity() -> bool {
    use windows::Win32::Networking::NetworkListManager::{INetworkListManager, NetworkListManager};
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance};

    let _com_guard = match ComGuard::initialize(COINIT_MULTITHREADED) {
        Ok(guard) => guard,

        Err(hr) => {
            tracing::warn!(
                target: "spooky.windows.environment",
                hresult = hr.0,
                "初始化 COM 查询网络连通性失败，默认放行自动获取"
            );

            return true;
        }
    };

    let manager: INetworkListManager =
        match unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL) } {
            Ok(instance) => instance,

            Err(error) => {
                tracing::warn!(
                    target: "spooky.windows.environment",
                    code = error.code().0,
                    "创建 INetworkListManager 失败，默认放行自动获取"
                );

                return true;
            }
        };

    let connectivity_bits = unsafe { manager.GetConnectivity() }
        .ok()
        .map(|value| value.0);
    let is_connected = unsafe { manager.IsConnected() }
        .ok()
        .map(|variant| variant.as_bool());

    is_network_connectivity_satisfied(connectivity_bits, is_connected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_windows_dedup_key_handles_case_slashes_quotes_and_unc() {
        assert_eq!(
            normalize_windows_dedup_key(r#""C:/Program Files//Git/cmd/git.exe""#),
            r"c:\program files\git\cmd\git.exe"
        );
        assert_eq!(
            normalize_windows_dedup_key(r"c:\program files\git\cmd\git.exe"),
            r"c:\program files\git\cmd\git.exe"
        );
        assert_eq!(
            normalize_windows_dedup_key(r"C:\Program Files\Git\cmd\"),
            r"c:\program files\git\cmd"
        );
        assert_eq!(normalize_windows_dedup_key(r"C:\"), r"c:\");
        assert_eq!(
            normalize_windows_dedup_key(r"\\Server\Share\Tools\"),
            r"\\server\share\tools"
        );
    }

    #[test]
    fn normalize_windows_dedup_key_delegates_to_core_equivalence_key() {
        assert_eq!(normalize_windows_dedup_key(""), "");
        assert_eq!(normalize_windows_dedup_key(r#""   ""#), "");

        assert_eq!(
            normalize_windows_dedup_key(r"\\?\C:\Program Files\Git\bin\..\cmd\git.exe"),
            r"c:\program files\git\cmd\git.exe"
        );
        assert_eq!(
            normalize_windows_dedup_key(r"//?/unc/Server/Share/Tools/"),
            r"\\server\share\tools"
        );
        assert_eq!(
            normalize_windows_dedup_key(
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Git\cmd\"
            ),
            r"\\?\volume{12345678-1234-1234-1234-123456789abc}\git\cmd"
        );
    }

    #[test]
    fn relative_paths_are_rejected_across_git_and_gpg_discovery() {
        let snapshot = WindowsEnvironmentSnapshot {
            git_registry_install_paths: vec![
                r".".to_owned(),
                r".\evil-git".to_owned(),
                r"..\evil-git".to_owned(),
                r"C:drive-relative-git".to_owned(),
                r"C:\Program Files\Git".to_owned(),
            ],
            program_files: Some(r"C:\Program Files".to_owned()),
            program_files_x86: Some(r"..\relative-x86".to_owned()),
            local_app_data: Some(r"C:relative-local".to_owned()),
            user_profile: Some(r".\relative-profile".to_owned()),
            system_root: Some(r"C:\Windows".to_owned()),
            path_env: Some(
                r".;.\bin;..\parent;C:rel;relative\dir;C:\ValidPath\cmd;\\Server\Share\Git"
                    .to_owned(),
            ),
        };

        let additional = vec![
            r".".to_owned(),
            r".\git.exe".to_owned(),
            r"..\git.exe".to_owned(),
            r"C:git.exe".to_owned(),
            r"git.exe".to_owned(),
            r"D:\Trusted\git.exe".to_owned(),
        ];

        let collected = collect_git_candidates(&snapshot, &additional, |_| true);

        assert_eq!(
            collected.paths,
            vec![
                r"C:\Program Files\Git\cmd\git.exe".to_owned(),
                r"C:\Program Files\Git\bin\git.exe".to_owned(),
                r"C:\ValidPath\cmd\git.exe".to_owned(),
                r"\\Server\Share\Git\git.exe".to_owned(),
                r"D:\Trusted\git.exe".to_owned(),
            ]
        );

        let gpg_paths = collect_gpg_search_paths(
            Some(r".;.\tools;..\evil;C:rel;C:\GnuPG\bin;\\Server\Share\Gpg"),
            Some(r"C:\Program Files"),
            Some(r".\x86"),
            Some(r"C:local"),
            Some(r"..\user"),
        );

        assert_eq!(
            gpg_paths,
            vec![
                r"C:\GnuPG\bin".to_owned(),
                r"\\Server\Share\Gpg".to_owned(),
                r"C:\Program Files\GnuPG\bin".to_owned(),
                r"C:\Program Files\Git\usr\bin".to_owned(),
            ]
        );
    }

    #[test]
    fn collect_git_candidates_preserves_priority_and_deduplicates_case_insensitively() {
        let snapshot = WindowsEnvironmentSnapshot {
            git_registry_install_paths: vec![r"C:\Program Files\Git".to_owned()],
            program_files: Some(r"C:\Program Files".to_owned()),
            program_files_x86: Some(r"C:\Program Files (x86)".to_owned()),
            local_app_data: Some(r"C:\Users\Alice\AppData\Local".to_owned()),
            user_profile: Some(r"C:\Users\Alice".to_owned()),
            system_root: Some(r"C:\Windows".to_owned()),
            path_env: Some(
                r#""c:\program files\git\cmd\";D:\CustomGit\bin;C:\Windows\System32"#.to_owned(),
            ),
        };

        let existing_in_path = [
            r"c:\program files\git\cmd\git.exe",
            r"D:\CustomGit\bin\git.exe",
        ];

        let additional = vec![
            r"C:/Program Files/Git/bin/git.exe".to_owned(),
            r"E:\PortableGit\cmd\git.exe".to_owned(),
        ];

        let collected = collect_git_candidates(&snapshot, &additional, |candidate| {
            existing_in_path
                .iter()
                .any(|item| item.eq_ignore_ascii_case(candidate))
        });

        assert_eq!(
            collected.paths,
            vec![
                r"C:\Program Files\Git\cmd\git.exe".to_owned(),
                r"C:\Program Files\Git\bin\git.exe".to_owned(),
                r"C:\Program Files (x86)\Git\cmd\git.exe".to_owned(),
                r"C:\Users\Alice\AppData\Local\Programs\Git\cmd\git.exe".to_owned(),
                r"C:\Users\Alice\scoop\apps\git\current\cmd\git.exe".to_owned(),
                r"D:\CustomGit\bin\git.exe".to_owned(),
                r"E:\PortableGit\cmd\git.exe".to_owned(),
            ]
        );

        // `PATH` 中最先命中的 `git.exe` 作为默认系统入口键。
        assert_eq!(
            collected.default_system_key.as_deref(),
            Some(r"c:\program files\git\cmd\git.exe")
        );
    }

    #[test]
    fn collect_git_candidates_locks_default_only_to_existing_standard_and_falls_back_after_filter()
    {
        use spooky_core::repository::GitVersion;

        let snapshot = WindowsEnvironmentSnapshot {
            git_registry_install_paths: Vec::new(),
            program_files: Some(r"C:\Program Files".to_owned()),
            program_files_x86: Some(r"C:\Program Files (x86)".to_owned()),
            local_app_data: Some(r"C:\Users\Alice\AppData\Local".to_owned()),
            user_profile: Some(r"C:\Users\Alice".to_owned()),
            system_root: Some(r"C:\Windows".to_owned()),
            path_env: None,
        };

        // `Program Files` 下的标准路径不存在，仅 `%LOCALAPPDATA%` 下的标准安装存在时，应锁定到实际存在的项。
        let only_local_app_data = r"C:\Users\Alice\AppData\Local\Programs\Git\cmd\git.exe";
        let collected = collect_git_candidates(&snapshot, &[], |candidate| {
            candidate.eq_ignore_ascii_case(only_local_app_data)
        });
        assert_eq!(
            collected.default_system_key.as_deref(),
            Some(r"c:\users\alice\appdata\local\programs\git\cmd\git.exe")
        );

        // 当原先锁定的默认候选版本过旧被过滤时，应将剩余首个有效系统候选回退标为默认系统 Git。
        let with_old_path = WindowsEnvironmentSnapshot {
            path_env: Some(r"D:\OldGit\cmd".to_owned()),
            ..snapshot.clone()
        };
        let existing = [r"D:\OldGit\cmd\git.exe", only_local_app_data];
        let collected_with_old = collect_git_candidates(
            &with_old_path,
            &[r"E:\Custom\git.exe".to_owned()],
            |candidate| {
                existing
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(candidate))
            },
        );
        assert_eq!(
            collected_with_old.default_system_key.as_deref(),
            Some(r"d:\oldgit\cmd\git.exe")
        );

        let local_idx = collected_with_old
            .paths
            .iter()
            .position(|p| p.eq_ignore_ascii_case(only_local_app_data))
            .expect("local app data git index");
        let old_idx = collected_with_old
            .paths
            .iter()
            .position(|p| p.eq_ignore_ascii_case(r"D:\OldGit\cmd\git.exe"))
            .expect("old git index");
        let extra_idx = collected_with_old
            .paths
            .iter()
            .position(|p| p.eq_ignore_ascii_case(r"E:\Custom\git.exe"))
            .expect("extra git index");

        let finalized = finalize_discovered_git_programs(
            vec![
                (
                    old_idx,
                    r"D:\OldGit\cmd\git.exe".to_owned(),
                    ProbedGitProgram {
                        version: GitVersion {
                            major: 2,
                            minor: 35,
                            patch: 0,
                        },
                        version_text: "2.35.0.windows.1".to_owned(),
                    },
                ),
                (
                    local_idx,
                    only_local_app_data.to_owned(),
                    ProbedGitProgram {
                        version: GitVersion {
                            major: 2,
                            minor: 47,
                            patch: 1,
                        },
                        version_text: "2.47.1.windows.1".to_owned(),
                    },
                ),
                (
                    extra_idx,
                    r"E:\Custom\git.exe".to_owned(),
                    ProbedGitProgram {
                        version: GitVersion {
                            major: 2,
                            minor: 48,
                            patch: 0,
                        },
                        version_text: "2.48.0.windows.1".to_owned(),
                    },
                ),
            ],
            &collected_with_old,
        );

        assert_eq!(finalized.len(), 2);
        assert_eq!(finalized[0].path, only_local_app_data);
        assert!(finalized[0].is_default_system);
        assert_eq!(finalized[1].path, r"E:\Custom\git.exe");
        assert!(!finalized[1].is_default_system);
    }

    #[test]
    fn resolve_ssh_agent_endpoint_respects_priority_case_insensitivity_and_pipe_fallback() {
        let mut custom = HashMap::new();
        let mut inherited = HashMap::new();
        inherited.insert(
            "ssh_auth_sock".to_owned(),
            r"\\.\pipe\custom-inherited".to_owned(),
        );

        // 未配置自定义变量时读取大小写不敏感的继承环境。
        assert_eq!(
            resolve_ssh_agent_endpoint_with_probe(&custom, &inherited, |_| true),
            Some(r"\\.\pipe\custom-inherited".to_owned())
        );

        // 自定义变量优先级高于继承环境。
        custom.insert(
            "SSH_AUTH_SOCK".to_owned(),
            r"\\.\pipe\custom-override".to_owned(),
        );
        assert_eq!(
            resolve_ssh_agent_endpoint_with_probe(&custom, &inherited, |_| true),
            Some(r"\\.\pipe\custom-override".to_owned())
        );

        // 空值视为未设置，依次向后回退至默认 OpenSSH 命名管道。
        custom.insert("SSH_AUTH_SOCK".to_owned(), String::new());
        inherited.insert("ssh_auth_sock".to_owned(), String::new());

        assert_eq!(
            resolve_ssh_agent_endpoint_with_probe(&custom, &inherited, |pipe| {
                pipe == OPENSSH_AGENT_PIPE
            }),
            Some(OPENSSH_AGENT_PIPE.to_owned())
        );

        // 命名管道也不存在时返回 `None`。
        assert_eq!(
            resolve_ssh_agent_endpoint_with_probe(&custom, &inherited, |_| false),
            None
        );
    }

    #[test]
    fn collect_gpg_search_paths_appends_well_known_windows_locations_without_duplicates() {
        let paths = collect_gpg_search_paths(
            Some(r#""C:\Custom\bin";C:\Program Files (x86)\GnuPG\bin\"#),
            Some(r"C:\Program Files"),
            Some(r"C:\Program Files (x86)"),
            Some(r"C:\Users\Alice\AppData\Local"),
            Some(r"C:\Users\Alice"),
        );

        assert_eq!(
            paths,
            vec![
                r"C:\Custom\bin".to_owned(),
                r"C:\Program Files (x86)\GnuPG\bin\".to_owned(),
                r"C:\Program Files\GnuPG\bin".to_owned(),
                r"C:\Program Files\Git\usr\bin".to_owned(),
                r"C:\Program Files (x86)\Git\usr\bin".to_owned(),
                r"C:\Users\Alice\AppData\Local\Programs\Git\usr\bin".to_owned(),
                r"C:\Users\Alice\scoop\apps\gpg\current\bin".to_owned(),
                r"C:\Users\Alice\scoop\apps\gpg4win\current\GnuPG\bin".to_owned(),
                r"C:\Users\Alice\scoop\apps\git\current\usr\bin".to_owned(),
                r"C:\Users\Alice\scoop\shims".to_owned(),
            ]
        );
    }

    #[test]
    fn resolve_ssh_add_executable_prefers_system32_openssh_and_falls_back() {
        assert_eq!(
            resolve_ssh_add_executable(Some(r"C:\Windows"), |path| {
                path.eq_ignore_ascii_case(r"C:\Windows\System32\OpenSSH\ssh-add.exe")
            }),
            r"C:\Windows\System32\OpenSSH\ssh-add.exe"
        );

        assert_eq!(
            resolve_ssh_add_executable(Some(r"C:\Windows"), |_| false),
            "ssh-add.exe"
        );

        assert_eq!(resolve_ssh_add_executable(None, |_| true), "ssh-add.exe");
    }

    #[test]
    fn expand_windows_env_vars_handles_known_unknown_and_unclosed_percent() {
        let expanded =
            expand_windows_env_vars_with(r"%ProgramFiles%\Git;%MISSING%\bin;%UNCLOSED", |name| {
                if name.eq_ignore_ascii_case("ProgramFiles") {
                    Some(r"C:\Program Files".to_owned())
                } else {
                    None
                }
            });

        assert_eq!(expanded, r"C:\Program Files\Git;%MISSING%\bin;%UNCLOSED");
    }

    #[test]
    fn network_connectivity_decision_matrix_handles_all_cases_and_safe_fallback() {
        // 公网与局域网位均视为网络可用。
        assert!(is_network_connectivity_satisfied(Some(0x0040), Some(true)));
        assert!(is_network_connectivity_satisfied(Some(0x0020), Some(false)));
        assert!(is_network_connectivity_satisfied(Some(0x0400), None));

        // 明确断开且 `IsConnected` 为 `false` 或缺失时返回 `false`。
        assert!(!is_network_connectivity_satisfied(Some(0), Some(false)));
        assert!(!is_network_connectivity_satisfied(Some(0), None));

        // 仅 `IsConnected` 为真时仍视为已连接。
        assert!(is_network_connectivity_satisfied(Some(0), Some(true)));
        assert!(is_network_connectivity_satisfied(None, Some(true)));
        assert!(!is_network_connectivity_satisfied(None, Some(false)));

        // 两者均无法查询（无桌面服务环境）时安全兜底返回 `true`。
        assert!(is_network_connectivity_satisfied(None, None));
    }

    #[test]
    fn network_monitor_start_stop_are_idempotent() {
        let monitor = WindowsNetworkMonitor::new();
        assert!(!monitor.is_started());
        assert!(monitor.is_satisfied());

        monitor.start();
        assert!(monitor.is_started());
        monitor.start();
        assert!(monitor.is_started());

        monitor.stop();
        assert!(!monitor.is_started());
        monitor.stop();
        assert!(!monitor.is_started());
    }

    #[test]
    fn network_monitor_caches_connectivity_asynchronously_without_blocking_callers() {
        use std::sync::atomic::AtomicUsize;

        let probe_calls = Arc::new(AtomicUsize::new(0));
        let first_probe_done = Arc::new((Mutex::new(false), Condvar::new()));
        let probe_calls_clone = Arc::clone(&probe_calls);
        let first_done_clone = Arc::clone(&first_probe_done);

        // 使用超长轮询周期确保测试只在 `Condvar` 唤醒路径完成退出，零墙钟休眠依赖。
        let monitor = WindowsNetworkMonitor::with_probe(
            Arc::new(move || {
                let current = probe_calls_clone.fetch_add(1, Ordering::SeqCst) + 1;

                if current == 1 {
                    let (lock, condvar) = &*first_done_clone;
                    let mut done = lock.lock().expect("first probe lock");
                    *done = true;
                    condvar.notify_all();
                }

                false
            }),
            Duration::from_secs(60),
        );

        // 未启动时直接返回默认缓存值 `true`，严禁在调用线程同步触发探针。
        assert!(monitor.is_satisfied());
        assert_eq!(probe_calls.load(Ordering::SeqCst), 0);

        monitor.start();
        monitor.start();

        // 等待后台线程完成首次探针，并确认已写入原子缓存位。
        {
            let (lock, condvar) = &*first_probe_done;
            let guard = lock.lock().expect("wait first probe lock");
            let _guard = condvar
                .wait_while(guard, |done| !*done)
                .expect("wait first probe");
        }

        // `stop()` 唤醒沉睡中的后台线程并等待其退出，此时首次写回对调用方确定可见。
        monitor.stop();
        assert!(!monitor.is_started());
        assert!(!monitor.is_satisfied());
        assert_eq!(probe_calls.load(Ordering::SeqCst), 1);

        // 再次调用 `is_satisfied()` 仅读取缓存原子位，不再次触发探针。
        assert!(!monitor.is_satisfied());
        assert_eq!(probe_calls.load(Ordering::SeqCst), 1);

        // `Drop` 同样能立即唤醒并回收正在长周期等待中的后台线程。
        let drop_probe_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let drop_probe_ready_clone = Arc::clone(&drop_probe_ready);

        let drop_monitor = WindowsNetworkMonitor::with_probe(
            Arc::new(move || {
                let (lock, condvar) = &*drop_probe_ready_clone;
                let mut done = lock.lock().expect("drop probe lock");
                *done = true;
                condvar.notify_all();
                true
            }),
            Duration::from_secs(60),
        );

        drop_monitor.start();

        {
            let (lock, condvar) = &*drop_probe_ready;
            let guard = lock.lock().expect("wait drop probe lock");
            let _guard = condvar
                .wait_while(guard, |done| !*done)
                .expect("wait drop probe");
        }

        drop(drop_monitor);
    }

    #[test]
    fn is_absolute_host_path_validates_windows_and_rejects_relative_variants() {
        for accepted in [
            r"C:\",
            r"C:\Program Files\Git\cmd",
            r"c:/Program Files/Git/cmd",
            r"\\Server\Share\Tools",
            r"//Server/Share/Tools",
            r"\\?\C:\VeryLongPath\Git",
            r"\\?\UNC\Server\Share\Git",
            r"//?/unc/Server/Share/Git",
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Git",
            r#""C:\Program Files\Git\cmd""#,
        ] {
            assert!(
                is_absolute_host_path(accepted),
                "expected absolute path: {accepted:?}"
            );
        }

        for rejected in [
            "",
            "   ",
            ".",
            "..",
            r".\bin",
            r"..\bin",
            r"bin\git.exe",
            r"C:",
            r"C:foo",
            r"C:foo\bar",
            r"\Windows\System32",
            r"\\",
            r"\\server",
            r"\\.\pipe\openssh-ssh-agent",
            r"\\?\",
            r"\\?\relative",
            r"\\?\C:rel",
            r"\\?\UNC\onlyserver",
            "C:\\Git\0bad",
        ] {
            assert!(
                !is_absolute_host_path(rejected),
                "expected rejection for non-absolute path: {rejected:?}"
            );
        }
    }

    #[tokio::test]
    async fn is_ssh_agent_running_rejects_empty_and_missing_endpoints() {
        let env = WindowsHostEnvironment::new();
        assert!(!env.is_ssh_agent_running(None, CancelToken::new()).await);
        assert!(!env.is_ssh_agent_running(Some(""), CancelToken::new()).await);
        assert!(
            !env.is_ssh_agent_running(
                Some(r"\\.\pipe\spooky-nonexistent-agent-pipe-9f8e7d6c"),
                CancelToken::new(),
            )
            .await
        );
    }

    #[tokio::test]
    async fn discover_git_programs_probes_additional_git_and_respects_cancel() {
        let env = WindowsHostEnvironment::new();

        // 已取消的令牌应立即返回空结果而不启动外部进程。
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(
            env.discover_git_programs(&["/nonexistent-git".to_owned()], cancelled)
                .await
                .is_empty()
        );

        // 若当前宿主机 `PATH` 中存在受支持版本的真实 `git`，经 `additional_paths` 传入时应可并发探测并过滤无效项。
        let path_var = std::env::var("PATH").ok();
        let pathext_var = std::env::var("PATHEXT").ok();

        if let Some(real_git) = spooky_core::process::platform::resolve_executable(
            "git",
            path_var.as_deref(),
            pathext_var.as_deref(),
        ) {
            let real_git_str = real_git.to_string_lossy().into_owned();
            let candidates = vec![
                "/nonexistent-spooky-git-binary".to_owned(),
                real_git_str.clone(),
                real_git_str.clone(),
            ];

            let real_git_key = normalize_windows_dedup_key(&real_git_str);
            let discovered = env
                .discover_git_programs(&candidates, CancelToken::new())
                .await;

            // Windows `PATHEXT` 可能解析出大写 `.EXE`，经 `collect_git_candidates` 按不区分大小写键去重后应保留规范路径。
            assert!(
                discovered.iter().any(|item| {
                    normalize_windows_dedup_key(&item.path) == real_git_key && item.is_supported()
                }),
                "expected real git to be discovered: {discovered:?}"
            );
            assert_eq!(
                discovered
                    .iter()
                    .filter(|item| normalize_windows_dedup_key(&item.path) == real_git_key)
                    .count(),
                1
            );
            assert!(
                !discovered
                    .iter()
                    .any(|item| item.path == "/nonexistent-spooky-git-binary")
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_host_environment_and_network_monitor_integration() {
        let env = WindowsHostEnvironment::new();
        let ssh_add = env.ssh_add_executable();
        assert!(!ssh_add.is_empty());

        let gpg_dirs = env.gpg_search_paths(None);
        assert!(!gpg_dirs.is_empty());

        // 探测本机已安装的 Git（CI Windows runner 预装 Git for Windows）。
        let discovered = env.discover_git_programs(&[], CancelToken::new()).await;

        for program in &discovered {
            assert!(program.is_supported());
            assert!(program.version_text.is_some());
        }

        // 网络监视器启停与实时查询不应崩溃。
        let monitor = WindowsNetworkMonitor::new();
        monitor.start();
        let _ = monitor.is_satisfied();
        monitor.stop();
    }
}
