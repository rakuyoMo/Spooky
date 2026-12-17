//! 本机全局 Git 配置的解析、路径定位与异步读写。

use std::path::Path;

use crate::git::{GitExecutionOptions, GitRunner};
use crate::runtime::CancelToken;

use super::records::{config_non_empty, parse_config_boolean, parse_config_records_matching};
use super::{ConfigurationError, SigningFormat};

/// 读取本机全局 Git 配置时传入 `--get-regexp` 的键名正则（匹配 Git 规范化后的小写键）。
pub const GLOBAL_CONFIG_PATTERN: &str = "^(user\\.(name|email|signingkey)|commit\\.gpgsign|gpg\\.(format|program)|gpg\\.ssh\\.(program|allowedsignersfile))$";

/// 本机全局 Git 配置中设置页读写的提交人身份与签名配置快照。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GlobalGitConfiguration {
    /// `user.name`；未配置时为 `None`。
    pub user_name: Option<String>,

    /// `user.email`；未配置时为 `None`。
    pub user_email: Option<String>,

    /// `user.signingkey`；未配置时为 `None`。
    pub signing_key: Option<String>,

    /// `gpg.format`；未配置或未知格式时为 `None`。
    pub signing_format: Option<SigningFormat>,

    /// `commit.gpgsign`。
    pub signs_commits: bool,

    /// `gpg.program`；未配置时 Git 在 `PATH` 中查找 gpg。
    pub gpg_program: Option<String>,

    /// `gpg.ssh.program`；未配置时 Git 使用 ssh-keygen。
    pub ssh_program: Option<String>,

    /// `gpg.ssh.allowedsignersfile`。
    pub allowed_signers_file: Option<String>,
}

/// 解析 `config --global --includes -z --get-regexp` 的标准输出；同键出现多次时以最后一个为准。
pub fn parse_global_git_configuration(
    data: &[u8],
) -> Result<GlobalGitConfiguration, ConfigurationError> {
    let values = parse_config_records_matching(data, is_global_config_key, "global config")?;

    let signing_format = values
        .get("gpg.format")
        .and_then(|value| value.as_deref())
        .and_then(SigningFormat::parse);

    let signs_commits = values
        .get("commit.gpgsign")
        .map(|value| parse_config_boolean(value.as_deref()))
        .unwrap_or(false);

    Ok(GlobalGitConfiguration {
        user_name: config_non_empty(values.get("user.name")),
        user_email: config_non_empty(values.get("user.email")),
        signing_key: config_non_empty(values.get("user.signingkey")),
        signing_format,
        signs_commits,
        gpg_program: config_non_empty(values.get("gpg.program")),
        ssh_program: config_non_empty(values.get("gpg.ssh.program")),
        allowed_signers_file: config_non_empty(values.get("gpg.ssh.allowedsignersfile")),
    })
}

/// 计算全局 Git 配置文件路径，与 Git 写入 `--global` 时的选择顺序一致。
///
/// `GIT_CONFIG_GLOBAL` 非空时优先返回；否则仅当 `~/.gitconfig` 不存在且 XDG `git/config` 存在时返回 XDG 路径，其余返回 `~/.gitconfig`。
pub fn global_config_file_path<F>(
    environment: &[(String, String)],
    default_home: &str,
    file_exists: F,
) -> String
where
    F: Fn(&str) -> bool,
{
    if let Some(explicit) = lookup_non_empty_env(environment, "GIT_CONFIG_GLOBAL") {
        return explicit.to_owned();
    }

    let home = resolve_home_directory(environment, default_home);
    let legacy = Path::new(home)
        .join(".gitconfig")
        .to_string_lossy()
        .into_owned();

    let xdg_dir = lookup_non_empty_env(environment, "XDG_CONFIG_HOME")
        .map(str::to_owned)
        .unwrap_or_else(|| {
            Path::new(home)
                .join(".config")
                .to_string_lossy()
                .into_owned()
        });

    let xdg = Path::new(&xdg_dir)
        .join("git")
        .join("config")
        .to_string_lossy()
        .into_owned();

    if !file_exists(&legacy) && file_exists(&xdg) {
        xdg
    } else {
        legacy
    }
}

/// 读取当前全局 Git 配置；文件或查询键不存在时返回全默认未配置快照。
pub async fn read_global_git_configuration(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<GlobalGitConfiguration, ConfigurationError> {
    let args = vec![
        "config".to_owned(),
        "--global".to_owned(),
        "--includes".to_owned(),
        "-z".to_owned(),
        "--get-regexp".to_owned(),
        GLOBAL_CONFIG_PATTERN.to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner.execute(&args, None, &options, None, cancel).await?;

    parse_global_git_configuration(&result.stdout)
}

/// 在同一写事务锁中依次写入或清除一组全局 Git 配置项；值为 `None` 时清除全部同名键（不存在不算失败）。
pub async fn set_global_git_configuration(
    runner: &GitRunner,
    entries: &[(String, Option<String>)],
    cancel: CancelToken,
) -> Result<(), ConfigurationError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            for (key, value) in entries {
                if let Some(val) = value {
                    let args = vec![
                        "config".to_owned(),
                        "--global".to_owned(),
                        "--replace-all".to_owned(),
                        "--".to_owned(),
                        key.clone(),
                        val.clone(),
                    ];

                    scoped.run(&args, None, cancel.clone()).await?;
                } else {
                    let args = vec![
                        "config".to_owned(),
                        "--global".to_owned(),
                        "--unset-all".to_owned(),
                        "--".to_owned(),
                        key.clone(),
                    ];

                    // 键本来就不存在时 `git config --unset-all` 以退出码 5 退出。
                    let options = GitExecutionOptions {
                        accepted_exit_codes: vec![0, 5],
                        ..GitExecutionOptions::default()
                    };

                    scoped
                        .execute(&args, None, &options, None, cancel.clone())
                        .await?;
                }
            }

            Ok(())
        })
        .await?;

    Ok(())
}

/// 精确校验是否属于 `GLOBAL_CONFIG_PATTERN` 覆盖的 8 个全局配置键。
fn is_global_config_key(key: &str) -> bool {
    matches!(
        key,
        "user.name"
            | "user.email"
            | "user.signingkey"
            | "commit.gpgsign"
            | "gpg.format"
            | "gpg.program"
            | "gpg.ssh.program"
            | "gpg.ssh.allowedsignersfile"
    )
}

/// 从环境切片中查找最后一个匹配键名的非空值（Windows 忽略键名大小写）。
fn lookup_non_empty_env<'a>(environment: &'a [(String, String)], name: &str) -> Option<&'a str> {
    environment
        .iter()
        .rev()
        .find(|(key, _)| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case(name)
            } else {
                key == name
            }
        })
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
}

/// 解析用户主目录：优先 `HOME`，Windows 回退 `USERPROFILE`，否则使用调用方传入的默认路径。
fn resolve_home_directory<'a>(
    environment: &'a [(String, String)],
    default_home: &'a str,
) -> &'a str {
    if let Some(home) = lookup_non_empty_env(environment, "HOME") {
        return home;
    }

    #[cfg(windows)]
    if let Some(profile) = lookup_non_empty_env(environment, "USERPROFILE") {
        return profile;
    }

    default_home
}
