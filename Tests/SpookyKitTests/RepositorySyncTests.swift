import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySyncTests

/// 验证同步服务的 FFI 薄桥接往返、异步步骤流顺序与 `RepositorySyncError` / `CoreFailure` 结构化归类。
struct RepositorySyncTests {
    /// 覆盖跨 FFI 的 `fetch`（含 `onRemote` 与 `onOutput` 同流顺序）、`autoFetchTargets`、`push`（含 `PushLog`）
    /// 与 `sync`（含异步 `onStep` 同流顺序）。
    @Test("同步服务跨 FFI 往返、PushLog 写入与事件流顺序")
    func syncBridgeRoundTrip() async throws {
        let fixture = try await SyncBridgeFixture.make()
        defer { fixture.repository.remove() }

        let runner = fixture.runner
        let sync = fixture.sync

        try await fixture.pushFromOther("remote-fetch")

        let fetchEvents = Mutex<[String]>([])
        let updates = try await sync.fetch(
            onRemote: { name in
                fetchEvents.withLock { $0.append("remote:" + name) }
            },
            onOutput: { _ in
                fetchEvents.withLock { $0.append("output") }
            }
        )

        #expect(updates.contains { $0.reference == "refs/remotes/origin/main" })

        let recordedFetch = fetchEvents.withLock { $0 }

        #expect(recordedFetch.first == "remote:origin" && recordedFetch.dropFirst().contains("output"))
        #expect(try await sync.autoFetchTargets(among: ["origin"], requiresHost: false) == ["origin"])

        try await sync.pull(rebase: false)
        _ = try await runner.run(["commit", "--allow-empty", "-m", "local-push"])

        let pushLog = PushLog()
        let loggedSync = RepositorySync(runner: runner.recording(pushes: pushLog))

        _ = try await loggedSync.push(branch: "main", remote: "origin", destination: "main", setUpstream: false)
        #expect(pushLog.result(of: "refs/heads/main", on: "origin") == .updated)

        try await fixture.pushFromOther("remote-sync")
        _ = try await runner.run(["commit", "--allow-empty", "-m", "local-sync"])

        let syncEvents = Mutex<[String]>([])
        var options = SyncOptions()
        options.rebase = true

        try await sync.sync(
            remote: "origin",
            branch: "refs/heads/main",
            options: options,
            onStep: { step in
                await Task.yield()
                syncEvents.withLock { $0.append("step:\(step)") }
            },
            onOutput: { _ in
                syncEvents.withLock { $0.append("output") }
            }
        )

        let events = syncEvents.withLock { $0 }
        let fetchPos = try #require(events.firstIndex(of: "step:fetch"))
        let pullPos = try #require(events.firstIndex(of: "step:pull"))
        let pushPos = try #require(events.firstIndex(of: "step:push"))

        #expect(fetchPos == 0 && fetchPos < pullPos && pullPos < pushPos)
    }

    /// 核对 `RepositorySyncError` 全变体到 `CoreFailure` 的结构化归类、跨 FFI 错误抛回及 `MalformedOutput` 映射。
    @Test("RepositorySyncError 与 MalformedOutput 的 FFI 映射及 CoreFailure 归类")
    func errorAndCoreFailureMapping() async throws {
        let cases: [(RepositorySyncError, FailureReason)] = [
            (.dirtyWorkingCopy(rebase: false), .git(.dirtyWorkingCopy(.merge))),
            (.dirtyWorkingCopy(rebase: true), .git(.dirtyWorkingCopy(.rebase))),
            (.requiresBranch, .requiresBranch),
            (.missingRemote, .git(.remoteNotFound)),
            (.missingUpstream, .git(.noUpstream)),
        ]

        for (error, reason) in cases {
            let failure = CoreFailure(error: error, opening: false, location: nil, writing: true)

            #expect(failure.kind == .repository)
            #expect(failure.reason == reason)
        }

        #expect(throws: RepositoryReadError.malformedOutput("fetch --porcelain")) {
            try RemoteReferenceUpdate.parseFetch(Data("bad line\n".utf8))
        }

        #expect(throws: RepositoryReadError.malformedOutput("push --porcelain")) {
            try RemoteReferenceUpdate.parsePush(Data("?\trefs/heads/main:refs/heads/main\t[x]\n".utf8))
        }

        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()
        _ = try await repository.runner.run(["commit", "--allow-empty", "-m", "root"])

        await #expect(throws: RepositorySyncError.missingRemote) {
            _ = try await RepositorySync(runner: repository.runner).fetch(remote: "missing")
        }
    }
}

// MARK: - SyncBridgeFixture

/// 包含本地工作区、裸远端与协作克隆的同步桥接测试夹具。
private struct SyncBridgeFixture {
    /// 本地临时仓库。
    let repository: TemporaryRepository

    /// 裸远端仓库路径。
    let bare: String

    /// 本地执行器。
    var runner: GitRunner { repository.runner }

    /// 同步服务实例。
    var sync: RepositorySync { RepositorySync(runner: runner) }

    /// 初始化本地工作区、裸远端 `origin` 并首次发布 `main`。
    static func make() async throws -> Self {
        let repository = try TemporaryRepository()

        try await repository.initialize()

        let runner = repository.runner
        let bare = repository.directory.appending(path: "remote.git").path

        try FileManager.default.createDirectory(
            at: repository.directory.appending(path: ".git/info"),
            withIntermediateDirectories: true
        )

        try Data("remote.git/\nother/\n".utf8).write(
            to: repository.directory.appending(path: ".git/info/exclude")
        )

        _ = try await runner.run(["init", "-q", "--bare", bare])
        _ = try await runner.run(["remote", "add", "origin", bare])
        _ = try await runner.run(["commit", "--allow-empty", "-m", "root"])
        _ = try await RepositorySync(runner: runner)
            .push(branch: "main", remote: "origin", destination: "main", setUpstream: true)

        return Self(repository: repository, bare: bare)
    }

    /// 模拟协作者在裸远端 `main` 上推送一次空提交。
    func pushFromOther(_ message: String) async throws {
        let path = repository.directory.appending(path: "other").path
        let clone = repository.runner(at: path)

        if !FileManager.default.fileExists(atPath: path) {
            _ = try await runner.run(["clone", "-q", "-b", "main", bare, path])
            _ = try await clone.run(["config", "--local", "user.name", "Other"])
            _ = try await clone.run(["config", "--local", "user.email", "other@example.invalid"])
            _ = try await clone.run(["config", "--local", "commit.gpgSign", "false"])
        }

        _ = try await clone.run(["fetch", "-q", "origin"])
        _ = try await clone.run(["reset", "-q", "--hard", "origin/main"])
        _ = try await clone.run(["commit", "--allow-empty", "-m", message])
        _ = try await clone.run(["push", "-q", "origin", "HEAD:main"])
    }
}
