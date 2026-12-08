import Foundation
import SwiftUI
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - SyntaxHighlighterTests

/// 语法着色必须识别出常见语言、识别失败时退回纯文本，且每行的片段与原文逐码元对齐，否则颜色会错位。
struct SyntaxHighlighterTests {

    /// 任何输入下片段长度之和都等于该行的 UTF-16 长度：多字节字符、HTML 实体、CRLF、未闭合的字符串与回退成纯文本的文件都不例外。
    @Test("片段按 UTF-16 码元覆盖整行")
    func spanCoverage() async throws {
        // 中文与表情占的码元数不同于字符数，后面的记号不错位
        let line = "let 名 = \"中文😀\"; let x = 1 // 注释 😀"
        let swift = try #require(await SyntaxHighlighter.highlight(line, as: "swift").first)
        #expect(styles(of: line, swift)["\"中文😀\""] == .string)
        #expect(styles(of: line, swift)["1"] == .number)
        #expect(styles(of: line, swift)["// 注释 😀"] == .comment)
        #expect(swift.reduce(0) { $0 + $1.length } == line.utf16.count)

        // highlight.js 写成实体的 `&`、`<`、`>` 与引号各还原成原文的一个码元
        let condition = "if (a < b && c > \"d\") { e = 'f' }"
        let javascript = try #require(await SyntaxHighlighter.highlight(condition, as: "javascript").first)
        #expect(styles(of: condition, javascript)["'f'"] == .string)
        #expect(javascript.reduce(0) { $0 + $1.length } == condition.utf16.count)

        // 同一段混杂文本交给不同语言
        let text = "a = \"未闭合 😀\r\n<b x='1'># ${HOME} `t` **s\n"
            + "[x](y) /* 1.5e3 */ 0x1F @attr\n\n\t- key: [v] & &amp;"

        for pathExtension in ["swift", "py", "html", "md", "sh", "yml"] {
            let detected = await SyntaxHighlighter.language(forPath: "file." + pathExtension, content: nil)
            let language = try #require(detected)
            await expectCoverage(text, as: language)
        }

        // JSON 中非法的工程文件记号让整份文件回退成纯文本，仍保留全部行与长度
        let project = "// !$*UTF8*$!\n{\n  archiveVersion = 1;\n  value = \"中文😀\";\n}"
        let language = try #require(await SyntaxHighlighter.language(forPath: "project.pbxproj", content: project))
        let spans = await SyntaxHighlighter.highlight(project, as: language)
        let lines = project.components(separatedBy: "\n")
        #expect(spans.count == lines.count)

        for (line, lineSpans) in zip(lines, spans) {
            #expect(lineSpans == [SyntaxSpan(length: line.utf16.count, style: nil)])
        }
    }

    /// 一种语言下每行都有片段，长度之和等于该行的 UTF-16 长度。
    private func expectCoverage(_ text: String, as language: String) async {
        let lines = text.components(separatedBy: "\n")
        let spans = await SyntaxHighlighter.highlight(text, as: language)
        #expect(spans.count == lines.count)

        for (line, lineSpans) in zip(lines, spans) {
            #expect(lineSpans.reduce(0) { $0 + $1.length } == line.utf16.count)
        }
    }
}

// MARK: - Helpers

extension SyntaxHighlighterTests {
    /// 把一行的片段还原成 “文字 → 类别”，只保留有类别的片段。
    func styles(of line: String, _ spans: [SyntaxSpan]) -> [String: SyntaxStyle] {
        let units = Array(line.utf16)
        var offset = 0
        var result: [String: SyntaxStyle] = [:]

        for span in spans {
            let end = min(units.count, offset + span.length)

            if let style = span.style {
                result[String(decoding: units[offset ..< end], as: UTF16.self)] = style
            }

            offset = end
        }

        return result
    }
}
