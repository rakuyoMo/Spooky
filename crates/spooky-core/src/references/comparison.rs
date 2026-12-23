//! 按对象查询分支双向计数、分叉点与合并预览。

use std::collections::HashMap;

use tokio::task::JoinSet;

use crate::git::{GitExecutionError, GitExecutionOptions, GitRunner, is_valid_object_id};
use crate::runtime::CancelToken;

use super::metadata::BranchMetadata;
use super::snapshot::{RepositoryReference, is_newline};
use super::{ReferenceError, args};

/// 分支与比较基准各自独有的提交数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceDivergence {
    /// 只有分支可达的提交数。
    pub ahead: i64,

    /// 只有比较对象可达的提交数。
    pub behind: i64,
}

/// 把分支并入基准时的预览。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergePreview {
    /// 分支已完全并入基准。
    Unchanged,

    /// 可以干净合并或快进。
    Clean,

    /// 冲突路径按 Git 的原始顺序排列。
    Conflicts(Vec<String>),

    /// Git 当前无法预览，保留错误说明。
    Unavailable(String),
}

/// 一个分支相对指定基准的完整比较。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchComparison {
    /// 双向提交计数。
    pub divergence: ReferenceDivergence,

    /// 预览分支并入基准时的结果。
    pub merge: MergePreview,
}

/// 查询两个提交对象之间的双向提交计数；结果受 `.git/shallow` 浅克隆边界影响，直接执行读取。
pub async fn divergence(
    runner: &GitRunner,
    local: &str,
    upstream: &str,
    cancel: CancelToken,
) -> Result<ReferenceDivergence, ReferenceError> {
    if !is_valid_object_id(local) || !is_valid_object_id(upstream) {
        return Err(ReferenceError::InvalidQuery);
    }

    let output = runner
        .run(
            &args([
                "rev-list",
                "--left-right",
                "--count",
                &format!("{local}...{upstream}"),
                "--",
            ]),
            None,
            cancel,
        )
        .await?;

    parse_divergence(&output)
}

/// 只接受 rev-list 输出的两个非负整数。
pub fn parse_divergence(data: &[u8]) -> Result<ReferenceDivergence, ReferenceError> {
    let value = String::from_utf8_lossy(data);
    let mut fields = value.split_whitespace();
    let ahead = fields.next().and_then(|field| field.parse::<i64>().ok());
    let behind = fields.next().and_then(|field| field.parse::<i64>().ok());

    match (ahead, behind, fields.next()) {
        (Some(ahead), Some(behind), None) if ahead >= 0 && behind >= 0 => {
            Ok(ReferenceDivergence { ahead, behind })
        }
        _ => Err(ReferenceError::MalformedOutput("rev-list".to_owned())),
    }
}

/// 对快照中的本地分支查询双向计数，比较对象可为跟踪上游或配置的父分支。
pub async fn divergences(
    runner: &GitRunner,
    references: &[RepositoryReference],
    metadata: Option<HashMap<String, BranchMetadata>>,
    cancel: CancelToken,
) -> Result<HashMap<String, ReferenceDivergence>, ReferenceError> {
    // 在同一份快照按引用名查找对象，避免每个本地分支再扫描一遍全部引用。
    let by_name: HashMap<_, _> = references
        .iter()
        .map(|reference| (reference.id.as_str(), &reference.object_id))
        .collect();
    let pairs = references
        .iter()
        .filter(|reference| reference.is_local())
        .filter_map(|reference| {
            let target = if let Some(metadata) = &metadata {
                metadata.get(&reference.id)?.parent.as_deref()?
            } else {
                reference.upstream.as_deref()?
            };
            let object = by_name.get(target)?;

            Some((
                reference.id.as_str(),
                reference.object_id.as_str(),
                object.as_str(),
            ))
        });

    divergence_pairs(runner, pairs, cancel).await
}

/// 读取分支相对基准的双向计数，用一个批量 Git 命令检查真正分叉的分支。
pub async fn compare(
    runner: &GitRunner,
    branches: &HashMap<String, String>,
    base: &str,
    cancel: CancelToken,
) -> Result<HashMap<String, BranchComparison>, ReferenceError> {
    if !is_valid_object_id(base) || !branches.values().all(|tip| is_valid_object_id(tip)) {
        return Err(ReferenceError::InvalidQuery);
    }

    let pairs = branches
        .iter()
        .map(|(name, tip)| (name.as_str(), tip.as_str(), base));
    let counts = divergence_pairs(runner, pairs, cancel.clone()).await?;
    let mut diverged: Vec<_> = branches
        .iter()
        .filter(|(name, _)| counts[*name].ahead > 0 && counts[*name].behind > 0)
        .map(|(name, tip)| (name.as_str(), tip.as_str()))
        .collect();
    diverged.sort_unstable();

    let mut previews = merge_previews(runner, &diverged, base, cancel).await?;

    Ok(counts
        .into_iter()
        .map(|(name, counts)| {
            let merge = if counts.ahead == 0 {
                MergePreview::Unchanged
            } else if counts.behind == 0 {
                MergePreview::Clean
            } else {
                previews
                    .remove(name.as_str())
                    .unwrap_or_else(|| MergePreview::Unavailable(String::new()))
            };

            (
                name,
                BranchComparison {
                    divergence: counts,
                    merge,
                },
            )
        })
        .collect())
}

/// 查询两个提交的公共祖先；退出码 1 表示没有共同历史。
pub async fn fork_point(
    runner: &GitRunner,
    branch: &str,
    base: &str,
    cancel: CancelToken,
) -> Result<Option<String>, ReferenceError> {
    if !is_valid_object_id(branch) || !is_valid_object_id(base) {
        return Err(ReferenceError::InvalidQuery);
    }

    let result = runner
        .execute(
            &args(["merge-base", branch, base]),
            None,
            &GitExecutionOptions {
                accepted_exit_codes: vec![0, 1],
                ..GitExecutionOptions::default()
            },
            None,
            cancel,
        )
        .await?;

    if result.exit_code() != Some(0) {
        return Ok(None);
    }

    let hash = String::from_utf8_lossy(&result.stdout);
    let hash = hash.trim_matches(is_newline);

    if !is_valid_object_id(hash) {
        return Err(ReferenceError::MalformedOutput("merge-base".to_owned()));
    }

    Ok(Some(hash.to_owned()))
}

/// 按 NUL 字段解析批量预览，段尾空字段与下一组的输出隔开。
pub fn parse_merge_batch(data: &[u8], count: usize) -> Result<Vec<MergePreview>, ReferenceError> {
    let malformed = || ReferenceError::MalformedOutput("merge-tree".to_owned());

    if data.is_empty() && count == 0 {
        return Ok(Vec::new());
    }

    // 移除最终的分隔符后再拆分，每段仍必须显式带上空字段。
    let data = data.strip_suffix(b"\0").ok_or_else(malformed)?;
    let mut fields = data.split(|byte| *byte == 0);
    let mut previews = Vec::new();

    while let Some(status) = fields.next() {
        let tree = fields.next().ok_or_else(malformed)?;

        if !matches!(status, b"0" | b"1") || !is_valid_object_id(&String::from_utf8_lossy(tree)) {
            return Err(malformed());
        }

        // 冲突路径可以含空格和换行，只有整个空字段会结束记录。
        let mut conflicts = Vec::new();

        loop {
            let field = fields.next().ok_or_else(malformed)?;
            if field.is_empty() {
                break;
            }

            conflicts.push(String::from_utf8_lossy(field).into_owned());
        }

        previews.push(if status == b"1" {
            MergePreview::Clean
        } else {
            MergePreview::Conflicts(conflicts)
        });
    }

    if previews.len() != count {
        return Err(malformed());
    }

    Ok(previews)
}

/// 并发读双向计数，由执行器限制同一仓库的 Git 进程量。
async fn divergence_pairs<'a>(
    runner: &GitRunner,
    pairs: impl Iterator<Item = (&'a str, &'a str, &'a str)>,
    cancel: CancelToken,
) -> Result<HashMap<String, ReferenceDivergence>, ReferenceError> {
    let mut tasks = JoinSet::new();
    let batch_cancel = CancelToken::new();

    if cancel.is_cancelled() {
        batch_cancel.cancel();
    }

    for (name, local, target) in pairs {
        let (name, local, target) = (name.to_owned(), local.to_owned(), target.to_owned());
        let runner = runner.clone();
        let cancel = batch_cancel.clone();

        tasks.spawn(async move {
            divergence(&runner, &local, &target, cancel)
                .await
                .map(|counts| (name, counts))
        });
    }

    let mut result = HashMap::new();
    let mut failure = None;

    // 首个读取失败时取消同一批的其它读取，继续等待在途命令清理退出。
    while !tasks.is_empty() {
        let outcome = tokio::select! {
            _ = cancel.cancelled(), if !batch_cancel.is_cancelled() => {
                batch_cancel.cancel();
                continue;
            }

            outcome = tasks.join_next() => outcome,
        };

        match outcome {
            Some(Ok(Ok((name, counts)))) => {
                result.insert(name, counts);
            }

            Some(Ok(Err(error))) => {
                failure.get_or_insert(error);
                batch_cancel.cancel();
            }

            Some(Err(error)) => {
                failure.get_or_insert_with(|| {
                    ReferenceError::Internal(format!("reference count task failed: {error}"))
                });
                batch_cancel.cancel();
            }

            None => break,
        }
    }

    failure.map_or(Ok(result), Err)
}

/// 批量比较失败时逐个预览，保留各分支自己的结论。
async fn merge_previews<'a>(
    runner: &GitRunner,
    branches: &[(&'a str, &str)],
    base: &str,
    cancel: CancelToken,
) -> Result<HashMap<&'a str, MergePreview>, ReferenceError> {
    if branches.is_empty() {
        return Ok(HashMap::new());
    }

    let input = branches
        .iter()
        .map(|(_, tip)| format!("{base} {tip}\n"))
        .collect::<String>();
    let result = runner
        .execute(
            &args([
                "merge-tree",
                "--write-tree",
                "--stdin",
                "-z",
                "--name-only",
                "--no-messages",
            ]),
            Some(input.as_bytes()),
            &GitExecutionOptions::default(),
            None,
            cancel.clone(),
        )
        .await;

    match result {
        Ok(result) => {
            let previews = parse_merge_batch(&result.stdout, branches.len())?;
            Ok(branches
                .iter()
                .map(|(name, _)| *name)
                .zip(previews)
                .collect())
        }

        Err(GitExecutionError::Git(error)) if !error.is_cancelled() => {
            let mut previews = HashMap::new();

            for (name, tip) in branches {
                previews.insert(
                    *name,
                    merge_preview(runner, tip, base, cancel.clone()).await?,
                );
            }

            Ok(previews)
        }

        Err(error) => Err(error.into()),
    }
}

/// 一次预览区分已知冲突、无冲突和 Git 无法计算这三种结果。
pub(crate) async fn merge_preview(
    runner: &GitRunner,
    tip: &str,
    base: &str,
    cancel: CancelToken,
) -> Result<MergePreview, ReferenceError> {
    let result = runner
        .execute(
            &args([
                "merge-tree",
                "--write-tree",
                "--name-only",
                "-z",
                "--no-messages",
                base,
                tip,
            ]),
            None,
            &GitExecutionOptions {
                accepted_exit_codes: vec![0, 1],
                ..GitExecutionOptions::default()
            },
            None,
            cancel,
        )
        .await;

    match result {
        Ok(result) => {
            let mut fields = result
                .stdout
                .split(|byte| *byte == 0)
                .filter(|field| !field.is_empty());
            let tree = fields.next().unwrap_or_default();

            if !is_valid_object_id(&String::from_utf8_lossy(tree)) {
                return Ok(MergePreview::Unavailable("merge-tree".to_owned()));
            }

            Ok(if result.exit_code() == Some(0) {
                MergePreview::Clean
            } else {
                MergePreview::Conflicts(
                    fields
                        .map(|field| String::from_utf8_lossy(field).into_owned())
                        .collect(),
                )
            })
        }

        Err(GitExecutionError::Git(error)) if !error.is_cancelled() => Ok(
            MergePreview::Unavailable(String::from_utf8_lossy(&error.result.stderr).into_owned()),
        ),

        Err(error) => Err(error.into()),
    }
}
