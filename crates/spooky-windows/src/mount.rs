//! Windows SMB UNC 共享、映射网络驱动器探测挂载与卷变更监听适配器（`MountPort` / `VolumeObserverPort`）。

pub mod smb;
pub mod sshfs;
pub mod volume_observer;

#[cfg(windows)]
mod win32;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use spooky_core::engine::mount_state::{
    FolderProbeKind, LocalLocationFailureReason, RemoteMount, RemoteMountMethod,
};
use spooky_core::files::RepositoryFiles;
use spooky_core::foundation::random_bytes;
use spooky_core::git::GitRunner;
use spooky_core::platform::{MountPort, PlatformFuture};
use spooky_core::process::{
    DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, LocalProcessRequest, OutputMode,
    ProcessEnvironment, ProcessFailureKind, ProcessStdin, ProcessTerminationStatus,
    execute_local_process,
};
use spooky_core::repository::absolute_git_dir;
use spooky_core::runtime::CancelToken;
use spooky_core::ssh::is_connectable_host_alias;
use tokio::task::JoinHandle;

pub use smb::{
    DEFAULT_SMB_PROBE_TIMEOUT, ParsedSmbTarget, SMB_PORT, WIN32_ERROR_ALREADY_ASSIGNED,
    WIN32_ERROR_BAD_NET_NAME, WIN32_ERROR_CANCELLED, WIN32_ERROR_DEVICE_ALREADY_REMEMBERED,
    WIN32_ERROR_NETWORK_UNREACHABLE, WIN32_ERROR_SESSION_CREDENTIAL_CONFLICT, WIN32_NO_ERROR,
    decode_ipv6_literal_host, encode_unc_host, is_ipc_share, map_wnet_mount_status,
    normalize_host_for_lookup, parse_smb_share_target, parse_ssh_config_hostname,
    parse_unc_server_and_share, probe_tcp_port, resolve_host_ips,
};
pub use sshfs::{
    SshfsCallbackAuth, build_sshfs_arguments, default_sshfs_candidates,
    find_installed_sshfs_executable, find_sshfs_executable_in, run_sshfs_mount,
};
pub use volume_observer::{
    DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, DBT_DEVNODES_CHANGED, WindowsVolumeObserver,
    should_notify_device_change,
};

/// 核对远端与本机目录是否同一物理目录时写入 `.git` 的临时空标记文件前缀。
pub const MOUNT_MARKER_PREFIX: &str = ".spooky-mount-";

/// 读取工作树 / 子模块 `.git` 文件时的最大字节上限（4 KiB）。
const MAX_DOT_GIT_FILE_BYTES: u64 = 4096;

/// 当前系统枚举出的单个已挂载网络卷记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedNetworkVolume {
    /// 卷在本机的访问根路径（如 `Z:\` 或无盘符 UNC 根 `\\server\share`）。
    pub local_root: String,

    /// 该卷对应的远端 SMB UNC 共享根（如 `\\server\share`）。
    pub remote_unc: String,
}

/// 可注入的网络卷枚举端口（Windows 生产环境调用 Win32 逻辑盘符与 WNet API，测试可注入临时目录）。
pub trait NetworkVolumeDiscovery: Send + Sync + 'static {
    /// 枚举当前会话全部已连接的网络映射驱动器与无盘符 SMB UNC 磁盘共享。
    fn enumerate_network_volumes(&self) -> Vec<MountedNetworkVolume>;
}

/// 可注入的主机名与网络可达性解析端口（默认执行系统 `ssh -G`、`tokio::net::lookup_host` 与 TCP 探测）。
pub trait HostNetworkResolver: Send + Sync + 'static {
    /// 解析 SSH 主机别名对应的实际远端主机名（等价于 `ssh -G -- <host>` 的 `hostname` 行）。
    fn resolve_ssh_hostname<'a>(
        &'a self,
        host: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Option<String>>;

    /// 解析主机名或 IP 字面量对应的规范化 IP 地址集合。
    fn resolve_host_ips<'a>(
        &'a self,
        hostname: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, HashSet<IpAddr>>;

    /// 探测目标主机指定 TCP 端口在超时前是否连通。
    fn probe_tcp_port<'a>(
        &'a self,
        hostname: &'a str,
        port: u16,
        timeout: Duration,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, bool>;
}

/// 可注入的 SMB 共享挂载执行端口（Windows 生产环境调用 `WNetUseConnectionW`）。
pub trait SmbMounter: Send + Sync + 'static {
    /// 执行 SMB 共享连接；成功返回 `Ok(())`，失败返回已脱敏的结构化 SMB 失败原因。
    fn mount_smb_target<'a>(
        &'a self,
        target: &'a ParsedSmbTarget,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), LocalLocationFailureReason>>;
}

/// 内部可注入的远端 `.git` 标记文件读写后端（生产直连 `absolute_git_dir` 与 `RepositoryFiles`，测试可注入中断门控）。
pub(crate) trait RemoteMarkerBackend: Send + Sync + 'static {
    /// 查询远端工作区路径对应的绝对 Git 目录路径。
    fn resolve_remote_git_dir<'a>(
        &'a self,
        remote_path: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Option<String>>;

    /// 在远端 Git 目录写入空标记文件。
    fn write_marker<'a>(
        &'a self,
        remote_marker_path: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), String>>;

    /// 删除远端 Git 目录中的临时标记文件（调用方必须传入独立未取消令牌）。
    fn remove_marker<'a>(
        &'a self,
        remote_marker_path: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), String>>;
}

/// Windows 生产环境网络卷发现实现。
struct LiveNetworkVolumeDiscovery;

impl NetworkVolumeDiscovery for LiveNetworkVolumeDiscovery {
    fn enumerate_network_volumes(&self) -> Vec<MountedNetworkVolume> {
        #[cfg(windows)]
        {
            win32::enumerate_windows_network_volumes()
        }

        #[cfg(not(windows))]
        {
            Vec::new()
        }
    }
}

/// 基于 `GitRunner` 与 `RepositoryFiles` 的生产远端标记读写后端。
#[derive(Clone)]
struct LiveGitMarkerBackend {
    /// 关联仓库执行器。
    runner: GitRunner,
}

impl LiveGitMarkerBackend {
    /// 基于给定 `GitRunner` 创建标记读写后端。
    fn new(runner: &GitRunner) -> Self {
        Self {
            runner: runner.clone(),
        }
    }
}

impl RemoteMarkerBackend for LiveGitMarkerBackend {
    fn resolve_remote_git_dir<'a>(
        &'a self,
        remote_path: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Option<String>> {
        Box::pin(async move {
            let git_dir = absolute_git_dir(&self.runner, remote_path, cancel)
                .await
                .ok()
                .flatten()?;

            // 远端 SSH 仓库强制要求绝对 POSIX 路径；本机测试执行器允许本机绝对路径。
            let is_remote =
                self.runner.remote().is_some() || self.runner.location().host().is_some();

            let valid = if is_remote {
                git_dir.starts_with('/')
            } else {
                git_dir.starts_with('/') || Path::new(&git_dir).is_absolute()
            };

            valid.then_some(git_dir)
        })
    }

    fn write_marker<'a>(
        &'a self,
        remote_marker_path: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let files = RepositoryFiles::new(self.runner.clone());

            files
                .write(remote_marker_path, &[], cancel)
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn remove_marker<'a>(
        &'a self,
        remote_marker_path: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let files = RepositoryFiles::new(self.runner.clone());
            let paths = [remote_marker_path.to_owned()];

            files
                .remove(&paths, cancel)
                .await
                .map_err(|err| err.to_string())
        })
    }
}

/// Windows 平台 `MountPort` 适配器：负责 SMB 445 探测、已挂 SMB / 映射盘核验、WNet 挂载与可选 SSHFS-Win 挂载。
pub struct WindowsMountAdapter {
    /// 可选覆盖的本机 `ssh` 可执行文件路径（缺省时 Windows 优先 `%SystemRoot%\System32\OpenSSH\ssh.exe` 并回退 `"ssh"`）。
    ssh_executable: Option<String>,

    /// 可选覆盖的 `sshfs.exe` 路径；`None` 时自动扫描注册表、Program Files 与 `PATH`。
    sshfs_executable: Option<PathBuf>,

    /// 是否禁用自动扫描 `sshfs.exe`（仅在未提供覆盖路径且测试显式关闭 SSHFS 时使用）。
    disable_auto_sshfs_discovery: bool,

    /// SMB 探测目标端口（生产默认为 `445`）。
    smb_port: u16,

    /// SMB 端口探测总超时时长（生产默认为 2 秒）。
    smb_probe_timeout: Duration,

    /// 可注入的网络卷枚举实现。
    volume_discovery: Arc<dyn NetworkVolumeDiscovery>,

    /// 可选注入的主机与网络探测实现；`None` 时执行系统 `ssh -G`、DNS 与 TCP 探测。
    host_resolver: Option<Arc<dyn HostNetworkResolver>>,

    /// 可选注入的 SMB 挂载后端；`None` 时在 Windows 上调用 `WNetUseConnectionW`。
    smb_mounter: Option<Arc<dyn SmbMounter>>,

    /// 可选的 SSHFS `SSH_ASKPASS` 回调会话配置。
    callback_auth: Option<SshfsCallbackAuth>,
}

impl Default for WindowsMountAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsMountAdapter {
    /// 创建使用 Windows 原生 Win32 / OpenSSH 能力的默认挂载适配器。
    pub fn new() -> Self {
        Self {
            ssh_executable: None,
            sshfs_executable: None,
            disable_auto_sshfs_discovery: false,
            smb_port: SMB_PORT,
            smb_probe_timeout: DEFAULT_SMB_PROBE_TIMEOUT,
            volume_discovery: Arc::new(LiveNetworkVolumeDiscovery),
            host_resolver: None,
            smb_mounter: None,
            callback_auth: None,
        }
    }

    /// 覆盖用于执行 `ssh -G` 的本机 `ssh` 可执行文件路径。
    pub fn with_ssh_executable(mut self, executable: impl Into<String>) -> Self {
        self.ssh_executable = Some(executable.into());
        self
    }

    /// 显式设置 `sshfs` 可执行文件路径（传 `None` 时禁用自动探测）。
    pub fn with_sshfs_executable(mut self, executable: Option<PathBuf>) -> Self {
        self.sshfs_executable = executable;
        self.disable_auto_sshfs_discovery = self.sshfs_executable.is_none();
        self
    }

    /// 覆盖 SMB 探测端口与超时上限（便于回环端口测试）。
    pub fn with_smb_probe_config(mut self, port: u16, timeout: Duration) -> Self {
        self.smb_port = port;
        self.smb_probe_timeout = timeout;
        self
    }

    /// 注入自定义网络卷发现实现（测试可用本地临时目录模拟已挂载网络卷）。
    pub fn with_volume_discovery(mut self, discovery: Arc<dyn NetworkVolumeDiscovery>) -> Self {
        self.volume_discovery = discovery;
        self
    }

    /// 注入自定义主机名解析与 TCP 探测实现。
    pub fn with_host_resolver(mut self, resolver: Arc<dyn HostNetworkResolver>) -> Self {
        self.host_resolver = Some(resolver);
        self
    }

    /// 注入自定义 SMB 挂载实现。
    pub fn with_smb_mounter(mut self, mounter: Arc<dyn SmbMounter>) -> Self {
        self.smb_mounter = Some(mounter);
        self
    }

    /// 为可选 SSHFS-Win 挂载配置本地 `SSH_ASKPASS` 回调认证能力。
    pub fn with_callback_auth(mut self, auth: SshfsCallbackAuth) -> Self {
        self.callback_auth = Some(auth);
        self
    }

    /// 解析当前生效的 `sshfs` 可执行文件路径。
    fn effective_sshfs_executable(&self) -> Option<PathBuf> {
        if let Some(explicit) = &self.sshfs_executable {
            return explicit.is_file().then(|| explicit.clone());
        }

        if self.disable_auto_sshfs_discovery {
            return None;
        }

        find_installed_sshfs_executable()
    }

    /// 解析当前生效的 `ssh` 可执行文件路径。
    fn effective_ssh_executable(&self) -> String {
        if let Some(explicit) = self
            .ssh_executable
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            return explicit.to_owned();
        }

        default_windows_ssh_executable()
    }

    /// 执行 `ssh -G -- <host>` 或委托给注入的解析器，获取远端实际 `hostname`。
    async fn resolve_ssh_hostname(&self, host: &str, cancel: CancelToken) -> Option<String> {
        if cancel.is_cancelled() || !is_connectable_host_alias(host) {
            return None;
        }

        if let Some(resolver) = &self.host_resolver {
            return resolver.resolve_ssh_hostname(host, cancel).await;
        }

        let request = LocalProcessRequest {
            executable: self.effective_ssh_executable(),
            arguments: vec!["-G".to_owned(), "--".to_owned(), host.to_owned()],
            working_directory: None,
            environment: ProcessEnvironment::default(),
            stdin: ProcessStdin::None,
            output_mode: OutputMode::Buffered,
            stdout_limit: DEFAULT_STDOUT_LIMIT,
            stderr_limit: DEFAULT_STDERR_LIMIT,
            cancellation_grace_ms: 200,
        };

        let result = execute_local_process(request, cancel, None).await;

        if result.is_cancelled
            || result.failure_kind != ProcessFailureKind::None
            || result.termination != Some(ProcessTerminationStatus::Exited(0))
        {
            return None;
        }

        let output = String::from_utf8_lossy(&result.stdout);
        parse_ssh_config_hostname(&output)
    }

    /// 解析指定主机名的规范 IP 地址集合。
    async fn resolve_ips(&self, hostname: &str, cancel: CancelToken) -> HashSet<IpAddr> {
        if let Some(resolver) = &self.host_resolver {
            return resolver.resolve_host_ips(hostname, cancel).await;
        }

        resolve_host_ips(hostname, cancel).await
    }

    /// 在单次总超时预算内探测远端主机的 SMB 端口（默认 445）是否可达。
    async fn reaches_smb(&self, host: &str, cancel: CancelToken) -> bool {
        if cancel.is_cancelled() {
            return false;
        }

        // 派生子取消令牌并由轻量监视任务转发父取消与超时，搭配 RAII 守卫避免 Future 被直接 `Drop` 时遗留计时任务。
        let child_cancel = CancelToken::new();
        let watcher_child = child_cancel.clone();
        let watcher_parent = cancel.clone();
        let timeout = self.smb_probe_timeout;

        let watcher = tokio::spawn(async move {
            tokio::select! {
                biased;

                () = watcher_parent.cancelled() => {
                    watcher_child.cancel();
                }

                () = tokio::time::sleep(timeout) => {
                    watcher_child.cancel();
                }
            }
        });

        let _watcher_guard = ProbeWatcherGuard {
            watcher,
            child_cancel: child_cancel.clone(),
        };

        let Some(hostname) = self.resolve_ssh_hostname(host, child_cancel.clone()).await else {
            return false;
        };

        if child_cancel.is_cancelled() {
            return false;
        }

        if let Some(resolver) = &self.host_resolver {
            resolver
                .probe_tcp_port(&hostname, self.smb_port, timeout, child_cancel.clone())
                .await
        } else {
            probe_tcp_port(&hostname, self.smb_port, timeout, child_cancel.clone()).await
        }
    }

    /// 枚举并筛选出与 `host` 指向同一台服务器的已挂载本机网络卷根目录，按路径升序返回。
    async fn matching_volume_roots(&self, host: &str, cancel: CancelToken) -> Vec<String> {
        if cancel.is_cancelled() {
            return Vec::new();
        }

        let Some(ssh_hostname) = self.resolve_ssh_hostname(host, cancel.clone()).await else {
            return Vec::new();
        };

        let server_ips = self.resolve_ips(&ssh_hostname, cancel.clone()).await;

        if server_ips.is_empty() || cancel.is_cancelled() {
            return Vec::new();
        }

        let discovery = Arc::clone(&self.volume_discovery);
        let enum_task = tokio::task::spawn_blocking(move || discovery.enumerate_network_volumes());

        let volumes = tokio::select! {
            biased;

            () = cancel.cancelled() => return Vec::new(),

            joined = enum_task => match joined {
                Ok(list) => list,
                Err(_) => return Vec::new(),
            },
        };

        let mut host_ip_cache: HashMap<String, HashSet<IpAddr>> = HashMap::new();
        let mut matched_roots = Vec::new();
        let mut seen_roots = HashSet::new();

        for volume in volumes {
            if cancel.is_cancelled() {
                return Vec::new();
            }

            let Some((raw_server, share)) = parse_unc_server_and_share(&volume.remote_unc) else {
                continue;
            };

            if is_ipc_share(&share) {
                continue;
            }

            let normalized_server = normalize_host_for_lookup(&raw_server);
            let cache_key = normalized_server.to_ascii_lowercase();

            let volume_ips = if let Some(cached) = host_ip_cache.get(&cache_key) {
                cached
            } else {
                let resolved = self.resolve_ips(&normalized_server, cancel.clone()).await;
                host_ip_cache.entry(cache_key).or_insert(resolved)
            };

            if !volume_ips.is_disjoint(&server_ips) && seen_roots.insert(volume.local_root.clone())
            {
                matched_roots.push(volume.local_root);
            }
        }

        matched_roots.sort();
        matched_roots
    }

    /// 使用给定远端标记读写后端在已挂载网络卷中查找并核验远端仓库或工作树目录。
    pub(crate) async fn locate_mounted_with_backend(
        &self,
        host: &str,
        remote_path: &str,
        backend: Arc<dyn RemoteMarkerBackend>,
        cancel: CancelToken,
    ) -> Option<RemoteMount> {
        if cancel.is_cancelled() || !remote_path.starts_with('/') {
            return None;
        }

        let roots = self.matching_volume_roots(host, cancel.clone()).await;

        if roots.is_empty() || cancel.is_cancelled() {
            return None;
        }

        let components: Vec<&str> = remote_path
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();

        let normalized_remote = if components.is_empty() {
            "/".to_owned()
        } else {
            format!("/{}", components.join("/"))
        };

        // 惰性缓存远端 `absolute_git_dir`：仅在命中至少一个存在 `.git` 的候选本机目录后才发起一次查询。
        let mut cached_remote_git_dir: Option<Option<String>> = None;

        // 从远端路径最长前缀（含共享直接指向目标仓库根目录）向短前缀依次匹配候选卷根。
        for prefix_len in (0..=components.len()).rev() {
            if cancel.is_cancelled() {
                return None;
            }

            let prefix = if prefix_len == 0 {
                "/".to_owned()
            } else {
                format!("/{}", components[..prefix_len].join("/"))
            };

            for root in &roots {
                if cancel.is_cancelled() {
                    return None;
                }

                let candidate_mount = RemoteMount::new(prefix.clone(), root.clone());

                let Some(local_dir) = candidate_mount.local_path_for(&normalized_remote) else {
                    continue;
                };

                let Some(local_git_dir) =
                    resolve_local_git_directory_async(&local_dir, &candidate_mount, cancel.clone())
                        .await
                else {
                    continue;
                };

                let remote_git_dir = match &cached_remote_git_dir {
                    Some(Some(path)) => path.clone(),
                    Some(None) => return None,

                    None => {
                        let resolved = backend
                            .resolve_remote_git_dir(&normalized_remote, cancel.clone())
                            .await;

                        cached_remote_git_dir = Some(resolved.clone());

                        match resolved {
                            Some(path) => path,
                            None => return None,
                        }
                    }
                };

                if verify_mount_marker(
                    &remote_git_dir,
                    &local_git_dir,
                    Arc::clone(&backend),
                    cancel.clone(),
                )
                .await
                {
                    return Some(RemoteMount::new(normalized_remote, local_dir));
                }
            }
        }

        None
    }

    /// 执行底层的 SMB 目标挂载（优先走注入后端，生产在 Windows 下经 `spawn_blocking` 调用 `WNetUseConnectionW`）。
    async fn execute_smb_mount(
        &self,
        target: &ParsedSmbTarget,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> Result<(), LocalLocationFailureReason> {
        if let Some(mounter) = &self.smb_mounter {
            return mounter
                .mount_smb_target(target, allows_interaction, cancel)
                .await;
        }

        #[cfg(windows)]
        {
            let wnet_unc = target.wnet_unc.clone();
            let username = target.username.clone();

            let mount_task = tokio::task::spawn_blocking(move || {
                let status =
                    win32::wnet_use_connection(&wnet_unc, username.as_deref(), allows_interaction);

                let unc_accessible = if matches!(
                    status,
                    WIN32_ERROR_ALREADY_ASSIGNED
                        | WIN32_ERROR_DEVICE_ALREADY_REMEMBERED
                        | WIN32_ERROR_SESSION_CREDENTIAL_CONFLICT
                ) {
                    std::fs::metadata(&wnet_unc).is_ok_and(|meta| meta.is_dir())
                } else {
                    false
                };

                map_wnet_mount_status(status, unc_accessible, win32::format_win32_error)
            });

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(LocalLocationFailureReason::Smb {
                    status: i32::try_from(WIN32_ERROR_CANCELLED).unwrap_or(1223),
                    description: "SMB mount cancelled".to_owned(),
                }),

                joined = mount_task => match joined {
                    Ok(result) => result,

                    Err(err) => Err(LocalLocationFailureReason::Smb {
                        status: -1,
                        description: format!("SMB mount worker failed: {err}"),
                    }),
                },
            }
        }

        #[cfg(not(windows))]
        {
            let _ = (target, allows_interaction, cancel);

            Err(LocalLocationFailureReason::Smb {
                status: -1,
                description: "Windows WNet SMB mounting is only supported on Windows".to_owned(),
            })
        }
    }
}

impl MountPort for WindowsMountAdapter {
    fn available_methods<'a>(
        &'a self,
        host: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, HashSet<RemoteMountMethod>> {
        Box::pin(async move {
            let mut methods = HashSet::new();

            if self.effective_sshfs_executable().is_some() {
                methods.insert(RemoteMountMethod::Sshfs);
            }

            if self.reaches_smb(host, cancel).await {
                methods.insert(RemoteMountMethod::Smb);
            }

            methods
        })
    }

    fn locate_mounted<'a>(
        &'a self,
        host: &'a str,
        remote_path: &'a str,
        runner: &'a GitRunner,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Option<RemoteMount>> {
        Box::pin(async move {
            let backend = Arc::new(LiveGitMarkerBackend::new(runner));
            self.locate_mounted_with_backend(host, remote_path, backend, cancel)
                .await
        })
    }

    fn mount_smb<'a>(
        &'a self,
        host: &'a str,
        share: Option<&'a str>,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<Option<String>, LocalLocationFailureReason>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(LocalLocationFailureReason::Smb {
                    status: i32::try_from(WIN32_ERROR_CANCELLED).unwrap_or(1223),
                    description: "SMB mount cancelled".to_owned(),
                });
            }

            let target = match share {
                Some(raw_share) => {
                    // 解析失败时绝不把原始 `raw_share` 写入错误描述，防止其中附带的 URL 口令泄露。
                    parse_smb_share_target(raw_share).ok_or_else(|| {
                        LocalLocationFailureReason::Smb {
                            status: i32::try_from(WIN32_ERROR_BAD_NET_NAME).unwrap_or(67),
                            description: "invalid SMB share path or URL".to_owned(),
                        }
                    })?
                }

                None => {
                    let Some(_hostname) = self.resolve_ssh_hostname(host, cancel.clone()).await
                    else {
                        if cancel.is_cancelled() {
                            return Err(LocalLocationFailureReason::Smb {
                                status: i32::try_from(WIN32_ERROR_CANCELLED).unwrap_or(1223),
                                description: "SMB mount cancelled".to_owned(),
                            });
                        }

                        return Err(LocalLocationFailureReason::Smb {
                            status: i32::try_from(WIN32_ERROR_NETWORK_UNREACHABLE).unwrap_or(1231),
                            description: "unable to resolve remote host for SMB mount".to_owned(),
                        });
                    };

                    return Err(LocalLocationFailureReason::Smb {
                        status: i32::try_from(WIN32_ERROR_BAD_NET_NAME).unwrap_or(67),
                        description: r"SMB share name is required (expected \\server\share)"
                            .to_owned(),
                    });
                }
            };

            self.execute_smb_mount(&target, allows_interaction, cancel)
                .await?;

            Ok(Some(target.sanitized_share))
        })
    }

    fn mount_sshfs<'a>(
        &'a self,
        host: &'a str,
        remote_path: &'a str,
        local_folder: &'a Path,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), LocalLocationFailureReason>> {
        Box::pin(async move {
            let executable = self.effective_sshfs_executable();

            run_sshfs_mount(
                executable.as_deref(),
                host,
                remote_path,
                local_folder,
                self.callback_auth.as_ref(),
                cancel,
            )
            .await
        })
    }

    fn probe_folder(&self, folder: &Path, kind: FolderProbeKind) -> bool {
        match kind {
            FolderProbeKind::DirectoryExists => {
                std::fs::metadata(folder).is_ok_and(|meta| meta.is_dir())
            }

            FolderProbeKind::IsVolumeRoot => probe_volume_root(folder),
        }
    }
}

/// 跨平台判断字符串在语法上是否为 Windows 盘符根（`Z:\`、`Z:/`、`Z:`）或 UNC 共享根（`\\server\share`）。
pub fn is_windows_volume_root_syntax(path: &str) -> bool {
    if path.is_empty() || path.bytes().any(|byte| byte < 0x20 || byte == 0x7F) {
        return false;
    }

    let bytes = path.as_bytes();

    // 处理 `\\?\UNC\server\share` 逐字 UNC 前缀。
    if bytes.len() >= 8
        && &bytes[..4] == br"\\?\"
        && bytes[4..7].eq_ignore_ascii_case(b"UNC")
        && bytes[7] == b'\\'
    {
        return is_unc_share_root_tail(&path[8..]);
    }

    // 处理普通 UNC 路径 `\\server\share`。
    if let Some(tail) = path.strip_prefix(r"\\") {
        if let Some(verbatim_rest) = path.strip_prefix(r"\\?\") {
            return is_drive_root_syntax(verbatim_rest);
        }

        return is_unc_share_root_tail(tail);
    }

    is_drive_root_syntax(path)
}

/// 判断目录路径与 `GetVolumePathNameW` 返回的卷挂载点在 Windows 规范化规则下是否指向同一根目录。
pub fn paths_match_windows_volume_root(folder: &str, volume_path: &str) -> bool {
    let left = normalize_windows_compare_path(folder);
    let right = normalize_windows_compare_path(volume_path);

    !left.is_empty() && !right.is_empty() && left.eq_ignore_ascii_case(&right)
}

/// 解析本机目录对应的 Git 目录：`.git` 为目录时直接返回；为工作树 / 子模块单行 `gitdir:` 文件时读取前 4 KiB 换算路径。
pub(crate) fn local_git_directory(directory: &Path, mount: &RemoteMount) -> Option<PathBuf> {
    let dot_git = directory.join(".git");
    let metadata = std::fs::metadata(&dot_git).ok()?;

    if metadata.is_dir() {
        return Some(dot_git);
    }

    if !metadata.is_file() {
        return None;
    }

    let file = File::open(&dot_git).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_DOT_GIT_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;

    // 超过 4 KiB 或包含 NUL 字节的 `.git` 文件一律拒绝，避免静默截断误匹配。
    if bytes.len() as u64 > MAX_DOT_GIT_FILE_BYTES || bytes.contains(&0) {
        return None;
    }

    let content = String::from_utf8_lossy(&bytes);
    let first_line = content.split('\n').next()?.trim_end_matches('\r');
    let target = first_line.strip_prefix("gitdir: ")?;

    if target.is_empty() || target.bytes().any(|byte| byte < 0x20 || byte == 0x7F) {
        return None;
    }

    let resolved = if target.starts_with('/') {
        PathBuf::from(mount.local_path_for(target)?)
    } else {
        join_relative_posix_path(directory, target)?
    };

    std::fs::metadata(&resolved)
        .is_ok_and(|meta| meta.is_dir())
        .then_some(resolved)
}

/// 在阻塞线程池中执行本机 `.git` 目录核查并响应 `CancelToken`，避免挂起的 SMB UNC 阻塞 Tokio 工作线程。
async fn resolve_local_git_directory_async(
    local_dir: &str,
    mount: &RemoteMount,
    cancel: CancelToken,
) -> Option<PathBuf> {
    if cancel.is_cancelled() {
        return None;
    }

    let local_dir_owned = PathBuf::from(local_dir);
    let mount_owned = mount.clone();

    let task =
        tokio::task::spawn_blocking(move || local_git_directory(&local_dir_owned, &mount_owned));

    tokio::select! {
        biased;

        () = cancel.cancelled() => None,

        joined = task => joined.ok().flatten(),
    }
}

/// 在阻塞线程池中检查本机标记文件是否可见并响应 `CancelToken`。
async fn check_local_marker_exists_async(local_marker: &Path, cancel: CancelToken) -> bool {
    if cancel.is_cancelled() {
        return false;
    }

    let marker_owned = local_marker.to_path_buf();

    let task = tokio::task::spawn_blocking(move || {
        std::fs::metadata(&marker_owned).is_ok_and(|meta| meta.is_file())
    });

    tokio::select! {
        biased;

        () = cancel.cancelled() => false,

        joined = task => joined.unwrap_or(false),
    }
}

/// 保护 `reaches_smb` 超时监视任务的 RAII 守卫，确保 Future 被直接 `Drop` 时立即回收计时任务并取消子令牌。
struct ProbeWatcherGuard {
    /// 超时与取消转发任务句柄。
    watcher: JoinHandle<()>,

    /// 子级取消令牌。
    child_cancel: CancelToken,
}

impl Drop for ProbeWatcherGuard {
    fn drop(&mut self) {
        self.watcher.abort();
        self.child_cancel.cancel();
    }
}

/// 保护远端临时标记清理的 RAII 守卫：即使 `verify_mount_marker` Future 被直接 `abort` / `Drop`，仍兜底派发远端删除。
struct MarkerCleanupGuard {
    /// 待清理的 `(后端, 远端标记路径)`；正常路径显式清理前撤防置 `None`。
    pending: Option<(Arc<dyn RemoteMarkerBackend>, String)>,
}

impl MarkerCleanupGuard {
    /// 武装远端标记清理守卫。
    fn armed(backend: Arc<dyn RemoteMarkerBackend>, remote_marker: String) -> Self {
        Self {
            pending: Some((backend, remote_marker)),
        }
    }

    /// 撤防并交回待清理载荷，由正常路径同步等待清理完成。
    fn disarm(&mut self) -> Option<(Arc<dyn RemoteMarkerBackend>, String)> {
        self.pending.take()
    }
}

impl Drop for MarkerCleanupGuard {
    fn drop(&mut self) {
        let Some((backend, marker)) = self.pending.take() else {
            return;
        };

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = backend.remove_marker(&marker, CancelToken::new()).await;
            });
        }
    }
}

/// 在远端 Git 目录写入随机空标记文件并检查本机对应目录是否可见；无论成败、取消或 Future 被直接 `Drop`，均用独立未取消令牌删除远端标记。
async fn verify_mount_marker(
    remote_git_dir: &str,
    local_git_dir: &Path,
    backend: Arc<dyn RemoteMarkerBackend>,
    cancel: CancelToken,
) -> bool {
    if cancel.is_cancelled() {
        return false;
    }

    let Some(uuid) = generate_marker_uuid() else {
        return false;
    };

    let marker_name = format!("{MOUNT_MARKER_PREFIX}{uuid}");
    let remote_marker = join_remote_marker_path(remote_git_dir, &marker_name);
    let local_marker = local_git_dir.join(&marker_name);

    // 写入发起前即武装清理守卫，确保即便调用方在 `write_marker` 挂起期间直接 `abort` Future 也会回收远端标记。
    let mut cleanup_guard = MarkerCleanupGuard::armed(Arc::clone(&backend), remote_marker.clone());

    let write_result = backend.write_marker(&remote_marker, cancel.clone()).await;

    let found = if write_result.is_ok() && !cancel.is_cancelled() {
        check_local_marker_exists_async(&local_marker, cancel.clone()).await
    } else {
        false
    };

    // 正常路径撤防并在独立未取消任务中等待远端清理完成；即使等待期间本 Future 被 `Drop`，已派发的清理任务仍会执行完毕。
    if let Some((cleanup_backend, cleanup_marker)) = cleanup_guard.disarm() {
        let cleanup_future = async move {
            let _ = cleanup_backend
                .remove_marker(&cleanup_marker, CancelToken::new())
                .await;
        };

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let _ = handle.spawn(cleanup_future).await;
        } else {
            cleanup_future.await;
        }
    }

    found
}

/// 返回 Windows 下默认的系统 OpenSSH 路径（优先 `%SystemRoot%\System32\OpenSSH\ssh.exe`，回退 `"ssh"`）。
pub fn default_windows_ssh_executable() -> String {
    #[cfg(windows)]
    {
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            let candidate = PathBuf::from(system_root)
                .join("System32")
                .join("OpenSSH")
                .join("ssh.exe");

            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }

        "ssh".to_owned()
    }

    #[cfg(not(windows))]
    {
        spooky_core::ssh::default_ssh_executable()
    }
}

/// 检查路径是否为本机挂载卷根目录（Windows 调用 Win32 `GetVolumePathNameW`，Unix 比较设备号）。
fn probe_volume_root(folder: &Path) -> bool {
    #[cfg(windows)]
    {
        win32::is_windows_volume_root(folder)
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let Ok(metadata) = std::fs::metadata(folder) else {
            return false;
        };

        if !metadata.is_dir() {
            return false;
        }

        if is_windows_volume_root_syntax(&folder.to_string_lossy()) {
            return true;
        }

        let Some(parent) = folder.parent() else {
            return true;
        };

        if parent.as_os_str().is_empty() {
            return false;
        }

        match std::fs::metadata(parent) {
            Ok(parent_meta) => parent_meta.dev() != metadata.dev(),
            Err(_) => false,
        }
    }

    #[cfg(not(any(windows, unix)))]
    {
        std::fs::metadata(folder).is_ok_and(|meta| meta.is_dir())
            && is_windows_volume_root_syntax(&folder.to_string_lossy())
    }
}

/// 检查去除盘符前缀外的路径是否为纯 Windows 盘符根（如 `Z:\`、`Z:/`、`Z:`）。
fn is_drive_root_syntax(path: &str) -> bool {
    let bytes = path.as_bytes();

    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2..].iter().all(|&byte| byte == b'\\' || byte == b'/')
}

/// 检查去除 `\\` 或 `\\?\UNC\` 后的 UNC 尾部是否恰好只有 `<server>\<share>` 两段。
fn is_unc_share_root_tail(tail: &str) -> bool {
    let trimmed = tail.trim_end_matches(['\\', '/']);

    if trimmed.is_empty() {
        return false;
    }

    let mut parts = trimmed.split(['\\', '/']);
    let Some(server) = parts.next() else {
        return false;
    };
    let Some(share) = parts.next() else {
        return false;
    };

    if parts.next().is_some() {
        return false;
    }

    smb::is_valid_unc_host_segment(server) && smb::is_valid_unc_share_segment(share)
}

/// 规范化 Windows 路径用于忽略大小写与末尾斜杠的卷根比对。
fn normalize_windows_compare_path(path: &str) -> String {
    let trimmed = path.trim();

    if trimmed.is_empty() {
        return String::new();
    }

    let bytes = trimmed.as_bytes();

    let stripped = if bytes.len() >= 8
        && &bytes[..4] == br"\\?\"
        && bytes[4..7].eq_ignore_ascii_case(b"UNC")
        && bytes[7] == b'\\'
    {
        format!(r"\\{}", &trimmed[8..])
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        trimmed.to_owned()
    };

    let unified = stripped.replace('/', "\\");

    if let Some(unc_tail) = unified.strip_prefix(r"\\") {
        let clean_tail = unc_tail.trim_end_matches('\\');

        if clean_tail.is_empty() {
            String::new()
        } else {
            format!(r"\\{clean_tail}")
        }
    } else {
        unified.trim_end_matches('\\').to_owned()
    }
}

/// 按 POSIX 分隔符将相对 `gitdir:` 目标路径安全拼接到本机目录，拒绝盘符前缀或反斜杠根逃逸。
fn join_relative_posix_path(base: &Path, relative: &str) -> Option<PathBuf> {
    let bytes = relative.as_bytes();

    if relative.starts_with(['\\', '/'])
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return None;
    }

    let mut joined = base.to_path_buf();

    for segment in relative.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }

        // 拒绝包含盘符冒号的分段，防止 Windows `PathBuf::push` 替换基准盘符。
        if segment.contains(':') {
            return None;
        }

        joined.push(segment);
    }

    Some(joined)
}

/// 将随机标记文件名拼接到远端 Git 目录路径尾部。
fn join_remote_marker_path(remote_git_dir: &str, marker_name: &str) -> String {
    if remote_git_dir.ends_with('/') || remote_git_dir.ends_with('\\') {
        format!("{remote_git_dir}{marker_name}")
    } else {
        format!("{remote_git_dir}/{marker_name}")
    }
}

/// 基于操作系统安全随机源生成标准 RFC 4122 UUID v4 文本。
fn generate_marker_uuid() -> Option<String> {
    let mut bytes = random_bytes(16).ok()?;
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;

    Some(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    ))
}
