//! Windows Credential Manager 目标名可逆编码、分片清单、跨进程锁命名与敏感内存擦零工具。

use std::fmt::{self, Write as _};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering, compiler_fence};

use spooky_core::foundation::random_bytes;
use spooky_core::platform::SecretStoreError;

/// 默认的 Windows Credential Manager `TargetName` 命名空间前缀。
pub const DEFAULT_NAMESPACE_PREFIX: &str = "Spooky/";

/// Win32 `CRED_MAX_GENERIC_TARGET_NAME_LENGTH` 上限（含结尾 NUL 的 UTF-16 码元数）。
pub const MAX_GENERIC_TARGET_NAME_UTF16_LEN: usize = 32_767;

/// Win32 `CRED_MAX_CREDENTIAL_BLOB_SIZE` 单条上限（凭据明文 UTF-8 字节数）。
pub const MAX_CREDENTIAL_BLOB_BYTES: usize = 2_560;

/// 分片凭据允许存储的明文 UTF-8 总字节上限（64 KiB）。
pub const MAX_TOTAL_CREDENTIAL_BYTES: usize = 64 * 1024;

/// Win32 `CRED_MAX_USERNAME_LENGTH` 上限（含结尾 NUL 的 UTF-16 码元数）。
#[cfg(windows)]
pub(super) const MAX_USERNAME_UTF16_LEN: usize = 513;

/// 分片主条目清单魔数前缀；合法 UTF-8 密码禁止内嵌 `\0`，两者天然正交无冲突。
pub(super) const CHUNKED_MANIFEST_MAGIC: &[u8] = b"\0SPOOKY_CHUNKED_V1\n";

/// 辅助分片 `TargetName` 的固定后缀标记；规范百分号编码永不产出 `#`。
pub(super) const CHUNK_TARGET_MARKER: &str = "#part.";

/// 单条凭据允许的最大分片数量（64 KiB / 2560 B 向上取整）。
pub(super) const MAX_CHUNK_COUNT: usize =
    MAX_TOTAL_CREDENTIAL_BYTES.div_ceil(MAX_CREDENTIAL_BLOB_BYTES);

/// 大写十六进制编码字符表。
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// 分片世代号回退单调计数器（仅在系统随机源异常时兜底）。
static FALLBACK_GENERATION_SEQ: AtomicU64 = AtomicU64::new(1);

/// 分片存储主条目的清单头结构。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChunkManifest {
    /// 本次写入的唯一世代标识（仅含 ASCII 字母数字）。
    pub(super) generation: String,

    /// 分片总个数（`1..=MAX_CHUNK_COUNT`）。
    pub(super) count: usize,

    /// 重组后的完整 UTF-8 明文字节长度。
    pub(super) total_len: usize,
}

impl ChunkManifest {
    /// 编码为以 `\0SPOOKY_CHUNKED_V1\n` 开头的紧凑清单字节串。
    pub(super) fn encode(&self) -> Vec<u8> {
        format!(
            "\0SPOOKY_CHUNKED_V1\n{}\n{}\n{}",
            self.generation, self.count, self.total_len
        )
        .into_bytes()
    }

    /// 解析并严格校验分片清单头；魔数不匹配、字段缺失或数值越界时返回 `None`。
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        let remainder = bytes.strip_prefix(CHUNKED_MANIFEST_MAGIC)?;

        if remainder.contains(&0) {
            return None;
        }

        let text = std::str::from_utf8(remainder).ok()?;
        let mut lines = text.split('\n');

        let generation = lines.next()?;
        let count_str = lines.next()?;
        let total_len_str = lines.next()?;

        // 拒绝多余尾部行，确保清单格式严格闭合。
        if lines.next().is_some() {
            return None;
        }

        if generation.is_empty()
            || generation.len() > 32
            || !generation.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            return None;
        }

        let count = count_str.parse::<usize>().ok()?;
        let total_len = total_len_str.parse::<usize>().ok()?;

        if count == 0
            || count > MAX_CHUNK_COUNT
            || total_len == 0
            || total_len > MAX_TOTAL_CREDENTIAL_BYTES
            || count != total_len.div_ceil(MAX_CREDENTIAL_BLOB_BYTES)
        {
            return None;
        }

        Some(Self {
            generation: generation.to_owned(),
            count,
            total_len,
        })
    }
}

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

/// 校验明文密码是否符合总字节上限（64 KiB）且不含内嵌 `\0` 字节。
pub(super) fn validate_password_blob(password: &str) -> Result<(), SecretStoreError> {
    if password.len() > MAX_TOTAL_CREDENTIAL_BYTES || password.as_bytes().contains(&0) {
        return Err(SecretStoreError::UnsupportedItem);
    }

    Ok(())
}

/// 判断字节载荷是否以分片清单魔数开头。
pub(super) fn is_chunk_manifest_blob(bytes: &[u8]) -> bool {
    bytes.starts_with(CHUNKED_MANIFEST_MAGIC)
}

/// 判断 `TargetName` 是否属于辅助分片条目。
pub(super) fn is_chunk_target_name(target_name: &str) -> bool {
    target_name.contains(CHUNK_TARGET_MARKER)
}

/// 构造单个分片条目的 `TargetName`（`<base_target>#part.<gen>.<index>`）并校验 UTF-16 长度上限。
pub(super) fn encode_chunk_target_name(
    base_target: &str,
    generation: &str,
    index: usize,
) -> Result<String, SecretStoreError> {
    let target = format!("{base_target}{CHUNK_TARGET_MARKER}{generation}.{index}");

    let utf16_with_nul = target
        .encode_utf16()
        .count()
        .checked_add(1)
        .ok_or(SecretStoreError::UnsupportedItem)?;

    if utf16_with_nul > MAX_GENERIC_TARGET_NAME_UTF16_LEN {
        return Err(SecretStoreError::UnsupportedItem);
    }

    Ok(target)
}

/// 构造用于清理某条目残留辅助分片的枚举过滤器 `<base_target>#part.*`；超限时返回 `None`。
pub(super) fn encode_chunk_cleanup_filter(base_target: &str) -> Option<String> {
    let filter = format!("{base_target}{CHUNK_TARGET_MARKER}*");
    let utf16_with_nul = filter.encode_utf16().count().checked_add(1)?;

    (utf16_with_nul <= MAX_GENERIC_TARGET_NAME_UTF16_LEN).then_some(filter)
}

/// 按大小写不敏感方式判断给定分片目标名是否属于指定主条目与世代号。
pub(super) fn chunk_belongs_to_generation(
    target_name: &str,
    base_target: &str,
    generation: &str,
) -> bool {
    let expected_prefix = format!("{base_target}{CHUNK_TARGET_MARKER}{generation}.");
    strip_prefix_case_insensitive(target_name, &expected_prefix).is_some()
}

/// 生成与旧世代号不重复的 16 字符小写十六进制分片世代标识。
pub(super) fn generate_chunk_generation(avoid: Option<&str>) -> String {
    loop {
        let bytes = random_bytes(8).unwrap_or_else(|_| fallback_generation_bytes());
        let mut hex = String::with_capacity(bytes.len() * 2);

        for byte in bytes {
            let _ = write!(&mut hex, "{byte:02x}");
        }

        if avoid != Some(hex.as_str()) {
            return hex;
        }
    }
}

/// 计算字节切片的 64 位 FNV-1a 哈希值，用于派生跨进程命名互斥锁标识。
#[cfg(any(windows, test))]
pub(super) fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    let mut hash = OFFSET_BASIS;

    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }

    hash
}

/// 根据规范化命名空间前缀生成 Windows 跨进程命名内核互斥锁名称（大小写不敏感归一）。
#[cfg(any(windows, test))]
pub(super) fn cross_process_mutex_name(namespace_prefix: &str) -> String {
    let lowered = namespace_prefix.to_lowercase();
    let hash = fnv1a_64(lowered.as_bytes());
    format!(r"Local\Spooky.CredentialStore.{hash:016x}")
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
            // 仅允许规范未转义字符集直接出现，拒绝未编码的大写字母、分隔符、通配符或分片 `#` 标记。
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

/// 从 `TargetName` 还原规范 `(service, account)`；不属于当前前缀或格式不合法时返回 `None`。
///
/// 命名空间前缀按大小写不敏感匹配，与 Win32 CredMan 的 `CredReadW` / `CredEnumerateW` 语义一致；
/// 服务名与账户名部分仍严格遵守小写规范百分号编码校验，自然排除 `#part.*` 辅助分片条目。
pub(super) fn decode_target_name(
    namespace_prefix: &str,
    target_name: &str,
) -> Option<(String, String)> {
    validate_namespace_prefix(namespace_prefix).ok()?;

    if is_chunk_target_name(target_name) {
        return None;
    }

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

/// 使用 `write_volatile` 与编译器内存栅栏直接擦零原始字节缓冲指针指向的 `len` 字节。
///
/// # Safety
/// 当 `pointer` 非空且 `len > 0` 时，调用方必须保证 `pointer..pointer.add(len)` 为当前可独占写入的有效内存区域。
#[cfg(any(windows, test))]
pub(super) unsafe fn zeroize_raw_bytes(pointer: *mut u8, len: usize) {
    if pointer.is_null() || len == 0 {
        return;
    }

    for offset in 0..len {
        // SAFETY: 调用方保证 `[pointer, pointer + len)` 范围内全部字节有效可写。
        unsafe {
            ptr::write_volatile(pointer.add(offset), 0);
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

    /// 预分配指定容量的空敏感字节缓冲区，用于分片重组避免多次扩容残留旧堆块。
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
        }
    }

    /// 向缓冲区末尾追加一段敏感字节。
    pub(super) fn extend_from_slice(&mut self, slice: &[u8]) {
        self.bytes.extend_from_slice(slice);
    }

    /// 以只读字节切片借用内部数据。
    pub(super) fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    /// 返回当前有效字节数。
    pub(super) fn len(&self) -> usize {
        self.bytes.len()
    }

    /// 以可变裸指针借用内部数据，供 Win32 结构体写入前传递。
    #[cfg(windows)]
    pub(super) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.bytes.as_mut_ptr()
    }

    /// 将内部字节所有权直接转为 `SecretString`（零额外未保护明文拷贝），遇到非法 UTF-8 或内嵌 `\0` 时擦零并报错。
    pub(super) fn into_secret_string(mut self) -> Result<SecretString, SecretStoreError> {
        if self.bytes.contains(&0) {
            return Err(SecretStoreError::UnsupportedItem);
        }

        let raw = std::mem::take(&mut self.bytes);

        match String::from_utf8(raw) {
            Ok(text) => Ok(SecretString::new(text)),

            Err(error) => {
                let mut invalid = error.into_bytes();
                zeroize_bytes(&mut invalid);
                Err(SecretStoreError::UnsupportedItem)
            }
        }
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

/// 进程内缓存与迁移专用的敏感字符串包装器：释放时擦零字节且 `Debug` 永不输出明文。
#[derive(Clone)]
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

/// 判断字节是否可直接作为 `TargetName` 组件中的明文字符保留。
///
/// 仅保留小写 ASCII 字母、数字与 `-` / `_` / `.`，其余字节（含大写字母、特殊符号与非 ASCII UTF-8 字节）
/// 统一编码为 `%XX`；这既彻底杜绝 `/`、`*`、`?`、`:`、`\`、`%`、`#` 的分隔符与通配符逃逸，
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

/// 按大小写不敏感方式剥离前缀，返回剩余切片；逐字符比对以安全兼容非 ASCII UTF-8 边界。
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

/// 当系统随机源不可用时，混合进程标识与递增序号构造 8 字节世代标识。
fn fallback_generation_bytes() -> Vec<u8> {
    let seq = FALLBACK_GENERATION_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let mixed = seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ pid.rotate_left(32);

    mixed.to_be_bytes().to_vec()
}
