//! 无头撤销与重做栈状态机、分步快照结算与状态粗略核对的 UniFFI 导出层。

use std::collections::HashMap;
use std::sync::Arc;

use spooky_core::engine::undo::{
    InverseConfirmDecision, InverseEntryMetadata, InversePrepareResult, PushedReferenceExpectation,
    RepositoryUndoEngine, SnapshotFinalizeOutcome, UndoAvailabilityContext, UndoEntry,
    UndoEntryKind, UndoHistoryEvent, UndoHistorySink, UndoMenuState, UndoStepMark, UndoSteps,
    state_resembles,
};
use spooky_core::git::TrashedItem;
use spooky_core::runtime;
use spooky_core::undo::RepositoryState;
use spooky_core::working_copy::{RepositoryOperationState, WorkingCopyStatus};

use crate::git::{FfiGitRunner, FfiPushLog, FfiTrashLog, FfiTrashedItem};
use crate::runtime::FfiCancelToken;
use crate::undo::FfiRepositoryState;
use crate::working_copy::{FfiRepositoryOperationState, FfiWorkingCopyStatus};

use super::activity::FfiActivityTarget;
use super::operation::{FfiOperationDescriptor, FfiPostUndoEffect, FfiUndoBlockedReason};

/// Edit 菜单里 Undo 或 Redo 一项的纯值状态 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiUndoMenuState {
    /// 栈里没有操作。
    Empty,

    /// 上一个写操作不能撤销，菜单项禁用并显示它的结构化操作描述符。
    Irreversible {
        /// 上一个不可撤销操作描述符。
        operation: FfiOperationDescriptor,
    },

    /// 可以撤销或重做，菜单项启用并显示它的结构化操作描述符。
    Available {
        /// 栈顶操作描述符。
        operation: FfiOperationDescriptor,
    },

    /// 栈顶有记录但此刻不能执行，菜单项禁用并附结构化阻塞原因。
    Blocked {
        /// 栈顶操作描述符。
        operation: FfiOperationDescriptor,

        /// 结构化阻塞原因。
        reason: FfiUndoBlockedReason,
    },
}

impl From<UndoMenuState> for FfiUndoMenuState {
    fn from(state: UndoMenuState) -> Self {
        match state {
            UndoMenuState::Empty => Self::Empty,
            UndoMenuState::Irreversible(operation) => Self::Irreversible {
                operation: operation.into(),
            },
            UndoMenuState::Available(operation) => Self::Available {
                operation: operation.into(),
            },
            UndoMenuState::Blocked { operation, reason } => Self::Blocked {
                operation: operation.into(),
                reason: reason.into(),
            },
        }
    }
}

/// 撤销历史栈增量变化事件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiUndoHistoryEvent {
    /// 撤销栈、重做栈计数或不可撤销操作发生变更。
    Updated {
        /// 当前可撤销条目数。
        undo_count: u64,

        /// 当前可重做条目数。
        redo_count: u64,

        /// 上一个不可撤销操作描述符（若有）。
        irreversible_operation: Option<FfiOperationDescriptor>,
    },
}

impl From<UndoHistoryEvent> for FfiUndoHistoryEvent {
    fn from(event: UndoHistoryEvent) -> Self {
        match event {
            UndoHistoryEvent::Updated {
                undo_count,
                redo_count,
                irreversible_operation,
            } => Self::Updated {
                undo_count: undo_count as u64,
                redo_count: redo_count as u64,
                irreversible_operation: irreversible_operation.map(Into::into),
            },
        }
    }
}

/// 单个仓库撤销栈变更事件宿主回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiUndoHistoryEventSink: Send + Sync {
    /// 接收一条撤销栈增量事件。
    fn on_event(&self, event: FfiUndoHistoryEvent);
}

/// 将 `FfiUndoHistoryEventSink` 适配为 `UndoHistorySink`。
struct FfiUndoHistoryEventSinkAdapter {
    /// 宿主事件接收端。
    inner: Box<dyn FfiUndoHistoryEventSink>,
}

impl FfiUndoHistoryEventSinkAdapter {
    /// 包装事件接收端。
    fn into_sink(sink: Box<dyn FfiUndoHistoryEventSink>) -> UndoHistorySink {
        let adapter = Self { inner: sink };
        Arc::new(move |event| {
            adapter.inner.on_event(event.into());
        })
    }
}

/// 反向操作核对推送新建远端引用预期描述的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiPushedReferenceExpectation {
    /// 目标远端名称。
    pub remote: String,

    /// 目标完整引用名称。
    pub reference: String,
}

impl From<FfiPushedReferenceExpectation> for PushedReferenceExpectation {
    fn from(expectation: FfiPushedReferenceExpectation) -> Self {
        Self {
            remote: expectation.remote,
            reference: expectation.reference,
        }
    }
}

/// 撤销栈条目携带执行载荷种类的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
#[allow(clippy::large_enum_variant)]
pub enum FfiUndoEntryKind {
    /// 操作前后仓库状态快照及移进废纸篓的条目。
    Snapshot {
        /// 操作前仓库状态。
        before: FfiRepositoryState,

        /// 操作后仓库状态。
        after: FfiRepositoryState,

        /// 本步移进废纸篓的文件列表。
        trashed: Vec<FfiTrashedItem>,
    },

    /// 操作自带的反向操作句柄与元数据。
    Inverse {
        /// 宿主侧关联闭包表的回调标识。
        callback_id: u64,

        /// 撤销要连接远端时记在 Activity 的 Remote 页的对象。
        target: Option<FfiActivityTarget>,

        /// 撤销放弃的进行中操作。
        aborted_operation: Option<FfiRepositoryOperationState>,

        /// 撤销成功后需执行的窗口状态调整。
        after_undo: Option<FfiPostUndoEffect>,

        /// 重做成功后需执行的窗口状态调整。
        after_redo: Option<FfiPostUndoEffect>,

        /// 原操作移进废纸篓的文件列表。
        trashed: Vec<FfiTrashedItem>,
    },
}

impl From<UndoEntryKind> for FfiUndoEntryKind {
    fn from(kind: UndoEntryKind) -> Self {
        match kind {
            UndoEntryKind::Snapshot {
                before,
                after,
                trashed,
            } => Self::Snapshot {
                before: before.into(),
                after: after.into(),
                trashed: trashed.into_iter().map(Into::into).collect(),
            },

            UndoEntryKind::Inverse {
                callback_id,
                target,
                aborted_operation,
                after_undo,
                after_redo,
                trashed,
            } => Self::Inverse {
                callback_id,
                target: target.map(Into::into),
                aborted_operation: aborted_operation.map(Into::into),
                after_undo: after_undo.map(Into::into),
                after_redo: after_redo.map(Into::into),
                trashed: trashed.into_iter().map(Into::into).collect(),
            },
        }
    }
}

impl From<FfiUndoEntryKind> for UndoEntryKind {
    fn from(kind: FfiUndoEntryKind) -> Self {
        match kind {
            FfiUndoEntryKind::Snapshot {
                before,
                after,
                trashed,
            } => Self::Snapshot {
                before: before.into(),
                after: after.into(),
                trashed: trashed.into_iter().map(Into::into).collect(),
            },

            FfiUndoEntryKind::Inverse {
                callback_id,
                target,
                aborted_operation,
                after_undo,
                after_redo,
                trashed,
            } => Self::Inverse {
                callback_id,
                target: target.map(Into::into),
                aborted_operation: aborted_operation.map(Into::into),
                after_undo: after_undo.map(Into::into),
                after_redo: after_redo.map(Into::into),
                trashed: trashed.into_iter().map(Into::into).collect(),
            },
        }
    }
}

/// 单个仓库撤销或重做栈中一条记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiUndoEntry {
    /// 稳定标识，用于在撤销栈与重做栈之间转移同一项。
    pub id: String,

    /// 结构化操作描述符。
    pub operation: FfiOperationDescriptor,

    /// 撤销与重做的执行方式。
    pub kind: FfiUndoEntryKind,

    /// 撤销时工作区有已跟踪改动是否先询问储藏。
    pub asks_to_stash: bool,
}

impl From<UndoEntry> for FfiUndoEntry {
    fn from(entry: UndoEntry) -> Self {
        Self {
            id: entry.id,
            operation: entry.operation.into(),
            kind: entry.kind.into(),
            asks_to_stash: entry.asks_to_stash,
        }
    }
}

impl From<FfiUndoEntry> for UndoEntry {
    fn from(entry: FfiUndoEntry) -> Self {
        Self {
            id: entry.id,
            operation: entry.operation.into(),
            kind: entry.kind.into(),
            asks_to_stash: entry.asks_to_stash,
        }
    }
}

/// 判定撤销或重做菜单状态所需仓库实时上下文的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiUndoAvailabilityContext {
    /// 是否为远端 SSH 仓库。
    pub is_remote: bool,

    /// 远端仓库当前是否已连接。
    pub is_connected: bool,

    /// 是否有上次断线中断且尚未核对的写入。
    pub has_interrupted_write: bool,

    /// 写队列中是否有用户发起的写操作正在执行或排队。
    pub has_user_write: bool,

    /// 会话是否正在刷新工作区状态。
    pub is_refreshing: bool,

    /// 当前仓库进行中的合并 / 变基 / 摘取 / 反转操作。
    pub in_progress_operation: Option<FfiRepositoryOperationState>,

    /// 最近一次读取的工作区状态。
    pub status: Option<FfiWorkingCopyStatus>,

    /// 剥离附注标签后的引用快照（为空时不比较引用）。
    pub peeled_references: Option<HashMap<String, String>>,

    /// 储藏提交哈希列表（从新到旧；为空时不比较储藏）。
    pub stash_ids: Option<Vec<String>>,
}

/// 构造反向操作撤销记录所需纯值元数据的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiInverseEntryMetadata {
    /// 宿主侧关联闭包表的回调标识。
    pub callback_id: u64,

    /// 撤销要连接远端时记在 Activity 的 Remote 页的对象。
    pub target: Option<FfiActivityTarget>,

    /// 撤销放弃的进行中操作。
    pub aborted_operation: Option<FfiRepositoryOperationState>,

    /// 撤销成功后需执行的窗口状态调整。
    pub after_undo: Option<FfiPostUndoEffect>,

    /// 重做成功后需执行的窗口状态调整。
    pub after_redo: Option<FfiPostUndoEffect>,

    /// 撤销时工作区有已跟踪改动是否先询问储藏。
    pub asks_to_stash: bool,
}

impl From<FfiInverseEntryMetadata> for InverseEntryMetadata {
    fn from(meta: FfiInverseEntryMetadata) -> Self {
        Self {
            callback_id: meta.callback_id,
            target: meta.target.map(Into::into),
            aborted_operation: meta.aborted_operation.map(Into::into),
            after_undo: meta.after_undo.map(Into::into),
            after_redo: meta.after_redo.map(Into::into),
            asks_to_stash: meta.asks_to_stash,
        }
    }
}

/// 反向操作在原操作之前执行准备步骤的结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiInversePrepareState {
    /// 读出了反向操作元数据。
    Prepared {
        /// 反向操作元数据。
        metadata: FfiInverseEntryMetadata,
    },

    /// 这次操作不改动要撤销的内容。
    Unchanged,

    /// 准备失败，这次操作无法撤销。
    Unavailable,
}

impl From<FfiInversePrepareState> for InversePrepareResult<InverseEntryMetadata> {
    fn from(state: FfiInversePrepareState) -> Self {
        match state {
            FfiInversePrepareState::Prepared { metadata } => Self::Prepared(metadata.into()),
            FfiInversePrepareState::Unchanged => Self::Unchanged,
            FfiInversePrepareState::Unavailable => Self::Unavailable,
        }
    }
}

/// 快照写操作成功结束后的结算结果枚举 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSnapshotFinalizeOutcome {
    /// 已按步骤核对并批量压入撤销栈；为空时表示未改动仓库。
    RecordedSnapshots {
        /// 批量记录的撤销条目列表。
        entries: Vec<FfiUndoEntry>,

        /// 被清空重做栈回收的回调标识。
        dropped_callback_ids: Vec<u64>,
    },

    /// 操作停在待解决冲突的合并或反转上，已将放弃该操作的反向记录压入撤销栈。
    StoppedOnConflict {
        /// 改写后最终生效的操作描述符。
        resolved_operation: FfiOperationDescriptor,

        /// 停下的进行中操作种类。
        aborted_operation: FfiRepositoryOperationState,

        /// 被清空重做栈回收的回调标识。
        dropped_callback_ids: Vec<u64>,
    },

    /// 无法安全还原，已清空撤销栈并记为不可撤销操作。
    Irreversible {
        /// 不可撤销操作描述符。
        operation: FfiOperationDescriptor,

        /// 被清空双栈回收的回调标识。
        dropped_callback_ids: Vec<u64>,
    },
}

/// 快照写操作失败停在冲突上时的结算结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSnapshotFailureOutcome {
    /// 停下的进行中操作种类。
    pub aborted_operation: FfiRepositoryOperationState,

    /// 被清空重做栈回收的回调标识。
    pub dropped_callback_ids: Vec<u64>,
}

/// 反向操作登记决策 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
#[allow(clippy::large_enum_variant)]
pub enum FfiInverseRecordOutcome {
    /// 确认有效，按条目登记到撤销栈。
    Record {
        /// 已登记的撤销条目。
        entry: FfiUndoEntry,

        /// 被回收的回调标识。
        dropped_callback_ids: Vec<u64>,
    },

    /// 未发生需要撤销的改动。
    Unchanged {
        /// 被退回的预分配回调标识。
        dropped_callback_ids: Vec<u64>,
    },

    /// 无法撤销，已清空撤销栈并标记不可撤销。
    Irreversible {
        /// 被回收的回调标识。
        dropped_callback_ids: Vec<u64>,
    },
}

/// 重做期间反向操作核对决策 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
#[allow(clippy::large_enum_variant)]
pub enum FfiInverseRedoOutcome {
    /// 确认有效，按新载荷压回撤销栈。
    Record {
        /// 新的撤销条目载荷。
        kind: FfiUndoEntryKind,

        /// 被淘汰的回调标识。
        dropped_callback_ids: Vec<u64>,
    },

    /// 未发生需要撤销的改动，条目退出重做栈。
    Unchanged {
        /// 被回收的回调标识。
        dropped_callback_ids: Vec<u64>,
    },

    /// 无法撤销，已清空撤销栈并标记不可撤销。
    Irreversible {
        /// 被回收的回调标识。
        dropped_callback_ids: Vec<u64>,
    },
}

/// 按快照记录撤销的写操作在执行过程中单独记下的一步 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiUndoStepMark {
    /// 这一步的结构化操作描述符。
    pub operation: FfiOperationDescriptor,

    /// 做完这一步后的仓库状态；读不到时为 `None`。
    pub state: Option<FfiRepositoryState>,

    /// 做完这一步时已移进废纸篓的项数。
    pub trashed_count: u64,
}

impl From<UndoStepMark> for FfiUndoStepMark {
    fn from(mark: UndoStepMark) -> Self {
        Self {
            operation: mark.operation.into(),
            state: mark.state.map(Into::into),
            trashed_count: mark.trashed_count as u64,
        }
    }
}

/// 用界面已经读到的结果粗略核对仓库状态。
#[uniffi::export]
pub fn ffi_undo_state_resembles(
    expected: FfiRepositoryState,
    status: FfiWorkingCopyStatus,
    peeled_references: Option<HashMap<String, String>>,
    stashes: Option<Vec<String>>,
) -> bool {
    let core_expected = RepositoryState::from(expected);
    let core_status = WorkingCopyStatus::from(status);

    state_resembles(
        &core_expected,
        &core_status,
        peeled_references.as_ref(),
        stashes.as_deref(),
    )
}

/// 分步记录器的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiUndoSteps {
    /// 底层线程安全分步记录器。
    inner: Arc<UndoSteps>,
}

#[uniffi::export]
impl FfiUndoSteps {
    /// 创建空的分步记录器。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(UndoSteps::new()),
        })
    }

    /// 返回当前已记录的中间步骤列表快照。
    pub fn marks(&self) -> Vec<FfiUndoStepMark> {
        self.inner.marks().into_iter().map(Into::into).collect()
    }

    /// 返回改写后的最后一步操作描述符（若有）。
    pub fn renamed_operation(&self) -> Option<FfiOperationDescriptor> {
        self.inner.renamed_operation().map(Into::into)
    }

    /// 返回最终生效的最后一步操作描述符。
    pub fn resolved_operation(
        &self,
        default_operation: FfiOperationDescriptor,
    ) -> FfiOperationDescriptor {
        self.inner
            .resolved_operation(&default_operation.into())
            .into()
    }

    /// 同步追加一条中间步骤记录。
    pub fn record_mark(
        &self,
        operation: FfiOperationDescriptor,
        state: Option<FfiRepositoryState>,
        trashed_count: u64,
    ) {
        self.inner.record_mark(
            operation.into(),
            state.map(Into::into),
            usize::try_from(trashed_count).unwrap_or(usize::MAX),
        );
    }

    /// 按实际结果改写最后一步的操作描述符。
    pub fn rename(&self, operation: FfiOperationDescriptor) {
        self.inner.rename(operation.into());
    }

    /// 把到此为止的改动捕获为指定操作描述符的一步。
    pub async fn mark(
        &self,
        operation: FfiOperationDescriptor,
        runner: Arc<FfiGitRunner>,
        cancel: Arc<FfiCancelToken>,
    ) {
        let steps = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_cancel = cancel.inner();
        let core_op = operation.into();

        let _ = runtime::spawn(async move {
            let state = spooky_core::undo::capture(&core_runner, core_cancel)
                .await
                .ok();
            let trashed_count = core_runner
                .trash_log()
                .map(|log| log.items().len())
                .unwrap_or(0);

            steps.record_mark(core_op, state, trashed_count);
        })
        .await;
    }
}

/// 单个仓库无头撤销与重做栈引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiRepositoryUndoEngine {
    /// 底层单仓库撤销栈引擎。
    inner: Arc<RepositoryUndoEngine>,
}

impl FfiRepositoryUndoEngine {
    /// 包装已有单仓库撤销栈引擎句柄。
    pub(crate) fn from_inner(inner: Arc<RepositoryUndoEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiRepositoryUndoEngine {
    /// 创建空的单仓库撤销栈引擎。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(RepositoryUndoEngine::new()),
        })
    }

    /// 订阅撤销栈更新事件，返回订阅句柄；已关闭时返回 `0`。
    pub fn subscribe(&self, sink: Box<dyn FfiUndoHistoryEventSink>) -> u64 {
        self.inner
            .subscribe(FfiUndoHistoryEventSinkAdapter::into_sink(sink))
    }

    /// 注销指定句柄对应的订阅回调。
    pub fn unsubscribe(&self, id: u64) {
        self.inner.unsubscribe(id);
    }

    /// 返回当前可撤销条目快照。
    pub fn undo_entries(&self) -> Vec<FfiUndoEntry> {
        self.inner
            .undo_entries()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回当前可重做条目快照。
    pub fn redo_entries(&self) -> Vec<FfiUndoEntry> {
        self.inner
            .redo_entries()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回当前不可撤销操作描述符（若有）。
    pub fn irreversible_operation(&self) -> Option<FfiOperationDescriptor> {
        self.inner.irreversible_operation().map(Into::into)
    }

    /// 是否存在可撤销条目。
    pub fn can_undo(&self) -> bool {
        self.inner.can_undo()
    }

    /// 是否存在可重做条目。
    pub fn can_redo(&self) -> bool {
        self.inner.can_redo()
    }

    /// 记下一次可撤销操作：压入撤销栈，清空重做栈并返回被永久丢弃的回调标识。
    pub fn record(&self, entry: FfiUndoEntry) -> Vec<u64> {
        self.inner.record(entry.into())
    }

    /// 批量记下多步可撤销操作。
    pub fn record_batches(&self, entries: Vec<FfiUndoEntry>) -> Vec<u64> {
        let core_entries = entries.into_iter().map(Into::into).collect();
        self.inner.record_batches(core_entries)
    }

    /// 记下一次不可撤销操作：清空双栈，返回被永久丢弃的回调标识。
    pub fn record_irreversible(&self, operation: FfiOperationDescriptor) -> Vec<u64> {
        self.inner.record_irreversible(operation.into())
    }

    /// 撤销完成：将指定记录从撤销栈移到重做栈。
    pub fn finish_undo(&self, id: String) -> bool {
        self.inner.finish_undo(&id)
    }

    /// 重做完成：从重做栈弹出指定记录，按需以新载荷压回撤销栈，返回被永久丢弃的旧回调标识。
    pub fn finish_redo(&self, id: String, new_kind: Option<FfiUndoEntryKind>) -> Vec<u64> {
        self.inner.finish_redo(&id, new_kind.map(Into::into))
    }

    /// 按仓库当前实时上下文计算 Undo 或 Redo 菜单项的结构化状态。
    pub fn menu_state(&self, redo: bool, ctx: FfiUndoAvailabilityContext) -> FfiUndoMenuState {
        let core_status: Option<WorkingCopyStatus> = ctx.status.map(Into::into);
        let core_refs = ctx.peeled_references;
        let core_stashes = ctx.stash_ids;

        let availability = UndoAvailabilityContext {
            is_remote: ctx.is_remote,
            is_connected: ctx.is_connected,
            has_interrupted_write: ctx.has_interrupted_write,
            has_user_write: ctx.has_user_write,
            is_refreshing: ctx.is_refreshing,
            in_progress_operation: ctx.in_progress_operation.map(Into::into),
            status: core_status.as_ref(),
            peeled_references: core_refs.as_ref(),
            stash_ids: core_stashes.as_deref(),
        };

        self.inner.menu_state(redo, &availability).into()
    }

    /// 一步核对反向操作准备结果与日志并登记到撤销栈，同时回收被丢弃或被拒绝的回调标识。
    pub fn confirm_and_record_inverse(
        &self,
        operation: FfiOperationDescriptor,
        prepared: FfiInversePrepareState,
        trash_log: Option<Arc<FfiTrashLog>>,
        push_log: Arc<FfiPushLog>,
        pushed_reference: Option<FfiPushedReferenceExpectation>,
    ) -> FfiInverseRecordOutcome {
        let core_trash = trash_log.as_ref().map(|log| log.inner());
        let core_push = push_log.inner();
        let core_pushed = pushed_reference.map(PushedReferenceExpectation::from);

        let (decision, dropped) = self.inner.confirm_and_record_inverse(
            operation.into(),
            prepared.into(),
            core_trash.as_ref(),
            &core_push,
            core_pushed.as_ref(),
        );

        match decision {
            InverseConfirmDecision::Record(entry) => FfiInverseRecordOutcome::Record {
                entry: entry.into(),
                dropped_callback_ids: dropped,
            },

            InverseConfirmDecision::Unchanged => FfiInverseRecordOutcome::Unchanged {
                dropped_callback_ids: dropped,
            },

            InverseConfirmDecision::Irreversible => FfiInverseRecordOutcome::Irreversible {
                dropped_callback_ids: dropped,
            },
        }
    }

    /// 一步核对重做期间的新反向操作准备结果与日志并完成 `finish_redo`。
    pub fn confirm_and_finish_redo_inverse(
        &self,
        id: String,
        operation: FfiOperationDescriptor,
        prepared: FfiInversePrepareState,
        trash_log: Option<Arc<FfiTrashLog>>,
        push_log: Arc<FfiPushLog>,
        pushed_reference: Option<FfiPushedReferenceExpectation>,
    ) -> FfiInverseRedoOutcome {
        let core_trash = trash_log.as_ref().map(|log| log.inner());
        let core_push = push_log.inner();
        let core_pushed = pushed_reference.map(PushedReferenceExpectation::from);

        let (decision, dropped) = self.inner.confirm_and_finish_redo_inverse(
            &id,
            operation.into(),
            prepared.into(),
            core_trash.as_ref(),
            &core_push,
            core_pushed.as_ref(),
        );

        match decision {
            InverseConfirmDecision::Record(kind) => FfiInverseRedoOutcome::Record {
                kind: kind.into(),
                dropped_callback_ids: dropped,
            },

            InverseConfirmDecision::Unchanged => FfiInverseRedoOutcome::Unchanged {
                dropped_callback_ids: dropped,
            },

            InverseConfirmDecision::Irreversible => FfiInverseRedoOutcome::Irreversible {
                dropped_callback_ids: dropped,
            },
        }
    }

    /// 结算一次按快照记录撤销的成功写操作。
    #[allow(clippy::too_many_arguments)]
    pub async fn finalize_snapshot_success(
        &self,
        runner: Arc<FfiGitRunner>,
        default_operation: FfiOperationDescriptor,
        target: Option<FfiActivityTarget>,
        asks_to_stash: bool,
        before: Option<FfiRepositoryState>,
        steps: Arc<FfiUndoSteps>,
        trashed: Vec<FfiTrashedItem>,
        conflict_callback_id: u64,
    ) -> FfiSnapshotFinalizeOutcome {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_default_op = default_operation.into();
        let core_target = target.map(Into::into);
        let core_before: Option<RepositoryState> = before.map(Into::into);
        let core_steps = Arc::clone(&steps.inner);
        let core_trashed: Vec<TrashedItem> = trashed.into_iter().map(Into::into).collect();

        let result = runtime::spawn(async move {
            engine
                .finalize_snapshot_success(
                    &core_runner,
                    core_default_op,
                    core_target,
                    asks_to_stash,
                    core_before,
                    &core_steps,
                    core_trashed,
                    move |_stopped_op| conflict_callback_id,
                )
                .await
        })
        .await;

        match result {
            Ok((SnapshotFinalizeOutcome::RecordedSnapshots(entries), dropped)) => {
                FfiSnapshotFinalizeOutcome::RecordedSnapshots {
                    entries: entries.into_iter().map(Into::into).collect(),
                    dropped_callback_ids: dropped,
                }
            }

            Ok((
                SnapshotFinalizeOutcome::StoppedOnConflict {
                    resolved_operation,
                    aborted_operation,
                },
                dropped,
            )) => FfiSnapshotFinalizeOutcome::StoppedOnConflict {
                resolved_operation: resolved_operation.into(),
                aborted_operation: aborted_operation.into(),
                dropped_callback_ids: dropped,
            },

            Ok((SnapshotFinalizeOutcome::Irreversible(operation), dropped)) => {
                FfiSnapshotFinalizeOutcome::Irreversible {
                    operation: operation.into(),
                    dropped_callback_ids: dropped,
                }
            }

            Err(_) => {
                let fallback_op = steps.inner.resolved_operation(
                    &spooky_core::engine::operation::OperationDescriptor::custom(""),
                );
                let dropped = self.inner.record_irreversible(fallback_op.clone());

                FfiSnapshotFinalizeOutcome::Irreversible {
                    operation: fallback_op.into(),
                    dropped_callback_ids: dropped,
                }
            }
        }
    }

    /// 结算一次失败的快照写操作：若停在合并或反转冲突上，则压入放弃冲突的反向记录。
    pub async fn finalize_snapshot_failure(
        &self,
        runner: Arc<FfiGitRunner>,
        default_operation: FfiOperationDescriptor,
        target: Option<FfiActivityTarget>,
        before_captured: bool,
        steps: Arc<FfiUndoSteps>,
        conflict_callback_id: u64,
    ) -> Option<FfiSnapshotFailureOutcome> {
        let engine = Arc::clone(&self.inner);
        let core_runner = runner.inner().clone();
        let core_default_op = default_operation.into();
        let core_target = target.map(Into::into);
        let core_steps = Arc::clone(&steps.inner);

        let result = runtime::spawn(async move {
            engine
                .finalize_snapshot_failure(
                    &core_runner,
                    core_default_op,
                    core_target,
                    before_captured,
                    &core_steps,
                    move |_stopped_op| conflict_callback_id,
                )
                .await
        })
        .await;

        result.ok().flatten().map(
            |(aborted_operation, dropped_callback_ids): (RepositoryOperationState, Vec<u64>)| {
                FfiSnapshotFailureOutcome {
                    aborted_operation: aborted_operation.into(),
                    dropped_callback_ids,
                }
            },
        )
    }
}
