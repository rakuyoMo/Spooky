import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - BranchComparisonTests

/// Update Branch 通过同步服务更新父分支关系对应的工作区。
struct BranchComparisonTests {
    /// Update Branch：合并会先检出要更新的分支，变基把分支接到父分支上；冲突留下进行中的操作，本地改动挡住时不动 HEAD。
    @Test("Update Branch 的合并、变基、冲突与本地改动")
    func updateBranch() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        let runner = fixture.runner
        let refs = RepositoryReferences(runner: runner)
        let sync = RepositorySync(runner: runner)

        try write("a\n", to: "file.txt", in: fixture)
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])

        _ = try await runner.run(["branch", "merge-me"])
        _ = try await runner.run(["branch", "rebase-me"])
        _ = try await runner.run(["branch", "conflict"])

        // 各分支先有自己的提交，父分支 main 再前进
        for branch in ["merge-me", "rebase-me"] {
            _ = try await runner.run(["switch", "-q", branch])
            try write(branch + "\n", to: branch + ".txt", in: fixture)
            _ = try await runner.run(["add", "-A"])
            _ = try await runner.run(["commit", "-q", "-m", branch])
        }

        _ = try await runner.run(["switch", "-q", "conflict"])
        try write("conflict\n", to: "file.txt", in: fixture)
        _ = try await runner.run(["commit", "-q", "-am", "conflict"])

        _ = try await runner.run(["switch", "-q", "main"])
        try write("main\n", to: "file.txt", in: fixture)
        _ = try await runner.run(["commit", "-q", "-am", "main"])

        let main = try await refs.resolve("main")

        // 合并：从 main 出发更新 merge-me，HEAD 切到 merge-me 并生成合并提交
        try await sync.updateBranch("refs/heads/merge-me", from: "refs/heads/main", rebase: false)

        #expect(try await runner.status().branch.head == "merge-me")

        let mergeParents = try await runner.run(["rev-list", "--parents", "-n", "1", "HEAD"])

        #expect(String(decoding: mergeParents, as: UTF8.self).split(separator: " ").count == 3)

        // 变基：rebase-me 的提交接在 main 之上
        try await sync.updateBranch("refs/heads/rebase-me", from: "refs/heads/main", rebase: true)

        #expect(try await runner.status().branch.head == "rebase-me")
        #expect(try await refs.resolve("rebase-me^") == main)

        // 本地改动挡住时报告工作区不干净，HEAD 不变
        try write("dirty\n", to: "rebase-me.txt", in: fixture)

        await #expect(throws: RepositorySyncError.dirtyWorkingCopy(rebase: false)) {
            try await sync.updateBranch("refs/heads/conflict", from: "refs/heads/main", rebase: false)
        }

        #expect(try await runner.status().branch.head == "rebase-me")

        _ = try await runner.run(["checkout", "--", "rebase-me.txt"])

        // 冲突：合并失败后留下进行中的合并
        await #expect(throws: GitError.self) {
            try await sync.updateBranch("refs/heads/conflict", from: "refs/heads/main", rebase: false)
        }

        #expect(try await runner.status().branch.head == "conflict")
        #expect(try await runner.status().entries.contains { $0.kind == .conflicted })

        // 分支不能从自身更新
        await #expect(throws: RepositoryReadError.self) {
            try await sync.updateBranch("refs/heads/main", from: "refs/heads/main", rebase: false)
        }
    }
}

// MARK: - Helpers

extension BranchComparisonTests {
    /// 在工作区里写一个文件，按需创建目录。
    private func write(_ content: String, to path: String, in fixture: TemporaryRepository) throws {
        let url = fixture.directory.appending(path: path)
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )
        try Data(content.utf8).write(to: url)
    }
}
