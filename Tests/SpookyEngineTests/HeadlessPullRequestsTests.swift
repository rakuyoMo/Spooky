import Foundation
import SpookyDomain
import Synchronization
import Testing
import TestSupport

@testable import SpookyServices

// MARK: - HeadlessPullRequestsTests

/// 验证 Pull Request / Checks / Conversation / CreateForm 与 CommandPlan 经 UniFFI 桥接的完整契约（零 AppKit、零窗口、零墙钟等待）。
@Suite("无头 Pull Requests 状态机与规则契约")
@MainActor
struct HeadlessPullRequestsTests {
    /// 验证 `RepositoryEngineHandle` 挂载 `pullRequests` 后发射 3 类 PR 标量事件。
    @Test("句柄发射 pullRequestsUpdated / pullRequestChecksUpdated / pullRequestConversationUpdated 事件")
    func repositoryHandleEmitsPullRequestEvents() async {
        let engine = CoreEngine(persistence: InMemoryPersistence())
        defer { engine.close() }

        let handle = engine.openRepositoryHandle()
        let location = RepositoryLocation.local(path: "/tmp/pr-events")
        handle.open(location)

        let stream = handle.events()

        var origin = RemoteConfiguration(name: "origin")
        origin.urls = ["https://github.com/owner/repo.git"]
        handle.pullRequests.setRemotes([origin])
        handle.pullRequests.checks.clearSelected()
        handle.pullRequests.conversation.close()
        handle.close()

        var sawPR = false
        var sawChecks = false
        var sawConversation = false

        for await event in stream {
            switch event {
            case .pullRequestsUpdated:
                sawPR = true

            case .pullRequestChecksUpdated:
                sawChecks = true

            case .pullRequestConversationUpdated:
                sawConversation = true

            default:
                break
            }
        }

        #expect(sawPR)
        #expect(sawChecks)
        #expect(sawConversation)
    }

    /// 验证 PR/MR 称谓判定、状态筛选、账号 / 远端变更重读判定与标签编辑锁。
    @Test("PR 称谓、筛选、重读判定与标签编辑锁")
    func terminologyFilteringReloadAndLabelLock() throws {
        let persistence = InMemoryPersistence()
        let engine = HeadlessPullRequestStateEngine(persistence: persistence)
        let repo = RepositoryLocation.local(path: "/tmp/pr-terminology")

        let gitlab = try #require(HostingInstance.gitlab(address: "https://gitlab.example.invalid"))
        let account = HostingAccount(instance: gitlab, username: "alice", authentication: .personalAccessToken)

        var origin = RemoteConfiguration(name: "origin")
        origin.urls = ["https://gitlab.example.invalid/g/p.git"]

        engine.setLocation(repo)
        engine.setRemotes([origin])
        _ = engine.resolveTarget(accounts: [account])

        #expect(engine.usesMergeRequests(repository: repo))
        #expect(engine.shouldReloadOnEnter())
        #expect(engine.shouldReloadOnRestore(isPRView: true))
        #expect(!engine.shouldReloadOnRestore(isPRView: false))
        #expect(engine.setIncludesClosed(true))
        #expect(!engine.setIncludesClosed(true))

        // 账号增删与清除重新认证标记触发重载；仅新增重新认证标记不触发
        var rejected = account
        rejected.needsReauthentication = true

        #expect(HeadlessPullRequestStateEngine.accountsChangeRequiresReload(from: [rejected], to: [account]))
        #expect(!HeadlessPullRequestStateEngine.accountsChangeRequiresReload(from: [account], to: [rejected]))

        // 未加载列表时远端变化仅静默读远端
        #expect(
            engine.remotesChangeAction(previous: nil, current: ["origin": "u1"]) == .readRemotesOnly
        )

        // 标签编辑锁阻止重入并在释放 / 清空详情后恢复
        #expect(engine.canEditLabelsNow)
        #expect(engine.beginLabelEdit())
        #expect(!engine.beginLabelEdit())
        #expect(!engine.canEditLabelsNow)

        engine.endLabelEdit()
        #expect(engine.canEditLabelsNow)
    }

    /// 验证 CI/CD 检查状态机：并发读取列表、可注入轮询门控、展开步骤与收起取消，以及 Activity 记账边界。
    @Test("Checks 列表并发读取、轮询展开刷新与收起取消")
    func checksConcurrencyExpandAndCancel() async throws {
        let transport = StubHTTPTransport()
        let runtime = HostingRuntime(transport: transport)
        let client = HostingClient(instance: .github, token: "tok", runtime: runtime)
        let checks = HeadlessPullRequestChecksEngine()
        let sink = RecordingActivitySink()

        let pr1 = Self.samplePullRequest(number: 1, sha: "1111")
        let pr2 = Self.samplePullRequest(number: 2, sha: "2222")

        // 整页 2 条 PR 并发查询合并记为 1 条 LoadChecks 活动
        await checks.executeLoadStates(
            requests: [pr1, pr2],
            restarts: true,
            client: client,
            repository: nil,
            activitySink: sink
        )

        #expect(checks.state(for: pr1.id) == .running)
        #expect(checks.state(for: pr2.id) == .running)
        #expect(sink.begunOperations == [.hosting(.loadChecks)])

        // 监视 PR #1：首次读取记账，进入可注入轮询门控后展开作业读取步骤并收起释放
        let gate = AsyncGate()
        checks.setPollSleeper { await gate.wait() }

        let watchTask = Task {
            await checks.executeWatchChecks(
                request: pr1,
                client: client,
                repository: nil,
                activitySink: sink
            )
        }

        await until { gate.isWaiting }
        let checkID = try #require(checks.snapshot.selected?.items.first?.id)

        await checks.executeSetExpanded(
            checkID: checkID,
            expanded: true,
            client: client,
            repository: nil,
            activitySink: sink
        )

        #expect(checks.snapshot.expandedChecks == [checkID])
        #expect(checks.snapshot.steps[checkID]?.map(\.name) == ["Compile"])

        // 收起立即清空展开集合与步骤缓存
        checks.collapse(checkID: checkID)
        #expect(checks.snapshot.expandedChecks.isEmpty)
        #expect(checks.snapshot.steps.isEmpty)

        // 切到已完成并放行轮询，不新增额外 watch 活动记录
        let beforeAutoRefresh = sink.begunOperations.count
        transport.setFinished(true)
        gate.release()
        await watchTask.value

        #expect(checks.snapshot.selected?.state == .success)
        #expect(sink.begunOperations.count == beforeAutoRefresh)
    }

    /// 验证讨论区 5 秒标签聚合、补丁块锚定、批量文件评论统计、Diff 片段解析与 `@` 提及补全。
    @Test("Conversation 标签聚合、补丁锚定、片段解析与提及补全")
    func conversationGroupingAnchoringSnippetAndMentions() {
        let base = Date(timeIntervalSince1970: 1_700_000_000)
        let alice = HostingUser(username: "alice", name: "Alice Chen")
        let bob = HostingUser(username: "bob", name: "Bob Li")
        let bug = PullRequestLabel(name: "bug", color: "d73a4a")
        let docs = PullRequestLabel(name: "docs", color: "0075ca")

        // 同操作者 5 秒内连续标签增删聚合成 1 组
        let grouped = HeadlessPullRequestConversationEngine.groupTimelineEvents([
            PullRequestEvent(id: "e1", actor: alice, createdAt: base, kind: .labeled(bug)),
            PullRequestEvent(id: "e2", actor: alice, createdAt: base.addingTimeInterval(4), kind: .unlabeled(docs)),
            PullRequestEvent(id: "e3", actor: bob, createdAt: base.addingTimeInterval(4), kind: .labeled(docs)),
        ])
        #expect(grouped.count == 2)
        #expect(grouped[0].addedLabels == [bug])
        #expect(grouped[0].removedLabels == [docs])

        // 补丁块锚定与批量文件评论数统计
        let thread = PullRequestReviewThread(
            id: "t1",
            location: PullRequestCodeLocation(
                path: "Sources/A.swift",
                endLine: 11,
                side: .right,
                diffHunk: "@@ -10,2 +10,3 @@\n ctx\n+added\n tail"
            ),
            isResolved: false,
            comments: [
                PullRequestComment(id: 1, author: bob, body: "nit", createdAt: base, isReviewComment: true),
            ]
        )

        let anchored = HeadlessPullRequestConversationEngine.anchorThreadsToHunks(
            hunks: [
                HeadlessDiffHunkAnchorInput(
                    hunkID: 0,
                    lines: [
                        HeadlessDiffHunkLineNumber(oldNumber: 10, newNumber: 10),
                        HeadlessDiffHunkLineNumber(oldNumber: nil, newNumber: 11),
                    ]
                ),
            ],
            threads: [thread],
            isUnified: true
        )
        #expect(anchored.headerThreads.isEmpty)
        #expect(anchored.hunkThreads.first?.threads.map(\.id) == ["t1"])

        let counts = HeadlessPullRequestConversationEngine.fileReviewCommentCounts(
            files: [HeadlessReviewFileRef(path: "Sources/A.swift")],
            reviewThreads: [thread]
        )
        #expect(counts == ["Sources/A.swift": 1])

        // Diff 片段解析命中目标行
        let rows = HeadlessPullRequestConversationEngine.parseDiffSnippet(location: thread.location)
        #expect(rows.filter(\.isTarget).map(\.newNumber) == [11])

        // `@` 提及检测与候选过滤
        let trigger = HeadlessPullRequestConversationEngine.detectMention(in: "Hi @al", utf16Caret: 6)
        #expect(trigger?.query == "al")
        #expect(trigger?.utf16Location == 3)
        #expect(trigger?.utf16Length == 3)
        #expect(HeadlessPullRequestConversationEngine.detectMention(in: "a@b.com", utf16Caret: 7) == nil)

        let pr = Self.samplePullRequest(number: 5, sha: "5555")
        let candidates = HeadlessPullRequestConversationEngine.mentionCandidates(
            request: pr,
            comments: [],
            members: [bob, HostingUser(username: "ci[bot]", name: nil)]
        )
        #expect(candidates.map(\.username) == ["alice", "bob"])
        #expect(
            HeadlessPullRequestConversationEngine.matchMentions(query: "Bob Li", candidates: candidates)
                .map(\.username) == ["bob"]
        )
    }

    /// 验证新建表单预填保护、同方向查重拦截、编辑模式豁免，以及 `HeadlessCommandPlan` 跨 FFI 往返。
    @Test("CreateForm 查重拦截与 HeadlessCommandPlan 跨 FFI 桥接往返")
    func createFormDuplicateBlockingAndCommandPlanRoundTrip() async throws {
        let transport = StubHTTPTransport()
        let runtime = HostingRuntime(transport: transport)
        let client = HostingClient(instance: .github, token: "tok", runtime: runtime)

        let form = HeadlessCreatePullRequestFormEngine.create(
            sourceRemote: "origin",
            sourceBranch: "feature",
            sourceProject: "owner/repo",
            targetRemote: "origin",
            targetBranch: "main",
            targetProject: "owner/repo"
        )

        #expect(form.snapshot.title == "feature")
        #expect(form.canSubmit(canWrite: true))

        // 更新分支后触发查重票据，查重进行中与命中重复均阻止提交
        let outcome = form.updateBranches(
            HeadlessCreatePullRequestBranchInput(
                sourceRemote: "origin",
                sourceBranch: "feature",
                sourceProject: "owner/repo",
                sourceOID: String(repeating: "a", count: 40),
                targetRemote: "origin",
                targetBranch: "main",
                targetProject: "owner/repo",
                targetOID: String(repeating: "b", count: 40)
            )
        )

        let duplicateTicket = try #require(outcome.duplicateTicket)
        #expect(form.snapshot.duplicateState == .checking)
        #expect(!form.canSubmit(canWrite: true))

        await form.executeDuplicateCheck(ticket: duplicateTicket, client: client)

        if case .found(let existing) = form.snapshot.duplicateState {
            #expect(existing.id.number == 77)
        } else {
            Issue.record("查重应命中已存在的打开中请求 #77")
        }

        #expect(!form.canSubmit(canWrite: true))

        // 用户手动修改标题后保持保护标志
        form.setUserTitle("Custom Title")
        #expect(form.snapshot.titleWasEdited)
        #expect(form.snapshot.title == "Custom Title")
        form.close()

        // 验证 `HeadlessCommandPlan` 跨 FFI 推导 Activity 目标与工作区触碰标记
        let pushMeta = HeadlessCommandPlan.executionMeta(
            for: .push(remote: "origin", branch: "feature", destination: "main")
        )
        #expect(!pushMeta.touchesWorkingCopy)
        #expect(
            pushMeta.activityTarget
                == ActivityTarget(transfer: .push, remote: "origin", refspec: "refs/heads/feature:refs/heads/main")
        )

        let localMeta = HeadlessCommandPlan.executionMeta(for: .localOnly(touchesWorkingCopy: true))
        #expect(localMeta.touchesWorkingCopy)
        #expect(localMeta.activityTarget == nil)
    }
}

// MARK: - Test Doubles

extension HeadlessPullRequestsTests {
    /// 构造测试用 GitHub Pull Request。
    private static func samplePullRequest(number: Int, sha: String) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "owner/repo", number: number),
            title: "PR #\(number)",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "alice", name: "Alice"),
            createdAt: Date(timeIntervalSince1970: 1_700_000_000),
            updatedAt: Date(timeIntervalSince1970: 1_700_000_000),
            source: PullRequestBranch(project: "owner/repo", branch: "feature", sha: sha),
            target: PullRequestBranch(project: "owner/repo", branch: "main", sha: "base")
        )
    }
}

// MARK: - RecordingActivitySink

/// 记录 Rust 引擎回调的 Activity 记账桩。
private final class RecordingActivitySink: PullRequestActivitySink, Sendable {
    /// 已开始的操作列表。
    private let state = Mutex<(next: UInt64, operations: [OperationDescriptor])>((1, []))

    /// 读取已登记的全部操作描述符。
    var begunOperations: [OperationDescriptor] {
        state.withLock(\.operations)
    }

    /// 记录开始并返回递增令牌。
    func begin(operation: OperationDescriptor, repository _: RepositoryLocation?) -> UInt64 {
        state.withLock { state in
            let token = state.next
            state.next &+= 1
            state.operations.append(operation)
            return token
        }
    }

    /// 忽略结束细节。
    func finish(token _: UInt64, cancelled _: Bool, failure _: HeadlessPullRequestFailure?) { }
}

// MARK: - AsyncGate

/// 用于测试可注入轮询延时器的零延时门控。
@MainActor
private final class AsyncGate {
    /// 挂起的续体。
    private var continuation: CheckedContinuation<Void, Never>? = nil

    /// 当前是否正停在等待点。
    var isWaiting: Bool { continuation != nil }

    /// 挂起直至外部放行。
    func wait() async {
        await withCheckedContinuation { continuation = $0 }
    }

    /// 放行等待点。
    func release() {
        continuation?.resume()
        continuation = nil
    }
}

// MARK: - StubHTTPTransport

/// 纯内存 GitHub API HTTP 传输桩，零网络触达。
private final class StubHTTPTransport: HTTPTransportPort, Sendable {
    /// 是否将检查状态返回为已完成。
    private let finished = Mutex(false)

    /// 切换检查是否完成。
    func setFinished(_ value: Bool) {
        finished.withLock { $0 = value }
    }

    /// 返回与请求路径匹配的确定性 JSON 响应。
    func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        let path = request.url.path()
        let isFinished = finished.withLock { $0 }

        let status = isFinished
            ? #""status":"completed","conclusion":"success""#
            : #""status":"in_progress""#

        let body =
            if path.hasSuffix("/check-runs") {
                #"{"check_runs":[{"id":10,"name":"Build","# + status + #","app":{"slug":"github-actions"}}]}"#
            } else if path.hasSuffix("/status") {
                #"{"statuses":[]}"#
            } else if path.hasSuffix("/jobs/10") {
                #"{"steps":[{"number":1,"name":"Compile","status":"in_progress"}]}"#
            } else if path.hasSuffix("/pulls") {
                """
                [{"number":77,"title":"Existing","body":"","state":"open","draft":false,
                "user":{"login":"alice"},"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z",
                "head":{"ref":"feature","sha":"aaaa","repo":{"full_name":"owner/repo"}},
                "base":{"ref":"main","sha":"bbbb","repo":{"full_name":"owner/repo"}}}]
                """
            } else {
                "{}"
            }

        return HTTPResponse(statusCode: 200, headers: [:], data: Data(body.utf8))
    }
}
