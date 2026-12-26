import AppKit
import SpookyDomain
import SwiftUI
import Testing

@testable import Spooky

// MARK: - PullRequestMarkdownTests

/// 评论与描述的正文按完整的 Markdown 显示：各种块与行内格式的字体、颜色、框与间距。
struct PullRequestMarkdownTests {
    /// 统一验证块级换行、HTML、分隔线、列表表格、Alerts、折叠块、数学公式、行内扩展、托管上下文链接及代码块着色渲染。
    @Test("Markdown 块级、行内、上下文引用与代码块渲染")
    @MainActor
    func markdownRendering() async throws {
        try Self.verifyLineBreaks()
        try Self.verifyListsAndTable()
        try Self.verifyAlertsDetailsMathBlockAndToc()
        try Self.verifyRichInlineElementsAndFootnotes()
        try Self.verifyContextAutolinksAndSanitization()
        try await Self.verifyMarkdownCodeBlockHighlightingAndDiffBackground()
    }
}

// MARK: - Steps

extension PullRequestMarkdownTests {
    /// 不带空行的几行在原文里是同一段，显示时仍按行断开，行与行之间不留段落间距。
    /// `<div>` 容器块与 `---` 分隔线支持渲染，行内 HTML 只去掉标签。
    private static func verifyLineBreaks() throws {
        let string = PullRequestMarkdown.convert("one\ntwo  \nthree\n\nnext")

        #expect(string.string == "one\ntwo\nthree\nnext")
        #expect(try Self.style(of: "one", in: string).paragraphSpacing == 0)
        #expect(try Self.style(of: "two", in: string).paragraphSpacing == 0)
        #expect(try Self.style(of: "three", in: string).paragraphSpacing == 12)
        #expect(try Self.style(of: "next", in: string).paragraphSpacing == 12)

        // 支持 `<div>` 容器块与分隔线渲染，行内 HTML 去掉标签并保留文本
        let html = PullRequestMarkdown.convert(
            "before\n\n<div>\nblock\n</div>\n\ntext <b>bold</b> <!-- note --> end\n\n---\n\nafter"
        )

        #expect(html.string == "before\nblock\ntext bold  end\n――――――――――――\nafter")
    }

    /// 有序列表、嵌套无序列表、GFM 任务列表与 GFM / HTML 表格的样式与单元格边框检查。
    private static func verifyListsAndTable() throws {
        let list = PullRequestMarkdown.convert(
            "3. three\n4. four\n   - nested\n\nafter\n\n- a\n- b"
        )

        #expect(list.string == "3. three\n4. four\n◦ nested\n\nafter\n• a\n• b")

        let taskList = PullRequestMarkdown.convert("- [ ] todo\n- [x] done")
        #expect(taskList.string == "☐ todo\n☑ done")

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

        // 任务列表 AST 与富文本渲染核对
        let taskDoc = MarkdownDocument.parse("- [ ] todo\n- [x] done")
        #expect(
            taskDoc.blocks == [
                .list(
                    ordered: false,
                    start: 1,
                    items: [
                        MarkdownListItem(checked: false, blocks: [.paragraph(align: nil, content: [.text("todo")])]),
                        MarkdownListItem(checked: true, blocks: [.paragraph(align: nil, content: [.text("done")])]),
                    ]
                ),
            ]
        )

        // GFM 表格与 HTML 表格都渲染为 `NSTextTableBlock`
        let string = PullRequestMarkdown.convert("| Name | Size |\n|:--|--:|\n| one | |\n| two | 2 |\n\nafter")
        #expect(string.string == "Name\nSize\none\n\ntwo\n2\n\nafter")

        let cells = try ["Name", "Size", "one", "two", "2"].map { name in
            try #require(Self.style(of: name, in: string).textBlocks.last as? NSTextTableBlock)
        }

        #expect(cells.allSatisfy { $0.table === cells[0].table })
        #expect(cells[0].table.numberOfColumns == 2)
        #expect(cells.map(\.startingRow) == [0, 0, 1, 2, 2])
        #expect(cells.map(\.startingColumn) == [0, 1, 0, 0, 1])

        let edges: [NSRectEdge] = [.minX, .minY, .maxX, .maxY]
        #expect(edges.map { cells[0].width(for: .border, edge: $0) } == [1, 1, 1, 1])
        #expect(edges.map { cells[1].width(for: .border, edge: $0) } == [0, 1, 1, 1])
        #expect(edges.map { cells[2].width(for: .border, edge: $0) } == [1, 0, 1, 1])
        #expect(edges.map { cells[4].width(for: .border, edge: $0) } == [0, 0, 1, 1])

        let location = "Name\nSize\none\n".utf16.count
        let empty = try #require(Self.style(at: location, in: string).textBlocks.last as? NSTextTableBlock)
        #expect(empty.startingRow == 1 && empty.startingColumn == 1)

        #expect(try Self.style(of: "Name", in: string).alignment == .left)
        #expect(try Self.style(of: "Size", in: string).alignment == .right)

        let htmlTable = PullRequestMarkdown.convert(
            "<table><thead><tr><th>ColA</th><th>ColB</th></tr></thead><tbody><tr><td>ValA</td><td>ValB</td></tr></tbody></table>"
        )

        let htmlHeader = try #require(Self.style(of: "ColA", in: htmlTable).textBlocks.last as? NSTextTableBlock)
        #expect(htmlHeader.table.numberOfColumns == 2)

        let headerFont = try #require(Self.attribute(.font, of: "ColA", in: htmlTable) as? NSFont)
        let bodyFont = try #require(Self.attribute(.font, of: "ValA", in: htmlTable) as? NSFont)
        #expect(headerFont.fontDescriptor.symbolicTraits.contains(.bold))
        #expect(!bodyFont.fontDescriptor.symbolicTraits.contains(.bold))
    }

    /// 核对 5 种 GFM Alerts、`<details><summary>` 折叠块、数学公式块及 GitLab `[[_TOC_]]`。
    private static func verifyAlertsDetailsMathBlockAndToc() throws {
        let markdown = """
            [[_TOC_]]

            # Heading One

            > [!NOTE]
            > note body

            > [!TIP]
            > tip body

            > [!IMPORTANT]
            > important body

            > [!WARNING]
            > warning body

            > [!CAUTION]
            > caution body

            <details open>
            <summary>Expanded Title</summary>

            Opened detail

            </details>

            <details>
            <summary>Collapsed Title</summary>

            Hidden detail

            </details>

            $$
            \\sum_{i=1}^{n} x_i
            $$
            """

        let document = MarkdownDocument.parse(markdown)

        let alertKinds = document.blocks.compactMap { block -> MarkdownAlertKind? in
            if case .alert(let kind, _) = block {
                return kind
            }

            return nil
        }

        #expect(alertKinds == [.note, .tip, .important, .warning, .caution])

        let attributed = PullRequestMarkdown.convert(markdown)
        let output = attributed.string

        // TOC 标题与目录条目均保留
        #expect(output.contains(AppLocalization.text("pullRequests.markdown.toc")))
        #expect(output.contains("• Heading One"))

        // 5 种 Alert 标题、左侧 4 pt 语义色条与底色
        let alertChecks: [(String, NSColor)] = [
            ("pullRequests.markdown.alert.note", .systemBlue),
            ("pullRequests.markdown.alert.tip", .systemGreen),
            ("pullRequests.markdown.alert.important", .systemPurple),
            ("pullRequests.markdown.alert.warning", .systemOrange),
            ("pullRequests.markdown.alert.caution", .systemRed),
        ]

        for (key, expectedColor) in alertChecks {
            let title = AppLocalization.text(key)
            let block = try #require(Self.style(of: title, in: attributed).textBlocks.last)
            #expect(block.width(for: .border, edge: .minX) == 4)
            #expect(block.borderColor(for: .minX) == expectedColor)
        }

        // 折叠块展开/收起前缀与缩进
        #expect(output.contains("▾ Expanded Title"))
        #expect(output.contains("▸ Collapsed Title"))
        #expect(try Self.style(of: "Opened detail", in: attributed).headIndent == 8)

        // 块级数学公式使用居中的衬线斜体与 Unicode 美化结果
        #expect(output.contains("∑"))
        #expect(try Self.style(of: "∑", in: attributed).alignment == .center)
        let mathFont = try #require(Self.attribute(.font, of: "∑", in: attributed) as? NSFont)
        #expect(mathFont.fontDescriptor.symbolicTraits.contains(.italic))
    }

    /// 核对行内数学、Emoji 短码、颜色芯片、`<kbd>`、上下标、下划线、高亮及脚注。
    private static func verifyRichInlineElementsAndFootnotes() throws {
        let markdown = """
            Emoji :rocket: color `#112233` key <kbd>⌘K</kbd> math $x^2$ sub ~0~ sup ^2^ <u>under</u> <mark>hi</mark>[^fn1]

            [^fn1]: Footnote body
            """

        let attributed = PullRequestMarkdown.convert(markdown)
        let text = attributed.string

        #expect(text.contains("🚀"))
        #expect(text.contains("[1]"))
        #expect(text.contains(AppLocalization.text("pullRequests.markdown.footnotes")))
        #expect(text.contains("1. Footnote body"))

        // 颜色芯片在 `#112233` 后生成带图片的 `NSTextAttachment`
        let chipRange = try #require(text.range(of: "#112233\u{2009}"))
        let attachmentLocation = NSRange(chipRange, in: text).upperBound
        let attachment = try #require(attributed.attribute(
            .attachment,
            at: attachmentLocation,
            effectiveRange: nil
        ) as? NSTextAttachment)
        #expect(attachment.image != nil)

        // `<kbd>` 与 `<mark>` 均带有背景色属性，`<u>` 带有下划线属性
        #expect(Self.attribute(.backgroundColor, of: "⌘K", in: attributed) != nil)
        #expect(Self.attribute(.backgroundColor, of: "hi", in: attributed) != nil)
        #expect(Self.attribute(.underlineStyle, of: "under", in: attributed) as? Int == NSUnderlineStyle.single.rawValue)

        // 上标与下标具有相反方向的基线偏移
        let supOffset = try #require(Self.attribute(.baselineOffset, of: "2", in: attributed, after: "sup ") as? CGFloat)
        let subOffset = try #require(Self.attribute(.baselineOffset, of: "0", in: attributed, after: "sub ") as? CGFloat)
        #expect(supOffset > 0 && subOffset < 0)

        // 行内数学公式美化为 Unicode 且采用斜体字形
        #expect(text.contains("x²"))
        let inlineMathFont = try #require(Self.attribute(.font, of: "x²", in: attributed) as? NSFont)
        #expect(inlineMathFont.fontDescriptor.symbolicTraits.contains(.italic))
    }

    /// 核对 `PullRequestMarkdown.context(for:)` 的 GitHub / GitLab 自动引用链接与危险脚本清洗。
    private static func verifyContextAutolinksAndSanitization() throws {
        let githubInstance = HostingInstance.github
        let githubPR = Self.pullRequest(instance: githubInstance, project: "owner/repo")
        let githubContext = PullRequestMarkdown.context(for: githubPR)

        #expect(githubContext == MarkdownContext(instance: .github, project: "owner/repo"))

        let githubString = PullRequestMarkdown.convert(
            "Fix #123 by @alice\n\n<script>alert('xss')</script>\n\n[bad](javascript:alert(1))",
            context: githubContext
        )

        let ghIssueURL = try #require(Self.attribute(.link, of: "#123", in: githubString) as? URL)
        let ghUserURL = try #require(Self.attribute(.link, of: "@alice", in: githubString) as? URL)
        #expect(ghIssueURL.absoluteString == "https://github.com/owner/repo/issues/123")
        #expect(ghUserURL.absoluteString == "https://github.com/alice")
        #expect(!githubString.string.contains("alert('xss')"))
        #expect(Self.attribute(.link, of: "bad", in: githubString) == nil)

        // GitLab 上下文支持 `#123` Issue、`!123` MR 与 `@user` 自动链接
        let gitlabInstance = try #require(HostingInstance.gitlab(address: "https://gitlab.example.com"))
        let gitlabPR = Self.pullRequest(instance: gitlabInstance, project: "group/project")
        let gitlabContext = PullRequestMarkdown.context(for: gitlabPR)

        #expect(gitlabContext == MarkdownContext(instance: gitlabInstance, project: "group/project"))

        let gitlabString = PullRequestMarkdown.convert(
            "See #123 and !456 with @bob",
            context: gitlabContext
        )

        let glIssueURL = try #require(Self.attribute(.link, of: "#123", in: gitlabString) as? URL)
        let glMRURL = try #require(Self.attribute(.link, of: "!456", in: gitlabString) as? URL)
        let glUserURL = try #require(Self.attribute(.link, of: "@bob", in: gitlabString) as? URL)
        #expect(glIssueURL.absoluteString == "https://gitlab.example.com/group/project/-/issues/123")
        #expect(glMRURL.absoluteString == "https://gitlab.example.com/group/project/-/merge_requests/456")
        #expect(glUserURL.absoluteString == "https://gitlab.example.com/bob")
    }

    /// 验证 Swift 与 `diff` 代码块的语法着色片段、富文本渲染、增删行底色以及 `NSHostingView` 排版渲染。
    @MainActor
    private static func verifyMarkdownCodeBlockHighlightingAndDiffBackground() async throws {
        _ = NSApplication.shared

        let theme = TextTheme.builtin[0]
        let style = TextStyle(theme: theme, tabWidth: 4, showsInvisibles: false)

        // 验证 Swift 代码块语法着色及 `TextLineRenderer` 渲染属性
        let swiftCode = "let value = 1"
        let swiftSpans = await PullRequestMarkdownCodeBlockView.highlightedSpans(for: swiftCode, language: "swift")
        let swiftLineSpans = try #require(swiftSpans.first)
        #expect(swiftLineSpans.first == SyntaxSpan(length: 3, style: .keyword))
        #expect(swiftLineSpans.contains { $0.style == .number })

        let renderedSwift = TextLineRenderer.attributed(swiftCode, spans: swiftLineSpans, style: style)
        let keywordRun = try #require(renderedSwift.runs.first {
            String(renderedSwift[$0.range].characters) == "let"
        })
        #expect(keywordRun.foregroundColor == style.color("keyword"))

        // 验证 Swift 代码块视图在 `NSHostingView` 中可正常排版渲染
        let swiftView = PullRequestMarkdownCodeBlockView(language: "swift", code: "\(swiftCode)\n")
        let swiftHost = NSHostingView(rootView: swiftView)
        swiftHost.frame = NSRect(x: 0, y: 0, width: 600, height: 200)
        swiftHost.layoutSubtreeIfNeeded()
        #expect(swiftHost.fittingSize.height > 0)

        // 验证 `diff` 代码块语法着色以及新增、删除、区块头与文件头行底色规则
        let diffBody = "@@ -1,2 +1,2 @@\n-let old = 1\n+let new = 2"
        let diffSpans = await PullRequestMarkdownCodeBlockView.highlightedSpans(for: diffBody, language: "diff")
        #expect(diffSpans.count == 3)

        let diffView = PullRequestMarkdownCodeBlockView(language: "diff", code: "\(diffBody)\n")
        let diffHost = NSHostingView(rootView: diffView)
        diffHost.frame = NSRect(x: 0, y: 0, width: 600, height: 200)
        diffHost.layoutSubtreeIfNeeded()
        #expect(diffHost.fittingSize.height > 0)

        #expect(PullRequestMarkdownCodeBlockView.isDiffLanguage("diff"))
        #expect(PullRequestMarkdownCodeBlockView.isDiffLanguage("patch"))
        #expect(
            PullRequestMarkdownCodeBlockView.diffBackground(for: "+let new = 2", isDiff: true, theme: theme)
                == theme.colors["added"]?.calibratedColor
        )
        #expect(
            PullRequestMarkdownCodeBlockView.diffBackground(for: "-let old = 1", isDiff: true, theme: theme)
                == theme.colors["deleted"]?.calibratedColor
        )
        #expect(
            PullRequestMarkdownCodeBlockView.diffBackground(for: "@@ -1,2 +1,2 @@", isDiff: true, theme: theme)
                == theme.colors["modified"]?.calibratedColor.opacity(0.5)
        )
        #expect(PullRequestMarkdownCodeBlockView.diffBackground(for: "+++ b/a.swift", isDiff: true, theme: theme) == .clear)
        #expect(PullRequestMarkdownCodeBlockView.diffBackground(for: "--- a/a.swift", isDiff: true, theme: theme) == .clear)
    }
}

// MARK: - Helpers

extension PullRequestMarkdownTests {
    /// 文字第一次出现处的属性；可选限制仅从指定锚点文本之后匹配。
    private static func attribute(
        _ key: NSAttributedString.Key,
        of text: String,
        in string: NSAttributedString,
        after anchor: String? = nil
    ) -> Any? {
        let full = string.string
        let searchStart: String.Index =
            if let anchor, let anchorRange = full.range(of: anchor) {
                anchorRange.upperBound
            } else {
                full.startIndex
            }

        guard let range = full.range(of: text, range: searchStart ..< full.endIndex) else {
            return nil
        }

        let location = NSRange(range, in: full).location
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

    /// 构造用于生成 `MarkdownContext` 的最小化请求模型。
    private static func pullRequest(instance: HostingInstance, project: String) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: instance, project: project, number: 1),
            title: "t",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "alice", name: nil),
            createdAt: .distantPast,
            updatedAt: .distantPast,
            source: PullRequestBranch(project: project, branch: "feat", sha: "aaa"),
            target: PullRequestBranch(project: project, branch: "main", sha: "bbb")
        )
    }
}
