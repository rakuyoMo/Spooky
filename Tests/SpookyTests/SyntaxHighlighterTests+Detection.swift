import Foundation
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Detection

extension SyntaxHighlighterTests {

    /// 删除行取旧版的片段，新增与上下文行取新版；两侧分别识别语言，未知路径读取全文参与判断，二进制与纯文本不着色。
    @Test("Diff 两侧全文的着色")
    func diffSyntax() async throws {
        let patch = """
            diff --git a/a.swift b/a.swift
            index 1111111..2222222 100644
            --- a/a.swift
            +++ b/a.swift
            @@ -1,2 +1,2 @@
            -/* old
            +let new = 1
             end */

            """

        let diff = try RepositoryDiff(patch: Data(patch.utf8))
        let syntax = try #require(await DiffSyntax.make(from: diff, oldPath: "a.swift", newPath: "a.swift"))
        let lines = try #require(diff.files.first?.hunks.first?.lines)

        #expect(await DiffSyntax.mayColor(diff, oldPath: "a.swift", newPath: "a.swift"))
        #expect(!(await DiffSyntax.mayColor(diff, oldPath: "notes.txt", newPath: "notes.txt")))
        #expect(syntax.spans(for: lines[0]) == [SyntaxSpan(length: 6, style: .comment)])
        #expect(syntax.spans(for: lines[1])?.first == SyntaxSpan(length: 3, style: .keyword))

        // 新版里 “end */” 不在注释里
        let context = try #require(syntax.spans(for: lines[2]))
        #expect(!context.contains { $0.style == .comment })

        try await expectUnknownPath()

        // 删除 Objective-C 标记后，新侧单独按 C++ 识别，不沿用旧侧语言
        let header = "diff --git a/a.h b/a.h\n--- a/a.h\n+++ b/a.h\n@@ -1,2 +1 @@\n-@class X;\n namespace a {}\n"
        let headerDiff = try RepositoryDiff(patch: Data(header.utf8))
        let headerSyntax = try #require(await DiffSyntax.make(from: headerDiff, oldPath: "a.h", newPath: "a.h"))
        #expect(!headerSyntax.old[1].contains { $0.style == .keyword })
        #expect(headerSyntax.new[0].first == SyntaxSpan(length: 9, style: .keyword))

        let binary = try RepositoryDiff(patch: Data("diff --git a/a b/a\nBinary files a/a and b/a differ\n".utf8))
        #expect(!(await DiffSyntax.mayColor(binary, oldPath: "a", newPath: "a")))
    }

    /// 未知路径的 Diff 按全文识别语言；一侧是纯文本扩展名、另一侧可着色时仍着色。
    private func expectUnknownPath() async throws {
        let content = "FROM node:22\nWORKDIR /app\nCOPY . .\nRUN npm install\nCMD [\"node\", \"index.js\"]"

        let patch = "diff --git a/build b/build\nnew file mode 100644\n--- /dev/null\n+++ b/build\n@@ -0,0 +1,5 @@\n"
            + content.components(separatedBy: "\n").map { "+" + $0 + "\n" }.joined()

        let diff = try RepositoryDiff(patch: Data(patch.utf8))
        let syntax = try #require(await DiffSyntax.make(from: diff, oldPath: "build", newPath: "build"))

        #expect(await DiffSyntax.mayColor(diff, oldPath: "build", newPath: "build"))
        #expect(syntax.new.first?.first == SyntaxSpan(length: 4, style: .keyword))
        #expect(!(await DiffSyntax.mayColor(diff, oldPath: "build.txt", newPath: "build.txt")))
        #expect(await DiffSyntax.mayColor(diff, oldPath: "build.txt", newPath: "build.h"))
    }
}
