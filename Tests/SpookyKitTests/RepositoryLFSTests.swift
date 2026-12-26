import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryLFSTests

/// 验证 `RepositoryLFS` 经 `SpookyServices` 的 FFI 薄桥接往返与 `LFSError` / `CoreFailure` 映射。
struct RepositoryLFSTests {
    /// 核对 `LFSError` 变体的 `CoreFailure` 分类，以及找不到 `git-lfs` 时能力缺失桥接行为。
    @Test("LFSError 到 CoreFailure 映射与能力缺失桥接")
    func errorAndCoreFailureMapping() async throws {
        let sampleResult = GitCommandResult(
            arguments: ["lfs", "version"],
            standardOutput: Data(),
            standardError: Data("git: 'lfs' is not a git command".utf8),
            terminationStatus: .exited(1),
            isCancelled: false
        )

        let localUnavailable = CoreFailure(
            error: LFSError.unavailable(sampleResult),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(localUnavailable.kind == .environment)
        #expect(localUnavailable.reason == .git(.lfsUnavailable(remote: false)))

        let remoteUnavailable = CoreFailure(
            error: LFSError.unavailable(sampleResult),
            opening: false,
            location: .remote(host: "prod", path: "/srv/repo"),
            writing: true
        )

        #expect(remoteUnavailable.kind == .environment)
        #expect(remoteUnavailable.reason == .git(.lfsUnavailable(remote: true)))

        let patternsFailure = CoreFailure(
            error: LFSError.patternsRemain(["*.psd", "*.bin"]),
            opening: false,
            location: nil,
            writing: true
        )

        #expect(patternsFailure.kind == .repository)
        #expect(patternsFailure.reason == .machine(.lfsPatternsRemain))
        #expect(patternsFailure.diagnostic == "*.psd\n*.bin")

        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        try await temporary.initialize()

        let lfs = RepositoryLFS(runner: lfsRunner(at: temporary.directory.path, searchPath: "/usr/bin:/bin"))
        let status = try await lfs.status()

        #expect(status.version == nil && !status.isSupported && !status.isEnabled)

        let error = await #expect(throws: LFSError.self) {
            try await lfs.track(["*.psd"])
        }

        guard case .unavailable(let result) = error else {
            Issue.record("找不到 Git LFS 时应报出能力缺失")
            return
        }

        #expect(result.arguments == ["lfs", "version"] && result.exitCode == 1)
        #expect(RepositoryLFS.isSupported("git-lfs/2.9.0"))
        #expect(!RepositoryLFS.isSupported("git-lfs/2.8.9"))
    }

    /// 覆盖 `install`、`undoInstall`、`track`、`untrack`、`status` 与 `push` 的薄桥接往返。
    @Test("LFS 启用、撤销、跟踪与推送桥接往返", .enabled(if: LFSProgram.directory != nil, "需要 git-lfs"))
    func installTrackAndPushBridge() async throws {
        let root = try transferDirectory()
        defer { try? FileManager.default.removeItem(atPath: root) }

        let remote = root + "/远 端.git"
        _ = try await makeSource(in: root, remote: remote)

        let workPath = root + "/工作 区"
        let workLFS = RepositoryLFS(runner: lfsRunner(at: workPath))

        #expect(try await workLFS.isInstalledLocally())
        #expect(try await workLFS.status().isEnabled)

        try await workLFS.undoInstall()
        #expect(try await !workLFS.isInstalledLocally())

        await #expect(throws: RepositoryUndoError.repositoryChanged) {
            try await workLFS.undoInstall()
        }

        try await workLFS.install()
        try await workLFS.track(files: ["图 [1].bin"])
        try await workLFS.untrack(["*.bin"])
        try await workLFS.track(["*.bin"])

        _ = try await lfsRunner(at: workPath).run(["push", "--no-verify", "-q", "origin", "main"])

        let pushed = OutputLog()

        try await workLFS.push(to: "origin", onOutput: pushed.append)
        #expect(pushed.text.contains("Uploading LFS objects"))
    }
}

// MARK: - LFSProgram

/// 测试机器上的 git-lfs。
private enum LFSProgram {
    /// git-lfs 所在的目录：先找测试进程的 PATH，再找 Homebrew 的两处默认位置；都没有时为 nil。
    static let directory: String? = {
        let inherited = ProcessInfo.processInfo.environment["PATH"]?.split(separator: ":").map(String.init) ?? []

        return (inherited + ["/opt/homebrew/bin", "/usr/local/bin"]).first {
            FileManager.default.isExecutableFile(atPath: $0 + "/git-lfs")
        }
    }()
}

// MARK: - OutputLog

/// 收集命令的输出：Git LFS 的传输进度按情形写进标准输出或标准错误。
final class OutputLog: Sendable {
    /// 收到的数据。
    private let data = Mutex(Data())

    /// 收到的全部文本。
    var text: String {
        data.withLock { String(decoding: $0, as: UTF8.self) }
    }

    /// 记下一块输出。
    func append(_ event: GitOutputEvent) {
        switch event {
        case .standardOutput(let chunk), .standardError(let chunk):
            data.withLock { $0.append(chunk) }
        }
    }
}

// MARK: - Helpers

/// 忽略用户与系统配置的执行器，只在给定的 PATH 里找程序。
private func lfsRunner(
    at path: String,
    searchPath: String = (LFSProgram.directory ?? "/usr/bin") + ":/usr/bin:/bin",
    globalConfig: String = "/dev/null"
) -> GitRunner {
    GitRunner(
        location: .local(path: path),
        settings: LocalExecutionSettings(customVariables: ["PATH": searchPath]),
        environment: .inherit.updating([
            "GIT_CONFIG_GLOBAL": globalConfig,
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_PARAMETERS": nil,
            "GIT_CONFIG_COUNT": nil,
            "GIT_ATTR_NOSYSTEM": "1",
        ])
    )
}

/// 建出裸仓库作远端，并在 `工作 区` 里提交一个交给 LFS 的文件；工作区的 origin 指向远端，还没有推送。
private func makeSource(in root: String, remote: String) async throws -> Data {
    let path = root + "/工作 区"
    let setup = lfsRunner(at: root)

    _ = try await setup.run(["-c", "init.templateDir=", "init", "-q", "--bare", "-b", "main", "--", remote])
    _ = try await setup.run(["-c", "init.templateDir=", "init", "-q", "-b", "main", "--", path])

    let work = lfsRunner(at: path)

    _ = try await work.run(["config", "--local", "user.name", "Spooky Test"])
    _ = try await work.run(["config", "--local", "user.email", "spooky@example.invalid"])
    _ = try await work.run(["remote", "add", "origin", remote])

    let lfs = RepositoryLFS(runner: work)

    try await lfs.install()
    try await lfs.track(["*.bin"])

    let content = Data((0 ..< 65_536).map { _ in UInt8.random(in: 0 ... 255) })

    try content.write(to: URL(fileURLWithPath: path + "/大 文件.bin"))
    _ = try await work.run(["add", "--", ".gitattributes", "大 文件.bin"])
    _ = try await work.run(["commit", "-q", "-m", "添加大文件"])

    return content
}

/// 传输测试独占的临时目录，路径含空格、中文与引号。
private func transferDirectory() throws -> String {
    let directory = FileManager.default.temporaryDirectory.appending(path: "Spooky-LFS-\(UUID().uuidString)-仓 库'\"")
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    return directory.path
}
