import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryStashesTests

/// 验证储藏服务的 FFI 薄桥接往返与 `StashError` / `CoreFailure` 结构化归类。
struct RepositoryStashesTests {
    /// 覆盖 `StashEntry.parse` 错误映射、`save` / `list` / `changes` / `apply` / `drop` 跨 FFI 往返，
    /// 以及 `stashingLocalChanges` 跨 Swift 闭包的取消穿透。
    @Test("储藏 FFI 往返与 Auto Stash 跨闭包穿透")
    func stashBridgeRoundTrip() async throws {
        #expect(throws: RepositoryReadError.malformedOutput("stash list")) {
            try StashEntry.parse(Data("bad\0".utf8))
        }

        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let runner = repository.runner
        let stashes = RepositoryStashes(runner: runner)

        try write("base\n", to: "tracked *.txt", in: repository)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])

        try write("stashed\n", to: "tracked *.txt", in: repository)
        try write("new\n", to: "未跟踪.txt", in: repository)

        let savedID = try await stashes.save(message: "bridge", includeUntracked: true)
        let listed = try await stashes.list()

        #expect(listed.count == 1 && listed[0].id == savedID && listed[0].message == "bridge")

        let files = try await stashes.changes(in: listed[0])

        #expect(Set(files.map(\.file.path)) == ["tracked *.txt", "未跟踪.txt"])

        try await stashes.apply(listed[0], restoreIndex: true, drop: false)
        #expect(try read("未跟踪.txt", in: repository) == "new\n")

        try await stashes.drop([listed[0]])
        #expect(try await stashes.list().isEmpty)

        // 闭包内 `CancellationError` 原样穿透且保留已创建的储藏。
        try write("local\n", to: "tracked *.txt", in: repository)

        await #expect(throws: CancellationError.self) {
            try await stashes.stashingLocalChanges(message: "cancelled", reapply: true) { _ in
                throw CancellationError()
            }
        }

        #expect(try await stashes.list().map(\.message) == ["cancelled"])
    }

    /// 核对 `StashError` 全部 6 个分支到 `CoreFailure` 的结构化归类。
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
        let gitFailure = GitError(result: conflictResult, category: .commandFailed, diagnostic: "git-diag")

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
            #expect(underlying?.kind == .repository && underlying?.reason == .stash(.stashChanged))
        } else {
            Issue.record("期望 .stash(.operationFailed)")
        }

        let reapplyFailure = CoreFailure(
            error: StashError.reapplyFailed(stash: "reapply", underlying: gitFailure),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(reapplyFailure.standardError == "CONFLICT (content): Merge conflict\n")
        #expect(reapplyFailure.diagnostic == "git-diag")
    }
}

// MARK: - Helpers

extension RepositoryStashesTests {
    /// 写入仓库内的文件。
    private func write(_ content: String, to path: String, in repository: TemporaryRepository) throws {
        try Data(content.utf8).write(to: repository.directory.appending(path: path))
    }

    /// 读取仓库内的文件。
    private func read(_ path: String, in repository: TemporaryRepository) throws -> String {
        String(decoding: try Data(contentsOf: repository.directory.appending(path: path)), as: UTF8.self)
    }
}
