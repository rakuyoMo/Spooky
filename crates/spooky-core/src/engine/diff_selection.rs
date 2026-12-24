//! 补丁块无头行选区模型与按块指纹跨重载复用的会话级选区存储引擎。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::working_copy::{DiffSide, ParsedDiff, ParsedDiffHunk};

use super::staging::StatusRowId;
use super::wire::generate_uuid_v4_upper;

/// 全局递增的单块行选区模型唯一标识生成器。
static NEXT_MODEL_ID: AtomicU64 = AtomicU64::new(1);

/// 单个补丁块在当前快照中的寻址位置，只用于定位，跨重载身份由块原文字节决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DiffHunkAddress {
    /// 文件段序号。
    pub file_id: i64,

    /// 块序号。
    pub hunk_id: i64,
}

/// 补丁选区所属的文件行与暂存侧作用域。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiffSelectionScope {
    /// 文件行稳定标识。
    pub row: StatusRowId,

    /// 暂存区侧或工作区侧。
    pub side: DiffSide,
}

/// 两栏 Diff 视图中行所属的一侧。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffHunkSide {
    /// 左栏，旧版删除侧（前缀 `b'-'` / `45`）。
    Old,

    /// 右栏，新版新增侧（前缀 `b'+'` / `43`）。
    New,
}

impl DiffHunkSide {
    /// 根据统一 diff 行前缀字节解析所属栏。
    pub const fn from_prefix(prefix: u8) -> Option<Self> {
        match prefix {
            b'-' => Some(Self::Old),
            b'+' => Some(Self::New),
            _ => None,
        }
    }

    /// 返回该栏对应的单字节补丁前缀。
    pub const fn prefix(self) -> u8 {
        match self {
            Self::Old => b'-',
            Self::New => b'+',
        }
    }
}

/// 绑定单块行映射所需的轻量行元数据，避免为选区构建显示字符串或行号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffHunkLineMeta {
    /// 块内逻辑行标识。
    pub id: i64,

    /// 行前缀字节（`b' '`、`b'-'`、`b'+'`）。
    pub prefix: u8,

    /// 该行末尾是否附带 `No newline at end of file` 提示行。
    pub no_newline: bool,
}

/// 补丁行选区引擎的增量事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSelectionEvent {
    /// 选区作用域或修订版本发生变化（切文件 / 切侧 / 重置）。
    ScopeChanged {
        /// 当前选区作用域。
        scope: Option<DiffSelectionScope>,

        /// 当前选区树修订标识（UUID）。
        revision: String,
    },

    /// 单个块的已发布选中逻辑行 ID 列表（升序）。
    HunkSelectionPublished {
        /// 块地址。
        address: DiffHunkAddress,

        /// 升序排列的选中逻辑行标识集合。
        selected_line_ids: Vec<i64>,
    },
}

/// 单块行选区模型变化回调类型。
pub type LineChangeCallback = Arc<dyn Fn() + Send + Sync>;

/// 单块行选区发布回调类型。
pub type LinePublishCallback = Arc<dyn Fn(Vec<i64>) + Send + Sync>;

/// 会话级选区事件订阅回调类型。
pub type DiffSelectionEventSink = Arc<dyn Fn(DiffSelectionEvent) + Send + Sync>;

/// 单块行选区模型内部受互斥锁保护的状态。
struct LineSelectionState {
    /// 当前用于立即绘制的选中逻辑行标识集合（天然升序）。
    selected: BTreeSet<i64>,

    /// 松开鼠标或完成键盘 / 辅助功能动作后发布的块头计数。
    published_count: usize,

    /// 范围起点（显示行序号，非补丁行标识）。
    anchor: Option<usize>,

    /// 每个显示行对应的可选逻辑标识，上下文行与组合块为 `None`。
    rows: Vec<Option<i64>>,

    /// 每个显示行在两栏视图中的归属侧；上下文行为 `None`。
    sides: Vec<Option<DiffHunkSide>>,

    /// 范围切换后旧视图事件不能重新激活已退役模型。
    is_active: bool,

    /// 鼠标最初按下的显示行位置，拖动期间不改写。
    drag_start: Option<usize>,

    /// 本次拖动已锁定的增选（`true`）或取消（`false`）方向。
    drag_selecting: Option<bool>,

    /// 两栏视图里本次拖动按下的一栏；单栏为 `None`。
    drag_side: Option<DiffHunkSide>,

    /// 状态变化回调。
    on_change: Option<LineChangeCallback>,

    /// 发布选中行回调。
    on_publish: Option<LinePublishCallback>,
}

impl Default for LineSelectionState {
    fn default() -> Self {
        Self {
            selected: BTreeSet::new(),
            published_count: 0,
            anchor: None,
            rows: Vec::new(),
            sides: Vec::new(),
            is_active: true,
            drag_start: None,
            drag_selecting: None,
            drag_side: None,
            on_change: None,
            on_publish: None,
        }
    }
}

impl LineSelectionState {
    /// 清除临时拖动状态。
    fn cancel_drag_locked(&mut self) {
        self.drag_start = None;
        self.drag_selecting = None;
        self.drag_side = None;
    }

    /// 单击切换逻辑行选中态：取消时清空范围起点，添加时记住当前显示行。
    fn toggle(&mut self, id: i64, index: usize) {
        if self.selected.contains(&id) {
            self.selected.remove(&id);
            self.anchor = None;
        } else {
            self.selected.insert(id);
            self.anchor = Some(index);
        }
    }

    /// 无起点时取最后一个已选显示行，空选区则从块首开始；按 `side` 决定单栏或两栏范围。
    fn extend(&mut self, index: usize, side: Option<DiffHunkSide>) {
        let start = self
            .anchor
            .or_else(|| {
                (0..self.rows.len())
                    .rev()
                    .find(|&i| self.rows[i].is_some_and(|id| self.selected.contains(&id)))
            })
            .unwrap_or(0);

        self.anchor = Some(start);

        for i in self.span(start, index, side) {
            if let Some(id) = self.rows[i] {
                self.selected.insert(id);
            }
        }
    }

    /// 从一个显示行到另一个显示行经过的显示行（含两端，按起点到终点顺序）。
    fn span(&self, start: usize, end: usize, side: Option<DiffHunkSide>) -> Vec<usize> {
        let between: Vec<usize> = if start <= end {
            (start..=end).collect()
        } else {
            (end..=start).rev().collect()
        };

        let Some(target_side) = side else {
            return between;
        };

        if self.sides[start].unwrap_or(target_side) != target_side {
            return between;
        }

        between
            .into_iter()
            .filter(|&i| self.sides[i] == Some(target_side))
            .collect()
    }

    /// 收集当前变化回调与（可选）发布回调以便锁外派发。
    fn snapshot_callbacks(
        &self,
        publish_selected: Option<Vec<i64>>,
    ) -> (
        Option<LineChangeCallback>,
        Option<(LinePublishCallback, Vec<i64>)>,
    ) {
        let on_change = self.on_change.clone();
        let on_publish = publish_selected
            .and_then(|ids| self.on_publish.as_ref().map(|cb| (Arc::clone(cb), ids)));
        (on_change, on_publish)
    }
}

/// 单个补丁块的无头逻辑行选区模型：线程安全，正文与无换行提示共享同一逻辑标识。
pub struct DiffLineSelectionModel {
    /// 全局唯一模型实例标识。
    model_id: u64,

    /// 受互斥锁保护的内部选区状态。
    state: Mutex<LineSelectionState>,
}

impl fmt::Debug for DiffLineSelectionModel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DiffLineSelectionModel")
            .field("model_id", &self.model_id)
            .finish()
    }
}

impl Default for DiffLineSelectionModel {
    fn default() -> Self {
        Self::new()
    }
}

impl DiffLineSelectionModel {
    /// 创建全新的单块行选区模型并分配全局递增标识。
    pub fn new() -> Self {
        Self {
            model_id: NEXT_MODEL_ID.fetch_add(1, Ordering::Relaxed),
            state: Mutex::new(LineSelectionState::default()),
        }
    }

    /// 返回模型全局唯一标识。
    pub fn model_id(&self) -> u64 {
        self.model_id
    }

    /// 返回当前选中逻辑行标识列表（升序）。
    pub fn selected(&self) -> Vec<i64> {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .selected
            .iter()
            .copied()
            .collect()
    }

    /// 返回当前选中逻辑行标识集合拷贝。
    pub fn selected_set(&self) -> BTreeSet<i64> {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .selected
            .clone()
    }

    /// 返回最近一次发布的选中逻辑行数量。
    pub fn published_count(&self) -> usize {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .published_count
    }

    /// 返回当前范围起点显示行序号。
    pub fn anchor(&self) -> Option<usize> {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .anchor
    }

    /// 返回显示行到可选逻辑行 ID 的映射拷贝。
    pub fn rows(&self) -> Vec<Option<i64>> {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .rows
            .clone()
    }

    /// 返回显示行到可选两栏归属侧的映射拷贝。
    pub fn sides(&self) -> Vec<Option<DiffHunkSide>> {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .sides
            .clone()
    }

    /// 返回当前模型是否仍处于激活状态。
    pub fn is_active(&self) -> bool {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .is_active
    }

    /// 设置状态变化回调。
    pub fn set_on_change(&self, callback: Option<LineChangeCallback>) {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .on_change = callback;
    }

    /// 设置发布选中行回调。
    pub fn set_on_publish(&self, callback: Option<LinePublishCallback>) {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .on_publish = callback;
    }

    /// 零字符串分配地绑定显示行与逻辑行映射；映射未变时保留既有选择。
    pub fn bind(&self, lines: &[DiffHunkLineMeta], is_combined: bool) {
        self.bind_iter(lines.iter().copied(), lines.len(), is_combined);
    }

    /// 直接消费已解析的 `ParsedDiffHunk` 绑定行映射。
    pub fn bind_parsed_hunk(&self, hunk: &ParsedDiffHunk) {
        let is_combined = hunk.combined_ranges.is_some();
        let iter = hunk.lines.iter().map(|line| DiffHunkLineMeta {
            id: line.id,
            prefix: line.prefix,
            no_newline: line.no_newline,
        });

        self.bind_iter(iter, hunk.lines.len(), is_combined);
    }

    /// 内部共享迭代器绑定实现，避免额外分配临时向量。
    fn bind_iter(
        &self,
        lines: impl Iterator<Item = DiffHunkLineMeta>,
        estimated_len: usize,
        is_combined: bool,
    ) {
        let mut next_rows = Vec::with_capacity(estimated_len);
        let mut next_sides = Vec::with_capacity(estimated_len);

        for line in lines {
            let side = DiffHunkSide::from_prefix(line.prefix);
            let row_id = if !is_combined && side.is_some() {
                Some(line.id)
            } else {
                None
            };

            next_rows.push(row_id);
            next_sides.push(side);

            if line.no_newline {
                next_rows.push(row_id);
                next_sides.push(side);
            }
        }

        let callbacks = {
            let mut guard = self.state.lock().expect("line selection lock poisoned");

            if !guard.is_active {
                return;
            }

            if guard.rows == next_rows {
                guard.sides = next_sides;
                return;
            }

            guard.selected.clear();
            guard.published_count = 0;
            guard.anchor = None;
            guard.cancel_drag_locked();
            guard.rows = next_rows;
            guard.sides = next_sides;
            guard.snapshot_callbacks(Some(Vec::new()))
        };

        dispatch_line_callbacks(callbacks);
    }

    /// 按下即修改当前选区，块头发布计数保持上次发布值不变。
    pub fn begin(&self, index: usize, extending: bool, side: Option<DiffHunkSide>) {
        let callbacks = {
            let mut guard = self.state.lock().expect("line selection lock poisoned");

            if !guard.is_active || index >= guard.rows.len() {
                return;
            }

            guard.drag_start = Some(index);
            guard.drag_selecting = None;
            guard.drag_side = side;

            let Some(id) = guard.rows[index] else {
                return;
            };

            if extending {
                guard.drag_selecting = Some(true);
                guard.extend(index, side);
            } else {
                let adding = !guard.selected.contains(&id);
                guard.drag_selecting = Some(adding);
                guard.toggle(id, index);
            }

            guard.snapshot_callbacks(None)
        };

        dispatch_line_callbacks(callbacks);
    }

    /// 沿初始位置到当前位置累计处理，回拖不撤销已经改变的单位。
    pub fn drag(&self, index: usize) {
        let callbacks = {
            let mut guard = self.state.lock().expect("line selection lock poisoned");

            if !guard.is_active || index >= guard.rows.len() {
                return;
            }

            let Some(start) = guard.drag_start else {
                return;
            };

            let identifiers: Vec<i64> = guard
                .span(start, index, guard.drag_side)
                .into_iter()
                .filter_map(|row_idx| guard.rows[row_idx])
                .collect();

            let Some(&first) = identifiers.first() else {
                return;
            };

            if guard.drag_selecting.is_none() {
                guard.drag_selecting = Some(!guard.selected.contains(&first));
            }

            if guard.drag_selecting == Some(true) {
                guard.selected.extend(identifiers);
            } else {
                for id in identifiers {
                    guard.selected.remove(&id);
                }
            }

            guard.snapshot_callbacks(None)
        };

        dispatch_line_callbacks(callbacks);
    }

    /// 鼠标松开后同步已发布逻辑单位数量并触发发布回调。
    pub fn end(&self) {
        let callbacks = {
            let mut guard = self.state.lock().expect("line selection lock poisoned");
            guard.cancel_drag_locked();
            guard.published_count = guard.selected.len();

            let published: Vec<i64> = guard.selected.iter().copied().collect();
            guard.snapshot_callbacks(Some(published))
        };

        dispatch_line_callbacks(callbacks);
    }

    /// Space 与辅助功能激活是完整的一次选择，修改后立即发布。
    pub fn activate(&self, index: usize, extending: bool) {
        let callbacks = {
            let mut guard = self.state.lock().expect("line selection lock poisoned");

            if !guard.is_active || index >= guard.rows.len() {
                return;
            }

            let Some(id) = guard.rows[index] else {
                return;
            };

            if extending {
                guard.extend(index, None);
            } else {
                guard.toggle(id, index);
            }

            guard.cancel_drag_locked();
            guard.published_count = guard.selected.len();

            let published: Vec<i64> = guard.selected.iter().copied().collect();
            guard.snapshot_callbacks(Some(published))
        };

        dispatch_line_callbacks(callbacks);
    }

    /// 禁用时只结束临时拖动，不修改现有选择和范围起点。
    pub fn cancel_drag(&self) {
        self.state
            .lock()
            .expect("line selection lock poisoned")
            .cancel_drag_locked();
    }

    /// 清空本块选择与全部交互状态。
    pub fn clear(&self) {
        let callbacks = {
            let mut guard = self.state.lock().expect("line selection lock poisoned");
            guard.selected.clear();
            guard.published_count = 0;
            guard.anchor = None;
            guard.cancel_drag_locked();
            guard.snapshot_callbacks(Some(Vec::new()))
        };

        dispatch_line_callbacks(callbacks);
    }

    /// 退出当前范围后清空并永久停止接收旧视图的事件。
    pub fn invalidate(&self) {
        let callbacks = {
            let mut guard = self.state.lock().expect("line selection lock poisoned");
            guard.selected.clear();
            guard.published_count = 0;
            guard.anchor = None;
            guard.cancel_drag_locked();
            guard.is_active = false;
            guard.snapshot_callbacks(Some(Vec::new()))
        };

        dispatch_line_callbacks(callbacks);
    }
}

/// 延迟确认捕获的块身份，阻止切走再切回后误清掉新选区。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSelectionTarget {
    /// 发起动作时的文件与暂存侧。
    pub scope: DiffSelectionScope,

    /// 完整原始块字节指纹。
    pub raw: Vec<u8>,

    /// 发起动作时的无头选择模型实例标识。
    pub model_id: u64,
}

/// 提交给 `reconcile` 的单个普通块输入切片。
#[derive(Debug, Clone, Copy)]
pub struct ReconcileHunkInput<'a> {
    /// 当前快照中的块地址。
    pub address: DiffHunkAddress,

    /// 块原始字节切片。
    pub raw: &'a [u8],

    /// 块内行元数据切片。
    pub lines: &'a [DiffHunkLineMeta],
}

/// `reconcile` 执行后的结果摘要。
#[derive(Debug, Clone)]
pub struct ReconcileSummary {
    /// 当前快照下各普通块对应的激活模型。
    pub active: Vec<(DiffHunkAddress, Arc<DiffLineSelectionModel>)>,

    /// 本次被淘汰退役的旧模型 ID 列表。
    pub retired_model_ids: Vec<u64>,
}

/// 当前快照中一个普通块的绑定记录。
struct StoreEntry {
    /// 仅用于当前快照寻址的文件段与块序号。
    address: DiffHunkAddress,

    /// 跨重载身份只由原始块字节决定。
    raw: Vec<u8>,

    /// 可复用的逻辑选择模型。
    model: Arc<DiffLineSelectionModel>,
}

/// 选区订阅者表，独立于选区条目状态锁以避免回调重入死锁。
#[derive(Default)]
struct SubscriberTable {
    /// 下一个订阅句柄。
    next_id: u64,

    /// 已关闭标记。
    closed: bool,

    /// 活跃订阅回调。
    sinks: HashMap<u64, DiffSelectionEventSink>,
}

impl SubscriberTable {
    /// 向外广播单条事件（释放表锁后再执行回调）。
    fn emit(table: &Mutex<Self>, event: DiffSelectionEvent) {
        let sinks: Vec<DiffSelectionEventSink> = {
            let guard = table.lock().expect("diff selection subscribers poisoned");

            if guard.closed || guard.sinks.is_empty() {
                return;
            }

            guard.sinks.values().cloned().collect()
        };

        for sink in sinks {
            sink(event.clone());
        }
    }
}

/// 会话级补丁选区引擎受互斥锁保护的核心状态。
struct DiffSelectionState {
    /// 当前作用域，切换后不恢复旧作用域的选择。
    scope: Option<DiffSelectionScope>,

    /// 文件 / 侧 / 设置重置时更新的修订 UUID。
    revision: String,

    /// 当前快照的普通块映射列表。
    entries: Vec<StoreEntry>,

    /// 每次重置或作用域切换递增的代次，防止并发 `reconcile` 覆盖已重置状态。
    generation: u64,

    /// 引擎是否已关闭。
    closed: bool,
}

/// 会话当前文件和暂存侧的无头行选区引擎：按完整块原文字节指纹在成功重载后复用模型。
pub struct DiffSelectionEngine {
    /// 选区内部状态。
    state: Mutex<DiffSelectionState>,

    /// 独立事件订阅表。
    subscribers: Arc<Mutex<SubscriberTable>>,
}

impl Default for DiffSelectionEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl DiffSelectionEngine {
    /// 创建无头行选区引擎。
    pub fn new() -> Self {
        Self {
            state: Mutex::new(DiffSelectionState {
                scope: None,
                revision: generate_uuid_v4_upper(),
                entries: Vec::new(),
                generation: 0,
                closed: false,
            }),
            subscribers: Arc::new(Mutex::new(SubscriberTable {
                next_id: 1,
                closed: false,
                sinks: HashMap::new(),
            })),
        }
    }

    /// 订阅选区增量事件，返回订阅句柄；引擎已关闭时返回 `0`。
    pub fn subscribe(&self, sink: DiffSelectionEventSink) -> u64 {
        let mut guard = self
            .subscribers
            .lock()
            .expect("diff selection subscribers poisoned");

        if guard.closed {
            return 0;
        }

        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        guard.sinks.insert(id, sink);
        id
    }

    /// 取消订阅指定句柄。
    pub fn unsubscribe(&self, id: u64) {
        if id == 0 {
            return;
        }

        let mut guard = self
            .subscribers
            .lock()
            .expect("diff selection subscribers poisoned");
        guard.sinks.remove(&id);
    }

    /// 返回当前选区作用域。
    pub fn scope(&self) -> Option<DiffSelectionScope> {
        self.state
            .lock()
            .expect("diff selection state poisoned")
            .scope
            .clone()
    }

    /// 返回当前修订版本 UUID 字符串。
    pub fn revision(&self) -> String {
        self.state
            .lock()
            .expect("diff selection state poisoned")
            .revision
            .clone()
    }

    /// 切换到指定文件行与暂存侧，若作用域变化则退役旧模型并返回退役模型 ID 列表。
    pub fn set_scope(&self, row: Option<StatusRowId>, side: DiffSide) -> Vec<u64> {
        let next = row.map(|value| DiffSelectionScope { row: value, side });

        let changed = {
            let mut guard = self.state.lock().expect("diff selection state poisoned");

            if guard.scope == next {
                return Vec::new();
            }

            guard.scope = next;
            true
        };

        if changed { self.reset() } else { Vec::new() }
    }

    /// 按块原文字节指纹逐块匹配复用，重复原文仍各自保有独立模型。
    pub fn reconcile(&self, hunks: &[ReconcileHunkInput<'_>]) -> ReconcileSummary {
        self.reconcile_drive(hunks.len(), |previous, subscribers, scratch| {
            let mut next_entries = Vec::with_capacity(hunks.len());

            for hunk in hunks {
                let entry = reconcile_one_entry(
                    previous,
                    subscribers,
                    hunk.address,
                    hunk.raw,
                    scratch,
                    |buf| {
                        buf.clear();
                        buf.extend_from_slice(hunk.lines);
                    },
                );
                next_entries.push(entry);
            }

            next_entries
        })
    }

    /// 解析紧凑平面二进制缓冲区并执行对齐复用（供跨 FFI 5 万行大 Diff 零对象拷贝传输）。
    pub fn reconcile_packed(&self, blob: &[u8]) -> ReconcileSummary {
        if blob.is_empty() {
            return self.reconcile(&[]);
        }

        let Some(hunk_count) = read_u32_le(blob, 0) else {
            return self.reconcile(&[]);
        };
        let hunk_count = hunk_count as usize;

        self.reconcile_drive(hunk_count, |previous, subscribers, scratch| {
            let mut cursor = 4usize;
            let mut next_entries = Vec::with_capacity(hunk_count.min(4096));

            for _ in 0..hunk_count {
                let Some(file_id) = read_i64_le(blob, cursor) else {
                    break;
                };
                let Some(hunk_id) = read_i64_le(blob, cursor + 8) else {
                    break;
                };
                let Some(raw_len) = read_u32_le(blob, cursor + 16) else {
                    break;
                };
                let Some(line_count) = read_u32_le(blob, cursor + 20) else {
                    break;
                };
                cursor += 24;

                let raw_len = raw_len as usize;
                let line_count = line_count as usize;
                let Some(raw_end) = cursor.checked_add(raw_len) else {
                    break;
                };
                let Some(raw_bytes) = blob.get(cursor..raw_end) else {
                    break;
                };

                let Some(lines_byte_len) = line_count.checked_mul(8) else {
                    break;
                };
                let Some(lines_end) = raw_end.checked_add(lines_byte_len) else {
                    break;
                };
                let Some(lines_bytes) = blob.get(raw_end..lines_end) else {
                    break;
                };

                cursor = lines_end;

                let address = DiffHunkAddress { file_id, hunk_id };
                let entry = reconcile_one_entry(
                    previous,
                    subscribers,
                    address,
                    raw_bytes,
                    scratch,
                    |buf| {
                        buf.clear();
                        buf.reserve(line_count);

                        for chunk in lines_bytes.as_chunks::<8>().0 {
                            let line_id =
                                i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                            buf.push(DiffHunkLineMeta {
                                id: i64::from(line_id),
                                prefix: chunk[4],
                                no_newline: chunk[5] != 0,
                            });
                        }
                    },
                );
                next_entries.push(entry);
            }

            next_entries
        })
    }

    /// 直接消费 Rust `ParsedDiff` 与原始补丁字节执行对齐复用（组合块不进入可写选择路径）。
    pub fn reconcile_parsed_diff(&self, diff: Option<(&ParsedDiff, &[u8])>) -> ReconcileSummary {
        let Some((parsed, patch)) = diff else {
            return self.reconcile(&[]);
        };

        let estimated_hunks: usize = parsed
            .files
            .iter()
            .map(|file| {
                file.hunks
                    .iter()
                    .filter(|hunk| hunk.combined_ranges.is_none())
                    .count()
            })
            .sum();

        self.reconcile_drive(estimated_hunks, |previous, subscribers, scratch| {
            let mut next_entries = Vec::with_capacity(estimated_hunks);

            for file in &parsed.files {
                for hunk in &file.hunks {
                    if hunk.combined_ranges.is_some() {
                        continue;
                    }

                    let start = hunk.raw_start as usize;
                    let end = start.saturating_add(hunk.raw_len as usize);
                    let raw = patch.get(start..end).unwrap_or(&[]);
                    let address = DiffHunkAddress {
                        file_id: file.id,
                        hunk_id: hunk.id,
                    };

                    let entry =
                        reconcile_one_entry(previous, subscribers, address, raw, scratch, |buf| {
                            buf.clear();
                            buf.reserve(hunk.lines.len());

                            for line in &hunk.lines {
                                buf.push(DiffHunkLineMeta {
                                    id: line.id,
                                    prefix: line.prefix,
                                    no_newline: line.no_newline,
                                });
                            }
                        });
                    next_entries.push(entry);
                }
            }

            next_entries
        })
    }

    /// 通用对齐驱动：持锁取出旧条目，在锁外完成指纹匹配与模型激活，避免回调重入死锁。
    fn reconcile_drive<F>(&self, estimated_count: usize, build: F) -> ReconcileSummary
    where
        F: FnOnce(
            &mut HashMap<Vec<u8>, VecDeque<Arc<DiffLineSelectionModel>>>,
            &Arc<Mutex<SubscriberTable>>,
            &mut Vec<DiffHunkLineMeta>,
        ) -> Vec<StoreEntry>,
    {
        let (old_entries, expected_generation, is_closed) = {
            let mut guard = self.state.lock().expect("diff selection state poisoned");
            let entries = std::mem::take(&mut guard.entries);
            (entries, guard.generation, guard.closed)
        };

        if is_closed {
            let retired = retire_entries(old_entries);

            return ReconcileSummary {
                active: Vec::new(),
                retired_model_ids: retired,
            };
        }

        let mut previous: HashMap<Vec<u8>, VecDeque<Arc<DiffLineSelectionModel>>> =
            HashMap::with_capacity(old_entries.len().max(estimated_count.min(256)));

        for entry in old_entries {
            previous
                .entry(entry.raw)
                .or_default()
                .push_back(entry.model);
        }

        let mut scratch = Vec::new();
        let next_entries = build(&mut previous, &self.subscribers, &mut scratch);

        let mut retired_model_ids = Vec::new();

        for queue in previous.into_values() {
            for model in queue {
                let id = model.model_id();
                model.invalidate();
                retired_model_ids.push(id);
            }
        }

        let displaced_or_aborted = {
            let mut guard = self.state.lock().expect("diff selection state poisoned");

            if guard.closed || guard.generation != expected_generation {
                Some(next_entries)
            } else {
                let replaced = std::mem::replace(&mut guard.entries, next_entries);

                if replaced.is_empty() {
                    None
                } else {
                    Some(replaced)
                }
            }
        };

        if let Some(to_retire) = displaced_or_aborted {
            retired_model_ids.extend(retire_entries(to_retire));

            let guard = self.state.lock().expect("diff selection state poisoned");

            if guard.closed || guard.generation != expected_generation {
                return ReconcileSummary {
                    active: Vec::new(),
                    retired_model_ids,
                };
            }
        }

        let active = {
            let guard = self.state.lock().expect("diff selection state poisoned");
            guard
                .entries
                .iter()
                .map(|entry| (entry.address, Arc::clone(&entry.model)))
                .collect()
        };

        ReconcileSummary {
            active,
            retired_model_ids,
        }
    }

    /// 返回当前快照中指定块地址对应的选区模型。
    pub fn selection(&self, file_id: i64, hunk_id: i64) -> Option<Arc<DiffLineSelectionModel>> {
        let address = DiffHunkAddress { file_id, hunk_id };

        self.state
            .lock()
            .expect("diff selection state poisoned")
            .entries
            .iter()
            .find(|entry| entry.address == address)
            .map(|entry| Arc::clone(&entry.model))
    }

    /// 捕获本次确认真正执行后应清空的块身份与原始字节指纹。
    pub fn target(&self, file_id: i64, hunk_id: i64) -> Option<DiffSelectionTarget> {
        let address = DiffHunkAddress { file_id, hunk_id };
        let guard = self.state.lock().expect("diff selection state poisoned");
        let scope = guard.scope.clone()?;
        let entry = guard
            .entries
            .iter()
            .find(|entry| entry.address == address)?;

        Some(DiffSelectionTarget {
            scope,
            raw: entry.raw.clone(),
            model_id: entry.model.model_id(),
        })
    }

    /// 动作被接受后只清发起块；作用域切换或原文变化后的确认不影响新状态。
    pub fn clear_target(&self, target: &DiffSelectionTarget) -> Option<u64> {
        let model = {
            let guard = self.state.lock().expect("diff selection state poisoned");

            if guard.scope.as_ref() != Some(&target.scope) {
                return None;
            }

            guard
                .entries
                .iter()
                .find(|entry| entry.model.model_id() == target.model_id && entry.raw == target.raw)
                .map(|entry| Arc::clone(&entry.model))
        };

        let model = model?;
        let model_id = model.model_id();
        model.clear();
        Some(model_id)
    }

    /// 保留当前作用域，退役全部旧模型并生成新修订版本。
    pub fn reset(&self) -> Vec<u64> {
        let (old_entries, scope, revision) = {
            let mut guard = self.state.lock().expect("diff selection state poisoned");
            let entries = std::mem::take(&mut guard.entries);
            guard.revision = generate_uuid_v4_upper();
            guard.generation = guard.generation.wrapping_add(1);
            (entries, guard.scope.clone(), guard.revision.clone())
        };

        let retired = retire_entries(old_entries);

        SubscriberTable::emit(
            &self.subscribers,
            DiffSelectionEvent::ScopeChanged { scope, revision },
        );

        retired
    }

    /// 显式关闭引擎：清空作用域、退役全部模型并关闭事件订阅表。
    pub fn close(&self) -> Vec<u64> {
        let (old_entries, revision) = {
            let mut guard = self.state.lock().expect("diff selection state poisoned");
            guard.scope = None;
            guard.closed = true;
            guard.revision = generate_uuid_v4_upper();
            guard.generation = guard.generation.wrapping_add(1);
            (std::mem::take(&mut guard.entries), guard.revision.clone())
        };

        let retired = retire_entries(old_entries);

        SubscriberTable::emit(
            &self.subscribers,
            DiffSelectionEvent::ScopeChanged {
                scope: None,
                revision,
            },
        );

        {
            let mut sub_guard = self
                .subscribers
                .lock()
                .expect("diff selection subscribers poisoned");
            sub_guard.closed = true;
            sub_guard.sinks.clear();
        }

        retired
    }
}

/// 在已释放行模型锁后顺序执行变化与发布回调。
fn dispatch_line_callbacks(
    callbacks: (
        Option<LineChangeCallback>,
        Option<(LinePublishCallback, Vec<i64>)>,
    ),
) {
    if let Some(on_change) = callbacks.0 {
        on_change();
    }

    if let Some((on_publish, ids)) = callbacks.1 {
        on_publish(ids);
    }
}

/// 退役一组绑定条目并返回其模型 ID 列表。
fn retire_entries(entries: Vec<StoreEntry>) -> Vec<u64> {
    let mut ids = Vec::with_capacity(entries.len());

    for entry in entries {
        let id = entry.model.model_id();
        entry.model.invalidate();
        ids.push(id);
    }

    ids
}

/// 从小端序字节切片中安全读取 `u32`。
fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 从小端序字节切片中安全读取 `i64`。
fn read_i64_le(bytes: &[u8], offset: usize) -> Option<i64> {
    let slice = bytes.get(offset..offset + 8)?;
    Some(i64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// 从 `previous` 中按字节指纹弹出匹配旧模型（唯一匹配时零字节拷贝移动 `Vec<u8>`）。
fn pop_reused_model(
    previous: &mut HashMap<Vec<u8>, VecDeque<Arc<DiffLineSelectionModel>>>,
    raw: &[u8],
) -> Option<(Vec<u8>, Arc<DiffLineSelectionModel>)> {
    let queue_len = previous.get(raw)?.len();

    if queue_len <= 1 {
        let (owned_raw, mut queue) = previous.remove_entry(raw)?;
        let model = queue.pop_front()?;
        Some((owned_raw, model))
    } else {
        let model = previous.get_mut(raw)?.pop_front()?;
        Some((raw.to_vec(), model))
    }
}

/// 匹配或新建单个块的绑定条目；命中非空原文指纹时跳过 `bind` 热路径。
fn reconcile_one_entry<F>(
    previous: &mut HashMap<Vec<u8>, VecDeque<Arc<DiffLineSelectionModel>>>,
    subscribers: &Arc<Mutex<SubscriberTable>>,
    address: DiffHunkAddress,
    raw: &[u8],
    scratch: &mut Vec<DiffHunkLineMeta>,
    fill_lines: F,
) -> StoreEntry
where
    F: FnOnce(&mut Vec<DiffHunkLineMeta>),
{
    let reused = pop_reused_model(previous, raw);
    let weak_subs = Arc::downgrade(subscribers);
    let publish_cb: LinePublishCallback = Arc::new(move |selected_line_ids| {
        if let Some(table) = weak_subs.upgrade() {
            SubscriberTable::emit(
                &table,
                DiffSelectionEvent::HunkSelectionPublished {
                    address,
                    selected_line_ids,
                },
            );
        }
    });

    if let Some((owned_raw, model)) = reused {
        model.set_on_publish(Some(publish_cb));

        if raw.is_empty() {
            fill_lines(scratch);
            model.bind(scratch, false);
        }

        model.end();

        return StoreEntry {
            address,
            raw: owned_raw,
            model,
        };
    }

    let model = Arc::new(DiffLineSelectionModel::new());
    model.set_on_publish(Some(publish_cb));
    fill_lines(scratch);
    model.bind(scratch, false);
    model.end();

    StoreEntry {
        address,
        raw: raw.to_vec(),
        model,
    }
}

#[cfg(test)]
mod tests {
    use crate::working_copy::{StatusEntryKind, parse_repository_diff};

    use super::*;

    fn meta(id: i64, prefix: u8, no_newline: bool) -> DiffHunkLineMeta {
        DiffHunkLineMeta {
            id,
            prefix,
            no_newline,
        }
    }

    fn pack_hunks(hunks: &[(i64, i64, &[u8], &[DiffHunkLineMeta])]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(hunks.len() as u32).to_le_bytes());

        for &(file_id, hunk_id, raw, lines) in hunks {
            buf.extend_from_slice(&file_id.to_le_bytes());
            buf.extend_from_slice(&hunk_id.to_le_bytes());
            buf.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(lines.len() as u32).to_le_bytes());
            buf.extend_from_slice(raw);

            for line in lines {
                buf.extend_from_slice(&(line.id as i32).to_le_bytes());
                buf.push(line.prefix);
                buf.push(u8::from(line.no_newline));
                buf.extend_from_slice(&[0u8, 0u8]);
            }
        }

        buf
    }

    #[test]
    fn line_selection_model_handles_click_drag_side_and_no_newline() {
        let model = DiffLineSelectionModel::new();
        let lines = [
            meta(0, b' ', false),
            meta(1, b'-', false),
            meta(2, b'-', true),
            meta(3, b'+', false),
            meta(4, b' ', false),
        ];

        model.bind(&lines, false);

        // 第 2 行的无换行提示行共享逻辑 ID 2 与 Old 侧。
        assert_eq!(
            model.rows(),
            vec![None, Some(1), Some(2), Some(2), Some(3), None]
        );
        assert_eq!(
            model.sides(),
            vec![
                None,
                Some(DiffHunkSide::Old),
                Some(DiffHunkSide::Old),
                Some(DiffHunkSide::Old),
                Some(DiffHunkSide::New),
                None,
            ]
        );

        // 按下第 1 行时立即改选区，但 published_count 直到 end() 才更新。
        model.begin(1, false, Some(DiffHunkSide::Old));
        assert_eq!(model.selected(), vec![1]);
        assert_eq!(model.published_count(), 0);

        // 拖动到第 3 行（无换行提示行）并回拖；回拖不撤销。
        model.drag(3);
        assert_eq!(model.selected(), vec![1, 2]);
        model.drag(1);
        assert_eq!(model.selected(), vec![1, 2]);
        model.end();
        assert_eq!(model.published_count(), 2);

        // 两栏同侧扩选只选目标侧行。
        model.clear();
        model.begin(1, false, Some(DiffHunkSide::Old));
        model.end();
        model.begin(4, true, Some(DiffHunkSide::Old));
        model.end();
        assert_eq!(model.selected(), vec![1, 2]);

        // 跨栏扩选（从 Old 到 New）取连续显示行中的全部改动行。
        model.clear();
        model.begin(1, false, Some(DiffHunkSide::Old));
        model.end();
        model.begin(4, true, Some(DiffHunkSide::New));
        model.end();
        assert_eq!(model.selected(), vec![1, 2, 3]);

        // 相同 rows 再次 bind 保留现有选择；组合块清空为全 None。
        model.bind(&lines, false);
        assert_eq!(model.selected(), vec![1, 2, 3]);
        model.bind(&lines, true);
        assert!(model.selected().is_empty());
        assert_eq!(model.rows(), vec![None; 6]);

        // invalidate 后拒绝一切交互。
        model.invalidate();
        assert!(!model.is_active());
        model.activate(1, false);
        assert!(model.selected().is_empty());
    }

    #[test]
    fn selection_engine_reuses_models_by_raw_fingerprint_and_packed_protocol() {
        let engine = DiffSelectionEngine::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);

        let sub_id = engine.subscribe(Arc::new(move |event| {
            events_clone.lock().expect("events").push(event);
        }));

        let row = StatusRowId::new("a.txt", StatusEntryKind::Tracked);
        let retired = engine.set_scope(Some(row.clone()), DiffSide::Unstaged);
        assert!(retired.is_empty());
        assert_eq!(
            engine.scope(),
            Some(DiffSelectionScope {
                row: row.clone(),
                side: DiffSide::Unstaged
            })
        );

        let lines = [meta(0, b'-', false), meta(1, b'+', false)];
        let raw_a = b"@@ -1 +1 @@\n-old\n+new\n";
        let raw_b = b"@@ -10 +10 @@\n-foo\n+bar\n";

        // 两个相同指纹的重复块应各自保有独立模型。
        let blob1 = pack_hunks(&[(0, 0, raw_a, &lines), (0, 1, raw_a, &lines)]);
        let summary1 = engine.reconcile_packed(&blob1);
        assert_eq!(summary1.active.len(), 2);
        let id0 = summary1.active[0].1.model_id();
        let id1 = summary1.active[1].1.model_id();
        assert_ne!(id0, id1);

        summary1.active[0].1.activate(0, false);
        assert_eq!(summary1.active[0].1.selected(), vec![0]);
        assert!(summary1.active[1].1.selected().is_empty());

        // 重排块顺序并替换第二个块，第一个块应无拷贝直接复用并保留选区，第二个块退役。
        let blob2 = pack_hunks(&[(1, 3, raw_a, &lines), (1, 4, raw_b, &lines)]);
        let summary2 = engine.reconcile_packed(&blob2);
        assert_eq!(summary2.active[0].1.model_id(), id0);
        assert_eq!(summary2.active[0].1.selected(), vec![0]);
        assert_eq!(summary2.retired_model_ids, vec![id1]);

        let target = engine.target(1, 3).expect("target");
        assert_eq!(target.model_id, id0);
        assert_eq!(engine.clear_target(&target), Some(id0));
        assert!(summary2.active[0].1.selected().is_empty());

        // 切换 scope 后旧 target 不应影响新状态。
        let retired_on_scope = engine.set_scope(Some(row), DiffSide::Staged);
        assert_eq!(retired_on_scope.len(), 2);
        assert!(engine.clear_target(&target).is_none());

        // 验证 reconcile_parsed_diff 跳过组合块并正确映射普通块。
        let patch = b"diff --git a/a.txt b/a.txt\nindex 1111111..2222222 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        let parsed = parse_repository_diff(patch).expect("parse diff");
        let summary3 = engine.reconcile_parsed_diff(Some((&parsed, patch)));
        assert_eq!(summary3.active.len(), 1);
        assert!(engine.selection(0, 0).is_some());

        engine.unsubscribe(sub_id);
        let closed_retired = engine.close();
        assert_eq!(closed_retired.len(), 1);
        assert!(!events.lock().expect("events").is_empty());
    }

    #[test]
    fn duplicate_raw_hunks_reuse_models_in_fifo_order_and_retire_surplus() {
        let engine = DiffSelectionEngine::new();
        let row = StatusRowId::new("dup.txt", StatusEntryKind::Tracked);
        engine.set_scope(Some(row), DiffSide::Unstaged);

        let lines = [meta(0, b'-', false), meta(1, b'+', false)];
        let raw_a = b"@@ -1 +1 @@\n-old\n+new\n";

        // 三个原文完全相同的块分别选中行 [0]、行 [1] 与不选。
        let blob1 = pack_hunks(&[
            (0, 0, raw_a, &lines),
            (0, 1, raw_a, &lines),
            (0, 2, raw_a, &lines),
        ]);
        let summary1 = engine.reconcile_packed(&blob1);
        assert_eq!(summary1.active.len(), 3);

        let m0 = Arc::clone(&summary1.active[0].1);
        let m1 = Arc::clone(&summary1.active[1].1);
        let m2 = Arc::clone(&summary1.active[2].1);
        let id0 = m0.model_id();
        let id1 = m1.model_id();
        let id2 = m2.model_id();

        m0.activate(0, false);
        m1.activate(1, false);
        assert_eq!(m0.selected(), vec![0]);
        assert_eq!(m1.selected(), vec![1]);
        assert!(m2.selected().is_empty());

        // 重载后缩减为两个相同原文块：按 FIFO 复用前两个模型，第 3 个模型退役并失活。
        let blob2 = pack_hunks(&[(1, 10, raw_a, &lines), (1, 11, raw_a, &lines)]);
        let summary2 = engine.reconcile_packed(&blob2);
        assert_eq!(summary2.active.len(), 2);
        assert_eq!(summary2.active[0].1.model_id(), id0);
        assert_eq!(summary2.active[0].1.selected(), vec![0]);
        assert_eq!(summary2.active[1].1.model_id(), id1);
        assert_eq!(summary2.active[1].1.selected(), vec![1]);
        assert_eq!(summary2.retired_model_ids, vec![id2]);
        assert!(m0.is_active());
        assert!(m1.is_active());
        assert!(!m2.is_active());
    }

    #[test]
    fn clear_target_isolates_adjacent_hunks_guards_raw_change_and_reset_keeps_scope() {
        let engine = DiffSelectionEngine::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);

        let sub_id = engine.subscribe(Arc::new(move |event| {
            events_clone.lock().expect("events").push(event);
        }));

        let row = StatusRowId::new("multi.txt", StatusEntryKind::Tracked);
        engine.set_scope(Some(row.clone()), DiffSide::Unstaged);

        let lines = [meta(0, b'-', false), meta(1, b'+', false)];
        let raw_a = b"@@ -1 +1 @@\n-old-a\n+new-a\n";
        let raw_b = b"@@ -10 +10 @@\n-old-b\n+new-b\n";
        let raw_b_changed = b"@@ -10 +10 @@\n-old-b\n+changed-b\n";

        // 同一文件两个块分别持有选区。
        let blob1 = pack_hunks(&[(0, 0, raw_a, &lines), (0, 1, raw_b, &lines)]);
        let summary1 = engine.reconcile_packed(&blob1);
        let m_a = Arc::clone(&summary1.active[0].1);
        let m_b = Arc::clone(&summary1.active[1].1);
        m_a.activate(0, false);
        m_b.activate(1, false);

        // “clear_target” 只清空发起块 “0”，不得影响相邻块 “1” 的选区。
        let target_a = engine.target(0, 0).expect("target_a");
        let target_b_before = engine.target(0, 1).expect("target_b");
        assert_eq!(engine.clear_target(&target_a), Some(m_a.model_id()));
        assert!(m_a.selected().is_empty());
        assert_eq!(m_b.selected(), vec![1]);

        // 重载后块 “1” 原文发生变化，再用旧 “target_b_before” 清理必须返回 “None” 且不误清。
        let blob2 = pack_hunks(&[(0, 0, raw_a, &lines), (0, 1, raw_b_changed, &lines)]);
        let summary2 = engine.reconcile_packed(&blob2);
        let new_m_a = Arc::clone(&summary2.active[0].1);
        let new_m_b = Arc::clone(&summary2.active[1].1);
        new_m_b.activate(0, false);

        assert!(engine.clear_target(&target_b_before).is_none());
        assert_eq!(new_m_b.selected(), vec![0]);

        // 调用 “reset()” 保留作用域、刷新 “revision”、退役全部旧模型并发出 “ScopeChanged”。
        let scope_before = engine.scope();
        let revision_before = engine.revision();
        events.lock().expect("events").clear();

        let retired = engine.reset();
        assert_eq!(retired.len(), 2);
        assert!(!new_m_a.is_active());
        assert!(!new_m_b.is_active());
        assert_eq!(
            engine.scope(),
            Some(DiffSelectionScope {
                row,
                side: DiffSide::Unstaged,
            })
        );
        assert_eq!(engine.scope(), scope_before);

        let revision_after = engine.revision();
        assert_ne!(revision_after, revision_before);
        assert_eq!(
            *events.lock().expect("events"),
            vec![
                DiffSelectionEvent::HunkSelectionPublished {
                    address: DiffHunkAddress {
                        file_id: 0,
                        hunk_id: 0,
                    },
                    selected_line_ids: Vec::new(),
                },
                DiffSelectionEvent::HunkSelectionPublished {
                    address: DiffHunkAddress {
                        file_id: 0,
                        hunk_id: 1,
                    },
                    selected_line_ids: Vec::new(),
                },
                DiffSelectionEvent::ScopeChanged {
                    scope: scope_before,
                    revision: revision_after,
                },
            ]
        );

        engine.unsubscribe(sub_id);
        engine.close();
    }
}
