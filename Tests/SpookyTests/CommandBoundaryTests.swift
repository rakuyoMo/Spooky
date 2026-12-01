import Foundation
import SpookyKit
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

    /// 签名存储通过会话绑定的校验器工作，视图层无需接触执行器；结果按提交哈希缓存。
    @Test("无执行器的提交与标签签名校验存储")
    func signatureStoreWithoutRunner() async {
        let store = CommitSignatureStore()
        #expect(!store.canVerify)

        let calls = Mutex<Int>(0)

        store.bind(
            commitVerifier: { commits in
                calls.withLock { $0 += 1 }

                return Dictionary(
                    uniqueKeysWithValues: commits.map { commit in
                        (
                            commit,
                            CommitSignature(
                                status: .good,
                                signer: "Signer \(commit)",
                                key: "ABCD1234"
                            )
                        )
                    }
                )
            },
            tagVerifier: { reference in
                CommitSignature(
                    status: .good,
                    signer: "Tag \(reference)",
                    key: "TAG12345"
                )
            }
        )

        #expect(store.canVerify)

        store.request("abc123")
        await until { store.signatures["abc123"] != nil }
        #expect(store.signatures["abc123"]?.signer == "Signer abc123")

        // 已缓存的提交不重复触发校验
        store.request("abc123")
        #expect(calls.withLock { $0 } == 1)

        let tagSignature = await store.verifyTag("refs/tags/v1")
        #expect(tagSignature?.signer == "Tag refs/tags/v1")

        store.reset()
        store.bind(commitVerifier: nil, tagVerifier: nil)
        #expect(!store.canVerify)
        #expect(store.signatures.isEmpty)
    }

    /// 主机引擎负责本机 Git 版本、仓库可用性、工作树列表、仓库描述与身份配置读写。
    @Test("主机引擎提供无会话仓库操作")
    func hostEngineOperations() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let repoDirectory = directory.appending(path: "repo")
        try FileManager.default.createDirectory(at: repoDirectory, withIntermediateDirectories: true)
        let location = RepositoryLocation.local(path: repoDirectory.path)
        _ = try await FileViewsTests.initializeRepository(at: location)

        let plainDirectory = directory.appending(path: "plain")
        try FileManager.default.createDirectory(at: plainDirectory, withIntermediateDirectories: true)

        let hosts = HostEngine()

        let gitVersion = await hosts.localGitVersion()
        let versionText = try gitVersion.version.get()
        #expect(versionText.lowercased().contains("git"))

        #expect(await hosts.isLocalRepositoryAvailable(location))
        #expect(!(await hosts.isLocalRepositoryAvailable(.local(path: plainDirectory.path))))

        let worktrees = try await hosts.listWorktrees(at: location, allowsInteraction: false)
        #expect(worktrees.count == 1 && worktrees[0].isMain)

        try await hosts.setRepositoryDescription("Host Engine Repo", at: location)
        try await hosts.applyIdentity(name: "Host User", email: "host@example.com", signingKey: nil, at: location)

        let runner = GitRunner(location: location)
        let summary = try await runner.repositorySummary()
        #expect(summary.description?.trimmingCharacters(in: .whitespacesAndNewlines) == "Host Engine Repo")
        #expect(summary.committer?.name == "Host User")
        #expect(summary.committer?.email == "host@example.com")

        try await hosts.clearIdentity(at: location)
        let cleared = try await runner.repositorySummary()
        #expect(!cleared.hasRepositoryIdentity)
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
        let other = HostingAccount(instance: .github, username: "someone-else", authentication: .personalAccessToken)

        await #expect(throws: HostingError.differentUser("rakuyo")) {
            try await accountEngine.savePersonalAccessToken("ghp_reauth", on: .github, reauthenticating: other)
        }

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
                            parent: nil,
                            title: "Create Branch",
                            progress: "Checking Out…"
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
                        to: "topic/renamed",
                        title: "Rename Branch"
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
            #expect(session.perform(.deleteTags(names: ["v1.0.0"], remote: nil, title: "Delete Tag")))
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
            #expect(session.perform(.renameRemote(remote: "alpha", to: "alpha-new", title: "Rename Remote")))
        }
        #expect(session.selectedRemote == "alpha-new")

        try await fixture.perform {
            #expect(
                session.perform(
                    .addRemoteRefspec(
                        value: "+refs/tags/*:refs/tags/*",
                        remote: "alpha-new",
                        push: false,
                        title: "Add Refspec"
                    )
                )
            )
        }

        let config = try #require(try await session.remoteConfiguration(named: "alpha-new"))
        #expect(config.fetchRefspecs.contains("+refs/tags/*:refs/tags/*"))

        try await fixture.perform {
            #expect(session.perform(.removeRemotes(names: ["alpha-new"], title: "Remove Remote")))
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
