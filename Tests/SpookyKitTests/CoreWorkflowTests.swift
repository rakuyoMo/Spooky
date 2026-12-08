import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - CoreWorkflowTests

/// 本机核心闭环：状态 → Diff → 按行暂存 → 提交 → 历史 → 建分支 → 发布 → 获取 → 拉取 → 推送。
struct CoreWorkflowTests {

    /// 内容哈希随工作区文件变化，文件不存在时为 nil；只计算哈希的 hash-object 属于读取，带 -w 的写入仍进入写队列；
    /// 未出生分支没有最近信息。
    @Test("工作区内容哈希、hash-object 的读写调度与未出生分支的上下文")
    func worktreeHash() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        let working = WorkingCopyOperations(runner: fixture.runner)
        let file = fixture.directory.appending(path: "内容 [*].txt")

        try Data("one\n".utf8).write(to: file)
        let entry = try #require(try await fixture.runner.status().entries.first)
        let first = try await working.worktreeHash(of: entry)
        let expected = try await fixture.runner.run(["hash-object", "--", entry.path])
        #expect(first == String(decoding: expected, as: UTF8.self).trimmingCharacters(in: .newlines))

        try Data("two\n".utf8).write(to: file)
        #expect(try await working.worktreeHash(of: entry) != first)

        try FileManager.default.removeItem(at: file)
        #expect(try await working.worktreeHash(of: entry) == nil)

        // 读写调度
        #expect(GitCommand.isReadOnly(["hash-object", "--no-filters", "--", "file"]))
        #expect(!GitCommand.isReadOnly(["hash-object", "-w", "-t", "tree", "--stdin"]))

        // 未出生分支
        let context = try await working.context(head: nil)
        #expect(context.lastMessage.isEmpty)

        await #expect(throws: RepositoryReadError.self) {
            try await working.context(head: "--all")
        }
    }
}
