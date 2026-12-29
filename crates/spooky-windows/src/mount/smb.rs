//! SSH 配置主机名解析、SMB UNC / `smb://` 共享目标规范化与非阻塞 TCP 445 可达性探测。

use std::borrow::Cow;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::time::Duration;

use spooky_core::engine::mount_state::LocalLocationFailureReason;
use spooky_core::runtime::CancelToken;
use tokio::net::{TcpStream, lookup_host};
use tokio::task::JoinSet;
use url::{Host, Url};

/// SMB 服务默认监听的 TCP 端口。
pub const SMB_PORT: u16 = 445;

/// SSH 服务默认监听的 TCP 端口。
pub const DEFAULT_SSH_PORT: u16 = 22;

/// 默认的 SMB 端口可达性探测总超时（含 `ssh -G` 与 DNS 解析）。
pub const DEFAULT_SMB_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Win32 `NO_ERROR` 成功码。
pub const WIN32_NO_ERROR: u32 = 0;

/// Win32 `ERROR_BAD_NET_NAME` 错误码。
pub const WIN32_ERROR_BAD_NET_NAME: u32 = 67;

/// Win32 `ERROR_ALREADY_ASSIGNED` 错误码。
pub const WIN32_ERROR_ALREADY_ASSIGNED: u32 = 85;

/// Win32 `ERROR_DEVICE_ALREADY_REMEMBERED` 错误码。
pub const WIN32_ERROR_DEVICE_ALREADY_REMEMBERED: u32 = 1202;

/// Win32 `ERROR_SESSION_CREDENTIAL_CONFLICT` 错误码。
pub const WIN32_ERROR_SESSION_CREDENTIAL_CONFLICT: u32 = 1219;

/// Win32 `ERROR_CANCELLED` 错误码（用户在系统凭据框或挂载过程中取消）。
pub const WIN32_ERROR_CANCELLED: u32 = 1223;

/// Win32 `ERROR_NETWORK_UNREACHABLE` 错误码。
pub const WIN32_ERROR_NETWORK_UNREACHABLE: u32 = 1231;

/// 解析并完成口令脱敏后的 SMB 共享目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSmbTarget {
    /// 远端主机名或规范 IP 字符串（不含方括号，不含任何凭据）。
    pub server: String,

    /// 目标共享名称（已完成百分号解码）。
    pub share: String,

    /// 可选用户名（来自 `smb://user@...`；绝不保存口令）。
    pub username: Option<String>,

    /// 供持久化与展示的不含口令共享标识（带显式用户名时为 `smb://user@server/share`，否则为 `\\server\share`）。
    pub sanitized_share: String,

    /// 供 Win32 WNet API 调用的 UNC 共享路径（IPv6 已编码为 `.ipv6-literal.net`）。
    pub wnet_unc: String,
}

/// 从 `ssh -G -- <host>` 标准输出中提取第一行 `hostname <value>` 的值；缺失或为空时返回 `None`。
pub fn parse_ssh_config_hostname(output: &str) -> Option<String> {
    let line = output
        .lines()
        .find_map(|raw| raw.trim_end_matches('\r').strip_prefix("hostname "))?;

    let value = line.trim();

    if value.is_empty()
        || value
            .bytes()
            .any(|byte| byte < 0x20 || byte == 0x7F || byte.is_ascii_whitespace())
    {
        return None;
    }

    Some(value.to_owned())
}

/// 从 `ssh -G -- <host>` 标准输出中提取第一行 `port <value>` 的非零端口号；缺失或无效时返回 `None`。
pub fn parse_ssh_config_port(output: &str) -> Option<u16> {
    let line = output
        .lines()
        .find_map(|raw| raw.trim_end_matches('\r').strip_prefix("port "))?;

    let parsed = line.trim().parse::<u16>().ok()?;
    (parsed != 0).then_some(parsed)
}

/// 判断目标主机名或 IP 字面量是否为本机回环地址（`127.0.0.0/8`、`::1`、`::ffff:127.x.x.x`、`localhost` 与 `*.localhost`）。
pub fn is_loopback_host(host: &str) -> bool {
    let normalized = normalize_host_for_lookup(host);

    if normalized.is_empty() {
        return false;
    }

    if let Some((ipv6, _zone)) = parse_ipv6_with_optional_zone(&normalized) {
        return IpAddr::V6(ipv6).to_canonical().is_loopback();
    }

    if let Ok(ip) = normalized.parse::<IpAddr>() {
        return ip.to_canonical().is_loopback();
    }

    let trimmed_domain = normalized.trim_end_matches('.');

    trimmed_domain.eq_ignore_ascii_case("localhost")
        || trimmed_domain.len().checked_sub(10).is_some_and(|start| {
            trimmed_domain.as_bytes()[start..].eq_ignore_ascii_case(b".localhost")
        })
}

/// 判断 UNC 服务器名是否为 SSHFS-Win 虚拟提供程序前缀（`sshfs`、`sshfs.r`、`sshfs.k`、`sshfs.kr`）。
pub fn is_sshfs_win_virtual_server(server: &str) -> bool {
    server.eq_ignore_ascii_case("sshfs")
        || server.eq_ignore_ascii_case("sshfs.r")
        || server.eq_ignore_ascii_case("sshfs.k")
        || server.eq_ignore_ascii_case("sshfs.kr")
}

/// 从 SSHFS-Win 虚拟 UNC 的 `(server, share)`（如 `\\sshfs.kr\[locuser=][user@]host[!port]`）解析出真实 SSH 主机名或别名。
pub fn parse_sshfs_win_unc_host(server: &str, share: &str) -> Option<String> {
    if !is_sshfs_win_virtual_server(server) {
        return None;
    }

    let trimmed = share.trim();

    if trimmed.is_empty() || trimmed.bytes().any(|byte| byte < 0x20 || byte == 0x7F) {
        return None;
    }

    // 剥离可选本地用户前缀 `locuser=`。
    let after_locuser = match trimmed.split_once('=') {
        Some((locuser, rest)) => {
            if locuser.is_empty() {
                return None;
            }

            rest
        }

        None => trimmed,
    };

    // 剥离可选远端用户前缀 `user@`（取最后一个 `@` 之后的部分，兼容含 `@` 的 UPN 用户名）。
    let after_user = match after_locuser.rsplit_once('@') {
        Some((user, rest)) => {
            if user.is_empty() {
                return None;
            }

            rest
        }

        None => after_locuser,
    };

    // 剥离可选 SSHFS-Win 端口后缀 `!port` 并校验其为有效非零端口。
    let host_part = match after_user.split_once('!') {
        Some((host, port_text)) => {
            let port = port_text.parse::<u16>().ok()?;

            if port == 0 {
                return None;
            }

            host
        }

        None => after_user,
    };

    if host_part.is_empty()
        || host_part
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '/' | '\\' | '!' | '@'))
    {
        return None;
    }

    Some(host_part.to_owned())
}

/// 将主机名与端口格式化为 TCP 探测目标文本，保留 IPv6 链路本地地址的 `%zone` 作用域（如 `[fe80::1%12]:445`）。
pub fn format_tcp_probe_target(host: &str, port: u16) -> Option<String> {
    let lookup_name = normalize_host_for_lookup(host);

    if lookup_name.is_empty() {
        return None;
    }

    if let Some((ipv6, zone)) = parse_ipv6_with_optional_zone(&lookup_name) {
        return Some(match zone {
            Some(zone_id) => format!("[{ipv6}%{zone_id}]:{port}"),
            None => format!("[{ipv6}]:{port}"),
        });
    }

    Some(format!("{lookup_name}:{port}"))
}

/// 判断两个主机标识是否同为带作用域的 IPv6 地址且作用域（`%zone`）彼此冲突。
pub(crate) fn hosts_have_conflicting_ipv6_zones(left: &str, right: &str) -> bool {
    let norm_left = normalize_host_for_lookup(left);
    let norm_right = normalize_host_for_lookup(right);

    match (
        parse_ipv6_with_optional_zone(&norm_left),
        parse_ipv6_with_optional_zone(&norm_right),
    ) {
        (Some((_, Some(zone_l))), Some((_, Some(zone_r)))) => !zone_l.eq_ignore_ascii_case(zone_r),
        _ => false,
    }
}

/// 判断两个主机标识在词法规范化后是否指向同一主机（兼容大小写、方括号、IPv6 字面量编码与可选 `%zone`）。
pub(crate) fn hosts_match_lexically(left: &str, right: &str) -> bool {
    let norm_left = normalize_host_for_lookup(left);
    let norm_right = normalize_host_for_lookup(right);

    if norm_left.is_empty() || norm_right.is_empty() {
        return false;
    }

    match (
        parse_ipv6_with_optional_zone(&norm_left),
        parse_ipv6_with_optional_zone(&norm_right),
    ) {
        (Some((ip_l, zone_l)), Some((ip_r, zone_r))) => {
            let zone_eq = match (zone_l, zone_r) {
                (Some(zl), Some(zr)) => zl.eq_ignore_ascii_case(zr),
                (None, None) => true,
                _ => false,
            };

            zone_eq && IpAddr::V6(ip_l).to_canonical() == IpAddr::V6(ip_r).to_canonical()
        }

        _ => {
            if let (Ok(ip_l), Ok(ip_r)) =
                (norm_left.parse::<IpAddr>(), norm_right.parse::<IpAddr>())
            {
                return ip_l.to_canonical() == ip_r.to_canonical();
            }

            let dom_l = norm_left.trim_end_matches('.');
            let dom_r = norm_right.trim_end_matches('.');

            !dom_l.is_empty() && dom_l.eq_ignore_ascii_case(dom_r)
        }
    }
}

/// 从 UNC 路径（如 `\\server\share`、`\\server\share\sub`、`\\?\UNC\server\share`）提取 `(server, share)`。
pub fn parse_unc_server_and_share(unc: &str) -> Option<(String, String)> {
    let trimmed = unc.trim();

    if trimmed.bytes().any(|byte| byte < 0x20 || byte == 0x7F) {
        return None;
    }

    let rest = strip_unc_prefix(trimmed)?;
    let mut parts = rest.split(['\\', '/']);
    let server = parts.next().unwrap_or("");
    let share = parts.next().unwrap_or("");

    if !is_valid_unc_host_segment(server) || !is_valid_unc_share_segment(share) {
        return None;
    }

    Some((server.to_owned(), share.to_owned()))
}

/// 将 Windows `.ipv6-literal.net` 或方括号包裹的 IPv6 主机还原为标准主机文本，保留链路本地地址的 `%zone` 作用域。
pub fn normalize_host_for_lookup(host: &str) -> String {
    let trimmed = host.trim();

    let unwrapped = unwrap_optional_brackets(trimmed).unwrap_or(trimmed);

    if let Some(decoded) = decode_ipv6_literal_host(unwrapped) {
        if !decoded.contains('%')
            && let Ok(ipv6) = decoded.parse::<Ipv6Addr>()
            && let Some(ipv4) = ipv6.to_ipv4_mapped()
        {
            return ipv4.to_string();
        }

        return decoded;
    }

    if let Some((ipv6, zone)) = parse_ipv6_with_optional_zone(trimmed) {
        if let Some(zone_id) = zone {
            return format!("{ipv6}%{zone_id}");
        }

        if let Some(ipv4) = ipv6.to_ipv4_mapped() {
            return ipv4.to_string();
        }

        return ipv6.to_string();
    }

    unwrapped.to_owned()
}

/// 解码 Windows 专用 IPv6 UNC 字面量（如 `fe80--1s12.ipv6-literal.net` → `fe80::1%12`）。
pub fn decode_ipv6_literal_host(host: &str) -> Option<String> {
    let suffix = ".ipv6-literal.net";

    if host.len() <= suffix.len() {
        return None;
    }

    let split_at = host.len() - suffix.len();

    // 按原始字节切片比对纯 ASCII 后缀，避免多字节 UTF-8 主机名在非字符边界处切片 panic。
    if !host.as_bytes()[split_at..].eq_ignore_ascii_case(suffix.as_bytes()) {
        return None;
    }

    let raw_literal = &host[..split_at];

    // `.ipv6-literal.net` 之前必须是单一 DNS 标签，绝不允许包含 `.`。
    if raw_literal.is_empty() || raw_literal.contains('.') {
        return None;
    }

    // Windows 用小写 `s` 分隔区域索引（如 `fe80--1s12`），十六进制 IPv6 中不含字母 `s`。
    let (base, zone) = match raw_literal.split_once(['s', 'S']) {
        Some((left, zone_id)) => {
            if !is_valid_zone_id(zone_id) {
                return None;
            }

            (left, Some(zone_id))
        }

        None => (raw_literal, None),
    };

    if base.is_empty()
        || !base
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    {
        return None;
    }

    let candidate = base.replace('-', ":");
    let parsed = candidate.parse::<Ipv6Addr>().ok()?;

    Some(match zone {
        Some(zone_id) => format!("{parsed}%{zone_id}"),
        None => parsed.to_string(),
    })
}

/// 将主机名编码为 Win32 WNet API 可接受的 UNC 主机段（IPv6 字面量转为 `.ipv6-literal.net`）。
pub fn encode_unc_host(host: &str) -> String {
    let trimmed = host.trim();

    if let Some(encoded) = encode_unc_host_checked(trimmed) {
        return encoded;
    }

    unwrap_optional_brackets(trimmed)
        .unwrap_or(trimmed)
        .to_owned()
}

/// 解析 `\\server\share` 或 `smb://[user[:pass]@]server/share` 输入，统一脱敏口令并产出规范 UNC。
pub fn parse_smb_share_target(raw: &str) -> Option<ParsedSmbTarget> {
    let trimmed = raw.trim();

    if trimmed.is_empty() || trimmed.bytes().any(|byte| byte < 0x20 || byte == 0x7F) {
        return None;
    }

    if trimmed.starts_with(r"\\") {
        let (raw_server, share) = parse_unc_server_and_share(trimmed)?;
        let normalized_server = normalize_host_for_lookup(&raw_server);
        let wnet_host = encode_unc_host_checked(&raw_server)?;
        let wnet_unc = format!(r"\\{wnet_host}\{share}");

        return Some(ParsedSmbTarget {
            server: normalized_server,
            share,
            username: None,
            sanitized_share: wnet_unc.clone(),
            wnet_unc,
        });
    }

    if trimmed
        .as_bytes()
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"smb://"))
    {
        return parse_smb_url_target(trimmed);
    }

    None
}

/// 解析主机名或 IP 字面量对应的规范化 IP 地址集合（IPv4-mapped IPv6 统一归一化为 IPv4）。
pub async fn resolve_host_ips(host: &str, cancel: CancelToken) -> HashSet<IpAddr> {
    if cancel.is_cancelled() {
        return HashSet::new();
    }

    let lookup_name = normalize_host_for_lookup(host);

    if lookup_name.is_empty() {
        return HashSet::new();
    }

    if let Some((ipv6, _zone)) = parse_ipv6_with_optional_zone(&lookup_name) {
        return HashSet::from([IpAddr::V6(ipv6).to_canonical()]);
    }

    if let Ok(ip) = lookup_name.parse::<IpAddr>() {
        return HashSet::from([ip.to_canonical()]);
    }

    let lookup_future = lookup_host((lookup_name.as_str(), SMB_PORT));

    let resolved = tokio::select! {
        biased;

        () = cancel.cancelled() => return HashSet::new(),

        result = lookup_future => match result {
            Ok(addrs) => addrs,
            Err(_) => return HashSet::new(),
        },
    };

    resolved
        .map(|socket_addr| socket_addr.ip().to_canonical())
        .collect()
}

/// 带 `CancelToken` 协作取消与超时上限的并发 TCP 端口探测；任一解析出的地址连通即返回 `true`。
pub async fn probe_tcp_port(host: &str, port: u16, timeout: Duration, cancel: CancelToken) -> bool {
    if cancel.is_cancelled() {
        return false;
    }

    let lookup_name = normalize_host_for_lookup(host);

    if lookup_name.is_empty() {
        return false;
    }

    let probe_future = async move {
        let addresses = resolve_probe_socket_addrs(&lookup_name, port).await;

        if addresses.is_empty() {
            return false;
        }

        let mut attempts = JoinSet::new();

        for addr in addresses {
            attempts.spawn(async move { TcpStream::connect(addr).await.is_ok() });
        }

        while let Some(joined) = attempts.join_next().await {
            if matches!(joined, Ok(true)) {
                attempts.abort_all();
                return true;
            }
        }

        false
    };

    tokio::select! {
        biased;

        () = cancel.cancelled() => false,

        () = tokio::time::sleep(timeout) => false,

        connected = probe_future => connected,
    }
}

/// 将 Win32 WNet 挂载状态码映射为统一的挂载结果；仅已映射复用类状态在 UNC 实际可访问时视作成功。
///
/// `ERROR_SESSION_CREDENTIAL_CONFLICT (1219)` 表明同一服务器已有冲突的凭据会话，必须作为错误上报给上层处理。
pub fn map_wnet_mount_status(
    status: u32,
    unc_accessible: bool,
    describe: impl FnOnce(u32) -> String,
) -> Result<(), LocalLocationFailureReason> {
    if status == WIN32_NO_ERROR {
        return Ok(());
    }

    let already_connected = matches!(
        status,
        WIN32_ERROR_ALREADY_ASSIGNED | WIN32_ERROR_DEVICE_ALREADY_REMEMBERED
    );

    if already_connected && unc_accessible {
        return Ok(());
    }

    Err(LocalLocationFailureReason::Smb {
        status: i32::try_from(status).unwrap_or(i32::MAX),
        description: describe(status),
    })
}

/// 判断 UNC 共享名是否为管理性 IPC 共享（`IPC$`），枚举磁盘卷时应排除。
pub fn is_ipc_share(share: &str) -> bool {
    share.eq_ignore_ascii_case("IPC$")
}

/// 校验单个 UNC 主机名分段是否合法（允许合法 IPv6、`.ipv6-literal.net`、IPv4 与常规主机名，拒绝设备命名空间与非法字符）。
pub(crate) fn is_valid_unc_host_segment(host: &str) -> bool {
    if host.is_empty()
        || host == "."
        || host == ".."
        || host.bytes().any(|byte| byte < 0x20 || byte == 0x7F)
    {
        return false;
    }

    if let Some(unwrapped) = unwrap_optional_brackets(host)
        && decode_ipv6_literal_host(unwrapped).is_some()
    {
        return true;
    }

    if parse_ipv6_with_optional_zone(host).is_some() {
        return true;
    }

    // 非 IPv6 主机名禁止首尾孤立点、连续点、空白、通配符、路径分隔符、凭据分隔符及非法符号。
    if host.starts_with('.') || host.contains("..") {
        return false;
    }

    !host.chars().any(|ch| {
        ch.is_whitespace()
            || matches!(
                ch,
                '?' | '*' | '@' | ';' | '"' | '<' | '>' | '|' | '/' | '\\' | ':' | '[' | ']' | '%'
            )
    })
}

/// 校验单个 UNC 共享名分段是否合法（拒绝 `.`、`..`、控制字符、空白全空、通配符、冒号与路径分隔符）。
pub(crate) fn is_valid_unc_share_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment.trim().is_empty()
        && segment != "."
        && segment != ".."
        && !segment.bytes().any(|byte| byte < 0x20 || byte == 0x7F)
        && !segment
            .chars()
            .any(|ch| matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
}

/// 解析 `smb://` URL，提取主机、首个路径段共享名与可选用户名，彻底丢弃口令与查询串字段。
fn parse_smb_url_target(raw_url: &str) -> Option<ParsedSmbTarget> {
    // 在交给 `url::Url` 解析前安全提取 RFC 6874 的 `[ipv6%25<zone>]` 区域标识，与 `\\fe80::1%12\share` 保持对称。
    let (url_for_parse, extracted_zone) = extract_smb_url_ipv6_zone(raw_url)?;
    let parsed = Url::parse(url_for_parse.as_ref()).ok()?;

    if !parsed.scheme().eq_ignore_ascii_case("smb") {
        return None;
    }

    let (normalized_server, wnet_host) = match parsed.host()? {
        Host::Domain(domain) => {
            if extracted_zone.is_some() {
                return None;
            }

            let decoded = percent_decode_utf8(domain)?;

            // 严格校验解码后的主机名，阻止 `smb://./PhysicalDrive0`、`smb://.%2e/share` 或含 `@` / 通配符等非法主机落地为设备命名空间。
            if !is_valid_unc_host_segment(&decoded) {
                return None;
            }

            let normalized = normalize_host_for_lookup(&decoded);
            let encoded = encode_unc_host_checked(&decoded)?;
            (normalized, encoded)
        }

        Host::Ipv4(ipv4) => {
            if extracted_zone.is_some() {
                return None;
            }

            let text = ipv4.to_string();
            (text.clone(), text)
        }

        Host::Ipv6(ipv6) => {
            let zone_ref = extracted_zone.as_deref();
            let normalized = if let Some(zone_id) = zone_ref {
                format!("{ipv6}%{zone_id}")
            } else if let Some(ipv4) = ipv6.to_ipv4_mapped() {
                ipv4.to_string()
            } else {
                ipv6.to_string()
            };

            let encoded = encode_ipv6_unc_host(ipv6, zone_ref)?;
            (normalized, encoded)
        }
    };

    let raw_share = parsed
        .path_segments()?
        .find(|segment| !segment.is_empty())?;

    let share = percent_decode_utf8(raw_share)?;

    if !is_valid_unc_share_segment(&share) {
        return None;
    }

    // 仅提取可选用户名，显式忽略 `parsed.password()` 与查询串，防止凭据进入返回值、错误或日志。
    let username = if parsed.username().is_empty() {
        None
    } else {
        let decoded = percent_decode_utf8(parsed.username())?;

        if decoded.bytes().any(|byte| byte < 0x20 || byte == 0x7F) {
            return None;
        }

        Some(decoded)
    };

    let wnet_unc = format!(r"\\{wnet_host}\{share}");

    // 携带显式用户名时保留为规范化 `smb://user@host/share` URL（不含密码与多余路径），确保静默重挂延续用户名。
    let sanitized_share = match &username {
        Some(user) => format_sanitized_smb_url(user, &normalized_server, &share),
        None => wnet_unc.clone(),
    };

    Some(ParsedSmbTarget {
        server: normalized_server,
        share,
        username,
        sanitized_share,
        wnet_unc,
    })
}

/// 剥离 `\\?\UNC\`（大小写不敏感）或普通 `\\` 前缀；对非 UNC 的设备 / 逐字前缀（`\\?\`、`\\.\`、`//?/`、`//./`）直接拒绝。
fn strip_unc_prefix(path: &str) -> Option<&str> {
    let bytes = path.as_bytes();

    if bytes.len() >= 8
        && &bytes[..4] == br"\\?\"
        && bytes[4..7].eq_ignore_ascii_case(b"UNC")
        && bytes[7] == b'\\'
    {
        return Some(&path[8..]);
    }

    // 显式拒绝 `\\?\C:\...`、`\\.\PhysicalDrive0`、`//?/...`、`//./...` 等非 UNC 命名空间路径，严禁回退 `strip_prefix(r"\\")`。
    if bytes.len() >= 4
        && matches!(bytes[0], b'\\' | b'/')
        && matches!(bytes[1], b'\\' | b'/')
        && matches!(bytes[2], b'?' | b'.')
        && matches!(bytes[3], b'\\' | b'/')
    {
        return None;
    }

    path.strip_prefix(r"\\")
}

/// 校验 IPv6 Zone ID 仅包含非空 ASCII 字母、数字、`-` 或 `_`。
fn is_valid_zone_id(zone: &str) -> bool {
    !zone.is_empty()
        && zone
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// 剥离成对的首尾 `[` 与 `]`；若方括号不配对返回 `None`。
fn unwrap_optional_brackets(host: &str) -> Option<&str> {
    if host.starts_with('[') || host.ends_with(']') {
        host.strip_prefix('[')?.strip_suffix(']')
    } else {
        Some(host)
    }
}

/// 解析原始或方括号包裹的 IPv6 地址及可选 `%<zone>`；`zone` 字符集不合法时返回 `None`。
fn parse_ipv6_with_optional_zone(host: &str) -> Option<(Ipv6Addr, Option<&str>)> {
    let unwrapped = unwrap_optional_brackets(host)?;

    let (ip_part, zone_part) = match unwrapped.split_once('%') {
        Some((ip, zone)) => {
            if !is_valid_zone_id(zone) {
                return None;
            }

            (ip, Some(zone))
        }

        None => (unwrapped, None),
    };

    let ipv6 = ip_part.parse::<Ipv6Addr>().ok()?;
    Some((ipv6, zone_part))
}

/// 将已解析的 IPv6 地址与可选合法 Zone ID 编码为 Windows UNC 主机段。
fn encode_ipv6_unc_host(ipv6: Ipv6Addr, zone: Option<&str>) -> Option<String> {
    if let Some(zone_id) = zone
        && !is_valid_zone_id(zone_id)
    {
        return None;
    }

    // 无作用域的 IPv4-mapped IPv6（如 `::ffff:192.0.2.1`）直接规范化为纯 IPv4 地址。
    if zone.is_none()
        && let Some(ipv4) = ipv6.to_ipv4_mapped()
    {
        return Some(ipv4.to_string());
    }

    let canonical = ipv6.to_string();

    // 若格式化串包含点号（如 IPv4-compatible `::192.0.2.1` 或带 zone 的 IPv4-mapped），
    // 统一以纯十六进制分段拼接，确保 `.ipv6-literal.net` 前的单标签主机段绝不含 `.`。
    let encoded_ip = if canonical.contains('.') {
        let [s0, s1, s2, s3, s4, s5, s6, s7] = ipv6.segments();
        format!("{s0:x}-{s1:x}-{s2:x}-{s3:x}-{s4:x}-{s5:x}-{s6:x}-{s7:x}")
    } else {
        canonical.replace(':', "-")
    };

    Some(match zone {
        Some(zone_id) => format!("{encoded_ip}s{zone_id}.ipv6-literal.net"),
        None => format!("{encoded_ip}.ipv6-literal.net"),
    })
}

/// 严格校验并编码 UNC 主机段；遇到非法主机名或非法 IPv6 Zone ID 时返回 `None`。
fn encode_unc_host_checked(host: &str) -> Option<String> {
    let trimmed = host.trim();

    if !is_valid_unc_host_segment(trimmed) {
        return None;
    }

    if let Some(unwrapped) = unwrap_optional_brackets(trimmed)
        && decode_ipv6_literal_host(unwrapped).is_some()
    {
        return Some(unwrapped.to_owned());
    }

    if let Some((ipv6, zone)) = parse_ipv6_with_optional_zone(trimmed) {
        return encode_ipv6_unc_host(ipv6, zone);
    }

    Some(trimmed.to_owned())
}

/// 在调用 WHATWG `Url::parse` 前安全剥离 `smb://[ipv6%25<zone>]/...` 中的 `%25<zone>` 并校验其合法性。
fn extract_smb_url_ipv6_zone(raw_url: &str) -> Option<(Cow<'_, str>, Option<String>)> {
    let after_scheme = raw_url.get(6..)?;
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .map_or(raw_url.len(), |offset| 6 + offset);

    let authority = &raw_url[6..authority_end];
    let host_offset_in_authority = authority.rfind('@').map_or(0, |at_idx| at_idx + 1);
    let host_start = 6 + host_offset_in_authority;
    let host_and_port = &raw_url[host_start..authority_end];

    if !host_and_port.starts_with('[') {
        return Some((Cow::Borrowed(raw_url), None));
    }

    let close_bracket = host_and_port.find(']')?;
    let bracket_inner = &host_and_port[1..close_bracket];

    let Some(pct_pos) = bracket_inner.find('%') else {
        return Some((Cow::Borrowed(raw_url), None));
    };

    // RFC 6874 要求 IPv6 URL 中的 Zone 分隔符必须为 `%25`。
    let after_pct = bracket_inner.get(pct_pos + 1..)?;

    if !after_pct.starts_with("25") {
        return None;
    }

    let ip_part = &bracket_inner[..pct_pos];

    if ip_part.parse::<Ipv6Addr>().is_err() {
        return None;
    }

    let encoded_zone = &after_pct[2..];
    let zone = percent_decode_utf8(encoded_zone)?;

    if !is_valid_zone_id(&zone) {
        return None;
    }

    let zone_abs_start = host_start + 1 + pct_pos;
    let zone_abs_end = host_start + close_bracket;
    let mut sanitized = String::with_capacity(raw_url.len() - (zone_abs_end - zone_abs_start));
    sanitized.push_str(&raw_url[..zone_abs_start]);
    sanitized.push_str(&raw_url[zone_abs_end..]);

    Some((Cow::Owned(sanitized), Some(zone)))
}

/// 解析目标主机名对应的去重 `SocketAddr` 列表，支持带 `%zone` 的 IPv6 链路本地地址。
async fn resolve_probe_socket_addrs(host: &str, port: u16) -> Vec<SocketAddr> {
    if let Some((ipv6, zone)) = parse_ipv6_with_optional_zone(host) {
        return match zone {
            None => vec![SocketAddr::new(IpAddr::V6(ipv6), port)],

            Some(zone_id) => {
                if let Ok(scope_id) = zone_id.parse::<u32>() {
                    return vec![SocketAddr::V6(SocketAddrV6::new(ipv6, port, 0, scope_id))];
                }

                // 接口名称型 Zone ID（如 `en0` / `eth0`）交由操作系统解析 `sin6_scope_id`。
                let target = format!("[{ipv6}%{zone_id}]:{port}");
                collect_unique_socket_addrs(lookup_host(target).await)
            }
        };
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        return vec![SocketAddr::new(ip, port)];
    }

    collect_unique_socket_addrs(lookup_host((host, port)).await)
}

/// 收集并去重 `lookup_host` 解析返回的套接字地址列表。
fn collect_unique_socket_addrs(
    result: std::io::Result<impl Iterator<Item = SocketAddr>>,
) -> Vec<SocketAddr> {
    let Ok(resolved) = result else {
        return Vec::new();
    };

    let mut seen = HashSet::new();
    let mut addresses = Vec::new();

    for addr in resolved {
        if seen.insert(addr) {
            addresses.push(addr);
        }
    }

    addresses
}

/// 生成保留显式用户名且不含口令与多余尾部路径的规范化 `smb://` URL。
fn format_sanitized_smb_url(username: &str, normalized_server: &str, share: &str) -> String {
    let encoded_user = percent_encode_component(username);
    let encoded_share = percent_encode_component(share);

    let url_host = if let Some((ipv6, zone)) = parse_ipv6_with_optional_zone(normalized_server) {
        match zone {
            Some(zone_id) => format!("[{ipv6}%25{}]", percent_encode_component(zone_id)),
            None => format!("[{ipv6}]"),
        }
    } else {
        normalized_server.to_owned()
    };

    format!("smb://{encoded_user}@{url_host}/{encoded_share}")
}

/// 按 RFC 3986 非保留字符集对用户名或共享名段执行百分号编码，确保重新解析时无损还原。
fn percent_encode_component(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());

    for &byte in input.as_bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');

        if is_unreserved {
            encoded.push(byte as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }

    encoded
}

/// 执行严格的 RFC 3986 百分号解码并校验结果为合法 UTF-8。
fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }

            let high = hex_nibble(bytes[index + 1])?;
            let low = hex_nibble(bytes[index + 2])?;
            decoded.push((high << 4) | low);
            index += 3;
            continue;
        }

        decoded.push(bytes[index]);
        index += 1;
    }

    String::from_utf8(decoded).ok()
}

/// 将单个 ASCII 十六进制字符转为 4 位无符号整数。
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
