import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySyncTests

/// 同步测试的远端只指向测试目录中的裸仓库。
struct RepositorySyncTests { }

// MARK: - Untracked Files

extension RepositorySyncTests {
    /// 只有未跟踪的文件时拉取与合并照常执行，文件不动；合并预览把快进算作干净，HEAD 自身与已并入的分支算作无需合并。
    /// 远端或所选版本带来同名文件时由 Git 拒绝：HEAD 与未跟踪文件的内容都不变，错误保留 Git 的原文。
    @Test("只有未跟踪文件时直接拉取与合并，同名文件由 Git 拒绝")
    func untrackedFiles() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        let runner = fixture.runner
        let sync = RepositorySync(runner: runner)
        let bare = fixture.directory.appendingPathComponent("remote.git").path

        try Self.exclude("remote.git/\nother/\n", in: fixture)
        _ = try await runner.run(["init", "--bare", bare])
        _ = try await runner.run(["remote", "add", "origin", bare])
        _ = try await runner.run(["commit", "--allow-empty", "-m", "root"])
        _ = try await sync.push(branch: "main", remote: "origin", destination: "main", setUpstream: true)

        let other = try await Self.otherClone(of: bare, in: fixture)

        // 另一个克隆提交一个新文件并推上远端
        func pushFile(_ name: String) async throws {
            let file = fixture.directory.appendingPathComponent("other/" + name)
            try Data("remote\n".utf8).write(to: file)
            _ = try await other.run(["add", name])
            _ = try await other.run(["commit", "-m", name])
            _ = try await other.run(["push", "origin", "main"])
        }

        let notes = fixture.directory.appendingPathComponent("notes.txt")
        try Data("mine\n".utf8).write(to: notes)

        // 拉取：远端带来别的文件
        try await pushFile("incoming.txt")
        try await sync.pull(rebase: false)

        let incoming = fixture.directory.appendingPathComponent("incoming.txt")

        #expect(FileManager.default.fileExists(atPath: incoming.path))
        #expect(try String(contentsOf: notes, encoding: .utf8) == "mine\n")

        // 合并：本地分支领先 HEAD 一个提交，可以快进
        _ = try await runner.run(["switch", "-q", "-c", "topic"])
        try Data("topic\n".utf8).write(to: fixture.directory.appendingPathComponent("topic.txt"))
        _ = try await runner.run(["add", "topic.txt"])
        _ = try await runner.run(["commit", "-m", "topic"])
        _ = try await runner.run(["switch", "-q", "main"])

        #expect(try await sync.previewMerge("refs/heads/topic") == .clean)
        #expect(try await sync.previewMerge("refs/heads/main") == .unchanged)
        #expect(try await sync.merge("refs/heads/topic") == .merged)
        #expect(try await sync.previewMerge("refs/heads/topic") == .unchanged)
        #expect(try String(contentsOf: notes, encoding: .utf8) == "mine\n")

        try await Self.expectUntrackedConflicts(in: fixture, pushing: pushFile)
    }
}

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

    /// 远端带来与未跟踪文件同名的文件：拉取与合并都被 Git 拒绝，文件内容与 HEAD 不变。
    ///
    /// - Parameter pushing: 让远端多出一个这个名字的文件。
    private static func expectUntrackedConflicts(
        in fixture: TemporaryRepository,
        pushing: (String) async throws -> Void
    ) async throws {
        let runner = fixture.runner
        let sync = RepositorySync(runner: runner)
        let clash = fixture.directory.appendingPathComponent("clash.txt")
        let head = try await RepositoryReferences(runner: runner).resolve("HEAD")

        try await pushing("clash.txt")
        try Data("mine\n".utf8).write(to: clash)

        do {
            try await sync.pull(rebase: false)
            Issue.record("会覆盖未跟踪文件的拉取应被 Git 拒绝")
        } catch let error as GitError {
            #expect(error.message.contains("untracked working tree files would be overwritten"))
        }

        // 拉取的获取已更新远端跟踪分支，再直接合并它
        do {
            try await sync.merge("refs/remotes/origin/main")
            Issue.record("会覆盖未跟踪文件的合并应被 Git 拒绝")
        } catch let error as GitError {
            #expect(error.message.contains("untracked working tree files would be overwritten"))
        }

        #expect(try String(contentsOf: clash, encoding: .utf8) == "mine\n")
        #expect(try await RepositoryReferences(runner: runner).resolve("HEAD") == head)
    }

    /// 从裸远端克隆 `main` 到 `other`，提交身份只写进克隆自己的本地配置。
    private static func otherClone(of bare: String, in fixture: TemporaryRepository) async throws -> GitRunner {
        let path = fixture.directory.appendingPathComponent("other").path
        _ = try await fixture.runner.run(["clone", "-b", "main", bare, path])

        let other = fixture.runner(at: path)
        _ = try await other.run(["config", "--local", "user.name", "Other"])
        _ = try await other.run(["config", "--local", "user.email", "other@example.invalid"])
        _ = try await other.run(["config", "--local", "commit.gpgSign", "false"])

        return other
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
