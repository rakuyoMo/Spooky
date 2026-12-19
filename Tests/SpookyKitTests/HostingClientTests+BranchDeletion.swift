import Foundation
import Testing

import SpookyDomain
@testable import SpookyMacAdapters

// MARK: - Branch Deletion

/// 分支删除默认值所需的权限、默认分支与保护状态。
extension HostingClientTests {
    /// GitHub 默认分支、受保护分支或缺少推送权限时不可默认删除。
    @Test("GitHub 分支删除默认值遵循仓库与分支规则")
    func githubBranchDeletionDefault() async throws {
        let cases: [(branch: String, push: Bool, protected: Bool, expected: Bool)] = [
            ("feature/one", true, false, true),
            ("feature/one", false, false, false),
            ("feature/one", true, true, false),
            ("main", true, false, false),
        ]

        for item in cases {
            let requests = HostingStub.respond { request in
                let body = request.url?.path().contains("/branches/") ?? false
                    ? #"{"protected":\#(item.protected)}"#
                    : #"{"default_branch":"main","permissions":{"push":\#(item.push)}}"#

                return (200, [:], Data(body.utf8))
            }
            let client = HostingClient(
                instance: .github,
                token: "t",
                runtime: HostingRuntime(session: HostingStub.session())
            )
            let request = Self.branchDeletionRequest(branch: item.branch)
            let actual: Bool

            do {
                actual = try await client.canDeleteSourceBranch(of: request)
            } catch {
                Issue.record("\(item): \(error)")
                continue
            }

            #expect(actual == item.expected, "\(item)")
            #expect(requests.withLock { $0.count } == 2)
        }
    }

    /// GitLab 的分支端点提供通配保护匹配后的状态；不可删除时查询仍只影响默认值。
    @Test("GitLab 分支删除默认值使用分支信息端点")
    func gitlabBranchDeletionDefault() async throws {
        let cases: [(protected: Bool, isDefault: Bool, canPush: Bool, expected: Bool)] = [
            (false, false, true, true),
            (true, false, true, false),
            (false, true, true, false),
            (false, false, false, false),
        ]

        for item in cases {
            let requests = HostingStub.respond { request in
                #expect(request.url?.path().contains("/repository/branches/") ?? false)
                let body = #"{"protected":\#(item.protected),"default":\#(item.isDefault),"can_push":\#(item.canPush)}"#

                return (200, [:], Data(body.utf8))
            }
            let client = HostingClient(
                instance: .gitlabCom,
                token: "t",
                runtime: HostingRuntime(session: HostingStub.session())
            )

            #expect(
                try await client.canDeleteSourceBranch(of: Self.branchDeletionRequest()) == item.expected
            )
            #expect(requests.withLock { $0.count } == 1)
        }
    }

}

extension HostingClientTests {
    /// 创建同项目的源分支请求供删除能力查询使用。
    fileprivate static func branchDeletionRequest(branch: String = "feature/one") -> PullRequest {
        let instance = HostingInstance.github
        let project = "group/project"

        return PullRequest(
            id: PullRequestID(instance: instance, project: project, number: 1),
            title: "title",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "author", name: nil),
            createdAt: .distantPast,
            updatedAt: .distantPast,
            source: PullRequestBranch(project: project, branch: branch, sha: "source"),
            target: PullRequestBranch(project: project, branch: "main", sha: "target")
        )
    }
}
