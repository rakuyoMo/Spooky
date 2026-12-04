import Foundation
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PullRequestChecksTests

/// 展开项的刷新、阶段切换与取消沿用同一个 CI/CD 观察周期。
@MainActor
@Suite(.serialized)
struct PullRequestChecksTests {
    /// 首次读取记入 Service；自动刷新保留可用进度，完成和跳过分别切换到日志与收起。
    @Test("GitHub Actions 步骤和日志的展开周期")
    func expandedJobs() async throws {
        let activities = RepositoryActivities()
        let checks = PullRequestChecksState(activities: activities)
        let client = HostingClient(instance: .github, token: "t", runtime: ChecksServer.runtime())
        let gate = RefreshGate()
        checks.wait = { await gate.wait() }
        ChecksServer.update { $0 = .init() }
        ChecksServer.reads.withLock { $0.removeAll() }

        let watch = Task { await checks.watch(Self.request(1), client: client, repository: nil) }
        defer {
            watch.cancel()
            gate.release()
        }

        await until { gate.isWaiting }
        let items = try #require(checks.selected?.items)
        let build = try #require(items.first)
        let deploy = try #require(items.last)

        // 首次展开读到步骤并记入 Service；仍在排队的作业也可展开。
        checks.setExpanded(true, build, client: client, repository: nil)
        checks.setExpanded(true, deploy, client: client, repository: nil)
        await until { checks.stepTasks.isEmpty }

        #expect(checks.steps[build.id]?.map(\.name) == ["Checkout"])
        #expect(checks.steps[deploy.id]?.isEmpty ?? false)
        #expect(activities.items.filter { $0.kind == .service && $0.operation == .hosting(.loadCheckSteps) }.count == 2)
        #expect(ChecksServer.reads.withLock { !$0.contains("/repos/owner/repo/actions/jobs/1/logs") })

        // 自动刷新静默重读；失败时保留刚读到的那份进度。
        let records = activities.items.count
        ChecksServer.update { $0.stepName = "Compile" }
        gate.release()
        await until { gate.isWaiting && checks.stepTasks.isEmpty }
        #expect(checks.steps[build.id]?.map(\.name) == ["Compile"])

        ChecksServer.update { $0.fails = true }
        gate.release()
        await until { gate.isWaiting && checks.stepTasks.isEmpty }
        #expect(checks.steps[build.id]?.map(\.name) == ["Compile"] && checks.stepFailures.isEmpty)
        #expect(activities.items.count == records)

        // 完成的作业保持展开并改读日志，被跳过的作业收起并清掉步骤。
        ChecksServer.update { $0.finished = true }
        gate.release()
        await watch.value
        await checks.logTasks[build.id]?.value

        #expect(checks.expandedChecks == [build.id])
        #expect(checks.logs == [build.id: ["Build passed"]])
        #expect(checks.steps.isEmpty && checks.stepTasks.isEmpty)
        #expect(activities.items.count == records)
    }

    /// 收起和切换 PR 都要取消在途读取；迟到的响应不能为另一份请求写回同号作业的步骤。
    @Test("收起与切换 PR 取消作业步骤读取")
    func cancelledSteps() async throws {
        let activities = RepositoryActivities()
        let checks = PullRequestChecksState(activities: activities)
        let refresh = RefreshGate()
        let token = RefreshGate()
        let waitsForToken = Mutex(false)
        let client = HostingClient(instance: .github, authentication: .personalAccessToken, runtime: ChecksServer.runtime()) {
            if waitsForToken.withLock({ $0 }) { await token.wait() }
            return "t"
        }

        checks.wait = { await refresh.wait() }
        ChecksServer.update { $0 = .init() }

        let watch = Task { await checks.watch(Self.request(1), client: client, repository: nil) }
        defer {
            watch.cancel()
            refresh.release()
            token.release()
        }

        await until { refresh.isWaiting }
        let job = try #require(checks.selected?.items.first)

        // 首次失败可以重试，成功后移除失败提示。
        ChecksServer.update { $0.fails = true }
        checks.setExpanded(true, job, client: client, repository: nil)
        await until { checks.stepTasks.isEmpty }
        #expect(checks.stepFailures[job.id] != nil && checks.steps[job.id] == nil)

        ChecksServer.update { $0.fails = false }
        checks.setExpanded(true, job, client: client, repository: nil)
        await until { checks.stepTasks.isEmpty }
        #expect(checks.stepFailures.isEmpty && checks.steps[job.id] != nil)

        // 刷新停在取得令牌之前，收起立即取消任务并释放上一份步骤。
        checks.setExpanded(false, job, client: client, repository: nil)
        waitsForToken.withLock { $0 = true }
        checks.setExpanded(true, job, client: client, repository: nil)
        await until { token.isWaiting }

        let collapsed = try #require(checks.stepTasks[job.id])
        checks.setExpanded(false, job, client: client, repository: nil)
        token.release()
        await collapsed.value

        #expect(collapsed.isCancelled && checks.steps.isEmpty && checks.stepFailures.isEmpty)

        // 新请求也有同号作业，旧任务解除等待后不能写入新请求。
        checks.setExpanded(true, job, client: client, repository: nil)
        await until { token.isWaiting }
        let stale = try #require(checks.stepTasks[job.id])

        checks.clearSelected()
        refresh.release()
        await watch.value

        let newClient = HostingClient(instance: .github, token: "t", runtime: ChecksServer.runtime())
        ChecksServer.update { $0.finished = true }
        await checks.watch(Self.request(2), client: newClient, repository: nil)
        token.release()
        await stale.value

        #expect(stale.isCancelled && checks.selected?.items.first?.id == job.id)
        #expect(checks.expandedChecks.isEmpty && checks.steps.isEmpty && checks.stepFailures.isEmpty)
    }
}

// MARK: - Helpers

extension PullRequestChecksTests {
    /// 两个 PR 使用不同提交，模拟响应里有同一个作业编号。
    private static func request(_ number: Int) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "owner/repo", number: number),
            title: "CI",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "ci", name: nil),
            createdAt: Date(timeIntervalSince1970: 0),
            updatedAt: Date(timeIntervalSince1970: 0),
            source: PullRequestBranch(project: "owner/repo", branch: "ci", sha: "commit-\(number)"),
            target: PullRequestBranch(project: "owner/repo", branch: "main", sha: "base")
        )
    }
}

// MARK: - ChecksServer

/// 只在本机返回 GitHub 检查运行、作业步骤与日志，响应由测试控制。
private final class ChecksServer: URLProtocol {
    /// 当前作业的阶段与步骤接口的响应。
    struct Scenario {
        /// 完成时构建通过，排队中的部署被跳过。
        var finished = false

        /// 当前构建步骤的名称。
        var stepName = "Checkout"

        /// 是否让步骤接口失败。
        var fails = false
    }

    /// 测试与网络线程之间共享的响应参数。
    private static let scenario = Mutex(Scenario())

    /// 收到的请求路径。
    static let reads = Mutex<[String]>([])

    /// 更新后续请求使用的响应。
    static func update(_ change: (inout Scenario) -> Void) {
        scenario.withLock { change(&$0) }
    }

    /// 构建只由本地协议接管的客户端运行环境。
    static func runtime() -> HostingRuntime {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [self]
        return HostingRuntime(session: URLSession(configuration: configuration))
    }

    /// 接管这个会话中的所有请求。
    override class func canInit(with _: URLRequest) -> Bool { true }

    /// 保留收到的路径，以便测试核对请求类型。
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    /// 按当前作业状态返回相应的接口内容。
    override func startLoading() {
        guard let url = request.url else { return }

        let path = url.path()
        Self.reads.withLock { $0.append(path) }

        let (status, body) = Self.scenario.withLock { Self.response(for: path, scenario: $0) }
        guard let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: nil) else { return }

        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    /// 响应在 `startLoading` 里同步送出，结束时没有在途工作。
    override func stopLoading() { }
}

// MARK: - Responses

extension ChecksServer {
    /// 按接口决定响应，让步骤读取失败与整体状态刷新彼此独立。
    private static func response(for path: String, scenario: Scenario) -> (Int, String) {
        if path.hasSuffix("/check-runs") {
            let build = scenario.finished ? #""status":"completed","conclusion":"success""# : #""status":"in_progress""#
            let deploy = scenario.finished ? #""status":"completed","conclusion":"skipped""# : #""status":"queued""#

            return (200, """
                {"check_runs":[
                 {"id":1,"name":"Build",\(build),"app":{"slug":"github-actions"}},
                 {"id":2,"name":"Deploy",\(deploy),"app":{"slug":"github-actions"}}]}
                """)
        }

        switch path {
        case _ where path.hasSuffix("/status"): return (200, #"{"statuses":[]}"#)

        case _ where path.hasSuffix("/jobs/1/logs"): return (200, "Build passed\n")

        case _ where path.hasSuffix("/jobs/2"): return (200, #"{"steps":[]}"#)

        case _ where path.hasSuffix("/jobs/1"):
            return scenario.fails
                ? (500, #"{"message":"Unavailable"}"#)
                : (200, #"{"steps":[{"number":1,"name":"\#(scenario.stepName)","status":"in_progress"}]}"#)

        default: return (404, "")
        }
    }
}
