//! 跨平台结构化文件持久化端口与存量 `UserDefaults` 一次性平滑迁移引擎。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::engine::bookmarks::json_nesting_depth_within;
use crate::foundation::{DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic};

use super::ports::{
    DataLoadState, DataMutationDecision, DataUpdateStatus, NestedDoubleMapMutator,
    NestedStringMapMutator, PersistencePort, RawDataEntry, StructuredCollectionOp,
    StructuredMutationDecision,
};

pub mod migrator;
pub mod paths;
mod structured_replay;
pub mod wire;

#[cfg(test)]
mod consistency_tests;

#[cfg(test)]
mod recovery_conflict_tests;

#[cfg(test)]
mod tests;

pub use paths::{
    StorageDirectories, StoragePlatform, current_storage_platform, default_storage_directories,
    resolve_storage_directories_for,
};
pub use wire::{
    MIGRATION_FILE_NAME, MIGRATION_VERSION, PersistedValue, STORAGE_SCHEMA_VERSION, StorageBucket,
};

use migrator::{
    WORKING_COPY_DOUBLE_CLICK_ACTION_KEY, extract_legacy_snapshot, extract_v2_double_click_action,
    filter_finite_double_map, filter_finite_nested_double_map, is_valid_double_click_action,
};
use structured_replay::{
    PendingStructuredQueue, StructuredBucketReplayPlan, plan_structured_ops_replay_for_bucket,
};
use wire::{
    MIGRATION_PENDING_FILE_NAME, MemoryValue, MigrationPendingState, STORAGE_LOCK_FILE_NAME,
    atomic_write_storage_file, decode_bucket_memory, decode_bucket_persisted,
    decode_migration_marker, decode_migration_pending, encode_bucket_map, encode_migration_marker,
    encode_migration_pending, memory_map_to_persisted, persisted_values_semantically_equal,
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

/// 范围化重试挂起重置或清空操作后的结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClearRetryOutcome {
    /// 目标范围内的全部待清理分桶、归档与迁移状态均已彻底清理完成。
    Succeeded,

    /// 因目录锁占用、文件删除 I/O 阻塞等暂时性故障尚未完成，可继续重试。
    TransientFailure,

    /// 目标范围内检测到并发新写入导致时间线基准偏离或基准不可验证，已拒绝自动清除未知新数据。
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

    /// 磁盘原始目标键快照（用于写盘失败时登记并发检测基线）。
    raw_disk_entry: Option<MemoryValue>,

    /// 是否存在实际重放的待写或基线匹配清理。
    replayed: bool,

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

/// 单个分桶延迟清理操作在发起时刻捕获的磁盘时间线基准状态机。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingBucketClear {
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

/// `clear_all()` 延迟清理归档与 `.migration-pending.json` 在发起时刻捕获的磁盘时间线基准状态机。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingArchiveClear {
    /// 请求清空时刻 `Activity/*.json`、`Baselines/*.json` 与 `.migration-pending.json` 的精确清单。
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

/// 嵌套浮点数字典的双层单项待补偿基准与新值映射类型。
type NestedDoublePendingEntries = BTreeMap<(String, String), (Option<f64>, Option<f64>)>;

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

    /// `DoubleDictionary` 单项更新，记录各子键 `(旧值基准, 新值)`。
    DoubleDict(BTreeMap<String, (Option<f64>, Option<f64>)>),

    /// `NestedDoubleDictionary` 双层单项更新，按 `(outer_key, inner_key)` 记录 `(旧值基准, 新值)`。
    NestedDoubleDict(NestedDoublePendingEntries),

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

    /// 全量清空失败后待补偿清理的 `.migration-pending.json` 与 `Activity` / `Baselines` 归档时间线基准。
    pending_archive_clear: Option<PendingArchiveClear>,

    /// 全量清空时若未成功写出 `migration.json`，置为 `true` 以便恢复后补偿写出标记。
    pending_migration_marker_write: bool,

    /// 初始迁移完成前显式删除的键集合，防止读路径或重启重试时回退到旧源复活。
    suppressed_legacy_keys: BTreeSet<String>,

    /// 已登记删除屏蔽的键对应的磁盘基准值，用于检测并发实例写入的新值。
    suppressed_disk_bases: BTreeMap<String, Option<PersistedValue>>,

    /// 初始迁移完成前调用 `reset_settings()` 后屏蔽非用户数据键的旧源回退。
    legacy_settings_suppressed: bool,

    /// 未迁移实例调用 `clear_all()` 失败挂起期间屏蔽全部旧源回退；仅在真正清净后解绑 `legacy_fallback`。
    legacy_all_suppressed: bool,

    /// 因目录锁或写盘失败而尚未合并落盘到 `.migration-pending.json` 的增量操作队列。
    pending_migration_ops: Vec<PendingMigrationOp>,

    /// 已校验通过的磁盘迁移版本号（`0` 表示尚未完成初始迁移，`1` 表示待 v2 补偿迁移，`>= 2` 表示最新）。
    completed_migration_version: u32,

    /// 上次检查 `migration.json` 时的文件指纹，用于检测其他实例何时完成迁移。
    migration_marker_stamp: CachedBucketStamp,

    /// `migration.json` 读取失败或结构版本不兼容时置为 `true`，禁止自动覆盖。
    migration_marker_unreadable: bool,

    /// 迁移完成前的只读旧存储兜底源；迁移升至最新版本或全量清空后立即解绑。
    legacy_fallback: Option<Arc<dyn PersistencePort>>,
}

impl FilePersistenceState {
    /// 递增指定分桶的本地写或发布代次。
    fn bump_bucket_epoch(&mut self, bucket: StorageBucket) {
        let idx = bucket.index();
        self.bucket_epochs[idx] = self.bucket_epochs[idx].saturating_add(1);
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
}

/// 仅测试编译使用的缓存刷新读取后拦截回调类型。
#[cfg(test)]
type RefreshReadHook = Arc<dyn Fn(StorageBucket) + Send + Sync>;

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

    /// 仅单测可用：在 `refresh_bucket_cache_if_stale` 读完磁盘后、发布到缓存前触发的同步拦截钩子。
    #[cfg(test)]
    after_refresh_read_hook: Mutex<Option<RefreshReadHook>>,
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

        // 只要尚未确认完成初始迁移（即便 `migration.json` 当前不可读），仍必须加载已落盘的待处理删除状态。
        let (suppressed_legacy_keys, suppressed_disk_bases, legacy_settings_suppressed) =
            if completed_migration_version == 0 {
                load_migration_pending_from_disk(&migration_pending_path)
            } else {
                (BTreeSet::new(), BTreeMap::new(), false)
            };

        let effective_legacy = if completed_migration_version >= MIGRATION_VERSION {
            None
        } else {
            legacy
        };

        let should_migrate = migrate_immediately
            && completed_migration_version < MIGRATION_VERSION
            && !migration_marker_unreadable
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
                pending_migration_marker_write: false,
                suppressed_legacy_keys,
                suppressed_disk_bases,
                legacy_settings_suppressed,
                legacy_all_suppressed: false,
                pending_migration_ops: Vec::new(),
                completed_migration_version,
                migration_marker_stamp,
                migration_marker_unreadable,
                legacy_fallback: effective_legacy,
            }),
            #[cfg(test)]
            after_refresh_read_hook: Mutex::new(None),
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
            || guard.pending_migration_marker_write
            || !guard.pending_migration_ops.is_empty()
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

    /// 显式丢弃指定键挂起的待补偿操作与冲突记录，并使对应分桶缓存指纹失效以便立即同步磁盘最新状态。
    pub fn clear_pending_state_for_key(&self, key: &str) {
        let bucket = StorageBucket::for_key(key);
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        if let Some(map) = guard.pending_writes.get_mut(&bucket) {
            map.remove(key);

            if map.is_empty() {
                guard.pending_writes.remove(&bucket);
            }
        }

        remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
        remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
        prune_pending_disk_bases(&mut guard, bucket);

        if !has_active_pending_clear(&guard, bucket) {
            guard.set_bucket_stamp(bucket, CachedBucketStamp::Invalidated);
        }

        guard.bump_bucket_epoch(bucket);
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
                && matches!(
                    guard.pending_archive_clear,
                    Some(PendingArchiveClear::Conflicted)
                ))
    }

    /// 按重置（`keeping_data = true`）或清空（`keeping_data = false`）范围重试挂起清理，
    /// 隔离无关分桶的挂起冲突并精确区分暂时性失败与基准偏离冲突。
    pub fn retry_pending_clears(&self, keeping_data: bool) -> ClearRetryOutcome {
        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");
            let mut any_conflicted = false;
            let mut any_transient_failure = false;

            for bucket in StorageBucket::ALL {
                if keeping_data && bucket.is_user_data() {
                    continue;
                }

                if !guard.pending_bucket_clears.contains_key(&bucket) {
                    continue;
                }

                match self.evaluate_pending_bucket_clear_locked(&mut guard, bucket) {
                    PendingClearEvaluation::NoPendingClear => {}

                    PendingClearEvaluation::Conflicted => {
                        self.sync_bucket_after_clear_conflict_locked(&mut guard, bucket);
                        any_conflicted = true;
                    }

                    PendingClearEvaluation::BaselineMatched => {
                        if !self.flush_single_bucket_pending_locked(&mut guard, bucket) {
                            if has_conflicted_pending_clear(&guard, bucket) {
                                any_conflicted = true;
                            } else {
                                any_transient_failure = true;
                            }
                        }
                    }
                }
            }

            if keeping_data {
                if guard.completed_migration_version == 0
                    && guard
                        .pending_migration_ops
                        .iter()
                        .any(|op| matches!(op, PendingMigrationOp::SuppressLegacySettings))
                {
                    self.flush_pending_migration_ops_locked(&mut guard);

                    if guard
                        .pending_migration_ops
                        .iter()
                        .any(|op| matches!(op, PendingMigrationOp::SuppressLegacySettings))
                    {
                        any_transient_failure = true;
                    }
                }
            } else {
                if matches!(
                    guard.pending_archive_clear,
                    Some(PendingArchiveClear::Conflicted | PendingArchiveClear::Unverifiable)
                ) {
                    guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                    any_conflicted = true;
                } else if !any_conflicted && guard.pending_bucket_clears.is_empty() {
                    self.flush_pending_archive_clear_locked(&mut guard);

                    match guard.pending_archive_clear {
                        None => {}

                        Some(
                            PendingArchiveClear::Conflicted | PendingArchiveClear::Unverifiable,
                        ) => {
                            guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                            any_conflicted = true;
                        }

                        Some(PendingArchiveClear::MatchingFiles { .. }) => {
                            any_transient_failure = true;
                        }
                    }
                }

                if !any_conflicted
                    && !any_transient_failure
                    && guard.pending_bucket_clears.is_empty()
                    && guard.pending_archive_clear.is_none()
                {
                    self.flush_pending_migration_marker_locked(&mut guard);

                    if guard.pending_migration_marker_write {
                        any_transient_failure = true;
                    } else {
                        finalize_completed_clear_all_locked(&mut guard);
                    }
                }
            }

            if any_conflicted {
                ClearRetryOutcome::Conflicted
            } else if any_transient_failure {
                ClearRetryOutcome::TransientFailure
            } else {
                ClearRetryOutcome::Succeeded
            }
        });

        match locked {
            Ok(outcome) => outcome,

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), &self.application_support_dir);
                ClearRetryOutcome::TransientFailure
            }
        }
    }

    /// 放弃因锁占用、文件阻塞或并发冲突而挂起的重置 / 清空操作，并从当前实际磁盘重新加载受影响分桶到内存，
    /// 若清理挂起期间已有本地离线写入，将其叠加在真实磁盘底板之上并修正基线，同时恢复未迁移旧源回退。
    pub fn cancel_pending_clears(&self) {
        let (affected_buckets, needs_pending_reload) = {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            let buckets: Vec<StorageBucket> = guard.pending_bucket_clears.keys().copied().collect();
            guard.pending_bucket_clears.clear();
            guard.pending_archive_clear = None;
            guard.pending_migration_marker_write = false;
            guard.legacy_all_suppressed = false;
            guard
                .pending_migration_ops
                .retain(|op| !matches!(op, PendingMigrationOp::SuppressLegacySettings));

            let needs_disk_check = guard.completed_migration_version == 0;

            if !needs_disk_check {
                guard.legacy_settings_suppressed = false;
            }

            (buckets, needs_disk_check)
        };

        // 若尚未完成初始迁移，从磁盘完整重读 `.migration-pending.json` 恢复已落盘的旧源屏蔽基线。
        let disk_pending_state = if needs_pending_reload {
            Some(load_migration_pending_from_disk(
                self.migration_pending_path_ref(),
            ))
        } else {
            None
        };

        // 逐个受影响分桶从磁盘一致性重读，再把取消前挂起的本地待写操作叠加回磁盘底板之上。
        for bucket in affected_buckets {
            let path = self.bucket_path_ref(bucket);

            for _ in 0..MAX_CONSISTENT_READ_ATTEMPTS {
                let observed_epoch = {
                    let guard = self.state.lock().expect("file persistence lock poisoned");
                    guard.bucket_epoch(bucket)
                };

                let (disk_load, stamp) = load_bucket_from_disk_with_stamp(path);
                let mut guard = self.state.lock().expect("file persistence lock poisoned");

                if guard.bucket_epoch(bucket) != observed_epoch {
                    continue;
                }

                guard.set_bucket_stamp(bucket, stamp);
                guard.bump_bucket_epoch(bucket);

                match disk_load {
                    BucketDiskLoad::Unreadable(reason) => {
                        guard.unreadable_buckets.insert(bucket);
                        emit_read_failure(&reason, path);
                    }

                    BucketDiskLoad::Missing | BucketDiskLoad::Loaded(_) => {
                        guard.unreadable_buckets.remove(&bucket);

                        let mut merged = match disk_load {
                            BucketDiskLoad::Loaded(entries) => entries,
                            _ => BTreeMap::new(),
                        };

                        rebase_and_overlay_bucket_pending(&mut guard, bucket, &mut merged);

                        if merged.is_empty() {
                            guard.buckets.remove(&bucket);
                        } else {
                            guard.buckets.insert(bucket, merged);
                        }
                    }
                }

                break;
            }
        }

        if let Some((disk_keys, disk_bases, disk_settings_suppressed)) = disk_pending_state {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");
            guard.suppressed_legacy_keys = disk_keys;
            guard.suppressed_disk_bases = disk_bases;
            guard.legacy_settings_suppressed = disk_settings_suppressed;

            for op in guard.pending_migration_ops.clone() {
                match op {
                    PendingMigrationOp::SuppressKey { key, disk_base } => {
                        guard.suppressed_legacy_keys.insert(key.clone());
                        guard.suppressed_disk_bases.insert(key, disk_base);
                    }

                    PendingMigrationOp::UnsuppressKey(key) => {
                        guard.suppressed_legacy_keys.remove(&key);
                        guard.suppressed_disk_bases.remove(&key);
                    }

                    PendingMigrationOp::SuppressLegacySettings => {
                        guard.legacy_settings_suppressed = true;
                    }
                }
            }
        }
    }

    /// 主动在目录锁内补偿冲刷全部挂起分桶清空、归档清空、键值、集合与结构化队列写入以及迁移屏蔽状态；全部清净返回 `true`。
    pub fn flush_pending_writes(&self) -> bool {
        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            self.flush_pending_clears_and_migration_ops_locked(&mut guard, None);

            let mut all_ok =
                guard.pending_archive_clear.is_none() && guard.pending_migration_ops.is_empty();

            for bucket in StorageBucket::ALL {
                let needs_flush = guard.pending_bucket_clears.contains_key(&bucket)
                    || guard
                        .pending_writes
                        .get(&bucket)
                        .is_some_and(|map| !map.is_empty())
                    || guard
                        .pending_collection_ops
                        .get(&bucket)
                        .is_some_and(|map| !map.is_empty())
                    || guard
                        .pending_structured_ops
                        .get(&bucket)
                        .is_some_and(|map| map.values().any(|queue| !queue.is_empty()));

                if needs_flush && !self.flush_single_bucket_pending_locked(&mut guard, bucket) {
                    all_ok = false;
                }
            }

            if guard.completed_migration_version == 0 && !guard.pending_migration_ops.is_empty() {
                self.flush_pending_migration_ops_locked(&mut guard);

                if !guard.pending_migration_ops.is_empty() {
                    all_ok = false;
                }
            }

            self.flush_pending_migration_marker_locked(&mut guard);
            finalize_completed_clear_all_locked(&mut guard);

            all_ok
                && guard.pending_bucket_clears.is_empty()
                && guard.pending_archive_clear.is_none()
                && guard
                    .pending_structured_ops
                    .values()
                    .all(|map| map.values().all(PendingStructuredQueue::is_empty))
                && !guard.pending_migration_marker_write
        });

        match locked {
            Ok(succeeded) => succeeded,

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), &self.application_support_dir);
                false
            }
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

    /// 执行幂等且带回读校验的存量偏好设置一次性迁移（含 v1 到 v2 补偿迁移）；成功或已迁移返回 `true`，失败时保留旧源只读兜底并返回 `false`。
    pub fn migrate(&self) -> bool {
        let _migration_guard = self
            .migration_lock
            .lock()
            .expect("file persistence migration lock poisoned");

        let marker_path = self.migration_marker_path();

        let (legacy, disk_version) = {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version >= MIGRATION_VERSION {
                guard.legacy_fallback = None;
                guard.legacy_all_suppressed = false;
                return true;
            }

            // 未迁移实例的 `clear_all()` 尚在挂起中：阻止旧源静默回填覆盖待清空数据。
            if guard.legacy_all_suppressed {
                return false;
            }

            match load_migration_marker_from_disk(&marker_path) {
                MigrationMarkerLoad::Completed(version) if version >= MIGRATION_VERSION => {
                    // 其他实例已完成迁移：不提前返回，进入目录锁重新加载全部分桶后再解绑旧源。
                    (None, version)
                }

                MigrationMarkerLoad::Unreadable(reason) => {
                    guard.migration_marker_unreadable = true;
                    emit_migration_failure(&reason, &marker_path);
                    return false;
                }

                MigrationMarkerLoad::Completed(version) => {
                    let Some(port) = guard.legacy_fallback.clone() else {
                        return true;
                    };

                    (Some(port), version)
                }

                MigrationMarkerLoad::Missing => {
                    let Some(port) = guard.legacy_fallback.clone() else {
                        return true;
                    };

                    (Some(port), 0)
                }
            }
        };

        // 在不持有主状态锁与目录文件锁的情况下只读提取旧存储快照，避免跨 FFI 回调引发锁顺序反转。
        let prepared_full = if disk_version == 0 {
            let Some(port) = legacy.as_ref() else {
                return true;
            };

            match extract_legacy_snapshot(port.as_ref()) {
                Ok(snapshot) => Some(snapshot),

                Err(reason) => {
                    emit_migration_failure(&reason, &self.bucket_path(StorageBucket::Bookmarks));
                    return false;
                }
            }
        } else {
            None
        };

        let prepared_v2_action = legacy
            .as_ref()
            .and_then(|port| extract_v2_double_click_action(port.as_ref()));

        let locked_result = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            let current_version = match load_migration_marker_from_disk(&marker_path) {
                MigrationMarkerLoad::Completed(version) if version >= MIGRATION_VERSION => {
                    self.adopt_completed_migration_locked(&mut guard, version);
                    return true;
                }

                MigrationMarkerLoad::Unreadable(reason) => {
                    guard.migration_marker_unreadable = true;
                    emit_migration_failure(&reason, &marker_path);
                    return false;
                }

                MigrationMarkerLoad::Completed(version) => version,

                MigrationMarkerLoad::Missing => 0,
            };

            if current_version == 1 {
                return self.apply_v1_to_v2_migration_locked(
                    &mut guard,
                    prepared_v2_action,
                    &marker_path,
                );
            }

            let Some(extracted) = prepared_full else {
                // 极少见的并发切换：锁外观察已迁移而锁内标记消失，安全返回 false 留待下次重试。
                emit_migration_failure("migration_state_changed", &marker_path);
                return false;
            };

            self.apply_initial_migration_locked(&mut guard, extracted, &marker_path)
        });

        match locked_result {
            Ok(succeeded) => succeeded,

            Err(err) => {
                emit_migration_failure(&sanitize_io_reason(&err), &self.application_support_dir);
                false
            }
        }
    }

    /// 在持有目录锁与状态锁时接纳其他实例已完成的迁移：先重新加载磁盘分桶与异常状态，再解除旧源回退。
    fn adopt_completed_migration_locked(&self, guard: &mut FilePersistenceState, version: u32) {
        self.reload_all_buckets_and_flush_pending_locked(guard);

        guard.completed_migration_version = version;
        guard.migration_marker_stamp =
            CachedBucketStamp::from_disk_stamp(read_file_stamp(self.migration_marker_path_ref()));
        guard.migration_marker_unreadable = false;
        guard.pending_migration_marker_write = false;
        guard.legacy_fallback = None;
        guard.legacy_all_suppressed = false;
        guard.suppressed_legacy_keys.clear();
        guard.suppressed_disk_bases.clear();
        guard.pending_migration_ops.clear();
        guard.legacy_settings_suppressed = false;
        self.mark_migration_completed_fast(version);
        let _ = remove_file_with_status(self.migration_pending_path_ref());
    }

    /// 在目录锁与状态锁内重新加载磁盘全部分桶与异常集合，并按时间线基准与结构化队列补偿提交本实例尚未落盘的变更。
    fn reload_all_buckets_and_flush_pending_locked(&self, guard: &mut FilePersistenceState) {
        if guard.pending_archive_clear.is_some() {
            self.flush_pending_archive_clear_locked(guard);
        }

        let LoadedBuckets {
            loaded: mut reloaded,
            unreadable,
            mut stamps,
        } = load_all_buckets_by_paths(&self.bucket_paths);

        for bucket in StorageBucket::ALL {
            let clear_eval = self.evaluate_pending_bucket_clear_locked(guard, bucket);
            let clear_matched = clear_eval == PendingClearEvaluation::BaselineMatched;

            if unreadable.contains(&bucket) && !clear_matched {
                if let Some(in_memory) = guard.buckets.remove(&bucket) {
                    reloaded.insert(bucket, in_memory);
                }

                continue;
            }

            let has_pending_writes = guard
                .pending_writes
                .get(&bucket)
                .is_some_and(|pending| !pending.is_empty());
            let has_pending_collections = guard
                .pending_collection_ops
                .get(&bucket)
                .is_some_and(|pending| !pending.is_empty());
            let has_pending_structured = guard
                .pending_structured_ops
                .get(&bucket)
                .is_some_and(|pending| pending.values().any(|queue| !queue.is_empty()));

            if !clear_matched
                && !has_pending_writes
                && !has_pending_collections
                && !has_pending_structured
            {
                continue;
            }

            let path = self.bucket_path_ref(bucket);

            // 仅当延迟清理基准严格匹配时才将磁盘分桶视为空表基底；基准偏离冲突时必须保留真实磁盘数据。
            let mut entries = if clear_matched {
                BTreeMap::new()
            } else {
                reloaded.remove(&bucket).unwrap_or_default()
            };

            let (applied_writes, _) = replay_pending_writes_for_bucket(
                &mut entries,
                guard.pending_writes.get_mut(&bucket),
            );
            let (applied_collections, _) = replay_pending_collection_ops_for_bucket(
                &mut entries,
                guard.pending_collection_ops.get_mut(&bucket),
            );
            let structured_plan = plan_structured_ops_replay_for_bucket(
                &mut entries,
                guard.pending_structured_ops.get(&bucket),
            );
            let applied =
                applied_writes || applied_collections || structured_plan.applied || clear_matched;

            if applied {
                if entries.is_empty() {
                    if let Err(err) = fs::remove_file(path)
                        && err.kind() != io::ErrorKind::NotFound
                    {
                        emit_write_failure(&sanitize_io_reason(&err), path);
                        mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                        continue;
                    }

                    commit_bucket_replay_success(guard, bucket, clear_matched, structured_plan);
                    stamps[bucket.index()] = CachedBucketStamp::Missing;
                } else if let Err(reason) = write_bucket_entries(path, &entries) {
                    emit_write_failure(&reason, path);
                    mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                    reloaded.insert(bucket, entries);
                } else {
                    commit_bucket_replay_success(guard, bucket, clear_matched, structured_plan);
                    stamps[bucket.index()] =
                        CachedBucketStamp::from_disk_stamp(read_file_stamp(path));
                    reloaded.insert(bucket, entries);
                }
            } else {
                commit_bucket_replay_success(guard, bucket, false, structured_plan);

                if !entries.is_empty() {
                    reloaded.insert(bucket, entries);
                }
            }
        }

        guard.buckets = reloaded;
        guard.bucket_stamps = stamps;
        guard.unreadable_buckets = unreadable;

        for bucket in StorageBucket::ALL {
            guard.bump_bucket_epoch(bucket);
        }
    }

    /// 在持有目录锁与状态锁的前提下执行 v1 到 v2 补偿迁移：仅在 `settings.json` 缺少有效双击动作且旧值有效时补写。
    fn apply_v1_to_v2_migration_locked(
        &self,
        guard: &mut FilePersistenceState,
        legacy_action: Option<String>,
        marker_path: &Path,
    ) -> bool {
        if guard.pending_archive_clear.is_some() {
            self.flush_pending_archive_clear_locked(guard);
        }

        // 升级前先冲刷全部包含本地挂起变更的分桶，确保 `v1` 内存里的待写入值先合并落盘。
        for bucket in StorageBucket::ALL {
            if bucket_has_local_pending(guard, bucket) {
                let _ = self.flush_single_bucket_pending_locked(guard, bucket);
            }
        }

        if bucket_has_local_pending(guard, StorageBucket::Settings) {
            emit_migration_failure(
                "pending_settings_write",
                self.bucket_path_ref(StorageBucket::Settings),
            );
            return false;
        }

        // 若本实例在启动时尚未加载 v1 迁移分桶，先重载全部分桶，避免切到 v2 后其他分桶在内存中为空。
        if guard.completed_migration_version == 0 {
            self.reload_all_buckets_and_flush_pending_locked(guard);
        }

        let settings_path = self.bucket_path_ref(StorageBucket::Settings);

        let mut settings_entries =
            match self.load_bucket_for_write_locked(guard, StorageBucket::Settings) {
                BucketDiskLoad::Missing => BTreeMap::new(),

                BucketDiskLoad::Loaded(entries) => {
                    guard.unreadable_buckets.remove(&StorageBucket::Settings);
                    entries
                }

                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(StorageBucket::Settings);
                    emit_migration_failure(&reason, settings_path);
                    return false;
                }
            };

        let has_valid_setting = matches!(
            settings_entries.get(WORKING_COPY_DOUBLE_CLICK_ACTION_KEY),
            Some(MemoryValue::String(value)) if is_valid_double_click_action(value)
        );

        if !has_valid_setting && let Some(action) = legacy_action {
            settings_entries.insert(
                WORKING_COPY_DOUBLE_CLICK_ACTION_KEY.to_owned(),
                MemoryValue::String(action),
            );

            if let Err(reason) = write_bucket_entries(settings_path, &settings_entries) {
                emit_migration_failure(&reason, settings_path);
                return false;
            }

            if let Err(reason) = verify_bucket_readback(settings_path, &settings_entries) {
                emit_migration_failure(&reason, settings_path);
                return false;
            }

            guard
                .buckets
                .insert(StorageBucket::Settings, settings_entries);
            guard.set_bucket_stamp(
                StorageBucket::Settings,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(settings_path)),
            );
            clear_resolved_pending_bucket_clear(guard, StorageBucket::Settings);
            guard.bump_bucket_epoch(StorageBucket::Settings);
        }

        if let Err(reason) = write_and_verify_migration_marker(marker_path) {
            emit_migration_failure(&reason, marker_path);
            return false;
        }

        guard.completed_migration_version = MIGRATION_VERSION;
        guard.migration_marker_stamp =
            CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));
        guard.migration_marker_unreadable = false;
        guard.pending_migration_marker_write = false;
        guard.legacy_fallback = None;
        guard.legacy_all_suppressed = false;
        guard.suppressed_legacy_keys.clear();
        guard.suppressed_disk_bases.clear();
        guard.pending_migration_ops.clear();
        guard.legacy_settings_suppressed = false;
        self.mark_migration_completed_fast(MIGRATION_VERSION);
        let _ = remove_file_with_status(self.migration_pending_path_ref());
        true
    }

    /// 在持有目录锁与状态锁的前提下执行完整初始迁移：核对异常分桶、合并磁盘与旧源并排除持久化删除键。
    fn apply_initial_migration_locked(
        &self,
        guard: &mut FilePersistenceState,
        extracted: BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
        marker_path: &Path,
    ) -> bool {
        if guard.pending_archive_clear.is_some() {
            self.flush_pending_archive_clear_locked(guard);
        }

        let pending_path = self.migration_pending_path_ref();
        let (mut effective_suppressed, mut effective_disk_bases, mut effective_settings_suppressed) =
            load_migration_pending_from_disk(pending_path);

        let Some(MigrationDiskLoad {
            mut merged_buckets,
            existed_on_disk,
        }) = self.load_disk_buckets_for_migration_locked(guard)
        else {
            return false;
        };

        let structured_plans = apply_pending_onto_migration_buckets(
            guard,
            &mut merged_buckets,
            &mut effective_suppressed,
            &mut effective_disk_bases,
            &mut effective_settings_suppressed,
        );

        merge_legacy_snapshot_into_buckets(
            &mut merged_buckets,
            extracted,
            &effective_suppressed,
            effective_settings_suppressed,
        );

        if !self.persist_and_verify_migration_buckets(&merged_buckets, &existed_on_disk) {
            for (bucket, plan) in &structured_plans {
                mark_structured_conflicts_on_write_failure(guard, *bucket, plan);
            }

            return false;
        }

        // 仅在全部分桶落盘与回读校验全部通过后，原子写出并回读校验 `migration.json`。
        if let Err(reason) = write_and_verify_migration_marker(marker_path) {
            emit_migration_failure(&reason, marker_path);
            return false;
        }

        self.finalize_initial_migration_state(
            guard,
            merged_buckets,
            structured_plans,
            marker_path,
            pending_path,
        );
        true
    }

    /// 在迁移锁内加载全部既有磁盘分桶；仅当延迟清理基准严格匹配时视为空表，基准冲突时必须保留真实磁盘数据。
    fn load_disk_buckets_for_migration_locked(
        &self,
        guard: &mut FilePersistenceState,
    ) -> Option<MigrationDiskLoad> {
        let mut merged_buckets = HashMap::new();
        let mut existed_on_disk = HashSet::new();

        for bucket in StorageBucket::ALL {
            let path = self.bucket_path_ref(bucket);
            let clear_eval = self.evaluate_pending_bucket_clear_locked(guard, bucket);

            if clear_eval == PendingClearEvaluation::BaselineMatched {
                guard.unreadable_buckets.remove(&bucket);

                if path.exists() {
                    existed_on_disk.insert(bucket);
                }

                continue;
            }

            let (disk_load, _) = load_bucket_from_disk_with_stamp(path);

            match disk_load {
                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);
                }

                BucketDiskLoad::Loaded(entries) => {
                    guard.unreadable_buckets.remove(&bucket);
                    existed_on_disk.insert(bucket);

                    if !entries.is_empty() {
                        merged_buckets.insert(bucket, entries);
                    }
                }

                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    emit_migration_failure(&reason, path);
                    return None;
                }
            }
        }

        Some(MigrationDiskLoad {
            merged_buckets,
            existed_on_disk,
        })
    }

    /// 原子写出非空迁移分桶、清理空分桶文件并对所有非空分桶执行回读校验。
    fn persist_and_verify_migration_buckets(
        &self,
        merged_buckets: &HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
        existed_on_disk: &HashSet<StorageBucket>,
    ) -> bool {
        let buckets_to_write: Vec<StorageBucket> = StorageBucket::ALL
            .into_iter()
            .filter(|bucket| {
                merged_buckets
                    .get(bucket)
                    .is_some_and(|entries| !entries.is_empty())
            })
            .collect();

        for bucket in StorageBucket::ALL {
            let path = self.bucket_path_ref(bucket);

            if let Some(entries) = merged_buckets.get(&bucket)
                && !entries.is_empty()
            {
                if let Err(reason) = write_bucket_entries(path, entries) {
                    emit_migration_failure(&reason, path);
                    return false;
                }
            } else if existed_on_disk.contains(&bucket)
                && let Err(err) = fs::remove_file(path)
                && err.kind() != io::ErrorKind::NotFound
            {
                emit_migration_failure(&sanitize_io_reason(&err), path);
                return false;
            }
        }

        for &bucket in &buckets_to_write {
            let path = self.bucket_path_ref(bucket);
            let entries = merged_buckets
                .get(&bucket)
                .expect("non-empty bucket must exist");

            if let Err(reason) = verify_bucket_readback(path, entries) {
                emit_migration_failure(&reason, path);
                return false;
            }
        }

        true
    }

    /// 初始迁移全部校验落盘后，刷新内存状态、清理已解决待补偿项（保留冲突记录）并删除 `.migration-pending.json`。
    fn finalize_initial_migration_state(
        &self,
        guard: &mut FilePersistenceState,
        merged_buckets: HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
        structured_plans: HashMap<StorageBucket, StructuredBucketReplayPlan>,
        marker_path: &Path,
        pending_path: &Path,
    ) {
        guard.buckets = merged_buckets;

        for bucket in StorageBucket::ALL {
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(self.bucket_path_ref(bucket))),
            );
            guard.bump_bucket_epoch(bucket);
        }

        guard.pending_writes.clear();
        guard.pending_collection_ops.clear();
        guard.pending_disk_bases.clear();
        guard
            .pending_bucket_clears
            .retain(|_, clear| matches!(clear, PendingBucketClear::Conflicted));

        for (bucket, plan) in structured_plans {
            commit_structured_replay_plan(guard, bucket, plan);
        }

        guard.completed_migration_version = MIGRATION_VERSION;
        guard.migration_marker_stamp =
            CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));
        guard.migration_marker_unreadable = false;
        guard.pending_migration_marker_write = false;
        guard.legacy_fallback = None;
        guard.legacy_all_suppressed = false;
        guard.suppressed_legacy_keys.clear();
        guard.suppressed_disk_bases.clear();
        guard.pending_migration_ops.clear();
        guard.legacy_settings_suppressed = false;
        self.mark_migration_completed_fast(MIGRATION_VERSION);
        let _ = remove_file_with_status(pending_path);
    }

    /// 清空全部非用户数据分桶（`settings.json` 与 `repository-state.json`），完整保留 5 个用户数据分桶与 `migration.json`；全部清理成功返回 `true`。
    pub fn reset_settings(&self) -> bool {
        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");
            let mut all_ok = true;

            for bucket in StorageBucket::ALL {
                if bucket.is_user_data() {
                    continue;
                }

                guard.buckets.remove(&bucket);
                guard.unreadable_buckets.remove(&bucket);
                guard.pending_writes.remove(&bucket);
                guard.pending_collection_ops.remove(&bucket);
                guard.pending_structured_ops.remove(&bucket);
                guard.pending_disk_bases.remove(&bucket);
                guard.bump_bucket_epoch(bucket);

                let path = self.bucket_path_ref(bucket);

                if remove_file_with_status(path) {
                    guard.pending_bucket_clears.remove(&bucket);
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                } else {
                    guard
                        .pending_bucket_clears
                        .insert(bucket, capture_bucket_clear_baseline(path));
                    all_ok = false;
                }
            }

            guard.legacy_settings_suppressed = true;

            if guard.completed_migration_version == 0
                && !self.mutate_migration_pending_locked(
                    &mut guard,
                    Some(PendingMigrationOp::SuppressLegacySettings),
                    None,
                )
            {
                all_ok = false;
            }

            all_ok
        });

        match locked {
            Ok(succeeded) => succeeded,

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), &self.application_support_dir);

                // 在获取主状态锁前为全部目标非用户数据分桶捕获此刻的磁盘时间线基准。
                let baselines: Vec<(StorageBucket, PendingBucketClear)> = StorageBucket::ALL
                    .into_iter()
                    .filter(|bucket| !bucket.is_user_data())
                    .map(|bucket| {
                        (
                            bucket,
                            capture_bucket_clear_baseline(self.bucket_path_ref(bucket)),
                        )
                    })
                    .collect();

                let mut guard = self.state.lock().expect("file persistence lock poisoned");

                for (bucket, baseline) in baselines {
                    guard.buckets.remove(&bucket);
                    guard.unreadable_buckets.remove(&bucket);
                    guard.pending_writes.remove(&bucket);
                    guard.pending_collection_ops.remove(&bucket);
                    guard.pending_structured_ops.remove(&bucket);
                    guard.pending_disk_bases.remove(&bucket);
                    guard.pending_bucket_clears.insert(bucket, baseline);
                    guard.bump_bucket_epoch(bucket);
                }

                guard.legacy_settings_suppressed = true;

                if guard.completed_migration_version == 0 {
                    guard
                        .pending_migration_ops
                        .push(PendingMigrationOp::SuppressLegacySettings);
                }

                false
            }
        }
    }

    /// 清空全部 7 个分桶、移除对应磁盘文件与 `Activity/` / `Baselines/` 下的 `.json` 归档，保留 `Themes/` 与 `migration.json`，并解绑旧源回退；全部清理成功返回 `true`。
    pub fn clear_all(&self) -> bool {
        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");
            let mut all_ok = true;

            for bucket in StorageBucket::ALL {
                guard.buckets.remove(&bucket);
                guard.unreadable_buckets.remove(&bucket);
                guard.pending_writes.remove(&bucket);
                guard.pending_collection_ops.remove(&bucket);
                guard.pending_structured_ops.remove(&bucket);
                guard.pending_disk_bases.remove(&bucket);
                guard.bump_bucket_epoch(bucket);

                let path = self.bucket_path_ref(bucket);

                if remove_file_with_status(path) {
                    guard.pending_bucket_clears.remove(&bucket);
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                } else {
                    guard
                        .pending_bucket_clears
                        .insert(bucket, capture_bucket_clear_baseline(path));
                    all_ok = false;
                }
            }

            let archive_ok = self.clear_pending_and_archives_on_disk();

            if archive_ok {
                guard.pending_archive_clear = None;
            } else {
                guard.pending_archive_clear = Some(capture_archive_clear_baseline(
                    &self.application_support_dir,
                    self.migration_pending_path_ref(),
                ));
                all_ok = false;
            }

            // 全部清理完毕后若尚未落盘迁移标记，同步写出 `migration.json`；否则记录待补偿写出标志，阻断重启后旧源复活。
            let needs_marker_write = guard.completed_migration_version < MIGRATION_VERSION
                && !guard.migration_marker_unreadable;

            if needs_marker_write {
                if all_ok {
                    let marker_path = self.migration_marker_path_ref();

                    if let Err(reason) = write_and_verify_migration_marker(marker_path) {
                        emit_write_failure(&reason, marker_path);
                        guard.pending_migration_marker_write = true;
                        all_ok = false;
                    } else {
                        guard.completed_migration_version = MIGRATION_VERSION;
                        guard.migration_marker_stamp =
                            CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));
                        guard.pending_migration_marker_write = false;
                        self.mark_migration_completed_fast(MIGRATION_VERSION);
                    }
                } else {
                    guard.pending_migration_marker_write = true;
                }
            } else {
                guard.pending_migration_marker_write = false;
            }

            if all_ok {
                guard.legacy_fallback = None;
                guard.legacy_all_suppressed = false;
                guard.suppressed_legacy_keys.clear();
                guard.suppressed_disk_bases.clear();
                guard.pending_migration_ops.clear();
                guard.legacy_settings_suppressed = true;
            } else {
                // 清理尚未彻底落盘：保留 `legacy_fallback` 与既有屏蔽基线，仅置位临时屏蔽标志以便取消时完整恢复。
                guard.legacy_all_suppressed = true;
                guard.legacy_settings_suppressed = true;
            }

            all_ok
        });

        match locked {
            Ok(succeeded) => succeeded,

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), &self.application_support_dir);

                // 在获取主状态锁前为全部 7 个分桶与归档目录捕获此刻的磁盘时间线基准。
                let baselines: Vec<(StorageBucket, PendingBucketClear)> = StorageBucket::ALL
                    .into_iter()
                    .map(|bucket| {
                        (
                            bucket,
                            capture_bucket_clear_baseline(self.bucket_path_ref(bucket)),
                        )
                    })
                    .collect();
                let archive_baseline = capture_archive_clear_baseline(
                    &self.application_support_dir,
                    self.migration_pending_path_ref(),
                );

                let mut guard = self.state.lock().expect("file persistence lock poisoned");

                for (bucket, baseline) in baselines {
                    guard.buckets.remove(&bucket);
                    guard.unreadable_buckets.remove(&bucket);
                    guard.pending_writes.remove(&bucket);
                    guard.pending_collection_ops.remove(&bucket);
                    guard.pending_structured_ops.remove(&bucket);
                    guard.pending_disk_bases.remove(&bucket);
                    guard.pending_bucket_clears.insert(bucket, baseline);
                    guard.bump_bucket_epoch(bucket);
                }

                guard.pending_archive_clear = Some(archive_baseline);

                if guard.completed_migration_version < MIGRATION_VERSION
                    && !guard.migration_marker_unreadable
                {
                    guard.pending_migration_marker_write = true;
                }

                // 锁阻塞导致清空失败：保留 `legacy_fallback` 与既有屏蔽基线，通过 `legacy_all_suppressed` 临时阻断回退。
                guard.legacy_all_suppressed = true;
                guard.legacy_settings_suppressed = true;
                false
            }
        }
    }

    /// 核对并尝试清理挂起的 `.migration-pending.json` 与 `Activity/` / `Baselines/` 归档；若发现未知新增或变化则转 `Conflicted` 绝不误删。
    fn flush_pending_archive_clear_locked(&self, guard: &mut FilePersistenceState) {
        let Some(pending) = guard.pending_archive_clear.clone() else {
            return;
        };

        let expected_files = match pending {
            PendingArchiveClear::Conflicted => return,

            PendingArchiveClear::Unverifiable => {
                guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                return;
            }

            PendingArchiveClear::MatchingFiles { files } => files,
        };

        let current_snapshot = capture_archive_clear_baseline(
            &self.application_support_dir,
            self.migration_pending_path_ref(),
        );

        let current_files = match current_snapshot {
            PendingArchiveClear::MatchingFiles { files } => files,

            PendingArchiveClear::Unverifiable | PendingArchiveClear::Conflicted => {
                guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                return;
            }
        };

        // 只要磁盘出现任何基准中不存在的新归档文件，或既有归档的指纹 / 字节偏离基准，立即转冲突并拒绝删除。
        for (path, (cur_stamp, cur_bytes)) in &current_files {
            match expected_files.get(path) {
                Some((exp_stamp, exp_bytes))
                    if exp_stamp == cur_stamp && exp_bytes == cur_bytes => {}

                _ => {
                    guard.pending_archive_clear = Some(PendingArchiveClear::Conflicted);
                    return;
                }
            }
        }

        let mut remaining_files = BTreeMap::new();

        for (path, entry) in current_files {
            if !remove_file_with_status(&path) {
                remaining_files.insert(path, entry);
            }
        }

        if remaining_files.is_empty() {
            guard.pending_archive_clear = None;
        } else {
            guard.pending_archive_clear = Some(PendingArchiveClear::MatchingFiles {
                files: remaining_files,
            });
        }
    }

    /// 在全部挂起分桶清空与归档清空完成后，补偿写出尚未落盘的 `migration.json`。
    fn flush_pending_migration_marker_locked(&self, guard: &mut FilePersistenceState) {
        if !guard.pending_migration_marker_write
            || !guard.pending_bucket_clears.is_empty()
            || guard.pending_archive_clear.is_some()
        {
            return;
        }

        if guard.migration_marker_unreadable
            || guard.completed_migration_version >= MIGRATION_VERSION
        {
            guard.pending_migration_marker_write = false;
            return;
        }

        let marker_path = self.migration_marker_path_ref();

        if let Err(reason) = write_and_verify_migration_marker(marker_path) {
            emit_write_failure(&reason, marker_path);
        } else {
            guard.completed_migration_version = MIGRATION_VERSION;
            guard.migration_marker_stamp =
                CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));
            guard.pending_migration_marker_write = false;
            self.mark_migration_completed_fast(MIGRATION_VERSION);
        }
    }

    /// 删除 `.migration-pending.json` 与 `Activity/` / `Baselines/` 下所有 `.json` 归档文件；全部删净返回 `true`。
    fn clear_pending_and_archives_on_disk(&self) -> bool {
        let pending_ok = remove_file_with_status(self.migration_pending_path_ref());
        let activity_ok =
            remove_json_files_in_dir_with_status(&self.application_support_dir.join("Activity"));
        let baselines_ok =
            remove_json_files_in_dir_with_status(&self.application_support_dir.join("Baselines"));

        pending_ok && activity_ok && baselines_ok
    }

    /// 在进入目录锁的写路径前，同步他例迁移完成态、清理归档与其余待清空分桶，并冲刷挂起迁移屏蔽操作。
    fn flush_pending_clears_and_migration_ops_locked(
        &self,
        guard: &mut FilePersistenceState,
        skip_bucket: Option<StorageBucket>,
    ) {
        if guard.completed_migration_version < MIGRATION_VERSION {
            let marker_path = self.migration_marker_path_ref();
            let (marker_load, _) = load_migration_marker_with_stamp(marker_path);

            if let MigrationMarkerLoad::Completed(version) = marker_load
                && version >= MIGRATION_VERSION
            {
                self.adopt_completed_migration_locked(guard, version);
                return;
            }
        }

        for bucket in StorageBucket::ALL {
            if Some(bucket) == skip_bucket {
                continue;
            }

            if has_active_pending_clear(guard, bucket) {
                let _ = self.flush_single_bucket_pending_locked(guard, bucket);
            }
        }

        // 仅当全部其他挂起分桶均无冲突清空且当前目标分桶未冲突时，才清理归档目录，防止部分分桶冲突时提前误删归档。
        let skip_bucket_conflicted = skip_bucket.is_some_and(|bucket| {
            matches!(
                self.evaluate_pending_bucket_clear_locked(guard, bucket),
                PendingClearEvaluation::Conflicted
            )
        });
        let no_other_bucket_pending_clear = guard
            .pending_bucket_clears
            .keys()
            .all(|bucket| Some(*bucket) == skip_bucket);

        if no_other_bucket_pending_clear && !skip_bucket_conflicted {
            self.flush_pending_archive_clear_locked(guard);
        }

        if guard.completed_migration_version == 0 && !guard.pending_migration_ops.is_empty() {
            self.flush_pending_migration_ops_locked(guard);
        }

        self.flush_pending_migration_marker_locked(guard);
        finalize_completed_clear_all_locked(guard);
    }

    /// 在目录锁内核对指定分桶的延迟清理基准是否与磁盘当前状态完全一致。
    fn evaluate_pending_bucket_clear_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
    ) -> PendingClearEvaluation {
        let Some(pending) = guard.pending_bucket_clears.get(&bucket).cloned() else {
            return PendingClearEvaluation::NoPendingClear;
        };

        let path = self.bucket_path_ref(bucket);

        match pending {
            PendingBucketClear::Conflicted => PendingClearEvaluation::Conflicted,

            PendingBucketClear::Unverifiable => {
                guard
                    .pending_bucket_clears
                    .insert(bucket, PendingBucketClear::Conflicted);
                PendingClearEvaluation::Conflicted
            }

            PendingBucketClear::ConfirmedAbsent => match read_consistent_file_snapshot(path) {
                ConsistentFileSnapshot::Missing => PendingClearEvaluation::BaselineMatched,

                ConsistentFileSnapshot::Verified { .. }
                | ConsistentFileSnapshot::Unstable { .. }
                | ConsistentFileSnapshot::IoError(_) => {
                    guard
                        .pending_bucket_clears
                        .insert(bucket, PendingBucketClear::Conflicted);
                    PendingClearEvaluation::Conflicted
                }
            },

            PendingBucketClear::MatchingBaseline { stamp, raw_bytes } => {
                match read_consistent_file_snapshot(path) {
                    ConsistentFileSnapshot::Missing => PendingClearEvaluation::BaselineMatched,

                    ConsistentFileSnapshot::Verified {
                        stamp: cur_stamp,
                        bytes: cur_bytes,
                    } if cur_stamp == stamp && cur_bytes == raw_bytes => {
                        PendingClearEvaluation::BaselineMatched
                    }

                    ConsistentFileSnapshot::Verified { .. }
                    | ConsistentFileSnapshot::Unstable { .. }
                    | ConsistentFileSnapshot::IoError(_) => {
                        guard
                            .pending_bucket_clears
                            .insert(bucket, PendingBucketClear::Conflicted);
                        PendingClearEvaluation::Conflicted
                    }
                }
            }
        }
    }

    /// 尝试补偿冲刷单个分桶的延迟清理基准、整键挂起写操作、细粒度集合增量与结构化队列；全部清净返回 `true`。
    fn flush_single_bucket_pending_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
    ) -> bool {
        let path = self.bucket_path_ref(bucket);
        let clear_eval = self.evaluate_pending_bucket_clear_locked(guard, bucket);
        let clear_matched = clear_eval == PendingClearEvaluation::BaselineMatched;

        let has_pending_writes = guard
            .pending_writes
            .get(&bucket)
            .is_some_and(|map| !map.is_empty());
        let has_pending_collections = guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|map| !map.is_empty());
        let has_pending_structured = guard
            .pending_structured_ops
            .get(&bucket)
            .is_some_and(|map| map.values().any(|queue| !queue.is_empty()));

        if !has_pending_writes && !has_pending_collections && !has_pending_structured {
            return match clear_eval {
                PendingClearEvaluation::BaselineMatched => {
                    if remove_file_with_status(path) {
                        guard.pending_bucket_clears.remove(&bucket);
                        guard.pending_disk_bases.remove(&bucket);
                        guard.unreadable_buckets.remove(&bucket);
                        guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                        guard.buckets.remove(&bucket);
                        guard.bump_bucket_epoch(bucket);
                        true
                    } else {
                        false
                    }
                }

                PendingClearEvaluation::Conflicted => {
                    self.sync_bucket_after_clear_conflict_locked(guard, bucket);
                    false
                }

                PendingClearEvaluation::NoPendingClear => true,
            };
        }

        let mut entries = if clear_matched {
            guard.unreadable_buckets.remove(&bucket);
            BTreeMap::new()
        } else {
            let (disk_load, verified_stamp) = load_bucket_from_disk_with_stamp(path);
            guard.set_bucket_stamp(bucket, verified_stamp);

            match disk_load {
                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);
                    BTreeMap::new()
                }

                BucketDiskLoad::Loaded(loaded) => {
                    guard.unreadable_buckets.remove(&bucket);
                    loaded
                }

                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    emit_protected_write_skipped(&reason, path);
                    return false;
                }
            }
        };

        let (applied_writes, removed_by_writes) =
            replay_pending_writes_for_bucket(&mut entries, guard.pending_writes.get_mut(&bucket));
        let (applied_collections, removed_by_collections) =
            replay_pending_collection_ops_for_bucket(
                &mut entries,
                guard.pending_collection_ops.get_mut(&bucket),
            );
        let structured_plan = plan_structured_ops_replay_for_bucket(
            &mut entries,
            guard.pending_structured_ops.get(&bucket),
        );
        let needs_sync =
            applied_writes || applied_collections || structured_plan.applied || clear_matched;

        if !needs_sync {
            let any_structured_conflict = structured_plan.any_conflict;
            commit_bucket_replay_success(guard, bucket, false, structured_plan);

            if entries.is_empty() {
                guard.buckets.remove(&bucket);
            } else {
                guard.buckets.insert(bucket, entries);
            }

            guard.bump_bucket_epoch(bucket);
            return !any_structured_conflict && !has_conflicted_pending_clear(guard, bucket);
        }

        let write_ok = if entries.is_empty() {
            if remove_file_with_status(path) {
                guard.buckets.remove(&bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                true
            } else {
                false
            }
        } else if let Err(reason) = write_bucket_entries(path, &entries) {
            emit_write_failure(&reason, path);
            guard.buckets.insert(bucket, entries);
            false
        } else {
            guard.buckets.insert(bucket, entries);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            true
        };

        if write_ok {
            let any_structured_conflict = structured_plan.any_conflict;
            commit_bucket_replay_success(guard, bucket, clear_matched, structured_plan);
            guard.bump_bucket_epoch(bucket);

            // 若整键删除成功落地且处于未迁移态，将对应屏蔽磁盘基准刷新为 `None`，防止后续同值新写入被误删。
            if guard.completed_migration_version == 0 {
                let mut cleared_any = false;

                for removed_key in removed_by_writes.into_iter().chain(removed_by_collections) {
                    if guard.suppressed_legacy_keys.contains(&removed_key)
                        && guard.suppressed_disk_bases.get(&removed_key) != Some(&None)
                    {
                        guard.suppressed_disk_bases.insert(removed_key, None);
                        cleared_any = true;
                    }
                }

                if cleared_any {
                    self.rewrite_migration_pending_from_disk_sync_locked(guard);
                }
            }

            !any_structured_conflict && !has_conflicted_pending_clear(guard, bucket)
        } else {
            mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
            prune_pending_disk_bases(guard, bucket);
            guard.bump_bucket_epoch(bucket);
            false
        }
    }

    /// 延迟清理因并发新数据进入冲突态时，保留磁盘数据并将该分桶最新磁盘视图同步到内存。
    fn sync_bucket_after_clear_conflict_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
    ) {
        let path = self.bucket_path_ref(bucket);
        let (disk_load, verified_stamp) = load_bucket_from_disk_with_stamp(path);

        if let BucketDiskLoad::Loaded(entries) = disk_load {
            guard.unreadable_buckets.remove(&bucket);

            if entries.is_empty() {
                guard.buckets.remove(&bucket);
            } else {
                guard.buckets.insert(bucket, entries);
            }

            guard.set_bucket_stamp(bucket, verified_stamp);
            guard.bump_bucket_epoch(bucket);
        }
    }

    /// 冲刷挂起的 `.migration-pending.json` 增量操作（包含 `SuppressKey` 的磁盘基准冲突校验）。
    fn flush_pending_migration_ops_locked(&self, guard: &mut FilePersistenceState) {
        let _ = self.mutate_migration_pending_locked(guard, None, None);
    }

    /// 将当前已验证的 `suppressed_disk_bases` 空值更新同步写回 `.migration-pending.json`。
    fn rewrite_migration_pending_from_disk_sync_locked(&self, guard: &mut FilePersistenceState) {
        let pending_path = self.migration_pending_path_ref();
        let (mut disk_keys, mut disk_bases, mut disk_settings_suppressed) =
            load_migration_pending_from_disk(pending_path);

        for (key, base) in &guard.suppressed_disk_bases {
            if disk_keys.contains(key) && base.is_none() {
                disk_bases.insert(key.clone(), None);
            }
        }

        let _ = self.write_migration_pending_state_locked(
            guard,
            pending_path,
            &mut disk_keys,
            &mut disk_bases,
            &mut disk_settings_suppressed,
            None,
        );
    }

    /// 为写操作加载目标分桶的当前磁盘态：仅当延迟清理基准严格匹配时视为空表 `Missing`，基准冲突时必须加载真实磁盘分桶。
    fn load_bucket_for_write_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
    ) -> BucketDiskLoad {
        if self.evaluate_pending_bucket_clear_locked(guard, bucket)
            == PendingClearEvaluation::BaselineMatched
        {
            return BucketDiskLoad::Missing;
        }

        let path = self.bucket_path_ref(bucket);
        let (load, verified_stamp) = load_bucket_from_disk_with_stamp(path);
        guard.set_bucket_stamp(bucket, verified_stamp);
        load
    }

    /// 在目录锁与状态锁内重读磁盘 `.migration-pending.json`，校验并合并挂起增量与本次操作后原子写回。
    fn mutate_migration_pending_locked(
        &self,
        guard: &mut FilePersistenceState,
        new_op: Option<PendingMigrationOp>,
        preloaded_disk: Option<&HashMap<StorageBucket, BTreeMap<String, MemoryValue>>>,
    ) -> bool {
        let pending_path = self.migration_pending_path_ref();
        let (mut disk_keys, mut disk_bases, mut disk_settings_suppressed) =
            load_migration_pending_from_disk(pending_path);

        let pending_ops = std::mem::take(&mut guard.pending_migration_ops);
        let mut disk_cache: HashMap<StorageBucket, Option<BTreeMap<String, MemoryValue>>> =
            HashMap::new();

        for op in pending_ops.iter().chain(new_op.iter()) {
            match op {
                PendingMigrationOp::SuppressKey { key, disk_base } => {
                    let target_bucket = StorageBucket::for_key(key);

                    let current_disk = if self
                        .evaluate_pending_bucket_clear_locked(guard, target_bucket)
                        == PendingClearEvaluation::BaselineMatched
                    {
                        Some(None)
                    } else if let Some(snapshot) = preloaded_disk {
                        Some(
                            snapshot
                                .get(&target_bucket)
                                .and_then(|map| map.get(key))
                                .map(MemoryValue::to_persisted),
                        )
                    } else {
                        let cached = disk_cache.entry(target_bucket).or_insert_with(|| {
                            match load_bucket_from_disk_with_stamp(
                                self.bucket_path_ref(target_bucket),
                            )
                            .0
                            {
                                BucketDiskLoad::Missing => Some(BTreeMap::new()),
                                BucketDiskLoad::Loaded(entries) => Some(entries),
                                BucketDiskLoad::Unreadable(_) => None,
                            }
                        });

                        cached
                            .as_ref()
                            .map(|map| map.get(key).map(MemoryValue::to_persisted))
                    };

                    // 分桶可读且当前磁盘值与失败时记录的基准语义一致时，才登记屏蔽；否则说明他例已写新值，废弃过期屏蔽。
                    if let Some(actual) = current_disk
                        && persisted_values_semantically_equal(actual.as_ref(), disk_base.as_ref())
                    {
                        disk_keys.insert(key.clone());
                        disk_bases.insert(key.clone(), actual);
                    }
                }

                PendingMigrationOp::UnsuppressKey(key) => {
                    disk_keys.remove(key);
                    disk_bases.remove(key);
                }

                PendingMigrationOp::SuppressLegacySettings => {
                    disk_settings_suppressed = true;
                }
            }
        }

        self.write_migration_pending_state_locked(
            guard,
            pending_path,
            &mut disk_keys,
            &mut disk_bases,
            &mut disk_settings_suppressed,
            if pending_ops.is_empty() && new_op.is_none() {
                None
            } else {
                Some((pending_ops, new_op))
            },
        )
    }

    /// 原子落盘或移除 `.migration-pending.json`，并在失败时保留待补偿增量队列。
    fn write_migration_pending_state_locked(
        &self,
        guard: &mut FilePersistenceState,
        pending_path: &Path,
        disk_keys: &mut BTreeSet<String>,
        disk_bases: &mut BTreeMap<String, Option<PersistedValue>>,
        disk_settings_suppressed: &mut bool,
        restore_on_error: Option<(Vec<PendingMigrationOp>, Option<PendingMigrationOp>)>,
    ) -> bool {
        let pending = MigrationPendingState::new(
            disk_keys.clone(),
            disk_bases.clone(),
            *disk_settings_suppressed,
        );

        let write_result = if pending.is_empty() {
            match fs::remove_file(pending_path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(sanitize_io_reason(&err)),
            }
        } else {
            encode_migration_pending(&pending)
                .and_then(|bytes| atomic_write_storage_file(pending_path, &bytes))
                .map_err(|err| sanitize_io_reason(&err))
        };

        match write_result {
            Ok(()) => {
                guard.suppressed_legacy_keys = std::mem::take(disk_keys);
                guard.suppressed_disk_bases = std::mem::take(disk_bases);
                guard.legacy_settings_suppressed = *disk_settings_suppressed;
                true
            }

            Err(reason) => {
                if let Some((mut prev_ops, new_op)) = restore_on_error {
                    guard.pending_migration_ops.append(&mut prev_ops);

                    if let Some(op) = new_op {
                        guard.pending_migration_ops.push(op);
                    }
                }

                guard.suppressed_legacy_keys = std::mem::take(disk_keys);
                guard.suppressed_disk_bases = std::mem::take(disk_bases);
                guard.legacy_settings_suppressed = *disk_settings_suppressed;
                emit_write_failure(&reason, pending_path);
                false
            }
        }
    }

    /// 在未完成初始迁移时，若内存或磁盘 `.migration-pending.json` 存在待处理屏蔽状态，同步解除当前写入键的屏蔽。
    fn maybe_unsuppress_key_locked(&self, guard: &mut FilePersistenceState, key: &str) {
        if guard.completed_migration_version != 0 {
            return;
        }

        let was_suppressed = guard.suppressed_legacy_keys.remove(key);
        let had_base = guard.suppressed_disk_bases.remove(key).is_some();

        if was_suppressed
            || had_base
            || !guard.pending_migration_ops.is_empty()
            || self.migration_pending_path_ref().exists()
        {
            let _ = self.mutate_migration_pending_locked(
                guard,
                Some(PendingMigrationOp::UnsuppressKey(key.to_owned())),
                None,
            );
        }
    }

    /// 在读路径上检测 `migration.json` 是否被其他实例升至最新版本；若是，同步刷新迁移态与全部分桶。
    fn refresh_migration_state_if_completed(&self) {
        self.refresh_migration_state_inner(true);
    }

    /// 供纯只读路径使用的迁移状态同步：绝不获取目录排他写锁、绝不创建目录。
    fn refresh_migration_state_readonly(&self) {
        self.refresh_migration_state_inner(false);
    }

    /// 按需从 `migration.json` 同步已完成迁移态；`allow_dir_lock = false` 时仅执行只读文件扫描。
    fn refresh_migration_state_inner(&self, allow_dir_lock: bool) {
        if self.migration_completed_fast.load(Ordering::Acquire) {
            return;
        }

        let (needs_check, known_marker_stamp) = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            if guard.completed_migration_version >= MIGRATION_VERSION {
                return;
            }

            (true, guard.migration_marker_stamp)
        };

        if !needs_check {
            return;
        }

        let marker_path = self.migration_marker_path_ref();
        let current_disk_stamp = CachedBucketStamp::from_disk_stamp(read_file_stamp(marker_path));

        if current_disk_stamp == known_marker_stamp {
            return;
        }

        let (marker_load, verified_marker_stamp) = load_migration_marker_with_stamp(marker_path);

        match marker_load {
            MigrationMarkerLoad::Completed(version) if version >= MIGRATION_VERSION => {
                let synced = if allow_dir_lock {
                    with_storage_dir_lock(&self.application_support_dir, || {
                        let mut guard = self.state.lock().expect("file persistence lock poisoned");

                        if guard.completed_migration_version < MIGRATION_VERSION {
                            self.adopt_completed_migration_locked(&mut guard, version);
                        }
                    })
                } else {
                    Err(io::Error::other("readonly refresh skips directory lock"))
                };

                if synced.is_err() {
                    let LoadedBuckets {
                        loaded: mut reloaded,
                        unreadable,
                        stamps,
                    } = load_all_buckets_by_paths(&self.bucket_paths);
                    let mut guard = self.state.lock().expect("file persistence lock poisoned");

                    if guard.completed_migration_version < MIGRATION_VERSION {
                        for bucket in StorageBucket::ALL {
                            if has_active_pending_clear(&guard, bucket) {
                                continue;
                            }

                            if unreadable.contains(&bucket) {
                                guard.unreadable_buckets.insert(bucket);
                            } else {
                                guard.unreadable_buckets.remove(&bucket);
                                let disk_entries = reloaded.remove(&bucket).unwrap_or_default();
                                apply_disk_bucket_with_local_overlay(
                                    &mut guard,
                                    bucket,
                                    disk_entries,
                                );
                            }

                            guard.set_bucket_stamp(bucket, stamps[bucket.index()]);
                            guard.bump_bucket_epoch(bucket);
                        }

                        guard.completed_migration_version = version;
                        guard.migration_marker_stamp = verified_marker_stamp;
                        guard.migration_marker_unreadable = false;
                        guard.legacy_fallback = None;
                        guard.legacy_all_suppressed = false;
                        guard.suppressed_legacy_keys.clear();
                        guard.suppressed_disk_bases.clear();
                        guard.pending_migration_ops.clear();
                        guard.legacy_settings_suppressed = false;
                        self.mark_migration_completed_fast(version);
                    }
                }
            }

            MigrationMarkerLoad::Completed(version) => {
                let mut guard = self.state.lock().expect("file persistence lock poisoned");
                guard.migration_marker_stamp = verified_marker_stamp;
                guard.migration_marker_unreadable = false;

                if version > guard.completed_migration_version {
                    guard.completed_migration_version = version;
                }
            }

            MigrationMarkerLoad::Missing => {
                let mut guard = self.state.lock().expect("file persistence lock poisoned");
                guard.migration_marker_stamp = verified_marker_stamp;
                guard.migration_marker_unreadable = false;
            }

            MigrationMarkerLoad::Unreadable(reason) => {
                let mut guard = self.state.lock().expect("file persistence lock poisoned");
                guard.migration_marker_stamp = verified_marker_stamp;
                guard.migration_marker_unreadable = true;
                emit_read_failure(&reason, marker_path);
            }
        }
    }

    /// 若指定分桶无未冲突的待执行整桶清理且磁盘文件指纹变化，经三点一致性读取重新加载并按代次与旧指纹原子发布快照；
    /// 桶内个别尚未判定冲突的本地待落盘键保留其内存乐观视图，其余键（含冲突键与同桶无关键）立即刷新为最新磁盘状态。
    fn refresh_bucket_cache_if_stale(&self, bucket: StorageBucket) {
        let (has_active_clear, known_stamp, observed_epoch) = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            (
                has_active_pending_clear(&guard, bucket),
                guard.bucket_stamp(bucket),
                guard.bucket_epoch(bucket),
            )
        };

        if has_active_clear {
            return;
        }

        let path = self.bucket_path_ref(bucket);
        let disk_stamp = CachedBucketStamp::from_disk_stamp(read_file_stamp(path));

        if disk_stamp == known_stamp {
            return;
        }

        let (disk_load, verified_stamp) = load_bucket_from_disk_with_stamp(path);

        #[cfg(test)]
        {
            let hook = self
                .after_refresh_read_hook
                .lock()
                .expect("refresh read hook lock poisoned")
                .clone();

            if let Some(hook) = hook {
                hook(bucket);
            }
        }

        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        // 并发读者交错返回保护：若期间发起整桶清理、有本地写或其他快读者已发布新快照并推进代次，直接放弃发布旧快照。
        if has_active_pending_clear(&guard, bucket)
            || guard.bucket_epoch(bucket) != observed_epoch
            || guard.bucket_stamp(bucket) != known_stamp
        {
            return;
        }

        match disk_load {
            BucketDiskLoad::Missing => {
                guard.unreadable_buckets.remove(&bucket);
                apply_disk_bucket_with_local_overlay(&mut guard, bucket, BTreeMap::new());
            }

            BucketDiskLoad::Loaded(entries) => {
                guard.unreadable_buckets.remove(&bucket);
                apply_disk_bucket_with_local_overlay(&mut guard, bucket, entries);
            }

            BucketDiskLoad::Unreadable(reason) => {
                guard.unreadable_buckets.insert(bucket);
                emit_read_failure(&reason, path);
            }
        }

        guard.set_bucket_stamp(bucket, verified_stamp);
        guard.bump_bucket_epoch(bucket);
    }

    /// 按键读取值：已完成迁移时走单次 `stat` + 单次锁的零路径分配快路径；未命中且尚未完成初始迁移时回退旧源。
    fn read_value<T>(
        &self,
        key: &str,
        from_memory: impl FnOnce(&MemoryValue) -> Option<T>,
        from_legacy: impl FnOnce(&dyn PersistencePort) -> Option<T>,
    ) -> Option<T> {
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
                    return guard
                        .buckets
                        .get(&bucket)
                        .and_then(|map| map.get(key))
                        .and_then(from_memory);
                }
            }

            self.refresh_bucket_cache_if_stale(bucket);

            let guard = self.state.lock().expect("file persistence lock poisoned");
            return guard
                .buckets
                .get(&bucket)
                .and_then(|map| map.get(key))
                .and_then(from_memory);
        }

        self.refresh_migration_state_if_completed();
        self.refresh_bucket_cache_if_stale(bucket);

        let legacy = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            if let Some(value) = guard.buckets.get(&bucket).and_then(|map| map.get(key)) {
                return from_memory(value);
            }

            if guard.completed_migration_version >= 1
                || guard.migration_marker_unreadable
                || guard.unreadable_buckets.contains(&bucket)
                || guard.suppressed_legacy_keys.contains(key)
                || guard.legacy_all_suppressed
                || (guard.legacy_settings_suppressed && !bucket.is_user_data())
                || guard.pending_bucket_clears.contains_key(&bucket)
            {
                return None;
            }

            guard.legacy_fallback.clone()
        };

        legacy.and_then(|port| from_legacy(port.as_ref()))
    }

    /// 写入单条键值：在跨实例目录锁内冲刷挂起清理与缓冲、重读磁盘分桶并合并后原子落盘；异常分桶受保护不覆盖。
    fn write_value(&self, key: &str, value: MemoryValue) {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path_ref(bucket);
        let mut pending_value = Some(value);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let value = pending_value.take().expect("pending value must be present");
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

            match self.load_bucket_for_write_locked(&mut guard, bucket) {
                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    guard
                        .buckets
                        .entry(bucket)
                        .or_default()
                        .insert(key.to_owned(), value);
                    guard.bump_bucket_epoch(bucket);
                    emit_protected_write_skipped(&reason, path);
                }

                BucketDiskLoad::Missing => {
                    self.write_value_loaded_locked(&mut guard, bucket, path, key, value, None);
                }

                BucketDiskLoad::Loaded(disk_entries) => {
                    self.write_value_loaded_locked(
                        &mut guard,
                        bucket,
                        path,
                        key,
                        value,
                        Some(disk_entries),
                    );
                }
            }
        });

        if let Err(err) = locked {
            let value = pending_value
                .take()
                .expect("pending value unused when dir lock fails");
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            let base_for_pending = resolve_pending_base(&mut guard, bucket, key);
            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
            remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
            record_pending_write_with_disk_base(
                &mut guard.pending_writes,
                bucket,
                key,
                base_for_pending,
                PendingWriteOp::Set(value.clone()),
            );

            guard
                .buckets
                .entry(bucket)
                .or_default()
                .insert(key.to_owned(), value);
            guard.bump_bucket_epoch(bucket);
            record_pending_unsuppress_key(&mut guard, key);
            emit_write_failure(&sanitize_io_reason(&err), path);
        }
    }

    /// 在持锁且读取到目标分桶快照后合并挂起写入并原子落盘 `write_value`。
    fn write_value_loaded_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        value: MemoryValue,
        disk_entries: Option<BTreeMap<String, MemoryValue>>,
    ) {
        guard.unreadable_buckets.remove(&bucket);

        let disk_base = disk_entries
            .as_ref()
            .and_then(|entries| entries.get(key))
            .cloned();
        let mut merged = disk_entries.unwrap_or_default();

        let _ =
            replay_pending_writes_for_bucket(&mut merged, guard.pending_writes.get_mut(&bucket));
        let _ = replay_pending_collection_ops_for_bucket(
            &mut merged,
            guard.pending_collection_ops.get_mut(&bucket),
        );
        let structured_plan = plan_structured_ops_replay_for_bucket(
            &mut merged,
            guard.pending_structured_ops.get(&bucket),
        );
        merged.insert(key.to_owned(), value.clone());

        if let Err(reason) = write_bucket_entries(path, &merged) {
            emit_write_failure(&reason, path);
            mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
            set_pending_disk_base(
                &mut guard.pending_disk_bases,
                bucket,
                key,
                disk_base.clone(),
            );
            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
            remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
            record_pending_write_with_disk_base(
                &mut guard.pending_writes,
                bucket,
                key,
                disk_base,
                PendingWriteOp::Set(value),
            );
            prune_pending_disk_bases(guard, bucket);
            guard.buckets.insert(bucket, merged);
        } else {
            commit_bucket_replay_success(guard, bucket, true, structured_plan);
            remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            guard.buckets.insert(bucket, merged);
        }

        guard.bump_bucket_epoch(bucket);
        self.maybe_unsuppress_key_locked(guard, key);
    }

    /// 锁外按需从旧存储读取集合键的初始兜底值（仅当尚未完成初始迁移且内存不含该键时读取）。
    fn load_legacy_collection_value_unlocked(
        &self,
        bucket: StorageBucket,
        key: &str,
        reader: impl FnOnce(&dyn PersistencePort) -> Option<MemoryValue>,
    ) -> Option<MemoryValue> {
        let legacy_port = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            let has_in_memory = guard
                .buckets
                .get(&bucket)
                .is_some_and(|entries| entries.contains_key(key));

            if !has_in_memory && is_legacy_fallback_allowed_for(&guard, bucket, key) {
                guard.legacy_fallback.clone()
            } else {
                None
            }
        };

        legacy_port.and_then(|port| reader(port.as_ref()))
    }

    /// 执行细粒度集合 / 字典单项原子更新：在目录锁内合并重放并原地更新，异常或类型冲突时受保护不覆盖，失败时记录子项级补偿增量。
    fn execute_collection_op(&self, key: &str, op: CollectionOp) -> CollectionOpResult {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path(bucket);
        let legacy_value = self.load_legacy_collection_value_unlocked(bucket, key, |port| {
            read_legacy_collection_value(port, key, &op)
        });
        let mut pending_op = Some(op);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let op = pending_op.take().expect("collection op must be present");

            self.execute_collection_op_locked(bucket, &path, key, op, legacy_value.as_ref())
        });

        match locked {
            Ok(result) => result,

            Err(err) => {
                let op = pending_op
                    .take()
                    .expect("collection op unused when dir lock fails");

                self.execute_collection_op_unlocked_fallback(
                    bucket,
                    &path,
                    key,
                    op,
                    legacy_value,
                    &err,
                )
            }
        }
    }

    /// 在目录锁内加载并重放分桶后应用单个集合增量操作。
    fn execute_collection_op_locked(
        &self,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        op: CollectionOp,
        legacy_value: Option<&MemoryValue>,
    ) -> CollectionOpResult {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let clear_eval = self.evaluate_pending_bucket_clear_locked(&mut guard, bucket);
        let clear_matched = clear_eval == PendingClearEvaluation::BaselineMatched;

        let (mut entries, raw_disk_entry, replayed, structured_plan) =
            match self.load_bucket_for_write_locked(&mut guard, bucket) {
                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    emit_protected_write_skipped(&reason, path);
                    return CollectionOpResult::default();
                }

                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);
                    let mut merged = BTreeMap::new();
                    let (rw, _) = replay_pending_writes_for_bucket(
                        &mut merged,
                        guard.pending_writes.get_mut(&bucket),
                    );
                    let (rc, _) = replay_pending_collection_ops_for_bucket(
                        &mut merged,
                        guard.pending_collection_ops.get_mut(&bucket),
                    );
                    let plan = plan_structured_ops_replay_for_bucket(
                        &mut merged,
                        guard.pending_structured_ops.get(&bucket),
                    );
                    let did_replay = rw || rc || plan.applied || clear_matched;
                    (merged, None, did_replay, plan)
                }

                BucketDiskLoad::Loaded(mut loaded) => {
                    guard.unreadable_buckets.remove(&bucket);
                    let raw_entry = loaded.get(key).cloned();
                    let (rw, _) = replay_pending_writes_for_bucket(
                        &mut loaded,
                        guard.pending_writes.get_mut(&bucket),
                    );
                    let (rc, _) = replay_pending_collection_ops_for_bucket(
                        &mut loaded,
                        guard.pending_collection_ops.get_mut(&bucket),
                    );
                    let plan = plan_structured_ops_replay_for_bucket(
                        &mut loaded,
                        guard.pending_structured_ops.get(&bucket),
                    );
                    let did_replay = rw || rc || plan.applied;
                    (loaded, raw_entry, did_replay, plan)
                }
            };

        if !entries.contains_key(key)
            && fallback_allowed
            && let Some(fallback_val) = legacy_value
        {
            entries.insert(key.to_owned(), fallback_val.clone());
        }

        if let Some(existing) = entries.get(key)
            && !op.is_compatible_with(existing)
        {
            emit_protected_write_skipped("incompatible_value_type", path);
            return CollectionOpResult::default();
        }

        let outcome = apply_collection_op_to_map(&mut entries, key, &op);

        if !outcome.changed {
            if replayed {
                self.persist_replayed_only_locked(
                    &mut guard,
                    bucket,
                    path,
                    entries,
                    structured_plan,
                );
            }

            return outcome.result;
        }

        self.commit_collection_outcome_locked(
            &mut guard,
            bucket,
            path,
            key,
            &op,
            entries,
            raw_disk_entry,
            outcome.whole_key_removed,
            structured_plan,
        );

        outcome.result
    }

    /// 将锁内计算完毕的集合变更落盘，并在落盘失败时以真实磁盘基线登记整键或子项挂起缓冲。
    #[allow(clippy::too_many_arguments)]
    fn commit_collection_outcome_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        op: &CollectionOp,
        entries: BTreeMap<String, MemoryValue>,
        raw_disk_entry: Option<MemoryValue>,
        whole_key_removed: bool,
        structured_plan: StructuredBucketReplayPlan,
    ) {
        let write_ok = if entries.is_empty() {
            if remove_file_with_status(path) {
                guard.buckets.remove(&bucket);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                true
            } else {
                false
            }
        } else if let Err(reason) = write_bucket_entries(path, &entries) {
            emit_write_failure(&reason, path);
            guard.buckets.insert(bucket, entries);
            false
        } else {
            guard.buckets.insert(bucket, entries);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            true
        };

        guard.bump_bucket_epoch(bucket);

        if write_ok {
            commit_bucket_replay_success(guard, bucket, true, structured_plan);

            if guard.completed_migration_version == 0 {
                if whole_key_removed {
                    let _ = self.mutate_migration_pending_locked(
                        guard,
                        Some(PendingMigrationOp::SuppressKey {
                            key: key.to_owned(),
                            disk_base: None,
                        }),
                        None,
                    );
                } else {
                    self.maybe_unsuppress_key_locked(guard, key);
                }
            }

            return;
        }

        // 写盘失败：先用真实读取到的 `raw_disk_entry` 刷新未落盘基线，再登记补偿操作。
        mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
        set_pending_disk_base(
            &mut guard.pending_disk_bases,
            bucket,
            key,
            raw_disk_entry.clone(),
        );

        if whole_key_removed {
            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
            record_pending_write_with_disk_base(
                &mut guard.pending_writes,
                bucket,
                key,
                raw_disk_entry.clone(),
                PendingWriteOp::Remove,
            );
            prune_pending_disk_bases(guard, bucket);

            if guard.completed_migration_version == 0 {
                let _ = self.mutate_migration_pending_locked(
                    guard,
                    Some(PendingMigrationOp::SuppressKey {
                        key: key.to_owned(),
                        disk_base: raw_disk_entry.as_ref().map(MemoryValue::to_persisted),
                    }),
                    None,
                );
            }
        } else {
            record_pending_collection_op(
                &mut guard.pending_collection_ops,
                bucket,
                key,
                raw_disk_entry.as_ref(),
                op,
                true,
            );
            prune_pending_disk_bases(guard, bucket);

            if guard.completed_migration_version == 0 {
                self.maybe_unsuppress_key_locked(guard, key);
            }
        }
    }

    /// 目录锁获取失败时在内存中更新集合状态，并基于未污染的原始磁盘基线登记挂起补偿操作。
    fn execute_collection_op_unlocked_fallback(
        &self,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        op: CollectionOp,
        legacy_value: Option<MemoryValue>,
        lock_err: &io::Error,
    ) -> CollectionOpResult {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        if guard.unreadable_buckets.contains(&bucket) {
            emit_protected_write_skipped("unreadable_bucket", path);
            return CollectionOpResult::default();
        }

        // 在插入旧源兜底或变更内存表之前，先捕获当时内存所知的原始基线。
        let pre_mutation_base = guard
            .buckets
            .get(&bucket)
            .and_then(|entries| entries.get(key))
            .cloned();

        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let bucket_map = guard.buckets.entry(bucket).or_default();
        let mut inserted_legacy = false;

        if !bucket_map.contains_key(key)
            && fallback_allowed
            && let Some(fallback_val) = legacy_value
        {
            bucket_map.insert(key.to_owned(), fallback_val);
            inserted_legacy = true;
        }

        if let Some(existing) = bucket_map.get(key)
            && !op.is_compatible_with(existing)
        {
            if inserted_legacy {
                bucket_map.remove(key);
            }

            if bucket_map.is_empty() {
                guard.buckets.remove(&bucket);
            }

            emit_protected_write_skipped("incompatible_value_type", path);
            return CollectionOpResult::default();
        }

        let base_snapshot = bucket_map.get(key).cloned();
        let outcome = apply_collection_op_to_map(bucket_map, key, &op);

        if !outcome.changed && inserted_legacy {
            bucket_map.remove(key);
        }

        if bucket_map.is_empty() {
            guard.buckets.remove(&bucket);
        }

        if outcome.changed {
            // 仅首次进入未落盘状态时锁定修改前的原始基线，确保后续整键覆写或删键不取到被污染的值。
            record_pending_disk_base_if_absent(
                &mut guard.pending_disk_bases,
                bucket,
                key,
                pre_mutation_base,
            );

            if outcome.whole_key_removed {
                let disk_base = resolve_pending_base(&mut guard, bucket, key);
                remove_pending_collection_ops_for_key(
                    &mut guard.pending_collection_ops,
                    bucket,
                    key,
                );
                record_pending_write_with_disk_base(
                    &mut guard.pending_writes,
                    bucket,
                    key,
                    disk_base,
                    PendingWriteOp::Remove,
                );
                record_pending_suppress_key(&mut guard, bucket, key);
            } else {
                record_pending_collection_op(
                    &mut guard.pending_collection_ops,
                    bucket,
                    key,
                    base_snapshot.as_ref(),
                    &op,
                    false,
                );
                record_pending_unsuppress_key(&mut guard, key);
            }

            guard.bump_bucket_epoch(bucket);
            emit_write_failure(&sanitize_io_reason(lock_err), path);
        }

        outcome.result
    }

    /// 在目录锁内原子重映射整张强类型字典（供主机别名改名等跨键事务使用）。
    fn execute_dictionary_update(&self, key: &str, mut updater: DictUpdateKind<'_>) {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path(bucket);
        let legacy_value = self.load_legacy_collection_value_unlocked(bucket, key, |port| {
            updater.read_legacy(port, key)
        });

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            self.execute_dictionary_update_locked(
                bucket,
                &path,
                key,
                &mut updater,
                legacy_value.as_ref(),
            );
        });

        if let Err(err) = locked {
            self.execute_dictionary_update_unlocked_fallback(
                bucket,
                &path,
                key,
                &mut updater,
                legacy_value.as_ref(),
                &err,
            );
        }
    }

    /// 在目录锁内重放分桶后执行整张字典重映射并写回磁盘。
    fn execute_dictionary_update_locked(
        &self,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        updater: &mut DictUpdateKind<'_>,
        legacy_value: Option<&MemoryValue>,
    ) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let clear_eval = self.evaluate_pending_bucket_clear_locked(&mut guard, bucket);
        let clear_matched = clear_eval == PendingClearEvaluation::BaselineMatched;

        let (mut entries, raw_disk_entry, replayed, structured_plan) =
            match self.load_bucket_for_write_locked(&mut guard, bucket) {
                BucketDiskLoad::Unreadable(reason) => {
                    guard.unreadable_buckets.insert(bucket);
                    emit_protected_write_skipped(&reason, path);
                    return;
                }

                BucketDiskLoad::Missing => {
                    guard.unreadable_buckets.remove(&bucket);
                    let mut merged = BTreeMap::new();
                    let (rw, _) = replay_pending_writes_for_bucket(
                        &mut merged,
                        guard.pending_writes.get_mut(&bucket),
                    );
                    let (rc, _) = replay_pending_collection_ops_for_bucket(
                        &mut merged,
                        guard.pending_collection_ops.get_mut(&bucket),
                    );
                    let plan = plan_structured_ops_replay_for_bucket(
                        &mut merged,
                        guard.pending_structured_ops.get(&bucket),
                    );
                    let did_replay = rw || rc || plan.applied || clear_matched;
                    (merged, None, did_replay, plan)
                }

                BucketDiskLoad::Loaded(mut loaded) => {
                    guard.unreadable_buckets.remove(&bucket);
                    let raw_entry = loaded.get(key).cloned();
                    let (rw, _) = replay_pending_writes_for_bucket(
                        &mut loaded,
                        guard.pending_writes.get_mut(&bucket),
                    );
                    let (rc, _) = replay_pending_collection_ops_for_bucket(
                        &mut loaded,
                        guard.pending_collection_ops.get_mut(&bucket),
                    );
                    let plan = plan_structured_ops_replay_for_bucket(
                        &mut loaded,
                        guard.pending_structured_ops.get(&bucket),
                    );
                    let did_replay = rw || rc || plan.applied;
                    (loaded, raw_entry, did_replay, plan)
                }
            };

        let current_val = entries
            .get(key)
            .or(if fallback_allowed { legacy_value } else { None });

        let Some(val_ref) = current_val else {
            if replayed {
                self.persist_replayed_only_locked(
                    &mut guard,
                    bucket,
                    path,
                    entries,
                    structured_plan,
                );
            }

            return;
        };

        if !updater.is_compatible(val_ref) {
            emit_protected_write_skipped("incompatible_value_type", path);
            return;
        }

        let Some(next_val) = updater.apply(val_ref) else {
            if replayed {
                self.persist_replayed_only_locked(
                    &mut guard,
                    bucket,
                    path,
                    entries,
                    structured_plan,
                );
            }

            return;
        };

        entries.insert(key.to_owned(), next_val.clone());

        if let Err(reason) = write_bucket_entries(path, &entries) {
            emit_write_failure(&reason, path);
            mark_structured_conflicts_on_write_failure(&mut guard, bucket, &structured_plan);
            set_pending_disk_base(
                &mut guard.pending_disk_bases,
                bucket,
                key,
                raw_disk_entry.clone(),
            );
            remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
            record_pending_write_with_disk_base(
                &mut guard.pending_writes,
                bucket,
                key,
                raw_disk_entry,
                PendingWriteOp::Set(next_val),
            );
            prune_pending_disk_bases(&mut guard, bucket);
            guard.buckets.insert(bucket, entries);
        } else {
            commit_bucket_replay_success(&mut guard, bucket, true, structured_plan);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            guard.buckets.insert(bucket, entries);
        }

        guard.bump_bucket_epoch(bucket);
        self.maybe_unsuppress_key_locked(&mut guard, key);
    }

    /// 目录锁获取失败时在内存执行整张字典重映射，并复用未污染的原始磁盘基线登记整键待补偿写。
    fn execute_dictionary_update_unlocked_fallback(
        &self,
        bucket: StorageBucket,
        path: &Path,
        key: &str,
        updater: &mut DictUpdateKind<'_>,
        legacy_value: Option<&MemoryValue>,
        lock_err: &io::Error,
    ) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        if guard.unreadable_buckets.contains(&bucket) {
            emit_protected_write_skipped("unreadable_bucket", path);
            return;
        }

        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let existing_in_memory = guard.buckets.get(&bucket).and_then(|map| map.get(key));
        let target_val = existing_in_memory.or(if fallback_allowed { legacy_value } else { None });

        let Some(val_ref) = target_val else {
            return;
        };

        if !updater.is_compatible(val_ref) {
            emit_protected_write_skipped("incompatible_value_type", path);
            return;
        }

        let Some(next_val) = updater.apply(val_ref) else {
            return;
        };

        // 若此前该键已因集合子项操作进入未落盘状态，此处必须复用首次未落盘前的原始磁盘基线。
        let base_for_pending = resolve_pending_base(&mut guard, bucket, key);
        remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
        record_pending_write_with_disk_base(
            &mut guard.pending_writes,
            bucket,
            key,
            base_for_pending,
            PendingWriteOp::Set(next_val.clone()),
        );
        guard
            .buckets
            .entry(bucket)
            .or_default()
            .insert(key.to_owned(), next_val);
        guard.bump_bucket_epoch(bucket);
        record_pending_unsuppress_key(&mut guard, key);
        emit_write_failure(&sanitize_io_reason(lock_err), path);
    }

    /// 仅在重放了旧挂起操作后顺便落盘当前分桶状态（忽略写失败留待下次重试，绝不丢弃冲突项）。
    fn persist_replayed_only_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        path: &Path,
        entries: BTreeMap<String, MemoryValue>,
        structured_plan: StructuredBucketReplayPlan,
    ) {
        if entries.is_empty() {
            if remove_file_with_status(path) {
                commit_bucket_replay_success(guard, bucket, true, structured_plan);
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                guard.buckets.remove(&bucket);
                guard.bump_bucket_epoch(bucket);
            } else {
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
            }
        } else if write_bucket_entries(path, &entries).is_ok() {
            commit_bucket_replay_success(guard, bucket, true, structured_plan);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            guard.buckets.insert(bucket, entries);
            guard.bump_bucket_epoch(bucket);
        } else {
            mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
        }
    }

    /// 持锁遇到分桶不可读时，仅在内存删除并保留迁移屏蔽记录，保护磁盘原文件不被覆盖。
    fn remove_object_unreadable_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
        reason: &str,
    ) {
        guard.unreadable_buckets.insert(bucket);

        if guard.completed_migration_version == 0 {
            record_pending_suppress_key(guard, bucket, key);
        }

        if let Some(entries) = guard.buckets.get_mut(&bucket) {
            entries.remove(key);

            if entries.is_empty() {
                guard.buckets.remove(&bucket);
            }
        }

        guard.bump_bucket_epoch(bucket);
        emit_protected_write_skipped(reason, path);
    }

    /// 持锁确认磁盘分桶缺失时，重放挂起变更并删除目标键，必要时落盘或登记失败补偿。
    fn remove_object_missing_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
        clear_matched: bool,
    ) {
        guard.unreadable_buckets.remove(&bucket);

        let mut merged = BTreeMap::new();
        let (rw, _) =
            replay_pending_writes_for_bucket(&mut merged, guard.pending_writes.get_mut(&bucket));
        let (rc, _) = replay_pending_collection_ops_for_bucket(
            &mut merged,
            guard.pending_collection_ops.get_mut(&bucket),
        );
        let structured_plan = plan_structured_ops_replay_for_bucket(
            &mut merged,
            guard.pending_structured_ops.get(&bucket),
        );
        let removed = merged.remove(key).is_some();
        let needs_sync = rw || rc || structured_plan.applied || removed || clear_matched;

        if merged.is_empty() {
            if !needs_sync || remove_file_with_status(path) {
                commit_bucket_replay_success(guard, bucket, needs_sync, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
            } else {
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                record_locked_remove_failure(guard, bucket, key, None);
            }

            guard.buckets.remove(&bucket);
        } else {
            if let Err(reason) = write_bucket_entries(path, &merged) {
                emit_write_failure(&reason, path);
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                record_locked_remove_failure(guard, bucket, key, None);
            } else {
                commit_bucket_replay_success(guard, bucket, true, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                guard.set_bucket_stamp(
                    bucket,
                    CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                );
            }

            guard.buckets.insert(bucket, merged);
        }

        guard.bump_bucket_epoch(bucket);

        if guard.completed_migration_version == 0 {
            let _ = self.mutate_migration_pending_locked(
                guard,
                Some(PendingMigrationOp::SuppressKey {
                    key: key.to_owned(),
                    disk_base: None,
                }),
                None,
            );
        }
    }

    /// 持锁加载既有磁盘分桶后，重放挂起变更并删除目标键，随后按需写盘、删空文件或登记补偿。
    fn remove_object_loaded_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
        mut disk_entries: BTreeMap<String, MemoryValue>,
    ) {
        guard.unreadable_buckets.remove(&bucket);

        let disk_base = disk_entries.get(key).cloned();
        let (rw, _) = replay_pending_writes_for_bucket(
            &mut disk_entries,
            guard.pending_writes.get_mut(&bucket),
        );
        let (rc, _) = replay_pending_collection_ops_for_bucket(
            &mut disk_entries,
            guard.pending_collection_ops.get_mut(&bucket),
        );
        let structured_plan = plan_structured_ops_replay_for_bucket(
            &mut disk_entries,
            guard.pending_structured_ops.get(&bucket),
        );
        let removed_value = disk_entries.remove(key);
        let needs_disk_sync = rw || rc || structured_plan.applied || removed_value.is_some();

        let disk_cleared = if disk_entries.is_empty() {
            guard.buckets.remove(&bucket);

            if !needs_disk_sync || remove_file_with_status(path) {
                commit_bucket_replay_success(guard, bucket, needs_disk_sync, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );

                if needs_disk_sync {
                    guard.set_bucket_stamp(bucket, CachedBucketStamp::Missing);
                }

                true
            } else {
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                record_locked_remove_failure(guard, bucket, key, disk_base.clone());
                false
            }
        } else {
            let ok = if !needs_disk_sync {
                commit_bucket_replay_success(guard, bucket, false, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                true
            } else if let Err(reason) = write_bucket_entries(path, &disk_entries) {
                emit_write_failure(&reason, path);
                mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);
                record_locked_remove_failure(guard, bucket, key, disk_base.clone());
                false
            } else {
                commit_bucket_replay_success(guard, bucket, true, structured_plan);
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                guard.set_bucket_stamp(
                    bucket,
                    CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                );
                true
            };

            guard.buckets.insert(bucket, disk_entries);
            ok
        };

        guard.bump_bucket_epoch(bucket);

        if guard.completed_migration_version == 0 {
            let recorded_base = if disk_cleared {
                None
            } else {
                disk_base.as_ref().map(MemoryValue::to_persisted)
            };

            let _ = self.mutate_migration_pending_locked(
                guard,
                Some(PendingMigrationOp::SuppressKey {
                    key: key.to_owned(),
                    disk_base: recorded_base,
                }),
                None,
            );
        }
    }

    /// 目录锁获取失败时，先锁定原始磁盘基线，再把删除意图与旧源屏蔽记录入本地挂起队列。
    fn remove_object_unlocked_fallback(&self, bucket: StorageBucket, key: &str) {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        // 必须先锁定未污染的原始磁盘基线，再记录待屏蔽与删除挂起项。
        let base_for_pending = resolve_pending_base(&mut guard, bucket, key);

        if guard.completed_migration_version == 0 {
            record_pending_suppress_key(&mut guard, bucket, key);
        }

        remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
        remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
        record_pending_write_with_disk_base(
            &mut guard.pending_writes,
            bucket,
            key,
            base_for_pending,
            PendingWriteOp::Remove,
        );

        if let Some(entries) = guard.buckets.get_mut(&bucket) {
            entries.remove(key);

            if entries.is_empty() {
                guard.buckets.remove(&bucket);
            }
        }

        guard.bump_bucket_epoch(bucket);
    }

    /// 持有目录锁后读取并重放分桶，调用 `mutator` 并把决策结果写回磁盘或非事务挂起队列。
    fn try_update_data_locked(
        &self,
        key: &str,
        bucket: StorageBucket,
        path: &Path,
        transactional: bool,
        legacy_bytes: Option<&[u8]>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
    ) -> DataUpdateStatus {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let Some(BucketReplayStaging {
            entries,
            raw_disk_entry,
            replayed,
            structured_plan,
        }) = self.load_bucket_and_replay_for_data_locked(&mut guard, bucket, key, path)
        else {
            let _ = mutator(RawDataEntry::Unusable);
            return DataUpdateStatus::Protected;
        };

        let decision =
            evaluate_data_mutator_for_map(&entries, key, fallback_allowed, legacy_bytes, mutator);

        match decision {
            DataMutationDecision::ProtectCorrupted => {
                if matches!(
                    entries.get(key),
                    Some(value) if !matches!(value, MemoryValue::Data { .. })
                ) {
                    emit_protected_write_skipped("incompatible_value_type", path);
                }

                if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        structured_plan,
                    );
                } else {
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                }

                DataUpdateStatus::Protected
            }

            DataMutationDecision::Unchanged => {
                if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        structured_plan,
                    );
                } else {
                    commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                    if entries.is_empty() {
                        guard.buckets.remove(&bucket);
                    } else {
                        guard.buckets.insert(bucket, entries);
                    }

                    guard.bump_bucket_epoch(bucket);
                }

                DataUpdateStatus::Unchanged
            }

            DataMutationDecision::Write(next_bytes) => self.commit_data_update_write_locked(
                &mut guard,
                bucket,
                key,
                path,
                transactional,
                entries,
                raw_disk_entry,
                next_bytes,
                structured_plan,
            ),
        }
    }

    /// 持有目录锁后读取并重放分桶，执行结构化业务集合更新并在写盘失败时按结构化操作入队。
    fn try_update_structured_data_locked(
        &self,
        key: &str,
        bucket: StorageBucket,
        path: &Path,
        legacy_bytes: Option<&[u8]>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let Some(BucketReplayStaging {
            mut entries,
            raw_disk_entry: _,
            replayed,
            structured_plan,
        }) = self.load_bucket_and_replay_for_data_locked(&mut guard, bucket, key, path)
        else {
            let _ = mutator(RawDataEntry::Unusable);
            return DataUpdateStatus::Protected;
        };

        // 目标键存在未能自动合并的离线重放冲突：先将非冲突重放项与最新磁盘快照同步到内存，再返回 `Conflict`。
        if structured_plan.conflicted_keys.contains(key) {
            if replayed {
                self.persist_replayed_only_locked(
                    &mut guard,
                    bucket,
                    path,
                    entries,
                    structured_plan,
                );
            } else {
                commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                if entries.is_empty() {
                    guard.buckets.remove(&bucket);
                } else {
                    guard.buckets.insert(bucket, entries);
                }

                guard.bump_bucket_epoch(bucket);
            }

            return DataUpdateStatus::Conflict;
        }

        let decision = evaluate_structured_mutator_for_map(
            &entries,
            key,
            fallback_allowed,
            legacy_bytes,
            mutator,
        );

        match decision {
            StructuredMutationDecision::ProtectCorrupted => {
                if matches!(
                    entries.get(key),
                    Some(value) if !matches!(value, MemoryValue::Data { .. })
                ) {
                    emit_protected_write_skipped("incompatible_value_type", path);
                }

                if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        structured_plan,
                    );
                } else {
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                }

                DataUpdateStatus::Protected
            }

            StructuredMutationDecision::Unchanged => {
                if replayed {
                    self.persist_replayed_only_locked(
                        &mut guard,
                        bucket,
                        path,
                        entries,
                        structured_plan,
                    );
                } else {
                    commit_bucket_replay_success(&mut guard, bucket, false, structured_plan);

                    if entries.is_empty() {
                        guard.buckets.remove(&bucket);
                    } else {
                        guard.buckets.insert(bucket, entries);
                    }

                    guard.bump_bucket_epoch(bucket);
                }

                DataUpdateStatus::Unchanged
            }

            StructuredMutationDecision::Write { bytes, ops } => {
                let next_val = MemoryValue::from_raw_data(bytes);
                entries.insert(key.to_owned(), next_val);

                if let Err(reason) = write_bucket_entries(path, &entries) {
                    emit_write_failure(&reason, path);
                    mark_structured_conflicts_on_write_failure(
                        &mut guard,
                        bucket,
                        &structured_plan,
                    );
                    remove_pending_collection_ops_for_key(
                        &mut guard.pending_collection_ops,
                        bucket,
                        key,
                    );

                    if let Some(pending_writes) = guard.pending_writes.get_mut(&bucket) {
                        pending_writes.remove(key);

                        if pending_writes.is_empty() {
                            guard.pending_writes.remove(&bucket);
                        }
                    }

                    append_pending_structured_ops(
                        &mut guard.pending_structured_ops,
                        bucket,
                        key,
                        ops,
                    );
                    prune_pending_disk_bases(&mut guard, bucket);
                    guard.buckets.insert(bucket, entries);
                    guard.bump_bucket_epoch(bucket);
                    self.maybe_unsuppress_key_locked(&mut guard, key);
                    DataUpdateStatus::WriteFailed
                } else {
                    commit_bucket_replay_success(&mut guard, bucket, true, structured_plan);
                    guard.set_bucket_stamp(
                        bucket,
                        CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
                    );
                    guard.buckets.insert(bucket, entries);
                    guard.bump_bucket_epoch(bucket);
                    self.maybe_unsuppress_key_locked(&mut guard, key);
                    DataUpdateStatus::Persisted
                }
            }
        }
    }

    /// 持锁加载目标分桶并重放本桶挂起写操作、细粒度集合增量与结构化队列；分桶不可读时标记保护状态并返回 `None`。
    fn load_bucket_and_replay_for_data_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
    ) -> Option<BucketReplayStaging> {
        let clear_eval = self.evaluate_pending_bucket_clear_locked(guard, bucket);
        let clear_matched = clear_eval == PendingClearEvaluation::BaselineMatched;

        match self.load_bucket_for_write_locked(guard, bucket) {
            BucketDiskLoad::Unreadable(reason) => {
                guard.unreadable_buckets.insert(bucket);
                emit_protected_write_skipped(&reason, path);
                None
            }

            BucketDiskLoad::Missing => {
                guard.unreadable_buckets.remove(&bucket);

                let mut merged = BTreeMap::new();
                let (rw, _) = replay_pending_writes_for_bucket(
                    &mut merged,
                    guard.pending_writes.get_mut(&bucket),
                );
                let (rc, _) = replay_pending_collection_ops_for_bucket(
                    &mut merged,
                    guard.pending_collection_ops.get_mut(&bucket),
                );
                let plan = plan_structured_ops_replay_for_bucket(
                    &mut merged,
                    guard.pending_structured_ops.get(&bucket),
                );
                let did_replay = rw || rc || plan.applied || clear_matched;

                Some(BucketReplayStaging {
                    entries: merged,
                    raw_disk_entry: None,
                    replayed: did_replay,
                    structured_plan: plan,
                })
            }

            BucketDiskLoad::Loaded(mut loaded) => {
                guard.unreadable_buckets.remove(&bucket);

                let raw_entry = loaded.get(key).cloned();
                let (rw, _) = replay_pending_writes_for_bucket(
                    &mut loaded,
                    guard.pending_writes.get_mut(&bucket),
                );
                let (rc, _) = replay_pending_collection_ops_for_bucket(
                    &mut loaded,
                    guard.pending_collection_ops.get_mut(&bucket),
                );
                let plan = plan_structured_ops_replay_for_bucket(
                    &mut loaded,
                    guard.pending_structured_ops.get(&bucket),
                );
                let did_replay = rw || rc || plan.applied;

                Some(BucketReplayStaging {
                    entries: loaded,
                    raw_disk_entry: raw_entry,
                    replayed: did_replay,
                    structured_plan: plan,
                })
            }
        }
    }

    /// 将 `try_update_data` 产出的字节更新原子写入分桶文件；写盘失败时视事务标记记录挂起写操作。
    #[expect(
        clippy::too_many_arguments,
        reason = "持锁写入阶段需同时传递分桶上下文、事务标志、原始磁盘基线与结构化重放计划"
    )]
    fn commit_data_update_write_locked(
        &self,
        guard: &mut FilePersistenceState,
        bucket: StorageBucket,
        key: &str,
        path: &Path,
        transactional: bool,
        mut entries: BTreeMap<String, MemoryValue>,
        raw_disk_entry: Option<MemoryValue>,
        next_bytes: Vec<u8>,
        structured_plan: StructuredBucketReplayPlan,
    ) -> DataUpdateStatus {
        let next_val = MemoryValue::from_raw_data(next_bytes);

        entries.insert(key.to_owned(), next_val.clone());

        if let Err(reason) = write_bucket_entries(path, &entries) {
            emit_write_failure(&reason, path);
            mark_structured_conflicts_on_write_failure(guard, bucket, &structured_plan);

            if !transactional {
                set_pending_disk_base(
                    &mut guard.pending_disk_bases,
                    bucket,
                    key,
                    raw_disk_entry.clone(),
                );
                remove_pending_collection_ops_for_key(
                    &mut guard.pending_collection_ops,
                    bucket,
                    key,
                );
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                record_pending_write_with_disk_base(
                    &mut guard.pending_writes,
                    bucket,
                    key,
                    raw_disk_entry,
                    PendingWriteOp::Set(next_val),
                );
                prune_pending_disk_bases(guard, bucket);
                guard.buckets.insert(bucket, entries);
                guard.bump_bucket_epoch(bucket);
                self.maybe_unsuppress_key_locked(guard, key);
            }

            DataUpdateStatus::WriteFailed
        } else {
            commit_bucket_replay_success(guard, bucket, true, structured_plan);
            remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
            guard.set_bucket_stamp(
                bucket,
                CachedBucketStamp::from_disk_stamp(read_file_stamp(path)),
            );
            guard.buckets.insert(bucket, entries);
            guard.bump_bucket_epoch(bucket);
            self.maybe_unsuppress_key_locked(guard, key);
            DataUpdateStatus::Persisted
        }
    }

    /// 目录锁失败时处理 `try_update_data`：事务型直接失败，非事务型在内存分支记录挂起写操作。
    fn try_update_data_unlocked_fallback(
        &self,
        key: &str,
        bucket: StorageBucket,
        path: &Path,
        transactional: bool,
        legacy_bytes: Option<&[u8]>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
    ) -> DataUpdateStatus {
        if transactional {
            return DataUpdateStatus::WriteFailed;
        }

        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        if guard.unreadable_buckets.contains(&bucket) {
            let _ = mutator(RawDataEntry::Unusable);
            emit_protected_write_skipped("unreadable_bucket", path);
            return DataUpdateStatus::Protected;
        }

        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let empty_entries = BTreeMap::new();
        let entries = guard.buckets.get(&bucket).unwrap_or(&empty_entries);
        let decision =
            evaluate_data_mutator_for_map(entries, key, fallback_allowed, legacy_bytes, mutator);

        match decision {
            DataMutationDecision::ProtectCorrupted => {
                if matches!(
                    entries.get(key),
                    Some(value) if !matches!(value, MemoryValue::Data { .. })
                ) {
                    emit_protected_write_skipped("incompatible_value_type", path);
                }

                DataUpdateStatus::Protected
            }

            DataMutationDecision::Unchanged => DataUpdateStatus::Unchanged,

            DataMutationDecision::Write(next_bytes) => {
                let next_val = MemoryValue::from_raw_data(next_bytes);
                let base_for_pending = resolve_pending_base(&mut guard, bucket, key);

                remove_pending_collection_ops_for_key(
                    &mut guard.pending_collection_ops,
                    bucket,
                    key,
                );
                remove_pending_structured_ops_for_key(
                    &mut guard.pending_structured_ops,
                    bucket,
                    key,
                );
                record_pending_write_with_disk_base(
                    &mut guard.pending_writes,
                    bucket,
                    key,
                    base_for_pending,
                    PendingWriteOp::Set(next_val.clone()),
                );
                guard
                    .buckets
                    .entry(bucket)
                    .or_default()
                    .insert(key.to_owned(), next_val);
                guard.bump_bucket_epoch(bucket);
                record_pending_unsuppress_key(&mut guard, key);
                DataUpdateStatus::WriteFailed
            }
        }
    }

    /// 目录锁失败时处理 `try_update_structured_data`：损坏数据严格保护且不入队，有效变更按结构化操作入队等待重放。
    fn try_update_structured_data_unlocked_fallback(
        &self,
        key: &str,
        bucket: StorageBucket,
        path: &Path,
        legacy_bytes: Option<&[u8]>,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        let mut guard = self.state.lock().expect("file persistence lock poisoned");

        if guard.unreadable_buckets.contains(&bucket) {
            let _ = mutator(RawDataEntry::Unusable);
            emit_protected_write_skipped("unreadable_bucket", path);
            return DataUpdateStatus::Protected;
        }

        // 与锁内路径保持对称：该键已标记存在重放冲突时直接返回 `Conflict`，不向冲突队列继续追加操作也不污染内存缓存。
        if guard
            .pending_structured_ops
            .get(&bucket)
            .and_then(|map| map.get(key))
            .is_some_and(|queue| queue.has_conflict)
        {
            return DataUpdateStatus::Conflict;
        }

        let fallback_allowed = is_legacy_fallback_allowed_for(&guard, bucket, key);
        let empty_entries = BTreeMap::new();
        let entries = guard.buckets.get(&bucket).unwrap_or(&empty_entries);
        let decision = evaluate_structured_mutator_for_map(
            entries,
            key,
            fallback_allowed,
            legacy_bytes,
            mutator,
        );

        match decision {
            StructuredMutationDecision::ProtectCorrupted => {
                if matches!(
                    entries.get(key),
                    Some(value) if !matches!(value, MemoryValue::Data { .. })
                ) {
                    emit_protected_write_skipped("incompatible_value_type", path);
                }

                DataUpdateStatus::Protected
            }

            StructuredMutationDecision::Unchanged => DataUpdateStatus::Unchanged,

            StructuredMutationDecision::Write { bytes, ops } => {
                let next_val = MemoryValue::from_raw_data(bytes);

                remove_pending_collection_ops_for_key(
                    &mut guard.pending_collection_ops,
                    bucket,
                    key,
                );

                if let Some(pending_writes) = guard.pending_writes.get_mut(&bucket) {
                    pending_writes.remove(key);

                    if pending_writes.is_empty() {
                        guard.pending_writes.remove(&bucket);
                    }
                }

                append_pending_structured_ops(&mut guard.pending_structured_ops, bucket, key, ops);
                guard
                    .buckets
                    .entry(bucket)
                    .or_default()
                    .insert(key.to_owned(), next_val);
                guard.bump_bucket_epoch(bucket);
                record_pending_unsuppress_key(&mut guard, key);
                DataUpdateStatus::WriteFailed
            }
        }
    }

    /// 锁外按需预读旧存储中的原始二进制键字节（防止跨回调引发锁顺序反转）。
    fn preload_legacy_data_bytes_unlocked(
        &self,
        bucket: StorageBucket,
        key: &str,
    ) -> Option<Vec<u8>> {
        if self.migration_completed_fast.load(Ordering::Acquire) {
            return None;
        }

        let legacy_port = {
            let guard = self.state.lock().expect("file persistence lock poisoned");

            let has_in_memory = guard
                .buckets
                .get(&bucket)
                .is_some_and(|entries| entries.contains_key(key));

            if !has_in_memory && is_legacy_fallback_allowed_for(&guard, bucket, key) {
                guard.legacy_fallback.clone()
            } else {
                None
            }
        };

        legacy_port.and_then(|port| port.data(key))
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

            // 3. 分桶不含该键且仍依赖未迁移旧源时，若迁移标记不可读，无法安全确认旧源，返回不可用。
            if guard.completed_migration_version == 0
                && guard.legacy_fallback.is_some()
                && guard.migration_marker_unreadable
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
        self.write_value(key, MemoryValue::Bool(value));
    }

    fn set_integer(&self, key: &str, value: i64) {
        self.write_value(key, MemoryValue::Integer(value));
    }

    fn set_double(&self, key: &str, value: f64) {
        if !value.is_finite() {
            return;
        }

        self.write_value(key, MemoryValue::Double(value));
    }

    fn set_string(&self, key: &str, value: String) {
        self.write_value(key, MemoryValue::String(value));
    }

    fn set_string_array(&self, key: &str, value: Vec<String>) {
        self.write_value(key, MemoryValue::StringArray(value));
    }

    fn set_data(&self, key: &str, value: Vec<u8>) {
        self.write_value(key, MemoryValue::from_raw_data(value));
    }

    fn set_date(&self, key: &str, value: f64) {
        if !value.is_finite() {
            return;
        }

        self.write_value(key, MemoryValue::Date(value));
    }

    fn set_string_pairs(&self, key: &str, value: Vec<Vec<String>>) {
        self.write_value(key, MemoryValue::StringPairs(value));
    }

    fn set_string_dictionary(&self, key: &str, value: HashMap<String, String>) {
        self.write_value(
            key,
            MemoryValue::StringDictionary(value.into_iter().collect()),
        );
    }

    fn set_integer_dictionary(&self, key: &str, value: HashMap<String, i64>) {
        self.write_value(
            key,
            MemoryValue::IntegerDictionary(value.into_iter().collect()),
        );
    }

    fn set_double_dictionary(&self, key: &str, value: HashMap<String, f64>) {
        self.write_value(
            key,
            MemoryValue::DoubleDictionary(filter_finite_double_map(value)),
        );
    }

    fn set_nested_double_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, f64>>,
    ) {
        self.write_value(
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

        self.write_value(key, MemoryValue::NestedStringDictionary(sorted));
    }

    fn remove_object(&self, key: &str) {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path_ref(bucket);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            let mut guard = self.state.lock().expect("file persistence lock poisoned");

            self.flush_pending_clears_and_migration_ops_locked(&mut guard, Some(bucket));

            let clear_matched = self.evaluate_pending_bucket_clear_locked(&mut guard, bucket)
                == PendingClearEvaluation::BaselineMatched;

            match self.load_bucket_for_write_locked(&mut guard, bucket) {
                BucketDiskLoad::Unreadable(reason) => {
                    self.remove_object_unreadable_locked(&mut guard, bucket, key, path, &reason);
                }

                BucketDiskLoad::Missing => {
                    self.remove_object_missing_locked(&mut guard, bucket, key, path, clear_matched);
                }

                BucketDiskLoad::Loaded(disk_entries) => {
                    self.remove_object_loaded_locked(&mut guard, bucket, key, path, disk_entries);
                }
            }
        });

        if let Err(err) = locked {
            emit_write_failure(&sanitize_io_reason(&err), path);
            self.remove_object_unlocked_fallback(bucket, key);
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

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            // `try_update_data_locked` 在返回前已释放 `self.state` 锁；
            // 在释放跨实例 `.storage.lock` 之前执行 `on_settled`，确保凭据回滚或清理处于同一写锁边界内。
            let status = self.try_update_data_locked(
                key,
                bucket,
                path,
                transactional,
                legacy_bytes.as_deref(),
                mutator,
            );
            on_settled(status);
            status
        });

        match locked {
            Ok(status) => status,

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

    fn try_update_structured_data(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        let bucket = StorageBucket::for_key(key);
        let path = self.bucket_path_ref(bucket);
        let legacy_bytes = self.preload_legacy_data_bytes_unlocked(bucket, key);

        let locked = with_storage_dir_lock(&self.application_support_dir, || {
            self.try_update_structured_data_locked(
                key,
                bucket,
                path,
                legacy_bytes.as_deref(),
                mutator,
            )
        });

        match locked {
            Ok(status) => status,

            Err(err) => {
                emit_write_failure(&sanitize_io_reason(&err), path);
                self.try_update_structured_data_unlocked_fallback(
                    key,
                    bucket,
                    path,
                    legacy_bytes.as_deref(),
                    mutator,
                )
            }
        }
    }

    fn has_pending_conflict(&self, key: &str) -> bool {
        self.has_pending_conflict_for_key(key)
    }

    fn clear_pending_for_key(&self, key: &str) {
        self.clear_pending_state_for_key(key);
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

    fn update_string_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>,
    ) {
        self.execute_dictionary_update(key, DictUpdateKind::String(mutator));
    }

    fn update_integer_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>,
    ) {
        self.execute_dictionary_update(key, DictUpdateKind::Integer(mutator));
    }

    fn update_double_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>,
    ) {
        self.execute_dictionary_update(key, DictUpdateKind::Double(mutator));
    }

    fn update_nested_double_dictionary(&self, key: &str, mutator: NestedDoubleMapMutator<'_>) {
        self.execute_dictionary_update(key, DictUpdateKind::NestedDouble(mutator));
    }

    fn update_nested_string_dictionary(&self, key: &str, mutator: NestedStringMapMutator<'_>) {
        self.execute_dictionary_update(key, DictUpdateKind::NestedString(mutator));
    }
}

/// 细粒度集合 / 字典单项原子操作请求描述。
enum CollectionOp {
    /// 插入或移除 `StringArray` 成员。
    StringSetMember {
        /// 成员字符串。
        member: String,

        /// `true` 表示插入，`false` 表示移除。
        present: bool,
    },

    /// 更新或移除字符串字典中的单条记录。
    StringDictEntry {
        /// 子键名。
        entry_key: String,

        /// 新值；`None` 表示移除。
        value: Option<String>,
    },

    /// 原子取出字符串字典中的单条记录，字典取空时删除外层键。
    TakeStringDictEntry {
        /// 子键名。
        entry_key: String,
    },

    /// 更新或移除整数字典中的单条记录。
    IntegerDictEntry {
        /// 子键名。
        entry_key: String,

        /// 新值；`None` 表示移除。
        value: Option<i64>,
    },

    /// 更新或移除浮点数字典中的单条记录。
    DoubleDictEntry {
        /// 子键名。
        entry_key: String,

        /// 新值；`None` 表示移除。
        value: Option<f64>,
    },

    /// 更新或移除嵌套浮点数字典中的单条内层记录。
    NestedDoubleDictEntry {
        /// 外层键名。
        outer_key: String,

        /// 内层键名。
        inner_key: String,

        /// 新值；`None` 表示移除。
        value: Option<f64>,
    },

    /// 更新、移除或仅不存在时插入嵌套字符串字典中的单条记录。
    NestedStringDictEntry {
        /// 子键名。
        entry_key: String,

        /// 新值；`None` 表示移除。
        value: Option<BTreeMap<String, String>>,

        /// `true` 时仅在 `entry_key` 尚未存在时插入。
        only_if_absent: bool,
    },
}

impl CollectionOp {
    /// 检查目标 `MemoryValue` 变体是否与本次细粒度集合操作兼容。
    fn is_compatible_with(&self, value: &MemoryValue) -> bool {
        match self {
            Self::StringSetMember { .. } => matches!(value, MemoryValue::StringArray(_)),
            Self::StringDictEntry { .. } | Self::TakeStringDictEntry { .. } => {
                matches!(value, MemoryValue::StringDictionary(_))
            }
            Self::IntegerDictEntry { .. } => matches!(value, MemoryValue::IntegerDictionary(_)),
            Self::DoubleDictEntry { .. } => matches!(value, MemoryValue::DoubleDictionary(_)),
            Self::NestedDoubleDictEntry { .. } => {
                matches!(value, MemoryValue::NestedDoubleDictionary(_))
            }
            Self::NestedStringDictEntry { .. } => {
                matches!(value, MemoryValue::NestedStringDictionary(_))
            }
        }
    }
}

/// 细粒度集合操作的返回值载荷。
#[derive(Default)]
struct CollectionOpResult {
    /// `take_string_dictionary_entry` 取出的旧值。
    taken_string: Option<String>,

    /// `insert_nested_string_dictionary_entry_if_absent` 是否实际完成插入。
    inserted: bool,
}

/// 细粒度集合操作对分桶表的变更结果摘要。
struct CollectionApplyOutcome {
    /// 返回给调用方的结果载荷。
    result: CollectionOpResult,

    /// 分桶是否发生了实际持久化变更。
    changed: bool,

    /// 本次操作是否导致整个外层 `key` 被移除。
    whole_key_removed: bool,
}

/// 锁内整字典原子重映射的强类型分发包装。
enum DictUpdateKind<'a> {
    /// 字符串字典重映射。
    String(&'a mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>),

    /// 整数字典重映射。
    Integer(&'a mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>),

    /// 浮点数字典重映射。
    Double(&'a mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>),

    /// 嵌套浮点数字典重映射。
    NestedDouble(NestedDoubleMapMutator<'a>),

    /// 嵌套字符串字典重映射。
    NestedString(NestedStringMapMutator<'a>),
}

impl DictUpdateKind<'_> {
    /// 在锁外从旧存储读取对应强类型字典。
    fn read_legacy(&self, legacy: &dyn PersistencePort, key: &str) -> Option<MemoryValue> {
        match self {
            Self::String(_) => legacy
                .string_dictionary(key)
                .map(|map| MemoryValue::StringDictionary(map.into_iter().collect())),

            Self::Integer(_) => legacy
                .integer_dictionary(key)
                .map(|map| MemoryValue::IntegerDictionary(map.into_iter().collect())),

            Self::Double(_) => legacy
                .double_dictionary(key)
                .map(|map| MemoryValue::DoubleDictionary(filter_finite_double_map(map))),

            Self::NestedDouble(_) => legacy.nested_double_dictionary(key).map(|map| {
                MemoryValue::NestedDoubleDictionary(filter_finite_nested_double_map(map))
            }),

            Self::NestedString(_) => legacy.nested_string_dictionary(key).map(|map| {
                MemoryValue::NestedStringDictionary(
                    map.into_iter()
                        .map(|(outer, inner)| (outer, inner.into_iter().collect()))
                        .collect(),
                )
            }),
        }
    }

    /// 检查当前内存或磁盘值是否与目标字典类型一致。
    fn is_compatible(&self, value: &MemoryValue) -> bool {
        match self {
            Self::String(_) => matches!(value, MemoryValue::StringDictionary(_)),
            Self::Integer(_) => matches!(value, MemoryValue::IntegerDictionary(_)),
            Self::Double(_) => matches!(value, MemoryValue::DoubleDictionary(_)),
            Self::NestedDouble(_) => matches!(value, MemoryValue::NestedDoubleDictionary(_)),
            Self::NestedString(_) => matches!(value, MemoryValue::NestedStringDictionary(_)),
        }
    }

    /// 对兼容值执行重映射回调，返回新生成的 `MemoryValue`；未请求修改时返回 `None`。
    fn apply(&mut self, value: &MemoryValue) -> Option<MemoryValue> {
        match (self, value) {
            (Self::String(mutator), MemoryValue::StringDictionary(map)) => {
                let input: HashMap<String, String> =
                    map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                mutator(input).map(|next| MemoryValue::StringDictionary(next.into_iter().collect()))
            }

            (Self::Integer(mutator), MemoryValue::IntegerDictionary(map)) => {
                let input: HashMap<String, i64> =
                    map.iter().map(|(k, v)| (k.clone(), *v)).collect();
                mutator(input)
                    .map(|next| MemoryValue::IntegerDictionary(next.into_iter().collect()))
            }

            (Self::Double(mutator), MemoryValue::DoubleDictionary(map)) => {
                let input: HashMap<String, f64> =
                    map.iter().map(|(k, v)| (k.clone(), *v)).collect();
                mutator(input)
                    .map(|next| MemoryValue::DoubleDictionary(filter_finite_double_map(next)))
            }

            (Self::NestedDouble(mutator), MemoryValue::NestedDoubleDictionary(map)) => {
                let input: HashMap<String, HashMap<String, f64>> = map
                    .iter()
                    .map(|(outer, inner)| {
                        (
                            outer.clone(),
                            inner.iter().map(|(k, v)| (k.clone(), *v)).collect(),
                        )
                    })
                    .collect();
                mutator(input).map(|next| {
                    MemoryValue::NestedDoubleDictionary(filter_finite_nested_double_map(next))
                })
            }

            (Self::NestedString(mutator), MemoryValue::NestedStringDictionary(map)) => {
                let input: HashMap<String, HashMap<String, String>> = map
                    .iter()
                    .map(|(outer, inner)| {
                        (
                            outer.clone(),
                            inner.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                        )
                    })
                    .collect();
                mutator(input).map(|next| {
                    MemoryValue::NestedStringDictionary(
                        next.into_iter()
                            .map(|(outer, inner)| (outer, inner.into_iter().collect()))
                            .collect(),
                    )
                })
            }

            _ => None,
        }
    }
}

/// 判断给定分桶当前是否允许在缺失键时回退读取只读旧存储。
fn is_legacy_fallback_allowed_for(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) -> bool {
    guard.completed_migration_version == 0
        && !guard.migration_marker_unreadable
        && !guard.unreadable_buckets.contains(&bucket)
        && !guard.suppressed_legacy_keys.contains(key)
        && !guard.legacy_all_suppressed
        && !(guard.legacy_settings_suppressed && !bucket.is_user_data())
        && !guard.pending_bucket_clears.contains_key(&bucket)
}

/// 当挂起的 `clear_all()` 全部目标分桶、归档与迁移标记彻底清理完毕时，永久解绑 `legacy_fallback`。
fn finalize_completed_clear_all_locked(guard: &mut FilePersistenceState) {
    if guard.legacy_all_suppressed
        && guard.pending_bucket_clears.is_empty()
        && guard.pending_archive_clear.is_none()
        && !guard.pending_migration_marker_write
    {
        guard.legacy_fallback = None;
        guard.legacy_all_suppressed = false;
        guard.suppressed_legacy_keys.clear();
        guard.suppressed_disk_bases.clear();
        guard.pending_migration_ops.clear();
        guard.legacy_settings_suppressed = true;
    }
}

/// 判断指定分桶中的单个键当前是否带有尚未判定冲突、需要保留本地内存乐观视图的待落盘写操作。
fn key_has_unconflicted_local_pending(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) -> bool {
    guard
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
            .is_some_and(|queue| !queue.is_empty() && !queue.has_conflict)
}

/// 收集指定分桶内所有尚未判定冲突、需在磁盘重读后保留本地内存视图的键集合。
fn unconflicted_pending_keys_in_bucket(
    guard: &FilePersistenceState,
    bucket: StorageBucket,
) -> HashSet<String> {
    let mut keys = HashSet::new();

    if let Some(map) = guard.pending_writes.get(&bucket) {
        keys.extend(map.keys().cloned());
    }

    if let Some(map) = guard.pending_collection_ops.get(&bucket) {
        keys.extend(map.keys().cloned());
    }

    if let Some(map) = guard.pending_structured_ops.get(&bucket) {
        for (key, queue) in map {
            if !queue.is_empty() && !queue.has_conflict {
                keys.insert(key.clone());
            }
        }
    }

    keys
}

/// 将从磁盘一致性重读到的分桶条目发布到内存缓存，同时保留桶内个别未冲突待写键的本地乐观视图。
fn apply_disk_bucket_with_local_overlay(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    mut disk_entries: BTreeMap<String, MemoryValue>,
) {
    let preserved_keys = unconflicted_pending_keys_in_bucket(guard, bucket);

    if !preserved_keys.is_empty() {
        let local_map = guard.buckets.get(&bucket);

        for key in &preserved_keys {
            match local_map.and_then(|map| map.get(key)).cloned() {
                Some(local_val) => {
                    disk_entries.insert(key.clone(), local_val);
                }

                None => {
                    disk_entries.remove(key);
                }
            }
        }
    }

    if disk_entries.is_empty() {
        guard.buckets.remove(&bucket);
    } else {
        guard.buckets.insert(bucket, disk_entries);
    }
}

/// 取消挂起清理时，以真实磁盘条目为底板修正清理挂起期间捕获为空的基线，并将本地待写操作叠加到内存视图。
fn rebase_and_overlay_bucket_pending(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    merged: &mut BTreeMap<String, MemoryValue>,
) {
    if let Some(pending_writes) = guard.pending_writes.get_mut(&bucket) {
        for (key, pending) in pending_writes.iter_mut() {
            let disk_val = merged.get(key).cloned();

            if pending.base.is_none() && disk_val.is_some() {
                pending.base = disk_val.clone();
                set_pending_disk_base(&mut guard.pending_disk_bases, bucket, key, disk_val);
            }

            match &pending.op {
                PendingWriteOp::Set(val) => {
                    merged.insert(key.clone(), val.clone());
                }

                PendingWriteOp::Remove => {
                    merged.remove(key);
                }
            }
        }
    }

    if let Some(pending_collections) = guard.pending_collection_ops.get_mut(&bucket) {
        for (key, col_ops) in pending_collections.iter_mut() {
            let disk_val = merged.get(key).cloned();

            if guard
                .pending_disk_bases
                .get(&bucket)
                .and_then(|map| map.get(key))
                .is_some_and(Option::is_none)
                && disk_val.is_some()
            {
                set_pending_disk_base(&mut guard.pending_disk_bases, bucket, key, disk_val);
            }

            overlay_and_rebase_pending_collection_ops(merged, key, col_ops);
        }
    }

    if guard.pending_structured_ops.contains_key(&bucket) {
        let _ = plan_structured_ops_replay_for_bucket(
            merged,
            guard.pending_structured_ops.get(&bucket),
        );
    }
}

/// 将清理失败后累积的细粒度集合待写操作重新对齐真实磁盘基线，并叠加到取消清理后的内存视图。
fn overlay_and_rebase_pending_collection_ops(
    merged: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    ops: &mut PendingCollectionOps,
) {
    match ops {
        PendingCollectionOps::StringSet(member_ops) => {
            let mut items = match merged.get(key) {
                Some(MemoryValue::StringArray(arr)) => arr.clone(),
                None => Vec::new(),
                Some(_) => return,
            };

            for (member, (base_present, target_present)) in member_ops.iter_mut() {
                let disk_present = items.iter().any(|existing| existing == member);

                if !*base_present && disk_present {
                    *base_present = true;
                }

                if *target_present {
                    if !disk_present {
                        items.push(member.clone());
                    }
                } else {
                    items.retain(|existing| existing != member);
                }
            }

            items.sort();
            items.dedup();
            merged.insert(key.to_owned(), MemoryValue::StringArray(items));
        }

        PendingCollectionOps::StringDict {
            entries: entry_ops,
            remove_if_empty,
        } => {
            let mut map = match merged.get(key) {
                Some(MemoryValue::StringDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return,
            };

            for (sub_key, (base_val, target_val)) in entry_ops.iter_mut() {
                if base_val.is_none()
                    && let Some(disk_sub) = map.get(sub_key).cloned()
                {
                    *base_val = Some(disk_sub);
                }

                match target_val {
                    Some(val) => {
                        map.insert(sub_key.clone(), val.clone());
                    }

                    None => {
                        map.remove(sub_key);
                    }
                }
            }

            if *remove_if_empty && map.is_empty() {
                merged.remove(key);
            } else {
                merged.insert(key.to_owned(), MemoryValue::StringDictionary(map));
            }
        }

        PendingCollectionOps::IntegerDict(entry_ops) => {
            let mut map = match merged.get(key) {
                Some(MemoryValue::IntegerDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return,
            };

            for (sub_key, (base_val, target_val)) in entry_ops.iter_mut() {
                if base_val.is_none()
                    && let Some(disk_sub) = map.get(sub_key).copied()
                {
                    *base_val = Some(disk_sub);
                }

                match target_val {
                    Some(val) => {
                        map.insert(sub_key.clone(), *val);
                    }

                    None => {
                        map.remove(sub_key);
                    }
                }
            }

            merged.insert(key.to_owned(), MemoryValue::IntegerDictionary(map));
        }

        PendingCollectionOps::DoubleDict(entry_ops) => {
            let mut map = match merged.get(key) {
                Some(MemoryValue::DoubleDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return,
            };

            for (sub_key, (base_val, target_val)) in entry_ops.iter_mut() {
                if base_val.is_none()
                    && let Some(disk_sub) = map.get(sub_key).copied()
                {
                    *base_val = Some(disk_sub);
                }

                match target_val {
                    Some(val) if val.is_finite() => {
                        map.insert(sub_key.clone(), *val);
                    }

                    Some(_) => {}

                    None => {
                        map.remove(sub_key);
                    }
                }
            }

            merged.insert(key.to_owned(), MemoryValue::DoubleDictionary(map));
        }

        PendingCollectionOps::NestedDoubleDict(entry_ops) => {
            let mut map = match merged.get(key) {
                Some(MemoryValue::NestedDoubleDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return,
            };

            for ((outer_key, inner_key), (base_val, target_val)) in entry_ops.iter_mut() {
                if base_val.is_none()
                    && let Some(disk_sub) = map
                        .get(outer_key)
                        .and_then(|inner| inner.get(inner_key))
                        .copied()
                {
                    *base_val = Some(disk_sub);
                }

                match target_val {
                    Some(val) if val.is_finite() => {
                        map.entry(outer_key.clone())
                            .or_default()
                            .insert(inner_key.clone(), *val);
                    }

                    Some(_) => {}

                    None => {
                        if let Some(inner) = map.get_mut(outer_key) {
                            inner.remove(inner_key);

                            if inner.is_empty() {
                                map.remove(outer_key);
                            }
                        }
                    }
                }
            }

            merged.insert(key.to_owned(), MemoryValue::NestedDoubleDictionary(map));
        }

        PendingCollectionOps::NestedStringDict(entry_ops) => {
            let mut map = match merged.get(key) {
                Some(MemoryValue::NestedStringDictionary(existing)) => existing.clone(),
                None => BTreeMap::new(),
                Some(_) => return,
            };

            for (sub_key, (base_val, target_val)) in entry_ops.iter_mut() {
                if base_val.is_none()
                    && let Some(disk_sub) = map.get(sub_key).cloned()
                {
                    *base_val = Some(disk_sub);
                }

                match target_val {
                    Some(val) => {
                        map.insert(sub_key.clone(), val.clone());
                    }

                    None => {
                        map.remove(sub_key);
                    }
                }
            }

            merged.insert(key.to_owned(), MemoryValue::NestedStringDictionary(map));
        }
    }
}

/// 判断分桶是否存在尚未判定冲突、仍待核对执行的延迟清理意图。
fn has_active_pending_clear(guard: &FilePersistenceState, bucket: StorageBucket) -> bool {
    guard
        .pending_bucket_clears
        .get(&bucket)
        .is_some_and(|clear| !matches!(clear, PendingBucketClear::Conflicted))
}

/// 判断分桶的延迟清理意图是否已因并发磁盘偏离而进入冲突态。
fn has_conflicted_pending_clear(guard: &FilePersistenceState, bucket: StorageBucket) -> bool {
    matches!(
        guard.pending_bucket_clears.get(&bucket),
        Some(PendingBucketClear::Conflicted)
    )
}

/// 仅当分桶的延迟清理尚未进入冲突态时将其移除；冲突态保留直至用户显式重试重置或清空。
fn clear_resolved_pending_bucket_clear(guard: &mut FilePersistenceState, bucket: StorageBucket) {
    if !has_conflicted_pending_clear(guard, bucket) {
        guard.pending_bucket_clears.remove(&bucket);
    }
}

/// 判断分桶是否存在尚未落盘或尚未核对完的本地挂起状态（已转冲突的延迟清理不阻断正常读刷新）。
fn bucket_has_local_pending(guard: &FilePersistenceState, bucket: StorageBucket) -> bool {
    has_active_pending_clear(guard, bucket)
        || guard
            .pending_writes
            .get(&bucket)
            .is_some_and(|map| !map.is_empty())
        || guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|map| !map.is_empty())
        || guard
            .pending_structured_ops
            .get(&bucket)
            .is_some_and(|map| map.values().any(|queue| !queue.is_empty()))
}

/// 将成功写盘后的结构化队列剩余冲突项写回状态表，空队列及时清理。
fn commit_structured_replay_plan(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    plan: StructuredBucketReplayPlan,
) {
    if plan.remaining_queues.is_empty() {
        guard.pending_structured_ops.remove(&bucket);
    } else {
        guard
            .pending_structured_ops
            .insert(bucket, plan.remaining_queues);
    }
}

/// 分桶重放并落盘成功后，清理已提交的挂起缓冲并保留冲突态的延迟清理与结构化冲突项。
fn commit_bucket_replay_success(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    clear_pending_bucket_flag: bool,
    structured_plan: StructuredBucketReplayPlan,
) {
    guard.pending_writes.remove(&bucket);
    guard.pending_collection_ops.remove(&bucket);
    guard.pending_disk_bases.remove(&bucket);
    commit_structured_replay_plan(guard, bucket, structured_plan);

    if clear_pending_bucket_flag {
        clear_resolved_pending_bucket_clear(guard, bucket);
    }
}

/// 写盘失败时保持全部结构化待补偿操作原样不丢弃，仅将本次推演发现冲突的键标记为 `has_conflict = true`。
fn mark_structured_conflicts_on_write_failure(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    plan: &StructuredBucketReplayPlan,
) {
    if plan.conflicted_keys.is_empty() {
        return;
    }

    if let Some(bucket_queues) = guard.pending_structured_ops.get_mut(&bucket) {
        for key in &plan.conflicted_keys {
            if let Some(queue) = bucket_queues.get_mut(key) {
                queue.has_conflict = true;
            }
        }
    }
}

/// 清理指定键名之前累积的结构化业务集合待补偿队列（整键覆写、删除或显式放弃冲突时调用）。
fn remove_pending_structured_ops_for_key(
    pending_ops: &mut HashMap<StorageBucket, BTreeMap<String, PendingStructuredQueue>>,
    bucket: StorageBucket,
    key: &str,
) {
    if let Some(bucket_map) = pending_ops.get_mut(&bucket) {
        bucket_map.remove(key);

        if bucket_map.is_empty() {
            pending_ops.remove(&bucket);
        }
    }
}

/// 向指定键的结构化待补偿队列末尾按顺序追加操作。
fn append_pending_structured_ops(
    pending_ops: &mut HashMap<StorageBucket, BTreeMap<String, PendingStructuredQueue>>,
    bucket: StorageBucket,
    key: &str,
    mut ops: Vec<StructuredCollectionOp>,
) {
    if ops.is_empty() {
        return;
    }

    let queue = pending_ops
        .entry(bucket)
        .or_default()
        .entry(key.to_owned())
        .or_default();
    queue.ops.append(&mut ops);
}

/// 在全量初始迁移时把挂起删除屏蔽、整键写、集合增量与结构化队列重放到磁盘快照，并剔除仍匹配的被删键。
fn apply_pending_onto_migration_buckets(
    guard: &mut FilePersistenceState,
    merged_buckets: &mut HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    effective_suppressed: &mut BTreeSet<String>,
    effective_disk_bases: &mut BTreeMap<String, Option<PersistedValue>>,
    effective_settings_suppressed: &mut bool,
) -> HashMap<StorageBucket, StructuredBucketReplayPlan> {
    // 在重放未落盘写操作前，先用真实磁盘快照校验 `pending_migration_ops` 中的删除屏蔽基准。
    let disk_before_replay = merged_buckets.clone();
    let mut structured_plans = HashMap::new();

    apply_pending_migration_ops_with_disk(
        effective_suppressed,
        effective_disk_bases,
        effective_settings_suppressed,
        &guard.pending_migration_ops,
        &disk_before_replay,
    );

    for bucket in StorageBucket::ALL {
        let has_pending_writes = guard
            .pending_writes
            .get(&bucket)
            .is_some_and(|pending| !pending.is_empty());
        let has_pending_collections = guard
            .pending_collection_ops
            .get(&bucket)
            .is_some_and(|pending| !pending.is_empty());
        let has_pending_structured = guard
            .pending_structured_ops
            .get(&bucket)
            .is_some_and(|pending| pending.values().any(|queue| !queue.is_empty()));

        if has_pending_writes || has_pending_collections || has_pending_structured {
            let target_bucket = merged_buckets.entry(bucket).or_default();
            let (_, removed_by_writes) = replay_pending_writes_for_bucket(
                target_bucket,
                guard.pending_writes.get_mut(&bucket),
            );
            let (_, removed_by_collections) = replay_pending_collection_ops_for_bucket(
                target_bucket,
                guard.pending_collection_ops.get_mut(&bucket),
            );
            let plan = plan_structured_ops_replay_for_bucket(
                target_bucket,
                guard.pending_structured_ops.get(&bucket),
            );
            structured_plans.insert(bucket, plan);

            for removed_key in removed_by_writes.into_iter().chain(removed_by_collections) {
                if effective_suppressed.contains(&removed_key) {
                    effective_disk_bases.insert(removed_key, None);
                }
            }
        }

        if let Some(entries) = merged_buckets.get_mut(&bucket) {
            entries.retain(|key, value| {
                if !effective_suppressed.contains(key) {
                    return true;
                }

                // 仅当当前磁盘值与删除时的基准语义相等时才移除，防止误删并发实例写入的新值。
                if let Some(expected_base) = effective_disk_bases.get(key) {
                    let current_persisted = value.to_persisted();

                    !persisted_values_semantically_equal(
                        Some(&current_persisted),
                        expected_base.as_ref(),
                    )
                } else {
                    false
                }
            });

            if entries.is_empty() {
                merged_buckets.remove(&bucket);
            }
        }
    }

    structured_plans
}

/// 将旧存储快照并入初始迁移结果，保留磁盘与待补偿写入中的新值并跳过已屏蔽或已重置的设置键。
fn merge_legacy_snapshot_into_buckets(
    merged_buckets: &mut HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    extracted: BTreeMap<StorageBucket, BTreeMap<String, MemoryValue>>,
    effective_suppressed: &BTreeSet<String>,
    effective_settings_suppressed: bool,
) {
    for (bucket, entries) in extracted {
        if effective_settings_suppressed && !bucket.is_user_data() {
            continue;
        }

        let target_bucket = merged_buckets.entry(bucket).or_default();

        for (key, value) in entries {
            if effective_suppressed.contains(&key) {
                continue;
            }

            target_bucket.entry(key).or_insert(value);
        }

        if target_bucket.is_empty() {
            merged_buckets.remove(&bucket);
        }
    }
}

/// 持锁执行 `remove_object` 写盘或删文件失败时，统一登记真实磁盘基线与 `Remove` 挂起操作。
fn record_locked_remove_failure(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
    disk_base: Option<MemoryValue>,
) {
    set_pending_disk_base(
        &mut guard.pending_disk_bases,
        bucket,
        key,
        disk_base.clone(),
    );
    remove_pending_collection_ops_for_key(&mut guard.pending_collection_ops, bucket, key);
    remove_pending_structured_ops_for_key(&mut guard.pending_structured_ops, bucket, key);
    record_pending_write_with_disk_base(
        &mut guard.pending_writes,
        bucket,
        key,
        disk_base,
        PendingWriteOp::Remove,
    );
    prune_pending_disk_bases(guard, bucket);
}

/// 根据分桶当前键值或旧源字节调用 `try_update_data` 回调。
fn evaluate_data_mutator_for_map(
    entries: &BTreeMap<String, MemoryValue>,
    key: &str,
    fallback_allowed: bool,
    legacy_bytes: Option<&[u8]>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
) -> DataMutationDecision {
    match entries.get(key) {
        Some(MemoryValue::Data { raw_bytes, .. }) => {
            mutator(RawDataEntry::Bytes(raw_bytes.as_slice()))
        }

        Some(_) => {
            let _ = mutator(RawDataEntry::Unusable);
            DataMutationDecision::ProtectCorrupted
        }

        None => {
            if fallback_allowed && let Some(bytes) = legacy_bytes {
                mutator(RawDataEntry::Bytes(bytes))
            } else {
                mutator(RawDataEntry::Missing)
            }
        }
    }
}

/// 根据分桶当前键值或旧源字节调用 `try_update_structured_data` 回调。
fn evaluate_structured_mutator_for_map(
    entries: &BTreeMap<String, MemoryValue>,
    key: &str,
    fallback_allowed: bool,
    legacy_bytes: Option<&[u8]>,
    mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
) -> StructuredMutationDecision {
    match entries.get(key) {
        Some(MemoryValue::Data { raw_bytes, .. }) => {
            mutator(RawDataEntry::Bytes(raw_bytes.as_slice()))
        }

        Some(_) => {
            let _ = mutator(RawDataEntry::Unusable);
            StructuredMutationDecision::ProtectCorrupted
        }

        None => {
            if fallback_allowed && let Some(bytes) = legacy_bytes {
                mutator(RawDataEntry::Bytes(bytes))
            } else {
                mutator(RawDataEntry::Missing)
            }
        }
    }
}

/// 在锁外从旧存储预读与细粒度集合操作对应的初始 `MemoryValue`。
fn read_legacy_collection_value(
    legacy: &dyn PersistencePort,
    key: &str,
    op: &CollectionOp,
) -> Option<MemoryValue> {
    match op {
        CollectionOp::StringSetMember { .. } => {
            legacy.string_array(key).map(MemoryValue::StringArray)
        }

        CollectionOp::StringDictEntry { .. } | CollectionOp::TakeStringDictEntry { .. } => legacy
            .string_dictionary(key)
            .map(|map| MemoryValue::StringDictionary(map.into_iter().collect())),

        CollectionOp::IntegerDictEntry { .. } => legacy
            .integer_dictionary(key)
            .map(|map| MemoryValue::IntegerDictionary(map.into_iter().collect())),

        CollectionOp::DoubleDictEntry { .. } => legacy
            .double_dictionary(key)
            .map(|map| MemoryValue::DoubleDictionary(filter_finite_double_map(map))),

        CollectionOp::NestedDoubleDictEntry { .. } => legacy
            .nested_double_dictionary(key)
            .map(|map| MemoryValue::NestedDoubleDictionary(filter_finite_nested_double_map(map))),

        CollectionOp::NestedStringDictEntry { .. } => {
            legacy.nested_string_dictionary(key).map(|map| {
                MemoryValue::NestedStringDictionary(
                    map.into_iter()
                        .map(|(outer, inner)| (outer, inner.into_iter().collect()))
                        .collect(),
                )
            })
        }
    }
}

/// 将细粒度集合操作直接应用到已校验兼容性的分桶键值表上。
fn apply_collection_op_to_map(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    op: &CollectionOp,
) -> CollectionApplyOutcome {
    match op {
        CollectionOp::StringSetMember { member, present } => {
            apply_string_set_op(entries, key, member, *present)
        }

        CollectionOp::StringDictEntry { entry_key, value } => {
            apply_string_dict_op(entries, key, entry_key, value.as_deref())
        }

        CollectionOp::TakeStringDictEntry { entry_key } => {
            apply_take_string_dict_op(entries, key, entry_key)
        }

        CollectionOp::IntegerDictEntry { entry_key, value } => {
            apply_integer_dict_op(entries, key, entry_key, *value)
        }

        CollectionOp::DoubleDictEntry { entry_key, value } => {
            apply_double_dict_op(entries, key, entry_key, *value)
        }

        CollectionOp::NestedDoubleDictEntry {
            outer_key,
            inner_key,
            value,
        } => apply_nested_double_dict_op(entries, key, outer_key, inner_key, *value),

        CollectionOp::NestedStringDictEntry {
            entry_key,
            value,
            only_if_absent,
        } => apply_nested_string_dict_op(entries, key, entry_key, value.as_ref(), *only_if_absent),
    }
}

/// 构造无变更的集合操作结果。
fn unchanged_collection_outcome() -> CollectionApplyOutcome {
    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed: false,
        whole_key_removed: false,
    }
}

/// 应用 `StringArray` 集合成员增删。
fn apply_string_set_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    member: &str,
    present: bool,
) -> CollectionApplyOutcome {
    let mut items = match entries.get(key) {
        Some(MemoryValue::StringArray(existing)) => existing.clone(),

        None if present => Vec::new(),

        None | Some(_) => return unchanged_collection_outcome(),
    };

    let before = items.clone();

    if present {
        if !items.iter().any(|existing| existing == member) {
            items.push(member.to_owned());
        }
    } else {
        items.retain(|existing| existing != member);
    }

    items.sort();
    items.dedup();

    if items == before && entries.contains_key(key) {
        return unchanged_collection_outcome();
    }

    entries.insert(key.to_owned(), MemoryValue::StringArray(items));
    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed: true,
        whole_key_removed: false,
    }
}

/// 应用 `StringDictionary` 单项更新或删除。
fn apply_string_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
    value: Option<&str>,
) -> CollectionApplyOutcome {
    let Some(map) = ensure_string_dict_entry_target(entries, key, value.is_some()) else {
        return unchanged_collection_outcome();
    };

    let changed = match value {
        Some(val) => {
            map.get(entry_key).map(String::as_str) != Some(val) && {
                map.insert(entry_key.to_owned(), val.to_owned());
                true
            }
        }

        None => map.remove(entry_key).is_some(),
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 应用 `StringDictionary` 单项原子取出；字典取空时移除整键。
fn apply_take_string_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
) -> CollectionApplyOutcome {
    let Some(MemoryValue::StringDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    let Some(taken) = map.remove(entry_key) else {
        return unchanged_collection_outcome();
    };

    let whole_key_removed = if map.is_empty() {
        entries.remove(key);
        true
    } else {
        false
    };

    CollectionApplyOutcome {
        result: CollectionOpResult {
            taken_string: Some(taken),
            inserted: false,
        },
        changed: true,
        whole_key_removed,
    }
}

/// 应用 `IntegerDictionary` 单项更新或删除。
fn apply_integer_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
    value: Option<i64>,
) -> CollectionApplyOutcome {
    if !entries.contains_key(key) {
        let Some(val) = value else {
            return unchanged_collection_outcome();
        };

        let mut map = BTreeMap::new();
        map.insert(entry_key.to_owned(), val);
        entries.insert(key.to_owned(), MemoryValue::IntegerDictionary(map));

        return CollectionApplyOutcome {
            result: CollectionOpResult::default(),
            changed: true,
            whole_key_removed: false,
        };
    }

    let Some(MemoryValue::IntegerDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    let changed = match value {
        Some(val) => map.insert(entry_key.to_owned(), val) != Some(val),
        None => map.remove(entry_key).is_some(),
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 应用 `DoubleDictionary` 单项更新或删除。
fn apply_double_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
    value: Option<f64>,
) -> CollectionApplyOutcome {
    if !entries.contains_key(key) {
        let Some(val) = value else {
            return unchanged_collection_outcome();
        };

        let mut map = BTreeMap::new();
        map.insert(entry_key.to_owned(), val);
        entries.insert(key.to_owned(), MemoryValue::DoubleDictionary(map));

        return CollectionApplyOutcome {
            result: CollectionOpResult::default(),
            changed: true,
            whole_key_removed: false,
        };
    }

    let Some(MemoryValue::DoubleDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    let changed = match value {
        Some(val) => map.insert(entry_key.to_owned(), val) != Some(val),
        None => map.remove(entry_key).is_some(),
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 应用 `NestedDoubleDictionary` 内层单项更新或删除，内层变空时移除空外层键。
fn apply_nested_double_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    outer_key: &str,
    inner_key: &str,
    value: Option<f64>,
) -> CollectionApplyOutcome {
    if !entries.contains_key(key) {
        let Some(val) = value else {
            return unchanged_collection_outcome();
        };

        let mut inner = BTreeMap::new();
        inner.insert(inner_key.to_owned(), val);
        let mut map = BTreeMap::new();
        map.insert(outer_key.to_owned(), inner);
        entries.insert(key.to_owned(), MemoryValue::NestedDoubleDictionary(map));

        return CollectionApplyOutcome {
            result: CollectionOpResult::default(),
            changed: true,
            whole_key_removed: false,
        };
    }

    let Some(MemoryValue::NestedDoubleDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    let changed = match value {
        Some(val) => {
            map.entry(outer_key.to_owned())
                .or_default()
                .insert(inner_key.to_owned(), val)
                != Some(val)
        }

        None => {
            let Some(inner) = map.get_mut(outer_key) else {
                return unchanged_collection_outcome();
            };

            let removed = inner.remove(inner_key).is_some();

            if inner.is_empty() {
                map.remove(outer_key);
            }

            removed
        }
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 应用 `NestedStringDictionary` 单项更新、删除或仅不存在时插入。
fn apply_nested_string_dict_op(
    entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_key: &str,
    value: Option<&BTreeMap<String, String>>,
    only_if_absent: bool,
) -> CollectionApplyOutcome {
    if !entries.contains_key(key) {
        let Some(val) = value else {
            return unchanged_collection_outcome();
        };

        let mut map = BTreeMap::new();
        map.insert(entry_key.to_owned(), val.clone());
        entries.insert(key.to_owned(), MemoryValue::NestedStringDictionary(map));

        return CollectionApplyOutcome {
            result: CollectionOpResult {
                taken_string: None,
                inserted: only_if_absent,
            },
            changed: true,
            whole_key_removed: false,
        };
    }

    let Some(MemoryValue::NestedStringDictionary(map)) = entries.get_mut(key) else {
        return unchanged_collection_outcome();
    };

    if only_if_absent {
        if map.contains_key(entry_key) {
            return unchanged_collection_outcome();
        }

        if let Some(val) = value {
            map.insert(entry_key.to_owned(), val.clone());
            return CollectionApplyOutcome {
                result: CollectionOpResult {
                    taken_string: None,
                    inserted: true,
                },
                changed: true,
                whole_key_removed: false,
            };
        }

        return unchanged_collection_outcome();
    }

    let changed = match value {
        Some(val) => {
            if map.get(entry_key) == Some(val) {
                false
            } else {
                map.insert(entry_key.to_owned(), val.clone());
                true
            }
        }

        None => map.remove(entry_key).is_some(),
    };

    CollectionApplyOutcome {
        result: CollectionOpResult::default(),
        changed,
        whole_key_removed: false,
    }
}

/// 获取或按需创建字符串字典的可变引用。
fn ensure_string_dict_entry_target<'a>(
    entries: &'a mut BTreeMap<String, MemoryValue>,
    key: &str,
    create_if_missing: bool,
) -> Option<&'a mut BTreeMap<String, String>> {
    if !entries.contains_key(key) {
        if !create_if_missing {
            return None;
        }

        entries.insert(
            key.to_owned(),
            MemoryValue::StringDictionary(BTreeMap::new()),
        );
    }

    match entries.get_mut(key) {
        Some(MemoryValue::StringDictionary(map)) => Some(map),
        _ => None,
    }
}

/// 清理指定键名之前累积的细粒度待补偿集合增量（在整键覆写或删除时调用）。
fn remove_pending_collection_ops_for_key(
    pending_ops: &mut HashMap<StorageBucket, BTreeMap<String, PendingCollectionOps>>,
    bucket: StorageBucket,
    key: &str,
) {
    if let Some(bucket_map) = pending_ops.get_mut(&bucket) {
        bucket_map.remove(key);

        if bucket_map.is_empty() {
            pending_ops.remove(&bucket);
        }
    }
}

/// 登记细粒度集合 / 字典单项的待补偿增量：保留首次失败前基准（或在锁内刚重读磁盘失败时刷新为磁盘真实基准）。
fn record_pending_collection_op(
    pending_ops: &mut HashMap<StorageBucket, BTreeMap<String, PendingCollectionOps>>,
    bucket: StorageBucket,
    key: &str,
    base_value: Option<&MemoryValue>,
    op: &CollectionOp,
    from_disk: bool,
) {
    let bucket_map = pending_ops.entry(bucket).or_default();

    match op {
        CollectionOp::StringSetMember { member, present } => {
            let base_present = match base_value {
                Some(MemoryValue::StringArray(arr)) => arr.iter().any(|item| item == member),
                _ => false,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::StringSet(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::StringSet(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::StringSet(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(target, member.clone(), base_present, *present, from_disk);
        }

        CollectionOp::StringDictEntry { entry_key, value } => {
            let base_entry = match base_value {
                Some(MemoryValue::StringDictionary(map)) => map.get(entry_key).cloned(),
                _ => None,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::StringDict { entries, .. }) => entries,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::StringDict {
                            entries: BTreeMap::new(),
                            remove_if_empty: false,
                        },
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::StringDict { entries, .. }) => entries,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(
                target,
                entry_key.clone(),
                base_entry,
                value.clone(),
                from_disk,
            );
        }

        CollectionOp::TakeStringDictEntry { entry_key } => {
            let base_entry = match base_value {
                Some(MemoryValue::StringDictionary(map)) => map.get(entry_key).cloned(),
                _ => None,
            };

            let (entries, remove_if_empty) = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::StringDict {
                    entries,
                    remove_if_empty,
                }) => (entries, remove_if_empty),
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::StringDict {
                            entries: BTreeMap::new(),
                            remove_if_empty: true,
                        },
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::StringDict {
                            entries,
                            remove_if_empty,
                        }) => (entries, remove_if_empty),
                        _ => unreachable!(),
                    }
                }
            };

            *remove_if_empty = true;
            record_sub_entry(entries, entry_key.clone(), base_entry, None, from_disk);
        }

        CollectionOp::IntegerDictEntry { entry_key, value } => {
            let base_entry = match base_value {
                Some(MemoryValue::IntegerDictionary(map)) => map.get(entry_key).copied(),
                _ => None,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::IntegerDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::IntegerDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::IntegerDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(target, entry_key.clone(), base_entry, *value, from_disk);
        }

        CollectionOp::DoubleDictEntry { entry_key, value } => {
            let base_entry = match base_value {
                Some(MemoryValue::DoubleDictionary(map)) => map.get(entry_key).copied(),
                _ => None,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::DoubleDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::DoubleDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::DoubleDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(target, entry_key.clone(), base_entry, *value, from_disk);
        }

        CollectionOp::NestedDoubleDictEntry {
            outer_key,
            inner_key,
            value,
        } => {
            let base_entry = match base_value {
                Some(MemoryValue::NestedDoubleDictionary(map)) => map
                    .get(outer_key)
                    .and_then(|inner| inner.get(inner_key))
                    .copied(),
                _ => None,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::NestedDoubleDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::NestedDoubleDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::NestedDoubleDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(
                target,
                (outer_key.clone(), inner_key.clone()),
                base_entry,
                *value,
                from_disk,
            );
        }

        CollectionOp::NestedStringDictEntry {
            entry_key, value, ..
        } => {
            let base_entry = match base_value {
                Some(MemoryValue::NestedStringDictionary(map)) => map.get(entry_key).cloned(),
                _ => None,
            };

            let target = match bucket_map.get_mut(key) {
                Some(PendingCollectionOps::NestedStringDict(map)) => map,
                _ => {
                    bucket_map.insert(
                        key.to_owned(),
                        PendingCollectionOps::NestedStringDict(BTreeMap::new()),
                    );
                    match bucket_map.get_mut(key) {
                        Some(PendingCollectionOps::NestedStringDict(map)) => map,
                        _ => unreachable!(),
                    }
                }
            };

            record_sub_entry(
                target,
                entry_key.clone(),
                base_entry,
                value.clone(),
                from_disk,
            );
        }
    }
}

/// 写入单子项挂起记录：`from_disk = true` 时刷新为真实磁盘基准，否则仅在首次失败时记录基准。
fn record_sub_entry<K: Ord, V>(
    target: &mut BTreeMap<K, (V, V)>,
    sub_key: K,
    base: V,
    next: V,
    from_disk: bool,
) {
    if let Some(existing) = target.get_mut(&sub_key) {
        if from_disk {
            existing.0 = base;
        }

        existing.1 = next;
    } else {
        target.insert(sub_key, (base, next));
    }
}

/// 登记未迁移完成时锁失败路径下的旧源取消屏蔽操作。
fn record_pending_unsuppress_key(guard: &mut FilePersistenceState, key: &str) {
    if guard.completed_migration_version != 0 {
        return;
    }

    guard.suppressed_legacy_keys.remove(key);
    guard.suppressed_disk_bases.remove(key);
    guard
        .pending_migration_ops
        .push(PendingMigrationOp::UnsuppressKey(key.to_owned()));
}

/// 登记未迁移完成时锁失败路径下的旧源屏蔽操作，优先读取未污染的 `pending_disk_bases` 原始磁盘基线。
fn record_pending_suppress_key(guard: &mut FilePersistenceState, bucket: StorageBucket, key: &str) {
    if guard.completed_migration_version != 0 {
        return;
    }

    let disk_base = if let Some(tracked) = guard
        .pending_disk_bases
        .get(&bucket)
        .and_then(|entries| entries.get(key))
    {
        tracked.as_ref().map(MemoryValue::to_persisted)
    } else {
        let mem_base = guard
            .buckets
            .get(&bucket)
            .and_then(|entries| entries.get(key))
            .cloned();

        record_pending_disk_base_if_absent(
            &mut guard.pending_disk_bases,
            bucket,
            key,
            mem_base.clone(),
        );
        mem_base.as_ref().map(MemoryValue::to_persisted)
    };

    guard.suppressed_legacy_keys.insert(key.to_owned());
    guard
        .suppressed_disk_bases
        .insert(key.to_owned(), disk_base.clone());
    guard
        .pending_migration_ops
        .push(PendingMigrationOp::SuppressKey {
            key: key.to_owned(),
            disk_base,
        });
}

/// 仅当 `(bucket, key)` 尚未记录未落盘原始磁盘基线时写入当前观察值。
fn record_pending_disk_base_if_absent(
    pending_disk_bases: &mut HashMap<StorageBucket, BTreeMap<String, Option<MemoryValue>>>,
    bucket: StorageBucket,
    key: &str,
    base: Option<MemoryValue>,
) {
    pending_disk_bases
        .entry(bucket)
        .or_default()
        .entry(key.to_owned())
        .or_insert(base);
}

/// 在锁内真实读取到磁盘快照但写盘失败时，覆盖刷新 `(bucket, key)` 的原始磁盘基线。
fn set_pending_disk_base(
    pending_disk_bases: &mut HashMap<StorageBucket, BTreeMap<String, Option<MemoryValue>>>,
    bucket: StorageBucket,
    key: &str,
    disk_base: Option<MemoryValue>,
) {
    pending_disk_bases
        .entry(bucket)
        .or_default()
        .insert(key.to_owned(), disk_base);
}

/// 获取 `(bucket, key)` 在未落盘期间应使用的真实磁盘基线；若尚未登记，则先锁定当前内存基线。
fn resolve_pending_base(
    guard: &mut FilePersistenceState,
    bucket: StorageBucket,
    key: &str,
) -> Option<MemoryValue> {
    if let Some(tracked) = guard
        .pending_disk_bases
        .get(&bucket)
        .and_then(|entries| entries.get(key))
    {
        return tracked.clone();
    }

    let current_mem = guard
        .buckets
        .get(&bucket)
        .and_then(|entries| entries.get(key))
        .cloned();

    record_pending_disk_base_if_absent(
        &mut guard.pending_disk_bases,
        bucket,
        key,
        current_mem.clone(),
    );

    current_mem
}

/// 移除分桶内已不再有任何挂起写或集合增量的键对应的磁盘基线缓存。
fn prune_pending_disk_bases(guard: &mut FilePersistenceState, bucket: StorageBucket) {
    let Some(bases) = guard.pending_disk_bases.get_mut(&bucket) else {
        return;
    };

    let writes = guard.pending_writes.get(&bucket);
    let collections = guard.pending_collection_ops.get(&bucket);

    bases.retain(|key, _| {
        writes.is_some_and(|map| map.contains_key(key))
            || collections.is_some_and(|map| map.contains_key(key))
    });

    if bases.is_empty() {
        guard.pending_disk_bases.remove(&bucket);
    }
}

/// 在已读取真实磁盘值或锁定未污染原始基线后登记键级操作。
fn record_pending_write_with_disk_base(
    pending_writes: &mut HashMap<StorageBucket, BTreeMap<String, PendingWrite>>,
    bucket: StorageBucket,
    key: &str,
    disk_base: Option<MemoryValue>,
    op: PendingWriteOp,
) {
    pending_writes.entry(bucket).or_default().insert(
        key.to_owned(),
        PendingWrite {
            base: disk_base,
            op,
        },
    );
}

/// 将本实例未落盘的整键操作按语义冲突检测规则重放到最新磁盘分桶，返回 `(是否产生实质改动, 被移除的键列表)`。
fn replay_pending_writes_for_bucket(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    pending_for_bucket: Option<&mut BTreeMap<String, PendingWrite>>,
) -> (bool, Vec<String>) {
    let Some(pending_map) = pending_for_bucket else {
        return (false, Vec::new());
    };

    let mut applied = false;
    let mut removed_keys = Vec::new();

    pending_map.retain(|key, pending| {
        // 仅当磁盘该键仍与失败前基准语义相等时才补偿提交；已被其他实例修改的键直接作废。
        if disk_entries.get(key) != pending.base.as_ref() {
            return false;
        }

        match &pending.op {
            PendingWriteOp::Set(value) => {
                disk_entries.insert(key.clone(), value.clone());
                applied = true;
            }

            PendingWriteOp::Remove => {
                if disk_entries.remove(key).is_some() {
                    applied = true;
                }

                removed_keys.push(key.clone());
            }
        }

        true
    });

    (applied, removed_keys)
}

/// 将本实例未落盘的细粒度集合 / 字典子项增量按子项基准重放到最新磁盘分桶，返回 `(是否产生实质改动, 因取空而被移除的外层键列表)`。
fn replay_pending_collection_ops_for_bucket(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    pending_for_bucket: Option<&mut BTreeMap<String, PendingCollectionOps>>,
) -> (bool, Vec<String>) {
    let Some(pending_map) = pending_for_bucket else {
        return (false, Vec::new());
    };

    let mut applied = false;
    let mut removed_keys = Vec::new();

    pending_map.retain(|key, ops| match ops {
        PendingCollectionOps::StringSet(member_ops) => {
            replay_pending_string_set(disk_entries, key, member_ops, &mut applied)
        }

        PendingCollectionOps::StringDict {
            entries: entry_ops,
            remove_if_empty,
        } => replay_pending_string_dict(
            disk_entries,
            key,
            entry_ops,
            *remove_if_empty,
            &mut applied,
            &mut removed_keys,
        ),

        PendingCollectionOps::IntegerDict(entry_ops) => {
            replay_pending_integer_dict(disk_entries, key, entry_ops, &mut applied)
        }

        PendingCollectionOps::DoubleDict(entry_ops) => {
            replay_pending_double_dict(disk_entries, key, entry_ops, &mut applied)
        }

        PendingCollectionOps::NestedDoubleDict(entry_ops) => {
            replay_pending_nested_double_dict(disk_entries, key, entry_ops, &mut applied)
        }

        PendingCollectionOps::NestedStringDict(entry_ops) => {
            replay_pending_nested_string_dict(disk_entries, key, entry_ops, &mut applied)
        }
    });

    (applied, removed_keys)
}

/// 重放单个 `StringArray` 集合键的成员增删增量，若仍有未冲突保留项则返回 `true`。
fn replay_pending_string_set(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    member_ops: &mut BTreeMap<String, (bool, bool)>,
    applied: &mut bool,
) -> bool {
    let mut items = match disk_entries.get(key) {
        Some(MemoryValue::StringArray(arr)) => arr.clone(),
        None => Vec::new(),
        Some(_) => return false,
    };

    let mut key_changed = false;

    member_ops.retain(|member, (base_present, target_present)| {
        let current_present = items.iter().any(|existing| existing == member);

        if current_present != *base_present {
            return false;
        }

        if *target_present {
            if !current_present {
                items.push(member.clone());
                key_changed = true;
            }
        } else if current_present {
            items.retain(|existing| existing != member);
            key_changed = true;
        }

        true
    });

    if key_changed {
        items.sort();
        items.dedup();
        disk_entries.insert(key.to_owned(), MemoryValue::StringArray(items));
        *applied = true;
    }

    !member_ops.is_empty()
}

/// 重放单个 `StringDictionary` 键的子项增量；若启用 `remove_if_empty` 且取空则移除整键。
fn replay_pending_string_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut BTreeMap<String, (Option<String>, Option<String>)>,
    remove_if_empty: bool,
    applied: &mut bool,
    removed_keys: &mut Vec<String>,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::StringDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|entry_key, (base_val, target_val)| {
        if map.get(entry_key) != base_val.as_ref() {
            return false;
        }

        match target_val {
            Some(val) => {
                if map.get(entry_key) != Some(val) {
                    map.insert(entry_key.clone(), val.clone());
                    key_changed = true;
                }
            }

            None => {
                if map.remove(entry_key).is_some() {
                    key_changed = true;
                }
            }
        }

        true
    });

    if key_changed {
        *applied = true;

        if remove_if_empty && map.is_empty() {
            disk_entries.remove(key);
            removed_keys.push(key.to_owned());
        } else if had_key || !map.is_empty() {
            disk_entries.insert(key.to_owned(), MemoryValue::StringDictionary(map));
        }
    }

    !entry_ops.is_empty()
}

/// 重放单个 `IntegerDictionary` 键的子项增量。
fn replay_pending_integer_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut BTreeMap<String, (Option<i64>, Option<i64>)>,
    applied: &mut bool,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::IntegerDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|entry_key, (base_val, target_val)| {
        if map.get(entry_key).copied() != *base_val {
            return false;
        }

        match target_val {
            Some(val) => {
                if map.insert(entry_key.clone(), *val) != Some(*val) {
                    key_changed = true;
                }
            }

            None => {
                if map.remove(entry_key).is_some() {
                    key_changed = true;
                }
            }
        }

        true
    });

    if key_changed && (had_key || !map.is_empty()) {
        disk_entries.insert(key.to_owned(), MemoryValue::IntegerDictionary(map));
        *applied = true;
    }

    !entry_ops.is_empty()
}

/// 重放单个 `DoubleDictionary` 键的子项增量。
fn replay_pending_double_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut BTreeMap<String, (Option<f64>, Option<f64>)>,
    applied: &mut bool,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::DoubleDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|entry_key, (base_val, target_val)| {
        if map.get(entry_key).copied() != *base_val {
            return false;
        }

        match target_val {
            Some(val) => {
                if !val.is_finite() {
                    return false;
                }

                if map.insert(entry_key.clone(), *val) != Some(*val) {
                    key_changed = true;
                }
            }

            None => {
                if map.remove(entry_key).is_some() {
                    key_changed = true;
                }
            }
        }

        true
    });

    if key_changed && (had_key || !map.is_empty()) {
        disk_entries.insert(key.to_owned(), MemoryValue::DoubleDictionary(map));
        *applied = true;
    }

    !entry_ops.is_empty()
}

/// 重放单个 `NestedDoubleDictionary` 键的内层子项增量。
fn replay_pending_nested_double_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut NestedDoublePendingEntries,
    applied: &mut bool,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::NestedDoubleDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|(outer_key, inner_key), (base_val, target_val)| {
        let current = map
            .get(outer_key)
            .and_then(|inner| inner.get(inner_key))
            .copied();

        if current != *base_val {
            return false;
        }

        match target_val {
            Some(val) => {
                if !val.is_finite() {
                    return false;
                }

                if map
                    .entry(outer_key.clone())
                    .or_default()
                    .insert(inner_key.clone(), *val)
                    != Some(*val)
                {
                    key_changed = true;
                }
            }

            None => {
                if let Some(inner) = map.get_mut(outer_key) {
                    if inner.remove(inner_key).is_some() {
                        key_changed = true;
                    }

                    if inner.is_empty() {
                        map.remove(outer_key);
                    }
                }
            }
        }

        true
    });

    if key_changed && (had_key || !map.is_empty()) {
        disk_entries.insert(key.to_owned(), MemoryValue::NestedDoubleDictionary(map));
        *applied = true;
    }

    !entry_ops.is_empty()
}

/// 重放单个 `NestedStringDictionary` 键的子项增量。
fn replay_pending_nested_string_dict(
    disk_entries: &mut BTreeMap<String, MemoryValue>,
    key: &str,
    entry_ops: &mut NestedStringPendingEntries,
    applied: &mut bool,
) -> bool {
    let mut map = match disk_entries.get(key) {
        Some(MemoryValue::NestedStringDictionary(existing)) => existing.clone(),
        None => BTreeMap::new(),
        Some(_) => return false,
    };

    let had_key = disk_entries.contains_key(key);
    let mut key_changed = false;

    entry_ops.retain(|entry_key, (base_val, target_val)| {
        if map.get(entry_key) != base_val.as_ref() {
            return false;
        }

        match target_val {
            Some(val) => {
                if map.get(entry_key) != Some(val) {
                    map.insert(entry_key.clone(), val.clone());
                    key_changed = true;
                }
            }

            None => {
                if map.remove(entry_key).is_some() {
                    key_changed = true;
                }
            }
        }

        true
    });

    if key_changed && (had_key || !map.is_empty()) {
        disk_entries.insert(key.to_owned(), MemoryValue::NestedStringDictionary(map));
        *applied = true;
    }

    !entry_ops.is_empty()
}

/// 在初始迁移阶段按真实磁盘分桶快照核对挂起迁移屏蔽操作，废弃已被其他实例新写入推翻的 `SuppressKey`。
fn apply_pending_migration_ops_with_disk(
    suppressed_keys: &mut BTreeSet<String>,
    suppressed_disk_bases: &mut BTreeMap<String, Option<PersistedValue>>,
    settings_suppressed: &mut bool,
    ops: &[PendingMigrationOp],
    disk_buckets: &HashMap<StorageBucket, BTreeMap<String, MemoryValue>>,
) {
    for op in ops {
        match op {
            PendingMigrationOp::SuppressKey { key, disk_base } => {
                let bucket = StorageBucket::for_key(key);
                let current_disk = disk_buckets
                    .get(&bucket)
                    .and_then(|map| map.get(key))
                    .map(MemoryValue::to_persisted);

                if persisted_values_semantically_equal(current_disk.as_ref(), disk_base.as_ref()) {
                    suppressed_keys.insert(key.clone());
                    suppressed_disk_bases.insert(key.clone(), current_disk);
                }
            }

            PendingMigrationOp::UnsuppressKey(key) => {
                suppressed_keys.remove(key);
                suppressed_disk_bases.remove(key);
            }

            PendingMigrationOp::SuppressLegacySettings => {
                *settings_suppressed = true;
            }
        }
    }
}

/// 从系统 `fs::Metadata` 提取文件指纹结构。
fn file_stamp_from_metadata(meta: &fs::Metadata) -> BucketFileStamp {
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };

    BucketFileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        dev,
        #[cfg(unix)]
        ino,
    }
}

/// 读取文件元数据指纹；文件不存在或元数据不可读时返回 `None`。
fn read_file_stamp(path: &Path) -> Option<BucketFileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(file_stamp_from_metadata(&meta))
}

/// 通过读前路径指纹、打开后句柄指纹与读后路径指纹三点核对读取单文件一致性快照，防止旧内容绑定到新指纹。
fn read_consistent_file_snapshot(path: &Path) -> ConsistentFileSnapshot {
    let mut last_bytes: Option<Vec<u8>> = None;

    for _ in 0..MAX_CONSISTENT_READ_ATTEMPTS {
        let before_stamp = match fs::metadata(path) {
            Ok(meta) => {
                if meta.is_dir() {
                    return ConsistentFileSnapshot::IoError("io_IsADirectory".to_owned());
                }

                Some(file_stamp_from_metadata(&meta))
            }

            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                None
            }

            Err(err) => return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err)),
        };

        if before_stamp.is_none() {
            // 复核路径仍处于缺失态，防止读前瞬间被其他实例原子重建。
            match fs::metadata(path) {
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    return ConsistentFileSnapshot::Missing;
                }

                Ok(_) => continue,

                Err(err) => return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err)),
            }
        }

        let mut file = match fs::File::open(path) {
            Ok(file) => file,

            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                // 读前存在但打开前已被删除，重试核对最新磁盘状态。
                continue;
            }

            Err(err) => return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err)),
        };

        let fd_meta = match file.metadata() {
            Ok(meta) => meta,
            Err(err) => return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err)),
        };

        if fd_meta.is_dir() {
            return ConsistentFileSnapshot::IoError("io_IsADirectory".to_owned());
        }

        let is_regular_file = fd_meta.is_file();
        let fd_stamp = file_stamp_from_metadata(&fd_meta);
        let mut bytes = Vec::new();

        if let Err(err) = file.read_to_end(&mut bytes) {
            return ConsistentFileSnapshot::IoError(sanitize_io_reason(&err));
        }

        drop(file);

        let after_stamp = read_file_stamp(path);
        let size_matches = !is_regular_file || (bytes.len() as u64 == fd_stamp.len);

        if is_regular_file
            && size_matches
            && before_stamp == Some(fd_stamp)
            && after_stamp == Some(fd_stamp)
        {
            return ConsistentFileSnapshot::Verified {
                stamp: fd_stamp,
                bytes,
            };
        }

        // 读取期间文件被原子替换、删除、重建或非常规文件：保留末次字节并立即重试读取最新路径。
        last_bytes = Some(bytes);
    }

    match last_bytes {
        Some(bytes) => ConsistentFileSnapshot::Unstable { bytes },
        None => ConsistentFileSnapshot::IoError("unstable_missing_race".to_owned()),
    }
}

/// 为单个分桶的延迟清理操作捕获此刻的磁盘时间线基准。
fn capture_bucket_clear_baseline(path: &Path) -> PendingBucketClear {
    match read_consistent_file_snapshot(path) {
        ConsistentFileSnapshot::Missing => PendingBucketClear::ConfirmedAbsent,

        ConsistentFileSnapshot::Verified { stamp, bytes } => PendingBucketClear::MatchingBaseline {
            stamp,
            raw_bytes: bytes,
        },

        ConsistentFileSnapshot::Unstable { .. } | ConsistentFileSnapshot::IoError(_) => {
            PendingBucketClear::Unverifiable
        }
    }
}

/// 为 `clear_all()` 延迟清理捕获 `.migration-pending.json` 与 `Activity/` / `Baselines/` 下所有 `.json` 归档的时间线基准。
fn capture_archive_clear_baseline(
    support_dir: &Path,
    migration_pending_path: &Path,
) -> PendingArchiveClear {
    let mut files = BTreeMap::new();

    match read_consistent_file_snapshot(migration_pending_path) {
        ConsistentFileSnapshot::Missing => {}

        ConsistentFileSnapshot::Verified { stamp, bytes } => {
            files.insert(migration_pending_path.to_path_buf(), (stamp, bytes));
        }

        ConsistentFileSnapshot::Unstable { .. } | ConsistentFileSnapshot::IoError(_) => {
            return PendingArchiveClear::Unverifiable;
        }
    }

    for dir_name in ["Activity", "Baselines"] {
        let dir = support_dir.join(dir_name);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return PendingArchiveClear::Unverifiable,
        };

        for entry in entries {
            let Ok(entry) = entry else {
                return PendingArchiveClear::Unverifiable;
            };

            let path = entry.path();

            if !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            {
                continue;
            }

            match read_consistent_file_snapshot(&path) {
                ConsistentFileSnapshot::Verified { stamp, bytes } => {
                    files.insert(path, (stamp, bytes));
                }

                ConsistentFileSnapshot::Missing
                | ConsistentFileSnapshot::Unstable { .. }
                | ConsistentFileSnapshot::IoError(_) => {
                    return PendingArchiveClear::Unverifiable;
                }
            }
        }
    }

    PendingArchiveClear::MatchingFiles { files }
}

/// 读取并解码磁盘上的单个分桶文件，同时返回经三点一致性核对的缓存指纹（竞态耗尽时指纹置为 `Invalidated`）。
fn load_bucket_from_disk_with_stamp(path: &Path) -> (BucketDiskLoad, CachedBucketStamp) {
    match read_consistent_file_snapshot(path) {
        ConsistentFileSnapshot::Missing => (BucketDiskLoad::Missing, CachedBucketStamp::Missing),

        ConsistentFileSnapshot::Verified { stamp, bytes } => match decode_bucket_memory(&bytes) {
            Ok(entries) => (
                BucketDiskLoad::Loaded(entries),
                CachedBucketStamp::Present(stamp),
            ),

            Err(err) => (
                BucketDiskLoad::Unreadable(err.safe_reason()),
                CachedBucketStamp::Present(stamp),
            ),
        },

        ConsistentFileSnapshot::Unstable { bytes } => match decode_bucket_memory(&bytes) {
            Ok(entries) => (
                BucketDiskLoad::Loaded(entries),
                CachedBucketStamp::Invalidated,
            ),

            Err(err) => (
                BucketDiskLoad::Unreadable(err.safe_reason()),
                CachedBucketStamp::Invalidated,
            ),
        },

        ConsistentFileSnapshot::IoError(reason) => (
            BucketDiskLoad::Unreadable(reason),
            CachedBucketStamp::Invalidated,
        ),
    }
}

/// 启动或全量刷新时按预计算路径加载全部分桶文件及其一致性指纹。
fn load_all_buckets_by_paths(bucket_paths: &[PathBuf; 7]) -> LoadedBuckets {
    let mut loaded = HashMap::new();
    let mut unreadable = HashSet::new();
    let mut stamps = [CachedBucketStamp::Missing; 7];

    for bucket in StorageBucket::ALL {
        let idx = bucket.index();
        let path = &bucket_paths[idx];
        let (disk_load, stamp) = load_bucket_from_disk_with_stamp(path);
        stamps[idx] = stamp;

        match disk_load {
            BucketDiskLoad::Missing => {}

            BucketDiskLoad::Loaded(entries) => {
                if !entries.is_empty() {
                    loaded.insert(bucket, entries);
                }
            }

            BucketDiskLoad::Unreadable(reason) => {
                unreadable.insert(bucket);
                emit_read_failure(&reason, path);
            }
        }
    }

    LoadedBuckets {
        loaded,
        unreadable,
        stamps,
    }
}

/// 读取并分类校验 `migration.json` 状态，同时返回经三点一致性核对的缓存指纹。
fn load_migration_marker_with_stamp(path: &Path) -> (MigrationMarkerLoad, CachedBucketStamp) {
    match read_consistent_file_snapshot(path) {
        ConsistentFileSnapshot::Missing => {
            (MigrationMarkerLoad::Missing, CachedBucketStamp::Missing)
        }

        ConsistentFileSnapshot::Verified { stamp, bytes } => {
            match decode_migration_marker(&bytes) {
                Ok(completed) => (
                    MigrationMarkerLoad::Completed(completed),
                    CachedBucketStamp::Present(stamp),
                ),

                Err(err) => (
                    MigrationMarkerLoad::Unreadable(err.safe_reason()),
                    CachedBucketStamp::Present(stamp),
                ),
            }
        }

        ConsistentFileSnapshot::Unstable { bytes } => match decode_migration_marker(&bytes) {
            Ok(completed) => (
                MigrationMarkerLoad::Completed(completed),
                CachedBucketStamp::Invalidated,
            ),

            Err(err) => (
                MigrationMarkerLoad::Unreadable(err.safe_reason()),
                CachedBucketStamp::Invalidated,
            ),
        },

        ConsistentFileSnapshot::IoError(reason) => (
            MigrationMarkerLoad::Unreadable(reason),
            CachedBucketStamp::Invalidated,
        ),
    }
}

/// 读取并分类校验 `migration.json` 状态。
fn load_migration_marker_from_disk(path: &Path) -> MigrationMarkerLoad {
    load_migration_marker_with_stamp(path).0
}

/// 读取迁移前持久化的待处理删除屏蔽状态文件；缺失时返回空状态，损坏时上报诊断并回退空状态。
fn load_migration_pending_from_disk(
    path: &Path,
) -> (
    BTreeSet<String>,
    BTreeMap<String, Option<PersistedValue>>,
    bool,
) {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,

        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return (BTreeSet::new(), BTreeMap::new(), false);
        }

        Err(err) => {
            emit_read_failure(&sanitize_io_reason(&err), path);
            return (BTreeSet::new(), BTreeMap::new(), false);
        }
    };

    match decode_migration_pending(&bytes) {
        Ok(state) => (
            state.suppressed_legacy_keys,
            state.suppressed_disk_bases,
            state.legacy_settings_suppressed,
        ),

        Err(err) => {
            emit_read_failure(&err.safe_reason(), path);
            (BTreeSet::new(), BTreeMap::new(), false)
        }
    }
}

/// 将分桶表序列化、验证嵌套深度与完整回读后再原子写入磁盘，失败时返回安全短原因标识。
fn write_bucket_entries(
    path: &Path,
    entries: &BTreeMap<String, MemoryValue>,
) -> Result<(), String> {
    let bytes = encode_bucket_map(entries).map_err(|err| sanitize_io_reason(&err))?;

    // 替换原文件前验证新写出的 JSON 深度不超默认上限且可完整解码，阻断单向可写不可读导致的数据丢失。
    if !json_nesting_depth_within(&bytes, MAX_WRITTEN_BUCKET_JSON_DEPTH) {
        return Err("bucket_nesting_depth_exceeded".to_owned());
    }

    decode_bucket_persisted(&bytes).map_err(|err| err.safe_reason())?;

    atomic_write_storage_file(path, &bytes).map_err(|err| sanitize_io_reason(&err))
}

/// 从磁盘重新读取分桶文件并逐键核对与内存预期快照完全一致。
fn verify_bucket_readback(
    path: &Path,
    expected_entries: &BTreeMap<String, MemoryValue>,
) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|err| sanitize_io_reason(&err))?;
    let decoded = decode_bucket_persisted(&bytes).map_err(|err| err.safe_reason())?;
    let expected = memory_map_to_persisted(expected_entries);

    if decoded != expected {
        return Err("readback_mismatch".to_owned());
    }

    Ok(())
}

/// 原子写出 `migration.json` 并立即从磁盘回读校验其版本号。
fn write_and_verify_migration_marker(path: &Path) -> Result<(), String> {
    let bytes = encode_migration_marker().map_err(|err| sanitize_io_reason(&err))?;
    atomic_write_storage_file(path, &bytes).map_err(|err| sanitize_io_reason(&err))?;

    let read_back = fs::read(path).map_err(|err| sanitize_io_reason(&err))?;
    let completed = decode_migration_marker(&read_back).map_err(|err| err.safe_reason())?;

    if completed < MIGRATION_VERSION {
        return Err("migration_marker_mismatch".to_owned());
    }

    Ok(())
}

/// 若目标文件存在则删除，不存在视作成功；其他 I/O 失败发射诊断并返回 `false`。
fn remove_file_with_status(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(err) if err.kind() == io::ErrorKind::NotFound => true,

        Err(err) => {
            emit_write_failure(&sanitize_io_reason(&err), path);
            false
        }
    }
}

/// 安全清理指定目录内的 `.json` 归档文件；目录不存在视作已清净，失败发射诊断并返回 `false`。
fn remove_json_files_in_dir_with_status(dir: &Path) -> bool {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return true,

        Err(err) => {
            emit_write_failure(&sanitize_io_reason(&err), dir);
            return false;
        }
    };

    let mut all_ok = true;

    for entry in entries {
        let Ok(entry) = entry else {
            all_ok = false;
            continue;
        };

        let path = entry.path();

        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            && !remove_file_with_status(&path)
        {
            all_ok = false;
        }
    }

    all_ok
}

/// 上报单文件读取损坏或解码失败的结构化诊断日志。
fn emit_read_failure(reason: &str, path: &Path) {
    emit_diagnostic(
        PERSISTENCE_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "读取持久化存储文件失败，已回退默认状态",
        &[
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason.to_owned()),
            },
            DiagnosticEntry {
                label: "path".to_owned(),
                value: DiagnosticField::Private(path.to_string_lossy().into_owned()),
            },
        ],
    );
}

/// 上报异常分桶文件受保护而跳过自动覆盖或删除的结构化诊断日志。
fn emit_protected_write_skipped(reason: &str, path: &Path) {
    emit_diagnostic(
        PERSISTENCE_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "持久化存储文件读取异常或版本不兼容，已跳过覆盖以保护原数据",
        &[
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason.to_owned()),
            },
            DiagnosticEntry {
                label: "path".to_owned(),
                value: DiagnosticField::Private(path.to_string_lossy().into_owned()),
            },
        ],
    );
}

/// 上报单文件原子写盘或删除失败的结构化诊断日志。
fn emit_write_failure(reason: &str, path: &Path) {
    emit_diagnostic(
        PERSISTENCE_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "写入持久化存储文件失败",
        &[
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason.to_owned()),
            },
            DiagnosticEntry {
                label: "path".to_owned(),
                value: DiagnosticField::Private(path.to_string_lossy().into_owned()),
            },
        ],
    );
}

/// 上报存量偏好迁移失败并保留旧存储只读兜底的结构化诊断日志。
fn emit_migration_failure(reason: &str, path: &Path) {
    emit_diagnostic(
        MIGRATOR_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "迁移存量偏好设置失败，保留旧存储只读兜底",
        &[
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason.to_owned()),
            },
            DiagnosticEntry {
                label: "path".to_owned(),
                value: DiagnosticField::Private(path.to_string_lossy().into_owned()),
            },
        ],
    );
}
