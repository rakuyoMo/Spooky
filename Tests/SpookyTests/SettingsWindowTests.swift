import AppKit
import SwiftUI
import Testing
import TestSupport

@testable import Spooky

// MARK: - SettingsWindowTests

/// 设置页原生控件的窗口与视图查找夹具。
@MainActor
struct SettingsWindowTests { }

// MARK: - Helpers

extension SettingsWindowTests {
    /// 把页面放进不显示的窗口并完成一次布局，原生控件随之建立；窗口由调用方持有到测试结束。
    static func host(_ view: some View) -> NSWindow {
        let hosting = NSHostingView(rootView: view)

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 900, height: 700),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )

        window.isReleasedWhenClosed = false
        window.contentView = hosting
        hosting.layoutSubtreeIfNeeded()
        return window
    }

    /// 视图层级里给定类型的全部视图，按深度优先的顺序。
    static func subviews<Element: NSView>(_: Element.Type, in root: NSView) -> [Element] {
        root.subviews.flatMap { child in
            [child as? Element].compactMap(\.self) + subviews(Element.self, in: child)
        }
    }
}
