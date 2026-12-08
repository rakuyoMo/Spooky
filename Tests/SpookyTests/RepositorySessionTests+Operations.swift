import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

/// 以真实的进行中操作验证横幅标题与进度、提交区显隐、主按钮与 Skip 的条件。
extension RepositorySessionTests {

    /// 没有进行中操作的冲突照常显示提交区，但带着未解决冲突不能提交。
    @Test("储藏恢复冲突显示提交区但不能提交")
    func stashConflictCommitArea() async throws {
        let (session, directory, _) = try await openOperationRepository { directory, runner in
            try await commitFiles(["x": "base"], message: "base", in: directory, runner: runner)
            try Data("stashed".utf8).write(to: directory.appending(path: "x"))
            _ = try await runner.run(["stash", "-q"])
            try await commitFiles(["x": "main"], message: "main", in: directory, runner: runner)
            _ = try await runner.execute(["stash", "pop", "-q"], acceptedExitCodes: [1])

            // 另有一个已暂存的改动，提交被拒绝只因为冲突
            try Data("staged".utf8).write(to: directory.appending(path: "y"))
            _ = try await runner.run(["add", "y"])
        }

        defer { closeOperationRepository(session, directory) }

        session.commitSubject = "message"

        #expect(session.conflictCount == 1)
        #expect(session.context?.progress == nil)
        #expect(session.showsCommitArea && !session.canCommit)
    }
}

// MARK: - Helpers

extension RepositorySessionTests {
    /// 在临时目录新建仓库，按 `prepare` 写好内容后打开会话，等首次刷新与上下文读取结束。
    ///
    /// - Parameter prepare: 打开会话之前对仓库目录与执行器做的准备。
    /// - Returns: 会话、仓库目录与操作仓库的执行器。
    func openOperationRepository(
        prepare: (URL, GitRunner) async throws -> Void = { _, _ in }
    ) async throws -> (RepositorySession, URL, GitRunner) {
        let directory = try FileViewsTests.temporaryDirectory()
        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        try await prepare(directory, runner)

        let session = RepositorySession(makeRunner: { _ in runner })
        session.display(location)
        await reload(session) { session.context != nil }

        return (session, directory, runner)
    }

    /// 关闭会话并删除临时仓库。
    func closeOperationRepository(_ session: RepositorySession, _ directory: URL) {
        session.close()
        try? FileManager.default.removeItem(at: directory)
    }

    /// 写入文件后提交全部改动；内容末尾补一个换行。
    func commitFiles(
        _ files: [String: String],
        message: String,
        in directory: URL,
        runner: GitRunner
    ) async throws {
        for (path, content) in files {
            try Data((content + "\n").utf8).write(to: directory.appending(path: path))
        }

        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", message])
    }

    /// 在外部改动仓库后完整刷新会话，等刷新结束、上下文满足条件。
    ///
    /// 上下文在状态之后另行读取，读取任务没有暴露：条件要选只有这次读到新结果才成立的值。
    func reload(
        _ session: RepositorySession,
        until context: @escaping @MainActor () -> Bool = { true }
    ) async {
        session.refresh(full: true)
        await session.waitForRefresh()
        await until(context)
    }

    /// 经会话把全部冲突采用同一侧解决，等写入与随后的刷新结束。
    func resolveAll(_ session: RepositorySession, theirs: Bool) async {
        session.resolve(
            session.status?.entries.filter { $0.kind == .conflicted } ?? [],
            theirs: theirs
        )
        await session.writeTask?.value
        await session.waitForRefresh()

        #expect(session.conflictCount == 0)
    }
}
