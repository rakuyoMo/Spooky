import Foundation

// MARK: - DiffScrollMap

/// 两栏 Diff 一块里的同步滚动：外层只有一条滚动条，两栏的位置都由块里同一个虚拟坐标换算出来。
///
/// 块是外层滚动区里两栏并排的一块，按显示顺序分成若干段，每段在两栏里各有高度：
/// 未改动的段与折叠行两栏等高，改动组两栏可以不等，纯新增、纯删除时一栏为 0。
/// 虚拟坐标里每段的高度取两栏较高者，各段之和是块在外层滚动区里的高度。
/// 段内两栏从段首起与虚拟坐标 1:1 走，较矮的一栏走完这一段就停在段尾，等较高的一栏走完。
///
/// 坐标都从块顶或栏顶起算、向下增大，单位与传入的高度相同。
public struct DiffScrollMap: Sendable, Equatable {
    /// 整块的虚拟高度，即块在外层滚动区里的高度。
    public var height: Double { starts[starts.count - 1] }

    /// 各段在虚拟坐标里的起点，末项是整块的虚拟高度。
    private let starts: [Double]

    /// 各段在旧版一栏里的起点，末项是这一栏的高度。
    private let oldStarts: [Double]

    /// 各段在新版一栏里的起点，末项是这一栏的高度。
    private let newStarts: [Double]

    /// 按各段在两栏里的高度建立映射。
    ///
    /// - Parameter heights: 按显示顺序排列的各段在旧版、新版两栏里各自的高度，由排版结果量出。
    public init(heights: [(old: Double, new: Double)]) {
        var starts = [0.0]
        var oldStarts = [0.0]
        var newStarts = [0.0]

        // 虚拟坐标里一段取两栏较高者，两栏各按本栏的高度累加
        for (old, new) in heights {
            starts.append(starts[starts.count - 1] + max(old, new))
            oldStarts.append(oldStarts[oldStarts.count - 1] + old)
            newStarts.append(newStarts[newStarts.count - 1] + new)
        }

        self.starts = starts
        self.oldStarts = oldStarts
        self.newStarts = newStarts
    }

    /// 虚拟坐标对应的两栏位置。
    ///
    /// - Parameter virtual: 块里的虚拟坐标；块顶以上按块顶算，块底以下按块底算。
    /// - Returns: 两栏各自从栏顶起的位置。
    public func positions(at virtual: Double) -> (old: Double, new: Double) {
        let point = min(max(virtual, 0), height)
        let index = Self.segment(containing: point, in: starts)

        // 块底对着两栏的末尾
        guard index < starts.count - 1 else {
            return (old: oldStarts[index], new: newStarts[index])
        }

        // 段内两栏从段首起 1:1 走，走完本栏在这一段的高度就停住
        let offset = point - starts[index]

        return (
            old: oldStarts[index] + min(offset, oldStarts[index + 1] - oldStarts[index]),
            new: newStarts[index] + min(offset, newStarts[index + 1] - newStarts[index])
        )
    }

    /// 一栏里的位置对应的虚拟坐标，例如让这一栏的某一行滚进视口时用。
    ///
    /// 这一栏停在改动组末尾等另一栏时，同一个位置对着一段虚拟坐标；这时取这一栏重新往下走的地方，
    /// 从这个位置开始的那一行在那里与另一栏的对应行对齐。
    ///
    /// - Parameters:
    ///   - position: 从栏顶起的位置；栏顶以上按栏顶算，栏底以下对着块底。
    ///   - side: 位置所在的一栏。
    /// - Returns: 块里的虚拟坐标。
    public func virtual(at position: Double, in side: DiffSideBySideRow.Side) -> Double {
        let column = side == .old ? oldStarts : newStarts
        let point = max(position, 0)

        // 本栏高度为 0 的段在查找时越过，找到的是这一栏往下走的那一段
        let index = Self.segment(containing: point, in: column)

        // 栏底对着块底
        guard index < column.count - 1 else { return height }

        // 这一段里本栏从段首起与虚拟坐标 1:1 走
        return starts[index] + point - column[index]
    }

    /// 锚线落在块里的虚拟坐标，以及两栏内容为了在锚线上对齐，各自在块内下移的距离。
    ///
    /// 锚线平时在视口顶部往下三分之一处。块顶在视口顶时锚线在块顶，块底在视口底时锚线在块底，
    /// 两栏因此一起从首行开始、到末行结束。
    ///
    /// 块顶滚过视口顶后，锚线随滚动从视口顶移到三分之一处；块底接近视口底时，锚线随滚动从三分之一处移到视口底。
    /// 锚线在视口里移动得与滚动一样快，块里能滚动的距离不到一个视口高时加快，恰好在这段距离里走完整个视口。
    ///
    /// 块不比视口高时两栏都从块顶开始，不平移。
    ///
    /// - Parameters:
    ///   - scrolled: 已经滚进块里的距离，即视口顶减块顶；块顶在视口顶以下时为负，整块滚过视口顶后超过块高。
    ///   - viewport: 视口的高度。
    /// - Returns: 锚线的虚拟坐标，以及两栏内容各自下移的距离，在 0 到块高减这一栏高之间。
    public func anchor(scrolled: Double, viewport: Double) -> (virtual: Double, old: Double, new: Double) {
        // 块不比视口高：两栏都从块顶开始
        guard height > viewport else { return (virtual: 0, old: 0, new: 0) }

        #warning("TODO: 核实锚线靠近块顶、块底时移动的快慢；目前与滚动等速，块里能滚动的距离不到一个视口高时加快到恰好走完视口")

        // 视口在块里能滚动的距离，以及锚线在视口里随滚动移动的快慢
        let range = height - viewport
        let rate = max(1, viewport / range)

        // 块顶滚过视口顶后，锚线随滚动从视口顶往下移，到三分之一处为止
        let fromTop = min(rate * scrolled, viewport / 3)

        // 块底接近视口底时，锚线随滚动移向视口底，块底在视口底时到达
        let toBottom = viewport - rate * (range - scrolled)

        // 锚线离视口顶的距离取两者中靠下的一个
        let line = max(fromTop, toBottom)

        // 块顶滚到视口顶之前锚线停在块顶，块底滚到视口底之后停在块底
        let virtual = min(max(scrolled + line, 0), height)
        let anchored = positions(at: virtual)

        // 两栏把锚线上对应的位置下移到锚线处
        return (virtual: virtual, old: virtual - anchored.old, new: virtual - anchored.new)
    }
}

// MARK: - Private

extension DiffScrollMap {
    /// 位置所在的一段：终点大于位置的第一段；位置不小于最后一段的终点时为段数。
    ///
    /// - Parameters:
    ///   - point: 不小于 0 的位置。
    ///   - starts: 各段的起点，末项是最后一段的终点；单调不减，高度为 0 的段不会被找到。
    private static func segment(containing point: Double, in starts: [Double]) -> Int {
        var lower = 1
        var upper = starts.count

        // 第 i 项是第 i − 1 段的终点：二分找第一个大于位置的终点
        while lower < upper {
            let middle = (lower + upper) / 2

            if starts[middle] > point {
                upper = middle
            } else {
                lower = middle + 1
            }
        }

        return lower - 1
    }
}
