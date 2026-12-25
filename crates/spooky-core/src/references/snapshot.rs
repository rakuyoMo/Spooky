//! 引用快照、远端配置摘要与基准分支推导。

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::foundation::sha256_hex;
use crate::git::{GitExecutionOptions, GitRunner, is_valid_object_id};
use crate::runtime::CancelToken;

use super::metadata::{self, BranchMetadata};
use super::{ReferenceError, args, remotes};

/// 引用输出的字段顺序，每个字段以 NUL 结束。
const REF_FORMAT: &str = concat!(
    "%(refname)%00",
    "%(objectname)%00",
    "%(objecttype)%00",
    "%(*objectname)%00",
    "%(*objecttype)%00",
    "%(upstream)%00",
    "%(upstream:remotename)%00",
    "%(upstream:remoteref)%00",
    "%(symref)%00",
    "%(creatordate:unix)%00",
    "%(if:equals=tag)%(objecttype)%(then)%(contents:subject)%(end)%00",
    "%(if:equals=tag)%(objecttype)%(then)%(contents:body)%(end)%00",
);

/// 按优先顺序视为基准的本地分支短名。
pub const STANDARD_BASE_NAMES: [&str; 6] = ["main", "master", "trunk", "dev", "develop", "next"];

/// 一次 Git 读取中的单个引用。
#[derive(Debug, Clone, PartialEq)]
pub struct RepositoryReference {
    /// 完整引用名。
    pub id: String,

    /// 引用的目标对象，附注标签使用剥离后的目标。
    pub object_id: String,

    /// 目标对象类型。
    pub object_type: String,

    /// Git 按 fetch refspec 换算的上游引用。
    pub upstream: Option<String>,

    /// 上游所在远端，本机使用点号。
    pub upstream_remote: Option<String>,

    /// 在目标远端上的完整引用名。
    pub upstream_branch: Option<String>,

    /// 符号引用的目标。
    pub symbolic_target: Option<String>,

    /// 顶端提交或附注标签的创建时间（Unix 秒）。
    pub timestamp: Option<f64>,

    /// 附注标签的标题与正文。
    pub message: Option<String>,
}

impl RepositoryReference {
    /// 是否为本地分支引用。
    pub fn is_local(&self) -> bool {
        self.id.starts_with("refs/heads/")
    }

    /// 是否为远端跟踪分支引用。
    pub fn is_remote(&self) -> bool {
        self.id.starts_with("refs/remotes/")
    }

    /// 是否为标签引用。
    pub fn is_tag(&self) -> bool {
        self.id.starts_with("refs/tags/")
    }

    /// 供界面展示的短引用名，剥离标准命名空间前缀并保留远端前缀。
    pub fn name(&self) -> &str {
        for prefix in ["refs/heads/", "refs/remotes/", "refs/tags/"] {
            if let Some(stripped) = self.id.strip_prefix(prefix) {
                return stripped;
            }
        }

        &self.id
    }
}

/// 并发读取得到的引用、远端与分支配置快照。
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceSnapshot {
    /// Git 按完整引用名排序的引用。
    pub references: Vec<RepositoryReference>,

    /// 配置的远端名字，含尚未 fetch 的远端。
    pub remotes: Vec<String>,

    /// 附加信息按本地分支的完整引用名索引。
    pub metadata: HashMap<String, BranchMetadata>,

    /// 远端配置的变化只经 SHA-256 摘要跨 FFI 传递。
    pub remote_settings_digests: HashMap<String, String>,
}

/// 本地分支的整理状态。
#[derive(Debug, Clone, PartialEq)]
pub struct BranchCondition {
    /// 顶端提交时间（Unix 秒）。
    pub last_updated: Option<f64>,

    /// 配置的上游已不在当前快照中。
    pub missing_upstream: Option<String>,

    /// 分支是否为当前比较基准。
    pub is_base: bool,
}

impl BranchCondition {
    /// 配置的上游是否已从快照消失。
    pub fn has_tracking_error(&self) -> bool {
        self.missing_upstream.is_some()
    }
}

/// 同时读取引用、远端配置与分支配置，等待每条读取完成后合成快照。
pub async fn snapshot(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<ReferenceSnapshot, ReferenceError> {
    let format = format!("--format={REF_FORMAT}");
    let refs = args([
        "for-each-ref",
        "--sort=refname",
        &format,
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ]);
    let config = args(["config", "-z", "--get-regexp", "^remote\\."]);
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    // 同时消费三条 Git 读取，包括取消后的进程退出确认。
    let (references, configurations, branch_metadata) = tokio::join!(
        runner.run(&refs, None, cancel.clone()),
        runner.execute(&config, None, &options, None, cancel.clone()),
        metadata::read(runner, cancel),
    );

    let references = parse_references(&references?)?;
    let digests = remote_digests(&configurations?.stdout)?;
    let mut remotes: Vec<_> = digests.keys().cloned().collect();
    remotes.sort();

    Ok(ReferenceSnapshot {
        references,
        remotes,
        metadata: branch_metadata?,
        remote_settings_digests: digests,
    })
}

/// 按固定 NUL 字段读取引用，保留标签正文里的换行。
pub fn parse_references(data: &[u8]) -> Result<Vec<RepositoryReference>, ReferenceError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    const FIELD_COUNT: usize = 12;
    let malformed = || ReferenceError::MalformedOutput("for-each-ref".to_owned());
    let fields: Vec<_> = data.split(|byte| *byte == 0).collect();
    let Some((last, fields)) = fields.split_last() else {
        return Err(malformed());
    };

    let (records, remaining) = fields.as_chunks::<FIELD_COUNT>();

    if *last != b"\n" || !remaining.is_empty() {
        return Err(malformed());
    }

    records
        .iter()
        .enumerate()
        .map(|(index, fields)| {
            let id = if index == 0 {
                fields[0]
            } else {
                fields[0].strip_prefix(b"\n").ok_or_else(malformed)?
            };

            let unpeeled_id = String::from_utf8_lossy(fields[1]);
            let peeled_id = String::from_utf8_lossy(fields[3]);

            if !id.starts_with(b"refs/")
                || !is_valid_object_id(&unpeeled_id)
                || (!peeled_id.is_empty() && !is_valid_object_id(&peeled_id))
            {
                return Err(malformed());
            }

            // 分支日期与附注标签日期都来自 creatordate；不可用时 Git 输出空值。
            let timestamp = if fields[9].is_empty() {
                None
            } else {
                Some(
                    String::from_utf8_lossy(fields[9])
                        .parse::<i64>()
                        .map_err(|_| malformed())? as f64,
                )
            };

            let subject = String::from_utf8_lossy(fields[10]);
            let body = String::from_utf8_lossy(fields[11]);
            let body = body.trim_matches(is_newline);
            let message = if body.is_empty() {
                (!subject.is_empty()).then(|| subject.into_owned())
            } else {
                Some(format!("{subject}\n\n{body}"))
            };

            Ok(RepositoryReference {
                id: String::from_utf8_lossy(id).into_owned(),
                object_id: if peeled_id.is_empty() {
                    unpeeled_id
                } else {
                    peeled_id
                }
                .into_owned(),
                object_type: String::from_utf8_lossy(if fields[4].is_empty() {
                    fields[2]
                } else {
                    fields[4]
                })
                .into_owned(),
                upstream: optional_field(fields[5]),
                upstream_remote: optional_field(fields[6]),
                upstream_branch: optional_field(fields[7]),
                symbolic_target: optional_field(fields[8]),
                timestamp,
                message,
            })
        })
        .collect()
}

/// 按快照确定存在的标准基准与仍存在的父分支。
pub fn base_branches(
    references: &[RepositoryReference],
    metadata: &HashMap<String, BranchMetadata>,
) -> Vec<String> {
    let existing: HashSet<_> = references
        .iter()
        .map(|reference| reference.id.as_str())
        .collect();
    let mut bases: Vec<_> = STANDARD_BASE_NAMES
        .iter()
        .map(|name| format!("refs/heads/{name}"))
        .filter(|name| existing.contains(name.as_str()))
        .collect();

    // 标准名先保持优先级，再按完整引用名追加去重后的父分支。
    let parents: BTreeSet<_> = metadata
        .values()
        .filter_map(|metadata| metadata.parent.as_ref())
        .filter(|parent| existing.contains(parent.as_str()) && !bases.contains(parent))
        .collect();
    bases.extend(parents.into_iter().cloned());
    bases
}

/// 从同一份快照推导跟踪错误与基准标记。
pub fn conditions(
    references: &[RepositoryReference],
    metadata: &HashMap<String, BranchMetadata>,
    bases: Option<Vec<String>>,
) -> HashMap<String, BranchCondition> {
    let bases: HashSet<_> = bases
        .unwrap_or_else(|| base_branches(references, metadata))
        .into_iter()
        .collect();
    let existing: HashSet<_> = references
        .iter()
        .map(|reference| reference.id.as_str())
        .collect();

    references
        .iter()
        .filter(|reference| reference.is_local())
        .map(|reference| {
            let missing_upstream = reference
                .upstream
                .as_ref()
                .filter(|upstream| !existing.contains(upstream.as_str()))
                .cloned();

            (
                reference.id.clone(),
                BranchCondition {
                    last_updated: reference.timestamp,
                    missing_upstream,
                    is_base: bases.contains(&reference.id),
                },
            )
        })
        .collect()
}

/// 按配置原始字节计算各远端摘要，把 NUL 分隔符也写入摘要。
fn remote_digests(data: &[u8]) -> Result<HashMap<String, String>, ReferenceError> {
    let mut settings = HashMap::<String, Vec<Vec<u8>>>::new();

    for record in data
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let key = record
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default();
        let key = String::from_utf8_lossy(key);

        if !key.starts_with("remote.") {
            return Err(ReferenceError::MalformedOutput("remote config".to_owned()));
        }

        if let Some(name) = remotes::remote_name(&key) {
            let mut bytes = record.to_vec();
            bytes.push(0);
            settings.entry(name.to_owned()).or_default().push(bytes);
        }
    }

    Ok(settings
        .into_iter()
        .map(|(name, records)| (name, sha256_hex(&records)))
        .collect())
}

/// 把 Git 输出中的空字段视为缺失。
fn optional_field(field: &[u8]) -> Option<String> {
    (!field.is_empty()).then(|| String::from_utf8_lossy(field).into_owned())
}

/// 命令结果允许出现在行尾的换行标量。
pub(super) fn is_newline(scalar: char) -> bool {
    matches!(
        scalar,
        '\n' | '\r' | '\u{000b}' | '\u{000c}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}
