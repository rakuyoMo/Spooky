//! 真实 Git 输出夹具的全量等价校验测试。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use serde_json::Value;
use spooky_core::working_copy::{
    DiffFileModeKind, FileChange, PatchHunkInput, PatchLineInput, StatusEntry, StatusEntryKind,
    WorkingCopyError, build_hunk_patch, parse_repository_diff, parse_status, parse_status_records,
};

/// 夹具 2：`status-records.json` 的单条夹具结构。
struct StatusRecordsFixture {
    /// 对象哈希格式（`sha1` 或 `sha256`）。
    format: String,

    /// Base64 编码的原始 porcelain v2 输出。
    raw: String,
}

/// 夹具 4：`diff-metadata.json` 的单条夹具结构。
struct DiffMetadataFixture {
    /// 场景名称。
    name: String,

    /// Base64 编码的真实 Git 补丁。
    patch: String,

    /// 特殊路径场景的原路径。
    path: Option<String>,
}

/// 夹具 5：`diff-raw-hunks.json` 的单条夹具结构。
struct DiffRawHunksFixture {
    /// 场景与对象格式名称。
    name: String,

    /// Base64 编码的完整补丁。
    patch: String,

    /// Base64 编码的按块原始字节列表。
    blocks: Vec<String>,
}

/// 夹具 6：`diff-combined.json` 的单条夹具结构。
struct DiffCombinedFixture {
    /// 场景名称。
    name: String,

    /// Base64 编码的多父合并补丁。
    patch: String,

    /// Base64 编码的各父侧及结果侧完整文件字节。
    versions: Vec<String>,
}

/// 从 JSON 对象中提取必需的字符串字段。
fn json_str(item: &Value, key: &str) -> String {
    item.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("缺少字符串字段 {key}"))
        .to_owned()
}

/// 从 JSON 对象中提取可选的字符串字段。
fn json_opt_str(item: &Value, key: &str) -> Option<String> {
    match item.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(other) => panic!("字段 {key} 类型非法: {other}"),
    }
}

/// 从 JSON 对象中提取字符串数组字段。
fn json_str_array(item: &Value, key: &str) -> Vec<String> {
    item.get(key)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("缺少数组字段 {key}"))
        .iter()
        .map(|entry| {
            entry
                .as_str()
                .unwrap_or_else(|| panic!("数组字段 {key} 包含非字符串元素"))
                .to_owned()
        })
        .collect()
}

/// 从夹具 JSON 数组构建结构化切片。
fn read_json_array(name: &str) -> Vec<Value> {
    let json_bytes = read_fixture_bytes(name);
    let value: Value = serde_json::from_slice(&json_bytes)
        .unwrap_or_else(|err| panic!("{name} 应当是合法 JSON: {err}"));

    value
        .as_array()
        .unwrap_or_else(|| panic!("{name} 顶层应当是 JSON 数组"))
        .clone()
}

/// 定位仓库下 `Tests/SpookyKitTests/Fixtures/` 中的指定夹具文件。
fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../Tests/SpookyKitTests/Fixtures")
        .join(name)
}

/// 读取夹具文件的原始字节。
fn read_fixture_bytes(name: &str) -> Vec<u8> {
    let path = fixture_path(name);
    fs::read(&path).unwrap_or_else(|err| panic!("无法读取夹具 {}: {err}", path.display()))
}

/// 解码夹具 JSON 中的标准 Base64 文本（带 `=` 填充）。
fn decode_base64(input: &str) -> Vec<u8> {
    fn decode_char(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let bytes: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();

    let (chunks, remainder) = bytes.as_chunks::<4>();
    assert!(remainder.is_empty(), "Base64 长度必须是 4 的倍数");

    let mut output = Vec::with_capacity(chunks.len() * 3);

    for chunk in chunks {
        let a = decode_char(chunk[0]).expect("非法 Base64 字符");
        let b = decode_char(chunk[1]).expect("非法 Base64 字符");

        output.push((a << 2) | (b >> 4));

        if chunk[2] != b'=' {
            let c = decode_char(chunk[2]).expect("非法 Base64 字符");
            output.push((b << 4) | (c >> 2));

            if chunk[3] != b'=' {
                let d = decode_char(chunk[3]).expect("非法 Base64 字符");
                output.push((c << 6) | d);
            }
        }
    }

    output
}

/// 按换行符切分文件版本字节（保留内部空行，去掉末尾单一 LF；空切片返回空向量）。
fn split_version_lines(data: &[u8]) -> Vec<&[u8]> {
    if data.is_empty() {
        return Vec::new();
    }

    let body = if data.last() == Some(&b'\n') {
        &data[..data.len() - 1]
    } else {
        data
    };

    body.split(|&byte| byte == b'\n').collect()
}

/// 夹具 1：`status.bin`、`status-nfd.bin` 与 `status-untracked-directories.bin` 全量校验。
#[test]
fn status_bin_fixtures_parity() {
    let status_bytes = read_fixture_bytes("status.bin");
    let status = parse_status(&status_bytes).expect("status.bin 应当解析成功");

    assert_eq!(status.branch.head.as_deref(), Some("main"));
    assert_eq!(status.branch.upstream.as_deref(), Some("origin/main"));
    assert_eq!(status.branch.ahead, 1);
    assert_eq!(status.branch.behind, 0);
    assert_eq!(status.branch.oid.as_ref().map(String::len), Some(40));

    let entries: HashMap<&str, &StatusEntry> = status
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();

    assert_eq!(status.entries.len(), 7);
    assert_eq!(
        entries.get("deleted.txt").and_then(|e| e.unstaged),
        Some(FileChange::Deleted)
    );
    assert_eq!(
        entries.get("image.bin").and_then(|e| e.staged),
        Some(FileChange::Modified)
    );
    assert_eq!(entries.get("image.bin").and_then(|e| e.unstaged), None);
    assert_eq!(
        entries.get("lines.txt").and_then(|e| e.unstaged),
        Some(FileChange::Modified)
    );

    let renamed = entries
        .get("重命名 target.txt")
        .expect("应当包含重命名条目");
    assert_eq!(renamed.staged, Some(FileChange::Renamed));
    assert_eq!(renamed.original_path.as_deref(), Some("renamed source.txt"));

    let conflicted = entries.get("conflict.txt").expect("应当包含冲突条目");
    assert_eq!(conflicted.kind, StatusEntryKind::Conflicted);
    assert!(conflicted.conflict.is_some());

    assert_eq!(
        entries.get("café.txt").map(|e| e.kind),
        Some(StatusEntryKind::Untracked)
    );
    assert_eq!(
        entries.get("未跟踪 \"quoted\" [*].txt").map(|e| e.kind),
        Some(StatusEntryKind::Untracked)
    );

    // 验证 NFD 原始字节保持而不被自动折叠为 NFC。
    let nfd_bytes = read_fixture_bytes("status-nfd.bin");
    let nfd_status = parse_status(&nfd_bytes).expect("status-nfd.bin 应当解析成功");
    let nfd_entry = nfd_status
        .entries
        .iter()
        .find(|entry| entry.kind == StatusEntryKind::Untracked && entry.path.starts_with("caf"))
        .expect("应当包含 NFD 未跟踪文件");

    assert!(nfd_entry.path.contains('\u{0301}'));
    assert_eq!(nfd_entry.path, "cafe\u{0301}.txt");
    assert_ne!(nfd_entry.path, "caf\u{00E9}.txt");
    assert_eq!(nfd_status.branch.head, None);

    // 验证折叠的未跟踪目录以斜杠结尾，且缺少末尾 NUL 的输入会被拒绝。
    let collapsed_bytes = read_fixture_bytes("status-untracked-directories.bin");
    let collapsed =
        parse_status(&collapsed_bytes).expect("status-untracked-directories.bin 应当解析成功");

    let paths: Vec<&str> = collapsed
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(paths, vec!["src/新目录/", "top.txt", "未跟踪 \"dir\" [*]/"]);
    assert!(
        collapsed
            .entries
            .iter()
            .all(|entry| entry.kind == StatusEntryKind::Untracked)
    );

    assert!(parse_status(&collapsed_bytes[..collapsed_bytes.len() - 1]).is_err());
}

/// 夹具 2：`status-records.json`（SHA-1 与 SHA-256 两组）全量校验。
#[test]
fn status_records_json_parity() {
    let fixtures: Vec<StatusRecordsFixture> = read_json_array("status-records.json")
        .iter()
        .map(|item| StatusRecordsFixture {
            format: json_str(item, "format"),
            raw: json_str(item, "raw"),
        })
        .collect();

    let formats: Vec<&str> = fixtures.iter().map(|f| f.format.as_str()).collect();
    assert_eq!(formats, vec!["sha1", "sha256"]);

    for fixture in fixtures {
        let raw = decode_base64(&fixture.raw);
        let parsed = parse_status_records(&raw).expect("parse_status_records 应当成功");
        let status = parse_status(&raw).expect("parse_status 应当成功");

        assert_eq!(parsed.branch, status.branch);

        let record_entries: Vec<StatusEntry> = parsed
            .records
            .iter()
            .filter_map(|record| record.entry.clone())
            .collect();
        assert_eq!(record_entries, status.entries);

        // 所有记录的原始字节切片拼接后必须逐字节等于原始输出。
        let mut reconstructed = Vec::with_capacity(raw.len());

        for record in &parsed.records {
            let start = record.raw_start as usize;
            let end = start + record.raw_len as usize;
            reconstructed.extend_from_slice(&raw[start..end]);
        }

        assert_eq!(reconstructed, raw);

        let expected_oid_len = if fixture.format == "sha1" { 40 } else { 64 };
        assert_eq!(
            status.branch.oid.as_ref().map(String::len),
            Some(expected_oid_len)
        );

        // 同一路径 `duplicate` 必须保留删除与未跟踪两条记录。
        let duplicate: Vec<&StatusEntry> = parsed
            .records
            .iter()
            .filter_map(|record| record.entry.as_ref())
            .filter(|entry| entry.path == "duplicate")
            .collect();
        assert_eq!(duplicate.len(), 2);
        assert_eq!(duplicate[0].staged, Some(FileChange::Deleted));
        assert_eq!(duplicate[1].kind, StatusEntryKind::Untracked);

        // 冲突、忽略与子模块记录均存在。
        assert!(
            status
                .entries
                .iter()
                .any(|entry| entry.kind == StatusEntryKind::Conflicted && entry.conflict.is_some())
        );
        assert!(
            status
                .entries
                .iter()
                .any(|entry| entry.kind == StatusEntryKind::Ignored)
        );
        assert!(parsed.records.iter().any(|record| {
            let start = record.raw_start as usize;
            let end = start + record.raw_len as usize;
            record.entry.as_ref().is_some_and(|e| e.path == "module")
                && raw[start..end].contains(&b'S')
        }));

        // 重命名记录带两个 NUL，两侧路径保留控制字符与空白。
        let rename_record = parsed
            .records
            .iter()
            .find(|record| {
                record
                    .entry
                    .as_ref()
                    .is_some_and(|entry| entry.original_path.is_some())
            })
            .expect("应当包含重命名记录");

        let rename_slice = &raw[rename_record.raw_start as usize
            ..(rename_record.raw_start + rename_record.raw_len) as usize];
        assert_eq!(rename_slice.iter().filter(|&&b| b == 0).count(), 2);

        let rename_entry = rename_record.entry.as_ref().expect("重命名条目");
        assert_eq!(
            rename_entry.original_path.as_deref(),
            Some("old\tname\n[*]")
        );
        assert_eq!(rename_entry.path, "新 café\t\nname");
    }
}

/// 夹具 3：`diff-hunks.bin` 与 `diff-binary-rename.bin` 全量校验。
#[test]
fn diff_hunks_and_binary_rename_parity() {
    let hunks_bytes = read_fixture_bytes("diff-hunks.bin");
    let diff = parse_repository_diff(&hunks_bytes).expect("diff-hunks.bin 应当解析成功");

    assert_eq!(diff.files.len(), 1);
    let file = &diff.files[0];
    assert_eq!(file.hunks.len(), 2);
    assert_eq!(file.hunks[0].old_start, 1);
    assert_eq!(file.hunks[0].new_start, 1);
    assert_eq!(file.hunks[1].old_start, 7);
    assert_eq!(file.hunks[1].new_start, 7);
    assert!(
        file.hunks[1]
            .lines
            .last()
            .is_some_and(|line| line.no_newline)
    );

    let target_hunk = &file.hunks[1];
    let hunk_input = PatchHunkInput {
        old_start: target_hunk.old_start,
        new_start: target_hunk.new_start,
        lines: target_hunk
            .lines
            .iter()
            .map(|line| {
                let start = line.content_start as usize;
                let end = start + line.content_len as usize;

                PatchLineInput {
                    id: line.id,
                    prefix: line.prefix,
                    content: hunks_bytes[start..end].to_vec(),
                    no_newline: line.no_newline,
                }
            })
            .collect(),
        is_combined: target_hunk.combined_ranges.is_some(),
        is_single_hunk: file.hunks.len() == 1,
        added_mode: file.added_mode.clone(),
        deleted_mode: file.deleted_mode.clone(),
    };

    let patch =
        build_hunk_patch("lines.txt", &hunk_input, &[3, 5], false).expect("逐行重组补丁应当成功");

    let expected = concat!(
        "diff --git \"a/lines.txt\" \"b/lines.txt\"\n",
        "--- \"a/lines.txt\"\n",
        "+++ \"b/lines.txt\"\n",
        "@@ -7,5 +7,5 @@\n",
        " seven\n",
        " eight\n",
        " nine\n",
        "-ten\n",
        " ahead\n",
        "+TEN\n",
    );
    assert_eq!(String::from_utf8(patch).expect("UTF-8 补丁"), expected);

    // 二进制与重命名夹具校验。
    let mixed_bytes = read_fixture_bytes("diff-binary-rename.bin");
    let mixed = parse_repository_diff(&mixed_bytes).expect("diff-binary-rename.bin 应当解析成功");

    assert_eq!(mixed.files.len(), 2);
    assert!(mixed.files[0].is_binary);
    assert!(mixed.files[0].hunks.is_empty());

    assert!(!mixed.files[1].is_binary);
    assert!(
        mixed.files[1]
            .headers
            .iter()
            .any(|header| header == "rename from renamed source.txt")
    );
    assert!(
        mixed.files[1]
            .headers
            .iter()
            .any(|header| header == "rename to 重命名 target.txt")
    );

    let rename = mixed.files[1]
        .metadata
        .rename
        .as_ref()
        .expect("重命名元数据应当存在");
    assert_eq!(rename.old_path, "renamed source.txt");
    assert_eq!(rename.new_path, "重命名 target.txt");
}

/// 夹具 4：`diff-metadata.json` 全量 27 组夹具校验。
#[test]
fn diff_metadata_json_parity() {
    let fixtures: Vec<DiffMetadataFixture> = read_json_array("diff-metadata.json")
        .iter()
        .map(|item| DiffMetadataFixture {
            name: json_str(item, "name"),
            patch: json_str(item, "patch"),
            path: json_opt_str(item, "path"),
        })
        .collect();
    assert_eq!(fixtures.len(), 27);

    let mut files = HashMap::with_capacity(fixtures.len());

    for fixture in &fixtures {
        let patch = decode_base64(&fixture.patch);
        let diff = parse_repository_diff(&patch)
            .unwrap_or_else(|err| panic!("夹具 {} 解析失败: {err}", fixture.name));
        assert_eq!(
            diff.files.len(),
            1,
            "夹具 {} 应只含一个文件段",
            fixture.name
        );
        files.insert(
            fixture.name.as_str(),
            diff.files.into_iter().next().unwrap(),
        );
    }

    let modified = &files["modified"];
    let modified_old: Vec<&str> = modified
        .metadata
        .old_modes
        .iter()
        .map(|mode| mode.value.as_str())
        .collect();
    assert_eq!(modified_old, vec!["100644"]);
    assert_eq!(
        modified
            .metadata
            .new_mode
            .as_ref()
            .map(|mode| mode.value.as_str()),
        Some("100644")
    );

    assert!(files["added"].metadata.is_added);
    assert!(files["added"].metadata.old_modes.is_empty());
    assert!(files["deleted"].metadata.is_deleted);
    assert_eq!(
        files["deleted-executable"]
            .metadata
            .old_modes
            .first()
            .map(|mode| mode.kind()),
        Some(DiffFileModeKind::Executable)
    );
    assert!(files["deleted-executable"].metadata.new_mode.is_none());

    assert!(files["mode-only"].hunks.is_empty());
    assert_eq!(
        files["mode-only"]
            .metadata
            .old_modes
            .first()
            .map(|mode| mode.kind()),
        Some(DiffFileModeKind::Regular)
    );
    assert_eq!(
        files["mode-only"]
            .metadata
            .new_mode
            .as_ref()
            .map(|mode| mode.kind()),
        Some(DiffFileModeKind::Executable)
    );

    assert!(files["empty-added"].hunks.is_empty());
    assert!(files["empty-added"].metadata.is_added);

    assert_eq!(
        files["symlink"]
            .metadata
            .new_mode
            .as_ref()
            .map(|mode| mode.kind()),
        Some(DiffFileModeKind::SymbolicLink)
    );
    assert_eq!(
        files["submodule"]
            .metadata
            .new_mode
            .as_ref()
            .map(|mode| mode.kind()),
        Some(DiffFileModeKind::Submodule)
    );
    assert!(files["binary"].is_binary);
    assert!(files["binary-patch"].is_binary);
    assert_eq!(
        files["rename-edited"]
            .metadata
            .rename
            .as_ref()
            .map(|rename| rename.similarity),
        Some(98)
    );

    // 特殊路径场景按原始字节保留原路径与新路径。
    for fixture in &fixtures {
        let Some(expected_path) = fixture.path.as_deref() else {
            continue;
        };

        let rename = files[fixture.name.as_str()]
            .metadata
            .rename
            .as_ref()
            .expect("特殊路径场景应当解析出重命名元数据");

        assert_eq!(rename.old_path.as_bytes(), expected_path.as_bytes());
        assert_eq!(
            rename.new_path.as_bytes(),
            format!("new-{expected_path}").as_bytes()
        );
        assert_eq!(rename.similarity, 100);
    }

    // 组合 Diff 逐父保留原始模式列表。
    let combined_expected: HashMap<&str, Vec<&str>> = HashMap::from([
        ("combined-missing-same", vec!["000000", "100644"]),
        ("combined-missing-changed", vec!["000000", "100644"]),
        ("combined-mixed", vec!["100644", "100755"]),
        ("combined-repeated", vec!["100755", "100644", "100755"]),
        ("combined-deleted-mixed", vec!["100644", "100755"]),
        ("combined-deleted-same", vec!["100644", "100644"]),
        ("combined-all-absent", vec![]),
    ]);

    for (name, expected_modes) in combined_expected {
        let file = &files[name];
        let actual_modes: Vec<&str> = file
            .metadata
            .old_modes
            .iter()
            .map(|mode| mode.value.as_str())
            .collect();

        assert_eq!(actual_modes, expected_modes, "组合夹具 {name}");
        assert_eq!(file.metadata.is_deleted, name.contains("deleted"), "{name}");
        assert_eq!(
            file.metadata.is_added,
            name.contains("all-absent"),
            "{name}"
        );
    }
}

/// 夹具 5：`diff-raw-hunks.json` 全量 4 组夹具校验。
#[test]
fn diff_raw_hunks_json_parity() {
    let fixtures: Vec<DiffRawHunksFixture> = read_json_array("diff-raw-hunks.json")
        .iter()
        .map(|item| DiffRawHunksFixture {
            name: json_str(item, "name"),
            patch: json_str(item, "patch"),
            blocks: json_str_array(item, "blocks"),
        })
        .collect();
    assert_eq!(fixtures.len(), 4);

    for fixture in fixtures {
        let patch = decode_base64(&fixture.patch);
        let expected_blocks: Vec<Vec<u8>> = fixture
            .blocks
            .iter()
            .map(|block| decode_base64(block))
            .collect();

        let diff = parse_repository_diff(&patch).expect("raw hunks 补丁应当解析成功");
        let actual_blocks: Vec<&[u8]> = diff
            .files
            .iter()
            .flat_map(|file| file.hunks.iter())
            .map(|hunk| &patch[hunk.raw_start as usize..(hunk.raw_start + hunk.raw_len) as usize])
            .collect();

        let expected_slices: Vec<&[u8]> = expected_blocks.iter().map(Vec::as_slice).collect();
        assert_eq!(actual_blocks, expected_slices, "夹具 {}", fixture.name);
        assert!(
            expected_blocks
                .iter()
                .all(|block| block.starts_with(b"@@") && block.last() == Some(&b'\n'))
        );

        if fixture.name.starts_with("ordinary") {
            assert!(expected_blocks.iter().any(|block| block.contains(&0xFF)));
            assert!(expected_blocks.iter().any(|block| block.contains(&b'\r')));
            assert!(expected_blocks.last().is_some_and(|block| {
                block
                    .windows(b"\\ No newline at end of file\n".len())
                    .any(|window| window == b"\\ No newline at end of file\n")
            }));
        }

        // 两份补丁拼接后解析出的块字节序列应当严格翻倍。
        let mut doubled_patch = patch.clone();
        doubled_patch.extend_from_slice(&patch);

        let repeated = parse_repository_diff(&doubled_patch).expect("拼接后的补丁应当解析成功");
        let repeated_blocks: Vec<&[u8]> = repeated
            .files
            .iter()
            .flat_map(|file| file.hunks.iter())
            .map(|hunk| {
                &doubled_patch[hunk.raw_start as usize..(hunk.raw_start + hunk.raw_len) as usize]
            })
            .collect();

        let mut doubled_expected = expected_slices.clone();
        doubled_expected.extend_from_slice(&expected_slices);
        assert_eq!(repeated_blocks, doubled_expected);
    }
}

/// 夹具 6：`diff-combined.json` 全量 22 组夹具校验。
#[test]
fn diff_combined_json_parity() {
    let fixtures: Vec<DiffCombinedFixture> = read_json_array("diff-combined.json")
        .iter()
        .map(|item| DiffCombinedFixture {
            name: json_str(item, "name"),
            patch: json_str(item, "patch"),
            versions: json_str_array(item, "versions"),
        })
        .collect();
    assert_eq!(fixtures.len(), 22);

    for fixture in fixtures {
        let patch = decode_base64(&fixture.patch);
        let version_bytes: Vec<Vec<u8>> = fixture
            .versions
            .iter()
            .map(|version| decode_base64(version))
            .collect();

        let diff = parse_repository_diff(&patch)
            .unwrap_or_else(|err| panic!("组合夹具 {} 解析失败: {err}", fixture.name));
        assert_eq!(diff.files.len(), 1);

        let file = &diff.files[0];
        assert!(!file.hunks.is_empty());

        let version_lines: Vec<Vec<&[u8]>> = version_bytes
            .iter()
            .map(|data| split_version_lines(data))
            .collect();

        // 逐块逐行反推每一父侧与结果侧的行号，并与真实文件逐字节核对。
        for hunk in &file.hunks {
            let ranges = hunk
                .combined_ranges
                .as_ref()
                .expect("组合块应当包含 combined_ranges");
            assert_eq!(ranges.len(), version_lines.len());

            let mut counts = vec![0i64; ranges.len()];
            let mut numbers: Vec<i64> = ranges
                .iter()
                .map(|range| (range.start - 1).max(0))
                .collect();

            for line in &hunk.lines {
                let combined = line.combined.as_ref().expect("组合行应当包含 combined");
                assert_eq!(combined.prefixes.len(), version_lines.len() - 1);

                let removed = combined.prefixes.contains(&b'-');
                let mut present: Vec<bool> = combined
                    .prefixes
                    .iter()
                    .map(|&prefix| prefix == b'-' || (!removed && prefix == b' '))
                    .collect();
                present.push(!removed);

                let content = &patch
                    [line.content_start as usize..(line.content_start + line.content_len) as usize];

                for (side, &is_present) in present.iter().enumerate() {
                    if !is_present {
                        continue;
                    }

                    let number = ranges[side].start + counts[side];
                    let expected_line = version_lines[side][(number - 1) as usize];
                    assert_eq!(
                        expected_line, content,
                        "夹具 {} 第 {} 侧行号 {} 内容不匹配",
                        fixture.name, side, number
                    );

                    numbers[side] = number;
                    counts[side] += 1;
                }

                assert_eq!(combined.numbers, numbers);

                let expected_old = if present[0] && line.prefix != b'+' {
                    Some(numbers[0])
                } else {
                    None
                };
                assert_eq!(line.old_number, expected_old);

                let expected_new = if removed {
                    None
                } else {
                    numbers.last().copied()
                };
                assert_eq!(line.new_number, expected_new);
            }

            let expected_counts: Vec<i64> = ranges.iter().map(|range| range.count).collect();
            assert_eq!(counts, expected_counts);

            // 组合块绝不能生成单侧可写补丁。
            let combined_input = PatchHunkInput {
                old_start: hunk.old_start,
                new_start: hunk.new_start,
                lines: hunk
                    .lines
                    .iter()
                    .map(|line| {
                        let start = line.content_start as usize;
                        let end = start + line.content_len as usize;

                        PatchLineInput {
                            id: line.id,
                            prefix: line.prefix,
                            content: patch[start..end].to_vec(),
                            no_newline: line.no_newline,
                        }
                    })
                    .collect(),
                is_combined: true,
                is_single_hunk: file.hunks.len() == 1,
                added_mode: file.added_mode.clone(),
                deleted_mode: file.deleted_mode.clone(),
            };

            for reverse in [false, true] {
                assert_eq!(
                    build_hunk_patch("file", &combined_input, &[], reverse),
                    Err(WorkingCopyError::InvalidSelection)
                );
            }
        }

        if fixture.name.contains("subsets") {
            let unique_prefixes: HashSet<&[u8]> = file
                .hunks
                .iter()
                .flat_map(|hunk| hunk.lines.iter())
                .filter_map(|line| line.combined.as_ref())
                .map(|combined| combined.prefixes.as_slice())
                .collect();
            let expected_unique = if version_bytes.len() == 3 { 7 } else { 15 };
            assert_eq!(unique_prefixes.len(), expected_unique);
        }

        if fixture.name == "multiple-hunks" {
            assert_eq!(file.hunks.len(), 2);
        }

        if fixture.name.starts_with("nonewline-") {
            assert!(
                file.hunks
                    .iter()
                    .flat_map(|hunk| hunk.lines.iter())
                    .all(|line| !line.no_newline)
            );
        }
    }
}
