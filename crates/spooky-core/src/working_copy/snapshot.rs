use sha2::{Digest, Sha256};

/// 计算工作区 Diff 快照的 SHA-256 指纹：先更新空格拼接的选项参数，再对每个负载依次更新 `"{len}:"` 与负载原文。
pub fn compute_diff_snapshot_fingerprint(arguments: &[String], payloads: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(arguments.join(" ").as_bytes());

    // 每个负载前写入字节长度前缀，防止选项相同但分段边界不同的负载互相冒充。
    for payload in payloads {
        let prefix = format!("{}:", payload.len());
        hasher.update(prefix.as_bytes());
        hasher.update(payload);
    }

    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_fingerprint_matches_length_prefixed_sha256() {
        let args = vec!["--patience".to_owned(), "--ignore-all-space".to_owned()];
        let payloads: [&[u8]; 3] = [b"status", b"staged-diff", b"unstaged-diff"];
        let fp = compute_diff_snapshot_fingerprint(&args, &payloads);

        // 验证格式严格等价于 `arguments.join(" ")` + 每个负载的 `"{len}:"` + 原文。
        let mut expected_hasher = Sha256::new();

        for chunk in [
            b"--patience --ignore-all-space".as_slice(),
            b"6:",
            b"status",
            b"11:",
            b"staged-diff",
            b"13:",
            b"unstaged-diff",
        ] {
            expected_hasher.update(chunk);
        }

        let expected: [u8; 32] = expected_hasher.finalize().into();
        assert_eq!(fp, expected);
    }
}
