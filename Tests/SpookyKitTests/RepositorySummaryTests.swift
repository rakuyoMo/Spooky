import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySummaryTests

/// 验证 `GitRunner` 仓库概况与描述文件经 `SpookyServices` 的 FFI 薄桥接往返，以及只读命令调度分类。
struct RepositorySummaryTests {
    /// 核对 `repositorySummary()`、`repositoryDescription()`、`setRepositoryDescription(_:)` 往返与 `GitCommand.isReadOnly`。
    @Test("仓库概况与描述读写桥接及只读命令判定")
    func summaryDescriptionAndReadOnlyBridge() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        try await temporary.initialize()
        let runner = temporary.runner

        // 未出生分支的概况桥接。
        let unborn = try await runner.repositorySummary()

        #expect(unborn.branch == "main")
        #expect(unborn.lastCommit == nil)
        #expect(unborn.hasRepositoryIdentity)

        // 提交与设置描述、远端后的概况桥接。
        try Data("hello\n".utf8).write(to: temporary.directory.appending(path: "README.md"))
        _ = try await runner.run(["add", "README.md"])
        _ = try await runner.run(["commit", "-q", "-m", "首次提交"])
        _ = try await runner.run(["remote", "add", "origin", "https://example.invalid/repo.git"])

        try await runner.setRepositoryDescription("仓库说明")
        #expect(try await runner.repositoryDescription() == "仓库说明")

        let summary = try await runner.repositorySummary()

        #expect(summary.lastCommit?.subject == "首次提交")
        #expect(summary.committer?.name == "Spooky Test")
        #expect(summary.description == "仓库说明")
        #expect(summary.remotes.map(\.name) == ["origin"])

        // 读取越过写队列，同一子命令的写入仍然排队。
        #expect(GitCommand.isReadOnly(["branch", "--show-current"]))
        #expect(!GitCommand.isReadOnly(["branch", "-D", "topic"]))
        #expect(GitCommand.isReadOnly(["config", "-z", "--local", "--get-regexp", "^user\\."]))
        #expect(!GitCommand.isReadOnly(["config", "--local", "--unset-all", "user.name"]))
    }
}
