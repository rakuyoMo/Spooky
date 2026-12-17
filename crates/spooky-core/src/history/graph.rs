//! 提交图几何模型：按拓扑序增量分配父链列号与线段，支持分页续接。

use std::collections::HashMap;

/// 一行提交图的几何模型，与 Git 颜色和界面框架无关。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitGraphRow {
    /// 提交圆点所在列。
    pub column: usize,

    /// 本行的所有线段。
    pub segments: Vec<CommitGraphSegment>,
}

impl CommitGraphRow {
    /// 包括圆点和跨行端点的总列数。
    pub fn column_count(&self) -> usize {
        let max_col = self
            .segments
            .iter()
            .fold(self.column, |acc, seg| acc.max(seg.start).max(seg.end));

        1 + max_col
    }
}

/// 相邻行依靠列索引连接，首尾线段在当前提交圆点处起止。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitGraphSegment {
    /// 同一父链持续使用的颜色标识，从 1 开始。
    pub line: usize,

    /// 上沿列；起始段为圆点列。
    pub start: usize,

    /// 下沿列；终止段为圆点列。
    pub end: usize,

    /// 是否从当前提交圆点出发。
    pub starts_at_commit: bool,

    /// 是否在当前提交圆点终止。
    pub ends_at_commit: bool,
}

/// 按拓扑序增量分配父链，分页时保留活动线即可连续绘制。
#[derive(Debug, Clone)]
pub struct CommitGraph {
    /// 顺序即当前列位置。
    lanes: Vec<Lane>,

    /// 每条新线取得新的身份，避免合并后颜色跳变。
    next_id: usize,
}

/// 等待父提交到来的活动线段。
#[derive(Debug, Clone)]
struct Lane {
    /// 生命周期内保持不变的颜色标识。
    id: usize,

    /// 下一次汇合的目标提交哈希。
    target: String,
}

impl Default for CommitGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl CommitGraph {
    /// 新的历史快照从空图开始。
    pub fn new() -> Self {
        Self {
            lanes: Vec::new(),
            next_id: 1,
        }
    }

    /// 第一父延续主线，其余父分叉；重复等待同一提交的线在该行汇合。
    ///
    /// `first_parent_only` 为 `true` 时只沿第一父推进，不为其余父分叉。
    pub fn append(
        &mut self,
        commit_id: &str,
        parents: &[String],
        first_parent_only: bool,
    ) -> CommitGraphRow {
        let effective_parents = if first_parent_only && parents.len() > 1 {
            &parents[..1]
        } else {
            parents
        };

        let before = self.lanes.clone();

        let primary_id = before
            .iter()
            .find(|lane| lane.target == commit_id)
            .map(|lane| lane.id);

        let column = before
            .iter()
            .position(|lane| lane.target == commit_id)
            .unwrap_or(before.len());

        // 已有主线保留身份，汇合进来的其它线从活动表移除。
        self.lanes
            .retain(|lane| lane.target != commit_id || Some(lane.id) == primary_id);

        let mut starting: Vec<usize> = Vec::new();

        if effective_parents.is_empty() {
            self.lanes.retain(|lane| Some(lane.id) != primary_id);
        } else {
            for (index, parent) in effective_parents.iter().enumerate() {
                if index == 0
                    && let Some(pid) = primary_id
                    && let Some(lane) = self.lanes.iter_mut().find(|lane| lane.id == pid)
                {
                    lane.target = parent.clone();
                } else if primary_id.is_some()
                    && let Some(existing) = self.lanes.iter().find(|lane| lane.target == *parent)
                {
                    starting.push(existing.id);
                } else {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.lanes.push(Lane {
                        id,
                        target: parent.clone(),
                    });
                    starting.push(id);
                }
            }
        }

        // 快照记录上沿，更新后的表记录下沿，移除列后右侧线自然左移。
        let positions: HashMap<usize, usize> = self
            .lanes
            .iter()
            .enumerate()
            .map(|(index, lane)| (lane.id, index))
            .collect();

        let mut segments: Vec<CommitGraphSegment> = before
            .iter()
            .enumerate()
            .map(|(index, lane)| {
                let end_pos = positions.get(&lane.id).copied();

                CommitGraphSegment {
                    line: lane.id,
                    start: index,
                    end: end_pos.unwrap_or(column),
                    starts_at_commit: false,
                    ends_at_commit: end_pos.is_none(),
                }
            })
            .collect();

        for id in starting {
            if let Some(&end_pos) = positions.get(&id) {
                segments.push(CommitGraphSegment {
                    line: id,
                    start: column,
                    end: end_pos,
                    starts_at_commit: true,
                    ends_at_commit: false,
                });
            }
        }

        CommitGraphRow { column, segments }
    }
}
