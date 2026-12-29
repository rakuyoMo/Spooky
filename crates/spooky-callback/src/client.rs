//! 本地回环回调中继客户端，负责会话目录校验、单次请求构造与线缆收发。

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 单条线缆 JSON 报文允许的最大字节数（8 MiB）。
pub(crate) const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// 中继连接建立后单次读写等待的超时上限。
pub(crate) const RELAY_IO_TIMEOUT: Duration = Duration::from_secs(120);

/// 连接本地回环中继端口的超时上限。
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// 会话信息文件允许读取的最大字节数（64 KiB）。
const MAX_SESSION_FILE_BYTES: u64 = 64 * 1024;

/// 读取中继应答时的分片缓冲区大小（4 KiB）。
const READ_CHUNK_BYTES: usize = 4096;

/// 发送给回调中继的单行 JSON 请求载荷。
#[derive(Debug, Serialize)]
struct WireRequest<'a> {
    /// 256 位十六进制随机会话令牌。
    token: &'a str,

    /// 用于防重放校验的请求唯一标识。
    id: &'a str,

    /// 发起当前回调的关联操作标识。
    operation: &'a str,

    /// 回调类别字符串。
    kind: &'a str,

    /// 可选的提示文字。
    prompt: Option<String>,

    /// 可选的待编辑正文或附加输入内容。
    content: Option<String>,
}

/// 回调中继返回的单行 JSON 应答载荷。
#[derive(Debug, Deserialize)]
struct WireResponse {
    /// 请求是否被接受并成功应答。
    accepted: bool,

    /// 应答成功时携带的文本结果。
    value: Option<String>,
}

/// 存储在 `session.json` 中的本地回环中继连接凭据。
#[derive(Debug, Deserialize)]
pub(crate) struct SessionInfo {
    /// 中继监听的本地回环端口号。
    pub(crate) port: u16,

    /// 用于请求鉴权的 64 位十六进制会话令牌。
    pub(crate) token: String,
}

/// 生成 24 字节密码学随机请求标识，并编码为 48 位小写十六进制字符串。
pub(crate) fn random_request_id() -> Result<String, String> {
    let mut bytes = [0u8; 24];

    getrandom::fill(&mut bytes).map_err(|_| "random source unavailable".to_owned())?;

    let mut identifier = String::with_capacity(bytes.len() * 2);

    for byte in bytes {
        let _ = write!(identifier, "{byte:02x}");
    }

    Ok(identifier)
}

/// 校验会话目录及 `session.json` 的属主、权限与链接属性，并加载连接凭据。
pub(crate) fn validate_and_load_session(session_dir: &Path) -> Result<SessionInfo, String> {
    let session_file = session_dir.join("session.json");

    validate_session_paths(session_dir, &session_file)?;

    let file = File::open(&session_file).map_err(|_| "session unavailable".to_owned())?;
    let mut raw = Vec::new();

    file.take(MAX_SESSION_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "session unavailable".to_owned())?;

    if raw.len() as u64 > MAX_SESSION_FILE_BYTES {
        return Err("invalid session file".to_owned());
    }

    let info: SessionInfo =
        serde_json::from_slice(&raw).map_err(|_| "invalid session info".to_owned())?;

    // 确认端口非零且令牌为 64 位 ASCII 十六进制字符。
    let valid_token =
        info.token.len() == 64 && info.token.bytes().all(|byte| byte.is_ascii_hexdigit());

    if info.port == 0 || !valid_token {
        return Err("invalid session info".to_owned());
    }

    Ok(info)
}

/// 通过本地回环 TCP 向中继发送单次回调请求，并等待单行应答。
pub(crate) fn relay_request(
    session_dir: &Path,
    operation: &str,
    kind: &str,
    prompt: Option<String>,
    content: Option<String>,
) -> Result<String, String> {
    let info = validate_and_load_session(session_dir)?;
    let id = random_request_id()?;

    let payload = WireRequest {
        token: &info.token,
        id: &id,
        operation,
        kind,
        prompt,
        content,
    };

    let mut encoded = serde_json::to_vec(&payload).map_err(|_| "relay encode failed".to_owned())?;
    encoded.push(b'\n');

    if encoded.len() > MAX_MESSAGE_BYTES {
        return Err("relay message too large".to_owned());
    }

    let line = send_loopback_line(info.port, &encoded)?;

    let response: WireResponse =
        serde_json::from_slice(&line).map_err(|_| "invalid relay response".to_owned())?;

    if !response.accepted {
        return Err("relay request refused".to_owned());
    }

    Ok(response.value.unwrap_or_default())
}

/// 向本地回环 `127.0.0.1:<port>` 发送单行 JSON 请求并读取单行 JSON 应答（不含尾部 `\n`）。
pub(crate) fn send_loopback_line(port: u16, encoded: &[u8]) -> Result<Vec<u8>, String> {
    send_loopback_line_with_read_timeout(port, encoded, Some(RELAY_IO_TIMEOUT))
}

/// 向本地回环 `127.0.0.1:<port>` 发送单行 JSON 请求并按指定读取超时等待单行 JSON 应答。
///
/// 传入 `read_timeout = None` 可用于等待用户交互的模态回调，避免超出默认 120 秒后提前超时断开。
pub(crate) fn send_loopback_line_with_read_timeout(
    port: u16,
    encoded: &[u8],
    read_timeout: Option<Duration>,
) -> Result<Vec<u8>, String> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));

    let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
        .map_err(|_| "relay unavailable".to_owned())?;

    stream
        .set_read_timeout(read_timeout)
        .map_err(|_| "relay unavailable".to_owned())?;

    stream
        .set_write_timeout(Some(RELAY_IO_TIMEOUT))
        .map_err(|_| "relay unavailable".to_owned())?;

    stream
        .write_all(encoded)
        .and_then(|()| stream.flush())
        .map_err(|_| "relay write failed".to_owned())?;

    read_response_line(&mut stream)
}

/// 在 Unix 平台上校验会话目录为当前用户独占的 `0700` 普通目录，且凭证文件非符号链接与非同组 / 他组可读。
#[cfg(unix)]
fn validate_session_paths(session_dir: &Path, session_file: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    let current_uid = unsafe { libc::geteuid() };

    let dir_meta =
        fs::symlink_metadata(session_dir).map_err(|_| "invalid session directory".to_owned())?;

    let valid_dir = !dir_meta.file_type().is_symlink()
        && dir_meta.is_dir()
        && dir_meta.uid() == current_uid
        && (dir_meta.mode() & 0o777) == 0o700;

    if !valid_dir {
        return Err("invalid session directory".to_owned());
    }

    let file_meta =
        fs::symlink_metadata(session_file).map_err(|_| "invalid session file".to_owned())?;

    let valid_file = !file_meta.file_type().is_symlink()
        && file_meta.is_file()
        && file_meta.uid() == current_uid
        && (file_meta.mode() & 0o077) == 0;

    if !valid_file {
        return Err("invalid session file".to_owned());
    }

    Ok(())
}

/// 在 Windows 平台上校验会话目录与凭证文件均存在且不含重解析点标记。
#[cfg(windows)]
fn validate_session_paths(session_dir: &Path, session_file: &Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;

    /// Windows 文件属性中的重解析点标记位，用于拒绝符号链接与目录联接。
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    let dir_meta =
        fs::symlink_metadata(session_dir).map_err(|_| "invalid session directory".to_owned())?;

    let valid_dir = !dir_meta.file_type().is_symlink()
        && dir_meta.is_dir()
        && (dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0;

    if !valid_dir {
        return Err("invalid session directory".to_owned());
    }

    let file_meta =
        fs::symlink_metadata(session_file).map_err(|_| "invalid session file".to_owned())?;

    let valid_file = !file_meta.file_type().is_symlink()
        && file_meta.is_file()
        && (file_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0;

    if !valid_file {
        return Err("invalid session file".to_owned());
    }

    Ok(())
}

/// 从 TCP 流中按块读取以 `\n` 结尾的单行 JSON 应答，拒绝超长报文与截断流。
fn read_response_line(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut line = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];

    loop {
        let bytes_read = match stream.read(&mut chunk) {
            Ok(count) => count,

            Err(err) if err.kind() == ErrorKind::Interrupted => continue,

            Err(err)
                if err.kind() == ErrorKind::TimedOut || err.kind() == ErrorKind::WouldBlock =>
            {
                return Err("relay request timed out".to_owned());
            }

            Err(_) => return Err("relay channel closed".to_owned()),
        };

        if bytes_read == 0 {
            return Err("relay channel closed".to_owned());
        }

        let slice = &chunk[..bytes_read];

        if let Some(newline_pos) = slice.iter().position(|&byte| byte == b'\n') {
            if line.len() + newline_pos > MAX_MESSAGE_BYTES {
                return Err("relay message too large".to_owned());
            }

            line.extend_from_slice(&slice[..newline_pos]);
            return Ok(line);
        }

        if line.len() + bytes_read > MAX_MESSAGE_BYTES {
            return Err("relay message too large".to_owned());
        }

        line.extend_from_slice(slice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// 用于生成测试隔离临时目录的递增序号。
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    /// 测试用临时目录守卫，析构时自动清理目录树。
    struct TempDirGuard {
        /// 临时目录路径。
        path: PathBuf,
    }

    impl TempDirGuard {
        /// 创建带测试隔离前缀的临时目录。
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();

            let base = option_env!("CARGO_TARGET_TMPDIR")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);

            let path = base.join(format!("spooky-cb-client-{label}-{pid}-{seq}"));
            fs::create_dir_all(&path).expect("create temp test directory");

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                    .expect("set 0700 permissions");
            }

            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn random_request_id_returns_distinct_48_hex_chars() {
        let first = random_request_id().expect("generate first request id");
        let second = random_request_id().expect("generate second request id");

        assert_eq!(first.len(), 48);
        assert_eq!(second.len(), 48);
        assert_ne!(first, second);
        assert!(
            first
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
    }

    #[test]
    fn validate_and_load_session_accepts_valid_and_rejects_malformed_info() {
        let dir = TempDirGuard::new("session-json");
        let token = "a".repeat(64);
        let session_file = dir.path.join("session.json");

        let valid_json = format!(r#"{{"port":45678,"token":"{token}"}}"#);
        fs::write(&session_file, valid_json).expect("write valid session.json");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&session_file, fs::Permissions::from_mode(0o600))
                .expect("set 0600 permissions");
        }

        let loaded = validate_and_load_session(&dir.path).expect("valid session should load");
        assert_eq!(loaded.port, 45678);
        assert_eq!(loaded.token, token);

        // 端口为 0 时必须拒绝。
        let zero_port = format!(r#"{{"port":0,"token":"{token}"}}"#);
        fs::write(&session_file, zero_port).expect("write zero port");
        assert!(validate_and_load_session(&dir.path).is_err());

        // 令牌长度不足或包含非十六进制字符时必须拒绝。
        fs::write(&session_file, r#"{"port":1234,"token":"short"}"#).expect("write short token");
        assert!(validate_and_load_session(&dir.path).is_err());

        let non_hex = format!(r#"{{"port":1234,"token":"{}"}}"#, "g".repeat(64));
        fs::write(&session_file, non_hex).expect("write non-hex token");
        assert!(validate_and_load_session(&dir.path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn validate_and_load_session_rejects_wide_permissions_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = TempDirGuard::new("unix-perm");
        let session_file = dir.path.join("session.json");
        let token = "b".repeat(64);

        fs::write(
            &session_file,
            format!(r#"{{"port":9999,"token":"{token}"}}"#),
        )
        .expect("write session.json");

        // 会话文件允许同组读取时必须拒绝。
        fs::set_permissions(&session_file, fs::Permissions::from_mode(0o640))
            .expect("set 0640 permissions");
        assert_eq!(
            validate_and_load_session(&dir.path).unwrap_err(),
            "invalid session file"
        );

        fs::set_permissions(&session_file, fs::Permissions::from_mode(0o600))
            .expect("restore 0600 permissions");

        // 会话目录权限过宽时必须拒绝。
        fs::set_permissions(&dir.path, fs::Permissions::from_mode(0o755))
            .expect("set 0755 permissions");
        assert_eq!(
            validate_and_load_session(&dir.path).unwrap_err(),
            "invalid session directory"
        );

        fs::set_permissions(&dir.path, fs::Permissions::from_mode(0o700))
            .expect("restore 0700 permissions");

        // 符号链接目录必须拒绝。
        let parent = TempDirGuard::new("unix-symlink");
        let link_dir = parent.path.join("link-session");
        symlink(&dir.path, &link_dir).expect("create symlink");
        assert_eq!(
            validate_and_load_session(&link_dir).unwrap_err(),
            "invalid session directory"
        );
    }
}
