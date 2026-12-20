import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryLFSTests

/// 验证 `RepositoryLFS` 经 `SpookyServices` 的 FFI 薄桥接往返、`LFSError` / `CoreFailure` 映射，
/// 以及跨 Swift 服务联调（`DiffImageSource` 与 `RepositoryClone`）。
struct RepositoryLFSTests {
    /// 核对 `LFSError` 变体的 `CoreFailure` 分类，以及找不到 `git-lfs` 时能力缺失桥接行为。
    @Test("LFSError 到 CoreFailure 映射与能力缺失桥接")
    func errorAndCoreFailureMapping() async throws {
        // 1. 验证 `CoreFailure` 对 `LFSError` 各变体的归类（本机与远端）。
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

        // 2. 验证找不到 `git-lfs` 时 `status`、`track` 与 `isSupported` 桥接行为。
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        try await temporary.initialize()
        let root = temporary.directory.path
        let lfs = RepositoryLFS(runner: lfsRunner(at: root, searchPath: "/usr/bin:/bin"))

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

    /// 覆盖 `install`、`undoInstall`、`update`、`track`、`untrack`、`push`、`fetch`、`pull` 的薄桥接往返，
    /// 以及与 `RepositoryClone` 联调的带 LFS 克隆。
    @Test("LFS 启用、撤销、跟踪、传输桥接往返与带 LFS 的克隆", .enabled(if: LFSProgram.directory != nil, "需要 git-lfs"))
    func installTrackTransferAndCloneBridge() async throws {
        let root = try transferDirectory()
        defer { try? FileManager.default.removeItem(atPath: root) }

        let remote = root + "/远 端.git"
        let content = try await makeSource(in: root, remote: remote)

        let workPath = root + "/工作 区"
        let workLFS = RepositoryLFS(runner: lfsRunner(at: workPath))
        #expect(try await workLFS.isInstalledLocally())
        #expect(try await workLFS.status().isEnabled)

        // 验证 `undoInstall`、`update` 与 `track(files:)` / `untrack` 桥接。
        try await workLFS.undoInstall()
        #expect(try await !workLFS.isInstalledLocally())

        await #expect(throws: RepositoryUndoError.repositoryChanged) {
            try await workLFS.undoInstall()
        }

        try await workLFS.install()
        try await workLFS.update()
        try await workLFS.track(files: ["图 [1].bin"])
        try await workLFS.untrack(["*.bin"])

        // 恢复跟踪规则、推送引用并验证 `push` / `fetch` / `pull` 与进度回调桥接。
        try await workLFS.track(["*.bin"])
        _ = try await lfsRunner(at: workPath).run(["push", "--no-verify", "-q", "origin", "main"])

        let pushed = OutputLog()
        try await workLFS.push(to: "origin", onOutput: pushed.append)
        #expect(pushed.text.contains("Uploading LFS objects"))

        let clonePath = root + "/克 隆"
        _ = try await lfsRunner(at: root).run(["clone", "-q", "--", remote, clonePath])

        let cloneLFS = RepositoryLFS(runner: lfsRunner(at: clonePath))
        try await cloneLFS.install()

        let fetched = OutputLog()
        try await cloneLFS.fetch(from: "origin", onOutput: fetched.append)
        #expect(fetched.text.contains("Downloading LFS objects"))

        try await cloneLFS.pull(from: "origin")
        #expect(try Data(contentsOf: URL(fileURLWithPath: clonePath + "/大 文件.bin")) == content)

        // 联调 `RepositoryClone` 执行带 LFS 的克隆。
        try await Self.cloneWithLFS(in: root, remote: remote, content: content)
    }

    /// 真实 Git LFS 过滤器跟踪 WebP 后，工作区修改、已暂存改动与提交历史 Diff 均只含指针文本，
    /// 经 `DiffImageSource` 都能读出两侧真实图片字节。
    @Test("真实 Git LFS 跟踪的 WebP 图片 Diff 读取", .enabled(if: LFSProgram.directory != nil, "需要 git-lfs"))
    func trackedWebPDiffContents() async throws {
        let root = try transferDirectory()
        defer { try? FileManager.default.removeItem(atPath: root) }

        let repoPath = root + "/图片 仓"
        let setup = lfsRunner(at: root)
        _ = try await setup.run(["-c", "init.templateDir=", "init", "-q", "-b", "main", "--", repoPath])

        let runner = lfsRunner(at: repoPath)
        _ = try await runner.run(["config", "--local", "user.name", "Spooky Test"])
        _ = try await runner.run(["config", "--local", "user.email", "spooky@example.invalid"])

        let lfs = RepositoryLFS(runner: runner)
        try await lfs.install()
        try await lfs.track(["*.webp"])

        let first = Data("RIFF\u{10}\u{00}\u{00}\u{00}WEBPVP8L-first-image".utf8)
        let second = Data("RIFF\u{14}\u{00}\u{00}\u{00}WEBPVP8L-second-image!".utf8)
        let imageURL = URL(fileURLWithPath: repoPath + "/shot.webp")
        try first.write(to: imageURL)

        let service = WorkingCopyOperations(runner: runner)
        try await service.stageAll(staged: true)
        try await service.commit(subject: "添加 webp", body: "")

        // 工作区替换图片：git diff 经 clean 过滤器产生指针文本 Diff，旧侧取自 LFS 对象库，新侧取自工作区。
        try second.write(to: imageURL)
        let entry = try #require(try await runner.status().entries.first { $0.path == "shot.webp" })
        let unstagedFile = try #require(try await service.diff(for: entry, side: .unstaged).diff?.files.first)
        #expect(!unstagedFile.isBinary)
        #expect(unstagedFile.isLFSPointerDiff)

        let source = DiffImageSource(runner: runner)
        let unstagedContents = try await source.contents(of: unstagedFile, path: entry.path, newFromWorkingTree: true)
        #expect(unstagedContents.old == .data(first))
        #expect(unstagedContents.new == .data(second))

        // 暂存后提交：暂存侧与提交历史均从 LFS 对象库还原两侧真实字节。
        try await service.stageAll(staged: true)
        let stagedEntry = try #require(try await runner.status().entries.first { $0.path == "shot.webp" })
        let stagedFile = try #require(try await service.diff(for: stagedEntry, side: .staged).diff?.files.first)
        #expect(stagedFile.isLFSPointerDiff)

        let stagedContents = try await source.contents(of: stagedFile, path: stagedEntry.path, newFromWorkingTree: false)
        #expect(stagedContents.old == .data(first))
        #expect(stagedContents.new == .data(second))

        try await service.commit(subject: "更新 webp", body: "")
        let head = String(decoding: try await runner.run(["rev-parse", "HEAD"]), as: UTF8.self)
            .trimmingCharacters(in: .newlines)
        let historyDiff = try await RepositoryHistory(runner: runner)
            .diff(in: head, file: RepositoryFileViews.change(of: "shot.webp"))
        let commitFile = try #require(historyDiff.diff?.files.first)
        #expect(commitFile.isLFSPointerDiff)

        let commitContents = try await source.contents(of: commitFile, path: "shot.webp", newFromWorkingTree: false)
        #expect(commitContents.old == .data(first))
        #expect(commitContents.new == .data(second))
    }
}

// MARK: - Steps

extension RepositoryLFSTests {
    /// 全局配置只登记 LFS 过滤器时选了 LFS 的克隆，检出的是文件内容。
    private static func cloneWithLFS(in root: String, remote: String, content: Data) async throws {
        let global = root + "/全局.gitconfig"
        let configure = lfsRunner(at: root)

        let filters = [
            ("filter.lfs.clean", "git-lfs clean -- %f"),
            ("filter.lfs.smudge", "git-lfs smudge -- %f"),
            ("filter.lfs.process", "git-lfs filter-process"),
            ("filter.lfs.required", "true"),
        ]

        for (key, value) in filters {
            _ = try await configure.run(["config", "--file", global, key, value])
        }

        let path = root + "/带 LFS 克 隆"

        let clone = RepositoryClone(
            url: remote,
            destination: .local(path: path),
            options: CloneOptions(lfs: true)
        )

        _ = try await clone.start(credentialHandler: nil, onProgress: nil) {
            lfsRunner(at: $0.path, globalConfig: global)
        }.value

        #expect(try Data(contentsOf: URL(fileURLWithPath: path + "/大 文件.bin")) == content)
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
///
/// - Parameters:
///   - path: 执行命令的目录。
///   - searchPath: 交给 Git 的 PATH；默认是 git-lfs 所在的目录加上系统目录。
///   - globalConfig: 当作全局配置的文件。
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
///
/// - Returns: 交给 LFS 的文件内容。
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

    // 不可压缩的内容，确认存进 LFS 的是对象而不是原文。
    let content = Data((0 ..< 65_536).map { _ in UInt8.random(in: 0 ... 255) })
    try content.write(to: URL(fileURLWithPath: path + "/大 文件.bin"))

    _ = try await work.run(["add", "--", ".gitattributes", "大 文件.bin"])
    _ = try await work.run(["commit", "-q", "-m", "添加大文件"])

    return content
}

/// 传输测试独占的临时目录，路径含空格、中文与引号。
///
/// 不用 ``TemporaryRepository`` 的目录：仓库路径含 `*`、`?` 或 `\[` 时，Git LFS 扫描引用会报 “syntax error in pattern”。
private func transferDirectory() throws -> String {
    let directory = FileManager.default.temporaryDirectory.appending(path: "Spooky-LFS-\(UUID().uuidString)-仓 库'\"")
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    return directory.path
}
