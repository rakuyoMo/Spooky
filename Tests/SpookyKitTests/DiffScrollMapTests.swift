import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - DiffScrollMapTests

/// 两栏只有一条滚动条，两栏的位置都由虚拟坐标换算：换算错了，锚线上两栏对着的就不是同一处改动；
/// 锚线不随块顶、块底移动，两栏就不能一起从首行开始、到末行结束；锚线在有一栏停住时移动，那一栏就逆着滚动移动。
struct DiffScrollMapTests {
    /// 一块里依次是：未改动、旧版高的修改、未改动、新版高的修改、未改动、纯新增、未改动、纯删除、未改动。
    ///
    /// 各段的起点：虚拟坐标里是 0、30、36、46、52、62、66、76、80，整块高 120；
    /// 旧版一栏是 0、30、36、46、48、58、58、68、72，新版一栏是 0、30、32、42、48、58、62、72、72，两栏都高 112。
    private static let map = DiffScrollMap(heights: [
        (old: 30, new: 30),
        (old: 6, new: 2),
        (old: 10, new: 10),
        (old: 2, new: 6),
        (old: 10, new: 10),
        (old: 0, new: 4),
        (old: 10, new: 10),
        (old: 4, new: 0),
        (old: 40, new: 40),
    ])

    /// 视口高 30 时块里能滚动 90，锚线平时在视口顶往下 10 处，块顶、块底附近的过渡都落在未改动的段里；
    /// 视口高 48 时能滚动 72，锚线平时在 16 处，块底前的过渡从第二个未改动的段开始，经过后面的修改、纯新增与纯删除。
    ///
    /// 每组参数是滚进块里的距离、视口高、锚线的虚拟坐标，以及两栏各自在锚线上的位置和这个位置反查回的虚拟坐标：
    /// 还在走的一栏反查回锚线；停住的一栏反查回它重新往下走的地方，那里它的下一行与另一栏的对应行对齐。
    @Test(
        "锚线的位置、两栏在锚线上的对应与反查",
        arguments: [
            // 块顶在视口顶：锚线在块顶，两栏都从首行开始
            (
                scrolled: 0.0,
                viewport: 30.0,
                anchor: 0.0,
                old: (position: 0.0, virtual: 0.0),
                new: (position: 0.0, virtual: 0.0)
            ),

            // 未改动的段：两栏 1:1，新版一栏在前面的修改里少走了 4
            (
                scrolled: 30.0,
                viewport: 30.0,
                anchor: 40.0,
                old: (position: 40.0, virtual: 40.0),
                new: (position: 36.0, virtual: 40.0)
            ),

            // 旧版高的修改：两栏先 1:1 走过 2，新版一栏停在组尾
            (
                scrolled: 24.0,
                viewport: 30.0,
                anchor: 34.0,
                old: (position: 34.0, virtual: 34.0),
                new: (position: 32.0, virtual: 36.0)
            ),

            // 新版高的修改：两栏先 1:1 走过 2，旧版一栏停在组尾
            (
                scrolled: 40.0,
                viewport: 30.0,
                anchor: 50.0,
                old: (position: 48.0, virtual: 52.0),
                new: (position: 46.0, virtual: 50.0)
            ),

            // 纯新增：旧版一栏停在组前
            (
                scrolled: 54.0,
                viewport: 30.0,
                anchor: 64.0,
                old: (position: 58.0, virtual: 66.0),
                new: (position: 60.0, virtual: 64.0)
            ),

            // 纯删除：新版一栏停在组前
            (
                scrolled: 68.0,
                viewport: 30.0,
                anchor: 78.0,
                old: (position: 70.0, virtual: 78.0),
                new: (position: 72.0, virtual: 80.0)
            ),

            // 块底在视口底：锚线在块底，两栏一起到末行结束
            (
                scrolled: 90.0,
                viewport: 30.0,
                anchor: 120.0,
                old: (position: 112.0, virtual: 120.0),
                new: (position: 112.0, virtual: 120.0)
            ),

            // 块底前的过渡里经过纯新增：滚过 4，锚线一直在视口顶往下 23 处；
            // 旧版一栏停在组前，锚线上的位置不变，在屏幕上不动；新版一栏随滚动走过 4
            (
                scrolled: 39.0,
                viewport: 48.0,
                anchor: 62.0,
                old: (position: 58.0, virtual: 66.0),
                new: (position: 58.0, virtual: 62.0)
            ),
            (
                scrolled: 43.0,
                viewport: 48.0,
                anchor: 66.0,
                old: (position: 58.0, virtual: 66.0),
                new: (position: 62.0, virtual: 66.0)
            ),

            // 过渡里经过纯删除：锚线一直在 28 处，新版一栏停在组前不动，旧版一栏随滚动走过 4
            (
                scrolled: 48.0,
                viewport: 48.0,
                anchor: 76.0,
                old: (position: 68.0, virtual: 76.0),
                new: (position: 72.0, virtual: 80.0)
            ),
            (
                scrolled: 52.0,
                viewport: 48.0,
                anchor: 80.0,
                old: (position: 72.0, virtual: 80.0),
                new: (position: 72.0, virtual: 80.0)
            ),
        ]
    )
    func alignment(
        scrolled: Double,
        viewport: Double,
        anchor: Double,
        old: (position: Double, virtual: Double),
        new: (position: Double, virtual: Double)
    ) {
        let result = Self.map.anchor(scrolled: scrolled, viewport: viewport)

        // 锚线落在虚拟坐标 anchor 处；两栏下移之后，锚线上分别是两栏的 position 处
        #expect(result.virtual == anchor)
        #expect(anchor - result.old == old.position)
        #expect(anchor - result.new == new.position)

        // 两栏在锚线上的位置反查回虚拟坐标
        #expect(Self.map.virtual(at: old.position, in: .old) == old.virtual)
        #expect(Self.map.virtual(at: new.position, in: .new) == new.virtual)
    }
}
