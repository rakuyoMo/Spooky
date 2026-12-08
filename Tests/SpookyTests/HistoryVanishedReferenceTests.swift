import AppKit
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - HistoryVanishedReferenceTests

/// 历史按引用筛选时，筛选的引用被删除或在获取时修剪：列表不能停在一个不存在的引用上变成空列表。
///
/// 选中的引用只去掉消失的那些；一个也不剩时，侧边栏选中原位置上接替它的行，先往下找、再往上找。
@MainActor
struct HistoryVanishedReferenceTests {
    /// 本地分支、标签与远端分支（获取时修剪）消失都走同一条路：去掉消失的引用，一个也不剩时回到全部历史并读出提交；
    /// 多选时留下仍在的引用。
    @Test("筛选的引用消失后只留下仍在的，一个不剩时回到全部历史")
    func vanishedReferences() async throws {
        let directory = try FileViewsTests.temporaryDirectory()

        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        try await HistoryListTests.importCommits(["first", "second"], with: runner)

        let history = RepositoryHistoryState()

        defer { history.close() }

        let removals: [(reference: String, create: [String], delete: [String])] = [
            ("refs/heads/gone", ["branch", "gone"], ["branch", "-q", "-D", "gone"]),
            ("refs/tags/v1", ["tag", "v1"], ["tag", "-d", "v1"]),
            (
                "refs/remotes/origin/gone",
                ["update-ref", "refs/remotes/origin/gone", "HEAD"],
                ["update-ref", "-d", "refs/remotes/origin/gone"]
            ),
        ]

        for removal in removals {
            _ = try await runner.run(removal.create)
            try await Self.refresh(history, runner: runner) { $0.contains(removal.reference) }

            // 换筛选即重读提交
            history.selectedReferences = [removal.reference]
            await untilFinished { history.activeTasks }

            #expect(!history.commits.isEmpty, "\(removal.reference)")

            _ = try await runner.run(removal.delete)
            try await Self.refresh(history, runner: runner) { !$0.contains(removal.reference) }

            #expect(!history.isLoading, "\(removal.reference)")
            #expect(history.selectedReferences.isEmpty, "\(removal.reference)")
            #expect(history.commits.count == 2, "\(removal.reference)")
        }

        // 多选时只去掉消失的那一个
        _ = try await runner.run(["branch", "gone"])
        try await Self.refresh(history, runner: runner) { $0.contains("refs/heads/gone") }

        history.selectedReferences = ["refs/heads/gone", "refs/heads/main"]

        _ = try await runner.run(["branch", "-q", "-D", "gone"])
        try await Self.refresh(history, runner: runner) { !$0.contains("refs/heads/gone") }

        #expect(history.selectedReferences == ["refs/heads/main"])
    }

}

// MARK: - Helpers

extension HistoryVanishedReferenceTests {
    /// 重读引用，等读取与随后的分页都结束，再核对读到的引用名。
    private static func refresh(
        _ history: RepositoryHistoryState,
        runner: GitRunner,
        expecting condition: (Set<String>) -> Bool,
        sourceLocation: SourceLocation = #_sourceLocation
    ) async throws {
        history.refresh(status: try await runner.status(), runner: runner)

        await untilFinished { history.activeTasks }

        #expect(condition(Set(history.snapshot?.references.map(\.id) ?? [])), sourceLocation: sourceLocation)
    }

    /// 完整刷新会话，等历史的读取都结束，再核对读到的引用名。
    private static func refresh(
        _ session: RepositorySession,
        expecting condition: (Set<String>) -> Bool,
        sourceLocation: SourceLocation = #_sourceLocation
    ) async throws {
        session.refresh(full: true)

        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }

        #expect(condition(Set(session.history.snapshot?.references.map(\.id) ?? [])), sourceLocation: sourceLocation)
    }

    /// 按分支筛选历史，等侧边栏选中它的行后删掉这个分支并刷新；返回侧边栏接替后筛选的引用，没有接替时为空。
    private static func delete(
        _ branch: String,
        filteredIn session: RepositorySession,
        window: NSWindow,
        runner: GitRunner
    ) async throws -> Set<String> {
        let reference = "refs/heads/" + branch
        let previous = selectedRows(in: window)

        session.activeView = .history
        session.history.selectedReferences = [reference]

        // 列表换了选中的行，说明侧边栏已按这个筛选排好了行
        await until {
            window.contentView?.layoutSubtreeIfNeeded()
            return selectedRows(in: window) != previous
        }

        _ = try await runner.run(["branch", "-q", "-D", branch])
        try await refresh(session) { !$0.contains(reference) }

        // 侧边栏随后选中接替的行
        await until {
            window.contentView?.layoutSubtreeIfNeeded()
            return !session.history.selectedReferences.isEmpty
        }

        return session.history.selectedReferences
    }

    /// 侧边栏列表选中的行号。
    private static func selectedRows(in window: NSWindow) -> IndexSet? {
        window.contentView.flatMap(RepositorySidebarViewTests.outline(in:))?.selectedRowIndexes
    }

}
