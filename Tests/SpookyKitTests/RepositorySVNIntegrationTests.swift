import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySVNIntegrationTests

/// 用真实 Git、SVN 仓库及第二个客户端核对双向同步。
@Suite(.enabled(if: ProcessInfo.processInfo.environment["SPOOKY_SVN_TESTS"] == "1"))
struct RepositorySVNIntegrationTests {
    /// 三种布局都导入提交；多路径布局保留分支和标签，命令行克隆也能识别。
    @Test("克隆单路径、标准和自定义 SVN 布局并识别命令行克隆")
    func cloneLayouts() async throws {
        let fixture = try SVNFixture()
        defer { fixture.remove() }

        let cases: [(String, String, SVNCloneLayout, [String])] = [
            ("single", "/trunk", .single, []),
            ("standard", "", .standard, ["refs/remotes/svn/dev", "refs/remotes/svn/tags/v1"]),
            (
                "custom", "", .custom(trunk: "product", branches: "lines", tags: "releases"),
                ["refs/remotes/svn/dev", "refs/remotes/svn/tags/v1"]
            ),
        ]

        for (name, path, layout, expected) in cases {
            let git = try await fixture.clone(name, at: path, layout: layout)
            let tracked = try await git.run(["for-each-ref", "--format=%(refname)", "refs/remotes"])
            let payload = try await git.run(["show", "HEAD:tracked.txt"])
            #expect(payload == Data("base\n".utf8))

            let refs = String(decoding: tracked, as: UTF8.self).components(separatedBy: "\n")
            #expect(Set(expected).isSubset(of: refs))
            #expect(refs.filter { !$0.isEmpty }.count == expected.count + 1)
        }

        let command = fixture.runner(".")
        _ = try await command.run(["svn", "clone", "--stdlayout", "--", fixture.url, "command-line"])
        let remotes = try await RepositorySVN(runner: fixture.runner("command-line")).remotes()
        #expect(remotes.count == 1)
        #expect(Set(remotes.flatMap(\.mappings).map(\.path)) == ["trunk", "branches/*", "tags/*"])
    }

    /// 同名的 Git 与 SVN 远端使用不同的协议，各自只更新其跟踪引用。
    @Test("区分同名 Git 与 SVN 远端的获取结果")
    func fetchMixedRemotes() async throws {
        let fixture = try SVNFixture()
        defer { fixture.remove() }

        let git = try await fixture.clone("mixed")
        let svn = RepositorySVN(runner: git)
        let server = fixture.runner(".")
        _ = try await server.run(["clone", "--bare", "--local", "mixed", "git-server"])
        _ = try await server.run(["-C", "git-server", "branch", "git-side"])
        _ = try await git.run(["remote", "add", "svn", "../git-server"])
        try fixture.externalChange(file: "tracked.txt", text: "only SVN")

        _ = try await RepositorySync(runner: git).fetch(remote: "svn")
        #expect(try await git.run(["show", "refs/remotes/svn/git-side:tracked.txt"]) == Data("base\n".utf8))
        #expect(try await git.run(["show", "refs/remotes/svn/trunk:tracked.txt"]) == Data("base\n".utf8))

        try await svn.fetch("svn")
        let remotes = try await svn.remotes(includingTrackedReferences: true)
        let remote = try #require(remotes.first)
        #expect(remote.trackedReferences.contains("refs/remotes/svn/trunk"))
        #expect(!remote.trackedReferences.contains("refs/remotes/svn/git-side"))
        #expect(try await git.run(["show", "refs/remotes/svn/git-side:tracked.txt"]) == Data("base\n".utf8))
        #expect(try await git.run(["show", "refs/remotes/svn/trunk:tracked.txt"]) == Data("only SVN\n".utf8))
    }

    /// 获取只动跟踪引用。更新保留本地提交，冲突时可以中止或暂存解决后继续。
    @Test("获取保留工作区，SVN 变基冲突可中止和继续")
    func updateAndResolve() async throws {
        let fixture = try SVNFixture()
        defer { fixture.remove() }

        let git = try await fixture.clone("update")
        let svn = RepositorySVN(runner: git)
        let local = try await fixture.commit("local", to: "local.txt", in: git)
        let worktree = URL(fileURLWithPath: git.location.path).appending(path: "untracked.txt")
        try Data("untracked\n".utf8).write(to: worktree)
        try fixture.externalChange(file: "tracked.txt", text: "upstream")

        let dirty = try await git.run(["status", "--porcelain=v1", "-z"])
        try await svn.fetch("svn")
        #expect(try await git.run(["rev-parse", "HEAD"]) == local)
        #expect(try await git.run(["status", "--porcelain=v1", "-z"]) == dirty)
        #expect(try await git.run(["show", "refs/remotes/svn/trunk:tracked.txt"]) == Data("upstream\n".utf8))
        await #expect(throws: SVNFailure.dirty) { try await svn.update("svn") }

        try FileManager.default.removeItem(at: worktree)
        try await svn.update("svn")
        #expect(try await git.run(["show", "HEAD:tracked.txt"]) == Data("upstream\n".utf8))
        #expect(try await git.run(["show", "HEAD:local.txt"]) == Data("local\n".utf8))

        let beforeConflict = try await fixture.commit("local conflict", to: "tracked.txt", in: git)
        try fixture.externalChange(file: "tracked.txt", text: "remote conflict")
        let workingCopy = WorkingCopyOperations(runner: git)

        try await svn.update("svn")
        #expect(try await workingCopy.context(head: nil).operation == .rebase)
        #expect(try await git.run(["diff", "--name-only", "--diff-filter=U"]) == Data("tracked.txt\n".utf8))
        try await workingCopy.finish(.rebase, action: "abort")
        #expect(try await git.run(["rev-parse", "HEAD"]) == beforeConflict)

        try await svn.update("svn")
        try Data("resolved\n".utf8).write(to: URL(fileURLWithPath: git.location.path).appending(path: "tracked.txt"))
        _ = try await git.run(["add", "tracked.txt"])
        try await workingCopy.finish(.rebase, action: "continue")
        #expect(try await workingCopy.context(head: nil).operation == nil)
        #expect(try await git.run(["show", "HEAD:tracked.txt"]) == Data("resolved\n".utf8))
    }

    /// 发布前阻止目标变化、脏工作区和合并提交；SVN 接收第一笔再拒绝第二笔时只重试剩余提交。
    @Test("核对 SVN 发布范围与部分成功后的剩余提交")
    func partialPublish() async throws {
        let fixture = try SVNFixture()
        defer { fixture.remove() }

        let git = try await fixture.clone("publish")
        let svn = RepositorySVN(runner: git)
        let before = try fixture.youngestRevision()
        _ = try await fixture.commit("first", to: "first.txt", in: git)
        let single = try await svn.planPublish(to: "svn")
        _ = try await fixture.commit("second", to: "second.txt", in: git)
        let both = try await svn.planPublish(to: "svn")
        #expect(both.url == fixture.url + "/trunk")
        #expect(both.count == 2)

        await #expect(throws: SVNFailure.target) { try await svn.publish(single) { _ in } }
        try await fixture.checkInvalidPublish(in: git, svn: svn)

        _ = try await git.run(["config", "svn-remote.svn.commiturl", fixture.url + "/product"])
        await #expect(throws: SVNFailure.target) { try await svn.publish(both) { _ in } }
        _ = try await git.run(["config", "--unset", "svn-remote.svn.commiturl"])
        #expect(try fixture.youngestRevision() == before)

        let hook = try fixture.rejectCommitsAfterFirst()
        let verified = Mutex<SVNPublishResult?>(nil)
        await #expect(throws: SVNFailure.command) {
            try await svn.publish(both) { report in verified.withLock { $0 = report } }
        }
        #expect(try fixture.youngestRevision() == before + 1)
        #expect(verified.withLock { $0?.revisions } == [before + 1])
        #expect(verified.withLock { $0?.remaining } == 1)
        #expect(try fixture.readSVN("trunk/first.txt") == "first\n")

        try FileManager.default.removeItem(at: hook)
        if try await svn.pendingRemote() != nil {
            try await svn.update("svn")
            #expect(try await svn.verifyPublish(on: "svn").remaining == 1)
        }

        let remaining = try await svn.planPublish(to: "svn")
        #expect(remaining.count == 1)
        try await svn.publish(remaining) { report in verified.withLock { $0 = report } }
        #expect(verified.withLock { $0?.revisions } == [before + 2])
        #expect(verified.withLock { $0?.remaining } == 0)
        #expect(try await svn.pendingRemote() == nil)
        #expect(try fixture.youngestRevision() == before + 2)
        #expect(try fixture.readSVN("trunk/second.txt") == "second\n")
    }
}

// MARK: - SVNFixture

/// 一个临时 SVN 仓库和独立 SVN 工作副本，Git 用隔离配置执行。
private struct SVNFixture {
    /// 验证现场，Git 命令不读取用户设置。
    private let fixture: TemporaryRepository

    /// 外部 Git 程序，覆盖时可验证最低支持版。
    private let git = SVNTestTools.gitExecutable

    /// SVN 工具所在目录。
    private let tools = SVNTestTools.binDirectory

    /// 服务器的本机存储。
    private let server: URL

    /// 用来产生外部修订的第二个工作区。
    private let client: URL

    /// 临时仓库的 SVN URL，保留文件路径中的百分号转义。
    var url: String { server.absoluteString }

    /// 创建两组布局，并从主线复制真实分支与标签。
    init() throws {
        fixture = try TemporaryRepository()
        server = fixture.directory.appending(path: "svn-server", directoryHint: .notDirectory)
        client = fixture.directory.appending(path: "svn-client")

        do {
            _ = try run("svnadmin", ["create", server.path])
            _ = try run("svn", ["checkout", "-q", url, client.path])
            for path in ["trunk", "branches", "tags", "product", "lines", "releases"] {
                try FileManager.default.createDirectory(at: client.appending(path: path), withIntermediateDirectories: false)
            }

            for path in ["trunk", "product"] {
                try Data("base\n".utf8).write(to: client.appending(path: path + "/tracked.txt"))
            }

            _ = try run("svn", ["add", "--force", client.path])
            _ = try run("svn", ["commit", "-qm", "layout", client.path])
            _ = try run("svn", ["copy", "-qm", "standard branch", url + "/trunk", url + "/branches/dev"])
            _ = try run("svn", ["copy", "-qm", "standard tag", url + "/trunk", url + "/tags/v1"])
            _ = try run("svn", ["copy", "-qm", "custom branch", url + "/product", url + "/lines/dev"])
            _ = try run("svn", ["copy", "-qm", "custom tag", url + "/product", url + "/releases/v1"])
        } catch {
            fixture.remove()
            throw error
        }
    }

    /// 回收两边的临时仓库。
    func remove() { fixture.remove() }

    /// 从临时目录指定 Git 执行位置。
    func runner(_ name: String) -> GitRunner {
        fixture.runner(at: fixture.directory.appending(path: name).path, executable: git)
    }

    /// 经 App 的克隆入口克隆并配置临时仓库的提交身份。
    func clone(_ name: String, at path: String = "", layout: SVNCloneLayout = .standard) async throws -> GitRunner {
        let git = runner(name)
        let clone = RepositoryClone(url: url + path, destination: git.location, svnLayout: layout)
        _ = try await clone.start(credentialHandler: nil, onProgress: nil) {
            fixture.runner(at: $0.path, executable: self.git)
        }.value
        _ = try await git.run(["config", "user.name", "SVN Fixture"])
        _ = try await git.run(["config", "user.email", "svn@example.invalid"])
        return git
    }

    /// 用外部工作副本更新 SVN 主线。
    func externalChange(file: String, text: String) throws {
        let file = client.appending(path: "trunk/" + file)
        _ = try run("svn", ["update", "-q", client.path])
        try Data((text + "\n").utf8).write(to: file)
        _ = try run("svn", ["commit", "-qm", text, file.path])
    }

    /// 新建待发布的 Git 提交并返回其完整哈希。
    func commit(_ text: String, to path: String, in git: GitRunner) async throws -> Data {
        let file = URL(fileURLWithPath: git.location.path).appending(path: path)
        try Data((text + "\n").utf8).write(to: file)
        _ = try await git.run(["add", "--", path])
        _ = try await git.run(["commit", "-qm", text])
        return try await git.run(["rev-parse", "HEAD"])
    }

    /// 制造阻塞发布的本地状态，核对后恢复原分支。
    func checkInvalidPublish(in git: GitRunner, svn: RepositorySVN) async throws {
        let worktree = URL(fileURLWithPath: git.location.path).appending(path: "untracked.txt")
        try Data("untracked\n".utf8).write(to: worktree)
        await #expect(throws: SVNFailure.dirty) { try await svn.planPublish(to: "svn") }
        try FileManager.default.removeItem(at: worktree)

        let branch = try await git.run(["branch", "--show-current"])
        let original = String(decoding: branch, as: UTF8.self).trimmingCharacters(in: .newlines)
        _ = try await git.run(["switch", "-c", "merged"])
        _ = try await git.run(["branch", "side", "HEAD^1"])
        _ = try await git.run(["switch", "side"])
        _ = try await commit("side", to: "side.txt", in: git)
        _ = try await git.run(["switch", "merged"])
        _ = try await git.run(["merge", "--no-ff", "--no-edit", "side"])
        await #expect(throws: SVNFailure.history) { try await svn.planPublish(to: "svn") }
        _ = try await git.run(["switch", original])
    }

    /// SVN 服务器提交钩子放行第一笔，之后拒绝新事务。
    func rejectCommitsAfterFirst() throws -> URL {
        let hook = server.appending(path: "hooks/pre-commit")
        let marker = GitRunner.shellQuoted(fixture.directory.appending(path: "accepted-first").path)
        let script = """
            #!/bin/sh
            set -e
            test ! -e \(marker)
            : > \(marker)
            """
        try Data((script + "\n").utf8).write(to: hook)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: hook.path)
        return hook
    }

    /// 直接从 SVN 确认最新修订，独立于 Git 的跟踪引用。
    func youngestRevision() throws -> Int {
        let revision = try run("svnlook", ["youngest", server.path]).trimmingCharacters(in: .newlines)
        return try #require(Int(revision))
    }

    /// 直接从 SVN 核对服务器收到的内容。
    func readSVN(_ path: String) throws -> String {
        try run("svnlook", ["cat", server.path, path])
    }

    /// 调用测试专用的 SVN 客户端或管理工具，不使用个人 SVN 设置。
    private func run(_ command: String, _ arguments: [String]) throws -> String {
        let process = Process()
        let output = Pipe()
        process.executableURL = URL(fileURLWithPath: tools + "/" + command)
        process.arguments = command == "svn" ? ["--config-dir", fixture.directory.path + "/svn-config"] + arguments : arguments
        process.standardOutput = output
        try process.run()

        let result = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        try #require(process.terminationStatus == 0)
        return String(decoding: result, as: UTF8.self)
    }
}

// MARK: - SVNTestTools

/// SVN 集成与认证测试共用的本机工具路径解析：优先读取环境变量覆盖，否则按 Homebrew 默认目录依次回退。
enum SVNTestTools {
    /// Homebrew 在 Apple Silicon 与 Intel macOS 上的默认可执行文件目录。
    private static let defaultDirectories = ["/opt/homebrew/bin", "/usr/local/bin"]

    /// 解析 SVN 工具目录：未设置 `SPOOKY_SVN_BIN` 时，优先 `/opt/homebrew/bin`（若含 `svnadmin`），否则回退 `/usr/local/bin`。
    static var binDirectory: String {
        if let override = ProcessInfo.processInfo.environment["SPOOKY_SVN_BIN"] {
            return override
        }

        return defaultDirectories.first {
            FileManager.default.isExecutableFile(atPath: $0 + "/svnadmin")
        } ?? "/usr/local/bin"
    }

    /// 解析 Git 可执行文件路径：未设置 `SPOOKY_SVN_GIT` 时，优先 `/opt/homebrew/bin/git`（若存在），否则回退 `/usr/local/bin/git`。
    static var gitExecutable: String {
        if let override = ProcessInfo.processInfo.environment["SPOOKY_SVN_GIT"] {
            return override
        }

        let directory = defaultDirectories.first {
            FileManager.default.isExecutableFile(atPath: $0 + "/git")
        } ?? "/usr/local/bin"

        return directory + "/git"
    }
}
