import Foundation
import Testing

@testable import SpookyMacAdapters

extension FilePathEnvironmentTests {
    /// 路径环境污染不能把大小写不同的索引文件或重建的旧路径加入按行写入。
    @Test("路径环境隔离覆盖工作区写入", arguments: [false, true])
    func workingCopyEnvironment(custom: Bool) async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let original = (1 ... 12).map { "line \($0)\n" }.joined()
        let oldFile = repository.directory.appending(path: "old")
        let newFile = repository.directory.appending(path: "new")

        try Data(original.utf8).write(to: oldFile)
        try Data("unrelated\n".utf8).write(to: repository.directory.appending(path: "outside"))
        _ = try await repository.runner.run(["add", "--all"])
        _ = try await repository.runner.run(["commit", "-qm", "base"])

        // 建立真实 R100 重命名并在工作区写入两处改动。
        let temporary = repository.directory.appending(path: ".git/moving")

        try FileManager.default.moveItem(at: oldFile, to: temporary)
        try FileManager.default.moveItem(at: temporary, to: newFile)
        _ = try await repository.runner.run(["add", "--all"])

        let changed = original
            .replacingOccurrences(of: "line 2\n", with: "changed 2\n")
            .replacingOccurrences(of: "line 10\n", with: "changed 10\n")

        try Data(changed.utf8).write(to: newFile)

        // 旧路径重建为未跟踪文件，索引里另有一个只差大小写的 NEW。
        let protected = Data([0, 0xFE, 0xFF])

        try protected.write(to: oldFile)

        let output = try await repository.runner.run(["hash-object", "-w", "--stdin"], input: protected)
        let blob = String(decoding: output, as: UTF8.self).trimmingCharacters(in: .newlines)

        _ = try await repository.runner.run(["update-index", "--add", "--cacheinfo", "100644", blob, "NEW"])
        let originalIndex = try await repository.runner.run(["ls-files", "--stage", "-z", "--", "NEW"])

        let entry = try #require(try await repository.runner.status().entries.first { $0.path == "new" })
        let runner = Self.pollutedRunner(path: repository.directory.path, custom: custom)
        let service = WorkingCopyOperations(runner: runner)
        let snapshot = try await service.diff(for: entry, side: .unstaged)

        #expect(snapshot.diff?.files.count == 1)

        // 非法选择被拒绝，旧路径不受影响。
        await #expect(throws: WorkingCopyError.invalidSelection) {
            try await service.apply(snapshot, file: 0, hunk: 0, lines: [999])
        }

        #expect(try Data(contentsOf: oldFile) == protected)
        #expect(try await repository.runner.status().entries.contains { $0.path == "old" && $0.kind == .untracked })

        // 整块暂存只写入所选文件。
        try await service.apply(snapshot, file: 0, hunk: 0)
        #expect(try Data(contentsOf: oldFile) == protected)
        #expect(try await repository.runner.status().entries.contains { $0.path == "old" && $0.kind == .untracked })
        #expect(try await repository.runner.run(["ls-files", "--stage", "-z", "--", "NEW"]) == originalIndex)
        #expect(try await repository.runner.run(["show", ":new"]) != Data(original.utf8))
    }
}
