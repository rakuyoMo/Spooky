//! SSH 配置主机名解析、SMB UNC / `smb://` 共享目标规范化与非阻塞 TCP 445 可达性探测。

use std::borrow::Cow;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use spooky_core::engine::mount_state::LocalLocationFailureReason;
use spooky_core::runtime::CancelToken;
use tokio::net::{TcpStream, lookup_host};
use tokio::task::JoinSet;
use url::{Host, Url};

/// SMB 服务默认监听的 TCP 端口。
pub const SMB_PORT: u16 = 445;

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

    /// 供持久化与展示的不含口令 UNC 共享标识（如 `\\server\share`）。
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

/// 将 Windows `.ipv6-literal.net` 或方括号包裹的 IPv6 主机还原为标准 IP 字符串（普通主机名原样返回）。
pub fn normalize_host_for_lookup(host: &str) -> String {
    let trimmed = host.trim();

    let unwrapped = unwrap_optional_brackets(trimmed).unwrap_or(trimmed);

    if let Some(decoded) = decode_ipv6_literal_host(unwrapped) {
        if let Ok(ipv6) = decoded.parse::<Ipv6Addr>()
            && let Some(ipv4) = ipv6.to_ipv4_mapped()
        {
            return ipv4.to_string();
        }

        return decoded;
    }

    if let Some((ipv6, zone)) = parse_ipv6_with_optional_zone(trimmed) {
        if zone.is_none()
            && let Some(ipv4) = ipv6.to_ipv4_mapped()
        {
            return ipv4.to_string();
        }

        return ipv6.to_string();
    }

    unwrapped.to_owned()
}

/// 解码 Windows 专用 IPv6 UNC 字面量（如 `fe80--1s4.ipv6-literal.net` → `fe80::1`）。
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
    let base = match raw_literal.split_once(['s', 'S']) {
        Some((left, zone)) => {
            if !is_valid_zone_id(zone) {
                return None;
            }

            left
        }

        None => raw_literal,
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

    Some(parsed.to_string())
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

/// 将 Win32 WNet 挂载状态码映射为统一的挂载结果；已连接冲突类状态需同时确认 UNC 实际可访问。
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
        WIN32_ERROR_ALREADY_ASSIGNED
            | WIN32_ERROR_DEVICE_ALREADY_REMEMBERED
            | WIN32_ERROR_SESSION_CREDENTIAL_CONFLICT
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
            let normalized = if zone_ref.is_none()
                && let Some(ipv4) = ipv6.to_ipv4_mapped()
            {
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

    Some(ParsedSmbTarget {
        server: normalized_server,
        share,
        username,
        sanitized_share: wnet_unc.clone(),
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

/// 解析目标主机名对应的去重 `SocketAddr` 列表，供并发 TCP 探测使用。
async fn resolve_probe_socket_addrs(host: &str, port: u16) -> Vec<SocketAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return vec![SocketAddr::new(ip, port)];
    }

    let Ok(resolved) = lookup_host((host, port)).await else {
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
