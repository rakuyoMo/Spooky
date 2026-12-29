//! 跨平台结构化文件持久化端口与存量 `UserDefaults` 一次性平滑迁移引擎。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;

use super::credentials::PullRequestAssociations;
use super::ports::{
    DataLoadState, DataMutationDecision, DataPairMutationDecision, DataUpdateStatus,
    NestedDoubleMapMutator, NestedStringMapMutator, PersistenceDisposition, PersistencePort,
    RawDataEntry, SettlementObserver, StructuredMutationDecision,
};

mod bucket_writes;
mod clear;
mod migration;
pub mod migrator;
pub mod paths;
mod pending_replay;
mod snapshot;
mod structured_replay;
pub mod wire;

#[cfg(test)]
mod consistency_tests;

#[cfg(test)]
mod mutation_semantics_tests;

#[cfg(test)]
mod recovery_conflict_tests;

#[cfg(test)]
mod clear_authorization_tests;

#[cfg(test)]
mod tests;

pub use paths::{
    StorageDirectories, StoragePlatform, current_storage_platform, default_storage_directories,
    resolve_storage_directories_for,
};
pub use wire::{
    MIGRATION_FILE_NAME, MIGRATION_VERSION, PersistedValue, STORAGE_SCHEMA_VERSION, StorageBucket,
};

use clear::{has_active_pending_clear, has_conflicted_pending_clear};
use migration::is_legacy_fallback_allowed_for;
use migrator::{filter_finite_double_map, filter_finite_nested_double_map};
use pending_replay::{
    CollectionOp, DictUpdateKind, prune_pending_disk_bases, remove_object_pending_locked,
    remove_pending_collection_ops_for_key, remove_pending_structured_ops_for_key,
};
use snapshot::{
    MigrationPendingDiskLoad, apply_disk_bucket_with_local_overlay, emit_read_failure,
    emit_write_failure, key_has_unconflicted_local_pending, load_all_buckets_by_paths,
    load_bucket_from_disk_with_stamp, load_migration_marker_with_stamp,
    load_migration_pending_state_from_disk, read_file_stamp,
};
use structured_replay::{
    PendingStructuredQueue, StructuredBucketReplayPlan, keep_unconflicted_pending_association_ops,
};
use wire::{
    MIGRATION_PENDING_FILE_NAME, MemoryValue, MigrationPendingState, STORAGE_LOCK_FILE_NAME,
    sanitize_io_reason, with_storage_dir_lock,
};

/// 跨平台文件持久化层的结构化诊断类别名。
const PERSISTENCE_DIAGNOSTIC_CATEGORY: &str = "FilePersistence";

/// 存量偏好迁移器的结构化诊断类别名。
const MIGRATOR_DIAGNOSTIC_CATEGORY: &str = "LegacyDefaultsMigrator";

/// 新落盘分桶文件强制校验的 JSON 嵌套深度上限（匹配 `serde_json` 默认限制）。
const MAX_WRITTEN_BUCKET_JSON_DEPTH: usize = 128;

/// 单文件一致性快照读取在并发替换窗口下的最大重试次数。
const MAX_CONSISTENT_READ_ATTEMPTS: usize = 4;

/// 首次执行设置重置或全量清空时的结构化结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClearExecutionOutcome {
    /// 目标范围内的全部磁盘分桶、归档与迁移状态均已彻底清理完成。
    Succeeded,

    /// 未改动任何磁盘文件即因目录锁占用或首个受阻项失败，现有存储保持原样。
    FailedNotStarted,

    /// 至少已实际删除或改动过部分磁盘文件，但后续受阻项失败，剩余文件与偏好域尚未清理。
    FailedPartiallyCompleted,
}

/// 范围化重试挂起重置或清空操作后的结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClearRetryOutcome {
    /// 目标范围内的全部待清理分桶、归档与迁移状态均已彻底清理完成。
    Succeeded,

    /// 尚未改动任何磁盘文件，因目录锁占用或文件删除 I/O 阻塞暂时失败，可继续重试。
    TransientFailure,

    /// 部分磁盘文件已被删除，但剩余受阻项因暂时性故障尚未完成，可继续重试剩余项。
    PartiallyCompletedFailure,

    /// 尚未改动任何磁盘文件，目标范围内检测到并发新写入导致时间线基准偏离或基准不可验证，已拒绝自动清除未知新数据。
    Conflicted,

    /// 部分磁盘文件已被删除，且剩余目标范围内检测到并发新写入导致时间线基准偏离或基准不可验证。
    PartiallyCompletedConflicted,
}

/// 单文件删除结果：严格区分实际删除、原本不存在与删除失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoveFileOutcome {
    /// 文件原本存在且本次成功从磁盘删除。
    Removed,

    /// 文件原本不存在（未产生实际磁盘变更）。
    NotFound,

    /// 文件删除失败（I/O 错误、权限不足或被非空目录阻塞）。
    Failed,
}

/// `clear_all` 路径下清理单个分桶磁盘文件的结果分类（支持保留非空凭据清理墓碑）。
#[derive(Debug, Clone)]
enum ClearBucketOutcome {
    /// 分桶文件原本存在并已从磁盘删除。
    Removed,

    /// 仅移除了其他键并原子写回了非空凭据清理墓碑，实际改写了磁盘文件。
    PreservedModified,

    /// 磁盘已仅含相同的非空凭据清理墓碑，跳过写盘并延迟至整体成功后同步内存。
    PreservedUnchanged {
        /// 需在整体成功后同步至内存缓存的规范化墓碑单键映射。
        entries: BTreeMap<String, MemoryValue>,

        /// 磁盘墓碑文件的当前指纹。
        stamp: CachedBucketStamp,
    },

    /// 分桶文件原本不存在（未产生实际磁盘变更）。
    NotFound,

    /// 清理或写回失败。
    Failed,
}

/// 磁盘未实际改动的延迟结算分桶在整体收敛成功后需要提交的内存与指纹同步动作。
#[derive(Debug, Clone)]
enum DeferredUnchangedSettlement {
    /// 磁盘确认不存在该分桶文件：清空内存缓存并将指纹标记为缺失。
    NotFound,

    /// 磁盘已仅含完全相同的凭据清理墓碑：写入墓碑内存快照并绑定磁盘指纹。
    Preserved {
        /// 需同步至内存缓存的规范化墓碑单键映射。
        entries: BTreeMap<String, MemoryValue>,

        /// 磁盘墓碑文件的当前指纹。
        stamp: CachedBucketStamp,
    },
}

/// 单分桶挂起队列或授权清理冲刷的结果摘要。
#[derive(Debug, Clone)]
struct BucketFlushResult {
    /// 目标分桶是否全部清净且无冲突、无写盘失败。
    ok: bool,

    /// 本次冲刷是否实际改动了该分桶的磁盘文件。
    modified_disk: bool,

    /// 本次冲刷是否已将该分桶同步至内存缓存（可供通知业务引擎结算观察者）。
    settled: bool,

    /// 经授权清理时磁盘原本缺失或墓碑未变，待本次重试全部目标收敛成功后再提交内存与清除挂起队列。
    deferred_unchanged: Option<DeferredUnchangedSettlement>,
}

/// 冲刷本地挂起持久化写入队列后的结构化结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PersistenceFlushOutcome {
    /// 全部挂起写入均已成功落盘或队列本就为空。
    Succeeded,

    /// 因目录锁占用或磁盘 I/O 等暂时性故障未能完成落盘，可稍后重试。
    TransientFailure,

    /// 检测到不可自动合并的并发冲突，需核对最新数据后再试。
    Conflicted,
}

/// 单个分桶文件在磁盘上的读取结果分类，严格区分缺失、完好与读取 / 版本异常。
enum BucketDiskLoad {
    /// 磁盘文件不存在（属于正常空分桶，可安全写入）。
    Missing,

    /// 磁盘文件存在且通过当前结构版本与内容校验。
    Loaded(BTreeMap<String, MemoryValue>),

    /// 磁盘文件存在但发生读取 I/O 失败、损坏或 `schemaVersion` 不兼容，未恢复前禁止自动覆盖。
    Unreadable(String),
}

/// 分桶加载并重放挂起写操作后的临时工作集。
struct BucketReplayStaging {
    /// 合并待写与结构化增量后的分桶键值对。
    entries: BTreeMap<String, MemoryValue>,

    /// 本次一致性读取到的磁盘分桶指纹（仅在内存缓存与磁盘确认同步后才提交）。
    verified_stamp: CachedBucketStamp,

    /// 磁盘原始目标键快照（用于写盘失败时登记并发检测基线）。
    raw_disk_entry: Option<MemoryValue>,

    /// 是否存在实际重放的待写或基线匹配清理。
    replayed: bool,

    /// 本次重放过程中因 `Remove` 或集合取空而被移除的键列表。
    removed_keys: Vec<String>,

    /// 结构化队列重放结果与冲突推进计划。
    structured_plan: StructuredBucketReplayPlan,
}

/// 迁移标记文件 `migration.json` 的磁盘读取结果分类。
enum MigrationMarkerLoad {
    /// 尚未生成迁移标记文件。
    Missing,

    /// 已通过校验并读出完成的迁移版本号。
    Completed(u32),

    /// 文件存在但读取失败、损坏或 `schemaVersion` 不兼容，禁止自动覆盖。
    Unreadable(String),
}

/// 磁盘文件元数据指纹，用于低开销检测其他实例是否新增、修改或删除了分桶与标记文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BucketFileStamp {
    /// 文件字节数。
    len: u64,

    /// 文件修改时间戳。
    modified: Option<SystemTime>,

    /// Unix 所属设备号。
    #[cfg(unix)]
    dev: u64,

    /// Unix inode 编号（同目录原子替换后必定变更）。
    #[cfg(unix)]
    ino: u64,
}

/// 缓存侧记录的分桶文件指纹状态：区分未验证 / 已失效、确认缺失与确认绑定到某文件版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CachedBucketStamp {
    /// 缓存尚未与磁盘版本绑定或已失效（如并发替换重试耗尽），下次读取必须强制刷新。
    Invalidated,

    /// 磁盘确认不存在该文件。
    Missing,

    /// 缓存内容与该磁盘文件指纹严格来自同一文件版本。
    Present(BucketFileStamp),
}

impl CachedBucketStamp {
    /// 从当前路径 `stat` 结果构造可比较的缓存指纹状态。
    fn from_disk_stamp(stamp: Option<BucketFileStamp>) -> Self {
        match stamp {
            Some(value) => Self::Present(value),
            None => Self::Missing,
        }
    }
}

/// 读前、句柄与读后三点核对的单文件一致性快照结果。
enum ConsistentFileSnapshot {
    /// 读前与复核均确认文件不存在。
    Missing,

    /// 文件句柄与读前 / 读后路径指纹完全一致，字节与指纹严格绑定到同一文件版本。
    Verified {
        /// 经验证与字节同版本的文件指纹。
        stamp: BucketFileStamp,

        /// 完整文件字节内容。
        bytes: Vec<u8>,
    },

    /// 重试窗口内路径持续被并发替换（或非常规文件），返回末次读到的字节但不绑定可信指纹。
    Unstable {
        /// 末次读取到的字节（下次读取将强制重读磁盘）。
        bytes: Vec<u8>,
    },

    /// 文件存在但发生读取或元数据 I/O 错误（如权限不足或被同名目录阻塞）。
    IoError(String),
}

/// 单个分桶延迟清理操作在发起时刻捕获的磁盘时间线基准分类。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingClearBaseline {
    /// 请求清理时刻磁盘确认不存在该分桶文件。
    ConfirmedAbsent,

    /// 请求清理时刻通过一致性快照读取到的确切文件指纹与原始字节。
    MatchingBaseline {
        /// 请求清理时刻的文件指纹。
        stamp: BucketFileStamp,

        /// 请求清理时刻的原始文件字节。
        raw_bytes: Vec<u8>,
    },

    /// 请求清理时刻文件存在但无法完成一致性快照读取（例如被同名目录阻塞或权限不可读）。
    Unverifiable,

    /// 后续核对发现磁盘已偏离清理时刻基准，或基准本就不可验证，禁止自动删除未知数据。
    Conflicted,
}

/// 清理发起前保存的单分桶待写状态快照，用于在清理取消时按原基线精确恢复。
#[derive(Debug, Clone, Default)]
struct SavedBucketPendingState {
    /// 清理前已排队的整键待写操作（严格保留原始磁盘基线）。
    pending_writes: BTreeMap<String, PendingWrite>,

    /// 清理前已排队的细粒度集合 / 字典增量操作（严格保留原始磁盘基线）。
    pending_collection_ops: BTreeMap<String, PendingCollectionOps>,

    /// 清理前已排队的结构化业务集合待重放队列。
    pending_structured_ops: BTreeMap<String, PendingStructuredQueue>,

    /// 清理前记录的各键首次失败前原始磁盘基线。
    pending_disk_bases: BTreeMap<String, Option<MemoryValue>>,
}

/// 单个分桶的挂起清理意图：保存清理时间线基准、发起时刻可读磁盘快照与清理前已排队的待写状态。
#[derive(Debug, Clone)]
struct PendingBucketClear {
    /// 用于核对磁盘是否被并发修改的时间线基准状态机。
    baseline: PendingClearBaseline,

    /// 清理发起时刻磁盘分桶的可读键值对快照，用于在取消时仅为 “清理挂起期间的新写操作” 修正基线。
    clear_time_disk_entries: Option<BTreeMap<String, MemoryValue>>,

    /// 清理发起前已排队的待写操作（严格保留原本的 `base`，取消时按原基准校验恢复）。
    pre_clear_pending: SavedBucketPendingState,
}

/// 清理发起前保存的未迁移阶段旧源屏蔽标志。
#[derive(Debug, Clone)]
struct SavedMigrationPendingState {
    /// 清理前的非用户数据旧源屏蔽标志。
    legacy_settings_suppressed: bool,
}

/// `clear_all()` 延迟清理 `Activity/` / `Baselines/` 归档在发起时刻捕获的磁盘时间线基准状态机。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingArchiveClear {
    /// 请求清空时刻 `Activity/*.json` 与 `Baselines/*.json` 的精确清单。
    MatchingFiles {
        /// 路径到 `(文件指纹, 原始字节)` 的映射；空映射代表当时确认无任何待删归档文件。
        files: BTreeMap<PathBuf, (BucketFileStamp, Vec<u8>)>,
    },

    /// 请求清空时刻存在无法一致性读取的归档目录或文件。
    Unverifiable,

    /// 后续核对发现新增未知归档或内容 / 指纹变化，禁止自动删除。
    Conflicted,
}

/// 在目录锁内核对单分桶延迟清理基准后的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingClearEvaluation {
    /// 该分桶无延迟清理记录。
    NoPendingClear,

    /// 磁盘状态与清理时刻基准完全一致，可安全删除或作为空表基底。
    BaselineMatched,

    /// 磁盘已偏离基准或基准不可验证，已转为 `Conflicted`，严禁删除或视为空表。
    Conflicted,
}

/// 因目录锁或磁盘暂时不可用而尚未落盘的单键操作类型。
#[derive(Debug, Clone)]
enum PendingWriteOp {
    /// 写入指定键值。
    Set(MemoryValue),

    /// 按单调递增语义推进日期时间戳，重放时保留较大时间戳绝不倒退。
    MaxDate(f64),

    /// 删除指定键。
    Remove,
}

/// 单键尚未落盘的变更记录，携带变更前基准值以便恢复重放时识别其他实例已提交的新值。
#[derive(Debug, Clone)]
struct PendingWrite {
    /// 首次失败前该键的基准值，用于恢复提交时做键级冲突检测。
    base: Option<MemoryValue>,

    /// 待补偿提交的目标操作。
    op: PendingWriteOp,
}

/// 嵌套字符串字典的单项待补偿基准与新值映射类型。
type NestedStringPendingEntries = BTreeMap<
    String,
    (
        Option<BTreeMap<String, String>>,
        Option<BTreeMap<String, String>>,
    ),
>;

/// 浮点数字典单项待补偿记录，保存失败前基准、目标值与是否按单调最大值语义重放。
#[derive(Debug, Clone, Copy)]
struct PendingDoubleEntry {
    /// 首次失败前观察到的子项值。
    base: Option<f64>,

    /// 本实例意图写入的目标子项值（`None` 表示移除）。
    target: Option<f64>,

    /// `true` 时按单调不倒退语义重放（保留磁盘与目标中的较大值）。
    monotonic_max: bool,
}

/// 嵌套浮点数字典的双层单项待补偿基准与新值映射类型。
type NestedDoublePendingEntries = BTreeMap<(String, String), PendingDoubleEntry>;

/// 延迟清理发起时刻为单个分桶采集的时间线基准与可读磁盘快照组合类型。
type CapturedBucketClearBaseline = (
    StorageBucket,
    PendingClearBaseline,
    Option<BTreeMap<String, MemoryValue>>,
);

/// 启动或刷新全部分桶时返回的加载快照。
struct LoadedBuckets {
    /// 成功读取并解码的分桶表。
    loaded: HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,

    /// 读取异常或版本不兼容的分桶集合。
    unreadable: HashSet<StorageBucket>,

    /// 各分桶当前经一致性核对的缓存指纹。
    stamps: [CachedBucketStamp; 7],
}

/// 针对单个集合或字典键的细粒度待补偿增量，按子项键独立记录失败前基准与目标值。
#[derive(Debug, Clone)]
enum PendingCollectionOps {
    /// `StringArray` 集合成员增删，按成员值记录 `(失败前存在态, 目标存在态)`。
    StringSet(BTreeMap<String, (bool, bool)>),

    /// `StringDictionary` 单项更新或取出，记录各子键 `(旧值基准, 新值)` 与空字典删键标识。
    StringDict {
        /// 子键增量表。
        entries: BTreeMap<String, (Option<String>, Option<String>)>,

        /// 重放后字典为空时是否移除整个外层键。
        remove_if_empty: bool,
    },

    /// `IntegerDictionary` 单项更新，记录各子键 `(旧值基准, 新值)`。
    IntegerDict(BTreeMap<String, (Option<i64>, Option<i64>)>),

    /// `DoubleDictionary` 单项更新，记录各子键的基准、目标值与单调最大值标记。
    DoubleDict(BTreeMap<String, PendingDoubleEntry>),

    /// `NestedDoubleDictionary` 双层单项更新与空外层键清理，按 `(outer_key, inner_key)` 记录基准、目标值与单调最大值标记。
    NestedDoubleDict {
        /// 内层子键增量表。
        entries: NestedDoublePendingEntries,

        /// 需要从磁盘字典中移除的空外层键集合（仅在磁盘对应外层键确为空映射时移除）。
        remove_empty_outers: BTreeSet<String>,
    },

    /// `NestedStringDictionary` 单项更新，记录各子键 `(旧值基准, 新值)`。
    NestedStringDict(NestedStringPendingEntries),
}

/// 迁移完成前针对 `.migration-pending.json` 的增量操作，确保多实例与多次重启合并按顺序生效。
#[derive(Debug, Clone)]
enum PendingMigrationOp {
    /// 登记键的旧源删除屏蔽，携带删除发生时观察到的磁盘基准值以识别并发新写入。
    SuppressKey {
        /// 被屏蔽的键名。
        key: String,

        /// 失败或删除发生时观察到的磁盘线格式值。
        disk_base: Option<PersistedValue>,
    },

    /// 解除键的旧源删除屏蔽（后续重新赋值）。
    UnsuppressKey(String),

    /// 登记 `reset_settings()` 屏蔽非用户数据旧源。
    SuppressLegacySettings,

    /// 登记未迁移阶段已在磁盘实际删除的分桶，禁止在取消清理、重启或后续迁移时从旧源复活。
    SuppressLegacyBucket(StorageBucket),
}

/// 初始迁移阶段从磁盘加载出的合并分桶映射与曾存在于磁盘的分桶集合。
struct MigrationDiskLoad {
    /// 已读取的各分桶键值快照。
    merged_buckets: HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,

    /// 磁盘上原本已有文件的分桶集合（用于删空分桶文件判断）。
    existed_on_disk: HashSet<StorageBucket>,
}

/// 受互斥锁保护的分桶内存表、元数据指纹、异常隔离集合、未落盘变更缓冲与旧源兜底状态。
struct FilePersistenceState {
    /// 按 7 个分桶维护的内存键值表。
    buckets: HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,

    /// 各分桶上次加载或成功落盘时的磁盘元数据指纹（按 `StorageBucket::index()` 索引）。
    bucket_stamps: [CachedBucketStamp; 7],

    /// 各分桶本地写或缓存发布代次，用于防止并发读线程用旧盘读结果倒退覆盖较新版本。
    bucket_epochs: [u64; 7],

    /// 读取失败、损坏或 `schemaVersion` 不兼容的分桶集合，未恢复或显式重置前禁止自动覆盖磁盘文件。
    unreadable_buckets: HashSet<StorageBucket>,

    /// 因目录锁或写盘暂时失败而尚未提交到磁盘的整键变更缓冲，恢复写入时补偿合并。
    pending_writes: HashMap<StorageBucket, BTreeMap<String, PendingWrite>>,

    /// 因目录锁或写盘暂时失败而尚未提交到磁盘的集合 / 字典细粒度增量缓冲。
    pending_collection_ops: HashMap<StorageBucket, BTreeMap<String, PendingCollectionOps>>,

    /// 因目录锁或写盘暂时失败而尚未提交到磁盘的结构化业务集合待重放队列。
    pending_structured_ops: HashMap<StorageBucket, BTreeMap<String, PendingStructuredQueue>>,

    /// 首次因锁或写盘失败进入未落盘状态时，保存修改前观察到的真实磁盘基线，供后续整键覆盖或删除复用。
    pending_disk_bases: HashMap<StorageBucket, BTreeMap<String, Option<MemoryValue>>>,

    /// 重置或全量清空失败后待补偿清理的分桶及操作时刻时间线基准。
    pending_bucket_clears: HashMap<StorageBucket, PendingBucketClear>,

    /// 全量清空失败后待补偿清理的 `Activity` / `Baselines` 归档时间线基准。
    pending_archive_clear: Option<PendingArchiveClear>,

    /// 全量清空失败后待补偿清理的 `host-alias-migrations.json` 进度锚点时间线基准。
    pending_host_alias_migrations_clear: Option<PendingClearBaseline>,

    /// 全量清空时若未成功写出 `migration.json`，置为 `true` 以便恢复后补偿写出标记。
    pending_migration_marker_write: bool,

    /// 重置设置失败挂起期间是否已实际改动过磁盘文件（跨连续重试保持单调粘性，成功或取消后清零）。
    pending_reset_partially_completed: bool,

    /// 全量清空失败挂起期间是否已实际改动过磁盘文件（跨连续重试保持单调粘性，成功或取消后清零）。
    pending_clear_all_partially_completed: bool,

    /// 初始迁移完成前显式删除的键集合，防止读路径或重启重试时回退到旧源复活。
    suppressed_legacy_keys: BTreeSet<String>,

    /// 已登记删除屏蔽的键对应的磁盘基准值，用于检测并发实例写入的新值。
    suppressed_disk_bases: BTreeMap<String, Option<PersistedValue>>,

    /// 初始迁移完成前已在磁盘实际删除、不可再从旧源回退复活的分桶集合。
    suppressed_legacy_buckets: BTreeSet<StorageBucket>,

    /// 初始迁移完成前调用 `reset_settings()` 后屏蔽非用户数据键的旧源回退。
    legacy_settings_suppressed: bool,

    /// 未迁移实例调用 `clear_all()` 失败挂起期间屏蔽全部旧源回退；仅在真正清净后解绑 `legacy_fallback`。
    legacy_all_suppressed: bool,

    /// 因目录锁或写盘失败而尚未合并落盘到 `.migration-pending.json` 的增量操作队列。
    pending_migration_ops: Vec<PendingMigrationOp>,

    /// 清理失败挂起前保存的未迁移旧源屏蔽与待写队列状态，取消清理时恢复。
    saved_migration_pending_for_clear: Option<SavedMigrationPendingState>,

    /// 已校验通过的磁盘迁移版本号（`0` 表示尚未完成初始迁移，`1` 表示待 v2 补偿迁移，`>= 2` 表示最新）。
    completed_migration_version: u32,

    /// 上次检查 `migration.json` 时的文件指纹，用于检测其他实例何时完成迁移。
    migration_marker_stamp: CachedBucketStamp,

    /// `migration.json` 读取失败或结构版本不兼容时置为 `true`，禁止自动覆盖。
    migration_marker_unreadable: bool,

    /// `.migration-pending.json` 读取失败、无权限或内容损坏时置为 `true`，禁止回退旧源或覆盖原文件。
    migration_pending_unreadable: bool,

    /// 迁移与旧源屏蔽状态写 / 删 / 清 / 迁移单调代次（只读分桶刷新绝不递增），
    /// 用于两段锁重读 `.migration-pending.json` 时的并发冲突检测。
    migration_epoch: u64,

    /// 迁移完成前的只读旧存储兜底源；迁移升至最新版本或全量清空后立即解绑。
    legacy_fallback: Option<Arc<dyn PersistencePort>>,
}

impl FilePersistenceState {
    /// 递增指定分桶的本地写或发布代次。
    fn bump_bucket_epoch(&mut self, bucket: StorageBucket) {
        let idx = bucket.index();
        self.bucket_epochs[idx] = self.bucket_epochs[idx].saturating_add(1);
    }

    /// 递增迁移与旧源屏蔽状态的写操作代次。
    fn bump_migration_epoch(&mut self) {
        self.migration_epoch = self.migration_epoch.saturating_add(1);
    }

    /// 设置指定分桶的缓存指纹状态。
    fn set_bucket_stamp(&mut self, bucket: StorageBucket, stamp: CachedBucketStamp) {
        self.bucket_stamps[bucket.index()] = stamp;
    }

    /// 返回指定分桶当前的缓存指纹状态。
    fn bucket_stamp(&self, bucket: StorageBucket) -> CachedBucketStamp {
        self.bucket_stamps[bucket.index()]
    }

    /// 返回指定分桶当前的代次计数。
    fn bucket_epoch(&self, bucket: StorageBucket) -> u64 {
        self.bucket_epochs[bucket.index()]
    }

    /// 判断当前是否仍有任意挂起的重置或清空操作尚未彻底完成。
    fn has_any_pending_clear(&self) -> bool {
        !self.pending_bucket_clears.is_empty()
            || self.pending_archive_clear.is_some()
            || self.pending_host_alias_migrations_clear.is_some()
            || self.pending_migration_marker_write
            || self
                .pending_migration_ops
                .iter()
                .any(|op| matches!(op, PendingMigrationOp::SuppressLegacySettings))
    }
}

/// 仅测试编译使用的缓存刷新读取后拦截回调类型。
#[cfg(test)]
type RefreshReadHook = Arc<dyn Fn(StorageBucket) + Send + Sync>;

#[cfg(test)]
type LegacyAccountPreloadHook = Arc<dyn Fn() + Send + Sync>;

/// 基于分域带 `schemaVersion` JSON 文件与同目录原子替换的跨平台持久化端口实现。
pub struct FilePersistence {
    /// 应用数据与分桶文件根目录。
    application_support_dir: PathBuf,

    /// 应用缓存根目录。
    caches_dir: PathBuf,

    /// 预计算的 7 个分桶磁盘路径（按 `StorageBucket::index()` 索引，消除热路径路径堆分配）。
    bucket_paths: [PathBuf; 7],

    /// 预计算的 `migration.json` 路径。
    migration_marker_path: PathBuf,

    /// 预计算的 `.migration-pending.json` 路径。
    migration_pending_path: PathBuf,

    /// 预计算的 `.storage.lock` 路径。
    #[allow(dead_code)]
    lock_file_path: PathBuf,

    /// 迁移是否已达到最新版本 `MIGRATION_VERSION` 的无锁快路径标志。
    migration_completed_fast: AtomicBool,

    /// 串行化并发 `migrate()` 调用，避免在读取旧源期间持主状态锁引发死锁。
    migration_lock: Mutex<()>,

    /// 统一保护内存键值表与分桶状态更新，跨实例落盘顺序由目录文件锁进一步串行化。
    state: Mutex<FilePersistenceState>,

    /// 分桶待写结算后的弱引用观察者列表，仅在释放全部内部锁与文件锁之后派发。
    settlement_observers: Mutex<Vec<Weak<SettlementObserver>>>,

    /// 仅单测可用：在 `refresh_bucket_cache_if_stale` 读完磁盘后、发布到缓存前触发的同步拦截钩子。
    #[cfg(test)]
    after_refresh_read_hook: Mutex<Option<RefreshReadHook>>,

    /// 仅单测可用：在锁外预读旧源 `hostingAccounts` 后、获取目录锁前触发的同步拦截钩子。
    #[cfg(test)]
    after_legacy_account_preload_hook: Mutex<Option<LegacyAccountPreloadHook>>,
}

impl FilePersistence {
    /// 在指定目录上构造无旧源的跨平台文件持久化实例。
    pub fn new(application_support_dir: PathBuf, caches_dir: PathBuf) -> Arc<Self> {
        Self::with_legacy_fallback(application_support_dir, caches_dir, None, false)
    }

    /// 在指定目录上构造文件持久化实例，可附加只读旧存储兜底并选择是否立即执行一次性迁移。
    pub fn with_legacy_fallback(
        application_support_dir: PathBuf,
        caches_dir: PathBuf,
        legacy: Option<Arc<dyn PersistencePort>>,
        migrate_immediately: bool,
    ) -> Arc<Self> {
        let bucket_paths = std::array::from_fn(|index| {
            application_support_dir.join(StorageBucket::ALL[index].file_name())
        });
        let migration_marker_path = application_support_dir.join(MIGRATION_FILE_NAME);
        let migration_pending_path = application_support_dir.join(MIGRATION_PENDING_FILE_NAME);
        let lock_file_path = application_support_dir.join(STORAGE_LOCK_FILE_NAME);

        let (marker_load, migration_marker_stamp) =
            load_migration_marker_with_stamp(&migration_marker_path);

        let (completed_migration_version, migration_marker_unreadable) = match marker_load {
            MigrationMarkerLoad::Missing => (0, false),

            MigrationMarkerLoad::Completed(version) => (version, false),

            MigrationMarkerLoad::Unreadable(reason) => {
                emit_read_failure(&reason, &migration_marker_path);
                (0, true)
            }
        };

        let LoadedBuckets {
            loaded: buckets,
            unreadable: unreadable_buckets,
            stamps: bucket_stamps,
        } = load_all_buckets_by_paths(&bucket_paths);

        // 只要尚未确认完成初始迁移（即便 `migration.json` 当前不可读），仍必须按三态加载已落盘的待处理删除状态。
        let (pending_state, migration_pending_unreadable) = if completed_migration_version == 0 {
            match load_migration_pending_state_from_disk(&migration_pending_path) {
                MigrationPendingDiskLoad::Missing => (MigrationPendingState::default(), false),
                MigrationPendingDiskLoad::Loaded(state) => (state, false),
                MigrationPendingDiskLoad::Unreadable(_) => (MigrationPendingState::default(), true),
            }
        } else {
            (MigrationPendingState::default(), false)
        };

        let effective_legacy = if completed_migration_version >= MIGRATION_VERSION {
            None
        } else {
            legacy
        };

        let should_migrate = migrate_immediately
            && completed_migration_version < MIGRATION_VERSION
            && !migration_marker_unreadable
            && !migration_pending_unreadable
            && effective_legacy.is_some();

        let migration_completed_fast =
            AtomicBool::new(completed_migration_version >= MIGRATION_VERSION);

        let instance = Arc::new(Self {
            application_support_dir,
            caches_dir,
            bucket_paths,
            migration_marker_path,
            migration_pending_path,
            lock_file_path,
            migration_completed_fast,
            migration_lock: Mutex::new(()),
            state: Mutex::new(FilePersistenceState {
                buckets,
                bucket_stamps,
                bucket_epochs: [0; 7],
                unreadable_buckets,
                pending_writes: HashMap::new(),
                pending_collection_ops: HashMap::new(),
                pending_structured_ops: HashMap::new(),
                pending_disk_bases: HashMap::new(),
                pending_bucket_clears: HashMap::new(),
                pending_archive_clear: None,
                pending_host_alias_migrations_clear: None,
                pending_migration_marker_write: false,
                pending_reset_partially_completed: false,
                pending_clear_all_partially_completed: false,
                suppressed_legacy_keys: pending_state.suppressed_legacy_keys,
                suppressed_disk_bases: pending_state.suppressed_disk_bases,
                suppressed_legacy_buckets: pending_state.suppressed_legacy_buckets,
                legacy_settings_suppressed: pending_state.legacy_settings_suppressed,
                legacy_all_suppressed: false,
                pending_migration_ops: Vec::new(),
                saved_migration_pending_for_clear: None,
                completed_migration_version,
                migration_marker_stamp,
                migration_marker_unreadable,
                migration_pending_unreadable,
                migration_epoch: 0,
                legacy_fallback: effective_legacy,
            }),
            settlement_observers: Mutex::new(Vec::new()),
            #[cfg(test)]
            after_refresh_read_hook: Mutex::new(None),
            #[cfg(test)]
            after_legacy_account_preload_hook: Mutex::new(None),
        });

        if should_migrate {
            let _ = instance.migrate();
        }

        instance
    }

    /// 仅单测可用：注册或清除 `refresh_bucket_cache_if_stale` 读完磁盘后的拦截钩子。
    #[cfg(test)]
    pub(crate) fn set_after_refresh_read_hook(&self, hook: Option<RefreshReadHook>) {
        *self
            .after_refresh_read_hook
            .lock()
            .expect("refresh read hook lock poisoned") = hook;
    }

    /// 仅单测可用：注册或清除锁外预读旧源 `hostingAccounts` 后的同步拦截钩子。
    #[cfg(test)]
    pub(crate) fn set_after_legacy_account_preload_hook(
        &self,
        hook: Option<LegacyAccountPreloadHook>,
    ) {
        *self
            .after_legacy_account_preload_hook
            .lock()
            .expect("legacy account preload hook lock poisoned") = hook;
    }

    /// 当迁移达到最新版本时开启无锁快路径标志。
    fn mark_migration_completed_fast(&self, version: u32) {
        if version >= MIGRATION_VERSION {
            self.migration_completed_fast.store(true, Ordering::Release);
        }
    }

    /// 使用当前宿主系统的标准应用数据目录与缓存目录构造文件持久化实例。
    pub fn system(
        legacy: Option<Arc<dyn PersistencePort>>,
        migrate_immediately: bool,
    ) -> Arc<Self> {
        let dirs = default_storage_directories();

        Self::with_legacy_fallback(
            dirs.application_support,
            dirs.caches,
            legacy,
            migrate_immediately,
        )
    }

    /// 返回当前是否仍有尚未成功落盘、尚未清理或存在冲突的待补偿操作。
    pub fn has_pending_writes(&self) -> bool {
        let guard = self.state.lock().expect("file persistence lock poisoned");

        guard.pending_writes.values().any(|map| !map.is_empty())
            || guard
                .pending_collection_ops
                .values()
                .any(|map| !map.is_empty())
            || guard
                .pending_structured_ops
                .values()
                .any(|map| map.values().any(|queue| !queue.is_empty()))
            || !guard.pending_bucket_clears.is_empty()
            || guard.pending_archive_clear.is_some()
            || guard.pending_host_alias_migrations_clear.is_some()
            || guard.pending_migration_marker_write
            || !guard.pending_migration_ops.is_empty()
    }

    /// 返回当前是否仍有可通过重试冲刷落盘的非冲突待写项（不含仅剩已标记冲突的逐远端关联、结构化冲突队列及依附于它们的延迟迁移屏蔽项）。
    pub fn has_retryable_pending_writes(&self) -> bool {
        let guard = self.state.lock().expect("file persistence lock poisoned");

        let queue_has_non_conflicted_op = |key: &str, queue: &PendingStructuredQueue| -> bool {
            if queue.is_empty() {
                return false;
            }

            if key == PullRequestAssociations::KEY {
                queue.ops.iter().any(|op| match op {
                    super::ports::StructuredCollectionOp::PullRequestAssociation(assoc_op) => {
                        !queue.conflicted_remotes.contains(&assoc_op.remote_url)
                    }
                    _ => !queue.has_conflict,
                })
            } else {
                !queue.has_conflict
            }
        };

        let has_non_conflicted_structured = guard.pending_structured_ops.values().any(|map| {
            map.iter()
                .any(|(key, queue)| queue_has_non_conflicted_op(key, queue))
        });

        let has_retryable_migration_ops = guard.pending_migration_ops.iter().any(|op| match op {
            PendingMigrationOp::SuppressKey { key, .. }
            | PendingMigrationOp::UnsuppressKey(key) => {
                let target_bucket = StorageBucket::for_key(key);
                let only_blocked_by_conflict =
                    !guard.pending_bucket_clears.contains_key(&target_bucket)
                        && !guard
                            .pending_writes
                            .get(&target_bucket)
                            .is_some_and(|map| map.contains_key(key))
                        && !guard
                            .pending_collection_ops
                            .get(&target_bucket)
                            .is_some_and(|map| map.contains_key(key))
                        && guard
                            .pending_structured_ops
                            .get(&target_bucket)
                            .and_then(|map| map.get(key))
                            .is_some_and(|queue| {
                                !queue.is_empty() && !queue_has_non_conflicted_op(key, queue)
                            });

                !only_blocked_by_conflict
            }

            PendingMigrationOp::SuppressLegacySettings
            | PendingMigrationOp::SuppressLegacyBucket(_) => true,
        });

        guard.pending_writes.values().any(|map| !map.is_empty())
            || guard
                .pending_collection_ops
                .values()
                .any(|map| !map.is_empty())
            || has_non_conflicted_structured
            || !guard.pending_bucket_clears.is_empty()
            || guard.pending_archive_clear.is_some()
            || guard.pending_host_alias_migrations_clear.is_some()
            || guard.pending_migration_marker_write
            || has_retryable_migration_ops
    }

    /// 返回当前是否存在尚未经用户决定重试或取消的挂起重置 / 清空操作。
    pub fn has_pending_clear_decision(&self) -> bool {
        self.state
            .lock()
            .expect("file persistence lock poisoned")
            .has_any_pending_clear()
    }

    /// 在彻底释放目录锁与内部状态锁之后，清理失效弱引用并通知所有存活的分桶结算观察者。
    fn notify_settlement_observers(&self, settled_buckets: &BTreeSet<StorageBucket>) {
        if settled_buckets.is_empty() {
            return;
        }

        let live_observers: Vec<Arc<SettlementObserver>> = {
            let mut observers = self
                .settlement_observers
                .lock()
                .expect("settlement observers lock poisoned");
            let mut live = Vec::with_capacity(observers.len());

            observers.retain(|weak| {
                if let Some(strong) = weak.upgrade() {
                    live.push(strong);
                    true
                } else {
                    false
                }
            });

            live
        };

        for observer in live_observers {
            observer(settled_buckets);
        }
    }

    /// 返回指定持久化键当前是否挂起着不可自动合并的冲突操作（含所在分桶延迟清理冲突）。
    pub fn has_pending_conflict_for_key(&self, key: &str) -> bool {
        let bucket = StorageBucket::for_key(key);
        let guard = self.state.lock().expect("file persistence lock poisoned");

        has_conflicted_pending_clear(&guard, bucket)
            || guard
                .pending_structured_ops
                .get(&bucket)
                .and_then(|map| map.get(key))
                .is_some_and(|queue| queue.has_conflict)
    }

    /// 返回 `hostingAssociations` 队列中指定 `remote_url` 当前是否挂起着不可自动合并的重放冲突。
    pub fn has_pending_association_conflict_for_remote(&self, remote_url: &str) -> bool {
        let bucket = StorageBucket::HostingAccounts;
        let guard = self.state.lock().expect("file persistence lock poisoned");

        has_conflicted_pending_clear(&guard, bucket)
            || guard
                .pending_structured_ops
                .get(&bucket)
                .and_then(|map| map.get(PullRequestAssociations::KEY))
                .is_some_and(|queue| queue.has_conflict_for_remote(remote_url))
    }

    /// 仅移除 `hostingAssociations` 待写队列中属于 `remote_url` 的挂起操作与冲突记录，保留其他远端待写项并重算冲突态。
    pub fn clear_pending_association_for_remote(&self, remote_url: &str) {
        let bucket = StorageBucket::HostingAccounts;
        let key = PullRequestAssociations::KEY;

        let (needs_calibration, initial_migration_epoch) = {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            let mut changed = false;
            let mut queue_became_empty = false;

            if let Some(bucket_queues) = guard.pending_structured_ops.get_mut(&bucket) {
                if let Some(queue) = bucket_queues.get_mut(key) {
                    changed = queue.remove_association_remote(remote_url);

                    if queue.is_empty() {
                        bucket_queues.remove(key);
                        queue_became_empty = true;
                    }
                }

                if bucket_queues.is_empty() {
                    guard.pending_structured_ops.remove(&bucket);
                }
            }

            let removed_unsuppress = queue_became_empty
                && prune_orphan_unsuppress_for_key_locked(&mut guard, bucket, key);

            if removed_unsuppress && guard.completed_migration_version == 0 {
                // 延迟到完成 `.migration-pending.json` 屏蔽校准后再失效分桶缓存指纹，避免旧源数据幽灵复活。
                (true, guard.migration_epoch)
            } else {
                if changed || removed_unsuppress {
                    if !has_active_pending_clear(&guard, bucket) {
                        guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                    }

                    guard.bump_bucket_epoch(bucket);
                }

                (false, 0)
            }
        };

        if needs_calibration {
            self.calibrate_key_suppression_from_disk(bucket, key, initial_migration_epoch);
        }
    }

    /// 仅清理 `hostingAssociations` 队列中实际与磁盘冲突（含目标账号已删）及已幂等落盘的操作，
    /// 保留同一队列中尚未落盘的其他无冲突远端待写项。
    pub fn clear_conflicted_associations(&self) {
        let bucket = StorageBucket::HostingAccounts;
        let key = PullRequestAssociations::KEY;
        let path = self.bucket_path_ref(bucket);
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            let has_queue = guard
                .pending_structured_ops
                .get(&bucket)
                .and_then(|map| map.get(key))
                .is_some_and(|queue| !queue.is_empty());

            if !has_queue {
                return;
            }

            let (disk_load, verified_stamp) = load_bucket_from_disk_with_stamp(path);
            let disk_entries = match disk_load {
                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);
                    BTreeMap::new()
                }

                BucketDiskLoad::Loaded(loaded) => {
                    guard.unreadable_buckets.remove(&bucket);
                    loaded
                }

                BucketDiskLoad::Unreadable(_) => {
                    guard.unreadable_buckets.insert(bucket);
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                    return;
                }
            };

            let current_ops = guard
                .pending_structured_ops
                .get(&bucket)
                .and_then(|map| map.get(key))
                .map(|queue| queue.ops.clone())
                .unwrap_or_default();

            let active_accounts = self.resolve_effective_active_accounts_locked(
                &mut guard,
                &disk_entries,
                false,
                legacy_accounts.as_ref(),
            );

            let Some(kept_ops) = keep_unconflicted_pending_association_ops(
                &disk_entries,
                &current_ops,
                Some(&active_accounts),
            ) else {
                return;
            };

            let mut queue_became_empty = false;

            if let Some(bucket_queues) = guard.pending_structured_ops.get_mut(&bucket) {
                if kept_ops.is_empty() {
                    bucket_queues.remove(key);
                    queue_became_empty = true;
                } else {
                    bucket_queues.insert(
                        key.to_owned(),
                        PendingStructuredQueue {
                            ops: kept_ops,
                            has_conflict: false,
                            conflicted_remotes: HashSet::new(),
                        },
                    );
                }

                if bucket_queues.is_empty() {
                    guard.pending_structured_ops.remove(&bucket);
                }
            }

            let removed_unsuppress = queue_became_empty
                && prune_orphan_unsuppress_for_key_locked(&mut guard, bucket, key);

            if removed_unsuppress
                && guard.completed_migration_version == 0
                && !pending_migration_ops_has_key(&guard.pending_migration_ops, key)
            {
                match load_migration_pending_state_from_disk(self.migration_pending_path_ref()) {
                    MigrationPendingDiskLoad::Missing => {
                        guard.migration_pending_unreadable = false;
                        let empty = MigrationPendingState::default();
                        apply_key_suppression_calibration_from_disk_locked(&mut guard, key, &empty);
                    }

                    MigrationPendingDiskLoad::Loaded(disk_state) => {
                        guard.migration_pending_unreadable = false;
                        apply_key_suppression_calibration_from_disk_locked(
                            &mut guard,
                            key,
                            &disk_state,
                        );
                    }

                    MigrationPendingDiskLoad::Unreadable(_) => {
                        guard.migration_pending_unreadable = true;
                    }
                }
            }

            if !has_active_pending_clear(&guard, bucket) {
                apply_disk_bucket_with_local_overlay(
                    &mut guard,
                    bucket,
                    disk_entries,
                    Some(&active_accounts),
                );
                guard.set_bucket_stamp(bucket, verified_stamp);
            }

            guard.bump_bucket_epoch(bucket);
        });

        if locked.is_err() {
            let (needs_calibration, initial_migration_epoch) = {
                let mut guard = self.state.lock().expect("file persistence lock poisoned");

                if guard.unreadable_buckets.contains(&bucket) {
                    return;
                }

                let mut changed = false;
                let mut queue_became_empty = false;

                if let Some(bucket_queues) = guard.pending_structured_ops.get_mut(&bucket) {
                    if let Some(queue) = bucket_queues.get_mut(key) {
                        let conflicted = queue.conflicted_remotes.clone();

                        if !conflicted.is_empty() {
                            queue.ops.retain(|op| {
                                !matches!(
                                    op,
                                    super::ports::StructuredCollectionOp::PullRequestAssociation(
                                        assoc_op
                                    ) if conflicted.contains(&assoc_op.remote_url)
                                )
                            });
                            queue.conflicted_remotes.clear();
                            queue.has_conflict = false;
                            changed = true;
                        }

                        if queue.is_empty() {
                            bucket_queues.remove(key);
                            queue_became_empty = true;
                        }
                    }

                    if bucket_queues.is_empty() {
                        guard.pending_structured_ops.remove(&bucket);
                    }
                }

                let removed_unsuppress = queue_became_empty
                    && prune_orphan_unsuppress_for_key_locked(&mut guard, bucket, key);

                if removed_unsuppress && guard.completed_migration_version == 0 {
                    (true, guard.migration_epoch)
                } else {
                    if changed || removed_unsuppress {
                        if !has_active_pending_clear(&guard, bucket) {
                            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                        }

                        guard.bump_bucket_epoch(bucket);
                    }

                    (false, 0)
                }
            };

            if needs_calibration {
                self.calibrate_key_suppression_from_disk(bucket, key, initial_migration_epoch);
            }
        }
    }

    /// 显式丢弃指定键挂起的待补偿操作与冲突记录，并使对应分桶缓存指纹失效以便立即同步磁盘最新状态。
    pub fn clear_pending_state_for_key(&self, key: &str) {
        let bucket = StorageBucket::for_key(key);

        let (removed_migration_ops, initial_migration_epoch) = {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if let Some(map) = guard.pending_writes.get_mut(&bucket) {
                map.remove(key);

                if map.is_empty() {
                    guard.pending_writes.remove(&bucket);
                }
            }

            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
            remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);

            let before_len = guard.pending_migration_ops.len();
            guard.pending_migration_ops.retain(|op| {
                !matches!(
                    op,
                    PendingMigrationOp::SuppressKey { key: op_key, .. }
                        | PendingMigrationOp::UnsuppressKey(op_key)
                        if op_key == key
                )
            });
            let removed = guard.pending_migration_ops.len() != before_len;

            prune_pending_disk_bases(&mut guard, bucket);

            if removed {
                // 延迟到完成 `.migration-pending.json` 校准后再失效分桶缓存指纹，
                // 避免锁外只读刷新并发介入干扰校验窗口。
                guard.bump_migration_epoch();
                (true, guard.migration_epoch)
            } else {
                if !has_active_pending_clear(&guard, bucket) {
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                }

                guard.bump_bucket_epoch(bucket);
                (false, 0)
            }
        };

        if removed_migration_ops {
            self.calibrate_key_suppression_from_disk(bucket, key, initial_migration_epoch);
        }
    }

    /// 在未迁移态丢弃单键迁移屏蔽增量后，按 `migration_epoch` 乐观重试从磁盘 `.migration-pending.json`
    /// 重新校准该键的内存屏蔽状态（重试耗尽时持锁兜底读取），最后再失效分桶缓存指纹并推进分桶代次。
    fn calibrate_key_suppression_from_disk(
        &self,
        bucket: StorageBucket,
        key: &str,
        initial_migration_epoch: u64,
    ) {
        let pending_path = self.migration_pending_path_ref();
        let mut observed_migration_epoch = initial_migration_epoch;
        let mut calibrated = false;

        for _ in 0..MAX_CONSISTENT_READ_ATTEMPTS {
            let disk_load = load_migration_pending_state_from_disk(pending_path);
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version != 0
                || pending_migration_ops_has_key(&guard.pending_migration_ops, key)
            {
                if !has_active_pending_clear(&guard, bucket) {
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
                }

                guard.bump_bucket_epoch(bucket);
                calibrated = true;
                break;
            }

            if guard.migration_epoch != observed_migration_epoch {
                observed_migration_epoch = guard.migration_epoch;
                continue;
            }

            match disk_load {
                MigrationPendingDiskLoad::Missing => {
                    guard.migration_pending_unreadable = false;
                    let empty = MigrationPendingState::default();
                    apply_key_suppression_calibration_from_disk_locked(&mut guard, key, &empty);
                }

                MigrationPendingDiskLoad::Loaded(disk_state) => {
                    guard.migration_pending_unreadable = false;
                    apply_key_suppression_calibration_from_disk_locked(
                        &mut guard,
                        key,
                        &disk_state,
                    );
                }

                MigrationPendingDiskLoad::Unreadable(_) => {
                    guard.migration_pending_unreadable = true;
                }
            }

            if !has_active_pending_clear(&guard, bucket) {
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
            }

            guard.bump_bucket_epoch(bucket);
            calibrated = true;
            break;
        }

        if !calibrated {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version == 0
                && !pending_migration_ops_has_key(&guard.pending_migration_ops, key)
            {
                match load_migration_pending_state_from_disk(pending_path) {
                    MigrationPendingDiskLoad::Missing => {
                        guard.migration_pending_unreadable = false;
                        let empty = MigrationPendingState::default();
                        apply_key_suppression_calibration_from_disk_locked(&mut guard, key, &empty);
                    }

                    MigrationPendingDiskLoad::Loaded(disk_state) => {
                        guard.migration_pending_unreadable = false;
                        apply_key_suppression_calibration_from_disk_locked(
                            &mut guard,
                            key,
                            &disk_state,
                        );
                    }

                    MigrationPendingDiskLoad::Unreadable(_) => {
                        guard.migration_pending_unreadable = true;
                    }
                }
            }

            if !has_active_pending_clear(&guard, bucket) {
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
            }

            guard.bump_bucket_epoch(bucket);
        }
    }

    /// 返回目标清理范围内是否已存在因并发新数据而转为冲突态的挂起清理。
    pub fn has_conflicted_pending_clear(&self, keeping_data: bool) -> bool {
        let guard = self.state.lock().expect("file persistence lock poisoned");

        let bucket_conflicted = StorageBucket::ALL.into_iter().any(|bucket| {
            if keeping_data && bucket.is_user_data() {
                return false;
            }

            has_conflicted_pending_clear(&guard, bucket)
        });

        bucket_conflicted
            || (!keeping_data
                && (matches!(
                    guard.pending_archive_clear,
                    Some(PendingArchiveClear::Conflicted)
                ) || matches!(
                    guard.pending_host_alias_migrations_clear,
                    Some(PendingClearBaseline::Conflicted)
                )))
    }

    /// 返回目标清理范围在挂起期间是否已实际删除或改动过磁盘文件（跨连续重试保持单调粘性）。
    pub fn has_partially_completed_pending_clear(&self, keeping_data: bool) -> bool {
        let guard = self.state.lock().expect("file persistence lock poisoned");

        if keeping_data {
            guard.pending_reset_partially_completed
        } else {
            guard.pending_clear_all_partially_completed || guard.pending_reset_partially_completed
        }
    }

    /// 返回当前是否已完成存量数据迁移。
    pub fn is_migrated(&self) -> bool {
        if self.migration_completed_fast.load(Ordering::Acquire) {
            return true;
        }

        let guard = self.state.lock().expect("file persistence lock poisoned");

        guard.completed_migration_version >= MIGRATION_VERSION
            || (guard.legacy_fallback.is_none() && guard.completed_migration_version >= 1)
    }

    /// 返回指定分桶对应的磁盘文件路径。
    pub fn bucket_path(&self, bucket: StorageBucket) -> PathBuf {
        self.bucket_paths[bucket.index()].clone()
    }

    /// 零分配返回预计算的分桶磁盘路径引用。
    fn bucket_path_ref(&self, bucket: StorageBucket) -> &Path {
        &self.bucket_paths[bucket.index()]
    }

    /// 返回迁移完成标记文件的磁盘路径。
    pub fn migration_marker_path(&self) -> PathBuf {
        self.migration_marker_path.clone()
    }

    /// 零分配返回预计算的迁移完成标记文件路径引用。
    fn migration_marker_path_ref(&self) -> &Path {
        &self.migration_marker_path
    }

    /// 零分配返回预计算的迁移前待处理删除屏蔽状态文件路径引用。
    fn migration_pending_path_ref(&self) -> &Path {
        &self.migration_pending_path
    }
}

impl PersistencePort for FilePersistence {
    fn application_support_directory(&self) -> PathBuf {
        self.application_support_dir.clone()
    }

    fn caches_directory(&self) -> PathBuf {
        self.caches_dir.clone()
    }

    fn bool(&self, key: &str) -> Option<bool> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Bool(v) => Some(*v),
                _ => None,
            },
            |legacy| legacy.bool(key),
        )
    }

    fn integer(&self, key: &str) -> Option<i64> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Integer(v) => Some(*v),
                _ => None,
            },
            |legacy| legacy.integer(key),
        )
    }

    fn double(&self, key: &str) -> Option<f64> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Double(v) => Some(*v),
                MemoryValue::Integer(v) => Some(*v as f64),
                _ => None,
            },
            |legacy| legacy.double(key),
        )
    }

    fn string(&self, key: &str) -> Option<String> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::String(v) => Some(v.clone()),
                _ => None,
            },
            |legacy| legacy.string(key),
        )
    }

    fn string_array(&self, key: &str) -> Option<Vec<String>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::StringArray(v) => Some(v.clone()),
                _ => None,
            },
            |legacy| legacy.string_array(key),
        )
    }

    fn data(&self, key: &str) -> Option<Vec<u8>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Data { raw_bytes, .. } => Some(raw_bytes.clone()),
                _ => None,
            },
            |legacy| legacy.data(key),
        )
    }

    fn data_load_state(&self, key: &str) -> DataLoadState {
        let bucket = StorageBucket::for_key(key);

        if self.migration_completed_fast.load(Ordering::Acquire) {
            let disk_stamp =
                CachedBucketStamp::from_disk_stamp(read_file_stamp(self.bucket_path_ref(bucket)));

            {
                let guard = self.state.lock().expect("file persistence lock poisoned");

                if has_active_pending_clear(&guard, bucket)
                    || key_has_unconflicted_local_pending(&guard, bucket, key)
                    || guard.bucket_stamp(bucket) == disk_stamp
                {
                    if guard.unreadable_buckets.contains(&bucket) {
                        return DataLoadState::Unusable;
                    }

                    return match guard.buckets.get(&bucket).and_then(|map| map.get(key)) {
                        None => DataLoadState::Missing,
                        Some(MemoryValue::Data { raw_bytes, .. }) => {
                            DataLoadState::Bytes(raw_bytes.clone())
                        }
                        Some(_) => DataLoadState::Unusable,
                    };
                }
            }

            self.refresh_bucket_cache_if_stale(bucket);

            let guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.unreadable_buckets.contains(&bucket) {
                return DataLoadState::Unusable;
            }

            return match guard.buckets.get(&bucket).and_then(|map| map.get(key)) {
                None => DataLoadState::Missing,
                Some(MemoryValue::Data { raw_bytes, .. }) => {
                    DataLoadState::Bytes(raw_bytes.clone())
                }
                Some(_) => DataLoadState::Unusable,
            };
        }

        self.refresh_migration_state_readonly();
        self.refresh_bucket_cache_if_stale(bucket);

        let legacy = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            // 1. 目标分桶自身损坏或不可读时，直接保护返回不可用。
            if guard.unreadable_buckets.contains(&bucket) {
                return DataLoadState::Unusable;
            }

            // 2. 分桶完好且已包含该键时，直接按新存储键状态返回，不受损坏的 `migration.json` 干扰。
            if let Some(value) = guard.buckets.get(&bucket).and_then(|map| map.get(key)) {
                return match value {
                    MemoryValue::Data { raw_bytes, .. } => DataLoadState::Bytes(raw_bytes.clone()),
                    _ => DataLoadState::Unusable,
                };
            }

            // 3. 本地挂起队列已将该键置空且尚未落盘时，直接返回缺失，不回退读取旧源。
            if key_has_unconflicted_local_pending(&guard, bucket, key) {
                return DataLoadState::Missing;
            }

            // 4. 分桶不含该键且仍依赖未迁移旧源时，若迁移标记或待处理删除屏蔽文件不可读，无法安全确认旧源，返回不可用。
            if guard.completed_migration_version == 0
                && guard.legacy_fallback.is_some()
                && (guard.migration_marker_unreadable || guard.migration_pending_unreadable)
            {
                return DataLoadState::Unusable;
            }

            if !is_legacy_fallback_allowed_for(&guard, bucket, key) {
                return DataLoadState::Missing;
            }

            guard.legacy_fallback.clone()
        };

        legacy.map_or(DataLoadState::Missing, |port| port.data_load_state(key))
    }

    fn date(&self, key: &str) -> Option<f64> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::Date(v) => Some(*v),
                _ => None,
            },
            |legacy| legacy.date(key),
        )
    }

    fn string_pairs(&self, key: &str) -> Option<Vec<Vec<String>>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::StringPairs(v) => Some(v.clone()),
                _ => None,
            },
            |legacy| legacy.string_pairs(key),
        )
    }

    fn string_dictionary(&self, key: &str) -> Option<HashMap<String, String>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::StringDictionary(v) => {
                    Some(v.iter().map(|(k, val)| (k.clone(), val.clone())).collect())
                }
                _ => None,
            },
            |legacy| legacy.string_dictionary(key),
        )
    }

    fn integer_dictionary(&self, key: &str) -> Option<HashMap<String, i64>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::IntegerDictionary(v) => {
                    Some(v.iter().map(|(k, val)| (k.clone(), *val)).collect())
                }
                _ => None,
            },
            |legacy| legacy.integer_dictionary(key),
        )
    }

    fn double_dictionary(&self, key: &str) -> Option<HashMap<String, f64>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::DoubleDictionary(v) => {
                    Some(v.iter().map(|(k, val)| (k.clone(), *val)).collect())
                }
                _ => None,
            },
            |legacy| legacy.double_dictionary(key),
        )
    }

    fn nested_double_dictionary(&self, key: &str) -> Option<HashMap<String, HashMap<String, f64>>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::NestedDoubleDictionary(v) => Some(
                    v.iter()
                        .map(|(outer_k, inner)| {
                            (
                                outer_k.clone(),
                                inner.iter().map(|(k, val)| (k.clone(), *val)).collect(),
                            )
                        })
                        .collect(),
                ),
                _ => None,
            },
            |legacy| legacy.nested_double_dictionary(key),
        )
    }

    fn nested_string_dictionary(
        &self,
        key: &str,
    ) -> Option<HashMap<String, HashMap<String, String>>> {
        self.read_value(
            key,
            |value| match value {
                MemoryValue::NestedStringDictionary(v) => Some(
                    v.iter()
                        .map(|(outer_k, inner)| {
                            (
                                outer_k.clone(),
                                inner
                                    .iter()
                                    .map(|(k, val)| (k.clone(), val.clone()))
                                    .collect(),
                            )
                        })
                        .collect(),
                ),
                _ => None,
            },
            |legacy| legacy.nested_string_dictionary(key),
        )
    }

    fn set_bool(&self, key: &str, value: bool) {
        let _ = self.write_value(key, MemoryValue::Bool(value));
    }

    fn set_integer(&self, key: &str, value: i64) {
        let _ = self.write_value(key, MemoryValue::Integer(value));
    }

    fn set_double(&self, key: &str, value: f64) {
        if !value.is_finite() {
            return;
        }

        let _ = self.write_value(key, MemoryValue::Double(value));
    }

    fn set_string(&self, key: &str, value: String) {
        let _ = self.write_value(key, MemoryValue::String(value));
    }

    fn set_string_array(&self, key: &str, value: Vec<String>) {
        let _ = self.write_value(key, MemoryValue::StringArray(value));
    }

    fn set_data(&self, key: &str, value: Vec<u8>) {
        let _ = self.write_value(key, MemoryValue::from_raw_data(value));
    }

    fn set_date(&self, key: &str, value: f64) {
        let _ = self.set_date_with_disposition(key, value);
    }

    fn set_date_with_disposition(&self, key: &str, value: f64) -> PersistenceDisposition {
        if !value.is_finite() {
            return PersistenceDisposition::Unchanged;
        }

        self.write_value(key, MemoryValue::Date(value))
    }

    fn set_monotonic_max_date_with_disposition(
        &self,
        key: &str,
        value: f64,
    ) -> PersistenceDisposition {
        if !value.is_finite() {
            return PersistenceDisposition::Unchanged;
        }

        self.write_monotonic_max_date(key, value)
    }

    fn set_string_pairs(&self, key: &str, value: Vec<Vec<String>>) {
        let _ = self.write_value(key, MemoryValue::StringPairs(value));
    }

    fn set_string_dictionary(&self, key: &str, value: HashMap<String, String>) {
        let _ = self.write_value(
            key,
            MemoryValue::StringDictionary(value.into_iter().collect()),
        );
    }

    fn set_integer_dictionary(&self, key: &str, value: HashMap<String, i64>) {
        let _ = self.write_value(
            key,
            MemoryValue::IntegerDictionary(value.into_iter().collect()),
        );
    }

    fn set_double_dictionary(&self, key: &str, value: HashMap<String, f64>) {
        let _ = self.write_value(
            key,
            MemoryValue::DoubleDictionary(filter_finite_double_map(value)),
        );
    }

    fn set_nested_double_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, f64>>,
    ) {
        let _ = self.write_value(
            key,
            MemoryValue::NestedDoubleDictionary(filter_finite_nested_double_map(value)),
        );
    }

    fn set_nested_string_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, String>>,
    ) {
        let sorted = value
            .into_iter()
            .map(|(outer_k, inner)| (outer_k, inner.into_iter().collect()))
            .collect();

        let _ = self.write_value(key, MemoryValue::NestedStringDictionary(sorted));
    }

    fn remove_object(&self, key: &str) {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path_ref(bucket);
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

            if guard.pending_bucket_clears.contains_key(&bucket) {
                remove_object_pending_locked(&mut guard, bucket, key);
                return false;
            }

            let had_pending = bucket_writes::bucket_has_pending_queues(&guard, bucket);

            let (disk_load, verified_stamp) = self.load_bucket_for_write_locked(bucket);

            match disk_load {
                BucketDiskLoad::Unreadable(reason) => {
                    self.remove_object_unreadable_locked(&mut guard, bucket, key, path, &reason);
                    false
                }

                BucketDiskLoad::Missing => {
                    let settled = self.remove_object_missing_locked(
                        &mut guard,
                        bucket,
                        key,
                        path,
                        false,
                        legacy_accounts.as_ref(),
                    );
                    had_pending && settled
                }

                BucketDiskLoad::Loaded(disk_entries) => {
                    let settled = self.remove_object_loaded_locked(
                        &mut guard,
                        bucket,
                        key,
                        path,
                        disk_entries,
                        verified_stamp,
                        legacy_accounts.as_ref(),
                    );
                    had_pending && settled
                }
            }
        });

        match locked {
            Ok(settled_pending) => {
                if settled_pending {
                    self.notify_settlement_observers(&BTreeSet::from([bucket]));
                }
            }

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), path);
                self.remove_object_unlocked_fallback(bucket, key);
            }
        }
    }

    fn try_update_data(
        &self,
        key: &str,
        transactional: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
    ) -> DataUpdateStatus {
        self.try_update_data_with_settle(key, transactional, mutator, &mut |_| {})
    }

    fn try_update_data_with_settle(
        &self,
        key: &str,
        transactional: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
        on_settled: &mut dyn FnMut(DataUpdateStatus),
    ) -> DataUpdateStatus {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path_ref(bucket);
        let legacy_bytes = self.preload_legacy_data_bytes_unlocked(bucket, key);
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let (status, settled_pending) = self.try_update_data_locked(
                key,
                bucket,
                path,
                transactional,
                legacy_bytes.as_deref(),
                legacy_accounts.as_ref(),
                mutator,
            );
            on_settled(status);
            (status, settled_pending)
        });

        match locked {
            Ok((status, settled_pending)) => {
                if settled_pending {
                    self.notify_settlement_observers(&BTreeSet::from([bucket]));
                }

                status
            }

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), path);
                let status = self.try_update_data_unlocked_fallback(
                    key,
                    bucket,
                    path,
                    transactional,
                    legacy_bytes.as_deref(),
                    mutator,
                );
                on_settled(status);
                status
            }
        }
    }

    fn try_update_data_pair_with_settle(
        &self,
        primary_key: &str,
        secondary_key: &str,
        transactional: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> DataPairMutationDecision,
        on_settled: &mut dyn FnMut(DataUpdateStatus),
    ) -> DataUpdateStatus {
        let bucket = StorageBucket::for_key(primary_key);
        debug_assert_eq!(
            bucket,
            StorageBucket::for_key(secondary_key),
            "try_update_data_pair_with_settle requires keys in the same storage bucket"
        );

        let path = self.bucket_path_ref(bucket);
        let primary_legacy = self.preload_legacy_data_bytes_unlocked(bucket, primary_key);
        let secondary_legacy = self.preload_legacy_data_bytes_unlocked(bucket, secondary_key);
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let (status, settled_pending) = self.try_update_data_pair_locked(
                primary_key,
                secondary_key,
                bucket,
                path,
                transactional,
                primary_legacy.as_deref(),
                secondary_legacy.as_deref(),
                legacy_accounts.as_ref(),
                mutator,
            );
            on_settled(status);
            (status, settled_pending)
        });

        match locked {
            Ok((status, settled_pending)) => {
                if settled_pending {
                    self.notify_settlement_observers(&BTreeSet::from([bucket]));
                }

                status
            }

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), path);
                let status = self.try_update_data_pair_unlocked_fallback(
                    primary_key,
                    secondary_key,
                    bucket,
                    path,
                    transactional,
                    primary_legacy.as_deref(),
                    secondary_legacy.as_deref(),
                    mutator,
                );
                on_settled(status);
                status
            }
        }
    }

    fn try_update_structured_data_with_options(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path_ref(bucket);
        let legacy_bytes = self.preload_legacy_data_bytes_unlocked(bucket, key);
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            self.try_update_structured_data_locked(
                key,
                bucket,
                path,
                allow_pending_queue,
                legacy_bytes.as_deref(),
                legacy_accounts.as_ref(),
                mutator,
            )
        });

        match locked {
            Ok((status, settled_pending)) => {
                if settled_pending {
                    self.notify_settlement_observers(&BTreeSet::from([bucket]));
                }

                status
            }

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), path);
                self.try_update_structured_data_unlocked_fallback(
                    key,
                    bucket,
                    path,
                    allow_pending_queue,
                    legacy_bytes.as_deref(),
                    mutator,
                )
            }
        }
    }

    fn try_update_pull_request_association(
        &self,
        remote_url: &str,
        supersede_remote_conflict: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        let bucket = StorageBucket::HostingAccounts;
        let path = self.bucket_path_ref(bucket);
        let legacy_assoc =
            self.preload_legacy_data_bytes_unlocked(bucket, PullRequestAssociations::KEY);
        let legacy_accounts = self.preload_legacy_hosting_accounts_unlocked(bucket);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            self.try_update_pull_request_association_locked(
                remote_url,
                supersede_remote_conflict,
                bucket,
                path,
                legacy_assoc.as_deref(),
                legacy_accounts.as_ref(),
                mutator,
            )
        });

        match locked {
            Ok((status, settled_pending)) => {
                if settled_pending {
                    self.notify_settlement_observers(&BTreeSet::from([bucket]));
                }

                status
            }

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), path);
                self.try_update_pull_request_association_unlocked_fallback(
                    remote_url,
                    supersede_remote_conflict,
                    bucket,
                    path,
                    legacy_assoc.as_deref(),
                    legacy_accounts.as_ref(),
                    mutator,
                )
            }
        }
    }

    fn has_pending_conflict(&self, key: &str) -> bool {
        self.has_pending_conflict_for_key(key)
    }

    fn has_pending_association_conflict_for_remote(&self, remote_url: &str) -> bool {
        self.has_pending_association_conflict_for_remote(remote_url)
    }

    fn clear_pending_for_key(&self, key: &str) {
        self.clear_pending_state_for_key(key);
    }

    fn clear_pending_association_for_remote(&self, remote_url: &str) {
        self.clear_pending_association_for_remote(remote_url);
    }

    fn clear_conflicted_associations(&self) {
        self.clear_conflicted_associations();
    }

    fn set_string_set_member(&self, key: &str, member: &str, present: bool) {
        let _ = self.execute_collection_op(
            key,
            CollectionOp::StringSetMember {
                member: member.to_owned(),
                present,
            },
        );
    }

    fn set_string_dictionary_entry(&self, key: &str, entry_key: &str, value: Option<String>) {
        let _ = self.execute_collection_op(
            key,
            CollectionOp::StringDictEntry {
                entry_key: entry_key.to_owned(),
                value,
            },
        );
    }

    fn take_string_dictionary_entry(&self, key: &str, entry_key: &str) -> Option<String> {
        self.execute_collection_op(
            key,
            CollectionOp::TakeStringDictEntry {
                entry_key: entry_key.to_owned(),
            },
        )
        .taken_string
    }

    fn set_integer_dictionary_entry(&self, key: &str, entry_key: &str, value: Option<i64>) {
        let _ = self.execute_collection_op(
            key,
            CollectionOp::IntegerDictEntry {
                entry_key: entry_key.to_owned(),
                value,
            },
        );
    }

    fn set_double_dictionary_entry(&self, key: &str, entry_key: &str, value: Option<f64>) {
        if matches!(value, Some(v) if !v.is_finite()) {
            return;
        }

        let _ = self.execute_collection_op(
            key,
            CollectionOp::DoubleDictEntry {
                entry_key: entry_key.to_owned(),
                value,
                monotonic_max: false,
            },
        );
    }

    fn set_monotonic_max_double_dictionary_entry(&self, key: &str, entry_key: &str, value: f64) {
        if !value.is_finite() {
            return;
        }

        let _ = self.execute_collection_op(
            key,
            CollectionOp::DoubleDictEntry {
                entry_key: entry_key.to_owned(),
                value: Some(value),
                monotonic_max: true,
            },
        );
    }

    fn set_nested_double_dictionary_entry(
        &self,
        key: &str,
        outer_key: &str,
        inner_key: &str,
        value: Option<f64>,
    ) {
        if matches!(value, Some(v) if !v.is_finite()) {
            return;
        }

        let _ = self.execute_collection_op(
            key,
            CollectionOp::NestedDoubleDictEntry {
                outer_key: outer_key.to_owned(),
                inner_key: inner_key.to_owned(),
                value,
                monotonic_max: false,
            },
        );
    }

    fn set_monotonic_max_nested_double_dictionary_entry(
        &self,
        key: &str,
        outer_key: &str,
        inner_key: &str,
        value: f64,
    ) {
        if !value.is_finite() {
            return;
        }

        let _ = self.execute_collection_op(
            key,
            CollectionOp::NestedDoubleDictEntry {
                outer_key: outer_key.to_owned(),
                inner_key: inner_key.to_owned(),
                value: Some(value),
                monotonic_max: true,
            },
        );
    }

    fn set_nested_string_dictionary_entry(
        &self,
        key: &str,
        entry_key: &str,
        value: Option<HashMap<String, String>>,
    ) {
        let _ = self.execute_collection_op(
            key,
            CollectionOp::NestedStringDictEntry {
                entry_key: entry_key.to_owned(),
                value: value.map(|map| map.into_iter().collect()),
                only_if_absent: false,
            },
        );
    }

    fn insert_nested_string_dictionary_entry_if_absent(
        &self,
        key: &str,
        entry_key: &str,
        value: HashMap<String, String>,
    ) -> bool {
        self.execute_collection_op(
            key,
            CollectionOp::NestedStringDictEntry {
                entry_key: entry_key.to_owned(),
                value: Some(value.into_iter().collect()),
                only_if_absent: true,
            },
        )
        .inserted
    }

    fn uses_file_storage(&self) -> bool {
        true
    }

    fn update_string_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>,
    ) -> crate::engine::ports::DictionaryUpdateStatus {
        self.execute_dictionary_update_with_status(
            key,
            allow_pending_queue,
            DictUpdateKind::String(mutator),
        )
    }

    fn update_integer_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>,
    ) -> crate::engine::ports::DictionaryUpdateStatus {
        self.execute_dictionary_update_with_status(
            key,
            allow_pending_queue,
            DictUpdateKind::Integer(mutator),
        )
    }

    fn update_double_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>,
    ) -> crate::engine::ports::DictionaryUpdateStatus {
        self.execute_dictionary_update_with_status(
            key,
            allow_pending_queue,
            DictUpdateKind::Double(mutator),
        )
    }

    fn update_nested_double_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: NestedDoubleMapMutator<'_>,
    ) -> crate::engine::ports::DictionaryUpdateStatus {
        self.execute_dictionary_update_with_status(
            key,
            allow_pending_queue,
            DictUpdateKind::NestedDouble(mutator),
        )
    }

    fn update_nested_string_dictionary_with_status(
        &self,
        key: &str,
        allow_pending_queue: bool,
        mutator: NestedStringMapMutator<'_>,
    ) -> crate::engine::ports::DictionaryUpdateStatus {
        self.execute_dictionary_update_with_status(
            key,
            allow_pending_queue,
            DictUpdateKind::NestedString(mutator),
        )
    }

    fn register_settlement_observer(&self, observer: Weak<SettlementObserver>) {
        let mut observers = self
            .settlement_observers
            .lock()
            .expect("settlement observers lock poisoned");
        observers.retain(|existing| existing.strong_count() > 0);
        observers.push(observer);
    }
}

/// 对指定路径执行三点指纹一致性快照读取，供同引擎内其他持久化锚点复用。
pub(crate) fn read_consistent_file_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match snapshot::read_consistent_file_snapshot(path) {
        ConsistentFileSnapshot::Missing => Ok(None),
        ConsistentFileSnapshot::Verified { bytes, .. } => Ok(Some(bytes)),
        ConsistentFileSnapshot::Unstable { .. } => Err("unstable_snapshot".to_owned()),
        ConsistentFileSnapshot::IoError(reason) => Err(reason),
    }
}

/// 当指定键的全部待写队列已清空时，移除未迁移态下该键遗留的孤儿 `UnsuppressKey` 迁移操作，
/// 并返回是否实际移除了迁移增量，供调用方从 `.migration-pending.json` 重新校准内存屏蔽表。
fn prune_orphan_unsuppress_for_key_locked(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) -> bool {
    let still_pending = guard
        .pending_writes
        .get(&bucket)
        .is_some_and(|map| map.contains_key(key))
        || guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|map| map.contains_key(key))
        || guard
            .pending_structured_ops
            .get(&bucket)
            .and_then(|map| map.get(key))
            .is_some_and(|queue| !queue.is_empty());

    if still_pending {
        return false;
    }

    let before = guard.pending_migration_ops.len();
    guard
        .pending_migration_ops
        .retain(|op| !matches!(op, PendingMigrationOp::UnsuppressKey(op_key) if op_key == key));

    if guard.pending_migration_ops.len() != before {
        guard.bump_migration_epoch();
        true
    } else {
        false
    }
}

/// 判断待补偿迁移操作队列中是否存在针对指定键的屏蔽或取消屏蔽操作。
fn pending_migration_ops_has_key(ops: &[PendingMigrationOp], key: &str) -> bool {
    ops.iter().any(|op| {
        matches!(
            op,
            PendingMigrationOp::SuppressKey { key: op_key, .. }
                | PendingMigrationOp::UnsuppressKey(op_key)
                if op_key == key
        )
    })
}

/// 在持锁且确认无并发新入队操作后，按磁盘 `.migration-pending.json` 状态校准单键的内存屏蔽视图。
fn apply_key_suppression_calibration_from_disk_locked(
    guard: &mut FilePersistenceState,
    key: &str,
    disk_state: &MigrationPendingState,
) {
    if disk_state.suppressed_legacy_keys.contains(key) {
        guard.suppressed_legacy_keys.insert(key.to_owned());
        guard.suppressed_disk_bases.insert(
            key.to_owned(),
            disk_state
                .suppressed_disk_bases
                .get(key)
                .cloned()
                .unwrap_or(None),
        );
    } else {
        guard.suppressed_legacy_keys.remove(key);
        guard.suppressed_disk_bases.remove(key);
    }

    guard.bump_migration_epoch();
}
