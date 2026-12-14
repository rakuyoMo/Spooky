import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - HistoryDecorationsTests

/// 历史提交徽标索引的顺序与引用快照保持一致。
@MainActor
struct HistoryDecorationsTests {
    /// 相同提交上的本地分支、远端分支与标签按原有顺序排列，HEAD 分支置顶；引用变化后索引随快照更新。
    @Test("历史徽标索引保留引用顺序并随快照更新")
    func decorationsIndexMatchesSnapshot() async throws {
        let fixture = try await HistoryListTests.makeSession(
            commits: ["first"],
            prepare: { runner, _ in
                _ = try await runner.run(["branch", "topic"])
                _ = try await runner.run(["update-ref", "refs/remotes/origin/topic", "HEAD"])
                _ = try await runner.run(["tag", "release"])
            }
        )
        defer { fixture.close() }

        let history = fixture.session.history
        let commit = try #require(history.snapshot?.references.first?.objectID)
        let branch = try #require(history.branch?.head)
        let initial = HistoryCommitTable.Coordinator.decorationsByCommit(
            snapshot: history.snapshot,
            head: branch
        )

        #expect(initial[commit]?.map(\.id) == [
            "refs/heads/main",
            "refs/tags/release",
            "refs/remotes/origin/topic",
            "refs/heads/topic",
        ])

        _ = try await fixture.runner.run(["tag", "later"])
        fixture.session.refresh(full: true)
        await fixture.session.waitForRefresh()
        await untilFinished { history.activeTasks }

        let updated = HistoryCommitTable.Coordinator.decorationsByCommit(
            snapshot: history.snapshot,
            head: branch
        )

        #expect(updated[commit]?.map(\.id) == [
            "refs/heads/main",
            "refs/tags/release",
            "refs/tags/later",
            "refs/remotes/origin/topic",
            "refs/heads/topic",
        ])
    }
}
