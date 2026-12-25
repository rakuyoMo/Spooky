import Foundation
import SpookyDomain
import SpookyServices
import Testing
import TestSupport

// MARK: - HeadlessBranchesReviewTests

/// 验证分支整理无头状态机经 UniFFI 桥接至 Swift 的契约（零 AppKit、零窗口、零墙钟等待）。
@Suite("无头分支整理状态机契约")
@MainActor
struct HeadlessBranchesReviewTests {
    /// 验证 `RepositoryEngineHandle` 挂载 `branchesReview` 后发布 `branchesReviewUpdated` 标量事件并在关闭时清空。
    @Test("句柄分支整理子引擎发布 branchesReviewUpdated 事件与关闭清理")
    func repositoryHandleEmitsBranchesReviewEvents() async {
        let engine = CoreEngine(persistence: InMemoryPersistence())
        defer { engine.close() }

        let handle = engine.openRepositoryHandle()
        handle.open(.local(path: "/tmp/branches-review-events"))

        let stream = handle.events()
        let snapshot = Self.sampleSnapshot()

        let plan = handle.branchesReview.updateSnapshot(snapshot, head: "main", hasRunner: false)

        if case .cleared = plan {
            // 无执行器时清空比较缓存但仍发布状态修订事件
        } else {
            Issue.record("无执行器更新快照应返回 .cleared 规划")
        }

        handle.branchesReview.setArchivedBranches(["refs/heads/feat-2"])
        #expect(handle.branchesReview.archivedBranches == ["refs/heads/feat-2"])

        handle.close()

        var observedCounts: [Int] = []

        for await event in stream {
            if case .branchesReviewUpdated(_, let itemCount) = event {
                observedCounts.append(itemCount)
            }
        }

        #expect(!observedCounts.isEmpty)
        #expect(observedCounts.contains(3))
        #expect(handle.branchesReview.archivedBranches == nil)
    }

    /// 验证分支整理工具栏搜索范围状态机：分支名子序列过滤、单选切换至提交 / 变更集、多选回退与清空。
    @Test("分支整理搜索范围状态机、子序列过滤与多选回退")
    func searchScopeStateMachineAndSubsequenceFiltering() {
        let engine = HeadlessBranchesReviewStateEngine(persistence: InMemoryPersistence())
        let snapshot = Self.sampleSnapshot()

        _ = engine.updateSnapshot(snapshot, head: "main", hasRunner: false)

        // 默认分支名搜索，未选或选多条时无法切入提交 / 变更集范围
        #expect(engine.searchesBranchNames)
        #expect(engine.isSearchEnabled)
        #expect(!engine.selectSearchScope(.commit(.message)).accepted)

        // 不区分大小写子序列匹配同时命中本地与 origin 远端分支
        _ = engine.updateSearchText("ft1")
        let filtered = engine.listItems(
            conditions: [],
            filter: .all,
            sort: .name,
            ascending: true,
            staleMonths: 3
        )
        #expect(filtered.items.map(\.reference.id) == ["refs/heads/feat-10", "refs/remotes/origin/fast-track-1"])

        // 单选后允许切换到提交与变更集范围，且保留原分支名搜索文本
        _ = engine.setSelectedIDs(["refs/heads/feat-2"], hasRunner: false)
        engine.comparison.open(
            base: HeadlessComparisonSide(id: String(repeating: "a", count: 40), title: "main"),
            target: HeadlessComparisonSide(id: String(repeating: "b", count: 40), title: "feat-2")
        )

        let commitOutcome = engine.selectSearchScope(.commit(.author))
        #expect(commitOutcome.accepted)
        #expect(!engine.searchesBranchNames)
        #expect(engine.branchSearchText == "ft1")

        let textOutcome = engine.updateSearchText("alice")
        #expect(textOutcome.activeText == "alice")
        #expect(textOutcome.switchedTab == .commits)

        // 多选立即回退至分支名搜索并恢复保留的分支名查询
        _ = engine.setSelectedIDs(["refs/heads/feat-2", "refs/heads/feat-10"], hasRunner: false)
        #expect(engine.searchesBranchNames)
        #expect(engine.activeSearchText == "ft1")

        engine.clearSearch()
        #expect(engine.branchSearchText.isEmpty)
        #expect(engine.searchesBranchNames)
    }

    /// 验证过滤、自然序排序、按时间排序与手动 / 自动归档候选筛选跨 FFI 桥接往返。
    @Test("自然排序、过滤与归档候选桥接")
    func filteringNaturalSortAndArchiveCandidates() {
        let engine = HeadlessBranchesReviewStateEngine(persistence: InMemoryPersistence())
        let snapshot = Self.sampleSnapshot()

        _ = engine.updateSnapshot(snapshot, head: "main", hasRunner: false)

        // 自然序排列：feat-2 排在 feat-10 之前，本地与远端各自成组
        let natural = engine.listItems(
            conditions: [],
            filter: .all,
            sort: .name,
            ascending: true,
            staleMonths: 3
        )
        #expect(natural.localCount == 2)
        #expect(natural.remoteCount == 1)
        #expect(natural.items.map(\.reference.id) == [
            "refs/heads/feat-2",
            "refs/heads/feat-10",
            "refs/remotes/origin/fast-track-1",
        ])

        // 结合陈旧时间与已合并 PR 核对筛选与归档候选（排除远端分支）
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        let staleDate = now.addingTimeInterval(-60 * 60 * 24 * 200)
        let freshDate = now.addingTimeInterval(-60 * 60 * 24 * 5)

        let conditions = [
            Self.makeCondition("refs/heads/feat-2", date: staleDate, missingUpstream: "refs/remotes/origin/gone"),
            Self.makeCondition("refs/heads/feat-10", date: freshDate),
            Self.makeCondition("refs/remotes/origin/fast-track-1", date: staleDate),
        ]

        let staleOnly = engine.listItems(
            conditions: conditions,
            filter: .stale,
            sort: .name,
            ascending: true,
            staleMonths: 3,
            now: now
        )
        #expect(staleOnly.items.map(\.reference.id) == ["refs/heads/feat-2", "refs/remotes/origin/fast-track-1"])

        let trackingErrors = engine.listItems(
            conditions: conditions,
            filter: .trackingError,
            sort: .name,
            ascending: true,
            staleMonths: 3,
            now: now
        )
        #expect(trackingErrors.items.map(\.reference.id) == ["refs/heads/feat-2"])

        let mergedPR = Self.mergedPullRequest(branch: "feat-10", date: freshDate)
        let candidates = engine.archiveCandidates(
            automatic: false,
            conditions: conditions,
            staleMonths: 3,
            pullRequests: ["feat-10": mergedPR],
            now: now
        )
        #expect(Set(candidates.map(\.id)) == ["refs/heads/feat-2", "refs/heads/feat-10"])
    }
}

// MARK: - Helpers

extension HeadlessBranchesReviewTests {
    /// 构造测试用 ``BranchCondition``。
    private static func makeCondition(
        _ reference: String,
        date: Date,
        missingUpstream: String? = nil
    ) -> BranchCondition {
        BranchCondition(
            reference: reference,
            lastUpdated: date,
            missingUpstream: missingUpstream,
            isBase: false
        )
    }

    /// 构造指定源分支的已合并 Pull Request。
    private static func mergedPullRequest(branch: String, date: Date) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "owner/repo", number: 9),
            title: "Done",
            body: "",
            state: .merged,
            isDraft: false,
            author: HostingUser(username: "alice", name: nil),
            createdAt: date,
            updatedAt: date,
            source: PullRequestBranch(project: "owner/repo", branch: branch, sha: String(repeating: "c", count: 40)),
            target: PullRequestBranch(project: "owner/repo", branch: "main", sha: String(repeating: "a", count: 40))
        )
    }

    /// 构造含基准分支 `main`、两个本地分支 `feat-10` / `feat-2` 及一个 `origin` 远端分支的测试快照。
    private static func sampleSnapshot() -> HeadlessBranchesReviewSnapshotInput {
        let shaA = String(repeating: "a", count: 40)
        let shaB = String(repeating: "b", count: 40)
        let shaC = String(repeating: "c", count: 40)
        let shaD = String(repeating: "d", count: 40)

        let references = [
            makeReference(id: "refs/heads/main", objectID: shaA),
            makeReference(id: "refs/heads/feat-10", objectID: shaC),
            makeReference(
                id: "refs/heads/feat-2",
                objectID: shaB,
                upstream: "refs/remotes/origin/gone",
                upstreamRemote: "origin",
                upstreamBranch: "gone"
            ),
            makeReference(
                id: "refs/remotes/origin/HEAD",
                objectID: shaA,
                symbolicTarget: "refs/remotes/origin/main"
            ),
            makeReference(id: "refs/remotes/origin/fast-track-1", objectID: shaD),
        ]

        return HeadlessBranchesReviewSnapshotInput(
            references: references,
            remotes: ["origin"],
            metadata: [:]
        )
    }

    /// 构造测试用 ``RepositoryReference``。
    private static func makeReference(
        id: String,
        objectID: String,
        upstream: String? = nil,
        upstreamRemote: String? = nil,
        upstreamBranch: String? = nil,
        symbolicTarget: String? = nil
    ) -> RepositoryReference {
        RepositoryReference(
            id: id,
            objectID: objectID,
            objectType: "commit",
            upstream: upstream,
            upstreamRemote: upstreamRemote,
            upstreamBranch: upstreamBranch,
            symbolicTarget: symbolicTarget
        )
    }
}
