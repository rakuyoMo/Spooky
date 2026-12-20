import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - ExternalToolFilesTests

/// 验证 `ExternalToolFiles`、`MergeToolFiles`、`EditingCopy` 经 `SpookyServices` 的 FFI 薄桥接往返与错误映射。
struct ExternalToolFilesTests {
    /// 核对 `file(_:at:)` 与 `directories(_:left:right:)` 的 FFI 往返。
    @Test("外部比较文件与目录对比桥接往返")
    func comparisonBridge() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let path = "a.txt"

        try Data("base\n".utf8).write(to: repository.directory.appending(path: path))
        _ = try await repository.runner.run(["add", path])
        _ = try await repository.runner.run(["commit", "-q", "-m", "base"])

        let baseCommit = String(decoding: try await repository.runner.run(["rev-parse", "HEAD"]), as: UTF8.self)
            .trimmingCharacters(in: .newlines)

        try Data("working\n".utf8).write(to: repository.directory.appending(path: path))

        let cache = RepositoryFileCache(runner: repository.runner)
        defer { cache.removeAll() }

        let tools = ExternalToolFiles(cache: cache)
        let committed = try await tools.file(path, at: .commit(baseCommit))
        let working = try await tools.file(path, at: .workingTree)

        #expect(try String(contentsOf: committed, encoding: .utf8) == "base\n")
        #expect(working.standardizedFileURL == repository.directory.appending(path: path).standardizedFileURL)

        let (left, right) = try await tools.directories(
            [ComparedFile(path: path)],
            left: (.head, "HEAD"),
            right: (.workingTree, "WORK")
        )

        #expect(try String(contentsOf: left.appending(path: path), encoding: .utf8) == "base\n")
        #expect(try String(contentsOf: right.appending(path: path), encoding: .utf8) == "working\n")
    }

    /// 核对 `prepareMerge`、`applyMergeResult`、`editingCopy`、`writeBack` 往返及全部服务错误映射。
    @Test("合并工具、编辑器副本桥接往返与错误映射")
    func mergeEditingAndErrorMappingBridge() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let fileURL = repository.directory.appending(path: "file.txt")
        let goneURL = repository.directory.appending(path: "gone.txt")

        try Data("base\n".utf8).write(to: fileURL)
        try Data("base\n".utf8).write(to: goneURL)
        _ = try await repository.runner.run(["add", "-A"])
        _ = try await repository.runner.run(["commit", "-q", "-m", "base"])

        _ = try await repository.runner.run(["checkout", "-q", "-b", "side"])
        try Data("theirs\n".utf8).write(to: fileURL)
        try FileManager.default.removeItem(at: goneURL)
        _ = try await repository.runner.run(["add", "-A"])
        _ = try await repository.runner.run(["commit", "-q", "-m", "theirs"])

        _ = try await repository.runner.run(["checkout", "-q", "main"])
        try Data("ours\n".utf8).write(to: fileURL)
        try Data("ours\n".utf8).write(to: goneURL)
        _ = try await repository.runner.run(["add", "-A"])
        _ = try await repository.runner.run(["commit", "-q", "-m", "ours"])

        _ = try await repository.runner.execute(["merge", "--no-edit", "side"], acceptedExitCodes: [1])

        let cache = RepositoryFileCache(runner: repository.runner)
        defer { cache.removeAll() }

        let tools = ExternalToolFiles(cache: cache)
        let entries = try await repository.runner.status().entries

        let conflict = try #require(entries.first { $0.path == "file.txt" })
        let mergeFiles = try await tools.prepareMerge(conflict)

        #expect(mergeFiles.path == "file.txt")
        #expect(mergeFiles.hasBase)
        #expect(try mergeFiles.result() == nil)

        try Data("merged\n".utf8).write(to: mergeFiles.merged)
        #expect(try mergeFiles.result() == Data("merged\n".utf8))

        // 外部改写触发 `ExternalToolError.fileChanged`。
        let marked = try Data(contentsOf: fileURL)

        try Data("elsewhere\n".utf8).write(to: fileURL)

        let service = WorkingCopyOperations(runner: repository.runner)

        await #expect(throws: ExternalToolError.fileChanged) {
            try await service.applyMergeResult(Data("merged\n".utf8), for: mergeFiles, keepBackup: true)
        }

        try marked.write(to: fileURL)
        try await service.applyMergeResult(Data("merged\n".utf8), for: mergeFiles, keepBackup: false)
        #expect(try String(contentsOf: fileURL, encoding: .utf8) == "merged\n")

        // 删除与修改的冲突映射为 `ConflictResolutionError.versionUnavailable`。
        let gone = try #require(entries.first { $0.path == "gone.txt" })

        await #expect(throws: ConflictResolutionError.versionUnavailable) {
            _ = try await tools.prepareMerge(gone)
        }

        // `editingCopy` 缺失文件映射为 `CocoaError(.fileReadNoSuchFile)`，正常副本可写回并检测 `fileChanged`。
        let missingError = await #expect(throws: CocoaError.self) {
            _ = try await cache.editingCopy(of: "no-such-file.txt")
        }

        #expect(missingError?.code == .fileReadNoSuchFile)

        let copy = try await cache.editingCopy(of: "file.txt")

        #expect(try await !cache.writeBack(copy))
        try Data("edited\n".utf8).write(to: copy.file)
        #expect(try await cache.writeBack(copy))
        #expect(try String(contentsOf: fileURL, encoding: .utf8) == "edited\n")
    }
}
