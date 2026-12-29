//! 活动记录模型、7 天归档清理、清单 SHA-256 摘要、基准比较与跨窗口活动引擎。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::foundation::sha256_hex;
use crate::references::comparison::ReferenceDivergence;
use crate::references::snapshot::ReferenceSnapshot;
use crate::stash::StashEntry;
use crate::submodules::{Submodule, SubmoduleProblem, SubmoduleState, SubmoduleSummary};
use crate::sync::SyncStep;

use super::file_persistence::wire::with_storage_dir_lock;
use super::ports::{CoreEngineEvent, EngineEventBus};
use super::storage::{
    canonical_repository_storage_key, is_windows_local_location, repositories_match_for_storage,
};
use super::wire::{
    EngineRepositoryLocation, atomic_write_file, generate_uuid_v4_upper, serde_apple_date,
    serde_base64,
};

/// Activity 按操作类型分的三页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActivityKind {
    /// 要连接远端传输对象或引用的操作，如获取、拉取与推送；记录保存在本机。
    Remote,

    /// 各仓库的其它 Git 操作，只在内存里保留最近 100 条。
    Repository,

    /// 对托管服务的接口请求。
    Service,
}

/// Remote 页记录的传输方向，决定图标、标题动词与进度阶段计算方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActivityTransfer {
    /// 获取。
    Fetch,

    /// 拉取，以及子模块、Pull Request 检出等其余连接远端的操作。
    Pull,

    /// 推送，包括发布、删除与重命名远端引用。
    Push,
}

/// Remote 页记录连接的对象：传输方向、远端名与传给 git 的 refspec。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityTarget {
    /// 传输方向。
    pub transfer: ActivityTransfer,

    /// 远端名；同时连接多个远端或连接外部地址时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,

    /// 拉取或推送分支时附带的引用或 refspec。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refspec: Option<String>,
}

impl ActivityTarget {
    /// 构造连接对象描述。
    pub fn new(
        transfer: ActivityTransfer,
        remote: Option<String>,
        refspec: Option<String>,
    ) -> Self {
        Self {
            transfer,
            remote,
            refspec,
        }
    }

    /// 构造获取目标；获取全部远端时传入 `None`。
    pub fn fetch(remote: Option<String>) -> Self {
        Self::new(ActivityTransfer::Fetch, remote, None)
    }

    /// 构造拉取目标。
    pub fn pull(remote: Option<String>, refspec: Option<String>) -> Self {
        Self::new(ActivityTransfer::Pull, remote, refspec)
    }

    /// 构造推送目标。
    pub fn push(remote: Option<String>, refspec: Option<String>) -> Self {
        Self::new(ActivityTransfer::Push, remote, refspec)
    }
}

/// Activity 记录的结构化生命周期状态；反序列化同时兼容新版短标识与旧版 `"activity.*"` / `"sync.step.*"` 键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityStatus {
    /// 正在写队列中等待执行。
    Waiting,

    /// 正在执行中。
    Running,

    /// 正在执行同步中的某一步。
    SyncStep(SyncStep),

    /// 已成功完成。
    Finished,

    /// 执行失败。
    Failed,

    /// 已取消。
    Cancelled,

    /// 轮到时前提不符，已跳过。
    Skipped,
}

impl ActivityStatus {
    /// 是否已到达终态；同步步骤与等待中均未结束。
    pub fn is_ended(&self) -> bool {
        matches!(
            self,
            Self::Finished | Self::Failed | Self::Cancelled | Self::Skipped
        )
    }

    /// 序列化为新版结构化短标识符。
    pub const fn as_wire_str(&self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Running => "running",
            Self::SyncStep(SyncStep::Fetch) => "syncStep.fetch",
            Self::SyncStep(SyncStep::Pull) => "syncStep.pull",
            Self::SyncStep(SyncStep::Push) => "syncStep.push",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
        }
    }

    /// 从新版短标识或旧版归档本地化键解析状态。
    pub fn from_wire_str(raw: &str) -> Option<Self> {
        match raw {
            "waiting" | "activity.waiting" => Some(Self::Waiting),
            "running" | "activity.running" => Some(Self::Running),
            "syncStep.fetch" | "sync.step.fetch" => Some(Self::SyncStep(SyncStep::Fetch)),
            "syncStep.pull" | "sync.step.pull" => Some(Self::SyncStep(SyncStep::Pull)),
            "syncStep.push" | "sync.step.push" => Some(Self::SyncStep(SyncStep::Push)),
            "finished" | "activity.finished" => Some(Self::Finished),
            "failed" | "activity.failed" => Some(Self::Failed),
            "cancelled" | "activity.cancelled" => Some(Self::Cancelled),
            "skipped" | "activity.skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

impl Serialize for ActivityStatus {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_wire_str())
    }
}

impl<'de> Deserialize<'de> for ActivityStatus {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::from_wire_str(&raw)
            .ok_or_else(|| de::Error::custom(format!("Unknown ActivityStatus: {raw}")))
    }
}

/// 与上一次读取基准比较得到的增减统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActivityChangeCounts {
    /// 已存在且摘要发生变化的条目数。
    pub updated: usize,

    /// 新出现的条目数。
    pub added: usize,

    /// 消失的条目数。
    pub deleted: usize,
}

/// 保存到本机的一条已结束 Remote 记录；兼容旧版 `title` 与 `state` 字段。
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityRecord {
    /// 记录的身份，也是归档文件名。
    pub id: String,

    /// 记录所在的页。
    pub kind: ActivityKind,

    /// Remote 记录连接的对象；较早保存没有这一项时为 `None`。
    pub target: Option<ActivityTarget>,

    /// 带主机前缀的仓库身份。
    pub repository: EngineRepositoryLocation,

    /// 结构化操作描述符 JSON；读取升级前旧归档时为 `None`。
    pub operation: Option<serde_json::Value>,

    /// 兼容旧归档的纯文本标题；`operation` 存在时不写出该字段。
    pub legacy_title: Option<String>,

    /// 开始时间（Unix 秒）；JSON 中以 Apple `Date` 纪元写出。
    pub started: f64,

    /// 完成、失败、取消或已跳过状态。
    pub status: ActivityStatus,

    /// 整理后的标准输出字节（JSON 中为 Base64）。
    pub stdout: Vec<u8>,

    /// 整理后的标准错误字节（JSON 中为 Base64）。
    pub stderr: Vec<u8>,
}

impl ActivityRecord {
    /// 返回序列化后的 `operation` JSON 字符串（若存在）。
    pub fn operation_json(&self) -> Option<String> {
        self.operation
            .as_ref()
            .and_then(|value| serde_json::to_string(value).ok())
    }

    /// 从可选 JSON 字符串解析并设置 `operation`。
    pub fn set_operation_json(&mut self, json: Option<&str>) -> Result<(), serde_json::Error> {
        self.operation = match json {
            Some(raw) => Some(serde_json::from_str(raw)?),
            None => None,
        };
        Ok(())
    }
}

/// 包装 Apple 时间戳与 Base64 字节用于结构化序列化。
#[derive(Serialize)]
struct AppleDateRef(#[serde(with = "serde_apple_date")] f64);

/// 包装 Base64 字节切片用于序列化。
#[derive(Serialize)]
struct Base64BytesRef<'a>(#[serde(with = "serde_base64")] &'a [u8]);

/// 包装 Apple 时间戳用于反序列化。
#[derive(Deserialize)]
struct AppleDateVal(#[serde(with = "serde_apple_date")] f64);

/// 包装 Base64 字节用于反序列化。
#[derive(Deserialize)]
struct Base64BytesVal(#[serde(with = "serde_base64")] Vec<u8>);

impl Serialize for ActivityRecord {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("ActivityRecord", 10)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("kind", &self.kind)?;

        if let Some(target) = &self.target {
            state.serialize_field("target", target)?;
        }

        state.serialize_field("repository", &self.repository)?;

        if let Some(operation) = &self.operation {
            state.serialize_field("operation", operation)?;
        } else if let Some(legacy_title) = &self.legacy_title {
            state.serialize_field("legacyTitle", legacy_title)?;
        }

        state.serialize_field("started", &AppleDateRef(self.started))?;
        state.serialize_field("status", &self.status)?;
        state.serialize_field("stdout", &Base64BytesRef(&self.stdout))?;
        state.serialize_field("stderr", &Base64BytesRef(&self.stderr))?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for ActivityRecord {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RecordVisitor;

        impl<'de> Visitor<'de> for RecordVisitor {
            type Value = ActivityRecord;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("ActivityRecord JSON object")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut id: Option<String> = None;
                let mut kind: Option<ActivityKind> = None;
                let mut target: Option<Option<ActivityTarget>> = None;
                let mut repository: Option<EngineRepositoryLocation> = None;
                let mut operation: Option<Option<serde_json::Value>> = None;
                let mut legacy_title: Option<Option<String>> = None;
                let mut title: Option<Option<String>> = None;
                let mut started: Option<AppleDateVal> = None;
                let mut status: Option<ActivityStatus> = None;
                let mut legacy_state: Option<ActivityStatus> = None;
                let mut stdout: Option<Base64BytesVal> = None;
                let mut stderr: Option<Base64BytesVal> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "id" => id = Some(map.next_value()?),
                        "kind" => kind = Some(map.next_value()?),
                        "target" => target = Some(map.next_value()?),
                        "repository" => repository = Some(map.next_value()?),
                        "operation" => operation = Some(map.next_value()?),
                        "legacyTitle" => legacy_title = Some(map.next_value()?),
                        "title" => title = Some(map.next_value()?),
                        "started" => started = Some(map.next_value()?),
                        "status" => status = Some(map.next_value()?),
                        "state" => legacy_state = Some(map.next_value()?),
                        "stdout" => stdout = Some(map.next_value()?),
                        "stderr" => stderr = Some(map.next_value()?),
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }

                let resolved_legacy_title = legacy_title.flatten().or_else(|| title.flatten());
                let resolved_status = status
                    .or(legacy_state)
                    .ok_or_else(|| de::Error::missing_field("status"))?;

                Ok(ActivityRecord {
                    id: id.ok_or_else(|| de::Error::missing_field("id"))?,
                    kind: kind.ok_or_else(|| de::Error::missing_field("kind"))?,
                    target: target.flatten(),
                    repository: repository.ok_or_else(|| de::Error::missing_field("repository"))?,
                    operation: operation.flatten(),
                    legacy_title: resolved_legacy_title,
                    started: started
                        .ok_or_else(|| de::Error::missing_field("started"))?
                        .0,
                    status: resolved_status,
                    stdout: stdout.ok_or_else(|| de::Error::missing_field("stdout"))?.0,
                    stderr: stderr.ok_or_else(|| de::Error::missing_field("stderr"))?.0,
                })
            }
        }

        deserializer.deserialize_map(RecordVisitor)
    }
}

/// Remote 记录在本机的持久化归档：每条记录一个 JSON 文件，以记录 `id` 命名。
#[derive(Debug, Clone)]
pub struct ActivityArchive {
    /// 保存记录的目录，首次写入时自动创建。
    pub directory: PathBuf,
}

impl ActivityArchive {
    /// 创建活动归档存储。
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// 返回指定记录标识对应的 JSON 文件路径。
    pub fn file_path(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{id}.json"))
    }

    /// 原子写入一条已结束记录（写入失败静默忽略，对齐 Swift 实现）。
    pub fn save(&self, record: &ActivityRecord) {
        let Ok(bytes) = serde_json::to_vec(record) else {
            return;
        };

        let _ = atomic_write_file(&self.file_path(&record.id), &bytes, false);
    }

    /// 删除指定记录对应的归档文件。
    pub fn delete(&self, id: &str) {
        let _ = fs::remove_file(self.file_path(id));
    }

    /// 读回开始于 `since_cutoff_unix_secs` 之后的记录并按开始时间降序排列；更早的记录连同文件一并删除。
    pub fn load(&self, since_cutoff_unix_secs: f64) -> Vec<ActivityRecord> {
        let Ok(entries) = fs::read_dir(&self.directory) else {
            return Vec::new();
        };

        let mut records = Vec::new();

        for entry in entries.flatten() {
            let path = entry.path();

            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }

            let Ok(bytes) = fs::read(&path) else {
                continue;
            };

            let Ok(record) = serde_json::from_slice::<ActivityRecord>(&bytes) else {
                continue;
            };

            if record.started < since_cutoff_unix_secs {
                let _ = fs::remove_file(&path);
                continue;
            }

            records.push(record);
        }

        records.sort_by(|left, right| right.started.total_cmp(&left.started));
        records
    }
}

/// Repository 页写增减计数的四类清单，以名称作为 JSON 对象键保存到本机。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActivityInventory {
    /// 本地分支；远端分支变化归属在对应远端上。
    Branches,

    /// 远端配置与分支。
    Remotes,

    /// 储藏。
    Stashes,

    /// 子模块。
    Submodules,
}

impl ActivityInventory {
    /// 逐字节计算比较值切片列表的 SHA-256 小写十六进制摘要，与 Swift `ActivityInventory.fingerprint` 逐字节对齐。
    pub fn fingerprint(parts: &[Option<&str>]) -> String {
        let mut hasher = Sha256::new();

        for part in parts {
            match part {
                Some(text) => {
                    hasher.update([1u8]);
                    hasher.update(text.as_bytes());
                    hasher.update([0u8]);
                }

                None => {
                    hasher.update([0u8]);
                }
            }
        }

        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);

        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
        }

        hex
    }
}

/// 构建本地分支清单：`refs/heads/...` → `[objectID, upstream, ahead, behind]` 摘要。
pub fn branches_inventory(
    snapshot: &ReferenceSnapshot,
    divergence: &HashMap<String, ReferenceDivergence>,
) -> HashMap<String, String> {
    let mut items = HashMap::new();

    for branch in &snapshot.references {
        if !branch.is_local() {
            continue;
        }

        let counts = divergence.get(&branch.id);
        let ahead = counts.map(|value| value.ahead.to_string());
        let behind = counts.map(|value| value.behind.to_string());

        let digest = ActivityInventory::fingerprint(&[
            Some(branch.object_id.as_str()),
            branch.upstream.as_deref(),
            ahead.as_deref(),
            behind.as_deref(),
        ]);

        items.insert(branch.id.clone(), digest);
    }

    items
}

/// 构建远端清单：远端名 → `[remoteSettingsDigest, (refId, objectId, symbolicTarget)...]` 摘要。
pub fn remotes_inventory(snapshot: &ReferenceSnapshot) -> HashMap<String, String> {
    let mut items = HashMap::new();

    for remote in &snapshot.remotes {
        let mut parts: Vec<Option<&str>> = vec![
            snapshot
                .remote_settings_digests
                .get(remote)
                .map(String::as_str),
        ];

        for reference in &snapshot.references {
            if !reference.id.starts_with("refs/remotes/") {
                continue;
            }

            if longest_matching_remote(&snapshot.remotes, &reference.id) == Some(remote.as_str()) {
                parts.push(Some(reference.id.as_str()));
                parts.push(Some(reference.object_id.as_str()));
                parts.push(reference.symbolic_target.as_deref());
            }
        }

        items.insert(remote.clone(), ActivityInventory::fingerprint(&parts));
    }

    items
}

/// 构建储藏清单：储藏提交哈希 → 序号摘要。
pub fn stashes_inventory(entries: &[StashEntry]) -> HashMap<String, String> {
    let mut items = HashMap::new();

    for entry in entries {
        let index_str = entry.index.to_string();
        items
            .entry(entry.id.clone())
            .or_insert_with(|| ActivityInventory::fingerprint(&[Some(index_str.as_str())]));
    }

    items
}

/// 构建子模块清单：路径 → 名称、指针、检出提交、状态、问题、同步标记、工作区概况与两段配置的摘要。
pub fn submodules_inventory(
    submodules: &[Submodule],
    summaries: &HashMap<String, SubmoduleSummary>,
) -> HashMap<String, String> {
    let mut items = HashMap::new();

    for submodule in submodules {
        let summary_text = summaries
            .get(&submodule.path)
            .map(|summary| format!("{} {} {}", summary.changes, summary.ahead, summary.behind));
        let needs_sync_str = if submodule.needs_synchronizing {
            "true"
        } else {
            "false"
        };

        let mut parts: Vec<Option<&str>> = vec![
            Some(submodule.name.as_str()),
            submodule.pointer.as_deref(),
            submodule.checked_out.as_deref(),
            Some(submodule_state_name(submodule.state)),
            submodule.problem.map(submodule_problem_name),
            Some(needs_sync_str),
            summary_text.as_deref(),
        ];

        for section in [&submodule.shared, &submodule.local] {
            if let Some(settings) = section {
                parts.push(settings.path.as_deref());
                parts.push(settings.url.as_deref());
                parts.push(settings.fetch_recurse_submodules.as_deref());
                parts.push(settings.ignore.as_deref());
                parts.push(settings.update.as_deref());
            } else {
                parts.extend([None, None, None, None, None]);
            }
        }

        items.insert(
            submodule.path.clone(),
            ActivityInventory::fingerprint(&parts),
        );
    }

    items
}

/// 磁盘保存的仓库基准结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedBaseline {
    /// 带主机前缀的仓库身份，用于读回校验避免哈希冲突。
    repository: EngineRepositoryLocation,

    /// 各类清单摘要映射。
    inventories: HashMap<ActivityInventory, HashMap<String, String>>,
}

/// 读取增减计数基准的本机存储：每个仓库一个 JSON 文件，以规范仓库存储键的 SHA-256 命名。
#[derive(Debug, Clone)]
pub struct ActivityBaselineArchive {
    /// 保存基准的目录，首次写入时自动创建。
    pub directory: PathBuf,
}

impl ActivityBaselineArchive {
    /// 创建基准归档存储。
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// 计算仓库基准文件路径：`<dir>/<sha256_hex(canonical_storage_key)>.json`。
    pub fn file_path(&self, repository: &EngineRepositoryLocation) -> PathBuf {
        let key = canonical_repository_storage_key(repository);
        let name = sha256_hex(&[key.as_bytes()]);
        self.directory.join(format!("{name}.json"))
    }

    /// 在归档目录排他锁内重读并合并磁盘已有其他清单分组后原子写入仓库基准（失败静默忽略）；
    /// 新规范文件成功落盘后自动清理同一仓库的历史异形旧文件，杜绝双份残留。
    pub fn save(
        &self,
        inventories: &HashMap<ActivityInventory, HashMap<String, String>>,
        repository: &EngineRepositoryLocation,
    ) {
        let canonical_path = self.file_path(repository);

        let _ = with_storage_dir_lock(self.lock_dir(), || {
            let mut merged = read_matching_baseline(&canonical_path, repository)
                .map(|existing| existing.inventories)
                .unwrap_or_default();

            let legacy_files = self.find_legacy_baseline_files(repository, &canonical_path);

            // 规范文件缺失的清单分组从历史旧文件回填，保证升级切换文件名时不丢旧分组。
            for (_, legacy_baseline) in &legacy_files {
                for (kind, entries) in &legacy_baseline.inventories {
                    merged.entry(*kind).or_insert_with(|| entries.clone());
                }
            }

            for (kind, entries) in inventories {
                merged.insert(*kind, entries.clone());
            }

            let baseline = SavedBaseline {
                repository: repository.clone(),
                inventories: merged,
            };

            let Ok(bytes) = serde_json::to_vec(&baseline) else {
                return;
            };

            // 仅确认新规范文件已成功原子落盘后，再删除历史旧文件，防止写盘失败丢失历史基准。
            if atomic_write_file(&canonical_path, &bytes, false).is_ok() {
                for (legacy_path, _) in legacy_files {
                    let _ = fs::remove_file(legacy_path);
                }
            }
        });
    }

    /// 读回仓库的全部基准；优先读取规范路径，未命中时回退读取历史兼容旧文件。
    pub fn load(
        &self,
        repository: &EngineRepositoryLocation,
    ) -> HashMap<ActivityInventory, HashMap<String, String>> {
        let canonical_path = self.file_path(repository);

        if let Some(baseline) = read_matching_baseline(&canonical_path, repository) {
            return baseline.inventories;
        }

        if let Some(legacy_path) = self.legacy_file_path(repository)
            && let Some(baseline) = read_matching_baseline(&legacy_path, repository)
        {
            return baseline.inventories;
        }

        if is_windows_local_location(repository)
            && let Some((_, baseline)) = self
                .find_legacy_baseline_files(repository, &canonical_path)
                .into_iter()
                .next()
        {
            return baseline.inventories;
        }

        HashMap::new()
    }

    /// 删除指定仓库对应的规范基准文件及同一仓库的全部历史异形旧文件。
    pub fn delete(&self, repository: &EngineRepositoryLocation) {
        let canonical_path = self.file_path(repository);

        let _ = with_storage_dir_lock(self.lock_dir(), || {
            let legacy_files = self.find_legacy_baseline_files(repository, &canonical_path);

            let _ = fs::remove_file(&canonical_path);

            if let Some(legacy_path) = self.legacy_file_path(repository) {
                let _ = fs::remove_file(legacy_path);
            }

            for (legacy_path, _) in legacy_files {
                let _ = fs::remove_file(legacy_path);
            }
        });
    }

    /// 当规范存储键与原始 `display_path()` 不同时，返回按原始 `display_path()` 计算的历史旧文件路径。
    fn legacy_file_path(&self, repository: &EngineRepositoryLocation) -> Option<PathBuf> {
        let canonical_key = canonical_repository_storage_key(repository);
        let display = repository.display_path();

        if display == canonical_key {
            return None;
        }

        let name = sha256_hex(&[display.as_bytes()]);
        Some(self.directory.join(format!("{name}.json")))
    }

    /// 返回用于串行化基准文件读写的锁目录：
    /// 当目录为应用支持目录下的 `Baselines` 子目录时复用上级目录锁，既与同目录并发写互斥，
    /// 又与 `FilePersistence::clear_all` 的归档清理串行化，且不在 `Baselines/` 内遗留锁文件。
    fn lock_dir(&self) -> &Path {
        self.directory
            .file_name()
            .filter(|name| *name == "Baselines")
            .and_then(|_| self.directory.parent())
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(&self.directory)
    }

    /// 收集当前归档目录中映射到同一 Windows 仓库但文件名异于规范路径的历史旧基准文件（按路径排序）。
    fn find_legacy_baseline_files(
        &self,
        repository: &EngineRepositoryLocation,
        canonical_path: &Path,
    ) -> Vec<(PathBuf, SavedBaseline)> {
        let mut results = Vec::new();
        let mut checked = HashSet::new();
        checked.insert(canonical_path.to_path_buf());

        if let Some(legacy_path) = self.legacy_file_path(repository)
            && checked.insert(legacy_path.clone())
            && let Some(baseline) = read_matching_baseline(&legacy_path, repository)
        {
            results.push((legacy_path, baseline));
        }

        if !is_windows_local_location(repository) {
            return results;
        }

        let Ok(entries) = fs::read_dir(&self.directory) else {
            return results;
        };

        let mut scanned: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension().and_then(|ext| ext.to_str()) == Some("json")
                    && !checked.contains(path)
            })
            .collect();

        scanned.sort();

        for path in scanned {
            if let Some(baseline) = read_matching_baseline(&path, repository) {
                results.push((path, baseline));
            }
        }

        results
    }

    /// 判断磁盘上是否存在该仓库对应的规范基准文件或历史兼容旧基准文件。
    fn has_baseline_file(&self, repository: &EngineRepositoryLocation) -> bool {
        let canonical_path = self.file_path(repository);

        if canonical_path.exists() {
            return true;
        }

        if self
            .legacy_file_path(repository)
            .is_some_and(|legacy_path| legacy_path.exists())
        {
            return true;
        }

        is_windows_local_location(repository)
            && !self
                .find_legacy_baseline_files(repository, &canonical_path)
                .is_empty()
    }
}

/// 推送进度计算涉及的阶段名称。
const PUSH_STAGES: [&str; 3] = [
    "Compressing objects",
    "Writing objects",
    "Unpacking objects",
];

/// 拉取与获取进度计算涉及的阶段名称。
const RECEIVE_STAGES: [&str; 4] = [
    "Compressing objects",
    "Receiving objects",
    "Resolving deltas",
    "Unpacking objects",
];

/// 从 Git stderr 输出块中解析并累加传输阶段百分比，返回 `0.0..=1.0` 的整体平均进度。
pub fn parse_transfer_progress(
    is_push: bool,
    stage_percents: &mut HashMap<String, u32>,
    stderr_chunk: &str,
) -> Option<f64> {
    let stages: &[&str] = if is_push {
        &PUSH_STAGES
    } else {
        &RECEIVE_STAGES
    };

    let mut matched = false;

    for line in stderr_chunk.split('\n') {
        for &stage in stages {
            let Some(pos) = line.find(stage) else {
                continue;
            };

            let after_stage = &line[pos + stage.len()..];
            let Some(after_colon) = after_stage.strip_prefix(':') else {
                continue;
            };

            // 匹配 /^ +(\d+)%/：至少一个 ASCII 空格后跟十进制数字与百分号。
            let spaces_trimmed = after_colon.trim_start_matches(' ');

            if spaces_trimmed.len() == after_colon.len() {
                continue;
            }

            let digit_count = spaces_trimmed
                .bytes()
                .take_while(|byte| byte.is_ascii_digit())
                .count();

            if digit_count == 0 {
                continue;
            }

            let rest = &spaces_trimmed[digit_count..];

            if !rest.starts_with('%') {
                continue;
            }

            if let Ok(percent) = spaces_trimmed[..digit_count].parse::<u32>() {
                stage_percents.insert(stage.to_owned(), percent);
                matched = true;
            }
        }
    }

    if !matched {
        return None;
    }

    let total: u32 = stages
        .iter()
        .map(|stage| stage_percents.get(*stage).copied().unwrap_or(0))
        .sum();
    let average = (total as f64 / stages.len() as f64).min(100.0) / 100.0;
    Some(average)
}

/// 内存中的一条活动记录条目（涵盖进行中、已结束与从归档恢复的条目）。
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityEntry {
    /// 活动唯一标识。
    pub id: String,

    /// 所在分页类型。
    pub kind: ActivityKind,

    /// Remote 操作目标；非 Remote 操作为 `None`。
    pub target: Option<ActivityTarget>,

    /// 所属仓库位置；不属于单个仓库的服务请求可为 `None`。
    pub repository: Option<EngineRepositoryLocation>,

    /// 是否为从本机归档恢复的历史记录。
    pub is_restored: bool,

    /// 结构化操作描述符 JSON。
    pub operation: Option<serde_json::Value>,

    /// 兼容旧归档的纯文本操作名称。
    pub legacy_title: Option<String>,

    /// 开始时间戳（Unix 秒）。
    pub started: f64,

    /// 结束时间戳（Unix 秒）；进行中或恢复的历史记录为 `None`。
    pub ended: Option<f64>,

    /// 当前生命周期状态。
    pub status: ActivityStatus,

    /// 是否在写队列等待阶段即被取消或跳过（用于侧边栏临时留存显示）。
    pub ended_while_waiting: bool,

    /// 标准输出字节。
    pub stdout: Vec<u8>,

    /// 标准错误字节。
    pub stderr: Vec<u8>,
}

impl ActivityEntry {
    /// 返回序列化后的 `operation` JSON 字符串（若存在）。
    pub fn operation_json(&self) -> Option<String> {
        self.operation
            .as_ref()
            .and_then(|value| serde_json::to_string(value).ok())
    }

    /// 将可选 JSON 字符串解析为结构化 `operation` 值。
    pub fn parse_operation_json(json: Option<&str>) -> Option<serde_json::Value> {
        json.and_then(|raw| serde_json::from_str(raw).ok())
    }

    /// 使用新随机 UUID 创建进行中的活动条目。
    pub fn new(
        kind: ActivityKind,
        repository: Option<EngineRepositoryLocation>,
        operation: Option<serde_json::Value>,
        target: Option<ActivityTarget>,
        started: f64,
    ) -> Self {
        Self {
            id: generate_uuid_v4_upper(),
            kind,
            target,
            repository,
            is_restored: false,
            operation,
            legacy_title: None,
            started,
            ended: None,
            status: ActivityStatus::Running,
            ended_while_waiting: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    /// 从磁盘归档记录还原只读历史条目。
    pub fn from_record(record: ActivityRecord) -> Self {
        Self {
            id: record.id,
            kind: record.kind,
            target: record.target,
            repository: Some(record.repository),
            is_restored: true,
            operation: record.operation,
            legacy_title: record.legacy_title,
            started: record.started,
            ended: None,
            status: record.status,
            ended_while_waiting: false,
            stdout: record.stdout,
            stderr: record.stderr,
        }
    }

    /// 转换为可持久化归档记录；无所属仓库的条目返回 `None`。
    pub fn to_record(&self) -> Option<ActivityRecord> {
        let repository = self.repository.clone()?;

        Some(ActivityRecord {
            id: self.id.clone(),
            kind: self.kind,
            target: self.target.clone(),
            repository,
            operation: self.operation.clone(),
            legacy_title: self.legacy_title.clone(),
            started: self.started,
            status: self.status,
            stdout: self.stdout.clone(),
            stderr: self.stderr.clone(),
        })
    }
}

/// 活动引擎内部受互斥锁保护的内存状态。
struct ActivityState {
    /// 重载代次，每次 `reload_persisted()` 递增以阻断在途旧快照回写。
    generation: u64,

    /// 最新活动在前的有序列表。
    items: Vec<ActivityEntry>,

    /// Remote 记录归档存储。
    archive: Option<ActivityArchive>,

    /// 仓库增减计数基准归档存储。
    baseline_archive: Option<ActivityBaselineArchive>,

    /// 内存基准缓存：`仓库位置 -> 清单类别 -> 身份 -> 摘要`。
    baselines:
        HashMap<EngineRepositoryLocation, HashMap<ActivityInventory, HashMap<String, String>>>,
}

/// 跨窗口共享的活动记录与增减计数基准引擎。
pub struct ActivityEngine {
    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 内存活动状态表。
    state: Mutex<ActivityState>,

    /// 串行化基准磁盘写盘，确保后一次变更不会与前一次写入乱序覆盖。
    baseline_write_lock: Mutex<()>,
}

impl ActivityEngine {
    /// Repository 页保留条数上限，超出时淘汰最早的已结束记录。
    pub const REPOSITORY_LIMIT: usize = 100;

    /// Remote 记录持久化保留时长（7 天，秒）。
    pub const RETENTION_SECS: f64 = 7.0 * 24.0 * 60.0 * 60.0;

    /// 侧边栏活动区已结束条目留存时长（秒）。
    pub const SIDEBAR_LINGERING_SECS: f64 = 4.0;

    /// 创建跨窗口活动引擎。
    pub fn new(
        archive_dir: Option<PathBuf>,
        baseline_dir: Option<PathBuf>,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        Self {
            event_bus,
            state: Mutex::new(ActivityState {
                generation: 0,
                items: Vec::new(),
                archive: archive_dir.map(ActivityArchive::new),
                baseline_archive: baseline_dir.map(ActivityBaselineArchive::new),
                baselines: HashMap::new(),
            }),
            baseline_write_lock: Mutex::new(()),
        }
    }

    /// 返回当前全部活动记录列表拷贝。
    pub fn items(&self) -> Vec<ActivityEntry> {
        self.state
            .lock()
            .expect("activity lock poisoned")
            .items
            .clone()
    }

    /// 返回当前配置的 Remote 归档目录（未配置磁盘归档时为 `None`）。
    pub fn archive_directory(&self) -> Option<PathBuf> {
        self.state
            .lock()
            .expect("activity lock poisoned")
            .archive
            .as_ref()
            .map(|archive| archive.directory.clone())
    }

    /// 返回当前配置的读取基准归档目录（未配置磁盘归档时为 `None`）。
    pub fn baseline_directory(&self) -> Option<PathBuf> {
        self.state
            .lock()
            .expect("activity lock poisoned")
            .baseline_archive
            .as_ref()
            .map(|archive| archive.directory.clone())
    }

    /// 动态设置或清空 Remote 活动归档目录；传入 `None` 时切回纯内存模式。
    pub fn set_archive_directory(&self, directory: Option<PathBuf>) {
        let mut guard = self.state.lock().expect("activity lock poisoned");
        guard.archive = directory.map(ActivityArchive::new);
    }

    /// 动态设置或清空读取基准归档目录；传入 `None` 时切回纯内存模式。
    pub fn set_baseline_directory(&self, directory: Option<PathBuf>) {
        let mut guard = self.state.lock().expect("activity lock poisoned");
        guard.baseline_archive = directory.map(ActivityBaselineArchive::new);
    }

    /// 返回指定仓库内存及归档目录配置下的缓存基准。
    pub fn baselines_for(
        &self,
        repository: &EngineRepositoryLocation,
    ) -> HashMap<ActivityInventory, HashMap<String, String>> {
        let memory_key = baseline_memory_key(repository);

        self.state
            .lock()
            .expect("activity lock poisoned")
            .baselines
            .get(&memory_key)
            .cloned()
            .unwrap_or_default()
    }

    /// 插入新活动到列表最前；Repository 页超过上限时删除最早的已结束记录，保留进行中记录。
    pub fn insert(&self, entry: ActivityEntry) {
        {
            let mut guard = self.state.lock().expect("activity lock poisoned");
            guard.items.insert(0, entry);

            let is_repository = guard
                .items
                .first()
                .is_some_and(|item| item.kind == ActivityKind::Repository);

            if is_repository {
                while guard
                    .items
                    .iter()
                    .filter(|item| item.kind == ActivityKind::Repository)
                    .count()
                    > Self::REPOSITORY_LIMIT
                {
                    let Some(oldest_ended_index) = guard.items.iter().rposition(|item| {
                        item.kind == ActivityKind::Repository && item.status.is_ended()
                    }) else {
                        break;
                    };

                    guard.items.remove(oldest_ended_index);
                }
            }
        }

        self.emit_changed();
    }

    /// 结束指定活动并更新状态；若为 Remote 记录且已配置归档目录，则落盘保存。
    pub fn finish(&self, id: &str, status: ActivityStatus, ended_unix_secs: Option<f64>) {
        let ended_at = ended_unix_secs.unwrap_or_else(current_unix_secs);

        let to_save: Option<(ActivityArchive, ActivityRecord)> = {
            let mut guard = self.state.lock().expect("activity lock poisoned");
            let archive = guard.archive.clone();

            let Some(item) = guard.items.iter_mut().find(|item| item.id == id) else {
                return;
            };

            item.status = status;
            item.ended = Some(ended_at);

            if item.kind == ActivityKind::Remote {
                archive.zip(item.to_record())
            } else {
                None
            }
        };

        if let Some((archive, record)) = to_save {
            archive.save(&record);
        }

        self.emit_changed();
    }

    /// 标记等待中的记录在排队阶段即已结束（不写磁盘归档），并广播变更通知。
    pub fn finish_waiting(&self, id: &str, status: ActivityStatus, ended_unix_secs: f64) {
        {
            let mut guard = self.state.lock().expect("activity lock poisoned");

            let Some(item) = guard.items.iter_mut().find(|item| item.id == id) else {
                return;
            };

            item.ended_while_waiting = true;
            item.status = status;
            item.ended = Some(ended_unix_secs);
        }

        self.emit_changed();
    }

    /// 等待中的记录轮到开始执行时切入运行态，并更新实际开始时间戳。
    pub fn mark_running(&self, id: &str, started_unix_secs: f64) {
        {
            let mut guard = self.state.lock().expect("activity lock poisoned");

            let Some(item) = guard.items.iter_mut().find(|item| item.id == id) else {
                return;
            };

            item.status = ActivityStatus::Running;
            item.started = started_unix_secs;
            item.ended_while_waiting = false;
        }

        self.emit_changed();
    }

    /// 从内存中移除指定 `id` 的条目（用于不保留记录的写操作开始执行时移除排队占位）。
    pub fn remove(&self, id: &str) -> bool {
        let removed = {
            let mut guard = self.state.lock().expect("activity lock poisoned");

            if let Some(index) = guard.items.iter().position(|item| item.id == id) {
                guard.items.remove(index);
                true
            } else {
                false
            }
        };

        if removed {
            self.emit_changed();
        }

        removed
    }

    /// 筛选并排序侧边栏活动区应显示的条目 ID（对齐 `SidebarActivityView.items`）。
    pub fn sidebar_item_ids(
        &self,
        repository: &EngineRepositoryLocation,
        now_unix_secs: f64,
    ) -> Vec<String> {
        let guard = self.state.lock().expect("activity lock poisoned");
        let mut non_waiting = Vec::new();
        let mut waiting = Vec::new();

        for item in &guard.items {
            if item.is_restored
                || !item
                    .repository
                    .as_ref()
                    .is_some_and(|repo| repositories_match_for_storage(repo, repository))
            {
                continue;
            }

            if item.status == ActivityStatus::Waiting {
                waiting.push(item.id.clone());
                continue;
            }

            if item.kind != ActivityKind::Remote && !item.ended_while_waiting {
                continue;
            }

            let within_lingering = item
                .ended
                .is_none_or(|ended| now_unix_secs < ended + Self::SIDEBAR_LINGERING_SECS);

            if within_lingering {
                non_waiting.push(item.id.clone());
            }
        }

        non_waiting.extend(waiting.into_iter().rev());
        non_waiting
    }

    /// 清除指定分页下已结束的记录，保留进行中记录；Remote 记录同时删除归档文件。
    pub fn clear_ended(&self, kind: ActivityKind) {
        let to_delete: Option<(ActivityArchive, Vec<String>)> = {
            let mut guard = self.state.lock().expect("activity lock poisoned");
            let mut removed_ids = Vec::new();

            guard.items.retain(|item| {
                if item.kind == kind && item.status.is_ended() {
                    if kind == ActivityKind::Remote {
                        removed_ids.push(item.id.clone());
                    }

                    false
                } else {
                    true
                }
            });

            if removed_ids.is_empty() {
                None
            } else {
                guard.archive.clone().map(|archive| (archive, removed_ids))
            }
        };

        if let Some((archive, ids)) = to_delete {
            for id in ids {
                archive.delete(&id);
            }
        }

        self.emit_changed();
    }

    /// 按磁盘现状重新对齐已归档活动条目与增减基准，清除外部已删除的磁盘记录并阻断在途旧快照回写。
    pub fn reload_persisted(&self) {
        let changed = {
            let _write_guard = self
                .baseline_write_lock
                .lock()
                .expect("baseline write lock poisoned");
            let mut guard = self.state.lock().expect("activity lock poisoned");

            guard.generation = guard.generation.saturating_add(1);

            if let Some(baseline_archive) = guard.baseline_archive.clone() {
                guard
                    .baselines
                    .retain(|repo, _| baseline_archive.has_baseline_file(repo));
            } else {
                guard.baselines.clear();
            }

            let before_len = guard.items.len();

            if let Some(archive) = guard.archive.clone() {
                guard.items.retain(|item| {
                    let is_archived = item.is_restored
                        || (item.kind == ActivityKind::Remote && item.status.is_ended());

                    !is_archived || archive.file_path(&item.id).exists()
                });
            } else {
                guard.items.retain(|item| !item.is_restored);
            }

            guard.items.len() != before_len
        };

        if changed {
            self.emit_changed();
        }
    }

    /// 无条件清空内存中的全部已恢复与已结束 `Remote` 归档条目及读取基准，并递增代次拦截在途快照回写。
    pub fn clear_persisted(&self) {
        let changed = {
            let _write_guard = self
                .baseline_write_lock
                .lock()
                .expect("baseline write lock poisoned");
            let mut guard = self.state.lock().expect("activity lock poisoned");

            guard.generation = guard.generation.saturating_add(1);
            let had_baselines = !guard.baselines.is_empty();
            guard.baselines.clear();

            let before_len = guard.items.len();

            guard.items.retain(|item| {
                let is_archived = item.is_restored
                    || (item.kind == ActivityKind::Remote && item.status.is_ended());

                !is_archived
            });

            had_baselines || guard.items.len() != before_len
        };

        if changed {
            self.emit_changed();
        }
    }

    /// 从持久化归档恢复未过期 Remote 记录（并删除 7 天前文件），按时间降序追加到现有列表末尾。
    pub fn restore_from_archive(&self, now_unix_secs: Option<f64>) -> Vec<ActivityEntry> {
        let now = now_unix_secs.unwrap_or_else(current_unix_secs);
        let cutoff = now - Self::RETENTION_SECS;

        let (archive, observed_generation) = {
            let guard = self.state.lock().expect("activity lock poisoned");
            (guard.archive.clone(), guard.generation)
        };

        let Some(archive) = archive else {
            return Vec::new();
        };

        let records = archive.load(cutoff);

        let appended = {
            let mut guard = self.state.lock().expect("activity lock poisoned");

            if guard.generation != observed_generation {
                return Vec::new();
            }

            let known: HashSet<String> = guard.items.iter().map(|item| item.id.clone()).collect();
            let mut added = Vec::new();

            for record in records {
                if known.contains(&record.id) {
                    continue;
                }

                let entry = ActivityEntry::from_record(record);
                added.push(entry.clone());
                guard.items.push(entry);
            }

            added
        };

        if !appended.is_empty() {
            self.emit_changed();
        }

        appended
    }

    /// 删除开始时刻早于 7 天保留窗口的已结束 Remote 记录及其归档文件。
    pub fn remove_expired(&self, now_unix_secs: Option<f64>) -> usize {
        let now = now_unix_secs.unwrap_or_else(current_unix_secs);
        let cutoff = now - Self::RETENTION_SECS;

        let (removed_count, to_delete) = {
            let mut guard = self.state.lock().expect("activity lock poisoned");
            let mut removed_ids = Vec::new();

            guard.items.retain(|item| {
                if item.kind == ActivityKind::Remote
                    && item.status.is_ended()
                    && item.started < cutoff
                {
                    removed_ids.push(item.id.clone());
                    false
                } else {
                    true
                }
            });

            let count = removed_ids.len();
            let delete_pair = if count > 0 {
                guard.archive.clone().map(|archive| (archive, removed_ids))
            } else {
                None
            };

            (count, delete_pair)
        };

        if let Some((archive, ids)) = to_delete {
            for id in ids {
                archive.delete(&id);
            }
        }

        if removed_count > 0 {
            self.emit_changed();
        }

        removed_count
    }

    /// 与仓库该类别的基准比较，计算更新、新增与删除个数，并将基准替换为本次清单后落盘。
    pub fn changes(
        &self,
        repository: &EngineRepositoryLocation,
        inventory: ActivityInventory,
        items: HashMap<String, String>,
    ) -> ActivityChangeCounts {
        let memory_key = baseline_memory_key(repository);

        let (maybe_archive, observed_generation) = {
            let guard = self.state.lock().expect("activity lock poisoned");

            let archive = if guard.baselines.contains_key(&memory_key) {
                None
            } else {
                guard.baseline_archive.clone()
            };

            (archive, guard.generation)
        };

        let loaded_from_disk = maybe_archive.map(|archive| archive.load(repository));

        let (counts, to_save) = {
            let mut guard = self.state.lock().expect("activity lock poisoned");
            let generation_matches = guard.generation == observed_generation;

            if generation_matches && let Some(loaded) = loaded_from_disk {
                let entry = guard.baselines.entry(memory_key.clone()).or_default();

                for (kind, map) in loaded {
                    entry.entry(kind).or_insert(map);
                }
            }

            let repo_baselines = guard.baselines.entry(memory_key.clone()).or_default();
            let previous = repo_baselines.get(&inventory);

            let updated = items
                .iter()
                .filter(|(identity, value)| {
                    previous
                        .and_then(|map| map.get(*identity))
                        .is_some_and(|prev| prev != *value)
                })
                .count();

            let added = items
                .keys()
                .filter(|identity| !previous.is_some_and(|map| map.contains_key(*identity)))
                .count();

            let deleted = previous
                .map(|map| {
                    map.keys()
                        .filter(|identity| !items.contains_key(*identity))
                        .count()
                })
                .unwrap_or(0);

            repo_baselines.insert(inventory, items);

            let should_attempt_save = generation_matches && guard.baseline_archive.is_some();

            (
                ActivityChangeCounts {
                    updated,
                    added,
                    deleted,
                },
                should_attempt_save,
            )
        };

        if to_save {
            let _write_guard = self
                .baseline_write_lock
                .lock()
                .expect("baseline write lock poisoned");

            // 仅提交本次更新的单个清单分组，并读取当前内存中的最新值，防止同实例并发乱序或他组旧缓存覆盖磁盘。
            let payload = {
                let guard = self.state.lock().expect("activity lock poisoned");

                if guard.generation == observed_generation {
                    guard.baseline_archive.clone().zip(
                        guard
                            .baselines
                            .get(&memory_key)
                            .and_then(|map| map.get(&inventory))
                            .cloned(),
                    )
                } else {
                    None
                }
            };

            if let Some((archive, latest_items)) = payload {
                let single_inventory = HashMap::from([(inventory, latest_items)]);
                archive.save(&single_inventory, repository);
            }
        }

        counts
    }

    /// 向事件总线广播活动变更通知。
    fn emit_changed(&self) {
        if let Some(bus) = &self.event_bus {
            bus.emit(CoreEngineEvent::ActivitiesChanged);
        }
    }
}

/// 用最长前缀匹配带斜杠的远端名，对齐 Swift `ReferenceSnapshot.remote(for:)`。
fn longest_matching_remote<'a>(remotes: &'a [String], reference_id: &str) -> Option<&'a str> {
    remotes
        .iter()
        .filter(|remote| reference_id.starts_with(&format!("refs/remotes/{remote}/")))
        .max_by_key(|remote| remote.len())
        .map(String::as_str)
}

/// 返回子模块状态在 Swift 字符串插值中的小写枚举名。
const fn submodule_state_name(state: SubmoduleState) -> &'static str {
    match state {
        SubmoduleState::Unknown => "unknown",
        SubmoduleState::Uninitialized => "uninitialized",
        SubmoduleState::Clean => "clean",
        SubmoduleState::Updated => "updated",
        SubmoduleState::Unmerged => "unmerged",
    }
}

/// 返回子模块问题在 Swift 字符串插值中的驼峰枚举名。
const fn submodule_problem_name(problem: SubmoduleProblem) -> &'static str {
    match problem {
        SubmoduleProblem::MissingConfiguration => "missingConfiguration",
        SubmoduleProblem::MissingPointer => "missingPointer",
    }
}

/// 获取当前系统 Unix 秒时间戳。
fn current_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

/// 读回指定路径的基准 JSON 并在核对仓库身份与 `repository` 等价后返回。
fn read_matching_baseline(
    path: &Path,
    repository: &EngineRepositoryLocation,
) -> Option<SavedBaseline> {
    let bytes = fs::read(path).ok()?;
    let baseline = serde_json::from_slice::<SavedBaseline>(&bytes).ok()?;

    repositories_match_for_storage(&baseline.repository, repository).then_some(baseline)
}

/// 将仓库位置规整为跨平台一致的内存基准缓存键：
/// Windows 本机路径折叠至规范等价键，POSIX 本机与远端仓库保持原值以沿用 NFC / 精确字节语义。
fn baseline_memory_key(repository: &EngineRepositoryLocation) -> EngineRepositoryLocation {
    if is_windows_local_location(repository) {
        EngineRepositoryLocation::Local {
            path: canonical_repository_storage_key(repository),
        }
    } else {
        repository.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_item_ids_filters_and_orders_waiting_and_lingering_entries() {
        let engine = ActivityEngine::new(None, None, None);
        let repo = EngineRepositoryLocation::local("/tmp/repo-a");
        let other_repo = EngineRepositoryLocation::local("/tmp/repo-b");

        // 1. 插入的等待条目（先插的先轮到，应出现在 waiting 段落最前面）。
        let mut w1 = ActivityEntry::new(
            ActivityKind::Repository,
            Some(repo.clone()),
            None,
            None,
            100.0,
        );
        w1.status = ActivityStatus::Waiting;
        let w1_id = w1.id.clone();

        let mut w2 =
            ActivityEntry::new(ActivityKind::Remote, Some(repo.clone()), None, None, 101.0);
        w2.status = ActivityStatus::Waiting;
        let w2_id = w2.id.clone();

        // 2. 进行中与刚结束的 Remote 条目。
        let remote_finished =
            ActivityEntry::new(ActivityKind::Remote, Some(repo.clone()), None, None, 102.0);
        let remote_finished_id = remote_finished.id.clone();

        let remote_expired =
            ActivityEntry::new(ActivityKind::Remote, Some(repo.clone()), None, None, 90.0);
        let remote_expired_id = remote_expired.id.clone();

        // 3. 其它仓库、恢复条目与运行中的 Repository 条目应被过滤。
        let mut restored =
            ActivityEntry::new(ActivityKind::Remote, Some(repo.clone()), None, None, 103.0);
        restored.is_restored = true;

        let running_repo = ActivityEntry::new(
            ActivityKind::Repository,
            Some(repo.clone()),
            None,
            None,
            104.0,
        );
        let other = ActivityEntry::new(ActivityKind::Remote, Some(other_repo), None, None, 105.0);

        // 4. 在队列等待阶段被取消的 Repository 条目应在留存时间内显示。
        let mut cancelled_waiting = ActivityEntry::new(
            ActivityKind::Repository,
            Some(repo.clone()),
            None,
            None,
            106.0,
        );
        cancelled_waiting.status = ActivityStatus::Waiting;
        let cancelled_waiting_id = cancelled_waiting.id.clone();

        engine.insert(w1);
        engine.insert(w2);
        engine.insert(remote_expired);
        engine.insert(remote_finished);
        engine.insert(restored);
        engine.insert(running_repo);
        engine.insert(other);
        engine.insert(cancelled_waiting);

        engine.finish(&remote_expired_id, ActivityStatus::Finished, Some(100.0));
        engine.finish(&remote_finished_id, ActivityStatus::Finished, Some(107.0));
        engine.finish_waiting(&cancelled_waiting_id, ActivityStatus::Cancelled, 108.0);

        // 在 109.0 秒时：100.0 + 4.0 = 104.0 已过期；107.0 与 108.0 仍在留存窗口内。
        let ids = engine.sidebar_item_ids(&repo, 109.0);
        assert_eq!(
            ids,
            vec![
                cancelled_waiting_id.clone(),
                remote_finished_id.clone(),
                w1_id.clone(),
                w2_id.clone(),
            ]
        );

        // mark_running 使 w1 脱离 waiting 并刷新开始时间；对 Repository 类型随后不再列在侧边栏。
        engine.mark_running(&w1_id, 110.0);
        let w1_entry = engine
            .items()
            .into_iter()
            .find(|item| item.id == w1_id)
            .expect("w1");
        assert_eq!(w1_entry.status, ActivityStatus::Running);
        assert_eq!(w1_entry.started, 110.0);
        assert!(!w1_entry.ended_while_waiting);

        // remove 移除条目。
        assert!(engine.remove(&w1_id));
        assert!(!engine.remove(&w1_id));
    }
}
