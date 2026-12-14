import Foundation
import Testing

@testable import Spooky

// MARK: - HistoryRefBadgesTests

/// 引用标记按前缀折叠时保持完整显示、窄宽度与省略号边界。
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
}
