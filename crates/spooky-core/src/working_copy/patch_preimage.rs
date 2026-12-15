/// 补丁里一个文件的前像：生成补丁时该文件的对象哈希，应用前据此核对文件是否还是那个版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchPreimage {
    /// 应用前的文件路径，相对仓库根目录；重命名与复制取原路径。
    pub path: String,

    /// `index` 行记录的前像哈希，可能是缩写。
    pub hash: String,
}

/// 一个 `diff --git` 段的文件头扫描状态。
#[derive(Default)]
struct HeaderSection {
    /// 是否还在文件头里；遇到块头或二进制补丁后为 `false`。
    in_header: bool,

    /// `index` 行的前像哈希（小写十六进制）。
    hash: Option<String>,

    /// 前像是否为子模块（模式 `160000`）；子模块在工作区里没有可计算哈希的文件。
    submodule: bool,

    /// `rename from` 或 `copy from` 给出的原路径。
    source: Option<String>,

    /// `---` 行给出的旧路径，已去掉 `-p1` 第一级目录前缀；新增文件为 `None`。
    old_path: Option<String>,
}

impl HeaderSection {
    /// 创建一个处于文件头初始状态的段。
    fn new() -> Self {
        Self {
            in_header: true,
            ..Self::default()
        }
    }

    /// 提取本段可核对的前像；新增文件（全零哈希）、子模块或缺少哈希 / 路径的段返回 `None`。
    fn into_preimage(self) -> Option<PatchPreimage> {
        let hash = self.hash?;

        if self.submodule || hash.bytes().all(|byte| byte == b'0') {
            return None;
        }

        let path = self.source.or(self.old_path)?;
        Some(PatchPreimage { path, hash })
    }

    /// 吸收一行原始字节文件头，仅在命中关注的头字段时才分配字符串解码路径。
    fn read_header(&mut self, line: &[u8]) {
        if let Some(rest) = line.strip_prefix(b"index ") {
            self.read_index(rest);
        } else if let Some(rest) = line.strip_prefix(b"rename from ") {
            let text = String::from_utf8_lossy(rest);
            self.source = header_path(&text);
        } else if let Some(rest) = line.strip_prefix(b"copy from ") {
            let text = String::from_utf8_lossy(rest);
            self.source = header_path(&text);
        } else if line != b"--- /dev/null"
            && let Some(rest) = line.strip_prefix(b"--- ")
        {
            let text = String::from_utf8_lossy(rest);

            // `git apply` 默认按 `-p1` 去掉第一级目录，这里取同样的路径。
            self.old_path = header_path(&text)
                .and_then(|path| path.split_once('/').map(|(_, tail)| tail.to_owned()));
        }
    }

    /// 解析 `index <前像>..<后像>[ <模式>]`；模式为 `160000` 时前像是子模块提交。
    fn read_index(&mut self, value: &[u8]) {
        let mut fields = value
            .split(|&byte| byte == b' ')
            .filter(|field| !field.is_empty());

        let Some(first) = fields.next() else {
            return;
        };

        let second = fields.next();

        let Some(sep_pos) = first.windows(2).position(|window| window == b"..") else {
            return;
        };

        let old = &first[..sep_pos];
        let after_sep = &first[sep_pos + 2..];

        // 仅允许恰好存在一处 `..` 分隔符，且旧哈希非空且全为十六进制。
        if after_sep.windows(2).any(|window| window == b"..")
            || old.is_empty()
            || !old.iter().all(|byte| byte.is_ascii_hexdigit())
        {
            return;
        }

        let lowered: String = old
            .iter()
            .map(|byte| byte.to_ascii_lowercase() as char)
            .collect();

        self.hash = Some(lowered);
        self.submodule = second == Some(b"160000");
    }
}

/// 从 Git 风格补丁的文件头读取前像。
///
/// 只扫描 `diff --git ` 与第一个 `@@ ` 或 `GIT binary patch` 之间的文件头，
/// 块内以 `--- ` 开头的删除行不会被误当作路径；新增文件、子模块与缺失前像的段不列出。
pub fn preimages(patch: &[u8]) -> Vec<PatchPreimage> {
    let mut results = Vec::new();
    let mut section: Option<HeaderSection> = None;

    for line in patch.split(|&byte| byte == b'\n') {
        if line.starts_with(b"diff --git ") {
            if let Some(finished) = section.take().and_then(HeaderSection::into_preimage) {
                results.push(finished);
            }

            section = Some(HeaderSection::new());
            continue;
        }

        // 块头或二进制补丁开始后，本段的文件头已经结束。
        if (line.starts_with(b"@@ ") || line == b"GIT binary patch")
            && let Some(active) = section.as_mut()
        {
            active.in_header = false;
        }

        let Some(active) = section.as_mut() else {
            continue;
        };

        if !active.in_header {
            continue;
        }

        active.read_header(line);
    }

    if let Some(finished) = section.and_then(HeaderSection::into_preimage) {
        results.push(finished);
    }

    results
}

/// 解析文件头里的路径：带引号的按 C 风格反转义，不带引号的去掉 Git 为含空格路径补的行尾 Tab。
pub fn header_path(value: &str) -> Option<String> {
    if !value.starts_with('"') {
        return Some(value.strip_suffix('\t').unwrap_or(value).to_owned());
    }

    unquoted(value, false)
}

/// 反转义 Git 的 C 风格引号路径，八进制转义按原始字节拼回 UTF-8；格式不完整时返回 `None`。
///
/// `requires_end` 为 `true` 时用于必须在闭引号处结束的扩展头字段，闭引号后不可再有字符。
pub fn unquoted(value: &str, requires_end: bool) -> Option<String> {
    let inner = value.strip_prefix('"')?;
    let bytes = inner.as_bytes();
    let mut decoded_bytes: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        let byte = bytes[index];
        index += 1;

        match byte {
            // 结束引号之后不应再有内容，非扩展头中 Git 只会补一个 Tab。
            b'"' => {
                if requires_end && index < bytes.len() {
                    return None;
                }

                return Some(String::from_utf8_lossy(&decoded_bytes).into_owned());
            }

            b'\\' => {
                let escaped = *bytes.get(index)?;
                index += 1;
                let unescaped = unescape_byte(escaped, bytes, &mut index)?;
                decoded_bytes.push(unescaped);
            }

            _ => {
                decoded_bytes.push(byte);
            }
        }
    }

    None
}

/// 解码单个转义序列对应的原始字节；三位八进制转义会继续读取后两位并校验数值 ≤ 255。
fn unescape_byte(escaped: u8, bytes: &[u8], index: &mut usize) -> Option<u8> {
    let simple = match escaped {
        b'a' => Some(7),
        b'b' => Some(8),
        b't' => Some(9),
        b'n' => Some(10),
        b'v' => Some(11),
        b'f' => Some(12),
        b'r' => Some(13),
        b'"' => Some(b'"'),
        b'\\' => Some(b'\\'),
        _ => None,
    };

    if let Some(byte) = simple {
        return Some(byte);
    }

    let d0 = octal_digit(escaped)?;
    let d1 = octal_digit(*bytes.get(*index)?)?;
    let d2 = octal_digit(*bytes.get(*index + 1)?)?;
    *index += 2;

    let value = (d0 as u16) * 64 + (d1 as u16) * 8 + (d2 as u16);

    if value <= 255 {
        Some(value as u8)
    } else {
        None
    }
}

/// 解析单个八进制数字字节（`0`–`7`）。
fn octal_digit(byte: u8) -> Option<u8> {
    if matches!(byte, b'0'..=b'7') {
        Some(byte - b'0')
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_rename_added_and_submodule_sections() {
        let patch = concat!(
            "diff --git \"a/\\344\\275\\240 \\\"q\\\".txt\" \"b/\\344\\275\\240 \\\"q\\\".txt\"\n",
            "index 1111111..2222222 100644\n",
            "--- \"a/\\344\\275\\240 \\\"q\\\".txt\"\n",
            "+++ \"b/\\344\\275\\240 \\\"q\\\".txt\"\n",
            "@@ -1 +1 @@\n",
            "--- 被删掉的一行\n",
            "+++ 新的一行\n",
            "diff --git a/old name.txt b/new name.txt\n",
            "similarity index 90%\n",
            "rename from old name.txt\n",
            "rename to new name.txt\n",
            "index 3333333333333333333333333333333333333333..4444444444444444444444444444444444444444 100644\n",
            "--- a/old name.txt\t\n",
            "+++ b/new name.txt\t\n",
            "@@ -1 +1 @@\n",
            "-a\n",
            "+b\n",
            "diff --git a/added.txt b/added.txt\n",
            "new file mode 100644\n",
            "index 0000000..5555555\n",
            "--- /dev/null\n",
            "+++ b/added.txt\n",
            "@@ -0,0 +1 @@\n",
            "+new\n",
            "diff --git a/module b/module\n",
            "index 6666666..7777777 160000\n",
            "--- a/module\n",
            "+++ b/module\n",
            "@@ -1 +1 @@\n",
            "-Subproject commit 6666666\n",
            "+Subproject commit 7777777\n",
        );

        assert_eq!(
            preimages(patch.as_bytes()),
            vec![
                PatchPreimage {
                    path: "你 \"q\".txt".to_owned(),
                    hash: "1111111".to_owned(),
                },
                PatchPreimage {
                    path: "old name.txt".to_owned(),
                    hash: "3333333333333333333333333333333333333333".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn unquoted_handles_escapes_trailing_content_and_invalid_utf8() {
        assert_eq!(unquoted("\"a\\3\"", false), None);
        assert_eq!(unquoted("\"a", false), None);
        assert_eq!(unquoted("\"a\\400\"", false), None);
        assert_eq!(unquoted("\"a\\x\"", false), None);
        assert_eq!(unquoted("no-quote\"", false), None);

        assert_eq!(
            unquoted("\"\\a\\b\\t\\n\\v\\f\\r\\\"\\\\\"", true),
            Some("\x07\x08\t\n\x0b\x0c\r\"\\".to_owned())
        );

        // 非 UTF-8 的八进制字节应按 U+FFFD 替换，与 Swift `String(decoding:as:UTF8.self)` 一致。
        assert_eq!(unquoted("\"\\377\"", true), Some("\u{FFFD}".to_owned()));
        assert_eq!(
            unquoted("\"\\344\\275a\"", true),
            Some("\u{FFFD}a".to_owned())
        );

        assert_eq!(unquoted("\"a\"\t", false), Some("a".to_owned()));
        assert_eq!(unquoted("\"a\"\t", true), None);
        assert_eq!(unquoted("\"a\"", true), Some("a".to_owned()));
    }

    #[test]
    fn binary_patch_ends_header_and_hex_hash_lowercases() {
        let patch = concat!(
            "diff --git a/img.png b/img.png\n",
            "index ABCD123..EF45678 100644\n",
            "copy from src/old.png\t\n",
            "GIT binary patch\n",
            "--- /dev/null\n",
        );

        assert_eq!(
            preimages(patch.as_bytes()),
            vec![PatchPreimage {
                path: "src/old.png".to_owned(),
                hash: "abcd123".to_owned(),
            }]
        );
    }
}
