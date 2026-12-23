import Foundation
import Synchronization
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - RepositoryPullRequestsTests

/// ``RepositoryPullRequests`` 的 Rust FFI 薄桥接往返与 ``CoreFailure`` 错误归类测试。
struct RepositoryPullRequestsTests {
    /// 验证 `headReference`、`hasCommit`、`comparisonBase`、`fetchHead`、`checkout` 及错误映射往返。
    @Test("RepositoryPullRequests 经 Rust FFI 薄桥接往返")
    func repositoryPullRequestsBridgeRoundTrip() async throws {
        let githubID = PullRequestID(instance: .github, project: "o/r", number: 1)
        let gitlabID = PullRequestID(instance: .gitlabCom, project: "g/p", number: 2)

        #expect(RepositoryPullRequests.headReference(of: githubID) == "refs/pull/1/head")
        #expect(RepositoryPullRequests.headReference(of: gitlabID) == "refs/merge-requests/2/head")

        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let fixture = try await PullRequestFixture(temporary)
        let pulls = RepositoryPullRequests(runner: fixture.clone)
        let forkRequest = fixture.request(fork: true)

        #expect(try await !pulls.hasCommit(fixture.feature))
        #expect(try await !pulls.hasCommit("not-a-hash"))

        let fetchEvents = Mutex<[GitOutputEvent]>([])

        try await pulls.fetchHead(of: forkRequest.id, from: "origin") { event in
            fetchEvents.withLock { $0.append(event) }
        }

        #expect(!fetchEvents.withLock { $0.isEmpty })
        #expect(try await pulls.hasCommit(fixture.feature))
        #expect(try await pulls.comparisonBase(for: forkRequest, remote: "origin") == fixture.base)

        // 托管服务未给目标分支提交时按远端跟踪分支求 merge-base
        let noTargetSHA = fixture.request(
            fork: true,
            target: PullRequestBranch(project: "o/r", branch: "main", sha: "")
        )

        #expect(try await pulls.comparisonBase(for: noTargetSHA, remote: "origin") == fixture.base)

        try await pulls.checkout(forkRequest, remote: "origin", as: "pr-1")

        #expect(try await fixture.text(["rev-parse", "HEAD"]) == fixture.feature)
        #expect(try await fixture.text(["symbolic-ref", "--short", "HEAD"]) == "pr-1")

        // 同名本地分支指向不同提交时映射为 PullRequestCheckoutError.branchMismatch
        await #expect(throws: PullRequestCheckoutError.branchMismatch("main")) {
            try await pulls.checkout(forkRequest, remote: "origin", as: "main")
        }

        // 远端不存在该 PR 引用时映射为 PullRequestFetchError.headUnavailable
        let gone = fixture.request(fork: true, number: 2)

        await #expect(throws: PullRequestFetchError.headUnavailable("refs/pull/2/head")) {
            try await pulls.fetchHead(of: gone.id, from: "origin")
        }

        // 远端本身不存在时映射为 GitError
        let gitError = await #expect(throws: GitError.self) {
            try await pulls.fetchHead(of: gone.id, from: "nowhere")
        }

        #expect(gitError?.exitCode == 128)
    }

    /// 验证 `previewMerge` 覆盖无变化、干净合并与真实代码冲突三种情况。
    @Test("RepositoryPullRequests previewMerge 覆盖无变化、干净合并与冲突")
    func previewMergeCoversUnchangedCleanAndConflicts() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        try await temporary.initialize()
        let runner = temporary.runner
        let pulls = RepositoryPullRequests(runner: runner)
        let sharedURL = temporary.directory.appending(path: "shared.txt")
        let extraURL = temporary.directory.appending(path: "extra.txt")

        // 基线提交
        try Data("base\n".utf8).write(to: sharedURL)
        _ = try await runner.run(["add", "shared.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "base"])

        // 1. 相同分支时返回 unchanged
        #expect(try await pulls.previewMerge(base: "main", head: "main") == .unchanged)

        // 2. 新增互不冲突的文件分支返回 clean
        _ = try await runner.run(["switch", "-q", "-c", "clean-branch"])
        try Data("extra\n".utf8).write(to: extraURL)
        _ = try await runner.run(["add", "extra.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "clean"])

        #expect(try await pulls.previewMerge(base: "main", head: "clean-branch") == .clean)

        // 3. 在 main 与 conflict-branch 修改同一文件同一行产生真实冲突
        _ = try await runner.run(["switch", "-q", "main"])
        try Data("main-change\n".utf8).write(to: sharedURL)
        _ = try await runner.run(["add", "shared.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "main-change"])

        _ = try await runner.run(["switch", "-q", "-c", "conflict-branch", "clean-branch"])
        try Data("branch-change\n".utf8).write(to: sharedURL)
        _ = try await runner.run(["add", "shared.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "conflict-change"])

        #expect(try await pulls.previewMerge(base: "main", head: "conflict-branch") == .conflicts(["shared.txt"]))
    }

    /// 验证请求仓库错误与部分导出失败到 ``CoreFailure`` 的分类与诊断保留。
    @Test("PullRequest 与 RevisionExportFailure 的 CoreFailure 分类")
    func coreFailureClassification() {
        let mismatch = CoreFailure(
            error: PullRequestCheckoutError.branchMismatch("main"),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(mismatch.kind == .repository)
        #expect(mismatch.reason == .hosting(.pullRequestBranchMismatch))
        #expect(mismatch.diagnostic == "main")

        let unavailable = CoreFailure(
            error: PullRequestFetchError.headUnavailable("refs/pull/2/head"),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(unavailable.kind == .repository)
        #expect(unavailable.reason == .hosting(.pullRequestHeadUnavailable))
        #expect(unavailable.diagnostic == "refs/pull/2/head")

        let exportFailure = CoreFailure(
            error: RevisionExportFailure(items: [
                RevisionExportFailure.Item(path: "a.txt", reason: "permission denied"),
            ]),
            opening: false,
            location: nil
        )

        #expect(exportFailure.kind == .environment)
        #expect(exportFailure.reason == .machine(.partialExport))
        #expect(exportFailure.diagnostic == "a.txt: permission denied")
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

        _ = try await temporary.runner(at: remote).run(["update-ref", "refs/pull/1/head", feature])

        _ = try await setup.run(["clone", "-q", "--", remote, root + "/克隆"])
        clone = temporary.runner(at: root + "/克隆")

        _ = try await clone.run(["config", "--local", "user.name", "Spooky Test"])
        _ = try await clone.run(["config", "--local", "user.email", "spooky@example.invalid"])

        _ = try await clone.run(["update-ref", "-d", "refs/remotes/origin/feature"])
        _ = try await clone.run(["reflog", "expire", "--expire=now", "--all"])
        _ = try await clone.run(["gc", "-q", "--prune=now"])
    }

    /// 构造请求夹具。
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
