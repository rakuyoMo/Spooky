//! 各类 Git / SSH 回调入口模式的实现与外部签名程序派发辅助。

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::client::relay_request;

/// 编辑器回调允许读取的原始文件大小上限（4 MiB）。
pub(crate) const MAX_EDITOR_BYTES: usize = 4 * 1024 * 1024;

/// 读取并校验 `SPOOKY_SESSION` 与 `SPOOKY_OPERATION` 环境变量。
pub(crate) fn require_session_env() -> Result<(std::path::PathBuf, String), String> {
    let session = std::env::var_os("SPOOKY_SESSION")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "callback session missing".to_owned())?;

    let operation = std::env::var("SPOOKY_OPERATION")
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "callback operation missing".to_owned())?;

    Ok((std::path::PathBuf::from(session), operation))
}

/// 处理 `git-credential` 协议的 `get` 与 `erase` 动作；其余动作或缺失主机的输入直接成功退出。
pub(crate) fn run_credential(args: &[OsString]) -> i32 {
    let action = args
        .first()
        .map(|arg| arg.to_string_lossy().into_owned())
        .unwrap_or_default();

    if action != "get" && action != "erase" {
        return 0;
    }

    let (session, operation) = match require_session_env() {
        Ok(env) => env,

        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let (protocol, host, path) = read_credential_fields();

    let (Some(protocol), Some(host)) = (protocol, host) else {
        return 0;
    };

    let address = format!("{protocol}://{host}/{}", path.unwrap_or_default());

    // 中继失败、拒绝或超时时静默返回 0，让 Git 回退到 askpass。
    let Ok(value) = relay_request(
        &session,
        &operation,
        "credential",
        Some(action.clone()),
        Some(address),
    ) else {
        return 0;
    };

    if action == "get" {
        let mut stdout = std::io::stdout().lock();

        if stdout.write_all(value.as_bytes()).is_err() || stdout.flush().is_err() {
            return 1;
        }
    }

    0
}

/// 处理 `askpass`、`ssh-askpass` 与 `signing` 交互口令请求，成功时向标准输出打印单行应答。
pub(crate) fn run_askpass(base_kind: &str, args: &[OsString]) -> i32 {
    let (session, operation) = match require_session_env() {
        Ok(env) => env,

        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let kind = resolve_askpass_kind(base_kind);

    let prompt = args
        .first()
        .map(|arg| arg.to_string_lossy().into_owned())
        .unwrap_or_default();

    let value = match relay_request(&session, &operation, kind, Some(prompt), None) {
        Ok(text) => text,

        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let mut stdout = std::io::stdout().lock();

    if stdout.write_all(value.as_bytes()).is_err()
        || stdout.write_all(b"\n").is_err()
        || stdout.flush().is_err()
    {
        return 1;
    }

    0
}

/// 处理 `editor` 回调：读取待编辑文件交由中继确认后覆写原文件；失败或拒绝时保持原文件不变。
pub(crate) fn run_editor(args: &[OsString]) -> i32 {
    let (session, operation) = match require_session_env() {
        Ok(env) => env,

        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let Some(path_arg) = args.first().filter(|arg| !arg.is_empty()) else {
        eprintln!("editor input unavailable");
        return 1;
    };

    let file_path = Path::new(path_arg);

    let file = match File::open(file_path) {
        Ok(handle) => handle,

        Err(_) => {
            eprintln!("editor input unavailable");
            return 1;
        }
    };

    let mut raw = Vec::new();

    if file
        .take((MAX_EDITOR_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .is_err()
    {
        eprintln!("editor input unavailable");
        return 1;
    }

    if raw.len() > MAX_EDITOR_BYTES {
        eprintln!("editor input too large");
        return 1;
    }

    let content = String::from_utf8_lossy(&raw).into_owned();
    let prompt = path_arg.to_string_lossy().into_owned();

    let value = match relay_request(&session, &operation, "editor", Some(prompt), Some(content)) {
        Ok(text) => text,

        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    if fs::write(file_path, value.as_bytes()).is_err() {
        eprintln!("editor output unavailable");
        return 1;
    }

    0
}

/// 代理 `ssh-keygen` 私钥签名调用：配置 `SSH_ASKPASS` 与 `SPOOKY_SIGNING=1` 后替换执行真实签名程序。
pub(crate) fn run_ssh_keygen(argv0: &OsStr, args: &[OsString]) -> i32 {
    let program = configured_program("^gpg\\.ssh\\.program$", "ssh-keygen");
    let env_askpass = std::env::var_os("SSH_ASKPASS");

    let askpass_path =
        derive_ssh_askpass_path(argv0, env_askpass.as_deref(), cfg!(target_os = "windows"));

    let overrides = [
        ("SSH_ASKPASS", askpass_path.as_os_str()),
        ("SSH_ASKPASS_REQUIRE", OsStr::new("force")),
        ("DISPLAY", OsStr::new("spooky:0")),
        ("SPOOKY_SIGNING", OsStr::new("1")),
    ];

    exec_program(&program, args, &overrides)
}

/// 从当前仓库生效的 Git 配置中查询路径型签名程序，忽略本会话临时追加的 `-c` 覆盖。
pub(crate) fn configured_program(pattern: &str, fallback: &str) -> OsString {
    let git_executable = std::env::var_os("SPOOKY_GIT_EXECUTABLE")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("git"));

    let output = Command::new(git_executable)
        .args(["config", "--type=path", "-z", "--get-regexp", pattern])
        .env_remove("SPOOKY_CALLBACK_MODE")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .output();

    let Ok(output) = output else {
        return OsString::from(fallback);
    };

    if !output.status.success() {
        return OsString::from(fallback);
    }

    parse_configured_program_output(&output.stdout).unwrap_or_else(|| OsString::from(fallback))
}

/// 应用环境变量覆盖后直接执行目标外部程序；Unix 下采用 `exec` 替换当前进程，失败固定输出错误并返回 `127`。
pub(crate) fn exec_program(
    program: &OsStr,
    args: &[OsString],
    env_overrides: &[(&str, &OsStr)],
) -> i32 {
    let mut command = Command::new(program);
    command.args(args);

    // 防止本入口的模式环境变量泄漏到真实 git、gpg 或 ssh-keygen 子进程。
    command.env_remove("SPOOKY_CALLBACK_MODE");

    for &(key, value) in env_overrides {
        command.env(key, value);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        let err = command.exec();
        eprintln!("fatal: cannot exec '{}': {err}", program.to_string_lossy());
        127
    }

    #[cfg(not(unix))]
    {
        command
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        match command.status() {
            Ok(status) => status.code().unwrap_or(1),

            Err(err) => {
                eprintln!("fatal: cannot exec '{}': {err}", program.to_string_lossy());
                127
            }
        }
    }
}

/// 从标准输入读取 `git-credential` 键值对，仅保留 `protocol`、`host` 与 `path` 白名单字段。
fn read_credential_fields() -> (Option<String>, Option<String>, Option<String>) {
    let stdin = std::io::stdin().lock();
    let mut reader = BufReader::new(stdin);
    let mut line_bytes = Vec::new();
    let mut protocol = None;
    let mut host = None;
    let mut path = None;

    loop {
        line_bytes.clear();

        let Ok(count) = reader.read_until(b'\n', &mut line_bytes) else {
            break;
        };

        if count == 0 {
            break;
        }

        let line = String::from_utf8_lossy(&line_bytes);
        let trimmed = line.trim_end_matches('\n').trim_end_matches('\r');

        if trimmed.is_empty() {
            break;
        }

        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };

        // 丢弃 password、username、capability、wwwauth 等非地址字段，避免敏感数据被送入日志或协议字段。
        match key {
            "protocol" => protocol = Some(value.to_owned()),
            "host" => host = Some(value.to_owned()),
            "path" => path = Some(value.to_owned()),
            _ => {}
        }
    }

    (protocol, host, path)
}

/// 根据 `SPOOKY_SIGNING` 环境变量决定 `ssh-askpass` 是否升级为 `signing` 类别。
fn resolve_askpass_kind(base_kind: &str) -> &'static str {
    if base_kind == "ssh-askpass" {
        return match std::env::var_os("SPOOKY_SIGNING") {
            Some(value) if !value.is_empty() && value != "0" => "signing",
            _ => "ssh-askpass",
        };
    }

    match base_kind {
        "askpass" => "askpass",
        "signing" => "signing",
        _ => "ssh-askpass",
    }
}

/// 去除配置值字节切片首尾的空白字符（UTF-8 路径按 Unicode 空白裁剪，非 UTF-8 原始字节按 ASCII 空白裁剪）。
fn trim_program_bytes(bytes: &[u8]) -> &[u8] {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.trim().as_bytes();
    }

    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |index| index + 1);

    &bytes[start..end]
}

/// 解析 `git config --type=path -z --get-regexp` 标准输出，按出现顺序应用末项覆盖（空值或纯空白清除生效值）。
fn parse_configured_program_output(stdout: &[u8]) -> Option<OsString> {
    let mut selected: Option<&[u8]> = None;

    for record in stdout.split(|&byte| byte == 0) {
        if record.is_empty() {
            continue;
        }

        let value = match record.iter().position(|&byte| byte == b'\n') {
            Some(newline_pos) => trim_program_bytes(&record[(newline_pos + 1)..]),
            None => b"",
        };

        selected = (!value.is_empty()).then_some(value);
    }

    selected.map(bytes_to_os_string)
}

/// 将原始配置字节切片转换为平台对应的 `OsString`。
fn bytes_to_os_string(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;

        OsString::from_vec(bytes.to_vec())
    }

    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// 根据调用入口 `argv0` 与已有 `SSH_ASKPASS` 环境推导供 `ssh-keygen` 使用的 `askpass` 路径。
fn derive_ssh_askpass_path(
    argv0: &OsStr,
    env_askpass: Option<&OsStr>,
    is_windows: bool,
) -> OsString {
    let argv0_text = argv0.to_string_lossy();
    let (stem, exe_suffix) = split_exe_suffix(&argv0_text);

    if let Some(prefix) = stem.strip_suffix("-ssh-keygen") {
        return OsString::from(format!("{prefix}-askpass{exe_suffix}"));
    }

    if let Some(existing) = env_askpass
        && !existing.is_empty()
    {
        return existing.to_os_string();
    }

    let without_ext = strip_file_extension(&argv0_text);

    if is_windows {
        OsString::from(format!("{without_ext}-askpass.exe"))
    } else {
        OsString::from(format!("{without_ext}-askpass"))
    }
}

/// 剥离末尾不区分大小写的 `.exe` 扩展名，并返回主体与原扩展名切片。
fn split_exe_suffix(value: &str) -> (&str, &str) {
    if let Some(prefix_len) = value.len().checked_sub(4)
        && value.is_char_boundary(prefix_len)
        && value[prefix_len..].eq_ignore_ascii_case(".exe")
    {
        (&value[..prefix_len], &value[prefix_len..])
    } else {
        (value, "")
    }
}

/// 仅去除最后一个路径分量上的文件扩展名，保留目录名中的点号。
fn strip_file_extension(path: &str) -> &str {
    let file_start = path.rfind(['/', '\\']).map(|index| index + 1).unwrap_or(0);

    let file_name = &path[file_start..];

    if let Some(dot_offset) = file_name.rfind('.')
        && dot_offset > 0
    {
        &path[..file_start + dot_offset]
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_configured_program_output_selects_last_non_empty_value() {
        let raw = b"gpg.program\n/usr/local/bin/gpg1\0gpg.openpgp.program\n/opt/bin/gpg2\0";
        assert_eq!(
            parse_configured_program_output(raw),
            Some(OsString::from("/opt/bin/gpg2"))
        );

        let reversed = b"gpg.openpgp.program\n/opt/bin/gpg2\0gpg.program\n/usr/local/bin/gpg1\0";
        assert_eq!(
            parse_configured_program_output(reversed),
            Some(OsString::from("/usr/local/bin/gpg1"))
        );

        let trimmed = b"gpg.program\n  /usr/bin/gpg  \0";
        assert_eq!(
            parse_configured_program_output(trimmed),
            Some(OsString::from("/usr/bin/gpg"))
        );

        // 同键或同槽后置空值 / 纯空白均按末项覆盖语义清空，不残留旧值也不返回空白串。
        assert_eq!(
            parse_configured_program_output(b"gpg.program\n/usr/bin/gpg\0gpg.program\n\0"),
            None
        );
        assert_eq!(
            parse_configured_program_output(b"gpg.program\n/usr/bin/gpg\0gpg.program\n   \t \0"),
            None
        );
        assert_eq!(
            parse_configured_program_output(b"gpg.program\n/usr/bin/gpg\0gpg.openpgp.program\n\0"),
            None
        );
        assert_eq!(parse_configured_program_output(b"gpg.program\n   \0"), None);
        assert_eq!(parse_configured_program_output(b""), None);
    }

    #[test]
    fn derive_ssh_askpass_path_covers_symlink_env_and_fallback() {
        assert_eq!(
            derive_ssh_askpass_path(OsStr::new("/tmp/spooky/cb-ssh-keygen"), None, false),
            OsString::from("/tmp/spooky/cb-askpass")
        );

        assert_eq!(
            derive_ssh_askpass_path(
                OsStr::new(r"C:\Spooky\cb-ssh-keygen.EXE"),
                Some(OsStr::new(r"C:\other\askpass.exe")),
                true,
            ),
            OsString::from(r"C:\Spooky\cb-askpass.EXE")
        );

        assert_eq!(
            derive_ssh_askpass_path(
                OsStr::new("/tmp/spooky-callback"),
                Some(OsStr::new("/custom/askpass")),
                false,
            ),
            OsString::from("/custom/askpass")
        );

        assert_eq!(
            derive_ssh_askpass_path(OsStr::new("/tmp/v1.0/spooky-callback"), None, false),
            OsString::from("/tmp/v1.0/spooky-callback-askpass")
        );

        assert_eq!(
            derive_ssh_askpass_path(
                OsStr::new(r"C:\Program Files\Spooky\spooky-callback.exe"),
                Some(OsStr::new("")),
                true,
            ),
            OsString::from(r"C:\Program Files\Spooky\spooky-callback-askpass.exe")
        );
    }
}
