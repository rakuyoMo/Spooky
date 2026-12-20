//! 工作区文件删除、撤销删除、停止跟踪、重命名、标记维护、忽略规则与补丁前像校验的 UniFFI 接口。

use std::sync::Arc;

use spooky_core::git::TrashedItem;
use spooky_core::working_copy::{self, TrackedIndexEntries};

use crate::git::{FfiGitRunner, FfiTrashedItem};
use crate::runtime::FfiCancelToken;

use super::{
    FfiFileRemoval, FfiIgnoreFile, FfiIgnorePatternScope, FfiTrackedIndexEntries,
    FfiWorkingCopyServiceError, run_working_copy_task,
};

/// 删除工作区文件与目录，并将其中已跟踪文件从索引移除。
#[uniffi::export]
pub async fn working_copy_delete(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    removal: FfiFileRemoval,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiTrashedItem>, FfiWorkingCopyServiceError> {
    let core_removal = removal.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::delete(&core, &paths, core_removal, token)
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    })
    .await
}

/// 查询指定路径下已跟踪文件的索引项与 assume-unchanged 标记；目录展开成其中的文件。
#[uniffi::export]
pub async fn working_copy_tracked_index_entries(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiTrackedIndexEntries, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::tracked_index_entries(&core, &paths, token)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 撤销删除：核对仓库状态后将废纸篓项放回，并恢复索引项与 assume-unchanged 标记。
#[uniffi::export]
pub async fn working_copy_restore_deleted(
    runner: Arc<FfiGitRunner>,
    trashed: Vec<FfiTrashedItem>,
    entries: FfiTrackedIndexEntries,
    contents: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let core_trashed: Vec<TrashedItem> = trashed.into_iter().map(Into::into).collect();
    let core_entries: TrackedIndexEntries = entries.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::restore_deleted(
            &core,
            &core_trashed,
            &core_entries,
            contents.as_deref(),
            token,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 停止跟踪指定路径：仅从暂存区移除，工作区文件保留。
#[uniffi::export]
pub async fn working_copy_untrack(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::untrack(&core, &paths, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 移动或重命名文件：已跟踪文件走 `git mv`，未跟踪文件走仓库文件服务。
#[uniffi::export]
pub async fn working_copy_move_path(
    runner: Arc<FfiGitRunner>,
    path: String,
    destination: String,
    tracked: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::move_path(&core, &path, &destination, tracked, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 设置或清除 assume-unchanged 标记；若存在不在暂存区的路径则整批失败。
#[uniffi::export]
pub async fn working_copy_set_assume_unchanged(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    assume_unchanged: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::set_assume_unchanged(&core, &paths, assume_unchanged, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 查询指定路径里当前已标为 assume-unchanged 的路径；不在暂存区的路径不会出现。
#[uniffi::export]
pub async fn working_copy_assumed_unchanged(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<String>, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::assumed_unchanged(&core, &paths, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 查询指定路径中 Git 视为二进制的文件（内容含 NUL 或属性取消了 `text`）。
#[uniffi::export]
pub async fn working_copy_binary_paths(
    runner: Arc<FfiGitRunner>,
    paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<String>, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::binary_paths(&core, &paths, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 将不重复的忽略规则追加到 `.gitignore` 或 `info/exclude` 末尾；文件不存在时新建。
#[uniffi::export]
pub async fn working_copy_add_ignore_patterns(
    runner: Arc<FfiGitRunner>,
    patterns: Vec<String>,
    file: FfiIgnoreFile,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let core_file = file.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::add_ignore_patterns(&core, &patterns, core_file, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 提取文件名的扩展名；无 `.` 或仅以 `.` 开头的隐藏文件返回空串。
#[uniffi::export]
pub fn working_copy_path_extension(name: String) -> String {
    working_copy::path_extension(&name)
}

/// 由所选路径与范围生成去重后的字面忽略规则。
#[uniffi::export]
pub fn working_copy_ignore_patterns(
    paths: Vec<String>,
    scope: FfiIgnorePatternScope,
) -> Vec<String> {
    working_copy::ignore_patterns(&paths, scope.into())
}

/// 把补丁应用到工作区：先预检，再核对前像哈希与当前文件一致，全通过后正式写入。
#[uniffi::export]
pub async fn working_copy_apply_patch(
    runner: Arc<FfiGitRunner>,
    patch: Vec<u8>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::apply_patch(&core, &patch, token)
            .await
            .map_err(Into::into)
    })
    .await
}
