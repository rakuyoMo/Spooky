import Foundation
import SpookyDomain
import SpookyServices
import Testing

// MARK: - HeadlessHistoryStatesTests

/// 验证历史补全、提交签名、提交树与双版本比较无头引擎经 UniFFI 桥接至 Swift 的契约（零墙钟等待）。
@Suite("无头历史辅助与比较状态机契约")
@MainActor
struct HeadlessHistoryStatesTests {
    /// 验证人员与文件补全纯函数、变更集内存过滤、签名批处理及文件树票据代次隔离。
    @Test("补全匹配、变更集过滤、签名批处理与树票据隔离")
    func suggestionsSignaturesAndTreeContracts() {
        let contributors = [
            FileContributor(name: "Alice", email: "alice@work.invalid", commitCount: 3),
            FileContributor(name: "Bob", email: "bob@example.invalid", commitCount: 1),
            FileContributor(name: "Alice", email: "alice@home.invalid", commitCount: 1),
        ]

        let matched = HeadlessHistorySearchSuggestions.matchContributors("alice", in: contributors)
        #expect(matched.map(\.text) == ["Alice", "Alice <alice@work.invalid>", "Alice <alice@home.invalid>"])
        #expect(matched.first?.email == nil)

        let files = HeadlessHistorySearchSuggestions.matchFiles(
            "file",
            in: ["z/sub/file10.txt", "a/file2.txt", "file_dir/readme.md"]
        )
        #expect(files == ["a/file2.txt", "z/sub/file10.txt", "file_dir/readme.md"])

        let changes = [
            CommitFileChange(path: "Sources/UIView.swift", originalPath: nil, status: "M", additions: 1, deletions: 0),
            CommitFileChange(path: "Tests/CoreTests.swift", originalPath: nil, status: "M", additions: 2, deletions: 1),
        ]
        let filtered = HeadlessHistorySearchSuggestions.filterChanges(changes, kind: .fileName, text: "uiview")
        #expect(filtered.map(\.path) == ["Sources/UIView.swift"])

        let signatures = HeadlessCommitSignatureEngine()
        #expect(!signatures.request("aaaa"))
        signatures.setCanVerify(true)
        #expect(signatures.request("aaaa"))
        #expect(!signatures.request("aaaa"))

        let batch = signatures.takePendingBatch()
        #expect(batch?.commits == ["aaaa"])

        if let batch {
            #expect(!signatures.applyBatchResult(generation: batch.generation, commits: batch.commits, signatures: nil))
            #expect(signatures.request("aaaa"))
        }

        let tree = HeadlessCommitTreeEngine()
        let commitA = String(repeating: "a", count: 40)
        let commitB = String(repeating: "b", count: 40)
        let treeA = String(repeating: "1", count: 40)
        let treeB = String(repeating: "2", count: 40)

        let ticketA = tree.beginOpen(commitID: commitA, treeID: treeA)
        #expect(ticketA != nil)
        #expect(tree.beginOpen(commitID: commitA, treeID: treeA) == nil)
        #expect(tree.beginOpen(commitID: commitB, treeID: treeB) != nil)

        if let ticketA {
            #expect(!tree.applyEntries(ticket: ticketA, entries: []))
        }
    }

    /// 验证 `RepositoryEngineHandle` 挂载 `comparison` 后发出 `revisionComparisonUpdated` 轻量标量事件。
    @Test("句柄比较状态变更发布 revisionComparisonUpdated 标量事件")
    func repositoryHandleEmitsComparisonUpdatedEvent() async {
        let engine = CoreEngine(persistence: InMemoryPersistence())
        defer { engine.close() }

        let handle = engine.openRepositoryHandle()
        handle.open(.local(path: "/tmp/comparison-events"))

        let stream = handle.events()

        let base = HeadlessComparisonSide(id: String(repeating: "a", count: 40), title: "main")
        let target = HeadlessComparisonSide(id: String(repeating: "b", count: 40), title: "feature")
        handle.comparison.open(base: base, target: target)
        handle.comparison.close()

        var sawActiveUpdate = false
        var sawCloseUpdate = false

        for await event in stream {
            if case .revisionComparisonUpdated(_, let commitCount) = event {
                #expect(commitCount == 0)

                if !sawActiveUpdate {
                    sawActiveUpdate = true
                } else {
                    sawCloseUpdate = true
                    handle.close()
                }
            }
        }

        #expect(sawActiveUpdate)
        #expect(sawCloseUpdate)
    }

    /// 验证 `RepositoryEngineHandle` 挂载 `history` 后发布 `historyUpdated` 标量事件，以及 `CommitGraphRow.decodePacked` 单遍解码。
    @Test("句柄历史状态变更发布 historyUpdated 事件与提交图平面解码")
    func repositoryHandleEmitsHistoryUpdatedAndDecodesPackedGraph() async {
        let engine = CoreEngine(persistence: InMemoryPersistence())
        defer { engine.close() }

        let handle = engine.openRepositoryHandle()
        handle.open(.local(path: "/tmp/history-events"))

        let stream = handle.events()

        _ = handle.history.selectReferences(["refs/heads/main"])
        handle.history.close()

        var historyUpdateCount = 0

        for await event in stream {
            if case .historyUpdated(_, let commitCount) = event {
                #expect(commitCount == 0)
                historyUpdateCount += 1

                if historyUpdateCount >= 2 {
                    handle.close()
                }
            }
        }

        #expect(historyUpdateCount >= 2)

        // 验证 CommitGraphRow 紧凑平面字节解码（1 行头 8B + 1 条线段 16B = 24B）。
        var bytes = Data()
        var columnLE = UInt32(1).littleEndian
        var segCountLE = UInt32(1).littleEndian
        var lineLE = UInt32(3).littleEndian
        var startLE = UInt32(1).littleEndian
        var endLE = UInt32(2).littleEndian
        var flagsLE = UInt32(1).littleEndian
        bytes.append(Data(bytes: &columnLE, count: 4))
        bytes.append(Data(bytes: &segCountLE, count: 4))
        bytes.append(Data(bytes: &lineLE, count: 4))
        bytes.append(Data(bytes: &startLE, count: 4))
        bytes.append(Data(bytes: &endLE, count: 4))
        bytes.append(Data(bytes: &flagsLE, count: 4))

        let decoded = CommitGraphRow.decodePacked(bytes, count: 1)
        #expect(decoded == [
            CommitGraphRow(
                column: 1,
                segments: [
                    CommitGraphSegment(
                        line: 3,
                        start: 1,
                        end: 2,
                        startsAtCommit: true,
                        endsAtCommit: false
                    ),
                ]
            ),
        ])
    }
}
