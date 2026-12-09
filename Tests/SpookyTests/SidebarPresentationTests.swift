import AppKit
import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - SidebarPresentationTests

/// 固定与悬浮侧边栏的窗口状态、偏好同步、键盘焦点与可访问范围。
@MainActor
struct SidebarPresentationTests {
    /// 两个窗口共享模式，各自保留显隐；版式往返与新窗口按各自的恢复规则显示。
    @Test("侧边栏模式同步、显隐、尺寸与版式恢复")
    func presentationAndRestoration() async throws {
        await StandardPreferences.acquire()
        defer { StandardPreferences.release() }

        let framesKey = RepositoryWindowController.splitFramesKey(RepositoryWindowController.repositorySplitName)
        let savedFrames = UserDefaults.standard.object(forKey: framesKey)
        defer { UserDefaults.standard.set(savedFrames, forKey: framesKey) }

        let first = try await NavigationTests.makeWindow(isolatesToolbar: true)
        defer { first.close() }

        let second = try await NavigationTests.makeWindow(
            isolatesToolbar: true,
            sidebarDefaults: first.defaults
        )
        defer { second.close() }

        let controller = first.controller
        let other = second.controller
        let window = try #require(controller.window)
        let otherWindow = try #require(other.window)

        for window in [window, otherWindow] {
            window.setFrameAutosaveName("")
            window.setContentSize(NSSize(width: 1200, height: 700))
        }

        controller.showWorkingCopy()
        controller.session.commitSubject = "sidebar draft"

        let sidebar = try #require(controller.sidebarController)
        let detail = try #require(controller.innerSplit)
        try #require(controller.outerSplit).splitView.setPosition(300, ofDividerAt: 0)
        try #require(other.outerSplit).splitView.setPosition(340, ofDividerAt: 0)

        // 两个窗口的显隐不同，切换为悬浮后各自保留，主内容沿用同一实例。
        if other.isSidebarShown {
            other.toggleSidebarVisibility()
        }
        first.defaults.set(SidebarPresentation.floating.rawValue, forKey: SidebarPresentation.key)
        await until { controller.overlayContent != nil && other.overlayContent != nil }

        let overlay = try #require(controller.overlayContent)
        #expect(controller.isSidebarShown)
        #expect(!other.isSidebarShown)
        #expect(overlay.sidebar === sidebar)
        #expect(controller.innerSplit === detail)
        #expect(detail.splitView.isVertical)
        #expect(WindowChromeTests.item(RepositoryToolbar.sidebarSeparator, in: controller)?.isHidden ?? false)

        // 主内容保留工具栏安全区，分栏的原生标题栏背景与内容顶边各自对齐。
        window.layoutIfNeeded()
        #expect(detail.view.safeAreaInsets.top == overlay.view.safeAreaInsets.top)
        #expect(detail.view.convert(detail.view.safeAreaRect, to: nil).maxY == window.contentLayoutRect.maxY)

        // 显隐只改变覆盖层，列表与详情的尺寸和分隔线不动。
        let frames = detail.splitView.subviews.map(\.frame)

        for _ in 0 ..< 2 {
            controller.toggleSidebarVisibility()
            window.layoutIfNeeded()
            #expect(detail.splitView.subviews.map(\.frame) == frames)
        }

        #expect(sidebar.view.frame.width == 279)

        // 在浮层中切换主视图时，侧边栏与浮层保持原样。
        controller.showHistory()
        #expect(controller.overlayContent === overlay)
        #expect(overlay.showsSidebar)
        #expect(overlay.sidebar === sidebar)

        controller.setCompactSidebarShown(false)
        first.defaults.set(SidebarPresentation.fixed.rawValue, forKey: SidebarPresentation.key)
        await until { controller.overlayContent == nil && other.overlayContent == nil }

        #expect(!controller.isSidebarShown)
        #expect(!other.isSidebarShown)

        try Self.expectFixedWidths(in: controller, other: other)
        #expect(controller.session.commitSubject == "sidebar draft")

        // 极窄版式初始隐藏；其中修改模式不改变正在显示的浮层。
        window.setContentSize(NSSize(width: 480, height: 700))
        #expect(controller.layout == .narrow)
        #expect(!controller.isSidebarShown)

        controller.toggleSidebarVisibility()
        let narrow = try #require(controller.overlayContent)
        first.defaults.set(SidebarPresentation.floating.rawValue, forKey: SidebarPresentation.key)
        await until { other.overlayContent != nil }

        #expect(controller.overlayContent === narrow)
        #expect(controller.isSidebarShown)

        window.setContentSize(NSSize(width: 1200, height: 700))
        #expect(controller.layout == .regular)
        #expect(!controller.isSidebarShown)

        // 新窗口读取已保存的悬浮模式，浮层初始隐藏。
        let restored = try await NavigationTests.makeWindow(
            isolatesToolbar: true,
            sidebarDefaults: first.defaults
        )
        defer { restored.close() }

        #expect(restored.controller.overlayContent != nil)
        #expect(!restored.controller.isSidebarShown)

        try await Self.expectPreferenceRecovery(in: controller, other: other, defaults: first.defaults)
    }

    /// 浮层把键盘与辅助功能访问限定在侧边栏，关闭后恢复有效的原焦点。
    @Test("悬浮侧边栏的焦点、Esc、Tab 与 sheet")
    func keyboardAndAccessibility() async throws {
        await StandardPreferences.acquire()
        defer { StandardPreferences.release() }

        let framesKey = RepositoryWindowController.splitFramesKey(RepositoryWindowController.repositorySplitName)
        let savedFrames = UserDefaults.standard.object(forKey: framesKey)
        defer { UserDefaults.standard.set(savedFrames, forKey: framesKey) }

        let fixture = try await NavigationTests.makeWindow(commits: ["a", "b"], isolatesToolbar: true)
        defer { fixture.close() }

        let controller = fixture.controller
        let window = try #require(controller.window)
        window.setFrameAutosaveName("")
        window.setContentSize(NSSize(width: 1200, height: 700))
        controller.showHistory()

        if controller.isSidebarShown {
            controller.toggleSidebarVisibility()
        }

        fixture.defaults.set(SidebarPresentation.floating.rawValue, forKey: SidebarPresentation.key)
        await until { controller.overlayContent != nil }

        let content = try #require(controller.overlayContent)
        try Self.expectToolbarToggle(in: controller)
        let table = try #require(await RepositoryFocusTests.commitTable(in: content.detail.view, rows: 2))
        #expect(window.makeFirstResponder(table))

        // 显示后方向键交给侧边栏，Tab 与反向 Tab 都不进入被遮罩的主内容。
        controller.toggleSidebarVisibility()
        let outline = try #require(RepositorySidebarViewTests.outline(in: content.sidebar.view))
        #expect(window.firstResponder === outline)
        #expect(content.detail.view.isAccessibilityHidden())
        #expect(controller.sidebarToggleView?.isAccessibilityExpanded() ?? false)

        for _ in 0 ..< 4 {
            window.selectNextKeyView(nil)
            #expect(Self.focusedView(in: window)?.isDescendant(of: content.sidebar.view) ?? false)
        }

        for _ in 0 ..< 4 {
            window.selectPreviousKeyView(nil)
            #expect(Self.focusedView(in: window)?.isDescendant(of: content.sidebar.view) ?? false)
        }

        window.makeFirstResponder(outline)
        try RepositoryFocusTests.press(keyCode: 53, function: 0x1B, in: window)
        #expect(!content.showsSidebar)
        #expect(window.firstResponder === table)
        #expect(!content.detail.view.isAccessibilityHidden())
        #expect(!(controller.sidebarToggleView?.isAccessibilityExpanded() ?? true))

        // 主视图换掉后原焦点已失效，收起时落到显隐按钮。
        controller.toggleSidebarVisibility()
        controller.showRepositorySettings()
        controller.setCompactSidebarShown(false)
        #expect(window.firstResponder === controller.sidebarToggleView)

        // 对话框出现时收起浮层，焦点由 sheet 接管。
        controller.toggleSidebarVisibility()
        let sheet = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 300, height: 180),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.beginSheet(sheet, completionHandler: nil)
        #expect(!controller.isSidebarShown)
        window.endSheet(sheet)
    }
}

// MARK: - Helpers

extension SidebarPresentationTests {
    /// 各窗口隐藏时切换呈现方式，重新固定后仍恢复各自的分栏宽度。
    private static func expectFixedWidths(
        in controller: RepositoryWindowController,
        other: RepositoryWindowController
    ) throws {
        controller.toggleSidebarVisibility()
        controller.window?.layoutIfNeeded()
        #expect(controller.sidebarController?.view.frame.width == 300)

        other.toggleSidebarVisibility()
        other.window?.layoutIfNeeded()
        #expect(other.sidebarController?.view.frame.width == 340)
        other.toggleSidebarVisibility()
    }

    /// 无效偏好回退后，菜单仍可切换到悬浮模式并保留隐藏状态。
    private static func expectPreferenceRecovery(
        in controller: RepositoryWindowController,
        other: RepositoryWindowController,
        defaults: UserDefaults
    ) async throws {
        // 无效偏好回退到固定模式，菜单按回退后的选择打勾。
        defaults.set(-1, forKey: SidebarPresentation.key)
        await until { controller.overlayContent == nil && other.overlayContent == nil }
        #expect(!controller.isSidebarShown)

        let menu = SidebarViewSettingsMenu(defaults: defaults)
        let choices = try #require(menu.makeItems().first?.submenu?.items)
        #expect(choices.map(\.state) == [.on, .off])

        menu.selectNumber(try #require(choices.last))
        await until { controller.overlayContent != nil }
        #expect(!controller.isSidebarShown)
        #expect(SidebarPresentation.current(in: defaults) == .floating)
    }

    /// 原生工具栏校验之后按钮仍可用，点按走窗口的浮层显隐动作。
    private static func expectToolbarToggle(in controller: RepositoryWindowController) throws {
        let toolbar = try #require(controller.window?.toolbar)
        let item = try #require(toolbar.items.first { $0.itemIdentifier == RepositoryToolbar.sidebarToggle })
        let button = try #require(item.view as? NSButton)
        toolbar.validateVisibleItems()

        #expect(item.isEnabled)
        #expect(button.isEnabled)
        #expect(item.isNavigational)

        #expect(button.sendAction(button.action, to: button.target))
        #expect(controller.isSidebarShown)

        #expect(button.sendAction(button.action, to: button.target))
        #expect(!controller.isSidebarShown)
    }

    /// 字段编辑器的焦点归属于它正在编辑的控件。
    private static func focusedView(in window: NSWindow) -> NSView? {
        if let editor = window.firstResponder as? NSTextView, editor.isFieldEditor {
            return editor.delegate as? NSView
        }

        return window.firstResponder as? NSView
    }
}
