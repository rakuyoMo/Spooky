import Foundation
import Synchronization
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - RepositoryCloneTests

/// 验证 `RepositoryCreation` 与 `RepositoryClone` 经 `SpookyServices` 的 FFI 薄桥接往返及错误映射。
struct RepositoryCloneTests {
    /// 核对 `RepositoryCreation.initialize` 的本机 FFI 往返及相对路径错误映射。
    @Test("新建仓库桥接与无效路径错误映射")
    func initializeBridge() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let target = fixture.directory.path + "/新 建"

        let location = try await RepositoryCreation.initialize(.local(path: target + "/")) {
            fixture.runner(at: $0.path)
        }

        #expect(location == .local(path: target))
        #expect(FileManager.default.fileExists(atPath: target + "/.git/HEAD"))

        await #expect(throws: HostOperationError.absolutePathRequired) {
            try await RepositoryCreation.initialize(.local(path: "relative")) { fixture.runner(at: $0.path) }
        }
    }

    /// 核对 `checkConnection`、`start` 的事件与进度桥接、`directoryName(for:)` 及失败时 `GitError` 映射。
    @Test("克隆事件、进度、连接检查与默认目录名桥接")
    func cloneAndConnectionBridge() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let source = fixture.directory.path + "/source"

        try FileManager.default.createDirectory(atPath: source, withIntermediateDirectories: false)
        try await RepositoryTemplate.create(at: URL(fileURLWithPath: source))

        let sourceRunner = fixture.runner(at: source)

        try Data("content\n".utf8).write(to: URL(fileURLWithPath: source + "/file.txt"))
        _ = try await sourceRunner.run(["add", "file.txt"])
        _ = try await sourceRunner.run(["commit", "-q", "-m", "initial"])

        let target = fixture.directory.path + "/cloned"
        let progress = Mutex<[CloneProgress]>([])

        let clone = RepositoryClone(url: "file://" + source, destination: .local(path: target))

        try await clone.checkConnection(credentialHandler: nil) { fixture.runner(at: $0.path) }

        let operation = clone.start(credentialHandler: nil, onProgress: { latest in
            progress.withLock { $0.append(latest) }
        }) { fixture.runner(at: $0.path) }

        var events: [String] = []

        for await event in operation.events {
            switch event {
            case .queued: events.append("queued")
            case .started: events.append("started")
            case .completed: events.append("completed")
            case .output, .failed, .cancelled: continue
            }
        }

        let result = try await operation.value

        #expect(result.arguments.prefix(3) == ["clone", "--progress", "--"])
        #expect(events == ["queued", "started", "completed"])
        #expect(progress.withLock { $0.last?.percent } == 100)

        let head = try await fixture.runner(at: target).run(["rev-parse", "HEAD"])
        let sourceHead = try await sourceRunner.run(["rev-parse", "HEAD"])

        #expect(head == sourceHead)

        // 源仓库不存在时抛出 `GitError`（退出码 128）。
        let missing = RepositoryClone(
            url: fixture.directory.path + "/missing.git",
            destination: .local(path: fixture.directory.path + "/missing-dest")
        )

        let checkError = await #expect(throws: GitError.self) {
            try await missing.checkConnection(credentialHandler: nil) { fixture.runner(at: $0.path) }
        }

        #expect(checkError?.exitCode == 128)

        let startError = await #expect(throws: GitError.self) {
            try await missing.start(credentialHandler: nil, onProgress: nil) { fixture.runner(at: $0.path) }.value
        }

        #expect(startError?.exitCode == 128)

        // 默认目录名提取 FFI 往返。
        #expect(RepositoryClone.directoryName(for: "git@github.com:rakuyoMo/Spooky.git") == "Spooky")
        #expect(RepositoryClone.directoryName(for: "https://") == nil)
    }
}
