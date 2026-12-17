import SpookyCoreBindings

// MARK: - CommitGraphRow

/// 一行提交图的几何模型，与 Git 颜色和界面框架无关。
public struct CommitGraphRow: Sendable, Equatable {
    /// 提交圆点所在列。
    public let column: Int

    /// 本行的所有线段。
    public let segments: [CommitGraphSegment]

    /// 包括圆点和跨行端点的总列数。
    public var columnCount: Int {
        1 + segments.reduce(column) { max($0, $1.start, $1.end) }
    }
}

// MARK: - CommitGraphSegment

/// 相邻行依靠列索引连接，首尾线段在当前提交圆点处起止。
public struct CommitGraphSegment: Sendable, Equatable {
    /// 同一父链持续使用的颜色标识，从 1 开始。
    public let line: Int

    /// 上沿列；起始段为圆点列。
    public let start: Int

    /// 下沿列；终止段为圆点列。
    public let end: Int

    /// 是否从当前提交圆点出发。
    public let startsAtCommit: Bool

    /// 是否在当前提交圆点终止。
    public let endsAtCommit: Bool
}

// MARK: - CommitGraph

/// 按拓扑序增量分配父链，分页时保留活动线即可连续绘制。
public struct CommitGraph: Sendable {
    /// 持有底层 Rust 提交图状态机；结构体拷贝写入时按引用计数复制以保持值语义。
    private var core = FfiCommitGraph()

    /// 新的历史快照从空图开始。
    public init() { }

    /// 第一父延续主线，其余父分叉；重复等待同一提交的线在该行汇合。
    ///
    /// - Parameter firstParentOnly: 历史只沿第一父读取时为 true，其余父提交不会出现，不为它们分叉。
    public mutating func append(_ commit: HistoryCommit, firstParentOnly: Bool = false) -> CommitGraphRow {
        // 写时复制：多个视图或快照共享同一图状态时，修改前先复制底层状态机。
        if !isKnownUniquelyReferenced(&core) {
            core = core.duplicate()
        }

        let row = core.append(
            // swiftformat:disable:next acronyms
            commitId: commit.id,
            parents: commit.parents,
            firstParentOnly: firstParentOnly
        )

        return CommitGraphRow(
            column: Int(row.column),
            segments: row.segments.map {
                CommitGraphSegment(
                    line: Int($0.line),
                    start: Int($0.start),
                    end: Int($0.end),
                    startsAtCommit: $0.startsAtCommit,
                    endsAtCommit: $0.endsAtCommit
                )
            }
        )
    }
}
