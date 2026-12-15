//! 回调中继线缆协议模型与跨平台参数、路径转义纯规则函数。

use serde::{Deserialize, Serialize};

use crate::process::platform::{TargetPlatform, current_platform};

/// 客户端发送给回调中继的单行 JSON 请求载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireRequest {
    /// 256 位十六进制随机会话令牌。
    pub token: String,

    /// 用于防重放校验的请求唯一标识。
    pub id: String,

    /// 发起回调的关联操作标识。
    pub operation: String,

    /// 请求类别字符串（如 `"askpass"`、`"heartbeat"`）。
    pub kind: String,

    /// 可选的提示文字。
    pub prompt: Option<String>,

    /// 可选的待编辑正文或附加输入内容。
    pub content: Option<String>,
}

/// 回调中继返回给客户端的单行 JSON 应答载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireResponse {
    /// 请求是否被接受并成功应答。
    pub accepted: bool,

    /// 应答成功时携带的文本结果；拒绝时固定为 `None`。
    pub value: Option<String>,
}

impl WireResponse {
    /// 构造表示接受并携带应答内容的响应。
    pub fn accepted(value: String) -> Self {
        Self {
            accepted: true,
            value: Some(value),
        }
    }

    /// 构造表示拒绝或取消的响应，不携带任何文本值。
    pub fn rejected() -> Self {
        Self {
            accepted: false,
            value: None,
        }
    }
}

/// 启动回环回调中继后提供给子进程或远端会话的连接凭据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// 中继实际绑定的本地回环端口。
    pub port: u16,

    /// 用于鉴权的会话令牌。
    pub token: String,
}

/// 按 POSIX shell 单引号规则转义单个参数，内部单引号转为 `'\''`。
pub fn quote_posix_shell_arg(arg: &str) -> String {
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('\'');

    for ch in arg.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }

    quoted.push('\'');
    quoted
}

/// 按 Microsoft `CommandLineToArgvW` 完整规则转义单个 Windows 命令行参数。
pub fn quote_windows_argv(arg: &str) -> String {
    if arg.is_empty() {
        return String::from("\"\"");
    }

    // 仅当参数包含空白字符或双引号时才需要包裹双引号并处理反斜杠翻倍。
    if !arg.chars().any(|ch| ch.is_whitespace() || ch == '"') {
        return arg.to_owned();
    }

    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');

    let mut pending_backslashes = 0usize;

    for ch in arg.chars() {
        if ch == '\\' {
            pending_backslashes += 1;
            continue;
        }

        if ch == '"' {
            // 紧邻双引号前的连续 k 个反斜杠必须翻倍为 2k + 1 个反斜杠再加引号。
            for _ in 0..(pending_backslashes * 2 + 1) {
                quoted.push('\\');
            }

            quoted.push('"');
            pending_backslashes = 0;
            continue;
        }

        for _ in 0..pending_backslashes {
            quoted.push('\\');
        }

        pending_backslashes = 0;
        quoted.push(ch);
    }

    // 紧邻闭合双引号前的连续 k 个反斜杠必须翻倍为 2k 个反斜杠。
    for _ in 0..(pending_backslashes * 2) {
        quoted.push('\\');
    }

    quoted.push('"');
    quoted
}

/// 将可执行路径或脚本路径转义为适用于 Git 内部 POSIX shell 的参数形式。
pub fn quote_git_shell_path(path: &str, platform: TargetPlatform) -> String {
    match platform {
        TargetPlatform::Unix => quote_posix_shell_arg(path),

        // Git for Windows 通过 MSYS2 sh.exe 解析 GIT_EDITOR / core.askPass，需将反斜杠规范为正斜杠。
        TargetPlatform::Windows => {
            let normalized = path.replace('\\', "/");
            quote_posix_shell_arg(&normalized)
        }
    }
}

/// 按当前编译平台规则将路径转义为适用于 Git 内部 shell 的参数形式。
pub fn quote_git_shell_path_current(path: &str) -> String {
    quote_git_shell_path(path, current_platform())
}

/// 将可执行路径与固定参数拼装为 Git 内部 shell 可直接执行的完整命令串。
pub fn quote_git_shell_command(
    executable: &str,
    args: &[&str],
    platform: TargetPlatform,
) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_git_shell_path(executable, platform));

    for arg in args {
        parts.push(quote_posix_shell_arg(arg));
    }

    parts.join(" ")
}

/// 按当前编译平台规则拼装适用于 Git 内部 shell 的完整命令串。
pub fn quote_git_shell_command_current(executable: &str, args: &[&str]) -> String {
    quote_git_shell_command(executable, args, current_platform())
}

/// 规范化写入 Git 配置的路径值，在 Windows 上将反斜杠替换为正斜杠。
pub fn git_config_path_value(path: &str, platform: TargetPlatform) -> String {
    match platform {
        TargetPlatform::Windows => path.replace('\\', "/"),
        TargetPlatform::Unix => path.to_owned(),
    }
}
