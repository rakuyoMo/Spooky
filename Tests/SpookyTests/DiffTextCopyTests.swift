import AppKit
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - DiffTextCopyTests

/// 复制沿用字符选区，但内容必须来自原始文本，不含行号、展开空格与不可见字符标记。
@MainActor
struct DiffTextCopyTests {
    /// 整块保留已有的末尾 LF，局部选区不扩成整行；无换行提示属于复制源串但仍对应原始改动行；字面上的标记、Tab、CR 与多码元字符不被反向替换损坏。
    @Test("Diff 字符复制、无换行提示与原文保真")
    func copying() throws {
        let view = try DiffTextLayoutTests.view("@@ -1,1 +1,1 @@\n-alpha\n+beta\n")
        let content = try #require(view.content)

        #expect(content.copiedText(in: NSRange(location: 0, length: 11)) == "alpha\nbeta\n")
        #expect(content.copiedText(in: NSRange(location: 1, length: 3)) == "lph")
        #expect(content.copiedText(in: NSRange(location: 3, length: 5)) == "ha\nbe")
        #expect(content.copiedText(in: NSRange(location: 3, length: 3)) == "ha\n")
        #expect(content.copiedText(in: NSRange(location: 3, length: 0)).isEmpty)

        // 无换行提示独立成行
        let notice = try DiffTextLayoutTests.view("@@ -0,0 +1,1 @@\n+a\n\\ No newline at end of file\n")
        let noticeContent = try #require(notice.content)
        let whole = NSRange(location: 0, length: noticeContent.attributed.length)

        #expect(noticeContent.rows.map { $0.line?.lineID } == [0, 0])
        #expect(noticeContent.copiedText(in: whole) == "a\n No newline at end of file\n")
        #expect(notice.measure(width: 500) == 55)

        for invisibles in [false, true] {
            try expectFidelity(invisibles: invisibles)
        }
    }

    /// 按是否显示不可见字符核对整行、Tab、表情与原生 Copy 的复制结果。
    private func expectFidelity(invisibles: Bool) throws {
        let source = "a\t b\r·→»¬␍👍\r"
        let hunk = try DiffTextLayoutTests.hunk("@@ -0,0 +1,1 @@\n+\(source)\n")
        let style = TextStyle(theme: TextTheme.builtin[0], tabWidth: 4, showsInvisibles: invisibles)
        let view = DiffHunkTextContainer()
        view.show(hunk: hunk, style: style, syntax: nil, highlights: [:])

        let content = try #require(view.content)
        #expect(content.copiedText(in: NSRange(location: 0, length: content.attributed.length)) == source + "\n")
        #expect(content.copiedText(in: NSRange(location: 2, length: 1)) == "\t")

        let displayed = content.attributed.string
        let emoji = NSRange(try #require(displayed.range(of: "👍")), in: displayed)
        #expect(content.copiedText(in: emoji) == (invisibles ? "👍" : "👍\r"))

        // 原生 Copy
        let pasteboard = NSPasteboard.withUniqueName()
        defer { pasteboard.releaseGlobally() }

        pasteboard.declareTypes([.string], owner: nil)
        view.document.setSelectedRange(NSRange(location: 0, length: content.attributed.length))
        #expect(view.document.writeSelection(to: pasteboard, type: .string))
        #expect(pasteboard.string(forType: .string) == source + "\n")
    }
}
