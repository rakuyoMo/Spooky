//! 跨窗口共享的无头仓库写队列引擎的 UniFFI 导出层。

use std::sync::Arc;

use spooky_core::engine::write_queue::{
    AdvanceRefreshTicket, EndedWriteItem, EnqueueOutcome, ExecutingWriteInfo, LaneStateSnapshot,
    SlotEnqueueResult, SlotTransitionResult, TurnResolution, WriteQueueEngine, WriteQueueEvent,
    WriteQueueEventSink, WriteQueueItemSpec, WriteQueueOutcome, WriteQueueReason,
};

use super::FfiEngineRepositoryLocation;
use super::operation::FfiOperationDescriptor;

/// 等待中的写操作未执行即结束原因的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiWriteQueueReason {
    /// 用户主动取消。
    User,

    /// 执行中的用户写操作失败，携带失败操作描述符。
    Failure {
        /// 导致级联取消的失败操作描述符。
        operation: FfiOperationDescriptor,
    },

    /// 提交它的会话已关闭或切换仓库，或应用退出。
    Closed,

    /// 服务器仓库断开连接。
    Disconnected,

    /// 轮到时前提核对不通过。
    Changed,
}

impl From<WriteQueueReason> for FfiWriteQueueReason {
    fn from(reason: WriteQueueReason) -> Self {
        match reason {
            WriteQueueReason::User => Self::User,
            WriteQueueReason::Failure(operation) => Self::Failure {
                operation: operation.into(),
            },
            WriteQueueReason::Closed => Self::Closed,
            WriteQueueReason::Disconnected => Self::Disconnected,
            WriteQueueReason::Changed => Self::Changed,
        }
    }
}

impl From<FfiWriteQueueReason> for WriteQueueReason {
    fn from(reason: FfiWriteQueueReason) -> Self {
        match reason {
            FfiWriteQueueReason::User => Self::User,
            FfiWriteQueueReason::Failure { operation } => Self::Failure(operation.into()),
            FfiWriteQueueReason::Closed => Self::Closed,
            FfiWriteQueueReason::Disconnected => Self::Disconnected,
            FfiWriteQueueReason::Changed => Self::Changed,
        }
    }
}

/// 无头写队列增量事件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiWriteQueueEvent {
    /// 指定仓库的队列状态发生变化。
    LaneChanged {
        /// 仓库位置。
        location: FfiEngineRepositoryLocation,

        /// 通道是否完全空闲。
        is_idle: bool,

        /// 是否有用户发起的写操作在执行或排队。
        has_user_write: bool,

        /// 当前正在执行的写操作描述符。
        executing_operation: Option<FfiOperationDescriptor>,

        /// 当前正在执行的写操作条目标识；空闲或非执行阶段为 `None`。
        executing_id: Option<String>,
    },

    /// 等待中的写操作未执行即结束。
    ItemEnded {
        /// 写操作条目唯一标识。
        id: String,

        /// 所属仓库位置。
        location: FfiEngineRepositoryLocation,

        /// 结构化操作描述符。
        operation: FfiOperationDescriptor,

        /// 未执行即结束的原因。
        reason: FfiWriteQueueReason,
    },
}

impl From<WriteQueueEvent> for FfiWriteQueueEvent {
    fn from(event: WriteQueueEvent) -> Self {
        match event {
            WriteQueueEvent::LaneChanged {
                location,
                is_idle,
                has_user_write,
                executing_operation,
                executing_id,
            } => Self::LaneChanged {
                location: location.into(),
                is_idle,
                has_user_write,
                executing_operation: executing_operation.map(Into::into),
                executing_id,
            },

            WriteQueueEvent::ItemEnded {
                id,
                location,
                operation,
                reason,
            } => Self::ItemEnded {
                id,
                location: location.into(),
                operation: operation.into(),
                reason: reason.into(),
            },
        }
    }
}

/// 写队列增量事件宿主回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiWriteQueueEventSink: Send + Sync {
    /// 接收一条写队列增量事件。
    fn on_event(&self, event: FfiWriteQueueEvent);
}

/// 将 `FfiWriteQueueEventSink` 适配为 `WriteQueueEventSink`。
struct FfiWriteQueueEventSinkAdapter {
    /// 宿主事件接收端。
    inner: Box<dyn FfiWriteQueueEventSink>,
}

impl FfiWriteQueueEventSinkAdapter {
    /// 包装事件接收端。
    fn into_sink(sink: Box<dyn FfiWriteQueueEventSink>) -> WriteQueueEventSink {
        let adapter = Self { inner: sink };
        Arc::new(move |event| {
            adapter.inner.on_event(event.into());
        })
    }
}

/// 当前正在执行的写操作只读摘要 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiExecutingWriteInfo {
    /// 紧凑整数槽位标识。
    pub slot_id: u32,

    /// 写操作条目唯一标识。
    pub id: String,

    /// 所属仓库位置。
    pub location: FfiEngineRepositoryLocation,

    /// 提交它的会话或句柄标识。
    pub owner_id: Option<String>,

    /// 提交时会话的代次。
    pub owner_generation: Option<u64>,

    /// 结构化操作描述符。
    pub operation: FfiOperationDescriptor,

    /// 是否不由用户直接发起。
    pub is_background: bool,

    /// 是否改动工作区或索引。
    pub touches_working_copy: bool,
}

impl From<ExecutingWriteInfo> for FfiExecutingWriteInfo {
    fn from(info: ExecutingWriteInfo) -> Self {
        Self {
            slot_id: info.slot_id,
            id: info.id,
            location: info.location.into(),
            owner_id: info.owner_id,
            owner_generation: info.owner_generation,
            operation: info.operation.into(),
            is_background: info.is_background,
            touches_working_copy: info.touches_working_copy,
        }
    }
}

/// 提交写操作的纯值元数据 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiWriteQueueItemSpec {
    /// 紧凑整数槽位标识。
    pub slot_id: u32,

    /// 写操作条目唯一标识。
    pub id: String,

    /// 所属仓库位置。
    pub location: FfiEngineRepositoryLocation,

    /// 提交它的会话或句柄标识。
    pub owner_id: Option<String>,

    /// 提交时会话的代次。
    pub owner_generation: Option<u64>,

    /// 结构化操作描述符。
    pub operation: FfiOperationDescriptor,

    /// 是否不由用户直接发起。
    pub is_background: bool,

    /// 是否改动工作区或索引。
    pub touches_working_copy: bool,
}

impl From<FfiWriteQueueItemSpec> for WriteQueueItemSpec {
    fn from(spec: FfiWriteQueueItemSpec) -> Self {
        Self {
            slot_id: spec.slot_id,
            id: spec.id,
            location: spec.location.into(),
            owner_id: spec.owner_id,
            owner_generation: spec.owner_generation,
            operation: spec.operation.into(),
            is_background: spec.is_background,
            touches_working_copy: spec.touches_working_copy,
        }
    }
}

/// 未执行即被移出队列的写操作记录 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiEndedWriteItem {
    /// 紧凑整数槽位标识。
    pub slot_id: u32,

    /// 写操作条目唯一标识。
    pub id: String,

    /// 所属仓库位置。
    pub location: FfiEngineRepositoryLocation,

    /// 提交它的会话或句柄标识。
    pub owner_id: Option<String>,

    /// 结构化操作描述符。
    pub operation: FfiOperationDescriptor,

    /// 未执行即结束的原因。
    pub reason: FfiWriteQueueReason,
}

impl From<EndedWriteItem> for FfiEndedWriteItem {
    fn from(item: EndedWriteItem) -> Self {
        Self {
            slot_id: item.slot_id,
            id: item.id,
            location: item.location.into(),
            owner_id: item.owner_id,
            operation: item.operation.into(),
            reason: item.reason.into(),
        }
    }
}

/// 通知驱动层等待刷新完毕后再调用 `resolve_turn` 的推进票据 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiAdvanceRefreshTicket {
    /// 仓库位置。
    pub location: FfiEngineRepositoryLocation,

    /// 刚结束的前一项写操作标识。
    pub previous_id: Option<String>,

    /// 刚结束的前一项提交者标识。
    pub previous_owner_id: Option<String>,

    /// 即将轮到的下一项整数槽位标识。
    pub next_slot_id: u32,

    /// 即将轮到的下一项写操作标识。
    pub next_id: String,

    /// 下一项提交者标识。
    pub next_owner_id: Option<String>,

    /// 下一项提交时的会话代次。
    pub next_owner_generation: Option<u64>,

    /// 单调推进令牌。
    pub advance_token: u64,
}

impl From<AdvanceRefreshTicket> for FfiAdvanceRefreshTicket {
    fn from(ticket: AdvanceRefreshTicket) -> Self {
        Self {
            location: ticket.location.into(),
            previous_id: ticket.previous_id,
            previous_owner_id: ticket.previous_owner_id,
            next_slot_id: ticket.next_slot_id,
            next_id: ticket.next_id,
            next_owner_id: ticket.next_owner_id,
            next_owner_generation: ticket.next_owner_generation,
            advance_token: ticket.advance_token,
        }
    }
}

/// 状态转换后返回的单个仓库通道最新快照 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiLaneStateSnapshot {
    /// 仓库位置。
    pub location: FfiEngineRepositoryLocation,

    /// 通道是否完全空闲。
    pub is_idle: bool,

    /// 是否有用户发起的写操作在执行或排队。
    pub has_user_write: bool,

    /// 当前正在执行的写操作整数槽位标识；空闲或非执行阶段为 `0`。
    pub executing_slot_id: u32,
}

impl From<LaneStateSnapshot> for FfiLaneStateSnapshot {
    fn from(snapshot: LaneStateSnapshot) -> Self {
        Self {
            location: snapshot.location.into(),
            is_idle: snapshot.is_idle,
            has_user_write: snapshot.has_user_write,
            executing_slot_id: snapshot.executing_slot_id,
        }
    }
}

/// 状态转换返回的确定性动作集 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Default, uniffi::Record)]
pub struct FfiWriteQueueOutcome {
    /// 本次转换移出队列的未执行项列表。
    pub ended: Vec<FfiEndedWriteItem>,

    /// 若移除后队列头部出现待推进项，则附带新的推进票据。
    pub advance: Option<FfiAdvanceRefreshTicket>,

    /// 状态转换后对应仓库通道的最新快照。
    pub lane_state: Option<FfiLaneStateSnapshot>,
}

impl From<WriteQueueOutcome> for FfiWriteQueueOutcome {
    fn from(outcome: WriteQueueOutcome) -> Self {
        Self {
            ended: outcome.ended.into_iter().map(Into::into).collect(),
            advance: outcome.advance.map(Into::into),
            lane_state: outcome.lane_state.map(Into::into),
        }
    }
}

/// 排队入队后可能触发的后台让路通知信息 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Default, uniffi::Record)]
pub struct FfiEnqueueOutcome {
    /// 需接收让路信号的正在执行的后台写操作整数槽位标识。
    pub give_way_slot_id: u32,

    /// 需接收让路信号的正在执行的后台写操作标识。
    pub give_way_item_id: Option<String>,

    /// 触发让路的用户写操作描述符。
    pub give_way_to: Option<FfiOperationDescriptor>,
}

impl From<EnqueueOutcome> for FfiEnqueueOutcome {
    fn from(outcome: EnqueueOutcome) -> Self {
        Self {
            give_way_slot_id: outcome.give_way_slot_id,
            give_way_item_id: outcome.give_way_item_id,
            give_way_to: outcome.give_way_to.map(Into::into),
        }
    }
}

/// `resolve_turn` 核对后的推进结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
#[allow(clippy::large_enum_variant)]
pub enum FfiTurnResolution {
    /// 核对通过，且已置为执行中。
    StartExecuting,

    /// 因宿主失活记 `Closed` 或前提失效记 `Changed` 被移除。
    Removed {
        /// 移除项与可选的下一步推进票据。
        outcome: FfiWriteQueueOutcome,
    },

    /// 等待刷新期间该项已被取消或替换，无操作。
    Stale,
}

impl From<TurnResolution> for FfiTurnResolution {
    fn from(resolution: TurnResolution) -> Self {
        match resolution {
            TurnResolution::StartExecuting => Self::StartExecuting,
            TurnResolution::Removed(outcome) => Self::Removed {
                outcome: outcome.into(),
            },
            TurnResolution::Stale => Self::Stale,
        }
    }
}

/// `finish` 结束当前写操作后的结果 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Default, uniffi::Record)]
pub struct FfiFinishOutcome {
    /// 是否匹配并移除了当前执行槽位。
    pub removed_current: bool,

    /// 若队列还有后续项，则附带下一项刷新推进票据。
    pub ticket: Option<FfiAdvanceRefreshTicket>,
}

/// 将 `SlotTransitionResult` 压缩为约定 64 位寄存器状态返回字。
fn pack_slot_result(result: SlotTransitionResult) -> u64 {
    let mut word = u64::from(result.next_slot_id);
    word |= (result.advance_token & 0x0FFF_FFFF) << 32;

    if result.did_change {
        word |= 1 << 60;
    }

    if result.is_idle {
        word |= 1 << 61;
    }

    if result.has_user_write {
        word |= 1 << 62;
    }

    if result.started_executing {
        word |= 1 << 63;
    }

    word
}

/// 将 `SlotEnqueueResult` 压缩为 64 位返回值（低 32 位为让路槽位，第 62 位为用户写标记）。
fn pack_enqueue_result(result: SlotEnqueueResult) -> u64 {
    let mut word = u64::from(result.give_way_slot_id);

    if result.has_user_write {
        word |= 1 << 62;
    }

    word
}

/// 跨窗口共享无头仓库写队列引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiWriteQueueEngine {
    /// 底层无头写队列引擎。
    inner: Arc<WriteQueueEngine>,
}

impl FfiWriteQueueEngine {
    /// 包装已有写队列引擎句柄。
    pub(crate) fn from_inner(inner: Arc<WriteQueueEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiWriteQueueEngine {
    /// 独立构造写队列引擎。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(WriteQueueEngine::new()),
        })
    }

    /// 幂等驻留仓库位置，返回从 `1` 开始的整数编码。
    pub fn intern_location(&self, location: FfiEngineRepositoryLocation) -> u32 {
        self.inner.intern_location(location.into())
    }

    /// 幂等驻留窗口句柄标识；空字符串返回 `0`。
    pub fn intern_owner(&self, owner_id: String) -> u32 {
        self.inner.intern_owner(owner_id)
    }

    /// 驻留操作描述符，返回唯一整数编码。
    pub fn intern_operation(&self, operation: FfiOperationDescriptor) -> u32 {
        self.inner.intern_operation(operation.into())
    }

    /// 纯寄存器标量快路径：仓库空闲时登记执行中并返回 `true`。
    #[allow(clippy::too_many_arguments)]
    pub fn begin_slot(
        &self,
        location_id: u32,
        slot_id: u32,
        owner_code: u32,
        owner_generation: u64,
        has_generation: bool,
        op_code: u32,
        is_background: bool,
        touches_working_copy: bool,
    ) -> bool {
        self.inner.begin_interned(
            location_id,
            slot_id,
            owner_code,
            owner_generation,
            has_generation,
            op_code,
            is_background,
            touches_working_copy,
        )
    }

    /// 纯寄存器标量快路径：入队至仓库末尾并返回打包的让路槽位与用户写标记。
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_slot(
        &self,
        location_id: u32,
        slot_id: u32,
        owner_code: u32,
        owner_generation: u64,
        has_generation: bool,
        op_code: u32,
        is_background: bool,
        touches_working_copy: bool,
    ) -> u64 {
        pack_enqueue_result(self.inner.enqueue_interned(
            location_id,
            slot_id,
            owner_code,
            owner_generation,
            has_generation,
            op_code,
            is_background,
            touches_working_copy,
        ))
    }

    /// 纯寄存器标量快路径：将执行中槽位挂起为等待用户询问。
    pub fn hold_turn_slot(&self, location_id: u32, slot_id: u32) -> bool {
        self.inner.hold_turn_interned(location_id, slot_id)
    }

    /// 纯寄存器标量快路径：询问确认后恢复为执行中。
    pub fn resume_slot(&self, location_id: u32, slot_id: u32) -> bool {
        self.inner.resume_interned(location_id, slot_id)
    }

    /// 纯寄存器标量快路径：结束当前槽位并返回打包的 64 位通道状态与推进票据。
    pub fn finish_slot(&self, location_id: u32, slot_id: u32) -> u64 {
        pack_slot_result(self.inner.finish_interned(location_id, slot_id))
    }

    /// 纯寄存器标量快路径：刷新结束后核对轮次并返回打包的 64 位状态字。
    pub fn resolve_turn_slot(
        &self,
        location_id: u32,
        slot_id: u32,
        advance_token: u32,
        owner_alive: bool,
        available: bool,
    ) -> u64 {
        pack_slot_result(self.inner.resolve_turn_interned(
            location_id,
            slot_id,
            u64::from(advance_token),
            owner_alive,
            available,
        ))
    }

    /// 纯寄存器标量快路径：取消指定的未开始执行写操作并返回打包的 64 位状态字。
    pub fn cancel_slot(&self, location_id: u32, slot_id: u32) -> u64 {
        pack_slot_result(self.inner.cancel_interned(location_id, slot_id))
    }

    /// 按整数槽位标识报告执行失败并按需级联取消排队项。
    pub fn failed_slot(&self, location_id: u32, slot_id: u32) -> FfiWriteQueueOutcome {
        self.inner.failed_interned(location_id, slot_id).into()
    }

    /// 订阅队列增量事件，返回用于取消订阅的句柄。
    pub fn subscribe(&self, sink: Box<dyn FfiWriteQueueEventSink>) -> u64 {
        self.inner
            .subscribe(FfiWriteQueueEventSinkAdapter::into_sink(sink))
    }

    /// 注销指定句柄对应的订阅回调。
    pub fn unsubscribe(&self, id: u64) {
        self.inner.unsubscribe(id);
    }

    /// 仓库是否完全空闲。
    pub fn is_idle(&self, location: FfiEngineRepositoryLocation) -> bool {
        self.inner.is_idle(&location.into())
    }

    /// 仓库是否有用户发起的写操作在执行或排队。
    pub fn has_user_write(&self, location: FfiEngineRepositoryLocation) -> bool {
        self.inner.has_user_write(&location.into())
    }

    /// 仓库当前正在执行的写操作；轮到时还在刷新或询问用户的不算。
    pub fn executing(
        &self,
        location: FfiEngineRepositoryLocation,
    ) -> Option<FfiExecutingWriteInfo> {
        self.inner.executing(&location.into()).map(Into::into)
    }

    /// 仓库空闲时将条目登记为执行中并返回 `true`。
    pub fn begin(&self, spec: FfiWriteQueueItemSpec) -> bool {
        self.inner.begin(spec.into())
    }

    /// 将写操作排入仓库队列末尾；若当前正在执行后台写操作则按需返回一次性让路信号。
    pub fn enqueue(&self, spec: FfiWriteQueueItemSpec) -> FfiEnqueueOutcome {
        self.inner.enqueue(spec.into()).into()
    }

    /// 轮到时在询问用户的写操作获得确认后转为执行中。
    pub fn resume(&self, location: FfiEngineRepositoryLocation, item_id: String) -> bool {
        self.inner.resume(&location.into(), &item_id)
    }

    /// 当执行中条目需要弹出询问时挂起为 `AskingUser`，占住轮次但不计入执行中。
    pub fn hold_turn_for_prompt(
        &self,
        location: FfiEngineRepositoryLocation,
        item_id: String,
    ) -> bool {
        self.inner.hold_turn_for_prompt(&location.into(), &item_id)
    }

    /// 执行中的写操作结束：清空当前槽位，返回是否移除当前项及推进下一项的刷新票据。
    pub fn finish(
        &self,
        location: FfiEngineRepositoryLocation,
        item_id: String,
    ) -> FfiFinishOutcome {
        let (removed_current, ticket) = self.inner.finish_checked(&location.into(), &item_id);

        FfiFinishOutcome {
            removed_current,
            ticket: ticket.map(Into::into),
        }
    }

    /// 会话刷新结束后核对轮次并按需切入执行中。
    pub fn resolve_turn(
        &self,
        location: FfiEngineRepositoryLocation,
        item_id: String,
        advance_token: u64,
        owner_alive: bool,
        available: bool,
    ) -> FfiTurnResolution {
        self.inner
            .resolve_turn(
                &location.into(),
                &item_id,
                advance_token,
                owner_alive,
                available,
            )
            .into()
    }

    /// 按当前槽位条目 ID 报告执行失败。
    pub fn failed(
        &self,
        location: FfiEngineRepositoryLocation,
        item_id: String,
    ) -> FfiWriteQueueOutcome {
        self.inner.failed(&location.into(), &item_id).into()
    }

    /// 直接传入失败项操作描述符与后台标记进行失败级联处理。
    pub fn failed_operation(
        &self,
        location: FfiEngineRepositoryLocation,
        operation: FfiOperationDescriptor,
        is_background: bool,
    ) -> FfiWriteQueueOutcome {
        self.inner
            .failed_operation(&location.into(), operation.into(), is_background)
            .into()
    }

    /// 取消指定的未开始执行写操作。
    pub fn cancel(
        &self,
        location: FfiEngineRepositoryLocation,
        item_id: String,
    ) -> FfiWriteQueueOutcome {
        self.inner.cancel(&location.into(), &item_id).into()
    }

    /// 服务器仓库断开连接：取消全部尚未执行的条目。
    pub fn disconnected(&self, location: FfiEngineRepositoryLocation) -> FfiWriteQueueOutcome {
        self.inner.disconnected(&location.into()).into()
    }

    /// 指定会话或句柄关闭或切换仓库：仅移除该 `owner_id` 提交的未执行项。
    pub fn closed_owner(
        &self,
        owner_id: String,
        location: FfiEngineRepositoryLocation,
    ) -> FfiWriteQueueOutcome {
        self.inner.closed_owner(&owner_id, &location.into()).into()
    }

    /// 取消全部活跃仓库中尚未执行的条目。
    pub fn cancel_all_pending(&self) -> Vec<FfiWriteQueueOutcome> {
        self.inner
            .cancel_all_pending()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 显式关闭写队列引擎：取消所有等待条目并关闭订阅者表。
    pub fn close(&self) -> Vec<FfiWriteQueueOutcome> {
        self.inner.close().into_iter().map(Into::into).collect()
    }
}
