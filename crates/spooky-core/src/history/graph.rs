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
        let slices: Vec<&str> = parents.iter().map(String::as_str).collect();
        self.append_slices(commit_id, &slices, first_parent_only)
    }

    /// 零额外克隆快路径：直接消费父提交切片数组，避免在活动线较少时每条提交新建 `HashMap`。
    pub fn append_slices(
        &mut self,
        commit_id: &str,
        parents: &[&str],
        first_parent_only: bool,
    ) -> CommitGraphRow {
        let effective_parents = if first_parent_only && parents.len() > 1 {
            &parents[..1]
        } else {
            parents
        };

        // 仅记录各通道原来的颜色标识及首个匹配位置，避免逐条克隆 `Lane.target` 字符串。
        let before_ids: Vec<usize> = self.lanes.iter().map(|lane| lane.id).collect();
        let matching_pos = self.lanes.iter().position(|lane| lane.target == commit_id);
        let primary_id = matching_pos.map(|pos| self.lanes[pos].id);
        let column = matching_pos.unwrap_or(before_ids.len());

        // 已有主线保留身份，汇合进来的其它线从活动表移除。
        self.lanes
            .retain(|lane| lane.target != commit_id || Some(lane.id) == primary_id);

        let mut starting: Vec<usize> = Vec::new();

        if effective_parents.is_empty() {
            self.lanes.retain(|lane| Some(lane.id) != primary_id);
        } else {
            for (index, &parent) in effective_parents.iter().enumerate() {
                if index == 0
                    && let Some(pid) = primary_id
                    && let Some(lane) = self.lanes.iter_mut().find(|lane| lane.id == pid)
                {
                    lane.target.clear();
                    lane.target.push_str(parent);
                } else if primary_id.is_some()
                    && let Some(existing) = self.lanes.iter().find(|lane| lane.target == parent)
                {
                    starting.push(existing.id);
                } else {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.lanes.push(Lane {
                        id,
                        target: parent.to_owned(),
                    });
                    starting.push(id);
                }
            }
        }

        // 通道较少时直接线性查找下沿位置，超过阈值再建表以避免逐行分配 `HashMap`。
        let large_positions: Option<HashMap<usize, usize>> = if self.lanes.len() > 32 {
            Some(
                self.lanes
                    .iter()
                    .enumerate()
                    .map(|(index, lane)| (lane.id, index))
                    .collect(),
            )
        } else {
            None
        };

        let find_end_pos = |id: usize| -> Option<usize> {
            if let Some(map) = &large_positions {
                map.get(&id).copied()
            } else {
                self.lanes.iter().position(|lane| lane.id == id)
            }
        };

        let mut segments: Vec<CommitGraphSegment> =
            Vec::with_capacity(before_ids.len() + starting.len());

        for (index, id) in before_ids.into_iter().enumerate() {
            let end_pos = find_end_pos(id);

            segments.push(CommitGraphSegment {
                line: id,
                start: index,
                end: end_pos.unwrap_or(column),
                starts_at_commit: false,
                ends_at_commit: end_pos.is_none(),
            });
        }

        for id in starting {
            if let Some(end_pos) = find_end_pos(id) {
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

/// 将提交图行列表编码为小端序平面字节缓冲，避免跨 FFI 逐行传递大量结构化对象。
///
/// 每行头为 `column: u32` + `segment_count: u32`（8 字节）；
/// 每条线段为 `line: u32` + `start: u32` + `end: u32` + `flags: u32`（16 字节，bit 0 = `starts_at_commit`，bit 1 = `ends_at_commit`）。
pub fn encode_graph_rows_packed(rows: &[CommitGraphRow]) -> Vec<u8> {
    let total_segments: usize = rows.iter().map(|row| row.segments.len()).sum();
    let mut out = Vec::with_capacity(rows.len() * 8 + total_segments * 16);

    for row in rows {
        out.extend_from_slice(&(row.column as u32).to_le_bytes());
        out.extend_from_slice(&(row.segments.len() as u32).to_le_bytes());

        for seg in &row.segments {
            let flags = u32::from(seg.starts_at_commit) | (u32::from(seg.ends_at_commit) << 1);
            out.extend_from_slice(&(seg.line as u32).to_le_bytes());
            out.extend_from_slice(&(seg.start as u32).to_le_bytes());
            out.extend_from_slice(&(seg.end as u32).to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
        }
    }

    out
}
