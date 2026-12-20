//! `git-svn` 子进程执行边界、认证与证书错误识别及 SVN URL 规范化。

use std::sync::Arc;

use crate::git::{
    GitCommandResult, GitErrorKind, GitExecutionError, GitExecutionOptions, GitOperationSink,
    GitRunner,
};
use crate::process::OutputMode;
use crate::runtime::CancelToken;

/// 探测所选 Git 是否具备 `git-svn` 及运行依赖；缺失时统一返回 `SvnFailure::Unavailable`。
pub async fn require_available(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<(), super::SvnFailure> {
    let arguments = ["--version".to_owned()];

    match run(runner, &arguments, OutputMode::Buffered, None, cancel).await {
        Ok(_) => Ok(()),
        Err(super::SvnFailure::Cancelled) => Err(super::SvnFailure::Cancelled),
        Err(_) => Err(super::SvnFailure::Unavailable),
    }
}

/// 执行 `git svn` 子命令，仅返回结构化结果或脱敏后的失败分类，防止 stderr 中的凭据外泄。
pub async fn run(
    runner: &GitRunner,
    arguments: &[String],
    output_mode: OutputMode,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<GitCommandResult, super::SvnFailure> {
    if runner.is_remote() {
        return Err(super::SvnFailure::Target);
    }

    // 统一禁用交互编辑器与自动暂存变基选项，保持子进程非交互执行。
    let mut full_arguments = Vec::with_capacity(7 + arguments.len());
    full_arguments.extend([
        "-c".to_owned(),
        "core.editor=:".to_owned(),
        "-c".to_owned(),
        "rebase.autoStash=false".to_owned(),
        "-c".to_owned(),
        "rebase.updateRefs=false".to_owned(),
        "svn".to_owned(),
    ]);
    full_arguments.extend(arguments.iter().cloned());

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0],
        output_mode,
        allows_interaction: false,
    };

    // `git-svn` 经 SVN 库自行读取本机认证缓存，子进程无终端也不接收交互提示。
    let execution = runner
        .allowing_interaction(false)
        .execute(&full_arguments, None, &options, sink, cancel)
        .await;

    match execution {
        Ok(result) => Ok(result),

        Err(GitExecutionError::Git(git_error)) => {
            if git_error.is_cancelled() || git_error.kind == GitErrorKind::Cancelled {
                return Err(super::SvnFailure::Cancelled);
            }

            let message = String::from_utf8_lossy(&git_error.result.stderr).to_lowercase();

            if ["certificate", "e230001", "e170001: server ssl"]
                .iter()
                .any(|needle| message.contains(needle))
            {
                return Err(super::SvnFailure::Certificate);
            }

            if [
                "authenticat",
                "authoriz",
                "e170001",
                "e215004",
                "credentials",
                "password",
                "forbidden",
            ]
            .iter()
            .any(|needle| message.contains(needle))
            {
                return Err(super::SvnFailure::Authentication);
            }

            Err(super::SvnFailure::Command)
        }

        Err(GitExecutionError::Ssh(_)) => Err(super::SvnFailure::Command),
    }
}

/// 校验并规范化 SVN 地址：非展示模式拒绝携带密码，展示模式剥离用户信息，并保留路径百分号编码。
pub fn normalize_url(value: &str, for_display: bool) -> Option<String> {
    if value.is_empty()
        || value.chars().any(char::is_whitespace)
        || value.contains('?')
        || value.contains('#')
        || value.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return None;
    }

    let (raw_scheme, rest) = value.split_once(':')?;

    if !is_valid_scheme(raw_scheme) {
        return None;
    }

    let scheme = raw_scheme.to_ascii_lowercase();

    if !matches!(
        scheme.as_str(),
        "file" | "http" | "https" | "svn" | "svn+ssh"
    ) {
        return None;
    }

    let parsed = parse_authority_and_path(&scheme, rest)?;

    if !for_display && parsed.has_password {
        return None;
    }

    if !is_valid_percent_encoding(parsed.path)
        || parsed
            .userinfo
            .is_some_and(|info| !is_valid_percent_encoding(info))
        || !is_valid_percent_encoding(parsed.host)
    {
        return None;
    }

    // `git-svn` 在探测时会移除末尾斜杠；仅剥离字面 `'/'`，保留 `%2F` 等百分号编码。
    let mut normalized_path = parsed.path;

    while normalized_path.len() > 1 && normalized_path.ends_with('/') {
        normalized_path = &normalized_path[..normalized_path.len() - 1];
    }

    let mut output = String::with_capacity(value.len() + 2);
    output.push_str(&scheme);
    output.push_str("://");

    if !for_display && let Some(userinfo) = parsed.userinfo {
        output.push_str(userinfo);
        output.push('@');
    }

    output.push_str(&parsed.host.to_ascii_lowercase());

    if let Some(port) = parsed.port {
        output.push(':');
        output.push_str(port);
    }

    output.push_str(normalized_path);
    Some(output)
}

/// 解析后的 URL 权限与路径切片。
struct ParsedUrlParts<'a> {
    /// 原始 `userinfo` 片段（不含 `@`）。
    userinfo: Option<&'a str>,

    /// `userinfo` 中是否包含密码分隔符 `:`。
    has_password: bool,

    /// 主机名或 IPv6 字面量。
    host: &'a str,

    /// 可选端口字符串。
    port: Option<&'a str>,

    /// 原始路径切片。
    path: &'a str,
}

/// 校验 RFC 3986 协议名语法。
fn is_valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };

    first.is_ascii_alphabetic()
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// 校验百分号编码中每个 `%` 后都紧跟两位十六进制数字。
fn is_valid_percent_encoding(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0usize;

    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len()
                || !bytes[index + 1].is_ascii_hexdigit()
                || !bytes[index + 2].is_ascii_hexdigit()
            {
                return false;
            }

            index += 3;
        } else {
            index += 1;
        }
    }

    true
}

/// 拆分 `scheme:` 之后的 authority 与 path，并按协议规则校验 host 与绝对路径。
fn parse_authority_and_path<'a>(scheme: &str, rest: &'a str) -> Option<ParsedUrlParts<'a>> {
    if let Some(after_slashes) = rest.strip_prefix("//") {
        let (authority, path) = match after_slashes.find('/') {
            Some(index) => (&after_slashes[..index], &after_slashes[index..]),
            None => (after_slashes, ""),
        };

        if authority.contains('\\') {
            return None;
        }

        let (userinfo, has_password, hostport) = match authority.split_once('@') {
            Some((info, host_part)) => {
                if host_part.contains('@') {
                    return None;
                }

                (Some(info), info.contains(':'), host_part)
            }

            None => (None, false, authority),
        };

        let (host, port) = parse_host_and_port(hostport)?;

        if scheme == "file" {
            if !path.starts_with('/') {
                return None;
            }
        } else if host.is_empty() {
            return None;
        }

        return Some(ParsedUrlParts {
            userinfo,
            has_password,
            host,
            port,
            path,
        });
    }

    // `file:/path` 形式缺省 host，规范化时补为空 host 以生成 `file:///path`。
    if scheme == "file" && rest.starts_with('/') {
        return Some(ParsedUrlParts {
            userinfo: None,
            has_password: false,
            host: "",
            port: None,
            path: rest,
        });
    }

    None
}

/// 拆分主机与端口，支持 `[IPv6]` 字面量格式。
fn parse_host_and_port(hostport: &str) -> Option<(&str, Option<&str>)> {
    if hostport.starts_with('[') {
        let close = hostport.find(']')?;

        if close <= 1 || hostport[1..close].contains('[') {
            return None;
        }

        let host = &hostport[..=close];
        let remainder = &hostport[close + 1..];

        if remainder.is_empty() {
            return Some((host, None));
        }

        let port = remainder.strip_prefix(':')?;

        if !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }

        return Some((host, Some(port)));
    }

    if hostport.contains('[') || hostport.contains(']') {
        return None;
    }

    if let Some((host, port)) = hostport.split_once(':') {
        if port.contains(':') || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }

        return Some((host, Some(port)));
    }

    Some((hostport, None))
}
