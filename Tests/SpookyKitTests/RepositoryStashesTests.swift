import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryStashesTests

/// 验证储藏服务的 FFI 薄桥接往返与 `StashError` / `CoreFailure` 结构化归类。
struct RepositoryStashesTests {
    /// 覆盖 `StashEntry.parse`（`stash-list.bin` 烟雾与畸形映射）、`save` / `list` / `changes` /
    /// `apply` / `drop` / `snapshot` / `apply(_:from:)` 跨 FFI 往返，以及 `stashingLocalChanges` 跨 Swift 闭包的错误往返。
    @Test("储藏 FFI 往返与 Auto Stash 跨闭包错误往返")
    func stashBridgeRoundTrip() async throws {
        // 核对 `StashEntry.parse` 夹具烟雾解码与畸形输出报错映射。
        let parsed = try StashEntry.parse(try fixture("stash-list.bin"))

        #expect(parsed.count == 3)
        #expect(parsed.first?.message == "snapshot note")
        #expect(throws: RepositoryReadError.malformedOutput("stash list")) {
            try StashEntry.parse(Data("bad\0".utf8))
        }

        // 核对基础储藏与单文件应用跨 FFI 往返。
        let repository = try await makeRepository()
        defer { repository.remove() }

        try await verifyBasicStashRoundTrip(in: repository)

        // 核对 `stashingLocalChanges` 跨 Swift 闭包的 4 种错误穿透与包装路径。
        try await verifyAutoStashBridgeRoundTrip(in: repository)
    }

    /// 核对 `StashError` 全部 6 个 case 到 `CoreFailure` 的结构化归类。
    @Test("StashError 全部分支到 CoreFailure 的结构化归类")
    func errorAndCoreFailureMapping() {
        let noChangesResult = GitCommandResult(
            arguments: ["stash", "push"],
            standardOutput: Data("No local changes to save\n".utf8),
            standardError: Data(),
            terminationStatus: .exited(0),
            isCancelled: false
        )

        let conflictResult = GitCommandResult(
            arguments: ["stash", "pop"],
            standardOutput: Data(),
            standardError: Data("CONFLICT (content): Merge conflict\n".utf8),
            terminationStatus: .exited(1),
            isCancelled: false
        )

        let gitFailure = GitError(
            result: conflictResult,
            category: .commandFailed,
            diagnostic: "git-diag"
        )

        let cases: [(StashError, FailureKind, FailureReason)] = [
            (.noLocalChanges(noChangesResult), .repository, .stash(.noLocalChanges)),
            (.stashChanged, .repository, .stash(.stashChanged)),
            (.conflicts(conflictResult), .git, .stash(.conflicts)),
            (.operationConflicts(stash: "conflict"), .git, .stash(.operationConflicts)),
            (.reapplyFailed(stash: "reapply", underlying: gitFailure), .git, .stash(.reapplyFailed(underlying: nil))),
        ]

        for (error, expectedKind, expectedReason) in cases {
            let failure = CoreFailure(error: error, opening: false, location: nil, writing: true)

            #expect(failure.kind == expectedKind)
            #expect(failure.reason == expectedReason)
        }

        let opFailed = CoreFailure(
            error: StashError.operationFailed(stash: "op", underlying: StashError.stashChanged),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(opFailed.kind == .git)

        if case .stash(.operationFailed(let underlying)) = opFailed.reason {
            #expect(underlying?.kind == .repository)
            #expect(underlying?.reason == .stash(.stashChanged))
        } else {
            Issue.record("期望 .stash(.operationFailed)")
        }

        let noChangesFailure = CoreFailure(
            error: StashError.noLocalChanges(noChangesResult),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(noChangesFailure.standardOutput == "No local changes to save\n")

        let reapplyGitFailure = CoreFailure(
            error: StashError.reapplyFailed(stash: "reapply", underlying: gitFailure),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(reapplyGitFailure.standardError == "CONFLICT (content): Merge conflict\n")
        #expect(reapplyGitFailure.diagnostic == "git-diag")
    }
}

// MARK: - Helpers

extension RepositoryStashesTests {
    /// 验证 `save`、`list`、`changes`、`apply`、`drop`、`snapshot` 与 `apply(_:from:)` 的跨 FFI 往返。
    private func verifyBasicStashRoundTrip(in repository: TemporaryRepository) async throws {
        let runner = repository.runner
        let stashes = RepositoryStashes(runner: runner)

        try write("stashed\n", to: "tracked *.txt", in: repository)
        try write("new\n", to: "未跟踪.txt", in: repository)

        let savedID = try await stashes.save(message: "bridge", includeUntracked: true)
        let listed = try await stashes.list()

        #expect(listed.count == 1)
        #expect(listed[0].id == savedID)
        #expect(listed[0].message == "bridge")

        let files = try await stashes.changes(in: listed[0])

        #expect(Set(files.map(\.file.path)) == ["tracked *.txt", "未跟踪.txt"])

        // 先验证单文件应用，再整条应用并删除。
        let trackedChange = try #require(files.first { $0.file.path == "tracked *.txt" })

        try await stashes.apply(trackedChange, from: listed[0])
        #expect(try read("tracked *.txt", in: repository) == "stashed\n")

        try await discardLocalChanges(in: repository)
        try await stashes.apply(listed[0], restoreIndex: true, drop: false)
        #expect(try read("未跟踪.txt", in: repository) == "new\n")

        try await stashes.drop([listed[0]])
        #expect(try await stashes.list().isEmpty)

        // 验证 `snapshot` 登记储藏且保留工作区改动。
        try await stashes.snapshot(message: "snap", includeUntracked: true)
        #expect(try await stashes.list().map(\.message) == ["snap"])
        #expect(try read("tracked *.txt", in: repository) == "stashed\n")

        try await discardLocalChanges(in: repository)
        _ = try await runner.run(["stash", "clear"])
    }

    /// 验证 `stashingLocalChanges` 跨 Swift 闭包的 `operationFailed`、`CancellationError`、`operationConflicts` 与 `reapplyFailed`。
    private func verifyAutoStashBridgeRoundTrip(in repository: TemporaryRepository) async throws {
        let runner = repository.runner
        let stashes = RepositoryStashes(runner: runner)

        try await commitOnFeature("tracked *.txt", content: "feature\n", in: repository)
        try write("main\n", to: "tracked *.txt", in: repository)
        _ = try await runner.run(["commit", "-q", "-am", "main change"])

        // 1. 闭包内原操作失败包装为 `operationFailed`。
        try write("local\n", to: "tracked x.txt", in: repository)

        do {
            try await stashes.stashingLocalChanges(message: "failed", reapply: true) { scoped in
                _ = try await scoped.run(["-c", "merge.autoStash=false", "merge", "--no-edit", "refs/heads/feature"])
            }

            Issue.record("期望抛出 operationFailed")
        } catch StashError.operationFailed(let stash, let underlying) {
            #expect(stash == "failed")
            #expect((underlying as? GitError)?.exitCode == 1)
        }

        _ = try await runner.run(["merge", "--abort"])
        _ = try await runner.run(["stash", "clear"])

        // 2. 闭包内 `CancellationError` 原样穿透，储藏保留。
        try write("local\n", to: "tracked x.txt", in: repository)

        await #expect(throws: CancellationError.self) {
            try await stashes.stashingLocalChanges(message: "cancelled", reapply: true) { _ in
                throw CancellationError()
            }
        }

        #expect(try await stashes.list().map(\.message) == ["cancelled"])
        _ = try await runner.run(["stash", "clear"])

        // 3. 闭包内合并停在冲突上返回 `operationConflicts`。
        try write("local\n", to: "tracked x.txt", in: repository)

        do {
            try await stashes.stashingLocalChanges(message: "conflicts", reapply: true) { scoped in
                let outcome = try await RepositorySync(runner: scoped).merge("refs/heads/feature")

                #expect(outcome == .conflicts)
            }

            Issue.record("期望抛出 operationConflicts")
        } catch StashError.operationConflicts(let stash) {
            #expect(stash == "conflicts")
        }

        _ = try await runner.run(["merge", "--abort"])
        _ = try await runner.run(["stash", "clear"])

        // 4. 原操作完成但带 `--index` 恢复冲突返回 `reapplyFailed`。
        _ = try await runner.run(["switch", "-q", "feature"])
        try write("feature-x\n", to: "tracked x.txt", in: repository)
        _ = try await runner.run(["commit", "-q", "-am", "feature x"])
        _ = try await runner.run(["switch", "-q", "main"])

        try write("local-x\n", to: "tracked x.txt", in: repository)
        _ = try await runner.run(["--literal-pathspecs", "add", "--", "tracked x.txt"])

        do {
            try await stashes.stashingLocalChanges(message: "reapply", reapply: true) { scoped in
                _ = try await scoped.run(["checkout", "-q", "feature"])
            }

            Issue.record("期望抛出 reapplyFailed")
        } catch StashError.reapplyFailed(let stash, let underlying) {
            #expect(stash == "reapply")
            #expect(underlying is GitError)
        }
    }

    /// 带两个已提交文件的临时仓库，路径含空格与通配符。
    private func makeRepository() async throws -> TemporaryRepository {
        let repository = try TemporaryRepository()

        try await repository.initialize()

        try write("base\n", to: "tracked *.txt", in: repository)
        try write("base\n", to: "tracked x.txt", in: repository)
        _ = try await repository.runner.run(["add", "--all"])
        _ = try await repository.runner.run(["commit", "-q", "-m", "root"])

        return repository
    }

    /// 在 `feature` 分支上提交一个文件后切回 `main`。
    private func commitOnFeature(
        _ path: String,
        content: String,
        in repository: TemporaryRepository
    ) async throws {
        let runner = repository.runner

        _ = try await runner.run(["switch", "-q", "-c", "feature"])
        try write(content, to: path, in: repository)
        _ = try await runner.run(["--literal-pathspecs", "add", "--", path])
        _ = try await runner.run(["commit", "-q", "-m", "feature"])
        _ = try await runner.run(["switch", "-q", "main"])
    }

    /// 写入仓库内的文件。
    private func write(_ content: String, to path: String, in repository: TemporaryRepository) throws {
        try Data(content.utf8).write(to: repository.directory.appending(path: path))
    }

    /// 读取仓库内的文件。
    private func read(_ path: String, in repository: TemporaryRepository) throws -> String {
        String(decoding: try Data(contentsOf: repository.directory.appending(path: path)), as: UTF8.self)
    }

    /// 丢掉工作区与暂存区里的全部改动，连同未跟踪文件。
    private func discardLocalChanges(in repository: TemporaryRepository) async throws {
        _ = try await repository.runner.run(["reset", "-q", "--hard"])
        _ = try await repository.runner.run(["clean", "-q", "-f"])
    }

    /// 读取固定输出夹具。
    private func fixture(_ name: String) throws -> Data {
        let url = try #require(Bundle.module.url(forResource: name, withExtension: nil, subdirectory: "Fixtures"))

        return try Data(contentsOf: url)
    }
}
