//! Git 配置记录解析、全局用户配置读写与仓库本地签名及规则文件设置服务。

#![allow(clippy::result_large_err)]

use std::fmt;

use crate::files::RepositoryFileError;
use crate::git::GitExecutionError;

pub(crate) mod batch;
pub mod global;
pub mod records;
pub mod repository_settings;

#[cfg(test)]
mod tests;

pub use global::{
    GLOBAL_CONFIG_PATTERN, GlobalGitConfiguration, global_config_file_path,
    parse_global_git_configuration, read_global_git_configuration, set_global_git_configuration,
};
pub use records::{
    config_non_empty, config_trimmed_non_empty, parse_config_boolean, parse_config_entries,
    parse_config_records_matching, parse_config_records_raw,
};
pub use repository_settings::{
    REPOSITORY_SETTINGS_PATTERN, RepositorySettings, RuleFile, parse_lfs_patterns,
    parse_repository_settings_config, parse_rule_patterns, read_repository_settings,
    set_local_config, set_local_configs,
};

/// 配置读取、解析与写入服务的统一错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigurationError {
    /// Git 输出格式不符合预期（例如输出被截断、包含非查询键或非法路径）。
    MalformedOutput {
        /// 出错的读取上下文名称。
        context: String,
    },

    /// 底层 Git 命令执行或 SSH 传输错误。
    Execution(GitExecutionError),

    /// 读取规则文件时发生的文件系统错误。
    File(RepositoryFileError),
}

impl fmt::Display for ConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedOutput { context } => {
                write!(formatter, "malformed output while reading {context}")
            }

            Self::Execution(err) => err.fmt(formatter),
            Self::File(err) => err.fmt(formatter),
        }
    }
}

impl std::error::Error for ConfigurationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::MalformedOutput { .. } => None,
            Self::Execution(err) => Some(err),
            Self::File(err) => Some(err),
        }
    }
}

impl From<GitExecutionError> for ConfigurationError {
    fn from(error: GitExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl From<RepositoryFileError> for ConfigurationError {
    fn from(error: RepositoryFileError) -> Self {
        Self::File(error)
    }
}

/// Git 配置中的单条记录，保留原始输出顺序与无值布尔键语义。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigEntry {
    /// Git 输出的小写规范化完整键名，例如 `remote.origin.url`。
    pub key: String,

    /// 配置值；配置文件中仅声明键名而未赋等号值时为 `None`。
    pub value: Option<String>,
}

/// 提交签名的格式，对应 Git 配置 `gpg.format`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SigningFormat {
    /// OpenPGP 签名（Git 默认格式）。
    OpenPgp,

    /// gpgsm 的 X.509 证书签名。
    X509,

    /// ssh-keygen 签名。
    Ssh,
}

impl SigningFormat {
    /// 解析 Git 输出的 `gpg.format` 原始字符串；未知格式返回 `None`。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "openpgp" => Some(Self::OpenPgp),
            "x509" => Some(Self::X509),
            "ssh" => Some(Self::Ssh),
            _ => None,
        }
    }

    /// 返回与 Swift `SigningFormat.rawValue` 完全一致的小写格式标识。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenPgp => "openpgp",
            Self::X509 => "x509",
            Self::Ssh => "ssh",
        }
    }

    /// 按密钥写法推断格式：SSH 字面公钥或密钥路径视为 `Ssh`，其余视为 `OpenPgp`。
    pub fn infer_from_key(key: &str) -> Self {
        let is_ssh_literal = ["key::", "ssh-", "sk-ssh-", "ecdsa-sha2-", "sk-ecdsa-sha2-"]
            .iter()
            .any(|prefix| key.starts_with(prefix));

        if is_ssh_literal || key.contains('/') || key.starts_with('~') || key.ends_with(".pub") {
            Self::Ssh
        } else {
            Self::OpenPgp
        }
    }
}
