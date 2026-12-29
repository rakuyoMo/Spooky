//! 引擎跨平台序列化线格式、位置标识、UUID、Base64、自然排序与原子写盘辅助模块。

use std::cmp::Ordering;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::Path;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use unicode_normalization::UnicodeNormalization;

use crate::files::windows_path::{
    StrippedVerbatim, format_clean_volume_guid_path, has_windows_device_prefix,
    normalize_device_namespace_path, strip_verbatim_prefixes_str,
};
use crate::navigation::{LocationKind, NavRepositoryLocation};

/// Windows 文件共享冲突错误码（`ERROR_SHARING_VIOLATION`）。
pub const WINDOWS_ERROR_SHARING_VIOLATION: i32 = 32;

/// Windows 文件区域锁冲突错误码（`ERROR_LOCK_VIOLATION`）。
pub const WINDOWS_ERROR_LOCK_VIOLATION: i32 = 33;

/// Windows 上 `fs::rename` 遭遇瞬时共享或锁占用时的有界退避重试间隔（毫秒，共 4 次重试）。
pub const WINDOWS_RENAME_RETRY_BACKOFF_MS: [u64; 4] = [5, 8, 12, 15];

/// Apple `Date` 参考纪元（2001-01-01 00:00:00 UTC）相对 Unix 纪元的秒数偏移。
pub const APPLE_REFERENCE_EPOCH_UNIX_SECS: f64 = 978_307_200.0;

/// 生成标准 RFC 4122 v4 大写 UUID 字符串，与 Swift `UUID().uuidString` 格式一致。
pub fn generate_uuid_v4_upper() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS random source unavailable");

    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;

    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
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
    )
}

/// 校验字符串是否为标准 36 位带连字符的十六进制 UUID 格式（不区分大小写）。
pub fn is_valid_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();

    if bytes.len() != 36 {
        return false;
    }

    for (index, byte) in bytes.iter().enumerate() {
        let expects_dash = matches!(index, 8 | 13 | 18 | 23);

        if expects_dash {
            if *byte != b'-' {
                return false;
            }
        } else if !byte.is_ascii_hexdigit() {
            return false;
        }
    }

    true
}

/// 若输入为合法 UUID 字符串则返回大写规范形式，否则返回 `None`。
pub fn normalize_uuid_upper(value: &str) -> Option<String> {
    is_valid_uuid(value).then(|| value.to_ascii_uppercase())
}

/// 不区分 ASCII 大小写比较两个标识字符串。
pub fn uuid_eq_ignore_ascii_case(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

/// Apple 参考纪元时间戳与 Rust 内存 Unix 秒 `f64` 的双向序列化适配器。
pub mod serde_apple_date {
    use super::*;

    /// 将内存 Unix 秒转为 Apple `Date` 参考纪元秒写出。
    pub fn serialize<S>(unix_secs: &f64, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_f64(*unix_secs - APPLE_REFERENCE_EPOCH_UNIX_SECS)
    }

    /// 从 Apple `Date` 参考纪元秒反序列化为 Unix 秒。
    pub fn deserialize<'de, D>(deserializer: D) -> Result<f64, D::Error>
    where
        D: Deserializer<'de>,
    {
        let apple_secs = f64::deserialize(deserializer)?;

        if !apple_secs.is_finite() {
            return Err(de::Error::custom("non-finite apple reference timestamp"));
        }

        Ok(apple_secs + APPLE_REFERENCE_EPOCH_UNIX_SECS)
    }
}

/// 可选 Apple 参考纪元时间戳的双向序列化适配器。
pub mod serde_opt_apple_date {
    use super::*;

    /// 序列化可选 Unix 秒为可选 Apple `Date` 参考纪元秒。
    pub fn serialize<S>(unix_secs: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match unix_secs {
            Some(secs) => serializer.serialize_some(&(*secs - APPLE_REFERENCE_EPOCH_UNIX_SECS)),
            None => serializer.serialize_none(),
        }
    }

    /// 反序列化可选 Apple `Date` 参考纪元秒为可选 Unix 秒。
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let apple_secs = Option::<f64>::deserialize(deserializer)?;

        match apple_secs {
            Some(secs) if !secs.is_finite() => {
                Err(de::Error::custom("non-finite apple reference timestamp"))
            }
            Some(secs) => Ok(Some(secs + APPLE_REFERENCE_EPOCH_UNIX_SECS)),
            None => Ok(None),
        }
    }
}

/// 本机文件系统可采用的路径等价规则，对齐 Swift `LocalPath.Equivalence`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalPathEquivalence {
    /// macOS 对 Unicode 规范等价的路径使用同一身份。
    CanonicalUnicode,

    /// Windows 文件名默认忽略大小写，并统一正反斜杠、冗余分隔符与逐字长路径前缀。
    CaseInsensitive,

    /// Linux 按路径原始 UTF-8 字节区分。
    Utf8,
}

impl LocalPathEquivalence {
    /// 返回当前宿主操作系统默认采用的本机路径等价规则。
    pub const fn host_default() -> Self {
        #[cfg(windows)]
        {
            Self::CaseInsensitive
        }

        #[cfg(target_os = "macos")]
        {
            Self::CanonicalUnicode
        }

        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            Self::Utf8
        }
    }

    /// 按本机仓库路径形态返回默认的路径等价规则：
    /// Windows 路径形态（盘符、UNC、逐字前缀或非 POSIX 反斜杠路径）采用大小写不敏感与斜杠归一，
    /// 其余 POSIX 路径形态采用 NFC 规范等价，确保跨宿主平台行为一致。
    pub fn for_repository_path(path: &str) -> Self {
        if is_windows_repository_path(path) {
            Self::CaseInsensitive
        } else {
            Self::CanonicalUnicode
        }
    }

    /// 按当前等价规则判断两个本机路径是否指向同一位置。
    pub fn paths_equal(self, left: &str, right: &str) -> bool {
        match self {
            Self::CanonicalUnicode => left.nfc().eq(right.nfc()),

            Self::CaseInsensitive => {
                windows_path_equivalence_key(left) == windows_path_equivalence_key(right)
            }

            Self::Utf8 => left.as_bytes() == right.as_bytes(),
        }
    }

    /// 按当前等价规则向哈希器写入与 `paths_equal` 严格一致的规范输入。
    pub fn hash_path<H: Hasher>(self, path: &str, state: &mut H) {
        match self {
            Self::CanonicalUnicode => {
                // 与 NFC 相等判断一致，按规范化后的标量序列取哈希，确保等价路径散列值相同。
                for scalar in path.nfc() {
                    scalar.hash(state);
                }
            }

            Self::CaseInsensitive => {
                windows_path_equivalence_key(path).hash(state);
            }

            Self::Utf8 => {
                path.as_bytes().hash(state);
            }
        }
    }
}

/// 判断本机路径字符串是否属于 Windows 路径形态（盘符、UNC、逐字前缀或非 POSIX 含反斜杠路径）。
pub(crate) fn is_windows_repository_path(path: &str) -> bool {
    if NavRepositoryLocation::has_drive_root(path) || NavRepositoryLocation::is_unc_path(path) {
        return true;
    }

    if path.starts_with("//")
        && path
            .as_bytes()
            .get(2)
            .is_some_and(|byte| !matches!(byte, b'/' | b'\\'))
    {
        return true;
    }

    !path.starts_with('/') && path.contains('\\')
}

/// 纯函数规范化 Windows 路径：循环剥离 `\\?\` / `//?/` 前缀、保留无盘符卷 GUID 路径 `\\?\Volume{...}\`、
/// 统一分隔符为 `\`、在根边界内消解 `.` 与 `..`、折叠连续分隔符并移除非根末尾分隔符。
pub fn normalize_windows_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }

    let stripped = match strip_verbatim_prefixes_str(path) {
        StrippedVerbatim::VolumeGuid { guid, tail } => {
            return format_clean_volume_guid_path(guid, tail);
        }

        StrippedVerbatim::Unc(rest) => return normalize_unc_body(rest),
        StrippedVerbatim::Plain(rest) | StrippedVerbatim::Unchanged(rest) => rest,
    };

    if stripped.is_empty() {
        return String::new();
    }

    if has_windows_device_prefix(stripped) {
        return normalize_device_namespace_path(&stripped[4..]);
    }

    let bytes = stripped.as_bytes();

    // 识别双分隔符网络前缀（含 `\\server\share`、`//server/share`、`//server` 与裸 `\\`），避免被误改为单根路径。
    let is_double_sep = bytes.len() >= 2
        && matches!(bytes[0], b'\\' | b'/')
        && matches!(bytes[1], b'\\' | b'/')
        && bytes
            .get(2)
            .is_none_or(|byte| !matches!(byte, b'\\' | b'/'));

    if is_double_sep {
        return normalize_unc_body(&stripped[2..]);
    }

    // 匹配 Windows 盘符前缀（如 `C:\...`、`c:/...` 或驱动器相对路径 `c:foo`）。
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = bytes[0].to_ascii_uppercase() as char;
        let is_rooted = bytes
            .get(2)
            .is_some_and(|byte| matches!(byte, b'/' | b'\\'));
        let rest = if is_rooted {
            &stripped[3..]
        } else {
            &stripped[2..]
        };

        let segments = if is_rooted {
            fold_rooted_path_segments(rest)
        } else {
            fold_relative_path_segments(rest)
        };

        let mut normalized = String::with_capacity(stripped.len() + 1);
        normalized.push(drive);
        normalized.push(':');

        if is_rooted {
            normalized.push('\\');
        }

        append_joined_backslashes(&mut normalized, &segments);
        return normalized;
    }

    let has_leading_sep = matches!(bytes[0], b'/' | b'\\');
    let segments = if has_leading_sep {
        fold_rooted_path_segments(stripped)
    } else {
        fold_relative_path_segments(stripped)
    };

    let mut normalized = String::with_capacity(stripped.len());

    if has_leading_sep {
        normalized.push('\\');
    }

    append_joined_backslashes(&mut normalized, &segments);
    normalized
}

/// 生成跨平台一致的 Windows 大小写不敏感路径等价键：
/// 在 `normalize_windows_path` 基础上按 NTFS 语义保留原始规范化形态（不折叠 NFC / NFD），
/// 并对单字符执行上下文无关大小写折叠，消除词尾希腊字母 `ς` 等上下文偏差。
pub fn windows_path_equivalence_key(path: &str) -> String {
    let mut normalized = normalize_windows_path(path);

    if normalized.is_ascii() {
        normalized.make_ascii_lowercase();
        return normalized;
    }

    let mut folded = String::with_capacity(normalized.len());

    for ch in normalized.chars() {
        if ch.is_ascii() {
            folded.push(ch.to_ascii_lowercase());
        } else {
            for lower in fold_windows_case_char(ch) {
                folded.push(lower);
            }
        }
    }

    folded
}

/// 引擎层仓库位置模型：本机路径或 SSH 主机别名 + 远端路径。
#[derive(Debug, Clone)]
pub enum EngineRepositoryLocation {
    /// 本机仓库，`path` 为工作区绝对路径。
    Local {
        /// 本机工作区路径。
        path: String,
    },

    /// 远端仓库，`host` 为 SSH 主机别名，`path` 为远端工作区路径。
    Remote {
        /// SSH 配置中的主机别名。
        host: String,

        /// 远端工作区路径。
        path: String,
    },
}

impl EngineRepositoryLocation {
    /// 构造本机仓库位置。
    pub fn local(path: impl Into<String>) -> Self {
        Self::Local { path: path.into() }
    }

    /// 构造远端仓库位置。
    pub fn remote(host: impl Into<String>, path: impl Into<String>) -> Self {
        Self::Remote {
            host: host.into(),
            path: path.into(),
        }
    }

    /// 返回不混淆本机与远端的统一显示路径。
    pub fn display_path(&self) -> String {
        match self {
            Self::Local { path } => path.clone(),
            Self::Remote { host, path } => format!("{host}:{path}"),
        }
    }

    /// 返回远端主机别名；本机仓库为 `None`。
    pub fn host(&self) -> Option<&str> {
        match self {
            Self::Local { .. } => None,
            Self::Remote { host, .. } => Some(host.as_str()),
        }
    }

    /// 返回仓库路径原文。
    pub fn path(&self) -> &str {
        match self {
            Self::Local { path } | Self::Remote { path, .. } => path.as_str(),
        }
    }

    /// 返回工作区目录末段名称，对齐 Swift `LocalPath.name` 与 `RemotePosixPath.name`。
    pub fn leaf_name(&self) -> &str {
        match self {
            Self::Local { path } => {
                if NavRepositoryLocation::has_drive_root(path)
                    || NavRepositoryLocation::is_unc_path(path)
                {
                    path.split(['/', '\\'])
                        .rfind(|segment| !segment.is_empty())
                        .unwrap_or(path.as_str())
                } else {
                    path.split('/')
                        .rfind(|segment| !segment.is_empty())
                        .unwrap_or(path.as_str())
                }
            }

            Self::Remote { path, .. } => path
                .split('/')
                .rfind(|segment| !segment.is_empty())
                .unwrap_or(if path.starts_with('/') {
                    "/"
                } else {
                    path.as_str()
                }),
        }
    }

    /// 返回显示在标题或列表里的仓库名；远端仓库带主机前缀。
    pub fn name(&self) -> String {
        match self {
            Self::Local { .. } => self.leaf_name().to_owned(),
            Self::Remote { host, .. } => format!("{host}:{}", self.leaf_name()),
        }
    }

    /// 解析显示路径为引擎仓库位置；复用导航层的 Windows 盘符与主机别名校验规则。
    pub fn parse_display_path(
        display_path: &str,
        kind: Option<LocationKind>,
        legacy_posix: bool,
    ) -> Option<Self> {
        let nav = NavRepositoryLocation::parse_display_path(display_path, kind, legacy_posix)?;

        Some(match nav {
            NavRepositoryLocation::Local { path } => Self::Local { path },
            NavRepositoryLocation::Remote { host, path } => Self::Remote { host, path },
        })
    }

    /// 按调用方指定的本机路径规则比较两个仓库位置；远端位置始终按 UTF-8 字节区分。
    pub fn matches(&self, other: &Self, local_paths: LocalPathEquivalence) -> bool {
        match (self, other) {
            (Self::Local { path: left }, Self::Local { path: right }) => {
                local_paths.paths_equal(left, right)
            }

            (
                Self::Remote {
                    host: left_host,
                    path: left_path,
                },
                Self::Remote {
                    host: right_host,
                    path: right_path,
                },
            ) => {
                left_host.as_bytes() == right_host.as_bytes()
                    && left_path.as_bytes() == right_path.as_bytes()
            }

            _ => false,
        }
    }

    /// 按调用方指定的本机路径规则向哈希器写入与 `matches` 严格一致的散列输入。
    pub fn hash_with<H: Hasher>(&self, local_paths: LocalPathEquivalence, state: &mut H) {
        match self {
            Self::Local { path } => {
                0u8.hash(state);
                local_paths.hash_path(path, state);
            }

            Self::Remote { host, path } => {
                1u8.hash(state);
                host.as_bytes().hash(state);
                path.as_bytes().hash(state);
            }
        }
    }
}

impl PartialEq for EngineRepositoryLocation {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local { path: left }, Self::Local { path: right }) => {
                let left_rule = LocalPathEquivalence::for_repository_path(left);
                let right_rule = LocalPathEquivalence::for_repository_path(right);

                left_rule == right_rule && left_rule.paths_equal(left, right)
            }

            (
                Self::Remote {
                    host: left_host,
                    path: left_path,
                },
                Self::Remote {
                    host: right_host,
                    path: right_path,
                },
            ) => {
                left_host.as_bytes() == right_host.as_bytes()
                    && left_path.as_bytes() == right_path.as_bytes()
            }

            _ => false,
        }
    }
}

impl Eq for EngineRepositoryLocation {}

impl Hash for EngineRepositoryLocation {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Local { path } => {
                let rule = LocalPathEquivalence::for_repository_path(path);

                (0u8, rule).hash(state);
                rule.hash_path(path, state);
            }

            Self::Remote { host, path } => {
                1u8.hash(state);
                host.as_bytes().hash(state);
                path.as_bytes().hash(state);
            }
        }
    }
}

impl Serialize for EngineRepositoryLocation {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Local { path } => {
                let mut state = serializer.serialize_struct("EngineRepositoryLocation", 2)?;
                state.serialize_field("kind", "local")?;
                state.serialize_field("path", path)?;
                state.end()
            }

            Self::Remote { host, path } => {
                let mut state = serializer.serialize_struct("EngineRepositoryLocation", 3)?;
                state.serialize_field("kind", "remote")?;
                state.serialize_field("host", host)?;
                state.serialize_field("path", path)?;
                state.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for EngineRepositoryLocation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct LocalPayload {
            path: String,
        }

        #[derive(Deserialize)]
        struct RemotePayload {
            host: String,
            path: String,
        }

        struct LocationVisitor;

        impl<'de> Visitor<'de> for LocationVisitor {
            type Value = EngineRepositoryLocation;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a repository location string or structured object")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                EngineRepositoryLocation::parse_display_path(value, None, false)
                    .ok_or_else(|| de::Error::custom("invalid repository location string"))
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut kind: Option<String> = None;
                let mut host: Option<String> = None;
                let mut path: Option<String> = None;
                let mut legacy_local: Option<LocalPayload> = None;
                let mut legacy_remote: Option<RemotePayload> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "kind" => kind = Some(map.next_value()?),
                        "host" => host = Some(map.next_value()?),
                        "path" => path = Some(map.next_value()?),
                        "local" => legacy_local = Some(map.next_value()?),
                        "remote" => legacy_remote = Some(map.next_value()?),
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }

                if let Some(kind_str) = kind {
                    let path = path.ok_or_else(|| de::Error::missing_field("path"))?;

                    return match kind_str.as_str() {
                        "local" => Ok(EngineRepositoryLocation::Local { path }),
                        "remote" => {
                            let host = host.ok_or_else(|| de::Error::missing_field("host"))?;
                            Ok(EngineRepositoryLocation::Remote { host, path })
                        }
                        other => Err(de::Error::unknown_variant(other, &["local", "remote"])),
                    };
                }

                if let Some(payload) = legacy_local {
                    return Ok(EngineRepositoryLocation::Local { path: payload.path });
                }

                if let Some(payload) = legacy_remote {
                    return Ok(EngineRepositoryLocation::Remote {
                        host: payload.host,
                        path: payload.path,
                    });
                }

                Err(de::Error::missing_field("kind"))
            }
        }

        deserializer.deserialize_any(LocationVisitor)
    }
}

/// 标准 RFC 4648 Base64 字母表。
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64 解码失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base64DecodeError {
    /// 输入长度不符合 4 字节对齐或填充形式非法。
    InvalidLength,

    /// 出现了不在标准 Base64 字母表中的字符。
    InvalidCharacter(u8),

    /// 填充位置非法或末尾多余位非零。
    InvalidPadding,
}

impl fmt::Display for Base64DecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength => formatter.write_str("invalid base64 length"),
            Self::InvalidCharacter(byte) => write!(formatter, "invalid base64 byte: 0x{byte:02x}"),
            Self::InvalidPadding => formatter.write_str("invalid base64 padding"),
        }
    }
}

impl std::error::Error for Base64DecodeError {}

/// 将字节切片按标准 RFC 4648 规则编码为 Base64 字符串。
pub fn base64_encode(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }

    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);

    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let combined = (b0 << 16) | (b1 << 8) | b2;

        output.push(BASE64_ALPHABET[((combined >> 18) & 0x3F) as usize] as char);
        output.push(BASE64_ALPHABET[((combined >> 12) & 0x3F) as usize] as char);

        if chunk.len() > 1 {
            output.push(BASE64_ALPHABET[((combined >> 6) & 0x3F) as usize] as char);
        } else {
            output.push('=');
        }

        if chunk.len() > 2 {
            output.push(BASE64_ALPHABET[(combined & 0x3F) as usize] as char);
        } else {
            output.push('=');
        }
    }

    output
}

/// 将标准 RFC 4648 Base64 字符串解码为原始字节向量。
pub fn base64_decode(input: &str) -> Result<Vec<u8>, Base64DecodeError> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|byte| !matches!(byte, b'\r' | b'\n' | b' ' | b'\t'))
        .collect();

    if bytes.is_empty() {
        return Ok(Vec::new());
    }

    if !bytes.len().is_multiple_of(4) {
        return Err(Base64DecodeError::InvalidLength);
    }

    let mut output = Vec::with_capacity((bytes.len() / 4) * 3);
    let total_chunks = bytes.len() / 4;

    let (chunks, _) = bytes.as_chunks::<4>();

    for (chunk_index, chunk) in chunks.iter().enumerate() {
        let is_last = chunk_index + 1 == total_chunks;
        let pad_count = match (chunk[2], chunk[3]) {
            (b'=', b'=') => 2,
            (b'=', _) => return Err(Base64DecodeError::InvalidPadding),
            (_, b'=') => 1,
            _ => 0,
        };

        if pad_count > 0 && !is_last {
            return Err(Base64DecodeError::InvalidPadding);
        }

        let v0 = decode_base64_sextet(chunk[0])?;
        let v1 = decode_base64_sextet(chunk[1])?;
        let v2 = if pad_count == 2 {
            0
        } else {
            decode_base64_sextet(chunk[2])?
        };
        let v3 = if pad_count >= 1 {
            0
        } else {
            decode_base64_sextet(chunk[3])?
        };

        let combined = ((v0 as u32) << 18) | ((v1 as u32) << 12) | ((v2 as u32) << 6) | (v3 as u32);
        output.push(((combined >> 16) & 0xFF) as u8);

        if pad_count < 2 {
            output.push(((combined >> 8) & 0xFF) as u8);
        }

        if pad_count == 0 {
            output.push((combined & 0xFF) as u8);
        }
    }

    Ok(output)
}

/// 将单个 Base64 字符映射为 6 位整数值。
fn decode_base64_sextet(byte: u8) -> Result<u8, Base64DecodeError> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(Base64DecodeError::InvalidCharacter(byte)),
    }
}

/// `Vec<u8>` 与 Base64 字符串之间的 Serde 适配器，对齐 Swift `Data` 默认 JSON 编码。
pub mod serde_base64 {
    use super::*;

    /// 将字节数组编码为 Base64 字符串。
    pub fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&base64_encode(bytes))
    }

    /// 将 Base64 字符串解码为字节向量。
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        base64_decode(&text).map_err(de::Error::custom)
    }
}

/// 自然排序词元：连续 ASCII 数字段（记录去零后片段与前导零个数）或单个非数字标量。
enum NaturalToken<'a> {
    /// 数字段：去前导零的切片与前导零数量。
    Digits {
        /// 剥离前导 `'0'` 后的有效数字切片。
        trimmed: &'a str,

        /// 前导 `'0'` 的数量。
        leading_zeros: usize,
    },

    /// 单个非数字 Unicode 标量。
    Char(char),
}

/// 从字符串字节偏移处读取下一个自然排序词元。
fn next_natural_token<'a>(text: &'a str, offset: &mut usize) -> Option<NaturalToken<'a>> {
    let rest = text.get(*offset..)?;

    if rest.is_empty() {
        return None;
    }

    let first_byte = rest.as_bytes()[0];

    if first_byte.is_ascii_digit() {
        let end = rest
            .as_bytes()
            .iter()
            .position(|byte| !byte.is_ascii_digit())
            .unwrap_or(rest.len());
        let run = &rest[..end];
        *offset += end;

        let trimmed = run.trim_start_matches('0');
        let leading_zeros = run.len() - trimmed.len();

        return Some(NaturalToken::Digits {
            trimmed,
            leading_zeros,
        });
    }

    let ch = rest.chars().next()?;
    *offset += ch.len_utf8();
    Some(NaturalToken::Char(ch))
}

/// 比较两个自然排序词元：数字段先比数值再比前导零个数；非数字标量忽略大小写比较。
fn compare_natural_tokens(left: &NaturalToken<'_>, right: &NaturalToken<'_>) -> Ordering {
    match (left, right) {
        (
            NaturalToken::Digits {
                trimmed: left_trimmed,
                leading_zeros: left_zeros,
            },
            NaturalToken::Digits {
                trimmed: right_trimmed,
                leading_zeros: right_zeros,
            },
        ) => left_trimmed
            .len()
            .cmp(&right_trimmed.len())
            .then_with(|| left_trimmed.cmp(right_trimmed))
            .then_with(|| left_zeros.cmp(right_zeros)),

        (NaturalToken::Char(left_ch), NaturalToken::Char(right_ch)) => {
            left_ch.to_lowercase().cmp(right_ch.to_lowercase())
        }

        // 数字段统一映射到 `'0'` 位置与非数字标量比较，确保跨越 `'0'..='9'` 边界保持严格全序。
        (NaturalToken::Digits { .. }, NaturalToken::Char(right_ch)) => {
            '0'.to_lowercase().cmp(right_ch.to_lowercase())
        }

        (NaturalToken::Char(left_ch), NaturalToken::Digits { .. }) => {
            left_ch.to_lowercase().cmp('0'.to_lowercase())
        }
    }
}

/// 模拟 Finder `localizedStandardCompare` 的大小写不敏感自然数字排序；
/// 数字段按数值、前导零个数依次比较，完全平局时以原始字符串字典序决胜，保证确定全序。
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    let mut left_offset = 0;
    let mut right_offset = 0;

    loop {
        let left_token = next_natural_token(left, &mut left_offset);
        let right_token = next_natural_token(right, &mut right_offset);

        match (left_token, right_token) {
            (Some(l), Some(r)) => {
                let order = compare_natural_tokens(&l, &r);

                if order != Ordering::Equal {
                    return order;
                }
            }

            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (None, None) => return left.cmp(right),
        }
    }
}

/// 判断 Windows 原始错误码是否属于可短暂退避重试的文件共享或区域锁冲突。
pub const fn is_retryable_windows_sharing_code(raw_os_error: i32) -> bool {
    raw_os_error == WINDOWS_ERROR_SHARING_VIOLATION || raw_os_error == WINDOWS_ERROR_LOCK_VIOLATION
}

/// 按固定短退避序列重试遇到 Windows 瞬时共享 / 锁冲突的重命名操作；
/// 退避回调可由调用方或测试注入以消除墙钟依赖，超过上限或遇到非共享错误时原样返回底层错误。
pub fn retry_transient_rename_with<F, S>(mut rename_op: F, mut on_backoff: S) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
    S: FnMut(u64),
{
    let mut attempt = 0usize;

    loop {
        match rename_op() {
            Ok(()) => return Ok(()),

            Err(error) => {
                let retryable = error
                    .raw_os_error()
                    .is_some_and(is_retryable_windows_sharing_code);

                if retryable && attempt < WINDOWS_RENAME_RETRY_BACKOFF_MS.len() {
                    on_backoff(WINDOWS_RENAME_RETRY_BACKOFF_MS[attempt]);
                    attempt += 1;
                    continue;
                }

                return Err(error);
            }
        }
    }
}

/// 同目录原子替换目标文件；Windows 下遇到瞬时共享或锁占用时执行有界短退避重试。
pub(crate) fn rename_replacing_with_windows_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        retry_transient_rename_with(
            || fs::rename(from, to),
            |delay_ms| std::thread::sleep(std::time::Duration::from_millis(delay_ms)),
        )
    }

    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}

/// 跨平台同目录临时文件原子写入：先写入并显式关闭句柄再替换目标路径；
/// `create_new` 为 `true` 时若目标已存在则返回 `AlreadyExists` 而不覆盖。
pub fn atomic_write_file(path: &Path, bytes: &[u8], create_new: bool) -> std::io::Result<()> {
    #[cfg(windows)]
    let resolved_path = crate::files::windows_path::to_extended_length_path(path);

    #[cfg(windows)]
    let target_path = resolved_path.as_path();

    #[cfg(not(windows))]
    let target_path = path;

    let parent = target_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty());

    if let Some(dir) = parent {
        crate::files::windows_path::retry_transient_windows_io(|| fs::create_dir_all(dir))?;
    }

    if create_new && target_path.try_exists()? {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "destination file already exists",
        ));
    }

    let file_name = target_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp_name = format!(".{file_name}.{}.tmp", generate_uuid_v4_upper());
    let temp_path = match parent {
        Some(dir) => dir.join(temp_name),
        None => Path::new(&temp_name).to_path_buf(),
    };

    #[cfg(windows)]
    let temp_path = crate::files::windows_path::to_extended_length_path(&temp_path);

    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        file.write_all(bytes)?;
        file.flush()?;

        // 在调用 rename 或 hard_link 前显式释放并关闭文件句柄，防止 Windows 上被打开句柄阻塞替换。
        drop(file);
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = crate::files::remove_local_entry_if_exists(&temp_path);
        return Err(error);
    }

    if create_new {
        match crate::files::windows_path::retry_transient_windows_io(|| {
            fs::hard_link(&temp_path, target_path)
        }) {
            Ok(()) => {
                let _ = crate::files::remove_local_entry_if_exists(&temp_path);
                return Ok(());
            }

            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = crate::files::remove_local_entry_if_exists(&temp_path);
                return Err(error);
            }

            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                if target_path.try_exists()? {
                    let _ = crate::files::remove_local_entry_if_exists(&temp_path);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "destination file already exists",
                    ));
                }
            }

            Err(error) => {
                let _ = crate::files::remove_local_entry_if_exists(&temp_path);
                return Err(error);
            }
        }
    }

    if let Err(error) = rename_replacing_with_windows_retry(&temp_path, target_path) {
        let _ = crate::files::remove_local_entry_if_exists(&temp_path);
        return Err(error);
    }

    Ok(())
}

/// 规范化 UNC 主体（不含前导 `\\`）：保留 `\\server\share` 共享根并在其下消解 `.` 与 `..`。
///
/// 若畸形主体首段为 `.` 或 `?` 且后接分隔符，分别转向设备命名空间或收敛逐字层，确保二次规范化严格幂等。
fn normalize_unc_body(body: &str) -> String {
    let trimmed = body.trim_start_matches(['/', '\\']);

    if trimmed.len() >= 2 && matches!(trimmed.as_bytes()[1], b'/' | b'\\') {
        if trimmed.as_bytes()[0] == b'.' {
            return normalize_device_namespace_path(&trimmed[2..]);
        }

        if trimmed.as_bytes()[0] == b'?' {
            return normalize_windows_path(&trimmed[2..]);
        }
    }

    let mut iter = trimmed
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty());

    let Some(server) = iter.next() else {
        return r"\\".to_owned();
    };

    let mut out = String::with_capacity(body.len() + 2);
    out.push_str(r"\\");
    out.push_str(server);

    let Some(share) = iter.find(|&segment| segment != ".") else {
        return out;
    };

    out.push('\\');
    out.push_str(share);

    let mut stack: Vec<&str> = Vec::new();

    for segment in iter {
        match segment {
            "." => continue,

            ".." => {
                stack.pop();
            }

            other => stack.push(other),
        }
    }

    for segment in stack {
        out.push('\\');
        out.push_str(segment);
    }

    out
}

/// 在绝对根边界内消解 `.` 与 `..` 路径分量，越过根边界的 `..` 直接丢弃。
fn fold_rooted_path_segments(raw: &str) -> Vec<&str> {
    let mut stack = Vec::new();

    for segment in raw.split(['/', '\\']).filter(|segment| !segment.is_empty()) {
        match segment {
            "." => continue,

            ".." => {
                stack.pop();
            }

            other => stack.push(other),
        }
    }

    stack
}

/// 消解相对路径中的 `.` 与 `..` 分量，保留无法抵消的前导 `..`。
fn fold_relative_path_segments(raw: &str) -> Vec<&str> {
    let mut stack: Vec<&str> = Vec::new();

    for segment in raw.split(['/', '\\']).filter(|segment| !segment.is_empty()) {
        match segment {
            "." => continue,

            ".." => {
                if stack.last().is_some_and(|top| *top != "..") {
                    stack.pop();
                } else {
                    stack.push("..");
                }
            }

            other => stack.push(other),
        }
    }

    stack
}

/// 以单个反斜杠连接路径分量并追加到目标缓冲区。
fn append_joined_backslashes(out: &mut String, segments: &[&str]) {
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 {
            out.push('\\');
        }

        out.push_str(segment);
    }
}

/// 对单个 Unicode 标量执行上下文无关的大小写折叠，
/// 使 `'Σ'`、`'σ'`、`'ς'` 等在 NTFS `$UpCase` 下等价的标量收敛到同一小写形式。
fn fold_windows_case_char(ch: char) -> impl Iterator<Item = char> {
    ch.to_uppercase().flat_map(char::to_lowercase)
}
