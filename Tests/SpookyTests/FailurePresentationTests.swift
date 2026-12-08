import AppKit
import Foundation
import SpookyDomain
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - FailurePresentationTests

/// 错误类别、写操作失败的提示、断线核对报告、窗口恢复校验、Activity 的输出与上限，以及托管服务请求记录的呈现规则。
@MainActor
struct FailurePresentationTests {

    /// 错误对象与界面原文只包含命令输出，不带进程环境中的值。
    @Test("错误与原文不包含环境变量")
    func environmentStaysPrivate() async throws {
        let directory = FileManager.default.temporaryDirectory.appending(path: "spooky-env-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: directory) }

        let marker = "spooky-private-" + UUID().uuidString

        let runner = GitRunner(
            location: .local(path: directory.path),
            environment: .inherit.updating([
                "SPOOKY_TEST_SECRET": marker,
                "GIT_CONFIG_GLOBAL": "/dev/null",
            ])
        )

        let thrown = await #expect(throws: GitError.self) {
            try await runner.execute(["rev-parse", "--verify", "missing-revision"])
        }

        let error = try #require(thrown)
        let failure = AppFailure(error: error, opening: false, location: runner.location)

        #expect(!String(reflecting: error).contains(marker))
        #expect(!failure.details.contains(marker))
        #expect(!failure.message.contains(marker))
    }

}

// MARK: - Private

extension FailurePresentationTests {
    /// 经生产解析器构造只含分支头的状态快照。
    private func status(oid: String) throws -> WorkingCopyStatus {
        try WorkingCopyStatus(porcelainV2: Data("# branch.oid \(oid)\0# branch.head main\0".utf8))
    }

    /// 一条已完成的记录。
    private func finished(_ kind: ActivityKind, in location: RepositoryLocation) -> RepositoryActivity {
        let activity = RepositoryActivity(kind: kind, repository: location, operation: .settings(.write))
        activity.status = .finished
        return activity
    }
}
