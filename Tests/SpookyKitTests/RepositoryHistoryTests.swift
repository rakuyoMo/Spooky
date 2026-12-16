import Foundation
import Testing

@testable import SpookyMacAdapters

/// 真实 Git 验证历史协议、分页、第一父补丁及图模型。
struct RepositoryHistoryTests {
    /// 空仓库不执行无界 log，固定根使翻页不受新提交影响；提交哈希的长度随对象格式变化。
    @Test("历史空仓库、Unicode、长标题、分页与动态哈希", arguments: ["sha1", "sha256"])
    func pagination(objectFormat: String) async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize(objectFormat: objectFormat)
        let history = RepositoryHistory(runner: fixture.runner)
        let refs = RepositoryReferences(runner: fixture.runner)

        #expect(try await history.page(roots: []).commits.isEmpty)
        #expect(try await refs.snapshot().references.isEmpty)

        // 作者名带 Unicode，标题很长，正文里有日志格式用到的分隔字符
        _ = try await fixture.runner.run(["config", "--local", "user.name", "李 café 🐈"])
        let subject = String(repeating: "长标题", count: 100)

        for index in 0 ..< 3 {
            _ = try await fixture.runner.run(
                ["commit", "--allow-empty", "-F", "-"],
                input: Data("\(subject) \(index)\n\n正文\u{1f}\u{1d}\n".utf8)
            )
        }

        let root = try await refs.resolve("HEAD")
        let first = try await history.page(roots: [root], limit: 2)

        #expect(first.commits.count == 2)
        #expect(first.hasMore)
        #expect(first.commits.first?.author == "李 café 🐈")
        #expect(first.commits.first?.subject == subject + " 2")
        #expect(first.commits.first?.body == "正文\u{1f}\u{1d}")
        #expect(first.commits.first?.id.count == (objectFormat == "sha1" ? 40 : 64))

        // 翻页前多出的新提交不影响以固定根读取的下一页
        _ = try await fixture.runner.run(["commit", "--allow-empty", "-m", "new"])
        let second = try await history.page(roots: [root], offset: 2, limit: 2)

        #expect(second.commits.count == 1)
        #expect(!second.hasMore)
        #expect(second.commits.first?.subject == subject + " 0")
        #expect(Set((first.commits + second.commits).map(\.id)).count == 3)
    }

    /// 非法协议不能被静默当作空列表。
    @Test("历史、引用和变更集的损坏格式拒绝")
    func malformed() throws {
        #expect(throws: RepositoryReadError.self) {
            try HistoryCommit.parse(Data("bad\0".utf8))
        }

        #expect(throws: RepositoryReadError.self) {
            try RepositoryReference.parse(Data("bad\0\n".utf8))
        }

        #expect(throws: RepositoryReadError.self) {
            try CommitFileChange.parse(Data("1\t2\tfile\0".utf8))
        }

        #expect(throws: RepositoryReadError.self) {
            try ReferenceDivergence.parse(Data("-1\t2".utf8))
        }

        #expect(throws: RepositoryReadError.self) {
            try RemoteReferenceUpdate.parseFetch(Data("* broken".utf8))
        }

        #expect(throws: RepositoryReadError.self) {
            try RemoteReferenceUpdate.parsePush(Data("! broken".utf8))
        }
    }

    /// 提取提交正文时兼容 LF 与 CRLF，去掉首行后的空行与纯空白正文，保留段落内空行与缩进。
    @Test("提交正文的换行、空行与缩进提取")
    func commitBody() {
        let oid = String(repeating: "a", count: 40)

        let makeCommit = { (message: String) in
            HistoryCommit(
                id: oid,
                tree: oid,
                parents: [],
                author: "Spooky",
                authorEmail: "spooky@example.invalid",
                authorDate: Date(timeIntervalSince1970: 0),
                committer: "Spooky",
                committerEmail: "spooky@example.invalid",
                commitDate: Date(timeIntervalSince1970: 0),
                message: message
            )
        }

        // 仅标题与末尾单独换行没有正文
        #expect(makeCommit("feat: only subject").body == nil)
        #expect(makeCommit("feat: trailing lf\n").body == nil)
        #expect(makeCommit("feat: trailing crlf\r\n").body == nil)

        // 纯空白正文返回 nil
        #expect(makeCommit("feat: blank body\n\n   \n\t \n").body == nil)

        // 标准空行分隔正文
        #expect(makeCommit("feat: title\n\nbody line\n").body == "body line")

        // 多段落正文保留段落间空行与行首缩进
        let multiParagraph = "feat: multi\n\n    indented line\n  sub\n\nsecond paragraph\n\n   \n"
        #expect(makeCommit(multiParagraph).body == "    indented line\n  sub\n\nsecond paragraph")

        // CRLF 换行兼容提取
        #expect(makeCommit("feat: crlf\r\n\r\nline one\r\n\r\nline two\r\n").body == "line one\n\nline two")
    }
}
