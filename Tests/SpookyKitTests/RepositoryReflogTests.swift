import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryReflogTests

/// 引用日志的计算属性、FFI 解析与 `RepositoryReflog` 薄桥接烟雾测试。
struct RepositoryReflogTests {
    /// 核对 `ReflogEntry.command` 与 `ReflogEntry.category` 的 Swift 计算属性，
    /// 以及 `ReflogEntry.parse` 经 FFI 的成功解析与畸形输出拒绝。
    @Test("ReflogEntry 的 command、category 与解析映射")
    func entryPropertiesAndParse() throws {
        let hash = String(repeating: "a", count: 40)
        let commit = [hash, hash, "", "A", "a@x", "1", "C", "c@x", "2", "message"].joined(separator: "\0")

        let messages = [
            "merge feature: Merge made",
            "pull: Fast-forward",
            "rebase (finish): returning to refs/heads/main",
            "commit (initial): 初始提交",
            "cherry-pick: pick fix",
            "revert: undo",
            "am: patch",
            "checkout: moving from main to feature",
            "reset: moving to HEAD~1",
        ]

        let raw = messages.enumerated()
            .map { index, text in "HEAD@{\(100 + index)}\0\(text)\0\(commit)\0" }
            .joined()

        let entries = try ReflogEntry.parse(Data(raw.utf8), offset: 10)

        #expect(entries.map(\.id) == Array(10 ..< 19))
        #expect(entries.map(\.command) == [
            "merge", "pull", "rebase", "commit", "cherry-pick", "revert", "am", "checkout", "reset",
        ])
        #expect(entries.map(\.category) == [
            .merge, .merge, .merge, .commit, .commit, .commit, .commit, .move, .move,
        ])
        #expect(entries.first?.date == Date(timeIntervalSince1970: 100))
        #expect(try ReflogEntry.parse(Data(), offset: 0).isEmpty)

        #expect(throws: RepositoryReadError.self) {
            try ReflogEntry.parse(Data("HEAD@{soon}\0commit: x\0\(commit)\0".utf8), offset: 0)
        }
    }

    /// 核对 `RepositoryReflog.page`、`restore`、`invalidQuery` 与 `GitError` 经 FFI 的往返与映射。
    @Test("RepositoryReflog FFI 往返：page、restore、invalidQuery 与 GitError")
    func ffiRoundTrip() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()

        let runner = fixture.runner
        let file = fixture.directory.appending(path: "a.txt")

        try Data("one\n".utf8).write(to: file)
        _ = try await runner.run(["add", "--", "a.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "first"])

        try Data("two\n".utf8).write(to: file)
        _ = try await runner.run(["commit", "-q", "-a", "-m", "second"])

        let reflog = RepositoryReflog(runner: runner)
        let firstPage = try await reflog.page(of: "HEAD", limit: 1)

        #expect(firstPage.entries.count == 1)
        #expect(firstPage.hasMore)

        let branchPage = try await reflog.page(of: "refs/heads/main")
        let tip = try #require(branchPage.entries.first?.commit.id)
        let previous = try #require(branchPage.entries.dropFirst().first?.commit.id)

        // 非法查询参数映射为 `RepositoryReadError.invalidQuery`。
        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await reflog.page(of: "--all")
        }

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await reflog.page(of: "HEAD", limit: 0)
        }

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await reflog.restore("HEAD", to: previous, expected: tip)
        }

        // 预期旧值不匹配时透传底层 `GitError`。
        await #expect(throws: GitError.self) {
            try await reflog.restore("refs/heads/main", to: previous, expected: previous)
        }

        // 正常恢复将分支移回上一提交。
        try await reflog.restore("refs/heads/main", to: previous, expected: tip)

        let resolved = String(
            decoding: try await runner.run(["rev-parse", "refs/heads/main"]),
            as: UTF8.self
        )
        .trimmingCharacters(in: .newlines)

        #expect(resolved == previous)
    }
}
