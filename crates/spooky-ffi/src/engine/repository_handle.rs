//! 单窗口仓库引擎句柄的 UniFFI 导出层。

use std::collections::HashMap;
use std::sync::Arc;

use spooky_core::engine::repository_handle::{
    RepositoryEngineEvent, RepositoryEngineHandle, RepositoryEventSink,
};

use crate::ssh::FfiSshConnectionState;

use super::FfiEngineRepositoryLocation;
use super::operation::FfiOperationDescriptor;
use super::settings_bookmarks::FfiEngineSettings;
use super::staging_diff::{
    FfiDiffHunkAddress, FfiDiffSelectionScope, FfiDiffSelectionStore, FfiStagingPhase,
    FfiStatusRowId, FfiWorkingCopyStagingEngine,
};
use super::undo::FfiRepositoryUndoEngine;
use super::write_queue::FfiWriteQueueOutcome;

/// 无头仓库引擎面向表现层发布增量事件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiRepositoryEngineEvent {
    /// 仓库身份已打开或切换，版本号递增。
    Opened {
        /// 当前打开的仓库位置。
        location: FfiEngineRepositoryLocation,

        /// 递增后的会话代次。
        generation: u64,
    },

    /// 工作区状态快照已更新。
    WorkingCopyUpdated {
        /// 工作区快照修订号。
        revision: u64,

        /// 工作区状态条目总数。
        entry_count: u64,
    },

    /// 乐观暂存状态或行级勾选覆盖发生增量变化。
    StagingChanged {
        /// 当前暂存阶段。
        phase: FfiStagingPhase,

        /// 行级临时勾选覆盖映射。
        overrides: HashMap<FfiStatusRowId, bool>,
    },

    /// 单个补丁块的逻辑行选区计数或选区范围发生变化。
    DiffSelectionChanged {
        /// 当前选区作用域。
        scope: Option<FfiDiffSelectionScope>,

        /// 当前选区修订版本 UUID。
        revision: String,

        /// 发生选区发布的块地址。
        hunk: Option<FfiDiffHunkAddress>,

        /// 本次发布的已选逻辑行计数。
        published_count: u64,
    },

    /// 仓库写队列忙碌状态或执行中的操作发生变化。
    WriteQueueChanged {
        /// 发生变化的仓库位置。
        location: FfiEngineRepositoryLocation,

        /// 通道是否完全空闲。
        is_idle: bool,

        /// 是否有用户写操作正在执行或排队。
        has_user_write: bool,

        /// 当前正在执行的写操作描述符。
        active_operation: Option<FfiOperationDescriptor>,
    },

    /// 仓库撤销或重做栈发生变化。
    UndoHistoryChanged {
        /// 发生变化的仓库位置。
        location: FfiEngineRepositoryLocation,

        /// 是否存在可撤销操作。
        can_undo: bool,

        /// 是否存在可重做操作。
        can_redo: bool,
    },

    /// 远端连接状态发生变化。
    ConnectionStateChanged {
        /// 远端 SSH 连接状态。
        state: Option<FfiSshConnectionState>,
    },

    /// 引擎设置快照更新。
    SettingsChanged {
        /// 最新配置快照。
        settings: FfiEngineSettings,
    },

    /// 仓库引擎句柄已分离当前仓库或显式关闭。
    Closed {
        /// 递增后的会话代次。
        generation: u64,
    },
}

impl From<RepositoryEngineEvent> for FfiRepositoryEngineEvent {
    fn from(event: RepositoryEngineEvent) -> Self {
        match event {
            RepositoryEngineEvent::Opened {
                location,
                generation,
            } => Self::Opened {
                location: location.into(),
                generation,
            },

            RepositoryEngineEvent::WorkingCopyUpdated {
                revision,
                entry_count,
            } => Self::WorkingCopyUpdated {
                revision,
                entry_count: entry_count as u64,
            },

            RepositoryEngineEvent::StagingChanged { phase, overrides } => Self::StagingChanged {
                phase: phase.into(),
                overrides: overrides
                    .into_iter()
                    .map(|(row, staged)| (row.into(), staged))
                    .collect(),
            },

            RepositoryEngineEvent::DiffSelectionChanged {
                scope,
                revision,
                hunk,
                published_count,
            } => Self::DiffSelectionChanged {
                scope: scope.map(Into::into),
                revision,
                hunk: hunk.map(Into::into),
                published_count: published_count as u64,
            },

            RepositoryEngineEvent::WriteQueueChanged {
                location,
                is_idle,
                has_user_write,
                active_operation,
            } => Self::WriteQueueChanged {
                location: location.into(),
                is_idle,
                has_user_write,
                active_operation: active_operation.map(Into::into),
            },

            RepositoryEngineEvent::UndoHistoryChanged {
                location,
                can_undo,
                can_redo,
            } => Self::UndoHistoryChanged {
                location: location.into(),
                can_undo,
                can_redo,
            },

            RepositoryEngineEvent::ConnectionStateChanged(state) => Self::ConnectionStateChanged {
                state: state.map(Into::into),
            },

            RepositoryEngineEvent::SettingsChanged(settings) => Self::SettingsChanged {
                settings: settings.into(),
            },

            RepositoryEngineEvent::Closed { generation } => Self::Closed { generation },
        }
    }
}

/// 仓库句柄事件宿主回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiRepositoryEventSink: Send + Sync {
    /// 接收一条仓库句柄增量事件。
    fn on_event(&self, event: FfiRepositoryEngineEvent);
}

/// 将 `FfiRepositoryEventSink` 适配为 `RepositoryEventSink`。
struct FfiRepositoryEventSinkAdapter {
    /// 宿主事件接收端。
    inner: Box<dyn FfiRepositoryEventSink>,
}

impl FfiRepositoryEventSinkAdapter {
    /// 包装事件接收端。
    fn into_sink(sink: Box<dyn FfiRepositoryEventSink>) -> RepositoryEventSink {
        let adapter = Self { inner: sink };
        Arc::new(move |event| {
            adapter.inner.on_event(event.into());
        })
    }
}

/// 仓库句柄打开、分离或关闭返回的生命周期结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiHandleLifecycleOutcome {
    /// 递增后的会话代次。
    pub generation: u64,

    /// 本次清理取消的写队列项与下一步推进票据。
    pub write_outcome: FfiWriteQueueOutcome,

    /// 本次退役的补丁行选区模型 ID 列表。
    pub retired_diff_models: Vec<u64>,
}

impl
    From<(
        u64,
        spooky_core::engine::write_queue::WriteQueueOutcome,
        Vec<u64>,
    )> for FfiHandleLifecycleOutcome
{
    fn from(
        (generation, write_outcome, retired_diff_models): (
            u64,
            spooky_core::engine::write_queue::WriteQueueOutcome,
            Vec<u64>,
        ),
    ) -> Self {
        Self {
            generation,
            write_outcome: write_outcome.into(),
            retired_diff_models,
        }
    }
}

/// 单窗口仓库无头引擎句柄的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiRepositoryEngineHandle {
    /// 底层单窗口仓库引擎句柄。
    inner: Arc<RepositoryEngineHandle>,
}

impl FfiRepositoryEngineHandle {
    /// 包装已有仓库引擎句柄。
    pub(crate) fn from_inner(inner: Arc<RepositoryEngineHandle>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiRepositoryEngineHandle {
    /// 返回句柄唯一标识（与写队列 `owner_id` 一致）。
    pub fn id(&self) -> String {
        self.inner.id().to_owned()
    }

    /// 返回当前打开的仓库位置（若有）。
    pub fn location(&self) -> Option<FfiEngineRepositoryLocation> {
        self.inner.location().map(Into::into)
    }

    /// 返回当前会话代次。
    pub fn generation(&self) -> u64 {
        self.inner.generation()
    }

    /// 返回当前工作区快照修订号。
    pub fn working_copy_revision(&self) -> u64 {
        self.inner.working_copy_revision()
    }

    /// 返回当前远端连接状态。
    pub fn connection_state(&self) -> Option<FfiSshConnectionState> {
        self.inner.connection_state().map(Into::into)
    }

    /// 返回工作区乐观暂存状态机句柄。
    pub fn staging(&self) -> Arc<FfiWorkingCopyStagingEngine> {
        FfiWorkingCopyStagingEngine::from_inner(Arc::clone(&self.inner.staging))
    }

    /// 返回补丁块行选区存储句柄。
    pub fn diff_selections(&self) -> Arc<FfiDiffSelectionStore> {
        FfiDiffSelectionStore::from_inner(Arc::clone(&self.inner.diff_selections))
    }

    /// 返回当前打开仓库对应的跨关窗撤销栈引擎句柄（未打开仓库时为 `None`）。
    pub fn undo_history(&self) -> Option<Arc<FfiRepositoryUndoEngine>> {
        self.inner
            .undo_history()
            .map(FfiRepositoryUndoEngine::from_inner)
    }

    /// 仓库当前是否具备写入前提。
    pub fn can_write(&self) -> bool {
        self.inner.can_write()
    }

    /// 当前仓库写队列中是否存在用户发起的写操作。
    pub fn has_user_write(&self) -> bool {
        self.inner.has_user_write()
    }

    /// 是否有涉及工作区或索引的其它写操作正在执行。
    pub fn is_working_copy_locked(&self) -> bool {
        self.inner.is_working_copy_locked()
    }

    /// 当前是否允许发起修改工作区文件或索引的写操作。
    pub fn can_write_files(&self) -> bool {
        self.inner.can_write_files()
    }

    /// 当前是否允许点击文件列表的暂存勾选框。
    pub fn can_toggle_staging(&self) -> bool {
        self.inner.can_toggle_staging()
    }

    /// 注册仓库句柄增量事件订阅者，返回订阅句柄；已关闭时返回 `0`。
    pub fn subscribe_events(&self, sink: Box<dyn FfiRepositoryEventSink>) -> u64 {
        self.inner
            .subscribe(FfiRepositoryEventSinkAdapter::into_sink(sink))
    }

    /// 注销指定句柄对应的订阅回调。
    pub fn unsubscribe_events(&self, id: u64) {
        self.inner.unsubscribe(id);
    }

    /// 打开或切换当前窗口的仓库。
    pub fn open(&self, repository: FfiEngineRepositoryLocation) -> FfiHandleLifecycleOutcome {
        self.inner.open(repository.into()).into()
    }

    /// 记下一次新的工作区状态快照。
    pub fn record_working_copy_snapshot(&self, entry_count: u64) -> u64 {
        let count = usize::try_from(entry_count).unwrap_or(usize::MAX);
        self.inner.record_working_copy_snapshot(count)
    }

    /// 更新远端连接状态；若从 `Connected` 切换到断线状态则取消当前仓库未执行写队列条目。
    pub fn update_connection_state(
        &self,
        state: Option<FfiSshConnectionState>,
    ) -> Option<FfiWriteQueueOutcome> {
        self.inner
            .update_connection_state(state.map(Into::into))
            .map(Into::into)
    }

    /// 分离当前仓库并重置会话内部状态。
    pub fn detach_repository(&self) -> FfiHandleLifecycleOutcome {
        self.inner.detach_repository().into()
    }

    /// 显式关闭句柄（幂等）。
    pub fn close(&self) -> Option<FfiHandleLifecycleOutcome> {
        self.inner.close().map(Into::into)
    }
}
