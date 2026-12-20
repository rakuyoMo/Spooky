//! 子模块配置、索引指针、状态输出、版本引用及相对地址解析。

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::configuration::ConfigEntry;
use crate::git::is_valid_object_id;

use super::{
    StatusRecord, SubmoduleFetchMode, SubmoduleIgnoreMode, SubmoduleRevision,
    SubmoduleServiceError, SubmoduleSettings, SubmoduleState, SubmoduleUpdateStrategy,
};

/// `.gitmodules` 与本地配置里子模块段的键名正则。
pub const SETTINGS_PATTERN: &str = r"^submodule\.";

/// 子模块指针在索引里的文件模式。
pub const GITLINK_MODE: &str = "160000";

/// 读取子模块状态的子命令；跳过 shell 包装直接调用内建 helper。
pub const STATUS_COMMAND: &[&str] = &["submodule--helper", "status"];

/// 按 Git 的写法解析 `fetchRecurseSubmodules` 配置值：布尔值的各种写法都接受，认不出时返回 `None`。
pub fn parse_fetch_mode(config_value: &str) -> Option<SubmoduleFetchMode> {
    match config_value.to_ascii_lowercase().as_str() {
        "on-demand" => Some(SubmoduleFetchMode::OnDemand),
        "true" | "yes" | "on" | "1" => Some(SubmoduleFetchMode::Always),
        "false" | "no" | "off" | "0" => Some(SubmoduleFetchMode::Never),
        _ => None,
    }
}

/// 按配置原值解析 `ignore` 模式（不区分 ASCII 大小写）；认不出时返回 `None`。
pub fn parse_ignore_mode(config_value: &str) -> Option<SubmoduleIgnoreMode> {
    match config_value.to_ascii_lowercase().as_str() {
        "all" => Some(SubmoduleIgnoreMode::All),
        "dirty" => Some(SubmoduleIgnoreMode::Dirty),
        "untracked" => Some(SubmoduleIgnoreMode::Untracked),
        "none" => Some(SubmoduleIgnoreMode::Nothing),
        _ => None,
    }
}

/// 按配置原值解析 `update` 策略；`!命令` 这类自定义写法认不出，返回 `None`。
pub fn parse_update_strategy(config_value: &str) -> Option<SubmoduleUpdateStrategy> {
    match config_value.to_ascii_lowercase().as_str() {
        "rebase" => Some(SubmoduleUpdateStrategy::Rebase),
        "merge" => Some(SubmoduleUpdateStrategy::Merge),
        "checkout" => Some(SubmoduleUpdateStrategy::Checkout),
        "none" => Some(SubmoduleUpdateStrategy::Skip),
        _ => None,
    }
}

/// 解析 `config -z --get-regexp ^submodule\.` 的输出，按段名第一次出现的顺序列出各段。
///
/// 每条记录为 “键、换行、值、NUL”，无值布尔键只有 “键、NUL”；键形如 `submodule.<名称>.<变量>`，
/// 名称可以含句点，按最后一个句点切开；没有段名的全局键（如 `submodule.recurse`）会被忽略。
pub fn parse_settings(
    data: &[u8],
) -> Result<Vec<(String, SubmoduleSettings)>, SubmoduleServiceError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    if data.last() != Some(&0) {
        return Err(SubmoduleServiceError::MalformedOutput("config".to_owned()));
    }

    let body = &data[..data.len() - 1];
    let mut entries: Vec<(String, SubmoduleSettings)> = Vec::new();
    let mut index_by_name: HashMap<String, usize> = HashMap::new();

    for record in body.split(|&byte| byte == 0) {
        let newline = memchr::memchr(b'\n', record);

        let key_bytes = match newline {
            Some(pos) => &record[..pos],
            None => record,
        };

        let key = String::from_utf8_lossy(key_bytes);

        let value = newline.map(|pos| String::from_utf8_lossy(&record[pos + 1..]).into_owned());

        let Some(rest) = key.strip_prefix("submodule.") else {
            return Err(SubmoduleServiceError::MalformedOutput("config".to_owned()));
        };

        let Some(dot) = rest.rfind('.') else {
            continue;
        };

        if dot == 0 {
            continue;
        }

        let name = &rest[..dot];
        let variable = &rest[dot + 1..];

        let entry_index = if let Some(&existing) = index_by_name.get(name) {
            existing
        } else {
            let next_index = entries.len();
            let owned_name = name.to_owned();
            index_by_name.insert(owned_name.clone(), next_index);
            entries.push((owned_name, SubmoduleSettings::default()));
            next_index
        };

        // 变量名由 Git 规范化为小写；空字符串视作未设置。
        let text = value
            .as_deref()
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let settings = &mut entries[entry_index].1;

        match variable {
            "path" => settings.path = text,

            "url" => settings.url = text,

            "fetchrecursesubmodules" => {
                settings.fetch_recurse_submodules = if value.is_none() {
                    Some("true".to_owned())
                } else {
                    text
                };
            }

            "ignore" => settings.ignore = text,

            "update" => settings.update = text,

            _ => {}
        }
    }

    Ok(entries)
}

/// 解析 `ls-files -s -z` 的输出，只保留子模块指针：路径对应暂存区里的提交，处于冲突中的为 `None`。
pub fn parse_gitlinks(
    data: &[u8],
) -> Result<HashMap<String, Option<String>>, SubmoduleServiceError> {
    if data.is_empty() {
        return Ok(HashMap::new());
    }

    if data.last() != Some(&0) {
        return Err(SubmoduleServiceError::MalformedOutput(
            "ls-files".to_owned(),
        ));
    }

    let body = &data[..data.len() - 1];
    let mut gitlinks = HashMap::new();

    for record in body.split(|&byte| byte == 0) {
        let Some(tab) = memchr::memchr(b'\t', record) else {
            return Err(SubmoduleServiceError::MalformedOutput(
                "ls-files".to_owned(),
            ));
        };

        if tab + 1 >= record.len() {
            return Err(SubmoduleServiceError::MalformedOutput(
                "ls-files".to_owned(),
            ));
        }

        let header = String::from_utf8_lossy(&record[..tab]);
        let fields: Vec<&str> = header.split(' ').filter(|part| !part.is_empty()).collect();

        if fields.len() != 3 {
            return Err(SubmoduleServiceError::MalformedOutput(
                "ls-files".to_owned(),
            ));
        }

        if fields[0] != GITLINK_MODE {
            continue;
        }

        let path = String::from_utf8_lossy(&record[tab + 1..]).into_owned();

        // 阶段 0 为正常指针，阶段 1–3 为冲突的三方版本。
        let pointer = if fields[2] == "0" {
            Some(fields[1].to_owned())
        } else {
            None
        };

        gitlinks.insert(path, pointer);
    }

    Ok(gitlinks)
}

/// 解析 `submodule status` 的输出。
///
/// 每行形如 “状态字符、提交、空格、路径”，已检出时后面还有 “ (描述)”。由于路径可能含换行，
/// 按已知路径的 UTF-8 字节长度降序执行最长前缀匹配；同时兼容 `\n` 与 Windows `\r\n` 换行。
pub fn parse_status(
    data: &[u8],
    paths: &[String],
) -> Result<HashMap<String, StatusRecord>, SubmoduleServiceError> {
    let mut candidates: Vec<(&str, &[u8])> = paths
        .iter()
        .map(|path| (path.as_str(), path.as_bytes()))
        .collect();
    candidates.sort_by_key(|left| std::cmp::Reverse(left.1.len()));

    let mut records = HashMap::new();
    let mut index = 0usize;

    while index < data.len() {
        let state = match data[index] {
            b' ' => SubmoduleState::Clean,
            b'-' => SubmoduleState::Uninitialized,
            b'+' => SubmoduleState::Updated,
            b'U' => SubmoduleState::Unmerged,
            _ => {
                return Err(SubmoduleServiceError::MalformedOutput(
                    "submodule".to_owned(),
                ));
            }
        };

        // 哈希长度随对象格式（SHA-1 / SHA-256）变化，持续读取到空格为止。
        let hash_start = index + 1;
        index = hash_start;

        while index < data.len() && data[index].is_ascii_hexdigit() {
            index += 1;
        }

        if index == hash_start || index >= data.len() || data[index] != b' ' {
            return Err(SubmoduleServiceError::MalformedOutput(
                "submodule".to_owned(),
            ));
        }

        let commit = String::from_utf8_lossy(&data[hash_start..index]).into_owned();
        index += 1;

        let Some(&(matched_path, matched_bytes)) = candidates
            .iter()
            .find(|&&(_, candidate)| matches_status_path(candidate, data, index))
        else {
            return Err(SubmoduleServiceError::MalformedOutput(
                "submodule".to_owned(),
            ));
        };

        index += matched_bytes.len();

        // 描述文本内不会出现换行，跳至当前行末尾即可。
        let Some(rel_newline) = memchr::memchr(b'\n', &data[index..]) else {
            return Err(SubmoduleServiceError::MalformedOutput(
                "submodule".to_owned(),
            ));
        };

        index += rel_newline + 1;
        records.insert(matched_path.to_owned(), StatusRecord { state, commit });
    }

    Ok(records)
}

/// 解析 `for-each-ref --format=%(refname)%00%(HEAD)%00%(objectname)%00%(*objectname)` 输出，
/// 分支在前、标签在后，各自按自然顺序排序。
pub fn parse_revisions(
    data: &[u8],
    checked_out: Option<&str>,
) -> Result<Vec<SubmoduleRevision>, SubmoduleServiceError> {
    let mut parsed_records = Vec::new();

    for raw_line in data.split(|&byte| byte == b'\n') {
        if raw_line.is_empty() {
            continue;
        }

        // 剥离 Windows 终端可能带出的 CRLF 回车符。
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let fields: Vec<String> = line
            .split(|&byte| byte == 0)
            .map(|field| String::from_utf8_lossy(field).into_owned())
            .collect();

        if fields.len() != 4
            || fields[0].is_empty()
            || !is_valid_object_id(&fields[2])
            || (!fields[3].is_empty() && !is_valid_object_id(&fields[3]))
        {
            return Err(SubmoduleServiceError::MalformedOutput(
                "for-each-ref".to_owned(),
            ));
        }

        // 只有附注标签有第 4 栏 `*objectname`，剥离后取它实际指向的提交。
        let commit = if fields[3].is_empty() {
            fields[2].clone()
        } else {
            fields[3].clone()
        };

        parsed_records.push((fields[0].clone(), fields[1] == "*", commit));
    }

    // 没有任何分支带有 `*` 标记时，表示处于分离 HEAD 状态。
    let is_detached = !parsed_records.iter().any(|(_, is_head, _)| *is_head);

    let mut revisions: Vec<SubmoduleRevision> = parsed_records
        .into_iter()
        .map(|(reference, is_head, commit)| {
            let is_tag = reference.starts_with("refs/tags/");
            let is_current = if is_tag {
                is_detached && checked_out == Some(commit.as_str())
            } else {
                is_head
            };

            SubmoduleRevision {
                reference,
                is_current,
            }
        })
        .collect();

    revisions.sort_by(|left, right| {
        let left_is_tag = left.is_tag();
        let right_is_tag = right.is_tag();

        if left_is_tag != right_is_tag {
            return left_is_tag.cmp(&right_is_tag);
        }

        natural_cmp(left.name(), right.name())
    });

    Ok(revisions)
}

/// 按 Git 规则将 `./` 或 `../` 开头的相对地址换算为绝对地址；其它写法原样返回，去不掉上级时返回 `None`。
///
/// 防止 Windows 盘符根（如 `C:`）被误当作 scp 主机分隔符。
pub fn resolved_url(url: &str, base: &str) -> Option<String> {
    if !url.starts_with("./") && !url.starts_with("../") {
        return Some(url.to_owned());
    }

    let mut remote = if is_windows_drive_path(base) {
        base.replace('\\', "/")
    } else {
        base.to_owned()
    };

    if remote.ends_with('/') {
        remote.pop();
    }

    // 基准地址本身是相对本机路径时补上 `./`，保证可以逐级消解。
    let is_relative =
        is_local_path(&remote) && !remote.starts_with('/') && !is_windows_drive_path(&remote);

    if is_relative && !remote.starts_with("./") && !remote.starts_with("../") {
        remote = format!("./{remote}");
    }

    let mut rest = url;
    let mut separates_with_colon = false;

    loop {
        if let Some(after) = rest.strip_prefix("../") {
            rest = after;

            if let Some(slash) = remote.rfind('/') {
                remote.truncate(slash);
            } else if !is_windows_drive_root(&remote)
                && let Some(colon) = remote.rfind(':')
            {
                remote.truncate(colon);
                separates_with_colon = true;
            } else if is_relative || remote == "." {
                return None;
            } else {
                remote = ".".to_owned();
            }
        } else if let Some(after) = rest.strip_prefix("./") {
            rest = after;
        } else {
            break;
        }
    }

    let separator = if separates_with_colon { ":" } else { "/" };
    let mut resolved = format!("{remote}{separator}{rest}");

    if rest.ends_with('/') {
        resolved.pop();
    }

    if let Some(stripped) = resolved.strip_prefix("./") {
        Some(stripped.to_owned())
    } else {
        Some(resolved)
    }
}

/// 从 `ls-files -s -z` 输出中提取 stage 0 记录的 “模式 对象”；无记录时返回 `Ok(None)`，冲突中报 `UnresolvedConflicts`。
pub fn staged_record(data: &[u8]) -> Result<Option<String>, SubmoduleServiceError> {
    let Some(record) = data.split(|&byte| byte == 0).find(|part| !part.is_empty()) else {
        return Ok(None);
    };

    let Some(tab) = memchr::memchr(b'\t', record) else {
        return Err(SubmoduleServiceError::MalformedOutput(
            "ls-files".to_owned(),
        ));
    };

    let header = String::from_utf8_lossy(&record[..tab]);
    let fields: Vec<&str> = header.split(' ').filter(|part| !part.is_empty()).collect();

    if fields.len() != 3 || !is_valid_object_id(fields[1]) {
        return Err(SubmoduleServiceError::MalformedOutput(
            "ls-files".to_owned(),
        ));
    }

    if fields[2] != "0" {
        return Err(SubmoduleServiceError::UnresolvedConflicts);
    }

    Ok(Some(format!("{} {}", fields[0], fields[1])))
}

/// 判断配置项是否属于指定名称的子模块段：`submodule.<名称>.<变量>`（变量名不含句点）。
pub fn is_setting_of(entry: &ConfigEntry, name: &str) -> bool {
    let prefix = format!("submodule.{name}.");

    entry
        .key
        .strip_prefix(&prefix)
        .is_some_and(|variable| !variable.contains('.'))
}

/// 计算从一个路径到另一个路径的相对路径；兼容 `/` 与 `\` 输入，Windows 盘符首段大小写无关，输出固定使用 `/` 分隔符。
pub fn relative_path(from: &str, to: &str) -> String {
    let from_parts: Vec<&str> = from
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    let to_parts: Vec<&str> = to
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();

    let common = from_parts
        .iter()
        .zip(to_parts.iter())
        .enumerate()
        .take_while(|&(index, (left, right))| {
            if index == 0 && is_windows_drive_root(left) && is_windows_drive_root(right) {
                left.eq_ignore_ascii_case(right)
            } else {
                left == right
            }
        })
        .count();

    let mut parts = vec![".."; from_parts.len() - common];
    parts.extend(to_parts[common..].iter().copied());

    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

/// 跨平台自然排序比较：数字段按数值大小比较，非数字字节不区分 ASCII 大小写并以原字节序打破平手。
///
/// 确保 `“1.0”` 排在字母和汉字之前，`“v2”` 排在 `“v10”` 之前，在 macOS 与 Windows 上结果一致。
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    let mut left_index = 0usize;
    let mut right_index = 0usize;

    while let (Some(left_token), Some(right_token)) = (
        next_natural_token(left_bytes, &mut left_index),
        next_natural_token(right_bytes, &mut right_index),
    ) {
        let ordering = compare_natural_tokens(left_token, right_token);

        if ordering != Ordering::Equal {
            return ordering;
        }
    }

    let left_remaining = left_bytes.len() - left_index;
    let right_remaining = right_bytes.len() - right_index;

    left_remaining
        .cmp(&right_remaining)
        .then_with(|| left_bytes.cmp(right_bytes))
}

/// 检查 `bytes` 在 `index` 位置是否匹配候选路径，且路径后紧跟 `\n`、`\r\n` 或 ` (`。
fn matches_status_path(path: &[u8], bytes: &[u8], index: usize) -> bool {
    let end = index + path.len();

    if path.is_empty() || end >= bytes.len() || &bytes[index..end] != path {
        return false;
    }

    if bytes[end] == b'\n' {
        return true;
    }

    if bytes[end] == b'\r' && end + 1 < bytes.len() && bytes[end + 1] == b'\n' {
        return true;
    }

    bytes[end] == b' ' && end + 1 < bytes.len() && bytes[end + 1] == b'('
}

/// 判断地址是否为本机路径（含 Windows 盘符路径），而非 scp 写法或网络 URL。
fn is_local_path(url: &str) -> bool {
    if is_windows_drive_path(url) {
        return true;
    }

    let Some(colon) = url.find(':') else {
        return true;
    };

    url.find('/').is_some_and(|slash| slash < colon)
}

/// 判断字符串是否带有 Windows 盘符前缀（如 `C:`、`C:/...` 或 `C:\...`）。
fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();

    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

/// 判断字符串是否恰好为 2 字符的 Windows 盘符根（如 `C:`）。
fn is_windows_drive_root(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// 自然排序比较使用的词元：连续数字段（已剥离前导零）或单个小写化非数字字节。
#[derive(Clone, Copy)]
enum NaturalToken<'a> {
    /// 连续 ASCII 数字段（不含前导 `0`）。
    Digits(&'a [u8]),

    /// 非数字字节（ASCII 字母已转为小写）。
    Byte(u8),
}

/// 从字节流当前偏移提取下一个自然排序词元。
fn next_natural_token<'a>(bytes: &'a [u8], index: &mut usize) -> Option<NaturalToken<'a>> {
    if *index >= bytes.len() {
        return None;
    }

    if bytes[*index].is_ascii_digit() {
        let start = *index;

        while *index < bytes.len() && bytes[*index].is_ascii_digit() {
            *index += 1;
        }

        let mut trimmed = &bytes[start..*index];

        while trimmed.first() == Some(&b'0') {
            trimmed = &trimmed[1..];
        }

        return Some(NaturalToken::Digits(trimmed));
    }

    let byte = bytes[*index].to_ascii_lowercase();
    *index += 1;
    Some(NaturalToken::Byte(byte))
}

/// 比较两个自然排序词元；数字段统一占据 ASCII `'0'` 位置，确保与非数字字节保持全序。
fn compare_natural_tokens(left: NaturalToken<'_>, right: NaturalToken<'_>) -> Ordering {
    match (left, right) {
        (NaturalToken::Digits(left_digits), NaturalToken::Digits(right_digits)) => left_digits
            .len()
            .cmp(&right_digits.len())
            .then_with(|| left_digits.cmp(right_digits)),

        (NaturalToken::Byte(left_byte), NaturalToken::Byte(right_byte)) => {
            left_byte.cmp(&right_byte)
        }

        (NaturalToken::Digits(_), NaturalToken::Byte(right_byte)) => b'0'.cmp(&right_byte),

        (NaturalToken::Byte(left_byte), NaturalToken::Digits(_)) => left_byte.cmp(&b'0'),
    }
}
