import Foundation
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - RepositoryPullRequestsTests

/// 请求在仓库里的 Git 动作：远端用本机裸仓库，在其中写入托管服务为请求保留的 `refs/pull/1/head`。
struct RepositoryPullRequestsTests {
    /// 克隆不会取回请求的引用，请求的提交只能经托管服务保留的引用取回：取回后提交可用，比较基准由本机的 merge-base 算出；
    /// 托管服务没有给出目标分支的提交（GitLab 10.8 以前没有 diff_refs）时用目标远端的跟踪分支求基准，跟踪分支不存在时没有基准。
    /// 来自 Fork 的请求从提交新建不跟踪的分支；同名分支指向别处时拒绝；同仓库的请求在远端跟踪分支一致时跟踪它。
    @Test("取回源分支提交与比较基准，检出请求")
    func fetchAndCheckout() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let fixture = try await PullRequestFixture(temporary)
        let pulls = RepositoryPullRequests(runner: fixture.clone)
        let request = fixture.request(fork: true)

        // 取回之前克隆里没有请求的提交，也就没有比较基准
        #expect(try await !pulls.hasCommit(fixture.feature))
        #expect(try await pulls.comparisonBase(for: request, remote: "origin") == nil)

        try await pulls.fetchHead(of: request.id, from: "origin")

        #expect(try await pulls.hasCommit(fixture.feature))
        #expect(try await pulls.comparisonBase(for: request, remote: "origin") == fixture.base)
        #expect(try await !pulls.hasCommit("not-a-hash"))

        // 没有目标分支的提交：用目标远端的跟踪分支求 merge-base，跟踪分支不存在时没有基准
        let main = fixture.request(
            fork: true,
            target: PullRequestBranch(project: "o/r", branch: "main", sha: "")
        )

        #expect(try await pulls.comparisonBase(for: main, remote: "origin") == fixture.base)
        #expect(try await pulls.comparisonBase(for: main, remote: nil) == nil)

        let missing = fixture.request(
            fork: true,
            target: PullRequestBranch(project: "o/r", branch: "release", sha: "")
        )

        #expect(try await pulls.comparisonBase(for: missing, remote: "origin") == nil)

        // 来自 Fork 的请求检出成不跟踪的新分支
        try await pulls.checkout(request, remote: "origin", as: "pr-1")

        #expect(try await fixture.text(["rev-parse", "HEAD"]) == fixture.feature)
        #expect(try await fixture.text(["symbolic-ref", "--short", "HEAD"]) == "pr-1")

        // 同名分支已指向源分支提交时直接检出
        _ = try await fixture.clone.run(["switch", "-q", "main"])
        try await pulls.checkout(request, remote: "origin", as: "pr-1")

        #expect(try await fixture.text(["symbolic-ref", "--short", "HEAD"]) == "pr-1")

        await #expect(throws: PullRequestCheckoutError.branchMismatch("main")) {
            try await pulls.checkout(request, remote: "origin", as: "main")
        }

        // 获取远端后 origin/feature 正是源分支提交
        _ = try await fixture.clone.run(["fetch", "-q", "origin"])
        try await pulls.checkout(fixture.request(fork: false), remote: "origin", as: "功能")

        let upstream = try await fixture.text(["rev-parse", "--abbrev-ref", "功能@{upstream}"])

        #expect(upstream == "origin/feature")
    }

    /// 托管服务删掉了请求的引用：取回时报出引用已不在，不是 Git 的原文；检出时源分支提交不在仓库里同样报出，
    /// 已在仓库里就照常检出。远端本身读不了时仍是 Git 的错误。
    @Test("请求的引用已不在远端")
    func unavailableHead() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let fixture = try await PullRequestFixture(temporary)
        let pulls = RepositoryPullRequests(runner: fixture.clone)
        let unavailable = PullRequestFetchError.headUnavailable("refs/pull/2/head")

        // 远端只有请求 1 的引用
        let gone = fixture.request(fork: true, number: 2)

        await #expect(throws: unavailable) { try await pulls.fetchHead(of: gone.id, from: "origin") }
        await #expect(throws: unavailable) { try await pulls.checkout(gone, remote: "origin", as: "pr-2") }

        // 源分支提交是克隆里已有的 main
        try await pulls.checkout(fixture.request(fork: true, number: 2, source: fixture.base), remote: "origin", as: "pr-2")

        #expect(try await fixture.text(["symbolic-ref", "--short", "HEAD"]) == "pr-2")
        #expect(try await fixture.text(["rev-parse", "HEAD"]) == fixture.base)

        // 没有这个远端
        let error = await #expect(throws: GitError.self) { try await pulls.fetchHead(of: gone.id, from: "nowhere") }

        #expect(error?.exitCode == 128)
        #expect(error?.message.contains("does not appear to be a git repository") ?? false)
    }
}

// MARK: - PullRequestFixture

/// 裸仓库作远端，main 上一个提交、feature 上再一个提交，远端另有指向 feature 的 `refs/pull/1/head`；克隆在它旁边。
private struct PullRequestFixture {
    /// 克隆的执行器。
    let clone: GitRunner

    /// main 的提交，也是合并基准。
    let base: String

    /// feature 的提交。
    let feature: String

    /// 建出远端与克隆。
    init(_ temporary: TemporaryRepository) async throws {
        let root = temporary.directory.path
        let remote = root + "/远端.git"
        let work = root + "/工作"
        let setup = temporary.runner

        _ = try await setup.run(["-c", "init.templateDir=", "init", "-q", "--bare", "-b", "main", "--", remote])

        try FileManager.default.createDirectory(atPath: work, withIntermediateDirectories: false)
        try await RepositoryTemplate.create(at: URL(fileURLWithPath: work))

        let source = temporary.runner(at: work)

        _ = try await source.run(["commit", "-q", "--allow-empty", "-m", "基准"])
        _ = try await source.run(["switch", "-q", "-c", "feature"])
        _ = try await source.run(["commit", "-q", "--allow-empty", "-m", "功能"])
        _ = try await source.run(["push", "-q", remote, "main", "feature"])

        base = try await Self.text(source, ["rev-parse", "main"])
        feature = try await Self.text(source, ["rev-parse", "feature"])

        // 托管服务为请求保留的引用；在克隆之后才指向一个只在这里有的提交
        _ = try await temporary.runner(at: remote).run(["update-ref", "refs/pull/1/head", feature])

        _ = try await setup.run(["clone", "-q", "--", remote, root + "/克隆"])
        clone = temporary.runner(at: root + "/克隆")

        _ = try await clone.run(["config", "--local", "user.name", "Spooky Test"])
        _ = try await clone.run(["config", "--local", "user.email", "spooky@example.invalid"])

        // 克隆里只留 main，feature 的提交只能经请求的引用取回
        _ = try await clone.run(["update-ref", "-d", "refs/remotes/origin/feature"])
        _ = try await clone.run(["reflog", "expire", "--expire=now", "--all"])
        _ = try await clone.run(["gc", "-q", "--prune=now"])
    }

    /// 一个请求，默认是请求 1：来自 Fork 时源项目不同；源分支提交默认是 feature 的提交，目标分支默认是带提交的 main。
    func request(
        fork: Bool,
        number: Int = 1,
        source: String? = nil,
        target: PullRequestBranch? = nil
    ) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "o/r", number: number),
            title: "t",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "alice", name: nil),
            createdAt: Date(),
            updatedAt: Date(),
            source: PullRequestBranch(project: fork ? "alice/r" : "o/r", branch: "feature", sha: source ?? feature),
            target: target ?? PullRequestBranch(project: "o/r", branch: "main", sha: base)
        )
    }

    /// 克隆里执行一条命令，取去掉换行的输出。
    func text(_ arguments: [String]) async throws -> String {
        try await Self.text(clone, arguments)
    }
}

// MARK: - Helpers

extension PullRequestFixture {
    /// 执行一条命令，取去掉换行的输出。
    fileprivate static func text(_ runner: GitRunner, _ arguments: [String]) async throws -> String {
        String(decoding: try await runner.run(arguments), as: UTF8.self).trimmingCharacters(in: .newlines)
    }
}
