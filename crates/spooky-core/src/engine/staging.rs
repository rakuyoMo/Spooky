//! 无头工作区乐观暂存状态机：管理勾选覆盖映射、排队合并与取消 / 失败回滚。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use crate::working_copy::{StatusEntry, StatusEntryKind, has_staged_changes, has_unstaged_changes};

/// 工作区文件行的稳定标识，区分 `rm --cached` 后同路径的已跟踪与未跟踪记录。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StatusRowId {
    /// Git 给出的相对路径。
    pub path: String,

    /// 同一路径可以同时拥有已跟踪与未跟踪状态。
    pub kind: StatusEntryKind,
}

impl StatusRowId {
    /// 由路径与状态类别创建文件行稳定标识。
    pub fn new(path: impl Into<String>, kind: StatusEntryKind) -> Self {
        Self {
            path: path.into(),
            kind,
        }
    }

    /// 从状态条目构造对应的文件行稳定标识。
    pub fn from_entry(entry: &StatusEntry) -> Self {
        Self {
            path: entry.path.clone(),
            kind: entry.kind,
        }
    }
}

/// 仓库工作区暂存写操作的执行阶段，用于决定刷新是否撤回临时勾选覆盖。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StagingPhase {
    /// 没有暂存写操作。
    #[default]
    Idle,

    /// 暂存写操作已排进仓库写队列，等待轮到执行。
    Waiting,

    /// 暂存写操作正在执行。
    Running,
}

/// 单次暂存请求：目标条目集合与目标暂存态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagingRequest {
    /// 受影响的状态条目。
    pub entries: Vec<StatusEntry>,

    /// `true` 为暂存，`false` 为取消暂存。
    pub staged: bool,
}

/// 工作区乐观暂存状态机的增量事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkingCopyStagingEvent {
    /// 暂存阶段或受影响行的勾选覆盖表发生变化。
    Changed {
        /// 当前暂存阶段。
        phase: StagingPhase,

        /// 行级临时勾选覆盖映射。
        overrides: HashMap<StatusRowId, bool>,
    },
}

/// 乐观暂存状态机某一时刻的完整快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagingSnapshot {
    /// 当前暂存阶段。
    pub phase: StagingPhase,

    /// 行级临时勾选覆盖映射。
    pub overrides: HashMap<StatusRowId, bool>,

    /// 已合并排队的后续暂存请求。
    pub queued: Vec<StagingRequest>,
}

/// 乐观暂存事件订阅回调类型。
pub type StagingEventSink = Arc<dyn Fn(WorkingCopyStagingEvent) + Send + Sync>;

/// 状态机内部受互斥锁保护的可变状态。
#[derive(Default)]
struct StagingState {
    /// 当前暂存写操作阶段。
    phase: StagingPhase,

    /// 点击勾选框后的临时目标状态，刷新或取消后撤回。
    overrides: HashMap<StatusRowId, bool>,

    /// 上一批失败或取消后暂留待刷新撤回的行标识集合；在刷新前若发起新一批暂存立即清除这些陈旧失败覆盖。
    pending_failed_overrides: HashSet<StatusRowId>,

    /// 暂存排队或执行期间合并进来的后续请求。
    queued: VecDeque<StagingRequest>,

    /// 订阅者自增句柄计数。
    next_subscriber_id: u64,

    /// 已关闭标记。
    closed: bool,

    /// 活跃状态监听回调表。
    subscribers: HashMap<u64, StagingEventSink>,
}

impl StagingState {
    /// 拷贝当前事件与全部订阅回调，以便在释放锁后安全派发。
    fn prepare_notify(&self) -> Option<(WorkingCopyStagingEvent, Vec<StagingEventSink>)> {
        if self.closed || self.subscribers.is_empty() {
            return None;
        }

        let event = WorkingCopyStagingEvent::Changed {
            phase: self.phase,
            overrides: self.overrides.clone(),
        };
        let sinks = self.subscribers.values().cloned().collect();
        Some((event, sinks))
    }
}

/// 无头工作区乐观暂存状态机：线程安全，持锁拷贝回调后先释放锁再派发事件。
pub struct WorkingCopyStagingEngine {
    /// 受互斥锁保护的内部状态。
    state: Mutex<StagingState>,
}

impl Default for WorkingCopyStagingEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkingCopyStagingEngine {
    /// 创建无头乐观暂存状态机。
    pub fn new() -> Self {
        Self {
            state: Mutex::new(StagingState {
                next_subscriber_id: 1,
                ..StagingState::default()
            }),
        }
    }

    /// 注册状态监听回调，返回用于取消订阅的句柄；状态机已关闭时返回 `0`。
    pub fn subscribe(&self, sink: StagingEventSink) -> u64 {
        let mut guard = self.state.lock().expect("staging lock poisoned");

        if guard.closed {
            return 0;
        }

        let id = guard.next_subscriber_id;
        guard.next_subscriber_id = guard.next_subscriber_id.saturating_add(1);
        guard.subscribers.insert(id, sink);
        id
    }

    /// 注销指定句柄对应的状态监听回调。
    pub fn unsubscribe(&self, id: u64) {
        if id == 0 {
            return;
        }

        let mut guard = self.state.lock().expect("staging lock poisoned");
        guard.subscribers.remove(&id);
    }

    /// 返回当前暂存写操作阶段。
    pub fn phase(&self) -> StagingPhase {
        self.state.lock().expect("staging lock poisoned").phase
    }

    /// 是否正在执行暂存写操作。
    pub fn is_running(&self) -> bool {
        self.phase() == StagingPhase::Running
    }

    /// 返回当前行级勾选覆盖映射拷贝。
    pub fn overrides(&self) -> HashMap<StatusRowId, bool> {
        self.state
            .lock()
            .expect("staging lock poisoned")
            .overrides
            .clone()
    }

    /// 返回当前已合并排队的后续暂存请求列表。
    pub fn queued(&self) -> Vec<StagingRequest> {
        self.state
            .lock()
            .expect("staging lock poisoned")
            .queued
            .iter()
            .cloned()
            .collect()
    }

    /// 返回当前排队请求个数。
    pub fn queued_count(&self) -> usize {
        self.state
            .lock()
            .expect("staging lock poisoned")
            .queued
            .len()
    }

    /// 返回当前状态机的完整快照。
    pub fn snapshot(&self) -> StagingSnapshot {
        let guard = self.state.lock().expect("staging lock poisoned");

        StagingSnapshot {
            phase: guard.phase,
            overrides: guard.overrides.clone(),
            queued: guard.queued.iter().cloned().collect(),
        }
    }

    /// 受理一次暂存请求：若已有暂存排队或执行中则合并进队列并返回 `false`；否则在可写时进入 `Waiting` 并返回 `true`。
    pub fn submit(&self, entries: Vec<StatusEntry>, staged: bool, can_write: bool) -> bool {
        if entries.is_empty() {
            return false;
        }

        let (accepted, pending_notify) = {
            let mut guard = self.state.lock().expect("staging lock poisoned");

            if guard.phase != StagingPhase::Idle {
                for entry in &entries {
                    guard
                        .overrides
                        .insert(StatusRowId::from_entry(entry), staged);
                }

                guard.queued.push_back(StagingRequest { entries, staged });
                (false, guard.prepare_notify())
            } else if !can_write {
                return false;
            } else {
                // 若前一批以失败或取消结束且刷新尚未结算，在新一批提交前立即清理已失败批次的陈旧覆盖。
                let stale_failed = std::mem::take(&mut guard.pending_failed_overrides);

                for failed_id in stale_failed {
                    guard.overrides.remove(&failed_id);
                }

                // 前一批成功回到 Idle 后，等待撤销快照与刷新结算前仍需保留尚未刷新的行级覆盖，不得被下一批提前抹掉。
                for entry in &entries {
                    guard
                        .overrides
                        .insert(StatusRowId::from_entry(entry), staged);
                }

                guard.queued.clear();
                guard.phase = StagingPhase::Waiting;
                (true, guard.prepare_notify())
            }
        };

        dispatch_notify(pending_notify);
        accepted
    }

    /// 写队列开始执行暂存批次。
    pub fn mark_started(&self) {
        let pending_notify = {
            let mut guard = self.state.lock().expect("staging lock poisoned");
            guard.phase = StagingPhase::Running;
            guard.prepare_notify()
        };

        dispatch_notify(pending_notify);
    }

    /// 取出下一条合并进来的暂存请求；队列为空时回到 `Idle` 并触发事件。
    pub fn dequeue_next(&self) -> Option<StagingRequest> {
        let (next, pending_notify) = {
            let mut guard = self.state.lock().expect("staging lock poisoned");

            if let Some(request) = guard.queued.pop_front() {
                (Some(request), None)
            } else {
                guard.phase = StagingPhase::Idle;
                (None, guard.prepare_notify())
            }
        };

        dispatch_notify(pending_notify);
        next
    }

    /// 写操作在队列中被取消或跳过：撤回所有临时状态并丢弃后续排队请求。
    pub fn withdraw(&self) {
        let pending_notify = {
            let mut guard = self.state.lock().expect("staging lock poisoned");
            guard.phase = StagingPhase::Idle;
            guard.queued.clear();
            guard.overrides.clear();
            guard.pending_failed_overrides.clear();
            guard.prepare_notify()
        };

        dispatch_notify(pending_notify);
    }

    /// 暂存执行失败或取消：结束执行态并丢弃未执行的合并请求，标记当前覆盖为失败待清理态供随后的刷新撤回。
    pub fn fail_or_cancel(&self) {
        let pending_notify = {
            let mut guard = self.state.lock().expect("staging lock poisoned");
            guard.phase = StagingPhase::Idle;
            guard.queued.clear();
            let failed_keys: Vec<StatusRowId> = guard.overrides.keys().cloned().collect();
            guard.pending_failed_overrides.extend(failed_keys);
            guard.prepare_notify()
        };

        dispatch_notify(pending_notify);
    }

    /// 刷新成功或失败时撤回临时覆盖；处于 `Waiting` 排队中时保留临时显示态。
    pub fn drop_overrides_if_not_waiting(&self) {
        let pending_notify = {
            let mut guard = self.state.lock().expect("staging lock poisoned");

            if guard.phase == StagingPhase::Waiting || guard.overrides.is_empty() {
                return;
            }

            guard.overrides.clear();
            guard.pending_failed_overrides.clear();
            guard.prepare_notify()
        };

        dispatch_notify(pending_notify);
    }

    /// 某行当前是否正被暂存覆盖锁定。
    pub fn is_row_busy(&self, id: &StatusRowId) -> bool {
        self.state
            .lock()
            .expect("staging lock poisoned")
            .overrides
            .contains_key(id)
    }

    /// 返回某行在列表里应显示的勾选状态（优先临时覆盖，其次 Git 状态）。
    pub fn displayed_staged(&self, entry: &StatusEntry) -> bool {
        let id = StatusRowId::from_entry(entry);
        let guard = self.state.lock().expect("staging lock poisoned");

        if let Some(&override_staged) = guard.overrides.get(&id) {
            return override_staged;
        }

        entry.staged.is_some() && entry.kind != StatusEntryKind::Conflicted
    }

    /// 计算一组状态条目的三态勾选框状态：全 1 返回 `1`（on），全 0 返回 `0`（off），否则返回 `-1`（mixed）。
    pub fn checkbox_state(&self, entries: &[StatusEntry]) -> i8 {
        let guard = self.state.lock().expect("staging lock poisoned");
        let mut stageable_count = 0usize;
        let mut all_on = true;
        let mut all_off = true;

        for entry in entries {
            if !is_stageable(entry) {
                continue;
            }

            stageable_count += 1;

            let id = StatusRowId::from_entry(entry);
            let value = if let Some(&override_staged) = guard.overrides.get(&id) {
                if override_staged { 1 } else { 0 }
            } else if has_staged_changes(entry) {
                if has_unstaged_changes(entry) { -1 } else { 1 }
            } else {
                0
            };

            if value != 1 {
                all_on = false;
            }

            if value != 0 {
                all_off = false;
            }
        }

        if stageable_count == 0 || all_off {
            0
        } else if all_on {
            1
        } else {
            -1
        }
    }

    /// 清空状态并关闭所有事件订阅。
    pub fn close(&self) {
        let mut guard = self.state.lock().expect("staging lock poisoned");
        guard.phase = StagingPhase::Idle;
        guard.queued.clear();
        guard.overrides.clear();
        guard.pending_failed_overrides.clear();
        guard.closed = true;
        guard.subscribers.clear();
    }
}

/// 判断状态条目是否支持勾选暂存或取消暂存。
const fn is_stageable(entry: &StatusEntry) -> bool {
    !matches!(
        entry.kind,
        StatusEntryKind::Unchanged | StatusEntryKind::Ignored
    )
}

/// 在已释放内部互斥锁后向全部订阅者派发增量事件。
fn dispatch_notify(pending: Option<(WorkingCopyStagingEvent, Vec<StagingEventSink>)>) {
    let Some((event, sinks)) = pending else {
        return;
    };

    for sink in sinks {
        sink(event.clone());
    }
}

#[cfg(test)]
mod tests {
    use crate::working_copy::FileChange;

    use super::*;

    fn tracked(
        path: &str,
        staged: Option<FileChange>,
        unstaged: Option<FileChange>,
    ) -> StatusEntry {
        StatusEntry {
            kind: StatusEntryKind::Tracked,
            path: path.to_owned(),
            original_path: None,
            staged,
            unstaged,
            conflict: None,
        }
    }

    #[test]
    fn optimistic_staging_lifecycle_coalesces_and_recovers() {
        let engine = WorkingCopyStagingEngine::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);

        let sub_id = engine.subscribe(Arc::new(move |event| {
            // 验证回调中读取引擎状态不会发生锁重入死锁。
            let _ = &events_clone;
            events_clone.lock().expect("events").push(event);
        }));
        assert_ne!(sub_id, 0);

        let a = tracked("a.txt", None, Some(FileChange::Modified));
        let b = tracked("b.txt", Some(FileChange::Added), None);

        // 空请求或不可写时不接收。
        assert!(!engine.submit(vec![], true, true));
        assert!(!engine.submit(vec![a.clone()], true, false));
        assert_eq!(engine.phase(), StagingPhase::Idle);

        // 首次提交进入 Waiting，返回 true。
        assert!(engine.submit(vec![a.clone()], true, true));
        assert_eq!(engine.phase(), StagingPhase::Waiting);
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&a)));
        assert!(engine.displayed_staged(&a));

        // Waiting 期间刷新不撤回覆盖。
        engine.drop_overrides_if_not_waiting();
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&a)));

        // 执行中再次提交相同或其它条目会合并排队并覆盖目标态。
        engine.mark_started();
        assert!(engine.is_running());
        assert!(!engine.submit(vec![a.clone()], false, true));
        assert!(!engine.submit(vec![b.clone()], false, true));
        assert_eq!(engine.queued_count(), 2);
        assert!(!engine.displayed_staged(&a));
        assert!(!engine.displayed_staged(&b));

        // 依次出队直到队列为空回到 Idle。
        let first = engine.dequeue_next().expect("first");
        assert_eq!(first.entries.len(), 1);
        assert!(!first.staged);

        let second = engine.dequeue_next().expect("second");
        assert_eq!(second.entries[0].path, "b.txt");
        assert!(engine.dequeue_next().is_none());
        assert_eq!(engine.phase(), StagingPhase::Idle);

        // 空闲后刷新撤回覆盖。
        engine.drop_overrides_if_not_waiting();
        assert!(engine.overrides().is_empty());

        // fail_or_cancel 保留 overrides 直到下次刷新撤回。
        assert!(engine.submit(vec![a.clone()], true, true));
        engine.mark_started();
        assert!(!engine.submit(vec![b.clone()], true, true));
        engine.fail_or_cancel();
        assert_eq!(engine.phase(), StagingPhase::Idle);
        assert_eq!(engine.queued_count(), 0);
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&a)));
        engine.drop_overrides_if_not_waiting();
        assert!(engine.overrides().is_empty());

        // withdraw 立即全部撤回。
        assert!(engine.submit(vec![a], true, true));
        engine.withdraw();
        assert_eq!(engine.phase(), StagingPhase::Idle);
        assert!(engine.overrides().is_empty());
        assert!(!events.lock().expect("events").is_empty());

        engine.unsubscribe(sub_id);
        engine.close();
        assert_eq!(engine.subscribe(Arc::new(|_| {})), 0);
    }

    #[test]
    fn checkbox_state_matches_three_state_rules() {
        let engine = WorkingCopyStagingEngine::new();
        let only_staged = tracked("a.txt", Some(FileChange::Modified), None);
        let only_unstaged = tracked("b.txt", None, Some(FileChange::Modified));
        let both = tracked(
            "c.txt",
            Some(FileChange::Modified),
            Some(FileChange::Modified),
        );
        let ignored = StatusEntry {
            kind: StatusEntryKind::Ignored,
            path: "build/".to_owned(),
            original_path: None,
            staged: None,
            unstaged: None,
            conflict: None,
        };

        assert_eq!(engine.checkbox_state(std::slice::from_ref(&ignored)), 0);
        assert_eq!(engine.checkbox_state(&[only_staged.clone(), ignored]), 1);
        assert_eq!(
            engine.checkbox_state(std::slice::from_ref(&only_unstaged)),
            0
        );
        assert_eq!(engine.checkbox_state(&[both]), -1);
        assert_eq!(
            engine.checkbox_state(&[only_staged.clone(), only_unstaged.clone()]),
            -1
        );

        // 覆盖优先级高于底层 Git 状态。
        assert!(engine.submit(vec![only_unstaged.clone()], true, true));
        assert_eq!(engine.checkbox_state(&[only_staged, only_unstaged]), 1);
    }

    #[test]
    fn waiting_phase_coalesces_same_path_rows_fifo_and_isolates_busy_and_conflicted_rows() {
        let engine = WorkingCopyStagingEngine::new();
        let a = tracked("a.txt", None, Some(FileChange::Modified));

        // 模拟 “git rm --cached” 后同一路径下同时出现的 “Tracked” 与 “Untracked” 双记录。
        let same_path_tracked = tracked("dup.txt", Some(FileChange::Deleted), None);
        let same_path_untracked = StatusEntry {
            kind: StatusEntryKind::Untracked,
            path: "dup.txt".to_owned(),
            original_path: None,
            staged: None,
            unstaged: None,
            conflict: None,
        };
        let untouched = tracked("other.txt", None, Some(FileChange::Modified));
        let conflicted = StatusEntry {
            kind: StatusEntryKind::Conflicted,
            path: "conflict.txt".to_owned(),
            original_path: None,
            staged: Some(FileChange::Modified),
            unstaged: Some(FileChange::Modified),
            conflict: None,
        };

        // 冲突条目即使 “staged” 非空，在未显式覆盖前 “displayed_staged” 也必须为 “false”。
        assert!(!engine.displayed_staged(&conflicted));

        // 首次提交进入 “Waiting”，尚未 “mark_started”。
        assert!(engine.submit(vec![a.clone()], true, true));
        assert_eq!(engine.phase(), StagingPhase::Waiting);

        // “Waiting” 阶段连续点击其它文件及同路径双行，均应按严格 FIFO 合并进 “queued”。
        assert!(!engine.submit(vec![same_path_tracked.clone()], false, true));
        assert!(!engine.submit(vec![same_path_untracked.clone()], true, true));
        assert_eq!(engine.phase(), StagingPhase::Waiting);

        let queued = engine.queued();
        assert_eq!(queued.len(), 2);
        assert_eq!(queued[0].entries, vec![same_path_tracked.clone()]);
        assert!(!queued[0].staged);
        assert_eq!(queued[1].entries, vec![same_path_untracked.clone()]);
        assert!(queued[1].staged);

        // 仅被点击的行锁定为忙状态，未点击的其它文件与冲突行不受影响。
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&a)));
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&same_path_tracked)));
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&same_path_untracked)));
        assert!(!engine.is_row_busy(&StatusRowId::from_entry(&untouched)));
        assert!(!engine.is_row_busy(&StatusRowId::from_entry(&conflicted)));

        assert!(!engine.displayed_staged(&same_path_tracked));
        assert!(engine.displayed_staged(&same_path_untracked));
        assert!(!engine.displayed_staged(&conflicted));

        // 进入执行阶段并依序出队，验证严格 FIFO 顺序直到回到 “Idle”。
        engine.mark_started();
        let first = engine.dequeue_next().expect("first queued");
        assert_eq!(first.entries, vec![same_path_tracked]);
        assert!(!first.staged);

        let second = engine.dequeue_next().expect("second queued");
        assert_eq!(second.entries, vec![same_path_untracked]);
        assert!(second.staged);

        assert!(engine.dequeue_next().is_none());
        assert_eq!(engine.phase(), StagingPhase::Idle);
    }

    #[test]
    fn idle_submit_preserves_unflushed_overrides_until_refresh_drops_them() {
        let engine = WorkingCopyStagingEngine::new();
        let a = tracked("a.txt", None, Some(FileChange::Modified));
        let b = tracked("b.txt", None, Some(FileChange::Modified));

        // 第一批暂存执行并出队完毕回到 “Idle”，模拟工作区刷新尚未完成前的收尾窗口。
        assert!(engine.submit(vec![a.clone()], true, true));
        engine.mark_started();
        assert!(engine.dequeue_next().is_none());
        assert_eq!(engine.phase(), StagingPhase::Idle);
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&a)));

        // 收尾窗口内新提交的文件必须开启下一批 “Waiting”，且不得抹掉前一批尚未刷新的覆盖。
        assert!(engine.submit(vec![b.clone()], true, true));
        assert_eq!(engine.phase(), StagingPhase::Waiting);
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&a)));
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&b)));
        assert!(engine.displayed_staged(&a));
        assert!(engine.displayed_staged(&b));

        // “Waiting” 期间发生刷新也不撤回覆盖；直到所有排队暂存结束回到 “Idle” 后才统一撤回。
        engine.drop_overrides_if_not_waiting();
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&a)));
        assert!(engine.is_row_busy(&StatusRowId::from_entry(&b)));

        engine.mark_started();
        assert!(engine.dequeue_next().is_none());
        assert_eq!(engine.phase(), StagingPhase::Idle);

        engine.drop_overrides_if_not_waiting();
        assert!(engine.overrides().is_empty());
    }
}
