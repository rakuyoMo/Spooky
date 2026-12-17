//! 提交与附注标签的签名解析、`cat-file --batch` 签名头检查及跨平台验签执行入口。

use std::collections::HashMap;
use std::path::Path;

use memchr::{memchr, memmem};
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::callback::git_config_path_value;
use crate::git::{
    GitCommandResult, GitExecutionOptions, GitRunner, LOG_OPTIONS, is_valid_object_id,
};
use crate::process::EnvOverride;
use crate::process::platform::current_platform;
use crate::runtime::CancelToken;
use crate::ssh::{SshError, SshErrorKind};

use super::HistoryError;
use super::commit::roots_input;

/// 与 `parse_commit_signatures` 配套的 `git log` 格式：哈希、状态、签名者、密钥、主指纹与签名指纹。
pub const COMMIT_SIGNATURE_FORMAT: &str = "--format=tformat:%H%x00%G?%x00%GS%x00%GK%x00%GP%x00%GF";

/// 签名的校验结果，字符表示对应 Git `%G?` 的单字母代号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignatureStatus {
    /// 签名有效且密钥受信任（`G`）。
    Good,

    /// 签名与内容对不上（`B`）。
    Bad,

    /// 签名有效，但密钥的可信度未知，或 SSH 密钥不在 allowed signers 里（`U`）。
    UnknownValidity,

    /// 签名有效但已过期（`X`）。
    ExpiredSignature,

    /// 签名有效但签名密钥已过期（`Y`）。
    ExpiredKey,

    /// 签名有效但签名密钥已吊销（`R`）。
    RevokedKey,

    /// 带签名但无法校验，如缺少公钥、未配置 allowed signers 或找不到签名程序（`E`）。
    CannotCheck,

    /// 没有签名（`N`）。
    Unsigned,
}

impl SignatureStatus {
    /// 从 Git `%G?` 输出字符解析签名状态。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "G" => Some(Self::Good),
            "B" => Some(Self::Bad),
            "U" => Some(Self::UnknownValidity),
            "X" => Some(Self::ExpiredSignature),
            "Y" => Some(Self::ExpiredKey),
            "R" => Some(Self::RevokedKey),
            "E" => Some(Self::CannotCheck),
            "N" => Some(Self::Unsigned),
            _ => None,
        }
    }

    /// 返回与 Git `%G?` 及 Swift `SignatureStatus.rawValue` 一致的单字母代号。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Good => "G",
            Self::Bad => "B",
            Self::UnknownValidity => "U",
            Self::ExpiredSignature => "X",
            Self::ExpiredKey => "Y",
            Self::RevokedKey => "R",
            Self::CannotCheck => "E",
            Self::Unsigned => "N",
        }
    }
}

/// 提交或附注标签的签名：状态、签名者与密钥指纹。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSignature {
    /// 校验结果。
    pub status: SignatureStatus,

    /// 签名者：OpenPGP 为用户 ID，SSH 为 allowed signers 匹配的身份；取不到时为空。
    pub signer: String,

    /// 签名所用的密钥：OpenPGP 为密钥 ID，SSH 为密钥指纹。
    pub key: String,

    /// OpenPGP 主密钥的指纹；SSH 签名为空。
    pub primary_fingerprint: String,

    /// 签名所用密钥的指纹：OpenPGP 为子密钥指纹，SSH 为 `SHA256:` 开头的指纹；取不到时为空。
    pub fingerprint: String,
}

impl CommitSignature {
    /// 仅指定校验状态创建签名记录，其余字段置空。
    pub fn with_status(status: SignatureStatus) -> Self {
        Self {
            status,
            signer: String::new(),
            key: String::new(),
            primary_fingerprint: String::new(),
            fingerprint: String::new(),
        }
    }

    /// 是否为 SSH 签名（Git 给出的指纹以 `SHA256:` 开头）。
    pub fn is_ssh(&self) -> bool {
        self.fingerprint.starts_with("SHA256:")
    }

    /// 界面显示的短标识：OpenPGP 取主密钥指纹、SSH 取 SHA-256 指纹的末 8 个字符；缺值时为 `None`。
    pub fn short_key_id(&self) -> Option<&str> {
        let source = if self.is_ssh() {
            &self.fingerprint
        } else {
            &self.primary_fingerprint
        };

        if source.is_empty() {
            return None;
        }

        let start = source
            .char_indices()
            .rev()
            .nth(7)
            .map_or(0, |(index, _)| index);

        Some(&source[start..])
    }

    /// 签名者为 “姓名 <邮箱>” 时拆出的姓名；SSH 签名者只有一个身份，没有姓名。
    pub fn name(&self) -> Option<&str> {
        self.identity().map(|(name, _)| name)
    }

    /// 签名者为 “姓名 <邮箱>” 时拆出的邮箱。
    pub fn email(&self) -> Option<&str> {
        self.identity().map(|(_, email)| email)
    }

    /// 按最后一组尖括号拆开签名者。
    fn identity(&self) -> Option<(&str, &str)> {
        let without_close = self.signer.strip_suffix('>')?;
        let open = without_close.rfind(" <")?;
        let name = without_close[..open].trim();
        let email = &without_close[open + 2..];

        if name.is_empty() || email.is_empty() {
            return None;
        }

        Some((name, email))
    }
}

/// `cat-file --batch` 读出的单个 Git 对象原始内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitObject {
    /// 对象完整哈希。
    pub id: String,

    /// 对象原始内容字节。
    pub content: Vec<u8>,
}

/// 解析 `COMMIT_SIGNATURE_FORMAT` 的输出，每个提交六个 NUL 字段。
pub fn parse_commit_signatures(
    data: &[u8],
) -> Result<HashMap<String, CommitSignature>, HistoryError> {
    if data.is_empty() {
        return Ok(HashMap::new());
    }

    if data.last() != Some(&0) {
        return Err(HistoryError::MalformedOutput("signature".to_owned()));
    }

    let body = &data[..data.len() - 1];

    let fields: Vec<String> = body
        .split(|&byte| byte == 0)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect();

    if !fields.len().is_multiple_of(6) {
        return Err(HistoryError::MalformedOutput("signature".to_owned()));
    }

    let mut signatures = HashMap::with_capacity(fields.len() / 6);

    for chunk in fields.as_chunks::<6>().0 {
        let id = &chunk[0];

        let Some(status) = SignatureStatus::parse(&chunk[1]) else {
            return Err(HistoryError::MalformedOutput("signature".to_owned()));
        };

        if !is_valid_object_id(id) {
            return Err(HistoryError::MalformedOutput("signature".to_owned()));
        }

        signatures.insert(
            id.clone(),
            CommitSignature {
                status,
                signer: chunk[2].clone(),
                key: chunk[3].clone(),
                primary_fingerprint: chunk[4].clone(),
                fingerprint: chunk[5].clone(),
            },
        );
    }

    Ok(signatures)
}

/// 解析 `cat-file --batch` 输出：每条为 “哈希 类型 大小\n内容\n”；缺失对象为 “哈希 missing\n”。
pub fn parse_commit_objects(data: &[u8]) -> Result<Vec<CommitObject>, HistoryError> {
    let mut objects = Vec::new();
    let mut cursor = 0usize;

    while cursor < data.len() {
        let Some(rel_newline) = memchr(b'\n', &data[cursor..]) else {
            return Err(HistoryError::MalformedOutput("cat-file".to_owned()));
        };

        let newline = cursor + rel_newline;
        let header_str = String::from_utf8_lossy(&data[cursor..newline]);
        let header: Vec<&str> = header_str
            .split(' ')
            .filter(|part| !part.is_empty())
            .collect();

        cursor = newline + 1;

        if header.len() == 2 && header[1] == "missing" {
            continue;
        }

        if header.len() != 3 || !is_valid_object_id(header[0]) {
            return Err(HistoryError::MalformedOutput("cat-file".to_owned()));
        }

        let Ok(size) = header[2].parse::<usize>() else {
            return Err(HistoryError::MalformedOutput("cat-file".to_owned()));
        };

        // 末尾必须紧跟一个换行字节，因此剩余长度必须严格大于 `size`。
        if data.len().saturating_sub(cursor) <= size {
            return Err(HistoryError::MalformedOutput("cat-file".to_owned()));
        }

        let end = cursor + size;

        if data[end] != b'\n' {
            return Err(HistoryError::MalformedOutput("cat-file".to_owned()));
        }

        objects.push(CommitObject {
            id: header[0].to_owned(),
            content: data[cursor..end].to_vec(),
        });

        cursor = end + 1;
    }

    Ok(objects)
}

/// 判断提交对象头部（第一个空行 `\n\n` 之前）是否带有 `gpgsig` 或 `gpgsig-sha256` 签名头。
pub fn has_signature_header(content: &[u8]) -> bool {
    let head = match memmem::find(content, b"\n\n") {
        Some(pos) => &content[..pos],
        None => content,
    };

    head.split(|&byte| byte == b'\n')
        .any(|line| line.starts_with(b"gpgsig ") || line.starts_with(b"gpgsig-sha256 "))
}

/// 解析 `git verify-tag --raw` 输出：OpenPGP 为 `[GNUPG:] ` 状态行，SSH 为 `ssh-keygen` 说明。
pub fn parse_tag_verification(result: &GitCommandResult) -> CommitSignature {
    let text = String::from_utf8_lossy(&result.stderr);

    if text.contains("[GNUPG:] ") {
        parse_openpgp_tag(&text)
    } else {
        parse_ssh_tag(&text)
    }
}

/// 批量校验提交签名；对 Git 报告 `Unsigned` 但对象带签名头的提交升级为 `CannotCheck`。
pub async fn verify_commit_signatures(
    runner: &GitRunner,
    commits: &[String],
    cancel: CancelToken,
) -> Result<HashMap<String, CommitSignature>, HistoryError> {
    if !commits.iter().all(|commit| is_valid_object_id(commit)) {
        return Err(HistoryError::InvalidQuery);
    }

    if commits.is_empty() {
        return Ok(HashMap::new());
    }

    let input = roots_input(commits);

    let mut args: Vec<String> = LOG_OPTIONS.iter().map(|opt| (*opt).to_owned()).collect();
    args.extend([
        "log".to_owned(),
        "--no-walk=unsorted".to_owned(),
        "--no-color".to_owned(),
        "--no-patch".to_owned(),
        "-z".to_owned(),
        COMMIT_SIGNATURE_FORMAT.to_owned(),
        "--stdin".to_owned(),
        "--".to_owned(),
    ]);

    let result = execute_with_gpg_wrapper(
        runner,
        &args,
        Some(&input),
        &GitExecutionOptions::default(),
        cancel.clone(),
    )
    .await?;

    let mut signatures = parse_commit_signatures(&result.stdout)?;

    let unsigned: Vec<String> = commits
        .iter()
        .filter(|commit| {
            signatures
                .get(*commit)
                .is_some_and(|sig| sig.status == SignatureStatus::Unsigned)
        })
        .cloned()
        .collect();

    if !unsigned.is_empty() {
        let cat_input = roots_input(&unsigned);
        let cat_args = vec!["cat-file".to_owned(), "--batch".to_owned()];

        let cat_output = runner
            .immutable_run(&cat_args, Some(&cat_input), cancel)
            .await?;

        for obj in parse_commit_objects(&cat_output)? {
            if has_signature_header(&obj.content) {
                signatures.insert(
                    obj.id,
                    CommitSignature::with_status(SignatureStatus::CannotCheck),
                );
            }
        }
    }

    Ok(signatures)
}

/// 校验单个附注标签签名；轻量标签与未签名附注标签记为 `Unsigned`。
pub async fn verify_tag_signature(
    runner: &GitRunner,
    reference: &str,
    cancel: CancelToken,
) -> Result<CommitSignature, HistoryError> {
    if !reference.starts_with("refs/tags/")
        || reference
            .chars()
            .any(|ch| get_general_category(ch) == GeneralCategory::Control)
    {
        return Err(HistoryError::InvalidQuery);
    }

    let args = vec![
        "verify-tag".to_owned(),
        "--raw".to_owned(),
        "--".to_owned(),
        reference.to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = execute_with_gpg_wrapper(runner, &args, None, &options, cancel).await?;
    Ok(parse_tag_verification(&result))
}

/// 为验签命令装配 GPG 包装器：远端直接执行，本机注入 `callback_executable` 与离线验签环境。
async fn execute_with_gpg_wrapper(
    runner: &GitRunner,
    arguments: &[String],
    input: Option<&[u8]>,
    options: &GitExecutionOptions,
    cancel: CancelToken,
) -> Result<GitCommandResult, HistoryError> {
    if runner.is_remote() {
        return Ok(runner
            .execute_with_local_env(arguments, input, options, &[], None, cancel)
            .await?);
    }

    let settings = runner.effective_local_settings();

    let callback_path = settings
        .callback_executable
        .as_deref()
        .filter(|path| !path.is_empty())
        .filter(|path| Path::new(path).is_file())
        .ok_or_else(|| HistoryError::Ssh(SshError::new(SshErrorKind::Deployment)))?;

    let mut wrapped_args = Vec::with_capacity(arguments.len() + 2);
    wrapped_args.push("-c".to_owned());
    wrapped_args.push(format!(
        "gpg.program={}",
        git_config_path_value(callback_path, current_platform())
    ));
    wrapped_args.extend(arguments.iter().cloned());

    let extra_env = [
        EnvOverride {
            key: "SPOOKY_CALLBACK_MODE".to_owned(),
            value: Some("gpg".to_owned()),
        },
        EnvOverride {
            key: "SPOOKY_GIT_EXECUTABLE".to_owned(),
            value: Some(settings.effective_git_executable().to_owned()),
        },
    ];

    Ok(runner
        .execute_with_local_env(&wrapped_args, input, options, &extra_env, None, cancel)
        .await?)
}

/// 解析标签验签的 OpenPGP `[GNUPG:] ` 状态行；好签名缺少信任行时按 `UnknownValidity` 处理。
fn parse_openpgp_tag(text: &str) -> CommitSignature {
    let mut status = SignatureStatus::CannotCheck;
    let mut signer = String::new();
    let mut key = String::new();
    let mut fingerprint = String::new();
    let mut primary_fingerprint = String::new();
    let mut trusted = false;

    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r');

        if !line.starts_with("[GNUPG:] ") {
            continue;
        }

        let parts: Vec<&str> = line.split(' ').collect();

        if parts.len() <= 1 {
            continue;
        }

        if let Some(mapped) = openpgp_status(parts[1])
            && parts.len() > 2
        {
            status = mapped;
            key = parts[2].to_owned();
            signer = if parts[1] == "ERRSIG" {
                String::new()
            } else {
                parts[3..].join(" ")
            };
        } else if parts[1] == "VALIDSIG" && parts.len() > 11 {
            fingerprint = parts[2].to_owned();
            primary_fingerprint = parts[11].to_owned();
        } else if matches!(
            parts[1],
            "TRUST_MARGINAL" | "TRUST_FULLY" | "TRUST_ULTIMATE"
        ) {
            trusted = true;
        }
    }

    if status == SignatureStatus::Good && !trusted {
        status = SignatureStatus::UnknownValidity;
    }

    CommitSignature {
        status,
        signer,
        key,
        primary_fingerprint,
        fingerprint,
    }
}

/// 映射 OpenPGP 状态关键字到 `SignatureStatus`。
fn openpgp_status(keyword: &str) -> Option<SignatureStatus> {
    match keyword {
        "GOODSIG" => Some(SignatureStatus::Good),
        "BADSIG" => Some(SignatureStatus::Bad),
        "EXPSIG" => Some(SignatureStatus::ExpiredSignature),
        "EXPKEYSIG" => Some(SignatureStatus::ExpiredKey),
        "REVKEYSIG" => Some(SignatureStatus::RevokedKey),
        "ERRSIG" => Some(SignatureStatus::CannotCheck),
        _ => None,
    }
}

/// 解析标签验签的 SSH `ssh-keygen` 输出。
fn parse_ssh_tag(text: &str) -> CommitSignature {
    let good_prefix = "Good \"git\" signature ";

    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r');

        if !line.starts_with(good_prefix) {
            continue;
        }

        let key = line
            .split(' ')
            .rfind(|part| !part.is_empty())
            .unwrap_or("")
            .to_owned();

        let rest = &line[good_prefix.len()..];

        if let Some(after_for) = rest.strip_prefix("for ")
            && let Some(with_pos) = after_for.rfind(" with ")
        {
            return CommitSignature {
                status: SignatureStatus::Good,
                signer: after_for[..with_pos].to_owned(),
                key: key.clone(),
                primary_fingerprint: String::new(),
                fingerprint: key,
            };
        }

        return CommitSignature {
            status: SignatureStatus::UnknownValidity,
            signer: String::new(),
            key: key.clone(),
            primary_fingerprint: String::new(),
            fingerprint: key,
        };
    }

    if text.contains("no signature found") || text.contains("cannot verify a non-tag object") {
        return CommitSignature::with_status(SignatureStatus::Unsigned);
    }

    if text.contains("incorrect signature") || text.contains("Signature verification failed") {
        return CommitSignature::with_status(SignatureStatus::Bad);
    }

    CommitSignature::with_status(SignatureStatus::CannotCheck)
}
