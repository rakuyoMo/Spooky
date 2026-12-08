import AppKit
import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - StashSessionTests

/// 会话层的储藏行为：被本地改动挡住时转为询问储藏、拖入工作区文件的载荷、储藏失败的说明与原文。
@MainActor
struct StashSessionTests { }

// MARK: - Helpers

extension StashSessionTests {
    /// 带 main 与 feature 两个分支的隔离仓库：feature 多一个新文件，工作区干净。
    func makeRepository(at location: RepositoryLocation) async throws -> GitRunner {
        let runner = try await FileViewsTests.initializeRepository(at: location)
        let root = URL(fileURLWithPath: location.path)

        try Data("base\n".utf8).write(to: root.appending(path: "tracked.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])

        _ = try await runner.run(["switch", "-q", "-c", "feature"])
        try Data("feature\n".utf8).write(to: root.appending(path: "feature.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "feature"])
        _ = try await runner.run(["switch", "-q", "main"])

        return runner
    }

}
