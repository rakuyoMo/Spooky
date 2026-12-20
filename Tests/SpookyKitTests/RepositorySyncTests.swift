import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySyncTests

/// 验证同步服务的 FFI 薄桥接往返、异步步骤流顺序与 `RepositorySyncError` / `CoreFailure` 结构化归类。
struct RepositorySyncTests {
    /// 覆盖跨 FFI 的 `fetch`（含 `onRemote` 与 `onOutput` 同流先后顺序）、`autoFetchTargets`、`pull`、
    /// `merge`（`.merged` 与 `.conflicts`）、`previewMerge`、`push`（含 `PushLog`）、`forcePushPreview`、
    /// `push(revision:remote:to:)`、`pushBranchesAndTags`、`rebase`、`updateBranch` 与 `sync`（含异步 `onStep` 同流顺序）。
    @Test("同步服务跨 FFI 往返、PushLog 写入与事件流顺序")
    func syncBridgeRoundTrip() async throws {
        let fixture = try await SyncBridgeFixture.make()
        defer { fixture.repository.remove() }

        try await verifyFetchAndAutoTargets(in: fixture)
        try await verifyPullMergePreviewAndRebase(in: fixture)
        try await verifyPushAndSyncOrdering(in: fixture)
    }

    /// 核对 `RepositorySyncError` 全部 4 个 case 到 `CoreFailure` 的结构化归类、跨 FFI 错误抛回及 `MalformedOutput` 映射。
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

        // 验证 FFI `MalformedOutput` 映射。
        #expect(throws: RepositoryReadError.malformedOutput("fetch --porcelain")) {
            try RemoteReferenceUpdate.parseFetch(Data("bad line\n".utf8))
        }

        #expect(throws: RepositoryReadError.malformedOutput("push --porcelain")) {
            try RemoteReferenceUpdate.parsePush(Data("?\trefs/heads/main:refs/heads/main\t[x]\n".utf8))
        }

        // 验证真实仓库经 FFI 抛回 `RepositorySyncError`。
        let repository = try TemporaryRepository()
        defer { repository.remove() }

        try await repository.initialize()
        _ = try await repository.runner.run(["commit", "--allow-empty", "-m", "root"])

        let sync = RepositorySync(runner: repository.runner)

        await #expect(throws: RepositorySyncError.missingRemote) {
            _ = try await sync.fetch(remote: "missing")
        }

        try Data("dirty\n".utf8).write(to: repository.directory.appending(path: "dirty.txt"))

        await #expect(throws: RepositorySyncError.dirtyWorkingCopy(rebase: true)) {
            try await sync.rebase(onto: "HEAD")
        }
    }
}

// MARK: - Steps

extension RepositorySyncTests {
    /// 核对 `fetch` 的 `onRemote` 与 `onOutput` 同流严格先后顺序及 `autoFetchTargets` 过滤。
    private func verifyFetchAndAutoTargets(in fixture: SyncBridgeFixture) async throws {
        let runner = fixture.runner
        let sync = fixture.sync

        try await fixture.pushFromOther("remote-fetch")

        _ = try await runner.run(["remote", "add", "second", fixture.bare])
        _ = try await runner.run(["remote", "add", "skip", fixture.bare])
        _ = try await runner.run(["config", "--local", "remote.skip.skipFetchAll", "true"])

        let streamEvents = Mutex<[String]>([])

        let updates = try await sync.fetch(
            onRemote: { name in
                streamEvents.withLock { $0.append("remote:" + name) }
            },
            onOutput: { _ in
                streamEvents.withLock { $0.append("output") }
            }
        )

        #expect(updates.contains { $0.reference == "refs/remotes/origin/main" })
        #expect(updates.contains { $0.reference == "refs/remotes/second/main" })

        let recorded = streamEvents.withLock { $0 }
        let originIndex = try #require(recorded.firstIndex(of: "remote:origin"))
        let secondIndex = try #require(recorded.firstIndex(of: "remote:second"))

        #expect(originIndex == 0)
        #expect(originIndex < secondIndex)
        #expect(recorded[(originIndex + 1) ..< secondIndex].contains("output"))
        #expect(recorded[(secondIndex + 1)...].contains("output"))

        _ = try await runner.run(["remote", "add", "hosted", "https://github.com/example/repo.git"])

        let candidates = ["origin", "skip", "second", "hosted"]

        #expect(try await sync.autoFetchTargets(among: candidates, requiresHost: false) == ["origin", "second", "hosted"])
        #expect(try await sync.autoFetchTargets(among: candidates, requiresHost: true) == ["hosted"])

        for extra in ["second", "skip", "hosted"] {
            _ = try await runner.run(["remote", "remove", extra])
        }
    }

    /// 核对 `pull`、`previewMerge`、`merge`（`.merged` 与 `.conflicts`）、`rebase` 与 `updateBranch` 的 FFI 往返。
    private func verifyPullMergePreviewAndRebase(in fixture: SyncBridgeFixture) async throws {
        let runner = fixture.runner
        let sync = fixture.sync

        try await fixture.pushFromOther("remote-pull")
        try await sync.pull(rebase: false)
        #expect(try await runner.status().branch.behind == 0)

        // 验证 `.clean`、`.merged` 与 `.unchanged`。
        _ = try await runner.run(["switch", "-q", "-c", "clean-topic"])
        try Data("topic\n".utf8).write(to: fixture.repository.directory.appending(path: "topic.txt"))
        _ = try await runner.run(["add", "topic.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "topic"])
        _ = try await runner.run(["switch", "-q", "main"])

        #expect(try await sync.previewMerge("refs/heads/clean-topic") == .clean)
        #expect(try await sync.merge("refs/heads/clean-topic") == .merged)
        #expect(try await sync.previewMerge("refs/heads/clean-topic") == .unchanged)

        // 验证 `.conflicts` 与冲突中止。
        try Data("base\n".utf8).write(to: fixture.repository.directory.appending(path: "conflict.txt"))
        _ = try await runner.run(["add", "conflict.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "conflict-base"])

        _ = try await runner.run(["switch", "-q", "-c", "conflict-topic"])
        try Data("side\n".utf8).write(to: fixture.repository.directory.appending(path: "conflict.txt"))
        _ = try await runner.run(["commit", "-q", "-am", "side"])

        _ = try await runner.run(["switch", "-q", "main"])
        try Data("main\n".utf8).write(to: fixture.repository.directory.appending(path: "conflict.txt"))
        _ = try await runner.run(["commit", "-q", "-am", "main"])

        #expect(try await sync.previewMerge("refs/heads/conflict-topic") == .conflicts(["conflict.txt"]))
        #expect(try await sync.merge("refs/heads/conflict-topic") == .conflicts)
        _ = try await runner.run(["merge", "--abort"])

        // 验证 `rebase` 与 `updateBranch`。
        _ = try await runner.run(["switch", "-q", "clean-topic"])
        try await sync.rebase(onto: "refs/heads/main")

        _ = try await runner.run(["switch", "-q", "main"])
        _ = try await runner.run(["commit", "--allow-empty", "-m", "main-for-update"])
        try await sync.updateBranch("refs/heads/clean-topic", from: "refs/heads/main", rebase: false)
        _ = try await runner.run(["switch", "-q", "main"])
    }

    /// 核对 `forcePushPreview`、`push`（含 `PushLog`）、`push(revision:remote:to:)`、`pushBranchesAndTags` 与 `sync` 异步步骤流顺序。
    private func verifyPushAndSyncOrdering(in fixture: SyncBridgeFixture) async throws {
        let runner = fixture.runner
        let sync = fixture.sync

        let preview = try await sync.forcePushPreview(
            branch: "refs/heads/main",
            destination: "refs/remotes/origin/main"
        )

        #expect(preview.status == .fastForward)
        #expect(preview.introduced >= 1)

        // `push` 写入 `PushLog` 并可回读。
        let pushLog = PushLog()
        let loggedSync = RepositorySync(runner: runner.recording(pushes: pushLog))

        _ = try await loggedSync.push(
            branch: "main",
            remote: "origin",
            destination: "main",
            setUpstream: false
        )

        #expect(pushLog.result(of: "refs/heads/main", on: "origin") == .updated)

        // `push(revision:remote:to:)` 支持完整引用 `refs/for/`。
        let forUpdates = try await sync.push(revision: "main", remote: "origin", to: "refs/for/review")

        #expect(forUpdates.contains { $0.reference == "refs/for/review" })

        // `pushBranchesAndTags` 推送到新远端。
        let publishBare = fixture.repository.directory.appending(path: "publish.git").path

        _ = try await runner.run(["init", "-q", "--bare", publishBare])
        _ = try await runner.run(["remote", "add", "publish", publishBare])

        let published = try await sync.pushBranchesAndTags(to: "publish")

        #expect(published.contains { $0.reference == "refs/heads/main" })
        _ = try await runner.run(["remote", "remove", "publish"])

        // `sync` 异步 `onStep` 与 `onOutput` 同流严格先后顺序。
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

        #expect(fetchPos == 0)
        #expect(fetchPos < pullPos && pullPos < pushPos)
        #expect(events[(fetchPos + 1) ..< pullPos].contains("output"))
        #expect(events[(pullPos + 1) ..< pushPos].contains("output"))
        #expect(events[(pushPos + 1)...].contains("output"))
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
    var runner: GitRunner {
        repository.runner
    }

    /// 同步服务实例。
    var sync: RepositorySync {
        RepositorySync(runner: runner)
    }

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

        try Data("remote.git/\nother/\npublish.git/\n".utf8).write(
            to: repository.directory.appending(path: ".git/info/exclude")
        )

        _ = try await runner.run(["init", "-q", "--bare", bare])
        _ = try await runner.run(["remote", "add", "origin", bare])
        _ = try await runner.run(["commit", "--allow-empty", "-m", "root"])

        let initialLog = PushLog()

        _ = try await RepositorySync(runner: runner.recording(pushes: initialLog))
            .push(branch: "main", remote: "origin", destination: "main", setUpstream: true)

        #expect(initialLog.result(of: "refs/heads/main", on: "origin") == .created)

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
