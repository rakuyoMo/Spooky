//! SSH 可执行文件解析、主机位置校验、进程参数构造与远端命令行转义规则。

use crate::process::platform::null_device_path;

use super::{SshConfig, SshError, SshErrorKind};

/// 本机与远端 Git 执行前共同清除的 14 项环境变量，避免外部环境劫持仓库定位、编辑器或路径规格。
pub const COMMON_REMOVED_GIT_ENV_VARS: [&str; 14] = [
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// 仅远端 Git 执行前额外清除的 8 项环境变量，防止远端宿主拦截认证或注入全局配置。
const REMOTE_ONLY_REMOVED_GIT_ENV_VARS: [&str; 8] = [
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// 本机与远端 Git 执行时统一固定的英文 locale 与禁用终端交互提示环境变量。
pub const FIXED_GIT_ENV_VARS: [(&str, &str); 3] = [
    ("LANG", "en_US.UTF-8"),
    ("LC_ALL", "en_US.UTF-8"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

/// 每条 Git 命令统一附加的全局选项，禁止分页与颜色并保护外部工作区锁。
const GLOBAL_GIT_OPTIONS: [&str; 8] = [
    "--no-pager",
    "--no-optional-locks",
    "-c",
    "color.ui=never",
    "-c",
    "core.quotepath=off",
    "-c",
    "lfs.forceprogress=true",
];

/// 按目标平台解析默认的系统 `ssh` 可执行文件路径。
pub fn default_ssh_executable() -> String {
    #[cfg(windows)]
    {
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            let candidate = std::path::PathBuf::from(system_root)
                .join("System32")
                .join("OpenSSH")
                .join("ssh.exe");

            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }

        "ssh.exe".to_owned()
    }

    #[cfg(not(windows))]
    {
        "/usr/bin/ssh".to_owned()
    }
}

/// 判断名称能否作为单个 SSH 配置别名安全交给系统 `ssh`：非空、不以 `-` 开头，且不含空白、`@`、`:`、`/` 与 `\0`。
pub fn is_connectable_host_alias(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.as_bytes().contains(&0)
        && !name
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '@' | ':' | '/'))
}

/// 校验远端主机别名及目标路径；主机连接模式下跳过绝对路径校验。
pub fn validate_location(host: &str, path: &str, host_scoped: bool) -> Result<(), SshError> {
    if !is_connectable_host_alias(host) {
        return Err(SshError::new(SshErrorKind::InvalidHost));
    }

    if !host_scoped && (!path.starts_with('/') || path.as_bytes().contains(&0)) {
        return Err(SshError::new(SshErrorKind::AbsolutePathRequired));
    }

    Ok(())
}

/// 构造系统 `ssh` 非交互连接参数，显式禁止代理转发、端口转发与连接复用控制套接字。
pub fn build_ssh_options(config: &SshConfig) -> Vec<String> {
    let mut options = vec![
        "-T".to_owned(),
        "-a".to_owned(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ForwardAgent=no".to_owned(),
        "-o".to_owned(),
        "StrictHostKeyChecking=yes".to_owned(),
        "-o".to_owned(),
        "ConnectTimeout=8".to_owned(),
        "-o".to_owned(),
        "ConnectionAttempts=1".to_owned(),
        "-o".to_owned(),
        "ServerAliveInterval=5".to_owned(),
        "-o".to_owned(),
        "ServerAliveCountMax=2".to_owned(),
        "-o".to_owned(),
        "Compression=no".to_owned(),
        "-o".to_owned(),
        "ClearAllForwardings=yes".to_owned(),
    ];

    if let Some(config_file) = &config.config_file {
        options.push("-F".to_owned());
        options.push(config_file.clone());
    }

    if let Some(known_hosts_file) = &config.known_hosts_file {
        options.push("-o".to_owned());
        options.push(format!("UserKnownHostsFile={known_hosts_file}"));
        options.push("-o".to_owned());
        options.push(format!("GlobalKnownHostsFile={}", null_device_path()));
    }

    if let Some(identity_file) = &config.identity_file {
        options.push("-o".to_owned());
        options.push("IdentitiesOnly=yes".to_owned());
        options.push("-o".to_owned());
        options.push("IdentityAgent=none".to_owned());
        options.push("-i".to_owned());
        options.push(identity_file.clone());
    }

    options
}

/// 将单个参数按 POSIX shell 单引号安全转义。
pub fn posix_shell_quote(arg: &str) -> String {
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

/// 构造远端 `/usr/bin/env` 环境清洗与注入前缀，固定英文 locale 并禁用终端交互提示。
pub fn build_remote_environment_prefix(remote_env: &[(String, String)]) -> Vec<String> {
    let removed_count = COMMON_REMOVED_GIT_ENV_VARS.len() + REMOTE_ONLY_REMOVED_GIT_ENV_VARS.len();

    let mut prefix =
        Vec::with_capacity(1 + removed_count * 2 + remote_env.len() + FIXED_GIT_ENV_VARS.len());
    prefix.push("/usr/bin/env".to_owned());

    for var in COMMON_REMOVED_GIT_ENV_VARS
        .iter()
        .chain(REMOTE_ONLY_REMOVED_GIT_ENV_VARS.iter())
    {
        prefix.push("-u".to_owned());
        prefix.push((*var).to_owned());
    }

    let mut sorted_env = remote_env.to_vec();
    sorted_env.sort_by(|left, right| left.0.cmp(&right.0));

    for (key, value) in sorted_env {
        prefix.push(format!("{key}={value}"));
    }

    for (key, value) in FIXED_GIT_ENV_VARS {
        prefix.push(format!("{key}={value}"));
    }

    prefix
}

/// 将环境清洗前缀与远端命令拼接并逐参数 POSIX 转义，生成交给 `ssh` 执行的单条命令行。
pub fn build_remote_shell_command(config: &SshConfig, command: &[String]) -> String {
    let prefix = build_remote_environment_prefix(&config.remote_environment);

    prefix
        .iter()
        .chain(command.iter())
        .map(|arg| posix_shell_quote(arg))
        .collect::<Vec<String>>()
        .join(" ")
}

/// 为指定凭据作用域前缀列表生成 Git `-c credential.<scope>.*` 配置选项，自动过滤含 `=` 或换行符的前缀。
pub fn build_credential_scope_options(callback_quoted: &str, scopes: &[String]) -> Vec<String> {
    let mut options = Vec::new();

    // Git 按第一个 `=` 分割配置键值，因此过滤含 `=` 或换行符的作用域前缀。
    for scope in scopes {
        if scope.contains('=') || scope.chars().any(is_newline_char) {
            continue;
        }

        options.push("-c".to_owned());
        options.push(format!("credential.{scope}.helper="));
        options.push("-c".to_owned());
        options.push(format!(
            "credential.{scope}.helper=!{callback_quoted} credential"
        ));
        options.push("-c".to_owned());
        options.push(format!("credential.{scope}.useHttpPath=true"));
    }

    options
}

/// 为远端 Git 命令生成凭据助手、askpass、编辑器与签名回调的 `-c` 配置项列表。
pub fn build_callback_options(wrapper: &str, scopes: &[String]) -> Vec<String> {
    let callback = posix_shell_quote(wrapper);
    let mut options = vec!["-c".to_owned(), "credential.helper=".to_owned()];
    options.extend(build_credential_scope_options(&callback, scopes));

    options.extend([
        "-c".to_owned(),
        format!("core.askPass={wrapper}-git-askpass"),
        "-c".to_owned(),
        format!("core.editor={callback} editor"),
        "-c".to_owned(),
        format!("sequence.editor={callback} editor"),
        "-c".to_owned(),
        format!("core.sshCommand={callback} ssh"),
        "-c".to_owned(),
        format!("gpg.program={wrapper}-gpg"),
        "-c".to_owned(),
        format!("gpg.ssh.program={wrapper}-ssh-keygen"),
    ]);

    options
}

/// 返回每条远端及本机 Git 调用都附加的全局只读保护与格式化选项。
pub fn global_git_options() -> &'static [&'static str] {
    &GLOBAL_GIT_OPTIONS
}

/// 判断字符是否属于换行或行分隔控制字符（与 Swift `Character.isNewline` 语义一致）。
fn is_newline_char(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_alias_validation_matches_swift_rules() {
        assert!(is_connectable_host_alias("my-host"));
        assert!(is_connectable_host_alias("prod.eu_1"));
        assert!(is_connectable_host_alias("host'quote"));

        assert!(!is_connectable_host_alias(""));
        assert!(!is_connectable_host_alias("-oProxyCommand=evil"));
        assert!(!is_connectable_host_alias("user@host"));
        assert!(!is_connectable_host_alias("host:22"));
        assert!(!is_connectable_host_alias("host/path"));
        assert!(!is_connectable_host_alias("host name"));
        assert!(!is_connectable_host_alias("host\nname"));
        assert!(!is_connectable_host_alias("host\0name"));
    }

    #[test]
    fn validate_location_checks_host_and_absolute_path() {
        assert_eq!(validate_location("prod", "/srv/repo", false), Ok(()));
        assert_eq!(validate_location("prod", "", true), Ok(()));
        assert_eq!(validate_location("prod", "relative", true), Ok(()));

        let bad_host = validate_location("user@prod", "/srv/repo", false).unwrap_err();
        assert_eq!(bad_host.kind, SshErrorKind::InvalidHost);

        let bad_path = validate_location("prod", "relative/repo", false).unwrap_err();
        assert_eq!(bad_path.kind, SshErrorKind::AbsolutePathRequired);

        let nul_path = validate_location("prod", "/srv/\0repo", false).unwrap_err();
        assert_eq!(nul_path.kind, SshErrorKind::AbsolutePathRequired);
    }

    #[test]
    fn ssh_options_never_enable_control_master_or_reverse_tunnel() {
        let config = SshConfig {
            config_file: Some("/tmp/ssh_config".to_owned()),
            known_hosts_file: Some("/tmp/known_hosts".to_owned()),
            identity_file: Some("/tmp/id_ed25519".to_owned()),
            ..SshConfig::default()
        };

        let options = build_ssh_options(&config);
        let joined = options.join(" ");

        assert!(!joined.contains("ControlMaster"));
        assert!(!joined.contains("ControlPath"));
        assert!(!joined.contains("ControlPersist"));
        assert!(!options.iter().any(|opt| opt == "-R"));

        assert!(options.contains(&"BatchMode=yes".to_owned()));
        assert!(options.contains(&"ForwardAgent=no".to_owned()));
        assert!(options.contains(&"ClearAllForwardings=yes".to_owned()));
        assert!(options.contains(&"-F".to_owned()));
        assert!(options.contains(&"/tmp/ssh_config".to_owned()));
        assert!(options.contains(&"UserKnownHostsFile=/tmp/known_hosts".to_owned()));
        assert!(options.contains(&format!("GlobalKnownHostsFile={}", null_device_path())));
        assert!(options.contains(&"IdentitiesOnly=yes".to_owned()));
        assert!(options.contains(&"IdentityAgent=none".to_owned()));
        assert!(options.contains(&"-i".to_owned()));
        assert!(options.contains(&"/tmp/id_ed25519".to_owned()));
    }

    #[test]
    fn remote_shell_command_cleans_env_sorts_overrides_and_quotes() {
        let config = SshConfig {
            remote_environment: vec![
                ("Z_VAR".to_owned(), "2".to_owned()),
                ("A_VAR".to_owned(), "1".to_owned()),
            ],
            ..SshConfig::default()
        };

        let prefix = build_remote_environment_prefix(&config.remote_environment);

        assert_eq!(prefix[0], "/usr/bin/env");
        assert_eq!(
            prefix.iter().filter(|item| item.as_str() == "-u").count(),
            22
        );

        let tail = &prefix[prefix.len() - 5..];
        assert_eq!(
            tail,
            &[
                "A_VAR=1",
                "Z_VAR=2",
                "LANG=en_US.UTF-8",
                "LC_ALL=en_US.UTF-8",
                "GIT_TERMINAL_PROMPT=0",
            ]
        );

        let shell_cmd =
            build_remote_shell_command(&config, &["/bin/echo".to_owned(), "it's ok".to_owned()]);
        assert!(shell_cmd.ends_with("'/bin/echo' 'it'\\''s ok'"));
    }

    #[test]
    fn callback_options_and_global_git_options_match_swift() {
        let scopes = vec![
            "https://github.com".to_owned(),
            "bad=scope".to_owned(),
            "bad\nscope".to_owned(),
        ];

        let opts = build_callback_options("/home/u/.spooky/bin/w'1", &scopes);

        assert_eq!(
            opts,
            vec![
                "-c",
                "credential.helper=",
                "-c",
                "credential.https://github.com.helper=",
                "-c",
                "credential.https://github.com.helper=!'/home/u/.spooky/bin/w'\\''1' credential",
                "-c",
                "credential.https://github.com.useHttpPath=true",
                "-c",
                "core.askPass=/home/u/.spooky/bin/w'1-git-askpass",
                "-c",
                "core.editor='/home/u/.spooky/bin/w'\\''1' editor",
                "-c",
                "sequence.editor='/home/u/.spooky/bin/w'\\''1' editor",
                "-c",
                "core.sshCommand='/home/u/.spooky/bin/w'\\''1' ssh",
                "-c",
                "gpg.program=/home/u/.spooky/bin/w'1-gpg",
                "-c",
                "gpg.ssh.program=/home/u/.spooky/bin/w'1-ssh-keygen",
            ]
        );

        assert_eq!(
            global_git_options(),
            &[
                "--no-pager",
                "--no-optional-locks",
                "-c",
                "color.ui=never",
                "-c",
                "core.quotepath=off",
                "-c",
                "lfs.forceprogress=true",
            ]
        );
    }

    #[test]
    fn default_ssh_executable_is_non_empty() {
        assert!(!default_ssh_executable().is_empty());
    }
}
