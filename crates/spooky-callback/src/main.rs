//! 跨平台原生回调入口二进制，负责按调用名或子命令派发 Git / SSH 交互请求。

mod client;
mod gpg;
mod modes;
mod rewrite;
mod toolbar;

use std::ffi::OsString;
use std::process::ExitCode;

/// 回调入口支持的运行模式分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Git HTTPS / HTTP 交互式凭据提示（`GIT_ASKPASS` / `core.askPass`）。
    Askpass,

    /// SSH 私钥口令提示（`SSH_ASKPASS`）。
    SshAskpass,

    /// 直接发起的签名口令提示（`signing`）。
    Signing,

    /// 提交信息或交互式变基编辑器（`GIT_EDITOR` / `GIT_SEQUENCE_EDITOR`）。
    Editor,

    /// Git 凭据助手协议（`credential`）。
    Credential,

    /// GPG 签名与验签包装入口。
    Gpg,

    /// SSH 签名密钥 `ssh-keygen` 包装入口。
    SshKeygen,

    /// 交互式变基 todo 序列核对与替换入口。
    RewriteSequence,

    /// 交互式变基提交信息改写入口。
    RewriteMessage,

    /// 自定义工具栏脚本 `spooky` 回调命令入口。
    Toolbar,
}

fn main() -> ExitCode {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    let raw_args: Vec<OsString> = std::env::args_os().collect();
    let argv0_os = raw_args.first().cloned().unwrap_or_default();
    let argv0 = argv0_os.to_string_lossy();
    let tail_args = raw_args.get(1..).unwrap_or(&[]);
    let env_mode = std::env::var("SPOOKY_CALLBACK_MODE").ok();

    let Some((mode, mode_args)) = resolve_mode_with_env(&argv0, tail_args, env_mode.as_deref())
    else {
        eprintln!("unknown callback operation");
        return ExitCode::from(1);
    };

    let code = match mode {
        Mode::Askpass => modes::run_askpass("askpass", mode_args),
        Mode::SshAskpass => modes::run_askpass("ssh-askpass", mode_args),
        Mode::Signing => modes::run_askpass("signing", mode_args),
        Mode::Editor => modes::run_editor(mode_args),
        Mode::Credential => modes::run_credential(mode_args),
        Mode::Gpg => gpg::run_gpg(mode_args),
        Mode::SshKeygen => modes::run_ssh_keygen(&argv0_os, mode_args),
        Mode::RewriteSequence => rewrite::run_rewrite_sequence(mode_args),
        Mode::RewriteMessage => rewrite::run_rewrite_message(mode_args),
        Mode::Toolbar => toolbar::run_toolbar(mode_args),
    };

    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// 根据程序调用名 `argv0` 的后缀或首个子命令参数解析目标回调模式与透传参数切片。
#[cfg(test)]
fn resolve_mode<'a>(argv0: &str, args: &'a [OsString]) -> Option<(Mode, &'a [OsString])> {
    resolve_mode_with_env(argv0, args, None)
}

/// 按 `argv0` 后缀、`SPOOKY_CALLBACK_MODE` 与首个子命令参数的优先级解析目标回调模式与透传参数切片。
fn resolve_mode_with_env<'a>(
    argv0: &str,
    args: &'a [OsString],
    env_mode: Option<&str>,
) -> Option<(Mode, &'a [OsString])> {
    let program_name = argv0.rsplit(['/', '\\']).next().unwrap_or(argv0);
    let stem = strip_exe_suffix(program_name);

    // `-git-askpass` 必须先于 `-askpass` 判断，避免被后者后缀抢先匹配。
    let suffix_mode = if stem.ends_with("-git-askpass") {
        Some(Mode::Askpass)
    } else if stem.ends_with("-askpass") {
        Some(Mode::SshAskpass)
    } else if stem.ends_with("-gpg") {
        Some(Mode::Gpg)
    } else if stem.ends_with("-ssh-keygen") {
        Some(Mode::SshKeygen)
    } else if stem.ends_with("-editor") {
        Some(Mode::Editor)
    } else if stem.eq_ignore_ascii_case("spooky") {
        Some(Mode::Toolbar)
    } else {
        None
    };

    if let Some(mode) = suffix_mode {
        return Some((mode, args));
    }

    // 未命中 `argv0` 后缀时优先检查 `SPOOKY_CALLBACK_MODE`，命中则原样透传全部参数。
    if let Some(mode) = env_mode.and_then(parse_mode_name) {
        return Some((mode, args));
    }

    let subcommand = args.first()?.to_str()?;
    let subcommand_mode = parse_mode_name(subcommand)?;

    Some((subcommand_mode, &args[1..]))
}

/// 将模式名称字符串映射为对应的 `Mode` 枚举值。
fn parse_mode_name(name: &str) -> Option<Mode> {
    match name {
        "askpass" => Some(Mode::Askpass),
        "ssh-askpass" => Some(Mode::SshAskpass),
        "signing" => Some(Mode::Signing),
        "editor" => Some(Mode::Editor),
        "credential" => Some(Mode::Credential),
        "gpg" => Some(Mode::Gpg),
        "ssh-keygen" => Some(Mode::SshKeygen),
        "rewrite-sequence" => Some(Mode::RewriteSequence),
        "rewrite-message" => Some(Mode::RewriteMessage),
        "toolbar" => Some(Mode::Toolbar),
        _ => None,
    }
}

/// 剥离程序名末尾不区分大小写的 `.exe` 扩展名。
fn strip_exe_suffix(value: &str) -> &str {
    if let Some(prefix_len) = value.len().checked_sub(4)
        && value.is_char_boundary(prefix_len)
        && value[prefix_len..].eq_ignore_ascii_case(".exe")
    {
        &value[..prefix_len]
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn resolve_mode_matches_unix_and_windows_exe_suffixes_with_priority() {
        let prompt_args = os_args(&["Password for 'https://example.com':"]);

        // `-git-askpass` 必须优先于 `-askpass` 匹配并保留全部参数。
        assert_eq!(
            resolve_mode("/tmp/spooky-1/callback-git-askpass", &prompt_args),
            Some((Mode::Askpass, prompt_args.as_slice()))
        );

        assert_eq!(
            resolve_mode(
                r"C:\Users\dev\Spooky\callback-git-askpass.EXE",
                &prompt_args
            ),
            Some((Mode::Askpass, prompt_args.as_slice()))
        );

        assert_eq!(
            resolve_mode("/tmp/spooky-1/callback-askpass", &prompt_args),
            Some((Mode::SshAskpass, prompt_args.as_slice()))
        );

        assert_eq!(
            resolve_mode(r"C:\Spooky\callback-askpass.Exe", &prompt_args),
            Some((Mode::SshAskpass, prompt_args.as_slice()))
        );

        assert_eq!(
            resolve_mode("/tmp/callback-gpg", &prompt_args),
            Some((Mode::Gpg, prompt_args.as_slice()))
        );

        assert_eq!(
            resolve_mode(r"C:\Spooky\callback-ssh-keygen.exe", &prompt_args),
            Some((Mode::SshKeygen, prompt_args.as_slice()))
        );

        assert_eq!(
            resolve_mode("/tmp/callback-editor.eXe", &prompt_args),
            Some((Mode::Editor, prompt_args.as_slice()))
        );
    }

    #[test]
    fn resolve_mode_falls_back_to_subcommands_and_rejects_unknown() {
        // 父目录名含后缀时不能误判，仍应按主程序名走子命令分派。
        let askpass_args = os_args(&["askpass", "Password:"]);
        assert_eq!(
            resolve_mode("/tmp/dir-askpass/spooky-callback", &askpass_args),
            Some((Mode::Askpass, &askpass_args[1..]))
        );

        let ssh_askpass_args = os_args(&["ssh-askpass", "Passphrase:"]);
        assert_eq!(
            resolve_mode(r"C:\Spooky\spooky-callback.EXE", &ssh_askpass_args),
            Some((Mode::SshAskpass, &ssh_askpass_args[1..]))
        );

        let signing_args = os_args(&["signing", "PIN:"]);
        assert_eq!(
            resolve_mode("spooky-callback", &signing_args),
            Some((Mode::Signing, &signing_args[1..]))
        );

        let editor_args = os_args(&["editor", "/tmp/COMMIT_EDITMSG"]);
        assert_eq!(
            resolve_mode("spooky-callback", &editor_args),
            Some((Mode::Editor, &editor_args[1..]))
        );

        let cred_args = os_args(&["credential", "get"]);
        assert_eq!(
            resolve_mode("spooky-callback", &cred_args),
            Some((Mode::Credential, &cred_args[1..]))
        );

        let gpg_args = os_args(&["gpg", "-bsau", "KEY"]);
        assert_eq!(
            resolve_mode("spooky-callback", &gpg_args),
            Some((Mode::Gpg, &gpg_args[1..]))
        );

        let keygen_args = os_args(&["ssh-keygen", "-Y", "sign"]);
        assert_eq!(
            resolve_mode("spooky-callback", &keygen_args),
            Some((Mode::SshKeygen, &keygen_args[1..]))
        );

        let rewrite_seq_args = os_args(&["rewrite-sequence", "/tmp/spec.json", "/tmp/todo"]);
        assert_eq!(
            resolve_mode("spooky-callback", &rewrite_seq_args),
            Some((Mode::RewriteSequence, &rewrite_seq_args[1..]))
        );

        let rewrite_msg_args = os_args(&["rewrite-message", "/tmp/spec.json", "/tmp/msg"]);
        assert_eq!(
            resolve_mode("spooky-callback", &rewrite_msg_args),
            Some((Mode::RewriteMessage, &rewrite_msg_args[1..]))
        );

        // 未知子命令与空参数必须返回 None。
        let unknown_args = os_args(&["serve"]);
        assert_eq!(resolve_mode("spooky-callback", &unknown_args), None);
        assert_eq!(resolve_mode("spooky-callback.exe", &[]), None);
    }

    #[test]
    fn resolve_mode_with_env_respects_priority_and_passes_all_args() {
        let prompt_args = os_args(&["Password:"]);

        // `argv0` 后缀优先级必须高于 `SPOOKY_CALLBACK_MODE`。
        assert_eq!(
            resolve_mode_with_env("/tmp/callback-gpg", &prompt_args, Some("editor")),
            Some((Mode::Gpg, prompt_args.as_slice()))
        );

        let all_modes = [
            ("askpass", Mode::Askpass),
            ("ssh-askpass", Mode::SshAskpass),
            ("signing", Mode::Signing),
            ("editor", Mode::Editor),
            ("credential", Mode::Credential),
            ("gpg", Mode::Gpg),
            ("ssh-keygen", Mode::SshKeygen),
            ("rewrite-sequence", Mode::RewriteSequence),
            ("rewrite-message", Mode::RewriteMessage),
        ];

        for (mode_name, expected_mode) in all_modes {
            assert_eq!(
                resolve_mode_with_env("spooky-callback", &prompt_args, Some(mode_name)),
                Some((expected_mode, prompt_args.as_slice()))
            );
        }

        // 未命中 `SPOOKY_CALLBACK_MODE` 时，应回退到首参数子命令分派并剥离首参数。
        let subcommand_args = os_args(&["editor", "/tmp/COMMIT_EDITMSG"]);

        assert_eq!(
            resolve_mode_with_env("spooky-callback", &subcommand_args, Some("")),
            Some((Mode::Editor, &subcommand_args[1..]))
        );

        assert_eq!(
            resolve_mode_with_env("spooky-callback", &subcommand_args, Some("unknown")),
            Some((Mode::Editor, &subcommand_args[1..]))
        );

        let unknown_args = os_args(&["serve"]);
        assert_eq!(
            resolve_mode_with_env("spooky-callback", &unknown_args, Some("unknown")),
            None
        );
    }

    #[test]
    fn resolve_mode_routes_toolbar_by_program_name_env_and_subcommand() {
        let notify_args = os_args(&["notify", "Build Done"]);

        // 程序名去除 `.exe` 后精确为 `spooky`（不区分大小写）时直接路由到 Toolbar 并保留全部参数。
        for argv0 in [
            "spooky",
            "bin/spooky",
            "/tmp/Spooky-Script-1/bin/spooky",
            r"bin\spooky.exe",
            r"C:\Temp\Spooky-Script-1\bin\SPOOKY.EXE",
            r"C:\Temp\bin\Spooky.Exe",
        ] {
            assert_eq!(
                resolve_mode(argv0, &notify_args),
                Some((Mode::Toolbar, notify_args.as_slice())),
                "expected toolbar mode for argv0={argv0}"
            );

            // `argv0` 精确匹配 `spooky` 时优先级必须高于 `SPOOKY_CALLBACK_MODE`。
            assert_eq!(
                resolve_mode_with_env(argv0, &notify_args, Some("askpass")),
                Some((Mode::Toolbar, notify_args.as_slice())),
                "expected argv0 toolbar priority over env for argv0={argv0}"
            );
        }

        // 环境变量 `SPOOKY_CALLBACK_MODE=toolbar` 命中时原样透传全部参数。
        assert_eq!(
            resolve_mode_with_env("spooky-callback", &notify_args, Some("toolbar")),
            Some((Mode::Toolbar, notify_args.as_slice()))
        );

        // 子命令 `toolbar` 命中时剥离首个子命令参数。
        let subcommand_args = os_args(&["toolbar", "sidebar", "toggle-visibility"]);
        assert_eq!(
            resolve_mode("spooky-callback", &subcommand_args),
            Some((Mode::Toolbar, &subcommand_args[1..]))
        );

        assert_eq!(
            resolve_mode(r"C:\Spooky\spooky-callback.exe", &subcommand_args),
            Some((Mode::Toolbar, &subcommand_args[1..]))
        );

        // 父目录名为 `spooky` 但程序名为 `spooky-callback` 时绝不能误判为 Toolbar。
        assert_eq!(
            resolve_mode("/tmp/spooky/spooky-callback", &notify_args),
            None
        );
    }
}
