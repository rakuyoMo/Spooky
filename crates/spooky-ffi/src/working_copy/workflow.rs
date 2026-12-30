//! 进行中操作进度、冲突处理、序列推进、提交写入、身份与签名密钥及图片 Diff 的 UniFFI 接口。

use std::sync::Arc;

use spooky_core::foundation::SecretBytes;
use spooky_core::working_copy::{
    self, CreateGpgKeyRequest, DiffImageRequest, OperationProgress, StatusEntry,
};

use crate::git::FfiGitRunner;
use crate::runtime::FfiCancelToken;
use crate::ssh::FfiKeyValue;

use super::{
    FfiCommitConfiguration, FfiConflictContents, FfiConflictVersion, FfiDiffImageContents,
    FfiDiffImageRequest, FfiGnuPgVersion, FfiGpgKeyAlgorithm, FfiGpgKeyError, FfiGpgKeyExpiration,
    FfiLocalGpgAvailability, FfiOperationProgress, FfiRepositoryOperationState, FfiSigningKey,
    FfiStateFileEntry, FfiStatusEntry, FfiWorkingCopyContext, FfiWorkingCopyServiceError,
    run_working_copy_task, state_files_map,
};

/// 批量读取仓库 Git 目录中的状态文件，按输入名称顺序返回读取条目。
#[uniffi::export]
pub async fn working_copy_state_files(
    runner: Arc<FfiGitRunner>,
    names: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiStateFileEntry>, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut files = working_copy::state_files(&core, &refs, token).await?;

        Ok(names
            .into_iter()
            .map(|name| {
                let content = files.remove(&name).flatten();
                FfiStateFileEntry { name, content }
            })
            .collect())
    })
    .await
}

/// 由状态文件快照与当前 HEAD 判断进行中的操作进度。
#[uniffi::export]
pub fn working_copy_operation_progress_from_files(
    files: Vec<FfiStateFileEntry>,
    head: Option<String>,
) -> Option<FfiOperationProgress> {
    let map = state_files_map(files);
    OperationProgress::from_files(&map, head.as_deref()).map(Into::into)
}

/// 并发读取最近一次提交信息与进行中的状态文件快照，组装 `FfiWorkingCopyContext`。
#[uniffi::export]
pub async fn working_copy_context(
    runner: Arc<FfiGitRunner>,
    head: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiWorkingCopyContext, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::context(&core, head.as_deref(), token)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 并发读取冲突文件的索引三方对象与工作区当前文件内容。
#[uniffi::export]
pub async fn working_copy_conflict_contents(
    runner: Arc<FfiGitRunner>,
    entry: FfiStatusEntry,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiConflictContents, FfiWorkingCopyServiceError> {
    let core_entry: StatusEntry = entry.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::conflict_contents(&core, &core_entry, token)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 把冲突文件的工作区恢复到指定版本，索引里的冲突保持不变。
#[uniffi::export]
pub async fn working_copy_restore_conflicts(
    runner: Arc<FfiGitRunner>,
    entries: Vec<FfiStatusEntry>,
    version: FfiConflictVersion,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
    let core_version = version.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::restore_conflicts(&core, &core_entries, core_version, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 采用一侧后立即通过 Git 标记解决，缺失的一侧对应删除。
#[uniffi::export]
pub async fn working_copy_resolve_conflicts(
    runner: Arc<FfiGitRunner>,
    entries: Vec<FfiStatusEntry>,
    theirs: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::resolve(&core, &core_entries, theirs, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 中止、继续或跳过进行中的仓库操作；序列继续或跳过停在下一步冲突上时正常返回。
#[uniffi::export]
pub async fn working_copy_finish_operation(
    runner: Arc<FfiGitRunner>,
    operation: FfiRepositoryOperationState,
    action: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let core_op = operation.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::finish(&core, core_op, &action, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 用编辑后的信息提交序列当前一步，再继续处理后续步骤；后续步骤停在冲突上时正常返回。
#[expect(
    clippy::too_many_arguments,
    reason = "显式透传序列操作、提交文本、空提交开关、写前基准与取消令牌以对齐核心契约"
)]
#[uniffi::export]
pub async fn working_copy_continue_sequence(
    runner: Arc<FfiGitRunner>,
    operation: FfiRepositoryOperationState,
    subject: String,
    body: String,
    allow_empty: bool,
    expected_head: Option<String>,
    expected_index_baseline: Option<String>,
    expected_theirs: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let core_op = operation.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::continue_sequence(
            &core,
            core_op,
            &subject,
            &body,
            allow_empty,
            expected_head.as_deref(),
            expected_index_baseline.as_deref(),
            expected_theirs.as_deref(),
            token,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 判断操作是否停在待解决的冲突上。
#[uniffi::export]
pub async fn working_copy_stopped_on_conflicts(
    runner: Arc<FfiGitRunner>,
    marker: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<bool, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::stopped_on_conflicts(&core, &marker, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 执行提交：NFC 与 UTF-8 只作用于提交信息，签名行为完全由仓库配置决定。
#[expect(
    clippy::too_many_arguments,
    reason = "显式透传提交文本、各控制开关、写前基准与取消令牌以对齐核心契约"
)]
#[uniffi::export]
pub async fn working_copy_commit(
    runner: Arc<FfiGitRunner>,
    subject: String,
    body: String,
    amend: bool,
    sign_off: bool,
    skip_hooks: bool,
    allow_empty: bool,
    expected_amend_head: Option<String>,
    expected_index_baseline: Option<String>,
    verify_operation: bool,
    expected_operation: Option<FfiRepositoryOperationState>,
    expected_theirs: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::commit(
            &core,
            &subject,
            &body,
            amend,
            sign_off,
            skip_hooks,
            allow_empty,
            expected_amend_head.as_deref(),
            expected_index_baseline.as_deref(),
            verify_operation,
            expected_operation.map(Into::into),
            expected_theirs.as_deref(),
            token,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 并发读取提交相关 Git 配置与提交钩子存在性。
#[uniffi::export]
pub async fn working_copy_commit_configuration(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiCommitConfiguration, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::commit_configuration(&core, token)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 改写当前仓库本地配置的提交人身份；带签名密钥时同时写入密钥与推导出的签名格式。
#[uniffi::export]
pub async fn working_copy_apply_identity(
    runner: Arc<FfiGitRunner>,
    name: String,
    email: String,
    signing_key: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::apply_identity(&core, &name, &email, signing_key.as_deref(), token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 把提交人姓名与邮箱写进仓库所在机器上当前用户的全局 Git 配置。
#[uniffi::export]
pub async fn working_copy_apply_global_identity(
    runner: Arc<FfiGitRunner>,
    name: String,
    email: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::apply_global_identity(&core, &name, &email, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 删除仓库本地配置里的提交人姓名与邮箱，签名配置保持不变。
#[uniffi::export]
pub async fn working_copy_clear_identity(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::clear_identity(&core, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 并发列出本机可用的签名密钥：OpenPGP 私钥在前、SSH agent 密钥在后。
#[uniffi::export]
pub async fn working_copy_list_local_signing_keys(
    configured_gpg_program: Option<String>,
    gpg_search_paths: Vec<String>,
    ssh_add_executable: String,
    ssh_env_overrides: Vec<FfiKeyValue>,
    cancel_token: Arc<FfiCancelToken>,
) -> Vec<FfiSigningKey> {
    let env_pairs: Vec<(String, String)> = ssh_env_overrides.into_iter().map(Into::into).collect();
    let token = cancel_token.inner();

    // `list_local_signing_keys` 内部调用 Tokio 异步子进程与并发任务，需调度到共享 Tokio 运行时。
    spooky_core::runtime::spawn(async move {
        working_copy::list_local_signing_keys(
            configured_gpg_program.as_deref(),
            &gpg_search_paths,
            &ssh_add_executable,
            &env_pairs,
            &token,
        )
        .await
        .into_iter()
        .map(Into::into)
        .collect()
    })
    .await
    .unwrap_or_default()
}

/// 统一探测本机可用的 GPG 程序与版本；已配置 `gpg.program` 时仅校验该程序，否则按搜索目录依次查找 `gpg` 与 `gpg2`。
#[uniffi::export]
pub async fn working_copy_resolve_local_gpg(
    configured_program: Option<String>,
    search_paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> FfiLocalGpgAvailability {
    let token = cancel_token.inner();

    spooky_core::runtime::spawn(async move {
        working_copy::resolve_local_gpg(configured_program.as_deref(), &search_paths, &token)
            .await
            .into()
    })
    .await
    .unwrap_or(FfiLocalGpgAvailability::NotFound)
}

/// 读取当前仓库生效的 `gpg.openpgp.program` 或 `gpg.program` 路径；未配置时返回 `None`。
#[uniffi::export]
pub async fn working_copy_effective_gpg_program(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<String>, FfiWorkingCopyServiceError> {
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::effective_gpg_program(&core, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 在本机 GPG 钥匙环中以纯内存批处理方式新建签名专用 GPG 密钥并返回其签名密钥记录。
#[expect(
    clippy::too_many_arguments,
    reason = "显式透传表单字段、本机探测配置与取消令牌以对齐 UniFFI 扁平接口约定"
)]
#[uniffi::export]
pub async fn working_copy_create_local_gpg_key(
    name: String,
    email: String,
    passphrase: String,
    algorithm: FfiGpgKeyAlgorithm,
    expiration: FfiGpgKeyExpiration,
    configured_program: Option<String>,
    search_paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiSigningKey, FfiGpgKeyError> {
    // 入口即接管口令字节所有权，保证调度失败或提前取消时自动擦零。
    let secret_passphrase = SecretBytes::from_string(passphrase);
    let token = cancel_token.inner();

    spooky_core::runtime::spawn(async move {
        let request = CreateGpgKeyRequest {
            name,
            email,
            passphrase: secret_passphrase,
            algorithm: algorithm.into(),
            expiration: expiration.into(),
        };

        working_copy::create_local_gpg_key(
            request,
            configured_program.as_deref(),
            &search_paths,
            &token,
        )
        .await
        .map(Into::into)
        .map_err(Into::into)
    })
    .await
    .unwrap_or(Err(FfiGpgKeyError::GenerationFailed { exit_code: None }))
}

/// 预检远端服务器仓库生效的 GPG 程序是否可用且满足最低版本要求（`2.1.0`）。
#[uniffi::export]
pub async fn working_copy_check_remote_gpg(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiGnuPgVersion, FfiGpgKeyError> {
    let core = runner.inner().clone();
    let token = cancel_token.inner();

    spooky_core::runtime::spawn(async move {
        working_copy::check_remote_gpg(&core, token)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
    .unwrap_or(Err(FfiGpgKeyError::RemoteGpgUnavailable {
        exit_code: None,
    }))
}

/// 先预检远端 GPG，再从本机导出私钥并经加密 SSH 通道导入服务器与写入 `ultimate` 信任度。
#[uniffi::export]
pub async fn working_copy_import_local_gpg_key_to_remote(
    runner: Arc<FfiGitRunner>,
    fingerprint: String,
    passphrase: String,
    configured_local_program: Option<String>,
    local_search_paths: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiGpgKeyError> {
    // 入口即接管口令字节所有权，保证调度失败或提前取消时自动擦零。
    let secret_passphrase = SecretBytes::from_string(passphrase);
    let core = runner.inner().clone();
    let token = cancel_token.inner();

    spooky_core::runtime::spawn(async move {
        working_copy::import_gpg_key_to_remote(
            &core,
            &fingerprint,
            secret_passphrase,
            configured_local_program.as_deref(),
            &local_search_paths,
            token,
        )
        .await
        .map_err(Into::into)
    })
    .await
    .unwrap_or(Err(FfiGpgKeyError::RemoteImportFailed { exit_code: None }))
}

/// 仅对已导入远端服务器的指定指纹核对私钥并幂等写入 `ultimate` 信任度，不重新导出或重传私钥。
#[uniffi::export]
pub async fn working_copy_trust_remote_gpg_key(
    runner: Arc<FfiGitRunner>,
    fingerprint: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiGpgKeyError> {
    let core = runner.inner().clone();
    let token = cancel_token.inner();

    spooky_core::runtime::spawn(async move {
        working_copy::trust_remote_gpg_key(&core, &fingerprint, token)
            .await
            .map_err(Into::into)
    })
    .await
    .unwrap_or(Err(FfiGpgKeyError::RemoteTrustFailed { exit_code: None }))
}

/// 由字面 SSH 公钥算出 `SHA256:` 指纹；不是字面公钥或无法解码时返回 `None`。
#[uniffi::export]
pub fn working_copy_ssh_literal_fingerprint(configured: String) -> Option<String> {
    working_copy::ssh_literal_fingerprint(&configured)
}

/// 检查本机程序是否可执行并读取其 GnuPG 版本号；不可执行或不是 GnuPG 时返回 `None`。
#[uniffi::export]
pub async fn working_copy_gnu_pg_version(
    program: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Option<FfiGnuPgVersion> {
    let token = cancel_token.inner();

    // `gnu_pg_version` 通过 Tokio 执行本机子进程，需调度到共享 Tokio 运行时。
    spooky_core::runtime::spawn(async move {
        working_copy::gnu_pg_version(&program, &token)
            .await
            .map(Into::into)
    })
    .await
    .unwrap_or(None)
}

/// 并发读取图片 Diff 两侧内容；遇 Git LFS 指针时自动读取仓库 LFS 存储对象。
#[uniffi::export]
pub async fn working_copy_diff_image_contents(
    runner: Arc<FfiGitRunner>,
    request: FfiDiffImageRequest,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiDiffImageContents, FfiWorkingCopyServiceError> {
    let core_request: DiffImageRequest = request.into();
    let token = cancel_token.inner();

    run_working_copy_task(runner.inner().clone(), move |core| async move {
        working_copy::diff_image_contents(&core, &core_request, token)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}
