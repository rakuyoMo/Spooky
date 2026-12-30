//! 本机 GPG 探测、签名专用密钥批处理生成、私钥导出、远端预检与纯内存导入流程。

use std::collections::HashSet;
use std::fmt;

use crate::foundation::SecretBytes;
use crate::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic,
};
use crate::git::{GitExecutionOptions, GitRunner};
use crate::process::platform::resolve_executable_in_dirs;
use crate::process::{
    DEFAULT_CANCELLATION_GRACE_MS, DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, LocalProcessRequest,
    OutputMode, ProcessEnvironment, ProcessFailureKind, ProcessStdin, ProcessTerminationStatus,
    execute_local_process,
};
use crate::runtime::CancelToken;
use crate::ssh::SshOperationError;

use super::WorkingCopyServiceError;
use super::commit::{
    GnuPgVersion, SigningFormat, SigningKey, gnu_pg_version, parse_gpg_version, parse_secret_keys,
};

/// GPG 诊断日志类别名。
const DIAGNOSTIC_CATEGORY: &str = "SigningKeys";

/// 查询仓库生效 OpenPGP 签名程序时传入 `git config` 的键名正则。
const GPG_PROGRAM_CONFIG_PATTERN: &str = "^gpg\\.(openpgp\\.)?program$";

/// 经远端包装器 `import-gpg-key` 传输的内存载荷字节上限（4 MiB，与 `spooky-remote.pl` 对齐）。
const REMOTE_IMPORT_PAYLOAD_LIMIT: usize = 4 * 1024 * 1024;

/// 新建 GPG 签名密钥可选的密钥算法。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GpgKeyAlgorithm {
    /// RSA 4096 位签名专用主密钥（默认）。
    #[default]
    Rsa4096,

    /// Ed25519 签名专用主密钥。
    Ed25519,
}

/// 新建 GPG 签名密钥可选的有效期。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GpgKeyExpiration {
    /// 永不过期（`0`，默认）。
    #[default]
    Never,

    /// 1 年（`1y`）。
    OneYear,

    /// 2 年（`2y`）。
    TwoYears,
}

impl GpgKeyExpiration {
    /// 返回写入 GnuPG 批处理脚本 `Expire-Date:` 字段的字面值。
    pub fn gpg_value(self) -> &'static str {
        match self {
            Self::Never => "0",
            Self::OneYear => "1y",
            Self::TwoYears => "2y",
        }
    }
}

/// 本机 GPG 可用性探测结果。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LocalGpgAvailability {
    /// 找到满足最低版本要求（`>= 2.1.0`）的可执行 GnuPG 程序。
    Available {
        /// 探测到的可执行程序路径。
        program: String,

        /// 探测到的 GnuPG 版本号。
        version: GnuPgVersion,
    },

    /// 未在搜索目录中找到可用的 GnuPG 程序。
    NotFound,

    /// 显式配置的 `gpg.program` 不可执行或不是有效的 GnuPG 程序。
    InvalidConfiguredProgram {
        /// 配置中指定的程序路径或名称。
        program: String,
    },

    /// 仅找到低于最低版本要求（`2.1.0`）的 GnuPG 程序。
    Outdated {
        /// 探测到的程序路径。
        program: String,

        /// 探测到的过旧版本号。
        version: GnuPgVersion,
    },
}

/// 新建本机 GPG 签名密钥的完整输入请求。
#[derive(Clone, PartialEq, Eq)]
pub struct CreateGpgKeyRequest {
    /// 提交人姓名（校验后去除首尾空白写入 `Name-Real`）。
    pub name: String,

    /// 提交人邮箱（校验后去除首尾空白写入 `Name-Email`）。
    pub email: String,

    /// 可选口令；为空表示生成无口令密钥。
    pub passphrase: SecretBytes,

    /// 密钥算法。
    pub algorithm: GpgKeyAlgorithm,

    /// 密钥有效期。
    pub expiration: GpgKeyExpiration,
}

impl fmt::Debug for CreateGpgKeyRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CreateGpgKeyRequest")
            .field("name", &"[REDACTED]")
            .field("email", &"[REDACTED]")
            .field("passphrase", &"[REDACTED]")
            .field("algorithm", &self.algorithm)
            .field("expiration", &self.expiration)
            .finish()
    }
}

/// 通过校验并去除首尾空白后的提交人姓名与邮箱。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedGpgKeyInput {
    /// 已去除首尾空白的提交人姓名。
    pub name: String,

    /// 已去除首尾空白的提交人邮箱。
    pub email: String,
}

/// GPG 密钥输入校验失败的细分原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GpgInputErrorKind {
    /// 姓名去除首尾空白后为空。
    EmptyName,

    /// 姓名包含换行、控制字符或 `<`、`>` 尖括号。
    InvalidNameCharacters,

    /// 邮箱去除首尾空白后为空。
    EmptyEmail,

    /// 邮箱包含空白、控制字符、尖括号或缺少有效 `@` 分隔。
    InvalidEmailFormat,

    /// 口令不是合法 UTF-8 或包含换行、控制字符。
    InvalidPassphraseCharacters,

    /// 非空口令的首尾包含空白字符。
    PassphraseEdgeWhitespace,

    /// 指纹不是长度至少 40 位的十六进制字符串。
    InvalidFingerprint,
}

/// 远端包装器 stdout 阶段标记前缀。
const REMOTE_STAGE_PREFIX: &str = "SPOOKY_GPG_STAGE=";

/// 远端私钥已导入，但写入 `ultimate` 信任度失败时的阶段标记值。
const REMOTE_STAGE_TRUST_FAILED: &str = "TRUST_FAILED";

/// 远端信任度写入前核对失败（远端未持有目标签名私钥）时的阶段标记值。
const REMOTE_STAGE_KEY_MISSING: &str = "KEY_MISSING";

/// 新建、导出或向服务器导入 GPG 签名密钥过程中的结构化错误（绝不携带外部原始标准错误文本）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpgKeyError {
    /// 表单字段或指纹未通过合法性校验。
    InvalidInput {
        /// 细分校验失败原因。
        reason: GpgInputErrorKind,
    },

    /// 本机未安装可用的 `gpg` 程序。
    LocalGpgNotFound,

    /// 显式配置的本机 `gpg.program` 不可执行或不是有效的 GnuPG。
    InvalidConfiguredLocalGpg {
        /// 配置的程序路径或名称。
        program: String,
    },

    /// 本机 `gpg` 版本低于最低要求 `2.1.0`。
    LocalGpgOutdated {
        /// 探测到的程序路径。
        program: String,

        /// 探测到的版本号。
        version: GnuPgVersion,
    },

    /// 本机生成 GPG 密钥失败或未能解析出生成结果指纹。
    GenerationFailed {
        /// 外部进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 本机导出 GPG 私钥失败或输出为空。
    ExportFailed {
        /// 外部进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 服务器 SSH 连接不可用或目标仓库不是远端仓库。
    RemoteUnavailable,

    /// 服务器未安装 `gpg` 或仓库配置的 `gpg.program` 不可执行。
    RemoteGpgUnavailable {
        /// 远端进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 服务器上的 `gpg` 版本低于最低要求 `2.1.0`。
    RemoteGpgOutdated {
        /// 探测到的远端 GnuPG 版本号。
        version: GnuPgVersion,
    },

    /// 向服务器导入私钥或核对远端签名私钥失败。
    RemoteImportFailed {
        /// 远端进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 远端私钥已确认导入，但写入 `ultimate` 信任度失败。
    RemoteTrustFailed {
        /// 远端进程退出码（若有）。
        exit_code: Option<i32>,
    },

    /// 操作被协作取消。
    Cancelled,
}

impl fmt::Display for GpgKeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput { reason } => write!(formatter, "invalid GPG input ({reason:?})"),

            Self::LocalGpgNotFound => formatter.write_str("local gpg program not found"),

            Self::InvalidConfiguredLocalGpg { program } => {
                write!(
                    formatter,
                    "configured local gpg program is invalid: {program}"
                )
            }

            Self::LocalGpgOutdated { program, version } => {
                write!(
                    formatter,
                    "local gpg program {program} version {version} is below {}",
                    GnuPgVersion::MINIMUM
                )
            }

            Self::GenerationFailed { exit_code } => {
                format_with_exit_code(formatter, "failed to generate GPG key", *exit_code)
            }

            Self::ExportFailed { exit_code } => {
                format_with_exit_code(formatter, "failed to export GPG secret key", *exit_code)
            }

            Self::RemoteUnavailable => {
                formatter.write_str("remote repository connection unavailable")
            }

            Self::RemoteGpgUnavailable { exit_code } => {
                format_with_exit_code(formatter, "remote gpg program unavailable", *exit_code)
            }

            Self::RemoteGpgOutdated { version } => {
                write!(
                    formatter,
                    "remote gpg version {version} is below {}",
                    GnuPgVersion::MINIMUM
                )
            }

            Self::RemoteImportFailed { exit_code } => {
                format_with_exit_code(formatter, "failed to import GPG key to remote", *exit_code)
            }

            Self::RemoteTrustFailed { exit_code } => format_with_exit_code(
                formatter,
                "failed to configure remote GPG key trust",
                *exit_code,
            ),

            Self::Cancelled => formatter.write_str("GPG key operation cancelled"),
        }
    }
}

impl std::error::Error for GpgKeyError {}

/// 校验姓名、邮箱与可选口令，防止 GnuPG 批处理参数注入与首尾空白歧义。
pub fn validate_gpg_key_input(
    name: &str,
    email: &str,
    passphrase: &SecretBytes,
) -> Result<ValidatedGpgKeyInput, GpgKeyError> {
    if name
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '<' | '>'))
    {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::InvalidNameCharacters,
        });
    }

    let trimmed_name = name.trim();

    if trimmed_name.is_empty() {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::EmptyName,
        });
    }

    if email
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '<' | '>'))
    {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::InvalidEmailFormat,
        });
    }

    let trimmed_email = email.trim();

    if trimmed_email.is_empty() {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::EmptyEmail,
        });
    }

    if trimmed_email.chars().any(char::is_whitespace) {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::InvalidEmailFormat,
        });
    }

    let Some((local_part, domain_part)) = trimmed_email.split_once('@') else {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::InvalidEmailFormat,
        });
    };

    if local_part.is_empty() || domain_part.is_empty() || domain_part.contains('@') {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::InvalidEmailFormat,
        });
    }

    validate_passphrase(passphrase)?;

    Ok(ValidatedGpgKeyInput {
        name: trimmed_name.to_owned(),
        email: trimmed_email.to_owned(),
    })
}

/// 校验口令是否合法：允许为空；非空时必须为 UTF-8，禁止控制字符及首尾空白。
fn validate_passphrase(passphrase: &SecretBytes) -> Result<(), GpgKeyError> {
    if passphrase.is_empty() {
        return Ok(());
    }

    let Ok(text) = std::str::from_utf8(passphrase.as_slice()) else {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::InvalidPassphraseCharacters,
        });
    };

    if text.chars().any(char::is_control) {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::InvalidPassphraseCharacters,
        });
    }

    if text.trim() != text {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::PassphraseEdgeWhitespace,
        });
    }

    Ok(())
}

/// 校验并规范化 GPG 主密钥指纹（至少 40 位十六进制字符，统一转为大写）。
fn validate_fingerprint(fingerprint: &str) -> Result<String, GpgKeyError> {
    if fingerprint.len() < 40 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::InvalidFingerprint,
        });
    }

    Ok(fingerprint.to_ascii_uppercase())
}

/// 根据校验后的请求在受控 `SecretBytes` 中一次性拼装 GnuPG 批处理生成脚本，避免扩容拷贝明文口令。
pub fn build_gpg_batch_script(request: &CreateGpgKeyRequest) -> Result<SecretBytes, GpgKeyError> {
    let validated = validate_gpg_key_input(&request.name, &request.email, &request.passphrase)?;

    let algorithm_section = match request.algorithm {
        GpgKeyAlgorithm::Rsa4096 => "Key-Type: RSA\nKey-Length: 4096\nKey-Usage: sign\n",
        GpgKeyAlgorithm::Ed25519 => "Key-Type: EDDSA\nKey-Curve: ed25519\nKey-Usage: sign\n",
    };

    let expire_value = request.expiration.gpg_value();

    let protection_len = if request.passphrase.is_empty() {
        "%no-protection\n".len()
    } else {
        "Passphrase: ".len() + request.passphrase.len() + 1
    };

    let total_len = algorithm_section.len()
        + "Name-Real: ".len()
        + validated.name.len()
        + 1
        + "Name-Email: ".len()
        + validated.email.len()
        + 1
        + "Expire-Date: ".len()
        + expire_value.len()
        + 1
        + protection_len
        + "%commit\n".len();

    let mut script = SecretBytes::with_capacity(total_len);
    script.extend_from_slice(algorithm_section.as_bytes());
    script.extend_from_slice(b"Name-Real: ");
    script.extend_from_slice(validated.name.as_bytes());
    script.extend_from_slice(b"\nName-Email: ");
    script.extend_from_slice(validated.email.as_bytes());
    script.extend_from_slice(b"\nExpire-Date: ");
    script.extend_from_slice(expire_value.as_bytes());
    script.extend_from_slice(b"\n");

    if request.passphrase.is_empty() {
        script.extend_from_slice(b"%no-protection\n");
    } else {
        script.extend_from_slice(b"Passphrase: ");
        script.extend_from_slice(request.passphrase.as_slice());
        script.extend_from_slice(b"\n");
    }

    script.extend_from_slice(b"%commit\n");
    Ok(script)
}

/// 从 `gpg --status-fd 1 --gen-key` 的标准输出解析 `[GNUPG:] KEY_CREATED (P|B) <FPR>` 主密钥指纹。
pub fn parse_key_created_fingerprint(stdout: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stdout);

    for line in text.split(['\r', '\n']) {
        let Some(rest) = line.strip_prefix("[GNUPG:] KEY_CREATED ") else {
            continue;
        };

        let mut fields = rest.split_ascii_whitespace();
        let key_type = fields.next()?;
        let fingerprint = fields.next()?;

        if !matches!(key_type, "P" | "B") {
            continue;
        }

        if fingerprint.len() >= 40 && fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Some(fingerprint.to_ascii_uppercase());
        }
    }

    None
}

/// 解析 `git config -z --type=path --get-regexp '^gpg\.(openpgp\.)?program$'` 输出，按出现顺序应用末项覆盖（空值或纯空白清除生效值）。
pub fn parse_effective_gpg_program(output: &[u8]) -> Option<String> {
    let mut selected = None;

    for record in output.split(|&byte| byte == 0) {
        if record.is_empty() {
            continue;
        }

        let (key, value) = match record.iter().position(|&byte| byte == b'\n') {
            Some(newline_pos) => (&record[..newline_pos], &record[newline_pos + 1..]),
            None => (record, &[][..]),
        };

        if !matches!(key, b"gpg.program" | b"gpg.openpgp.program") {
            continue;
        }

        let text = String::from_utf8_lossy(value).trim().to_owned();
        selected = (!text.is_empty()).then_some(text);
    }

    selected
}

/// 编码发送给远端包装器 `import-gpg-key` 的纯内存二进制载荷 `[pass_len:u32BE][passphrase][secret_key]`。
pub fn encode_remote_import_payload(
    passphrase: &SecretBytes,
    secret_key: &SecretBytes,
) -> Result<SecretBytes, GpgKeyError> {
    if secret_key.is_empty() {
        return Err(GpgKeyError::ExportFailed { exit_code: None });
    }

    let pass_len = u32::try_from(passphrase.len())
        .map_err(|_| GpgKeyError::ExportFailed { exit_code: None })?;

    let total_len = 4usize
        .checked_add(passphrase.len())
        .and_then(|value| value.checked_add(secret_key.len()))
        .ok_or(GpgKeyError::ExportFailed { exit_code: None })?;

    if total_len > REMOTE_IMPORT_PAYLOAD_LIMIT {
        return Err(GpgKeyError::ExportFailed { exit_code: None });
    }

    let mut payload = SecretBytes::with_capacity(total_len);
    payload.extend_from_slice(&pass_len.to_be_bytes());
    payload.extend_from_slice(passphrase.as_slice());
    payload.extend_from_slice(secret_key.as_slice());
    Ok(payload)
}

/// 读取当前仓库生效的 `gpg.openpgp.program` 或 `gpg.program` 路径（由 Git `--type=path` 展开 `~`）。
pub async fn effective_gpg_program(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Option<String>, WorkingCopyServiceError> {
    // 参数顺序与 `is_git_read_only` 白名单严格一致，确保按纯只读查询执行而不占仓库写锁。
    let args = vec![
        "config".to_owned(),
        "-z".to_owned(),
        "--type=path".to_owned(),
        "--get-regexp".to_owned(),
        GPG_PROGRAM_CONFIG_PATTERN.to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner.execute(&args, None, &options, None, cancel).await?;

    Ok(parse_effective_gpg_program(&result.stdout))
}

/// 统一探测本机可用的 GPG 程序与版本：显式配置时仅校验该程序，否则按搜索目录依次查找 `gpg` 与 `gpg2`。
pub async fn resolve_local_gpg(
    configured_program: Option<&str>,
    search_paths: &[String],
    cancel: &CancelToken,
) -> LocalGpgAvailability {
    if cancel.is_cancelled() {
        return LocalGpgAvailability::NotFound;
    }

    let pathext = std::env::var("PATHEXT").ok();

    if let Some(configured) = configured_program
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let Some(resolved_path) =
            resolve_executable_in_dirs(configured, search_paths, pathext.as_deref())
        else {
            return LocalGpgAvailability::InvalidConfiguredProgram {
                program: configured.to_owned(),
            };
        };

        let resolved_str = resolved_path.to_string_lossy().into_owned();
        let version = gnu_pg_version(&resolved_str, cancel).await;

        if cancel.is_cancelled() {
            return LocalGpgAvailability::NotFound;
        }

        let Some(version) = version else {
            return LocalGpgAvailability::InvalidConfiguredProgram {
                program: configured.to_owned(),
            };
        };

        if version < GnuPgVersion::MINIMUM {
            return LocalGpgAvailability::Outdated {
                program: resolved_str,
                version,
            };
        }

        return LocalGpgAvailability::Available {
            program: resolved_str,
            version,
        };
    }

    let mut visited = HashSet::new();
    let mut first_outdated: Option<(String, GnuPgVersion)> = None;

    for directory in search_paths {
        if directory.is_empty() {
            continue;
        }

        for name in ["gpg", "gpg2"] {
            if cancel.is_cancelled() {
                return LocalGpgAvailability::NotFound;
            }

            let Some(candidate) = resolve_executable_in_dirs(
                name,
                std::slice::from_ref(directory),
                pathext.as_deref(),
            ) else {
                continue;
            };

            if !visited.insert(candidate.clone()) {
                continue;
            }

            let candidate_str = candidate.to_string_lossy().into_owned();
            let version = gnu_pg_version(&candidate_str, cancel).await;

            if cancel.is_cancelled() {
                return LocalGpgAvailability::NotFound;
            }

            if let Some(version) = version {
                if version >= GnuPgVersion::MINIMUM {
                    return LocalGpgAvailability::Available {
                        program: candidate_str,
                        version,
                    };
                }

                if first_outdated.is_none() {
                    first_outdated = Some((candidate_str, version));
                }
            }
        }
    }

    if cancel.is_cancelled() {
        return LocalGpgAvailability::NotFound;
    }

    match first_outdated {
        Some((program, version)) => LocalGpgAvailability::Outdated { program, version },
        None => LocalGpgAvailability::NotFound,
    }
}

/// 在本机钥匙环中以纯内存批处理方式生成签名专用 GPG 主密钥，并返回对应的 `SigningKey` 记录。
pub async fn create_local_gpg_key(
    request: CreateGpgKeyRequest,
    configured_program: Option<&str>,
    search_paths: &[String],
    cancel: &CancelToken,
) -> Result<SigningKey, GpgKeyError> {
    if cancel.is_cancelled() {
        return Err(GpgKeyError::Cancelled);
    }

    let validated = validate_gpg_key_input(&request.name, &request.email, &request.passphrase)?;
    let batch_script = build_gpg_batch_script(&request)?;

    let program = resolve_usable_local_gpg(configured_program, search_paths, cancel).await?;

    emit_diagnostic(
        DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Info,
        "开始在本机生成 GPG 签名密钥",
        &[
            DiagnosticEntry {
                label: "operation".to_owned(),
                value: DiagnosticField::Public("create-gpg-key".to_owned()),
            },
            DiagnosticEntry {
                label: "program".to_owned(),
                value: DiagnosticField::Private(program.clone()),
            },
        ],
    );

    let process_request = LocalProcessRequest {
        executable: program.clone(),
        arguments: vec![
            "--batch".to_owned(),
            "--no-tty".to_owned(),
            "--pinentry-mode".to_owned(),
            "loopback".to_owned(),
            "--status-fd".to_owned(),
            "1".to_owned(),
            "--gen-key".to_owned(),
        ],
        working_directory: None,
        environment: ProcessEnvironment::default(),
        stdin: ProcessStdin::PipedSecret(batch_script),
        output_mode: OutputMode::Buffered,
        stdout_limit: DEFAULT_STDOUT_LIMIT,
        stderr_limit: DEFAULT_STDERR_LIMIT,
        cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
    };

    let result = execute_local_process(process_request, cancel.clone(), None).await;

    if result.is_cancelled || cancel.is_cancelled() {
        emit_gpg_failure("create-gpg-key", "cancelled", None);
        return Err(GpgKeyError::Cancelled);
    }

    if result.failure_kind != ProcessFailureKind::None {
        emit_gpg_failure("create-gpg-key", "process-io", None);
        return Err(GpgKeyError::GenerationFailed { exit_code: None });
    }

    let exit_code = match result.termination {
        Some(ProcessTerminationStatus::Exited(code)) => Some(code),
        Some(ProcessTerminationStatus::Signaled(signal)) => Some(128 + signal),
        None => None,
    };

    if exit_code != Some(0) {
        emit_gpg_failure("create-gpg-key", "command-failed", exit_code);
        return Err(GpgKeyError::GenerationFailed { exit_code });
    }

    let Some(fingerprint) = parse_key_created_fingerprint(&result.stdout) else {
        emit_gpg_failure("create-gpg-key", "missing-fingerprint", exit_code);
        return Err(GpgKeyError::GenerationFailed { exit_code });
    };

    // 使用同一 `gpg` 程序查询刚生成指纹的完整密钥记录，确保 UID 与指纹与钥匙环完全一致。
    let queried = query_local_signing_key_by_fingerprint(&program, &fingerprint, cancel).await;

    let signing_key = queried.unwrap_or_else(|| SigningKey {
        format: SigningFormat::OpenPgp,
        value: fingerprint.clone(),
        fingerprint,
        signer: Some(format!("{} <{}>", validated.name, validated.email)),
        comment: None,
    });

    emit_diagnostic(
        DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Info,
        "本机 GPG 签名密钥已生成",
        &[DiagnosticEntry {
            label: "operation".to_owned(),
            value: DiagnosticField::Public("create-gpg-key".to_owned()),
        }],
    );

    Ok(signing_key)
}

/// 从本机 GPG 钥匙环以纯内存方式导出指定指纹的私钥，口令仅经匿名管道 `--passphrase-fd 0` 送入。
pub async fn export_local_gpg_secret_key(
    program: &str,
    fingerprint: &str,
    passphrase: &SecretBytes,
    cancel: &CancelToken,
) -> Result<SecretBytes, GpgKeyError> {
    if cancel.is_cancelled() {
        return Err(GpgKeyError::Cancelled);
    }

    let normalized_fpr = validate_fingerprint(fingerprint)?;
    validate_passphrase(passphrase)?;

    let mut arguments = vec![
        "--batch".to_owned(),
        "--no-tty".to_owned(),
        "--pinentry-mode".to_owned(),
        "loopback".to_owned(),
    ];

    let stdin = if passphrase.is_empty() {
        ProcessStdin::None
    } else {
        arguments.push("--passphrase-fd".to_owned());
        arguments.push("0".to_owned());

        let mut pass_line = SecretBytes::with_capacity(passphrase.len() + 1);
        pass_line.extend_from_slice(passphrase.as_slice());
        pass_line.extend_from_slice(b"\n");
        ProcessStdin::PipedSecret(pass_line)
    };

    arguments.push("--export-secret-keys".to_owned());
    arguments.push(normalized_fpr);

    let process_request = LocalProcessRequest {
        executable: program.to_owned(),
        arguments,
        working_directory: None,
        environment: ProcessEnvironment::default(),
        stdin,
        output_mode: OutputMode::Buffered,
        stdout_limit: REMOTE_IMPORT_PAYLOAD_LIMIT,
        stderr_limit: DEFAULT_STDERR_LIMIT,
        cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
    };

    let result = execute_local_process(process_request, cancel.clone(), None).await;

    // 立即将导出字节纳入 `SecretBytes` 托管，确保任何错误早退分支都自动擦零。
    let exported = SecretBytes::new(result.stdout);

    if result.is_cancelled || cancel.is_cancelled() {
        emit_gpg_failure("export-gpg-key", "cancelled", None);
        return Err(GpgKeyError::Cancelled);
    }

    if result.failure_kind != ProcessFailureKind::None {
        emit_gpg_failure("export-gpg-key", "process-io", None);
        return Err(GpgKeyError::ExportFailed { exit_code: None });
    }

    let exit_code = match result.termination {
        Some(ProcessTerminationStatus::Exited(code)) => Some(code),
        Some(ProcessTerminationStatus::Signaled(signal)) => Some(128 + signal),
        None => None,
    };

    if exit_code != Some(0) {
        emit_gpg_failure("export-gpg-key", "command-failed", exit_code);
        return Err(GpgKeyError::ExportFailed { exit_code });
    }

    if exported.is_empty() {
        emit_gpg_failure("export-gpg-key", "empty-export", exit_code);
        return Err(GpgKeyError::ExportFailed { exit_code });
    }

    Ok(exported)
}

/// 预检远端服务器仓库生效的 GPG 程序是否可执行且满足最低版本要求（`>= 2.1.0`）。
pub async fn check_remote_gpg(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<GnuPgVersion, GpgKeyError> {
    if cancel.is_cancelled() {
        return Err(GpgKeyError::Cancelled);
    }

    let Some(remote) = runner.remote() else {
        return Err(GpgKeyError::RemoteUnavailable);
    };

    let repo_path = remote
        .repository()
        .map(|info| info.path)
        .unwrap_or_else(|| runner.location().path().to_owned());

    let result = match remote.check_remote_gpg(&repo_path, cancel).await {
        Ok(result) => result,

        Err(SshOperationError::Cancelled(_)) => {
            emit_gpg_failure("check-remote-gpg", "cancelled", None);
            return Err(GpgKeyError::Cancelled);
        }

        Err(SshOperationError::Connection(_)) => {
            emit_gpg_failure("check-remote-gpg", "connection-unavailable", None);
            return Err(GpgKeyError::RemoteUnavailable);
        }

        Err(SshOperationError::CommandFailed(res)) => {
            emit_gpg_failure("check-remote-gpg", "command-failed", res.exit_code());
            return Err(GpgKeyError::RemoteGpgUnavailable {
                exit_code: res.exit_code(),
            });
        }

        Err(_) => {
            emit_gpg_failure("check-remote-gpg", "io-failed", None);
            return Err(GpgKeyError::RemoteGpgUnavailable { exit_code: None });
        }
    };

    let Some(version) = parse_gpg_version(&result.stdout) else {
        emit_gpg_failure("check-remote-gpg", "invalid-version", result.exit_code());
        return Err(GpgKeyError::RemoteGpgUnavailable {
            exit_code: result.exit_code(),
        });
    };

    if version < GnuPgVersion::MINIMUM {
        emit_gpg_failure("check-remote-gpg", "outdated", result.exit_code());
        return Err(GpgKeyError::RemoteGpgOutdated { version });
    }

    Ok(version)
}

/// 预检远端 GPG 后，从本机导出私钥并经加密 SSH 通道导入远端 GPG 钥匙环及写入 `ultimate` 信任度。
pub async fn import_gpg_key_to_remote(
    runner: &GitRunner,
    fingerprint: &str,
    passphrase: SecretBytes,
    configured_local_program: Option<&str>,
    local_search_paths: &[String],
    cancel: CancelToken,
) -> Result<(), GpgKeyError> {
    if cancel.is_cancelled() {
        return Err(GpgKeyError::Cancelled);
    }

    let normalized_fpr = validate_fingerprint(fingerprint)?;
    validate_passphrase(&passphrase)?;

    // 阶段 1：先确认远端连接与远端 GPG 满足最低版本要求。
    check_remote_gpg(runner, cancel.clone()).await?;

    let Some(remote) = runner.remote() else {
        return Err(GpgKeyError::RemoteUnavailable);
    };

    let repo_path = remote
        .repository()
        .map(|info| info.path)
        .unwrap_or_else(|| runner.location().path().to_owned());

    // 阶段 2：定位本机 GPG 并导出私钥到受控擦零内存。
    let local_program =
        resolve_usable_local_gpg(configured_local_program, local_search_paths, &cancel).await?;

    let secret_key =
        export_local_gpg_secret_key(&local_program, &normalized_fpr, &passphrase, &cancel).await?;

    let payload = encode_remote_import_payload(&passphrase, &secret_key)?;
    drop(secret_key);

    emit_diagnostic(
        DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Info,
        "开始将 GPG 签名密钥导入远端服务器",
        &[
            DiagnosticEntry {
                label: "operation".to_owned(),
                value: DiagnosticField::Public("import-gpg-key".to_owned()),
            },
            DiagnosticEntry {
                label: "host".to_owned(),
                value: DiagnosticField::Private(remote.host().to_owned()),
            },
        ],
    );

    // 阶段 3：经 SSH 复用通道以 `SshStdin::SecretBytes` 传输载荷至远端包装器完成导入、核对与信任度配置。
    match remote
        .import_remote_gpg_key(&repo_path, &normalized_fpr, payload, cancel)
        .await
    {
        Ok(_) => {
            emit_diagnostic(
                DIAGNOSTIC_CATEGORY,
                DiagnosticLevel::Info,
                "已将 GPG 签名密钥导入远端服务器",
                &[DiagnosticEntry {
                    label: "operation".to_owned(),
                    value: DiagnosticField::Public("import-gpg-key".to_owned()),
                }],
            );

            Ok(())
        }

        Err(SshOperationError::Cancelled(_)) => {
            emit_gpg_failure("import-gpg-key", "cancelled", None);
            Err(GpgKeyError::Cancelled)
        }

        Err(SshOperationError::Connection(_)) => {
            emit_gpg_failure("import-gpg-key", "connection-unavailable", None);
            Err(GpgKeyError::RemoteUnavailable)
        }

        Err(SshOperationError::CommandFailed(res)) => {
            let exit_code = res.exit_code();

            if parse_remote_gpg_stage(&res.stdout) == Some(REMOTE_STAGE_TRUST_FAILED) {
                emit_gpg_failure("import-gpg-key", "trust-failed", exit_code);
                return Err(GpgKeyError::RemoteTrustFailed { exit_code });
            }

            emit_gpg_failure("import-gpg-key", "command-failed", exit_code);
            Err(GpgKeyError::RemoteImportFailed { exit_code })
        }

        Err(SshOperationError::OutputLimitExceeded(res)) => {
            emit_gpg_failure("import-gpg-key", "output-limit-exceeded", res.exit_code());
            Err(GpgKeyError::RemoteImportFailed {
                exit_code: res.exit_code(),
            })
        }

        Err(SshOperationError::IoFailed { result, .. }) => {
            emit_gpg_failure("import-gpg-key", "io-failed", result.exit_code());
            Err(GpgKeyError::RemoteImportFailed {
                exit_code: result.exit_code(),
            })
        }
    }
}

/// 仅对已导入远端服务器的指定指纹执行私钥核对并幂等写入 `ultimate` 信任度，不重新导出或重传私钥。
pub async fn trust_remote_gpg_key(
    runner: &GitRunner,
    fingerprint: &str,
    cancel: CancelToken,
) -> Result<(), GpgKeyError> {
    if cancel.is_cancelled() {
        return Err(GpgKeyError::Cancelled);
    }

    let normalized_fpr = validate_fingerprint(fingerprint)?;

    // 预检远端连接与 GPG 版本。
    check_remote_gpg(runner, cancel.clone()).await?;

    let Some(remote) = runner.remote() else {
        return Err(GpgKeyError::RemoteUnavailable);
    };

    let repo_path = remote
        .repository()
        .map(|info| info.path)
        .unwrap_or_else(|| runner.location().path().to_owned());

    emit_diagnostic(
        DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Info,
        "开始为远端服务器 GPG 签名密钥配置信任度",
        &[
            DiagnosticEntry {
                label: "operation".to_owned(),
                value: DiagnosticField::Public("trust-gpg-key".to_owned()),
            },
            DiagnosticEntry {
                label: "host".to_owned(),
                value: DiagnosticField::Private(remote.host().to_owned()),
            },
        ],
    );

    match remote
        .trust_remote_gpg_key(&repo_path, &normalized_fpr, cancel)
        .await
    {
        Ok(_) => {
            emit_diagnostic(
                DIAGNOSTIC_CATEGORY,
                DiagnosticLevel::Info,
                "已为远端服务器 GPG 签名密钥配置信任度",
                &[DiagnosticEntry {
                    label: "operation".to_owned(),
                    value: DiagnosticField::Public("trust-gpg-key".to_owned()),
                }],
            );

            Ok(())
        }

        Err(SshOperationError::Cancelled(_)) => {
            emit_gpg_failure("trust-gpg-key", "cancelled", None);
            Err(GpgKeyError::Cancelled)
        }

        Err(SshOperationError::Connection(_)) => {
            emit_gpg_failure("trust-gpg-key", "connection-unavailable", None);
            Err(GpgKeyError::RemoteUnavailable)
        }

        Err(SshOperationError::CommandFailed(res)) => {
            let exit_code = res.exit_code();

            if parse_remote_gpg_stage(&res.stdout) == Some(REMOTE_STAGE_KEY_MISSING) {
                emit_gpg_failure("trust-gpg-key", "key-missing", exit_code);
                return Err(GpgKeyError::RemoteImportFailed { exit_code });
            }

            emit_gpg_failure("trust-gpg-key", "command-failed", exit_code);
            Err(GpgKeyError::RemoteTrustFailed { exit_code })
        }

        Err(SshOperationError::OutputLimitExceeded(res)) => {
            emit_gpg_failure("trust-gpg-key", "output-limit-exceeded", res.exit_code());
            Err(GpgKeyError::RemoteTrustFailed {
                exit_code: res.exit_code(),
            })
        }

        Err(SshOperationError::IoFailed { result, .. }) => {
            emit_gpg_failure("trust-gpg-key", "io-failed", result.exit_code());
            Err(GpgKeyError::RemoteTrustFailed {
                exit_code: result.exit_code(),
            })
        }
    }
}

/// 从远端包装器 stdout 解析受控的 `SPOOKY_GPG_STAGE=<VALUE>` 单行阶段标记。
fn parse_remote_gpg_stage(stdout: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(stdout).ok()?;

    for line in text.split(['\r', '\n']) {
        if let Some(stage) = line.strip_prefix(REMOTE_STAGE_PREFIX) {
            return Some(stage);
        }
    }

    None
}

/// 按结构化退出码格式输出 GPG 错误说明，不拼入任何外部原始输出文本。
fn format_with_exit_code(
    formatter: &mut fmt::Formatter<'_>,
    message: &str,
    exit_code: Option<i32>,
) -> fmt::Result {
    match exit_code {
        Some(code) => write!(formatter, "{message} (exit code {code})"),
        None => formatter.write_str(message),
    }
}

/// 按 `resolve_local_gpg` 规则解析满足最低版本要求的本机 GPG 路径，否则返回结构化错误。
async fn resolve_usable_local_gpg(
    configured_program: Option<&str>,
    search_paths: &[String],
    cancel: &CancelToken,
) -> Result<String, GpgKeyError> {
    if cancel.is_cancelled() {
        return Err(GpgKeyError::Cancelled);
    }

    let availability = resolve_local_gpg(configured_program, search_paths, cancel).await;

    if cancel.is_cancelled() {
        return Err(GpgKeyError::Cancelled);
    }

    match availability {
        LocalGpgAvailability::Available { program, .. } => Ok(program),

        LocalGpgAvailability::NotFound => Err(GpgKeyError::LocalGpgNotFound),

        LocalGpgAvailability::InvalidConfiguredProgram { program } => {
            Err(GpgKeyError::InvalidConfiguredLocalGpg { program })
        }

        LocalGpgAvailability::Outdated { program, version } => {
            Err(GpgKeyError::LocalGpgOutdated { program, version })
        }
    }
}

/// 用指定本机 `gpg` 程序查询单个指纹的 `SigningKey` 记录。
async fn query_local_signing_key_by_fingerprint(
    program: &str,
    fingerprint: &str,
    cancel: &CancelToken,
) -> Option<SigningKey> {
    let request = LocalProcessRequest {
        executable: program.to_owned(),
        arguments: vec![
            "--batch".to_owned(),
            "--no-tty".to_owned(),
            "--no-auto-check-trustdb".to_owned(),
            "--with-colons".to_owned(),
            "--with-fingerprint".to_owned(),
            "--list-secret-keys".to_owned(),
            fingerprint.to_owned(),
        ],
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

    parse_secret_keys(&result.stdout)
        .into_iter()
        .find(|key| key.fingerprint.eq_ignore_ascii_case(fingerprint))
}

/// 记录隐私安全的 GPG 操作失败诊断日志（仅含公开操作名、错误类别与可选退出码）。
fn emit_gpg_failure(operation: &str, error_kind: &str, exit_code: Option<i32>) {
    let mut fields = vec![
        DiagnosticEntry {
            label: "operation".to_owned(),
            value: DiagnosticField::Public(operation.to_owned()),
        },
        DiagnosticEntry {
            label: "error_kind".to_owned(),
            value: DiagnosticField::Public(error_kind.to_owned()),
        },
    ];

    if let Some(code) = exit_code {
        fields.push(DiagnosticEntry {
            label: "exit_code".to_owned(),
            value: DiagnosticField::Public(code.to_string()),
        });
    }

    emit_diagnostic(
        DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "GPG 签名密钥操作失败",
        &fields,
    );
}
