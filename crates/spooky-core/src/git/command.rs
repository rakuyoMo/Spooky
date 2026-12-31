//! Git 子命令识别、只读与认证判定，以及共享全局选项与凭据配置构造导出。

pub use crate::ssh::config::{
    COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, build_credential_scope_options,
    global_git_options,
};

/// 屏蔽用户配置中的签名、编码与根提交显示选项，保持协议稳定；历史与文件视图沿用同一组选项。
pub const LOG_OPTIONS: &[&str] = &[
    "-c",
    "log.showSignature=false",
    "-c",
    "i18n.logOutputEncoding=UTF-8",
    "-c",
    "log.date=default",
    "-c",
    "log.showRoot=true",
];

/// 校验 Git 对象 ID：拒绝空值、选项和修订表达式，仅允许长度 ≥ 4 的小写十六进制串（兼容 SHA-1、SHA-256 与短哈希）。
pub fn is_valid_object_id(value: &str) -> bool {
    value.len() >= 4
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// 校验完整 Git 对象 ID：仅允许 40 位（SHA-1）或 64 位（SHA-256）小写十六进制串，
/// 供不可变对象缓存与跨调用不变性前提校验使用。
pub fn is_full_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && is_valid_object_id(value)
}

/// 跳过受支持的前置全局参数，定位真正的 Git 子命令在参数切片中的索引。
pub fn git_command_index(arguments: &[String]) -> Option<usize> {
    let mut index = 0usize;

    // 跳过路径规格开关、`-c <键=值>` 与在子目录执行的 `-C <路径>`。
    while index < arguments.len() {
        let arg = arguments[index].as_str();

        if matches!(arg, "--literal-pathspecs" | "--no-literal-pathspecs") {
            index += 1;
        } else if matches!(arg, "-c" | "-C") && index + 1 < arguments.len() {
            index += 2;
        } else {
            break;
        }
    }

    (index < arguments.len()).then_some(index)
}

/// 跳过受支持的全局参数，返回真正的 Git 子命令名称。
pub fn git_command_name(arguments: &[String]) -> Option<&str> {
    git_command_index(arguments).map(|index| arguments[index].as_str())
}

/// 按严格白名单判断 Git 命令是否为纯只读查询；未知命令按写操作处理。
pub fn is_git_read_only(arguments: &[String]) -> bool {
    let Some(index) = git_command_index(arguments) else {
        return false;
    };

    let command = arguments[index].as_str();
    let mut options = &arguments[index + 1..];

    if command == "config" {
        if options.len() >= 2 && options[0] == "--global" && options[1] == "--includes" {
            options = &options[2..];
        }

        // 读取 `.gitmodules` 登记的子模块信息属于只读查询。
        let submodules =
            options.len() == 5 && options[..4] == ["-z", "--file", ".gitmodules", "--get-regexp"];

        // 规范化布尔值或路径值类型的正则配置读取。
        let normalized_typed = options.len() == 4
            && (options[..3] == ["-z", "--type=bool-or-str", "--get-regexp"]
                || options[..3] == ["-z", "--type=path", "--get-regexp"]);

        // 合并配置与仅仓库本地配置的正则读取。
        let merged_regexp = options.len() == 3 && options[..2] == ["-z", "--get-regexp"];
        let local_regexp = options.len() == 4 && options[..3] == ["-z", "--local", "--get-regexp"];

        // 单个配置键的 NUL 分隔读取（如 `user.signingkey`）。
        let single_get = options.len() == 3 && options[..2] == ["-z", "--get"];

        // 仅含纯读取范围 / 格式标志的 `--list` 配置全量读取（如 `--local -z --list`、`--global -z --list`）。
        let list_query = is_read_only_config_list(options);

        return submodules
            || normalized_typed
            || merged_regexp
            || local_regexp
            || single_get
            || list_query;
    }

    if command == "symbolic-ref" && options == ["--quiet", "HEAD"] {
        return true;
    }

    if command == "branch" {
        return options.len() == 1 && options[0] == "--show-current";
    }

    if command == "remote" {
        return options.first().map(String::as_str) == Some("get-url");
    }

    if command == "worktree" {
        return options.first().map(String::as_str) == Some("list");
    }

    if command == "submodule--helper" {
        return options.first().map(String::as_str) == Some("status");
    }

    if command == "lfs" {
        return options.len() == 1 && options[0] == "version";
    }

    if command == "svn" {
        return options.len() == 1 && options[0] == "--version";
    }

    if command == "hash-object" {
        return !options.iter().any(|opt| opt == "-w");
    }

    if command == "stash" {
        return matches!(options.first().map(String::as_str), Some("list" | "show"));
    }

    if command == "format-patch" {
        return options.iter().any(|opt| opt == "--stdout");
    }

    matches!(
        command,
        "status"
            | "rev-parse"
            | "rev-list"
            | "merge-base"
            | "check-ref-format"
            | "show"
            | "log"
            | "ls-files"
            | "for-each-ref"
            | "diff"
            | "var"
            | "cat-file"
            | "--version"
            | "ls-tree"
            | "blame"
            | "shortlog"
            | "archive"
            | "verify-tag"
            | "diff-tree"
            | "ls-remote"
    )
}

/// 判断本机 Git 命令是否需要挂载凭据与签名口令中继会话。
pub fn requires_local_authentication(arguments: &[String]) -> bool {
    let Some(command) = git_command_name(arguments) else {
        return false;
    };

    if matches!(
        command,
        "fetch"
            | "push"
            | "ls-remote"
            | "clone"
            | "commit"
            | "merge"
            | "rebase"
            | "cherry-pick"
            | "revert"
            | "tag"
    ) {
        return true;
    }

    matches!(command, "submodule" | "lfs") && !is_git_read_only(arguments)
}

/// 判断 `git config` 的参数切片是否为不含写标志或位置参数的纯 `--list` 只读查询。
fn is_read_only_config_list(options: &[String]) -> bool {
    let mut has_list = false;

    for opt in options {
        match opt.as_str() {
            "--list" => has_list = true,
            "--local" | "--global" | "--includes" | "--no-includes" | "-z" | "--null" => {}
            _ => return false,
        }
    }

    has_list
}
