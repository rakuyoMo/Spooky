import Foundation
import SpookyDomain
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryUndoTests

/// 验证撤销核心与反向操作（引用、远端、标签、同步）的 FFI 薄桥接往返、`RepositoryState.resembles`
/// 以及 `RepositoryUndoError` / `ReferenceError.remoteBranchExists` 经 `RustErrorMapping` 与 `CoreFailure` 的映射。
struct RepositoryUndoTests {
    /// 核对 `RepositoryUndo` 经 FFI 的 `capture`、`canRestore`、`restore`（含 `stashing`）、
    /// `branchSettings`、`restoreBranchSettings`、`stoppedOperation` 与 `abort` 往返。
    @Test("RepositoryUndo 经 FFI 往返")
    func undoSnapshotBridgeRoundTrip() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let runner = repository.runner
        let undo = RepositoryUndo(runner: runner)

        try write("base\n", to: "file.txt", in: repository)
        try write("base\n", to: "other.txt", in: repository)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])
        _ = try await runner.run(["tag", "-a", "v1", "-m", "annotated"])

        _ = try await runner.run(["branch", "-q", "feature"])

        // 验证 `capture`、`canRestore`、`restore` 往返及 `stashes` 捕获。
        try write("stash\n", to: "file.txt", in: repository)
        _ = try await runner.run(["stash", "push", "-q", "-m", "saved"])

        try FileManager.default.createDirectory(
            at: repository.directory.appending(path: "dir"),
            withIntermediateDirectories: true
        )
        try write("a\n", to: "dir/a.txt", in: repository)
        try write("dirty\n", to: "file.txt", in: repository)

        let before = try await undo.capture()

        #expect(before.headBranch == "refs/heads/main")
        #expect(before.references["refs/tags/v1"] != before.peeledReferences["refs/tags/v1"])
        #expect(before.stashes.count == 1)
        #expect(before.untracked == ["dir/a.txt"])

        _ = try await runner.run(["commit", "-q", "-a", "-m", "next"])
        let after = try await undo.capture()

        #expect(try await undo.canRestore(before, from: after))

        try await undo.restore(before, expecting: after, message: "undo")
        #expect(try await undo.capture() == before)

        // 验证 `restore(..., stashing:)` 保留新建储藏并恢复目标状态。
        try await undo.restore(after, expecting: before, message: "redo")
        try write("local-work\n", to: "file.txt", in: repository)

        let stashedExpected = try await undo.capture()

        try await undo.restore(before, expecting: stashedExpected, message: "undo", stashing: "undo-stash")

        let restored = try await undo.capture()

        #expect(restored.head == before.head)
        #expect(restored.stashes.count == 2)
        #expect(restored.stashes[0].message.contains("undo-stash"))

        // 验证 `branchSettings` 与 `restoreBranchSettings` 往返。
        let initialSettings = try await undo.branchSettings()

        _ = try await runner.run(["config", "--local", "branch.feature.spooky-pinned", "true"])

        let updatedSettings = try await undo.branchSettings()

        #expect(updatedSettings != initialSettings)
        try await undo.restoreBranchSettings(from: updatedSettings, to: initialSettings)
        #expect(try await undo.branchSettings() == initialSettings)

        // 验证停在合并冲突上的 `stoppedOperation` 与 `abort` 往返。
        try await verifyStoppedMergeAbort(in: repository, undo: undo)
    }

    /// 核对 `RepositoryState.resembles(status:references:stashes:)` 对折叠未跟踪目录、
    /// 剥离标签目标、储藏列表及 `nil` 省略参数的处理。
    @Test("RepositoryState.resembles 粗略核对")
    func stateResembles() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let runner = repository.runner
        let undo = RepositoryUndo(runner: runner)

        try write("base\n", to: "file.txt", in: repository)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])
        _ = try await runner.run(["tag", "-a", "v1", "-m", "annotated"])

        try write("temp\n", to: "file.txt", in: repository)
        _ = try await runner.run(["stash", "push", "-q", "-m", "s1"])

        try FileManager.default.createDirectory(
            at: repository.directory.appending(path: "dir/sub"),
            withIntermediateDirectories: true
        )
        try write("a\n", to: "dir/a.txt", in: repository)
        try write("b\n", to: "dir/sub/b.txt", in: repository)

        let state = try await undo.capture()
        let status = try await runner.status(collapsesUntrackedDirectories: true)
        let stashIDs = state.stashes.map(\.id)

        // 界面读到的状态把未跟踪目录折叠为 “dir/”，与逐文件捕获的状态一致。
        #expect(status.entries.contains { $0.kind == .untracked && $0.path == "dir/" })
        #expect(state.resembles(status: status, references: state.peeledReferences, stashes: stashIDs))
        #expect(state.resembles(status: status, references: nil, stashes: nil))

        // 分支、提交、条目、引用或储藏任一项不一致时均返回 false。
        let wrongBranch = WorkingCopyStatus(
            branch: BranchStatus(head: "other", oid: status.branch.oid),
            entries: status.entries
        )

        #expect(!state.resembles(status: wrongBranch, references: nil, stashes: nil))

        let wrongOID = WorkingCopyStatus(
            branch: BranchStatus(head: status.branch.head, oid: nil),
            entries: status.entries
        )

        #expect(!state.resembles(status: wrongOID, references: nil, stashes: nil))

        let missingUntracked = WorkingCopyStatus(branch: status.branch, entries: [])

        #expect(!state.resembles(status: missingUntracked, references: nil, stashes: nil))
        #expect(!state.resembles(status: status, references: [:], stashes: stashIDs))
        #expect(!state.resembles(status: status, references: state.peeledReferences, stashes: []))
    }

    /// 核对 `RepositoryRemotes+Undo`、`RepositoryReferences+Undo`、`RepositoryTags+Undo`
    /// 与 `RepositorySync+Undo` 经 FFI 的反向操作往返。
    @Test("引用、远端、标签与同步撤销经 FFI 往返")
    func inverseUndoBridgesRoundTrip() async throws {
        let (fixture, bare) = try await BranchManagementTests.repository(objectFormat: "sha1")
        defer { fixture.remove() }

        let runner = fixture.runner
        let remotes = RepositoryRemotes(runner: runner)
        let refs = RepositoryReferences(runner: runner)
        let tags = RepositoryTags(runner: runner)
        let sync = RepositorySync(runner: runner)

        // 1. `RepositoryRemotes+Undo`：`settings` / `restoreSettings`、`undoAdd`、`undoRename`、`removalRecord` / `undoRemove`。
        let initialSettings = try await remotes.settings(of: "origin")

        try await remotes.setSkipsFetchAll(true, for: "origin")
        try await remotes.restoreSettings(initialSettings, of: "origin")
        #expect(try await remotes.settings(of: "origin") == initialSettings)

        try await remotes.add(name: "extra", url: bare)
        try await remotes.undoAdd("extra")
        #expect(try await remotes.configurations().map(\.name) == ["origin"])

        try await remotes.rename("origin", to: "fork")
        try await remotes.undoRename("origin", to: "fork")

        let removalRecord = try await remotes.removalRecord(of: ["origin"])

        try await remotes.remove("origin")
        try await remotes.undoRemove(removalRecord)
        #expect(try await remotes.configurations().map(\.name) == ["origin"])

        // 2. `RepositoryReferences+Undo`：`undoRenameRemoteBranch`、`deletion(of:)` / `undoDelete`。
        try await refs.renameRemoteBranch("main", on: "origin", to: "renamed")
        try await refs.undoRenameRemoteBranch("main", on: "origin", to: "renamed")

        _ = try await runner.run(["branch", "-q", "topic"])
        _ = try await sync.push(branch: "topic", remote: "origin", destination: "topic", setUpstream: true)

        let deletion = try await refs.deletion(of: "refs/heads/topic")

        try await refs.delete("refs/heads/topic", force: true, deletingUpstream: true)
        try await refs.undoDelete(deletion)
        #expect(try await BranchManagementTests.reference("refs/heads/topic", in: refs) != nil)

        // 3. `RepositorySync+Undo`：`publication(of:to:as:setsUpstream:)` / `undoPublish`。
        _ = try await runner.run(["branch", "-q", "pub"])

        let publication = try await sync.publication(of: "pub", to: "origin", as: "pub", setsUpstream: true)

        _ = try await sync.push(branch: "pub", remote: "origin", destination: "pub", setUpstream: true)
        try await sync.undoPublish(publication)
        #expect(try await BranchManagementTests.reference("refs/remotes/origin/pub", in: refs) == nil)

        // 4. `RepositoryTags+Undo`：`publicationLease(of:)` / `undoPublish`。
        try await tags.create(name: "v1", revision: "main", message: "release", sign: false)

        let lease = try await tags.publicationLease(of: "v1")

        try await tags.publish("v1", to: "origin")
        try await tags.undoPublish("v1", on: "origin", object: lease)
    }

    /// 核对 `RepositoryUndoError` 全部 6 种变体与 `ReferenceError.remoteBranchExists`
    /// 经 `RustErrorMapping` 抛回及 `CoreFailure.classify` 映射。
    @Test("RepositoryUndoError 全变体与 remoteBranchExists 的 FFI 及 CoreFailure 映射")
    func errorAndCoreFailureMapping() async throws {
        // 1. 验证 `CoreFailure` 对 `RepositoryUndoError` 全变体与 `remoteBranchExists` 的分类。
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

        // 2. 验证真实 FFI 路径下全部 6 种 `RepositoryUndoError` 与 `remoteBranchExists` 映射。
        try await verifyFFIUndoErrors()
    }
}

// MARK: - Helpers

extension RepositoryUndoTests {
    /// 制造合并冲突并验证 `stoppedOperation` 与 `abort` 往返。
    private func verifyStoppedMergeAbort(in repository: TemporaryRepository, undo: RepositoryUndo) async throws {
        let runner = repository.runner

        _ = try await runner.run(["checkout", "-q", "feature"])
        try write("feature\n", to: "other.txt", in: repository)
        _ = try await runner.run(["commit", "-q", "-a", "-m", "feature"])
        _ = try await runner.run(["checkout", "-q", "main"])
        try write("main\n", to: "other.txt", in: repository)
        _ = try await runner.run(["commit", "-q", "-a", "-m", "main"])
        _ = try await runner.execute(["merge", "-q", "feature"], acceptedExitCodes: [0, 1])

        #expect(try await undo.stoppedOperation() == .merge)
        try await undo.abort(.merge)
        #expect(try await undo.stoppedOperation() == nil)
    }

    /// 经真实 FFI 触发并断言全部 6 种 `RepositoryUndoError` 与 `ReferenceError.remoteBranchExists`。
    private func verifyFFIUndoErrors() async throws {
        let (fixture, _) = try await BranchManagementTests.repository(objectFormat: "sha1")
        defer { fixture.remove() }

        let runner = fixture.runner
        let undo = RepositoryUndo(runner: runner)
        let refs = RepositoryReferences(runner: runner)
        let sync = RepositorySync(runner: runner)

        try write("base\n", to: "shared.txt", in: fixture)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "base"])

        // `.repositoryChanged`、`.trashedItemsUnavailable`、`.untrackedFiles` 与 `.hiddenChanges`。
        try write("temp\n", to: "gone.txt", in: fixture)
        let beforeGone = try await undo.capture()

        try FileManager.default.removeItem(at: fixture.directory.appending(path: "gone.txt"))
        let afterGone = try await undo.capture()

        await #expect(throws: RepositoryUndoError.repositoryChanged) {
            try await undo.restore(beforeGone, expecting: beforeGone, message: "undo")
        }

        await #expect(throws: RepositoryUndoError.untrackedFiles) {
            try await undo.restore(beforeGone, expecting: afterGone, message: "undo")
        }

        await #expect(throws: RepositoryUndoError.trashedItemsUnavailable) {
            try await undo.restore(
                beforeGone,
                expecting: afterGone,
                message: "undo",
                puttingBack: [TrashedItem(path: fixture.directory.appending(path: "gone.txt").path, location: nil)]
            )
        }

        _ = try await runner.run(["update-index", "--skip-worktree", "--", "shared.txt"])
        let beforeHidden = try await undo.capture()

        _ = try await runner.run(["branch", "-q", "side"])
        let afterHidden = try await undo.capture()

        await #expect(throws: RepositoryUndoError.hiddenChanges) {
            try await undo.restore(beforeHidden, expecting: afterHidden, message: "undo")
        }

        _ = try await runner.run(["update-index", "--no-skip-worktree", "--", "shared.txt"])

        // `ReferenceError.remoteBranchExists`。
        _ = try await sync.push(branch: "side", remote: "origin", destination: "side", setUpstream: true)
        let deletion = try await refs.deletion(of: "refs/heads/side")

        try await refs.delete(["refs/heads/side"], force: true)

        do {
            try await refs.undoDelete(deletion)
            Issue.record("期望抛出 ReferenceError.remoteBranchExists")
        } catch ReferenceError.remoteBranchExists(let name, let remote) {
            #expect(name == "side")
            #expect(remote == "origin")
        }

        // `.operationInProgress` 与 `.unresolvedConflicts`。
        _ = try await runner.run(["checkout", "-q", "-b", "conflict"])
        try write("conflict\n", to: "shared.txt", in: fixture)
        _ = try await runner.run(["commit", "-q", "-a", "-m", "conflict"])
        _ = try await runner.run(["checkout", "-q", "main"])
        try write("main\n", to: "shared.txt", in: fixture)
        _ = try await runner.run(["commit", "-q", "-a", "-m", "main"])
        _ = try await runner.execute(["merge", "-q", "conflict"], acceptedExitCodes: [0, 1])

        await #expect(throws: RepositoryUndoError.operationInProgress) {
            _ = try await undo.capture()
        }

        for name in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE"] {
            try? FileManager.default.removeItem(at: fixture.directory.appending(path: ".git/" + name))
        }

        await #expect(throws: RepositoryUndoError.unresolvedConflicts) {
            _ = try await undo.capture()
        }
    }

    /// 写入仓库内的文件。
    private func write(_ content: String, to path: String, in repository: TemporaryRepository) throws {
        try Data(content.utf8).write(to: repository.directory.appending(path: path))
    }
}
