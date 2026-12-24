//! 乐观暂存与补丁行选区引擎的 UniFFI 导出层。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use spooky_core::engine::diff_selection::{
    DiffHunkAddress, DiffHunkLineMeta, DiffHunkSide, DiffLineSelectionModel, DiffSelectionEngine,
    DiffSelectionEvent, DiffSelectionEventSink, DiffSelectionScope, DiffSelectionTarget,
};
use spooky_core::engine::staging::{
    StagingEventSink, StagingPhase, StagingRequest, StagingSnapshot, StatusRowId,
    WorkingCopyStagingEngine, WorkingCopyStagingEvent,
};
use spooky_core::working_copy::StatusEntry;

use crate::working_copy::{FfiDiffSide, FfiStatusEntry, FfiStatusEntryKind};

/// 工作区文件行稳定标识的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiStatusRowId {
    /// Git 给出的相对路径。
    pub path: String,

    /// 状态条目类别。
    pub kind: FfiStatusEntryKind,
}

impl From<StatusRowId> for FfiStatusRowId {
    fn from(id: StatusRowId) -> Self {
        Self {
            path: id.path,
            kind: id.kind.into(),
        }
    }
}

impl From<FfiStatusRowId> for StatusRowId {
    fn from(id: FfiStatusRowId) -> Self {
        Self {
            path: id.path,
            kind: id.kind.into(),
        }
    }
}

/// 仓库工作区暂存写操作执行阶段的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiStagingPhase {
    /// 没有暂存写操作。
    Idle,

    /// 暂存写操作已排进仓库写队列，等待轮到执行。
    Waiting,

    /// 暂存写操作正在执行。
    Running,
}

impl From<StagingPhase> for FfiStagingPhase {
    fn from(phase: StagingPhase) -> Self {
        match phase {
            StagingPhase::Idle => Self::Idle,
            StagingPhase::Waiting => Self::Waiting,
            StagingPhase::Running => Self::Running,
        }
    }
}

/// 单次暂存请求的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStagingRequest {
    /// 受影响的状态条目。
    pub entries: Vec<FfiStatusEntry>,

    /// `true` 为暂存，`false` 为取消暂存。
    pub staged: bool,
}

impl From<StagingRequest> for FfiStagingRequest {
    fn from(req: StagingRequest) -> Self {
        Self {
            entries: req.entries.into_iter().map(Into::into).collect(),
            staged: req.staged,
        }
    }
}

/// 工作区乐观暂存状态机增量事件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiWorkingCopyStagingEvent {
    /// 暂存阶段或受影响行的勾选覆盖表发生变化。
    Changed {
        /// 当前暂存阶段。
        phase: FfiStagingPhase,

        /// 行级临时勾选覆盖映射。
        overrides: HashMap<FfiStatusRowId, bool>,
    },
}

impl From<WorkingCopyStagingEvent> for FfiWorkingCopyStagingEvent {
    fn from(event: WorkingCopyStagingEvent) -> Self {
        match event {
            WorkingCopyStagingEvent::Changed { phase, overrides } => Self::Changed {
                phase: phase.into(),
                overrides: overrides
                    .into_iter()
                    .map(|(row, staged)| (row.into(), staged))
                    .collect(),
            },
        }
    }
}

/// 乐观暂存事件宿主回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiWorkingCopyStagingEventSink: Send + Sync {
    /// 接收一条乐观暂存增量事件。
    fn on_event(&self, event: FfiWorkingCopyStagingEvent);
}

/// 将 `FfiWorkingCopyStagingEventSink` 适配为 `StagingEventSink`。
struct FfiWorkingCopyStagingEventSinkAdapter {
    /// 宿主事件接收端。
    inner: Box<dyn FfiWorkingCopyStagingEventSink>,
}

impl FfiWorkingCopyStagingEventSinkAdapter {
    /// 包装事件接收端。
    fn into_sink(sink: Box<dyn FfiWorkingCopyStagingEventSink>) -> StagingEventSink {
        let adapter = Self { inner: sink };
        Arc::new(move |event| {
            adapter.inner.on_event(event.into());
        })
    }
}

/// 乐观暂存状态机完整快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiStagingSnapshot {
    /// 当前暂存阶段。
    pub phase: FfiStagingPhase,

    /// 行级临时勾选覆盖映射。
    pub overrides: HashMap<FfiStatusRowId, bool>,

    /// 已合并排队的后续暂存请求。
    pub queued: Vec<FfiStagingRequest>,
}

impl From<StagingSnapshot> for FfiStagingSnapshot {
    fn from(snapshot: StagingSnapshot) -> Self {
        Self {
            phase: snapshot.phase.into(),
            overrides: snapshot
                .overrides
                .into_iter()
                .map(|(row, staged)| (row.into(), staged))
                .collect(),
            queued: snapshot.queued.into_iter().map(Into::into).collect(),
        }
    }
}

/// 无头工作区乐观暂存状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiWorkingCopyStagingEngine {
    /// 底层乐观暂存状态机。
    inner: Arc<WorkingCopyStagingEngine>,
}

impl FfiWorkingCopyStagingEngine {
    /// 包装已有乐观暂存状态机句柄。
    pub(crate) fn from_inner(inner: Arc<WorkingCopyStagingEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiWorkingCopyStagingEngine {
    /// 创建无头乐观暂存状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(WorkingCopyStagingEngine::new()),
        })
    }

    /// 注册状态监听回调，返回订阅句柄；已关闭时返回 `0`。
    pub fn subscribe(&self, sink: Box<dyn FfiWorkingCopyStagingEventSink>) -> u64 {
        self.inner
            .subscribe(FfiWorkingCopyStagingEventSinkAdapter::into_sink(sink))
    }

    /// 注销指定句柄对应的状态监听回调。
    pub fn unsubscribe(&self, id: u64) {
        self.inner.unsubscribe(id);
    }

    /// 返回当前暂存写操作阶段。
    pub fn phase(&self) -> FfiStagingPhase {
        self.inner.phase().into()
    }

    /// 是否正在执行暂存写操作。
    pub fn is_running(&self) -> bool {
        self.inner.is_running()
    }

    /// 返回当前行级勾选覆盖映射拷贝。
    pub fn overrides(&self) -> HashMap<FfiStatusRowId, bool> {
        self.inner
            .overrides()
            .into_iter()
            .map(|(row, staged)| (row.into(), staged))
            .collect()
    }

    /// 返回当前已合并排队的后续暂存请求列表。
    pub fn queued(&self) -> Vec<FfiStagingRequest> {
        self.inner.queued().into_iter().map(Into::into).collect()
    }

    /// 返回当前排队请求个数。
    pub fn queued_count(&self) -> u64 {
        self.inner.queued_count() as u64
    }

    /// 返回当前状态机的完整快照。
    pub fn snapshot(&self) -> FfiStagingSnapshot {
        self.inner.snapshot().into()
    }

    /// 受理一次暂存请求。
    pub fn submit(&self, entries: Vec<FfiStatusEntry>, staged: bool, can_write: bool) -> bool {
        let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
        self.inner.submit(core_entries, staged, can_write)
    }

    /// 写队列开始执行暂存批次。
    pub fn mark_started(&self) {
        self.inner.mark_started();
    }

    /// 取出下一条合并进来的暂存请求；队列为空时回到 `Idle`。
    pub fn dequeue_next(&self) -> Option<FfiStagingRequest> {
        self.inner.dequeue_next().map(Into::into)
    }

    /// 写操作在队列中被取消或跳过：撤回所有临时状态并丢弃后续排队请求。
    pub fn withdraw(&self) {
        self.inner.withdraw();
    }

    /// 暂存执行失败或取消：结束执行态并丢弃未执行的合并请求，保留 `overrides`。
    pub fn fail_or_cancel(&self) {
        self.inner.fail_or_cancel();
    }

    /// 刷新成功或失败时撤回临时覆盖；处于 `Waiting` 排队中时保留临时显示态。
    pub fn drop_overrides_if_not_waiting(&self) {
        self.inner.drop_overrides_if_not_waiting();
    }

    /// 某行当前是否正被暂存覆盖锁定。
    pub fn is_row_busy(&self, id: FfiStatusRowId) -> bool {
        self.inner.is_row_busy(&id.into())
    }

    /// 返回某行在列表里应显示的勾选状态。
    pub fn displayed_staged(&self, entry: FfiStatusEntry) -> bool {
        self.inner.displayed_staged(&entry.into())
    }

    /// 计算一组状态条目的三态勾选框状态。
    pub fn checkbox_state(&self, entries: Vec<FfiStatusEntry>) -> i8 {
        let core_entries: Vec<StatusEntry> = entries.into_iter().map(Into::into).collect();
        self.inner.checkbox_state(&core_entries)
    }

    /// 清空状态并关闭所有事件订阅。
    pub fn close(&self) {
        self.inner.close();
    }
}

/// 单个补丁块在当前快照中寻址位置的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiDiffHunkAddress {
    /// 文件段序号。
    pub file_id: i64,

    /// 块序号。
    pub hunk_id: i64,
}

impl From<DiffHunkAddress> for FfiDiffHunkAddress {
    fn from(address: DiffHunkAddress) -> Self {
        Self {
            file_id: address.file_id,
            hunk_id: address.hunk_id,
        }
    }
}

impl From<FfiDiffHunkAddress> for DiffHunkAddress {
    fn from(address: FfiDiffHunkAddress) -> Self {
        Self {
            file_id: address.file_id,
            hunk_id: address.hunk_id,
        }
    }
}

/// 补丁选区所属文件行与暂存侧作用域的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiDiffSelectionScope {
    /// 文件行稳定标识。
    pub row: FfiStatusRowId,

    /// 暂存区侧或工作区侧。
    pub side: FfiDiffSide,
}

impl From<DiffSelectionScope> for FfiDiffSelectionScope {
    fn from(scope: DiffSelectionScope) -> Self {
        Self {
            row: scope.row.into(),
            side: scope.side.into(),
        }
    }
}

impl From<FfiDiffSelectionScope> for DiffSelectionScope {
    fn from(scope: FfiDiffSelectionScope) -> Self {
        Self {
            row: scope.row.into(),
            side: scope.side.into(),
        }
    }
}

/// 两栏 Diff 视图中行所属一侧的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiDiffHunkSide {
    /// 左栏，旧版删除侧。
    Old,

    /// 右栏，新版新增侧。
    New,
}

impl From<FfiDiffHunkSide> for DiffHunkSide {
    fn from(side: FfiDiffHunkSide) -> Self {
        match side {
            FfiDiffHunkSide::Old => Self::Old,
            FfiDiffHunkSide::New => Self::New,
        }
    }
}

/// 绑定单块行映射所需轻量行元数据的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffHunkLineMeta {
    /// 块内逻辑行标识。
    pub id: i64,

    /// 行前缀字节。
    pub prefix: u8,

    /// 是否附带无末尾换行提示行。
    pub no_newline: bool,
}

impl From<FfiDiffHunkLineMeta> for DiffHunkLineMeta {
    fn from(meta: FfiDiffHunkLineMeta) -> Self {
        Self {
            id: meta.id,
            prefix: meta.prefix,
            no_newline: meta.no_newline,
        }
    }
}

/// 延迟确认捕获的块身份 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffSelectionTarget {
    /// 发起动作时的文件与暂存侧。
    pub scope: FfiDiffSelectionScope,

    /// 完整原始块字节指纹。
    pub raw: Vec<u8>,

    /// 发起动作时的无头选择模型实例标识。
    pub model_id: u64,
}

impl From<DiffSelectionTarget> for FfiDiffSelectionTarget {
    fn from(target: DiffSelectionTarget) -> Self {
        Self {
            scope: target.scope.into(),
            raw: target.raw,
            model_id: target.model_id,
        }
    }
}

impl From<FfiDiffSelectionTarget> for DiffSelectionTarget {
    fn from(target: FfiDiffSelectionTarget) -> Self {
        Self {
            scope: target.scope.into(),
            raw: target.raw,
            model_id: target.model_id,
        }
    }
}

/// 补丁行选区引擎增量事件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiDiffSelectionEvent {
    /// 选区作用域或修订版本发生变化。
    ScopeChanged {
        /// 当前选区作用域。
        scope: Option<FfiDiffSelectionScope>,

        /// 当前选区修订标识（UUID）。
        revision: String,
    },

    /// 单个块的已发布选中逻辑行 ID 列表（升序）。
    HunkSelectionPublished {
        /// 块地址。
        address: FfiDiffHunkAddress,

        /// 升序排列的选中逻辑行标识集合。
        selected_line_ids: Vec<i64>,
    },
}

impl From<DiffSelectionEvent> for FfiDiffSelectionEvent {
    fn from(event: DiffSelectionEvent) -> Self {
        match event {
            DiffSelectionEvent::ScopeChanged { scope, revision } => Self::ScopeChanged {
                scope: scope.map(Into::into),
                revision,
            },

            DiffSelectionEvent::HunkSelectionPublished {
                address,
                selected_line_ids,
            } => Self::HunkSelectionPublished {
                address: address.into(),
                selected_line_ids,
            },
        }
    }
}

/// 会话级补丁行选区事件宿主回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiDiffSelectionEventSink: Send + Sync {
    /// 接收一条选区增量事件。
    fn on_event(&self, event: FfiDiffSelectionEvent);
}

/// 将 `FfiDiffSelectionEventSink` 适配为 `DiffSelectionEventSink`。
struct FfiDiffSelectionEventSinkAdapter {
    /// 宿主事件接收端。
    inner: Box<dyn FfiDiffSelectionEventSink>,
}

impl FfiDiffSelectionEventSinkAdapter {
    /// 包装事件接收端。
    fn into_sink(sink: Box<dyn FfiDiffSelectionEventSink>) -> DiffSelectionEventSink {
        let adapter = Self { inner: sink };
        Arc::new(move |event| {
            adapter.inner.on_event(event.into());
        })
    }
}

/// 单块行选区模型当前状态快照 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiLineSelectionSnapshot {
    /// 当前选中逻辑行标识列表（升序）。
    pub selected: Vec<i64>,

    /// 最近一次发布的选中逻辑行数量。
    pub published_count: u64,

    /// 范围起点显示行序号。
    pub anchor: Option<u64>,

    /// 模型是否仍处于激活状态。
    pub is_active: bool,
}

/// `bind` 调用结果：最新行映射、最新选区快照以及映射是否发生变化。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiLineBindResult {
    /// 显示行到可选逻辑行 ID 的映射。
    pub rows: Vec<Option<i64>>,

    /// 绑定后的选区快照。
    pub snapshot: FfiLineSelectionSnapshot,

    /// 行映射或激活态是否发生变化。
    pub changed: bool,
}

/// 提取 `DiffLineSelectionModel` 当前状态快照。
fn snapshot_of(model: &DiffLineSelectionModel) -> FfiLineSelectionSnapshot {
    FfiLineSelectionSnapshot {
        selected: model.selected(),
        published_count: model.published_count() as u64,
        anchor: model.anchor().map(|idx| idx as u64),
        is_active: model.is_active(),
    }
}

/// 单个补丁块无头逻辑行选区模型的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiDiffLineSelection {
    /// 底层单块选区模型。
    inner: Arc<DiffLineSelectionModel>,
}

impl FfiDiffLineSelection {
    /// 包装已有单块选区模型句柄。
    pub(crate) fn from_inner(inner: Arc<DiffLineSelectionModel>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiDiffLineSelection {
    /// 创建全新的单块行选区模型。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(DiffLineSelectionModel::new()),
        })
    }

    /// 返回模型全局唯一标识。
    pub fn model_id(&self) -> u64 {
        self.inner.model_id()
    }

    /// 返回显示行到可选逻辑行 ID 的映射拷贝。
    pub fn rows(&self) -> Vec<Option<i64>> {
        self.inner.rows()
    }

    /// 返回当前选区状态快照。
    pub fn snapshot(&self) -> FfiLineSelectionSnapshot {
        snapshot_of(&self.inner)
    }

    /// 绑定显示行与逻辑行映射；返回行映射、快照及是否发生变化。
    pub fn bind(&self, lines: Vec<FfiDiffHunkLineMeta>, is_combined: bool) -> FfiLineBindResult {
        let was_active = self.inner.is_active();
        let before_rows = self.inner.rows();
        let core_lines: Vec<DiffHunkLineMeta> = lines.into_iter().map(Into::into).collect();

        self.inner.bind(&core_lines, is_combined);

        let after_rows = self.inner.rows();
        let changed = was_active && after_rows != before_rows;

        FfiLineBindResult {
            rows: after_rows,
            snapshot: snapshot_of(&self.inner),
            changed,
        }
    }

    /// 按下即修改当前选区，并返回最新快照。
    pub fn begin(
        &self,
        index: u64,
        extending: bool,
        side: Option<FfiDiffHunkSide>,
    ) -> FfiLineSelectionSnapshot {
        if let Ok(idx) = usize::try_from(index) {
            self.inner.begin(idx, extending, side.map(Into::into));
        }

        snapshot_of(&self.inner)
    }

    /// 沿初始位置到当前位置累计处理，并返回最新快照。
    pub fn drag(&self, index: u64) -> FfiLineSelectionSnapshot {
        if let Ok(idx) = usize::try_from(index) {
            self.inner.drag(idx);
        }

        snapshot_of(&self.inner)
    }

    /// 鼠标松开后同步已发布逻辑单位数量并返回最新快照。
    pub fn end(&self) -> FfiLineSelectionSnapshot {
        self.inner.end();
        snapshot_of(&self.inner)
    }

    /// Space 与辅助功能激活后立即发布并返回最新快照。
    pub fn activate(&self, index: u64, extending: bool) -> FfiLineSelectionSnapshot {
        if let Ok(idx) = usize::try_from(index) {
            self.inner.activate(idx, extending);
        }

        snapshot_of(&self.inner)
    }

    /// 禁用时只结束临时拖动。
    pub fn cancel_drag(&self) {
        self.inner.cancel_drag();
    }

    /// 清空本块选择与全部交互状态，并返回最新快照。
    pub fn clear(&self) -> FfiLineSelectionSnapshot {
        self.inner.clear();
        snapshot_of(&self.inner)
    }

    /// 退出当前范围后清空并永久停止接收旧视图的事件，并返回最新快照。
    pub fn invalidate(&self) -> FfiLineSelectionSnapshot {
        self.inner.invalidate();
        snapshot_of(&self.inner)
    }
}

/// 仅在本次 `reconcile_packed` 中新分配的普通块模型封装。
#[derive(uniffi::Record)]
pub struct FfiNewHunkModel {
    /// 新模型唯一标识。
    pub model_id: u64,

    /// 新模型 UniFFI 对象句柄。
    pub model: Arc<FfiDiffLineSelection>,

    /// 绑定后的行映射。
    pub rows: Vec<Option<i64>>,

    /// 初始选区快照。
    pub snapshot: FfiLineSelectionSnapshot,
}

/// `reconcile_packed` 批量对齐结果的 FFI 表示。
#[derive(uniffi::Record)]
pub struct FfiReconcilePackedResult {
    /// 紧凑小端索引表：每块 24 字节（`file_id: i64`, `hunk_id: i64`, `model_id: u64`）。
    pub active_packed: Vec<u8>,

    /// 不在 `known_model_ids` 中的新增模型对象列表。
    pub new_models: Vec<FfiNewHunkModel>,

    /// 本次淘汰退役的旧模型 ID 列表。
    pub retired_model_ids: Vec<u64>,
}

/// 会话级无头补丁行选区存储引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiDiffSelectionStore {
    /// 底层补丁行选区存储引擎。
    inner: Arc<DiffSelectionEngine>,
}

impl FfiDiffSelectionStore {
    /// 包装已有补丁行选区存储引擎句柄。
    pub(crate) fn from_inner(inner: Arc<DiffSelectionEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiDiffSelectionStore {
    /// 创建无头行选区存储引擎。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(DiffSelectionEngine::new()),
        })
    }

    /// 订阅选区增量事件，返回订阅句柄；已关闭时返回 `0`。
    pub fn subscribe(&self, sink: Box<dyn FfiDiffSelectionEventSink>) -> u64 {
        self.inner
            .subscribe(FfiDiffSelectionEventSinkAdapter::into_sink(sink))
    }

    /// 取消订阅指定句柄。
    pub fn unsubscribe(&self, id: u64) {
        self.inner.unsubscribe(id);
    }

    /// 返回当前选区作用域。
    pub fn scope(&self) -> Option<FfiDiffSelectionScope> {
        self.inner.scope().map(Into::into)
    }

    /// 返回当前修订版本 UUID 字符串。
    pub fn revision(&self) -> String {
        self.inner.revision()
    }

    /// 切换到指定文件行与暂存侧，返回退役模型 ID 列表。
    pub fn set_scope(&self, row: Option<FfiStatusRowId>, side: FfiDiffSide) -> Vec<u64> {
        self.inner.set_scope(row.map(Into::into), side.into())
    }

    /// 解析紧凑二进制补丁块包并执行对齐复用，仅对 `known_model_ids` 之外的新块返回包装对象。
    pub fn reconcile_packed(
        &self,
        blob: Vec<u8>,
        known_model_ids: Vec<u64>,
    ) -> FfiReconcilePackedResult {
        let summary = self.inner.reconcile_packed(&blob);
        let known: HashSet<u64> = known_model_ids.into_iter().collect();

        let mut active_packed = Vec::with_capacity(summary.active.len() * 24);
        let mut new_models = Vec::new();

        for (address, model) in summary.active {
            let model_id = model.model_id();

            active_packed.extend_from_slice(&address.file_id.to_le_bytes());
            active_packed.extend_from_slice(&address.hunk_id.to_le_bytes());
            active_packed.extend_from_slice(&model_id.to_le_bytes());

            if !known.contains(&model_id) {
                let rows = model.rows();
                let snapshot = snapshot_of(&model);

                new_models.push(FfiNewHunkModel {
                    model_id,
                    model: FfiDiffLineSelection::from_inner(model),
                    rows,
                    snapshot,
                });
            }
        }

        FfiReconcilePackedResult {
            active_packed,
            new_models,
            retired_model_ids: summary.retired_model_ids,
        }
    }

    /// 返回当前快照中指定块地址对应的选区模型。
    pub fn selection(&self, file_id: i64, hunk_id: i64) -> Option<Arc<FfiDiffLineSelection>> {
        self.inner
            .selection(file_id, hunk_id)
            .map(FfiDiffLineSelection::from_inner)
    }

    /// 捕获本次确认真正执行后应清空的块身份与原始字节指纹。
    pub fn target(&self, file_id: i64, hunk_id: i64) -> Option<FfiDiffSelectionTarget> {
        self.inner.target(file_id, hunk_id).map(Into::into)
    }

    /// 动作被接受后只清发起块，返回被清空的模型 ID。
    pub fn clear_target(&self, target: FfiDiffSelectionTarget) -> Option<u64> {
        self.inner.clear_target(&target.into())
    }

    /// 保留当前作用域，退役全部旧模型并生成新修订版本。
    pub fn reset(&self) -> Vec<u64> {
        self.inner.reset()
    }

    /// 显式关闭引擎：清空作用域、退役全部模型并关闭事件订阅表。
    pub fn close(&self) -> Vec<u64> {
        self.inner.close()
    }
}
