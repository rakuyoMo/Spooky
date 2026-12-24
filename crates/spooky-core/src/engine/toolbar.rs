//! 自定义工具栏按钮配置模型与跨窗口持久化引擎。

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::ports::{CoreEngineEvent, EngineEventBus, PersistencePort};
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
    buttons: Mutex<Vec<CustomToolbarButton>>,
}

impl CustomToolbarButtonEngine {
    /// 持久化键，值为按钮数组的 JSON。
    pub const KEY: &'static str = "customToolbarButtons";

    /// 从持久化端口读出初始按钮列表；内容损坏时视为没有按钮。
    pub fn new(
        persistence: Arc<dyn PersistencePort>,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        let loaded = Self::decode_from(persistence.as_ref());

        Self {
            persistence,
            event_bus,
            buttons: Mutex::new(loaded),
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

    /// 保存按钮：已有的原位替换，新的追加到末尾并广播事件。
    pub fn save(&self, button: CustomToolbarButton) {
        {
            let mut guard = self.buttons.lock().expect("toolbar buttons lock poisoned");

            if let Some(existing) = guard
                .iter_mut()
                .find(|item| item.id.eq_ignore_ascii_case(&button.id))
            {
                *existing = button;
            } else {
                guard.push(button);
            }

            Self::encode_into(self.persistence.as_ref(), &guard);
        }

        self.emit_changed();
    }

    /// 删除指定标识的按钮并广播事件。
    pub fn remove(&self, id: &str) {
        let removed = {
            let mut guard = self.buttons.lock().expect("toolbar buttons lock poisoned");
            let before = guard.len();
            guard.retain(|item| !item.id.eq_ignore_ascii_case(id));

            if guard.len() == before {
                false
            } else {
                Self::encode_into(self.persistence.as_ref(), &guard);
                true
            }
        };

        if removed {
            self.emit_changed();
        }
    }

    /// 从持久化端口重新加载按钮列表；内容变化时广播变更事件。
    pub fn reload(&self) -> Vec<CustomToolbarButton> {
        let next = Self::decode_from(self.persistence.as_ref());

        let changed = {
            let mut guard = self.buttons.lock().expect("toolbar buttons lock poisoned");

            if *guard == next {
                false
            } else {
                *guard = next.clone();
                true
            }
        };

        if changed {
            self.emit_changed();
        }

        next
    }

    /// 从持久化端口解码按钮数组。
    fn decode_from(persistence: &dyn PersistencePort) -> Vec<CustomToolbarButton> {
        persistence
            .data(Self::KEY)
            .and_then(|bytes| serde_json::from_slice::<Vec<CustomToolbarButton>>(&bytes).ok())
            .unwrap_or_default()
    }

    /// 将按钮数组序列化并写回持久化端口。
    fn encode_into(persistence: &dyn PersistencePort, buttons: &[CustomToolbarButton]) {
        if let Ok(bytes) = serde_json::to_vec(buttons) {
            persistence.set_data(Self::KEY, bytes);
        }
    }

    /// 向事件总线广播按钮变更通知。
    fn emit_changed(&self) {
        if let Some(bus) = &self.event_bus {
            bus.emit(CoreEngineEvent::ToolbarButtonsChanged);
        }
    }
}
