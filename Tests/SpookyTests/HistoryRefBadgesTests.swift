import ApplicationServices
import Foundation
import Testing

@testable import Spooky
@testable import SpookyDomain

// MARK: - HistoryRefBadgesTests

/// 引用标记按前缀折叠时保持完整显示、窄宽度与省略号边界。
@MainActor
struct HistoryRefBadgesTests {
    /// 当前引用标记置顶，其余按 Git 引用名倒排，按提交分组时顺序一致。
    @Test("提交的引用标记按 Git 顺序显示")
    func referenceOrder() {
        let ids = [
            "refs/heads/main",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
            "refs/tags/light",
            "refs/tags/v1.0",
        ]
        let objectID = String(repeating: "a", count: 40)
        let remote = RepositoryRemote(name: "origin")
        let references = ids.map { id in
            RepositoryReference(
                id: id,
                objectID: objectID,
                objectType: "commit",
                upstream: nil,
                upstreamRemote: nil,
                upstreamBranch: nil,
                symbolicTarget: id.hasSuffix("/HEAD") ? "refs/remotes/origin/main" : nil
            )
        }

        let snapshot = ReferenceSnapshot(references: references, remotes: [remote])
        let head = "refs/heads/main"
        let decorations = snapshot.decorations(of: objectID, headBranch: head)

        #expect(snapshot.defaultBranch(for: remote) == "refs/remotes/origin/main")
        #expect(snapshot.remote(for: references[2]) == remote)
        #expect(snapshot.decorationsByObjectID(headBranch: head)[objectID] == decorations)
        #expect(decorations.map(\.id) == [
            head,
            "refs/tags/v1.0",
            "refs/tags/light",
            "refs/remotes/origin/main",
            "refs/remotes/origin/HEAD",
        ])
    }

    /// 刚好放下时保留全部，少一项时保留前缀加省略号，过窄时只放省略号。
    @Test("引用标记按宽度选择前缀")
    func visiblePrefix() {
        let widths = [CGFloat(20), 20, 20]

        #expect(RefBadgeLayout.visibleCount(widths: widths, ellipsisWidth: 12, limit: 68) == 3)
        #expect(RefBadgeLayout.visibleCount(widths: widths, ellipsisWidth: 12, limit: 60) == 2)
        #expect(RefBadgeLayout.visibleCount(widths: widths, ellipsisWidth: 12, limit: 35) == 0)
        #expect(RefBadgeLayout.visibleCount(widths: [50], ellipsisWidth: 12, limit: 35) == 0)
        #expect(RefBadgeLayout.visibleCount(widths: [], ellipsisWidth: 12, limit: 35) == 0)
    }

    /// 300 pt 窄行里隐藏的标签不应成为辅助功能按钮或落在窗口范围外。
    @Test("引用标记隐藏项不参与辅助功能", .enabled(if: AXIsProcessTrusted(), "需要辅助功能权限"))
    func hiddenItemsAreInaccessible() async {
        let references = (0 ..< 20).map { index in
            RepositoryReference(
                id: "refs/tags/tag-\(index)",
                objectID: "object-\(index)",
                objectType: "commit",
                upstream: nil,
                upstreamRemote: nil,
                upstreamBranch: nil,
                symbolicTarget: nil
            )
        }

        let elements = await AccessibilityProbe.elements(width: 300, until: { elements in
            elements.contains { $0.role == "AXButton" && $0.name == "tag-0" }
        }) {
            HistoryRefBadges(
                references: references,
                isHead: true,
                selected: false,
                signatures: CommitSignatureStore()
            )
        }

        let buttons = elements.filter { $0.role == "AXButton" && $0.name.hasPrefix("tag-") }

        #expect(buttons.count == 5)
        #expect(buttons.allSatisfy { $0.frame.minX >= 0 && $0.frame.maxX <= 300 })
    }
}
