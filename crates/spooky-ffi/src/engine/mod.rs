//! 无头核心引擎容器、跨平台端口回调接口、事件总线与各子引擎的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use spooky_core::engine::bookmarks::{WorktreeFinishCallback, WorktreeReader};
use spooky_core::engine::hosting_accounts::{ClockFn, OAuthRenewer};
use spooky_core::engine::ports::{
    CoreEngineEvent, EngineEventSink, PersistenceDisposition, PersistencePort, SecretStoreError,
    SecretStorePort, StorageCollectionError,
};
use spooky_core::engine::themes::CopyNameFormatter;
use spooky_core::engine::wire::{EngineRepositoryLocation, LocalPathEquivalence};
use spooky_core::engine::{CoreEngine, CoreEngineOptions};
use spooky_core::references::worktrees::Worktree;
use spooky_core::runtime::CancelToken;
use tokio::sync::oneshot;

use crate::git::FfiGitRuntime;
use crate::hosting::FfiHostingRuntime;
use crate::navigation::FfiLocationKind;
use crate::references::FfiWorktree;
use crate::ssh::FfiSshRuntime;

pub mod activity;
pub mod auto_fetch;
pub mod branches_review;
pub mod extension_state_models;
pub mod extension_states;
pub mod file_persistence;
pub mod file_views_state_models;
pub mod file_views_states;
pub mod history_state_engine;
pub mod history_state_models;
pub mod history_states;
pub mod hosting_credentials;
pub mod mount_state;
pub mod operation;
pub mod profiles_themes_toolbar;
pub mod pull_requests_engine;
pub mod pull_requests_models;
pub mod repository_handle;
pub mod session;
pub mod settings_bookmarks;
pub mod staging_diff;
pub mod storage_aliases;
pub mod undo;
pub mod write_queue;

pub use activity::*;
pub use auto_fetch::*;
pub use branches_review::*;
pub use extension_state_models::*;
pub use extension_states::*;
pub use file_persistence::*;
pub use file_views_state_models::*;
pub use file_views_states::*;
pub use history_state_engine::*;
pub use history_state_models::*;
pub use history_states::*;
pub use hosting_credentials::*;
pub use mount_state::*;
pub use operation::*;
pub use profiles_themes_toolbar::*;
pub use pull_requests_engine::*;
pub use pull_requests_models::*;
pub use repository_handle::*;
pub use session::*;
pub use settings_bookmarks::*;
pub use staging_diff::*;
pub use storage_aliases::*;
pub use undo::*;
pub use write_queue::*;

/// 本机文件系统路径等价规则的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiLocalPathEquivalence {
    /// macOS Unicode 规范等价。
    CanonicalUnicode,

    /// Windows 忽略 ASCII / 大小写。
    CaseInsensitive,

    /// Linux 原始 UTF-8 字节比较。
    Utf8,
}

impl From<LocalPathEquivalence> for FfiLocalPathEquivalence {
    fn from(value: LocalPathEquivalence) -> Self {
        match value {
            LocalPathEquivalence::CanonicalUnicode => Self::CanonicalUnicode,
            LocalPathEquivalence::CaseInsensitive => Self::CaseInsensitive,
            LocalPathEquivalence::Utf8 => Self::Utf8,
        }
    }
}

impl From<FfiLocalPathEquivalence> for LocalPathEquivalence {
    fn from(value: FfiLocalPathEquivalence) -> Self {
        match value {
            FfiLocalPathEquivalence::CanonicalUnicode => Self::CanonicalUnicode,
            FfiLocalPathEquivalence::CaseInsensitive => Self::CaseInsensitive,
            FfiLocalPathEquivalence::Utf8 => Self::Utf8,
        }
    }
}

/// 引擎层仓库位置模型的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiEngineRepositoryLocation {
    /// 本机仓库。
    Local {
        /// 本机绝对路径。
        path: String,
    },

    /// 远端仓库。
    Remote {
        /// SSH 主机别名。
        host: String,

        /// 远端工作区路径。
        path: String,
    },
}

impl From<EngineRepositoryLocation> for FfiEngineRepositoryLocation {
    fn from(value: EngineRepositoryLocation) -> Self {
        match value {
            EngineRepositoryLocation::Local { path } => Self::Local { path },
            EngineRepositoryLocation::Remote { host, path } => Self::Remote { host, path },
        }
    }
}

impl From<FfiEngineRepositoryLocation> for EngineRepositoryLocation {
    fn from(value: FfiEngineRepositoryLocation) -> Self {
        match value {
            FfiEngineRepositoryLocation::Local { path } => Self::Local { path },
            FfiEngineRepositoryLocation::Remote { host, path } => Self::Remote { host, path },
        }
    }
}

/// 返回仓库位置的显示路径。
#[uniffi::export]
pub fn ffi_engine_location_display_path(location: FfiEngineRepositoryLocation) -> String {
    EngineRepositoryLocation::from(location).display_path()
}

/// 返回仓库位置在标题或列表里的展示名称（远端仓库带主机前缀）。
#[uniffi::export]
pub fn ffi_engine_location_name(location: FfiEngineRepositoryLocation) -> String {
    EngineRepositoryLocation::from(location).name()
}

/// 解析显示路径为引擎仓库位置。
#[uniffi::export]
pub fn ffi_engine_location_parse_display_path(
    display_path: String,
    kind: Option<FfiLocationKind>,
    legacy_posix: bool,
) -> Option<FfiEngineRepositoryLocation> {
    EngineRepositoryLocation::parse_display_path(&display_path, kind.map(Into::into), legacy_posix)
        .map(Into::into)
}

/// 集合类业务写操作最终持久化处置结果的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPersistenceDisposition {
    /// 变更已成功持久化落盘（或写入内存端口）。
    Persisted,

    /// 因目录锁或磁盘暂时不可用，变更已按结构化操作入队等待后续重放。
    QueuedPending,

    /// 目标状态无需改动。
    Unchanged,
}

impl From<PersistenceDisposition> for FfiPersistenceDisposition {
    fn from(value: PersistenceDisposition) -> Self {
        match value {
            PersistenceDisposition::Persisted => Self::Persisted,
            PersistenceDisposition::QueuedPending => Self::QueuedPending,
            PersistenceDisposition::Unchanged => Self::Unchanged,
        }
    }
}

/// 通用集合类持久化写入失败原因的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Error)]
pub enum FfiStorageCollectionError {
    /// 磁盘分桶或业务 JSON 载荷损坏 / 类型不兼容，已保护原文件且未修改内存状态。
    CorruptedData,

    /// 重放或提交时检测到不可自动合并的并发冲突。
    Conflict,

    /// 持久化写入或序列化失败。
    WriteFailed,
}

impl fmt::Display for FfiStorageCollectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        StorageCollectionError::from(*self).fmt(formatter)
    }
}

impl std::error::Error for FfiStorageCollectionError {}

impl From<StorageCollectionError> for FfiStorageCollectionError {
    fn from(error: StorageCollectionError) -> Self {
        match error {
            StorageCollectionError::CorruptedData => Self::CorruptedData,
            StorageCollectionError::Conflict => Self::Conflict,
            StorageCollectionError::WriteFailed => Self::WriteFailed,
        }
    }
}

impl From<FfiStorageCollectionError> for StorageCollectionError {
    fn from(error: FfiStorageCollectionError) -> Self {
        match error {
            FfiStorageCollectionError::CorruptedData => Self::CorruptedData,
            FfiStorageCollectionError::Conflict => Self::Conflict,
            FfiStorageCollectionError::WriteFailed => Self::WriteFailed,
        }
    }
}

/// 凭据存储操作失败原因的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Error)]
pub enum FfiSecretStoreError {
    /// 服务名或账户名包含控制字符，或条目超出系统凭据工具上限。
    UnsupportedItem,

    /// 系统凭据工具以非零退出码结束。
    Exit {
        /// 进程退出码。
        code: i32,
    },
}

impl fmt::Display for FfiSecretStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        SecretStoreError::from(self.clone()).fmt(formatter)
    }
}

impl std::error::Error for FfiSecretStoreError {}

impl From<SecretStoreError> for FfiSecretStoreError {
    fn from(error: SecretStoreError) -> Self {
        match error {
            SecretStoreError::UnsupportedItem => Self::UnsupportedItem,
            SecretStoreError::Exit(code) => Self::Exit { code },
        }
    }
}

impl From<FfiSecretStoreError> for SecretStoreError {
    fn from(error: FfiSecretStoreError) -> Self {
        match error {
            FfiSecretStoreError::UnsupportedItem => Self::UnsupportedItem,
            FfiSecretStoreError::Exit { code } => Self::Exit(code),
        }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for FfiSecretStoreError {
    fn from(_error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Exit { code: -1 }
    }
}

/// 宿主持久化端口的 UniFFI 回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiPersistencePort: Send + Sync {
    /// 应用数据根目录。
    fn application_support_directory(&self) -> String;

    /// 缓存根目录。
    fn caches_directory(&self) -> String;

    /// 读取布尔值。
    fn get_bool(&self, key: String) -> Option<bool>;

    /// 读取整数值。
    fn get_integer(&self, key: String) -> Option<i64>;

    /// 读取浮点数值。
    fn get_double(&self, key: String) -> Option<f64>;

    /// 读取字符串值。
    fn get_string(&self, key: String) -> Option<String>;

    /// 读取字符串数组。
    fn get_string_array(&self, key: String) -> Option<Vec<String>>;

    /// 读取原始二进制数据。
    fn get_data(&self, key: String) -> Option<Vec<u8>>;

    /// 读取日期值（Unix 秒）。
    fn get_date(&self, key: String) -> Option<f64>;

    /// 读取字符串对数组。
    fn get_string_pairs(&self, key: String) -> Option<Vec<Vec<String>>>;

    /// 读取字符串字典。
    fn get_string_dictionary(&self, key: String) -> Option<HashMap<String, String>>;

    /// 读取字符串到整数的字典。
    fn get_integer_dictionary(&self, key: String) -> Option<HashMap<String, i64>>;

    /// 读取字符串到浮点数的字典。
    fn get_double_dictionary(&self, key: String) -> Option<HashMap<String, f64>>;

    /// 读取嵌套数值字典。
    fn get_nested_double_dictionary(
        &self,
        key: String,
    ) -> Option<HashMap<String, HashMap<String, f64>>>;

    /// 读取嵌套字符串字典。
    fn get_nested_string_dictionary(
        &self,
        key: String,
    ) -> Option<HashMap<String, HashMap<String, String>>>;

    /// 写入布尔值。
    fn set_bool(&self, key: String, value: bool);

    /// 写入整数值。
    fn set_integer(&self, key: String, value: i64);

    /// 写入浮点数值。
    fn set_double(&self, key: String, value: f64);

    /// 写入字符串值。
    fn set_string(&self, key: String, value: String);

    /// 写入字符串数组。
    fn set_string_array(&self, key: String, value: Vec<String>);

    /// 写入原始二进制数据。
    fn set_data(&self, key: String, value: Vec<u8>);

    /// 写入日期值（Unix 秒）。
    fn set_date(&self, key: String, value: f64);

    /// 写入字符串对数组。
    fn set_string_pairs(&self, key: String, value: Vec<Vec<String>>);

    /// 写入字符串字典。
    fn set_string_dictionary(&self, key: String, value: HashMap<String, String>);

    /// 写入字符串到整数的字典。
    fn set_integer_dictionary(&self, key: String, value: HashMap<String, i64>);

    /// 写入字符串到浮点数的字典。
    fn set_double_dictionary(&self, key: String, value: HashMap<String, f64>);

    /// 写入嵌套数值字典。
    fn set_nested_double_dictionary(
        &self,
        key: String,
        value: HashMap<String, HashMap<String, f64>>,
    );

    /// 写入嵌套字符串字典。
    fn set_nested_string_dictionary(
        &self,
        key: String,
        value: HashMap<String, HashMap<String, String>>,
    );

    /// 移除指定键。
    fn remove_object(&self, key: String);
}

/// 将 `FfiPersistencePort` 回调适配为 `PersistencePort`。
pub(crate) struct FfiPersistenceAdapter {
    /// 宿主提供的持久化端口实现。
    inner: Box<dyn FfiPersistencePort>,
}

impl FfiPersistenceAdapter {
    /// 构造适配器。
    pub(crate) fn new(inner: Box<dyn FfiPersistencePort>) -> Self {
        Self { inner }
    }
}

impl PersistencePort for FfiPersistenceAdapter {
    fn application_support_directory(&self) -> PathBuf {
        PathBuf::from(self.inner.application_support_directory())
    }

    fn caches_directory(&self) -> PathBuf {
        PathBuf::from(self.inner.caches_directory())
    }

    fn bool(&self, key: &str) -> Option<bool> {
        self.inner.get_bool(key.to_owned())
    }

    fn integer(&self, key: &str) -> Option<i64> {
        self.inner.get_integer(key.to_owned())
    }

    fn double(&self, key: &str) -> Option<f64> {
        self.inner.get_double(key.to_owned())
    }

    fn string(&self, key: &str) -> Option<String> {
        self.inner.get_string(key.to_owned())
    }

    fn string_array(&self, key: &str) -> Option<Vec<String>> {
        self.inner.get_string_array(key.to_owned())
    }

    fn data(&self, key: &str) -> Option<Vec<u8>> {
        self.inner.get_data(key.to_owned())
    }

    fn date(&self, key: &str) -> Option<f64> {
        self.inner.get_date(key.to_owned())
    }

    fn string_pairs(&self, key: &str) -> Option<Vec<Vec<String>>> {
        self.inner.get_string_pairs(key.to_owned())
    }

    fn string_dictionary(&self, key: &str) -> Option<HashMap<String, String>> {
        self.inner.get_string_dictionary(key.to_owned())
    }

    fn integer_dictionary(&self, key: &str) -> Option<HashMap<String, i64>> {
        self.inner.get_integer_dictionary(key.to_owned())
    }

    fn double_dictionary(&self, key: &str) -> Option<HashMap<String, f64>> {
        self.inner.get_double_dictionary(key.to_owned())
    }

    fn nested_double_dictionary(&self, key: &str) -> Option<HashMap<String, HashMap<String, f64>>> {
        self.inner.get_nested_double_dictionary(key.to_owned())
    }

    fn nested_string_dictionary(
        &self,
        key: &str,
    ) -> Option<HashMap<String, HashMap<String, String>>> {
        self.inner.get_nested_string_dictionary(key.to_owned())
    }

    fn set_bool(&self, key: &str, value: bool) {
        self.inner.set_bool(key.to_owned(), value);
    }

    fn set_integer(&self, key: &str, value: i64) {
        self.inner.set_integer(key.to_owned(), value);
    }

    fn set_double(&self, key: &str, value: f64) {
        self.inner.set_double(key.to_owned(), value);
    }

    fn set_string(&self, key: &str, value: String) {
        self.inner.set_string(key.to_owned(), value);
    }

    fn set_string_array(&self, key: &str, value: Vec<String>) {
        self.inner.set_string_array(key.to_owned(), value);
    }

    fn set_data(&self, key: &str, value: Vec<u8>) {
        self.inner.set_data(key.to_owned(), value);
    }

    fn set_date(&self, key: &str, value: f64) {
        self.inner.set_date(key.to_owned(), value);
    }

    fn set_string_pairs(&self, key: &str, value: Vec<Vec<String>>) {
        self.inner.set_string_pairs(key.to_owned(), value);
    }

    fn set_string_dictionary(&self, key: &str, value: HashMap<String, String>) {
        self.inner.set_string_dictionary(key.to_owned(), value);
    }

    fn set_integer_dictionary(&self, key: &str, value: HashMap<String, i64>) {
        self.inner.set_integer_dictionary(key.to_owned(), value);
    }

    fn set_double_dictionary(&self, key: &str, value: HashMap<String, f64>) {
        self.inner.set_double_dictionary(key.to_owned(), value);
    }

    fn set_nested_double_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, f64>>,
    ) {
        self.inner
            .set_nested_double_dictionary(key.to_owned(), value);
    }

    fn set_nested_string_dictionary(
        &self,
        key: &str,
        value: HashMap<String, HashMap<String, String>>,
    ) {
        self.inner
            .set_nested_string_dictionary(key.to_owned(), value);
    }

    fn remove_object(&self, key: &str) {
        self.inner.remove_object(key.to_owned());
    }
}

/// 宿主安全凭据存储端口的 UniFFI 回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiSecretStorePort: Send + Sync {
    /// 读取指定服务与账户的凭据内容。
    fn password(&self, service: String, account: String) -> Option<String>;

    /// 读取指定服务与账户的凭据内容，严格区分凭据确认不存在 `Ok(None)` 与底层读取失败 `Err(FfiSecretStoreError)`。
    fn read_password(
        &self,
        service: String,
        account: String,
    ) -> Result<Option<String>, FfiSecretStoreError>;

    /// 存入或替换凭据内容。
    fn set_password(
        &self,
        password: String,
        service: String,
        account: String,
    ) -> Result<(), FfiSecretStoreError>;

    /// 仅当目标条目尚不存在时写入凭据，返回是否实际写入；目标已存在时绝不覆盖并返回 `Ok(false)`。
    fn set_password_if_absent(
        &self,
        password: String,
        service: String,
        account: String,
    ) -> Result<bool, FfiSecretStoreError>;

    /// 删除凭据条目。
    fn remove_password(&self, service: String, account: String);

    /// 删除凭据条目；条目不存在或删除成功返回 `Ok(())`，底层删除失败返回错误。
    fn try_remove_password(
        &self,
        service: String,
        account: String,
    ) -> Result<(), FfiSecretStoreError>;

    /// 仅当目标条目当前值等于 `expected_password` 时删除，返回是否实际删除。
    fn remove_password_if_matching(
        &self,
        expected_password: String,
        service: String,
        account: String,
    ) -> Result<bool, FfiSecretStoreError>;

    /// 列举指定服务名下的全部账户名列表；底层查询失败时返回错误。
    fn list_accounts(&self, service: String) -> Result<Vec<String>, FfiSecretStoreError>;

    /// 将一个服务名下的全部条目迁移到新服务名下。
    fn move_items(&self, source_service: String, destination_service: String);

    /// 使指定服务与账户在进程内的缓存失效。
    fn invalidate_cached_password(&self, service: String, account: String);
}

/// 将 `FfiSecretStorePort` 回调适配为 `SecretStorePort`。
pub(crate) struct FfiSecretStoreAdapter {
    /// 宿主提供的凭据存储实现。
    inner: Box<dyn FfiSecretStorePort>,
}

impl FfiSecretStoreAdapter {
    /// 构造适配器。
    pub(crate) fn new(inner: Box<dyn FfiSecretStorePort>) -> Self {
        Self { inner }
    }
}

impl SecretStorePort for FfiSecretStoreAdapter {
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.inner.password(service.to_owned(), account.to_owned())
    }

    fn read_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        self.inner
            .read_password(service.to_owned(), account.to_owned())
            .map_err(Into::into)
    }

    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        self.inner
            .set_password(password.to_owned(), service.to_owned(), account.to_owned())
            .map_err(Into::into)
    }

    fn set_password_if_absent(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        self.inner
            .set_password_if_absent(password.to_owned(), service.to_owned(), account.to_owned())
            .map_err(Into::into)
    }

    fn remove_password(&self, service: &str, account: &str) {
        self.inner
            .remove_password(service.to_owned(), account.to_owned());
    }

    fn try_remove_password(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        self.inner
            .try_remove_password(service.to_owned(), account.to_owned())
            .map_err(Into::into)
    }

    fn remove_password_if_matching(
        &self,
        expected_password: &str,
        service: &str,
        account: &str,
    ) -> Result<bool, SecretStoreError> {
        self.inner
            .remove_password_if_matching(
                expected_password.to_owned(),
                service.to_owned(),
                account.to_owned(),
            )
            .map_err(Into::into)
    }

    fn list_accounts(&self, service: &str) -> Result<Vec<String>, SecretStoreError> {
        self.inner
            .list_accounts(service.to_owned())
            .map_err(Into::into)
    }

    fn move_items(&self, source_service: &str, destination_service: &str) {
        self.inner
            .move_items(source_service.to_owned(), destination_service.to_owned());
    }

    fn invalidate_cached_password(&self, service: &str, account: &str) {
        self.inner
            .invalidate_cached_password(service.to_owned(), account.to_owned());
    }
}

/// 核心引擎广播事件类型的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiEngineEvent {
    /// 核心运行配置快照已变更。
    SettingsChanged {
        /// 更新后的配置快照。
        settings: FfiEngineSettings,
    },

    /// 仓库书签树、最近清空时间或失效标记已更新。
    BookmarksUpdated {
        /// 顶层书签项数量。
        count: u64,

        /// 当前失效仓库数量。
        missing_count: u64,
    },

    /// 仓库列表中的指定仓库工作树读取已结束。
    WorktreesUpdated {
        /// 触发工作树读取的仓库位置。
        location: FfiEngineRepositoryLocation,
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
    CredentialScopesChanged {
        /// 最新 HTTPS 凭据作用域列表。
        scopes: Vec<String>,
    },

    /// 活动记录列表已变更。
    ActivitiesChanged,
}

impl From<CoreEngineEvent> for FfiEngineEvent {
    fn from(event: CoreEngineEvent) -> Self {
        match event {
            CoreEngineEvent::SettingsChanged(settings) => Self::SettingsChanged {
                settings: settings.into(),
            },
            CoreEngineEvent::BookmarksUpdated {
                count,
                missing_count,
            } => Self::BookmarksUpdated {
                count: count as u64,
                missing_count: missing_count as u64,
            },
            CoreEngineEvent::WorktreesUpdated { location } => Self::WorktreesUpdated {
                location: location.into(),
            },
            CoreEngineEvent::WorktreeExpansionChanged => Self::WorktreeExpansionChanged,
            CoreEngineEvent::UserProfilesChanged => Self::UserProfilesChanged,
            CoreEngineEvent::ThemesChanged => Self::ThemesChanged,
            CoreEngineEvent::ToolbarButtonsChanged => Self::ToolbarButtonsChanged,
            CoreEngineEvent::HostingAccountsChanged => Self::HostingAccountsChanged,
            CoreEngineEvent::CredentialScopesChanged(scopes) => {
                Self::CredentialScopesChanged { scopes }
            }
            CoreEngineEvent::ActivitiesChanged => Self::ActivitiesChanged,
        }
    }
}

/// 宿主引擎事件接收端回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiEngineEventSink: Send + Sync {
    /// 接收一条引擎领域事件。
    fn on_event(&self, event: FfiEngineEvent);
}

/// 将 `FfiEngineEventSink` 回调适配为 `EngineEventSink`。
pub(crate) struct FfiEngineEventSinkAdapter {
    /// 宿主提供的事件接收端。
    inner: Box<dyn FfiEngineEventSink>,
}

impl FfiEngineEventSinkAdapter {
    /// 构造事件接收端适配器。
    pub(crate) fn new(inner: Box<dyn FfiEngineEventSink>) -> Self {
        Self { inner }
    }
}

impl EngineEventSink for FfiEngineEventSinkAdapter {
    fn on_event(&self, event: CoreEngineEvent) {
        self.inner.on_event(event.into());
    }
}

/// 异步工作树读取一次性应答发送端类型别名。
type WorktreeReplySender = Mutex<Option<oneshot::Sender<Result<Vec<Worktree>, String>>>>;

/// 异步工作树读取回调的幂等响应器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiWorktreeReadResponder {
    /// 一次性应答发送端。
    sender: WorktreeReplySender,
}

#[uniffi::export]
impl FfiWorktreeReadResponder {
    /// 回传读取到的工作树列表。
    pub fn succeed(&self, worktrees: Vec<FfiWorktree>) {
        if let Some(tx) = take_sender(&self.sender) {
            let items = worktrees.into_iter().map(Into::into).collect();
            let _ = tx.send(Ok(items));
        }
    }

    /// 回传读取错误说明。
    pub fn fail(&self, message: String) {
        if let Some(tx) = take_sender(&self.sender) {
            let _ = tx.send(Err(message));
        }
    }
}

/// 宿主工作树异步读取回调接口，支持显式取消。
#[uniffi::export(callback_interface)]
pub trait FfiWorktreeReader: Send + Sync {
    /// 启动指定仓库的工作树读取；完成后调用 `responder.succeed` 或 `responder.fail`。
    fn list_worktrees(
        &self,
        request_id: u64,
        location: FfiEngineRepositoryLocation,
        allows_interaction: bool,
        responder: Arc<FfiWorktreeReadResponder>,
    );

    /// 取消对应请求编号的工作树读取任务。
    fn cancel(&self, request_id: u64);
}

/// 将 `FfiWorktreeReader` 回调适配为 `WorktreeReader`。
pub(crate) struct FfiWorktreeReaderAdapter {
    /// 宿主提供的工作树读取器。
    inner: Arc<Box<dyn FfiWorktreeReader>>,

    /// 递增分配的请求编号序列。
    next_request_id: std::sync::atomic::AtomicU64,
}

impl FfiWorktreeReaderAdapter {
    /// 构造适配器。
    pub(crate) fn new(inner: Box<dyn FfiWorktreeReader>) -> Self {
        Self {
            inner: Arc::new(inner),
            next_request_id: std::sync::atomic::AtomicU64::new(1),
        }
    }
}

/// 异步等待提前退出或取消时触发一次宿主工作树取消回调的守卫。
struct WorktreeDropCancelGuard {
    /// 宿主工作树读取器引用。
    inner: Arc<Box<dyn FfiWorktreeReader>>,

    /// 目标请求编号。
    request_id: u64,

    /// 是否仍需在析构时触发取消。
    armed: bool,
}

impl WorktreeDropCancelGuard {
    /// 正常拿到结果后解除取消回调。
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WorktreeDropCancelGuard {
    fn drop(&mut self) {
        if self.armed {
            self.inner.cancel(self.request_id);
        }
    }
}

impl WorktreeReader for FfiWorktreeReaderAdapter {
    fn list_worktrees(
        &self,
        location: EngineRepositoryLocation,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Worktree>, String>> + Send>> {
        let request_id = self
            .next_request_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let inner = Arc::clone(&self.inner);

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }

            let (tx, rx) = oneshot::channel();
            let responder = Arc::new(FfiWorktreeReadResponder {
                sender: Mutex::new(Some(tx)),
            });

            inner.list_worktrees(request_id, location.into(), allows_interaction, responder);

            let mut guard = WorktreeDropCancelGuard {
                inner,
                request_id,
                armed: true,
            };

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err("cancelled".to_owned()),

                res = rx => {
                    guard.disarm();

                    match res {
                        Ok(result) => result,
                        Err(_) => Err("worktree reader responder dropped".to_owned()),
                    }
                }
            }
        })
    }
}

/// 工作树读取结束（成功、失败或取消）监听回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiWorktreeFinishListener: Send + Sync {
    /// 在指定仓库一次工作树读取结束时触发通知。
    fn on_finish(&self, location: FfiEngineRepositoryLocation);
}

/// 将 `FfiWorktreeFinishListener` 适配为 `WorktreeFinishCallback`。
pub(crate) fn adapt_worktree_finish(
    listener: Box<dyn FfiWorktreeFinishListener>,
) -> WorktreeFinishCallback {
    Arc::new(move |location| {
        listener.on_finish(location.into());
    })
}

/// 主题副本本地化命名格式化回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiCopyNameFormatter: Send + Sync {
    /// 返回源名称对应的本地化副本名称。
    fn format_copy_name(&self, name: String) -> String;
}

/// 将 `FfiCopyNameFormatter` 适配为 `CopyNameFormatter`。
pub(crate) fn adapt_copy_name_formatter(
    formatter: Box<dyn FfiCopyNameFormatter>,
) -> CopyNameFormatter {
    Arc::new(move |name| formatter.format_copy_name(name.to_owned()))
}

/// 构建 `FfiCoreEngine` 时的纯值可选配置参数。
#[derive(Debug, Clone, Default, PartialEq, uniffi::Record)]
pub struct FfiCoreEngineOptions {
    /// 宿主提供的额外主题预设列表。
    pub additional_theme_presets: Vec<FfiTextTheme>,

    /// 显式覆盖主题目录路径。
    pub themes_directory: Option<String>,

    /// 显式覆盖 Remote 活动归档目录路径。
    pub activity_directory: Option<String>,

    /// 显式覆盖读取基准归档目录路径。
    pub baselines_directory: Option<String>,

    /// GitHub OAuth App Client ID。
    pub github_client_id: Option<String>,
}

/// 无头核心应用根容器的 UniFFI 对象，集中持有全部子引擎句柄与事件总线。
#[derive(uniffi::Object)]
pub struct FfiCoreEngine {
    /// 底层核心应用容器。
    inner: Arc<CoreEngine>,
}

#[uniffi::export]
impl FfiCoreEngine {
    /// 使用纯内存端口构造默认配置的核心引擎容器。
    #[uniffi::constructor]
    pub fn in_memory() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(CoreEngine::in_memory()),
        })
    }

    /// 使用宿主端口与自定义选项构造核心引擎容器。
    #[allow(clippy::too_many_arguments)]
    #[uniffi::constructor]
    pub fn new(
        persistence: Box<dyn FfiPersistencePort>,
        secrets: Box<dyn FfiSecretStorePort>,
        worktree_reader: Box<dyn FfiWorktreeReader>,
        options: FfiCoreEngineOptions,
        copy_name_formatter: Option<Box<dyn FfiCopyNameFormatter>>,
        worktree_on_finish: Option<Box<dyn FfiWorktreeFinishListener>>,
        hosting_runtime: Option<Arc<FfiHostingRuntime>>,
        oauth_renewer: Option<Box<dyn FfiOAuthRenewer>>,
        clock: Option<Box<dyn FfiEngineClock>>,
    ) -> Arc<Self> {
        let core_persistence: Arc<dyn PersistencePort> =
            Arc::new(FfiPersistenceAdapter::new(persistence));

        Self::build_with_persistence(
            core_persistence,
            secrets,
            worktree_reader,
            options,
            copy_name_formatter,
            worktree_on_finish,
            hosting_runtime,
            oauth_renewer,
            clock,
        )
    }

    /// 使用 Rust 原生 `FfiFilePersistence` 构造核心引擎容器，消除运行期跨 FFI 回调开销。
    #[allow(clippy::too_many_arguments)]
    #[uniffi::constructor]
    pub fn new_with_file_persistence(
        persistence: Arc<FfiFilePersistence>,
        secrets: Box<dyn FfiSecretStorePort>,
        worktree_reader: Box<dyn FfiWorktreeReader>,
        options: FfiCoreEngineOptions,
        copy_name_formatter: Option<Box<dyn FfiCopyNameFormatter>>,
        worktree_on_finish: Option<Box<dyn FfiWorktreeFinishListener>>,
        hosting_runtime: Option<Arc<FfiHostingRuntime>>,
        oauth_renewer: Option<Box<dyn FfiOAuthRenewer>>,
        clock: Option<Box<dyn FfiEngineClock>>,
    ) -> Arc<Self> {
        let core_persistence: Arc<dyn PersistencePort> = persistence.inner();

        Self::build_with_persistence(
            core_persistence,
            secrets,
            worktree_reader,
            options,
            copy_name_formatter,
            worktree_on_finish,
            hosting_runtime,
            oauth_renewer,
            clock,
        )
    }

    /// 返回核心运行配置存储句柄。
    pub fn settings(&self) -> Arc<FfiEngineSettingsStore> {
        FfiEngineSettingsStore::from_inner(Arc::clone(&self.inner.settings))
    }

    /// 返回仓库书签引擎句柄。
    pub fn bookmarks(&self) -> Arc<FfiBookmarkEngine> {
        FfiBookmarkEngine::from_inner(Arc::clone(&self.inner.bookmarks))
    }

    /// 返回工作树协调引擎句柄。
    pub fn worktrees(&self) -> Arc<FfiBookmarkWorktreesEngine> {
        FfiBookmarkWorktreesEngine::from_inner(Arc::clone(&self.inner.worktrees))
    }

    /// 返回用户身份档案引擎句柄。
    pub fn profiles(&self) -> Arc<FfiUserProfilesEngine> {
        FfiUserProfilesEngine::from_inner(Arc::clone(&self.inner.profiles))
    }

    /// 返回文本区主题引擎句柄。
    pub fn themes(&self) -> Arc<FfiThemeEngine> {
        FfiThemeEngine::from_inner(Arc::clone(&self.inner.themes))
    }

    /// 返回工具栏自定义按钮引擎句柄。
    pub fn toolbar_buttons(&self) -> Arc<FfiCustomToolbarButtonEngine> {
        FfiCustomToolbarButtonEngine::from_inner(Arc::clone(&self.inner.toolbar_buttons))
    }

    /// 返回活动记录引擎句柄。
    pub fn activities(&self) -> Arc<FfiActivityEngine> {
        FfiActivityEngine::from_inner(Arc::clone(&self.inner.activities))
    }

    /// 返回托管账号引擎句柄。
    pub fn hosting_accounts(&self) -> Arc<FfiHostingAccountsEngine> {
        FfiHostingAccountsEngine::from_inner(Arc::clone(&self.inner.hosting_accounts))
    }

    /// 返回托管账号 Git 凭据助手引擎句柄。
    pub fn credentials(&self) -> Arc<FfiAccountGitCredentialsEngine> {
        FfiAccountGitCredentialsEngine::from_inner(Arc::clone(&self.inner.credentials))
    }

    /// 返回跨窗口共享的仓库写队列引擎句柄。
    pub fn write_queue(&self) -> Arc<FfiWriteQueueEngine> {
        FfiWriteQueueEngine::from_inner(Arc::clone(&self.inner.write_queue))
    }

    /// 获取或创建指定仓库的跨关窗撤销栈引擎句柄。
    pub fn undo_history(
        &self,
        location: FfiEngineRepositoryLocation,
    ) -> Arc<FfiRepositoryUndoEngine> {
        FfiRepositoryUndoEngine::from_inner(self.inner.undo_history(&location.into()))
    }

    /// 创建并登记一个单窗口仓库无头引擎句柄。
    pub fn open_repository_handle(&self) -> Arc<FfiRepositoryEngineHandle> {
        FfiRepositoryEngineHandle::from_inner(self.inner.open_repository_handle())
    }

    /// 订阅全局增量事件，返回用于取消订阅的句柄。
    pub fn subscribe_events(&self, sink: Box<dyn FfiEngineEventSink>) -> u64 {
        let adapter: Arc<dyn EngineEventSink> = Arc::new(FfiEngineEventSinkAdapter { inner: sink });
        self.inner.event_bus.subscribe(adapter)
    }

    /// 注销事件订阅句柄。
    pub fn unsubscribe_events(&self, subscription_id: u64) {
        self.inner.event_bus.unsubscribe(subscription_id);
    }

    /// 绑定底层 `FfiGitRuntime` 与 `FfiSshRuntime`，立即下发并持续同步凭据作用域。
    pub fn bind_credential_runtimes(
        &self,
        git_runtime: Option<Arc<FfiGitRuntime>>,
        ssh_runtime: Option<Arc<FfiSshRuntime>>,
    ) {
        self.inner.bind_credential_runtimes(
            git_runtime.map(|rt| rt.inner()),
            ssh_runtime.map(|rt| rt.inner()),
        );
    }

    /// 主机别名改名后联动迁移书签树、六项字典记录与安全凭据，返回结构化迁移结果。
    pub fn rename_host_alias(
        &self,
        old_alias: String,
        new_alias: String,
    ) -> FfiHostAliasMigrationOutcome {
        self.inner.rename_host_alias(&old_alias, &new_alias).into()
    }

    /// 显式关闭核心引擎：取消进行中的工作树读取并关闭事件总线。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 幂等取走一次性应答通道发送端。
pub(crate) fn take_sender<T>(
    mutex: &Mutex<Option<oneshot::Sender<T>>>,
) -> Option<oneshot::Sender<T>> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

impl FfiCoreEngine {
    /// 共享核心引擎容器装配逻辑，供回调端口与原生文件持久化构造器复用。
    #[allow(clippy::too_many_arguments)]
    fn build_with_persistence(
        core_persistence: Arc<dyn PersistencePort>,
        secrets: Box<dyn FfiSecretStorePort>,
        worktree_reader: Box<dyn FfiWorktreeReader>,
        options: FfiCoreEngineOptions,
        copy_name_formatter: Option<Box<dyn FfiCopyNameFormatter>>,
        worktree_on_finish: Option<Box<dyn FfiWorktreeFinishListener>>,
        hosting_runtime: Option<Arc<FfiHostingRuntime>>,
        oauth_renewer: Option<Box<dyn FfiOAuthRenewer>>,
        clock: Option<Box<dyn FfiEngineClock>>,
    ) -> Arc<Self> {
        let core_secrets: Arc<dyn SecretStorePort> = Arc::new(FfiSecretStoreAdapter::new(secrets));
        let core_reader: Arc<dyn WorktreeReader> =
            Arc::new(FfiWorktreeReaderAdapter::new(worktree_reader));

        let core_options = CoreEngineOptions {
            additional_theme_presets: options
                .additional_theme_presets
                .into_iter()
                .map(Into::into)
                .collect(),
            copy_name_format: copy_name_formatter.map(adapt_copy_name_formatter),
            worktree_on_finish: worktree_on_finish.map(adapt_worktree_finish),
            themes_directory: options.themes_directory.map(PathBuf::from),
            activity_directory: options.activity_directory.map(PathBuf::from),
            baselines_directory: options.baselines_directory.map(PathBuf::from),
            hosting_runtime: hosting_runtime.map(|rt| rt.inner()),
            github_client_id: options.github_client_id,
            oauth_renewer: oauth_renewer.map(|renewer| {
                Arc::new(FfiOAuthRenewerAdapter::new(renewer)) as Arc<dyn OAuthRenewer>
            }),
            clock: clock.map(|clk| Arc::new(move || clk.now_epoch_secs()) as ClockFn),
        };

        Arc::new(Self {
            inner: Arc::new(CoreEngine::with_options(
                core_persistence,
                core_secrets,
                core_reader,
                core_options,
            )),
        })
    }
}
