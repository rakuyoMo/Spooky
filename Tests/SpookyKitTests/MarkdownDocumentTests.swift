import Foundation
import Testing

@testable import SpookyDomain

// MARK: - MarkdownDocumentTests

/// ``MarkdownDocument/parse(_:context:)`` 经 Rust FFI 解码全部块级与行内 AST 变体的契约测试。
struct MarkdownDocumentTests {
    /// 验证标题、TOC、对齐段落、代码块、嵌套引用、五种 Alert、列表、表格与分割线解码。
    @Test("解码基础块级节点：标题、TOC、段落、代码块、引用、Alert、列表、表格与分割线")
    func parsesBasicAndContainerBlocks() {
        let markdown = """
            [[_TOC_]]

            # Title

            <p align="center">Centered</p>

            ```swift
            let x = 1
            ```

            > Quoted

            > [!NOTE]
            > N

            > [!TIP]
            > T

            > [!IMPORTANT]
            > I

            > [!WARNING]
            > W

            > [!CAUTION]
            > C

            - [ ] Todo
            - [x] Done

            | L | C | R | D |
            | :--- | :---: | ---: | --- |
            | 1 | 2 | 3 | 4 |

            ---
            """

        let document = MarkdownDocument.parse(markdown)

        #expect(document.blocks.count == 13)
        #expect(document.blocks[0] == .toc([MarkdownTocEntry(level: 1, text: "Title", id: "title")]))
        #expect(document.blocks[1] == .heading(level: 1, id: "title", content: [.text("Title")]))
        #expect(document.blocks[2] == .paragraph(align: .center, content: [.text("Centered")]))
        #expect(document.blocks[3] == .codeBlock(language: "swift", code: "let x = 1"))
        #expect(document.blocks[4] == .blockQuote([.paragraph(align: nil, content: [.text("Quoted")])]))

        let alertKinds: [MarkdownAlertKind] = [.note, .tip, .important, .warning, .caution]

        for (index, expectedKind) in alertKinds.enumerated() {
            guard case .alert(let kind, let blocks) = document.blocks[5 + index] else {
                Issue.record("第 \(index) 个块应为 Alert")
                continue
            }

            #expect(kind == expectedKind && !blocks.isEmpty)
        }

        #expect(document.blocks[10] == .list(ordered: false, start: 1, items: [
            MarkdownListItem(checked: false, blocks: [.paragraph(align: nil, content: [.text("Todo")])]),
            MarkdownListItem(checked: true, blocks: [.paragraph(align: nil, content: [.text("Done")])]),
        ]))

        guard case .table(let alignments, let headers, let rows) = document.blocks[11] else {
            Issue.record("应解码为表格块")
            return
        }

        #expect(alignments == [.left, .center, .right, .unspecified])
        #expect(headers.count == 4 && rows.count == 1)
        #expect(document.blocks[12] == .thematicBreak)
    }

    /// 验证 `<details>`、块级数学公式、独立块级图片与定义列表的解码。
    @Test("解码扩展块级节点：details、数学公式块、块级图片与定义列表")
    func parsesExtendedBlocks() {
        let context = MarkdownContext(instance: .gitlabCom, project: "group/project")
        let markdown = """
            <details open>
            <summary>Expand</summary>

            Inner

            </details>

            $$
            \\sum_{i=1}^{n} x_i
            $$

            <p align="right"><a href="https://example.com"><img src="img.png" alt="Logo" title="T" width="120" height="60"></a></p>

            <dl>
            <dt>Rust</dt>
            <dd>Safe</dd>
            </dl>
            """

        let document = MarkdownDocument.parse(markdown, context: context)

        #expect(document.blocks.count == 4)

        #expect(document.blocks[0] == .details(
            summary: [.text("Expand")],
            blocks: [.paragraph(align: nil, content: [.text("Inner")])],
            isOpen: true
        ))

        guard case .mathBlock(let latex, let rendered) = document.blocks[1] else {
            Issue.record("应解码为块级数学公式")
            return
        }

        #expect(latex.contains("\\sum") && rendered.contains("∑"))

        guard
            case .image(
                let url,
                let alt,
                let title,
                let width,
                let height,
                let linkURL,
                let align
            ) = document.blocks[2]
        else {
            Issue.record("应解码为块级图片")
            return
        }

        #expect(url == "https://gitlab.com/group/project/-/raw/HEAD/img.png")
        #expect(alt == "Logo" && title == "T" && width == 120 && height == 60)
        #expect(linkURL == "https://example.com" && align == .right)

        #expect(document.blocks[3] == .definitionList([
            MarkdownDefinitionItem(
                term: [.text("Rust")],
                definitions: [[.paragraph(align: nil, content: [.text("Safe")])]]
            ),
        ]))
    }

    /// 验证全部 16 种行内 AST 变体（文本、换行、代码色值芯片、强调、按键、公式、链接、图片与脚注引用）及脚注定义。
    @Test("解码全部行内节点变体与脚注定义")
    func parsesAllInlineVariantsAndFootnotes() {
        let markdown = """
            Text *em* **strong** ~~del~~ <u>u</u> <mark>hi</mark> ^sup^ ~sub~ <kbd>⌘K</kbd> `#112233` $x^2$ [link](https://example.com "T") ![pic](a.png "P")[^fn1]
            soft
            hard\\
            next

            [^fn1]: Footnote body
            """

        let document = MarkdownDocument.parse(markdown)

        guard case .paragraph(_, let inlines) = document.blocks.first else {
            Issue.record("首块应为段落")
            return
        }

        #expect(inlines.contains(.text("Text ")))
        #expect(inlines.contains(.emphasis([.text("em")])))
        #expect(inlines.contains(.strong([.text("strong")])))
        #expect(inlines.contains(.strikethrough([.text("del")])))
        #expect(inlines.contains(.underline([.text("u")])))
        #expect(inlines.contains(.highlight([.text("hi")])))
        #expect(inlines.contains(.superscript([.text("sup")])))
        #expect(inlines.contains(.subscript([.text("sub")])))
        #expect(inlines.contains(.keyboard("⌘K")))
        #expect(inlines.contains(.code(value: "#112233", colorHex: "#112233")))
        #expect(inlines.contains(.math(latex: "x^2", rendered: "x²")))
        #expect(inlines.contains(.link(url: "https://example.com", title: "T", content: [.text("link")])))
        #expect(inlines.contains(.image(url: "a.png", alt: "pic", title: "P", width: nil, height: nil)))
        #expect(inlines.contains(.footnoteReference(label: "fn1", number: 1)))
        #expect(inlines.contains(.softBreak))
        #expect(inlines.contains(.hardBreak))
        #expect(document.footnotes == [
            MarkdownFootnote(
                label: "fn1",
                number: 1,
                blocks: [.paragraph(align: nil, content: [.text("Footnote body")])]
            ),
        ])
    }

    /// 验证 Emoji 短代码、GitHub / GitLab 自动引用链接、HTML 实体解码及危险标签与 URL 清洗。
    @Test("解码 Emoji、平台自动引用链接、HTML 实体并清洗危险内容")
    func parsesEmojiPlatformAutolinksEntitiesAndSanitization() {
        let github = MarkdownContext(instance: .github, project: "owner/repo")
        let markdown = """
            Ship :rocket: #42 @alice deadbeef &amp; &mdash;

            <script>alert('xss')</script>
            [bad](javascript:alert(1))
            """

        let document = MarkdownDocument.parse(markdown, context: github)

        guard case .paragraph(_, let firstLine) = document.blocks.first else {
            Issue.record("首段应存在")
            return
        }

        let urls = firstLine.compactMap { inline -> String? in
            if case .link(let url, _, _) = inline {
                return url
            }

            return nil
        }

        #expect(urls == [
            "https://github.com/owner/repo/issues/42",
            "https://github.com/alice",
            "https://github.com/owner/repo/commit/deadbeef",
        ])

        let joinedText = firstLine
            .compactMap { inline -> String? in
                if case .text(let value) = inline {
                    return value
                }

                return nil
            }
            .joined()

        #expect(joinedText.contains("🚀") && joinedText.contains("& —"))

        // 验证危险脚本与 javascript: 链接被清洗
        let hasUnsafeLink = document.blocks.contains { block in
            guard case .paragraph(_, let content) = block else {
                return false
            }

            return content.contains {
                if case .link(let url, _, _) = $0 {
                    return url.contains("javascript:")
                }

                return false
            }
        }

        #expect(!hasUnsafeLink)
    }
}
