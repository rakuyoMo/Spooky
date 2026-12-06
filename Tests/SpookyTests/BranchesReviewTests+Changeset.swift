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
    /// 详情的变更集在有改动分支显示 “全部展开” 按钮，点击后展开并切换为 “全部折叠”，再点折叠；空变更集分支不显示该按钮。
    @Test("分支整理详情的变更集展开与折叠按钮", .enabled(if: AXIsProcessTrusted(), "需要辅助功能权限"))
    func changesetToggleButton() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        try await prepareBranches(runner: runner, in: directory)

        let session = RepositorySession(makeRunner: { _ in runner })
        defer { session.close() }

        let review = session.branchesReview
        let persistence = InMemoryPersistence()
        persistence.set(0, forKey: "historyAutoExpand")
        review.comparison.persistence = persistence

        session.display(location)
        await reload(session)

        review.update(
            snapshot: session.history.snapshot,
            head: session.status?.branch.head,
            runner: runner
        )

        await until { !review.isComparing }

        // 选中有两份改动的分支，等变更集加载完成
        review.selectedIDs = ["refs/heads/feature/改名'x'"]

        await until {
            review.comparison.target?.title == "feature/改名'x'" && !review.comparison.isLoadingChanges
        }

        let expandTitle = AppLocalization.text("history.expandAll")
        let collapseTitle = AppLocalization.text("history.collapseAll")

        // 初始显示 “全部展开”，点击后展开全部文件并切换为 “全部折叠”
        let expanded = await AccessibilityProbe.elements(
            width: 800,
            pressing: [expandTitle],
            until: { elements in elements.contains { $0.name == collapseTitle } },
            of: { BranchesReviewDetailView(session: session).frame(height: 500) }
        )

        #expect(review.comparison.allItemsExpanded)
        #expect(review.comparison.expandedPaths == ["extra.txt", "other.txt"])
        #expect(expanded.contains { $0.name == collapseTitle })
        #expect(!expanded.contains { $0.name == expandTitle })

        // 再点 “全部折叠”，全部收起并恢复为 “全部展开”
        let collapsed = await AccessibilityProbe.elements(
            width: 800,
            pressing: [collapseTitle],
            until: { elements in elements.contains { $0.name == expandTitle } },
            of: { BranchesReviewDetailView(session: session).frame(height: 500) }
        )

        #expect(!review.comparison.allItemsExpanded)
        #expect(review.comparison.expandedPaths.isEmpty)
        #expect(collapsed.contains { $0.name == expandTitle })
        #expect(!collapsed.contains { $0.name == collapseTitle })

        // 切到空变更集分支后保留零摘要，不显示展开或折叠按钮
        review.selectedIDs = ["refs/heads/merged"]

        await until {
            review.comparison.target?.title == "merged" && !review.comparison.isLoadingChanges
        }

        let zeroSummary = ChangesetSummaryBar.summary([])

        let empty = await AccessibilityProbe.elements(
            width: 800,
            until: { elements in elements.contains { $0.value == zeroSummary } },
            of: { BranchesReviewDetailView(session: session).frame(height: 500) }
        )

        #expect(!empty.contains { $0.name == expandTitle || $0.name == collapseTitle })
    }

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
