import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - WorkingCopyFileOperationsTests

/// 验证工作区文件操作服务的 FFI 薄桥接往返与 `WorkingCopyFileError` / `CoreFailure` 映射。
struct WorkingCopyFileOperationsTests {
    /// 覆盖 `move`、`untrack`、`setAssumeUnchanged`、`assumedUnchanged`、`binaryPaths`、
    /// `ignorePatterns`、`addIgnorePatterns` 与 `applyPatch` 的 FFI 往返。
    @Test("文件移动、停止跟踪、标记、二进制检测、忽略规则与补丁往返")
    func fileOperationsRoundTrip() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let service = WorkingCopyOperations(runner: repository.runner)
        let special = "文件 ' [*].txt"
        let textFile = repository.directory.appending(path: special)
        let binaryFile = repository.directory.appending(path: "blob.bin")

        try Data("1\n2\n3\n4\n".utf8).write(to: textFile)
        try Data([0, 1, 2, 3]).write(to: binaryFile)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "base", body: "")

        // `move`（已跟踪与未跟踪）及 `untrack`。
        try Data("temp\n".utf8).write(to: repository.directory.appending(path: "tmp.txt"))
        try await service.move("tmp.txt", to: "moved.txt", tracked: false)
        #expect(FileManager.default.fileExists(atPath: repository.directory.appending(path: "moved.txt").path))

        try await service.move(special, to: "renamed.txt", tracked: true)
        #expect(try await repository.runner.status().entries.contains { $0.path == "renamed.txt" && $0.staged == .renamed })
        try await service.commit(subject: "renamed", body: "")

        try await service.untrack(["renamed.txt"])
        let entries = try await repository.runner.status().entries

        #expect(entries.contains { $0.path == "renamed.txt" && $0.staged == .deleted })
        #expect(entries.contains { $0.path == "renamed.txt" && $0.kind == .untracked })

        // `setAssumeUnchanged`、`assumedUnchanged` 与 `binaryPaths`。
        try await service.setAssumeUnchanged(["blob.bin"], true)
        #expect(try await service.assumedUnchanged(["blob.bin", "missing.txt"]) == ["blob.bin"])

        try await service.setAssumeUnchanged(["blob.bin"], false)
        #expect(try await service.assumedUnchanged(["blob.bin"]).isEmpty)
        #expect(try await service.binaryPaths(["blob.bin", "missing.txt"]) == ["blob.bin"])

        // `ignorePatterns` 与 `addIgnorePatterns`。
        let patterns = WorkingCopyOperations.ignorePatterns(for: ["dir/#note "], scope: .name)

        #expect(patterns == ["\\#note\\ "])

        try await service.addIgnorePatterns(["moved.txt"], to: .exclude)
        try await service.addIgnorePatterns(["*.log"], to: .gitignore)

        let exclude = try String(
            contentsOf: repository.directory.appending(path: ".git/info/exclude"),
            encoding: .utf8
        )
        let gitignore = try String(
            contentsOf: repository.directory.appending(path: ".gitignore"),
            encoding: .utf8
        )

        #expect(exclude == "moved.txt\n")
        #expect(gitignore == "*.log\n")

        // `applyPatch` 成功应用。
        let patchTarget = repository.directory.appending(path: "patch.txt")

        try Data("one\ntwo\n".utf8).write(to: patchTarget)
        _ = try await repository.runner.run(["add", "--", "patch.txt"])
        try await service.commit(subject: "patch", body: "")

        try Data("one\nTWO\n".utf8).write(to: patchTarget)
        let patch = try await repository.runner.run(["diff", "--full-index", "--", "patch.txt"])
        try Data("one\ntwo\n".utf8).write(to: patchTarget)

        try await service.applyPatch(patch)
        #expect(try Data(contentsOf: patchTarget) == Data("one\nTWO\n".utf8))
    }

    /// 核对 `WorkingCopyFileError`（`destinationExists`、`patchPreimageMismatch`）的 FFI 映射与 `CoreFailure` 分类。
    @Test("WorkingCopyFileError 映射与 CoreFailure 分类")
    func errorAndCoreFailureMapping() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let service = WorkingCopyOperations(runner: repository.runner)
        let target = repository.directory.appending(path: "file.txt")
        let untracked = repository.directory.appending(path: "untracked.txt")

        try Data("1\n2\n3\n4\n5\n6\n7\n8\n".utf8).write(to: target)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "base", body: "")

        // 未跟踪移动遇到已存在目标时抛出 `destinationExists`。
        try Data("x\n".utf8).write(to: untracked)

        await #expect(throws: WorkingCopyFileError.destinationExists) {
            try await service.move("untracked.txt", to: "file.txt", tracked: false)
        }

        // 文件已被修改导致补丁前像不一致时抛出 `patchPreimageMismatch`。
        try Data("1\nTWO\n3\n4\n5\n6\n7\n8\n".utf8).write(to: target)
        let patch = try await repository.runner.run(["diff", "--full-index", "--", "file.txt"])
        try Data("1\n2\n3\n4\n5\n6\n7\nEIGHT\n".utf8).write(to: target)

        await #expect(throws: WorkingCopyFileError.patchPreimageMismatch(["file.txt"])) {
            try await service.applyPatch(patch)
        }

        let existsFailure = CoreFailure(
            error: WorkingCopyFileError.destinationExists,
            opening: false,
            location: nil,
            writing: true
        )
        let mismatchFailure = CoreFailure(
            error: WorkingCopyFileError.patchPreimageMismatch(["file.txt"]),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(existsFailure.kind == .repository)
        #expect(existsFailure.reason == .workingCopy(.destinationExists))
        #expect(mismatchFailure.kind == .repository)
        #expect(mismatchFailure.reason == .workingCopy(.patchPreimageMismatch))
        #expect(mismatchFailure.diagnostic == "file.txt")
    }
}
