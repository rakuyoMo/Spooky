import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - RevisionExportTests

/// `RevisionExport` 经 Rust FFI 的归档、目录导出、条目导出、补丁保存与取消处理的薄桥接烟雾测试。
struct RevisionExportTests {
    /// 覆盖 `archive`、`export(_:to:)`、`export(_:paths:into:)`（含 `RevisionExportFailure` 映射）、
    /// `savePatches`（含 `formatting` 闭包）、`savePatchesToRepositoryRoot` 与取消处理。
    @Test("RevisionExport FFI 往返：归档、导出、补丁保存、错误映射与取消")
    func ffiRoundTrip() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()

        let first = try await Self.commit(
            fixture,
            files: [
                "a.txt": Data("one\n".utf8),
                "locked/x.txt": Data("x\n".utf8),
            ],
            message: "first commit"
        )
        let second = try await Self.commit(
            fixture,
            files: ["b.txt": Data("two\n".utf8)],
            message: "second commit"
        )

        let output = try Self.outputDirectory()
        defer { try? FileManager.default.removeItem(at: output) }

        let export = RevisionExport(runner: fixture.runner)

        try await Self.verifyArchiveAndExport(export: export, revision: second, output: output)
        try await Self.verifyPatchesAndCancellation(export: export, first: first, second: second, output: output)
    }
}

// MARK: - Helpers

extension RevisionExportTests {
    /// 验证 `archive`、`export(_:to:)` 与 `export(_:paths:into:)` 的 FFI 往返及 `RevisionExportFailure` 映射。
    private static func verifyArchiveAndExport(
        export: RevisionExport,
        revision: String,
        output: URL
    ) async throws {
        let zipURL = output.appending(path: "archive.zip")
        let tarURL = output.appending(path: "partial.tar")

        try await export.archive(revision, format: .zip, to: zipURL)
        try await export.archive(revision, paths: ["a.txt"], format: .tar, to: tarURL)

        #expect(try Data(contentsOf: zipURL).prefix(2) == Data("PK".utf8))
        #expect(try !Data(contentsOf: tarURL).isEmpty)

        // 验证整棵树导出与非哈希版本的 `invalidQuery` 映射。
        let treeURL = output.appending(path: "tree")
        try await export.export(revision, to: treeURL)

        #expect(try Data(contentsOf: treeURL.appending(path: "a.txt")) == Data("one\n".utf8))

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await export.export("HEAD", to: output.appending(path: "invalid"))
        }

        // 验证条目导出与只读目录触发的 `RevisionExportFailure` 部分失败映射。
        let itemsURL = output.appending(path: "items")
        try FileManager.default.createDirectory(at: itemsURL, withIntermediateDirectories: false)
        try await export.export(revision, paths: ["a.txt"], into: itemsURL)

        #expect(try Data(contentsOf: itemsURL.appending(path: "a.txt")) == Data("one\n".utf8))

        let locked = itemsURL.appending(path: "locked")
        try FileManager.default.createDirectory(at: locked, withIntermediateDirectories: false)
        try FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: locked.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: locked.path) }

        let failure = await #expect(throws: RevisionExportFailure.self) {
            try await export.export(revision, paths: ["locked/x.txt", "b.txt"], into: itemsURL)
        }

        #expect(failure?.items.map(\.path) == ["locked/x.txt"])
        #expect(!(failure?.items.first?.reason.isEmpty ?? true))
        #expect(try Data(contentsOf: itemsURL.appending(path: "b.txt")) == Data("two\n".utf8))
    }

    /// 验证 `savePatches`（含 `formatting` 闭包）、`savePatchesToRepositoryRoot` 与取消处理。
    private static func verifyPatchesAndCancellation(
        export: RevisionExport,
        first: String,
        second: String,
        output: URL
    ) async throws {
        let patchesURL = output.appending(path: "patches")
        try FileManager.default.createDirectory(at: patchesURL, withIntermediateDirectories: false)

        let formattedCommits = Mutex<[String]>([])

        let saved = try await export.savePatches(
            [first, second],
            omitsPrefixes: false,
            to: patchesURL
        ) { commit, format in
            formattedCommits.withLock { $0.append(commit) }
            try await format()
        }

        #expect(formattedCommits.withLock { $0 } == [first, second])
        #expect(saved.count == 2)
        #expect(saved.allSatisfy { FileManager.default.fileExists(atPath: $0.path) })

        let rooted = try await export.savePatchesToRepositoryRoot([first], omitsPrefixes: true)
        let rootPatch = try #require(rooted.first)

        #expect(String(decoding: try Data(contentsOf: URL(filePath: rootPatch)), as: UTF8.self).contains("+++ a.txt\n"))

        // 归档取消后不残留半成品文件，补丁循环取消后抛出 `CancellationError`。
        let cancelledDir = output.appending(path: "cancelled")
        try FileManager.default.createDirectory(at: cancelledDir, withIntermediateDirectories: false)

        let archiveTask = Task {
            try await export.archive(second, format: .tar, to: cancelledDir.appending(path: "cancelled.tar"))
        }
        archiveTask.cancel()
        _ = await archiveTask.result

        #expect(try FileManager.default.contentsOfDirectory(atPath: cancelledDir.path).isEmpty)

        let cancelledPatches = Task {
            try await export.savePatches([first, second], omitsPrefixes: false, to: cancelledDir) { commit, format in
                try await format()

                if commit == first {
                    withUnsafeCurrentTask { $0?.cancel() }
                }
            }
        }

        await #expect(throws: CancellationError.self) {
            try await cancelledPatches.value
        }
    }

    /// 本机临时输出目录。
    private static func outputDirectory() throws -> URL {
        let directory = FileManager.default.temporaryDirectory.appending(path: "Spooky-导出-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory
    }

    /// 写入文件后提交全部改动，返回提交哈希。
    private static func commit(
        _ fixture: TemporaryRepository,
        files: [String: Data],
        message: String
    ) async throws -> String {
        for (path, content) in files {
            let url = fixture.directory.appendingPathComponent(path)

            try FileManager.default.createDirectory(
                at: url.deletingLastPathComponent(),
                withIntermediateDirectories: true
            )

            try content.write(to: url)
        }

        _ = try await fixture.runner.run(["add", "--all"])
        _ = try await fixture.runner.run(["commit", "-q", "-m", message])

        return try await RepositoryReferences(runner: fixture.runner).resolve("HEAD")
    }
}
