//! `git config -z` 原始记录解析与 Git 布尔/空值取值换算工具。

use std::collections::HashMap;

use super::{ConfigEntry, ConfigurationError};

/// 解析 `config -z --get-regexp` 的输出，保留输出顺序与重复的键。
///
/// 每条记录为 “键、换行、值、NUL”，没有值的布尔键只有 “键、NUL”。
pub fn parse_config_entries(data: &[u8]) -> Vec<ConfigEntry> {
    data.split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
        .map(parse_single_record)
        .collect()
}

/// 严格解析以 NUL 结尾的 `config -z` 记录序列，输入非空但未以 NUL 结尾时判定输出被截断并报错。
pub fn parse_config_records_raw(
    data: &[u8],
    context: &str,
) -> Result<Vec<ConfigEntry>, ConfigurationError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    if data.last() != Some(&0) {
        return Err(ConfigurationError::MalformedOutput {
            context: context.to_owned(),
        });
    }

    // 末尾 NUL 之后必为空分段，仅对其前的所有完整记录执行解析。
    let without_trailing_nul = &data[..data.len() - 1];

    let entries = without_trailing_nul
        .split(|&byte| byte == 0)
        .map(parse_single_record)
        .collect();

    Ok(entries)
}

/// 解析 `config -z --get-regexp` 输出并逐键校验合法性；同键出现多次时后值覆盖前值。
pub fn parse_config_records_matching<F>(
    data: &[u8],
    is_allowed: F,
    context: &str,
) -> Result<HashMap<String, Option<String>>, ConfigurationError>
where
    F: Fn(&str) -> bool,
{
    let entries = parse_config_records_raw(data, context)?;
    let mut values = HashMap::with_capacity(entries.len());

    for entry in entries {
        if !is_allowed(&entry.key) {
            return Err(ConfigurationError::MalformedOutput {
                context: context.to_owned(),
            });
        }

        values.insert(entry.key, entry.value);
    }

    Ok(values)
}

/// 按 Git 的布尔写法解析；无值的键（`None`）表示 `true`，数字按是否非零判断。
pub fn parse_config_boolean(value: Option<&str>) -> bool {
    let Some(raw) = value else {
        return true;
    };

    match raw.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => true,
        "false" | "no" | "off" | "" => false,
        _ => raw.parse::<i64>().unwrap_or(0) != 0,
    }
}

/// 将缺失或空字符串统一视作未配置（`None`）。
pub fn config_non_empty(value: Option<&Option<String>>) -> Option<String> {
    value
        .and_then(|inner| inner.as_deref())
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// 去除首尾空白后将缺失或纯空白值统一视作未配置（`None`）。
pub fn config_trimmed_non_empty(value: Option<&Option<String>>) -> Option<String> {
    value
        .and_then(|inner| inner.as_deref())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// 按首个 `\n` 字节拆分单条 NUL 记录的键与可选值。
fn parse_single_record(record: &[u8]) -> ConfigEntry {
    match memchr::memchr(b'\n', record) {
        Some(pos) => ConfigEntry {
            key: String::from_utf8_lossy(&record[..pos]).into_owned(),
            value: Some(String::from_utf8_lossy(&record[pos + 1..]).into_owned()),
        },

        None => ConfigEntry {
            key: String::from_utf8_lossy(record).into_owned(),
            value: None,
        },
    }
}
