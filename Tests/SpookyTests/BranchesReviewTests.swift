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

        // 换选别的分支：上一个分支的提交、改动与文件选区当场撤下，算出分叉点后再比较新选的分支
        review.comparison.fileSelection.click("a.txt", extending: false, toggling: false, order: ["a.txt"])
        review.selectedIDs = ["refs/heads/merged"]

        #expect(!review.comparison.isActive)
        #expect(review.comparison.commits.isEmpty && review.comparison.changes.isEmpty)
        #expect(review.comparison.fileSelection == ChangesetFileSelection())

        await until { review.comparison.target?.title == "merged" }

        try await checkChangesetExpansion(session: session)
        try await archiveAndUndo(session: session)
        try await updateBranch(session: session)
        try checkListRules(session: session)
    }

    /// 打开 Compare Branches 后插入分叉点行、置灰父分支的提交；没有新提交的分支只有一行说明；两种行记下基准是不是父分支，据此取文案；
    /// 没有父分支或父分支已删除时，默认基准取标准名的基准分支（含 trunk），再取引用名排第一的其它本地分支，当前分支不优先。
    @Test("与基准分支比较的表格行与默认基准")
    func compareRows() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        try await prepareBranches(runner: runner, in: directory)

        // conflict 的父分支是 main；merged 没有父分支，比较时默认取标准名的 main
        try await RepositoryReferences(runner: runner).setParent("refs/heads/main", of: "refs/heads/conflict")

        let defaults = try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path))
        defaults.set(true, forKey: RepositoryHistoryState.comparesBranchesKey)

        let session = RepositorySession(makeRunner: { _ in runner })
        defer { session.close() }

        session.history.persistence = UserDefaultsPersistence(defaults: defaults)
        session.display(location)
        await reload(session)

        // 有自己提交的分支：分叉点行插在分叉点提交之前，分叉点及其祖先置灰
        session.history.selectedReference = "refs/heads/conflict"
        await waitForComparison(session)

        let fork = try #require(session.history.baseComparison?.forkPoint)
        let index = try #require(session.history.rows.firstIndex(of: .forkPoint("main", isParent: true)))

        #expect(session.history.rows[index + 1].commit?.id == fork)
        #expect(session.history.parentCommits.contains(fork))
        #expect(session.history.baseComparison?.comparison?.divergence.behind == 1)

        // 顶端就是分叉点的分支没有新提交；基准是默认取的，不是父分支
        session.history.selectedReference = "refs/heads/merged"
        await waitForComparison(session)

        #expect(session.history.rows.first == .noNewCommits("main", isParent: false))

        // 关掉比较后恢复普通的表格行。关掉的设置写进另一个偏好域：覆盖已有的值后立即读取，可能仍读到旧值
        let closed = try #require(UserDefaults(suiteName: directory.appending(path: "compare-off").path))
        closed.set(false, forKey: RepositoryHistoryState.comparesBranchesKey)
        session.history.persistence = UserDefaultsPersistence(defaults: closed)
        session.history.loadBaseComparison()

        #expect(session.history.baseComparison == nil)

        // 只剩提交与日期分组的标题，没有分叉点与没有新提交的行
        #expect(!session.history.rows.contains { ["fork-point", "no-new-commits"].contains($0.id) })

        try await checkDefaultBase(session, runner: runner)
    }

    /// 归档建议只收陈旧与请求已合并的分支，排除基准分支、置顶与已归档的分支；自动归档还排除勾了跳过的分支；每天只检查一次。
    @Test("归档建议与每日检查")
    func archiveCandidates() throws {
        let date = Date(timeIntervalSince1970: 1_700_000_000)
        let old = date.addingTimeInterval(-400 * 24 * 60 * 60)
        let references = ["main", "requested", "stale", "pinned", "skipped", "archived", "active"].map {
            reference("refs/heads/" + $0, date: $0 == "active" || $0 == "requested" ? date : old)
        }

        let snapshot = ReferenceSnapshot(
            references: references,
            remotes: [],
            metadata: [
                "refs/heads/pinned": BranchMetadata(isPinned: true),
                "refs/heads/archived": BranchMetadata(isArchived: true),
                "refs/heads/skipped": {
                    var metadata = BranchMetadata()
                    metadata.skipsAutoArchive = true
                    return metadata
                }(),
            ]
        )

        var conditions: [String: BranchCondition] = [:]

        for reference in references {
            conditions[reference.id] = BranchCondition(
                reference: reference.id,
                lastUpdated: reference.date,
                missingUpstream: nil,
                isBase: reference.name == "main"
            )
        }

        let manual = BranchArchiving.candidates(
            in: snapshot,
            conditions: conditions,
            staleMonths: 3,
            automatic: false,
            mergedOnServer: ["refs/heads/requested"],
            now: date
        )

        #expect(manual.map(\.name) == ["requested", "skipped", "stale"])

        let automatic = BranchArchiving.candidates(
            in: snapshot,
            conditions: conditions,
            staleMonths: 3,
            automatic: true,
            mergedOnServer: ["refs/heads/requested"],
            now: date
        )

        #expect(automatic.map(\.name) == ["requested", "stale"])

        // 每个仓库各自记录检查时刻，满一天才再检查
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-archive-" + UUID().uuidString)
        let defaults = try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path))
        defer { try? FileManager.default.removeItem(at: directory) }
        let repository = RepositoryLocation.remote(host: "spooky-test", path: "/仓库 'x'")

        #expect(BranchArchiving.isDue(for: repository, defaults: defaults, now: date))
        BranchArchiving.recordCheck(for: repository, defaults: defaults, now: date)
        let hourLater = date.addingTimeInterval(3600)
        let dayLater = date.addingTimeInterval(86_400)

        #expect(!BranchArchiving.isDue(for: repository, defaults: defaults, now: hourLater))
        #expect(BranchArchiving.isDue(for: repository, defaults: defaults, now: dayLater))
        #expect(BranchArchiving.isDue(for: .local(path: "/other"), defaults: defaults, now: date))
    }

    /// 还在比较或无法检查的分支不算能合并或有冲突，陈旧与活跃按阈值互补；
    /// 打开着的请求才算有请求，不知道请求状态时两项请求筛选都不满足。
    @Test("筛选不把未知状态当作已知")
    func unknownStatus() {
        let now = Date(timeIntervalSince1970: 1_700_000_000)
        let branch = reference("refs/heads/topic", date: now.addingTimeInterval(-200 * 24 * 60 * 60))
        let condition = BranchCondition(
            reference: branch.id,
            lastUpdated: branch.date,
            missingUpstream: "refs/remotes/origin/topic",
            isBase: false
        )

        let pending = BranchesReviewItem(reference: branch, comparison: nil, condition: condition)
        let unavailable = BranchesReviewItem(
            reference: branch,
            comparison: BranchComparison(
                divergence: ReferenceDivergence(ahead: 1, behind: 1),
                merge: .unavailable("fatal: refusing to merge unrelated histories")
            ),
            condition: condition
        )

        for item in [pending, unavailable] {
            for filter in [BranchesReviewFilter.mergeable, .mergeConflicts] {
                #expect(!BranchesReviewState.matches(item, filter: filter, staleMonths: 3, now: now))
            }
        }

        #expect(BranchesReviewState.matches(pending, filter: .trackingError, staleMonths: 3, now: now))
        #expect(BranchesReviewState.matches(pending, filter: .stale, staleMonths: 3, now: now))
        #expect(!BranchesReviewState.matches(pending, filter: .active, staleMonths: 3, now: now))
        #expect(BranchesReviewState.matches(pending, filter: .active, staleMonths: 12, now: now))

        checkPullRequestFilters(branch: branch, now: now)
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

    /// conflict 的父分支已删除：标准名只剩 trunk 时取它；没有标准名时取引用名排第一的其它本地分支，HEAD 所在的 merged 排在后面也不优先。
    private func checkDefaultBase(_ session: RepositorySession, runner: GitRunner) async throws {
        _ = try await runner.run(["config", "branch.conflict.spooky-parent", "refs/heads/gone"])
        _ = try await runner.run(["branch", "-m", "main", "trunk"])
        await reload(session)

        let conflict = try #require(session.history.branches.first { $0.id == "refs/heads/conflict" })

        #expect(session.history.snapshot?.metadata(for: conflict.id).parent != nil)
        #expect(session.history.defaultBase(for: conflict)?.name == "trunk")

        _ = try await runner.run(["switch", "-q", "merged"])
        _ = try await runner.run(["branch", "-D", "trunk"])
        await reload(session)

        #expect(session.history.defaultBase(for: conflict)?.name == "feature/改名'x'")
    }

    /// 打开着的请求才算有请求；没有账号、不知道请求状态时两项请求筛选都不满足。
    private func checkPullRequestFilters(branch: RepositoryReference, now: Date) {
        let open = Self.request(state: .open, sha: branch.objectID)
        let merged = Self.request(state: .merged, sha: branch.objectID)

        let item = { (request: PullRequest?) in
            BranchesReviewItem(reference: branch, comparison: nil, condition: nil, pullRequest: request)
        }

        let matches = { (request: PullRequest?, filter: BranchesReviewFilter, knows: Bool) in
            BranchesReviewState.matches(
                item(request),
                filter: filter,
                staleMonths: 3,
                now: now,
                knowsPullRequests: knows
            )
        }

        #expect(matches(open, .withPullRequest, true))
        #expect(matches(nil, .withoutPullRequest, true))
        #expect(matches(merged, .withoutPullRequest, true))

        // 没有账号时不能把未知当成有或没有请求
        #expect(!matches(nil, .withoutPullRequest, false))
        #expect(!matches(open, .withPullRequest, false))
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

    /// 选择分支后等表格的读取与基准比较都结束；比较在选择分支时开始，不在 `activeTasks` 里。
    private func waitForComparison(_ session: RepositorySession) async {
        await untilFinished { session.history.activeTasks }
        await session.history.comparisonTask?.value
    }
}

// MARK: - Fixtures

extension BranchesReviewTests {
    /// 源分支为 topic 的请求。
    fileprivate static func request(state: PullRequestState, sha: String) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "o/r", number: 12),
            title: "t",
            body: "",
            state: state,
            isDraft: false,
            author: HostingUser(username: "a", name: nil),
            createdAt: Date(),
            updatedAt: Date(),
            source: PullRequestBranch(project: "o/r", branch: "topic", sha: sha),
            target: PullRequestBranch(project: "o/r", branch: "main", sha: "")
        )
    }
}
