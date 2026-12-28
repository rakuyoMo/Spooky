//! SSH 主机别名改名时的跨存储联动迁移引擎：
//! 以不含任何凭据原文的版本化持久化进度锚点为唯一进度依据，严格按序推进 SSH 配置预检、
//! 书签重定位、六类冻结字典迁移、安全凭据基线核验迁移与宿主侧边栏偏好收尾，
//! 并通过 CAS 版本推进、取消生命周期持久化与授权失效隔离，确保并发推进 / 取消 / 清理与跨重启恢复安全收敛。

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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

    /// 重读核对发现原配置、书签身份基准、字典值基准、凭据指纹或迁移授权状态已偏离，拒绝继续迁移。
    Conflict,

    /// 已有部分介质落盘，剩余步骤失败并已保留持久化进度锚点，等待显式重试或取消。
    PartiallyCompleted,

    /// 指定的持久化迁移记录已不存在（已完成或已被取消）。
    NotFound,
}

/// 取消持久化主机别名迁移的结构化结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostAliasCancelOutcome {
    /// 需要回滚的目标凭据副本已确认移除（或安全保留），持久化迁移记录已从磁盘删除。
    Cancelled,

    /// 指定的迁移记录已不存在（已完成或已取消）。
    NotFound,

    /// 目标凭据副本读取 / 删除失败、删源仍在进行或进度文件更新失败；记录已以取消中状态保留待重试取消。
    CleanupIncomplete,
}

/// 发起主机别名改名（含可选侧边栏冻结键）时的返回结果。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HostAliasRenameResult {
    /// 已创建的持久化迁移锚点标识；若本次无工作项或入队前即失败则为 `None`。
    pub migration_id: Option<String>,

    /// 本次执行的结构化结果分类。
    pub outcome: HostAliasMigrationOutcome,
}

/// 待由宿主 UI 层执行的侧边栏展开态迁移计划（绝不含凭据，仅在关联记录仍有效且前置步骤全完成时返回）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PendingSidebarMigrationPlan {
    /// 关联的迁移记录稳定大写 UUID。
    pub migration_id: String,

    /// 原主机别名。
    pub old_alias: String,

    /// 目标主机别名。
    pub new_alias: String,

    /// 发起迁移时冻结的侧边栏源键列表。
    pub source_keys: Vec<String>,
}

/// 领取待由宿主 UI 层执行的侧边栏展开态迁移计划时的结构化结果分类（严禁将锁失败或并发取消折叠为 `NotNeeded`）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SidebarMigrationClaim {
    /// 锚点仍处于 `Active`、前置步骤全部完成且 `sidebar_started` 已落盘，返回待执行的侧边栏迁移计划。
    Ready(PendingSidebarMigrationPlan),

    /// 当前迁移已完成或不存在待迁移的侧边栏源键。
    NotNeeded,

    /// 锚点已被并发取消（处于 `Cancelling` 或预期存在却已消失）或进入冲突 / 授权已撤销状态。
    Conflict,

    /// 锁阻塞或读写进度锚点失败；`partially_completed` 标明是否已有任意介质发生物理变更。
    TransientFailure {
        /// 是否已有任意存储介质发生物理变更。
        partially_completed: bool,
    },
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

    /// 上次核对或重试是否检测到基准冲突或授权已失效。
    pub has_conflict: bool,

    /// 仓库书签迁移步骤是否已实际落盘。
    pub bookmarks_completed: bool,

    /// 六类持久化字典迁移步骤中是否已有字典实际落盘。
    pub dictionaries_completed: bool,

    /// 安全凭据迁移步骤是否已产生写入或完成收敛。
    pub credentials_completed: bool,

    /// 记录是否处于取消清理中（上次取消未能清完目标副本或删锚点失败，待再次取消收敛）。
    pub is_cancelling: bool,

    /// 记录是否尚有待宿主 UI 层收尾的侧边栏展开态迁移步骤。
    pub sidebar_pending: bool,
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

/// 迁移进度记录的生命周期阶段，用于让推进与取消在跨实例边界严格互斥。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum HostAliasMigrationLifecycle {
    /// 活跃迁移态，允许推进或转入取消。
    #[default]
    Active,

    /// 取消清理态，禁止再继续推进或删源，只允许清理目标副本并最终移除记录。
    Cancelling,
}

/// 单个钥匙串账户的迁移子状态（绝不保存凭据明文）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CredentialMigrationStatus {
    /// 尚未开始复制到目标服务。
    Pending,

    /// 已落盘源凭据摘要并准备向目标服务写入凭据副本。
    CopyStarted,

    /// 目标服务凭据副本已确认写入，待核验两端后删除源服务条目。
    CopiedToDestination,

    /// 已确认两端匹配且即将删除源服务条目；此阶段并发取消绝不得删除目标副本。
    RemovingSource,

    /// 目标服务已写入且源服务条目已删除，后续重试绝不重复删写。
    Completed,

    /// 目标服务原本已存在其他凭据（兼容旧记录反序列化）。
    SkippedDestinationOccupied,

    /// 源原本无凭据，或取消清理后确认目标副本已不存在。
    DestinationAbsent,
}

/// 单个钥匙串账户的持久化迁移进度条目（仅记录账户名、状态与加盐 SHA-256 摘要，绝无密码明文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialMigrationEntry {
    /// 钥匙串账户名（不含凭据值）。
    pub account: String,

    /// 当前迁移子状态。
    pub status: CredentialMigrationStatus,

    /// 发起复制前计算的加盐 SHA-256 摘要 hex（零明文落盘），用于后续删源核验与取消归属核验。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_digest: Option<String>,
}

/// 六类强类型字典中单条冻结目标的值快照。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
enum FrozenDictionaryValue {
    /// 字符串标量值。
    String(String),

    /// 整数标量值。
    Integer(i64),

    /// 浮点数标量值。
    Double(f64),

    /// 嵌套字符串映射值（有序键以便确定性序列化与相等比较）。
    NestedString(BTreeMap<String, String>),

    /// 嵌套浮点数映射值（有序键以便确定性序列化与相等比较）。
    NestedDouble(BTreeMap<String, f64>),
}

impl PartialEq for FrozenDictionaryValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Integer(a), Self::Integer(b)) => a == b,
            (Self::Double(a), Self::Double(b)) => a.to_bits() == b.to_bits(),
            (Self::NestedString(a), Self::NestedString(b)) => a == b,

            (Self::NestedDouble(a), Self::NestedDouble(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|((ka, va), (kb, vb))| ka == kb && va.to_bits() == vb.to_bits())
            }

            _ => false,
        }
    }
}

impl Eq for FrozenDictionaryValue {}

/// 单张字典中一条受迁移影响的冻结源条目基准。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrozenDictionaryTarget {
    /// 发起迁移时的原仓库显示路径键。
    source_key: String,

    /// 目标主机别名对应的新仓库显示路径键。
    destination_key: String,

    /// 发起迁移时观察到的强类型值基准。
    expected_value: FrozenDictionaryValue,

    /// 发起迁移时 `destination_key` 是否已存在值；为 `true` 时保持跳过，绝不覆盖目标也不删源键。
    #[serde(default)]
    destination_occupied_at_start: bool,
}

/// 单张持久化字典的冻结迁移计划。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrozenDictionaryPlan {
    /// 所属持久化字典键名（属于 `DICTIONARY_KEYS` 之一）。
    dict_key: String,

    /// 发起时刻属于 `old_alias` 的冻结源条目列表。
    #[serde(default)]
    targets: Vec<FrozenDictionaryTarget>,

    /// 本张字典是否已开始尝试提交写盘（仅 `started == true` 时重试才认可幂等已迁移态）。
    #[serde(default)]
    started: bool,

    /// 本张字典是否已确认落盘完成或无需改动。
    #[serde(default)]
    completed: bool,
}

/// 旧版记录反序列化时默认版本号。
const fn default_revision() -> u64 {
    1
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

    /// 单调递增的 CAS 版本号，每次写回磁盘递增 1。
    #[serde(default = "default_revision")]
    revision: u64,

    /// 当前迁移记录生命周期（活跃或取消中）。
    #[serde(default)]
    lifecycle: HostAliasMigrationLifecycle,

    /// 全量清空是否已撤销本次迁移的推进授权；为 `true` 时仅允许取消清理，严禁继续推进或删源。
    #[serde(default)]
    authorization_cleared: bool,

    /// 本次迁移专属的随机摘要盐 hex（绝不含明文凭据）。
    #[serde(default)]
    digest_salt: String,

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

    /// 兼容旧记录的字典源键表（新记录使用 `dictionary_plans`）。
    #[serde(default)]
    dictionary_source_keys: BTreeMap<String, Vec<String>>,

    /// 发起迁移时冻结的六类字典迁移计划列表。
    #[serde(default)]
    dictionary_plans: Vec<FrozenDictionaryPlan>,

    /// 已确认落盘完成或无需改动的字典键集合。
    #[serde(default)]
    completed_dictionaries: BTreeSet<String>,

    /// 六类字典步骤中是否至少有一张字典实际对磁盘产生了变更。
    #[serde(default)]
    dictionaries_modified_disk: bool,

    /// 发起迁移时冻结的纯 UI 侧边栏展开态源键列表。
    #[serde(default)]
    sidebar_source_keys: Vec<String>,

    /// 宿主 UI 层是否已领取并开始执行侧边栏展开态迁移。
    #[serde(default)]
    sidebar_started: bool,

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

    /// 上次核对或重试是否检测到基准冲突或授权失效。
    #[serde(default)]
    has_conflict: bool,
}

impl HostAliasMigrationRecord {
    /// 判断是否已有任意存储介质（SSH 配置、书签、字典、侧边栏或凭据）发生过实际变更。
    fn has_any_committed_change(&self) -> bool {
        self.ssh_config_persisted
            || self.bookmarks_modified_disk
            || self.dictionaries_modified_disk
            || self.sidebar_started
            || (!self.sidebar_source_keys.is_empty() && self.sidebar_expansion_completed)
            || self.credentials_modified
            || self.credentials.iter().any(|entry| {
                matches!(
                    entry.status,
                    CredentialMigrationStatus::CopyStarted
                        | CredentialMigrationStatus::CopiedToDestination
                        | CredentialMigrationStatus::RemovingSource
                        | CredentialMigrationStatus::Completed
                )
            })
    }

    /// 判断是否仍存在待由宿主 UI 层完成的侧边栏展开态迁移步骤。
    fn needs_sidebar_completion(&self) -> bool {
        !self.sidebar_source_keys.is_empty() && !self.sidebar_expansion_completed
    }

    /// 判断是否所有冻结字典计划均已收敛完成。
    fn all_dictionaries_completed(&self) -> bool {
        let plans_done = self.dictionary_plans.iter().all(|plan| plan.completed);
        let legacy_done = self
            .dictionary_source_keys
            .keys()
            .all(|key| self.completed_dictionaries.contains(key));
        plans_done && legacy_done
    }

    /// 转换为供界面展示的轻量待恢复摘要。
    fn to_summary(&self) -> PendingHostAliasMigrationSummary {
        PendingHostAliasMigrationSummary {
            id: self.id.clone(),
            old_alias: self.old_alias.clone(),
            new_alias: self.new_alias.clone(),
            partially_completed: self.has_any_committed_change(),
            has_conflict: self.has_conflict,
            bookmarks_completed: self.bookmarks_modified_disk,
            dictionaries_completed: self.dictionaries_modified_disk,
            credentials_completed: self.credentials_modified,
            is_cancelling: self.lifecycle == HostAliasMigrationLifecycle::Cancelling,
            sidebar_pending: self.needs_sidebar_completion(),
        }
    }
}

/// CAS 磁盘进度更新结果分类。
enum CasResult<T> {
    /// 前置版本与生命周期核对通过并已原子落盘。
    Updated(T),

    /// 记录已被删除、版本已过期或生命周期已变化（例如被另一实例取消）。
    PreconditionFailed,

    /// 锁获取或磁盘原子写入失败。
    IoError(io::Error),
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

    /// 凭据删源与取消清理共享的短排他锁文件名（锁序固定：外层本锁，内层 `.host-alias-migrations.lock`）。
    pub const CREDENTIALS_LOCK_FILE_NAME: &'static str = ".host-alias-credentials.lock";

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
    pub fn begin_with_ssh_config(
        old_alias: &str,
        new_alias: &str,
        ssh_config: HostAliasSshConfigBaseline,
        bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> Result<String, HostAliasMigrationOutcome> {
        Self::begin_with_ssh_config_and_sidebar_keys(
            old_alias,
            new_alias,
            ssh_config,
            &[],
            bookmarks,
            persistence,
            secrets,
        )
    }

    /// 在改写 `~/.ssh/config` 之前先落盘含冻结侧边栏源键的迁移进度锚点。
    pub fn begin_with_ssh_config_and_sidebar_keys(
        old_alias: &str,
        new_alias: &str,
        ssh_config: HostAliasSshConfigBaseline,
        sidebar_source_keys: &[String],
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
            sidebar_source_keys,
            bookmarks,
            persistence,
            secrets,
        );
        let id = record.id.clone();

        if let Err(err) = insert_new_migration_record(persistence, &record) {
            emit_progress_io_failure("begin_with_ssh_config", &err);
            return Err(HostAliasMigrationOutcome::QueuedPending);
        }

        Ok(id)
    }

    /// 当 `~/.ssh/config` 写入本身失败或发生 `.changed` 时，立即移除尚未开始执行的预置锚点。
    pub fn abort_unstarted(migration_id: &str, persistence: &dyn PersistencePort) {
        let _ = remove_migration_record_if(persistence, migration_id, |record| {
            record.lifecycle == HostAliasMigrationLifecycle::Active
                && !record.has_any_committed_change()
        });
    }

    /// 在 `~/.ssh/config` 已确认落盘后核对 SSH 配置基准，通过后再推进书签、六类字典与凭据迁移。
    pub fn continue_after_ssh_config_persisted(
        migration_id: &str,
        bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> HostAliasMigrationOutcome {
        let Ok(records) = load_migration_records(persistence) else {
            return HostAliasMigrationOutcome::PartiallyCompleted;
        };

        let Some(record) = records.into_iter().find(|item| item.id == migration_id) else {
            return HostAliasMigrationOutcome::NotFound;
        };

        execute_migration_record(record, bookmarks, persistence, secrets)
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
        Self::rename_with_sidebar_keys(old_alias, new_alias, &[], bookmarks, persistence, secrets)
            .outcome
    }

    /// 主机别名改名时连同宿主冻结的侧边栏源键列表一并纳入迁移进度生命周期，返回锚点标识与结构化结果。
    pub fn rename_with_sidebar_keys(
        old_alias: &str,
        new_alias: &str,
        sidebar_source_keys: &[String],
        bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> HostAliasRenameResult {
        if old_alias.is_empty() || new_alias.is_empty() || old_alias == new_alias {
            return HostAliasRenameResult {
                migration_id: None,
                outcome: HostAliasMigrationOutcome::Unchanged,
            };
        }

        let record = build_initial_record(
            old_alias,
            new_alias,
            None,
            sidebar_source_keys,
            bookmarks,
            persistence,
            secrets,
        );

        let has_active_dict_work = record.dictionary_plans.iter().any(|plan| {
            plan.targets
                .iter()
                .any(|target| !target.destination_occupied_at_start)
        });
        let has_work = !record.bookmark_targets.is_empty()
            || has_active_dict_work
            || !record.sidebar_source_keys.is_empty()
            || !record.credentials_enumerated
            || !record.credentials.is_empty();

        if !has_work {
            return HostAliasRenameResult {
                migration_id: None,
                outcome: HostAliasMigrationOutcome::Unchanged,
            };
        }

        let migration_id = record.id.clone();

        // 写入顺序硬约束：首次跨介质变更之前先持久化不含凭据明文的版本化进度锚点。
        if let Err(err) = insert_new_migration_record(persistence, &record) {
            emit_progress_io_failure("save_initial_progress", &err);
            return HostAliasRenameResult {
                migration_id: None,
                outcome: HostAliasMigrationOutcome::QueuedPending,
            };
        }

        let outcome = execute_migration_record(record, bookmarks, persistence, secrets);

        HostAliasRenameResult {
            migration_id: Some(migration_id),
            outcome,
        }
    }

    /// 显式重试指定标识的持久化主机别名迁移记录（支持跨重启恢复）：
    /// 记录缺失时返回 `NotFound`；记录处于取消中或授权已被清空时直接拒绝返回 `Conflict`。
    pub fn retry(
        migration_id: &str,
        bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> HostAliasMigrationOutcome {
        let Ok(records) = load_migration_records(persistence) else {
            return HostAliasMigrationOutcome::PartiallyCompleted;
        };

        let Some(record) = records.into_iter().find(|item| item.id == migration_id) else {
            return HostAliasMigrationOutcome::NotFound;
        };

        execute_migration_record(record, bookmarks, persistence, secrets)
    }

    /// 查询并领取指定迁移记录待由宿主 UI 层执行的侧边栏展开态迁移计划，以结构化枚举穿透全部终态与失败状态：
    /// - 锚点 `Active`、未冲突且前置全部完成时确保 `sidebar_started = true` 落盘并返回 `Ready(plan)`；
    /// - 已转入 `Cancelling`、冲突、授权撤销或预期存在却已被并发取消删除时返回 `Conflict`；
    /// - 锁阻塞或读写锚点失败时返回 `TransientFailure { partially_completed }`，绝不折叠为 `NotNeeded`。
    pub fn pending_sidebar_migration(
        migration_id: &str,
        expects_sidebar: bool,
        persistence: &dyn PersistencePort,
    ) -> SidebarMigrationClaim {
        let support_dir = persistence.application_support_directory();

        let classify_record =
            |record: &mut HostAliasMigrationRecord| -> Result<SidebarMigrationClaim, bool> {
                if record.lifecycle != HostAliasMigrationLifecycle::Active
                    || record.authorization_cleared
                    || record.has_conflict
                {
                    return Ok(SidebarMigrationClaim::Conflict);
                }

                if !record.needs_sidebar_completion() {
                    return Ok(SidebarMigrationClaim::NotNeeded);
                }

                if !record.bookmarks_persisted
                    || !record.all_dictionaries_completed()
                    || !record.credentials_completed
                {
                    return Ok(SidebarMigrationClaim::TransientFailure {
                        partially_completed: record.has_any_committed_change(),
                    });
                }

                if !record.sidebar_started {
                    record.sidebar_started = true;
                    record.revision = record.revision.saturating_add(1);
                    return Err(true);
                }

                Ok(SidebarMigrationClaim::Ready(PendingSidebarMigrationPlan {
                    migration_id: record.id.clone(),
                    old_alias: record.old_alias.clone(),
                    new_alias: record.new_alias.clone(),
                    source_keys: record.sidebar_source_keys.clone(),
                }))
            };

        if !persistence.uses_file_storage() {
            let mut guard = in_memory_migration_records()
                .lock()
                .expect("in-memory host alias migrations lock poisoned");

            let Some(record) = guard
                .get_mut(&support_dir)
                .and_then(|list| list.iter_mut().find(|item| item.id == migration_id))
            else {
                return if expects_sidebar {
                    SidebarMigrationClaim::Conflict
                } else {
                    SidebarMigrationClaim::NotNeeded
                };
            };

            return match classify_record(record) {
                Ok(claim) => claim,

                Err(_) => SidebarMigrationClaim::Ready(PendingSidebarMigrationPlan {
                    migration_id: record.id.clone(),
                    old_alias: record.old_alias.clone(),
                    new_alias: record.new_alias.clone(),
                    source_keys: record.sidebar_source_keys.clone(),
                }),
            };
        }

        let locked = with_migrations_dir_lock(&support_dir, || {
            let path = migrations_file_path(&support_dir);
            let mut list = read_records_file_locked(&path)?;

            let Some(record) = list.iter_mut().find(|item| item.id == migration_id) else {
                return Ok(if expects_sidebar {
                    SidebarMigrationClaim::Conflict
                } else {
                    SidebarMigrationClaim::NotNeeded
                });
            };

            match classify_record(record) {
                Ok(claim) => Ok(claim),

                Err(_) => {
                    let plan = PendingSidebarMigrationPlan {
                        migration_id: record.id.clone(),
                        old_alias: record.old_alias.clone(),
                        new_alias: record.new_alias.clone(),
                        source_keys: record.sidebar_source_keys.clone(),
                    };

                    write_records_file_locked(&path, &list)?;
                    Ok(SidebarMigrationClaim::Ready(plan))
                }
            }
        });

        match locked {
            Ok(Ok(claim)) => claim,

            Ok(Err(err)) => {
                emit_progress_io_failure("mark_sidebar_started", &err);
                SidebarMigrationClaim::TransientFailure {
                    partially_completed: best_effort_partially_completed(persistence, migration_id),
                }
            }

            Err(err) => {
                emit_progress_io_failure("lock_mark_sidebar_started", &err);
                SidebarMigrationClaim::TransientFailure {
                    partially_completed: best_effort_partially_completed(persistence, migration_id),
                }
            }
        }
    }

    /// 在宿主 UI 层完成侧边栏展开态迁移后，于迁移锁内 CAS 核验记录仍有效并移除已完成的持久化进度锚点；
    /// 若移除写盘被锁阻塞或失败，保留锚点并返回 `PartiallyCompleted` 供重启后幂等重试。
    pub fn complete_sidebar_migration(
        migration_id: &str,
        persistence: &dyn PersistencePort,
    ) -> HostAliasMigrationOutcome {
        let support_dir = persistence.application_support_directory();

        if !persistence.uses_file_storage() {
            let mut guard = in_memory_migration_records()
                .lock()
                .expect("in-memory host alias migrations lock poisoned");

            let Some(list) = guard.get_mut(&support_dir) else {
                return HostAliasMigrationOutcome::NotFound;
            };

            let Some(pos) = list.iter().position(|item| item.id == migration_id) else {
                return HostAliasMigrationOutcome::NotFound;
            };

            let record = &list[pos];

            if record.lifecycle != HostAliasMigrationLifecycle::Active
                || record.authorization_cleared
                || record.has_conflict
            {
                return HostAliasMigrationOutcome::Conflict;
            }

            list.remove(pos);

            if list.is_empty() {
                guard.remove(&support_dir);
            }

            return HostAliasMigrationOutcome::Persisted;
        }

        let locked = with_migrations_dir_lock(&support_dir, || {
            let path = migrations_file_path(&support_dir);
            let mut list = read_records_file_locked(&path)?;

            let Some(pos) = list.iter().position(|item| item.id == migration_id) else {
                return Ok(HostAliasMigrationOutcome::NotFound);
            };

            let record = &list[pos];

            if record.lifecycle != HostAliasMigrationLifecycle::Active
                || record.authorization_cleared
                || record.has_conflict
            {
                return Ok(HostAliasMigrationOutcome::Conflict);
            }

            list.remove(pos);
            write_or_remove_records_file_locked(&path, &list)?;
            Ok(HostAliasMigrationOutcome::Persisted)
        });

        match locked {
            Ok(Ok(outcome)) => outcome,

            Ok(Err(err)) => {
                emit_progress_io_failure("complete_sidebar_migration", &err);
                HostAliasMigrationOutcome::PartiallyCompleted
            }

            Err(err) => {
                emit_progress_io_failure("lock_complete_sidebar_migration", &err);
                HostAliasMigrationOutcome::PartiallyCompleted
            }
        }
    }

    /// 显式取消指定标识的持久化主机别名迁移记录：
    /// 先经 `.host-alias-credentials.lock` 排斥跨线程 / 跨进程在途删源（同线程同步钩子重入时跳过重入锁以防自死锁），
    /// 在迁移锁内将记录持久化切换为 `Cancelling`（阻断并发推进与删源），
    /// 再安全清理确属本次迁移的目标凭据副本；任一清理或删锚点失败时保留 `Cancelling` 记录并返回 `CleanupIncomplete`。
    pub fn cancel(
        migration_id: &str,
        _bookmarks: &BookmarkEngine,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> HostAliasCancelOutcome {
        // 同线程同步钩子在 `RemovingSource` 删源关键区内重入调用 `cancel` 时，
        // 绝不重入获取 `.host-alias-credentials.lock`（防自死锁），且绝不删除正在删源的目标副本。
        if is_current_thread_removing_source(migration_id) {
            return cancel_with_credentials_policy(persistence, migration_id, secrets, true);
        }

        // 文件存储下若锚点文件本身已不存在，直接返回 `NotFound`，避免空目录平白生成凭据锁文件。
        if persistence.uses_file_storage() {
            let path = migrations_file_path(&persistence.application_support_directory());

            if matches!(
                fs::symlink_metadata(&path),
                Err(ref err) if err.kind() == io::ErrorKind::NotFound
            ) {
                return HostAliasCancelOutcome::NotFound;
            }
        }

        match with_credentials_lock(persistence, || {
            cancel_with_credentials_policy(persistence, migration_id, secrets, false)
        }) {
            Ok(outcome) => outcome,

            Err(err) => {
                emit_progress_io_failure("lock_credentials_for_cancel", &err);
                HostAliasCancelOutcome::CleanupIncomplete
            }
        }
    }
}

/// 在确定凭据锁策略后执行取消生命周期切换、目标凭据副本安全清理与持久化锚点移除。
fn cancel_with_credentials_policy(
    persistence: &dyn PersistencePort,
    migration_id: &str,
    secrets: &dyn SecretStorePort,
    same_thread_removing_source: bool,
) -> HostAliasCancelOutcome {
    let mut record = match transition_to_cancelling(persistence, migration_id) {
        Ok(Some(record)) => record,
        Ok(None) => return HostAliasCancelOutcome::NotFound,

        Err(err) => {
            emit_progress_io_failure("transition_to_cancelling", &err);
            return HostAliasCancelOutcome::CleanupIncomplete;
        }
    };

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
    let mut has_cleanup_error = false;
    let mut progressed_any_entry = false;

    for idx in 0..record.credentials.len() {
        let status = record.credentials[idx].status;

        match status {
            CredentialMigrationStatus::Pending
            | CredentialMigrationStatus::DestinationAbsent
            | CredentialMigrationStatus::SkippedDestinationOccupied => {
                if status != CredentialMigrationStatus::DestinationAbsent {
                    record.credentials[idx].status = CredentialMigrationStatus::DestinationAbsent;
                    progressed_any_entry = true;
                }

                continue;
            }

            // 同线程栈下方正在执行删源：绝不删除目标副本，待删源返回后由再次取消安全收敛。
            CredentialMigrationStatus::RemovingSource if same_thread_removing_source => {
                has_cleanup_error = true;
                continue;
            }

            // 持有 `.host-alias-credentials.lock` 后全局无存活删源执行者，
            // `RemovingSource` 与 `CopiedToDestination` 统一按源 / 目标重读核验安全收敛。
            CredentialMigrationStatus::RemovingSource
            | CredentialMigrationStatus::CopyStarted
            | CredentialMigrationStatus::CopiedToDestination
            | CredentialMigrationStatus::Completed => {}
        }

        let account = record.credentials[idx].account.clone();
        let copied_digest = record.credentials[idx].copied_digest.clone();

        secrets.invalidate_cached_password(&old_service, &account);
        secrets.invalidate_cached_password(&new_service, &account);

        let old_val = match secrets.read_password(&old_service, &account) {
            Ok(value) => value,

            Err(err) => {
                emit_secret_migration_failure("cancel_read_source", err, &record);
                has_cleanup_error = true;
                continue;
            }
        };

        let new_val = match secrets.read_password(&new_service, &account) {
            Ok(value) => value,

            Err(err) => {
                emit_secret_migration_failure("cancel_read_destination", err, &record);
                has_cleanup_error = true;
                continue;
            }
        };

        let Some(dest_secret) = new_val else {
            record.credentials[idx].status = CredentialMigrationStatus::DestinationAbsent;
            progressed_any_entry = true;
            continue;
        };

        // 源凭据已不存在时，目标就是唯一剩余的有效凭据，绝不删除。
        if old_val.is_none() {
            record.credentials[idx].status = CredentialMigrationStatus::DestinationAbsent;
            progressed_any_entry = true;
            continue;
        }

        // 无法证明目标凭据属于本次迁移副本（缺摘要或摘要不匹配，如用户已替换）时，绝不误删。
        let matches_copied_digest = copied_digest.as_deref().is_some_and(|expected| {
            !record.digest_salt.is_empty()
                && compute_secret_digest(&record.digest_salt, &dest_secret) == expected
        });

        if !matches_copied_digest {
            record.credentials[idx].status = CredentialMigrationStatus::DestinationAbsent;
            progressed_any_entry = true;
            continue;
        }

        match secrets.remove_password_if_matching(&dest_secret, &new_service, &account) {
            Ok(_) => {
                record.credentials[idx].status = CredentialMigrationStatus::DestinationAbsent;
                progressed_any_entry = true;
            }

            Err(err) => {
                secrets.invalidate_cached_password(&new_service, &account);
                emit_secret_migration_failure("cancel_remove_destination", err, &record);
                has_cleanup_error = true;
            }
        }
    }

    if has_cleanup_error {
        if progressed_any_entry {
            let updated_credentials = record.credentials.clone();
            let _ = cas_update_migration_record(
                persistence,
                &record.id,
                record.revision,
                HostAliasMigrationLifecycle::Cancelling,
                |current| {
                    current.credentials = updated_credentials;
                },
            );
        }

        return HostAliasCancelOutcome::CleanupIncomplete;
    }

    match cas_remove_migration_record(
        persistence,
        &record.id,
        record.revision,
        HostAliasMigrationLifecycle::Cancelling,
    ) {
        CasResult::Updated(_) => HostAliasCancelOutcome::Cancelled,

        CasResult::PreconditionFailed => {
            // 若已被另一实例清理完则视为 `NotFound`；若磁盘仍存在更新后的取消记录则要求继续清理。
            match load_single_record_locked(persistence, &record.id) {
                Ok(None) => HostAliasCancelOutcome::NotFound,
                _ => HostAliasCancelOutcome::CleanupIncomplete,
            }
        }

        CasResult::IoError(err) => {
            emit_progress_io_failure("remove_cancelled_progress", &err);
            HostAliasCancelOutcome::CleanupIncomplete
        }
    }
}

/// 生成用于凭据摘要计算的随机盐 hex（16 字节随机数，异常时回退随机 UUID）。
fn generate_digest_salt() -> String {
    let mut bytes = [0u8; 16];

    if getrandom::fill(&mut bytes).is_ok() {
        let mut hex = String::with_capacity(32);

        for byte in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }

        hex
    } else {
        generate_uuid_v4_upper()
    }
}

/// 使用加盐 SHA-256 计算凭据指纹 hex（`sha256(salt || 0x00 || secret)`），绝不落盘明文凭据。
fn compute_secret_digest(salt: &str, secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update([0u8]);
    hasher.update(secret.as_bytes());
    let digest = hasher.finalize();

    let mut hex = String::with_capacity(64);

    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }

    hex
}

/// 捕获发起迁移时刻的书签目标基准、六类冻结字典计划、侧边栏源键与源服务待迁移凭据账户列表。
fn build_initial_record(
    old_alias: &str,
    new_alias: &str,
    ssh_config: Option<HostAliasSshConfigBaseline>,
    sidebar_source_keys: &[String],
    bookmarks: &BookmarkEngine,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> HostAliasMigrationRecord {
    let bookmark_targets = bookmarks.snapshot_host_alias_targets(old_alias, new_alias);
    let dictionary_plans = snapshot_dictionary_plans(old_alias, new_alias, persistence);

    let mut normalized_sidebar_keys: Vec<String> = sidebar_source_keys
        .iter()
        .filter(|key| {
            HostAliasRecordsEngine::remap_display_path_key(key, old_alias, new_alias).is_some()
        })
        .cloned()
        .collect();
    normalized_sidebar_keys.sort();
    normalized_sidebar_keys.dedup();

    let sidebar_expansion_completed = normalized_sidebar_keys.is_empty();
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
                    copied_digest: None,
                })
                .collect(),
        ),

        Err(_) => (false, Vec::new()),
    };

    HostAliasMigrationRecord {
        id: generate_uuid_v4_upper(),
        old_alias: old_alias.to_owned(),
        new_alias: new_alias.to_owned(),
        revision: 1,
        lifecycle: HostAliasMigrationLifecycle::Active,
        authorization_cleared: false,
        digest_salt: generate_digest_salt(),
        ssh_config,
        ssh_config_persisted: false,
        bookmark_targets,
        bookmarks_persisted: false,
        bookmarks_modified_disk: false,
        dictionary_source_keys: BTreeMap::new(),
        dictionary_plans,
        completed_dictionaries: BTreeSet::new(),
        dictionaries_modified_disk: false,
        sidebar_source_keys: normalized_sidebar_keys,
        sidebar_started: false,
        sidebar_expansion_completed,
        credentials_enumerated,
        credentials,
        credentials_modified: false,
        credentials_completed: false,
        has_conflict: false,
    }
}

/// 核心状态机：统一按 生命周期 / 授权检查 → SSH 配置预检 → 书签落盘 → 六类冻结字典落盘 → 持久化复核门禁 → 逐账户凭据核验迁移 → 进度清理 推进。
fn execute_migration_record(
    mut record: HostAliasMigrationRecord,
    bookmarks: &BookmarkEngine,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> HostAliasMigrationOutcome {
    // 前置守卫 1：已转入取消生命周期的记录绝不得继续推进。
    if record.lifecycle != HostAliasMigrationLifecycle::Active {
        return HostAliasMigrationOutcome::Conflict;
    }

    // 前置守卫 2：全量清空已撤销推进授权时，严禁继续迁移或删除源凭据，保持冲突态等待取消清理。
    if record.authorization_cleared {
        return persist_conflict_and_return(persistence, &mut record);
    }

    // 步骤 0：无论首次推进还是重试，只要涉及 `~/.ssh/config`，在改写任何书签或字典之前必须先核对配置基准。
    if record.ssh_config.is_some() {
        if !verify_ssh_config_baseline(&record) {
            return persist_conflict_and_return(persistence, &mut record);
        }

        if !record.ssh_config_persisted || record.has_conflict {
            match cas_update_active(persistence, &mut record, |current| {
                current.ssh_config_persisted = true;
                current.has_conflict = false;
            }) {
                Ok(()) => {}
                Err(outcome) => return outcome,
            }
        }
    }

    // 步骤 1：按冻结的书签身份与路径基准原子直落盘执行书签重定位（绝不入普通待写队列）。
    if !record.bookmarks_persisted {
        if record.bookmark_targets.is_empty() {
            if let Err(outcome) = cas_update_active(persistence, &mut record, |current| {
                current.bookmarks_persisted = true;
                current.has_conflict = false;
            }) {
                return outcome;
            }
        } else {
            match bookmarks.relocate_host_alias_targets(
                &record.old_alias,
                &record.new_alias,
                &record.bookmark_targets,
            ) {
                Ok((modified_or_at_dest, PersistenceDisposition::Persisted))
                | Ok((modified_or_at_dest, PersistenceDisposition::Unchanged)) => {
                    if let Err(outcome) = cas_update_active(persistence, &mut record, |current| {
                        current.bookmarks_persisted = true;
                        current.bookmarks_modified_disk |= modified_or_at_dest;
                        current.has_conflict = false;
                    }) {
                        return outcome;
                    }
                }

                Ok((_, PersistenceDisposition::QueuedPending)) => {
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
                    return pending_or_partial(&record);
                }
            }
        }
    }

    // 步骤 2：按冻结计划逐张原子校验并迁移六类强类型字典；历史旧记录缺少冻结值基准时拒绝盲目重映射。
    if let Some(early_outcome) = migrate_dictionaries_step(&mut record, persistence) {
        return early_outcome;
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

                _ => pending_or_partial(&record),
            };
        }

        // 步骤 4：按账户逐项执行带摘要承诺与非覆盖 / 条件删除的凭据迁移。
        if let Some(early_outcome) = migrate_credentials_step(&mut record, persistence, secrets) {
            return early_outcome;
        }

        if let Err(outcome) = cas_update_active(persistence, &mut record, |current| {
            current.credentials_completed = true;
            current.has_conflict = false;
        }) {
            return outcome;
        }
    }

    // 步骤 5：若尚有待由宿主 UI 层完成的侧边栏展开态步骤，先在同一推进流程内 CAS 落盘 `sidebar_started = true`，
    // 保留锚点待宿主改写 `defaults` 后调用 `complete_sidebar_migration` 收尾；若锁阻塞或并发取消则精确穿透失败 / 冲突状态。
    if record.needs_sidebar_completion() {
        if !record.sidebar_started
            && let Err(outcome) = cas_update_active(persistence, &mut record, |current| {
                current.sidebar_started = true;
                current.has_conflict = false;
            })
        {
            return outcome;
        }

        return HostAliasMigrationOutcome::Persisted;
    }

    let did_change = record.has_any_committed_change();

    match cas_remove_migration_record(
        persistence,
        &record.id,
        record.revision,
        HostAliasMigrationLifecycle::Active,
    ) {
        CasResult::Updated(_) => {
            if did_change {
                HostAliasMigrationOutcome::Persisted
            } else {
                HostAliasMigrationOutcome::Unchanged
            }
        }

        CasResult::PreconditionFailed => HostAliasMigrationOutcome::Conflict,

        CasResult::IoError(err) => {
            emit_progress_io_failure("remove_completed_progress", &err);
            pending_or_partial(&record)
        }
    }
}

/// 按冻结快照计划逐张执行六类强类型字典的整批前置校验与原子迁移。
fn migrate_dictionaries_step(
    record: &mut HostAliasMigrationRecord,
    persistence: &dyn PersistencePort,
) -> Option<HostAliasMigrationOutcome> {
    // 兼容历史旧记录：若存在未完成的旧版 `dictionary_source_keys` 但缺少冻结值计划，无法安全校验值基准，报冲突拦截。
    let has_unverified_legacy_dicts = record.dictionary_plans.is_empty()
        && record
            .dictionary_source_keys
            .keys()
            .any(|key| !record.completed_dictionaries.contains(key));

    if has_unverified_legacy_dicts {
        return Some(persist_conflict_and_return(persistence, record));
    }

    for plan_idx in 0..record.dictionary_plans.len() {
        if record.dictionary_plans[plan_idx].completed {
            continue;
        }

        let has_active_targets = record.dictionary_plans[plan_idx]
            .targets
            .iter()
            .any(|target| !target.destination_occupied_at_start);

        if !has_active_targets {
            let dict_key = record.dictionary_plans[plan_idx].dict_key.clone();

            if let Err(outcome) = cas_update_active(persistence, record, |current| {
                current.dictionary_plans[plan_idx].completed = true;
                current.completed_dictionaries.insert(dict_key);
                current.has_conflict = false;
            }) {
                return Some(outcome);
            }

            continue;
        }

        // 在实际写盘前先落盘 `started = true`，用于区分 “上次已落盘但进度未更新” 与 “尚未执行却被外部改写”。
        if !record.dictionary_plans[plan_idx].started
            && let Err(outcome) = cas_update_active(persistence, record, |current| {
                current.dictionary_plans[plan_idx].started = true;
                current.has_conflict = false;
            })
        {
            return Some(outcome);
        }

        let plan_snapshot = record.dictionary_plans[plan_idx].clone();
        let dict_key = plan_snapshot.dict_key.clone();

        match apply_frozen_dictionary_plan(&plan_snapshot, persistence) {
            FrozenDictionaryExecution::Persisted | FrozenDictionaryExecution::AlreadyMigrated => {
                if let Err(outcome) = cas_update_active(persistence, record, |current| {
                    current.dictionary_plans[plan_idx].completed = true;
                    current.completed_dictionaries.insert(dict_key);
                    current.dictionaries_modified_disk = true;
                    current.has_conflict = false;
                }) {
                    return Some(outcome);
                }
            }

            FrozenDictionaryExecution::Conflict => {
                return Some(persist_conflict_and_return(persistence, record));
            }

            FrozenDictionaryExecution::TransientFailure => {
                return Some(pending_or_partial(record));
            }
        }
    }

    None
}

/// 单张冻结字典计划的执行结果分类。
enum FrozenDictionaryExecution {
    /// 已整批核对通过并完成磁盘持久化。
    Persisted,

    /// 计划曾标记 `started = true`，且全部活跃条目均已处于目标位置并与基准值一致（幂等收敛）。
    AlreadyMigrated,

    /// 任一活跃条目的源值已变化、源键缺失或原本空闲的目标键已被占用，整批拒绝未写盘。
    Conflict,

    /// 目录锁阻塞、分桶受保护或磁盘写入失败。
    TransientFailure,
}

/// 锁内整批校验并迁移强类型字典的通用实现：
/// 所有活跃目标必须同时处于待迁移态（源值匹配且目标空）才整批写入，或当 `started == true` 且全部已处于目标态时幂等收敛；
/// 任何其他偏离一律整批拒绝并返回 `Conflict`，发起后新增的无关旧别名键原封不动保留。
fn evaluate_and_mutate_map<V, F>(
    mut current: HashMap<String, V>,
    plan: &FrozenDictionaryPlan,
    matches_expected: F,
    mut to_value: impl FnMut(&FrozenDictionaryValue) -> Option<V>,
) -> (Option<HashMap<String, V>>, bool, bool)
where
    F: Fn(&V, &FrozenDictionaryValue) -> bool,
{
    let active_targets: Vec<&FrozenDictionaryTarget> = plan
        .targets
        .iter()
        .filter(|target| !target.destination_occupied_at_start)
        .collect();

    if active_targets.is_empty() {
        return (None, false, false);
    }

    let mut all_ready_to_migrate = true;
    let mut all_already_migrated = plan.started;

    for target in &active_targets {
        let src = current.get(&target.source_key);
        let dst = current.get(&target.destination_key);

        let is_ready =
            src.is_some_and(|v| matches_expected(v, &target.expected_value)) && dst.is_none();
        let is_done =
            src.is_none() && dst.is_some_and(|v| matches_expected(v, &target.expected_value));

        all_ready_to_migrate &= is_ready;
        all_already_migrated &= is_done;
    }

    if all_ready_to_migrate {
        for target in &active_targets {
            current.remove(&target.source_key);

            let Some(expected_val) = to_value(&target.expected_value) else {
                return (None, false, true);
            };

            current.insert(target.destination_key.clone(), expected_val);
        }

        return (Some(current), false, false);
    }

    if all_already_migrated {
        return (None, true, false);
    }

    (None, false, true)
}

/// 按字典键类型分发执行单张冻结字典计划的原子锁内校验与重映射。
fn apply_frozen_dictionary_plan(
    plan: &FrozenDictionaryPlan,
    persistence: &dyn PersistencePort,
) -> FrozenDictionaryExecution {
    let mut already_migrated = false;

    let status = match plan.dict_key.as_str() {
        HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY => persistence
            .update_nested_string_dictionary_with_status(&plan.dict_key, false, &mut |records| {
                let (next, done, _conflict) = evaluate_and_mutate_map(
                    records,
                    plan,
                    |actual, expected| match expected {
                        FrozenDictionaryValue::NestedString(exp) => {
                            actual.len() == exp.len()
                                && exp.iter().all(|(k, v)| actual.get(k) == Some(v))
                        }
                        _ => false,
                    },
                    |expected| match expected {
                        FrozenDictionaryValue::NestedString(exp) => Some(
                            exp.iter()
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect::<HashMap<String, String>>(),
                        ),
                        _ => None,
                    },
                );
                already_migrated = done;
                next
            }),

        HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY | PullRequestServices::KEY => persistence
            .update_string_dictionary_with_status(&plan.dict_key, false, &mut |records| {
                let (next, done, _conflict) = evaluate_and_mutate_map(
                    records,
                    plan,
                    |actual, expected| match expected {
                        FrozenDictionaryValue::String(exp) => actual == exp,
                        _ => false,
                    },
                    |expected| match expected {
                        FrozenDictionaryValue::String(exp) => Some(exp.clone()),
                        _ => None,
                    },
                );
                already_migrated = done;
                next
            }),

        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY => persistence
            .update_integer_dictionary_with_status(&plan.dict_key, false, &mut |records| {
                let (next, done, _conflict) = evaluate_and_mutate_map(
                    records,
                    plan,
                    |actual, expected| match expected {
                        FrozenDictionaryValue::Integer(exp) => actual == exp,
                        _ => false,
                    },
                    |expected| match expected {
                        FrozenDictionaryValue::Integer(exp) => Some(*exp),
                        _ => None,
                    },
                );
                already_migrated = done;
                next
            }),

        RemoteFetchTimesEngine::KEY => persistence.update_nested_double_dictionary_with_status(
            &plan.dict_key,
            false,
            &mut |records| {
                let (next, done, _conflict) = evaluate_and_mutate_map(
                    records,
                    plan,
                    |actual, expected| match expected {
                        FrozenDictionaryValue::NestedDouble(exp) => {
                            actual.len() == exp.len()
                                && exp.iter().all(|(k, v)| {
                                    actual.get(k).is_some_and(|av| av.to_bits() == v.to_bits())
                                })
                        }
                        _ => false,
                    },
                    |expected| match expected {
                        FrozenDictionaryValue::NestedDouble(exp) => Some(
                            exp.iter()
                                .map(|(k, v)| (k.clone(), *v))
                                .collect::<HashMap<String, f64>>(),
                        ),
                        _ => None,
                    },
                );
                already_migrated = done;
                next
            },
        ),

        BranchArchivingEngine::LAST_CHECK_KEY => persistence.update_double_dictionary_with_status(
            &plan.dict_key,
            false,
            &mut |records| {
                let (next, done, _conflict) = evaluate_and_mutate_map(
                    records,
                    plan,
                    |actual, expected| match expected {
                        FrozenDictionaryValue::Double(exp) => actual.to_bits() == exp.to_bits(),
                        _ => false,
                    },
                    |expected| match expected {
                        FrozenDictionaryValue::Double(exp) => Some(*exp),
                        _ => None,
                    },
                );
                already_migrated = done;
                next
            },
        ),

        _ => return FrozenDictionaryExecution::Conflict,
    };

    match status {
        DictionaryUpdateStatus::Persisted => FrozenDictionaryExecution::Persisted,

        DictionaryUpdateStatus::Unchanged => {
            if already_migrated {
                FrozenDictionaryExecution::AlreadyMigrated
            } else {
                // 仅在活跃目标非空时进入本函数：`Unchanged` 且非 `already_migrated` 说明整张字典已缺失或任一基准已漂移。
                FrozenDictionaryExecution::Conflict
            }
        }

        DictionaryUpdateStatus::QueuedPending | DictionaryUpdateStatus::Protected => {
            FrozenDictionaryExecution::TransientFailure
        }
    }
}

/// 捕获六类强类型字典中发起时刻属于 `old_alias` 的冻结目标、值基准与目标占用标记。
fn snapshot_dictionary_plans(
    old_alias: &str,
    new_alias: &str,
    persistence: &dyn PersistencePort,
) -> Vec<FrozenDictionaryPlan> {
    let mut plans = Vec::new();

    for dict_key in DICTIONARY_KEYS {
        let targets = match dict_key {
            HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY => persistence
                .nested_string_dictionary(dict_key)
                .map(|map| {
                    collect_frozen_targets(&map, old_alias, new_alias, |v| {
                        FrozenDictionaryValue::NestedString(
                            v.iter().map(|(k, val)| (k.clone(), val.clone())).collect(),
                        )
                    })
                })
                .unwrap_or_default(),

            HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY | PullRequestServices::KEY => {
                persistence
                    .string_dictionary(dict_key)
                    .map(|map| {
                        collect_frozen_targets(&map, old_alias, new_alias, |v| {
                            FrozenDictionaryValue::String(v.clone())
                        })
                    })
                    .unwrap_or_default()
            }

            HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY => persistence
                .integer_dictionary(dict_key)
                .map(|map| {
                    collect_frozen_targets(&map, old_alias, new_alias, |v| {
                        FrozenDictionaryValue::Integer(*v)
                    })
                })
                .unwrap_or_default(),

            RemoteFetchTimesEngine::KEY => persistence
                .nested_double_dictionary(dict_key)
                .map(|map| {
                    collect_frozen_targets(&map, old_alias, new_alias, |v| {
                        FrozenDictionaryValue::NestedDouble(
                            v.iter().map(|(k, val)| (k.clone(), *val)).collect(),
                        )
                    })
                })
                .unwrap_or_default(),

            BranchArchivingEngine::LAST_CHECK_KEY => persistence
                .double_dictionary(dict_key)
                .map(|map| {
                    collect_frozen_targets(&map, old_alias, new_alias, |v| {
                        FrozenDictionaryValue::Double(*v)
                    })
                })
                .unwrap_or_default(),

            _ => Vec::new(),
        };

        if !targets.is_empty() {
            plans.push(FrozenDictionaryPlan {
                dict_key: dict_key.to_owned(),
                targets,
                started: false,
                completed: false,
            });
        }
    }

    plans
}

/// 从单张字典中筛选归属 `old_alias` 的条目，生成按 `source_key` 排序的冻结目标列表。
fn collect_frozen_targets<V>(
    map: &HashMap<String, V>,
    old_alias: &str,
    new_alias: &str,
    encode: impl Fn(&V) -> FrozenDictionaryValue,
) -> Vec<FrozenDictionaryTarget> {
    let mut targets: Vec<FrozenDictionaryTarget> = map
        .iter()
        .filter_map(|(source_key, value)| {
            let destination_key =
                HostAliasRecordsEngine::remap_display_path_key(source_key, old_alias, new_alias)?;
            let destination_occupied_at_start = map.contains_key(&destination_key);

            Some(FrozenDictionaryTarget {
                source_key: source_key.clone(),
                destination_key,
                expected_value: encode(value),
                destination_occupied_at_start,
            })
        })
        .collect();

    targets.sort_by(|a, b| a.source_key.cmp(&b.source_key));
    targets
}

/// 执行逐账户凭据迁移步骤；首次执行与崩溃 / 失败后重试严格共用同一套基线承诺、目标非覆盖写入与两端核验逻辑。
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

    if record.digest_salt.is_empty() {
        let salt = generate_digest_salt();

        if let Err(outcome) = cas_update_active(persistence, record, |current| {
            current.digest_salt = salt;
        }) {
            return Some(outcome);
        }
    }

    if !record.credentials_enumerated {
        match secrets.list_accounts(&old_service) {
            Ok(accounts) => {
                let entries: Vec<CredentialMigrationEntry> = accounts
                    .into_iter()
                    .map(|account| CredentialMigrationEntry {
                        account,
                        status: CredentialMigrationStatus::Pending,
                        copied_digest: None,
                    })
                    .collect();

                if let Err(outcome) = cas_update_active(persistence, record, |current| {
                    current.credentials = entries;
                    current.credentials_enumerated = true;
                    current.has_conflict = false;
                }) {
                    return Some(outcome);
                }
            }

            Err(err) => {
                emit_secret_migration_failure("list_accounts", err, record);
                return Some(pending_or_partial(record));
            }
        }
    }

    for idx in 0..record.credentials.len() {
        if let Some(early_outcome) = migrate_single_credential(
            record,
            idx,
            &old_service,
            &new_service,
            persistence,
            secrets,
        ) {
            return Some(early_outcome);
        }
    }

    None
}

/// 单个凭据账户的完整状态推进：先处理 `Pending` 到 `CopiedToDestination`，随后统一进入共享的两端核验与条件删源流程。
fn migrate_single_credential(
    record: &mut HostAliasMigrationRecord,
    idx: usize,
    old_service: &str,
    new_service: &str,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> Option<HostAliasMigrationOutcome> {
    let account = record.credentials[idx].account.clone();
    let status = record.credentials[idx].status;

    if matches!(
        status,
        CredentialMigrationStatus::Completed
            | CredentialMigrationStatus::DestinationAbsent
            | CredentialMigrationStatus::SkippedDestinationOccupied
    ) {
        return None;
    }

    if status == CredentialMigrationStatus::Pending {
        secrets.invalidate_cached_password(old_service, &account);
        secrets.invalidate_cached_password(new_service, &account);

        let new_val = match secrets.read_password(new_service, &account) {
            Ok(value) => value,

            Err(err) => {
                emit_secret_migration_failure("read_destination", err, record);
                return Some(pending_or_partial(record));
            }
        };

        let old_val = match secrets.read_password(old_service, &account) {
            Ok(value) => value,

            Err(err) => {
                emit_secret_migration_failure("read_source", err, record);
                return Some(pending_or_partial(record));
            }
        };

        let Some(secret_value) = old_val else {
            if let Err(outcome) = cas_update_active(persistence, record, |current| {
                current.credentials[idx].status = CredentialMigrationStatus::DestinationAbsent;
                current.has_conflict = false;
            }) {
                return Some(outcome);
            }

            return None;
        };

        // 目标服务已预存凭据：严禁覆盖目标，严禁删除源凭据，持久化冲突态待核对。
        if new_val.is_some() {
            return Some(persist_conflict_and_return(persistence, record));
        }

        let digest = compute_secret_digest(&record.digest_salt, &secret_value);

        // 写入目标凭据前先 CAS 落盘 `CopyStarted` 与加盐摘要（零明文落盘）。
        if let Err(outcome) = cas_update_active(persistence, record, |current| {
            current.credentials[idx].status = CredentialMigrationStatus::CopyStarted;
            current.credentials[idx].copied_digest = Some(digest.clone());
            current.has_conflict = false;
        }) {
            return Some(outcome);
        }

        match copy_secret_to_destination(
            record,
            idx,
            &account,
            &secret_value,
            &digest,
            old_service,
            new_service,
            persistence,
            secrets,
        ) {
            Ok(()) => {}
            Err(early_outcome) => return Some(early_outcome),
        }
    }

    // 无论是首次复制完成还是崩溃 / 失败后恢复，统一重新失效缓存、重读两端并核验摘要后再执行条件删源。
    verify_and_remove_source_credential(
        record,
        idx,
        &account,
        old_service,
        new_service,
        persistence,
        secrets,
    )
}

/// 将源凭据非覆盖写入目标服务，并 CAS 推进至 `CopiedToDestination`；
/// 若写入后 CAS 发现记录已被并发取消，立即核对源完好并条件回滚刚刚写入的孤儿目标副本。
#[allow(clippy::too_many_arguments)]
fn copy_secret_to_destination(
    record: &mut HostAliasMigrationRecord,
    idx: usize,
    account: &str,
    secret_value: &str,
    expected_digest: &str,
    old_service: &str,
    new_service: &str,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> Result<(), HostAliasMigrationOutcome> {
    let inserted_now = match secrets.set_password_if_absent(secret_value, new_service, account) {
        Ok(true) => true,

        Ok(false) => {
            // 并发写入抢占了目标服务：本迁移并未写入目标，必须回退 `CopyStarted` 与 `copied_digest`，
            // 防止后续 `cancel()` 误删对方独立写入的凭据或 `retry()` 误判为已复制而删源。
            match cas_update_migration_record(
                persistence,
                &record.id,
                record.revision,
                HostAliasMigrationLifecycle::Active,
                |current| {
                    if let Some(entry) = current.credentials.get_mut(idx) {
                        entry.status = CredentialMigrationStatus::Pending;
                        entry.copied_digest = None;
                    }

                    current.has_conflict = true;
                },
            ) {
                CasResult::Updated(updated) => {
                    *record = updated;
                }

                CasResult::PreconditionFailed => {
                    let _ = update_record_in_any_lifecycle(persistence, &record.id, |current| {
                        if let Some(entry) = current.credentials.get_mut(idx)
                            && entry.status == CredentialMigrationStatus::CopyStarted
                        {
                            entry.status = CredentialMigrationStatus::Pending;
                            entry.copied_digest = None;
                        }

                        current.has_conflict = true;
                    });
                }

                CasResult::IoError(err) => {
                    emit_progress_io_failure("revert_copy_started_on_conflict", &err);
                }
            }

            return Err(HostAliasMigrationOutcome::Conflict);
        }

        Err(err) => {
            emit_secret_migration_failure("set_destination", err, record);
            return Err(HostAliasMigrationOutcome::PartiallyCompleted);
        }
    };

    match cas_update_migration_record(
        persistence,
        &record.id,
        record.revision,
        HostAliasMigrationLifecycle::Active,
        |current| {
            current.credentials[idx].status = CredentialMigrationStatus::CopiedToDestination;
            current.credentials_modified = true;
            current.has_conflict = false;
        },
    ) {
        CasResult::Updated(updated) => {
            *record = updated;
            Ok(())
        }

        CasResult::IoError(err) => {
            emit_progress_io_failure("save_copied_to_destination", &err);
            Err(HostAliasMigrationOutcome::PartiallyCompleted)
        }

        CasResult::PreconditionFailed => {
            // 记录在写入目标期间已被并发取消或改写：绝不重新插入活跃记录、绝不删源；若本次刚新插入了目标副本，立即条件回滚。
            if inserted_now {
                return Err(rollback_orphan_destination_copy(
                    record,
                    account,
                    secret_value,
                    expected_digest,
                    old_service,
                    new_service,
                    persistence,
                    secrets,
                ));
            }

            Err(HostAliasMigrationOutcome::Conflict)
        }
    }
}

/// 在并发取消打断 `CopyStarted -> CopiedToDestination` CAS 时，安全回滚刚刚写入的孤儿目标副本；
/// 若回滚删除或重读失败，落盘一条 `Cancelling` 清理恢复锚点，绝不静默遗留目标孤儿副本。
#[allow(clippy::too_many_arguments)]
fn rollback_orphan_destination_copy(
    record: &HostAliasMigrationRecord,
    account: &str,
    secret_value: &str,
    expected_digest: &str,
    old_service: &str,
    new_service: &str,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> HostAliasMigrationOutcome {
    secrets.invalidate_cached_password(old_service, account);
    secrets.invalidate_cached_password(new_service, account);

    let new_val = match secrets.read_password(new_service, account) {
        Ok(value) => value,

        Err(err) => {
            emit_secret_migration_failure("rollback_read_destination", err, record);
            let _ = persist_orphan_cancel_anchor(persistence, record, account, expected_digest);
            return HostAliasMigrationOutcome::PartiallyCompleted;
        }
    };

    // 并发取消若已经清除了目标副本，无需再回滚。
    if new_val.as_deref() != Some(secret_value) {
        return HostAliasMigrationOutcome::Conflict;
    }

    let old_val = match secrets.read_password(old_service, account) {
        Ok(value) => value,

        Err(err) => {
            emit_secret_migration_failure("rollback_read_source", err, record);
            let _ = persist_orphan_cancel_anchor(persistence, record, account, expected_digest);
            return HostAliasMigrationOutcome::PartiallyCompleted;
        }
    };

    // 与 `cancel()` 语义对齐：只要源服务仍存在任意有效凭据（不会删成零份），即清理本次刚插入的孤儿副本。
    if old_val.is_none() {
        return HostAliasMigrationOutcome::Conflict;
    }

    match secrets.remove_password_if_matching(secret_value, new_service, account) {
        Ok(_) => HostAliasMigrationOutcome::Conflict,

        Err(err) => {
            secrets.invalidate_cached_password(new_service, account);
            emit_secret_migration_failure("rollback_remove_destination", err, record);
            let _ = persist_orphan_cancel_anchor(persistence, record, account, expected_digest);
            HostAliasMigrationOutcome::PartiallyCompleted
        }
    }
}

/// 首次复制与恢复重试共用的两端核验与条件删源逻辑：
/// 严格区分目标缺失、目标被替换、源已轮换、源已删且目标完整、以及历史无摘要记录。
fn verify_and_remove_source_credential(
    record: &mut HostAliasMigrationRecord,
    idx: usize,
    account: &str,
    old_service: &str,
    new_service: &str,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> Option<HostAliasMigrationOutcome> {
    secrets.invalidate_cached_password(old_service, account);
    secrets.invalidate_cached_password(new_service, account);

    let old_val = match secrets.read_password(old_service, account) {
        Ok(value) => value,

        Err(err) => {
            emit_secret_migration_failure("verify_read_source", err, record);
            return Some(pending_or_partial(record));
        }
    };

    let new_val = match secrets.read_password(new_service, account) {
        Ok(value) => value,

        Err(err) => {
            emit_secret_migration_failure("verify_read_destination", err, record);
            return Some(pending_or_partial(record));
        }
    };

    let status = record.credentials[idx].status;
    let copied_digest = record.credentials[idx].copied_digest.clone();

    // 兼容历史无 `copied_digest` 旧记录：仅当两端均存在且明文完全相等时允许条件删源，否则报冲突保留现状。
    let Some(expected_digest) = copied_digest else {
        if let (Some(src), Some(dst)) = (old_val.as_deref(), new_val.as_deref())
            && src == dst
        {
            return execute_conditional_source_removal(
                record,
                idx,
                account,
                dst,
                old_service,
                persistence,
                secrets,
            );
        }

        return Some(persist_credential_conflict_and_return(
            persistence,
            record,
            idx,
        ));
    };

    // 情况 1：目标缺失。
    let Some(dest_secret) = new_val else {
        // 仅当停在 `CopyStarted` 且源凭据仍完好匹配摘要（上次写目标前中断）时，允许补做非覆盖写入后再重新核验。
        if status == CredentialMigrationStatus::CopyStarted
            && let Some(src_secret) = old_val.as_deref()
            && compute_secret_digest(&record.digest_salt, src_secret) == expected_digest
        {
            if let Err(early_outcome) = copy_secret_to_destination(
                record,
                idx,
                account,
                src_secret,
                &expected_digest,
                old_service,
                new_service,
                persistence,
                secrets,
            ) {
                return Some(early_outcome);
            }

            return verify_and_remove_source_credential(
                record,
                idx,
                account,
                old_service,
                new_service,
                persistence,
                secrets,
            );
        }

        // 其余任何目标缺失态（含 `CopiedToDestination` 后目标被外部删掉，或两端均缺失）：严禁报完成，保留进度并报冲突。
        return Some(persist_credential_conflict_and_return(
            persistence,
            record,
            idx,
        ));
    };

    // 情况 2：目标已被外部替换为其他凭据。
    if compute_secret_digest(&record.digest_salt, &dest_secret) != expected_digest {
        return Some(persist_credential_conflict_and_return(
            persistence,
            record,
            idx,
        ));
    }

    // 情况 3：目标完好匹配发起复制时的摘要。
    let Some(src_secret) = old_val else {
        // 源凭据已删除且目标完整匹配：可安全收敛为 `Completed`。
        if let Err(outcome) = cas_update_active(persistence, record, |current| {
            current.credentials[idx].status = CredentialMigrationStatus::Completed;
            current.credentials_modified = true;
            current.has_conflict = false;
        }) {
            return Some(outcome);
        }

        return None;
    };

    // 源凭据在迁移期间已轮换为新值（或删除后重建为新值）：严禁删源，保留两端并报冲突。
    if compute_secret_digest(&record.digest_salt, &src_secret) != expected_digest {
        return Some(persist_credential_conflict_and_return(
            persistence,
            record,
            idx,
        ));
    }

    // 两端均存在且同时匹配 `expected_digest`：执行受 `RemovingSource` 保护的条件删源。
    execute_conditional_source_removal(
        record,
        idx,
        account,
        &dest_secret,
        old_service,
        persistence,
        secrets,
    )
}

/// 先获取 `.host-alias-credentials.lock` 并在当前线程登记活跃删源标识，
/// 再 CAS 置为 `RemovingSource`（阻断并发取消误删目标），执行条件删源并收敛至 `Completed`。
fn execute_conditional_source_removal(
    record: &mut HostAliasMigrationRecord,
    idx: usize,
    account: &str,
    expected_secret: &str,
    old_service: &str,
    persistence: &dyn PersistencePort,
    secrets: &dyn SecretStorePort,
) -> Option<HostAliasMigrationOutcome> {
    let locked = with_credentials_lock(persistence, || {
        let _active_guard = ActiveSourceRemovalGuard::enter(&record.id);

        if record.credentials[idx].status != CredentialMigrationStatus::RemovingSource
            && let Err(outcome) = cas_update_active(persistence, record, |current| {
                current.credentials[idx].status = CredentialMigrationStatus::RemovingSource;
                current.credentials_modified = true;
                current.has_conflict = false;
            })
        {
            return Some(outcome);
        }

        match secrets.remove_password_if_matching(expected_secret, old_service, account) {
            Ok(true) => finalize_removed_source_credential(record, idx, persistence),

            Ok(false) => {
                // 在核对至删除之间的极窄窗口内，源凭据已被删除或被并发更新为新值。
                secrets.invalidate_cached_password(old_service, account);

                match secrets.read_password(old_service, account) {
                    Ok(None) => finalize_removed_source_credential(record, idx, persistence),

                    Ok(Some(_)) => {
                        // 源已变为新值：安全回退 `RemovingSource` 并保留新值，返回 `Conflict`。
                        let _ = revert_removing_source_status(record, idx, true, persistence);
                        Some(HostAliasMigrationOutcome::Conflict)
                    }

                    Err(err) => {
                        emit_secret_migration_failure(
                            "recheck_source_after_conditional_remove",
                            err,
                            record,
                        );
                        let _ = revert_removing_source_status(record, idx, false, persistence);
                        Some(HostAliasMigrationOutcome::PartiallyCompleted)
                    }
                }
            }

            Err(err) => {
                secrets.invalidate_cached_password(old_service, account);
                emit_secret_migration_failure("remove_source", err, record);
                let _ = revert_removing_source_status(record, idx, false, persistence);
                Some(HostAliasMigrationOutcome::PartiallyCompleted)
            }
        }
    });

    match locked {
        Ok(outcome) => outcome,

        Err(err) => {
            emit_progress_io_failure("lock_credentials_for_source_removal", &err);
            Some(pending_or_partial(record))
        }
    }
}

/// 源凭据确认删除后将子状态推进至 `Completed`；
/// 若期间另一实例把记录切为 `Cancelling`，仍将该项记为 `Completed`（保护目标唯一副本）并返回 `Conflict`。
fn finalize_removed_source_credential(
    record: &mut HostAliasMigrationRecord,
    idx: usize,
    persistence: &dyn PersistencePort,
) -> Option<HostAliasMigrationOutcome> {
    match cas_update_migration_record(
        persistence,
        &record.id,
        record.revision,
        HostAliasMigrationLifecycle::Active,
        |current| {
            current.credentials[idx].status = CredentialMigrationStatus::Completed;
            current.credentials_modified = true;
            current.has_conflict = false;
        },
    ) {
        CasResult::Updated(updated) => {
            *record = updated;
            None
        }

        CasResult::IoError(err) => {
            emit_progress_io_failure("save_credential_completed", &err);
            Some(HostAliasMigrationOutcome::PartiallyCompleted)
        }

        CasResult::PreconditionFailed => {
            // 若记录已切为 `Cancelling`，将其中的 `RemovingSource` 推进为 `Completed` 以便下次取消不再阻塞且保留目标。
            let _ = update_record_in_any_lifecycle(persistence, &record.id, |current| {
                if let Some(entry) = current.credentials.get_mut(idx)
                    && entry.status == CredentialMigrationStatus::RemovingSource
                {
                    entry.status = CredentialMigrationStatus::Completed;
                }
            });

            Some(HostAliasMigrationOutcome::Conflict)
        }
    }
}

/// 源凭据删除失败或遇并发轮换时，将 `RemovingSource` 回退为 `CopiedToDestination`（兼容已切 `Cancelling` 的场景）。
fn revert_removing_source_status(
    record: &mut HostAliasMigrationRecord,
    idx: usize,
    mark_conflict: bool,
    persistence: &dyn PersistencePort,
) -> io::Result<()> {
    if let Ok(Some(updated)) = update_record_in_any_lifecycle(persistence, &record.id, |current| {
        if let Some(entry) = current.credentials.get_mut(idx)
            && entry.status == CredentialMigrationStatus::RemovingSource
        {
            entry.status = CredentialMigrationStatus::CopiedToDestination;
        }

        if mark_conflict {
            current.has_conflict = true;
        }
    }) {
        *record = updated;
    }

    Ok(())
}

/// 活跃记录 CAS 更新包装：将 `PreconditionFailed` 映射为 `Conflict`，将 `IoError` 映射为 `pending_or_partial`。
fn cas_update_active(
    persistence: &dyn PersistencePort,
    record: &mut HostAliasMigrationRecord,
    mutate: impl FnOnce(&mut HostAliasMigrationRecord),
) -> Result<(), HostAliasMigrationOutcome> {
    match cas_update_migration_record(
        persistence,
        &record.id,
        record.revision,
        HostAliasMigrationLifecycle::Active,
        mutate,
    ) {
        CasResult::Updated(updated) => {
            *record = updated;
            Ok(())
        }

        CasResult::PreconditionFailed => Err(HostAliasMigrationOutcome::Conflict),

        CasResult::IoError(err) => {
            emit_progress_io_failure("cas_update_active", &err);
            Err(pending_or_partial(record))
        }
    }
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

/// 凭据核验命中冲突时，若对应子项停留在 `RemovingSource`，在同一 CAS 内将其回退为 `CopiedToDestination` 并置 `has_conflict = true`。
fn persist_credential_conflict_and_return(
    persistence: &dyn PersistencePort,
    record: &mut HostAliasMigrationRecord,
    idx: usize,
) -> HostAliasMigrationOutcome {
    let needs_revert = record
        .credentials
        .get(idx)
        .is_some_and(|entry| entry.status == CredentialMigrationStatus::RemovingSource);

    if !needs_revert {
        return persist_conflict_and_return(persistence, record);
    }

    if let CasResult::Updated(updated) = cas_update_migration_record(
        persistence,
        &record.id,
        record.revision,
        HostAliasMigrationLifecycle::Active,
        |current| {
            if let Some(entry) = current.credentials.get_mut(idx)
                && entry.status == CredentialMigrationStatus::RemovingSource
            {
                entry.status = CredentialMigrationStatus::CopiedToDestination;
            }

            current.has_conflict = true;
        },
    ) {
        *record = updated;
    }

    HostAliasMigrationOutcome::Conflict
}

/// 通过 CAS 将活跃锚点标记为冲突态并返回 `HostAliasMigrationOutcome::Conflict`（绝不重新插入已取消记录）。
fn persist_conflict_and_return(
    persistence: &dyn PersistencePort,
    record: &mut HostAliasMigrationRecord,
) -> HostAliasMigrationOutcome {
    if !record.has_conflict
        && let CasResult::Updated(updated) = cas_update_migration_record(
            persistence,
            &record.id,
            record.revision,
            HostAliasMigrationLifecycle::Active,
            |current| {
                current.has_conflict = true;
            },
        )
    {
        *record = updated;
    }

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

/// 当进度锁阻塞或锚点写盘失败时，尝试无锁读取锚点以推断是否已有介质落盘（无法读取时保守返回 `true`）。
fn best_effort_partially_completed(persistence: &dyn PersistencePort, migration_id: &str) -> bool {
    load_migration_records(persistence)
        .ok()
        .and_then(|list| list.into_iter().find(|item| item.id == migration_id))
        .is_none_or(|record| record.has_any_committed_change())
}

/// 全量清空协同处置 `host-alias-migrations.json` 的磁盘执行结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostAliasMigrationsClearOutcome {
    /// 磁盘原本不存在进度锚点文件。
    NotFound,

    /// 已确切核实无半途未收敛凭据记录，并已物理删除进度锚点文件。
    Removed,

    /// 存在半途未收敛凭据记录，已清空失效的书签 / 字典 / SSH / 侧边栏字段、撤销推进授权并原子写回磁盘。
    PreservedModified,

    /// 磁盘锚点文件已仅包含规范化的半途凭据冲突清理记录，无需改动磁盘。
    PreservedUnchanged,

    /// 锁阻塞、不可读、快照不稳定、JSON 损坏、字段非法或写删失败；已保护原文件绝不删除。
    Failed,
}

/// 在全量清空（`clear_all_outcome` 与授权重试 `retry_pending_clears(false)`）期间，
/// 于 `.host-alias-migrations.lock` 排他锁内对 `host-alias-migrations.json` 执行四态核查与协同处置：
/// 必须保留的半途凭据记录在擦除隐私与已失效字段的同时，强制设置 `authorization_cleared = true` 与 `has_conflict = true`。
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
                            | CredentialMigrationStatus::RemovingSource
                    ) || (record.lifecycle == HostAliasMigrationLifecycle::Cancelling
                        && entry.status == CredentialMigrationStatus::Completed)
                })
                .cloned()
                .collect();

            if in_flight_credentials.is_empty() {
                continue;
            }

            // 存在半途未收敛的凭据迁移时，剥离已随全量清空失效的书签 / 字典 / SSH / 侧边栏字段，
            // 并显式撤销推进授权（`authorization_cleared = true`）且保持冲突标记（`has_conflict = true`）。
            let mut normalized = HostAliasMigrationRecord {
                id: record.id.clone(),
                old_alias: record.old_alias.clone(),
                new_alias: record.new_alias.clone(),
                revision: record.revision,
                lifecycle: record.lifecycle,
                authorization_cleared: true,
                digest_salt: record.digest_salt.clone(),
                ssh_config: None,
                ssh_config_persisted: false,
                bookmark_targets: Vec::new(),
                bookmarks_persisted: true,
                bookmarks_modified_disk: false,
                dictionary_source_keys: BTreeMap::new(),
                dictionary_plans: Vec::new(),
                completed_dictionaries: all_dicts.clone(),
                dictionaries_modified_disk: false,
                sidebar_source_keys: Vec::new(),
                sidebar_started: false,
                sidebar_expansion_completed: true,
                credentials_enumerated: true,
                credentials: in_flight_credentials,
                credentials_modified: true,
                credentials_completed: false,
                has_conflict: true,
            };

            if &normalized != record {
                normalized.revision = record.revision.saturating_add(1);
            }

            preserved.push(normalized);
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

// MARK: - 持久化进度锚点存储（独立锁文件 + CAS 版本原语 + 纯内存兜底）

/// 进程内按目录隔离的迁移锁表（与 `FilePersistence` 的 `.storage.lock` 完全解耦）。
fn migration_dir_locks() -> &'static Mutex<HashMap<PathBuf, Weak<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 进程内按目录隔离的凭据删源与取消共享锁表（锁序固定：外层本锁，内层 `migration_dir_locks`）。
fn credential_dir_locks() -> &'static Mutex<HashMap<PathBuf, Weak<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

thread_local! {
    /// 当前线程正在执行 `RemovingSource` 删源关键区的迁移记录标识集合，
    /// 用于在同线程同步钩子重入 `cancel()` 时识别在途删源并避免重入锁自死锁。
    static ACTIVE_SOURCE_REMOVAL_MIGRATIONS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// 维护当前线程活跃删源集合的 RAII 守卫，确保正常返回与异常退出均能移出标识。
struct ActiveSourceRemovalGuard(String);

impl ActiveSourceRemovalGuard {
    /// 登记当前线程进入指定迁移记录的删源关键区。
    fn enter(migration_id: &str) -> Self {
        let id = migration_id.to_owned();

        ACTIVE_SOURCE_REMOVAL_MIGRATIONS.with(|active| {
            active.borrow_mut().insert(id.clone());
        });

        Self(id)
    }
}

impl Drop for ActiveSourceRemovalGuard {
    fn drop(&mut self) {
        ACTIVE_SOURCE_REMOVAL_MIGRATIONS.with(|active| {
            active.borrow_mut().remove(&self.0);
        });
    }
}

/// 判断当前线程是否正处于指定迁移记录的 `RemovingSource` 删源关键区内。
fn is_current_thread_removing_source(migration_id: &str) -> bool {
    ACTIVE_SOURCE_REMOVAL_MIGRATIONS.with(|active| active.borrow().contains(migration_id))
}

/// 在独立的 `.host-alias-credentials.lock` 外层排他锁保护下执行凭据删源或取消清理；
/// 锁序固定为外层 `.host-alias-credentials.lock`，内层 `.host-alias-migrations.lock`。
fn with_credentials_lock<T>(
    persistence: &dyn PersistencePort,
    action: impl FnOnce() -> T,
) -> io::Result<T> {
    let support_dir = persistence.application_support_directory();
    let uses_file_storage = persistence.uses_file_storage();

    if uses_file_storage {
        fs::create_dir_all(&support_dir)?;
    }

    let canonical = if uses_file_storage {
        fs::canonicalize(&support_dir).unwrap_or_else(|_| support_dir.clone())
    } else {
        support_dir.clone()
    };

    let dir_mutex = {
        let mut table = credential_dir_locks()
            .lock()
            .expect("host alias credential dir lock table poisoned");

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
        .expect("host alias credential process lock poisoned");

    if !uses_file_storage {
        return Ok(action());
    }

    let lock_path = support_dir.join(HostAliasRecordsEngine::CREDENTIALS_LOCK_FILE_NAME);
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

/// 纯内存持久化端口下的进度锚点表，按 `application_support_directory` 隔离。
fn in_memory_migration_records() -> &'static Mutex<HashMap<PathBuf, Vec<HostAliasMigrationRecord>>>
{
    static STORE: OnceLock<Mutex<HashMap<PathBuf, Vec<HostAliasMigrationRecord>>>> =
        OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 在独立的 `.host-alias-migrations.lock` 排他锁保护下执行单次进度锚点读-改-写事务（绝不跨端口回调持锁）。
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

/// 在迁移锁内读取单条指定标识的进度记录。
fn load_single_record_locked(
    persistence: &dyn PersistencePort,
    id: &str,
) -> io::Result<Option<HostAliasMigrationRecord>> {
    let support_dir = persistence.application_support_directory();

    if !persistence.uses_file_storage() {
        let guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");
        return Ok(guard
            .get(&support_dir)
            .and_then(|list| list.iter().find(|item| item.id == id).cloned()));
    }

    with_migrations_dir_lock(&support_dir, || {
        let path = migrations_file_path(&support_dir);
        let list = read_records_file_locked(&path)?;
        Ok(list.into_iter().find(|item| item.id == id))
    })?
}

/// 仅用于首次创建迁移记录：在独立锁内插入新记录（若同 ID 已存在则拒绝覆盖）。
fn insert_new_migration_record(
    persistence: &dyn PersistencePort,
    record: &HostAliasMigrationRecord,
) -> io::Result<()> {
    let support_dir = persistence.application_support_directory();

    if !persistence.uses_file_storage() {
        let mut guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");
        let list = guard.entry(support_dir).or_default();

        if list.iter().any(|item| item.id == record.id) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "migration record already exists",
            ));
        }

        list.push(record.clone());
        return Ok(());
    }

    with_migrations_dir_lock(&support_dir, || {
        let path = migrations_file_path(&support_dir);
        let mut list = read_records_file_locked(&path)?;

        if list.iter().any(|item| item.id == record.id) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "migration record already exists",
            ));
        }

        list.push(record.clone());
        write_records_file_locked(&path, &list)
    })?
}

/// 按 `(id, expected_revision, expected_lifecycle)` 执行 CAS 原子更新；记录缺失、版本不符或生命周期变更时绝不重新插入。
fn cas_update_migration_record(
    persistence: &dyn PersistencePort,
    id: &str,
    expected_revision: u64,
    expected_lifecycle: HostAliasMigrationLifecycle,
    mutate: impl FnOnce(&mut HostAliasMigrationRecord),
) -> CasResult<HostAliasMigrationRecord> {
    let support_dir = persistence.application_support_directory();

    if !persistence.uses_file_storage() {
        let mut guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");

        let Some(list) = guard.get_mut(&support_dir) else {
            return CasResult::PreconditionFailed;
        };

        let Some(existing) = list.iter_mut().find(|item| item.id == id) else {
            return CasResult::PreconditionFailed;
        };

        if existing.revision != expected_revision || existing.lifecycle != expected_lifecycle {
            return CasResult::PreconditionFailed;
        }

        mutate(existing);
        existing.revision = existing.revision.saturating_add(1);
        return CasResult::Updated(existing.clone());
    }

    let locked = with_migrations_dir_lock(&support_dir, || {
        let path = migrations_file_path(&support_dir);
        let mut list = read_records_file_locked(&path)?;

        let Some(existing) = list.iter_mut().find(|item| item.id == id) else {
            return Ok(None);
        };

        if existing.revision != expected_revision || existing.lifecycle != expected_lifecycle {
            return Ok(None);
        }

        mutate(existing);
        existing.revision = existing.revision.saturating_add(1);
        let updated = existing.clone();
        write_records_file_locked(&path, &list)?;
        Ok(Some(updated))
    });

    match locked {
        Ok(Ok(Some(updated))) => CasResult::Updated(updated),
        Ok(Ok(None)) => CasResult::PreconditionFailed,
        Ok(Err(err)) => CasResult::IoError(err),
        Err(err) => CasResult::IoError(err),
    }
}

/// 按 `(id, expected_revision, expected_lifecycle)` 执行 CAS 原子移除；列表清空时物理删除进度文件。
fn cas_remove_migration_record(
    persistence: &dyn PersistencePort,
    id: &str,
    expected_revision: u64,
    expected_lifecycle: HostAliasMigrationLifecycle,
) -> CasResult<bool> {
    let support_dir = persistence.application_support_directory();

    if !persistence.uses_file_storage() {
        let mut guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");

        let Some(list) = guard.get_mut(&support_dir) else {
            return CasResult::PreconditionFailed;
        };

        let Some(pos) = list.iter().position(|item| item.id == id) else {
            return CasResult::PreconditionFailed;
        };

        if list[pos].revision != expected_revision || list[pos].lifecycle != expected_lifecycle {
            return CasResult::PreconditionFailed;
        }

        list.remove(pos);

        if list.is_empty() {
            guard.remove(&support_dir);
        }

        return CasResult::Updated(true);
    }

    let locked = with_migrations_dir_lock(&support_dir, || {
        let path = migrations_file_path(&support_dir);
        let mut list = read_records_file_locked(&path)?;

        let Some(pos) = list.iter().position(|item| item.id == id) else {
            return Ok(false);
        };

        if list[pos].revision != expected_revision || list[pos].lifecycle != expected_lifecycle {
            return Ok(false);
        }

        list.remove(pos);
        write_or_remove_records_file_locked(&path, &list)?;
        Ok(true)
    });

    match locked {
        Ok(Ok(true)) => CasResult::Updated(true),
        Ok(Ok(false)) => CasResult::PreconditionFailed,
        Ok(Err(err)) => CasResult::IoError(err),
        Err(err) => CasResult::IoError(err),
    }
}

/// 在迁移锁内将指定记录原子切换为 `Cancelling` 生命周期（若已是 `Cancelling` 则直接返回当前快照供幂等重试）。
fn transition_to_cancelling(
    persistence: &dyn PersistencePort,
    id: &str,
) -> io::Result<Option<HostAliasMigrationRecord>> {
    let support_dir = persistence.application_support_directory();

    if !persistence.uses_file_storage() {
        let mut guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");

        let Some(list) = guard.get_mut(&support_dir) else {
            return Ok(None);
        };

        let Some(existing) = list.iter_mut().find(|item| item.id == id) else {
            return Ok(None);
        };

        if existing.lifecycle != HostAliasMigrationLifecycle::Cancelling {
            existing.lifecycle = HostAliasMigrationLifecycle::Cancelling;
            existing.revision = existing.revision.saturating_add(1);
        }

        return Ok(Some(existing.clone()));
    }

    with_migrations_dir_lock(&support_dir, || {
        let path = migrations_file_path(&support_dir);
        let mut list = read_records_file_locked(&path)?;

        let Some(existing) = list.iter_mut().find(|item| item.id == id) else {
            return Ok(None);
        };

        if existing.lifecycle != HostAliasMigrationLifecycle::Cancelling {
            existing.lifecycle = HostAliasMigrationLifecycle::Cancelling;
            existing.revision = existing.revision.saturating_add(1);
            let updated = existing.clone();
            write_records_file_locked(&path, &list)?;
            Ok(Some(updated))
        } else {
            Ok(Some(existing.clone()))
        }
    })?
}

/// 无论记录当前处于 `Active` 还是 `Cancelling`，仅在其仍存在时执行收尾状态回退或收敛更新（绝不重新插入已删记录）。
fn update_record_in_any_lifecycle(
    persistence: &dyn PersistencePort,
    id: &str,
    mutate: impl FnOnce(&mut HostAliasMigrationRecord),
) -> io::Result<Option<HostAliasMigrationRecord>> {
    let support_dir = persistence.application_support_directory();

    if !persistence.uses_file_storage() {
        let mut guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");

        let Some(list) = guard.get_mut(&support_dir) else {
            return Ok(None);
        };

        let Some(existing) = list.iter_mut().find(|item| item.id == id) else {
            return Ok(None);
        };

        mutate(existing);
        existing.revision = existing.revision.saturating_add(1);
        return Ok(Some(existing.clone()));
    }

    with_migrations_dir_lock(&support_dir, || {
        let path = migrations_file_path(&support_dir);
        let mut list = read_records_file_locked(&path)?;

        let Some(existing) = list.iter_mut().find(|item| item.id == id) else {
            return Ok(None);
        };

        mutate(existing);
        existing.revision = existing.revision.saturating_add(1);
        let updated = existing.clone();
        write_records_file_locked(&path, &list)?;
        Ok(Some(updated))
    })?
}

/// 当并发取消后的孤儿目标副本回滚删除失败时，落盘一条最小 `Cancelling` 清理恢复锚点（绝不含凭据原文）。
fn persist_orphan_cancel_anchor(
    persistence: &dyn PersistencePort,
    template: &HostAliasMigrationRecord,
    account: &str,
    expected_digest: &str,
) -> io::Result<()> {
    let support_dir = persistence.application_support_directory();
    let all_dicts: BTreeSet<String> = DICTIONARY_KEYS.iter().map(|k| (*k).to_owned()).collect();

    let orphan_entry = CredentialMigrationEntry {
        account: account.to_owned(),
        status: CredentialMigrationStatus::CopyStarted,
        copied_digest: Some(expected_digest.to_owned()),
    };

    let build_anchor = || HostAliasMigrationRecord {
        id: template.id.clone(),
        old_alias: template.old_alias.clone(),
        new_alias: template.new_alias.clone(),
        revision: template.revision.saturating_add(1),
        lifecycle: HostAliasMigrationLifecycle::Cancelling,
        authorization_cleared: true,
        digest_salt: template.digest_salt.clone(),
        ssh_config: None,
        ssh_config_persisted: false,
        bookmark_targets: Vec::new(),
        bookmarks_persisted: true,
        bookmarks_modified_disk: false,
        dictionary_source_keys: BTreeMap::new(),
        dictionary_plans: Vec::new(),
        completed_dictionaries: all_dicts.clone(),
        dictionaries_modified_disk: false,
        sidebar_source_keys: Vec::new(),
        sidebar_started: false,
        sidebar_expansion_completed: true,
        credentials_enumerated: true,
        credentials: vec![orphan_entry.clone()],
        credentials_modified: true,
        credentials_completed: false,
        has_conflict: true,
    };

    let apply_to_list = |list: &mut Vec<HostAliasMigrationRecord>| {
        if let Some(existing) = list.iter_mut().find(|item| item.id == template.id) {
            existing.lifecycle = HostAliasMigrationLifecycle::Cancelling;
            existing.authorization_cleared = true;
            existing.has_conflict = true;
            existing.revision = existing.revision.saturating_add(1);

            if let Some(entry) = existing
                .credentials
                .iter_mut()
                .find(|item| item.account == account)
            {
                entry.status = CredentialMigrationStatus::CopyStarted;
                entry.copied_digest = Some(expected_digest.to_owned());
            } else {
                existing.credentials.push(orphan_entry.clone());
            }
        } else {
            list.push(build_anchor());
        }
    };

    if !persistence.uses_file_storage() {
        let mut guard = in_memory_migration_records()
            .lock()
            .expect("in-memory host alias migrations lock poisoned");
        let list = guard.entry(support_dir).or_default();
        apply_to_list(list);
        return Ok(());
    }

    with_migrations_dir_lock(&support_dir, || {
        let path = migrations_file_path(&support_dir);
        let mut list = read_records_file_locked(&path)?;
        apply_to_list(&mut list);
        write_records_file_locked(&path, &list)
    })?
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

        write_or_remove_records_file_locked(&path, &list)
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

/// 在已持有迁移锁时写回非空列表，或当列表为空时物理删除进度文件。
fn write_or_remove_records_file_locked(
    path: &Path,
    list: &[HostAliasMigrationRecord],
) -> io::Result<()> {
    if list.is_empty() {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    } else {
        write_records_file_locked(path, list)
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
