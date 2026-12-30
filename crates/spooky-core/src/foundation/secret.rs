//! 跨平台内存擦零敏感字节容器，用于承载 GPG 口令、批处理脚本与导出的私钥字节。

use std::fmt;
use std::ptr;
use std::sync::atomic::{Ordering, compiler_fence};

/// 使用 `write_volatile` 与编译器内存栅栏逐字节擦零切片，防止编译器优化掉清理逻辑。
pub fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` 来自合法可变切片，逐字节易失写入 0 不会越界或破坏对齐。
        unsafe {
            ptr::write_volatile(byte, 0);
        }
    }

    compiler_fence(Ordering::SeqCst);
}

/// 销毁时自动以 `write_volatile` 与 `SeqCst` 编译器内存栅栏擦零堆缓冲区的敏感字节容器。
#[derive(Clone, PartialEq, Eq)]
pub struct SecretBytes {
    /// 原始敏感字节数据。
    bytes: Vec<u8>,
}

impl SecretBytes {
    /// 接管原始字节缓冲区所有权，释放时自动擦零。
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// 接管字符串底层字节缓冲区所有权，避免额外复制明文。
    pub fn from_string(text: String) -> Self {
        Self {
            bytes: text.into_bytes(),
        }
    }

    /// 预分配指定容量的空敏感字节容器，便于一次性拼装而不因扩容残留旧堆块。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
        }
    }

    /// 向缓冲区末尾追加一段敏感字节。
    pub fn extend_from_slice(&mut self, slice: &[u8]) {
        self.bytes.extend_from_slice(slice);
    }

    /// 以只读字节切片借用内部敏感数据。
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    /// 返回当前有效字节数。
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// 返回缓冲区是否为空。
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// 立即就地擦零有效字节区与已分配剩余容量。
    fn zeroize_in_place(&mut self) {
        zeroize_bytes(&mut self.bytes);

        for slot in self.bytes.spare_capacity_mut() {
            // SAFETY: `slot` 指向当前 `Vec` 已分配容量内的有效可写字节。
            unsafe {
                ptr::write_volatile(slot.as_mut_ptr(), 0);
            }
        }

        compiler_fence(Ordering::SeqCst);
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.zeroize_in_place();
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretBytes([REDACTED])")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_bytes_stores_reads_and_redacts_debug_output() {
        let mut built = SecretBytes::with_capacity(16);
        built.extend_from_slice(b"top-");
        built.extend_from_slice(b"secret-pass");

        assert_eq!(built.as_slice(), b"top-secret-pass");
        assert_eq!(built.len(), 15);
        assert!(!built.is_empty());

        let from_str = SecretBytes::from_string("top-secret-pass".to_owned());
        assert_eq!(from_str, built);

        let empty = SecretBytes::new(Vec::new());
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);

        let debug_text = format!("{built:?}");
        assert_eq!(debug_text, "SecretBytes([REDACTED])");
        assert!(!debug_text.contains("top-secret-pass"));
    }

    #[test]
    fn zeroize_clears_active_slice_and_spare_capacity() {
        let mut raw = b"sensitive-key-material".to_vec();
        zeroize_bytes(&mut raw);
        assert!(raw.iter().all(|&byte| byte == 0));

        // 构造带尾部剩余容量的敏感容器，并写入缩减后的长度，验证有效区与剩余容量均会被擦零。
        let mut secret = SecretBytes::with_capacity(32);
        secret.extend_from_slice(b"passphrase-payload-0123456789");
        secret.bytes.truncate(10);

        secret.zeroize_in_place();

        assert!(secret.bytes.iter().all(|&byte| byte == 0));

        for slot in secret.bytes.spare_capacity_mut() {
            // SAFETY: `zeroize_in_place` 已对全部剩余容量槽位执行了 `write_volatile(0)` 初始化。
            let value = unsafe { slot.assume_init() };
            assert_eq!(value, 0);
        }
    }
}
