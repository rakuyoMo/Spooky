import AppKit
import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Toolbar

extension WindowChromeTests {
    /// 工具栏搜索结束编辑时交出焦点，当前搜索词仍用于过滤。
    @Test("Esc 退出工具栏搜索并保留搜索词")
    func escapeEndsToolbarSearch() async throws {
        let fixture = try await NavigationTests.makeWindow(isolatesToolbar: true)
        defer { fixture.close() }

        let controller = fixture.controller
        let window = try #require(controller.window)
        let toolbar = try #require(window.toolbar)
        let item = try #require(Self.item(RepositoryToolbar.search, in: controller) as? NSSearchToolbarItem)
        let search = item.searchField

        // 单独给搜索框留出空间，在后台窗口里直接设置第一响应者。
        for index in toolbar.items.indices.reversed() where toolbar.items[index] !== item {
            toolbar.removeItem(at: index)
        }

        window.contentView?.superview?.layoutSubtreeIfNeeded()
        try #require(search.window === window)

        search.stringValue = "a.txt"
        search.sendAction(search.action, to: search.target)

        try #require(window.makeFirstResponder(search))
        let editor = try #require(search.currentEditor())
        try #require(window.firstResponder === editor)

        // 让窗口把 Esc 交给当前的工具栏搜索框处理。
        try RepositoryFocusTests.press(keyCode: 53, function: 0x1B, in: window)

        #expect(window.firstResponder !== editor)
        #expect(search.stringValue == "a.txt")
        #expect(controller.session.searchText == "a.txt")
    }

    /// 核对默认排布中 `navigation` 后仅有 1 个伸缩空白，以及旧版自动保存配置的迁移规则。
    @Test("默认工具栏排布与旧版自动保存配置的迁移")
    func defaultItemsAndConfigurationMigration() async throws {
        await StandardPreferences.acquire()
        defer { StandardPreferences.release() }

        let items = RepositoryToolbar.defaultItems
        let navigationIndex = try #require(items.firstIndex(of: RepositoryToolbar.navigation))
        let trailing = Array(items.dropFirst(navigationIndex + 1))

        #expect(!items.contains(NSToolbarItem.Identifier("detailSeparator")))
        #expect(trailing.first == .flexibleSpace)
        #expect(trailing.count { $0 == .flexibleSpace } == 1)
        #expect(trailing.count { $0 == .space } == 4)

        let fixture = try await NavigationTests.makeCoordinator()
        defer { fixture.close() }

        let legacyDefaultRaw = Self.legacyDefaultToolbarRawValues

        Self.expectLegacyDefaultMigration(
            coordinator: fixture.coordinator,
            legacyDefaultRaw: legacyDefaultRaw
        )
        try Self.expectCustomConfigurationMigration(
            coordinator: fixture.coordinator,
            legacyDefaultRaw: legacyDefaultRaw
        )
    }

    /// 核对三栏与两栏下右侧工具栏始终紧凑贴右、搜索框按可用空间自动展开 / 收起（含 `focusSearch()` 与 `Esc`），
    /// 以及与内层详情区宽度无关。
    @Test("三栏与两栏工具栏贴右、搜索框自适应与详情宽度无关")
    func rightAlignedGroupsAdaptiveSearchAndDetailWidthIndependence() async throws {
        await StandardPreferences.acquire()
        defer { StandardPreferences.release() }

        let outerKey = RepositoryWindowController.splitFramesKey(RepositoryWindowController.repositorySplitName)
        let workingCopyKey = RepositoryWindowController.splitFramesKey("Spooky.WorkingCopy")
        let savedOuter = UserDefaults.standard.object(forKey: outerKey)
        let savedWorkingCopy = UserDefaults.standard.object(forKey: workingCopyKey)
        let savedHidesTitle = UserDefaults.standard.object(forKey: RepositoryWindowController.hidesTitleKey)
        let savedDiffView = UserDefaults.standard.object(forKey: DiffViewMode.preferenceKey)

        defer {
            UserDefaults.standard.set(savedOuter, forKey: outerKey)
            UserDefaults.standard.set(savedWorkingCopy, forKey: workingCopyKey)
            UserDefaults.standard.set(savedHidesTitle, forKey: RepositoryWindowController.hidesTitleKey)
            UserDefaults.standard.set(savedDiffView, forKey: DiffViewMode.preferenceKey)
        }

        let fixture = try await NavigationTests.makeWindow(commits: ["a", "b"], isolatesToolbar: true)
        defer { fixture.close() }

        let controller = fixture.controller
        let window = try #require(controller.window)

        window.setFrameAutosaveName("")
        controller.showWorkingCopy()

        // 1. 三栏（固定侧边栏展开，宽度 260 pt）
        try #require(controller.outerSplit).splitView.setPosition(260, ofDividerAt: 0)
        try Self.expectRightAlignedToolbar(in: controller, window: window)
        try await Self.expectAdaptiveSearch(in: controller, window: window, wideWidth: 1500, narrowWidth: 1000)
        try Self.expectInnerDetailWidthDoesNotAffectToolbar(in: controller, window: window, width: 1400)

        // 2. 两栏（固定侧边栏收起）
        controller.setSidebarShown(false)
        try Self.expectRightAlignedToolbar(in: controller, window: window)
        try await Self.expectAdaptiveSearch(in: controller, window: window, wideWidth: 1300, narrowWidth: 900)
        try Self.expectInnerDetailWidthDoesNotAffectToolbar(in: controller, window: window, width: 1400)

        // 3. 两栏悬浮侧边栏
        controller.sidebarDefaults.set(SidebarPresentation.floating.rawValue, forKey: SidebarPresentation.key)
        controller.applySidebarPresentation()
        controller.setSidebarShown(false)
        try Self.expectRightAlignedToolbar(in: controller, window: window)
        try await Self.expectAdaptiveSearch(in: controller, window: window, wideWidth: 1300, narrowWidth: 900)
        try Self.expectInnerDetailWidthDoesNotAffectToolbar(in: controller, window: window, width: 1400)

        // 4. 两栏单详情视图（仓库设置）
        controller.showRepositorySettings()
        try Self.expectRightAlignedToolbar(in: controller, window: window)
        try await Self.expectAdaptiveSearch(in: controller, window: window, wideWidth: 1300, narrowWidth: 900)

        // 5. 两栏 Diff（sideBySide）
        UserDefaults.standard.set(DiffViewMode.sideBySide.rawValue, forKey: DiffViewMode.preferenceKey)
        controller.showWorkingCopy()
        try Self.expectRightAlignedToolbar(in: controller, window: window)
        try Self.expectInnerDetailWidthDoesNotAffectToolbar(in: controller, window: window, width: 1400)
    }

}

// MARK: - Helpers

extension WindowChromeTests {
    /// 工具栏在固定宽度下的快照：可见项标识顺序、各可见项的窗口坐标，以及搜索框宽度。
    struct ToolbarLayoutSnapshot: Equatable {
        /// 可见工具栏项的标识顺序。
        let visibleIdentifiers: [NSToolbarItem.Identifier]

        /// 各可见按钮与控件项在窗口坐标系下的位置。
        let itemFrames: [NSRect]

        /// 工具栏搜索框的当前宽度。
        let searchWidth: CGFloat
    }

    /// 旧版默认工具栏排布的标识列表（含 `.toggleSidebar`、`detailSeparator` 与右侧 4 个 `.flexibleSpace`）。
    private static var legacyDefaultToolbarRawValues: [String] {
        [
            NSToolbarItem.Identifier.toggleSidebar,
            .flexibleSpace,
            RepositoryToolbar.repositories,
            RepositoryToolbar.clone,
            RepositoryToolbar.sidebarSeparator,
            NSToolbarItem.Identifier("detailSeparator"),
            RepositoryToolbar.parentRepository,
            RepositoryToolbar.navigation,
            .flexibleSpace,
            RepositoryToolbar.finder,
            RepositoryToolbar.terminal,
            .flexibleSpace,
            RepositoryToolbar.host,
            RepositoryToolbar.sync,
            RepositoryToolbar.forcePush,
            .flexibleSpace,
            RepositoryToolbar.stashes,
            .flexibleSpace,
            RepositoryToolbar.createBranch,
            RepositoryToolbar.refresh,
            .flexibleSpace,
            RepositoryToolbar.search,
        ].map(\.rawValue)
    }

    /// 采集当前窗口下工具栏的布局快照，用于断言两轮排版完全一致。
    static func toolbarLayoutSnapshot(
        in controller: RepositoryWindowController,
        window: NSWindow
    ) throws -> ToolbarLayoutSnapshot {
        let toolbar = try #require(window.toolbar)
        let search = try #require(controller.searchField)
        let visibleItems = toolbar.visibleItems ?? []

        let visibleIdentifiers = visibleItems.map(\.itemIdentifier)
        let frames = visibleItems.compactMap { Self.itemFrame($0, in: controller) }

        return ToolbarLayoutSnapshot(
            visibleIdentifiers: visibleIdentifiers,
            itemFrames: frames,
            searchWidth: search.frame.width
        )
    }

    /// 同步排版后核对宽窗口下无论标题显隐如何，右侧五组工具栏项始终紧凑排列并贴靠窗口右缘。
    private static func expectRightAlignedToolbar(
        in controller: RepositoryWindowController,
        window: NSWindow
    ) throws {
        let rightIdentifiers: [NSToolbarItem.Identifier] = [
            RepositoryToolbar.finder,
            RepositoryToolbar.terminal,
            RepositoryToolbar.sync,
            RepositoryToolbar.forcePush,
            RepositoryToolbar.stashes,
            RepositoryToolbar.createBranch,
            RepositoryToolbar.refresh,
            RepositoryToolbar.search,
        ]

        let savedVisibility = window.titleVisibility
        defer { window.titleVisibility = savedVisibility }

        for visibility in [NSWindow.TitleVisibility.visible, .hidden] {
            window.titleVisibility = visibility
            window.setContentSize(NSSize(width: 1600, height: 700))
            window.layoutIfNeeded()
            window.contentView?.superview?.layoutSubtreeIfNeeded()

            let frames = try rightIdentifiers.map { identifier in
                let toolbarItem = try #require(Self.item(identifier, in: controller))
                return try #require(Self.itemFrame(toolbarItem, in: controller))
            }

            // 相邻右侧项紧凑排列，间距不超过 32 pt
            for (previous, current) in zip(frames, frames.dropFirst()) {
                let gap = current.minX - previous.maxX
                #expect(gap >= 0 && gap <= 32)
            }

            // 最右侧搜索框紧贴窗口右缘，而最左侧 Finder 与左侧导航之间留有明显空白
            let searchFrame = try #require(frames.last)
            let finderFrame = try #require(frames.first)
            let navItem = try #require(Self.item(RepositoryToolbar.navigation, in: controller))
            let navFrame = try #require(Self.itemFrame(navItem, in: controller))

            #expect(window.frame.width - searchFrame.maxX <= 32)
            #expect(finderFrame.minX - navFrame.maxX > 100)
        }
    }

    /// 同步排版后核对搜索框按可用空间自动展开与收起，以及收起态下 `focusSearch()` 与 `Esc` 的交互。
    private static func expectAdaptiveSearch(
        in controller: RepositoryWindowController,
        window: NSWindow,
        wideWidth: CGFloat,
        narrowWidth: CGFloat
    ) async throws {
        let toolbar = try #require(window.toolbar)
        let search = try #require(controller.searchField)

        // 可用空间充足时自动展开为搜索框
        window.setContentSize(NSSize(width: wideWidth, height: 700))
        window.layoutIfNeeded()
        window.contentView?.superview?.layoutSubtreeIfNeeded()

        #expect(search.frame.width > 100)

        // 可用空间紧凑时仍在可见项中并自动收起为搜索按钮
        window.setContentSize(NSSize(width: narrowWidth, height: 700))
        window.layoutIfNeeded()
        window.contentView?.superview?.layoutSubtreeIfNeeded()

        let visible = toolbar.visibleItems?.map(\.itemIdentifier) ?? []
        #expect(visible.contains(RepositoryToolbar.search))
        #expect(search.frame.width < 80)

        guard controller.isSearchEnabled else {
            return
        }

        // 收起态下触发 focusSearch() 展开搜索框并聚焦编辑器
        controller.focusSearch()

        await until {
            window.layoutIfNeeded()
            window.contentView?.superview?.layoutSubtreeIfNeeded()
            return search.frame.width > 100 && search.currentEditor() != nil
        }

        let editor = try #require(search.currentEditor())
        #expect(search.frame.width > 100)
        #expect(window.firstResponder === editor)

        // 搜索词为空时按 Esc 结束编辑并回到收起状态
        search.stringValue = ""
        try RepositoryFocusTests.press(keyCode: 53, function: 0x1B, in: window)

        await until {
            window.layoutIfNeeded()
            window.contentView?.superview?.layoutSubtreeIfNeeded()
            return search.frame.width < 80
        }

        #expect(window.firstResponder !== editor)
        #expect(search.frame.width < 80)
    }

    /// 在指定窗口宽度下拖窄与拖宽内层详情区，验证工具栏各项位置与搜索框宽度完全不变。
    private static func expectInnerDetailWidthDoesNotAffectToolbar(
        in controller: RepositoryWindowController,
        window: NSWindow,
        width: CGFloat
    ) throws {
        let split = try #require(controller.innerSplit)

        window.setContentSize(NSSize(width: width, height: 700))
        split.splitView.setPosition(150, ofDividerAt: 0)
        window.layoutIfNeeded()
        window.contentView?.superview?.layoutSubtreeIfNeeded()

        let wideSnapshot = try toolbarLayoutSnapshot(in: controller, window: window)

        split.splitView.setPosition(split.splitView.bounds.width - 180, ofDividerAt: 0)
        window.layoutIfNeeded()
        window.contentView?.superview?.layoutSubtreeIfNeeded()

        let narrowSnapshot = try toolbarLayoutSnapshot(in: controller, window: window)
        #expect(narrowSnapshot == wideSnapshot)
    }

    /// 返回工具栏可见项在窗口坐标系下的位置；优先读取自带视图，其余通过标题栏控件的动作、分段标签或提示匹配。
    static func itemFrame(
        _ item: NSToolbarItem,
        in controller: RepositoryWindowController
    ) -> NSRect? {
        guard let window = controller.window else {
            return nil
        }

        if let view = item.view {
            return view.convert(view.bounds, to: nil)
        }

        guard let root = window.contentView?.superview else {
            return nil
        }

        let controls = collectToolbarControls(in: root, excluding: window.contentView)

        if let group = item as? NSToolbarItemGroup {
            return groupFrame(group, in: controls)
        }

        let frames = controls
            .filter { control in
                if let action = item.action, control.action == action {
                    return true
                }

                if let tip = item.toolTip, !tip.isEmpty, control.toolTip == tip {
                    return true
                }

                return false
            }
            .map { $0.convert($0.bounds, to: nil) }

        guard !frames.isEmpty else {
            return nil
        }

        return frames.reduce(NSRect.null) { $0.union($1) }
    }

    /// 定位工具栏分段组在窗口坐标系下的外接矩形，兼容分段控件与展开后的独立按钮。
    private static func groupFrame(
        _ group: NSToolbarItemGroup,
        in controls: [NSControl]
    ) -> NSRect? {
        let labels = group.subitems.map(\.label)
        let tips = group.subitems.compactMap(\.toolTip).filter { !$0.isEmpty }
        let actions = group.subitems.compactMap(\.action)

        if
            let segmented = controls
                .compactMap({ $0 as? NSSegmentedControl })
                .first(where: { Self.matchesSegmentedControl($0, group: group, labels: labels, tips: tips) })
        {
            return segmented.convert(segmented.bounds, to: nil)
        }

        let frames = controls
            .filter { control in
                if let action = control.action, actions.contains(action) {
                    return true
                }

                if let tip = control.toolTip, !tip.isEmpty, tips.contains(tip) {
                    return true
                }

                if let title = control.accessibilityTitle(), !title.isEmpty {
                    return labels.contains(title)
                }

                return false
            }
            .map { $0.convert($0.bounds, to: nil) }

        guard !frames.isEmpty else {
            return nil
        }

        return frames.reduce(NSRect.null) { $0.union($1) }
    }

    /// 核对分段控件是否与指定的工具栏分段组对应。
    private static func matchesSegmentedControl(
        _ segmented: NSSegmentedControl,
        group: NSToolbarItemGroup,
        labels: [String],
        tips: [String]
    ) -> Bool {
        guard segmented.segmentCount == group.subitems.count else {
            return false
        }

        let segmentLabels = (0 ..< segmented.segmentCount).map { segmented.label(forSegment: $0) ?? "" }

        if segmentLabels == labels {
            return true
        }

        let segmentTips = (0 ..< segmented.segmentCount).compactMap { segmented.toolTip(forSegment: $0) }
        return !tips.isEmpty && segmentTips == tips
    }

    /// 验证旧版默认配置在初始化窗口后自动迁移到新版紧凑贴右排布。
    private static func expectLegacyDefaultMigration(
        coordinator: SpookyApplicationController,
        legacyDefaultRaw: [String]
    ) {
        let defaultID: NSToolbar.Identifier = "spooky-toolbar-migration-default-" + UUID().uuidString
        let defaultKey = "NSToolbar Configuration " + defaultID
        defer { UserDefaults.standard.removeObject(forKey: defaultKey) }

        UserDefaults.standard.set(
            [
                "TB Item Identifiers": legacyDefaultRaw,
                "TB Default Item Identifiers": legacyDefaultRaw,
            ],
            forKey: defaultKey
        )

        let controller = RepositoryWindowController(
            coordinator: coordinator,
            toolbarIdentifier: defaultID
        )
        defer {
            controller.session.close()
            controller.window?.close()
        }

        let migratedConfig = UserDefaults.standard.dictionary(forKey: defaultKey)
        let expectedDefaultRaw = RepositoryToolbar.defaultItems.map(\.rawValue)

        // AppKit 在工具栏与默认排布一致时会清除冗余的标识数组；此处同时兼容保留与清除两种结果，
        // 并通过最终加载出的 toolbar.items 验证迁移已在加载前生效。
        if let savedItems = migratedConfig?["TB Item Identifiers"] as? [String] {
            #expect(savedItems == expectedDefaultRaw)
        }

        if let savedDefaults = migratedConfig?["TB Default Item Identifiers"] as? [String] {
            #expect(savedDefaults == expectedDefaultRaw)
        }

        #expect(controller.window?.toolbar?.items.map(\.itemIdentifier) == RepositoryToolbar.defaultItems)
    }

    /// 验证用户自定义配置在迁移时仅移除 `detailSeparator` 与替换 `.toggleSidebar`，并完整保留自定义排布。
    private static func expectCustomConfigurationMigration(
        coordinator: SpookyApplicationController,
        legacyDefaultRaw: [String]
    ) throws {
        let customID: NSToolbar.Identifier = "spooky-toolbar-migration-custom-" + UUID().uuidString
        let customKey = "NSToolbar Configuration " + customID
        defer { UserDefaults.standard.removeObject(forKey: customKey) }

        let customRaw = [
            NSToolbarItem.Identifier.toggleSidebar,
            .flexibleSpace,
            RepositoryToolbar.repositories,
            RepositoryToolbar.sidebarSeparator,
            NSToolbarItem.Identifier("detailSeparator"),
            RepositoryToolbar.parentRepository,
            RepositoryToolbar.navigation,
            .flexibleSpace,
            RepositoryToolbar.quickActions,
            .space,
            RepositoryToolbar.sync,
            RepositoryToolbar.search,
        ].map(\.rawValue)

        let expectedCustomRaw = [
            RepositoryToolbar.sidebarToggle,
            .flexibleSpace,
            RepositoryToolbar.repositories,
            RepositoryToolbar.sidebarSeparator,
            RepositoryToolbar.parentRepository,
            RepositoryToolbar.navigation,
            .flexibleSpace,
            RepositoryToolbar.quickActions,
            .space,
            RepositoryToolbar.sync,
            RepositoryToolbar.search,
        ].map(\.rawValue)

        UserDefaults.standard.set(
            [
                "TB Item Identifiers": customRaw,
                "TB Default Item Identifiers": legacyDefaultRaw,
            ],
            forKey: customKey
        )

        let controller = RepositoryWindowController(
            coordinator: coordinator,
            toolbarIdentifier: customID
        )
        defer {
            controller.session.close()
            controller.window?.close()
        }

        let migratedCustom = try #require(UserDefaults.standard.dictionary(forKey: customKey))
        let expectedDefaultRaw = RepositoryToolbar.defaultItems.map(\.rawValue)

        #expect(migratedCustom["TB Item Identifiers"] as? [String] == expectedCustomRaw)

        if let savedCustomDefaults = migratedCustom["TB Default Item Identifiers"] as? [String] {
            #expect(savedCustomDefaults == expectedDefaultRaw)
        }

        #expect(
            controller.window?.toolbar?.items.map(\.itemIdentifier.rawValue) == expectedCustomRaw
        )
    }

    /// 收集标题栏区域（排除内容视图）内的原生控件，用于定位标准工具栏项的窗口坐标。
    private static func collectToolbarControls(in view: NSView, excluding contentView: NSView?) -> [NSControl] {
        guard view !== contentView else {
            return []
        }

        var result: [NSControl] = []

        if let control = view as? NSControl, !control.isHiddenOrHasHiddenAncestor {
            result.append(control)
        }

        for subview in view.subviews {
            result.append(contentsOf: collectToolbarControls(in: subview, excluding: contentView))
        }

        return result
    }

    /// 窗口工具栏里的项；不在工具栏里的按标识新建一个，与自定义面板里拖进来的相同。
    static func item(
        _ identifier: NSToolbarItem.Identifier,
        in controller: RepositoryWindowController
    ) -> NSToolbarItem? {
        guard let toolbar = controller.window?.toolbar else {
            return nil
        }

        if let item = toolbar.items.first(where: { $0.itemIdentifier == identifier }) {
            return item
        }

        return controller.toolbar(toolbar, itemForItemIdentifier: identifier, willBeInsertedIntoToolbar: true)
    }

    /// 只显示图标时的提示：标签与提示按 “<标签>: <提示>” 的格式连起来。
    static func labeledTip(_ label: String, _ tip: String) -> String {
        AppLocalization.text("toolbar.labeledTip", AppLocalization.text(label), AppLocalization.text(tip))
    }

    /// 一项的提示；分段组按段依次取出。
    static func tips(
        of identifier: NSToolbarItem.Identifier,
        in controller: RepositoryWindowController
    ) -> [String?] {
        guard let item = item(identifier, in: controller) else {
            return []
        }

        return ((item as? NSToolbarItemGroup)?.subitems ?? [item]).map(\.toolTip)
    }
}
