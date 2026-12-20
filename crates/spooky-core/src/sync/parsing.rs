//! Fetch / Push porcelain 输出解析、`skipFetchAll` 配置读取与远端地址主机提取。

use std::collections::HashSet;

use crate::configuration::parse_config_records_raw;
use crate::git::is_valid_object_id;

use super::{RemoteReferenceUpdate, SyncError};

/// 解析 `fetch --porcelain` 的单行结果。
///
/// 格式为标志与一个空格，后面是以空格分隔的旧对象、新对象与本地引用；标志本身可能是空格。
/// 写入 `FETCH_HEAD` 的新引用没有旧对象，Git 把旧对象写成全 0。
pub fn parse_fetch_line(line: &str) -> Option<RemoteReferenceUpdate> {
    let mut chars = line.chars();
    let flag = chars.next()?;

    if !matches!(flag, ' ' | '*' | '+' | '-' | '=' | '!' | 't') {
        return None;
    }

    if chars.next() != Some(' ') {
        return None;
    }

    // 保留空段以拒绝多余空格。
    let rest = chars.as_str();
    let fields: Vec<&str> = rest.split(' ').collect();

    if fields.len() != 3
        || !is_valid_object_id(fields[0])
        || !is_valid_object_id(fields[1])
        || fields[2].is_empty()
    {
        return None;
    }

    Some(RemoteReferenceUpdate {
        flag,
        reference: fields[2].to_owned(),
        old_object: Some(fields[0].to_owned()),
        new_object: Some(fields[1].to_owned()),
        source: None,
        summary: None,
    })
}

/// 解析 `fetch --porcelain` 的完整标准输出；跳过空行，保留行首空格标志，有一行不合格式即失败。
pub fn parse_fetch(data: &[u8]) -> Result<Vec<RemoteReferenceUpdate>, SyncError> {
    let text = String::from_utf8_lossy(data);
    let mut updates = Vec::new();

    for raw_line in text.split('\n') {
        // 仅去除行尾 CR，不能 trim 行首空格以免丢失快进标志 `' '`。
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if line.is_empty() {
            continue;
        }

        let update = parse_fetch_line(line)
            .ok_or_else(|| SyncError::MalformedOutput("fetch --porcelain".to_owned()))?;

        updates.push(update);
    }

    Ok(updates)
}

/// 解析 `push --porcelain` 的完整标准输出；跳过连接抬头与收尾行，保留行首空格标志。
pub fn parse_push(data: &[u8]) -> Result<Vec<RemoteReferenceUpdate>, SyncError> {
    let malformed = || SyncError::MalformedOutput("push --porcelain".to_owned());
    let text = String::from_utf8_lossy(data);
    let mut updates = Vec::new();

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if line.is_empty()
            || line.starts_with("To ")
            || line == "Done"
            || line.starts_with("branch '")
        {
            continue;
        }

        // 每行按制表符分为 3 段：状态标志、源:目标引用、结果说明原文。
        let mut fields = line.splitn(3, '\t');

        let flag_str = fields.next().ok_or_else(malformed)?;
        let mut flag_chars = flag_str.chars();
        let flag = flag_chars.next().ok_or_else(malformed)?;

        if flag_chars.next().is_some() || !matches!(flag, ' ' | '*' | '+' | '-' | '=' | '!') {
            return Err(malformed());
        }

        let refspec = fields.next().ok_or_else(malformed)?;
        let (source, reference) = refspec.split_once(':').ok_or_else(malformed)?;

        if reference.is_empty() {
            return Err(malformed());
        }

        let summary = fields.next().ok_or_else(malformed)?;

        updates.push(RemoteReferenceUpdate {
            flag,
            reference: reference.to_owned(),
            old_object: None,
            new_object: None,
            source: Some(source.to_owned()),
            summary: Some(summary.to_owned()),
        });
    }

    Ok(updates)
}

/// 解析 `config -z --get-regexp` 读出的 `remote.<名称>.skipFetchAll`，返回需跳过的远端集合。
///
/// 键的第一个点与最后一个点之间是远端名，远端名本身可以含点；同一个键多次出现时以最后一次的值为准。
pub fn parse_skipped_remotes(data: &[u8]) -> Result<HashSet<String>, SyncError> {
    let entries = parse_config_records_raw(data, "remote config")
        .map_err(|_| SyncError::MalformedOutput("remote config".to_owned()))?;

    let mut skipped = HashSet::new();

    for entry in entries {
        let Some(rest) = entry.key.strip_prefix("remote.") else {
            return Err(SyncError::MalformedOutput("remote config".to_owned()));
        };

        let Some((name, variable)) = rest.rsplit_once('.') else {
            return Err(SyncError::MalformedOutput("remote config".to_owned()));
        };

        if name.is_empty() || !variable.eq_ignore_ascii_case("skipfetchall") {
            return Err(SyncError::MalformedOutput("remote config".to_owned()));
        }

        // 仅写键名（`None`）与空值同样视为开启，后出现的配置覆盖前值。
        let enabled = matches!(
            entry
                .value
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "true" | "yes" | "on" | "1" | ""
        );

        if enabled {
            skipped.insert(name.to_owned());
        } else {
            skipped.remove(name);
        }
    }

    Ok(skipped)
}

/// 按 Git 的远端地址写法取出主机；写不出主机时返回 `None`。
///
/// - `<协议>://[用户@]主机[:端口]/路径`：协议限 `ssh`、`git`、`http`、`https`、`ftp`、`ftps`，IPv6 主机写在方括号里
/// - scp 写法 `[用户@]主机:路径`：第一个 “:” 之前没有 “/” 与 “\” 时成立；主机带端口或是 IPv6 时整段写在方括号里
/// - `file://`、本机路径（含 Windows 盘符路径与 UNC 路径）与 `<传输>::<地址>` 等地址返回 `None`
pub fn remote_address_host(url: &str) -> Option<String> {
    if let Some(scheme_end) = url.find("://") {
        let scheme = url[..scheme_end].to_ascii_lowercase();

        if !matches!(
            scheme.as_str(),
            "ssh" | "git" | "http" | "https" | "ftp" | "ftps"
        ) {
            return None;
        }

        let after_scheme = &url[scheme_end + 3..];
        let authority = after_scheme.split('/').next().unwrap_or(after_scheme);

        return host_in_authority(authority, true);
    }

    // 远端辅助程序的 `<传输>::<地址>`，传输名只有 ASCII 字母、数字与 `+` `-` `.`。
    if let Some(transport_end) = url.find("::")
        && is_transport_name(&url[..transport_end])
    {
        return None;
    }

    // 先排除 `<ASCII 字母>:\` 与 `<ASCII 字母>:/` 形式的 Windows 盘符路径，避免被误认作 scp 主机。
    if is_windows_drive_path(url) {
        return None;
    }

    let colon = scp_colon_index(url)?;

    if url[..colon].contains('/') || url[..colon].contains('\\') {
        return None;
    }

    host_in_authority(&url[..colon], false)
}

/// 返回 scp 写法里分开主机与路径的 “:” 字节索引；主机段写在方括号里时是 “]” 之后的那个。
fn scp_colon_index(url: &str) -> Option<usize> {
    if !url.starts_with('[') {
        return url.find(':');
    }

    let close = url.find("]:")?;
    Some(close + 1)
}

/// 去掉用户名与端口后的主机；结果为空时返回 `None`。
fn host_in_authority(authority: &str, separated_by_port: bool) -> Option<String> {
    let mut text = authority;

    // 方括号里是 IPv6 地址，或 scp 写法的 `[用户@主机:端口]`。
    if text.starts_with('[')
        && let Some(close) = text.find(']')
    {
        text = &text[1..close];
        text = text.rsplit_once('@').map_or(text, |(_, right)| right);

        let colons = text.bytes().filter(|byte| *byte == b':').count();
        let host = if colons == 1 {
            text.split(':').next().unwrap_or(text)
        } else {
            text
        };

        return (!host.is_empty()).then(|| host.to_owned());
    }

    text = text.rsplit_once('@').map_or(text, |(_, right)| right);

    if separated_by_port
        && text.starts_with('[')
        && let Some(close) = text.find(']')
    {
        text = &text[1..close];
    } else if separated_by_port {
        text = text.split(':').next().unwrap_or(text);
    }

    (!text.is_empty()).then(|| text.to_owned())
}

/// 判断前缀是否为远端辅助程序的传输名。
fn is_transport_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// 判断地址是否为 `<ASCII 字母>:\` 或 `<ASCII 字母>:/` 形式的 Windows 盘符路径。
fn is_windows_drive_path(url: &str) -> bool {
    let bytes = url.as_bytes();

    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}
