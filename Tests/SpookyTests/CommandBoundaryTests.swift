import Foundation
import SpookyMacAdapters
import Synchronization
import Testing
import TestSupport

@testable import Spooky

// MARK: - CommandBoundaryTests

/// 命令边界回归测试：核对结构化写命令、会话只读查询、无执行器签名存储、主机引擎与托管账号 / 发布服务。
@MainActor
struct CommandBoundaryTests {
    /// 结构化写命令与只读查询在同一仓库会话内端到端生效；关闭会话后拒绝写入。
    @Test("结构化仓库命令与只读查询")
    func structuredCommandsAndQueries() async throws {
        let fixture = try await UndoSessionTests.Fixture()
        defer { fixture.remove() }

        let session = fixture.session
        let head = try await fixture.head()

        #expect(session.isConnected)
        #expect(try await session.resolveRevision("HEAD") == head)
        try await session.validateBranchName("topic/boundary")
        try await session.validateTagName("v1.0.0")
        try await session.validateRemoteName("upstream")
        #expect(!(try await session.files(in: head)).isEmpty)
        #expect(!(try await session.commitChanges(in: head)).isEmpty)

        try await verifyBranchAndTagCommands(in: fixture, head: head)
        try await verifySettingsAndRemoteCommands(in: fixture)

        // 关闭会话后拒绝执行写入命令
        session.close()
        #expect(!session.isConnected)
        #expect(!session.perform(.setRepositoryDescription("Should Not Run")))
    }

    /// 托管账号认证服务与发布仓库查询服务统一走引擎记录 Activity，并在引擎层拦截重复账号与错误用户。
    @Test("托管账号服务与发布查询服务的引擎边界")
    func hostingAccountAndPublishServices() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let defaults = try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path))
        let credentials = MemoryCredentials()
        let activities = RepositoryActivities()
        let accounts = HostingAccounts(
            defaults: defaults,
            credentials: credentials,
            session: CommandBoundaryHTTPStub.session()
        )
        let accountEngine = HostingAccountEngine(accounts: accounts, activities: activities)

        // 保存个人访问令牌并记入 Service Activity
        let saved = try await accountEngine.savePersonalAccessToken(
            "ghp_valid",
            on: .github,
            reauthenticating: nil
        )
        #expect(saved.username == "rakuyo")
        #expect(activities.items.count == 1)

        // 添加同一实例同名账号应被拦截
        await #expect(throws: HostingAccountEngine.ExistingAccountError.self) {
            try await accountEngine.savePersonalAccessToken("ghp_dup", on: .github, reauthenticating: nil)
        }

        // 重新认证时若返回不同用户应报错
        let other = try accounts.save(
            HostingUser(username: "someone-else", name: nil),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_other"
        )

        await #expect(throws: HostingError.differentUser("rakuyo")) {
            try await accountEngine.savePersonalAccessToken("ghp_reauth", on: .github, reauthenticating: other)
        }

        try accounts.remove(other)

        // 发布服务并发读取所有者并检查同名仓库，均记入 Activity
        let publish = PublishRepositoryService(
            accounts: accounts,
            activities: activities,
            repository: .local(path: directory.path)
        )

        var loadedOwners: [UUID: [HostingOwner]] = [:]

        await publish.loadOwners(for: accounts.items) { id, result in
            if case .success(let owners) = result {
                loadedOwners[id] = owners
            }
        }

        #expect(loadedOwners[saved.id]?.map(\.path) == ["rakuyo", "acme"])

        let exists = try await publish.repositoryExists(path: "rakuyo/spooky", account: saved)
        #expect(exists)
        #expect(activities.items.count >= 5)
    }
}

// MARK: - Helpers

extension CommandBoundaryTests {
    /// 核对分支新建 / 检出 / 重命名与标签增删命令。
    private func verifyBranchAndTagCommands(in fixture: UndoSessionTests.Fixture, head: String) async throws {
        let session = fixture.session

        try await fixture.perform {
            #expect(
                session.perform(
                    .createBranch(
                        RepositoryCommand.BranchCreation(
                            name: "topic/boundary",
                            startingAt: head,
                            track: false,
                            checkout: true,
                            pinned: false,
                            parent: nil
                        )
                    )
                )
            )
        }
        #expect(session.status?.branch.head == "topic/boundary")

        try await fixture.perform {
            #expect(
                session.perform(
                    .renameLocalBranch(
                        referenceID: "refs/heads/topic/boundary",
                        to: "topic/renamed"
                    )
                )
            )
        }
        #expect(session.status?.branch.head == "topic/renamed")

        try await fixture.perform {
            #expect(
                session.perform(
                    .createTag(
                        name: "v1.0.0",
                        revision: head,
                        message: "",
                        sign: false,
                        signingKey: nil
                    )
                )
            )
        }
        #expect(session.tags.contains { $0.name == "v1.0.0" })

        try await fixture.perform {
            #expect(session.perform(.deleteTags(names: ["v1.0.0"], remote: nil)))
        }
        #expect(!session.tags.contains { $0.name == "v1.0.0" })
    }

    /// 核对仓库设置、签名密钥与远端管理命令。
    private func verifySettingsAndRemoteCommands(in fixture: UndoSessionTests.Fixture) async throws {
        let session = fixture.session

        try await fixture.perform {
            #expect(session.perform(.setRepositoryDescription("Boundary Repo")))
        }

        try await fixture.perform {
            #expect(session.perform(.applyIdentity(name: "Boundary", email: "boundary@example.com")))
        }

        try await fixture.perform {
            #expect(session.perform(.setLocalConfig(key: RepositorySettings.Key.signsCommits, value: "true")))
        }

        let sshKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKeyDataForBoundaryTest test@example.com"

        try await fixture.perform {
            #expect(session.perform(.setSigningKey(sshKey)))
        }

        let snapshot = try await session.loadRepositorySettingsSnapshot()
        #expect(snapshot.summary.description?.trimmingCharacters(in: .whitespacesAndNewlines) == "Boundary Repo")
        #expect(snapshot.summary.committer?.name == "Boundary")
        #expect(snapshot.summary.committer?.email == "boundary@example.com")
        #expect(snapshot.settings.signsCommits ?? false)
        #expect(snapshot.settings.signingKey == sshKey)

        _ = try await fixture.runner.run(["remote", "add", "alpha", "https://example.com/a.git"])
        _ = try await fixture.runner.run(["remote", "add", "beta", "https://example.com/b.git"])
        await fixture.refresh()

        session.selectedRemote = "alpha"

        try await fixture.perform {
            #expect(session.perform(.renameRemote(remote: "alpha", to: "alpha-new")))
        }
        #expect(session.selectedRemote == "alpha-new")

        try await fixture.perform {
            #expect(
                session.perform(
                    .addRemoteRefspec(
                        value: "+refs/tags/*:refs/tags/*",
                        remote: "alpha-new",
                        push: false
                    )
                )
            )
        }

        let config = try #require(try await session.remoteConfiguration(named: "alpha-new"))
        #expect(config.fetchRefspecs.contains("+refs/tags/*:refs/tags/*"))

        try await fixture.perform {
            #expect(session.perform(.removeRemotes(names: ["alpha-new"])))
        }
        #expect(session.selectedRemote == "beta")
    }
}

// MARK: - CommandBoundaryHTTPStub

/// 截获命令边界测试中的 GitHub API 请求并返回固定响应，不访问网络。
private final class CommandBoundaryHTTPStub: URLProtocol {
    /// 只经该协议发送请求的临时会话。
    static func session() -> URLSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [CommandBoundaryHTTPStub.self]
        return URLSession(configuration: configuration)
    }

    /// 接管经该会话发出的全部请求。
    override class func canInit(with _: URLRequest) -> Bool { true }

    /// 原样返回请求。
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    /// 按接口路径返回用户、组织列表或仓库存在检查响应。
    override func startLoading() {
        guard let url = request.url else {
            client?.urlProtocol(self, didFailWithError: URLError(.badURL))
            return
        }

        let body =
            switch url.path {
            case "/user":
                #"{"login":"rakuyo","name":"Rakuyo"}"#

            case "/user/orgs":
                #"[{"id":1,"login":"acme"}]"#

            case "/repos/rakuyo/spooky":
                #"{"id":42}"#

            default:
                #"{}"#
            }

        guard let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: nil) else {
            client?.urlProtocol(self, didFailWithError: URLError(.badServerResponse))
            return
        }

        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    /// 无异步任务需要停止。
    override func stopLoading() { }
}
