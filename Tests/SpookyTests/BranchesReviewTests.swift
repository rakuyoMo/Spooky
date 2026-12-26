import Foundation
import SpookyDomain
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

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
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
        #expect(review.items(conditions: [:], order: order(.mergeable), staleMonths: 3).isEmpty)

        await until { !review.isComparing }
        #expect(review.comparisons.count == 3)

        let ids = { (filter: BranchesReviewFilter) in
            review.items(
                conditions: session.history.conditions,
                order: order(filter),
                staleMonths: 3
            )
            .map(\.id)
        }

        #expect(ids(.mergeable) == ["refs/heads/feature/改名'x'"])
        #expect(ids(.mergeConflicts) == ["refs/heads/conflict"])
        #expect(ids(.trackingError).isEmpty)
        #expect(ids(.all).count == 3)

        // 降序按名称倒排
        #expect(
            review.items(
                conditions: [:],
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

    /// 分支整理支持以 `origin` 远端分支作基准与对照：算出正确比较结果与 PR 匹配，排除 `origin/HEAD` 与其它远端，
    /// 远端分支按提交时间判断陈旧，不进入归档建议、不可通过 `deleteCommand` 或轻扫删除，右键菜单只保留安全操作。
    @Test("分支整理支持 origin 远端分支对照、PR 匹配与安全操作守卫")
    func originRemoteBranches() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        try await prepareRemoteScenario(runner: runner, in: directory)

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { session.close() }

        session.display(location)
        await reload(session)

        let snapshot = session.history.snapshot
        #expect(
            BranchesReviewState.originRemoteBranches(in: snapshot).map(\.id).sorted()
                == [
                    "refs/remotes/origin/main",
                    "refs/remotes/origin/remote-conflict",
                    "refs/remotes/origin/remote-pr",
                ]
        )

        // 切到 origin/main 作基准后重新比较：本地分支与 origin 远端分支一并对比，origin/HEAD 与 upstream 不混入
        let review = session.branchesReview
        review.update(snapshot: snapshot, head: session.status?.branch.head, runner: runner)
        await until { !review.isComparing }

        review.selectBase("refs/remotes/origin/main")
        #expect(review.base?.id == "refs/remotes/origin/main")
        await until { !review.isComparing }

        let request = samplePullRequest(branch: "remote-pr")
        let items = review.items(
            conditions: session.history.conditions,
            order: order(.all),
            staleMonths: 3,
            pullRequests: ["remote-pr": request]
        )

        try checkRemoteItems(items, session: session, request: request)

        let remotePR = try #require(items.first { $0.id == "refs/remotes/origin/remote-pr" })
        checkRemoteSafety(session: session, items: items, remotePR: remotePR)
        try checkRemoteMenus(session: session, items: items)
        checkRemoteOnlyBaseFallback(runner: runner)
    }

}

// MARK: - Steps

extension BranchesReviewTests {
    /// 核对远端分支在列表里的比较结果、PR 匹配、陈旧筛选与跟踪错误过滤。
    private func checkRemoteItems(
        _ items: [BranchesReviewItem],
        session: RepositorySession,
        request: PullRequest
    ) throws {
        let review = session.branchesReview

        #expect(Set(items.map(\.id)) == [
            "refs/heads/main",
            "refs/remotes/origin/remote-conflict",
            "refs/remotes/origin/remote-pr",
        ])

        let remotePR = try #require(items.first { $0.id == "refs/remotes/origin/remote-pr" })
        let remoteConflict = try #require(items.first { $0.id == "refs/remotes/origin/remote-conflict" })
        #expect(remotePR.pullRequest?.id == request.id)
        #expect(remotePR.comparison?.merge == .clean)

        var hasConflicts = false

        if case .conflicts = remoteConflict.comparison?.merge {
            hasConflicts = true
        }

        #expect(hasConflicts)

        let withPR = review.items(
            conditions: session.history.conditions,
            order: order(.withPullRequest),
            staleMonths: 3,
            pullRequests: ["remote-pr": request]
        )
        #expect(withPR.map(\.id) == ["refs/remotes/origin/remote-pr"])

        let trackingError = review.items(
            conditions: session.history.conditions,
            order: order(.trackingError),
            staleMonths: 3
        )
        #expect(trackingError.isEmpty)

        // 远端分支陈旧筛选按顶端提交时间判断：2000 年的 remote-conflict 为陈旧
        let stale = review.items(
            conditions: session.history.conditions,
            order: order(.stale),
            staleMonths: 3
        )
        #expect(stale.map(\.id) == ["refs/remotes/origin/remote-conflict"])
    }

    /// 核对远端分支不会进入归档建议，也不能经 `deleteCommand` 或轻扫删除。
    private func checkRemoteSafety(
        session: RepositorySession,
        items: [BranchesReviewItem],
        remotePR: BranchesReviewItem
    ) {
        let candidates = session.archiveCandidates(automatic: false, staleMonths: 3)
        let allLocal = candidates.allSatisfy(\.isLocal)
        #expect(allLocal)

        let list = BranchesReviewListView(session: session) { _ in }
        session.branchesReview.selectedIDs = ["refs/remotes/origin/remote-pr"]
        #expect(list.deleteCommand(items) == nil)
        session.branchesReview.selectedIDs = ["refs/heads/main", "refs/remotes/origin/remote-pr"]
        #expect(list.deleteCommand(items) == nil)

        var deletedLocal = false
        session.onReferenceRequest = {
            if case .deleteBranches = $0 { deletedLocal = true }
        }
        list.deleteBySwipe(remotePR.reference)
        #expect(!deletedLocal)
    }

    /// 仓库没有任何本地分支时，基准回退到 `origin` 下的默认基准分支，排除非 `origin` 远端与 `origin/HEAD`。
    private func checkRemoteOnlyBaseFallback(runner: GitRunner) {
        let state = BranchesReviewState()
        let commit = String(repeating: "a", count: 40)
        let snapshot = ReferenceSnapshot(
            references: [
                RepositoryReference(
                    id: "refs/remotes/upstream/main",
                    objectID: commit,
                    objectType: "commit",
                    upstream: nil,
                    upstreamRemote: nil,
                    upstreamBranch: nil,
                    symbolicTarget: nil
                ),
                RepositoryReference(
                    id: "refs/remotes/origin/HEAD",
                    objectID: commit,
                    objectType: "commit",
                    upstream: nil,
                    upstreamRemote: nil,
                    upstreamBranch: nil,
                    symbolicTarget: "refs/remotes/origin/main"
                ),
                RepositoryReference(
                    id: "refs/remotes/origin/feature",
                    objectID: commit,
                    objectType: "commit",
                    upstream: nil,
                    upstreamRemote: nil,
                    upstreamBranch: nil,
                    symbolicTarget: nil
                ),
                RepositoryReference(
                    id: "refs/remotes/origin/main",
                    objectID: commit,
                    objectType: "commit",
                    upstream: nil,
                    upstreamRemote: nil,
                    upstreamBranch: nil,
                    symbolicTarget: nil
                ),
            ],
            remotes: [RepositoryRemote(name: "origin"), RepositoryRemote(name: "upstream")]
        )

        state.update(snapshot: snapshot, head: nil, runner: runner)
        #expect(state.base?.id == "refs/remotes/origin/main")
    }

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

    /// 准备含 `origin` 远端分支、`origin/HEAD` 与 `upstream` 远端的仓库现场。
    private func prepareRemoteScenario(runner: GitRunner, in directory: URL) async throws {
        try Data("base\n".utf8).write(to: directory.appending(path: "file.txt"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])

        let root = String(decoding: try await runner.run(["rev-parse", "HEAD"]), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)

        // 配置 origin 与 upstream 两个远端：origin/main 随后前进修改 file.txt，与基于 root 的 remote-conflict 形成冲突
        _ = try await runner.run(["config", "--local", "remote.origin.url", "https://example.com/repo.git"])
        _ = try await runner.run(["config", "--local", "remote.upstream.url", "https://example.com/upstream.git"])
        _ = try await runner.run(["update-ref", "refs/remotes/upstream/main", root])

        _ = try await runner.run(["switch", "-q", "-c", "tmp-pr", "main"])
        try Data("pr\n".utf8).write(to: directory.appending(path: "pr.txt"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "pr"])
        let prCommit = String(decoding: try await runner.run(["rev-parse", "HEAD"]), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        _ = try await runner.run(["update-ref", "refs/remotes/origin/remote-pr", prCommit])

        // 构造提交时间为 2000 年且改动同一文件的冲突远端提交，再删除临时本地分支只留远端引用
        _ = try await runner.run(["switch", "-q", "main"])
        _ = try await runner.run(["branch", "-D", "tmp-pr"])
        try Data("conflict\n".utf8).write(to: directory.appending(path: "file.txt"))
        _ = try await runner.run(["add", "-A"])

        let tree = String(decoding: try await runner.run(["write-tree"]), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        _ = try await runner.run(["reset", "--hard", "-q", root])

        let dated = GitRunner(
            location: runner.location,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_AUTHOR_DATE": "2000-01-01T00:00:00Z",
                "GIT_COMMITTER_DATE": "2000-01-01T00:00:00Z",
            ])
        )
        let conflictCommit = String(
            decoding: try await dated.run(["commit-tree", "-p", root, "-m", "remote-conflict", tree]),
            as: UTF8.self
        )
        .trimmingCharacters(in: .whitespacesAndNewlines)
        _ = try await dated.run(["update-ref", "refs/remotes/origin/remote-conflict", conflictCommit])

        // 推进 origin/main 并设置 origin/HEAD，使 origin/main 与 origin/remote-conflict 形成内容冲突
        try Data("origin-main\n".utf8).write(to: directory.appending(path: "file.txt"))
        _ = try await runner.run(["commit", "-q", "-am", "origin-main"])
        let originMainCommit = String(decoding: try await runner.run(["rev-parse", "HEAD"]), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        _ = try await runner.run(["update-ref", "refs/remotes/origin/main", originMainCommit])
        _ = try await runner.run(["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"])
        _ = try await runner.run(["reset", "--hard", "-q", root])
    }

    /// 核对远端分支右键菜单：单选冲突不附带本地解决冲突，全远端多选提供删除与比较，混选只提供比较。
    private func checkRemoteMenus(session: RepositorySession, items: [BranchesReviewItem]) throws {
        let main = try #require(items.first { $0.id == "refs/heads/main" })
        let remotePR = try #require(items.first { $0.id == "refs/remotes/origin/remote-pr" })
        let remoteConflict = try #require(items.first { $0.id == "refs/remotes/origin/remote-conflict" })
        let review = session.branchesReview

        review.selectedIDs = [remoteConflict.id]
        let singleRemote = HostedMenu(BranchesReviewMenu(session: session, item: remoteConflict, items: items) { _ in })
        #expect(!singleRemote.titles.contains(AppLocalization.text("review.resolveConflicts")))

        review.selectedIDs = [remoteConflict.id, remotePR.id]
        let multiRemote = HostedMenu(BranchesReviewMenu(session: session, item: remotePR, items: items) { _ in })
        #expect(multiRemote.titles == [
            AppLocalization.text("branch.deleteRemoteMenu.multiple", 2),
            "",
            AppLocalization.text("reference.compareMenuPair", "origin/remote-conflict", "origin/remote-pr"),
        ])

        review.selectedIDs = [main.id, remotePR.id]
        let mixed = HostedMenu(BranchesReviewMenu(session: session, item: main, items: items) { _ in })
        #expect(mixed.titles == [
            AppLocalization.text("reference.compareMenuPair", "main", "origin/remote-pr"),
        ])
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

    /// 构造一个打开着的示例 Pull Request，用于核对远端分支匹配。
    private func samplePullRequest(branch: String) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "org/repo", number: 42),
            title: "Remote PR",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "alice", name: "Alice"),
            createdAt: Date(),
            updatedAt: Date(),
            source: PullRequestBranch(project: "org/repo", branch: branch, sha: "deadbeef"),
            target: PullRequestBranch(project: "org/repo", branch: "main", sha: "deadbeef")
        )
    }

}
