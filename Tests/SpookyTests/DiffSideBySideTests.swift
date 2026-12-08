import AppKit
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - DiffSideBySideTests

/// 两栏视图与单栏共用同一份补丁行：视图只换排法，偏好与行选择都不能因此指向别的行。
@MainActor
struct DiffSideBySideTests {
    /// 字体测量先建立 AppKit 应用环境，定向运行不依赖其它套件的初始化顺序。
    init() {
        _ = NSApplication.shared
    }

    /// 一个文件里依次几块的补丁，取自生产解析器。
    private static func hunks(_ body: String) throws -> [DiffHunk] {
        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n" + body
        return try #require(RepositoryDiff(patch: Data(patch.utf8)).files.first?.hunks)
    }

    /// 按固定宽度排好的两栏的块，不挂载窗口。
    private static func view(_ hunks: [DiffHunk], width: CGFloat) -> DiffSideBySideBlock {
        let view = DiffSideBySideBlock()

        view.show(
            hunks: hunks,
            style: DiffTextLayoutTests.style,
            syntax: nil,
            highlights: [:],
            colorsSyntax: false
        )

        view.frame = CGRect(x: 0, y: 0, width: width, height: view.measure(width: width))
        view.layoutSubtreeIfNeeded()

        return view
    }

    /// 落在一栏行号栏某一行上的鼠标事件。
    private static func event(
        _ type: NSEvent.EventType,
        row: Int,
        in pane: DiffHunkTextContainer,
        shift: Bool = false
    ) throws -> NSEvent {
        let rect = try #require(pane.textLayout?.rows[row].rect)

        return try #require(NSEvent.mouseEvent(
            with: type,
            location: pane.gutter.convert(CGPoint(x: 5, y: rect.midY), to: nil),
            modifierFlags: shift ? .shift : [],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            eventNumber: 1,
            clickCount: 1,
            pressure: 1
        ))
    }

    /// 升级前没有这个偏好的用户保持单栏；偏好里的值认不出时同样回到单栏，不会让 Diff 无法显示。
    @Test("视图偏好的默认值与非法值")
    func viewModePreference() throws {
        // 偏好写进临时目录里的 plist，测试结束随目录删除
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-diff-view-mode-" + UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }

        let defaults = try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path))

        #expect(DiffViewMode.current(in: defaults) == .unified)

        defaults.set("sideBySide", forKey: DiffViewMode.preferenceKey)
        #expect(DiffViewMode.current(in: defaults) == .sideBySide)

        // 认不出的值各写进一个偏好域：覆盖已有的值后立即读取，可能仍读到旧值
        let invalid: [Any] = ["split", "", 1]

        for (index, value) in invalid.enumerated() {
            let domain = try #require(UserDefaults(suiteName: directory.appending(path: "invalid-\(index)").path))
            domain.set(value, forKey: DiffViewMode.preferenceKey)

            #expect(DiffViewMode.current(in: domain) == .unified)
        }
    }

    /// 两栏各自连续排出本侧的行，不能有对着另一侧多出来的行的空行；两侧的行号栏贴着中缝，
    /// 块之间的折叠行要报出两块之间真实未改动的行数，块高按两栏的对应关系取，较长的一栏恰好排满。
    @Test("两栏连续排版、行号栏贴着中缝、折叠行与块高")
    func layout() throws {
        // 第二块之后是一块纯新增：旧版里没有行时，块头的起点是插入位置的前一行
        let hunks = try Self.hunks(
            "@@ -1,5 +1,6 @@\n a\n-b1\n-b2\n+B1\n+B2\n+B3\n c\n-d\n+D\n"
                + "@@ -20,2 +21,3 @@\n x\n+y\n z\n"
                + "@@ -30,0 +33,2 @@\n+p\n+q\n"
        )

        let view = Self.view(hunks, width: 600)
        let (old, new) = (view.old, view.new)

        // 两栏等宽，中间是 24 pt 的中缝
        #expect(old.frame.width == new.frame.width)
        #expect(new.frame.minX - old.frame.maxX == DiffSideBySideBlock.seam)

        // 每栏只有本侧的行，纯新增的块在旧版一栏里没有行
        #expect(old.panes.map { $0.content?.rows.map(\.line.source) } == [["a", "b1", "b2", "c", "d"], ["x", "z"], []])
        #expect(new.panes[0].content?.rows.map(\.line.source) == ["a", "B1", "B2", "B3", "c", "D"])

        // 左栏的行号栏在正文右边，右栏的在正文左边，都贴着中缝
        #expect(old.panes[0].gutter.frame.maxX == old.panes[0].bounds.width)
        #expect(new.panes[0].gutter.frame.minX == 0)

        // 两块之间未改动的行：第一块的旧版到第 5 行，第二块从第 20 行开始；纯新增的块插在第 30 行之后
        #expect(old.folds.map(\.count) == [14, 9] && new.folds.map(\.count) == [14, 9])

        // 各块与折叠行首尾相接，两栏的折叠行等高
        #expect(old.folds[0].frame.minY == old.panes[0].frame.maxY)
        #expect(old.panes[1].frame.minY == old.folds[0].frame.maxY)
        #expect(old.folds.map(\.frame.height) == new.folds.map(\.frame.height))

        // 不折行时新版一栏处处不比旧版短，块高恰好是新版一栏的高度
        #expect(Double(view.frame.height) == view.map.height)
        #expect(view.frame.height == new.panes[2].frame.maxY)
        #expect(old.panes[2].frame.maxY < new.panes[2].frame.maxY)
    }

    /// 按行暂存只认补丁行标识：两栏里点的是哪一行，写入的就必须是那一行的补丁行；
    /// 在一栏里拖动不能带上另一栏的行。
    @Test("两栏的行号选择落在所属补丁行上")
    func lineSelection() throws {
        // 左栏：a，b1，b2，c，d；右栏：a，B1，B2，B3，c，D；补丁行标识按补丁顺序是 0–8
        let hunks = try Self.hunks("@@ -1,5 +1,6 @@\n a\n-b1\n-b2\n+B1\n+B2\n+B3\n c\n-d\n+D\n")
        let view = Self.view(hunks, width: 601)
        let selection = DiffLineSelection()
        let (old, new) = (view.old.panes[0], view.new.panes[0])

        view.configure(selections: [selection], enabled: true, readOnly: false)

        // 左栏点删除行、右栏点新增行，松开后发布计数
        old.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 1, in: old))
        #expect(selection.selected == [1])

        new.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 1, in: new))
        new.gutter.mouseUp(with: try Self.event(.leftMouseUp, row: 1, in: new))
        #expect(selection.selected == [1, 3] && selection.publishedCount == 2)

        // 上下文行不改变选择
        old.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 3, in: old))
        #expect(selection.selected == [1, 3])

        // 右栏先选中 B2，再在左栏从 b2 拖到另一段改动的 d：只选中左栏的删除行，右栏的 B3 没有被带上
        selection.clear()
        new.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 2, in: new))
        new.gutter.mouseUp(with: try Self.event(.leftMouseUp, row: 2, in: new))

        old.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 2, in: old))
        old.gutter.mouseDragged(with: try Self.event(.leftMouseDragged, row: 4, in: old))
        old.gutter.mouseUp(with: try Self.event(.leftMouseUp, row: 4, in: old))

        #expect(selection.selected == [2, 4, 7])

        // 在左栏完成的动作选中了右栏的行，右栏跟着重画
        #expect(new.paintedSelection == selection.selected)

        // 辅助功能按钮各栏只列本侧的增删行，按下选中的是这一行
        selection.clear()
        let buttons = try #require(new.gutter.accessibilityChildren() as? [DiffGutterElement])

        #expect(old.gutter.accessibilityChildren()?.count == 3)
        #expect(buttons.count == 4)
        #expect(buttons[2].accessibilityPerformPress())
        #expect(selection.selected == [5] && new.gutter.selected == [5])

        // 两栏的文本区与行号栏各带旧版、新版的标签，VoiceOver 靠它分清左右
        for (pane, key) in [(old, "diff.old"), (new, "diff.new")] {
            #expect(pane.document.accessibilityLabel() == AppLocalization.text(key))
            #expect(pane.gutter.accessibilityLabel() == AppLocalization.text(key))
        }
    }
}
