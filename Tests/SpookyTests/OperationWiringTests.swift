import AppKit
import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - OperationWiringTests

/// 非 HEAD 分支的强推入口。
@MainActor
struct OperationWiringTests { }

// MARK: - Fixture

extension OperationWiringTests {
    /// 分叉仓库与显示它的会话：main 上依次是 A、B，side 从 A 分出并提交 S。
    struct Fixture {
        /// 仓库目录。
        let directory: URL

        /// 仓库的执行器。
        let runner: GitRunner

        /// 显示仓库的会话。
        let session: RepositorySession

        /// 提交标题到完整哈希。
        let ids: [String: String]

        /// 关闭会话并删除仓库。
        @MainActor
        func close() {
            session.close()
            try? FileManager.default.removeItem(at: directory)
        }

    }

    /// 建立仓库并打开会话。
    static func makeFixture() async throws -> Fixture {
        let directory = try FileViewsTests.temporaryDirectory()
        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        var ids: [String: String] = [:]

        // 依次提交，每个提交新增一个以标题命名的文件
        func commit(_ subject: String) async throws {
            try Data("\(subject)\n".utf8).write(to: directory.appending(path: subject + ".txt"))
            _ = try await runner.run(["add", "--all"])
            _ = try await runner.run(["commit", "-q", "-m", subject])
            ids[subject] = try await RepositoryReferences(runner: runner).resolve("HEAD")
        }

        try await commit("A")
        _ = try await runner.run(["checkout", "-q", "-b", "side"])
        try await commit("S")
        _ = try await runner.run(["checkout", "-q", "main"])
        try await commit("B")

        _ = try await runner.run(["config", "--local", "remote.origin.url", directory.path])
        let fetch = "+refs/heads/*:refs/remotes/origin/*"
        _ = try await runner.run(["config", "--local", "remote.origin.fetch", fetch])
        _ = try await runner.run(["config", "--local", "branch.main.remote", "origin"])
        _ = try await runner.run(["config", "--local", "branch.main.merge", "refs/heads/main"])

        let session = RepositorySession(makeRunner: { _ in runner })
        session.display(location)
        session.refresh(full: true)

        // 刷新期间同步开始读引用与列表，一起等完
        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }
        try #require(session.history.snapshot != nil)

        return Fixture(directory: directory, runner: runner, session: session, ids: ids)
    }
}
