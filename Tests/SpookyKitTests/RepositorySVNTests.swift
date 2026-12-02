import Foundation
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - RepositorySVNTests

/// git-svn 机器输出、依赖检查与取消路径，无需安装 Subversion。
struct RepositorySVNTests {
    /// 保留含空格的配置路径与带点号的远端名，输出损坏时拒绝生成发布确认。
    @Test("读取 SVN 映射与实际发布范围，拒绝不完整的 Git 输出")
    func parse() throws {
        let config = Data("svn-remote.site.dev.fetch\napp trunk:refs/remotes/svn/trunk\0".utf8)
        let entry = try #require(RepositorySVN.configEntries(config).first)

        #expect(entry.name == "site.dev")
        #expect(entry.value == "app trunk:refs/remotes/svn/trunk")
        #expect(throws: SVNFailure.target) {
            try RepositorySVN.configEntries(Data("svn-remote.site.dev.fetch\0".utf8))
        }

        let hash = String(repeating: "a", count: 40)
        let output = "Committing to svn://example.invalid/svn/trunk ...\ndiff-tree \(hash)~1 \(hash)\n"
        let plan = try RepositorySVN.parsePublishPreview(Data(output.utf8))
        #expect(plan.url == "svn://example.invalid/svn/trunk")
        #expect(plan.commits == [hash])
        #expect(throws: SVNFailure.target) {
            try RepositorySVN.parsePublishPreview(Data((output + "diff-tree bad record\n").utf8))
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
