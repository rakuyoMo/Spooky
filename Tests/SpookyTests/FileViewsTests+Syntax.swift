import AppKit
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky

extension FileViewsTests {
    /// 只读 Diff 等待两侧全文，首个可读的正文已带语法色。
    @Test("只读 Diff 的正文等着色完成再显示")
    func readOnlyDiffStartsColored() async throws {
        let patch = Data("""
            diff --git a/file.swift b/file.swift
            --- a/file.swift
            +++ b/file.swift
            @@ -1 +1 @@
            -let old = 0
            +let new = 1

            """.utf8)

        let diff = try RepositoryDiff(patch: patch)
        let result = CommitDiff(byteCount: patch.count, diff: diff, onlyWhitespaceChanges: false)

        let (requests, started) = AsyncStream<Void>.makeStream()
        let (replies, reply) = AsyncStream<CommitDiff>.makeStream()
        defer { reply.finish() }

        // 只让可见补丁先到，合成全文的额外读取等测试放行。
        let source = CommitFileDiffSource(
            commit: "test-commit",
            file: CommitFileChange(
                path: "file.swift",
                originalPath: nil,
                status: "M",
                additions: 1,
                deletions: 1
            ),
            fullDiffLoader: { _, _ in
                started.yield(())
                return await replies.first { _ in true }
            },
            imageLoader: { _ in (nil, nil) }
        )

        let host = NSHostingView(rootView: ReadOnlyFileDiffView(result: result, source: source) { })
        host.frame = NSRect(x: 0, y: 0, width: 700, height: 500)
        host.layoutSubtreeIfNeeded()

        var pending = requests.makeAsyncIterator()
        _ = await pending.next()

        let helper = DiffHeaderTests()
        #expect(helper.descendants(DiffHunkTextContainer.self, in: host).isEmpty)

        reply.yield(result)

        await until {
            host.layoutSubtreeIfNeeded()
            return helper.descendants(DiffHunkTextContainer.self, in: host).first?.content != nil
        }

        let container = try #require(helper.descendants(DiffHunkTextContainer.self, in: host).first)
        let row = try #require(container.content?.rows.first { $0.line?.prefix == 43 })

        let color = container.document.textStorage?.attribute(
            .foregroundColor,
            at: row.range.location,
            effectiveRange: nil
        )

        #expect(color as? NSColor == container.style?.theme.colors["keyword"]?.calibratedNSColor)
    }

    /// 原文首个可见正文应用语法色，换到纯文本后仍能显示并复制字节对应的源串。
    @Test("文件原文首次渲染带语法色，纯文本正常显示")
    func rawFileStartsColored() async throws {
        let theme = TextTheme.builtin[0]
        let code = "let value = 1"
        let host = NSHostingView(rootView: FileTextView(
            contentID: "code",
            path: "file.swift",
            lines: [code],
            source: code,
            theme: theme
        ))
        host.frame = NSRect(x: 0, y: 0, width: 700, height: 500)
        host.layoutSubtreeIfNeeded()

        let helper = DiffHeaderTests()
        let document = try #require(helper.descendants(FileTextDocumentView.self, in: host).first)
        await until {
            host.layoutSubtreeIfNeeded()
            return !document.isHidden && document.string == code
        }

        let color = document.textStorage?.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? NSColor
        #expect(color == theme.colors["keyword"]?.calibratedNSColor)

        // 不识别语法也要结束准备，按正文色显示并保留复制内容。
        let plain = "just text"
        host.rootView = FileTextView(contentID: "plain", path: "file.txt", lines: [plain], source: plain, theme: theme)
        await until {
            host.layoutSubtreeIfNeeded()
            return !document.isHidden && document.string == plain
        }

        #expect(document.copiedText(in: NSRange(location: 0, length: plain.utf16.count)) == plain)
    }
}
