import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryFileCacheTests

/// 验证 `RepositoryFileCache` 经 `SpookyServices` 的 FFI 薄桥接往返。
struct RepositoryFileCacheTests {
    /// 核对 `store`、`directory`、`removeAll`、`workingTreeFile` 与 `RepositoryFiles.download` 的桥接往返。
    @Test("文件缓存接口桥接往返与清理")
    func cacheBridge() async throws {
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        let cache = RepositoryFileCache(runner: repository.runner)
        let stored = try cache.store(Data("one".utf8), named: "目录/图 片 [1].png")

        #expect(stored.lastPathComponent == "图 片 [1].png")
        #expect(try Data(contentsOf: stored) == Data("one".utf8))

        let dir = try cache.directory(named: "diff-dir")

        #expect(FileManager.default.fileExists(atPath: dir.path))

        cache.removeAll()
        #expect(!FileManager.default.fileExists(atPath: stored.path))

        // 本机工作区文件直接交出原路径。
        let path = "子 目录/文件 [1].txt"
        let file = repository.directory.appending(path: path)

        try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("content".utf8).write(to: file)

        #expect(try await cache.workingTreeFile(path).standardizedFileURL == file.standardizedFileURL)

        // 下载接口复制到指定位置。
        let copy = repository.directory.appending(path: "copy.txt")

        try await RepositoryFiles(runner: repository.runner).download(file.path, to: copy)
        #expect(try Data(contentsOf: copy) == Data("content".utf8))
    }
}
