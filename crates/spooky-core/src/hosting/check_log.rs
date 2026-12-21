//! CI/CD 作业日志清理：剥离时间戳、终端控制码、GitLab 输出流分片与分组标记。

use std::borrow::Cow;

use super::types::HostingService;

/// 一个作业的日志：去掉时间戳、终端控制码与分组标记后的各行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestCheckLog {
    /// 清理后的各行日志。
    pub lines: Vec<String>,
}

/// 从作业日志原文整理出可展示的各行。
///
/// - GitHub：每行开头是时间戳；`##[group]` 一行留下分组标题，`##[endgroup]` 一行不留。
/// - GitLab：新版 Runner 每行开头是时间戳与输出流标记，过长的行被拆开、由 `+` 标记接回；
///   `section_start` 与 `section_end` 不留，同一行里它后面的文字作为分组标题保留。
/// - 回车 `\r` 之后的内容盖掉同一行前面的内容，只留最后写下的一段。
pub fn clean_check_log(text: &str, service: HostingService) -> PullRequestCheckLog {
    let lines = match service {
        HostingService::GitHub => clean_github_log(text),
        HostingService::GitLab => clean_gitlab_log(text),
    };

    PullRequestCheckLog { lines }
}

/// 单遍整理 GitHub 作业日志：剥离 BOM、时间戳、分组前缀与 ANSI 控制码，不分配中间行集合。
fn clean_github_log(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }

    // 原文以换行结尾时，剥离末尾单个 `\n` 即可，保留其前可能存在的空行或空白时间戳行。
    let body = text.strip_suffix('\n').unwrap_or(text);

    body.split('\n')
        .filter_map(|raw_with_cr| {
            let raw = raw_with_cr.strip_suffix('\r').unwrap_or(raw_with_cr);
            let untimed = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
            let content = strip_leading_timestamp(untimed).unwrap_or(untimed);
            clean_github_line(content)
        })
        .collect()
}

/// 整理 GitLab 作业日志：先拼接 `+` 续行，再清理 `\r`、控制码与分组标记。
fn clean_gitlab_log(text: &str) -> Vec<String> {
    let mut joined: Vec<String> = Vec::new();

    // 先去掉 BOM 与时间戳，把 GitLab 拆开的行接回去（控制码可能正好被拆在两行之间）。
    for raw_with_cr in text.split('\n') {
        let raw = raw_with_cr.strip_suffix('\r').unwrap_or(raw_with_cr);
        let untimed = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);

        if let Some(after_ts) = strip_leading_timestamp(untimed) {
            // 输出流标记只跟在时间戳后面。
            if let Some((flag, rest)) = strip_gitlab_stream_marker(after_ts) {
                if flag == b'+'
                    && let Some(last) = joined.last_mut()
                {
                    last.push_str(rest);
                } else {
                    joined.push(rest.to_owned());
                }

                continue;
            }

            joined.push(after_ts.to_owned());
        } else {
            joined.push(untimed.to_owned());
        }
    }

    // 原文以换行结尾时，最后一个空段不是一行。
    if joined.last().is_some_and(String::is_empty) {
        joined.pop();
    }

    joined.into_iter().filter_map(clean_gitlab_line).collect()
}

/// 剥离行首的 `YYYY-MM-DDTHH:MM:SS.<digits>Z ` 时间戳；不匹配时返回 `None`。
fn strip_leading_timestamp(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();

    // 最小长度：`YYYY-MM-DDTHH:MM:SS.0Z ` 为 23 字节。
    if bytes.len() < 23 {
        return None;
    }

    let fixed_digits = bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && bytes[10] == b'T'
        && bytes[11..13].iter().all(u8::is_ascii_digit)
        && bytes[13] == b':'
        && bytes[14..16].iter().all(u8::is_ascii_digit)
        && bytes[16] == b':'
        && bytes[17..19].iter().all(u8::is_ascii_digit)
        && bytes[19] == b'.';

    if !fixed_digits {
        return None;
    }

    let mut pos = 20;

    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }

    if pos == 20 || pos + 1 >= bytes.len() || bytes[pos] != b'Z' || bytes[pos + 1] != b' ' {
        return None;
    }

    Some(&line[pos + 2..])
}

/// 剥离 GitLab 输出流标记 `^[0-9a-f]{2}[OE]([ +])`，返回标记位字节与剩余内容。
fn strip_gitlab_stream_marker(line: &str) -> Option<(u8, &str)> {
    let bytes = line.as_bytes();

    if bytes.len() < 4 {
        return None;
    }

    let valid_hex = is_lower_hex(bytes[0]) && is_lower_hex(bytes[1]);
    let valid_stream = matches!(bytes[2], b'O' | b'E');
    let valid_flag = matches!(bytes[3], b' ' | b'+');

    if valid_hex && valid_stream && valid_flag {
        Some((bytes[3], &line[4..]))
    } else {
        None
    }
}

/// 判断字节是否为小写 ASCII 十六进制数字。
fn is_lower_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}

/// 剥离 ANSI CSI（`ESC [`）与 OSC（`ESC ]`）终端控制码，无转义字节时零拷贝借用原切片。
fn strip_ansi_controls(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();

    if !bytes.contains(&0x1B) {
        return Cow::Borrowed(input);
    }

    let mut output = String::with_capacity(input.len());
    let mut copied_until = 0usize;
    let mut index = 0usize;

    while index < bytes.len() {
        if bytes[index] != 0x1B {
            index += 1;
            continue;
        }

        match bytes.get(index + 1) {
            Some(&b'[') => {
                let mut cursor = index + 2;

                while cursor < bytes.len() && matches!(bytes[cursor], b'0'..=b'9' | b';' | b'?') {
                    cursor += 1;
                }

                while cursor < bytes.len() && (0x20..=0x2F).contains(&bytes[cursor]) {
                    cursor += 1;
                }

                if cursor < bytes.len() && (0x40..=0x7E).contains(&bytes[cursor]) {
                    output.push_str(&input[copied_until..index]);
                    index = cursor + 1;
                    copied_until = index;
                } else {
                    index += 1;
                }
            }

            Some(&b']') => {
                let mut cursor = index + 2;

                while cursor < bytes.len() && bytes[cursor] != 0x07 && bytes[cursor] != 0x1B {
                    cursor += 1;
                }

                if cursor < bytes.len() && bytes[cursor] == 0x07 {
                    cursor += 1;
                } else if cursor + 1 < bytes.len()
                    && bytes[cursor] == 0x1B
                    && bytes[cursor + 1] == b'\\'
                {
                    cursor += 2;
                }

                output.push_str(&input[copied_until..index]);
                index = cursor;
                copied_until = index;
            }

            _ => {
                index += 1;
            }
        }
    }

    output.push_str(&input[copied_until..]);
    Cow::Owned(output)
}

/// 整理 GitHub 日志的单个逻辑行：`##[endgroup]` 丢弃，其余去掉 `##[group]` 前缀与终端控制码。
fn clean_github_line(line: &str) -> Option<String> {
    if line == "##[endgroup]" {
        return None;
    }

    let without_group = line.strip_prefix("##[group]").unwrap_or(line);
    Some(strip_ansi_controls(without_group).into_owned())
}

/// 整理 GitLab 日志的单个逻辑行：按 `\r` 分段、去掉控制码与分组标记后保留最后一段非空内容。
fn clean_gitlab_line(line: String) -> Option<String> {
    // 无回车与转义序列的普通行直接复用原字符串，避免多余拷贝。
    if !line.contains('\r') && !line.as_bytes().contains(&0x1B) {
        return (!is_gitlab_section_marker(&line)).then_some(line);
    }

    let mut has_marker = false;
    let mut last_kept: Option<Cow<'_, str>> = None;

    for raw_segment in line.split('\r') {
        if raw_segment.is_empty() {
            continue;
        }

        let cleaned = strip_ansi_controls(raw_segment);

        if is_gitlab_section_marker(&cleaned) {
            has_marker = true;
            continue;
        }

        if !cleaned.is_empty() {
            last_kept = Some(cleaned);
        }
    }

    if let Some(last) = last_kept {
        Some(last.into_owned())
    } else if has_marker {
        None
    } else {
        Some(String::new())
    }
}

/// 判断整段文字是否匹配 GitLab 分组标记 `^section_(start|end):\d+:.*$`。
fn is_gitlab_section_marker(segment: &str) -> bool {
    let rest = if let Some(after) = segment.strip_prefix("section_start:") {
        after
    } else if let Some(after) = segment.strip_prefix("section_end:") {
        after
    } else {
        return false;
    };

    let bytes = rest.as_bytes();
    let mut digits = 0usize;

    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }

    digits > 0 && digits < bytes.len() && bytes[digits] == b':'
}

#[cfg(test)]
mod tests {
    use super::{HostingService, PullRequestCheckLog, clean_check_log};

    #[test]
    fn github_log_strips_bom_timestamps_groups_ansi_and_crlf() {
        let raw = "\u{FEFF}2026-11-24T05:12:03.8137910Z Current runner version: '2.338.2'\n\
                   2026-11-24T05:12:05.5789300Z ##[group]Run actions/checkout@v7\n\
                   2026-11-24T05:12:05.5789880Z with:\r\n\
                   2026-11-24T05:12:05.5813550Z ##[endgroup]\n\
                   2026-11-24T05:12:12.5329810Z \u{1B}[36;1mmise run swift:lint\u{1B}[0m\n\
                   2026-11-24T05:12:12.5949960Z \n\
                   2026-11-24T05:25:26.3072400Z ##[error]Process completed with exit code 1.\n";

        let cleaned = clean_check_log(raw, HostingService::GitHub);

        assert_eq!(
            cleaned,
            PullRequestCheckLog {
                lines: vec![
                    "Current runner version: '2.338.2'".to_owned(),
                    "Run actions/checkout@v7".to_owned(),
                    "with:".to_owned(),
                    "mise run swift:lint".to_owned(),
                    String::new(),
                    "##[error]Process completed with exit code 1.".to_owned(),
                ],
            }
        );
    }

    #[test]
    fn gitlab_log_joins_split_lines_handles_sections_cr_and_legacy_format() {
        let esc = "\u{1B}";
        let raw = format!(
            "2026-11-24T09:50:08.150044Z 00O {esc}[0KRunning with gitlab-runner 19.3.0{esc}[0;m\n\
             2026-11-24T09:50:08.150311Z 00O section_start:1795513808:prepare_executor\r{esc}[0K\n\
             2026-11-24T09:50:08.150316Z 00O+{esc}[0K{esc}[36;1mPreparing the executor{esc}[0;m{esc}[0;m\n\
             2026-11-24T09:50:35.720929Z 01O section_end:1795513816:get_sources\r{esc}[0\n\
             2026-11-24T09:50:35.720973Z 01O+Ksection_start:1795513835:step_script\r{esc}[0\n\
             2026-11-24T09:50:35.722928Z 01O+K{esc}[32;1m$ npm install{esc}[0m\n\
             2026-11-24T09:50:36.100000Z 01O \n\
             2026-11-24T09:50:36.200000Z 01E Receiving objects:  10%\rReceiving objects: 100%\n\
             2026-11-24T09:50:36.961914Z 01O section_end:1795513835:step_script\r{esc}[0\n\
             2026-11-24T09:50:36.962184Z 01O+K\n\
             2026-11-24T09:50:37.354420Z 00O {esc}[32;1mJob succeeded{esc}[0;m\n"
        );

        let cleaned = clean_check_log(&raw, HostingService::GitLab);

        assert_eq!(
            cleaned.lines,
            vec![
                "Running with gitlab-runner 19.3.0",
                "Preparing the executor",
                "$ npm install",
                "",
                "Receiving objects: 100%",
                "Job succeeded",
            ]
        );

        // 旧版没有时间戳：不识别 `00O ` 流标记，仍整理分组与控制码。
        let legacy = format!(
            "section_start:1560896352:step_script\r{esc}[0K{esc}[36;1mExecuting the script{esc}[0;m\n\
             00O is not a stream marker here\n\
             section_end:1560896353:step_script\r{esc}[0K\n"
        );

        assert_eq!(
            clean_check_log(&legacy, HostingService::GitLab).lines,
            vec!["Executing the script", "00O is not a stream marker here"]
        );

        assert!(clean_check_log("", HostingService::GitLab).lines.is_empty());
    }

    #[test]
    fn strips_osc_sequences_with_bel_st_or_unterminated_and_preserves_utf8() {
        let raw = "2026-11-24T05:12:03.1Z \u{1B}]0;窗口标题\u{07}前\u{1B}]8;;https://example.com\u{1B}\\链接\u{1B}]99;unterminated";
        let cleaned = clean_check_log(raw, HostingService::GitHub);
        assert_eq!(cleaned.lines, vec!["前链接"]);
    }

    #[test]
    fn preserves_empty_lines_and_trailing_blank_timestamped_lines() {
        for service in [HostingService::GitHub, HostingService::GitLab] {
            assert!(clean_check_log("", service).lines.is_empty());
            assert_eq!(clean_check_log("a\n", service).lines, vec!["a"]);
            assert_eq!(clean_check_log("a\n\n", service).lines, vec!["a", ""]);
            assert_eq!(clean_check_log("a\r\n", service).lines, vec!["a"]);
        }

        assert_eq!(
            clean_check_log("2026-11-24T05:12:12.5949960Z \n", HostingService::GitHub).lines,
            vec![""]
        );
        assert_eq!(
            clean_check_log("a\n2026-11-24T05:12:12.5949960Z \n", HostingService::GitHub).lines,
            vec!["a", ""]
        );

        assert_eq!(
            clean_check_log("2026-11-24T09:50:36.100000Z 01O \n", HostingService::GitLab).lines,
            vec![""]
        );
        assert_eq!(
            clean_check_log(
                "a\n2026-11-24T09:50:36.100000Z 01O \n",
                HostingService::GitLab
            )
            .lines,
            vec!["a", ""]
        );
    }
}
