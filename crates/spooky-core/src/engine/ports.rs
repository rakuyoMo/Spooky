//! 跨平台持久化端口、凭据存储端口、无锁重入安全事件总线及纯内存测试实现。

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

use super::bookmarks::{Bookmark, BookmarkDeleteTarget};
use super::credentials::PullRequestAssociation;
use super::file_persistence::StorageBucket;
use super::profiles::UserProfile;
use super::settings::EngineSettings;
use super::toolbar::CustomToolbarButton;
use super::wire::EngineRepositoryLocation;

/// 分桶待写队列完成结算后的轻量级观察回调类型（传入已完成磁盘合并或幂等同步的分桶集合）。
pub type SettlementObserver = dyn Fn(&BTreeSet<StorageBucket>) + Send + Sync;

thread_local! {
    /// 当前线程正在持有引擎内部状态锁调用持久化写方法的引擎状态指针栈（以 `Arc::as_ptr` 为稳定键）。
    static ACTIVE_ENGINE_STATE_WRITES: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// 同线程引擎状态写守卫：仅在持有引擎内部 `Mutex` 并调用 `PersistencePort` 写方法期间生效，
/// 供对应引擎的 `SettlementObserver` 精准识别同线程重入并跳过同步回调（由外层持锁写路径自行同步），
/// 同时绝不以 `try_lock()` 吞掉跨线程并发结算通知。
pub(crate) struct ActiveEngineWriteGuard {
    /// 登记的引擎 `Arc<Mutex<_>>` 稳定指针地址。
    token: usize,
}

impl ActiveEngineWriteGuard {
    /// 在当前线程登记正在持锁写入的引擎状态指针，离开作用域时自动注销。
    pub(crate) fn enter<T>(state: &Arc<Mutex<T>>) -> Self {
        let token = Arc::as_ptr(state) as usize;
        ACTIVE_ENGINE_STATE_WRITES.with(|active| active.borrow_mut().push(token));
        Self { token }
    }

    /// 判断当前线程是否正在持锁写入指定引擎状态指针。
    pub(crate) fn is_active<T>(state: &Arc<Mutex<T>>) -> bool {
        let token = Arc::as_ptr(state) as usize;
        ACTIVE_ENGINE_STATE_WRITES.with(|active| active.borrow().contains(&token))
    }
}

impl Drop for ActiveEngineWriteGuard {
    fn drop(&mut self) {
        ACTIVE_ENGINE_STATE_WRITES.with(|active| {
            let mut stack = active.borrow_mut();

            if let Some(pos) = stack.iter().rposition(|&entry| entry == self.token) {
                stack.remove(pos);
            }
        });
    }
}

/// 在持久化存储写锁内原子更新二进制键值的回调类型。
pub type DataUpdateMutator<'a> = &'a mut dyn FnMut(Option<&[u8]>) -> Option<Vec<u8>>;

/// 嵌套浮点数字典（如各仓库远端获取时间戳表）的类型别名。
pub type NestedDoubleMap = HashMap<String, HashMap<String, f64>>;

/// 嵌套字符串字典（如各仓库服务器本机位置表）的类型别名。
pub type NestedStringMap = HashMap<String, HashMap<String, String>>;

/// 原子重映射嵌套浮点数字典的回调类型。
pub type NestedDoubleMapMutator<'a> = &'a mut dyn FnMut(NestedDoubleMap) -> Option<NestedDoubleMap>;

/// 原子重映射嵌套字符串字典的回调类型。
pub type NestedStringMapMutator<'a> = &'a mut dyn FnMut(NestedStringMap) -> Option<NestedStringMap>;

/// 存储写锁内原始字节键的当前状态分类，严格区分缺失、有效字节与不可用状态。
pub enum RawDataEntry<'a> {
    /// 磁盘分桶与允许回退的旧源中均不存在该键。
    Missing,

    /// 该键存在且为二进制 / JSON 载荷。
    Bytes(&'a [u8]),

    /// 所在分桶不可读 / 版本不兼容，或该键已存在但值类型不是二进制载荷。
    Unusable,
}

/// `try_update_data` 回调返回的持久化决策。
pub enum DataMutationDecision {
    /// 将新字节写入该键。
    Write(Vec<u8>),

    /// 不需要修改存储。
    Unchanged,

    /// 检测到业务载荷损坏或结构不兼容，拒绝覆盖原磁盘数据。
    ProtectCorrupted,
}

/// 同分桶内两项原始字节键的原子更新决策。
pub enum DataPairMutationDecision {
    /// 在同一次分桶写盘内同时提交两项键的目标状态（`Some` 写入字节，`None` 删除该键）。
    Write {
        /// 主键目标字节；`None` 表示从分桶中删除该键。
        primary: Option<Vec<u8>>,

        /// 辅助键目标字节；`None` 表示从分桶中删除该键。
        secondary: Option<Vec<u8>>,
    },

    /// 不需要修改存储。
    Unchanged,

    /// 检测到任一键载荷损坏或结构不兼容，拒绝覆盖原磁盘数据。
    ProtectCorrupted,
}

/// 集合类业务写操作的最终持久化处置结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PersistenceDisposition {
    /// 变更已成功持久化落盘（或写入内存端口）。
    Persisted,

    /// 因目录锁或磁盘暂时不可用，变更已按结构化操作入队等待后续重放。
    QueuedPending,

    /// 目标状态无需改动。
    Unchanged,
}

/// 整张字典原子重映射写操作的最终处置结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DictionaryUpdateStatus {
    /// 字典已实际修改并成功持久化落盘（或写入内存端口）。
    Persisted,

    /// 字典不存在或回调未请求改动。
    Unchanged,

    /// 因目录锁阻塞、写盘失败或分桶处于待决策挂起清理态，变更仅入队等待重放，尚未落盘。
    QueuedPending,

    /// 所在分桶不可读或既有值类型不兼容，已受保护未覆盖原磁盘数据。
    Protected,
}

/// 通用集合类持久化写入失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageCollectionError {
    /// 磁盘分桶或业务 JSON 载荷损坏 / 类型不兼容，已保护原文件且未修改内存状态。
    CorruptedData,

    /// 重放或提交时检测到不可自动合并的并发冲突。
    Conflict,

    /// 持久化写入或序列化失败。
    WriteFailed,
}

impl fmt::Display for StorageCollectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CorruptedData => formatter.write_str("corrupted storage collection data"),
            Self::Conflict => formatter.write_str("storage collection replay conflict"),
            Self::WriteFailed => formatter.write_str("storage collection write failed"),
        }
    }
}

impl std::error::Error for StorageCollectionError {}

/// 书签树的结构化待补偿操作，携带稳定 UUID 与重放冲突检测基线。
#[derive(Debug, Clone, PartialEq)]
pub enum PendingBookmarkOp {
    /// 按稳定 UUID 新增仓库书签或文件夹。
    Add {
        /// 带稳定 UUID 的待插入书签节点。
        bookmark: Bookmark,

        /// 目标父文件夹标识；`None` 表示顶层根目录。
        into_folder: Option<String>,

        /// 目标插入索引；`None` 表示追加至末尾。
        at_index: Option<usize>,
    },

    /// 记录仓库最近打开时间；针对既有书签时按稳定标识核对存在性并单调保留较新时间戳，绝不复活已删书签或污染同路径新书签。
    RecordOpened {
        /// 目标仓库位置。
        location: EngineRepositoryLocation,

        /// 最近打开时间戳（Unix 秒）。
        opened_at: f64,

        /// 发起调用时匹配到的既有书签稳定标识；调用时无书签自动新建则为 `None`。
        target_id: Option<String>,

        /// 发起调用时不存在书签时预生成的稳定新书签节点。
        fallback_new_bookmark: Bookmark,
    },

    /// 将指定书签的仓库位置重定向到新规范位置。
    Relocate {
        /// 目标书签稳定标识。
        id: String,

        /// 变更前的原始仓库位置。
        base_location: EngineRepositoryLocation,

        /// 变更后的规范仓库位置。
        to_canonical: EngineRepositoryLocation,

        /// 变更前的原始显示名称（用于判断是否跟随默认目录名改名）。
        base_name: String,
    },

    /// 重命名指定书签或文件夹。
    Rename {
        /// 目标书签稳定标识。
        id: String,

        /// 变更前的原始名称。
        base_name: String,

        /// 变更后的目标名称（已裁剪首尾空白）。
        to_name: String,
    },

    /// 移动一组书签到目标文件夹及索引位置。
    Move {
        /// 待移动的书签标识列表（保持原顺序）。
        ids: Vec<String>,

        /// 各待移动书签变更前所在的父文件夹标识映射。
        base_parents: Vec<(String, Option<String>)>,

        /// 目标父文件夹标识；`None` 表示顶层根目录。
        into_folder: Option<String>,

        /// 目标插入索引；`None` 表示追加至末尾。
        at_index: Option<usize>,
    },

    /// 删除一组书签及其子树，携带删除时捕获并归并后的目标子树与父节点快照以防止抹除并发新增子项或修改。
    Delete {
        /// 删除时刻捕获并归并后的目标书签子树与父节点快照列表。
        targets: Vec<BookmarkDeleteTarget>,
    },

    /// 按显示名自然排序指定文件夹的直接子项。
    SortChildren {
        /// 目标文件夹标识；`None` 表示顶层根目录。
        of_folder: Option<String>,
    },
}

/// 用户提交人身份档案的结构化待补偿操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingProfileOp {
    /// 新增或编辑身份档案；`base` 为 `None` 表示新增，`Some` 表示编辑既有档案的基线快照。
    Save {
        /// 编辑前的原档案快照；新增时为 `None`。
        base: Option<UserProfile>,

        /// 目标档案（标题已裁剪首尾空白）。
        next: UserProfile,
    },

    /// 删除指定身份档案，携带删除前的完整基线快照。
    Delete {
        /// 目标档案稳定标识。
        id: String,

        /// 删除前的原档案快照。
        base: UserProfile,
    },
}

/// 自定义工具栏按钮的结构化待补偿操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingToolbarButtonOp {
    /// 新增或编辑自定义按钮；`base` 为 `None` 表示新增，`Some` 表示编辑既有按钮的基线快照。
    Save {
        /// 编辑前的原按钮快照；新增时为 `None`。
        base: Option<CustomToolbarButton>,

        /// 目标按钮。
        next: CustomToolbarButton,
    },

    /// 删除指定自定义按钮，携带删除前的完整基线快照。
    Delete {
        /// 目标按钮稳定标识。
        id: String,

        /// 删除前的原按钮快照。
        base: CustomToolbarButton,
    },
}

/// 远端 PR / MR 手动关联的按 `remote_url` 追踪结构化待补偿操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAssociationOp {
    /// 目标远端地址键。
    pub remote_url: String,

    /// 变更前的原关联记录。
    pub base: Option<PullRequestAssociation>,

    /// 变更后的目标关联记录；`None` 表示移除关联。
    pub target: Option<PullRequestAssociation>,

    /// 离线重放设置非空关联时，即使 `hostingAccounts` 键尚不存在也强制要求目标账号处于活跃列表中。
    pub require_active_account: bool,
}

/// 结构化业务 JSON 集合的统一待补偿操作变体。
#[derive(Debug, Clone, PartialEq)]
pub enum StructuredCollectionOp {
    /// 书签树变更操作（键 `repositoryBookmarks`）。
    Bookmark(PendingBookmarkOp),

    /// 用户身份档案变更操作（键 `userProfiles`）。
    UserProfile(PendingProfileOp),

    /// 自定义工具栏按钮变更操作（键 `customToolbarButtons`）。
    ToolbarButton(PendingToolbarButtonOp),

    /// PR / MR 手动关联变更操作（键 `hostingAssociations`）。
    PullRequestAssociation(PendingAssociationOp),
}

/// `try_update_structured_data` 回调返回的持久化决策。
pub enum StructuredMutationDecision {
    /// 写入新编码字节，并附带在目录锁或写盘失败时用于离线合并重放的结构化操作列表。
    Write {
        /// 新编码的完整 JSON 字节。
        bytes: Vec<u8>,

        /// 对应的结构化操作列表。
        ops: Vec<StructuredCollectionOp>,
    },

    /// 不需要修改存储。
    Unchanged,

    /// 检测到业务载荷损坏或结构不兼容，拒绝覆盖原磁盘数据且不入队。
    ProtectCorrupted,
}

/// `try_update_data` 与 `try_update_structured_data` 的最终执行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataUpdateStatus {
    /// 新值已成功持久化落盘（或写入内存端口）。
    Persisted,

    /// 回调未请求写入。
    Unchanged,

    /// 分桶异常、值类型冲突或业务载荷损坏，原磁盘数据已受保护未覆盖。
    Protected,

    /// 检测到不可自动合并的并发或挂起队列重放冲突，内存已同步至最新磁盘态，冲突操作保留等待处理。
    Conflict,

    /// 目录锁或磁盘写入失败（`transactional = false` 时已记入内存待补偿缓冲；`transactional = true` 时未做部分提交以便调用方回滚外部凭据）。
    WriteFailed,
}

/// 三态业务集合解码结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedLoad<T> {
    /// 键不存在。
    Missing,

    /// 键存在且完整解码成功。
    Valid(T),

    /// 分桶不可用、类型不符或业务模型解码失败。
    Corrupted,
}

/// 只读查询原始字节键的存储状态，严格区分缺失、有效字节与不可用状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataLoadState {
    /// 磁盘分桶与允许回退的旧源中均不存在该键。
    Missing,

    /// 该键存在且为二进制 / JSON 载荷。
    Bytes(Vec<u8>),

    /// 所在分桶不可读 / 版本不兼容，或该键已存在但值类型不是二进制载荷。
    Unusable,
}

/// 跨平台键值存储与数据目录端口：供无头引擎读写用户数据与核心运行配置，底层落盘格式由宿主平台适配器实现。
pub trait PersistencePort: Send + Sync + 'static {
    /// 应用数据根目录（如 macOS 上的 `Application Support/Spooky`）。
    fn application_support_directory(&self) -> PathBuf;

    /// 缓存根目录。
    fn caches_directory(&self) -> PathBuf;

    /// 读取布尔值；未设置或类型不符时返回 `None`。
    fn bool(&self, key: &str) -> Option<bool>;

    /// 读取整数值；未设置或类型不符时返回 `None`。
    fn integer(&self, key: &str) -> Option<i64>;

    /// 读取浮点数值；未设置或类型不符时返回 `None`。
    fn double(&self, key: &str) -> Option<f64>;

    /// 读取字符串值；未设置或类型不符时返回 `None`。
    fn string(&self, key: &str) -> Option<String>;

    /// 读取字符串数组；未设置或类型不符时返回 `None`。
    fn string_array(&self, key: &str) -> Option<Vec<String>>;

    /// 读取原始二进制数据；未设置或类型不符时返回 `None`。
    fn data(&self, key: &str) -> Option<Vec<u8>>;

    /// 读取日期值（以 Unix 秒表示）；未设置或类型不符时返回 `None`。
    fn date(&self, key: &str) -> Option<f64>;

    /// 读取字符串对数组（如自定义环境变量列表）；未设置或类型不符时返回 `None`。
    fn string_pairs(&self, key: &str) -> Option<Vec<Vec<String>>>;

    /// 读取字符串键字典；未设置或类型不符时返回 `None`。
    fn string_dictionary(&self, key: &str) -> Option<HashMap<String, String>>;

    /// 读取字符串到整数的字典；未设置或类型不符时返回 `None`。
    fn integer_dictionary(&self, key: &str) -> Option<HashMap<String, i64>>;

    /// 读取字符串到浮点数的字典；未设置或类型不符时返回 `None`。
    fn double_dictionary(&self, key: &str) -> Option<HashMap<String, f64>>;

    /// 读取按字符串分组的嵌套数值字典；未设置或类型不符时返回 `None`。
    fn nested_double_dictionary(&self, key: &str) -> Option<HashMap<String, HashMap<String, f64>>>;

    /// 读取按字符串分组的嵌套字符串字典；未设置或类型不符时返回 `None`。
    fn nested_string_dictionary(
        &self,
        key: &str,
    ) -> Option<HashMap<String, HashMap<String, String>>>;

    /// 写入布尔值。
    fn set_bool(&self, key: &str, value: bool);

    /// 写入整数值。
    fn set_integer(&self, key: &str, value: i64);

    /// 写入浮点数值。
    fn set_double(&self, key: &str, value: f64);

    /// 写入字符串值。
    fn set_string(&self, key: &str, value: String);

    /// 写入字符串数组。
    fn set_string_array(&self, key: &str, value: Vec<String>);

    /// 写入原始二进制数据。
    fn set_data(&self, key: &str, value: Vec<u8>);

    /// 写入日期值（Unix 秒）。
    fn set_date(&self, key: &str, value: f64);

    /// 写入字符串对数组。
    fn set_string_pairs(&self, key: &str, value: Vec<Vec<String>>);

    /// 写入字符串键字典。
    fn set_string_dictionary(&self, key: &str, value: HashMap<String, String>);

    /// 写入字符串到整数的字典。
    fn set_integer_dictionary(&self, key: &str, value: HashMap<String, i64>);

    /// 写入字符串到浮点数的字典。
    fn set_double_dictionary(&self, key: &str, value: HashMap<String, f64>);

    /// 写入嵌套数值字典。
    fn set_nested_double_dictionary(&self, key: &str, value: HashMap<String, HashMap<String, f64>>);

    /// 写入嵌套字符串字典。
    fn set_nested_string_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, String>>,
    );

    /// 移除指定键。
    fn remove_object(&self, key: &str);

    /// 只读查询原始字节键的存储状态，不获取目录排他写锁、不预建目录。
    fn data_load_state(&self, key: &str) -> DataLoadState {
        match self.data(key) {
            Some(bytes) => DataLoadState::Bytes(bytes),
            None => DataLoadState::Missing,
        }
    }

    /// 在存储写锁内原子读取指定二进制键的状态分类，经 `mutator` 决策并按 `transactional` 语义持久化。
    fn try_update_data(
        &self,
        key: &str,
        _transactional: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
    ) -> DataUpdateStatus {
        let current = self.data(key);
        let entry = match current.as_deref() {
            Some(bytes) => RawDataEntry::Bytes(bytes),
            None => RawDataEntry::Missing,
        };

        match mutator(entry) {
            DataMutationDecision::Write(next) => {
                self.set_data(key, next);
                DataUpdateStatus::Persisted
            }

            DataMutationDecision::Unchanged => DataUpdateStatus::Unchanged,
            DataMutationDecision::ProtectCorrupted => DataUpdateStatus::Protected,
        }
    }

    /// 在存储写锁内原子执行读取、变更决策与提交后收尾回调；
    /// 文件持久化会在释放内部状态锁之后、释放跨实例 `.storage.lock` 文件锁之前调用 `on_settled`。
    fn try_update_data_with_settle(
        &self,
        key: &str,
        transactional: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
        on_settled: &mut dyn FnMut(DataUpdateStatus),
    ) -> DataUpdateStatus {
        let status = self.try_update_data(key, transactional, mutator);
        on_settled(status);
        status
    }

    /// 在单次存储写锁与单次分桶原子落盘内同时读取、校验并更新同一分桶下的两个原始字节键，
    /// 并在释放跨实例 `.storage.lock` 文件锁之前执行 `on_settled`。
    fn try_update_data_pair_with_settle(
        &self,
        primary_key: &str,
        secondary_key: &str,
        _transactional: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> DataPairMutationDecision,
        on_settled: &mut dyn FnMut(DataUpdateStatus),
    ) -> DataUpdateStatus {
        let primary_current = self.data(primary_key);
        let secondary_current = self.data(secondary_key);
        let primary_entry = match primary_current.as_deref() {
            Some(bytes) => RawDataEntry::Bytes(bytes),
            None => RawDataEntry::Missing,
        };
        let secondary_entry = match secondary_current.as_deref() {
            Some(bytes) => RawDataEntry::Bytes(bytes),
            None => RawDataEntry::Missing,
        };

        let status = match mutator(primary_entry, secondary_entry) {
            DataPairMutationDecision::Write { primary, secondary } => {
                match primary {
                    Some(bytes) => self.set_data(primary_key, bytes),
                    None => self.remove_object(primary_key),
                }

                match secondary {
                    Some(bytes) => self.set_data(secondary_key, bytes),
                    None => self.remove_object(secondary_key),
                }

                DataUpdateStatus::Persisted
            }

            DataPairMutationDecision::Unchanged => DataUpdateStatus::Unchanged,
            DataPairMutationDecision::ProtectCorrupted => DataUpdateStatus::Protected,
        };

        on_settled(status);
        status
    }

    /// 写入日期值（Unix 秒）并返回本次持久化处置结果。
    fn set_date_with_disposition(&self, key: &str, value: f64) -> PersistenceDisposition {
        if !value.is_finite() {
            return PersistenceDisposition::Unchanged;
        }

        self.set_date(key, value);
        PersistenceDisposition::Persisted
    }

    /// 按单调递增语义写入日期值（Unix 秒）：若存储中已存在更新或相等的时间戳则保留现值并返回 `Unchanged`。
    fn set_monotonic_max_date_with_disposition(
        &self,
        key: &str,
        value: f64,
    ) -> PersistenceDisposition {
        if !value.is_finite() {
            return PersistenceDisposition::Unchanged;
        }

        if self.date(key).is_some_and(|existing| existing >= value) {
            return PersistenceDisposition::Unchanged;
        }

        self.set_date_with_disposition(key, value)
    }

    /// 在存储写锁内原子执行结构化 JSON 业务集合更新，按 `allow_pending_queue` 决定目录锁或写盘失败时是否允许入队等待后续重放。
    fn try_update_structured_data_with_options(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        self.try_update_data(key, false, &mut |entry| match mutator(entry) {
            StructuredMutationDecision::Write { bytes, .. } => DataMutationDecision::Write(bytes),
            StructuredMutationDecision::Unchanged => DataMutationDecision::Unchanged,
            StructuredMutationDecision::ProtectCorrupted => DataMutationDecision::ProtectCorrupted,
        })
    }

    /// 在存储写锁内原子执行结构化 JSON 业务集合更新，目录锁或写盘失败时按结构化操作入队等待后续重放。
    fn try_update_structured_data(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        self.try_update_structured_data_with_options(key, true, mutator)
    }

    /// 在单次存储写锁内原子更新 `hostingAssociations` 的单个远端条目，同时传入同分桶已重放的
    /// `hostingAssociations` 与 `hostingAccounts` 原始字节视图，防止在回调内递归加锁导致死锁，
    /// 并按 `remote_url` 粒度隔离及取代重放冲突。
    fn try_update_pull_request_association(
        &self,
        _remote_url: &str,
        _supersede_remote_conflict: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>, RawDataEntry<'_>) -> StructuredMutationDecision,
    ) -> DataUpdateStatus {
        let assoc_bytes = self.data(super::credentials::PullRequestAssociations::KEY);
        let accounts_bytes = self.data(super::hosting_accounts::HostingAccountsEngine::KEY);

        let assoc_entry = match assoc_bytes.as_deref() {
            Some(bytes) => RawDataEntry::Bytes(bytes),
            None => RawDataEntry::Missing,
        };
        let accounts_entry = match accounts_bytes.as_deref() {
            Some(bytes) => RawDataEntry::Bytes(bytes),
            None => RawDataEntry::Missing,
        };

        match mutator(assoc_entry, accounts_entry) {
            StructuredMutationDecision::Write { bytes, .. } => {
                self.set_data(super::credentials::PullRequestAssociations::KEY, bytes);
                DataUpdateStatus::Persisted
            }

            StructuredMutationDecision::Unchanged => DataUpdateStatus::Unchanged,
            StructuredMutationDecision::ProtectCorrupted => DataUpdateStatus::Protected,
        }
    }

    /// 返回指定持久化键当前是否挂起着不可自动合并的冲突操作。
    fn has_pending_conflict(&self, _key: &str) -> bool {
        false
    }

    /// 返回 `hostingAssociations` 队列中指定 `remote_url` 当前是否挂起着不可自动合并的重放冲突。
    fn has_pending_association_conflict_for_remote(&self, _remote_url: &str) -> bool {
        false
    }

    /// 显式放弃指定持久化键挂起的待补偿操作与冲突记录，以便重新同步最新磁盘状态。
    fn clear_pending_for_key(&self, _key: &str) {}

    /// 仅移除 `hostingAssociations` 待写队列中属于指定 `remote_url` 的挂起操作与冲突标记，完整保留其他远端待写项。
    fn clear_pending_association_for_remote(&self, _remote_url: &str) {}

    /// 当分桶可读时，仅清理 `hostingAssociations` 队列中与磁盘冲突（或目标账号已失效）及已幂等落盘的操作，
    /// 保留同一队列中尚未落盘的其他无冲突远端操作。
    fn clear_conflicted_associations(&self) {}

    /// 在存储写锁内原子读取指定二进制键的最新已持久化值，经 `mutator` 计算新值并落盘；
    /// 返回 `None` 表示无需落盘。非文件存储默认委托 `try_update_data`。
    fn update_data(&self, key: &str, mutator: DataUpdateMutator<'_>) {
        let _ = self.try_update_data(key, false, &mut |entry| match entry {
            RawDataEntry::Missing => match mutator(None) {
                Some(next) => DataMutationDecision::Write(next),
                None => DataMutationDecision::Unchanged,
            },

            RawDataEntry::Bytes(bytes) => match mutator(Some(bytes)) {
                Some(next) => DataMutationDecision::Write(next),
                None => DataMutationDecision::Unchanged,
            },

            RawDataEntry::Unusable => DataMutationDecision::ProtectCorrupted,
        });
    }

    /// 原子插入或移除字符串集合（底层为去重且字典序排列的 `StringArray`）中的指定成员。
    fn set_string_set_member(&self, key: &str, member: &str, present: bool) {
        let mut items = self.string_array(key).unwrap_or_default();

        if present {
            if !items.iter().any(|existing| existing == member) {
                items.push(member.to_owned());
            }
        } else {
            let before = items.len();
            items.retain(|existing| existing != member);

            if items.len() == before && self.string_array(key).is_none() {
                return;
            }
        }

        items.sort();
        items.dedup();
        self.set_string_array(key, items);
    }

    /// 原子写入或移除字符串字典中的单个条目。
    fn set_string_dictionary_entry(&self, key: &str, entry_key: &str, value: Option<String>) {
        let existing = self.string_dictionary(key);

        if existing.is_none() && value.is_none() {
            return;
        }

        let mut map = existing.unwrap_or_default();

        match value {
            Some(val) => {
                map.insert(entry_key.to_owned(), val);
            }

            None => {
                if map.remove(entry_key).is_none() {
                    return;
                }
            }
        }

        self.set_string_dictionary(key, map);
    }

    /// 原子移除并返回字符串字典中的指定条目；若移除后字典为空则删除整个 `key`。
    fn take_string_dictionary_entry(&self, key: &str, entry_key: &str) -> Option<String> {
        let mut map = self.string_dictionary(key)?;
        let removed = map.remove(entry_key)?;

        if map.is_empty() {
            self.remove_object(key);
        } else {
            self.set_string_dictionary(key, map);
        }

        Some(removed)
    }

    /// 原子写入或移除整数字典中的单个条目。
    fn set_integer_dictionary_entry(&self, key: &str, entry_key: &str, value: Option<i64>) {
        let existing = self.integer_dictionary(key);

        if existing.is_none() && value.is_none() {
            return;
        }

        let mut map = existing.unwrap_or_default();

        match value {
            Some(val) => {
                map.insert(entry_key.to_owned(), val);
            }

            None => {
                if map.remove(entry_key).is_none() {
                    return;
                }
            }
        }

        self.set_integer_dictionary(key, map);
    }

    /// 原子写入或移除浮点数字典中的单个条目；忽略非有限浮点数。
    fn set_double_dictionary_entry(&self, key: &str, entry_key: &str, value: Option<f64>) {
        if matches!(value, Some(v) if !v.is_finite()) {
            return;
        }

        let existing = self.double_dictionary(key);

        if existing.is_none() && value.is_none() {
            return;
        }

        let mut map = existing.unwrap_or_default();

        match value {
            Some(val) => {
                map.insert(entry_key.to_owned(), val);
            }

            None => {
                if map.remove(entry_key).is_none() {
                    return;
                }
            }
        }

        self.set_double_dictionary(key, map);
    }

    /// 在写锁内按单调不倒退语义更新浮点数字典中的单个条目（仅当新值大于已有值时写入）；忽略非有限浮点数。
    fn set_monotonic_max_double_dictionary_entry(&self, key: &str, entry_key: &str, value: f64) {
        if !value.is_finite() {
            return;
        }

        let mut map = self.double_dictionary(key).unwrap_or_default();

        if map
            .get(entry_key)
            .is_some_and(|existing| *existing >= value)
        {
            return;
        }

        map.insert(entry_key.to_owned(), value);
        self.set_double_dictionary(key, map);
    }

    /// 原子写入或移除嵌套浮点数字典中的单个内层条目；忽略非有限浮点数，内层变空时清理空 `outer_key`。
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

        let existing = self.nested_double_dictionary(key);

        if existing.is_none() && value.is_none() {
            return;
        }

        let mut map = existing.unwrap_or_default();

        match value {
            Some(val) => {
                map.entry(outer_key.to_owned())
                    .or_default()
                    .insert(inner_key.to_owned(), val);
            }

            None => {
                let Some(inner) = map.get_mut(outer_key) else {
                    return;
                };

                if inner.remove(inner_key).is_none() {
                    return;
                }

                if inner.is_empty() {
                    map.remove(outer_key);
                }
            }
        }

        self.set_nested_double_dictionary(key, map);
    }

    /// 在写锁内按单调不倒退语义更新嵌套浮点数字典中的单个内层条目（仅当新值大于已有值时写入）；忽略非有限浮点数。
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

        let mut map = self.nested_double_dictionary(key).unwrap_or_default();

        if map
            .get(outer_key)
            .and_then(|inner| inner.get(inner_key))
            .is_some_and(|existing| *existing >= value)
        {
            return;
        }

        map.entry(outer_key.to_owned())
            .or_default()
            .insert(inner_key.to_owned(), value);
        self.set_nested_double_dictionary(key, map);
    }

    /// 原子写入或移除嵌套字符串字典中的单个条目。
    fn set_nested_string_dictionary_entry(
        &self,
        key: &str,
        entry_key: &str,
        value: Option<HashMap<String, String>>,
    ) {
        let existing = self.nested_string_dictionary(key);

        if existing.is_none() && value.is_none() {
            return;
        }

        let mut map = existing.unwrap_or_default();

        match value {
            Some(val) => {
                map.insert(entry_key.to_owned(), val);
            }

            None => {
                if map.remove(entry_key).is_none() {
                    return;
                }
            }
        }

        self.set_nested_string_dictionary(key, map);
    }

    /// 仅在 `entry_key` 尚未存在时原子插入嵌套字符串字典条目，返回是否实际插入。
    fn insert_nested_string_dictionary_entry_if_absent(
        &self,
        key: &str,
        entry_key: &str,
        value: HashMap<String, String>,
    ) -> bool {
        let mut map = self.nested_string_dictionary(key).unwrap_or_default();

        if map.contains_key(entry_key) {
            return false;
        }

        map.insert(entry_key.to_owned(), value);
        self.set_nested_string_dictionary(key, map);
        true
    }

    /// 指示该持久化端口是否基于磁盘文件持久化（用于区分跨重启文件进度锚点与纯内存测试端口）。
    fn uses_file_storage(&self) -> bool {
        false
    }

    /// 在存储锁内原子重映射整张字符串字典并返回精确处置状态；回调返回 `None` 时不做修改。
    /// 当 `allow_pending_queue` 为 `false` 时，锁阻塞、分桶待清理或写盘失败绝不改写内存也不入普通待写队列。
    fn update_string_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>,
    ) -> DictionaryUpdateStatus {
        let Some(current) = self.string_dictionary(key) else {
            return DictionaryUpdateStatus::Unchanged;
        };

        if let Some(next) = mutator(current) {
            self.set_string_dictionary(key, next);
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }

    /// 在存储锁内原子重映射整张整数字典并返回精确处置状态；回调返回 `None` 时不做修改。
    /// 当 `allow_pending_queue` 为 `false` 时，锁阻塞、分桶待清理或写盘失败绝不改写内存也不入普通待写队列。
    fn update_integer_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>,
    ) -> DictionaryUpdateStatus {
        let Some(current) = self.integer_dictionary(key) else {
            return DictionaryUpdateStatus::Unchanged;
        };

        if let Some(next) = mutator(current) {
            self.set_integer_dictionary(key, next);
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }

    /// 在存储锁内原子重映射整张浮点数字典并返回精确处置状态；回调返回 `None` 时不做修改。
    /// 当 `allow_pending_queue` 为 `false` 时，锁阻塞、分桶待清理或写盘失败绝不改写内存也不入普通待写队列。
    fn update_double_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>,
    ) -> DictionaryUpdateStatus {
        let Some(current) = self.double_dictionary(key) else {
            return DictionaryUpdateStatus::Unchanged;
        };

        if let Some(next) = mutator(current) {
            let filtered = next.into_iter().filter(|(_, v)| v.is_finite()).collect();
            self.set_double_dictionary(key, filtered);
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }

    /// 在存储锁内原子重映射整张嵌套浮点数字典并返回精确处置状态；回调返回 `None` 时不做修改。
    /// 当 `allow_pending_queue` 为 `false` 时，锁阻塞、分桶待清理或写盘失败绝不改写内存也不入普通待写队列。
    fn update_nested_double_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: NestedDoubleMapMutator<'_>,
    ) -> DictionaryUpdateStatus {
        let Some(current) = self.nested_double_dictionary(key) else {
            return DictionaryUpdateStatus::Unchanged;
        };

        if let Some(next) = mutator(current) {
            let filtered = next
                .into_iter()
                .map(|(outer, inner)| {
                    (
                        outer,
                        inner.into_iter().filter(|(_, v)| v.is_finite()).collect(),
                    )
                })
                .collect();
            self.set_nested_double_dictionary(key, filtered);
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }

    /// 在存储锁内原子重映射整张嵌套字符串字典并返回精确处置状态；回调返回 `None` 时不做修改。
    /// 当 `allow_pending_queue` 为 `false` 时，锁阻塞、分桶待清理或写盘失败绝不改写内存也不入普通待写队列。
    fn update_nested_string_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: NestedStringMapMutator<'_>,
    ) -> DictionaryUpdateStatus {
        let Some(current) = self.nested_string_dictionary(key) else {
            return DictionaryUpdateStatus::Unchanged;
        };

        if let Some(next) = mutator(current) {
            self.set_nested_string_dictionary(key, next);
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }

    /// 在存储锁内原子重映射整张字符串字典；回调返回 `None` 时不做修改。
    fn update_string_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>,
    ) {
        let _ = self.update_string_dictionary_with_status(key, true, mutator);
    }

    /// 在存储锁内原子重映射整张整数字典；回调返回 `None` 时不做修改。
    fn update_integer_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>,
    ) {
        let _ = self.update_integer_dictionary_with_status(key, true, mutator);
    }

    /// 在存储锁内原子重映射整张浮点数字典；回调返回 `None` 时不做修改。
    fn update_double_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>,
    ) {
        let _ = self.update_double_dictionary_with_status(key, true, mutator);
    }

    /// 在存储锁内原子重映射整张嵌套浮点数字典；回调返回 `None` 时不做修改。
    fn update_nested_double_dictionary(&self, key: &str, mutator: NestedDoubleMapMutator<'_>) {
        let _ = self.update_nested_double_dictionary_with_status(key, true, mutator);
    }

    /// 在存储锁内原子重映射整张嵌套字符串字典；回调返回 `None` 时不做修改。
    fn update_nested_string_dictionary(&self, key: &str, mutator: NestedStringMapMutator<'_>) {
        let _ = self.update_nested_string_dictionary_with_status(key, true, mutator);
    }

    /// 注册分桶待写结算后的弱引用观察回调（释放持久化锁后触发），供内存缓存型业务引擎同步最新快照。
    fn register_settlement_observer(&self, _observer: Weak<SettlementObserver>) {}
}

/// 凭据存储操作失败原因，对齐 Swift `KeychainError`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretStoreError {
    /// 服务名或账户名包含控制字符，或条目超出系统凭据工具上限。
    UnsupportedItem,

    /// 系统凭据工具以非零退出码结束。
    Exit(i32),
}

impl fmt::Display for SecretStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedItem => formatter.write_str("unsupported secret item"),
            Self::Exit(code) => write!(formatter, "secret store exited with code {code}"),
        }
    }
}

impl std::error::Error for SecretStoreError {}

/// 宿主机安全凭据存储端口：按 `(service, account)` 读写与删除敏感令牌。
pub trait SecretStorePort: Send + Sync + 'static {
    /// 读出指定服务名与账户名对应的凭据内容；条目不存在或不可读时返回 `None`。
    fn password(&self, service: &str, account: &str) -> Option<String>;

    /// 读取指定服务名与账户名对应的凭据内容；仅在确认不存在时返回 `Ok(None)`，底层读取失败返回 `Err(SecretStoreError)`，且瞬时失败绝不写入负缓存。
    fn read_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        Ok(self.password(service, account))
    }

    /// 存入或替换指定服务名与账户名对应的凭据内容。
    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError>;

    /// 仅当指定服务名与账户名尚不存在凭据时写入并返回 `Ok(true)`；
    /// 目标已存在任意条目时绝不覆盖并返回 `Ok(false)`；底层读写失败时返回 `Err(SecretStoreError)`。
    fn set_password_if_absent(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        if self.read_password(service, account)?.is_some() {
            return Ok(false);
        }

        self.set_password(password, service, account)?;
        Ok(true)
    }

    /// 删除指定服务名与账户名对应的凭据；不存在时不做任何事。
    fn remove_password(&self, service: &str, account: &str);

    /// 删除指定服务名与账户名对应的凭据；条目不存在或成功移除返回 `Ok(())`，底层删除失败返回 `Err(SecretStoreError)`。
    fn try_remove_password(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        self.remove_password(service, account);
        Ok(())
    }

    /// 仅当指定服务名与账户名当前存储的值存在且与 `expected_password` 完全一致时删除并返回 `Ok(true)`；
    /// 条目已不存在或值不相等时不删除并返回 `Ok(false)`；底层读取或删除失败返回 `Err(SecretStoreError)`。
    fn remove_password_if_matching(
        &self,
        expected_password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        if self.read_password(service, account)?.as_deref() != Some(expected_password) {
            return Ok(false);
        }

        self.try_remove_password(service, account)?;
        Ok(true)
    }

    /// 列举指定服务名下的全部账户名列表（去重排序）；底层查询失败时返回 `Err(SecretStoreError)`。
    fn list_accounts(&self, _service: &str) -> Result<Vec<String>, SecretStoreError> {
        Ok(Vec::new())
    }

    /// 将一个服务名下的全部条目迁移到另一个服务名下，账户名不变；目标服务下已存在同名账户时绝不覆盖。
    fn move_items(&self, source_service: &str, destination_service: &str);

    /// 使指定 `(service, account)` 在进程内的本地缓存失效，确保下次读取穿透到底层真实凭据存储。
    fn invalidate_cached_password(&self, _service: &str, _account: &str) {}
}

/// 无头核心引擎广播的增量领域事件。
#[derive(Debug, Clone, PartialEq)]
pub enum CoreEngineEvent {
    /// 核心运行配置快照已变更。
    SettingsChanged(EngineSettings),

    /// 仓库书签树、最近清空时间或失效标记已更新。
    BookmarksUpdated {
        /// 顶层书签项数量。
        count: usize,

        /// 当前失效仓库数量。
        missing_count: usize,
    },

    /// 仓库列表中的指定仓库工作树读取已结束。
    WorktreesUpdated {
        /// 触发工作树读取的仓库位置。
        location: EngineRepositoryLocation,
    },

    /// 仓库书签的工作树展开状态已切换。
    WorktreeExpansionChanged,

    /// 用户提交身份档案列表已更新。
    UserProfilesChanged,

    /// 文本区主题列表、无效文件清单或外观选中项已更新。
    ThemesChanged,

    /// 自定义工具栏按钮列表已更新。
    ToolbarButtonsChanged,

    /// 托管服务账号列表已更新。
    HostingAccountsChanged,

    /// Git 凭据作用域已变更。
    CredentialScopesChanged(Vec<String>),

    /// 活动记录列表已变更。
    ActivitiesChanged,
}

/// 引擎事件接收端接口。
pub trait EngineEventSink: Send + Sync + 'static {
    /// 接收一条核心引擎事件通知。
    fn on_event(&self, event: CoreEngineEvent);
}

impl<F> EngineEventSink for F
where
    F: Fn(CoreEngineEvent) + Send + Sync + 'static,
{
    fn on_event(&self, event: CoreEngineEvent) {
        self(event);
    }
}

/// 事件总线内部受互斥锁保护的订阅者表与关闭标志。
#[derive(Default)]
struct EventBusState {
    /// 下一个分配的订阅者句柄。
    next_id: u64,

    /// 是否已显式关闭。
    closed: bool,

    /// 活跃订阅者集合。
    subscribers: HashMap<u64, Arc<dyn EngineEventSink>>,
}

/// 无锁重入安全的核心事件总线：派发回调前先释放内部锁，杜绝重入死锁。
pub struct EngineEventBus {
    /// 订阅状态表。
    state: Mutex<EventBusState>,
}

impl EngineEventBus {
    /// 创建全新的事件总线。
    pub fn new() -> Self {
        Self {
            state: Mutex::new(EventBusState {
                next_id: 1,
                closed: false,
                subscribers: HashMap::new(),
            }),
        }
    }

    /// 注册订阅者并返回可用于取消订阅的句柄；总线已关闭时返回 `0`。
    pub fn subscribe(&self, sink: Arc<dyn EngineEventSink>) -> u64 {
        let mut guard = self.state.lock().expect("event bus lock poisoned");

        if guard.closed {
            return 0;
        }

        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        guard.subscribers.insert(id, sink);
        id
    }

    /// 注销指定句柄对应的订阅者。
    pub fn unsubscribe(&self, id: u64) {
        if id == 0 {
            return;
        }

        let mut guard = self.state.lock().expect("event bus lock poisoned");
        guard.subscribers.remove(&id);
    }

    /// 向当前全部订阅者广播事件；持锁仅做订阅者切片拷贝，随后立即释放锁再派发回调。
    pub fn emit(&self, event: CoreEngineEvent) {
        let sinks: Vec<Arc<dyn EngineEventSink>> = {
            let guard = self.state.lock().expect("event bus lock poisoned");

            if guard.closed || guard.subscribers.is_empty() {
                return;
            }

            guard.subscribers.values().cloned().collect()
        };

        for sink in sinks {
            sink.on_event(event.clone());
        }
    }

    /// 关闭事件总线并清空全部订阅者。
    pub fn close(&self) {
        let mut guard = self.state.lock().expect("event bus lock poisoned");
        guard.closed = true;
        guard.subscribers.clear();
    }
}

impl Default for EngineEventBus {
    fn default() -> Self {
        Self::new()
    }
}

/// 内存态持久化端口底层存储的值变体。
#[derive(Debug, Clone)]
enum StoredValue {
    /// 布尔值。
    Bool(bool),

    /// 整数值。
    Integer(i64),

    /// 浮点数值。
    Double(f64),

    /// 字符串值。
    String(String),

    /// 字符串数组。
    StringArray(Vec<String>),

    /// 原始二进制数据。
    Data(Vec<u8>),

    /// 日期值（Unix 秒）。
    Date(f64),

    /// 字符串对数组。
    StringPairs(Vec<Vec<String>>),

    /// 字符串字典。
    StringDictionary(HashMap<String, String>),

    /// 字符串到整数的字典。
    IntegerDictionary(HashMap<String, i64>),

    /// 字符串到浮点数的字典。
    DoubleDictionary(HashMap<String, f64>),

    /// 嵌套数值字典。
    NestedDoubleDictionary(HashMap<String, HashMap<String, f64>>),

    /// 嵌套字符串字典。
    NestedStringDictionary(HashMap<String, HashMap<String, String>>),
}

/// 纯内存持久化端口实现，供单元测试与无头基准隔离读写。
pub struct InMemoryPersistence {
    /// 模拟应用数据目录。
    application_support_directory: PathBuf,

    /// 模拟缓存目录。
    caches_directory: PathBuf,

    /// 线程安全的键值表。
    storage: Mutex<HashMap<String, StoredValue>>,
}

impl InMemoryPersistence {
    /// 使用指定目录路径创建内存持久化端口。
    pub fn new(application_support_directory: PathBuf, caches_directory: PathBuf) -> Self {
        Self {
            application_support_directory,
            caches_directory,
            storage: Mutex::new(HashMap::new()),
        }
    }
}

impl Default for InMemoryPersistence {
    fn default() -> Self {
        let base = std::env::temp_dir().join("spooky-memory");
        Self::new(base.join("support"), base.join("caches"))
    }
}

impl PersistencePort for InMemoryPersistence {
    fn application_support_directory(&self) -> PathBuf {
        self.application_support_directory.clone()
    }

    fn caches_directory(&self) -> PathBuf {
        self.caches_directory.clone()
    }

    fn bool(&self, key: &str) -> Option<bool> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::Bool(value)) => Some(*value),
            _ => None,
        }
    }

    fn integer(&self, key: &str) -> Option<i64> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::Integer(value)) => Some(*value),
            _ => None,
        }
    }

    fn double(&self, key: &str) -> Option<f64> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::Double(value)) => Some(*value),
            Some(StoredValue::Integer(value)) => Some(*value as f64),
            _ => None,
        }
    }

    fn string(&self, key: &str) -> Option<String> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::String(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn string_array(&self, key: &str) -> Option<Vec<String>> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::StringArray(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn data(&self, key: &str) -> Option<Vec<u8>> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::Data(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn date(&self, key: &str) -> Option<f64> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::Date(value)) => Some(*value),
            _ => None,
        }
    }

    fn string_pairs(&self, key: &str) -> Option<Vec<Vec<String>>> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::StringPairs(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn string_dictionary(&self, key: &str) -> Option<HashMap<String, String>> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::StringDictionary(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn integer_dictionary(&self, key: &str) -> Option<HashMap<String, i64>> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::IntegerDictionary(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn double_dictionary(&self, key: &str) -> Option<HashMap<String, f64>> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::DoubleDictionary(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn nested_double_dictionary(&self, key: &str) -> Option<HashMap<String, HashMap<String, f64>>> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::NestedDoubleDictionary(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn nested_string_dictionary(
        &self,
        key: &str,
    ) -> Option<HashMap<String, HashMap<String, String>>> {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            Some(StoredValue::NestedStringDictionary(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn set_bool(&self, key: &str, value: bool) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::Bool(value));
    }

    fn set_integer(&self, key: &str, value: i64) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::Integer(value));
    }

    fn set_double(&self, key: &str, value: f64) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::Double(value));
    }

    fn set_string(&self, key: &str, value: String) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::String(value));
    }

    fn set_string_array(&self, key: &str, value: Vec<String>) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::StringArray(value));
    }

    fn set_data(&self, key: &str, value: Vec<u8>) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::Data(value));
    }

    fn set_date(&self, key: &str, value: f64) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::Date(value));
    }

    fn set_string_pairs(&self, key: &str, value: Vec<Vec<String>>) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::StringPairs(value));
    }

    fn set_string_dictionary(&self, key: &str, value: HashMap<String, String>) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::StringDictionary(value));
    }

    fn set_integer_dictionary(&self, key: &str, value: HashMap<String, i64>) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::IntegerDictionary(value));
    }

    fn set_double_dictionary(&self, key: &str, value: HashMap<String, f64>) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::DoubleDictionary(value));
    }

    fn set_nested_double_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, f64>>,
    ) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::NestedDoubleDictionary(value));
    }

    fn set_nested_string_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, String>>,
    ) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .insert(key.to_owned(), StoredValue::NestedStringDictionary(value));
    }

    fn remove_object(&self, key: &str) {
        self.storage
            .lock()
            .expect("persistence lock poisoned")
            .remove(key);
    }

    fn data_load_state(&self, key: &str) -> DataLoadState {
        let guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get(key) {
            None => DataLoadState::Missing,
            Some(StoredValue::Data(bytes)) => DataLoadState::Bytes(bytes.clone()),
            Some(_) => DataLoadState::Unusable,
        }
    }

    fn try_update_data(
        &self,
        key: &str,
        _transactional: bool,
        mutator: &mut dyn FnMut(RawDataEntry<'_>) -> DataMutationDecision,
    ) -> DataUpdateStatus {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let decision = match guard.get(key) {
            None => mutator(RawDataEntry::Missing),
            Some(StoredValue::Data(value)) => mutator(RawDataEntry::Bytes(value.as_slice())),

            Some(_) => {
                let _ = mutator(RawDataEntry::Unusable);
                return DataUpdateStatus::Protected;
            }
        };

        match decision {
            DataMutationDecision::Write(next) => {
                guard.insert(key.to_owned(), StoredValue::Data(next));
                DataUpdateStatus::Persisted
            }

            DataMutationDecision::Unchanged => DataUpdateStatus::Unchanged,
            DataMutationDecision::ProtectCorrupted => DataUpdateStatus::Protected,
        }
    }

    fn set_string_set_member(&self, key: &str, member: &str, present: bool) {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get_mut(key) {
            Some(StoredValue::StringArray(items)) => {
                if present {
                    if !items.iter().any(|existing| existing == member) {
                        items.push(member.to_owned());
                    }
                } else {
                    items.retain(|existing| existing != member);
                }

                items.sort();
                items.dedup();
            }

            Some(_) => {}

            None => {
                if present {
                    guard.insert(
                        key.to_owned(),
                        StoredValue::StringArray(vec![member.to_owned()]),
                    );
                }
            }
        }
    }

    fn set_string_dictionary_entry(&self, key: &str, entry_key: &str, value: Option<String>) {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get_mut(key) {
            Some(StoredValue::StringDictionary(map)) => match value {
                Some(val) => {
                    map.insert(entry_key.to_owned(), val);
                }

                None => {
                    map.remove(entry_key);
                }
            },

            Some(_) => {}

            None => {
                if let Some(val) = value {
                    let mut map = HashMap::new();
                    map.insert(entry_key.to_owned(), val);
                    guard.insert(key.to_owned(), StoredValue::StringDictionary(map));
                }
            }
        }
    }

    fn take_string_dictionary_entry(&self, key: &str, entry_key: &str) -> Option<String> {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let StoredValue::StringDictionary(map) = guard.get_mut(key)? else {
            return None;
        };

        let removed = map.remove(entry_key)?;

        if map.is_empty() {
            guard.remove(key);
        }

        Some(removed)
    }

    fn set_integer_dictionary_entry(&self, key: &str, entry_key: &str, value: Option<i64>) {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get_mut(key) {
            Some(StoredValue::IntegerDictionary(map)) => match value {
                Some(val) => {
                    map.insert(entry_key.to_owned(), val);
                }

                None => {
                    map.remove(entry_key);
                }
            },

            Some(_) => {}

            None => {
                if let Some(val) = value {
                    let mut map = HashMap::new();
                    map.insert(entry_key.to_owned(), val);
                    guard.insert(key.to_owned(), StoredValue::IntegerDictionary(map));
                }
            }
        }
    }

    fn set_double_dictionary_entry(&self, key: &str, entry_key: &str, value: Option<f64>) {
        if matches!(value, Some(v) if !v.is_finite()) {
            return;
        }

        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get_mut(key) {
            Some(StoredValue::DoubleDictionary(map)) => match value {
                Some(val) => {
                    map.insert(entry_key.to_owned(), val);
                }

                None => {
                    map.remove(entry_key);
                }
            },

            Some(_) => {}

            None => {
                if let Some(val) = value {
                    let mut map = HashMap::new();
                    map.insert(entry_key.to_owned(), val);
                    guard.insert(key.to_owned(), StoredValue::DoubleDictionary(map));
                }
            }
        }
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

        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get_mut(key) {
            Some(StoredValue::NestedDoubleDictionary(map)) => match value {
                Some(val) => {
                    map.entry(outer_key.to_owned())
                        .or_default()
                        .insert(inner_key.to_owned(), val);
                }

                None => {
                    if let Some(inner) = map.get_mut(outer_key) {
                        inner.remove(inner_key);

                        if inner.is_empty() {
                            map.remove(outer_key);
                        }
                    }
                }
            },

            Some(_) => {}

            None => {
                if let Some(val) = value {
                    let mut inner = HashMap::new();
                    inner.insert(inner_key.to_owned(), val);
                    let mut map = HashMap::new();
                    map.insert(outer_key.to_owned(), inner);
                    guard.insert(key.to_owned(), StoredValue::NestedDoubleDictionary(map));
                }
            }
        }
    }

    fn set_nested_string_dictionary_entry(
        &self,
        key: &str,
        entry_key: &str,
        value: Option<HashMap<String, String>>,
    ) {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get_mut(key) {
            Some(StoredValue::NestedStringDictionary(map)) => match value {
                Some(val) => {
                    map.insert(entry_key.to_owned(), val);
                }

                None => {
                    map.remove(entry_key);
                }
            },

            Some(_) => {}

            None => {
                if let Some(val) = value {
                    let mut map = HashMap::new();
                    map.insert(entry_key.to_owned(), val);
                    guard.insert(key.to_owned(), StoredValue::NestedStringDictionary(map));
                }
            }
        }
    }

    fn insert_nested_string_dictionary_entry_if_absent(
        &self,
        key: &str,
        entry_key: &str,
        value: HashMap<String, String>,
    ) -> bool {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        match guard.get_mut(key) {
            Some(StoredValue::NestedStringDictionary(map)) => {
                if map.contains_key(entry_key) {
                    return false;
                }

                map.insert(entry_key.to_owned(), value);
                true
            }

            Some(_) => false,

            None => {
                let mut map = HashMap::new();
                map.insert(entry_key.to_owned(), value);
                guard.insert(key.to_owned(), StoredValue::NestedStringDictionary(map));
                true
            }
        }
    }

    fn update_string_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>,
    ) -> DictionaryUpdateStatus {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let current = match guard.get(key) {
            Some(StoredValue::StringDictionary(current)) => current.clone(),
            Some(_) => return DictionaryUpdateStatus::Protected,
            None => return DictionaryUpdateStatus::Unchanged,
        };

        if let Some(next) = mutator(current) {
            guard.insert(key.to_owned(), StoredValue::StringDictionary(next));
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }

    fn update_integer_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>,
    ) -> DictionaryUpdateStatus {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let current = match guard.get(key) {
            Some(StoredValue::IntegerDictionary(current)) => current.clone(),
            Some(_) => return DictionaryUpdateStatus::Protected,
            None => return DictionaryUpdateStatus::Unchanged,
        };

        if let Some(next) = mutator(current) {
            guard.insert(key.to_owned(), StoredValue::IntegerDictionary(next));
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }

    fn update_double_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: &mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>,
    ) -> DictionaryUpdateStatus {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let current = match guard.get(key) {
            Some(StoredValue::DoubleDictionary(current)) => current.clone(),
            Some(_) => return DictionaryUpdateStatus::Protected,
            None => return DictionaryUpdateStatus::Unchanged,
        };

        if let Some(next) = mutator(current) {
            let filtered = next.into_iter().filter(|(_, v)| v.is_finite()).collect();
            guard.insert(key.to_owned(), StoredValue::DoubleDictionary(filtered));
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }

    fn update_nested_double_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: NestedDoubleMapMutator<'_>,
    ) -> DictionaryUpdateStatus {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let current = match guard.get(key) {
            Some(StoredValue::NestedDoubleDictionary(current)) => current.clone(),
            Some(_) => return DictionaryUpdateStatus::Protected,
            None => return DictionaryUpdateStatus::Unchanged,
        };

        if let Some(next) = mutator(current) {
            let filtered = next
                .into_iter()
                .map(|(outer, inner)| {
                    (
                        outer,
                        inner.into_iter().filter(|(_, v)| v.is_finite()).collect(),
                    )
                })
                .collect();
            guard.insert(
                key.to_owned(),
                StoredValue::NestedDoubleDictionary(filtered),
            );
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }

    fn update_nested_string_dictionary_with_status(
        &self,
        key: &str,
        _allow_pending_queue: bool,
        mutator: NestedStringMapMutator<'_>,
    ) -> DictionaryUpdateStatus {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let current = match guard.get(key) {
            Some(StoredValue::NestedStringDictionary(current)) => current.clone(),
            Some(_) => return DictionaryUpdateStatus::Protected,
            None => return DictionaryUpdateStatus::Unchanged,
        };

        if let Some(next) = mutator(current) {
            guard.insert(key.to_owned(), StoredValue::NestedStringDictionary(next));
            DictionaryUpdateStatus::Persisted
        } else {
            DictionaryUpdateStatus::Unchanged
        }
    }
}

/// 纯内存凭据存储实现，供无头核心引擎默认配置与单元测试隔离读写。
#[derive(Default)]
pub struct InMemorySecretStore {
    /// 以 `(service, account)` 为键的凭据表。
    storage: Mutex<HashMap<(String, String), String>>,
}

impl InMemorySecretStore {
    /// 创建空的内存凭据存储。
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStorePort for InMemorySecretStore {
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.storage
            .lock()
            .expect("secret store lock poisoned")
            .get(&(service.to_owned(), account.to_owned()))
            .cloned()
    }

    fn read_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        Ok(self.password(service, account))
    }

    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        self.storage
            .lock()
            .expect("secret store lock poisoned")
            .insert(
                (service.to_owned(), account.to_owned()),
                password.to_owned(),
            );
        Ok(())
    }

    fn set_password_if_absent(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        let mut guard = self.storage.lock().expect("secret store lock poisoned");
        let key = (service.to_owned(), account.to_owned());

        if guard.contains_key(&key) {
            return Ok(false);
        }

        guard.insert(key, password.to_owned());
        Ok(true)
    }

    fn remove_password(&self, service: &str, account: &str) {
        self.storage
            .lock()
            .expect("secret store lock poisoned")
            .remove(&(service.to_owned(), account.to_owned()));
    }

    fn try_remove_password(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        self.remove_password(service, account);
        Ok(())
    }

    fn remove_password_if_matching(
        &self,
        expected_password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        let mut guard = self.storage.lock().expect("secret store lock poisoned");
        let key = (service.to_owned(), account.to_owned());

        if guard.get(&key).map(String::as_str) != Some(expected_password) {
            return Ok(false);
        }

        guard.remove(&key);
        Ok(true)
    }

    fn list_accounts(&self, service: &str) -> Result<Vec<String>, SecretStoreError> {
        let guard = self.storage.lock().expect("secret store lock poisoned");
        let mut accounts: Vec<String> = guard
            .keys()
            .filter(|(entry_service, _)| entry_service == service)
            .map(|(_, account)| account.clone())
            .collect();
        accounts.sort();
        accounts.dedup();
        Ok(accounts)
    }

    fn move_items(&self, source_service: &str, destination_service: &str) {
        if source_service == destination_service {
            return;
        }

        let mut guard = self.storage.lock().expect("secret store lock poisoned");
        let keys: Vec<(String, String)> = guard
            .keys()
            .filter(|(service, _)| service == source_service)
            .cloned()
            .collect();

        for key in keys {
            let destination_key = (destination_service.to_owned(), key.1.clone());

            // 目标服务下该账户已存在凭据时严禁覆盖，同时保留源条目。
            if guard.contains_key(&destination_key) {
                continue;
            }

            if let Some(value) = guard.remove(&key) {
                guard.insert(destination_key, value);
            }
        }
    }
}
