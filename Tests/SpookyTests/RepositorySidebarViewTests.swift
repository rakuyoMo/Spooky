import AppKit

// MARK: - RepositorySidebarViewTests

/// 侧边栏测试共用的原生视图查找。
@MainActor
struct RepositorySidebarViewTests {
    /// 视图层级里的第一个大纲视图，即列表背后的表格。
    static func outline(in view: NSView) -> NSOutlineView? {
        if let outline = view as? NSOutlineView {
            return outline
        }

        return view.subviews.lazy.compactMap { outline(in: $0) }.first
    }
}
