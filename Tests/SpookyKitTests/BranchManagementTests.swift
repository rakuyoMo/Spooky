import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - BranchManagementTests

/// 检出流程跨 Swift 撤销边界和 Rust 写事务，保留失败后的新分支与上游状态。
struct BranchManagementTests {
    /// 先建分支再检出：检出成功时 HEAD 在新分支上，置顶一起写入；本地修改挡住检出时分支已经建好、HEAD 不变、
    /// 本地修改原样保留，错误说明已创建、未检出，并带着 Git 的退出码与原文。
    @Test("新建分支后检出，检出被本地修改挡住时分支保留")
    func createThenCheckOut() async throws {
        let fixture = try await Self.committedRepository(objectFormat: "sha1")
        defer { fixture.remove() }

        let runner = fixture.runner
        let refs = RepositoryReferences(runner: runner)
        let file = fixture.directory.appendingPathComponent("a.txt")

        // 两个提交里 a.txt 内容不同，HEAD 在第二个提交上
        try Data("one\n".utf8).write(to: file)
        _ = try await runner.run(["add", "a.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "one"])
        try Data("two\n".utf8).write(to: file)
        _ = try await runner.run(["commit", "-q", "-am", "two"])

        // 检出成功
        try await refs.createThenCheckOut(name: "topic", startingAt: "HEAD", track: false, pinned: true)

        #expect(try await runner.status().branch.head == "topic")
        #expect(try await refs.metadata()["refs/heads/topic"] == BranchMetadata(isPinned: true, parent: nil))

        // 本地修改挡住检出
        try Data("local\n".utf8).write(to: file)

        let error = try await #require(throws: ReferenceError.self) {
            try await refs.createThenCheckOut(name: "old", startingAt: "HEAD~1", track: false)
        }

        guard case .createdBranchCheckoutFailed("old", let checkout) = error else {
            Issue.record("应说明已创建、未检出：\(error)")
            return
        }

        #expect(checkout.category == .localChanges)
        #expect(checkout.exitCode == 1)
        #expect(checkout.message.contains("would be overwritten by checkout"))
        #expect(try await refs.resolve("refs/heads/old") == refs.resolve("HEAD~1"))
        #expect(try await runner.status().branch.head == "topic")
        #expect(try String(contentsOf: file, encoding: .utf8) == "local\n")
    }
}

// MARK: - Helpers

extension BranchManagementTests {
    /// 只有一个空的根提交、没有远端的工作区；用不到远端的测试用它。
    static func committedRepository(objectFormat: String) async throws -> TemporaryRepository {
        let fixture = try TemporaryRepository()
        try await fixture.initialize(objectFormat: objectFormat)
        _ = try await fixture.runner.run(["commit", "--allow-empty", "-m", "root"])
        return fixture
    }

    /// 带一个已推送 main 的裸仓库远端的工作区；裸仓库放在工作区里并列入排除规则。
    static func repository(objectFormat: String) async throws -> (TemporaryRepository, bare: String) {
        let fixture = try await committedRepository(objectFormat: objectFormat)
        let runner = fixture.runner
        let bare = fixture.directory.appendingPathComponent("remote.git").path

        try FileManager.default.createDirectory(
            at: fixture.directory.appendingPathComponent(".git/info"),
            withIntermediateDirectories: true
        )
        try Data("remote.git/\nwt/\n".utf8).write(to: fixture.directory.appendingPathComponent(".git/info/exclude"))

        _ = try await runner.run(["init", "-q", "--bare", "--object-format=" + objectFormat, bare])
        _ = try await runner.run(["remote", "add", "origin", bare])
        _ = try await runner.run(["push", "-q", "-u", "origin", "main"])
        return (fixture, bare)
    }

    /// 快照里指定完整引用名的引用；不存在时为 nil。
    static func reference(_ id: String, in refs: RepositoryReferences) async throws -> RepositoryReference? {
        try await refs.snapshot().references.first { $0.id == id }
    }
}
