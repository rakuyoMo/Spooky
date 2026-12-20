import Foundation
import SpookyDomain
import Testing

@testable import SpookyMacAdapters

// MARK: - DiffOptionsTests

/// 验证 `DiffOptions`（含 `ignoresWhitespace`）与 `DiffImageSource` 的 FFI 薄桥接往返。
struct DiffOptionsTests {
    /// 核对上下文行数、显示整个文件与忽略空白选项通过 FFI 往返，及 `onlyWhitespaceChanges` 标记。
    @Test("DiffOptions 桥接与忽略空白写回往返")
    func diffOptionsBridgeAndWhitespace() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let service = WorkingCopyOperations(runner: repository.runner)
        let file = repository.directory.appending(path: "file")

        try Data("func a() {\none\ntwo\n}\n".utf8).write(to: file)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "base", body: "")

        // 只改空白时 `onlyWhitespaceChanges` 为真且解析出的文件为空。
        try Data("func a() {\n    one\n    two\n}\n".utf8).write(to: file)

        let entry = try #require(try await repository.runner.status().entries.first)
        let ignoreOptions = DiffOptions(contextLines: 1, showsEntireFile: true, ignoresWhitespace: true)
        let whitespaceOnly = try await service.diff(for: entry, side: .unstaged, options: ignoreOptions)

        #expect(whitespaceOnly.onlyWhitespaceChanges)
        #expect(try #require(whitespaceOnly.diff).files.isEmpty)

        // 加入真实改动后，忽略空白仅暂存语义改动，缩进留在工作区。
        try Data("func a() {\n    one\n    two\n}\nthree\n".utf8).write(to: file)

        let snapshot = try await service.diff(for: entry, side: .unstaged, options: ignoreOptions)

        #expect(!snapshot.onlyWhitespaceChanges)

        try await service.apply(snapshot, file: 0, hunk: 0)
        #expect(
            String(decoding: try await repository.runner.run(["show", ":file"]), as: UTF8.self)
                == "func a() {\none\ntwo\n}\nthree\n"
        )
    }

    /// 核对 `DiffImageSource` 在工作区、暂存区以及 LFS 缺失 / 截断 / 有效对象下的 FFI 往返。
    @Test("DiffImageSource 工作区、暂存区与 LFS 对象读取往返")
    func imageAndLFSContentsRoundTrip() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()

        let service = WorkingCopyOperations(runner: repository.runner)
        let image = repository.directory.appending(path: "图 片.png")
        let first = Data([0x89, 0x50, 0x4E, 0x47, 0, 1, 2])
        let second = Data([0x89, 0x50, 0x4E, 0x47, 0, 3, 4, 5])

        try first.write(to: image)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "image", body: "")
        try second.write(to: image)

        let source = DiffImageSource(runner: repository.runner)
        let entry = try #require(try await repository.runner.status().entries.first { $0.path == "图 片.png" })
        let unstaged = try #require(try await service.diff(for: entry, side: .unstaged).diff?.files.first)
        let worktree = try await source.contents(of: unstaged, path: entry.path, newFromWorkingTree: true)

        #expect(worktree.old == .data(first))
        #expect(worktree.new == .data(second))

        try await service.stageAll(staged: true)

        let stagedEntry = try #require(try await repository.runner.status().entries.first { $0.path == "图 片.png" })
        let stagedFile = try #require(try await service.diff(for: stagedEntry, side: .staged).diff?.files.first)
        let indexContents = try await source.contents(
            of: stagedFile,
            path: stagedEntry.path,
            newFromWorkingTree: false
        )

        #expect(indexContents.old == .data(first))
        #expect(indexContents.new == .data(second))

        // LFS 指针对象缺失、截断与完整读取。
        let oldImage = Data([0x52, 0x49, 0x46, 0x46, 0x10, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 1, 2])
        let newImage = Data([0x52, 0x49, 0x46, 0x46, 0x14, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 3, 4, 5, 6])
        let oldPointer = try #require(
            LFSPointer(oid: String(repeating: "1", count: 64), size: Int64(oldImage.count))
        )
        let newPointer = try #require(
            LFSPointer(oid: String(repeating: "2", count: 64), size: Int64(newImage.count))
        )
        let webp = repository.directory.appending(path: "图 片.webp")

        try Data(pointerText(oldPointer).utf8).write(to: webp)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "lfs-1", body: "")

        try Data(pointerText(newPointer).utf8).write(to: webp)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "lfs-2", body: "")

        let commonObjects = repository.directory.appending(path: ".git/lfs/objects")

        try writeLFSObject(Data([1, 2]), for: oldPointer, in: commonObjects)
        try writeLFSObject(newImage, for: newPointer, in: commonObjects)

        let head = String(decoding: try await repository.runner.run(["rev-parse", "HEAD"]), as: UTF8.self)
            .trimmingCharacters(in: .newlines)
        let commitDiff = try await RepositoryHistory(runner: repository.runner)
            .diff(in: head, file: RepositoryFileViews.change(of: "图 片.webp"))
        let lfsFile = try #require(commitDiff.diff?.files.first)

        // 大小不符视为缺失，补齐后读出两侧真实内容。
        let partial = try await source.contents(of: lfsFile, path: "图 片.webp", newFromWorkingTree: false)

        #expect(partial.old == .missingLFSObject(oldPointer))
        #expect(partial.new == .data(newImage))

        try writeLFSObject(oldImage, for: oldPointer, in: commonObjects)

        let complete = try await source.contents(of: lfsFile, path: "图 片.webp", newFromWorkingTree: false)

        #expect(complete.old == .data(oldImage))
        #expect(complete.new == .data(newImage))
    }
}

// MARK: - Helpers

extension DiffOptionsTests {
    /// 构造标准 Git LFS v1 指针文本。
    private func pointerText(_ pointer: LFSPointer) -> String {
        """
        \(LFSPointer.versionLine)
        oid sha256:\(pointer.oid)
        size \(pointer.size)

        """
    }

    /// 将字节写入 LFS `objects/` 目录下对应的分桶路径。
    private func writeLFSObject(_ data: Data, for pointer: LFSPointer, in objectsDirectory: URL) throws {
        let target = objectsDirectory.appending(path: pointer.objectRelativePath)

        try FileManager.default.createDirectory(
            at: target.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )
        try data.write(to: target)
    }
}
