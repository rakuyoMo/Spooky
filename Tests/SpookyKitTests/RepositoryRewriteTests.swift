import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryRewriteTests

/// 验证历史改写服务经 `SpookyServices` 的 FFI 薄桥接往返，以及 `RewriteError` / `CoreFailure` 的结构化映射。
struct RepositoryRewriteTests {
    /// 覆盖 `autosquashCommitCount`、`plan`、`perform`、`rewrittenCommit`、`rebasePreview`、`checkoutTarget` 与 `reset` 往返。
    @Test("历史改写核心服务 FFI 往返")
    func rewriteBridgeRoundTrip() async throws {
        let (repository, commits) = try await makeRepository(["一", "二"])
        defer { repository.remove() }

        let rewrite = RepositoryRewrite(runner: repository.runner)
        let loaded = try await rewrite.commits(commits.reversed())

        #expect(RepositoryRewrite.autosquashCommitCount(in: loaded) == 0)

        let specialMessage = "桥接 'é' $HOME `x`\n\n#123 正文\n"
        let rewordPlan = try await rewrite.plan(.reword(commits[0], message: specialMessage))
        try await rewrite.perform(rewordPlan)

        let reworded = try #require(try await rewrite.rewrittenCommit(of: rewordPlan))
        let stored = try await rewrite.commits([reworded]).first?.message

        #expect(stored?.trimmingCharacters(in: .newlines) == specialMessage.trimmingCharacters(in: .newlines))

        let preview = try await rewrite.rebasePreview(from: reworded)

        #expect(preview.commits.count == 1)
        #expect(try await rewrite.checkoutTarget(for: "main") == .branch("refs/heads/main"))

        try await rewrite.reset(to: reworded, mode: .hard)
        #expect(try await rewrite.resolve("HEAD") == reworded)
    }

    /// 核对 `RewriteError` 全部变体与 `WorkingCopyError.invalidSelection` 的 FFI 映射及 `CoreFailure` 分类。
    @Test("RewriteError 与 WorkingCopyError.invalidSelection 的 FFI 映射与 CoreFailure 归类")
    func errorMappingAndCoreFailureClassification() async throws {
        let (repository, commits) = try await makeRepository(["根提交"])
        defer { repository.remove() }

        let rewrite = RepositoryRewrite(runner: repository.runner)

        await #expect(throws: RewriteError.rootCommit) {
            _ = try await rewrite.plan(.edit(commits[0]))
        }

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await rewrite.cherryPick(path: file(0), originalPath: nil, from: "HEAD")
        }

        let sampleResult = GitCommandResult(
            arguments: ["rebase"],
            standardOutput: Data(),
            standardError: Data("spooky-rewrite: commit sequence changed\n".utf8),
            terminationStatus: .exited(1),
            isCancelled: false
        )

        let rewriteCases: [(RewriteError, RewriteFailureReason)] = [
            (.sequenceChanged(sampleResult), .sequenceChanged),
            (.mergeCommitsInRange, .mergeCommitsInRange),
            (.notInHead, .notInHead),
            (.rootCommit, .rootCommit),
            (.nothingToAutosquash, .nothingToAutosquash),
            (.invalidSelection, .invalidSelection),
        ]

        for (error, expectedReason) in rewriteCases {
            let failure = CoreFailure(error: error, opening: false, location: nil, writing: true)

            #expect(failure.kind == .repository)
            #expect(failure.reason == .rewrite(expectedReason))
        }

        let seqFailure = CoreFailure(
            error: RewriteError.sequenceChanged(sampleResult),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(seqFailure.standardError?.contains("spooky-rewrite: commit sequence changed") ?? false)

        let workingFailure = CoreFailure(
            error: WorkingCopyError.invalidSelection,
            opening: false,
            location: nil,
            writing: true
        )

        #expect(workingFailure.kind == .repository)
        #expect(workingFailure.reason == .workingCopy(.invalidSelection))
    }
}

// MARK: - Helpers

extension RepositoryRewriteTests {
    /// 第 n 个提交写入的文件名，含空格、中文、引号与通配符。
    private func file(_ index: Int) -> String {
        "文件 \(index) \"q\" *.txt"
    }

    /// 在 main 上依次提交并返回从旧到新的提交哈希。
    private func makeRepository(_ subjects: [String]) async throws -> (TemporaryRepository, [String]) {
        let repository = try TemporaryRepository()
        try await repository.initialize()

        var commits: [String] = []

        for (index, subject) in subjects.enumerated() {
            try Data("\(subject)\n".utf8).write(to: repository.directory.appending(path: file(index)))
            _ = try await repository.runner.run(["add", "--all"])
            _ = try await repository.runner.run(["commit", "-q", "-m", subject])
            commits.append(try await RepositoryRewrite(runner: repository.runner).resolve("HEAD"))
        }

        return (repository, commits)
    }
}
