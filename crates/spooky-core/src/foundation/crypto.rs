//! SHA-256 摘要计算与安全随机字节生成。

use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use super::FoundationError;

/// 计算单个字节切片的 SHA-256 摘要。
pub fn sha256(data: &[u8]) -> [u8; 32] {
    sha256_chunks(&[data])
}

/// 按顺序对多个字节切片执行增量 SHA-256 摘要计算。
pub fn sha256_chunks<T: AsRef<[u8]>>(chunks: &[T]) -> [u8; 32] {
    let mut hasher = Sha256::new();

    for chunk in chunks {
        hasher.update(chunk.as_ref());
    }

    hasher.finalize().into()
}

/// 计算多个字节切片的 SHA-256 摘要，并编码为 64 位小写十六进制字符串。
pub fn sha256_hex<T: AsRef<[u8]>>(chunks: &[T]) -> String {
    let digest = sha256_chunks(chunks);
    let mut hex = String::with_capacity(digest.len() * 2);

    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }

    hex
}

/// 从操作系统安全随机源生成指定长度的随机字节序列。
pub fn random_bytes(count: usize) -> Result<Vec<u8>, FoundationError> {
    if count == 0 {
        return Ok(Vec::new());
    }

    let mut bytes = vec![0u8; count];

    getrandom::fill(&mut bytes).map_err(|_| FoundationError::RandomGenerationFailed)?;

    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_test_vectors() {
        let empty_hex = sha256_hex::<&[u8]>(&[]);
        assert_eq!(
            empty_hex,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let single = sha256(b"abc");
        let chunked = sha256_chunks(&[b"a".as_slice(), b"bc".as_slice()]);
        assert_eq!(single, chunked);
        assert_eq!(
            sha256_hex(&[b"abc"]),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn random_bytes_returns_requested_length_and_entropy() {
        let empty = random_bytes(0).expect("zero-length request should succeed");
        assert!(empty.is_empty());

        let first = random_bytes(32).expect("32 random bytes should succeed");
        let second = random_bytes(32).expect("second 32 random bytes should succeed");

        assert_eq!(first.len(), 32);
        assert_eq!(second.len(), 32);
        assert_ne!(first, second);
    }
}
