//! Git LFS v1 指针文件与补丁块双侧指针解析。

use std::collections::HashSet;

/// Git LFS v1 指针规范要求的首行版本声明。
pub const LFS_VERSION_LINE: &str = "version https://git-lfs.github.com/spec/v1";

/// Git LFS 指针文件的字节数上限；超过此大小的内容不视为指针文件。
pub const LFS_MAX_BYTE_COUNT: usize = 1024;

/// Git LFS v1 指针文件解析结果，包含对象的 SHA-256 摘要与原始字节数。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LfsPointer {
    /// 64 位小写十六进制 SHA-256 对象摘要，不含 `sha256:` 前缀。
    pub oid: String,

    /// 原始对象的字节数。
    pub size: u64,
}

impl LfsPointer {
    /// 按已校验的摘要与字节数创建指针；摘要格式或大小超出非负 `i64` 范围时返回 `None`。
    pub fn new(oid: String, size: u64) -> Option<Self> {
        if !is_valid_lfs_oid(&oid) || size > i64::MAX as u64 {
            return None;
        }

        Some(Self { oid, size })
    }

    /// 对象在 LFS `objects/` 存储目录下的相对路径，形如 `ab/cd/abcd…`。
    pub fn object_relative_path(&self) -> String {
        let first: String = self.oid.chars().take(2).collect();
        let second: String = self.oid.chars().skip(2).take(2).collect();

        format!("{first}/{second}/{}", self.oid)
    }
}

/// 单个 Diff 补丁块还原出的旧侧与新侧 Git LFS 指针。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLfsPointers {
    /// 旧侧指针；新增文件为空侧时为 `None`。
    pub old: Option<LfsPointer>,

    /// 新侧指针；删除文件为空侧时为 `None`。
    pub new: Option<LfsPointer>,
}

/// 校验摘要是否为 64 位小写十六进制字符串（`0–9` / `a–f`）。
pub fn is_valid_lfs_oid(oid: &str) -> bool {
    oid.len() == 64
        && oid
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// 从原始字节解析 Git LFS 指针；空数据、含 NUL、超过 1024 字节或格式不符时返回 `None`。
pub fn parse_lfs_pointer(data: &[u8]) -> Option<LfsPointer> {
    if data.is_empty() || data.len() > LFS_MAX_BYTE_COUNT || data.contains(&0) {
        return None;
    }

    // 去掉单个末尾 LF，兼容 LF 与 CRLF 行尾。
    let body = data.strip_suffix(b"\n").unwrap_or(data);
    let lines: Vec<&[u8]> = body.split(|&byte| byte == b'\n').collect();

    parse_lfs_pointer_lines(&lines)
}

/// 从按行拆分的字节序列解析 Git LFS 指针，供 Diff 块按侧还原内容时使用。
pub fn parse_lfs_pointer_lines<T: AsRef<[u8]>>(lines: &[T]) -> Option<LfsPointer> {
    if lines.len() < 3 {
        return None;
    }

    // 按原始每行加回一个换行符计算总字节数，避免把普通文本文件误判为指针。
    let total_bytes = lines
        .iter()
        .try_fold(0usize, |acc, line| acc.checked_add(line.as_ref().len() + 1))?;

    if total_bytes > LFS_MAX_BYTE_COUNT {
        return None;
    }

    let first_line = decode_lfs_line(lines[0].as_ref())?;

    if first_line != LFS_VERSION_LINE {
        return None;
    }

    let mut seen_keys = HashSet::new();
    seen_keys.insert("version");

    let mut oid: Option<String> = None;
    let mut size: Option<u64> = None;

    // 逐行校验键值格式，不允许重复键或值内含空白字符。
    for raw_line in &lines[1..] {
        let line = decode_lfs_line(raw_line.as_ref())?;
        let (key, value) = line.split_once(' ')?;

        if !is_valid_lfs_key(key)
            || value.is_empty()
            || value.chars().any(char::is_whitespace)
            || !seen_keys.insert(key)
        {
            return None;
        }

        if key == "oid" {
            let digest = value.strip_prefix("sha256:")?;

            if !is_valid_lfs_oid(digest) {
                return None;
            }

            oid = Some(digest.to_owned());
        } else if key == "size" {
            if !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }

            let parsed = value.parse::<u64>().ok()?;

            // 与 Swift `LFSPointer.parse` 按有符号 64 位整数解析保持一致，拒绝超过 `i64::MAX` 的声明。
            if parsed > i64::MAX as u64 {
                return None;
            }

            size = Some(parsed);
        }
    }

    Some(LfsPointer {
        oid: oid?,
        size: size?,
    })
}

/// 从单个非组合 Diff 补丁块中还原旧侧与新侧的 Git LFS 指针；任一非空侧不合法时返回 `None`。
pub fn parse_diff_lfs_pointers(
    old_start: i64,
    new_start: i64,
    prefixes: &[u8],
    lines: &[Vec<u8>],
) -> Option<DiffLfsPointers> {
    if prefixes.len() != lines.len() || old_start > 1 || new_start > 1 {
        return None;
    }

    // 分别按前缀收集旧侧（非 `+`）与新侧（非 `-`）的完整行序列。
    let mut old_lines: Vec<&[u8]> = Vec::new();
    let mut new_lines: Vec<&[u8]> = Vec::new();

    for (&prefix, content) in prefixes.iter().zip(lines.iter()) {
        if prefix != b'+' {
            old_lines.push(content.as_slice());
        }

        if prefix != b'-' {
            new_lines.push(content.as_slice());
        }
    }

    // 空侧必须对应起始行号 0，非空侧必须严格符合 Git LFS 指针格式。
    let old = if old_lines.is_empty() {
        if old_start != 0 {
            return None;
        }

        None
    } else {
        Some(parse_lfs_pointer_lines(&old_lines)?)
    };

    let new = if new_lines.is_empty() {
        if new_start != 0 {
            return None;
        }

        None
    } else {
        Some(parse_lfs_pointer_lines(&new_lines)?)
    };

    if old.is_none() && new.is_none() {
        return None;
    }

    Some(DiffLfsPointers { old, new })
}

/// 解码单行指针字节：拒绝 NUL，剥离末尾单个 CR，并严格按 UTF-8 解码。
fn decode_lfs_line(data: &[u8]) -> Option<&str> {
    if data.contains(&0) {
        return None;
    }

    let trimmed = data.strip_suffix(b"\r").unwrap_or(data);
    std::str::from_utf8(trimmed).ok()
}

/// 校验指针键名是否只包含规范允许的 ASCII 小写字母、数字、`.` 与 `-`。
fn is_valid_lfs_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-'))
}
