import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySyncTests

/// 同步测试的远端只指向测试目录中的裸仓库。
struct RepositorySyncTests { }

// MARK: - Publish

extension RepositorySyncTests {
    /// 仓库还没有分支与标签时，发布仓库照样推送；Git 报出的失败原样交给调用方，也不会给任何分支设上游。
    /// 发布仓库推上全部本地分支与标签，别的远端的跟踪分支不跟着推；原来没有上游的分支跟踪新远端，已有的上游不被换掉。
    @Test("推送全部分支与标签，只给没有上游的分支设上游；没有分支与标签时推送失败")
    func pushBranchesAndTags() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        let runner = fixture.runner
        let sync = RepositorySync(runner: runner)
        let old = fixture.directory.appendingPathComponent("old.git").path
        let new = fixture.directory.appendingPathComponent("new.git").path

        try Self.exclude("old.git/\nnew.git/\n", in: fixture)
        _ = try await runner.run(["init", "-q", "--bare", old])
        _ = try await runner.run(["init", "-q", "--bare", new])
        _ = try await runner.run(["remote", "add", "new", new])

        try await Self.pushWithoutReferences(sync, runner: runner, remote: new)

        _ = try await runner.run(["commit", "--allow-empty", "-m", "root"])
        _ = try await runner.run(["tag", "-a", "-m", "发布", "v1"])

        // feature/中文 跟踪 old 上的同名分支；old 还有一个只在本地的跟踪分支 x
        _ = try await runner.run(["remote", "add", "old", old])
        _ = try await runner.run(["branch", "feature/中文"])
        _ = try await runner.run(["push", "-q", "-u", "old", "feature/中文"])
        _ = try await runner.run(["update-ref", "refs/remotes/old/x", "HEAD"])

        let pushed: Set<String> = ["refs/heads/main", "refs/heads/feature/中文", "refs/tags/v1"]
        let updates = try await sync.pushBranchesAndTags(to: "new")
        #expect(Set(updates.map(\.reference)) == pushed)

        // 新远端上只有本地分支与标签，没有任何远端跟踪分支
        let remoteReferences = try await fixture.runner(at: new).run(["for-each-ref", "--format=%(refname)"])
        let names = String(decoding: remoteReferences, as: UTF8.self).split(separator: "\n").map(String.init)
        #expect(Set(names) == pushed)

        let refs = RepositoryReferences(runner: runner)
        #expect(try await Self.upstream(of: "refs/heads/main", in: refs) == "refs/remotes/new/main")
        #expect(try await Self.upstream(of: "refs/heads/feature/中文", in: refs) == "refs/remotes/old/feature/中文")

        await #expect(throws: RepositorySyncError.missingRemote) {
            _ = try await sync.pushBranchesAndTags(to: "missing")
        }
    }
}

// MARK: - Steps

extension RepositorySyncTests {
    /// 没有分支与标签时推送失败，Git 原文不变；远端仍在，本地配置里没有任何分支的上游。
    private static func pushWithoutReferences(
        _ sync: RepositorySync,
        runner: GitRunner,
        remote: String
    ) async throws {
        do {
            _ = try await sync.pushBranchesAndTags(to: "new")
            Issue.record("没有分支与标签的推送应失败")
        } catch let error as GitError {
            #expect(error.exitCode == 1)
            #expect(error.message.contains("No refs in common"))
        }

        let config = try await runner.run(["config", "--local", "--list"])
        let entries = String(decoding: config, as: UTF8.self).split(separator: "\n")
        #expect(entries.contains("remote.new.url=" + remote))
        #expect(!entries.contains { $0.hasPrefix("branch.") })
    }

}

// MARK: - Helpers

extension RepositorySyncTests {
    /// 把放在工作区目录里的裸远端与克隆写进 `.git/info/exclude`，不影响工作区状态。
    ///
    /// - Parameter patterns: 排除规则，每行一条。
    static func exclude(_ patterns: String, in fixture: TemporaryRepository) throws {
        try FileManager.default.createDirectory(
            at: fixture.directory.appendingPathComponent(".git/info"),
            withIntermediateDirectories: true
        )

        try Data(patterns.utf8).write(to: fixture.directory.appendingPathComponent(".git/info/exclude"))
    }

    /// 本地分支的上游；没有设上游时为 nil。
    private static func upstream(of branch: String, in refs: RepositoryReferences) async throws -> String? {
        try await refs.snapshot().references.first { $0.id == branch }?.upstream
    }
}
