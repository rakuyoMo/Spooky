import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryHistoryTests

/// 历史服务 `RepositoryHistory` 的 FFI 往返烟雾、提交正文计算属性与 `RepositoryReadError` 错误映射。
struct RepositoryHistoryTests {
    /// 验证 `RepositoryHistory.page`、`changes` 与 `diff` 经 FFI 的正常往返与空根列表行为。
    @Test("RepositoryHistory FFI 往返：page、changes 与 diff")
    func ffiRoundTrip() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()

        let runner = fixture.runner
        let history = RepositoryHistory(runner: runner)

        #expect(try await history.page(roots: []).commits.isEmpty)

        try Data("line 1\n".utf8).write(to: fixture.directory.appending(path: "note.txt"))
        _ = try await runner.run(["add", "--", "note.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "initial commit"])

        let head = try await RepositoryReferences(runner: runner).resolve("HEAD")
        let page = try await history.page(roots: [head])
        let commit = try #require(page.commits.first)

        #expect(commit.id == head)
        #expect(commit.subject == "initial commit")

        let changes = try await history.changes(in: head)
        let change = try #require(changes.first)

        #expect(change.path == "note.txt")
        #expect(change.status == "A")

        let diff = try await history.diff(in: head, file: change)

        #expect(diff.diff?.files.count == 1)
        #expect(!(diff.diff?.files.first?.hunks.isEmpty ?? true))

        // 不存在的完整对象哈希触发真实 Git 报错并透传为 `GitError`。
        let missing = String(repeating: "0", count: 40)

        await #expect(throws: GitError.self) {
            try await history.page(roots: [missing])
        }
    }

    /// 验证 `HistoryCommit.parse`、`CommitFileChange.parse`、`RepositoryHistory.position`
    /// 与 `HistoryQuery.hasInvalidPattern` 的错误映射与正则校验桥接。
    @Test("历史解析、位置读取与正则校验错误映射")
    func malformed() throws {
        #expect(throws: RepositoryReadError.self) {
            try HistoryCommit.parse(Data("bad\0".utf8))
        }

        #expect(throws: RepositoryReadError.self) {
            try CommitFileChange.parse(Data("1\t2\tfile\0".utf8))
        }

        let first = String(repeating: "a", count: 40)

        #expect(throws: RepositoryReadError.malformedOutput("rev-list")) {
            try RepositoryHistory.position(
                of: first,
                in: Data("\(first)\nwarning: refname is ambiguous\n".utf8)
            )
        }

        #expect(!HistoryQuery(conditions: [.init(kind: .message, text: "a.c")]).hasInvalidPattern)
        #expect(HistoryQuery(conditions: [.init(kind: .message, text: "x[")]).hasInvalidPattern)
    }

    /// 提取提交标题与正文时兼容 LF 与 CRLF，去掉首行后的空行与纯空白正文，保留段落内空行与缩进。
    @Test("提交标题与正文的换行、空行与缩进提取")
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

        // 仅标题与末尾单独换行没有正文。
        #expect(makeCommit("feat: only subject").subject == "feat: only subject")
        #expect(makeCommit("feat: only subject").body == nil)
        #expect(makeCommit("feat: trailing lf\n").body == nil)
        #expect(makeCommit("feat: trailing crlf\r\n").body == nil)

        // 纯空白正文返回 nil。
        #expect(makeCommit("feat: blank body\n\n   \n\t \n").body == nil)

        // 标准空行分隔标题与正文。
        let standard = makeCommit("feat: title\n\nbody line\n")

        #expect(standard.subject == "feat: title")
        #expect(standard.body == "body line")

        // 多段落正文保留段落间空行与行首缩进。
        let multiParagraph = "feat: multi\n\n    indented line\n  sub\n\nsecond paragraph\n\n   \n"

        #expect(makeCommit(multiParagraph).body == "    indented line\n  sub\n\nsecond paragraph")

        // CRLF 换行兼容提取。
        #expect(makeCommit("feat: crlf\r\n\r\nline one\r\n\r\nline two\r\n").body == "line one\n\nline two")
    }

    /// 验证页内相邻提交身份字符串复用后，同作者、跨作者、空字段及非 ASCII 姓名均解码准确。
    @Test("HistoryCommit.parse 页内身份字符串复用一致性")
    func identityReuseDecoding() throws {
        let oid1 = String(repeating: "1", count: 40)
        let oid2 = String(repeating: "2", count: 40)
        let oid3 = String(repeating: "3", count: 40)
        let oid4 = String(repeating: "4", count: 40)
        let tree = String(repeating: "a", count: 40)

        // 依次覆盖：同作者长邮箱、同作者不同提交人、空作者复用提交人、非 ASCII 与多父提交。
        let raw = [
            "\(oid1)\0\(tree)\0\0Ada Lovelace Long Name\0ada.lovelace@example.invalid\01700000001\0Ada Lovelace Long Name\0ada.lovelace@example.invalid\01700000001\0First commit\0",
            "\(oid2)\0\(tree)\0\(oid1)\0Ada Lovelace Long Name\0ada.lovelace@example.invalid\01700000002\0Maintainer Bot\0bot@example.invalid\01700000002\0Second commit\0",
            "\(oid3)\0\(tree)\0\(oid2)\0\0empty.author@example.invalid\01700000003\0Maintainer Bot\0bot@example.invalid\01700000003\0Third commit\0",
            "\(oid4)\0\(tree)\0\(oid3) \(oid1)\0张小幽灵 UTF-8\0ghost@example.invalid\01700000004\0\0\01700000004\0Fourth commit\0",
        ].joined()

        let commits = try HistoryCommit.parse(Data(raw.utf8))
        #expect(commits.count == 4)

        #expect(commits[0].author == "Ada Lovelace Long Name")
        #expect(commits[0].authorEmail == "ada.lovelace@example.invalid")
        #expect(commits[0].committer == "Ada Lovelace Long Name")
        #expect(commits[0].committerEmail == "ada.lovelace@example.invalid")

        #expect(commits[1].author == "Ada Lovelace Long Name")
        #expect(commits[1].authorEmail == "ada.lovelace@example.invalid")
        #expect(commits[1].committer == "Maintainer Bot")
        #expect(commits[1].committerEmail == "bot@example.invalid")

        #expect(commits[2].author.isEmpty)
        #expect(commits[2].authorEmail == "empty.author@example.invalid")
        #expect(commits[2].committer == "Maintainer Bot")
        #expect(commits[2].committerEmail == "bot@example.invalid")

        #expect(commits[3].author == "张小幽灵 UTF-8")
        #expect(commits[3].authorEmail == "ghost@example.invalid")
        #expect(commits[3].committer.isEmpty)
        #expect(commits[3].committerEmail.isEmpty)
        #expect(commits[3].parents == [oid3, oid1])
    }

    /// 验证 `CommitDiff.contentDigest` 在同输入下稳定、在不同补丁字节或模型状态下相异。
    @Test("CommitDiff.contentDigest 稳定性与差异性")
    func commitDiffContentDigest() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()

        let runner = fixture.runner
        let history = RepositoryHistory(runner: runner)

        try Data("let a = 1\n".utf8).write(to: fixture.directory.appending(path: "Sample.swift"))
        _ = try await runner.run(["add", "--", "Sample.swift"])
        _ = try await runner.run(["commit", "-q", "-m", "v1"])

        let firstCommit = try await RepositoryReferences(runner: runner).resolve("HEAD")

        try Data("let a = 2\n".utf8).write(to: fixture.directory.appending(path: "Sample.swift"))
        _ = try await runner.run(["add", "--", "Sample.swift"])
        _ = try await runner.run(["commit", "-q", "-m", "v2"])

        let secondCommit = try await RepositoryReferences(runner: runner).resolve("HEAD")
        let firstFile = try #require(try await history.changes(in: firstCommit).first)
        let secondFile = try #require(try await history.changes(in: secondCommit).first)

        // 同一提交补丁多次经 FFI 读取，生成完全一致的 32 字节 SHA-256 摘要。
        let diffA = try await history.diff(in: secondCommit, file: secondFile)
        let diffARepeat = try await history.diff(in: secondCommit, file: secondFile)

        #expect(diffA.contentDigest.count == 32)
        #expect(diffA.contentDigest == diffARepeat.contentDigest)

        // 不同提交补丁与超阈值未解析状态生成不同摘要。
        let diffB = try await history.diff(in: firstCommit, file: firstFile)
        let overThreshold = try await history.diff(
            in: secondCommit,
            file: secondFile,
            warningKilobytes: 0
        )

        #expect(diffA.contentDigest != diffB.contentDigest)
        #expect(overThreshold.diff == nil)
        #expect(diffA.contentDigest != overThreshold.contentDigest)

        // 直接由 `RepositoryDiff` 构造时，相同补丁稳定、单字节变动相异、空补丁按状态区分。
        let patchOne = Data(
            """
            diff --git a/a.swift b/a.swift
            --- a/a.swift
            +++ b/a.swift
            @@ -1 +1 @@
            -let x = 1
            +let x = 2

            """.utf8
        )
        let patchTwo = Data(
            """
            diff --git a/a.swift b/a.swift
            --- a/a.swift
            +++ b/a.swift
            @@ -1 +1 @@
            -let x = 1
            +let x = 3

            """.utf8
        )

        let modelOne = CommitDiff(
            byteCount: patchOne.count,
            diff: try RepositoryDiff(patch: patchOne),
            onlyWhitespaceChanges: false
        )
        let modelOneCopy = CommitDiff(
            byteCount: patchOne.count,
            diff: try RepositoryDiff(patch: patchOne),
            onlyWhitespaceChanges: false
        )
        let modelTwo = CommitDiff(
            byteCount: patchTwo.count,
            diff: try RepositoryDiff(patch: patchTwo),
            onlyWhitespaceChanges: false
        )
        let emptyWhitespace = CommitDiff(byteCount: 0, diff: nil, onlyWhitespaceChanges: true)
        let emptyLarge = CommitDiff(byteCount: 4096, diff: nil, onlyWhitespaceChanges: false)

        #expect(modelOne.contentDigest.count == 32)
        #expect(modelOne.contentDigest == modelOneCopy.contentDigest)
        #expect(modelOne.contentDigest != modelTwo.contentDigest)
        #expect(emptyWhitespace.contentDigest != emptyLarge.contentDigest)
    }
}
