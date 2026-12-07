import AppKit
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - DiffSideBySideTests

/// 两栏视图与单栏共用同一份补丁行：视图只换排法，偏好、行选择与复制都不能因此指向别的行。
@MainActor
struct DiffSideBySideTests {
    /// 字体测量先建立 AppKit 应用环境，定向运行不依赖其它套件的初始化顺序。
    init() {
        _ = NSApplication.shared
    }

    /// 按固定宽度排好的两栏容器，不挂载窗口。
    private static func view(_ hunk: DiffHunk, width: CGFloat) throws -> DiffSideBySideContainer {
        let view = DiffSideBySideContainer()
        view.show(hunk: hunk, style: DiffTextLayoutTests.style, syntax: nil, highlights: [:])
        view.frame = CGRect(x: 0, y: 0, width: width, height: view.measure(width: width))
        view.layoutSubtreeIfNeeded()

        return view
    }

    /// 落在一栏行号栏某一排上的鼠标事件。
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

    /// 右栏的长行折行后，左栏同一排要垫到等高，否则后面各排左右错开；空白格不是补丁行，不能有行号、
    /// 不能被选中，也不能在复制时多出空行。
    @Test("两栏的等高对齐、空白格、行号列与复制")
    func layout() throws {
        let long = String(repeating: "long ", count: 60)
        let hunk = try DiffTextLayoutTests.hunk(
            "@@ -1,3 +1,4 @@\n same\n-short\n+\(long)\n+added\n last\n\\ No newline at end of file\n"
        )

        let view = try Self.view(hunk, width: 601)
        let old = try #require(view.old.textLayout)
        let new = try #require(view.new.textLayout)

        // 两栏各占一半，中间留一条分隔线
        #expect(view.old.frame == CGRect(x: 0, y: 0, width: 300, height: view.frame.height))
        #expect(view.new.frame == CGRect(x: 301, y: 0, width: 300, height: view.frame.height))

        // 每一排在两栏里的位置与高度相同，折行的那一排比不折行的高
        for (left, right) in zip(old.rows, new.rows) {
            #expect(abs(left.rect.minY - right.rect.minY) < 0.01)
            #expect(abs(left.rect.height - right.rect.height) < 0.01)
        }

        #expect(new.rows[1].rect.height > new.rows[0].rect.height * 2)
        #expect(old.height == new.height)

        // 各栏只有本侧一列行号，空白格没有行号与选择位置；两栏列宽相同
        let left = try #require(view.old.content)
        let right = try #require(view.new.content)

        #expect(left.rows.map { $0.line?.numbers } == [["1"], ["-2"], nil, ["3"], [""]])
        #expect(right.rows.map { $0.line?.numbers } == [["1"], ["+2"], ["+3"], ["4"], [""]])
        #expect(left.rows.map(\.position) == [0, 1, nil, 4, 5])
        #expect(right.rows.map(\.position) == [0, 2, 3, 4, 5])
        #expect(left.columnWidth == right.columnWidth)

        // 全选左栏复制出的是旧版一侧的原文，空白格不产生空行
        let all = NSRange(location: 0, length: left.attributed.length)

        #expect(left.copiedText(in: all) == "same\nshort\nlast\n No newline at end of file\n")

        // 变宽到不再折行后，垫上的高度撤掉
        view.measure(width: 8001)

        #expect(Set(view.old.textLayout?.rows.map(\.rect.height) ?? []).count == 1)
        #expect(view.old.textLayout?.height == view.new.textLayout?.height)
    }

    /// 只有一栏的显示文字随显示设置变化时，另一栏的文字不重设，只有垫高跟着变：它记下的各行矩形要随垫高一起更新，
    /// 否则这一栏的行号、底色与行号栏的点击范围都和文字错开，块高也不再是正文的高度。
    @Test(
        "只有一栏的文字随显示设置变化后，两栏的行矩形与实际排版一致",
        arguments: [
            // Tab 宽度变小，制表符只在新增行里，新增行少折几行
            (added: String(repeating: "\tword", count: 30), tabWidth: 1, showsInvisibles: false),

            // 标出不可见字符，回车只在新增行里，每个回车多占一格，新增行多折几行
            (added: String(repeating: "word\r", count: 30), tabWidth: 4, showsInvisibles: true),
        ]
    )
    func displaySettings(added: String, tabWidth: Int, showsInvisibles: Bool) throws {
        let hunk = try DiffTextLayoutTests.hunk("@@ -1,3 +1,4 @@\n same\n+\(added)\n middle\n last\n")
        let view = try Self.view(hunk, width: 601)
        let before = try #require(view.new.textLayout?.rows[1].rect.height)

        // 只换显示设置、宽度不变：右栏新增行的显示文字变了，左栏各排的文字没有变
        let style = TextStyle(
            theme: DiffTextLayoutTests.style.theme,
            tabWidth: tabWidth,
            showsInvisibles: showsInvisibles
        )

        view.show(hunk: hunk, style: style, syntax: nil, highlights: [:])
        let height = view.measure(width: 601)

        // 新增行的折行数变了，左栏同一排的垫高要跟着变
        #expect(view.new.textLayout?.rows[1].rect.height != before)

        // 两栏记下的各行矩形与高度，都和文本区实际排出的一致
        for pane in [view.old, view.new] {
            let cached = try #require(pane.textLayout)

            let actual = DiffTextLayout(
                content: try #require(pane.content),
                document: pane.document,
                style: style
            )

            #expect(cached.rows.map(\.rect) == actual.rows.map(\.rect))
            #expect(cached.height == actual.height)
        }

        // 每一排在两栏里的位置与高度相同，块高是两栏共同的高度
        let old = try #require(view.old.textLayout)
        let new = try #require(view.new.textLayout)

        for (left, right) in zip(old.rows, new.rows) {
            #expect(abs(left.rect.minY - right.rect.minY) < 0.01)
            #expect(abs(left.rect.height - right.rect.height) < 0.01)
        }

        #expect(old.height == new.height)
        #expect(height == new.height)
    }

    /// 按行暂存只认补丁行标识：两栏里点的是哪一格，写入的就必须是那一格的补丁行；
    /// 范围跟着屏幕上的排走，在一栏里拖动不能带上另一栏的行。
    @Test("两栏的行号选择落在所属补丁行上，范围按排计算")
    func lineSelection() throws {
        // 各排：a | a，b1 | B1，b2 | B2，空白 | B3，c | c，d | D；补丁行标识按补丁顺序是 0–8
        let hunk = try DiffTextLayoutTests.hunk("@@ -1,5 +1,6 @@\n a\n-b1\n-b2\n+B1\n+B2\n+B3\n c\n-d\n+D\n")
        let view = try Self.view(hunk, width: 601)
        let selection = DiffLineSelection()

        view.configure(hunk: hunk, enabled: true, readOnly: false, selection: selection)

        // 同一排的左格是删除行、右格是新增行，松开后发布计数
        view.old.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 1, in: view.old))
        #expect(selection.selected == [1])

        view.new.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 1, in: view.new))
        view.new.gutter.mouseUp(with: try Self.event(.leftMouseUp, row: 1, in: view.new))
        #expect(selection.selected == [1, 3] && selection.publishedCount == 2)

        // 空白格与上下文行不改变选择
        view.old.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 3, in: view.old))
        view.old.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 4, in: view.old))
        #expect(selection.selected == [1, 3])

        // 右栏先选中 B2，再在左栏从 b2 拖到另一段改动的 d：只选中左栏这两排之间的删除行，
        // 补丁顺序上夹在中间的 B1、B3 没有被带上
        selection.clear()
        view.new.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 2, in: view.new))
        view.new.gutter.mouseUp(with: try Self.event(.leftMouseUp, row: 2, in: view.new))

        view.old.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 2, in: view.old))
        view.old.gutter.mouseDragged(with: try Self.event(.leftMouseDragged, row: 5, in: view.old))
        view.old.gutter.mouseUp(with: try Self.event(.leftMouseUp, row: 5, in: view.old))

        #expect(selection.selected == [2, 4, 7])

        // ⇧ 点选的起点 B3 在右栏、点到的 b2 在左栏：两栏里这两排之间的改动行都选中，上一排的 B1 不在其中；
        // 在左栏完成的动作选中了右栏的 B2，右栏跟着重画
        selection.clear()
        view.new.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 3, in: view.new))
        view.old.gutter.mouseDown(with: try Self.event(.leftMouseDown, row: 2, in: view.old, shift: true))

        #expect(selection.selected == [2, 4, 5])
        #expect(view.new.paintedSelection == selection.selected)

        // 辅助功能按钮各栏只列本侧的增删行，按下选中的是这一行
        selection.clear()
        let buttons = try #require(view.new.gutter.accessibilityChildren() as? [DiffGutterElement])

        #expect(view.old.gutter.accessibilityChildren()?.count == 3)
        #expect(buttons.count == 4)
        #expect(buttons[2].accessibilityPerformPress())
        #expect(selection.selected == [5] && view.new.gutter.selected == [5])

        // 两栏的文本区与行号栏各带旧版、新版的标签，VoiceOver 靠它分清左右
        for (pane, key) in [(view.old, "diff.old"), (view.new, "diff.new")] {
            #expect(pane.document.accessibilityLabel() == AppLocalization.text(key))
            #expect(pane.gutter.accessibilityLabel() == AppLocalization.text(key))
        }
    }
}
