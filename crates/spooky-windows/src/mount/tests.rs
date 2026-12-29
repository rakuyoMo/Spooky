//! Windows 挂载适配器与卷变更观察器的全平台及 Windows 专项单元测试（零 `sleep` 墙钟断言）。

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spooky_core::engine::mount_state::{
    FolderProbeKind, LocalLocationFailureReason, RemoteMount, RemoteMountMethod,
};
use spooky_core::platform::{MountPort, PlatformFuture, VolumeObserverPort};
use spooky_core::runtime::CancelToken;
use tokio::net::TcpListener;
use tokio::sync::Notify;

use super::*;

/// 测试临时目录唯一自增计数器。
static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 自动清理的测试临时目录守卫。
struct TempDirGuard {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempDirGuard {
    /// 在系统临时目录下创建隔离的唯一临时目录。
    fn new(prefix: &str) -> Self {
        let id = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("spooky-win-mount-{prefix}-{pid}-{id}"));
        std::fs::create_dir_all(&path).expect("create temp test dir");

        // 统一解析顶层符号链接（如 macOS `/var` -> `/private/var`），与 Git 输出保持一致。
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        Self { path: canonical }
    }

    /// 返回临时目录路径引用。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 静态注入的网络卷发现测试桩。
struct StaticVolumeDiscovery {
    /// 预置返回的已挂载网络卷列表。
    volumes: Vec<MountedNetworkVolume>,
}

impl NetworkVolumeDiscovery for StaticVolumeDiscovery {
    fn enumerate_network_volumes(&self) -> Vec<MountedNetworkVolume> {
        self.volumes.clone()
    }
}

/// 可配置主机映射与挂起探测行为的测试网络解析器。
struct MockHostResolver {
    /// SSH 主机别名 → `hostname` 映射表。
    ssh_hostnames: HashMap<String, String>,

    /// 主机名（小写） → IP 集合映射表。
    host_ips: HashMap<String, HashSet<IpAddr>>,

    /// 若为 `Some(true/false)` 则直接返回；若为 `None` 则永久挂起并通知 `probe_started`。
    tcp_result: Option<bool>,

    /// 当 `probe_tcp_port` 开始执行时触发的通知信号。
    probe_started: Arc<Notify>,

    /// 当 `probe_tcp_port` 收到取消令牌时置为 `true`。
    probe_cancelled: Arc<AtomicBool>,
}

impl MockHostResolver {
    /// 创建基本静态解析器。
    fn new(
        ssh_hostnames: HashMap<String, String>,
        host_ips: HashMap<String, HashSet<IpAddr>>,
        tcp_result: Option<bool>,
    ) -> Self {
        Self {
            ssh_hostnames,
            host_ips,
            tcp_result,
            probe_started: Arc::new(Notify::new()),
            probe_cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl HostNetworkResolver for MockHostResolver {
    fn resolve_ssh_hostname<'a>(
        &'a self,
        host: &'a str,
        _cancel: CancelToken,
    ) -> PlatformFuture<'a, Option<String>> {
        let mapped = self.ssh_hostnames.get(host).cloned();
        Box::pin(async move { mapped })
    }

    fn resolve_host_ips<'a>(
        &'a self,
        hostname: &'a str,
        _cancel: CancelToken,
    ) -> PlatformFuture<'a, HashSet<IpAddr>> {
        let normalized = normalize_host_for_lookup(hostname);

        let ips = if let Ok(ip) = normalized.parse::<IpAddr>() {
            HashSet::from([ip.to_canonical()])
        } else {
            self.host_ips
                .get(&normalized.to_ascii_lowercase())
                .cloned()
                .unwrap_or_default()
        };

        Box::pin(async move { ips })
    }

    fn probe_tcp_port<'a>(
        &'a self,
        _hostname: &'a str,
        _port: u16,
        _timeout: Duration,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, bool> {
        let tcp_result = self.tcp_result;
        let started = Arc::clone(&self.probe_started);
        let cancelled = Arc::clone(&self.probe_cancelled);

        Box::pin(async move {
            started.notify_one();

            if let Some(result) = tcp_result {
                return result;
            }

            cancel.cancelled().await;
            cancelled.store(true, Ordering::SeqCst);
            false
        })
    }
}

/// 可记录调用入参并返回预设结果的测试 SMB 挂载桩。
struct MockSmbMounter {
    /// 每次调用收到的 `(ParsedSmbTarget, allows_interaction)` 记录。
    calls: Mutex<Vec<(ParsedSmbTarget, bool)>>,

    /// 预置返回的挂载结果。
    result: Result<(), LocalLocationFailureReason>,
}

impl MockSmbMounter {
    /// 创建返回指定结果的测试挂载桩。
    fn new(result: Result<(), LocalLocationFailureReason>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            result,
        }
    }

    /// 取出全部已记录的调用快照。
    fn recorded_calls(&self) -> Vec<(ParsedSmbTarget, bool)> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl SmbMounter for MockSmbMounter {
    fn mount_smb_target<'a>(
        &'a self,
        target: &'a ParsedSmbTarget,
        allows_interaction: bool,
        _cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), LocalLocationFailureReason>> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((target.clone(), allows_interaction));

        let result = self.result.clone();
        Box::pin(async move { result })
    }
}

/// 本地目录映射型远端标记测试后端，支持在写入中途插入确定性同步门控以验证取消后的清理保证。
struct LocalMappedMarkerBackend {
    /// 远端 POSIX 根目录前缀（如 `"/srv"`）。
    remote_prefix: String,

    /// 对应磁盘上的真实根目录。
    disk_root: PathBuf,

    /// 查询 `resolve_remote_git_dir` 时返回的远端 Git 目录。
    remote_git_dir: String,

    /// 写入标记文件创建落盘后发出的就绪通知。
    write_created: Option<Arc<Notify>>,

    /// 写入函数等待测试释放后再返回失败结果的放行信号。
    write_release: Option<Arc<Notify>>,

    /// 若为 `true`，即使已将标记写入磁盘也在放行后模拟取消错误返回。
    fail_write_after_create: bool,

    /// 记录 `remove_marker` 调用次数。
    remove_calls: Arc<AtomicUsize>,

    /// 记录 `remove_marker` 收到的取消令牌是否处于未取消状态。
    remove_received_uncancelled_token: Arc<AtomicBool>,

    /// 可选通知：当 `remove_marker` 完成物理删除后触发，便于测试 `Drop` 守卫的异步清理。
    remove_done: Option<Arc<Notify>>,
}

impl LocalMappedMarkerBackend {
    /// 将远端 POSIX 路径映射为测试磁盘真实路径。
    fn map_to_disk(&self, remote_path: &str) -> PathBuf {
        let mount = RemoteMount::new(
            self.remote_prefix.clone(),
            self.disk_root.to_string_lossy().into_owned(),
        );

        let mapped = mount
            .local_path_for(remote_path)
            .expect("remote path inside mapped disk root");

        PathBuf::from(mapped)
    }
}

impl RemoteMarkerBackend for LocalMappedMarkerBackend {
    fn resolve_remote_git_dir<'a>(
        &'a self,
        _remote_path: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Option<String>> {
        let git_dir = self.remote_git_dir.clone();

        Box::pin(async move { (!cancel.is_cancelled()).then_some(git_dir) })
    }

    fn write_marker<'a>(
        &'a self,
        remote_marker_path: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), String>> {
        let disk_path = self.map_to_disk(remote_marker_path);
        let write_created = self.write_created.clone();
        let write_release = self.write_release.clone();
        let fail_after_create = self.fail_write_after_create;

        Box::pin(async move {
            std::fs::write(&disk_path, b"").map_err(|err| err.to_string())?;

            if let Some(notify) = write_created {
                notify.notify_one();
            }

            if let Some(release) = write_release {
                tokio::select! {
                    biased;

                    () = release.notified() => {}
                    () = cancel.cancelled() => {
                        return Err("simulated mid-write cancellation after remote file creation".to_owned());
                    }
                }
            }

            if fail_after_create {
                Err("simulated mid-write cancellation after remote file creation".to_owned())
            } else {
                Ok(())
            }
        })
    }

    fn remove_marker<'a>(
        &'a self,
        remote_marker_path: &'a str,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<(), String>> {
        let disk_path = self.map_to_disk(remote_marker_path);
        let remove_calls = Arc::clone(&self.remove_calls);
        let uncancelled_flag = Arc::clone(&self.remove_received_uncancelled_token);
        let remove_done = self.remove_done.clone();

        Box::pin(async move {
            remove_calls.fetch_add(1, Ordering::SeqCst);

            if !cancel.is_cancelled() {
                uncancelled_flag.store(true, Ordering::SeqCst);
            }

            if disk_path.exists() {
                std::fs::remove_file(&disk_path).map_err(|err| err.to_string())?;
            }

            if let Some(notify) = remove_done {
                notify.notify_one();
            }

            Ok(())
        })
    }
}

/// 列出指定 Git 目录内残留的 `.spooky-mount-*` 临时标记文件。
fn remaining_markers(git_dir: &Path) -> Vec<String> {
    std::fs::read_dir(git_dir)
        .expect("read git dir")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(MOUNT_MARKER_PREFIX))
        .collect()
}

#[test]
fn parse_ssh_config_hostname_extracts_valid_value_and_rejects_malformed() {
    let output = "user wgy\r\ncanonicalizehostname no\r\nhostname 10.20.30.40\r\nport 22\r\n";
    assert_eq!(
        parse_ssh_config_hostname(output),
        Some("10.20.30.40".to_owned())
    );

    assert_eq!(
        parse_ssh_config_hostname("hostname   dev.example.internal  \n"),
        Some("dev.example.internal".to_owned())
    );

    assert_eq!(
        parse_ssh_config_hostname("hostname ::1\n"),
        Some("::1".to_owned())
    );

    // 空值、缺失与包含内部空白均应返回 `None`。
    assert_eq!(parse_ssh_config_hostname("hostname   \r\n"), None);
    assert_eq!(parse_ssh_config_hostname("user wgy\nport 22\n"), None);
    assert_eq!(parse_ssh_config_hostname("hostname bad host\n"), None);
}

#[test]
fn smb_target_parsing_normalizes_unc_and_url_and_redacts_passwords() {
    // 1. 标准 UNC 与逐字 UNC。
    let unc = parse_smb_share_target(r"\\fileserver\projects\sub\repo").expect("valid unc");
    assert_eq!(unc.server, "fileserver");
    assert_eq!(unc.share, "projects");
    assert_eq!(unc.username, None);
    assert_eq!(unc.sanitized_share, r"\\fileserver\projects");
    assert_eq!(unc.wnet_unc, r"\\fileserver\projects");

    let verbatim_unc =
        parse_smb_share_target(r"\\?\UNC\fileserver\projects\").expect("valid verbatim unc");
    assert_eq!(verbatim_unc.sanitized_share, r"\\fileserver\projects");

    // 2. 带用户名与密码的 `smb://` URL：必须保留用户名供跨重启静默重挂并彻底剥离密码与多余路径。
    let url_target = parse_smb_share_target("smb://alice:Sup3rS3cr3t!@fileserver/my%20share/team")
        .expect("valid smb url");
    assert_eq!(url_target.server, "fileserver");
    assert_eq!(url_target.share, "my share");
    assert_eq!(url_target.username.as_deref(), Some("alice"));
    assert_eq!(
        url_target.sanitized_share,
        "smb://alice@fileserver/my%20share"
    );
    assert_eq!(url_target.wnet_unc, r"\\fileserver\my share");
    assert!(!url_target.sanitized_share.contains("Sup3rS3cr3t"));
    assert!(!url_target.wnet_unc.contains("Sup3rS3cr3t"));

    let url_round_trip =
        parse_smb_share_target(&url_target.sanitized_share).expect("round-trip smb url with user");
    assert_eq!(url_round_trip, url_target);

    // 3. IPv6 字面量、IPv4-mapped / IPv4-compatible IPv6 与 Zone ID 对称解析。
    let ipv6_url = parse_smb_share_target("smb://[::1]/code").expect("valid ipv6 smb url");
    assert_eq!(ipv6_url.server, "::1");
    assert_eq!(ipv6_url.share, "code");
    assert_eq!(ipv6_url.wnet_unc, r"\\--1.ipv6-literal.net\code");
    assert_eq!(ipv6_url.sanitized_share, r"\\--1.ipv6-literal.net\code");

    let round_trip = parse_smb_share_target(&ipv6_url.sanitized_share).expect("round-trip unc");
    assert_eq!(round_trip.server, "::1");
    assert_eq!(round_trip.wnet_unc, r"\\--1.ipv6-literal.net\code");

    // `smb://[fe80::1%2512]/share` 与 `\\fe80::1%12\share` 必须产出完全一致的规范目标并保留 `%12` 作用域。
    let zone_url =
        parse_smb_share_target("smb://[fe80::1%2512]/share").expect("valid ipv6 zone smb url");
    let zone_unc = parse_smb_share_target(r"\\fe80::1%12\share").expect("valid ipv6 zone unc");
    assert_eq!(zone_url, zone_unc);
    assert_eq!(zone_url.server, "fe80::1%12");
    assert_eq!(zone_url.wnet_unc, r"\\fe80--1s12.ipv6-literal.net\share");
    assert_eq!(
        zone_url.sanitized_share,
        r"\\fe80--1s12.ipv6-literal.net\share"
    );

    let zone_user_url = parse_smb_share_target("smb://alice:pwd@[fe80::1%2512]/share/extra")
        .expect("valid ipv6 zone smb url with user");
    assert_eq!(zone_user_url.server, "fe80::1%12");
    assert_eq!(
        zone_user_url.sanitized_share,
        "smb://alice@[fe80::1%2512]/share"
    );
    assert_eq!(
        parse_smb_share_target(&zone_user_url.sanitized_share).expect("round-trip ipv6 zone user"),
        zone_user_url
    );

    // IPv4-mapped IPv6 无 zone 时规范化为纯 IPv4；带合法 zone 或 IPv4-compatible IPv6 转为纯十六进制单标签（不含 `.`）。
    assert_eq!(encode_unc_host("[::ffff:192.0.2.1]"), "192.0.2.1");

    let mapped_no_zone =
        parse_smb_share_target("smb://[::ffff:192.0.2.1]/share").expect("valid ipv4-mapped url");
    assert_eq!(mapped_no_zone.server, "192.0.2.1");
    assert_eq!(mapped_no_zone.wnet_unc, r"\\192.0.2.1\share");

    let mapped_with_zone = parse_smb_share_target("smb://[::ffff:192.0.2.1%2512]/share")
        .expect("valid ipv4-mapped with zone");
    assert_eq!(
        mapped_with_zone.wnet_unc,
        r"\\0-0-0-0-0-ffff-c000-201s12.ipv6-literal.net\share"
    );
    assert!(
        !mapped_with_zone
            .wnet_unc
            .trim_start_matches(r"\\")
            .split('\\')
            .next()
            .expect("host label")
            .trim_end_matches(".ipv6-literal.net")
            .contains('.')
    );

    let compat_ipv6 =
        parse_smb_share_target("smb://[::192.0.2.1]/share").expect("valid ipv4-compatible url");
    assert_eq!(compat_ipv6.wnet_unc, r"\\--c000-201.ipv6-literal.net\share");
    assert!(
        !compat_ipv6
            .wnet_unc
            .trim_start_matches(r"\\")
            .split('\\')
            .next()
            .expect("host label")
            .trim_end_matches(".ipv6-literal.net")
            .contains('.')
    );
    assert_eq!(
        decode_ipv6_literal_host("--c000-201.ipv6-literal.net")
            .and_then(|ip| ip.parse::<Ipv6Addr>().ok()),
        "::192.0.2.1".parse::<Ipv6Addr>().ok()
    );
    assert_eq!(
        decode_ipv6_literal_host("0-0-0-0-0-ffff-c000-201s12.ipv6-literal.net"),
        Some("::ffff:192.0.2.1%12".to_owned())
    );

    assert_eq!(
        decode_ipv6_literal_host("fe80--1s12.ipv6-literal.net"),
        Some("fe80::1%12".to_owned())
    );
    assert_eq!(
        encode_unc_host("[fe80::1%12]"),
        "fe80--1s12.ipv6-literal.net"
    );
    assert_eq!(normalize_host_for_lookup("[fe80::1%eth0]"), "fe80::1%eth0");
    assert_eq!(
        format_tcp_probe_target("fe80::1%12", SMB_PORT),
        Some("[fe80::1%12]:445".to_owned())
    );

    // 4. 含多重 `@` 口令与查询串的 URL 必须保留用户名并彻底剥离口令与查询串。
    let multi_at = parse_smb_share_target("smb://user:secret@host@10.0.0.1/share?password=xyz")
        .expect("multi-at smb url");
    assert_eq!(multi_at.server, "10.0.0.1");
    assert_eq!(multi_at.share, "share");
    assert_eq!(multi_at.username.as_deref(), Some("user"));
    assert_eq!(multi_at.sanitized_share, "smb://user@10.0.0.1/share");
    assert_eq!(multi_at.wnet_unc, r"\\10.0.0.1\share");
    assert!(!multi_at.sanitized_share.contains("secret"));
    assert!(!multi_at.sanitized_share.contains("host"));
    assert!(!multi_at.sanitized_share.contains("xyz"));

    // 5. 设备命名空间、逐字本机路径、非法主机 / 共享字符、非法 Zone ID 与多字节 UTF-8 边界均须安全拒绝。
    assert!(parse_smb_share_target("").is_none());
    assert!(parse_smb_share_target("a中文共享").is_none());
    assert!(parse_smb_share_target("测试服务器名称.local").is_none());
    assert_eq!(decode_ipv6_literal_host("测试服务器名称.local"), None);
    assert_eq!(decode_ipv6_literal_host("测试中文.ipv6-literal.net"), None);
    assert_eq!(
        decode_ipv6_literal_host("fe80--1sbad.zone.ipv6-literal.net"),
        None
    );
    assert_eq!(decode_ipv6_literal_host("fe80--1s.ipv6-literal.net"), None);
    assert_eq!(
        normalize_host_for_lookup("测试服务器名称.local"),
        "测试服务器名称.local"
    );
    assert_eq!(
        encode_unc_host("测试服务器名称.local"),
        "测试服务器名称.local"
    );
    assert!(parse_smb_share_target("http://fileserver/share").is_none());
    assert!(parse_smb_share_target("smb://fileserver").is_none());
    assert!(parse_smb_share_target("smb://fileserver/").is_none());
    assert!(parse_smb_share_target("smb://./share").is_none());
    assert!(parse_smb_share_target("smb://./PhysicalDrive0").is_none());
    assert!(parse_smb_share_target("smb://../share").is_none());
    assert!(parse_smb_share_target("smb://.%2e/share").is_none());
    assert!(parse_smb_share_target("smb://user%40host/share").is_none());
    assert!(parse_smb_share_target("smb://[fe80::1%25bad.zone]/share").is_none());
    assert!(parse_smb_share_target("smb://[fe80::1%25]/share").is_none());
    assert!(parse_smb_share_target("smb://[fe80::1%25bad%20zone]/share").is_none());
    assert!(parse_smb_share_target(r"\\fe80::1%bad.zone\share").is_none());
    assert!(parse_smb_share_target(r"\\?\C:\Windows").is_none());
    assert!(parse_unc_server_and_share(r"\\?\C:\Windows").is_none());
    assert!(parse_unc_server_and_share(r"\\.\PhysicalDrive0").is_none());
    assert!(parse_unc_server_and_share("//?/C:/Windows").is_none());
    assert!(parse_unc_server_and_share("//./PhysicalDrive0").is_none());
    assert!(parse_unc_server_and_share(r"\\fileserver\C:").is_none());
    assert!(parse_unc_server_and_share(r"\\fileserver\bad*share").is_none());
    assert!(parse_unc_server_and_share(r"\\fileserver\bad?share").is_none());
    assert!(parse_smb_share_target(r"\\fileserver").is_none());
    assert!(parse_smb_share_target(r"\\fileserver\..").is_none());
    assert!(parse_smb_share_target("smb://fileserver/bad%00share").is_none());

    assert!(is_ipc_share("IPC$"));
    assert!(is_ipc_share("ipc$"));
    assert!(!is_ipc_share("projects"));
}

#[test]
fn map_wnet_mount_status_handles_success_existing_and_cancellation() {
    assert_eq!(
        map_wnet_mount_status(WIN32_NO_ERROR, false, |_| "ok".to_owned()),
        Ok(())
    );

    // 已映射复用类状态仅在 UNC 实际可访问时视作成功，否则返回结构化错误。
    for status in [
        WIN32_ERROR_ALREADY_ASSIGNED,
        WIN32_ERROR_DEVICE_ALREADY_REMEMBERED,
    ] {
        assert_eq!(
            map_wnet_mount_status(status, true, |_| "conflict".to_owned()),
            Ok(())
        );
        assert_eq!(
            map_wnet_mount_status(status, false, |_| "inaccessible".to_owned()),
            Err(LocalLocationFailureReason::Smb {
                status: status as i32,
                description: "inaccessible".to_owned(),
            })
        );
    }

    // `ERROR_SESSION_CREDENTIAL_CONFLICT (1219)` 必须始终映射为结构化错误，不可吞掉。
    assert_eq!(
        map_wnet_mount_status(WIN32_ERROR_SESSION_CREDENTIAL_CONFLICT, true, |_| {
            "session credential conflict".to_owned()
        }),
        Err(LocalLocationFailureReason::Smb {
            status: 1219,
            description: "session credential conflict".to_owned(),
        })
    );

    assert_eq!(
        map_wnet_mount_status(WIN32_ERROR_CANCELLED, true, |_| "cancelled".to_owned()),
        Err(LocalLocationFailureReason::Smb {
            status: 1223,
            description: "cancelled".to_owned(),
        })
    );
}

#[test]
fn sshfs_discovery_and_arguments_follow_priority_and_batch_rules() {
    let candidates = default_sshfs_candidates(
        Some(Path::new(r"C:\Custom\SSHFS-Win")),
        Some(r"C:\Program Files"),
        Some(r"C:\Program Files (x86)"),
    );

    assert_eq!(
        candidates,
        vec![
            PathBuf::from(r"C:\Custom\SSHFS-Win")
                .join("bin")
                .join("sshfs.exe"),
            PathBuf::from(r"C:\Custom\SSHFS-Win").join("sshfs.exe"),
            PathBuf::from(r"C:\Program Files")
                .join("SSHFS-Win")
                .join("bin")
                .join("sshfs.exe"),
            PathBuf::from(r"C:\Program Files (x86)")
                .join("SSHFS-Win")
                .join("bin")
                .join("sshfs.exe"),
        ]
    );

    // 优先命中常见安装路径，未命中时再回退 `PATH`。
    let x86_candidate = candidates[3].clone();
    let from_candidate =
        find_sshfs_executable_in(&candidates, Some(r"C:\Tools\bin"), Some(".EXE"), |path| {
            path == x86_candidate.as_path()
        });
    assert_eq!(from_candidate, Some(x86_candidate));

    let from_path = find_sshfs_executable_in(
        &candidates,
        Some(r"C:\Empty;C:\Tools\bin"),
        Some(".EXE"),
        |path| {
            path.to_string_lossy()
                .eq_ignore_ascii_case(r"C:\Tools\bin\sshfs.exe")
        },
    );
    assert_eq!(from_path, Some(PathBuf::from(r"C:\Tools\bin\sshfs.exe")));

    assert_eq!(
        find_sshfs_executable_in(&candidates, Some(r"C:\Tools\bin"), Some(".EXE"), |_| false),
        None
    );

    // 参数组装：禁用交互时附加 `-o BatchMode=yes`，允许交互时不加。
    let non_interactive = build_sshfs_arguments("prod", "/srv/repo", Path::new(r"Z:\mnt"), false);
    assert_eq!(
        non_interactive,
        vec![
            "prod:/srv/repo",
            r"Z:\mnt",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "BatchMode=yes",
        ]
    );

    let interactive = build_sshfs_arguments("prod", "/srv/repo", Path::new(r"Z:\mnt"), true);
    assert_eq!(
        interactive,
        vec![
            "prod:/srv/repo",
            r"Z:\mnt",
            "-o",
            "StrictHostKeyChecking=yes"
        ]
    );
}

#[test]
fn windows_volume_root_syntax_and_path_matching_cover_drive_unc_and_mountpoints() {
    assert!(is_windows_volume_root_syntax(r"Z:\"));
    assert!(is_windows_volume_root_syntax("Z:/"));
    assert!(is_windows_volume_root_syntax(r"\\?\Z:\"));
    assert!(is_windows_volume_root_syntax(r"\\server\share"));
    assert!(is_windows_volume_root_syntax(r"\\server\share\"));
    assert!(is_windows_volume_root_syntax(r"\\?\UNC\server\share"));
    assert!(is_windows_volume_root_syntax(r"\\?\UNC\server\share\"));
    assert!(is_windows_volume_root_syntax(
        r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"
    ));

    // 裸盘符无根分隔符（如 `Z:`）属于盘符当前目录相对路径，不属于卷根。
    assert!(!is_windows_volume_root_syntax("Z:"));
    assert!(!is_windows_volume_root_syntax(r"\\?\Z:"));
    assert!(!is_windows_volume_root_syntax(
        r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\sub"
    ));
    assert!(!is_windows_volume_root_syntax(
        r"\\?\Volume{not-a-valid-guid}\"
    ));
    assert!(!is_windows_volume_root_syntax(r"Z:\projects"));
    assert!(!is_windows_volume_root_syntax(r"\\server\share\sub"));
    assert!(!is_windows_volume_root_syntax(r"\\server"));
    assert!(!is_windows_volume_root_syntax("/Volumes/srv"));
    assert!(!is_windows_volume_root_syntax(""));

    assert!(paths_match_windows_volume_root(
        r"C:\Users\wgy\mnt\srv",
        r"C:\Users\wgy\mnt\srv\"
    ));
    assert!(paths_match_windows_volume_root(
        r"c:/users/wgy/mnt/srv/",
        r"\\?\C:\Users\wgy\mnt\srv\"
    ));
    assert!(!paths_match_windows_volume_root(
        r"C:\Users\wgy\repo",
        r"C:\"
    ));
}

#[test]
fn device_change_event_filter_matches_expected_dbt_codes() {
    assert!(should_notify_device_change(
        DBT_DEVICEARRIVAL,
        Some(DBT_DEVTYP_VOLUME)
    ));
    assert!(should_notify_device_change(
        DBT_DEVICEREMOVECOMPLETE,
        Some(DBT_DEVTYP_VOLUME)
    ));

    // `DBT_DEVNODES_CHANGED`、缺少设备头或非卷设备类型（如接口类 `5`）必须全部过滤。
    assert!(!should_notify_device_change(DBT_DEVNODES_CHANGED, None));
    assert!(!should_notify_device_change(
        DBT_DEVNODES_CHANGED,
        Some(DBT_DEVTYP_VOLUME)
    ));
    assert!(!should_notify_device_change(DBT_DEVICEARRIVAL, None));
    assert!(!should_notify_device_change(DBT_DEVICEARRIVAL, Some(5)));
    assert!(!should_notify_device_change(
        DBT_DEVICEREMOVECOMPLETE,
        Some(3)
    ));
    assert!(!should_notify_device_change(0x0018, None));
    assert!(!should_notify_device_change(0, None));
}

#[tokio::test]
async fn tcp_probe_and_available_methods_handle_open_closed_cancel_and_sshfs() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind loopback listener");
    let open_port = listener.local_addr().expect("local addr").port();

    let closed_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind closed port");
    let closed_port = closed_listener.local_addr().expect("closed addr").port();
    drop(closed_listener);

    assert!(
        probe_tcp_port(
            "127.0.0.1",
            open_port,
            Duration::from_secs(2),
            CancelToken::new(),
        )
        .await
    );
    assert!(
        !probe_tcp_port(
            "127.0.0.1",
            closed_port,
            Duration::from_secs(2),
            CancelToken::new(),
        )
        .await
    );

    // 已取消令牌立即短路返回 `false`。
    let pre_cancelled = CancelToken::new();
    pre_cancelled.cancel();
    assert!(
        !probe_tcp_port(
            "127.0.0.1",
            open_port,
            Duration::from_secs(2),
            pre_cancelled
        )
        .await
    );

    // 组合 `sshfs` 与回环 SMB 端口探测结果。
    let temp = TempDirGuard::new("avail");
    let fake_sshfs = temp.path().join("sshfs.exe");
    std::fs::write(&fake_sshfs, b"stub").expect("create fake sshfs");

    let mut ssh_hostnames = HashMap::new();
    ssh_hostnames.insert("box".to_owned(), "127.0.0.1".to_owned());

    let resolver = Arc::new(MockHostResolver::new(
        ssh_hostnames.clone(),
        HashMap::new(),
        Some(true),
    ));

    let both = WindowsMountAdapter::new()
        .with_host_resolver(resolver)
        .with_sshfs_executable(Some(fake_sshfs.clone()));

    let methods = both.available_methods("box", CancelToken::new()).await;
    assert_eq!(
        methods,
        HashSet::from([RemoteMountMethod::Smb, RemoteMountMethod::Sshfs])
    );

    // 中途取消挂起中的 SMB 探测：使用 `Notify` 确定性同步，绝不依赖 `sleep`。
    let hanging_resolver = Arc::new(MockHostResolver::new(ssh_hostnames, HashMap::new(), None));
    let probe_started = Arc::clone(&hanging_resolver.probe_started);
    let probe_cancelled = Arc::clone(&hanging_resolver.probe_cancelled);

    let cancel_adapter = Arc::new(
        WindowsMountAdapter::new()
            .with_host_resolver(hanging_resolver)
            .with_smb_probe_config(SMB_PORT, Duration::from_secs(60))
            .with_sshfs_executable(Some(fake_sshfs)),
    );

    let cancel = CancelToken::new();
    let task_cancel = cancel.clone();
    let adapter_clone = Arc::clone(&cancel_adapter);

    let handle =
        tokio::spawn(async move { adapter_clone.available_methods("box", task_cancel).await });

    probe_started.notified().await;
    cancel.cancel();

    let cancelled_methods = handle.await.expect("join available_methods");
    assert_eq!(cancelled_methods, HashSet::from([RemoteMountMethod::Sshfs]));
    assert!(probe_cancelled.load(Ordering::SeqCst));
}

#[tokio::test]
async fn locate_mounted_verifies_worktree_gitdir_filters_hosts_and_cleans_on_cancel() {
    let temp = TempDirGuard::new("locate-mapped");
    let server_root = temp.path().join("server");
    let main_repo = server_root.join("work").join("repo");
    let main_git = main_repo.join(".git");
    let wt_git_dir = main_git.join("worktrees").join("wt-ext");
    let wt_abs_dir = server_root.join("wt-abs");
    let wt_rel_dir = server_root.join("work").join("wt-rel");
    let other_server_root = temp.path().join("other-server");

    std::fs::create_dir_all(&wt_git_dir).expect("create worktree gitdir");
    std::fs::create_dir_all(&wt_abs_dir).expect("create abs worktree");
    std::fs::create_dir_all(&wt_rel_dir).expect("create rel worktree");
    std::fs::create_dir_all(other_server_root.join("work").join("repo").join(".git"))
        .expect("create other server repo");

    // 1. 绝对 POSIX `gitdir:` 工作树文件与相对路径 `gitdir:` 工作树文件。
    std::fs::write(
        wt_abs_dir.join(".git"),
        "gitdir: /srv/work/repo/.git/worktrees/wt-ext\n",
    )
    .expect("write abs gitdir");

    std::fs::write(
        wt_rel_dir.join(".git"),
        "gitdir: ../repo/.git/worktrees/wt-ext\r\n",
    )
    .expect("write rel gitdir");

    // 配置主机 IP 映射：目标 `prod` 解析为 IPv4 `10.0.0.5`，卷 UNC 用 IPv4-mapped IPv6 `::ffff:10.0.0.5` 验证规范交集。
    let mut ssh_hostnames = HashMap::new();
    ssh_hostnames.insert("prod".to_owned(), "prod.internal".to_owned());

    let mut host_ips = HashMap::new();
    host_ips.insert(
        "prod.internal".to_owned(),
        HashSet::from([IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))]),
    );
    host_ips.insert(
        "files.prod.internal".to_owned(),
        HashSet::from([
            IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x0a00, 0x0005)).to_canonical(),
        ]),
    );
    host_ips.insert(
        "unrelated.internal".to_owned(),
        HashSet::from([IpAddr::V4(Ipv4Addr::new(10, 0, 0, 99))]),
    );

    let discovery = Arc::new(StaticVolumeDiscovery {
        volumes: vec![
            MountedNetworkVolume {
                local_root: other_server_root.to_string_lossy().into_owned(),
                remote_unc: r"\\unrelated.internal\srv".to_owned(),
            },
            MountedNetworkVolume {
                local_root: server_root.to_string_lossy().into_owned(),
                remote_unc: r"\\files.prod.internal\IPC$".to_owned(),
            },
            MountedNetworkVolume {
                local_root: server_root.to_string_lossy().into_owned(),
                remote_unc: r"\\files.prod.internal\srv".to_owned(),
            },
        ],
    });

    let adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::new(MockHostResolver::new(
            ssh_hostnames.clone(),
            host_ips.clone(),
            Some(true),
        )))
        .with_volume_discovery(discovery);

    // 验证绝对 POSIX `gitdir:` 工作树定位并清理标记。
    let abs_backend = Arc::new(LocalMappedMarkerBackend {
        remote_prefix: "/srv".to_owned(),
        disk_root: server_root.clone(),
        remote_git_dir: "/srv/work/repo/.git/worktrees/wt-ext".to_owned(),
        write_created: None,
        write_release: None,
        fail_write_after_create: false,
        remove_calls: Arc::new(AtomicUsize::new(0)),
        remove_received_uncancelled_token: Arc::new(AtomicBool::new(false)),
        remove_done: None,
    });

    let found_abs = adapter
        .locate_mounted_with_backend(
            "prod",
            "/srv/wt-abs",
            abs_backend.clone(),
            CancelToken::new(),
        )
        .await
        .expect("locate abs worktree");

    assert_eq!(found_abs.remote_path, "/srv/wt-abs");
    assert_eq!(PathBuf::from(&found_abs.local_path), wt_abs_dir);
    assert!(remaining_markers(&wt_git_dir).is_empty());
    assert_eq!(abs_backend.remove_calls.load(Ordering::SeqCst), 1);

    // 验证相对 `gitdir:` 工作树定位并清理标记。
    let rel_backend = Arc::new(LocalMappedMarkerBackend {
        remote_prefix: "/srv".to_owned(),
        disk_root: server_root.clone(),
        remote_git_dir: "/srv/work/repo/.git/worktrees/wt-ext".to_owned(),
        write_created: None,
        write_release: None,
        fail_write_after_create: false,
        remove_calls: Arc::new(AtomicUsize::new(0)),
        remove_received_uncancelled_token: Arc::new(AtomicBool::new(false)),
        remove_done: None,
    });

    let found_rel = adapter
        .locate_mounted_with_backend(
            "prod",
            "/srv/work/wt-rel",
            rel_backend.clone(),
            CancelToken::new(),
        )
        .await
        .expect("locate rel worktree");

    assert_eq!(found_rel.remote_path, "/srv/work/wt-rel");
    assert_eq!(PathBuf::from(&found_rel.local_path), wt_rel_dir);
    assert!(remaining_markers(&wt_git_dir).is_empty());

    // 2. 窄挂载卷（只挂了 `/srv/wt-abs`，不包含主仓 `.git`）无法换算绝对 `gitdir:`，应拒绝。
    let narrow_adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::new(MockHostResolver::new(
            ssh_hostnames.clone(),
            host_ips.clone(),
            Some(true),
        )))
        .with_volume_discovery(Arc::new(StaticVolumeDiscovery {
            volumes: vec![MountedNetworkVolume {
                local_root: wt_abs_dir.to_string_lossy().into_owned(),
                remote_unc: r"\\files.prod.internal\wt-abs".to_owned(),
            }],
        }));

    assert_eq!(
        narrow_adapter
            .locate_mounted_with_backend("prod", "/srv/wt-abs", abs_backend, CancelToken::new())
            .await,
        None
    );

    // 3. 确定性中途取消测试：写入刚落盘后触发调用方取消，清理仍须以全新未取消令牌执行并删除远端标记！
    let write_created = Arc::new(Notify::new());
    let write_release = Arc::new(Notify::new());
    let remove_calls = Arc::new(AtomicUsize::new(0));
    let remove_uncancelled = Arc::new(AtomicBool::new(false));

    let cancel_backend = Arc::new(LocalMappedMarkerBackend {
        remote_prefix: "/srv".to_owned(),
        disk_root: server_root.clone(),
        remote_git_dir: "/srv/work/repo/.git".to_owned(),
        write_created: Some(Arc::clone(&write_created)),
        write_release: Some(Arc::clone(&write_release)),
        fail_write_after_create: true,
        remove_calls: Arc::clone(&remove_calls),
        remove_received_uncancelled_token: Arc::clone(&remove_uncancelled),
        remove_done: None,
    });

    let caller_cancel = CancelToken::new();
    let task_cancel = caller_cancel.clone();
    let adapter_arc = Arc::new(adapter);
    let task_adapter = Arc::clone(&adapter_arc);

    let locate_handle = tokio::spawn(async move {
        task_adapter
            .locate_mounted_with_backend("prod", "/srv/work/repo", cancel_backend, task_cancel)
            .await
    });

    // 等到远端标记文件确实创建落盘后，再触发调用方取消并放行写入返回取消错误。
    write_created.notified().await;
    assert_eq!(remaining_markers(&main_git).len(), 1);

    caller_cancel.cancel();
    write_release.notify_one();

    let cancelled_result = locate_handle.await.expect("join cancelled locate");
    assert_eq!(cancelled_result, None);
    assert_eq!(remove_calls.load(Ordering::SeqCst), 1);
    assert!(remove_uncancelled.load(Ordering::SeqCst));
    assert!(remaining_markers(&main_git).is_empty());

    // 4. 确定性 Future 直接 `abort()` / `Drop` 测试：未取消令牌时强行中止任务，RAII 守卫仍须删除远端标记。
    let abort_created = Arc::new(Notify::new());
    let abort_release = Arc::new(Notify::new());
    let abort_remove_done = Arc::new(Notify::new());
    let abort_remove_calls = Arc::new(AtomicUsize::new(0));
    let abort_remove_uncancelled = Arc::new(AtomicBool::new(false));

    let abort_backend = Arc::new(LocalMappedMarkerBackend {
        remote_prefix: "/srv".to_owned(),
        disk_root: server_root.clone(),
        remote_git_dir: "/srv/work/repo/.git".to_owned(),
        write_created: Some(Arc::clone(&abort_created)),
        write_release: Some(Arc::clone(&abort_release)),
        fail_write_after_create: false,
        remove_calls: Arc::clone(&abort_remove_calls),
        remove_received_uncancelled_token: Arc::clone(&abort_remove_uncancelled),
        remove_done: Some(Arc::clone(&abort_remove_done)),
    });

    let abort_adapter = Arc::clone(&adapter_arc);
    let abort_handle = tokio::spawn(async move {
        abort_adapter
            .locate_mounted_with_backend(
                "prod",
                "/srv/work/repo",
                abort_backend,
                CancelToken::new(),
            )
            .await
    });

    abort_created.notified().await;
    assert_eq!(remaining_markers(&main_git).len(), 1);

    abort_handle.abort();
    abort_remove_done.notified().await;

    assert_eq!(abort_remove_calls.load(Ordering::SeqCst), 1);
    assert!(abort_remove_uncancelled.load(Ordering::SeqCst));
    assert!(remaining_markers(&main_git).is_empty());

    // 5. `.git` 文件安全边界：拒绝超 4 KiB、含 NUL 字节或携带 Windows 盘符逃逸的畸形 `gitdir:`。
    let mount_for_check = RemoteMount::new("/srv", server_root.to_string_lossy().into_owned());

    let oversized_dir = server_root.join("bad-oversized");
    std::fs::create_dir_all(&oversized_dir).expect("create oversized dir");
    let oversized_payload = format!("gitdir: {}\n", "a".repeat(5000));
    std::fs::write(oversized_dir.join(".git"), oversized_payload).expect("write oversized .git");
    assert_eq!(local_git_directory(&oversized_dir, &mount_for_check), None);

    let nul_dir = server_root.join("bad-nul");
    std::fs::create_dir_all(&nul_dir).expect("create nul dir");
    std::fs::write(nul_dir.join(".git"), b"gitdir: ../work/repo/.git\0tail\n")
        .expect("write nul .git");
    assert_eq!(local_git_directory(&nul_dir, &mount_for_check), None);

    let drive_escape_dir = server_root.join("bad-drive");
    std::fs::create_dir_all(&drive_escape_dir).expect("create drive escape dir");
    std::fs::write(
        drive_escape_dir.join(".git"),
        r"gitdir: C:\Windows\System32",
    )
    .expect("write drive escape .git");
    assert_eq!(
        local_git_directory(&drive_escape_dir, &mount_for_check),
        None
    );
}

#[cfg(unix)]
#[tokio::test]
async fn locate_mounted_live_git_runner_handles_repo_worktree_and_decoy() {
    use spooky_core::git::{GitRunner, GitRuntime, LocalGitSettings};
    use spooky_core::process::{EnvOverride, ProcessEnvironment};
    use std::os::unix::fs::symlink;

    let temp = TempDirGuard::new("live-git");
    let server_root = temp.path().join("server");
    let repo_dir = server_root.join("work").join("仓 库");
    let decoy_root = temp.path().join("decoy");
    let decoy_repo = decoy_root.join("work").join("仓 库");
    let worktree_dir = server_root.join("树 外");
    let mount_link = temp.path().join("mount-link");
    let direct_link = temp.path().join("direct-link");

    std::fs::create_dir_all(&repo_dir).expect("create repo dir");
    std::fs::create_dir_all(&decoy_repo).expect("create decoy repo dir");
    symlink(&server_root, &mount_link).expect("create mount symlink");
    symlink(&repo_dir, &direct_link).expect("create direct repo symlink");

    let git_env = build_isolated_test_git_env(temp.path());
    let runtime = Arc::new(GitRuntime::new());
    let settings = LocalGitSettings::default();

    let init_repo = |dir: &Path| {
        GitRunner::new_local(dir.to_string_lossy().into_owned(), Arc::clone(&runtime))
            .with_base_environment(git_env.clone())
            .with_fixed_settings(settings.clone())
    };

    let runner = init_repo(&repo_dir);
    runner
        .run(
            &[
                "-c".to_owned(),
                "init.templateDir=".to_owned(),
                "init".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "main".to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("git init main repo");

    std::fs::write(repo_dir.join("a.txt"), "hello\n").expect("write a.txt");
    runner
        .run(
            &["add".to_owned(), "a.txt".to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("git add");
    runner
        .run(
            &[
                "commit".to_owned(),
                "-q".to_owned(),
                "-m".to_owned(),
                "init".to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("git commit");

    runner
        .run(
            &[
                "worktree".to_owned(),
                "add".to_owned(),
                "-q".to_owned(),
                "--detach".to_owned(),
                worktree_dir.to_string_lossy().into_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("git worktree add");

    let decoy_runner = init_repo(&decoy_repo);
    decoy_runner
        .run(
            &[
                "-c".to_owned(),
                "init.templateDir=".to_owned(),
                "init".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "main".to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("git init decoy");

    let mut ssh_hostnames = HashMap::new();
    ssh_hostnames.insert("box".to_owned(), "127.0.0.1".to_owned());

    let resolver = Arc::new(MockHostResolver::new(
        ssh_hostnames,
        HashMap::new(),
        Some(true),
    ));

    // 1. 仅存在同名假仓库卷时核对不通过且两处 `.git` 均不留标记。
    let decoy_only = WindowsMountAdapter::new()
        .with_host_resolver(Arc::clone(&resolver) as Arc<dyn HostNetworkResolver>)
        .with_volume_discovery(Arc::new(StaticVolumeDiscovery {
            volumes: vec![MountedNetworkVolume {
                local_root: decoy_root.to_string_lossy().into_owned(),
                remote_unc: r"\\127.0.0.1\decoy".to_owned(),
            }],
        }));

    let repo_remote = repo_dir.to_string_lossy().into_owned();
    assert_eq!(
        decoy_only
            .locate_mounted("box", &repo_remote, &runner, CancelToken::new())
            .await,
        None
    );
    assert!(remaining_markers(&repo_dir.join(".git")).is_empty());
    assert!(remaining_markers(&decoy_repo.join(".git")).is_empty());

    // 2. 同时存在假卷与真卷时跳过假卷命中真卷，并支持真实工作树与直挂仓库根目录。
    let adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::clone(&resolver) as Arc<dyn HostNetworkResolver>)
        .with_volume_discovery(Arc::new(StaticVolumeDiscovery {
            volumes: vec![
                MountedNetworkVolume {
                    local_root: decoy_root.to_string_lossy().into_owned(),
                    remote_unc: r"\\127.0.0.1\decoy".to_owned(),
                },
                MountedNetworkVolume {
                    local_root: mount_link.to_string_lossy().into_owned(),
                    remote_unc: r"\\127.0.0.1\server".to_owned(),
                },
            ],
        }));

    let located_repo = adapter
        .locate_mounted("box", &repo_remote, &runner, CancelToken::new())
        .await
        .expect("locate live repo");

    assert_eq!(located_repo.remote_path, repo_remote);
    assert_eq!(
        PathBuf::from(&located_repo.local_path),
        mount_link.join("work").join("仓 库")
    );
    assert!(
        Path::new(
            &located_repo
                .local_path_for(&format!("{repo_remote}/a.txt"))
                .expect("map file")
        )
        .is_file()
    );
    assert!(remaining_markers(&repo_dir.join(".git")).is_empty());

    let wt_remote = worktree_dir.to_string_lossy().into_owned();
    let located_wt = adapter
        .locate_mounted("box", &wt_remote, &runner, CancelToken::new())
        .await
        .expect("locate live worktree");

    assert_eq!(located_wt.remote_path, wt_remote);
    assert_eq!(
        PathBuf::from(&located_wt.local_path),
        mount_link.join("树 外")
    );

    let wt_git_dir = absolute_git_dir(&runner, &wt_remote, CancelToken::new())
        .await
        .expect("query wt git dir")
        .expect("non-empty wt git dir");
    assert!(remaining_markers(Path::new(&wt_git_dir)).is_empty());

    // 3. 共享根直接指向仓库根目录（最长前缀命中 `prefix == remote_path`）同样通过核验。
    let direct_adapter = WindowsMountAdapter::new()
        .with_host_resolver(resolver)
        .with_volume_discovery(Arc::new(StaticVolumeDiscovery {
            volumes: vec![MountedNetworkVolume {
                local_root: direct_link.to_string_lossy().into_owned(),
                remote_unc: r"\\127.0.0.1\repo".to_owned(),
            }],
        }));

    let located_direct = direct_adapter
        .locate_mounted("box", &repo_remote, &runner, CancelToken::new())
        .await
        .expect("locate direct root repo");
    assert_eq!(PathBuf::from(&located_direct.local_path), direct_link);
    assert!(remaining_markers(&repo_dir.join(".git")).is_empty());

    /// 构造隔离全局配置与固定身份的测试 Git 环境变量。
    fn build_isolated_test_git_env(home: &Path) -> ProcessEnvironment {
        let mut overrides = Vec::new();

        if let Ok(path) = std::env::var("PATH") {
            overrides.push(EnvOverride {
                key: "PATH".to_owned(),
                value: Some(path),
            });
        }

        overrides.extend([
            EnvOverride {
                key: "HOME".to_owned(),
                value: Some(home.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "GIT_CONFIG_NOSYSTEM".to_owned(),
                value: Some("1".to_owned()),
            },
            EnvOverride {
                key: "GIT_CONFIG_GLOBAL".to_owned(),
                value: Some("/dev/null".to_owned()),
            },
            EnvOverride {
                key: "GIT_AUTHOR_NAME".to_owned(),
                value: Some("Spooky Tester".to_owned()),
            },
            EnvOverride {
                key: "GIT_AUTHOR_EMAIL".to_owned(),
                value: Some("tester@spooky.local".to_owned()),
            },
            EnvOverride {
                key: "GIT_COMMITTER_NAME".to_owned(),
                value: Some("Spooky Tester".to_owned()),
            },
            EnvOverride {
                key: "GIT_COMMITTER_EMAIL".to_owned(),
                value: Some("tester@spooky.local".to_owned()),
            },
        ]);

        ProcessEnvironment {
            inherit_current: false,
            overrides,
        }
    }
}

#[tokio::test]
async fn mount_smb_redacts_credentials_and_propagates_interaction_and_errors() {
    let mut ssh_hostnames = HashMap::new();
    ssh_hostnames.insert("prod".to_owned(), "fileserver".to_owned());

    let resolver = Arc::new(MockHostResolver::new(
        ssh_hostnames,
        HashMap::new(),
        Some(true),
    ));

    let ok_mounter = Arc::new(MockSmbMounter::new(Ok(())));
    let adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::clone(&resolver) as Arc<dyn HostNetworkResolver>)
        .with_smb_mounter(Arc::clone(&ok_mounter) as Arc<dyn SmbMounter>);

    let persisted = adapter
        .mount_smb(
            "prod",
            Some("smb://alice:TopSecretPass!@fileserver/projects"),
            true,
            CancelToken::new(),
        )
        .await
        .expect("mount smb should succeed");

    assert_eq!(
        persisted.as_deref(),
        Some("smb://alice@fileserver/projects")
    );

    let calls = ok_mounter.recorded_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0.username.as_deref(), Some("alice"));
    assert_eq!(calls[0].0.wnet_unc, r"\\fileserver\projects");
    assert!(calls[0].1);

    // 畸形输入附带口令时，错误信息绝不能泄露原始口令。
    let malformed = adapter
        .mount_smb(
            "prod",
            Some("smb://alice:TopSecretPass!@fileserver"),
            false,
            CancelToken::new(),
        )
        .await
        .expect_err("missing share should fail");

    match malformed {
        LocalLocationFailureReason::Smb {
            status,
            description,
        } => {
            assert_eq!(status, WIN32_ERROR_BAD_NET_NAME as i32);
            assert!(!description.contains("TopSecretPass!"));
        }

        other => panic!("unexpected failure reason: {other:?}"),
    }

    // 已取消令牌短路返回 `ERROR_CANCELLED`，不触发底层挂载调用。
    let pre_cancelled = CancelToken::new();
    pre_cancelled.cancel();

    let cancelled_err = adapter
        .mount_smb("prod", Some(r"\\fileserver\projects"), false, pre_cancelled)
        .await
        .expect_err("cancelled mount should fail");

    assert!(matches!(
        cancelled_err,
        LocalLocationFailureReason::Smb { status: 1223, .. }
    ));
    assert_eq!(ok_mounter.recorded_calls().len(), 1);

    // 用户在系统凭据框点击取消时透传 `ERROR_CANCELLED`。
    let cancel_mounter = Arc::new(MockSmbMounter::new(Err(LocalLocationFailureReason::Smb {
        status: WIN32_ERROR_CANCELLED as i32,
        description: "The operation was canceled by the user.".to_owned(),
    })));
    let cancel_adapter = WindowsMountAdapter::new()
        .with_host_resolver(resolver)
        .with_smb_mounter(cancel_mounter);

    let err = cancel_adapter
        .mount_smb(
            "prod",
            Some(r"\\fileserver\projects"),
            true,
            CancelToken::new(),
        )
        .await
        .expect_err("user cancel should fail");

    assert_eq!(
        err,
        LocalLocationFailureReason::Smb {
            status: 1223,
            description: "The operation was canceled by the user.".to_owned(),
        }
    );

    // `share: None` 在解析远端主机期间被取消时，必须返回 `ERROR_CANCELLED (1223)` 而非网络不可达。
    struct HangingSshResolver {
        started: Arc<Notify>,
    }

    impl HostNetworkResolver for HangingSshResolver {
        fn resolve_ssh_hostname<'a>(
            &'a self,
            _host: &'a str,
            cancel: CancelToken,
        ) -> PlatformFuture<'a, Option<String>> {
            let started = Arc::clone(&self.started);

            Box::pin(async move {
                started.notify_one();
                cancel.cancelled().await;
                None
            })
        }

        fn resolve_host_ips<'a>(
            &'a self,
            _hostname: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, HashSet<IpAddr>> {
            Box::pin(async { HashSet::new() })
        }

        fn probe_tcp_port<'a>(
            &'a self,
            _hostname: &'a str,
            _port: u16,
            _timeout: Duration,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, bool> {
            Box::pin(async { false })
        }
    }

    let ssh_started = Arc::new(Notify::new());
    let hanging_adapter = Arc::new(WindowsMountAdapter::new().with_host_resolver(Arc::new(
        HangingSshResolver {
            started: Arc::clone(&ssh_started),
        },
    )));

    let mid_cancel = CancelToken::new();
    let mid_task_cancel = mid_cancel.clone();
    let mount_handle = tokio::spawn(async move {
        hanging_adapter
            .mount_smb("prod", None, true, mid_task_cancel)
            .await
    });

    ssh_started.notified().await;
    mid_cancel.cancel();

    let mid_err = mount_handle
        .await
        .expect("join cancelled mount_smb")
        .expect_err("mid-cancel share:None should fail");

    assert!(matches!(
        mid_err,
        LocalLocationFailureReason::Smb { status: 1223, .. }
    ));
}

#[tokio::test]
async fn mount_sshfs_validates_inputs_and_handles_missing_and_script_exits() {
    let temp = TempDirGuard::new("sshfs");
    let mount_dir = temp.path().join("mnt");
    std::fs::create_dir_all(&mount_dir).expect("create mount dir");

    let no_sshfs = WindowsMountAdapter::new().with_sshfs_executable(None);

    let missing_err = no_sshfs
        .mount_sshfs("prod", "/srv/repo", &mount_dir, false, CancelToken::new())
        .await
        .expect_err("missing sshfs should fail");
    assert!(matches!(
        missing_err,
        LocalLocationFailureReason::Launch { .. }
    ));

    let invalid_host = no_sshfs
        .mount_sshfs(
            "-oProxyCommand=evil",
            "/srv/repo",
            &mount_dir,
            false,
            CancelToken::new(),
        )
        .await
        .expect_err("invalid host should fail");
    assert!(matches!(
        invalid_host,
        LocalLocationFailureReason::Launch { .. }
    ));

    // 本机目录为空或以 `-` 开头时必须在启动前拒绝，防止 FUSE 选项注入。
    let empty_folder = no_sshfs
        .mount_sshfs(
            "prod",
            "/srv/repo",
            Path::new(""),
            false,
            CancelToken::new(),
        )
        .await
        .expect_err("empty local folder should fail");
    assert!(matches!(
        empty_folder,
        LocalLocationFailureReason::Launch { .. }
    ));

    let dash_folder = no_sshfs
        .mount_sshfs(
            "prod",
            "/srv/repo",
            Path::new("-oProxyCommand=evil"),
            false,
            CancelToken::new(),
        )
        .await
        .expect_err("dash local folder should fail");
    assert!(matches!(
        dash_folder,
        LocalLocationFailureReason::Launch { .. }
    ));

    let relative_path = no_sshfs
        .mount_sshfs(
            "prod",
            "relative/repo",
            &mount_dir,
            false,
            CancelToken::new(),
        )
        .await
        .expect_err("relative path should fail");
    assert!(matches!(
        relative_path,
        LocalLocationFailureReason::Launch { .. }
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // 模拟 WinFsp `CREATE_NEW` 行为：空目录在启动前被让出，挂载脚本创建挂载重解析点目录后返回 0。
        let ok_script = temp.path().join("sshfs-ok.sh");
        std::fs::write(&ok_script, "#!/bin/sh\nmkdir \"$2\"\nexit 0\n").expect("write ok script");
        std::fs::set_permissions(&ok_script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod ok script");

        let ok_adapter = WindowsMountAdapter::new().with_sshfs_executable(Some(ok_script));
        ok_adapter
            .mount_sshfs("prod", "/srv/repo", &mount_dir, false, CancelToken::new())
            .await
            .expect("exit 0 should succeed");

        // 模拟 sshfs 挂载后转入后台且子进程仍持有 stderr 管道：前台以 0 退出后必须立刻返回成功，绝不挂起等待 EOF。
        let fifo_path = temp.path().join("daemon.fifo");
        let mkfifo_status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("run mkfifo");
        assert!(mkfifo_status.success());

        let daemon_script = temp.path().join("sshfs-daemon.sh");
        std::fs::write(
            &daemon_script,
            format!(
                "#!/bin/sh\nmkdir \"$2\"\n(cat < '{}' >/dev/null) &\nexit 0\n",
                fifo_path.display()
            ),
        )
        .expect("write daemon script");
        std::fs::set_permissions(&daemon_script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod daemon script");

        let daemon_adapter = WindowsMountAdapter::new().with_sshfs_executable(Some(daemon_script));
        daemon_adapter
            .mount_sshfs("prod", "/srv/repo", &mount_dir, false, CancelToken::new())
            .await
            .expect("daemonizing exit 0 should not hang on stderr");

        // 打开 FIFO 写端并立即关闭，让后台 `cat` 收到 EOF 干净退出。
        let _ = std::fs::OpenOptions::new().write(true).open(&fifo_path);

        let fail_script = temp.path().join("sshfs-fail.sh");
        std::fs::write(
            &fail_script,
            "#!/bin/sh\necho 'permission denied on remote' >&2\nexit 17\n",
        )
        .expect("write fail script");
        std::fs::set_permissions(&fail_script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fail script");

        let fail_adapter = WindowsMountAdapter::new().with_sshfs_executable(Some(fail_script));
        let err = fail_adapter
            .mount_sshfs("prod", "/srv/repo", &mount_dir, false, CancelToken::new())
            .await
            .expect_err("non-zero exit should fail");

        assert_eq!(
            err,
            LocalLocationFailureReason::Sshfs {
                status: 17,
                standard_error: "permission denied on remote".to_owned(),
            }
        );

        // 挂载失败后，先前临时让出的空目录必须被自动恢复。
        assert!(mount_dir.is_dir());
    }
}

#[test]
fn probe_folder_distinguishes_existing_dirs_files_missing_and_volume_roots() {
    let temp = TempDirGuard::new("probe");
    let sub_dir = temp.path().join("sub");
    let regular_file = temp.path().join("file.txt");
    let missing_dir = temp.path().join("does-not-exist");

    std::fs::create_dir_all(&sub_dir).expect("create sub dir");
    std::fs::write(&regular_file, b"data").expect("create regular file");

    let adapter = WindowsMountAdapter::new();

    assert!(adapter.probe_folder(&sub_dir, FolderProbeKind::DirectoryExists));
    assert!(!adapter.probe_folder(&regular_file, FolderProbeKind::DirectoryExists));
    assert!(!adapter.probe_folder(&missing_dir, FolderProbeKind::DirectoryExists));

    assert!(!adapter.probe_folder(&sub_dir, FolderProbeKind::IsVolumeRoot));
    assert!(!adapter.probe_folder(&regular_file, FolderProbeKind::IsVolumeRoot));
    assert!(!adapter.probe_folder(&missing_dir, FolderProbeKind::IsVolumeRoot));

    #[cfg(unix)]
    assert!(adapter.probe_folder(Path::new("/"), FolderProbeKind::IsVolumeRoot));

    #[cfg(windows)]
    {
        let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
        let root = PathBuf::from(format!("{system_drive}\\"));
        assert!(adapter.probe_folder(&root, FolderProbeKind::IsVolumeRoot));
    }
}

#[test]
fn volume_observer_starts_stops_idempotently_and_handles_drop() {
    let observer = WindowsVolumeObserver::new();
    let count = Arc::new(AtomicUsize::new(0));
    let count_clone = Arc::clone(&count);

    let token = observer.observe_volume_changes(Arc::new(move || {
        count_clone.fetch_add(1, Ordering::SeqCst);
    }));

    // 多次调用 `stop()` 必须幂等且不死锁。
    token.stop();
    token.stop();
    drop(token);

    // 未显式调用 `stop()` 直接 `Drop` 也必须安全退出并释放资源。
    let dropped_token = observer.observe_volume_changes(Arc::new(|| {}));
    drop(dropped_token);
}

#[cfg(windows)]
#[test]
fn windows_volume_observer_receives_wm_devicechange_and_stops_cleanly() {
    use std::sync::{Mutex as StdMutex, mpsc};

    use spooky_core::platform::VolumeObserverToken;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_DEVICECHANGE};

    use super::volume_observer::windows_impl::{WindowsVolumeObserverToken, start_observer_token};

    /// 与 Win32 `DEV_BROADCAST_VOLUME` 二进制布局一致的广播头结构，供 `wParam >= 0x8000` 跨线程内核封送使用。
    #[repr(C)]
    struct RawDevBroadcastVolume {
        /// 结构体总字节大小。
        dbcv_size: u32,

        /// 设备类型（`DBT_DEVTYP_VOLUME = 2`）。
        dbcv_devicetype: u32,

        /// 保留字段（恒为 0）。
        dbcv_reserved: u32,

        /// 逻辑驱动器位掩码。
        dbcv_unitmask: u32,

        /// 卷标志位（`DBTF_NET = 2`）。
        dbcv_flags: u16,
    }

    /// 与 Win32 `DEV_BROADCAST_OEM` 二进制布局一致的广播结构（20 字节），供 `wParam >= 0x8000` 跨线程内核封送使用。
    #[repr(C)]
    struct RawDevBroadcastOem {
        /// 标准广播头（`dbch_devicetype = 0` 即 `DBT_DEVTYP_OEM`）。
        hdr: DevBroadcastHdr,

        /// OEM 设备标识。
        dbco_identifier: u32,

        /// OEM 补充功能码。
        dbco_suppfunc: u32,
    }

    /// 与 Win32 `DEV_BROADCAST_DEVICEINTERFACE_W` 二进制布局一致的广播结构（32 字节），供 `wParam >= 0x8000` 跨线程内核封送使用。
    #[repr(C)]
    struct RawDevBroadcastDeviceInterfaceW {
        /// 结构体总字节大小。
        dbcc_size: u32,

        /// 设备类型（`DBT_DEVTYP_DEVICEINTERFACE = 5`）。
        dbcc_devicetype: u32,

        /// 保留字段（恒为 0）。
        dbcc_reserved: u32,

        /// 设备接口类 GUID（16 字节）。
        dbcc_classguid: [u8; 16],

        /// 以 NUL 结尾的宽字符设备名缓冲（含对齐补齐，总大小 32 字节无未初始化填充）。
        dbcc_name: [u16; 2],
    }

    let volume_payload = RawDevBroadcastVolume {
        dbcv_size: u32::try_from(std::mem::size_of::<RawDevBroadcastVolume>()).unwrap_or(0),
        dbcv_devicetype: 2,
        dbcv_reserved: 0,
        dbcv_unitmask: 1u32 << 25,
        dbcv_flags: 2,
    };
    let volume_lparam = (&raw const volume_payload) as isize;

    let count = Arc::new(AtomicUsize::new(0));
    let count_for_cb = Arc::clone(&count);

    let token = start_observer_token(Arc::new(move || {
        count_for_cb.fetch_add(1, Ordering::SeqCst);
    }));

    let hwnd = token.raw_hwnd().expect("hidden top-level window created");

    // 仅带 `DBT_DEVTYP_VOLUME` 广播头的卷到达与移除事件应触发回调。
    for (event, lparam) in [
        (DBT_DEVICEARRIVAL, volume_lparam),
        (DBT_DEVICEREMOVECOMPLETE, volume_lparam),
    ] {
        let before = count.load(Ordering::SeqCst);

        // SAFETY: `hwnd` 归当前活跃观察令牌所有，`volume_payload` 在整个调用期间位于当前栈帧且有效。
        let result = unsafe { SendMessageW(hwnd, WM_DEVICECHANGE, event, lparam) };
        assert_eq!(result, 1);
        assert!(count.load(Ordering::SeqCst) > before);
    }

    // `DBT_DEVNODES_CHANGED`、非卷设备类型（`DBT_DEVTYP_OEM = 0` 与 `DBT_DEVTYP_DEVICEINTERFACE = 5`）与 `DBT_CONFIGCHANGED` 必须全部过滤。
    assert_eq!(std::mem::size_of::<RawDevBroadcastOem>(), 20);
    assert_eq!(std::mem::size_of::<RawDevBroadcastDeviceInterfaceW>(), 32);

    let oem_payload = RawDevBroadcastOem {
        hdr: DevBroadcastHdr {
            dbch_size: u32::try_from(std::mem::size_of::<RawDevBroadcastOem>()).unwrap_or(0),
            dbch_devicetype: 0,
            dbch_reserved: 0,
        },
        dbco_identifier: 0,
        dbco_suppfunc: 0,
    };
    let oem_lparam = (&raw const oem_payload) as isize;

    let interface_payload = RawDevBroadcastDeviceInterfaceW {
        dbcc_size: u32::try_from(std::mem::size_of::<RawDevBroadcastDeviceInterfaceW>())
            .unwrap_or(0),
        dbcc_devicetype: 5,
        dbcc_reserved: 0,
        dbcc_classguid: [0u8; 16],
        dbcc_name: [0u16; 2],
    };
    let interface_lparam = (&raw const interface_payload) as isize;
    let before_ignored = count.load(Ordering::SeqCst);

    for (event, lparam) in [
        (DBT_DEVNODES_CHANGED, 0),
        (DBT_DEVICEARRIVAL, oem_lparam),
        (DBT_DEVICEREMOVECOMPLETE, oem_lparam),
        (DBT_DEVICEARRIVAL, interface_lparam),
        (DBT_DEVICEREMOVECOMPLETE, interface_lparam),
        (0x0018, 0),
    ] {
        // SAFETY: `hwnd` 仍有效且归当前观察令牌所有，各广播结构体均位于当前栈帧且满足 Win32 跨线程封送大小要求。
        let ignored_result = unsafe { SendMessageW(hwnd, WM_DEVICECHANGE, event, lparam) };
        assert_eq!(ignored_result, 1);
        assert_eq!(count.load(Ordering::SeqCst), before_ignored);
    }

    // 停止并同步回收后台线程后，窗口句柄已清空且不再产生任何新回调。
    token.stop();
    token.stop();
    assert!(token.raw_hwnd().is_none());

    // 在回调线程自身内部调用 `stop()` 不应触发自 `join` 死锁。
    let (self_done_tx, self_done_rx) = mpsc::channel::<()>();
    let slot: Arc<StdMutex<Option<Arc<WindowsVolumeObserverToken>>>> =
        Arc::new(StdMutex::new(None));
    let slot_for_cb = Arc::clone(&slot);

    let self_token = Arc::new(start_observer_token(Arc::new(move || {
        if let Some(tok) = slot_for_cb
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            tok.stop();
            let _ = self_done_tx.send(());
        }
    })));

    *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&self_token));

    let self_hwnd = self_token
        .raw_hwnd()
        .expect("self-stop hidden window created");

    // SAFETY: `self_hwnd` 归 `self_token` 所有，`volume_payload` 在调用期间有效。
    let self_res =
        unsafe { SendMessageW(self_hwnd, WM_DEVICECHANGE, DBT_DEVICEARRIVAL, volume_lparam) };
    assert_eq!(self_res, 1);

    self_done_rx.recv().expect("self-stop callback completed");
    self_token.stop();

    // 同一进程两个 `WindowsVolumeObserver` 并发存活时，停止第一个后第二个仍正常接收 `WM_DEVICECHANGE`。
    let count_a = Arc::new(AtomicUsize::new(0));
    let count_a_cb = Arc::clone(&count_a);
    let (tx_b, rx_b) = mpsc::channel::<()>();

    let token_a = start_observer_token(Arc::new(move || {
        count_a_cb.fetch_add(1, Ordering::SeqCst);
    }));
    let token_b = start_observer_token(Arc::new(move || {
        let _ = tx_b.send(());
    }));

    assert!(token_a.raw_hwnd().is_some());
    let hwnd_b = token_b.raw_hwnd().expect("second hidden window created");

    token_a.stop();
    assert!(token_a.raw_hwnd().is_none());
    let frozen_a = count_a.load(Ordering::SeqCst);

    // SAFETY: `hwnd_b` 仍归活跃的 `token_b` 所有，`volume_payload` 在调用期间有效。
    let res_b = unsafe { SendMessageW(hwnd_b, WM_DEVICECHANGE, DBT_DEVICEARRIVAL, volume_lparam) };
    assert_eq!(res_b, 1);

    rx_b.recv()
        .expect("second observer receives event after first stopped");
    assert_eq!(count_a.load(Ordering::SeqCst), frozen_a);
    token_b.stop();
}

#[test]
fn read_wide_ptr_unaligned_handles_odd_byte_offset_null_and_limit() {
    // 构造从奇数字节偏移（地址 % 2 == 1）开始的 UTF-16LE 缓冲区，覆盖 ASCII 与中文字符。
    let text = r"\\fileserver\共享\repo";
    let mut raw_bytes = vec![0xAAu8];

    for unit in text.encode_utf16().chain(std::iter::once(0u16)) {
        raw_bytes.extend_from_slice(&unit.to_ne_bytes());
    }

    // SAFETY: 偏移 +1 字节后指向 `raw_bytes` 内完整的 NUL 结尾 UTF-16 序列。
    let unaligned_ptr = unsafe { raw_bytes.as_ptr().add(1).cast::<u16>() };
    assert_eq!((unaligned_ptr as usize) % 2, 1);

    let decoded = unsafe { read_wide_ptr_unaligned(unaligned_ptr, 1024) };
    assert_eq!(decoded.as_deref(), Some(text));

    // 超出最大码元上限时必须截断而不越界读取。
    let limited = unsafe { read_wide_ptr_unaligned(unaligned_ptr, 4) };
    assert_eq!(limited.as_deref(), Some(r"\\fi"));

    // 空指针安全返回 `None`。
    assert_eq!(
        unsafe { read_wide_ptr_unaligned(std::ptr::null(), 16) },
        None
    );

    // 验证 `default_windows_ssh_executable` 与核心层保持一致。
    assert_eq!(
        default_windows_ssh_executable(),
        spooky_core::ssh::config::default_ssh_executable()
    );
}

#[test]
fn local_git_directory_enforces_mount_root_boundary_segments_bare_and_no_symlinks() {
    let temp = TempDirGuard::new("gitdir-boundary");
    let mount_root = temp.path().join("mount");
    let outside_git = temp.path().join("outside").join(".git");
    let main_worktree_git = mount_root
        .join("main-repo")
        .join(".git")
        .join("worktrees")
        .join("wt1");
    let repo_dir = mount_root.join("sub").join("wt");
    let mount = RemoteMount::new("/srv", mount_root.to_string_lossy().into_owned());

    std::fs::create_dir_all(&outside_git).expect("create outside git");
    std::fs::create_dir_all(&main_worktree_git).expect("create worktree gitdir");
    std::fs::create_dir_all(&repo_dir).expect("create worktree dir");

    // 1. 合法同挂载根内的相对 `gitdir:` 工作树路径应解析成功。
    std::fs::write(
        repo_dir.join(".git"),
        "gitdir: ../../main-repo/.git/worktrees/wt1\n",
    )
    .expect("write valid relative gitdir");
    assert_eq!(
        local_git_directory(&repo_dir, &mount),
        Some(main_worktree_git)
    );

    // 2. 相对或绝对 `gitdir:` 经 `..` 试图越出挂载根必须拒绝返回 `None`。
    for escaping in [
        "gitdir: ../../../outside/.git",
        "gitdir: /srv/sub/../../../outside/.git",
    ] {
        std::fs::write(repo_dir.join(".git"), format!("{escaping}\n"))
            .expect("write escaping gitdir");
        assert_eq!(
            local_git_directory(&repo_dir, &mount),
            None,
            "expected mount boundary rejection for {escaping}"
        );
    }

    // 3. 含 Windows 反斜杠、ADS 冒号或尾随空格/点号的远端相对段一律拒绝。
    let valid_target = mount_root.join("target").join(".git");
    std::fs::create_dir_all(&valid_target).expect("create target git");

    for bad_gitdir in [
        r"gitdir: ..\..\target\.git",
        "gitdir: ../../target:ads/.git",
        "gitdir: ../../target./.git",
        "gitdir: ../../target /.git",
        "gitdir: /srv/target:ads/.git",
        "gitdir: /srv/target./.git",
    ] {
        std::fs::write(repo_dir.join(".git"), format!("{bad_gitdir}\n"))
            .expect("write invalid segment gitdir");
        assert_eq!(
            local_git_directory(&repo_dir, &mount),
            None,
            "expected segment rejection for {bad_gitdir}"
        );
    }

    // 4. 裸仓库（含 `HEAD`、`objects/`、`refs/`）应识别自身为 Git 目录；若同时存在非法 `.git` 则不得误判为裸仓库。
    let bare_repo = mount_root.join("bare.git");
    std::fs::create_dir_all(bare_repo.join("objects")).expect("create bare objects");
    std::fs::create_dir_all(bare_repo.join("refs")).expect("create bare refs");
    std::fs::write(bare_repo.join("HEAD"), "ref: refs/heads/main\n").expect("write bare HEAD");
    assert_eq!(
        local_git_directory(&bare_repo, &mount),
        Some(bare_repo.clone())
    );

    std::fs::write(bare_repo.join(".git"), "malformed-dot-git\n").expect("write malformed .git");
    assert_eq!(local_git_directory(&bare_repo, &mount), None);

    // 5. 挂载根内任意中间目录、`.git` 或 `gitdir:` 目标为符号链接时一律拒绝跟随。
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let real_git = temp.path().join("external-target-git");
        std::fs::create_dir_all(&real_git).expect("create external target git");

        let symlink_dot_git_repo = mount_root.join("symlink-dotgit");
        std::fs::create_dir_all(&symlink_dot_git_repo).expect("create symlink dotgit repo");
        symlink(&real_git, symlink_dot_git_repo.join(".git")).expect("create .git symlink");
        assert_eq!(local_git_directory(&symlink_dot_git_repo, &mount), None);

        let symlink_parent_target = temp.path().join("real-parent");
        std::fs::create_dir_all(symlink_parent_target.join("repo").join(".git"))
            .expect("create real parent repo");
        symlink(&symlink_parent_target, mount_root.join("link-parent"))
            .expect("create parent symlink");
        assert_eq!(
            local_git_directory(&mount_root.join("link-parent").join("repo"), &mount),
            None
        );

        let symlink_gitdir_target_repo = mount_root.join("symlink-gitdir-target");
        std::fs::create_dir_all(&symlink_gitdir_target_repo).expect("create target repo");
        symlink(&real_git, mount_root.join("linked-gitdir")).expect("create gitdir symlink");
        std::fs::write(
            symlink_gitdir_target_repo.join(".git"),
            "gitdir: ../linked-gitdir\n",
        )
        .expect("write gitdir to symlink");
        assert_eq!(
            local_git_directory(&symlink_gitdir_target_repo, &mount),
            None
        );

        // 裸仓库内若 `HEAD` 为符号链接同样必须拒绝。
        let symlink_bare = mount_root.join("symlink-bare.git");
        let external_head = temp.path().join("external-HEAD");
        std::fs::write(&external_head, "ref: refs/heads/main\n").expect("write external HEAD");
        std::fs::create_dir_all(symlink_bare.join("objects")).expect("create symlink bare objects");
        std::fs::create_dir_all(symlink_bare.join("refs")).expect("create symlink bare refs");
        symlink(&external_head, symlink_bare.join("HEAD")).expect("create HEAD symlink");
        assert_eq!(local_git_directory(&symlink_bare, &mount), None);
    }
}

#[tokio::test]
async fn mount_smb_discovery_ownership_cancel_rollback_and_loopback_tunnel() {
    struct AdvancedHostResolver {
        ssh_hostnames: HashMap<String, String>,
        ssh_ports: HashMap<String, u16>,
        host_ips: HashMap<String, HashSet<IpAddr>>,
        queried_dns_hosts: Arc<Mutex<Vec<String>>>,
        probed_hosts: Arc<Mutex<Vec<String>>>,
    }

    impl HostNetworkResolver for AdvancedHostResolver {
        fn resolve_ssh_hostname<'a>(
            &'a self,
            host: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Option<String>> {
            let mapped = self.ssh_hostnames.get(host).cloned();
            Box::pin(async move { mapped })
        }

        fn resolve_ssh_port<'a>(
            &'a self,
            host: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Option<u16>> {
            let port = self.ssh_ports.get(host).copied().or(Some(DEFAULT_SSH_PORT));
            Box::pin(async move { port })
        }

        fn resolve_host_ips<'a>(
            &'a self,
            hostname: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, HashSet<IpAddr>> {
            self.queried_dns_hosts
                .lock()
                .unwrap()
                .push(hostname.to_owned());

            let normalized = normalize_host_for_lookup(hostname);

            let ips = if let Ok(ip) = normalized.parse::<IpAddr>() {
                HashSet::from([ip.to_canonical()])
            } else {
                self.host_ips
                    .get(&normalized.to_ascii_lowercase())
                    .cloned()
                    .unwrap_or_default()
            };

            Box::pin(async move { ips })
        }

        fn probe_tcp_port<'a>(
            &'a self,
            hostname: &'a str,
            _port: u16,
            _timeout: Duration,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, bool> {
            self.probed_hosts.lock().unwrap().push(hostname.to_owned());
            Box::pin(async { true })
        }
    }

    struct ControllableSmbMounter {
        discovered_shares: Vec<String>,
        mount_calls: Mutex<Vec<ParsedSmbTarget>>,
        disconnect_calls: Mutex<Vec<String>>,
        mount_started: Option<Arc<Notify>>,
        mount_release: Option<Arc<Notify>>,
        disconnect_done: Option<Arc<Notify>>,
    }

    impl SmbMounter for ControllableSmbMounter {
        fn mount_smb_target<'a>(
            &'a self,
            target: &'a ParsedSmbTarget,
            _allows_interaction: bool,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Result<(), LocalLocationFailureReason>> {
            self.mount_calls.lock().unwrap().push(target.clone());
            let started = self.mount_started.clone();
            let release = self.mount_release.clone();

            Box::pin(async move {
                if let Some(notify) = started {
                    notify.notify_one();
                }

                if let Some(gate) = release {
                    gate.notified().await;
                }

                Ok(())
            })
        }

        fn enumerate_server_shares<'a>(
            &'a self,
            _server_host: &'a str,
            _allows_interaction: bool,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Result<Vec<String>, LocalLocationFailureReason>> {
            let shares = self.discovered_shares.clone();
            Box::pin(async move { Ok(shares) })
        }

        fn disconnect_smb_target<'a>(
            &'a self,
            target: &'a ParsedSmbTarget,
        ) -> PlatformFuture<'a, ()> {
            self.disconnect_calls
                .lock()
                .unwrap()
                .push(target.wnet_unc.clone());

            let done = self.disconnect_done.clone();

            Box::pin(async move {
                if let Some(notify) = done {
                    notify.notify_one();
                }
            })
        }
    }

    let queried_dns = Arc::new(Mutex::new(Vec::new()));
    let probed_hosts = Arc::new(Mutex::new(Vec::new()));

    let mut ssh_hostnames = HashMap::new();
    ssh_hostnames.insert("prod".to_owned(), "prod.internal".to_owned());
    ssh_hostnames.insert("tunnel-v4".to_owned(), "127.0.0.1".to_owned());
    ssh_hostnames.insert("tunnel-v4-sub".to_owned(), "127.42.0.9".to_owned());
    ssh_hostnames.insert("tunnel-v6".to_owned(), "::1".to_owned());
    ssh_hostnames.insert("tunnel-local".to_owned(), "localhost".to_owned());
    ssh_hostnames.insert("direct-loopback".to_owned(), "127.0.0.1".to_owned());
    ssh_hostnames.insert("custom-port-remote".to_owned(), "10.0.0.5".to_owned());
    ssh_hostnames.insert("linklocal".to_owned(), "fe80::1%12".to_owned());

    let mut ssh_ports = HashMap::new();
    ssh_ports.insert("tunnel-v4".to_owned(), 2222);
    ssh_ports.insert("tunnel-v4-sub".to_owned(), 2200);
    ssh_ports.insert("tunnel-v6".to_owned(), 2222);
    ssh_ports.insert("tunnel-local".to_owned(), 2222);
    ssh_ports.insert("direct-loopback".to_owned(), 22);
    ssh_ports.insert("custom-port-remote".to_owned(), 2222);

    let mut host_ips = HashMap::new();
    host_ips.insert(
        "prod.internal".to_owned(),
        HashSet::from([IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))]),
    );
    host_ips.insert(
        "alias-ip.internal".to_owned(),
        HashSet::from([IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))]),
    );
    host_ips.insert(
        "evil.example".to_owned(),
        HashSet::from([IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9))]),
    );

    let resolver = Arc::new(AdvancedHostResolver {
        ssh_hostnames,
        ssh_ports,
        host_ips,
        queried_dns_hosts: Arc::clone(&queried_dns),
        probed_hosts: Arc::clone(&probed_hosts),
    });

    // 1. 回环 SSH 隧道（回环地址 + 非 22 端口）必须跳过 TCP 445 探测；非隧道场景照常探测。
    let tunnel_adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::clone(&resolver) as Arc<dyn HostNetworkResolver>)
        .with_sshfs_executable(None);

    for tunnel_alias in ["tunnel-v4", "tunnel-v4-sub", "tunnel-v6", "tunnel-local"] {
        let methods = tunnel_adapter
            .available_methods(tunnel_alias, CancelToken::new())
            .await;
        assert!(
            !methods.contains(&RemoteMountMethod::Smb),
            "loopback SSH tunnel {tunnel_alias} must skip SMB 445 probe"
        );
    }

    assert!(probed_hosts.lock().unwrap().is_empty());

    assert!(
        tunnel_adapter
            .available_methods("direct-loopback", CancelToken::new())
            .await
            .contains(&RemoteMountMethod::Smb)
    );
    assert!(
        tunnel_adapter
            .available_methods("custom-port-remote", CancelToken::new())
            .await
            .contains(&RemoteMountMethod::Smb)
    );
    assert_eq!(
        parse_ssh_config_port("hostname 127.0.0.1\r\nport 2222\r\n"),
        Some(2222)
    );
    assert!(is_loopback_host("127.99.1.2"));
    assert!(is_loopback_host("[::1]"));
    assert!(is_loopback_host("localhost."));
    assert!(!is_loopback_host("10.0.0.5"));

    // 2. `share: Some` 主机归属校验：拒绝跨主机重定向与虚拟 `sshfs.kr`，放行同 IP 别名。
    let empty_mounter = Arc::new(ControllableSmbMounter {
        discovered_shares: Vec::new(),
        mount_calls: Mutex::new(Vec::new()),
        disconnect_calls: Mutex::new(Vec::new()),
        mount_started: None,
        mount_release: None,
        disconnect_done: None,
    });

    let ownership_adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::clone(&resolver) as Arc<dyn HostNetworkResolver>)
        .with_smb_mounter(Arc::clone(&empty_mounter) as Arc<dyn SmbMounter>);

    assert!(
        ownership_adapter
            .mount_smb(
                "prod",
                Some(r"\\evil.example\share"),
                true,
                CancelToken::new()
            )
            .await
            .is_err()
    );
    assert!(
        ownership_adapter
            .mount_smb(
                "prod",
                Some(r"\\sshfs.kr\alice@prod"),
                true,
                CancelToken::new(),
            )
            .await
            .is_err()
    );
    assert!(empty_mounter.mount_calls.lock().unwrap().is_empty());
    assert!(
        !queried_dns
            .lock()
            .unwrap()
            .iter()
            .any(|h| h.eq_ignore_ascii_case("sshfs.kr"))
    );

    let same_ip_res = ownership_adapter
        .mount_smb(
            "prod",
            Some(r"\\alias-ip.internal\code"),
            true,
            CancelToken::new(),
        )
        .await
        .expect("matching IP host should pass ownership verification");
    assert_eq!(same_ip_res.as_deref(), Some(r"\\alias-ip.internal\code"));

    // 链路本地 IPv6 必须要求 `%zone` 一致：相同 `%12` 放行，冲突 `%99` 拒绝。
    let same_zone = ownership_adapter
        .mount_smb(
            "linklocal",
            Some("smb://alice:secret@[fe80::1%2512]/code"),
            true,
            CancelToken::new(),
        )
        .await
        .expect("same IPv6 zone should pass ownership verification");
    assert_eq!(
        same_zone.as_deref(),
        Some("smb://alice@[fe80::1%2512]/code")
    );

    assert!(
        ownership_adapter
            .mount_smb(
                "linklocal",
                Some("smb://alice:secret@[fe80::1%2599]/code"),
                true,
                CancelToken::new(),
            )
            .await
            .is_err()
    );

    // 3. `share: None` 闭环：先复用已有匹配 SMB 卷，无已有卷时通过后端枚举发现并连接，空列表报 `NotInShare`。
    let empty_err = ownership_adapter
        .mount_smb("prod", None, true, CancelToken::new())
        .await
        .expect_err("no shares should report NotInShare");
    assert_eq!(empty_err, LocalLocationFailureReason::NotInShare);

    let reuse_adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::clone(&resolver) as Arc<dyn HostNetworkResolver>)
        .with_volume_discovery(Arc::new(StaticVolumeDiscovery {
            volumes: vec![
                MountedNetworkVolume {
                    local_root: r"Y:\".to_owned(),
                    remote_unc: r"\\sshfs.kr\alice@prod!22".to_owned(),
                },
                MountedNetworkVolume {
                    local_root: r"Z:\".to_owned(),
                    remote_unc: r"\\prod.internal\existing".to_owned(),
                },
            ],
        }))
        .with_smb_mounter(Arc::clone(&empty_mounter) as Arc<dyn SmbMounter>);

    let reused = reuse_adapter
        .mount_smb("prod", None, true, CancelToken::new())
        .await
        .expect("should reuse existing matching SMB share");
    assert_eq!(reused.as_deref(), Some(r"\\prod.internal\existing"));

    let discover_mounter = Arc::new(ControllableSmbMounter {
        discovered_shares: vec![
            r"\\prod.internal\IPC$".to_owned(),
            r"\\prod.internal\projects".to_owned(),
        ],
        mount_calls: Mutex::new(Vec::new()),
        disconnect_calls: Mutex::new(Vec::new()),
        mount_started: None,
        mount_release: None,
        disconnect_done: None,
    });

    let discover_adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::clone(&resolver) as Arc<dyn HostNetworkResolver>)
        .with_smb_mounter(Arc::clone(&discover_mounter) as Arc<dyn SmbMounter>);

    let discovered = discover_adapter
        .mount_smb("prod", None, true, CancelToken::new())
        .await
        .expect("should connect discovered disk share");
    assert_eq!(discovered.as_deref(), Some(r"\\prod.internal\projects"));
    assert_eq!(discover_mounter.mount_calls.lock().unwrap().len(), 1);

    // 4. 取消回滚：调用前未连接，中途取消后迟到完成必须断开连接；调用前已连接时取消不得误断原连接。
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let disconnect_done = Arc::new(Notify::new());

    let rollback_mounter = Arc::new(ControllableSmbMounter {
        discovered_shares: Vec::new(),
        mount_calls: Mutex::new(Vec::new()),
        disconnect_calls: Mutex::new(Vec::new()),
        mount_started: Some(Arc::clone(&started)),
        mount_release: Some(Arc::clone(&release)),
        disconnect_done: Some(Arc::clone(&disconnect_done)),
    });

    let rollback_adapter = Arc::new(
        WindowsMountAdapter::new()
            .with_host_resolver(Arc::clone(&resolver) as Arc<dyn HostNetworkResolver>)
            .with_smb_mounter(Arc::clone(&rollback_mounter) as Arc<dyn SmbMounter>),
    );

    let cancel = CancelToken::new();
    let task_cancel = cancel.clone();
    let task_adapter = Arc::clone(&rollback_adapter);
    let task = tokio::spawn(async move {
        task_adapter
            .mount_smb(
                "prod",
                Some(r"\\prod.internal\new-share"),
                true,
                task_cancel,
            )
            .await
    });

    started.notified().await;
    cancel.cancel();

    let cancelled_res = task.await.expect("join mount task");
    assert!(matches!(
        cancelled_res,
        Err(LocalLocationFailureReason::Smb { status: 1223, .. })
    ));

    // 放行阻塞中的底层挂载使其迟到返回 `Ok(())`，验证自动调用断开回滚。
    release.notify_one();
    disconnect_done.notified().await;
    assert_eq!(
        rollback_mounter.disconnect_calls.lock().unwrap().as_slice(),
        &[r"\\prod.internal\new-share".to_owned()]
    );

    // 调用前该共享早已连接时，中途取消后迟到完成不得断开原有连接。
    let pre_started = Arc::new(Notify::new());
    let pre_release = Arc::new(Notify::new());
    let pre_mounter = Arc::new(ControllableSmbMounter {
        discovered_shares: Vec::new(),
        mount_calls: Mutex::new(Vec::new()),
        disconnect_calls: Mutex::new(Vec::new()),
        mount_started: Some(Arc::clone(&pre_started)),
        mount_release: Some(Arc::clone(&pre_release)),
        disconnect_done: None,
    });

    let pre_adapter = Arc::new(
        WindowsMountAdapter::new()
            .with_host_resolver(resolver)
            .with_volume_discovery(Arc::new(StaticVolumeDiscovery {
                volumes: vec![MountedNetworkVolume {
                    local_root: r"Z:\".to_owned(),
                    remote_unc: r"\\prod.internal\already-open".to_owned(),
                }],
            }))
            .with_smb_mounter(Arc::clone(&pre_mounter) as Arc<dyn SmbMounter>),
    );

    let pre_cancel = CancelToken::new();
    let pre_task_cancel = pre_cancel.clone();
    let pre_task_adapter = Arc::clone(&pre_adapter);
    let pre_task = tokio::spawn(async move {
        pre_task_adapter
            .mount_smb(
                "prod",
                Some(r"\\prod.internal\already-open"),
                true,
                pre_task_cancel,
            )
            .await
    });

    pre_started.notified().await;
    pre_cancel.cancel();
    let _ = pre_task.await.expect("join pre-connected cancel");
    pre_release.notify_one();
    tokio::task::yield_now().await;
    assert!(pre_mounter.disconnect_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sshfs_mount_enforces_interaction_empty_dir_handoff_readiness_and_virtual_unc() {
    // 1. 验证全部 SSHFS-Win 虚拟 UNC 前缀解析与 DNS 隔离（绝不查询 `sshfs.kr`）。
    assert_eq!(
        parse_sshfs_win_unc_host("sshfs", "prod"),
        Some("prod".to_owned())
    );
    assert_eq!(
        parse_sshfs_win_unc_host("sshfs.r", "alice@prod"),
        Some("prod".to_owned())
    );
    assert_eq!(
        parse_sshfs_win_unc_host("sshfs.k", "winuser=alice@prod!2222"),
        Some("prod".to_owned())
    );
    assert_eq!(
        parse_sshfs_win_unc_host("SSHFS.KR", "alice@prod.internal!22"),
        Some("prod.internal".to_owned())
    );
    assert_eq!(parse_sshfs_win_unc_host("fileserver", "prod"), None);
    assert_eq!(parse_sshfs_win_unc_host("sshfs.kr", "alice@prod!0"), None);

    struct DnsGuardResolver {
        ssh_hostnames: HashMap<String, String>,
        queried_dns: Arc<Mutex<Vec<String>>>,
    }

    impl HostNetworkResolver for DnsGuardResolver {
        fn resolve_ssh_hostname<'a>(
            &'a self,
            host: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Option<String>> {
            let mapped = self.ssh_hostnames.get(host).cloned();
            Box::pin(async move { mapped })
        }

        fn resolve_host_ips<'a>(
            &'a self,
            hostname: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, HashSet<IpAddr>> {
            self.queried_dns.lock().unwrap().push(hostname.to_owned());
            Box::pin(async { HashSet::new() })
        }

        fn probe_tcp_port<'a>(
            &'a self,
            _hostname: &'a str,
            _port: u16,
            _timeout: Duration,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, bool> {
            Box::pin(async { false })
        }
    }

    let temp = TempDirGuard::new("sshfs-full");
    let dns_log = Arc::new(Mutex::new(Vec::new()));
    let mut ssh_hostnames = HashMap::new();
    ssh_hostnames.insert("prod".to_owned(), "prod.internal".to_owned());

    let virtual_unc_adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::new(DnsGuardResolver {
            ssh_hostnames,
            queried_dns: Arc::clone(&dns_log),
        }))
        .with_volume_discovery(Arc::new(StaticVolumeDiscovery {
            volumes: vec![
                MountedNetworkVolume {
                    local_root: temp.path().join("vol-kr").to_string_lossy().into_owned(),
                    remote_unc: r"\\sshfs.kr\win=alice@prod!2222".to_owned(),
                },
                MountedNetworkVolume {
                    local_root: temp.path().join("vol-other").to_string_lossy().into_owned(),
                    remote_unc: r"\\sshfs.kr\bob@other-host".to_owned(),
                },
            ],
        }));

    let matched = virtual_unc_adapter
        .matching_volume_roots("prod", CancelToken::new())
        .await;
    assert_eq!(
        matched,
        vec![temp.path().join("vol-kr").to_string_lossy().into_owned()]
    );
    assert!(
        !dns_log
            .lock()
            .unwrap()
            .iter()
            .any(|h| is_sshfs_win_virtual_server(h))
    );

    // 2. 校验 stderr 清洗控制字符与 ANSI 转义序列并保留关键报错。
    assert_eq!(
        sshfs::sanitize_stderr_summary("\x1b[31mfatal:\x1b[0m bad\x07 host\r\nline2"),
        "fatal: bad host\nline2"
    );

    // 3. 核对交互式 `SSH_ASKPASS` 门控真值表以及非空目录 / 普通文件挂载目标拒绝（全平台生效）。
    assert!(sshfs::should_enable_sshfs_askpass(true, true));
    assert!(!sshfs::should_enable_sshfs_askpass(false, true));
    assert!(!sshfs::should_enable_sshfs_askpass(true, false));
    assert!(!sshfs::should_enable_sshfs_askpass(false, false));

    let stub_sshfs_bin = temp.path().join("stub-sshfs-bin");
    std::fs::write(&stub_sshfs_bin, b"stub").expect("write stub sshfs bin");

    let guard_adapter = WindowsMountAdapter::new()
        .with_sshfs_executable(Some(stub_sshfs_bin))
        .with_sshfs_readiness_probe(sshfs::SshfsReadinessProbe {
            max_attempts: 1,
            poll_interval: Duration::ZERO,
            is_ready: Arc::new(|_| true),
        });

    let non_empty_dir = temp.path().join("non-empty");
    std::fs::create_dir_all(&non_empty_dir).expect("create non-empty dir");
    std::fs::write(non_empty_dir.join("keep.txt"), b"keep").expect("write keep.txt");

    assert!(
        guard_adapter
            .mount_sshfs(
                "prod",
                "/srv/repo",
                &non_empty_dir,
                false,
                CancelToken::new(),
            )
            .await
            .is_err()
    );
    assert!(non_empty_dir.join("keep.txt").is_file());

    let regular_file = temp.path().join("not-a-dir");
    std::fs::write(&regular_file, b"file").expect("write file");
    assert!(
        guard_adapter
            .mount_sshfs(
                "prod",
                "/srv/repo",
                &regular_file,
                false,
                CancelToken::new(),
            )
            .await
            .is_err()
    );

    #[cfg(unix)]
    {
        use std::future::Future;
        use std::os::unix::fs::PermissionsExt;
        use std::pin::Pin;

        use spooky_core::callback::{CallbackHandler, CallbackRequest};

        struct DummyCallback;

        impl CallbackHandler for DummyCallback {
            fn handle(
                &self,
                _request: CallbackRequest,
            ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
                Box::pin(async { None })
            }
        }

        // 记录命令行参数与是否存在 `SSH_ASKPASS` 的脚本，同时校验目标路径在启动时已让出（不存在）。
        let args_log = temp.path().join("args.log");
        let askpass_log = temp.path().join("askpass.log");
        let existed_log = temp.path().join("existed.log");
        let probe_script = temp.path().join("sshfs-probe.sh");

        std::fs::write(
            &probe_script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf '%s' \"${{SSH_ASKPASS:-}}\" > '{}'\nif [ -e \"$2\" ]; then echo yes > '{}'; else echo no > '{}'; fi\nmkdir \"$2\"\nexit 0\n",
                args_log.display(),
                askpass_log.display(),
                existed_log.display(),
                existed_log.display(),
            ),
        )
        .expect("write probe script");
        std::fs::set_permissions(&probe_script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod probe script");

        let fake_callback = temp.path().join("spooky-callback");
        std::fs::write(&fake_callback, "#!/bin/sh\nexit 0\n").expect("write fake callback");
        std::fs::set_permissions(&fake_callback, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake callback");

        let empty_dir = temp.path().join("empty-target");
        std::fs::create_dir_all(&empty_dir).expect("create empty dir");

        let adapter_with_auth = WindowsMountAdapter::new()
            .with_sshfs_executable(Some(probe_script))
            .with_callback_auth(SshfsCallbackAuth {
                callback_executable: fake_callback.to_string_lossy().into_owned(),
                handler: Arc::new(DummyCallback),
            });

        // `allows_interaction == false` 时即使配置了 `callback_auth`，也必须强制 `BatchMode=yes` 且不设 `SSH_ASKPASS`。
        adapter_with_auth
            .mount_sshfs("prod", "/srv/repo", &empty_dir, false, CancelToken::new())
            .await
            .expect("non-interactive sshfs should succeed");

        let recorded_args = std::fs::read_to_string(&args_log).expect("read args log");
        let recorded_askpass = std::fs::read_to_string(&askpass_log).expect("read askpass log");
        let recorded_existed = std::fs::read_to_string(&existed_log).expect("read existed log");

        assert!(recorded_args.contains("BatchMode=yes"));
        assert!(recorded_askpass.is_empty());
        assert_eq!(recorded_existed.trim(), "no");

        // `allows_interaction == true` 且带 `callback_auth` 时进入 `SSH_ASKPASS` 会话路径（在允许本地回环绑定的环境校验不传 `BatchMode=yes`；受限沙盒下失败时自动恢复空目录）。
        let interactive_dir = temp.path().join("interactive-target");
        std::fs::create_dir_all(&interactive_dir).expect("create interactive dir");

        match adapter_with_auth
            .mount_sshfs(
                "prod",
                "/srv/repo",
                &interactive_dir,
                true,
                CancelToken::new(),
            )
            .await
        {
            Ok(()) => {
                let interactive_args =
                    std::fs::read_to_string(&args_log).expect("read interactive args");
                let interactive_askpass =
                    std::fs::read_to_string(&askpass_log).expect("read interactive askpass");

                assert!(!interactive_args.contains("BatchMode=yes"));
                assert!(!interactive_askpass.is_empty());
            }

            Err(LocalLocationFailureReason::Launch { description })
                if description.contains("callback relay listener") =>
            {
                // 确认进入交互回调初始化分支，且启动失败后原空目录已被自动恢复。
                assert!(interactive_dir.is_dir());
            }

            Err(other) => panic!("unexpected interactive sshfs failure: {other:?}"),
        }

        // 零等待就绪钩子：第 3 次就绪成功；超时后把 stderr 摘要拼入诊断消息并恢复原空目录。
        let silent_exit0 = temp.path().join("sshfs-silent0.sh");
        std::fs::write(
            &silent_exit0,
            "#!/bin/sh\necho 'winfsp mount failed lazily' >&2\nexit 0\n",
        )
        .expect("write silent0 script");
        std::fs::set_permissions(&silent_exit0, std::fs::Permissions::from_mode(0o755))
            .expect("chmod silent0");

        let checks = Arc::new(AtomicUsize::new(0));
        let checks_clone = Arc::clone(&checks);
        let delayed_ready_dir = temp.path().join("delayed-ready");
        std::fs::create_dir_all(&delayed_ready_dir).expect("create delayed dir");

        let ready_on_third = WindowsMountAdapter::new()
            .with_sshfs_executable(Some(silent_exit0.clone()))
            .with_sshfs_readiness_probe(sshfs::SshfsReadinessProbe {
                max_attempts: 5,
                poll_interval: Duration::ZERO,
                is_ready: Arc::new(move |_| checks_clone.fetch_add(1, Ordering::SeqCst) >= 2),
            });

        ready_on_third
            .mount_sshfs(
                "prod",
                "/srv/repo",
                &delayed_ready_dir,
                false,
                CancelToken::new(),
            )
            .await
            .expect("should become ready on 3rd attempt");
        assert_eq!(checks.load(Ordering::SeqCst), 3);

        let timeout_dir = temp.path().join("timeout-dir");
        std::fs::create_dir_all(&timeout_dir).expect("create timeout dir");

        let never_ready = WindowsMountAdapter::new()
            .with_sshfs_executable(Some(silent_exit0.clone()))
            .with_sshfs_readiness_probe(sshfs::SshfsReadinessProbe {
                max_attempts: 2,
                poll_interval: Duration::ZERO,
                is_ready: Arc::new(|_| false),
            });

        let timeout_err = never_ready
            .mount_sshfs("prod", "/srv/repo", &timeout_dir, false, CancelToken::new())
            .await
            .expect_err("never ready mount should fail");

        match timeout_err {
            LocalLocationFailureReason::Launch { description } => {
                assert!(description.contains("did not become ready"));
                assert!(description.contains("winfsp mount failed lazily"));
            }

            other => panic!("unexpected timeout error: {other:?}"),
        }

        // 就绪等待超时失败后，先前临时让出的空目录必须已自动恢复。
        assert!(timeout_dir.is_dir());

        // 就绪等待期间收到取消令牌时立即中止返回取消，并自动恢复原空目录。
        let cancel_wait_dir = temp.path().join("cancel-wait-dir");
        std::fs::create_dir_all(&cancel_wait_dir).expect("create cancel wait dir");
        let wait_cancel = CancelToken::new();
        let wait_cancel_trigger = wait_cancel.clone();

        let cancel_on_probe = WindowsMountAdapter::new()
            .with_sshfs_executable(Some(silent_exit0))
            .with_sshfs_readiness_probe(sshfs::SshfsReadinessProbe {
                max_attempts: 10,
                poll_interval: Duration::ZERO,
                is_ready: Arc::new(move |_| {
                    wait_cancel_trigger.cancel();
                    false
                }),
            });

        let wait_cancel_err = cancel_on_probe
            .mount_sshfs("prod", "/srv/repo", &cancel_wait_dir, false, wait_cancel)
            .await
            .expect_err("cancelled readiness wait should fail");

        assert!(matches!(
            wait_cancel_err,
            LocalLocationFailureReason::Launch { ref description }
                if description.contains("cancelled")
        ));
        assert!(cancel_wait_dir.is_dir());
    }
}

#[tokio::test]
async fn marker_probe_serializes_write_before_remove_and_supports_readonly_fallback() {
    // 1. 验证外层取消与直接 `abort()` 时，`remove_marker` 必定严格排在 `write_marker` 结束之后执行，绝不抢跑残留。
    struct OrderedMarkerBackend {
        events: Arc<Mutex<Vec<&'static str>>>,
        write_entered: Arc<Notify>,
        remove_done: Arc<Notify>,
    }

    impl RemoteMarkerBackend for OrderedMarkerBackend {
        fn resolve_remote_git_dir<'a>(
            &'a self,
            _remote_path: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Option<String>> {
            Box::pin(async { Some("/srv/repo/.git".to_owned()) })
        }

        fn write_marker<'a>(
            &'a self,
            _remote_marker_path: &'a str,
            cancel: CancelToken,
        ) -> PlatformFuture<'a, Result<(), String>> {
            let events = Arc::clone(&self.events);
            let entered = Arc::clone(&self.write_entered);

            Box::pin(async move {
                events.lock().unwrap().push("write_start");
                entered.notify_one();
                cancel.cancelled().await;
                events.lock().unwrap().push("write_end");
                Err("cancelled mid-write".to_owned())
            })
        }

        fn remove_marker<'a>(
            &'a self,
            _remote_marker_path: &'a str,
            cancel: CancelToken,
        ) -> PlatformFuture<'a, Result<(), String>> {
            let events = Arc::clone(&self.events);
            let done = Arc::clone(&self.remove_done);

            Box::pin(async move {
                assert!(!cancel.is_cancelled());
                events.lock().unwrap().push("remove_start");
                events.lock().unwrap().push("remove_end");
                done.notify_one();
                Ok(())
            })
        }
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let write_entered = Arc::new(Notify::new());
    let remove_done = Arc::new(Notify::new());
    let ordered_backend = Arc::new(OrderedMarkerBackend {
        events: Arc::clone(&events),
        write_entered: Arc::clone(&write_entered),
        remove_done: Arc::clone(&remove_done),
    });

    let temp = TempDirGuard::new("ordered-marker");
    let local_git = temp.path().join(".git");
    std::fs::create_dir_all(&local_git).expect("create local git");

    let handle = tokio::spawn({
        let local_git = local_git.clone();
        async move {
            verify_mount_marker(
                "/srv/repo/.git",
                &local_git,
                ordered_backend,
                CancelToken::new(),
            )
            .await
        }
    });

    write_entered.notified().await;
    handle.abort();
    remove_done.notified().await;

    assert_eq!(
        *events.lock().unwrap(),
        vec!["write_start", "write_end", "remove_start", "remove_end"]
    );

    // 2. 只读仓库与只读裸仓库回退核验：匹配真仓库，拒绝内容不一致或仅含默认 `HEAD` 的假仓库。
    let ro_root = temp.path().join("ro-server");
    let ro_repo = ro_root.join("repo");
    let ro_git = ro_repo.join(".git");
    let ro_bare = ro_root.join("bare.git");
    let decoy_root = temp.path().join("ro-decoy");
    let decoy_git = decoy_root.join("repo").join(".git");

    std::fs::create_dir_all(ro_git.join("refs").join("heads")).expect("create ro refs");
    std::fs::write(ro_git.join("HEAD"), "ref: refs/heads/main\n").expect("write ro HEAD");
    std::fs::write(
        ro_git.join("refs").join("heads").join("main"),
        "0123456789abcdef0123456789abcdef01234567\n",
    )
    .expect("write ro main");

    std::fs::create_dir_all(ro_bare.join("objects")).expect("create bare objects");
    std::fs::create_dir_all(ro_bare.join("refs").join("heads")).expect("create bare refs");
    std::fs::write(
        ro_bare.join("HEAD"),
        "fedcba9876543210fedcba9876543210fedcba98\n",
    )
    .expect("write bare detached HEAD");

    std::fs::create_dir_all(decoy_git.join("refs").join("heads")).expect("create decoy refs");
    std::fs::write(decoy_git.join("HEAD"), "ref: refs/heads/main\n").expect("write decoy HEAD");
    std::fs::write(
        decoy_git.join("refs").join("heads").join("main"),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
    )
    .expect("write decoy main");

    struct ReadOnlyMappedBackend {
        remote_prefix: String,
        disk_root: PathBuf,
        remote_git_dir: String,
    }

    impl RemoteMarkerBackend for ReadOnlyMappedBackend {
        fn resolve_remote_git_dir<'a>(
            &'a self,
            _remote_path: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Option<String>> {
            let dir = self.remote_git_dir.clone();
            Box::pin(async move { Some(dir) })
        }

        fn write_marker<'a>(
            &'a self,
            _remote_marker_path: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Result<(), String>> {
            Box::pin(async { Err("Read-only file system (os error 30)".to_owned()) })
        }

        fn remove_marker<'a>(
            &'a self,
            _remote_marker_path: &'a str,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn read_remote_files<'a>(
            &'a self,
            remote_paths: &'a [String],
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, RemoteFileReadResult> {
            let mount = RemoteMount::new(
                self.remote_prefix.clone(),
                self.disk_root.to_string_lossy().into_owned(),
            );
            let paths = remote_paths.to_vec();

            Box::pin(async move {
                let mut entries = Vec::new();

                for path in paths {
                    if let Some(mapped) = mount.local_path_for(&path)
                        && let Ok(bytes) = std::fs::read(&mapped)
                    {
                        entries.push((path, bytes));
                    }
                }

                Ok(entries)
            })
        }
    }

    let mut ssh_hostnames = HashMap::new();
    ssh_hostnames.insert("ro-box".to_owned(), "10.0.0.8".to_owned());

    let resolver = Arc::new(MockHostResolver::new(
        ssh_hostnames,
        HashMap::new(),
        Some(true),
    ));

    let ro_adapter = WindowsMountAdapter::new()
        .with_host_resolver(Arc::clone(&resolver) as Arc<dyn HostNetworkResolver>)
        .with_volume_discovery(Arc::new(StaticVolumeDiscovery {
            volumes: vec![
                MountedNetworkVolume {
                    local_root: decoy_root.to_string_lossy().into_owned(),
                    remote_unc: r"\\10.0.0.8\decoy".to_owned(),
                },
                MountedNetworkVolume {
                    local_root: ro_root.to_string_lossy().into_owned(),
                    remote_unc: r"\\10.0.0.8\srv".to_owned(),
                },
            ],
        }));

    let located_ro = ro_adapter
        .locate_mounted_with_backend(
            "ro-box",
            "/srv/repo",
            Arc::new(ReadOnlyMappedBackend {
                remote_prefix: "/srv".to_owned(),
                disk_root: ro_root.clone(),
                remote_git_dir: "/srv/repo/.git".to_owned(),
            }),
            CancelToken::new(),
        )
        .await
        .expect("read-only repository should match true volume and skip decoy");
    assert_eq!(PathBuf::from(&located_ro.local_path), ro_repo);

    let located_bare = ro_adapter
        .locate_mounted_with_backend(
            "ro-box",
            "/srv/bare.git",
            Arc::new(ReadOnlyMappedBackend {
                remote_prefix: "/srv".to_owned(),
                disk_root: ro_root.clone(),
                remote_git_dir: "/srv/bare.git".to_owned(),
            }),
            CancelToken::new(),
        )
        .await
        .expect("read-only bare repository should match via detached HEAD fingerprint");
    assert_eq!(PathBuf::from(&located_bare.local_path), ro_bare);

    // 3. 标记文件或只读回退引用文件为符号链接时必须拒绝跟随，阻断外链探测。
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let ext_file = temp.path().join("external-marker-target");
        std::fs::write(&ext_file, b"").expect("write external target");

        let link_marker = temp.path().join("marker-symlink");
        symlink(&ext_file, &link_marker).expect("create marker symlink");
        assert!(!check_local_marker_exists_async(&link_marker, CancelToken::new()).await);

        let sym_ref_root = temp.path().join("ro-symref-server");
        let sym_ref_git = sym_ref_root.join("repo").join(".git");
        std::fs::create_dir_all(sym_ref_git.join("refs").join("heads"))
            .expect("create symref heads");
        std::fs::write(sym_ref_git.join("HEAD"), "ref: refs/heads/main\n")
            .expect("write symref HEAD");
        symlink(
            ro_root
                .join("repo")
                .join(".git")
                .join("refs")
                .join("heads")
                .join("main"),
            sym_ref_git.join("refs").join("heads").join("main"),
        )
        .expect("create main ref symlink");

        let sym_ref_adapter = WindowsMountAdapter::new()
            .with_host_resolver(resolver)
            .with_volume_discovery(Arc::new(StaticVolumeDiscovery {
                volumes: vec![MountedNetworkVolume {
                    local_root: sym_ref_root.to_string_lossy().into_owned(),
                    remote_unc: r"\\10.0.0.8\srv".to_owned(),
                }],
            }));

        assert_eq!(
            sym_ref_adapter
                .locate_mounted_with_backend(
                    "ro-box",
                    "/srv/repo",
                    Arc::new(ReadOnlyMappedBackend {
                        remote_prefix: "/srv".to_owned(),
                        disk_root: ro_root,
                        remote_git_dir: "/srv/repo/.git".to_owned(),
                    }),
                    CancelToken::new(),
                )
                .await,
            None
        );
    }
}

#[test]
fn volume_observer_filters_non_volume_events_and_preserves_worker_on_post_error() {
    use std::sync::mpsc;

    use super::volume_observer::{
        ActiveObserver, ObserverSharedState, WIN32_ERROR_INVALID_WINDOW_HANDLE,
        should_notify_device_change_message, try_stop_active_observer,
    };

    // 1. `should_notify_device_change_message` 仅放行带有效 `DBT_DEVTYP_VOLUME` 广播头的到达与移除事件。
    let volume_hdr = DevBroadcastHdr {
        dbch_size: u32::try_from(std::mem::size_of::<DevBroadcastHdr>()).unwrap_or(0),
        dbch_devicetype: DBT_DEVTYP_VOLUME,
        dbch_reserved: 0,
    };
    let interface_hdr = DevBroadcastHdr {
        dbch_size: u32::try_from(std::mem::size_of::<DevBroadcastHdr>()).unwrap_or(0),
        dbch_devicetype: 5,
        dbch_reserved: 0,
    };
    let truncated_hdr = DevBroadcastHdr {
        dbch_size: 4,
        dbch_devicetype: DBT_DEVTYP_VOLUME,
        dbch_reserved: 0,
    };

    let volume_ptr = (&raw const volume_hdr) as isize;
    let interface_ptr = (&raw const interface_hdr) as isize;
    let truncated_ptr = (&raw const truncated_hdr) as isize;

    // SAFETY: 上述广播头均位于当前栈帧且布局与 `DevBroadcastHdr` 一致。
    unsafe {
        assert!(should_notify_device_change_message(
            DBT_DEVICEARRIVAL,
            volume_ptr
        ));
        assert!(should_notify_device_change_message(
            DBT_DEVICEREMOVECOMPLETE,
            volume_ptr
        ));
        assert!(!should_notify_device_change_message(DBT_DEVICEARRIVAL, 0));
        assert!(!should_notify_device_change_message(
            DBT_DEVICEARRIVAL,
            interface_ptr
        ));
        assert!(!should_notify_device_change_message(
            DBT_DEVICEARRIVAL,
            truncated_ptr
        ));
        assert!(!should_notify_device_change_message(
            DBT_DEVNODES_CHANGED,
            0
        ));
        assert!(!should_notify_device_change_message(
            DBT_DEVNODES_CHANGED,
            volume_ptr
        ));
    }

    // 2. `PostMessageW` 返回非 `ERROR_INVALID_WINDOW_HANDLE` 错误时，必须保留 `ActiveObserver` 不提前丢弃，重试成功后才 `join()`。
    let (exit_tx, exit_rx) = mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        let _ = exit_rx.recv();
    });

    let shared = Arc::new(ObserverSharedState {
        stopped: AtomicBool::new(false),
        hwnd: Mutex::new(Some(0x1234)),
    });
    let active_slot = Mutex::new(Some(ActiveObserver {
        shared: Arc::clone(&shared),
        thread,
    }));

    let transient_err = try_stop_active_observer(&active_slot, |_| Err(1816));
    assert_eq!(transient_err, Err(1816));
    assert!(active_slot.lock().unwrap().is_some());
    assert!(!shared.stopped.load(Ordering::Acquire));

    let retry_ok = try_stop_active_observer(&active_slot, |hwnd| {
        assert_eq!(hwnd, 0x1234);
        let _ = exit_tx.send(());
        Ok(())
    });
    assert_eq!(retry_ok, Ok(()));
    assert!(active_slot.lock().unwrap().is_none());
    assert!(shared.stopped.load(Ordering::Acquire));

    // 3. `PostMessageW` 返回 `ERROR_INVALID_WINDOW_HANDLE (1400)` 时视为窗口已销毁，安全取出句柄并 `join()`。
    let (gone_tx, gone_rx) = mpsc::channel::<()>();
    let gone_thread = std::thread::spawn(move || {
        let _ = gone_rx.recv();
    });

    let gone_shared = Arc::new(ObserverSharedState {
        stopped: AtomicBool::new(false),
        hwnd: Mutex::new(Some(0x5678)),
    });
    let gone_slot = Mutex::new(Some(ActiveObserver {
        shared: Arc::clone(&gone_shared),
        thread: gone_thread,
    }));

    let gone_ok = try_stop_active_observer(&gone_slot, |_| {
        let _ = gone_tx.send(());
        Err(WIN32_ERROR_INVALID_WINDOW_HANDLE)
    });
    assert_eq!(gone_ok, Ok(()));
    assert!(gone_slot.lock().unwrap().is_none());
    assert!(gone_shared.stopped.load(Ordering::Acquire));
}

#[tokio::test]
async fn mount_smb_enumerate_shares_reports_cancelled_when_cancelled_mid_discovery() {
    struct CancelledEnumMounter {
        started: Arc<Notify>,
        release: Arc<Notify>,
    }

    impl SmbMounter for CancelledEnumMounter {
        fn mount_smb_target<'a>(
            &'a self,
            _target: &'a ParsedSmbTarget,
            _allows_interaction: bool,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Result<(), LocalLocationFailureReason>> {
            Box::pin(async { Ok(()) })
        }

        fn enumerate_server_shares<'a>(
            &'a self,
            _server_host: &'a str,
            _allows_interaction: bool,
            _cancel: CancelToken,
        ) -> PlatformFuture<'a, Result<Vec<String>, LocalLocationFailureReason>> {
            let started = Arc::clone(&self.started);
            let release = Arc::clone(&self.release);

            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                Ok(Vec::new())
            })
        }
    }

    let mut ssh_hostnames = HashMap::new();
    ssh_hostnames.insert("prod".to_owned(), "prod.internal".to_owned());

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let adapter = Arc::new(
        WindowsMountAdapter::new()
            .with_host_resolver(Arc::new(MockHostResolver::new(
                ssh_hostnames,
                HashMap::new(),
                Some(true),
            )))
            .with_smb_mounter(Arc::new(CancelledEnumMounter {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            })),
    );

    let cancel = CancelToken::new();
    let task_cancel = cancel.clone();
    let task_adapter = Arc::clone(&adapter);

    let task = tokio::spawn(async move {
        task_adapter
            .mount_smb("prod", None, true, task_cancel)
            .await
    });

    started.notified().await;
    cancel.cancel();
    release.notify_one();

    let result = task.await.expect("join mount_smb");

    assert!(
        matches!(
            result,
            Err(LocalLocationFailureReason::Smb { status: 1223, .. })
        ),
        "expected ERROR_CANCELLED (1223) when cancelled mid-enumeration, got: {result:?}"
    );
}

#[test]
fn open_server_share_enum_with_cancel_rolls_back_late_session_and_skips_second_open() {
    // 1. 首次枚举失败后新建服务器会话期间被取消且迟到返回 `NO_ERROR`：必须立即回滚断开并跳过第二次枚举。
    let cancel_after_new = CancelToken::new();
    let mut open_calls = 0usize;
    let mut cancel_calls = 0usize;

    let res = open_server_share_enum_with_cancel(
        &cancel_after_new,
        || {
            open_calls += 1;
            Err::<usize, u32>(WIN32_ERROR_BAD_NET_NAME)
        },
        || {
            cancel_after_new.cancel();
            WIN32_NO_ERROR
        },
        || {
            cancel_calls += 1;
        },
    );

    assert_eq!(res, Err(WIN32_ERROR_CANCELLED));
    assert_eq!(open_calls, 1);
    assert_eq!(cancel_calls, 1);

    // 2. 迟到返回 `ERROR_ALREADY_ASSIGNED`（沿用既有会话）时取消：绝不误断既有会话，同时跳过第二次枚举。
    let cancel_after_existing = CancelToken::new();
    let mut existing_open_calls = 0usize;
    let mut existing_cancel_calls = 0usize;

    let existing_res = open_server_share_enum_with_cancel(
        &cancel_after_existing,
        || {
            existing_open_calls += 1;
            Err::<usize, u32>(WIN32_ERROR_BAD_NET_NAME)
        },
        || {
            cancel_after_existing.cancel();
            WIN32_ERROR_ALREADY_ASSIGNED
        },
        || {
            existing_cancel_calls += 1;
        },
    );

    assert_eq!(existing_res, Err(WIN32_ERROR_CANCELLED));
    assert_eq!(existing_open_calls, 1);
    assert_eq!(existing_cancel_calls, 0);

    // 3. 新建服务器会话成功后、第二次枚举期间被取消：必须丢弃枚举句柄并回滚本次新建的服务器会话。
    let cancel_on_second_open = CancelToken::new();
    let mut second_open_calls = 0usize;
    let mut second_cancel_calls = 0usize;

    let second_res = open_server_share_enum_with_cancel(
        &cancel_on_second_open,
        || {
            second_open_calls += 1;

            if second_open_calls == 1 {
                Err(WIN32_ERROR_BAD_NET_NAME)
            } else {
                cancel_on_second_open.cancel();
                Ok(42usize)
            }
        },
        || WIN32_NO_ERROR,
        || {
            second_cancel_calls += 1;
        },
    );

    assert_eq!(second_res, Err(WIN32_ERROR_CANCELLED));
    assert_eq!(second_open_calls, 2);
    assert_eq!(second_cancel_calls, 1);

    // 4. 正常路径：首次失败 → 建立会话返回 `NO_ERROR` → 第二次成功，返回 `(handle, true)` 且不回滚。
    let ok_cancel = CancelToken::new();
    let mut ok_open_calls = 0usize;
    let mut ok_cancel_calls = 0usize;

    let ok_res = open_server_share_enum_with_cancel(
        &ok_cancel,
        || {
            ok_open_calls += 1;

            if ok_open_calls == 1 {
                Err(WIN32_ERROR_BAD_NET_NAME)
            } else {
                Ok(99usize)
            }
        },
        || WIN32_NO_ERROR,
        || {
            ok_cancel_calls += 1;
        },
    );

    assert_eq!(ok_res, Ok((99usize, true)));
    assert_eq!(ok_open_calls, 2);
    assert_eq!(ok_cancel_calls, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn mount_sshfs_kills_foreground_process_on_future_drop_and_restores_empty_dir() {
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDirGuard::new("sshfs-kill-on-drop");
    let mount_dir = temp.path().join("empty-mnt");
    std::fs::create_dir_all(&mount_dir).expect("create empty mount dir");

    let alive_fifo = temp.path().join("alive.fifo");
    let hold_fifo = temp.path().join("hold.fifo");

    for fifo in [&alive_fifo, &hold_fifo] {
        let status = std::process::Command::new("mkfifo")
            .arg(fifo)
            .status()
            .expect("create fifo");
        assert!(status.success());
    }

    // 保持 `hold.fifo` 的读 / 写端打开，使脚本中的 `exec cat < hold.fifo` 永久阻塞直至被杀。
    let hold_guard = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&hold_fifo)
        .expect("open hold fifo rw");

    let fake_sshfs = temp.path().join("sshfs-hang.sh");

    std::fs::write(
        &fake_sshfs,
        format!(
            "#!/bin/sh\nexec 3>'{}'\nprintf 'READY\\n' >&3\nexec cat < '{}'\n",
            alive_fifo.display(),
            hold_fifo.display(),
        ),
    )
    .expect("write hanging sshfs script");

    std::fs::set_permissions(&fake_sshfs, std::fs::Permissions::from_mode(0o755))
        .expect("chmod hanging sshfs script");

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let alive_fifo_reader = alive_fifo.clone();

    // 阻塞读取 `alive.fifo`：收到 `READY` 表示前台进程已运行，后续 EOF 仅在进程被终止时触发。
    let alive_eof = tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&alive_fifo_reader).expect("open alive fifo for read");
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read READY line");
        assert_eq!(line, "READY\n");
        let _ = ready_tx.send(());

        let mut drained = Vec::new();
        reader
            .read_to_end(&mut drained)
            .expect("wait for process exit EOF");
    });

    let adapter = Arc::new(WindowsMountAdapter::new().with_sshfs_executable(Some(fake_sshfs)));
    let task_adapter = Arc::clone(&adapter);
    let task_mount_dir = mount_dir.clone();

    let handle = tokio::spawn(async move {
        task_adapter
            .mount_sshfs(
                "prod",
                "/srv/repo",
                &task_mount_dir,
                false,
                CancelToken::new(),
            )
            .await
    });

    // 等到前台 `sshfs` 进程确切启动并阻塞于 `cat` 后，直接中止 Future 验证 `kill_on_drop(true)` 生效。
    ready_rx.await.expect("child process should report ready");
    assert!(!mount_dir.exists());

    handle.abort();
    let _ = handle.await;

    // `hold_guard` 仍保持打开，仅当 `Child::drop` 杀掉前台进程后 `alive.fifo` 才会立即收到 EOF。
    alive_eof
        .await
        .expect("foreground sshfs child must exit when Future is dropped");

    assert!(mount_dir.is_dir());
    drop(hold_guard);
}
