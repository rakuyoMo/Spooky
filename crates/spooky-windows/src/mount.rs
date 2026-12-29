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
use std::io::{ErrorKind, Read};
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use spooky_core::engine::mount_state::{
    FolderProbeKind, LocalLocationFailureReason, RemoteMount, RemoteMountMethod,
};
#[cfg(windows)]
use spooky_core::files::WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT;
use spooky_core::files::{RepositoryFileError, RepositoryFiles};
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
    DEFAULT_SMB_PROBE_TIMEOUT, DEFAULT_SSH_PORT, ParsedSmbTarget, SMB_PORT,
    WIN32_ERROR_ALREADY_ASSIGNED, WIN32_ERROR_BAD_NET_NAME, WIN32_ERROR_CANCELLED,
    WIN32_ERROR_DEVICE_ALREADY_REMEMBERED, WIN32_ERROR_NETWORK_UNREACHABLE,
    WIN32_ERROR_SESSION_CREDENTIAL_CONFLICT, WIN32_NO_ERROR, decode_ipv6_literal_host,
    encode_unc_host, format_tcp_probe_target, is_ipc_share, is_loopback_host,
    is_sshfs_win_virtual_server, map_wnet_mount_status, normalize_host_for_lookup,
    parse_smb_share_target, parse_ssh_config_hostname, parse_ssh_config_port,
    parse_sshfs_win_unc_host, parse_unc_server_and_share, probe_tcp_port, resolve_host_ips,
};
pub use sshfs::{
    SshfsCallbackAuth, build_sshfs_arguments, default_sshfs_candidates,
    find_installed_sshfs_executable, find_sshfs_executable_in, run_sshfs_mount,
};
pub use volume_observer::{
    DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, DBT_DEVNODES_CHANGED, DBT_DEVTYP_VOLUME,
    DevBroadcastHdr, WindowsVolumeObserver, should_notify_device_change,
};

/// 核对远端与本机目录是否同一物理目录时写入 `.git` 的临时空标记文件前缀。
pub const MOUNT_MARKER_PREFIX: &str = ".spooky-mount-";

/// 读取工作树 / 子模块 `.git` 文件时的最大字节上限（4 KiB）。
const MAX_DOT_GIT_FILE_BYTES: u64 = 4096;

/// 只读仓库回退核验时读取单个引用或 `packed-refs` 文件的最大字节上限（4 MiB）。
const MAX_READONLY_FINGERPRINT_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// 只读仓库回退核验扫描 `refs/heads` 时的最大目录深度。
const MAX_READONLY_REF_SCAN_DEPTH: usize = 8;

/// 只读仓库回退核验扫描 `refs/heads` 时收集的最大松散引用数量。
const MAX_READONLY_REF_SCAN_FILES: usize = 16;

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

    /// 解析 SSH 主机别名对应的实际远端端口（等价于 `ssh -G -- <host>` 的 `port` 行，默认返回 22）。
    fn resolve_ssh_port<'a>(
        &'a self,
        _host: &'a str,
        _cancel: CancelToken,
    ) -> PlatformFuture<'a, Option<u16>> {
        Box::pin(async { Some(DEFAULT_SSH_PORT) })
    }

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

/// 可注入的 SMB 共享挂载执行端口（Windows 生产环境调用 `WNetUseConnectionW` / `WNetOpenEnumW` / `WNetCancelConnection2W`）。
pub trait SmbMounter: Send + Sync + 'static {
    /// 执行 SMB 共享连接；成功返回 `Ok(())`，失败返回已脱敏的结构化 SMB 失败原因。
    fn mount_smb_target<'a>(
        &'a self,
        target: &'a ParsedSmbTarget,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), LocalLocationFailureReason>>;

    /// 枚举指定服务器主机上可供连接的磁盘共享列表（返回 UNC 或 `smb://` 共享标识）。
    fn enumerate_server_shares<'a>(
        &'a self,
        _server_host: &'a str,
        _allows_interaction: bool,
        _cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<Vec<String>, LocalLocationFailureReason>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// 尽力断开本次迟到建立的 SMB 共享连接，供取消回滚使用。
    fn disconnect_smb_target<'a>(&'a self, _target: &'a ParsedSmbTarget) -> PlatformFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// 单次远端临时标记探查结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MarkerProbeOutcome {
    /// 远端标记已成功在本机无软链对应路径观测到。
    Matched,

    /// 远端标记写入后在本机不可见、中途取消或发生非只读错误。
    NotMatched,

    /// 远端因权限不足或只读文件系统拒绝创建临时标记，可回退为只读指纹核验。
    ReadOnlyOrPermissionDenied,
}

/// 批量读取远端只读指纹文件的返回类型别名。
pub(crate) type RemoteFileReadResult = Result<Vec<(String, Vec<u8>)>, String>;

/// 内部可注入的远端 `.git` 标记文件读写与只读指纹读取后端。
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

    /// 批量读取远端只读指纹文件（`HEAD`、`packed-refs`、松散引用等）；缺失的文件跳过。
    fn read_remote_files<'a>(
        &'a self,
        _remote_paths: &'a [String],
        _cancel: CancelToken,
    ) -> PlatformFuture<'a, RemoteFileReadResult> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// 在单个串行通道内顺序执行 “远端写标记 → 本机无软链探查 → 远端未取消清理”，杜绝删先于写的竞态残留。
    fn probe_marker_serialized<'a>(
        self: Arc<Self>,
        remote_marker_path: String,
        local_marker_path: PathBuf,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, MarkerProbeOutcome> {
        Box::pin(async move {
            let op_cancel = CancelToken::new();
            let forwarder = spawn_cancel_forwarder(cancel.clone(), op_cancel.clone());
            let _drop_guard = CancelOnDropGuard::new(op_cancel.clone(), forwarder);

            let worker_cancel = op_cancel.clone();
            let worker_handle = tokio::spawn(async move {
                let write_res = self
                    .write_marker(&remote_marker_path, worker_cancel.clone())
                    .await;

                match write_res {
                    Ok(()) => {
                        let found = if worker_cancel.is_cancelled() {
                            false
                        } else {
                            check_local_marker_exists_async(
                                &local_marker_path,
                                worker_cancel.clone(),
                            )
                            .await
                        };

                        // 清理始终在同一串行任务内紧随写入之后以全新未取消令牌执行。
                        let _ = self
                            .remove_marker(&remote_marker_path, CancelToken::new())
                            .await;

                        if found {
                            MarkerProbeOutcome::Matched
                        } else {
                            MarkerProbeOutcome::NotMatched
                        }
                    }

                    Err(err) => {
                        // 写入在只读 / 权限不足前失败时通常未创建文件，其余中途取消或不确定错误仍顺序尝试清理。
                        if is_readonly_or_permission_error_text(&err) {
                            return MarkerProbeOutcome::ReadOnlyOrPermissionDenied;
                        }

                        let _ = self
                            .remove_marker(&remote_marker_path, CancelToken::new())
                            .await;

                        MarkerProbeOutcome::NotMatched
                    }
                }
            });

            worker_handle
                .await
                .unwrap_or(MarkerProbeOutcome::NotMatched)
        })
    }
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

    fn read_remote_files<'a>(
        &'a self,
        remote_paths: &'a [String],
        cancel: CancelToken,
    ) -> PlatformFuture<'a, RemoteFileReadResult> {
        Box::pin(async move {
            let files = RepositoryFiles::new(self.runner.clone());

            files
                .read(remote_paths, cancel)
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn probe_marker_serialized<'a>(
        self: Arc<Self>,
        remote_marker_path: String,
        local_marker_path: PathBuf,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, MarkerProbeOutcome> {
        Box::pin(async move {
            // 将写标记、本机探查与删标记合并进同一个排他写事务，确保即使中途取消或外层 `Drop` 也不会写删乱序。
            let Ok(tx) = self.runner.begin_write_transaction(cancel.clone()).await else {
                return MarkerProbeOutcome::NotMatched;
            };

            let op_cancel = CancelToken::new();
            let forwarder = spawn_cancel_forwarder(cancel.clone(), op_cancel.clone());
            let _drop_guard = CancelOnDropGuard::new(op_cancel.clone(), forwarder);

            let worker_cancel = op_cancel.clone();
            let worker_handle = tokio::spawn(async move {
                let scoped_files = RepositoryFiles::new(tx.runner().clone());

                let outcome = match scoped_files
                    .write(&remote_marker_path, &[], worker_cancel.clone())
                    .await
                {
                    Ok(()) => {
                        let found = if worker_cancel.is_cancelled() {
                            false
                        } else {
                            check_local_marker_exists_async(
                                &local_marker_path,
                                worker_cancel.clone(),
                            )
                            .await
                        };

                        let cleanup_paths = [remote_marker_path];
                        let _ = scoped_files
                            .remove(&cleanup_paths, CancelToken::new())
                            .await;

                        if found {
                            MarkerProbeOutcome::Matched
                        } else {
                            MarkerProbeOutcome::NotMatched
                        }
                    }

                    Err(err) => {
                        if is_readonly_or_permission_file_error(&err) {
                            MarkerProbeOutcome::ReadOnlyOrPermissionDenied
                        } else {
                            // 写入可能已在远端落盘后才收到取消，必须在同一排他写事务内顺序执行清理。
                            let cleanup_paths = [remote_marker_path];
                            let _ = scoped_files
                                .remove(&cleanup_paths, CancelToken::new())
                                .await;

                            MarkerProbeOutcome::NotMatched
                        }
                    }
                };

                tx.finish();
                outcome
            });

            worker_handle
                .await
                .unwrap_or(MarkerProbeOutcome::NotMatched)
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

    /// 可选的 SSHFS 挂载点就绪探测策略覆盖（默认使用宿主机轮询策略）。
    sshfs_readiness_probe: Option<sshfs::SshfsReadinessProbe>,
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
            sshfs_readiness_probe: None,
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

    /// 内部配置：覆盖 SSHFS 目录挂载点就绪探测策略（供测试注入零等待判定钩子）。
    #[cfg(test)]
    pub(crate) fn with_sshfs_readiness_probe(mut self, probe: sshfs::SshfsReadinessProbe) -> Self {
        self.sshfs_readiness_probe = Some(probe);
        self
    }

    /// 使用给定远端标记读写后端在已挂载网络卷中查找并核验远端仓库或工作树目录。
    pub(crate) async fn locate_mounted_with_backend(
        &self,
        host: &str,
        remote_path: &str,
        backend: Arc<dyn RemoteMarkerBackend>,
        cancel: CancelToken,
    ) -> Option<RemoteMount> {
        if cancel.is_cancelled() {
            return None;
        }

        let normalized_remote = normalize_posix_absolute_path(remote_path)?;
        let components: Vec<&str> = normalized_remote
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();

        if !components
            .iter()
            .all(|segment| is_safe_windows_relative_segment(segment))
        {
            return None;
        }

        let roots = self.matching_volume_roots(host, cancel.clone()).await;

        if roots.is_empty() || cancel.is_cancelled() {
            return None;
        }

        // 惰性缓存远端 `absolute_git_dir`：仅在命中至少一个存在 `.git` 或裸仓结构的候选本机目录后才发起一次查询。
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

    /// 执行单次 `ssh -G -- <host>` 或委托给注入的解析器，获取远端实际 `(hostname, port)`。
    async fn resolve_ssh_endpoint(&self, host: &str, cancel: CancelToken) -> Option<(String, u16)> {
        if cancel.is_cancelled() || !is_connectable_host_alias(host) {
            return None;
        }

        if let Some(resolver) = &self.host_resolver {
            let hostname = resolver.resolve_ssh_hostname(host, cancel.clone()).await?;
            let port = resolver
                .resolve_ssh_port(host, cancel)
                .await
                .unwrap_or(DEFAULT_SSH_PORT);

            return Some((hostname, port));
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
        let hostname = parse_ssh_config_hostname(&output)?;
        let port = parse_ssh_config_port(&output).unwrap_or(DEFAULT_SSH_PORT);

        Some((hostname, port))
    }

    /// 获取远端 SSH 别名对应的有效 `hostname`。
    async fn resolve_ssh_hostname(&self, host: &str, cancel: CancelToken) -> Option<String> {
        self.resolve_ssh_endpoint(host, cancel)
            .await
            .map(|(hostname, _port)| hostname)
    }

    /// 解析指定主机名的规范 IP 地址集合。
    async fn resolve_ips(&self, hostname: &str, cancel: CancelToken) -> HashSet<IpAddr> {
        if let Some(resolver) = &self.host_resolver {
            return resolver.resolve_host_ips(hostname, cancel).await;
        }

        resolve_host_ips(hostname, cancel).await
    }

    /// 在单次总超时预算内探测远端主机的 SMB 端口（默认 445）是否可达。
    ///
    /// 若目标解析为本机回环地址且有效 SSH 端口非 22（SSH 本地端口转发隧道），直接跳过探测，避免误测客户端自身 445 端口。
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

        let Some((hostname, ssh_port)) =
            self.resolve_ssh_endpoint(host, child_cancel.clone()).await
        else {
            return false;
        };

        if child_cancel.is_cancelled() {
            return false;
        }

        // 本机回环 + 非标准 22 端口表示经 SSH 本地端口转发隧道连接，跳过 445 探测防止误命客户端自身 LanmanServer。
        if is_loopback_host(&hostname) && ssh_port != DEFAULT_SSH_PORT {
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

    /// 枚举当前会话的全部网络卷并响应取消令牌。
    async fn enumerate_network_volumes_async(
        &self,
        cancel: CancelToken,
    ) -> Option<Vec<MountedNetworkVolume>> {
        let discovery = Arc::clone(&self.volume_discovery);
        let enum_task = tokio::task::spawn_blocking(move || discovery.enumerate_network_volumes());

        tokio::select! {
            biased;

            () = cancel.cancelled() => None,

            joined = enum_task => joined.ok(),
        }
    }

    /// 枚举并筛选出与 `host` 指向同一台服务器的已挂载本机网络卷，按 `local_root` 升序返回。
    async fn matching_network_volumes(
        &self,
        host: &str,
        cancel: CancelToken,
    ) -> Vec<MountedNetworkVolume> {
        if cancel.is_cancelled() {
            return Vec::new();
        }

        let Some(ssh_hostname) = self.resolve_ssh_hostname(host, cancel.clone()).await else {
            return Vec::new();
        };

        let server_ips = self.resolve_ips(&ssh_hostname, cancel.clone()).await;

        if cancel.is_cancelled() {
            return Vec::new();
        }

        let Some(volumes) = self.enumerate_network_volumes_async(cancel.clone()).await else {
            return Vec::new();
        };

        let mut host_ip_cache: HashMap<String, HashSet<IpAddr>> = HashMap::new();
        let mut matched_volumes = Vec::new();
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

            // 显式识别 SSHFS-Win 虚拟服务器名（`sshfs` / `sshfs.r` / `sshfs.k` / `sshfs.kr`），
            // 直接从共享段解析真实 SSH 主机名比对，绝不将虚拟前缀交由 DNS 解析。
            if is_sshfs_win_virtual_server(&raw_server) {
                let Some(sshfs_host) = parse_sshfs_win_unc_host(&raw_server, &share) else {
                    continue;
                };

                let matched = self
                    .sshfs_host_matches_target(
                        &sshfs_host,
                        host,
                        &ssh_hostname,
                        &server_ips,
                        &mut host_ip_cache,
                        cancel.clone(),
                    )
                    .await;

                if matched && seen_roots.insert(volume.local_root.clone()) {
                    matched_volumes.push(volume);
                }

                continue;
            }

            let normalized_server = normalize_host_for_lookup(&raw_server);

            let matched =
                if smb::hosts_have_conflicting_ipv6_zones(&normalized_server, &ssh_hostname) {
                    false
                } else if smb::hosts_match_lexically(&normalized_server, &ssh_hostname) {
                    true
                } else if !server_ips.is_empty() {
                    let cache_key = normalized_server.to_ascii_lowercase();

                    let volume_ips = if let Some(cached) = host_ip_cache.get(&cache_key) {
                        cached
                    } else {
                        let resolved = self.resolve_ips(&normalized_server, cancel.clone()).await;
                        host_ip_cache.entry(cache_key).or_insert(resolved)
                    };

                    !volume_ips.is_disjoint(&server_ips)
                } else {
                    false
                };

            if matched && seen_roots.insert(volume.local_root.clone()) {
                matched_volumes.push(volume);
            }
        }

        matched_volumes.sort_by(|left, right| left.local_root.cmp(&right.local_root));
        matched_volumes
    }

    /// 枚举并筛选出与 `host` 指向同一台服务器的已挂载本机网络卷根目录，按路径升序返回。
    async fn matching_volume_roots(&self, host: &str, cancel: CancelToken) -> Vec<String> {
        self.matching_network_volumes(host, cancel)
            .await
            .into_iter()
            .map(|volume| volume.local_root)
            .collect()
    }

    /// 判断从 SSHFS-Win 虚拟 UNC 中提取出的真实主机名或别名是否匹配当前目标服务器。
    async fn sshfs_host_matches_target(
        &self,
        sshfs_host: &str,
        target_alias: &str,
        target_effective_hostname: &str,
        target_ips: &HashSet<IpAddr>,
        host_ip_cache: &mut HashMap<String, HashSet<IpAddr>>,
        cancel: CancelToken,
    ) -> bool {
        if sshfs_host.eq_ignore_ascii_case(target_alias)
            || smb::hosts_match_lexically(sshfs_host, target_effective_hostname)
        {
            return true;
        }

        let resolved_hostname = if is_connectable_host_alias(sshfs_host) {
            self.resolve_ssh_hostname(sshfs_host, cancel.clone())
                .await
                .unwrap_or_else(|| sshfs_host.to_owned())
        } else {
            sshfs_host.to_owned()
        };

        if smb::hosts_match_lexically(&resolved_hostname, target_effective_hostname) {
            return true;
        }

        if target_ips.is_empty() || cancel.is_cancelled() {
            return false;
        }

        let normalized = normalize_host_for_lookup(&resolved_hostname);
        let cache_key = normalized.to_ascii_lowercase();

        let volume_ips = if let Some(cached) = host_ip_cache.get(&cache_key) {
            cached
        } else {
            let resolved = self.resolve_ips(&normalized, cancel).await;
            host_ip_cache.entry(cache_key).or_insert(resolved)
        };

        !volume_ips.is_disjoint(target_ips)
    }

    /// 校验显式传入的 SMB 共享目标主机是否归属于当前 SSH 主机别名（词法匹配或解析 IP 有交集）。
    async fn verify_smb_target_belongs_to_host(
        &self,
        host: &str,
        target: &ParsedSmbTarget,
        cancel: CancelToken,
    ) -> Result<(), LocalLocationFailureReason> {
        if is_sshfs_win_virtual_server(&target.server) {
            return Err(LocalLocationFailureReason::Smb {
                status: i32::try_from(WIN32_ERROR_BAD_NET_NAME).unwrap_or(67),
                description: "SMB share host does not match the remote SSH host".to_owned(),
            });
        }

        let Some(effective_hostname) = self.resolve_ssh_hostname(host, cancel.clone()).await else {
            if cancel.is_cancelled() {
                return Err(smb_cancelled_error());
            }

            return Err(LocalLocationFailureReason::Smb {
                status: i32::try_from(WIN32_ERROR_NETWORK_UNREACHABLE).unwrap_or(1231),
                description: "unable to resolve remote host for SMB mount".to_owned(),
            });
        };

        if smb::hosts_have_conflicting_ipv6_zones(&effective_hostname, &target.server) {
            return Err(LocalLocationFailureReason::Smb {
                status: i32::try_from(WIN32_ERROR_BAD_NET_NAME).unwrap_or(67),
                description: "SMB share host does not match the remote SSH host".to_owned(),
            });
        }

        if smb::hosts_match_lexically(&effective_hostname, &target.server) {
            return Ok(());
        }

        let effective_ips = self.resolve_ips(&effective_hostname, cancel.clone()).await;

        if cancel.is_cancelled() {
            return Err(smb_cancelled_error());
        }

        if !effective_ips.is_empty() {
            let target_ips = self.resolve_ips(&target.server, cancel.clone()).await;

            if cancel.is_cancelled() {
                return Err(smb_cancelled_error());
            }

            if !effective_ips.is_disjoint(&target_ips) {
                return Ok(());
            }
        }

        Err(LocalLocationFailureReason::Smb {
            status: i32::try_from(WIN32_ERROR_BAD_NET_NAME).unwrap_or(67),
            description: "SMB share host does not match the remote SSH host".to_owned(),
        })
    }

    /// 通过后端枚举指定服务器主机上可供连接的 SMB 磁盘共享列表。
    async fn enumerate_smb_server_shares(
        &self,
        hostname: &str,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> Result<Vec<String>, LocalLocationFailureReason> {
        if let Some(mounter) = &self.smb_mounter {
            let mounter = Arc::clone(mounter);
            let host_owned = hostname.to_owned();
            let task_cancel = cancel.clone();

            let enum_task = tokio::spawn(async move {
                mounter
                    .enumerate_server_shares(&host_owned, allows_interaction, task_cancel)
                    .await
            });

            return tokio::select! {
                biased;

                () = cancel.cancelled() => Err(smb_cancelled_error()),

                joined = enum_task => match joined {
                    Ok(result) => {
                        if cancel.is_cancelled() {
                            Err(smb_cancelled_error())
                        } else {
                            result
                        }
                    }

                    Err(err) => Err(LocalLocationFailureReason::Smb {
                        status: -1,
                        description: format!("SMB share enumeration worker failed: {err}"),
                    }),
                },
            };
        }

        #[cfg(windows)]
        {
            let unc_host = encode_unc_host(hostname);
            let task_cancel = cancel.clone();

            let enum_task = tokio::task::spawn_blocking(move || {
                win32::enumerate_server_disk_shares(&unc_host, allows_interaction, &task_cancel)
                    .map_err(|code| LocalLocationFailureReason::Smb {
                        status: i32::try_from(code).unwrap_or(i32::MAX),
                        description: win32::format_win32_error(code),
                    })
            });

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(smb_cancelled_error()),

                joined = enum_task => match joined {
                    Ok(result) => result,

                    Err(err) => Err(LocalLocationFailureReason::Smb {
                        status: -1,
                        description: format!("SMB share enumeration worker failed: {err}"),
                    }),
                },
            }
        }

        #[cfg(not(windows))]
        {
            let _ = (hostname, allows_interaction, cancel);
            Ok(Vec::new())
        }
    }

    /// 检查目标 UNC 共享在本次挂载调用前是否已处于连接状态。
    async fn is_unc_already_connected(&self, wnet_unc: &str, cancel: CancelToken) -> Option<bool> {
        let volumes = self.enumerate_network_volumes_async(cancel).await?;
        let target_key = normalize_windows_compare_path(wnet_unc);

        let connected = volumes.iter().any(|volume| {
            normalize_windows_compare_path(&volume.remote_unc).eq_ignore_ascii_case(&target_key)
        });

        Some(connected)
    }

    /// 执行底层的 SMB 目标挂载；若调用前未连接且中途取消后后台迟到成功，自动断开连接防止幽灵挂载。
    async fn execute_smb_mount(
        &self,
        target: &ParsedSmbTarget,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> Result<(), LocalLocationFailureReason> {
        let Some(was_already_connected) = self
            .is_unc_already_connected(&target.wnet_unc, cancel.clone())
            .await
        else {
            return Err(smb_cancelled_error());
        };

        if cancel.is_cancelled() {
            return Err(smb_cancelled_error());
        }

        if let Some(mounter) = &self.smb_mounter {
            let mounter = Arc::clone(mounter);
            let target_owned = target.clone();
            let task_cancel = cancel.clone();

            // 在独立任务中运行挂载并在迟到成功且已取消时回滚断开，确保取消返回后不遗留幽灵连接。
            let mount_task = tokio::spawn(async move {
                let outcome = mounter
                    .mount_smb_target(&target_owned, allows_interaction, task_cancel.clone())
                    .await;

                if outcome.is_ok() && task_cancel.is_cancelled() {
                    if !was_already_connected {
                        mounter.disconnect_smb_target(&target_owned).await;
                    }

                    return Err(smb_cancelled_error());
                }

                outcome
            });

            return tokio::select! {
                biased;

                () = cancel.cancelled() => Err(smb_cancelled_error()),

                joined = mount_task => match joined {
                    Ok(result) => result,

                    Err(err) => Err(LocalLocationFailureReason::Smb {
                        status: -1,
                        description: format!("SMB mount worker failed: {err}"),
                    }),
                },
            };
        }

        #[cfg(windows)]
        {
            let wnet_unc = target.wnet_unc.clone();
            let username = target.username.clone();
            let task_cancel = cancel.clone();

            let mount_task = tokio::task::spawn_blocking(move || {
                let status =
                    win32::wnet_use_connection(&wnet_unc, username.as_deref(), allows_interaction);

                let unc_accessible = if matches!(
                    status,
                    WIN32_ERROR_ALREADY_ASSIGNED | WIN32_ERROR_DEVICE_ALREADY_REMEMBERED
                ) {
                    std::fs::symlink_metadata(&wnet_unc).is_ok_and(|meta| meta.is_dir())
                } else {
                    false
                };

                let outcome =
                    map_wnet_mount_status(status, unc_accessible, win32::format_win32_error);

                if outcome.is_ok() && task_cancel.is_cancelled() {
                    // 仅回滚本次新建连接，避免误断调用前早已存在的共享。
                    if !was_already_connected && status == WIN32_NO_ERROR {
                        win32::wnet_cancel_connection(&wnet_unc);
                    }

                    return Err(smb_cancelled_error());
                }

                outcome
            });

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(smb_cancelled_error()),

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
            let _ = (target, allows_interaction, cancel, was_already_connected);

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
                return Err(smb_cancelled_error());
            }

            if let Some(raw_share) = share {
                // 解析失败时绝不把原始 `raw_share` 写入错误描述，防止其中附带的 URL 口令泄露。
                let target = parse_smb_share_target(raw_share).ok_or_else(|| {
                    LocalLocationFailureReason::Smb {
                        status: i32::try_from(WIN32_ERROR_BAD_NET_NAME).unwrap_or(67),
                        description: "invalid SMB share path or URL".to_owned(),
                    }
                })?;

                self.verify_smb_target_belongs_to_host(host, &target, cancel.clone())
                    .await?;

                self.execute_smb_mount(&target, allows_interaction, cancel)
                    .await?;

                return Ok(Some(target.sanitized_share));
            }

            let Some(hostname) = self.resolve_ssh_hostname(host, cancel.clone()).await else {
                if cancel.is_cancelled() {
                    return Err(smb_cancelled_error());
                }

                return Err(LocalLocationFailureReason::Smb {
                    status: i32::try_from(WIN32_ERROR_NETWORK_UNREACHABLE).unwrap_or(1231),
                    description: "unable to resolve remote host for SMB mount".to_owned(),
                });
            };

            // 首次无共享名挂载时先复用本机已有匹配该主机的 SMB 共享连接。
            let existing_volumes = self.matching_network_volumes(host, cancel.clone()).await;

            if cancel.is_cancelled() {
                return Err(smb_cancelled_error());
            }

            for volume in existing_volumes {
                let Some((raw_server, share_name)) = parse_unc_server_and_share(&volume.remote_unc)
                else {
                    continue;
                };

                if is_ipc_share(&share_name) || is_sshfs_win_virtual_server(&raw_server) {
                    continue;
                }

                if let Some(existing_target) = parse_smb_share_target(&volume.remote_unc) {
                    return Ok(Some(existing_target.sanitized_share));
                }
            }

            // 本机尚无该主机连接时，经可扩展共享发现后端枚举服务器磁盘共享并逐一尝试连接。
            let discovered_shares = self
                .enumerate_smb_server_shares(&hostname, allows_interaction, cancel.clone())
                .await?;

            if cancel.is_cancelled() {
                return Err(smb_cancelled_error());
            }

            if discovered_shares.is_empty() {
                return Err(LocalLocationFailureReason::NotInShare);
            }

            let mut last_error: Option<LocalLocationFailureReason> = None;

            for raw_candidate in discovered_shares {
                if cancel.is_cancelled() {
                    return Err(smb_cancelled_error());
                }

                let Some(candidate) = parse_smb_share_target(&raw_candidate) else {
                    continue;
                };

                if is_ipc_share(&candidate.share) || is_sshfs_win_virtual_server(&candidate.server)
                {
                    continue;
                }

                match self
                    .execute_smb_mount(&candidate, allows_interaction, cancel.clone())
                    .await
                {
                    Ok(()) => return Ok(Some(candidate.sanitized_share)),

                    Err(err) => {
                        let is_cancel_err = matches!(
                            err,
                            LocalLocationFailureReason::Smb { status, .. }
                                if status == i32::try_from(WIN32_ERROR_CANCELLED).unwrap_or(1223)
                        );

                        if is_cancel_err || cancel.is_cancelled() {
                            return Err(err);
                        }

                        last_error = Some(err);
                    }
                }
            }

            Err(last_error.unwrap_or(LocalLocationFailureReason::NotInShare))
        })
    }

    fn mount_sshfs<'a>(
        &'a self,
        host: &'a str,
        remote_path: &'a str,
        local_folder: &'a Path,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), LocalLocationFailureReason>> {
        Box::pin(async move {
            let executable = self.effective_sshfs_executable();

            if let Some(probe) = &self.sshfs_readiness_probe {
                sshfs::run_sshfs_mount_with_readiness(
                    executable.as_deref(),
                    host,
                    remote_path,
                    local_folder,
                    allows_interaction,
                    self.callback_auth.as_ref(),
                    probe,
                    cancel,
                )
                .await
            } else {
                run_sshfs_mount(
                    executable.as_deref(),
                    host,
                    remote_path,
                    local_folder,
                    allows_interaction,
                    self.callback_auth.as_ref(),
                    cancel,
                )
                .await
            }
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

/// 跨平台判断字符串在语法上是否为 Windows 盘符根（`Z:\`、`Z:/`）、UNC 共享根（`\\server\share`）或卷 GUID 根（`\\?\Volume{GUID}\`）。
///
/// 裸盘符无根分隔符（如 `C:`）在 Windows 上表示盘符当前目录相对路径，不属于卷根，固定返回 `false`。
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

    // 处理 `\\?\Volume{GUID}\` 与 `\\?\C:\` 逐字卷根语法。
    if let Some(verbatim_rest) = path.strip_prefix(r"\\?\") {
        return is_drive_root_syntax(verbatim_rest) || is_volume_guid_root_tail(verbatim_rest);
    }

    // 处理普通 UNC 路径 `\\server\share`。
    if let Some(tail) = path.strip_prefix(r"\\") {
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

/// 返回当前平台的默认系统 `ssh` 可执行文件路径。
pub fn default_windows_ssh_executable() -> String {
    spooky_core::ssh::config::default_ssh_executable()
}

/// 从可能未按 2 字节对齐的 NUL 结尾 UTF-16 只读指针安全读取 `String`；空指针返回 `None`。
///
/// # Safety
/// 当 `ptr` 非空时，调用方须保证从 `ptr` 起至首个 NUL 码元（或最多 `max_units` 个 UTF-16 码元）位于同一有效可读内存对象内。
#[cfg(any(windows, test))]
pub(crate) unsafe fn read_wide_ptr_unaligned(ptr: *const u16, max_units: usize) -> Option<String> {
    if ptr.is_null() {
        return None;
    }

    let mut units = Vec::new();

    for index in 0..max_units {
        // SAFETY: 遵循调用方契约；`read_unaligned` 允许任意字节偏移而不触发对齐未定义行为。
        let unit = unsafe { ptr.add(index).read_unaligned() };

        if unit == 0 {
            break;
        }

        units.push(unit);
    }

    Some(String::from_utf16_lossy(&units))
}

/// 判断给定元数据是否表示符号链接或 Windows 重解析点（防跟随恶意外链触发 SMB NTLMv2 认证）。
pub(crate) fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        meta.file_type().is_symlink()
            || (meta.file_attributes() & WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }

    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// 解析本机目录对应的 Git 目录：逐层拒绝挂载根内的符号链接，支持普通 `.git` 目录、工作树 / 子模块 `gitdir:` 文件与裸仓库。
pub(crate) fn local_git_directory(directory: &Path, mount: &RemoteMount) -> Option<PathBuf> {
    let base_segments = relative_segments_under_mount_root(directory, &mount.local_path)?;

    // 逐层检查从挂载根到 `directory` 的每一级子目录，阻断中间目录符号链接外泄 NTLMv2 哈希。
    let verified_dir = walk_mount_dir_no_symlink(Path::new(&mount.local_path), &base_segments)?;
    let dot_git = verified_dir.join(".git");

    match std::fs::symlink_metadata(&dot_git) {
        Ok(metadata) => {
            if is_symlink_or_reparse(&metadata) {
                return None;
            }

            if metadata.is_dir() {
                return Some(dot_git);
            }

            if !metadata.is_file() {
                return None;
            }

            resolve_gitdir_pointer_file(&dot_git, &base_segments, mount)
        }

        // 仅当 `.git` 确切不存在时，才检查候选目录自身是否为裸仓库（含无软链 `HEAD`、`objects/`、`refs/`）。
        Err(err) if err.kind() == ErrorKind::NotFound => {
            is_bare_git_directory_no_symlink(&verified_dir).then_some(verified_dir)
        }

        Err(_) => None,
    }
}

/// 检查路径是否为本机挂载卷根目录（Windows 调用 Win32 `GetVolumePathNameW` 与目录重解析点判定，Unix 比较设备号）。
pub(crate) fn probe_volume_root(folder: &Path) -> bool {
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

/// 尝试打开服务器共享枚举句柄：首次未就绪时建立服务器会话并复检取消令牌，
/// 若中途取消且本次新建了会话（`NO_ERROR`）则立即回滚断开并提前退出，避免残留冲突凭据会话与多余二次枚举。
#[cfg(any(windows, test))]
pub(crate) fn open_server_share_enum_with_cancel<H, FOpen, FConnect, FCancel>(
    cancel: &CancelToken,
    mut open_enum: FOpen,
    mut connect_session: FConnect,
    mut cancel_session: FCancel,
) -> Result<(H, bool), u32>
where
    FOpen: FnMut() -> Result<H, u32>,
    FConnect: FnMut() -> u32,
    FCancel: FnMut(),
{
    if cancel.is_cancelled() {
        return Err(WIN32_ERROR_CANCELLED);
    }

    if let Ok(handle) = open_enum() {
        if cancel.is_cancelled() {
            drop(handle);
            return Err(WIN32_ERROR_CANCELLED);
        }

        return Ok((handle, false));
    }

    if cancel.is_cancelled() {
        return Err(WIN32_ERROR_CANCELLED);
    }

    let connect_status = connect_session();
    let created_session = connect_status == WIN32_NO_ERROR;

    if cancel.is_cancelled() {
        if created_session {
            cancel_session();
        }

        return Err(WIN32_ERROR_CANCELLED);
    }

    if !created_session
        && connect_status != WIN32_ERROR_ALREADY_ASSIGNED
        && connect_status != WIN32_ERROR_DEVICE_ALREADY_REMEMBERED
    {
        return Err(connect_status);
    }

    match open_enum() {
        Ok(handle) => {
            if cancel.is_cancelled() {
                drop(handle);

                if created_session {
                    cancel_session();
                }

                return Err(WIN32_ERROR_CANCELLED);
            }

            Ok((handle, created_session))
        }

        Err(open_status) => {
            if cancel.is_cancelled() {
                if created_session {
                    cancel_session();
                }

                return Err(WIN32_ERROR_CANCELLED);
            }

            Err(open_status)
        }
    }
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

/// 在阻塞线程池中以 `symlink_metadata` 检查本机标记文件是否可见，拒绝跟随符号链接。
async fn check_local_marker_exists_async(local_marker: &Path, cancel: CancelToken) -> bool {
    if cancel.is_cancelled() {
        return false;
    }

    let marker_owned = local_marker.to_path_buf();

    let task = tokio::task::spawn_blocking(move || {
        std::fs::symlink_metadata(&marker_owned)
            .is_ok_and(|meta| !is_symlink_or_reparse(&meta) && meta.is_file())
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

/// 外层 Future 提前 `Drop` 时触发操作取消令牌并中止转发任务的 RAII 守卫。
///
/// 不会强杀持有排他写事务的后台串行任务，确保写入结束后必定在同一通道顺序完成清理。
struct CancelOnDropGuard {
    /// 传给后台串行任务的取消令牌。
    op_cancel: CancelToken,

    /// 父取消转发任务句柄。
    forwarder: JoinHandle<()>,
}

impl CancelOnDropGuard {
    /// 构造取消守卫。
    fn new(op_cancel: CancelToken, forwarder: JoinHandle<()>) -> Self {
        Self {
            op_cancel,
            forwarder,
        }
    }
}

impl Drop for CancelOnDropGuard {
    fn drop(&mut self) {
        self.op_cancel.cancel();
        self.forwarder.abort();
    }
}

/// 在远端 Git 目录写入随机空标记文件并核对本机是否可见；若远端因权限不足或只读文件系统失败，自动回退为只读 Git 指纹核验。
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

    let probe_outcome = Arc::clone(&backend)
        .probe_marker_serialized(remote_marker, local_marker, cancel.clone())
        .await;

    match probe_outcome {
        MarkerProbeOutcome::Matched => true,
        MarkerProbeOutcome::NotMatched => false,

        MarkerProbeOutcome::ReadOnlyOrPermissionDenied => {
            verify_readonly_git_fingerprint(remote_git_dir, local_git_dir, backend, cancel).await
        }
    }
}

/// 只读仓库回退核验：经远端批量读取 `HEAD`、`packed-refs` 与 `refs/heads` 引用摘要，与本机无软链同名文件精确字节比对。
async fn verify_readonly_git_fingerprint(
    remote_git_dir: &str,
    local_git_dir: &Path,
    backend: Arc<dyn RemoteMarkerBackend>,
    cancel: CancelToken,
) -> bool {
    if cancel.is_cancelled() {
        return false;
    }

    let local_dir_owned = local_git_dir.to_path_buf();

    // 在阻塞线程池中收集本机无软链 `HEAD` 与候选引用文件清单，避免慢速 SMB I/O 阻塞异步调度器。
    let snapshot_task = tokio::task::spawn_blocking(move || {
        collect_local_readonly_fingerprint_candidates(&local_dir_owned)
    });

    let Some(local_candidates) = (tokio::select! {
        biased;

        () = cancel.cancelled() => return false,

        joined = snapshot_task => joined.ok().flatten(),
    }) else {
        return false;
    };

    let remote_paths: Vec<String> = local_candidates
        .relative_paths
        .iter()
        .map(|rel| join_remote_marker_path(remote_git_dir, rel))
        .collect();

    let Ok(remote_entries) = backend
        .read_remote_files(&remote_paths, cancel.clone())
        .await
    else {
        return false;
    };

    if cancel.is_cancelled() {
        return false;
    }

    let mut remote_by_rel: HashMap<String, Vec<u8>> = HashMap::new();

    for (remote_path, bytes) in remote_entries {
        if let Some(rel) = strip_remote_git_dir_prefix(&remote_path, remote_git_dir) {
            remote_by_rel.insert(rel.to_owned(), bytes);
        }
    }

    // 1. 远端必须存在 `HEAD` 且与本机无软链 `HEAD` 字节完全一致。
    let Some(remote_head) = remote_by_rel.get("HEAD") else {
        return false;
    };

    if remote_head.is_empty() || remote_head != &local_candidates.head_bytes {
        return false;
    }

    let mut has_high_entropy_match = is_commit_oid_head(remote_head);

    // 2. 逐项核对远端返回的每一个引用与 `packed-refs` 文件，要求本机对应无软链文件存在且字节精确一致。
    for (rel, remote_bytes) in &remote_by_rel {
        if rel == "HEAD" {
            continue;
        }

        let Some(local_bytes) = local_candidates.files.get(rel) else {
            return false;
        };

        if local_bytes != remote_bytes {
            return false;
        }

        if !remote_bytes.is_empty() {
            has_high_entropy_match = true;
        }
    }

    has_high_entropy_match
}

/// 本机只读 Git 指纹核验所需的无软链文件快照集合。
struct LocalReadonlyFingerprintSnapshot {
    /// 待同步查询远端的相对路径列表（始终含 `HEAD` 与 `packed-refs`）。
    relative_paths: Vec<String>,

    /// 本机 `HEAD` 文件原始字节。
    head_bytes: Vec<u8>,

    /// 本机已无软链读取成功的各相对路径原始内容。
    files: HashMap<String, Vec<u8>>,
}

/// 读取并解析工作树 / 子模块 `.git` 指针文件，校验其指向的目标目录落在挂载根内且逐层无符号链接。
fn resolve_gitdir_pointer_file(
    dot_git: &Path,
    base_segments: &[String],
    mount: &RemoteMount,
) -> Option<PathBuf> {
    let file = File::open(dot_git).ok()?;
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

    let target_segments = if target.starts_with('/') {
        resolve_absolute_posix_gitdir_segments(target, &mount.remote_path)?
    } else {
        join_relative_posix_segments(base_segments, target)?
    };

    walk_mount_dir_no_symlink(Path::new(&mount.local_path), &target_segments)
}

/// 收集本机 Git 目录的无软链 `HEAD`、`packed-refs` 与松散 `refs/heads/*` 快照供只读回退比对。
fn collect_local_readonly_fingerprint_candidates(
    local_git_dir: &Path,
) -> Option<LocalReadonlyFingerprintSnapshot> {
    let head_bytes = read_local_relative_file_no_symlink(
        local_git_dir,
        "HEAD",
        MAX_READONLY_FINGERPRINT_FILE_BYTES,
    )?;

    if head_bytes.is_empty() {
        return None;
    }

    let mut relative_paths = vec!["HEAD".to_owned(), "packed-refs".to_owned()];
    let mut seen_paths: HashSet<String> = relative_paths.iter().cloned().collect();
    let mut files = HashMap::new();
    files.insert("HEAD".to_owned(), head_bytes.clone());

    if let Some(packed_bytes) = read_local_relative_file_no_symlink(
        local_git_dir,
        "packed-refs",
        MAX_READONLY_FINGERPRINT_FILE_BYTES,
    ) {
        files.insert("packed-refs".to_owned(), packed_bytes);
    }

    // 若 `HEAD` 为符号引用（`ref: refs/...`），将该引用路径加入必查列表。
    if let Some(symref) = parse_symbolic_head_ref(&head_bytes)
        && seen_paths.insert(symref.clone())
    {
        if let Some(ref_bytes) = read_local_relative_file_no_symlink(
            local_git_dir,
            &symref,
            MAX_READONLY_FINGERPRINT_FILE_BYTES,
        ) {
            files.insert(symref.clone(), ref_bytes);
        }

        relative_paths.push(symref);
    }

    // 安全扫描本机 `refs/heads` 下的无软链松散分支文件，补充高熵提交哈希样本。
    let mut scanned_refs = Vec::new();
    collect_loose_head_refs_no_symlink(local_git_dir, "refs/heads", 0, &mut scanned_refs);
    scanned_refs.sort();

    for rel in scanned_refs {
        if !seen_paths.insert(rel.clone()) {
            continue;
        }

        if let Some(ref_bytes) = read_local_relative_file_no_symlink(
            local_git_dir,
            &rel,
            MAX_READONLY_FINGERPRINT_FILE_BYTES,
        ) {
            files.insert(rel.clone(), ref_bytes);
            relative_paths.push(rel);
        }
    }

    Some(LocalReadonlyFingerprintSnapshot {
        relative_paths,
        head_bytes,
        files,
    })
}

/// 递归扫描本机 `<git_dir>/refs/heads` 下的无软链松散引用文件，受深度与数量双上限约束。
fn collect_loose_head_refs_no_symlink(
    local_git_dir: &Path,
    relative_dir: &str,
    depth: usize,
    out: &mut Vec<String>,
) {
    if depth >= MAX_READONLY_REF_SCAN_DEPTH || out.len() >= MAX_READONLY_REF_SCAN_FILES {
        return;
    }

    let segments: Vec<String> = relative_dir.split('/').map(str::to_owned).collect();

    let Some(dir_path) = walk_mount_dir_no_symlink(local_git_dir, &segments) else {
        return;
    };

    let Ok(read_dir) = std::fs::read_dir(&dir_path) else {
        return;
    };

    let mut names: Vec<String> = read_dir
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_safe_windows_relative_segment(name))
        .collect();

    names.sort();

    for name in names {
        if out.len() >= MAX_READONLY_REF_SCAN_FILES {
            break;
        }

        let child_path = dir_path.join(&name);

        let Ok(meta) = std::fs::symlink_metadata(&child_path) else {
            continue;
        };

        if is_symlink_or_reparse(&meta) {
            continue;
        }

        let child_rel = format!("{relative_dir}/{name}");

        if meta.is_file() {
            out.push(child_rel);
        } else if meta.is_dir() {
            collect_loose_head_refs_no_symlink(local_git_dir, &child_rel, depth + 1, out);
        }
    }
}

/// 检查本机目录自身是否满足裸仓库特征（无软链普通文件 `HEAD` + 无软链目录 `objects` 与 `refs`）。
fn is_bare_git_directory_no_symlink(dir: &Path) -> bool {
    let head_ok = std::fs::symlink_metadata(dir.join("HEAD"))
        .is_ok_and(|meta| !is_symlink_or_reparse(&meta) && meta.is_file());

    let objects_ok = std::fs::symlink_metadata(dir.join("objects"))
        .is_ok_and(|meta| !is_symlink_or_reparse(&meta) && meta.is_dir());

    let refs_ok = std::fs::symlink_metadata(dir.join("refs"))
        .is_ok_and(|meta| !is_symlink_or_reparse(&meta) && meta.is_dir());

    head_ok && objects_ok && refs_ok
}

/// 从 `mount_root` 出发逐层拼接 `segments` 并使用 `symlink_metadata` 校验每一级均为非软链真目录。
fn walk_mount_dir_no_symlink(mount_root: &Path, segments: &[String]) -> Option<PathBuf> {
    let mut current = mount_root.to_path_buf();

    for segment in segments {
        if !is_safe_windows_relative_segment(segment) {
            return None;
        }

        current.push(segment);

        let meta = std::fs::symlink_metadata(&current).ok()?;

        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            return None;
        }
    }

    Some(current)
}

/// 逐层校验 `local_git_dir` 下的相对 POSIX 路径无任何符号链接或重解析点，并在字节上限内读取文件内容。
fn read_local_relative_file_no_symlink(
    local_git_dir: &Path,
    relative_posix_path: &str,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    let segments: Vec<&str> = relative_posix_path.split('/').collect();

    if segments.is_empty()
        || !segments
            .iter()
            .all(|seg| is_safe_windows_relative_segment(seg))
    {
        return None;
    }

    let mut current = local_git_dir.to_path_buf();

    for (idx, segment) in segments.iter().enumerate() {
        current.push(segment);

        let meta = std::fs::symlink_metadata(&current).ok()?;

        if is_symlink_or_reparse(&meta) {
            return None;
        }

        let is_last = idx + 1 == segments.len();

        if is_last {
            if !meta.is_file() || meta.len() > max_bytes {
                return None;
            }
        } else if !meta.is_dir() {
            return None;
        }
    }

    let file = File::open(&current).ok()?;
    let mut data = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut data).ok()?;

    if data.len() as u64 > max_bytes {
        return None;
    }

    Some(data)
}

/// 计算 `directory` 相对于 `mount_root` 的安全路径段列表；若词法上越出挂载根或含非法段则返回 `None`。
fn relative_segments_under_mount_root(directory: &Path, mount_root: &str) -> Option<Vec<String>> {
    if let Ok(rel) = directory.strip_prefix(Path::new(mount_root)) {
        let mut segments = Vec::new();

        for component in rel.components() {
            match component {
                Component::CurDir => continue,

                Component::ParentDir => {
                    segments.pop()?;
                }

                Component::Normal(part) => {
                    let text = part.to_str()?;

                    if !is_safe_windows_relative_segment(text) {
                        return None;
                    }

                    segments.push(text.to_owned());
                }

                Component::RootDir | Component::Prefix(_) => return None,
            }
        }

        return Some(segments);
    }

    // 回退按 Windows 大小写不敏感与斜杠规范化规则剥离挂载根前缀。
    let dir_norm = normalize_windows_compare_path(&directory.to_string_lossy());
    let root_norm = normalize_windows_compare_path(mount_root);

    if dir_norm.is_empty() || root_norm.is_empty() {
        return None;
    }

    if dir_norm.eq_ignore_ascii_case(&root_norm) {
        return Some(Vec::new());
    }

    let prefix_with_sep = format!("{root_norm}\\");

    if dir_norm.len() <= prefix_with_sep.len()
        || !dir_norm.as_bytes()[..prefix_with_sep.len()]
            .eq_ignore_ascii_case(prefix_with_sep.as_bytes())
    {
        return None;
    }

    let tail = &dir_norm[prefix_with_sep.len()..];
    let mut segments = Vec::new();

    for part in tail.split('\\') {
        match part {
            "" | "." => continue,

            ".." => {
                segments.pop()?;
            }

            segment => {
                if !is_safe_windows_relative_segment(segment) {
                    return None;
                }

                segments.push(segment.to_owned());
            }
        }
    }

    Some(segments)
}

/// 将绝对 POSIX `gitdir:` 路径经 `/` 根边界词法规范化后，换算为位于 `mount_remote_path` 之下的安全相对段列表。
fn resolve_absolute_posix_gitdir_segments(
    target: &str,
    mount_remote_path: &str,
) -> Option<Vec<String>> {
    let normalized_target = normalize_posix_absolute_path(target)?;
    let normalized_mount = normalize_posix_absolute_path(mount_remote_path)?;

    if normalized_target == normalized_mount {
        return Some(Vec::new());
    }

    let base = if normalized_mount == "/" {
        "/".to_owned()
    } else {
        format!("{normalized_mount}/")
    };

    let relative = normalized_target.strip_prefix(&base)?;
    let mut segments = Vec::new();

    for part in relative.split('/') {
        if !is_safe_windows_relative_segment(part) {
            return None;
        }

        segments.push(part.to_owned());
    }

    Some(segments)
}

/// 在挂载根 `base_segments` 边界内推演相对 POSIX `gitdir:` 路径；一旦 `..` 试图越出挂载根或遇到非法 Windows 段即返回 `None`。
fn join_relative_posix_segments(base_segments: &[String], relative: &str) -> Option<Vec<String>> {
    let bytes = relative.as_bytes();

    if relative.is_empty()
        || relative.starts_with(['/', '\\'])
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return None;
    }

    let mut segments = base_segments.to_vec();

    // 仅按 POSIX 正斜杠拆分；任何包含 `\`、`:`、`\0`、控制字符或尾随空格与点号的段一律拒绝。
    for part in relative.split('/') {
        match part {
            "" | "." => continue,

            ".." => {
                segments.pop()?;
            }

            segment => {
                if !is_safe_windows_relative_segment(segment) {
                    return None;
                }

                segments.push(segment.to_owned());
            }
        }
    }

    Some(segments)
}

/// 派生轻量任务将父 `CancelToken` 的取消信号转发给内部 `op_cancel`。
fn spawn_cancel_forwarder(parent: CancelToken, child: CancelToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        parent.cancelled().await;
        child.cancel();
    })
}

/// 构造标准的 SMB 挂载取消错误（`ERROR_CANCELLED = 1223`）。
fn smb_cancelled_error() -> LocalLocationFailureReason {
    LocalLocationFailureReason::Smb {
        status: i32::try_from(WIN32_ERROR_CANCELLED).unwrap_or(1223),
        description: "SMB mount cancelled".to_owned(),
    }
}

/// 判断 `RepositoryFileError` 是否由远端权限不足或只读文件系统引发。
fn is_readonly_or_permission_file_error(err: &RepositoryFileError) -> bool {
    is_readonly_or_permission_error_text(&err.to_string())
}

/// 判断错误文本是否表明远端写入因权限不足或只读文件系统被拒绝。
fn is_readonly_or_permission_error_text(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();

    lower.contains("read-only file system")
        || lower.contains("read only file system")
        || lower.contains("readonly")
        || lower.contains("permission denied")
        || lower.contains("access is denied")
        || lower.contains("operation not permitted")
        || lower.contains("erofs")
        || lower.contains("eacces")
        || lower.contains("eperm")
}

/// 从 `HEAD` 原始内容提取符号引用目标路径（如 `ref: refs/heads/main` → `refs/heads/main`）。
fn parse_symbolic_head_ref(head_bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(head_bytes).ok()?;
    let line = text.lines().next()?.trim_end_matches('\r');
    let target = line.strip_prefix("ref: ")?.trim();

    if target.is_empty()
        || target.starts_with('/')
        || !target.split('/').all(is_safe_windows_relative_segment)
    {
        return None;
    }

    Some(target.to_owned())
}

/// 判断 `HEAD` 原始内容是否为直接提交对象哈希（40 位 SHA-1 或 64 位 SHA-256 十六进制串）。
fn is_commit_oid_head(head_bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(head_bytes) else {
        return false;
    };

    let trimmed = text.trim();

    (trimmed.len() == 40 || trimmed.len() == 64)
        && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 从远端绝对文件路径中剥离 `remote_git_dir` 前缀以还原相对路径键。
fn strip_remote_git_dir_prefix<'a>(remote_path: &'a str, remote_git_dir: &str) -> Option<&'a str> {
    let trimmed_base = remote_git_dir.trim_end_matches(['/', '\\']);
    let rest = remote_path.strip_prefix(trimmed_base)?;
    rest.strip_prefix('/').or_else(|| rest.strip_prefix('\\'))
}

/// 在 `/` 根边界内词法规范化绝对 POSIX 路径，拒绝非绝对路径与含 NUL 字节的输入。
fn normalize_posix_absolute_path(path: &str) -> Option<String> {
    if !path.starts_with('/') || path.as_bytes().contains(&0) {
        return None;
    }

    let mut stack: Vec<&str> = Vec::new();

    for part in path.split('/') {
        match part {
            "" | "." => continue,

            ".." => {
                stack.pop();
            }

            segment => stack.push(segment),
        }
    }

    if stack.is_empty() {
        Some("/".to_owned())
    } else {
        Some(format!("/{}", stack.join("/")))
    }
}

/// 校验单个远端相对路径段是否可安全用于 Windows 本机挂载路径（拒绝 `\`、`:`、`\0`、控制字符与尾随空格 / 点号）。
fn is_safe_windows_relative_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.ends_with([' ', '.'])
        && !segment
            .bytes()
            .any(|byte| byte < 0x20 || byte == 0x7F || byte == b'\\' || byte == b':')
}

/// 检查路径是否为带根分隔符的纯 Windows 盘符根（如 `Z:\`、`Z:/`；裸盘符 `Z:` 返回 `false`）。
fn is_drive_root_syntax(path: &str) -> bool {
    let bytes = path.as_bytes();

    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2..].iter().all(|&byte| byte == b'\\' || byte == b'/')
}

/// 检查剥离 `\\?\` 后的路径尾部是否为标准卷 GUID 根（`Volume{8-4-4-4-12}\`）。
fn is_volume_guid_root_tail(tail: &str) -> bool {
    let bytes = tail.as_bytes();

    // `Volume{` (7) + 36 字符 GUID + `}` (1) + 至少 1 个路径分隔符 = 45 字节。
    if bytes.len() < 45
        || !bytes[..7].eq_ignore_ascii_case(b"Volume{")
        || bytes[43] != b'}'
        || !bytes[44..]
            .iter()
            .all(|&byte| byte == b'\\' || byte == b'/')
    {
        return false;
    }

    let guid = &bytes[7..43];

    guid.iter().enumerate().all(|(idx, &byte)| {
        if matches!(idx, 8 | 13 | 18 | 23) {
            byte == b'-'
        } else {
            byte.is_ascii_hexdigit()
        }
    })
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
