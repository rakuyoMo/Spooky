import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - RewriteSessionTests

/// 会话层的改写操作：计划后请求确认、edit 停顿时的提交与继续、改信息的注释行处理，以及被本地改动挡住时转为询问储藏。
@MainActor
struct RewriteSessionTests { }

// MARK: - Helpers

extension RewriteSessionTests {
    /// 带三个提交的隔离仓库与已完成首次刷新的会话；返回从旧到新的提交。
    func makeSession() async throws -> (RepositorySession, URL, [String]) {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-rewrite-" + UUID().uuidString)

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        var commits: [String] = []

        for (file, subject) in [("一 *.txt", "第一个"), ("二.txt", "第二个"), ("三.txt", "第三个")] {
            try Data("\(subject)\n".utf8).write(to: directory.appending(path: file))
            _ = try await runner.run(["add", "--all"])
            _ = try await runner.run(["commit", "-q", "-m", subject])
            commits.append(try await RepositoryRewrite(runner: runner).resolve("HEAD"))
        }

        let session = RepositorySession(makeRunner: { _ in runner })
        session.display(location)
        session.refresh()
        await session.waitForRefresh()

        return (session, directory, commits)
    }

    /// 计划一个动作并取回确认请求里的计划。
    func requestPlan(
        _ action: RewriteAction,
        in session: RepositorySession
    ) async throws -> RewritePlan {
        session.requestRewrite(action)

        guard case .confirm(let plan) = try await waitForRequest(in: session) else {
            throw RewriteError.invalidSelection
        }

        return plan
    }

    /// 等待会话发出下一个改写请求：计划在后台任务里完成，完成后在主线程回调。
    func waitForRequest(in session: RepositorySession) async throws -> RewriteRequest {
        var received: RewriteRequest?
        session.onRewriteRequest = { received = $0 }

        await until { received != nil }
        return try #require(received)
    }

    /// 等待写操作与随后的完整刷新结束。
    func settle(_ session: RepositorySession) async {
        await session.writeTask?.value
        await session.waitForRefresh()
    }

    /// 当前分支从新到旧的提交标题。
    func subjects(_ session: RepositorySession) async throws -> [String] {
        let runner = try #require(session.runner)
        let output = try await runner.run(["log", "-z", "--format=%s"])

        return String(decoding: output, as: UTF8.self)
            .split(separator: "\0")
            .map(String.init)
    }

    /// 关闭会话并删除临时仓库。
    func cleanUp(_ session: RepositorySession, _ directory: URL) {
        session.close()
        try? FileManager.default.removeItem(at: directory)
    }
}
