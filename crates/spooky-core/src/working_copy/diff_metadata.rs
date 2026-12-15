//! Git diff 扩展头中的文件模式、增删状态与重命名元数据解析。

/// Git 扩展头中六位八进制模式对应的文件类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffFileModeKind {
    /// 普通文件（`100644`）。
    Regular,

    /// 可执行文件（`100755`）。
    Executable,

    /// 符号链接（`120000`）。
    SymbolicLink,

    /// 目录树（`040000`）。
    Directory,

    /// 子模块（`160000`）。
    Submodule,

    /// 不存在或其它合法六位八进制模式（如 `000000`、`100600`）。
    Unspecified,
}

/// Git 扩展头中的六位八进制文件模式，保留原始文本并派生文件类别。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiffFileMode {
    /// Git 输出的原始六位八进制模式文本。
    pub value: String,
}

impl DiffFileMode {
    /// 只接受六位 ASCII 八进制数字（`0`–`7`），避免把损坏字段解释成普通文件。
    pub fn new(value: &str) -> Option<Self> {
        let is_valid = value.len() == 6 && value.bytes().all(|byte| (b'0'..=b'7').contains(&byte));

        if !is_valid {
            return None;
        }

        Some(Self {
            value: value.to_owned(),
        })
    }

    /// 返回该模式对应的文件摘要类别。
    pub fn kind(&self) -> DiffFileModeKind {
        match self.value.as_str() {
            "100644" => DiffFileModeKind::Regular,
            "100755" => DiffFileModeKind::Executable,
            "120000" => DiffFileModeKind::SymbolicLink,
            "040000" => DiffFileModeKind::Directory,
            "160000" => DiffFileModeKind::Submodule,
            _ => DiffFileModeKind::Unspecified,
        }
    }
}

/// 已解码的重命名原路径、新路径与相似度百分比。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFileRename {
    /// 原文件的完整相对路径。
    pub old_path: String,

    /// 新文件的完整相对路径。
    pub new_path: String,

    /// Git 检测到的相似度百分比，范围为 `0..=100`。
    pub similarity: u8,
}

/// 从 Git diff 扩展头一次解析出的文件模式、增删标记与重命名摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFileMetadata {
    /// 各父侧的模式列表，按父提交顺序保留重复项与零模式。
    pub old_modes: Vec<DiffFileMode>,

    /// 结果侧的模式；缺失或无合法字段时为空。
    pub new_mode: Option<DiffFileMode>,

    /// 存在合法 `new file mode ` 头时的明确新建标记。
    pub is_added: bool,

    /// 存在合法 `deleted file mode ` 头时的明确删除标记。
    pub is_deleted: bool,

    /// `rename from `、`rename to ` 与 `similarity index ` 均合法时保留的重命名信息。
    pub rename: Option<DiffFileRename>,
}

/// 从文件段的原始扩展头解析结构化元数据，不从有歧义的 `diff --git` 路径头猜测路径。
pub fn parse_diff_file_metadata(headers: &[String]) -> DiffFileMetadata {
    let added = header_value("new file mode ", headers).and_then(DiffFileMode::new);
    let deleted = header_value("deleted file mode ", headers).and_then(parse_modes);
    let is_added = added.is_some();
    let is_deleted = deleted.is_some();
    let rename = parse_rename(headers);

    let (old_modes, new_mode) = if let Some(added_mode) = added {
        (Vec::new(), Some(added_mode))
    } else if let Some(deleted_modes) = deleted {
        (deleted_modes, None)
    } else if let Some(combined) = header_value("mode ", headers) {
        let sides: Vec<&str> = combined.split("..").collect();

        if sides.len() == 2 {
            (
                parse_modes(sides[0]).unwrap_or_default(),
                DiffFileMode::new(sides[1]),
            )
        } else {
            (Vec::new(), None)
        }
    } else if headers
        .iter()
        .any(|header| header.starts_with("old mode ") || header.starts_with("new mode "))
    {
        let old_modes = header_value("old mode ", headers)
            .and_then(DiffFileMode::new)
            .into_iter()
            .collect();
        let new_mode = header_value("new mode ", headers).and_then(DiffFileMode::new);

        (old_modes, new_mode)
    } else {
        parse_index_modes(headers)
    };

    DiffFileMetadata {
        old_modes,
        new_mode,
        is_added,
        is_deleted,
        rename,
    }
}

/// 从 `index <old>..<new>[ <mode>]` 推算各父侧与结果侧模式。
fn parse_index_modes(headers: &[String]) -> (Vec<DiffFileMode>, Option<DiffFileMode>) {
    let fields: Vec<&str> = header_value("index ", headers)
        .map(|value| value.split(' ').filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();

    let mode = if fields.len() == 2 {
        DiffFileMode::new(fields[1])
    } else {
        None
    };

    // 多父组合 Diff 的旧哈希以逗号分隔，按逗号段数推算父提交数量。
    let parent_count = fields
        .first()
        .and_then(|hash_pair| hash_pair.split("..").next())
        .map(|old_hashes| {
            old_hashes
                .split(',')
                .filter(|part| !part.is_empty())
                .count()
        })
        .unwrap_or(1);

    let old_modes = mode
        .as_ref()
        .map(|parsed| vec![parsed.clone(); parent_count])
        .unwrap_or_default();

    (old_modes, mode)
}

/// 解析以逗号分隔的逐父模式列表；任一字段不合法即整组返回空。
fn parse_modes(value: &str) -> Option<Vec<DiffFileMode>> {
    let parts: Vec<&str> = value.split(',').collect();
    let result: Vec<DiffFileMode> = parts
        .iter()
        .filter_map(|part| DiffFileMode::new(part))
        .collect();

    if result.len() == parts.len() {
        Some(result)
    } else {
        None
    }
}

/// 仅当重命名的两条路径与相似度均合法时返回 `DiffFileRename`。
fn parse_rename(headers: &[String]) -> Option<DiffFileRename> {
    let old_path = header_value("rename from ", headers).and_then(parse_rename_path)?;
    let new_path = header_value("rename to ", headers).and_then(parse_rename_path)?;
    let similarity = header_value("similarity index ", headers)?;
    let digits = similarity.strip_suffix('%')?;

    let is_digits = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());

    if !is_digits {
        return None;
    }

    let percent = digits.parse::<u8>().ok()?;

    if percent > 100 {
        return None;
    }

    Some(DiffFileRename {
        old_path,
        new_path,
        similarity: percent,
    })
}

/// 解码重命名路径；以双引号开头时要求闭引号为字段末尾且反转义后非空。
fn parse_rename_path(value: &str) -> Option<String> {
    let decoded = if value.starts_with('"') {
        super::patch_preimage::unquoted(value, true)?
    } else {
        value.to_owned()
    };

    if decoded.is_empty() {
        None
    } else {
        Some(decoded)
    }
}

/// 提取首个匹配前缀的扩展头正文，保留其后的所有空白字符。
fn header_value<'a>(prefix: &str, headers: &'a [String]) -> Option<&'a str> {
    headers
        .iter()
        .find_map(|header| header.strip_prefix(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验合法与非法六位八进制模式的识别结果。
    #[test]
    fn mode_validation_and_kinds() {
        let cases = [
            ("100644", DiffFileModeKind::Regular),
            ("100755", DiffFileModeKind::Executable),
            ("120000", DiffFileModeKind::SymbolicLink),
            ("040000", DiffFileModeKind::Directory),
            ("160000", DiffFileModeKind::Submodule),
            ("000000", DiffFileModeKind::Unspecified),
            ("100600", DiffFileModeKind::Unspecified),
        ];

        for (raw, expected_kind) in cases {
            let mode = DiffFileMode::new(raw).expect("有效八进制模式应当解析成功");
            assert_eq!(mode.value, raw);
            assert_eq!(mode.kind(), expected_kind);
        }

        let invalid = [
            "",
            "644",
            "100648",
            "100644,100755",
            "-00644",
            " 100644",
            "100644 ",
            "Regular",
        ];

        for raw in invalid {
            assert!(DiffFileMode::new(raw).is_none());
        }
    }

    /// 校验扩展头模式优先级与多父索引推导规则。
    #[test]
    fn metadata_mode_priority_and_combined() {
        let added = parse_diff_file_metadata(&[
            "diff --git a/f b/f".to_owned(),
            "new file mode 100755".to_owned(),
            "index 0000000..1111111".to_owned(),
        ]);

        assert!(added.is_added);
        assert!(!added.is_deleted);
        assert!(added.old_modes.is_empty());
        assert_eq!(
            added.new_mode.as_ref().map(|m| m.value.as_str()),
            Some("100755")
        );

        let deleted_combined = parse_diff_file_metadata(&[
            "diff --cc f".to_owned(),
            "deleted file mode 100644,100755".to_owned(),
        ]);

        assert!(!deleted_combined.is_added);
        assert!(deleted_combined.is_deleted);
        assert_eq!(
            deleted_combined
                .old_modes
                .iter()
                .map(|m| m.value.as_str())
                .collect::<Vec<_>>(),
            vec!["100644", "100755"]
        );
        assert!(deleted_combined.new_mode.is_none());

        let combined_mode = parse_diff_file_metadata(&[
            "diff --cc f".to_owned(),
            "mode 000000,100644..100755".to_owned(),
        ]);

        assert_eq!(
            combined_mode
                .old_modes
                .iter()
                .map(|m| m.value.as_str())
                .collect::<Vec<_>>(),
            vec!["000000", "100644"]
        );
        assert_eq!(
            combined_mode.new_mode.as_ref().map(|m| m.value.as_str()),
            Some("100755")
        );

        let mode_change = parse_diff_file_metadata(&[
            "diff --git a/f b/f".to_owned(),
            "old mode 100644".to_owned(),
            "new mode 100755".to_owned(),
        ]);

        assert_eq!(
            mode_change.old_modes.first().map(|m| m.kind()),
            Some(DiffFileModeKind::Regular)
        );
        assert_eq!(
            mode_change.new_mode.as_ref().map(|m| m.kind()),
            Some(DiffFileModeKind::Executable)
        );

        let index_combined = parse_diff_file_metadata(&[
            "diff --cc f".to_owned(),
            "index aaa,bbb,ccc..ddd 100755".to_owned(),
        ]);

        assert_eq!(index_combined.old_modes.len(), 3);
        assert!(index_combined.old_modes.iter().all(|m| m.value == "100755"));
        assert_eq!(
            index_combined.new_mode.as_ref().map(|m| m.value.as_str()),
            Some("100755")
        );
    }

    /// 校验重命名字段必须三者全合法，局部损坏不影响模式解析。
    #[test]
    fn rename_validation_and_partial_corruption() {
        let valid = parse_diff_file_metadata(&[
            "diff --git a/old b/new".to_owned(),
            "similarity index 98%".to_owned(),
            "rename from old".to_owned(),
            "rename to new".to_owned(),
            "index 111..222 100644".to_owned(),
        ]);

        assert_eq!(
            valid.rename,
            Some(DiffFileRename {
                old_path: "old".to_owned(),
                new_path: "new".to_owned(),
                similarity: 98,
            })
        );

        let quoted = parse_diff_file_metadata(&[
            "diff --git \"a/\\344\\270\\255\" \"b/new-\\344\\270\\255\"".to_owned(),
            "similarity index 100%".to_owned(),
            "rename from \"\\344\\270\\255\"".to_owned(),
            "rename to \"new-\\344\\270\\255\"".to_owned(),
        ]);

        assert_eq!(
            quoted.rename,
            Some(DiffFileRename {
                old_path: "中".to_owned(),
                new_path: "new-中".to_owned(),
                similarity: 100,
            })
        );

        let malformed_groups = [
            vec!["rename from old", "rename to new"],
            vec!["rename from old", "similarity index 100%"],
            vec!["rename from old", "rename to new", "similarity index 101%"],
            vec!["rename from old", "rename to new", "similarity index -1%"],
            vec!["rename from old", "rename to new", "similarity index 1.5%"],
            vec!["rename from old", "rename to new", "similarity index 1 %"],
            vec![
                "rename from \"old",
                "rename to new",
                "similarity index 100%",
            ],
            vec![
                "rename from \"old\"suffix",
                "rename to new",
                "similarity index 100%",
            ],
            vec![
                "rename from \"old\"\t",
                "rename to new",
                "similarity index 100%",
            ],
            vec!["rename from \"\"", "rename to new", "similarity index 100%"],
            vec![
                "rename from \"\\777\"",
                "rename to new",
                "similarity index 100%",
            ],
            vec![
                "rename from old",
                "rename to \"\\q\"",
                "similarity index 100%",
            ],
        ];

        for extra in malformed_groups {
            let mut headers = vec![
                "diff --git a/f b/f".to_owned(),
                "old mode 100644".to_owned(),
                "new mode 100755".to_owned(),
            ];
            headers.extend(extra.into_iter().map(str::to_owned));

            let metadata = parse_diff_file_metadata(&headers);
            assert!(metadata.rename.is_none());
            assert_eq!(
                metadata.old_modes.first().map(|m| m.kind()),
                Some(DiffFileModeKind::Regular)
            );
            assert_eq!(
                metadata.new_mode.as_ref().map(|m| m.kind()),
                Some(DiffFileModeKind::Executable)
            );
        }
    }
}
