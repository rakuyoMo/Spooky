import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing

@testable import Spooky

// MARK: - SyntaxHighlighterTests

/// App 层语法着色桥接与渲染契约：Diff 两侧全文识别与跨块截断、未知路径探测及主题颜色、回退与粗斜体渲染。
struct SyntaxHighlighterTests {
    /// 删除行取旧版的片段，新增与上下文行取新版；两侧分别识别语言，未知路径读取全文参与判断，二进制与纯文本不着色。
    @Test("Diff 两侧全文识别与跨块注释截断")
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

        #expect(DiffSyntax.mayColor(diff, oldPath: "a.swift", newPath: "a.swift"))
        #expect(!DiffSyntax.mayColor(diff, oldPath: "notes.txt", newPath: "notes.txt"))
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
        #expect(!DiffSyntax.mayColor(binary, oldPath: "a", newPath: "a"))
    }

    /// 主题设置预览的补丁着色与 `TextLineRenderer.rendered` 共同核对主题色、缺失颜色回退及粗斜体字形。
    @Test("主题预览着色、缺失颜色回退与粗斜体渲染")
    @MainActor
    func themePreviewAndRenderer() async throws {
        _ = NSApplication.shared

        let previewHunk = try #require(ThemesSettingsView.previewHunk())
        let previewSyntax = try #require(await ThemesSettingsView.previewSyntax())

        // 预览补丁覆盖关键字、字符串插值、正则与注释等语义片段
        let addedLine = try #require(previewHunk.lines.first { $0.prefix == 43 })
        let addedSpans = try #require(previewSyntax.spans(for: addedLine))
        #expect(addedSpans.contains { $0.style == .keyword })

        // 构造缺失新增语法键但包含粗斜体字形配置的主题，验证颜色回退与行内意图渲染
        var theme = TextTheme.builtin[0]
        theme.colors.removeValue(forKey: "type")
        theme.colors.removeValue(forKey: "interpolation")
        theme.fontStyles[SyntaxStyle.keyword.rawValue] = TextTheme.FontStyle(bold: true, italic: false)
        theme.fontStyles[SyntaxStyle.comment.rawValue] = TextTheme.FontStyle(bold: false, italic: true)

        let style = TextStyle(theme: theme, tabWidth: 4, showsInvisibles: false)
        #expect(style.color("type") == style.color("keyword"))
        #expect(style.color("interpolation") == style.color("string"))

        let line = "let count: Int = 1 // note"
        let spans = await SyntaxHighlighter.highlight(line, as: "swift")
        let lineSpans = try #require(spans.first)
        let rendered = TextLineRenderer.rendered(line, spans: lineSpans, style: style)

        let keywordRun = try #require(rendered.attributed.runs.first {
            String(rendered.attributed[$0.range].characters) == "let"
        })
        #expect(keywordRun.foregroundColor == style.color("keyword"))
        #expect(keywordRun.inlinePresentationIntent == .stronglyEmphasized)

        let commentRun = try #require(rendered.attributed.runs.first {
            String(rendered.attributed[$0.range].characters).contains("note")
        })
        #expect(commentRun.foregroundColor == style.color("comment"))
        #expect(commentRun.inlinePresentationIntent == .emphasized)

        // 校验显式回退键（如 `.type`）在渲染器中落回主题的 `keyword` 色
        let fallbackRendered = TextLineRenderer.rendered(
            "Int",
            spans: [SyntaxSpan(length: 3, style: .type)],
            style: style
        )
        let typeRun = try #require(fallbackRendered.attributed.runs.first)
        #expect(typeRun.foregroundColor == style.color("keyword"))
    }

    /// 未知路径的 Diff 按全文识别语言；一侧是纯文本扩展名、另一侧可着色时仍着色。
    private func expectUnknownPath() async throws {
        let content = "FROM node:22\nWORKDIR /app\nCOPY . .\nRUN npm install\nCMD [\"node\", \"index.js\"]"

        let patch = "diff --git a/build b/build\nnew file mode 100644\n--- /dev/null\n+++ b/build\n@@ -0,0 +1,5 @@\n"
            + content.components(separatedBy: "\n").map { "+" + $0 + "\n" }.joined()

        let diff = try RepositoryDiff(patch: Data(patch.utf8))
        let syntax = try #require(await DiffSyntax.make(from: diff, oldPath: "build", newPath: "build"))

        #expect(DiffSyntax.mayColor(diff, oldPath: "build", newPath: "build"))
        #expect(syntax.new.first?.first == SyntaxSpan(length: 4, style: .keyword))
        #expect(!DiffSyntax.mayColor(diff, oldPath: "build.txt", newPath: "build.txt"))
        #expect(DiffSyntax.mayColor(diff, oldPath: "build.txt", newPath: "build.h"))
    }
}
