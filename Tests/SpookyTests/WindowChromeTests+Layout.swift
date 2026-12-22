import AppKit
import Foundation
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Layout

extension WindowChromeTests {
    /// 同一个仓库窗口依次核对：收窄后换成极窄版式，列表与详情上下排列，工具栏的仓库管理与 Clone 排到标题之前，
    /// 换主视图时视图导航留着；拉宽后回到常规版式，分栏随窗口变宽回到收窄前的宽度；
    /// 来回切换时所在的视图、选中的文件与提交草稿都不变；换成仓库管理后，被换下的外层分栏不再保存分栏记录。
    @Test("极窄版式的切换、工具栏、视图导航与分栏宽度的恢复")
    func narrowLayout() async throws {
        await StandardPreferences.acquire()
        defer { StandardPreferences.release() }

        // 外层分栏的位置记在所有仓库窗口共用的标准偏好里，测试结束时还原
        let framesKey = RepositoryWindowController.splitFramesKey(RepositoryWindowController.repositorySplitName)
        let savedFrames = UserDefaults.standard.object(forKey: framesKey)
        defer { UserDefaults.standard.set(savedFrames, forKey: framesKey) }

        let fixture = try await NavigationTests.makeWindow(isolatesToolbar: true)
        defer { fixture.close() }

        let controller = fixture.controller
        let session = controller.session
        let window = try #require(controller.window)

        /// 窗口排版后，外层分栏与当前内层分栏首栏的宽度。
        func firstWidths() -> [CGFloat?] {
            window.layoutIfNeeded()

            return [controller.outerSplit, controller.innerSplit].map {
                $0?.splitViewItems.first?.viewController.view.frame.width
            }
        }

        /// 当前主视图的列表与详情是否上下排列。
        func isStacked() throws -> Bool {
            try !#require(controller.innerSplit).splitView.isVertical
        }

        // 窗口尺寸记在所有仓库窗口共用的标准偏好里；本窗口不再保存，别的测试的窗口不会恢复成收窄后的宽度
        window.setFrameAutosaveName("")
        window.setContentSize(NSSize(width: 1200, height: 700))

        // 常规版式：选中一个改动的文件，写下草稿，定好侧边栏与文件列表的宽度
        try "changed\n".write(to: fixture.directory.appending(path: "a.txt"), atomically: true, encoding: .utf8)
        session.refresh(full: true)
        await session.waitForRefresh()

        let entry = try #require(session.status?.entries.first)
        let row = StatusRowID(path: entry.path, kind: entry.kind)

        controller.showWorkingCopy()
        session.selectedIDs = [row]
        session.commitSubject = "draft"

        try #require(controller.outerSplit).splitView.setPosition(400, ofDividerAt: 0)
        try #require(controller.innerSplit).splitView.setPosition(400, ofDividerAt: 0)

        #expect(controller.layout == .regular)
        #expect(try !isStacked())
        #expect(firstWidths() == [400, 400])

        // 收到最窄：侧边栏换成视图导航，列表与详情上下排列，跟随内层分栏的分隔符隐藏
        window.setContentSize(NSSize(width: RepositoryWindowLayout.narrowMinimumWidth, height: 700))

        let content = try #require(controller.overlayContent)

        #expect(controller.layout == .narrow)
        #expect(window.contentViewController === content)
        #expect(controller.outerSplit == nil)
        #expect(try isStacked())
        #expect(Self.item(RepositoryToolbar.detailSeparator, in: controller)?.isHidden ?? true)
        #expect(session.activeView == .workingCopy)
        #expect(session.selectedIDs == [row])
        #expect(session.commitSubject == "draft")

        try Self.expectNarrowToolbar(in: controller)
        try Self.expectNarrowSidebarToggle(in: controller)

        // 极窄版式里换主视图只替换下面的一块，盖在上面的侧边栏留着；单栏视图没有内层分栏
        controller.setCompactSidebarShown(true)
        controller.showHistory()
        #expect(controller.overlayContent === content)
        #expect(content.showsSidebar)
        #expect(try isStacked())

        // 点按遮罩收起侧边栏
        content.onDismissSidebar?()
        #expect(!content.showsSidebar)
        #expect(!controller.compactNavigation.showsSidebar)

        controller.showStashes()
        #expect(controller.overlayContent === content)
        #expect(try isStacked())

        controller.showRepositorySettings()
        #expect(controller.overlayContent === content)
        #expect(controller.innerSplit == nil)

        // 拉宽到刚过界线：回到常规版式，侧边栏先回到收窄前的宽度，文件列表还放不下
        controller.showWorkingCopy()
        window.setContentSize(NSSize(width: 840, height: 700))

        #expect(controller.layout == .regular)
        #expect(controller.overlayContent == nil)
        #expect(try !isStacked())
        #expect(try !#require(Self.item(RepositoryToolbar.sidebarToggle, in: controller)).isHidden)

        // 仓库管理与 Clone 回到侧边栏上方
        #expect(try !#require(Self.item(RepositoryToolbar.repositories, in: controller)).isNavigational)
        #expect(try !#require(Self.item(RepositoryToolbar.clone, in: controller)).isNavigational)

        let squeezed = firstWidths()
        #expect(squeezed.first == 400)
        #expect((squeezed.last ?? 0) ?? 0 < 400)

        // 再拉宽：文件列表也回到收窄前的宽度
        window.setContentSize(NSSize(width: 1200, height: 700))

        #expect(firstWidths() == [400, 400])
        #expect(session.activeView == .workingCopy)
        #expect(session.selectedIDs == [row])
        #expect(session.commitSubject == "draft")

        try Self.expectToolbarStableDuringResize(controller, window: window)

        // 常规版式下收起与展开侧边栏，并同步更新 View 菜单标题
        try await Self.expectRegularSidebarToggle(in: controller)

        // 换成仓库管理，被换下的仓库视图外层分栏不再保存分栏记录
        try Self.expectRepositorySplitReleased(in: controller)
    }

}

// MARK: - Helpers

extension WindowChromeTests {
    /// 收到最窄的极窄版式工具栏：仓库管理与 Clone 随后退 / 前进排在标题之前，仓库管理、后退 / 前进与搜索框仍在工具栏上；
    /// 标题之后的其余各项排不下时都进溢出菜单，Fetch | Pull | Push 在其中最后才进。
    private static func expectNarrowToolbar(in controller: RepositoryWindowController) throws {
        let window = try #require(controller.window)
        window.layoutIfNeeded()

        let visible = Set(window.toolbar?.visibleItems?.map(\.itemIdentifier) ?? [])

        /// 一项的可见优先级。
        func priority(_ identifier: NSToolbarItem.Identifier) throws -> Int {
            try #require(item(identifier, in: controller)).visibilityPriority.rawValue
        }

        let sync = try priority(RepositoryToolbar.sync)

        let others = try [
            RepositoryToolbar.finder,
            RepositoryToolbar.terminal,
            RepositoryToolbar.forcePush,
            RepositoryToolbar.stashes,
            RepositoryToolbar.createBranch,
            RepositoryToolbar.refresh,
        ].map(priority)

        #expect(try #require(item(RepositoryToolbar.repositories, in: controller)).isNavigational)
        #expect(try #require(item(RepositoryToolbar.clone, in: controller)).isNavigational)
        #expect(
            visible.isSuperset(of: [
                RepositoryToolbar.repositories,
                RepositoryToolbar.navigation,
                RepositoryToolbar.search,
            ])
        )
        #expect(others.allSatisfy { $0 < sync })
    }

    /// 常规版式的仓库视图换成仓库管理：被换下的外层分栏不再带共用的 autosave 名称，不会再写所有仓库窗口共用的分栏记录。
    private static func expectRepositorySplitReleased(in controller: RepositoryWindowController) throws {
        let repositorySplit = try #require(controller.outerSplit)

        controller.showRepositories()

        #expect(controller.showsManager)
        #expect(repositorySplit.splitView.autosaveName == nil)
    }

    /// 常规版式显示收起侧边栏按钮，经动作收起与展开侧边栏时 View 菜单项标题随状态切换。
    private static func expectRegularSidebarToggle(in controller: RepositoryWindowController) async throws {
        let toggle = try #require(Self.item(RepositoryToolbar.sidebarToggle, in: controller))
        let window = try #require(controller.window)
        let outer = try #require(controller.outerSplit)
        let inner = try #require(controller.innerSplit)
        let menuItem = NSMenuItem(
            title: "",
            action: #selector(RepositoryWindowController.toggleSidebarVisibility),
            keyEquivalent: ""
        )

        #expect(!toggle.isHidden)
        #expect(controller.validateUserInterfaceItem(menuItem))
        #expect(menuItem.title == AppLocalization.text("menu.hideSidebar"))

        // 收起侧边栏后，菜单项保持可用并切换为显示侧边栏
        controller.toggleSidebarVisibility()
        await until { controller.outerSplit?.splitViewItems.first?.isCollapsed ?? false }

        let detailSeparator = try #require(
            Self.item(RepositoryToolbar.detailSeparator, in: controller) as? NSTrackingSeparatorToolbarItem
        )

        #expect(controller.validateUserInterfaceItem(menuItem))
        #expect(menuItem.title == AppLocalization.text("menu.showSidebar"))
        #expect(detailSeparator.isHidden)
        #expect(detailSeparator.splitView === outer.splitView)
        #expect(detailSeparator.dividerIndex == 1)

        try Self.expectHiddenSeparatorStable(detailSeparator, duringResizeOf: inner, in: window)

        // 再次调用恢复展开，复用原分栏和当前编辑控件，并恢复对内层第一条分隔线的跟踪。
        controller.toggleSidebarVisibility()
        await until { !(controller.outerSplit?.splitViewItems.first?.isCollapsed ?? true) }

        #expect(controller.validateUserInterfaceItem(menuItem))
        #expect(menuItem.title == AppLocalization.text("menu.hideSidebar"))

        window.contentView?.layoutSubtreeIfNeeded()

        #expect(controller.innerSplit === inner)
        #expect(!detailSeparator.isHidden)
        #expect(detailSeparator.splitView === inner.splitView)
        #expect(detailSeparator.dividerIndex == 0)
        #expect(controller.workingCopySplit === inner)

        try Self.expectToolbarStableWithNarrowDetail(
            controller,
            window: window,
            split: inner,
            separator: detailSeparator
        )

        // 切到悬浮时先解开内层跟踪，即使保留展开状态也不让标题栏跟着悬浮容器里的分栏。
        controller.sidebarDefaults.set(SidebarPresentation.floating.rawValue, forKey: SidebarPresentation.key)
        controller.applySidebarPresentation()
        #expect(controller.overlayContent != nil)
        #expect(controller.isSidebarShown)
        #expect(detailSeparator.isHidden)
        #expect(detailSeparator.splitView === outer.splitView)

        controller.setSidebarShown(false)
        try Self.expectHiddenSeparatorStable(detailSeparator, duringResizeOf: inner, in: window)

        controller.sidebarDefaults.set(SidebarPresentation.fixed.rawValue, forKey: SidebarPresentation.key)
        controller.applySidebarPresentation()
        controller.setSidebarShown(true)

        // 历史视图往返也保留内层分栏并恢复跟踪。
        controller.showHistory()
        let historyInner = try #require(controller.innerSplit)
        controller.toggleSidebarVisibility()
        await until { controller.outerSplit?.splitViewItems.first?.isCollapsed ?? false }
        controller.toggleSidebarVisibility()
        await until { !(controller.outerSplit?.splitViewItems.first?.isCollapsed ?? true) }

        window.contentView?.layoutSubtreeIfNeeded()

        let historySeparator = try #require(
            Self.item(RepositoryToolbar.detailSeparator, in: controller) as? NSTrackingSeparatorToolbarItem
        )

        #expect(!historySeparator.isHidden)
        #expect(historySeparator.splitView === historyInner.splitView)
        #expect(controller.historySplit === historyInner)
    }

    /// 内层连续改变尺寸，隐藏的分隔符仍停在原目标，工具栏收不到重复的显隐写入。
    private static func expectHiddenSeparatorStable(
        _ separator: NSTrackingSeparatorToolbarItem,
        duringResizeOf inner: NSSplitViewController,
        in window: NSWindow
    ) throws {
        let tracked = separator.splitView
        let divider = separator.dividerIndex
        let writes = Mutex(0)
        let observation = separator.observe(\.isHidden) { _, _ in
            writes.withLock { $0 += 1 }
        }
        defer { observation.invalidate() }

        let width = inner.splitView.bounds.width

        for fraction in [0.4, 0.6, 0.5, 0.65] {
            inner.splitView.setPosition(width * fraction, ofDividerAt: 0)
            window.layoutIfNeeded()
        }

        #expect(separator.isHidden)
        #expect(separator.splitView === tracked)
        #expect(separator.dividerIndex == divider)
        #expect(writes.withLock { $0 } == 0)
    }

    /// 极窄版式隐藏工具栏收起侧边栏按钮，经动作切换浮层侧边栏时菜单项标题随之变化。
    private static func expectNarrowSidebarToggle(in controller: RepositoryWindowController) throws {
        let toggle = try #require(Self.item(RepositoryToolbar.sidebarToggle, in: controller))
        let menuItem = NSMenuItem(
            title: "",
            action: #selector(RepositoryWindowController.toggleSidebarVisibility),
            keyEquivalent: ""
        )

        #expect(toggle.isHidden)
        #expect(!controller.compactNavigation.showsSidebar)
        #expect(controller.validateUserInterfaceItem(menuItem))
        #expect(menuItem.title == AppLocalization.text("menu.showSidebar"))

        // 显示浮层侧边栏后，菜单项标题切换为隐藏侧边栏
        controller.toggleSidebarVisibility()

        #expect(controller.compactNavigation.showsSidebar)
        #expect(controller.validateUserInterfaceItem(menuItem))
        #expect(menuItem.title == AppLocalization.text("menu.hideSidebar"))

        // 再次调用关闭浮层侧边栏，标题回到显示侧边栏
        controller.toggleSidebarVisibility()

        #expect(!controller.compactNavigation.showsSidebar)
        #expect(controller.validateUserInterfaceItem(menuItem))
        #expect(menuItem.title == AppLocalization.text("menu.showSidebar"))
    }

    /// 固定窗口宽度拖窄详情区时，工具栏按钮的显示与优先级保持稳定。
    private static func expectToolbarStableWithNarrowDetail(
        _ controller: RepositoryWindowController,
        window: NSWindow,
        split: NSSplitViewController,
        separator: NSTrackingSeparatorToolbarItem
    ) throws {
        let identifiers = [RepositoryToolbar.sync, RepositoryToolbar.finder, RepositoryToolbar.terminal]
        let states = identifiers.compactMap { identifier in
            Self.item(identifier, in: controller).map {
                "\($0.isHidden)-\($0.visibilityPriority.rawValue)"
            }
        }
        let dividerPosition = split.splitView.bounds.width - 180

        split.splitView.setPosition(dividerPosition, ofDividerAt: 0)
        window.layoutIfNeeded()

        let detailWidth = split.splitViewItems.last?.viewController.view.frame.width ?? 0

        #expect(detailWidth < 200)

        #expect(try #require(Self.item(RepositoryToolbar.detailSeparator, in: controller)).isHidden)
        #expect(separator.splitView === split.splitView)
        #expect(separator.dividerIndex == 0)
        #expect(states == identifiers.compactMap { identifier in
            Self.item(identifier, in: controller).map {
                "\($0.isHidden)-\($0.visibilityPriority.rawValue)"
            }
        })

        split.splitView.setPosition(150, ofDividerAt: 0)
        window.layoutIfNeeded()

        #expect(!separator.isHidden)

        split.splitView.setPosition(dividerPosition, ofDividerAt: 0)
        window.layoutIfNeeded()

        #expect(separator.isHidden)

        split.splitView.setPosition(150, ofDividerAt: 0)
        window.layoutIfNeeded()

        #expect(!separator.isHidden)
    }

    /// 外窗宽度来回越过版式边界时，工具栏按钮状态不受布局轮次影响。
    private static func expectToolbarStableDuringResize(
        _ controller: RepositoryWindowController,
        window: NSWindow
    ) throws {
        let identifiers = [RepositoryToolbar.sync, RepositoryToolbar.finder, RepositoryToolbar.terminal]

        for width in [840.0, 819.0, 840.0, 819.0, 1200.0] {
            window.setContentSize(NSSize(width: width, height: 700))
            window.layoutIfNeeded()

            let separator = try #require(Self.item(RepositoryToolbar.detailSeparator, in: controller))

            if controller.showsNarrowLayout {
                #expect(separator.isHidden)
            }

            let states = identifiers.compactMap { identifier in
                Self.item(identifier, in: controller).map {
                    "\($0.isHidden)-\($0.visibilityPriority.rawValue)"
                }
            }

            window.layoutIfNeeded()

            #expect(states == identifiers.compactMap { identifier in
                Self.item(identifier, in: controller).map {
                    "\($0.isHidden)-\($0.visibilityPriority.rawValue)"
                }
            })
        }
    }

}
