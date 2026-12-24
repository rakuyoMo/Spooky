//! 无头撤销与重做栈状态机、仓库状态粗略核对、分步快照结算及跨关窗注册表。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::git::{GitRunner, PushLog, PushResult, TrashLog, TrashedItem};
use crate::runtime::CancelToken;
use crate::undo::RepositoryState;
use crate::working_copy::{
    RepositoryOperationState, StatusEntry, StatusEntryKind, WorkingCopyStatus,
};

use super::activity::ActivityTarget;
use super::operation::{OperationDescriptor, PostUndoEffect, UndoBlockedReason};
use super::wire::{EngineRepositoryLocation, generate_uuid_v4_upper};

/// 按快照记录撤销的写操作在执行过程中单独记下的一步。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoStepMark {
    /// 这一步的结构化操作描述符。
    pub operation: OperationDescriptor,

    /// 做完这一步后的仓库状态；读不到时为 `None`，整个操作按不能撤销处理。
    pub state: Option<RepositoryState>,

    /// 做完这一步时已移进废纸篓的项数：此前与本步的项落在对应区间内。
    pub trashed_count: usize,
}

/// 按快照记录撤销的写操作在执行中对撤销记录的说明：先做完的部分单独记一步，或改写最后一步的操作描述符。
#[derive(Debug, Default)]
pub struct UndoSteps {
    /// 单独记下的部分，按先后排列。
    marks: Mutex<Vec<UndoStepMark>>,

    /// 最后一步改写后的操作描述符；为空时沿用写操作本身的描述符。
    renamed: Mutex<Option<OperationDescriptor>>,
}

impl UndoSteps {
    /// 创建空的分步记录器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回当前已记录的中间步骤列表快照。
    pub fn marks(&self) -> Vec<UndoStepMark> {
        self.marks
            .lock()
            .expect("undo steps marks poisoned")
            .clone()
    }

    /// 返回改写后的最后一步操作描述符（若有）。
    pub fn renamed_operation(&self) -> Option<OperationDescriptor> {
        self.renamed
            .lock()
            .expect("undo steps renamed poisoned")
            .clone()
    }

    /// 返回最终生效的最后一步操作描述符：有改写时取改写值，否则沿用 `default_op`。
    pub fn resolved_operation(&self, default_op: &OperationDescriptor) -> OperationDescriptor {
        self.renamed_operation()
            .unwrap_or_else(|| default_op.clone())
    }

    /// 同步追加一条中间步骤记录，供无头测试与直接状态注入使用。
    pub fn record_mark(
        &self,
        operation: OperationDescriptor,
        state: Option<RepositoryState>,
        trashed_count: usize,
    ) {
        self.marks
            .lock()
            .expect("undo steps marks poisoned")
            .push(UndoStepMark {
                operation,
                state,
                trashed_count,
            });
    }

    /// 把到此为止的改动捕获为指定操作描述符的一步。
    pub async fn mark(&self, operation: OperationDescriptor, runner: &GitRunner) {
        let state = crate::undo::capture(runner, CancelToken::new()).await.ok();
        let trashed_count = runner.trash_log().map(|log| log.items().len()).unwrap_or(0);

        self.record_mark(operation, state, trashed_count);
    }

    /// 按实际结果改写最后一步的操作描述符。
    pub fn rename(&self, operation: OperationDescriptor) {
        *self.renamed.lock().expect("undo steps renamed poisoned") = Some(operation);
    }
}

/// Edit 菜单里 Undo 或 Redo 一项的纯值状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoMenuState {
    /// 栈里没有操作。
    Empty,

    /// 上一个写操作不能撤销，菜单项禁用并显示它的结构化操作描述符。
    Irreversible(OperationDescriptor),

    /// 可以撤销或重做，菜单项启用并显示它的结构化操作描述符。
    Available(OperationDescriptor),

    /// 栈顶有记录但此刻不能执行，菜单项禁用并附结构化阻塞原因。
    Blocked {
        /// 栈顶操作描述符。
        operation: OperationDescriptor,

        /// 结构化阻塞原因。
        reason: UndoBlockedReason,
    },
}

/// 撤销历史栈的增量变化事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoHistoryEvent {
    /// 撤销栈、重做栈计数或不可撤销操作发生变更。
    Updated {
        /// 当前可撤销条目数。
        undo_count: usize,

        /// 当前可重做条目数。
        redo_count: usize,

        /// 上一个不可撤销操作描述符（若有）。
        irreversible_operation: Option<OperationDescriptor>,
    },
}

/// 反向操作核对推送新建远端引用的预期描述。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PushedReferenceExpectation {
    /// 目标远端名称。
    pub remote: String,

    /// 目标完整引用名称（如 `refs/heads/feature`）。
    pub reference: String,
}

/// 撤销栈条目携带的执行载荷种类。
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum UndoEntryKind {
    /// 操作前后仓库状态快照及移进废纸篓的条目。
    Snapshot {
        /// 操作前仓库状态。
        before: RepositoryState,

        /// 操作后仓库状态。
        after: RepositoryState,

        /// 本步移进废纸篓的文件列表。
        trashed: Vec<TrashedItem>,
    },

    /// 操作自带的反向操作句柄与元数据（宿主闭包由 `callback_id` 索引）。
    Inverse {
        /// 宿主侧关联闭包表的回调标识。
        callback_id: u64,

        /// 撤销要连接远端时记在 Activity 的 Remote 页的对象。
        target: Option<ActivityTarget>,

        /// 撤销放弃的进行中操作（如停在冲突上的合并或反转）。
        aborted_operation: Option<RepositoryOperationState>,

        /// 撤销成功后需执行的窗口状态调整。
        after_undo: Option<PostUndoEffect>,

        /// 重做成功后需执行的窗口状态调整。
        after_redo: Option<PostUndoEffect>,

        /// 原操作移进废纸篓的文件列表。
        trashed: Vec<TrashedItem>,
    },
}

impl UndoEntryKind {
    /// 若条目属于 `Inverse` 则返回关联回调标识。
    pub const fn callback_id(&self) -> Option<u64> {
        match self {
            Self::Snapshot { .. } => None,
            Self::Inverse { callback_id, .. } => Some(*callback_id),
        }
    }
}

/// 单个仓库撤销或重做栈中的一条记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    /// 稳定标识，用于在撤销栈与重做栈之间转移同一项。
    pub id: String,

    /// 结构化操作描述符。
    pub operation: OperationDescriptor,

    /// 撤销与重做的执行方式。
    pub kind: UndoEntryKind,

    /// 撤销时工作区有已跟踪改动是否先询问储藏。
    pub asks_to_stash: bool,
}

impl UndoEntry {
    /// 构造快照类型的撤销记录。
    pub fn snapshot(
        operation: OperationDescriptor,
        before: RepositoryState,
        after: RepositoryState,
        trashed: Vec<TrashedItem>,
        asks_to_stash: bool,
    ) -> Self {
        Self {
            id: generate_uuid_v4_upper(),
            operation,
            kind: UndoEntryKind::Snapshot {
                before,
                after,
                trashed,
            },
            asks_to_stash,
        }
    }

    /// 构造反向操作类型的撤销记录。
    pub fn inverse(
        operation: OperationDescriptor,
        callback_id: u64,
        target: Option<ActivityTarget>,
        aborted_operation: Option<RepositoryOperationState>,
        after_undo: Option<PostUndoEffect>,
        after_redo: Option<PostUndoEffect>,
        trashed: Vec<TrashedItem>,
    ) -> Self {
        Self {
            id: generate_uuid_v4_upper(),
            operation,
            kind: UndoEntryKind::Inverse {
                callback_id,
                target,
                aborted_operation,
                after_undo,
                after_redo,
                trashed,
            },
            asks_to_stash: false,
        }
    }
}

/// 判定撤销或重做菜单状态所需的仓库实时上下文。
#[derive(Debug, Clone)]
pub struct UndoAvailabilityContext<'a> {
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
    pub in_progress_operation: Option<RepositoryOperationState>,

    /// 最近一次读取的工作区状态。
    pub status: Option<&'a WorkingCopyStatus>,

    /// 剥离附注标签后的引用快照（为空时不比较引用）。
    pub peeled_references: Option<&'a HashMap<String, String>>,

    /// 储藏提交哈希列表（从新到旧；为空时不比较储藏）。
    pub stash_ids: Option<&'a [String]>,
}

/// 快照写操作成功结束后的结算结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotFinalizeOutcome {
    /// 已按步骤核对并批量压入撤销栈；为空时表示未改动仓库。
    RecordedSnapshots(Vec<UndoEntry>),

    /// 操作停在待解决冲突的合并或反转上，已将放弃该操作的反向记录压入撤销栈。
    StoppedOnConflict {
        /// 改写后最终生效的操作描述符。
        resolved_operation: OperationDescriptor,

        /// 停下的进行中操作种类。
        aborted_operation: RepositoryOperationState,
    },

    /// 无法安全还原，已清空撤销栈并记为不可撤销操作。
    Irreversible(OperationDescriptor),
}

/// 与接口规格保持一致的结果别名。
pub type SnapshotFinalizeResult = SnapshotFinalizeOutcome;

/// 在原操作之前执行反向操作准备步骤的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InversePrepareResult<M> {
    /// 读出了反向操作元数据。
    Prepared(M),

    /// 这次操作不改动要撤销的内容。
    Unchanged,

    /// 准备失败，这次操作无法撤销。
    Unavailable,
}

/// 原操作结束后结合废纸篓日志与推送日志得出的登记决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InverseConfirmDecision<M> {
    /// 确认有效，按元数据登记到撤销栈。
    Record(M),

    /// 未发生需要撤销的改动，不改动现有撤销栈（或重做后不再压回）。
    Unchanged,

    /// 无法撤销，清空撤销栈并标记不可撤销。
    Irreversible,
}

/// 构造反向操作撤销记录所需的纯值元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InverseEntryMetadata {
    /// 宿主侧关联闭包表的回调标识。
    pub callback_id: u64,

    /// 撤销要连接远端时记在 Activity 的 Remote 页的对象。
    pub target: Option<ActivityTarget>,

    /// 撤销放弃的进行中操作。
    pub aborted_operation: Option<RepositoryOperationState>,

    /// 撤销成功后需执行的窗口状态调整。
    pub after_undo: Option<PostUndoEffect>,

    /// 重做成功后需执行的窗口状态调整。
    pub after_redo: Option<PostUndoEffect>,

    /// 撤销时工作区有已跟踪改动是否先询问储藏。
    pub asks_to_stash: bool,
}

/// 用界面已经读到的结果粗略核对仓库状态：HEAD、文件条目、引用与储藏一致才返回 `true`。
pub fn state_resembles(
    expected: &RepositoryState,
    status: &WorkingCopyStatus,
    peeled_references: Option<&HashMap<String, String>>,
    stashes: Option<&[String]>,
) -> bool {
    let head_branch = status
        .branch
        .head
        .as_ref()
        .map(|head| format!("refs/heads/{head}"));

    if head_branch != expected.head_branch || status.branch.oid != expected.head {
        return false;
    }

    if !listed_entries_match(&status.entries, &expected.entries) {
        return false;
    }

    if let Some(refs) = peeled_references
        && (refs.len() != expected.peeled_references.len()
            || refs
                .iter()
                .any(|(key, value)| expected.peeled_references.get(key) != Some(value)))
    {
        return false;
    }

    if let Some(stash_ids) = stashes
        && (stash_ids.len() != expected.stashes.len()
            || stash_ids
                .iter()
                .zip(expected.stashes.iter())
                .any(|(actual, recorded)| actual != &recorded.id))
    {
        return false;
    }

    true
}

/// 核对反向操作准备结果、废纸篓日志与推送日志，决定登记、忽略还是按不可撤销处理。
pub fn confirm_prepared_inverse<M>(
    prepared: InversePrepareResult<M>,
    trash_log: Option<&TrashLog>,
    push_log: &PushLog,
    pushed_reference: Option<&PushedReferenceExpectation>,
) -> InverseConfirmDecision<M> {
    match prepared {
        InversePrepareResult::Unavailable => InverseConfirmDecision::Irreversible,
        InversePrepareResult::Unchanged => InverseConfirmDecision::Unchanged,
        InversePrepareResult::Prepared(meta) => {
            if let Some(log) = trash_log
                && log.items().iter().any(|item| item.location.is_none())
            {
                return InverseConfirmDecision::Irreversible;
            }

            if let Some(pushed) = pushed_reference {
                match push_log.result_of(&pushed.reference, &pushed.remote) {
                    Some(PushResult::Created) => InverseConfirmDecision::Record(meta),
                    Some(PushResult::UpToDate) => InverseConfirmDecision::Unchanged,
                    Some(PushResult::Updated) | None => InverseConfirmDecision::Irreversible,
                }
            } else {
                InverseConfirmDecision::Record(meta)
            }
        }
    }
}

/// 单个仓库撤销栈变更事件订阅回调类型。
pub type UndoHistorySink = Arc<dyn Fn(UndoHistoryEvent) + Send + Sync>;

/// 跨仓库撤销历史事件订阅回调类型。
pub type UndoRegistrySink = Arc<dyn Fn(EngineRepositoryLocation, UndoHistoryEvent) + Send + Sync>;

/// 单仓库撤销栈内部受互斥锁保护的可变状态。
struct RepositoryUndoState {
    /// 可撤销的操作，最近的在最后。
    undo_entries: Vec<UndoEntry>,

    /// 已撤销、可重做的操作，最近撤销的在最后。
    redo_entries: Vec<UndoEntry>,

    /// 上一个写操作不可撤销时的结构化操作描述符；记下新的可撤销操作后清除。
    irreversible_operation: Option<OperationDescriptor>,

    /// 订阅者自增句柄计数。
    next_subscriber_id: u64,

    /// 是否已关闭。
    closed: bool,

    /// 活跃状态监听回调表。
    subscribers: HashMap<u64, UndoHistorySink>,
}

impl Default for RepositoryUndoState {
    fn default() -> Self {
        Self {
            undo_entries: Vec::new(),
            redo_entries: Vec::new(),
            irreversible_operation: None,
            next_subscriber_id: 1,
            closed: false,
            subscribers: HashMap::new(),
        }
    }
}

impl RepositoryUndoState {
    /// 拷贝最新事件与活跃订阅者列表，供释放锁后派发。
    fn prepare_notify(&self) -> Option<(UndoHistoryEvent, Vec<UndoHistorySink>)> {
        if self.closed || self.subscribers.is_empty() {
            return None;
        }

        let event = UndoHistoryEvent::Updated {
            undo_count: self.undo_entries.len(),
            redo_count: self.redo_entries.len(),
            irreversible_operation: self.irreversible_operation.clone(),
        };
        let sinks = self.subscribers.values().cloned().collect();
        Some((event, sinks))
    }
}

/// 单个仓库的无头撤销与重做栈引擎：线程安全，持锁绝不派发外部回调。
pub struct RepositoryUndoEngine {
    /// 受互斥锁保护的栈与订阅状态。
    state: Mutex<RepositoryUndoState>,
}

impl Default for RepositoryUndoEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl RepositoryUndoEngine {
    /// 创建空的单仓库撤销栈引擎。
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RepositoryUndoState::default()),
        }
    }

    /// 订阅撤销栈更新事件，返回订阅句柄；已关闭时返回 `0`。
    pub fn subscribe(&self, sink: UndoHistorySink) -> u64 {
        let mut guard = self.state.lock().expect("undo history lock poisoned");

        if guard.closed {
            return 0;
        }

        let id = guard.next_subscriber_id;
        guard.next_subscriber_id = guard.next_subscriber_id.saturating_add(1);
        guard.subscribers.insert(id, sink);
        id
    }

    /// 注销指定句柄对应的订阅回调。
    pub fn unsubscribe(&self, id: u64) {
        if id == 0 {
            return;
        }

        let mut guard = self.state.lock().expect("undo history lock poisoned");
        guard.subscribers.remove(&id);
    }

    /// 返回当前可撤销条目快照。
    pub fn undo_entries(&self) -> Vec<UndoEntry> {
        self.state
            .lock()
            .expect("undo history lock poisoned")
            .undo_entries
            .clone()
    }

    /// 返回当前可重做条目快照。
    pub fn redo_entries(&self) -> Vec<UndoEntry> {
        self.state
            .lock()
            .expect("undo history lock poisoned")
            .redo_entries
            .clone()
    }

    /// 返回当前不可撤销操作描述符（若有）。
    pub fn irreversible_operation(&self) -> Option<OperationDescriptor> {
        self.state
            .lock()
            .expect("undo history lock poisoned")
            .irreversible_operation
            .clone()
    }

    /// 是否存在可撤销条目。
    pub fn can_undo(&self) -> bool {
        !self
            .state
            .lock()
            .expect("undo history lock poisoned")
            .undo_entries
            .is_empty()
    }

    /// 是否存在可重做条目。
    pub fn can_redo(&self) -> bool {
        !self
            .state
            .lock()
            .expect("undo history lock poisoned")
            .redo_entries
            .is_empty()
    }

    /// 记下一次可撤销操作：压入撤销栈，清空重做栈并返回被永久丢弃的 `Inverse` 回调标识。
    pub fn record(&self, entry: UndoEntry) -> Vec<u64> {
        let (dropped, pending) = {
            let mut guard = self.state.lock().expect("undo history lock poisoned");
            guard.undo_entries.push(entry);
            let dropped = drain_callback_ids(&mut guard.redo_entries);
            guard.irreversible_operation = None;
            (dropped, guard.prepare_notify())
        };

        dispatch_undo_notify(pending);
        dropped
    }

    /// 批量记下多步可撤销操作；`entries` 为空时不改动撤销栈与重做栈也不发通知。
    pub fn record_batches(&self, entries: Vec<UndoEntry>) -> Vec<u64> {
        if entries.is_empty() {
            return Vec::new();
        }

        let (dropped, pending) = {
            let mut guard = self.state.lock().expect("undo history lock poisoned");
            guard.undo_entries.extend(entries);
            let dropped = drain_callback_ids(&mut guard.redo_entries);
            guard.irreversible_operation = None;
            (dropped, guard.prepare_notify())
        };

        dispatch_undo_notify(pending);
        dropped
    }

    /// 记下一次不可撤销操作：清空双栈，返回被永久丢弃的 `Inverse` 回调标识。
    pub fn record_irreversible(&self, operation: OperationDescriptor) -> Vec<u64> {
        let (dropped, pending) = {
            let mut guard = self.state.lock().expect("undo history lock poisoned");
            let mut dropped = drain_callback_ids(&mut guard.undo_entries);
            dropped.extend(drain_callback_ids(&mut guard.redo_entries));
            guard.irreversible_operation = Some(operation);
            (dropped, guard.prepare_notify())
        };

        dispatch_undo_notify(pending);
        dropped
    }

    /// 撤销完成：将指定记录从撤销栈移到重做栈。
    pub fn finish_undo(&self, id: &str) -> bool {
        let (moved, pending) = {
            let mut guard = self.state.lock().expect("undo history lock poisoned");

            let Some(index) = guard.undo_entries.iter().rposition(|entry| entry.id == id) else {
                return false;
            };

            let entry = guard.undo_entries.remove(index);
            guard.redo_entries.push(entry);
            (true, guard.prepare_notify())
        };

        dispatch_undo_notify(pending);
        moved
    }

    /// 重做完成：从重做栈弹出指定记录，按需以新 `UndoEntryKind` 压回撤销栈，返回被永久丢弃的旧回调标识。
    pub fn finish_redo(&self, id: &str, new_kind: Option<UndoEntryKind>) -> Vec<u64> {
        let (dropped, pending) = {
            let mut guard = self.state.lock().expect("undo history lock poisoned");

            let Some(index) = guard.redo_entries.iter().rposition(|entry| entry.id == id) else {
                return Vec::new();
            };

            let redone = guard.redo_entries.remove(index);
            let old_callback_id = redone.kind.callback_id();
            let mut dropped = Vec::new();

            match new_kind {
                Some(kind) => {
                    if let Some(old_id) = old_callback_id
                        && kind.callback_id() != Some(old_id)
                    {
                        dropped.push(old_id);
                    }

                    guard.undo_entries.push(UndoEntry {
                        id: generate_uuid_v4_upper(),
                        operation: redone.operation,
                        kind,
                        asks_to_stash: redone.asks_to_stash,
                    });
                }

                None => {
                    if let Some(old_id) = old_callback_id {
                        dropped.push(old_id);
                    }
                }
            }

            (dropped, guard.prepare_notify())
        };

        dispatch_undo_notify(pending);
        dropped
    }

    /// 按仓库当前实时上下文计算 Undo 或 Redo 菜单项的结构化状态。
    pub fn menu_state(&self, redo: bool, ctx: &UndoAvailabilityContext<'_>) -> UndoMenuState {
        let (top_entry, irreversible_op) = {
            let guard = self.state.lock().expect("undo history lock poisoned");
            let entries = if redo {
                &guard.redo_entries
            } else {
                &guard.undo_entries
            };

            (
                entries.last().cloned(),
                guard.irreversible_operation.clone(),
            )
        };

        let Some(top) = top_entry else {
            return if !redo && let Some(op) = irreversible_op {
                UndoMenuState::Irreversible(op)
            } else {
                UndoMenuState::Empty
            };
        };

        // 撤销放弃的正是仓库停着的那个操作时，进行中的操作不挡住它。
        let aborted = if !redo {
            match &top.kind {
                UndoEntryKind::Inverse {
                    aborted_operation, ..
                } => *aborted_operation,
                UndoEntryKind::Snapshot { .. } => None,
            }
        } else {
            None
        };

        let busy = ctx.has_user_write
            || (ctx.in_progress_operation.is_some() && ctx.in_progress_operation != aborted);

        if busy {
            return UndoMenuState::Blocked {
                operation: top.operation,
                reason: UndoBlockedReason::Busy,
            };
        }

        if ctx.is_remote && (!ctx.is_connected || ctx.has_interrupted_write) {
            return UndoMenuState::Blocked {
                operation: top.operation,
                reason: UndoBlockedReason::Disconnected,
            };
        }

        let (before, after) = match &top.kind {
            UndoEntryKind::Inverse { .. } => return UndoMenuState::Available(top.operation),
            UndoEntryKind::Snapshot { before, after, .. } => (before, after),
        };

        let expected = if redo { before } else { after };
        let matches = ctx.status.is_some_and(|status| {
            state_resembles(expected, status, ctx.peeled_references, ctx.stash_ids)
        });

        if matches {
            UndoMenuState::Available(top.operation)
        } else {
            UndoMenuState::Blocked {
                operation: top.operation,
                reason: if ctx.is_refreshing {
                    UndoBlockedReason::Busy
                } else {
                    UndoBlockedReason::Changed
                },
            }
        }
    }

    /// 结算一次按快照记录撤销的成功写操作：单次异步调用完成状态捕获、废纸篓检查、分步切分与 `can_restore` 核对。
    #[allow(clippy::too_many_arguments)]
    pub async fn finalize_snapshot_success(
        &self,
        runner: &GitRunner,
        default_operation: OperationDescriptor,
        target: Option<ActivityTarget>,
        asks_to_stash: bool,
        before: Option<RepositoryState>,
        steps: &UndoSteps,
        trashed: Vec<TrashedItem>,
        allocate_conflict_callback_id: impl FnOnce(RepositoryOperationState) -> u64,
    ) -> (SnapshotFinalizeResult, Vec<u64>) {
        let resolved_op = steps.resolved_operation(&default_operation);

        let Some(before) = before else {
            let dropped = self.record_irreversible(resolved_op.clone());
            return (SnapshotFinalizeOutcome::Irreversible(resolved_op), dropped);
        };

        let cancel = CancelToken::new();

        let after = match crate::undo::capture(runner, cancel.clone()).await {
            Ok(state) => state,

            Err(_) => {
                if steps.marks().is_empty()
                    && let Ok(Some(stopped_op)) =
                        crate::undo::stopped_operation(runner, cancel).await
                {
                    let cb_id = allocate_conflict_callback_id(stopped_op);
                    let entry = UndoEntry::inverse(
                        resolved_op.clone(),
                        cb_id,
                        target,
                        Some(stopped_op),
                        None,
                        None,
                        Vec::new(),
                    );
                    let dropped = self.record(entry);

                    return (
                        SnapshotFinalizeOutcome::StoppedOnConflict {
                            resolved_operation: resolved_op,
                            aborted_operation: stopped_op,
                        },
                        dropped,
                    );
                }

                let dropped = self.record_irreversible(resolved_op.clone());
                return (SnapshotFinalizeOutcome::Irreversible(resolved_op), dropped);
            }
        };

        if trashed.iter().any(|item| item.location.is_none()) {
            let dropped = self.record_irreversible(resolved_op.clone());
            return (SnapshotFinalizeOutcome::Irreversible(resolved_op), dropped);
        }

        let marks = steps.marks();
        let mut middle = Vec::with_capacity(marks.len());
        let mut operations = Vec::with_capacity(marks.len() + 1);
        let mut bounds = Vec::with_capacity(marks.len() + 2);
        bounds.push(0usize);

        let mut prev_bound = 0usize;

        for mark in marks {
            let Some(state) = mark.state else {
                let dropped = self.record_irreversible(resolved_op.clone());
                return (SnapshotFinalizeOutcome::Irreversible(resolved_op), dropped);
            };

            if mark.trashed_count > trashed.len() || mark.trashed_count < prev_bound {
                let dropped = self.record_irreversible(resolved_op.clone());
                return (SnapshotFinalizeOutcome::Irreversible(resolved_op), dropped);
            }

            prev_bound = mark.trashed_count;
            middle.push(state);
            operations.push(mark.operation);
            bounds.push(mark.trashed_count);
        }

        operations.push(resolved_op.clone());
        bounds.push(trashed.len());

        let mut states = Vec::with_capacity(middle.len() + 2);
        states.push(before);
        states.extend(middle);
        states.push(after);

        let mut entries = Vec::new();
        let total_steps = operations.len();

        for index in 0..total_steps {
            if states[index] == states[index + 1] {
                continue;
            }

            let items = trashed[bounds[index]..bounds[index + 1]].to_vec();
            let restorable = crate::undo::can_restore(
                runner,
                &states[index],
                &states[index + 1],
                &items,
                cancel.clone(),
            )
            .await
            .unwrap_or(false);

            if !restorable {
                let dropped = self.record_irreversible(resolved_op.clone());
                return (SnapshotFinalizeOutcome::Irreversible(resolved_op), dropped);
            }

            entries.push(UndoEntry::snapshot(
                operations[index].clone(),
                states[index].clone(),
                states[index + 1].clone(),
                items,
                asks_to_stash && index + 1 == total_steps,
            ));
        }

        let dropped = self.record_batches(entries.clone());
        (SnapshotFinalizeOutcome::RecordedSnapshots(entries), dropped)
    }

    /// 结算一次失败的快照写操作：若停在合并或反转冲突上，则压入放弃冲突的反向记录。
    pub async fn finalize_snapshot_failure(
        &self,
        runner: &GitRunner,
        default_operation: OperationDescriptor,
        target: Option<ActivityTarget>,
        before_captured: bool,
        steps: &UndoSteps,
        allocate_conflict_callback_id: impl FnOnce(RepositoryOperationState) -> u64,
    ) -> Option<(RepositoryOperationState, Vec<u64>)> {
        if !before_captured {
            return None;
        }

        let Ok(Some(stopped_op)) = crate::undo::stopped_operation(runner, CancelToken::new()).await
        else {
            return None;
        };

        let resolved_op = steps.resolved_operation(&default_operation);
        let cb_id = allocate_conflict_callback_id(stopped_op);
        let entry = UndoEntry::inverse(
            resolved_op,
            cb_id,
            target,
            Some(stopped_op),
            None,
            None,
            Vec::new(),
        );
        let dropped = self.record(entry);
        Some((stopped_op, dropped))
    }

    /// 一步核对反向操作准备结果与日志并登记到撤销栈，同时回收被丢弃或被拒绝的回调标识。
    pub fn confirm_and_record_inverse(
        &self,
        operation: OperationDescriptor,
        prepared: InversePrepareResult<InverseEntryMetadata>,
        trash_log: Option<&TrashLog>,
        push_log: &PushLog,
        pushed_reference: Option<&PushedReferenceExpectation>,
    ) -> (InverseConfirmDecision<UndoEntry>, Vec<u64>) {
        let prepared_callback_id = match &prepared {
            InversePrepareResult::Prepared(meta) => Some(meta.callback_id),
            InversePrepareResult::Unchanged | InversePrepareResult::Unavailable => None,
        };

        match confirm_prepared_inverse(prepared, trash_log, push_log, pushed_reference) {
            InverseConfirmDecision::Record(meta) => {
                let trashed = trash_log.map(TrashLog::items).unwrap_or_default();
                let entry = UndoEntry {
                    id: generate_uuid_v4_upper(),
                    operation,
                    kind: UndoEntryKind::Inverse {
                        callback_id: meta.callback_id,
                        target: meta.target,
                        aborted_operation: meta.aborted_operation,
                        after_undo: meta.after_undo,
                        after_redo: meta.after_redo,
                        trashed,
                    },
                    asks_to_stash: meta.asks_to_stash,
                };
                let dropped = self.record(entry.clone());
                (InverseConfirmDecision::Record(entry), dropped)
            }

            InverseConfirmDecision::Unchanged => {
                let dropped = prepared_callback_id.into_iter().collect();
                (InverseConfirmDecision::Unchanged, dropped)
            }

            InverseConfirmDecision::Irreversible => {
                let mut dropped = self.record_irreversible(operation);

                if let Some(unused_id) = prepared_callback_id {
                    dropped.push(unused_id);
                }

                (InverseConfirmDecision::Irreversible, dropped)
            }
        }
    }

    /// 一步核对重做期间的新反向操作准备结果与日志并完成 `finish_redo`，回收被淘汰的回调标识。
    pub fn confirm_and_finish_redo_inverse(
        &self,
        id: &str,
        operation: OperationDescriptor,
        prepared: InversePrepareResult<InverseEntryMetadata>,
        trash_log: Option<&TrashLog>,
        push_log: &PushLog,
        pushed_reference: Option<&PushedReferenceExpectation>,
    ) -> (InverseConfirmDecision<UndoEntryKind>, Vec<u64>) {
        let prepared_callback_id = match &prepared {
            InversePrepareResult::Prepared(meta) => Some(meta.callback_id),
            InversePrepareResult::Unchanged | InversePrepareResult::Unavailable => None,
        };

        match confirm_prepared_inverse(prepared, trash_log, push_log, pushed_reference) {
            InverseConfirmDecision::Record(meta) => {
                let trashed = trash_log.map(TrashLog::items).unwrap_or_default();
                let kind = UndoEntryKind::Inverse {
                    callback_id: meta.callback_id,
                    target: meta.target,
                    aborted_operation: meta.aborted_operation,
                    after_undo: meta.after_undo,
                    after_redo: meta.after_redo,
                    trashed,
                };
                let dropped = self.finish_redo(id, Some(kind.clone()));
                (InverseConfirmDecision::Record(kind), dropped)
            }

            InverseConfirmDecision::Unchanged => {
                let mut dropped = self.finish_redo(id, None);

                if let Some(unused_id) = prepared_callback_id {
                    dropped.push(unused_id);
                }

                (InverseConfirmDecision::Unchanged, dropped)
            }

            InverseConfirmDecision::Irreversible => {
                let mut dropped = self.record_irreversible(operation);

                if let Some(unused_id) = prepared_callback_id {
                    dropped.push(unused_id);
                }

                (InverseConfirmDecision::Irreversible, dropped)
            }
        }
    }

    /// 关闭撤销栈引擎并清空全部订阅者。
    pub fn close(&self) {
        let mut guard = self.state.lock().expect("undo history lock poisoned");
        guard.closed = true;
        guard.subscribers.clear();
    }
}

/// 跨关窗按仓库位置保留的撤销栈注册表。
pub struct UndoHistoryRegistry {
    /// 按仓库位置索引的单仓库撤销栈表。
    histories: Mutex<HashMap<EngineRepositoryLocation, Arc<RepositoryUndoEngine>>>,

    /// 注册表事件订阅状态表。
    subscribers: Arc<Mutex<RegistrySubscribers>>,
}

/// 注册表内部受互斥锁保护的订阅者表。
struct RegistrySubscribers {
    /// 订阅者自增句柄计数。
    next_id: u64,

    /// 是否已关闭。
    closed: bool,

    /// 跨仓库事件监听器映射。
    sinks: HashMap<u64, UndoRegistrySink>,
}

impl Default for RegistrySubscribers {
    fn default() -> Self {
        Self {
            next_id: 1,
            closed: false,
            sinks: HashMap::new(),
        }
    }
}

impl Default for UndoHistoryRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoHistoryRegistry {
    /// 创建跨关窗撤销栈注册表。
    pub fn new() -> Self {
        Self {
            histories: Mutex::new(HashMap::new()),
            subscribers: Arc::new(Mutex::new(RegistrySubscribers::default())),
        }
    }

    /// 订阅任意仓库撤销栈的更新事件，返回句柄；注册表已关闭时返回 `0`。
    pub fn subscribe(&self, sink: UndoRegistrySink) -> u64 {
        let mut guard = self
            .subscribers
            .lock()
            .expect("undo registry subscribers poisoned");

        if guard.closed {
            return 0;
        }

        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        guard.sinks.insert(id, sink);
        id
    }

    /// 注销指定句柄对应的跨仓库监听器。
    pub fn unsubscribe(&self, id: u64) {
        if id == 0 {
            return;
        }

        let mut guard = self
            .subscribers
            .lock()
            .expect("undo registry subscribers poisoned");
        guard.sinks.remove(&id);
    }

    /// 获取或创建指定仓库的撤销栈实例（跨关窗保留），并自动挂接事件转发到注册表监听器。
    pub fn for_repository(&self, location: &EngineRepositoryLocation) -> Arc<RepositoryUndoEngine> {
        let mut guard = self.histories.lock().expect("undo histories lock poisoned");

        if let Some(existing) = guard.get(location) {
            return Arc::clone(existing);
        }

        let engine = Arc::new(RepositoryUndoEngine::new());
        let loc_for_cb = location.clone();
        let subs_weak = Arc::downgrade(&self.subscribers);

        engine.subscribe(Arc::new(move |event| {
            let Some(subs_arc) = subs_weak.upgrade() else {
                return;
            };

            let sinks: Vec<UndoRegistrySink> = {
                let sub_guard = subs_arc.lock().expect("undo registry subscribers poisoned");

                if sub_guard.closed || sub_guard.sinks.is_empty() {
                    return;
                }

                sub_guard.sinks.values().cloned().collect()
            };

            for sink in sinks {
                sink(loc_for_cb.clone(), event.clone());
            }
        }));

        guard.insert(location.clone(), Arc::clone(&engine));
        engine
    }

    /// 关闭注册表、全部已创建的仓库撤销栈以及事件订阅表。
    pub fn close(&self) {
        let engines: Vec<Arc<RepositoryUndoEngine>> = {
            let guard = self.histories.lock().expect("undo histories lock poisoned");
            guard.values().cloned().collect()
        };

        for engine in engines {
            engine.close();
        }

        let mut sub_guard = self
            .subscribers
            .lock()
            .expect("undo registry subscribers poisoned");
        sub_guard.closed = true;
        sub_guard.sinks.clear();
    }
}

/// 排空栈中的条目并收集全部 `Inverse` 携带的回调标识。
fn drain_callback_ids(entries: &mut Vec<UndoEntry>) -> Vec<u64> {
    let mut ids = Vec::new();

    for entry in entries.drain(..) {
        if let Some(id) = entry.kind.callback_id() {
            ids.push(id);
        }
    }

    ids
}

/// 在释放互斥锁后向全部订阅者派发撤销历史变更事件。
fn dispatch_undo_notify(pending: Option<(UndoHistoryEvent, Vec<UndoHistorySink>)>) {
    let Some((event, sinks)) = pending else {
        return;
    };

    for sink in sinks {
        sink(event.clone());
    }
}

/// 界面读到的状态条目与快照记录条目是否一致；目录折叠条目与逐文件未跟踪条目视为覆盖匹配。
fn listed_entries_match(listed: &[StatusEntry], recorded: &[StatusEntry]) -> bool {
    let listed_non_untracked = listed
        .iter()
        .filter(|entry| entry.kind != StatusEntryKind::Untracked);
    let recorded_non_untracked = recorded
        .iter()
        .filter(|entry| entry.kind != StatusEntryKind::Untracked);

    if !listed_non_untracked.eq(recorded_non_untracked) {
        return false;
    }

    let listed_paths: HashSet<&str> = listed
        .iter()
        .filter(|entry| entry.kind == StatusEntryKind::Untracked)
        .map(|entry| entry.path.as_str())
        .collect();

    let mut covered: HashSet<&str> = HashSet::with_capacity(listed_paths.len());

    for file in recorded
        .iter()
        .filter(|entry| entry.kind == StatusEntryKind::Untracked)
    {
        let Some(matched) = covering_path(&file.path, &listed_paths) else {
            return false;
        };

        covered.insert(matched);
    }

    covered == listed_paths
}

/// 在界面条目路径集合中查找覆盖给定未跟踪文件路径的文件自身或逐级上层目录条目（如 `"a/"`、`"a/b/"`）。
fn covering_path<'a>(path: &'a str, listed_paths: &HashSet<&'a str>) -> Option<&'a str> {
    if let Some(&exact) = listed_paths.get(path) {
        return Some(exact);
    }

    for (idx, byte) in path.bytes().enumerate() {
        if byte == b'/' {
            let directory = &path[..=idx];

            if let Some(&matched) = listed_paths.get(directory) {
                return Some(matched);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::git::PushLogEntry;
    use crate::git::test_support::TempGitRepo;
    use crate::runtime;
    use crate::undo::StashRecord;
    use crate::working_copy::{BranchStatus, FileChange};

    use super::super::activity::ActivityTransfer;
    use super::super::operation::{
        BranchOperationKind, RemoteOperationKind, WorkingCopyOperationKind,
    };
    use super::*;

    fn sample_status_entry(kind: StatusEntryKind, path: &str) -> StatusEntry {
        StatusEntry {
            kind,
            path: path.to_owned(),
            original_path: None,
            staged: None,
            unstaged: if kind == StatusEntryKind::Tracked {
                Some(FileChange::Modified)
            } else {
                None
            },
            conflict: None,
        }
    }

    fn sample_repo_state(head: &str, entries: Vec<StatusEntry>) -> RepositoryState {
        let mut peeled_references = BTreeMap::new();
        peeled_references.insert("refs/heads/main".to_owned(), head.to_owned());

        RepositoryState {
            head_branch: Some("refs/heads/main".to_owned()),
            head: Some(head.to_owned()),
            references: peeled_references.clone(),
            peeled_references,
            branch_settings: Vec::new(),
            stashes: vec![StashRecord {
                id: "1111111111111111111111111111111111111111".to_owned(),
                message: "WIP".to_owned(),
                untracked: None,
            }],
            index: "2222222222222222222222222222222222222222".to_owned(),
            worktree: "3333333333333333333333333333333333333333".to_owned(),
            entries,
        }
    }

    #[test]
    fn state_resembles_matches_collapsed_untracked_dirs_and_rejects_mismatches() {
        let head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let state = sample_repo_state(
            head,
            vec![
                sample_status_entry(StatusEntryKind::Tracked, "src/lib.rs"),
                sample_status_entry(StatusEntryKind::Untracked, "dir/sub/a.txt"),
                sample_status_entry(StatusEntryKind::Untracked, "dir/b.txt"),
                sample_status_entry(StatusEntryKind::Untracked, "root.txt"),
            ],
        );

        let status = WorkingCopyStatus {
            branch: BranchStatus {
                head: Some("main".to_owned()),
                oid: Some(head.to_owned()),
                upstream: None,
                ahead: 0,
                behind: 0,
            },
            entries: vec![
                sample_status_entry(StatusEntryKind::Tracked, "src/lib.rs"),
                sample_status_entry(StatusEntryKind::Untracked, "dir/"),
                sample_status_entry(StatusEntryKind::Untracked, "root.txt"),
            ],
        };

        let mut refs = HashMap::new();
        refs.insert("refs/heads/main".to_owned(), head.to_owned());
        let stashes = vec!["1111111111111111111111111111111111111111".to_owned()];

        assert!(state_resembles(
            &state,
            &status,
            Some(&refs),
            Some(&stashes)
        ));
        assert!(state_resembles(&state, &status, None, None));

        // 多出未覆盖的未跟踪目录条目时应不匹配。
        let mut extra_dir = status.clone();
        extra_dir
            .entries
            .push(sample_status_entry(StatusEntryKind::Untracked, "other/"));
        assert!(!state_resembles(&state, &extra_dir, None, None));

        // 引用或储藏不一致时应拒绝。
        let mut bad_refs = refs;
        bad_refs.insert(
            "refs/heads/main".to_owned(),
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
        );
        assert!(!state_resembles(&state, &status, Some(&bad_refs), None));
        assert!(!state_resembles(&state, &status, None, Some(&[])));
    }

    #[test]
    fn undo_engine_stack_transitions_callbacks_and_menu_state() {
        let engine = RepositoryUndoEngine::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);
        let sub_id = engine.subscribe(Arc::new(move |event| {
            events_clone.lock().expect("events").push(event);
        }));
        assert_ne!(sub_id, 0);

        let op_commit = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit);
        let op_remote = OperationDescriptor::Remote(RemoteOperationKind::Add);
        let op_branch = OperationDescriptor::Branch(BranchOperationKind::Create);

        let before = sample_repo_state("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", vec![]);
        let after = sample_repo_state("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", vec![]);

        let snap = UndoEntry::snapshot(
            op_commit.clone(),
            before.clone(),
            after.clone(),
            vec![],
            false,
        );
        let snap_id = snap.id.clone();
        assert!(engine.record(snap).is_empty());
        assert!(engine.can_undo());
        assert!(!engine.can_redo());

        // 空批次不得更改撤销或重做栈也不发通知。
        assert!(engine.finish_undo(&snap_id));
        assert!(!engine.can_undo());
        assert!(engine.can_redo());
        let event_count_before_empty_batch = events.lock().expect("events").len();
        assert!(engine.record_batches(Vec::new()).is_empty());
        assert!(engine.can_redo());
        assert_eq!(
            events.lock().expect("events").len(),
            event_count_before_empty_batch
        );

        // 非空批次清空重做栈，且仅发一次通知。
        let inv = UndoEntry::inverse(
            op_remote.clone(),
            42,
            None,
            Some(RepositoryOperationState::Merge),
            None,
            None,
            vec![],
        );
        let inv_id = inv.id.clone();
        assert!(engine.record_batches(vec![inv]).is_empty());
        assert!(!engine.can_redo());
        assert_eq!(
            events.lock().expect("events").len(),
            event_count_before_empty_batch + 1
        );

        // 停在 Merge 冲突上的 Inverse 记录，在 Merge 进行中时不阻塞撤销。
        let merge_ctx = UndoAvailabilityContext {
            is_remote: false,
            is_connected: true,
            has_interrupted_write: false,
            has_user_write: false,
            is_refreshing: false,
            in_progress_operation: Some(RepositoryOperationState::Merge),
            status: None,
            peeled_references: None,
            stash_ids: None,
        };
        assert_eq!(
            engine.menu_state(false, &merge_ctx),
            UndoMenuState::Available(op_remote.clone())
        );

        // 但其它操作（如 Revert）或有用户写操作时仍阻塞为 Busy。
        let revert_ctx = UndoAvailabilityContext {
            in_progress_operation: Some(RepositoryOperationState::Revert),
            ..merge_ctx.clone()
        };
        assert_eq!(
            engine.menu_state(false, &revert_ctx),
            UndoMenuState::Blocked {
                operation: op_remote.clone(),
                reason: UndoBlockedReason::Busy,
            }
        );

        // 移入重做栈后再用新回调 ID 替换，旧回调 ID 42 应被回收。
        assert!(engine.finish_undo(&inv_id));
        let dropped = engine.finish_redo(
            &inv_id,
            Some(UndoEntryKind::Inverse {
                callback_id: 99,
                target: None,
                aborted_operation: None,
                after_undo: None,
                after_redo: None,
                trashed: vec![],
            }),
        );
        assert_eq!(dropped, vec![42]);

        // 记录不可撤销操作清空双栈并回收回调 ID 99。
        let dropped_irrev = engine.record_irreversible(op_branch.clone());
        assert_eq!(dropped_irrev, vec![99]);
        assert_eq!(
            engine.menu_state(false, &merge_ctx),
            UndoMenuState::Irreversible(op_branch)
        );
        assert_eq!(engine.menu_state(true, &merge_ctx), UndoMenuState::Empty);

        // 快照状态阻塞原因区分 refreshing（Busy）与非 refreshing（Changed）。
        engine.record(UndoEntry::snapshot(
            op_commit.clone(),
            before,
            after,
            vec![],
            false,
        ));
        let mismatch_status = WorkingCopyStatus {
            branch: BranchStatus {
                head: Some("main".to_owned()),
                oid: Some("cccccccccccccccccccccccccccccccccccccccc".to_owned()),
                upstream: None,
                ahead: 0,
                behind: 0,
            },
            entries: vec![],
        };
        let mut ctx_refresh = UndoAvailabilityContext {
            is_remote: false,
            is_connected: true,
            has_interrupted_write: false,
            has_user_write: false,
            is_refreshing: true,
            in_progress_operation: None,
            status: Some(&mismatch_status),
            peeled_references: None,
            stash_ids: None,
        };
        assert_eq!(
            engine.menu_state(false, &ctx_refresh),
            UndoMenuState::Blocked {
                operation: op_commit.clone(),
                reason: UndoBlockedReason::Busy,
            }
        );
        ctx_refresh.is_refreshing = false;
        assert_eq!(
            engine.menu_state(false, &ctx_refresh),
            UndoMenuState::Blocked {
                operation: op_commit.clone(),
                reason: UndoBlockedReason::Changed,
            }
        );
        ctx_refresh.is_remote = true;
        ctx_refresh.is_connected = false;
        assert_eq!(
            engine.menu_state(false, &ctx_refresh),
            UndoMenuState::Blocked {
                operation: op_commit,
                reason: UndoBlockedReason::Disconnected,
            }
        );

        engine.unsubscribe(sub_id);
        engine.close();
        assert_eq!(engine.subscribe(Arc::new(|_| {})), 0);
    }

    #[test]
    fn confirm_prepared_inverse_respects_trash_and_push_logs() {
        let engine = RepositoryUndoEngine::new();
        let op = OperationDescriptor::Branch(BranchOperationKind::Create);
        let expect = PushedReferenceExpectation {
            remote: "origin".to_owned(),
            reference: "refs/heads/feat".to_owned(),
        };

        let meta = |callback_id| InverseEntryMetadata {
            callback_id,
            target: Some(ActivityTarget::new(
                ActivityTransfer::Push,
                Some("origin".to_owned()),
                None,
            )),
            aborted_operation: None,
            after_undo: None,
            after_redo: None,
            asks_to_stash: false,
        };

        // 1. TrashLog 存在未知位置的项 → Irreversible，并回收未入栈的 callback_id。
        let bad_trash = TrashLog::new();
        bad_trash.append([TrashedItem {
            path: "a.txt".to_owned(),
            location: None,
        }]);
        let empty_push = PushLog::new();
        let (decision, dropped) = engine.confirm_and_record_inverse(
            op.clone(),
            InversePrepareResult::Prepared(meta(10)),
            Some(&bad_trash),
            &empty_push,
            None,
        );
        assert_eq!(decision, InverseConfirmDecision::Irreversible);
        assert_eq!(dropped, vec![10]);

        // 2. PushResult::Created → Record。
        let created_push = PushLog::new();
        created_push.record([PushLogEntry {
            remote: "origin".to_owned(),
            flag: "*".to_owned(),
            reference: "refs/heads/feat".to_owned(),
            old_object: None,
            new_object: None,
            source: None,
            summary: None,
        }]);
        let (decision_ok, dropped_ok) = engine.confirm_and_record_inverse(
            op.clone(),
            InversePrepareResult::Prepared(meta(11)),
            None,
            &created_push,
            Some(&expect),
        );
        let recorded_id = match decision_ok {
            InverseConfirmDecision::Record(entry) => entry.id,
            other => panic!("expected Record, got {other:?}"),
        };
        assert!(dropped_ok.is_empty());

        // 3. 重做时 PushResult::UpToDate → Unchanged，条目退出栈且回收新旧回调。
        assert!(engine.finish_undo(&recorded_id));
        let uptodate_push = PushLog::new();
        uptodate_push.record([PushLogEntry {
            remote: "origin".to_owned(),
            flag: "=".to_owned(),
            reference: "refs/heads/feat".to_owned(),
            old_object: None,
            new_object: None,
            source: None,
            summary: None,
        }]);
        let (redo_decision, redo_dropped) = engine.confirm_and_finish_redo_inverse(
            &recorded_id,
            op,
            InversePrepareResult::Prepared(meta(12)),
            None,
            &uptodate_push,
            Some(&expect),
        );
        assert_eq!(redo_decision, InverseConfirmDecision::Unchanged);
        assert_eq!(redo_dropped, vec![11, 12]);
        assert!(!engine.can_undo());
        assert!(!engine.can_redo());
    }

    #[test]
    fn snapshot_finalize_multi_step_and_conflict_on_temp_repo() {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let trash_log = TrashLog::new();
        let tracked_runner = runner.recording(Some(trash_log.clone()), None);

        repo.write_file("a.txt", b"v1\n");
        repo.commit_all("initial");

        let registry = UndoHistoryRegistry::new();
        let registry_events = Arc::new(Mutex::new(Vec::new()));
        let reg_events_clone = Arc::clone(&registry_events);
        let reg_sub = registry.subscribe(Arc::new(move |loc, event| {
            reg_events_clone.lock().expect("reg").push((loc, event));
        }));
        assert_ne!(reg_sub, 0);

        let loc = EngineRepositoryLocation::local(repo.path_str());
        let undo_engine = registry.for_repository(&loc);

        runtime::runtime().block_on(async {
            let cancel = CancelToken::new();
            let before = crate::undo::capture(&tracked_runner, cancel.clone())
                .await
                .expect("before");

            let steps = UndoSteps::new();
            repo.write_file("a.txt", b"v2\n");
            repo.commit_all("step1");

            let step1_op = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Stage);
            steps.mark(step1_op.clone(), &tracked_runner).await;

            repo.write_file("a.txt", b"v3\n");
            repo.commit_all("step2");

            let renamed_op = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Amend);
            steps.rename(renamed_op.clone());

            let default_op = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit);
            let (outcome, dropped) = undo_engine
                .finalize_snapshot_success(
                    &tracked_runner,
                    default_op,
                    None,
                    true,
                    Some(before),
                    &steps,
                    trash_log.items(),
                    |_| 999,
                )
                .await;

            assert!(dropped.is_empty());

            match outcome {
                SnapshotFinalizeOutcome::RecordedSnapshots(entries) => {
                    assert_eq!(entries.len(), 2);
                    assert_eq!(entries[0].operation, step1_op);
                    assert!(!entries[0].asks_to_stash);
                    assert_eq!(entries[1].operation, renamed_op);
                    assert!(entries[1].asks_to_stash);
                }

                other => panic!("unexpected finalize outcome: {other:?}"),
            }

            // 模拟合并冲突，验证 finalize_snapshot_failure 记录放弃冲突的 Inverse 条目。
            runner
                .run(
                    &[
                        "checkout".to_owned(),
                        "-b".to_owned(),
                        "side".to_owned(),
                        "HEAD~1".to_owned(),
                    ],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("checkout side");
            repo.write_file("a.txt", b"side-conflict\n");
            repo.commit_all("side");
            runner
                .run(
                    &["checkout".to_owned(), "main".to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("checkout main");
            let _ = runner
                .run(&["merge".to_owned(), "side".to_owned()], None, cancel)
                .await;

            let fail_steps = UndoSteps::new();
            let conflict_op = OperationDescriptor::custom("merge");
            let conflict = undo_engine
                .finalize_snapshot_failure(&runner, conflict_op, None, true, &fail_steps, |_| 777)
                .await;
            assert!(matches!(
                conflict,
                Some((RepositoryOperationState::Merge, _))
            ));
        });

        let top = undo_engine
            .undo_entries()
            .pop()
            .expect("top conflict entry");
        assert_eq!(
            top.kind,
            UndoEntryKind::Inverse {
                callback_id: 777,
                target: None,
                aborted_operation: Some(RepositoryOperationState::Merge),
                after_undo: None,
                after_redo: None,
                trashed: Vec::new(),
            }
        );

        assert!(!registry_events.lock().expect("reg").is_empty());
        registry.unsubscribe(reg_sub);
        registry.close();
    }

    #[test]
    fn revert_conflict_finalize_fallback_and_menu_exemption() {
        let repo = TempGitRepo::new();
        let runner = repo.runner();

        repo.write_file("conflict.txt", b"base\n");
        repo.commit_all("c1");
        repo.write_file("conflict.txt", b"target\n");
        repo.commit_all("c2");
        repo.write_file("conflict.txt", b"latest\n");
        repo.commit_all("c3");

        let engine = RepositoryUndoEngine::new();
        let revert_op = OperationDescriptor::custom("revert");

        runtime::runtime().block_on(async {
            let cancel = CancelToken::new();
            let before = crate::undo::capture(&runner, cancel.clone())
                .await
                .expect("before");

            // 构造真实 “git revert --no-commit” 冲突，使 “capture” 因未合并索引失败。
            let _ = runner
                .run(
                    &[
                        "revert".to_owned(),
                        "--no-edit".to_owned(),
                        "--no-commit".to_owned(),
                        "HEAD~1".to_owned(),
                    ],
                    None,
                    cancel,
                )
                .await;

            let steps = UndoSteps::new();
            let (outcome, dropped) = engine
                .finalize_snapshot_success(
                    &runner,
                    revert_op.clone(),
                    None,
                    false,
                    Some(before),
                    &steps,
                    Vec::new(),
                    |op| {
                        assert_eq!(op, RepositoryOperationState::Revert);
                        515
                    },
                )
                .await;

            assert!(dropped.is_empty());
            assert_eq!(
                outcome,
                SnapshotFinalizeOutcome::StoppedOnConflict {
                    resolved_operation: revert_op.clone(),
                    aborted_operation: RepositoryOperationState::Revert,
                }
            );
        });

        let entries = engine.undo_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].kind,
            UndoEntryKind::Inverse {
                callback_id: 515,
                target: None,
                aborted_operation: Some(RepositoryOperationState::Revert),
                after_undo: None,
                after_redo: None,
                trashed: Vec::new(),
            }
        );

        // 进行中的操作为 Revert 时撤销侧豁免放行，但移入重做栈后重做侧仍阻塞为 Busy。
        let revert_ctx = UndoAvailabilityContext {
            is_remote: false,
            is_connected: true,
            has_interrupted_write: false,
            has_user_write: false,
            is_refreshing: false,
            in_progress_operation: Some(RepositoryOperationState::Revert),
            status: None,
            peeled_references: None,
            stash_ids: None,
        };

        assert_eq!(
            engine.menu_state(false, &revert_ctx),
            UndoMenuState::Available(revert_op.clone())
        );

        let entry_id = entries[0].id.clone();
        assert!(engine.finish_undo(&entry_id));
        assert_eq!(
            engine.menu_state(true, &revert_ctx),
            UndoMenuState::Blocked {
                operation: revert_op,
                reason: UndoBlockedReason::Busy,
            }
        );
    }

    #[test]
    fn push_log_updated_missing_and_redo_created_recycle_callbacks() {
        let engine = RepositoryUndoEngine::new();
        let op = OperationDescriptor::Branch(BranchOperationKind::Create);
        let expect = PushedReferenceExpectation {
            remote: "origin".to_owned(),
            reference: "refs/heads/feat".to_owned(),
        };

        let meta = |callback_id| InverseEntryMetadata {
            callback_id,
            target: Some(ActivityTarget::new(
                ActivityTransfer::Push,
                Some("origin".to_owned()),
                None,
            )),
            aborted_operation: None,
            after_undo: None,
            after_redo: None,
            asks_to_stash: false,
        };

        // 1. 先在撤销栈与重做栈各留一条 “Inverse”，验证快进更新（`flag: " "`）清空双栈并回收全量回调 ID。
        let redo_entry = UndoEntry::inverse(op.clone(), 2, None, None, None, None, vec![]);
        let redo_entry_id = redo_entry.id.clone();
        let undo_entry = UndoEntry::inverse(op.clone(), 1, None, None, None, None, vec![]);
        assert!(engine.record(undo_entry).is_empty());
        assert!(engine.record(redo_entry).is_empty());
        assert!(engine.finish_undo(&redo_entry_id));

        let updated_push = PushLog::new();
        updated_push.record([PushLogEntry {
            remote: "origin".to_owned(),
            flag: " ".to_owned(),
            reference: "refs/heads/feat".to_owned(),
            old_object: None,
            new_object: None,
            source: None,
            summary: None,
        }]);

        let (decision_updated, dropped_updated) = engine.confirm_and_record_inverse(
            op.clone(),
            InversePrepareResult::Prepared(meta(10)),
            None,
            &updated_push,
            Some(&expect),
        );
        assert_eq!(decision_updated, InverseConfirmDecision::Irreversible);
        assert_eq!(dropped_updated, vec![1, 2, 10]);
        assert!(!engine.can_undo());
        assert!(!engine.can_redo());

        // 2. “pushed_reference” 为 “Some” 但 “PushLog” 无对应记录时同样判定为 “Irreversible”。
        let redo_entry_2 = UndoEntry::inverse(op.clone(), 4, None, None, None, None, vec![]);
        let redo_entry_2_id = redo_entry_2.id.clone();
        let undo_entry_2 = UndoEntry::inverse(op.clone(), 3, None, None, None, None, vec![]);
        assert!(engine.record(undo_entry_2).is_empty());
        assert!(engine.record(redo_entry_2).is_empty());
        assert!(engine.finish_undo(&redo_entry_2_id));

        let empty_push = PushLog::new();
        let (decision_missing, dropped_missing) = engine.confirm_and_record_inverse(
            op.clone(),
            InversePrepareResult::Prepared(meta(20)),
            None,
            &empty_push,
            Some(&expect),
        );
        assert_eq!(decision_missing, InverseConfirmDecision::Irreversible);
        assert_eq!(dropped_missing, vec![3, 4, 20]);
        assert!(!engine.can_undo());
        assert!(!engine.can_redo());

        // 3. 重做时 “PushResult::Created” 应返回 “Record”，压回撤销栈并仅回收重做前的旧回调 ID。
        let initial = UndoEntry::inverse(op.clone(), 30, None, None, None, None, vec![]);
        let initial_id = initial.id.clone();
        assert!(engine.record(initial).is_empty());
        assert!(engine.finish_undo(&initial_id));

        let created_push = PushLog::new();
        created_push.record([PushLogEntry {
            remote: "origin".to_owned(),
            flag: "*".to_owned(),
            reference: "refs/heads/feat".to_owned(),
            old_object: None,
            new_object: None,
            source: None,
            summary: None,
        }]);

        let (redo_decision, redo_dropped) = engine.confirm_and_finish_redo_inverse(
            &initial_id,
            op,
            InversePrepareResult::Prepared(meta(31)),
            None,
            &created_push,
            Some(&expect),
        );
        assert_eq!(
            redo_decision,
            InverseConfirmDecision::Record(UndoEntryKind::Inverse {
                callback_id: 31,
                target: Some(ActivityTarget::new(
                    ActivityTransfer::Push,
                    Some("origin".to_owned()),
                    None,
                )),
                aborted_operation: None,
                after_undo: None,
                after_redo: None,
                trashed: Vec::new(),
            })
        );
        assert_eq!(redo_dropped, vec![30]);
        assert!(engine.can_undo());
        assert!(!engine.can_redo());
        assert_eq!(engine.undo_entries()[0].kind.callback_id(), Some(31));
    }
}
