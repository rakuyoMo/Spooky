//! 提交写入、提交配置与钩子检查、身份配置、本机签名密钥探测及图片 Diff（含 Git LFS）数据源。

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::configuration::ConfigurationError;
use crate::configuration::records::{
    config_non_empty, parse_config_boolean, parse_config_entries, parse_config_records_matching,
};
use crate::files::{PathInspection, RepositoryFiles};
use crate::foundation::crypto::sha256;
use crate::git::{GitExecutionOptions, GitRunner};
use crate::process::{
    DEFAULT_CANCELLATION_GRACE_MS, DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, EnvOverride,
    LocalProcessRequest, OutputMode, ProcessEnvironment, ProcessFailureKind, ProcessStdin,
    ProcessTerminationStatus, execute_local_process,
};
use crate::runtime::CancelToken;

use super::WorkingCopyError;
use super::WorkingCopyServiceError;
use super::file_ops::join_repository_path;
use super::is_valid_object_id;
use super::progress::{
    OPERATION_STATE_FILES, OperationProgress, RepositoryOperationState, state_files,
};
use super::status::compute_staged_index_baseline;
use super::types::split_spaces_max;

pub use crate::configuration::SigningFormat;
pub use crate::lfs::{LfsPointer, parse_lfs_pointer};

/// 读取提交配置时传入 `git config -z --get-regexp` 的键名正则。
const COMMIT_CONFIG_PATTERN: &str = "^(user\\.(name|email|signingkey)|commit\\.gpgsign|gpg\\.format|core\\.(commentchar|commentstring))$";

/// `--no-verify` 会跳过的提交钩子文件名。
const COMMIT_HOOKS: [&str; 2] = ["pre-commit", "commit-msg"];

/// `user.signingkey` 中字面 SSH 公钥的前缀。
const SSH_LITERAL_PREFIX: &str = "key::";

/// 读取自定义 `lfs.storage` 配置时的键名正则。
const LFS_STORAGE_CONFIG_PATTERN: &str = "^lfs\\.storage$";

/// 提交区需要的生效配置：身份、签名、注释字符与提交钩子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitConfiguration {
    /// 生效的 `user.name`；未配置时为 `None`。
    pub user_name: Option<String>,

    /// 生效的 `user.email`；未配置时为 `None`。
    pub user_email: Option<String>,

    /// 生效的 `user.signingkey`；为 `None` 时 OpenPGP 按提交人身份选择密钥。
    pub signing_key: Option<String>,

    /// 生效的签名格式。
    pub signing_format: SigningFormat,

    /// `commit.gpgsign` 打开时每次提交都签名。
    pub signs_commits: bool,

    /// 注释行的前缀；`auto` 或空串时记为 `None`。
    pub comment_prefix: Option<String>,

    /// 仓库是否启用了 `pre-commit` 或 `commit-msg` 可执行钩子。
    pub has_commit_hooks: bool,
}

/// 本机一把可以为提交签名的密钥：gpg 钥匙环里的私钥，或 SSH agent 里的密钥。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SigningKey {
    /// 签名格式，只会是 `OpenPgp` 或 `Ssh`。
    pub format: SigningFormat,

    /// 写入 `user.signingkey` 的值：OpenPGP 为完整指纹，SSH 为 `key::` 加 `ssh-add -L` 原行。
    pub value: String,

    /// 指纹：OpenPGP 为大写十六进制主密钥指纹，SSH 为 `SHA256:` 开头的公钥指纹。
    pub fingerprint: String,

    /// OpenPGP 密钥的主用户标识；SSH 密钥为 `None`。
    pub signer: Option<String>,

    /// SSH 公钥的注释；OpenPGP 密钥为 `None`。
    pub comment: Option<String>,
}

impl SigningKey {
    /// 返回 SSH 密钥在 `ssh-add -L` 中的原行（去掉 `key::`）；OpenPGP 密钥返回 `None`。
    pub fn public_key_line(&self) -> Option<&str> {
        if self.format == SigningFormat::Ssh {
            self.value.strip_prefix(SSH_LITERAL_PREFIX)
        } else {
            None
        }
    }

    /// 判断 `user.signingkey` 的配置值是否指向当前这把密钥。
    pub fn matches(&self, configured: &str) -> bool {
        match self.format {
            SigningFormat::Ssh => {
                let Some(literal) = parse_ssh_literal(configured) else {
                    return false;
                };

                let Some(own) = parse_ssh_literal(&self.value) else {
                    return false;
                };

                literal.key_type == own.key_type && literal.base64 == own.base64
            }

            SigningFormat::OpenPgp | SigningFormat::X509 => {
                let trimmed = configured.trim().to_ascii_uppercase();
                let without_prefix = trimmed.strip_prefix("0X").unwrap_or(&trimmed);
                let identifier = without_prefix.strip_suffix('!').unwrap_or(without_prefix);

                // 短 ID 为 8 位，再短会误配其它密钥。
                if identifier.len() < 8 || !identifier.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return false;
                }

                self.fingerprint.ends_with(identifier)
            }
        }
    }
}

/// GnuPG 的版本号，用来判断签名程序是否满足最低版本要求。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GnuPgVersion {
    /// 主版本号。
    pub major: u32,

    /// 次版本号。
    pub minor: u32,

    /// 修订号；版本行中缺失时为 0。
    pub patch: u32,
}

impl GnuPgVersion {
    /// 签名所需的最低 GnuPG 版本。
    pub const MINIMUM: Self = Self {
        major: 2,
        minor: 1,
        patch: 0,
    };
}

impl fmt::Display for GnuPgVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// 读取图片 Diff 两侧内容所需的参数摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffImageRequest {
    /// 仓库内的相对路径，读取工作区版本时使用。
    pub path: String,

    /// 新的一侧是否为工作区文件（工作区相对暂存区的 Diff）。
    pub new_from_working_tree: bool,

    /// 文件是否为新增（不存在旧侧）。
    pub is_added: bool,

    /// 文件是否为删除（不存在新侧）。
    pub is_deleted: bool,

    /// 旧侧对象哈希。
    pub old_object_id: Option<String>,

    /// 新侧对象哈希。
    pub new_object_id: Option<String>,

    /// 若补丁本身为已知指针 Diff，旧侧解析出的 Git LFS 指针。
    pub lfs_pointer_old: Option<LfsPointer>,

    /// 若补丁本身为已知指针 Diff，新侧解析出的 Git LFS 指针。
    pub lfs_pointer_new: Option<LfsPointer>,
}

/// 图片 Diff 单侧的读取结果：原始图片字节，或尚未下载 / 大小不匹配的 Git LFS 对象。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffImageSideContent {
    /// 可供解码的原始图片字节。
    Data(Vec<u8>),

    /// 对应的 Git LFS 对象未下载或大小不匹配，保留指针元数据以便界面说明。
    MissingLfsObject(LfsPointer),
}

/// 图片 Diff 旧、新两侧的读取结果，新增或删除时缺失的一侧为 `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffImageContents {
    /// 旧侧内容。
    pub old: Option<DiffImageSideContent>,

    /// 新侧内容。
    pub new: Option<DiffImageSideContent>,
}

/// 将标题与正文拼接为 Git 接受的 NFC 规范化提交信息；正文与标题之间空一行。
pub fn commit_message_text(subject: &str, body: &str) -> String {
    let raw = if body.is_empty() {
        format!("{subject}\n")
    } else {
        format!("{subject}\n\n{body}\n")
    };

    raw.nfc().collect()
}

/// 在写事务锁内实时核对当前仓库 `HEAD`、规范暂存索引基准与可选进行中操作上下文，任一不匹配或输出无法解析时返回 `StaleSnapshot`。
pub(crate) async fn verify_commit_baseline_locked(
    scoped: &GitRunner,
    expected_head: Option<&str>,
    expected_index_baseline: Option<&str>,
    verify_operation: bool,
    expected_operation: Option<RepositoryOperationState>,
    expected_theirs: Option<&str>,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    if expected_head.is_none() && expected_index_baseline.is_none() && !verify_operation {
        return Ok(());
    }

    let mut live_head: Option<String> = None;

    if expected_head.is_some() || expected_index_baseline.is_some() {
        let status_args = vec![
            "status".to_owned(),
            "--porcelain=v2".to_owned(),
            "-z".to_owned(),
            "--branch".to_owned(),
            "--untracked-files=no".to_owned(),
        ];

        let porcelain = scoped.run(&status_args, None, cancel.clone()).await?;

        let Ok((parsed_head, live_baseline)) = compute_staged_index_baseline(&porcelain) else {
            return Err(WorkingCopyError::StaleSnapshot.into());
        };

        if let Some(expected) = expected_head
            && parsed_head.as_deref() != Some(expected)
        {
            return Err(WorkingCopyError::StaleSnapshot.into());
        }

        if let Some(expected) = expected_index_baseline
            && live_baseline != expected
        {
            return Err(WorkingCopyError::StaleSnapshot.into());
        }

        live_head = parsed_head;
    }

    if verify_operation {
        let files = state_files(scoped, &OPERATION_STATE_FILES, cancel).await?;
        let live_progress = OperationProgress::from_files(&files, live_head.as_deref());
        let live_operation = live_progress.as_ref().map(|progress| progress.state);
        let live_theirs = live_progress
            .as_ref()
            .and_then(|progress| progress.theirs.as_deref());

        if live_operation != expected_operation {
            return Err(WorkingCopyError::StaleSnapshot.into());
        }

        if let Some(expected) = expected_theirs
            && live_theirs != Some(expected)
        {
            return Err(WorkingCopyError::StaleSnapshot.into());
        }
    }

    Ok(())
}

/// 执行提交：NFC 与 UTF-8 只作用于提交信息，签名行为完全由仓库配置决定；
/// 当传入期望的修补目标 `HEAD`、暂存索引基准或进行中操作上下文时，在同一写事务内先实时核对再执行 `git commit`。
#[expect(
    clippy::too_many_arguments,
    reason = "显式透传提交文本、各控制开关、写前基准与取消令牌以对齐业务契约"
)]
pub async fn commit(
    runner: &GitRunner,
    subject: &str,
    body: &str,
    amend: bool,
    sign_off: bool,
    skip_hooks: bool,
    allow_empty: bool,
    expected_amend_head: Option<&str>,
    expected_index_baseline: Option<&str>,
    verify_operation: bool,
    expected_operation: Option<RepositoryOperationState>,
    expected_theirs: Option<&str>,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let message = commit_message_text(subject, body);
    let expected_head = expected_amend_head.map(str::to_owned);
    let expected_baseline = expected_index_baseline.map(str::to_owned);
    let expected_theirs_owned = expected_theirs.map(str::to_owned);

    // 注释行已由上层按设置清理过，不再让仓库的 `commit.cleanup` 剥掉。
    let mut args = vec![
        "-c".to_owned(),
        "i18n.commitencoding=UTF-8".to_owned(),
        "-c".to_owned(),
        "commit.verbose=false".to_owned(),
        "commit".to_owned(),
        "--cleanup=whitespace".to_owned(),
        "-F".to_owned(),
        "-".to_owned(),
    ];

    if amend {
        args.push("--amend".to_owned());
    }

    if sign_off {
        args.push("--signoff".to_owned());
    }

    if skip_hooks {
        args.push("--no-verify".to_owned());
    }

    if allow_empty {
        args.push("--allow-empty".to_owned());
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(commit_locked(
                &scoped,
                &args,
                message.as_bytes(),
                expected_head.as_deref(),
                expected_baseline.as_deref(),
                verify_operation,
                expected_operation,
                expected_theirs_owned.as_deref(),
                cancel,
            )
            .await)
        })
        .await?
}

/// 在写事务锁内先核对提交基准与进行中操作上下文，再执行 `git commit`。
#[expect(
    clippy::too_many_arguments,
    reason = "写事务内集中核对提交文本与全部写前基准"
)]
async fn commit_locked(
    scoped: &GitRunner,
    args: &[String],
    message: &[u8],
    expected_amend_head: Option<&str>,
    expected_index_baseline: Option<&str>,
    verify_operation: bool,
    expected_operation: Option<RepositoryOperationState>,
    expected_theirs: Option<&str>,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    verify_commit_baseline_locked(
        scoped,
        expected_amend_head,
        expected_index_baseline,
        verify_operation,
        expected_operation,
        expected_theirs,
        cancel.clone(),
    )
    .await?;

    scoped.run(args, Some(message), cancel).await?;
    Ok(())
}

/// 并发读取提交相关 Git 配置与提交钩子路径，再批量检查可执行提交钩子是否存在。
pub async fn commit_configuration(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<CommitConfiguration, WorkingCopyServiceError> {
    let config_args = vec![
        "config".to_owned(),
        "-z".to_owned(),
        "--get-regexp".to_owned(),
        COMMIT_CONFIG_PATTERN.to_owned(),
    ];

    let config_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let mut hook_args = vec!["rev-parse".to_owned(), "--path-format=absolute".to_owned()];

    for hook in COMMIT_HOOKS {
        hook_args.push("--git-path".to_owned());
        hook_args.push(format!("hooks/{hook}"));
    }

    let (config_result, located) = tokio::try_join!(
        runner.execute(&config_args, None, &config_options, None, cancel.clone()),
        runner.run(&hook_args, None, cancel.clone())
    )?;

    let paths = split_non_empty_lines(&located);

    if paths.len() != COMMIT_HOOKS.len() {
        return Err(WorkingCopyServiceError::MalformedOutput(
            "hook paths".to_owned(),
        ));
    }

    let present = RepositoryFiles::new(runner.clone())
        .inspect(&paths, PathInspection::Hook, cancel)
        .await?;

    parse_commit_configuration(&config_result.stdout, present.into_iter().any(|flag| flag))
}

/// 解析 `git config -z --get-regexp` 的提交配置输出；同键或互为别名的注释键以最后一条为准。
pub fn parse_commit_configuration(
    data: &[u8],
    has_commit_hooks: bool,
) -> Result<CommitConfiguration, WorkingCopyServiceError> {
    let values = parse_config_records_matching(data, is_commit_config_key, "commit config")
        .map_err(map_configuration_error)?;

    // `core.commentstring` 与 `core.commentchar` 互为别名，按输出顺序取最后读到的一条。
    let comment = parse_config_entries(data)
        .into_iter()
        .rfind(|entry| {
            matches!(
                entry.key.as_str(),
                "core.commentchar" | "core.commentstring"
            )
        })
        .map(|entry| entry.value.unwrap_or_default())
        .unwrap_or_else(|| "#".to_owned());

    let comment_prefix = if comment.eq_ignore_ascii_case("auto") || comment.is_empty() {
        None
    } else {
        Some(comment)
    };

    let signing_format = values
        .get("gpg.format")
        .and_then(|value| value.as_deref())
        .and_then(SigningFormat::parse)
        .unwrap_or(SigningFormat::OpenPgp);

    let signs_commits = values
        .get("commit.gpgsign")
        .map(|value| parse_config_boolean(value.as_deref()))
        .unwrap_or(false);

    Ok(CommitConfiguration {
        user_name: config_non_empty(values.get("user.name")),
        user_email: config_non_empty(values.get("user.email")),
        signing_key: config_non_empty(values.get("user.signingkey")),
        signing_format,
        signs_commits,
        comment_prefix,
        has_commit_hooks,
    })
}

/// 改写当前仓库本地配置的提交人身份；带签名密钥时同时写入密钥与推导出的签名格式。
pub async fn apply_identity(
    runner: &GitRunner,
    name: &str,
    email: &str,
    signing_key: Option<&str>,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let mut entries = vec![
        ("user.name".to_owned(), name.to_owned()),
        ("user.email".to_owned(), email.to_owned()),
    ];

    if let Some(key) = signing_key {
        entries.push(("user.signingkey".to_owned(), key.to_owned()));
        entries.push((
            "gpg.format".to_owned(),
            SigningFormat::infer_from_key(key).as_str().to_owned(),
        ));
    }

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            for (key, value) in entries {
                let args = vec![
                    "config".to_owned(),
                    "--local".to_owned(),
                    "--replace-all".to_owned(),
                    "--".to_owned(),
                    key,
                    value,
                ];

                scoped.run(&args, None, cancel.clone()).await?;
            }

            Ok(())
        })
        .await?;

    Ok(())
}

/// 把提交人姓名与邮箱写进仓库所在机器上当前用户的全局 Git 配置。
pub async fn apply_global_identity(
    runner: &GitRunner,
    name: &str,
    email: &str,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    let entries = vec![
        ("user.name".to_owned(), name.to_owned()),
        ("user.email".to_owned(), email.to_owned()),
    ];

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            for (key, value) in entries {
                let args = vec![
                    "config".to_owned(),
                    "--global".to_owned(),
                    "--replace-all".to_owned(),
                    "--".to_owned(),
                    key,
                    value,
                ];

                scoped.run(&args, None, cancel.clone()).await?;
            }

            Ok(())
        })
        .await?;

    Ok(())
}

/// 删除仓库本地配置里的提交人姓名与邮箱，签名配置保持不变；键不存在时按已删除处理。
pub async fn clear_identity(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<(), WorkingCopyServiceError> {
    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let options = GitExecutionOptions {
                accepted_exit_codes: vec![0, 5],
                ..GitExecutionOptions::default()
            };

            for key in ["user.name", "user.email"] {
                let args = vec![
                    "config".to_owned(),
                    "--local".to_owned(),
                    "--unset-all".to_owned(),
                    key.to_owned(),
                ];

                scoped
                    .execute(&args, None, &options, None, cancel.clone())
                    .await?;
            }

            Ok(())
        })
        .await?;

    Ok(())
}

/// 由字面 SSH 公钥算出 `SHA256:` 指纹；不是字面公钥或公钥无法解码时返回 `None`。
pub fn ssh_literal_fingerprint(configured: &str) -> Option<String> {
    parse_ssh_literal(configured).map(|literal| format_ssh_fingerprint(&literal.blob))
}

/// 解析 `gpg --with-colons --list-secret-keys` 的输出，仅保留整体可用于签名的密钥。
pub fn parse_secret_keys(data: &[u8]) -> Vec<SigningKey> {
    let mut keys = Vec::new();
    let mut current: Option<PendingSecretKey> = None;
    let text = String::from_utf8_lossy(data);

    for line in text.split(['\r', '\n']).filter(|item| !item.is_empty()) {
        let fields: Vec<&str> = line.split(':').collect();

        match fields.first().copied() {
            Some("sec") => {
                if let Some(pending) = current.take()
                    && let Some(key) = pending.into_key()
                {
                    keys.push(key);
                }

                let can_sign = fields.get(11).is_some_and(|cap| cap.contains('S'));

                current = Some(PendingSecretKey {
                    can_sign,
                    fingerprint: None,
                    signer: None,
                    in_subkey: false,
                });
            }

            Some("ssb") => {
                if let Some(pending) = current.as_mut() {
                    pending.in_subkey = true;
                }
            }

            Some("fpr") if fields.len() > 9 => {
                if let Some(pending) = current.as_mut()
                    && pending.wants_fingerprint()
                {
                    pending.fingerprint = Some(fields[9].to_ascii_uppercase());
                }
            }

            Some("uid") if fields.len() > 9 && fields[1] != "r" => {
                if let Some(pending) = current.as_mut()
                    && pending.signer.is_none()
                {
                    pending.signer = Some(unescape_gpg_field(fields[9]));
                }
            }

            _ => {}
        }
    }

    if let Some(pending) = current
        && let Some(key) = pending.into_key()
    {
        keys.push(key);
    }

    keys
}

/// 解析 `ssh-add -L` 的输出：每行拆出类型、Base64 公钥与可选注释，写入值为 `key::` 加原行。
pub fn parse_agent_keys(data: &[u8]) -> Vec<SigningKey> {
    let text = String::from_utf8_lossy(data);

    text.split(['\r', '\n'])
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let parts = split_spaces_max(line, 2);

            if parts.len() < 2 {
                return None;
            }

            let candidate = format!("{} {}", parts[0], parts[1]);
            let literal = parse_ssh_literal(&candidate)?;
            let comment = parts.get(2).map(|text| (*text).to_owned());
            let public_key = format!("{} {}", literal.key_type, literal.base64);

            let value = match &comment {
                Some(comment_text) => format!("{SSH_LITERAL_PREFIX}{public_key} {comment_text}"),
                None => format!("{SSH_LITERAL_PREFIX}{public_key}"),
            };

            Some(SigningKey {
                format: SigningFormat::Ssh,
                value,
                fingerprint: format_ssh_fingerprint(&literal.blob),
                signer: None,
                comment,
            })
        })
        .collect()
}

/// 并发列出本机可用的签名密钥：OpenPGP 私钥在前、SSH agent 密钥在后，缺失或失败的一类返回空数组。
pub async fn list_local_signing_keys(
    gpg_search_paths: &[String],
    ssh_add_executable: &str,
    ssh_env_overrides: &[(String, String)],
    cancel: &CancelToken,
) -> Vec<SigningKey> {
    if cancel.is_cancelled() {
        return Vec::new();
    }

    let (open_pgp, ssh) = tokio::join!(
        read_local_gpg_keys(gpg_search_paths, cancel),
        read_local_ssh_keys(ssh_add_executable, ssh_env_overrides, cancel)
    );

    let mut keys = open_pgp;
    keys.extend(ssh);
    keys
}

/// 从 `gpg --version` 输出的第一行解析版本号（如 `gpg (GnuPG) 2.4.5`、`gpg (GnuPG/MacGPG2) 2.2.41`）。
pub fn parse_gpg_version(output: &[u8]) -> Option<GnuPgVersion> {
    let text = String::from_utf8_lossy(output);
    let first_line = text.split(['\r', '\n']).find(|line| !line.is_empty())?;
    let gnupg_start = first_line.find("(GnuPG")?;
    let after_prefix = &first_line[gnupg_start + "(GnuPG".len()..];
    let close_paren = after_prefix.find(')')?;
    let after_paren = after_prefix.get(close_paren + 1..)?;
    let version_tail = after_paren.strip_prefix(' ')?;

    let (major, rest) = parse_leading_u32(version_tail)?;
    let rest = rest.strip_prefix('.')?;
    let (minor, rest) = parse_leading_u32(rest)?;

    let patch = rest
        .strip_prefix('.')
        .and_then(parse_leading_u32)
        .map(|(value, _)| value)
        .unwrap_or(0);

    Some(GnuPgVersion {
        major,
        minor,
        patch,
    })
}

/// 检查本机程序是否可执行并读取其 GnuPG 版本号；不可执行或不是 GnuPG 时返回 `None`。
pub async fn gnu_pg_version(program: &str, cancel: &CancelToken) -> Option<GnuPgVersion> {
    if program.is_empty() || cancel.is_cancelled() {
        return None;
    }

    if !is_executable_program(Path::new(program)) {
        return None;
    }

    let request = LocalProcessRequest {
        executable: program.to_owned(),
        arguments: vec!["--version".to_owned()],
        working_directory: None,
        environment: ProcessEnvironment::default(),
        stdin: ProcessStdin::None,
        output_mode: OutputMode::Buffered,
        stdout_limit: DEFAULT_STDOUT_LIMIT,
        stderr_limit: DEFAULT_STDERR_LIMIT,
        cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
    };

    let result = execute_local_process(request, cancel.clone(), None).await;

    if result.is_cancelled
        || result.failure_kind != ProcessFailureKind::None
        || result.termination != Some(ProcessTerminationStatus::Exited(0))
    {
        return None;
    }

    parse_gpg_version(&result.stdout)
}

/// 并发读取图片 Diff 两侧内容；遇 Git LFS 指针时自动定位仓库 LFS 存储目录并批量读取真实对象。
pub async fn diff_image_contents(
    runner: &GitRunner,
    request: &DiffImageRequest,
    cancel: CancelToken,
) -> Result<DiffImageContents, WorkingCopyServiceError> {
    let has_known_pointers = request.lfs_pointer_old.is_some() || request.lfs_pointer_new.is_some();

    let (old_source, new_source) = tokio::try_join!(
        resolve_old_image_source(runner, request, has_known_pointers, cancel.clone()),
        resolve_new_image_source(runner, request, has_known_pointers, cancel.clone())
    )?;

    let objects = read_lfs_objects(runner, [&old_source, &new_source], cancel).await?;

    Ok(DiffImageContents {
        old: finalize_image_side(old_source, &objects),
        new: finalize_image_side(new_source, &objects),
    })
}

/// 单侧在解析 LFS 对象之前的中间来源。
enum ImageSideSource {
    /// 这一侧不存在。
    Absent,

    /// 已拿到非指针的原始字节。
    Data(Vec<u8>),

    /// 这一侧是 Git LFS 指针，需从 LFS 对象存储读取真实内容。
    Pointer(LfsPointer),
}

/// 拆解后的字面 SSH 公钥组成部分。
struct SshLiteralKey {
    /// 密钥类型名，如 `ssh-ed25519`。
    key_type: String,

    /// 原始 Base64 编码字符串。
    base64: String,

    /// 解码后的二进制公钥数据。
    blob: Vec<u8>,
}

/// 解析 `sec` 记录到下一把密钥之间收集到的 OpenPGP 密钥信息。
struct PendingSecretKey {
    /// 整把密钥能否用于签名。
    can_sign: bool,

    /// 主密钥指纹。
    fingerprint: Option<String>,

    /// 第一条未吊销的用户标识。
    signer: Option<String>,

    /// 是否已经读到子密钥；其后的 `fpr` 不属于主密钥。
    in_subkey: bool,
}

impl PendingSecretKey {
    /// 是否正在等待主密钥指纹。
    fn wants_fingerprint(&self) -> bool {
        !self.in_subkey && self.fingerprint.is_none()
    }

    /// 能签名且具有合法十六进制指纹时构造 `SigningKey`。
    fn into_key(self) -> Option<SigningKey> {
        let fingerprint = self.fingerprint?;

        if !self.can_sign
            || fingerprint.is_empty()
            || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }

        Some(SigningKey {
            format: SigningFormat::OpenPgp,
            value: fingerprint.clone(),
            fingerprint,
            signer: self.signer,
            comment: None,
        })
    }
}

/// 判断配置键是否属于 `COMMIT_CONFIG_PATTERN` 查询范围。
fn is_commit_config_key(key: &str) -> bool {
    matches!(
        key,
        "user.name"
            | "user.email"
            | "user.signingkey"
            | "commit.gpgsign"
            | "gpg.format"
            | "core.commentchar"
            | "core.commentstring"
    )
}

/// 将配置解析错误转换为工作区服务错误。
fn map_configuration_error(error: ConfigurationError) -> WorkingCopyServiceError {
    match error {
        ConfigurationError::MalformedOutput { context } => {
            WorkingCopyServiceError::MalformedOutput(context)
        }

        ConfigurationError::Execution(err) => WorkingCopyServiceError::Execution(err),
        ConfigurationError::File(err) => WorkingCopyServiceError::File(err),
    }
}

/// 确定图片 Diff 旧侧来源。
async fn resolve_old_image_source(
    runner: &GitRunner,
    request: &DiffImageRequest,
    has_known_pointers: bool,
    cancel: CancelToken,
) -> Result<ImageSideSource, WorkingCopyServiceError> {
    if request.is_added {
        return Ok(ImageSideSource::Absent);
    }

    if has_known_pointers {
        return Ok(match &request.lfs_pointer_old {
            Some(pointer) => ImageSideSource::Pointer(pointer.clone()),
            None => ImageSideSource::Absent,
        });
    }

    let Some(object_id) = request.old_object_id.as_deref() else {
        return Ok(ImageSideSource::Absent);
    };

    let data = read_blob(runner, object_id, cancel).await?;
    Ok(classify_image_bytes(data))
}

/// 确定图片 Diff 新侧来源：工作区文件先按原样读取，若仍是未展开的指针文本同样按 LFS 指针解析。
async fn resolve_new_image_source(
    runner: &GitRunner,
    request: &DiffImageRequest,
    has_known_pointers: bool,
    cancel: CancelToken,
) -> Result<ImageSideSource, WorkingCopyServiceError> {
    if request.is_deleted {
        return Ok(ImageSideSource::Absent);
    }

    if request.new_from_working_tree {
        let abs_path = join_repository_path(runner, &request.path);

        let entries = RepositoryFiles::new(runner.clone())
            .read(&[abs_path], cancel)
            .await?;

        let Some((_, data)) = entries.into_iter().next() else {
            return Ok(ImageSideSource::Absent);
        };

        return Ok(classify_image_bytes(data));
    }

    if has_known_pointers {
        return Ok(match &request.lfs_pointer_new {
            Some(pointer) => ImageSideSource::Pointer(pointer.clone()),
            None => ImageSideSource::Absent,
        });
    }

    let Some(object_id) = request.new_object_id.as_deref() else {
        return Ok(ImageSideSource::Absent);
    };

    let data = read_blob(runner, object_id, cancel).await?;
    Ok(classify_image_bytes(data))
}

/// 判断已读到的字节是否为 Git LFS 指针。
fn classify_image_bytes(data: Vec<u8>) -> ImageSideSource {
    if let Some(pointer) = parse_lfs_pointer(&data) {
        ImageSideSource::Pointer(pointer)
    } else {
        ImageSideSource::Data(data)
    }
}

/// 校验对象哈希并通过 `immutable_run` 读取对象库内容。
async fn read_blob(
    runner: &GitRunner,
    object_id: &str,
    cancel: CancelToken,
) -> Result<Vec<u8>, WorkingCopyServiceError> {
    if !is_valid_object_id(object_id) {
        return Err(WorkingCopyServiceError::InvalidQuery);
    }

    let args = vec![
        "cat-file".to_owned(),
        "blob".to_owned(),
        object_id.to_owned(),
    ];

    Ok(runner.immutable_run(&args, None, cancel).await?)
}

/// 批量读取所有指针对应的 LFS 对象；没有指针时不访问配置与文件系统。
async fn read_lfs_objects(
    runner: &GitRunner,
    sources: [&ImageSideSource; 2],
    cancel: CancelToken,
) -> Result<HashMap<String, Vec<u8>>, WorkingCopyServiceError> {
    let mut unique_oids = Vec::new();
    let mut pointers_by_oid: HashMap<String, LfsPointer> = HashMap::new();

    for source in sources {
        let ImageSideSource::Pointer(pointer) = source else {
            continue;
        };

        if !pointers_by_oid.contains_key(&pointer.oid) {
            unique_oids.push(pointer.oid.clone());
            pointers_by_oid.insert(pointer.oid.clone(), pointer.clone());
        }
    }

    if unique_oids.is_empty() {
        return Ok(HashMap::new());
    }

    let objects_dir = lfs_objects_directory(runner, cancel.clone()).await?;
    let is_remote = runner.location().host().is_some();

    let mut pairs = Vec::with_capacity(unique_oids.len());
    let mut paths = Vec::with_capacity(unique_oids.len());

    for oid in unique_oids {
        if let Some(pointer) = pointers_by_oid.get(&oid) {
            let full_path = join_lfs_object_path(&objects_dir, pointer, is_remote);
            paths.push(full_path.clone());
            pairs.push((oid, full_path));
        }
    }

    let files: HashMap<String, Vec<u8>> = RepositoryFiles::new(runner.clone())
        .read(&paths, cancel)
        .await?
        .into_iter()
        .collect();

    let mut resolved = HashMap::new();

    for (oid, path) in pairs {
        if let Some(data) = files.get(&path) {
            resolved.insert(oid, data.clone());
        }
    }

    Ok(resolved)
}

/// 定位仓库所在机器上的 LFS `objects/` 目录：优先遵循 `lfs.storage`，默认位于公共 Git 目录下的 `lfs/objects`。
async fn lfs_objects_directory(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<String, WorkingCopyServiceError> {
    let common_dir_args = vec![
        "rev-parse".to_owned(),
        "--path-format=absolute".to_owned(),
        "--git-common-dir".to_owned(),
    ];

    let storage_args = vec![
        "config".to_owned(),
        "-z".to_owned(),
        "--type=path".to_owned(),
        "--get-regexp".to_owned(),
        LFS_STORAGE_CONFIG_PATTERN.to_owned(),
    ];

    let storage_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let (common_dir_raw, storage_result) = tokio::try_join!(
        runner.run(&common_dir_args, None, cancel.clone()),
        runner.execute(&storage_args, None, &storage_options, None, cancel)
    )?;

    let common_dir_text = String::from_utf8_lossy(&common_dir_raw);
    let common_dir = trim_trailing_slashes(common_dir_text.trim_matches(['\r', '\n']));

    let storage_config = parse_config_records_matching(
        &storage_result.stdout,
        |key| key == "lfs.storage",
        "lfs storage",
    )
    .map_err(map_configuration_error)?;

    let is_remote = runner.location().host().is_some();

    let Some(configured) = config_non_empty(storage_config.get("lfs.storage")) else {
        return Ok(join_subpath(&common_dir, &["lfs", "objects"], is_remote));
    };

    let normalized = trim_trailing_slashes(&configured);

    let is_absolute = if is_remote {
        normalized.starts_with('/')
    } else {
        Path::new(&normalized).is_absolute()
    };

    if is_absolute {
        Ok(join_subpath(&normalized, &["objects"], is_remote))
    } else {
        Ok(join_subpath(
            &common_dir,
            &[&normalized, "objects"],
            is_remote,
        ))
    }
}

/// 将单侧中间来源转为最终结果，校验 LFS 对象长度与指针声明一致。
fn finalize_image_side(
    source: ImageSideSource,
    objects: &HashMap<String, Vec<u8>>,
) -> Option<DiffImageSideContent> {
    match source {
        ImageSideSource::Absent => None,

        ImageSideSource::Data(data) => Some(DiffImageSideContent::Data(data)),

        ImageSideSource::Pointer(pointer) => match objects.get(&pointer.oid) {
            Some(data) if data.len() as u64 == pointer.size => {
                Some(DiffImageSideContent::Data(data.clone()))
            }

            _ => Some(DiffImageSideContent::MissingLfsObject(pointer)),
        },
    }
}

/// 在查找目录里定位本机可执行的 `gpg` 并读取签名私钥。
async fn read_local_gpg_keys(gpg_search_paths: &[String], cancel: &CancelToken) -> Vec<SigningKey> {
    let Some(program) = find_gpg_executable(gpg_search_paths) else {
        return Vec::new();
    };

    // 批处理模式不触发 pinentry，也不顺带更新信任数据库。
    let arguments = vec![
        "--batch".to_owned(),
        "--no-tty".to_owned(),
        "--no-auto-check-trustdb".to_owned(),
        "--with-colons".to_owned(),
        "--with-fingerprint".to_owned(),
        "--list-secret-keys".to_owned(),
    ];

    let request = LocalProcessRequest {
        executable: program.to_string_lossy().into_owned(),
        arguments,
        working_directory: None,
        environment: ProcessEnvironment::default(),
        stdin: ProcessStdin::None,
        output_mode: OutputMode::Buffered,
        stdout_limit: DEFAULT_STDOUT_LIMIT,
        stderr_limit: DEFAULT_STDERR_LIMIT,
        cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
    };

    let result = execute_local_process(request, cancel.clone(), None).await;

    if result.is_cancelled
        || result.failure_kind != ProcessFailureKind::None
        || result.termination != Some(ProcessTerminationStatus::Exited(0))
    {
        return Vec::new();
    }

    parse_secret_keys(&result.stdout)
}

/// 列出所选 SSH agent 里的公钥；agent 无密钥（退出码 1）或连接失败时返回空数组。
async fn read_local_ssh_keys(
    ssh_add_executable: &str,
    ssh_env_overrides: &[(String, String)],
    cancel: &CancelToken,
) -> Vec<SigningKey> {
    if ssh_add_executable.is_empty() {
        return Vec::new();
    }

    let overrides = ssh_env_overrides
        .iter()
        .map(|(key, value)| EnvOverride {
            key: key.clone(),
            value: Some(value.clone()),
        })
        .collect();

    let request = LocalProcessRequest {
        executable: ssh_add_executable.to_owned(),
        arguments: vec!["-L".to_owned()],
        working_directory: None,
        environment: ProcessEnvironment {
            inherit_current: true,
            overrides,
        },
        stdin: ProcessStdin::None,
        output_mode: OutputMode::Buffered,
        stdout_limit: DEFAULT_STDOUT_LIMIT,
        stderr_limit: DEFAULT_STDERR_LIMIT,
        cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
    };

    let result = execute_local_process(request, cancel.clone(), None).await;

    if result.is_cancelled
        || result.failure_kind != ProcessFailureKind::None
        || !matches!(
            result.termination,
            Some(ProcessTerminationStatus::Exited(0 | 1))
        )
    {
        return Vec::new();
    }

    parse_agent_keys(&result.stdout)
}

/// 跨平台依次在目录列表中查找可执行的 `gpg`（Windows 支持 `gpg.exe`）。
fn find_gpg_executable(search_paths: &[String]) -> Option<PathBuf> {
    for directory in search_paths {
        if directory.is_empty() {
            continue;
        }

        let dir_path = Path::new(directory);

        #[cfg(windows)]
        let candidates = [dir_path.join("gpg.exe"), dir_path.join("gpg")];

        #[cfg(not(windows))]
        let candidates = [dir_path.join("gpg")];

        for candidate in candidates {
            if is_executable_program(&candidate) {
                return Some(candidate);
            }
        }
    }

    None
}

/// 跨平台检查路径是否为可执行普通文件。
fn is_executable_program(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };

    if !metadata.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        (metadata.permissions().mode() & 0o111) != 0
    }

    #[cfg(windows)]
    {
        let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
            return false;
        };

        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());

        pathext.split(';').any(|item| {
            let trimmed = item.trim().trim_start_matches('.');
            !trimmed.is_empty() && trimmed.eq_ignore_ascii_case(extension)
        })
    }

    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

/// 拆出字面 SSH 公钥的类型与 Base64 内容，并核对公钥开头的嵌入类型名。
fn parse_ssh_literal(configured: &str) -> Option<SshLiteralKey> {
    let text = configured
        .strip_prefix(SSH_LITERAL_PREFIX)
        .unwrap_or(configured);

    let parts = split_spaces_max(text, usize::MAX);

    if parts.len() < 2 {
        return None;
    }

    let blob = decode_base64(parts[1])?;

    if embedded_ssh_key_type(&blob).as_deref() != Some(parts[0]) {
        return None;
    }

    Some(SshLiteralKey {
        key_type: parts[0].to_owned(),
        base64: parts[1].to_owned(),
        blob,
    })
}

/// 计算并格式化 SSH 公钥指纹（与 `ssh-keygen` 相同的无填充 Base64 `SHA256:` 写法）。
fn format_ssh_fingerprint(blob: &[u8]) -> String {
    let digest = sha256(blob);
    let encoded = encode_base64(&digest);
    format!("SHA256:{}", encoded.trim_end_matches('='))
}

/// 读取 SSH 公钥二进制开头 4 字节大端长度标出的类型名。
fn embedded_ssh_key_type(blob: &[u8]) -> Option<String> {
    if blob.len() < 4 {
        return None;
    }

    let len = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]) as usize;

    if len == 0 || blob.len() < 4 + len {
        return None;
    }

    String::from_utf8(blob[4..4 + len].to_vec()).ok()
}

/// 还原 gpg 冒号格式中转义为 `\xHH` 的字节，其余字节按 UTF-8 原样保留。
fn unescape_gpg_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut index = 0usize;

    while index < bytes.len() {
        if index + 3 < bytes.len()
            && bytes[index] == b'\\'
            && bytes[index + 1] == b'x'
            && let Some(high) = hex_nibble(bytes[index + 2])
            && let Some(low) = hex_nibble(bytes[index + 3])
        {
            result.push((high << 4) | low);
            index += 4;
        } else {
            result.push(bytes[index]);
            index += 1;
        }
    }

    String::from_utf8_lossy(&result).into_owned()
}

/// 解析单个十六进制字符。
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 解析字符串开头连续的 ASCII 十进制无符号整数并返回剩余切片。
fn parse_leading_u32(input: &str) -> Option<(u32, &str)> {
    let digit_end = input
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(input.len());

    if digit_end == 0 {
        return None;
    }

    let value = input[..digit_end].parse::<u32>().ok()?;
    Some((value, &input[digit_end..]))
}

/// 将字节编码为标准 Base64 字符串。
pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut output = String::with_capacity(input.len().div_ceil(3) * 4);

    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        output.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        output.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);

        if chunk.len() > 1 {
            output.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            output.push('=');
        }

        if chunk.len() > 2 {
            output.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            output.push('=');
        }
    }

    output
}

/// 解码标准 Base64 字符串；长度不为 4 的倍数、含非法字符或填充格式非法时返回 `None`。
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();

    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }

    let mut padding = 0usize;

    if bytes[bytes.len() - 1] == b'=' {
        padding += 1;

        if bytes[bytes.len() - 2] == b'=' {
            padding += 1;
        }
    }

    let mut output = Vec::with_capacity((bytes.len() / 4) * 3 - padding);
    let (chunks, _) = bytes.as_chunks::<4>();
    let chunk_count = chunks.len();

    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        let is_last = chunk_idx + 1 == chunk_count;
        let v0 = base64_value(chunk[0])?;
        let v1 = base64_value(chunk[1])?;

        let v2 = if is_last && padding == 2 {
            if chunk[2] != b'=' || chunk[3] != b'=' {
                return None;
            }

            0
        } else {
            base64_value(chunk[2])?
        };

        let v3 = if is_last && padding >= 1 {
            if chunk[3] != b'=' {
                return None;
            }

            0
        } else {
            base64_value(chunk[3])?
        };

        let triple = ((v0 as u32) << 18) | ((v1 as u32) << 12) | ((v2 as u32) << 6) | (v3 as u32);
        output.push(((triple >> 16) & 0xff) as u8);

        if !(is_last && padding == 2) {
            output.push(((triple >> 8) & 0xff) as u8);
        }

        if !(is_last && padding >= 1) {
            output.push((triple & 0xff) as u8);
        }
    }

    Some(output)
}

/// 将单个 Base64 ASCII 字符映射为 6 位数值。
fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// 按换行切分非空行并剥离 Windows `\r`。
fn split_non_empty_lines(output: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(output)
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
        .collect()
}

/// 去掉目录路径末尾多余斜杠，保留根路径 `/` 与 Windows 盘符根（如 `C:\`）。
fn trim_trailing_slashes(path: &str) -> String {
    let mut result = path.to_owned();

    while result.len() > 1 && (result.ends_with('/') || result.ends_with('\\')) {
        if result.len() == 3 && result.as_bytes()[1] == b':' {
            break;
        }

        result.pop();
    }

    result
}

/// 拼接子路径段，远端按 POSIX `/` 拼接，本机按平台分隔符拼接。
fn join_subpath(base: &str, segments: &[&str], is_remote: bool) -> String {
    if is_remote {
        let mut out = base.to_owned();

        for segment in segments {
            for part in segment.split('/').filter(|item| !item.is_empty()) {
                if !out.is_empty() && !out.ends_with('/') {
                    out.push('/');
                }

                out.push_str(part);
            }
        }

        return out;
    }

    let mut path = PathBuf::from(base);

    for segment in segments {
        path.push(segment);
    }

    path.to_string_lossy().into_owned()
}

/// 拼接某个 LFS 指针对象在对象存储目录中的绝对路径。
fn join_lfs_object_path(objects_dir: &str, pointer: &LfsPointer, is_remote: bool) -> String {
    let first = &pointer.oid[..2];
    let second = &pointer.oid[2..4];
    join_subpath(objects_dir, &[first, second, &pointer.oid], is_remote)
}
