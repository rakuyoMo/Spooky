import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - Checks and Logs

/// CI/CD 检查、作业步骤与日志清理薄桥接往返测试；与 ``HostingClientTests`` 同属一组依次执行。
extension HostingClientTests {
    /// 验证 GitHub 的 checks、checkState、steps 与重定向日志读取薄桥接往返。
    @Test("GitHub Checks、Steps 与 Log 经 Rust FFI 薄桥接往返")
    func githubChecksStepsAndLogBridgeRoundTrip() async throws {
        let client = HostingClient(
            instance: .github,
            token: "secret-token",
            runtime: HostingRuntime(session: HostingStub.session())
        )
        let request = Self.sampleGitHubPullRequest()
        let runsJSON = """
            {"total_count":2,"check_runs":[
             {"id":12,"name":"test","status":"completed","conclusion":"failure",
              "app":{"name":"GitHub Actions","slug":"github-actions"}},
             {"id":13,"name":"lint","status":"in_progress","conclusion":null,
              "app":{"name":"GitHub Actions","slug":"github-actions"},
              "html_url":"https://github.com/o/r/actions/jobs/13"}]}
            """
        let stepsJSON = """
            {"steps":[
             {"number":2,"name":"build","status":"in_progress","started_at":"2026-11-01T12:00:00Z"},
             {"number":1,"name":"setup","status":"completed","conclusion":"success",
              "started_at":"2026-11-01T12:00:00Z","completed_at":"2026-11-01T12:00:03Z"}]}
            """
        let blob = "https://storage.example.com/logs/12?sig=abc"
        let rawLog = "\u{FEFF}2026-11-24T05:12:03.1Z ##[group]Run\n"
            + "2026-11-24T05:12:04.2Z \u{1B}[36;1mhello\u{1B}[0m\n"
            + "2026-11-24T05:12:05.3Z ##[endgroup]\n"

        HostingStub.respond { req in
            if req.url?.host() == "storage.example.com" {
                return (200, [:], Data(rawLog.utf8))
            }

            switch req.url?.path() {
            case "/repos/o/r/commits/aaa/check-runs":
                return (200, [:], Data(runsJSON.utf8))

            case "/repos/o/r/commits/aaa/status":
                return (200, [:], Data(#"{"state":"success","statuses":[]}"#.utf8))

            case "/repos/o/r/actions/jobs/13":
                return (200, [:], Data(stepsJSON.utf8))

            case "/repos/o/r/actions/jobs/12/logs":
                return (302, ["Location": blob], Data())

            default:
                return (404, [:], Data(#"{"message":"Not Found"}"#.utf8))
            }
        }

        let checks = try await client.checks(for: request)

        #expect(checks.state == .failure && checks.isActive)
        #expect(checks.items.map(\.id) == ["run-12", "run-13"])
        #expect(try await client.checkState(for: request) == .failure)

        let steps = try #require(try await client.steps(of: checks.items[1]))

        #expect(steps.map(\.id) == [1, 2] && steps.map(\.state) == [.success, .running])
        #expect(try await client.steps(of: checks.items[0]) == nil)

        let log = try #require(try await client.log(of: checks.items[0]))

        #expect(log.lines == ["Run", "hello"])
        #expect(try await client.log(of: checks.items[1]) == nil)
    }

    /// 验证 GitLab 的流水线、作业列表、日志读取与 `PullRequestCheckLog(text:service:)` 薄桥接往返。
    @Test("GitLab Checks 与 PullRequestCheckLog 经 Rust FFI 薄桥接往返")
    func gitlabChecksAndCheckLogBridgeRoundTrip() async throws {
        let client = HostingClient(
            instance: .gitlabCom,
            token: "t",
            runtime: HostingRuntime(session: HostingStub.session())
        )
        let request = PullRequest(
            id: PullRequestID(instance: .gitlabCom, project: "group/project", number: 3),
            title: "t",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "alice", name: nil),
            createdAt: .distantPast,
            updatedAt: .distantPast,
            source: PullRequestBranch(project: "group/project", branch: "feature", sha: "aaa"),
            target: PullRequestBranch(project: "group/project", branch: "main", sha: "bbb")
        )
        let detailJSON = """
            {"iid":3,"title":"t","description":"","state":"opened","draft":false,"author":{"username":"alice"},
             "created_at":"2026-10-01T00:00:00Z","updated_at":"2026-10-02T00:00:00Z",
             "source_branch":"feature","target_branch":"main","source_project_id":1,"target_project_id":1,
             "head_pipeline":{"id":77,"project_id":42,"status":"running"}}
            """
        let jobsJSON = #"[{"id":34,"name":"lint","stage":"test","status":"success"}]"#
        let rawTrace = "2026-11-24T09:50:08.1Z 00O \u{1B}[32;1mJob succeeded\u{1B}[0;m\n"

        HostingStub.respond { req in
            switch req.url?.path() {
            case "/api/v4/projects/group%2Fproject/merge_requests/3":
                (200, [:], Data(detailJSON.utf8))

            case "/api/v4/projects/42/pipelines/77/jobs":
                (200, [:], Data(jobsJSON.utf8))

            case "/api/v4/projects/42/jobs/34/trace":
                (200, [:], Data(rawTrace.utf8))

            default:
                (404, [:], Data(#"{"message":"Not Found"}"#.utf8))
            }
        }

        let checks = try await client.checks(for: request)

        #expect(checks.state == .running && checks.items.map(\.id) == ["job-34"])
        #expect(try await client.checkState(for: request) == .running)

        let log = try #require(try await client.log(of: checks.items[0]))

        #expect(log.lines == ["Job succeeded"])
        #expect(PullRequestCheckLog(text: rawTrace, service: .gitlab).lines == ["Job succeeded"])
        #expect(PullRequestCheckLog(text: "2026-11-24T05:12:03.1Z hi\n", service: .github).lines == ["hi"])
    }
}

// MARK: - Fixtures

extension HostingClientTests {
    /// 构造检查测试用的 GitHub 请求。
    private static func sampleGitHubPullRequest() -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "o/r", number: 7),
            title: "t",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "alice", name: nil),
            createdAt: .distantPast,
            updatedAt: .distantPast,
            source: PullRequestBranch(project: "alice/r", branch: "feature/x", sha: "aaa"),
            target: PullRequestBranch(project: "o/r", branch: "main", sha: "bbb")
        )
    }
}
