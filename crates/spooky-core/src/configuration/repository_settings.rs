//! 仓库本地签名配置以及 `.gitignore`、`info/exclude`、`.gitattributes`（LFS）规则文件读取服务。

use std::collections::HashMap;
use std::path::Path;

use crate::files::RepositoryFiles;
use crate::git::{GitExecutionOptions, GitLocation, GitRunner};
use crate::runtime::CancelToken;

use super::ConfigurationError;
use super::records::{config_non_empty, parse_config_boolean, parse_config_records_matching};

/// 读取仓库本地设置时传入 `--get-regexp` 的键名正则（匹配 Git 规范化后的小写键）。
pub const REPOSITORY_SETTINGS_PATTERN: &str =
    "^(commit\\.gpgsign|user\\.signingkey|gpg\\.ssh\\.allowedsignersfile)$";

/// 一份规则文件：仓库所在机器上的绝对路径、文件是否存在，以及去掉空行与注释后的规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleFile {
    /// 文件在工作区所在机器上的绝对路径；文件不存在时仍给出预设位置。
    pub path: String,

    /// 文件是否实际存在。
    pub exists: bool,

    /// 按文件出现顺序排列的规则列表。
    pub patterns: Vec<String>,
}

/// 仓库设置页读取的本地覆盖配置与忽略、排除、LFS 规则快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositorySettings {
    /// 本仓库是否签名提交；未在本地配置覆盖时为 `None`（沿用全局）。
    pub signs_commits: Option<bool>,

    /// 本仓库覆盖的签名密钥。
    pub signing_key: Option<String>,

    /// 本仓库覆盖的 SSH allowed signers 文件路径。
    pub allowed_signers_file: Option<String>,

    /// 仓库根目录 `.gitignore` 规则文件。
    pub ignore: RuleFile,

    /// Git 目录下 `info/exclude` 规则文件。
    pub exclude: RuleFile,

    /// 仓库根目录 `.gitattributes` 中配置了 `filter=lfs` 的路径模式。
    pub lfs: RuleFile,
}

/// 解析 `config -z --local --get-regexp` 的仓库配置输出。
pub fn parse_repository_settings_config(
    data: &[u8],
) -> Result<HashMap<String, Option<String>>, ConfigurationError> {
    parse_config_records_matching(data, is_repository_settings_key, "repository config")
}

/// 解析规则文件内容：兼容 `\r\n`、`\n`、`\r` 换行，裁去首尾空白并跳过空行与 `#` 注释行。
pub fn parse_rule_patterns(data: Option<&[u8]>) -> Vec<String> {
    let Some(bytes) = data else {
        return Vec::new();
    };

    String::from_utf8_lossy(bytes)
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// 提取 `.gitattributes` 中明确设置了 `filter=lfs` 属性词的路径模式，支持带引号与 `\` 转义的路径。
pub fn parse_lfs_patterns(data: Option<&[u8]>) -> Vec<String> {
    parse_rule_patterns(data)
        .into_iter()
        .filter_map(|line| {
            let (pattern, attributes) = split_attribute_pattern(&line);

            attributes
                .split_whitespace()
                .any(|attr| attr == "filter=lfs")
                .then_some(pattern)
        })
        .collect()
}

/// 并发读取仓库本地配置与 `info/exclude` 绝对路径，再一次批量读取三份规则文件并组装 `RepositorySettings`。
pub async fn read_repository_settings(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<RepositorySettings, ConfigurationError> {
    let config_args = vec![
        "config".to_owned(),
        "-z".to_owned(),
        "--local".to_owned(),
        "--get-regexp".to_owned(),
        REPOSITORY_SETTINGS_PATTERN.to_owned(),
    ];

    let config_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let rev_parse_args = vec![
        "rev-parse".to_owned(),
        "--path-format=absolute".to_owned(),
        "--git-path".to_owned(),
        "info/exclude".to_owned(),
    ];

    let (config_result, located) = tokio::try_join!(
        runner.execute(&config_args, None, &config_options, None, cancel.clone()),
        runner.run(&rev_parse_args, None, cancel.clone())
    )?;

    let exclude = String::from_utf8_lossy(&located)
        .trim_end_matches(['\r', '\n'])
        .to_owned();

    let is_remote = matches!(runner.location(), GitLocation::Remote { .. });

    if !is_valid_exclude_path(&exclude, is_remote) {
        return Err(ConfigurationError::MalformedOutput {
            context: "rev-parse".to_owned(),
        });
    }

    let base = runner.location().path();
    let ignore = join_repository_root_file(base, ".gitignore", is_remote);
    let attributes = join_repository_root_file(base, ".gitattributes", is_remote);

    let targets = [ignore.clone(), exclude.clone(), attributes.clone()];
    let loaded = RepositoryFiles::new(runner.clone())
        .read(&targets, cancel)
        .await?;

    let files: HashMap<String, Vec<u8>> = loaded.into_iter().collect();
    let values = parse_repository_settings_config(&config_result.stdout)?;

    let ignore_bytes = files.get(&ignore).map(Vec::as_slice);
    let exclude_bytes = files.get(&exclude).map(Vec::as_slice);
    let attributes_bytes = files.get(&attributes).map(Vec::as_slice);

    Ok(RepositorySettings {
        signs_commits: values
            .get("commit.gpgsign")
            .map(|value| parse_config_boolean(value.as_deref())),
        signing_key: config_non_empty(values.get("user.signingkey")),
        allowed_signers_file: config_non_empty(values.get("gpg.ssh.allowedsignersfile")),
        ignore: RuleFile {
            path: ignore,
            exists: ignore_bytes.is_some(),
            patterns: parse_rule_patterns(ignore_bytes),
        },
        exclude: RuleFile {
            path: exclude,
            exists: exclude_bytes.is_some(),
            patterns: parse_rule_patterns(exclude_bytes),
        },
        lfs: RuleFile {
            path: attributes,
            exists: attributes_bytes.is_some(),
            patterns: parse_lfs_patterns(attributes_bytes),
        },
    })
}

/// 写入或删除仓库本地配置中的单个键；删除尚未设置的键不算失败（接受退出码 `[0, 5]`）。
pub async fn set_local_config(
    runner: &GitRunner,
    key: &str,
    value: Option<&str>,
    cancel: CancelToken,
) -> Result<(), ConfigurationError> {
    let Some(val) = value else {
        let args = vec![
            "config".to_owned(),
            "--local".to_owned(),
            "--unset".to_owned(),
            key.to_owned(),
        ];

        // 键尚未配置时 `git config --unset` 返回退出码 5。
        let options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 5],
            ..GitExecutionOptions::default()
        };

        runner.execute(&args, None, &options, None, cancel).await?;
        return Ok(());
    };

    let args = vec![
        "config".to_owned(),
        "--local".to_owned(),
        key.to_owned(),
        val.to_owned(),
    ];

    runner.run(&args, None, cancel).await?;
    Ok(())
}

/// 精确校验是否属于 `REPOSITORY_SETTINGS_PATTERN` 覆盖的 3 个本地配置键。
fn is_repository_settings_key(key: &str) -> bool {
    matches!(
        key,
        "commit.gpgsign" | "user.signingkey" | "gpg.ssh.allowedsignersfile"
    )
}

/// 校验 `rev-parse --path-format=absolute --git-path info/exclude` 返回路径的合法性。
fn is_valid_exclude_path(path: &str, is_remote: bool) -> bool {
    if path.is_empty() || path.contains(['\n', '\r']) {
        return false;
    }

    if is_remote {
        path.starts_with('/')
    } else {
        Path::new(path).is_absolute()
    }
}

/// 拼接仓库工作区根目录下的单层文件名（远端固定用 `/` 分隔，本机走平台路径拼接）。
fn join_repository_root_file(base: &str, filename: &str, is_remote: bool) -> String {
    if is_remote {
        if base.ends_with('/') || base.is_empty() {
            format!("{base}{filename}")
        } else {
            format!("{base}/{filename}")
        }
    } else {
        Path::new(base)
            .join(filename)
            .to_string_lossy()
            .into_owned()
    }
}

/// 拆解单行 `.gitattributes` 规则为路径模式与剩余属性部分；支持双引号包裹空格及 `\` 字符转义。
fn split_attribute_pattern(line: &str) -> (String, &str) {
    if !line.starts_with('"') {
        return match line.find(char::is_whitespace) {
            Some(idx) => (line[..idx].to_owned(), &line[idx..]),
            None => (line.to_owned(), ""),
        };
    }

    let rest = &line[1..];
    let mut pattern = String::new();
    let mut chars = rest.char_indices();

    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' {
            if let Some((_, escaped)) = chars.next() {
                pattern.push(escaped);
            } else {
                pattern.push('\\');
            }
        } else if ch == '"' {
            let after_quote = idx + ch.len_utf8();
            return (pattern, &rest[after_quote..]);
        } else {
            pattern.push(ch);
        }
    }

    (pattern, "")
}
