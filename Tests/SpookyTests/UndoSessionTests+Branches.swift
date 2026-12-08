import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Branches

/// 分支的新建、删除与停在冲突上的操作怎样进撤销记录：新建并检出记成两步，多选删除只删掉一部分时按实际删掉的记，
/// 连同远端分支删除的撤销先在远端重建，停在冲突上的合并与反转撤销时放弃它。
extension UndoSessionTests {

    /// 多选普通删除时已合并的先删掉并记撤销，名称按删掉的个数写，再询问强制删除未合并的；
    /// 不强制删除时撤销让删掉的分支连同上游设置一起回来。
    @Test("多选删除只删掉一部分后的撤销")
    func partialDeletionRoundTrip() async throws {
        let fixture = try await Fixture()
        defer { fixture.remove() }

        let session = fixture.session
        let runner = fixture.runner

        // merged 留在 main 上并跟踪 main；unmerged 多一个 main 上没有的提交
        _ = try await runner.run(["branch", "--track=direct", "merged", "main"])
        _ = try await runner.run(["switch", "-q", "-c", "unmerged"])
        _ = try await runner.run(["commit", "-q", "--allow-empty", "-m", "未合并"])
        _ = try await runner.run(["switch", "-q", "main"])
        await fixture.refresh()

        var requests: [ReferenceRequest] = []
        session.onReferenceRequest = { requests.append($0) }

        try await fixture.perform {
            session.deleteBranches(
                ["refs/heads/merged", "refs/heads/unmerged"],
                force: false,
                deletingUpstream: false
            )
        }

        // 写操作结束后才询问未合并的分支
        guard case .forceDelete(let offer) = try #require(requests.last) else {
            Issue.record("应询问是否强制删除未合并的分支")
            return
        }

        #expect(offer.branches == ["refs/heads/unmerged"])
        #expect(!Self.hasBranch("merged", in: session))
        #expect(Self.hasBranch("unmerged", in: session))
        #expect(
            try await Self.settledState(of: session, redo: false)
                == .available(.branch(.delete))
        )

        // 不强制删除，直接撤销
        try await fixture.perform { session.undoLastOperation() }

        let merge = try await runner.run(["config", "--local", "branch.merged.merge"])

        #expect(Self.hasBranch("merged", in: session))
        #expect(String(decoding: merge, as: UTF8.self) == "refs/heads/main\n")
    }

}
