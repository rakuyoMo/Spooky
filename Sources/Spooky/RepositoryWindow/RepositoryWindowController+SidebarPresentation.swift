import AppKit
import SwiftUI

// MARK: - Sidebar Presentation

extension RepositoryWindowController {
    /// 内容区已装入仓库视图，不包括仓库管理或连接失败页。
    var hasRepositoryContent: Bool {
        overlayContent != nil || outerSplit?.splitView.autosaveName == Self.repositorySplitName
    }

    /// 当前窗口实际可见的侧边栏，独立于常规版式的偏好。
    var isSidebarShown: Bool {
        if let overlayContent {
            return overlayContent.showsSidebar
        }

        return !(outerSplit?.splitViewItems.first?.isCollapsed ?? true)
    }

    /// 显隐按钮的原生视图，用作主内容焦点已失效时的落点。
    var sidebarToggleView: NSView? {
        if layout == .narrow {
            guard let navigation = overlayContent?.navigation else {
                return nil
            }

            return SidebarToggleButton.find(in: navigation.view)
        }

        return window?.toolbar?.items.first { $0.itemIdentifier == RepositoryToolbar.sidebarToggle }?.view
    }

    /// 构造注入跨平台配置桥接与会话只读 Diff 缓存、按最小内容尺寸约束的 SwiftUI 宿主控制器。
    func makeHostedView(_ content: some View) -> NSViewController {
        let controller = NSHostingController(
            rootView: content
                .environment(\.appSettings, session.engine.appSettings)
                .environment(\.readOnlyDiffCache, session.readOnlyDiffCache)
        )
        controller.sizingOptions = [.minSize]
        return controller
    }

    /// 按当前版式与偏好装入内容；同一容器中导航时保留侧边栏实例。
    func installRepositoryContent(detail: NSViewController) {
        let sidebar: NSViewController

        if let sidebarController {
            sidebar = sidebarController
        } else {
            let hosting = NSHostingController(
                rootView: makeSidebarView()
                    .environment(\.appSettings, session.engine.appSettings)
            )
            hosting.sizingOptions = [.minSize]
            sidebarController = hosting
            sidebar = hosting
        }

        // 极窄版式的悬浮规则不受保存的常规版式偏好影响。
        if layout == .narrow || SidebarPresentation.current(in: sidebarDefaults) == .floating {
            installOverlayContent(sidebar: sidebar, detail: detail)
            return
        }

        if outerSplit?.splitView.autosaveName != Self.repositorySplitName {
            detachRepositorySidebar()
        }

        installOuterSplit(
            sidebar: sidebar,
            detail: detail,
            name: Self.repositorySplitName,
            sidebarWidth: Self.repositorySidebarWidth
        )
    }

    /// 观察应用级偏好，所有仓库窗口按各自当前的可见性切换呈现方式。
    func observeSidebarPresentation() {
        sidebarPresentationObservation = NotificationCenter.default.addObserver(
            forName: UserDefaults.didChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            // 偏好也可能由后台任务写入，容器迁移统一在主线程执行。
            MainActor.assumeIsolated { self?.applySidebarPresentation() }
        }
    }

    /// 建立固定与悬浮模式共用的显隐按钮，由窗口校验可用性。
    func makeSidebarToggleItem() -> NSToolbarItem {
        let item = RepositoryToolbar.actionItem(RepositoryToolbar.sidebarToggle)
        item.paletteLabel = AppLocalization.text("sidebar.menu")
        item.image = RepositoryToolbar.image(
            NSImage(systemSymbolName: "sidebar.left", accessibilityDescription: item.paletteLabel)
        )
        item.target = self
        item.action = #selector(toggleSidebarVisibility)
        item.visibilityPriority = .user
        item.view = SidebarToggleButton(
            shown: isSidebarShown,
            bordered: true,
            target: self,
            action: #selector(toggleSidebarVisibility)
        )
        return item
    }

    /// 显隐按钮的名称与无障碍展开状态同步当前窗口，不受呈现方式影响。
    func updateSidebarToggle() {
        guard let item = window?.toolbar?.items.first(where: { $0.itemIdentifier == RepositoryToolbar.sidebarToggle }) else {
            return
        }

        let title = AppLocalization.text(isSidebarShown ? "menu.hideSidebar" : "menu.showSidebar")
        item.label = title
        item.toolTip = title
        item.isNavigational = !showsManager && (overlayContent != nil || !isSidebarShown)
        (item.view as? SidebarToggleButton)?.update(shown: isSidebarShown)
    }

    /// 拆下侧边栏再交给新容器，避免分栏拆除时覆盖原有尺寸记录。
    func detachRepositorySidebar() {
        guard let sidebar = sidebarController else {
            return
        }

        if
            let split = sidebar.parent as? NSSplitViewController,
            let item = split.splitViewItems.first(where: { $0.viewController === sidebar })
        {
            split.splitView.autosaveName = nil
            split.removeSplitViewItem(item)
        } else {
            sidebar.view.removeFromSuperview()
            sidebar.removeFromParent()
        }
    }

    /// 在常规版式中保留当前主视图与侧边栏显隐，按最新偏好更换布局容器。
    func applySidebarPresentation() {
        guard
            !showsManager, session.repository != nil, layout == .regular,
            hasRepositoryContent,
            (overlayContent != nil) != (SidebarPresentation.current(in: sidebarDefaults) == .floating),
            let detail = overlayContent?.detail ?? outerSplit?.splitViewItems.last?.viewController
        else {
            return
        }

        let shown = isSidebarShown
        let responder = currentFocusedView
        let selection = (window?.firstResponder as? NSTextView)?.selectedRanges

        regularSidebarShown = shown
        rememberRegularSplitWidths()
        isArrangingSplits = true
        defer { isArrangingSplits = false }

        // 迁出的主视图回到固定分栏后恢复辅助功能访问。
        overlayContent?.restoresFocus = false
        setCompactSidebarShown(false)
        overlayContent?.restoresFocus = true

        // 主视图直接迁移，保留列表、输入框与它们的焦点身份。
        if let split = detail.parent as? NSSplitViewController, let item = split.splitViewItems.last {
            split.splitView.autosaveName = nil
            split.removeSplitViewItem(item)
        } else {
            detail.view.removeFromSuperview()
            detail.removeFromParent()
        }

        installRepositoryContent(detail: detail)

        // 仍在新容器中的控件接回焦点。编辑器在迁移时重建之后，恢复原选区。
        if responder !== currentFocusedView || responder == nil {
            if
                let responder,
                responder.window === window,
                !responder.isHiddenOrHasHiddenAncestor,
                window?.makeFirstResponder(responder) ?? false,
                currentFocusedView === responder
            {
                if let selection, let editor = window?.firstResponder as? NSTextView {
                    editor.selectedRanges = selection
                }
            } else if overlayContent == nil {
                focusPrimaryContent()
            }
        }

        if overlayContent != nil {
            setCompactSidebarShown(shown)
        }

        settleRegularSplitWidths()
        updateToolbarItems(refreshSearch: false)
    }
}
