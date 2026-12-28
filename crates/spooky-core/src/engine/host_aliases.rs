//! SSH 主机别名改名时的跨存储联动迁移引擎：
//! 以不含任何凭据的持久化进度锚点为唯一进度依据，严格按序推进书签、六类字典与安全凭据迁移，
//! 并支持结构化部分完成状态传递、跨重启幂等重试与显式取消恢复。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use serde::{Deserialize, Serialize};

use crate::foundation::{DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic};
use crate::navigation::LocationKind;
use crate::ssh::config_file::SshConfigFile;

use super::bookmarks::{BookmarkEngine, BookmarkMutationError};
use super::credentials::PullRequestServices;
use super::file_persistence::read_consistent_file_bytes;
use super::ports::{
    DictionaryUpdateStatus, PersistenceDisposition, PersistencePort, SecretStoreError,
    SecretStorePort,
};
use super::storage::{BranchArchivingEngine, RemoteFetchTimesEngine};
use super::wire::{EngineRepositoryLocation, atomic_write_file, generate_uuid_v4_upper};

/// 主机别名跨存储迁移引擎的结构化诊断类别名。
const HOST_ALIASES_DIAGNOSTIC_CATEGORY: &str = "HostAliasRecordsEngine";

/// 主机别名改名时跨存储联动迁移的六类强类型字典键顺序。
const DICTIONARY_KEYS: [&str; 6] = [
    HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY,
    HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
    HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
    RemoteFetchTimesEngine::KEY,
    PullRequestServices::KEY,
    BranchArchivingEngine::LAST_CHECK_KEY,
];

/// 主机别名跨存储迁移的结构化结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostAliasMigrationOutcome {
    /// 全部关联书签、字典、凭据与进度锚点清理均已确认落盘。
    Persisted,

    /// 尚未改动任何磁盘或凭据介质，变更已入队或被锁阻塞，等待后续重试或取消。
    QueuedPending,

    /// 无可迁移的关联记录（或别名相同 / 为空）。
    Unchanged,

    /// 重读核对发现原配置、书签身份基准或目标占用状态已偏离，拒绝继续迁移。
    Conflict,

    /// 已有部分介质落盘，剩余步骤失败并已保留持久化进度锚点，等待显式重试或取消。
    PartiallyCompleted,
}

/// 待恢复的主机别名迁移摘要（绝不包含任何凭据或口令原文，供界面展示与重试 / 取消）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PendingHostAliasMigrationSummary {
    /// 持久化迁移进度锚点的稳定大写 UUID。
    pub id: String,

    /// 原主机别名。
    pub old_alias: String,

    /// 目标主机别名。
    pub new_alias: String,

    /// 是否已有任意存储介质发生物理变更（`true` 表示部分完成，`false` 表示尚未落盘仅排队）。
    pub partially_completed: bool,

    /// 上次核对或重试是否检测到基准冲突。
    pub has_conflict: bool,
}

/// 发起改名时捕获的 `~/.ssh/config` 主机别名观察基准（不含任何密钥或口令内容）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostAliasSshConfigBaseline {
    /// `~/.ssh/config` 配置文件绝对路径。
    pub config_path: String,

    /// 改名后的 `HostName` 字段。
    pub host_name: String,

    /// 改名后的 `User` 字段。
    pub user: String,

    /// 改名后的 `Port` 字段。
    pub port: String,

    /// 改名后的 `IdentityFile` 字段路径。
    pub identity_file: String,
}

/// 发起主机别名迁移时冻结的单个仓库书签目标基准。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostAliasBookmarkTarget {
    /// 书签稳定大写 UUID。
    pub id: String,

    /// 仓库在远端主机上的路径。
    pub path: String,

    /// 发起迁移时的书签显示名称。
    pub base_name: String,

    /// 发起迁移时目标位置 `new_alias:<path>` 已被另一条书签占用，迁移期间保持跳过不覆盖。
    #[serde(default)]
    pub skipped_destination_occupied: bool,
}

/// 单个钥匙串账户的迁移子状态（绝不保存凭据值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CredentialMigrationStatus {
    /// 尚未开始复制到目标服务。
    Pending,

    /// 已准备向目标服务写入凭据。
    CopyStarted,

    /// 目标服务凭据已确认写入，待删除源服务条目。
    CopiedToDestination,

    /// 目标服务已写入且源服务条目已删除，后续重试绝不重复删写。
    Completed,

    /// 目标服务下该账户原本已存在其他凭据，跳过以防覆盖且保留源条目。
    SkippedDestinationOccupied,
}

/// 单个钥匙串账户的持久化迁移进度条目（仅记录账户名与状态，绝无密码或口令）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialMigrationEntry {
    /// 钥匙串账户名（不含凭据值）。
    pub account: String,

    /// 当前迁移子状态。
    pub status: CredentialMigrationStatus,
}

/// 持久化在 `host-alias-migrations.json` 中的主机别名迁移进度锚点（绝不含任何凭据原文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostAliasMigrationRecord {
    /// 迁移记录稳定大写 UUID。
    id: String,

    /// 原主机别名。
    old_alias: String,

    /// 目标主机别名。
    new_alias: String,

    /// 可选的 `~/.ssh/config` 观察基准。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_config: Option<HostAliasSshConfigBaseline>,

    /// `~/.ssh/config` 改名是否已确认落盘。
    #[serde(default)]
    ssh_config_persisted: bool,

    /// 发起迁移时冻结的书签目标基准列表。
    #[serde(default)]
    bookmark_targets: Vec<HostAliasBookmarkTarget>,

    /// 书签迁移步骤是否已确认完成。
    #[serde(default)]
    bookmarks_persisted: bool,

    /// 书签步骤是否实际对磁盘产生了变更。
    #[serde(default)]
    bookmarks_modified_disk: bool,

    /// 发起迁移时六类字典各自受影响的源键列表。
    #[serde(default)]
    dictionary_source_keys: BTreeMap<String, Vec<String>>,

    /// 已确认落盘完成或无需改动的字典键集合。
    #[serde(default)]
    completed_dictionaries: BTreeSet<String>,

    /// 六类字典步骤中是否至少有一张字典实际对磁盘产生了变更。
    #[serde(default)]
    dictionaries_modified_disk: bool,

    /// 纯 UI 侧边栏展开偏好是否已完成迁移。
    #[serde(default)]
    sidebar_expansion_completed: bool,

    /// 是否已成功列举源服务名下的待迁移账户列表。
    #[serde(default)]
    credentials_enumerated: bool,

    /// 源服务名下待迁移凭据账户列表与逐项子状态。
    #[serde(default)]
    credentials: Vec<CredentialMigrationEntry>,

    /// 凭据步骤中是否至少有一项凭据发生了写入或删除。
    #[serde(default)]
    credentials_modified: bool,

    /// 凭据迁移阶段是否已全部收敛完成。
    #[serde(default)]
    credentials_completed: bool,

    /// 上次核对或重试是否检测到基准冲突。
    #[serde(default)]
    has_conflict: bool,
}

impl HostAliasMigrationRecord {
    /// 判断是否已有任意存储介质（SSH 配置、书签、字典、侧边栏或凭据）发生过实际变更。
    fn has_any_committed_change(&self) -> bool {
        self.ssh_config_persisted
            || self.bookmarks_modified_disk
            || self.dictionaries_modified_disk
            || self.sidebar_expansion_completed
            || self.credentials_modified
            || self.credentials.iter().any(|entry| {
                matches!(
                    entry.status,
                    CredentialMigrationStatus::CopyStarted
                        | CredentialMigrationStatus::CopiedToDestination
                        | CredentialMigrationStatus::Completed
                )
            })
    }

    /// 转换为供界面展示的轻量待恢复摘要。
    fn to_summary(&self) -> PendingHostAliasMigrationSummary {
        PendingHostAliasMigrationSummary {
            id: self.id.clone(),
            old_alias: self.old_alias.clone(),
            new_alias: self.new_alias.clone(),
            partially_completed: self.has_any_committed_change(),
            has_conflict: self.has_conflict,
        }
    }
}

/// 主机别名改名时的跨存储迁移引擎。
pub struct HostAliasRecordsEngine;

impl HostAliasRecordsEngine {
    /// 远端主机凭据服务名前缀。
    pub const REMOTE_KEYCHAIN_PREFIX: &'static str = "com.rakuyo.spooky.remote.";

    /// 持久化进度锚点文件名（保存在应用支持目录，独立于 7 个业务分桶）。
    pub const MIGRATIONS_FILE_NAME: &'static str = "host-alias-migrations.json";

    /// 持久化进度锚点独立排他锁文件名（与 `.storage.lock` 解耦）。
    pub const MIGRATIONS_LOCK_FILE_NAME: &'static str = ".host-alias-migrations.lock";

    /// 侧边栏展开状态的持久化键（由界面层按仓库显示路径保存）。
    pub const SIDEBAR_EXPANSION_KEY: &'static str = "sidebarExpansion";

    /// 服务器仓库本机访问方式与位置配置键（嵌套字符串字典）。
    pub const SERVER_LOCAL_LOCATIONS_KEY: &'static str = "serverLocalLocations";

    /// 旧版服务器仓库本机文件夹路径配置键（字符串字典）。
    pub const SERVER_LOCAL_FOLDERS_KEY: &'static str = "serverLocalFolders";

    /// 工作区列表 / 树状视图模式配置键（整数字典）。
    pub const WORKING_COPY_VIEW_MODES_KEY: &'static str = "workingCopyViewModes";

    /// 仅当显示路径属于 `old_alias` 远端主机时，重映射为 `new_alias` 的新显示路径；
    /// 对单字母别名 `b:/srv/lib` 显式按 `LocationKind::Remote` 解析，同时隔离 Windows 盘符 `b:\srv\repo` 与 Unix 本机 `/tmp/b:repo`。
    pub fn remap_display_path_key(id: &str, old_alias: &str, new_alias: &str) -> Option<String> {
        let remote_prefix = format!("{old_alias}:/");
        let kind = id
            .starts_with(&remote_prefix)
            .then_some(LocationKind::Remote);
        let location = EngineRepositoryLocation::parse_display_path(id, kind, false)?;

        if location.host() != Some(old_alias) {
            return None;
        }

        Some(EngineRepositoryLocation::remote(new_alias, location.path()).display_path())
    }

    /// 重命名字典中属于 `old_alias` 主机别名的仓库键；目标别名键已存在时保留目标数据不覆盖；无任何键变动时返回 `None`。
    pub fn remap_keys<V>(
        records: HashMap<String, V>,
        old_alias: &str,
        new_alias: &str,
    ) -> Option<HashMap<String, V>> {
        let remapped: Vec<(String, String)> = records
            .keys()
            .filter_map(|id| {
                Self::remap_display_path_key(id, old_alias, new_alias)
                    .map(|new_id| (id.clone(), new_id))
            })
            .collect();

        if remapped.is_empty() {
            return None;
        }

        let mut updated = records;
        let mut changed = false;

        for (old_id, new_id) in remapped {
            // 目标别名键已存在记录时保留目标数据，避免迁移覆盖已有配置。
            if updated.contains_key(&new_id) {
                continue;
            }

            if let Some(value) = updated.remove(&old_id) {
                updated.insert(new_id, value);
                changed = true;
            }
        }

        changed.then_some(updated)
    }

    /// 返回持久化进度锚点中全部待恢复的主机别名迁移摘要（绝不包含凭据原文）。
    pub fn pending_migrations(
        persistence: &dyn PersistencePort,
    ) -> Vec<PendingHostAliasMigrationSummary> {
        load_migration_records(persistence)
            .unwrap_or_default()
            .iter()
            .map(HostAliasMigrationRecord::to_summary)
            .collect()
    }

    /// 供设置界面在改写 `~/.ssh/config` 之前先落盘进度锚点，确保 “SSH 配置已写、书签尚未落盘” 中断窗口可跨重启恢复。
    ///
    /// - 锚点写入成功返回 `Ok(migration_id)`；
    /// - 锚点无法写入或参数无效返回 `Err(HostAliasMigrationOutcome)`（此时调用方不得继续改写 `~/.ssh/config`）。
    pub fn begin_with_ssh_config(
        old_alias: &str,
        new_alias: &str,
        ssh_config: HostAliasSshConfigBaseline,
        bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> Result<String, HostAliasMigrationOutcome> {
        if old_alias.is_empty() || new_alias.is_empty() || old_alias == new_alias {
            return Err(HostAliasMigrationOutcome::Unchanged);
        }

        let record = build_initial_record(
            old_alias,
            new_alias,
            Some(ssh_config),
            bookmarks,
            persistence,
            secrets,
        );
        let id = record.id.clone();

        if let Err(err) = upsert_migration_record(persistence, &record) {
            emit_progress_io_failure("begin_with_ssh_config", &err);
            return Err(HostAliasMigrationOutcome::QueuedPending);
        }

        Ok(id)
    }

    /// 当 `~/.ssh/config` 写入本身失败或发生 `.changed` 时，立即移除尚未开始执行的预置锚点。
    pub fn abort_unstarted(migration_id: &str, persistence: &dyn PersistencePort) {
        let _ = remove_migration_record_if(persistence, migration_id, |record| {
            !record.has_any_committed_change()
        });
    }

    /// 在 `~/.ssh/config` 已确认落盘后标记 `ssh_config_persisted = true`，并按序执行书签、六类字典与凭据迁移。
    pub fn continue_after_ssh_config_persisted(
        migration_id: &str,
        bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> HostAliasMigrationOutcome {
        let Ok(records) = load_migration_records(persistence) else {
            return HostAliasMigrationOutcome::PartiallyCompleted;
        };

        let Some(mut record) = records.into_iter().find(|item| item.id == migration_id) else {
            return HostAliasMigrationOutcome::Conflict;
        };

        record.ssh_config_persisted = true;

        if let Err(err) = upsert_migration_record(persistence, &record) {
            emit_progress_io_failure("mark_ssh_config_persisted", &err);
            return HostAliasMigrationOutcome::PartiallyCompleted;
        }

        execute_migration_record(record, false, bookmarks, persistence, secrets)
    }

    /// 主机别名改名后，将书签树、六项按仓库显示路径键控的持久化字典与安全凭据按序迁移到新别名，
    /// 并返回精确区分已落盘、仅排队、无变化、冲突与部分完成的结构化结果。
    pub fn rename(
        old_alias: &str,
        new_alias: &str,
        bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> HostAliasMigrationOutcome {
        if old_alias.is_empty() || new_alias.is_empty() || old_alias == new_alias {
            return HostAliasMigrationOutcome::Unchanged;
        }

        let record =
            build_initial_record(old_alias, new_alias, None, bookmarks, persistence, secrets);

        // 没有任何待迁移书签、字典条目或凭据（且已确认源服务下无凭据）时无需写出锚点。
        let has_work = !record.bookmark_targets.is_empty()
            || !record.dictionary_source_keys.is_empty()
            || !record.credentials_enumerated
            || !record.credentials.is_empty();

        if !has_work {
            return HostAliasMigrationOutcome::Unchanged;
        }

        // 写入顺序硬约束：首次跨介质变更之前先持久化不含凭据的进度锚点。
        if let Err(err) = upsert_migration_record(persistence, &record) {
            emit_progress_io_failure("save_initial_progress", &err);
            return HostAliasMigrationOutcome::QueuedPending;
        }

        execute_migration_record(record, false, bookmarks, persistence, secrets)
    }

    /// 显式重试指定标识的持久化主机别名迁移记录（支持跨重启恢复）：
    /// 先核对 SSH 配置（若涉及）、书签身份基准与目标占用情况，再幂等推进剩余字典、凭据与进度清理步骤。
    pub fn retry(
        migration_id: &str,
        bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> HostAliasMigrationOutcome {
        let Ok(records) = load_migration_records(persistence) else {
            return HostAliasMigrationOutcome::PartiallyCompleted;
        };

        let Some(mut record) = records.into_iter().find(|item| item.id == migration_id) else {
            return HostAliasMigrationOutcome::Unchanged;
        };

        record.has_conflict = false;
        execute_migration_record(record, true, bookmarks, persistence, secrets)
    }

    /// 标记指定迁移记录的纯 UI 侧边栏偏好已完成迁移（保留供需要时协同记录）。
    pub fn mark_sidebar_expansion_completed(migration_id: &str, persistence: &dyn PersistencePort) {
        let Ok(records) = load_migration_records(persistence) else {
            return;
        };

        if let Some(mut record) = records.into_iter().find(|item| item.id == migration_id) {
            record.sidebar_expansion_completed = true;
            let _ = upsert_migration_record(persistence, &record);
        }
    }

    /// 显式取消指定标识的持久化主机别名迁移记录：
    /// 仅安全清理半途写入且与源值完全一致的目标凭据副本（绝不触碰目标原有凭据或已完成条目），
    /// 并移除持久化进度锚点；由于书签与字典迁移统一直落盘、绝不混入普通待写队列，取消不会影响任何其他待写项。
    pub fn cancel(
        migration_id: &str,
        _bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> bool {
        let Ok(records) = load_migration_records(persistence) else {
            return false;
        };

        let Some(record) = records.into_iter().find(|item| item.id == migration_id) else {
            return false;
        };

        // 1. 对处于本次迁移半途的凭据账户，仅当源凭据仍在且目标凭据与源凭据完全一致时清理半途副本。
        let old_service = format!("{}{}", Self::REMOTE_KEYCHAIN_PREFIX, record.old_alias);
        let new_service = format!("{}{}", Self::REMOTE_KEYCHAIN_PREFIX, record.new_alias);

        for entry in &record.credentials {
            if !matches!(
                entry.status,
                CredentialMigrationStatus::CopyStarted
                    | CredentialMigrationStatus::CopiedToDestination
            ) {
                continue;
            }

            secrets.invalidate_cached_password(&old_service, &entry.account);
            secrets.invalidate_cached_password(&new_service, &entry.account);

            if let (Ok(Some(source_secret)), Ok(Some(dest_secret))) = (
                secrets.read_password(&old_service, &entry.account),
                secrets.read_password(&new_service, &entry.account),
            ) && source_secret == dest_secret
            {
                let _ = secrets.try_remove_password(&new_service, &entry.account);
            }
        }

        // 2. 移除持久化进度锚点。
        remove_migration_record(persistence, &record.id).is_ok()
    }
}

/// 捕获发起迁移时刻的书签目标基准、六类字典源键基准与源服务待迁移凭据账户列表。
fn build_initial_record(
    old_alias: &str,
    new_alias: &str,
    ssh_config: Option<HostAliasSshConfigBaseline>,
    bookmarks: &BookmarkEngine,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> HostAliasMigrationRecord {
    let bookmark_targets = bookmarks.snapshot_host_alias_targets(old_alias, new_alias);
    let dictionary_source_keys = snapshot_dictionary_source_keys(old_alias, persistence);
    let old_service = format!(
        "{}{old_alias}",
        HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX
    );

    let (credentials_enumerated, credentials) = match secrets.list_accounts(&old_service) {
        Ok(accounts) => (
            true,
            accounts
                .into_iter()
                .map(|account| CredentialMigrationEntry {
                    account,
                    status: CredentialMigrationStatus::Pending,
                })
                .collect(),
        ),

        Err(_) => (false, Vec::new()),
    };

    HostAliasMigrationRecord {
        id: generate_uuid_v4_upper(),
        old_alias: old_alias.to_owned(),
        new_alias: new_alias.to_owned(),
        ssh_config,
        ssh_config_persisted: false,
        bookmark_targets,
        bookmarks_persisted: false,
        bookmarks_modified_disk: false,
        dictionary_source_keys,
        completed_dictionaries: BTreeSet::new(),
        dictionaries_modified_disk: false,
        sidebar_expansion_completed: false,
        credentials_enumerated,
        credentials,
        credentials_modified: false,
        credentials_completed: false,
        has_conflict: false,
    }
}

/// 核心状态机：按 SSH 配置核对 → 书签落盘 → 六类字典落盘 → 持久化复核门禁 → 逐账户凭据迁移 → 进度清理 的严格顺序推进。
fn execute_migration_record(
    mut record: HostAliasMigrationRecord,
    is_retry: bool,
    bookmarks: &BookmarkEngine,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> HostAliasMigrationOutcome {
    // 步骤 0：若涉及 `~/.ssh/config`，重试时必须核对目标别名与配置字段仍匹配且旧别名已移除。
    if is_retry && record.ssh_config.is_some() {
        if !verify_ssh_config_baseline(&record) {
            return persist_conflict_and_return(persistence, &mut record);
        }

        if !record.ssh_config_persisted {
            record.ssh_config_persisted = true;

            if let Err(err) = upsert_migration_record(persistence, &record) {
                emit_progress_io_failure("confirm_ssh_config_on_retry", &err);
                return pending_or_partial(&record);
            }
        }
    }

    // 步骤 1：按冻结的书签身份与路径基准原子直落盘执行书签重定位（绝不入普通待写队列）；未确认落盘前绝不进入字典与凭据阶段。
    if !record.bookmarks_persisted {
        if record.bookmark_targets.is_empty() {
            record.bookmarks_persisted = true;
        } else {
            match bookmarks.relocate_host_alias_targets(
                &record.old_alias,
                &record.new_alias,
                &record.bookmark_targets,
            ) {
                Ok((modified_or_at_dest, PersistenceDisposition::Persisted)) => {
                    record.bookmarks_persisted = true;
                    record.bookmarks_modified_disk |= modified_or_at_dest;
                }

                Ok((modified_or_at_dest, PersistenceDisposition::Unchanged)) => {
                    record.bookmarks_persisted = true;
                    record.bookmarks_modified_disk |= modified_or_at_dest;
                }

                Ok((_, PersistenceDisposition::QueuedPending)) => {
                    let _ = upsert_migration_record(persistence, &record);
                    return pending_or_partial(&record);
                }

                Err(BookmarkMutationError::Conflict) => {
                    emit_bookmark_migration_failure("conflict", &record);
                    return persist_conflict_and_return(persistence, &mut record);
                }

                Err(err) => {
                    let reason = match err {
                        BookmarkMutationError::CorruptedData => "corrupted_data",
                        BookmarkMutationError::InvalidTarget => "invalid_target",
                        BookmarkMutationError::WriteFailed => "write_failed",
                        BookmarkMutationError::Conflict => "conflict",
                    };
                    emit_bookmark_migration_failure(reason, &record);
                    let _ = upsert_migration_record(persistence, &record);
                    return pending_or_partial(&record);
                }
            }

            if let Err(err) = upsert_migration_record(persistence, &record) {
                emit_progress_io_failure("save_bookmarks_progress", &err);
                return pending_or_partial(&record);
            }
        }
    }

    // 步骤 2：依次原子直落盘更新六类强类型字典（绝不入普通待写队列）；任一字典受阻或受保护时立即停止，绝不触碰凭据。
    for dict_key in DICTIONARY_KEYS {
        if record.completed_dictionaries.contains(dict_key) {
            continue;
        }

        let status = rename_dictionary_with_status(
            dict_key,
            &record.old_alias,
            &record.new_alias,
            persistence,
        );

        match status {
            DictionaryUpdateStatus::Persisted => {
                record.completed_dictionaries.insert(dict_key.to_owned());
                record.dictionaries_modified_disk = true;

                if let Err(err) = upsert_migration_record(persistence, &record) {
                    emit_progress_io_failure("save_dictionary_progress", &err);
                    return pending_or_partial(&record);
                }
            }

            DictionaryUpdateStatus::Unchanged => {
                record.completed_dictionaries.insert(dict_key.to_owned());
            }

            DictionaryUpdateStatus::QueuedPending | DictionaryUpdateStatus::Protected => {
                let _ = upsert_migration_record(persistence, &record);
                return pending_or_partial(&record);
            }
        }
    }

    // 步骤 3：凭据迁移前硬前置门禁——重读 SSH 配置与持久化书签，确认全部目标仍与基准一致。
    if !record.credentials_completed {
        if record.ssh_config.is_some() && !verify_ssh_config_baseline(&record) {
            return persist_conflict_and_return(persistence, &mut record);
        }

        if let Err(err) = bookmarks
            .verify_host_alias_targets_persisted(&record.new_alias, &record.bookmark_targets)
        {
            return match err {
                BookmarkMutationError::Conflict => {
                    emit_bookmark_migration_failure("pre_credential_conflict", &record);
                    persist_conflict_and_return(persistence, &mut record)
                }

                _ => {
                    let _ = upsert_migration_record(persistence, &record);
                    pending_or_partial(&record)
                }
            };
        }

        // 步骤 4：按账户逐项迁移安全凭据（绝不覆盖目标已有凭据，绝不重复删除已删源条目或误删源别名新凭据）。
        if let Some(early_outcome) = migrate_credentials_step(&mut record, persistence, secrets) {
            return early_outcome;
        }

        record.credentials_completed = true;

        if let Err(err) = upsert_migration_record(persistence, &record) {
            emit_progress_io_failure("save_credentials_completed", &err);
            return pending_or_partial(&record);
        }
    }

    // 步骤 5：全部步骤均已确认完成，移除持久化进度锚点；若进度清理写盘失败必须按真实变更态返回。
    let did_change = record.has_any_committed_change();

    if let Err(err) = remove_migration_record(persistence, &record.id) {
        emit_progress_io_failure("remove_completed_progress", &err);
        return pending_or_partial(&record);
    }

    if did_change {
        HostAliasMigrationOutcome::Persisted
    } else {
        HostAliasMigrationOutcome::Unchanged
    }
}

/// 执行逐账户凭据迁移步骤；中途遇到任意失败返回 `Some(HostAliasMigrationOutcome)`，全部收敛返回 `None`。
fn migrate_credentials_step(
    record: &mut HostAliasMigrationRecord,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> Option<HostAliasMigrationOutcome> {
    let old_service = format!(
        "{}{}",
        HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX,
        record.old_alias
    );
    let new_service = format!(
        "{}{}",
        HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX,
        record.new_alias
    );

    if !record.credentials_enumerated {
        match secrets.list_accounts(&old_service) {
            Ok(accounts) => {
                record.credentials = accounts
                    .into_iter()
                    .map(|account| CredentialMigrationEntry {
                        account,
                        status: CredentialMigrationStatus::Pending,
                    })
                    .collect();
                record.credentials_enumerated = true;

                if let Err(err) = upsert_migration_record(persistence, record) {
                    emit_progress_io_failure("save_enumerated_credentials", &err);
                    return Some(pending_or_partial(record));
                }
            }

            Err(err) => {
                emit_secret_migration_failure("list_accounts", err, record);
                let _ = upsert_migration_record(persistence, record);
                return Some(pending_or_partial(record));
            }
        }
    }

    for idx in 0..record.credentials.len() {
        let account = record.credentials[idx].account.clone();
        let status = record.credentials[idx].status;

        match status {
            CredentialMigrationStatus::Completed
            | CredentialMigrationStatus::SkippedDestinationOccupied => {
                continue;
            }

            CredentialMigrationStatus::Pending => {
                secrets.invalidate_cached_password(&new_service, &account);

                match secrets.read_password(&new_service, &account) {
                    Ok(Some(_)) => {
                        record.credentials[idx].status =
                            CredentialMigrationStatus::SkippedDestinationOccupied;

                        if let Err(err) = upsert_migration_record(persistence, record) {
                            record.credentials[idx].status = CredentialMigrationStatus::Pending;
                            emit_progress_io_failure("save_skipped_credential", &err);
                            return Some(pending_or_partial(record));
                        }

                        continue;
                    }

                    Err(err) => {
                        emit_secret_migration_failure("read_destination", err, record);
                        let _ = upsert_migration_record(persistence, record);
                        return Some(pending_or_partial(record));
                    }

                    Ok(None) => {}
                }

                secrets.invalidate_cached_password(&old_service, &account);

                let secret_value = match secrets.read_password(&old_service, &account) {
                    Ok(Some(value)) => value,

                    Ok(None) => {
                        record.credentials[idx].status = CredentialMigrationStatus::Completed;

                        if let Err(err) = upsert_migration_record(persistence, record) {
                            record.credentials[idx].status = CredentialMigrationStatus::Pending;
                            emit_progress_io_failure("save_absent_source_credential", &err);
                            return Some(pending_or_partial(record));
                        }

                        continue;
                    }

                    Err(err) => {
                        emit_secret_migration_failure("read_source", err, record);
                        let _ = upsert_migration_record(persistence, record);
                        return Some(pending_or_partial(record));
                    }
                };

                // 写入目标凭据前先落盘 `CopyStarted` 状态锚点。
                record.credentials[idx].status = CredentialMigrationStatus::CopyStarted;

                if let Err(err) = upsert_migration_record(persistence, record) {
                    record.credentials[idx].status = CredentialMigrationStatus::Pending;
                    emit_progress_io_failure("save_copy_started", &err);
                    return Some(pending_or_partial(record));
                }

                if let Err(err) = secrets.set_password(&secret_value, &new_service, &account) {
                    record.credentials[idx].status = CredentialMigrationStatus::Pending;
                    let _ = upsert_migration_record(persistence, record);
                    emit_secret_migration_failure("set_destination", err, record);
                    return Some(pending_or_partial(record));
                }

                record.credentials[idx].status = CredentialMigrationStatus::CopiedToDestination;
                record.credentials_modified = true;

                if let Err(err) = upsert_migration_record(persistence, record) {
                    emit_progress_io_failure("save_copied_to_destination", &err);
                    return Some(pending_or_partial(record));
                }
            }

            CredentialMigrationStatus::CopyStarted => {
                secrets.invalidate_cached_password(&old_service, &account);
                secrets.invalidate_cached_password(&new_service, &account);

                let source_value = match secrets.read_password(&old_service, &account) {
                    Ok(Some(value)) => value,

                    Ok(None) => {
                        record.credentials[idx].status = CredentialMigrationStatus::Completed;

                        if let Err(err) = upsert_migration_record(persistence, record) {
                            record.credentials[idx].status = CredentialMigrationStatus::CopyStarted;
                            emit_progress_io_failure("save_completed_after_copy_started", &err);
                            return Some(pending_or_partial(record));
                        }

                        continue;
                    }

                    Err(err) => {
                        emit_secret_migration_failure("read_source_copy_started", err, record);
                        return Some(pending_or_partial(record));
                    }
                };

                match secrets.read_password(&new_service, &account) {
                    Ok(Some(dest_value)) if dest_value == source_value => {
                        record.credentials[idx].status =
                            CredentialMigrationStatus::CopiedToDestination;
                        record.credentials_modified = true;

                        if let Err(err) = upsert_migration_record(persistence, record) {
                            emit_progress_io_failure("save_copied_resume", &err);
                            return Some(pending_or_partial(record));
                        }
                    }

                    Ok(Some(_)) => {
                        record.credentials[idx].status =
                            CredentialMigrationStatus::SkippedDestinationOccupied;

                        if let Err(err) = upsert_migration_record(persistence, record) {
                            record.credentials[idx].status = CredentialMigrationStatus::CopyStarted;
                            emit_progress_io_failure("save_occupied_resume", &err);
                            return Some(pending_or_partial(record));
                        }

                        continue;
                    }

                    Ok(None) => {
                        if let Err(err) =
                            secrets.set_password(&source_value, &new_service, &account)
                        {
                            record.credentials[idx].status = CredentialMigrationStatus::Pending;
                            let _ = upsert_migration_record(persistence, record);
                            emit_secret_migration_failure("set_destination_resume", err, record);
                            return Some(pending_or_partial(record));
                        }

                        record.credentials[idx].status =
                            CredentialMigrationStatus::CopiedToDestination;
                        record.credentials_modified = true;

                        if let Err(err) = upsert_migration_record(persistence, record) {
                            emit_progress_io_failure("save_copied_after_resume_set", &err);
                            return Some(pending_or_partial(record));
                        }
                    }

                    Err(err) => {
                        emit_secret_migration_failure("read_destination_copy_started", err, record);
                        return Some(pending_or_partial(record));
                    }
                }
            }

            CredentialMigrationStatus::CopiedToDestination => {
                // 从已持久化的 `CopiedToDestination` 恢复重试时，先穿透底层核对源与目标当前凭据：
                // 源已删净或源别名已被重建为不同于目标副本的新凭据时，绝不调用 `try_remove_password`。
                secrets.invalidate_cached_password(&old_service, &account);
                secrets.invalidate_cached_password(&new_service, &account);

                let old_val = match secrets.read_password(&old_service, &account) {
                    Ok(Some(value)) => value,

                    Ok(None) => {
                        record.credentials[idx].status = CredentialMigrationStatus::Completed;
                        record.credentials_modified = true;

                        if let Err(err) = upsert_migration_record(persistence, record) {
                            record.credentials[idx].status =
                                CredentialMigrationStatus::CopiedToDestination;
                            emit_progress_io_failure("save_completed_source_already_gone", &err);
                            return Some(pending_or_partial(record));
                        }

                        continue;
                    }

                    Err(err) => {
                        emit_secret_migration_failure("read_source_copied", err, record);
                        return Some(pending_or_partial(record));
                    }
                };

                let new_val = match secrets.read_password(&new_service, &account) {
                    Ok(value) => value,

                    Err(err) => {
                        emit_secret_migration_failure("read_destination_copied", err, record);
                        return Some(pending_or_partial(record));
                    }
                };

                if new_val.as_deref() != Some(old_val.as_str()) {
                    record.credentials[idx].status = CredentialMigrationStatus::Completed;
                    record.credentials_modified = true;

                    if let Err(err) = upsert_migration_record(persistence, record) {
                        record.credentials[idx].status =
                            CredentialMigrationStatus::CopiedToDestination;
                        emit_progress_io_failure("save_completed_source_recreated", &err);
                        return Some(pending_or_partial(record));
                    }

                    continue;
                }
            }
        }

        // 目标凭据已确认写入且与源条目一致后，再删除源服务名下的旧条目；删除成功后立即持久化 `Completed`。
        if record.credentials[idx].status == CredentialMigrationStatus::CopiedToDestination {
            match secrets.try_remove_password(&old_service, &account) {
                Ok(()) => {
                    record.credentials[idx].status = CredentialMigrationStatus::Completed;
                    record.credentials_modified = true;

                    if let Err(err) = upsert_migration_record(persistence, record) {
                        emit_progress_io_failure("save_credential_completed", &err);
                        return Some(pending_or_partial(record));
                    }
                }

                Err(err) => {
                    secrets.invalidate_cached_password(&old_service, &account);
                    emit_secret_migration_failure("remove_source", err, record);
                    let _ = upsert_migration_record(persistence, record);
                    return Some(pending_or_partial(record));
                }
            }
        }
    }

    None
}

/// 核对 `~/.ssh/config` 中目标别名仍存在且字段与迁移基准完全一致，同时原别名已不存在。
fn verify_ssh_config_baseline(record: &HostAliasMigrationRecord) -> bool {
    let Some(ssh_cfg) = record.ssh_config.as_ref() else {
        return true;
    };

    let Ok(text) = fs::read_to_string(Path::new(&ssh_cfg.config_path)) else {
        return false;
    };

    let aliases = SshConfigFile::new(text).aliases();

    if aliases.iter().any(|entry| entry.alias == record.old_alias) {
        return false;
    }

    aliases.iter().any(|entry| {
        entry.alias == record.new_alias
            && entry.host_name == ssh_cfg.host_name
            && entry.user == ssh_cfg.user
            && entry.port == ssh_cfg.port
            && entry.identity_file == ssh_cfg.identity_file
    })
}

/// 标记锚点进入冲突态并落盘，随后返回 `HostAliasMigrationOutcome::Conflict`。
fn persist_conflict_and_return(
    persistence: &dyn PersistencePort,
    record: &mut HostAliasMigrationRecord,
) -> HostAliasMigrationOutcome {
    record.has_conflict = true;
    let _ = upsert_migration_record(persistence, record);
    HostAliasMigrationOutcome::Conflict
}

/// 按是否已有任意存储介质发生过实际变更，区分返回 `PartiallyCompleted` 或 `QueuedPending`。
fn pending_or_partial(record: &HostAliasMigrationRecord) -> HostAliasMigrationOutcome {
    if record.has_any_committed_change() {
        HostAliasMigrationOutcome::PartiallyCompleted
    } else {
        HostAliasMigrationOutcome::QueuedPending
    }
}

/// 捕获六类强类型字典中当前属于 `old_alias` 的全部源键，供取消挂起队列时精准撤销。
fn snapshot_dictionary_source_keys(
    old_alias: &str,
    persistence: &dyn PersistencePort,
) -> BTreeMap<String, Vec<String>> {
    let mut snapshot = BTreeMap::new();

    if let Some(map) =
        persistence.nested_string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY)
    {
        collect_matching_dict_keys(
            &mut snapshot,
            HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY,
            map.keys(),
            old_alias,
        );
    }

    if let Some(map) =
        persistence.string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY)
    {
        collect_matching_dict_keys(
            &mut snapshot,
            HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
            map.keys(),
            old_alias,
        );
    }

    if let Some(map) =
        persistence.integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
    {
        collect_matching_dict_keys(
            &mut snapshot,
            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
            map.keys(),
            old_alias,
        );
    }

    if let Some(map) = persistence.nested_double_dictionary(RemoteFetchTimesEngine::KEY) {
        collect_matching_dict_keys(
            &mut snapshot,
            RemoteFetchTimesEngine::KEY,
            map.keys(),
            old_alias,
        );
    }

    if let Some(map) = persistence.string_dictionary(PullRequestServices::KEY) {
        collect_matching_dict_keys(
            &mut snapshot,
            PullRequestServices::KEY,
            map.keys(),
            old_alias,
        );
    }

    if let Some(map) = persistence.double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY) {
        collect_matching_dict_keys(
            &mut snapshot,
            BranchArchivingEngine::LAST_CHECK_KEY,
            map.keys(),
            old_alias,
        );
    }

    snapshot
}

/// 筛选字典键集合中归属 `old_alias` 的仓库显示路径并排序记录。
fn collect_matching_dict_keys<'a>(
    snapshot: &mut BTreeMap<String, Vec<String>>,
    dict_key: &str,
    keys: impl Iterator<Item = &'a String>,
    old_alias: &str,
) {
    let mut matched: Vec<String> = keys
        .filter(|id| {
            HostAliasRecordsEngine::remap_display_path_key(id, old_alias, old_alias).is_some()
        })
        .cloned()
        .collect();

    if !matched.is_empty() {
        matched.sort();
        matched.dedup();
        snapshot.insert(dict_key.to_owned(), matched);
    }
}

/// 按字典键类型分发调用原子直落盘（不入普通待写队列）的整张字典重映射。
fn rename_dictionary_with_status(
    dict_key: &str,
    old_alias: &str,
    new_alias: &str,
    persistence: &dyn PersistencePort,
) -> DictionaryUpdateStatus {
    match dict_key {
        HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY => persistence
            .update_nested_string_dictionary_with_status(dict_key, false, &mut |records| {
                HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias)
            }),

        HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY | PullRequestServices::KEY => persistence
            .update_string_dictionary_with_status(dict_key, false, &mut |records| {
                HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias)
            }),

        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY => persistence
            .update_integer_dictionary_with_status(dict_key, false, &mut |records| {
                HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias)
            }),

        RemoteFetchTimesEngine::KEY => persistence.update_nested_double_dictionary_with_status(
            dict_key,
            false,
            &mut |records| HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias),
        ),

        BranchArchivingEngine::LAST_CHECK_KEY => {
            persistence.update_double_dictionary_with_status(dict_key, false, &mut |records| {
                HostAliasRecordsEngine::remap_keys(records, old_alias, new_alias)
            })
        }

        _ => DictionaryUpdateStatus::Unchanged,
    }
}

/// 全量清空协同处置 `host-alias-migrations.json` 的磁盘执行结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostAliasMigrationsClearOutcome {
    /// 磁盘原本不存在进度锚点文件。
    NotFound,

    /// 已确切核实无半途未收敛凭据记录，并已物理删除进度锚点文件。
    Removed,

    /// 存在半途未收敛凭据记录，已清空失效的书签 / 字典 / SSH 字段并原子写回磁盘。
    PreservedModified,

    /// 磁盘锚点文件已仅包含规范化的半途凭据恢复记录，无需改动磁盘。
    PreservedUnchanged,

    /// 锁阻塞、不可读、快照不稳定、JSON 损坏、字段非法或写删失败；已保护原文件绝不删除。
    Failed,
}

/// 在全量清空（`clear_all_outcome` 与授权重试 `retry_pending_clears(false)`）期间，
/// 于 `.host-alias-migrations.lock` 排他锁内对 `host-alias-migrations.json` 执行四态核查与协同处置。
pub(crate) fn clear_host_alias_migrations_on_disk(
    support_dir: &Path,
) -> HostAliasMigrationsClearOutcome {
    let path = migrations_file_path(support_dir);
    let lock_path = support_dir.join(HostAliasRecordsEngine::MIGRATIONS_LOCK_FILE_NAME);

    // 若锚点文件与锚点锁均不存在，直接幂等返回 `NotFound`，避免空目录平白多出锁文件。
    if matches!(
        fs::symlink_metadata(&path),
        Err(ref err) if err.kind() == io::ErrorKind::NotFound
    ) && matches!(
        fs::symlink_metadata(&lock_path),
        Err(ref err) if err.kind() == io::ErrorKind::NotFound
    ) {
        return HostAliasMigrationsClearOutcome::NotFound;
    }

    let locked = with_migrations_dir_lock(support_dir, || {
        let bytes = match read_consistent_file_bytes(&path) {
            Ok(None) => return HostAliasMigrationsClearOutcome::NotFound,

            Ok(Some(bytes)) => bytes,

            Err(reason) => {
                emit_progress_clear_failure("read_migrations_for_clear", &reason);
                return HostAliasMigrationsClearOutcome::Failed;
            }
        };

        let records = match serde_json::from_slice::<Vec<HostAliasMigrationRecord>>(&bytes) {
            Ok(records) => records,

            Err(_) => {
                emit_progress_clear_failure("decode_migrations_for_clear", "invalid_json");
                return HostAliasMigrationsClearOutcome::Failed;
            }
        };

        if records.iter().any(|record| {
            record.id.trim().is_empty()
                || record.old_alias.trim().is_empty()
                || record.new_alias.trim().is_empty()
        }) {
            emit_progress_clear_failure("validate_migrations_for_clear", "invalid_record");
            return HostAliasMigrationsClearOutcome::Failed;
        }

        let all_dicts: BTreeSet<String> = DICTIONARY_KEYS.iter().map(|k| (*k).to_owned()).collect();
        let mut preserved = Vec::new();

        for record in &records {
            let in_flight_credentials: Vec<CredentialMigrationEntry> = record
                .credentials
                .iter()
                .filter(|entry| {
                    matches!(
                        entry.status,
                        CredentialMigrationStatus::CopyStarted
                            | CredentialMigrationStatus::CopiedToDestination
                    )
                })
                .cloned()
                .collect();

            if in_flight_credentials.is_empty() {
                continue;
            }

            // 存在半途未收敛的凭据迁移时，剥离已随全量清空失效的书签 / 字典 / SSH 字段，仅保留凭据恢复项。
            preserved.push(HostAliasMigrationRecord {
                id: record.id.clone(),
                old_alias: record.old_alias.clone(),
                new_alias: record.new_alias.clone(),
                ssh_config: None,
                ssh_config_persisted: false,
                bookmark_targets: Vec::new(),
                bookmarks_persisted: true,
                bookmarks_modified_disk: false,
                dictionary_source_keys: BTreeMap::new(),
                completed_dictionaries: all_dicts.clone(),
                dictionaries_modified_disk: false,
                sidebar_expansion_completed: true,
                credentials_enumerated: true,
                credentials: in_flight_credentials,
                credentials_modified: true,
                credentials_completed: false,
                has_conflict: false,
            });
        }

        if preserved.is_empty() {
            return match fs::remove_file(&path) {
                Ok(()) => HostAliasMigrationsClearOutcome::Removed,

                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    HostAliasMigrationsClearOutcome::NotFound
                }

                Err(err) => {
                    emit_progress_io_failure("remove_migrations_on_clear_all", &err);
                    HostAliasMigrationsClearOutcome::Failed
                }
            };
        }

        if preserved == records {
            return HostAliasMigrationsClearOutcome::PreservedUnchanged;
        }

        if let Err(err) = write_records_file_locked(&path, &preserved) {
            emit_progress_io_failure("preserve_credentials_on_clear_all", &err);
            return HostAliasMigrationsClearOutcome::Failed;
        }

        HostAliasMigrationsClearOutcome::PreservedModified
    });

    match locked {
        Ok(outcome) => outcome,

        Err(err) => {
            emit_progress_io_failure("lock_migrations_for_clear_all", &err);
            HostAliasMigrationsClearOutcome::Failed
        }
    }
}

/// 上报全量清空核查进度锚点失败的脱敏诊断。
fn emit_progress_clear_failure(step: &str, reason: &str) {
    emit_diagnostic(
        HOST_ALIASES_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "全量清空核查主机别名迁移进度记录失败",
        &[
            DiagnosticEntry {
                label: "step".to_owned(),
                value: DiagnosticField::Public(step.to_owned()),
            },
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason.to_owned()),
            },
        ],
    );
}

// MARK: - 持久化进度锚点存储（独立锁文件 + 纯内存兜底）

/// 进程内按目录隔离的迁移锁表（与 `FilePersistence` 的 `.storage.lock` 完全解耦）。
fn migration_dir_locks() -> &'static Mutex<HashMap<PathBuf, Weak<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 纯内存持久化端口下的进度锚点表，按 `application_support_directory` 隔离。
fn in_memory_migration_records() -> &'static Mutex<HashMap<PathBuf, Vec<HostAliasMigrationRecord>>>
{
    static STORE: OnceLock<Mutex<HashMap<PathBuf, Vec<HostAliasMigrationRecord>>>> =
        OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 在独立的 `.host-alias-migrations.lock` 排他锁保护下执行进度锚点读写。
fn with_migrations_dir_lock<T>(support_dir: &Path, action: impl FnOnce() -> T) -> io::Result<T> {
    fs::create_dir_all(support_dir)?;

    let canonical = fs::canonicalize(support_dir).unwrap_or_else(|_| support_dir.to_path_buf());

    let dir_mutex = {
        let mut table = migration_dir_locks()
            .lock()
            .expect("host alias migration dir lock table poisoned");

        if let Some(existing) = table.get(&canonical).and_then(Weak::upgrade) {
            existing
        } else {
            table.retain(|_, weak| weak.strong_count() > 0);
            let created = Arc::new(Mutex::new(()));
            table.insert(canonical, Arc::downgrade(&created));
            created
        }
    };

    let _process_guard = dir_mutex
        .lock()
        .expect("host alias migration process lock poisoned");

    let lock_path = support_dir.join(HostAliasRecordsEngine::MIGRATIONS_LOCK_FILE_NAME);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let lock_file = options.open(&lock_path)?;
    lock_file.lock()?;

    struct FileUnlockGuard(File);

    impl Drop for FileUnlockGuard {
        fn drop(&mut self) {
            let _ = self.0.unlock();
        }
    }

    let _file_guard = FileUnlockGuard(lock_file);
    Ok(action())
}

/// 返回持久化进度锚点文件的完整路径。
fn migrations_file_path(support_dir: &Path) -> PathBuf {
    support_dir.join(HostAliasRecordsEngine::MIGRATIONS_FILE_NAME)
}

/// 读取当前全部持久化迁移进度锚点。
fn load_migration_records(
    persistence: &dyn PersistencePort,
) -> io::Result<Vec<HostAliasMigrationRecord>> {
    let support_dir = persistence.application_support_directory();

    if !persistence.uses_file_storage() {
        let guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");
        return Ok(guard.get(&support_dir).cloned().unwrap_or_default());
    }

    let path = migrations_file_path(&support_dir);

    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Vec<HostAliasMigrationRecord>>(&bytes)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string())),

        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),

        Err(err) => Err(err),
    }
}

/// 在独立锁内读取、插入或更新指定迁移锚点并原子落盘。
fn upsert_migration_record(
    persistence: &dyn PersistencePort,
    record: &HostAliasMigrationRecord,
) -> io::Result<()> {
    let support_dir = persistence.application_support_directory();

    if !persistence.uses_file_storage() {
        let mut guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");
        let list = guard.entry(support_dir).or_default();

        if let Some(existing) = list.iter_mut().find(|item| item.id == record.id) {
            *existing = record.clone();
        } else {
            list.push(record.clone());
        }

        return Ok(());
    }

    with_migrations_dir_lock(&support_dir, || {
        let path = migrations_file_path(&support_dir);
        let mut list = read_records_file_locked(&path)?;

        if let Some(existing) = list.iter_mut().find(|item| item.id == record.id) {
            *existing = record.clone();
        } else {
            list.push(record.clone());
        }

        write_records_file_locked(&path, &list)
    })?
}

/// 在独立锁内移除指定标识的迁移锚点；锚点列表清空时删除进度文件。
fn remove_migration_record(persistence: &dyn PersistencePort, id: &str) -> io::Result<()> {
    remove_migration_record_if(persistence, id, |_| true)
}

/// 在独立锁内按谓词条件移除指定标识的迁移锚点；列表清空时删除进度文件。
fn remove_migration_record_if(
    persistence: &dyn PersistencePort,
    id: &str,
    predicate: impl Fn(&HostAliasMigrationRecord) -> bool,
) -> io::Result<()> {
    let support_dir = persistence.application_support_directory();

    if !persistence.uses_file_storage() {
        let mut guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");

        if let Some(list) = guard.get_mut(&support_dir) {
            list.retain(|item| item.id != id || !predicate(item));

            if list.is_empty() {
                guard.remove(&support_dir);
            }
        }

        return Ok(());
    }

    with_migrations_dir_lock(&support_dir, || {
        let path = migrations_file_path(&support_dir);
        let mut list = read_records_file_locked(&path)?;
        let before = list.len();
        list.retain(|item| item.id != id || !predicate(item));

        if list.len() == before {
            return Ok(());
        }

        if list.is_empty() {
            match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            }
        } else {
            write_records_file_locked(&path, &list)
        }
    })?
}

/// 在已持有迁移锁时读取进度文件。
fn read_records_file_locked(path: &Path) -> io::Result<Vec<HostAliasMigrationRecord>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<Vec<HostAliasMigrationRecord>>(&bytes)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string())),

        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),

        Err(err) => Err(err),
    }
}

/// 在已持有迁移锁时原子写入进度文件（权限收紧为 `0o600`）。
fn write_records_file_locked(path: &Path, list: &[HostAliasMigrationRecord]) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(list)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
    atomic_write_file(path, &bytes, false)
}

/// 上报书签迁移失败的脱敏诊断。
fn emit_bookmark_migration_failure(reason: &str, record: &HostAliasMigrationRecord) {
    emit_diagnostic(
        HOST_ALIASES_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "迁移主机别名对应的仓库书签失败",
        &[
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason.to_owned()),
            },
            DiagnosticEntry {
                label: "oldAlias".to_owned(),
                value: DiagnosticField::Private(record.old_alias.clone()),
            },
            DiagnosticEntry {
                label: "newAlias".to_owned(),
                value: DiagnosticField::Private(record.new_alias.clone()),
            },
        ],
    );
}

/// 上报凭据迁移失败的脱敏诊断（绝不包含任何凭据内容）。
fn emit_secret_migration_failure(
    step: &str,
    error: SecretStoreError,
    record: &HostAliasMigrationRecord,
) {
    let reason = match error {
        SecretStoreError::UnsupportedItem => "unsupported_item".to_owned(),
        SecretStoreError::Exit(code) => format!("exit_{code}"),
    };

    emit_diagnostic(
        HOST_ALIASES_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "迁移主机别名对应的安全凭据失败",
        &[
            DiagnosticEntry {
                label: "step".to_owned(),
                value: DiagnosticField::Public(step.to_owned()),
            },
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason),
            },
            DiagnosticEntry {
                label: "oldAlias".to_owned(),
                value: DiagnosticField::Private(record.old_alias.clone()),
            },
            DiagnosticEntry {
                label: "newAlias".to_owned(),
                value: DiagnosticField::Private(record.new_alias.clone()),
            },
        ],
    );
}

/// 上报迁移进度锚点读写失败的脱敏诊断。
fn emit_progress_io_failure(step: &str, err: &io::Error) {
    emit_diagnostic(
        HOST_ALIASES_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "更新主机别名迁移进度记录失败",
        &[
            DiagnosticEntry {
                label: "step".to_owned(),
                value: DiagnosticField::Public(step.to_owned()),
            },
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(format!("{:?}", err.kind())),
            },
        ],
    );
}
