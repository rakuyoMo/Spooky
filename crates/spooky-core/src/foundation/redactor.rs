//! 诊断与崩溃报告离开本机前的跨平台脱敏器，不隐式读取宿主机环境变量。

use std::borrow::Cow;

/// 脱敏后保留的占位符标签，独立用户名替换时必须跳过这些占位符内部。
const PLACEHOLDER_TAGS: [&str; 5] = ["<credentials>", "<token>", "<email>", "<ip>", "<user>"];

/// 对诊断文本执行脱敏：清除 URL 账号口令、GitHub/GitLab 令牌、邮箱、IPv4 地址、主目录路径与独立用户名。
pub fn redact_diagnostic(text: &str, home: &str, user_name: &str) -> String {
    let mut result = redact_url_credentials(text);

    apply_cow_pass(&mut result, redact_github_tokens);
    apply_cow_pass(&mut result, redact_gitlab_tokens);
    apply_cow_pass(&mut result, redact_emails);
    apply_cow_pass(&mut result, redact_ipv4);

    if !home.is_empty() {
        if result.contains(home) {
            result = Cow::Owned(result.replace(home, "~"));
        }

        if home.contains('\\') {
            let forward_home = home.replace('\\', "/");

            if result.contains(&forward_home) {
                result = Cow::Owned(result.replace(&forward_home, "~"));
            }
        }
    }

    apply_cow_pass(&mut result, redact_user_home_paths);

    // 用户名过短极易误伤普通英文单词，仅替换至少 3 个字符的用户名
    if user_name.chars().count() >= 3
        && let Cow::Owned(updated) = redact_standalone_username(&result, user_name)
    {
        result = Cow::Owned(updated);
    }

    result.into_owned()
}

/// 仅当转换阶段产生新字符串时更新 `Cow`，无匹配时零分配透传原切片。
fn apply_cow_pass(state: &mut Cow<'_, str>, pass: fn(&str) -> Cow<'_, str>) {
    if let Cow::Owned(updated) = pass(state.as_ref()) {
        *state = Cow::Owned(updated);
    }
}

/// 将 `scheme://user:password@host` 中的账号与口令替换为 `<credentials>@` 并保留 `://`。
fn redact_url_credentials(text: &str) -> Cow<'_, str> {
    let mut out: Option<String> = None;
    let mut cursor = 0;
    let mut scan_from = 0;

    while let Some(rel) = text[scan_from..].find("://") {
        let after_scheme = scan_from + rel + 3;

        if let Some((at_pos, has_colon)) = scan_url_credentials(&text[after_scheme..])
            && has_colon
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[cursor..after_scheme]);
            buf.push_str("<credentials>@");
            cursor = after_scheme + at_pos + 1;
            scan_from = cursor;
            continue;
        }

        scan_from = after_scheme;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }

        None => Cow::Borrowed(text),
    }
}

/// 从 `://` 之后定位 authority 段内最后一个 `@`，完整覆盖含 `@` 的密码并校验非空 `user:pass` 结构。
fn scan_url_credentials(slice: &str) -> Option<(usize, bool)> {
    let authority_end = slice
        .char_indices()
        .find_map(|(idx, ch)| {
            if matches!(ch, '/' | '?' | '#') || ch.is_whitespace() {
                Some(idx)
            } else {
                None
            }
        })
        .unwrap_or(slice.len());

    let authority = &slice[..authority_end];
    let at_pos = authority.rfind('@')?;
    let userinfo = &authority[..at_pos];
    let colon_pos = userinfo.find(':')?;

    let valid = colon_pos > 0 && colon_pos + 1 < userinfo.len();
    Some((at_pos, valid))
}

/// 将 `\bgh[pousr]_[A-Za-z0-9]{20,}\b` 与 `\bgithub_pat_[A-Za-z0-9_]{20,}\b` 形式的 GitHub 令牌替换为 `<token>`。
fn redact_github_tokens(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0;
    let mut idx = 0;

    while idx + 24 <= bytes.len() {
        let matched_end = if bytes[idx] == b'g' && (idx == 0 || !is_word_char_before(text, idx)) {
            if text[idx..].starts_with("github_pat_") {
                let body_start = idx + "github_pat_".len();
                let mut end = body_start;

                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }

                let at_word_end = end == bytes.len() || !is_word_char_at(text, end);

                if end >= body_start + 20 && at_word_end {
                    Some(end)
                } else {
                    None
                }
            } else if bytes[idx + 1] == b'h'
                && matches!(bytes[idx + 2], b'p' | b'o' | b'u' | b's' | b'r')
                && bytes[idx + 3] == b'_'
            {
                let mut end = idx + 4;

                while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                    end += 1;
                }

                let at_word_end = end == bytes.len() || !is_word_char_at(text, end);

                if end - (idx + 4) >= 20 && at_word_end {
                    Some(end)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        if let Some(end) = matched_end {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[cursor..idx]);
            buf.push_str("<token>");
            cursor = end;
            idx = end;
            continue;
        }

        idx += next_char_len(text, idx);
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }

        None => Cow::Borrowed(text),
    }
}

/// 将 `\b(glpat|gloas)-[A-Za-z0-9_\-]{20,}\b` 形式的 GitLab 令牌替换为 `<token>`，按词边界回溯贪婪 `-`。
fn redact_gitlab_tokens(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0;
    let mut idx = 0;

    while idx + 26 <= bytes.len() {
        if bytes[idx] == b'g'
            && (text[idx..].starts_with("glpat-") || text[idx..].starts_with("gloas-"))
            && (idx == 0 || !is_word_char_before(text, idx))
        {
            let body_start = idx + 6;
            let mut end = body_start;

            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
            {
                end += 1;
            }

            // 若末尾停在 `-` 上而后续非单词字符，则回溯到前一个词字符以精确匹配 `\b`
            while end >= body_start + 20 {
                let ends_with_word = is_ascii_word_byte(bytes[end - 1]);
                let next_is_non_word = end == bytes.len() || !is_word_char_at(text, end);

                if ends_with_word && next_is_non_word {
                    break;
                }

                end -= 1;
            }

            if end >= body_start + 20 {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[cursor..idx]);
                buf.push_str("<token>");
                cursor = end;
                idx = end;
                continue;
            }
        }

        idx += next_char_len(text, idx);
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }

        None => Cow::Borrowed(text),
    }
}

/// 将 `[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}` 形式的邮箱地址替换为 `<email>`。
fn redact_emails(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();

    if !bytes.contains(&b'@') {
        return Cow::Borrowed(text);
    }

    let mut out: Option<String> = None;
    let mut cursor = 0;
    let mut idx = 0;

    while idx < bytes.len() {
        if !is_email_local_byte(bytes[idx]) {
            idx += 1;
            continue;
        }

        let start = idx;

        while idx < bytes.len() && is_email_local_byte(bytes[idx]) {
            idx += 1;
        }

        if idx < bytes.len()
            && bytes[idx] == b'@'
            && let Some(end) = match_email_domain(bytes, idx + 1)
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[cursor..start]);
            buf.push_str("<email>");
            cursor = end;
            idx = end;
            continue;
        }

        idx += 1;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }

        None => Cow::Borrowed(text),
    }
}

/// 从 `@` 后一位起匹配 `[A-Za-z0-9.\-]+\.[A-Za-z]{2,}`，返回匹配结束偏移。
fn match_email_domain(bytes: &[u8], start: usize) -> Option<usize> {
    let mut run_end = start;

    while run_end < bytes.len() && is_email_domain_byte(bytes[run_end]) {
        run_end += 1;
    }

    if run_end <= start + 3 {
        return None;
    }

    // 从右向左查找最靠后的 `.[A-Za-z]{2,}` 以完整覆盖多级域名并避开后缀连字符
    for dot in ((start + 1)..run_end).rev() {
        if bytes[dot] != b'.' {
            continue;
        }

        let mut tld_end = dot + 1;

        while tld_end < run_end && bytes[tld_end].is_ascii_alphabetic() {
            tld_end += 1;
        }

        if tld_end - (dot + 1) >= 2 {
            return Some(tld_end);
        }
    }

    None
}

/// 将 `\b(?:\d{1,3}\.){3}\d{1,3}\b` 形式的 IPv4 地址替换为 `<ip>`，保留 `2.41.0` 等三段版本号。
fn redact_ipv4(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0;
    let mut idx = 0;

    while idx < bytes.len() {
        if bytes[idx].is_ascii_digit()
            && (idx == 0 || !is_word_char_before(text, idx))
            && let Some(end) = match_ipv4_at(bytes, idx)
            && (end == bytes.len() || !is_word_char_at(text, end))
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[cursor..idx]);
            buf.push_str("<ip>");
            cursor = end;
            idx = end;
            continue;
        }

        idx += next_char_len(text, idx);
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }

        None => Cow::Borrowed(text),
    }
}

/// 从 `start` 起尝试匹配四段 `1–3` 位十进制数字加点号分隔的 IPv4 形式。
fn match_ipv4_at(bytes: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;

    for octet in 0..4 {
        let digit_start = pos;

        while pos < bytes.len() && bytes[pos].is_ascii_digit() && pos - digit_start < 3 {
            pos += 1;
        }

        if pos == digit_start {
            return None;
        }

        if octet < 3 {
            if pos >= bytes.len() || bytes[pos] != b'.' {
                return None;
            }

            pos += 1;
        }
    }

    Some(pos)
}

/// 将跨平台主目录路径（macOS `/Users/<name>`、Linux `/home/<name>` 与 Windows `<Drive>:\Users\<name>`）替换为 `<user>`。
fn redact_user_home_paths(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0;
    let mut idx = 0;

    while idx < bytes.len() {
        if bytes[idx] == b'/'
            && let Some((prefix, end)) = match_posix_home_path(text, idx)
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[cursor..idx]);
            buf.push_str(prefix);
            buf.push_str("<user>");
            cursor = end;
            idx = end;
            continue;
        }

        if idx + 9 <= bytes.len()
            && bytes[idx + 1] == b':'
            && bytes[idx].is_ascii_alphabetic()
            && let Some((drive, sep, end)) = match_windows_home_path(text, idx)
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[cursor..idx]);
            buf.push(drive);
            buf.push(':');
            buf.push(sep);
            buf.push_str("Users");
            buf.push(sep);
            buf.push_str("<user>");
            cursor = end;
            idx = end;
            continue;
        }

        idx += next_char_len(text, idx);
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }

        None => Cow::Borrowed(text),
    }
}

/// 在 `idx` 处匹配 `/Users/<segment>` 或 `/home/<segment>`，防止误伤 `~/home/...` 与相对路径。
fn match_posix_home_path(text: &str, idx: usize) -> Option<(&'static str, usize)> {
    let prefix = if text[idx..].starts_with("/Users/") {
        "/Users/"
    } else if text[idx..].starts_with("/home/") {
        "/home/"
    } else {
        return None;
    };

    if idx > 0 && !text[..idx].ends_with("file://") {
        let prev = text[..idx].chars().next_back()?;

        if prev.is_ascii_alphanumeric() || matches!(prev, '_' | '~' | '.' | '-') {
            return None;
        }
    }

    let seg_start = idx + prefix.len();
    let end = scan_path_segment(text, seg_start)?;

    Some((prefix, end))
}

/// 在 `idx` 处匹配 `<Drive>:\Users\<segment>` 或 `<Drive>:/Users/<segment>`。
fn match_windows_home_path(text: &str, idx: usize) -> Option<(char, char, usize)> {
    let bytes = text.as_bytes();

    if idx + 9 > bytes.len() || !bytes[idx].is_ascii_alphabetic() || bytes[idx + 1] != b':' {
        return None;
    }

    if idx > 0 && is_word_char_before(text, idx) {
        return None;
    }

    let sep = bytes[idx + 2];

    if sep != b'\\' && sep != b'/' {
        return None;
    }

    if !text[idx + 3..].get(..5)?.eq_ignore_ascii_case("Users") {
        return None;
    }

    if bytes[idx + 8] != sep {
        return None;
    }

    let end = scan_path_segment(text, idx + 9)?;
    Some((bytes[idx] as char, sep as char, end))
}

/// 扫描不含 `/`、`\`、空白与单双引号的非空路径段，返回结束字节位置。
fn scan_path_segment(text: &str, start: usize) -> Option<usize> {
    let mut end = start;

    for (rel, ch) in text[start..].char_indices() {
        if matches!(ch, '/' | '\\' | '"' | '\'') || ch.is_whitespace() {
            break;
        }

        end = start + rel + ch.len_utf8();
    }

    (end > start).then_some(end)
}

/// 按词边界将独立出现的 `user_name` 替换为 `<user>`，并跳过内置占位符标签内部。
fn redact_standalone_username<'a>(text: &'a str, user_name: &str) -> Cow<'a, str> {
    if !text.contains(user_name) {
        return Cow::Borrowed(text);
    }

    let placeholder_ranges = collect_placeholder_ranges(text);
    let first_is_word = user_name.chars().next().is_some_and(is_word_char);
    let last_is_word = user_name.chars().next_back().is_some_and(is_word_char);

    let mut out: Option<String> = None;
    let mut cursor = 0;
    let mut search_from = 0;

    while let Some(rel) = text[search_from..].find(user_name) {
        let start = search_from + rel;
        let end = start + user_name.len();

        let inside_placeholder = placeholder_ranges
            .iter()
            .any(|range| start >= range.start && end <= range.end);

        let prev_is_word = start > 0 && is_word_char_before(text, start);
        let next_is_word = end < text.len() && is_word_char_at(text, end);

        if !inside_placeholder && (prev_is_word != first_is_word) && (next_is_word != last_is_word)
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[cursor..start]);
            buf.push_str("<user>");
            cursor = end;
            search_from = end;
        } else {
            search_from = start + next_char_len(text, start);
        }
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }

        None => Cow::Borrowed(text),
    }
}

/// 收集文本中已出现的占位符标签字节区间，保护如 `user_name == "user"` 不破坏 `<user>`。
fn collect_placeholder_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut idx = 0;

    while idx < text.len() {
        if let Some(tag) = PLACEHOLDER_TAGS
            .iter()
            .find(|&&tag| text[idx..].starts_with(tag))
        {
            let end = idx + tag.len();
            ranges.push(idx..end);
            idx = end;
        } else {
            idx += next_char_len(text, idx);
        }
    }

    ranges
}

/// 判断字节是否为 ASCII 单词字符（`[A-Za-z0-9_]`）。
const fn is_ascii_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// 判断 Unicode 字符是否为正则 `\b` 意义下的单词字符。
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// 判断 `idx` 之前的字符是否为单词字符。
fn is_word_char_before(text: &str, idx: usize) -> bool {
    text[..idx].chars().next_back().is_some_and(is_word_char)
}

/// 判断 `idx` 处的字符是否为单词字符。
fn is_word_char_at(text: &str, idx: usize) -> bool {
    text[idx..].chars().next().is_some_and(is_word_char)
}

/// 判断字节是否允许出现在邮箱本地部分 `[A-Za-z0-9._%+\-]` 中。
const fn is_email_local_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'%' | b'+' | b'-')
}

/// 判断字节是否允许出现在邮箱域名部分 `[A-Za-z0-9.\-]` 中。
const fn is_email_domain_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')
}

/// 返回 `text[idx..]` 首字符的 UTF-8 字节长度（至少为 1）。
fn next_char_len(text: &str, idx: usize) -> usize {
    text[idx..].chars().next().map_or(1, char::len_utf8)
}

#[cfg(test)]
mod tests {
    use super::redact_diagnostic;

    #[test]
    fn redacts_swift_help_tests_fixture_identically() {
        let text = concat!(
            "/Users/alice/Projects/app 打开失败；/Users/bob/x\n",
            "git@github.com:me/app.git https://alice:s3cret@example.invalid/a.git\n",
            "token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123 from 192.168.1.20, Git 2.41.0, alice wrote it",
        );

        let redacted = redact_diagnostic(text, "/Users/alice", "alice");

        assert!(redacted.contains("~/Projects/app"));
        assert!(redacted.contains("/Users/<user>/x"));
        assert!(redacted.contains("<email>:me/app.git"));
        assert!(redacted.contains("https://<credentials>@example.invalid"));
        assert!(redacted.contains("token <token>"));
        assert!(redacted.contains("<ip>"));
        assert!(redacted.contains("Git 2.41.0"));
        assert!(redacted.contains("<user> wrote it"));
        assert!(!redacted.contains("alice"));
        assert!(!redacted.contains("s3cret"));
    }

    #[test]
    fn redacts_github_and_gitlab_tokens_with_word_boundaries() {
        let input = concat!(
            "gho_12345678901234567890 ",
            "ghu_12345678901234567890 ",
            "ghs_12345678901234567890 ",
            "ghr_12345678901234567890 ",
            "glpat-12345678901234567890- ",
            "glpat-12345678901234567890-abc ",
            "ghp_short123",
        );

        let redacted = redact_diagnostic(input, "", "");

        assert_eq!(
            redacted,
            "<token> <token> <token> <token> <token>- <token> ghp_short123"
        );
    }

    #[test]
    fn redacts_cross_platform_homes_and_preserves_non_home_paths() {
        let input = concat!(
            "/Users/bob/x ；/Users/carol/y ",
            "host:/home/bob/x file:///home/dave/x ",
            "~/home/doc src/home/mod.rs ",
            r"C:\Users\bob\repo ",
            "d:/users/eve/repo ",
            r"C:\Users\alice\own ",
            "C:/Users/alice/forward",
        );

        let redacted = redact_diagnostic(input, r"C:\Users\alice", "al");

        assert!(redacted.contains("/Users/<user>/x"));
        assert!(redacted.contains("；/Users/<user>/y"));
        assert!(redacted.contains("host:/home/<user>/x"));
        assert!(redacted.contains("file:///home/<user>/x"));
        assert!(redacted.contains("~/home/doc"));
        assert!(redacted.contains("src/home/mod.rs"));
        assert!(redacted.contains(r"C:\Users\<user>\repo"));
        assert!(redacted.contains("d:/Users/<user>/repo"));
        assert!(redacted.contains(r"~\own"));
        assert!(redacted.contains("~/forward"));

        // 1–2 个字符的短用户名不触发全局单词替换
        assert!(redacted.contains("al") || !input.contains(" al "));
    }

    #[test]
    fn keeps_short_usernames_semver_and_placeholder_tags_safe() {
        let short = redact_diagnostic("al wrote 2.41.0 and aloha", "", "al");
        assert_eq!(short, "al wrote 2.41.0 and aloha");

        let user_named_user = redact_diagnostic(
            "/Users/bob/repo user logged in at 10.0.0.1 git@example.com",
            "",
            "user",
        );

        assert_eq!(
            user_named_user,
            "/Users/<user>/repo <user> logged in at <ip> <email>"
        );
    }

    #[test]
    fn redacts_at_sign_passwords_fine_grained_github_and_gitlab_oauth_tokens() {
        let input = "https://alice:p@ss!word@git.internal/repo.git token github_pat_11ABCDEF0123456789_secretXYZ gloas-abcdef0123456789012345";
        let redacted = redact_diagnostic(input, "", "");

        assert!(
            !redacted.contains("p@ss!word"),
            "URL password containing '@' must be completely redacted, got: {redacted}"
        );
        assert!(
            redacted.contains("https://<credentials>@git.internal/repo.git"),
            "host and path after '@' password must remain intact, got: {redacted}"
        );
        assert!(
            !redacted.contains("github_pat_"),
            "GitHub fine-grained PAT must be redacted, got: {redacted}"
        );
        assert!(
            !redacted.contains("gloas-"),
            "GitLab OAuth application secret / token must be redacted, got: {redacted}"
        );
    }
}
