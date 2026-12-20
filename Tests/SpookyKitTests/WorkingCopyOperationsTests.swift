import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - WorkingCopyOperationsTests

/// 验证工作区核心读写服务的 FFI 薄桥接往返与 `WorkingCopyError` / `CoreFailure` 映射。
struct WorkingCopyOperationsTests {
    /// 覆盖 `status`、`diff`、`patch`、`apply`、`stage`、`stageAll`、`discard` 与 `restore` 的完整 FFI 往返。
    @Test("工作区状态、补丁、暂存、丢弃与恢复往返")
    func operationsRoundTrip() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let service = WorkingCopyOperations(runner: repository.runner)
        let target = repository.directory.appending(path: "文件 [*].txt")
        let added = repository.directory.appending(path: "added.txt")

        try Data("line 1\nline 2\nline 3\n".utf8).write(to: target)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "base", body: "")
        let firstRevision = try #require(try await repository.runner.status().branch.oid)

        // 按行暂存与整块补丁读取经 FFI 往返。
        try Data("changed 1\nline 2\nchanged 3\n".utf8).write(to: target)

        let modified = try #require(try await repository.runner.status().entries.first { $0.path == "文件 [*].txt" })
        let patchData = try await service.patch(for: modified, side: .unstaged, options: DiffOptions())

        #expect(!patchData.isEmpty)

        let unstaged = try await service.diff(for: modified, side: .unstaged)
        let firstHunk = try #require(unstaged.diff?.files.first?.hunks.first)
        let firstPair = Set(
            firstHunk.lines
                .filter { $0.isChange && $0.content.contains(Data("1".utf8)) }
                .map(\.id)
        )

        try await service.apply(unstaged, file: 0, hunk: 0, lines: firstPair)
        #expect(try await repository.runner.run(["show", ":文件 [*].txt"]) == Data("changed 1\nline 2\nline 3\n".utf8))

        // 取消暂存指定条目并提交新版，再经 `restore` 恢复到第一版。
        let stagedEntry = try #require(try await repository.runner.status().entries.first { $0.path == "文件 [*].txt" })

        try await service.stage([stagedEntry], staged: false)
        #expect(try await repository.runner.run(["diff", "--cached", "--name-only"]).isEmpty)

        try Data("new\n".utf8).write(to: added)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "second", body: "")

        try await service.restore(["文件 [*].txt", "added.txt"], to: firstRevision)
        #expect(try Data(contentsOf: target) == Data("line 1\nline 2\nline 3\n".utf8))
        #expect(!FileManager.default.fileExists(atPath: added.path))

        // 丢弃已跟踪修改与永久删除未跟踪文件。
        let untracked = repository.directory.appending(path: "untracked.txt")

        try Data("dirty\n".utf8).write(to: target)
        try Data("temp\n".utf8).write(to: untracked)

        let removed = try await service.discard(try await repository.runner.status().entries, removal: .permanent)

        #expect(removed.isEmpty)
        #expect(try await repository.runner.status().entries.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: untracked.path))
    }

    /// 核对 `WorkingCopyError` 四类错误（`staleSnapshot`、`invalidSelection`、`unsupportedFile`、`whitespaceMismatch`）
    /// 的 FFI 映射与 `CoreFailure` 分类。
    @Test("WorkingCopyError 映射与 CoreFailure 分类")
    func errorAndCoreFailureMapping() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let service = WorkingCopyOperations(runner: repository.runner)
        let file = repository.directory.appending(path: "file.txt")

        try Data("a\nb\n".utf8).write(to: file)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "base", body: "")

        // `unsupportedFile`：未跟踪目录无法生成单文件 Diff。
        await #expect(throws: WorkingCopyError.unsupportedFile) {
            _ = try await service.diff(for: StatusEntry(kind: .untracked, path: "dir/"), side: .unstaged)
        }

        // `invalidSelection` 与 `staleSnapshot`：非法行号与过时快照均被拒绝。
        try Data("a\nb\nc\n".utf8).write(to: file)

        let entry = try #require(try await repository.runner.status().entries.first)
        let snapshot = try await service.diff(for: entry, side: .unstaged)

        await #expect(throws: WorkingCopyError.invalidSelection) {
            try await service.apply(snapshot, file: 0, hunk: 0, lines: [999])
        }

        try Data("a\nb\nd\n".utf8).write(to: file)

        await #expect(throws: WorkingCopyError.staleSnapshot) {
            try await service.apply(snapshot, file: 0, hunk: 0)
        }

        // `whitespaceMismatch`：忽略空白后与逐字节补丁无法按行对齐。
        try Data("b \na\n".utf8).write(to: file)

        let whitespaceSnapshot = try await service.diff(
            for: entry,
            side: .unstaged,
            options: DiffOptions(ignoresWhitespace: true)
        )
        let deletion = try #require(
            whitespaceSnapshot.diff?.files.first?.hunks.first?.lines.first { $0.prefix == 45 }
        )

        await #expect(throws: WorkingCopyError.whitespaceMismatch) {
            try await service.apply(whitespaceSnapshot, file: 0, hunk: 0, lines: [deletion.id])
        }

        // 核对四种错误向 `CoreFailure` 的结构化归类。
        let expected: [(WorkingCopyError, FailureReason)] = [
            (.staleSnapshot, .workingCopy(.staleSnapshot)),
            (.invalidSelection, .workingCopy(.invalidSelection)),
            (.unsupportedFile, .workingCopy(.unsupportedFile)),
            (.whitespaceMismatch, .workingCopy(.whitespaceMismatch)),
        ]

        for (error, reason) in expected {
            let failure = CoreFailure(error: error, opening: false, location: nil, writing: true)

            #expect(failure.kind == .repository)
            #expect(failure.reason == reason)
        }
    }
}
