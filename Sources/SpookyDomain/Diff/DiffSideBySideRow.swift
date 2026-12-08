import Foundation

// MARK: - DiffSideBySideRow

/// 两栏视图里块内的一排：左格属于旧版一侧，右格属于新版一侧；一侧没有对应的行时，那一格是空白格。
public struct DiffSideBySideRow: Sendable, Equatable {
    /// 一格里的显示行，以及它在单栏显示行里的位置。
    public struct Cell: Sendable, Equatable {
        /// 行号只留本侧一列的显示行。
        public let line: DiffDisplayLine

        /// 在 `DiffDisplayLine.rows(in:)` 里的位置，行选择的范围按它定位。
        public let position: Int
    }

    /// 两栏里的一侧。
    public enum Side: Sendable {
        /// 左栏，旧版一侧。
        case old

        /// 右栏，新版一侧。
        case new

        /// 只出现在这一侧的行的补丁前缀：旧版一侧是减号，新版一侧是加号。
        public var prefix: UInt8 { self == .old ? 45 : 43 }
    }

    /// 旧版一侧：上下文行、删除行或它们的无换行提示；空白格为 nil。
    public let old: Cell?

    /// 新版一侧：上下文行、新增行或它们的无换行提示；空白格为 nil。
    public let new: Cell?

    /// 把一个普通补丁的块排成两栏的各排。
    ///
    /// 按 `DiffHunkSegment` 分段：未改动的行在两侧各出现一次；改动组里第 i 个删除行与第 i 个新增行同排，
    /// 多出来的行对着空白格。无换行提示排在所属行的下一排，留在所属行的那一侧。
    ///
    /// - Parameter hunk: 已解析的块。
    /// - Returns: 按显示顺序排列的各排。
    public static func rows(in hunk: DiffHunk) -> [Self] {
        let display = DiffDisplayLine.rows(in: hunk)

        // 每段两侧的行配成排，每格只留本侧的一列行号：旧版一侧取第一列，新版一侧取最后一列
        return DiffHunkSegment.segments(in: display).flatMap { segment in
            paired(
                segment.old.map { Cell(line: display[$0].keeping(display[$0].numbers.first), position: $0) },
                segment.new.map { Cell(line: display[$0].keeping(display[$0].numbers.last), position: $0) }
            )
        }
    }

    /// 一段两侧的格按顺序配成排，较短的一侧用空白格补齐。
    private static func paired(_ old: [Cell], _ new: [Cell]) -> [Self] {
        (0 ..< max(old.count, new.count)).map {
            Self(
                old: $0 < old.count ? old[$0] : nil,
                new: $0 < new.count ? new[$0] : nil
            )
        }
    }

    /// 取一侧的格。
    public subscript(side: Side) -> Cell? { side == .old ? old : new }
}

// MARK: - DiffDisplayLine + Column

extension DiffDisplayLine {
    /// 只留一列行号的同一显示行。
    fileprivate func keeping(_ number: String?) -> Self {
        Self(lineID: lineID, source: source, numbers: [number ?? ""], prefix: prefix)
    }
}
