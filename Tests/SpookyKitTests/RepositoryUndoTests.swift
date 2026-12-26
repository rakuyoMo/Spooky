import Foundation
import SpookyDomain
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryUndoTests

/// 验证撤销核心与反向操作的 FFI 薄桥接往返、`RepositoryState.resembles`
/// 以及 `RepositoryUndoError` / `ReferenceError.remoteBranchExists` 经 `CoreFailure` 的结构化映射。
struct RepositoryUndoTests {
    /// 核对 `RepositoryUndo` 经 FFI 的 `capture`、`canRestore`、`restore`、`branchSettings`、
    /// `RepositoryState.resembles` 与反向操作往返。
    @Test("RepositoryUndo 与反向操作经 FFI 往返")
    func undoBridgeRoundTrip() async throws {
        let (fixture, bare) = try await BranchManagementTests.repository(objectFormat: "sha1")
        defer { fixture.remove() }

        let runner = fixture.runner
        let undo = RepositoryUndo(runner: runner)
        let remotes = RepositoryRemotes(runner: runner)
        let refs = RepositoryReferences(runner: runner)

        try write("base\n", to: "file.txt", in: fixture)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])

        let before = try await undo.capture()
        let status = try await runner.status(collapsesUntrackedDirectories: true)

        #expect(before.resembles(status: status, references: before.peeledReferences, stashes: []))

        try write("next\n", to: "file.txt", in: fixture)
        _ = try await runner.run(["commit", "-q", "-a", "-m", "next"])

        let after = try await undo.capture()

        #expect(try await undo.canRestore(before, from: after))
        try await undo.restore(before, expecting: after, message: "undo")
        #expect(try await undo.capture() == before)

        // 验证 `branchSettings` 与 `restoreBranchSettings` 往返。
        let initialSettings = try await undo.branchSettings()

        _ = try await runner.run(["config", "--local", "branch.main.spooky-pinned", "true"])
        try await undo.restoreBranchSettings(from: try await undo.branchSettings(), to: initialSettings)
        #expect(try await undo.branchSettings() == initialSettings)

        // 验证远端与引用反向操作经 FFI 往返。
        try await remotes.add(name: "extra", url: bare)
        try await remotes.undoAdd("extra")
        #expect(try await remotes.configurations().map(\.name) == ["origin"])

        _ = try await runner.run(["branch", "-q", "topic"])

        let deletion = try await refs.deletion(of: "refs/heads/topic")

        try await refs.delete("refs/heads/topic", force: true, deletingUpstream: false)
        try await refs.undoDelete(deletion)
        #expect(try await BranchManagementTests.reference("refs/heads/topic", in: refs) != nil)
    }

    /// 核对 `RepositoryUndoError` 全变体与 `ReferenceError.remoteBranchExists`
    /// 经 FFI 抛回及 `CoreFailure.classify` 映射。
    @Test("RepositoryUndoError 全变体与 remoteBranchExists 的 FFI 及 CoreFailure 映射")
    func errorAndCoreFailureMapping() async throws {
        let expected: [(RepositoryUndoError, UndoFailureReason)] = [
            (.operationInProgress, .operationInProgress),
            (.unresolvedConflicts, .unresolvedConflicts),
            (.trashedItemsUnavailable, .trashedItemsUnavailable),
            (.repositoryChanged, .repositoryChanged),
            (.untrackedFiles, .untrackedFiles),
            (.hiddenChanges, .hiddenChanges),
        ]

        for (error, reason) in expected {
            let failure = CoreFailure(error: error, opening: false, location: nil, writing: true)

            #expect(failure.kind == .repository)
            #expect(failure.reason == .undo(reason))
        }

        let branchExistsFailure = CoreFailure(
            error: ReferenceError.remoteBranchExists("topic", remote: "origin"),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(branchExistsFailure.kind == .repository)
        #expect(branchExistsFailure.reason == .reference(.remoteBranchExists))
        #expect(branchExistsFailure.diagnostic == "origin/topic")

        // 触发真实 FFI 错误映射，确认仓库变更拒绝路径穿透无误。
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()
        _ = try await repository.runner.run(["commit", "--allow-empty", "-m", "root"])

        let undo = RepositoryUndo(runner: repository.runner)
        let before = try await undo.capture()

        try write("changed\n", to: "extra.txt", in: repository)

        await #expect(throws: RepositoryUndoError.repositoryChanged) {
            try await undo.restore(before, expecting: before, message: "undo")
        }
    }
}

// MARK: - Helpers

extension RepositoryUndoTests {
    /// 写入仓库内的文件。
    private func write(_ content: String, to path: String, in repository: TemporaryRepository) throws {
        try Data(content.utf8).write(to: repository.directory.appending(path: path))
    }
}
