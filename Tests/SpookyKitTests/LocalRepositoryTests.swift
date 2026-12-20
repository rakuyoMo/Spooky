import Foundation
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - LocalRepositoryTests

/// 验证 `openLocalRepository`、`GitVersion` 经 `SpookyServices` 的 FFI 薄桥接往返与 `RepositoryOpenError` 映射。
struct LocalRepositoryTests {
    /// 核对 `openLocalRepository` 根路径归一、`GitVersion` 解析桥接及常见失败映射。
    @Test("本机工作区打开与 GitVersion 桥接往返")
    func openAndVersionBridge() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let root = temporary.directory.appendingPathComponent("repo")
        let subdirectory = root.appendingPathComponent("sub")

        try FileManager.default.createDirectory(at: subdirectory, withIntermediateDirectories: true)
        try await RepositoryTemplate.create(at: root)

        let direct = try await temporary.runner(at: root.path).openLocalRepository()
        let opened = try await temporary.runner(at: subdirectory.path).openLocalRepository()

        #expect(opened == direct)
        #expect(opened.name == "repo")

        // 非仓库与缺失 Git 可执行文件错误映射。
        let notRepo = await #expect(throws: GitError.self) {
            try await temporary.runner.openLocalRepository()
        }

        #expect(notRepo?.category == .notRepository)

        let missingExecutable = temporary.directory.appending(path: "missing-git").path

        let unavailable = await #expect(throws: RepositoryOpenError.self) {
            try await temporary.runner(at: root.path, executable: missingExecutable).openLocalRepository()
        }

        guard case .gitUnavailable(let path) = unavailable else {
            Issue.record("缺失 Git 可执行文件应报告为 gitUnavailable")
            return
        }

        #expect(path == missingExecutable)

        // `GitVersion` 桥接与最低版本比较。
        let supported = try #require(GitVersion(output: Data("git version 2.41.0 (Apple Git-200)\n".utf8)))
        let old = try #require(GitVersion(output: Data("git version 2.9.9\n".utf8)))

        #expect(supported == .minimum)
        #expect(old < .minimum)
        #expect(GitVersion(output: Data("git version 2.41.0bad".utf8)) == nil)
    }

    /// 核对 `RepositoryOpenError` 全变体到 `CoreFailure` 的归类映射。
    @Test("RepositoryOpenError 到 CoreFailure 映射")
    func openErrorMapping() {
        let sampleResult = GitCommandResult(
            arguments: ["--version"],
            standardOutput: Data("git version 2.40.0\n".utf8),
            standardError: Data(),
            terminationStatus: .exited(0),
            isCancelled: false
        )

        let cases: [(RepositoryOpenError, FailureKind, GitFailureReason)] = [
            (.requiresLocalAbsolutePath, .repository, .pathUnavailable),
            (.gitUnavailable(path: "/missing/git"), .environment, .gitProgramUnavailable),
            (.invalidGitVersion(sampleResult), .version, .unsupportedGitVersion),
            (.unsupportedGitVersion(sampleResult), .version, .unsupportedGitVersion),
            (.invalidWorktreeResponse(sampleResult), .repository, .notWorkingTree),
        ]

        for (error, kind, reason) in cases {
            let failure = CoreFailure(error: error, opening: true, location: nil, writing: false)

            #expect(failure.kind == kind)
            #expect(failure.reason == .git(reason))
        }
    }
}
