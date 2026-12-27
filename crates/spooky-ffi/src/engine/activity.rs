//! 活动记录归档、基准比较、清单摘要计算、进度解析与跨窗口活动引擎的 UniFFI 导出层。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use spooky_core::engine::activity::{
    ActivityArchive, ActivityBaselineArchive, ActivityChangeCounts, ActivityEngine, ActivityEntry,
    ActivityInventory, ActivityKind, ActivityRecord, ActivityStatus, ActivityTarget,
    ActivityTransfer, branches_inventory, parse_transfer_progress, remotes_inventory,
    stashes_inventory, submodules_inventory,
};
use spooky_core::references::snapshot::ReferenceSnapshot;
use spooky_core::stash::StashEntry;
use spooky_core::sync::SyncStep;

use crate::references::{FfiReferenceDivergence, FfiRepositoryReference};
use crate::stash::FfiStashEntry;
use crate::submodules::{FfiSubmodule, FfiSubmoduleSummary};
use crate::sync::FfiSyncStep;

use super::FfiEngineRepositoryLocation;

/// Activity 分页类型的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiActivityKind {
    /// 远端传输操作页。
    Remote,

    /// 仓库其它 Git 操作页。
    Repository,

    /// 托管服务 API 请求页。
    Service,
}

impl From<ActivityKind> for FfiActivityKind {
    fn from(kind: ActivityKind) -> Self {
        match kind {
            ActivityKind::Remote => Self::Remote,
            ActivityKind::Repository => Self::Repository,
            ActivityKind::Service => Self::Service,
        }
    }
}

impl From<FfiActivityKind> for ActivityKind {
    fn from(kind: FfiActivityKind) -> Self {
        match kind {
            FfiActivityKind::Remote => Self::Remote,
            FfiActivityKind::Repository => Self::Repository,
            FfiActivityKind::Service => Self::Service,
        }
    }
}

/// Remote 记录传输方向的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiActivityTransfer {
    /// 获取。
    Fetch,

    /// 拉取。
    Pull,

    /// 推送。
    Push,
}

impl From<ActivityTransfer> for FfiActivityTransfer {
    fn from(transfer: ActivityTransfer) -> Self {
        match transfer {
            ActivityTransfer::Fetch => Self::Fetch,
            ActivityTransfer::Pull => Self::Pull,
            ActivityTransfer::Push => Self::Push,
        }
    }
}

impl From<FfiActivityTransfer> for ActivityTransfer {
    fn from(transfer: FfiActivityTransfer) -> Self {
        match transfer {
            FfiActivityTransfer::Fetch => Self::Fetch,
            FfiActivityTransfer::Pull => Self::Pull,
            FfiActivityTransfer::Push => Self::Push,
        }
    }
}

/// Remote 记录连接目标的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiActivityTarget {
    /// 传输方向。
    pub transfer: FfiActivityTransfer,

    /// 远端名；多远端或外部地址时为 `None`。
    pub remote: Option<String>,

    /// 附带引用或 refspec。
    pub refspec: Option<String>,
}

impl From<ActivityTarget> for FfiActivityTarget {
    fn from(target: ActivityTarget) -> Self {
        Self {
            transfer: target.transfer.into(),
            remote: target.remote,
            refspec: target.refspec,
        }
    }
}

impl From<FfiActivityTarget> for ActivityTarget {
    fn from(target: FfiActivityTarget) -> Self {
        Self {
            transfer: target.transfer.into(),
            remote: target.remote,
            refspec: target.refspec,
        }
    }
}

/// Activity 结构化生命周期状态的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiActivityStatus {
    /// 排队等待中。
    Waiting,

    /// 执行中。
    Running,

    /// 同步子步骤执行中。
    SyncStep {
        /// 当前同步步骤。
        step: FfiSyncStep,
    },

    /// 已成功完成。
    Finished,

    /// 执行失败。
    Failed,

    /// 已取消。
    Cancelled,

    /// 已跳过。
    Skipped,
}

impl From<ActivityStatus> for FfiActivityStatus {
    fn from(status: ActivityStatus) -> Self {
        match status {
            ActivityStatus::Waiting => Self::Waiting,
            ActivityStatus::Running => Self::Running,
            ActivityStatus::SyncStep(step) => Self::SyncStep { step: step.into() },
            ActivityStatus::Finished => Self::Finished,
            ActivityStatus::Failed => Self::Failed,
            ActivityStatus::Cancelled => Self::Cancelled,
            ActivityStatus::Skipped => Self::Skipped,
        }
    }
}

impl From<FfiActivityStatus> for ActivityStatus {
    fn from(status: FfiActivityStatus) -> Self {
        match status {
            FfiActivityStatus::Waiting => Self::Waiting,
            FfiActivityStatus::Running => Self::Running,
            FfiActivityStatus::SyncStep { step } => Self::SyncStep(SyncStep::from(step)),
            FfiActivityStatus::Finished => Self::Finished,
            FfiActivityStatus::Failed => Self::Failed,
            FfiActivityStatus::Cancelled => Self::Cancelled,
            FfiActivityStatus::Skipped => Self::Skipped,
        }
    }
}

/// 与上一次读取基准比较得到的增减统计 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiActivityChangeCounts {
    /// 已存在且发生变化的条目数。
    pub updated: u64,

    /// 新出现的条目数。
    pub added: u64,

    /// 消失的条目数。
    pub deleted: u64,
}

impl From<ActivityChangeCounts> for FfiActivityChangeCounts {
    fn from(counts: ActivityChangeCounts) -> Self {
        Self {
            updated: counts.updated as u64,
            added: counts.added as u64,
            deleted: counts.deleted as u64,
        }
    }
}

/// 持久化归档 Remote 记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiActivityRecord {
    /// 记录身份及文件名基础名。
    pub id: String,

    /// 所在分页。
    pub kind: FfiActivityKind,

    /// Remote 记录目标。
    pub target: Option<FfiActivityTarget>,

    /// 所属仓库位置。
    pub repository: FfiEngineRepositoryLocation,

    /// 结构化操作描述符 JSON 字符串。
    pub operation_json: Option<String>,

    /// 兼容旧版归档的纯文本标题。
    pub legacy_title: Option<String>,

    /// 开始时间（Unix 秒）。
    pub started_unix_secs: f64,

    /// 生命周期状态。
    pub status: FfiActivityStatus,

    /// 标准输出字节。
    pub stdout: Vec<u8>,

    /// 标准错误字节。
    pub stderr: Vec<u8>,
}

impl From<ActivityRecord> for FfiActivityRecord {
    fn from(record: ActivityRecord) -> Self {
        let operation_json = record.operation_json();

        Self {
            id: record.id,
            kind: record.kind.into(),
            target: record.target.map(Into::into),
            repository: record.repository.into(),
            operation_json,
            legacy_title: record.legacy_title,
            started_unix_secs: record.started,
            status: record.status.into(),
            stdout: record.stdout,
            stderr: record.stderr,
        }
    }
}

impl From<FfiActivityRecord> for ActivityRecord {
    fn from(record: FfiActivityRecord) -> Self {
        Self {
            id: record.id,
            kind: record.kind.into(),
            target: record.target.map(Into::into),
            repository: record.repository.into(),
            operation: ActivityEntry::parse_operation_json(record.operation_json.as_deref()),
            legacy_title: record.legacy_title,
            started: record.started_unix_secs,
            status: record.status.into(),
            stdout: record.stdout,
            stderr: record.stderr,
        }
    }
}

/// 增减计数清单种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiActivityInventory {
    /// 本地分支。
    Branches,

    /// 远端配置与分支。
    Remotes,

    /// 储藏。
    Stashes,

    /// 子模块。
    Submodules,
}

impl From<ActivityInventory> for FfiActivityInventory {
    fn from(inventory: ActivityInventory) -> Self {
        match inventory {
            ActivityInventory::Branches => Self::Branches,
            ActivityInventory::Remotes => Self::Remotes,
            ActivityInventory::Stashes => Self::Stashes,
            ActivityInventory::Submodules => Self::Submodules,
        }
    }
}

impl From<FfiActivityInventory> for ActivityInventory {
    fn from(inventory: FfiActivityInventory) -> Self {
        match inventory {
            FfiActivityInventory::Branches => Self::Branches,
            FfiActivityInventory::Remotes => Self::Remotes,
            FfiActivityInventory::Stashes => Self::Stashes,
            FfiActivityInventory::Submodules => Self::Submodules,
        }
    }
}

/// 内存活动记录条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiActivityEntry {
    /// 活动唯一标识。
    pub id: String,

    /// 所在分页类型。
    pub kind: FfiActivityKind,

    /// Remote 操作目标。
    pub target: Option<FfiActivityTarget>,

    /// 所属仓库位置。
    pub repository: Option<FfiEngineRepositoryLocation>,

    /// 是否从磁盘归档恢复。
    pub is_restored: bool,

    /// 结构化操作描述符 JSON 字符串。
    pub operation_json: Option<String>,

    /// 兼容旧归档的纯文本操作名称。
    pub legacy_title: Option<String>,

    /// 开始时间戳（Unix 秒）。
    pub started_unix_secs: f64,

    /// 结束时间戳（Unix 秒）。
    pub ended_unix_secs: Option<f64>,

    /// 当前生命周期状态。
    pub status: FfiActivityStatus,

    /// 是否在写队列等待阶段即被取消或跳过。
    pub ended_while_waiting: bool,

    /// 标准输出字节。
    pub stdout: Vec<u8>,

    /// 标准错误字节。
    pub stderr: Vec<u8>,
}

impl From<ActivityEntry> for FfiActivityEntry {
    fn from(entry: ActivityEntry) -> Self {
        let operation_json = entry.operation_json();

        Self {
            id: entry.id,
            kind: entry.kind.into(),
            target: entry.target.map(Into::into),
            repository: entry.repository.map(Into::into),
            is_restored: entry.is_restored,
            operation_json,
            legacy_title: entry.legacy_title,
            started_unix_secs: entry.started,
            ended_unix_secs: entry.ended,
            status: entry.status.into(),
            ended_while_waiting: entry.ended_while_waiting,
            stdout: entry.stdout,
            stderr: entry.stderr,
        }
    }
}

impl From<FfiActivityEntry> for ActivityEntry {
    fn from(entry: FfiActivityEntry) -> Self {
        Self {
            id: entry.id,
            kind: entry.kind.into(),
            target: entry.target.map(Into::into),
            repository: entry.repository.map(Into::into),
            is_restored: entry.is_restored,
            operation: ActivityEntry::parse_operation_json(entry.operation_json.as_deref()),
            legacy_title: entry.legacy_title,
            started: entry.started_unix_secs,
            ended: entry.ended_unix_secs,
            status: entry.status.into(),
            ended_while_waiting: entry.ended_while_waiting,
            stdout: entry.stdout,
            stderr: entry.stderr,
        }
    }
}

/// 传输进度解析结果：更新后的各阶段百分比字典与整体平均进度。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiTransferProgressUpdate {
    /// 各传输阶段当前最新百分比。
    pub stage_percents: HashMap<String, u32>,

    /// 整体平均进度（`0.0..=1.0`）；本次未匹配任何进度行时为 `None`。
    pub progress: Option<f64>,
}

/// Remote 活动持久化归档存储的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiActivityArchive {
    /// 底层活动归档存储。
    inner: ActivityArchive,
}

#[uniffi::export]
impl FfiActivityArchive {
    /// 创建指向指定目录的活动归档存储。
    #[uniffi::constructor]
    pub fn new(directory: String) -> Arc<Self> {
        Arc::new(Self {
            inner: ActivityArchive::new(PathBuf::from(directory)),
        })
    }

    /// 返回指定记录标识对应的 JSON 文件路径。
    pub fn file_path(&self, id: String) -> String {
        self.inner.file_path(&id).to_string_lossy().into_owned()
    }

    /// 原子保存一条已结束记录。
    pub fn save(&self, record: FfiActivityRecord) {
        self.inner.save(&record.into());
    }

    /// 删除指定记录对应的归档文件。
    pub fn delete(&self, id: String) {
        self.inner.delete(&id);
    }

    /// 读回开始于截止时间之后的记录并清理更早记录。
    pub fn load(&self, since_cutoff_unix_secs: f64) -> Vec<FfiActivityRecord> {
        self.inner
            .load(since_cutoff_unix_secs)
            .into_iter()
            .map(Into::into)
            .collect()
    }
}

/// 读取增减计数基准持久化归档存储的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiActivityBaselineArchive {
    /// 底层基准归档存储。
    inner: ActivityBaselineArchive,
}

#[uniffi::export]
impl FfiActivityBaselineArchive {
    /// 创建指向指定目录的基准归档存储。
    #[uniffi::constructor]
    pub fn new(directory: String) -> Arc<Self> {
        Arc::new(Self {
            inner: ActivityBaselineArchive::new(PathBuf::from(directory)),
        })
    }

    /// 返回指定仓库基准文件的磁盘路径。
    pub fn file_path(&self, repository: FfiEngineRepositoryLocation) -> String {
        self.inner
            .file_path(&repository.into())
            .to_string_lossy()
            .into_owned()
    }

    /// 原子保存仓库全部清单基准。
    pub fn save(
        &self,
        inventories: HashMap<FfiActivityInventory, HashMap<String, String>>,
        repository: FfiEngineRepositoryLocation,
    ) {
        let converted: HashMap<ActivityInventory, HashMap<String, String>> = inventories
            .into_iter()
            .map(|(kind, map)| (kind.into(), map))
            .collect();

        self.inner.save(&converted, &repository.into());
    }

    /// 读回仓库的全部基准映射。
    pub fn load(
        &self,
        repository: FfiEngineRepositoryLocation,
    ) -> HashMap<FfiActivityInventory, HashMap<String, String>> {
        self.inner
            .load(&repository.into())
            .into_iter()
            .map(|(kind, map)| (kind.into(), map))
            .collect()
    }
}

/// 跨窗口活动记录与增减计数基准引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiActivityEngine {
    /// 底层活动引擎。
    inner: Arc<ActivityEngine>,
}

impl FfiActivityEngine {
    /// 包装已有活动引擎句柄。
    pub(crate) fn from_inner(inner: Arc<ActivityEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiActivityEngine {
    /// 独立构造跨窗口活动引擎。
    #[uniffi::constructor]
    pub fn new(archive_dir: Option<String>, baseline_dir: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(ActivityEngine::new(
                archive_dir.map(PathBuf::from),
                baseline_dir.map(PathBuf::from),
                None,
            )),
        })
    }

    /// 动态设置或清空 Remote 活动归档目录。
    pub fn set_archive_directory(&self, directory: Option<String>) {
        self.inner
            .set_archive_directory(directory.map(PathBuf::from));
    }

    /// 动态设置或清空读取基准归档目录。
    pub fn set_baseline_directory(&self, directory: Option<String>) {
        self.inner
            .set_baseline_directory(directory.map(PathBuf::from));
    }

    /// 返回当前全部活动记录列表拷贝。
    pub fn items(&self) -> Vec<FfiActivityEntry> {
        self.inner.items().into_iter().map(Into::into).collect()
    }

    /// 返回指定仓库当前缓存的基准映射。
    pub fn baselines_for(
        &self,
        repository: FfiEngineRepositoryLocation,
    ) -> HashMap<FfiActivityInventory, HashMap<String, String>> {
        self.inner
            .baselines_for(&repository.into())
            .into_iter()
            .map(|(kind, map)| (kind.into(), map))
            .collect()
    }

    /// 插入新活动记录到列表最前。
    pub fn insert(&self, entry: FfiActivityEntry) {
        self.inner.insert(entry.into());
    }

    /// 结束指定活动并更新状态与归档。
    pub fn finish(&self, id: String, status: FfiActivityStatus, ended_unix_secs: Option<f64>) {
        self.inner.finish(&id, status.into(), ended_unix_secs);
    }

    /// 标记等待中的记录在排队阶段即已结束（不写磁盘归档）。
    pub fn finish_waiting(&self, id: String, status: FfiActivityStatus, ended_unix_secs: f64) {
        self.inner
            .finish_waiting(&id, status.into(), ended_unix_secs);
    }

    /// 等待中的记录轮到开始执行时切入运行态，并更新实际开始时间戳。
    pub fn mark_running(&self, id: String, started_unix_secs: f64) {
        self.inner.mark_running(&id, started_unix_secs);
    }

    /// 从内存中移除指定 `id` 的条目。
    pub fn remove(&self, id: String) -> bool {
        self.inner.remove(&id)
    }

    /// 筛选并排序侧边栏活动区应显示的条目 ID。
    pub fn sidebar_item_ids(
        &self,
        repository: FfiEngineRepositoryLocation,
        now_unix_secs: f64,
    ) -> Vec<String> {
        self.inner
            .sidebar_item_ids(&repository.into(), now_unix_secs)
    }

    /// 清除指定分页下已结束记录。
    pub fn clear_ended(&self, kind: FfiActivityKind) {
        self.inner.clear_ended(kind.into());
    }

    /// 在外部清空或重置归档后重新对齐内存中的持久化恢复条目与读取基准。
    pub fn reload_persisted(&self) {
        self.inner.reload_persisted();
    }

    /// 无条件清空内存中的持久化活动恢复条目与读取基准。
    pub fn clear_persisted(&self) {
        self.inner.clear_persisted();
    }

    /// 从归档恢复未过期的 Remote 记录。
    pub fn restore_from_archive(&self, now_unix_secs: Option<f64>) -> Vec<FfiActivityEntry> {
        self.inner
            .restore_from_archive(now_unix_secs)
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 删除早于 7 天保留窗口的已结束 Remote 记录。
    pub fn remove_expired(&self, now_unix_secs: Option<f64>) -> u64 {
        self.inner.remove_expired(now_unix_secs) as u64
    }

    /// 与仓库基准比较计算增减个数，并将基准替换为本次清单后落盘。
    pub fn changes(
        &self,
        repository: FfiEngineRepositoryLocation,
        inventory: FfiActivityInventory,
        items: HashMap<String, String>,
    ) -> FfiActivityChangeCounts {
        self.inner
            .changes(&repository.into(), inventory.into(), items)
            .into()
    }
}

/// 计算比较切片列表的 SHA-256 小写十六进制指纹摘要。
#[uniffi::export]
pub fn ffi_activity_inventory_fingerprint(parts: Vec<Option<String>>) -> String {
    let refs: Vec<Option<&str>> = parts.iter().map(|opt| opt.as_deref()).collect();
    ActivityInventory::fingerprint(&refs)
}

/// 构建本地分支清单摘要字典。
#[uniffi::export]
pub fn ffi_activity_branches_inventory(
    references: Vec<FfiRepositoryReference>,
    divergence: HashMap<String, FfiReferenceDivergence>,
) -> HashMap<String, String> {
    let snapshot = ReferenceSnapshot {
        references: references.into_iter().map(Into::into).collect(),
        remotes: Vec::new(),
        metadata: HashMap::new(),
        remote_settings_digests: HashMap::new(),
    };
    let div: HashMap<String, _> = divergence.into_iter().map(|(k, v)| (k, v.into())).collect();

    branches_inventory(&snapshot, &div)
}

/// 构建远端清单摘要字典。
#[uniffi::export]
pub fn ffi_activity_remotes_inventory(
    references: Vec<FfiRepositoryReference>,
    remotes: Vec<String>,
    remote_settings_digests: HashMap<String, String>,
) -> HashMap<String, String> {
    let snapshot = ReferenceSnapshot {
        references: references.into_iter().map(Into::into).collect(),
        remotes,
        metadata: HashMap::new(),
        remote_settings_digests,
    };

    remotes_inventory(&snapshot)
}

/// 构建储藏清单摘要字典。
#[uniffi::export]
pub fn ffi_activity_stashes_inventory(entries: Vec<FfiStashEntry>) -> HashMap<String, String> {
    let core_entries: Vec<StashEntry> = entries
        .into_iter()
        .filter_map(|entry| StashEntry::try_from(entry).ok())
        .collect();

    stashes_inventory(&core_entries)
}

/// 构建子模块清单摘要字典。
#[uniffi::export]
pub fn ffi_activity_submodules_inventory(
    submodules: Vec<FfiSubmodule>,
    summaries: HashMap<String, FfiSubmoduleSummary>,
) -> HashMap<String, String> {
    let core_submodules: Vec<_> = submodules.into_iter().map(Into::into).collect();
    let core_summaries: HashMap<String, _> =
        summaries.into_iter().map(|(k, v)| (k, v.into())).collect();

    submodules_inventory(&core_submodules, &core_summaries)
}

/// 从 Git stderr 输出块中解析传输进度，返回更新后的阶段百分比与整体进度。
#[uniffi::export]
pub fn ffi_activity_parse_transfer_progress(
    is_push: bool,
    mut stage_percents: HashMap<String, u32>,
    stderr_chunk: String,
) -> FfiTransferProgressUpdate {
    let progress = parse_transfer_progress(is_push, &mut stage_percents, &stderr_chunk);

    FfiTransferProgressUpdate {
        stage_percents,
        progress,
    }
}
