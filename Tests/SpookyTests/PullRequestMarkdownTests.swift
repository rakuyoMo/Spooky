import AppKit
import Testing

import SpookyDomain
@testable import Spooky

// MARK: - PullRequestMarkdownTests

/// 评论与描述的正文按完整的 Markdown 显示：各种块与行内格式的字体、颜色、框与间距。
struct PullRequestMarkdownTests {
    /// 不带空行的几行在原文里是同一段，显示时仍按行断开，行与行之间不留段落间距。
    /// HTML 块整块不显示，行内 HTML 只去掉标签，分隔线不显示。
    @Test("换行、HTML 与分隔线")
    func lineBreaks() throws {
        let string = PullRequestMarkdown.convert("one\ntwo  \nthree\n\nnext")

        #expect(string.string == "one\ntwo\nthree\nnext")
        #expect(try Self.style(of: "one", in: string).paragraphSpacing == 0)
        #expect(try Self.style(of: "two", in: string).paragraphSpacing == 0)
        #expect(try Self.style(of: "three", in: string).paragraphSpacing == 12)
        #expect(try Self.style(of: "next", in: string).paragraphSpacing == 12)

        // HTML 块与分隔线不显示，行内 HTML 只去掉标签
        let html = PullRequestMarkdown.convert(
            "before\n\n<div>\nblock\n</div>\n\ntext <b>bold</b> <!-- note --> end\n\n---\n\nafter"
        )

        #expect(html.string == "before\ntext bold  end\nafter")
    }

    /// 有序列表从原文的起始序号数，嵌在列表里的无序列表用空心圆点；每层缩进 8，最外层的列表结束时空一行。
    /// 表格的各单元格共用一个表格：格线都是 1 pt，表头粗体，按列对齐，空的单元格补齐，表格之后空一行。
    @Test("列表与表格")
    func listsAndTable() throws {
        let list = PullRequestMarkdown.convert("3. three\n4. four\n   - nested\n\nafter\n\n- a\n- b")

        #expect(list.string == "3. three\n4. four\n◦ nested\n\nafter\n• a\n• b")

        let three = try Self.style(of: "three", in: list)
        let four = try Self.style(of: "four", in: list)
        let nested = try Self.style(of: "nested", in: list)

        #expect(three.textLists.count == 1 && three.textLists.first === four.textLists.first)
        #expect(nested.textLists.count == 2)
        #expect(three.headIndent == 8 && three.firstLineHeadIndent == 8)
        #expect(nested.headIndent == 16 && nested.firstLineHeadIndent == 16)
        #expect(three.paragraphSpacing == 0 && nested.paragraphSpacing == 0)
        #expect(three.textLists.first?.markerFormat == .decimal)
        #expect(nested.textLists.last?.markerFormat == .circle)
        #expect(try Self.style(of: "after", in: list).textLists.isEmpty)

        // 表格
        let string = PullRequestMarkdown.convert("| Name | Size |\n|:--|--:|\n| one | |\n| two | 2 |\n\nafter")

        #expect(string.string == "Name\nSize\none\n\ntwo\n2\n\nafter")

        let cells = try ["Name", "Size", "one", "two", "2"].map { name in
            try #require(Self.style(of: name, in: string).textBlocks.last as? NSTextTableBlock)
        }

        #expect(cells.allSatisfy { $0.table === cells[0].table })
        #expect(cells[0].table.numberOfColumns == 2)
        #expect(cells.map(\.startingRow) == [0, 0, 1, 2, 2])
        #expect(cells.map(\.startingColumn) == [0, 1, 0, 0, 1])
        #expect(
            cells.allSatisfy {
                $0.width(for: .padding, edge: .minX) == 4
                    && $0.width(for: .padding, edge: .maxY) == 4
            }
        )

        // 相邻单元格之间只有一条 1 pt 的线：每格画右边与下边，第一列另画左边，表头一行另画上边
        let edges: [NSRectEdge] = [.minX, .minY, .maxX, .maxY]
        #expect(edges.map { cells[0].width(for: .border, edge: $0) } == [1, 1, 1, 1])
        #expect(edges.map { cells[1].width(for: .border, edge: $0) } == [0, 1, 1, 1])
        #expect(edges.map { cells[2].width(for: .border, edge: $0) } == [1, 0, 1, 1])
        #expect(edges.map { cells[4].width(for: .border, edge: $0) } == [0, 0, 1, 1])

        // 第二行的第二格没有文字，仍是一个单元格
        let location = "Name\nSize\none\n".utf16.count
        let empty = try #require(Self.style(at: location, in: string).textBlocks.last as? NSTextTableBlock)
        #expect(empty.startingRow == 1 && empty.startingColumn == 1)

        #expect(try Self.style(of: "Name", in: string).alignment == .left)
        #expect(try Self.style(of: "Size", in: string).alignment == .right)

        let header = try #require(Self.attribute(.font, of: "Name", in: string) as? NSFont)
        let body = try #require(Self.attribute(.font, of: "one", in: string) as? NSFont)
        #expect(header.fontDescriptor.symbolicTraits.contains(.bold))
        #expect(!body.fontDescriptor.symbolicTraits.contains(.bold))
    }

}

// MARK: - Helpers

extension PullRequestMarkdownTests {
    /// 文字第一次出现处的属性。
    private static func attribute(
        _ key: NSAttributedString.Key,
        of text: String,
        in string: NSAttributedString
    ) -> Any? {
        guard let range = string.string.range(of: text) else {
            return nil
        }

        let location = NSRange(range, in: string.string).location
        return string.attribute(key, at: location, effectiveRange: nil)
    }

    /// 文字第一次出现处的段落样式。
    private static func style(of text: String, in string: NSAttributedString) throws -> NSParagraphStyle {
        try #require(attribute(.paragraphStyle, of: text, in: string) as? NSParagraphStyle)
    }

    /// 给定位置的段落样式。
    private static func style(at location: Int, in string: NSAttributedString) throws -> NSParagraphStyle {
        try #require(string.attribute(.paragraphStyle, at: location, effectiveRange: nil) as? NSParagraphStyle)
    }

}
