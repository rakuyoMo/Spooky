import Foundation
import Testing

@testable import SpookyMacAdapters

/// 服务器储藏验收：储藏、恢复与部分储藏都在 B 上执行；仅在显式启用时访问测试专用仓库。
@Suite(.serialized, .enabled(if: ProcessInfo.processInfo.environment["SPOOKY_REMOTE_TESTS"] == "1"))
struct RemoteStashTests {

    /// 自动储藏后原操作遇到断线：断线错误原样抛出不重试，储藏留在服务器上，原操作没有执行。
    @Test("服务器 Auto Stash 断线不重试写操作")
    func autoStashInterrupted() async throws {
        let fixture = try await RemoteFixture.create()
        let remote = fixture.connection()

        do {
            let location = try await remote.open().location
            let runner = GitRunner(location: location, remote: remote)
            let stashes = RepositoryStashes(runner: runner)
            let files = RepositoryFiles(runner: runner)
            let path = fixture.repository + "/file.txt"

            try await files.write(Data("base\n".utf8), to: path)
            _ = try await runner.run(["add", "--all"])
            _ = try await runner.run(["commit", "-q", "-m", "root"])
            _ = try await runner.run(["branch", "feature"])
            try await files.write(Data("local\n".utf8), to: path)

            await #expect(throws: RemoteConnectionError.self) {
                try await stashes.stashingLocalChanges(message: "auto", reapply: true) { runner in
                    try await remote.interruptMaster()
                    try await RepositorySync(runner: runner).merge("refs/heads/feature")
                }
            }

            _ = try await remote.reconnect()
            #expect(try await stashes.list().map(\.message) == ["auto"])
            #expect(try await runner.status().entries.isEmpty)

            await remote.close()
            try await fixture.remove()
        } catch {
            if let git = error as? GitError { Issue.record(Comment(rawValue: git.message)) }
            await remote.close()
            try await fixture.remove()
            throw error
        }
    }
}
