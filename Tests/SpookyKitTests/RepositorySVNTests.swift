import Foundation
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - RepositorySVNTests

/// git-svn 机器输出、依赖检查与取消路径，无需安装 Subversion。
struct RepositorySVNTests {
    /// 核对 `SVNFailure` 到 `CoreFailure` 的结构化归类及 `remotes` / `pendingRemote` 薄桥接往返。
    @Test("SVNFailure 核心错误归类与 remotes / pendingRemote 薄桥接往返")
    func svnBridgeAndFailureMapping() async throws {
        // 验证 `SVNFailure` 全部枚举值到 `CoreFailure` 的结构化归类。
        for reason in SVNFailure.allCases {
            let failure = CoreFailure(error: reason, opening: false, location: nil, writing: true)
            let expectedKind: FailureKind = reason == .unavailable ? .environment : .repository

            #expect(failure.kind == expectedKind)
            #expect(failure.reason == .svn(reason))
        }

        // 验证 `remotes` 与 `pendingRemote` 经 FFI 的薄桥接往返与错误映射。
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()

        let runner = fixture.runner

        _ = try await runner.run(["commit", "--allow-empty", "-m", "root"])

        let head = String(decoding: try await runner.run(["rev-parse", "HEAD"]), as: UTF8.self)
            .trimmingCharacters(in: .newlines)

        _ = try await runner.run(["config", "svn-remote.svn.url", "https://Example.COM/svn/"])
        _ = try await runner.run(["config", "svn-remote.svn.fetch", "trunk:refs/remotes/svn/trunk"])
        _ = try await runner.run(["update-ref", "refs/remotes/svn/trunk", head])

        try FileManager.default.createDirectory(
            at: fixture.directory.appending(path: ".git/svn/refs/remotes/svn/trunk"),
            withIntermediateDirectories: true
        )

        let svn = RepositorySVN(runner: runner)
        let remotes = try await svn.remotes(includingTrackedReferences: true)

        #expect(remotes.count == 1)
        #expect(remotes[0].id == "svn")
        #expect(remotes[0].url == "https://example.com/svn")
        #expect(remotes[0].trackedReferences == ["refs/remotes/svn/trunk"])
        #expect(try await svn.pendingRemote() == nil)

        // 写入损坏的待核对记录，验证 FFI 抛出 `SVNFailure.pending`。
        let badBlob = String(
            decoding: try await runner.run(["hash-object", "-w", "--stdin"], input: Data("{bad".utf8)),
            as: UTF8.self
        )
        .trimmingCharacters(in: .newlines)

        _ = try await runner.run(["update-ref", "refs/spooky/svn-publish", badBlob])

        await #expect(throws: SVNFailure.pending) {
            _ = try await svn.pendingRemote()
        }
    }

    /// 收到一条修订进度后取消，核对进程结束与本次新建的目录被清理。
    @Test("取消 SVN 克隆会结束进度并清理新建目标")
    func cancelClone() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let gate = try ProcessGate(in: fixture.directory)
        let executable = try fakeGit(
            in: fixture,
            body: """
                case "$*" in
                    *"svn --version"*) exit 0 ;;
                esac
                printf 'r12 = 123456789abcdef (refs/remotes/svn/trunk)\\n'
                \(gate.command)
                """
        )
        let target = fixture.directory.appending(path: "cancelled")
        let clone = RepositoryClone(url: "file:///unused", destination: .local(path: target.path), svnLayout: .single)
        let (progress, stream) = AsyncStream<CloneProgress>.makeStream()
        let operation = clone.start(credentialHandler: nil, onProgress: { stream.yield($0) }) {
            fixture.runner(at: $0.path, executable: executable)
        }

        await gate.arrival()
        var iterator = progress.makeAsyncIterator()
        #expect(await iterator.next()?.completed == 12)
        operation.cancel()

        await #expect(throws: CancellationError.self) { try await operation.value }
        #expect(!FileManager.default.fileExists(atPath: target.path))
    }

    /// Git SVN 可以在非空目录中初始化，克隆流程必须在启动 Git 前拒绝该目标。
    @Test("SVN 克隆保留已占用的目标目录")
    func occupiedDestination() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let target = fixture.directory.appending(path: "occupied")
        try FileManager.default.createDirectory(at: target, withIntermediateDirectories: false)
        let file = target.appending(path: "keep.txt")
        try Data("keep\n".utf8).write(to: file)

        let executable = try fakeGit(in: fixture, body: "exit 1")
        let clone = RepositoryClone(url: "file:///unused", destination: .local(path: target.path), svnLayout: .single)
        let operation = clone.start(credentialHandler: nil, onProgress: nil) {
            fixture.runner(at: $0.path, executable: executable)
        }

        await #expect(throws: SVNFailure.destination) { try await operation.value }
        #expect(try Data(contentsOf: file) == Data("keep\n".utf8))
    }

    /// 所选 Git 找不到子命令或它依赖的 Perl 模块时，克隆在连接前停止。
    @Test("缺少 git-svn 或 SVN Perl 绑定时提示安装依赖", arguments: [
        "git: 'svn' is not a git command.",
        "Can't locate SVN/Core.pm in @INC",
    ])
    func unavailable(_ message: String) async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let executable = try fakeGit(in: fixture, body: "printf '%s\\n' \(GitRunner.shellQuoted(message)) >&2; exit 1")
        let target = fixture.directory.appending(path: "unavailable")
        let clone = RepositoryClone(url: "file:///unused", destination: .local(path: target.path), svnLayout: .single)
        let operation = clone.start(credentialHandler: nil, onProgress: nil) {
            fixture.runner(at: $0.path, executable: executable)
        }

        await #expect(throws: SVNFailure.unavailable) { try await operation.value }
        #expect(!FileManager.default.fileExists(atPath: target.path))
    }

    /// 为测试选中的 Git 写一个可执行脚本，保留真实的进程生命周期。
    private func fakeGit(in fixture: TemporaryRepository, body: String) throws -> String {
        let executable = fixture.directory.appending(path: "git-fixture")
        try Data(("#!/bin/sh\n" + body + "\n").utf8).write(to: executable)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        return executable.path
    }
}
