import AppKit
import SwiftUI

// MARK: - RepositoryToolbar

/// 仓库窗口工具栏的标识与排布；项的标识写进工具栏的自动保存配置，所有仓库窗口共用一套。
enum RepositoryToolbar {
    /// 工具栏标识：标识相同的工具栏共用一套自定义配置。
    static let identifier = NSToolbar.Identifier("Spooky.MainToolbar")

    /// 常规版式共用的侧边栏显隐按钮。
    static let sidebarToggle = NSToolbarItem.Identifier("sidebarToggle")

    /// 仓库管理的入口，显示仓库管理时呈选中状态。
    static let repositories = NSToolbarItem.Identifier("repositories")

    /// 跟随侧边栏分隔线的分隔符。
    static let sidebarSeparator = NSToolbarItem.Identifier("sidebarSeparator")

    /// 跟随内层分栏第一条分隔线的分隔符，插在侧边栏分隔符之后；只显示图标、窗口显示仓库且当前视图有内层分栏时出现。
    static let detailSeparator = NSToolbarItem.Identifier("detailSeparator")

    /// 回到父仓库；本仓库不是子模块时隐藏。
    static let parentRepository = NSToolbarItem.Identifier("parentRepository")

    /// 后退 | 前进。
    static let navigation = NSToolbarItem.Identifier("navigation")

    /// 快捷操作面板。
    static let quickActions = NSToolbarItem.Identifier("quickActions")

    /// 服务器仓库的主机前缀，本机仓库与仓库管理中隐藏。
    static let host = NSToolbarItem.Identifier("host")

    /// Fetch | Pull | Push。
    static let sync = NSToolbarItem.Identifier("sync")

    /// Sync。
    static let synchronize = NSToolbarItem.Identifier("synchronize")

    /// Merge | Rebase。
    static let merge = NSToolbarItem.Identifier("merge")

    /// Apply | Save 储藏。
    static let stashes = NSToolbarItem.Identifier("stashes")

    /// 刷新。
    static let refresh = NSToolbarItem.Identifier("refresh")

    /// 最近克隆的气泡；在工具栏里时有克隆才显示。
    static let clone = NSToolbarItem.Identifier("clone")

    /// 过滤当前视图列表的搜索框。
    static let search = NSToolbarItem.Identifier("search")

    /// 新建分支。
    static let createBranch = NSToolbarItem.Identifier("createBranch")

    /// 安全强推。
    static let forcePush = NSToolbarItem.Identifier("forcePush")

    /// 推送任意版本。
    static let pushTo = NSToolbarItem.Identifier("pushTo")

    /// 在 Finder 中显示。
    static let finder = NSToolbarItem.Identifier("finder")

    /// 在终端中打开。
    static let terminal = NSToolbarItem.Identifier("terminal")

    /// 默认排布：侧边栏上方先是收起 / 展开侧边栏，靠右是仓库管理入口与 Clone，主视图上方先是父仓库与后退 / 前进，后面五组之间各隔一段伸缩的空白：
    /// Finder 与终端，主机前缀、Fetch | Pull | Push 与安全强推，储藏，新建分支与刷新，搜索框。
    static let defaultItems: [NSToolbarItem.Identifier] = [
        Self.sidebarToggle, .flexibleSpace, repositories, clone, sidebarSeparator, parentRepository, navigation,
        .flexibleSpace, finder, terminal, .flexibleSpace, host, sync, forcePush, .flexibleSpace, stashes,
        .flexibleSpace, createBranch, refresh, .flexibleSpace, search,
    ]

    /// 自定义面板里可选的项：默认项之外另有快捷操作、Sync、Merge | Rebase 与推送任意版本，以及系统的空白。
    static let allowedItems: [NSToolbarItem.Identifier] = [
        Self.sidebarToggle, repositories, sidebarSeparator, parentRepository, navigation, quickActions, host, sync,
        synchronize, merge, stashes, refresh, clone, search, createBranch, finder, terminal, forcePush, pushTo,
        .flexibleSpace, .space,
    ]

    /// 不能移除或移动的项：侧边栏开关在常规版式的仓库视图出现，父仓库在仓库是子模块时出现，主机前缀标明服务器仓库，
    /// 跟随内层分栏的分隔符在有内层分栏时出现，不显示时都隐藏而不移除。
    static let immovableItems: Set<NSToolbarItem.Identifier> = [
        Self.sidebarToggle, parentRepository, host, detailSeparator,
    ]

    /// 创建单项动作按钮，Sequoia 显式启用边框以和旁边的分段控件对齐。
    @MainActor
    static func actionItem(_ identifier: NSToolbarItem.Identifier) -> NSToolbarItem {
        let item = NSToolbarItem(itemIdentifier: identifier)

        // Liquid Glass 会根据工具栏项自动提供底衬。
        if #unavailable(macOS 26.0) {
            item.isBordered = true
        }

        return item
    }

    /// Sequoia 的工具栏与自定义面板用同一尺寸的模板图。新版系统自行排版原始图标。
    @MainActor
    static func image(_ source: NSImage?) -> NSImage? {
        guard #unavailable(macOS 26.0), let source else {
            return source
        }

        let sourceSize = source.size

        guard sourceSize.width > 0, sourceSize.height > 0 else {
            return source
        }

        // 系统符号与自绘图的固有尺寸不同，统一长边，按原比例缩放后居中。
        let side: CGFloat = 18
        let scale = side / max(sourceSize.width, sourceSize.height)
        let size = NSSize(width: side, height: side)
        let artwork = NSSize(width: sourceSize.width * scale, height: sourceSize.height * scale)
        let image = NSImage(size: size, flipped: false) { rect in
            let frame = NSRect(
                x: rect.midX - artwork.width / 2,
                y: rect.midY - artwork.height / 2,
                width: artwork.width,
                height: artwork.height
            )

            source.draw(in: frame)
            return true
        }

        image.isTemplate = source.isTemplate
        image.accessibilityDescription = source.accessibilityDescription

        return image
    }
}

// MARK: - Toolbar

extension RepositoryWindowController {
    /// 仓库窗口里仓库动作按钮的标签键、图标与动作。
    private static let buttons: [NSToolbarItem.Identifier: (
        label: String,
        palette: String,
        icon: ToolbarButtonIcon,
        action: Selector
    )] = [
        RepositoryToolbar.quickActions: (
            "toolbar.quickActions", "toolbar.quickActions", .symbol("wand.and.stars"), #selector(showQuickActions)
        ),
        RepositoryToolbar.refresh: (
            "action.refresh", "action.refresh", .symbol("arrow.clockwise"), #selector(refreshRepository)
        ),
        RepositoryToolbar.createBranch: (
            "toolbar.createBranch", "toolbar.createBranch", .symbol(AppSymbol.createBranch), #selector(createBranch)
        ),
        RepositoryToolbar.forcePush: (
            "toolbar.forcePush", "toolbar.forcePush", .image(TransferIcon.forcePush), #selector(forcePushWithLease)
        ),
        RepositoryToolbar.pushTo: (
            "toolbar.pushTo", "toolbar.pushTo", .image(TransferIcon.pushTo), #selector(pushRevision)
        ),
        RepositoryToolbar.finder: (
            "toolbar.finder", "action.revealFinder", .symbol(AppSymbol.finder), #selector(revealInFinder)
        ),
        RepositoryToolbar.terminal: (
            "toolbar.terminal", "action.openTerminal", .symbol("apple.terminal"), #selector(openInTerminal)
        ),
    ]

    /// 按钮与分段的提示，按动作查找：提示键，以及只显示图标时加在提示前面的标签键。
    ///
    /// 同步一组的提示随 ⌥ 切换，由同步一组自己设置，不在表里。
    private static let tips: [Selector: (tip: String, label: String?)] = [
        #selector(showRepositories): ("toolbar.bookmarks.tip", "toolbar.bookmarks"),
        #selector(navigateBack): ("navigation.back.tip", "toolbar.previous"),
        #selector(navigateForward): ("navigation.forward.tip", "toolbar.next"),
        #selector(applyStash): ("toolbar.applyStash.tip", "stash.apply"),
        #selector(saveStash): ("toolbar.saveStash.tip", "stash.save"),
        #selector(showQuickActions): ("toolbar.quickActions.tip", "toolbar.quickActions"),
        #selector(refreshRepository): ("action.refresh", nil),
        #selector(createBranch): ("toolbar.createBranch.tip", nil),
        #selector(forcePushWithLease): ("toolbar.forcePush.tip", nil),
        #selector(pushRevision): ("toolbar.pushTo", nil),
        #selector(revealInFinder): ("action.revealFinder", "toolbar.finder"),
        #selector(openInTerminal): ("action.openTerminal", "toolbar.terminal"),
    ]

    /// 建立窗口唯一的工具栏：默认只显示图标，可以自定义，排布与显示方式自动保存并在同一标识的仓库窗口间同步。
    ///
    /// - Parameter identifier: 构造窗口时传入的工具栏标识。
    func configureToolbar(_ identifier: NSToolbar.Identifier) {
        let configurationKey = "NSToolbar Configuration " + identifier

        if var configuration = UserDefaults.standard.dictionary(forKey: configurationKey) {
            // 已保存的工具栏沿用原有位置，将系统按钮迁移到支持两种呈现方式的显隐按钮。
            var changed = false

            for key in ["TB Item Identifiers", "TB Default Item Identifiers"] {
                guard
                    let items = configuration[key] as? [String],
                    items.contains(NSToolbarItem.Identifier.toggleSidebar.rawValue)
                else {
                    continue
                }

                configuration[key] = items.map {
                    $0 == NSToolbarItem.Identifier.toggleSidebar.rawValue ? RepositoryToolbar.sidebarToggle.rawValue : $0
                }
                changed = true
            }

            if changed {
                UserDefaults.standard.set(configuration, forKey: configurationKey)
            }
        }

        let toolbar = NSToolbar(identifier: identifier)
        toolbar.delegate = self
        toolbar.displayMode = .iconOnly
        toolbar.allowsUserCustomization = true

        // 先设好默认显示方式，再读入保存的配置覆盖它
        toolbar.autosavesConfiguration = true
        window?.toolbar = toolbar

        // 侧边栏切换项不能移除；之前保存的配置里没有它时补在最前面
        if !toolbar.items.contains(where: { $0.itemIdentifier == RepositoryToolbar.sidebarToggle }) {
            toolbar.insertItem(withItemIdentifier: RepositoryToolbar.sidebarToggle, at: 0)
        }

        // 父仓库项不能移除；之前保存的配置里没有它时补在后退 / 前进之前
        if !toolbar.items.contains(where: { $0.itemIdentifier == RepositoryToolbar.parentRepository }) {
            // 后退 / 前进缺失时兜底插在侧边栏切换项之后，避免覆盖首位
            let fallback = toolbar.items.first?.itemIdentifier == RepositoryToolbar.sidebarToggle ? 1 : 0
            let index = toolbar.items.firstIndex { $0.itemIdentifier == RepositoryToolbar.navigation } ?? fallback
            toolbar.insertItem(withItemIdentifier: RepositoryToolbar.parentRepository, at: index)
        }

        // 显示方式改变后重写提示、更新跟随分隔符；别的仓库窗口改的显示方式同步过来时同样如此
        displayModeObservation = toolbar.observe(\.displayMode) { [weak self] _, _ in
            MainActor.assumeIsolated {
                self?.updateToolbarItems()
            }
        }

        updateToolbarItems()
        observeClones()
        observeSuperproject()
        observeToolbarButtons()
    }

    /// 工具栏 Clone 项：开关最近克隆的气泡，点气泡外面关闭。
    @objc
    func toggleRecentClones(_ sender: NSToolbarItem) {
        if let clonePopover, clonePopover.isShown {
            clonePopover.close()
            return
        }

        guard let coordinator else {
            return
        }

        let popover = NSPopover()
        popover.behavior = .transient
        popover.contentViewController = NSHostingController(rootView: RecentClonesView(
            clones: coordinator.clones,
            open: { [weak self, weak popover] location in
                popover?.close()

                guard let self else {
                    return
                }

                coordinator.openRepository(at: location, from: self, inNewWindow: false)
            },
            openInTerminal: { [weak self] in self?.openLocationInTerminal($0) },
            showInFinder: { [weak self] location in
                guard let self else {
                    return
                }

                coordinator.showInFinder(location, from: self)
            }
        ))

        clonePopover = popover
        popover.show(relativeTo: sender)
    }

    /// 默认排布。
    func toolbarDefaultItemIdentifiers(_: NSToolbar) -> [NSToolbarItem.Identifier] {
        RepositoryToolbar.defaultItems
    }

    /// 自定义面板里可选的项：内置项之后是设置里添加的自定义按钮。
    func toolbarAllowedItemIdentifiers(_: NSToolbar) -> [NSToolbarItem.Identifier] {
        RepositoryToolbar.allowedItems + customButtonIdentifiers
    }

    /// 不能移除或移动的项。
    func toolbarImmovableItemIdentifiers(_: NSToolbar) -> Set<NSToolbarItem.Identifier> {
        RepositoryToolbar.immovableItems
    }

    /// 按标识创建工具栏项；同步、储藏、搜索框与自定义按钮由各自的扩展创建。
    func toolbar(
        _: NSToolbar,
        itemForItemIdentifier identifier: NSToolbarItem.Identifier,
        willBeInsertedIntoToolbar isInserted: Bool
    ) -> NSToolbarItem? {
        // Fetch | Pull | Push、Sync 与 Merge | Rebase 随 ⌥ 切换成快速操作
        if let item = makeSyncToolbarItem(identifier) {
            return item
        }

        switch identifier {
        case RepositoryToolbar.sidebarToggle:
            return makeSidebarToggleItem()

        case RepositoryToolbar.repositories:
            return makeRepositoriesItem()

        case RepositoryToolbar.navigation:
            return makeNavigationItem()

        case RepositoryToolbar.parentRepository:
            return makeParentRepositoryItem()

        case RepositoryToolbar.host:
            return makeHostItem()

        case RepositoryToolbar.clone:
            return makeCloneItem(inToolbar: isInserted)

        case RepositoryToolbar.stashes:
            return makeStashToolbarItem(identifier)

        case RepositoryToolbar.search:
            return makeSearchItem(identifier)

        case RepositoryToolbar.sidebarSeparator:
            // 跟随外层分栏的第一条分隔线；换外层分栏时由 trackSidebar(of:) 改跟新的分隔线
            let split = (window?.contentViewController as? NSSplitViewController)?.splitView ?? NSSplitView()
            return NSTrackingSeparatorToolbarItem(identifier: identifier, splitView: split, dividerIndex: 0)

        case RepositoryToolbar.detailSeparator:
            return makeDetailSeparator()

        default:
            return makeButton(identifier) ?? makeCustomButtonItem(identifier)
        }
    }

    /// 换视图、换仓库或换显示方式后刷新工具栏：侧边栏开关、仓库管理入口的选中状态、主机前缀、搜索框、跟随内层分栏的分隔符与各项的提示，
    /// 再重新校验可用性。侧边栏重新排版时，搜索仍过滤同一个视图，保留正在进行的编辑。
    func updateToolbarItems(refreshSearch: Bool = true) {
        guard let toolbar = window?.toolbar else {
            return
        }

        insertDetailSeparatorIfNeeded(in: toolbar)

        // 极窄版式里没有侧边栏：仓库管理与 Clone 随后退 / 前进排在标题之前，仓库管理与后退 / 前进最后才进溢出菜单；
        // 标题之后的其余各项排不下时都进溢出菜单，Fetch | Pull | Push 在其中最后才进，新建分支与安全强推不再优先
        let isNarrow = showsNarrowLayout

        for item in toolbar.items {
            switch item.itemIdentifier {
            case RepositoryToolbar.sidebarToggle:
                // 仅在常规版式的仓库视图显示侧边栏开关
                item.isHidden = showsManager || isNarrow || session.repository == nil

            case RepositoryToolbar.repositories:
                (item as? NSToolbarItemGroup)?.setSelected(showsManager, at: 0)
                item.isNavigational = isNarrow || !showsManager && (overlayContent != nil || !isSidebarShown)
                item.visibilityPriority = isNarrow ? .user : .high

            case RepositoryToolbar.navigation:
                item.visibilityPriority = isNarrow ? .user : .standard

            case RepositoryToolbar.sidebarSeparator:
                item.isHidden = isNarrow || !showsManager && (overlayContent != nil || !isSidebarShown)

            case RepositoryToolbar.sync:
                item.visibilityPriority = isNarrow ? .high : .standard

            case RepositoryToolbar.createBranch,
                 RepositoryToolbar.forcePush:
                item.visibilityPriority = isNarrow ? .standard : .high

            case RepositoryToolbar.host:
                updateHostItem(item)

            case RepositoryToolbar.clone:
                item.isHidden = coordinator?.clones.isEmpty ?? true
                item.isNavigational = isNarrow || !showsManager && (overlayContent != nil || !isSidebarShown)

            case RepositoryToolbar.parentRepository:
                item.isHidden = showsManager || session.superprojectLocation == nil

            case RepositoryToolbar.search:
                if refreshSearch, let item = item as? NSSearchToolbarItem {
                    configureSearchItem(item)
                }

            case RepositoryToolbar.detailSeparator:
                updateDetailSeparator(item)

            default:
                break
            }

            // 提示随显示方式与仓库变化，分段组逐段重写
            for subitem in (item as? NSToolbarItemGroup)?.subitems ?? [item] {
                updateTip(of: subitem)
            }
        }

        // 同步一组的提示随 ⌥ 切换，并在最后统一校验
        updateQuickToolbarItems(option: NSApp.keyWindow === window && NSEvent.modifierFlags.contains(.option))
        updateSidebarToggle()
    }

    /// 让侧边栏分隔符跟随新的外层分栏。
    func trackSidebar(of split: NSSplitViewController) {
        let item = window?.toolbar?.items.first { $0.itemIdentifier == RepositoryToolbar.sidebarSeparator }
        (item as? NSTrackingSeparatorToolbarItem)?.splitView = split.splitView
    }

    /// 按提示表设置一个按钮或分段的提示；动作不在表里的项不动。
    func updateTip(of item: NSToolbarItem) {
        guard let action = item.action, let entry = Self.tips[action] else {
            return
        }

        item.toolTip = toolbarTip(
            AppLocalization.text(entry.tip),
            label: entry.label.map { AppLocalization.text($0) }
        )
    }

    /// 工具栏项的提示：只显示图标时在前面加上 “<标签>: ”，`label` 为 nil 的项不加。
    ///
    /// - Parameters:
    ///   - tip: 提示正文。
    ///   - label: 只显示图标时加在提示前面的标签。
    func toolbarTip(_ tip: String, label: String?) -> String {
        guard let label, window?.toolbar?.displayMode == .iconOnly else {
            return tip
        }

        return AppLocalization.text("toolbar.labeledTip", label, tip)
    }
}

// MARK: - Private

extension RepositoryWindowController {
    /// 仓库管理入口 Bookmarks：单段的分段控件，显示仓库管理时选中；单选模式不能取消选中，按多选模式逐段设置。
    /// 窗口变窄时最后才进溢出菜单。
    private func makeRepositoriesItem() -> NSToolbarItem {
        let label = AppLocalization.text("toolbar.bookmarks")
        let image = NSImage(systemSymbolName: "externaldrive", accessibilityDescription: label)
        let group = NSToolbarItemGroup(
            itemIdentifier: RepositoryToolbar.repositories,
            images: [RepositoryToolbar.image(image) ?? NSImage()],
            selectionMode: .selectAny,
            labels: [label],
            target: self,
            action: nil
        )
        group.controlRepresentation = .expanded
        group.paletteLabel = label
        group.visibilityPriority = .high
        group.setSelected(showsManager, at: 0)

        for segment in group.subitems {
            segment.target = self
            segment.action = #selector(showRepositories)
            updateTip(of: segment)
        }

        return group
    }

    /// Clone：点按开关最近克隆的气泡；放进工具栏的一份有克隆时才显示，自定义面板里的一份始终列出。
    ///
    /// - Parameter inToolbar: 这一份是否放进工具栏。
    private func makeCloneItem(inToolbar: Bool) -> NSToolbarItem {
        let item = RepositoryToolbar.actionItem(RepositoryToolbar.clone)
        item.label = AppLocalization.text("toolbar.clone")
        item.paletteLabel = item.label
        item.toolTip = item.label
        item.image = RepositoryToolbar.image(
            NSImage(systemSymbolName: "arrow.down.circle", accessibilityDescription: item.label)
        )
        item.target = self
        item.action = #selector(toggleRecentClones(_:))
        item.isHidden = inToolbar && coordinator?.clones.isEmpty ?? true
        return item
    }

    /// 有了第一个克隆或清空后，工具栏里的 Clone 项随之出现或隐藏。
    private func observeClones() {
        withObservationTracking {
            _ = coordinator?.clones.items
        } onChange: { [weak self] in
            Task { @MainActor [weak self] in
                guard let self else {
                    return
                }

                let item = window?.toolbar?.items.first { $0.itemIdentifier == RepositoryToolbar.clone }
                item?.isHidden = coordinator?.clones.isEmpty ?? true
                observeClones()
            }
        }
    }

    /// 父仓库：排在标题之前，本仓库不是子模块时隐藏，窗口变窄时最后才进溢出菜单。
    private func makeParentRepositoryItem() -> NSToolbarItem {
        let item = RepositoryToolbar.actionItem(RepositoryToolbar.parentRepository)
        item.label = AppLocalization.text("toolbar.parentRepository")
        item.paletteLabel = item.label
        item.toolTip = AppLocalization.text("toolbar.parentRepository.tip")
        item.image = RepositoryToolbar.image(
            NSImage(systemSymbolName: "arrow.turn.left.up", accessibilityDescription: item.label)
        )
        item.visibilityPriority = .high
        item.isNavigational = true
        item.target = self
        item.action = #selector(showParentRepository)
        item.isHidden = showsManager || session.superprojectLocation == nil
        return item
    }

    /// 读到父仓库或换了仓库后，父仓库项随之出现或隐藏。
    private func observeSuperproject() {
        withObservationTracking {
            _ = session.submodules.superproject
            _ = session.repository
        } onChange: { [weak self] in
            Task { @MainActor [weak self] in
                guard let self else {
                    return
                }

                let item = window?.toolbar?.items.first { $0.itemIdentifier == RepositoryToolbar.parentRepository }
                item?.isHidden = showsManager || session.superprojectLocation == nil
                observeSuperproject()
            }
        }
    }

    /// Prev | Next：按本窗口的后退 / 前进记录启用，排在标题之前；自定义面板里按段写出名字。
    private func makeNavigationItem() -> NSToolbarItem {
        let segments: [(label: String, symbol: String, action: Selector)] = [
            ("toolbar.previous", "chevron.left", #selector(navigateBack)),
            ("toolbar.next", "chevron.right", #selector(navigateForward)),
        ]

        let group = NSToolbarItemGroup(
            itemIdentifier: RepositoryToolbar.navigation,
            images: segments.map {
                // 取不到符号时以空图占位，分段数与标签保持一致；辅助功能读段名
                RepositoryToolbar.image(
                    NSImage(systemSymbolName: $0.symbol, accessibilityDescription: AppLocalization.text($0.label))
                ) ?? NSImage()
            },
            selectionMode: .momentary,
            labels: segments.map { AppLocalization.text($0.label) },
            target: self,
            action: nil
        )
        group.controlRepresentation = .expanded
        group.isNavigational = true

        // 每段带上自己的动作，工具栏自动校验时逐段决定可用性
        for (segment, entry) in zip(group.subitems, segments) {
            segment.target = self
            segment.action = entry.action
            updateTip(of: segment)
        }

        return group
    }

    /// 主机前缀：服务器仓库显示 “主机别名:”，本机仓库与仓库管理中隐藏。
    private func makeHostItem() -> NSToolbarItem {
        let item = NSToolbarItem(itemIdentifier: RepositoryToolbar.host)
        item.paletteLabel = AppLocalization.text("toolbar.host")

        let label = NSTextField(labelWithString: "")
        label.font = .systemFont(ofSize: 11)
        item.view = label

        updateHostItem(item)
        return item
    }

    /// 按当前仓库与显示方式写入主机前缀，或隐藏它；主机前缀在工具栏上只出现一次：
    /// 显示标签时由标签写出，只显示图标时由视图写出。
    private func updateHostItem(_ item: NSToolbarItem) {
        let host = showsManager ? nil : session.repository?.host
        item.label = host.map { $0 + ":" } ?? ""
        item.isHidden = host == nil

        // 标签在每种显示方式下都写着主机前缀，溢出菜单拿它作菜单项的标题；视图只在不显示标签时写出
        let label = item.view as? NSTextField
        label?.stringValue = window?.toolbar?.displayMode == .iconOnly ? item.label : ""
        label?.setAccessibilityLabel(session.repository?.displayPath)
    }

    /// 仓库动作按钮；标识不在按钮表里时返回 nil。
    private func makeButton(_ identifier: NSToolbarItem.Identifier) -> NSToolbarItem? {
        guard let button = Self.buttons[identifier] else {
            return nil
        }

        let item = RepositoryToolbar.actionItem(identifier)
        item.label = AppLocalization.text(button.label)
        item.paletteLabel = AppLocalization.text(button.palette)

        let image: NSImage? =
            switch button.icon {
            case .symbol(let name):
                AppSymbol.image(name, side: 18, accessibilityDescription: item.paletteLabel)

            case .image(let image):
                image
            }

        item.image = RepositoryToolbar.image(image)
        item.target = self
        item.action = button.action
        updateTip(of: item)

        // 新建分支与安全强推在窗口变窄时最后才进溢出菜单
        if [RepositoryToolbar.createBranch, RepositoryToolbar.forcePush].contains(identifier) {
            item.visibilityPriority = .high
        }

        return item
    }
}

// MARK: - Detail Separator

extension RepositoryWindowController {
    /// 跟随分隔符要跟的分栏与分隔线，以及是否显示：固定侧边栏展开且当前视图有内层分栏时，按详情宽度决定是否显示，并跟内层第一条分隔线；
    /// 其余时候隐藏，停在外层分栏末尾之后并不存在的那条分隔线上，不与侧边栏分隔符跟同一条。
    /// 窗口换成整页或极窄版式、没有外层分栏时为 nil。
    private var detailSeparatorTarget: (splitView: NSSplitView, divider: Int, isShown: Bool)? {
        // 悬浮侧边栏即使展开，也没有参与窗口标题栏排版的外层分栏。
        guard let outer = window?.contentViewController as? NSSplitViewController else {
            return nil
        }

        if
            window?.toolbar?.displayMode == .iconOnly,
            layout == .regular,
            isSidebarShown,
            let inner = innerSplit
        {
            let detailWidth = inner.splitViewItems.last?.viewController.view.frame.width ?? .infinity
            let requiredWidth = toolbarWidth(after: RepositoryToolbar.detailSeparator)

            return (inner.splitView, 0, detailWidth >= requiredWidth)
        }

        return (outer.splitView, outer.splitViewItems.count - 1, false)
    }

    /// 跟随分隔符：跟的分栏必须在本窗口里，窗口换成整页时不建，回到有内层分栏的视图后再插入；
    /// 别的仓库窗口插入它时会同步到本窗口，本窗口已经有了就不再建第二个。
    private func makeDetailSeparator() -> NSToolbarItem? {
        let exists = window?.toolbar?.items.contains {
            $0.itemIdentifier == RepositoryToolbar.detailSeparator
        } ?? false

        guard let target = detailSeparatorTarget, !exists else {
            return nil
        }

        let item = NSTrackingSeparatorToolbarItem(
            identifier: RepositoryToolbar.detailSeparator,
            splitView: target.splitView,
            dividerIndex: target.divider
        )
        item.isHidden = !target.isShown
        return item
    }

    /// 需要显示跟随分隔符而工具栏里还没有时，把它插在侧边栏分隔符之后；侧边栏分隔符被移出工具栏时不插。
    ///
    /// 同一标识的工具栏按位置同步删除，删掉它会连带删掉别的仓库窗口同一位置上的项，所以插入后一直留着，不需要时隐藏。
    ///
    /// 插入同样同步给同一标识的工具栏，其中已经有这一项的会抛出重复项的异常，所以别的窗口已经有它时不插。
    private func insertDetailSeparatorIfNeeded(in toolbar: NSToolbar) {
        let identifiers = toolbar.items.map(\.itemIdentifier)

        guard
            detailSeparatorTarget?.isShown ?? false,
            !identifiers.contains(RepositoryToolbar.detailSeparator),
            let sidebar = identifiers.firstIndex(of: RepositoryToolbar.sidebarSeparator)
        else {
            return
        }

        let isInSibling = NSApp.windows.compactMap(\.toolbar).contains {
            $0 !== toolbar && $0.identifier == toolbar.identifier
                && $0.items.contains { $0.itemIdentifier == RepositoryToolbar.detailSeparator }
        }

        guard !isInSibling else {
            return
        }

        toolbar.insertItem(withItemIdentifier: RepositoryToolbar.detailSeparator, at: sidebar + 1)
    }

    /// 收起固定侧边栏或迁移主视图前，让标题栏释放内层分栏上的跟踪布局。
    func parkDetailSeparator() {
        guard
            let outer = outerSplit,
            let item = window?.toolbar?.items.first(where: { $0.itemIdentifier == RepositoryToolbar.detailSeparator })
            as? NSTrackingSeparatorToolbarItem
        else {
            return
        }

        // 趁外层仍在窗口里解除内层跟踪，让 AppKit 清掉内层已有的标题栏背景。
        bindDetailSeparator(item, to: outer.splitView, divider: outer.splitViewItems.count - 1, shown: false)
    }

    /// 跟随分隔符改跟当前的目标；窗口没有外层分栏时隐藏。
    func updateDetailSeparator(_ item: NSToolbarItem) {
        guard let item = item as? NSTrackingSeparatorToolbarItem else {
            return
        }

        guard let target = detailSeparatorTarget else {
            if !item.isHidden {
                item.isHidden = true
            }

            return
        }

        bindDetailSeparator(item, to: target.splitView, divider: target.divider, shown: target.isShown)
    }

    /// 在隐藏状态更新跟踪关系，避免 AppKit 在分栏的 KVO 回调里摘除它挂起的观察。
    private func bindDetailSeparator(
        _ item: NSTrackingSeparatorToolbarItem,
        to split: NSSplitView,
        divider: Int,
        shown: Bool
    ) {
        if item.splitView !== split || item.dividerIndex != divider {
            if !item.isHidden {
                item.isHidden = true
            }

            // 中间状态也要避开侧边栏分隔符正在跟的外层第 0 条线。窄详情即使隐藏，仍跟内层第 0 条线。
            if split === innerSplit?.splitView {
                item.splitView = split
                item.dividerIndex = divider
            } else {
                item.dividerIndex = divider
                item.splitView = split
            }
        }

        // 拖动分栏会连续通知。只有实际显隐变化才让 AppKit 更新标题栏。
        if item.isHidden == shown {
            item.isHidden = !shown
        }
    }

    /// 固定取侧边栏分隔符右侧可见工具项的固有宽度，不受跟随线显隐引起的布局变化影响。
    private func toolbarWidth(after anchor: NSToolbarItem.Identifier) -> CGFloat {
        guard
            let toolbar = window?.toolbar,
            let anchorIndex = toolbar.items.firstIndex(where: { $0.itemIdentifier == anchor })
        else {
            return 0
        }

        return toolbar.items.dropFirst(anchorIndex + 1).reduce(CGFloat.zero) { width, item in
            guard
                item.itemIdentifier != RepositoryToolbar.detailSeparator,
                item.itemIdentifier != .flexibleSpace,
                item.itemIdentifier != .space
            else {
                return width
            }

            // 系统原生按钮没有公开的视图时，按图标按钮的标准最小宽度计入。
            let itemWidth = max(item.view?.frame.width ?? 0, 32)
            return width + itemWidth + 8
        }
    }
}

// MARK: - ToolbarButtonIcon

/// 仓库动作按钮的图标：按名字取用的符号，或随 App 打包的模板图。
private enum ToolbarButtonIcon {
    /// 系统符号或自绘图形的名字，见 `AppSymbol`；自绘的图形画成 18 pt 的模板图。
    case symbol(String)

    /// 随 App 打包的模板图。
    case image(NSImage)
}
