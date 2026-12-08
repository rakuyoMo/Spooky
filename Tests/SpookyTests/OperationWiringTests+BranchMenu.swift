import AppKit
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Branch Menu

extension OperationWiringTests {

    /// 非 HEAD 分支的安全强推以被点击的分支与它的跟踪分支为默认值，推的是这个分支而不是 HEAD；
    /// 远端分支在核对之后被别处改动时 Git 按租约拒绝，远端保持别处推上去的版本，获取之后以新的期望值才能推上去。
    @Test("非 HEAD 分支的安全强推绑定被点击的分支，远端变化后按租约拒绝")
    func forcePushOtherBranch() async throws {
        let fixture = try await Self.makeFixture()
        defer { fixture.close() }

        let runner = fixture.runner
        let session = fixture.session
        let remote = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: remote) }

        // origin 换成单独的裸仓库，推上 main 与 side，side 跟踪 origin/side
        _ = try await runner.run(["init", "--bare", "-q", remote.path])
        _ = try await runner.run(["config", "--local", "remote.origin.url", remote.path])
        _ = try await runner.run(["push", "-q", "origin", "main", "side"])
        _ = try await runner.run(["branch", "-q", "--set-upstream-to=origin/side", "side"])
        await Self.reload(session)

        // 默认值：被点击的分支与它的跟踪分支；没有预选时是 HEAD 分支
        let defaults = SyncDialog.forcePushDefaults(preselection: "refs/heads/side", in: session)
        let head = SyncDialog.forcePushDefaults(preselection: nil, in: session)

        #expect([defaults.source, defaults.destination] == ["refs/heads/side", "refs/remotes/origin/side"])
        #expect([head.source, head.destination] == ["refs/heads/main", "refs/remotes/origin/main"])

        // 本地 side 退回 A，需要强推；别处把远端的 side 改成 B，本地的 origin/side 仍是 S
        let a = try #require(fixture.ids["A"])
        let b = try #require(fixture.ids["B"])
        let main = try await RepositoryReferences(runner: runner).resolve("refs/heads/main")

        _ = try await runner.run(["branch", "-q", "-f", "side", a])
        _ = try await runner.run(["push", "-q", "--force", remote.path, b + ":refs/heads/side"])
        await Self.reload(session)

        let rejection = try await forcePushSide(in: fixture)

        #expect(rejection.map(FailureLocalizer.localize)?.details.contains("stale info") ?? false)
        #expect(try await Self.remoteTip("side", in: remote, runner: runner) == b)
        #expect(try await Self.remoteTip("main", in: remote, runner: runner) == main)
        #expect(session.status?.branch.head == "main")

        // 获取之后期望值是 B，强推成功，远端的 main 不动
        _ = try await runner.run(["fetch", "-q", "origin"])
        await Self.reload(session)

        #expect(try await forcePushSide(in: fixture) == nil)
        #expect(try await Self.remoteTip("side", in: remote, runner: runner) == a)
        #expect(try await Self.remoteTip("main", in: remote, runner: runner) == main)
    }

}

// MARK: - Checks

extension OperationWiringTests {

    /// 以本地 origin/side 为期望值强推本地的 side，等写入结束；返回这次写入报告的失败，失败里保留 Git 的原文。
    private func forcePushSide(in fixture: Fixture) async throws -> CoreFailure? {
        let session = fixture.session
        let branches = session.history.branches
        let side = try #require(branches.first { $0.id == "refs/heads/side" })
        let target = try #require(branches.first { $0.id == "refs/remotes/origin/side" })

        var failure: CoreFailure? = nil
        session.onFailure = { failure = $0 }
        defer { session.onFailure = nil }

        #expect(session.forcePush(side, to: target, lease: target.objectID, skipHooks: false))
        await session.writeTask?.value

        return failure
    }
}

// MARK: - Helpers

extension OperationWiringTests {

    /// 外部改动仓库之后重新读取，等引用与列表读完。
    private static func reload(_ session: RepositorySession) async {
        session.refresh(full: true)
        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }
    }

    /// 裸仓库里分支指向的提交。
    private static func remoteTip(_ branch: String, in remote: URL, runner: GitRunner) async throws -> String {
        let output = try await runner.run(["ls-remote", remote.path, "refs/heads/" + branch])
        return String(String(decoding: output, as: UTF8.self).prefix { !$0.isWhitespace })
    }
}
