import AppKit
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - DiffTextLayoutTests

/// 每块一个 TextKit 栈，行号、文字选择与写补丁身份共用同一份显示映射。
@MainActor
struct DiffTextLayoutTests {
    /// 固定 Menlo 11 的默认显示设置。
    static var style: TextStyle {
        TextStyle(theme: TextTheme.builtin[0], tabWidth: 4, showsInvisibles: false)
    }

    /// 字体测量先建立 AppKit 应用环境，定向运行不依赖其它套件的初始化顺序。
    init() {
        _ = NSApplication.shared
    }

    /// 从生产解析器得到一块供显示测试使用的补丁。
    static func hunk(_ body: String) throws -> DiffHunk {
        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n" + body
        return try #require(RepositoryDiff(patch: Data(patch.utf8)).files.first?.hunks.first)
    }

    /// 直接构造生产使用的容器，不挂载窗口。
    static func view(_ body: String) throws -> DiffHunkTextContainer {
        let view = DiffHunkTextContainer()
        view.show(hunk: try hunk(body), style: style, syntax: nil, highlights: [:])
        return view
    }

    /// 主题只变颜色或行号选区改变时不重设文字选区；键盘和辅助功能共用逻辑行身份，禁用和只读状态不能触发写选择。
    @Test("Diff 文字选择、行号键盘与辅助功能")
    func selection() throws {
        let hunk = try Self.hunk("@@ -1,1 +1,1 @@\n-old\n+new\n")
        let view = DiffHunkTextContainer()
        view.show(hunk: hunk, style: Self.style, syntax: nil, highlights: [:])
        view.document.setSelectedRange(NSRange(location: 1, length: 4))
        view.gutter.configure(hunk: hunk, enabled: true, readOnly: false, selection: view.gutter.selection)
        #expect(view.gutter.select(0))
        #expect(view.document.selectedRange() == NSRange(location: 1, length: 4))

        // 只换正文颜色
        var theme = Self.style.theme
        theme.colors["text"] = PaletteColor(hex: "#123456", alpha: 1)
        let recolored = TextStyle(theme: theme, tabWidth: 4, showsInvisibles: false)
        view.show(hunk: hunk, style: recolored, syntax: nil, highlights: [:])
        #expect(view.document.selectedRange() == NSRange(location: 1, length: 4))
        #expect(view.gutter.selected == [0])

        let selected = view.document.selectedTextAttributes[.backgroundColor] as? NSColor
        #expect(selected == theme.colors["selection"]?.calibratedNSColor)

        try expectAccessibility()
    }

    /// 两栏词级片段按实际 glyph 坐标转成正文视图坐标，覆盖软折行与单字符变更。
    @Test("两栏词级底色使用正文视图坐标")
    func wordFragmentRects() throws {
        let hunk = try Self.hunk(
            "@@ -1,2 +1,2 @@\n-let value = a2\n-let next = 2\n+let value = a3\n+let next = 3\n"
        )
        let fragments = DiffWordFragment.fragments(in: hunk)

        // 两侧都用生产逐词结果，窄栏让目标片段落在软折行之后。
        for side in [DiffHunkSegment.Side.old, .new] {
            let view = DiffHunkTextContainer()
            view.show(
                hunk: hunk,
                side: side,
                style: Self.style,
                syntax: nil,
                fragments: fragments
            )
            view.frame = CGRect(x: 0, y: 0, width: 105, height: 1)
            _ = view.measure(width: 105)

            let manager = try #require(view.document.layoutManager)
            let rows = try #require(view.content?.rows)

            #expect(rows.count == 2)

            for row in rows {
                let rect = try #require(view.fragmentRects(of: row).first?.rect)
                let fragment = try #require(row.fragments.first)
                let glyphs = manager.glyphRange(
                    forCharacterRange: fragment.range,
                    actualCharacterRange: nil
                )
                let glyph = glyphs.location
                let line = manager.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil)
                let location = manager.location(forGlyphAt: glyph)
                let expectedX = view.document.backingAlignedRect(
                    CGRect(
                        x: line.minX + location.x + view.document.textContainerOrigin.x,
                        y: 0,
                        width: 0,
                        height: 0
                    ),
                    options: .alignAllEdgesNearest
                ).minX

                // glyph 的位置取自真实布局，避免用行号或固定偏移估算片段起点。
                #expect(rect.minX == expectedX)
                #expect(rect.minY > view.document.textContainerOrigin.y)
            }
        }
    }
}

// MARK: - Private

extension DiffTextLayoutTests {
    /// 无换行提示与修改行共用一个辅助功能元素，焦点按逻辑行移动，禁用与只读后不能再选。
    private func expectAccessibility() throws {
        let hunk = try Self.hunk("@@ -1,2 +1,2 @@\n same\n-old\n\\ No newline at end of file\n+new\n")
        let view = DiffHunkTextContainer()
        view.show(hunk: hunk, style: Self.style, syntax: nil, highlights: [:])
        view.gutter.configure(hunk: hunk, enabled: true, readOnly: false, selection: view.gutter.selection)

        let children = try #require(view.gutter.accessibilityChildren() as? [DiffGutterElement])
        #expect(children.count == 2)
        #expect(children[0].accessibilityLabel() == AppLocalization.text("working.selectLine", 2))

        // 键盘焦点
        view.gutter.moveFocus(by: 1)
        #expect(view.gutter.focusedID == 1)
        view.gutter.moveFocus(by: 1)
        #expect(view.gutter.focusedID == 2)

        // 辅助功能按下
        #expect(children[0].accessibilityPerformPress())
        #expect(view.gutter.selected == [1])
        #expect(children[0].accessibilityValue() as? String == AppLocalization.text("working.selected"))
        #expect(!view.gutter.select(0))

        // 禁用与只读
        view.gutter.configure(hunk: hunk, enabled: false, readOnly: false, selection: view.gutter.selection)
        #expect(!children[0].accessibilityPerformPress())
        #expect(!children[0].isAccessibilityEnabled())

        view.gutter.configure(hunk: hunk, enabled: true, readOnly: true, selection: view.gutter.selection)
        #expect(view.gutter.accessibilityChildren()?.isEmpty ?? false)
        #expect(!view.gutter.select(1))
    }
}
