//! 引用快照、分支校验、读写与比较的 UniFFI 函数。

use std::{collections::HashMap, sync::Arc};

use spooky_core::references::{branches, comparison, metadata, names, snapshot};

use crate::git::{FfiGitOperationSink, FfiGitRunner, wrap_operation_sink};
use crate::runtime::FfiCancelToken;

use super::{
    FfiBranchComparison, FfiBranchCondition, FfiBranchFlag, FfiBranchMetadata,
    FfiReferenceDivergence, FfiReferenceError, FfiReferenceSnapshot, FfiRepositoryReference,
    run_reference_task,
};

/// 从调用方接收的新建分支参数。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBranchCreation {
    /// 分支短名。
    pub name: String,

    /// Git 可解析的提交起点。
    pub start: String,

    /// 是否将起点分支设为上游。
    pub track: bool,

    /// 是否在同一条命令里检出。
    pub checkout: bool,

    /// 是否置顶。
    pub pinned: bool,

    /// 父分支的完整引用名。
    pub parent: Option<String>,
}

/// 一个本地分支在远端的跟踪位置。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRemoteUpstream {
    /// Git 远端名。
    pub remote: String,

    /// 远端仓库的完整引用名。
    pub branch: String,
}

/// 清理输入时已知非法的引用字符。
#[uniffi::export]
pub fn reference_normalize_name(value: String, branch: bool) -> String {
    names::normalize_name(&value, branch)
}

/// 供 Swift 基准选择器使用的标准分支短名。
#[uniffi::export]
pub fn reference_standard_base_names() -> Vec<String> {
    snapshot::STANDARD_BASE_NAMES
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// 从同一份快照得出仍存在的比较基准。
#[uniffi::export]
pub fn reference_base_branches(
    references: Vec<FfiRepositoryReference>,
    metadata: HashMap<String, FfiBranchMetadata>,
) -> Vec<String> {
    let references: Vec<_> = references.into_iter().map(Into::into).collect();
    let metadata = metadata
        .into_iter()
        .map(|(name, value)| (name, value.into()))
        .collect();
    snapshot::base_branches(&references, &metadata)
}

/// 按照快照里的引用顺序返回本地分支的整理状态。
#[uniffi::export]
pub fn reference_conditions(
    references: Vec<FfiRepositoryReference>,
    metadata: HashMap<String, FfiBranchMetadata>,
    bases: Option<Vec<String>>,
) -> Vec<FfiBranchCondition> {
    let references: Vec<_> = references.into_iter().map(Into::into).collect();
    let metadata = metadata
        .into_iter()
        .map(|(name, value)| (name, value.into()))
        .collect();

    let mut conditions = snapshot::conditions(&references, &metadata, bases);

    references
        .iter()
        .filter_map(|reference| conditions.remove_entry(&reference.id).map(Into::into))
        .collect()
}

/// 供撤销操作复用的固定推送参数。
#[uniffi::export]
pub fn reference_push_command(remote: String) -> Vec<String> {
    branches::push_command(&remote)
}

/// 并发读取引用、远端与分支配置。
#[uniffi::export]
pub async fn reference_snapshot(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiReferenceSnapshot, FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        Ok(snapshot::snapshot(&runner, cancel_token.inner())
            .await?
            .into())
    })
    .await
}

/// 按哈希读取双向提交计数。
#[uniffi::export]
pub async fn reference_divergence(
    runner: Arc<FfiGitRunner>,
    local: String,
    upstream: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiReferenceDivergence, FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        Ok(
            comparison::divergence(&runner, &local, &upstream, cancel_token.inner())
                .await?
                .into(),
        )
    })
    .await
}

/// 查询同一快照内各分支相对上游或父分支的计数。
#[uniffi::export]
pub async fn reference_divergences(
    runner: Arc<FfiGitRunner>,
    references: Vec<FfiRepositoryReference>,
    metadata: Option<HashMap<String, FfiBranchMetadata>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<HashMap<String, FfiReferenceDivergence>, FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        Ok({
            let references: Vec<_> = references.into_iter().map(Into::into).collect();
            let metadata = metadata.map(|metadata| {
                metadata
                    .into_iter()
                    .map(|(name, value)| (name, value.into()))
                    .collect()
            });

            comparison::divergences(&runner, &references, metadata, cancel_token.inner())
                .await?
                .into_iter()
                .map(|(name, value)| (name, value.into()))
                .collect()
        })
    })
    .await
}

/// 比较多个分支相对同一基准的提交数与合并结论。
#[uniffi::export]
pub async fn reference_compare(
    runner: Arc<FfiGitRunner>,
    branches: HashMap<String, String>,
    base: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<HashMap<String, FfiBranchComparison>, FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        Ok(
            comparison::compare(&runner, &branches, &base, cancel_token.inner())
                .await?
                .into_iter()
                .map(|(name, value)| (name, value.into()))
                .collect(),
        )
    })
    .await
}

/// 查询两个提交的公共祖先。
#[uniffi::export]
pub async fn reference_fork_point(
    runner: Arc<FfiGitRunner>,
    branch: String,
    base: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        Ok(comparison::fork_point(&runner, &branch, &base, cancel_token.inner()).await?)
    })
    .await
}

/// 校验本地分支短名。
#[uniffi::export]
pub async fn reference_validate_branch(
    runner: Arc<FfiGitRunner>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        names::validate_branch(&runner, &name, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 校验标签短名。
#[uniffi::export]
pub async fn reference_validate_tag(
    runner: Arc<FfiGitRunner>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        names::validate_tag(&runner, &name, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 校验远端名。
#[uniffi::export]
pub async fn reference_validate_remote(
    runner: Arc<FfiGitRunner>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        names::validate_remote(&runner, &name, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 校验 fetch 或 push 的 refspec。
#[uniffi::export]
pub async fn reference_validate_refspec(
    runner: Arc<FfiGitRunner>,
    refspec: String,
    push: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        names::validate_refspec(&runner, &refspec, push, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 创建分支及其附加属性。
#[uniffi::export]
pub async fn reference_create_branch(
    runner: Arc<FfiGitRunner>,
    creation: FfiBranchCreation,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        {
            let request = branches::BranchCreation {
                name: &creation.name,
                start: &creation.start,
                track: creation.track,
                checkout: creation.checkout,
                pinned: creation.pinned,
                parent: creation.parent.as_deref(),
            };

            branches::create(&runner, request, cancel_token.inner()).await?
        };
        Ok(())
    })
    .await
}

/// 只检出指定完整名称的本地分支。
#[uniffi::export]
pub async fn reference_checkout(
    runner: Arc<FfiGitRunner>,
    branch: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::checkout(&runner, &branch, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 先核对工作树占用，再设上游并检出分支。
#[uniffi::export]
pub async fn reference_checkout_tracking(
    runner: Arc<FfiGitRunner>,
    branch: String,
    upstream: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::checkout_tracking(&runner, &branch, &upstream, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 为本地分支设置上游。
#[uniffi::export]
pub async fn reference_set_upstream(
    runner: Arc<FfiGitRunner>,
    branch: String,
    upstream: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::set_upstream(&runner, &branch, &upstream, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 清除本地分支的上游。
#[uniffi::export]
pub async fn reference_unset_upstream(
    runner: Arc<FfiGitRunner>,
    branch: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::unset_upstream(&runner, &branch, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 重命名本地分支及其父分支关系。
#[uniffi::export]
pub async fn reference_rename_branch(
    runner: Arc<FfiGitRunner>,
    branch: String,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::rename(&runner, &branch, &name, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 成批删除本地分支。
#[uniffi::export]
pub async fn reference_delete_branches(
    runner: Arc<FfiGitRunner>,
    branches: Vec<String>,
    force: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::delete(&runner, &branches, force, cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 删除本地分支，按需删远端上游。
#[uniffi::export]
pub async fn reference_delete_branch_with_upstream(
    runner: Arc<FfiGitRunner>,
    branch: String,
    force: bool,
    deleting_upstream: bool,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::delete_with_upstream(
            &runner,
            &branch,
            force,
            deleting_upstream,
            wrap_operation_sink(sink),
            cancel_token.inner(),
        )
        .await?;
        Ok(())
    })
    .await
}

/// 快进指定分支到上游，转发 Git 输出。
#[uniffi::export]
pub async fn reference_fast_forward(
    runner: Arc<FfiGitRunner>,
    branch: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::fast_forward(
            &runner,
            &branch,
            wrap_operation_sink(sink),
            cancel_token.inner(),
        )
        .await?;
        Ok(())
    })
    .await
}

/// 一次推送删除若干远端分支。
#[uniffi::export]
pub async fn reference_delete_remote_branches(
    runner: Arc<FfiGitRunner>,
    branches: Vec<String>,
    remote: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::delete_remote_branches(
            &runner,
            &branches,
            &remote,
            wrap_operation_sink(sink),
            cancel_token.inner(),
        )
        .await?;
        Ok(())
    })
    .await
}

/// 通过两次带租约的推送重命名远端分支。
#[uniffi::export]
pub async fn reference_rename_remote_branch(
    runner: Arc<FfiGitRunner>,
    name: String,
    remote: String,
    new_name: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        branches::rename_remote_branch(
            &runner,
            &name,
            &remote,
            &new_name,
            wrap_operation_sink(sink),
            cancel_token.inner(),
        )
        .await?;
        Ok(())
    })
    .await
}

/// 返回分支在远端的原始上游引用。
#[uniffi::export]
pub async fn reference_remote_upstream(
    runner: Arc<FfiGitRunner>,
    branch: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<FfiRemoteUpstream>, FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        Ok(
            branches::remote_upstream(&runner, &branch, cancel_token.inner())
                .await?
                .map(|upstream| FfiRemoteUpstream {
                    remote: upstream.remote,
                    branch: upstream.branch,
                }),
        )
    })
    .await
}

/// 解析可指向提交的 Git 表达式。
#[uniffi::export]
pub async fn reference_resolve(
    runner: Arc<FfiGitRunner>,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<String, FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        Ok(branches::resolve(&runner, &revision, cancel_token.inner()).await?)
    })
    .await
}

/// 读取本地分支附加信息。
#[uniffi::export]
pub async fn reference_metadata(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<HashMap<String, FfiBranchMetadata>, FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        Ok(metadata::read(&runner, cancel_token.inner())
            .await?
            .into_iter()
            .map(|(name, value)| (name, value.into()))
            .collect())
    })
    .await
}

/// 在一个事务里修改一批分支标记。
#[uniffi::export]
pub async fn reference_set_flag(
    runner: Arc<FfiGitRunner>,
    branches: Vec<String>,
    flag: FfiBranchFlag,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        metadata::set_flag(&runner, &branches, flag.into(), cancel_token.inner()).await?;
        Ok(())
    })
    .await
}

/// 写入或删除分支的父分支配置。
#[uniffi::export]
pub async fn reference_set_parent(
    runner: Arc<FfiGitRunner>,
    branch: String,
    parent: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    run_reference_task(runner.inner().clone(), move |runner| async move {
        metadata::set_parent(&runner, &branch, parent.as_deref(), cancel_token.inner()).await?;
        Ok(())
    })
    .await
}
