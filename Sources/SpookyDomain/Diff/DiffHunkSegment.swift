import Foundation

// MARK: - DiffHunkSegment

/// 两栏视图里块内的一段显示行：一段连续的未改动行，或被上下文行隔开的一组连续增删。
///
/// 两栏各自按段的顺序连续排出本侧的显示行；段也是两栏同步滚动时对应关系的单位，见 `DiffScrollMap`。
public struct DiffHunkSegment: Sendable, Equatable {
    /// 段的种类，改动组按它选配色。
    public enum Kind: Sendable {
        /// 未改动的上下文行，两侧是同一批显示行。
        case unchanged

        /// 只有删除行的改动组。
        case deletion

        /// 只有新增行的改动组。
        case addition

        /// 两侧都有行的改动组。
        case modification
    }

    /// 两栏里的一栏。
    public enum Side: Sendable {
        /// 左栏，旧版一侧。
        case old

        /// 右栏，新版一侧。
        case new

        /// 只出现在这一栏的行的补丁前缀：旧版一侧是减号，新版一侧是加号。
        public var prefix: UInt8 { self == .old ? 45 : 43 }
    }

    /// 段的种类。
    public let kind: Kind

    /// 旧版一侧的显示行在 `DiffDisplayLine.rows(in:)` 里的范围：未改动的行，或删除行连同它的无换行提示；纯新增时为空。
    public let old: Range<Int>

    /// 新版一侧的显示行范围：未改动的行，或新增行连同它的无换行提示；纯删除时为空。
    public let new: Range<Int>

    /// 把一个普通补丁块的显示行分成未改动的段与改动组。
    ///
    /// 被上下文行隔开的每段连续增删是一组，分组与 `InlineDiff` 相同；无换行提示随所属的行。
    /// 普通补丁的一组里删除行都在新增行之前，两侧各是连续的一段，旧版一侧紧接着新版一侧。
    ///
    /// - Parameter rows: 一个普通补丁块的 `DiffDisplayLine.rows(in:)`。
    /// - Returns: 按显示顺序首尾相接的各段；未改动的段两侧范围相同。
    public static func segments(in rows: [DiffDisplayLine]) -> [Self] {
        // 每个显示行所属的行的前缀：提示行没有前缀，归到它前面那一行
        var owner: UInt8 = 32
        var owners: [UInt8] = []

        for row in rows {
            owner = row.prefix ?? owner
            owners.append(owner)
        }

        var result: [Self] = []
        var start = 0

        while start < owners.count {
            // 一段延续到上下文行与增删行交替的地方
            let unchanged = owners[start] == 32
            let end = owners[start...].firstIndex { ($0 == 32) != unchanged } ?? owners.count

            if unchanged {
                result.append(Self(kind: .unchanged, old: start ..< end, new: start ..< end))
            } else {
                // 改动组以第一个新增行为界：前面是旧版一侧，后面是新版一侧
                let split = owners[start ..< end].firstIndex(of: 43) ?? end

                let kind: Kind =
                    if split == start {
                        .addition
                    } else if split == end {
                        .deletion
                    } else {
                        .modification
                    }

                result.append(Self(kind: kind, old: start ..< split, new: split ..< end))
            }

            start = end
        }

        return result
    }
}
