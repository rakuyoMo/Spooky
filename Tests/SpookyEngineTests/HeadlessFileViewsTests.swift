import Foundation
import SpookyDomain
import SpookyServices
import Testing

// MARK: - HeadlessFileViewsTests

/// 验证文件视图无头状态机经 UniFFI 桥接至 Swift 的契约与增量标量事件（零墙钟等待）。
@Suite("无头文件视图状态机契约")
@MainActor
struct HeadlessFileViewsTests {
    /// 验证 `RepositoryEngineHandle` 挂载 `fileHistory` 与 `fileContent` 后发出标量事件。
    @Test("句柄文件历史与内容状态变更发布标量事件")
    func repositoryHandleEmitsFileViewEvents() async {
        let engine = CoreEngine(persistence: InMemoryPersistence())
        defer { engine.close() }

        let handle = engine.openRepositoryHandle()
        handle.open(.local(path: "/tmp/file-views-events"))

        let stream = handle.events()

        _ = handle.fileHistory.open("file.txt", head: nil)
        _ = handle.fileContent.open("file.txt", revision: nil, mode: .raw, head: nil)
        handle.close()

        var sawFileHistoryUpdated = false
        var sawFileContentUpdated = false

        for await event in stream {
            switch event {
            case .fileHistoryUpdated(_, let commitCount):
                #expect(commitCount == 0)
                sawFileHistoryUpdated = true

            case .fileContentUpdated:
                sawFileContentUpdated = true

            default:
                break
            }
        }

        #expect(sawFileHistoryUpdated)
        #expect(sawFileContentUpdated)
    }

    /// 验证目录文件历史身份隔离、可见加载与偏好重读契约。
    @Test("目录状态机身份隔离与可见加载票据契约")
    func directoryEngineIdentityAndTickets() {
        let persistence = InMemoryPersistence()
        let directory = HeadlessFileHistoryDirectoryEngine(persistence: persistence)
        let commit = HistoryCommit(
            id: String(repeating: "a", count: 40),
            tree: String(repeating: "1", count: 40),
            parents: [],
            author: "Tester",
            authorEmail: "tester@example.invalid",
            authorDate: Date(timeIntervalSince1970: 1_700_000_000),
            committer: "Tester",
            committerEmail: "tester@example.invalid",
            commitDate: Date(timeIntervalSince1970: 1_700_000_000),
            message: "init"
        )

        let files = [
            CommitFileChange(path: "a.txt", originalPath: nil, status: "A", additions: 1, deletions: 0),
            CommitFileChange(path: "b.txt", originalPath: nil, status: "A", additions: 2, deletions: 0),
        ]

        let identity1 = directory.open(commit: commit, files: files, records: true)
        #expect(directory.snapshot.expandedPaths == Set(["a.txt", "b.txt"]))
        #expect(directory.setVisible("a.txt", visible: true, identity: UUID()) == nil)

        let ticket1 = directory.setVisible("a.txt", visible: true, identity: identity1)
        #expect(ticket1 != nil)
        #expect(directory.setVisible("a.txt", visible: true, identity: identity1) == nil)

        let reloaded = directory.reloadDiffs()
        #expect(reloaded.count == 1)
        #expect(reloaded.first?.requestID != ticket1?.requestID)

        let identity2 = directory.close()
        #expect(identity2 != identity1)
        #expect(directory.snapshot.files.isEmpty)
    }

    /// 验证文件内容状态机空 HEAD 占位、固定版本隔离与行规则契约。
    @Test("文件内容状态机空 HEAD 占位与行规则")
    func fileContentEngineAndDisplayLines() {
        let contentEngine = HeadlessFileContentStateEngine()
        let missingDecision = contentEngine.open("a.txt", revision: nil, mode: .raw, head: nil)

        guard case .missing(let missing) = missingDecision else {
            Issue.record("空 HEAD 应直接返回 Missing 占位")
            return
        }

        #expect(missing.unavailable == .missing)
        #expect(contentEngine.snapshot.contributors?.isEmpty ?? false)

        let headA = String(repeating: "a", count: 40)
        let headB = String(repeating: "b", count: 40)
        let fixedDecision = contentEngine.open("a.txt", revision: headA, mode: .blame, head: headA)

        let issuedTicket =
            switch fixedDecision {
            case .ticket:
                true

            case .noTarget, .missing:
                false
            }

        #expect(issuedTicket)
        #expect(contentEngine.update(head: headB) == nil)

        let lines = FileRevisionContent.displayLines(Data("one\r\ntwo\u{85}three\n".utf8))
        #expect(lines == ["one\r", "two\u{FFFD}three"])
    }
}
