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
