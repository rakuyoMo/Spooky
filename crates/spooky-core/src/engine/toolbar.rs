//! 自定义工具栏按钮配置模型与跨窗口持久化引擎。

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::file_persistence::StorageBucket;
use super::ports::{
    ActiveEngineWriteGuard, CoreEngineEvent, DataLoadState, DataUpdateStatus, DecodedLoad,
    EngineEventBus, PendingToolbarButtonOp, PersistenceDisposition, PersistencePort, RawDataEntry,
    SettlementObserver, StorageCollectionError, StructuredCollectionOp, StructuredMutationDecision,
};
use super::wire::generate_uuid_v4_upper;

/// 工具栏上的自定义按钮：图标、名称与点按时在本机运行的脚本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomToolbarButton {
    /// 按钮的稳定标识，也用作工具栏项标识。
    pub id: String,

    /// 图标的系统符号名。
    #[serde(default = "default_symbol_value")]
    pub symbol: String,

    /// 按钮的名称。
    #[serde(default)]
    pub name: String,

    /// 点按时在本机运行的脚本。
    #[serde(default)]
    pub script: String,
}

impl CustomToolbarButton {
    /// 新建按钮的默认系统符号名。
    pub const DEFAULT_SYMBOL: &'static str = "play";

    /// 创建自定义工具栏按钮。
    pub fn new(
        id: impl Into<String>,
        symbol: impl Into<String>,
        name: impl Into<String>,
        script: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            symbol: symbol.into(),
            name: name.into(),
            script: script.into(),
        }
    }

    /// 使用新生成的随机大写 UUID 与默认图标创建空按钮。
    pub fn default_new(name: impl Into<String>, script: impl Into<String>) -> Self {
        Self {
            id: generate_uuid_v4_upper(),
            symbol: Self::DEFAULT_SYMBOL.to_owned(),
            name: name.into(),
            script: script.into(),
        }
    }
}

/// Serde 默认符号辅助函数。
fn default_symbol_value() -> String {
    CustomToolbarButton::DEFAULT_SYMBOL.to_owned()
}

/// 跨窗口共享的工具栏自定义按钮无头存储引擎。
pub struct CustomToolbarButtonEngine {
    /// 读写持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 受互斥锁保护的按钮列表（按添加顺序排列）。
    buttons: Arc<Mutex<Vec<CustomToolbarButton>>>,

    /// 持久化分桶结算观察者强引用句柄，引擎销毁时自动失效。
    _settlement_observer: Arc<SettlementObserver>,
}

impl CustomToolbarButtonEngine {
    /// 持久化键，值为按钮数组的 JSON。
    pub const KEY: &'static str = "customToolbarButtons";

    /// 从持久化端口读出初始按钮列表；内容损坏时视为没有按钮。
    pub fn new(
        persistence: Arc<dyn PersistencePort>,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        let loaded = match Self::load_from(persistence.as_ref()) {
            DecodedLoad::Valid(records) => records,
            DecodedLoad::Missing | DecodedLoad::Corrupted => Vec::new(),
        };

        let buttons = Arc::new(Mutex::new(loaded));
        let observer_buttons = Arc::clone(&buttons);
        let observer_persistence = Arc::clone(&persistence);
        let observer_bus = event_bus.clone();
        let observer: Arc<SettlementObserver> = Arc::new(move |settled_buckets| {
            if !settled_buckets.contains(&StorageBucket::ToolbarButtons)
                || ActiveEngineWriteGuard::is_active(&observer_buttons)
                || observer_persistence.has_pending_conflict(Self::KEY)
            {
                return;
            }

            let next = match Self::load_from(observer_persistence.as_ref()) {
                DecodedLoad::Valid(records) => records,
                DecodedLoad::Missing => Vec::new(),
                DecodedLoad::Corrupted => return,
            };

            let changed = {
                let mut guard = observer_buttons
                    .lock()
                    .expect("toolbar buttons lock poisoned");

                if *guard == next {
                    false
                } else {
                    *guard = next;
                    true
                }
            };

            if changed && let Some(bus) = &observer_bus {
                bus.emit(CoreEngineEvent::ToolbarButtonsChanged);
            }
        });

        persistence.register_settlement_observer(Arc::downgrade(&observer));

        Self {
            persistence,
            event_bus,
            buttons,
            _settlement_observer: observer,
        }
    }

    /// 返回全部自定义按钮拷贝。
    pub fn buttons(&self) -> Vec<CustomToolbarButton> {
        self.buttons
            .lock()
            .expect("toolbar buttons lock poisoned")
            .clone()
    }

    /// 按标识查找按钮。
    pub fn button(&self, id: &str) -> Option<CustomToolbarButton> {
        self.buttons
            .lock()
            .expect("toolbar buttons lock poisoned")
            .iter()
            .find(|item| item.id.eq_ignore_ascii_case(id))
            .cloned()
    }

    /// 显式新增自定义工具栏按钮（基准为 `None`）：若同 `id` 已被并发写入不同内容则返回冲突，绝不静默覆盖。
    pub fn create(
        &self,
        button: CustomToolbarButton,
    ) -> Result<PersistenceDisposition, StorageCollectionError> {
        self.save_with_base(None, button)
    }

    /// 显式编辑既有自定义工具栏按钮（携带打开编辑框时的基准快照）：若编辑期间已被删除或并发修改则返回冲突，绝不复活已删记录或覆盖他人更新。
    pub fn update(
        &self,
        expected_base: &CustomToolbarButton,
        button: CustomToolbarButton,
    ) -> Result<PersistenceDisposition, StorageCollectionError> {
        self.save_with_base(Some(expected_base.clone()), button)
    }

    /// 保存按钮：按当前内存快照推断新增或编辑基准，并在存储写锁内基于最新持久化列表执行一致的基准校验；
    /// 损坏载荷严格返回 `Err(StorageCollectionError::CorruptedData)`，不修改内存也不广播事件。
    pub fn save(
        &self,
        button: CustomToolbarButton,
    ) -> Result<PersistenceDisposition, StorageCollectionError> {
        let expected_base = {
            let guard = self.buttons.lock().expect("toolbar buttons lock poisoned");
            guard
                .iter()
                .find(|item| item.id.eq_ignore_ascii_case(&button.id))
                .cloned()
        };

        self.save_with_base(expected_base, button)
    }

    /// 在写锁内按与离线重放完全一致的基准判定矩阵执行新增或编辑提交。
    fn save_with_base(
        &self,
        expected_base: Option<CustomToolbarButton>,
        button: CustomToolbarButton,
    ) -> Result<PersistenceDisposition, StorageCollectionError> {
        let mut next_snapshot: Option<Vec<CustomToolbarButton>> = None;
        let mut serialization_failed = false;
        let mut base_conflict = false;

        let (status, snapshot_changed) = {
            let mut guard = self.buttons.lock().expect("toolbar buttons lock poisoned");
            let _write_guard = ActiveEngineWriteGuard::enter(&self.buttons);

            let status = self
                .persistence
                .try_update_structured_data(Self::KEY, &mut |entry| {
                    let mut latest = match entry {
                        RawDataEntry::Missing => Vec::new(),

                        RawDataEntry::Bytes(raw) => {
                            match serde_json::from_slice::<Vec<CustomToolbarButton>>(raw) {
                                Ok(decoded) => decoded,
                                Err(_) => return StructuredMutationDecision::ProtectCorrupted,
                            }
                        }

                        RawDataEntry::Unusable => {
                            return StructuredMutationDecision::ProtectCorrupted;
                        }
                    };

                    let existing_pos = latest
                        .iter()
                        .position(|item| item.id.eq_ignore_ascii_case(&button.id));

                    let op_base = match (&expected_base, existing_pos) {
                        (None, None) => {
                            latest.push(button.clone());
                            None
                        }

                        (None, Some(pos)) => {
                            if latest[pos] == button {
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            base_conflict = true;
                            next_snapshot = Some(latest);
                            return StructuredMutationDecision::Unchanged;
                        }

                        (Some(_), None) => {
                            // 编辑期间目标按钮已被其他实例删除：同步最新磁盘快照并返回冲突，绝不复活已删按钮。
                            base_conflict = true;
                            next_snapshot = Some(latest);
                            return StructuredMutationDecision::Unchanged;
                        }

                        (Some(base), Some(pos)) => {
                            if latest[pos] == button {
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            if latest[pos] != *base {
                                base_conflict = true;
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            latest[pos] = button.clone();
                            Some(base.clone())
                        }
                    };

                    let Ok(encoded) = serde_json::to_vec(&latest) else {
                        serialization_failed = true;
                        return StructuredMutationDecision::Unchanged;
                    };

                    next_snapshot = Some(latest);

                    StructuredMutationDecision::Write {
                        bytes: encoded,
                        ops: vec![StructuredCollectionOp::ToolbarButton(
                            PendingToolbarButtonOp::Save {
                                base: op_base,
                                next: button.clone(),
                            },
                        )],
                    }
                });

            if status == DataUpdateStatus::Conflict {
                next_snapshot = match Self::load_from(self.persistence.as_ref()) {
                    DecodedLoad::Valid(records) => Some(records),
                    DecodedLoad::Missing => Some(Vec::new()),
                    DecodedLoad::Corrupted => None,
                };
            }

            let changed = if status != DataUpdateStatus::Protected
                && !serialization_failed
                && let Some(snapshot) = next_snapshot
                && *guard != snapshot
            {
                *guard = snapshot;
                true
            } else {
                false
            };

            (status, changed)
        };

        if status == DataUpdateStatus::Protected {
            return Err(StorageCollectionError::CorruptedData);
        }

        if status == DataUpdateStatus::Conflict || base_conflict {
            if snapshot_changed {
                self.emit_changed();
            }

            return Err(StorageCollectionError::Conflict);
        }

        if serialization_failed {
            return Err(StorageCollectionError::WriteFailed);
        }

        let disposition = match status {
            DataUpdateStatus::Persisted => PersistenceDisposition::Persisted,
            DataUpdateStatus::WriteFailed => PersistenceDisposition::QueuedPending,
            DataUpdateStatus::Unchanged => PersistenceDisposition::Unchanged,
            DataUpdateStatus::Protected => return Err(StorageCollectionError::CorruptedData),
            DataUpdateStatus::Conflict => return Err(StorageCollectionError::Conflict),
        };

        if snapshot_changed || disposition != PersistenceDisposition::Unchanged {
            self.emit_changed();
        }

        Ok(disposition)
    }

    /// 基于确认删除时冻结的按钮快照执行删除；磁盘记录已被修改或移除时同步最新列表并返回 `Err(StorageCollectionError::Conflict)`。
    pub fn remove_button(
        &self,
        expected_base: &CustomToolbarButton,
    ) -> Result<PersistenceDisposition, StorageCollectionError> {
        self.remove_with_base(&expected_base.id, Some(expected_base.clone()))
    }

    /// 删除指定标识的按钮：入锁前捕获本实例内存观察基准，在存储写锁内核对最新列表后移除；
    /// 若磁盘已被并发修改、删除或存在未见同 ID 记录则同步内存并返回 `Err(StorageCollectionError::Conflict)`。
    pub fn remove(&self, id: &str) -> Result<PersistenceDisposition, StorageCollectionError> {
        let expected_base = {
            let guard = self.buttons.lock().expect("toolbar buttons lock poisoned");
            guard
                .iter()
                .find(|item| item.id.eq_ignore_ascii_case(id))
                .cloned()
        };

        self.remove_with_base(id, expected_base)
    }

    /// 在写锁内按观察基准核对并移除自定义工具栏按钮，保证直接删除与离线重放语义完全一致。
    fn remove_with_base(
        &self,
        id: &str,
        expected_base: Option<CustomToolbarButton>,
    ) -> Result<PersistenceDisposition, StorageCollectionError> {
        let mut next_snapshot: Option<Vec<CustomToolbarButton>> = None;
        let mut serialization_failed = false;
        let mut base_conflict = false;

        let (status, snapshot_changed) = {
            let mut guard = self.buttons.lock().expect("toolbar buttons lock poisoned");
            let _write_guard = ActiveEngineWriteGuard::enter(&self.buttons);

            let status = self
                .persistence
                .try_update_structured_data(Self::KEY, &mut |entry| {
                    let mut latest = match entry {
                        RawDataEntry::Missing => Vec::new(),

                        RawDataEntry::Bytes(raw) => {
                            match serde_json::from_slice::<Vec<CustomToolbarButton>>(raw) {
                                Ok(decoded) => decoded,
                                Err(_) => return StructuredMutationDecision::ProtectCorrupted,
                            }
                        }

                        RawDataEntry::Unusable => {
                            return StructuredMutationDecision::ProtectCorrupted;
                        }
                    };

                    let existing_pos = latest
                        .iter()
                        .position(|item| item.id.eq_ignore_ascii_case(id));

                    let removed = match (&expected_base, existing_pos) {
                        (Some(base), Some(pos)) => {
                            if latest[pos] != *base {
                                base_conflict = true;
                                next_snapshot = Some(latest);
                                return StructuredMutationDecision::Unchanged;
                            }

                            latest.remove(pos)
                        }

                        (Some(_), None) | (None, Some(_)) => {
                            base_conflict = true;
                            next_snapshot = Some(latest);
                            return StructuredMutationDecision::Unchanged;
                        }

                        (None, None) => {
                            next_snapshot = Some(latest);
                            return StructuredMutationDecision::Unchanged;
                        }
                    };

                    let Ok(encoded) = serde_json::to_vec(&latest) else {
                        serialization_failed = true;
                        return StructuredMutationDecision::Unchanged;
                    };

                    next_snapshot = Some(latest);

                    StructuredMutationDecision::Write {
                        bytes: encoded,
                        ops: vec![StructuredCollectionOp::ToolbarButton(
                            PendingToolbarButtonOp::Delete {
                                id: removed.id.clone(),
                                base: removed,
                            },
                        )],
                    }
                });

            if status == DataUpdateStatus::Conflict {
                next_snapshot = match Self::load_from(self.persistence.as_ref()) {
                    DecodedLoad::Valid(records) => Some(records),
                    DecodedLoad::Missing => Some(Vec::new()),
                    DecodedLoad::Corrupted => None,
                };
            }

            let changed = if status != DataUpdateStatus::Protected
                && !serialization_failed
                && let Some(snapshot) = next_snapshot
                && *guard != snapshot
            {
                *guard = snapshot;
                true
            } else {
                false
            };

            (status, changed)
        };

        if status == DataUpdateStatus::Protected {
            return Err(StorageCollectionError::CorruptedData);
        }

        if status == DataUpdateStatus::Conflict || base_conflict {
            if snapshot_changed {
                self.emit_changed();
            }

            return Err(StorageCollectionError::Conflict);
        }

        if serialization_failed {
            return Err(StorageCollectionError::WriteFailed);
        }

        let disposition = match status {
            DataUpdateStatus::Persisted => PersistenceDisposition::Persisted,
            DataUpdateStatus::WriteFailed => PersistenceDisposition::QueuedPending,
            DataUpdateStatus::Unchanged => PersistenceDisposition::Unchanged,
            DataUpdateStatus::Protected => return Err(StorageCollectionError::CorruptedData),
            DataUpdateStatus::Conflict => return Err(StorageCollectionError::Conflict),
        };

        if snapshot_changed || disposition != PersistenceDisposition::Unchanged {
            self.emit_changed();
        }

        Ok(disposition)
    }

    /// 从持久化端口重新加载按钮列表；磁盘载荷完好时同步解除已上报的挂起冲突，损坏或不可用时保持现有列表不变，内容变化时广播变更事件。
    pub fn reload(&self) -> Vec<CustomToolbarButton> {
        let loaded = Self::load_from(self.persistence.as_ref());

        if !matches!(loaded, DecodedLoad::Corrupted)
            && self.persistence.has_pending_conflict(Self::KEY)
        {
            self.persistence.clear_pending_for_key(Self::KEY);
        }

        let (changed, snapshot) = {
            let mut guard = self.buttons.lock().expect("toolbar buttons lock poisoned");

            let next = match loaded {
                DecodedLoad::Valid(records) => records,
                DecodedLoad::Missing => Vec::new(),
                DecodedLoad::Corrupted => return guard.clone(),
            };

            if *guard == next {
                (false, guard.clone())
            } else {
                *guard = next.clone();
                (true, next)
            }
        };

        if changed {
            self.emit_changed();
        }

        snapshot
    }

    /// 从持久化端口按三态规则加载按钮数组。
    fn load_from(persistence: &dyn PersistencePort) -> DecodedLoad<Vec<CustomToolbarButton>> {
        match persistence.data_load_state(Self::KEY) {
            DataLoadState::Missing => DecodedLoad::Missing,

            DataLoadState::Bytes(raw) => {
                match serde_json::from_slice::<Vec<CustomToolbarButton>>(&raw) {
                    Ok(decoded) => DecodedLoad::Valid(decoded),
                    Err(_) => DecodedLoad::Corrupted,
                }
            }

            DataLoadState::Unusable => DecodedLoad::Corrupted,
        }
    }

    /// 向事件总线广播按钮变更通知。
    fn emit_changed(&self) {
        if let Some(bus) = &self.event_bus {
            bus.emit(CoreEngineEvent::ToolbarButtonsChanged);
        }
    }
}
