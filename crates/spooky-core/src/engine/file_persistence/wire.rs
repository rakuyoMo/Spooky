//! 跨平台持久化分桶定义、带 `schemaVersion` 的 JSON 线格式、同目录原子落盘与脱敏错误码。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use serde::{Deserialize, Serialize};

use crate::engine::bookmarks::{BookmarkEngine, json_nesting_depth_within};
use crate::engine::wire::{base64_decode, base64_encode, rename_replacing_with_windows_retry};
use crate::foundation::random_bytes;

/// 持久化存储分桶文件的当前结构版本号。
pub const STORAGE_SCHEMA_VERSION: u32 = 1;

/// 存量 `UserDefaults` 一次性迁移的当前完成版本号。
pub const MIGRATION_VERSION: u32 = 2;

/// 存量迁移完成标记文件名。
pub const MIGRATION_FILE_NAME: &str = "migration.json";

/// 迁移完成前用于持久化删除屏蔽状态的隐藏文件名。
pub(crate) const MIGRATION_PENDING_FILE_NAME: &str = ".migration-pending.json";

/// 跨实例持久化写锁文件名。
pub(crate) const STORAGE_LOCK_FILE_NAME: &str = ".storage.lock";

/// `JsonData` 内联落盘允许的最大容器嵌套深度（为分桶外层 `BucketDocument` 预留安全余量，避免超出 `serde_json` 默认 128 层上限）。
pub(crate) const MAX_INLINE_JSON_DEPTH: usize = 120;

/// 分桶 JSON 解码允许的最大容器嵌套深度（兼容历史版本写出的深层 `jsonData` 书签分桶并防止恶意深嵌套栈溢出）。
pub(crate) const MAX_BUCKET_JSON_DECODE_DEPTH: usize = BookmarkEngine::MAX_BOOKMARK_JSON_DEPTH + 8;

/// 同目录创建唯一临时文件的最大重试次数。
const MAX_TEMP_FILE_ATTEMPTS: usize = 16;

/// 按数据生命周期与领域职责划分的 7 个持久化存储分桶。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StorageBucket {
    /// 书签树与最近打开列表清空时刻（用户数据）。
    Bookmarks,

    /// 用户提交人身份档案（用户数据）。
    UserProfiles,

    /// 托管服务账号列表与远端手动关联，绝不存放令牌（用户数据）。
    HostingAccounts,

    /// 服务器仓库本机位置配置（用户数据）。
    ServerLocations,

    /// 自定义工具栏按钮配置（用户数据）。
    ToolbarButtons,

    /// 仓库级运行状态与自动维护时间戳（非用户数据，重置设置时清空）。
    RepositoryState,

    /// 核心运行配置、主题选择、本机执行设置及通用设置键（非用户数据，重置设置时清空）。
    Settings,
}

impl StorageBucket {
    /// 全部 7 个分桶的固定遍历顺序。
    pub const ALL: [Self; 7] = [
        Self::Bookmarks,
        Self::UserProfiles,
        Self::HostingAccounts,
        Self::ServerLocations,
        Self::ToolbarButtons,
        Self::RepositoryState,
        Self::Settings,
    ];

    /// 返回分桶在定长数组中的紧凑下标（与 `Self::ALL` 顺序严格一致）。
    pub const fn index(self) -> usize {
        match self {
            Self::Bookmarks => 0,
            Self::UserProfiles => 1,
            Self::HostingAccounts => 2,
            Self::ServerLocations => 3,
            Self::ToolbarButtons => 4,
            Self::RepositoryState => 5,
            Self::Settings => 6,
        }
    }

    /// 对应的磁盘 JSON 文件名。
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Bookmarks => "bookmarks.json",
            Self::UserProfiles => "user-profiles.json",
            Self::HostingAccounts => "hosting-accounts.json",
            Self::ServerLocations => "server-locations.json",
            Self::ToolbarButtons => "toolbar-buttons.json",
            Self::RepositoryState => "repository-state.json",
            Self::Settings => "settings.json",
        }
    }

    /// 是否属于 `reset_settings()` 时必须完整保留的用户数据分桶。
    pub const fn is_user_data(self) -> bool {
        matches!(
            self,
            Self::Bookmarks
                | Self::UserProfiles
                | Self::HostingAccounts
                | Self::ServerLocations
                | Self::ToolbarButtons
        )
    }

    /// 根据持久化键名路由到对应的存储分桶；未显式归类的键默认落入 `Settings`。
    pub fn for_key(key: &str) -> Self {
        match key {
            "repositoryBookmarks" | "recentlyOpenedClearedDate" => Self::Bookmarks,

            "userProfiles" => Self::UserProfiles,

            "hostingAccounts" | "hostingAssociations" | "hostingPendingCredentialRemovals" => {
                Self::HostingAccounts
            }

            "serverLocalLocations" | "serverLocalFolders" => Self::ServerLocations,

            "customToolbarButtons" => Self::ToolbarButtons,

            "repositoryListExpandedWorktrees"
            | "hostingServices"
            | "autoArchiveLastCheck"
            | "remoteLastFetch"
            | "workingCopyViewModes" => Self::RepositoryState,

            _ => Self::Settings,
        }
    }
}

/// 磁盘 JSON 文件中单条键值的带类型标签序列化表示。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub enum PersistedValue {
    /// 布尔值。
    Bool(bool),

    /// 64 位有符号整数。
    Integer(i64),

    /// 有限浮点数。
    Double(f64),

    /// 字符串。
    String(String),

    /// 字符串数组。
    StringArray(Vec<String>),

    /// 原生可读 JSON 结构承载的二进制载荷。
    JsonData(serde_json::Value),

    /// 任意非 JSON 二进制载荷的 RFC 4648 Base64 编码。
    Base64Data(String),

    /// Unix 秒时间戳。
    Date(f64),

    /// 字符串对数组（如自定义环境变量列表）。
    StringPairs(Vec<Vec<String>>),

    /// 字符串字典。
    StringDictionary(BTreeMap<String, String>),

    /// 字符串到整数的字典。
    IntegerDictionary(BTreeMap<String, i64>),

    /// 字符串到浮点数的字典。
    DoubleDictionary(BTreeMap<String, f64>),

    /// 按键分组的嵌套浮点数字典。
    NestedDoubleDictionary(BTreeMap<String, BTreeMap<String, f64>>),

    /// 按键分组的嵌套字符串字典。
    NestedStringDictionary(BTreeMap<String, BTreeMap<String, String>>),
}

/// 内存中维护的持久化值：对 `Data` 同步缓存原始字节，消除重复序列化引起的字节缓存抖动。
#[derive(Debug, Clone)]
pub enum MemoryValue {
    /// 布尔值。
    Bool(bool),

    /// 64 位有符号整数。
    Integer(i64),

    /// 有限浮点数。
    Double(f64),

    /// 字符串。
    String(String),

    /// 字符串数组。
    StringArray(Vec<String>),

    /// 二进制载荷及其可选的结构化 JSON 解析视图。
    Data {
        /// 原始字节缓存。
        raw_bytes: Vec<u8>,

        /// 若字节可解析为合法 JSON，则磁盘落盘为结构化 `JsonData`。
        parsed_json: Option<serde_json::Value>,
    },

    /// Unix 秒时间戳。
    Date(f64),

    /// 字符串对数组。
    StringPairs(Vec<Vec<String>>),

    /// 字符串字典。
    StringDictionary(BTreeMap<String, String>),

    /// 字符串到整数的字典。
    IntegerDictionary(BTreeMap<String, i64>),

    /// 字符串到浮点数的字典。
    DoubleDictionary(BTreeMap<String, f64>),

    /// 嵌套浮点数字典。
    NestedDoubleDictionary(BTreeMap<String, BTreeMap<String, f64>>),

    /// 嵌套字符串字典。
    NestedStringDictionary(BTreeMap<String, BTreeMap<String, String>>),
}

impl MemoryValue {
    /// 从原始二进制字节构造内存数据值，并在嵌套深度处于分桶安全范围内时解析结构化 JSON 视图。
    pub fn from_raw_data(raw_bytes: Vec<u8>) -> Self {
        let parsed_json = serde_json::from_slice::<serde_json::Value>(&raw_bytes)
            .ok()
            .filter(|json| json_value_depth(json) <= MAX_INLINE_JSON_DEPTH);

        Self::Data {
            raw_bytes,
            parsed_json,
        }
    }

    /// 转换为磁盘持久化线格式值。
    pub fn to_persisted(&self) -> PersistedValue {
        match self {
            Self::Bool(value) => PersistedValue::Bool(*value),
            Self::Integer(value) => PersistedValue::Integer(*value),
            Self::Double(value) => PersistedValue::Double(*value),
            Self::String(value) => PersistedValue::String(value.clone()),
            Self::StringArray(value) => PersistedValue::StringArray(value.clone()),

            Self::Data {
                raw_bytes,
                parsed_json,
            } => match parsed_json {
                Some(json) => PersistedValue::JsonData(json.clone()),
                None => PersistedValue::Base64Data(base64_encode(raw_bytes)),
            },

            Self::Date(value) => PersistedValue::Date(*value),
            Self::StringPairs(value) => PersistedValue::StringPairs(value.clone()),
            Self::StringDictionary(value) => PersistedValue::StringDictionary(value.clone()),
            Self::IntegerDictionary(value) => PersistedValue::IntegerDictionary(value.clone()),
            Self::DoubleDictionary(value) => PersistedValue::DoubleDictionary(value.clone()),
            Self::NestedDoubleDictionary(value) => {
                PersistedValue::NestedDoubleDictionary(value.clone())
            }
            Self::NestedStringDictionary(value) => {
                PersistedValue::NestedStringDictionary(value.clone())
            }
        }
    }

    /// 从磁盘持久化线格式值构造内存值并校验 Base64 与有限浮点数。
    pub fn from_persisted(value: PersistedValue) -> Result<Self, DecodeError> {
        match value {
            PersistedValue::Bool(v) => Ok(Self::Bool(v)),
            PersistedValue::Integer(v) => Ok(Self::Integer(v)),

            PersistedValue::Double(v) => {
                if !v.is_finite() {
                    return Err(DecodeError::CorruptedValue);
                }

                Ok(Self::Double(v))
            }

            PersistedValue::String(v) => Ok(Self::String(v)),
            PersistedValue::StringArray(v) => Ok(Self::StringArray(v)),

            PersistedValue::JsonData(json) => {
                let raw_bytes =
                    serde_json::to_vec(&json).map_err(|_| DecodeError::CorruptedValue)?;
                let parsed_json =
                    (json_value_depth(&json) <= MAX_INLINE_JSON_DEPTH).then_some(json);

                Ok(Self::Data {
                    raw_bytes,
                    parsed_json,
                })
            }

            PersistedValue::Base64Data(encoded) => {
                let raw_bytes =
                    base64_decode(&encoded).map_err(|_| DecodeError::CorruptedBase64)?;

                Ok(Self::Data {
                    raw_bytes,
                    parsed_json: None,
                })
            }

            PersistedValue::Date(v) => {
                if !v.is_finite() {
                    return Err(DecodeError::CorruptedValue);
                }

                Ok(Self::Date(v))
            }

            PersistedValue::StringPairs(v) => Ok(Self::StringPairs(v)),
            PersistedValue::StringDictionary(v) => Ok(Self::StringDictionary(v)),
            PersistedValue::IntegerDictionary(v) => Ok(Self::IntegerDictionary(v)),

            PersistedValue::DoubleDictionary(map) => {
                if map.values().any(|value| !value.is_finite()) {
                    return Err(DecodeError::CorruptedValue);
                }

                Ok(Self::DoubleDictionary(map))
            }

            PersistedValue::NestedDoubleDictionary(map) => {
                if map
                    .values()
                    .flat_map(|inner| inner.values())
                    .any(|value| !value.is_finite())
                {
                    return Err(DecodeError::CorruptedValue);
                }

                Ok(Self::NestedDoubleDictionary(map))
            }

            PersistedValue::NestedStringDictionary(v) => Ok(Self::NestedStringDictionary(v)),
        }
    }
}

impl PartialEq for MemoryValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(l), Self::Bool(r)) => l == r,
            (Self::Integer(l), Self::Integer(r)) => l == r,
            (Self::Double(l), Self::Double(r)) => l == r,
            (Self::String(l), Self::String(r)) => l == r,
            (Self::StringArray(l), Self::StringArray(r)) => l == r,

            (
                Self::Data {
                    raw_bytes: l_raw,
                    parsed_json: l_json,
                },
                Self::Data {
                    raw_bytes: r_raw,
                    parsed_json: r_json,
                },
            ) => {
                if l_raw == r_raw {
                    return true;
                }

                if let (Some(l), Some(r)) = (l_json, r_json) {
                    return l == r;
                }

                // 兼容单侧或双侧因嵌套超内联上限而未预解析的场景，仅当两侧均为合法 JSON 时按值语义比较。
                match (l_json.as_ref(), r_json.as_ref()) {
                    (Some(l), None) => parse_json_within_depth(r_raw, MAX_BUCKET_JSON_DECODE_DEPTH)
                        .is_some_and(|r| l == &r),

                    (None, Some(r)) => parse_json_within_depth(l_raw, MAX_BUCKET_JSON_DECODE_DEPTH)
                        .is_some_and(|l| &l == r),

                    (None, None) => matches!(
                        (
                            parse_json_within_depth(l_raw, MAX_BUCKET_JSON_DECODE_DEPTH),
                            parse_json_within_depth(r_raw, MAX_BUCKET_JSON_DECODE_DEPTH),
                        ),
                        (Some(l), Some(r)) if l == r
                    ),

                    (Some(_), Some(_)) => unreachable!(),
                }
            }

            (Self::Date(l), Self::Date(r)) => l == r,
            (Self::StringPairs(l), Self::StringPairs(r)) => l == r,
            (Self::StringDictionary(l), Self::StringDictionary(r)) => l == r,
            (Self::IntegerDictionary(l), Self::IntegerDictionary(r)) => l == r,
            (Self::DoubleDictionary(l), Self::DoubleDictionary(r)) => l == r,
            (Self::NestedDoubleDictionary(l), Self::NestedDoubleDictionary(r)) => l == r,
            (Self::NestedStringDictionary(l), Self::NestedStringDictionary(r)) => l == r,
            _ => false,
        }
    }
}

/// 在受控最大容器嵌套深度内解析 JSON 字节流，解析失败或存在尾随数据时返回 `None`。
fn parse_json_within_depth(bytes: &[u8], max_depth: usize) -> Option<serde_json::Value> {
    let text = std::str::from_utf8(bytes).ok()?;

    if !json_nesting_depth_within(bytes, max_depth) {
        return None;
    }

    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();

    let value = serde_json::Value::deserialize(&mut deserializer).ok()?;
    deserializer.end().ok()?;
    Some(value)
}

/// 按语义比较两条可选持久化线格式值，消除 JSON 对象键顺序与空白格式化差异导致的冲突误判。
pub(crate) fn persisted_values_semantically_equal(
    left: Option<&PersistedValue>,
    right: Option<&PersistedValue>,
) -> bool {
    match (left, right) {
        (None, None) => true,

        (Some(l), Some(r)) => match (l, r) {
            (PersistedValue::Bool(a), PersistedValue::Bool(b)) => a == b,
            (PersistedValue::Integer(a), PersistedValue::Integer(b)) => a == b,
            (PersistedValue::Double(a), PersistedValue::Double(b)) => a == b,
            (PersistedValue::String(a), PersistedValue::String(b)) => a == b,
            (PersistedValue::StringArray(a), PersistedValue::StringArray(b)) => a == b,
            (PersistedValue::JsonData(a), PersistedValue::JsonData(b)) => a == b,
            (PersistedValue::Date(a), PersistedValue::Date(b)) => a == b,
            (PersistedValue::StringPairs(a), PersistedValue::StringPairs(b)) => a == b,
            (PersistedValue::StringDictionary(a), PersistedValue::StringDictionary(b)) => a == b,
            (PersistedValue::IntegerDictionary(a), PersistedValue::IntegerDictionary(b)) => a == b,
            (PersistedValue::DoubleDictionary(a), PersistedValue::DoubleDictionary(b)) => a == b,
            (
                PersistedValue::NestedDoubleDictionary(a),
                PersistedValue::NestedDoubleDictionary(b),
            ) => a == b,
            (
                PersistedValue::NestedStringDictionary(a),
                PersistedValue::NestedStringDictionary(b),
            ) => a == b,

            (PersistedValue::Base64Data(a), PersistedValue::Base64Data(b)) => {
                if a == b {
                    return true;
                }

                match (base64_decode(a), base64_decode(b)) {
                    (Ok(la), Ok(lb)) => {
                        la == lb
                            || matches!(
                                (
                                    parse_json_within_depth(&la, MAX_BUCKET_JSON_DECODE_DEPTH),
                                    parse_json_within_depth(&lb, MAX_BUCKET_JSON_DECODE_DEPTH),
                                ),
                                (Some(ja), Some(jb)) if ja == jb
                            )
                    }

                    _ => false,
                }
            }

            (PersistedValue::JsonData(json), PersistedValue::Base64Data(encoded))
            | (PersistedValue::Base64Data(encoded), PersistedValue::JsonData(json)) => {
                base64_decode(encoded)
                    .ok()
                    .and_then(|bytes| parse_json_within_depth(&bytes, MAX_BUCKET_JSON_DECODE_DEPTH))
                    .is_some_and(|parsed| &parsed == json)
            }

            _ => false,
        },

        _ => false,
    }
}

/// 分桶磁盘 JSON 顶层借用序列化包装，避免整桶写盘时深拷贝键与值。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BucketDocumentRef<V: Serialize> {
    /// 文件格式版本号，固定为 `STORAGE_SCHEMA_VERSION`。
    schema_version: u32,

    /// 按键字典序排列的分桶键值序列化视图。
    values: V,
}

/// 单条内存持久化值的借用线格式序列化视图，与 `PersistedValue` 产出完全一致的带标签 JSON。
#[derive(Serialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
enum PersistedValueRef<'a> {
    /// 布尔值。
    Bool(bool),

    /// 64 位有符号整数。
    Integer(i64),

    /// 有限浮点数。
    Double(f64),

    /// 字符串借用。
    String(&'a str),

    /// 字符串数组切片。
    StringArray(&'a [String]),

    /// 原生可读 JSON 结构借用。
    JsonData(&'a serde_json::Value),

    /// 非 JSON 二进制载荷的 RFC 4648 Base64 编码。
    Base64Data(String),

    /// Unix 秒时间戳。
    Date(f64),

    /// 字符串对数组切片。
    StringPairs(&'a [Vec<String>]),

    /// 字符串字典借用。
    StringDictionary(&'a BTreeMap<String, String>),

    /// 整数字典借用。
    IntegerDictionary(&'a BTreeMap<String, i64>),

    /// 浮点数字典借用。
    DoubleDictionary(&'a BTreeMap<String, f64>),

    /// 嵌套浮点数字典借用。
    NestedDoubleDictionary(&'a BTreeMap<String, BTreeMap<String, f64>>),

    /// 嵌套字符串字典借用。
    NestedStringDictionary(&'a BTreeMap<String, BTreeMap<String, String>>),
}

impl<'a> PersistedValueRef<'a> {
    /// 从内存持久化值构造零拷贝借用序列化视图。
    fn from_memory(value: &'a MemoryValue) -> Self {
        match value {
            MemoryValue::Bool(v) => Self::Bool(*v),
            MemoryValue::Integer(v) => Self::Integer(*v),
            MemoryValue::Double(v) => Self::Double(*v),
            MemoryValue::String(v) => Self::String(v.as_str()),
            MemoryValue::StringArray(v) => Self::StringArray(v.as_slice()),

            MemoryValue::Data {
                raw_bytes,
                parsed_json,
            } => match parsed_json {
                Some(json) => Self::JsonData(json),
                None => Self::Base64Data(base64_encode(raw_bytes)),
            },

            MemoryValue::Date(v) => Self::Date(*v),
            MemoryValue::StringPairs(v) => Self::StringPairs(v.as_slice()),
            MemoryValue::StringDictionary(v) => Self::StringDictionary(v),
            MemoryValue::IntegerDictionary(v) => Self::IntegerDictionary(v),
            MemoryValue::DoubleDictionary(v) => Self::DoubleDictionary(v),
            MemoryValue::NestedDoubleDictionary(v) => Self::NestedDoubleDictionary(v),
            MemoryValue::NestedStringDictionary(v) => Self::NestedStringDictionary(v),
        }
    }
}

/// 分桶内存映射的零拷贝有序序列化包装。
struct BucketMemoryMapRef<'a>(&'a BTreeMap<String, MemoryValue>);

impl Serialize for BucketMemoryMapRef<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.collect_map(
            self.0
                .iter()
                .map(|(key, value)| (key, PersistedValueRef::from_memory(value))),
        )
    }
}

/// 迁移完成标记文件的磁盘 JSON 结构。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MigrationMarkerDocument {
    /// 标记文件自身的结构版本号。
    schema_version: u32,

    /// 已完成的迁移版本号。
    completed_version: u32,
}

/// 迁移完成前落盘的待处理删除屏蔽状态，防止迁移失败后重启导致已删记录复活。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MigrationPendingState {
    /// 文件结构版本号，固定为 `STORAGE_SCHEMA_VERSION`。
    pub(crate) schema_version: u32,

    /// 未完成初始迁移前显式删除的键集合。
    #[serde(default)]
    pub(crate) suppressed_legacy_keys: BTreeSet<String>,

    /// 已登记删除屏蔽的键对应的磁盘基准值，用于迁移合并与重放时识别并发新写入。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) suppressed_disk_bases: BTreeMap<String, Option<PersistedValue>>,

    /// 未完成初始迁移前是否执行过 `reset_settings()`。
    #[serde(default)]
    pub(crate) legacy_settings_suppressed: bool,

    /// 未完成初始迁移前已在磁盘实际删除、不可再从旧源回退复活的分桶集合。
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) suppressed_legacy_buckets: BTreeSet<StorageBucket>,
}

impl MigrationPendingState {
    /// 构造带当前结构版本号的待处理删除状态。
    pub(crate) fn new(
        suppressed_legacy_keys: BTreeSet<String>,
        suppressed_disk_bases: BTreeMap<String, Option<PersistedValue>>,
        legacy_settings_suppressed: bool,
        suppressed_legacy_buckets: BTreeSet<StorageBucket>,
    ) -> Self {
        Self {
            schema_version: STORAGE_SCHEMA_VERSION,
            suppressed_legacy_keys,
            suppressed_disk_bases,
            legacy_settings_suppressed,
            suppressed_legacy_buckets,
        }
    }

    /// 是否不包含任何待持久化的屏蔽状态。
    pub(crate) fn is_empty(&self) -> bool {
        self.suppressed_legacy_keys.is_empty()
            && self.suppressed_legacy_buckets.is_empty()
            && !self.legacy_settings_suppressed
    }
}

/// 迭代计算 `serde_json::Value` 的最大容器嵌套深度，避免深层 JSON 触发递归栈溢出。
pub(crate) fn json_value_depth(root: &serde_json::Value) -> usize {
    let mut max_depth = 0usize;
    let mut stack = vec![(root, 0usize)];

    while let Some((value, depth)) = stack.pop() {
        match value {
            serde_json::Value::Array(items) => {
                let next = depth + 1;
                max_depth = max_depth.max(next);

                for item in items {
                    stack.push((item, next));
                }
            }

            serde_json::Value::Object(map) => {
                let next = depth + 1;
                max_depth = max_depth.max(next);

                for val in map.values() {
                    stack.push((val, next));
                }
            }

            _ => {}
        }
    }

    max_depth
}

/// 持久化文件解码失败的结构化脱敏原因，绝不包含文件内容、键名或路径原文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// 字节流不是合法 UTF-8 文本。
    InvalidUtf8,

    /// JSON 语法错误，仅记录行号与列号。
    CorruptedJson {
        /// 出错行号（1 起始）。
        line: usize,

        /// 出错列号（1 起始）。
        column: usize,
    },

    /// JSON 顶层不是对象。
    InvalidRootType,

    /// 缺失必需的 `schemaVersion` 字段。
    MissingSchemaVersion,

    /// `schemaVersion` 类型非法或版本不受支持。
    UnsupportedSchemaVersion,

    /// 缺失必需的 `values` 字段。
    MissingValues,

    /// `values` 字段不是 JSON 对象。
    InvalidValuesType,

    /// 某条值结构损坏、类型非法或含非有限浮点数。
    CorruptedValue,

    /// `base64Data` 字段内容不是合法 Base64 编码。
    CorruptedBase64,

    /// `migration.json` 缺失或损坏 `completedVersion` 字段。
    InvalidMigrationMarker,
}

impl DecodeError {
    /// 返回可用于 `DiagnosticField::Public` 的安全短原因标识，绝不回显文件内容。
    pub fn safe_reason(&self) -> String {
        match self {
            Self::InvalidUtf8 => "invalid_utf8".to_owned(),
            Self::CorruptedJson { line, column } => format!("corrupted_json@{line}:{column}"),
            Self::InvalidRootType => "invalid_root_type".to_owned(),
            Self::MissingSchemaVersion => "missing_schema_version".to_owned(),
            Self::UnsupportedSchemaVersion => "unsupported_schema_version".to_owned(),
            Self::MissingValues => "missing_values".to_owned(),
            Self::InvalidValuesType => "invalid_values_type".to_owned(),
            Self::CorruptedValue => "corrupted_value".to_owned(),
            Self::CorruptedBase64 => "corrupted_base64".to_owned(),
            Self::InvalidMigrationMarker => "invalid_migration_marker".to_owned(),
        }
    }
}

/// 将 `std::io::Error` 脱敏为仅含错误种类或系统错误码的安全标识，绝不含路径或内容。
pub fn sanitize_io_reason(error: &io::Error) -> String {
    if let Some(code) = error.raw_os_error() {
        format!("io_os_{code}")
    } else {
        format!("io_{:?}", error.kind())
    }
}

/// 就地校验单条磁盘线格式值的有限浮点数与 Base64 合法性，不构造中间 `MemoryValue`。
fn validate_persisted_value(value: &PersistedValue) -> Result<(), DecodeError> {
    match value {
        PersistedValue::Double(v) | PersistedValue::Date(v) => {
            if !v.is_finite() {
                return Err(DecodeError::CorruptedValue);
            }
        }

        PersistedValue::Base64Data(encoded) => {
            base64_decode(encoded).map_err(|_| DecodeError::CorruptedBase64)?;
        }

        PersistedValue::DoubleDictionary(map) => {
            if map.values().any(|v| !v.is_finite()) {
                return Err(DecodeError::CorruptedValue);
            }
        }

        PersistedValue::NestedDoubleDictionary(map) => {
            if map
                .values()
                .flat_map(|inner| inner.values())
                .any(|v| !v.is_finite())
            {
                return Err(DecodeError::CorruptedValue);
            }
        }

        PersistedValue::Bool(_)
        | PersistedValue::Integer(_)
        | PersistedValue::String(_)
        | PersistedValue::StringArray(_)
        | PersistedValue::JsonData(_)
        | PersistedValue::StringPairs(_)
        | PersistedValue::StringDictionary(_)
        | PersistedValue::IntegerDictionary(_)
        | PersistedValue::NestedStringDictionary(_) => {}
    }

    Ok(())
}

/// 就地校验待落盘内存分桶表中的所有浮点数值均为有限浮点数。
pub(crate) fn validate_memory_bucket_values(
    values: &BTreeMap<String, MemoryValue>,
) -> Result<(), DecodeError> {
    for value in values.values() {
        match value {
            MemoryValue::Double(v) | MemoryValue::Date(v) => {
                if !v.is_finite() {
                    return Err(DecodeError::CorruptedValue);
                }
            }

            MemoryValue::DoubleDictionary(map) => {
                if map.values().any(|v| !v.is_finite()) {
                    return Err(DecodeError::CorruptedValue);
                }
            }

            MemoryValue::NestedDoubleDictionary(map) => {
                if map
                    .values()
                    .flat_map(|inner| inner.values())
                    .any(|v| !v.is_finite())
                {
                    return Err(DecodeError::CorruptedValue);
                }
            }

            MemoryValue::Bool(_)
            | MemoryValue::Integer(_)
            | MemoryValue::String(_)
            | MemoryValue::StringArray(_)
            | MemoryValue::Data { .. }
            | MemoryValue::StringPairs(_)
            | MemoryValue::StringDictionary(_)
            | MemoryValue::IntegerDictionary(_)
            | MemoryValue::NestedStringDictionary(_) => {}
        }
    }

    Ok(())
}

/// 将分桶内存映射零拷贝编码为带 `schemaVersion` 的漂亮格式化 JSON 字节。
pub fn encode_bucket_map(values: &BTreeMap<String, MemoryValue>) -> io::Result<Vec<u8>> {
    let doc = BucketDocumentRef {
        schema_version: STORAGE_SCHEMA_VERSION,
        values: BucketMemoryMapRef(values),
    };

    serde_json::to_vec_pretty(&doc).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "failed to serialize bucket document",
        )
    })
}

/// 将内存分桶表转换为磁盘线格式表，供迁移回读校验对比。
pub fn memory_map_to_persisted(
    values: &BTreeMap<String, MemoryValue>,
) -> BTreeMap<String, PersistedValue> {
    values
        .iter()
        .map(|(key, value)| (key.clone(), value.to_persisted()))
        .collect()
}

/// 将线格式分桶表零拷贝编码为漂亮格式化 JSON 字节。
pub fn encode_persisted_bucket(values: &BTreeMap<String, PersistedValue>) -> io::Result<Vec<u8>> {
    let doc = BucketDocumentRef {
        schema_version: STORAGE_SCHEMA_VERSION,
        values,
    };

    serde_json::to_vec_pretty(&doc).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "failed to serialize bucket document",
        )
    })
}

/// 解析分桶文件顶层 JSON 对象、校验 `schemaVersion` 并按所有权取出 `values` 映射。
fn parse_bucket_root_values(
    bytes: &[u8],
) -> Result<serde_json::Map<String, serde_json::Value>, DecodeError> {
    let text = std::str::from_utf8(bytes).map_err(|_| DecodeError::InvalidUtf8)?;

    if !json_nesting_depth_within(bytes, MAX_BUCKET_JSON_DECODE_DEPTH) {
        return Err(DecodeError::CorruptedValue);
    }

    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();

    let root = serde_json::Value::deserialize(&mut deserializer).map_err(|err| {
        DecodeError::CorruptedJson {
            line: err.line(),
            column: err.column(),
        }
    })?;

    deserializer
        .end()
        .map_err(|err| DecodeError::CorruptedJson {
            line: err.line(),
            column: err.column(),
        })?;

    let serde_json::Value::Object(mut obj) = root else {
        return Err(DecodeError::InvalidRootType);
    };

    let Some(version_val) = obj.get("schemaVersion") else {
        return Err(DecodeError::MissingSchemaVersion);
    };

    let Some(version) = version_val.as_u64() else {
        return Err(DecodeError::UnsupportedSchemaVersion);
    };

    if version != u64::from(STORAGE_SCHEMA_VERSION) {
        return Err(DecodeError::UnsupportedSchemaVersion);
    }

    let Some(values_val) = obj.remove("values") else {
        return Err(DecodeError::MissingValues);
    };

    let serde_json::Value::Object(values_obj) = values_val else {
        return Err(DecodeError::InvalidValuesType);
    };

    Ok(values_obj)
}

/// 解码并严格校验单个分桶文件字节，返回线格式键值表（受控深度内兼容历史深层 `jsonData` 分桶）。
pub fn decode_bucket_persisted(
    bytes: &[u8],
) -> Result<BTreeMap<String, PersistedValue>, DecodeError> {
    let values_obj = parse_bucket_root_values(bytes)?;
    let mut parsed = BTreeMap::new();

    for (key, raw_value) in values_obj {
        let value: PersistedValue =
            serde_json::from_value(raw_value).map_err(|_| DecodeError::CorruptedValue)?;

        // 就地校验 Base64 与浮点数合法性，确保损坏字段在解码阶段被统一捕获。
        validate_persisted_value(&value)?;
        parsed.insert(key, value);
    }

    Ok(parsed)
}

/// 单遍按所有权解码并校验单个分桶文件字节为内存键值表。
pub fn decode_bucket_memory(bytes: &[u8]) -> Result<BTreeMap<String, MemoryValue>, DecodeError> {
    let values_obj = parse_bucket_root_values(bytes)?;
    let mut memory = BTreeMap::new();

    for (key, raw_value) in values_obj {
        let persisted: PersistedValue =
            serde_json::from_value(raw_value).map_err(|_| DecodeError::CorruptedValue)?;
        memory.insert(key, MemoryValue::from_persisted(persisted)?);
    }

    Ok(memory)
}

/// 编码迁移完成标记文件 JSON 字节。
pub fn encode_migration_marker() -> io::Result<Vec<u8>> {
    let doc = MigrationMarkerDocument {
        schema_version: STORAGE_SCHEMA_VERSION,
        completed_version: MIGRATION_VERSION,
    };

    serde_json::to_vec_pretty(&doc).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "failed to serialize migration marker",
        )
    })
}

/// 解码并校验迁移完成标记文件，返回 `completedVersion`。
pub fn decode_migration_marker(bytes: &[u8]) -> Result<u32, DecodeError> {
    let text = std::str::from_utf8(bytes).map_err(|_| DecodeError::InvalidUtf8)?;

    let root: serde_json::Value =
        serde_json::from_str(text).map_err(|err| DecodeError::CorruptedJson {
            line: err.line(),
            column: err.column(),
        })?;

    let Some(obj) = root.as_object() else {
        return Err(DecodeError::InvalidRootType);
    };

    let Some(version_val) = obj.get("schemaVersion") else {
        return Err(DecodeError::MissingSchemaVersion);
    };

    let Some(version) = version_val.as_u64() else {
        return Err(DecodeError::UnsupportedSchemaVersion);
    };

    if version != u64::from(STORAGE_SCHEMA_VERSION) {
        return Err(DecodeError::UnsupportedSchemaVersion);
    }

    let Some(completed_val) = obj.get("completedVersion").and_then(|v| v.as_u64()) else {
        return Err(DecodeError::InvalidMigrationMarker);
    };

    u32::try_from(completed_val).map_err(|_| DecodeError::InvalidMigrationMarker)
}

/// 编码迁移前待处理删除屏蔽状态文件 JSON 字节。
pub(crate) fn encode_migration_pending(state: &MigrationPendingState) -> io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(state).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "failed to serialize migration pending state",
        )
    })
}

/// 解码并校验迁移前待处理删除屏蔽状态文件。
pub(crate) fn decode_migration_pending(bytes: &[u8]) -> Result<MigrationPendingState, DecodeError> {
    let text = std::str::from_utf8(bytes).map_err(|_| DecodeError::InvalidUtf8)?;

    let root: serde_json::Value =
        serde_json::from_str(text).map_err(|err| DecodeError::CorruptedJson {
            line: err.line(),
            column: err.column(),
        })?;

    let Some(obj) = root.as_object() else {
        return Err(DecodeError::InvalidRootType);
    };

    let Some(version_val) = obj.get("schemaVersion") else {
        return Err(DecodeError::MissingSchemaVersion);
    };

    let Some(version) = version_val.as_u64() else {
        return Err(DecodeError::UnsupportedSchemaVersion);
    };

    if version != u64::from(STORAGE_SCHEMA_VERSION) {
        return Err(DecodeError::UnsupportedSchemaVersion);
    }

    serde_json::from_value::<MigrationPendingState>(root).map_err(|_| DecodeError::CorruptedValue)
}

/// 进程内按规范目录锁键索引的弱引用互斥锁表，配合 OS 文件锁串行化同进程与跨进程写入。
fn process_dir_locks() -> &'static Mutex<HashMap<String, Weak<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Weak<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 生成进程内目录锁表的规范键；Windows 下统一大小写、斜杠与逐字长路径前缀，避免等价路径落入不同互斥锁。
fn storage_dir_lock_key(support_dir: &Path) -> String {
    let canonical = fs::canonicalize(support_dir).unwrap_or_else(|_| support_dir.to_path_buf());
    let raw = canonical.to_string_lossy();

    #[cfg(windows)]
    {
        crate::engine::wire::windows_path_equivalence_key(&raw)
    }

    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

/// 在单目录进程内互斥锁与 OS 排他文件锁保护下执行存储写入或迁移临界区。
pub(crate) fn with_storage_dir_lock<T>(
    support_dir: &Path,
    action: impl FnOnce() -> T,
) -> io::Result<T> {
    create_missing_parent_dirs(support_dir)?;

    let dir_key = storage_dir_lock_key(support_dir);

    let dir_mutex = {
        let mut table = process_dir_locks()
            .lock()
            .expect("storage dir lock table poisoned");

        if let Some(existing) = table.get(&dir_key).and_then(Weak::upgrade) {
            existing
        } else {
            table.retain(|_, weak| weak.strong_count() > 0);
            let created = Arc::new(Mutex::new(()));
            table.insert(dir_key, Arc::downgrade(&created));
            created
        }
    };

    let _process_guard = dir_mutex.lock().expect("storage dir process lock poisoned");

    let lock_path = support_dir.join(STORAGE_LOCK_FILE_NAME);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let lock_file = options.open(&lock_path)?;
    lock_file.lock()?;

    // 析构守卫确保先释放 OS 文件锁，再释放进程内互斥锁，即使临界区 panic 也不遗漏。
    struct FileUnlockGuard(File);

    impl Drop for FileUnlockGuard {
        fn drop(&mut self) {
            let _ = self.0.unlock();
        }
    }

    let _file_guard = FileUnlockGuard(lock_file);
    Ok(action())
}

/// 临时文件析构清理守卫：落盘或替换中途失败时尽量删除隐藏临时文件。
struct TempFileGuard {
    /// 临时文件绝对路径。
    path: PathBuf,

    /// 是否仍需在析构时删除临时文件。
    active: bool,
}

impl TempFileGuard {
    /// 返回受守卫保护的临时文件路径。
    fn path(&self) -> &Path {
        &self.path
    }

    /// 原子替换成功后解除删除动作。
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 在目标路径同目录写入隐藏唯一临时文件、`sync_all` 并显式关闭句柄后原子替换目标文件。
pub fn atomic_write_storage_file(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = target
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no parent dir"))?;

    create_missing_parent_dirs(parent)?;

    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("storage.json");

    let (mut temp_file, mut guard) = create_temp_file_in(parent, file_name)?;

    temp_file.write_all(bytes)?;
    temp_file.sync_all()?;

    // 在调用重命名替换前显式关闭句柄，并在 Windows 上对瞬时共享或锁占用执行有界短退避重试。
    drop(temp_file);

    rename_replacing_with_windows_retry(guard.path(), target)?;
    guard.disarm();
    Ok(())
}

/// Unix 下仅对新创建的目录层级设置 `0o700` 权限，绝不改写 `/tmp` 等既有父目录权限。
#[cfg(unix)]
fn create_missing_parent_dirs(parent: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mut missing = Vec::new();
    let mut cursor = Some(parent);

    while let Some(dir) = cursor {
        if dir.as_os_str().is_empty() {
            break;
        }

        match fs::symlink_metadata(dir) {
            Ok(_) => break,

            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                missing.push(dir.to_path_buf());
                cursor = dir.parent();
            }

            Err(err) => return Err(err),
        }
    }

    for dir in missing.into_iter().rev() {
        match fs::create_dir(&dir) {
            Ok(()) => {
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
            }

            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,

            Err(err) => return Err(err),
        }
    }

    Ok(())
}

/// 非 Unix 平台递归创建缺失父目录并沿用系统默认 ACL。
#[cfg(not(unix))]
fn create_missing_parent_dirs(parent: &Path) -> io::Result<()> {
    fs::create_dir_all(parent)
}

/// 在目标同目录中以 `create_new(true)` 创建隐藏唯一临时文件（Unix 权限 `0o600`）。
fn create_temp_file_in(parent: &Path, file_name: &str) -> io::Result<(fs::File, TempFileGuard)> {
    for _ in 0..MAX_TEMP_FILE_ATTEMPTS {
        let suffix = random_hex_16()?;
        let candidate = parent.join(format!(".{file_name}.{suffix}.tmp"));

        let mut options = OpenOptions::new();
        options.write(true).create_new(true);

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }

        match options.open(&candidate) {
            Ok(file) => {
                let guard = TempFileGuard {
                    path: candidate,
                    active: true,
                };

                return Ok((file, guard));
            }

            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,

            Err(err) => return Err(err),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate unique temporary file",
    ))
}

/// 生成 16 位小写十六进制随机后缀。
fn random_hex_16() -> io::Result<String> {
    let bytes = random_bytes(8).map_err(|_| io::Error::other("random source unavailable"))?;
    let mut hex = String::with_capacity(bytes.len() * 2);

    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }

    Ok(hex)
}
