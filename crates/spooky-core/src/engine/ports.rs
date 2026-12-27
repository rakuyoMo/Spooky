//! 跨平台持久化端口、凭据存储端口、无锁重入安全事件总线及纯内存测试实现。

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::settings::EngineSettings;
use super::wire::EngineRepositoryLocation;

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

/// `try_update_data` 的最终执行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataUpdateStatus {
    /// 新值已成功持久化落盘（或写入内存端口）。
    Persisted,

    /// 回调未请求写入。
    Unchanged,

    /// 分桶异常、值类型冲突或业务载荷损坏，原磁盘数据已受保护未覆盖。
    Protected,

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

    /// 在存储锁内原子重映射整张字符串字典；回调返回 `None` 时不做修改。
    fn update_string_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>,
    ) {
        let Some(current) = self.string_dictionary(key) else {
            return;
        };

        if let Some(next) = mutator(current) {
            self.set_string_dictionary(key, next);
        }
    }

    /// 在存储锁内原子重映射整张整数字典；回调返回 `None` 时不做修改。
    fn update_integer_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>,
    ) {
        let Some(current) = self.integer_dictionary(key) else {
            return;
        };

        if let Some(next) = mutator(current) {
            self.set_integer_dictionary(key, next);
        }
    }

    /// 在存储锁内原子重映射整张浮点数字典；回调返回 `None` 时不做修改。
    fn update_double_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>,
    ) {
        let Some(current) = self.double_dictionary(key) else {
            return;
        };

        if let Some(next) = mutator(current) {
            let filtered = next.into_iter().filter(|(_, v)| v.is_finite()).collect();
            self.set_double_dictionary(key, filtered);
        }
    }

    /// 在存储锁内原子重映射整张嵌套浮点数字典；回调返回 `None` 时不做修改。
    fn update_nested_double_dictionary(&self, key: &str, mutator: NestedDoubleMapMutator<'_>) {
        let Some(current) = self.nested_double_dictionary(key) else {
            return;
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
        }
    }

    /// 在存储锁内原子重映射整张嵌套字符串字典；回调返回 `None` 时不做修改。
    fn update_nested_string_dictionary(&self, key: &str, mutator: NestedStringMapMutator<'_>) {
        let Some(current) = self.nested_string_dictionary(key) else {
            return;
        };

        if let Some(next) = mutator(current) {
            self.set_nested_string_dictionary(key, next);
        }
    }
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

    /// 存入或替换指定服务名与账户名对应的凭据内容。
    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError>;

    /// 删除指定服务名与账户名对应的凭据；不存在时不做任何事。
    fn remove_password(&self, service: &str, account: &str);

    /// 将一个服务名下的全部条目迁移到另一个服务名下，账户名不变。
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

    fn update_string_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>,
    ) {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let Some(StoredValue::StringDictionary(current)) = guard.get(key) else {
            return;
        };

        if let Some(next) = mutator(current.clone()) {
            guard.insert(key.to_owned(), StoredValue::StringDictionary(next));
        }
    }

    fn update_integer_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, i64>) -> Option<HashMap<String, i64>>,
    ) {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let Some(StoredValue::IntegerDictionary(current)) = guard.get(key) else {
            return;
        };

        if let Some(next) = mutator(current.clone()) {
            guard.insert(key.to_owned(), StoredValue::IntegerDictionary(next));
        }
    }

    fn update_double_dictionary(
        &self,
        key: &str,
        mutator: &mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>,
    ) {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let Some(StoredValue::DoubleDictionary(current)) = guard.get(key) else {
            return;
        };

        if let Some(next) = mutator(current.clone()) {
            let filtered = next.into_iter().filter(|(_, v)| v.is_finite()).collect();
            guard.insert(key.to_owned(), StoredValue::DoubleDictionary(filtered));
        }
    }

    fn update_nested_double_dictionary(&self, key: &str, mutator: NestedDoubleMapMutator<'_>) {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let Some(StoredValue::NestedDoubleDictionary(current)) = guard.get(key) else {
            return;
        };

        if let Some(next) = mutator(current.clone()) {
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
        }
    }

    fn update_nested_string_dictionary(&self, key: &str, mutator: NestedStringMapMutator<'_>) {
        let mut guard = self.storage.lock().expect("persistence lock poisoned");

        let Some(StoredValue::NestedStringDictionary(current)) = guard.get(key) else {
            return;
        };

        if let Some(next) = mutator(current.clone()) {
            guard.insert(key.to_owned(), StoredValue::NestedStringDictionary(next));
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

    fn remove_password(&self, service: &str, account: &str) {
        self.storage
            .lock()
            .expect("secret store lock poisoned")
            .remove(&(service.to_owned(), account.to_owned()));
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
            if let Some(value) = guard.remove(&key) {
                guard.insert((destination_service.to_owned(), key.1), value);
            }
        }
    }
}
