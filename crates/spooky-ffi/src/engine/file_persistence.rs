//! 跨平台文件持久化存储、目录解析与存量 `UserDefaults` 迁移器的 UniFFI 导出层。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use spooky_core::engine::file_persistence::{
    ClearExecutionOutcome, ClearRetryOutcome, FilePersistence, PersistenceFlushOutcome,
    default_storage_directories,
};
use spooky_core::engine::ports::PersistencePort;

use super::{FfiPersistenceAdapter, FfiPersistencePort};

/// 首次执行设置重置或全量清空时的结构化结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiClearExecutionOutcome {
    /// 目标范围内的全部磁盘分桶、归档与迁移状态均已彻底清理完成。
    Succeeded,

    /// 未改动任何磁盘文件即因目录锁占用或首个受阻项失败，现有存储保持原样。
    FailedNotStarted,

    /// 至少已实际删除或改动过部分磁盘文件，但后续受阻项失败，剩余文件与偏好域尚未清理。
    FailedPartiallyCompleted,
}

/// 范围化重试挂起重置或清空操作后的结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiClearRetryOutcome {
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

/// 冲刷本地挂起持久化写入队列后的结构化结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiPersistenceFlushOutcome {
    /// 全部挂起写入均已成功落盘或队列本就为空。
    Succeeded,

    /// 因目录锁占用或磁盘 I/O 等暂时性故障未能完成落盘，可稍后重试。
    TransientFailure,

    /// 检测到不可自动合并的并发冲突，需核对最新数据后再试。
    Conflicted,
}

/// 返回当前宿主操作系统默认的应用数据根目录路径。
#[uniffi::export]
pub fn ffi_default_application_support_directory() -> String {
    default_storage_directories()
        .application_support
        .to_string_lossy()
        .into_owned()
}

/// 返回当前宿主操作系统默认的缓存根目录路径。
#[uniffi::export]
pub fn ffi_default_caches_directory() -> String {
    default_storage_directories()
        .caches
        .to_string_lossy()
        .into_owned()
}

/// 跨平台结构化文件持久化存储的 UniFFI 对象，供宿主侧与 Rust 核心引擎零回调开销直连。
#[derive(uniffi::Object)]
pub struct FfiFilePersistence {
    /// 底层跨平台文件持久化实现。
    inner: Arc<FilePersistence>,
}

impl FfiFilePersistence {
    /// 取出底层 `FilePersistence` 共享句柄，供 Rust 各引擎直接作为 `PersistencePort` 使用。
    pub(crate) fn inner(&self) -> Arc<FilePersistence> {
        Arc::clone(&self.inner)
    }
}

#[uniffi::export]
impl FfiFilePersistence {
    /// 使用宿主系统的标准应用数据与缓存目录构造文件持久化存储。
    #[uniffi::constructor]
    pub fn system(
        legacy_fallback: Option<Box<dyn FfiPersistencePort>>,
        migrate_immediately: bool,
    ) -> Arc<Self> {
        let legacy = legacy_fallback
            .map(|port| Arc::new(FfiPersistenceAdapter::new(port)) as Arc<dyn PersistencePort>);

        Arc::new(Self {
            inner: FilePersistence::system(legacy, migrate_immediately),
        })
    }

    /// 使用显式指定的应用数据与缓存目录构造文件持久化存储（便于隔离测试或自定义目录）。
    #[uniffi::constructor]
    pub fn with_directories(
        application_support_dir: String,
        caches_dir: String,
        legacy_fallback: Option<Box<dyn FfiPersistencePort>>,
        migrate_immediately: bool,
    ) -> Arc<Self> {
        let legacy = legacy_fallback
            .map(|port| Arc::new(FfiPersistenceAdapter::new(port)) as Arc<dyn PersistencePort>);

        Arc::new(Self {
            inner: FilePersistence::with_legacy_fallback(
                PathBuf::from(application_support_dir),
                PathBuf::from(caches_dir),
                legacy,
                migrate_immediately,
            ),
        })
    }

    /// 应用数据根目录路径。
    pub fn application_support_directory(&self) -> String {
        self.inner
            .application_support_directory()
            .to_string_lossy()
            .into_owned()
    }

    /// 缓存根目录路径。
    pub fn caches_directory(&self) -> String {
        self.inner.caches_directory().to_string_lossy().into_owned()
    }

    /// 读取布尔值。
    pub fn get_bool(&self, key: String) -> Option<bool> {
        self.inner.bool(&key)
    }

    /// 读取整数值。
    pub fn get_integer(&self, key: String) -> Option<i64> {
        self.inner.integer(&key)
    }

    /// 读取浮点数值。
    pub fn get_double(&self, key: String) -> Option<f64> {
        self.inner.double(&key)
    }

    /// 读取字符串值。
    pub fn get_string(&self, key: String) -> Option<String> {
        self.inner.string(&key)
    }

    /// 读取字符串数组。
    pub fn get_string_array(&self, key: String) -> Option<Vec<String>> {
        self.inner.string_array(&key)
    }

    /// 读取原始二进制数据。
    pub fn get_data(&self, key: String) -> Option<Vec<u8>> {
        self.inner.data(&key)
    }

    /// 读取日期值（Unix 秒）。
    pub fn get_date(&self, key: String) -> Option<f64> {
        self.inner.date(&key)
    }

    /// 读取字符串对数组。
    pub fn get_string_pairs(&self, key: String) -> Option<Vec<Vec<String>>> {
        self.inner.string_pairs(&key)
    }

    /// 读取字符串字典。
    pub fn get_string_dictionary(&self, key: String) -> Option<HashMap<String, String>> {
        self.inner.string_dictionary(&key)
    }

    /// 读取字符串到整数的字典。
    pub fn get_integer_dictionary(&self, key: String) -> Option<HashMap<String, i64>> {
        self.inner.integer_dictionary(&key)
    }

    /// 读取字符串到浮点数的字典。
    pub fn get_double_dictionary(&self, key: String) -> Option<HashMap<String, f64>> {
        self.inner.double_dictionary(&key)
    }

    /// 读取嵌套浮点数字典。
    pub fn get_nested_double_dictionary(
        &self,
        key: String,
    ) -> Option<HashMap<String, HashMap<String, f64>>> {
        self.inner.nested_double_dictionary(&key)
    }

    /// 读取嵌套字符串字典。
    pub fn get_nested_string_dictionary(
        &self,
        key: String,
    ) -> Option<HashMap<String, HashMap<String, String>>> {
        self.inner.nested_string_dictionary(&key)
    }

    /// 写入布尔值。
    pub fn set_bool(&self, key: String, value: bool) {
        self.inner.set_bool(&key, value);
    }

    /// 写入整数值。
    pub fn set_integer(&self, key: String, value: i64) {
        self.inner.set_integer(&key, value);
    }

    /// 写入浮点数值。
    pub fn set_double(&self, key: String, value: f64) {
        self.inner.set_double(&key, value);
    }

    /// 写入字符串值。
    pub fn set_string(&self, key: String, value: String) {
        self.inner.set_string(&key, value);
    }

    /// 写入字符串数组。
    pub fn set_string_array(&self, key: String, value: Vec<String>) {
        self.inner.set_string_array(&key, value);
    }

    /// 写入原始二进制数据。
    pub fn set_data(&self, key: String, value: Vec<u8>) {
        self.inner.set_data(&key, value);
    }

    /// 写入日期值（Unix 秒）。
    pub fn set_date(&self, key: String, value: f64) {
        self.inner.set_date(&key, value);
    }

    /// 写入字符串对数组。
    pub fn set_string_pairs(&self, key: String, value: Vec<Vec<String>>) {
        self.inner.set_string_pairs(&key, value);
    }

    /// 写入字符串字典。
    pub fn set_string_dictionary(&self, key: String, value: HashMap<String, String>) {
        self.inner.set_string_dictionary(&key, value);
    }

    /// 写入字符串到整数的字典。
    pub fn set_integer_dictionary(&self, key: String, value: HashMap<String, i64>) {
        self.inner.set_integer_dictionary(&key, value);
    }

    /// 写入字符串到浮点数的字典。
    pub fn set_double_dictionary(&self, key: String, value: HashMap<String, f64>) {
        self.inner.set_double_dictionary(&key, value);
    }

    /// 写入嵌套浮点数字典。
    pub fn set_nested_double_dictionary(
        &self,
        key: String,
        value: HashMap<String, HashMap<String, f64>>,
    ) {
        self.inner.set_nested_double_dictionary(&key, value);
    }

    /// 写入嵌套字符串字典。
    pub fn set_nested_string_dictionary(
        &self,
        key: String,
        value: HashMap<String, HashMap<String, String>>,
    ) {
        self.inner.set_nested_string_dictionary(&key, value);
    }

    /// 移除指定键。
    pub fn remove_object(&self, key: String) {
        self.inner.remove_object(&key);
    }

    /// 返回是否已完成存量数据迁移。
    pub fn is_migrated(&self) -> bool {
        self.inner.is_migrated()
    }

    /// 显式执行幂等存量偏好迁移；成功或已迁移返回 `true`，失败保留旧源只读兜底并返回 `false`。
    pub fn migrate(&self) -> bool {
        self.inner.migrate()
    }

    /// 返回当前是否仍有尚未成功落盘或尚未清理的待补偿操作。
    pub fn has_pending_writes(&self) -> bool {
        self.inner.has_pending_writes()
    }

    /// 返回当前是否仍有可通过重试冲刷落盘的非冲突待写项。
    pub fn has_retryable_pending_writes(&self) -> bool {
        self.inner.has_retryable_pending_writes()
    }

    /// 返回当前是否存在尚未经用户决定重试或取消的挂起重置 / 清空操作。
    pub fn has_pending_clear_decision(&self) -> bool {
        self.inner.has_pending_clear_decision()
    }

    /// 返回指定持久化键当前是否挂起着不可自动合并的冲突操作。
    pub fn has_pending_conflict(&self, key: String) -> bool {
        self.inner.has_pending_conflict(&key)
    }

    /// 返回 `hostingAssociations` 队列中指定 `remote_url` 当前是否挂起着不可自动合并的重放冲突。
    pub fn has_pending_association_conflict_for_remote(&self, remote_url: String) -> bool {
        self.inner
            .has_pending_association_conflict_for_remote(&remote_url)
    }

    /// 显式放弃指定持久化键挂起的待补偿操作与冲突记录，以便重新同步最新磁盘状态。
    pub fn clear_pending_for_key(&self, key: String) {
        self.inner.clear_pending_for_key(&key);
    }

    /// 仅移除 `hostingAssociations` 待写队列中属于 `remote_url` 的挂起操作与冲突记录，保留其他远端待写项。
    pub fn clear_pending_association_for_remote(&self, remote_url: String) {
        self.inner.clear_pending_association_for_remote(&remote_url);
    }

    /// 当磁盘分桶可读时，仅清理 `hostingAssociations` 队列中冲突或已幂等落盘的操作，保留其他无冲突远端待写项。
    pub fn clear_conflicted_associations(&self) {
        self.inner.clear_conflicted_associations();
    }

    /// 放弃挂起的重置 / 清空操作，并从当前实际磁盘重新加载受影响分桶，避免取消后被后续常规写入意外延迟触发。
    pub fn cancel_pending_clears(&self) {
        self.inner.cancel_pending_clears();
    }

    /// 按重置（`keeping_data = true`）或清空（`keeping_data = false`）范围重试挂起清理。
    pub fn retry_pending_clears(&self, keeping_data: bool) -> FfiClearRetryOutcome {
        match self.inner.retry_pending_clears(keeping_data) {
            ClearRetryOutcome::Succeeded => FfiClearRetryOutcome::Succeeded,
            ClearRetryOutcome::TransientFailure => FfiClearRetryOutcome::TransientFailure,
            ClearRetryOutcome::PartiallyCompletedFailure => {
                FfiClearRetryOutcome::PartiallyCompletedFailure
            }
            ClearRetryOutcome::Conflicted => FfiClearRetryOutcome::Conflicted,
            ClearRetryOutcome::PartiallyCompletedConflicted => {
                FfiClearRetryOutcome::PartiallyCompletedConflicted
            }
        }
    }

    /// 返回目标清理范围内是否已存在因并发新数据而转为冲突态的挂起清理。
    pub fn has_conflicted_pending_clear(&self, keeping_data: bool) -> bool {
        self.inner.has_conflicted_pending_clear(keeping_data)
    }

    /// 返回目标清理范围在挂起期间是否已实际删除或改动过磁盘文件。
    pub fn has_partially_completed_pending_clear(&self, keeping_data: bool) -> bool {
        self.inner
            .has_partially_completed_pending_clear(keeping_data)
    }

    /// 主动在目录锁内补偿冲刷全部挂起写入与清理操作，并返回区分成功、暂时失败与并发冲突的结构化结果。
    pub fn flush_pending_writes_outcome(&self) -> FfiPersistenceFlushOutcome {
        match self.inner.flush_pending_writes_outcome() {
            PersistenceFlushOutcome::Succeeded => FfiPersistenceFlushOutcome::Succeeded,
            PersistenceFlushOutcome::TransientFailure => {
                FfiPersistenceFlushOutcome::TransientFailure
            }
            PersistenceFlushOutcome::Conflicted => FfiPersistenceFlushOutcome::Conflicted,
        }
    }

    /// 主动在目录锁内补偿冲刷全部挂起写入与清理操作；全部清净返回 `true`。
    pub fn flush_pending_writes(&self) -> bool {
        self.inner.flush_pending_writes()
    }

    /// 在存储目录锁内原子更新或移除字符串到整数字典中的单个条目（`value` 为 `None` 时移除）。
    pub fn set_integer_dictionary_entry(&self, key: String, entry_key: String, value: Option<i64>) {
        self.inner
            .set_integer_dictionary_entry(&key, &entry_key, value);
    }

    /// 清空全部非用户数据设置分桶，返回精确区分全部成功、完全未执行与部分完成的结构化结果。
    pub fn reset_settings_outcome(&self) -> FfiClearExecutionOutcome {
        match self.inner.reset_settings_outcome() {
            ClearExecutionOutcome::Succeeded => FfiClearExecutionOutcome::Succeeded,
            ClearExecutionOutcome::FailedNotStarted => FfiClearExecutionOutcome::FailedNotStarted,
            ClearExecutionOutcome::FailedPartiallyCompleted => {
                FfiClearExecutionOutcome::FailedPartiallyCompleted
            }
        }
    }

    /// 清空全部非用户数据设置分桶，完整保留用户数据分桶与迁移标记。
    pub fn reset_settings(&self) -> bool {
        self.inner.reset_settings()
    }

    /// 清空全部 7 个分桶及归档 JSON 文件，返回精确区分全部成功、完全未执行与部分完成的结构化结果。
    pub fn clear_all_outcome(&self) -> FfiClearExecutionOutcome {
        match self.inner.clear_all_outcome() {
            ClearExecutionOutcome::Succeeded => FfiClearExecutionOutcome::Succeeded,
            ClearExecutionOutcome::FailedNotStarted => FfiClearExecutionOutcome::FailedNotStarted,
            ClearExecutionOutcome::FailedPartiallyCompleted => {
                FfiClearExecutionOutcome::FailedPartiallyCompleted
            }
        }
    }

    /// 清空全部 7 个分桶及归档 JSON 文件，保留主题预设目录与迁移标记，并解绑旧源回退。
    pub fn clear_all(&self) -> bool {
        self.inner.clear_all()
    }
}
