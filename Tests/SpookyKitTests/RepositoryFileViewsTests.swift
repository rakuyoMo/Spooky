import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryFileViewsTests

/// `RepositoryFileViews` 经 Rust FFI 的往返烟雾与错误映射测试。
struct RepositoryFileViewsTests {
    /// 验证 `entries`、`contents`、`blame` 与 `history`（`page` / `count` / `diff`）的 FFI 往返，
    /// 以及非法分页与非法修订触发的 `RepositoryReadError.invalidQuery` 映射。
    @Test("FileViews FFI 往返与 invalidQuery 错误映射")
    func ffiRoundTrip() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()

        let runner = fixture.runner
        let directory = fixture.directory.appending(path: "dir")
        let file = directory.appending(path: "hello.txt")

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        try Data("one\ntwo\n".utf8).write(to: file)

        _ = try await runner.run(["add", "--", "dir/hello.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "initial"])

        let head = try await RepositoryReferences(runner: runner).resolve("HEAD")
        let history = RepositoryHistory(runner: runner)
        let commit = try #require(try await history.page(roots: [head]).commits.first)
        let views = RepositoryFileViews(runner: runner)

        // 逐层列出树条目并读取文件内容。
        let rootEntries = try await views.entries(ofTree: commit.tree)
        let dirEntry = try #require(rootEntries.first { $0.path == "dir" && $0.isDirectory })

        let subEntries = try await views.entries(ofTree: dirEntry.objectID, in: "dir")
        let fileEntry = try #require(subEntries.first { $0.path == "dir/hello.txt" })

        #expect(try await views.contents(of: fileEntry) == Data("one\ntwo\n".utf8))

        // 验证 Blame 与文件历史查询（分页、计数、单文件补丁）。
        let blame = try await views.blame("dir/hello.txt", at: head)

        #expect(blame.lines == ["one", "two"])
        #expect(blame.commits[head]?.summary == "initial")

        let page = try await views.page(of: "dir/hello.txt", from: head)
        let total = try await views.count(of: "dir/hello.txt", from: head)
        let diff = try await views.diff(of: "dir/hello.txt", in: head)

        #expect(page.commits.map(\.id) == [head])
        #expect(total == 1)
        #expect(!(diff.diff?.files.first?.hunks.isEmpty ?? true))

        // 核对 Swift 参数守卫与 Rust FFI 的 `invalidQuery` 错误映射。
        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await views.page(of: "dir/hello.txt", from: head, offset: -1)
        }

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await views.blame("dir/hello.txt", at: "HEAD")
        }

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await views.entries(ofTree: "HEAD")
        }
    }
}
