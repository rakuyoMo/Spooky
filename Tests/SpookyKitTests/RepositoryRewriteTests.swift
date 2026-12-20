import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryRewriteTests

/// 验证历史改写服务经 `SpookyServices` 的 FFI 薄桥接往返，以及 `RewriteError` / `CoreFailure` 的结构化映射。
struct RepositoryRewriteTests {
    /// 覆盖 `autosquashCommitCount`、`plan`、`perform`（`reword` / `squash` / `amend`）与 `rewrittenCommit` 往返。
    @Test("交互式改写 FFI 往返：autosquash 计数、reword、squash 与 amend")
    func interactiveBridgeRoundTrip() async throws {
        let (repository, commits) = try await makeRepository(["一", "二", "三"])
        defer { repository.remove() }

        let rewrite = RepositoryRewrite(runner: repository.runner)
        let operations = WorkingCopyOperations(runner: repository.runner)

        // 核对纯统计桥接 `autosquashCommitCount(in:)`。
        let loaded = try await rewrite.commits(commits.reversed())
        let fakeMarked = [
            HistoryCommit(
                id: String(repeating: "a", count: 40),
                tree: String(repeating: "b", count: 40),
                parents: [],
                author: "A",
                authorEmail: "a@example.invalid",
                authorDate: Date(),
                committer: "A",
                committerEmail: "a@example.invalid",
                commitDate: Date(),
                message: "fixup! " + (loaded.last?.subject ?? "")
            ),
        ] + loaded

        #expect(RepositoryRewrite.autosquashCommitCount(in: fakeMarked) == 1)

        // 核对 `reword` 往返与 `rewrittenCommit(of:)`。
        let specialMessage = "桥接 'é' $HOME `x`\n\n#123 正文\n"
        let rewordPlan = try await rewrite.plan(.reword(commits[0], message: specialMessage))
        try await rewrite.perform(rewordPlan)

        let reworded = try #require(try await rewrite.rewrittenCommit(of: rewordPlan))
        let stored = try await rewrite.commits([reworded]).first?.message
        #expect(stored?.trimmingCharacters(in: .newlines) == specialMessage.trimmingCharacters(in: .newlines))

        // 核对 `squash` 往返与合成提交哈希回读。
        let current = try await currentCommits(in: repository)
        let squashPlan = try await rewrite.plan(.squash([current[2], current[1]], into: nil))
        try await rewrite.perform(squashPlan)

        let squashed = try #require(try await rewrite.rewrittenCommit(of: squashPlan))
        #expect(try await head(in: repository) == squashed)
        #expect(try await subjects(in: repository) == ["二", "桥接 'é' $HOME `x`"])

        // 核对 `amend` 停顿与继续重放。
        let beforeAmend = try await currentCommits(in: repository)
        let amendPlan = try await rewrite.plan(.amend(beforeAmend[0]))
        try await rewrite.perform(amendPlan)

        let context = try await operations.context(head: try await head(in: repository))
        #expect(context.progress?.editedCommit == beforeAmend[0])

        try write("修补后\n", to: file(0), in: repository)
        _ = try await repository.runner.run(["add", "--", file(0)])
        try await operations.finish(.rebase, action: "continue")

        let amended = try await repository.runner.run(["show", "HEAD~1:" + file(0)])
        #expect(String(decoding: amended, as: UTF8.self) == "修补后\n")
    }

    /// 覆盖 `revert`、`cherryPick`、`cherryPick(path:)`、`reset`、`checkout` 与 `rebasePreview` 的 FFI 往返。
    @Test("反转、摘取、重置、检出与变基预览 FFI 往返")
    func operationsBridgeRoundTrip() async throws {
        let (repository, commits) = try await makeRepository(["基础", "二", "三"])
        defer { repository.remove() }

        let runner = repository.runner
        let rewrite = RepositoryRewrite(runner: runner)

        // 反转与整提交摘取往返。
        try await rewrite.revert([commits[2]], options: PickOptions())
        #expect(!exists(file(2), in: repository))

        try await rewrite.cherryPick([commits[2]], options: PickOptions())
        #expect(exists(file(2), in: repository))

        // 单文件摘取往返。
        _ = try await runner.run(["rm", "-q", "--", file(0)])
        _ = try await runner.run(["commit", "-q", "-m", "移除文件"])
        try await rewrite.cherryPick(path: file(0), originalPath: nil, from: commits[0])
        #expect(try read(file(0), in: repository) == "基础\n")

        // 重置与检出往返。
        try await rewrite.reset(to: commits[2], mode: .hard)
        #expect(try await head(in: repository) == commits[2])

        let side = try await sideBranch(["新基点"], from: commits[0], in: repository)
        #expect(try await rewrite.checkoutTarget(for: "side") == .branch("refs/heads/side"))

        try await rewrite.checkout(revision: commits[1])
        #expect(try await runner.status().branch.head == nil)
        try await rewrite.checkout(revision: "main")
        #expect(try await runner.status().branch.head == "main")

        // `rebasePreview` 与 `rebase` 往返。
        let preview = try await rewrite.rebasePreview(from: commits[0])
        #expect(preview.commits.map(\.id) == [commits[2], commits[1]])

        try await rewrite.rebase(onto: side[0], from: commits[1], skipHooks: false)
        #expect(try await subjects(in: repository) == ["三", "新基点", "基础"])
    }

    /// 核对 `RewriteError` 全部变体与 `WorkingCopyError.invalidSelection` 的 FFI 映射及 `CoreFailure` 分类。
    @Test("RewriteError 与 WorkingCopyError.invalidSelection 的 FFI 映射与 CoreFailure 归类")
    func errorMappingAndCoreFailureClassification() async throws {
        let (repository, commits) = try await makeRepository(["一", "二", "三"])
        defer { repository.remove() }

        let runner = repository.runner
        let rewrite = RepositoryRewrite(runner: runner)

        // 校验 FFI 抛出的各类 `RewriteError`、空补丁 `WorkingCopyError.invalidSelection` 与非法修订错误。
        await #expect(throws: RewriteError.invalidSelection) {
            _ = try await rewrite.plan(.move([commits[1]], to: commits[1], position: .above))
        }

        await #expect(throws: RewriteError.rootCommit) {
            _ = try await rewrite.plan(.edit(commits[0]))
        }

        await #expect(throws: RewriteError.nothingToAutosquash) {
            _ = try await rewrite.plan(.autosquash)
        }

        await #expect(throws: WorkingCopyError.invalidSelection) {
            try await rewrite.cherryPick(path: file(2), originalPath: nil, from: commits[0])
        }

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await rewrite.cherryPick(path: file(0), originalPath: nil, from: "HEAD")
        }

        let side = try await sideBranch(["支线"], from: commits[0], in: repository)

        await #expect(throws: RewriteError.notInHead) {
            _ = try await rewrite.plan(.drop(side))
        }

        let validPlan = try await rewrite.plan(.drop([commits[1]]))

        let stalePlan = RewritePlan(
            action: validPlan.action,
            head: validPlan.head,
            base: validPlan.base,
            onto: nil,
            commits: Array(validPlan.commits.dropLast()),
            instructions: Array(validPlan.instructions.dropLast()),
            pushed: [],
            merged: []
        )

        let sequenceError = await #expect(throws: RewriteError.self) {
            try await rewrite.perform(stalePlan)
        }

        guard case .sequenceChanged(let result) = sequenceError else {
            Issue.record("应当报告 .sequenceChanged")
            return
        }

        let stderrText = result.map { String(decoding: $0.standardError, as: UTF8.self) } ?? ""
        #expect(stderrText.contains("spooky-rewrite: commit sequence changed"))

        _ = try await runner.run(["merge", "-q", "--no-ff", "--no-edit", "side"])

        await #expect(throws: RewriteError.mergeCommitsInRange) {
            _ = try await rewrite.plan(.drop([commits[1]]))
        }

        let headMovedError = await #expect(throws: RewriteError.self) {
            try await rewrite.perform(validPlan)
        }

        guard case .sequenceChanged(nil) = headMovedError else {
            Issue.record("HEAD 移动后应当报告 .sequenceChanged(nil)")
            return
        }

        // 核对 `CoreFailure.classify` 对全部 `RewriteError` 与 `WorkingCopyError.invalidSelection` 的归类。
        verifyCoreFailureClassification(sampleResult: result)
    }
}

// MARK: - Helpers

extension RepositoryRewriteTests {
    /// 校验全部 `RewriteError` 枚举值及 `WorkingCopyError.invalidSelection` 的 `CoreFailure` 归类结果。
    private func verifyCoreFailureClassification(sampleResult: GitCommandResult?) {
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

    /// 第 n 个提交写入的文件名，含空格、中文、引号与通配符。
    private func file(_ index: Int) -> String {
        "文件 \(index) \"q\" *.txt"
    }

    /// 在 main 上依次提交，第 n 个提交新增 ``file(_:)``；返回从旧到新的提交哈希。
    private func makeRepository(_ subjects: [String]) async throws -> (TemporaryRepository, [String]) {
        let repository = try TemporaryRepository()
        try await repository.initialize()
        var commits: [String] = []

        for (index, subject) in subjects.enumerated() {
            try write("\(subject)\n", to: file(index), in: repository)
            _ = try await repository.runner.run(["add", "--all"])
            _ = try await repository.runner.run(["commit", "-q", "-m", subject])
            commits.append(try await head(in: repository))
        }

        return (repository, commits)
    }

    /// 读取当前分支从旧到新的提交哈希列表。
    private func currentCommits(in repository: TemporaryRepository) async throws -> [String] {
        let output = try await repository.runner.run(["rev-list", "--reverse", "HEAD"])
        return String(decoding: output, as: UTF8.self)
            .split(separator: "\n")
            .map(String.init)
    }

    /// 从指定提交开出 side 分支并依次提交，回到 main；返回 side 上从旧到新的提交。
    private func sideBranch(
        _ subjects: [String],
        from start: String,
        in repository: TemporaryRepository
    ) async throws -> [String] {
        _ = try await repository.runner.run(["switch", "-q", "-c", "side", start])
        var commits: [String] = []

        for (index, subject) in subjects.enumerated() {
            try write("\(subject)\n", to: "side \(index + 1).txt", in: repository)
            _ = try await repository.runner.run(["add", "--all"])
            _ = try await repository.runner.run(["commit", "-q", "-m", subject])
            commits.append(try await head(in: repository))
        }

        _ = try await repository.runner.run(["switch", "-q", "main"])
        return commits
    }

    /// HEAD 所在的提交。
    private func head(in repository: TemporaryRepository) async throws -> String {
        try await RepositoryRewrite(runner: repository.runner).resolve("HEAD")
    }

    /// 当前分支从新到旧的提交标题。
    private func subjects(in repository: TemporaryRepository) async throws -> [String] {
        let output = try await repository.runner.run(["log", "-z", "--format=%s"])
        return String(decoding: output, as: UTF8.self).split(separator: "\0").map(String.init)
    }

    /// 写入仓库内的文件。
    private func write(_ content: String, to path: String, in repository: TemporaryRepository) throws {
        try Data(content.utf8).write(to: repository.directory.appending(path: path))
    }

    /// 读取仓库内的文件。
    private func read(_ path: String, in repository: TemporaryRepository) throws -> String {
        String(decoding: try Data(contentsOf: repository.directory.appending(path: path)), as: UTF8.self)
    }

    /// 仓库内的文件是否存在。
    private func exists(_ path: String, in repository: TemporaryRepository) -> Bool {
        FileManager.default.fileExists(atPath: repository.directory.appending(path: path).path)
    }
}
