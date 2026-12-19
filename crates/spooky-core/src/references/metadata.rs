//! 本地分支的置顶、归档、父分支与整理标记。

use std::collections::HashMap;

use crate::git::{GitExecutionOptions, GitRunner};
use crate::runtime::CancelToken;

use super::{ReferenceError, args};

/// 置顶标记存放的配置变量。
const PINNED: &str = "spooky-pinned";

/// 归档标记存放的配置变量。
const ARCHIVED: &str = "spooky-archived";

/// 父分支存放的配置变量。
const PARENT: &str = "spooky-parent";

/// 自动归档跳过标记存放的配置变量。
const SKIP_AUTO_ARCHIVE: &str = "spooky-skip-auto-archive";

/// 自动归档待审阅标记存放的配置变量。
const ARCHIVE_REVIEW: &str = "spooky-archive-review";

/// 记录在 Git 分支配置段里的附加信息。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BranchMetadata {
    /// 在侧边栏固定显示。
    pub is_pinned: bool,

    /// 分支已归档。
    pub is_archived: bool,

    /// 父分支的完整引用名。
    pub parent: Option<String>,

    /// 自动归档跳过该分支。
    pub skips_auto_archive: bool,

    /// 自动归档后仍待审阅。
    pub needs_archive_review: bool,
}

/// 解析 NUL 分隔的配置记录，键与值以首个换行分开。
pub fn parse(data: &[u8]) -> Result<HashMap<String, BranchMetadata>, ReferenceError> {
    let mut result = HashMap::<String, BranchMetadata>::new();

    for record in data
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let record = String::from_utf8_lossy(record);
        let (key, value) = record
            .split_once('\n')
            .map_or((record.as_ref(), None), |(key, value)| (key, Some(value)));

        // 分支名可含点，配置变量从最后一个点开始。
        let Some((name, variable)) = key
            .strip_prefix("branch.")
            .and_then(|key| key.rsplit_once('.'))
        else {
            return Err(ReferenceError::MalformedOutput("branch config".to_owned()));
        };

        let variable = variable.to_ascii_lowercase();

        if ![PINNED, ARCHIVED, PARENT, SKIP_AUTO_ARCHIVE, ARCHIVE_REVIEW]
            .contains(&variable.as_str())
        {
            continue;
        }

        let metadata = result.entry(format!("refs/heads/{name}")).or_default();
        let enabled = value.is_none_or(|value| {
            matches!(
                value.to_ascii_lowercase().as_str(),
                "" | "true" | "yes" | "on" | "1"
            )
        });

        match variable.as_str() {
            PINNED => metadata.is_pinned = enabled,
            ARCHIVED => metadata.is_archived = enabled,
            PARENT => metadata.parent = value.filter(|value| !value.is_empty()).map(str::to_owned),
            SKIP_AUTO_ARCHIVE => metadata.skips_auto_archive = enabled,
            ARCHIVE_REVIEW => metadata.needs_archive_review = enabled,
            _ => {}
        }
    }

    Ok(result)
}

/// 一次读取全部本地分支的附加信息，缺少记录时返回空表。
pub async fn read(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<HashMap<String, BranchMetadata>, ReferenceError> {
    let keys = [PINNED, ARCHIVED, PARENT, SKIP_AUTO_ARCHIVE, ARCHIVE_REVIEW].join("|");
    let pattern = format!("^branch\\..*\\.({keys})$");
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };
    let result = runner
        .execute(
            &args(["config", "-z", "--get-regexp", &pattern]),
            None,
            &options,
            None,
            cancel,
        )
        .await?;

    parse(&result.stdout)
}

/// 一组本地分支的布尔标记更新。
#[derive(Debug, Clone, Copy)]
pub enum BranchFlag {
    /// 固定显示或取消置顶。
    Pinned(bool),

    /// 归档或取消归档，可附带待审阅标记。
    Archived { value: bool, review: bool },

    /// 设定是否跳过自动归档。
    SkipsAutoArchive(bool),

    /// 清除自动归档待审阅标记。
    ArchiveReviewed,
}

/// 在一个写事务里应用整批标记更新，取消归档时一并清除待审阅。
pub async fn set_flag(
    runner: &GitRunner,
    branches: &[String],
    flag: BranchFlag,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    if branches.is_empty() {
        return Err(ReferenceError::InvalidQuery);
    }

    let (variable, value) = match flag {
        BranchFlag::Pinned(value) => (PINNED, value),
        BranchFlag::Archived { value, .. } => (ARCHIVED, value),
        BranchFlag::SkipsAutoArchive(value) => (SKIP_AUTO_ARCHIVE, value),
        BranchFlag::ArchiveReviewed => (ARCHIVE_REVIEW, false),
    };

    // 取得所有键后再写入，列表含无效分支时不会只更新一部分。
    let keys = branches
        .iter()
        .map(|branch| config_key(variable, branch))
        .collect::<Result<Vec<_>, _>>()?;
    let tx = runner.begin_write_transaction(cancel.clone()).await?;

    for key in keys {
        update(tx.runner(), &key, value.then_some("true"), cancel.clone()).await?;
    }

    if let BranchFlag::Archived { value, review } = flag
        && (!value || review)
    {
        for branch in branches {
            let key = config_key(ARCHIVE_REVIEW, branch)?;
            update(
                tx.runner(),
                &key,
                (value && review).then_some("true"),
                cancel.clone(),
            )
            .await?;
        }
    }

    Ok(())
}

/// 设置或移除计算分支比较所用的父分支。
pub async fn set_parent(
    runner: &GitRunner,
    branch: &str,
    parent: Option<&str>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let key = config_key(PARENT, branch)?;

    if parent.is_some_and(|parent| !parent.starts_with("refs/") || parent == branch) {
        return Err(ReferenceError::InvalidQuery);
    }

    update(runner, &key, parent, cancel).await
}

/// 用完整本地引用构造配置键。
fn config_key(variable: &str, branch: &str) -> Result<String, ReferenceError> {
    let name = branch
        .strip_prefix("refs/heads/")
        .filter(|name| !name.is_empty())
        .ok_or(ReferenceError::InvalidQuery)?;

    Ok(format!("branch.{name}.{variable}"))
}

/// 写仓库本地配置，清除时把 Git 的键缺失状态视为成功。
async fn update(
    runner: &GitRunner,
    key: &str,
    value: Option<&str>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    if let Some(value) = value {
        runner
            .run(&args(["config", "--local", key, value]), None, cancel)
            .await?;
    } else {
        let options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 5],
            ..GitExecutionOptions::default()
        };

        runner
            .execute(
                &args(["config", "--local", "--unset-all", key]),
                None,
                &options,
                None,
                cancel,
            )
            .await?;
    }

    Ok(())
}
