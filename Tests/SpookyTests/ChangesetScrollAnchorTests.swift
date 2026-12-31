import CoreGraphics
import Foundation
import Testing

@testable import Spooky

// MARK: - ChangesetScrollAnchorTests

/// 纯值滚动锚点捕获、偏移补偿、三区挂载规划与滚动身份切换语义测试。
struct ChangesetScrollAnchorTests {
    /// 上方行增高与缩短均输出精确补偿位移，使锚点行相对视口顶边的屏幕 Y 保持不变。
    @Test("视口上方行增高与缩短时锚点偏移精确补偿")
    func aboveViewportGrowthAndShrinkageCompensateExactly() throws {
        let initialFrames: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 100),
            ChangesetSlotFrame(id: .file("a.swift"), minY: 100, height: 63),
            ChangesetSlotFrame(id: .file("b.swift"), minY: 163, height: 63),
            ChangesetSlotFrame(id: .file("c.swift"), minY: 226, height: 200),
            ChangesetSlotFrame(id: .file("d.swift"), minY: 426, height: 200),
        ]

        // 视口位于 [210, 610]，c.swift 是首个顶边落在视口内的条目（oldMinY = 226）。
        let anchor = try #require(
            ChangesetScrollAnchor.capture(frames: initialFrames, visibleTop: 210, visibleHeight: 400)
        )
        #expect(anchor == ChangesetScrollAnchor(id: .file("c.swift"), oldMinY: 226))

        // 上方 a.swift 增高 +350 pt。
        let grownFrames: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 100),
            ChangesetSlotFrame(id: .file("a.swift"), minY: 100, height: 413),
            ChangesetSlotFrame(id: .file("b.swift"), minY: 513, height: 63),
            ChangesetSlotFrame(id: .file("c.swift"), minY: 576, height: 200),
            ChangesetSlotFrame(id: .file("d.swift"), minY: 776, height: 200),
        ]
        #expect(ChangesetScrollAnchor.compensationDelta(anchor: anchor, newFrames: grownFrames) == 350)

        // 上方 a.swift 缩短 -32 pt（例如收起）。
        let shrunkFrames: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 100),
            ChangesetSlotFrame(id: .file("a.swift"), minY: 100, height: 31),
            ChangesetSlotFrame(id: .file("b.swift"), minY: 131, height: 63),
            ChangesetSlotFrame(id: .file("c.swift"), minY: 194, height: 200),
            ChangesetSlotFrame(id: .file("d.swift"), minY: 394, height: 200),
        ]
        #expect(ChangesetScrollAnchor.compensationDelta(anchor: anchor, newFrames: shrunkFrames) == -32)

        // 小于 0.5 pt 的亚像素抖动被忽略。
        let subpixelFrames = initialFrames.map {
            ChangesetSlotFrame(id: $0.id, minY: $0.minY + 0.25, height: $0.height)
        }
        #expect(ChangesetScrollAnchor.compensationDelta(anchor: anchor, newFrames: subpixelFrames) == 0)
    }

    /// 跨越视口顶边的未加载行异步加载增高时，锚定其下方首个可见行以抵消整体下推；
    /// 而单个超高文件跨满视口时锚定自身，与 `DiffSideBySideBlock` 内部锚线完全互斥。
    @Test("跨顶边行增高与单超高文件跨满视口的锚点规则")
    func topStraddlingGrowthAndSpanningTallFileMutex() throws {
        let frames: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 80),
            ChangesetSlotFrame(id: .file("upper.swift"), minY: 80, height: 63),
            ChangesetSlotFrame(id: .file("below.swift"), minY: 143, height: 220),
            ChangesetSlotFrame(id: .file("tall.swift"), minY: 363, height: 1800),
        ]

        // 1. upper.swift 跨越视口顶边（80 < 110 < 143），非主动点击：锚定 below.swift。
        let straddleAnchor = try #require(
            ChangesetScrollAnchor.capture(frames: frames, visibleTop: 110, visibleHeight: 400)
        )
        #expect(straddleAnchor == ChangesetScrollAnchor(id: .file("below.swift"), oldMinY: 143))

        let afterUpperLoaded: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 80),
            ChangesetSlotFrame(id: .file("upper.swift"), minY: 80, height: 500),
            ChangesetSlotFrame(id: .file("below.swift"), minY: 580, height: 220),
            ChangesetSlotFrame(id: .file("tall.swift"), minY: 800, height: 1800),
        ]
        #expect(ChangesetScrollAnchor.compensationDelta(anchor: straddleAnchor, newFrames: afterUpperLoaded) == 437)

        // 2. tall.swift 跨满整个视口（363 < 600 且 2163 >= 1000）：锚定 tall.swift 自身。
        let spanningAnchor = try #require(
            ChangesetScrollAnchor.capture(frames: frames, visibleTop: 600, visibleHeight: 400)
        )
        #expect(spanningAnchor == ChangesetScrollAnchor(id: .file("tall.swift"), oldMinY: 363))

        // tall.swift 自身内部增高（如两栏展开折叠段）时补偿恒为 0，不干扰 DiffSideBySideBlock。
        let tallInternalGrowth: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 80),
            ChangesetSlotFrame(id: .file("upper.swift"), minY: 80, height: 63),
            ChangesetSlotFrame(id: .file("below.swift"), minY: 143, height: 220),
            ChangesetSlotFrame(id: .file("tall.swift"), minY: 363, height: 2400),
        ]
        #expect(ChangesetScrollAnchor.compensationDelta(anchor: spanningAnchor, newFrames: tallInternalGrowth) == 0)

        // tall.swift 上方行增高 +300 pt 时精确补偿 +300 pt，保持用户在 tall.swift 内的阅读位置不动。
        let aboveTallGrowth: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 80),
            ChangesetSlotFrame(id: .file("upper.swift"), minY: 80, height: 363),
            ChangesetSlotFrame(id: .file("below.swift"), minY: 443, height: 220),
            ChangesetSlotFrame(id: .file("tall.swift"), minY: 663, height: 1800),
        ]
        #expect(ChangesetScrollAnchor.compensationDelta(anchor: spanningAnchor, newFrames: aboveTallGrowth) == 300)
    }

    /// 用户在视口内（含跨越顶边）或顶部 `y = 0` 主动点击展开时自然向下延展不反向跳动；
    /// `scrollIdentity` 切换触发归零，同身份刷新保留位置。
    @Test("主动点击展开、顶部展开与滚动身份归零判定")
    func explicitToggleTopExpansionAndScrollIdentityReset() throws {
        let frames: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 60),
            ChangesetSlotFrame(id: .file("a.swift"), minY: 60, height: 31),
            ChangesetSlotFrame(id: .file("b.swift"), minY: 91, height: 31),
            ChangesetSlotFrame(id: .file("c.swift"), minY: 122, height: 31),
        ]

        // 1. 用户主动点击跨越视口顶边的 a.swift（60 < 72 < 91）：锚定 a.swift 自身，展开后 deltaY == 0。
        let explicitTopAnchor = try #require(
            ChangesetScrollAnchor.capture(
                frames: frames,
                visibleTop: 72,
                visibleHeight: 400,
                explicitTogglePath: "a.swift"
            )
        )
        #expect(explicitTopAnchor == ChangesetScrollAnchor(id: .file("a.swift"), oldMinY: 60))

        let expandedA: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 60),
            ChangesetSlotFrame(id: .file("a.swift"), minY: 60, height: 420),
            ChangesetSlotFrame(id: .file("b.swift"), minY: 480, height: 31),
            ChangesetSlotFrame(id: .file("c.swift"), minY: 511, height: 31),
        ]
        #expect(ChangesetScrollAnchor.compensationDelta(anchor: explicitTopAnchor, newFrames: expandedA) == 0)

        // 2. 顶部 y = 0 与顶部弹性越界（visibleTop < 0）下锚点平稳无误补偿。
        let topZeroAnchor = try #require(
            ChangesetScrollAnchor.capture(frames: frames, visibleTop: 0, visibleHeight: 400)
        )
        #expect(topZeroAnchor == ChangesetScrollAnchor(id: .header, oldMinY: 0))
        #expect(ChangesetScrollAnchor.compensationDelta(anchor: topZeroAnchor, newFrames: expandedA) == 0)

        let topBounceAnchor = try #require(
            ChangesetScrollAnchor.capture(frames: frames, visibleTop: -32, visibleHeight: 400)
        )
        #expect(topBounceAnchor == ChangesetScrollAnchor(id: .header, oldMinY: 0))
        #expect(ChangesetScrollAnchor.compensationDelta(anchor: topBounceAnchor, newFrames: expandedA) == 0)

        // 极端顶部越界（视口整体在文档顶边之上）不与任何槽位重叠，应返回 nil 而非误锚定末尾文件。
        #expect(ChangesetScrollAnchor.capture(frames: frames, visibleTop: -500, visibleHeight: 400) == nil)

        // 3. scrollIdentity 切换归零，同身份刷新与首次 nil 均不归零。
        #expect(!ChangesetScrollAnchor.shouldResetScroll(previousIdentity: nil, newIdentity: "commit-a"))
        #expect(!ChangesetScrollAnchor.shouldResetScroll(previousIdentity: "commit-a", newIdentity: "commit-a"))
        #expect(ChangesetScrollAnchor.shouldResetScroll(previousIdentity: "commit-a", newIdentity: "commit-b"))
        #expect(!ChangesetScrollAnchor.shouldResetScroll(previousIdentity: nil, newIdentity: nil))

        // 4. 可达视口顶边夹紧：处理负值、文档高于视口、文档短于视口、空文档与零视口高度边界。
        let tallFrames: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 60),
            ChangesetSlotFrame(id: .file("a.swift"), minY: 60, height: 940),
        ]
        #expect(ChangesetScrollAnchor.clampedVisibleTop(-50, frames: tallFrames, visibleHeight: 400) == 0)
        #expect(ChangesetScrollAnchor.clampedVisibleTop(300, frames: tallFrames, visibleHeight: 400) == 300)
        #expect(ChangesetScrollAnchor.clampedVisibleTop(2000, frames: tallFrames, visibleHeight: 400) == 600)
        #expect(ChangesetScrollAnchor.clampedVisibleTop(800, frames: tallFrames, visibleHeight: 0) == 800)

        let shortFrames: [ChangesetSlotFrame] = [
            ChangesetSlotFrame(id: .header, minY: 0, height: 60),
            ChangesetSlotFrame(id: .file("a.swift"), minY: 60, height: 93),
        ]
        #expect(ChangesetScrollAnchor.clampedVisibleTop(3200, frames: shortFrames, visibleHeight: 420) == 0)
        #expect(ChangesetScrollAnchor.clampedVisibleTop(500, frames: [], visibleHeight: 420) == 0)
    }

    /// 三区挂载计划正确划分同步区、按近邻排序的预载区、迟滞卸载区、24 展开行软上限以及第一响应者行锁定。
    @Test("三区视口规划、24 展开行软上限与第一响应者锁定")
    func viewportZonesPreloadOrderSoftCapAndResponderLock() {
        // 构造 40 个各高 200 pt 的展开文件（总高 8000 pt）。
        let frames: [ChangesetSlotFrame] = (0 ..< 40).map { index in
            ChangesetSlotFrame(
                id: .file(String(format: "f-%02d.swift", index)),
                minY: CGFloat(index * 200),
                height: 200
            )
        }
        let allPaths = Set(frames.compactMap(\.filePath))

        // 视口 [3600, 4100]（中心 3850，覆盖 f-18..f-20）：
        // Zone 1 = [3450, 4250]，Zone 2 = [2800, 4900]，Zone 3 = [2000, 5700]。
        let zones = ChangesetViewportZones(visibleTop: 3600, visibleHeight: 500)

        // f-00 被第一响应者锁定不得卸载，f-19 位于 Zone 1 保留，f-01 与 f-39 超出 Zone 3 且未锁定应卸载。
        let mounted: Set<String> = [
            "f-00.swift",
            "f-01.swift",
            "f-19.swift",
            "f-39.swift",
        ]

        let plan = zones.plan(
            frames: frames,
            expandedPaths: allPaths,
            mountedPaths: mounted,
            lockedPaths: ["f-00.swift"]
        )

        #expect(plan.syncMountPaths.contains("f-18.swift"))
        #expect(plan.syncMountPaths.contains("f-20.swift"))
        #expect(!plan.syncMountPaths.contains("f-19.swift"))
        #expect(plan.visibleExpandedPaths == ["f-18.swift", "f-19.swift", "f-20.swift"])
        #expect(plan.unmountPaths == ["f-01.swift", "f-39.swift"])
        #expect(!plan.unmountPaths.contains("f-00.swift"))

        // 预载区按距视口中心（3850）由近及远排序，邻近视口上下边缘的文件先于远端文件。
        let firstPreload = plan.preloadMountPaths.first
        let lastPreload = plan.preloadMountPaths.last
        #expect(firstPreload == "f-16.swift" || firstPreload == "f-22.swift")
        #expect(lastPreload == "f-13.swift" || lastPreload == "f-24.swift")

        // 超过 24 行软上限时，从 Zone 1 外且未锁定的最远展开行开始裁剪，Zone 1 与锁定行受保护。
        let overloadedMounted = Set((10 ..< 38).map { String(format: "f-%02d.swift", $0) })
        let cappedPlan = zones.plan(
            frames: frames,
            expandedPaths: allPaths,
            mountedPaths: overloadedMounted,
            lockedPaths: ["f-10.swift"],
            maxExpandedRows: 10
        )

        #expect(!cappedPlan.unmountPaths.contains("f-10.swift"))
        #expect(!cappedPlan.unmountPaths.contains("f-18.swift"))
        #expect(!cappedPlan.unmountPaths.contains("f-19.swift"))
        #expect(!cappedPlan.unmountPaths.contains("f-20.swift"))
        #expect(overloadedMounted.subtracting(cappedPlan.unmountPaths).count <= 10)

        // 完整可见行头判定：只有整个 30 pt 行头落在视口内才算可见。
        let visibleHeaders = ChangesetScrollAnchor.visibleHeaderPaths(
            frames: frames,
            visibleTop: 3605,
            visibleHeight: 400,
            headerHeight: 30
        )
        #expect(!visibleHeaders.contains("f-18.swift"))
        #expect(visibleHeaders.contains("f-19.swift"))
        #expect(!visibleHeaders.contains("f-20.swift"))
    }
}
