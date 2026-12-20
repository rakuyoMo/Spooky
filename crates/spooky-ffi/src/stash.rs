//! 储藏列表解析、变更查询、保存 / 快照 / 应用 / 删除及自动储藏的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use spooky_core::git::{GitErrorKind, GitRunner};
use spooky_core::stash::{self, StashEntry, StashError, StashFileChange};
use spooky_core::working_copy::StatusEntry;

use crate::git::{FfiGitCommandResult, FfiGitExecutionError, FfiGitRunner};
use crate::history::FfiCommitFileChange;
use crate::runtime::FfiCancelToken;
use crate::working_copy::FfiStatusEntry;

/// 储藏列表中的一条记录 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStashEntry {
    /// `stash@{N}` 中的 N，从 0 开始，取自 Git 的引用日志选择器。
    pub index: u64,

    /// 储藏提交的完整哈希，长度由仓库的哈希算法决定。
    pub id: String,

    /// 储藏提交的父提交：基准提交、暂存区，带未跟踪文件保存时还有第三个。
    pub parents: Vec<String>,

    /// 创建储藏的时间，取提交人 Unix 秒时间戳。
    pub date_unix: i64,

    /// 储藏提交信息的标题行，如 `On main: 说明` 或 `WIP on main: abc1234 标题`。
    pub subject: String,
}

impl From<StashEntry> for FfiStashEntry {
    fn from(entry: StashEntry) -> Self {
        Self {
            index: u64::try_from(entry.index).unwrap_or(u64::MAX),
            id: entry.id,
            parents: entry.parents,
            date_unix: entry.date_unix,
            subject: entry.subject,
        }
    }
}

impl TryFrom<FfiStashEntry> for StashEntry {
    type Error = FfiStashError;

    fn try_from(entry: FfiStashEntry) -> Result<Self, Self::Error> {
        let index = usize::try_from(entry.index).map_err(|_| FfiStashError::InvalidSelection)?;

        Ok(Self {
            index,
            id: entry.id,
            parents: entry.parents,
            date_unix: entry.date_unix,
            subject: entry.subject,
        })
    }
}

/// 储藏详情中单个文件变更的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStashFileChange {
    /// 读取这个文件补丁时使用的提交哈希。
    pub commit: String,

    /// 文件的变更记录。
    pub file: FfiCommitFileChange,

    /// 文件是否随 “包含未跟踪文件” 一起保存。
    pub is_untracked: bool,
}

impl From<StashFileChange> for FfiStashFileChange {
    fn from(change: StashFileChange) -> Self {
        Self {
            commit: change.commit,
            file: change.file.into(),
            is_untracked: change.is_untracked,
        }
    }
}

impl From<FfiStashFileChange> for StashFileChange {
    fn from(change: FfiStashFileChange) -> Self {
        Self {
            commit: change.commit,
            file: change.file.into(),
            is_untracked: change.is_untracked,
        }
    }
}

/// 储藏操作的扁平化 FFI 错误类型。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiStashError {
    /// 没有可储藏的改动；Git 此时以 0 退出，结果中保留它的原文。
    NoLocalChanges {
        /// 包含原始输出的 Git 命令结果。
        result: FfiGitCommandResult,
    },

    /// 列表里的序号已不再指向同一个储藏。
    StashChanged,

    /// 储藏已应用但产生冲突，冲突留在工作区，储藏保留。
    Conflicts {
        /// 包含冲突输出的 Git 命令结果。
        result: FfiGitCommandResult,
    },

    /// 自动储藏之后原操作失败；底层错误已扁平展开。
    OperationFailed {
        /// 自动储藏时写入的说明。
        stash: String,

        /// 中断原操作的 Git 或 SSH 执行错误（若有）。
        execution: Option<FfiGitExecutionError>,

        /// 中断原操作时的结构化输出上下文（若有）。
        malformed_context: Option<String>,

        /// 中断原操作是否源于无效选区。
        invalid_selection: bool,

        /// 其余情况下的补充诊断文本。
        diagnostic: Option<String>,
    },

    /// 自动储藏之后原操作停在待解决的冲突上，储藏没有恢复。
    OperationConflicts {
        /// 自动储藏时写入的说明。
        stash: String,
    },

    /// 原操作已完成，但恢复自动储藏失败；底层错误已扁平展开。
    ReapplyFailed {
        /// 自动储藏时写入的说明。
        stash: String,

        /// 恢复储藏时的 Git 或 SSH 执行错误（若有）。
        execution: Option<FfiGitExecutionError>,

        /// 恢复储藏时的结构化输出上下文（若有）。
        malformed_context: Option<String>,

        /// 恢复储藏是否源于无效选区。
        invalid_selection: bool,

        /// 其余情况下的补充诊断文本。
        diagnostic: Option<String>,
    },

    /// 选中的文件或补丁无效，无法执行部分储藏或单文件应用。
    InvalidSelection,

    /// 结构化 Git 输出格式不符合预期，附带出错的查询上下文。
    MalformedOutput {
        /// 出错的查询上下文名称。
        context: String,
    },

    /// Git 命令执行或 SSH 传输层错误。
    Execution {
        /// 底层执行错误。
        error: FfiGitExecutionError,
    },

    /// 操作被协作取消。
    Cancelled,
}

impl fmt::Display for FfiStashError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLocalChanges { .. } => formatter.write_str("no local changes to save"),

            Self::StashChanged => formatter.write_str("stash list changed"),

            Self::Conflicts { .. } => formatter.write_str("stash apply resulted in conflicts"),

            Self::OperationFailed {
                stash,
                execution,
                malformed_context,
                invalid_selection,
                diagnostic,
            } => {
                let detail = format_flattened_detail(
                    execution.as_ref(),
                    malformed_context.as_deref(),
                    *invalid_selection,
                    diagnostic.as_deref(),
                );

                write!(formatter, "operation failed with stash '{stash}': {detail}")
            }

            Self::OperationConflicts { stash } => {
                write!(
                    formatter,
                    "operation stopped on conflicts with stash '{stash}'"
                )
            }

            Self::ReapplyFailed {
                stash,
                execution,
                malformed_context,
                invalid_selection,
                diagnostic,
            } => {
                let detail = format_flattened_detail(
                    execution.as_ref(),
                    malformed_context.as_deref(),
                    *invalid_selection,
                    diagnostic.as_deref(),
                );

                write!(formatter, "reapply failed for stash '{stash}': {detail}")
            }

            Self::InvalidSelection => formatter.write_str("invalid selection"),

            Self::MalformedOutput { context } => {
                write!(formatter, "malformed output ({context})")
            }

            Self::Execution { error } => error.fmt(formatter),

            Self::Cancelled => formatter.write_str("cancelled"),
        }
    }
}

impl std::error::Error for FfiStashError {}

impl From<StashError> for FfiStashError {
    fn from(error: StashError) -> Self {
        match error {
            StashError::NoLocalChanges(result) => Self::NoLocalChanges {
                result: result.into(),
            },

            StashError::StashChanged => Self::StashChanged,

            StashError::Conflicts(result) => Self::Conflicts {
                result: result.into(),
            },

            StashError::OperationFailed { stash, underlying } => {
                let (execution, malformed_context, invalid_selection, diagnostic) =
                    flatten_stash_underlying(*underlying);

                Self::OperationFailed {
                    stash,
                    execution,
                    malformed_context,
                    invalid_selection,
                    diagnostic,
                }
            }

            StashError::OperationConflicts { stash } => Self::OperationConflicts { stash },

            StashError::ReapplyFailed { stash, underlying } => {
                let (execution, malformed_context, invalid_selection, diagnostic) =
                    flatten_stash_underlying(*underlying);

                Self::ReapplyFailed {
                    stash,
                    execution,
                    malformed_context,
                    invalid_selection,
                    diagnostic,
                }
            }

            StashError::InvalidSelection => Self::InvalidSelection,

            StashError::MalformedOutput(context) => Self::MalformedOutput { context },

            StashError::Execution(error) => Self::Execution {
                error: error.into(),
            },

            StashError::Cancelled => Self::Cancelled,

            StashError::Internal(diagnostic) => Self::Execution {
                error: FfiGitExecutionError::Git {
                    result: FfiGitCommandResult {
                        arguments: Vec::new(),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                        termination: None,
                        is_cancelled: false,
                    },
                    kind: GitErrorKind::ProcessIoFailed.into(),
                    diagnostic: Some(diagnostic),
                },
            },
        }
    }
}

/// 解析 `git stash list -z` 输出为结构化储藏条目列表。
#[uniffi::export]
pub fn stash_parse_list(data: Vec<u8>) -> Result<Vec<FfiStashEntry>, FfiStashError> {
    let entries = stash::parse_stash_list(&data)?;
    Ok(entries.into_iter().map(Into::into).collect())
}

/// 读取仓库全部储藏条目。
#[uniffi::export]
pub async fn stash_list(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiStashEntry>, FfiStashError> {
    let cancel = cancel_token.inner();

    run_stash_task(runner.inner().clone(), move |core| async move {
        let entries = stash::list(&core, cancel).await?;
        Ok(entries.into_iter().map(Into::into).collect())
    })
    .await
}

/// 读取指定储藏详情里的文件变更列表。
#[uniffi::export]
pub async fn stash_changes(
    runner: Arc<FfiGitRunner>,
    stash: FfiStashEntry,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiStashFileChange>, FfiStashError> {
    let core_stash: StashEntry = stash.try_into()?;
    let cancel = cancel_token.inner();

    run_stash_task(runner.inner().clone(), move |core| async move {
        let changes = stash::changes(&core, &core_stash, cancel).await?;
        Ok(changes.into_iter().map(Into::into).collect())
    })
    .await
}

/// 保存全部或所选文件的改动并清理工作区，返回新储藏的提交哈希。
#[uniffi::export]
pub async fn stash_save(
    runner: Arc<FfiGitRunner>,
    message: String,
    include_untracked: bool,
    entries: Option<Vec<FfiStatusEntry>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<String, FfiStashError> {
    let core_entries: Option<Vec<StatusEntry>> =
        entries.map(|items| items.into_iter().map(Into::into).collect());
    let cancel = cancel_token.inner();

    run_stash_task(runner.inner().clone(), move |core| async move {
        stash::save(
            &core,
            &message,
            include_untracked,
            core_entries.as_deref(),
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 把改动存成储藏但保留工作区。
#[uniffi::export]
pub async fn stash_snapshot(
    runner: Arc<FfiGitRunner>,
    message: String,
    include_untracked: bool,
    entries: Option<Vec<FfiStatusEntry>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiStashError> {
    let core_entries: Option<Vec<StatusEntry>> =
        entries.map(|items| items.into_iter().map(Into::into).collect());
    let cancel = cancel_token.inner();

    run_stash_task(runner.inner().clone(), move |core| async move {
        stash::snapshot(
            &core,
            &message,
            include_untracked,
            core_entries.as_deref(),
            cancel,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 应用一个储藏；`drop` 为真时成功后删除它。
#[uniffi::export]
pub async fn stash_apply(
    runner: Arc<FfiGitRunner>,
    stash: FfiStashEntry,
    restore_index: bool,
    drop: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiStashError> {
    let core_stash: StashEntry = stash.try_into()?;
    let cancel = cancel_token.inner();

    run_stash_task(runner.inner().clone(), move |core| async move {
        stash::apply(&core, &core_stash, restore_index, drop, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 批量删除所选储藏；先核对全部序号再按降序逐个删除。
#[uniffi::export]
pub async fn stash_drop(
    runner: Arc<FfiGitRunner>,
    stashes: Vec<FfiStashEntry>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiStashError> {
    let core_stashes: Vec<StashEntry> = stashes
        .into_iter()
        .map(TryInto::try_into)
        .collect::<Result<Vec<_>, _>>()?;
    let cancel = cancel_token.inner();

    run_stash_task(runner.inner().clone(), move |core| async move {
        stash::drop_stashes(&core, &core_stashes, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 只把储藏里一个文件的改动套用到工作区，不改暂存区。
#[uniffi::export]
pub async fn stash_apply_file(
    runner: Arc<FfiGitRunner>,
    change: FfiStashFileChange,
    stash: FfiStashEntry,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiStashError> {
    let core_change: StashFileChange = change.into();
    let core_stash: StashEntry = stash.try_into()?;
    let cancel = cancel_token.inner();

    run_stash_task(runner.inner().clone(), move |core| async move {
        stash::apply_file(&core, &core_change, &core_stash, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在可重入写事务内恢复此前保存的自动储藏，连同暂存区状态一并应用并在成功后删除。
#[uniffi::export]
pub async fn stash_reapply_auto_stash(
    runner: Arc<FfiGitRunner>,
    stash_id: String,
    message: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiStashError> {
    let cancel = cancel_token.inner();

    run_stash_task(runner.inner().clone(), move |core| async move {
        stash::reapply_auto_stash(&core, &stash_id, &message, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在共享 Tokio 运行时上调度储藏操作，并统一映射任务调度异常。
async fn run_stash_task<T, F, Fut>(runner: GitRunner, action: F) -> Result<T, FfiStashError>
where
    T: Send + 'static,
    F: FnOnce(GitRunner) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, FfiStashError>> + Send + 'static,
{
    spooky_core::runtime::spawn(async move { action(runner).await })
        .await
        .unwrap_or_else(|error| {
            Err(StashError::Internal(format!("stash task failed: {error}")).into())
        })
}

/// 将嵌套 `StashError` 扁平展开为可供 FFI 传输的四个独立字段。
fn flatten_stash_underlying(
    underlying: StashError,
) -> (
    Option<FfiGitExecutionError>,
    Option<String>,
    bool,
    Option<String>,
) {
    match underlying {
        StashError::Execution(err) => (Some(err.into()), None, false, None),
        StashError::MalformedOutput(context) => (None, Some(context), false, None),
        StashError::InvalidSelection => (None, None, true, None),
        other => (None, None, false, Some(other.to_string())),
    }
}

/// 格式化扁平展开后的底层错误描述文本。
fn format_flattened_detail(
    execution: Option<&FfiGitExecutionError>,
    malformed_context: Option<&str>,
    invalid_selection: bool,
    diagnostic: Option<&str>,
) -> String {
    if let Some(error) = execution {
        return error.to_string();
    }

    if let Some(context) = malformed_context {
        return format!("malformed output ({context})");
    }

    if invalid_selection {
        return "invalid selection".to_owned();
    }

    diagnostic.unwrap_or("unknown error").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::FfiGitErrorKind;
    use spooky_core::git::{GitCommandResult, GitError, GitExecutionError};
    use spooky_core::history::CommitFileChange;
    use spooky_core::process::ProcessTerminationStatus;

    #[test]
    fn entry_and_file_change_round_trip_and_parse_list() {
        let oid_a = "0123456789abcdef0123456789abcdef01234567";
        let oid_b = "1111111111111111111111111111111111111111";
        let oid_c = "2222222222222222222222222222222222222222";

        let raw = format!("stash@{{0}}\0{oid_a}\0{oid_b} {oid_c}\01700000000\0On main: demo\0")
            .into_bytes();

        let parsed = stash_parse_list(raw).expect("valid stash list");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].index, 0);
        assert_eq!(parsed[0].id, oid_a);
        assert_eq!(parsed[0].parents, vec![oid_b, oid_c]);
        assert_eq!(parsed[0].date_unix, 1_700_000_000);
        assert_eq!(parsed[0].subject, "On main: demo");

        let core_entry: StashEntry = parsed[0].clone().try_into().expect("entry conversion");
        assert_eq!(FfiStashEntry::from(core_entry), parsed[0]);

        let ffi_change = FfiStashFileChange {
            commit: oid_a.to_owned(),
            file: FfiCommitFileChange {
                path: "a.txt".to_owned(),
                original_path: None,
                status: "A".to_owned(),
                additions: Some(3),
                deletions: Some(0),
            },
            is_untracked: true,
        };
        let core_change: StashFileChange = ffi_change.clone().into();
        assert_eq!(FfiStashFileChange::from(core_change), ffi_change);
        assert!(matches!(
            StashFileChange::from(FfiStashFileChange {
                commit: oid_a.to_owned(),
                file: CommitFileChange {
                    path: "b.txt".to_owned(),
                    original_path: None,
                    status: "M".to_owned(),
                    additions: Some(1),
                    deletions: Some(1),
                }
                .into(),
                is_untracked: false,
            }),
            StashFileChange {
                is_untracked: false,
                ..
            }
        ));
    }

    #[test]
    fn error_conversions_flatten_underlying_and_preserve_variants() {
        let git_err = GitError {
            result: GitCommandResult::new(
                vec!["stash".to_owned(), "apply".to_owned()],
                Vec::new(),
                b"CONFLICT (content): Merge conflict in a.txt\n".to_vec(),
                Some(ProcessTerminationStatus::Exited(1)),
                false,
            ),
            kind: GitErrorKind::CommandFailed,
            diagnostic: None,
        };

        let reapply = StashError::ReapplyFailed {
            stash: "auto".to_owned(),
            underlying: Box::new(StashError::Execution(GitExecutionError::Git(
                git_err.clone(),
            ))),
        };

        match FfiStashError::from(reapply) {
            FfiStashError::ReapplyFailed {
                stash,
                execution,
                malformed_context,
                invalid_selection,
                diagnostic,
            } => {
                assert_eq!(stash, "auto");
                assert!(matches!(
                    execution,
                    Some(FfiGitExecutionError::Git {
                        kind: FfiGitErrorKind::CommandFailed,
                        ..
                    })
                ));
                assert!(malformed_context.is_none());
                assert!(!invalid_selection);
                assert!(diagnostic.is_none());
            }

            other => panic!("unexpected variant: {other:?}"),
        }

        let op_failed = StashError::OperationFailed {
            stash: "auto".to_owned(),
            underlying: Box::new(StashError::MalformedOutput("status".to_owned())),
        };

        assert!(matches!(
            FfiStashError::from(op_failed),
            FfiStashError::OperationFailed {
                malformed_context: Some(ref ctx),
                invalid_selection: false,
                ..
            } if ctx == "status"
        ));

        assert_eq!(
            FfiStashError::from(StashError::StashChanged),
            FfiStashError::StashChanged
        );
        assert_eq!(
            FfiStashError::from(StashError::Cancelled),
            FfiStashError::Cancelled
        );
        assert_eq!(
            FfiStashError::from(StashError::InvalidSelection),
            FfiStashError::InvalidSelection
        );
    }
}
