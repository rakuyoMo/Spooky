//! Windows Credential Manager 目标名可逆编码、长度校验与敏感内存擦零工具。

use std::fmt;
use std::ptr;
use std::sync::atomic::{Ordering, compiler_fence};

use spooky_core::platform::SecretStoreError;

/// 默认的 Windows Credential Manager `TargetName` 命名空间前缀。
pub const DEFAULT_NAMESPACE_PREFIX: &str = "Spooky/";

/// Win32 `CRED_MAX_GENERIC_TARGET_NAME_LENGTH` 上限（含结尾 NUL 的 UTF-16 码元数）。
pub const MAX_GENERIC_TARGET_NAME_UTF16_LEN: usize = 32_767;

/// Win32 `CRED_MAX_CREDENTIAL_BLOB_SIZE` 上限（凭据明文 UTF-8 字节数）。
pub const MAX_CREDENTIAL_BLOB_BYTES: usize = 2_560;

/// Win32 `CRED_MAX_USERNAME_LENGTH` 上限（含结尾 NUL 的 UTF-16 码元数）。
#[cfg(windows)]
pub(super) const MAX_USERNAME_UTF16_LEN: usize = 513;

/// 大写十六进制编码字符表。
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// 规范化命名空间前缀：非空且未以 `/` 结尾时补齐 `/`，避免相近前缀串匹配。
pub(super) fn normalize_namespace_prefix(prefix: &str) -> String {
    if prefix.is_empty() || prefix.ends_with('/') {
        return prefix.to_owned();
    }

    format!("{prefix}/")
}

/// 校验命名空间前缀是否合法：禁止为空、禁止控制字符以及 `*` / `?` 通配符。
pub(super) fn validate_namespace_prefix(prefix: &str) -> Result<(), SecretStoreError> {
    let invalid = prefix.is_empty()
        || !prefix.ends_with('/')
        || prefix
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '*' | '?'));

    if invalid {
        return Err(SecretStoreError::UnsupportedItem);
    }

    Ok(())
}

/// 校验服务名是否合法：禁止为空或包含任意 Unicode 控制字符。
pub(super) fn validate_service(service: &str) -> Result<(), SecretStoreError> {
    if service.is_empty() || service.chars().any(char::is_control) {
        return Err(SecretStoreError::UnsupportedItem);
    }

    Ok(())
}

/// 校验账户名是否合法：禁止包含任意 Unicode 控制字符（允许空账户名）。
pub(super) fn validate_account(account: &str) -> Result<(), SecretStoreError> {
    if account.chars().any(char::is_control) {
        return Err(SecretStoreError::UnsupportedItem);
    }

    Ok(())
}

/// 校验密码 UTF-8 字节长度是否超过 Windows CredMan 的 2560 字节上限。
pub(super) fn validate_password_blob(password: &str) -> Result<(), SecretStoreError> {
    if password.len() > MAX_CREDENTIAL_BLOB_BYTES {
        return Err(SecretStoreError::UnsupportedItem);
    }

    Ok(())
}

/// 判断字节是否可直接作为 `TargetName` 组件中的明文字符保留。
///
/// 仅保留小写 ASCII 字母、数字与 `-` / `_` / `.`，其余字节（含大写字母、特殊符号与非 ASCII UTF-8 字节）
/// 统一编码为 `%XX`；这既彻底杜绝 `/`、`*`、`?`、`:`、`\`、`%` 的分隔符与通配符逃逸，
/// 也保证编码结果在 Windows CredMan 大小写不敏感比较下依然严格无碰撞。
fn is_unencoded_byte(byte: u8) -> bool {
    matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.')
}

/// 将单个十六进制 ASCII 字符解析为 `0..=15` 数值。
fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 对 `service` 或 `account` 执行可逆、无碰撞且大小写不敏感安全的百分号编码。
pub(super) fn encode_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());

    for &byte in value.as_bytes() {
        if is_unencoded_byte(byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX_UPPER[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX_UPPER[usize::from(byte & 0x0F)]));
        }
    }

    encoded
}

/// 反向解码单个规范百分号编码组件；遇到非法转义、非规范编码或非法 UTF-8 时返回 `None`。
pub(super) fn decode_component(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        let byte = bytes[index];

        if byte == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }

            let high = decode_hex_nibble(bytes[index + 1])?;
            let low = decode_hex_nibble(bytes[index + 2])?;
            let value = (high << 4) | low;

            // 拒绝非规范转义（如将 `a` 写成 `%61`），确保 `(service, account)` 与规范 `TargetName` 一一对应。
            if is_unencoded_byte(value) {
                return None;
            }

            decoded.push(value);
            index += 3;
        } else {
            // 仅允许规范未转义字符集直接出现，拒绝未编码的大写字母、分隔符或通配符。
            if !is_unencoded_byte(byte) {
                return None;
            }

            decoded.push(byte);
            index += 1;
        }
    }

    String::from_utf8(decoded).ok()
}

/// 将 `(service, account)` 编码为 `<prefix><encoded_service>/<encoded_account>`，并核对 UTF-16 上限。
pub(super) fn encode_target_name(
    namespace_prefix: &str,
    service: &str,
    account: &str,
) -> Result<String, SecretStoreError> {
    validate_namespace_prefix(namespace_prefix)?;
    validate_service(service)?;
    validate_account(account)?;

    let encoded_service = encode_component(service);
    let encoded_account = encode_component(account);

    // 同步核对目标名与对应服务枚举过滤器的 UTF-16 长度上限（均含结尾 NUL），防止写出无法被枚举的条目。
    let prefix_utf16_len = namespace_prefix.encode_utf16().count();

    let target_utf16_with_nul = prefix_utf16_len
        .checked_add(encoded_service.len())
        .and_then(|len| len.checked_add(1))
        .and_then(|len| len.checked_add(encoded_account.len()))
        .and_then(|len| len.checked_add(1))
        .ok_or(SecretStoreError::UnsupportedItem)?;

    let filter_utf16_with_nul = prefix_utf16_len
        .checked_add(encoded_service.len())
        .and_then(|len| len.checked_add(2))
        .and_then(|len| len.checked_add(1))
        .ok_or(SecretStoreError::UnsupportedItem)?;

    if target_utf16_with_nul > MAX_GENERIC_TARGET_NAME_UTF16_LEN
        || filter_utf16_with_nul > MAX_GENERIC_TARGET_NAME_UTF16_LEN
    {
        return Err(SecretStoreError::UnsupportedItem);
    }

    let mut target = String::with_capacity(
        namespace_prefix.len() + encoded_service.len() + 1 + encoded_account.len(),
    );
    target.push_str(namespace_prefix);
    target.push_str(&encoded_service);
    target.push('/');
    target.push_str(&encoded_account);

    Ok(target)
}

/// 构造用于 `CredEnumerateW` 的服务枚举前缀通配符 `<prefix><encoded_service>/*`。
pub(super) fn encode_service_filter(
    namespace_prefix: &str,
    service: &str,
) -> Result<String, SecretStoreError> {
    validate_namespace_prefix(namespace_prefix)?;
    validate_service(service)?;

    let encoded_service = encode_component(service);
    let prefix_utf16_len = namespace_prefix.encode_utf16().count();

    let filter_utf16_with_nul = prefix_utf16_len
        .checked_add(encoded_service.len())
        .and_then(|len| len.checked_add(2))
        .and_then(|len| len.checked_add(1))
        .ok_or(SecretStoreError::UnsupportedItem)?;

    if filter_utf16_with_nul > MAX_GENERIC_TARGET_NAME_UTF16_LEN {
        return Err(SecretStoreError::UnsupportedItem);
    }

    let mut filter = String::with_capacity(namespace_prefix.len() + encoded_service.len() + 2);
    filter.push_str(namespace_prefix);
    filter.push_str(&encoded_service);
    filter.push_str("/*");

    Ok(filter)
}

/// 按大小写不敏感方式剥离命名空间前缀，返回剩余切片；逐字符比对以安全兼容非 ASCII UTF-8 边界。
fn strip_prefix_case_insensitive<'a>(target_name: &'a str, prefix: &str) -> Option<&'a str> {
    if let Some(remainder) = target_name.strip_prefix(prefix) {
        return Some(remainder);
    }

    let mut target_chars = target_name.char_indices();

    for expected in prefix.chars() {
        let (_, actual) = target_chars.next()?;

        if actual != expected && !actual.to_lowercase().eq(expected.to_lowercase()) {
            return None;
        }
    }

    let remainder_offset = target_chars
        .next()
        .map_or(target_name.len(), |(offset, _)| offset);

    Some(&target_name[remainder_offset..])
}

/// 从 `TargetName` 还原规范 `(service, account)`；不属于当前前缀或格式不合法时返回 `None`。
///
/// 命名空间前缀按大小写不敏感匹配，与 Win32 CredMan 的 `CredReadW` / `CredEnumerateW` 语义一致；
/// 服务名与账户名部分仍严格遵守小写规范百分号编码校验。
pub(super) fn decode_target_name(
    namespace_prefix: &str,
    target_name: &str,
) -> Option<(String, String)> {
    validate_namespace_prefix(namespace_prefix).ok()?;

    let remainder = strip_prefix_case_insensitive(target_name, namespace_prefix)?;
    let (encoded_service, encoded_account) = remainder.split_once('/')?;

    // 规范编码后的服务名与账户名均不含 `/`，多余的 `/` 视为外来条目并忽略。
    if encoded_account.contains('/') {
        return None;
    }

    let service = decode_component(encoded_service)?;
    let account = decode_component(encoded_account)?;

    validate_service(&service).ok()?;
    validate_account(&account).ok()?;

    Some((service, account))
}

/// 使用 `write_volatile` 与编译器内存栅栏逐字节擦零切片，防止编译器优化掉清理逻辑。
pub(super) fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` 来自合法可变切片，逐字节易失写入 0 不会越界或破坏对齐。
        unsafe {
            ptr::write_volatile(byte, 0);
        }
    }

    compiler_fence(Ordering::SeqCst);
}

/// 使用 `write_volatile` 与编译器内存栅栏逐码元擦零 UTF-16 切片。
#[cfg(any(windows, test))]
pub(super) fn zeroize_u16(units: &mut [u16]) {
    for unit in units.iter_mut() {
        // SAFETY: `unit` 来自合法可变切片，逐码元易失写入 0 不会越界或破坏对齐。
        unsafe {
            ptr::write_volatile(unit, 0);
        }
    }

    compiler_fence(Ordering::SeqCst);
}

/// 销毁时自动以 `write_volatile` 擦零堆内存的敏感字节缓冲区。
pub(super) struct ZeroizingBytes {
    /// 原始敏感字节数据。
    bytes: Vec<u8>,
}

impl ZeroizingBytes {
    /// 接管原始字节缓冲区所有权，并在释放时自动擦零。
    #[cfg(any(windows, test))]
    pub(super) fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// 以只读字节切片借用内部数据。
    pub(super) fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    /// 返回当前有效字节数。
    #[cfg(any(windows, test))]
    pub(super) fn len(&self) -> usize {
        self.bytes.len()
    }

    /// 以可变裸指针借用内部数据，供 Win32 结构体写入前传递。
    #[cfg(windows)]
    pub(super) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.bytes.as_mut_ptr()
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.bytes);
    }
}

impl fmt::Debug for ZeroizingBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ZeroizingBytes([REDACTED])")
    }
}

/// 销毁时自动以 `write_volatile` 擦零的以 NUL 结尾的 UTF-16 宽字符串缓冲区。
#[cfg(any(windows, test))]
pub(super) struct ZeroizingWideString {
    /// 以 `0u16` 结尾的 UTF-16 码元序列。
    units: Vec<u16>,
}

#[cfg(any(windows, test))]
impl ZeroizingWideString {
    /// 将 UTF-8 字符串编码为以 NUL 结尾的 UTF-16 缓冲区，精确预分配容量以避免扩容残留未擦零旧堆块。
    pub(super) fn from_str_nul(value: &str) -> Self {
        let mut units = Vec::with_capacity(value.encode_utf16().count() + 1);
        units.extend(value.encode_utf16());
        units.push(0);

        Self { units }
    }

    /// 返回包含结尾 NUL 在内的 UTF-16 码元总数。
    pub(super) fn len(&self) -> usize {
        self.units.len()
    }

    /// 返回只读宽字符串指针（`PCWSTR`）。
    #[cfg(windows)]
    pub(super) fn as_ptr(&self) -> *const u16 {
        self.units.as_ptr()
    }

    /// 返回可变宽字符串指针（`PWSTR`）。
    #[cfg(windows)]
    pub(super) fn as_mut_ptr(&mut self) -> *mut u16 {
        self.units.as_mut_ptr()
    }
}

#[cfg(any(windows, test))]
impl Drop for ZeroizingWideString {
    fn drop(&mut self) {
        zeroize_u16(&mut self.units);
    }
}

#[cfg(any(windows, test))]
impl fmt::Debug for ZeroizingWideString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ZeroizingWideString([REDACTED])")
    }
}

/// 进程内缓存专用的敏感字符串包装器：释放时擦零字节且 `Debug` 永不输出明文。
pub(super) struct SecretString {
    /// 受保护的明文凭据。
    value: String,
}

impl SecretString {
    /// 封装一段明文凭据字符串。
    pub(super) fn new(value: String) -> Self {
        Self { value }
    }

    /// 以只读字符串切片访问受保护内容。
    pub(super) fn expose(&self) -> &str {
        &self.value
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // SAFETY: 全部写入 `0u8`（ASCII NUL）仍保持合法 UTF-8 不变量，随后立即清空并释放缓冲区。
        unsafe {
            zeroize_bytes(self.value.as_bytes_mut());
        }

        self.value.clear();
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}
