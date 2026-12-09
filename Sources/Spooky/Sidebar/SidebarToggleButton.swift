import AppKit
import SwiftUI

// MARK: - SidebarToggleButton

/// 两种版式共用的侧边栏显隐按钮，向辅助功能报告实际名称与展开状态。
final class SidebarToggleButton: NSButton {
    /// 按所在位置采用工具栏边框或紧凑导航的无边框样式。
    init(shown: Bool, bordered: Bool, target: AnyObject?, action: Selector) {
        super.init(frame: .zero)

        self.target = target
        self.action = action
        image = RepositoryToolbar.image(NSImage(systemSymbolName: "sidebar.left", accessibilityDescription: nil))
        imagePosition = .imageOnly
        bezelStyle = .texturedRounded
        isBordered = bordered
        setButtonType(.momentaryPushIn)
        update(shown: shown)
    }

    /// 按钮由代码建立。
    @available(*, unavailable)
    required init?(coder _: NSCoder) {
        nil
    }

    /// 从 SwiftUI 导航的承载视图中取回原生按钮，作为失效焦点的回退位置。
    static func find(in view: NSView) -> SidebarToggleButton? {
        if let button = view as? Self {
            return button
        }

        return view.subviews.lazy.compactMap { find(in: $0) }.first
    }

    /// 显隐变化同步名称、提示与原生展开属性。
    func update(shown: Bool) {
        let title = AppLocalization.text(shown ? "menu.hideSidebar" : "menu.showSidebar")
        toolTip = title
        setAccessibilityLabel(title)
        setAccessibilityExpanded(shown)
    }
}

// MARK: - CompactSidebarButton

/// 把原生显隐按钮放进极窄版式的 SwiftUI 导航。
struct CompactSidebarButton: NSViewRepresentable {
    /// 将 AppKit 的按钮动作交给当前窗口。
    final class Coordinator: NSObject {
        /// SwiftUI 最新一轮提供的动作。
        var toggle: () -> Void

        /// 保存动作，供原生按钮调用。
        init(toggle: @escaping () -> Void) {
            self.toggle = toggle
        }

        /// 原生按钮的目标动作。
        @objc
        func performToggle() {
            toggle()
        }
    }

    /// 当前浮层的实际可见性。
    let shown: Bool

    /// 当前窗口的显隐动作。
    let toggle: () -> Void

    /// 按钮存在期间保持动作目标存活。
    func makeCoordinator() -> Coordinator {
        Coordinator(toggle: toggle)
    }

    /// 导航采用无边框图标，尺寸由 SwiftUI 决定。
    func makeNSView(context: Context) -> SidebarToggleButton {
        let button = SidebarToggleButton(
            shown: shown,
            bordered: false,
            target: context.coordinator,
            action: #selector(Coordinator.performToggle)
        )
        button.contentTintColor = .secondaryLabelColor
        return button
    }

    /// 状态变化时同步原生无障碍属性与动作。
    func updateNSView(_ button: SidebarToggleButton, context: Context) {
        context.coordinator.toggle = toggle
        button.update(shown: shown)
    }
}
