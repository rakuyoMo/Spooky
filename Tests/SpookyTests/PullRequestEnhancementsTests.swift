import Foundation
import SpookyDomain
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PullRequestEnhancementsTests

/// GitHub 列表后台冲突状态查询与讨论区加载测试。
@MainActor
struct PullRequestEnhancementsTests {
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

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.pullRequests.accounts = accounts
        session.pullRequests.persistence = UserDefaultsPersistence(defaults: defaults)

        return GitHubFixture(
            directory: directory,
            defaultsDirectory: defaultsDirectory,
            runner: runner,
            session: session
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
