//! 跨窗口共享的无头仓库写队列状态机与纯 Rust 异步推进驱动。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::foundation::{DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic};
use crate::runtime;

use super::activity::ActivityStatus;
use super::operation::{OperationDescriptor, QueueLogNote};
use super::wire::EngineRepositoryLocation;

/// 等待中的写操作未执行即结束的原因。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WriteQueueReason {
    /// 用户主动取消。
    User,

    /// 执行中的用户写操作失败，携带失败操作描述符。
    Failure(OperationDescriptor),

    /// 提交它的会话已关闭或切换仓库，或应用退出。
    Closed,

    /// 服务器仓库断开连接。
    Disconnected,

    /// 轮到时前提核对不通过。
    Changed,
}

impl WriteQueueReason {
    /// 记录的结构化状态：核对不通过记为已跳过，其余记为取消。
    pub const fn status(&self) -> ActivityStatus {
        match self {
            Self::Changed => ActivityStatus::Skipped,
            Self::User | Self::Failure(_) | Self::Closed | Self::Disconnected => {
                ActivityStatus::Cancelled
            }
        }
    }

    /// 附加到活动记录输出的结构化说明；用户取消、关窗与退出不写。
    pub fn note(&self) -> Option<QueueLogNote> {
        match self {
            Self::Failure(operation) => {
                Some(QueueLogNote::QueueCancelledAfterFailure(operation.clone()))
            }

            Self::Changed => Some(QueueLogNote::QueueSkipped),

            Self::Disconnected => Some(QueueLogNote::QueueCancelledDisconnected),

            Self::User | Self::Closed => None,
        }
    }

    /// 诊断日志使用的原因类别名。
    pub const fn category(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Failure(_) => "failure",
            Self::Closed => "closed",
            Self::Disconnected => "disconnected",
            Self::Changed => "changed",
        }
    }
}

/// 无头写队列发出的增量事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteQueueEvent {
    /// 指定仓库的队列状态发生变化。
    LaneChanged {
        /// 仓库位置。
        location: EngineRepositoryLocation,

        /// 通道是否完全空闲。
        is_idle: bool,

        /// 是否有用户发起的写操作在执行或排队。
        has_user_write: bool,

        /// 当前正在执行的写操作描述符；轮到时还在刷新或询问用户时为 `None`。
        executing_operation: Option<OperationDescriptor>,

        /// 当前正在执行的写操作条目标识；空闲或非执行阶段为 `None`。
        executing_id: Option<String>,
    },

    /// 等待中的写操作未执行即结束。
    ItemEnded {
        /// 写操作条目唯一标识。
        id: String,

        /// 所属仓库位置。
        location: EngineRepositoryLocation,

        /// 结构化操作描述符。
        operation: OperationDescriptor,

        /// 未执行即结束的原因。
        reason: WriteQueueReason,
    },
}

/// 无头写队列引擎的最大 28 位推进令牌（回绕上界，确保可无损装入 64 位寄存器状态字）。
const MAX_ADVANCE_TOKEN: u64 = 0x0FFF_FFFF;

/// 驻留操作描述符表翻页容量上限（超出后轮转重建以防止长期运行内存增长）。
const MAX_INTERNED_OPERATIONS: usize = 1024;

/// 常驻空通道缓存上限，避免单仓库反复 `begin` / `finish` 触发哈希表节点释放与重分配。
const MAX_RETAINED_EMPTY_LANES: usize = 64;

/// 写队列状态转换后返回的单个仓库通道最新快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneStateSnapshot {
    /// 仓库位置。
    pub location: EngineRepositoryLocation,

    /// 通道是否完全空闲。
    pub is_idle: bool,

    /// 是否有用户发起的写操作在执行或排队。
    pub has_user_write: bool,

    /// 当前正在执行的写操作整数槽位标识；空闲或非执行阶段为 `0`。
    pub executing_slot_id: u32,
}

/// 整数槽位状态转换返回的纯标量结果（用于零分配 FFI 状态字回传）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SlotTransitionResult {
    /// 操作是否匹配并产生状态变更。
    pub did_change: bool,

    /// 对应仓库通道现已完全空闲。
    pub is_idle: bool,

    /// 对应仓库通道是否有用户写操作在执行或排队。
    pub has_user_write: bool,

    /// 弹出的下一项整数槽位标识；无推进项时为 `0`。
    pub next_slot_id: u32,

    /// 下一项刷新推进令牌；无推进项时为 `0`。
    pub advance_token: u64,

    /// 专用于 `resolve_turn_by_slot`：核对通过并切入执行态时为 `true`。
    pub started_executing: bool,
}

/// 整数槽位入队返回的纯标量结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SlotEnqueueResult {
    /// 需接收让路信号的正在执行的后台写操作整数槽位标识（无让路时为 `0`）。
    pub give_way_slot_id: u32,

    /// 对应仓库通道是否有用户写操作在执行或排队。
    pub has_user_write: bool,
}

/// 当前正在执行的写操作只读摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutingWriteInfo {
    /// 紧凑整数槽位标识（未使用快路径时为 `0`）。
    pub slot_id: u32,

    /// 写操作条目唯一标识。
    pub id: String,

    /// 所属仓库位置。
    pub location: EngineRepositoryLocation,

    /// 提交它的会话或句柄标识；无宿主会话的后台写入为 `None`。
    pub owner_id: Option<String>,

    /// 提交时会话的代次；无会话时为 `None`。
    pub owner_generation: Option<u64>,

    /// 结构化操作描述符。
    pub operation: OperationDescriptor,

    /// 是否不由用户直接发起（如自动获取）。
    pub is_background: bool,

    /// 是否改动工作区或索引。
    pub touches_working_copy: bool,
}

/// 提交写操作的纯值元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteQueueItemSpec {
    /// 紧凑整数槽位标识（纯 Rust 测试与默认构造传 `0`）。
    pub slot_id: u32,

    /// 写操作条目唯一标识（通过 `slot_id` 构造时可为空字符串）。
    pub id: String,

    /// 所属仓库位置。
    pub location: EngineRepositoryLocation,

    /// 提交它的会话或句柄标识；无宿主会话的后台写入为 `None`。
    pub owner_id: Option<String>,

    /// 提交时会话的代次；无会话时为 `None`。
    pub owner_generation: Option<u64>,

    /// 结构化操作描述符。
    pub operation: OperationDescriptor,

    /// 是否不由用户直接发起（如自动获取）。
    pub is_background: bool,

    /// 是否改动工作区或索引。
    pub touches_working_copy: bool,
}

impl WriteQueueItemSpec {
    /// 转换为只读的执行中写操作摘要。
    pub fn to_executing_info(&self) -> ExecutingWriteInfo {
        ExecutingWriteInfo {
            slot_id: self.slot_id,
            id: self.id.clone(),
            location: self.location.clone(),
            owner_id: self.owner_id.clone(),
            owner_generation: self.owner_generation,
            operation: self.operation.clone(),
            is_background: self.is_background,
            touches_working_copy: self.touches_working_copy,
        }
    }
}

/// 未执行即被移出队列的写操作记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndedWriteItem {
    /// 紧凑整数槽位标识（未使用快路径时为 `0`）。
    pub slot_id: u32,

    /// 写操作条目唯一标识。
    pub id: String,

    /// 所属仓库位置。
    pub location: EngineRepositoryLocation,

    /// 提交它的会话或句柄标识。
    pub owner_id: Option<String>,

    /// 结构化操作描述符。
    pub operation: OperationDescriptor,

    /// 未执行即结束的原因。
    pub reason: WriteQueueReason,
}

/// 通知驱动层等待前一项与下一项会话刷新完毕后再调用 `resolve_turn` 的推进票据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvanceRefreshTicket {
    /// 仓库位置。
    pub location: EngineRepositoryLocation,

    /// 刚结束的前一项写操作标识（由 `remove` 推进时为 `None`）。
    pub previous_id: Option<String>,

    /// 刚结束的前一项提交者标识。
    pub previous_owner_id: Option<String>,

    /// 即将轮到的下一项整数槽位标识（未使用快路径时为 `0`）。
    pub next_slot_id: u32,

    /// 即将轮到的下一项写操作标识。
    pub next_id: String,

    /// 下一项提交者标识。
    pub next_owner_id: Option<String>,

    /// 下一项提交时的会话代次。
    pub next_owner_generation: Option<u64>,

    /// 防止过期刷新回调误触发的单调推进令牌。
    pub advance_token: u64,
}

/// 状态转换返回的确定性动作集：被移除项列表、可选的下一步推进票据与通道状态快照。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WriteQueueOutcome {
    /// 本次转换移出队列的未执行项列表。
    pub ended: Vec<EndedWriteItem>,

    /// 若移除后队列头部出现待推进项，则附带新的推进票据。
    pub advance: Option<AdvanceRefreshTicket>,

    /// 状态转换后对应仓库通道的最新快照。
    pub lane_state: Option<LaneStateSnapshot>,
}

/// 排队入队后可能触发的后台让路通知信息。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnqueueOutcome {
    /// 需接收让路信号的正在执行的后台写操作整数槽位标识（无让路时为 `0`）。
    pub give_way_slot_id: u32,

    /// 需接收让路信号的正在执行的后台写操作标识。
    pub give_way_item_id: Option<String>,

    /// 触发让路的用户写操作描述符。
    pub give_way_to: Option<OperationDescriptor>,
}

/// `resolve_turn` 核对后的推进结果。
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum TurnResolution {
    /// 核对通过，且已置为执行中。
    StartExecuting,

    /// 因宿主失活记 `Closed` 或前提失效记 `Changed` 被移除，并可能携带下一步推进票据。
    Removed(WriteQueueOutcome),

    /// 等待刷新期间该项已被取消或替换，无操作。
    Stale,
}

/// 写队列增量事件订阅回调类型。
pub type WriteQueueEventSink = Arc<dyn Fn(WriteQueueEvent) + Send + Sync>;

/// 等待刷新回调类型。
pub type WaitForRefreshFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// 纯布尔前提检查回调类型。
pub type WritePredicateFn = Arc<dyn Fn() -> bool + Send + Sync>;

/// 轮到时开始执行回调类型；返回 `false` 表示需先询问用户并挂起轮次。
pub type StartWriteFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// 后台让路通知回调类型。
pub type GiveWayFn = Arc<dyn Fn(OperationDescriptor) + Send + Sync>;

/// 未执行即结束时的清理回调类型。
pub type EndWriteFn = Arc<dyn Fn(WriteQueueReason) + Send + Sync>;

/// 纯 Rust 异步任务驱动层使用的回调集合。
#[derive(Clone, Default)]
pub struct RustWriteTaskCallbacks {
    /// 轮到前等待提交方与前一项刷新完成。
    pub wait_for_refresh: Option<WaitForRefreshFn>,

    /// 轮到时判断提交会话是否仍然持有当前仓库；为空时默认为 `true`。
    pub is_owner_alive: Option<WritePredicateFn>,

    /// 轮到时的前提可用性核对；为空时默认为 `true`。
    pub is_available: Option<WritePredicateFn>,

    /// 轮到时开始执行；返回 `false` 表示正在询问用户并占住轮次；为空时默认为 `true`。
    pub start: Option<StartWriteFn>,

    /// 后台写操作执行期间给用户写操作让路的回调，队列保证只触发一次。
    pub on_give_way: Option<GiveWayFn>,

    /// 未执行即结束时的收尾回调。
    pub on_end: Option<EndWriteFn>,
}

impl fmt::Debug for RustWriteTaskCallbacks {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RustWriteTaskCallbacks")
            .field("has_wait_for_refresh", &self.wait_for_refresh.is_some())
            .field("has_is_owner_alive", &self.is_owner_alive.is_some())
            .field("has_is_available", &self.is_available.is_some())
            .field("has_start", &self.start.is_some())
            .field("has_on_give_way", &self.on_give_way.is_some())
            .field("has_on_end", &self.on_end.is_some())
            .finish()
    }
}

/// 当前槽位所处的执行阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CurrentPhase {
    /// 刚从 `pending` 弹出，正在等待前后会话刷新。
    Refreshing {
        /// 推进令牌。
        advance_token: u64,
    },

    /// 轮到时先询问用户（如 `asksToStash`），占住轮次但尚未执行。
    AskingUser,

    /// 正在执行 Git 写入。
    Executing,
}

impl CurrentPhase {
    /// 是否正处于 Git 写入执行中。
    const fn is_executing(self) -> bool {
        matches!(self, Self::Executing)
    }
}

/// 写队列通道内部存储的轻量条目元数据；经驻留快路径入队时不克隆位置或宿主字符串。
#[derive(Debug, Clone)]
struct StoredWriteSpec {
    /// 紧凑整数槽位标识（纯 Rust 测试与旧路径为 `0`）。
    slot_id: u32,

    /// 写操作条目字符串标识（快路径为空串）。
    id: String,

    /// 驻留宿主编码（`0` 表示无宿主或使用 `owner_fallback`）。
    owner_code: u32,

    /// 非驻留路径的宿主标识后备值。
    owner_fallback: Option<String>,

    /// 提交时会话代次。
    owner_generation: Option<u64>,

    /// 结构化操作描述符。
    operation: OperationDescriptor,

    /// 是否不由用户直接发起。
    is_background: bool,

    /// 是否改动工作区或索引。
    touches_working_copy: bool,
}

impl StoredWriteSpec {
    /// 从公开的 `WriteQueueItemSpec` 构造内部存储元数据。
    fn from_public(spec: WriteQueueItemSpec) -> Self {
        Self {
            slot_id: spec.slot_id,
            id: spec.id,
            owner_code: 0,
            owner_fallback: spec.owner_id,
            owner_generation: spec.owner_generation,
            operation: spec.operation,
            is_background: spec.is_background,
            touches_working_copy: spec.touches_working_copy,
        }
    }

    /// 返回用于事件展示的条目标识；未传字符串 ID 时回退为 `slot_id` 文本。
    fn resolved_id(&self) -> String {
        if !self.id.is_empty() {
            self.id.clone()
        } else if self.slot_id != 0 {
            self.slot_id.to_string()
        } else {
            String::new()
        }
    }

    /// 借用宿主标识字符串引用。
    fn owner_str<'a>(&'a self, intern: &'a InternTable) -> Option<&'a str> {
        if self.owner_code != 0 {
            intern.get_owner(self.owner_code)
        } else {
            self.owner_fallback.as_deref()
        }
    }

    /// 物化宿主标识所有权字符串。
    fn resolve_owner_id(&self, intern: &InternTable) -> Option<String> {
        self.owner_str(intern).map(str::to_owned)
    }

    /// 转换为只读的执行中写操作摘要。
    fn to_executing_info(
        &self,
        location: &EngineRepositoryLocation,
        intern: &InternTable,
    ) -> ExecutingWriteInfo {
        ExecutingWriteInfo {
            slot_id: self.slot_id,
            id: self.id.clone(),
            location: location.clone(),
            owner_id: self.resolve_owner_id(intern),
            owner_generation: self.owner_generation,
            operation: self.operation.clone(),
            is_background: self.is_background,
            touches_working_copy: self.touches_working_copy,
        }
    }
}

/// 通道当前占用槽位。
#[derive(Debug, Clone)]
struct CurrentSlot {
    /// 条目元数据。
    spec: StoredWriteSpec,

    /// 当前阶段。
    phase: CurrentPhase,

    /// 后台写操作是否已收到过让路信号。
    gave_way: bool,
}

/// 单个仓库的队列通道。
#[derive(Debug, Default)]
struct Lane {
    /// 正在执行，或轮到时正在等刷新、核对与询问用户的条目。
    current: Option<CurrentSlot>,

    /// 排队等待中的条目，按先进先出排列。
    pending: VecDeque<StoredWriteSpec>,
}

impl Lane {
    /// 通道是否完全空闲。
    fn is_empty(&self) -> bool {
        self.current.is_none() && self.pending.is_empty()
    }

    /// 是否有用户发起的写操作在执行或排队。
    fn has_user_write(&self) -> bool {
        !self.pending.is_empty()
            || self
                .current
                .as_ref()
                .is_some_and(|slot| !slot.spec.is_background)
    }

    /// 当前正在执行中的槽位标识；非执行阶段为 `0`。
    fn executing_slot_id(&self) -> u32 {
        self.current
            .as_ref()
            .filter(|slot| slot.phase.is_executing())
            .map_or(0, |slot| slot.spec.slot_id)
    }

    /// 构造当前通道状态对应的 `LaneChanged` 事件。
    fn lane_changed_event(&self, location: &EngineRepositoryLocation) -> WriteQueueEvent {
        let is_idle = self.is_empty();
        let has_user_write = self.has_user_write();
        let executing_slot = self
            .current
            .as_ref()
            .filter(|slot| slot.phase.is_executing());
        let executing_operation = executing_slot.map(|slot| slot.spec.operation.clone());
        let executing_id = executing_slot.map(|slot| slot.spec.resolved_id());

        WriteQueueEvent::LaneChanged {
            location: location.clone(),
            is_idle,
            has_user_write,
            executing_operation,
            executing_id,
        }
    }
}

/// 写队列状态内嵌的轻量驻留表，避免跨 FFI 重复加锁与路径字符串克隆。
struct InternTable {
    /// 已驻留的仓库位置（索引为 `id - 1`）。
    locations: Vec<EngineRepositoryLocation>,

    /// 仓库位置到整数代码的幂等映射。
    location_ids: HashMap<EngineRepositoryLocation, u32>,

    /// 已驻留的宿主标识（索引为 `id - 1`）。
    owners: Vec<String>,

    /// 宿主标识到整数代码的幂等映射。
    owner_ids: HashMap<String, u32>,

    /// 单调递增的操作描述符编码计数器（从 `1` 开始，绝不复用旧编码）。
    next_operation_code: u32,

    /// 当前代次操作描述符到整数代码的幂等映射。
    current_operation_ids: HashMap<OperationDescriptor, u32>,

    /// 当前代次操作描述符逆向表。
    current_operations: HashMap<u32, OperationDescriptor>,

    /// 上一代操作描述符逆向表，保证容量翻页后仍在缓存周期内的旧编码照常解析。
    previous_operations: HashMap<u32, OperationDescriptor>,
}

impl Default for InternTable {
    fn default() -> Self {
        Self {
            locations: Vec::new(),
            location_ids: HashMap::new(),
            owners: Vec::new(),
            owner_ids: HashMap::new(),
            next_operation_code: 1,
            current_operation_ids: HashMap::new(),
            current_operations: HashMap::new(),
            previous_operations: HashMap::new(),
        }
    }
}

impl InternTable {
    /// 幂等驻留仓库位置，返回从 `1` 开始递增的紧凑编码。
    fn intern_location(&mut self, location: EngineRepositoryLocation) -> u32 {
        if let Some(&id) = self.location_ids.get(&location) {
            return id;
        }

        let id = u32::try_from(self.locations.len() + 1).expect("location intern table overflow");
        self.locations.push(location.clone());
        self.location_ids.insert(location, id);
        id
    }

    /// 幂等驻留宿主标识；空串返回 `0`（代表 `None`）。
    fn intern_owner(&mut self, owner_id: String) -> u32 {
        if owner_id.is_empty() {
            return 0;
        }

        if let Some(&id) = self.owner_ids.get(&owner_id) {
            return id;
        }

        let id = u32::try_from(self.owners.len() + 1).expect("owner intern table overflow");
        self.owners.push(owner_id.clone());
        self.owner_ids.insert(owner_id, id);
        id
    }

    /// 驻留操作描述符；当前代次达到上限时翻页重建字典，确保容量有界且已分发编码继续有效。
    fn intern_operation(&mut self, operation: OperationDescriptor) -> u32 {
        if let Some(&code) = self.current_operation_ids.get(&operation) {
            return code;
        }

        if self.current_operation_ids.len() >= MAX_INTERNED_OPERATIONS {
            self.previous_operations = std::mem::take(&mut self.current_operations);
            self.current_operation_ids.clear();
        }

        let code = self.next_operation_code;
        self.next_operation_code = self.next_operation_code.wrapping_add(1).max(1);
        self.current_operation_ids.insert(operation.clone(), code);
        self.current_operations.insert(code, operation);
        code
    }

    /// 按仓库编码借用位置引用。
    fn get_location(&self, location_id: u32) -> Option<&EngineRepositoryLocation> {
        let index = usize::try_from(location_id.checked_sub(1)?).ok()?;
        self.locations.get(index)
    }

    /// 按宿主编码借用宿主标识；`0` 表示无宿主。
    fn get_owner(&self, owner_code: u32) -> Option<&str> {
        let index = usize::try_from(owner_code.checked_sub(1)?).ok()?;
        self.owners.get(index).map(String::as_str)
    }

    /// 按操作编码借用操作描述符。
    fn get_operation(&self, op_code: u32) -> Option<&OperationDescriptor> {
        self.current_operations
            .get(&op_code)
            .or_else(|| self.previous_operations.get(&op_code))
    }
}

/// 写队列引擎内部受互斥锁保护的完整状态。
struct WriteQueueState {
    /// 按仓库位置分桶的队列通道；常规容量内保留空通道供复用。
    lanes: HashMap<EngineRepositoryLocation, Lane>,

    /// 高频元数据的轻量整数驻留表。
    intern: InternTable,

    /// 单调递增的推进令牌生成器。
    next_advance_token: u64,

    /// 订阅者自增句柄计数。
    next_subscriber_id: u64,

    /// 引擎是否已关闭。
    closed: bool,

    /// 活跃事件订阅回调表。
    subscribers: HashMap<u64, WriteQueueEventSink>,

    /// 供纯 Rust 异步驱动层使用的按条目 ID 索引的回调表。
    async_callbacks: HashMap<String, RustWriteTaskCallbacks>,

    /// 正在同步执行 `start` 回调的条目 ID 集合，用于允许回调栈内同步调用 `resume` 而不误入 `AskingUser`。
    starting_items: HashSet<String>,

    /// 在 `start` 回调同步栈内已调用过 `resume` 的条目 ID 集合。
    sync_resumed_items: HashSet<String>,
}

impl Default for WriteQueueState {
    fn default() -> Self {
        Self {
            lanes: HashMap::new(),
            intern: InternTable::default(),
            next_advance_token: 1,
            next_subscriber_id: 1,
            closed: false,
            subscribers: HashMap::new(),
            async_callbacks: HashMap::new(),
            starting_items: HashSet::new(),
            sync_resumed_items: HashSet::new(),
        }
    }
}

impl WriteQueueState {
    /// 在 `1..=0x0FFF_FFFF` 范围循环递增分配推进令牌，确保无损装入 64 位状态字。
    fn allocate_token(&mut self) -> u64 {
        let token = self.next_advance_token;

        self.next_advance_token = if token >= MAX_ADVANCE_TOKEN {
            1
        } else {
            token + 1
        };

        token
    }

    /// 判断当前是否存在活跃事件订阅者（引擎关闭后视为无订阅者）。
    fn has_subscribers(&self) -> bool {
        !self.closed && !self.subscribers.is_empty()
    }

    /// 拷贝当前全部活跃事件订阅者；引擎已关闭时返回空切片。
    fn snapshot_sinks(&self) -> Vec<WriteQueueEventSink> {
        if !self.has_subscribers() {
            return Vec::new();
        }

        self.subscribers.values().cloned().collect()
    }

    /// 捕获指定仓库通道的最新状态快照（不存在或空闲时返回空闲快照）。
    fn lane_snapshot(&self, location: &EngineRepositoryLocation) -> LaneStateSnapshot {
        let Some(lane) = self.lanes.get(location).filter(|lane| !lane.is_empty()) else {
            return LaneStateSnapshot {
                location: location.clone(),
                is_idle: true,
                has_user_write: false,
                executing_slot_id: 0,
            };
        };

        LaneStateSnapshot {
            location: location.clone(),
            is_idle: false,
            has_user_write: lane.has_user_write(),
            executing_slot_id: lane.executing_slot_id(),
        }
    }

    /// 清理超限的空闲通道并在存在订阅者时构造 `LaneChanged` 事件。
    fn finish_lane_change(
        &mut self,
        location: &EngineRepositoryLocation,
    ) -> Option<WriteQueueEvent> {
        let is_empty = self.lanes.get(location)?.is_empty();

        if is_empty {
            if self.lanes.len() > MAX_RETAINED_EMPTY_LANES {
                self.lanes.remove(location);
            }

            if !self.has_subscribers() {
                return None;
            }

            return Some(WriteQueueEvent::LaneChanged {
                location: location.clone(),
                is_idle: true,
                has_user_write: false,
                executing_operation: None,
                executing_id: None,
            });
        }

        if !self.has_subscribers() {
            return None;
        }

        self.lanes
            .get(location)
            .map(|lane| lane.lane_changed_event(location))
    }

    /// 当 `current` 为空且 `pending` 非空时，弹出队首进入 `Refreshing` 并返回 `(next_slot_id, advance_token)`（零字符串分配）。
    fn pop_next_slot_for_refresh(
        &mut self,
        location: &EngineRepositoryLocation,
    ) -> Option<(u32, u64)> {
        let has_pending = self
            .lanes
            .get(location)
            .is_some_and(|lane| lane.current.is_none() && !lane.pending.is_empty());

        if !has_pending {
            return None;
        }

        let token = self.allocate_token();
        let lane = self
            .lanes
            .get_mut(location)
            .expect("lane verified present above");
        let next_spec = lane
            .pending
            .pop_front()
            .expect("pending verified non-empty above");
        let next_slot_id = next_spec.slot_id;

        lane.current = Some(CurrentSlot {
            spec: next_spec,
            phase: CurrentPhase::Refreshing {
                advance_token: token,
            },
            gave_way: false,
        });

        Some((next_slot_id, token))
    }

    /// 当 `current` 为空且 `pending` 非空时，弹出队首进入 `Refreshing` 并返回完整推进票据。
    fn pop_next_for_refresh(
        &mut self,
        location: &EngineRepositoryLocation,
        previous_id: Option<String>,
        previous_owner_id: Option<String>,
    ) -> Option<AdvanceRefreshTicket> {
        let (next_slot_id, token) = self.pop_next_slot_for_refresh(location)?;
        let next_spec = self
            .lanes
            .get(location)
            .and_then(|lane| lane.current.as_ref())
            .map(|slot| &slot.spec)?;

        let next_id = next_spec.id.clone();
        let next_owner_id = next_spec.resolve_owner_id(&self.intern);
        let next_owner_generation = next_spec.owner_generation;

        Some(AdvanceRefreshTicket {
            location: location.clone(),
            previous_id,
            previous_owner_id,
            next_slot_id,
            next_id,
            next_owner_id,
            next_owner_generation,
            advance_token: token,
        })
    }

    /// 移除指定仓库中匹配的未开始执行项（`pending` 及非 `Executing` 的 `current`），
    /// 并返回 `(outcome, events, sinks)` 供解锁后派发。
    fn remove_matching<F>(
        &mut self,
        location: &EngineRepositoryLocation,
        reason: WriteQueueReason,
        mut matches: F,
    ) -> (
        WriteQueueOutcome,
        Vec<WriteQueueEvent>,
        Vec<WriteQueueEventSink>,
    )
    where
        F: FnMut(&StoredWriteSpec, &InternTable) -> bool,
    {
        let Some(lane) = self.lanes.get_mut(location) else {
            return (WriteQueueOutcome::default(), Vec::new(), Vec::new());
        };

        let mut removed = Vec::new();

        if let Some(current) = lane.current.as_ref()
            && !current.phase.is_executing()
            && matches(&current.spec, &self.intern)
        {
            let taken = lane.current.take().expect("current verified present");
            removed.push(taken.spec);
        }

        let mut kept_pending = VecDeque::with_capacity(lane.pending.len());

        while let Some(spec) = lane.pending.pop_front() {
            if matches(&spec, &self.intern) {
                removed.push(spec);
            } else {
                kept_pending.push_back(spec);
            }
        }

        lane.pending = kept_pending;

        if removed.is_empty() {
            return (WriteQueueOutcome::default(), Vec::new(), Vec::new());
        }

        let mut events = Vec::new();
        let emit_events = self.has_subscribers();

        if let Some(lane_event) = self.finish_lane_change(location) {
            events.push(lane_event);
        }

        let mut ended = Vec::with_capacity(removed.len());

        for spec in removed {
            if emit_events {
                events.push(WriteQueueEvent::ItemEnded {
                    id: spec.resolved_id(),
                    location: location.clone(),
                    operation: spec.operation.clone(),
                    reason: reason.clone(),
                });
            }

            let owner_id = spec.resolve_owner_id(&self.intern);

            ended.push(EndedWriteItem {
                slot_id: spec.slot_id,
                id: spec.id,
                location: location.clone(),
                owner_id,
                operation: spec.operation,
                reason: reason.clone(),
            });
        }

        let advance = self.pop_next_for_refresh(location, None, None);

        if advance.is_some()
            && emit_events
            && let Some(lane) = self.lanes.get(location)
        {
            events.push(lane.lane_changed_event(location));
        }

        let lane_state = Some(self.lane_snapshot(location));
        let sinks = self.snapshot_sinks();

        (
            WriteQueueOutcome {
                ended,
                advance,
                lane_state,
            },
            events,
            sinks,
        )
    }
}

/// 跨窗口共享的无头仓库写队列引擎：线程安全，持锁绝不派发外部回调或记录诊断日志。
pub struct WriteQueueEngine {
    /// 受互斥锁保护的队列状态。
    state: Mutex<WriteQueueState>,
}

impl Default for WriteQueueEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WriteQueueEngine {
    /// 创建无头仓库写队列引擎。
    pub fn new() -> Self {
        Self {
            state: Mutex::new(WriteQueueState::default()),
        }
    }

    /// 注册队列增量事件订阅回调，返回订阅句柄；引擎已关闭时返回 `0`。
    pub fn subscribe(&self, sink: WriteQueueEventSink) -> u64 {
        let mut guard = self.state.lock().expect("write queue lock poisoned");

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

        let mut guard = self.state.lock().expect("write queue lock poisoned");
        guard.subscribers.remove(&id);
    }

    /// 仓库是否完全空闲（无执行中、也无排队的写操作）。
    pub fn is_idle(&self, location: &EngineRepositoryLocation) -> bool {
        !self
            .state
            .lock()
            .expect("write queue lock poisoned")
            .lanes
            .get(location)
            .is_some_and(|lane| !lane.is_empty())
    }

    /// 仓库是否有用户发起的写操作在执行或排队；仅有后台写操作执行时为 `false`。
    pub fn has_user_write(&self, location: &EngineRepositoryLocation) -> bool {
        let guard = self.state.lock().expect("write queue lock poisoned");

        let Some(lane) = guard.lanes.get(location) else {
            return false;
        };

        !lane.pending.is_empty()
            || lane
                .current
                .as_ref()
                .is_some_and(|slot| !slot.spec.is_background)
    }

    /// 仓库当前正在执行的写操作；轮到时还在刷新或询问用户的不算（返回 `None`）。
    pub fn executing(&self, location: &EngineRepositoryLocation) -> Option<ExecutingWriteInfo> {
        let guard = self.state.lock().expect("write queue lock poisoned");
        let lane = guard.lanes.get(location)?;
        let current = lane.current.as_ref()?;

        current
            .phase
            .is_executing()
            .then(|| current.spec.to_executing_info(location, &guard.intern))
    }

    /// 幂等驻留仓库位置，返回从 `1` 开始的整数编码。
    pub fn intern_location(&self, location: EngineRepositoryLocation) -> u32 {
        self.state
            .lock()
            .expect("write queue lock poisoned")
            .intern
            .intern_location(location)
    }

    /// 幂等驻留宿主标识；空字符串返回 `0`。
    pub fn intern_owner(&self, owner_id: String) -> u32 {
        self.state
            .lock()
            .expect("write queue lock poisoned")
            .intern
            .intern_owner(owner_id)
    }

    /// 驻留操作描述符，返回唯一整数编码。
    pub fn intern_operation(&self, operation: OperationDescriptor) -> u32 {
        self.state
            .lock()
            .expect("write queue lock poisoned")
            .intern
            .intern_operation(operation)
    }

    /// 仓库空闲时将条目登记为执行中并返回 `true`；不空闲时返回 `false`。
    pub fn begin(&self, spec: WriteQueueItemSpec) -> bool {
        let (accepted, event, sinks) = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");

            if guard
                .lanes
                .get(&spec.location)
                .is_some_and(|lane| !lane.is_empty())
            {
                return false;
            }

            let emit = guard.has_subscribers();
            let location = spec.location.clone();
            let slot = CurrentSlot {
                spec: StoredWriteSpec::from_public(spec),
                phase: CurrentPhase::Executing,
                gave_way: false,
            };

            let event = if let Some(lane) = guard.lanes.get_mut(&location) {
                lane.current = Some(slot);
                emit.then(|| lane.lane_changed_event(&location))
            } else {
                let lane = Lane {
                    current: Some(slot),
                    pending: VecDeque::new(),
                };
                let event = emit.then(|| lane.lane_changed_event(&location));
                guard.lanes.insert(location, lane);
                event
            };

            (true, event, guard.snapshot_sinks())
        };

        if let Some(event) = event {
            dispatch_events(std::slice::from_ref(&event), &sinks);
        }

        accepted
    }

    /// 单锁驻留快路径：直接凭整数驻留代码登记执行中（零路径与宿主字符串分配）。
    #[allow(clippy::too_many_arguments)]
    pub fn begin_interned(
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
        let (accepted, event, sinks) =
            {
                let mut guard = self.state.lock().expect("write queue lock poisoned");
                let emit = guard.has_subscribers();

                let WriteQueueState { lanes, intern, .. } = &mut *guard;

                let Some(loc_ref) = intern.get_location(location_id) else {
                    return false;
                };

                if lanes.get(loc_ref).is_some_and(|lane| !lane.is_empty()) {
                    return false;
                }

                let operation = intern.get_operation(op_code).cloned().unwrap_or(
                    OperationDescriptor::WorkingCopy(
                        super::operation::WorkingCopyOperationKind::Commit,
                    ),
                );

                let slot = CurrentSlot {
                    spec: StoredWriteSpec {
                        slot_id,
                        id: String::new(),
                        owner_code,
                        owner_fallback: None,
                        owner_generation: has_generation.then_some(owner_generation),
                        operation,
                        is_background,
                        touches_working_copy,
                    },
                    phase: CurrentPhase::Executing,
                    gave_way: false,
                };

                let event = if let Some(lane) = lanes.get_mut(loc_ref) {
                    lane.current = Some(slot);
                    emit.then(|| lane.lane_changed_event(loc_ref))
                } else {
                    let loc_key = loc_ref.clone();
                    let lane = Lane {
                        current: Some(slot),
                        pending: VecDeque::new(),
                    };
                    let event = emit.then(|| lane.lane_changed_event(&loc_key));
                    lanes.insert(loc_key, lane);
                    event
                };

                (true, event, guard.snapshot_sinks())
            };

        if let Some(event) = event {
            dispatch_events(std::slice::from_ref(&event), &sinks);
        }

        accepted
    }

    /// 紧凑整数槽位快路径：仓库空闲时登记执行中并返回 `true`。
    pub fn begin_by_slot(&self, spec: WriteQueueItemSpec) -> bool {
        self.begin(spec)
    }

    /// 将写操作排入仓库队列末尾；若当前正在执行的是后台写操作且尚未让路，则返回一次性的让路信号。
    pub fn enqueue(&self, spec: WriteQueueItemSpec) -> EnqueueOutcome {
        self.enqueue_internal(spec, false).0
    }

    /// 紧凑整数槽位快路径：将写操作排入仓库队列末尾，并返回让路槽位与通道用户写标记。
    pub fn enqueue_by_slot(&self, spec: WriteQueueItemSpec) -> SlotEnqueueResult {
        let (outcome, has_user_write) = self.enqueue_internal(spec, true);

        SlotEnqueueResult {
            give_way_slot_id: outcome.give_way_slot_id,
            has_user_write,
        }
    }

    /// 单锁驻留快路径：将写操作排入仓库队列末尾并返回让路槽位与通道用户写标记（零字符串分配）。
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_interned(
        &self,
        location_id: u32,
        slot_id: u32,
        owner_code: u32,
        owner_generation: u64,
        has_generation: bool,
        op_code: u32,
        is_background: bool,
        touches_working_copy: bool,
    ) -> SlotEnqueueResult {
        let (result, event, sinks) =
            {
                let mut guard = self.state.lock().expect("write queue lock poisoned");
                let emit = guard.has_subscribers();

                let WriteQueueState { lanes, intern, .. } = &mut *guard;

                let Some(loc_ref) = intern.get_location(location_id) else {
                    return SlotEnqueueResult::default();
                };

                let operation = intern.get_operation(op_code).cloned().unwrap_or(
                    OperationDescriptor::WorkingCopy(
                        super::operation::WorkingCopyOperationKind::Commit,
                    ),
                );

                let spec = StoredWriteSpec {
                    slot_id,
                    id: String::new(),
                    owner_code,
                    owner_fallback: None,
                    owner_generation: has_generation.then_some(owner_generation),
                    operation,
                    is_background,
                    touches_working_copy,
                };

                let lane = if let Some(existing) = lanes.get_mut(loc_ref) {
                    existing
                } else {
                    lanes.entry(loc_ref.clone()).or_default()
                };

                lane.pending.push_back(spec);

                let mut give_way_slot_id = 0;

                if !is_background
                    && let Some(current) = lane.current.as_mut()
                    && current.phase.is_executing()
                    && current.spec.is_background
                    && !current.gave_way
                {
                    current.gave_way = true;
                    give_way_slot_id = current.spec.slot_id;
                }

                let has_user_write = lane.has_user_write();
                let event = emit.then(|| lane.lane_changed_event(loc_ref));

                (
                    SlotEnqueueResult {
                        give_way_slot_id,
                        has_user_write,
                    },
                    event,
                    guard.snapshot_sinks(),
                )
            };

        if let Some(event) = event {
            dispatch_events(std::slice::from_ref(&event), &sinks);
        }

        result
    }

    /// 内部统一入队实现；`slot_only` 为 `true` 时跳过字符串标识与操作描述符拷贝。
    fn enqueue_internal(
        &self,
        spec: WriteQueueItemSpec,
        slot_only: bool,
    ) -> (EnqueueOutcome, bool) {
        let (outcome, has_user_write, event, sinks) = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");
            let emit = guard.has_subscribers();
            let location = spec.location.clone();
            let is_background = spec.is_background;
            let operation = (!slot_only && !is_background).then(|| spec.operation.clone());

            let lane = guard.lanes.entry(location.clone()).or_default();
            lane.pending.push_back(StoredWriteSpec::from_public(spec));

            let mut outcome = EnqueueOutcome::default();

            if !is_background
                && let Some(current) = lane.current.as_mut()
                && current.phase.is_executing()
                && current.spec.is_background
                && !current.gave_way
            {
                current.gave_way = true;
                outcome.give_way_slot_id = current.spec.slot_id;

                if !slot_only {
                    outcome.give_way_item_id = Some(current.spec.id.clone());
                    outcome.give_way_to = operation;
                }
            }

            let has_user_write = lane.has_user_write();
            let event = emit.then(|| lane.lane_changed_event(&location));
            (outcome, has_user_write, event, guard.snapshot_sinks())
        };

        if let Some(event) = event {
            dispatch_events(std::slice::from_ref(&event), &sinks);
        }

        (outcome, has_user_write)
    }

    /// 轮到时在询问用户的写操作获得确认后转为执行中；已被取消、取代或已在执行时返回 `false`。
    pub fn resume(&self, location: &EngineRepositoryLocation, item_id: &str) -> bool {
        {
            let mut guard = self.state.lock().expect("write queue lock poisoned");

            if guard.starting_items.contains(item_id) {
                guard.sync_resumed_items.insert(item_id.to_owned());
                return true;
            }
        }

        self.transition_current_phase(
            location,
            0,
            item_id,
            CurrentPhase::AskingUser,
            CurrentPhase::Executing,
        )
    }

    /// 紧凑整数槽位快路径：询问确认后转为执行中，并返回是否变更。
    pub fn resume_by_slot(&self, location: &EngineRepositoryLocation, slot_id: u32) -> bool {
        self.transition_current_phase(
            location,
            slot_id,
            "",
            CurrentPhase::AskingUser,
            CurrentPhase::Executing,
        )
    }

    /// 单锁驻留快路径：询问确认后转为执行中。
    pub fn resume_interned(&self, location_id: u32, slot_id: u32) -> bool {
        self.transition_interned_phase(
            location_id,
            slot_id,
            CurrentPhase::AskingUser,
            CurrentPhase::Executing,
        )
    }

    /// 当执行中条目需要弹出询问（如 `asksToStash`）时挂起为 `AskingUser`，占住轮次但不计入执行中。
    pub fn hold_turn_for_prompt(&self, location: &EngineRepositoryLocation, item_id: &str) -> bool {
        self.transition_current_phase(
            location,
            0,
            item_id,
            CurrentPhase::Executing,
            CurrentPhase::AskingUser,
        )
    }

    /// 紧凑整数槽位快路径：将执行中条目挂起为 `AskingUser`。
    pub fn hold_turn_by_slot(&self, location: &EngineRepositoryLocation, slot_id: u32) -> bool {
        self.transition_current_phase(
            location,
            slot_id,
            "",
            CurrentPhase::Executing,
            CurrentPhase::AskingUser,
        )
    }

    /// 单锁驻留快路径：将执行中条目挂起为 `AskingUser`。
    pub fn hold_turn_interned(&self, location_id: u32, slot_id: u32) -> bool {
        self.transition_interned_phase(
            location_id,
            slot_id,
            CurrentPhase::Executing,
            CurrentPhase::AskingUser,
        )
    }

    /// 单锁驻留快路径：按驻留仓库代码切换当前槽位阶段（零路径克隆）。
    fn transition_interned_phase(
        &self,
        location_id: u32,
        slot_id: u32,
        expected: CurrentPhase,
        next: CurrentPhase,
    ) -> bool {
        let (changed, event, sinks) = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");
            let emit = guard.has_subscribers();

            let Some(location) = guard.intern.get_location(location_id).cloned() else {
                return false;
            };

            let Some(lane) = guard.lanes.get_mut(&location) else {
                return false;
            };

            let Some(current) = lane.current.as_mut() else {
                return false;
            };

            if current.spec.slot_id != slot_id || current.phase != expected {
                return false;
            }

            current.phase = next;
            let event = emit.then(|| lane.lane_changed_event(&location));
            (true, event, guard.snapshot_sinks())
        };

        if let Some(event) = event {
            dispatch_events(std::slice::from_ref(&event), &sinks);
        }

        changed
    }

    /// 共享当前槽位阶段切换辅助；当 `slot_id != 0` 时直接按整数比较匹配。
    fn transition_current_phase(
        &self,
        location: &EngineRepositoryLocation,
        slot_id: u32,
        item_id: &str,
        expected: CurrentPhase,
        next: CurrentPhase,
    ) -> bool {
        let (changed, event, sinks) = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");

            let emit = guard.has_subscribers();

            let Some(lane) = guard.lanes.get_mut(location) else {
                return false;
            };

            let Some(current) = lane.current.as_mut() else {
                return false;
            };

            let matches = if slot_id != 0 {
                current.spec.slot_id == slot_id
            } else {
                current.spec.id == item_id
            };

            if !matches || current.phase != expected {
                return false;
            }

            current.phase = next;
            let event = emit.then(|| lane.lane_changed_event(location));
            (true, event, guard.snapshot_sinks())
        };

        if let Some(event) = event {
            dispatch_events(std::slice::from_ref(&event), &sinks);
        }

        changed
    }

    /// 执行中的写操作结束：清空当前槽位，返回是否匹配并移除当前槽位及可选的下一项推进票据。
    pub fn finish_checked(
        &self,
        location: &EngineRepositoryLocation,
        item_id: &str,
    ) -> (bool, Option<AdvanceRefreshTicket>) {
        let (result, ticket) = self.finish_internal(location, 0, item_id, true);
        (result.did_change, ticket)
    }

    /// 紧凑整数槽位快路径：结束当前槽位并返回纯标量通道状态与下一项推进票据。
    pub fn finish_by_slot(
        &self,
        location: &EngineRepositoryLocation,
        slot_id: u32,
    ) -> SlotTransitionResult {
        self.finish_internal(location, slot_id, "", false).0
    }

    /// 单锁驻留快路径：直接凭驻留仓库代码结束当前槽位（常规无订阅期零路径克隆）。
    pub fn finish_interned(&self, location_id: u32, slot_id: u32) -> SlotTransitionResult {
        let location = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");

            if !guard.has_subscribers() {
                // 无订阅者快路径：完全避免 `EngineRepositoryLocation` 克隆。
                let token = guard.next_advance_token;
                let mut used_token = false;

                let (next_slot_id, is_idle, has_user_write) = {
                    let WriteQueueState { lanes, intern, .. } = &mut *guard;

                    let Some(loc) = intern.get_location(location_id) else {
                        return SlotTransitionResult::default();
                    };

                    let Some(lane) = lanes.get_mut(loc) else {
                        return SlotTransitionResult::default();
                    };

                    if !lane
                        .current
                        .as_ref()
                        .is_some_and(|slot| slot.spec.slot_id == slot_id)
                    {
                        return SlotTransitionResult::default();
                    }

                    lane.current = None;

                    let next_slot_id = if let Some(next_spec) = lane.pending.pop_front() {
                        let next_id = next_spec.slot_id;
                        used_token = true;
                        lane.current = Some(CurrentSlot {
                            spec: next_spec,
                            phase: CurrentPhase::Refreshing {
                                advance_token: token,
                            },
                            gave_way: false,
                        });
                        next_id
                    } else {
                        0
                    };

                    (next_slot_id, lane.is_empty(), lane.has_user_write())
                };

                if used_token {
                    guard.next_advance_token = if token >= MAX_ADVANCE_TOKEN {
                        1
                    } else {
                        token + 1
                    };
                }

                if is_idle && guard.lanes.len() > MAX_RETAINED_EMPTY_LANES {
                    let loc = guard.intern.get_location(location_id).cloned();

                    if let Some(loc) = loc {
                        guard.lanes.remove(&loc);
                    }
                }

                return SlotTransitionResult {
                    did_change: true,
                    is_idle,
                    has_user_write,
                    next_slot_id,
                    advance_token: if used_token { token } else { 0 },
                    started_executing: false,
                };
            }

            let Some(loc) = guard.intern.get_location(location_id).cloned() else {
                return SlotTransitionResult::default();
            };

            loc
        };

        self.finish_by_slot(&location, slot_id)
    }

    /// 共享结束当前槽位实现。
    fn finish_internal(
        &self,
        location: &EngineRepositoryLocation,
        slot_id: u32,
        item_id: &str,
        need_ticket: bool,
    ) -> (SlotTransitionResult, Option<AdvanceRefreshTicket>) {
        let (result, ticket, events, sinks) = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");

            let Some(lane) = guard.lanes.get_mut(location) else {
                return (SlotTransitionResult::default(), None);
            };

            let matches = lane.current.as_ref().is_some_and(|slot| {
                if slot_id != 0 {
                    slot.spec.slot_id == slot_id
                } else {
                    slot.spec.id == item_id
                }
            });

            if !matches {
                return (SlotTransitionResult::default(), None);
            }

            let finished_slot = lane.current.take().expect("current verified present");

            let (next_slot_id, advance_token, ticket) = if need_ticket {
                let owner_id = finished_slot.spec.resolve_owner_id(&guard.intern);
                let ticket =
                    guard.pop_next_for_refresh(location, Some(finished_slot.spec.id), owner_id);
                let pair = ticket
                    .as_ref()
                    .map_or((0, 0), |t| (t.next_slot_id, t.advance_token));
                (pair.0, pair.1, ticket)
            } else {
                let pair = guard.pop_next_slot_for_refresh(location).unwrap_or((0, 0));
                (pair.0, pair.1, None)
            };

            let mut events = Vec::new();

            if let Some(event) = guard.finish_lane_change(location) {
                events.push(event);
            }

            let lane_after = guard.lanes.get(location);
            let is_idle = lane_after.is_none_or(Lane::is_empty);
            let has_user_write = lane_after.is_some_and(Lane::has_user_write);

            let result = SlotTransitionResult {
                did_change: true,
                is_idle,
                has_user_write,
                next_slot_id,
                advance_token,
                started_executing: false,
            };

            (result, ticket, events, guard.snapshot_sinks())
        };

        dispatch_events(&events, &sinks);
        (result, ticket)
    }

    /// 执行中的写操作结束：清空当前槽位，若队列还有待执行项则弹出队首进入 `Refreshing` 并返回推进票据。
    pub fn finish(
        &self,
        location: &EngineRepositoryLocation,
        item_id: &str,
    ) -> Option<AdvanceRefreshTicket> {
        self.finish_checked(location, item_id).1
    }

    /// 会话刷新结束后核对轮次：宿主失活记 `Closed`，前提不符记 `Changed`，均通过则进入执行中。
    pub fn resolve_turn(
        &self,
        location: &EngineRepositoryLocation,
        item_id: &str,
        advance_token: u64,
        owner_alive: bool,
        available: bool,
    ) -> TurnResolution {
        self.resolve_turn_internal(
            location,
            0,
            item_id,
            advance_token,
            owner_alive,
            available,
            true,
        )
        .0
    }

    /// 紧凑整数槽位快路径：核对刷新轮次并返回纯标量通道状态。
    pub fn resolve_turn_by_slot(
        &self,
        location: &EngineRepositoryLocation,
        slot_id: u32,
        advance_token: u64,
        owner_alive: bool,
        available: bool,
    ) -> SlotTransitionResult {
        self.resolve_turn_internal(
            location,
            slot_id,
            "",
            advance_token,
            owner_alive,
            available,
            false,
        )
        .1
    }

    /// 单锁驻留快路径：直接凭驻留仓库代码核对刷新轮次。
    pub fn resolve_turn_interned(
        &self,
        location_id: u32,
        slot_id: u32,
        advance_token: u64,
        owner_alive: bool,
        available: bool,
    ) -> SlotTransitionResult {
        let location = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");

            if !guard.has_subscribers() && owner_alive && available {
                let WriteQueueState { lanes, intern, .. } = &mut *guard;

                let Some(loc) = intern.get_location(location_id) else {
                    return SlotTransitionResult::default();
                };

                let Some(lane) = lanes.get_mut(loc) else {
                    return SlotTransitionResult::default();
                };

                let Some(current) = lane.current.as_mut() else {
                    return SlotTransitionResult::default();
                };

                if current.spec.slot_id != slot_id
                    || current.phase != (CurrentPhase::Refreshing { advance_token })
                {
                    return SlotTransitionResult::default();
                }

                current.phase = CurrentPhase::Executing;

                return SlotTransitionResult {
                    did_change: true,
                    is_idle: false,
                    has_user_write: lane.has_user_write(),
                    next_slot_id: 0,
                    advance_token: 0,
                    started_executing: true,
                };
            }

            let Some(loc) = guard.intern.get_location(location_id).cloned() else {
                return SlotTransitionResult::default();
            };

            loc
        };

        self.resolve_turn_by_slot(&location, slot_id, advance_token, owner_alive, available)
    }

    /// 共享刷新轮次核对实现。
    #[allow(clippy::too_many_arguments)]
    fn resolve_turn_internal(
        &self,
        location: &EngineRepositoryLocation,
        slot_id: u32,
        item_id: &str,
        advance_token: u64,
        owner_alive: bool,
        available: bool,
        need_outcome: bool,
    ) -> (TurnResolution, SlotTransitionResult) {
        let (resolution, slot_result, outcome_for_diag, events, sinks) = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");
            let emit = guard.has_subscribers();

            let is_matching_refresh = guard.lanes.get(location).is_some_and(|lane| {
                lane.current.as_ref().is_some_and(|slot| {
                    let matches_id = if slot_id != 0 {
                        slot.spec.slot_id == slot_id
                    } else {
                        slot.spec.id == item_id
                    };

                    matches_id && slot.phase == CurrentPhase::Refreshing { advance_token }
                })
            });

            if !is_matching_refresh {
                return (TurnResolution::Stale, SlotTransitionResult::default());
            }

            if !owner_alive || !available {
                let reason = if owner_alive {
                    WriteQueueReason::Changed
                } else {
                    WriteQueueReason::Closed
                };

                let (outcome, events, sinks) =
                    guard.remove_matching(location, reason, |spec, _| {
                        if slot_id != 0 {
                            spec.slot_id == slot_id
                        } else {
                            spec.id == item_id
                        }
                    });

                let (is_idle, has_user_write) = outcome
                    .lane_state
                    .as_ref()
                    .map_or((true, false), |s| (s.is_idle, s.has_user_write));
                let (next_slot_id, next_token) = outcome
                    .advance
                    .as_ref()
                    .map_or((0, 0), |t| (t.next_slot_id, t.advance_token));

                let slot_result = SlotTransitionResult {
                    did_change: true,
                    is_idle,
                    has_user_write,
                    next_slot_id,
                    advance_token: next_token,
                    started_executing: false,
                };

                let resolution = if need_outcome {
                    TurnResolution::Removed(outcome.clone())
                } else {
                    TurnResolution::Stale
                };

                (resolution, slot_result, Some(outcome), events, sinks)
            } else {
                let lane = guard
                    .lanes
                    .get_mut(location)
                    .expect("lane verified present above");
                let current = lane
                    .current
                    .as_mut()
                    .expect("current verified present above");
                current.phase = CurrentPhase::Executing;

                let has_user_write = lane.has_user_write();
                let events = if emit {
                    vec![lane.lane_changed_event(location)]
                } else {
                    Vec::new()
                };

                let slot_result = SlotTransitionResult {
                    did_change: true,
                    is_idle: false,
                    has_user_write,
                    next_slot_id: 0,
                    advance_token: 0,
                    started_executing: true,
                };

                (
                    TurnResolution::StartExecuting,
                    slot_result,
                    None,
                    events,
                    guard.snapshot_sinks(),
                )
            }
        };

        if let Some(outcome) = outcome_for_diag {
            emit_ended_diagnostics(&outcome.ended);
        }

        dispatch_events(&events, &sinks);
        (resolution, slot_result)
    }

    /// 按当前槽位条目 ID 报告执行失败：后台写操作不级联取消，用户写操作以 `Failure` 取消同仓库全部未执行项。
    pub fn failed(&self, location: &EngineRepositoryLocation, item_id: &str) -> WriteQueueOutcome {
        self.failed_internal(location, 0, item_id)
    }

    /// 紧凑整数槽位快路径：按当前槽位整数标识报告执行失败。
    pub fn failed_by_slot(
        &self,
        location: &EngineRepositoryLocation,
        slot_id: u32,
    ) -> WriteQueueOutcome {
        self.failed_internal(location, slot_id, "")
    }

    /// 单锁驻留快路径：直接凭驻留仓库代码报告执行失败。
    pub fn failed_interned(&self, location_id: u32, slot_id: u32) -> WriteQueueOutcome {
        let location = {
            let guard = self.state.lock().expect("write queue lock poisoned");

            let Some(loc) = guard.intern.get_location(location_id).cloned() else {
                return WriteQueueOutcome::default();
            };

            loc
        };

        self.failed_by_slot(&location, slot_id)
    }

    /// 共享失败报告实现。
    fn failed_internal(
        &self,
        location: &EngineRepositoryLocation,
        slot_id: u32,
        item_id: &str,
    ) -> WriteQueueOutcome {
        let lookup = {
            let guard = self.state.lock().expect("write queue lock poisoned");

            guard.lanes.get(location).and_then(|lane| {
                lane.current
                    .as_ref()
                    .filter(|slot| {
                        if slot_id != 0 {
                            slot.spec.slot_id == slot_id
                        } else {
                            slot.spec.id == item_id
                        }
                    })
                    .map(|slot| (slot.spec.operation.clone(), slot.spec.is_background))
            })
        };

        let Some((operation, is_background)) = lookup else {
            return WriteQueueOutcome::default();
        };

        self.failed_operation(location, operation, is_background)
    }

    /// 直接传入失败项操作描述符与后台标记进行失败级联处理。
    pub fn failed_operation(
        &self,
        location: &EngineRepositoryLocation,
        operation: OperationDescriptor,
        is_background: bool,
    ) -> WriteQueueOutcome {
        if is_background {
            return WriteQueueOutcome::default();
        }

        self.remove_and_dispatch(location, WriteQueueReason::Failure(operation), |_, _| true)
    }

    /// 取消指定的未开始执行写操作。
    pub fn cancel(&self, location: &EngineRepositoryLocation, item_id: &str) -> WriteQueueOutcome {
        self.remove_and_dispatch(location, WriteQueueReason::User, |spec, _| {
            spec.id == item_id
        })
    }

    /// 紧凑整数槽位快路径：取消指定的未开始执行写操作并返回纯标量通道状态。
    pub fn cancel_by_slot(
        &self,
        location: &EngineRepositoryLocation,
        slot_id: u32,
    ) -> SlotTransitionResult {
        let outcome = self.remove_and_dispatch(location, WriteQueueReason::User, |spec, _| {
            spec.slot_id == slot_id
        });

        if outcome.ended.is_empty() {
            return SlotTransitionResult::default();
        }

        let (is_idle, has_user_write) = outcome
            .lane_state
            .as_ref()
            .map_or((true, false), |s| (s.is_idle, s.has_user_write));
        let (next_slot_id, advance_token) = outcome
            .advance
            .as_ref()
            .map_or((0, 0), |t| (t.next_slot_id, t.advance_token));

        SlotTransitionResult {
            did_change: true,
            is_idle,
            has_user_write,
            next_slot_id,
            advance_token,
            started_executing: false,
        }
    }

    /// 单锁驻留快路径：直接凭驻留仓库代码取消指定的未开始执行写操作。
    pub fn cancel_interned(&self, location_id: u32, slot_id: u32) -> SlotTransitionResult {
        let (removed_op, result, location_fallback) = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");

            if !guard.has_subscribers() {
                let WriteQueueState {
                    lanes,
                    intern,
                    next_advance_token,
                    ..
                } = &mut *guard;

                let Some(loc) = intern.get_location(location_id) else {
                    return SlotTransitionResult::default();
                };

                let Some(lane) = lanes.get_mut(loc) else {
                    return SlotTransitionResult::default();
                };

                let mut removed_op: Option<OperationDescriptor> = None;

                if let Some(current) = lane.current.as_ref()
                    && !current.phase.is_executing()
                    && current.spec.slot_id == slot_id
                {
                    removed_op = Some(
                        lane.current
                            .take()
                            .expect("verified present")
                            .spec
                            .operation,
                    );
                } else if let Some(pos) = lane.pending.iter().position(|s| s.slot_id == slot_id) {
                    removed_op = lane.pending.remove(pos).map(|s| s.operation);
                }

                let Some(op) = removed_op else {
                    return SlotTransitionResult::default();
                };

                let mut next_slot_id = 0;
                let mut advance_token = 0;

                if lane.current.is_none()
                    && let Some(next_spec) = lane.pending.pop_front()
                {
                    let token = *next_advance_token;
                    *next_advance_token = if token >= MAX_ADVANCE_TOKEN {
                        1
                    } else {
                        token + 1
                    };
                    next_slot_id = next_spec.slot_id;
                    advance_token = token;
                    lane.current = Some(CurrentSlot {
                        spec: next_spec,
                        phase: CurrentPhase::Refreshing {
                            advance_token: token,
                        },
                        gave_way: false,
                    });
                }

                let is_idle = lane.is_empty();
                let has_user_write = lane.has_user_write();

                if is_idle && lanes.len() > MAX_RETAINED_EMPTY_LANES {
                    let loc = intern.get_location(location_id).cloned();

                    if let Some(loc) = loc {
                        lanes.remove(&loc);
                    }
                }

                (
                    Some(op),
                    SlotTransitionResult {
                        did_change: true,
                        is_idle,
                        has_user_write,
                        next_slot_id,
                        advance_token,
                        started_executing: false,
                    },
                    None,
                )
            } else {
                let loc = guard.intern.get_location(location_id).cloned();
                (None, SlotTransitionResult::default(), loc)
            }
        };

        if let Some(op) = removed_op {
            emit_diagnostic(
                "RepositoryWriteQueue",
                DiagnosticLevel::Info,
                "排队的写操作没有执行",
                &[
                    DiagnosticEntry {
                        label: "operation".to_owned(),
                        value: DiagnosticField::Public(op.log_name()),
                    },
                    DiagnosticEntry {
                        label: "reason".to_owned(),
                        value: DiagnosticField::Public(
                            WriteQueueReason::User.category().to_owned(),
                        ),
                    },
                ],
            );

            return result;
        }

        let Some(location) = location_fallback else {
            return SlotTransitionResult::default();
        };

        self.cancel_by_slot(&location, slot_id)
    }

    /// 服务器仓库断开连接：取消全部尚未执行的条目，不在重连后继续执行。
    pub fn disconnected(&self, location: &EngineRepositoryLocation) -> WriteQueueOutcome {
        self.remove_and_dispatch(location, WriteQueueReason::Disconnected, |_, _| true)
    }

    /// 指定会话或句柄关闭或切换仓库：仅移除该 `owner_id` 提交的未执行项，其它会话条目保留并按序推进。
    pub fn closed_owner(
        &self,
        owner_id: &str,
        location: &EngineRepositoryLocation,
    ) -> WriteQueueOutcome {
        self.remove_and_dispatch(location, WriteQueueReason::Closed, |spec, intern| {
            spec.owner_str(intern) == Some(owner_id)
        })
    }

    /// 取消全部活跃仓库中尚未执行的条目，供应用退出或引擎关闭调用。
    pub fn cancel_all_pending(&self) -> Vec<WriteQueueOutcome> {
        let locations: Vec<EngineRepositoryLocation> = self
            .state
            .lock()
            .expect("write queue lock poisoned")
            .lanes
            .iter()
            .filter(|(_, lane)| !lane.is_empty())
            .map(|(loc, _)| loc.clone())
            .collect();

        let mut outcomes = Vec::new();

        for location in locations {
            let outcome =
                self.remove_and_dispatch(&location, WriteQueueReason::Closed, |_, _| true);

            if !outcome.ended.is_empty() || outcome.advance.is_some() {
                outcomes.push(outcome);
            }
        }

        outcomes
    }

    /// 显式关闭写队列引擎：取消所有等待条目、清理异步回调并关闭订阅者表。
    pub fn close(&self) -> Vec<WriteQueueOutcome> {
        let outcomes = self.cancel_all_pending();

        let callbacks = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");
            guard.closed = true;
            guard.subscribers.clear();
            let drained: Vec<RustWriteTaskCallbacks> =
                guard.async_callbacks.drain().map(|(_, cb)| cb).collect();
            drained
        };

        for cb in callbacks {
            if let Some(on_end) = cb.on_end {
                on_end(WriteQueueReason::Closed);
            }
        }

        outcomes
    }

    /// 纯 Rust 异步任务接口：空闲时立即开始执行（支持 `start` 返回 `false` 挂起询问），否则排入队列并触发后台让路。
    pub fn submit_async(
        self: &Arc<Self>,
        spec: WriteQueueItemSpec,
        callbacks: RustWriteTaskCallbacks,
    ) -> bool {
        let item_id = spec.id.clone();
        let location = spec.location.clone();
        let start_fn = callbacks.start.clone();

        {
            let mut guard = self.state.lock().expect("write queue lock poisoned");

            if guard.closed {
                return false;
            }

            guard
                .async_callbacks
                .insert(item_id.clone(), callbacks.clone());
        }

        if self.begin(spec.clone()) {
            {
                let mut guard = self.state.lock().expect("write queue lock poisoned");
                guard.starting_items.insert(item_id.clone());
                guard.sync_resumed_items.remove(&item_id);
            }

            let started = start_fn.as_ref().is_none_or(|func| func(&item_id));

            let was_sync_resumed = {
                let mut guard = self.state.lock().expect("write queue lock poisoned");
                guard.starting_items.remove(&item_id);
                guard.sync_resumed_items.remove(&item_id)
            };

            if !started && !was_sync_resumed {
                self.hold_turn_for_prompt(&location, &item_id);
            }

            return true;
        }

        let enqueue_outcome = self.enqueue(spec);

        if let (Some(give_way_id), Some(give_way_to)) = (
            enqueue_outcome.give_way_item_id,
            enqueue_outcome.give_way_to,
        ) {
            let give_way_fn = self
                .state
                .lock()
                .expect("write queue lock poisoned")
                .async_callbacks
                .get(&give_way_id)
                .and_then(|cb| cb.on_give_way.clone());

            if let Some(func) = give_way_fn {
                func(give_way_to);
            }
        }

        false
    }

    /// 纯 Rust 异步任务接口：结束执行中的项并自动在共享 Tokio 运行时推进后续队列。
    pub fn finish_async(
        self: &Arc<Self>,
        location: &EngineRepositoryLocation,
        item_id: &str,
    ) -> bool {
        let ticket = self.finish(location, item_id);

        let previous_wait = self
            .state
            .lock()
            .expect("write queue lock poisoned")
            .async_callbacks
            .remove(item_id)
            .and_then(|cb| cb.wait_for_refresh);

        if let Some(ticket) = ticket {
            let engine = Arc::clone(self);
            runtime::spawn(async move {
                drive_advance_loop(engine, ticket, previous_wait).await;
            });
            return true;
        }

        false
    }

    /// 纯 Rust 异步任务接口：取消指定未执行项，派发 `on_end` 并自动推进下一项。
    pub fn cancel_async(
        self: &Arc<Self>,
        location: &EngineRepositoryLocation,
        item_id: &str,
    ) -> WriteQueueOutcome {
        let outcome = self.cancel(location, item_id);
        self.dispatch_async_outcome(&outcome);
        outcome
    }

    /// 纯 Rust 异步任务接口：报告执行失败，派发级联 `on_end` 并自动推进下一项。
    pub fn failed_async(
        self: &Arc<Self>,
        location: &EngineRepositoryLocation,
        item_id: &str,
    ) -> WriteQueueOutcome {
        let outcome = self.failed(location, item_id);
        self.dispatch_async_outcome(&outcome);
        outcome
    }

    /// 纯 Rust 异步任务接口：报告远端断线，派发 `on_end` 并清空待执行队列。
    pub fn disconnected_async(
        self: &Arc<Self>,
        location: &EngineRepositoryLocation,
    ) -> WriteQueueOutcome {
        let outcome = self.disconnected(location);
        self.dispatch_async_outcome(&outcome);
        outcome
    }

    /// 纯 Rust 异步任务接口：通知宿主窗口关闭，派发 `on_end` 并自动推进其它会话项。
    pub fn closed_owner_async(
        self: &Arc<Self>,
        owner_id: &str,
        location: &EngineRepositoryLocation,
    ) -> WriteQueueOutcome {
        let outcome = self.closed_owner(owner_id, location);
        self.dispatch_async_outcome(&outcome);
        outcome
    }

    /// 在已持锁外部派发异步任务 `on_end` 回调，并按需派生下一项刷新推进任务。
    fn dispatch_async_outcome(self: &Arc<Self>, outcome: &WriteQueueOutcome) {
        let ended_callbacks = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");
            let mut pairs = Vec::with_capacity(outcome.ended.len());

            for ended in &outcome.ended {
                if let Some(cb) = guard.async_callbacks.remove(&ended.id)
                    && let Some(on_end) = cb.on_end
                {
                    pairs.push((on_end, ended.reason.clone()));
                }
            }

            pairs
        };

        for (on_end, reason) in ended_callbacks {
            on_end(reason);
        }

        if let Some(ticket) = outcome.advance.clone() {
            let engine = Arc::clone(self);
            runtime::spawn(async move {
                drive_advance_loop(engine, ticket, None).await;
            });
        }
    }

    /// 执行匹配移除并在解锁后派发诊断日志与订阅事件。
    fn remove_and_dispatch<F>(
        &self,
        location: &EngineRepositoryLocation,
        reason: WriteQueueReason,
        matches: F,
    ) -> WriteQueueOutcome
    where
        F: FnMut(&StoredWriteSpec, &InternTable) -> bool,
    {
        let (outcome, events, sinks) = {
            let mut guard = self.state.lock().expect("write queue lock poisoned");
            guard.remove_matching(location, reason, matches)
        };

        emit_ended_diagnostics(&outcome.ended);
        dispatch_events(&events, &sinks);
        outcome
    }
}

/// 在共享 Tokio 运行时上循环衔接 `AdvanceRefreshTicket -> wait_for_refresh -> resolve_turn -> start`。
async fn drive_advance_loop(
    engine: Arc<WriteQueueEngine>,
    mut ticket: AdvanceRefreshTicket,
    mut previous_wait: Option<WaitForRefreshFn>,
) {
    loop {
        if let Some(wait_prev) = previous_wait.take() {
            wait_prev().await;
        }

        let next_callbacks = {
            engine
                .state
                .lock()
                .expect("write queue lock poisoned")
                .async_callbacks
                .get(&ticket.next_id)
                .cloned()
        };

        if let Some(wait_next) = next_callbacks
            .as_ref()
            .and_then(|cb| cb.wait_for_refresh.as_ref())
        {
            wait_next().await;
        }

        let latest_callbacks = {
            engine
                .state
                .lock()
                .expect("write queue lock poisoned")
                .async_callbacks
                .get(&ticket.next_id)
                .cloned()
        };

        let owner_alive = latest_callbacks
            .as_ref()
            .and_then(|cb| cb.is_owner_alive.as_ref())
            .is_none_or(|func| func());

        let available = latest_callbacks
            .as_ref()
            .and_then(|cb| cb.is_available.as_ref())
            .is_none_or(|func| func());

        match engine.resolve_turn(
            &ticket.location,
            &ticket.next_id,
            ticket.advance_token,
            owner_alive,
            available,
        ) {
            TurnResolution::StartExecuting => {
                {
                    let mut guard = engine.state.lock().expect("write queue lock poisoned");
                    guard.starting_items.insert(ticket.next_id.clone());
                    guard.sync_resumed_items.remove(&ticket.next_id);
                }

                let started = latest_callbacks
                    .as_ref()
                    .and_then(|cb| cb.start.as_ref())
                    .is_none_or(|func| func(&ticket.next_id));

                let was_sync_resumed = {
                    let mut guard = engine.state.lock().expect("write queue lock poisoned");
                    guard.starting_items.remove(&ticket.next_id);
                    guard.sync_resumed_items.remove(&ticket.next_id)
                };

                if !started && !was_sync_resumed {
                    engine.hold_turn_for_prompt(&ticket.location, &ticket.next_id);
                }

                break;
            }

            TurnResolution::Removed(outcome) => {
                let ended_callbacks = {
                    let mut guard = engine.state.lock().expect("write queue lock poisoned");
                    let mut pairs = Vec::with_capacity(outcome.ended.len());

                    for ended in &outcome.ended {
                        if let Some(cb) = guard.async_callbacks.remove(&ended.id)
                            && let Some(on_end) = cb.on_end
                        {
                            pairs.push((on_end, ended.reason.clone()));
                        }
                    }

                    pairs
                };

                for (on_end, reason) in ended_callbacks {
                    on_end(reason);
                }

                if let Some(next_ticket) = outcome.advance {
                    ticket = next_ticket;
                } else {
                    break;
                }
            }

            TurnResolution::Stale => {
                break;
            }
        }
    }
}

/// 在解锁后向结构化诊断日志记录未执行的排队写操作。
fn emit_ended_diagnostics(ended: &[EndedWriteItem]) {
    for item in ended {
        let op_log_name = item.operation.log_name();
        emit_diagnostic(
            "RepositoryWriteQueue",
            DiagnosticLevel::Info,
            "排队的写操作没有执行",
            &[
                DiagnosticEntry {
                    label: "operation".to_owned(),
                    value: DiagnosticField::Public(op_log_name),
                },
                DiagnosticEntry {
                    label: "reason".to_owned(),
                    value: DiagnosticField::Public(item.reason.category().to_owned()),
                },
            ],
        );
    }
}

/// 在解锁后顺序派发队列状态与条目结束事件。
fn dispatch_events(events: &[WriteQueueEvent], sinks: &[WriteQueueEventSink]) {
    if events.is_empty() || sinks.is_empty() {
        return;
    }

    for event in events {
        for sink in sinks {
            sink(event.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use tokio::sync::{Notify, mpsc};

    use crate::foundation::{
        DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink, SpookyTracingSubscriber,
    };

    use super::super::operation::{
        BranchOperationKind, SyncOperationKind, WorkingCopyOperationKind,
    };
    use super::*;

    fn make_spec(
        id: &str,
        location: &EngineRepositoryLocation,
        owner_id: Option<&str>,
        operation: OperationDescriptor,
        is_background: bool,
        touches_working_copy: bool,
    ) -> WriteQueueItemSpec {
        WriteQueueItemSpec {
            slot_id: 0,
            id: id.to_owned(),
            location: location.clone(),
            owner_id: owner_id.map(str::to_owned),
            owner_generation: owner_id.map(|_| 1),
            operation,
            is_background,
            touches_working_copy,
        }
    }

    /// 等待返回 `false` 的 `start` 回调在工作线程中完成 `hold_turn_for_prompt`，
    /// 避免测试协程在状态切入 `AskingUser` 前抢读 `executing`。
    async fn wait_for_prompt_hold(
        queue: &WriteQueueEngine,
        repo: &EngineRepositoryLocation,
        event_rx: &mut mpsc::UnboundedReceiver<WriteQueueEvent>,
    ) {
        // 若工作线程已先一步完成挂起切换，直接放行。
        if queue.executing(repo).is_none() {
            return;
        }

        // 否则等待对应仓库的 `LaneChanged`（`executing_id: None`）事件并复核当前锁内状态，
        // 避免更早积压的 `Refreshing` 阶段事件造成虚假唤醒。
        while let Some(event) = event_rx.recv().await {
            if matches!(
                event,
                WriteQueueEvent::LaneChanged {
                    ref location,
                    executing_id: None,
                    ..
                } if location == repo
            ) && queue.executing(repo).is_none()
            {
                return;
            }
        }
    }

    struct RecordedDiagnostic {
        category: String,
        level: DiagnosticLevel,
        message: String,
        fields: Vec<DiagnosticEntry>,
    }

    #[derive(Default)]
    struct TestDiagnosticSink {
        entries: Mutex<Vec<RecordedDiagnostic>>,
    }

    impl DiagnosticsSink for TestDiagnosticSink {
        fn log(
            &self,
            category: &str,
            level: DiagnosticLevel,
            message: &str,
            fields: &[DiagnosticEntry],
        ) {
            self.entries.lock().expect("diag").push(RecordedDiagnostic {
                category: category.to_owned(),
                level,
                message: message.to_owned(),
                fields: fields.to_vec(),
            });
        }
    }

    #[test]
    fn reason_metadata_and_lane_lifecycle() {
        let commit_op = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit);
        let auto_fetch = OperationDescriptor::Sync(SyncOperationKind::AutoFetch);
        let push_op = OperationDescriptor::Sync(SyncOperationKind::Push);

        assert_eq!(WriteQueueReason::Changed.status(), ActivityStatus::Skipped);
        assert_eq!(WriteQueueReason::User.status(), ActivityStatus::Cancelled);
        assert_eq!(
            WriteQueueReason::Failure(commit_op.clone()).note(),
            Some(QueueLogNote::QueueCancelledAfterFailure(commit_op.clone()))
        );
        assert_eq!(
            WriteQueueReason::Changed.note(),
            Some(QueueLogNote::QueueSkipped)
        );
        assert_eq!(
            WriteQueueReason::Disconnected.note(),
            Some(QueueLogNote::QueueCancelledDisconnected)
        );
        assert_eq!(WriteQueueReason::User.note(), None);
        assert_eq!(WriteQueueReason::Closed.note(), None);
        assert_eq!(WriteQueueReason::Changed.category(), "changed");

        let queue = Arc::new(WriteQueueEngine::new());
        let repo = EngineRepositoryLocation::local("/tmp/wq-repo");
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);
        let queue_for_cb = Arc::clone(&queue);

        let sub_id = queue.subscribe(Arc::new(move |event| {
            // 回调内重入查询队列状态不得死锁。
            let _ = queue_for_cb.is_idle(&EngineRepositoryLocation::local("/tmp/wq-repo"));
            events_clone.lock().expect("events").push(event);
        }));
        assert_ne!(sub_id, 0);

        // 后台写操作独占时，首个用户写操作触发一次让路信号，第二个不再重复触发。
        let bg = make_spec("bg", &repo, None, auto_fetch, true, false);
        assert!(queue.begin(bg));
        assert!(!queue.is_idle(&repo));
        assert!(!queue.has_user_write(&repo));
        assert!(queue.executing(&repo).is_some());

        let u1 = make_spec("u1", &repo, Some("win-1"), commit_op.clone(), false, true);
        let give_way_1 = queue.enqueue(u1);
        assert_eq!(give_way_1.give_way_item_id.as_deref(), Some("bg"));
        assert_eq!(give_way_1.give_way_to, Some(commit_op.clone()));
        assert!(queue.has_user_write(&repo));

        let u2 = make_spec("u2", &repo, Some("win-2"), push_op.clone(), false, false);
        let give_way_2 = queue.enqueue(u2);
        assert_eq!(give_way_2, EnqueueOutcome::default());

        // 过期 finish 不生效。
        assert!(queue.finish(&repo, "unknown").is_none());

        // 正常 finish 弹出 u1 进入 Refreshing，期间 executing 为 None，has_user_write 为 true。
        let ticket_u1 = queue.finish(&repo, "bg").expect("ticket for u1");
        assert_eq!(ticket_u1.previous_id.as_deref(), Some("bg"));
        assert_eq!(ticket_u1.next_id, "u1");
        assert!(queue.executing(&repo).is_none());
        assert!(queue.has_user_write(&repo));

        // 错误令牌的 resolve_turn 返回 Stale。
        assert_eq!(
            queue.resolve_turn(&repo, "u1", ticket_u1.advance_token + 99, true, true),
            TurnResolution::Stale
        );

        // 核对通过后进入 Executing；可挂起 AskingUser 并恢复。
        assert_eq!(
            queue.resolve_turn(&repo, "u1", ticket_u1.advance_token, true, true),
            TurnResolution::StartExecuting
        );
        assert_eq!(
            queue.executing(&repo).map(|info| info.id),
            Some("u1".to_owned())
        );

        assert!(queue.hold_turn_for_prompt(&repo, "u1"));
        assert!(queue.executing(&repo).is_none());

        // AskingUser 期间不能再被 hold，可被 resume，且执行中不可被 cancel 移除。
        assert!(!queue.hold_turn_for_prompt(&repo, "u1"));
        assert!(queue.resume(&repo, "u1"));
        assert!(!queue.resume(&repo, "u1"));
        assert!(queue.cancel(&repo, "u1").ended.is_empty());

        let ticket_u2 = queue.finish(&repo, "u1").expect("ticket for u2");

        // u2 在 Refreshing 期间前提失效被移除并清空空闲通道。
        let resolved = queue.resolve_turn(&repo, "u2", ticket_u2.advance_token, true, false);
        match resolved {
            TurnResolution::Removed(outcome) => {
                assert_eq!(outcome.ended.len(), 1);
                assert_eq!(outcome.ended[0].reason, WriteQueueReason::Changed);
                assert!(outcome.advance.is_none());
            }

            other => panic!("unexpected resolution: {other:?}"),
        }

        assert!(queue.is_idle(&repo));
        queue.unsubscribe(sub_id);
        assert!(!events.lock().expect("events").is_empty());
    }

    #[test]
    fn failure_closed_owner_and_diagnostics() {
        let diag_sink = Arc::new(TestDiagnosticSink::default());
        let subscriber =
            SpookyTracingSubscriber::with_sink(Arc::clone(&diag_sink) as Arc<dyn DiagnosticsSink>);

        tracing::subscriber::with_default(subscriber, || {
            let queue = WriteQueueEngine::new();
            let repo = EngineRepositoryLocation::local("/tmp/wq-diag");
            let commit_op = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit);
            let branch_op = OperationDescriptor::Branch(BranchOperationKind::Create);
            let bg_op = OperationDescriptor::Sync(SyncOperationKind::AutoFetch);

            // 后台写操作失败不级联取消。
            assert!(queue.begin(make_spec("bg", &repo, None, bg_op, true, false)));
            queue.enqueue(make_spec(
                "w1",
                &repo,
                Some("owner-a"),
                branch_op.clone(),
                false,
                true,
            ));
            assert!(queue.failed(&repo, "bg").ended.is_empty());

            // 切到用户写操作，再排队不同 owner 的两项。
            let ticket = queue.finish(&repo, "bg").expect("ticket");
            assert_eq!(
                queue.resolve_turn(&repo, "w1", ticket.advance_token, true, true),
                TurnResolution::StartExecuting
            );
            queue.enqueue(make_spec(
                "w2",
                &repo,
                Some("owner-a"),
                commit_op.clone(),
                false,
                true,
            ));
            queue.enqueue(make_spec(
                "w3",
                &repo,
                Some("owner-b"),
                branch_op.clone(),
                false,
                false,
            ));

            // 仅关闭 owner-a 只移除 w2，w3 保留。
            let closed_a = queue.closed_owner("owner-a", &repo);
            assert_eq!(closed_a.ended.len(), 1);
            assert_eq!(closed_a.ended[0].id, "w2");
            assert_eq!(closed_a.ended[0].reason, WriteQueueReason::Closed);

            // w1 失败级联取消 w3，并写入结构化诊断日志。
            let failed_w1 = queue.failed(&repo, "w1");
            assert_eq!(failed_w1.ended.len(), 1);
            assert_eq!(failed_w1.ended[0].id, "w3");
            assert_eq!(
                failed_w1.ended[0].reason,
                WriteQueueReason::Failure(branch_op)
            );

            // 结束 w1 后队列回到空闲。
            assert!(queue.finish(&repo, "w1").is_none());
            assert!(queue.is_idle(&repo));
        });

        let logs = diag_sink.entries.lock().expect("diag");
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].category, "RepositoryWriteQueue");
        assert_eq!(logs[0].level, DiagnosticLevel::Info);
        assert_eq!(logs[0].message, "排队的写操作没有执行");
        assert_eq!(
            logs[0].fields,
            vec![
                DiagnosticEntry {
                    label: "operation".to_owned(),
                    value: DiagnosticField::Public("workingCopy".to_owned()),
                },
                DiagnosticEntry {
                    label: "reason".to_owned(),
                    value: DiagnosticField::Public("closed".to_owned()),
                },
            ]
        );
    }

    #[test]
    fn async_driver_advances_through_refresh_gate_prompt_and_cancel() {
        let queue = Arc::new(WriteQueueEngine::new());
        let repo = EngineRepositoryLocation::local("/tmp/wq-async");

        runtime::runtime().block_on(async {
            let (tx, mut rx) = mpsc::unbounded_channel::<String>();
            let (event_tx, mut event_rx) = mpsc::unbounded_channel::<WriteQueueEvent>();
            let sub_id = queue.subscribe(Arc::new(move |event| {
                let _ = event_tx.send(event);
            }));

            let gate = Arc::new(Notify::new());
            let gate_entered = Arc::new(Notify::new());
            let bg_yielded = Arc::new(AtomicBool::new(false));
            let cancelled_reason = Arc::new(Mutex::new(None));

            let bg_yielded_clone = Arc::clone(&bg_yielded);
            let tx_bg = tx.clone();
            let started_bg = queue.submit_async(
                make_spec(
                    "bg",
                    &repo,
                    None,
                    OperationDescriptor::Sync(SyncOperationKind::AutoFetch),
                    true,
                    false,
                ),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_bg.send(format!("start:{id}"));
                        true
                    })),
                    on_give_way: Some(Arc::new(move |_| {
                        bg_yielded_clone.store(true, Ordering::SeqCst);
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(started_bg);
            assert_eq!(rx.recv().await.as_deref(), Some("start:bg"));

            // 排队项 p1 在等待刷新闸门期间被取消，不应执行，应转而推进 p2。
            let gate_for_p1 = Arc::clone(&gate);
            let gate_entered_p1 = Arc::clone(&gate_entered);
            let cancelled_reason_p1 = Arc::clone(&cancelled_reason);
            let tx_p1 = tx.clone();
            let started_p1 = queue.submit_async(
                make_spec(
                    "p1",
                    &repo,
                    Some("win"),
                    OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit),
                    false,
                    true,
                ),
                RustWriteTaskCallbacks {
                    wait_for_refresh: Some(Arc::new(move || {
                        let gate = Arc::clone(&gate_for_p1);
                        let entered = Arc::clone(&gate_entered_p1);
                        Box::pin(async move {
                            entered.notify_one();
                            gate.notified().await;
                        })
                    })),
                    start: Some(Arc::new(move |id| {
                        let _ = tx_p1.send(format!("start:{id}"));
                        true
                    })),
                    on_end: Some(Arc::new(move |reason| {
                        *cancelled_reason_p1.lock().expect("reason") = Some(reason);
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(!started_p1);
            assert!(bg_yielded.load(Ordering::SeqCst));

            // 排队项 p2：轮到时 start 返回 false 进入 AskingUser。
            let tx_p2 = tx.clone();
            let started_p2 = queue.submit_async(
                make_spec(
                    "p2",
                    &repo,
                    Some("win"),
                    OperationDescriptor::Sync(SyncOperationKind::Push),
                    false,
                    false,
                ),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_p2.send(format!("prompt:{id}"));
                        false
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(!started_p2);

            // 结束后台写操作，等 p1 进入刷新闸门。
            assert!(queue.finish_async(&repo, "bg"));
            gate_entered.notified().await;

            // 在闸门打开前取消 p1，自动推进 p2 并进入 AskingUser。
            let cancel_outcome = queue.cancel_async(&repo, "p1");
            assert_eq!(cancel_outcome.ended.len(), 1);
            assert_eq!(
                *cancelled_reason.lock().expect("reason"),
                Some(WriteQueueReason::User)
            );

            // 放行 p1 的旧刷新任务，其 resolve_turn 应判为 Stale。
            gate.notify_one();

            assert_eq!(rx.recv().await.as_deref(), Some("prompt:p2"));

            // 等待 `hold_turn_for_prompt` 将状态切入 `AskingUser` 并派发 `LaneChanged` 后再断言。
            wait_for_prompt_hold(&queue, &repo, &mut event_rx).await;

            assert!(queue.executing(&repo).is_none());
            assert!(queue.resume(&repo, "p2"));
            assert_eq!(
                queue.executing(&repo).map(|info| info.id),
                Some("p2".to_owned())
            );

            assert!(!queue.finish_async(&repo, "p2"));
            assert!(queue.is_idle(&repo));
            queue.unsubscribe(sub_id);
        });

        let ended_count = Arc::new(AtomicUsize::new(0));
        let ended_clone = Arc::clone(&ended_count);
        let q2 = Arc::new(WriteQueueEngine::new());
        q2.submit_async(
            make_spec(
                "x1",
                &repo,
                None,
                OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit),
                false,
                true,
            ),
            RustWriteTaskCallbacks::default(),
        );
        q2.submit_async(
            make_spec(
                "x2",
                &repo,
                None,
                OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Amend),
                false,
                true,
            ),
            RustWriteTaskCallbacks {
                on_end: Some(Arc::new(move |_| {
                    ended_clone.fetch_add(1, Ordering::SeqCst);
                })),
                ..RustWriteTaskCallbacks::default()
            },
        );
        let closed = q2.close();
        assert_eq!(closed.len(), 1);
        assert_eq!(ended_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn async_driver_enforces_dual_refresh_gates_before_checking_availability() {
        let queue = Arc::new(WriteQueueEngine::new());
        let repo = EngineRepositoryLocation::local("/tmp/wq-dual-refresh");

        runtime::runtime().block_on(async {
            let (tx, mut rx) = mpsc::unbounded_channel::<String>();
            let prev_entered = Arc::new(Notify::new());
            let prev_gate = Arc::new(Notify::new());
            let next_entered = Arc::new(Notify::new());
            let next_gate = Arc::new(Notify::new());

            let tx_prev = tx.clone();
            let prev_entered_cb = Arc::clone(&prev_entered);
            let prev_gate_cb = Arc::clone(&prev_gate);

            let started_prev = queue.submit_async(
                make_spec(
                    "prev",
                    &repo,
                    Some("win-1"),
                    OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit),
                    false,
                    true,
                ),
                RustWriteTaskCallbacks {
                    wait_for_refresh: Some(Arc::new(move || {
                        let entered = Arc::clone(&prev_entered_cb);
                        let gate = Arc::clone(&prev_gate_cb);

                        Box::pin(async move {
                            entered.notify_one();
                            gate.notified().await;
                        })
                    })),
                    start: Some(Arc::new(move |id| {
                        let _ = tx_prev.send(format!("start:{id}"));
                        true
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(started_prev);
            assert_eq!(rx.recv().await.as_deref(), Some("start:prev"));

            let tx_next_avail = tx.clone();
            let tx_next_start = tx.clone();
            let next_entered_cb = Arc::clone(&next_entered);
            let next_gate_cb = Arc::clone(&next_gate);

            let started_next = queue.submit_async(
                make_spec(
                    "next",
                    &repo,
                    Some("win-2"),
                    OperationDescriptor::Sync(SyncOperationKind::Push),
                    false,
                    false,
                ),
                RustWriteTaskCallbacks {
                    wait_for_refresh: Some(Arc::new(move || {
                        let entered = Arc::clone(&next_entered_cb);
                        let gate = Arc::clone(&next_gate_cb);

                        Box::pin(async move {
                            entered.notify_one();
                            gate.notified().await;
                        })
                    })),
                    is_available: Some(Arc::new(move || {
                        let _ = tx_next_avail.send("avail:next".to_owned());
                        true
                    })),
                    start: Some(Arc::new(move |id| {
                        let _ = tx_next_start.send(format!("start:{id}"));
                        true
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(!started_next);

            // 前项完成后必须先卡在前项刷新闸门，此时不得提前检查下一项可用性或开始执行。
            assert!(queue.finish_async(&repo, "prev"));
            prev_entered.notified().await;
            assert!(rx.try_recv().is_err());

            // 放行前项刷新闸门后，推进任务应停在下一项刷新闸门，仍不调用 “is_available” 与 “start”。
            prev_gate.notify_one();
            next_entered.notified().await;
            assert!(rx.try_recv().is_err());

            // 放行下一项刷新闸门后，顺序触发可用性核对与开始执行。
            next_gate.notify_one();
            assert_eq!(rx.recv().await.as_deref(), Some("avail:next"));
            assert_eq!(rx.recv().await.as_deref(), Some("start:next"));

            assert!(!queue.finish_async(&repo, "next"));
            assert!(queue.is_idle(&repo));
        });
    }

    #[test]
    fn async_driver_skips_unavailable_item_and_advances_successor() {
        let queue = Arc::new(WriteQueueEngine::new());
        let repo = EngineRepositoryLocation::local("/tmp/wq-unavailable");

        runtime::runtime().block_on(async {
            let (tx, mut rx) = mpsc::unbounded_channel::<String>();
            let unexpected_start = Arc::new(AtomicBool::new(false));

            let tx_first = tx.clone();
            let started_first = queue.submit_async(
                make_spec(
                    "first",
                    &repo,
                    Some("win-1"),
                    OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit),
                    false,
                    true,
                ),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_first.send(format!("start:{id}"));
                        true
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(started_first);
            assert_eq!(rx.recv().await.as_deref(), Some("start:first"));

            // 第二项刷新完后可用性返回 “false”，应直接撤回并跳过，不得调用 “start”。
            let unexpected_start_cb = Arc::clone(&unexpected_start);
            let tx_end = tx.clone();

            let started_skip = queue.submit_async(
                make_spec(
                    "skip",
                    &repo,
                    Some("win-1"),
                    OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Amend),
                    false,
                    true,
                ),
                RustWriteTaskCallbacks {
                    is_available: Some(Arc::new(|| false)),
                    start: Some(Arc::new(move |_| {
                        unexpected_start_cb.store(true, Ordering::SeqCst);
                        true
                    })),
                    on_end: Some(Arc::new(move |reason| {
                        let _ = tx_end.send(format!("end:skip:{}", reason.category()));
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(!started_skip);

            let tx_third = tx.clone();
            let started_third = queue.submit_async(
                make_spec(
                    "third",
                    &repo,
                    Some("win-2"),
                    OperationDescriptor::Sync(SyncOperationKind::Push),
                    false,
                    false,
                ),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_third.send(format!("start:{id}"));
                        true
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(!started_third);

            assert!(queue.finish_async(&repo, "first"));
            assert_eq!(rx.recv().await.as_deref(), Some("end:skip:changed"));
            assert_eq!(rx.recv().await.as_deref(), Some("start:third"));
            assert!(!unexpected_start.load(Ordering::SeqCst));

            assert!(!queue.finish_async(&repo, "third"));
            assert!(queue.is_idle(&repo));
        });
    }

    #[test]
    fn asking_user_cancel_advances_successor_and_isolates_stale_replies() {
        let queue = Arc::new(WriteQueueEngine::new());
        let repo = EngineRepositoryLocation::local("/tmp/wq-asking-user");

        runtime::runtime().block_on(async {
            let (tx, mut rx) = mpsc::unbounded_channel::<String>();
            let (event_tx, mut event_rx) = mpsc::unbounded_channel::<WriteQueueEvent>();
            let sub_id = queue.subscribe(Arc::new(move |event| {
                let _ = event_tx.send(event);
            }));

            let tx_lead = tx.clone();
            let started_lead = queue.submit_async(
                make_spec(
                    "lead",
                    &repo,
                    None,
                    OperationDescriptor::Sync(SyncOperationKind::AutoFetch),
                    true,
                    false,
                ),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_lead.send(format!("start:{id}"));
                        true
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(started_lead);
            assert_eq!(rx.recv().await.as_deref(), Some("start:lead"));

            let tx_ask1 = tx.clone();
            let tx_ask1_end = tx.clone();
            let started_ask1 = queue.submit_async(
                make_spec(
                    "ask-1",
                    &repo,
                    Some("win-1"),
                    OperationDescriptor::Branch(BranchOperationKind::CheckoutNamed(
                        "feat".to_owned(),
                    )),
                    false,
                    true,
                ),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_ask1.send(format!("prompt:{id}"));
                        false
                    })),
                    on_end: Some(Arc::new(move |reason| {
                        let _ = tx_ask1_end.send(format!("end:ask-1:{}", reason.category()));
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(!started_ask1);

            let tx_ask2 = tx.clone();
            let started_ask2 = queue.submit_async(
                make_spec(
                    "ask-2",
                    &repo,
                    Some("win-2"),
                    OperationDescriptor::Branch(BranchOperationKind::Create),
                    false,
                    false,
                ),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_ask2.send(format!("prompt:{id}"));
                        false
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            );
            assert!(!started_ask2);

            // 结束领头项后，第 1 项进入 “AskingUser”：占住通道但 “executing” 为空。
            assert!(queue.finish_async(&repo, "lead"));
            assert_eq!(rx.recv().await.as_deref(), Some("prompt:ask-1"));

            // 等待 `hold_turn_for_prompt` 完成后再断言与取消，避免竞态读到 `Executing`。
            wait_for_prompt_hold(&queue, &repo, &mut event_rx).await;

            assert!(queue.executing(&repo).is_none());
            assert!(!queue.is_idle(&repo));
            assert!(queue.has_user_write(&repo));

            // 在 “AskingUser” 期间取消第 1 项，应记录 “User” 结束并推进第 2 项进入 “AskingUser”。
            let cancel_outcome = queue.cancel_async(&repo, "ask-1");
            assert_eq!(cancel_outcome.ended.len(), 1);
            assert_eq!(rx.recv().await.as_deref(), Some("end:ask-1:user"));
            assert_eq!(rx.recv().await.as_deref(), Some("prompt:ask-2"));

            // 等待第 2 项同样完成 `hold_turn_for_prompt` 后再校验并恢复执行。
            wait_for_prompt_hold(&queue, &repo, &mut event_rx).await;

            assert!(queue.executing(&repo).is_none());
            assert!(!queue.is_idle(&repo));
            assert!(queue.has_user_write(&repo));

            // 对已取消的第 1 项迟到调用 “resume” 与 “finish”，均不得释放或干扰第 2 项轮次。
            assert!(!queue.resume(&repo, "ask-1"));
            assert!(queue.finish(&repo, "ask-1").is_none());
            assert!(!queue.finish_async(&repo, "ask-1"));
            assert!(queue.executing(&repo).is_none());
            assert!(!queue.is_idle(&repo));

            // 第 2 项随后恢复执行，重复恢复应返回 “false”。
            assert!(queue.resume(&repo, "ask-2"));
            assert!(!queue.resume(&repo, "ask-2"));
            assert_eq!(
                queue.executing(&repo).map(|info| info.id),
                Some("ask-2".to_owned())
            );

            assert!(!queue.finish_async(&repo, "ask-2"));
            assert!(queue.is_idle(&repo));
            queue.unsubscribe(sub_id);
        });
    }

    #[test]
    fn async_cascade_ownerless_detail_write_and_multi_window_isolation() {
        let queue = Arc::new(WriteQueueEngine::new());
        let repo = EngineRepositoryLocation::local("/tmp/wq-cascade");

        runtime::runtime().block_on(async {
            let (tx, mut rx) = mpsc::unbounded_channel::<String>();
            let commit_op = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit);
            let branch_op = OperationDescriptor::Branch(BranchOperationKind::Create);
            let push_op = OperationDescriptor::Sync(SyncOperationKind::Push);

            // 1. 仓库管理详情区写入（owner_id 为 None）仅在空闲时占住通道，后续窗口写入排队等待。
            let tx_mgr = tx.clone();
            assert!(queue.submit_async(
                make_spec("mgr", &repo, None, branch_op.clone(), false, true),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_mgr.send(format!("start:{id}"));
                        true
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            ));
            assert_eq!(rx.recv().await.as_deref(), Some("start:mgr"));
            assert!(!queue.begin(make_spec(
                "mgr-busy",
                &repo,
                None,
                commit_op.clone(),
                false,
                true,
            )));

            let tx_w1_end = tx.clone();
            let tx_w2_end = tx.clone();
            assert!(!queue.submit_async(
                make_spec("w1", &repo, Some("win-a"), commit_op.clone(), false, true),
                RustWriteTaskCallbacks {
                    on_end: Some(Arc::new(move |reason| {
                        let _ = tx_w1_end.send(format!("end:w1:{reason:?}"));
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            ));
            assert!(!queue.submit_async(
                make_spec("w2", &repo, Some("win-b"), push_op.clone(), false, false),
                RustWriteTaskCallbacks {
                    on_end: Some(Arc::new(move |reason| {
                        let _ = tx_w2_end.send(format!("end:w2:{reason:?}"));
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            ));

            // 2. 用户写操作失败级联取消全部等待项并附带失败操作描述符。
            let failed_outcome = queue.failed_async(&repo, "mgr");
            assert_eq!(failed_outcome.ended.len(), 2);
            assert_eq!(
                rx.recv().await.as_deref(),
                Some(format!("end:w1:{:?}", WriteQueueReason::Failure(branch_op.clone())).as_str())
            );
            assert_eq!(
                rx.recv().await.as_deref(),
                Some(format!("end:w2:{:?}", WriteQueueReason::Failure(branch_op)).as_str())
            );
            assert!(!queue.finish_async(&repo, "mgr"));
            assert!(queue.is_idle(&repo));

            // 3. 服务器断线异步取消全部等待项为 Disconnected。
            let tx_exec_d = tx.clone();
            assert!(queue.submit_async(
                make_spec(
                    "exec-d",
                    &repo,
                    Some("win-a"),
                    commit_op.clone(),
                    false,
                    true
                ),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_exec_d.send(format!("start:{id}"));
                        true
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            ));
            assert_eq!(rx.recv().await.as_deref(), Some("start:exec-d"));

            let tx_wait_d = tx.clone();
            assert!(!queue.submit_async(
                make_spec(
                    "wait-d",
                    &repo,
                    Some("win-b"),
                    push_op.clone(),
                    false,
                    false
                ),
                RustWriteTaskCallbacks {
                    on_end: Some(Arc::new(move |reason| {
                        let _ = tx_wait_d.send(format!("end:wait-d:{}", reason.category()));
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            ));

            let disc_outcome = queue.disconnected_async(&repo);
            assert_eq!(disc_outcome.ended.len(), 1);
            assert_eq!(rx.recv().await.as_deref(), Some("end:wait-d:disconnected"));
            assert!(!queue.finish_async(&repo, "exec-d"));
            assert!(queue.is_idle(&repo));

            // 4. 多窗口隔离：closed_owner_async 仅取消对应窗口的排队项并推进另一窗口项。
            let tx_exec_c = tx.clone();
            assert!(queue.submit_async(
                make_spec(
                    "exec-c",
                    &repo,
                    Some("win-keep"),
                    commit_op.clone(),
                    false,
                    true
                ),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_exec_c.send(format!("start:{id}"));
                        true
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            ));
            assert_eq!(rx.recv().await.as_deref(), Some("start:exec-c"));

            let tx_close = tx.clone();
            assert!(!queue.submit_async(
                make_spec("close-1", &repo, Some("win-close"), commit_op, false, true),
                RustWriteTaskCallbacks {
                    on_end: Some(Arc::new(move |reason| {
                        let _ = tx_close.send(format!("end:close-1:{}", reason.category()));
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            ));

            let tx_keep = tx.clone();
            assert!(!queue.submit_async(
                make_spec("keep-1", &repo, Some("win-keep"), push_op, false, false),
                RustWriteTaskCallbacks {
                    start: Some(Arc::new(move |id| {
                        let _ = tx_keep.send(format!("start:{id}"));
                        true
                    })),
                    ..RustWriteTaskCallbacks::default()
                },
            ));

            let closed_outcome = queue.closed_owner_async("win-close", &repo);
            assert_eq!(closed_outcome.ended.len(), 1);
            assert_eq!(rx.recv().await.as_deref(), Some("end:close-1:closed"));

            assert!(queue.finish_async(&repo, "exec-c"));
            assert_eq!(rx.recv().await.as_deref(), Some("start:keep-1"));
            assert!(!queue.finish_async(&repo, "keep-1"));
            assert!(queue.is_idle(&repo));
        });
    }

    #[test]
    fn slot_id_fast_path_and_token_wraparound() {
        let queue = WriteQueueEngine::new();
        let repo = EngineRepositoryLocation::local("/tmp/wq-slot");
        let bg_op = OperationDescriptor::Sync(SyncOperationKind::AutoFetch);
        let commit_op = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit);
        let push_op = OperationDescriptor::Sync(SyncOperationKind::Push);

        // 验证 28 位推进令牌在上界处的安全回绕（不溢出、不返回 0）。
        {
            let mut guard = queue.state.lock().expect("lock");
            guard.next_advance_token = MAX_ADVANCE_TOKEN;
            assert_eq!(guard.allocate_token(), MAX_ADVANCE_TOKEN);
            assert_eq!(guard.allocate_token(), 1);
        }

        // 仅传 slot_id（空字符串 id）入队、让路、挂起、恢复、结束与取消。
        assert!(queue.begin_by_slot(WriteQueueItemSpec {
            slot_id: 101,
            id: String::new(),
            location: repo.clone(),
            owner_id: None,
            owner_generation: None,
            operation: bg_op,
            is_background: true,
            touches_working_copy: false,
        }));

        let enq_user = queue.enqueue_by_slot(WriteQueueItemSpec {
            slot_id: 102,
            id: String::new(),
            location: repo.clone(),
            owner_id: Some("win-1".to_owned()),
            owner_generation: Some(1),
            operation: commit_op.clone(),
            is_background: false,
            touches_working_copy: true,
        });
        assert_eq!(enq_user.give_way_slot_id, 101);
        assert!(enq_user.has_user_write);

        let enq_second = queue.enqueue_by_slot(WriteQueueItemSpec {
            slot_id: 103,
            id: String::new(),
            location: repo.clone(),
            owner_id: Some("win-2".to_owned()),
            owner_generation: Some(1),
            operation: push_op,
            is_background: false,
            touches_working_copy: false,
        });
        assert_eq!(enq_second.give_way_slot_id, 0);
        assert!(enq_second.has_user_write);

        let finish_bg = queue.finish_by_slot(&repo, 101);
        assert!(finish_bg.did_change);
        assert!(!finish_bg.is_idle);
        assert!(finish_bg.has_user_write);
        assert_eq!(finish_bg.next_slot_id, 102);
        assert_ne!(finish_bg.advance_token, 0);

        // 核对通过并切入执行，随后挂起询问与恢复。
        let resolved = queue.resolve_turn_by_slot(&repo, 102, finish_bg.advance_token, true, true);
        assert!(resolved.did_change);
        assert!(resolved.started_executing);
        assert_eq!(queue.executing(&repo).map(|i| i.slot_id), Some(102));

        assert!(queue.hold_turn_by_slot(&repo, 102));
        assert!(queue.executing(&repo).is_none());
        assert!(queue.resume_by_slot(&repo, 102));
        assert_eq!(queue.executing(&repo).map(|i| i.slot_id), Some(102));

        // 取消尚未执行的 103，随后结束 102 回到空闲。
        let cancel_103 = queue.cancel_by_slot(&repo, 103);
        assert!(cancel_103.did_change);
        assert!(!cancel_103.is_idle);
        assert_eq!(cancel_103.next_slot_id, 0);

        let finish_102 = queue.finish_by_slot(&repo, 102);
        assert!(finish_102.did_change);
        assert!(finish_102.is_idle);
        assert!(!finish_102.has_user_write);
        assert_eq!(finish_102.next_slot_id, 0);
        assert!(queue.is_idle(&repo));
    }
}
