//! 分支自动归档、远端自动获取时间戳与主机别名跨存储迁移的 UniFFI 无状态导出函数。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use spooky_core::engine::host_aliases::HostAliasRecordsEngine;
use spooky_core::engine::storage::{BranchArchivingEngine, RemoteFetchTimesEngine};
use spooky_core::references::snapshot::{BranchCondition, ReferenceSnapshot};

use crate::references::{FfiBranchCondition, FfiBranchMetadata, FfiRepositoryReference};

use super::{
    FfiBookmarkEngine, FfiEngineRepositoryLocation, FfiFilePersistence, FfiPersistenceAdapter,
    FfiPersistencePort, FfiSecretStoreAdapter, FfiSecretStorePort,
};

/// 判断指定仓库是否已到分支自动归档检查周期。
#[uniffi::export]
pub fn ffi_branch_archiving_is_due(
    repository: FfiEngineRepositoryLocation,
    persistence: Box<dyn FfiPersistencePort>,
    now_unix_secs: f64,
) -> bool {
    let adapter = FfiPersistenceAdapter::new(persistence);
    BranchArchivingEngine::is_due(&repository.into(), &adapter, now_unix_secs)
}

/// 使用 Rust 原生 `FfiFilePersistence` 判断指定仓库是否已到分支自动归档检查周期。
#[uniffi::export]
pub fn ffi_branch_archiving_is_due_in_file(
    repository: FfiEngineRepositoryLocation,
    persistence: Arc<FfiFilePersistence>,
    now_unix_secs: f64,
) -> bool {
    BranchArchivingEngine::is_due(
        &repository.into(),
        persistence.inner().as_ref(),
        now_unix_secs,
    )
}

/// 记下指定仓库本次分支自动归档检查的时刻。
#[uniffi::export]
pub fn ffi_branch_archiving_record_check(
    repository: FfiEngineRepositoryLocation,
    persistence: Box<dyn FfiPersistencePort>,
    now_unix_secs: f64,
) {
    let adapter = FfiPersistenceAdapter::new(persistence);
    BranchArchivingEngine::record_check(&repository.into(), &adapter, now_unix_secs);
}

/// 向 Rust 原生 `FfiFilePersistence` 记下指定仓库本次分支自动归档检查的时刻。
#[uniffi::export]
pub fn ffi_branch_archiving_record_check_in_file(
    repository: FfiEngineRepositoryLocation,
    persistence: Arc<FfiFilePersistence>,
    now_unix_secs: f64,
) {
    BranchArchivingEngine::record_check(
        &repository.into(),
        persistence.inner().as_ref(),
        now_unix_secs,
    );
}

/// 判断单个分支整理状态在指定时刻是否早于 `stale_months` 个日历月。
#[uniffi::export]
pub fn ffi_branch_archiving_is_branch_stale(
    condition: FfiBranchCondition,
    stale_months: i64,
    now_unix_secs: f64,
) -> bool {
    let core_condition: BranchCondition = condition.into();
    BranchArchivingEngine::is_branch_stale(&core_condition, stale_months, now_unix_secs)
}

/// 筛选建议归档的本地分支列表。
#[uniffi::export]
pub fn ffi_branch_archiving_candidates(
    references: Vec<FfiRepositoryReference>,
    metadata: HashMap<String, FfiBranchMetadata>,
    conditions: Vec<FfiBranchCondition>,
    stale_months: i64,
    automatic: bool,
    merged_on_server: Vec<String>,
    now_unix_secs: f64,
) -> Vec<FfiRepositoryReference> {
    let snapshot = ReferenceSnapshot {
        references: references.into_iter().map(Into::into).collect(),
        remotes: Vec::new(),
        metadata: metadata.into_iter().map(|(k, v)| (k, v.into())).collect(),
        remote_settings_digests: HashMap::new(),
    };

    let condition_map: HashMap<String, BranchCondition> = conditions
        .into_iter()
        .map(|item| {
            let key = item.reference.clone();
            (key, item.into())
        })
        .collect();

    let merged: HashSet<String> = merged_on_server.into_iter().collect();

    BranchArchivingEngine::candidates(
        &snapshot,
        &condition_map,
        stale_months,
        automatic,
        &merged,
        now_unix_secs,
    )
    .into_iter()
    .map(Into::into)
    .collect()
}

/// 读取指定仓库下某远端的上次获取时间戳（Unix 秒）。
#[uniffi::export]
pub fn ffi_remote_fetch_times_last_fetch(
    remote: String,
    repository: FfiEngineRepositoryLocation,
    persistence: Box<dyn FfiPersistencePort>,
) -> Option<f64> {
    let adapter = FfiPersistenceAdapter::new(persistence);
    RemoteFetchTimesEngine::last_fetch(&remote, &repository.into(), &adapter)
}

/// 从 Rust 原生 `FfiFilePersistence` 读取指定仓库下某远端的上次获取时间戳（Unix 秒）。
#[uniffi::export]
pub fn ffi_remote_fetch_times_last_fetch_in_file(
    remote: String,
    repository: FfiEngineRepositoryLocation,
    persistence: Arc<FfiFilePersistence>,
) -> Option<f64> {
    RemoteFetchTimesEngine::last_fetch(&remote, &repository.into(), persistence.inner().as_ref())
}

/// 记下指定远端开始获取的时间戳（Unix 秒）。
#[uniffi::export]
pub fn ffi_remote_fetch_times_record(
    remote: String,
    repository: FfiEngineRepositoryLocation,
    at_unix_secs: f64,
    persistence: Box<dyn FfiPersistencePort>,
) {
    let adapter = FfiPersistenceAdapter::new(persistence);
    RemoteFetchTimesEngine::record(&remote, &repository.into(), at_unix_secs, &adapter);
}

/// 向 Rust 原生 `FfiFilePersistence` 记下指定远端开始获取的时间戳（Unix 秒）。
#[uniffi::export]
pub fn ffi_remote_fetch_times_record_in_file(
    remote: String,
    repository: FfiEngineRepositoryLocation,
    at_unix_secs: f64,
    persistence: Arc<FfiFilePersistence>,
) {
    RemoteFetchTimesEngine::record(
        &remote,
        &repository.into(),
        at_unix_secs,
        persistence.inner().as_ref(),
    );
}

/// 筛选本次检查已到期的远端名单。
#[uniffi::export]
pub fn ffi_remote_fetch_times_due_remotes(
    remotes: Vec<String>,
    repository: FfiEngineRepositoryLocation,
    now_unix_secs: f64,
    interval_secs: i64,
    ignore_interval: bool,
    persistence: Box<dyn FfiPersistencePort>,
) -> Vec<String> {
    let adapter = FfiPersistenceAdapter::new(persistence);
    RemoteFetchTimesEngine::due_remotes(
        &remotes,
        &repository.into(),
        now_unix_secs,
        interval_secs,
        ignore_interval,
        &adapter,
    )
}

/// 使用 Rust 原生 `FfiFilePersistence` 筛选本次检查已到期的远端名单。
#[uniffi::export]
pub fn ffi_remote_fetch_times_due_remotes_in_file(
    remotes: Vec<String>,
    repository: FfiEngineRepositoryLocation,
    now_unix_secs: f64,
    interval_secs: i64,
    ignore_interval: bool,
    persistence: Arc<FfiFilePersistence>,
) -> Vec<String> {
    RemoteFetchTimesEngine::due_remotes(
        &remotes,
        &repository.into(),
        now_unix_secs,
        interval_secs,
        ignore_interval,
        persistence.inner().as_ref(),
    )
}

/// 将属于 `old_alias` 的仓库显示路径重映射为 `new_alias`。
#[uniffi::export]
pub fn ffi_host_alias_remap_display_path_key(
    id: String,
    old_alias: String,
    new_alias: String,
) -> Option<String> {
    HostAliasRecordsEngine::remap_display_path_key(&id, &old_alias, &new_alias)
}

/// 重命名字符串字典中属于 `old_alias` 的仓库键。
#[uniffi::export]
pub fn ffi_host_alias_remap_string_keys(
    records: HashMap<String, String>,
    old_alias: String,
    new_alias: String,
) -> Option<HashMap<String, String>> {
    HostAliasRecordsEngine::remap_keys(records, &old_alias, &new_alias)
}

/// 重命名整数字典中属于 `old_alias` 的仓库键。
#[uniffi::export]
pub fn ffi_host_alias_remap_integer_keys(
    records: HashMap<String, i64>,
    old_alias: String,
    new_alias: String,
) -> Option<HashMap<String, i64>> {
    HostAliasRecordsEngine::remap_keys(records, &old_alias, &new_alias)
}

/// 重命名浮点数字典中属于 `old_alias` 的仓库键。
#[uniffi::export]
pub fn ffi_host_alias_remap_double_keys(
    records: HashMap<String, f64>,
    old_alias: String,
    new_alias: String,
) -> Option<HashMap<String, f64>> {
    HostAliasRecordsEngine::remap_keys(records, &old_alias, &new_alias)
}

/// 重命名嵌套字符串字典中属于 `old_alias` 的仓库键。
#[uniffi::export]
pub fn ffi_host_alias_remap_nested_string_keys(
    records: HashMap<String, HashMap<String, String>>,
    old_alias: String,
    new_alias: String,
) -> Option<HashMap<String, HashMap<String, String>>> {
    HostAliasRecordsEngine::remap_keys(records, &old_alias, &new_alias)
}

/// 重命名嵌套浮点数字典中属于 `old_alias` 的仓库键。
#[uniffi::export]
pub fn ffi_host_alias_remap_nested_double_keys(
    records: HashMap<String, HashMap<String, f64>>,
    old_alias: String,
    new_alias: String,
) -> Option<HashMap<String, HashMap<String, f64>>> {
    HostAliasRecordsEngine::remap_keys(records, &old_alias, &new_alias)
}

/// 主机别名改名时跨书签树、持久化字典与安全凭据一并迁移到新别名。
#[uniffi::export]
pub fn ffi_host_alias_records_rename(
    old_alias: String,
    new_alias: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Box<dyn FfiPersistencePort>,
    secrets: Box<dyn FfiSecretStorePort>,
) {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::rename(
        &old_alias,
        &new_alias,
        bookmarks.inner(),
        &persistence_adapter,
        &secrets_adapter,
    );
}

/// 使用 Rust 原生 `FfiFilePersistence` 执行主机别名跨存储迁移。
#[uniffi::export]
pub fn ffi_host_alias_records_rename_in_file(
    old_alias: String,
    new_alias: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Arc<FfiFilePersistence>,
    secrets: Box<dyn FfiSecretStorePort>,
) {
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::rename(
        &old_alias,
        &new_alias,
        bookmarks.inner(),
        persistence.inner().as_ref(),
        &secrets_adapter,
    );
}
