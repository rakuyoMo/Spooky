import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - DiffSideBySideRowTests

/// 两栏视图按排对齐两侧：排错一格，成对的修改行就不在同一排，行选择也会落到别的补丁行上。
struct DiffSideBySideRowTests {
    /// 从生产解析器得到一个块。
    private static func hunk(_ body: String) throws -> DiffHunk {
        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n" + body
        return try #require(RepositoryDiff(patch: Data(patch.utf8)).files.first?.hunks.first)
    }

    /// 一个块排出的各排。
    private static func rows(_ body: String) throws -> [DiffSideBySideRow] {
        DiffSideBySideRow.rows(in: try hunk(body))
    }

    /// 每排写成 “左格 | 右格”，一格是行号加原文，空白格什么都不写。
    private static func text(_ rows: [DiffSideBySideRow]) -> [String] {
        rows.map { row in
            [row.old, row.new]
                .map { cell in
                    cell.map { $0.line.numbers.joined() + " " + $0.line.source } ?? ""
                }
                .joined(separator: " | ")
        }
    }

    /// 一个块里的两段改动各自配对，较短的一侧用空白格补齐；纯新增、纯删除的块一侧全是空白格；
    /// 无换行提示排在所属行的下一排并留在那一侧；配对与行内高亮比较的行对一致。
    @Test("两栏的行配对、空白格、无换行提示与单栏位置")
    func pairing() throws {
        // 两段改动：前一段删除多一行，后一段新增多两行
        let mixed = try Self.rows("@@ -1,6 +1,7 @@\n a\n-b1\n-b2\n+B1\n c\n-d\n+D1\n+D2\n+D3\n e\n")

        #expect(Self.text(mixed) == [
            "1 a | 1 a",
            "-2 b1 | +2 B1",
            "-3 b2 | ",
            "4 c | 3 c",
            "-5 d | +4 D1",
            " | +5 D2",
            " | +6 D3",
            "6 e | 7 e",
        ])

        #expect(mixed.map { $0.old?.position } == [0, 1, 2, 4, 5, nil, nil, 9])
        #expect(mixed.map { $0.new?.position } == [0, 3, nil, 4, 6, 7, 8, 9])

        // 纯新增与纯删除
        #expect(Self.text(try Self.rows("@@ -0,0 +1,2 @@\n+a\n+b\n")) == [" | +1 a", " | +2 b"])
        #expect(Self.text(try Self.rows("@@ -1,2 +0,0 @@\n-a\n-b\n")) == ["-1 a | ", "-2 b | "])

        // 只有旧版末行没有换行：提示留在左栏，右栏对着空白格，并指向所属的删除行
        let notice = try Self.rows("@@ -1,2 +1,2 @@\n a\n-old\n\\ No newline at end of file\n+new\n")

        #expect(Self.text(notice) == ["1 a | 1 a", "-2 old | +2 new", "  No newline at end of file | "])
        #expect(try #require(notice[2].old).line.isNotice)
        #expect(notice[2].old?.line.lineID == notice[1].old?.line.lineID)
        #expect(notice[2].old?.position == 2)

        // 上下文末行没有换行：提示在两栏各出现一次
        let context = try Self.rows("@@ -1,2 +1,2 @@\n-a\n+b\n last\n\\ No newline at end of file\n")

        #expect(Self.text(context).last == "  No newline at end of file |   No newline at end of file")
        #expect(context.last?.old?.position == 3)
        #expect(context.last?.new?.position == 3)

        // 行内高亮比较的每一对行落在同一排
        let paired = try Self.hunk("@@ -1,2 +1,2 @@\n-let a = 1\n-let b = 2\n+let a = 10\n+let b = 20\n")
        let highlighted = Set(InlineDiff.ranges(in: paired).keys)

        for row in DiffSideBySideRow.rows(in: paired) {
            let old = try #require(row.old?.line)
            let new = try #require(row.new?.line)

            #expect(highlighted.isSuperset(of: [old.lineID, new.lineID]))
            #expect(old.source.dropLast() == new.source.dropLast(2))
        }
    }
}
