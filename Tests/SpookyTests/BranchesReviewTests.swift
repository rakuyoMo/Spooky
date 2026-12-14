import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - BranchesReviewTests

/// 分支整理、归档与基准分支比较：结论只来自结构化的 Git 结果，未知状态不能当作已合并。
@MainActor
struct BranchesReviewTests {
    /// 列表按与基准的比较筛选与排序；换选分支时先撤下上一个分支的比较；变更集的全部展开与折叠随分支与基准切换重置；
    /// 归档带待审阅标记并可撤销；Update Branch 合并父分支；列表的选中、读屏、基准菜单与轻扫删除。
    @Test("分支整理的比较、筛选、归档与 Update Branch")
    func reviewSession() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        try await prepareBranches(runner: runner, in: directory)

        let session = RepositorySession(makeRunner: { _ in runner })
        defer { session.close() }

        session.display(location)
        await reload(session)

        // 基准默认是 main；比较完成前没有结论，不算能合并
        let review = session.branchesReview
        review.update(
            snapshot: session.history.snapshot,
            head: session.status?.branch.head,
            runner: runner
        )

        #expect(review.base?.id == "refs/heads/main")
        #expect(review.items(conditions: [:], search: "", order: order(.mergeable), staleMonths: 3).isEmpty)

        await until { !review.isComparing }
        #expect(review.comparisons.count == 3)

        let ids = { (filter: BranchesReviewFilter) in
            review.items(
                conditions: session.history.conditions,
                search: "",
                order: order(filter),
                staleMonths: 3
            )
            .map(\.id)
        }

        #expect(ids(.mergeable) == ["refs/heads/feature/改名'x'"])
        #expect(ids(.mergeConflicts) == ["refs/heads/conflict"])
        #expect(ids(.trackingError).isEmpty)
        #expect(ids(.all).count == 3)

        // 按分支名搜索不区分大小写；降序按名称倒排
        #expect(
            review.items(conditions: [:], search: "CONF", order: order(.all), staleMonths: 3).map(\.id)
                == ["refs/heads/conflict"]
        )

        #expect(
            review.items(
                conditions: [:],
                search: "",
                order: BranchesReviewOrder(filter: .all, sort: .name, ascending: false),
                staleMonths: 3
            )
            .map(\.reference.name) == ["merged", "feature/改名'x'", "conflict"]
        )

        // 单选后详情从分叉点比较到分支顶端
        review.selectedIDs = ["refs/heads/conflict"]
        await until { review.comparison.isActive }

        #expect(review.comparison.target?.title == "conflict")
        #expect(review.comparison.base?.title == "main")

        // 换选别的分支：上一个分支的提交、改动、文件选区与提交选区当场撤下，算出分叉点后再比较新选的分支
        review.comparison.fileSelection.click("a.txt", extending: false, toggling: false, order: ["a.txt"])
        review.comparison.selectedCommitIDs = ["c1"]
        review.selectedIDs = ["refs/heads/merged"]

        #expect(!review.comparison.isActive)
        #expect(review.comparison.commits.isEmpty && review.comparison.changes.isEmpty)
        #expect(review.comparison.fileSelection == ChangesetFileSelection())
        #expect(review.comparison.selectedCommitIDs.isEmpty)

        await until { review.comparison.target?.title == "merged" }

        try await checkChangesetExpansion(session: session)
        try await archiveAndUndo(session: session)
        try await updateBranch(session: session)
        try checkListRules(session: session)
    }

}

// MARK: - Steps

extension BranchesReviewTests {
    /// 自动归档写入待审阅标记，撤销后分支回到 Branches 分组并清除标记。
    private func archiveAndUndo(session: RepositorySession) async throws {
        // 已并入 main、但不陈旧也没有已合并请求的分支不是归档建议
        #expect(session.archiveCandidates(automatic: true, staleMonths: 3).isEmpty)

        let stale = try await addStaleBranch(session: session)

        // 建议归档的只有陈旧的分支；当前分支 main 是基准分支，不在其中
        #expect(session.archiveCandidates(automatic: true, staleMonths: 3).map(\.id) == [stale.id])

        session.archive([stale], automatic: true)
        await waitForWrite(session)

        #expect(session.history.snapshot?.metadata(for: stale.id).needsArchiveReview ?? false)
        #expect(session.branchesReview.archivedBranches == [stale.id])
        #expect(session.archiveCandidates(automatic: true, staleMonths: 3).isEmpty)

        session.undoArchive()
        await waitForWrite(session)

        #expect(!(session.history.snapshot?.metadata(for: stale.id).isArchived ?? true))
        #expect(!(session.history.snapshot?.metadata(for: stale.id).needsArchiveReview ?? true))
        #expect(session.branchesReview.archivedBranches == nil)
    }

    /// 在 main 上补一个提交时间为 2000 年的分支 `stale`，刷新后返回它。
    private func addStaleBranch(session: RepositorySession) async throws -> RepositoryReference {
        let runner = try #require(session.runner)

        // 提交时间固定在 2000 年，按顶端提交的时间判断一定陈旧
        let date = "2000-01-01T00:00:00Z"
        let dated = GitRunner(
            location: runner.location,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_AUTHOR_DATE": date,
                "GIT_COMMITTER_DATE": date,
            ])
        )

        // 不动 HEAD 与工作区，直接在 main 的树上建提交
        let output = try await dated.run(["commit-tree", "-p", "main", "-m", "stale", "main^{tree}"])
        let commit = String(decoding: output, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        _ = try await dated.run(["branch", "stale", commit])

        await reload(session)
        #expect(session.history.conditions["refs/heads/stale"] != nil)

        return try #require(session.history.branches.first { $0.id == "refs/heads/stale" })
    }

    /// 设了父分支的分支可以用父分支更新：合并后 HEAD 切到它，父分支的提交并入。
    private func updateBranch(session: RepositorySession) async throws {
        let feature = try #require(session.history.branches.first { $0.name == "feature/改名'x'" })
        let main = try #require(session.history.branches.first { $0.id == "refs/heads/main" })

        #expect(!session.canUpdateBranch(feature))

        let runner = try #require(session.runner)
        try await RepositoryReferences(runner: runner).setParent(main.id, of: feature.id)
        await reload(session)

        #expect(session.parentBranch(of: feature)?.id == main.id)
        #expect(session.canUpdateBranch(feature))

        session.updateBranch(feature, rebase: false)
        await waitForWrite(session)
        #expect(session.status?.branch.head == "feature/改名'x'")

        let ancestor = try await runner.execute(
            ["merge-base", "--is-ancestor", main.objectID, "HEAD"],
            acceptedExitCodes: [0, 1]
        )

        #expect(ancestor.exitCode == 0)
    }

}

// MARK: - Helpers

extension BranchesReviewTests {
    /// main 之外三个分支：已并入、能干净合并（名字带中文与引号，含两份新增文件）与会冲突；main 随后前进一个提交。
    func prepareBranches(runner: GitRunner, in directory: URL) async throws {
        try Data("base\n".utf8).write(to: directory.appending(path: "file.txt"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])
        _ = try await runner.run(["branch", "merged"])

        _ = try await runner.run(["switch", "-q", "-c", "conflict"])
        try Data("conflict\n".utf8).write(to: directory.appending(path: "file.txt"))
        _ = try await runner.run(["commit", "-q", "-am", "conflict"])

        _ = try await runner.run(["switch", "-q", "-c", "feature/改名'x'", "main"])
        try Data("other\n".utf8).write(to: directory.appending(path: "other.txt"))
        try Data("extra\n".utf8).write(to: directory.appending(path: "extra.txt"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "feature"])

        _ = try await runner.run(["switch", "-q", "main"])
        try Data("main\n".utf8).write(to: directory.appending(path: "file.txt"))
        _ = try await runner.run(["commit", "-q", "-am", "main"])
    }

    /// 只有筛选项不同的顺序。
    private func order(_ filter: BranchesReviewFilter) -> BranchesReviewOrder {
        BranchesReviewOrder(filter: filter, sort: .name, ascending: true)
    }

    /// 指向同一个提交、带指定时间的本地分支。
    func reference(_ id: String, date: Date?) -> RepositoryReference {
        RepositoryReference(
            id: id,
            objectID: String(repeating: "a", count: 40),
            objectType: "commit",
            upstream: nil,
            upstreamRemote: nil,
            upstreamBranch: nil,
            symbolicTarget: nil,
            date: date
        )
    }

    /// 完整刷新会话，等刷新与它带起的 History 读取都结束。
    func reload(_ session: RepositorySession) async {
        session.refresh(full: true)
        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }
    }

    /// 等写操作、随后的完整刷新与它带起的 History 读取都结束。
    func waitForWrite(_ session: RepositorySession) async {
        await session.writeTask?.value
        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }
    }

}
