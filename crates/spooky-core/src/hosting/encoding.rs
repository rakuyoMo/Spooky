//! 托管 API 路径编码、表单序列化与 URL 构造工具。

use url::Url;

use super::error::HostingError;
use super::types::HostingInstance;

/// 对单个路径段或表单键值执行严格百分号编码：仅保留 `A-Za-z0-9-._~`，其余 UTF-8 字节转为大写 `%XX`。
pub fn encoded_segment(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";

    let bytes = text.as_bytes();
    let mut out = String::with_capacity(bytes.len());

    for &byte in bytes {
        if matches!(
            byte,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~'
        ) {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }

    out
}

/// 将字段按字典序排序后编码为 `application/x-www-form-urlencoded` 请求体字节。
pub fn form_body(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut sorted = fields.to_vec();
    sorted.sort_by(|left, right| left.0.cmp(right.0));

    let mut body = String::new();

    for (index, (key, value)) in sorted.into_iter().enumerate() {
        if index > 0 {
            body.push('&');
        }

        body.push_str(&encoded_segment(key));
        body.push('=');
        body.push_str(&encoded_segment(value));
    }

    body.into_bytes()
}

/// 构造 GitHub 仓库 API 路径：`repos/<owner>/<repo>`，跳过空段并逐段转义。
pub fn github_repository_path(project: &str) -> String {
    let encoded_segments: Vec<String> = project
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(encoded_segment)
        .collect();

    format!("repos/{}", encoded_segments.join("/"))
}

/// 构造 GitLab 项目 API 路径：`projects/<转义后的完整路径>`，`/` 编码为 `%2F`。
pub fn gitlab_project_path(project: &str) -> String {
    format!("projects/{}", encoded_segment(project))
}

/// 基于实例 API 根地址构造完整请求 URL：保留 `path` 中已有的 `%2F` 不作二次转义，查询参数逐项使用 `encoded_segment` 拼接。
pub fn build_api_url(
    instance: &HostingInstance,
    path: &str,
    query: &[(String, String)],
) -> Result<String, HostingError> {
    let base = instance.api_url();
    let trimmed_base = base.trim_end_matches('/');

    // 先校验实例 API 根地址自身合法。
    Url::parse(trimmed_base).map_err(|_| HostingError::Incompatible(instance.display_name()))?;

    let clean_path = path.strip_prefix('/').unwrap_or(path);
    let mut raw_url = format!("{trimmed_base}/{clean_path}");

    if !query.is_empty() {
        raw_url.push('?');

        for (index, (key, value)) in query.iter().enumerate() {
            if index > 0 {
                raw_url.push('&');
            }

            raw_url.push_str(&encoded_segment(key));
            raw_url.push('=');
            raw_url.push_str(&encoded_segment(value));
        }
    }

    let parsed =
        Url::parse(&raw_url).map_err(|_| HostingError::Incompatible(instance.display_name()))?;

    Ok(parsed.into())
}

/// 解码百分号编码的 UTF-8 片段；遇到非法 `%XX` 序列或非 UTF-8 字节时返回 `None`。
pub fn percent_decode_utf8(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0usize;

    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;

            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }

    String::from_utf8(decoded).ok()
}

/// 将单个十六进制 ASCII 字符转为半字节数值。
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
