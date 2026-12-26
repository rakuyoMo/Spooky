import AppKit
import ApplicationServices
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Changeset

extension BranchesReviewTests {

    /// 核对分支整理变更集的全部展开、全部折叠，以及切换分支与基准分支后的状态重置。
    func checkChangesetExpansion(session: RepositorySession) async throws {
        let review = session.branchesReview
        let comparison = review.comparison
        let expectedPaths: Set<String> = ["extra.txt", "other.txt"]

        // 用内存持久化固定自动展开阈值为 0，避免受本机偏好设置影响
        let persistence = InMemoryPersistence()
        persistence.set(0, forKey: "historyAutoExpand")
        comparison.persistence = persistence

        // 加载含两份改动的分支：显示切换按钮，初始全部折叠且未加载补丁
        review.selectedIDs = ["refs/heads/feature/改名'x'"]

        await until {
            comparison.target?.title == "feature/改名'x'" && !comparison.isLoadingChanges
        }

        #expect(Set(comparison.changes.map(\.path)) == expectedPaths)
        #expect(summaryBar(for: comparison).showsToggle)
        #expect(comparison.expandedPaths.isEmpty)
        #expect(!comparison.allItemsExpanded)
        #expect(comparison.diffs.isEmpty)

        // 部分展开且含残留路径时不算全部展开
        comparison.expandedPaths = ["other.txt", "stale.txt"]
        #expect(!comparison.allItemsExpanded)

        // 全部展开后两份补丁都实际加载完成
        comparison.expandAll(true)
        #expect(comparison.expandedPaths == expectedPaths)
        #expect(comparison.allItemsExpanded)

        await until { Set(comparison.diffs.keys) == expectedPaths }

        // 全部折叠清空展开集合，同时保留已加载的补丁
        comparison.expandAll(false)
        #expect(comparison.expandedPaths.isEmpty)
        #expect(!comparison.allItemsExpanded)
        #expect(Set(comparison.diffs.keys) == expectedPaths)

        // 先展开再切到空变更集分支：展开立即清空，加载后不显示按钮且操作无副作用
        comparison.expandAll(true)
        #expect(comparison.allItemsExpanded)

        review.selectedIDs = ["refs/heads/merged"]
        #expect(comparison.expandedPaths.isEmpty)
        #expect(!comparison.allItemsExpanded)

        await until {
            comparison.target?.title == "merged" && !comparison.isLoadingChanges
        }

        #expect(comparison.changes.isEmpty)
        #expect(!summaryBar(for: comparison).showsToggle)
        #expect(!comparison.allItemsExpanded)

        comparison.expandAll(true)
        #expect(comparison.expandedPaths.isEmpty)
        #expect(!comparison.allItemsExpanded)
        #expect(comparison.diffs.isEmpty)

        comparison.expandAll(false)
        #expect(comparison.expandedPaths.isEmpty)
        #expect(!comparison.allItemsExpanded)

        // 切回有改动分支并展开，再切换基准分支重置展开，最后切回 main 恢复原状
        review.selectedIDs = ["refs/heads/feature/改名'x'"]

        await until {
            comparison.target?.title == "feature/改名'x'" && !comparison.isLoadingChanges
        }

        comparison.expandAll(true)
        #expect(comparison.allItemsExpanded)

        review.selectBase("refs/heads/conflict")
        #expect(comparison.expandedPaths.isEmpty)
        #expect(!comparison.allItemsExpanded)

        await until {
            !review.isComparing && comparison.base?.title == "conflict" && !comparison.isLoadingChanges
        }

        #expect(comparison.expandedPaths.isEmpty)
        #expect(!comparison.allItemsExpanded)

        review.selectBase("refs/heads/main")

        await until {
            !review.isComparing && comparison.base?.title == "main" && !comparison.isLoadingChanges
        }
    }

    /// 渲染真实版本比较视图核对提交列表支持单选与多选；切换分页标签时保留选区，切换目标或关闭比较时清空选区。
    @Test("版本比较提交列表支持单选、多选，切换与关闭时清空")
    func commitListSelection() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        try Data("base\n".utf8).write(to: directory.appending(path: "file.txt"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "base"])

        _ = try await runner.run(["switch", "-q", "-c", "feature"])
        try Data("one\n".utf8).write(to: directory.appending(path: "file.txt"))
        _ = try await runner.run(["commit", "-q", "-am", "first"])

        try Data("two\n".utf8).write(to: directory.appending(path: "file.txt"))
        _ = try await runner.run(["commit", "-q", "-am", "second"])

        let baseID = String(decoding: try await runner.run(["rev-parse", "main"]), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let featureID = String(decoding: try await runner.run(["rev-parse", "feature"]), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { session.close() }

        let comparison = RevisionComparisonState()
        defer { comparison.close() }

        comparison.open(
            base: RevisionComparisonState.Side(id: baseID, title: "main"),
            target: RevisionComparisonState.Side(id: featureID, title: "feature"),
            runner: runner
        )

        await until { !comparison.isLoadingCommits && comparison.commits.count == 2 }

        let window = SettingsWindowTests.host(RevisionComparisonView(state: comparison, session: session))
        defer { window.close() }

        let host = try #require(window.contentView)
        var table: NSTableView? = nil

        await until {
            host.layoutSubtreeIfNeeded()
            table = SettingsWindowTests.subviews(NSTableView.self, in: host).first
            return (table?.numberOfRows ?? 0) == 2
        }

        let commitTable = try #require(table)
        #expect(commitTable.allowsMultipleSelection)

        // 单击选中第一条提交
        let firstID = comparison.commits[0].id
        let secondID = comparison.commits[1].id

        commitTable.selectRowIndexes([0], byExtendingSelection: false)
        await until { comparison.selectedCommitIDs == [firstID] }

        // 多选保留第一条并追加第二条
        commitTable.selectRowIndexes([1], byExtendingSelection: true)
        await until { comparison.selectedCommitIDs == [firstID, secondID] }

        // 在 Commits 与 Changeset 之间切换时保留已选提交
        comparison.showsChangeset = true
        await runLoopTurns(2) { host.layoutSubtreeIfNeeded() }
        #expect(comparison.selectedCommitIDs == [firstID, secondID])

        comparison.showsChangeset = false
        await runLoopTurns(2) { host.layoutSubtreeIfNeeded() }
        #expect(comparison.selectedCommitIDs == [firstID, secondID])

        // 切换比较目标清空提交选区
        comparison.open(
            base: RevisionComparisonState.Side(id: featureID, title: "feature"),
            target: RevisionComparisonState.Side(id: baseID, title: "main"),
            runner: runner
        )
        #expect(comparison.selectedCommitIDs.isEmpty)

        // 关闭比较同样清空提交选区
        comparison.selectedCommitIDs = [firstID]
        comparison.close()
        #expect(comparison.selectedCommitIDs.isEmpty)
    }
}

// MARK: - Private

extension BranchesReviewTests {
    /// 按当前比较状态构造变更集摘要行，用于核对按钮显隐规则。
    private func summaryBar(for comparison: RevisionComparisonState) -> ChangesetSummaryBar {
        ChangesetSummaryBar(
            changes: comparison.changes,
            expanded: comparison.allItemsExpanded,
            toggle: { }
        )
    }
}
