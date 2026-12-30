//! Git 配置记录解析、全局用户配置读写与仓库本地规则设置的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use spooky_core::configuration::{
    ConfigEntry, ConfigurationError, GlobalGitConfiguration, RepositorySettings, RuleFile,
    SigningFormat, global_config_file_path, parse_config_boolean, parse_config_entries,
    parse_config_records_raw, parse_global_git_configuration, parse_lfs_patterns,
    parse_rule_patterns, read_global_git_configuration, read_repository_settings,
    set_global_git_configuration, set_local_config, set_local_configs,
};
use spooky_core::files::RepositoryFileError;
use spooky_core::git::{GitExecutionError, GitRunner};

use crate::git::{FfiGitCommandResult, FfiGitErrorKind, FfiGitRunner, format_git_error};
use crate::runtime::FfiCancelToken;
use crate::ssh::{FfiKeyValue, FfiRemoteCommandResult, FfiSshErrorKind, format_ssh_error};

/// Git 配置中的单条记录 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiConfigEntry {
    /// Git 输出的小写规范化完整键名，例如 `remote.origin.url`。
    pub key: String,

    /// 配置值；配置文件中仅声明键名而未赋等号值时为 `None`。
    pub value: Option<String>,
}

impl From<ConfigEntry> for FfiConfigEntry {
    fn from(entry: ConfigEntry) -> Self {
        Self {
            key: entry.key,
            value: entry.value,
        }
    }
}

/// 提交签名格式（对应 `gpg.format`）的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSigningFormat {
    /// OpenPGP 签名（Git 默认格式）。
    OpenPgp,

    /// gpgsm 的 X.509 证书签名。
    X509,

    /// ssh-keygen 签名。
    Ssh,
}

impl From<SigningFormat> for FfiSigningFormat {
    fn from(format: SigningFormat) -> Self {
        match format {
            SigningFormat::OpenPgp => Self::OpenPgp,
            SigningFormat::X509 => Self::X509,
            SigningFormat::Ssh => Self::Ssh,
        }
    }
}

impl From<FfiSigningFormat> for SigningFormat {
    fn from(format: FfiSigningFormat) -> Self {
        match format {
            FfiSigningFormat::OpenPgp => Self::OpenPgp,
            FfiSigningFormat::X509 => Self::X509,
            FfiSigningFormat::Ssh => Self::Ssh,
        }
    }
}

/// 本机全局 Git 配置中提交人身份与签名设置快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiGlobalGitConfiguration {
    /// `user.name`；未配置时为 `None`。
    pub user_name: Option<String>,

    /// `user.email`；未配置时为 `None`。
    pub user_email: Option<String>,

    /// `user.signingkey`；未配置时为 `None`。
    pub signing_key: Option<String>,

    /// `gpg.format`；未配置或未知格式时为 `None`。
    pub signing_format: Option<FfiSigningFormat>,

    /// `commit.gpgsign`。
    pub signs_commits: bool,

    /// `gpg.program`；未配置时 Git 在 `PATH` 中查找 gpg。
    pub gpg_program: Option<String>,

    /// `gpg.openpgp.program`；未配置时为 `None`。
    pub gpg_openpgp_program: Option<String>,

    /// 生效的 OpenPGP 签名程序：按配置出现顺序取 `gpg.program` 与 `gpg.openpgp.program` 末项覆盖值，空值或纯空白清除生效值。
    pub effective_gpg_program: Option<String>,

    /// `gpg.ssh.program`；未配置时 Git 使用 ssh-keygen。
    pub ssh_program: Option<String>,

    /// `gpg.ssh.allowedsignersfile`。
    pub allowed_signers_file: Option<String>,
}

impl From<GlobalGitConfiguration> for FfiGlobalGitConfiguration {
    fn from(config: GlobalGitConfiguration) -> Self {
        Self {
            user_name: config.user_name,
            user_email: config.user_email,
            signing_key: config.signing_key,
            signing_format: config.signing_format.map(Into::into),
            signs_commits: config.signs_commits,
            gpg_program: config.gpg_program,
            gpg_openpgp_program: config.gpg_openpgp_program,
            effective_gpg_program: config.effective_gpg_program,
            ssh_program: config.ssh_program,
            allowed_signers_file: config.allowed_signers_file,
        }
    }
}

/// 规则文件（如 `.gitignore`、`info/exclude`、`.gitattributes`）快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRuleFile {
    /// 文件在工作区所在机器上的绝对路径；文件不存在时仍给出预设位置。
    pub path: String,

    /// 文件是否实际存在。
    pub exists: bool,

    /// 按文件出现顺序排列的规则列表。
    pub patterns: Vec<String>,
}

impl From<RuleFile> for FfiRuleFile {
    fn from(rule_file: RuleFile) -> Self {
        Self {
            path: rule_file.path,
            exists: rule_file.exists,
            patterns: rule_file.patterns,
        }
    }
}

/// 仓库设置页读取的本地覆盖配置与忽略、排除、LFS 规则快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRepositorySettings {
    /// 本仓库是否签名提交；未在本地配置覆盖时为 `None`。
    pub signs_commits: Option<bool>,

    /// 本仓库覆盖的签名密钥。
    pub signing_key: Option<String>,

    /// 本仓库覆盖的 SSH allowed signers 文件路径。
    pub allowed_signers_file: Option<String>,

    /// 仓库根目录 `.gitignore` 规则文件。
    pub ignore: FfiRuleFile,

    /// Git 目录下 `info/exclude` 规则文件。
    pub exclude: FfiRuleFile,

    /// 仓库根目录 `.gitattributes` 中配置了 `filter=lfs` 的路径模式。
    pub lfs: FfiRuleFile,
}

impl From<RepositorySettings> for FfiRepositorySettings {
    fn from(settings: RepositorySettings) -> Self {
        Self {
            signs_commits: settings.signs_commits,
            signing_key: settings.signing_key,
            allowed_signers_file: settings.allowed_signers_file,
            ignore: settings.ignore.into(),
            exclude: settings.exclude.into(),
            lfs: settings.lfs.into(),
        }
    }
}

/// 宿主侧提供的文件存在性探测回调接口，便于确定全局配置文件路径。
#[uniffi::export(callback_interface)]
pub trait FfiPathExistsProbe: Send + Sync {
    /// 判断指定路径上的文件是否存在。
    fn file_exists(&self, path: String) -> bool;
}

/// 配置读取、解析与写入失败的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiConfigurationError {
    /// Git 输出格式不符合预期（例如输出被截断、包含非查询键或非法路径）。
    MalformedOutput {
        /// 出错的读取上下文名称。
        context: String,
    },

    /// 底层 Git 命令执行失败。
    Git {
        /// 本次调用已取得的结果。
        result: FfiGitCommandResult,

        /// 分类后的错误类别。
        kind: FfiGitErrorKind,

        /// 进程基础设施诊断文本。
        diagnostic: Option<String>,
    },

    /// 底层 SSH 传输通道错误。
    Ssh {
        /// 错误分类。
        kind: FfiSshErrorKind,

        /// 关联的命令执行结果（若有）。
        result: Option<FfiRemoteCommandResult>,

        /// 不含敏感路径或输出的基础设施诊断信息。
        diagnostic: Option<String>,
    },

    /// 规则文件体积超出最大读取字节上限。
    FileTooLarge,

    /// 规则文件路径包含不受支持的换行或空字符。
    FileUnsupportedPath,

    /// 文件操作时目标路径已经存在。
    FileDestinationExists,

    /// 规则或目标文件不存在。
    FileNotFound {
        /// 不存在的路径。
        path: String,
    },

    /// 规则文件读取过程中发生文件系统 I/O 错误。
    FileIo {
        /// 底层系统错误说明。
        message: String,

        /// 出错时关联的路径（若有）。
        path: Option<String>,
    },
}

impl fmt::Display for FfiConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedOutput { context } => {
                write!(formatter, "malformed output while reading {context}")
            }

            Self::Git {
                result,
                kind,
                diagnostic,
            } => format_git_error(formatter, result, *kind, diagnostic.as_deref()),

            Self::Ssh {
                kind, diagnostic, ..
            } => format_ssh_error(formatter, *kind, diagnostic.as_deref()),

            Self::FileTooLarge => formatter.write_str("file exceeds maximum read size"),
            Self::FileUnsupportedPath => formatter.write_str("unsupported file path"),
            Self::FileDestinationExists => formatter.write_str("destination path already exists"),
            Self::FileNotFound { path } => write!(formatter, "file not found: {path}"),

            Self::FileIo {
                message,
                path: Some(path),
            } => write!(formatter, "file I/O error at {path}: {message}"),

            Self::FileIo {
                message,
                path: None,
            } => write!(formatter, "file I/O error: {message}"),
        }
    }
}

impl std::error::Error for FfiConfigurationError {}

impl From<ConfigurationError> for FfiConfigurationError {
    fn from(error: ConfigurationError) -> Self {
        match error {
            ConfigurationError::MalformedOutput { context } => Self::MalformedOutput { context },

            ConfigurationError::Execution(exec_err) => Self::from_execution_error(exec_err),

            ConfigurationError::File(file_err) => Self::from_file_error(file_err),
        }
    }
}

impl FfiConfigurationError {
    /// 将核心 Git/SSH 执行错误展开为扁平的 `Git` 或 `Ssh` 变体。
    fn from_execution_error(error: GitExecutionError) -> Self {
        match error {
            GitExecutionError::Git(err) => Self::Git {
                result: err.result.into(),
                kind: err.kind.into(),
                diagnostic: err.diagnostic,
            },

            GitExecutionError::Ssh(err) => Self::Ssh {
                kind: err.kind.into(),
                result: err.result.map(Into::into),
                diagnostic: err.diagnostic,
            },
        }
    }

    /// 将仓库文件访问错误展开为扁平的文件或执行错误变体。
    fn from_file_error(error: RepositoryFileError) -> Self {
        match error {
            RepositoryFileError::TooLarge => Self::FileTooLarge,
            RepositoryFileError::UnsupportedPath => Self::FileUnsupportedPath,
            RepositoryFileError::DestinationExists => Self::FileDestinationExists,
            RepositoryFileError::NotFound { path } => Self::FileNotFound { path },
            RepositoryFileError::Io { message, path } => Self::FileIo { message, path },

            RepositoryFileError::TrashUnavailable
            | RepositoryFileError::TrashedItemsUnavailable => Self::FileIo {
                message: error.to_string(),
                path: None,
            },

            RepositoryFileError::Execution(exec_err) => Self::from_execution_error(exec_err),
        }
    }
}

/// 解析 `config -z --get-regexp` 的输出，保留输出顺序与重复的键。
#[uniffi::export]
pub fn config_parse_entries(data: Vec<u8>) -> Vec<FfiConfigEntry> {
    parse_config_entries(&data)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 严格解析以 NUL 结尾的 `config -z` 记录序列；输出被截断时返回 `MalformedOutput`。
#[uniffi::export]
pub fn config_parse_records_raw(
    data: Vec<u8>,
    context: String,
) -> Result<Vec<FfiConfigEntry>, FfiConfigurationError> {
    parse_config_records_raw(&data, &context)
        .map(|entries| entries.into_iter().map(Into::into).collect())
        .map_err(Into::into)
}

/// 按 Git 布尔配置语义解析值；无值键（`None`）视为 `true`。
#[uniffi::export]
pub fn config_parse_boolean(value: Option<String>) -> bool {
    parse_config_boolean(value.as_deref())
}

/// 解析 `config --global --includes -z --get-regexp` 的标准输出为全局配置快照。
#[uniffi::export]
pub fn config_parse_global_configuration(
    data: Vec<u8>,
) -> Result<FfiGlobalGitConfiguration, FfiConfigurationError> {
    parse_global_git_configuration(&data)
        .map(Into::into)
        .map_err(Into::into)
}

/// 计算全局 Git 配置文件路径；未传入探针时直接检查本机文件系统。
#[uniffi::export]
pub fn config_global_file_path(
    environment: Vec<FfiKeyValue>,
    default_home: String,
    probe: Option<Box<dyn FfiPathExistsProbe>>,
) -> String {
    let pairs: Vec<(String, String)> = environment.into_iter().map(Into::into).collect();

    match probe {
        Some(custom_probe) => global_config_file_path(&pairs, &default_home, |path| {
            custom_probe.file_exists(path.to_owned())
        }),

        None => global_config_file_path(&pairs, &default_home, |path| Path::new(path).exists()),
    }
}

/// 解析 `.gitignore` 或 `info/exclude` 规则文件内容，裁去空白并过滤空行与注释行。
#[uniffi::export]
pub fn config_parse_rule_patterns(data: Option<Vec<u8>>) -> Vec<String> {
    parse_rule_patterns(data.as_deref())
}

/// 提取 `.gitattributes` 中配置了 `filter=lfs` 属性的路径模式。
#[uniffi::export]
pub fn config_parse_lfs_patterns(data: Option<Vec<u8>>) -> Vec<String> {
    parse_lfs_patterns(data.as_deref())
}

/// 异步读取当前全局 Git 配置；文件或查询键不存在时返回默认未配置快照。
#[uniffi::export]
pub async fn config_read_global(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiGlobalGitConfiguration, FfiConfigurationError> {
    let cancel = cancel_token.inner();

    run_config_task(runner.inner().clone(), move |core_runner| async move {
        read_global_git_configuration(&core_runner, cancel)
            .await
            .map(Into::into)
    })
    .await
}

/// 在同一写事务锁中依次写入或清除一组全局 Git 配置项。
#[uniffi::export]
pub async fn config_set_global(
    runner: Arc<FfiGitRunner>,
    entries: Vec<FfiConfigEntry>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiConfigurationError> {
    let pairs: Vec<(String, Option<String>)> = entries
        .into_iter()
        .map(|entry| (entry.key, entry.value))
        .collect();
    let cancel = cancel_token.inner();

    run_config_task(runner.inner().clone(), move |core_runner| async move {
        set_global_git_configuration(&core_runner, &pairs, cancel).await
    })
    .await
}

/// 并发读取仓库本地配置、`info/exclude` 路径与三份规则文件并组装 `FfiRepositorySettings`。
#[uniffi::export]
pub async fn config_read_repository_settings(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiRepositorySettings, FfiConfigurationError> {
    let cancel = cancel_token.inner();

    run_config_task(runner.inner().clone(), move |core_runner| async move {
        read_repository_settings(&core_runner, cancel)
            .await
            .map(Into::into)
    })
    .await
}

/// 写入或删除仓库本地配置中的单个键；删除不存在的键同样视为成功。
#[uniffi::export]
pub async fn config_set_local(
    runner: Arc<FfiGitRunner>,
    key: String,
    value: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiConfigurationError> {
    let cancel = cancel_token.inner();

    run_config_task(runner.inner().clone(), move |core_runner| async move {
        set_local_config(&core_runner, &key, value.as_deref(), cancel).await
    })
    .await
}

/// 在同一写事务中批量写入或删除仓库本地配置项；中途失败时自动回滚先前改写的键。
#[uniffi::export]
pub async fn config_set_local_entries(
    runner: Arc<FfiGitRunner>,
    entries: Vec<FfiConfigEntry>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiConfigurationError> {
    let pairs: Vec<(String, Option<String>)> = entries
        .into_iter()
        .map(|entry| (entry.key, entry.value))
        .collect();
    let cancel = cancel_token.inner();

    run_config_task(runner.inner().clone(), move |core_runner| async move {
        set_local_configs(&core_runner, &pairs, cancel).await
    })
    .await
}

/// 在共享 Tokio 运行时上执行配置读写任务并统一映射调度异常。
async fn run_config_task<T, F, Fut>(
    runner: GitRunner,
    action: F,
) -> Result<T, FfiConfigurationError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ConfigurationError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await.map_err(Into::into) })
        .await
        .unwrap_or_else(|error| {
            Err(FfiConfigurationError::FileIo {
                message: format!("configuration task failed: {error}"),
                path: None,
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spooky_core::git::{GitCommandResult, GitError, GitErrorKind};
    use spooky_core::process::ProcessTerminationStatus;
    use spooky_core::ssh::{SshError, SshErrorKind};

    struct StaticProbe {
        existing: Vec<String>,
    }

    impl FfiPathExistsProbe for StaticProbe {
        fn file_exists(&self, path: String) -> bool {
            self.existing.iter().any(|candidate| candidate == &path)
        }
    }

    #[test]
    fn config_error_conversions_flatten_all_variants() {
        let cases = [
            (
                ConfigurationError::MalformedOutput {
                    context: "global config".to_owned(),
                },
                FfiConfigurationError::MalformedOutput {
                    context: "global config".to_owned(),
                },
                "malformed output while reading global config",
            ),
            (
                ConfigurationError::File(RepositoryFileError::TooLarge),
                FfiConfigurationError::FileTooLarge,
                "file exceeds maximum read size",
            ),
            (
                ConfigurationError::File(RepositoryFileError::UnsupportedPath),
                FfiConfigurationError::FileUnsupportedPath,
                "unsupported file path",
            ),
            (
                ConfigurationError::File(RepositoryFileError::DestinationExists),
                FfiConfigurationError::FileDestinationExists,
                "destination path already exists",
            ),
            (
                ConfigurationError::File(RepositoryFileError::NotFound {
                    path: "/repo/.gitignore".to_owned(),
                }),
                FfiConfigurationError::FileNotFound {
                    path: "/repo/.gitignore".to_owned(),
                },
                "file not found: /repo/.gitignore",
            ),
            (
                ConfigurationError::File(RepositoryFileError::Io {
                    message: "denied".to_owned(),
                    path: Some("/repo/.gitattributes".to_owned()),
                }),
                FfiConfigurationError::FileIo {
                    message: "denied".to_owned(),
                    path: Some("/repo/.gitattributes".to_owned()),
                },
                "file I/O error at /repo/.gitattributes: denied",
            ),
        ];

        for (core_err, expected_ffi, expected_msg) in cases {
            let converted = FfiConfigurationError::from(core_err);
            assert_eq!(converted, expected_ffi);
            assert_eq!(converted.to_string(), expected_msg);
        }

        let git_err = ConfigurationError::Execution(GitExecutionError::Git(GitError {
            result: GitCommandResult::new(
                vec!["config".to_owned()],
                Vec::new(),
                Vec::new(),
                Some(ProcessTerminationStatus::Exited(2)),
                false,
            ),
            kind: GitErrorKind::CommandFailed,
            diagnostic: None,
        }));
        assert_eq!(
            FfiConfigurationError::from(git_err.clone()).to_string(),
            git_err.to_string()
        );

        let ssh_err =
            ConfigurationError::File(RepositoryFileError::Execution(GitExecutionError::Ssh(
                SshError::with_diagnostic(SshErrorKind::Unavailable, "disconnected"),
            )));
        assert_eq!(
            FfiConfigurationError::from(ssh_err.clone()).to_string(),
            ssh_err.to_string()
        );
    }

    #[test]
    fn config_parsers_and_path_probe_preserve_core_behavior() {
        let raw = b"user.name\nAda\0commit.gpgsign\0gpg.format\nssh\0".to_vec();
        let entries = config_parse_entries(raw.clone());
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].value, None);

        let strict = config_parse_records_raw(raw.clone(), "test".to_owned()).expect("valid raw");
        assert_eq!(strict, entries);

        assert!(matches!(
            config_parse_records_raw(b"user.name\nAda".to_vec(), "truncated".to_owned()),
            Err(FfiConfigurationError::MalformedOutput { context }) if context == "truncated"
        ));

        assert!(config_parse_boolean(None));
        assert!(config_parse_boolean(Some("yes".to_owned())));
        assert!(!config_parse_boolean(Some("off".to_owned())));

        let global = config_parse_global_configuration(raw).expect("parse global");
        assert_eq!(global.user_name.as_deref(), Some("Ada"));
        assert_eq!(global.signing_format, Some(FfiSigningFormat::Ssh));
        assert!(global.signs_commits);

        let xdg_path = config_global_file_path(
            vec![FfiKeyValue {
                key: "HOME".to_owned(),
                value: "/Users/ada".to_owned(),
            }],
            "/Users/default".to_owned(),
            Some(Box::new(StaticProbe {
                existing: vec!["/Users/ada/.config/git/config".to_owned()],
            })),
        );
        assert_eq!(
            Path::new(&xdg_path),
            Path::new("/Users/ada/.config/git/config")
        );

        let rules = config_parse_rule_patterns(Some(b"# comment\n *.log \n\nbuild/\n".to_vec()));
        assert_eq!(rules, vec!["*.log", "build/"]);

        let lfs = config_parse_lfs_patterns(Some(
            b"*.psd filter=lfs diff=lfs merge=lfs -text\n*.txt text\n".to_vec(),
        ));
        assert_eq!(lfs, vec!["*.psd"]);
    }
}
