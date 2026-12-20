//! 工作区状态读取、Diff 快照采样、块级与按行补丁写回及暂存 / 丢弃 / 恢复的 UniFFI 接口。

use std::sync::Arc;

use spooky_core::working_copy::{self, ApplyPatchRequest, DiffOptions, StatusEntry};

use crate::git::{FfiGitRunner, FfiTrashedItem};
use crate::history::FfiDiffOptions;
use crate::runtime::FfiCancelToken;

use super::{
    FfiApplyPatchRequest, FfiDiffSide, FfiDiffSnapshotResult, FfiFileRemoval, FfiIndexFile,
    FfiStatusEntry, FfiWorkingCopyServiceError, FfiWorkingCopyStatus, run_working_copy_task,
};

/// 读取工作区状态。
#[uniffi::export]
pub async fn working_copy_load_status(
    runner: Arc<FfiGitRunner>,
    collapses_untracked_directories: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiWorkingCopyStatus, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::load_status(&core, collapses_untracked_directories, token)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 读取暂存区里的全部索引文件清单；冲突文件的多个 stage 只列出一次。
#[uniffi::export]
pub async fn working_copy_index_files(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiIndexFile>, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::index_files(&core, token)
            .await
            .map(|files| files.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    })
    .await
}

/// 读取被忽略的文件与目录清单；整目录被忽略时只列一项，路径以 `/` 结尾。
#[uniffi::export]
pub async fn working_copy_ignored_files(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<String>, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::ignored_files(&core, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 按显示选项读取一侧的单文件补丁；重命名条目校验前后状态一致性。
#[uniffi::export]
pub async fn working_copy_patch(
    runner: Arc<FfiGitRunner>,
    entry: FfiStatusEntry,
    side: FfiDiffSide,
    options: FfiDiffOptions,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<u8>, FfiWorkingCopyServiceError> {
    let core_entry: StatusEntry = entry.into();
    let core_side = side.into();
    let core_options: DiffOptions = options.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::patch(&core, &core_entry, core_side, core_options, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 加载单文件工作区 Diff；补丁超出警告阈值且未要求展开、也非二进制时跳过解析。
#[uniffi::export]
pub async fn working_copy_diff(
    runner: Arc<FfiGitRunner>,
    entry: FfiStatusEntry,
    side: FfiDiffSide,
    options: FfiDiffOptions,
    warning_kilobytes: u64,
    show_large: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiDiffSnapshotResult, FfiWorkingCopyServiceError> {
    let core_entry: StatusEntry = entry.into();
    let core_side = side.into();
    let core_options: DiffOptions = options.into();
    let threshold_kb = usize::try_from(warning_kilobytes).unwrap_or(usize::MAX);
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        let result = working_copy::diff(
            &core,
            &core_entry,
            core_side,
            core_options,
            threshold_kb,
            show_large,
            token,
        )
        .await?;

        FfiDiffSnapshotResult::try_from(result).map_err(Into::into)
    })
    .await
}

/// 按生成快照时的显示选项重新取样并比对指纹，判断文件或暂存区是否仍处于同一状态。
#[uniffi::export]
pub async fn working_copy_is_current(
    runner: Arc<FfiGitRunner>,
    entry: FfiStatusEntry,
    options: FfiDiffOptions,
    fingerprint: Vec<u8>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<bool, FfiWorkingCopyServiceError> {
    let core_entry: StatusEntry = entry.into();
    let core_options: DiffOptions = options.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::is_current(&core, &core_entry, core_options, &fingerprint, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 按块或按行应用工作区补丁，在同一仓库写锁内完成核对、预检与写回。
#[uniffi::export]
pub async fn working_copy_apply(
    runner: Arc<FfiGitRunner>,
    request: FfiApplyPatchRequest,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let core_request: ApplyPatchRequest = request.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::apply(&core, &core_request, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 暂存或取消暂存指定状态条目，经 NUL 路径输入按字面匹配。
#[uniffi::export]
pub async fn working_copy_stage(
    runner: Arc<FfiGitRunner>,
    entries: Vec<FfiStatusEntry>,
    staged: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::stage(&core, &core_entries, staged, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在仓库写锁内获取当前状态并暂存或取消暂存全部符合条件的工作区条目。
#[uniffi::export]
pub async fn working_copy_stage_all(
    runner: Arc<FfiGitRunner>,
    staged: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::stage_all(&core, staged, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 丢弃选中条目的暂存与工作区改动；移进废纸篓的未跟踪条目随结果返回。
#[uniffi::export]
pub async fn working_copy_discard(
    runner: Arc<FfiGitRunner>,
    entries: Vec<FfiStatusEntry>,
    removal: FfiFileRemoval,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiTrashedItem>, FfiWorkingCopyServiceError> {
    let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
    let core_removal = removal.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::discard(&core, &core_entries, core_removal, token)
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    })
    .await
}

/// 把所选路径的暂存区与工作区恢复到指定提交或引用。
#[uniffi::export]
pub async fn working_copy_restore(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::restore(&core, &paths, &revision, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 计算工作区文件内容的原始 Git 对象哈希（不做过滤器转换）；缺失或无法读取时返回 `None`。
#[uniffi::export]
pub async fn working_copy_worktree_hash(
    runner: Arc<FfiGitRunner>,
    path: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::worktree_hash(&core, &path, token)
            .await
            .map_err(Into::into)
    })
    .await
}
