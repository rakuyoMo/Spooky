import Foundation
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

    /// 构造提交图行几何模型。
    package init(column: Int, segments: [CommitGraphSegment]) {
        self.column = column
        self.segments = segments
    }

    /// 从 Rust 核心编码的紧凑小端序平面字节缓冲单遍解码提交图行列表。
    ///
    /// 每行头为 `column: UInt32` + `segmentCount: UInt32`（8 字节）；
    /// 每条线段为 `line: UInt32` + `start: UInt32` + `end: UInt32` + `flags: UInt32`（16 字节）。
    package static func decodePacked(_ data: Data, count: Int) -> [Self] {
        guard !data.isEmpty, count > 0 else {
            return []
        }

        return data.withUnsafeBytes { buffer in
            guard let base = buffer.baseAddress else {
                return []
            }

            var rows: [Self] = []
            rows.reserveCapacity(count)

            var cursor = 0

            while
                rows.count < count, let row = decodePackedRow(
                    from: base,
                    cursor: &cursor,
                    totalBytes: buffer.count
                )
            {
                rows.append(row)
            }

            return rows
        }
    }

    /// 从紧凑字节缓冲区解码单行提交图记录并推进游标。
    private static func decodePackedRow(
        from base: UnsafeRawPointer,
        cursor: inout Int,
        totalBytes: Int
    ) -> Self? {
        guard cursor + 8 <= totalBytes else {
            return nil
        }

        let column = Int(
            UInt32(littleEndian: base.loadUnaligned(fromByteOffset: cursor, as: UInt32.self))
        )
        let segmentCount = Int(
            UInt32(littleEndian: base.loadUnaligned(fromByteOffset: cursor + 4, as: UInt32.self))
        )
        cursor += 8

        guard segmentCount >= 0, cursor + segmentCount * 16 <= totalBytes else {
            return nil
        }

        var segments: [CommitGraphSegment] = []
        segments.reserveCapacity(segmentCount)

        for _ in 0 ..< segmentCount {
            let line = Int(
                UInt32(littleEndian: base.loadUnaligned(fromByteOffset: cursor, as: UInt32.self))
            )
            let start = Int(
                UInt32(littleEndian: base.loadUnaligned(fromByteOffset: cursor + 4, as: UInt32.self))
            )
            let end = Int(
                UInt32(littleEndian: base.loadUnaligned(fromByteOffset: cursor + 8, as: UInt32.self))
            )
            let flags = UInt32(
                littleEndian: base.loadUnaligned(fromByteOffset: cursor + 12, as: UInt32.self)
            )
            cursor += 16

            segments.append(
                CommitGraphSegment(
                    line: line,
                    start: start,
                    end: end,
                    startsAtCommit: (flags & 1) != 0,
                    endsAtCommit: (flags & 2) != 0
                )
            )
        }

        return Self(column: column, segments: segments)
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

    /// 构造提交图线段。
    package init(
        line: Int,
        start: Int,
        end: Int,
        startsAtCommit: Bool,
        endsAtCommit: Bool
    ) {
        self.line = line
        self.start = start
        self.end = end
        self.startsAtCommit = startsAtCommit
        self.endsAtCommit = endsAtCommit
    }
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
