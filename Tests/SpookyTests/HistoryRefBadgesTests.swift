import ApplicationServices
import Foundation
import Testing

@testable import Spooky
@testable import SpookyDomain

// MARK: - HistoryRefBadgesTests

/// 引用标记按前缀折叠时保持完整显示、窄宽度与省略号边界。
@MainActor
struct HistoryRefBadgesTests {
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
