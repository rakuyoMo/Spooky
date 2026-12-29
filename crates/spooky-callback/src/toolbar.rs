//! 自定义工具栏脚本 `spooky` 回调命令入口，负责严格参数校验与回环 TCP 同步交付。

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::client::{
    MAX_MESSAGE_BYTES, RELAY_IO_TIMEOUT, random_request_id, send_loopback_line_with_read_timeout,
    validate_and_load_session,
};

/// 工具栏回调命令首选会话目录环境变量名。
pub(crate) const TOOLBAR_SESSION_DIR_ENV: &str = "SPOOKY_TOOLBAR_SESSION_DIR";

/// 工具栏回调命令回退会话目录环境变量名。
pub(crate) const CALLBACK_SESSION_DIR_ENV: &str = "SPOOKY_CALLBACK_SESSION_DIR";

/// `spooky` 参数非法时输出到标准错误的用法说明（与 `spooky_core::platform::SCRIPT_COMMAND_USAGE` 完全一致）。
pub(crate) const TOOLBAR_USAGE: &str = "\
usage: spooky notify <title> [<body>]
       spooky dialog <title> [<message>] [<content>]
       spooky diff-view <unified|side-by-side|toggle>
       spooky sidebar <fixed|floating|toggle|show|hide|toggle-visibility>";

/// 与 `spooky_core::platform::ScriptCallbackCommand` 线缆格式一致的结构化指令载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
enum ToolbarCommandPayload<'a> {
    /// `spooky notify <title> [<body>]`：请求宿主发送系统通知。
    Notify {
        /// 非空通知标题。
        title: &'a str,

        /// 可选通知正文。
        body: &'a str,
    },

    /// `spooky dialog <title> [<message>] [<content>]`：请求宿主弹出对话框。
    Dialog {
        /// 非空对话框标题。
        title: &'a str,

        /// 可选说明文字。
        message: &'a str,

        /// 可选附加详情内容。
        content: &'a str,
    },

    /// `spooky diff-view <unified|side-by-side|toggle>`：切换全局 Diff 视图。
    DiffView {
        /// 经过白名单校验的动作名。
        action: &'a str,
    },

    /// `spooky sidebar <fixed|floating|toggle|show|hide|toggle-visibility>`：切换侧边栏模式或显隐。
    Sidebar {
        /// 经过白名单校验的动作名。
        action: &'a str,
    },
}

/// 发送给宿主回环 TCP 工具栏回调服务端的单行 JSON 请求信封。
#[derive(Debug, Serialize)]
struct ToolbarWireRequest<'a> {
    /// 256 位十六进制随机会话令牌。
    token: &'a str,

    /// 用于防重放校验的一次性请求标识。
    id: &'a str,

    /// 已校验的工具栏回调指令载荷。
    payload: ToolbarCommandPayload<'a>,
}

/// 宿主回环 TCP 工具栏回调服务端返回的单行 JSON 应答信封。
#[derive(Debug, Deserialize)]
struct ToolbarWireResponse {
    /// 宿主是否已校验通过并完成同步交付。
    accepted: bool,
}

/// 执行 `spooky` 工具栏回调命令：参数非法返回 `2`，通道 / 校验失败返回 `1`，宿主确认接收后返回 `0`。
pub(crate) fn run_toolbar(args: &[OsString]) -> i32 {
    let Some(payload) = parse_toolbar_arguments(args) else {
        eprintln!("{TOOLBAR_USAGE}");
        return 2;
    };

    let session_dir = match resolve_session_dir_from_env() {
        Ok(dir) => dir,

        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    match send_toolbar_command(&session_dir, payload) {
        Ok(()) => 0,

        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

/// 严格校验命令行参数（含 UTF-8 合法性、子命令个数、非空标题与动作白名单）。
fn parse_toolbar_arguments<'a>(args: &'a [OsString]) -> Option<ToolbarCommandPayload<'a>> {
    // 严格要求所有参数为合法 UTF-8，拒绝无法无损解码的系统字节串。
    let text_args: Vec<&'a str> = args
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()?;

    let subcommand = *text_args.first()?;

    match subcommand {
        "notify" if (2..=3).contains(&text_args.len()) && !text_args[1].is_empty() => {
            Some(ToolbarCommandPayload::Notify {
                title: text_args[1],
                body: text_args.get(2).copied().unwrap_or(""),
            })
        }

        "dialog" if (2..=4).contains(&text_args.len()) && !text_args[1].is_empty() => {
            Some(ToolbarCommandPayload::Dialog {
                title: text_args[1],
                message: text_args.get(2).copied().unwrap_or(""),
                content: text_args.get(3).copied().unwrap_or(""),
            })
        }

        "diff-view" if text_args.len() == 2 => {
            let action = match text_args[1] {
                "unified" | "side-by-side" | "toggle" => text_args[1],
                _ => return None,
            };

            Some(ToolbarCommandPayload::DiffView { action })
        }

        "sidebar" if text_args.len() == 2 => {
            let action = match text_args[1] {
                "fixed" | "floating" | "toggle" | "show" | "hide" | "toggle-visibility" => {
                    text_args[1]
                }
                _ => return None,
            };

            Some(ToolbarCommandPayload::Sidebar { action })
        }

        _ => None,
    }
}

/// 按 `SPOOKY_TOOLBAR_SESSION_DIR` → `SPOOKY_CALLBACK_SESSION_DIR` 的顺序解析私有会话目录。
fn resolve_session_dir_from_env() -> Result<PathBuf, String> {
    let toolbar_dir = std::env::var_os(TOOLBAR_SESSION_DIR_ENV);
    let callback_dir = std::env::var_os(CALLBACK_SESSION_DIR_ENV);

    select_session_dir(toolbar_dir.as_deref(), callback_dir.as_deref())
}

/// 根据两个候选环境变量值选择首个非空会话目录路径。
fn select_session_dir(
    toolbar_dir: Option<&std::ffi::OsStr>,
    callback_dir: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    if let Some(dir) = toolbar_dir.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(dir));
    }

    if let Some(dir) = callback_dir.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(dir));
    }

    Err("toolbar session missing".to_owned())
}

/// 校验会话目录凭证并通过本地回环 TCP 同步发送工具栏指令，等待宿主确认后返回。
fn send_toolbar_command(
    session_dir: &std::path::Path,
    payload: ToolbarCommandPayload<'_>,
) -> Result<(), String> {
    let info = validate_and_load_session(session_dir)?;
    let id = random_request_id()?;
    let read_timeout = toolbar_read_timeout(&payload);

    let request = ToolbarWireRequest {
        token: &info.token,
        id: &id,
        payload,
    };

    let mut encoded = serde_json::to_vec(&request).map_err(|_| "relay encode failed".to_owned())?;
    encoded.push(b'\n');

    if encoded.len() > MAX_MESSAGE_BYTES {
        return Err("relay message too large".to_owned());
    }

    let line = send_loopback_line_with_read_timeout(info.port, &encoded, read_timeout)?;

    let response: ToolbarWireResponse =
        serde_json::from_slice(&line).map_err(|_| "invalid relay response".to_owned())?;

    if !response.accepted {
        return Err("toolbar command refused".to_owned());
    }

    Ok(())
}

/// 返回单条工具栏指令等待宿主应答的读取超时：模态 `dialog` 取消固定超时以允许用户长时间阅读，其余指令保留默认超时防挂死。
fn toolbar_read_timeout(payload: &ToolbarCommandPayload<'_>) -> Option<Duration> {
    match payload {
        ToolbarCommandPayload::Dialog { .. } => None,

        ToolbarCommandPayload::Notify { .. }
        | ToolbarCommandPayload::DiffView { .. }
        | ToolbarCommandPayload::Sidebar { .. } => Some(RELAY_IO_TIMEOUT),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_toolbar_arguments_accepts_all_four_commands_and_preserves_special_text() {
        let notify_min = os_args(&["notify", "构建完成"]);
        assert_eq!(
            parse_toolbar_arguments(&notify_min),
            Some(ToolbarCommandPayload::Notify {
                title: "构建完成",
                body: "",
            })
        );

        let notify_full = os_args(&["notify", "Build \"OK\"", "line 1\nline 2"]);
        assert_eq!(
            parse_toolbar_arguments(&notify_full),
            Some(ToolbarCommandPayload::Notify {
                title: "Build \"OK\"",
                body: "line 1\nline 2",
            })
        );

        let dialog_min = os_args(&["dialog", "部署确认"]);
        assert_eq!(
            parse_toolbar_arguments(&dialog_min),
            Some(ToolbarCommandPayload::Dialog {
                title: "部署确认",
                message: "",
                content: "",
            })
        );

        let dialog_full = os_args(&["dialog", "Title", "Message with spaces", "详情\n第二行"]);
        assert_eq!(
            parse_toolbar_arguments(&dialog_full),
            Some(ToolbarCommandPayload::Dialog {
                title: "Title",
                message: "Message with spaces",
                content: "详情\n第二行",
            })
        );

        for action in ["unified", "side-by-side", "toggle"] {
            let args = os_args(&["diff-view", action]);
            assert_eq!(
                parse_toolbar_arguments(&args),
                Some(ToolbarCommandPayload::DiffView { action })
            );
        }

        for action in [
            "fixed",
            "floating",
            "toggle",
            "show",
            "hide",
            "toggle-visibility",
        ] {
            let args = os_args(&["sidebar", action]);
            assert_eq!(
                parse_toolbar_arguments(&args),
                Some(ToolbarCommandPayload::Sidebar { action })
            );
        }
    }

    #[test]
    fn parse_toolbar_arguments_rejects_invalid_arity_empty_title_and_unknown_actions() {
        let invalid_cases: &[&[&str]] = &[
            &[],
            &["unknown", "arg"],
            &["notify"],
            &["notify", ""],
            &["notify", "", "body"],
            &["notify", "title", "body", "extra"],
            &["dialog"],
            &["dialog", ""],
            &["dialog", "a", "b", "c", "d"],
            &["diff-view"],
            &["diff-view", "split"],
            &["diff-view", "unified", "extra"],
            &["sidebar"],
            &["sidebar", "collapsed"],
            &["sidebar", "show", "extra"],
        ];

        for case in invalid_cases {
            let args = os_args(case);
            assert_eq!(
                parse_toolbar_arguments(&args),
                None,
                "expected invalid arguments to be rejected: {case:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn parse_toolbar_arguments_rejects_non_utf8_os_strings() {
        use std::os::unix::ffi::OsStringExt;

        let bad_title = OsString::from_vec(vec![0xFF, 0xFE]);
        let args = vec![OsString::from("notify"), bad_title];

        assert_eq!(parse_toolbar_arguments(&args), None);
    }

    #[test]
    fn select_session_dir_prefers_toolbar_env_and_falls_back_to_callback_env() {
        assert_eq!(
            select_session_dir(Some(OsStr::new("/tmp/tb")), Some(OsStr::new("/tmp/cb"))),
            Ok(PathBuf::from("/tmp/tb"))
        );

        assert_eq!(
            select_session_dir(Some(OsStr::new("")), Some(OsStr::new("/tmp/cb"))),
            Ok(PathBuf::from("/tmp/cb"))
        );

        assert_eq!(
            select_session_dir(None, Some(OsStr::new("/tmp/cb"))),
            Ok(PathBuf::from("/tmp/cb"))
        );

        assert!(select_session_dir(None, None).is_err());
        assert!(select_session_dir(Some(OsStr::new("")), Some(OsStr::new(""))).is_err());
    }

    #[test]
    fn toolbar_read_timeout_disables_fixed_timeout_only_for_modal_dialog() {
        let dialog = ToolbarCommandPayload::Dialog {
            title: "部署确认",
            message: "请仔细核对变更",
            content: "",
        };

        assert_eq!(toolbar_read_timeout(&dialog), None);

        let notify = ToolbarCommandPayload::Notify {
            title: "完成",
            body: "",
        };
        let diff_view = ToolbarCommandPayload::DiffView { action: "toggle" };
        let sidebar = ToolbarCommandPayload::Sidebar { action: "show" };

        assert_eq!(toolbar_read_timeout(&notify), Some(RELAY_IO_TIMEOUT));
        assert_eq!(toolbar_read_timeout(&diff_view), Some(RELAY_IO_TIMEOUT));
        assert_eq!(toolbar_read_timeout(&sidebar), Some(RELAY_IO_TIMEOUT));
    }
}
