//! 分支自动归档、远端自动获取时间戳与主机别名跨存储迁移的 UniFFI 无状态导出函数。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use spooky_core::engine::host_aliases::{
    HostAliasCancelOutcome, HostAliasMigrationOutcome, HostAliasRecordsEngine,
    HostAliasRenameResult, HostAliasSshConfigBaseline, PendingHostAliasMigrationSummary,
    PendingSidebarMigrationPlan, SidebarMigrationClaim,
};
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

/// 主机别名跨存储迁移结果分类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHostAliasMigrationOutcome {
    /// 全部关联书签、字典、凭据与进度锚点均已落盘完成。
    Persisted,

    /// 尚未改动磁盘或凭据介质，变更已入队等待重试或取消。
    QueuedPending,

    /// 无可迁移的关联记录。
    Unchanged,

    /// 重读核对发现原配置、书签身份基准或目标占用状态已偏离。
    Conflict,

    /// 已有部分介质落盘，剩余步骤失败并保留持久化进度锚点待重试或取消。
    PartiallyCompleted,

    /// 指定的持久化迁移记录已不存在（已完成或已被取消）。
    NotFound,
}

impl From<HostAliasMigrationOutcome> for FfiHostAliasMigrationOutcome {
    fn from(value: HostAliasMigrationOutcome) -> Self {
        match value {
            HostAliasMigrationOutcome::Persisted => Self::Persisted,
            HostAliasMigrationOutcome::QueuedPending => Self::QueuedPending,
            HostAliasMigrationOutcome::Unchanged => Self::Unchanged,
            HostAliasMigrationOutcome::Conflict => Self::Conflict,
            HostAliasMigrationOutcome::PartiallyCompleted => Self::PartiallyCompleted,
            HostAliasMigrationOutcome::NotFound => Self::NotFound,
        }
    }
}

/// 取消持久化主机别名迁移结果分类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHostAliasCancelOutcome {
    /// 需要清理的目标凭据副本已确认移除（或安全保留），持久化记录已删除。
    Cancelled,

    /// 指定标识的迁移记录已不存在。
    NotFound,

    /// 目标凭据副本读取 / 删除失败或进度更新失败；记录以取消中状态保留待重试取消。
    CleanupIncomplete,
}

impl From<HostAliasCancelOutcome> for FfiHostAliasCancelOutcome {
    fn from(value: HostAliasCancelOutcome) -> Self {
        match value {
            HostAliasCancelOutcome::Cancelled => Self::Cancelled,
            HostAliasCancelOutcome::NotFound => Self::NotFound,
            HostAliasCancelOutcome::CleanupIncomplete => Self::CleanupIncomplete,
        }
    }
}

/// 发起带侧边栏冻结键的主机别名迁移返回结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostAliasRenameResult {
    /// 已创建的持久化迁移锚点标识；无需迁移或入队前失败时为 `None`。
    pub migration_id: Option<String>,

    /// 本次执行的结构化迁移结果。
    pub outcome: FfiHostAliasMigrationOutcome,
}

impl From<HostAliasRenameResult> for FfiHostAliasRenameResult {
    fn from(value: HostAliasRenameResult) -> Self {
        Self {
            migration_id: value.migration_id,
            outcome: value.outcome.into(),
        }
    }
}

/// 待由宿主 UI 层执行的侧边栏展开态迁移计划的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiPendingSidebarMigrationPlan {
    /// 关联的迁移锚点标识。
    pub migration_id: String,

    /// 原主机别名。
    pub old_alias: String,

    /// 目标主机别名。
    pub new_alias: String,

    /// 发起迁移时冻结的侧边栏源键列表。
    pub source_keys: Vec<String>,
}

impl From<PendingSidebarMigrationPlan> for FfiPendingSidebarMigrationPlan {
    fn from(value: PendingSidebarMigrationPlan) -> Self {
        Self {
            migration_id: value.migration_id,
            old_alias: value.old_alias,
            new_alias: value.new_alias,
            source_keys: value.source_keys,
        }
    }
}

/// 领取待由宿主 UI 层执行的侧边栏展开态迁移计划时的结构化 FFI 结果分类。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSidebarMigrationClaim {
    /// 锚点有效且前置步骤完成，返回待执行的侧边栏迁移计划。
    Ready {
        /// 冻结的侧边栏展开态迁移计划。
        plan: FfiPendingSidebarMigrationPlan,
    },

    /// 迁移已完成或无待迁移侧边栏源键。
    NotNeeded,

    /// 记录已被并发取消或进入冲突 / 授权已撤销状态。
    Conflict,

    /// 锁阻塞或读写锚点失败。
    TransientFailure {
        /// 是否已有任意存储介质发生物理变更。
        partially_completed: bool,
    },
}

impl From<SidebarMigrationClaim> for FfiSidebarMigrationClaim {
    fn from(value: SidebarMigrationClaim) -> Self {
        match value {
            SidebarMigrationClaim::Ready(plan) => Self::Ready { plan: plan.into() },
            SidebarMigrationClaim::NotNeeded => Self::NotNeeded,
            SidebarMigrationClaim::Conflict => Self::Conflict,
            SidebarMigrationClaim::TransientFailure {
                partially_completed,
            } => Self::TransientFailure {
                partially_completed,
            },
        }
    }
}

/// 待恢复主机别名迁移摘要的 FFI 表示（绝不含凭据原文）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiPendingHostAliasMigrationSummary {
    /// 迁移锚点稳定标识。
    pub id: String,

    /// 原主机别名。
    pub old_alias: String,

    /// 目标主机别名。
    pub new_alias: String,

    /// 是否已有部分介质发生物理落盘。
    pub partially_completed: bool,

    /// 上次核对或重试是否检测到基准冲突。
    pub has_conflict: bool,

    /// 书签迁移步骤是否已实际落盘。
    pub bookmarks_completed: bool,

    /// 六类字典迁移步骤是否已有字典实际落盘。
    pub dictionaries_completed: bool,

    /// 安全凭据迁移步骤是否已产生写入或完成收敛。
    pub credentials_completed: bool,

    /// 是否处于取消清理中状态。
    pub is_cancelling: bool,

    /// 是否尚有待宿主 UI 层收尾的侧边栏展开态迁移步骤。
    pub sidebar_pending: bool,
}

impl From<PendingHostAliasMigrationSummary> for FfiPendingHostAliasMigrationSummary {
    fn from(value: PendingHostAliasMigrationSummary) -> Self {
        Self {
            id: value.id,
            old_alias: value.old_alias,
            new_alias: value.new_alias,
            partially_completed: value.partially_completed,
            has_conflict: value.has_conflict,
            bookmarks_completed: value.bookmarks_completed,
            dictionaries_completed: value.dictionaries_completed,
            credentials_completed: value.credentials_completed,
            is_cancelling: value.is_cancelling,
            sidebar_pending: value.sidebar_pending,
        }
    }
}

/// `~/.ssh/config` 主机别名观察基准的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostAliasSshConfigBaseline {
    /// `~/.ssh/config` 文件绝对路径。
    pub config_path: String,

    /// 改名后的 `HostName`。
    pub host_name: String,

    /// 改名后的 `User`。
    pub user: String,

    /// 改名后的 `Port`。
    pub port: String,

    /// 改名后的 `IdentityFile`。
    pub identity_file: String,
}

impl From<FfiHostAliasSshConfigBaseline> for HostAliasSshConfigBaseline {
    fn from(value: FfiHostAliasSshConfigBaseline) -> Self {
        Self {
            config_path: value.config_path,
            host_name: value.host_name,
            user: value.user,
            port: value.port,
            identity_file: value.identity_file,
        }
    }
}

/// 两阶段 SSH 配置改名预置锚点的返回结果。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostAliasBeginResult {
    /// 预置成功时的迁移锚点 ID；失败时为 `None`。
    pub migration_id: Option<String>,

    /// 失败或无需迁移时的结构化结果；预置成功时为 `None`。
    pub early_outcome: Option<FfiHostAliasMigrationOutcome>,
}

/// 主机别名改名时跨书签树、持久化字典与安全凭据一并迁移到新别名，返回结构化迁移结果。
#[uniffi::export]
pub fn ffi_host_alias_records_rename(
    old_alias: String,
    new_alias: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Box<dyn FfiPersistencePort>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasMigrationOutcome {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::rename(
        &old_alias,
        &new_alias,
        bookmarks.inner(),
        &persistence_adapter,
        &secrets_adapter,
    )
    .into()
}

/// 使用 Rust 原生 `FfiFilePersistence` 执行主机别名跨存储迁移，返回结构化迁移结果。
#[uniffi::export]
pub fn ffi_host_alias_records_rename_in_file(
    old_alias: String,
    new_alias: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Arc<FfiFilePersistence>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasMigrationOutcome {
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::rename(
        &old_alias,
        &new_alias,
        bookmarks.inner(),
        persistence.inner().as_ref(),
        &secrets_adapter,
    )
    .into()
}

/// 主机别名改名时连同冻结侧边栏源键一并纳入进度生命周期（普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_records_rename_with_sidebar_keys(
    old_alias: String,
    new_alias: String,
    sidebar_source_keys: Vec<String>,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Box<dyn FfiPersistencePort>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasRenameResult {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::rename_with_sidebar_keys(
        &old_alias,
        &new_alias,
        &sidebar_source_keys,
        bookmarks.inner(),
        &persistence_adapter,
        &secrets_adapter,
    )
    .into()
}

/// 主机别名改名时连同冻结侧边栏源键一并纳入进度生命周期（原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_records_rename_with_sidebar_keys_in_file(
    old_alias: String,
    new_alias: String,
    sidebar_source_keys: Vec<String>,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Arc<FfiFilePersistence>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasRenameResult {
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::rename_with_sidebar_keys(
        &old_alias,
        &new_alias,
        &sidebar_source_keys,
        bookmarks.inner(),
        persistence.inner().as_ref(),
        &secrets_adapter,
    )
    .into()
}

/// 在改写 `~/.ssh/config` 之前先持久化主机别名迁移进度锚点（含冻结侧边栏源键，普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_begin_with_ssh_config_and_sidebar_keys(
    old_alias: String,
    new_alias: String,
    ssh_config: FfiHostAliasSshConfigBaseline,
    sidebar_source_keys: Vec<String>,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Box<dyn FfiPersistencePort>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasBeginResult {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    match HostAliasRecordsEngine::begin_with_ssh_config_and_sidebar_keys(
        &old_alias,
        &new_alias,
        ssh_config.into(),
        &sidebar_source_keys,
        bookmarks.inner(),
        &persistence_adapter,
        &secrets_adapter,
    ) {
        Ok(id) => FfiHostAliasBeginResult {
            migration_id: Some(id),
            early_outcome: None,
        },

        Err(outcome) => FfiHostAliasBeginResult {
            migration_id: None,
            early_outcome: Some(outcome.into()),
        },
    }
}

/// 在改写 `~/.ssh/config` 之前先持久化主机别名迁移进度锚点（含冻结侧边栏源键，原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_begin_with_ssh_config_and_sidebar_keys_in_file(
    old_alias: String,
    new_alias: String,
    ssh_config: FfiHostAliasSshConfigBaseline,
    sidebar_source_keys: Vec<String>,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Arc<FfiFilePersistence>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasBeginResult {
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    match HostAliasRecordsEngine::begin_with_ssh_config_and_sidebar_keys(
        &old_alias,
        &new_alias,
        ssh_config.into(),
        &sidebar_source_keys,
        bookmarks.inner(),
        persistence.inner().as_ref(),
        &secrets_adapter,
    ) {
        Ok(id) => FfiHostAliasBeginResult {
            migration_id: Some(id),
            early_outcome: None,
        },

        Err(outcome) => FfiHostAliasBeginResult {
            migration_id: None,
            early_outcome: Some(outcome.into()),
        },
    }
}

/// 在改写 `~/.ssh/config` 之前先持久化主机别名迁移进度锚点（普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_begin_with_ssh_config(
    old_alias: String,
    new_alias: String,
    ssh_config: FfiHostAliasSshConfigBaseline,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Box<dyn FfiPersistencePort>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasBeginResult {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    match HostAliasRecordsEngine::begin_with_ssh_config(
        &old_alias,
        &new_alias,
        ssh_config.into(),
        bookmarks.inner(),
        &persistence_adapter,
        &secrets_adapter,
    ) {
        Ok(id) => FfiHostAliasBeginResult {
            migration_id: Some(id),
            early_outcome: None,
        },

        Err(outcome) => FfiHostAliasBeginResult {
            migration_id: None,
            early_outcome: Some(outcome.into()),
        },
    }
}

/// 在改写 `~/.ssh/config` 之前先持久化主机别名迁移进度锚点（原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_begin_with_ssh_config_in_file(
    old_alias: String,
    new_alias: String,
    ssh_config: FfiHostAliasSshConfigBaseline,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Arc<FfiFilePersistence>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasBeginResult {
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    match HostAliasRecordsEngine::begin_with_ssh_config(
        &old_alias,
        &new_alias,
        ssh_config.into(),
        bookmarks.inner(),
        persistence.inner().as_ref(),
        &secrets_adapter,
    ) {
        Ok(id) => FfiHostAliasBeginResult {
            migration_id: Some(id),
            early_outcome: None,
        },

        Err(outcome) => FfiHostAliasBeginResult {
            migration_id: None,
            early_outcome: Some(outcome.into()),
        },
    }
}

/// 清理 `~/.ssh/config` 写入失败后尚未开始执行的预置迁移锚点（普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_abort_unstarted(
    migration_id: String,
    persistence: Box<dyn FfiPersistencePort>,
) {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    HostAliasRecordsEngine::abort_unstarted(&migration_id, &persistence_adapter);
}

/// 清理 `~/.ssh/config` 写入失败后尚未开始执行的预置迁移锚点（原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_abort_unstarted_in_file(
    migration_id: String,
    persistence: Arc<FfiFilePersistence>,
) {
    HostAliasRecordsEngine::abort_unstarted(&migration_id, persistence.inner().as_ref());
}

/// `~/.ssh/config` 落盘后推进剩余书签、六类字典与安全凭据迁移（普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_continue_after_ssh_config(
    migration_id: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Box<dyn FfiPersistencePort>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasMigrationOutcome {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::continue_after_ssh_config_persisted(
        &migration_id,
        bookmarks.inner(),
        &persistence_adapter,
        &secrets_adapter,
    )
    .into()
}

/// `~/.ssh/config` 落盘后推进剩余书签、六类字典与安全凭据迁移（原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_continue_after_ssh_config_in_file(
    migration_id: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Arc<FfiFilePersistence>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasMigrationOutcome {
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::continue_after_ssh_config_persisted(
        &migration_id,
        bookmarks.inner(),
        persistence.inner().as_ref(),
        &secrets_adapter,
    )
    .into()
}

/// 显式重试持久化进度锚点对应的主机别名迁移（普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_retry(
    migration_id: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Box<dyn FfiPersistencePort>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasMigrationOutcome {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::retry(
        &migration_id,
        bookmarks.inner(),
        &persistence_adapter,
        &secrets_adapter,
    )
    .into()
}

/// 显式重试持久化进度锚点对应的主机别名迁移（原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_retry_in_file(
    migration_id: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Arc<FfiFilePersistence>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasMigrationOutcome {
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::retry(
        &migration_id,
        bookmarks.inner(),
        persistence.inner().as_ref(),
        &secrets_adapter,
    )
    .into()
}

/// 显式取消持久化进度锚点对应的主机别名迁移（普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_cancel(
    migration_id: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Box<dyn FfiPersistencePort>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasCancelOutcome {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::cancel(
        &migration_id,
        bookmarks.inner(),
        &persistence_adapter,
        &secrets_adapter,
    )
    .into()
}

/// 显式取消持久化进度锚点对应的主机别名迁移（原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_cancel_in_file(
    migration_id: String,
    bookmarks: Arc<FfiBookmarkEngine>,
    persistence: Arc<FfiFilePersistence>,
    secrets: Box<dyn FfiSecretStorePort>,
) -> FfiHostAliasCancelOutcome {
    let secrets_adapter = FfiSecretStoreAdapter::new(secrets);

    HostAliasRecordsEngine::cancel(
        &migration_id,
        bookmarks.inner(),
        persistence.inner().as_ref(),
        &secrets_adapter,
    )
    .into()
}

/// 查询并领取指定迁移记录待由宿主 UI 层执行的侧边栏展开态迁移计划（普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_pending_sidebar_migration(
    migration_id: String,
    expects_sidebar: bool,
    persistence: Box<dyn FfiPersistencePort>,
) -> FfiSidebarMigrationClaim {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);

    HostAliasRecordsEngine::pending_sidebar_migration(
        &migration_id,
        expects_sidebar,
        &persistence_adapter,
    )
    .into()
}

/// 查询并领取指定迁移记录待由宿主 UI 层执行的侧边栏展开态迁移计划（原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_pending_sidebar_migration_in_file(
    migration_id: String,
    expects_sidebar: bool,
    persistence: Arc<FfiFilePersistence>,
) -> FfiSidebarMigrationClaim {
    HostAliasRecordsEngine::pending_sidebar_migration(
        &migration_id,
        expects_sidebar,
        persistence.inner().as_ref(),
    )
    .into()
}

/// 在宿主 UI 层完成侧边栏展开态迁移后移除对应的持久化锚点（普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_complete_sidebar_migration(
    migration_id: String,
    persistence: Box<dyn FfiPersistencePort>,
) -> FfiHostAliasMigrationOutcome {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);
    HostAliasRecordsEngine::complete_sidebar_migration(&migration_id, &persistence_adapter).into()
}

/// 在宿主 UI 层完成侧边栏展开态迁移后移除对应的持久化锚点（原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_complete_sidebar_migration_in_file(
    migration_id: String,
    persistence: Arc<FfiFilePersistence>,
) -> FfiHostAliasMigrationOutcome {
    HostAliasRecordsEngine::complete_sidebar_migration(&migration_id, persistence.inner().as_ref())
        .into()
}

/// 查询当前全部待恢复的主机别名迁移摘要（普通端口版本）。
#[uniffi::export]
pub fn ffi_host_alias_pending_migrations(
    persistence: Box<dyn FfiPersistencePort>,
) -> Vec<FfiPendingHostAliasMigrationSummary> {
    let persistence_adapter = FfiPersistenceAdapter::new(persistence);

    HostAliasRecordsEngine::pending_migrations(&persistence_adapter)
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 查询当前全部待恢复的主机别名迁移摘要（原生文件持久化版本）。
#[uniffi::export]
pub fn ffi_host_alias_pending_migrations_in_file(
    persistence: Arc<FfiFilePersistence>,
) -> Vec<FfiPendingHostAliasMigrationSummary> {
    HostAliasRecordsEngine::pending_migrations(persistence.inner().as_ref())
        .into_iter()
        .map(Into::into)
        .collect()
}
