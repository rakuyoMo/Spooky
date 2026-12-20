import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - MergeConflictTests

/// 验证冲突上下文、三方内容、版本恢复、采用一侧、序列推进与 `ConflictResolutionError` 映射。
struct MergeConflictTests {
    /// 覆盖合并冲突下的 `context`（`OperationProgress` 字段）、`conflictContents`、`restoreConflicts`、
    /// `resolve`、`finish` 及 `ConflictResolutionError.versionUnavailable` 映射。
    @Test("合并冲突上下文、三方内容、版本恢复、采用一侧与错误映射")
    func conflictWorkflowRoundTrip() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let path = "冲突 [*].txt"
        let file = repository.directory.appending(path: path)
        let side = try await diverge(
            repository,
            base: [path: "base\n"],
            ours: [path: "ours\n", "both.txt": "ours\n"],
            theirs: [path: "theirs\n", "both.txt": "theirs\n"]
        )

        _ = try await repository.runner.execute(["merge", "--no-edit", "side"], acceptedExitCodes: [1])

        let service = WorkingCopyOperations(runner: repository.runner)
        let status = try await repository.runner.status()
        let entry = try #require(status.entries.first { $0.path == path })
        let bothAdded = try #require(status.entries.first { $0.path == "both.txt" })

        // 验证 `context` 与 `OperationProgress` 字段映射。
        let context = try await service.context(head: status.branch.oid)
        let progress = try #require(context.progress)

        #expect(progress.state == .merge)
        #expect(progress.ours == status.branch.oid)
        #expect(progress.theirs == side && progress.theirsCommit == side)
        #expect(progress.resolvedPaths.isEmpty)
        #expect(context.preparedMessage.hasPrefix("Merge branch 'side'"))

        // 验证 `conflictContents` 与 `restoreConflicts`。
        let contents = try await service.conflictContents(of: entry)

        #expect(contents.base == Data("base\n".utf8))
        #expect(contents.ours == Data("ours\n".utf8))
        #expect(contents.theirs == Data("theirs\n".utf8))
        #expect(!contents.isManuallyEdited)

        try await service.restoreConflicts([entry], to: .ours)
        #expect(try Data(contentsOf: file) == Data("ours\n".utf8))

        let editedDate = Date(timeIntervalSince1970: 1_800_000_000)

        try Data("edited\n".utf8).write(to: file)
        try FileManager.default.setAttributes([.modificationDate: editedDate], ofItemAtPath: file.path)

        let editedContents = try await service.conflictContents(of: entry)

        #expect(editedContents.isManuallyEdited)
        #expect(editedContents.worktreeModified == editedDate)

        // 缺失的版本拒绝恢复并映射为 `ConflictResolutionError.versionUnavailable`。
        await #expect(throws: ConflictResolutionError.versionUnavailable) {
            try await service.restoreConflicts([bothAdded], to: .base)
        }

        let failure = CoreFailure(
            error: ConflictResolutionError.versionUnavailable,
            opening: false,
            location: nil,
            writing: true
        )

        #expect(failure.kind == .repository)
        #expect(failure.reason == .workingCopy(.conflictVersion))

        // 验证 `resolve` 与 `finish(.merge, action: "abort")`。
        try await service.resolve([entry], theirs: true)
        #expect(try Data(contentsOf: file) == Data("theirs\n".utf8))
        #expect(try await service.context(head: status.branch.oid).progress?.resolvedPaths == [path])

        try await service.finish(.merge, action: "abort")
        #expect(try await repository.runner.status().entries.isEmpty)
    }

    /// 覆盖序列冲突下的 `OperationProgress` 进度、`finish` 继续与 `continueSequence` 收尾。
    @Test("变基序列的继续、进度字段与空步收尾往返")
    func sequenceContinueAndFinishRoundTrip() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let runner = repository.runner

        try await commit(repository, ["f": "base\n", "g": "base\n"], message: "base")
        _ = try await runner.run(["checkout", "-q", "-b", "feature"])
        try await commit(repository, ["f": "f1\n"], message: "feature one")
        try await commit(repository, ["g": "g2\n"], message: "feature two")

        _ = try await runner.run(["checkout", "-q", "main"])
        try await commit(repository, ["f": "main\n", "g": "main\n"], message: "main")
        _ = try await runner.run(["checkout", "-q", "feature"])
        _ = try await runner.execute(["rebase", "main"], acceptedExitCodes: [1])

        let service = WorkingCopyOperations(runner: runner)
        let first = try #require(try await service.context(head: try await runner.status().branch.oid).progress)

        #expect(first.state == .rebase && first.isSequence)
        #expect(first.step == 1 && first.stepCount == 2)
        #expect(first.stepKind == .applying)
        #expect(first.stepSubject == "feature one")
        #expect(first.branch == "refs/heads/feature")

        try await service.resolve(try await runner.status().entries, theirs: true)
        try await service.finish(.rebase, action: "continue")

        let second = try #require(try await service.context(head: try await runner.status().branch.oid).progress)

        #expect(second.step == 2 && second.stepSubject == "feature two")

        try await service.resolve(try await runner.status().entries, theirs: false)
        try await service.continueSequence(.rebase, subject: "feature two", body: "", allowEmpty: true)

        #expect(try await service.context(head: try await runner.status().branch.oid).operation == nil)
    }
}

// MARK: - Helpers

extension MergeConflictTests {
    /// 从同一个基础提交分出 `main` 与 `side` 两侧并各自提交。
    private func diverge(
        _ repository: TemporaryRepository,
        base: [String: String?],
        ours: [String: String?],
        theirs: [String: String?]
    ) async throws -> String {
        try await commit(repository, base, message: "base")

        _ = try await repository.runner.run(["checkout", "-q", "-b", "side"])
        try await commit(repository, theirs, message: "theirs")
        let side = try #require(try await repository.runner.status().branch.oid)

        _ = try await repository.runner.run(["checkout", "-q", "main"])
        try await commit(repository, ours, message: "ours")
        return side
    }

    /// 写入或删除文件后提交全部改动。
    private func commit(
        _ repository: TemporaryRepository,
        _ files: [String: String?],
        message: String
    ) async throws {
        for (path, content) in files {
            let url = repository.directory.appending(path: path)

            if let content {
                try Data(content.utf8).write(to: url)
            } else {
                try FileManager.default.removeItem(at: url)
            }
        }

        _ = try await repository.runner.run(["add", "-A"])
        _ = try await repository.runner.run(["commit", "-q", "-m", message])
    }
}
