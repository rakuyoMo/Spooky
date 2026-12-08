import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Amend

/// 修补旧提交不经确认：干净工作区直接停到目标，停下后可在提交区修补，Edit 撤下提交后不能修补；有本地改动时先询问储藏，三个按钮各自的结果。
extension RewriteSessionTests {

    /// 有本地改动时先询问储藏，对话框不提供完成后恢复；Abort 只关闭对话框，什么都不改；
    /// Do Not Stash 不储藏地开始，Git 因本地改动拒绝时只报告这一次、不再询问；
    /// Stash Changes 先储藏再停到目标，停下时与结束编辑后储藏都保留，改动不自动回到工作区。
    @Test("修补旧提交：有本地改动时的 Abort、Do Not Stash 与 Stash Changes")
    func amendWithLocalChanges() async throws {
        let (session, directory, commits) = try await makeSession()
        defer { cleanUp(session, directory) }

        let file = directory.appending(path: "二.txt")
        let declined = try await requestAmend(commits[0], in: session, directory: directory)

        // Abort：询问时还没有开始写，HEAD、工作区与储藏列表都不变
        #expect(declined.error == nil && declined.keepsStash)
        #expect(!session.isWriting)
        #expect(session.status?.branch.oid == commits[2])
        #expect(try Data(contentsOf: file) == Data("本地\n".utf8))
        #expect(try await stashCount(session) == 0)

        // Do Not Stash：Git 拒绝，只报告一次，仓库保持原样
        var failures: [CoreFailure] = []
        var stashRequests: [StashRequest] = []
        session.onFailure = { failures.append($0) }
        session.onStashRequest = { stashRequests.append($0) }

        session.declineAutoStash(declined)
        await settle(session)

        #expect(failures.count == 1)
        #expect(stashRequests.isEmpty)
        #expect(session.context?.operation == nil)
        #expect(session.status?.branch.oid == commits[2])
        #expect(try Data(contentsOf: file) == Data("本地\n".utf8))

        // Stash Changes：储藏后停到目标，结束编辑后储藏仍在
        let pending = try await requestAmend(commits[0], in: session, directory: directory)

        #expect(session.performAutoStash(pending, message: "修补前", reapply: false))
        await settle(session)
        await until { session.context?.progress?.stopsForEdit ?? false }

        #expect(session.status?.branch.oid == commits[0])
        #expect(session.isWorkingCopyClean)
        #expect(try await stashCount(session) == 1)

        await continueOperation(in: session)

        #expect(try await subjects(session) == ["第三个", "第二个", "第一个"])
        #expect(try Data(contentsOf: file) == Data("第二个\n".utf8))
        #expect(try await stashCount(session) == 1)
    }
}

// MARK: - Helpers

extension RewriteSessionTests {

    /// 在提交区提交；`subject` 为 nil 时用提交区现有的信息。
    private func commit(
        _ subject: String?,
        body: String? = nil,
        in session: RepositorySession
    ) async throws {
        if let subject {
            session.commitSubject = subject
        }

        if let body {
            session.commitBody = body
        }

        session.commit()

        await settle(session)
        await session.commitResetTask?.value
    }

    /// 继续进行中的改写，等它结束。
    private func continueOperation(in session: RepositorySession) async {
        session.finishOperation("continue")

        await settle(session)
        await until { session.context?.operation == nil }
    }

    /// 在已跟踪的文件里留下未暂存的改动，再请求修补旧提交，取回储藏询问。
    private func requestAmend(
        _ commit: String,
        in session: RepositorySession,
        directory: URL
    ) async throws -> AutoStashRequest {
        var stashRequests: [StashRequest] = []
        session.onStashRequest = { stashRequests.append($0) }

        try Data("本地\n".utf8).write(to: directory.appending(path: "二.txt"))
        await reload(session)

        // 计划在后台任务里完成，完成后在主线程询问储藏
        session.requestRewrite(.amend(commit))
        await until { !stashRequests.isEmpty }

        guard case .autoStash(let pending) = try #require(stashRequests.first) else {
            throw RewriteError.invalidSelection
        }

        return pending
    }

    /// 手动刷新一次，让会话读到刚写入的文件。
    private func reload(_ session: RepositorySession) async {
        session.refresh(full: true)
        await session.waitForRefresh()
    }

    /// 仓库里的储藏数。
    private func stashCount(_ session: RepositorySession) async throws -> Int {
        let runner = try #require(session.runner)
        let output = try await runner.run(["stash", "list", "-z"])

        return String(decoding: output, as: UTF8.self).split(separator: "\0").count
    }
}
