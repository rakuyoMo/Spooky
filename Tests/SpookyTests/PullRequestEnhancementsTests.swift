import Foundation
import SpookyDomain
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PullRequestEnhancementsTests

/// 讨论区时间线事件与标签聚合、列表与详情冲突状态、以及代码评审线程与 Diff 片段解析测试。
@MainActor
struct PullRequestEnhancementsTests {
    /// 核对时间线确定性排序、5 秒窗口内同操作者标签增删聚合同组，以及各类语义事件构建。
    @Test("讨论页时间线排序、标签 5 秒窗口聚合与多类事件建模")
    func timelineSortingAndLabelGrouping() {
        let base = Date(timeIntervalSince1970: 1_700_000_000)
        let alice = HostingUser(username: "alice", name: nil)
        let bob = HostingUser(username: "bob", name: nil)

        let bug = PullRequestLabel(name: "bug", color: "d73a4a")
        let docs = PullRequestLabel(name: "docs", color: "0075ca")
        let ui = PullRequestLabel(name: "ui", color: "a2eeef")

        // 同一操作者在 5 秒窗口内的连续增删标签应聚合成一组并保留首次出现顺序；
        // 不同操作者或超过 5 秒窗口的事件则各自独立成组。
        let labelEvents: [PullRequestEvent] = [
            PullRequestEvent(id: "e1", actor: alice, createdAt: base, kind: .labeled(bug)),
            PullRequestEvent(id: "e2", actor: alice, createdAt: base.addingTimeInterval(3), kind: .labeled(docs)),
            PullRequestEvent(id: "e3", actor: alice, createdAt: base.addingTimeInterval(5), kind: .unlabeled(ui)),
            PullRequestEvent(id: "e4", actor: alice, createdAt: base.addingTimeInterval(5), kind: .labeled(bug)),
            PullRequestEvent(id: "e5", actor: bob, createdAt: base.addingTimeInterval(6), kind: .labeled(ui)),
            PullRequestEvent(id: "e6", actor: alice, createdAt: base.addingTimeInterval(12), kind: .labeled(ui)),
        ]
        let events = labelEvents + Self.sampleSemanticEvents(actor: alice, reviewer: bob, base: base)

        // 同时间戳评论保持输入顺序，同时穿插代码评审线程与提交组
        let comments = [
            PullRequestComment(
                id: 1,
                author: alice,
                body: "First",
                createdAt: base.addingTimeInterval(10)
            ),
            PullRequestComment(
                id: 2,
                author: bob,
                body: "Second",
                createdAt: base.addingTimeInterval(10)
            ),
        ]

        let thread = Self.reviewThread(
            id: "thread-1",
            path: "Sources/A.swift",
            endLine: 4,
            createdAt: base.addingTimeInterval(13)
        )

        let commit = Self.historyCommit(date: base.addingTimeInterval(14))

        let timeline = PullRequestConversationItem.timeline(
            comments: comments,
            events: events,
            reviewThreads: [thread],
            commits: [commit]
        )

        // 第一组是 alice 的 5 秒聚合标签组，随后依次为 bob、评论1/2、alice 独立标签组、提交组、评审线程与其余事件
        let keys = timeline.map(\.key)
        #expect(keys.prefix(8) == [
            .event("e1"),
            .event("e5"),
            .comment(1),
            .comment(2),
            .event("e6"),
            .group(Calendar.current.startOfDay(for: commit.commitDate)),
            .reviewThread("thread-1"),
            .event("e7"),
        ])

        guard case .event(let mergedGroup) = timeline[0] else {
            Issue.record("首条时间线项应为聚合标签事件组")
            return
        }

        #expect(mergedGroup.addedLabels == [bug, docs])
        #expect(mergedGroup.removedLabels == [ui])
        #expect(mergedGroup.events.map(\.id) == ["e1", "e2", "e3", "e4"])
        #expect(timeline.allSatisfy { item in
            if case .event = item {
                return !item.isSelectable
            }

            return true
        })

        // 全部非标签事件均按原序保留在时间线中
        let nonLabelIDs = timeline.compactMap { item -> String? in
            guard case .event(let group) = item, !group.isLabelGroup else {
                return nil
            }

            return group.id
        }

        #expect(nonLabelIDs == (7 ... 21).map { "e\($0)" })
    }

    /// 核对有效冲突状态规则：非开放状态恒为 `.unknown`、详情回写覆盖列表、GitLab 列表自带冲突直出。
    @Test("有效冲突状态计算规则")
    func effectiveConflictStatusRules() throws {
        let activities = RepositoryActivities()
        let state = RepositoryPullRequestState(
            activities: activities,
            accounts: HostingAccounts(defaults: UserDefaults.standard, credentials: MemoryCredentials())
        )

        let gitlab = try #require(HostingInstance.gitlab(address: "https://gitlab.example.com"))
        let openGitLabConflicts = Self.pullRequest(
            instance: gitlab,
            project: "g/p",
            number: 1,
            state: .open,
            conflictStatus: .conflicts
        )
        #expect(state.effectiveConflictStatus(for: openGitLabConflicts) == .conflicts)

        // GitHub 列表初始为 `.unknown`，后台拉回详情后由 `conflictStatuses` 覆盖
        let openGitHubUnknown = Self.pullRequest(
            instance: .github,
            project: "o/r",
            number: 2,
            state: .open,
            conflictStatus: .unknown
        )
        #expect(state.effectiveConflictStatus(for: openGitHubUnknown) == .unknown)

        state.storeConflictStatus(.conflicts, for: openGitHubUnknown.id)
        #expect(state.effectiveConflictStatus(for: openGitHubUnknown) == .conflicts)

        // 已关闭或已合并请求即使缓存存在也恒返回 `.unknown`
        let closedPR = Self.pullRequest(
            instance: .github,
            project: "o/r",
            number: 2,
            state: .closed,
            conflictStatus: .conflicts
        )
        let mergedPR = Self.pullRequest(
            instance: gitlab,
            project: "g/p",
            number: 3,
            state: .merged,
            conflictStatus: .conflicts
        )
        #expect(state.effectiveConflictStatus(for: closedPR) == .unknown)
        #expect(state.effectiveConflictStatus(for: mergedPR) == .unknown)
    }

    /// 核对 GitHub 列表加载后自动并发查询开放 PR 冲突状态回写，以及切换远端和关闭仓库时清空缓存。
    @Test("GitHub 列表后台冲突回写、讨论区加载与切换远端清理")
    func githubConflictsAndDiscussionLoading() async throws {
        let projectA = "owner/repo-\(UUID().uuidString.lowercased())"
        let projectB = "owner/other-\(UUID().uuidString.lowercased())"

        EnhancementsServer.install(project: projectA, entries: [
            EnhancementsServer.Entry(number: 1, mergeable: false, mergeableState: "dirty"),
            EnhancementsServer.Entry(number: 2, mergeable: true, mergeableState: "clean"),
        ])
        EnhancementsServer.install(project: projectB, entries: [])

        let fixture = try await Self.makeGitHubFixture(originProject: projectA, mirrorProject: projectB)
        defer {
            fixture.close()
            EnhancementsServer.remove(project: projectA)
            EnhancementsServer.remove(project: projectB)
        }

        let state = fixture.session.pullRequests
        state.load(runner: fixture.runner)
        await until { state.isLoaded }
        #expect(state.failure == nil && state.items.count == 2)

        let pr1 = try #require(state.items.first { $0.id.number == 1 })
        let pr2 = try #require(state.items.first { $0.id.number == 2 })

        // 后台详情查询并发完成后回写 `conflictStatuses`
        await until {
            state.conflictStatuses[pr1.id] == .conflicts && state.conflictStatuses[pr2.id] == .clean
        }

        #expect(state.effectiveConflictStatus(for: pr1) == .conflicts)
        #expect(state.effectiveConflictStatus(for: pr2) == .clean)

        // 选中 PR #1 经 `discussion` 同时加载普通评论、事件与代码评审线程
        state.select(pr1.id, runner: fixture.runner)
        await until { !state.isLoadingDetail && state.detail != nil }

        #expect(state.comments.map(\.body) == ["Ready for review"])
        #expect(state.events.count == 2)
        #expect(state.reviewThreads.count == 1)
        #expect(state.reviewThreads.first?.location.path == "Sources/App.swift")

        // 切换远端时立即清空已有冲突状态与详情数据
        state.select(remote: "mirror", runner: fixture.runner)
        #expect(state.conflictStatuses.isEmpty && state.events.isEmpty && state.reviewThreads.isEmpty)
        await until { state.isLoaded && state.project == projectB }

        // 关闭仓库时彻底清理状态
        state.close()
        #expect(state.conflictStatuses.isEmpty && state.events.isEmpty && state.reviewThreads.isEmpty)
    }

    /// 核对 `diffHunk` 单行、多行及空串解析，以及 Changeset 按文件和 DiffHunk 匹配代码评审线程。
    @Test("Diff 片段行号解析与 Changeset 文件线程匹配")
    func diffSnippetParsingAndFileMatching() {
        let hunk = """
            @@ -10,4 +10,5 @@
             unchanged
            -old line
            +new line 1
            +new line 2
             tail
            """

        // 新侧单行命中
        let singleRight = PullRequestCodeLocation(
            path: "Sources/File.swift",
            endLine: 11,
            side: .right,
            diffHunk: hunk
        )
        let rightRows = PullRequestDiffSnippetView.SnippetParser.parse(location: singleRight)
        #expect(rightRows.count == 5)
        #expect(rightRows.filter(\.isTarget).map(\.newNumber) == [11])
        #expect(rightRows.first { $0.kind == .deleted }?.oldNumber == 11)

        // 旧侧多行 `10...11` 命中
        let multiLeft = PullRequestCodeLocation(
            path: "Sources/File.swift",
            startLine: 10,
            endLine: 11,
            side: .left,
            startSide: .left,
            diffHunk: hunk
        )
        let leftRows = PullRequestDiffSnippetView.SnippetParser.parse(location: multiLeft)
        #expect(leftRows.filter(\.isTarget).map(\.oldNumber) == [10, 11])

        // 空 hunk 安全返回空数组
        let empty = PullRequestCodeLocation(path: "Sources/File.swift", endLine: 1, side: .right, diffHunk: "\n")
        #expect(PullRequestDiffSnippetView.SnippetParser.parse(location: empty).isEmpty)

        // 文件路径与重命名前路径匹配，以及 DiffHunk 行号范围匹配（跳过过时与文件级线程）
        let renamedFile = CommitFileChange(
            path: "Sources/NewName.swift",
            originalPath: "Sources/OldName.swift",
            status: "R",
            additions: 1,
            deletions: 1
        )

        let activeThread = Self.reviewThread(id: "t1", path: "Sources/NewName.swift", endLine: 12)
        let oldNameThread = Self.reviewThread(id: "t2", path: "Sources/OldName.swift", endLine: 12)
        let outdatedThread = Self.reviewThread(id: "t3", path: "Sources/NewName.swift", endLine: 12, isOutdated: true)
        let fileThread = Self.reviewThread(id: "t4", path: "Sources/NewName.swift", endLine: nil, isFileLevel: true)
        let otherFileThread = Self.reviewThread(id: "t5", path: "Sources/Other.swift", endLine: 12)

        let fileThreads = RevisionComparisonView.matchingThreads(
            for: renamedFile,
            in: [activeThread, oldNameThread, outdatedThread, fileThread, otherFileThread]
        )

        #expect(fileThreads.map(\.id) == ["t1", "t2", "t3", "t4"])

        let diffHunk = DiffHunk(
            id: 0,
            header: "@@ -10,2 +10,3 @@",
            oldStart: 10,
            newStart: 10,
            lines: [
                DiffLine(context: Data("a".utf8), id: 0, oldNumber: 10, newNumber: 10),
                DiffLine(context: Data("b".utf8), id: 1, oldNumber: 11, newNumber: 11),
                DiffLine(context: Data("c".utf8), id: 2, oldNumber: 12, newNumber: 12),
            ]
        )

        let hunkMatches = RevisionComparisonView.threadsMatching(hunk: diffHunk, in: fileThreads)
        #expect(hunkMatches.map(\.id) == ["t1", "t2"])
    }
}

// MARK: - Helpers

extension PullRequestEnhancementsTests {
    /// 隔离网络的 GitHub 双远端测试现场。
    @MainActor
    private struct GitHubFixture {
        /// 临时仓库目录。
        let directory: URL

        /// 偏好域临时目录。
        let defaultsDirectory: URL

        /// 仓库执行器。
        let runner: GitRunner

        /// 仓库会话。
        let session: RepositorySession

        /// 清理临时目录与会话。
        func close() {
            session.close()
            try? FileManager.default.removeItem(at: defaultsDirectory)
            try? FileManager.default.removeItem(at: directory)
        }
    }

    /// 创建指向两个独立 GitHub 项目的临时仓库、账号与会话。
    private static func makeGitHubFixture(originProject: String, mirrorProject: String) async throws -> GitHubFixture {
        let directory = try FileViewsTests.temporaryDirectory()
        let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
        _ = try await runner.run(["remote", "add", "origin", "https://github.com/\(originProject).git"])
        _ = try await runner.run(["remote", "add", "mirror", "https://github.com/\(mirrorProject).git"])

        let defaultsDirectory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-pr-enhancements-" + UUID().uuidString)
        let defaults = try #require(UserDefaults(suiteName: defaultsDirectory.appending(path: "defaults").path))

        let accounts = HostingAccounts(
            defaults: defaults,
            credentials: MemoryCredentials(),
            session: EnhancementsServer.session()
        )

        try accounts.save(
            HostingUser(username: "me", name: nil),
            on: .github,
            authentication: .personalAccessToken,
            token: "t"
        )

        let session = RepositorySession(makeRunner: { _ in runner })
        session.pullRequests.accounts = accounts
        session.pullRequests.persistence = UserDefaultsPersistence(defaults: defaults)

        return GitHubFixture(
            directory: directory,
            defaultsDirectory: defaultsDirectory,
            runner: runner,
            session: session
        )
    }

    /// 构造测试用 `PullRequest`。
    private static func pullRequest(
        instance: HostingInstance,
        project: String,
        number: Int,
        state: PullRequestState,
        conflictStatus: PullRequestConflictStatus
    ) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: instance, project: project, number: number),
            title: "PR #\(number)",
            body: "",
            state: state,
            isDraft: false,
            author: HostingUser(username: "alice", name: nil),
            createdAt: .distantPast,
            updatedAt: .distantPast,
            source: PullRequestBranch(project: project, branch: "feat-\(number)", sha: "aaa\(number)"),
            target: PullRequestBranch(project: project, branch: "main", sha: "bbb"),
            conflictStatus: conflictStatus
        )
    }

    /// 构造测试用代码评审线程。
    private static func reviewThread(
        id: String,
        path: String,
        endLine: Int?,
        isOutdated: Bool = false,
        isFileLevel: Bool = false,
        createdAt: Date = .distantPast
    ) -> PullRequestReviewThread {
        let location = PullRequestCodeLocation(
            path: path,
            endLine: endLine,
            side: .right,
            diffHunk: "@@ -1,1 +1,1 @@\n+line",
            isOutdated: isOutdated,
            isFileLevel: isFileLevel
        )

        let comment = PullRequestComment(
            id: abs(id.hashValue % 100_000) + 1,
            author: HostingUser(username: "bob", name: nil),
            body: "Review note",
            createdAt: createdAt,
            isReviewComment: true
        )

        return PullRequestReviewThread(id: id, location: location, isResolved: false, comments: [comment])
    }

    /// 构造覆盖各种语义类型的时间线非标签事件样本。
    private static func sampleSemanticEvents(
        actor: HostingUser,
        reviewer: HostingUser,
        base: Date
    ) -> [PullRequestEvent] {
        let kinds: [(String, TimeInterval, HostingUser?, PullRequestEventKind)] = [
            ("e7", 15, actor, .milestoned("v1.0")),
            ("e8", 16, actor, .demilestoned("v0.9")),
            ("e9", 17, actor, .assigned(reviewer)),
            ("e10", 18, actor, .unassigned(reviewer)),
            ("e11", 19, actor, .reviewRequested("bob")),
            ("e12", 20, actor, .reviewRequestRemoved("bob")),
            ("e13", 21, actor, .renamed(from: "Old", to: "New")),
            ("e14", 22, actor, .markedDraft),
            ("e15", 23, actor, .markedReady),
            ("e16", 24, actor, .closed),
            ("e17", 25, actor, .reopened),
            ("e18", 26, actor, .merged),
            ("e19", 27, actor, .forcePushed),
            ("e20", 28, nil, .systemNote("added 1 commit")),
            ("e21", 29, reviewer, .reviewSubmitted(state: .approved, body: "LGTM")),
        ]

        return kinds.map { id, offset, user, kind in
            PullRequestEvent(id: id, actor: user, createdAt: base.addingTimeInterval(offset), kind: kind)
        }
    }

    /// 构造时间线对比用的历史提交。
    private static func historyCommit(date: Date) -> HistoryCommit {
        HistoryCommit(
            id: String(repeating: "c", count: 40),
            tree: String(repeating: "d", count: 40),
            parents: [],
            author: "alice",
            authorEmail: "alice@example.com",
            authorDate: date,
            committer: "alice",
            committerEmail: "alice@example.com",
            commitDate: date,
            message: "Implement feature"
        )
    }
}

// MARK: - EnhancementsServer

/// 按 GitHub 项目路径隔离的确定性 `URLProtocol` 桩：不访问真实网络，支持测试并行运行。
private final class EnhancementsServer: URLProtocol {
    /// 单个 Pull Request 桩数据。
    struct Entry {
        /// 请求编号。
        let number: Int

        /// 详情返回的可合并标记。
        let mergeable: Bool

        /// 详情返回的可合并状态文本。
        let mergeableState: String
    }

    /// 按项目路径存储的 PR 列表，保证并行测试完全隔离。
    private static let projects = Mutex<[String: [Entry]]>([:])

    /// 注册项目及其 PR 列表。
    static func install(project: String, entries: [Entry]) {
        projects.withLock { $0[project] = entries }
    }

    /// 清理已注册项目。
    static func remove(project: String) {
        _ = projects.withLock { $0.removeValue(forKey: project) }
    }

    /// 构建仅经本 `URLProtocol` 桩传输的临时 `URLSession`。
    static func session() -> URLSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [Self.self]
        return URLSession(configuration: configuration)
    }

    /// 拦截测试会话发起的所有请求。
    override class func canInit(with _: URLRequest) -> Bool { true }

    /// 原样返回请求。
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    /// 同步构造并发回 GitHub 列表、详情、讨论或检查响应。
    override func startLoading() {
        guard
            let url = request.url,
            let (status, body) = Self.respond(to: url),
            let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: nil)
        else {
            client?.urlProtocol(self, didFailWithError: URLError(.resourceUnavailable))
            return
        }

        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    /// 响应同步完成，无挂起任务。
    override func stopLoading() { }
}

// MARK: - Responses

extension EnhancementsServer {
    /// 根据路径匹配对应项目及接口响应。
    private static func respond(to url: URL) -> (Int, String)? {
        let path = url.path

        return projects.withLock { storage -> (Int, String)? in
            guard let (project, entries) = storage.first(where: { path.hasPrefix("/repos/\($0.key)/") }) else {
                return nil
            }

            let suffix = String(path.dropFirst("/repos/\(project)".count))

            if suffix == "/pulls" {
                let json = entries.map { prJSON(project: project, entry: $0, includesMergeable: false) }.joined(separator: ",")
                return (200, "[\(json)]")
            }

            if suffix.hasSuffix("/check-runs") {
                return (200, #"{"check_runs":[]}"#)
            }

            if suffix.hasSuffix("/status") {
                return (200, #"{"statuses":[]}"#)
            }

            return discussionOrDetailResponse(project: project, suffix: suffix, entries: entries)
        }
    }

    /// 匹配单个 PR 的详情、评论、时间线、评审或行内评论响应。
    private static func discussionOrDetailResponse(
        project: String,
        suffix: String,
        entries: [Entry]
    ) -> (Int, String) {
        if let entry = entries.first(where: { suffix == "/pulls/\($0.number)" }) {
            return (200, prJSON(project: project, entry: entry, includesMergeable: true))
        }

        if suffix.hasSuffix("/issues/1/comments") {
            return (200, #"[{"id":401,"user":{"login":"alice"},"body":"Ready for review","created_at":"2026-10-01T00:04:00Z"}]"#)
        }

        if suffix.hasSuffix("/issues/1/timeline") {
            return (
                200,
                #"[{"id":101,"event":"labeled","actor":{"login":"alice"},"created_at":"2026-10-01T00:01:00Z","label":{"name":"bug","color":"d73a4a"}}]"#
            )
        }

        if suffix.hasSuffix("/pulls/1/reviews") {
            return (
                200,
                #"[{"id":201,"user":{"login":"bob"},"state":"APPROVED","body":"LGTM","submitted_at":"2026-10-01T00:02:00Z"}]"#
            )
        }

        if suffix.hasSuffix("/pulls/1/comments") {
            return (
                200,
                #"[{"id":301,"user":{"login":"bob"},"body":"Fix","created_at":"2026-10-01T00:03:00Z","path":"Sources/App.swift","line":12,"side":"RIGHT","diff_hunk":"@@ -10,3 +10,4 @@\n ctx\n+line"}]"#
            )
        }

        return (200, "[]")
    }

    /// 构造 GitHub Pull Request JSON；列表态省略 `mergeable` 以模拟延迟计算场景。
    private static func prJSON(project: String, entry: Entry, includesMergeable: Bool) -> String {
        let mergeFields = includesMergeable
            ? #","mergeable":\#(entry.mergeable),"mergeable_state":"\#(entry.mergeableState)""#
            : ""

        return """
            {"number":\(entry.number),"title":"PR #\(entry.number)","body":"","state":"open","draft":false,
            "user":{"login":"alice"},"created_at":"2026-10-01T00:00:00Z","updated_at":"2026-10-01T00:00:00Z",
            "merged_at":null,"head":{"ref":"feat-\(entry.number)","sha":"aaa\(entry.number)","repo":{"full_name":"\(project)"}},
            "base":{"ref":"main","sha":"bbb","repo":{"full_name":"\(project)"}}
            \(mergeFields)}
            """
    }
}
