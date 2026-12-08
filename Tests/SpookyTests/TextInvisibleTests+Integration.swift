import AppKit
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

extension TextInvisibleTests {
    /// 逐行追溯协议补齐的 LF 不能成为原文件的行尾；两种正文都使用同一 blob。
    @Test("真实 blob 与 Blame 共用末行信息")
    func blame() async throws {
        let fixture = try await UndoSessionTests.Fixture()
        defer { fixture.remove() }

        let views = RepositoryFileViews(runner: fixture.runner)

        // 空文件、无 LF 末行、CRLF 与混合行尾依次提交到同一文件
        for sample in ["", "a", "a\r\n", "a\r\nb\n\rc"] {
            try fixture.write(sample)
            _ = try await fixture.runner.run(["add", "--all"])
            _ = try await fixture.runner.run(["commit", "-qm", "line endings"])

            let revision = try await fixture.head()
            let content = try await FileRevisionContent.load("a b.txt", at: revision, views: views)
            let blame = try await views.blame(content.path, at: revision)
            let blameLines = blame.lines.map(FileRevisionContent.displayLine)
            #expect(content.data == Data(sample.utf8))
            #expect(content.source == sample)
            #expect(blameLines == content.lines)

            let identities = try [content.lines, blameLines].map { lines in
                try markerIdentities(lines: lines, source: content.source)
            }

            #expect(identities[0] == identities[1])
        }
    }

    /// 用给定的显示行排出原文，返回标记所在的字符位置，并核对复制仍得到原串。
    private func markerIdentities(lines: [String], source: String) throws -> [Int] {
        let theme = TextTheme.builtin[0]
        let document = FileTextDocumentView.make()

        document.show(
            lines,
            source: source,
            style: FileTextStyle(theme: theme),
            rendering: TextStyle(theme: theme, tabWidth: 4, showsInvisibles: true),
            spans: nil
        )

        let manager = try #require(document.layoutManager as? TextInvisibleLayoutManager)
        manager.ensureLayout(for: try #require(document.textContainer))
        #expect(document.copiedText(in: NSRange(location: 0, length: document.string.utf16.count)) == source)
        return manager.markers(in: NSRange(location: 0, length: manager.numberOfGlyphs)).map(\.characterIndex)
    }
}
